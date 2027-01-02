use super::{Buttons, Device, MotionReason, View, details::{Sample, Section, Side}};
use crate::bigpicture::paint;
use crate::bigpicture::steam_skin_settings;
#[cfg(test)]
use crate::bigpicture::steam_skin_switch::ActiveSkin;
use client::pads::gyro::{CalibrationState, GyroBias};
use client::{LiveInput, PadCalibration};
use egui::{Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};
use i18n::t;
use ui::{Theme, widgets as w};

impl super::TestRequest {
    /// Presentation and activation must use the very same captured instance.
    /// Looking up the generation again at paint time could see its replacement.
    pub(in crate::bigpicture::settings) fn wizard_row_presentation(&self) -> (Id, Option<u32>, &str, bool) {
        (self.row_id, self.generation, self.pad.name.as_str(), self.pad.has_gyro)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GyroCalUi {
    pub(super) state: CalibrationState,
    pub(super) progress: f32,
    pub(super) bias: GyroBias,
    pub(super) can_calibrate: bool,
    pub(super) failure: Option<super::MotionFailure>,
}

pub(super) fn gyro_cancelled_label() -> &'static str {
    t!("Calibration cancelled. No new bias was applied.")
}

fn gyro_status_notice(cal: GyroCalUi) -> Option<String> {
    if let Some(failure)=cal.failure {
        return Some(match failure {
            super::MotionFailure::Lost => t!("The selected controller or motion source changed. Select it again."),
            super::MotionFailure::TimedOut => t!("No new stationary motion samples. Retry calibration."),
            super::MotionFailure::Rejected => t!("Gyro calibration could not be verified. Select the controller again."),
        }.into());
    }
    match cal.state {
        CalibrationState::Sampling{collected,target,..} =>
            Some(t!("Keep the controller still · {collected}/{target}",collected=collected,target=target)),
        CalibrationState::Completed if verified_bias_notice(cal).is_some() =>
            Some(t!("Gyro calibrated and verified for this connection.").into()),
        CalibrationState::Cancelled => Some(gyro_cancelled_label().into()),
        _=>None,
    }
}

// The caller populates this only from current-scope backend readback.
// A local sample/candidate, missing source, or nonfinite bias is not a result.
fn verified_bias_notice(cal: GyroCalUi) -> Option<String> {
    let [bx, by, bz] = cal.bias.offset_deg_s;
    (cal.bias.calibrated && [bx, by, bz].iter().all(|v| v.is_finite())).then(|| {
        format!("{} ({bx:+.2}, {by:+.2}, {bz:+.2})", t!("Current gyro bias (°/s)"))
    })
}

fn gyro_action_kind(cal: GyroCalUi) -> u8 {
    if matches!(cal.state, CalibrationState::Sampling{..}) { 0 }
    else if cal.failure.is_some() || matches!(cal.state, CalibrationState::Cancelled) { 1 }
    else { 2 }
}

// Design-space cells between the analog cards (bottom 604) and footer
// actions (top 632); the same transformed geometry is painted at every DPI.
fn gyro_notice_cells(at: Pos2, s: f32, bias: bool) -> (Rect, Option<Rect>) {
    let cell=|x: f32,w: f32| Rect::from_center_size(at+vec2(x,618.)*s,vec2(w,26.)*s);
    if bias { (cell(399.,710.),Some(cell(1000.,472.))) }
    else { (cell(640.,1192.),None) }
}

#[cfg(test)]
#[test]
fn w39_calibration_notice_does_not_mistake_rejected_candidate_for_success() {
    let prior=GyroBias {calibrated:true,offset_deg_s:[0.1,0.2,0.3]};
    let mut ui=GyroCalUi { state:CalibrationState::Sampling{collected:3,target:120,rejected_spikes:2},
        progress:3./120.,bias:prior,can_calibrate:true,failure:None };
    assert_eq!(gyro_status_notice(ui),Some(t!("Keep the controller still · {collected}/{target}",collected=3,target=120)));
    ui.state=CalibrationState::Cancelled;ui.failure=Some(super::MotionFailure::TimedOut);
    assert_eq!(gyro_status_notice(ui).as_deref(),Some(t!("No new stationary motion samples. Retry calibration.")));
    ui.state=CalibrationState::Completed;ui.failure=Some(super::MotionFailure::Rejected);
    assert_eq!(gyro_status_notice(ui).as_deref(),Some(t!("Gyro calibration could not be verified. Select the controller again.")));
    ui.failure=None;ui.bias=GyroBias::default();
    assert!(gyro_status_notice(ui).is_none()); // local state alone is not readback
    ui.bias=prior;
    assert_eq!(gyro_status_notice(ui).as_deref(),Some(t!("Gyro calibrated and verified for this connection.")));
    ui.bias.offset_deg_s[1]=f32::NAN;
    assert!(gyro_status_notice(ui).is_none());
    assert!(verified_bias_notice(ui).is_none());
    ui.bias=prior;
    ui.state=CalibrationState::Cancelled;
    assert_eq!(gyro_status_notice(ui).as_deref(),Some(t!("Calibration cancelled. No new bias was applied.")));
    assert!(verified_bias_notice(ui).is_some()); // prior actual readback is retained
    assert_eq!(gyro_action_kind(ui),1);
    ui.state=CalibrationState::Idle;
    assert_eq!(gyro_action_kind(ui),2);
}

#[derive(Clone, Copy)]
pub(super) struct TestControls {
    pub(super) gyro: Option<GyroCalUi>,
    pub(super) gyro_recovery_at: Option<std::time::Instant>,
    pub(super) can_probe: bool,
    pub(super) probe_count: u32,
    pub(super) probe_interval_ms: Option<u128>,
    pub(super) receipt: super::ProbeReceipt,
}

// Positions in the 1280x720 design canvas. The same transform drives
// rendering, hit testing and the two DPI/skin regression cases below.
const FOOTER_X: [f32; 3] = [235., 640., 1045.];
const FOOTER_Y: f32 = 659.;
const FOOTER_W: f32 = 375.;
const FOOTER_H: f32 = 54.;
const TAB_X: f32 = 700.;
const TAB_STEP: f32 = 148.;
const TAB_W: f32 = 136.;
const TAB_H: f32 = 48.;

fn visual_canvas(max_rect: Rect, clip_rect: Rect) -> Option<(Rect, Pos2, f32)> {
    let visible = max_rect.intersect(clip_rect);
    if !visible.is_finite() || !visible.is_positive() {
        return None;
    }
    let scale = (visible.width() / 1280.0).min(visible.height() / 720.0);
    (scale.is_finite() && scale > 0.0)
        .then(|| (visible, visible.center() - vec2(640., 360.) * scale, scale))
}

fn sanitize_axis(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v.clamp(-1.0, 1.0) * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

fn sanitize_trigger(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v.clamp(0.0, 1.0) * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

fn sanitize_calibration_fraction(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let clamped = v.clamp(0.0, 0.50);
    if clamped == 0.0 { 0.0 } else { clamped }
}

fn sanitize_motion(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = (v.clamp(-999.0, 999.0) * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

fn stick_offset(xy: [f32; 2]) -> Vec2 {
    let v = vec2(sanitize_axis(xy[0]), -sanitize_axis(xy[1]));
    let len = v.length();
    if len.is_finite() && len > 1.0 {
        v / len
    } else if len.is_finite() {
        v
    } else {
        Vec2::ZERO
    }
}

fn format_stick_axes(xy: [f32; 2]) -> String {
    format!("X {:+.2}    Y {:+.2}", sanitize_axis(xy[0]), sanitize_axis(xy[1]))
}

fn format_trigger_pair(raw: f32, cal: f32) -> String {
    format!(
        "{}%  →  {}%",
        (sanitize_trigger(raw) * 100.0).round() as u32,
        (sanitize_trigger(cal) * 100.0).round() as u32,
    )
}

/// The read-only Sample carries validity per axis, not per side. Preserve a
/// known coordinate or trigger reading without manufacturing its missing peer.
fn format_observed_stick_axes(xy: [Option<f32>; 2]) -> String {
    match xy {
        [Some(x), Some(y)] => format_stick_axes([x, y]),
        [None, None] => t!("Unavailable").into(),
        [x, y] => {
            let number = |v: Option<f32>| v.map_or_else(|| "—".into(), |v| format!("{v:+.2}"));
            format!("X {}    Y {}", number(x), number(y))
        }
    }
}

fn format_observed_trigger_pair(trigger: [Option<f32>; 2]) -> String {
    match trigger {
        [Some(raw), Some(cal)] => format_trigger_pair(raw, cal),
        [None, None] => t!("Unavailable").into(),
        [raw, cal] => {
            let percent = |v: Option<f32>| v.map_or_else(|| "—".into(), |v| format!("{:.0}%", v * 100.0));
            format!("{}  →  {}", percent(raw), percent(cal))
        }
    }
}

fn format_motion_axis(v: f32) -> String {
    format!("{:+.1}", sanitize_motion(v))
}

fn device_subtitle(pad: &Device) -> (String, String) {
    let backend = pad.backend.trim();
    let id = match (backend.is_empty(), pad.vendor == 0 && pad.product == 0) {
        (false, true) => backend.to_string(),
        (false, false) => format!("{backend}  ·  {:04X}:{:04X}", pad.vendor, pad.product),
        (true, false) => format!("{:04X}:{:04X}", pad.vendor, pad.product),
        (true, true) => String::new(),
    };
    let name = super::super::pad_details::visible_device_name(&pad.name, &pad.id)
        .unwrap_or_else(|| {
            if pad.name.trim().is_empty() {
                if id.is_empty() { t!("Unknown").into() } else { String::new() }
            } else { t!("Controller").into() }
        });
    (name, id)
}

// The observer already proves and owns this exact bound device. Painting its
// identity is not a new selection or a rebind. Retain the initially selected
// label while awaiting input or displaying a disconnected notice.
fn displayed_device<'a>(initial: &'a Device, view: &'a View) -> &'a Device {
    view.bound.as_deref()
        .filter(|_| !view.disconnected && view.live.is_some())
        .unwrap_or(initial)
}

#[derive(Clone, Copy, Default)]
struct TouchWitness {
    shown: Option<(Id, Rect)>,
    frame: u64,
    // Captured when the pointer goes down, never inferred from the release frame.
    armed: Option<Id>,
    down: bool,
    consumed: Option<u64>,
}

/// A fixed aspect ratio keeps both analog readouts comparable and avoids
/// scrolling the test with the same sticks that are being inspected.
struct Canvas<'a> {
    p: &'a Painter,
    t: &'a Theme,
    steam_skin: bool,
    at: Pos2,
    s: f32,
    text_scale: f32,
    touch_scope: Id,
}

impl Canvas<'_> {
    fn bg_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_CONTENT_BG } else { self.t.bg }
    }
    fn surface_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_ROW_SURFACE } else { self.t.surface }
    }
    fn raised_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_RAIL_ACTIVE_IDLE } else { self.t.raised }
    }
    fn accent_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_ACCENT } else { self.t.accent }
    }
    fn text_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { self.t.text }
    }
    fn text_dim_color(&self) -> Color32 {
        if self.steam_skin { steam_skin_settings::COLOR_TEXT_SECONDARY } else { self.t.text_dim }
    }
    fn card_radius(&self) -> CornerRadius {
        if self.steam_skin { CornerRadius::same(4) } else { paint::radius(18.0 * self.s) }
    }
    fn point(&self, x: f32, y: f32) -> Pos2 {
        self.at + vec2(x, y) * self.s
    }
    fn box_at(&self, x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect::from_center_size(self.point(x, y), vec2(width, height) * self.s)
    }
    // Keep the old widget IDs (keyboard/accessibility focus), but only authorize a touch
    // against the same, completely presented target throughout its down/up gesture.
    fn button(&self, ui: &Ui, rect: Rect, id: Id, enabled: bool) -> (egui::Response, bool) {
        self.button_in_scope(ui, rect, id, enabled, self.touch_scope)
    }

    fn button_in_scope(&self, ui: &Ui, rect: Rect, id: Id, enabled: bool, scope: Id) -> (egui::Response, bool) {
        let enabled = enabled && ui.is_enabled() && rect.is_positive()
            && self.p.clip_rect().contains_rect(rect);
        let hit = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
        let key = id.with(("pad-test-touch", ui.ctx().viewport_id()));
        let frame = ui.ctx().cumulative_frame_nr();
        let primary = egui::PointerButton::Primary;
        let previous = ui.ctx().data(|data| data.get_temp::<TouchWitness>(key)).unwrap_or_default();
        let (pressed, released, down, origin, pos, scrolled, escaped) = ui.input(|i| {
            // A short excursion may still be classified as a click by egui.
            // Scan the ordered events only while the primary contact is down:
            // ordinary hover and PointerGone after a touch-up are not cancellation.
            let mut holding = previous.down;
            let mut escaped = false;
            let mut scrolled = false;
            for event in &i.raw.events {
                match event {
                    egui::Event::PointerButton { pos, button, pressed, .. } if *button == primary => {
                        if holding || *pressed {
                            escaped |= !rect.contains(*pos);
                        }
                        holding = *pressed;
                    }
                    egui::Event::PointerMoved(pos) if holding => escaped |= !rect.contains(*pos),
                    egui::Event::PointerGone if holding => escaped = true,
                    egui::Event::MouseWheel { delta, .. } => scrolled |= *delta != Vec2::ZERO,
                    _ => {}
                }
            }
            (i.pointer.button_pressed(primary), i.pointer.button_released(primary),
                i.pointer.primary_down(), i.pointer.press_origin(), i.pointer.interact_pos(),
                scrolled, escaped)
        });
        let shown = enabled.then_some((self.touch_scope, rect));
        let pointer_clicked = hit.clicked_by(primary);
        let down_on_target = hit.is_pointer_button_down_on();
        let pointer_ok = ui.ctx().data_mut(|data| {
            let before = previous;
            let stable = shown.is_some() && shown == before.shown
                && frame <= before.frame.saturating_add(1);
            let same_down = before.armed == Some(scope);
            let armed = stable && !scrolled && !escaped && if pressed {
                down && !released && down_on_target
                    && origin.is_some_and(|p| rect.contains(p))
            } else {
                down && !released && same_down
            };
            // egui can batch a clean tap into one input frame. An older held contact
            // never borrows that later press to validate its own release.
            let click = pointer_clicked && stable && !scrolled && !escaped && released && before.consumed != Some(frame)
                && (same_down || (pressed && !before.down && !down))
                && pos.is_some_and(|p| rect.contains(p));
            let consumed = if click { Some(frame) } else { before.consumed };
            data.insert_temp(key, TouchWitness { shown, frame, armed: armed.then_some(scope), down, consumed });
            click
        });
        let clicked = enabled && if pointer_clicked { pointer_ok } else { hit.clicked() };
        (hit, clicked)
    }

    fn action(&self, ui: &Ui, id: &'static str, slot: usize, label: &str, enabled: bool) -> bool {
        let cx = FOOTER_X[slot];
        let rect = self.box_at(cx, FOOTER_Y, FOOTER_W, FOOTER_H);
        let (hit, clicked) = self.button(ui, rect, Id::unique(id), enabled);
        let hot = enabled && (hit.hovered() || hit.has_focus());
        let (bg, fg) = if hot && self.steam_skin {
            (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
        } else if hot {
            (self.accent_color(), self.t.on_accent)
        } else {
            (self.raised_color(), if enabled { self.text_color() } else { self.text_dim_color() })
        };
        let radius = if self.steam_skin { CornerRadius::same(4) } else { paint::radius(11. * self.s) };
        self.p.rect_filled(rect, radius, bg);
        self.p.rect_stroke(rect, radius, Stroke::new(1.5 * self.s,
            if hot { self.accent_color() } else { self.t.border }), StrokeKind::Inside);
        self.label_box(rect.shrink2(vec2(10., 3.) * self.s), Align2::CENTER_CENTER, label, fg, 19.);
        clicked
    }

    // Shape actual text in a bounded slot, including the line height of the
    // chosen language/font. Keep the usual position and font when it fits.
    fn label_box(&self, rect: Rect, align: Align2, label: &str, color: Color32, sz: f32) {
        if !rect.is_positive() {
            return;
        }
        let shape = |size| {
            let mut job = egui::text::LayoutJob::simple(
                label.to_owned(), w::font_semibold(size), color, rect.width(),
            );
            job.halign = align.x();
            job.wrap.max_rows = 2;
            job.wrap.overflow_character = Some('…');
            self.p.layout_job(job)
        };
        let size = sz * self.text_scale;
        let mut g = shape(size);
        if g.size().y > rect.height() {
            // Account for glyph metrics/rounding without allowing one cell to
            // draw over its neighbor or into a different touch target.
            g = shape(size * (rect.height() / g.size().y).clamp(0.65, 1.0) * 0.98);
        }
        let p = self.p.with_clip_rect(rect);
        let at = match align.x() {
            egui::Align::Min => egui::pos2(rect.left(), rect.center().y),
            egui::Align::Max => egui::pos2(rect.right(), rect.center().y),
            egui::Align::Center => rect.center(),
        };
        paint::line_galley(&p, at, align, label, g, color);
    }

    fn device_header_width(detail: bool) -> f32 {
        if detail { TAB_X - TAB_W / 2.0 - 44.0 - 18.0 } else { 840.0 }
    }

    fn device_header(&self, pad: &Device, detail: bool) {
        let (name, meta) = device_subtitle(pad);
        let left = 44.0;
        let width = Self::device_header_width(detail);
        let font = w::font_semibold(19.0 * self.text_scale);
        let (name_w, meta_x, meta_w) = if meta.is_empty() {
            (width, left, 0.0)
        } else if name.is_empty() {
            (0.0, left, width)
        } else {
            let gap = 20.0;
            // Reserve the measured identity independently; even an arbitrarily
            // long name cannot elide the exact backend/vendor/product field.
            let meta_w = (paint::text_width(self.p, &meta, font.clone()) / self.s + 4.0)
                .min(width * 0.55);
            let name_w = (paint::text_width(self.p, &name, font) / self.s + 2.0)
                .min(width - meta_w - gap);
            (name_w, left + name_w + gap, meta_w)
        };
        if name_w > 0.0 {
            self.text(left, 88.0, name_w, Align2::LEFT_CENTER, &name, self.text_dim_color(), 19.0);
        }
        if meta_w > 0.0 {
            self.text(meta_x, 88.0, meta_w, Align2::LEFT_CENTER, &meta, self.text_dim_color(), 19.0);
        }
    }

    // Share the readable caption between the button test and calibration.
    // The detail variant must leave the tabs and their touch targets intact.
    // Long names wrap or page without adding a gamepad action.
    fn readable_device_header(&self, ui: &Ui, pad: &Device, detail: bool) {
        let (name, meta) = device_subtitle(pad);
        let left = 44.0;
        let width = Self::device_header_width(detail);
        let font = w::font_semibold(19.0 * self.text_scale);
        let meta_w = if meta.is_empty() { 0.0 } else {
            (paint::text_width(self.p, &meta, font.clone()) / self.s + 4.0).min(width * 0.55)
        };
        let name_w = width - meta_w - if meta_w > 0.0 { 20.0 } else { 0.0 };
        if name.is_empty() || paint::text_width(self.p, &name, font) <= (name_w - 2.0) * self.s {
            self.device_header(pad, detail);
            return;
        }
        let rect = Rect::from_min_size(self.point(left, 66.0), vec2(name_w, 47.0) * self.s);
        let color = self.text_dim_color();
        let shape = |text: &str, size: f32| {
            let mut job = egui::text::LayoutJob::simple(
                text.to_owned(), w::font_semibold(size * self.text_scale), color, rect.width());
            job.wrap.break_anywhere = true;
            self.p.layout_job(job)
        };
        let mut font_size = 19.0;
        let mut galley = shape(&name, font_size);
        for size in [16.0, 14.0] {
            if galley.size().y <= rect.height() { break; }
            font_size = size;
            galley = shape(&name, font_size);
        }
        let mut page = None;
        if galley.size().y > rect.height() {
            // Row text comes from the actual full shaping, not a byte count.
            // One or two measured rows per page with a stable readable font.
            let lines: Vec<_> = galley.rows.iter().map(|row| row.text()).collect();
            let max_height = galley.rows.iter().map(|row| row.rect().height()).fold(0.0_f32, f32::max);
            let per_page = ((rect.height() / max_height.max(1.0)).floor() as usize).clamp(1, 2);
            let count = lines.len().div_ceil(per_page).max(1);
            let stamp = self.touch_scope.with(("button-device-name", &name,
                rect.width().to_bits(), rect.height().to_bits()));
            let now = ui.input(|i| if i.time.is_finite() { i.time } else { 0.0 });
            let start = ui.ctx().data_mut(|data| {
                let start = data.get_temp::<f64>(stamp).unwrap_or(now);
                data.insert_temp(stamp, start);
                start
            });
            let elapsed = (now - start).max(0.0);
            let index = (elapsed / 4.0).floor() as usize % count;
            let shown = lines[index * per_page..(index * per_page + per_page).min(lines.len())].join("\n");
            galley = shape(&shown, font_size);
            page = Some(format!("{}/{}", index + 1, count));
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((4.0 - elapsed % 4.0).max(0.05)));
        }
        let painter = self.p.with_clip_rect(rect);
        let actual = galley.job.text.clone();
        paint::line_galley(&painter, egui::pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER,
            &actual, galley, color);
        // Full sanitized caption is also exposed immediately to pointer/focus
        // help without making the name a test button or a new navigation action.
        ui.interact(rect, self.touch_scope.with("button-device-caption"), egui::Sense::hover())
            .on_hover_text(name.clone());
        if meta_w > 0.0 {
            self.text(left + name_w + 20.0, 88.0, meta_w, Align2::LEFT_CENTER, &meta, color, 19.0);
            if let Some(page) = page {
                self.text(left + name_w + 20.0, 106.0, meta_w, Align2::LEFT_CENTER, &page, color, 13.0);
            }
        }
    }

    fn motion_title(&self, y: f32, label: &str, color: Color32) {
        // The three readings have their own fixed columns, never width traded
        // against or covered by a localized measurement title.
        self.label_box(self.box_at(536.0, y, 190.0, 38.0), Align2::LEFT_CENTER, label, color, 16.0);
    }
    #[allow(clippy::too_many_arguments)]
    fn text(&self, x: f32, y: f32, width: f32, align: Align2, label: &str, color: Color32, sz: f32) {
        paint::line(
            self.p,
            self.point(x, y),
            align,
            label,
            w::font_semibold(sz * self.text_scale),
            color,
            width * self.s,
        );
    }
    fn center(&self, x: f32, y: f32, width: f32, label: &str, color: Color32, sz: f32) {
        self.text(x, y, width, Align2::CENTER_CENTER, label, color, sz);
    }
    fn card(&self, x: f32, y: f32, w: f32, h: f32) {
        self.p
            .rect_filled(self.box_at(x, y, w, h), self.card_radius(), self.surface_color());
    }
    fn key(&self, x: f32, y: f32, width: f32, label: &str, bit: u32, view: &View) {
        let t = self.t;
        let seen = view.seen.0 & bit != 0;
        let on = view.live.as_ref().is_some_and(|l| Buttons::observed(l).0 & bit != 0);
        let accent = self.accent_color();
        let raised = self.raised_color();
        let bg = if on {
            accent
        } else if seen {
            w::mix(raised, accent, 0.16)
        } else {
            raised
        };
        let r = self.box_at(x, y, width, 44.0);
        let key_rad = if self.steam_skin { CornerRadius::same(4) } else { paint::radius(11.0 * self.s) };
        self.p.rect_filled(r, key_rad, bg);
        let color = if on {
            if self.steam_skin { steam_skin_settings::COLOR_FOCUS_TEXT } else { t.on_accent }
        } else if seen {
            self.text_color()
        } else {
            self.text_dim_color()
        };
        self.center(x, y, width - 6.0, label, color, 19.0);
        if seen {
            self.p.circle_filled(
                self.point(x + width * 0.5 - 7.0, y - 15.0),
                2.8 * self.s,
                if on {
                    if self.steam_skin { steam_skin_settings::COLOR_FOCUS_TEXT } else { t.on_accent }
                } else {
                    accent
                },
            );
        }
    }

    fn side_readings(&self, cx: f32, left: bool, readings: Side, global: Option<PadCalibration>) {
        let t = self.t;
        let (label, trigger) = if left { (t!("Left stick"), "LT") } else { (t!("Right stick"), "RT") };
        let deadzone = global.map(|c| sanitize_calibration_fraction(if left { c.left_deadzone } else { c.right_deadzone }));
        let [rz, cal] = readings.trigger;
        self.label_box(self.box_at(cx - 68.0, 156., 162., 46.), Align2::LEFT_CENTER, label, t.text, 23.);
        if let Some(deadzone) = deadzone {
            self.label_box(
                self.box_at(cx + 82.0, 156., 134., 46.),
                Align2::RIGHT_CENTER,
                &format!("{}\n{}", t!("Global settings"),
                    t!("Deadzone {pct}%", pct = (deadzone * 100.).round() as u32)),
                t.text_dim,
                15.,
            );
        }
        let radius = 99. * self.s;
        let center = self.point(cx, 292.);
        self.p.circle_filled(center, radius, t.bg);
        // A per-backend effective profile can differ from these global
        // defaults. LiveInput carries samples, not the thresholds applied to
        // them. Do not paint a ring as if it were this device's readback.
        self.p.circle_stroke(center, radius, Stroke::new(1.6 * self.s, t.border));
        for unit in [vec2(1., 0.), vec2(0., 1.)] {
            self.p.line_segment(
                [center - unit * radius, center + unit * radius],
                Stroke::new(self.s, t.border),
            );
        }
        let marker = |[x, y]: [Option<f32>; 2]| Some(center + stick_offset([x?, y?]) * radius);
        if let Some(active) = marker(readings.calibrated) {
            self.p.line_segment([center, active], Stroke::new(3. * self.s, t.accent));
            self.p.circle_filled(active, 7.5 * self.s, t.accent);
        }
        if let Some(raw) = marker(readings.raw) {
            self.p.circle_stroke(raw, 12. * self.s, Stroke::new(2.4 * self.s, t.text));
        }
        self.p
            .circle_stroke(self.point(cx - 135., 427.), 6. * self.s, Stroke::new(2. * self.s, t.text));
        self.p.circle_filled(self.point(cx - 135., 455.), 6. * self.s, t.accent);
        self.center(cx + 5., 427., 250., &format_observed_stick_axes(readings.raw), t.text_dim, 18.);
        self.center(cx + 5., 455., 250., &format_observed_stick_axes(readings.calibrated), t.text, 19.);
        self.text(cx - 149., 501., 54., Align2::LEFT_CENTER, trigger, t.text, 22.);
        self.text(
            cx + 149.,
            501.,
            235.,
            Align2::RIGHT_CENTER,
            &format_observed_trigger_pair(readings.trigger),
            t.text,
            20.,
        );
        let track = self.box_at(cx, 536., 297., 16.);
        let round = paint::radius(5. * self.s);
        self.p.rect_filled(track, round, t.bg);
        if let Some(rz) = rz.filter(|v| *v > 0.0) {
            self.p.rect_filled(
                Rect::from_min_size(track.min, vec2(track.width() * rz, track.height())),
                round,
                t.text_dim,
            );
        }
        if let Some(cal) = cal.filter(|v| *v > 0.0) {
            self.p.rect_filled(
                Rect::from_min_size(track.min, vec2(track.width() * cal, track.height())),
                round,
                t.accent,
            );
        }
        if let Some(c) = global {
            let threshold = sanitize_calibration_fraction(c.trigger_threshold);
            self.label_box(self.box_at(cx, 575., 306., 42.), Align2::CENTER_CENTER,
                &format!("{} · {}", t!("Global settings"),
                    t!("Threshold {pct}%", pct = (threshold * 100.).round() as u32)),
                t.text_dim, 15.);
        }
    }

    fn buttons(&self, view: &View) {
        self.label_box(self.box_at(640., 132., 396., 25.), Align2::CENTER_CENTER,
            &format!("{} · {}", t!("Buttons"), t!("Raw")), self.text_dim_color(), 16.);
        for (i, (label, bit)) in [("LB", 0x0100), ("L3", 0x0040), ("R3", 0x0080), ("RB", 0x0200)]
            .iter()
            .enumerate()
        {
            self.key(499. + i as f32 * 94., 168., 84., label, *bit, view);
        }
        for (x, y, label, bit) in [
            (538., 229., "↑", 1),
            (487., 279., "←", 4),
            (589., 279., "→", 8),
            (538., 329., "↓", 2),
            (742., 229., "Y", 0x8000),
            (691., 279., "X", 0x4000),
            (793., 279., "B", 0x2000),
            (742., 329., "A", 0x1000),
        ] {
            self.key(x, y, 46., label, bit, view);
        }
        for (i, (label, bit)) in [("View", 0x20), ("Guide", 0x400), ("Menu", 0x10)].iter().enumerate() {
            self.key(515. + 125. * i as f32, 396., 115., label, *bit, view);
        }
        for (i, label) in ["P1", "P2", "P3", "P4"].iter().enumerate() {
            self.key(487. + 60. * i as f32, 454., 53., label, 1 << (18 + i), view);
        }
        self.key(732., 454., 60., "…", Buttons::MISC, view);
        self.key(799., 454., 60., "TP", Buttons::TOUCH, view);
        if let Some(change) = view.live.as_ref().and_then(face_button_change) {
            self.label_box(self.box_at(640., 489., 396., 24.), Align2::CENTER_CENTER,
                &format!("{}: {change}", t!("Button layout")), self.text_dim_color(), 15.);
        }
    }
    fn motion(&self, pad: &Device, l: &LiveInput, reason: &MotionReason, c: PadCalibration) {
        let t = self.t;
        if pad.has_gyro && c.gyro_enabled && l.has_motion {
            for (y, label, values) in [
                (522., t!("Gyroscope (rad/s)"), l.gyro),
                (561., t!("Accelerometer (m/s²)"), l.accel),
            ] {
                self.motion_title(y, label, t.text_dim);
                for (i, val) in values.into_iter().enumerate() {
                    self.center(668. + i as f32 * 62., y, 60., &format_motion_axis(val), t.text, 16.);
                }
            }
        } else if !pad.has_gyro {
            match reason {
                MotionReason::VirtualXbox360 { target_profile } => {
                    let title = t!("Virtual target (Xbox 360) has no motion sensor");
                    if target_profile.is_empty() {
                        self.center(640., 543., 396., title, t.text, 17.);
                    } else {
                        self.center(640., 524., 396., title, t.text, 17.);
                        self.center(
                            640.,
                            558.,
                            396.,
                            &t!("Active target: {target}", target = target_profile),
                            t.text_dim,
                            15.,
                        );
                    }
                }
                MotionReason::HardwareUnavailable => {
                    self.center(
                        640.,
                        543.,
                        396.,
                        t!("Hardware motion sensor unavailable"),
                        t.text_dim,
                        18.,
                    );
                }
            }
        } else {
            let label = if !c.gyro_enabled {
                t!("Motion sensors disabled")
            } else {
                t!("Waiting for motion data…")
            };
            self.center(640., 543., 378., label, t.text_dim, 18.);
        }
    }
}

