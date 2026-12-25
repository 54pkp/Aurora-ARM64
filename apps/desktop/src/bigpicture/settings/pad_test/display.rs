use super::{Buttons, Device, MotionReason, View, details::{Sample, Section}};
use crate::bigpicture::paint;
use crate::bigpicture::steam_skin_settings;
#[cfg(test)]
use crate::bigpicture::steam_skin_switch::ActiveSkin;
use client::pads::gyro::{CalibrationState, GyroBias};
use client::{LiveInput, PadCalibration};
use egui::{Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};
use i18n::t;
use ui::{Theme, widgets as w};

#[derive(Clone, Copy, Debug)]
pub(super) struct GyroCalUi {
    pub(super) state: CalibrationState,
    pub(super) progress: f32,
    pub(super) bias: GyroBias,
    pub(super) can_calibrate: bool,
}

#[derive(Clone, Copy)]
pub(super) struct TestControls {
    pub(super) gyro: Option<GyroCalUi>,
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

fn format_motion_axis(v: f32) -> String {
    format!("{:+.1}", sanitize_motion(v))
}

fn format_device_subtitle(pad: &Device) -> String {
    let backend = pad.backend.trim();
    let id = match (backend.is_empty(), pad.vendor == 0 && pad.product == 0) {
        (false, true) => backend.to_string(),
        (false, false) => format!("{backend}  ·  {:04X}:{:04X}", pad.vendor, pad.product),
        (true, false) => format!("{:04X}:{:04X}", pad.vendor, pad.product),
        (true, true) => String::new(),
    };
    let name = pad.name.trim();
    match (name.is_empty(), id.is_empty()) {
        (false, false) => format!("{name}     {id}"),
        (false, true) => name.to_string(),
        (true, false) => id,
        (true, true) => t!("Unknown").to_string(),
    }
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
    fn action(&self, ui: &Ui, id: &'static str, slot: usize, label: &str, enabled: bool) -> bool {
        let cx = FOOTER_X[slot];
        let rect = self.box_at(cx, FOOTER_Y, FOOTER_W, FOOTER_H);
        let hit = ui.interact(rect, Id::unique(id), if enabled { Sense::click() } else { Sense::hover() });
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
        self.center(cx, FOOTER_Y, FOOTER_W - 20., label, fg, 19.);
        enabled && hit.clicked()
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
        let on = view.live.as_ref().is_some_and(|l| Buttons::from_live(l).0 & bit != 0);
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

    fn side(&self, cx: f32, left: bool, live: &LiveInput, c: PadCalibration) {
        let t = self.t;
        let (label, trigger, raw, stick, rz, cal, deadzone) = if left {
            (
                t!("Left stick"),
                "LT",
                [live.raw_lx, live.raw_ly],
                [live.lx, live.ly],
                live.raw_lt,
                live.lt,
                c.left_deadzone,
            )
        } else {
            (
                t!("Right stick"),
                "RT",
                [live.raw_rx, live.raw_ry],
                [live.rx, live.ry],
                live.raw_rt,
                live.rt,
                c.right_deadzone,
            )
        };
        let deadzone = sanitize_calibration_fraction(deadzone);
        let threshold = sanitize_calibration_fraction(c.trigger_threshold);
        let rz = sanitize_trigger(rz);
        let cal = sanitize_trigger(cal);
        self.text(cx - 149., 156., 162., Align2::LEFT_CENTER, label, t.text, 23.);
        self.text(
            cx + 149.,
            156.,
            134.,
            Align2::RIGHT_CENTER,
            &t!("Deadzone {pct}%", pct = (deadzone * 100.).round() as u32),
            t.text_dim,
            17.,
        );
        let radius = 99. * self.s;
        let center = self.point(cx, 292.);
        self.p.circle_filled(center, radius, t.bg);
        if deadzone > 0.0 {
            self.p.circle_filled(center, radius * deadzone, w::mix(t.bg, t.away, 0.32));
        }
        self.p.circle_stroke(center, radius, Stroke::new(1.6 * self.s, t.border));
        for unit in [vec2(1., 0.), vec2(0., 1.)] {
            self.p.line_segment(
                [center - unit * radius, center + unit * radius],
                Stroke::new(self.s, t.border),
            );
        }
        let marker = |values: [f32; 2]| center + stick_offset(values) * radius;
        let active = marker(stick);
        self.p.line_segment([center, active], Stroke::new(3. * self.s, t.accent));
        self.p.circle_filled(active, 7.5 * self.s, t.accent);
        self.p
            .circle_stroke(marker(raw), 12. * self.s, Stroke::new(2.4 * self.s, t.text));
        self.p
            .circle_stroke(self.point(cx - 135., 427.), 6. * self.s, Stroke::new(2. * self.s, t.text));
        self.p.circle_filled(self.point(cx - 135., 455.), 6. * self.s, t.accent);
        self.center(cx + 5., 427., 250., &format_stick_axes(raw), t.text_dim, 18.);
        self.center(cx + 5., 455., 250., &format_stick_axes(stick), t.text, 19.);
        self.text(cx - 149., 501., 54., Align2::LEFT_CENTER, trigger, t.text, 22.);
        self.text(
            cx + 149.,
            501.,
            235.,
            Align2::RIGHT_CENTER,
            &format_trigger_pair(rz, cal),
            t.text,
            20.,
        );
        let track = self.box_at(cx, 536., 297., 16.);
        let round = paint::radius(5. * self.s);
        self.p.rect_filled(track, round, t.bg);
        if rz > 0.0 {
            self.p.rect_filled(
                Rect::from_min_size(track.min, vec2(track.width() * rz, track.height())),
                round,
                t.text_dim,
            );
        }
        if cal > 0.0 {
            self.p.rect_filled(
                Rect::from_min_size(track.min, vec2(track.width() * cal, track.height())),
                round,
                t.accent,
            );
        }
        let line = track.left() + threshold * track.width();
        self.p.vline(
            line,
            track.top() - 4. * self.s..=track.bottom() + 4. * self.s,
            Stroke::new(2.5 * self.s, t.away),
        );
        self.center(
            cx,
            575.,
            306.,
            &t!("Threshold {pct}%", pct = (threshold * 100.).round() as u32),
            t.text_dim,
            17.,
        );
    }

    fn buttons(&self, view: &View) {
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
    }
    fn motion(&self, pad: &Device, l: &LiveInput, reason: &MotionReason, c: PadCalibration) {
        let t = self.t;
        if pad.has_gyro && c.gyro_enabled && l.has_motion {
            for (y, label, values) in [
                (522., t!("Gyroscope (rad/s)"), l.gyro),
                (561., t!("Accelerometer (m/s²)"), l.accel),
            ] {
                self.text(455., y, 176., Align2::LEFT_CENTER, label, t.text_dim, 16.);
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

fn detail_number(value: Option<f32>, digits: usize) -> String {
    value.map_or_else(|| t!("Unavailable").into(), |v| format!("{v:+.digits$}"))
}

fn detail_axes<const N: usize>(values: [Option<f32>; N], digits: usize) -> String {
    ["X", "Y", "Z"].into_iter().zip(values)
        .map(|(axis, value)| format!("{axis} {}", detail_number(value, digits)))
        .collect::<Vec<_>>().join("     ")
}

impl Canvas<'_> {
    fn detail_tabs(&self, ui: &Ui, active: Section, tabs_enabled: bool, motion_capable: bool) -> Option<Section> {
        let mut picked = None;
        for (i, (section, label)) in Section::available(motion_capable).iter().copied().zip([
            t!("General"), t!("Left stick"), t!("Right stick"), t!("Motion sensors"),
        ]).enumerate() {
            let x = 700.0 + i as f32 * 148.0;
            let rect = self.box_at(x, 86.0, 136.0, 42.0);
            let enabled = tabs_enabled && ui.is_enabled();
            let response = ui.interact(rect, Id::unique(("calibration-readback-section", i)),
                if enabled { Sense::click() } else { Sense::hover() });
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
            self.center(x, 86.0, 124.0, label, fg, 17.0);
            if enabled && response.clicked() { picked = Some(section); }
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
            self.text(455.0, y, 176.0, Align2::LEFT_CENTER, label, self.text_dim_color(), 16.0);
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
            self.text(190.0, y, 344.0, Align2::LEFT_CENTER, label, self.text_dim_color(), 22.0);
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
    draw(ui, t, user_scale, pad, view, c, leaving, swap, controls, None).0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_read_only(
    ui: &mut Ui, t: &Theme, user_scale: f32, pad: &Device, view: &View, c: PadCalibration,
    leaving: bool, swap: bool, section: Section, sample: Option<Sample>, motion_capable: bool, tabs_enabled: bool,
) -> (bool, Option<Section>) {
    let ((close, _, _), picked) = draw(ui, t, user_scale, pad, view, c, leaving, swap,
        None, Some((section, sample, motion_capable, tabs_enabled)));
    (close, picked)
}

#[allow(clippy::too_many_arguments)]
fn draw(
    ui: &mut Ui, t: &Theme, user_scale: f32, pad: &Device, view: &View, c: PadCalibration,
    leaving: bool, swap: bool, controls: Option<TestControls>, detail: Option<(Section, Option<Sample>, bool, bool)>,
) -> ((bool, bool, bool), Option<Section>) {
    let gyro = controls.and_then(|actions| actions.gyro);
    let c = c.clamped();
    let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx());
    let screen = ui.max_rect();
    let safe_w = if screen.width().is_finite() { screen.width().max(0.0) } else { 0.0 };
    let safe_h = if screen.height().is_finite() { screen.height().max(0.0) } else { 0.0 };
    let s = (safe_w / 1280.0).min(safe_h / 720.0).max(0.01);
    let text_scale = if user_scale.is_finite() {
        user_scale.clamp(0.94 * s, 1.08 * s)
    } else {
        s
    };
    let d = Canvas {
        p: ui.painter(),
        t,
        steam_skin,
        at: screen.center() - vec2(640., 360.) * s,
        s,
        text_scale,
    };
    let text_col = d.text_color();
    let dim_col = d.text_dim_color();
    let accent_col = d.accent_color();
    d.p.rect_filled(screen, 0, d.bg_color());
    d.text(44., 43., 660., Align2::LEFT_CENTER, t!("Controller input test"), text_col, 34.);
    d.text(
        44.,
        88.,
        if detail.is_some() { 570.0 } else { 840.0 },
        Align2::LEFT_CENTER,
        &format_device_subtitle(pad),
        dim_col,
        19.,
    );
    let picked = detail.and_then(|(section, _, capable, enabled)|
        d.detail_tabs(ui, section, !leaving && enabled, capable));
    let mut calibrate_clicked = false;
    if let Some((section, sample, capable, _)) = detail.filter(|(section, _, _, _)| *section != Section::General) {
        d.read_only_detail(section, sample, capable, view, c);
    } else if let Some(live) = view.live.as_ref()
        .filter(|_| detail.is_none_or(|(_, sample, _, _)| sample.is_some())) {
        d.p.circle_stroke(d.point(951., 47.), 7. * s, Stroke::new(2. * s, text_col));
        d.text(968., 47., 111., Align2::LEFT_CENTER, t!("Raw"), dim_col, 18.);
        d.p.circle_filled(d.point(1081., 47.), 7. * s, accent_col);
        d.text(1098., 47., 146., Align2::LEFT_CENTER, t!("Calibrated"), text_col, 18.);
        d.card(222., 362., 360., 484.);
        d.card(1058., 362., 360., 484.);
        d.card(640., 362., 436., 484.);
        if let Some((_, Some(sample), capable, _)) = detail {
            // Do not draw the original visualizer's sanitized zero markers
            // for a missing axis. The individual valid values remain in the
            // side tab; ordinary (non-read-only) testing is unchanged.
            for (center, left, side, label) in [
                (222.0, true, sample.left, t!("Left stick")),
                (1058.0, false, sample.right, t!("Right stick")),
            ] {
                if side.complete() {
                    d.side(center, left, live, c);
                } else {
                    d.center(center, 156.0, 306.0, label, text_col, 23.0);
                    d.center(center, 362.0, 306.0, t!("Unavailable"), dim_col, 18.0);
                }
            }
            d.buttons(view);
            d.read_only_motion_summary(sample, capable, &view.motion_reason, c);
        } else {
            d.side(222., true, live, c);
            d.side(1058., false, live, c);
            d.buttons(view);
            d.motion(pad, live, &view.motion_reason, c);
        }
        if let Some(cal_ui) = gyro {
            match cal_ui.state {
                CalibrationState::Sampling { collected, target, .. } => {
                    let bar = d.box_at(640., 590., 360., 14.);
                    let bar_rad = if steam_skin { CornerRadius::same(4) } else { paint::radius(6. * s) };
                    d.p.rect_filled(bar, bar_rad, d.bg_color());
                    let frac = cal_ui.progress.clamp(0.0, 1.0);
                    if frac > 0.0 {
                        d.p.rect_filled(
                            Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height())),
                            bar_rad,
                            accent_col,
                        );
                    }
                    let status = format!("{} ({collected}/{target})", t!("Calibrating…"));
                    d.center(640., 590., 350., &status, text_col, 13.);
                }
                _ if cal_ui.can_calibrate => {
                    if cal_ui.bias.calibrated {
                        let [bx, by, bz] = cal_ui.bias.offset_deg_s;
                        let bias_txt = format!("Bias ({bx:+.2}, {by:+.2}, {bz:+.2})");
                        d.center(640., 590., 350., &bias_txt, dim_col, 13.);
                    }
                    calibrate_clicked = d.action(ui, "calibrate-gyro-drift", 0,
                        t!("Calibrate Gyro Zero-Drift"), !leaving);
                }
                _ => {}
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
    let notice = if leaving {
        t!("Release the controls and center the sticks to return.")
    } else if detail.is_some() {
        t!("Read-only")
    } else if gyro.is_some_and(|g| matches!(g.state, CalibrationState::Sampling { .. })) {
        t!("Calibrating…")
    } else if c.nintendo_layout {
        t!("Showing input before Nintendo button remapping.")
    } else {
        t!("A dot marks each button you have pressed. No settings will change.")
    };
    d.text(44., 619., 1192., Align2::LEFT_CENTER, notice, dim_col, 16.);
    let (receipt, can_probe) = controls.map(|a| (a.receipt, a.can_probe))
        .unwrap_or((super::ProbeReceipt::NoEndpoint, false));
    let probe_label = format!("Y · {}", t!("Test vibration"));
    let rumble_clicked = detail.is_none()
        && d.action(ui, "pad-test-vibration", 1, &probe_label, can_probe && !leaving);
    if detail.is_some() { d.center(640.0, FOOTER_Y, 369.0, "LB / RB", dim_col, 20.0); }
    // Keep the receipt's subject clear even for short localized values like "Off".
    let (count, interval) = controls.map(|c| (c.probe_count, c.probe_interval_ms)).unwrap_or_default();
    // Keep the sequence before the potentially lengthy driver receipt so it survives clipping.
    let sequence = super::probe_label(t!("Vibration test").to_owned(), count, interval);
    if detail.is_none() {
        d.center(640., 703., 1180., &format!("{sequence}: {}", receipt.label()), dim_col, 17.);
    }
    let button = if swap { "A" } else { "B" };
    let label = if leaving {
        t!("Returning…").to_string()
    } else {
        t!("Hold {button} to return", button = button)
    };
    let close_clicked = d.action(ui, "close-controller-test", 2, &label, !leaving);
    ((close_clicked, calibrate_clicked, rumble_clicked), picked)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            gyro: Some(GyroCalUi { state: CalibrationState::Idle, progress: 0.0,
                bias: GyroBias::default(), can_calibrate: true }),
            can_probe: true, probe_count: 2, probe_interval_ms: Some(600), receipt: super::super::ProbeReceipt::Unverified,
        };
        for skin in [None, Some(ActiveSkin::AuroraDefault), Some(ActiveSkin::SteamGameMode)] {
            for (width, height, dpi) in [(1280., 720., 1.), (1280., 720., 1.5), (1920., 1080., 1.5)] {
                let ctx = test_context();
                if let Some(skin) = skin {
                    crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, skin);
                }
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(width / dpi, height / dpi));
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    assert_eq!(draw_with_gyro(ui, &Theme::default(), 1., &pad, &view,
                        PadCalibration::default(), false, false, Some(controls)), (false, false, false));
                });
                out.textures_delta.clear();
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
    fn read_only_general_routes_only_supported_tabs_and_hides_missing_axes() {
        for capable in [false, true] {
            let ctx = test_context();
            let pad = Device { id: "fixture".into(), name: "Pad".into(), backend: "SDL3",
                vendor: 1, product: 2, has_gyro: capable };
            let live = LiveInput { raw_lx: f32::NAN, has_motion: true,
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
            out.textures_delta.clear();
            for i in 0usize..3 {
                assert!(ctx.read_response(Id::unique(("calibration-readback-section", i))).is_some());
            }
            assert_eq!(ctx.read_response(Id::unique(("calibration-readback-section", 3usize))).is_some(), capable);
            assert!(ctx.read_response(Id::unique("pad-test-vibration")).is_none());
            assert!(ctx.read_response(Id::unique("calibrate-gyro-drift")).is_none());
            assert!(ctx.read_response(Id::unique("close-controller-test")).is_some());
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
                if text.galley.job.text == t!("Unavailable"))));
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
        assert_eq!(format_device_subtitle(&base), "Odin 3     SDL3  ·  045E:028E");

        let no_vid = Device { vendor: 0, product: 0, ..base.clone() };
        assert_eq!(format_device_subtitle(&no_vid), "Odin 3     SDL3");

        let no_backend = Device { backend: "  ", ..base.clone() };
        assert_eq!(format_device_subtitle(&no_backend), "Odin 3     045E:028E");

        let minimal = Device { name: "  ".into(), backend: "", vendor: 0, product: 0, ..base };
        assert_eq!(format_device_subtitle(&minimal), t!("Unknown"));
    }

    #[test]
    fn draw_stays_finite_and_in_bounds_with_nan_and_out_of_range_inputs() {
        let ctx = test_context();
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
        output.textures_delta.clear();
    }
}
