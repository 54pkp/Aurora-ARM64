use super::{Buttons, Device, MotionReason, View};
use crate::bigpicture::paint;
use client::{LiveInput, PadCalibration};
use egui::{Align2, Color32, Id, Painter, Pos2, Rect, Sense, Stroke, Ui, vec2};
use i18n::t;
use ui::{Theme, widgets as w};

/// A fixed aspect ratio keeps both analog readouts comparable and avoids
/// scrolling the test with the same sticks that are being inspected.
struct Canvas<'a> {
    p: &'a Painter,
    t: &'a Theme,
    at: Pos2,
    s: f32,
    text_scale: f32,
}

impl Canvas<'_> {
    fn point(&self, x: f32, y: f32) -> Pos2 {
        self.at + vec2(x, y) * self.s
    }
    fn box_at(&self, x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect::from_center_size(self.point(x, y), vec2(width, height) * self.s)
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
            .rect_filled(self.box_at(x, y, w, h), paint::radius(18.0 * self.s), self.t.surface);
    }
    fn key(&self, x: f32, y: f32, width: f32, label: &str, bit: u32, view: &View) {
        let t = self.t;
        let seen = view.seen.0 & bit != 0;
        let on = view.live.as_ref().is_some_and(|l| Buttons::from_live(l).0 & bit != 0);
        let bg = if on {
            t.accent
        } else if seen {
            w::mix(t.raised, t.accent, 0.16)
        } else {
            t.raised
        };
        let r = self.box_at(x, y, width, 44.0);
        self.p.rect_filled(r, paint::radius(11.0 * self.s), bg);
        let color = if on {
            t.on_accent
        } else if seen {
            t.text
        } else {
            t.text_dim
        };
        self.center(x, y, width - 6.0, label, color, 19.0);
        if seen {
            self.p.circle_filled(
                self.point(x + width * 0.5 - 7.0, y - 15.0),
                2.8 * self.s,
                if on { t.on_accent } else { t.accent },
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
        self.p.circle_filled(center, radius * deadzone, w::mix(t.bg, t.away, 0.32));
        self.p.circle_stroke(center, radius, Stroke::new(1.6 * self.s, t.border));
        for unit in [vec2(1., 0.), vec2(0., 1.)] {
            self.p.line_segment(
                [center - unit * radius, center + unit * radius],
                Stroke::new(self.s, t.border),
            );
        }
        let marker = |values: [f32; 2]| {
            let v = vec2(values[0], -values[1]);
            center + v / v.length().max(1.0) * radius
        };
        let active = marker(stick);
        self.p.line_segment([center, active], Stroke::new(3. * self.s, t.accent));
        self.p.circle_filled(active, 7.5 * self.s, t.accent);
        self.p
            .circle_stroke(marker(raw), 12. * self.s, Stroke::new(2.4 * self.s, t.text));
        let values = |xy: [f32; 2]| format!("X {:+.2}    Y {:+.2}", xy[0], xy[1]);
        self.p
            .circle_stroke(self.point(cx - 135., 427.), 6. * self.s, Stroke::new(2. * self.s, t.text));
        self.p.circle_filled(self.point(cx - 135., 455.), 6. * self.s, t.accent);
        self.center(cx + 5., 427., 250., &values(raw), t.text_dim, 18.);
        self.center(cx + 5., 455., 250., &values(stick), t.text, 19.);
        self.text(cx - 149., 501., 54., Align2::LEFT_CENTER, trigger, t.text, 22.);
        self.text(
            cx + 149.,
            501.,
            235.,
            Align2::RIGHT_CENTER,
            &format!("{}%  →  {}%", (rz * 100.).round() as i32, (cal * 100.).round() as i32),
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
        let line = track.left() + c.trigger_threshold * track.width();
        self.p.vline(
            line,
            track.top() - 4. * self.s..=track.bottom() + 4. * self.s,
            Stroke::new(2.5 * self.s, t.away),
        );
        self.center(
            cx,
            575.,
            306.,
            &t!("Threshold {pct}%", pct = (c.trigger_threshold * 100.).round() as u32),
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
                    self.center(668. + i as f32 * 62., y, 60., &format!("{val:+.1}"), t.text, 16.);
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

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &mut Ui,
    t: &Theme,
    user_scale: f32,
    pad: &Device,
    view: &View,
    c: PadCalibration,
    leaving: bool,
    swap: bool,
) -> bool {
    let screen = ui.max_rect();
    let s = (screen.width() / 1280.0).min(screen.height() / 720.0).max(0.01);
    let d = Canvas {
        p: ui.painter(),
        t,
        at: screen.center() - vec2(640., 360.) * s,
        s,
        text_scale: user_scale.clamp(0.94 * s, 1.08 * s),
    };
    d.p.rect_filled(screen, 0, t.bg);
    d.text(44., 43., 660., Align2::LEFT_CENTER, t!("Controller input test"), t.text, 34.);
    let id = if pad.vendor == 0 && pad.product == 0 {
        pad.backend.to_string()
    } else {
        format!("{}  ·  {:04X}:{:04X}", pad.backend, pad.vendor, pad.product)
    };
    d.text(
        44.,
        88.,
        840.,
        Align2::LEFT_CENTER,
        &format!("{}     {id}", pad.name),
        t.text_dim,
        19.,
    );
    if let Some(live) = view.live.as_ref() {
        d.p.circle_stroke(d.point(951., 47.), 7. * s, Stroke::new(2. * s, t.text));
        d.text(968., 47., 111., Align2::LEFT_CENTER, t!("Raw"), t.text_dim, 18.);
        d.p.circle_filled(d.point(1081., 47.), 7. * s, t.accent);
        d.text(1098., 47., 146., Align2::LEFT_CENTER, t!("Calibrated"), t.text, 18.);
        d.card(222., 362., 360., 484.);
        d.card(1058., 362., 360., 484.);
        d.card(640., 362., 436., 484.);
        d.side(222., true, live, c);
        d.side(1058., false, live, c);
        d.buttons(view);
        d.motion(pad, live, &view.motion_reason, c);
    } else {
        let message = if view.disconnected {
            t!("Controller disconnected. Return to settings and select it again.")
        } else {
            t!("Waiting for controller data…")
        };
        d.center(640., 356., 1160., message, t.text, 27.);
    }
    let notice = if leaving {
        t!("Release the controls and center the sticks to return.")
    } else if c.nintendo_layout {
        t!("Showing input before Nintendo button remapping.")
    } else {
        t!("A dot marks each button you have pressed. No settings will change.")
    };
    d.text(44., 659., 830., Align2::LEFT_CENTER, notice, t.text_dim, 19.);
    let finish = d.box_at(1074., 659., 328., 62.);
    let hit = ui.interact(finish, Id::unique("close-controller-test"), Sense::click());
    d.p.rect_filled(
        finish,
        paint::radius(13. * s),
        if hit.hovered() { t.accent } else { t.raised },
    );
    let button = if swap { "A" } else { "B" };
    let label = if leaving {
        t!("Returning…").to_string()
    } else {
        t!("Hold {button} to return", button = button)
    };
    d.center(
        1074.,
        659.,
        314.,
        &label,
        if hit.hovered() { t.on_accent } else { t.text },
        21.,
    );
    hit.clicked()
}