// Project only a difference this input report actually supplies. The raw
// test history and physical Back/Confirm continue to use their existing mask.
fn face_button_change(live: &LiveInput) -> Option<String> {
    const FACE: u16 = 0xf000;
    let raw = live.raw_buttons & FACE;
    let mapped = live.buttons & FACE;
    if raw == 0 || mapped == 0 || raw == mapped {
        return None;
    }
    let labels = |mask: u16| [(0x1000, "A"), (0x2000, "B"), (0x4000, "X"), (0x8000, "Y")]
        .into_iter().filter_map(|(bit, label)| (mask & bit != 0).then_some(label))
        .collect::<Vec<_>>().join("+");
    Some(format!("{} → {}", labels(raw), labels(mapped)))
}

fn detail_number(value: Option<f32>, digits: usize) -> String {
    value.map_or_else(|| t!("Unavailable").into(), |v| format!("{v:+.digits$}"))
}

fn detail_axes<const N: usize>(values: [Option<f32>; N], digits: usize) -> String {
    ["X", "Y", "Z"].into_iter().zip(values)
        .map(|(axis, value)| format!("{axis} {}", detail_number(value, digits)))
        .collect::<Vec<_>>().join("     ")
}

impl Canvas<'_> {
    fn detail_tabs(&self, ui: &Ui, active: Section, tabs_enabled: bool, motion_capable: bool, scope: Id) -> Option<Section> {
        let mut picked = None;
        for (i, (section, label)) in Section::available(motion_capable).iter().copied().zip([
            t!("General"), t!("Left stick"), t!("Right stick"), t!("Motion sensors"),
        ]).enumerate() {
            let x = TAB_X + i as f32 * TAB_STEP;
            let rect = self.box_at(x, 86.0, TAB_W, TAB_H);
            let enabled = tabs_enabled && ui.is_enabled();
            let (response, clicked) = self.button_in_scope(ui, rect, Id::unique(("calibration-readback-section", i)), enabled, scope);
            let selected = section == active;
            let hot = enabled && (response.hovered() || response.has_focus());
            let color = if hot && self.steam_skin { steam_skin_settings::COLOR_FOCUS_PILL }
                else if selected || hot { self.raised_color() } else { self.surface_color() };
            let fg = if !enabled { self.text_dim_color() }
                else if hot && self.steam_skin { steam_skin_settings::COLOR_FOCUS_TEXT }
                else { self.text_color() };
            self.p.rect_filled(rect, self.card_radius(), color);
            if selected {
                self.p.rect_stroke(rect, self.card_radius(),
                    Stroke::new(2.0 * self.s, self.accent_color()), StrokeKind::Inside);
            }
            self.label_box(rect.shrink2(vec2(6., 3.) * self.s), Align2::CENTER_CENTER, label, fg, 17.0);
            if clicked { picked = Some(section); }
        }
        picked
    }

    fn read_only_motion_summary(&self, sample: Sample, motion_capable: bool,
                                reason: &MotionReason, c: PadCalibration) {
        if !motion_capable {
            match reason {
                MotionReason::VirtualXbox360 { target_profile } => {
                    let label = t!("Virtual target (Xbox 360) has no motion sensor");
                    if target_profile.is_empty() {
                        self.center(640.0, 543.0, 396.0, label, self.text_color(), 17.0);
                    } else {
                        self.center(640.0, 524.0, 396.0, label, self.text_color(), 17.0);
                        self.center(640.0, 558.0, 396.0, &t!("Active target: {target}", target = target_profile),
                            self.text_dim_color(), 15.0);
                    }
                }
                MotionReason::HardwareUnavailable => {
                    self.center(640.0, 543.0, 396.0,
                        t!("Hardware motion sensor unavailable"), self.text_dim_color(), 18.0);
                }
            }
            return;
        }
        if !c.gyro_enabled {
            self.center(640.0, 543.0, 396.0, t!("Motion sensors disabled"), self.text_dim_color(), 17.0);
            return;
        }
        for (y, label, values) in [
            (522.0, t!("Gyroscope (rad/s)"), sample.gyro_rad_s),
            (561.0, t!("Accelerometer (m/s²)"), sample.accel),
        ] {
            self.motion_title(y, label, self.text_dim_color());
            if let Some(values) = values {
                for (i, value) in values.into_iter().enumerate() {
                    let text = value.map_or_else(|| "—".into(), |v| format!("{v:+.1}"));
                    self.center(668.0 + i as f32 * 62.0, y, 60.0, &text, self.text_color(), 16.0);
                }
            } else {
                self.center(730.0, y, 184.0, t!("Unavailable"), self.text_dim_color(), 16.0);
            }
        }
    }

    fn read_only_detail(&self, active: Section, sample: Option<Sample>, motion_capable: bool,
                        view: &View, c: PadCalibration) {
        self.card(640.0, 361.0, 1050.0, 460.0);
        let heading = match active {
            Section::Left => t!("Left stick"),
            Section::Right => t!("Right stick"),
            Section::Sensors => t!("Motion sensors"),
            Section::General => return,
        };
        self.center(640.0, 184.0, 1000.0, heading, self.text_color(), 31.0);
        let line = |y: f32, label: &str, value: &str| {
            self.label_box(self.box_at(362.0, y, 344.0, 55.0), Align2::LEFT_CENTER,
                label, self.text_dim_color(), 22.0);
            self.text(563.0, y, 526.0, Align2::LEFT_CENTER, value, self.text_color(), 22.0);
        };
        if view.disconnected {
            self.center(640.0, 350.0, 970.0,
                t!("Controller disconnected. Return to settings and select it again."), self.text_color(), 24.0);
            return;
        }
        let Some(sample) = sample else {
            self.center(640.0, 350.0, 970.0, t!("Input unavailable"), self.text_color(), 24.0);
            return;
        };
        let (side, deadzone, trigger) = match active {
            Section::Left => (sample.left, c.left_deadzone, "LT"),
            Section::Right => (sample.right, c.right_deadzone, "RT"),
            Section::Sensors => {
                let availability = if !motion_capable {
                    t!("Hardware motion sensor unavailable")
                } else if !c.gyro_enabled {
                    t!("Motion sensors disabled")
                } else {
                    t!("Waiting for motion data…")
                };
                let allow = motion_capable && c.gyro_enabled;
                let gyro = sample.raw_gyro.filter(|_| allow).map(|xyz| detail_axes(xyz, 1));
                let accel = sample.accel.filter(|_| allow).map(|xyz| detail_axes(xyz, 1));
                line(300.0, &format!("{} · {} (°/s)", t!("Raw"), t!("Gyroscope")),
                    gyro.as_deref().unwrap_or(availability));
                line(390.0, t!("Accelerometer (m/s²)"),
                    accel.as_deref().unwrap_or(t!("Unavailable")));
                self.center(640.0, 477.0, 1000.0, t!("Read-only"), self.text_dim_color(), 19.0);
                return;
            }
            Section::General => return,
        };
        let pct = |value: Option<f32>| value.map_or_else(|| t!("Unavailable").into(),
            |v| format!("{:.0}%", v * 100.0));
        line(273.0, t!("Raw"), &detail_axes(side.raw, 2));
        line(337.0, t!("Calibrated"), &detail_axes(side.calibrated, 2));
        line(401.0, trigger, &format!("{}  →  {}", pct(side.trigger[0]), pct(side.trigger[1])));
        self.center(640.0, 484.0, 940.0, &format!("{} · {} · {}", t!("Global settings"),
            t!("Deadzone {pct}%", pct = (deadzone * 100.0).round() as u32),
            t!("Threshold {pct}%", pct = (c.trigger_threshold * 100.0).round() as u32)),
            self.text_dim_color(), 19.0);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_with_gyro(
    ui: &mut Ui,
    t: &Theme,
    user_scale: f32,
    pad: &Device,
    view: &View,
    c: PadCalibration,
    leaving: bool,
    swap: bool,
    controls: Option<TestControls>,
) -> (bool, bool, bool) {
    let scope = (view.host == Some(super::TestOrigin::WizardGyro))
        .then(|| view.gyro_scope.as_ref().map(Id::new)).flatten();
    draw(ui, t, user_scale, pad, view, c, leaving, swap, controls, None, scope).0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_read_only(
    ui: &mut Ui, t: &Theme, user_scale: f32, pad: &Device, view: &View, c: PadCalibration,
    leaving: bool, swap: bool, section: Section, sample: Option<Sample>, motion_capable: bool, tabs_enabled: bool,
) -> (bool, Option<Section>) {
    let ((close, _, _), picked) = draw(ui, t, user_scale, pad, view, c, leaving, swap,
        None, Some((section, sample, motion_capable, tabs_enabled)), None);
    (close, picked)
}

#[allow(clippy::too_many_arguments)]
fn draw(
    ui: &mut Ui, t: &Theme, user_scale: f32, pad: &Device, view: &View, c: PadCalibration,
    leaving: bool, swap: bool, controls: Option<TestControls>, detail: Option<(Section, Option<Sample>, bool, bool)>,
    gyro_contact_scope: Option<Id>,
) -> ((bool, bool, bool), Option<Section>) {
    let wizard_observation = view.host == Some(super::TestOrigin::WizardObserve);
    let lost_wizard = view.disconnected && view.host.is_some_and(super::TestOrigin::pins_instance);
    // The wizard's stick test uses this same renderer, but its selected reader
    // can only observe. An old write/probe receipt does not belong to this visit.
    let show_test_actions = detail.is_none() && !wizard_observation && !lost_wizard;
    let controls = controls.filter(|_| show_test_actions);
    let gyro = controls.and_then(|actions| actions.gyro);
    let c = c.clamped();
    let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx());
    let Some((screen, at, s)) = visual_canvas(ui.max_rect(), ui.clip_rect()) else {
        return ((false, false, false), None);
    };
    let text_scale = if user_scale.is_finite() {
        user_scale.clamp(0.94 * s, 1.08 * s)
    } else {
        s
    };
    let painter = ui.painter().with_clip_rect(screen);
    let d = Canvas {
        p: &painter,
        t,
        steam_skin,
        at,
        s,
        text_scale,
        touch_scope: Id::new((
            pad.id.as_str(), pad.name.as_str(), pad.backend, pad.vendor, pad.product,
            view.bound.as_ref().map(|device| std::sync::Arc::as_ptr(device) as usize),
            // Reused native IDs or Arc allocation addresses cannot carry an
            // earlier touch-down into a fresh root-test visit or stale sample.
            view.button_test_root().then_some((view.button_visit, view.generation,
                view.button_input_revision, view.disconnected, view.live.is_some())),
            detail.map(|(section, _, _, _)| section as u8), swap,
        )),
    };
    let text_col = d.text_color();
    let dim_col = d.text_dim_color();
    let accent_col = d.accent_color();
    d.p.rect_filled(screen, 0, d.bg_color());
    d.label_box(d.box_at(374.0, 43.0, 660.0, 56.0), Align2::LEFT_CENTER,
        t!("Controller input test"), text_col, 34.0);
    if view.button_test_root() {
        // The selected/bound caption remains truthful during a sample lapse;
        // the central waiting/disconnected state never lights old keys.
        let selected = view.bound.as_deref().filter(|_| !view.disconnected).unwrap_or(pad);
        d.readable_device_header(ui, selected, false);
    } else {
        d.readable_device_header(ui, displayed_device(pad, view), detail.is_some());
    }
    // A shoulder round-trip or expired sample can change the reader epoch without
    // painting an intervening frame. Bind tab pointer-down, not the global Close.
    let tab_scope = d.touch_scope.with((view.generation, view.details.as_ref().map(|reader| reader.revision())));
    let detail_controls_available = detail.is_some_and(|(_, sample, _, enabled)|
        enabled && sample.is_some() && !leaving && !view.disconnected);
    let picked = detail.and_then(|(section, _, capable, _)|
        d.detail_tabs(ui, section, detail_controls_available, capable, tab_scope));
    let mut calibrate_clicked = false;
    if let Some((section, sample, capable, _)) = detail.filter(|(section, _, _, _)| *section != Section::General) {
        d.read_only_detail(section, sample, capable, view, c);
    } else if let Some(live) = view.live.as_ref()
        .filter(|_| !view.disconnected && detail.is_none_or(|(_, sample, _, _)| sample.is_some())) {
        d.p.circle_stroke(d.point(951., 47.), 7. * s, Stroke::new(2. * s, text_col));
        d.label_box(d.box_at(1019.0, 47.0, 102.0, 52.0), Align2::LEFT_CENTER, t!("Raw"), dim_col, 18.0);
        d.p.circle_filled(d.point(1081., 47.), 7. * s, accent_col);
        d.label_box(d.box_at(1171.0, 47.0, 146.0, 52.0), Align2::LEFT_CENTER,
            t!("Calibrated"), text_col, 18.0);
        d.card(222., 362., 360., 484.);
        d.card(1058., 362., 360., 484.);
        d.card(640., 362., 436., 484.);
        if let Some((_, Some(sample), capable, _)) = detail {
            // Use the current validity projection for both the markers and
            // numbers. A missing trigger doesn't erase a live stick, and a
            // missing coordinate can't be drawn as a zero (or an old dot).
            for (center, left, side, label) in [
                (222.0, true, sample.left, t!("Left stick")),
                (1058.0, false, sample.right, t!("Right stick")),
            ] {
                if !side.complete() && side.raw.iter().chain(&side.calibrated)
                    .chain(&side.trigger).all(Option::is_none) {
                    d.center(center, 156.0, 306.0, label, text_col, 23.0);
                    d.center(center, 362.0, 306.0, t!("Unavailable"), dim_col, 18.0);
                } else {
                    d.side_readings(center, left, side, Some(c));
                }
            }
            d.buttons(view);
            d.read_only_motion_summary(sample, capable, &view.motion_reason, c);
        } else {
            // The rounded button/motion snapshot cannot prove an analog zero.
            let [left, right] = view.analog.unwrap_or_default();
            // Global defaults are optional reference text, not the applied
            // calibration of the selected input report.
            let global = (!view.host.is_some_and(super::TestOrigin::pins_instance)).then_some(c);
            d.side_readings(222., true, left, global);
            d.side_readings(1058., false, right, global);
            d.buttons(view);
            d.motion(pad, live, &view.motion_reason, c);
        }
        if let Some(cal_ui) = gyro
            && matches!(cal_ui.state, CalibrationState::Sampling { .. }) {
            let bar = d.box_at(640., 590., 360., 14.);
            let bar_rad = if steam_skin { CornerRadius::same(4) } else { paint::radius(6. * s) };
            d.p.rect_filled(bar, bar_rad, d.bg_color());
            let frac = if cal_ui.progress.is_finite() { cal_ui.progress.clamp(0.0, 1.0) } else { 0.0 };
            if frac > 0.0 {
                d.p.rect_filled(
                    Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height())),
                    bar_rad,
                    accent_col,
                );
            }
        }
    } else {
        let message = if view.disconnected {
            t!("Controller disconnected. Return to settings and select it again.")
        } else {
            t!("Waiting for controller data…")
        };
        d.center(640., 356., 1160., message, text_col, 27.);
    }
    // Hold the same action ID and screen position while sampling, awaiting
    // input, or showing a failure. Requiring a new touch witness when the
    // action meaning changes prevents an old Calibrate tap clicking Retry.
    if let Some(cal_ui) = gyro
        && (pad.has_gyro || cal_ui.can_calibrate || cal_ui.failure.is_some()
            || matches!(cal_ui.state, CalibrationState::Sampling { .. })) {
        let kind=gyro_action_kind(cal_ui);
        let action=match kind {
            0 => t!("Calibrating…"),
            1 => t!("Retry"),
            _ => t!("Calibrate Gyro Zero-Drift"),
        };
        let gyro_canvas=Canvas {
            p:d.p,t:d.t,steam_skin:d.steam_skin,at:d.at,s:d.s,text_scale:d.text_scale,
            touch_scope:d.touch_scope.with((kind,cal_ui.failure.map(|reason| match reason {
                super::MotionFailure::Lost => 0u8,
                super::MotionFailure::TimedOut => 1,
                super::MotionFailure::Rejected => 2,
            }), gyro_contact_scope)),
        };
        calibrate_clicked=gyro_canvas.action(ui,"calibrate-gyro-drift",0,action,
            kind!=0 && cal_ui.can_calibrate && !leaving && view.live.is_some());
    }
    let gyro_notice=gyro.and_then(gyro_status_notice);
    let notice = if lost_wizard && view.gyro_sampling_disconnected {
        gyro_cancelled_label()
    } else if lost_wizard {
        "" // The body already instructs the user to reselect; there is no selected input to release.
    } else if leaving {
        t!("Release the controls and center the sticks to return.")
    } else if detail.is_some() {
        t!("Read-only")
    } else if let Some(status)=gyro_notice.as_deref() {
        status
    } else if gyro.is_some_and(|cal|pad.has_gyro && !cal.can_calibrate) {
        t!("Waiting for live motion input")
    } else if c.nintendo_layout {
        t!("Showing input before Nintendo button remapping.")
    } else {
        t!("A dot marks each button you have pressed. No settings will change.")
    };
    if gyro.is_some() && detail.is_none() && (pad.has_gyro || gyro_notice.is_some()) {
        let bias=if leaving {None} else {gyro.and_then(verified_bias_notice)};
        let (message_rect,bias_rect)=gyro_notice_cells(d.at,d.s,bias.is_some());
        d.label_box(message_rect,Align2::LEFT_CENTER,notice,dim_col,16.);
        if let Some((bias_rect,bias))=bias_rect.zip(bias.as_deref()) {
            d.label_box(bias_rect,Align2::CENTER_CENTER,bias,dim_col,16.);
        }
    } else {
        d.text(44., 619., 1192., Align2::LEFT_CENTER, notice, dim_col, 16.);
    }
    let (receipt, can_probe) = controls.map(|a| (a.receipt, a.can_probe))
        .unwrap_or((super::ProbeReceipt::NoEndpoint, false));
    let probe_label = format!("Y · {}", t!("Test vibration"));
    let rumble_clicked = show_test_actions
        && d.action(ui, "pad-test-vibration", 1, &probe_label, can_probe && !leaving);
    if detail_controls_available {
        d.center(640.0, FOOTER_Y, 369.0, "LB / RB", dim_col, 20.0);
    } else if wizard_observation && !lost_wizard {
        d.center(640.0, FOOTER_Y, 369.0, t!("Read-only"), dim_col, 20.0);
    }
    // Keep the receipt's subject clear even for short localized values like "Off".
    let (count, interval) = controls.map(|c| (c.probe_count, c.probe_interval_ms)).unwrap_or_default();
    // Keep the sequence before the potentially lengthy driver receipt so it survives clipping.
    let sequence = super::probe_label(t!("Vibration test").to_owned(), count, interval);
    if show_test_actions {
        d.center(640., 703., 1180., &format!("{sequence}: {}", receipt.label()), dim_col, 17.);
    }
    let button = if swap { "A" } else { "B" };
    let recovery = controls.and_then(|actions| actions.gyro_recovery_at);
    let close_clicked = if let Some(at) = recovery {
        // Returning was disabled. Its old contact cannot activate the newly
        // offered Back target, nor can one from a different recovery window.
        let recovery_button = Canvas {
            touch_scope: d.touch_scope.with(("gyro-exit-recovery", at, view.wizard_input_revision)),
            ..d
        };
        recovery_button.action(ui, "close-controller-test", 2, t!("Back"), true)
    } else {
        let label = if leaving {
            t!("Returning…").to_string()
        } else {
            t!("Hold {button} to return", button = button)
        };
        d.action(ui, "close-controller-test", 2, &label, !leaving)
    };
    ((close_clicked, calibrate_clicked, rumble_clicked), picked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{Context, FontDefinitions, FontFamily, RawInput};

    fn test_context() -> Context {
        let ctx = Context::default();
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(ui::widgets::font_semibold(14.).family, fallback);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn three_real_footer_hitboxes_fit_in_both_skins_at_native_and_scaled_dpi() {
        let pad = Device { id: "fixture".into(), name: "Pad".into(), backend: "SDL3",
            vendor: 1, product: 2, has_gyro: true };
        let view = View { live: Some(LiveInput { has_motion: true, ..Default::default() }),
            ..Default::default() };
        let controls = TestControls {
            gyro_recovery_at: None,
            gyro: Some(GyroCalUi { state: CalibrationState::Idle, progress: 0.0, failure: None,
                bias: GyroBias::default(), can_calibrate: true }),
            can_probe: true, probe_count: 2, probe_interval_ms: Some(600), receipt: super::super::ProbeReceipt::Unverified,
        };
        for skin in [None, Some(ActiveSkin::AuroraDefault), Some(ActiveSkin::SteamGameMode)] {
            for (width, height, dpi) in [(1280., 720., 1.), (1280., 720., 1.5), (1920., 1080., 1.5)] {
                let ctx = test_context();
                let mut textures = FrameTextures::default();
                if let Some(skin) = skin {
                    crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, skin);
                }
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(width / dpi, height / dpi));
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    assert_eq!(draw_with_gyro(ui, &Theme::default(), 1., &pad, &view,
                        PadCalibration::default(), false, false, Some(controls)), (false, false, false));
                });
                textures.finish(&mut out);
                // Inspect registered interactions, not a second copy of the geometry formula.
                let rects = ["calibrate-gyro-drift", "pad-test-vibration", "close-controller-test"]
                    .map(|id| ctx.read_response(Id::unique(id)).expect("live Canvas action").rect);
                assert!(rects.iter().all(|r| r.is_positive() && screen.contains_rect(*r)));
                for (i, rect) in rects.iter().enumerate() {
                    assert!(rects[i + 1..].iter().all(|other| !rect.intersects(*other)));
                }
            }
        }
    }

    #[test]
    fn w44_gyro_retry_remains_the_same_visible_slot_during_sampling_and_readback() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(720.,480.));
        let pad=Device {id:"gyro-fixture".into(),name:"Synthetic pad".into(),backend:"SDL3",
            vendor:1,product:2,has_gyro:true};
        let view=View {live:Some(LiveInput {has_motion:true,..Default::default()}),..Default::default()};
        let mut controls=TestControls {
            gyro_recovery_at: None,
            gyro:Some(GyroCalUi {state:CalibrationState::Idle,progress:0.,failure:None,
                bias:GyroBias {calibrated:true,offset_deg_s:[0.1,0.2,0.3]},can_calibrate:true}),
            can_probe:false,probe_count:0,probe_interval_ms:None,receipt:super::super::ProbeReceipt::NoEndpoint,
        };
        let ctx=test_context();
        let mut textures = FrameTextures::default();
        let mut prior=None;
        for (state, failure, can_calibrate, clickable) in [
            (CalibrationState::Idle, None, true, true),
            (CalibrationState::Sampling { collected: 3, target: 120, rejected_spikes: 0 }, None, true, false),
            (CalibrationState::Cancelled, Some(super::super::MotionFailure::TimedOut), false, false),
            (CalibrationState::Cancelled, Some(super::super::MotionFailure::TimedOut), true, true),
        ] {
            let cal=controls.gyro.as_mut().unwrap();
            cal.state=state;cal.failure=failure;cal.can_calibrate=can_calibrate;
            let mut out=ctx.run_ui(RawInput {screen_rect:Some(screen),..Default::default()},|ui|{
                assert_eq!(draw_with_gyro(ui,&Theme::default(),1.5,&pad,&view,PadCalibration::default(),
                    false,false,Some(controls)),(false,false,false));
                let (_,at,s)=visual_canvas(ui.max_rect(),ui.clip_rect()).unwrap();
                let (status,bias)=gyro_notice_cells(at,s,true);
                let bias=bias.unwrap();
                assert!(screen.contains_rect(status) && screen.contains_rect(bias));
                assert!(!status.intersects(bias));
            });
            textures.finish(&mut out);
            // Sampling keeps the label in place but must retire the old click
            // immediately. Retry can reclaim it only after live input returns.
            let widget = crate::test_textures::last_pass_widget(&ctx, Id::unique("calibrate-gyro-drift"))
                .expect("gyro action stays registered in every phase");
            let rect = widget.rect;
            assert!(widget.visible && rect.is_positive() && screen.contains_rect(rect));
            assert_eq!(widget.interact_rect, rect);
            assert_eq!(widget.enabled && widget.sense.senses_click(), clickable);
            if let Some(prior)=prior { assert_eq!(rect,prior); }
            prior=Some(rect);
        }
    }

    #[test]
    fn m38s_calibration_frame_same_id_action_scope() {
        // This is a synthetic renderer entry, not a claim that the actual
        // service publishes Idle -> TimedOut in one frame. The exact same
        // gamepad, bound instance, view, source and geometry survive it.
        let ctx = test_context();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.,480.));
        let pad = Device { id:"m38s-same-pad".into(), name:"Synthetic gamepad".into(),
            backend:"SDL3", vendor:1, product:2, has_gyro:true };
        let view = View { bound:Some(std::sync::Arc::new(pad.clone())),
            live:Some(LiveInput {has_motion:true,..Default::default()}), ..Default::default() };
        let idle = GyroCalUi {state:CalibrationState::Idle,progress:0.,bias:GyroBias::default(),
            can_calibrate:true,failure:None};
        let retry = GyroCalUi {state:CalibrationState::Cancelled,
            failure:Some(super::super::MotionFailure::TimedOut),..idle};
        let sampling_end = GyroCalUi {state:CalibrationState::Sampling {
            collected:119,target:120,rejected_spikes:0},progress:119./120.,..idle};
        let unavailable = GyroCalUi {can_calibrate:false,..retry};
        let id = Id::unique("calibrate-gyro-drift");
        let mut prior = None;
        let mut time = 0.0;
        let mut frame = |label: &str, cal:GyroCalUi, leaving:bool,
            events:Vec<egui::Event>, clickable:bool, actions:(bool,bool,bool)| {
            let controls = TestControls {gyro_recovery_at:None,gyro:Some(cal),
                can_probe:true,probe_count:2,probe_interval_ms:Some(600),
                receipt:super::super::ProbeReceipt::Unverified};
            let mut actual = (false,false,false);
            let mut out = ctx.run_ui(RawInput {focused:true,screen_rect:Some(screen),
                time:Some(time),events,..Default::default()}, |ui| {
                ui.set_clip_rect(screen);
                actual=draw_with_gyro(ui,&Theme::default(),1.5,&pad,&view,
                    PadCalibration::default(),leaving,false,Some(controls));
            });
            textures.finish(&mut out); // Every frame consumes the same real cache first.
            time+=0.05;
            let widget=crate::test_textures::last_pass_widget(&ctx,id)
                .expect("same actual calibration widget in every completed pass");
            assert!(widget.visible && widget.rect.is_positive() && screen.contains_rect(widget.rect),"{label}");
            assert_eq!(widget.interact_rect,widget.rect,"{label}: no clipped/shifted target");
            assert_eq!(widget.enabled && widget.sense.senses_click(),clickable,"{label}: actual click eligibility");
            if !clickable {assert!(!widget.sense.senses_click(),"{label}: hover-only widget");}
            if let Some(rect)=prior {assert_eq!(widget.rect,rect,"{label}: exact same rectangle");}
            prior=Some(widget.rect);
            // In particular, the first enabled -> enabled inverse must fail
            // if the action-kind/failure components are removed from scope.
            assert_eq!(actual,actions,"{label}: close/calibrate/rumble");
            let key=id.with(("pad-test-touch",ctx.viewport_id()));
            let witness=ctx.data(|data|data.get_temp::<TouchWitness>(key))
                .expect("real pointer witness produced by Canvas");
            if leaving {
                for id in ["close-controller-test","pad-test-vibration"] {
                    let row=crate::test_textures::last_pass_widget(&ctx,Id::unique(id))
                        .expect("actual leaving footer target");
                    assert!(row.visible && !row.sense.senses_click(),"{label}: leaving {id} disabled");
                }
            }
            (widget.rect,witness)
        };
        let zero=(false,false,false);
        let only_calibrate=(false,true,false);
        let (rect,_) = frame("Idle visible",idle,false,vec![],true,zero);
        let (_,stable_idle)=frame("Idle stable",idle,false,vec![],true,zero);
        let pos=rect.center();
        let event=|pressed|vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed,
                modifiers:egui::Modifiers::NONE},
        ];

        let (_,idle_down)=frame("Idle down",idle,false,event(true),true,zero);
        assert_eq!(idle_down.shown,stable_idle.shown);
        assert!(idle_down.down && idle_down.armed.is_some(),"the actual enabled Idle down was armed");
        // No idle or disabled pass between down and the next enabled Retry.
        let (_,old_release)=frame("enabled Idle -> enabled TimedOut Retry release",
            retry,false,event(false),true,zero);
        assert_eq!(idle_down.frame.checked_add(1),Some(old_release.frame));
        assert!(old_release.shown.is_some() && old_release.shown!=idle_down.shown
            && !old_release.down && old_release.armed.is_none(),"same ID/rect, different action scope");
        let (_,fresh_retry_down)=frame("fresh Retry down",retry,false,event(true),true,zero);
        assert!(fresh_retry_down.down && fresh_retry_down.armed.is_some());
        assert_eq!(fresh_retry_down.shown,old_release.shown);
        let (_,fresh_retry_up)=frame("fresh Retry release once",retry,false,event(false),true,only_calibrate);
        assert_eq!(fresh_retry_up.consumed,Some(fresh_retry_up.frame));
        frame("Retry neutral",retry,false,vec![],true,zero);

        let (_,held)=frame("another Retry down",retry,false,event(true),true,zero);
        assert!(held.down && held.armed.is_some());
        let (_,sample)=frame("last sampling frame 119/120, held without new input",
            sampling_end,false,vec![],false,zero);
        assert!(sample.down && sample.shown.is_none() && sample.armed.is_none());
        let (_,failed)=frame("TimedOut unavailable hover-only, held without new input",
            unavailable,false,vec![],false,zero);
        assert!(failed.down && failed.shown.is_none() && failed.armed.is_none());
        let (_,recovered_release)=frame("Retry usable again, old release",
            retry,false,event(false),true,zero);
        assert!(recovered_release.shown.is_some() && !recovered_release.down
            && recovered_release.armed.is_none());
        let (_,new_down)=frame("recovered fresh down",retry,false,event(true),true,zero);
        assert!(new_down.down && new_down.armed.is_some());
        let (_,new_up)=frame("recovered fresh release once",retry,false,event(false),true,only_calibrate);
        assert_eq!(new_up.consumed,Some(new_up.frame));
        frame("recovered neutral",retry,false,vec![],true,zero);

        let (_,exit_down)=frame("Retry down before leaving",retry,false,event(true),true,zero);
        assert!(exit_down.down && exit_down.armed.is_some());
        let (_,leaving)=frame("leaving, held without input",retry,true,vec![],false,zero);
        assert!(leaving.down && leaving.shown.is_none() && leaving.armed.is_none());
        let (_,exit_release)=frame("leaving old release",retry,true,event(false),false,zero);
        assert!(!exit_release.down && exit_release.armed.is_none());
    }


    #[test]
    fn m47f_calibration_contact_that_leaves_target_cannot_activate_on_return() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 360.));
        let pad = Device { id: "m47f-bound".into(), name: "Synthetic controller".into(),
            backend: "SDL3", vendor: 1, product: 2, has_gyro: true };
        let view = View { bound: Some(std::sync::Arc::new(pad.clone())),
            live: Some(LiveInput { has_motion: true, ..Default::default() }),
            ..Default::default() };
        let controls = TestControls {
            gyro: Some(GyroCalUi { state: CalibrationState::Idle, progress: 0.0,
                bias: GyroBias::default(), can_calibrate: true, failure: None }),
            gyro_recovery_at: None, can_probe: false, probe_count: 0, probe_interval_ms: None,
            receipt: super::super::ProbeReceipt::NoEndpoint,
        };
        for scale in [1.0, 1.5] {
            let ctx = test_context();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            let mut time = 0.0;
            let mut frame = |events| {
                let mut actions = (false, false, false);
                let mut out = ctx.run_ui(RawInput { focused: true, screen_rect: Some(screen),
                    time: Some(time), events, ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    actions = draw_with_gyro(ui, &Theme::default(), scale, &pad, &view,
                        PadCalibration::default(), false, false, Some(controls));
                });
                textures.finish(&mut out);
                time += 0.05;
                let widget = crate::test_textures::last_pass_widget(
                    &ctx, Id::unique("calibrate-gyro-drift")).expect("real calibration target");
                assert!(widget.visible && widget.sense.senses_click()
                    && screen.contains_rect(widget.rect));
                (actions, widget.rect)
            };
            let none = (false, false, false);
            let (_, rect) = frame(vec![]);
            let inside = egui::pos2(rect.center().x, rect.top() + 1.0);
            let outside = egui::pos2(inside.x, rect.top() - 1.0);
            let button = |pressed| egui::Event::PointerButton { pos: inside,
                button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            let press = || vec![egui::Event::PointerMoved(inside), button(true)];
            // The native seat projects touch-up as Primary release, then PointerGone.
            let release = || vec![egui::Event::PointerMoved(inside), button(false),
                egui::Event::PointerGone];
            assert_eq!(frame(press()).0, none);
            assert_eq!(frame(vec![egui::Event::PointerMoved(outside)]).0, none);
            assert_eq!(frame(release()).0, none, "drag-out across completed frames");
            assert_eq!(frame(press()).0, none);
            assert_eq!(frame(vec![egui::Event::PointerMoved(outside),
                egui::Event::PointerMoved(inside), button(false), egui::Event::PointerGone]).0, none,
                "drag-out coalesced with the release");
            assert_eq!(frame(press()).0, none);
            assert_eq!(frame(release()).0, (false, true, false), "fresh in-bounds tap");
            assert_eq!(frame(vec![]).0, none);
            assert_eq!(frame(vec![egui::Event::PointerMoved(outside),
                egui::Event::PointerMoved(inside), button(true), button(false),
                egui::Event::PointerGone]).0, (false, true, false),
                "outside hover before a batched tap and Gone after up are harmless");
        }
    }


    #[test]
    fn m47f_small_calibration_frame_paints_progress_and_disconnect_cancel_notice() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 360.));
        let pad = Device { id: "m47f-progress".into(), name: "Synthetic controller".into(),
            backend: "SDL3", vendor: 1, product: 2, has_gyro: true };
        let view = View { host: Some(super::super::TestOrigin::WizardGyro),
            bound: Some(std::sync::Arc::new(pad.clone())),
            live: Some(LiveInput { has_motion: true, ..Default::default() }),
            ..Default::default() };
        let lost = View { disconnected: true, bound: None, live: None,
            gyro_sampling_disconnected: true, ..view.clone() };
        let controls = TestControls {
            gyro: Some(GyroCalUi { state: CalibrationState::Sampling {
                collected: 30, target: 120, rejected_spikes: 0 }, progress: 0.25,
                bias: GyroBias::default(), can_calibrate: true, failure: None }),
            gyro_recovery_at: None, can_probe: false, probe_count: 0, probe_interval_ms: None,
            receipt: super::super::ProbeReceipt::NoEndpoint,
        };
        let expected_sampling = gyro_status_notice(controls.gyro.unwrap()).unwrap();
        for (scale, dpi) in [(1., 1.), (1.5, 1.5)] {
            let ctx = test_context();
            ctx.set_pixels_per_point(dpi);
            let theme = Theme::default();
            let mut textures = FrameTextures::default();
            for (view, expected, fraction) in [(&view, expected_sampling.as_str(), 0.25),
                (&lost, gyro_cancelled_label(), 0.0)] {
                let mut bar = Rect::NOTHING;
                let mut actions = (false, false, false);
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(screen);
                        let (_, at, s) = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap();
                        bar = Rect::from_center_size(at + vec2(640., 590.) * s, vec2(360., 14.) * s);
                        actions = draw_with_gyro(ui, &theme, scale, &pad, view,
                            PadCalibration::default(), false, false, Some(controls));
                    });
                textures.finish(&mut out);
                assert_eq!(actions, (false, false, false));
                let notice = out.shapes.iter().find(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == expected)
                }).expect("calibration status was actually painted");
                assert!(notice.clip_rect.contains_rect(notice.shape.visual_bounding_rect()));
                let fill = Rect::from_min_size(bar.min, vec2(bar.width() * 0.25, bar.height()));
                assert_eq!(out.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == fill && rect.fill == theme.accent)
                }), fraction > 0.);
                let back = crate::test_textures::last_pass_widget(&ctx, Id::unique("close-controller-test"))
                    .expect("back available during calibration and disconnect");
                assert!(back.visible && back.sense.senses_click() && screen.contains_rect(back.rect));
            }
        }
    }

    #[test]
    fn w53_gyro_wizard_calibrate_touch_rejects_reopened_scope_same_rect() {
        use client::pads::{GyroReportSource, GyroReportStamp};
        let pad = Device { id: "w53-gyro-contact".into(),
            name: "Manette de démonstration, vérification du mouvement et calibrage".into(),
            backend: "SDL3", vendor: 1, product: 2, has_gyro: true };
        let now = std::time::Instant::now();
        let mut view = View {
            host: Some(super::super::TestOrigin::WizardGyro),
            bound: Some(std::sync::Arc::new(pad.clone())),
            live: Some(LiveInput { has_motion: true, ..Default::default() }),
            ..Default::default()
        };
        let controls = TestControls {
            gyro_recovery_at: None,
            gyro: Some(GyroCalUi { state: CalibrationState::Idle, progress: 0.0,
                failure: None, bias: GyroBias::default(), can_calibrate: true }),
            can_probe: false, probe_count: 0, probe_interval_ms: None,
            receipt: super::super::ProbeReceipt::NoEndpoint,
        };
        for scale in [1.0, 1.5] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280. / scale, 720. / scale));
            let clipped = Rect::from_min_max(screen.min, egui::pos2(screen.max.x * 0.5, screen.max.y));
            let mut render = |clip: Rect, generation: u64, report: u64, events| {
                view.gyro_report = Some(GyroReportStamp { source: GyroReportSource::SdlDevice,
                    generation: 7, timestamp_ns: report, received_at: now });
                // Synthetic display witnesses only. A real production frame
                // derives this Id from the opaque backend scope, not the report.
                let witness = Id::new((pad.id.as_str(), generation));
                let mut result = (false, false, false);
                let mut output = ctx.run_ui(RawInput { focused: true, screen_rect: Some(screen),
                    events, ..Default::default() }, |ui| {
                    ui.set_clip_rect(clip);
                    result = draw(ui, &Theme::default(), scale, &pad, &view,
                        PadCalibration::default(), false, false, Some(controls), None, Some(witness)).0;
                });
                textures.finish(&mut output);
                result.1
            };
            let id = Id::unique("calibrate-gyro-drift");
            let event = |pos, pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
            ];
            assert!(!render(screen, 1, 1, vec![]));
            let rect = ctx.read_response(id).unwrap().rect;
            let point = rect.center();
            assert!(screen.contains_rect(rect));
            assert!(!render(screen, 1, 2, event(point, true)));
            // The reader closed and reopened between UI paints. There was
            // no disabled frame and both rendered rectangles are identical.
            assert!(!render(screen, 2, 3, event(point, false)));
            assert_eq!(ctx.read_response(id).unwrap().rect, rect);
            assert!(!render(screen, 2, 4, event(point, true)));
            assert!(render(screen, 2, 5, event(point, false)), "same scope admits one new tap");
            assert!(!render(screen, 2, 6, vec![]));
            assert!(!render(screen, 2, 7, event(point, true)));
            assert!(!render(clipped, 2, 8, event(point, false)));
        }
    }

    #[test]
    fn w37_pad_locale_slots_keep_metadata_and_actions_inside_visible_clip() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let clip = Rect::from_min_max(egui::pos2(113., 49.), egui::pos2(1061., 603.));
        let pad = Device {
            id: "fixture-long-display".into(),
            name: "Manette de précision pour jeu en configuration haute définition ".repeat(12),
            backend: "SDL3", vendor: 0x045E, product: 0x028E, has_gyro: true,
        };
        let footer_label = "Calibrer soigneusement la dérive du gyroscope";
        for scale in [1., 1.25, 1.5, 1.42, f32::NAN] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            let mut footer_text_box = Rect::NOTHING;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                let (_, at, s) = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap();
                let painter = ui.painter().with_clip_rect(clip);
                let theme = Theme::default();
                let d = Canvas {
                    p: &painter, t: &theme, steam_skin: true, at, s,
                    text_scale: if scale.is_finite() { scale.clamp(0.94 * s, 1.08 * s) } else { s },
                    touch_scope: Id::new("fixture-long-display"),
                };
                d.device_header(&pad, true);
                d.motion_title(522., "Capteurs de mouvement et accéléromètre (m/s²)", d.text_dim_color());
                d.action(ui, "calibrate-gyro-drift", 0, footer_label, true);
                footer_text_box = d.box_at(FOOTER_X[0], FOOTER_Y, FOOTER_W, FOOTER_H)
                    .shrink2(vec2(10., 3.) * s);
            });
            textures.finish(&mut out);
            let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((shape.clip_rect, text)),
                _ => None,
            }).collect::<Vec<_>>();
            let text_rect = |t: &egui::epaint::TextShape| {
                Rect::from_min_size(t.pos + t.galley.rect.min.to_vec2(), t.galley.size())
            };
            let (_, name) = texts.iter().find(|(_, t)| t.galley.text() == pad.name.trim()).unwrap();
            let (_, meta) = texts.iter().find(|(_, t)| t.galley.text() == "SDL3  ·  045E:028E").unwrap();
            assert!(name.galley.elided && !meta.galley.elided);
            assert!(text_rect(name).right() < text_rect(meta).left());
            let (ink_clip, footer) = texts.iter().find(|(_, t)| t.galley.text() == footer_label).unwrap();
            assert_eq!(footer.galley.rows.len(), 2);
            assert!(!footer.galley.elided);
            assert!(footer_text_box.expand(1.).contains_rect(text_rect(footer)));
            assert_eq!(*ink_clip, footer_text_box);
            let hit = ctx.read_response(Id::unique("calibrate-gyro-drift")).unwrap().rect;
            assert!(clip.contains_rect(hit) && hit.contains_rect(footer_text_box));
        }
        assert!(visual_canvas(screen, Rect::NOTHING).is_none());
    }

    #[test]
    fn w37_pad_calibration_pointer_requires_the_same_visible_position_and_device() {
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let after_scroll = Rect::from_min_max(egui::pos2(8., 3.), egui::pos2(1276., 711.));
        let initial = Device { id: "fixture-A".into(), name: "Same display caption".into(),
            backend: "SDL3", vendor: 1, product: 2, has_gyro: true };
        let next = Device { id: "fixture-B".into(), ..initial.clone() };
        let view = View { live: Some(LiveInput { has_motion: true, ..Default::default() }), ..Default::default() };
        let controls = TestControls {
            gyro_recovery_at: None,
            gyro: Some(GyroCalUi { state: CalibrationState::Idle, progress: 0.0, failure: None,
                bias: GyroBias::default(), can_calibrate: true }),
            can_probe: false, probe_count: 0, probe_interval_ms: None,
            receipt: super::super::ProbeReceipt::NoEndpoint,
        };
        let mut render = |clip: Rect, pad: &Device, events| {
            let mut result = (false, false, false);
            let mut output = ctx.run_ui(RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                |ui| {
                    ui.set_clip_rect(clip);
                    result = draw_with_gyro(ui, &Theme::default(), 1.5, pad, &view,
                        PadCalibration::default(), false, false, Some(controls));
                });
            textures.finish(&mut output);
            result
        };
        let id = Id::unique("calibrate-gyro-drift");
        let event = |pos, pressed| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
        ];
        assert_eq!(render(screen, &initial, vec![]), (false, false, false));
        let old_point = ctx.read_response(id).unwrap().rect.center();
        assert_eq!(render(screen, &initial, event(old_point, true)), (false, false, false));
        assert_eq!(render(after_scroll, &initial, event(old_point, false)), (false, false, false));
        let new_rect = ctx.read_response(id).unwrap().rect;
        assert!(after_scroll.contains_rect(new_rect) && new_rect.contains(old_point));
        let tap_point = new_rect.center();
        assert_eq!(render(after_scroll, &initial, event(tap_point, true)), (false, false, false));
        assert_eq!(render(after_scroll, &next, event(tap_point, false)), (false, false, false));
        assert_eq!(render(after_scroll, &next, event(tap_point, true)), (false, false, false));
        assert_eq!(render(after_scroll, &next, event(tap_point, false)), (false, true, false));
    }

    // Logical screen points correspond to the official 1920x1080, DPR 1.42 capture.
    fn controller_raw_input(zoom: f32, events: Vec<egui::Event>) -> RawInput {
        let mut input = RawInput { focused: true,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.) / (1.42 * zoom))),
            events, ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
        input
    }

    #[test]
    fn m30n_pad_test_unmapped_axes_never_claim_neutral() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                for zoom in [1.0_f32, 1.5] {
                    let ctx = test_context();
                    ctx.set_zoom_factor(zoom);
                    let mut textures = FrameTextures::default();
                    // egui applies a pending zoom by reusing the previous viewport
                    // rect for one pass. Consume that real output before interaction.
                    let mut warmup = ctx.run_ui(controller_raw_input(zoom, vec![]), |_| {});
                    textures.finish(&mut warmup);
                    let pad = Device { id: "same-open-pad".into(), name: "Synthetic".into(), backend: "SDL3",
                        vendor: 1, product: 2, has_gyro: false };
                    let mut tracking = super::super::details::Tracking::default();
                    let start = std::time::Instant::now();
                    // Same connection: full -> removed right -> partial -> missing
                    // capability ABI on both sides -> restored, actually centered.
                    for (index, right_x, right_y, right_t, left) in [
                        (0, Some(true), Some(true), Some(true), Some(true)),
                        (1, Some(false), Some(false), Some(false), Some(true)),
                        (2, Some(true), Some(false), Some(false), Some(true)),
                        (3, None, None, None, None),
                        (4, Some(true), Some(true), Some(true), Some(true)),
                    ] {
                        let mut input = LiveInput { raw_lx: 0.61, lx: 0.50, raw_ly: -0.22, ly: -0.18,
                            raw_lt: 0.47, lt: 0.33, ..Default::default() };
                        input.pad_test.axes = [left, left, right_x, right_y, left, right_t];
                        if index == 2 { input.raw_rx = 0.50; input.rx = 0.25; }
                        let now = start + std::time::Duration::from_millis(index * 16);
                        tracking.ingest(&input, None, now, false);
                        let sample = tracking.sample(now).unwrap().0;
                        let view = View { live: Some(super::super::visible(&input)), details: Some(tracking.clone()),
                            ..View::default() };
                        for section in [Section::General, Section::Right, Section::Left] {
                            let mut scale = 0.;
                            let mut out = ctx.run_ui(controller_raw_input(zoom, vec![]), |ui| {
                                scale = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap().2;
                                draw_read_only(ui, &Theme::default(), zoom, &pad, &view, PadCalibration::default(),
                                    false, false, section, Some(sample), false, true);
                            });
                            textures.finish(&mut out);
                            assert!((out.pixels_per_point - 1.42 * zoom).abs() < 0.01);
                            let has = |expected: &str| out.shapes.iter().any(|s| matches!(&s.shape,
                                egui::Shape::Text(t) if t.galley.job.text == expected));
                            if section == Section::General {
                                let centers = usize::from(left == Some(true)) + usize::from(right_y == Some(true));
                                for radius in [7.5, 12.] {
                                    assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                                        egui::Shape::Circle(c) if (c.radius - radius * scale).abs() < 0.01)).count(), centers);
                                }
                                assert_eq!(has("47%  →  33%"), left == Some(true));
                                assert_eq!(has("0%  →  0%"), right_t == Some(true));
                                if index == 2 { assert!(has("X +0.50    Y —")); }
                            } else if section == Section::Right {
                                if right_t == Some(true) {
                                    assert!(has("0%  →  0%") && has("X +0.00     Y +0.00"));
                                } else {
                                    let missing = t!("Unavailable");
                                    assert!(has(&format!("{missing}  →  {missing}")));
                                    let x = if index == 2 { "+0.50" } else { missing };
                                    assert!(has(&format!("X {x}     Y {missing}")));
                                    assert!(!has("X +0.00     Y +0.00"));
                                }
                            } else {
                                assert_eq!(has("47%  →  33%"), left == Some(true));
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn m30n_read_only_tab_touch_cannot_cross_unpainted_epoch() {
        use super::super::details::{Tracking, MAX_SAMPLE_AGE};
        use std::time::{Duration, Instant};
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                for zoom in [1.0_f32, 1.5] {
                    let ctx = test_context();
                    ctx.set_zoom_factor(zoom);
                    let mut textures = FrameTextures::default();
                    // egui applies a pending zoom by reusing the previous viewport
                    // rect for one pass. Consume that real output before interaction.
                    let mut warmup = ctx.run_ui(controller_raw_input(zoom, vec![]), |_| {});
                    textures.finish(&mut warmup);
                    let pad = Device { id: "tab-fixture".into(), name: "Pad".into(), backend: "SDL3",
                        vendor: 1, product: 2, has_gyro: false };
                    let bound = std::sync::Arc::new(pad.clone());
                    let neutral = LiveInput::default();
                    let mut reader = Tracking::default();
                    let mut at = Instant::now();
                    reader.ingest(&neutral, None, at, false);
                    let mut render = |r: &Tracking, now: Instant, enabled: bool, events| {
                        let sample = r.sample(now).map(|(s, _)| s);
                        let view = View { bound: Some(bound.clone()), generation: Some(9), live: Some(neutral.clone()),
                            details: Some(r.clone()), ..Default::default() };
                        let mut result = (false, None);
                        let mut out = ctx.run_ui(controller_raw_input(zoom, events), |ui| {
                            result = draw_read_only(ui, &Theme::default(), zoom, &pad, &view,
                                PadCalibration::default(), false, false, r.section, sample, false, enabled);
                        });
                        textures.finish(&mut out);
                        assert!((out.pixels_per_point - 1.42 * zoom).abs() < 0.01);
                        result
                    };
                    let event = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                    }];
                    assert_eq!(render(&reader, at, true, vec![]), (false, None)); // warmup
                    let right = ctx.read_response(Id::unique(("calibration-readback-section", 2usize))).unwrap().rect.center();
                    for gap in [false, true] {
                        assert_eq!(render(&reader, at, true, event(right, true)), (false, None));
                        let down_revision = reader.revision();
                        if gap {
                            at += MAX_SAMPLE_AGE + Duration::from_millis(1);
                            reader.ingest(&neutral, Some(0), at, false); // no unavailable draw
                        } else {
                            let mut previous = 0;
                            for bits in [0x0200, 0, 0x0100, 0] {
                                at += Duration::from_millis(1);
                                reader.ingest(&LiveInput { raw_buttons: bits, ..Default::default() }, Some(previous), at, false);
                                if bits == 0x0200 { assert_eq!(reader.section, Section::Left); }
                                previous = bits;
                            } // no draw during General -> Left -> General
                        }
                        assert_eq!(reader.section, Section::General);
                        assert_ne!(reader.revision(), down_revision);
                        assert_eq!(render(&reader, at, true, event(right, false)), (false, None));
                        assert_eq!(render(&reader, at, true, event(right, true)), (false, None));
                        assert_eq!(render(&reader, at, true, event(right, false)), (false, Some(Section::Right)));
                    }
                    // A genuinely new down on the first repaint of a new epoch is
                    // valid on a still-presented device/rect; it must not need two taps.
                    at += MAX_SAMPLE_AGE + Duration::from_millis(1);
                    reader.ingest(&neutral, None, at, false);
                    assert_eq!(render(&reader, at, true, event(right, true)), (false, None));
                    assert_eq!(render(&reader, at, true, event(right, false)), (false, Some(Section::Right)));
                    assert_eq!(render(&reader, at, false, event(right, true)), (false, None));
                    assert_eq!(render(&reader, at, false, event(right, false)), (false, None));
                    let close = ctx.read_response(Id::unique("close-controller-test")).unwrap().rect.center();
                    assert_eq!(render(&reader, at, false, event(close, true)), (false, None));
                    at += MAX_SAMPLE_AGE + Duration::from_millis(1);
                    reader.ingest(&neutral, None, at, false);
                    assert_eq!(render(&reader, at, false, event(close, false)), (true, None));
                }
            });
        }
    }

    #[test]
    fn read_only_general_routes_only_supported_tabs_and_hides_missing_axes() {
        for capable in [false, true] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            let pad = Device { id: "fixture".into(), name: "Pad".into(), backend: "SDL3",
                vendor: 1, product: 2, has_gyro: capable };
            let live = LiveInput { pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() }, raw_lx: f32::NAN, has_motion: true,
                gyro: [0.0, 1.0, 2.0], ..Default::default() };
            let mut tracking = super::super::details::Tracking::default();
            let now = std::time::Instant::now();
            tracking.ingest(&live, None, now, capable);
            let sample = tracking.sample(now).map(|(sample, _)| sample);
            let view = View { live: Some(super::super::visible(&live)), ..Default::default() };
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert_eq!(draw_read_only(ui, &Theme::default(), 1.0, &pad, &view,
                    PadCalibration { gyro_enabled: true, ..Default::default() },
                    false, false, Section::General, sample, capable, true), (false, None));
            });
            textures.finish(&mut out);
            for i in 0usize..3 {
                assert!(ctx.read_response(Id::unique(("calibration-readback-section", i))).is_some());
            }
            assert_eq!(ctx.read_response(Id::unique(("calibration-readback-section", 3usize))).is_some(), capable);
            assert!(ctx.read_response(Id::unique("pad-test-vibration")).is_none());
            assert!(ctx.read_response(Id::unique("calibrate-gyro-drift")).is_none());
            assert!(ctx.read_response(Id::unique("close-controller-test")).is_some());
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
                if text.galley.job.text == "X —    Y +0.00")));
        }
    }

    #[test]
    fn w52_read_only_invalid_channels_do_not_erase_independent_markers_or_readings() {
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let pad = Device { id: "fixture".into(), name: "Pad".into(), backend: "SDL3",
            vendor: 1, product: 2, has_gyro: false };
        let mut reading = LiveInput { pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() },
            raw_lx: 0.46, raw_ly: -0.31, lx: 0.22, ly: -0.13, raw_lt: 0.79, lt: 0.37,
            raw_rx: -0.57, raw_ry: 0.63, rx: -0.35, ry: 0.48, raw_rt: 0.81, rt: 0.58,
            ..Default::default()
        };
        let mut tracking = super::super::details::Tracking::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 440.0));
        let mut now = std::time::Instant::now();
        for invalid in [false, true] {
            if invalid {
                reading.raw_lt = f32::NAN;
                reading.raw_rx = f32::INFINITY;
                reading.ry = 2.0;
                now += std::time::Duration::from_millis(16);
            }
            tracking.ingest(&reading, None, now, false);
            let sample = tracking.sample(now).map(|(sample, _)| sample);
            // The ordinary finite display snapshot alone cannot prove a zero.
            let view = View { live: Some(super::super::visible(&reading)), ..Default::default() };
            let mut scale = 0.0;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                scale = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap().2;
                assert_eq!(draw_read_only(ui, &Theme::default(), 1.5, &pad, &view,
                    PadCalibration::default(), false, false, Section::General,
                    sample, false, true), (false, None));
            });
            textures.finish(&mut out);
            let has_text = |expected| out.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(text) if text.galley.job.text == expected));
            let plotted = |radius: f32| out.shapes.iter().filter(|s| matches!(&s.shape,
                egui::Shape::Circle(circle) if (circle.radius - radius * scale).abs() < 0.01)).count();
            let count = if invalid { 1 } else { 2 };
            assert_eq!(plotted(12.0), count);
            assert_eq!(plotted(7.5), count);
            assert!(has_text("X +0.46    Y -0.31"));
            assert!(has_text("X +0.22    Y -0.13"));
            assert!(has_text("81%  →  58%"));
            assert_eq!(has_text("79%  →  37%"), !invalid);
            assert_eq!(has_text("X -0.57    Y +0.63"), !invalid);
            assert_eq!(has_text("X -0.35    Y +0.48"), !invalid);
            if invalid {
                assert!(has_text("—  →  37%"));
                assert!(has_text("X —    Y +0.63"));
                assert!(has_text("X -0.35    Y —"));
                assert!(!has_text("0%  →  37%"));
            }
        }
    }

    #[test]
    fn stick_trigger_deadzone_and_motion_helpers_handle_nan_and_out_of_range() {
        assert_eq!(format_stick_axes([f32::NAN, f32::INFINITY]), "X +0.00    Y +0.00");
        assert_eq!(format_stick_axes([-0.0, -0.004]), "X +0.00    Y +0.00");
        assert_eq!(format_stick_axes([2.5, -3.0]), "X +1.00    Y -1.00");

        let diag = stick_offset([5.0, 5.0]);
        assert!(diag.length() <= 1.0001);
        assert_eq!(stick_offset([f32::NAN, f32::NEG_INFINITY]), Vec2::ZERO);

        assert_eq!(format_trigger_pair(f32::NAN, f32::INFINITY), "0%  →  0%");
        assert_eq!(format_trigger_pair(-0.4, 2.5), "0%  →  100%");
        assert_eq!(format_trigger_pair(0.456, 0.324), "46%  →  32%");

        assert_eq!(sanitize_calibration_fraction(f32::NAN), 0.0);
        assert_eq!(sanitize_calibration_fraction(-0.2), 0.0);
        assert_eq!(sanitize_calibration_fraction(0.95), 0.50);

        assert_eq!(format_motion_axis(f32::NAN), "+0.0");
        assert_eq!(format_motion_axis(f32::INFINITY), "+0.0");
        assert_eq!(format_motion_axis(-0.04), "+0.0");
        assert_eq!(format_motion_axis(-5000.0), "-999.0");
        assert_eq!(format_motion_axis(5000.0), "+999.0");
    }

    #[test]
    fn device_subtitle_omits_empty_backend_and_zero_vid_pid() {
        let base = Device {
            id: "1".into(),
            name: "Odin 3".into(),
            backend: "SDL3",
            vendor: 0x045e,
            product: 0x028e,
            has_gyro: false,
        };
        assert_eq!(device_subtitle(&base), ("Odin 3".to_owned(), "SDL3  ·  045E:028E".to_owned()));

        let no_vid = Device { vendor: 0, product: 0, ..base.clone() };
        assert_eq!(device_subtitle(&no_vid), ("Odin 3".to_owned(), "SDL3".to_owned()));

        let no_backend = Device { backend: "  ", ..base.clone() };
        assert_eq!(device_subtitle(&no_backend), ("Odin 3".to_owned(), "045E:028E".to_owned()));

        let minimal = Device { name: "  ".into(), backend: "", vendor: 0, product: 0, ..base };
        assert_eq!(device_subtitle(&minimal), (t!("Unknown").to_owned(), String::new()));
    }

    #[test]
    fn w52_player_info_header_uses_only_bound_observation_and_safe_name() {
        let initial = Device { id: "old-fixture".into(), name: "Selected twin".into(),
            backend: "SDL3", vendor: 0x045e, product: 0x028e, has_gyro: false };
        let mut current = Device { id: "new-fixture".into(), name: "Selected twin".into(),
            product: 0x1234, ..initial.clone() };
        let view = View { bound: Some(std::sync::Arc::new(current.clone())),
            live: Some(LiveInput::default()), ..Default::default() };
        assert_eq!(displayed_device(&initial, &view).id, current.id);
        assert_eq!(device_subtitle(displayed_device(&initial, &view)),
            ("Selected twin".to_owned(), "SDL3  ·  045E:1234".to_owned()));
        let waiting = View { live: None, ..view.clone() };
        assert_eq!(displayed_device(&initial, &waiting).id, initial.id);
        let disconnected = View { disconnected: true, ..view };
        assert_eq!(displayed_device(&initial, &disconnected).id, initial.id);
        current.name = current.id.clone();
        assert_eq!(device_subtitle(&current).0, t!("Controller"));
        current.name = "/sys/devices/fixture/input".into();
        assert_eq!(device_subtitle(&current).0, t!("Controller"));
        current.name = "\u{202e}Twin\tPad".into();
        assert_eq!(device_subtitle(&current).0, "Twin Pad");
        assert_eq!(current.id, "new-fixture");
    }

    #[test]
    fn w52_root_button_test_long_caption_wraps_without_eliding_at_150_percent() {
        let pad = Device { id: "fixture-long-root".into(),
            name: "Precision wireless controller for accessible play and handheld testing across environments".into(),
            backend: "SDL3", vendor: 0x045e, product: 0x028e, has_gyro: false };
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0 / 1.5, 720.0 / 1.5));
        let view = View { host: Some(super::super::TestOrigin::ExistingRoot),
            bound: Some(std::sync::Arc::new(pad.clone())), live: Some(LiveInput::default()),
            ..View::default() };
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            draw_with_gyro(ui, &Theme::default(), 1.5, &pad, &view, PadCalibration::default(), false, false, None);
        });
        textures.finish(&mut out);
        let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t) => Some((shape.clip_rect, t)), _ => None,
        }).collect::<Vec<_>>();
        let text_rect = |t: &egui::epaint::TextShape| {
            Rect::from_min_size(t.pos + t.galley.rect.min.to_vec2(), t.galley.size())
        };
        let (clip, caption) = texts.iter().find(|(_, t)| t.galley.job.text == pad.name).unwrap();
        let (_, identity) = texts.iter().find(|(_, t)| t.galley.job.text == "SDL3  ·  045E:028E").unwrap();
        assert!(!caption.galley.elided && !identity.galley.elided);
        assert!(clip.expand(1.0).contains_rect(text_rect(caption)));
        assert!(text_rect(caption).right() < text_rect(identity).left());
    }

    #[test]
    fn w52_player_info_rendered_identity_and_buttons_follow_current_read_only_sample() {
        let initial = Device { id: "old-fixture".into(), name: "Twin".into(), backend: "SDL3",
            vendor: 1, product: 2, has_gyro: false };
        let bound = Device { id: "observed-fixture".into(), product: 3, ..initial.clone() };
        let live = LiveInput { raw_buttons: 0x1000, buttons: 0x2000, ..Default::default() };
        let mut tracking = super::super::details::Tracking::default();
        let now = std::time::Instant::now();
        tracking.ingest(&live, None, now, false);
        let sample = tracking.sample(now).map(|(sample, _)| sample);
        let view = View { bound: Some(std::sync::Arc::new(bound)),
            live: Some(live), seen: Buttons(0x1000), ..Default::default() };
        for zoom in [1.0_f32, 1.5] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, ActiveSkin::SteamGameMode);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0 / zoom, 720.0 / zoom));
            let mut caps = (Rect::NOTHING, Rect::NOTHING);
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let (_, at, s) = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap();
                caps = (Rect::from_center_size(at + vec2(742.0, 329.0) * s, vec2(46.0, 44.0) * s),
                    Rect::from_center_size(at + vec2(793.0, 279.0) * s, vec2(46.0, 44.0) * s));
                draw_read_only(ui, &Theme::default(), zoom, &initial, &view,
                    PadCalibration::default(), false, false, Section::General, sample, false, true);
            });
            textures.finish(&mut out);
            let text = |expected| out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == expected));
            assert!(text("SDL3  ·  0001:0003") && !text("SDL3  ·  0001:0002"));
            let mapping = format!("{}: A → B", t!("Button layout"));
            assert!(text(&mapping));
            assert!(text(&format!("{} · {}", t!("Buttons"), t!("Raw"))));
            let close = ctx.read_response(Id::unique("close-controller-test")).unwrap().rect;
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                if t.galley.job.text == mapping && !t.galley.elided
                    && !shape.clip_rect.intersects(close))));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == caps.0 && r.fill == steam_skin_settings::COLOR_ACCENT)));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == caps.1 && r.fill == steam_skin_settings::COLOR_RAIL_ACTIVE_IDLE)));
            let disconnected = View { live: None, bound: None, disconnected: true, ..view.clone() };
            let mut lost = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_read_only(ui, &Theme::default(), zoom, &initial, &disconnected,
                    PadCalibration::default(), false, false, Section::General, None, false, false);
            });
            textures.finish(&mut lost);
            assert!(lost.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == "SDL3  ·  0001:0002")));
            assert!(!lost.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == caps.0 && r.fill == steam_skin_settings::COLOR_ACCENT)));
            assert!(!lost.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == mapping)));
            let next_live = LiveInput { raw_buttons: 0x4000, buttons: 0x8000, ..Default::default() };
            let next_device = Device { id: "next-fixture".into(), ..initial.clone() };
            let next = View { bound: Some(std::sync::Arc::new(next_device)),
                live: Some(next_live.clone()), ..Default::default() };
            let mut next_tracking = super::super::details::Tracking::default();
            let next_at = now + std::time::Duration::from_millis(600);
            next_tracking.ingest(&next_live, None, next_at, false);
            let next_sample = next_tracking.sample(next_at).map(|(sample, _)| sample);
            let mut next_out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_read_only(ui, &Theme::default(), zoom, &initial, &next,
                    PadCalibration::default(), false, false, Section::General, next_sample, false, true);
            });
            textures.finish(&mut next_out);
            let next_mapping = format!("{}: X → Y", t!("Button layout"));
            assert!(next_out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == next_mapping)));
            assert!(!next_out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == mapping)));
        }
    }

    #[test]
    fn m57f_calibration_header_wraps_current_name_without_covering_tab_or_help() {
        let old = Device { id: "old-controller".into(), name: "Old Controller".into(),
            backend: "SDL3", vendor: 0x0101, product: 0x0202, has_gyro: true };
        let next = Device { id: "new-controller".into(),
            name: "Precision wireless controller for configurable accessible handheld play".into(),
            product: 0x0303, has_gyro: false, ..old.clone() };
        for zoom in [1.0_f32, 1.25, 1.5] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0 / zoom, 720.0 / zoom));
            let view = View { bound: Some(std::sync::Arc::new(next.clone())),
                live: Some(LiveInput::default()), ..View::default() };
            let now = std::time::Instant::now();
            let mut tracking = super::super::details::Tracking::default();
            tracking.ingest(view.live.as_ref().unwrap(), None, now, false);
            let sample = tracking.sample(now).map(|(sample, _)| sample);
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert_eq!(draw_read_only(ui, &Theme::default(), zoom, &old, &view,
                    PadCalibration::default(), false, false, Section::General, sample, false, true),
                    (false, None));
            });
            textures.finish(&mut out);
            let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((shape.clip_rect, text)), _ => None,
            }).collect::<Vec<_>>();
            let ink = |t: &egui::epaint::TextShape| {
                Rect::from_min_size(t.pos + t.galley.rect.min.to_vec2(), t.galley.size())
            };
            let (clip, name) = texts.iter().find(|(_, t)| t.galley.job.text == next.name).unwrap();
            let (_, meta) = texts.iter().find(|(_, t)| t.galley.job.text == "SDL3  ·  0101:0303").unwrap();
            assert!(!name.galley.elided && name.galley.rows.len() > 1, "scale {zoom}");
            assert!(!meta.galley.elided && clip.expand(1.0).contains_rect(ink(name)));
            let tab = ctx.read_response(Id::unique(("calibration-readback-section", 0))).unwrap().rect;
            assert!(ink(name).right() < ink(meta).left() && ink(meta).right() < tab.left());
            assert!(texts.iter().any(|(_, t)| t.galley.job.text == t!("Read-only") && !t.galley.elided));
            assert!(texts.iter().any(|(_, t)| t.galley.job.text == "LB / RB" && !t.galley.elided));
            assert!(!texts.iter().any(|(_, t)| t.galley.job.text == old.name));
        }
    }

    #[test]
    fn m57f_no_paddle_replacement_repaints_only_its_own_matrix_and_gyro() {
        let old = Device { id: "old-gyro-controller".into(), name: "Old Gyro Pad".into(),
            backend: "SDL3", vendor: 0x0101, product: 0x0202, has_gyro: true };
        let next = Device { id: "new-basic-controller".into(), name: "Basic Pad".into(),
            product: 0x0303, has_gyro: false, ..old.clone() };
        let at = std::time::Instant::now();
        let old_live = LiveInput { raw_buttons: 0x1000, paddles: [true, false, true, false],
            has_motion: true, raw_gyro: [5.1, -7.2, 19.7], gyro: [0.1, -0.2, 0.3],
            accel: [0., 9.8, 0.], ..Default::default() };
        let next_live = LiveInput { raw_buttons: 0x2000, ..Default::default() };
        let bind = |dev: &Device, live: &LiveInput, seen| View {
            bound: Some(std::sync::Arc::new(dev.clone())), live: Some(live.clone()), seen,
            host: Some(super::super::TestOrigin::ExistingRoot), ..View::default()
        };
        let old_view = bind(&old, &old_live, Buttons::observed(&old_live));
        let lost = View { disconnected: true, ..View::default() };
        let next_view = bind(&next, &next_live, Buttons::default());
        let mut old_tracking = super::super::details::Tracking::default();
        old_tracking.ingest(&old_live, None, at, true);
        let mut next_tracking = super::super::details::Tracking::default();
        next_tracking.ingest(&next_live, None, at, false);
        let old_sample = old_tracking.sample(at).map(|(sample, _)| sample);
        let next_sample = next_tracking.sample(at).map(|(sample, _)| sample);
        for zoom in [1.0_f32, 1.25, 1.5] {
            let ctx = test_context();
            crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, ActiveSkin::SteamGameMode);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0 / zoom, 720.0 / zoom));
            for (dev, view, sample, motion, phase) in [
                (&old, &old_view, old_sample, true, 0),
                (&old, &lost, None, true, 1),
                (&next, &next_view, next_sample, false, 2),
            ] {
                let mut bays = [Rect::NOTHING; 3];
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let (_, at, scale) = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap();
                    for (r, (x, y, w)) in bays.iter_mut().zip([
                        (487.0, 454.0, 53.0), (742.0, 329.0, 46.0), (793.0, 279.0, 46.0),
                    ]) {
                        *r = Rect::from_center_size(at + vec2(x, y) * scale, vec2(w, 44.0) * scale);
                    }
                    let c = PadCalibration { gyro_enabled: true, ..Default::default() };
                    draw_read_only(ui, &Theme::default(), zoom, dev, view, c, false, false,
                        Section::General, sample, motion, true);
                });
                textures.finish(&mut out);
                let text = |label| out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.job.text == label && !t.galley.elided));
                let fill = |r, color| out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(p) if p.rect == r && p.fill == color));
                use steam_skin_settings::{COLOR_ACCENT, COLOR_RAIL_ACTIVE_IDLE};
                assert_eq!(fill(bays[0], COLOR_ACCENT), phase == 0);
                assert_eq!(fill(bays[1], COLOR_ACCENT), phase == 0);
                assert_eq!(fill(bays[2], COLOR_ACCENT), phase == 2);
                assert_eq!(text("+0.3"), phase == 0);
                assert!(text(t!("Read-only")));
                if phase == 2 {
                    assert!(fill(bays[0], COLOR_RAIL_ACTIVE_IDLE) && text("P1") && text("P4"));
                    assert!(text(t!("Hardware motion sensor unavailable")) && text("LB / RB"));
                    assert!(text(&next.name) && !text(&old.name));
                } else if phase == 1 {
                    assert!(!text("P1") && !text("LB / RB"));
                }
            }
        }
    }

    #[test]
    fn m28e_face_remapping_shows_only_observed_changed_face_bits() {
        for (raw, mapped, expected) in [
            (0x1000, 0x2000, Some("A → B")),
            (0x5200, 0xa100, Some("A+X → B+Y")),
            (0x4200, 0x4100, None),
            (0x1000, 0x0000, None),
            (0x0000, 0x1000, None),
        ] {
            let live = LiveInput { raw_buttons: raw, buttons: mapped, ..Default::default() };
            assert_eq!(face_button_change(&live).as_deref(), expected);
        }
    }

    #[test]
    fn w52_right_stick_wizard_observes_paddle_without_actions_or_cross_connection_credit() {
        use client::{ConnectionKind, ControllerFamily, DetectedController};
        use super::super::{HOLD, ProbeReceipt, TestOrigin, wizard_disconnect_exit};
        use std::time::{Duration, Instant};

        let mut pad = DetectedController {
            id: "fixture-right-stick-first".into(),
            name: "Synthetic controller".into(),
            backend: "SDL3",
            family: ControllerFamily::Xbox,
            vendor_id: 0x045e,
            product_id: 0x02ea,
            connection: ConnectionKind::Wired,
            slot: None,
            battery_percent: None,
            has_rumble: true,
            has_gyro: false,
            live: LiveInput { pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() }, ..Default::default() },
        };
        let selected = Device::from(&pad);
        let observer = || View {
            host: Some(TestOrigin::WizardObserve),
            selected_back_only: true,
            ..Default::default()
        };
        let now = Instant::now();
        let mut view = observer();
        view.ingest_pads(&selected, std::slice::from_ref(&pad), false, now);
        pad.live.raw_rx = 0.81;
        pad.live.raw_ry = -0.42;
        pad.live.rx = 0.64;
        pad.live.ry = -0.28;
        pad.live.raw_rt = 1.01; // Invalid range is not a full press.
        pad.live.rt = 0.37;
        pad.live.paddles[0] = true;
        let observed_at = now + Duration::from_millis(16);
        view.ingest_pads(&selected, std::slice::from_ref(&pad), false, observed_at);
        assert_eq!(view.seen.0 & (1 << 18), 1 << 18);
        let active = view.clone();

        pad.live.paddles[0] = false;
        pad.live.raw_buttons = 0x2000; // existing selected-controller B hold
        let back_at = observed_at + Duration::from_millis(16);
        view.ingest_pads(&selected, std::slice::from_ref(&pad), false, back_at);
        assert!(!view.exit);
        assert_eq!(view.held.as_ref().map(|(id, at)| (id.as_str(), *at)),
            Some((selected.id.as_str(), back_at)));

        // No reports over the sample deadline cannot prove a continued hold,
        // even if the same connection's next report still has B down.
        let mut stale = view.clone();
        stale.ingest_pads(&selected, std::slice::from_ref(&pad), false, back_at + HOLD);
        assert!(!stale.exit && stale.held.is_none());

        // Publish the same held B on the selected device at ordinary frame
        // cadence through the real threshold. Test every early and exact
        // edge; never let a discontinuous report satisfy the timer.
        let step = Duration::from_millis(16);
        let mut elapsed = Duration::ZERO;
        while elapsed < HOLD {
            elapsed = (elapsed + step).min(HOLD);
            view.ingest_pads(&selected, std::slice::from_ref(&pad), false, back_at + elapsed);
            assert_eq!(view.exit, elapsed == HOLD);
            assert_eq!(view.held.as_ref().map(|(id, at)| (id.as_str(), *at)),
                Some((selected.id.as_str(), back_at)));
        }
        assert!(view.exit);
        pad.live = LiveInput { pad_test: client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() }, ..Default::default() };
        let release_at = back_at + HOLD + Duration::from_millis(16);
        view.ingest_pads(&selected, std::slice::from_ref(&pad), false, release_at);
        assert!(view.held.is_none());
        assert_eq!(view.analog.unwrap()[1].raw, [Some(0.0), Some(0.0)]);
        assert_eq!(view.analog.unwrap()[1].trigger, [Some(0.0), Some(0.0)]);

        // Loss while still observing is independent of the B return above.
        view = active.clone();
        view.ingest_pads(&selected, &[], false, release_at + Duration::from_millis(16));
        assert!(view.disconnected && view.live.is_none() && view.seen.0 == 0 && !view.exit);
        assert!(view.analog.is_none());
        assert!(wizard_disconnect_exit(true, view.host, view.disconnected));
        pad.id = "fixture-right-stick-reconnected".into(); // same name and model, new instance
        view.ingest_pads(&selected, std::slice::from_ref(&pad), false, release_at + Duration::from_millis(32));
        assert!(view.disconnected && view.bound.is_none() && view.analog.is_none());
        let reselected = Device::from(&pad);
        let mut fresh = observer();
        fresh.ingest_pads(&reselected, std::slice::from_ref(&pad), false, release_at + Duration::from_millis(32));
        assert!(fresh.live.is_some() && !fresh.disconnected && !fresh.exit && fresh.seen.0 == 0);

        // A prior tester may have observed a pulse. A read-only visit must
        // not present that receipt or register its disabled-looking action.
        let controls = TestControls {
            gyro_recovery_at: None,
            gyro: None,
            can_probe: false,
            probe_count: 2,
            probe_interval_ms: Some(600),
            receipt: ProbeReceipt::Unverified,
        };
        let global = PadCalibration {
            left_deadzone: 0.41, right_deadzone: 0.42, trigger_threshold: 0.43,
            ..Default::default()
        };
        let unbound_guides = [
            format!("{}\n{}", t!("Global settings"), t!("Deadzone {pct}%", pct = 41_u32)),
            format!("{}\n{}", t!("Global settings"), t!("Deadzone {pct}%", pct = 42_u32)),
            format!("{} · {}", t!("Global settings"), t!("Threshold {pct}%", pct = 43_u32)),
        ];
        // Positive control: the non-wizard renderer still presents explicit
        // global reference values. A pinned wizard visit presents neither.
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let root_view = View { host: None, ..active.clone() };
        let mut output = ctx.run_ui(RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.))),
            ..Default::default()
        }, |ui| {
            draw_with_gyro(ui, &Theme::default(), 1., &selected, &root_view, global, false, false, None);
        });
        textures.finish(&mut output);
        assert!(unbound_guides.iter().all(|expected| output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if &t.galley.job.text == expected))));
        let unqualified = [t!("Deadzone {pct}%", pct = 41_u32), t!("Threshold {pct}%", pct = 43_u32)];
        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if unqualified.iter().any(|value| t.galley.job.text == *value))));
        let active_axes = format_stick_axes([0.81, -0.42]);
        let active_calibrated = format_stick_axes([0.64, -0.28]);
        let back = t!("Hold {button} to return", button = "B");
        let lost = t!("Controller disconnected. Return to settings and select it again.");
        for zoom in [1.0_f32, 1.42, 1.5] {
            let ctx = test_context(); // no skin override: default SteamGameMode
            let mut textures = FrameTextures::default();
            assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / zoom, 1080.0 / zoom));
            for (device, observed, leaving, has_paddle, expected_status) in [
                (&selected, &active, false, true, t!("Read-only")),
                (&selected, &view, true, false, lost),
                (&reselected, &fresh, false, false, t!("Read-only")),
            ] {
                let mut paddle_rect = Rect::NOTHING;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let (_, at, s) = visual_canvas(ui.max_rect(), ui.clip_rect()).unwrap();
                    paddle_rect = Rect::from_center_size(at + vec2(487., 454.) * s, vec2(53., 44.) * s);
                    assert_eq!(
                        draw_with_gyro(ui, &Theme::default(), zoom, device, observed,
                            global, leaving, false, Some(controls)),
                        (false, false, false)
                    );
                });
                textures.finish(&mut out);
                assert!(ctx.read_response(Id::unique("close-controller-test")).is_some());
                assert!(ctx.read_response(Id::unique("pad-test-vibration")).is_none());
                let text = |expected: &str| out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.job.text == expected));
                assert!(text(expected_status));
                assert!(unbound_guides.iter().all(|guide| !text(guide)));
                assert!(text(if leaving { t!("Returning…") } else { &back }));
                assert_eq!(text(&active_axes), has_paddle);
                assert_eq!(text(&active_calibrated), has_paddle);
                assert_eq!(text("—  →  37%"), has_paddle);
                assert!(!text("100%  →  37%"));
                assert_eq!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(r) if r.rect == paddle_rect
                        && r.fill == steam_skin_settings::COLOR_ACCENT)), has_paddle);
                assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(t) if t.galley.job.text.contains(t!("Vibration test"))
                        || t.galley.job.text.contains(t!("Test vibration")))));
            }
        }
    }

    #[test]
    fn w53_pad_matrix_keeps_dual_axis_readings_and_back_while_retiring_old_paddles() {
        use super::super::TestOrigin;
        use client::{ConnectionKind, ControllerFamily, DetectedController};
        use std::time::{Duration, Instant};

        let measured = client::pads::PadTestObservation {
            axes: [Some(true); 6],
            ..Default::default()
        };
        let mut pad = DetectedController {
            id: "fixture-pad-matrix".into(),
            name: "Synthetic pad".into(),
            backend: "SDL3",
            family: ControllerFamily::Xbox,
            vendor_id: 0x045e,
            product_id: 0x02ea,
            connection: ConnectionKind::Wired,
            slot: None,
            battery_percent: None,
            has_rumble: false,
            has_gyro: false,
            live: LiveInput { pad_test: measured.clone(), ..Default::default() },
        };
        let chosen = Device::from(&pad);
        let fixture_view = |generation| View {
            host: Some(TestOrigin::ExistingRoot),
            generation: Some(generation),
            ..View::default()
        };
        let now = Instant::now();
        let at = |frame: u64| now + Duration::from_millis(frame * 16);
        let mut view = fixture_view(41);
        let ingest = |view: &mut View, pad: &DetectedController, tick| {
            view.ingest_pads_with_generation(&chosen, std::slice::from_ref(pad), false, at(tick),
                |_| Some(41));
        };
        ingest(&mut view, &pad, 0);
        pad.live = LiveInput {
            pad_test: measured.clone(),
            raw_lx: 0.73, raw_ly: -0.36, lx: 0.54, ly: -0.27,
            raw_rx: -0.68, raw_ry: 0.49, rx: -0.47, ry: 0.31,
            raw_lt: 0.91, lt: 0.81, raw_rt: 0.62, rt: 0.52,
            paddles: [true; 4],
            ..Default::default()
        };
        ingest(&mut view, &pad, 1);
        let all_down = view.clone();
        pad.live.paddles = [false, true, false, true];
        ingest(&mut view, &pad, 2);
        let partly_released = view.clone();
        pad.live = LiveInput { pad_test: measured, ..Default::default() };
        ingest(&mut view, &pad, 3);
        let released = view.clone();

        // Unplug directly from the held report; no final neutral publication
        // is required to retire the live matrix or the tested history.
        let mut lost = all_down.clone();
        lost.ingest_pads_with_generation(&chosen, &[], false, at(2), |_| None);
        assert!(lost.disconnected && lost.live.is_none() && lost.seen.0 == 0);
        pad.live.paddles[0] = true;
        let mut replaced = lost.clone();
        replaced.ingest_pads_with_generation(&chosen, std::slice::from_ref(&pad), false, at(3),
            |_| Some(42));
        assert!(replaced.disconnected && replaced.live.is_none() && replaced.seen.0 == 0);
        // A fresh visit admits the replacement, without credit for held-on-entry P1.
        let mut reopened = fixture_view(42);
        reopened.ingest_pads_with_generation(&chosen, std::slice::from_ref(&pad), false, at(4),
            |_| Some(42));
        assert!(reopened.live.is_some() && !reopened.disconnected && reopened.seen.0 == 0);

        let active_values = [
            (true, "X +0.73    Y -0.36".to_owned()),
            (true, "X +0.54    Y -0.27".to_owned()),
            (true, format_trigger_pair(0.91, 0.81)),
            (false, "X -0.68    Y +0.49".to_owned()),
            (false, "X -0.47    Y +0.31".to_owned()),
            (false, format_trigger_pair(0.62, 0.52)),
        ];
        let back = t!("Hold {button} to return", button = "B");
        let theme = Theme::default();
        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            for zoom in [1.42_f32, 1.5] {
                let ctx = test_context();
                crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, skin);
                let mut textures = FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280. / zoom, 720. / zoom));
                let accent = if crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx) {
                    steam_skin_settings::COLOR_ACCENT
                } else {
                    theme.accent
                };
                for (frame, live_active, pressed, exists) in [
                    (&all_down, true, [true; 4], true),
                    (&partly_released, true, [false, true, false, true], true),
                    (&released, false, [false; 4], true),
                    (&lost, false, [false; 4], false),
                    (&replaced, false, [false; 4], false),
                    (&reopened, false, [true, false, false, false], true),
                ] {
                    let mut caps = [Rect::NOTHING; 4];
                    let mut draw_result = (false, false, false);
                    let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        if let Some((_, origin, scale)) = visual_canvas(ui.max_rect(), ui.clip_rect()) {
                            caps = std::array::from_fn(|i| Rect::from_center_size(
                                origin + vec2(487. + 60. * i as f32, 454.) * scale,
                                vec2(53., 44.) * scale,
                            ));
                        }
                        draw_result = draw_with_gyro(ui, &theme, zoom, &chosen, frame,
                            PadCalibration::default(), false, false, None);
                    });
                    textures.finish(&mut out);
                    assert_eq!(draw_result, (false, false, false));
                    let close = ctx.read_response(Id::unique("close-controller-test")).unwrap().rect;
                    assert!(screen.contains_rect(close));
                    let text = |expected: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text == expected => {
                            let bounds = t.galley.rect.translate(t.pos.to_vec2());
                            Some((shape.clip_rect, bounds, t.galley.elided))
                        }
                        _ => None,
                    });
                    let (clip, bounds, elided) = text(&back).expect("the physical Back hint stays readable");
                    assert!(!elided && clip.expand(0.5).contains_rect(bounds));
                    assert!(close.expand(0.5).contains_rect(bounds));
                    for ((cap, expected_pressed), label) in caps.into_iter().zip(pressed).zip(["P1", "P2", "P3", "P4"]) {
                        let fill = out.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Rect(r) if r.rect == cap => Some(r.fill),
                            _ => None,
                        });
                        assert_eq!(fill.is_some(), exists, "{label}: skin={skin:?} zoom={zoom}");
                        assert_eq!(fill == Some(accent), expected_pressed, "{label}: skin={skin:?} zoom={zoom}");
                        let label_text = text(label);
                        assert_eq!(label_text.is_some(), exists);
                        if let Some((clip, bounds, elided)) = label_text {
                            assert!(!elided && clip.expand(0.5).contains_rect(bounds));
                            assert!(cap.expand(0.5).contains_rect(bounds), "misplaced {label}");
                        }
                    }
                    for (left, value) in &active_values {
                        if live_active {
                            let (clip, bounds, elided) = text(value).unwrap_or_else(|| panic!("missing {value}"));
                            assert!(!elided && clip.expand(0.5).contains_rect(bounds));
                            if *left {
                                assert!(bounds.right() <= caps[0].left());
                            } else {
                                assert!(bounds.left() >= caps[3].right());
                            }
                            assert!(!bounds.intersects(close));
                        } else {
                            assert!(text(value).is_none(), "the previous snapshot still draws {value}");
                        }
                    }
                    if exists && !live_active {
                        assert!(text("X +0.00    Y +0.00").is_some());
                        assert!(text(&format_trigger_pair(0., 0.)).is_some());
                    }
                    if !exists {
                        assert!(text(t!("Controller disconnected. Return to settings and select it again.")).is_some());
                    }
                }
            }
        }
    }

    #[test]
    fn draw_stays_finite_and_in_bounds_with_nan_and_out_of_range_inputs() {
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let pad = Device {
            id: "bad".into(),
            name: "Odin 3".into(),
            backend: "SDL3",
            vendor: 0x045e,
            product: 0x02ea,
            has_gyro: true,
        };
        let live = LiveInput {
            raw_lx: f32::NAN,
            raw_ly: f32::INFINITY,
            lx: 4.0,
            ly: -4.0,
            raw_rx: f32::NEG_INFINITY,
            raw_ry: -0.0,
            rx: -2.0,
            ry: 2.0,
            raw_lt: f32::INFINITY,
            lt: 2.5,
            raw_rt: -1.0,
            rt: f32::NAN,
            has_motion: true,
            gyro: [f32::NAN, 9999.0, -9999.0],
            accel: [f32::INFINITY, f32::NEG_INFINITY, -0.04],
            ..Default::default()
        };
        let view = View {
            live: Some(live),
            ..Default::default()
        };
        let bad_cal = PadCalibration {
            left_deadzone: f32::NAN,
            right_deadzone: 3.0,
            trigger_threshold: -2.0,
            gyro_enabled: true,
            gyro_sensitivity: f32::INFINITY,
            rumble_enabled: true,
            nintendo_layout: false,
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                assert!(!draw_with_gyro(ui, &Theme::default(), f32::NAN, &pad, &view, bad_cal, false, false, None).0);
            },
        );
        textures.finish(&mut output);
        assert!(output.shapes.len() > 40);
        for shape in &output.shapes {
            let bounds = shape.shape.visual_bounding_rect();
            assert!(
                !bounds.is_positive()
                    || (bounds.min.x.is_finite()
                        && bounds.min.y.is_finite()
                        && bounds.max.x.is_finite()
                        && bounds.max.y.is_finite()
                        && screen.expand(2.0).contains_rect(bounds)),
                "{bounds:?} invalid or outside {screen:?}"
            );
        }
    }

    #[test]
    fn m54i_read_only_chord_and_retired_visit_paint_only_current_keys_and_hints() {
        use super::super::details::{Tracking, MAX_SAMPLE_AGE};
        use std::time::{Duration, Instant};
        let initial=Device { id:"synthetic-first".into(), name:"Pad Alpha".into(),backend:"SDL3",
            vendor:1,product:2,has_gyro:false };
        let replacement=Device {id:"synthetic-next".into(),name:"Pad Beta".into(),..initial.clone()};
        let now=Instant::now();
        let live=LiveInput { pad_test:client::pads::PadTestObservation{axes:[Some(true);6],paired_click:true},
            raw_buttons:0x0300|0x2000, buttons:0x0300|0x2000, raw_lt:0.81,lt:0.70,raw_rt:0.74,rt:0.62,
            paddles:[true,false,true,false],..Default::default() };
        let neutral=LiveInput {pad_test:client::pads::PadTestObservation{axes:[Some(true);6], ..Default::default()},..Default::default()};
        let mut old=Tracking::default();old.ingest(&neutral,None,now,false);
        old.ingest(&live,Some(0),now+Duration::from_millis(1),false);
        assert_eq!(old.section,Section::General);
        let old_sample=old.sample(now+Duration::from_millis(1)).unwrap().0;
        let active=View { bound:Some(std::sync::Arc::new(initial.clone())),generation:Some(7),
            live:Some(live.clone()),details:Some(old.clone()),..Default::default() };
        let lost=View { disconnected:true,bound:None,live:None,details:Some(old.clone()), ..View::default() };
        let mut next=Tracking::default();next.ingest(&neutral,None,now+MAX_SAMPLE_AGE,false);
        let fresh=View {generation:Some(8),bound:Some(std::sync::Arc::new(replacement.clone())),
            live:Some(neutral.clone()),details:Some(next.clone()),..Default::default()};
        let fresh_sample=next.sample(now+MAX_SAMPLE_AGE).unwrap().0;
        for skin in [ActiveSkin::AuroraDefault,ActiveSkin::SteamGameMode] {
            for zoom in [1.42_f32,1.5] {
                let ctx=test_context();crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx,skin);
                let mut textures=FrameTextures::default();
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280./zoom,720./zoom));
                let theme=Theme::default();
                let accent=if crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx) {
                    steam_skin_settings::COLOR_ACCENT
                } else { theme.accent };
                for (view,chosen,sample,leaving,tabs,live_buttons,legend) in [
                    (&active,&initial,Some(old_sample),false,true,true,true),
                    (&active,&initial,None,false,false,false,false),
                    (&active,&initial,Some(old_sample),true,false,true,false),
                    (&lost,&initial,None,false,false,false,false),
                    (&fresh,&replacement,Some(fresh_sample),false,true,false,true),
                ] {
                    let mut caps=[Rect::NOTHING;6];
                    let mut out=ctx.run_ui(RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                        let (_,at,s)=visual_canvas(ui.max_rect(),ui.clip_rect()).unwrap();
                        caps=[(499.,168.,84.),(781.,168.,84.),(793.,279.,46.),(487.,454.,53.),(607.,454.,53.),(799.,454.,60.)]
                            .map(|(x,y,w)|Rect::from_center_size(at+vec2(x,y)*s,vec2(w,44.)*s));
                        assert_eq!(draw_read_only(ui,&theme,zoom,chosen,view,PadCalibration::default(),
                            leaving,false,Section::General,sample,false,tabs),(false,None));
                    });
                    textures.finish(&mut out);
                    let has_text=|expected:&str| out.shapes.iter().any(|s|matches!(&s.shape,
                        egui::Shape::Text(t) if t.galley.job.text==expected));
                    assert_eq!(has_text("LB / RB"),legend,"inactive or lost source has no active shoulder hint");
                    assert_eq!(has_text(&t!("Hold {button} to return",button="B")),!leaving);
                    assert_eq!(has_text(t!("Returning…")),leaving);
                    let back=crate::test_textures::last_pass_widget(&ctx,Id::unique("close-controller-test")).unwrap();
                    assert!(screen.contains_rect(back.rect) && back.visible);
                    assert_eq!(back.sense.senses_click(),!leaving);
                    for idx in 0usize..3 {
                        let tab=crate::test_textures::last_pass_widget(&ctx,Id::unique(("calibration-readback-section",idx))).unwrap();
                        assert!(tab.visible && screen.contains_rect(tab.rect));
                        assert_eq!(tab.sense.senses_click(),tabs&&!leaving);
                    }
                    for cap in caps {
                        assert_eq!(out.shapes.iter().any(|shape|matches!(&shape.shape,
                            egui::Shape::Rect(r) if r.rect==cap && r.fill==accent)),live_buttons,
                            "live key highlight only belongs to the current report");
                    }
                    assert_eq!(has_text(&format_trigger_pair(0.81,0.70)),live_buttons);
                    assert_eq!(has_text(&format_trigger_pair(0.74,0.62)),live_buttons);
                    assert!(crate::test_textures::last_pass_widget(&ctx,Id::unique("pad-test-vibration")).is_none());
                    assert!(crate::test_textures::last_pass_widget(&ctx,Id::unique("calibrate-gyro-drift")).is_none());
                }
            }
        }
    }
    #[test]
    fn m54i_scrolled_tab_release_cannot_activate_old_geometry_or_below_modal() {
        use super::super::details::Tracking;
        let now=std::time::Instant::now();
        let pad=Device {id:"m54i-scroll".into(),name:"Synthetic".into(),backend:"SDL3",
            vendor:1,product:2,has_gyro:false};
        let live=LiveInput::default();let mut tracker=Tracking::default();
        tracker.ingest(&live,None,now,false);
        let sample=tracker.sample(now).unwrap().0;
        let bound=std::sync::Arc::new(pad.clone());
        let view=View{bound:Some(bound),generation:Some(3),live:Some(live),details:Some(tracker),..Default::default()};
        let ctx=test_context();ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280./1.5,720./1.5));
        let tab_id=Id::unique(("calibration-readback-section",2usize));
        let mut time=0.0;
        let mut frame=|events,clip:Rect,leaving| {
            let mut result=(false,None);
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),focused:true,time:Some(time),events,..Default::default()},|ui|{
                ui.set_clip_rect(clip);
                result=draw_read_only(ui,&Theme::default(),1.5,&pad,&view,PadCalibration::default(),
                    leaving,false,Section::General,Some(sample),false,!leaving);
            });
            textures.finish(&mut out);
            time+=0.1;
            result
        };
        let none=(false,None);
        assert_eq!(frame(vec![],screen,false),none);
        let pos=ctx.read_response(tab_id).unwrap().rect.center();
        let tap=|pos,pressed|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(frame(tap(pos,true),screen,false),none);
        assert_eq!(frame(vec![egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,
            delta:vec2(0.,-80.),phase:egui::TouchPhase::Move,source:egui::MouseWheelSource::Unknown,modifiers:egui::Modifiers::NONE}],screen,false),none);
        assert_eq!(frame(tap(pos,false),screen,false),none,"wheel retires old pointer-down");
        assert_eq!(frame(tap(pos,true),screen,false),none);
        let clipped=Rect::from_min_max(screen.min,egui::pos2(screen.max.x*0.75,screen.max.y));
        assert_eq!(frame(tap(pos,false),clipped,true),none,"layout changes during Back/return, old contact inert");
        // The first reappearing frame restores the measured widget; verify
        // the following completed hit-registration frame at the same rect.
        assert_eq!(frame(vec![],screen,false),none);
        let measured=crate::test_textures::last_pass_widget(&ctx,tab_id).unwrap();
        assert!(measured.visible && measured.sense.senses_click());
        assert_eq!(frame(vec![],screen,false),none);
        let registered=crate::test_textures::last_pass_widget(&ctx,tab_id).unwrap();
        assert_eq!(registered.rect,measured.rect);
        assert!(registered.visible && registered.sense.senses_click());
        let pos=registered.rect.center();
        assert_eq!(frame(tap(pos,true),screen,false),none);
        assert_eq!(frame(tap(pos,false),screen,false),(false,Some(Section::Right)),"fresh tap on current tab works");
    }

}
