//! Setting choices, sliders and picker focus, painting and input.

use super::*;
use crate::bigpicture::steam_skin::{SpPalette, SpTypography};
#[path = "keyboard_layout_picker.rs"]
pub(super) mod keyboard_layout_picker;
#[path = "../steam_ui/settings_pages/keyboard_rails.rs"]
pub(super) mod keyboard_rails;
#[path = "option_sheet.rs"]
mod option_sheet;
#[path = "wishlist_category_picker.rs"]
pub(in crate::bigpicture::settings) mod wishlist_category_picker;

#[cfg(test)]
pub(super) use crate::bigpicture::steam_skin_switch::ACTIVE_SKIN_CTX_KEY;

/// Share the native option sheet's fitted text without exposing its picker internals.
pub(super) fn fitted_option_label(
    painter: &egui::Painter, text: &str, font: egui::FontId, color: egui::Color32,
    width: f32, room: f32,
) -> std::sync::Arc<egui::Galley> {
    option_sheet::fitted_label(painter, text, font, color, width, room)
}

/// Minimum pointer/touch hit target width for Choice row step arrows (`>= 46.0 * s`).
pub(crate) const CHOICE_ARROW_HIT_WIDTH: f32 = 48.0;

/// The switcher migrates disk preferences on startup. A new viewport follows the
/// same frame-zero rule as paint, not a stale per-page value or a second disk read.
pub(crate) fn current_active_skin(ctx: &egui::Context, settings: &mut SettingsState) -> ActiveSkin {
    let live = if crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx) {
        ActiveSkin::SteamGameMode
    } else {
        ActiveSkin::AuroraDefault
    };
    if !settings.skin_loaded || settings.skin_store.active_skin() != live {
        settings.skin_store.set_active_skin(live);
        settings.skin_loaded = true;
    }
    live
}

/// Explicit legacy fixtures may still exercise pre-migration contexts.
#[cfg(test)]
pub(crate) fn apply_live_skin_with_path(
    ctx: &egui::Context,
    settings: &mut SettingsState,
    next_skin: ActiveSkin,
    path: Option<&std::path::Path>,
) {
    settings.skin_store.set_active_skin(next_skin);
    settings.skin_loaded = true;
    if let Some(path) = path {
        let _ = settings.skin_store.save_to_path(path);
    }
    crate::bigpicture::steam_skin_switch::publish_active_skin(ctx, next_skin);
    ctx.request_repaint();
}

/// Compute symmetric `(left_arrow_x, value_right_x, right_arrow_x)` and
/// non-overlapping `(left_hit, right_hit)` rects (`width >= 46.0 * s`) for a Choice row.
pub(crate) fn choice_arrow_geometry(
    right: f32,
    center_y: f32,
    row_h: f32,
    val_w: f32,
    s: f32,
) -> (f32, f32, f32, Rect, Rect) {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let arrow_gap = 18.0 * s;
    let right_arrow_x = right - 10.0 * s;
    let val_right_x = right_arrow_x - arrow_gap;
    let val_left_x = val_right_x - val_w.max(0.0);
    let left_arrow_x = val_left_x - arrow_gap;
    let hit_w = CHOICE_ARROW_HIT_WIDTH * s;
    let left_hit = Rect::from_center_size(pos2(left_arrow_x, center_y), vec2(hit_w, row_h));
    let right_hit = Rect::from_center_size(pos2(right_arrow_x, center_y), vec2(hit_w, row_h));
    if left_hit.right() > right_hit.left() {
        let mid = (left_arrow_x + right_arrow_x) * 0.5;
        let trimmed_left = Rect::from_min_max(pos2(mid - hit_w, left_hit.top()), pos2(mid, left_hit.bottom()));
        let trimmed_right = Rect::from_min_max(pos2(mid, right_hit.top()), pos2(mid + hit_w, right_hit.bottom()));
        return (left_arrow_x, val_right_x, right_arrow_x, trimmed_left, trimmed_right);
    }
    (left_arrow_x, val_right_x, right_arrow_x, left_hit, right_hit)
}

pub(super) type ChoiceEffect = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChoiceChange {
    Step(i32),
    Pick(usize),
}

impl ChoiceChange {
    pub(super) fn index(self, len: usize, current: usize) -> usize {
        match self {
            Self::Step(delta) => step_index(len, current, delta, delta > 1),
            Self::Pick(i) if i < len => i,
            Self::Pick(_) => current,
        }
    }

    pub(super) fn item<T: Copy + PartialEq>(self, options: &[T], current: T) -> T {
        let index = options.iter().position(|value| *value == current).unwrap_or(0);
        options.get(self.index(options.len(), index)).copied().unwrap_or(current)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChoiceOptions {
    // Stable values separate from visible text (e.g. two audio devices
    // with the same display name still have different identities).
    pub(super) entries: Vec<(String, String)>,
    pub(super) denied: Option<Vec<Option<String>>>,
    pub(super) selected: Option<usize>,
}

pub(super) struct StepAct {
    pub(super) menu: Option<ChoiceOptions>,
    pub(super) run: ChoiceEffect,
}

pub(super) fn step_act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, i32) + 'static) -> StepAct {
    StepAct {
        menu: None,
        run: Box::new(move |bp, frame, ctx, change| {
            if let ChoiceChange::Step(delta) = change {
                f(bp, frame, ctx, delta);
            }
        }),
    }
}

pub(super) fn menu_step<S: Into<String>>(
    labels: impl IntoIterator<Item = S>, selected: Option<usize>,
    run: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> StepAct {
    keyed_menu_step(labels.into_iter().enumerate().map(|(i, label)| (i.to_string(), label.into())), selected, run)
}

pub(super) fn keyed_menu_step(
    entries: impl IntoIterator<Item = (String, String)>, selected: Option<usize>,
    run: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> StepAct {
    let entries: Vec<_> = entries.into_iter().collect();
    let menu = (!entries.is_empty()).then(|| ChoiceOptions {
        denied: None,
        selected: selected.filter(|i| *i < entries.len()),
        entries,
    });
    StepAct { menu, run: Box::new(run) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WideSliderKind {
    Brightness,
    TextScale,
    ViewScale,
    AccessibilityViewScale,
    ColorVibrance,
    ColorTemperature,
    NightWarmth,
    NightTint(u64, u64), // confirmed color revision and wake epoch
    HdrPreview { generation: u64, revision: u64, wake: u64 }, // local HDR draft, never night state
    Magnifier,
    Reader,
    Keyboard(keyboard_rails::Kind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WideSlider {
    pub(super) kind: WideSliderKind,
    pub(super) steps: usize,
    pub(super) enabled: bool,
}

pub(super) fn choice(
    key: impl Into<String>,
    label: &str,
    note: &str,
    value: String,
    at_start: bool,
    at_end: bool,
    step: StepAct,
) -> Row {
    Row::Choice {
        key: key.into(),
        label: label.into(),
        note: note.into(),
        value,
        at_start,
        at_end,
        slider_fraction: None,
        wide_slider: None,
        step,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn slider_choice(
    key: impl Into<String>,
    label: &str,
    note: &str,
    value: String,
    at_start: bool,
    at_end: bool,
    fraction: f32,
    step: StepAct,
) -> Row {
    let clamped = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    Row::Choice {
        key: key.into(),
        label: label.into(),
        note: note.into(),
        value,
        at_start,
        at_end,
        slider_fraction: Some(clamped),
        wide_slider: None,
        step,
    }
}

pub(super) fn use_wide_slider(mut row: Row, slider: WideSlider, fraction: f32) -> Row {
    if let Row::Choice { wide_slider, slider_fraction, .. } = &mut row {
        *wide_slider = Some(slider);
        *slider_fraction = Some(if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 });
    }
    row
}

pub(super) fn step_nearest_u8(steps: &[u8], current: u8, delta: i32) -> u8 {
    let idx = steps
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(current))
        .map(|(i, _)| i)
        .unwrap_or(0);
    steps[step_index(steps.len(), idx, delta, delta > 1)]
}

pub(super) fn step_nearest_u16(steps: &[u16], current: u16, delta: i32) -> u16 {
    let idx = steps
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(current))
        .map(|(i, _)| i)
        .unwrap_or(0);
    steps[step_index(steps.len(), idx, delta, delta > 1)]
}

/// Step through a list by `delta`: `-1` clamps at 0, `+1` wraps on A (or steps forward).
pub(crate) fn step_index(len: usize, current: usize, delta: i32, wrap_forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        current.saturating_sub(1)
    } else if current + 1 < len {
        current + 1
    } else if wrap_forward {
        0
    } else {
        len - 1
    }
}

pub(super) fn step_in<T: PartialEq + Copy>(list: &[T], now: T, delta: i32) -> T {
    let idx = list.iter().position(|x| *x == now).unwrap_or(0);
    list[step_index(list.len(), idx, delta, delta > 1)]
}

/// Maximum width reserved for a Choice row's value text so labels and notes
/// retain room without truncation at 150% UI scale.
pub(crate) fn choice_value_max_width(row_width: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let row_width = if row_width.is_finite() && row_width > 0.0 { row_width } else { 0.0 };
    (row_width * 0.36)
        .min((row_width - 200.0 * s).max(row_width * 0.28))
        .max(96.0 * s)
        .min(row_width * 0.45)
}

pub(super) const SETTINGS_LIGHT_MIN: u8 = 5;
pub(super) const SETTINGS_LIGHT_MAX: u8 = 100;
pub(super) const SETTINGS_LIGHT_POINTS: usize = (SETTINGS_LIGHT_MAX - SETTINGS_LIGHT_MIN) as usize + 1;

pub(super) fn settings_light_request(current: Option<u8>, change: ChoiceChange) -> Option<(u8, bool)> {
    let current = current?.clamp(SETTINGS_LIGHT_MIN, SETTINGS_LIGHT_MAX);
    let target = match change {
        ChoiceChange::Step(direction) if direction != 0 => {
            (i32::from(current) + 5 * direction.signum())
                .clamp(i32::from(SETTINGS_LIGHT_MIN), i32::from(SETTINGS_LIGHT_MAX)) as u8
        }
        ChoiceChange::Pick(i) if i < SETTINGS_LIGHT_POINTS => SETTINGS_LIGHT_MIN + i as u8,
        _ => return None,
    };
    (target != current).then_some((target, matches!(change, ChoiceChange::Pick(_))))
}

pub(super) fn settings_wide_slider_index(x: f32, fraction: f32, track: Rect, steps: usize) -> Option<usize> {
    if steps < 2 || !x.is_finite() || !fraction.is_finite()
        || !track.left().is_finite() || !track.width().is_finite() || track.width() <= 0.0
    {
        return None;
    }
    let last = (steps - 1) as f32;
    let current = fraction.clamp(0.0, 1.0) * last;
    let desired = (((x - track.left()) / track.width()).clamp(0.0, 1.0) * last).round() as usize;
    // A saved off-grid value (for example 125% text) is not already the
    // adjacent rung just because rounding it happens to pick that rung.
    ((desired as f32 - current).abs() > 0.000_1).then_some(desired)
}

pub(super) const TEXT_SCALE_STEPS: [u8; 6] = [100, 110, 120, 130, 140, 150];

#[cfg(test)]
#[test]
fn w14_text_scale_pointer_may_select_both_neighbors_of_125() {
    let track = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 10.0));
    assert_eq!(settings_wide_slider_index(50.0, 0.5, track, 6), Some(2));
    assert_eq!(settings_wide_slider_index(70.0, 0.5, track, 6), Some(3));
    assert_eq!(settings_wide_slider_index(70.0, 0.6, track, 6), None);
    assert_eq!(settings_wide_slider_index(90.0, 0.6, track, 6), Some(4));
}

pub(super) fn settings_wide_slider_height(kind: WideSliderKind, scale: f32) -> f32 {
    let logical = match kind {
        WideSliderKind::Brightness => 74.0,
        WideSliderKind::TextScale | WideSliderKind::ViewScale | WideSliderKind::AccessibilityViewScale => 92.0,
        WideSliderKind::Reader => 48.0,
        WideSliderKind::HdrPreview { .. } => 70.0,
        WideSliderKind::Keyboard(_) => 64.0,
        WideSliderKind::Magnifier | WideSliderKind::NightTint(..) => 52.0,
        WideSliderKind::ColorVibrance | WideSliderKind::ColorTemperature | WideSliderKind::NightWarmth => 64.0,
    };
    logical * primitives::sanitize_scale(scale)
}

pub(super) fn settings_wide_slider_row_height(kind: WideSliderKind, scale: f32, steam_launcher: bool) -> f32 {
    let base = settings_wide_slider_height(kind, scale);
    if steam_launcher && matches!(kind, WideSliderKind::TextScale | WideSliderKind::ViewScale | WideSliderKind::AccessibilityViewScale) {
        base + 0.9 * primitives::sanitize_scale(scale)
    } else {
        base
    }
}

/// Draw the reference marker at Aurora's actual default step. Unlike Steam's
/// pictured value, Aurora's default is the left endpoint; the painter is
/// not a reset button and never changes the selectable range.
pub(super) fn settings_text_scale_default_marker(card: Rect, field: Rect, scale: f32) -> Option<[egui::Pos2; 3]> {
    let s = primitives::sanitize_scale(scale);
    let default = TEXT_SCALE_STEPS.iter()
        .position(|&pct| pct == accessibility::DEFAULT_UI_TEXT_SCALE_PCT)?;
    settings_scale_marker(card, field, s, default as f32 / (TEXT_SCALE_STEPS.len() - 1) as f32)
}

fn settings_scale_marker(card: Rect, field: Rect, s: f32, fraction: f32) -> Option<[egui::Pos2; 3]> {
    let guide = primitives::compute_sp_slider_geometry(field, fraction, s);
    if !guide.track.is_positive() {
        return None;
    }
    let tip = guide.handle_center - vec2(0.0, guide.handle_radius + 0.5 * s);
    let points = [tip + vec2(-6.1 * s, -6.3 * s), tip + vec2(6.1 * s, -6.3 * s), tip];
    points.iter().all(|&point| card.contains(point)).then_some(points)
}

fn accessibility_view_recommendation(card: Rect, field: Rect, scale: f32) -> Option<[egui::Pos2; 3]> {
    let s = primitives::sanitize_scale(scale);
    settings_scale_marker(card, field, s, super::account::view_slider_fraction(super::account::DEFAULT_BP_SCALE))
}

#[test]
fn w52_accessibility_view_marker_and_pointer_scope_use_real_shared_detents() {
    let kind = WideSliderKind::AccessibilityViewScale;
    let id = Id::unique(("bp-set-row", ACCESSIBILITY, "gen-scale"));
    let slider = WideSlider { kind, steps: SIZES.len(), enabled: true };
    assert!(!settings_wide_slider_can_edit(slider, false, None));
    assert!(!settings_wide_slider_can_edit(slider, false, Some(f32::NAN)));
    assert!(!settings_wide_slider_can_edit(slider, true, Some(0.2)));
    assert!(!settings_wide_slider_can_edit(WideSlider { enabled: false, ..slider }, false, Some(0.2)));
    let key = |visit, fraction| wide_slider_pointer_id(id, kind, visit, fraction);
    assert_ne!(key(7, Some(0.2)), key(8, Some(0.2)));
    assert_ne!(key(7, Some(0.2)), key(7, Some(0.4)));
    assert_ne!(key(7, Some(0.2)), key(7, None));
    for scale in [1.0, 1.25, 1.42, 1.5] {
        for width in [180.0, 540.0 * scale] {
            let card = Rect::from_min_size(pos2(20., 20.),
                vec2(width, settings_wide_slider_row_height(kind, scale, true)));
            let field = settings_wide_slider_track(card, kind, scale).0;
            assert_eq!(field, settings_wide_slider_track(card, WideSliderKind::ViewScale, scale).0);
            let marker = accessibility_view_recommendation(card, field, scale).unwrap();
            let expected = primitives::compute_sp_slider_geometry(field,
                super::account::view_slider_fraction(super::account::DEFAULT_BP_SCALE), scale);
            assert!(marker.into_iter().all(|p| card.contains(p)));
            assert!((marker[2].x - expected.handle_center.x).abs() < 1e-3);
            assert!(marker[2].y < expected.handle_center.y);
        }
    }
}

pub(super) fn settings_wide_slider_track(rect: Rect, kind: WideSliderKind, scale: f32) -> (Rect, bool) {
    let s = primitives::sanitize_scale(scale);
    if matches!(kind, WideSliderKind::Keyboard(_)) {
        return (keyboard_rails::geometry(rect,s).map_or(Rect::NOTHING,|g|g.field), false);
    }
    let pad = steam_skin_settings::settings_field_inset(rect.width(), s);
    let interior = (rect.width() - 2.0 * pad).max(0.0);
    if matches!(kind, WideSliderKind::HdrPreview { .. }) {
        // Keep the track below both measured captions and the optional note.
        let bottom = rect.bottom() - 8.0 * s;
        let field = Rect::from_min_max(pos2(rect.left() + pad, (bottom - 24.0 * s).max(rect.top())),
            pos2(rect.right() - pad, bottom));
        return (if field.is_positive() && field.is_finite() { field } else { Rect::NOTHING }, false);
    }
    if matches!(kind, WideSliderKind::Reader | WideSliderKind::Magnifier | WideSliderKind::NightTint(..)) {
        // Reader rows use the standard 250 x 24 right-aligned field inside
        // both card insets. Keep a real left-label allocation when narrow.
        if !rect.is_positive() || ![rect.left(), rect.right(), rect.top(), rect.bottom()].iter().all(|v| v.is_finite()) {
            return (Rect::NOTHING, false);
        }
        let width = (250.0 * s).min(interior * 0.48);
        let height = (24.0 * s).min(rect.height());
        let right = rect.right() - pad;
        return (Rect::from_center_size(pos2(right - width * 0.5, rect.center().y), vec2(width, height)), false);
    }
    // Compact windows should still get a real track, even when the icon cannot fit.
    let show_icon = kind == WideSliderKind::Brightness && interior >= 80.0 * s;
    // The shared slider geometry already insets the track by one thumb
    // radius (12px). Settings wants that inset once, not twice.
    let compact = matches!(kind, WideSliderKind::ColorVibrance | WideSliderKind::ColorTemperature | WideSliderKind::NightWarmth);
    let x0 = if compact { rect.right() - (250.0 * s).min(rect.width() * 0.48) }
        else { rect.left() + if show_icon { 32.0 * s } else { 0.0 } };
    let x1 = rect.right();
    let offset = if compact { 10.0 } else if kind == WideSliderKind::Brightness { 36.0 } else { 40.0 } * s;
    // The accessibility card grows above the track. Paint, pointer and
    // footer use this same shifted track rather than a second scale pass.
    let offset = offset + if kind == WideSliderKind::AccessibilityViewScale {
        (rect.height() - settings_wide_slider_row_height(kind, s, true)).max(0.0)
    } else { 0.0 };
    // Short cards must not produce an inverted track below the row. Keep the
    // reference offsets untouched on normal cards and slide the track up only if needed.
    let h = (28.0 * s).min(rect.height().max(0.0));
    let top = rect.top() + offset.min((rect.height() - h).max(0.0));
    let bottom = (top + h).min(rect.bottom());
    (Rect::from_min_max(pos2(x0, top), pos2(x1.max(x0), bottom)), show_icon)
}

// A Reader range is never an editable optimistic zero when its readback is
// absent. Other range kinds keep their original eligibility contract.
pub(super) fn settings_wide_slider_can_edit(slider: WideSlider, overlay: bool, fraction: Option<f32>) -> bool {
    if let WideSliderKind::Keyboard(kind)=slider.kind {
        return slider.enabled && !overlay && slider.steps==kind.steps().len()
            && fraction.is_some_and(|v|(0.0..=1.0).contains(&v));
    }
    if matches!(slider.kind, WideSliderKind::HdrPreview { .. }) {
        return slider.enabled && !overlay && slider.steps >= 2
            && fraction.is_some_and(|v| (0.0..=1.0).contains(&v));
    }
    if slider.kind == WideSliderKind::AccessibilityViewScale {
        return slider.enabled && !overlay && slider.steps == SIZES.len()
            && fraction.is_some_and(|v| (0.0..=1.0).contains(&v));
    }
    slider.enabled && !overlay && (!matches!(slider.kind, WideSliderKind::Reader | WideSliderKind::NightWarmth)
        || fraction.is_some_and(|v| v.is_finite()))
}

// NightWarmth's persisted K and the exact paint receipt must own the
// gesture for the same visit and wake. Other sliders keep their IDs.
fn night_warmth_pointer_id(id: Id, visit: u64, scope: (Option<&std::path::Path>, u64), wake: u64, fraction: Option<f32>) -> Id {
    id.with(("settings-night-warmth-range", visit, scope, wake, fraction.map(f32::to_bits)))
}

fn wide_slider_pointer_id(id: Id, kind: WideSliderKind, visit: u64, fraction: Option<f32>) -> Id {
    let range = id.with("settings-wide-range");
    // A later Display visit or changed draft cannot complete a previous drag.
    if let WideSliderKind::HdrPreview { generation, revision, wake } = kind {
        // Stable row focus; a different draft cannot receive this release.
        return range.with(("hdr-preview", visit, generation, revision, wake));
    }
    if let WideSliderKind::NightTint(revision, wake) = kind {
        return range.with((visit, revision, wake));
    }
    if matches!(kind, WideSliderKind::ViewScale | WideSliderKind::AccessibilityViewScale |
        WideSliderKind::TextScale | WideSliderKind::Magnifier) {
        // Display's text rail uses the generic Settings pointer lease; its
        // press must bind the exact visit and readback just like ViewScale.
        // Accessibility's dedicated scoped lease keeps its existing path.
        range.with((visit, fraction.map(f32::to_bits)))
    } else { range }
}

#[test]
fn w51_view_scale_drag_requires_same_visit_and_draft() {
    let id = Id::unique(("bp-set-row", DISPLAY, "gen-scale"));
    let key = |visit, fraction| wide_slider_pointer_id(id, WideSliderKind::ViewScale, visit, Some(fraction));
    assert_ne!(key(7, 0.2), key(8, 0.2));
    assert_ne!(key(7, 0.2), key(7, 0.4));
    assert_eq!(wide_slider_pointer_id(id, WideSliderKind::Brightness, 7, None), id.with("settings-wide-range"));
}

pub(super) fn settings_wide_slider_pick(slider: WideSlider, fraction: Option<f32>,
    field: Rect, scale: f32, x: f32) -> Option<usize> {
    if !settings_wide_slider_can_edit(slider, false, fraction) { return None; }
    let fraction = fraction.unwrap_or(0.0);
    let travel = primitives::compute_sp_slider_geometry(field, fraction, scale).track;
    settings_wide_slider_index(x, fraction, travel, slider.steps)
}

#[test]
fn w53_display_text_range_rejects_replaced_readback_and_visit_at_all_scales() {
    let rail = Id::unique(("bp-set-row", DISPLAY, "disp-acc-text-scale"));
    let key = |visit, readback: Option<f32>|
        wide_slider_pointer_id(rail, WideSliderKind::TextScale, visit, readback);
    assert_ne!(key(7, Some(0.5)), key(8, Some(0.5)));
    assert_ne!(key(7, Some(0.5)), key(7, Some(0.6)));
    assert_ne!(key(7, Some(0.5)), key(7, None));
    assert_eq!(key(7, Some(0.5)), key(7, Some(0.5)));

    for scale in [1.0, 1.42, 1.5] {
        for (new_visit, new_value, outside) in [
            (7, 125u8, false), (8, 125, false), (7, 130, false), (7, 125, true),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let row = Rect::from_min_size(pos2(60.0, 80.0), vec2(600.0, 100.0 * scale));
            let track = Rect::from_min_size(pos2(100.0, 100.0), vec2(520.0, 26.0 * scale));
            let clip = Rect::from_min_size(egui::Pos2::ZERO, vec2(850.0, 640.0));
            let touch = track.expand2(vec2(0.0, 10.0 * scale)).intersect(row).intersect(clip);
            let travel = primitives::compute_sp_slider_geometry(track, 0.5, scale).track;
            let end = pos2(travel.right(), travel.center().y);
            let button = |pressed| egui::Event::PointerButton {
                pos: end, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let slider = WideSlider { kind: WideSliderKind::TextScale, steps: TEXT_SCALE_STEPS.len(), enabled: true };
            let mut frames = vec![(vec![egui::Event::PointerMoved(end)], 7, 125), (vec![button(true)], 7, 125)];
            if outside { frames.push((vec![egui::Event::PointerMoved(pos2(end.x, 400.0))], 7, 125)); }
            frames.push((vec![button(false)], new_visit, new_value));
            let first_release = frames.len() - 1;
            // A rejected old contact must not consume a genuinely new drag.
            frames.extend([(vec![egui::Event::PointerMoved(end)], new_visit, new_value),
                (vec![button(true)], new_visit, new_value), (vec![button(false)], new_visit, new_value)]);
            let last_release = frames.len() - 1;
            let mut effects = Vec::new();
            for (frame, (events, visit, current)) in frames.into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                    let fraction = Some(f32::from(current - 100) / 50.0);
                    let id = wide_slider_pointer_id(rail, slider.kind, visit, fraction);
                    let body = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                        clip, reveal: std::cell::Cell::new(None) };
                    let reply = ui.interact(touch, id, egui::Sense::click_and_drag());
                    // Exact production generic wide-range pointer admission.
                    let accepted = body.pointer(ui, id, if body.visible(row, Some(track)) { touch } else { Rect::NOTHING },
                        Some(&reply), reply.clicked_by(egui::PointerButton::Primary) || reply.drag_stopped());
                    if accepted {
                        let pick = reply.interact_pointer_pos()
                            .and_then(|pos| settings_wide_slider_pick(slider, fraction, track, scale, pos.x))
                            .and_then(|index| TEXT_SCALE_STEPS.get(index).copied());
                        effects.push((frame, pick));
                    }
                });
                textures.finish(&mut out);
            }
            let first_admitted = new_visit == 7 && new_value == 125 && !outside;
            let mut expected = Vec::new();
            if first_admitted { expected.push((first_release, Some(150))); }
            expected.push((last_release, Some(150)));
            assert_eq!(effects, expected, "scale={scale} visit={new_visit} value={new_value} outside={outside}");
        }
    }
}

#[test]
fn w52_night_warmth_exact_kelvin_endpoints_and_pointer_scope_at_scaled_width() {
    let id = Id::unique("night-warmth-synthetic");
    let key = |visit, rev, wake, fraction| night_warmth_pointer_id(id, visit, (None, rev), wake, Some(fraction));
    let actual_fraction = 100.0 / 3800.0;
    let held = key(7, 90, 2, actual_fraction);
    assert_ne!(held, night_warmth_pointer_id(id, 7, (Some(std::path::Path::new("synthetic-profile")), 90), 2, Some(actual_fraction)));
    for newer in [key(8, 90, 2, actual_fraction), key(7, 91, 2, actual_fraction),
        key(7, 90, 3, actual_fraction), key(7, 90, 2, 0.0)] {
        assert_ne!(held, newer);
    }
    for scale in [1.0, 1.25, 1.42, 1.5] {
        for width in [360.0, 1000.0 * scale] {
            let kind = WideSliderKind::NightWarmth;
            let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(width, settings_wide_slider_height(kind, scale)));
            let (field, _) = settings_wide_slider_track(rect, kind, scale);
            let slider = WideSlider { kind, steps: 39, enabled: true };
            let thumb = primitives::compute_sp_slider_geometry(field, actual_fraction, scale);
            assert!(rect.contains_rect(field));
            assert!(thumb.handle_center.x > thumb.track.left());
            assert_eq!(settings_wide_slider_pick(slider, Some(actual_fraction), field, scale, field.left()), Some(0));
            assert_eq!(settings_wide_slider_pick(slider, Some(3700.0/3800.0), field, scale, field.right()), Some(38));
            assert_eq!(settings_wide_slider_pick(slider, Some(3699.0/3800.0), field, scale, field.right()), Some(38));
            assert_eq!(settings_wide_slider_pick(slider, Some(0.0), field, scale, field.left()), None);
            assert_eq!(settings_wide_slider_pick(slider, Some(1.0), field, scale, field.right()), None);
            assert_eq!(settings_wide_slider_pick(slider, Some(actual_fraction), field, scale, thumb.handle_center.x), None);
            assert!(!settings_wide_slider_can_edit(slider, true, Some(actual_fraction)));
            assert!(!settings_wide_slider_can_edit(slider, false, None));
        }
    }
}

#[test]
fn w52_night_drag_cannot_cross_receipts_wake_or_visits() {
    let id = Id::unique("night-synthetic");
    let key = |revision, wake, visit| wide_slider_pointer_id(id,
        WideSliderKind::NightTint(revision, wake), visit, Some(0.5));
    let held = key(1, 2, 3);
    for newer in [key(2, 2, 3), key(1, 3, 3), key(1, 2, 4)] {
        assert_ne!(held, newer);
    }
    for scale in [1.0, 1.5] {
        let kind = WideSliderKind::NightTint(1, 2);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, settings_wide_slider_height(kind, scale)));
        let (field, _) = settings_wide_slider_track(rect, kind, scale);
        let slider = WideSlider { kind, steps: 201, enabled: true };
        assert!(rect.contains_rect(field));
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, field.left()), Some(0));
        assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, field.right()), Some(200));
    }
}

#[test]
fn w52_magnifier_target_and_touch_steps_remain_inside_scaled_cards() {
    let slider = WideSlider { kind: WideSliderKind::Magnifier, steps: 3, enabled: true };
    let id = Id::new("synthetic-magnifier-range");
    let pointer = |visit, fraction| wide_slider_pointer_id(id, slider.kind, visit, Some(fraction));
    assert_ne!(pointer(1, 0.0), pointer(2, 0.0));
    assert_ne!(pointer(1, 0.0), pointer(1, 0.5));
    for scale in [1.0, 1.15, 1.3, 1.42, 1.5] {
        for width in [320.0, 1007.0 * scale] {
            let rect = Rect::from_min_size(pos2(20.0, 33.0), vec2(width, settings_wide_slider_height(slider.kind, scale)));
            let (field, _) = settings_wide_slider_track(rect, slider.kind, scale);
            assert!(rect.contains_rect(field));
            assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, scale, field.left()), Some(0));
            assert_eq!(settings_wide_slider_pick(slider, Some(0.0), field, scale, field.center().x), Some(1));
            assert_eq!(settings_wide_slider_pick(slider, Some(0.0), field, scale, field.right()), Some(2));
            assert!(!settings_wide_slider_can_edit(slider, true, Some(0.5)));
        }
    }
}

/// Inline controls share a compact right-aligned field. Display controls
/// reserve space for the current value between label and track.
fn paint_settings_inline_slider(p: &Painter, rect: Rect, slider: WideSlider, fraction: Option<f32>,
    label: &str, value: &str, focused: bool, scale: f32, steam_launcher: bool,
    motion: Option<primitives::SpSliderFocus>) -> Rect {
    let s = primitives::sanitize_scale(scale);
    let (field, _) = settings_wide_slider_track(rect, slider.kind, s);
    if !field.is_positive() { return field; }
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let left = rect.left() + steam_skin_settings::settings_field_inset(rect.width(), s);
    let mut label_width = (field.left() - left - 12.0 * s).max(0.0);
    let enabled = settings_wide_slider_can_edit(slider, false, fraction);
    let label_color = if enabled { steam_skin_settings::COLOR_SETTING_LABEL } else { SpPalette::GREYNEUTRAL_10 };
    let text_factor = if steam_launcher {
        crate::bigpicture::steam_ui::settings_paint::text_scale_factor(
            crate::bigpicture::steam_ui::settings_paint::settings_text_scale_pct(p.ctx()))
    } else { 1.0 };
    if matches!(slider.kind, WideSliderKind::Magnifier | WideSliderKind::NightTint(..)) {
        let font = w::font(16.0 * s * text_factor);
        let width = paint::text_width(&p, value, font.clone()).min(label_width);
        paint::line(&p, pos2(left + label_width, rect.center().y), Align2::RIGHT_CENTER,
            value, font, label_color, width);
        label_width = (label_width - width - 10.0 * s).max(0.0);
    }
    if label_width > 0.0 {
        paint::line(&p, pos2(left, rect.center().y), Align2::LEFT_CENTER, label,
            w::font(16.0 * s * text_factor), label_color, label_width);
    }
    let known = fraction.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
    if enabled {
        primitives::paint_sp_slider_control(&p, field, known.unwrap_or(0.0), None,
            focused, false, s, true, motion);
    } else {
        // The screenshot's disabled control keeps its readback at the same
        // position, with muted fill and a separate grey thumb. Do not fade
        // enabled blue ink or invent a thumb for an unknown reading.
        let geometry = primitives::compute_sp_slider_geometry(field, known.unwrap_or(0.0), s);
        if geometry.track.is_positive() {
            let rail = Rect::from_min_max(pos2(field.left(), geometry.track.top()),
                pos2(field.right(), geometry.track.bottom()));
            let radius = paint::radius(geometry.track_radius);
            p.rect_filled(rail, radius, SpPalette::SLIDER_TRACK_UNFILLED);
            if let Some(value) = known.filter(|_| geometry.active_fill.width() > 0.0) {
                let end = if value == 1.0 { rail.right() } else { geometry.handle_center.x };
                p.rect_filled(Rect::from_min_max(rail.min, pos2(end, rail.bottom())),
                    radius, SpPalette::GREYNEUTRAL_10);
            }
        }
        if known.is_some() && geometry.handle_radius > 0.0 {
            p.circle_filled(geometry.handle_center, geometry.handle_radius, SpPalette::GREYNEUTRAL_11);
        }
    }
    field
}

pub(super) fn paint_settings_sun(p: &Painter, center: egui::Pos2, s: f32, color: Color32) {
    p.circle_filled(center, 4.0 * s, color);
    let diagonal = std::f32::consts::FRAC_1_SQRT_2;
    for (x, y) in [
        (-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0),
        (-diagonal, -diagonal), (diagonal, -diagonal),
        (-diagonal, diagonal), (diagonal, diagonal),
    ] {
        let d = vec2(x, y) * s;
        p.line_segment([center + d * 6.2, center + d * 9.5], egui::Stroke::new(2.0 * s, color));
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_settings_wide_slider(
    p: &Painter, rect: Rect, slider: WideSlider, fraction: f32,
    label: &str, value: &str, note: &str, focused: bool, scale: f32, steam_launcher: bool,
) -> Rect {
    paint_settings_wide_slider_with_focus(p, rect, slider, Some(fraction), label, value, note, focused, scale, steam_launcher, None)
}

struct HdrRailCaption {
    label: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    note: Option<std::sync::Arc<egui::Galley>>,
    pad: f32,
    header: f32,
    height: f32,
}

impl HdrRailCaption {
    fn measure(p: &Painter, width: f32, scale: f32, text: f32, enabled: bool,
        label: &str, value: &str, note: &str) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pad = steam_skin_settings::settings_field_inset(width, s);
        let inner = (width - 2.0 * pad).max(1.0);
        let secondary = steam_skin_settings::COLOR_TEXT_SECONDARY;
        let ink = if enabled { steam_skin_settings::COLOR_SETTING_LABEL } else { secondary };
        let wrap = |s: &str, size, color, width: f32| {
            let mut job = egui::text::LayoutJob::simple(s.to_owned(), w::font(size), color, width.max(1.0));
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let value = wrap(value, 14.0*s*text, ink, inner*0.4);
        let label = wrap(label, 16.0*s*text, ink, inner - value.size().x - 8.0*s);
        let header = label.size().y.max(value.size().y);
        let note = (!note.is_empty()).then(|| wrap(note, 12.0*s*text, secondary, inner));
        let height = (8.0*s + header + note.as_ref().map_or(0.0, |n| 4.0*s+n.size().y)
            + 6.0*s + 24.0*s + 8.0*s).max(70.0*s);
        Self { label, value, note, pad, header, height }
    }
    fn paint(self, p: &Painter, rect: Rect, slider: WideSlider, fraction: Option<f32>, scale: f32,
        focused: bool, motion: Option<primitives::SpSliderFocus>) -> Rect {
        let s = primitives::sanitize_scale(scale);
        let mut p = p.with_clip_rect(p.clip_rect().intersect(rect));
        let top = rect.top() + 8.0*s;
        let left = rect.left() + self.pad;
        p.galley(pos2(left,top), self.label, Color32::WHITE);
        p.galley(pos2(rect.right()-self.pad-self.value.size().x,top), self.value, Color32::WHITE);
        if let Some(note) = self.note {
            p.galley(pos2(left,top+self.header+4.0*s), note, Color32::WHITE);
        }
        let (field, _) = settings_wide_slider_track(rect, slider.kind, s);
        if field.is_positive() && let Some(value) = fraction.filter(|v| v.is_finite()) {
            if !slider.enabled { p.set_opacity(0.45); }
            primitives::paint_sp_slider_control(&p, field, value, None, focused && slider.enabled,
                false, s, false, motion);
        }
        field
    }
}

#[test]
fn w53_hdr_rails_wrap_caption_and_keep_all_detents() {
    let kind = WideSliderKind::HdrPreview { generation: 2, revision: 7, wake: 3 };
    let id = Id::unique(("bp-set-row", DISPLAY, "disp-hdr-preview-ev"));
    let press = wide_slider_pointer_id(id, kind, 5, Some(0.5));
    for (generation, revision, wake, visit) in [(3,7,3,5), (2,8,3,5), (2,7,4,5), (2,7,3,6)] {
        assert_ne!(press, wide_slider_pointer_id(id,
            WideSliderKind::HdrPreview { generation, revision, wake }, visit, Some(0.5)));
    }
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut checks = Vec::new();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for (scale, text, width) in [(1.0, 1.0, 620.0), (1.42, 1.3, 310.0), (1.5, 1.5, 250.0)] {
            let face = HdrRailCaption::measure(ui.painter(), width, scale, text, true,
                "Advanced exposure / Exposition / Belichtung", "+1.25 EV",
                "Compresses near-gamut highlights; neutral white is unchanged.");
            let card = Rect::from_min_size(pos2(0.0,0.0),vec2(width,face.height));
            let (field, _) = settings_wide_slider_track(card, kind, scale);
            let text_bottom = card.top() + 8.0*scale + face.header
                + face.note.as_ref().map_or(0.0, |g| 4.0*scale + g.size().y);
            let room = width - 2.0*face.pad;
            checks.push(card.contains_rect(field) && field.is_positive() && text_bottom < field.top()
                && face.label.size().x + 8.0*scale + face.value.size().x <= room + 1.0
                && face.note.as_ref().is_some_and(|g| g.size().x <= room + 1.0));
            for steps in [17,7,21] {
                let rail = WideSlider { kind, steps, enabled: true };
                checks.push(settings_wide_slider_pick(rail, Some(0.5), field, scale, field.left()) == Some(0)
                    && settings_wide_slider_pick(rail, Some(0.5), field, scale, field.right()) == Some(steps-1)
                    && !settings_wide_slider_can_edit(rail, true, Some(0.5))
                    && !settings_wide_slider_can_edit(rail, false, None));
            }
        }
    });
    textures.finish(&mut out);
    assert_eq!(checks.len(), 12);
    assert!(checks.into_iter().all(|ok| ok));
}

/// Measured copy for the native Accessibility text rail. Measuring before
/// registration keeps the painted galleys and the input aperture in the same
/// coordinate space, including when the Settings body scrolls the row.
struct TextScaleFace {
    label: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    note: Option<std::sync::Arc<egui::Galley>>,
    limits: [std::sync::Arc<egui::Galley>; 2],
    pad: f32,
    header: f32,
    track_top: f32,
    height: f32,
}

impl TextScaleFace {
    fn measure(p: &Painter, width: f32, scale: f32, text: f32, enabled: bool,
        label: &str, value: &str, note: &str, limits: [&str; 2]) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pad = steam_skin_settings::settings_field_inset(width, s);
        let inner = (width - 2.0 * pad).max(1.0);
        let primary = steam_skin_settings::COLOR_TEXT_PRIMARY;
        let secondary = steam_skin_settings::COLOR_TEXT_SECONDARY;
        let label_ink = if enabled { steam_skin_settings::COLOR_SETTING_LABEL } else { secondary };
        let wrap = |value: &str, font, color, width: f32| {
            let mut job = egui::text::LayoutJob::simple(value.to_owned(), font, color, width.max(1.0));
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let value = wrap(value, w::font(12.0 * s * text), primary, inner * 0.40);
        let gap = if value.job.text.is_empty() { 0.0 } else { 8.0 * s };
        let label = wrap(label, w::font(16.0 * s * text), label_ink, inner - value.size().x - gap);
        let header = label.size().y.max(value.size().y);
        let note = (!note.is_empty()).then(|| wrap(note, w::font(12.0 * s * text), secondary, inner));
        let limits = limits.map(|caption|
            wrap(caption, w::font_semibold(10.75 * s * text), primary, inner * 0.48));
        let caps_height = limits[0].size().y.max(limits[1].size().y);
        // Reserve the space above the track used by the passive default mark;
        // growing the captions must not cover the hit area or its thumb.
        let upper = 12.0 * s + header + note.as_ref().map_or(0.0, |g| g.size().y + 4.0 * s);
        let track_top = (40.0 * s).max(upper + 8.0 * s);
        let height = settings_wide_slider_row_height(WideSliderKind::TextScale, s, true)
            .max(track_top + (28.0 + 3.0 + 11.6) * s + caps_height);
        Self { label, value, note, limits, pad, header, track_top, height }
    }

    fn track(&self, card: Rect, s: f32) -> Rect {
        let (legacy, _) = settings_wide_slider_track(card, WideSliderKind::TextScale, s);
        legacy.translate(vec2(0.0, card.top() + self.track_top - legacy.top()))
    }

    fn paint(self, p: &Painter, card: Rect, s: f32, focused: bool) {
        let p = p.with_clip_rect(card.intersect(p.clip_rect()));
        let left = card.left() + self.pad;
        let right = card.right() - self.pad;
        let top = card.top() + 12.0 * s;
        let ink = |at, align, galley: std::sync::Arc<egui::Galley>, color| {
            paint::line_galley(&p, at, align, &galley.job.text, galley.clone(), color);
        };
        ink(pos2(left, top), Align2::LEFT_TOP, self.label, steam_skin_settings::COLOR_SETTING_LABEL);
        if focused {
            ink(pos2(right, top), Align2::RIGHT_TOP, self.value, steam_skin_settings::COLOR_TEXT_PRIMARY);
        }
        if let Some(note) = self.note {
            ink(pos2(left, top + self.header + 4.0 * s), Align2::LEFT_TOP, note, steam_skin_settings::COLOR_TEXT_SECONDARY);
        }
        let [smaller, larger] = self.limits;
        let bottom = card.bottom() - 11.6 * s;
        ink(pos2(left, bottom), Align2::LEFT_BOTTOM, smaller, steam_skin_settings::COLOR_TEXT_PRIMARY);
        ink(pos2(right, bottom), Align2::RIGHT_BOTTOM, larger, steam_skin_settings::COLOR_TEXT_PRIMARY);
    }
}

#[test]
fn m45v_accessibility_text_scale_paints_full_ink_with_scaled_endpoints() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    for lang in [i18n::Lang::French, i18n::Lang::Russian, i18n::Lang::Spanish,
        i18n::Lang::SimplifiedChinese]
    {
        crate::builtin::with_language(lang, || {
            let title = t!("UI Text Scale");
            let limits = [t!("Smaller text"), t!("Larger text")];
            for (view, text) in [(1.0, 1.0), (1.0, 1.5), (1.25, 1.5),
                (1.42, 1.0), (1.42, 1.5), (1.5, 1.0), (1.5, 1.5)]
            {
                for width in [190.0, 520.0] {
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 540.0));
                    let mut drawn = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let p = ui.painter();
                        let face = TextScaleFace::measure(p, width, view, text, true, title, "150%", "", limits);
                        let card = Rect::from_min_size(pos2(30.0, 40.0), vec2(width, face.height));
                        let track = face.track(card, view);
                        assert!(card.contains_rect(track));
                        assert!((track.width() - width).abs() < 0.001 && (track.height() - 28.0 * view).abs() < 0.001);
                        let slider = WideSlider { kind: WideSliderKind::TextScale, steps: TEXT_SCALE_STEPS.len(), enabled: true };
                        let painted = paint_settings_wide_slider_with_face(p, card, slider, Some(1.0),
                            title, "150%", "", true, view, true, None, Some((face, track)));
                        assert_eq!(painted, track);
                        drawn = Some((card, track));
                    });
                    textures.finish(&mut out);
                    let (card, track) = drawn.unwrap();
                    let find = |text: &str, font: f32| {
                        let (glyph, clip) = out.shapes.iter().find_map(|shape| {
                            if let egui::Shape::Text(glyph) = &shape.shape
                                && glyph.galley.job.text == text { Some((glyph, shape.clip_rect)) }
                            else { None }
                        }).expect("actual painted Galley");
                        assert!(!glyph.galley.elided, "{lang:?}: {text} was elided");
                        assert!(glyph.galley.job.sections.iter()
                            .all(|section| (section.format.font_id.size - font).abs() < 0.001));
                        let ink = glyph.galley.rect.translate(glyph.pos.to_vec2());
                        assert!(clip.expand(0.5).contains_rect(ink) && card.expand(0.5).contains_rect(ink));
                        ink
                    };
                    let title = find(title, 16.0 * view * text);
                    let lower = find(limits[0], 10.75 * view * text);
                    let upper = find(limits[1], 10.75 * view * text);
                    assert!(title.bottom() < track.top() && track.bottom() <= lower.top().min(upper.top()));
                    assert!(lower.right() <= upper.left());
                }
            }
        });
    }
}

#[test]
fn m45v_measured_text_rail_retires_old_contacts_and_accepts_one_fresh_release() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(750.0, 490.0));
    let range = Id::new("m45v-measured-text-rail");
    let edge = |pos, seq, down| {
        let touch = Event::Touch { device_id: TouchDeviceId(8), id: TouchId(seq), pos,
            phase: if down { TouchPhase::Start } else { TouchPhase::End }, force: None };
        let button = Event::PointerButton { pos, button: PointerButton::Primary, pressed: down,
            modifiers: Modifiers::NONE };
        if down { vec![touch, Event::PointerMoved(pos), button] }
        else { vec![touch, button, Event::PointerGone] }
    };
    let mut frame = |s: f32, text: f32, is_clipped: bool, cover: bool, events| {
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            events, ..Default::default() }, |ui| {
            let face = TextScaleFace::measure(ui.painter(), 190.0, s, text, true,
                "Taille du texte de l’interface", "150%", "", ["Texte plus petit", "Texte plus grand"]);
            let card = Rect::from_min_size(pos2(30.0, 40.0), vec2(190.0, face.height));
            let track = face.track(card, s);
            let clip = if is_clipped {
                Rect::from_min_max(card.min, pos2(card.right(), track.center().y))
            } else { screen };
            let clip = clip.intersect(ui.clip_rect());
            let touch = track.expand2(vec2(0.0, 10.0 * s)).intersect(card).intersect(clip);
            let body = W21BodyInput { native: true, active: !cover, scrolling: false, direction: None,
                clip, reveal: std::cell::Cell::new(None) };
            let scope = (!cover).then(|| Id::new(("appearance", s.to_bits(), text.to_bits())));
            let picked = accessibility_rail_release(&body, ui, range, (card, track, touch), clip, scope);
            face.paint(ui.painter(), card, s, true);
            result = Some((track, picked));
        });
        textures.finish(&mut out);
        result.expect("native measured text rail")
    };
    let (track, _) = frame(1.42, 1.5, false, false, vec![]);
    let at = pos2(track.left() + track.width() * 0.25, track.center().y);
    for (seq, geometry_change, clipped, covered) in [(1, false, true, false),
        (2, false, false, true), (3, true, false, false)]
    {
        assert_eq!(frame(1.42, 1.5, false, false, vec![Event::PointerMoved(at)]).1, None);
        assert_eq!(frame(1.42, 1.5, false, false, edge(at, seq, true)).1, None);
        let (s, text) = if geometry_change { (1.5, 1.0) } else { (1.42, 1.5) };
        assert_eq!(frame(s, text, clipped, covered, vec![]).1, None);
        assert_eq!(frame(1.42, 1.5, false, false, edge(at, seq, false)).1, None,
            "a clipped, covered or resized contact must not be replayed");
    }
    assert_eq!(frame(1.42, 1.5, false, false, vec![Event::PointerMoved(at)]).1, None);
    assert_eq!(frame(1.42, 1.5, false, false, edge(at, 4, true)).1, None);
    assert_eq!(frame(1.42, 1.5, false, false, edge(at, 4, false)).1, Some(at));
    assert_eq!(frame(1.42, 1.5, false, false, vec![]).1, None);
}

struct AccessibilityScaleFace {
    label: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    note: Option<std::sync::Arc<egui::Galley>>,
    recommended: std::sync::Arc<egui::Galley>,
    limits: [std::sync::Arc<egui::Galley>; 2],
    pad: f32,
    header: f32,
    recommendation_in_header: bool,
    height: f32,
}

impl AccessibilityScaleFace {
    fn measure(p: &Painter, width: f32, scale: f32, text: f32, enabled: bool,
        label: &str, value: &str, note: &str) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pad = steam_skin_settings::settings_field_inset(width, s);
        let inner = (width - 2.0 * pad).max(1.0);
        let primary = steam_skin_settings::COLOR_TEXT_PRIMARY;
        let secondary = steam_skin_settings::COLOR_TEXT_SECONDARY;
        let label_color = if enabled { steam_skin_settings::COLOR_SETTING_LABEL } else { secondary };
        let wrap = |value: &str, font, color, width: f32| {
            let mut job = egui::text::LayoutJob::simple(value.to_owned(), font, color, width.max(1.0));
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        };
        let value = wrap(value, w::font(12.0 * s * text), primary, inner * 0.40);
        let label = wrap(label, w::font(16.0 * s * text), label_color,
            inner - value.size().x - 8.0 * s);
        let header = label.size().y.max(value.size().y);
        let note = (!note.is_empty()).then(|| wrap(note, w::font(12.0 * s * text), secondary, inner));
        let caption_font = w::font_semibold(10.75 * s * text);
        let limits = [SIZES[0], SIZES[SIZES.len() - 1]].map(|size| p.layout_no_wrap(
            format!("{}%", (size * 100.0).round() as u32), caption_font.clone(), primary));
        let caption = format!("{}: {}%", t!("Recommended"), (super::account::DEFAULT_BP_SCALE * 100.0).round() as u32);
        let recommendation = p.layout_no_wrap(caption.clone(), caption_font.clone(), secondary);
        let edge = limits[0].size().x.max(limits[1].size().x);
        let recommendation_in_header = recommendation.size().x + 2.0 * (edge + 5.0 * s) > inner;
        let recommended = if recommendation_in_header {
            wrap(&caption, caption_font, secondary, inner)
        } else { recommendation };
        let upper = header + note.as_ref().map_or(0.0, |g| g.size().y + 4.0 * s)
            + if recommendation_in_header { recommended.size().y + 4.0 * s } else { 0.0 };
        // Extend only the header when measured text needs more room.
        let extra = (upper - 20.0 * s).max(0.0);
        let height = settings_wide_slider_row_height(WideSliderKind::AccessibilityViewScale, s, true) + extra;
        Self { label, value, note, recommended, limits, pad, header, recommendation_in_header, height }
    }

    fn paint(self, p: &Painter, card: Rect, field: Rect, s: f32) {
        let p = p.with_clip_rect(card.intersect(p.clip_rect()));
        let left = card.left() + self.pad;
        let right = card.right() - self.pad;
        let top = card.top() + 12.0 * s;
        p.galley(pos2(left, top), self.label, steam_skin_settings::COLOR_SETTING_LABEL);
        p.galley(pos2(right - self.value.size().x, top), self.value, steam_skin_settings::COLOR_TEXT_PRIMARY);
        let mut y = top + self.header;
        if let Some(note) = self.note {
            y += 4.0 * s;
            let height = note.size().y;
            p.galley(pos2(left, y), note, steam_skin_settings::COLOR_TEXT_SECONDARY);
            y += height;
        }
        let bottom = card.bottom() - 5.0 * s;
        if self.recommendation_in_header {
            p.galley(pos2(left, y + 4.0 * s), self.recommended, steam_skin_settings::COLOR_TEXT_SECONDARY);
        } else {
            p.galley(pos2(card.center().x - self.recommended.size().x * 0.5,
                bottom - self.recommended.size().y), self.recommended, steam_skin_settings::COLOR_TEXT_SECONDARY);
        }
        let [min, max] = self.limits;
        p.galley(pos2(left, bottom - min.size().y), min, steam_skin_settings::COLOR_TEXT_PRIMARY);
        p.galley(pos2(right - max.size().x, bottom - max.size().y), max, steam_skin_settings::COLOR_TEXT_PRIMARY);
        if let Some(points) = accessibility_view_recommendation(card, field, s) {
            p.add(egui::Shape::convex_polygon(points.into(), steam_skin_settings::COLOR_TEXT_SECONDARY, egui::Stroke::NONE));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_accessibility_scale_card_retains_numbers_and_track_at_measured_scales() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    for (view, text, shown) in [(1.0, 1.0, "100%"), (1.42, 1.0, "142%"),
        (1.5, 1.0, "150%"), (1.42, 1.5, "142%"), (1.0, 1.42, "100%")]
    {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 840.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let shown_label = "Escalado de la interfaz con una etiqueta traducida muy larga";
            let shown_note = "La escala de la interfaz cambia el diseño sin sustituir el tamaño del texto.";
            let kind = WideSliderKind::AccessibilityViewScale;
            let normal = AccessibilityScaleFace::measure(p, 1100.0, view, text, true, shown_label, shown, "");
            assert_eq!(normal.label.rows.len(), 1);
            let factor = AccessibilityScaleFace::measure(p, 1100.0, view, 1.0, true, shown_label, shown, "");
            let base_font = factor.label.job.sections[0].format.font_id.size;
            let painted_font = normal.label.job.sections[0].format.font_id.size;
            assert!((base_font - 16.0 * view).abs() < 1e-4);
            assert!((painted_font - base_font * text).abs() < 1e-4);
            let face = AccessibilityScaleFace::measure(p, 168.0, view, text, true, shown_label, shown, shown_note);
            assert!(face.label.rows.len() > 1 && face.note.as_ref().unwrap().rows.len() > 1);
            assert!(face.height > normal.height);
            assert_eq!(face.value.job.text, shown);
            assert_eq!(face.limits[0].job.text, "85%");
            assert_eq!(face.limits[1].job.text, "150%");
            assert!(face.recommended.job.text.ends_with("100%"));
            let card = Rect::from_min_size(pos2(80.0, 50.0), vec2(168.0, face.height));
            let field = settings_wide_slider_track(card, kind, view).0;
            assert!(card.contains_rect(field));
            // Short-window follow and directed input use the same aperture:
            // the tall card need not fit, but the actual track must.
            let short = Rect::from_min_size(pos2(card.left(), card.top()),
                vec2(card.width(), 36.0 * view));
            assert_eq!(w21_body_target(card, Some(field), short), Some(field));
            assert!(!w21_body_visible(card, Some(field), short));
            let delta = vec2(0.0, short.center().y - field.center().y);
            assert!(w21_body_visible(card.translate(delta), Some(field.translate(delta)), short));
            let recommendation = accessibility_view_recommendation(card, field, view).unwrap();
            let header_bottom = card.top() + 12.0 * view + face.header
                + face.note.as_ref().map_or(0.0, |g| g.size().y + 4.0 * view)
                + if face.recommendation_in_header { face.recommended.size().y + 4.0 * view } else { 0.0 };
            assert!(header_bottom < recommendation[0].y);
            assert!(field.bottom() <= card.bottom() - 5.0 * view
                - face.limits[0].size().y.max(face.limits[1].size().y));
            let selected = primitives::compute_sp_slider_geometry(
                field, super::account::view_slider_fraction(view), view);
            let persisted_default = primitives::compute_sp_slider_geometry(
                field, super::account::view_slider_fraction(super::account::DEFAULT_BP_SCALE), view);
            assert!((recommendation[2].x - persisted_default.handle_center.x).abs() < 1e-4);
            assert_eq!(selected.handle_center.x == recommendation[2].x, view == 1.0);
            let slider = WideSlider { kind, steps: SIZES.len(), enabled: true };
            assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, view, field.left()), Some(0));
            assert_eq!(settings_wide_slider_pick(slider, Some(0.5), field, view, field.right()), Some(SIZES.len() - 1));
            assert!(settings_wide_slider_pick(slider, Some(1.0), field, view, field.right()).is_none());
            face.paint(p, card, field, view);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().filter(|shape| matches!(shape.shape, egui::Shape::Text(_))).count() >= 6);
    }
}


fn accessibility_scale_text(p: &Painter) -> f32 {
    use crate::bigpicture::steam_ui::settings_paint;
    settings_paint::text_scale_factor(settings_paint::settings_text_scale_pct(p.ctx()))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_settings_wide_slider_with_focus(
    p: &Painter, rect: Rect, slider: WideSlider, fraction: Option<f32>,
    label: &str, value: &str, note: &str, focused: bool, scale: f32, steam_launcher: bool,
    motion: Option<primitives::SpSliderFocus>,
) -> Rect {
    paint_settings_wide_slider_with_face(p, rect, slider, fraction, label, value, note,
        focused, scale, steam_launcher, motion, None)
}

#[allow(clippy::too_many_arguments)]
fn paint_settings_wide_slider_with_face(
    p: &Painter, rect: Rect, slider: WideSlider, fraction: Option<f32>,
    label: &str, value: &str, note: &str, focused: bool, scale: f32, steam_launcher: bool,
    motion: Option<primitives::SpSliderFocus>,
    text_face: Option<(TextScaleFace, Rect)>,
) -> Rect {
    // Same pointer/dpad detents as Display, but only Accessibility owns
    // the reference recommendation. Its paint never changes either setting.
    let accessibility_view = slider.kind == WideSliderKind::AccessibilityViewScale;
    let slider = if accessibility_view { WideSlider { kind: WideSliderKind::ViewScale, ..slider } } else { slider };
    if matches!(slider.kind, WideSliderKind::Reader | WideSliderKind::Magnifier | WideSliderKind::NightTint(..)) {
        return paint_settings_inline_slider(p, rect, slider, fraction, label, value, focused, scale, steam_launcher, motion);
    }
    let s = primitives::sanitize_scale(scale);
    let geometry_kind = if accessibility_view { WideSliderKind::AccessibilityViewScale } else { slider.kind };
    let (track, show_icon) = text_face.as_ref().map_or_else(
        || settings_wide_slider_track(rect, geometry_kind, s), |(_, track)| (*track, false));
    let pad = steam_skin_settings::settings_field_inset(rect.width(), s);
    let left = rect.left() + pad;
    let right = rect.right() - pad;
    let inner = (right - left).max(0.0);
    // Endpoint handles touch the card edge. Let their rim and focus pop use
    // the Display pane's horizontal gutter, still clipped by its viewport.
    // Labels, vertical clipping, thumb travel and hit targets stay unchanged.
    let track_clip = if steam_launcher && matches!(slider.kind, WideSliderKind::ViewScale | WideSliderKind::TextScale) {
        rect.expand2(vec2(12.0 * s, 0.0))
    } else {
        rect
    };
    let mut track_p = p.with_clip_rect(track_clip);
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let pos_y = rect.top() + 12.0 * s;
    let label_color = if slider.enabled {
        steam_skin_settings::COLOR_SETTING_LABEL
    } else {
        steam_skin_settings::COLOR_TEXT_SECONDARY
    };
    let status = if !note.is_empty() { note }
        else if focused || slider.kind == WideSliderKind::ViewScale { value } else { "" };
    let text_factor = if steam_launcher && matches!(slider.kind, WideSliderKind::TextScale | WideSliderKind::ViewScale) {
        let pct = crate::bigpicture::steam_ui::settings_paint::settings_text_scale_pct(p.ctx());
        crate::bigpicture::steam_ui::settings_paint::text_scale_factor(pct)
    } else { 1.0 };
    let compact = matches!(slider.kind, WideSliderKind::ColorVibrance | WideSliderKind::ColorTemperature | WideSliderKind::NightWarmth);
    let status_width = if status.is_empty() || compact { 0.0 } else { inner * 0.40 };
    let measured_accessibility = steam_launcher && accessibility_view;
    if !measured_accessibility && text_face.is_none() {
        paint::line(
            &p, pos2(left, pos_y), Align2::LEFT_TOP, label, w::font(16.0 * s * text_factor),
            label_color, if compact { (track.left() - left - 8.0*s).max(0.0) }
                else { (inner - status_width - if status_width > 0.0 { 8.0 * s } else { 0.0 }).max(0.0) },
        );
        if status_width > 0.0 {
            paint::line(
                &p, pos2(right, pos_y), Align2::RIGHT_TOP, status, w::font(12.0 * s * text_factor),
                steam_skin_settings::COLOR_TEXT_PRIMARY, status_width,
            );
        }
    }
    if show_icon {
        paint_settings_sun(&p, pos2(left + 9.5 * s, track.center().y), s, label_color);
    }
    if track.is_positive() {
        if !slider.enabled && (slider.kind == WideSliderKind::Brightness
            || ((slider.kind == WideSliderKind::TextScale || accessibility_view) && fraction.is_none())) {
            let geometry = primitives::compute_sp_slider_geometry(track, fraction.unwrap_or(0.0), s);
            if geometry.track.is_positive() {
                track_p.rect_filled(geometry.track, paint::radius(geometry.track_radius),
                    steam_skin_settings::COLOR_DIVIDER);
            }
            // The locked thumb can show a measured position, but never a
            // made-up percentage while the platform has no reading.
            if fraction.is_some() && geometry.handle_radius > 0.0 {
                track_p.circle_filled(geometry.handle_center, geometry.handle_radius,
                    steam_skin_settings::COLOR_TEXT_SECONDARY);
            }
        } else {
            if !slider.enabled {
                track_p.set_opacity(0.45);
            }
            primitives::paint_sp_slider_control(
                &track_p, track, fraction.unwrap_or(0.0), None, focused && slider.enabled, false, s, false, motion,
            );
        }
    }
    if compact {
        let (low, high) = match slider.kind {
            WideSliderKind::NightWarmth => (t!("Cooler"), t!("Warmer")),
            WideSliderKind::ColorVibrance => (t!("Min"), t!("Max")),
            _ => ("", ""),
        };
        let y = rect.bottom() - 9.0*s;
        paint::line(&p, pos2(track.left()+12.0*s, y), Align2::LEFT_BOTTOM, low, w::font(11.0*s), label_color, track.width()*0.42);
        paint::line(&p, pos2(track.right()-12.0*s, y), Align2::RIGHT_BOTTOM, high, w::font(11.0*s), label_color, track.width()*0.42);
        if slider.kind == WideSliderKind::ColorTemperature {
            paint::line(&p, pos2(track.center().x, y), Align2::CENTER_BOTTOM, value, w::font(11.0*s), label_color, track.width());
        }
    }
    if measured_accessibility {
        AccessibilityScaleFace::measure(&p, rect.width(), s, accessibility_scale_text(&p),
            slider.enabled, label, value, note).paint(&p, rect, track, s);
    }
    if slider.kind == WideSliderKind::ViewScale && !measured_accessibility {
        let y = rect.bottom() - 11.6 * s;
        for (align, x, size) in [
            (Align2::LEFT_BOTTOM, left, SIZES[0]),
            (Align2::RIGHT_BOTTOM, right, SIZES[SIZES.len() - 1]),
        ] {
            let caption = format!("{}%", (size * 100.0).round() as u32);
            paint::line(&p, pos2(x, y), align, &caption, w::font_semibold(10.75 * s),
                steam_skin_settings::COLOR_TEXT_PRIMARY, inner * 0.48);
        }
    }
    if slider.kind == WideSliderKind::TextScale {
        if steam_launcher && slider.enabled
            && let Some(points) = settings_text_scale_default_marker(rect, track, s)
        {
            p.add(egui::Shape::convex_polygon(points.into(),
                steam_skin_settings::COLOR_TEXT_SECONDARY, egui::Stroke::NONE));
        }
        if let Some((face, _)) = text_face {
            face.paint(&p, rect, s, focused);
            return track;
        }
        let (bottom_pad, font) = if steam_launcher {
            (11.6, w::font_semibold(10.75 * s))
        } else {
            (9.0, w::font(11.0 * s))
        };
        let y = rect.bottom() - bottom_pad * s;
        for (align, x, label) in [
            (Align2::LEFT_BOTTOM, left, t!("Smaller text")),
            (Align2::RIGHT_BOTTOM, right, t!("Larger text")),
        ] {
            paint::line(&p, pos2(x, y), align, label, font.clone(),
                steam_skin_settings::COLOR_TEXT_PRIMARY, inner * 0.48);
        }
    }
    track
}

pub(super) fn osk_position_dropdown_root(bp: &BigPicture) -> bool {
    bp.is_steam_skin() && keyboard_settings_root(bp)
}

pub(super) fn keyboard_settings_root(bp: &BigPicture) -> bool {
    matches!(bp.page(), Page::Settings)
        && bp.settings.section == KEYBOARD
        && !bp.osk_open()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && !bp.pin_modal_open()
        && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()
        && !covering_modal_active(bp)
}

pub(super) fn restore_osk_position_row_focus(bp: &mut BigPicture) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == KEYBOARD {
        let id = osk_position_dropdown::root_focus_id();
        bp.focus.redirect_direction(id);
        bp.settings.last_focus = Some(id);
        bp.settings.pending_step = None;
    }
}

#[cfg(test)]
pub(super) fn try_open_osk_position_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
) -> bool {
    let visit = osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx);
    open_painted_osk_position_row(bp, ctx, key, visible, activated, visit)
}

fn open_painted_osk_position_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
    visit: osk_position_dropdown::PositionPrefsVisit,
) -> bool {
    if key != osk_position_dropdown::ROW_KEY || !visible || !activated
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
        || visit != osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx)
    {
        return false;
    }
    let eligible = osk_position_dropdown_root(bp) && crate::bigpicture::handoff::focused(ctx);
    if !eligible || ctx.viewport_id() != egui::ViewportId::ROOT {
        return false;
    }
    osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx).publish(ctx);
    let live = bp.settings.osk_prefs.position;
    if !bp.settings.osk_position_dropdown.open_position(ctx, live, visit) {
        return false;
    }
    restore_osk_position_row_focus(bp);
    true
}

pub(super) fn consume_osk_position_back(bp: &mut BigPicture) -> bool {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_position_dropdown.cancel_from_host() {
        return false;
    }
    restore_osk_position_row_focus(bp);
    true
}

pub(super) fn restore_osk_theme_row_focus(bp: &mut BigPicture) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == KEYBOARD {
        let id = osk_position_dropdown::theme_root_focus_id();
        bp.focus.redirect_direction(id);
        bp.settings.last_focus = Some(id);
        bp.settings.pending_step = None;
    }
}

pub(super) fn try_open_osk_theme_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
) -> bool {
    if key != osk_position_dropdown::THEME_ROW_KEY || !visible || !activated
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
    {
        return false;
    }
    let eligible = osk_position_dropdown_root(bp) && crate::bigpicture::handoff::focused(ctx);
    let live = bp.settings.osk_prefs.theme;
    osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx).publish(ctx);
    if !bp.settings.osk_theme_dropdown.open(ctx, eligible, live) {
        return false;
    }
    restore_osk_theme_row_focus(bp);
    true
}

pub(super) fn consume_osk_theme_back(bp: &mut BigPicture) -> bool {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_theme_dropdown.cancel_from_host() {
        return false;
    }
    restore_osk_theme_row_focus(bp);
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListedChoiceOrigin {
    pub(super) section: usize,
    pub(super) row: Id,
    pub(super) title: String,
    pub(super) value: String,
    pub(super) options: ChoiceOptions,
}

/// Identify genuine host settings by section and stable ID, never localized titles.
pub(super) fn gap4_menu(section: usize, id: Id) -> Option<crate::bigpicture::steam_ui::gap5_geometry::Menu> {
    use crate::bigpicture::steam_ui::gap5_geometry::Menu;
    [(SYSTEM, "gen-lang", Menu::Language), (DISPLAY, "disp-resolution", Menu::Resolution),
        (DISPLAY, "disp-dock-mode", Menu::Resolution), (DISPLAY, "disp-max-game-resolution", Menu::Resolution)].into_iter()
        .find(|(s, key, _)| section == *s && id == Id::unique(("bp-set-row", *s, *key)))
        .map(|(_, _, menu)| menu)
}

/// The reference's color launcher precedes the resolution group; move the actual
/// action, not a synthetic lookalike. Expanded color controls travel together.
pub(super) fn gap4_display_order(rows: &mut Vec<Row>) {
    // An unobserved mode is an inert Unknown choice, with the same
    // row identity and group position as the observed Automatic toggle.
    let is_auto_resolution = |row: &Row| matches!(row,
        Row::Toggle { key, .. } | Row::Choice { key, .. } if key == "disp-auto-resolution");
    if !rows.iter().any(is_auto_resolution)
        || !rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE)) {
        return;
    }
    let (colors, mut rest): (Vec<_>, _) = std::mem::take(rows).into_iter().partition(|r|
        matches!(r, Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE) || display_color_group_member(r));
    let at = rest.iter().position(is_auto_resolution).unwrap();
    rest.splice(at..at, colors);
    *rows = rest;
}

// One transient, same-ticket physical-mode preview. Saved display policy is
// owned by C10 and its independent guardian, never by this page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModePreviewTerminal { Kept, Restored, Failed, Replaced, Unverified }

pub(super) struct ModePreviewUi {
    generation: u64, connector: String, ticket: u64, original: dock_profile::OutputMode,
    target: Option<dock_profile::OutputMode>, original_auto: bool, deadline: std::time::Instant,
    opened_frame: u64, seen_ticket: bool, pub(super) confirm_requested: bool, cancel_requested: bool,
    cancel_sent: bool, next_cancel: std::time::Instant, detached: bool,
    selected_keep: bool, pointer_target: Option<bool>, layout_key: Option<(Rect,u32)>,
    notice: Option<String>,
}
impl ModePreviewUi {
    pub(super) fn new(snap: &dock_profile::ModeSnapshot, target: Option<dock_profile::OutputMode>,
        ticket: u64, now: std::time::Instant, frame: u64) -> Option<Self> {
        if ticket == 0 { return None; }
        Some(Self { generation:snap.generation, connector:snap.connector.clone(), ticket, original:snap.current?,
            target, original_auto:snap.automatic, deadline:now+std::time::Duration::from_secs(15), opened_frame:frame,
            seen_ticket:false, confirm_requested:false, cancel_requested:false, cancel_sent:false, next_cancel:now,
            detached:false, selected_keep:false, pointer_target:None, layout_key:None, notice:None })
    }
    pub(super) fn saved_snapshot(&self, snap: &dock_profile::ModeSnapshot) -> dock_profile::ModeSnapshot {
        let mut saved=snap.clone();
        if snap.generation == self.generation && snap.connector == self.connector {
            // Candidate/current readback appears in the preview dialog. The
            // background selector retains the previous confirmed preference
            // until the same-ticket finalized receipt closes this preview.
            saved.current=Some(self.original); saved.automatic=self.original_auto;
            saved.phase=dock_profile::ModePhase::Applying;
            saved.detail=t!("External display preview in progress.").into();
        }
        saved
    }
    pub(super) fn same_scope(&self, snap: &dock_profile::ModeSnapshot) -> bool {
        snap.generation == self.generation && snap.connector == self.connector && snap.ticket == Some(self.ticket)
    }
    fn exact_target(&self, snap: &dock_profile::ModeSnapshot) -> bool {
        self.same_scope(snap) && snap.automatic == self.target.is_none()
            && snap.current.is_some_and(|m| m.width>0 && m.height>0 && m.mhz>0 && snap.modes.contains(&m)
                && self.target.is_none_or(|target| target == m))
    }
    pub(super) fn can_keep(&self, snap: &dock_profile::ModeSnapshot, now: std::time::Instant) -> bool {
        !self.detached && !self.confirm_requested && !self.cancel_requested && now < self.deadline
            && snap.phase == dock_profile::ModePhase::Preview && snap.remaining_ms>0 && self.exact_target(snap)
    }
    pub(super) fn terminal(&self, snap: &dock_profile::ModeSnapshot, now: std::time::Instant) -> Option<ModePreviewTerminal> {
        use dock_profile::ModePhase::*;
        if snap.generation != 0 && (snap.generation != self.generation || snap.connector != self.connector
            || self.seen_ticket && snap.ticket.is_some_and(|t| t != self.ticket)) { return Some(ModePreviewTerminal::Replaced); }
        if self.same_scope(snap) {
            match snap.phase {
                Confirmed if snap.remaining_ms == 0 => return Some(if self.confirm_requested && self.exact_target(snap) {
                    ModePreviewTerminal::Kept } else { ModePreviewTerminal::Unverified }),
                Reverted => return Some(if snap.current == Some(self.original) && snap.modes.contains(&self.original) {
                    ModePreviewTerminal::Restored } else { ModePreviewTerminal::Unverified }),
                Failed => return Some(ModePreviewTerminal::Failed),
                _ => {}
            }
        }
        // A lost UI link must not claim rollback. The independent 15s guard
        // retains authority; retire the unresolved overlay after bounded grace.
        (now >= self.deadline+std::time::Duration::from_secs(2)).then_some(ModePreviewTerminal::Unverified)
    }
    pub(super) fn should_cancel(&self, scope_valid: bool, focused: bool, foreground: bool, back: bool, now: std::time::Instant) -> bool {
        self.cancel_requested || !scope_valid || !focused || !foreground || back || now >= self.deadline
    }
    fn request_cancel(&mut self, snap: &dock_profile::ModeSnapshot, now: std::time::Instant) {
        self.cancel_requested=true; self.selected_keep=false; self.pointer_target=None;
        if self.cancel_sent || now < self.next_cancel || snap.generation != 0 &&
            (snap.generation != self.generation || snap.connector != self.connector
                || self.seen_ticket && snap.ticket.is_some_and(|t| t != self.ticket)) { return; }
        self.next_cancel=now+std::time::Duration::from_millis(200);
        match dock_profile::cancel_preview(self.ticket) {
            Ok(()) => { self.cancel_sent=true; self.notice=None; },
            Err(_) => self.notice=Some(t!("Waiting for the output guardian to restore the previous mode.").into()),
        }
    }
    fn keep(&mut self) {
        let fresh = dock_profile::mode_snapshot();
        if !self.can_keep(&fresh, std::time::Instant::now()) { return; }
        match dock_profile::confirm_preview(self.ticket) {
            Ok(()) => { self.confirm_requested=true; self.notice=None; self.selected_keep=false; },
            Err(_) => self.notice=Some(t!("Could not keep this mode. Try again or restore it.").into()),
        }
    }
}

pub(super) fn same_mode_selector_source(reviewed: &dock_profile::ModeSnapshot, current: &dock_profile::ModeSnapshot) -> bool {
    display::managed_mode_ready(reviewed) && display::managed_mode_ready(current)
        && dock_profile::same_mode_review(reviewed, current)
}
pub(super) fn display_mode_preview_pending(bp: &BigPicture) -> bool { bp.settings.listed_dropdown.mode_preview.is_some() }
pub(super) fn display_mode_saved_snapshot(bp:&BigPicture,snap:&dock_profile::ModeSnapshot)->dock_profile::ModeSnapshot {
    bp.settings.listed_dropdown.mode_preview.as_ref().map_or_else(||snap.clone(),|preview|preview.saved_snapshot(snap))
}
pub(super) fn eligible_for_display_mode_action(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    listed_dropdown_root(bp) && bp.settings.section == DISPLAY && !bp.in_game() && !f.app.demo && !f.app.exiting
        && crate::bigpicture::handoff::focused(ctx) && !display_mode_preview_pending(bp)
}
pub(super) fn begin_display_mode_preview(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    reviewed: &dock_profile::ModeSnapshot, target: Option<dock_profile::OutputMode>) {
    if !eligible_for_display_mode_action(bp, f, ctx) { return; }
    let current = dock_profile::mode_snapshot();
    if !same_mode_selector_source(reviewed, &current) || !display::exact_mode_choices(&current).contains(&target) {
        f.actions.push(Action::Toast(t!("External display changed. Reopen resolution settings.").into())); return;
    }
    if target.is_none() && current.automatic || target.is_some() && !current.automatic && current.current == target { return; }
    let started=std::time::Instant::now();
    match dock_profile::begin_preview(reviewed, target) {
        Ok(ticket) => {
            let Some(preview) = ModePreviewUi::new(&current,target,ticket,started,ctx.cumulative_frame_nr()) else {
                let _=dock_profile::cancel_preview(ticket); return;
            };
            bp.settings.listed_dropdown.mode_preview=Some(preview);
            bp.settings.listed_dropdown.context=Some(ctx.clone());
            ctx.request_repaint();
        }
        Err(err) => f.actions.push(Action::Toast(format!("{}: {err}",t!("Could not start display mode preview")))),
    }
}

fn preview_terminal_notice(result: ModePreviewTerminal, snap: &dock_profile::ModeSnapshot) -> String {
    match result {
        ModePreviewTerminal::Kept => format!("{}: {}",t!("Display mode kept"),
            snap.current.map(display::exact_output_mode_label).unwrap_or_default()),
        ModePreviewTerminal::Restored => t!("Previous display mode restored.").into(),
        ModePreviewTerminal::Failed => t!("Display mode preview failed. Current output is not confirmed.").into(),
        ModePreviewTerminal::Replaced => t!("External display changed; the old preview was retired.").into(),
        ModePreviewTerminal::Unverified => t!("Output guardian receipt unavailable; restoration is not confirmed.").into(),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ModePreviewGeometry {
    pub(super) panel: Rect, pub(super) title: Rect, pub(super) body: Rect,
    pub(super) restore: Rect, pub(super) keep: Rect, pub(super) scale: f32,
}
pub(super) fn mode_preview_geometry(screen: Rect, scale: f32) -> Option<ModePreviewGeometry> {
    if !screen.is_finite() || screen.width()<180.0 || screen.height()<150.0 { return None; }
    let s=primitives::sanitize_scale(scale).min(screen.width()/650.0).min(screen.height()/380.0);
    let panel=Rect::from_center_size(screen.center(),vec2(620.0*s,350.0*s));
    let rect=|top:f32,bottom:f32| Rect::from_min_max(pos2(panel.left()+22.0*s,panel.top()+top*s),
        pos2(panel.right()-22.0*s,panel.top()+bottom*s));
    Some(ModePreviewGeometry{panel,title:rect(14.0,60.0),body:rect(64.0,222.0),restore:rect(228.0,274.0),keep:rect(286.0,332.0),scale:s})
}

fn draw_mode_preview(bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SettingsDropdownFrame) {
    let Some(preview)=bp.settings.listed_dropdown.mode_preview.as_mut().filter(|p| !p.detached) else { return; };
    let ctx=ui.ctx(); let screen=screen.intersect(ui.clip_rect());
    let snap=dock_profile::mode_snapshot(); let now=std::time::Instant::now();
    let Some(g)=mode_preview_geometry(screen,scale) else { preview.detached=true; preview.request_cancel(&snap,now); return; };
    let layout=(screen,g.scale.to_bits());
    let changed=preview.layout_key!=Some(layout); preview.layout_key=Some(layout);
    let opening=ctx.cumulative_frame_nr()==preview.opened_frame;
    if changed || opening { preview.selected_keep=false; preview.pointer_target=None; }
    let keep=preview.can_keep(&snap,now);
    if !keep { preview.selected_keep=false; if preview.pointer_target==Some(true) {preview.pointer_target=None;} }
    let p=ui.painter().with_clip_rect(screen);
    p.rect_filled(screen,0.0,Color32::from_black_alpha(190));
    p.rect_filled(g.panel,primitives::corner_radius(6.0*g.scale),Color32::from_rgb(31,36,45));
    let title=layout_wrapped(&p,t!("Keep this display mode?"),w::font(24.0*g.scale),Color32::WHITE,g.title.width(),2);
    p.with_clip_rect(g.title).galley(g.title.min,title,Color32::WHITE);
    let orig=display::exact_output_mode_label(preview.original);
    let orig=if preview.original_auto {format!("{} | {orig}",t!("Automatic"))} else {orig};
    let readback=(if preview.same_scope(&snap) {snap.current.map(display::exact_output_mode_label)} else {None})
        .unwrap_or_else(||t!("Waiting for verified output").into());
    let remaining=if preview.same_scope(&snap) && snap.remaining_ms>0 {
        format!("{}: {} s",t!("Time remaining"),snap.remaining_ms.div_ceil(1000))
    } else {t!("Waiting for output guardian").into()};
    let state=if preview.cancel_requested {t!("Restoring previous display mode...")} else if preview.confirm_requested {t!("Verifying saved mode...")}
        else if keep {t!("The previous mode returns unless you keep this one.")} else {t!("Waiting for exact display mode readback...")};
    let body=format!("{}: {orig}\n{}: {readback}\n{remaining}\n{}",t!("Original mode"),t!("Current readback"),preview.notice.as_deref().unwrap_or(state));
    let galley=layout_wrapped(&p,&body,w::font(17.0*g.scale),SpPalette::FIELD_LABEL,g.body.width(),8);
    p.with_clip_rect(g.body).galley(g.body.min,galley,SpPalette::FIELD_LABEL);
    let pointer=ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released());
    let pressed=ui.input(|i|i.pointer.primary_pressed()); let released=ui.input(|i|i.pointer.primary_released());
    if !changed && !opening && pressed {
        preview.pointer_target=ui.input(|i|i.pointer.interact_pos()).and_then(|pos| {
            if g.restore.contains(pos) && !preview.cancel_requested {Some(false)} else if keep && g.keep.contains(pos) {Some(true)} else {None}
        });
    }
    if !changed && !opening && !pointer && keep {
        match input.dir { Some(Dir::Up)=>preview.selected_keep=false,Some(Dir::Down)=>preview.selected_keep=true,_=>{} }
    }
    let mut clicked=None;
    for (choice,rect,label,enabled) in [(false,g.restore,t!("Restore Previous Mode"),!preview.cancel_requested),
        (true,g.keep,t!("Keep This Mode"),keep)] {
        let selected=enabled && preview.selected_keep==choice;
        let fill=if !enabled {Color32::from_rgb(48,53,62)} else if selected {Color32::WHITE} else {Color32::from_rgb(68,72,83)};
        let ink=if !enabled {Color32::from_rgb(139,145,157)} else if selected {Color32::from_rgb(16,21,29)} else {Color32::WHITE};
        p.rect_filled(rect,primitives::corner_radius(3.0*g.scale),fill);
        paint::line(&p,rect.center(),Align2::CENTER_CENTER,label,w::font(18.0*g.scale),ink,rect.width()-14.0*g.scale);
        let hit=ui.interact(rect,Id::new(("managed-mode-preview",preview.generation,preview.ticket,choice)),egui::Sense::click());
        if enabled && !changed && !opening && hit.clicked() && preview.pointer_target==Some(choice) { clicked=Some(choice); }
    }
    if released {preview.pointer_target=None;}
    let pick=clicked.or_else(|| (!changed && !opening && !pointer && !input.raw_move && input.confirm).then_some(preview.selected_keep));
    if pick==Some(true) && keep {preview.keep();} else if pick==Some(false) && !preview.cancel_requested {preview.request_cancel(&snap,now);}
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

fn mode_preview_restore_row(result: ModePreviewTerminal, snap: &dock_profile::ModeSnapshot) -> Id {
    if display::managed_mode_ready(snap) && !matches!(result, ModePreviewTerminal::Replaced) {
        Id::unique(("bp-set-row", DISPLAY, "disp-resolution"))
    } else {
        Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"))
    }
}

fn service_mode_preview(bp: &mut BigPicture, ctx: &egui::Context, foreground: bool, focused: bool, back: bool) -> (bool,bool) {
    let scope=listed_dropdown_root(bp) && bp.settings.section==DISPLAY && !bp.in_game();
    let Some(preview)=bp.settings.listed_dropdown.mode_preview.as_mut() else {return (false,false);};
    let snap=dock_profile::mode_snapshot(); let now=std::time::Instant::now();
    if preview.same_scope(&snap) {preview.seen_ticket=true;}
    if let Some(result)=preview.terminal(&snap,now) {
        let visible=!preview.detached;
        let notice=preview_terminal_notice(result,&snap);
        bp.settings.listed_dropdown.mode_preview=None;
        ctx.data_mut(|d|d.insert_temp(Id::unique("display-route-notice"),notice));
        let restore_visible = visible && scope && foreground;
        if restore_visible {
            bp.settings.listed_dropdown.context=None;
            bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
            restore_listed_choice(bp,DISPLAY,mode_preview_restore_row(result,&snap));
        } else if !bp.settings.listed_dropdown.is_open() {
            bp.settings.listed_dropdown.context=None;
        }
        ctx.request_repaint(); return (false, restore_visible);
    }
    if !scope || !focused || !foreground {preview.detached=true;}
    if preview.should_cancel(scope,focused,foreground,back,now) {preview.request_cancel(&snap,now);}
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    (!preview.detached && scope && foreground,false)
}

/// Use the delivered paint clip, not the bottom row's previous bounds. The
/// measured compatibility sheet is centered above the footer and scrolls all
/// options. Its card is capped at 85% of this viewport, with a 48s header plus
/// 16s vertical padding. On short/Auto views the physical 44px row floor can
/// exceed the remaining list even when the previous 135s fit gate passed.
/// Keep the requested scale whenever it fits; shrink only the picker as far
/// as necessary for one complete physical target. Never shrink that floor.
pub(super) fn settings_compat_picker_surface(
    screen: Rect, clip: Rect, scale: f32,
) -> Option<(Rect, f32)> {
    let viewport = screen.intersect(clip);
    if !primitives::rect_is_finite(viewport) { return None; }
    let requested = primitives::sanitize_scale(scale);
    let room = viewport.height() * 0.85 - 0.5;
    let header_and_padding = 64.0;
    let natural_row = crate::bigpicture::steam_skin::SpMetrics::FIELD_ROW_HEIGHT;
    let adapted = requested
        .min((viewport.width() - 0.5) / 120.0)
        .min((viewport.height() - 0.5) / 135.0)
        .min(room / (header_and_padding + natural_row))
        .min((room - paint::MIN_HIT_TARGET_PX) / header_and_padding);
    if adapted < 0.5 || !settings_picker_fits(viewport, adapted) {
        return None;
    }
    let list_h = viewport.height() * 0.85 - header_and_padding * adapted;
    let row_h = paint::row_height(natural_row, adapted);
    let narrowest_list_w = (crate::bigpicture::steam_skin::SpMetrics::CONTEXT_MENU_MIN_WIDTH * adapted)
        .min(viewport.width() * 0.90) - 16.0 * adapted;
    (list_h >= row_h && narrowest_list_w >= paint::MIN_HIT_TARGET_PX)
        .then_some((viewport, adapted))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ListedPickerAppearance {
    viewport: egui::ViewportId,
    pixels_per_point: u32,
    text_pct: u8,
    contrast: bool,
}

impl ListedPickerAppearance {
    fn current(ctx: &egui::Context) -> Self {
        Self {
            viewport: ctx.viewport_id(),
            pixels_per_point: ctx.pixels_per_point().to_bits(),
            text_pct: crate::bigpicture::steam_ui::settings_paint::native_text_scale_pct(ctx),
            contrast: ctx.data(|d| d.get_temp(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)),
        }
    }
}

#[derive(Default)]
pub(super) struct SettingsPickerGeometry {
    last: Option<(Rect, f32, Option<f32>, Option<ListedPickerAppearance>)>,
    reflow_frame: Option<u64>,
    retired_pointer: bool,
    retired_contact_frame: Option<u64>,
}

impl SettingsPickerGeometry {
    // A display handoff can preserve the logical bounds while changing the
    // physical touch map. Use the same fence for listed and Keyboard sheets.
    pub(super) fn observe_surface(
        &mut self, ctx: &egui::Context, viewport: Rect, scale: f32, unit: Option<f32>, pointer: bool,
    ) -> (bool, bool) {
        self.observe_layout(ctx.cumulative_frame_nr(), viewport, scale, unit,
            Some(ListedPickerAppearance::current(ctx)), pointer)
    }

    #[cfg(test)]
    fn observe(
        &mut self, frame: u64, viewport: Rect, scale: f32, unit: Option<f32>, pointer: bool,
    ) -> (bool, bool) {
        self.observe_layout(frame, viewport, scale, unit, None, pointer)
    }

    fn observe_layout(
        &mut self, frame: u64, viewport: Rect, scale: f32, unit: Option<f32>,
        appearance: Option<ListedPickerAppearance>, pointer: bool,
    ) -> (bool, bool) {
        let next = (viewport, scale, unit, appearance);
        if self.last.is_some_and(|old| old != next) {
            self.reflow_frame = Some(frame);
        }
        self.last = Some(next);
        let reflow = self.reflow_frame == Some(frame);
        if pointer && reflow {
            self.retired_pointer = true;
        }
        if self.retired_pointer {
            if pointer {
                self.retired_contact_frame = Some(frame);
            } else if self.retired_contact_frame != Some(frame) {
                // A discarded pass can omit the original contact/release;
                // only a distinct neutral frame retires its input fence.
                self.retired_pointer = false;
                self.retired_contact_frame = None;
            }
        }
        (reflow, self.retired_pointer)
    }
}

pub(super) fn picker_pointer_active(ui: &Ui) -> bool {
    ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released()
        || i.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })))
}

#[derive(Default)]
struct NotificationGamePicker {
    query: String,
    draft: Option<NotificationGameDraft>,
    input: crate::bigpicture::osk::OskInput,
    revision_pending: bool,
    back_frame: Option<u64>,
}

struct NotificationGameDraft {
    text: String,
    keyboard: crate::bigpicture::osk::OskState,
    opened: u64,
}

fn notification_game_row(origin: &ListedChoiceOrigin) -> bool {
    (origin.section, origin.row) == (NOTIFICATIONS, Id::unique(("bp-set-row", NOTIFICATIONS, "notif-game")))
}

fn notification_game_origin(origin: &ListedChoiceOrigin) -> bool {
    notification_game_row(origin) && origin.options.denied.is_none()
        && super::notifications::notification_game_catalogue(&origin.options.entries)
        && origin.options.selected.and_then(|i| origin.options.entries.get(i))
            .is_some_and(|(_, label)| label == &origin.value)
}

fn notification_game_selected(origin: &ListedChoiceOrigin) -> Option<&str> {
    origin.options.selected.and_then(|i| origin.options.entries.get(i))
        .map(|(key, _)| key.as_str())
}

fn notification_game_anchor(
    old: &[(super::notifications::NotificationGameOption, String)],
    new: &[(super::notifications::NotificationGameOption, String)],
    old_focus: Option<usize>, selected: Option<&str>,
) -> Option<usize> {
    use super::notifications::NotificationGameOption::{Entry, Search};
    old_focus.and_then(|i| old.get(i)).and_then(|(key, _)|
        new.iter().position(|(candidate, _)| candidate == key))
        .or_else(|| selected.and_then(|key| new.iter().position(|(item, _)|
            matches!(item, Entry(candidate) if candidate == key))))
        .or_else(|| new.iter().position(|(item, _)| *item == Search))
}

#[test]
fn w53_notify_multi_remap_retains_key_and_search_cancel_has_no_write() {
    use super::notifications::{notification_game_options, NotificationGameOption::{Entry, Search}};
    let ctx = egui::Context::default();
    let origin = |entries: Vec<(String, String)>, selected: usize| ListedChoiceOrigin {
        section: NOTIFICATIONS, row: Id::unique(("bp-set-row", NOTIFICATIONS, "notif-game")),
        title: "fixture".into(), value: entries[selected].1.clone(),
        options: ChoiceOptions { entries, selected: Some(selected), denied: None },
    };
    let entries = vec![("none".into(), "Choose".into()), ("app:12".into(), "#12 · Same".into()),
        ("app:21".into(), "#21 · Same".into())];
    let old = origin(entries.clone(), 1usize);
    let current = origin(vec![entries[0].clone(), ("app:77".into(), "Earlier".into()),
        entries[1].clone(), entries[2].clone()], 2);
    assert!(notification_game_origin(&old) && notification_game_origin(&current));
    let old_view = notification_game_options(&old.options.entries, "");
    let new_view = notification_game_options(&current.options.entries, "");
    assert_eq!(notification_game_anchor(&old_view, &new_view, Some(2), Some("app:12")), Some(3));
    assert_eq!(new_view[3].0, Entry("app:21".into()));
    let no_match = notification_game_options(&current.options.entries, "nothing");
    assert_eq!(notification_game_anchor(&new_view, &no_match, Some(3), Some("app:12")), Some(0));
    assert_eq!(no_match[0].0, Search);
    let mut list = ListedDropdown::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(760.0, 640.0));
    let mut turn = |origin: &ListedChoiceOrigin, open: bool, inspect: bool, list: &mut ListedDropdown| {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused:true,
            ..Default::default() }, |ui| {
            super::super::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), 150);
            list.route_row(ui.ctx(), origin.clone(),
                keyed_menu_step(origin.options.entries.clone(), origin.options.selected,
                    |_, _, _, _| panic!("search/navigation may not rewrite a policy")), open);
            if inspect {
                let (live, at) = list.opened.as_ref().unwrap();
                let sheet = live.row.with(("listed-options", live.section, *at));
                assert_eq!(list.focus.current, Some(sheet.with(3)));
                assert!(list.notification_game.revision_pending);
            }
            let _ = list.draw(ui, screen, 1.0, &SettingsDropdownFrame::default(), None);
        });
        textures.finish(&mut out);
        fn paint_labels(shape: &egui::Shape, clip: Rect, output: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) if text.visual_bounding_rect().intersect(clip).is_positive() =>
                    output.push(text.galley.text().to_owned()),
                egui::Shape::Vec(children) => {
                    for child in children { paint_labels(child, clip, output); }
                }
                _ => {}
            }
        }
        let mut labels = Vec::new();
        for shape in &out.shapes { paint_labels(&shape.shape, shape.clip_rect, &mut labels); }
        labels
    };
    turn(&old, true, false, &mut list);
    turn(&old, false, false, &mut list);
    let (live, at) = list.opened.as_ref().unwrap();
    list.focus.current = Some(live.row.with(("listed-options", live.section, *at)).with(2));
    turn(&current, false, true, &mut list);
    // The no-hit return has a real measured search and Cancel face, never
    // a synthetic game or the old highlighted app's outgoing StepAct.
    list.notification_game.query = "nothing".into();
    list.notification_game_reflow(&ctx, Some(0));
    let mut labels = Vec::new();
    for _ in 0..3 { labels = turn(&current, false, false, &mut list); }
    assert!(labels.iter().any(|label| label.contains(t!("No matching games"))));
    assert!(labels.iter().any(|label| label == t!("Cancel")));
    assert!(!labels.iter().any(|label| label.contains("#21") || label.contains("#12")));
    assert!(list.notification_game_back(&ctx));
    assert_eq!(list.notification_game.query, "");
    // Exercise actual local draft cancel (no game-policy step consumed).
    turn(&current, false, false, &mut list);
    list.notification_game.query = "same".into();
    list.notification_game.draft = Some(NotificationGameDraft { text: "nothing".into(),
        keyboard: crate::bigpicture::osk::OskState::local_draft(), opened: ctx.cumulative_frame_nr() });
    assert!(list.notification_game_back(&ctx));
    assert_eq!(list.notification_game.query, "same");
    assert!(list.notification_game.draft.is_none());
    assert!(list.notification_game_back(&ctx));
    assert_eq!(list.notification_game.query, "same", "Back in capture and paint must only cancel the draft");
    turn(&current, false, false, &mut list);
    assert!(list.notification_game_back(&ctx));
    assert_eq!(list.notification_game.query, "");
    assert!(list.notification_game_back(&ctx), "paint must not fall through to closing the origin");
    assert!(list.is_open());
    turn(&current, false, false, &mut list);
    assert!(!list.notification_game_back(&ctx), "a distinct Back can return to the origin");
    assert_eq!(list.opened.as_ref().unwrap().0.options.selected, Some(2));
    assert_eq!(list.close(&ctx), Some((NOTIFICATIONS, old.row)));
}

#[derive(Default)]
pub(super) struct ListedDropdown {
    notification_game: NotificationGamePicker,
    pub(super) opened: Option<(ListedChoiceOrigin, u64)>,
    position_visit: Option<osk_position_dropdown::PositionPrefsVisit>,
    keyboard_layout: Option<keyboard_layout_picker::LayoutDraft>,
    wishlist_categories: Option<wishlist_category_picker::Picker>,
    pub(super) fresh: Option<(u64, StepAct)>,
    pub(super) context: Option<egui::Context>,
    pub(super) closed_frame: Option<u64>,
    pub(super) focus: crate::bigpicture::focus::Focus,
    geometry: SettingsPickerGeometry,
    idle_review_contact: Option<u64>,
    guarded_revision: Option<u64>,
    retire_guarded_pointer: bool,
    region_locale: Option<String>,
    region_revision_pending: bool,
    reader_language_paint: Option<(u64, u64, Id)>,
    reader_language_owner: Option<(Id, super::super::ReaderLanguageOwner)>,
    pub(super) mode_preview: Option<ModePreviewUi>,
    // The global game-cap catalog has nonpersistent More options. Keep the
    // exact reviewed full origin while changing only the visible sheet.
    // Merely visiting an hour never writes a preference.
    night_draft_hour: Option<u8>,
    pub(super) resolution_more: bool,
    resolution_more_parent: Option<usize>,
    resolution_back_frame: Option<u64>,
}

// Compatibility's captured native listbox contains the actual catalog only.
// Its footer/Back and outside scrim already own dismissal; an extra Cancel
// row would be a fictional focus target among the real compatibility tools.
fn compatibility_tool_listbox(origin: &ListedChoiceOrigin) -> bool {
    option_sheet::compatibility_tool(origin.section, origin.row)
}

fn game_cap_menu(origin:&ListedChoiceOrigin) -> bool {
    origin.section==DISPLAY && origin.row==Id::unique(("bp-set-row",DISPLAY,"disp-max-game-resolution"))
        && !origin.options.entries.is_empty()
        && origin.options.entries.iter().all(|(key,_)|key.starts_with("game-cap:"))
}

fn game_cap_visible_indices(origin:&ListedChoiceOrigin, expanded:bool) -> Option<Vec<usize>> {
    game_cap_menu(origin).then(|| {
        use std::cmp::Reverse;
        let mut indices: Vec<_> = origin.options.entries.iter().enumerate()
            .filter(|(_, (key,_))| key.starts_with("game-cap:extra:") == expanded)
            .map(|(i,_)| i).collect();
        indices.sort_by_key(|&i| {
            let key = &origin.options.entries[i].0;
            let wire = key.strip_prefix("game-cap:extra:").or_else(||key.strip_prefix("game-cap:"));
            let dims = wire.and_then(crate::app::ResolutionPreset::from_wire)
                .and_then(crate::app::ResolutionPreset::dimensions);
            // Projection only: use existing admitted keys, not translated
            // labels or an independent hard-coded list of writable modes.
            // In More, 16:9 precedes 16:10; within each group largest first.
            match dims {
                Some((w,h)) => {
                    let aspect_group = if !expanded || w as u64 * 9 == h as u64 * 16 { 1 }
                        else if w as u64 * 10 == h as u64 * 16 { 2 } else { 3 };
                    (aspect_group, Reverse(w), Reverse(h))
                }
                None if wire == Some("default") => (0, Reverse(0), Reverse(0)),
                _ => (4, Reverse(0), Reverse(0)),
            }
        });
        indices
    })
}

fn public_reader_language_catalogue(origin: &ListedChoiceOrigin) -> bool {
    use crate::bigpicture::system::accessibility::ReaderLanguage;
    option_sheet::reader_language(origin.section, origin.row)
        && origin.options.entries.len() == ReaderLanguage::ALL.len()
        && origin.options.selected.is_some_and(|index| index < ReaderLanguage::ALL.len())
        && origin.options.entries.iter().zip(ReaderLanguage::ALL)
            .all(|((key, _), language)| key == language.wire())
}

fn public_reader_language_option(
    origin: &ListedChoiceOrigin, sheet: Id, id: Id, locale: i18n::Lang,
) -> Option<crate::bigpicture::system::accessibility::ReaderLanguage> {
    use crate::bigpicture::system::accessibility::ReaderLanguage;
    if !public_reader_language_catalogue(origin) { return None; }
    let (index, language) = ReaderLanguage::ALL.into_iter().enumerate()
        .find(|(index, _)| sheet.with(*index) == id)?;
    // Match the actual painted caption, but reconstruct the utterance from
    // the enum. Never forward the generic option text, the title or Cancel.
    (origin.options.entries[index].1 == language.settings_caption_for_reader(locale))
        .then_some(language)
}

fn public_reader_color_catalogue(origin: &ListedChoiceOrigin, locale: i18n::Lang) -> bool {
    use crate::bigpicture::system::accessibility::ColorblindFilterMode as Mode;
    origin.section == ACCESSIBILITY
        && origin.row == Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-colorblind"))
        && origin.options.entries.len() == Mode::ALL.len()
        && origin.options.selected.is_some_and(|index| index < Mode::ALL.len())
        && origin.options.entries.iter().zip(Mode::ALL).enumerate()
            .all(|(i, ((wire, label), mode))| *wire == i.to_string() && label == mode.label(locale))
}
fn public_reader_color_option(origin: &ListedChoiceOrigin, sheet: Id, id: Id, locale: i18n::Lang)
    -> Option<crate::bigpicture::system::accessibility::ColorblindFilterMode>
{
    use crate::bigpicture::system::accessibility::ColorblindFilterMode as Mode;
    if !public_reader_color_catalogue(origin, locale) { return None; }
    Mode::ALL.into_iter().enumerate().find(|(i, _)| sheet.with(*i) == id)
        .map(|(_, mode)| mode)
}
fn public_reader_settings_catalogue(origin: &ListedChoiceOrigin, locale: i18n::Lang) -> bool {
    public_reader_language_catalogue(origin) || public_reader_color_catalogue(origin, locale)
}
fn public_reader_settings_option(origin: &ListedChoiceOrigin, sheet: Id, id: Id, locale: i18n::Lang)
    -> Option<crate::bigpicture::focus::reader::SettingsChoice>
{
    use crate::bigpicture::focus::reader::SettingsChoice;
    public_reader_language_option(origin, sheet, id, locale).map(SettingsChoice::Language)
        .or_else(|| public_reader_color_option(origin, sheet, id, locale).map(SettingsChoice::ColorFilter))
}

impl BigPicture {
    pub(in crate::bigpicture) fn public_reader_language_sheet(&self, ctx: &egui::Context) -> Option<Id> {
        let picker = &self.settings.listed_dropdown;
        let (origin, opened) = picker.opened.as_ref()?;
        if !listed_dropdown_root(self) || self.in_game() || self.deck_preview
            || self.settings.section != ACCESSIBILITY
            || settings_dropdown_closed_this_frame(self, ctx)
            || self.settings.osk_position_dropdown.is_open()
            || self.settings.osk_theme_dropdown.is_open() || self.settings.keyboard_preview.is_open()
            || picker.keyboard_layout.is_some() || picker.wishlist_categories.is_some()
            || picker.mode_preview.as_ref().is_some_and(|preview| !preview.detached)
            || super::downloads::cap_editor_visible(self)
            || !super::display::language_picker_reader_known(self, ctx)
            || !public_reader_settings_catalogue(origin, i18n::language())
            || (public_reader_color_catalogue(origin, i18n::language())
                && origin.options.selected.and_then(|i|
                    crate::bigpicture::system::accessibility::ColorblindFilterMode::ALL.get(i).copied())
                    != Some(self.settings.accessibility_cfg.colorblind_mode))
        {
            return None;
        }
        Some(origin.row.with(("listed-options", origin.section, *opened)))
    }

    fn remember_reader_language_opening(&mut self, ctx: &egui::Context, app: &crate::app::SteamApp) {
        let Some((origin, opened)) = self.settings.listed_dropdown.opened.as_ref() else { return; };
        if *opened != ctx.cumulative_frame_nr() || !self.reader_language_host_allowed(ctx, app) { return; }
        // Do not let a same-frame repaint replace the opening owner.
        if self.settings.listed_dropdown.reader_language_owner.is_some() { return; }
        self.settings.listed_dropdown.reader_language_owner =
            self.public_reader_language_sheet(ctx).zip(self.reader_language_owner(ctx, app));
    }

    pub(in crate::bigpicture) fn public_reader_language_opening(
        &self, ctx: &egui::Context, owner: super::super::ReaderLanguageOwner,
    ) -> Option<Id> {
        let id = self.public_reader_language_sheet(ctx)?;
        (self.settings.listed_dropdown.reader_language_owner == Some((id, owner))).then_some(id)
    }

    pub(in crate::bigpicture) fn public_reader_language_focus(
        &self, ctx: &egui::Context, sheet: Id,
    ) -> (Option<Id>, Option<(Id, crate::bigpicture::focus::reader::SettingsChoice)>) {
        if self.public_reader_language_sheet(ctx) != Some(sheet) { return (None, None); }
        let picker = &self.settings.listed_dropdown;
        let Some((origin, _)) = picker.opened.as_ref() else { return (None, None); };
        let Some(id) = picker.focus.current else { return (None, None); };
        let Some(language) = public_reader_settings_option(origin, sheet, id, i18n::language())
            else { return (None, None); };
        let visible = picker.reader_language_paint
            == Some((ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr(), id))
            && picker.focus.reader_visible_focus(ctx) == Some(id);
        (Some(id), visible.then_some((id, language)))
    }
}

impl ListedDropdown {
    pub(super) fn is_open(&self) -> bool { self.keyboard_layout.is_some() || self.wishlist_categories.is_some() || self.opened.is_some() || self.mode_preview.as_ref().is_some_and(|p| !p.detached) }

    pub(super) fn closed_this_frame(&self, ctx: &egui::Context) -> bool {
        self.closed_frame == Some(ctx.cumulative_frame_nr())
    }

    pub(super) fn route_row(&mut self, ctx: &egui::Context, origin: ListedChoiceOrigin, step: StepAct, open: bool) {
        if self.wishlist_categories.is_some() { return; }
        let frame = ctx.cumulative_frame_nr();
        if notification_game_row(&origin) && !notification_game_origin(&origin) {
            self.retire_row(origin.section, origin.row);
            return;
        }
        let region=(DOWNLOADS,download_region_row_id());
        let badges=((origin.section,origin.row)==region)
            .then(||super::downloads::take_native_region_badges(&origin.options)).flatten();
        if let Some((opened, opened_frame)) = &self.opened {
            let locale=i18n::language().steam_name().to_owned();
            if (opened.section,opened.row)==region && (origin.section,origin.row)==region
                && self.region_locale.as_deref()!=Some(locale.as_str()) {
                // A real locale change cannot be mistaken for a badge-only
                // revision, even if localized labels happen to be identical.
                self.fresh=None;
                return;
            }
            if opened == &origin {
                self.fresh = Some((frame, step));
            } else if (opened.section, opened.row) == (origin.section, origin.row)
                && opened.options.denied.is_some() && origin.options.denied.is_some()
                && opened.options.selected == origin.options.selected
                && opened.options.entries.iter().map(|(key, _)| key)
                    .eq(origin.options.entries.iter().map(|(key, _)| key))
            {
                // Same ordered, witnessed endpoints, different admission or labels.
                // Keep the focus owner but don't accept a held press across this boundary.
                let opened_frame = *opened_frame;
                self.opened = Some((origin, opened_frame));
                self.fresh = Some((frame, step));
                self.guarded_revision = Some(frame);
                self.retire_guarded_pointer = true;
                ctx.request_repaint();
            } else if notification_game_origin(opened) && notification_game_origin(&origin)
                && opened.title == origin.title
                && notification_game_selected(opened) == notification_game_selected(&origin)
            {
                let opened_frame = *opened_frame;
                let sheet = opened.row.with(("listed-options", opened.section, opened_frame));
                let old = super::notifications::notification_game_options(
                    &opened.options.entries, &self.notification_game.query);
                let next = super::notifications::notification_game_options(
                    &origin.options.entries, &self.notification_game.query);
                let focused = old.iter().enumerate().find_map(|(i, _)|
                    (self.focus.current == Some(sheet.with(i))).then_some(i));
                let target = notification_game_anchor(&old, &next, focused, notification_game_selected(&origin));
                self.opened = Some((origin, opened_frame));
                self.fresh = Some((frame, step));
                self.notification_game_reflow(ctx, target);
            } else if (opened.section, opened.row) == (origin.section, origin.row) {
                // Only a proven new homonym badge may replace the visible
                // same-request presentation, retaining the exact focused key.
                if let Some(map)=badges.as_ref().and_then(|b|download_region_homonym_remap(opened,&origin,b)) {
                    let sheet=opened.row.with(("listed-options",opened.section,*opened_frame));
                    let focused=opened.options.entries.iter().enumerate().find_map(|(i,_)|
                        (self.focus.current==Some(sheet.with(i))).then_some(i));
                    if let Some(index)=focused.and_then(|i|map.get(i).copied()) {
                        let opened_frame=*opened_frame;
                        self.opened=Some((origin,opened_frame));
                        self.fresh=Some((frame,step));
                        self.focus=crate::bigpicture::focus::Focus::default();
                        self.focus.current=Some(sheet.with(index));
                        self.focus.moved=true;
                        self.guarded_revision=Some(frame);
                        self.region_revision_pending=true;
                        // Preserve the old contact fence through release and
                        // a separate neutral frame, including discarded passes.
                        self.geometry.retired_pointer=true;
                        self.geometry.retired_contact_frame=Some(frame);
                        self.retire_guarded_pointer=true;
                        ctx.request_repaint();
                        return;
                    }
                    // Missing/ambiguous/non-region focused option: close rather
                    // than silently transferring a presented key or pointer.
                    self.fresh=None;
                    return;
                }
                // Otherwise the existing region stream may only grow/reorder
                // within the same request. Freeze the actual presented rows
                // and remap every old index by its full current key.
                self.fresh = download_region_remap(opened, &origin)
                    .map(|map| (frame, StepAct {
                        menu: Some(opened.options.clone()),
                        run: Box::new(move |bp, f, ctx, change| {
                            let ChoiceChange::Pick(index) = change else { return; };
                            if let Some(&current) = map.get(index) {
                                (step.run)(bp, f, ctx, ChoiceChange::Pick(current));
                            }
                        }),
                    }));
            }
            return;
        }
        if !open || self.closed_this_frame(ctx) {
            return;
        }
        self.focus = crate::bigpicture::focus::Focus::default();
        self.geometry = SettingsPickerGeometry::default();
        self.idle_review_contact = None;
        self.guarded_revision = None;
        self.retire_guarded_pointer = false;
        self.region_revision_pending=false;
        self.notification_game=NotificationGamePicker::default();
        self.region_locale=((origin.section,origin.row)==(DOWNLOADS,download_region_row_id()))
            .then(||i18n::language().steam_name().to_owned());
        self.resolution_more_parent = None;
        self.resolution_back_frame = None;
        // A saved child value selects its real parent More entry, not a
        // parentless expanded sheet or a duplicated primary option.
        self.night_draft_hour = None;
        self.resolution_more = false;
        self.context = Some(ctx.clone());
        self.reader_language_owner = None;
        self.opened = Some((origin, frame));
        self.fresh = Some((frame, step));
        ctx.request_repaint();
    }

    pub(super) fn retire_row(&mut self, section: usize, row: Id) {
        if self.opened.as_ref().is_some_and(|(origin, _)| (origin.section, origin.row) == (section, row)) {
            self.fresh = None;
        }
    }

    pub(super) fn close(&mut self, ctx: &egui::Context) -> Option<(usize, Id)> {
        let (section, row) = if self.keyboard_layout.take().is_some() {
            (KEYBOARD, Id::unique(("bp-set-row", KEYBOARD, keyboard_layout_picker::EDIT_KEY)))
        } else if self.wishlist_categories.take().is_some() {
            (NOTIFICATIONS, Id::unique(("bp-set-row", NOTIFICATIONS, wishlist_category_picker::ROW_KEY)))
        } else { let (origin, _) = self.opened.take()?; (origin.section, origin.row) };
        self.context = None;
        self.fresh = None;
        self.region_locale=None;
        self.region_revision_pending=false;
        self.notification_game=NotificationGamePicker::default();
        self.position_visit = None;
        self.reader_language_owner = None;
        self.reader_language_paint = None;
        self.night_draft_hour = None;
        self.resolution_more=false;
        self.resolution_more_parent = None;
        self.resolution_back_frame = None;
        self.focus = crate::bigpicture::focus::Focus::default();
        self.geometry = SettingsPickerGeometry::default();
        self.idle_review_contact = None;
        self.closed_frame = Some(ctx.cumulative_frame_nr());
        ctx.request_repaint();
        Some((section, row))
    }

    // More is an explicit child opened from the compact list, not a saved
    // setting. Keep its parent's real origin and re-register the More row.
    // Even a saved extra value starts at the parent, so every child has an origin.
    fn back_from_resolution_more(&mut self, ctx: &egui::Context) -> bool {
        let frame = ctx.cumulative_frame_nr();
        let Some((origin, opened_frame)) = self.opened.as_mut() else { return false };
        if self.resolution_back_frame == Some(frame) {
            return true;
        }
        let Some(parent_row) = self.resolution_more_parent.take() else { return false };
        self.resolution_more = false;
        self.resolution_back_frame = Some(frame);
        *opened_frame = frame;
        self.focus = crate::bigpicture::focus::Focus::default();
        self.focus.current = Some(origin.row.with(("listed-options", origin.section, frame)).with(parent_row));
        // The normal just-opened fence discards the old child's remaining
        // input batch before this parent's hit geometry is registered.
        ctx.request_repaint();
        true
    }

    fn notification_game_reflow(&mut self, ctx: &egui::Context, focus: Option<usize>) {
        let frame = ctx.cumulative_frame_nr();
        if let Some((origin, opened)) = self.opened.as_ref() {
            let sheet = origin.row.with(("listed-options", origin.section, *opened));
            self.focus = crate::bigpicture::focus::Focus::default();
            self.focus.current = focus.map(|i| sheet.with(i));
            self.focus.moved = self.focus.current.is_some();
        }
        self.notification_game.revision_pending = true;
        self.guarded_revision = Some(frame);
        self.geometry.retired_pointer = true;
        self.geometry.retired_contact_frame = Some(frame);
        self.retire_guarded_pointer = true;
        ctx.request_repaint();
    }

    // Cancel edits without altering the accepted query. A second Back from a
    // filtered list clears it, and only the unfiltered picker returns to Settings.
    fn notification_game_back(&mut self, ctx: &egui::Context) -> bool {
        let Some((origin, _)) = self.opened.as_ref() else { return false; };
        if !notification_game_origin(origin) { return false; }
        let frame = ctx.cumulative_frame_nr();
        // Input capture and paint can see the same Back, including an egui retry.
        if self.notification_game.back_frame == Some(frame) { return true; }
        let editing = self.notification_game.draft.take().is_some();
        if !editing && self.notification_game.query.is_empty() { return false; }
        self.notification_game.back_frame = Some(frame);
        if !editing { self.notification_game.query.clear(); }
        self.notification_game.input = Default::default();
        let visible = super::notifications::notification_game_options(
            &origin.options.entries, &self.notification_game.query);
        let focus = notification_game_anchor(&[], &visible, None, notification_game_selected(origin));
        if let Some((_, opened)) = self.opened.as_mut() { *opened = frame; }
        self.notification_game_reflow(ctx, focus);
        true
    }

    fn draw_notification_game(&mut self, ui: &Ui, screen: Rect, s: f32,
        input: &SettingsDropdownFrame) -> Option<(usize, Id, Option<(StepAct, usize)>)> {
        use super::notifications::{notification_game_options, notification_game_option_index,
            NotificationGameOption::{Entry, Search, Cancel}};
        use crate::bigpicture::osk;
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let (origin, opened) = self.opened.as_ref()?.clone();
        if ctx.viewport_id() != egui::ViewportId::ROOT || !ui.is_visible() {
            return self.close(ctx).map(|(section, row)| (section, row, None));
        }
        let sheet = origin.row.with(("listed-options", origin.section, opened));
        if let Some(draft) = self.notification_game.draft.as_mut() {
            // A private local search draft never enters app policy or OS clipboard.
            if draft.opened == frame || ctx.current_pass_index() != 0 || ctx.will_discard() {
                ctx.request_repaint();
                return None;
            }
            let nav = std::mem::take(&mut self.notification_game.input);
            draft.keyboard.sync_target(sheet.with("search-draft"), &draft.text);
            osk::edit_alias_physical(&mut draft.keyboard, &mut draft.text, ctx, 96);
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(150));
            let header = Rect::from_min_max(screen.min + vec2(16.0*s, 8.0*s),
                pos2(screen.right()-16.0*s, screen.top()+((screen.height()*0.2).min(110.0*s))));
            if header.is_positive() {
                let p = ui.painter().with_clip_rect(header);
                let text = format!("{}: {}", t!("Search"), draft.text);
                let galley = p.layout(text, w::font(20.0*s), Color32::WHITE, header.width());
                p.galley(header.min, galley, Color32::WHITE);
            }
            let now = ui.input(|i| i.time);
            let result = osk::draw_bounded_overlay(&mut draft.keyboard, &draft.text, 96,
                ui, &ui::Theme::default(), s, screen, now, t!("Search"), nav)
                .apply(&mut draft.keyboard, &mut draft.text, true);
            if result.submitted || result.hide {
                let draft = self.notification_game.draft.take().expect("current search draft");
                if result.submitted { self.notification_game.query = draft.text.trim().to_owned(); }
                let visible = notification_game_options(&origin.options.entries, &self.notification_game.query);
                let focus = notification_game_anchor(&[], &visible, None, notification_game_selected(&origin));
                if let Some((_, at)) = self.opened.as_mut() { *at = frame; }
                self.notification_game_reflow(ctx, focus);
            }
            ctx.request_repaint();
            return None;
        }
        let visible = notification_game_options(&origin.options.entries, &self.notification_game.query);
        let selected = notification_game_selected(&origin).and_then(|key| visible.iter().position(|(item, _)|
            matches!(item, Entry(candidate) if candidate == key)));
        let names: Vec<_> = visible.iter().map(|(_, label)| label.as_str()).collect();
        let cancel = visible.iter().position(|(item, _)| *item == Cancel);
        let unit = option_sheet::css_unit(screen, s, ctx.pixels_per_point());
        let pointer = picker_pointer_active(ui);
        let (geometry_reflow, retire_pointer) = self.geometry.observe_surface(ctx, screen, s, Some(unit), pointer);
        if !pointer { self.retire_guarded_pointer = false; }
        let pending = self.notification_game.revision_pending;
        let reflow = geometry_reflow || pending || self.guarded_revision == Some(frame);
        let retired = retire_pointer || self.retire_guarded_pointer;
        let moved = input.raw_move || input.dir.is_some();
        let dir = input.dir.filter(|dir| !pointer && !reflow && matches!(dir, Dir::Up | Dir::Down));
        self.focus.begin_drawer(ui, dir, input.confirm && !moved && !pointer && !reflow && !retired,
            |_| false, false);
        if reflow || retired {
            self.focus.take_press();
            self.focus.moved = self.focus.current.is_some();
            self.focus.by_pointer = false;
            if pointer { self.focus.suppress_drawer_pointer(); }
        }
        let prior = self.focus.current;
        let shown = if pending {
            // Same measured engine as the stable-key remapped region list.
            // This function preserves a caller-proven remapped index, not a region-specific authority.
            crate::bigpicture::steam_ui::gap5_picker::show_remapped_region_options(
                ui, &mut self.focus, screen, sheet, &names, selected, unit, s, cancel)
        } else {
            // Same option snapshot and measured row geometry as the remap
            // pass. Search is dispatched only to the local editor below.
            crate::bigpicture::steam_ui::gap5_picker::show_settings_options(
                ui, &mut self.focus, screen, sheet, &names, selected, unit, s, cancel)
        };
        if (moved || reflow || retired) && matches!(shown, primitives::SpDropdownOutcome::Selected(_))
            || (pointer && (reflow || retired) && shown == primitives::SpDropdownOutcome::Cancelled)
        {
            self.focus.current = prior;
            self.focus.by_pointer = false;
            ctx.request_repaint();
            return None;
        }
        if pending && shown == primitives::SpDropdownOutcome::Open && ctx.current_pass_index() == 0
            && !ctx.will_discard() && self.focus.current.is_some()
            && self.focus.reader_visible_focus(ctx) == self.focus.current {
            self.notification_game.revision_pending = false;
            self.guarded_revision = Some(frame);
            ctx.request_repaint();
        }
        match shown {
            primitives::SpDropdownOutcome::Open => None,
            primitives::SpDropdownOutcome::Cancelled => {
                if self.notification_game_back(ctx) { None }
                else { self.close(ctx).map(|(section, row)| (section, row, None)) }
            }
            primitives::SpDropdownOutcome::Selected(index) => {
                match visible.get(index).map(|(item, _)| item)? {
                    Search => {
                        self.notification_game.draft = Some(NotificationGameDraft {
                            text: self.notification_game.query.clone(), keyboard: osk::OskState::local_draft(),
                            opened: frame,
                        });
                        self.notification_game.input = Default::default();
                        self.focus.take_press();
                        ctx.request_repaint();
                        None
                    }
                    Cancel => {
                        if self.notification_game_back(ctx) { None }
                        else { self.close(ctx).map(|(section, row)| (section, row, None)) }
                    }
                    entry @ Entry(_) => {
                        let index = notification_game_option_index(&origin.options.entries, entry)?;
                        let valid = Some(index) != origin.options.selected;
                        let pick = self.fresh.take().filter(|_| valid).map(|(_, step)| (step, index));
                        self.close(ctx).map(|(section, row)| (section, row, pick))
                    }
                }
            }
        }
    }

    pub(super) fn draw(
        &mut self, ui: &Ui, screen: Rect, scale: f32, input: &SettingsDropdownFrame, gap4_unit: Option<f32>,
    ) -> Option<(usize, Id, Option<(StepAct, usize)>)> {
        self.reader_language_paint = None;
        let (origin, opened_frame) = self.opened.as_ref()?;
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let screen = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
        let s = primitives::sanitize_scale(scale);
        let fresh = self.fresh.as_ref().is_some_and(|(at, _)| *at == frame);
        if !fresh || !crate::bigpicture::handoff::focused(ctx) || !ui.is_enabled()
            || !screen.is_finite() || !screen.is_positive()
        {
            return self.close(ctx).map(|(section, row)| (section, row, None));
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.notification_game_back(ctx) || self.back_from_resolution_more(ctx) {
                return None;
            }
            return self.close(ctx).map(|(section, row)| (section, row, None));
        }
        if *opened_frame == frame {
            ctx.request_repaint();
            return None; // the opening A or pointer click is never a selection
        }
        if notification_game_row(origin) {
            if !notification_game_origin(origin) {
                return self.close(ctx).map(|(section, row)| (section, row, None));
            }
            return self.draw_notification_game(ui, screen, s, input);
        }
        let official_sheet = option_sheet::applies(origin.section, origin.row);
        let menu = if official_sheet {
            // The dedicated appearance does not change the real option
            // source, order or selection. Reuse the existing picker engine.
            Some(crate::bigpicture::steam_ui::gap5_geometry::Menu::Proton)
        } else {
            gap4_menu(origin.section, origin.row)
        };
        let (screen, s) = if menu.is_some() {
            (screen, s) // measured adaptive option sheets own their individual row sizes
        } else {
            let Some(surface) = settings_compat_picker_surface(screen, screen, s) else {
                return self.close(ctx).map(|(section, row)| (section, row, None));
            };
            surface
        };
        let unit = if official_sheet {
            Some(option_sheet::css_unit(screen, s, ctx.pixels_per_point()))
        } else {
            menu.map(|_| gap4_unit.unwrap_or_else(||
                crate::bigpicture::steam_ui::gap5_picker::adaptive_unit(screen, s)))
        };
        let pointer = picker_pointer_active(ui);
        let browse_only = origin.section == POWER && power::idle_timeout_confirmation_blocked(ctx, origin.row);
        if pointer && (browse_only || self.idle_review_contact.is_some()) {
            // A press during the read cannot become a choice when its release
            // arrives after the readback. Retire it through a distinct neutral
            // frame, including egui retries of this frame.
            self.idle_review_contact = Some(frame);
        } else if self.idle_review_contact != Some(frame) {
            self.idle_review_contact = None;
        }
        let old_idle_contact = !browse_only && self.idle_review_contact.is_some();
        let (reflow, retired_pointer) = self.geometry.observe_surface(ctx, screen, s, unit, pointer);
        if !pointer { self.retire_guarded_pointer = false; }
        let reflow = reflow || self.guarded_revision == Some(frame) || self.region_revision_pending;
        let retired_pointer = retired_pointer || self.retire_guarded_pointer;
        let moved_in_batch = input.raw_move || input.dir.is_some();
        let sheet_id = origin.row.with(("listed-options", origin.section, *opened_frame));
        let indices = game_cap_visible_indices(origin, self.resolution_more);
        let more_index = indices.as_ref().filter(|indices| !self.resolution_more
            && indices.len() < origin.options.entries.len()).map(Vec::len);
        let horizontal_safe = !input.confirm && !pointer && !reflow && !retired_pointer;
        if horizontal_safe && input.dir == Some(Dir::Left) && self.resolution_more
            && self.focus.current.is_some()
        {
            self.back_from_resolution_more(ctx);
            return None;
        }
        let enter_more = horizontal_safe && input.dir == Some(Dir::Right)
            && more_index.is_some_and(|i| self.focus.current == Some(sheet_id.with(i)));
        let dir = input.dir.filter(|dir| !pointer && !reflow && matches!(dir, Dir::Up | Dir::Down));
        let reader_focus_before = self.focus.current;
        self.focus.begin_drawer(ui, dir, ((input.confirm && !moved_in_batch) || enter_more)
            && !pointer && !reflow && !retired_pointer && !browse_only && !old_idle_contact, |_| false, false);
        if reflow {
            // Keep the logical highlighted option; the shared renderer reveals
            // it at the new geometry before any distinct confirm is accepted.
            self.focus.moved = self.focus.current.is_some();
            self.focus.by_pointer = false;
            ctx.request_repaint();
        }
        let prior_focus = self.focus.current;
        let blocked_choice = moved_in_batch || reflow || retired_pointer;
        let region_picker=(origin.section,origin.row)==(DOWNLOADS,download_region_row_id());
        if (menu.is_some() || region_picker) && pointer && blocked_choice {
            // Even navigation-only rows and the generic confirm cue must not
            // receive a release that belongs to the previous sheet geometry.
            self.focus.suppress_drawer_pointer();
        }
        let night_window = origin.section == DISPLAY
            && ["disp-night-from", "disp-night-to"].iter().any(|k| origin.row == Id::unique(("bp-set-row", DISPLAY, *k)))
            && origin.options.entries.len() == 24 && origin.options.entries.first().is_some_and(|(k,_)| k.starts_with("night-window:"));
        let draft = self.night_draft_hour.filter(|_| night_window);
        let minutes: Vec<_> = draft.map(|hour| (0u8..60)
            .map(|m| super::display::night_hour_label(hour, m)).collect()).unwrap_or_default();
        let guarded_labels = origin.options.denied.as_ref().map(|guards| origin.options.entries.iter().enumerate()
            .map(|(i, (_, label))| match guards.get(i) { Some(Some(reason)) if !reason.is_empty() => format!("{label} · {reason}"),
                Some(_) => label.to_owned(), None => format!("{label} · {}", t!("Unavailable")) }).collect::<Vec<_>>());
        let names: Vec<_> = if draft.is_some() { minutes.iter().map(String::as_str).collect() }
            else if let Some(labels) = &guarded_labels { labels.iter().map(String::as_str).collect() }
            else { origin.options.entries.iter().map(|(_, label)| label.as_str()).collect() };
        let checked_option = if draft.is_some() {
            names.iter().position(|&label| label == origin.value.as_str())
        } else { origin.options.selected };
        let stage_title = night_window.then(|| super::display::night_picker_title(&origin.title, draft.is_some()));
        let title = stage_title.as_deref().unwrap_or(&origin.title);
        let selected = checked_option.unwrap_or(names.len());
        let outcome = if let Some(menu) = menu {
            let unit = unit.expect("adaptive sheet unit");
            // Only explicit picks from the fresh authoritative option snapshot may reach the backend.
            // Root dismisses; a nested catalogue contains only its real
            // child values. Its scrim/Back returns to the parent launcher.
            let mut visible: Vec<_> = indices.as_ref().map_or_else(||names.clone(),|indices|
                indices.iter().map(|&i|names[i]).collect());
            let checked = indices.as_ref().map_or(checked_option, |indices|
                origin.options.selected.filter(|&selected| selected < names.len()).and_then(|selected|
                    indices.iter().position(|i| *i==selected).or(more_index)));
            if more_index.is_some() { visible.push(t!("More options")); }
            let cancel_index = (!self.resolution_more && !compatibility_tool_listbox(origin))
                .then_some(visible.len());
            if cancel_index.is_some() { visible.push(t!("Cancel")); }
            let shown = if official_sheet {
                // Same focus, drag/reflow, terminal-frame, and real source
                // admission as the other native measured pickers.
                if compatibility_tool_listbox(origin) {
                    crate::bigpicture::steam_ui::gap5_picker::show_compatibility_tool_options(
                        ui, &mut self.focus, screen, sheet_id, &visible, checked, unit, s)
                } else if indices.is_some() {
                    crate::bigpicture::steam_ui::gap5_picker::show_settings_catalog(
                        ui, &mut self.focus, screen, sheet_id, &visible, checked, unit, s, more_index, cancel_index)
                } else if let Some(denied) = origin.options.denied.as_deref() {
                    crate::bigpicture::steam_ui::gap5_picker::show_guarded_settings_options(
                        ui, &mut self.focus, screen, sheet_id, &visible, checked, unit, s, cancel_index, denied)
                } else if region_picker && self.region_revision_pending {
                    // route_row already mapped the old key to this exact option.
                    // Retain its highlight while the new rows retire old input.
                    crate::bigpicture::steam_ui::gap5_picker::show_remapped_region_options(
                        ui, &mut self.focus, screen, sheet_id, &visible, checked, unit, s, cancel_index)
                } else {
                    crate::bigpicture::steam_ui::gap5_picker::show_settings_options(
                        ui, &mut self.focus, screen, sheet_id, &visible, checked, unit, s, cancel_index)
                }
            } else if indices.is_some() {
                crate::bigpicture::steam_ui::gap5_picker::show_catalog(ui, &mut self.focus, screen, sheet_id, menu,
                    &visible, checked, unit, s, if self.resolution_more { t!("More options") } else { &origin.title },
                    more_index, cancel_index)
            } else {
                crate::bigpicture::steam_ui::gap5_picker::show_with_title(ui, &mut self.focus, screen, sheet_id, menu,
                    &visible, checked, unit, s, title)
            };
            let allowed_horizontal = enter_more && matches!(shown, primitives::SpDropdownOutcome::Selected(i) if Some(i)==more_index);
            if (blocked_choice && !allowed_horizontal && matches!(shown, primitives::SpDropdownOutcome::Selected(_)))
                || (pointer && (reflow || retired_pointer) && shown == primitives::SpDropdownOutcome::Cancelled)
            {
                // Reject before translating the renderer's More/Cancel indices
                // or accepting an outside release on a moved scrim. If the
                // physical sheet is impossible, the next neutral paint still
                // closes it; explicit Escape/B was handled before this path.
                self.focus.current = prior_focus;
                self.focus.by_pointer = false;
                self.focus.moved = prior_focus.is_some();
                ctx.request_repaint();
                return None;
            }
            match shown {
                primitives::SpDropdownOutcome::Selected(index) if Some(index)==cancel_index =>
                    primitives::SpDropdownOutcome::Cancelled,
                primitives::SpDropdownOutcome::Selected(index) if Some(index)==more_index => {
                    // More is a navigation-only action. Leave the full origin
                    // and same fresh source in place, but start a new sheet
                    // pass so the old A/tap cannot select a different cap.
                    self.resolution_more=true;
                    self.resolution_more_parent = Some(index);
                    self.focus=crate::bigpicture::focus::Focus::default();
                    if let Some((_,opened))=self.opened.as_mut(){*opened=frame;}
                    ctx.request_repaint();
                    return None;
                }
                primitives::SpDropdownOutcome::Selected(index) => {
                    match indices.as_ref() {
                        Some(indices)=>indices.get(index).copied().map_or(primitives::SpDropdownOutcome::Cancelled,
                            primitives::SpDropdownOutcome::Selected),
                        None=>primitives::SpDropdownOutcome::Selected(index),
                    }
                }
                outcome => outcome,
            }
        } else {
            primitives::sp_dropdown_overlay_owned_with_choice_gate(ui, &mut self.focus, screen,
                title, &names, selected, s, sheet_id, origin.row, false, browse_only || old_idle_contact)
        };
        if region_picker && pointer && (reflow || retired_pointer)
            && outcome==primitives::SpDropdownOutcome::Cancelled {
            self.focus.current=prior_focus;
            self.focus.by_pointer=false;
            self.focus.moved=prior_focus.is_some();
            ctx.request_repaint();
            return None;
        }
        if self.region_revision_pending && outcome==primitives::SpDropdownOutcome::Open
            && ctx.current_pass_index()==0 && !ctx.will_discard()
            && self.focus.current.is_some() && self.focus.reader_visible_focus(ctx)==self.focus.current {
            // Only the actual newly painted focused option arms a later
            // distinct frame; never a discarded or unregistered option.
            self.region_revision_pending=false;
            self.guarded_revision=Some(frame);
            ctx.request_repaint();
        }
        if outcome == primitives::SpDropdownOutcome::Open && public_reader_settings_catalogue(origin, i18n::language()) {
            let focus = self.focus.reader_visible_focus(ctx);
            let wheel = ui.input(|i| i.smooth_scroll_delta.y != 0.0);
            if let Some(id) = focus {
                if Some(id) == reader_focus_before && !blocked_choice && !pointer && !wheel {
                    self.reader_language_paint = Some((frame, ctx.cumulative_pass_nr(), id));
                } else {
                    // The movement/reflow frame may reveal a row, but the
                    // next neutral visible paint is the speech witness.
                    ctx.request_repaint();
                }
            }
        }
        match outcome {
            primitives::SpDropdownOutcome::Open => None,
            primitives::SpDropdownOutcome::Cancelled => {
                if self.back_from_resolution_more(ctx) { None }
                else { self.close(ctx).map(|(section, row)| (section, row, None)) }
            }
            primitives::SpDropdownOutcome::Selected(index) => {
                if moved_in_batch || reflow || retired_pointer || browse_only || old_idle_contact {
                    self.focus.current = prior_focus;
                    self.focus.by_pointer = false;
                    ctx.request_repaint();
                    return None;
                }
                if night_window && draft.is_none() && index < 24 {
                    self.night_draft_hour = Some(index as u8);
                    self.focus = crate::bigpicture::focus::Focus::default();
                    if let Some((_, at)) = self.opened.as_mut() { *at = frame; }
                    ctx.request_repaint();
                    return None;
                }
                if origin.options.denied.as_ref().is_some_and(|guards| !matches!(guards.get(index), Some(None))) {
                    ctx.request_repaint(); return None;
                }
                let valid = index < names.len() && Some(index) != checked_option;
                let value = draft.and_then(|h| u8::try_from(index).ok().and_then(|m| super::display::night_minute_key(h, m))).unwrap_or(index);
                let pick = self.fresh.take().filter(|_| valid).map(|(_, step)| (step, value));
                self.close(ctx).map(|(section, row)| (section, row, pick))
            }
        }
    }
}

fn covering_modal_flags(
    lock_screen: bool,
    launch_modal: bool,
    bt_forget_confirm: bool,
    bt_pair_modal: bool,
    eject_confirm: bool,
    signout_guard: bool,
    wifi_modal: bool,
) -> bool {
    lock_screen
        || launch_modal
        || bt_forget_confirm
        || bt_pair_modal
        || eject_confirm
        || signout_guard
        || wifi_modal
}

/// Higher-priority modals/guards that must immediately take input ownership
/// over any Settings dropdown or in-flight display mode preview.
fn covering_modal_active(bp: &BigPicture) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wifi_modal = bp.settings.wifi_modal.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let wifi_modal = false;
    covering_modal_flags(
        bp.is_lock_screen_active(),
        bp.launch_modal_owns_input(),
        bp.settings.bt_forget_confirm.is_some(),
        bp.settings.bt_pair_modal.is_some(),
        bp.settings.eject_confirm.is_some(),
        bp.settings.signout_guard.is_some(),
        wifi_modal,
    )
}

pub(super) fn listed_dropdown_root(bp: &BigPicture) -> bool {
    bp.is_steam_skin() && matches!(bp.page(), Page::Settings)
        && !bp.osk_open() && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_dialog && !bp.pin_modal_open() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !covering_modal_active(bp)
        && !network_details_open(bp) && !storage_details_open(bp)
        && bp.settings.bluetooth_overview_parent.is_none()
        && !controller_calibration_active(bp)
}

fn section_stable_root_row(section: usize) -> Option<Id> {
    let key = match section {
        AUDIO => "audio-output-device",
        DISPLAY => "disp-max-game-resolution",
        SYSTEM => "gen-lang",
        BLUETOOTH => "bt-refresh",
        DOWNLOADS => "dl-limit-bw",
        KEYBOARD => osk_position_dropdown::ROW_KEY,
        NOTIFICATIONS => "notif-toast-corner",
        ACCESSIBILITY => "disp-reader-language",
        _ => return None,
    };
    Some(Id::unique(("bp-set-row", section, key)))
}

fn resolve_listed_restore_target(bp: &BigPicture, section: usize, row: Id) -> Id {
    if bp.focus.exists(row) {
        return row;
    }
    let stable = section_stable_root_row(section);
    // While a dropdown overlay is open, SettingsRowPass::render still registers
    // every live row into `bp.focus` while `root_row_ids` remains frozen from
    // before the dropdown opened. Prefer live `bp.focus` witnesses first so
    // hotplug-removed rows (e.g. audio-bt-profile-* or disp-resolution) fall
    // back to a surviving root row rather than dangling on a deleted ID.
    if let Some(fallback) = stable.filter(|&id| bp.focus.exists(id)) {
        return fallback;
    }
    if let Some(fallback) = bp.settings.root_row_ids.iter().copied().find(|&id| bp.focus.exists(id)) {
        return fallback;
    }
    if bp.settings.root_rendered && !bp.settings.root_row_ids.is_empty() {
        if bp.settings.root_row_ids.contains(&row) {
            return row;
        }
        if let Some(fallback) = stable.filter(|id| bp.settings.root_row_ids.contains(id)) {
            return fallback;
        }
        return bp.settings.root_row_ids[0];
    }
    row
}

pub(super) fn restore_listed_choice(bp: &mut BigPicture, section: usize, row: Id) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == section {
        let target = resolve_listed_restore_target(bp, section, row);
        if target != row {
            bp.settings.last_row_index = None;
            bp.settings.rows_paused = None;
        }
        bp.focus.redirect_direction(target);
        bp.settings.last_focus = Some(target);
        bp.settings.pending_step = None;
    }
}

pub(super) fn consume_listed_back(bp: &mut BigPicture) -> bool {
    let Some(ctx) = bp.settings.listed_dropdown.context.clone() else { return false };
    if let Some(preview)=bp.settings.listed_dropdown.mode_preview.as_mut().filter(|p|!p.detached) {
        preview.request_cancel(&dock_profile::mode_snapshot(),std::time::Instant::now());
        ctx.request_repaint(); return true;
    }
    if let Some(draft) = bp.settings.listed_dropdown.keyboard_layout.as_mut() {
        draft.request_back(ctx.cumulative_frame_nr());
        ctx.request_repaint();
        return true;
    }
    if wishlist_category_picker::cancel(bp, &ctx) { return true; }
    if bp.settings.listed_dropdown.notification_game_back(&ctx) { return true; }
    if bp.settings.listed_dropdown.back_from_resolution_more(&ctx) {
        return true;
    }
    if let Some((section, row)) = bp.settings.listed_dropdown.close(&ctx) {
        restore_listed_choice(bp, section, row);
        true
    } else {
        false
    }
}

// Only Downloads' actual region row uses an empty listed model as a
// passive selector shape. A single *unselected* Automatic entry is still
// a real change when reverting a valid saved manual policy.
fn download_region_has_choice(menu: Option<&ChoiceOptions>) -> bool {
    menu.is_some_and(|options| options.entries.iter().enumerate()
        .any(|(index,_)|Some(index) != options.selected))
}

fn download_region_row_id() -> Id {
    Id::unique(("bp-set-row",DOWNLOADS,"dl-region"))
}

fn download_region_request_key(key:&str)->Option<(u64,u64,&str)> {
    let (scope,tail)=key.split_once(":region-request:")?;
    let (request,id)=tail.split_once(':')?;
    let (scope,request)=(scope.parse::<u64>().ok()?,request.parse::<u64>().ok()?);
    (scope!=0&&request!=0&&!id.is_empty()).then_some((scope,request,id))
}

fn download_region_remap(opened: &ListedChoiceOrigin, current: &ListedChoiceOrigin) -> Option<Vec<usize>> {
    let region = (DOWNLOADS, download_region_row_id());
    if (opened.section, opened.row) != region || (current.section, current.row) != region
        || opened.title != current.title || opened.value != current.value
        || opened.options.entries.is_empty()
    { return None; }
    let source=|key:&str|download_region_request_key(key).map(|(scope,request,_)|(scope,request));
    let scope = source(&opened.options.entries.first()?.0)?;
    let mut all_keys = std::collections::HashSet::new();
    if current.options.entries.iter().any(|(key, _)| source(key) != Some(scope) || !all_keys.insert(key))
        || opened.options.entries.iter().any(|(key, _)| source(key) != Some(scope))
    { return None; }
    let selected = |origin: &ListedChoiceOrigin| -> Option<String> {
        origin.options.selected.and_then(|i| origin.options.entries.get(i)).map(|(key, _)| key.clone())
    };
    if opened.options.selected.is_some_and(|i| i >= opened.options.entries.len())
        || current.options.selected.is_some_and(|i| i >= current.options.entries.len())
        || selected(opened) != selected(current)
    { return None; }
    let mut used = std::collections::HashSet::new();
    opened.options.entries.iter().map(|entry| {
        let mut matches = current.options.entries.iter().enumerate().filter(|(_, row)| row.0 == entry.0);
        let (index, actual) = matches.next()?;
        (actual == entry && matches.next().is_none() && used.insert(index)).then_some(index)
    }).collect()
}

// The canonical badge renderer, not a loose bracket/prefix heuristic,
// defines this one exception. Every original key survives unchanged and
// the current exact selected identity must still own its displayed value.
fn download_region_homonym_remap(opened:&ListedChoiceOrigin,current:&ListedChoiceOrigin,
    badges:&std::collections::BTreeMap<String,String>)->Option<Vec<usize>> {
    let region=(DOWNLOADS,download_region_row_id());
    if (opened.section,opened.row)!=region || (current.section,current.row)!=region
        || opened.title!=current.title || opened.options.denied.is_some() || current.options.denied.is_some() {
        return None;
    }
    let old_selection=opened.options.entries.get(opened.options.selected?)?;
    let new_selection=current.options.entries.get(current.options.selected?)?;
    if old_selection.0!=new_selection.0 || opened.value!=old_selection.1 || current.value!=new_selection.1 {
        return None;
    }
    let mut normalized=current.clone();
    let mut changed=false;
    for (key,caption) in &opened.options.entries {
        let (index,actual)=current.options.entries.iter().enumerate().find(|(_,entry)|entry.0==*key)?;
        if actual.1==*caption {continue;}
        let (scope,request,id)=download_region_request_key(key)?;
        let prefix=super::downloads::native_region_badge(id,"");
        if id=="auto" || caption.starts_with(prefix.as_str())
            || badges.get(key)!=Some(caption)
            || actual.1!=super::downloads::native_region_badge(id,caption) {
            return None;
        }
        // A newly admitted exact peer must prove that this particular old
        // unbadged base caption became a homonym. No arbitrary rename or
        // prefix alone can authorize a live presentation change.
        let new_peer=current.options.entries.iter().any(|(peer,shown)| {
            download_region_request_key(peer).is_some_and(|(s,r,peer_id)|
                s==scope && r==request && peer_id!="auto" && peer_id!=id
                && !opened.options.entries.iter().any(|(old,_)|old==peer)
                && badges.get(peer)==Some(caption)
                && shown!=&actual.1 && shown==&super::downloads::native_region_badge(peer_id,caption))
        });
        if !new_peer{return None;}
        normalized.options.entries[index].1=caption.clone();
        changed=true;
    }
    if !changed{return None;}
    normalized.value=opened.value.clone();
    // Preserve every original same-scope/unique-key/exact selected guard.
    download_region_remap(opened,&normalized)
}

#[derive(Clone,Copy)]
struct DownloadRegionRetirement { frame: u64, pointer: bool }

fn download_region_retirement_key(ctx: &egui::Context) -> Id {
    Id::unique(("download-region-retired",ctx.viewport_id()))
}

fn retire_download_region_row(picker: &mut ListedDropdown, ctx: &egui::Context) {
    let id=download_region_row_id();
    picker.retire_row(DOWNLOADS,id);
    if picker.opened.as_ref().is_some_and(|(origin,_)|
        (origin.section,origin.row)==(DOWNLOADS,id)) {
        // Close immediately: even another pass receiving a fresh catalogue
        // must not revive the old option gesture or its cancel-only overlay.
        let _ = picker.close(ctx);
    }
    let frame=ctx.cumulative_frame_nr();
    let pointer=ctx.input(|i|i.pointer.primary_pressed() || i.pointer.primary_down()
        || i.pointer.primary_released());
    let key=download_region_retirement_key(ctx);
    let lease_key=Id::unique(("w21-settings-body-pointer",ctx.viewport_id()));
    ctx.data_mut(|data|{
        if data.get_temp::<W21BodyPointer>(lease_key).is_some_and(|lease|lease.id==id) {
            data.remove::<W21BodyPointer>(lease_key);
        }
        data.insert_temp(key,DownloadRegionRetirement{frame,pointer});
    });
}

fn download_region_recovery_ready(ctx: &egui::Context) -> bool {
    let frame=ctx.cumulative_frame_nr();
    let (pressed,down,released)=ctx.input(|i|(i.pointer.primary_pressed(),
        i.pointer.primary_down(),i.pointer.primary_released()));
    let key=download_region_retirement_key(ctx);
    ctx.data_mut(|data|{
        let Some(mut retired)=data.get_temp::<DownloadRegionRetirement>(key) else {return true;};
        if retired.frame==frame {return false;}
        if retired.pointer && (pressed || down || released) {
            // Discard the old release as well as its original press. Keep a
            // frame fence if another egui pass observes the same event batch.
            retired.frame=frame;
            retired.pointer=down;
            data.insert_temp(key,retired);
            return false;
        }
        data.remove::<DownloadRegionRetirement>(key);
        true
    })
}

fn download_region_route_ready(picker: &mut ListedDropdown,ctx: &egui::Context,
    section: usize,id: Id,menu: Option<&ChoiceOptions>) -> bool {
    if section != DOWNLOADS || id != download_region_row_id() {return true;}
    if !download_region_has_choice(menu) {
        retire_download_region_row(picker,ctx);
        return false;
    }
    download_region_recovery_ready(ctx)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn route_listed_setting_row(
    bp: &mut BigPicture, ctx: &egui::Context, id: Id, title: &str, value: &str,
    visible: bool, activated: bool, step: StepAct,
) {
    route_listed_setting_row_with_position(bp, ctx, id, title, value, visible, activated, step, None);
}

#[allow(clippy::too_many_arguments)]
fn route_listed_setting_row_with_position(
    bp: &mut BigPicture, ctx: &egui::Context, id: Id, title: &str, value: &str,
    visible: bool, activated: bool, step: StepAct,
    position_visit: Option<osk_position_dropdown::PositionPrefsVisit>,
) {
    let section = bp.settings.section;
    if !download_region_route_ready(&mut bp.settings.listed_dropdown,ctx,section,id,step.menu.as_ref()) {
        return;
    }
    if !visible || !listed_dropdown_root(bp) {
        return;
    }
    let open = activated && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx) && crate::bigpicture::handoff::focused(ctx);
    let overlay = is_osk_overlay_position(section, id);
    if open && overlay && (position_visit != Some(osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx))
        || ctx.viewport_id() != egui::ViewportId::ROOT)
    {
        return;
    }
    if !open && !bp.settings.listed_dropdown.is_open() {
        return;
    }
    let Some(options) = step.menu.clone() else {
        bp.settings.listed_dropdown.retire_row(section, id);
        return;
    };
    let origin = ListedChoiceOrigin {
        section, row: id, title: title.to_owned(), value: value.to_owned(), options,
    };
    bp.settings.listed_dropdown.route_row(ctx, origin, step, open);
    if open {
        if overlay { bp.settings.listed_dropdown.position_visit = position_visit; }
        restore_listed_choice(bp, section, id);
    }
}

/// Positions relative to the row's left edge. Measurement and painting must share these:
/// a fixed 100px text floor used to paint labels over the selector in narrow content panes.
#[derive(Clone, Copy, Debug)]
pub(super) struct SettingsDropdownColumns {
    pub(super) label_left: f32,
    pub(super) label_right: f32,
    pub(super) selector_left: f32,
    pub(super) selector_right: f32,
}

/// The full Steam selector matches real equivalent choices (e.g. language,
/// keyboard positioning and the color filter). Aurora-specific choices use the
/// compact action column, not a full-width Steam system-control lookalike.
pub(super) fn settings_dropdown_uses_compact_column(key: &str) -> bool {
    matches!(key,
        "disp-refresh-rate" | "disp-color-preset"
        | "ctrl-global-virtual-target" | "ctrl-global-face-layout" | "ctrl-hints"
        | "storage-default-drive" | "dl-speed" | "dl-region"
    )
}

pub(super) fn settings_dropdown_preferred_width(key: &str, value_width: f32, scale: f32) -> f32 {
    const COMPACT_MIN: f32 = 160.0;
    const COMPACT_MAX: f32 = 205.0;
    if !settings_dropdown_uses_compact_column(key) {
        return steam_skin_settings::SETTINGS_SELECTOR_WIDTH;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let ink = if value_width.is_finite() { value_width.max(0.0) / scale } else { 0.0 };
    // Same padding/caret as the standard box; long text still ellipsizes.
    (ink + 52.0).clamp(COMPACT_MIN, COMPACT_MAX)
}

#[test]
fn w37_picker_short_and_auto_viewport_keeps_a_complete_physical_target() {
    for scale in [0.67, 1.0, 1.25, 1.42, 1.5] {
        let whole = Rect::from_min_size(pos2(33.0, 17.0), vec2(1280.0, 720.0));
        assert_eq!(settings_compat_picker_surface(whole, whole, scale), Some((whole, scale)));
        // The delivered bottom clip can be far shorter than its owner.
        let clip = Rect::from_min_size(pos2(53.0, 400.0), vec2(300.0, 125.0));
        let (view, fit) = settings_compat_picker_surface(whole, clip, scale).unwrap();
        assert_eq!(view, clip);
        assert!(fit <= scale && fit >= 0.5);
        let row = paint::row_height(crate::bigpicture::steam_skin::SpMetrics::FIELD_ROW_HEIGHT, fit);
        assert!(view.height() * 0.85 - 64.0 * fit >= row);
        assert!(row >= paint::MIN_HIT_TARGET_PX);
        assert!(view.height() * 0.075 >= 5.2 * fit, "entry animation stays inside the viewport");
    }
    let thin_auto = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 92.0));
    assert!(settings_picker_fits(thin_auto, 0.67));
    assert!(thin_auto.height() * 0.85 - 64.0 * 0.67 < paint::MIN_HIT_TARGET_PX);
    let (_, scale) = settings_compat_picker_surface(thin_auto, thin_auto, 0.67).unwrap();
    assert!(scale < 0.67);
    assert!(thin_auto.height() * 0.85 - 64.0 * scale >= paint::MIN_HIT_TARGET_PX);
    let impossible = Rect::from_min_size(pos2(0.0, 0.0), vec2(150.0, 80.0));
    assert!(settings_compat_picker_surface(impossible, impossible, 1.5).is_none());
}

#[test]
fn w37_picker_reflow_retires_pointer_until_release_and_rejects_same_frame_replay() {
    let mut geometry = SettingsPickerGeometry::default();
    let a = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 500.0));
    let b = Rect::from_min_size(pos2(0.0, 10.0), vec2(600.0, 200.0));
    assert_eq!(geometry.observe(1, a, 1.0, None, true), (false, false));
    assert_eq!(geometry.observe(2, b, 1.42, None, true), (true, true));
    assert_eq!(geometry.observe(2, b, 1.42, None, true), (true, true));
    assert_eq!(geometry.observe(2, b, 1.42, None, false), (true, true),
        "discarded paint with missing raw contact is not a new neutral frame");
    assert_eq!(geometry.observe(3, b, 1.42, None, true), (false, true));
    assert_eq!(geometry.observe(3, b, 1.42, None, false), (false, true),
        "same-frame projected release cannot clear a retired contact");
    assert_eq!(geometry.observe(4, b, 1.42, None, false), (false, false));
    assert_eq!(geometry.observe(5, b, 1.42, None, true), (false, false));
}

#[test]
fn w51_listed_picker_geometry_detects_independent_text_contrast_and_dpr() {
    let mut geometry = SettingsPickerGeometry::default();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 530.0));
    let base = ListedPickerAppearance { viewport: egui::ViewportId::ROOT,
        pixels_per_point: 1.0_f32.to_bits(), text_pct: 100, contrast: false };
    let text = ListedPickerAppearance { text_pct: 150, ..base };
    let contrast = ListedPickerAppearance { contrast: true, ..text };
    let auto = ListedPickerAppearance { pixels_per_point: 1.42_f32.to_bits(), ..contrast };
    for (frame, appearance, expected) in [(1, base, false), (2, text, true),
        (3, contrast, true), (4, auto, true), (5, auto, false)]
    {
        assert_eq!(geometry.observe_layout(frame, bounds, 1.0, Some(0.6), Some(appearance), false),
            (expected, false), "appearance changed without logical viewport/scale/unit changing");
    }
}

#[test]
fn w52_settings_option_sheet_t150_reflow_drains_contact_and_cancel_returns_exact_source() {
    use egui::{Event, Modifiers, PointerButton};
    for (section, key) in [
        #[cfg(target_os = "linux")]
        (COMPATIBILITY,"compat-tool"),
        (AUDIO,"audio-output-device"),
        (AUDIO,"audio-input-source"),(DOWNLOADS,"dl-region"),
        (ACCESSIBILITY,"disp-acc-colorblind"),(ACCESSIBILITY,"disp-reader-language"),
        (NOTIFICATIONS,"notif-toast-corner")] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,620.0));
        let old = Rect::from_min_size(pos2(10.0,45.0),vec2(830.0,515.0));
        let short = Rect::from_min_size(pos2(35.0,60.0),vec2(320.0,220.0));
        let row=Id::unique(("bp-set-row",section,key));
        let mut sheet=ListedDropdown::default();
        let mut time=0.0;
        let mut draw=|sheet:&mut ListedDropdown, clip:Rect, open:bool, dir:Option<Dir>,
            confirm:bool, raw_move:bool, events:Vec<Event>| {
            time+=0.25;
            let mut result=None;
            let mut hit=None;
            let mut raw=egui::RawInput { focused:true,screen_rect:Some(screen),time:Some(time),events,..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(1.42);
            let mut out=ctx.run_ui(raw,|ui|{
                let step=keyed_menu_step((0..12).map(|i|(i.to_string(),
                    format!("Option {i}: a very long localized choice with several words for wrapping"))),
                    Some(10),|_,_,_,_|panic!("fixture must never write settings"));
                let origin=ListedChoiceOrigin { section,row,title:"Fixture title".into(),value:"10".into(),
                    options:step.menu.clone().unwrap() };
                sheet.route_row(&ctx,origin,step,open);
                result=sheet.draw(ui,clip,1.5,&SettingsDropdownFrame{dir,confirm,raw_move,..Default::default()},None)
                    .map(|(s,r,pick)|{assert_eq!((s,r),(section,row));pick.map(|(_,i)|i)});
                hit=sheet.focus.current.and_then(|id|ctx.read_response(id)).map(|r|r.interact_rect);
            });
            textures.finish(&mut out);
            (result,hit)
        };
        assert_eq!(draw(&mut sheet,old,true,None,true,false,vec![]).0,None);
        let (_,hit)=draw(&mut sheet,old,false,None,false,false,vec![]);
        let hit=hit.expect("actual selected row hit");
        assert!(old.contains_rect(hit) && hit.height()>=paint::MIN_HIT_TARGET_PX-0.01);
        let point=hit.center();
        let edge=|pressed|Event::PointerButton{pos:point,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        assert_eq!(draw(&mut sheet,old,false,None,false,false,vec![Event::PointerMoved(point),edge(true)]).0,None);
        assert_eq!(draw(&mut sheet,short,false,None,true,false,vec![edge(false)]).0,None,
            "old physical contact/confirm cannot activate a new option geometry");
        assert_eq!(draw(&mut sheet,short,false,None,false,false,vec![]).0,None);
        assert_eq!(draw(&mut sheet,short,false,None,true,true,vec![]).0,None,
            "mixed same-frame confirm/move cannot write");
        // The compatibility list has no invented Cancel option; its real
        // last row must be reachable and its existing Escape/Back closes with
        // no write. Other measured sheets retain their explicit Cancel row.
        #[cfg(target_os = "linux")]
        let compatibility = section == COMPATIBILITY;
        #[cfg(not(target_os = "linux"))]
        let compatibility = false;
        if compatibility {
            assert_eq!(draw(&mut sheet,short,false,Some(Dir::Down),false,true,vec![]).0,None);
            let sheet_id = row.with(("listed-options", section, sheet.opened.as_ref().unwrap().1));
            assert_eq!(sheet.focus.current, Some(sheet_id.with(11usize)));
            assert!(ctx.read_response(sheet_id.with(12usize)).is_none());
            let escape = Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: Modifiers::NONE };
            assert_eq!(draw(&mut sheet,short,false,None,true,false,vec![escape]).0,Some(None));
        } else {
            for _ in 0..2 {
                assert_eq!(draw(&mut sheet,short,false,Some(Dir::Down),false,true,vec![]).0,None);
            }
            assert_eq!(draw(&mut sheet,short,false,None,true,false,vec![]).0,Some(None));
        }
        assert!(!sheet.is_open());
    }
}

// A real upward contact starts inside the painted list and can travel to the
// top of the input viewport. A short vertical change can still be a drag:
// the production threshold is Euclidean distance > 8, not vertical distance.
#[cfg(test)]
fn w53_compat_clip_drag(
    variant: &str, screen: Rect, body: Rect, rows: &[Rect],
) -> Result<(usize, egui::Pos2, egui::Pos2), String> {
    let min = paint::MIN_HIT_TARGET_PX;
    // Remaining travel to the last measured row's bottom. Native trailing
    // padding only extends the clamp beyond this. No bottom-clipped target
    // can exist in that extra range: even the last row is already visible.
    let scroll = rows.last().map_or(0.0, |r| (r.bottom() - body.bottom()).max(0.0));
    let reach = (body.bottom() - screen.top()).min(scroll);
    if body.height() >= min {
        for (i, row) in rows.iter().enumerate().skip(1) {
            // After translation by -dy, intersect(row, body) must have >=44
            // points of height, with strictly more than 3 below the body.
            let lo = (row.top() - body.bottom() + min).max(0.0);
            let hidden_limit = row.bottom() - body.bottom() - 3.0;
            let hi = reach.min(hidden_limit);
            if hi < lo || lo >= hidden_limit || hi <= 0.0 { continue; }
            // Prefer slack; also consider a reachable inclusive endpoint if
            // rounding the midpoint to pointer coordinates touches a boundary.
            for dy in [lo + (hi - lo) * 0.5, lo, hi] {
                let y_min = body.top().max(screen.top() + dy);
                let start = pos2(body.center().x, y_min + (body.bottom() - y_min) * 0.5);
                let end = start + vec2(if dy <= 8.0 { 10.0 } else { 0.0 }, -dy);
                let travel = start.y - end.y;
                let translated = row.translate(vec2(0.0, -travel));
                if travel > 0.0 && travel <= scroll && (start - end).length() > 8.0
                    && body.contains(start) && screen.contains(end)
                    && translated.bottom() > body.bottom() + 3.0
                    && translated.intersect(body).height() >= min {
                    return Ok((i, start, end));
                }
            }
        }
    }
    Err(format!("fixture precondition: no reachable bottom-clipped option; variant={variant} \
        screen={screen:?} body={body:?} rows={rows:?} scroll_room_to_last_row={scroll} drag_limit={reach}"))
}

#[test]
fn w53_compat_drag_fixture_uses_reachable_interval_and_rejects_flat_rows() {
    let body = Rect::from_min_size(egui::Pos2::ZERO, vec2(350.0, 270.0));
    let row = |top, height| Rect::from_min_size(pos2(0.0, top), vec2(350.0, height));
    let mut rows: Vec<_> = (0..11).map(|i| row(i as f32 * 44.0, 44.0)).collect();
    rows.push(row(484.0, 80.0));
    // The old half-visible sample needs 276 points; the real interval
    // includes offsets 258..=270 inside this 270-point input viewport.
    let (i, start, end) = w53_compat_clip_drag("tight reach", body, body, &rows).unwrap();
    assert_eq!(i, 11);
    assert!((258.0..=270.0).contains(&(start.y - end.y)));
    // A thin surplus over the required hidden edge leaves <1 point of
    // vertical travel. A diagonal contact still crosses the real drag slop.
    let short_body = Rect::from_min_size(egui::Pos2::ZERO, vec2(350.0, 150.0));
    let short_rows = [row(0.0, 80.0), row(80.0, 74.0), row(154.0, 44.0)];
    let (_, a, b) = w53_compat_clip_drag("short drag", short_body, short_body, &short_rows).unwrap();
    assert!(a.y > b.y && a.y - b.y < 1.0 && (a - b).length() > 8.0);
    rows[11] = row(484.0, 44.0);
    let err = w53_compat_clip_drag("all-44", body, body, &rows).unwrap_err();
    for field in ["fixture precondition", "variant=all-44", "body=", "rows=", "scroll_room"] {
        assert!(err.contains(field), "{err}");
    }
}

// Exercises the actual Compatibility root, which exists only on Linux.
// The shared reflow fixture above still runs all real common rows elsewhere.
#[cfg(target_os = "linux")]
#[test]
fn w53_compat_clipped_touch_reveals_before_selecting_exact_build() {
    use egui::{Event, Modifiers, PointerButton};
    use crate::bigpicture::{Press, steam_ui::gap5_picker::compatibility_test_geometry};
    let source=Id::unique(("bp-set-row",COMPATIBILITY,"compat-tool"));
    for (scale,ppp,phrase) in [
        (1.0_f32,1.0_f32,"Synthetic Compatibility Build"),
        (1.42,1.42,"Синтетическая версия совместимости"),
        (1.5,1.42,"合成兼容性测试工具版本"),
    ] {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts|opts.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(350.0,350.0));
        let clip=Rect::from_min_max(pos2(0.0,40.0),pos2(350.0,310.0));
        let labels:Vec<_>=(0..16).map(|i|if i==0{"Default".to_owned()}else{
            // Explicit lines force real multiline ink on every font/DPR;
            // do not assume one host's soft-wrap points or invent row heights.
            format!("{phrase} {i}\nPreview\nARM64\n{phrase}\nBuild {i}\nCompatibility")
        }).collect();
        let mut bp=BigPicture::default();
        bp.open_settings_at(COMPATIBILITY,0.0);
        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
        bp.sync_skin_with_ctx(&ctx);
        let mut time=0.0;
        let mut drive=|bp:&mut BigPicture,body:Rect,open:bool,events:Vec<Event>,mut presses:Vec<(Press,bool)>|{
            time+=0.25;
            let mut result=None;
            let mut raw=egui::RawInput{screen_rect:Some(screen),focused:true,time:Some(time),events,..Default::default()};
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(ppp);
            let mut out=ctx.run_ui(raw,|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                let captured=capture_settings_dropdown(bp,&ctx,&mut presses,true,true);
                let step=keyed_menu_step(labels.iter().enumerate().map(|(i,label)|(format!("fixture-build:{i}"),label.clone())),
                    Some(0),|_,_,_,_|panic!("never run actual compatibility write"));
                route_listed_setting_row(bp,&ctx,source,"Fixture",&labels[0],true,open,step);
                if let Some((section,row,pick))=bp.settings.listed_dropdown.draw(ui,body,scale,&captured,None){
                    restore_listed_choice(bp,section,row);
                    assert_eq!((section,row),(COMPATIBILITY,source));
                    result=Some(pick.map(|(step,index)|(index,step.menu.unwrap().entries[index].0.clone())));
                }
            });
            textures.finish(&mut out);
            result
        };
        let key=|bp:&BigPicture|source.with(("listed-options",COMPATIBILITY,
            bp.settings.listed_dropdown.opened.as_ref().unwrap().1));
        let click=|pos,pressed|Event::PointerButton{pos,pressed,button:PointerButton::Primary,modifiers:Modifiers::NONE};
        assert_eq!(drive(&mut bp,clip,true,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        let sheet=key(&bp);
        let (body,rows,_)=compatibility_test_geometry(&ctx,sheet,labels.len());
        let min=paint::MIN_HIT_TARGET_PX;
        let variant=format!("{phrase}, scale={scale}, dpr={ppp}");
        let (target,start,end)=w53_compat_clip_drag(&variant,ctx.content_rect(),body,&rows)
            .unwrap_or_else(|err|panic!("{err}"));
        let before=rows[target];
        assert_eq!(drive(&mut bp,clip,false,vec![Event::PointerMoved(start),click(start,true)],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![Event::PointerMoved(end)],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![click(end,false),Event::PointerGone],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        let (body,rows,_)=compatibility_test_geometry(&ctx,sheet,labels.len());
        let actual=rows[target];
        assert!(((before.top()-actual.top())-(start.y-end.y)).abs()<0.05,
            "real drag displacement; variant={variant} before={before:?} actual={actual:?} start={start:?} end={end:?}");
        let visible=actual.intersect(body);
        assert!(actual.bottom()>body.bottom()+3.0 && visible.height()>=min,
            "actual tall clipped row={actual:?} body={body:?}");
        let point=visible.center();
        assert_eq!(drive(&mut bp,clip,false,vec![Event::PointerMoved(point),click(point,true)],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![click(point,false)],vec![]),None,
            "clipped row may reveal, never emit the fresh StepAct");
        assert!(bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.settings.listed_dropdown.focus.current,Some(sheet.with(target)));
        // Attempt a premature confirm on the moving geometry itself.
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![(Press::A,false)]),None);
        let (body,rows,reveal)=compatibility_test_geometry(&ctx,sheet,labels.len());
        assert!(!reveal && body.expand(0.02).contains_rect(rows[target]));
        assert_eq!(bp.settings.listed_dropdown.focus.current,Some(sheet.with(target)));
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        // An old live press may not be released onto a shifted viewport.
        let point=rows[target].center();
        assert_eq!(drive(&mut bp,clip,false,vec![Event::PointerMoved(point),click(point,true)],vec![]),None);
        let shifted=clip.translate(vec2(13.0,0.0));
        assert_eq!(drive(&mut bp,shifted,false,vec![click(point,false)],vec![]),None);
        assert_eq!(drive(&mut bp,shifted,false,vec![],vec![]),None);
        let (body,rows,_)=compatibility_test_geometry(&ctx,sheet,labels.len());
        assert!(body.expand(0.02).contains_rect(rows[target]));
        // Distinct keyboard direction and return keep the same actual ID.
        assert_eq!(drive(&mut bp,shifted,false,vec![],vec![(Press::Move(Dir::Up),false)]),None);
        assert_eq!(drive(&mut bp,shifted,false,vec![],vec![(Press::Move(Dir::Down),false)]),None);
        assert_eq!(bp.settings.listed_dropdown.focus.current,Some(sheet.with(target)));
        let (_,rows,_)=compatibility_test_geometry(&ctx,sheet,labels.len());
        let point=rows[target].center();
        assert_eq!(drive(&mut bp,shifted,false,vec![Event::PointerMoved(point),click(point,true)],vec![]),None);
        assert_eq!(drive(&mut bp,shifted,false,vec![click(point,false)],vec![]),
            Some(Some((target,format!("fixture-build:{target}")))));
        assert_eq!(bp.focus.current,Some(source));
        // The independent keyboard Enter path uses the same exact identity
        // and does not require a pointer gesture.
        assert_eq!(drive(&mut bp,clip,true,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![(Press::Move(Dir::Down),true)]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![(Press::A,true)]),
            Some(Some((1,"fixture-build:1".into()))));
        assert_eq!(bp.focus.current,Some(source));
        // Both real exit paths restore the original row with no pick.
        assert_eq!(drive(&mut bp,clip,true,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,true,vec![],vec![(Press::B,false)]),None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current,Some(source));
        assert_eq!(drive(&mut bp,clip,true,vec![],vec![]),None);
        assert_eq!(drive(&mut bp,clip,false,vec![],vec![]),None);
        let esc=Event::Key{key:egui::Key::Escape,physical_key:None,pressed:true,repeat:false,modifiers:Modifiers::NONE};
        assert_eq!(drive(&mut bp,clip,false,vec![esc],vec![]),None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current,Some(source));
    }
}
// Only Linux exposes the Compatibility catalogue; the shared reflow and
// non-Linux stale-origin tests still exercise the other platform paths.
#[cfg(target_os = "linux")]
#[test]
fn w52_compatibility_native_tool_list_contains_only_presented_catalogue_rows_and_returns_exact_source() {
    use crate::bigpicture::Press;
    let source = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
    let title = "Synthetic compatibility setting header";
    let labels: Vec<_> = (0..16).map(|i| if i == 0 { "Automatic (fixture)".to_owned() }
        else { format!("Tool fixture {i} — 长名称 localized compatibility version with multiple words") }).collect();
    for (scale, ppp, text_pct, width, height) in [
        (1.0, 1.0, 100, 1353.5, 761.5), (1.25, 1.0, 125, 960.0, 540.0),
        (1.42, 1.42, 100, 960.0, 430.0), (1.5, 1.42, 150, 340.0, 270.0),
    ] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
        let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(width, height - 40.0));
        let mut bp = BigPicture::default();
        bp.open_settings_at(COMPATIBILITY, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let mut time = 0.0;
        let mut drive = |bp: &mut BigPicture, open: bool, available: bool,
            selected: usize, revision: u64, mut presses: Vec<(Press, bool)>| {
            time += 0.25;
            let mut result = None;
            let mut focused = None;
            let mut focus_rect = None;
            let mut input = egui::RawInput { focused: true, screen_rect: Some(screen),
                time: Some(time), ..Default::default() };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(input, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                let captured = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                assert!(open || (captured.blocks_background && presses.is_empty()));
                if available {
                    // Same-key/different-revision uses the real origin equality
                    // gate. Labels are fabricated fixture data only, never
                    // copied from the installed tool catalogue or written.
                    let step = keyed_menu_step(labels.iter().enumerate().map(|(i, label)|
                        (format!("fixture:{revision}:{i}"), label.clone())), Some(selected),
                        |_,_,_,_| panic!("no compatibility preference write in this fixture"));
                    route_listed_setting_row(bp, &ctx, source, title, &labels[selected], true, open, step);
                } else {
                    bp.settings.listed_dropdown.retire_row(COMPATIBILITY, source);
                }
                if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, body, scale, &captured, None) {
                    restore_listed_choice(bp, section, row);
                    assert_eq!((section, row), (COMPATIBILITY, source));
                    result = Some(pick.map(|(step, index)| {
                        // Observe the exact still-current option identity; do
                        // not execute the callback or touch a real setting.
                        let key = step.menu.unwrap().entries[index].0.clone();
                        (index, key)
                    }));
                }
                if let Some((origin, opened)) = &bp.settings.listed_dropdown.opened {
                    assert_eq!(origin.options.entries.len(), labels.len());
                    assert_eq!(origin.options.selected, Some(selected));
                    let sheet = source.with(("listed-options", COMPATIBILITY, *opened));
                    if let Some(id) = bp.settings.listed_dropdown.focus.current {
                        focused = (0..labels.len()).find(|&i| sheet.with(i) == id);
                        assert!(focused.is_some(), "no focus on synthetic option");
                        assert!(ctx.read_response(sheet.with(labels.len())).is_none());
                        focus_rect = ctx.read_response(id).map(|r| r.interact_rect);
                    }
                }
            });
            textures.finish(&mut out);
            if let Some(index) = focused {
                let rect = focus_rect.expect("current real option has a hit receipt");
                assert!(body.contains_rect(rect) && rect.height() + 0.01 >= paint::MIN_HIT_TARGET_PX);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.fill == Color32::WHITE && r.corner_radius == CornerRadius::ZERO
                        && r.rect.intersect(body).height() + 0.01 >= paint::MIN_HIT_TARGET_PX)));
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.job.text == labels[index] && !t.galley.elided
                        && body.intersects(t.galley.mesh_bounds.translate(t.pos.to_vec2())))));
                assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.job.text == title || t.galley.job.text == t!("Cancel"))));
            }
            (result, focused)
        };
        let initial = labels.len() - 2;
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![]), (None, None));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![]), (None, Some(initial)));
        assert_eq!(drive(&mut bp, false, true, initial, 7,
            vec![(Press::Move(Dir::Down), false),(Press::A, false)]), (None, Some(initial+1)));
        bp.focus.current = None;
        // Actual host B owns the batch and returns the exact source. A must
        // not pick the last real tool or reopen the just-closed list.
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![(Press::B, false),(Press::A, false)]), (None, None));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(bp.settings.last_focus, Some(source));
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![]), (None, None));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![]), (None, Some(initial)));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![(Press::A, false)]), (Some(None), None));
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![]), (None, None));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![]), (None, Some(initial)));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![(Press::Move(Dir::Down), false)]), (None, Some(initial+1)));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![(Press::A, false)]),
            (Some(Some((initial+1, format!("fixture:7:{}",initial+1)))), None));
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![]), (None, None));
        assert_eq!(drive(&mut bp, false, true, initial, 7, vec![]), (None, Some(initial)));
        assert_eq!(drive(&mut bp, false, true, initial, 8, vec![(Press::A, false)]), (Some(None), None));
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(drive(&mut bp, true, true, initial, 7, vec![]), (None, None));
        assert_eq!(drive(&mut bp, false, false, initial, 7, vec![(Press::A, false)]), (Some(None), None));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(source));
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn w52_nonlinux_system_origin_never_has_compatibility_listbox_semantics() {
    let step = keyed_menu_step([("1".to_owned(), "Fixture".to_owned())], Some(0),
        |_,_,_,_| panic!("fixture must never write settings"));
    let origin = ListedChoiceOrigin { section: SYSTEM,
        row: Id::unique(("bp-set-row", SYSTEM, "compat-tool")),
        title: "Synthetic stale compatibility row".into(), value: "Fixture".into(),
        options: step.menu.unwrap() };
    assert!(!option_sheet::applies(origin.section, origin.row));
    assert!(!compatibility_tool_listbox(&origin));
    let common = ListedChoiceOrigin { section: AUDIO,
        row: Id::unique(("bp-set-row", AUDIO, "audio-output-device")), ..origin };
    assert!(option_sheet::applies(common.section, common.row));
    assert!(!compatibility_tool_listbox(&common));
}

#[test]
fn w52_notification_corner_catalogue_selects_only_original_four_and_revokes_missing_source() {
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(1150.,720.));
    let row=Id::unique(("bp-set-row",NOTIFICATIONS,"notif-toast-corner"));
    let other_labels=["Bottom right","Top right","Bottom left","Top left"];
    for scale in [1.,1.25,1.42,1.5] {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut sheet=ListedDropdown::default();
        let mut time=0.;
        // The previous-frame response cache may still describe the rows on
        // the revocation pass. It is deliberately observed before any paint.
        let cached_rows = std::cell::Cell::new(None::<[bool;5]>);
        let live_rows = |id: Id| -> [bool;5] {
            std::array::from_fn(|i| crate::test_textures::last_pass_widget(&ctx,id.with(i)).is_some())
        };
        let no_live_access = |id: Id| live_rows(id) == [false;5];
        let mut draw=|sheet:&mut ListedDropdown,open:bool,available:bool,dir:Option<Dir>,confirm:bool,
                      late_revoke:bool| {
            time+=0.2;
            let mut result=None;
            let mut deferred_paint_ok=true;
            let mut raw=egui::RawInput{screen_rect:Some(screen),focused:true,time:Some(time),..Default::default()};
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(1.42);
            let mut output=ctx.run_ui(raw,|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                // Model exactly the existing menu_step four corner order;
                // this test may receive an index but must never call a writer.
                if available {
                    let step=menu_step(other_labels,Some(1),|_,_,_,_|panic!("no actual notification write"));
                    let origin=ListedChoiceOrigin{section:NOTIFICATIONS,row,title:"Notification corner".into(),
                        value:"Top right".into(),options:step.menu.clone().unwrap()};
                    sheet.route_row(&ctx,origin,step,open);
                } else {
                    cached_rows.set(sheet.opened.as_ref().map(|(_,at)| {
                        let id=row.with(("listed-options",NOTIFICATIONS,*at));
                        std::array::from_fn(|i| ctx.read_response(id.with(i)).is_some())
                    }));
                    if late_revoke {
                        // Mutation control only: let the actual previous
                        // source paint once before testing its withdrawal.
                        // Treat its stale stamp as current *for paint only*;
                        // then retire the actual source and deliver the same
                        // original Confirm through draw's real close path.
                        // Neither the cached StepAct nor a choice is executed.
                        let frame=ctx.cumulative_frame_nr();
                        let previous=sheet.fresh.as_mut().map(|(at,_)| {
                            let previous=*at;
                            *at=frame;
                            previous
                        });
                        let painted=sheet.draw(ui,screen,scale,&SettingsDropdownFrame::default(),None).is_none();
                        deferred_paint_ok=previous.is_some_and(|at| at.checked_add(1)==Some(frame))
                            && painted && sheet.is_open();
                    }
                    sheet.retire_row(NOTIFICATIONS,row);
                }
                result=sheet.draw(ui,screen,scale,&SettingsDropdownFrame{dir,confirm,raw_move:dir.is_some(),..Default::default()},None);
            });
            textures.finish(&mut output);
            assert!(deferred_paint_ok,"mutation must actually paint the previously opened sheet before withdrawing it");
            result.map(|(section,id,pick)|{assert_eq!((section,id),(NOTIFICATIONS,row));pick.map(|(_,index)|index)})
        };
        assert_eq!(draw(&mut sheet,true,true,None,true,false),None);
        assert_eq!(draw(&mut sheet,false,true,None,false,false),None);
        let sheet_id=row.with(("listed-options",NOTIFICATIONS,sheet.opened.as_ref().unwrap().1));
        assert_eq!(sheet.focus.current,Some(sheet_id.with(1usize)));
        assert!(ctx.read_response(sheet_id.with(4usize)).is_some(),"one separate Cancel after the four corners");
        assert!(ctx.read_response(sheet_id.with(5usize)).is_none(),"no synthetic option");
        assert_eq!(draw(&mut sheet,false,true,Some(Dir::Down),false,false),None);
        assert_eq!(draw(&mut sheet,false,true,None,true,false),Some(Some(2)));
        assert!(!sheet.is_open());

        // Normal choice closure can leave rows painted on that frame. This
        // independent contract concerns only withdrawal of a source *before*
        // it can paint the second, newly opened sheet.
        assert_eq!(draw(&mut sheet,true,true,None,false,false),None);
        assert_eq!(draw(&mut sheet,false,true,None,false,false),None);
        let revoked=row.with(("listed-options",NOTIFICATIONS,sheet.opened.as_ref().unwrap().1));
        assert_ne!(revoked,sheet_id,"new visit must not borrow the first sheet's widgets");
        assert_eq!(live_rows(revoked),[true;5],"all four real corners and the existing Cancel painted");
        assert!(crate::test_textures::last_pass_widget(&ctx,revoked.with(5usize)).is_none(),"no sixth row");
        assert_eq!(draw(&mut sheet,false,false,None,true,false),Some(None),"retired real observation cannot save");
        assert!(!sheet.is_open());
        assert_eq!(sheet.focus.current,None);
        assert_eq!(cached_rows.get(),Some([true;5]),"old response cache is still observable before the revoke paint");
        assert!(no_live_access(revoked),"no withdrawn access row may register in the completed pass at scale {scale}");
        assert!(crate::test_textures::last_pass_widget(&ctx,revoked.with(5usize)).is_none());

        // Same real renderer, geometry and source/writer sentinel, not a
        // hand-made ui.interact stand-in. Delay only the revocation until
        // after paint, leaving the original result/close/focus contract true.
        assert_eq!(draw(&mut sheet,true,true,None,false,false),None);
        assert_eq!(draw(&mut sheet,false,true,None,false,false),None);
        let late=row.with(("listed-options",NOTIFICATIONS,sheet.opened.as_ref().unwrap().1));
        assert_ne!(late,revoked);
        assert_eq!(live_rows(late),[true;5]);
        assert!(crate::test_textures::last_pass_widget(&ctx,late.with(5usize)).is_none());
        assert_eq!(draw(&mut sheet,false,false,None,true,true),Some(None));
        assert!(!sheet.is_open());
        assert_eq!(sheet.focus.current,None);
        assert_eq!(cached_rows.get(),Some([true;5]));
        assert!(!no_live_access(late),"the exact new retirement predicate must reject an erroneously painted closed sheet");
        assert_eq!(live_rows(late),[true;5],"the mutation left all five actual registered widgets, not just stale responses");
        assert!(crate::test_textures::last_pass_widget(&ctx,late.with(5usize)).is_none());
    }
}


#[test]
fn w37_listed_long_sheet_reveals_selected_after_shrinking_and_consumes_mixed_confirm() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    // Each input below represents one *presented* frame. A discarded layout
    // pass is not a geometry receipt, and may retire its one-shot input.
    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    let long = Rect::from_min_size(pos2(15.0, 4.0), vec2(720.0, 500.0));
    let short = Rect::from_min_size(pos2(25.0, 420.0), vec2(340.0, 125.0));
    let row = Id::unique(("bp-set-row", GENERAL, "w37-long-list"));
    let mut sheet = ListedDropdown::default();
    let mut time = 0.0;
    let mut drive = |sheet: &mut ListedDropdown, viewport: Rect, scale: f32, open: bool,
        dir: Option<Dir>, confirm: bool, raw_move: bool| {
        time += 0.25;
        let mut outcome = None;
        let mut focused = None;
        let mut registered = None;
        let mut live_hit = None;
        let mut output = ctx.run_ui(egui::RawInput {
            focused: true, screen_rect: Some(screen), time: Some(time), ..Default::default()
        }, |ui| {
            let step = keyed_menu_step((0..24).map(|i| (i.to_string(),
                format!("Option {i}: long synthetic localized device description"))), Some(19),
                |_,_,_,_| panic!("fixture must never write"));
            let origin = ListedChoiceOrigin { section: GENERAL, row, title: "Fixture choices".into(),
                value: "Option 19".into(), options: step.menu.clone().unwrap() };
            sheet.route_row(&ctx, origin, step, open);
            let input = SettingsDropdownFrame { dir, confirm, raw_move, ..Default::default() };
            outcome = sheet.draw(ui, viewport, scale, &input, None)
                .map(|(section, source, pick)| {
                    assert_eq!((section, source), (GENERAL, row));
                    pick.map(|(_, index)| index)
                });
            // The owner registers navigation geometry even while it deliberately
            // retires pointer hits on a refit. read_response alone can return
            // last pass's widget when there is no current interaction.
            focused = sheet.focus.current;
            registered = sheet.focus.focused().map(|(rect, _)| rect);
            live_hit = focused.and_then(|id| ctx.read_response(id)).map(|response| response.interact_rect);
        });
        textures.finish(&mut output);
        let presented = output.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.text() ==
                "Option 19: long synthetic localized device description" => Some(clipped.clip_rect),
            _ => None,
        });
        let active = ctx.interactive_rects_last_pass();
        let live_hit = live_hit.filter(|hit| active.contains(hit));
        if let Some(hit) = live_hit {
            assert!(registered.expect("registered current option").contains_rect(hit),
                "the last completed pass must expose this option at its current position");
        }
        (outcome, focused, registered, live_hit, presented)
    };
    assert_eq!(drive(&mut sheet, long, 1.0, true, None, true, false).0, None);
    let (outcome, selected, _, hit, _) = drive(&mut sheet, long, 1.0, false, None, false, false);
    assert!(outcome.is_none() && selected.is_some());
    let old = hit.expect("initial complete, interactive selected option");
    assert!(long.contains_rect(old) && old.height() >= paint::MIN_HIT_TARGET_PX - 0.01);
    let (outcome, after, row, hit, painted) = drive(&mut sheet, short, 1.5, false, None, true, false);
    assert!(outcome.is_none(), "a confirm during reflow cannot select");
    assert_eq!(after, selected);
    let row = row.expect("current navigation rect must survive reflow");
    assert!(short.contains_rect(row) && row.height() >= paint::MIN_HIT_TARGET_PX - 0.01);
    // Use the renderer's physical scissor edges. With a large accumulated
    // scroll, adding then subtracting offsets can place the logical edge
    // one f32 ULP above the clip without removing any pixel of the row.
    let scissor = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()]
        .map(|p| (p * ctx.pixels_per_point()).round() as i32);
    let painted = painted.expect("selected label actually painted on refit");
    assert_eq!(scissor(row.intersect(painted)), scissor(row),
        "not even one physical pixel of the selected row may be clipped");
    let cut = Rect::from_min_max(pos2(row.left(), row.top() + 1.0 / ctx.pixels_per_point()), row.max);
    assert_ne!(scissor(row.intersect(cut)), scissor(row), "a missing pixel must fail this witness");
    assert!(!old.intersects(row), "the old hit is not evidence at the new position");
    assert!(hit.is_none(), "the refit frame cannot publish a live row hit");
    let active = ctx.interactive_rects_last_pass();
    assert!(!active.contains(&old) && !active.contains(&row), "neither row may take an old release");
    let (outcome, after, registered, hit, painted) = drive(&mut sheet, short, 1.5, false, None, true, true);
    assert!(outcome.is_none(), "filtered horizontal Move + A cannot select");
    assert_eq!(after, selected);
    assert_eq!(registered, Some(row));
    let hit = hit.expect("the distinct input frame must publish the fresh, complete row");
    assert!(short.contains_rect(hit) && hit.height() >= paint::MIN_HIT_TARGET_PX - 0.01);
    assert!(painted.expect("selected option painted").contains_rect(hit));
    assert_eq!(scissor(hit), scissor(row), "the fresh hit includes the entire physical row");
    let (outcome, after, _, _, _) = drive(&mut sheet, short, 1.5, false, Some(Dir::Down), false, true);
    assert!(outcome.is_none() && after != selected);
    assert_eq!(drive(&mut sheet, short, 1.5, false, None, true, false).0, Some(Some(20)));
    assert!(!sheet.is_open());
}

#[test]
fn w50_system_language_picker_reveals_the_checked_long_name_and_back_keeps_the_row() {
    use crate::bigpicture::Press;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 430.0));
    let source = Id::unique(("bp-set-row", SYSTEM, "gen-lang"));
    let mut bp = BigPicture::default();
    bp.open_settings_at(SYSTEM, 0.0);
    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(&ctx);
    let keys = client::game_language::PLATFORM;
    let initial = keys.iter().position(|&key| key == "latam").unwrap();
    let mut time = 0.0;
    let mut drive = |bp: &mut BigPicture, open, mut presses: Vec<(Press, bool)>| {
        time += 0.25;
        let mut receipt = None;
        let mut focused = None;
        let mut output = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(time), ..Default::default() },
            |ui| {
                let captured = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                assert!(open || (captured.blocks_background && presses.is_empty()));
                let Row::Choice { label, value, step, .. } =
                    super::account::system_language_row_for(i18n::Lang::English, Some("latam"))
                else {
                    panic!("fixture must use the real System language choice");
                };
                route_listed_setting_row(bp, &ctx, source, &label, &value, true, open, step);
                if let Some((section, source_row, pick)) =
                    bp.settings.listed_dropdown.draw(ui, screen, 1.5, &captured, None)
                {
                    restore_listed_choice(bp, section, source_row);
                    assert_eq!((section, source_row), (SYSTEM, source));
                    // Record only the real pick. Never run its persistence action in the fixture.
                    receipt = Some(pick.map(|(_, index)| index));
                }
                if let Some((_, opened_frame)) = &bp.settings.listed_dropdown.opened {
                    let sheet_id = source.with(("listed-options", SYSTEM, *opened_frame));
                    focused = bp.settings.listed_dropdown.focus.current.and_then(|id| {
                        let index = (0..keys.len()).find(|&i| sheet_id.with(i) == id)?;
                        let rect = ctx.read_response(id)?.interact_rect;
                        assert!(screen.contains_rect(rect));
                        assert!(rect.height() + 0.01 >= paint::MIN_HIT_TARGET_PX);
                        Some(index)
                    });
                }
            },
        );
        textures.finish(&mut output);
        (receipt, focused)
    };

    assert_eq!(drive(&mut bp, true, vec![]), (None, None));
    assert_eq!(drive(&mut bp, false, vec![]), (None, Some(initial)));
    assert_eq!(
        drive(&mut bp, false, vec![(Press::Move(Dir::Down), false), (Press::A, false)]),
        (None, Some(initial + 1)),
    );
    bp.focus.current = None;
    assert_eq!(drive(&mut bp, false, vec![(Press::B, false)]), (None, None));
    assert!(!bp.settings.listed_dropdown.is_open());
    assert_eq!(bp.settings.section, SYSTEM);
    assert_eq!(bp.settings.last_focus, Some(source));
    assert_eq!(bp.focus.current, Some(source));

    assert_eq!(drive(&mut bp, true, vec![]), (None, None));
    assert_eq!(drive(&mut bp, false, vec![]), (None, Some(initial)));
    assert_eq!(
        drive(&mut bp, false, vec![(Press::A, false)]),
        (Some(None), None),
        "choosing the already checked key closes without writing the preference",
    );
}

#[test]
fn w51_audio_route_selector_uses_real_width_with_separate_caret_and_focus_readout() {
    let ctx=egui::Context::default();
    let mut textures=crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.0,540.0));
    for s in [1.0,1.25,1.5] {
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(audio_route_selector_key(AUDIO,"audio-output-device"));
            assert!(audio_route_selector_key(AUDIO,"audio-input-source"));
            assert!(!audio_route_selector_key(DISPLAY,"audio-output-device"));
            let font=w::font(16.0*s);
            let full="Default (Built-in Audio Speaker playback)";
            let compact="Default (Speaker playback)";
            let measure=paint::text_width(ui.painter(),compact,font.clone());
            let bounds=Rect::from_min_size(pos2(20.0,20.0),vec2(measure+2.0*s,40.0*s));
            let g=audio_route_face_galley(ui.painter(),bounds,compact,None,font.clone(),Color32::WHITE);
            assert!(!g.elided && g.job.text==compact && g.size().x<=bounds.width()+0.01);
            let wide=Rect::from_min_size(bounds.min,vec2(
                paint::text_width(ui.painter(),full,font.clone())+2.0*s,40.0*s));
            let focused=audio_route_face_galley(ui.painter(),wide,compact,Some(full),font.clone(),Color32::WHITE);
            assert!(!focused.elided && focused.job.text==full);
            let two_line="Front speakers";
            let needed=["Front","speakers"].iter().map(|part|
                paint::text_width(ui.painter(),part,font.clone())).fold(0.0f32,f32::max);
            let wrapped=Rect::from_min_size(bounds.min,vec2(needed+2.0*s,40.0*s));
            let two=audio_route_face_galley(ui.painter(),wrapped,two_line,None,font.clone(),Color32::WHITE);
            assert!(!two.elided && two.rows.len()==2 && two.size().y<=wrapped.height()+0.01);
            assert_eq!(two.job.text, two_line);
            assert!(two.size().x <= wrapped.width() + 0.01);
            let reviewed = audio_route_face_galley(ui.painter(),wrapped,"Front",Some(two_line),font.clone(),Color32::WHITE);
            assert!(!reviewed.elided && reviewed.rows.len() == 2 && reviewed.job.text == two_line);
            assert!(reviewed.job.sections.iter().all(|section| section.format.font_id == font));
            let narrow=Rect::from_min_size(bounds.min,vec2(88.0*s,40.0*s));
            let limited=audio_route_face_galley(ui.painter(),narrow,compact,Some(full),font,Color32::WHITE);
            assert!(limited.size().y<=narrow.height()+0.01 && limited.rows.len()<=2);
            let cols=settings_dropdown_columns(540.0,s,250.0);
            assert!(cols.label_right<cols.selector_left && cols.selector_right<=540.0);
        });
        textures.finish(&mut out);
    }
}

#[test]
fn w52_game_cap_more_back_reveals_the_exact_parent_row_before_closing() {
    use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
    use egui::{Event, Modifiers};
    for (scale, text_pct) in [(0.85, 85), (1.0, 100), (1.25, 125), (1.42, 100), (1.5, 150)] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(29.0, 31.0), vec2(930.0, 534.0));
        let source = Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut sheet = ListedDropdown::default();
        let mut drive = |sheet: &mut ListedDropdown, open, dir: Option<Dir>, confirm, backs, events| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                let prefs = DisplayResolutionPrefs { game_max: ResolutionPreset::Default, ..Default::default() };
                let Row::Choice { label: title, value, step, .. } = super::display::resolution_choice(prefs, true)
                    else { panic!("real game cap row"); };
                let origin = ListedChoiceOrigin { section: DISPLAY, row: source, title, value, options: step.menu.clone().unwrap() };
                sheet.route_row(&ctx, origin, step, open);
                for _ in 0..backs {
                    assert!(sheet.back_from_resolution_more(&ctx));
                }
                let input = SettingsDropdownFrame { dir, confirm, raw_move: dir.is_some(), ..Default::default() };
                result = sheet.draw(ui, screen, scale, &input, None).map(|(section, row, chosen)| {
                    assert_eq!((section, row), (DISPLAY, source));
                    assert!(chosen.is_none(), "Back and More are navigation only");
                });
            });
            textures.finish(&mut output);
            result
        };
        let more_id = |sheet: &ListedDropdown| {
            let (_, opened) = sheet.opened.as_ref().unwrap();
            source.with(("listed-options", DISPLAY, *opened)).with(7usize)
        };
        assert_eq!(drive(&mut sheet, true, None, true, 0, vec![]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 0, vec![]), None);
        for _ in 0..7 {
            assert_eq!(drive(&mut sheet, false, Some(Dir::Down), false, 0, vec![]), None);
        }
        assert_eq!(sheet.focus.current, Some(more_id(&sheet)));
        assert_eq!(drive(&mut sheet, false, None, true, 0, vec![]), None);
        assert!(sheet.resolution_more);
        // A repeated B in the same batch and competing A cannot pop an
        // additional layer, select, or reopen More on the replacement frame.
        assert_eq!(drive(&mut sheet, false, None, true, 2, vec![]), None);
        assert!(sheet.is_open() && !sheet.resolution_more);
        assert_eq!(drive(&mut sheet, false, None, false, 0, vec![]), None);
        assert_eq!(sheet.focus.current, Some(more_id(&sheet)));
        assert_eq!(drive(&mut sheet, false, None, true, 0, vec![]), None);
        assert!(sheet.resolution_more);
        let escape = |pressed| Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(drive(&mut sheet, false, None, true, 0, vec![escape(true)]), None);
        assert!(sheet.is_open() && !sheet.resolution_more);
        assert_eq!(drive(&mut sheet, false, None, false, 0, vec![escape(false)]), None);
        assert_eq!(sheet.focus.current, Some(more_id(&sheet)));
        assert_eq!(drive(&mut sheet, false, None, false, 0, vec![escape(true)]), Some(()));
        assert!(!sheet.is_open());
    }
}

#[test]
fn w52_game_cap_saved_child_projects_exact_parent_then_only_real_extra_rows() {
    use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
    use egui::{Event, Modifiers, PointerButton};
    for scale in [0.85, 1.0, 1.25, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(23.0, 31.0), vec2(1100.0, 650.0));
        let source = Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut sheet = ListedDropdown::default();
        let mut drive = |sheet: &mut ListedDropdown, open, dir: Option<Dir>, confirm, preset, events| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused:true, screen_rect:Some(screen), events, ..Default::default()
            }, |ui| {
                let prefs = DisplayResolutionPrefs { game_max:preset, ..Default::default() };
                let Row::Choice { label:title, value, step, .. } = super::display::resolution_choice(prefs,true)
                    else { panic!("actual game-cap row"); };
                let origin = ListedChoiceOrigin { section:DISPLAY, row:source, title, value, options:step.menu.clone().unwrap() };
                assert_eq!(game_cap_visible_indices(&origin,false),Some(vec![0,1,2,3,4,5,6]));
                assert_eq!(game_cap_visible_indices(&origin,true),Some(vec![9,8,7]));
                sheet.route_row(&ctx,origin,step,open);
                let input=SettingsDropdownFrame {dir,confirm,raw_move:dir.is_some(),..Default::default()};
                result=sheet.draw(ui,screen,scale,&input,None).map(|(section,row,selected)| {
                    assert_eq!((section,row),(DISPLAY,source));
                    selected.map(|(_,index)| index)
                });
                if sheet.resolution_more && let Some((_,opened))=sheet.opened.as_ref() {
                    if *opened != ctx.cumulative_frame_nr() {
                        let id=source.with(("listed-options",DISPLAY,*opened));
                        assert!(ctx.read_response(id.with(3usize)).is_none(),"no fictitious child Cancel or primary entry");
                    }
                }
            });
            textures.finish(&mut output);
            result
        };
        let id=|sheet:&ListedDropdown,i:usize| {
            source.with(("listed-options",DISPLAY,sheet.opened.as_ref().unwrap().1)).with(i)
        };
        let current=ResolutionPreset::Qhd;
        assert_eq!(drive(&mut sheet,true,None,true,current,vec![]),None);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        assert!(!sheet.resolution_more);
        assert_eq!(sheet.focus.current,Some(id(&sheet,7))); // saved extra represented by More
        assert_eq!(drive(&mut sheet,false,Some(Dir::Right),true,current,vec![]),None);
        assert!(!sheet.resolution_more,"ambiguous right+A cannot navigate");
        assert_eq!(drive(&mut sheet,false,Some(Dir::Right),false,current,vec![]),None);
        assert!(sheet.resolution_more);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        assert_eq!(sheet.focus.current,Some(id(&sheet,1))); // genuine QHD within its child

        let outside=screen.min+vec2(2.0,2.0);
        let edge=|pressed| Event::PointerButton {pos:outside,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![Event::PointerMoved(outside),edge(true)]),None);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![edge(false)]),None);
        assert!(sheet.is_open() && !sheet.resolution_more,"child scrim returns one layer only");
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        assert_eq!(sheet.focus.current,Some(id(&sheet,7)));
        assert_eq!(drive(&mut sheet,false,None,true,current,vec![]),None);
        assert!(sheet.resolution_more);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        assert_eq!(drive(&mut sheet,false,Some(Dir::Down),false,current,vec![]),None);
        assert_eq!(sheet.focus.current,Some(id(&sheet,2)));
        // The real source index remains Wxga=7, not child index 2.
        assert_eq!(drive(&mut sheet,false,None,true,current,vec![]),Some(Some(7)));
        assert!(!sheet.is_open());

        assert_eq!(drive(&mut sheet,true,None,false,current,vec![]),None);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        assert_eq!(drive(&mut sheet,false,None,true,current,vec![]),None);
        assert!(sheet.resolution_more);
        assert_eq!(drive(&mut sheet,false,None,false,current,vec![]),None);
        // A changed authoritative origin invalidates rather than selecting
        // from the former child, even with an A in the same frame.
        assert_eq!(drive(&mut sheet,false,None,true,ResolutionPreset::Default,vec![]),Some(None));
        assert!(!sheet.is_open());
    }
}

#[test]
fn w51_adaptive_more_cancel_and_outside_release_use_current_appearance() {
    use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
    use egui::{Event, Modifiers, PointerButton};
    for scale in [1.0, 1.25, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 700.0));
        let source = Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut sheet = ListedDropdown::default();
        let mut time = 0.0;
        let mut drive = |sheet: &mut ListedDropdown, open: bool, dir: Option<Dir>, confirm: bool,
            text_pct: u8, contrast: bool, events: Vec<Event>| {
            time += 0.25;
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), contrast));
                let prefs = DisplayResolutionPrefs { game_max: ResolutionPreset::Default, ..Default::default() };
                let Row::Choice { label: title, value, step, .. } = super::display::resolution_choice(prefs, true)
                    else { panic!("real game cap row"); };
                let origin = ListedChoiceOrigin { section: DISPLAY, row: source, title, value, options: step.menu.clone().unwrap() };
                sheet.route_row(&ctx, origin, step, open);
                let input = SettingsDropdownFrame { dir, confirm, raw_move: dir.is_some(), ..Default::default() };
                result = sheet.draw(ui, screen, scale, &input, None).map(|(section, row, pick)| {
                    assert_eq!((section, row), (DISPLAY, source));
                    pick.map(|(_, index)| index) // never call real setting writer
                });
                if confirm && text_pct == 150 && contrast && sheet.is_open() && !sheet.resolution_more {
                    let id = sheet.focus.current.expect("same logical highlighted option");
                    let (current, _) = sheet.focus.focused().expect("current pass focus registration");
                    let actual = ctx.read_response(id).expect("revealed real More row").interact_rect;
                    assert!(current.contains_rect(actual) && screen.contains_rect(actual));
                    assert!(actual.height() + 0.01 >= paint::MIN_HIT_TARGET_PX);
                }
            });
            textures.finish(&mut output);
            result
        };
        let point = screen.min + vec2(2.0, 2.0); // always outside the centered sheet
        let edge = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        assert_eq!(drive(&mut sheet, true, None, true, 100, false, vec![]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, false, vec![]), None);
        // Seven primary real cap choices, then the navigation-only More row.
        for _ in 0..7 {
            assert_eq!(drive(&mut sheet, false, Some(Dir::Down), false, 100, false, vec![]), None);
        }
        let (_, opened) = sheet.opened.as_ref().unwrap();
        let more_id = source.with(("listed-options", DISPLAY, *opened)).with(7usize);
        assert_eq!(sheet.focus.current, Some(more_id));
        // Text and contrast are independent of the same logical viewport and
        // requested scale. No old A can enter More on the reflow pass.
        assert_eq!(drive(&mut sheet, false, None, true, 150, true, vec![]), None);
        assert!(!sheet.resolution_more && sheet.is_open());
        assert_eq!(sheet.focus.current, Some(more_id));
        assert_eq!(drive(&mut sheet, false, None, true, 150, true, vec![]), None);
        assert!(sheet.resolution_more && sheet.is_open());
        assert_eq!(sheet.opened.as_ref().unwrap().0.options.selected, Some(0));
        assert_eq!(drive(&mut sheet, false, None, false, 150, true, vec![]), None);
        // The independent child now has just the three supported extras.
        // Left hides that layer without choosing, and restores More.
        assert_eq!(game_cap_visible_indices(&sheet.opened.as_ref().unwrap().0, true), Some(vec![9, 8, 7]));
        assert_eq!(drive(&mut sheet, false, Some(Dir::Left), false, 150, true, vec![]), None);
        assert!(sheet.is_open() && !sheet.resolution_more);
        assert_eq!(drive(&mut sheet, false, None, false, 150, true, vec![]), None);
        assert_eq!(drive(&mut sheet, false, Some(Dir::Down), false, 150, true, vec![]), None);
        let (_, opened) = sheet.opened.as_ref().unwrap();
        let cancel_id = source.with(("listed-options", DISPLAY, *opened)).with(8usize);
        assert_eq!(sheet.focus.current, Some(cancel_id));
        assert_eq!(drive(&mut sheet, false, None, true, 125, false, vec![]), None);
        assert!(sheet.is_open(), "reflow A must not close through the Cancel option");
        assert_eq!(sheet.focus.current, Some(cancel_id));
        assert_eq!(drive(&mut sheet, false, None, true, 125, false, vec![]), Some(None));
        assert!(!sheet.is_open());

        // An old scrim press may still get a renderer Cancelled on release
        // after an appearance change. Only a new neutral contact can dismiss.
        assert_eq!(drive(&mut sheet, true, None, false, 100, false, vec![]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, false, vec![]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, false, vec![Event::PointerMoved(point), edge(true)]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, true, vec![edge(false)]), None);
        assert!(sheet.is_open(), "stale outside release on reflow cannot dismiss");
        assert_eq!(drive(&mut sheet, false, None, false, 100, true, vec![]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, true, vec![edge(true)]), None);
        assert_eq!(drive(&mut sheet, false, None, false, 100, true, vec![edge(false)]), Some(None));
        assert!(!sheet.is_open());
    }
}

#[test]
fn w29_storage_and_bandwidth_selectors_reserve_text_and_caret_at_compact_widths() {
    for (width, scale) in [(720.0, 1.0), (1080.0, 1.5)] {
        for key in ["storage-default-drive", "dl-speed", "dl-region"] {
            let preferred = settings_dropdown_preferred_width(key, 1600.0 * scale, scale);
            assert_eq!(preferred, 205.0);
            let cols = settings_dropdown_columns(width, scale, preferred);
            assert!(cols.label_left < cols.label_right && cols.label_right < cols.selector_left);
            assert!(cols.selector_left < cols.selector_right && cols.selector_right <= width);
        }
    }
}

pub(super) fn settings_dropdown_columns(width: f32, s: f32, preferred_width: f32) -> SettingsDropdownColumns {
    let width = if width.is_finite() { width.max(0.0) } else { 0.0 };
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let inset = steam_skin_settings::settings_field_inset(width, s);
    let selector_right = width - inset;
    let selector_left = selector_right - (preferred_width * s).min(width * 0.55);
    SettingsDropdownColumns {
        label_left: inset,
        label_right: (selector_left - 12.0 * s).max(inset),
        selector_left,
        selector_right,
    }
}

pub(super) fn settings_dropdown_box(rect: Rect, s: f32, cols: SettingsDropdownColumns) -> Rect {
    let h = (steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s).min(rect.height());
    Rect::from_min_max(
        pos2(rect.left() + cols.selector_left, rect.center().y - h * 0.5),
        pos2(rect.left() + cols.selector_right, rect.center().y + h * 0.5),
    )
}

pub(super) fn settings_compact_display_refresh(launcher_display: bool, listed_row: bool, key: &str) -> bool {
    launcher_display && listed_row && key == "disp-refresh-rate"
}

pub(super) fn complete_locked_display_note(unavailable_mode: bool, key: &str) -> bool {
    unavailable_mode && matches!(key, "disp-auto-resolution" | "disp-refresh-rate")
}

/// Preserve ordinary word boundaries unless a locked display explanation would
/// overrun the real label column. Keep the full readback and grow vertically.
fn layout_locked_display_note(p: &Painter, text: &str, font: egui::FontId, color: Color32,
    room: f32, rows: usize, locked: bool,
) -> std::sync::Arc<egui::Galley> {
    let normal = layout_wrapped(p, text, font, color, room, rows);
    if !locked || measured_dropdown_ink(&normal).width() <= room {
        return normal;
    }
    let mut job = (*normal.job).clone();
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

/// The launcher reserves a compact first Display field after Brightness.
/// Keep Aurora's real refresh selector and detail text in that footprint when
/// they fit; wrapping still expands the card and its original hit target.
pub(super) fn settings_dropdown_note_gap(compact_refresh: bool, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    (if compact_refresh { 3.0 } else { 6.0 }) * s
}

pub(super) fn settings_display_refresh_row_height(label_h: f32, note_h: Option<f32>, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let content = label_h + note_h.map_or(0.0, |h| h + settings_dropdown_note_gap(true, s));
    (content.max(32.0 * s) + 10.0 * s).max(49.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
}

pub(super) fn settings_display_refresh_selector_box(row: Rect, s: f32, columns: SettingsDropdownColumns) -> Rect {
    let outer = settings_dropdown_box(row, s, columns);
    let height = (32.0 * primitives::sanitize_scale(s)).min(outer.height());
    Rect::from_min_max(
        pos2(outer.left(), outer.center().y - height * 0.5),
        pos2(outer.right(), outer.center().y + height * 0.5),
    )
}

#[derive(Clone, Copy)]
pub(super) struct SettingsDropdownLayout {
    pub(super) columns: SettingsDropdownColumns,
    pub(super) paint_scale: f32,
    pub(super) theme_swatch_left: Option<f32>,
    theme_caption_above: bool,
}

impl SettingsDropdownLayout {
    fn theme_card_height(self, inherited: f32, caption_height: f32) -> f32 {
        if !self.theme_caption_above {
            return inherited;
        }
        let controls = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT;
        let padding = steam_skin_settings::SETTINGS_FIELD_PAD;
        inherited.max(caption_height + (2.0 * padding + 6.0 + controls) * self.paint_scale)
    }

    // The selector and its independently focusable Preview target must use
    // the same vertical band for painting, pointer admission and readback.
    fn theme_controls(self, card: Rect) -> Rect {
        if !self.theme_caption_above {
            return card;
        }
        let bottom = card.bottom() - steam_skin_settings::SETTINGS_FIELD_PAD * self.paint_scale;
        let top = bottom - steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * self.paint_scale;
        Rect::from_min_max(pos2(card.left(), top), pos2(card.right(), bottom))
    }

    fn theme_caption_bounds(self, card: Rect) -> (f32, f32) {
        if !self.theme_caption_above {
            return (card.top(), card.bottom());
        }
        (card.top() + steam_skin_settings::SETTINGS_FIELD_PAD * self.paint_scale,
         self.theme_controls(card).top() - 6.0 * self.paint_scale)
    }
}

pub(super) fn settings_dropdown_layout(width: f32, s: f32, preferred_width: f32) -> SettingsDropdownLayout {
    // Full selectors have a measured equivalent in the reference. Do not
    // widen Aurora-specific compact options against unrelated Steam rows.
    let paint_scale = if preferred_width >= steam_skin_settings::SETTINGS_SELECTOR_WIDTH {
        steam_settings_reference_scale(s)
    } else {
        primitives::sanitize_scale(s)
    };
    SettingsDropdownLayout {
        columns: settings_dropdown_columns(width, paint_scale, preferred_width),
        paint_scale,
        theme_swatch_left: None,
        theme_caption_above: false,
    }
}

/// The official Keyboard theme row reserves a square and separate small
/// gutter. Keep that space only when the longest real local theme label fits.
pub(super) fn settings_keyboard_theme_layout(
    mut layout: SettingsDropdownLayout, longest_label: f32, launcher_theme_row: bool,
) -> SettingsDropdownLayout {
    if !launcher_theme_row || !longest_label.is_finite() {
        return layout;
    }
    let s = layout.paint_scale;
    let side = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s;
    let gap = 10.0 * s;
    let cols = &mut layout.columns;
    let old_width = cols.selector_right - cols.selector_left;
    // The same selector painter reserves 2×16px side padding, a 12px
    // chevron, and 8px between ink and chevron.
    let value_room = old_width - side - gap - 52.0 * s;
    if value_room >= longest_label.max(86.0 * s) {
        layout.theme_swatch_left = Some(cols.selector_right - side);
        cols.selector_right -= side + gap;
    }
    layout
}

/// Preserve the official selector geometry whenever it already fits. A wide
/// card can donate only the space left after measuring its real label/note,
/// rather than putting the Preview action on a separate row merely because
/// the nominal 250-CSS selector column was sized for shorter theme names.
fn settings_keyboard_theme_layout_measured(
    p: &Painter, layout: SettingsDropdownLayout, value: &str, label: &str,
    note: &str, label_font: &egui::FontId, note_font: &egui::FontId,
) -> SettingsDropdownLayout {
    let measure = |text: &str, font: &egui::FontId| {
        let galley = p.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
        galley.size().x.max(measured_dropdown_ink(&galley).width())
    };
    // Measure the same value font as the paint path, including text scale.
    let font = settings_dropdown_value_font(p, layout.paint_scale);
    let longest = OskThemePreset::ALL.iter()
        .map(|preset| measure(preset.display_name(i18n::language()), &font))
        .fold(measure(value, &font), f32::max);
    let inline = settings_keyboard_theme_layout(layout, longest, true);
    if inline.theme_swatch_left.is_some() || !longest.is_finite() {
        return inline;
    }

    let s = layout.paint_scale;
    let side = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s;
    let label_ink = measure(label, label_font).max(measure(note, note_font));
    let mut widened = layout;
    let cols = &mut widened.columns;
    // Keep the actual selector's 52*s ink/caret reserve, the square and
    // its 10*s gutter. Add a physical pixel of room for raster rounding.
    let margin = 1.0 / p.ctx().pixels_per_point().max(0.1);
    let required = longest.max(86.0*s) + 52.0*s + side + 10.0*s + margin;
    let left = cols.selector_right - required;
    let label_min = cols.label_left + label_ink + 12.0*s + margin;
    if !left.is_finite() || !label_min.is_finite() || left < cols.label_left {
        return inline; // Even a dedicated controls band cannot fit both faces.
    }
    if left < label_min {
        // Keep both fully scaled controls on one line. A localized caption
        // can use the full width above them without competing for that line.
        cols.label_right = cols.selector_right;
        cols.selector_left = cols.label_left;
        widened.theme_caption_above = true;
    } else {
        cols.selector_left = cols.selector_left.min(left);
        cols.label_right = cols.selector_left - 12.0*s;
    }
    settings_keyboard_theme_layout(widened, longest, true)
}

pub(super) fn settings_keyboard_theme_swatch_rect(row: Rect, layout: SettingsDropdownLayout) -> Option<Rect> {
    let left = layout.theme_swatch_left?;
    let side = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * layout.paint_scale;
    let height = side.min(row.height());
    Some(Rect::from_min_size(
        pos2(row.left() + left, row.center().y - height * 0.5), vec2(side, height),
    ))
}



fn audio_route_selector_key(section: usize, key: &str) -> bool {
    section == AUDIO && matches!(key, "audio-output-device" | "audio-input-source")
}

/// The actual selector's ink bounds already reserve a separate caret. An
/// audio description may use a measured second line when needed; prefer the
/// full reviewed option on focus only if it fits the actual face. Otherwise
/// retain the producer's compact distinct label and the expanded menu.
fn audio_route_face_galley(p: &Painter, bounds: Rect, value: &str, full: Option<&str>,
    font: egui::FontId, ink: Color32) -> std::sync::Arc<egui::Galley>
{
    let measure = |text: &str, rows| {
        let natural = layout_wrapped(p,text,font.clone(),ink,bounds.width(),rows);
        if natural.elided || natural.rows.len() != 2 || natural.size().y <= bounds.height() {
            return natural;
        }
        // Geist's 1.30em default line box overflows two 20px slots at 16px.
        // Trim only the leading, keeping the requested glyph size. epaint
        // rounds each row independently, so budget whole physical pixels.
        let ppp = p.ctx().pixels_per_point();
        let line = (bounds.height() * 0.5 * ppp).floor() / ppp;
        if line < font.size { return natural; }
        let mut job = (*natural.job).clone();
        for section in &mut job.sections {
            section.format.line_height = Some(line);
        }
        let tight = p.layout_job(job);
        // A fallback face may need all its leading for accents or descenders.
        // Never accept a shorter logical box if its ink crosses a row edge.
        if tight.rows.iter().all(|row| {
            let ink = row.visuals.mesh_bounds;
            ink.top() >= -0.01 && ink.bottom() <= row.size.y + 0.01
        }) { tight } else { natural }
    };
    let fits = |g: &egui::Galley| !g.elided && g.size().x <= bounds.width()+0.01
        && g.size().y <= bounds.height()+0.01;
    if let Some(full) = full {
        for rows in [1,2] {
            let candidate=measure(full,rows);
            if fits(&candidate) { return candidate; }
        }
    }
    for rows in [1,2] {
        let candidate=measure(value,rows);
        if fits(&candidate) { return candidate; }
    }
    measure(value,1)
}

fn settings_dropdown_value_font(p: &Painter, s: f32) -> egui::FontId {
    use crate::bigpicture::steam_ui::settings_paint;

    let pct = settings_paint::settings_text_scale_pct(p.ctx());
    settings_paint::with_text_scale(w::font(16.0 * s), settings_paint::text_scale_factor(pct))
}

fn selector_value_bounds(rect: Rect, s: f32) -> (Rect, [egui::Pos2; 3], f32) {
    selector_value_bounds_with_inset(rect, s, 16.0, 8.0)
}

fn selector_value_bounds_with_inset(rect: Rect, s: f32, side: f32, gap: f32)
    -> (Rect, [egui::Pos2; 3], f32)
{
    let inset = (side * s).min(rect.width() * 0.20);
    let half = (6.0 * s).min(rect.width() * 0.10).min(rect.height() * 0.25);
    let center = pos2(rect.right() - inset - half, rect.center().y);
    let glyph = [
        pos2(center.x - half, center.y - half * 0.5),
        pos2(center.x + half, center.y - half * 0.5),
        pos2(center.x, center.y + half * 0.5),
    ];
    let end = glyph[0].x - (gap * s).min(rect.width() * 0.1);
    (Rect::from_min_max(pos2(rect.left() + inset, rect.top()), pos2(end, rect.bottom())), glyph, half)
}

pub(super) fn choice_text_row_limits(
    section: usize, key: &str, listed_row: bool, full_label_and_note: bool, full_note: bool,
) -> (usize, usize) {
    // The active interface and the requested language may differ. Keep the
    // entire explanation visible even when the native selector leaves little room.
    if full_label_and_note || (listed_row && section == SYSTEM && key == "gen-lang") {
        (usize::MAX, usize::MAX)
    } else {
        (2, if full_note { usize::MAX } else { 3 })
    }
}

#[test]
fn system_language_wrap_preserves_unrelated_choice_limits() {
    let full = (usize::MAX, usize::MAX);
    assert_eq!(choice_text_row_limits(SYSTEM, "gen-lang", true, false, false), full);
    assert_eq!(choice_text_row_limits(SYSTEM, "gen-lang", false, false, false), (2, 3));
    assert_eq!(choice_text_row_limits(DISPLAY, "gen-lang", true, false, false), (2, 3));
    assert_eq!(choice_text_row_limits(SYSTEM, "sys-launcher-clock-zone", true, false, false), (2, 3));
    assert_eq!(choice_text_row_limits(ACCESSIBILITY, "disp-reader-language", true, true, false), full);
    assert_eq!(choice_text_row_limits(DISPLAY, "other", false, false, true), (2, usize::MAX));
}

fn reader_language_selector(section: usize, key: &str, listed_row: bool) -> bool {
    listed_row && section == ACCESSIBILITY && key == "disp-reader-language"
}

fn osk_position_measured_face(section: usize, key: &str, desktop: bool, listed: bool) -> bool {
    section == KEYBOARD && ((desktop && key == osk_position_dropdown::ROW_KEY)
        || (listed && key == osk_position_dropdown::OVERLAY_ROW_KEY))
}

fn osk_position_closed_font_scope(scope: Id, font_size: f32) -> Id {
    scope.with(("osk-position-closed-font", font_size.to_bits()))
}

fn launcher_compatibility_selector(section: usize, key: &str, listed: bool, launcher: bool) -> bool {
    #[cfg(target_os = "linux")]
    { launcher && listed && section == COMPATIBILITY && key == "compat-tool" }
    #[cfg(not(target_os = "linux"))]
    { let _ = (section, key, listed, launcher); false }
}

fn reader_language_pointer_scope(visit: u64, value: &str, face: Rect, clip: Rect,
    font_size: f32, pixels_per_point: f32) -> Id
{
    let bits = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()].map(f32::to_bits);
    Id::new(("reader-language", visit, value, bits(face), bits(clip),
        font_size.to_bits(), pixels_per_point.to_bits()))
}

/// Include glyph overhangs as well as the line boxes; the same galley is painted.
fn measured_dropdown_ink(galley: &egui::Galley) -> Rect {
    let logical = Rect::from_min_size(egui::Pos2::ZERO, galley.size());
    if galley.mesh_bounds.is_positive() { logical.union(galley.mesh_bounds) } else { logical }
}

fn measured_dropdown_text_room(width: f32, s: f32) -> f32 {
    let h = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s;
    selector_value_bounds(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, h)), s).0.width()
}

/// Preserve the measured label column. Only stack when the unelided value
/// would collide with it; the stacked value then uses the card's full width.
fn measured_dropdown_columns(
    mut columns: SettingsDropdownColumns, value_ink: f32, label_ink: f32, margin: f32, s: f32,
) -> (SettingsDropdownColumns, bool) {
    let old_width = columns.selector_right - columns.selector_left;
    if value_ink <= measured_dropdown_text_room(old_width, s) {
        return (columns, false);
    }
    let target = old_width.max(value_ink + 52.0 * s);
    let label_end = columns.label_left + label_ink + margin;
    let stacked = columns.selector_right - target - 12.0 * s < label_end;
    if stacked {
        columns.selector_left = columns.label_left;
        columns.label_right = columns.selector_right;
    } else {
        columns.selector_left = columns.selector_right - target;
        columns.label_right = columns.selector_left - 12.0 * s;
    }
    (columns, stacked)
}

struct MeasuredDropdownFace {
    layout: SettingsDropdownLayout,
    galley: std::sync::Arc<egui::Galley>,
    ink: Rect,
    height: f32,
    margin: f32,
    stacked: bool,
    compact_position: bool,
}

impl MeasuredDropdownFace {
    fn new(p: &Painter, layout: SettingsDropdownLayout, value: &str,
        label_width: f32) -> Self
    {
        Self::measured(p, layout, value, label_width, false)
    }

    /// The panel timing is one intact readback, not a short display name.
    /// If a single line would displace its history, try a two-line value in
    /// a real side-by-side field. Noncanonical values keep the normal layout.
    fn for_internal_resolution(
        p: &Painter, layout: SettingsDropdownLayout, value: &str, label_ink: f32, caption: f32,
    ) -> Self {
        let mut face = Self::new(p, layout, value, caption);
        if !face.stacked { return face; }
        let parts = || {
            let (size, rate) = value.split_once(" @ ")?;
            let (w, h) = size.split_once(" × ")?;
            let (hz, fraction) = rate.strip_suffix(" Hz")?.split_once('.')?;
            let width = w.parse::<u32>().ok()?;
            let height = h.parse::<u32>().ok()?;
            let mhz = hz.parse::<u32>().ok()?.checked_mul(1000)?
                .checked_add(fraction.parse::<u32>().ok()?)?;
            if !(1..=32768).contains(&width) || !(1..=32768).contains(&height)
                || !(1..=1_000_000).contains(&mhz) { return None; }
            let canonical = display::exact_output_mode_label(dock_profile::OutputMode { width, height, mhz });
            (canonical == value).then_some((size, rate))
        };
        let Some((size, rate)) = parts() else { return face; };
        let s = layout.paint_scale;
        let font = settings_dropdown_value_font(p, s);
        let measure = |part: &str| measured_dropdown_ink(
            &p.layout_no_wrap(part.to_owned(), font.clone(), Color32::PLACEHOLDER)
        ).width();
        let timing_ink = measure(size).max(measure(&format!("@ {rate}")));
        let field = timing_ink.ceil() + 3.0 * face.margin + 52.0 * s;
        let mut columns = layout.columns;
        columns.selector_left = columns.selector_right - field;
        columns.label_right = columns.selector_left - 12.0 * s;
        if columns.label_right - columns.label_left < label_ink + face.margin { return face; }
        let room = measured_dropdown_text_room(field, s) - 2.0 * face.margin;
        let galley = p.layout(value.to_owned(), font, Color32::PLACEHOLDER, room);
        let ink = measured_dropdown_ink(&galley);
        if galley.rows.len() == 2 && !galley.elided && ink.width() <= room {
            face.layout.columns = columns;
            face.height = (steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s)
                .max(ink.height() + 8.0 * s + 2.0 * face.margin);
            face.galley = galley;
            face.ink = ink;
            face.stacked = false;
        }
        face
    }

    fn for_osk_position(p: &Painter, layout: SettingsDropdownLayout, value: &str,
        label_width: f32,
    ) -> Self {
        Self::measured(p, layout, value, label_width, true)
    }

    fn measured(p: &Painter, mut layout: SettingsDropdownLayout, value: &str,
        label_width: f32, break_wide_words: bool,
    ) -> Self {
        let s = layout.paint_scale;
        let standard_height = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s;
        let margin = 1.0 / p.ctx().pixels_per_point().max(1.0);
        let font = settings_dropdown_value_font(p, s);
        let natural = p.layout_no_wrap(value.to_owned(), font.clone(), Color32::PLACEHOLDER);
        let need = measured_dropdown_ink(&natural).width() + 2.0 * margin;
        let (columns, stacked) = measured_dropdown_columns(layout.columns, need, label_width, margin, s);
        layout.columns = columns;
        let width = columns.selector_right - columns.selector_left;
        let compact_position = break_wide_words && stacked;
        // A stacked, narrow position readback gains real text width by
        // using the same compact padding for measurement and painting.
        let available = if compact_position {
            selector_value_bounds_with_inset(
                Rect::from_min_size(egui::Pos2::ZERO, vec2(width, standard_height)), s, 8.0, 6.0,
            ).0.width()
        } else {
            measured_dropdown_text_room(width, s)
        };
        let galley = if need <= available {
            natural
        } else {
            // No max-rows/ellipsis: enlarge the same field for every retained row.
            let room = (available - 2.0 * margin).max(1.0);
            let wrapped = p.layout(value.to_owned(), font.clone(), Color32::PLACEHOLDER, room);
            if break_wide_words && measured_dropdown_ink(&wrapped).width() > room {
                // egui may let a word at the start of a row overflow the
                // wrap width. Keep the full OSK readback inside the caret
                // reserve by breaking only once normal wrapping cannot fit.
                let mut job = egui::text::LayoutJob::simple(
                    value.to_owned(), font, Color32::PLACEHOLDER, room,
                );
                job.wrap.break_anywhere = true;
                let broken = p.layout_job(job.clone());
                let excess = measured_dropdown_ink(&broken).width() - room;
                if excess > 0.0 {
                    // Reserve the observed overhang rather than assuming
                    // advances bound the actual fallback-font mesh.
                    job.wrap.max_width = (room - excess - margin).max(1.0);
                    p.layout_job(job)
                } else {
                    broken
                }
            } else {
                wrapped
            }
        };
        let ink = measured_dropdown_ink(&galley);
        let height = standard_height.max(ink.height() + 8.0 * s + 2.0 * margin);
        Self { layout, galley, ink, height, margin, stacked, compact_position }
    }

    fn value_font_size(&self) -> f32 {
        self.galley.job.sections.first().map_or(0.0, |section| section.format.font_id.size)
    }

    fn padding(&self) -> f32 {
        steam_skin_settings::SETTINGS_FIELD_PAD * self.layout.paint_scale
    }

    fn gap(&self) -> f32 {
        6.0 * self.layout.paint_scale
    }

    fn card_height(&self, inherited: f32, label_height: f32) -> f32 {
        let top = if self.stacked { label_height + self.gap() } else { 0.0 };
        inherited.max(top + self.height + 2.0 * self.padding())
    }

    fn selector(&self, row: Rect) -> Rect {
        let c = self.layout.columns;
        let top = if self.stacked {
            row.bottom() - self.padding() - self.height
        } else {
            row.center().y - self.height * 0.5
        };
        Rect::from_min_max(pos2(row.left() + c.selector_left, top),
            pos2(row.left() + c.selector_right, top + self.height))
    }

    fn paint(&self, p: &Painter, face: Rect, clip: Rect, focused: bool) {
        let clip = face.intersect(clip).intersect(p.clip_rect());
        if !clip.is_positive() { return; }
        let s = self.layout.paint_scale;
        let (fill, ink) = if focused {
            (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
        } else {
            (steam_skin_settings::COLOR_SETTING_SELECTOR, steam_skin_settings::COLOR_SETTING_LABEL)
        };
        let p = p.with_clip_rect(clip);
        p.rect_filled(face, paint::radius(2.0 * s), fill);
        let (bounds, caret, half) = if self.compact_position {
            selector_value_bounds_with_inset(face, s, 8.0, 6.0)
        } else {
            selector_value_bounds(face, s)
        };
        let text_clip = clip.intersect(bounds);
        if text_clip.is_positive() {
            let at = pos2(bounds.left() + self.margin - self.ink.left(),
                bounds.center().y - self.ink.center().y);
            p.with_clip_rect(text_clip).galley(at, self.galley.clone(), ink);
        }
        if half > 0.0 {
            p.add(egui::Shape::convex_polygon(caret.to_vec(), ink, egui::Stroke::NONE));
        }
    }
}

fn paint_external_auto_unknown(p: &egui::Painter, rect: Rect, value: &str, s: f32) {
    if !rect.is_positive() { return; }
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    // No caret, thumb, fill state or enabled look. This is a locked readout
    // at the original row id, not a new control.
    p.rect_filled(rect, paint::radius(2.0 * s), Color32::from_rgb(28, 30, 36));
    let pad = (8.0 * s).min(rect.width() * 0.12);
    let room = (rect.width() - 2.0 * pad).max(1.0);
    let ink = SpPalette::GREYNEUTRAL_12;
    let mut font = settings_dropdown_value_font(&p, s);
    let natural = p.layout_no_wrap(value.to_owned(), font.clone(), ink);
    if natural.size().x > room {
        font.size *= (room - 0.5).max(1.0) / natural.size().x;
    }
    paint::line(&p, rect.center(), Align2::CENTER_CENTER, value, font, ink, room);
}

pub(super) fn paint_settings_dropdown_box(p: &egui::Painter, rect: Rect, value: &str, focused: bool, s: f32) {
    paint_settings_dropdown_box_impl(p,rect,value,focused,s,false,None,false);
}

fn paint_settings_dropdown_box_impl(p: &egui::Painter, rect: Rect, value: &str,
    focused: bool, s: f32, audio_route: bool, full: Option<&str>, disabled: bool)
{
    if !rect.is_positive() {
        return;
    }
    let (fill, ink) = if disabled {
        (Color32::from_rgb(28, 30, 36), Color32::from_rgb(126, 128, 134))
    } else if focused {
        (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
    } else {
        (steam_skin_settings::COLOR_SETTING_SELECTOR, steam_skin_settings::COLOR_SETTING_LABEL)
    };
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    p.rect_filled(rect, paint::radius(2.0 * s), fill);
    let (bounds, glyph, half) = selector_value_bounds(rect, s);
    if bounds.is_positive() {
        let left = bounds.left();
        let text_p = p.with_clip_rect(bounds.intersect(p.clip_rect()));
        // Apply the current Settings pass's text scale to the measured ink,
        // not to the selector face or caret. Both layouts can elide the value
        // inside the actual face while retaining the full readback upstream.
        let font = settings_dropdown_value_font(&text_p, s);
        if audio_route {
            let galley = audio_route_face_galley(&text_p, bounds, value, full, font, ink);
            text_p.galley(pos2(left, rect.center().y - galley.size().y * 0.5), galley, ink);
        } else {
            paint::line(
                &text_p, pos2(left, rect.center().y), Align2::LEFT_CENTER,
                value, font, ink, bounds.width(),
            );
        }
    }
    if half > 0.0 {
        p.add(egui::Shape::convex_polygon(glyph.to_vec(), ink, egui::Stroke::NONE));
    }
}

#[test]
fn m35g_locked_display_contact_cannot_release_into_restored_row() {
    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
    let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(260.0, 60.0));
    let pos = row.center();
    for key in ["disp-auto-resolution", "disp-refresh-rate"] {
        let id = Id::unique(("bp-set-row", DISPLAY, key));
        let mut observed = Vec::new();
        for down in [true, false] {
            let events = vec![egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed: down, modifiers: egui::Modifiers::NONE }];
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let body = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                    clip: screen, reveal: std::cell::Cell::new(None) };
                let lease_key = Id::unique(("w21-settings-body-pointer", ui.ctx().viewport_id()));
                if down {
                    let frame = ui.ctx().cumulative_frame_nr();
                    ui.ctx().data_mut(|d| d.insert_temp(lease_key, W21BodyPointer { id, rect: row, frame, scope: None }));
                    // Same empty aperture used by the production locked row.
                    let accepted = body.pointer(ui, id, Rect::NOTHING, None, false);
                    observed.push((accepted, ui.ctx().data(|d| d.get_temp::<W21BodyPointer>(lease_key)).is_some()));
                } else {
                    // Same key and geometry have become live again: old
                    // release without a fresh press is not an action.
                    let accepted = body.pointer(ui, id, row, None, true);
                    observed.push((accepted, ui.ctx().data(|d| d.get_temp::<W21BodyPointer>(lease_key)).is_some()));
                }
            });
            textures.finish(&mut output);
        }
        assert_eq!(observed, [(false, false), (false, false)]);
    }
}

#[test]
fn m35g_external_auto_unknown_paints_readout_and_locked_panel_reason_wraps() {
    use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || for pct in [100, 150] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            publish_native_text_scale(&ctx, pct);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 900.0));
            for width in [500.0, 290.0] {
                let mut layout_result = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter();
                    let field = settings_dropdown_layout(width, 1.42,
                        settings_dropdown_preferred_width("disp-auto-resolution", 0.0, 1.42));
                    let row = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 80.0));
                    let selector = settings_dropdown_box(row, field.paint_scale, field.columns);
                    paint_external_auto_unknown(p, selector, t!("Unknown"), field.paint_scale);
                    // Render confirmed Manual Off independently. It has the
                    // actual locked toggle thumb and no Unknown readout.
                    let known = row.translate(vec2(0.0, 100.0));
                    let geom = steam_skin_settings::settings_toggle_geometry(known, 1.42, true);
                    steam_skin_settings::paint_locked_settings_toggle(p, geom.track, false);
                    let refresh = settings_dropdown_layout(width, 1.42,
                        settings_dropdown_preferred_width("disp-refresh-rate", 0.0, 1.42));
                    let room = refresh.columns.label_right - refresh.columns.label_left;
                    let note = format!("{} / {}\n{}: {}\n{}", t!("Saved settings"), t!("Factory default"),
                        t!("Current"), t!("Unknown"), t!("Display update in progress; try again."));
                    let locked = complete_locked_display_note(true, "disp-refresh-rate");
                    let note_rows = if locked { usize::MAX } else { 3 };
                    let font = w::font(12.0 * 1.42 * pct as f32 / 100.0);
                    let laid = layout_locked_display_note(p, &note, font, Color32::WHITE, room, note_rows, locked);
                    let ink = measured_dropdown_ink(&laid);
                    layout_result = Some((selector, laid.elided, laid.size().x, room, ink.width(),
                        laid.text() == note));
                });
                textures.finish(&mut output);
                let (selector, elided, ink, room, glyph_extent, full_note) = layout_result.expect("actual layout");
                assert!(selector.is_positive() && !elided && ink <= room + 1.0, "{lang:?} {pct}% width={width}: {ink} > {room}");
                assert!(full_note && glyph_extent <= room + 1.0, "locked note glyphs must fit intact");
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text() == t!("Unknown") && !t.galley.elided && selector.expand(0.5).contains_rect(Rect::from_min_size(t.pos, t.galley.size())))));
                assert!(!complete_locked_display_note(false, "disp-refresh-rate"));
                assert!(!complete_locked_display_note(true, "disp-resolution"));
            }
        });
    }
}

#[test]
fn w53_m29sg_keyboard_theme_measured_inline_and_narrow_preview_have_real_faces() {
    use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
    for language in i18n::Lang::ALL {
        crate::builtin::with_language(language, || {
            for pct in [100, 150] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                publish_native_text_scale(&ctx, pct);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.,0.),vec2(1353.5,761.5));
                for (width, roomy) in [(1006.,true),(320.,false)] {
                    let row = Rect::from_min_size(pos2(308.3,62.),vec2(width,64.));
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.42);
                    let mut painted = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let p = ui.painter();
                        let label = t!("Current Keyboard Theme");
                        let label_font = w::font(16.0 * f32::from(pct) / 100.0);
                        let note_font = w::font(12.0 * f32::from(pct) / 100.0);
                        let font = settings_dropdown_value_font(p, settings_dropdown_layout(width,1.42,
                            steam_skin_settings::SETTINGS_SELECTOR_WIDTH).paint_scale);
                        let value = OskThemePreset::ALL.iter().map(|preset|preset.display_name(language))
                            .max_by(|a,b| paint::text_width(p,a,font.clone()).total_cmp(&paint::text_width(p,b,font.clone())))
                            .unwrap();
                        let base = settings_dropdown_layout(width,1.42,steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
                        // Use every real locale; give a narrow card additional real
                        // caption demand so it must preserve the fallback face.
                        let note = if roomy {String::new()} else {format!("{label} {label} {label}")};
                        let layout = settings_keyboard_theme_layout_measured(p,base,value,label,&note,&label_font,&note_font);
                        let face = settings_dropdown_box(row,layout.paint_scale,layout.columns);
                        let button = keyboard_preview::button_rect(row,layout,6.0);
                        assert!(row.contains_rect(face) && face.is_positive());
                        assert!(button.is_positive() && button.is_finite() && !face.intersects(button));
                        assert!(button.left()>=row.left() && button.right()<=row.right());
                        if roomy {
                            assert!(row.contains_rect(button), "142%-density full theme card cannot put Preview below it");
                            assert_eq!(face.center().y, button.center().y);
                            let label_room=layout.columns.label_right-layout.columns.label_left;
                            assert!(label_room>=paint::text_width(p,label,label_font.clone()));
                            let (ink, _, _) = selector_value_bounds(face,layout.paint_scale);
                            assert!(ink.width()>=paint::text_width(p,value,font));
                            steam_skin_settings::paint_settings_field_card(p,row,false,layout.paint_scale);
                        } else if !row.contains_rect(button) {
                            assert!(button.top()>row.bottom());
                            assert_eq!(layout.columns.selector_right,base.columns.selector_right);
                            assert_eq!(layout.columns.selector_left,base.columns.selector_left);
                        }
                        paint_settings_dropdown_box(p,face,value,false,layout.paint_scale);
                        keyboard_preview::paint_button(p,button,false,true);
                        painted=Some((face,button,value.to_owned()));
                    });
                    textures.finish(&mut out);
                    let (face,button,value)=painted.unwrap();
                    for expected in [face,button] {
                        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Rect(r) if r.rect==expected
                                && r.fill==steam_skin_settings::COLOR_SETTING_SELECTOR
                                && shape.clip_rect.contains_rect(expected))),
                            "the real registered rectangles must have actual painted faces");
                    }
                    if roomy {
                        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(t) if t.galley.text()==value
                                && !t.galley.elided && face.contains_rect(t.visual_bounding_rect())
                                && shape.clip_rect.contains_rect(t.visual_bounding_rect()))),
                            "widest actual theme name must fit its painted selector");
                    }
                }
            }
        });
    }
}

#[test]
fn w53_keyboard_theme_reflows_caption_and_keeps_both_painted_targets_together() {
    use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
    for language in i18n::Lang::ALL {
        crate::builtin::with_language(language, || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            for pct in [100, 150, 100] {
                publish_native_text_scale(&ctx, pct);
                let mut raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(1353.5, 761.5))),
                    ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.42);
                let mut geometry = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let p = ui.painter();
                    let base = settings_dropdown_layout(1006., 1.42, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
                    let font = settings_dropdown_value_font(p, base.paint_scale);
                    let title = t!("Current Keyboard Theme");
                    let label = p.layout_no_wrap(title.into(), font.clone(), Color32::WHITE);
                    let value = OskThemePreset::ALL.iter().map(|preset| preset.display_name(language))
                        .max_by(|a, b| paint::text_width(p, a, font.clone())
                            .total_cmp(&paint::text_width(p, b, font.clone()))).unwrap();
                    let layout = settings_keyboard_theme_layout_measured(p, base, value, title, "", &font, &font);
                    let height = layout.theme_card_height(64. * base.paint_scale, label.size().y);
                    let card = Rect::from_min_size(pos2(308.3, 62.), vec2(1006., height));
                    let controls = layout.theme_controls(card);
                    let face = settings_dropdown_box(controls, layout.paint_scale, layout.columns);
                    let button = keyboard_preview::button_rect(controls, layout, 6.);
                    let (top, bottom) = layout.theme_caption_bounds(card);
                    let caption = Rect::from_min_max(pos2(card.left() + layout.columns.label_left, top),
                        pos2(card.left() + layout.columns.label_right, bottom));
                    steam_skin_settings::paint_settings_field_card(p, card, false, layout.paint_scale);
                    p.with_clip_rect(caption).galley(pos2(caption.left(), caption.center().y - label.size().y * 0.5),
                        label, Color32::WHITE);
                    paint_settings_dropdown_box(p, face, value, false, layout.paint_scale);
                    keyboard_preview::paint_button(p, button, false, true);
                    geometry = Some((card, caption, face, button, value, layout.theme_caption_above));
                });
                textures.finish(&mut out);
                let (card, caption, face, button, value, stacked) = geometry.unwrap();
                assert!(card.contains_rect(caption) && card.contains_rect(face) && card.contains_rect(button));
                assert!(!caption.intersects(face) && !caption.intersects(button) && !face.intersects(button));
                assert_eq!(face.center().y, button.center().y);
                if pct == 100 {
                    assert!(!stacked, "ordinary text should return to a single line");
                }
                for (text, bounds) in [(t!("Current Keyboard Theme"), caption), (value, face)] {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(t) if t.galley.text() == text && !t.galley.elided
                            && bounds.contains_rect(t.visual_bounding_rect())
                            && shape.clip_rect.contains_rect(t.visual_bounding_rect()))),
                        "{language:?} {pct}%: expected full visible ink for {text:?} inside {bounds:?}");
                }
            }
        });
    }
}

#[test]
fn w53_compatibility_selector_keeps_short_geometry_and_reflows_long_ink() {
    // These are synthetic *measured ink widths*, not invented tool options.
    // MeasuredDropdownFace supplies real galleys to the exact sizing path.
    for view in [1.0, 1.25, 1.5] {
        let layout = settings_dropdown_layout(1007.0 * view, view, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        let c = layout.columns;
        let s = layout.paint_scale;
        let margin = 1.0;
        let (short, stack) = measured_dropdown_columns(c, 81.0 * s, 155.0 * s, margin, s);
        assert!(!stack && short.selector_left == c.selector_left && short.label_right == c.label_right);
        let need = 324.0 * s;
        let (wide, stack) = measured_dropdown_columns(c, need, 220.0 * s, margin, s);
        assert!(!stack && wide.selector_left < c.selector_left && wide.selector_right == c.selector_right);
        assert!(wide.label_right - wide.label_left >= 220.0 * s);
        assert!(measured_dropdown_text_room(wide.selector_right - wide.selector_left, s) >= need - 0.01);

        let narrow = settings_dropdown_layout(340.0 * view, view, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        let (stacked, stack) = measured_dropdown_columns(narrow.columns, 520.0 * s, 180.0 * s, margin, s);
        assert!(stack && stacked.selector_left == stacked.label_left && stacked.label_right == stacked.selector_right);
        assert!(measured_dropdown_text_room(stacked.selector_right - stacked.selector_left, s) < 520.0 * s);
    }
    #[cfg(target_os = "linux")]
    {
        assert!(launcher_compatibility_selector(COMPATIBILITY, "compat-tool", true, true));
        assert!(!launcher_compatibility_selector(COMPATIBILITY, "compat-tool", false, true));
        assert!(!launcher_compatibility_selector(COMPATIBILITY, "compat-tool", true, false));
    }
    assert!(!launcher_compatibility_selector(SYSTEM, "compat-tool", true, true));
}

#[test]
fn m34p_osk_position_closed_value_keeps_real_ink_and_caret_at_independent_zoom() {
    use crate::bigpicture::steam_ui::settings_paint;

    assert!(osk_position_measured_face(KEYBOARD, osk_position_dropdown::ROW_KEY, true, false));
    assert!(osk_position_measured_face(KEYBOARD, osk_position_dropdown::OVERLAY_ROW_KEY, false, true));
    assert!(!osk_position_measured_face(KEYBOARD, osk_position_dropdown::ROW_KEY, false, true));
    assert!(!osk_position_measured_face(KEYBOARD, osk_position_dropdown::OVERLAY_ROW_KEY, false, false));
    assert!(!osk_position_measured_face(KEYBOARD, osk_position_dropdown::THEME_ROW_KEY, false, true));
    assert!(!osk_position_measured_face(DISPLAY, osk_position_dropdown::OVERLAY_ROW_KEY, false, true));

    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 660.0));
    let mut stacked = false;
    for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese,
        i18n::Lang::French, i18n::Lang::Russian]
    {
        crate::builtin::with_language(language, || {
            let value = t!("Auto (Avoid Focus)");
            for title in [t!("Initial Location (Desktop)"), t!("Initial Location (Overlay)")] {
                // Logical Auto-like density and manual UI size, separately
                // combined with the saved and previewed Settings text sizes.
                for (view, dpr) in [(1.42, 1.42), (1.0, 1.0), (1.5, 1.0)] {
                    for (native, preview) in [(100, None), (100, Some(150)), (150, None)] {
                        for width in [212.0, 780.0] {
                            let mut geometry = None;
                            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                            let mut out = ctx.run_ui(raw, |ui| {
                                settings_paint::publish_native_text_scale(ui.ctx(), native);
                                settings_paint::publish_settings_text_preview(ui.ctx(), preview);
                                let p = ui.painter().with_clip_rect(screen);
                                let layout = settings_dropdown_layout(width, view, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
                                let font = settings_dropdown_value_font(&p, layout.paint_scale);
                                let label = p.layout_no_wrap(title.to_owned(), font, Color32::PLACEHOLDER);
                                let face = MeasuredDropdownFace::for_osk_position(&p, layout, value, measured_dropdown_ink(&label).width());
                                let row = Rect::from_min_size(pos2(24.0, 38.0),
                                    vec2(width, face.card_height(64.0 * layout.paint_scale, label.size().y)));
                                let selector = face.selector(row);
                                face.paint(&p, selector, screen, true);
                                geometry = Some((row, selector, face.stacked, face.padding() + face.gap(),
                                    label.size().y, layout.paint_scale, face.value_font_size()));
                            });
                            textures.finish(&mut out);
                            let (row, selector, is_stacked, top_pad, label_height, scale, font_size) = geometry.unwrap();
                            assert!(row.contains_rect(selector) && screen.contains_rect(selector),
                                "{language:?} {title:?} {view}/{native}/{preview:?} {width}: row {row:?}, selector {selector:?}");
                            let expected = 16.0 * scale * f32::from(preview.unwrap_or(native)) / 100.0;
                            assert!((font_size - expected).abs() < 0.01);
                            stacked |= is_stacked;
                            if is_stacked {
                                assert!(selector.top() >= row.top() + top_pad + label_height - 0.01);
                            }
                            let shape = out.shapes.iter().find(|s| matches!(&s.shape,
                                egui::Shape::Text(t) if t.galley.text() == value)).expect("complete real value shape");
                            let egui::Shape::Text(rendered) = &shape.shape else { unreachable!() };
                            let caret = out.shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Path(path) if shape.clip_rect == selector
                                    && path.closed && path.points.len() == 3 => Some(path),
                                _ => None,
                            }).expect("actual disclosure triangle remains separate from the value");
                            assert!(!rendered.galley.elided && shape.clip_rect.right() < caret.points[0].x);
                            let ink = rendered.galley.mesh_bounds.translate(rendered.pos.to_vec2());
                            assert!(ink.is_positive() && shape.clip_rect.expand(0.5).contains_rect(ink),
                                "{language:?}, {value:?}, view {view}, text {native}/{preview:?}, width {width}: ink {ink:?} clip {:?}", shape.clip_rect);
                            assert!(ctx.tessellate(vec![shape.clone()], out.pixels_per_point).iter().any(|p|
                                matches!(&p.primitive, egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty())));
                        }
                    }
                }
            }
        });
    }
    assert!(stacked, "large localized values must exercise reflow, not just the inline case");
}

#[test]
fn m34p_osk_position_closed_face_retires_old_press_and_rejects_label_press() {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(460.0, 300.0));
    let row = Rect::from_min_size(pos2(20.0, 42.0), vec2(320.0, 100.0));
    let face = Rect::from_min_size(pos2(142.0, 58.0), vec2(180.0, 66.0));
    for key in [osk_position_dropdown::ROW_KEY, osk_position_dropdown::OVERLAY_ROW_KEY] {
        for scenario in 0..6 {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let id = Id::unique(("bp-set-row", KEYBOARD, key));
            let live = face.center();
            let initial = if scenario == 1 { pos2(70.0, 86.0) } else { live };
            let button = |pos, pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            let mut activated = Vec::new();
            for (phase, events) in [
                vec![egui::Event::PointerMoved(initial)], vec![button(initial, true)],
                vec![button(initial, false)], vec![egui::Event::PointerMoved(live)],
                vec![button(live, true)], vec![button(live, false)],
            ].into_iter().enumerate() {
                let release = phase == 2;
                let selector = if release && scenario == 3 { face.translate(vec2(2.0, 0.0)) } else { face };
                let clip = if release && scenario == 4 {
                    Rect::from_min_max(screen.min, pos2(face.right() - 1.0, screen.bottom()))
                } else { screen };
                let font_size = if release && scenario == 2 { 24.0_f32 } else { 16.0_f32 };
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(phase as f64 * 0.1),
                    events, ..Default::default()
                }, |ui| {
                    let body = W21BodyInput {
                        native: true, active: !(release && scenario == 5), scrolling: false,
                        direction: None, clip, reveal: std::cell::Cell::new(None),
                    };
                    let hit = Hit { focused: true, activated: false, glow: 0.0,
                        response: Some(ui.interact(row, id, egui::Sense::click())) };
                    let scope = id.with("same-root-wake-value");
                    let scope = osk_position_closed_font_scope(scope, font_size);
                    activated.push(body.activate_scoped_with_face(ui, id, &hit, row, Some(selector),
                        clip, Some(scope), Some(selector)) == W21BodyActivation::Pointer);
                });
                textures.finish(&mut out);
            }
            assert_eq!(activated, [false, false, scenario == 0, false, false, true],
                "{key}, scenario {scenario}: old press, clipped, covered or label click must leave only the fresh face");
        }
    }
}

#[test]
fn w52_reader_language_reflow_keeps_the_complete_retained_galley_beside_the_caret() {
    use crate::bigpicture::steam_ui::settings_paint;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let locales = [
        ("Reader Language", "Automatic (English)", "English"),
        ("朗读器语言", "自动 (简体中文)", "简体中文"),
        ("Idioma del lector", "Automático (Español)", "Español"),
        ("Langue du lecteur", "Automatique (Français)", "Français"),
        ("Язык программы чтения", "Автоматически (Русский)", "Русский"),
    ];
    let mut retained = 0;
    let mut widened = false;
    let mut stacked = false;
    for view in [1.0, 1.25, 1.5] {
        for text in [100, 125, 150] {
            for width in [330.0, 1170.0] {
                for (title, auto, manual) in locales {
                    for value in [auto, manual] {
                        let mut measured = None;
                        let mut output = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            settings_paint::publish_native_text_scale(ui.ctx(), text);
                            let p = ui.painter().with_clip_rect(screen);
                            let layout = settings_dropdown_layout(width, view, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
                            let title_font = settings_dropdown_value_font(&p, layout.paint_scale);
                            let title_g = p.layout_no_wrap(title.to_owned(), title_font, Color32::PLACEHOLDER);
                            let plan = MeasuredDropdownFace::new(&p, layout, value, measured_dropdown_ink(&title_g).width());
                            let row = Rect::from_min_size(pos2(24.0, 44.0),
                                vec2(width, plan.card_height(64.0 * layout.paint_scale, title_g.size().y)));
                            let face = plan.selector(row);
                            assert!(row.contains_rect(face));
                            if plan.stacked {
                                assert!(face.top() >= row.top() + plan.padding() + title_g.size().y + plan.gap() - 0.01);
                                stacked = true;
                            } else if plan.layout.columns.selector_left < layout.columns.selector_left {
                                widened = true;
                                assert!(plan.layout.columns.label_right - plan.layout.columns.label_left
                                    >= measured_dropdown_ink(&title_g).width());
                            } else {
                                let original = settings_dropdown_box(row, layout.paint_scale, layout.columns);
                                assert_eq!((face.left(), face.right()), (original.left(), original.right()));
                                assert!((face.center().y - original.center().y).abs() < 0.01);
                                assert!(face.height() + 0.01 >= original.height());
                            }
                            plan.paint(&p, face, screen, text == 150);
                            measured = Some((row, face, plan.galley.clone(), 16.0 * layout.paint_scale * f32::from(text) / 100.0));
                        });
                        textures.finish(&mut output);
                        let (row, face, measured, font_size) = measured.unwrap();
                        let (clip, rendered) = output.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.job.text == value => Some((s.clip_rect, t)),
                            _ => None,
                        }).expect("production painter retained the readback");
                        let caret = output.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Path(path) if s.clip_rect == face && path.closed && path.points.len() == 3 => Some(path),
                            _ => None,
                        }).expect("dedicated caret");
                        assert!(std::sync::Arc::ptr_eq(&measured, &rendered.galley));
                        assert!(!rendered.galley.elided && !rendered.galley.job.sections.is_empty());
                        assert!(rendered.galley.job.sections.iter().all(|section|
                            (section.format.font_id.size - font_size).abs() < 0.01));
                        assert!(row.contains_rect(clip) && clip.right() < caret.points[0].x);
                        let ink = rendered.galley.mesh_bounds.translate(rendered.pos.to_vec2());
                        assert!(ink.is_positive() && clip.expand(0.5).contains_rect(ink), "{value} {view}/{text} {width}");
                        retained += 1;
                    }
                }
            }
        }
    }
    assert_eq!(retained, 180);
    assert!(widened && stacked, "the matrix must exercise both adaptations");
}

#[test]
fn w52_reader_language_wrap_is_measured_before_card_focus_and_uses_the_paint_clip() {
    use crate::bigpicture::steam_ui::settings_paint;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    ctx.set_pixels_per_point(1.42);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 750.0));
    let value = "Автоматически (Очень длинное имя выбранного языка для проверки: Русский)";
    let mut measured = None;
    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        settings_paint::publish_native_text_scale(ui.ctx(), 100);
        settings_paint::publish_settings_text_preview(ui.ctx(), Some(150));
        let p = ui.painter().with_clip_rect(screen);
        let layout = settings_dropdown_layout(330.0, 1.5, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        let title = p.layout_no_wrap("Язык программы чтения".to_owned(),
            settings_dropdown_value_font(&p, layout.paint_scale), Color32::PLACEHOLDER);
        let plan = MeasuredDropdownFace::new(&p, layout, value, title.size().x);
        assert!(plan.stacked && plan.galley.rows.len() > 1 && !plan.galley.elided);
        let row = Rect::from_min_size(pos2(20.0, 100.0), vec2(330.0, plan.card_height(64.0, title.size().y)));
        let face = plan.selector(row);
        assert!(row.contains_rect(face) && plan.ink.height() < face.height());
        let scroll_clip = Rect::from_min_max(egui::Pos2::ZERO, pos2(900.0, face.bottom() - 1.0));
        assert!(w21_body_visible(row, Some(face), screen));
        assert!(!w21_body_visible(row, Some(face), scroll_clip));
        let body = W21BodyInput { native: true, active: true, scrolling: false, direction: None, clip: screen,
            reveal: std::cell::Cell::new(None) };
        let id = Id::new("reader-reflow-clip");
        let hit = Hit { focused: true, activated: true, glow: 1.0, response: None };
        assert!(body.activate_scoped(ui, id, &hit, row, Some(face), scroll_clip, Some(id))
            == W21BodyActivation::None);
        assert_eq!(body.reveal.get(), Some((id, row)));
        assert!(body.activate_scoped(ui, id, &hit, row, Some(face), screen, Some(id))
            == W21BodyActivation::None, "the earlier reveal consumed this A");
        plan.paint(&p, face, scroll_clip, true);
        measured = Some((face, layout.paint_scale, scroll_clip));
    });
    textures.finish(&mut output);
    let (face, scale, scroll_clip) = measured.unwrap();
    let text_clip = selector_value_bounds(face, scale).0.intersect(scroll_clip);
    assert!(output.shapes.iter().any(|s| s.clip_rect == text_clip
        && matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == value && !t.galley.elided)));
}

#[test]
fn w52_reader_language_touch_rejects_old_readback_visit_geometry_or_clip() {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(550.0, 350.0));
    let row = Rect::from_min_size(pos2(24.0, 38.0), vec2(330.0, 110.0));
    let face = Rect::from_min_size(pos2(43.0, 68.0), vec2(292.0, 69.0));
    let id = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-language"));
    assert!(reader_language_selector(ACCESSIBILITY, "disp-reader-language", true));
    assert!(!reader_language_selector(ACCESSIBILITY, "disp-reader-language", false));
    assert!(!reader_language_selector(DISPLAY, "disp-reader-language", true));
    assert!(!reader_language_selector(ACCESSIBILITY, "disp-reader-language-extra", true));
    assert!(!reader_language_selector(ACCESSIBILITY, "disp-acc-colorblind", true));

    for case in 0..7 {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pos = face.center();
        let button = |pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let clip = |case| if case == 4 { screen.shrink(3.0) } else { screen };
        let changed_face = if case == 3 { face.translate(vec2(0.0, 2.0)) } else { face };
        let scope = |case| reader_language_pointer_scope(
            if case == 1 { 9 } else { 8 },
            if case == 2 { "Automatic (English)" } else { "Автоматически (Русский)" },
            if case == 3 { changed_face } else { face }, clip(case),
            if case == 5 { 32.0 } else { 36.0 },
            if case == 6 { 1.0 } else { 1.42 },
        );
        let mut observed = Vec::new();
        for (phase, events) in [vec![egui::Event::PointerMoved(pos)], vec![button(true)], vec![button(false)]]
            .into_iter().enumerate()
        {
            let current = if phase == 2 { case } else { 0 };
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let clipped = clip(current);
                let body = W21BodyInput {
                    native: true, active: true, scrolling: false, direction: None, clip: screen,
                    reveal: std::cell::Cell::new(None),
                };
                let response = ui.interact(row, id, egui::Sense::click());
                observed.push(body.pointer_scoped(ui, id, row, Some(&response), phase == 2,
                    clipped, Some(scope(current))));
            });
            textures.finish(&mut output);
        }
        assert_eq!(observed, [false, false, case == 0], "scope change case {case}");
    }
}

#[test]
fn w52_m24l_reader_option_accepts_only_the_typed_visible_sheet_row() {
    use crate::bigpicture::system::accessibility::ReaderLanguage;
    let locale = i18n::Lang::English;
    let parent = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-language"));
    let options = ChoiceOptions {
        denied: None,
        entries: ReaderLanguage::ALL.into_iter().map(|x|
            (x.wire().into(), x.settings_caption_for_reader(locale))).collect(),
        selected: Some(2),
    };
    let mut origin = ListedChoiceOrigin {
        section: ACCESSIBILITY, row: parent, title: "not uttered".into(),
        value: "not uttered".into(), options,
    };
    let sheet = parent.with(("listed-options", ACCESSIBILITY, 42_u64));
    for (i, language) in ReaderLanguage::ALL.into_iter().enumerate() {
        assert_eq!(public_reader_language_option(&origin, sheet, sheet.with(i), locale), Some(language));
    }
    for id in [parent, sheet.with(ReaderLanguage::ALL.len()), parent.with(2_usize)] {
        assert_eq!(public_reader_language_option(&origin, sheet, id, locale), None);
    }
    origin.options.entries[2].1 = "Synthetic non-public caption".into();
    assert_eq!(public_reader_language_option(&origin, sheet, sheet.with(2_usize), locale), None);
    origin.options.entries.swap(1, 2);
    assert!(!public_reader_language_catalogue(&origin));
}

#[test]
fn m29v_reader_color_filter_catalogue_rejects_private_captions_and_replaced_sheet() {
    use crate::bigpicture::system::accessibility::ColorblindFilterMode as Mode;
    use crate::bigpicture::focus::reader::SettingsChoice;
    let row = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-colorblind"));
    for locale in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
        let mut origin = ListedChoiceOrigin { section: ACCESSIBILITY, row,
            title: "never uttered".into(), value: "never uttered".into(),
            options: ChoiceOptions { selected: Some(0), denied: None,
                entries: Mode::ALL.into_iter().enumerate().map(|(i, mode)|
                    (i.to_string(), mode.label(locale).to_owned())).collect() } };
        let sheet = row.with(("listed-options", ACCESSIBILITY, 42_u64));
        assert!(public_reader_color_catalogue(&origin, locale));
        for (i, mode) in Mode::ALL.into_iter().enumerate() {
            assert_eq!(public_reader_settings_option(&origin,sheet,sheet.with(i),locale),
                Some(SettingsChoice::ColorFilter(mode)));
        }
        let other = row.with(("listed-options", ACCESSIBILITY, 43_u64));
        for id in [row,other.with(1_usize),sheet.with(Mode::ALL.len())] {
            assert_eq!(public_reader_settings_option(&origin,sheet,id,locale), None);
        }
        origin.options.entries[1].1 = "synthetic private fixture".into();
        assert!(!public_reader_settings_catalogue(&origin, locale));
        assert_eq!(public_reader_settings_option(&origin,sheet,sheet.with(0_usize),locale), None);
    }
}

#[test]
fn m29v_reader_color_filter_real_picker_retained_paint_and_back() {
    use crate::bigpicture::{Press, system::accessibility::ColorblindFilterMode as Mode};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let row = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-colorblind"));
    let mut bp = BigPicture::default();
    bp.open_settings_at(ACCESSIBILITY, 0.0);
    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(&ctx);
    let locale = i18n::language();
    let mut time = 0.0;
    let mut witnessed = Vec::new();
    for (open, mut presses) in [
        (true, vec![]), (false, vec![]), (false, vec![]),
        (false, vec![(Press::Move(Dir::Down), false)]),
        (false, vec![]), (false, vec![]), (false, vec![(Press::B, false)]),
    ] {
        time += 0.25;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen),
            time: Some(time), ..Default::default() }, |ui| {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
            let captured = capture_settings_dropdown(&mut bp, &ctx, &mut presses, true, true);
            let step = menu_step(Mode::ALL.map(|mode| mode.label(locale)), Some(0),
                |_,_,_,_| panic!("Reader cannot select a filter"));
            route_listed_setting_row(&mut bp,&ctx,row,"Colorblind Filter",Mode::None.label(locale),true,open,step);
            if let Some((section, active_row, pick)) =
                bp.settings.listed_dropdown.draw(ui, screen, 1.25, &captured, None)
            {
                assert_eq!((section,active_row),(ACCESSIBILITY,row));
                assert!(pick.is_none());
                restore_listed_choice(&mut bp,section,active_row);
            }
            let picker = &bp.settings.listed_dropdown;
            if let Some((origin, opened)) = picker.opened.as_ref() {
                let sheet = row.with(("listed-options", ACCESSIBILITY,*opened));
                if let Some((frame,pass,id)) = picker.reader_language_paint {
                    assert_eq!((frame,pass),(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr()));
                    assert_eq!(picker.focus.reader_visible_focus(&ctx),Some(id));
                    if let Some(mode) = public_reader_color_option(origin,sheet,id,locale) {
                        witnessed.push(mode);
                    }
                }
            } else {
                assert!(picker.reader_language_paint.is_none());
            }
        });
        textures.finish(&mut out);
    }
    assert!(witnessed.contains(&Mode::None) && witnessed.contains(&Mode::Protanopia));
    assert!(!bp.settings.listed_dropdown.is_open());
    assert_eq!(bp.settings.last_focus,Some(row));
    assert_eq!(bp.settings.accessibility_cfg.colorblind_mode,Mode::None);
}

#[test]
fn w52_reader_language_picker_keeps_real_tokens_and_returns_to_its_existing_row() {
    use crate::bigpicture::Press;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let origin = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-language"));
    let caption = "Автоматически (Русский)";
    let mut bp = BigPicture::default();
    bp.open_settings_at(ACCESSIBILITY, 0.0);
    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
    bp.sync_skin_with_ctx(&ctx);
    let mut time = 0.0;
    let mut drive = |bp: &mut BigPicture, open, mut presses: Vec<(Press, bool)>| {
        time += 0.25;
        let mut result = None;
        let mut output = ctx.run_ui(egui::RawInput {
            focused: true, screen_rect: Some(screen), time: Some(time), ..Default::default()
        }, |ui| {
            let captured = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
            let step = keyed_menu_step(
                [("auto".to_owned(), caption.to_owned()), ("ru".to_owned(), "Русский".to_owned())],
                Some(0), |_, _, _, _| panic!("synthetic route must not write the preference"),
            );
            route_listed_setting_row(bp, &ctx, origin, "Язык программы чтения", caption, true, open, step);
            if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, screen, 1.5, &captured, None) {
                restore_listed_choice(bp, section, row);
                assert_eq!((section, row), (ACCESSIBILITY, origin));
                result = Some(pick.map(|(_, index)| index));
            }
            if let Some((active, _)) = &bp.settings.listed_dropdown.opened {
                assert_eq!(active.value, caption);
                assert_eq!(active.options.entries[1].0, "ru");
            }
        });
        textures.finish(&mut output);
        result
    };

    assert_eq!(drive(&mut bp, true, vec![]), None);
    assert!(bp.settings.listed_dropdown.is_open());
    assert_eq!(drive(&mut bp, false, vec![]), None);
    assert_eq!(drive(&mut bp, false, vec![(Press::B, false)]), None);
    assert!(!bp.settings.listed_dropdown.is_open());
    assert_eq!(bp.settings.last_focus, Some(origin));
    assert_eq!(bp.focus.current, Some(origin));

    assert_eq!(drive(&mut bp, true, vec![]), None);
    assert_eq!(drive(&mut bp, false, vec![]), None);
    assert_eq!(drive(&mut bp, false, vec![(Press::Move(Dir::Down), false)]), None);
    assert_eq!(drive(&mut bp, false, vec![(Press::A, false)]), Some(Some(1)));
    assert!(!bp.settings.listed_dropdown.is_open());
    assert_eq!(bp.focus.current, Some(origin));
}

#[test]
fn w52_closed_selector_values_use_settings_text_scale_and_keep_the_caret_clear() {
    use crate::bigpicture::steam_ui::settings_paint;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let full = "HDMI Speakers";
    let long = "Display unavailable on the current external monitor";
    for (s, native, preview) in [
        (1.0, 100, None),
        (1.0, 150, None),
        (1.5, 100, None),
        (1.5, 150, None),
        (1.42, 100, Some(150)),
    ] {
        let audio = Rect::from_min_size(pos2(30.0, 30.0), vec2(250.0 * s, 40.0 * s));
        let refresh = Rect::from_min_size(pos2(30.0, 120.0), vec2(160.0 * s, 32.0 * s));
        let unavailable = Rect::from_min_size(pos2(30.0, 210.0), vec2(104.0 * s, 40.0 * s));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                settings_paint::publish_native_text_scale(ui.ctx(), native);
                settings_paint::publish_settings_text_preview(ui.ctx(), preview);
                let p = ui.painter();
                paint_settings_dropdown_box_impl(p, audio, "Speakers", true, s, true, Some(full), false);
                paint_settings_dropdown_box(p, refresh, "120 Hz", false, s);
                let mut faded = p.clone();
                faded.multiply_opacity(0.45);
                paint_settings_dropdown_box(&faded, unavailable, long, false, s);
            },
        );
        textures.finish(&mut out);

        let expected_size = 16.0 * s * (f32::from(preview.unwrap_or(native)) / 100.0);
        for (face, value, elided) in [(audio, full, false), (refresh, "120 Hz", false), (unavailable, long, true)] {
            let caret = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Path(p) if s.clip_rect == face && p.closed && p.points.len() == 3 => Some(p),
                _ => None,
            }).expect("existing selector disclosure triangle");
            let (clip, text) = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == value => Some((s.clip_rect, t)),
                _ => None,
            }).expect("real value (or the full audio value on focus)");
            assert!(face.contains_rect(clip) && clip.right() < caret.points[0].x);
            assert_eq!(text.galley.elided, elided);
            assert_eq!(text.galley.rows.len(), 1);
            assert!(!text.galley.job.sections.is_empty());
            assert!(text.galley.job.sections.iter().all(|section|
                (section.format.font_id.size - expected_size).abs() < 0.01));
            let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
            assert!(ink.is_positive() && clip.expand(0.5).contains_rect(ink));
        }
    }
}

pub(super) fn layout_checklist_visible(bp: &BigPicture) -> bool { listed_dropdown_root(bp) && bp.settings.listed_dropdown.keyboard_layout.is_some() }
pub(super) fn settings_dropdown_open(bp: &BigPicture) -> bool {
    bp.settings.osk_position_dropdown.is_open()
        || bp.settings.osk_theme_dropdown.is_open() || bp.settings.keyboard_preview.is_open()
        || bp.settings.listed_dropdown.is_open()
}

pub(super) enum VisibleSettingsDropdown {
    KeyboardPosition,
    KeyboardTheme,
    KeyboardPreview,
}

pub(super) fn visible_settings_dropdown(bp: &BigPicture) -> Option<VisibleSettingsDropdown> {
    if !osk_position_dropdown_root(bp) {
        return None;
    }
    if bp.settings.osk_position_dropdown.is_open() {
        Some(VisibleSettingsDropdown::KeyboardPosition)
    } else if bp.settings.osk_theme_dropdown.is_open() {
        Some(VisibleSettingsDropdown::KeyboardTheme)
    } else if bp.settings.keyboard_preview.is_open() {
        Some(VisibleSettingsDropdown::KeyboardPreview)
    } else {
        None
    }
}

pub(in crate::bigpicture) fn settings_dropdown_visible(bp: &BigPicture) -> bool {
    visible_settings_dropdown(bp).is_some()
        || (listed_dropdown_root(bp) && bp.settings.listed_dropdown.is_open())
}

pub(super) fn settings_dropdown_closed_this_frame(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.settings.osk_position_dropdown.closed_this_frame(ctx)
        || bp.settings.osk_theme_dropdown.closed_this_frame(ctx)
        || bp.settings.keyboard_preview.closed_this_frame(ctx)
        || bp.settings.listed_dropdown.closed_this_frame(ctx)
}

#[derive(Default)]
pub(in crate::bigpicture) struct SettingsDropdownFrame {
    pub(in crate::bigpicture) blocks_background: bool,
    pub(super) dir: Option<Dir>,
    pub(super) confirm: bool,
    /// Before filtering horizontal navigation or resolving a boundary bump.
    pub(super) raw_move: bool,
}

fn is_osk_overlay_position(section: usize, row: Id) -> bool {
    section == KEYBOARD && row == Id::unique(("bp-set-row", KEYBOARD, osk_position_dropdown::OVERLAY_ROW_KEY))
}

/// Retire ownership before the waking frame's A/Enter/touch can reach the
/// obsolete sheet or the restored root row. Only restore a still-live opener
/// in the same root; a page/viewport replacement never receives old focus.
fn retire_stale_osk_position(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    let desktop = bp.settings.osk_position_dropdown.is_open();
    let overlay = bp.settings.listed_dropdown.opened.as_ref()
        .filter(|(origin, _)| is_osk_overlay_position(origin.section, origin.row))
        .map(|(origin, _)| origin.row);
    let (prior, row, root_live) = if desktop {
        (bp.settings.osk_position_dropdown.position_visit(), osk_position_dropdown::root_focus_id(),
            osk_position_dropdown_root(bp))
    } else if let Some(row) = overlay {
        (bp.settings.listed_dropdown.position_visit, row, listed_dropdown_root(bp) && bp.settings.section == KEYBOARD)
    } else {
        return false;
    };
    let current = osk_position_dropdown::PositionPrefsVisit::for_root(bp, ctx);
    if root_live && prior == Some(current) { return false; }
    if desktop {
        bp.settings.osk_position_dropdown.cancel(ctx);
    } else {
        bp.settings.listed_dropdown.close(ctx);
    }
    if root_live && prior.is_some_and(|visit| visit.same_root(current))
        && (bp.focus.exists(row) || bp.settings.root_row_ids.contains(&row))
    {
        restore_listed_choice(bp, KEYBOARD, row);
    }
    true
}

pub(in crate::bigpicture) fn capture_settings_dropdown(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    presses: &mut Vec<(crate::bigpicture::Press, bool)>,
    foreground: bool,
    focused: bool,
) -> SettingsDropdownFrame {
    use crate::bigpicture::Press;
    let foreground = foreground && !covering_modal_active(bp);
    // Global pre-body input capture keeps preview authority even after the
    // Display page/picker has closed, the window loses focus or another modal covers it.
    if display_mode_preview_pending(bp) {
        let back=ctx.input(|i|i.key_pressed(egui::Key::Escape)) || presses.iter().any(|&(p,_)|p==Press::B);
        let (visible, closed)=service_mode_preview(bp,ctx,foreground,focused,back);
        if visible || closed {
            let mut frame=SettingsDropdownFrame{blocks_background:true,..SettingsDropdownFrame::default()};
            if visible && !back {
                frame.raw_move=presses.iter().any(|&(p,_)|matches!(p,Press::Move(_)));
                for &(p,_) in presses.iter() {match p {
                    Press::Move(dir @ (Dir::Up | Dir::Down))=>frame.dir=Some(dir), Press::A=>frame.confirm=true, _=>{},
                }}
                if frame.raw_move {frame.confirm=false;}
            }
            presses.clear(); return frame;
        }
    }
    if bp.settings.keyboard_preview.is_open() {
        return keyboard_preview::capture(bp, ctx, presses, foreground, focused);
    }
    if !settings_dropdown_open(bp) {
        // Direct Back can close before the polled batch is routed this frame.
        if foreground && matches!(bp.page(), Page::Settings)
            && settings_dropdown_closed_this_frame(bp, ctx)
        {
            presses.clear();
            return SettingsDropdownFrame { blocks_background: true, ..SettingsDropdownFrame::default() };
        }
        return SettingsDropdownFrame::default();
    }
    if !foreground {
        // A higher-priority existing modal keeps its entire input batch.
        bp.settings.osk_position_dropdown.clear();
        bp.settings.osk_theme_dropdown.clear();
        let preview=bp.settings.listed_dropdown.mode_preview.take();
        bp.settings.listed_dropdown=ListedDropdown::default();
        bp.settings.listed_dropdown.mode_preview=preview;
        return SettingsDropdownFrame::default();
    }
    if retire_stale_osk_position(bp, ctx) {
        presses.clear();
        return SettingsDropdownFrame { blocks_background: true, ..Default::default() };
    }
    if bp.settings.listed_dropdown.wishlist_categories.is_some() {
        let frame = wishlist_category_picker::capture(bp, ctx, presses, focused);
        presses.clear();
        return frame;
    }
    if let Some(draft) = bp.settings.listed_dropdown.keyboard_layout.as_ref() {
        let live = listed_dropdown_root(bp) && focused && draft.visit_matches(bp, ctx);
        if !live {
            if let Some((section,row)) = bp.settings.listed_dropdown.close(ctx) {
                restore_listed_choice(bp,section,row);
            }
            presses.clear();
            return SettingsDropdownFrame { blocks_background: true, ..Default::default() };
        }
        let frame = keyboard_layout_picker::capture(
            bp.settings.listed_dropdown.keyboard_layout.as_mut().expect("live checklist"),ctx,presses);
        presses.clear();
        return frame;
    }
    let mut frame = SettingsDropdownFrame { blocks_background: true, ..SettingsDropdownFrame::default() };
    let is_theme = bp.settings.osk_theme_dropdown.is_open();
    let is_position = bp.settings.osk_position_dropdown.is_open();
    let is_listed = bp.settings.listed_dropdown.is_open();
    let scope_valid = if is_listed {
        listed_dropdown_root(bp) && bp.settings.listed_dropdown.opened.as_ref()
            .is_some_and(|(origin, _)| origin.section == bp.settings.section)
    } else { osk_position_dropdown_root(bp) };
    if !scope_valid || !focused {
        if is_listed {
            // Scope retirement is not user Back: never leave an old
            // parent's catalogue armed when the source/handoff is gone.
            if let Some((section, row)) = bp.settings.listed_dropdown.close(ctx) {
                restore_listed_choice(bp, section, row);
            }
        } else if is_theme {
            bp.settings.osk_theme_dropdown.cancel(ctx);
            restore_osk_theme_row_focus(bp);
        } else if is_position {
            bp.settings.osk_position_dropdown.cancel(ctx);
            restore_osk_position_row_focus(bp);
        }
    } else if ctx.input(|input| input.key_pressed(egui::Key::Escape))
        || presses.iter().any(|&(press, _)| press == Press::B)
    {
        if is_listed {
            consume_listed_back(bp);
        } else if is_theme {
            consume_osk_theme_back(bp);
        } else if is_position {
            consume_osk_position_back(bp);
        }
    } else {
        if is_listed && bp.settings.listed_dropdown.notification_game.draft.is_some() {
            let mut nav = crate::bigpicture::osk::OskInput::default();
            for &(press, from_keys) in presses.iter() { nav.handle_press(press, from_keys); }
            if nav.dir.is_some() { nav.confirm=false; nav.rt=false; }
            bp.settings.listed_dropdown.notification_game.input=nav;
            presses.clear();
            return frame;
        }
        // The entire batch belongs to the picker. A before Move is just as
        // ambiguous as A after Move, including Left/Right (filtered below)
        // and a vertical step that hits a boundary without moving focus.
        frame.raw_move = presses.iter().any(|&(press, _)| matches!(press, Press::Move(_)));
        for &(press, _) in presses.iter() {
            match press {
                Press::Move(dir @ (Dir::Up | Dir::Down)) => frame.dir = Some(dir),
                Press::A => frame.confirm = true,
                _ => {}
            }
        }
        // Only a single uncontested horizontal move in this exact game
        // catalogue can navigate the submenu; all generic pickers and
        // ambiguous Move+A or competing directions retain their old fence.
        if is_listed && !frame.confirm && frame.dir.is_none()
            && bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin,_)|game_cap_menu(origin))
        {
            let mut moves = presses.iter().filter_map(|&(press,_)| match press {
                Press::Move(dir) => Some(dir), _ => None,
            });
            if let Some(dir @ (Dir::Left | Dir::Right)) = moves.next() {
                if moves.next().is_none() { frame.dir = Some(dir); }
            }
        }
        if is_position || is_theme || is_listed {
            frame.confirm &= !frame.raw_move;
        }
    }
    presses.clear();
    frame
}

pub(super) fn resolve_osk_position_dropdown(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SettingsDropdownFrame,
    save: impl FnOnce(&OskPreferences),
) {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_position_dropdown.is_open()
        || retire_stale_osk_position(bp, ui.ctx())
    {
        return;
    }
    let position_visit = bp.settings.osk_position_dropdown.position_visit();
    osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ui.ctx()).publish(ui.ctx());
    let live = bp.settings.osk_prefs.position;
    match bp.settings.osk_position_dropdown.draw_with_batch(ui, screen, scale, live, i18n::language(), input.dir, input.confirm, input.raw_move) {
        osk_position_dropdown::Outcome::Selected(choice) => {
            restore_osk_position_row_focus(bp);
            let current = bp.settings.osk_prefs.position;
            if osk_position_dropdown_root(bp) && bp.settings.osk_prefs_loaded && !ui.ctx().will_discard()
                && ui.ctx().current_pass_index() == 0 && ui.ctx().viewport_id() == egui::ViewportId::ROOT
                && position_visit == Some(osk_position_dropdown::PositionPrefsVisit::for_root(bp, ui.ctx()))
                && let Some(target) = choice.target_for(current)
            {
                set_osk_position(&mut bp.settings, ui.ctx(), target, save);
            }
        }
        osk_position_dropdown::Outcome::Cancelled => restore_osk_position_row_focus(bp),
        _ => {}
    }
}

pub(super) fn resolve_osk_theme_dropdown(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SettingsDropdownFrame,
    save: impl FnOnce(&OskPreferences, &OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_theme_dropdown.is_open() {
        return Ok(());
    }
    osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ui.ctx()).publish(ui.ctx());
    let live = bp.settings.osk_prefs.theme;
    match bp.settings.osk_theme_dropdown.draw_with_batch(ui, screen, scale, live, i18n::language(), input.dir, input.confirm, input.raw_move) {
        osk_position_dropdown::ThemeOutcome::Selected(choice) => {
            restore_osk_theme_row_focus(bp);
            if osk_position_dropdown_root(bp) && bp.settings.osk_prefs_loaded
                && !ui.ctx().will_discard() && ui.ctx().current_pass_index() == 0
                && ui.ctx().viewport_id() == egui::ViewportId::ROOT
                && let Some(target) = choice.target_for(bp.settings.osk_prefs.theme)
            {
                set_osk_theme(&mut bp.settings, ui.ctx(), live, target, save)?;
            }
        }
        osk_position_dropdown::ThemeOutcome::Cancelled => restore_osk_theme_row_focus(bp),
        _ => {}
    }
    Ok(())
}

/// Use the actual reserved Settings chrome, before the layout computes any
/// card rect or interaction target. Clipping only paint would leave old hits.
pub(super) fn settings_picker_body(screen: Rect, view: Rect) -> Rect {
    screen.intersect(view)
}

pub(in crate::bigpicture) fn draw_settings_dropdown(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect, input: &SettingsDropdownFrame,
    draw_cancel_footer: impl FnOnce(&mut BigPicture),
) -> bool {
    if retire_stale_osk_position(bp, ui.ctx()) { return true; }
    if bp.settings.keyboard_preview.is_open() {
        if keyboard_preview::current_valid(bp, f, ui) { draw_cancel_footer(bp); }
        keyboard_preview::draw(bp, ui, f, screen);
        return true;
    }
    if listed_dropdown_root(bp) && bp.settings.section==DISPLAY
        && bp.settings.listed_dropdown.mode_preview.as_ref().is_some_and(|p|!p.detached) {
        draw_cancel_footer(bp);
        draw_mode_preview(bp,ui,screen,f.s,input);
        return true;
    }
    if bp.settings.listed_dropdown.wishlist_categories.is_some() {
        if listed_dropdown_root(bp) { draw_cancel_footer(bp); }
        wishlist_category_picker::draw(bp,ui,f,screen,input);
        return true;
    }
    if listed_dropdown_root(bp) && bp.settings.listed_dropdown.keyboard_layout.is_some() {
        if keyboard_layout_picker::current_valid(bp,ui,f) { draw_cancel_footer(bp); }
        keyboard_layout_picker::draw(bp,ui,f,screen,input);
        return true;
    }
    if listed_dropdown_root(bp) && bp.settings.listed_dropdown.is_open() {
        draw_cancel_footer(bp);
        let reference = if bp.settings.listed_dropdown.opened.as_ref()
            .is_some_and(|(origin, _)| gap4_menu(origin.section, origin.row).is_some()) {
            gap7_view_unit(bp, ui.ctx(), f.view, f.s)
        } else { None };
        let sheet_screen = settings_picker_body(screen, f.view);
        bp.remember_reader_language_opening(ui.ctx(), f.app);
        if let Some((step, index)) = resolve_listed_dropdown_choice(bp, ui, sheet_screen, f.s, input, reference) {
            (step.run)(bp, f, ui.ctx(), ChoiceChange::Pick(index));
        }
        return true;
    }
    let writable = !f.app.demo && !f.app.exiting;
    let before = bp.settings.osk_position_dropdown.is_open().then(|| bp.settings.osk_prefs.clone());
    let result = draw_settings_dropdown_host(
        bp, ui, settings_picker_body(screen, f.view), f.s, input, draw_cancel_footer,
        |next| desktop_position_receipt(writable,
            || OskPreferences::save_position_confirmed(before.as_ref().ok_or(std::io::ErrorKind::InvalidInput)?, next, osk_prefs::OskPositionSurface::Desktop),
            |a| f.actions.push(a)),
        |before, next| {
            if !writable { return Err(std::io::ErrorKind::PermissionDenied.into()); }
            OskPreferences::save_theme_confirmed(before, next)
        },
    );
    result.unwrap_or_else(|error| {
        f.actions.push(osk_theme_save_warning(error));
        true // The picker still owned this frame on failure.
    })
}

/// Separate the final admitted action from its external writer. The actual
/// paint, ownership and wake checks run before production or test dispatch.
pub(super) fn resolve_listed_dropdown_choice(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32,
    input: &SettingsDropdownFrame, reference: Option<f32>,
) -> Option<(StepAct, usize)> {
    if retire_stale_osk_position(bp, ui.ctx()) { return None; }
    let position_visit = bp.settings.listed_dropdown.position_visit;
    if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, screen, scale, input, reference) {
        restore_listed_choice(bp, section, row);
        let position_live = !is_osk_overlay_position(section, row)
            || position_visit == Some(osk_position_dropdown::PositionPrefsVisit::for_root(bp, ui.ctx()));
        pick.filter(|_| position_live)
    } else {
        // The real resume observer may advance during painting.
        retire_stale_osk_position(bp, ui.ctx());
        None
    }
}

/// Share the actual full-screen presentation gate with the isolated test
/// host. Only side effects and footer ownership are supplied by the caller.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_settings_dropdown_host(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SettingsDropdownFrame,
    draw_cancel_footer: impl FnOnce(&mut BigPicture),
    save_position: impl FnOnce(&OskPreferences),
    save_theme: impl FnOnce(&OskPreferences, &OskPreferences) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    let Some(picker) = visible_settings_dropdown(bp) else { return Ok(false) };
    draw_cancel_footer(bp);
    match picker {
        VisibleSettingsDropdown::KeyboardPosition => resolve_osk_position_dropdown(bp, ui, screen, scale, input, save_position),
        VisibleSettingsDropdown::KeyboardTheme => resolve_osk_theme_dropdown(bp, ui, screen, scale, input, save_theme)?,
        // Only the real Frame-bearing host may validate and paint this child.
        VisibleSettingsDropdown::KeyboardPreview => return Ok(false),
    }
    Ok(true)
}

/// Only the visible active Themes layer consumes Back. The existing
/// Settings modal owners retain their handling and priority.
pub(in crate::bigpicture) fn consume_themes_back(bp: &mut BigPicture) -> bool {
    if !bp.is_steam_skin() || !matches!(bp.page(), Page::Settings) || bp.osk_open()
        || covering_modal_active(bp)
    {
        return false;
    }
    steam_theme_nav::close_themes(bp)
}

/// Selector display and interaction inputs shared by the dropdown and inline paths.
pub(super) struct ChoicePresentation<'a> {
    pub(super) reference: Option<gap1a::Reference>,
    pub(super) gap_style: Option<gap1a::Reference>,
    pub(super) gap2_system: bool,
    pub(super) skin_overlay: bool,
    pub(super) steam_skin: bool,
    pub(super) steam_launcher: bool,
    pub(super) section: usize,
    pub(super) x: f32,
    pub(super) width: f32,
    pub(super) control_scale: f32,
    pub(super) row_gap: f32,
    pub(super) row_clip: Rect,
    pub(super) s: f32,
    pub(super) dir: Option<Dir>,
    pub(super) field_label_font: &'a egui::FontId,
    pub(super) field_note_font: &'a egui::FontId,
}
pub(super) struct ChoiceEntry {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) note: String,
    pub(super) value: String,
    pub(super) at_start: bool,
    pub(super) at_end: bool,
    pub(super) slider_fraction: Option<f32>,
    pub(super) wide_slider: Option<WideSlider>,
    pub(super) step: StepAct,
}

#[cfg(test)]
#[test]
fn w52_display_scale_endpoint_halos_fit_the_pane_without_moving_the_thumb() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    for (kind, steps) in [
        (WideSliderKind::ViewScale, SIZES.len()),
        (WideSliderKind::TextScale, TEXT_SCALE_STEPS.len()),
    ] {
        let slider = WideSlider { kind, steps, enabled: true };
        for (index, s) in [(0, 1.2), (steps - 1, 2.2)] {
            let card = Rect::from_min_size(pos2(580.0, 300.0),
                vec2(1286.0, settings_wide_slider_row_height(kind, s, true)));
            let pane = steam_skin_settings::display_rows_viewport(screen, card.left(), card.width(), 57.0, s);
            let fraction = index as f32 / (steps - 1) as f32;
            let field = settings_wide_slider_track(card, kind, s).0;
            let thumb = primitives::compute_sp_slider_geometry(field, fraction, s);
            assert_eq!(settings_wide_slider_pick(slider, Some(0.4), field, s, thumb.handle_center.x), Some(index));
            let id = Id::unique(("scale-halo", steps, index, kind == WideSliderKind::ViewScale));
            for animate in [true, false] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let painted = paint_settings_wide_slider_with_focus(
                        &ui.painter().with_clip_rect(pane), card, slider, Some(fraction),
                        "Scale", "", "", true, s, true, Some(primitives::SpSliderFocus { id, animate }),
                    );
                    assert_eq!(painted, field);
                });
                textures.finish(&mut out);
                let (clip, radius) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Circle(c) if c.center == thumb.handle_center && c.stroke.width > 2.0 * s =>
                        Some((shape.clip_rect, c.radius + c.stroke.width * 0.5)),
                    _ => None,
                }).expect("focused scale endpoint halo");
                assert!(radius > thumb.handle_radius);
                assert!(pane.contains_rect(clip));
                assert!(clip.top() >= card.top() && clip.bottom() <= card.bottom());
                assert!(clip.contains_rect(Rect::from_center_size(thumb.handle_center, vec2(2.0 * radius, 2.0 * radius))));
            }
        }
    }
}

/// Register every interactive row in the same shell queue, including recording radios.
#[cfg(test)]
#[test]
fn w120_mt39_settings_wide_focus_preserves_the_real_track_and_disabled_state() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let card = Rect::from_min_size(pos2(30.0, 35.0), vec2(450.0, 86.0));
    let id = Id::unique(("bp-set-row", "display", "brightness"));
    let slider = WideSlider { kind: WideSliderKind::Brightness, steps: 21, enabled: true };
    let mut frame = |t: f64, focused, enabled, scope: Option<Id>| {
        let mut track = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { time: Some(t), ..Default::default() }, |ui| {
            // A transition can draw a passive copy as well as the owning Settings row in one frame.
            let _ = paint_settings_wide_slider_with_focus(ui.painter(), card.translate(vec2(0.0, 120.0)), slider,
                Some(0.5), "Brightness", "50%", "", focused, 1.0, true, None);
            track = paint_settings_wide_slider_with_focus(ui.painter(), card, WideSlider { enabled, ..slider },
                Some(0.5), "Brightness", "50%", "", focused, 1.0, true,
                scope.map(|id| primitives::SpSliderFocus { id, animate: enabled }));
        });
        textures.finish(&mut out);
        let travel = primitives::compute_sp_slider_geometry(track, 0.5, 1.0);
        let radius = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Circle(c) if c.center == travel.handle_center && c.fill != egui::Color32::TRANSPARENT => Some(c.radius),
            _ => None,
        }).expect("painted Settings handle");
        (track, radius)
    };
    let base = frame(1.0, false, true, Some(id));
    let active = frame(1.01, true, true, Some(id));
    assert_eq!(active.0, base.0);
    assert!((active.1 / base.1 - 1.4).abs() < 0.001);
    let resumed = frame(1.05, true, true, Some(id));
    assert!(base.1 < resumed.1 && resumed.1 < active.1, "covered duplicate must not clear live focus");
    assert_eq!(frame(1.06, true, false, Some(id)), base);
}

#[cfg(test)]
#[test]
fn w06_cap_display_unknown_backlight_paints_locked_rail_and_visible_reason() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let card = Rect::from_min_size(pos2(30.0, 35.0), vec2(450.0, 86.0));
    let slider = WideSlider { kind: WideSliderKind::Brightness, steps: 21, enabled: false };
    let mut track = Rect::NOTHING;
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        track = paint_settings_wide_slider_with_focus(ui.painter(), card, slider, None,
            "Brightness", "", "Backlight unavailable", false, 1.0, true, None);
    });
    textures.finish(&mut out);
    let geometry = primitives::compute_sp_slider_geometry(track, 0.0, 1.0);
    assert!(geometry.track.is_positive());
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == geometry.track && r.fill == steam_skin_settings::COLOR_DIVIDER)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Text(t) if t.galley.job.text == "Backlight unavailable")));
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Circle(c) if c.center == geometry.handle_center)));
}

#[cfg(test)]
#[test]
fn w50_reader_unknown_readback_paints_no_handle_or_value() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(900.0, 48.0));
    let slider = WideSlider { kind: WideSliderKind::Reader, steps: 101, enabled: true };
    let mut field = Rect::NOTHING;
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        field = paint_settings_wide_slider_with_focus(ui.painter(), card, slider, None,
            "Fixture reader", "unknown-value", "", false, 1.0, true, None);
    });
    textures.finish(&mut out);
    let geometry = primitives::compute_sp_slider_geometry(field, 0.0, 1.0);
    let rail = Rect::from_min_max(pos2(field.left(), geometry.track.top()),
        pos2(field.right(), geometry.track.bottom()));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == rail && r.fill == SpPalette::SLIDER_TRACK_UNFILLED)));
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(_))));
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Text(t) if t.galley.job.text.contains("unknown-value"))));
    assert!(!settings_wide_slider_can_edit(slider, false, None));
}

/// Preserve system::game_recording_rows' authoritative serial order (Off, Manual, Background)
/// while painting the official radio order (Off, Background, Manual).
fn recording_radio_indices() -> [(recording::RecordingMode, usize); 3] {
    use recording::RecordingMode::*;
    [(Off, 0), (Background, 2), (Manual, 1)]
}

/// These are saved preferences, not permission or a live capture indicator.
fn recording_radio_text(
    mode: recording::RecordingMode,
    saved_minutes: u16,
) -> (&'static str, &'static str, Option<String>) {
    use recording::RecordingMode::*;
    match mode {
        Off => (
            t!("Recording off"),
            t!("Game recording is disabled for all games."),
            None,
        ),
        Background => (
            t!("Record in background"),
            t!("Records only the game you authorize, not the desktop."),
            super::recording_property_input::recording_property_replay_retention(mode, saved_minutes)
                .map(|min| format!("{}\n{}",
                    t!("For the next authorization, retain up to {min} minutes for replay.", min = min),
                    t!("A saved replay clip contains up to 30 seconds of available footage."))),
        ),
        Manual => (
            t!("Record manually"),
            t!("Start and stop recording the authorized game yourself. Saved clips stay on this device."),
            None,
        ),
    }
}

// This describes a conditional control, not current readiness or a capture grant.
fn recording_radio_manual_hint(mode: recording::RecordingMode, native_drm: bool) -> Option<&'static str> {
    (native_drm && mode == recording::RecordingMode::Manual).then(||
        t!("First allow this video segment in Quick Access. Return to the game within 20 seconds and press Guide + View to start. Once recording is active, press again to stop and save."))
}

struct RecordingManualHint {
    keys: [Rect; 2],
    plus: Rect,
    action: std::sync::Arc<egui::Galley>,
    action_at: egui::Pos2,
    height: f32,
}

// One measured, non-interactive chord. Keep the two badges together even
// when localized instructions must wrap below them in a narrow card.
fn layout_recording_manual_hint(painter: &egui::Painter, action: &str,
    font: &egui::FontId, room: f32, unit: f32) -> RecordingManualHint
{
    let h = (22.0 * unit).min(room / 3.43);
    let gap = 0.30 * h;
    let first = Rect::from_min_size(pos2(0.0, 0.0), vec2(h, h));
    let plus = Rect::from_min_size(pos2(first.right() + gap, 0.0), vec2(0.48*h, h));
    let last = Rect::from_min_size(pos2(plus.right() + gap, 0.0), vec2(1.35*h, h));
    let action_gap = 8.0 * unit;
    let inline = room - last.right() - action_gap >= 140.0 * unit;
    let action_x = if inline { last.right() + action_gap } else { 0.0 };
    let action = layout_wrapped(painter, action, font.clone(), SpPalette::GREYNEUTRAL_12,
        (room-action_x).max(1.0), usize::MAX);
    let action_y = if inline { (h-action.size().y).max(0.0)*0.5 } else { h+5.0*unit };
    let height = h.max(action_y + action.size().y);
    RecordingManualHint { keys: [first,last], plus, action, action_at: pos2(action_x, action_y), height }
}

fn paint_recording_manual_hint(p: &egui::Painter, origin: egui::Pos2,
    text: &RecordingManualHint, unit: f32)
{
    use crate::bigpicture::steam_ui::glyphs::{GlyphStyle, SteamGlyph, paint_glyph};
    let offset = origin.to_vec2();
    for (rect,glyph) in text.keys.into_iter().zip([SteamGlyph::XboxGuide,SteamGlyph::View]) {
        paint_glyph(p, rect.translate(offset), glyph, paint::GlyphFamily::Xbox, GlyphStyle::FooterLight, unit);
    }
    let plus = text.plus.translate(offset);
    let c = plus.center();
    let d = plus.width()*0.35;
    let stroke = egui::Stroke::new(plus.width()*0.14, SpPalette::HIGH_EMPHASIS);
    p.line_segment([c-vec2(d,0.0),c+vec2(d,0.0)],stroke);
    p.line_segment([c-vec2(0.0,d),c+vec2(0.0,d)],stroke);
    p.galley(origin + text.action_at.to_vec2(), text.action.clone(), SpPalette::GREYNEUTRAL_12);
}

struct RecordingRadioLayout {
    title: std::sync::Arc<egui::Galley>,
    description: std::sync::Arc<egui::Galley>,
    retention: Option<std::sync::Arc<egui::Galley>>,
    manual_hint: Option<RecordingManualHint>,
    description_top: f32,
    retention_top: f32,
    manual_hint_top: f32,
    height: f32,
}

fn layout_recording_radio_text(
    painter: &egui::Painter,
    (title, description, retention): (&str, &str, Option<&str>),
    manual_action: Option<&str>,
    (title_font, note_font): (&egui::FontId, &egui::FontId),
    width: f32,
    unit: f32,
) -> RecordingRadioLayout {
    let inset = 14.0 * unit;
    let room = (width - 2.0 * inset - 38.0 * unit).max(1.0);
    let title = layout_wrapped(painter, title, title_font.clone(),
        SpPalette::HIGH_EMPHASIS, room, usize::MAX);
    let wrap_note = |text| layout_wrapped(painter, text, note_font.clone(),
        SpPalette::GREYNEUTRAL_12, room, usize::MAX);
    let description = wrap_note(description);
    let retention = retention.map(wrap_note);
    let description_top = inset + title.size().y + 5.0 * unit;
    let description_bottom = description_top + description.size().y;
    let retention_top = description_bottom + 8.0 * unit;
    let text_bottom = retention.as_ref().map_or(description_bottom,
        |galley| retention_top + galley.size().y);
    let manual_hint_top = text_bottom + 8.0 * unit;
    let manual_hint = manual_action.map(|action|
        layout_recording_manual_hint(painter, action, note_font, room, unit));
    let text_bottom = manual_hint.as_ref().map_or(text_bottom, |hint| manual_hint_top + hint.height);
    let height = (text_bottom + inset).max(paint::MIN_HIT_TARGET_PX);
    RecordingRadioLayout { title, description, retention, manual_hint, description_top, retention_top,
        manual_hint_top, height }
}

// Only an oversized recording card uses this bounded header target: the
// real radio and the first wrapped title line remain one activation surface.
// Do not enable a partially clipped piece of it or the body description.
fn recording_radio_header_target(card: Rect, clip: Rect, unit: f32, first_line_height: f32) -> Rect {
    let inset = 14.0 * unit;
    let content_height = (20.0 * unit).max(first_line_height);
    let desired = content_height.max(paint::MIN_HIT_TARGET_PX.min(clip.height()));
    let top = (card.top() + inset - (desired - content_height) * 0.5).max(card.top());
    Rect::from_min_max(pos2(card.left(), top),
        pos2(card.right(), (top + desired).min(card.bottom())))
}

#[cfg(test)]
#[test]
fn w52_recording_radios_keep_the_retention_preference_separate_and_wrapped() {
    use recording::RecordingMode::*;
    for (raw, stored) in [(0, 5), (45, 45), (u16::MAX, 120)] {
        for (mode, _) in recording_radio_indices() {
            let (_, description, retention) = recording_radio_text(mode, raw);
            let expectation = (mode == Background).then(||
                format!("{}\n{}",
                    t!("For the next authorization, retain up to {min} minutes for replay.", min = stored),
                    t!("A saved replay clip contains up to 30 seconds of available footage.")));
            assert_eq!(retention, expectation);
            assert_eq!(description, match mode {
                Off => t!("Game recording is disabled for all games."),
                Background => t!("Records only the game you authorize, not the desktop."),
                Manual => t!("Start and stop recording the authorized game yourself. Saved clips stay on this device."),
            });
        }
    }

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let title = "Background recording with a long localized heading";
    let description = "Record only the game you authorize. This example represents a longer localized recording description.";
    let retention = "A later authorization can keep up to 120 minutes for replay, but only when that footage is available.";
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for unit in [1.0, 1.25, 1.42, 1.5] {
            let width = 340.0;
            let title_font = egui::FontId::proportional(18.0 * unit);
            let note_font = egui::FontId::proportional(16.0 * unit);
            let card = layout_recording_radio_text(ui.painter(),
                (title, description, Some(retention)), None, (&title_font, &note_font), width, unit);
            let retained = card.retention.as_ref().expect("separate retention paragraph");
            assert_eq!(card.title.job.text, title);
            assert_eq!(card.description.job.text, description);
            assert_eq!(retained.job.text, retention);
            assert!(card.description.rows.len() > 1 && retained.rows.len() > 1);
            let room = width - 66.0 * unit;
            assert!([&card.title, &card.description, retained].into_iter()
                .all(|galley| galley.size().x <= room + 1.0));
            assert!(card.description_top > 14.0 * unit + card.title.size().y);
            assert!(card.retention_top > card.description_top + card.description.size().y);
            assert!(card.height >= card.retention_top + retained.size().y);
        }
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_recording_manual_chord_is_native_only_and_wraps_in_one_card() {
    use recording::RecordingMode::*;
    assert!(recording_radio_manual_hint(Manual, false).is_none());
    assert!(recording_radio_manual_hint(Off, true).is_none());
    assert!(recording_radio_manual_hint(Background, true).is_none());
    let action = recording_radio_manual_hint(Manual, true).unwrap();
    assert_eq!(action, t!("First allow this video segment in Quick Access. Return to the game within 20 seconds and press Guide + View to start. Once recording is active, press again to stop and save."));
    let (_, description, retention) = recording_radio_text(Manual, 45);
    assert_eq!(description, t!("Start and stop recording the authorized game yourself. Saved clips stay on this device."));
    assert!(retention.is_none());
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let long = "Die Aufnahme dieses Abschnitts erst im Schnellzugriff ausdrücklich erlauben. Innerhalb von 20 Sekunden zum Spiel zurückkehren und Guide + View drücken; nach dem aktiven Beginn erneut drücken, um zu stoppen und zu speichern.";
    for unit in [1.0,1.25,1.42,1.5] {
        for width in [175.0,340.0,900.0] {
            let mut layouts = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let fonts = (&egui::FontId::proportional(18.0*unit), &egui::FontId::proportional(16.0*unit));
                let fields = ("Manual recording with a localized long title", description, None);
                let plain = layout_recording_radio_text(ui.painter(),fields,None,fonts,width,unit);
                let manual = layout_recording_radio_text(ui.painter(),fields,Some(long),fonts,width,unit);
                if let Some(hint) = &manual.manual_hint {
                    paint_recording_manual_hint(ui.painter(),pos2(52.0*unit,manual.manual_hint_top),hint,unit);
                }
                layouts = Some((plain,manual));
            });
            textures.finish(&mut out);
            let (plain,manual) = layouts.unwrap();
            let hint = manual.manual_hint.as_ref().unwrap();
            let room = width-66.0*unit;
            let [first,last] = hint.keys;
            assert!(first.is_positive() && last.is_positive() && hint.plus.is_positive());
            assert!(first.right() < hint.plus.left() && hint.plus.right() < last.left());
            assert!(last.right() <= room+0.01);
            assert_eq!(hint.action.job.text,long);
            assert!(hint.action_at.x+hint.action.size().x <= room+1.0);
            assert!(hint.action_at.x >= last.right() || hint.action_at.y >= last.bottom());
            assert!(manual.manual_hint_top > manual.description_top+manual.description.size().y);
            assert!(manual.height >= manual.manual_hint_top+hint.height+14.0*unit-0.01);
            assert!(manual.height > plain.height && plain.manual_hint.is_none());
            assert_eq!(manual.description.job.text,plain.description.job.text);
            if width==175.0 { assert!(hint.action_at.y > 0.0 && hint.action.rows.len()>1); }
            if width==900.0 { assert!(hint.action_at.x>last.right()); }
            // Real vector glyph paint, not emoji or a fake second button.
            let offset=vec2(52.0*unit,manual.manual_hint_top);
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,
                egui::Shape::Circle(c) if c.center==first.translate(offset).center())));
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,
                egui::Shape::Rect(r) if r.rect==last.translate(offset))));
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.job.text==long)));
            // The original oversized policy still targets the actual first line,
            // never the decorative chord. A short card keeps its whole surface.
            let card=Rect::from_min_size(pos2(0.,0.),vec2(width,manual.height));
            let small_clip=Rect::from_min_size(pos2(0.,0.),vec2(width,90.));
            if card.height()>small_clip.height() {
                let height=manual.title.rows.first().map_or(0.,|row|row.size.y.max(row.visuals.mesh_bounds.bottom()));
                let header=recording_radio_header_target(card,small_clip,unit,height);
                assert_eq!(w21_body_target(card,Some(header),small_clip),Some(header));
                assert!(header.bottom()<=manual.manual_hint_top);
                assert!(!w21_body_visible(card.translate(vec2(0.,-header.top()-1.)),
                    Some(header.translate(vec2(0.,-header.top()-1.))),small_clip));
            }
            let full_clip=card.expand(1.);
            assert_eq!(w21_body_target(card,None,full_clip),Some(card));
        }
    }
}

#[cfg(test)]
#[test]
fn w07_recording_radio_choice_maps_visual_rows_to_real_pick_indices() {
    use recording::RecordingMode::*;
    assert_eq!(recording_radio_indices().map(|(mode, i)| (mode, ChoiceChange::Pick(i))),
        [(Off,ChoiceChange::Pick(0)), (Background,ChoiceChange::Pick(2)), (Manual,ChoiceChange::Pick(1))]);
}

/// Returns the next layout cursor and only an explicitly selected preference effect.

/// Settings body actions use the current paint clip, not the logically
/// registered focus rect. Keep this separate from the shared Focus policy.
pub(super) struct W21BodyInput {
    pub(super) native: bool,
    pub(super) active: bool,
    pub(super) scrolling: bool,
    pub(super) direction: Option<Dir>,
    pub(super) clip: Rect,
    pub(super) reveal: std::cell::Cell<Option<(Id, Rect)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum W21BodyActivation { None, Pointer, Confirm }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum W21StorageTabStep { Blocked, Reveal, Select }

#[derive(Clone, Copy)]
struct W21BodyPointer {
    id: Id,
    rect: Rect,
    frame: u64,
    scope: Option<Id>,
}

fn w21_body_target(row: Rect, control: Option<Rect>, clip: Rect) -> Option<Rect> {
    if !row.is_positive() || !clip.is_positive()
        || ![row.min.x, row.min.y, row.max.x, row.max.y, clip.min.x, clip.min.y, clip.max.x, clip.max.y]
            .into_iter().all(f32::is_finite) {
        return None;
    }
    if row.height() <= clip.height() {
        return Some(row);
    }
    control.filter(|r| r.is_positive() && row.contains_rect(*r))
}

fn w21_body_visible(row: Rect, control: Option<Rect>, clip: Rect) -> bool {
    w21_body_target(row, control, clip).is_some_and(|target| clip.contains_rect(target))
}

fn w21_first_edge(slot: &mut Option<u64>, frame: u64) -> bool {
    slot.replace(frame) != Some(frame)
}

// Geometry witness for the ordinary Settings owner's retained-row return.
// This is paint evidence only: it grants no pointer/confirm/direction edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum W21ResumeRow {
    Visible,
    WaitingForScroll,
    Offscreen(Rect),
    Invalid,
}

#[derive(Clone, Copy)]
struct W21ResumeProbe {
    row: Id,
    stamp: (u64, u64),
    hits: u8,
    observed: W21ResumeRow,
}

fn w21_resume_probe_key(ctx: &egui::Context) -> Id {
    Id::unique(("m39v-settings-resume-row", ctx.viewport_id()))
}

pub(super) fn begin_w21_resume_probe(ctx: &egui::Context, row: Option<Id>) {
    let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    let key = w21_resume_probe_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<W21ResumeProbe>(key);
        if let Some(row) = row {
            d.insert_temp(key, W21ResumeProbe { row, stamp, hits: 0, observed: W21ResumeRow::Invalid });
        }
    });
}

pub(super) fn take_w21_resume_probe(ctx: &egui::Context) -> Option<W21ResumeRow> {
    let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    let key = w21_resume_probe_key(ctx);
    ctx.data_mut(|d| {
        let p = d.get_temp::<W21ResumeProbe>(key);
        d.remove::<W21ResumeProbe>(key);
        p.filter(|p| p.stamp == stamp && p.hits == 1).map(|p| p.observed)
    })
}

impl W21BodyInput {
    fn observe_resume_row(&self, focus: &Focus, ui: &Ui, id: Id, rect: Rect, clip: Rect, hit: &Hit) {
        if !hit.focused { return; }
        let ctx = ui.ctx();
        let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
        let key = w21_resume_probe_key(ctx);
        let clip = clip.intersect(self.clip).intersect(ui.clip_rect());
        let finite = [rect.min.x, rect.min.y, rect.max.x, rect.max.y, clip.min.x, clip.min.y,
            clip.max.x, clip.max.y].into_iter().all(f32::is_finite);
        let observed = if !self.active || !ui.is_enabled() || !ui.is_visible() || !finite
            || !rect.is_positive() || !clip.is_positive() || focus.current != Some(id) || focus.by_pointer {
            W21ResumeRow::Invalid
        } else if rect.intersect(clip).is_positive() {
            if self.scrolling { W21ResumeRow::WaitingForScroll } else { W21ResumeRow::Visible }
        } else if rect.left() < clip.right() && rect.right() > clip.left()
            && focus.moved && self.direction.is_none() {
            // Focus::item just requested a reveal for this retained logical
            // row. Never mark it visible or change its existing clip here.
            W21ResumeRow::Offscreen(rect)
        } else { W21ResumeRow::Invalid };
        ctx.data_mut(|d| {
            if let Some(mut p) = d.get_temp::<W21ResumeProbe>(key)
                && p.stamp == stamp && p.row == id
            {
                p.hits = p.hits.saturating_add(1);
                p.observed = observed;
                d.insert_temp(key, p);
            }
        });
    }

    pub(super) fn visible(&self, row: Rect, control: Option<Rect>) -> bool {
        !self.native || w21_body_visible(row, control, self.clip)
    }

    pub(super) fn focus_item(&self, focus: &mut Focus, ui: &Ui, id: Id, rect: Rect, clip: Rect) -> Hit {
        if !self.native {
            return focus.item(ui, id, rect, clip, Place::Bar);
        }
        // Focus owns logical registration, but its raw click feedback is
        // too early here. Replay only the accepted Settings pointer cue.
        let accept_pointer = self.active && !self.scrolling;
        let sounds = ui.input(|i| i.pointer.primary_released() || i.key_pressed(egui::Key::Enter)
            || i.key_pressed(egui::Key::Space));
        let _mute_generic = sounds.then(|| crate::bigpicture::nav_sound::mute_generic_focus_cues(ui.ctx()));
        let hit = focus.item(ui, id, rect, if accept_pointer { clip } else { Rect::NOTHING }, Place::Bar);
        drop(_mute_generic);
        self.observe_resume_row(focus, ui, id, rect, clip, &hit);
        hit
    }

    pub(super) fn display_reveal_target(&self, row: Rect, control: Option<Rect>) -> Option<Rect> {
        if !self.native || !self.active { return None; }
        w21_body_target(row, control, self.clip)
    }

    fn first_edge(&self, ctx: &egui::Context) -> bool {
        let frame = ctx.cumulative_frame_nr();
        let key = Id::unique(("w21-settings-body-edge", ctx.viewport_id()));
        ctx.data_mut(|d| {
            let mut old = d.get_temp::<u64>(key);
            let first = w21_first_edge(&mut old, frame);
            d.insert_temp(key, frame);
            first
        })
    }

    fn reveal(&self, id: Id, row: Rect, control: Option<Rect>) {
        if self.active && let Some(target) = w21_body_target(row, control, self.clip) {
            self.reveal.set(Some((id, target)));
        }
    }

    /// Hotkeys parent card only. Its backend access check remains in the
    /// existing launcher row/effect. Couple the contact lease to a presented
    /// eligible card, not merely to the same ID/geometry on the release frame.
    pub(super) fn activate_hotkey_card(
        &self, ui: &Ui, id: Id, hit: &Hit, row: Rect, button: Rect,
        paint_clip: Rect, source: Option<Id>,
    ) -> W21BodyActivation {
        let ctx = ui.ctx();
        let viewport = ctx.viewport_id();
        let frame = ctx.cumulative_frame_nr();
        let painted = id.with(("hotkey-card-presentation", viewport));
        let pointer_key = Id::unique(("w21-settings-body-pointer", viewport));
        let clip = self.clip.intersect(paint_clip).intersect(ui.clip_rect()).intersect(ctx.content_rect());
        let rect_bits = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
        let current = source.filter(|_| self.active && !self.scrolling && self.direction.is_none()
            && ui.is_enabled() && ui.is_visible() && crate::bigpicture::handoff::focused(ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && button.is_finite() && button.is_positive() && clip.contains_rect(button))
            .map(|source| source.with((rect_bits(row), rect_bits(button), rect_bits(clip),
                ctx.pixels_per_point().to_bits(), i18n::language().steam_name())));
        let prior = ctx.data(|d| d.get_temp::<(u64, Id, bool, bool)>(painted));
        let lost_logical_focus = prior.is_some_and(|(_, _, focused, _)| focused && !hit.focused);
        let stable = !lost_logical_focus && current.is_some_and(|now| prior.is_some_and(|(seen, old, _, _)|
            seen.checked_add(1) == Some(frame) && old == now));
        // A newly eligible presentation must actually see a neutral frame
        // before arming either a contact or Enter/A, even if the old edge
        // repeats while the readback becomes available.
        let neutral = !hit.activated && ui.input(|i| !i.pointer.primary_pressed() && !i.pointer.primary_down()
            && !i.pointer.primary_released() && !i.key_down(egui::Key::Enter) && !i.key_down(egui::Key::Space));
        let ready = stable && prior.is_some_and(|(_, _, _, armed)| armed);
        ctx.data_mut(|d| {
            if let Some(scope) = current { d.insert_temp(painted, (frame, scope, hit.focused, ready || neutral)); }
            else { d.remove::<(u64, Id, bool, bool)>(painted); }
            // A disabled/hidden/replaced presentation may have no pointer
            // event at all. Retire its exact old contact regardless, without
            // touching another control's lease.
            if !ready && d.get_temp::<W21BodyPointer>(pointer_key).is_some_and(|old| old.id == id) {
                d.remove::<W21BodyPointer>(pointer_key);
            }
        });
        if !ready {
            if current.is_some() { ctx.request_repaint(); }
            if hit.activated { let _ = self.first_edge(ctx); }
            return W21BodyActivation::None;
        }
        let scoped = W21BodyInput { native: true, active: true,
            scrolling: self.scrolling, direction: self.direction, clip,
            reveal: std::cell::Cell::new(None) };
        let picked = scoped.activate_scoped(ui, id, hit, row, Some(button), clip, current);
        if let Some(target) = scoped.reveal.get() { self.reveal.set(Some(target)); }
        match picked {
            W21BodyActivation::Confirm if !prior.is_some_and(|(_, _, focused, _)| focused) => W21BodyActivation::None,
            other => other,
        }
    }

    pub(super) fn activate(&self, ui: &Ui, id: Id, hit: &Hit, row: Rect, control: Option<Rect>) -> W21BodyActivation {
        self.activate_scoped(ui, id, hit, row, control, self.clip, None)
    }

    pub(super) fn activate_scoped(&self, ui: &Ui, id: Id, hit: &Hit, row: Rect, control: Option<Rect>,
        clip: Rect, scope: Option<Id>) -> W21BodyActivation
    {
        self.activate_scoped_with_face(ui, id, hit, row, control, clip, scope, None)
    }

    /// The position selector permits pointer activation only on its painted
    /// face, while A/Enter and reveal retain the original logical row.
    fn activate_scoped_with_face(
        &self, ui: &Ui, id: Id, hit: &Hit, row: Rect, control: Option<Rect>,
        clip: Rect, scope: Option<Id>, pointer_face: Option<Rect>,
    ) -> W21BodyActivation {
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        if !self.native {
            if clicked && pointer_face.is_some_and(|face| {
                !clip.contains_rect(face)
                    || !ui.input(|input| input.pointer.interact_pos().is_some_and(|p| face.contains(p)))
            }) {
                return W21BodyActivation::None;
            }
            return if !hit.activated { W21BodyActivation::None }
                else if clicked { W21BodyActivation::Pointer } else { W21BodyActivation::Confirm };
        }
        let target = w21_body_target(row, control, clip);
        let visible = target.is_some_and(|rect| clip.contains_rect(rect));
        // Visit the pointer lease on press/down as well, not only on release.
        let pointer = self.pointer_scoped(ui, id, pointer_face.or(target).unwrap_or(Rect::NOTHING),
            hit.response.as_ref(), clicked && (pointer_face.is_some() || visible), clip, scope);
        if clicked {
            return if pointer { W21BodyActivation::Pointer } else { W21BodyActivation::None };
        }
        if !hit.activated {
            return W21BodyActivation::None;
        }
        let first = self.first_edge(ui.ctx());
        if self.active && first && !visible && let Some(target) = target {
            self.reveal.set(Some((id, target)));
        }
        if first && self.active && visible && !self.scrolling && self.direction.is_none()
            && !ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released())
        {
            W21BodyActivation::Confirm
        } else {
            W21BodyActivation::None
        }
    }

    /// Native ranges have no A/Select action or confirm cue. Consume the
    /// controller edge solely to reveal an offscreen real control; the
    /// range's separately scoped pointer/step handler owns adjustments.
    pub(super) fn reveal_range(&self, ui: &Ui, id: Id, hit: &Hit, row: Rect, track: Rect) {
        if !self.native || !hit.activated
            || ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released()) {
            return;
        }
        if self.first_edge(ui.ctx()) && self.active && !self.visible(row, Some(track)) {
            self.reveal(id, row, Some(track));
        }
    }

    pub(super) fn step(&self, ui: &Ui, id: Id, hit: &Hit, row: Rect, control: Option<Rect>, delta: Option<i32>) -> Option<i32> {
        let delta = delta?;
        if !self.native { return Some(delta); }
        let visible = w21_body_visible(row, control, self.clip);
        if !hit.focused || !self.first_edge(ui.ctx()) { return None; }
        if self.active && !visible {
            self.reveal(id, row, control);
        }
        (self.active && visible && !self.scrolling
            && !ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released()))
            .then_some(delta)
    }

    // Storage pills always require the entire target, not a partial
    // control or stale scrolled rectangle. Return the actual consumed
    // reveal edge so the host can reserve that exact logical destination.
    pub(super) fn storage_tab_step(&self, ui: &Ui, id: Id, hit: &Hit, row: Rect, clip: Rect)
        -> W21StorageTabStep
    {
        use W21StorageTabStep as Step;
        if !self.native { return Step::Select; }
        if !self.active || !hit.focused || !ui.is_enabled() || !ui.is_visible()
            || ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released())
            || !self.first_edge(ui.ctx()) {
            return Step::Blocked;
        }
        let clip = clip.intersect(self.clip).intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        let Some(target) = w21_body_target(row, None, clip) else { return Step::Blocked; };
        if !clip.contains_rect(target) {
            if target.left() >= clip.left() && target.right() <= clip.right() {
                self.reveal.set(Some((id,target)));
                return Step::Reveal;
            }
            return Step::Blocked;
        }
        if self.scrolling { Step::Blocked } else { Step::Select }
    }

    pub(super) fn retire_storage_tab_pointer(ctx: &egui::Context, ids: &[Id]) {
        let key = Id::unique(("w21-settings-body-pointer", ctx.viewport_id()));
        ctx.data_mut(|d| {
            if d.get_temp::<W21BodyPointer>(key).is_some_and(|lease| ids.contains(&lease.id)) {
                d.remove::<W21BodyPointer>(key);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn charge_threshold_step(
        &self,
        ui: &Ui,
        id: Id,
        hit: &Hit,
        (row, controls): (Rect, Rect),
        pending: Option<i32>,
        arrow_taps: (bool, bool),
        at_limits: (bool, bool),
    ) -> Option<i32> {
        // A/Enter is reveal-only. Pointer adjustment is exclusively the
        // existing same-hit arrow release; directional input must be current.
        self.reveal_range(ui, id, hit, row, controls);
        let pending = self.step(ui, id, hit, row, Some(controls), pending);
        recording_slider_input_delta(self.direction, pending, arrow_taps, at_limits)
    }

    fn charge_threshold_arrow(&self, ui: &Ui, id: Id, rect: Rect,
        response: Option<&egui::Response>, clicked: bool, scope: Option<Id>) -> bool
    {
        // Still visit a retired same-ID contact to invalidate it. Scope loss
        // must not become a new unscoped release on a replacement power row.
        self.pointer_scoped(ui, id, if scope.is_some() { rect } else { Rect::NOTHING },
            response, clicked && scope.is_some(), self.clip, scope)
    }

    pub(super) fn pointer(
        &self, ui: &Ui, id: Id, rect: Rect, response: Option<&egui::Response>, clicked: bool,
    ) -> bool {
        self.pointer_scoped(ui, id, rect, response, clicked, self.clip, None)
    }

    fn pointer_scoped(&self, ui: &Ui, id: Id, rect: Rect, response: Option<&egui::Response>,
        clicked: bool, clip: Rect, scope: Option<Id>) -> bool
    {
        if !self.native { return clicked; }
        let (pos, pressed, down, released) = ui.input(|i| (
            i.pointer.interact_pos(), i.pointer.primary_pressed(),
            i.pointer.primary_down(), i.pointer.primary_released(),
        ));
        if !(pressed || down || released) { return false; }
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let key = Id::unique(("w21-settings-body-pointer", ctx.viewport_id()));
        let inside = self.active && !self.scrolling && rect.is_positive()
            && clip.contains_rect(rect) && pos.is_some_and(|pos| rect.contains(pos));
        let allow_press = inside && response.is_some_and(|r| r.contains_pointer());
        let accepted = ctx.data_mut(|d| {
            let mut lease = d.get_temp::<W21BodyPointer>(key);
            if pressed && allow_press && lease.is_none_or(|old| old.frame != frame || old.id == id) {
                lease = Some(W21BodyPointer { id, rect, frame, scope });
            }
            let mut commit = false;
            if let Some(old) = lease.filter(|old| old.id == id) {
                let valid = inside && old.rect == rect && old.scope == scope
                    && frame.wrapping_sub(old.frame) <= 1;
                if !valid || released || !down {
                    lease = None;
                    commit = valid && released && clicked;
                } else {
                    lease = Some(W21BodyPointer { frame, ..old });
                }
            }
            if let Some(lease) = lease { d.insert_temp(key, lease); }
            else { d.remove::<W21BodyPointer>(key); }
            commit
        });
        accepted && self.first_edge(ctx)
    }

    pub(super) fn confirm(&self, ctx: &egui::Context, activation: W21BodyActivation) {
        if !self.native { return; }
        match activation {
            W21BodyActivation::Confirm => {
                // data_mut holds the Context write lock. Resolve the real
                // viewport/pass before entering it; reading Context here
                // would deadlock the accepted A path on the same lock.
                let stamp = (ctx.viewport_id(), ctx.cumulative_pass_nr());
                ctx.data_mut(|d| d.insert_temp(Id::unique("w21-settings-body-confirm"), stamp));
            }
            W21BodyActivation::Pointer => {
                use crate::bigpicture::nav_sound;
                if let Some(policy) = ctx.data(|d| d.get_temp::<nav_sound::PlaybackPolicy>(
                    Id::unique("aurora_nav_sound_policy"))) {
                    nav_sound::play_with_policy(nav_sound::Cue::Confirm, policy);
                }
            }
            W21BodyActivation::None => {}
        }
    }
}


// Exact option identity includes the provider's current owner/session/visit
// key. A changed catalogue cannot receive an older pointer's release.
#[allow(clippy::too_many_arguments)]
fn download_region_activation(body:&W21BodyInput,ui:&Ui,id:Id,hit:&Hit,row:Rect,selector:Rect,
    visit:u64,menu:Option<&ChoiceOptions>) -> W21BodyActivation {
    if !download_region_has_choice(menu) || !download_region_recovery_ready(ui.ctx()) {
        return W21BodyActivation::None;
    }
    let scope=menu.map(|menu|Id::new(("download-region-source",visit,&menu.entries,menu.selected)));
    body.activate_scoped(ui,id,hit,row,Some(selector),body.clip,scope)
}

// The recording header is painted through this exact additional row/UI clip.
// Keep every other shared body activation and its original geometry unchanged.
fn recording_radio_activation(body: &W21BodyInput, ui: &Ui, id: Id, hit: &Hit,
    row: Rect, target: Rect, paint_clip: Rect) -> W21BodyActivation {
    let local = W21BodyInput { native: body.native, active: body.active,
        scrolling: body.scrolling, direction: body.direction,
        clip: body.clip.intersect(paint_clip).intersect(ui.clip_rect()),
        reveal: std::cell::Cell::new(None) };
    let activation = local.activate(ui, id, hit, row, Some(target));
    if let Some(reveal) = local.reveal.get() {
        body.reveal.set(Some(reveal));
    }
    activation
}

fn controller_preview_chips(band: Rect, unit: f32) -> [Rect; 2] {
    let chip_w = (band.width() * 0.42).min(334.0 * unit);
    [0, 1].map(|i| {
        let start = band.center().x + (i as f32 - 1.0) * (chip_w + 10.0 * unit) + 5.0 * unit;
        Rect::from_min_size(pos2(start, band.top() + 6.0 * unit),
            vec2(chip_w, band.height() - 12.0 * unit))
    })
}

#[derive(Clone, Copy)]
struct PreviewTileLease {
    tile: usize,
    rect: Rect,
    clip: Rect,
    scale: f32,
    selected: usize,
}

#[derive(Clone, Copy, Default)]
struct PreviewTilePointer {
    frame: Option<u64>,
    visit: Option<u64>,
    lease: Option<PreviewTileLease>,
}

impl PreviewTilePointer {
    fn advance(&mut self, frame: u64, chips: [Rect; 2], clip: Rect, scale: f32,
        selected: usize, active: bool, press_on_row: bool, clicked: bool,
        down: bool, pos: Option<egui::Pos2>, events: &[egui::Event]) -> Option<usize> {
        let tile_at = |p| chips.iter().position(|chip|
            chip.is_positive() && clip.contains_rect(*chip) && chip.contains(p));
        let current = |lease: PreviewTileLease| active && lease.scale == scale
            && lease.selected == selected && chips[lease.tile] == lease.rect
            && lease.clip == clip && clip.contains_rect(lease.rect);
        if self.lease.is_some_and(|lease| !current(lease)) {
            self.lease = None;
        }
        // Repeated egui passes see the same raw event batch. Never create a
        // fresh lease from a previously rejected or already consumed down.
        if self.frame == Some(frame) { return None; }
        if self.frame.replace(frame).is_none_or(|old| frame.wrapping_sub(old) != 1) {
            self.lease = None;
        }
        if !active {
            self.lease = None;
            return None;
        }
        let edges = |pressed| events.iter().filter(|event| matches!(event,
            egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: p, .. }
                if *p == pressed)).count();
        if edges(true) > 1 || edges(false) > 1 {
            self.lease = None;
            return None;
        }
        let mut accepted = None;
        for event in events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    if *pressed {
                        // The exact raw down, not interact_pos (which may
                        // already be the later up in this same event batch).
                        self.lease = tile_at(*pos).filter(|_| press_on_row).map(|tile|
                            PreviewTileLease { tile, rect: chips[tile], clip, scale, selected });
                    } else {
                        accepted = self.lease.take().filter(|lease|
                            clicked && current(*lease) && tile_at(*pos) == Some(lease.tile))
                            .map(|lease| lease.tile);
                    }
                }
                egui::Event::PointerMoved(pos) => {
                    if self.lease.is_some_and(|lease| tile_at(*pos) != Some(lease.tile)) {
                        self.lease = None;
                    }
                }
                egui::Event::PointerGone | egui::Event::WindowFocused(false) => {
                    self.lease = None;
                    accepted = None;
                }
                _ => {}
            }
        }
        if !down || self.lease.is_some_and(|lease| pos.is_none_or(|p| tile_at(p) != Some(lease.tile))) {
            self.lease = None;
        }
        accepted
    }
}

// One logical controller focus item, two actual pointer faces. Do not arm
// the shared whole-row activation lease for this preview-only split control.
fn controller_preview_pointer(body: &W21BodyInput, ui: &Ui, id: Id, visit: u64,
    hit: &Hit, band: Rect, chips: [Rect; 2], clip: Rect, scale: f32,
    selected: usize, enabled: bool) -> Option<usize> {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let key = Id::unique(("w52-controller-preview-pointer", ctx.viewport_id(), id));
    let (down, pos, events) = ui.input(|i| (i.pointer.primary_down(),
        i.pointer.interact_pos(), i.events.iter().filter(|event| matches!(event,
            egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }
            | egui::Event::PointerMoved(_) | egui::Event::PointerGone | egui::Event::WindowFocused(false)))
            .cloned().collect::<Vec<_>>()));
    let clip = body.clip.intersect(clip).intersect(ui.clip_rect());
    let response = hit.response.as_ref();
    let active = enabled && body.active && !body.scrolling && ui.is_enabled()
        && response.is_some() && body.visible(band, None);
    let press_on_row = response.is_some_and(|r| r.contains_pointer());
    let clicked = response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let picked = ctx.data_mut(|data| {
        let mut state = data.get_temp::<PreviewTilePointer>(key).unwrap_or_default();
        // Retire the old visit without accumulating one temp object per visit.
        // Keep its frame stamp so a reused pass cannot replay the old down.
        if state.visit.replace(visit).is_some_and(|old| old != visit) {
            state.lease = None;
        }
        let picked = state.advance(frame, chips, clip, scale, selected, active, press_on_row,
            clicked, down, pos, &events);
        data.insert_temp(key, state);
        picked
    });
    picked.filter(|_| !body.native || body.first_edge(ctx))
}

#[cfg(test)]
mod w21_settings_body_tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(w, h))
    }

    fn input(clip: Rect, scrolling: bool, direction: Option<Dir>) -> W21BodyInput {
        W21BodyInput { native: true, active: true, scrolling, direction, clip, reveal: std::cell::Cell::new(None) }
    }

    fn confirm_hit() -> Hit {
        Hit { focused: true, activated: true, glow: 1.0, response: None }
    }

    #[test]
    fn w52_download_region_empty_readback_never_opens_and_manual_can_return_to_automatic() {
        use crate::builtin::downloads::RegionProbeStatus;
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let id=download_region_row_id();
        let other=Id::unique(("bp-set-row",DOWNLOADS,"dl-speed"));
        let clip=r(0.,0.,400.,200.);
        let row=r(20.,20.,360.,60.);
        let selector=r(220.,30.,140.,40.);
        let empty=ChoiceOptions{entries:vec![],selected:None,denied:None};
        let auto=ChoiceOptions{entries:vec![("session-17:3:auto".into(),"Automatic".into())],selected:None,denied:None};
        let measured=ChoiceOptions{entries:vec![("session-17:3:auto".into(),"Automatic".into()),
            ("session-17:3:41".into(),"Measured region".into())],selected:Some(0),denied:None};
        assert!(!download_region_has_choice(None));
        assert!(!download_region_has_choice(Some(&empty)));
        assert!(!download_region_has_choice(Some(&ChoiceOptions{selected:Some(0),..auto.clone()})));
        assert!(download_region_has_choice(Some(&auto)));
        assert!(download_region_has_choice(Some(&measured)));

        let mut picker=ListedDropdown::default();
        for status in [RegionProbeStatus::AwaitingReceipt,RegionProbeStatus::Empty,RegionProbeStatus::Offline] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
                let body=input(clip,false,None);
                assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&empty)));
                assert!(!picker.is_open() && picker.fresh.is_none());
                assert!(download_region_activation(&body,ui,id,&confirm_hit(),row,selector,3,Some(&empty))
                    == W21BodyActivation::None);
                assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&measured)),
                    "a receipt in the same retired frame cannot replay A");
                // Exact region-only branch must not affect other empty
                // selector shapes or battery policy.
                assert!(download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,other,Some(&empty)));
                assert!(download_region_route_ready(&mut picker,ui.ctx(),DISPLAY,id,Some(&empty)));
                paint_settings_dropdown_box_impl(ui.painter(),selector,status.label(),false,1.0,false,None,true);
                assert!(ui.ctx().data(|d|d.get_temp::<(egui::ViewportId,u64)>(
                    Id::unique("w21-settings-body-confirm"))).is_none());
            });
            textures.finish(&mut out);
        }
        // A fresh current provider's sole *unselected* automatic choice is
        // valid for saved manual, and measured alternatives are valid too.
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            let body=input(clip,false,None);
            assert!(download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&auto)));
            let activation=download_region_activation(&body,ui,id,&confirm_hit(),row,selector,3,Some(&auto));
            assert!(activation==W21BodyActivation::Confirm);
            let step=StepAct{menu:Some(auto.clone()),run:Box::new(|_,_,_,_|panic!("synthetic callback must not run"))};
            let origin=ListedChoiceOrigin{section:DOWNLOADS,row:id,title:"Download region".into(),
                value:"Stored manual".into(),options:auto.clone()};
            picker.route_row(ui.ctx(),origin,step,true);
            assert!(picker.is_open() && picker.fresh.is_some());
        });
        textures.finish(&mut out);
        // Revocation while the old specific picker is open closes it before
        // a second pass or an old A can reach the prior immutable options.
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&empty)));
            assert!(!picker.is_open() && picker.fresh.is_none() && picker.closed_this_frame(ui.ctx()));
            assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&measured)));
            assert!(picker.draw(ui,clip,1.,&SettingsDropdownFrame{confirm:true,..Default::default()},None).is_none());
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            assert!(download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&measured)));
            let step=StepAct{menu:Some(measured.clone()),run:Box::new(|_,_,_,_|panic!("synthetic callback"))};
            picker.route_row(ui.ctx(),ListedChoiceOrigin{section:DOWNLOADS,row:other,title:"Other row".into(),
                value:"Automatic".into(),options:measured.clone()},step,true);
            assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,Some(&empty)));
            assert!(picker.is_open() && picker.fresh.is_some(),"unrelated picker must remain live");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_download_region_open_menu_keeps_presented_keys_and_focus_during_same_request_sort() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = download_region_row_id();
        let clip = r(0.,0.,400.,200.);
        let origin = |request: u64, cells: &[&str], selected| ListedChoiceOrigin {
            section: DOWNLOADS, row: id, title: "Download region".into(), value: "Automatic".into(),
            options: ChoiceOptions {
                denied: None,
                entries: cells.iter().map(|cell| (format!("1:region-request:{request}:{cell}"), cell.to_string())).collect(),
                selected,
            },
        };
        let first = origin(7, &["auto", "41"], Some(0));
        let sorted = origin(7, &["auto", "42", "41"], Some(0));
        assert_eq!(download_region_remap(&first, &sorted), Some(vec![0, 2]));
        assert!(download_region_remap(&first, &origin(8, &["auto", "42", "41"], Some(0))).is_none());
        assert!(download_region_remap(&first, &origin(7, &["auto", "42"], Some(0))).is_none());
        assert!(download_region_remap(&first, &origin(7, &["auto", "41", "41"], Some(0))).is_none());
        assert!(download_region_remap(&first, &origin(7, &["auto", "41"], Some(1))).is_none());
        let mut mixed = sorted.clone();
        mixed.options.entries[1].0 = "2:region-request:7:42".into();
        assert!(download_region_remap(&first, &mixed).is_none());
        let mut picker = ListedDropdown::default();
        let step = |o: &ListedChoiceOrigin| StepAct { menu: Some(o.options.clone()), run: Box::new(|_,_,_,_| panic!("no real write")) };
        let focus = Id::new("region-41-fixture");
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            picker.route_row(ui.ctx(), first.clone(), step(&first), true);
            picker.focus.current = Some(focus);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            picker.route_row(ui.ctx(), sorted.clone(), step(&sorted), false);
            assert_eq!(picker.opened.as_ref().map(|(o,_)| o), Some(&first));
            assert_eq!(picker.focus.current, Some(focus));
            assert_eq!(picker.fresh.as_ref().and_then(|(_,step)| step.menu.as_ref()), Some(&first.options));
            assert_eq!(download_region_remap(&first, &sorted).unwrap()[1], 2);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            let replaced = origin(8, &["auto", "41"], Some(0));
            picker.route_row(ui.ctx(), replaced.clone(), step(&replaced), false);
            assert!(picker.fresh.is_none(), "new request cannot revive previous gesture");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m35g_region_homonym_remap_rejects_unproven_badges_scope_and_value_changes() {
        let id=download_region_row_id();
        let origin=|request:u64,rows:&[(&str,&str)],selected:usize,value:&str|ListedChoiceOrigin{
            section:DOWNLOADS,row:id,title:"Download region".into(),value:value.into(),
            options:ChoiceOptions{entries:rows.iter().map(|(key,label)|
                (format!("1:region-request:{request}:{key}"),label.to_string())).collect(),
                selected:Some(selected),denied:None},
        };
        let first=origin(7,&[("auto","Automatic"),("41","Same")],1,"Same");
        let final_rows=[("auto","Automatic"),("42","[42] Same"),("41","[41] Same")];
        let final_origin=origin(7,&final_rows,2,"[41] Same");
        let badges=std::collections::BTreeMap::from([
            ("1:region-request:7:41".to_owned(),"Same".to_owned()),
            ("1:region-request:7:42".to_owned(),"Same".to_owned()),
        ]);
        assert!(download_region_homonym_remap(&first,&final_origin,&std::collections::BTreeMap::new()).is_none());
        assert!(download_region_remap(&first,&final_origin).is_none());
        assert_eq!(download_region_homonym_remap(&first,&final_origin,&badges),Some(vec![0,2]));
        assert!(download_region_homonym_remap(&first,&origin(8,&final_rows,2,"[41] Same"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&final_rows,1,"[42] Same"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&final_rows,2,"Different"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&[("auto","Automatic"),("41","[41] Same")],1,"[41] Same"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&[("auto","Automatic"),("42","[42] Other"),("41","[41] Same")],2,"[41] Same"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&[("auto","Automatic"),("42","[42] Same"),("41","[41] Other")],2,"[41] Other"),&badges).is_none());
        assert!(download_region_homonym_remap(&first,&origin(7,&[("auto","Automatic"),("42","[42] Same")],1,"[42] Same"),&badges).is_none());
        let mut invalid=final_origin.clone();invalid.options.entries[1].0="2:region-request:7:42".into();
        assert!(download_region_homonym_remap(&first,&invalid,&badges).is_none());
        let mut invalid=final_origin.clone();invalid.options.entries.push(invalid.options.entries[2].clone());
        assert!(download_region_homonym_remap(&first,&invalid,&badges).is_none());
        let mut invalid=final_origin.clone();invalid.title="Changed locale".into();
        assert!(download_region_homonym_remap(&first,&invalid,&badges).is_none());
    }

    #[test]
    fn w52_download_region_pointer_release_cannot_cross_empty_or_replaced_receipt() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let id=download_region_row_id();
        let clip=r(0.,0.,400.,200.);
        let row=r(20.,20.,360.,60.);
        let selector=r(220.,30.,140.,40.);
        let point=selector.center();
        let event=|pressed|egui::Event::PointerButton{pos:point,pressed,
            button:egui::PointerButton::Primary,modifiers:egui::Modifiers::NONE};
        let menu=|epoch|ChoiceOptions{entries:vec![(format!("session-{epoch}:auto"),"Automatic".into()),
            (format!("session-{epoch}:41"),"Measured".into())],selected:Some(0),denied:None};
        let mut focus=Focus::default();
        focus.current=Some(id);
        let mut picker=ListedDropdown::default();
        let mut accepted=Vec::new();
        // Live down, invalid while held, old release on the fresh receipt;
        // then the fresh independent click. A second transition remains
        // ready but changes the provider option scope between down/up.
        for (events,ready,epoch) in [
            (vec![],true,3),
            (vec![egui::Event::PointerMoved(point),event(true)],true,3),
            (vec![],false,3),
            (vec![event(false)],true,3),
            (vec![],true,3),
            (vec![event(true)],true,3),
            (vec![event(false)],true,3),
            (vec![event(true)],true,3),
            (vec![event(false)],true,4),
        ] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),events,..Default::default()},|ui|{
                let body=input(clip,false,None);
                let menu=menu(epoch);
                focus.begin(ui,None,false);
                if !ready {
                    assert!(!download_region_route_ready(&mut picker,ui.ctx(),DOWNLOADS,id,
                        Some(&ChoiceOptions{entries:vec![],selected:None,denied:None})));
                    let lease_key=Id::unique(("w21-settings-body-pointer",ui.ctx().viewport_id()));
                    assert!(ui.ctx().data(|d|d.get_temp::<W21BodyPointer>(lease_key)).is_none());
                    accepted.push(false);
                } else if download_region_recovery_ready(ui.ctx()) {
                    let hit=body.focus_item(&mut focus,ui,id,row,clip);
                    accepted.push(download_region_activation(&body,ui,id,&hit,row,selector,epoch,Some(&menu))
                        == W21BodyActivation::Pointer);
                } else {
                    // Production also withholds hit/focus registration for
                    // this fenced recovery pass.
                    accepted.push(false);
                }
                focus.end(&[id],id);
            });
            textures.finish(&mut out);
        }
        assert_eq!(accepted,[false,false,false,false,false,false,true,false,false]);
    }

    #[test]
    fn w52_recording_oversized_header_contains_radio_and_first_wrapped_title_and_reveals_first() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut checked = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for width in [175.0, 280.0] {
                    let clip = r(0., 0., width, 90.);
                    let card_text = layout_recording_radio_text(ui.painter(),
                        ("An unusually long localized recording title",
                         "An extended description with multiple lines for the background recording mode.",
                         Some("An extended retention note whose extra height must not turn the text into a tiny radio-only target.")),
                        None, (&egui::FontId::proportional(18.*scale), &egui::FontId::proportional(16.*scale)),
                        width, scale);
                    let card = r(0., 0., width, card_text.height);
                    let first = card_text.title.rows.first().map_or(0.0,
                        |row| row.size.y.max(row.visuals.mesh_bounds.bottom()));
                    let header = recording_radio_header_target(card, clip, scale, first);
                    let radio = r(14.*scale, 14.*scale, 20.*scale, 20.*scale);
                    let title = r(52.*scale, 14.*scale, (width-66.*scale).max(1.), first);
                    let aligned = clip.translate(vec2(0., header.top()));
                    checked.push((card, header, radio, title, aligned));
                }
            }
        });
        textures.finish(&mut out);
        for (card, header, radio, title, aligned) in checked {
            assert!(card.height() > aligned.height());
            assert!(card.contains_rect(header) && header.contains_rect(radio)
                && header.contains_rect(title));
            assert!(header.height() >= paint::MIN_HIT_TARGET_PX && header.height() < card.height());
            assert!(w21_body_visible(card, Some(header), aligned));
            assert!(!w21_body_visible(card, Some(header), aligned.translate(vec2(0., 1.))));
            let short = r(0., aligned.top(), aligned.width(), 60.);
            assert_eq!(w21_body_target(short, Some(header), aligned), Some(short));
        }
        let id = Id::new("oversized-recording-fixture");
        let clip = r(0., 0., 200., 90.);
        let card = r(0., -40., 200., 400.);
        let target = recording_radio_header_target(card, clip, 1.5, 28.);
        let shift = vec2(0., -target.top());
        let visible_card = card.translate(shift);
        let visible_target = target.translate(shift);
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(clip, false, None);
            let first = body.activate(ui, id, &confirm_hit(), card, Some(target));
            let reveal = body.reveal.get();
            let repeated = body.activate(ui, id, &confirm_hit(), visible_card, Some(visible_target));
            result = Some((first, reveal, repeated));
        });
        textures.finish(&mut out);
        let (first, reveal, repeated) = result.unwrap();
        assert!(first == W21BodyActivation::None && repeated == W21BodyActivation::None);
        assert_eq!(reveal, Some((id,target)));
        let mut activated = W21BodyActivation::None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            activated = input(clip, false, None).activate(ui, id, &confirm_hit(), visible_card, Some(visible_target));
        });
        textures.finish(&mut out);
        assert!(activated == W21BodyActivation::Confirm);
    }

    #[test]
    fn w52_recording_header_old_scroll_release_cannot_activate_and_fresh_tap_can() {
        let clip = r(0., 0., 240., 150.);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut geometry = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (title,description,retention)=recording_radio_text(recording::RecordingMode::Manual,45);
            let card=layout_recording_radio_text(ui.painter(),(title,description,retention.as_deref()),
                recording_radio_manual_hint(recording::RecordingMode::Manual,true),
                (&egui::FontId::proportional(18.*1.25),&egui::FontId::proportional(16.*1.25)),240.,1.25);
            geometry=Some((card.height,card.title.rows.first().map_or(0.,
                |row|row.size.y.max(row.visuals.mesh_bounds.bottom()))));
        });
        textures.finish(&mut out);
        let (height,first_line)=geometry.unwrap();
        assert!(height>clip.height(), "actual manual card needs header reveal");
        let first = r(0., 25., 240., height);
        let second = first.translate(vec2(0., 8.));
        let header_a = recording_radio_header_target(first, clip, 1.25, first_line);
        let header_b = recording_radio_header_target(second, clip, 1.25, first_line);
        let pos = header_a.intersect(header_b).center();
        assert!(header_a.contains(pos) && header_b.contains(pos) && header_a != header_b);
        let button = |pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let id = Id::new("overheight-radio-title");
        let mut focus = Focus::default();
        let mut observed = Vec::new();
        for (row, header, events) in [
            (first,header_a,vec![egui::Event::PointerMoved(pos)]),
            (first,header_a,vec![button(true)]),
            (second,header_b,vec![]),
            (second,header_b,vec![button(false)]),
            (second,header_b,vec![]),
            (second,header_b,vec![button(true)]),
            (second,header_b,vec![button(false)]),
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(clip), events, ..Default::default() },
                |ui| {
                    let body = input(clip, false, None);
                    focus.begin(ui,None,false);
                    let hit = body.focus_item(&mut focus,ui,id,row,clip);
                    observed.push(recording_radio_activation(&body,ui,id,&hit,row,header,clip)
                        == W21BodyActivation::Pointer);
                    focus.end(&[id],id);
                });
            textures.finish(&mut out);
        }
        assert_eq!(observed, [false,false,false,false,false,false,true]);
    }

    #[test]
    fn w52_controller_preview_requires_same_tile_raw_down_up_and_current_geometry() {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let band = r(0., 20., 400., 74.*scale);
            let chips = controller_preview_chips(band, scale);
            let clip = r(0., 0., 400., 200.);
            let a = pos2(chips[0].right()-0.5, chips[0].center().y);
            let b = pos2(chips[1].left()+0.5, chips[1].center().y);
            let gap = pos2(chips[1].left()-0.5, chips[1].center().y);
            let press = |state: &mut PreviewTilePointer, p| state.advance(1, chips, clip, scale,
                0, true, true, false, true, Some(p), &[button(p,true)]);
            let release = |state: &mut PreviewTilePointer, p| state.advance(2, chips, clip, scale,
                0, true, true, true, false, Some(p), &[button(p,false)]);
            for (start, end, expected) in [(gap,b,None), (a,b,None), (a,a,Some(0)), (b,b,Some(1))] {
                let mut state = PreviewTilePointer::default();
                assert_eq!(press(&mut state,start), None);
                assert_eq!(release(&mut state,end), expected);
                assert_eq!(release(&mut state,end), None, "same raw release is not twice");
            }
            // The actual two-event batch must use the raw initial press,
            // not the final pointer position after a subpixel movement.
            let mut state = PreviewTilePointer::default();
            assert_eq!(state.advance(1,chips,clip,scale,0,true,true,true,false,Some(b),
                &[button(gap,true),button(b,false)]), None);
            assert_eq!(state.advance(1,chips,clip,scale,0,true,true,true,false,Some(b),
                &[button(b,true),button(b,false)]), None, "repeated pass cannot invent a new down");
            assert_eq!(state.advance(2,chips,clip,scale,0,true,true,true,false,Some(b),
                &[button(b,true),button(b,false)]), Some(1));
            for (next, next_scale, next_selected, active) in [
                (chips.map(|tile| tile.translate(vec2(0.,1.))),scale,0,true),
                (chips,scale+0.01,0,true), (chips,scale,1,true), (chips,scale,0,false),
            ] {
                let mut state = PreviewTilePointer::default();
                assert_eq!(press(&mut state,b), None);
                assert_eq!(state.advance(2,next,clip,next_scale,next_selected,active,true,true,false,
                    Some(b), &[button(b,false)]), None);
            }
            let mut state = PreviewTilePointer::default();
            assert_eq!(press(&mut state,a),None);
            assert_eq!(state.advance(2,chips,clip,scale,0,true,true,true,false,Some(a),
                &[egui::Event::PointerMoved(gap),egui::Event::PointerMoved(a),button(a,false)]),None);
            let mut state = PreviewTilePointer::default();
            assert_eq!(press(&mut state,b),None);
            assert_eq!(state.advance(2,chips,clip.translate(vec2(0.,1.)),scale,0,true,true,true,false,
                Some(b), &[button(b,false)]), None, "old clip receipt cannot select");
        }
    }

    #[test]
    fn ordinary_rows_require_full_clip_at_all_settings_scales() {
        for s in [1.0, 1.30, 1.50, 1.42, 1.90] {
            let clip = r(0., 0., 240.*s, 100.*s);
            let row = r(0., -10.*s, 240.*s, 40.*s);
            let button = r(180.*s, 3.*s, 58.*s, 18.*s);
            assert!(!w21_body_visible(row, Some(button), clip), "partially clipped at {s}");
            assert!(w21_body_visible(row.translate(vec2(0., 10.*s)), None, clip));
            assert!(!w21_body_visible(r(0., -50.*s, 240.*s, 40.*s), None, clip));
        }
    }

    #[test]
    fn oversized_rows_need_the_real_whole_control_not_visible_label() {
        let clip = r(0., 0., 160., 68.);
        let row = r(0., -104., 160., 230.);
        let control = r(100., 13., 56., 22.);
        assert!(!w21_body_visible(row, None, clip));
        assert!(w21_body_visible(row, Some(control), clip));
        assert!(!w21_body_visible(row, Some(control.translate(vec2(0., 42.))), clip));
        assert!(!w21_body_visible(row, Some(r(150., 13., 40., 22.)), clip));
        assert!(!w21_body_visible(row, Some(control), Rect::NOTHING));
    }

    #[test]
    fn hidden_a_reveals_without_cue_and_cannot_replay_in_the_same_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = Id::new("anonymous-audio-toggle");
        let cue = Id::unique("w21-settings-body-confirm");
        let clip = r(0., 0., 200., 120.);
        let hidden = r(0., 135., 200., 32.);
        let visible = r(0., 35., 200., 32.);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let old = input(clip, false, None);
            old.confirm(ui.ctx(), old.activate(ui, id, &confirm_hit(), hidden, None));
            assert_eq!(old.reveal.get(), Some((id, hidden)));
            old.confirm(ui.ctx(), old.activate(ui, id, &confirm_hit(), visible, None));
            assert!(ui.ctx().data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let new = input(clip, false, None);
            let expected = (ui.ctx().viewport_id(), ui.ctx().cumulative_pass_nr());
            new.confirm(ui.ctx(), new.activate(ui, id, &confirm_hit(), visible, None));
            let observed = ui.ctx().data_mut(|d| d.remove_temp::<(egui::ViewportId, u64)>(cue));
            assert_eq!(observed, Some(expected));
            new.confirm(ui.ctx(), new.activate(ui, id, &confirm_hit(), visible, None));
            assert!(ui.ctx().data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w30_settings_confirm_records_current_pass_without_reentering_data_lock() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cue = Id::unique("w21-settings-body-confirm");
        let body = input(r(0., 0., 200., 120.), false, None);
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                let stamp = (ctx.viewport_id(), ctx.cumulative_pass_nr());
                body.confirm(ctx, W21BodyActivation::None);
                assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
                body.confirm(ctx, W21BodyActivation::Confirm);
                let actual = ctx.data_mut(|d| d.remove_temp::<(egui::ViewportId, u64)>(cue));
                assert_eq!(actual, Some(stamp));
                assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
                body.confirm(ctx, W21BodyActivation::Pointer);
                assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m35g_hotkey_card_disabled_release_requires_a_new_eligible_contact() {
        let clip = r(0., 0., 340., 240.);
        let row = r(20., 30., 300., 72.);
        let button = r(170., 45., 130., 42.);
        let id = Id::new(("bp-set-row", OVERLAY, "synthetic-hotkey"));
        let other = Id::new("same-label-other-hotkey");
        let source = id.with("first-owner-visit");
        let replacement = id.with("replacement-owner-visit");
        let point = button.center();
        let press = |pressed| egui::Event::PointerButton { pos: point,
            button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        // 0 stable click; 1 unavailable on down; 2 disabled while held;
        // 3 covered/unfocused; 4 same-key replacement; 5 scrolling;
        // 6 clipped target; 7 lost logical focus; 8 unpainted frame.
        for scenario in 0..=8 {
            let ctx = egui::Context::default();
            ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut hits = Vec::new();
            let mut tick = |events: Vec<egui::Event>, available: Option<Id>, active: bool,
                scrolling: bool, visible: Rect, focused: bool, paint: bool| {
                let mut accepted = W21BodyActivation::None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), focused: active,
                    events, ..Default::default() }, |ui| {
                    if !paint { return; }
                    let mut body = input(clip, scrolling, None);
                    body.active = active;
                    focus.begin(ui, None, false);
                    focus.current = Some(if focused { id } else { other });
                    let hit = body.focus_item(&mut focus, ui, id, row, visible);
                    accepted = body.activate_hotkey_card(ui, id, &hit, row, button, visible, available);
                    focus.end(&[id, other], id);
                });
                textures.finish(&mut out);
                hits.push(accepted == W21BodyActivation::Pointer);
            };
            tick(vec![egui::Event::PointerMoved(point)], Some(source), true, false, clip, true, true);
            tick(vec![press(true)], if scenario == 1 { None } else { Some(source) },
                true, false, clip, true, true);
            tick(Vec::new(), if matches!(scenario, 1 | 2) { None } else if scenario == 4 { Some(replacement) } else { Some(source) },
                scenario != 3, scenario == 5, if scenario == 6 { r(0., 0., 240., 240.) } else { clip },
                scenario != 7, scenario != 8);
            let restored = if scenario == 4 { replacement } else { source };
            tick(vec![press(false)], Some(restored), true, false, clip, true, true);
            // Warm current eligible presentation and use a completely fresh
            // contact. It opens once, never twice from the old release.
            tick(Vec::new(), Some(restored), true, false, clip, true, true);
            tick(vec![press(true)], Some(restored), true, false, clip, true, true);
            tick(vec![press(false)], Some(restored), true, false, clip, true, true);
            tick(Vec::new(), Some(restored), true, false, clip, true, true);
            assert_eq!(hits, [false, false, false, scenario == 0, false, false, true, false],
                "hotkey contact scenario {scenario}");
        }
    }

    #[test]
    fn m35g_hotkey_card_confirm_requires_current_focused_presentation() {
        let ctx = egui::Context::default();
        ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = r(0., 0., 340., 240.);
        let row = r(20., 30., 300., 72.);
        let button = r(170., 45., 130., 42.);
        let id = Id::new(("bp-set-row", OVERLAY, "synthetic-hotkey-confirm"));
        let source = id.with("same-owner-visit");
        // A/Enter are already normalized to Hit::activated in Settings.
        // A denied edge or held old presentation must not activate a new card.
        for (available, focused, confirm, expected) in [
            (false, true, true, false),
            (true, true, true, false),
            (true, true, true, false), // old held/repeated A/Enter must not rearm
            (true, true, false, false),
            (true, true, true, true),
            (true, false, true, false),
            (true, true, true, false),
            (true, true, false, false),
            (true, true, true, true),
        ] {
            let mut accepted = false;
            let mut repeated = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), focused: true,
                ..Default::default() }, |ui| {
                let body = input(clip, false, None);
                let hit = Hit { focused, activated: confirm, glow: 0.0, response: None };
                let scope = available.then_some(source);
                accepted = body.activate_hotkey_card(ui, id, &hit, row, button, clip, scope) == W21BodyActivation::Confirm;
                if accepted {
                    // A repeated pass/contact in the same frame is not a
                    // second route to an editor. No real effect is invoked.
                    repeated = body.activate_hotkey_card(ui, id, &hit, row, button, clip, scope) != W21BodyActivation::None;
                }
            });
            textures.finish(&mut out);
            assert_eq!(accepted, expected);
            assert!(!repeated);
        }
    }

    #[test]
    fn m5_05_settings_pointer_releases_once_without_fabricating_playback_policy() {
        use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};

        let policy = PlaybackPolicy {
            ui_nav_sounds: true,
            do_not_disturb: false,
            system_muted: false,
            volume_percent: Some(60),
        };
        let key = Id::unique("aurora_nav_sound_policy");
        let id = Id::unique("m5-05-settings-pointer-confirm");
        let clip = r(0., 0., 240., 160.);
        let row = r(40., 35., 120., 36.);
        let button = |pressed| egui::Event::PointerButton {
            pos: row.center(), button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };
        for prior in [Some(policy), None] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let (_, cues) = nav_sound::record_test_cues(|| {
                for (events, expected) in [
                    (vec![egui::Event::PointerMoved(row.center())], false),
                    (vec![button(true)], false),
                    (vec![button(false)], true),
                ] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(clip), events, ..Default::default() },
                        |ui| {
                            let ctx = ui.ctx();
                            ctx.data_mut(|data| {
                                if let Some(prior) = prior { data.insert_temp(key, prior); }
                            });
                            let body = input(clip, false, None);
                            focus.begin(ui, None, false);
                            let hit = body.focus_item(&mut focus, ui, id, row, clip);
                            assert_eq!(ctx.data(|data| data.get_temp::<PlaybackPolicy>(key)), prior);
                            let response = hit.response.as_ref();
                            let clicked = response.is_some_and(|r| r.clicked());
                            let accepted = body.pointer(ui, id, row, response, clicked);
                            assert_eq!(accepted, expected);
                            if accepted {
                                body.confirm(ctx, W21BodyActivation::Pointer);
                                assert!(!body.pointer(ui, id, row, response, clicked));
                            }
                            focus.end(&[id], id);
                        },
                    );
                    textures.finish(&mut out);
                }
            });
            let expected = if prior.is_some() { &[Cue::Confirm][..] } else { &[][..] };
            assert_eq!(cues.as_slice(), expected);
        }
    }

    #[test]
    fn w30_audio_range_a_reveal_only_never_selects_or_cues_and_direction_is_separate() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = Id::new("synthetic-audio-range");
        let cue = Id::unique("w21-settings-body-confirm");
        let clip = r(0., 0., 200., 120.);
        let hidden = r(0., 110., 200., 35.);
        let hidden_track = r(40., 110., 160., 35.);
        let row = r(0., 20., 200., 35.);
        let track = r(40., 20., 160., 35.);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(clip, false, None);
            body.reveal_range(ui, id, &confirm_hit(), hidden, hidden_track);
            assert_eq!(body.reveal.get(), Some((id, hidden)));
            body.reveal_range(ui, id, &confirm_hit(), row, track);
            assert_eq!(body.step(ui, id, &confirm_hit(), row, Some(track), Some(1)), None,
                "reveal A cannot leak a same-frame adjustment");
            assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(clip, false, None);
            body.reveal_range(ui, id, &confirm_hit(), row, track);
            assert!(body.reveal.get().is_none());
            assert_eq!(body.step(ui, id, &confirm_hit(), row, Some(track), Some(-1)), None);
            assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(clip, false, Some(Dir::Right));
            assert_eq!(body.step(ui, id, &confirm_hit(), row, Some(track), Some(1)), Some(1));
            assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_charge_threshold_reveal_and_focus_never_emit_an_adjustment() {
        let id = Id::new("w52-charge-range");
        let cue = Id::unique("w21-settings-body-confirm");
        for s in [1.0, 1.42, 1.50] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let clip = r(0., 0., 320. * s, 80. * s);
            let row = r(0., 10. * s, 320. * s, 40. * s);
            let arrows = r(190. * s, 10. * s, 120. * s, 40. * s);
            let shift = vec2(0., 48. * s);
            let hidden = row.translate(shift);
            let clipped = arrows.translate(shift);
            let mut focus = confirm_hit();
            focus.activated = false;
            for (hit, target, controls, direction, pending, scrolling, expected, reveal) in [
                (&focus, row, arrows, None, None, false, None, None),
                (&confirm_hit(), row, arrows, None, None, false, None, None),
                (&confirm_hit(), hidden, clipped, None, None, false, None, Some((id, hidden))),
                (&confirm_hit(), row, arrows, Some(Dir::Right), Some(1), false, None, None),
                (&focus, row, arrows, Some(Dir::Right), Some(2), false, None, None),
                (&focus, hidden, clipped, Some(Dir::Right), Some(1), false, None, Some((id, hidden))),
                (&focus, row, arrows, Some(Dir::Left), Some(-1), true, None, None),
                (&focus, row, arrows, Some(Dir::Left), Some(-1), false, Some(-1), None),
                (&focus, row, arrows, Some(Dir::Right), Some(1), false, Some(1), None),
            ] {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let body = input(clip, scrolling, direction);
                    assert_eq!(body.charge_threshold_step(ui, id, hit, (target, controls), pending,
                        (false, false), (false, false)), expected);
                    assert_eq!(body.reveal.get(), reveal);
                    assert!(ctx.data(|d| d.get_temp::<(egui::ViewportId, u64)>(cue)).is_none());
                    if expected.is_some() {
                        assert_eq!(body.charge_threshold_step(ui, id, hit, (target, controls), pending,
                            (false, false), (false, false)), None, "no second step in the same frame");
                    }
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w52_charge_threshold_accepted_arrow_release_is_directional_and_stops_at_the_end() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = Id::new("w52-charge-arrow");
        let clip = r(0., 0., 320., 100.);
        let row = r(0., 10., 320., 44.);
        let (_, _, _, left, right) = choice_arrow_geometry(298.0, row.center().y, row.height(), 35.0, 1.0);
        let controls = left.union(right);
        let mut focus = confirm_hit();
        focus.activated = false;
        for (taps, limits, direction, expected) in [
            ((true, false), (false, false), None, Some(-1)),
            ((false, true), (false, false), None, Some(1)),
            ((true, false), (true, false), None, None),
            ((false, true), (false, true), None, None),
            ((true, false), (true, true), None, None),
            ((true, true), (false, false), None, None),
            ((true, false), (false, false), Some(Dir::Up), None),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let body = input(clip, false, direction);
                assert_eq!(body.charge_threshold_step(ui, id, &focus, (row, controls), None,
                    taps, limits), expected);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_m25g_charge_threshold_old_touch_cannot_step_replacement_or_unavailable_receipt() {
        let id = Id::new("charge-threshold-increment-fixture");
        let old = Id::new("old exact receipt");
        let fresh = Id::new("fresh exact receipt");
        let clip = r(0., 0., 320., 100.);
        let row = r(0., 10., 320., 44.);
        let (_, _, _, _left, arrow) = choice_arrow_geometry(298.0, row.center().y, row.height(), 35.0, 1.0);
        let point = arrow.center();
        let event = |pressed| egui::Event::PointerButton { pos: point, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        for replacement in [None, Some(fresh), Some(old)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut output = Vec::new();
            for (frame, events) in [
                vec![egui::Event::PointerMoved(point)], vec![event(true)], vec![event(false)],
                vec![], vec![event(true)], vec![event(false)],
            ].into_iter().enumerate() {
                let scope = if frame < 2 { Some(old) } else if frame == 2 { replacement } else { Some(fresh) };
                let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                    let body = input(clip, false, None);
                    let response = ui.interact(arrow, id, egui::Sense::click());
                    let accepted = body.charge_threshold_arrow(ui, id, arrow, Some(&response),
                        response.clicked_by(egui::PointerButton::Primary), scope);
                    let mut hit = confirm_hit();
                    hit.activated = false;
                    output.push(body.charge_threshold_step(ui, id, &hit, (row, arrow), None,
                        (false, accepted), (false, false)));
                });
                textures.finish(&mut out);
            }
            assert_eq!(output, [None, None, (replacement == Some(old)).then_some(1),
                None, None, Some(1)]);
        }
    }

    #[test]
    fn direction_plus_a_and_moving_rows_cannot_commit_or_carry_a_step() {
        let clip = r(0., 0., 200., 120.);
        let row = r(0., 10., 200., 40.);
        let id = Id::new("anonymous-choice");
        for (moving, dir) in [(false, Some(Dir::Right)), (true, None)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let body = input(clip, moving, dir);
                assert!(body.activate(ui, id, &confirm_hit(), row, None) == W21BodyActivation::None);
                assert_eq!(body.step(ui, id, &confirm_hit(), row, None, Some(1)), None);
            });
            textures.finish(&mut out);
        }
    }
}

struct NightTimePair {
    band: Rect,
    fields: [Rect; 2],
    title: std::sync::Arc<egui::Galley>,
    title_at: egui::Pos2,
    separator: std::sync::Arc<egui::Galley>,
    unit: f32,
}

// Both logical rows are emitted together by steam_launcher_display_rows.
// Measure independently of the current hour so both passes agree about the
// shared band, including at narrow widths where the title moves above it.
fn night_time_pair(p: &egui::Painter, origin: egui::Pos2, width: f32, u: f32,
    font: &egui::FontId, title: &str, between: &str) -> NightTimePair {
    let ink = steam_skin_settings::COLOR_SETTING_LABEL;
    let pad = (12.0 * u).min(width * 0.06);
    let inner = (width - pad * 2.0).max(1.0);
    let separator = p.layout_no_wrap(between.into(), font.clone(), ink);
    let gap = (separator.size().x + 32.0 * u).min(inner * 0.28);
    let clock = paint::text_width(p, "00:00", settings_dropdown_value_font(p, u));
    let ideal = (101.0 * u).max(clock + 54.0 * u);
    let field_w = ideal.min((inner - gap) * 0.5);
    let unit = u * (field_w / ideal).min(1.0);
    let rail_w = field_w * 2.0 + gap;
    let above = inner - rail_w < 150.0 * u;
    let title_w = if above { inner } else { inner - rail_w - pad };
    let title = layout_wrapped(p, title, font.clone(), ink, title_w, usize::MAX);
    let field_h = (40.0 * u).max(separator.size().y);
    let extra = if above { title.size().y + 8.0 * u } else { 0.0 };
    let body_h = if above { field_h } else { field_h.max(title.size().y) };
    let band = Rect::from_min_size(origin, vec2(width, body_h + extra + 2.0 * pad));
    let center_y = band.top() + pad + extra + body_h * 0.5;
    let title_at = pos2(origin.x + pad, if above { origin.y + pad } else { center_y - title.size().y * 0.5 });
    let left = band.right() - pad - rail_w;
    let fields = [left, left + field_w + gap].map(|x|
        Rect::from_min_size(pos2(x, center_y - field_h * 0.5), vec2(field_w, field_h)));
    NightTimePair { band, fields, title, title_at, separator, unit }
}

#[test]
fn w52_night_time_pair_is_one_band_with_disjoint_faces_at_every_scale() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for u in [1.0, 1.15, 1.3, 1.42, 1.5] {
            for width in [280.0, 560.0, 1007.0 * u] {
                let pair = night_time_pair(ui.painter(), pos2(15.0, 60.0), width, u,
                    &egui::FontId::proportional(16.0 * u), "Automatically enable between", "to");
                let [start, end] = pair.fields;
                assert_eq!(start.top(), end.top());
                assert!(start.right() < end.left());
                assert!(pair.band.contains_rect(start) && pair.band.contains_rect(end));
                let title = Rect::from_min_size(pair.title_at, pair.title.size());
                assert!(!pair.title.elided && !title.intersects(start) && !title.intersects(end));
                assert!(start.width() >= paint::MIN_HIT_TARGET_PX);
                if width > 1000.0 {
                    assert!((pair.band.height() - 64.0 * u).abs() < 0.01);
                    assert!((end.height() - 40.0 * u).abs() < 0.01);
                    assert!((pair.band.right() - end.right() - 12.0 * u).abs() < 0.01);
                }
                paint_settings_dropdown_box_impl(ui.painter(), start, "22:15", false, pair.unit, false, None, true);
                paint_settings_dropdown_box(ui.painter(), end, "07:45", true, pair.unit);
            }
        }
    });
    textures.finish(&mut out);
}

#[test]
fn w52_night_time_faces_fit_scaled_clock_values_without_joining_the_two_carets() {
    use crate::bigpicture::steam_ui::settings_paint;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0));
    for (u, width, room_for_nominal_size) in [
        (1.0, 700.0, true),
        (1.5, 1050.0, true),
        (1.5, 240.0, false),
    ] {
        let mut faces = [Rect::NOTHING; 2];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                let pair = || night_time_pair(
                    p, pos2(20.0, 30.0), width, u, &w::font(16.0 * u),
                    "Automatically enable between", "to",
                );
                settings_paint::publish_native_text_scale(ui.ctx(), 100);
                let baseline = pair();
                settings_paint::publish_native_text_scale(ui.ctx(), 150);
                let scaled = pair();
                faces = scaled.fields;
                assert!(faces[0].right() < faces[1].left());
                assert!(faces.iter().all(|face| scaled.band.contains_rect(*face)));
                if room_for_nominal_size {
                    assert!(faces[0].width() > baseline.fields[0].width());
                    assert_eq!(scaled.unit, u);
                }
                paint_settings_dropdown_box_impl(p, faces[0], "00:00", false, scaled.unit, false, None, true);
                paint_settings_dropdown_box(p, faces[1], "07:45", true, scaled.unit);
            },
        );
        textures.finish(&mut out);

        for (face, value) in faces.into_iter().zip(["00:00", "07:45"]) {
            let caret = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Path(p) if s.clip_rect == face && p.points.len() == 3 => Some(p),
                _ => None,
            }).expect("one caret in each time field");
            let (clip, text) = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == value => Some((s.clip_rect, t)),
                _ => None,
            }).expect("clock value");
            assert!(face.contains_rect(clip) && clip.right() < caret.points[0].x);
            if room_for_nominal_size {
                assert!(!text.galley.elided, "{value} gets the measured time column");
                assert!((text.galley.job.sections[0].format.font_id.size - 24.0 * u).abs() < 0.01);
            }
        }
    }
}

#[test]
fn w53_settings_non_option_sheet_and_keyboard_picker_clear_top_and_bottom_chrome() {
    use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
    let base_ink = Color32::from_rgb(35, 38, 46);
    for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(language, || {
            for size in [vec2(1353.5,761.5), vec2(640.,360.)] {
                for pct in [100,150] {
                    let screen = Rect::from_min_size(pos2(0.,0.), size);
                    let body = Rect::from_min_max(pos2(0.,40.), pos2(size.x,size.y-42.));
                    for (section, key, title, n, measured) in [
                        (SYSTEM, "gen-lang", t!("Language"), client::game_language::PLATFORM.len(), true),
                        (DISPLAY, "disp-resolution", t!("Resolution"), 15, true),
                        (DISPLAY, "disp-night-from", t!("From"), 24, false),
                    ] {
                        let ctx = egui::Context::default();
                        ctx.options_mut(|o| o.max_passes=1.try_into().unwrap());
                        ui::install_fonts(&ctx);
                        publish_native_text_scale(&ctx,pct);
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let row = Id::unique(("bp-set-row",section,key));
                        assert!(!option_sheet::applies(section,row));
                        let mut bp = BigPicture::default();
                        bp.open_settings_at(section,0.);
                        let mut tick = 0u32;
                        let mut sheet_key = Id::NULL;
                        let mut owner_ui = Id::NULL;
                        // The actual picker engine receives the same body as the Frame-bearing host.
                        for frame in 0..5 {
                            tick+=1;
                            let mut out = ctx.run_ui(egui::RawInput {
                                focused:true, screen_rect:Some(screen), time:Some(f64::from(tick)*0.25),
                                ..Default::default()
                            }, |ui| {
                                owner_ui = ui.id();
                                let step = if key=="gen-lang" {
                                    let Row::Choice {step,..}=super::account::system_language_row_for(language,Some("latam"))
                                        else {panic!("real System language row")};
                                    step
                                } else { keyed_menu_step((0..n).map(|i| {
                                    if key=="disp-night-from" {
                                        (format!("night-window:7:1:1:1349:405:{i}"),super::display::night_hour_label(i as u8,0))
                                    } else if key=="disp-resolution" {
                                        (i.to_string(),format!("{}x{}",640+i*80,360+i*45))
                                    } else {
                                        (i.to_string(),format!("{} {i}",t!("Language")))
                                    }
                                }),Some(0),|_,_,_,_| panic!("only navigation, no setting write")) };
                                let origin = ListedChoiceOrigin { section, row, title:title.into(),
                                    value:step.menu.as_ref().unwrap().entries[step.menu.as_ref().unwrap().selected.unwrap_or(0)].1.clone(),
                                    options:step.menu.clone().unwrap() };
                                bp.settings.listed_dropdown.route_row(&ctx,origin,step,frame==0);
                                let opened=bp.settings.listed_dropdown.opened.as_ref().unwrap().1;
                                sheet_key=row.with(("listed-options",section,opened));
                                let result=bp.settings.listed_dropdown.draw(ui,
                                    settings_picker_body(screen,body),1.,&SettingsDropdownFrame::default(),
                                    (measured && pct==100).then_some(1.));
                                assert!(result.is_none());
                            });
                            textures.finish(&mut out);
                            if frame==4 {
                                let card=out.shapes.iter().filter_map(|clipped| {
                                    let egui::Shape::Rect(r)=&clipped.shape else {return None;};
                                    (r.fill==base_ink).then_some(r.rect)
                                }).max_by(|a,b| (a.width()*a.height()).total_cmp(&(b.width()*b.height()))).expect("actual painted picker card");
                                assert!(body.contains_rect(card), "{key} card {card:?} / body {body:?}");
                                let instance=owner_ui.with(("sp-dropdown-owned",sheet_key)).with(0u64);
                                let mut count=0;
                                for index in 0..=n {
                                    let id=if measured {sheet_key.with(index as usize)}
                                        else {instance.with(("option",index as usize))};
                                    if let Some(response)=ctx.read_response(id) {
                                        let hot=response.interact_rect;
                                        if hot.is_positive() {
                                            count+=1;
                                            assert!(body.contains_rect(hot), "{key} option {index}: {hot:?}");
                                        }
                                    }
                                }
                                assert!(count>0, "must see real option targets for {key}");
                                for clipped in &out.shapes {
                                    if let egui::Shape::Text(text)=&clipped.shape {
                                        let ink=Rect::from_min_size(text.pos,text.galley.size()).intersect(clipped.clip_rect);
                                        if ink.is_positive() {assert!(body.contains_rect(ink), "{key} painted text {ink:?}");}
                                    }
                                }
                            }
                        }
                        assert!(consume_listed_back(&mut bp));
                        assert!(!bp.settings.listed_dropdown.is_open());
                        assert_eq!(bp.focus.current,Some(row));
                        assert_eq!(bp.settings.last_focus,Some(row));
                    }
                }
            }
        });
    }
}
#[test]
fn night_picker_navigates_hour_then_minute_at_wide_and_large_text_sizes() {
    let source = Id::unique(("bp-set-row",DISPLAY,"disp-night-from"));
    for (title, lang, size, scale) in [
        ("From", i18n::Lang::English, vec2(1280.0,720.0),1.0),
        ("从", i18n::Lang::SimplifiedChinese, vec2(800.0,540.0),1.5),
    ] {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0,0.0),size);
        let mut sheet = ListedDropdown::default();
        let mut tick = 0u32;
        assert!(super::display::night_picker_title_for(lang,title,true).ends_with(if title=="从" {"分钟"} else {"Minute"}));
        let mut drive = |sheet:&mut ListedDropdown, open, dir:Option<Dir>, confirm| {
            tick += 1;
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { focused:true, screen_rect:Some(screen),
                time:Some(f64::from(tick)*0.10), ..Default::default() }, |ui| {
                let step = keyed_menu_step((0u8..24).map(|h| (format!("night-window:7:1:1:1349:405:{h}"),super::display::night_hour_label(h,0))),
                    Some(22),|_,_,_,_| panic!("drawing or navigating cannot write"));
                let origin = ListedChoiceOrigin {section:DISPLAY,row:source,title:title.into(),
                    value:super::display::night_hour_label(22,29),options:step.menu.clone().unwrap()};
                sheet.route_row(&ctx,origin,step,open);
                let input=SettingsDropdownFrame {dir,confirm,raw_move:dir.is_some(),..Default::default()};
                result=sheet.draw(ui,screen,scale,&input,None).map(|(section,row,pick)| {
                    assert_eq!((section,row),(DISPLAY,source));
                    pick.map(|(_,key)| key)
                });
            });
            crate::test_textures::finish_frame(&ctx,&mut output);
            result
        };
        assert_eq!(drive(&mut sheet,true,None,false),None);
        for _ in 0..4 { assert_eq!(drive(&mut sheet,false,None,false),None); }
        assert_eq!(drive(&mut sheet,false,None,true),None);
        for _ in 0..12 {
            if sheet.night_draft_hour.is_some() {break;}
            assert_eq!(drive(&mut sheet,false,None,false),None);
        }
        assert_eq!(sheet.night_draft_hour,Some(22),"same hour opens minutes; not a preference commit");
        for _ in 0..4 { assert_eq!(drive(&mut sheet,false,None,false),None); }
        assert_eq!(drive(&mut sheet,false,Some(Dir::Down),false),None);
        let mut result=drive(&mut sheet,false,None,true);
        for _ in 0..12 { if result.is_some(){break;} result=drive(&mut sheet,false,None,false); }
        assert_eq!(result,Some(super::display::night_minute_key(22,30)));
        assert!(!sheet.is_open());
    }
}

#[test]
fn w52_disabling_schedule_retires_only_the_matching_time_picker() {
    let ctx = egui::Context::default();
    let row = |key: &str| Id::unique(("bp-set-row", DISPLAY, key));
    let start = row("disp-night-from");
    let end = row("disp-night-to");
    assert_ne!(start, end);
    for (this, other) in [(start, end), (end, start)] {
        let mut picker = ListedDropdown::default();
        let step = menu_step(["00:15", "01:15"], Some(0), |_, _, _, _| panic!("disabled picker"));
        let origin = ListedChoiceOrigin { section: DISPLAY, row: this, title: "time".into(),
            value: "00:15".into(), options: step.menu.clone().unwrap() };
        picker.route_row(&ctx, origin, step, true);
        picker.night_draft_hour = Some(22);
        picker.retire_row(DISPLAY, other);
        assert!(picker.fresh.is_some() && picker.night_draft_hour == Some(22));
        picker.retire_row(DISPLAY, this);
        assert!(picker.fresh.is_none());
        assert_eq!(picker.close(&ctx),Some((DISPLAY,this)));
        assert!(picker.night_draft_hour.is_none(), "returning to the row cannot inherit a minute draft");
    }
}

// Accessible rails reuse the native lease, with paint authority rather
// than a fresh callback's observations owning the held contact.
fn accessibility_rail_release(
    body: &W21BodyInput, ui: &Ui, range: Id, (row, track, touch): (Rect, Rect, Rect),
    clip: Rect, scope: Option<Id>,
) -> Option<egui::Pos2> {
    let ctx = ui.ctx();
    let armed = scope.is_some() && touch.is_positive() && w21_body_visible(row, Some(track), clip);
    let reply = touch.is_positive().then(|| ui.interact(touch, range, egui::Sense::click_and_drag()));
    let clicked = armed && reply.as_ref().is_some_and(|r|
        r.clicked_by(egui::PointerButton::Primary) || r.drag_stopped());
    if ctx.current_pass_index() == 0 && !ctx.will_discard()
        && body.pointer_scoped(ui, range, if armed { touch } else { Rect::NOTHING },
            reply.as_ref(), clicked, clip, scope)
    {
        reply.and_then(|r| r.interact_pointer_pos())
    } else { None }
}

#[cfg(test)]
pub(super) fn draw_choice(
    bp: &mut BigPicture, f: &Frame, child: &Ui, y: f32,
    appearance: ChoicePresentation<'_>, entry: ChoiceEntry,
    field_height: impl Fn(f32, f32, bool) -> f32,
    body_input: &W21BodyInput,
    mut register_row: impl FnMut(&mut BigPicture, &str, Rect) -> (Id, Hit, Rect),
) -> (f32, Option<(StepAct, ChoiceChange)>) {
    draw_choice_with_track(bp, f, child, y, appearance, entry, field_height, body_input,
        |bp, key, rect, _| register_row(bp, key, rect))
}

pub(super) fn draw_choice_with_track(
    bp: &mut BigPicture, f: &Frame, child: &Ui, mut y: f32,
    appearance: ChoicePresentation<'_>, entry: ChoiceEntry,
    field_height: impl Fn(f32, f32, bool) -> f32,
    body_input: &W21BodyInput,
    mut register_row: impl FnMut(&mut BigPicture, &str, Rect, Option<Rect>) -> (Id, Hit, Rect),
) -> (f32, Option<(StepAct, ChoiceChange)>) {
    let ChoicePresentation { reference, gap_style, gap2_system, skin_overlay, steam_skin, steam_launcher,
        section, x, width, control_scale, row_gap, row_clip, s, dir, field_label_font, field_note_font } = appearance;
    let ChoiceEntry { key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step } = entry;
    let download_region = steam_skin && section == DOWNLOADS && key == "dl-region";
    let unavailable_download_region = download_region && !download_region_has_choice(step.menu.as_ref());
    let blocked_download_region = unavailable_download_region
        || (download_region && !download_region_recovery_ready(child.ctx()));
    let q = child.painter();
    let mut picked_step = None;
    use W21BodyActivation as Activation;
    if steam_skin && steam_launcher && section == DISPLAY
        && matches!(key.as_str(), "disp-night-from" | "disp-night-to")
    {
        let start = key == "disp-night-from";
        let pair = night_time_pair(q, pos2(x, y), width, control_scale, field_label_font,
            &i18n::steam_loc_or("#Settings_Display_AutoEnableBetween", t!("Night Mode Schedule")),
            &i18n::steam_loc_or("#Settings_Display_AutoEnableBetween_And", t!("To")));
        let [from, to] = pair.fields;
        let selector = if start { from } else { to };
        if start {
            steam_skin_settings::paint_settings_field_card(q, pair.band, false, control_scale);
            q.galley(pair.title_at, pair.title, steam_skin_settings::COLOR_SETTING_LABEL);
            let gap = Rect::from_min_max(from.right_top(), to.left_bottom());
            q.with_clip_rect(gap.intersect(q.clip_rect())).galley(
                gap.center() - pair.separator.size() * 0.5, pair.separator, steam_skin_settings::COLOR_SETTING_LABEL);
        } else {
            y = pair.band.bottom() + row_gap;
        }
        // Disabling the schedule or entering HDR must retire an already
        // open picker, without registering a hit, focus stop or step action.
        if (at_start && at_end) || step.menu.is_none() {
            bp.settings.listed_dropdown.retire_row(section, Id::unique(("bp-set-row", section, key.as_str())));
            paint_settings_dropdown_box_impl(q, selector, &value, false, pair.unit, false, None, true);
            return (y, None);
        }
        let target = selector.expand2(vec2(0.0,
            (paint::MIN_HIT_TARGET_PX - selector.height()).max(0.0) * 0.5)).intersect(pair.band);
        let (id, hit, _) = register_row(bp, &key, target, None);
        // Left from the end time should move spatially to the start. Neither
        // selector belongs to choice_ids, so directions never edit the hours.
        if !start { bp.settings.choice_can_step_left.insert(id); }
        paint_settings_dropdown_box(q, selector, &value, hit.focused, pair.unit);
        let activation = body_input.activate(child, id, &hit, target, Some(selector));
        let was_open = settings_dropdown_open(bp);
        route_listed_setting_row(bp, child.ctx(), id, &label, &value,
            selector.intersects(row_clip), activation != Activation::None, step);
        if !was_open && settings_dropdown_open(bp) {
            body_input.confirm(child.ctx(), activation);
        }
        return (y, None);
    }
    // Steam launcher recording mode is a single mutually exclusive radio group,
    // not a dropdown plus a second set of choices. Preserve real option tokens.
    if steam_skin && section == GAME_RECORDING && key == "rec-mode"
        && let Some(options) = step.menu.as_ref()
        && options.entries.len() == 3
    {
        let u = control_scale.max(0.1);
        let heading = layout_wrapped(q, t!("Choose your recording mode:"), field_label_font.clone(),
            SpPalette::HIGH_EMPHASIS, width.max(1.0), usize::MAX);
        q.galley(pos2(x,y), heading.clone(), SpPalette::HIGH_EMPHASIS);
        y += heading.size().y + 6.0*u;
        let buffer = recording::RecordingManager::global().lock().unwrap_or_else(|e|e.into_inner()).config().buffer_minutes;
        let mut chosen = None;
        // Exactly the platform/session of request_qam_manual_key; this is
        // conditional guidance only, not proof that a particular game is ready.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let native_drm = crate::odin_session::is_drm_session();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let native_drm = false;
        for (mode, index) in recording_radio_indices() {
            let (token, _) = &options.entries[index];
            let selected = options.selected == Some(index);
            let (title, description, retention) = recording_radio_text(mode, buffer);
            let text = layout_recording_radio_text(q, (title, description, retention.as_deref()),
                recording_radio_manual_hint(mode,native_drm), (field_label_font, field_note_font), width, u);
            let inset = 14.0*u;
            let rect = Rect::from_min_size(pos2(x,y), vec2(width,text.height));
            let choice_key = format!("rec-mode-option-{token}");
            let (id, hit, shown) = register_row(bp, &choice_key, rect, None);
            let p = q.with_clip_rect(shown.intersect(row_clip));
            let bg = if hit.focused || selected { Color32::from_rgb(47,52,61) } else { Color32::from_rgb(35,38,46) };
            p.rect_filled(shown, paint::radius(2.0*u), bg);
            let center = pos2(shown.left()+inset+10.0*u, shown.top()+inset+10.0*u);
            p.circle_filled(center, 10.0*u, if selected { Color32::from_rgb(26,159,255) } else { Color32::from_rgb(103,112,123) });
            if selected { p.circle_stroke(center, 10.0*u, egui::Stroke::new(2.0*u, Color32::WHITE)); }
            let tx = shown.left()+inset+38.0*u;
            let first_line_height = text.title.rows.first().map_or(0.0,
                |row| row.size.y.max(row.visuals.mesh_bounds.bottom()));
            let header = recording_radio_header_target(shown,
                body_input.clip.intersect(row_clip).intersect(child.clip_rect()), u, first_line_height);
            p.galley(pos2(tx, shown.top()+inset), text.title, SpPalette::HIGH_EMPHASIS);
            p.galley(pos2(tx, shown.top()+text.description_top), text.description, SpPalette::GREYNEUTRAL_12);
            if let Some(retention) = text.retention {
                p.galley(pos2(tx, shown.top()+text.retention_top), retention, SpPalette::GREYNEUTRAL_12);
            }
            if let Some(hint) = text.manual_hint.as_ref() {
                paint_recording_manual_hint(&p, pos2(tx,shown.top()+text.manual_hint_top), hint, u);
            }
            if hit.focused { bp.focus.ring_around_clipped(shown, 2.0*u, row_clip); }
            paint::qa_record_control(&p, shown.intersect(row_clip), title);
            let activation = recording_radio_activation(body_input, child, id, &hit, rect, header, row_clip);
            if activation != Activation::None && !selected && !skin_overlay && child.is_enabled()
                && shown.intersects(row_clip) && !bp.focus.moved && chosen.is_none() {
                chosen = Some(index);
                body_input.confirm(child.ctx(), activation);
            }
            y = rect.bottom()+row_gap;
        }
        return (y, chosen.map(|index| (step, ChoiceChange::Pick(index))));
    }
    // Only the actual wizard current step owns a graph. Do not invent a
    // centered live sample: actual stick telemetry stays in Test Device Inputs.
    if let Some(style) = reference
        && let Some(ControllerPanel::Calibration(which)) = current_controller_panel(bp)
        && matches!((which,key.as_str()),
            (controller_wizard::Step::LeftStick,"ctrl-ldz") |
            (controller_wizard::Step::RightStick,"ctrl-rdz")) {
        let right = which == controller_wizard::Step::RightStick;
        let config = client::controller_settings().calibration;
        let stored = if right {config.right_deadzone} else {config.left_deadzone};
        if let Some((cx,radius,dead)) = gap18_stick_geometry(width,style.unit,right,stored) {
            let u = style.unit;
            let center = pos2(x+cx,y+radius+8.0*u);
            q.circle_filled(center,radius,Color32::from_rgb(95,103,114));
            q.circle_filled(center,radius-6.0*u,Color32::from_rgb(56,63,75));
            if dead > 0.0 { q.circle_filled(center,dead,Color32::from_rgb(98,107,118)); }
            // No focus ID or pointer interaction: the existing choice below
            // remains the sole editor, including focus reveal and keyboard input.
            y += 2.0*radius+16.0*u;
        }
    }
    if let Some(style) = reference && section == CONTROLLER && key == "ctrl-hub-profile"
        && let Some(menu) = step.menu.as_ref() && menu.entries.len() == 2 {
        // A single genuine profile selector: left/right change the preview,
        // Enter cycles it, and touch selects the exact segment. No hardware writes.
        let u = style.unit;
        let band = Rect::from_min_size(pos2(x, y), vec2(width, 74.0*u));
        let (id, hit, _) = register_row(bp, &key, band, None);
        let selected = menu.selected.unwrap_or(0).min(1);
        let chips = controller_preview_chips(band, u);
        let pointer_pick = controller_preview_pointer(body_input, child, id, bp.page_focus_epoch,
            &hit, band, chips, row_clip, u, selected, !skin_overlay);
        let pointer_event = child.input(|i| i.pointer.primary_pressed()
            || i.pointer.primary_down() || i.pointer.primary_released());
        let activation = if pointer_pick.is_some() {
            Activation::Pointer
        } else if pointer_event {
            Activation::None
        } else {
            body_input.activate(child, id, &hit, band, None)
        };
        let mut pick = pointer_pick;
        for (i, (_, label)) in menu.entries.iter().enumerate() {
            let chip = chips[i];
            let chosen = i == selected;
            let fill = if chosen && hit.focused { Color32::WHITE } else if chosen { Color32::from_rgb(61,68,80) }
                else { Color32::from_rgb(27,31,39) };
            let ink = if chosen && hit.focused { Color32::from_rgb(14,20,27) } else { Color32::WHITE };
            q.rect_filled(chip, paint::radius(chip.height()*0.5), fill);
            paint::line(&q.with_clip_rect(chip.intersect(row_clip)), chip.center(), Align2::CENTER_CENTER,
                label, w::font_semibold(27.0*u), ink, (chip.width()-20.0*u).max(1.0));
        }
        if !skin_overlay {
            bp.settings.choice_ids.insert(id);
            if selected > 0 { bp.settings.choice_can_step_left.insert(id); }
            let pending = bp.settings.pending_step.filter(|(target, _)| *target == id).map(|(_, delta)| delta);
            if let Some(delta) = body_input.step(child, id, &hit, band, None, pending) {
                pick = Some(if delta > 0 { 1 } else { 0 });
            } else if activation == Activation::Confirm && pick.is_none() {
                pick = Some(1-selected);
            }
            if let Some(i) = pick && i != selected {
                picked_step = Some((step, ChoiceChange::Pick(i)));
                body_input.confirm(child.ctx(), activation);
            }
        }
        y = band.bottom() + row_gap;
        return (y, picked_step);
    }
    if steam_skin && let Some(slider) = wide_slider {
        if steam_launcher && section == DISPLAY && slider.kind == WideSliderKind::Magnifier {
            use crate::bigpicture::steam_ui::settings_paint;
            let band = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, false);
            let title = i18n::steam_loc_or("#Settings_Display_Advanced_Header", t!("Advanced Settings"));
            settings_paint::paint_section_subheader(q, band, &title, field_label_font.clone(), control_scale);
            y = band.bottom();
        }
        let keyboard=match slider.kind {
            WideSliderKind::Keyboard(kind) if steam_launcher && keyboard_rails::row_kind(section,&key)==Some(kind)=>Some(kind),
            _=>None,
        };
        let hdr = matches!(slider.kind, WideSliderKind::HdrPreview { .. }).then(||
            HdrRailCaption::measure(q, width, control_scale, accessibility_scale_text(q),
                slider.enabled, &label, &value, &note));
        let text_face = (steam_launcher && section == ACCESSIBILITY && key == "disp-acc-text-scale"
            && slider.kind == WideSliderKind::TextScale).then(||
                TextScaleFace::measure(q, width, control_scale, accessibility_scale_text(q),
                    slider.enabled, &label, &value, &note, [t!("Smaller text"), t!("Larger text")]));
        let height = if let Some(face) = &text_face { face.height }
        else if let Some(face) = &hdr { face.height } else if keyboard.is_some() {
            keyboard_rails::height(q,width,control_scale,&label,&note,field_label_font,field_note_font)
        } else if steam_launcher && slider.kind == WideSliderKind::AccessibilityViewScale {
            AccessibilityScaleFace::measure(q, width, control_scale, accessibility_scale_text(q),
                slider.enabled, &label, &value, &note).height
        } else { settings_wide_slider_row_height(slider.kind, control_scale, steam_launcher) };
        let r = Rect::from_min_size(pos2(x, y), vec2(width, height));
        y += height + row_gap;
        let text_track = text_face.as_ref().map(|face| face.track(r, control_scale));
        let (id, hit, shown) = register_row(bp, &key, r, text_track);
        let text_face = text_face.zip(text_track.map(|track| track.translate(shown.min - r.min)));
        let motion = (!skin_overlay && child.is_enabled()).then_some(
            primitives::SpSliderFocus { id, animate: slider.enabled && shown.intersects(row_clip) });
        let mut keyboard_paint=None;
        let track = if let Some(face) = hdr {
            face.paint(q, shown, slider, slider_fraction, control_scale, hit.focused, motion)
        } else if keyboard.is_some() {
            keyboard_paint=keyboard_rails::draw(q,shown,slider,slider_fraction,&label,&note,&value,hit.focused,control_scale,
                field_label_font,field_note_font,motion);
            keyboard_paint.map_or(Rect::NOTHING,|g|g.field)
        }else{paint_settings_wide_slider_with_face(
            q, shown, slider, slider_fraction, &label, &value, &note, hit.focused, control_scale,
            steam_launcher, motion, text_face,
        )};
        let keyboard_admitted=!matches!(slider.kind,WideSliderKind::Keyboard(_))
            || (keyboard.is_some() && track.is_positive() && track.is_finite());
        let accessibility_rail = steam_launcher && section == ACCESSIBILITY
            && matches!(slider.kind, WideSliderKind::TextScale | WideSliderKind::Reader);
        let accessibility_range = id.with("accessibility-scoped-range");
        let editable=keyboard_admitted && settings_wide_slider_can_edit(slider, skin_overlay, slider_fraction);
        // Visit the native keyboard lease even when the current control is
        // clipped, disabled or no longer has geometry. No stale release may
        // inherit a restored aperture.
        let keyboard_pick=keyboard.and_then(|kind|{
            let range=keyboard_rails::pointer_id(id,kind,bp.page_focus_epoch,bp.page_since.to_bits(),
                f.app.state.steam_id,f.app.state.launch_epoch,current_wake_epoch(),slider_fraction);
            keyboard_rails::pick_pointer(body_input,child,range,r,shown,keyboard_paint,row_clip,
                slider,slider_fraction,control_scale,editable)
        });
        if editable {
            bp.settings.choice_ids.insert(id);
            if !at_start {
                bp.settings.choice_can_step_left.insert(id);
            }
            let touch = track.expand2(vec2(0.0, 10.0 * control_scale)).intersect(shown).intersect(row_clip);
            let pick = if keyboard.is_some() {
                keyboard_pick
            } else if accessibility_rail {
                let ctx = child.ctx();
                let receipt = if slider.kind == WideSliderKind::TextScale {
                    super::display::accessibility_text_rail_scope(bp, ctx)
                } else {
                    super::display::reader_rail_scope(bp, ctx)
                };
                // Keep the widget and focus IDs stable; the retained native
                // lease itself compares the press-time authority at release.
                let scope = receipt.map(|receipt| Id::unique(("accessibility-range-paint",
                    bp.page_focus_epoch, bp.page_since.to_bits(), f.app.state.steam_id,
                    f.app.state.launch_epoch, current_wake_epoch(), i18n::language().code(),
                    slider_fraction.map(f32::to_bits), receipt)));
                let clip = body_input.clip.intersect(row_clip).intersect(child.clip_rect());
                accessibility_rail_release(body_input, child, accessibility_range, (r, track, touch), clip, scope)
                    .and_then(|pos| settings_wide_slider_pick(slider, slider_fraction, track, control_scale, pos.x))
            } else if touch.is_positive() {
                let range = if slider.kind == WideSliderKind::NightWarmth {
                    night_warmth_pointer_id(id, bp.page_focus_epoch, bp.settings.color_edit_witness().night_warmth_scope(),
                        current_wake_epoch(), slider_fraction)
                } else { wide_slider_pointer_id(id, slider.kind, bp.page_focus_epoch, slider_fraction) };
                let reply = child.interact(touch, range, egui::Sense::click_and_drag());
                let click = if body_input.native {
                    let armed = body_input.visible(r, Some(track));
                    body_input.pointer(child, range, if armed { touch } else { Rect::NOTHING }, Some(&reply),
                        reply.clicked_by(egui::PointerButton::Primary) || reply.drag_stopped())
                } else { reply.clicked() || reply.drag_stopped() };
                if click {
                    reply.interact_pointer_pos().and_then(|pos| {
                        settings_wide_slider_pick(slider, slider_fraction, track, control_scale, pos.x)
                    })
                } else { None }
            } else { None };
            // Keep A reveal-only for ranges, even when the clipped control is disabled.
            if keyboard.is_none() { body_input.activate(child, id, &hit, r, Some(track)); }
            // Apply once, on a directed click/release or a D-pad step.
            // A/Enter alone only gives row focus, never changes hardware.
            if let Some(index) = pick {
                picked_step = Some((step, ChoiceChange::Pick(index)));
            } else {
                let pending = bp.settings.pending_step.filter(|(target, delta)| *target == id
                    && (*delta < 0 || !at_end)
                    && (keyboard.is_none() || (matches!(*delta,-1|1) && (*delta>0 || !at_start))))
                    .map(|(_, delta)| delta);
                let delta=if keyboard.is_some() {
                    keyboard_rails::reveal_and_step(body_input,child,id,&hit,r,keyboard_paint,row_clip,pending)
                }else{body_input.step(child,id,&hit,r,Some(track),pending)};
                if let Some(delta)=delta {
                    picked_step=Some((step,ChoiceChange::Step(delta)));
                }
            }
        } else {
            if accessibility_rail {
                body_input.pointer_scoped(child, accessibility_range, Rect::NOTHING,
                    None, false, row_clip, None);
            }
            if keyboard.is_some() {
                let _=keyboard_rails::reveal_and_step(body_input,child,id,&hit,r,keyboard_paint,row_clip,None);
            }else{body_input.activate(child,id,&hit,r,Some(track));}
        }
        return (y, picked_step);
    }
    let predicted_focus =
        steam_skin && !blocked_download_region && bp.focus.current == Some(Id::unique(("bp-set-row", section, key.as_str())));
    let choice_colors = |focused: bool| -> (Color32, Color32, Color32, Color32) {
        if steam_skin {
            let primary = steam_skin_settings::COLOR_SETTING_LABEL;
            (
                primary,
                steam_skin_settings::COLOR_SETTING_SECONDARY,
                if focused { primary } else { steam_skin_settings::COLOR_SETTING_VALUE },
                steam_skin_settings::COLOR_TEXT_SECONDARY,
            )
        } else {
            (f.t.text, f.t.text_dim, f.t.accent, f.t.text_faint)
        }
    };
    let (mut label_col, mut note_col, mut val_col, mut faint_col) = choice_colors(predicted_focus);
    let val_max = choice_value_max_width(width, s);
    let val_font = steam_step_value_font(steam_skin, s);
    let value_ink = |active| if steam_skin {
        if at_start && at_end { steam_skin_settings::COLOR_SETTING_SECONDARY }
        else { steam_skin_settings::COLOR_SETTING_LABEL }
    } else { active };
    let mut val_g = layout_wrapped(q, &value, val_font.clone(), value_ink(val_col), val_max, 1);
    let val_w = val_g.size().x.min(val_max);
    let slider_w = if steam_skin && slider_fraction.is_some() {
        (120.0 * s).min((width * 0.22).max(64.0 * s))
    } else {
        0.0
    };
    let slider_reserve = if slider_w > 0.0 { slider_w + 18.0 * s } else { 0.0 };
    let position_row = steam_skin && key == osk_position_dropdown::ROW_KEY && osk_position_dropdown_root(bp);
    let theme_row = steam_skin && key == osk_position_dropdown::THEME_ROW_KEY && osk_position_dropdown_root(bp);
    let listed_row = steam_skin && step.menu.is_some() && listed_dropdown_root(bp);
    let unavailable_mode = section==DISPLAY && (matches!(key.as_str(),"disp-auto-resolution" | "disp-resolution" | "disp-dock-mode" | "disp-refresh-rate")
        || key.starts_with("disp-rotation-")) && at_start && at_end && step.menu.is_none();
    let audio_route = steam_launcher && listed_row && audio_route_selector_key(section,&key);
    // Only an exact current option supplies a full name. This is paint
    // presentation; the origin/key/options passed to dispatch stay unchanged.
    let audio_full = (audio_route && note.is_empty()).then(||
        step.menu.as_ref().and_then(|menu| menu.selected
            .and_then(|index|menu.entries.get(index))).map(|(_,label)|label.clone())).flatten();
    let unavailable_appearance_filter = ((section == ACCESSIBILITY && key == "disp-acc-colorblind")
        || (section==APPEARANCE&&key.ends_with("-saver-shots")))
        && at_start && at_end && step.menu.is_none();
    let dropdown = position_row || theme_row || listed_row || unavailable_mode || unavailable_appearance_filter || blocked_download_region;
    let launcher_theme_row = theme_row && steam_launcher;
    let compact_refresh = settings_compact_display_refresh(
        steam_launcher && section == DISPLAY, listed_row || unavailable_mode, &key,
    );
    let label = if launcher_theme_row {
        t!("Current Keyboard Theme").to_owned()
    } else {
        label
    };
    let dropdown_layout = dropdown.then(|| {
        let ink = if settings_dropdown_uses_compact_column(&key) {
            let font = if section == DISPLAY {
                settings_dropdown_value_font(q, primitives::sanitize_scale(s))
            } else {
                w::font(16.0 * s)
            };
            let measure = |v: &str| paint::text_width(q, v, font.clone());
            let visible = measure(&value);
            // Fit to the available options, not just to the current
            // choice, so selecting another option doesn't reflow it.
            if let Some(options) = &step.menu {
                options
                    .entries
                    .iter()
                    .map(|(_, label)| measure(label))
                    .fold(visible, f32::max)
            } else {
                visible
            }
        } else {
            0.0
        };
        let layout = settings_dropdown_layout(width, s, settings_dropdown_preferred_width(&key, ink, s));
        if !launcher_theme_row {
            return layout;
        }
        settings_keyboard_theme_layout_measured(q, layout, &value, &label, &note, field_label_font, field_note_font)
    });
    let compatibility_face = launcher_compatibility_selector(section, &key, listed_row, steam_launcher);
    let position_face = osk_position_measured_face(section, &key, position_row, listed_row);
    let internal_resolution_face =
        steam_launcher && section == DISPLAY && listed_row && key == "disp-internal-resolution";
    let measured_face = if position_face || reader_language_selector(section, &key, listed_row) || compatibility_face
        || internal_resolution_face
    {
        dropdown_layout.map(|layout| {
            let measure = |text: &str, font: &egui::FontId| {
                let g = q.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
                measured_dropdown_ink(&g).width()
            };
            let label_ink = measure(&label, field_label_font);
            let caption = label_ink.max(measure(&note, field_note_font));
            if position_face {
                MeasuredDropdownFace::for_osk_position(q, layout, &value, caption)
            } else if internal_resolution_face {
                MeasuredDropdownFace::for_internal_resolution(q, layout, &value, label_ink, caption)
            } else {
                MeasuredDropdownFace::new(q, layout, &value, caption)
            }
        })
    } else { None };
    let dropdown_layout = measured_face.as_ref().map(|face| face.layout).or(dropdown_layout);
    let room = if let Some(layout) = dropdown_layout {
        layout.columns.label_right - layout.columns.label_left
    } else {
        let controls_w = 10.0 * s + 18.0 * s + val_w + 18.0 * s + 18.0 * s + slider_reserve;
        (width - 48.0 * s - controls_w).max(100.0 * s)
    };
    // The ordinary healthy row has no duplicate subtitle. Very long names
    // beyond the existing expanded popup's measured ink capacity get a
    // controller-focus-only full readout in the separate left text column.
    let audio_focus_full = predicted_focus && audio_full.as_ref().is_some_and(|full| {
        let screen=child.ctx().content_rect();
        let popup_width=(420.0*s).min(screen.width()*0.90)-72.0*s;
        paint::text_width(q,full,w::font_medium(SpTypography::FIELD_LABEL*s)) > popup_width.max(1.0)
    });
    let note = if audio_focus_full {audio_full.as_deref().unwrap_or(&note).to_owned()} else {note};
    let locked_note = complete_locked_display_note(unavailable_mode, &key);
    let (label_rows, note_rows) = choice_text_row_limits(
        section, &key, listed_row,
        measured_face.is_some() || (unavailable_mode && key == "disp-auto-resolution"),
        audio_focus_full || locked_note,
    );
    let lay_note = |color| (!note.is_empty()).then(|| layout_locked_display_note(
        q, &note, field_note_font.clone(), color, room, note_rows, locked_note,
    ));
    let mut label_g = layout_wrapped(q, &label, field_label_font.clone(), label_col, room, label_rows);
    let mut note_g = lay_note(note_col);
    let note_height = note_g.as_ref().map(|g| g.size().y);
    let mut h = field_height(label_g.size().y, note_height.unwrap_or(0.0), note_height.is_some());
    if gap2_system && key == "sys-launcher-clock-zone" {
        h = gap2_system_card_height(h, control_scale, true);
    }
    if let Some(face) = &measured_face {
        let label_height = label_g.size().y + note_height.map_or(0.0,
            |height| settings_dropdown_note_gap(false, s) + height);
        h = face.card_height(h, label_height);
    } else if compact_refresh {
        h = settings_display_refresh_row_height(label_g.size().y, note_height, s);
    } else if let Some(layout) = dropdown_layout {
        // Reserved padding/height must use the same ruler as the
        // drawn selector; wrapping may need more than this floor.
        h = h.max((steam_skin_settings::SETTINGS_SELECTOR_HEIGHT
            + 2.0 * steam_skin_settings::SETTINGS_FIELD_PAD) * layout.paint_scale);
        if layout.theme_caption_above {
            let caption_height = label_g.size().y + note_height.map_or(0.0,
                |height| settings_dropdown_note_gap(false, s) + height);
            h = layout.theme_card_height(h, caption_height);
        }
    }
    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
    y += h + row_gap;
    // Preserve the original selector columns. Give the adjacent button its
    // own registered area; if measured text needs the full selector, use
    // the next row rather than steal label width or overlap a touch target.
    let preview = dropdown_layout.filter(|_| launcher_theme_row)
        .map(|layout| keyboard_preview::button_rect(layout.theme_controls(r), layout, row_gap));
    let theme_hit = preview.filter(|button| r.contains_rect(*button))
        .map_or(r, |button| Rect::from_min_max(r.min, pos2((button.left()-1.0).max(r.left()), r.bottom())));
    let (id, hit, shown) = if blocked_download_region {
        // Same measured row and short backend reason, but no focus stop,
        // pointer hit, action, or false highlighted selector. Keep the
        // existing form-field privacy protection even while passive.
        if unavailable_download_region {
            retire_download_region_row(&mut bp.settings.listed_dropdown,child.ctx());
        }
        if bp.settings.pending_step.is_some_and(|(target,_)|target == download_region_row_id()) {
            bp.settings.pending_step=None;
        }
        steam_skin_settings::paint_settings_field_card(q,r,false,s);
        if steam_launcher && child.is_visible() {
            crate::shell::protect_visible_form_field(child.ctx(),
                Some(r.intersect(row_clip).intersect(q.clip_rect())),None);
        }
        (download_region_row_id(),Hit{focused:false,activated:false,glow:0.0,response:None},r)
    } else {
        let (id, hit, shown) = register_row(bp, &key, theme_hit, None);
        (id, hit, if preview.is_some() { r } else { shown })
    };
    if steam_skin && preview.is_some_and(|button| r.contains_rect(button)) {
        // Keep the theme dropdown and inline preview button inside one card.
        let card_focused = hit.focused
            || bp.focus.current == Some(osk_position_dropdown::theme_preview_focus_id());
        steam_skin_settings::paint_settings_field_card(q, r, card_focused, control_scale);
    }
    if steam_skin && hit.focused != predicted_focus {
        let (lc, nc, vc, fc) = choice_colors(hit.focused);
        label_col = lc;
        note_col = nc;
        val_col = vc;
        faint_col = fc;
        val_g = layout_wrapped(q, &value, val_font, value_ink(val_col), val_max, 1);
        label_g = layout_wrapped(q, &label, field_label_font.clone(), label_col, room, label_rows);
        note_g = lay_note(note_col);
    }
    let pad = if steam_skin {
        steam_skin_settings::settings_field_inset(shown.width(), s)
    } else {
        24.0 * s
    };
    let text_x = shown.left() + pad;
    let right = shown.right() - pad;

    if let Some(layout) = dropdown_layout {
        let cols = layout.columns;
        let measured_clip = measured_face.as_ref().map(|_| {
            row_clip.intersect(child.clip_rect()).intersect(q.clip_rect()).intersect(body_input.clip)
        });
        let selector = if let Some(face) = &measured_face {
            face.selector(shown)
        } else if compact_refresh {
            settings_display_refresh_selector_box(shown, layout.paint_scale, cols)
        } else {
            settings_dropdown_box(layout.theme_controls(shown), layout.paint_scale, cols)
        };
        let overlay_position_row = listed_row && is_osk_overlay_position(section, id);
        let position_visit = (position_row || overlay_position_row)
            .then(|| osk_position_dropdown::PositionPrefsVisit::for_root(bp, child.ctx()));
        if let Some((face, clip)) = measured_face.as_ref().zip(measured_clip) {
            face.paint(q, selector, clip, hit.focused);
        } else if blocked_download_region {
            paint_settings_dropdown_box_impl(q,selector,&value,false,layout.paint_scale,false,None,true);
        } else if unavailable_mode && key == "disp-auto-resolution" {
            paint_external_auto_unknown(q, selector, &value, layout.paint_scale);
        } else if unavailable_mode || unavailable_appearance_filter {
            let mut faded = q.clone();
            faded.multiply_opacity(0.45);
            paint_settings_dropdown_box(&faded, selector, &value, false, layout.paint_scale);
        } else if audio_route {
            paint_settings_dropdown_box_impl(q,selector,&value,hit.focused,layout.paint_scale,true,
                hit.focused.then_some(audio_full.as_deref()).flatten(),false);
        } else {
            paint_settings_dropdown_box(q, selector, &value, hit.focused, layout.paint_scale);
        }
        let x = shown.left() + cols.label_left;
        let (label_top, label_bottom) = measured_face.as_ref().filter(|face| face.stacked)
            .map_or_else(|| layout.theme_caption_bounds(shown), |face| {
                (shown.top() + face.padding(), selector.top() - face.gap())
            });
        let label_rect = Rect::from_min_max(
            pos2(x, label_top),
            pos2(shown.left() + cols.label_right, label_bottom),
        );
        if label_rect.is_positive() {
            // Even a single ellipsis/glyph may exceed an extremely narrow wrap budget.
            let lp = q.with_clip_rect(label_rect.intersect(measured_clip.unwrap_or(q.clip_rect())));
            let note_gap = settings_dropdown_note_gap(compact_refresh, s);
            let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| note_gap + g.size().y);
            let label_y = label_rect.center().y - total_h * 0.5;
            let label_h = label_g.size().y;
            lp.galley(pos2(x, label_y), label_g, label_col);
            if let Some(note) = note_g {
                lp.galley(pos2(x, label_y + label_h + note_gap), note, note_col);
            }
        }
        if steam_launcher && section == DISPLAY && key == display::NIGHT_KELVIN
            && !bp.settings.display_hdr_protected()
        {
            // Synthetic grayscale ramp at the configured target, independent
            // of the schedule. Never register a second global color preview.
            let band = Rect::from_min_size(pos2(r.left(), y), vec2(r.width(), 44.0 * control_scale));
            steam_skin_settings::paint_settings_field_card(q, band, false, control_scale);
            let strip = band.shrink(10.0 * control_scale);
            if strip.is_positive() && strip.intersects(q.clip_rect()) {
                let ramp = display::night_ramp(child.ctx(), bp.settings.night_mode_config());
                for (i, [red, green, blue]) in ramp.into_iter().enumerate() {
                    let x = strip.left() + strip.width() * i as f32 / 16.0;
                    q.rect_filled(Rect::from_min_size(pos2(x, strip.top()), vec2(strip.width()/16.0, strip.height())),
                        0, Color32::from_rgb(red, green, blue));
                }
            }
            y = band.bottom() + row_gap;
        }
        let visible = r.intersect(measured_clip.unwrap_or(row_clip)).is_positive();
        let activation = if unavailable_mode && matches!(key.as_str(), "disp-auto-resolution" | "disp-refresh-rate") {
            // Still visit the old same-id pointer lease with an empty
            // aperture. A touch made on the locked row cannot become a
            // release when the confirmed selector or switch reappears.
            let _ = body_input.pointer(child, id, Rect::NOTHING, None, false);
            if hit.focused || hit.activated { bp.focus.take_press(); }
            Activation::None
        } else if blocked_download_region {
            Activation::None
        } else if download_region {
            download_region_activation(body_input,child,id,&hit,r,selector,bp.page_focus_epoch,step.menu.as_ref())
        } else if let Some(visit) = position_visit {
            let clip = row_clip.intersect(child.clip_rect()).intersect(q.clip_rect()).intersect(body_input.clip);
            let scope = visit.pointer_id(id, child.ctx(), selector, clip, &value);
            let edge = if let Some(face) = measured_face.as_ref().filter(|_| position_face) {
                // Even if the outer face fits at both text sizes, a press
                // cannot follow new glyphs on a fresh Settings text scale.
                let scope = osk_position_closed_font_scope(scope, face.value_font_size());
                body_input.activate_scoped_with_face(child, id, &hit, r, Some(selector), clip,
                    Some(scope), Some(selector))
            } else {
                body_input.activate_scoped(child, id, &hit, r, Some(selector), clip, Some(scope))
            };
            if selector.is_finite() && selector.is_positive() && clip.contains_rect(selector)
                && !child.ctx().will_discard() && child.ctx().current_pass_index() == 0
            { edge } else { Activation::None }
        } else if let Some((face, clip)) = measured_face.as_ref().zip(measured_clip) {
            let font_size = face.value_font_size();
            let scope = reader_language_pointer_scope(bp.page_focus_epoch, &value, selector, clip,
                font_size, child.ctx().pixels_per_point());
            // A pointer that started before a compatibility name/scale/reflow
            // must not release on the rearranged trigger. The live menu token,
            // catalog lease and action receiver below are unchanged.
            let scope = if compatibility_face { scope.with("compat-tool") } else { scope };
            body_input.activate_scoped(child, id, &hit, r, Some(selector), clip, Some(scope))
        } else {
            body_input.activate(child, id, &hit, theme_hit, Some(selector))
        };
        let activated = activation != Activation::None;
        let was_open = settings_dropdown_open(bp);
        if blocked_download_region || unavailable_appearance_filter
            || (unavailable_mode && (matches!(key.as_str(), "disp-auto-resolution" | "disp-refresh-rate")
                || key.starts_with("disp-rotation-"))) {
            // Pending/readback-invalid can arrive on a second pass of this same
            // frame. Retire the exact old source before it can consume A/touch.
            bp.settings.listed_dropdown.retire_row(section, id);
        } else if listed_row {
            // Keep refreshing the already-open picker on its existing
            // origin; the new geometry gate controls opening only.
            route_listed_setting_row_with_position(bp, child.ctx(), id, &label, &value, visible, activated, step, position_visit);
        } else if theme_row {
            try_open_osk_theme_row(bp, child.ctx(), &key, visible, activated);
        } else if position_row && let Some(visit) = position_visit {
            open_painted_osk_position_row(bp, child.ctx(), &key, visible, activated, visit);
        }
        if !was_open && settings_dropdown_open(bp) {
            body_input.confirm(child.ctx(), activation);
        }
        if let Some(button) = preview {
            if button.top() >= r.bottom() { y = button.bottom() + row_gap; }
            let (preview_id, preview_hit, _) = register_row(bp, osk_position_dropdown::THEME_PREVIEW_ROW_KEY, button, None);
            let scope = keyboard_preview::scope(bp, f, child.ctx());
            let eligible = scope.is_some() && !settings_dropdown_open(bp)
                && !settings_dropdown_closed_this_frame(bp, child.ctx());
            keyboard_preview::paint_button(q, button, preview_hit.focused, eligible);
            if let Some(response) = preview_hit.response.as_ref() {
                response.clone().on_hover_text(if scope.is_some() { t!("Preview") } else { t!("Unavailable") });
            }
            let clip = row_clip.intersect(child.clip_rect()).intersect(q.clip_rect()).intersect(body_input.clip);
            let witnessed = bp.settings.keyboard_preview.observe_button(child.ctx(),
                scope.filter(|_| eligible), button, clip);
            let edge = body_input.activate_scoped(child, preview_id, &preview_hit, button, Some(button),
                clip, scope.filter(|_| eligible).map(|scope| scope.pointer_id(child.ctx(), clip)));
            if eligible && witnessed && clip.contains_rect(button) && edge != Activation::None
                && keyboard_preview::open(bp, f, child.ctx()) {
                body_input.confirm(child.ctx(), edge);
            }
        }
        return (y, picked_step);
    }
    bp.settings.choice_ids.insert(id);
    if !at_start {
        bp.settings.choice_can_step_left.insert(id);
    }
    let (left_arrow_x, val_right_x, right_arrow_x, left_hit, right_hit) =
        choice_arrow_geometry(right, shown.center().y, shown.height(), val_g.size().x, s);
    let right_arrow = pos2(right_arrow_x, shown.center().y);
    let right_col = if at_end { faint_col } else { val_col };
    q.text(right_arrow, Align2::CENTER_CENTER, icons::CARET_RIGHT, w::font(20.0 * s), right_col);
    let vr = Align2::RIGHT_CENTER.anchor_size(pos2(val_right_x, shown.center().y), val_g.size());
    q.galley(vr.min, val_g, value_ink(val_col));
    let left_arrow = pos2(left_arrow_x, shown.center().y);
    let left_col = if at_start { faint_col } else { val_col };
    q.text(left_arrow, Align2::CENTER_CENTER, icons::CARET_LEFT, w::font(20.0 * s), left_col);

    if steam_skin && let Some(frac) = slider_fraction && slider_w >= 36.0 * s {
        let slider_right = left_hit.left() - 10.0 * s;
        let slider_left = slider_right - slider_w;
        if slider_left > text_x + 40.0 * s {
            let slider_rect = Rect::from_center_size(
                pos2((slider_left + slider_right) * 0.5, shown.center().y),
                vec2(slider_w, 28.0 * s),
            );
            let motion = (!skin_overlay && child.is_enabled()).then_some(
                primitives::SpSliderFocus { id, animate: !(at_start && at_end) && shown.intersects(row_clip) });
            primitives::paint_sp_slider_control(q, slider_rect, frac, None, hit.focused, false, s, false, motion);
        }
    }

    // Pointer/touch clicks on the symmetric >= 46*s arrow targets step backward/forward directly.
    let pointer_response = |key, rect: Rect| {
        let visible = rect.intersect(row_clip);
        visible.is_positive().then(|| child.interact(visible, key, egui::Sense::click()))
    };
    let left_id = id.with("dec");
    let right_id = id.with("inc");
    let left_arrow_response = pointer_response(left_id, left_hit);
    let right_arrow_response = pointer_response(right_id, right_hit);
    let clicked = |r: Option<&egui::Response>| r.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let charge_threshold_range = section == POWER && key == power::CHARGE_THRESHOLD_ROW_KEY;
    #[cfg(target_os = "linux")]
    let charge_scope = charge_threshold_range
        .then(|| power::charge_threshold_input_scope(child.ctx(), bp.page_focus_epoch))
        .flatten();
    #[cfg(not(target_os = "linux"))]
    let charge_scope: Option<egui::Id> = None;
    let left_click = if body_input.native {
        let armed = !at_start && body_input.visible(r, Some(left_hit));
        let rect = if armed { left_hit } else { Rect::NOTHING };
        if charge_threshold_range {
            body_input.charge_threshold_arrow(child, left_id, rect, left_arrow_response.as_ref(),
                clicked(left_arrow_response.as_ref()), charge_scope)
        } else {
            body_input.pointer(child, left_id, rect, left_arrow_response.as_ref(), clicked(left_arrow_response.as_ref()))
        }
    } else { left_arrow_response.as_ref().is_some_and(|r| r.clicked()) };
    let right_click = if body_input.native {
        let armed = !at_end && body_input.visible(r, Some(right_hit));
        let rect = if armed { right_hit } else { Rect::NOTHING };
        if charge_threshold_range {
            body_input.charge_threshold_arrow(child, right_id, rect, right_arrow_response.as_ref(),
                clicked(right_arrow_response.as_ref()), charge_scope)
        } else {
            body_input.pointer(child, right_id, rect, right_arrow_response.as_ref(), clicked(right_arrow_response.as_ref()))
        }
    } else { right_arrow_response.as_ref().is_some_and(|r| r.clicked()) };
    let controls = left_hit.union(right_hit).intersect(shown);
    let activation = if charge_threshold_range { Activation::None }
        else { body_input.activate(child, id, &hit, r, Some(controls)) };

    let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| 6.0 * s + g.size().y);
    let label_y = shown.center().y - total_h * 0.5;
    q.galley(pos2(text_x, label_y), label_g, label_col);
    if let Some(ng) = note_g {
        q.galley(pos2(text_x, label_y + total_h - ng.size().y), ng, note_col);
    }

    let pending = bp.settings.pending_step
        .filter(|(target, _)| *target == id)
        .map(|(_, delta)| delta);
    if charge_threshold_range {
        #[cfg(target_os = "linux")]
        {
            let delta = body_input.charge_threshold_step(child, id, &hit, (r, controls), pending,
                (left_click, right_click), (at_start, at_end));
            return (y, delta.map(|delta| (step, ChoiceChange::Step(delta))));
        }
        #[cfg(not(target_os = "linux"))]
        {
            // Arrow processing above retires stale contacts. No charge
            // receipt exists here, so do not dispatch a pending or legacy step.
            return (y, None);
        }
    }
    let pending = body_input.step(child, id, &hit, r, Some(controls), pending);
    let recording_range = section == GAME_RECORDING
        && matches!(key.as_str(), "rec-buffer-min" | "rec-max-storage");
    let delta = if recording_range {
        // The recording range still only accepts matching physical arrows
        // or the current directional step; A never changes it.
        let pointer_clicks = if body_input.native { (left_click, right_click) }
            else { (clicked(left_arrow_response.as_ref()), clicked(right_arrow_response.as_ref())) };
        recording_slider_input_delta(dir, pending, pointer_clicks, (at_start, at_end))
    } else if left_click {
        Some(-1)
    } else if right_click {
        Some(1)
    } else {
        // Inline choices retain single-button cycling when an enabled
        // current row (or an over-tall row's complete control) accepts it.
        pending.or_else(|| (activation != Activation::None
            && (!body_input.native || !(at_start && at_end))).then_some(2))
    };
    if let Some(delta) = delta {
        picked_step = Some((step, ChoiceChange::Step(delta)));
        if !recording_range && !left_click && !right_click && pending.is_none() {
            body_input.confirm(child.ctx(), activation);
        }
    }
    (y, picked_step)
}

#[test]
fn w112_settings_skin_uses_frame_context_not_a_stale_page_cache() {
    let ctx = egui::Context::default();
    let mut settings = SettingsState::default();
    apply_live_skin_with_path(&ctx, &mut settings, ActiveSkin::AuroraDefault, None);
    assert_eq!(current_active_skin(&ctx, &mut settings), ActiveSkin::AuroraDefault);
    let new_viewport = egui::Context::default();
    assert_eq!(current_active_skin(&new_viewport, &mut settings), ActiveSkin::SteamGameMode);
    assert_eq!(settings.skin_store.active_skin(), ActiveSkin::SteamGameMode);
    assert_eq!(current_active_skin(&ctx, &mut settings), ActiveSkin::AuroraDefault);
}

#[cfg(test)]
mod w53_m29k_dropdown_modal_tests {
    use super::*;
    use crate::bigpicture::Press;

    fn external_mode_snapshot(
        generation: u64,
        current: dock_profile::OutputMode,
        phase: dock_profile::ModePhase,
    ) -> dock_profile::ModeSnapshot {
        let low = dock_profile::OutputMode { mhz: 59940, ..current };
        dock_profile::ModeSnapshot {
            generation,
            connector: "DP-1".into(),
            current: Some(current),
            modes: vec![
                dock_profile::OutputMode { width: 1280, height: 720, mhz: 60000 },
                low,
                current,
            ],
            automatic: false,
            ticket: None,
            phase,
            remaining_ms: 0,
            detail: String::new(),
        }
    }

    // Match the boxed fixture used by the outer-controller regressions:
    // leave the full default-construction temporary outside the frame driver.
    #[inline(never)]
    fn steam_settings_host(ctx: &egui::Context, section: usize) -> Box<BigPicture> {
        let mut bp = Box::<BigPicture>::default();
        bp.open_settings_at(section, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp
    }

    fn locked_pin_controller() -> family_pin::PinLockController {
        let pin = family_pin::PinCode::from_digits("1234").expect("valid pin");
        let rec = family_pin::PinLockRecord::with_salt(
            &pin,
            "abcdef0123456789",
            family_pin::LockScreenPolicy::default(),
        );
        family_pin::PinLockController::from_record(rec)
    }

    fn active_mode_preview(now: Instant) -> ModePreviewUi {
        let high = dock_profile::OutputMode { width: 1920, height: 1080, mhz: 60000 };
        let low = dock_profile::OutputMode { mhz: 59940, ..high };
        let idle = external_mode_snapshot(7, high, dock_profile::ModePhase::Idle);
        ModePreviewUi::new(&idle, Some(low), 77, now, 10).expect("valid preview")
    }

    #[test]
    fn w53_m29k_covering_modals_detach_cancel_mode_preview_without_swallowing_presses() {
        // Every individual covering-modal flag — including bt_forget_confirm and
        // bt_pair_modal — must trip the unified gate.
        assert!(!covering_modal_flags(false, false, false, false, false, false, false));
        assert!(covering_modal_flags(true, false, false, false, false, false, false));
        assert!(covering_modal_flags(false, true, false, false, false, false, false));
        assert!(covering_modal_flags(false, false, true, false, false, false, false));
        assert!(covering_modal_flags(false, false, false, true, false, false, false));
        assert!(covering_modal_flags(false, false, false, false, true, false, false));
        assert!(covering_modal_flags(false, false, false, false, false, true, false));
        assert!(covering_modal_flags(false, false, false, false, false, false, true));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));

        // One boxed host per scenario; keep the real frame, its fixture state,
        // and all assertions together, but out of the libtest entry frame.
        uncovered_mode_preview_owns_input(&ctx, &mut textures, screen);
        for case in 0..4 {
            covering_modal_detaches_preview(&ctx, &mut textures, screen, case);
        }
        let modal_focus = Id::unique("covering-modal-cancel");
        covering_modal_wins_terminal_preview(&ctx, &mut textures, screen, modal_focus);
        lock_screen_releases_open_dropdown(&ctx, &mut textures, screen, modal_focus);
        keyboard_settings_checks_covering_modals(&ctx);
    }

    #[inline(never)]
    fn uncovered_mode_preview_owns_input(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: Rect,
    ) {
        // 1. Baseline: active mode_preview with no covering modal owns input.
        let mut bp = steam_settings_host(ctx, DISPLAY);
        bp.settings.listed_dropdown.mode_preview = Some(active_mode_preview(Instant::now()));
        bp.settings.listed_dropdown.context = Some(ctx.clone());
        assert!(listed_dropdown_root(&bp));
        assert!(!covering_modal_active(&bp));
        assert!(settings_dropdown_visible(&bp));
        let mut presses = vec![(Press::Move(Dir::Down), false)];
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let frame = capture_settings_dropdown(&mut bp, ctx, &mut presses, true, true);
                assert!(frame.blocks_background);
                assert_eq!(frame.dir, Some(Dir::Down));
                assert!(presses.is_empty());
            },
        );
        textures.finish(&mut out);
        let preview = bp.settings.listed_dropdown.mode_preview.as_ref().unwrap();
        assert!(!preview.detached && !preview.cancel_requested);
    }

    #[inline(never)]
    fn covering_modal_detaches_preview(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: Rect,
        case: usize,
    ) {
        // 2. Lock screen active (without pin_modal_open), launch_modal_owns_input,
        //    eject_confirm, and signout_guard each drop listed_dropdown_root,
        //    immediately detach & cancel mode_preview, and leave presses intact
        //    even when the caller passes foreground == true.
        let mut bp = steam_settings_host(ctx, DISPLAY);
        bp.settings.listed_dropdown.mode_preview = Some(active_mode_preview(Instant::now()));
        bp.settings.listed_dropdown.context = Some(ctx.clone());
        match case {
            0 => {
                bp.pin_controller = Some(locked_pin_controller());
                assert!(bp.is_lock_screen_active() && !bp.pin_modal_open());
            }
            1 => {
                bp.launch_dialog = true;
                assert!(bp.launch_modal_owns_input());
            }
            2 => {
                bp.settings.eject_confirm = Some(EjectConfirmState {
                    drive_id: "sd0".into(),
                    drive_label: "MicroSD".into(),
                    mount_point: PathBuf::from("/run/media/sd0"),
                    kind: local::storage_ops::StorageDriveKind::MicroSd,
                    focus_confirm: false,
                    error: None,
                });
            }
            _ => {
                bp.settings.signout_guard = Some(ConfirmModal::open(DestructiveAction::SignOut));
            }
        }
        assert!(!listed_dropdown_root(&bp), "case {case} must block listed_dropdown_root");
        assert!(covering_modal_active(&bp), "case {case} must report covering_modal_active");
        assert!(!settings_dropdown_visible(&bp), "case {case} must hide dropdown overlay");

        let expected = vec![(Press::Move(Dir::Right), false), (Press::B, false), (Press::A, false)];
        let mut presses = expected.clone();
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let frame = capture_settings_dropdown(&mut bp, ctx, &mut presses, true, true);
                assert!(!frame.blocks_background, "case {case} must not block covering modal");
                assert_eq!(presses, expected, "case {case} must not swallow covering modal presses");
            },
        );
        textures.finish(&mut out);
        let preview = bp.settings.listed_dropdown.mode_preview.as_ref().unwrap();
        assert!(preview.detached, "case {case} must detach mode_preview");
        assert!(preview.cancel_requested, "case {case} must cancel mode_preview");
        assert!(!bp.settings.listed_dropdown.is_open(), "detached preview must not report open");
    }

    #[inline(never)]
    fn covering_modal_wins_terminal_preview(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: Rect,
        modal_focus: Id,
    ) {
        // 3. Same-frame race: mode_preview reaches terminal on the exact frame a
        //    covering modal is active -> must not set closed_frame, must not
        //    steal focus from the modal, and must not swallow presses.
        let mut bp = steam_settings_host(ctx, DISPLAY);
        bp.settings.listed_dropdown.mode_preview = Some(active_mode_preview(
            Instant::now() - Duration::from_secs(18),
        ));
        bp.settings.listed_dropdown.context = Some(ctx.clone());
        bp.pin_controller = Some(locked_pin_controller());
        bp.focus.current = Some(modal_focus);
        let expected = vec![(Press::A, false)];
        let mut presses = expected.clone();
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let frame = capture_settings_dropdown(&mut bp, ctx, &mut presses, true, true);
                assert!(!frame.blocks_background);
                assert_eq!(presses, expected);
                assert!(!bp.settings.listed_dropdown.closed_this_frame(ctx));
            },
        );
        textures.finish(&mut out);
        assert!(bp.settings.listed_dropdown.mode_preview.is_none());
        assert_eq!(bp.focus.current, Some(modal_focus));
    }

    #[inline(never)]
    fn lock_screen_releases_open_dropdown(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        screen: Rect,
        modal_focus: Id,
    ) {
        // 4. Open listed dropdown covered by lock screen releases input cleanly
        //    without swallowing presses or clobbering modal focus.
        let mut bp = steam_settings_host(ctx, AUDIO);
        let bt_row = Id::unique(("bp-set-row", AUDIO, "audio-bt-profile-card1"));
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let step = keyed_menu_step(
                    [("a2dp".to_owned(), "A2DP".to_owned()), ("hfp".to_owned(), "HFP".to_owned())],
                    Some(0),
                    |_, _, _, _| panic!("fixture must not write audio profile"),
                );
                route_listed_setting_row(&mut bp, ctx, bt_row, "Bluetooth audio profile", "A2DP", true, true, step);
            },
        );
        textures.finish(&mut out);
        assert!(bp.settings.listed_dropdown.is_open());
        bp.pin_controller = Some(locked_pin_controller());
        bp.focus.current = Some(modal_focus);
        let expected = vec![(Press::Move(Dir::Down), false), (Press::A, false)];
        let mut presses = expected.clone();
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let frame = capture_settings_dropdown(&mut bp, ctx, &mut presses, true, true);
                assert!(!frame.blocks_background);
                assert_eq!(presses, expected);
            },
        );
        textures.finish(&mut out);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(modal_focus));
    }

    #[inline(never)]
    fn keyboard_settings_checks_covering_modals(ctx: &egui::Context) {
        // 5. keyboard_settings_root shares the same covering-modal gates.
        let mut bp = steam_settings_host(ctx, KEYBOARD);
        assert!(keyboard_settings_root(&bp));
        bp.pin_controller = Some(locked_pin_controller());
        assert!(!keyboard_settings_root(&bp));
        bp.pin_controller = None;
        bp.launch_dialog = true;
        assert!(!keyboard_settings_root(&bp));
    }

    #[test]
    fn w53_m29k_hotplug_disconnect_falls_back_to_surviving_section_root_row() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let row_rect_a = Rect::from_min_size(pos2(360.0, 120.0), vec2(620.0, 56.0));
        let row_rect_b = Rect::from_min_size(pos2(360.0, 200.0), vec2(620.0, 56.0));

        // 1. AUDIO: open audio-bt-profile-* dropdown, then BT audio device disconnects
        //    so audio-bt-profile-* disappears from rendered rows while root_row_ids
        //    still holds the pre-open snapshot (matching settings_pages.rs early return).
        let bt_profile = Id::unique(("bp-set-row", AUDIO, "audio-bt-profile-bluez_card.aa_bb"));
        let audio_output = Id::unique(("bp-set-row", AUDIO, "audio-output-device"));
        let mut bp = steam_settings_host(&ctx, AUDIO);
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![audio_output, bt_profile];
        bp.settings.last_row_index = Some(1);
        bp.settings.rows_paused = Some(bt_profile);
        let mut audio_time = 0.0;
        let mut drive_audio = |bp: &mut BigPicture, open: bool, bt_present: bool, mut presses: Vec<(Press, bool)>| {
            audio_time += 0.25;
            let mut closed = false;
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(audio_time), ..Default::default() },
                |ui| {
                    let captured = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                    if captured.blocks_background {
                        bp.focus.pause_frame();
                    } else {
                        bp.focus.begin(ui, None, false);
                    }
                    let _ = bp.focus.item(ui, audio_output, row_rect_a, screen, Place::Bar);
                    if bt_present {
                        let _ = bp.focus.item(ui, bt_profile, row_rect_b, screen, Place::Bar);
                        let step = keyed_menu_step(
                            [("a2dp-sink".to_owned(), "A2DP".to_owned()), ("headset".to_owned(), "HFP".to_owned())],
                            Some(0),
                            |_, _, _, _| panic!("fixture must not write audio profile"),
                        );
                        route_listed_setting_row(bp, &ctx, bt_profile, "Bluetooth audio profile", "A2DP", true, open, step);
                    }
                    if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, screen, 1.0, &captured, None) {
                        assert!(pick.is_none());
                        restore_listed_choice(bp, section, row);
                        closed = true;
                    }
                },
            );
            textures.finish(&mut out);
            closed
        };

        assert!(!drive_audio(&mut bp, true, true, vec![]));
        assert!(bp.settings.listed_dropdown.is_open());
        assert!(!drive_audio(&mut bp, false, true, vec![]));
        // Closing while BT row is still present restores exact opener row.
        assert!(!drive_audio(&mut bp, false, true, vec![(Press::B, false)]));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(bt_profile));
        assert_eq!(bp.settings.last_focus, Some(bt_profile));

        // Reopen, then disconnect BT headset: audio-bt-profile-* stops rendering,
        // dropdown closes stale (!fresh), focus falls back to audio-output-device.
        bp.settings.last_row_index = Some(1);
        bp.settings.rows_paused = Some(bt_profile);
        assert!(!drive_audio(&mut bp, true, true, vec![]));
        assert!(!drive_audio(&mut bp, false, true, vec![]));
        assert!(drive_audio(&mut bp, false, false, vec![]));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(audio_output));
        assert_eq!(bp.settings.last_focus, Some(audio_output));
        assert_eq!(bp.settings.last_row_index, None);
        assert_eq!(bp.settings.rows_paused, None);

        // 2. DISPLAY: open disp-resolution dropdown, then external monitor disconnects
        //    so disp-resolution stops rendering -> focus falls back to disp-max-game-resolution.
        let disp_res = Id::unique(("bp-set-row", DISPLAY, "disp-resolution"));
        let disp_cap = Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut bp = steam_settings_host(&ctx, DISPLAY);
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![disp_res, disp_cap];
        let mut disp_time = 10.0;
        let mut drive_display = |bp: &mut BigPicture, open: bool, external_present: bool, mut presses: Vec<(Press, bool)>| {
            disp_time += 0.25;
            let mut closed = false;
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(disp_time), ..Default::default() },
                |ui| {
                    let captured = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                    if captured.blocks_background {
                        bp.focus.pause_frame();
                    } else {
                        bp.focus.begin(ui, None, false);
                    }
                    if external_present {
                        let _ = bp.focus.item(ui, disp_res, row_rect_a, screen, Place::Bar);
                        let step = keyed_menu_step(
                            [("auto".to_owned(), "Automatic".to_owned()), ("1080p60".to_owned(), "1920 x 1080 @ 60.000 Hz".to_owned())],
                            Some(0),
                            |_, _, _, _| panic!("fixture must not write display mode"),
                        );
                        route_listed_setting_row(bp, &ctx, disp_res, "Resolution", "Automatic", true, open, step);
                    }
                    let _ = bp.focus.item(ui, disp_cap, row_rect_b, screen, Place::Bar);
                    if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, screen, 1.0, &captured, None) {
                        assert!(pick.is_none());
                        restore_listed_choice(bp, section, row);
                        closed = true;
                    }
                },
            );
            textures.finish(&mut out);
            closed
        };

        assert!(!drive_display(&mut bp, true, true, vec![]));
        assert!(!drive_display(&mut bp, false, true, vec![]));
        assert!(drive_display(&mut bp, false, false, vec![]));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(disp_cap));
        assert_eq!(bp.settings.last_focus, Some(disp_cap));

        // 3. Pre-render fallback via root_row_ids when bp.focus has no items yet.
        let mut bp = steam_settings_host(&ctx, AUDIO);
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![audio_output];
        restore_listed_choice(&mut bp, AUDIO, bt_profile);
        assert_eq!(bp.focus.current, Some(audio_output));
        assert_eq!(bp.settings.last_focus, Some(audio_output));

        let mut bp = steam_settings_host(&ctx, DISPLAY);
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![disp_cap];
        restore_listed_choice(&mut bp, DISPLAY, disp_res);
        assert_eq!(bp.focus.current, Some(disp_cap));
        assert_eq!(bp.settings.last_focus, Some(disp_cap));

        // 4. mode_preview terminal recovery: ready Kept/Restored keeps disp-resolution,
        //    whereas Replaced or unavailable external output falls back to disp-max-game-resolution.
        let high = dock_profile::OutputMode { width: 1920, height: 1080, mhz: 60000 };
        let ready = external_mode_snapshot(7, high, dock_profile::ModePhase::Confirmed);
        assert_eq!(mode_preview_restore_row(ModePreviewTerminal::Kept, &ready), disp_res);
        assert_eq!(mode_preview_restore_row(ModePreviewTerminal::Restored, &ready), disp_res);
        assert_eq!(mode_preview_restore_row(ModePreviewTerminal::Replaced, &ready), disp_cap);
        assert_eq!(
            mode_preview_restore_row(ModePreviewTerminal::Unverified, &display::unavailable_display_modes()),
            disp_cap,
        );

        let mut bp = steam_settings_host(&ctx, DISPLAY);
        bp.settings.listed_dropdown.mode_preview = Some(active_mode_preview(
            Instant::now() - Duration::from_secs(18),
        ));
        bp.settings.listed_dropdown.context = Some(ctx.clone());
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![disp_res, disp_cap];
        let mut presses = vec![(Press::A, false)];
        let mut out = ctx.run_ui(
            egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() },
            |_| {
                let frame = capture_settings_dropdown(&mut bp, &ctx, &mut presses, true, true);
                assert!(frame.blocks_background);
                assert!(presses.is_empty());
            },
        );
        textures.finish(&mut out);
        assert!(bp.settings.listed_dropdown.mode_preview.is_none());
        assert_eq!(bp.focus.current, Some(disp_cap));
        assert_eq!(bp.settings.last_focus, Some(disp_cap));
    }
}
