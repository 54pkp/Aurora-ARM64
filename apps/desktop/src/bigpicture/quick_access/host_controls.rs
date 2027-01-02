use super::super::nav_sound::Cue;
use super::super::steam_skin_panels::SteamSkinPalette;
use super::super::system::{Backlight, Output, RadioError, SystemMonitor, SystemStatus,
    display_ergonomics::{backlight_track_fraction, handheld_backlight}};
use super::{
    BigPicture, DrawerRows, Frame, Step, icons, play_sound, qa_button, qa_caption, qa_id,
    qa_tile, qa_toggle, t,
};
use super::{
    app_volume_target::{
        AudioScope, Intent, MixerOpenerGate, MixerTerminalKind, MixerTerminalNote,
        ShortcutAuthority, ShortcutIdentity, draw_mixer_opener,
    },
    paint, w,
};
use super::super::Playback;
use egui::{Align2, pos2};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Instant;

// A malformed snapshot must never drive a slider or a write past 100%.
fn host_snapshot_needs_settle(output: bool, light: bool, mute: bool, bluetooth: bool) -> bool {
    !(output && light && mute && bluetooth)
}

#[test]
fn stable_host_controls_do_not_schedule_another_frame() {
    assert!(!host_snapshot_needs_settle(true, true, true, true));
    for changed in 0..4 {
        let same = std::array::from_fn::<_, 4, _>(|idx| idx != changed);
        assert!(host_snapshot_needs_settle(same[0], same[1], same[2], same[3]));
    }
}

fn clamp_percent(percent: u8) -> u8 {
    percent.min(100)
}

// A zero on the perceptual scale can be a visible physical floor. Do not
// invent a percentage or change the value used for the rail, step or write.
fn special_level_readout(steam: bool, muted: bool, percent: Option<u8>, physical_raw: Option<u32>) -> Option<&'static str> {
    if !steam { return None; }
    if muted { return Some(t!("Muted")); }
    (percent == Some(0) && physical_raw.is_some_and(|v| v > 0)).then(|| t!("Minimum"))
}

// A pending backlight write has no new input witness, but the controls
// snapshot deliberately retains the last observed raw/percent. Keep that
// measured value visible without passing it to the write-admission path.
fn host_brightness_display(
    confirmed: Option<(u8, u32)>, pending: bool, endpoint: bool, masked: bool,
    measured: Option<u8>, raw: Option<u32>,
) -> Option<(u8, u32)> {
    if masked || !endpoint { return None; }
    confirmed.or_else(|| {
        if !pending { return None; }
        Some((measured.filter(|&value| value <= 100)?, raw?))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostTrackContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HostTrackView {
    viewport: egui::ViewportId,
    rect: egui::Rect,
    visible: egui::Rect,
    travel: egui::Rect,
    ink: egui::Rect,
    radius: f32,
    drag_radius: f32,
}

impl HostTrackView {
    fn contains_start(self, pos: egui::Pos2, fraction: f32) -> bool {
        let center = pos2(self.travel.left() + self.travel.width() * fraction, self.travel.center().y);
        self.visible.contains(pos) && (self.ink.contains(pos)
            || (self.radius > 0.0 && center.distance_sq(pos) <= self.radius * self.radius))
    }

    fn contains_drag(self, pos: egui::Pos2) -> bool {
        pos.x.is_finite() && pos.y.is_finite() && self.visible.contains(pos)
            && (pos.y - self.travel.center().y).abs() <= self.drag_radius
    }

    fn value(self, pos: egui::Pos2, minimum: u8) -> Option<u8> {
        if !self.contains_drag(pos) || !self.travel.is_positive() { return None; }
        let value = (((pos.x - self.travel.left()) / self.travel.width()).clamp(0.0, 1.0)
            * 100.0).round() as u8;
        let value = value.clamp(minimum, 100);
        // A clipped endpoint (including the quantized/floor center) cannot
        // become writable just because a visible part of the rail is pressed.
        super::visible_qam_tick(self.travel, self.visible, f32::from(value) / 100.0).then_some(value)
    }
}

#[derive(Clone, Copy, Debug)]
struct HostTrackPress {
    contact: HostTrackContact,
    pos: egui::Pos2,
}

#[derive(Default)]
struct HostLevelTrack {
    painted: Option<(u64, HostTrackView, f32)>,
    frame: Option<u64>,
    press: Option<HostTrackPress>,
}

impl HostLevelTrack {
    fn retire(&mut self) {
        self.painted = None;
        self.press = None;
    }

    /// One new down on the previously and currently painted rail owns this
    /// exact row. A continuation can use explicit motion even if the drawer
    /// has suppressed its click response after classifying a horizontal drag.
    /// Hover, a silent held pointer and a release from another contact never
    /// manufacture another intent.
    fn pointer(
        &mut self, frame: u64, view: Option<HostTrackView>, fraction: f32,
        events: &[egui::Event], projected: Option<egui::Pos2>, held: bool,
        owns_down: bool, focused: bool, ready: bool,
    ) -> Option<egui::Pos2> {
        use egui::{Event, PointerButton, TouchPhase};
        if self.frame == Some(frame) {
            if self.painted.map(|(_, v, _)| v) != view { self.retire(); }
            return None;
        }
        self.frame = Some(frame);
        let previous = self.painted.take();
        let old_press = self.press.take();
        let view = view?;
        self.painted = Some((frame, view, fraction));
        let (prior_frame, prior_view, prior_fraction) = previous?;
        if prior_frame.checked_add(1) != Some(frame) || prior_view != view { return None; }

        let projection = super::super::input::primary_projection(events, old_press.is_some());
        if projection.retired.is_some() { return None; }
        let mut down = None;
        let mut up = None;
        let mut mouse_motion = None;
        let mut touch = None;
        let mut touch_start = None;
        let mut touch_motion = None;
        let mut touch_end = None;
        let mut following_press = old_press.is_some();
        for event in events {
            match *event {
                Event::WindowFocused(false) => return None,
                Event::PointerButton { button: PointerButton::Primary, pressed: true, pos, .. } => {
                    if following_press || down.replace(pos).is_some() || up.is_some() { return None; }
                    following_press = true;
                }
                Event::PointerButton { button: PointerButton::Primary, pressed: false, pos, .. } => {
                    if !following_press || up.replace(pos).is_some() || !view.contains_drag(pos) { return None; }
                    following_press = false;
                }
                Event::PointerMoved(pos) if following_press => {
                    if !view.contains_drag(pos) { return None; }
                    mouse_motion = Some(pos);
                }
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let source = HostTrackContact::Touch(device_id, id);
                    if touch.is_some_and(|prior| prior != source) || touch_end.is_some()
                        || !view.contains_drag(pos) { return None; }
                    touch = Some(source);
                    match phase {
                        TouchPhase::Start if old_press.is_none() && touch_start.is_none() => touch_start = Some(pos),
                        TouchPhase::Move if old_press.is_some() || touch_start.is_some() => touch_motion = Some(pos),
                        TouchPhase::End if old_press.is_some() || touch_start.is_some() => touch_end = Some(pos),
                        _ => return None,
                    }
                }
                _ => {}
            }
        }
        let (contact, initial, began) = if let Some(origin) = down {
            if old_press.is_some() || !owns_down || !ready
                || !view.contains_start(origin, fraction)
                || !prior_view.contains_start(origin, prior_fraction) { return None; }
            let contact = if let Some(source) = touch {
                if touch_start != Some(origin) { return None; }
                source
            } else { HostTrackContact::Mouse };
            (contact, origin, true)
        } else {
            let earlier = old_press?;
            if !focused || touch_start.is_some() { return None; }
            (earlier.contact, earlier.pos, false)
        };

        if touch.is_some_and(|source| source != contact) || (up.is_some() && held) {
            return None;
        }
        let next = match contact {
            HostTrackContact::Mouse => {
                if touch.is_some() { return None; }
                up.or(mouse_motion).unwrap_or(initial)
            }
            HostTrackContact::Touch(..) => {
                if touch_end != up { return None; }
                let native = touch_end.or(touch_motion).or(touch_start).unwrap_or(initial);
                // On Wayland the primary pointer is a projection, not the
                // contact identity. Only this touch's actual position may move it.
                if mouse_motion.is_some_and(|p| p != native) { return None; }
                native
            }
        };
        if !view.contains_drag(next) || projected.is_some_and(|pos| pos != next)
            || (!held && up.is_none()) { return None; }
        if held && up.is_none() {
            self.press = Some(HostTrackPress { contact, pos: next });
        }
        (ready && (began || next != initial)).then_some(next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostLevelIntent {
    value: u8,
    pointer: bool,
}

// Use the existing painters in both host presentations, but never delegate the
// write decision to the generic whole-row level handler. The special readout
// may become a numeric percentage mid-drag; it is the same painted control.
fn host_level(
    rows: &mut DrawerRows<'_>, step: Step, key: &str, icon: &str, label: &str,
    current: Option<u8>, minimum: u8, writable: bool, special: Option<&str>,
    track: &mut HostLevelTrack, same_endpoint: bool, ready: bool,
) -> Option<HostLevelIntent> {
    let steam = super::is_steam_skin(rows.ui.ctx());
    let s = rows.s;
    // Drawer fade is paint only; never admit an absolute or controller
    // backlight edit, or retain a previous touch, through a translucent pass.
    let writable = writable && current.is_some() && (key != "brightness"
        || (rows.ui.is_enabled() && rows.ui.is_visible() && rows.ui.opacity() >= 0.99));
    let rect = if steam { super::steam_qam_field_rect(rows, 64.0) } else { rows.next_rect(80.0) };
    let item = qa_id(key);
    let value = special.unwrap_or_else(|| super::level_readout(current));
    let fraction = backlight_track_fraction(current.unwrap_or(0));
    if writable { rows.focus.mark_steppable(item); }
    let (hit, bar, radius, full_rail) = if steam {
        let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
        let hit = writable.then(|| rows.focus.item(rows.ui, item, rect, clip, rows.place));
        let glyph = super::QamLevelGlyph::for_host_level(key, icon);
        let known = current.is_some() && glyph.is_some();
        let rail = if known { super::QamSliderRail::KnownHostLevel } else { super::QamSliderRail::Standard };
        let bar = super::paint_steam_sp_slider_row_with_focus(rows.ui.painter(), rect, glyph, None, label, value,
            fraction, hit.as_ref().is_some_and(|h| h.focused), s, &SteamSkinPalette::steam_deck_dark(), rail,
            (rows.active && rows.ui.is_enabled()).then_some(super::primitives::SpSliderFocus {
                id: item, animate: writable && rect.intersects(rows.clip),
            }));
        // Same nominal handle as the existing painter; a decorative focus
        // halo is not authority. Its center is the returned true travel.
        let slider_s = s.max((rect.width() / 300.0).min(s * 1.3).min(4.0));
        let full = known && rect.width() >= (320.0 * s).max(356.0) && rect.width() >= 144.0 * s;
        (hit, bar, 12.0 * slider_s, full)
    } else {
        let hit = writable.then(|| rows.tile(item, rect));
        let p = rows.ui.painter();
        if !writable {
            p.rect_filled(rect, paint::radius(12.0 * s), egui::Color32::from_white_alpha(9));
        }
        let pad = 18.0 * s;
        p.text(rect.min + egui::vec2(pad, 24.0 * s), Align2::LEFT_CENTER, icon, w::font(22.0 * s), rows.theme.accent);
        paint::line(p, rect.min + egui::vec2(pad + 34.0 * s, 24.0 * s), Align2::LEFT_CENTER,
            label, w::font_semibold(20.5 * s), rows.theme.text, rect.width() - 120.0 * s);
        p.text(rect.right_top() + egui::vec2(-pad, 24.0 * s), Align2::RIGHT_CENTER, value, w::font_semibold(19.0 * s), rows.theme.text_dim);
        let bar = egui::Rect::from_min_size(rect.left_bottom() + egui::vec2(pad, -24.0 * s),
            egui::vec2((rect.width() - pad * 2.0).max(1.0), 9.0 * s));
        paint::level_bar(p, rows.theme, bar, fraction, writable);
        (hit, bar, 0.0, false)
    };
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let view = (same_endpoint && writable && rows.active && rows.ui.is_enabled() && rows.ui.is_visible()
        && super::super::handoff::focused(rows.ui.ctx()) && !rows.ui.ctx().will_discard()
        && visible.is_positive() && bar.is_positive() && [bar.min.x, bar.min.y, bar.max.x, bar.max.y, radius]
            .into_iter().all(f32::is_finite))
        .then_some(HostTrackView {
            viewport: rows.ui.ctx().viewport_id(), rect, visible, travel: bar,
            ink: if full_rail { bar.expand2(egui::vec2(radius, 0.0)) } else { bar },
            radius, drag_radius: radius.max(12.0 * s) + bar.height() * 0.5,
        });
    let response = hit.as_ref().and_then(|h| h.response.as_ref());
    let owns_down = response.is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
    let focused = rows.focus.current == Some(item);
    let frame = rows.ui.ctx().cumulative_frame_nr();
    let (pointer_active, pointer) = rows.ui.input(|i| {
        let pointer_active = track.press.is_some() || i.pointer.primary_down()
            || i.pointer.primary_pressed() || i.pointer.primary_released()
            || i.raw.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        (pointer_active, track.pointer(frame, view, fraction, &i.raw.events,
            i.pointer.interact_pos(), i.pointer.primary_down(), owns_down, focused, ready))
    });
    if pointer_active {
        if let Some(p) = pointer {
            rows.focus.current = Some(item);
            rows.focus.by_pointer = true;
            return view?.value(p, minimum).filter(|pct| Some(*pct) != current)
                .map(|value| HostLevelIntent { value, pointer: true });
        }
        // Clicking the label/value still focuses the row through Focus::item;
        // its activation must not be reinterpreted as a controller A step.
        return None;
    }
    let hit = hit.filter(|_| rows.active && visible.is_positive() && ready)?;
    if step.item != Some(item) || rows.focus.current != Some(item) { return None; }
    let delta = step.for_item(item, hit.activated);
    if delta == 0 { return None; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if delta < 0 && current.is_some_and(|v| v <= minimum) { return None; }
    let pct = (i32::from(current?) + 5 * delta.signum()).clamp(i32::from(minimum), 100) as u8;
    Some(pct).filter(|pct| Some(*pct) != current).map(|value| HostLevelIntent { value, pointer: false })
}
#[cfg(test)]
use crate::test_textures::FrameTextures;

#[test]
fn w120_mt39_muted_host_readout_keeps_its_step_and_focus_on_the_live_painter() {
    use super::{Focus, Id, Place, Rangef, SpPalette, Theme};
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
        super::super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 520.0));
    let theme = Theme::daylight();
    let mut focus = Focus::default();
    let mut track = HostLevelTrack::default();
    let mut frame = |time, target, writable| {
        let mut change = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(time), ..Default::default()
        }, |ui| {
            focus.current = Some(qa_id(target));
            focus.begin(ui, None, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen, span: Rangef::new(120.0, 450.0),
                y: 150.0, s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            let step = Step { item: Some(qa_id("volume")), delta: 1 };
            change = host_level(&mut rows, step, "volume", icons::SPEAKER_X, "Volume",
                Some(50), 0, writable, Some("Muted"), &mut track, true, true).map(|intent| intent.value);
        });
        textures.finish(&mut out);
        let knob = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG && c.center.x > 200.0 => Some((c.center, c.radius)),
            _ => None,
        }).expect("muted volume knob");
        (knob, change)
    };
    let (rest, disabled) = frame(1.0, "no-focus", false);
    assert_eq!(disabled, None);
    let (live, step) = frame(1.01, "volume", true);
    assert_eq!(live.0, rest.0);
    assert!((live.1 / rest.1 - 1.4).abs() < 0.001);
    assert_eq!(step, Some(55));
    assert_eq!(frame(1.22, "volume", true).0, rest);
}

#[test]
fn w52_host_track_pointer_requires_current_painted_start_motion_and_contact() {
    use egui::{Event, Modifiers, PointerButton, Rect, TouchDeviceId, TouchId, TouchPhase};
    let rect = Rect::from_min_max(pos2(10.0, 10.0), pos2(350.0, 80.0));
    let bar = Rect::from_min_max(pos2(40.0, 54.0), pos2(320.0, 60.0));
    let scene = HostTrackView {
        viewport: egui::ViewportId::ROOT, rect, visible: rect, travel: bar,
        ink: bar, radius: 12.0, drag_radius: 15.0,
    };
    let v = Some(scene);
    let center = bar.center();
    let left = pos2(bar.left(), center.y);
    let right = pos2(bar.right(), center.y);
    let label = pos2(rect.right() - 16.0, rect.top() + 20.0);
    let outside = pos2(center.x, rect.bottom() + 1.0);
    let edge = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    let touch = |device, id, phase, pos| Event::Touch {
        device_id: TouchDeviceId(device), id: TouchId(id), phase, pos, force: None,
    };
    let mut gate = HostLevelTrack::default();
    assert_eq!(gate.pointer(1, v, 0.5, &[], None, false, false, true, true), None);
    assert_eq!(gate.pointer(2, v, 0.5, &[edge(label, true)], Some(label), true, true, true, true), None);
    assert_eq!(gate.pointer(3, v, 0.5, &[Event::PointerMoved(center)], Some(center), true, false, true, true), None);
    assert_eq!(gate.pointer(4, v, 0.5, &[edge(center, false)], Some(center), false, false, true, true), None);
    assert_eq!(gate.pointer(5, v, 0.5, &[edge(left, true)], Some(left), true, true, true, true), Some(left));
    assert_eq!(gate.pointer(5, v, 0.5, &[edge(left, true)], Some(left), true, true, true, true), None, "same frame cannot spend twice");
    assert_eq!(gate.pointer(6, v, 0.5, &[], Some(left), true, false, true, true), None, "held repaint is not motion");
    assert_eq!(gate.pointer(7, v, 0.5, &[Event::PointerMoved(right)], Some(right), true, false, true, true), Some(right));
    assert_eq!(scene.value(left, 0), Some(0));
    assert_eq!(scene.value(left, 5), Some(5));
    assert_eq!(scene.value(right, 0), Some(100));
    assert_eq!(gate.pointer(8, v, 0.5, &[Event::PointerMoved(outside), Event::PointerMoved(center)], Some(center), true, false, true, true), None, "crossing a row and returning in one batch still retires");
    assert_eq!(gate.pointer(9, v, 0.5, &[edge(center, false)], Some(center), false, false, true, true), None);

    let clipped = HostTrackView { visible: Rect::from_min_max(rect.min, pos2(bar.right() - 0.2, rect.bottom())), ..scene };
    assert!(clipped.contains_drag(pos2(bar.right() - 0.4, center.y)));
    assert_eq!(clipped.value(pos2(bar.right() - 0.4, center.y), 0), None, "rounded endpoint is clipped");
    assert!(!clipped.contains_start(right, 1.0));

    assert_eq!(gate.pointer(10, v, 0.5, &[touch(7, 1, TouchPhase::Start, center), edge(center, true)],
        Some(center), true, true, true, true), Some(center));
    assert_eq!(gate.pointer(11, v, 0.5, &[touch(7, 1, TouchPhase::Move, right), Event::PointerMoved(right)],
        Some(right), true, false, true, true), Some(right));
    assert_eq!(gate.pointer(12, v, 0.5, &[touch(8, 1, TouchPhase::Move, left), Event::PointerMoved(left)],
        Some(left), true, false, true, true), None, "foreign device cannot take over");
    assert_eq!(gate.pointer(13, v, 0.5, &[touch(7, 1, TouchPhase::Move, center), Event::PointerMoved(center)],
        Some(center), true, false, true, true), None);
    assert_eq!(gate.pointer(14, v, 0.5, &[touch(7, 1, TouchPhase::End, center), edge(center, false)],
        Some(center), false, false, true, true), None);
    assert_eq!(gate.pointer(15, v, 0.5, &[touch(7, 2, TouchPhase::Start, center), edge(center, true)],
        Some(center), true, true, true, true), Some(center));
    assert_eq!(gate.pointer(16, None, 0.5, &[], Some(center), true, false, true, true), None, "clipped/retargeted row");
    assert_eq!(gate.pointer(17, v, 0.5, &[touch(7, 2, TouchPhase::Move, right), Event::PointerMoved(right)],
        Some(right), true, false, true, true), None, "reveal must not revive contact");
    assert_eq!(gate.pointer(18, v, 0.5, &[touch(7, 2, TouchPhase::End, right), edge(right, false)],
        Some(right), false, false, true, true), None);
    assert_eq!(gate.pointer(19, v, 0.5, &[touch(7, 3, TouchPhase::Start, center), edge(center, true)],
        Some(center), true, true, true, true), Some(center));
    assert_eq!(gate.pointer(20, v, 0.5, &[touch(7, 3, TouchPhase::Cancel, center), edge(center, false)],
        Some(center), false, false, true, true), None, "cancel batch retired");
    assert_eq!(gate.pointer(22, v, 0.5, &[edge(center, true)], Some(center), true, true, true, true), None,
        "a missed paint invalidates the previous widget");
}

#[test]
fn w120_mt39_host_track_painted_two_rows_multiframe_touch_and_pad() {
    use super::{Focus, Id, Place, Rangef, Theme};
    use egui::{Event, Modifiers, PointerButton, Rect, TouchDeviceId, TouchId, TouchPhase};
    use super::super::steam_skin_switch::ActiveSkin;
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 520.0));
    let touch = |id, phase, pos| {
        let mut events = vec![
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None },
            Event::PointerMoved(pos),
        ];
        if phase != TouchPhase::Move {
            events.push(Event::PointerButton { pos, button: PointerButton::Primary,
                pressed: phase == TouchPhase::Start, modifiers: Modifiers::NONE });
        }
        events
    };
    for (scale, skin, special) in [
        (1.0, ActiveSkin::SteamGameMode, true), (1.5, ActiveSkin::SteamGameMode, true),
        (1.0, ActiveSkin::SteamGameMode, false), (1.5, ActiveSkin::SteamGameMode, false),
        (1.0, ActiveSkin::LegacyCompatibility, false), (1.5, ActiveSkin::LegacyCompatibility, false),
    ] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        let theme = Theme::daylight();
        let mut focus = Focus::default();
        let vol_id = qa_id("volume");
        let bright_id = qa_id("brightness");
        focus.current = Some(vol_id);
        let mut volume = HostLevelTrack::default();
        let mut brightness = HostLevelTrack::default();
        let mut time = 1.0;
        let mut frame = |events: Vec<Event>, clip: Rect, same: [bool; 2], pad: bool| {
            time += 0.1;
            let mut intents = [None; 2];
            let mut views = [None; 2];
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                events, ..Default::default() }, |ui| {
                if pad { focus.current = Some(vol_id); }
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span: Rangef::new(120.0, 620.0),
                    y: 90.0, s: scale, active: true, place: Place::Page, open_style: true,
                };
                let step = Step { item: pad.then_some(vol_id), delta: if pad { 1 } else { 0 } };
                intents[0] = host_level(&mut rows, step, "volume", icons::SPEAKER_X, "Volume",
                    Some(50), 0, true, special.then_some("Muted"), &mut volume, same[0], true);
                intents[1] = host_level(&mut rows, step, "brightness", icons::SPARKLE, "Brightness",
                    Some(0), 5, true, special.then_some("Minimum"), &mut brightness, same[1], true);
                views[0] = volume.painted.map(|(_, view, _)| view);
                views[1] = brightness.painted.map(|(_, view, _)| view);
                rows.focus.end(&[vol_id, bright_id], vol_id);
            });
            textures.finish(&mut out);
            (intents, views)
        };
        let all = [true, true];
        let (_, [v, b]) = frame(vec![], screen, all, false);
        let (v, b) = (v.expect("painted volume"), b.expect("painted brightness"));
        let no = [None, None];
        let label = pos2(v.rect.right() - 18.0 * scale, v.rect.top() + 20.0 * scale);
        let v_left = pos2(v.travel.left(), v.travel.center().y);
        let v_right = pos2(v.travel.right(), v.travel.center().y);
        let b_left = pos2(b.travel.left(), b.travel.center().y);
        let b_right = pos2(b.travel.right(), b.travel.center().y);
        assert_eq!(frame(touch(1, TouchPhase::Start, label), screen, all, false).0, no);
        assert_eq!(frame(touch(1, TouchPhase::Move, v_right), screen, all, false).0, no);
        assert_eq!(frame(touch(1, TouchPhase::End, v_right), screen, all, false).0, no);
        let intent = |value| Some(HostLevelIntent { value, pointer: true });
        assert_eq!(frame(touch(2, TouchPhase::Start, v_left), screen, all, false).0, [intent(0), None]);
        assert_eq!(frame(touch(2, TouchPhase::Move, v_right), screen, all, false).0, [intent(100), None]);
        assert_eq!(frame(touch(2, TouchPhase::Move, b_right), screen, all, false).0, no);
        assert_eq!(frame(touch(2, TouchPhase::Move, v_left), screen, all, false).0, no);
        assert_eq!(frame(touch(2, TouchPhase::End, v_left), screen, all, false).0, no);
        assert_eq!(frame(touch(3, TouchPhase::Start, b_left), screen, all, false).0, [None, intent(5)]);
        assert_eq!(frame(touch(3, TouchPhase::Move, b_right), screen, all, false).0, [None, intent(100)]);
        assert_eq!(frame(vec![], screen, [true, false], false).0, no, "backlight target lost");
        assert_eq!(frame(touch(3, TouchPhase::Move, b_left), screen, all, false).0, no);
        assert_eq!(frame(touch(3, TouchPhase::End, b_left), screen, all, false).0, no);
        let cut = Rect::from_min_max(screen.min, pos2(screen.right(), v.travel.top() - scale));
        assert_eq!(frame(touch(4, TouchPhase::Start, v_left), cut, all, false).0, no);
        assert_eq!(frame(touch(4, TouchPhase::Move, v_right), screen, all, false).0, no);
        assert_eq!(frame(touch(4, TouchPhase::End, v_right), screen, all, false).0, no);
        frame(vec![], screen, all, false);
        assert_eq!(frame(vec![], screen, all, true).0,
            [Some(HostLevelIntent { value: 55, pointer: false }), None]);
    }
}
#[test]
fn drawer_readouts_distinguish_muted_floor_black_unknown_and_default() {
    assert_eq!(special_level_readout(true, true, Some(72), None), Some(t!("Muted")));
    assert_eq!(special_level_readout(true, false, Some(0), Some(1)), Some(t!("Minimum")));
    for (pct, raw) in [(Some(0), Some(0)), (None, None), (Some(12), Some(3))] {
        assert_eq!(special_level_readout(true, false, pct, raw), None);
    }
    assert_eq!(special_level_readout(false, true, Some(72), None), None);
    assert_eq!(special_level_readout(false, false, Some(0), Some(1)), None);
}

// Two entries with the same routing target are indistinguishable to the
// switch worker and would trap cycling on one physical destination.
fn unique_targets(outputs: &[Output]) -> bool {
    outputs.iter().enumerate().all(|(i, a)| !outputs[..i].iter().any(|b| b.target == a.target))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MuteAction {
    Mute,
    // Unmute is a separate verified write and carries the raw level the user
    // saw, so a changed mixer cannot be unmuted at an unseen level.
    Unmute(u16),
}

fn mute_action(muted: bool, raw_volume: Option<u16>, pending_audio: bool, can_set_volume: bool) -> Option<MuteAction> {
    if !can_set_volume {
        return None;
    }
    if muted {
        if pending_audio {
            return None;
        }
        raw_volume.map(MuteAction::Unmute)
    } else {
        Some(MuteAction::Mute)
    }
}

// A volume step entered while muted must not become audible if an external
// unmute is observed on the following frame.
fn crossed_unmute(last_mute: Option<(bool, Option<u16>, bool)>, muted: bool) -> bool {
    last_mute.is_some_and(|(was_muted, _, _)| was_muted && !muted)
}

fn bluetooth_toggle_action(
    target: Option<bool>,
    pending_radio: bool,
    demo: bool,
    unavailable: bool,
) -> Option<bool> {
    if demo || unavailable || pending_radio {
        return None;
    }
    target
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AirplaneToggleDecision {
    Set(bool),
    BlockedBySsh,
    Ignored,
}

fn airplane_toggle_decision(
    current_on: Option<bool>,
    desired_on: bool,
    ssh_active: bool,
    pending_radio: bool,
    demo: bool,
    unavailable: bool,
) -> AirplaneToggleDecision {
    if desired_on && ssh_active {
        return AirplaneToggleDecision::BlockedBySsh;
    }
    if demo || unavailable || pending_radio || current_on.is_none() {
        return AirplaneToggleDecision::Ignored;
    }
    AirplaneToggleDecision::Set(desired_on)
}

fn radio_error_note(error: RadioError) -> Option<&'static str> {
    match error {
        RadioError::None => None,
        RadioError::Unconfirmed => Some(t!("Wireless change not confirmed.")),
        RadioError::Unavailable => Some(t!("Wireless control unavailable.")),
        RadioError::SshSessionActive => Some(t!("Airplane mode blocked while SSH is active.")),
    }
}

fn steam_status_card_height(text_height_px: f32, s: f32) -> f32 {
    if !s.is_finite() || s <= 0.0 {
        return 48.0;
    }
    let text_h = if text_height_px.is_finite() {
        text_height_px.max(0.0)
    } else {
        0.0
    };
    let logical_h = (text_h + 24.0 * s) / s.max(0.01);
    if logical_h.is_finite() {
        logical_h.max(48.0)
    } else {
        48.0
    }
}

fn steam_status_galley(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    width: f32,
    lines: usize,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        font,
        egui::Color32::PLACEHOLDER,
        width.max(1.0),
    );
    job.wrap.max_rows = lines;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// Flat SteamSkin telemetry, never a switch. Keep the focus ID so a controller
/// can scroll to the current reading; no selection consumes a device command.
fn draw_steam_status_row(
    rows: &mut DrawerRows<'_>,
    key: &str,
    label: &str,
    detail: &str,
    max_detail_lines: usize,
    palette: &SteamSkinPalette,
) {
    let s = rows.s;
    let width = rows.span.span();
    let pad = (4.0 * s).min(width * 0.1).max(0.0);
    let inner_width = (width - 2.0 * pad).max(1.0);
    let p = rows.ui.painter();
    let label_font = w::font_semibold(17.0 * s);
    let detail_font = w::font_medium(15.0 * s);
    // Skip an unnecessary unwrapped detail layout when the label alone is too wide.
    let label_full = p.layout_no_wrap(label.to_owned(), label_font.clone(), egui::Color32::PLACEHOLDER);
    let fits_label = label_full.rows.len() == 1 && label_full.size().x + 12.0 * s <= inner_width;
    let detail_full = fits_label.then(|| p.layout_no_wrap(detail.to_owned(), detail_font.clone(), egui::Color32::PLACEHOLDER));
    let inline = detail_full.as_ref().is_some_and(|g| g.rows.len() == 1
        && label_full.size().x + g.size().x + 12.0 * s <= inner_width);
    let (label, detail) = if inline {
        (label_full, detail_full.expect("inline requires the measured detail"))
    } else {
        (
            steam_status_galley(p, label, label_font, inner_width, 1),
            steam_status_galley(p, detail, detail_font, inner_width, max_detail_lines),
        )
    };
    let stack_gap = 3.0 * s;
    let text_h = if inline {
        label.size().y.max(detail.size().y)
    } else {
        label.size().y + stack_gap + detail.size().y
    };
    let rect = rows.next_rect(steam_status_card_height(text_h, s));
    // QAM flat fields share a divider; don't advance by the legacy card gap.
    rows.y = rect.bottom();
    let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, qa_id(key), rect, clip, rows.place);
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let p = rows.ui.painter().with_clip_rect(visible);
    super::super::steam_skin_panels::paint_qam_field_surface(&p, rect, hit.focused, s);
    let detail_fg = if hit.focused { palette.text_primary } else { palette.text_secondary };
    let left = rect.left() + pad;
    let (label_pos, detail_pos) = if inline {
        (
            pos2(left, rect.center().y - label.size().y * 0.5),
            pos2(rect.right() - pad - detail.size().x, rect.center().y - detail.size().y * 0.5),
        )
    } else {
        let top = rect.center().y - text_h * 0.5;
        (pos2(left, top), pos2(left, top + label.size().y + stack_gap))
    };
    p.galley(label_pos, label, palette.text_primary);
    p.galley(detail_pos, detail, detail_fg);
}

fn airplane_snapshot_unchanged(previous: &mut Option<bool>, current: Option<bool>) -> bool {
    let shown = std::mem::replace(previous, current);
    current.is_some() && shown == current
}

fn draw_airplane_mode(
    rows: &mut DrawerRows<'_>,
    step: Step,
    current: Option<bool>,
    same_readback: bool,
    palette: &SteamSkinPalette,
) -> Option<bool> {
    let steam_skin = super::is_steam_skin(rows.ui.ctx());
    if current.is_none() && steam_skin {
        // On this skin, an unavailable radio readback isn't a known OFF.
        // Keep the original focus destination without offering a write.
        draw_steam_status_row(rows, "system-airplane", t!("Airplane mode"), t!("Unknown"), 1, palette);
        return None;
    }
    qa_toggle(
        rows, step, qa_id("system-airplane"), icons::GLOBE, t!("Airplane mode"),
        current.unwrap_or(false),
    )
    // A press on an unknown or changed prior snapshot cannot decide for the
    // current radio state. The visible row still consumes its own focus input.
    .filter(|_| !steam_skin || same_readback)
}

// Quick Settings leads with the two real level controls when Steam does.
// The ordinary skin keeps its established System-first order, and the
// read-only/demo fallback must not move controls ahead of the availability gate.
fn quick_settings_level_front(
    steam_skin: bool,
    host_available: bool,
    light: bool,
    output: bool,
) -> (bool, bool) {
    let front = steam_skin && host_available;
    (front && light, front && output)
}

/// Odin's wide Quick Settings separates the two real levels with a larger
/// section break. Borrow the space from the existing intra-audio and trailing
/// gaps so the status/wireless block starts at exactly the same position.
struct FrontLevelRhythm {
    native_pair: bool,
}

impl FrontLevelRhythm {
    fn new(rows: &DrawerRows<'_>, brightness_front: bool, volume_front: bool) -> Self {
        Self {
            native_pair: rows.open_style
                && brightness_front
                && volume_front
                && rows.span.span() >= (320.0 * rows.s).max(356.0),
        }
    }

    fn after_brightness(&self, rows: &mut DrawerRows<'_>) {
        rows.gap(if self.native_pair { 38.0 } else { 14.0 });
    }

    fn audio_heading(&self, rows: &mut DrawerRows<'_>, palette: &SteamSkinPalette) {
        if !self.native_pair {
            qa_caption(rows, t!("Audio"));
            return;
        }
        let rect = rows.next_rect(26.0);
        // Wide native layout transfers this 10pt gap above the heading.
        rows.y = rect.bottom();
        let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
        if !visible.is_positive() {
            return;
        }
        let p = rows.ui.painter().with_clip_rect(visible);
        let high_contrast = rows.ui.ctx().data(|data| {
            data.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        let color = if high_contrast {
            palette.text_primary
        } else {
            // Native o-67 audio section ink, not a new system state.
            egui::Color32::from_rgb(183, 185, 187)
        };
        paint::line(&p, rect.left_center(), Align2::LEFT_CENTER, t!("Audio"),
            w::font_bold(19.5 * rows.s), color, rect.width());
    }

    fn after_volume(&self, rows: &mut DrawerRows<'_>) {
        if !self.native_pair {
            rows.gap(14.0);
        }
    }
}

// The production system facade exports Output, but names Target only in tests.
// Carry its exact endpoint inside Output without using the label as identity.
type MicMuteObservation = (u64, Output, String, bool);

fn observe_mic_mute(
    last: &mut Option<MicMuteObservation>,
    frame: u64,
    endpoint: Output,
    source: &str,
    muted: bool,
) -> bool {
    let settled = last.as_ref().is_some_and(|(prior_frame, prior, id, was_muted)| {
        prior_frame.checked_add(1) == Some(frame)
            && prior.target == endpoint.target
            && id == source
            && *was_muted == muted
    });
    *last = Some((frame, endpoint, source.to_owned(), muted));
    settled
}

// The controls producer publishes wire:<node>:<serial>:<name>, never a
// friendly label/default alias. Keep physical focus independent of mute state.
fn mic_mute_id(source: &str) -> egui::Id {
    qa_id(&format!("mic-mute:{source}"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MicReceiptState {
    Pending,
    Confirmed(Option<bool>),
    TimedOut,
    Stale,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MicReceiptStamp {
    request: u64,
    state: MicReceiptState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MicMuteSample {
    item: egui::Id,
    viewport: egui::ViewportId,
    muted: Option<bool>,
    receipt: Option<MicReceiptStamp>,
    busy: bool,
}

#[derive(Default)]
struct MicMuteGate {
    sample: Option<(u64, MicMuteSample, bool)>,
    last_endpoint: Option<MicMuteObservation>,
    // Keep only exact identity through a transient unknown readback so a
    // reappearing same row cannot inherit the old request's receipt.
    last_identity: Option<(Output, String)>,
    endpoint_settled: bool,
    pointer: Option<egui::Id>,
    attempted_frame: Option<u64>,
}

impl MicMuteGate {
    fn item(&self, viewport: egui::ViewportId) -> Option<egui::Id> {
        self.sample.filter(|(_, sample, _)| sample.viewport == viewport)
            .map(|(_, sample, _)| sample.item)
    }

    fn observe(&mut self, frame: u64, sample: MicMuteSample) -> bool {
        let consecutive = self.sample.is_some_and(|(last, old, settled)| {
            old == sample && (last.checked_add(1) == Some(frame) || (last == frame && settled))
        });
        if !consecutive || sample.busy || sample.muted.is_none() {
            self.pointer = None;
        }
        self.sample = Some((frame, sample, consecutive));
        consecutive && !sample.busy && sample.muted.is_some()
    }

    fn clear_endpoint(&mut self) {
        self.last_endpoint = None;
        self.endpoint_settled = false;
        self.pointer = None;
    }

    fn endpoint_changed(&self, endpoint: &Output, source: &str) -> bool {
        self.last_identity.as_ref().is_some_and(|(prior, id)| {
            prior.target != endpoint.target || id != source
        })
    }

    // Retain W16's complete wire identity independently of W19's stable focus
    // ID. A same-label or reused row may not inherit an old pointer/receipt.
    // A same-frame repaint preserves an existing witness but cannot establish one.
    fn observe_exact(&mut self, frame: u64, sample: MicMuteSample, endpoint: Output, source: &str) -> bool {
        if self.last_identity.is_none() || self.endpoint_changed(&endpoint, source) {
            self.last_identity = Some((endpoint.clone(), source.to_owned()));
        }
        let endpoint_settled = if let Some(muted) = sample.muted {
            let same_frame = self.last_endpoint.as_ref().is_some_and(|(last, prior, id, old)| {
                *last == frame && prior.target == endpoint.target && id == source && *old == muted
            });
            if !same_frame || !self.endpoint_settled {
                self.endpoint_settled = observe_mic_mute(&mut self.last_endpoint, frame, endpoint, source, muted);
            }
            self.endpoint_settled
        } else {
            self.clear_endpoint();
            false
        };
        if !endpoint_settled {
            self.pointer = None;
        }
        self.observe(frame, sample) && endpoint_settled
    }

    fn accepts(&mut self, frame: u64, eligible: bool, owned_action: bool) -> bool {
        if eligible && owned_action && self.attempted_frame != Some(frame) {
            self.attempted_frame = Some(frame);
            self.pointer = None;
            true
        } else {
            false
        }
    }

    fn pointer_action(&mut self, item: egui::Id, eligible: bool, press: MicPointer) -> bool {
        if !eligible {
            self.pointer = None;
            return false;
        }
        if press.pressed {
            self.pointer = press.owns_row.then_some(item);
        }
        if press.released {
            return self.pointer.take() == Some(item) && press.clicked;
        }
        if !press.down || !press.owns_row {
            self.pointer = None;
        }
        false
    }
}

#[derive(Clone, Copy)]
struct MicPointer {
    down: bool,
    pressed: bool,
    released: bool,
    owns_row: bool,
    clicked: bool,
}

fn mic_mute_intent(
    rows: &mut DrawerRows<'_>, step: Step, gate: &mut MicMuteGate,
    item: egui::Id, muted: bool, write_ready: bool,
) -> Option<bool> {
    let ctx = rows.ui.ctx().clone();
    let (down, pressed, released, position) = ctx.input(|input| {
        let p = &input.pointer;
        (p.primary_down(), p.primary_pressed(), p.primary_released(), p.interact_pos())
    });
    let pointer_owns_frame = down || pressed || released;
    let focused_before = rows.focus.current == Some(item);
    let switch_step = if pointer_owns_frame { Step { item: None, delta: 0 } } else { step };
    let icon = if muted { icons::SPEAKER_X } else { icons::SPEAKER_HIGH };
    let label = t!("Microphone mute");
    let (next, response, whole_live) = if super::is_steam_skin(&ctx) {
        let nominal = super::steam_qam_switch_rect(rows, item, icon, label);
        // The stock asymmetric inset lets the decorative bleed extend past the
        // pane. Fit it to the layout's X bounds, not the moving paint/hit clip.
        let pane = rows.ui.max_rect();
        let rect = egui::Rect::from_min_max(
            pos2(nominal.left().max(pane.left()), nominal.top()),
            pos2(nominal.right().min(pane.right()), nominal.bottom()),
        );
        let viewport = rows.clip.intersect(rows.ui.clip_rect());
        let whole = super::super::steam_ui::qam::rail::complete_activity_row(rect, viewport);
        let live = whole.is_some() && rows.active && rows.ui.is_enabled()
            && rows.ui.is_visible() && !ctx.will_discard();
        if live { rows.focus.mark_steppable(item); }
        // Register the logical row even when clipped. Hidden A only requests
        // the ordinary focus reveal; it cannot hit a neighboring switch.
        let clip = if live { viewport } else { egui::Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        if whole.is_some() {
            let painter = rows.ui.painter().with_clip_rect(viewport);
            super::paint_steam_sp_toggle_row(
                &painter, rect, item, icon, label, muted, hit.focused, rows.s,
                &SteamSkinPalette::steam_deck_dark(),
            );
        } else if hit.focused {
            rows.focus.hide_ring();
        }
        let delta = if live { switch_step.for_item(item, hit.activated) } else { 0 };
        let next = match delta {
            0 => None,
            d if d > 1 => Some(!muted),
            d => (muted != (d > 0)).then_some(d > 0),
        };
        (next, hit.response, live)
    } else {
        let next = qa_toggle(rows, switch_step, item, icon, label, muted);
        (next, ctx.read_response(item), true)
    };
    let clicked = response.as_ref().is_some_and(|r| r.clicked());
    let pointer = MicPointer {
        down, pressed, released,
        owns_row: response.as_ref().is_some_and(|r| {
            (r.is_pointer_button_down_on() || r.hovered() || clicked)
                && position.is_some_and(|pos| r.rect.intersect(rows.clip).contains(pos))
        }),
        clicked,
    };
    // An interrupted/clipped contact is retired even when there is no hit.
    let eligible = write_ready && rows.active && rows.ui.is_enabled() && whole_live;
    let pointer_action = gate.pointer_action(item, eligible, pointer);
    // Hover cannot redirect the previous controller focus, and pointer presses
    // cannot inherit a controller step (including mixed press/release frames).
    let pad_action = !pointer_owns_frame && focused_before
        && step.item == Some(item) && rows.focus.current == Some(item)
        && rows.focus.focused().is_some_and(|(rect, _)| rows.clip.contains(rect.center()));
    next.filter(|_| gate.accepts(ctx.cumulative_frame_nr(), eligible, pointer_action || pad_action))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GameVolumeView {
    Steam(model::AppId),
    Shortcut { serial: u64, proof: Option<ShortcutIdentity> },
    Ambiguous,
}

impl GameVolumeView {
    fn resolve(playback: Playback, steam: Option<model::AppId>) -> Option<Self> {
        let steam = steam.filter(|id| *id != 0);
        // Playback joins Steam and current local shortcuts. Raw Steam state
        // alone cannot identify the sole running game, even with a live track.
        match playback {
            Playback::Multiple => Some(Self::Ambiguous),
            Playback::Steam(id) if steam == Some(id) => Some(Self::Steam(id)),
            Playback::Shortcut { serial, .. } if steam.is_none() && serial != 0 =>
                Some(Self::Shortcut { serial, proof: None }),
            Playback::Idle if steam.is_none() => None,
            // A disagreement between the joined and raw observations is not
            // authority to fall back to either possible game.
            _ => Some(Self::Ambiguous),
        }
    }
}

// Track state belongs to a current exact gesture lease as well as the
// monitor's monotonic request ID. It cannot follow a rebuilt mixer row.
struct TrackReceipt {
    request: u64,
    target: Intent,
    // Only the native per-app mixer sets this, on an otherwise live reveal.
    // Scope/route retirement still drops the receipt (including ABA changes).
    reveal_display_only: bool,
}

impl TrackReceipt {
    fn new(request: u64, target: Intent) -> Self {
        Self { request, target, reveal_display_only: false }
    }
}

fn refused_track_note(
    target: &Intent,
    owner: Option<AudioScope>,
    visit: Option<&Arc<AtomicBool>>,
    global_revision: u64,
    latest_receipt_id: Option<u64>,
    publication: Option<super::app_volume_target::Publication<'_>>,
    now: Instant,
) -> Option<MixerTerminalNote> {
    let scope = owner?;
    if target.owner() != owner || !publication.is_some_and(|latest|
        target.note_identity().matches_publication(latest))
    {
        return None;
    }
    MixerTerminalNote::refused(scope, Arc::clone(visit?), global_revision,
        latest_receipt_id, target.note_identity(), now)
}

fn receipt_terminal_kind(sys: &SystemStatus, request: u64) -> Option<MixerTerminalKind> {
    let receipt = sys.controls.qam_mixer_receipt()
        .filter(|receipt| receipt.request_id() == request)?;
    if receipt.is_timed_out() {
        Some(MixerTerminalKind::TimedOut)
    } else if receipt.is_unconfirmed() {
        Some(MixerTerminalKind::Unconfirmed)
    } else if receipt.is_rejected_stale() {
        Some(MixerTerminalKind::SourceChanged)
    } else {
        None
    }
}


#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct GameAudioRowWitness {
    id:egui::Id, ticket:(u64,u64), rect:egui::Rect, frame:u64,
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
impl GameAudioRowWitness {
    fn precedes(self, next:Self)->bool {
        self.id==next.id&&self.ticket==next.ticket&&self.rect==next.rect
            && self.frame.checked_add(1)==Some(next.frame)
    }
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn game_audio_same_scope(origin:super::quick_settings::QuickSettingsDragScope,game:u64,wake:u64,
    current:super::quick_settings::QuickSettingsDragScope,instance:u64,current_wake:u64)->bool{
    origin==current&&game==instance&&instance!=0&&current.game.is_some()
        &&current.configure.is_some()&&wake==current_wake
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(super) fn game_audio_scope_for(bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context,
    drawer: u64, visit: u64, login: u64, bounds: egui::Rect, eligible: bool)
    -> Option<super::quick_settings::QuickSettingsDragScope>
{
    use super::quick_settings::QuickSettingsDragScope;
    if !eligible { return None; }
    let configure = super::super::qam_visible_configure_generation(ctx, true);
    (bp.active && bp.in_game_normal_play()
        && matches!(bp.playback, Playback::Steam(id) if Some(id)==f.app.state.playing)
        && !f.app.demo && !f.app.exiting
        && !f.app.login.cancelling && f.app.login.signing_in.is_none()
        && super::native_qam_uncovered(bp, ctx) && super::super::handoff::focused(ctx)
        && !ctx.will_discard() && configure.is_some() && f.app.qam_identity_epochs().1 != 0)
        .then_some(QuickSettingsDragScope {
            account: f.app.state.steam_id, login, launch_epoch: f.app.state.launch_epoch,
            game: f.app.state.playing, launch_revision: f.app.state.playing_revision,
            drawer, visit, page_visit: bp.page_focus_epoch, configure,
            viewport: ctx.viewport_id(), pixels_per_point: ctx.pixels_per_point().to_bits(), bounds,
        })
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn game_audio_pan_id(recall: super::AudioQamRecall,
    current: super::quick_settings::QuickSettingsDragScope, game: u64, wake: u64,
    instance: u64, current_wake: u64, scale: u32, text_scale: u32) -> Option<egui::Id>
{
    game_audio_same_scope(recall.scope, game, wake, current, instance, current_wake)
        .then(|| egui::Id::new(("qam-contained-audio-pan", recall.direction.settings_key()))
            .with((current.account, current.login, current.launch_epoch, current.game, current.launch_revision))
            .with((current.drawer, current.visit, current.page_visit, current.configure,
                instance, current_wake))
            .with((current.viewport, current.pixels_per_point, scale, text_scale)))
}

#[test]
fn w52_game_qam_audio_scope_never_survives_owner_game_visit_or_wake(){
    use super::quick_settings::QuickSettingsDragScope;
    let origin=QuickSettingsDragScope{account:1,login:2,launch_epoch:3,game:Some(4),launch_revision:5,
        drawer:6,visit:7,page_visit:8,configure:Some(9),viewport:egui::ViewportId::ROOT,
        pixels_per_point:1.42f32.to_bits(),bounds:egui::Rect::from_min_size(pos2(0.,0.),egui::vec2(400.,600.))};
    assert!(game_audio_same_scope(origin,10,11,origin,10,11));
    for changed in [QuickSettingsDragScope{account:9,..origin},QuickSettingsDragScope{login:12,..origin},
        QuickSettingsDragScope{launch_epoch:13,..origin},QuickSettingsDragScope{game:Some(123),..origin},
        QuickSettingsDragScope{launch_revision:6,..origin},QuickSettingsDragScope{drawer:12,..origin},
        QuickSettingsDragScope{visit:12,..origin},QuickSettingsDragScope{page_visit:12,..origin},
        QuickSettingsDragScope{configure:None,..origin},QuickSettingsDragScope{configure:Some(10),..origin}]{
        assert!(!game_audio_same_scope(origin,10,11,changed,10,11));
    }
    assert!(!game_audio_same_scope(origin,10,11,origin,0,11));
    assert!(!game_audio_same_scope(origin,10,11,origin,12,11));
    assert!(!game_audio_same_scope(origin,10,11,origin,10,12));
}
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[allow(clippy::too_many_arguments)]
fn draw_game_audio_row(rows: &mut DrawerRows<'_>, id: egui::Id, ticket: (u64,u64),
    label: &str, value: &str, icon: &str, selectable: bool, gesture_allowed: bool,
    previous: &[GameAudioRowWitness], painted: &mut Vec<GameAudioRowWitness>) -> (bool,bool)
{
    let ctx = rows.ui.ctx().clone();
    let viewport = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let nominal = super::steam_qam_field_rect(rows, 48.);
    let pane = rows.ui.max_rect();
    let rect = egui::Rect::from_min_max(pos2(nominal.left().max(pane.left()), nominal.top()),
        pos2(nominal.right().min(pane.right()), nominal.bottom()));
    let whole = super::super::steam_ui::qam::rail::complete_activity_row(rect,viewport).is_some();
    let enabled = whole && selectable && rows.active && rows.ui.is_enabled()
        && rows.ui.is_visible() && !ctx.will_discard();
    let witness = GameAudioRowWitness { id, ticket, rect, frame: ctx.cumulative_frame_nr() };
    let stable = previous.iter().any(|old| old.precedes(witness));
    let focused_before = rows.focus.current == Some(id);
    if !gesture_allowed {
        rows.focus.take_press();
        rows.focus.suppress_drawer_pointer();
    }
    let hit = rows.focus.item(rows.ui,id,rect,if whole {viewport} else {egui::Rect::NOTHING},rows.place);
    super::steam_skin_panels::paint_qam_action_row(rows.ui.painter(),rect,icon,label,value,
        whole && hit.focused,false,rows.s,&SteamSkinPalette::steam_deck_dark());
    if !whole && hit.focused { rows.focus.hide_ring(); }
    let pointer = super::super::steam_ui::qam::activity::audio_output_pointer_allows(rows.ui,
        id.with(ticket),rect,enabled && stable && gesture_allowed,hit.response.as_ref());
    let clicked = hit.response.as_ref().is_some_and(|response| response.clicked());
    let pointer_frame = ctx.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
    let gesture = if pointer_frame || clicked { pointer && clicked }
        else { focused_before && hit.activated && rows.focus.current == Some(id) };
    if enabled && gesture_allowed { painted.push(witness); }
    (whole, enabled && stable && gesture_allowed && gesture)
}


#[cfg(test)]
#[test]
fn m51w_game_audio_default_ticket_replacement_requires_new_contact() {
    use egui::{Event, Modifiers, PointerButton, Rangef, TouchDeviceId, TouchId, TouchPhase, vec2};
    use super::super::focus::{Focus, Place};
    for direction in [super::AudioDirection::Output, super::AudioDirection::Input] {
        for scale in [1.0f32, 1.25, 1.5] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let theme=ui::Theme::daylight();
            let screen=egui::Rect::from_min_size(pos2(0.,0.),vec2(800.,600.));
            let id=egui::Id::new(("qam-game-audio-choice",direction.settings_key(),"route:default"));
            let duplicate=egui::Id::new(("qam-game-audio-choice",direction.settings_key(),"wire:22:3:same-name"));
            let mut painted=Vec::new();
            let mut focus=Focus::default();
            focus.current=Some(id);
            let mut time=1.0;
            let mut frame=|ticket,selectable,events:Vec<Event>| {
                time+=0.2;
                let mut result=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),focused:true,events,..Default::default()},|ui|{
                    focus.begin_drawer(ui,None,false,|_|false,false);
                    let viewport=screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
                    let before=std::mem::take(&mut painted);
                    let mut rows=DrawerRows {ui,theme:&theme,focus:&mut focus,clip:viewport,
                        span:Rangef::new(70.,650.),y:70.,s:scale,active:true,place:Place::Page,open_style:true};
                    let text="A very long identical audio endpoint label with repeated device name";
                    let (_,first)=draw_game_audio_row(&mut rows,id,ticket,text,"Current",
                        icons::SPEAKER_HIGH,selectable,true,&before,&mut painted);
                    let (_,second)=draw_game_audio_row(&mut rows,duplicate,ticket,text,"",
                        icons::SPEAKER_HIGH,true,true,&before,&mut painted);
                    rows.focus.end(&[id],id);
                    result=Some((painted.iter().find(|r|r.id==id).map(|r|r.rect),first,second));
                });
                textures.finish(&mut out);
                result.unwrap()
            };
            let edge=|pos,down,finger|vec![Event::PointerMoved(pos),Event::Touch {
                device_id:TouchDeviceId(1),id:TouchId(finger),
                phase:if down {TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}];
            let a=(1,10);
            let b=(1,11);
            let (_,first,second)=frame(a,true,vec![]);
            assert!(!first&&!second);
            let p=frame(a,true,vec![]).0.unwrap().center();
            assert!(!frame(a,true,edge(p,true,1)).1);
            // Default endpoint changes while held. The logical Default row
            // and friendly labels stay constant, but the readback ticket changes.
            assert!(!frame(b,false,vec![]).1);
            assert!(!frame(b,true,vec![]).1);
            assert!(!frame(b,true,vec![]).1);
            let stale=frame(b,true,edge(p,false,1));
            assert!(!stale.1&&!stale.2,"old release must not select new default at scale {scale}");
            let p=frame(b,true,vec![]).0.unwrap().center();
            assert!(!frame(b,true,edge(p,true,2)).1);
            let fresh=frame(b,true,edge(p,false,2));
            assert!(fresh.1&&!fresh.2,"fresh contact selects exact default once");
            let idle=frame(b,true,vec![]);
            assert!(!idle.1&&!idle.2);
        }
    }
}


#[cfg(test)]
fn game_audio_test_recall(direction: super::AudioDirection, bounds: egui::Rect) -> super::AudioQamRecall {
    super::AudioQamRecall { direction, scroll: 27.0,
        scope: super::quick_settings::QuickSettingsDragScope {
            account: 1, login: 2, launch_epoch: 3, game: Some(4), launch_revision: 5,
            drawer: 6, visit: 7, page_visit: 8, configure: Some(9), viewport: egui::ViewportId::ROOT,
            pixels_per_point: 1.0f32.to_bits(), bounds,
        }
    }
}

#[test]
fn w53_game_audio_pan_owner_binds_direction_scope_and_layout() {
    let bounds=egui::Rect::from_min_size(pos2(0.,0.),egui::vec2(400.,230.));
    let recall=game_audio_test_recall(super::AudioDirection::Output,bounds);
    let key=|recall:super::AudioQamRecall,scope,instance,wake,scale,text|
        game_audio_pan_id(recall,scope,10,11,instance,wake,scale,text);
    let id=key(recall,recall.scope,10,11,1.0f32.to_bits(),100);
    assert!(id.is_some());
    assert_ne!(id,key(super::AudioQamRecall{direction:super::AudioDirection::Input,..recall},
        recall.scope,10,11,1.0f32.to_bits(),100));
    assert_ne!(id,key(recall,recall.scope,10,11,1.5f32.to_bits(),150));
    assert_ne!(id,key(recall,recall.scope,10,11,1.0f32.to_bits(),150));
    for changed in [
        super::quick_settings::QuickSettingsDragScope{configure:Some(12),..recall.scope},
        super::quick_settings::QuickSettingsDragScope{visit:12,..recall.scope},
        super::quick_settings::QuickSettingsDragScope{game:Some(12),..recall.scope},
        super::quick_settings::QuickSettingsDragScope{bounds:bounds.shrink(10.),..recall.scope},
    ] { assert_eq!(key(recall,changed,10,11,1.0f32.to_bits(),100),None); }
    assert_eq!(key(recall,recall.scope,12,11,1.0f32.to_bits(),100),None);
    assert_eq!(key(recall,recall.scope,10,12,1.0f32.to_bits(),100),None);
}

// Same production QamStockPan consumer, actual DrawerRows geometry and real
// choice/Cancel painter/activation witness. No system/audio producer at all:
// the only dispatch receiver is a vector of synthetic local row IDs.
#[test]
fn w53_game_audio_child_swipe_reaches_cancel_and_drains_relayout_touch() {
    use egui::{Event,Modifiers,PointerButton,Rangef,TouchDeviceId,TouchId,TouchPhase,vec2};
    use super::super::focus::{Focus,Place,QamStockPan,Scroller};
    for (scale,direction) in [(1.0f32,super::AudioDirection::Output),(1.5f32,super::AudioDirection::Input)] {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let theme=ui::Theme::daylight();
        let screen=egui::Rect::from_min_size(pos2(0.,0.),vec2(420.,230.));
        let recall=game_audio_test_recall(direction,screen);
        let owner=game_audio_pan_id(recall,recall.scope,10,11,10,11,scale.to_bits(),100);
        let changed=game_audio_pan_id(recall,recall.scope,10,11,10,11,scale.to_bits(),150);
        let first=egui::Id::new(("qam-game-audio-choice",direction.settings_key(),0));
        let cancel=egui::Id::new(("qam-game-audio-cancel",direction.settings_key()));
        let mut focus=Focus::default();
        focus.current=Some(first);
        let mut scroll=Scroller::default();
        let mut pan=QamStockPan::default();
        let mut painted=Vec::new();
        let mut time=1.0;
        let mut frame=|events:Vec<Event>, owner:Option<egui::Id>, press:bool| {
            time+=1.0/60.0;
            let mut outcome=None;
            let mut out=ctx.run_ui(egui::RawInput {
                screen_rect:Some(screen),time:Some(time),focused:true,events,..Default::default()
            },|ui| {
                focus.begin_drawer(ui,None,press,|_|false,false);
                let viewport=screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
                let (manual,blocked)=pan.frame(ui,&mut focus,&mut scroll,viewport,owner);
                let before=std::mem::take(&mut painted);
                let start=viewport.top()-scroll.pos;
                let mut rows=DrawerRows {
                    ui,theme:&theme,focus:&mut focus,clip:viewport,
                    span:Rangef::new(40.,380.),y:start,s:scale,
                    active:true,place:Place::Page,open_style:true,
                };
                let allowed=owner.is_some()&&!blocked;
                let mut commands=Vec::new();
                for i in 0..7 {
                    let id=egui::Id::new(("qam-game-audio-choice",direction.settings_key(),i));
                    let label=if direction==super::AudioDirection::Output {
                        "Audio device with a very long selected label"
                    } else {
                        "\u{97f3}\u{9891}\u{8bbe}\u{5907}\u{957f}\u{6807}\u{7b7e}\u{97f3}\u{9891}\u{8f93}\u{5165}\u{6e90}"
                    };
                    let (_,selected)=draw_game_audio_row(&mut rows,id,(1, i as u64),
                        label, if i==2 {"Read-only"} else {"Current"},
                        icons::SPEAKER_HIGH,i!=2,allowed,&before,&mut painted);
                    if selected {commands.push(id);}
                }
                let (cancel_visible,returned)=draw_game_audio_row(&mut rows,cancel,(10,7),
                    "Cancel / cancel selection","",icons::CARET_LEFT,true,allowed,&before,&mut painted);
                if returned {commands.push(cancel);}
                let height=rows.y-start;
                rows.focus.end(&[first],first);
                pan.measured(height);
                let cancel_rect=painted.iter().find(|row|row.id==cancel).map(|row|row.rect);
                outcome=Some((scroll.pos,manual,blocked,cancel_visible,cancel_rect,commands));
            });
            textures.finish(&mut out);
            outcome.expect("real child rows painted")
        };
        let down=|p,id|vec![Event::PointerMoved(p),Event::Touch{device_id:TouchDeviceId(1),
            id:TouchId(id),phase:TouchPhase::Start,pos:p,force:None},
            Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE}];
        let motion=|p,id|vec![Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),
            phase:TouchPhase::Move,pos:p,force:None},Event::PointerMoved(p)];
        let up=|p,id|vec![Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),
            phase:TouchPhase::End,pos:p,force:None},
            Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE}];
        let start=pos2(200.,200.);
        let end=pos2(200.,20.);
        assert!(!frame(vec![],owner,false).3);
        // Two real vertical swipes with no wheel or stick. No selection on
        // down, moving virtual rows, conflicting A, or eventual release.
        for finger in 1..=3 {
            assert!(frame(vec![],owner,false).5.is_empty());
            assert!(frame(down(start,finger),owner,false).5.is_empty());
            let moved=frame(motion(end,finger),owner,true);
            assert!(moved.1&&moved.2&&moved.0>0.0&&moved.5.is_empty());
            let released=frame(up(end,finger),owner,true);
            assert!(released.2&&released.5.is_empty());
        }
        let settled=frame(vec![],owner,false);
        assert!(settled.0>0.0&&settled.3&&settled.5.is_empty());
        let point=settled.4.expect("Cancel now wholly presented").center();
        // Same raw contact cannot become Cancel after text-scale relayout.
        assert!(frame(down(point,10),owner,false).5.is_empty());
        assert!(frame(motion(point,10),changed,true).2);
        assert!(frame(up(point,10),changed,true).5.is_empty());
        // A real touch Cancel event also drains the projected release.
        assert!(frame(vec![],changed,false).5.is_empty());
        assert!(frame(down(point,11),changed,false).5.is_empty());
        assert!(frame(vec![Event::Touch{device_id:TouchDeviceId(1),id:TouchId(11),
            phase:TouchPhase::Cancel,pos:point,force:None}],changed,true).2);
        assert!(frame(up(point,11),changed,true).5.is_empty());
        // Crossing the actual aperture must not let a former child contact
        // dismiss the drawer or donate a return to another row.
        assert!(frame(vec![],changed,false).5.is_empty());
        assert!(frame(down(point,12),changed,false).5.is_empty());
        let outside=pos2(440.,point.y);
        assert!(frame(motion(outside,12),changed,true).2);
        assert!(frame(up(outside,12),changed,true).5.is_empty());
        // A revoked owner may still receive its old release. Restore the
        // exact scope only on a fresh paint, never from that held gesture.
        assert!(frame(vec![],changed,false).5.is_empty());
        assert!(frame(down(point,13),changed,false).5.is_empty());
        assert!(frame(motion(point,13),None,true).2);
        assert!(frame(up(point,13),changed,true).5.is_empty());
        // Fresh complete presentation and independent contact can return.
        let shown=frame(vec![],changed,false);
        let point=shown.4.expect("fresh visible Cancel").center();
        assert!(frame(down(point,14),changed,false).5.is_empty());
        assert_eq!(frame(up(point,14),changed,false).5,vec![cancel]);
        // Reopening an unrelated scope cannot reuse the old click.
        assert!(frame(vec![],None,true).5.is_empty());
        assert_eq!(recall.scroll,27.0,"child scrolling never edits the parent bookmark");
    }
}

#[cfg(all(test,target_os="linux",target_arch="aarch64"))]
#[test]
fn w53_game_audio_child_b_returns_original_gain_scroll_without_real_audio() {
    for direction in [super::AudioDirection::Output,super::AudioDirection::Input] {
        let screen=egui::Rect::from_min_size(pos2(0.,0.),egui::vec2(420.,230.));
        let recall=game_audio_test_recall(direction,screen);
        let mut drawer=super::QuickAccess::new(0.,super::Section::System);
        drawer.steam_mode=true;
        drawer.controls.game_audio.origin=Some((recall,10,11));
        let section=&mut drawer.sections[super::Section::System.index()];
        section.focus.current=Some(egui::Id::new(("qam-game-audio-cancel",direction.settings_key())));
        section.scroll.pos=333.;
        drawer.input(&[(super::Press::B,false)],1.);
        assert!(!drawer.controls.game_audio_open());
        assert_eq!(drawer.audio_recall,Some(recall));
        assert_eq!(drawer.game_audio_recall_stamp,Some((10,11)));
        assert_eq!(drawer.sections[super::Section::System.index()].scroll.pos,27.);
        assert_eq!(drawer.sections[super::Section::System.index()].scroll.target,27.);
        assert!(drawer.reopening_input);
        drawer.input(&[(super::Press::B,false),(super::Press::A,false)],1.);
        assert!(drawer.closing.is_none());
        assert_eq!(drawer.audio_recall,Some(recall));
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[derive(Default)]
struct GameAudioUi {
    origin:Option<(super::AudioQamRecall,u64,u64)>,
    readback:super::super::settings::GameAudioReadback,
    // Row registration, not list ordinal or a previous endpoint label.
    painted:Vec<GameAudioRowWitness>,
    entering:bool,
    return_requested:bool,
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl GameAudioUi {
    fn retire(&mut self)->Option<super::AudioQamRecall>{
        self.readback.retire();self.painted.clear();self.entering=false;self.return_requested=false;self.origin.take().map(|v|v.0)
    }
    fn current(&self, scope:super::quick_settings::QuickSettingsDragScope,instance:u64,wake:u64)->bool{
        self.origin.is_some_and(|(recall,game,epoch)|game_audio_same_scope(recall.scope,game,epoch,scope,instance,wake))
    }
}

#[cfg(test)]
#[test]
fn w52_contained_game_audio_choice_witness_does_not_follow_relayout_or_ticket() {
    let row=GameAudioRowWitness{id:egui::Id::new("output-a"),ticket:(1,2),
        rect:egui::Rect::from_min_size(pos2(8.,10.),egui::vec2(200.,48.)),frame:10};
    assert!(row.precedes(GameAudioRowWitness{frame:11,..row}));
    assert!(!row.precedes(GameAudioRowWitness{frame:10,..row}));
    assert!(!row.precedes(GameAudioRowWitness{frame:12,..row}));
    assert!(!row.precedes(GameAudioRowWitness{frame:11,ticket:(1,3),..row}));
    assert!(!row.precedes(GameAudioRowWitness{frame:11,id:egui::Id::new("input-a"),..row}));
    assert!(!row.precedes(GameAudioRowWitness{frame:11,rect:row.rect.translate(egui::vec2(0.,24.)),..row}));
}

#[derive(Default)]
pub(super) struct Panel {
    preview: Option<(Output, Output)>,
    output_press: Option<egui::Rect>,
    app_volume: super::app_volume_target::Gate,
    mixer: super::app_volume_target::Mixer,
    mixer_open: bool,
    mixer_opener: MixerOpenerGate,
    audio_owner: Option<AudioScope>,
    track_route_revision: Option<u64>,
    global_track_route_revision: Option<u64>,
    last_output: Option<Output>,
    last_volume: Option<u8>,
    last_mute: Option<(bool, Option<u16>, bool)>,
    audio_visit: Option<Arc<AtomicBool>>,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    game_audio:GameAudioUi,
    mic_mute: MicMuteGate,
    game_volume_view: Option<GameVolumeView>,
    game_mixer_request: Option<TrackReceipt>,
    per_app_mixer_request: Option<TrackReceipt>,
    game_terminal_note: Option<MixerTerminalNote>,
    per_app_terminal_note: Option<MixerTerminalNote>,
    mic_mute_request: Option<u64>,
    last_bluetooth: Option<(Option<bool>, bool)>,
    last_airplane: Option<bool>,
    last_brightness: Option<(u8, u32, u64)>,
    last_light: Option<Backlight>,
    volume_track: HostLevelTrack,
    brightness_track: HostLevelTrack,
    airplane_ssh_blocked: bool,
    suspend: bool,
    settle: bool,
}

impl Panel {
    pub(super) fn enter(&mut self) {
        self.cancel();
        self.reset_app_volume();
        self.settle = true;
        self.last_airplane = None;
        self.last_brightness = None;
        self.last_light = None;
        self.volume_track.retire();
        self.brightness_track.retire();
    }

    pub(super) fn focus(&mut self, focused: bool) {
        if self.suspend == focused {
            self.enter();
        }
        self.suspend = !focused;
    }

    pub(super) fn ready(&mut self, ctx: &egui::Context) -> bool {
        if self.suspend {
            return false;
        }
        // The native viewport may not report focus on Wayland. Do not
        // retain an output confirmation behind a minimized or blurred root.
        if !super::super::handoff::focused(ctx) {
            self.enter();
            return false;
        }
        if std::mem::take(&mut self.settle) {
            ctx.request_repaint();
            return false;
        }
        true
    }

    pub(super) fn presented_audio_owner(&self) -> Option<AudioScope> {
        self.audio_owner.filter(|_| self.audio_visit.as_ref().is_some_and(|v| v.load(Ordering::Acquire)))
    }

    pub(super) fn sync_audio_scope(&mut self, bp: &mut BigPicture, f: &Frame<'_>, eligible: bool) -> Option<AudioScope> {
        let s = &f.app.state;
        let owner = (eligible && !f.app.demo && !f.app.exiting
            && s.steam_id != 0 && s.launch_epoch != 0
            && matches!(&s.phase, client::state::Phase::LoggedIn))
            .then_some(AudioScope {
                account: s.steam_id,
                login: s.launch_epoch,
                playing: s.playing.filter(|id| *id != 0),
                playing_revision: s.playing_revision,
            });
        let global_revision = bp.sys_status.controls.global_track_route_revision();
        let revision = bp.sys_status.controls.track_route_revision();
        let now = Instant::now();
        if self.audio_owner != owner {
            self.app_volume.retire_steam_launch();
            self.dismiss_mixer();
            self.mic_mute = MicMuteGate::default();
            self.game_volume_view = None;
            self.game_mixer_request = None;
            self.game_terminal_note = None;
            self.mic_mute_request = None;
            self.revoke_audio_visit();
            self.audio_owner = owner;
            self.global_track_route_revision = Some(global_revision);
            self.track_route_revision = Some(revision);
        } else if self.global_track_route_revision.replace(global_revision)
            .is_some_and(|old| old != global_revision)
        {
            // Real global Mono / system Sink / card route cutover retires every
            // track row, gesture, live request, and scoped terminal note.
            self.app_volume.retire_route_gestures();
            self.mixer.retire_route_gestures();
            self.game_mixer_request = None;
            self.per_app_mixer_request = None;
            self.game_terminal_note = None;
            self.per_app_terminal_note = None;
            self.track_route_revision = Some(revision);
        } else if let Some(old_revision) = self.track_route_revision.replace(revision)
            .filter(|&old| old != revision)
        {
            // Per-track continuity loss (or TimedOut/Unconfirmed sample clear):
            // latch any scoped terminal failure notice before retiring only the
            // affected stream IDs so untouched peers keep their exact row/receipt.
            self.latch_terminal_notes(&bp.sys_status, owner, global_revision, now);
            for lost_id in bp.sys_status.controls.lost_tracks_since(old_revision) {
                self.app_volume.retire_track_route(lost_id);
                self.mixer.retire_track_route(lost_id);
                if self.game_mixer_request.as_ref().is_some_and(|r| r.target.numeric_id() == lost_id) {
                    self.game_mixer_request = None;
                }
                if self.per_app_mixer_request.as_ref().is_some_and(|r| r.target.numeric_id() == lost_id) {
                    self.per_app_mixer_request = None;
                }
            }
        }
        if let Some(scope) = owner {
            let visit = self.audio_visit.get_or_insert_with(|| Arc::new(AtomicBool::new(true)));
            bp.system.publish_qam_audio_invocation(scope, Arc::clone(visit));
        } else {
            bp.system.publish_qam_audio_scope(None);
        }
        owner
    }

    fn latch_terminal_notes(
        &mut self,
        sys: &SystemStatus,
        owner: Option<AudioScope>,
        global_revision: u64,
        now: Instant,
    ) {
        if let Some(kind) = self.game_mixer_request.as_ref()
            .and_then(|req| receipt_terminal_kind(sys, req.request))
            && let Some(req) = self.game_mixer_request.take()
        {
            self.app_volume.cancel_receipt_gesture(&req.target);
            if let (Some(scope), Some(lease)) = (
                owner,
                self.audio_visit.as_ref().filter(|v| v.load(Ordering::Acquire)),
            ) {
                self.game_terminal_note = MixerTerminalNote::new(
                    scope, Arc::clone(lease), global_revision,
                    req.request, req.target.note_identity(), kind, now,
                );
            }
        }
        if let Some(kind) = self.per_app_mixer_request.as_ref()
            .and_then(|req| receipt_terminal_kind(sys, req.request))
            && let Some(req) = self.per_app_mixer_request.take()
        {
            self.mixer.cancel_receipt_gesture(&req.target);
            if let (Some(scope), Some(lease)) = (
                owner,
                self.audio_visit.as_ref().filter(|v| v.load(Ordering::Acquire)),
            ) {
                self.per_app_terminal_note = MixerTerminalNote::new(
                    scope, Arc::clone(lease), global_revision,
                    req.request, req.target.note_identity(), kind, now,
                );
            }
        }
    }

    fn note_mixer_receipt(rows: &mut DrawerRows<'_>, sys: &SystemStatus, id: Option<u64>) {
        let Some(receipt) = sys.controls.qam_mixer_receipt()
            .filter(|receipt| Some(receipt.request_id()) == id) else { return };
        if receipt.is_pending() {
            rows.note(t!("Audio change pending."));
        } else if receipt.is_timed_out() {
            rows.note(t!("Audio change timed out."));
        } else if receipt.is_rejected_stale() {
            rows.note(t!("Audio source changed."));
        } else if receipt.is_unconfirmed() {
            rows.note(t!("Audio change not confirmed."));
        }
        // A success is already shown by the actual level and mute columns;
        // never replace it with the requested percentage or optimistic mute.
    }

    fn set_game_volume_view(&mut self, view: Option<GameVolumeView>) {
        if self.game_volume_view != view || view == Some(GameVolumeView::Ambiguous) {
            // Revoke queued intents via their private gate lease, while the
            // independent general mixer keeps its invocation and row leases.
            self.app_volume.retire_steam_launch();
            self.game_mixer_request = None;
            self.game_terminal_note = None;
            self.game_volume_view = view;
        }
    }

    /// The Steam Game Mode route uses the same owner/receipt-bound mixer
    /// worker, never a default-sink write or a second native control panel.
    pub(super) fn show_game_volume(
        &mut self,
        rows: &mut DrawerRows<'_>,
        bp: &mut BigPicture,
        f: &mut Frame<'_>,
        step: Step,
        action_free: bool,
        owner: Option<AudioScope>,
    ) -> bool {
        let mut view = GameVolumeView::resolve(bp.playback, f.app.state.playing);
        // A local shortcut's profile may be absent or synthetic. Only the
        // library's unique current direct-child lease may authorize its track.
        let lease = match (view, owner) {
            (Some(GameVolumeView::Shortcut { serial, .. }), Some(scope))
                if bp.active && bp.shortcut_snapshot_owner == Some(scope.account)
                && !f.app.login.cancelling && f.app.login.signing_in.is_none()
                && f.app.state.launching.is_none() =>
            {
                super::super::screens::with_library(f.app, f.actions, |library, _| {
                    library.shortcut_run_lease(scope.account, scope.login, serial)
                }).flatten().map(ShortcutAuthority::from_lease)
            }
            _ => None,
        };
        if let Some(GameVolumeView::Shortcut { serial, .. }) = view {
            view = Some(GameVolumeView::Shortcut {
                serial, proof: lease.as_ref().map(ShortcutAuthority::identity),
            });
        }
        self.set_game_volume_view(view);
        let Some(view) = view else {
            self.app_volume.retire_steam_launch();
            return false;
        };
        let control = &bp.sys_status.controls;
        let publication = (!f.app.demo && !control.unavailable && !control.loading && !control.switching)
            .then(|| control.app_stream_backend.map(|backend| super::app_volume_target::Publication {
                backend, owner, streams: &control.app_streams,
            }))
            .flatten();
        // A transport reconnect invalidates the native play observation.
        // Do not invalidate the separate microphone/general mixer scope.
        let publication = publication.filter(|_| !matches!(view, GameVolumeView::Steam(_))
            || (owner.is_some() && !f.app.login.cancelling && f.app.login.signing_in.is_none()
                && f.app.state.launching.is_none()
                && !matches!(&f.app.state.link, client::Link::Reconnecting { .. })));
        let pending = control.pending_mixer;
        let ctx = rows.ui.ctx().clone();
        let now = Instant::now();
        let global_rev = control.global_track_route_revision();
        let latest_receipt_id = control.qam_mixer_receipt().map(|r| r.request_id());
        // Latch any explicit terminal failure before draw clears old Gates on
        // a temporary `publication == None` sample clear, and revoke held input.
        if let Some(kind) = self.game_mixer_request.as_ref()
            .and_then(|req| receipt_terminal_kind(&bp.sys_status, req.request))
            && let Some(req) = self.game_mixer_request.take()
        {
            let can_cancel = publication.is_some_and(|latest| {
                self.app_volume.owns_receipt(&req.target) && req.target.matches_current_track(latest)
            });
            if can_cancel {
                self.app_volume.cancel_receipt_gesture(&req.target);
            }
            if let (Some(scope), Some(visit)) = (owner, self.audio_visit.as_ref().filter(|v| v.load(Ordering::Acquire))) {
                self.game_terminal_note = MixerTerminalNote::new(
                    scope, Arc::clone(visit), global_rev,
                    req.request, req.target.note_identity(), kind, now,
                );
            }
        }
        let intent = match view {
            GameVolumeView::Steam(game) =>
                self.app_volume.draw_live_game(rows, step, game, publication, owner.is_some() && action_free, pending),
            GameVolumeView::Shortcut { .. } =>
                self.app_volume.draw_live_shortcut(rows, step, lease.as_ref(), publication,
                    owner.is_some() && action_free, pending),
            GameVolumeView::Ambiguous => {
                self.app_volume.draw_ambiguous_game(rows, step);
                // Never query or display an earlier game's receipt here.
                return false;
            }
        };
        // Retire the presentation receipt if the same running instance's
        // stream was replaced, unproven, obscured or changed its identity.
        self.game_mixer_request = self.game_mixer_request.take()
            .filter(|r| self.app_volume.owns_receipt(&r.target));
        if self.game_terminal_note.as_ref().is_some_and(|note| {
            !note.valid(owner, self.audio_visit.as_ref(), global_rev, latest_receipt_id, publication, now)
        }) {
            self.game_terminal_note = None;
        }
        if let Some(intent) = intent {
            let target = intent.clone();
            let result = bp.system.set_qam_stream_volume_receipted(intent, bp.sys_status.controls.track_route_revision(), &ctx);
            if let Some(request) = result.accepted_request_id() {
                self.game_terminal_note = None;
                self.game_mixer_request = Some(TrackReceipt::new(request, target));
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                ctx.request_repaint();
                return true;
            }
            if !result.is_busy() {
                self.app_volume.cancel_receipt_gesture(&target);
                self.game_terminal_note = refused_track_note(&target, owner, self.audio_visit.as_ref(),
                    global_rev, latest_receipt_id, publication, now);
            }
            rows.note(if result.is_busy() { t!("Audio change pending.") } else { t!("Audio source changed.") });
        } else if let Some(req) = self.game_mixer_request.as_ref() {
            Self::note_mixer_receipt(rows, &bp.sys_status, Some(req.request));
        } else if let Some(note) = self.game_terminal_note.as_ref() {
            rows.note(note.kind().label());
        }
        false
    }

    pub(super) fn show_mixer(
        &mut self,
        rows: &mut DrawerRows<'_>,
        bp: &mut BigPicture,
        f: &Frame<'_>,
        step: Step,
        action_free: bool,
        reveal_ui: Option<&egui::Ui>,
    ) -> bool {
        let ctx = rows.ui.ctx().clone();
        let eligible = rows.active && !f.app.exiting && !f.app.demo
            && super::super::handoff::focused(&ctx) && !ctx.will_discard();
        let reveal_ui = reveal_ui.filter(|ui| !ui.is_enabled() && !rows.active
            && !f.app.exiting && !f.app.demo && super::super::handoff::focused(&ctx)
            && !ctx.will_discard() && self.presented_audio_owner().is_some());
        let mode = super::NativeAudioPaint::for_parent(
            eligible || reveal_ui.is_some(), true, true, reveal_ui.is_some());
        // Isolate the opener too: its nominal row registers a logical focus ID
        // even when the pointer hit-clip is empty. Only height may escape the
        // disabled paint; the parent's real focus collection stays untouched.
        super::with_qam_mixer_rows(rows, reveal_ui, |rows| {
            let toggled = self.paint_mixer_opener(rows, mode, action_free);
            if toggled {
                if !self.mixer_open
                    && let (Some(owner), Some(visit)) = (self.audio_owner, self.audio_visit.as_ref())
                {
                    bp.system.publish_qam_mixer_probe_targets(owner, Arc::clone(visit), Vec::new(), &ctx);
                }
                play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                ctx.request_repaint();
            }
            if !self.mixer_open {
                return toggled;
            }
            self.show_mixer_rows(rows, bp, f, step, action_free && !toggled, mode == super::NativeAudioPaint::Reveal) || toggled
        })
    }

    // Share the real opener/retirement transition with the synthetic frame
    // regressions, without constructing or contacting a SystemMonitor.
    fn paint_mixer_opener(
        &mut self,
        rows: &mut DrawerRows<'_>,
        mode: super::NativeAudioPaint,
        action_free: bool,
    ) -> bool {
        use super::NativeAudioPaint;
        if mode == NativeAudioPaint::Inactive {
            self.dismiss_mixer();
        }
        let live = mode == NativeAudioPaint::Live;
        let toggled = draw_mixer_opener(
            &mut self.mixer_opener, rows, Self::mixer_button_id(),
            self.mixer_open, live, action_free && live,
        );
        if toggled {
            self.mixer.reset();
            self.per_app_mixer_request = None;
            self.per_app_terminal_note = None;
            self.mixer_open = !self.mixer_open;
        }
        toggled
    }

    /// Contents-only entry for a native Quick Settings mixer subpage.
    pub(super) fn show_mixer_rows(
        &mut self,
        rows: &mut DrawerRows<'_>,
        bp: &mut BigPicture,
        f: &Frame<'_>,
        step: Step,
        action_free: bool,
        revealing: bool,
    ) -> bool {
        let ctx = rows.ui.ctx().clone();
        let eligible = rows.active && super::super::handoff::focused(&ctx) && !ctx.will_discard();
        let owner = if revealing { self.presented_audio_owner() }
            else { self.sync_audio_scope(bp, f, eligible) };
        let control = &bp.sys_status.controls;
        let publication = (!f.app.demo && !control.unavailable && !control.loading && !control.switching)
            .then(|| control.app_stream_backend.map(|backend| super::app_volume_target::Publication {
                backend, owner, streams: &control.app_streams,
            }))
            .flatten();
        let now = Instant::now();
        let global_rev = control.global_track_route_revision();
        let latest_receipt_id = control.qam_mixer_receipt().map(|r| r.request_id());
        // Preserve a scoped display-only terminal failure notice before
        // `mixer.draw` drops live Gates when TimedOut/Unconfirmed clears the
        // mixer sample, while revoking all live write authority immediately.
        if let Some(kind) = self.per_app_mixer_request.as_ref()
            .and_then(|req| receipt_terminal_kind(&bp.sys_status, req.request))
            && let Some(req) = self.per_app_mixer_request.take()
        {
            self.mixer.cancel_receipt_gesture(&req.target);
            if let (Some(scope), Some(visit)) = (owner, self.audio_visit.as_ref().filter(|v| v.load(Ordering::Acquire))) {
                self.per_app_terminal_note = MixerTerminalNote::new(
                    scope, Arc::clone(visit), global_rev,
                    req.request, req.target.note_identity(), kind, now,
                );
            }
        }
        // Detach the existing receipt for display only before invalidating
        // its old execution lease. Never adopt an already unowned request.
        if revealing && let Some(r) = self.per_app_mixer_request.as_mut()
            && self.mixer.owns_receipt(&r.target)
        {
            r.reveal_display_only = true;
        }
        let intent = if revealing {
            super::paint_qam_mixer_reveal(&mut self.mixer, rows, publication, control.pending_mixer);
            None
        } else {
            self.mixer.draw(rows, step, publication, owner.is_some() && action_free, control.pending_mixer)
        };
        if !revealing && let (Some(scope), Some(visit)) = (owner, self.audio_visit.as_ref()) {
            bp.system.publish_qam_mixer_probe_targets(
                scope, Arc::clone(visit), self.mixer.probe_targets().to_vec(), &ctx,
            );
        }
        self.per_app_mixer_request = self.per_app_mixer_request.take()
            .filter(|r| {
                if r.reveal_display_only {
                    // A reveal has revoked the old control's execution lease.
                    // Retain only receipt *display* for the same observed track
                    // and owner; do not resurrect the lease on the next live
                    // paint. Owner/route retirement above still clears it.
                    owner.is_some() && r.target.owner() == owner
                        && latest_receipt_id.is_none_or(|id| id <= r.request)
                        && publication.is_some_and(|latest| r.target.note_identity().matches_publication(latest))
                } else {
                    self.mixer.owns_receipt(&r.target)
                }
            });
        if self.per_app_terminal_note.as_ref().is_some_and(|note| {
            !note.valid(owner, self.audio_visit.as_ref(), global_rev, latest_receipt_id, publication, now)
        }) {
            self.per_app_terminal_note = None;
        }
        if let Some(intent) = intent {
            let target = intent.clone();
            let result = bp.system.set_qam_stream_volume_receipted(intent, bp.sys_status.controls.track_route_revision(), &ctx);
            if let Some(request) = result.accepted_request_id() {
                self.per_app_terminal_note = None;
                self.per_app_mixer_request = Some(TrackReceipt::new(request, target));
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                ctx.request_repaint();
                return true;
            }
            if !result.is_busy() {
                self.mixer.cancel_receipt_gesture(&target);
                self.per_app_terminal_note = refused_track_note(&target, owner, self.audio_visit.as_ref(),
                    global_rev, latest_receipt_id, publication, now);
            }
            rows.note(if result.is_busy() { t!("Audio change pending.") } else { t!("Audio source changed.") });
        } else if let Some(req) = self.per_app_mixer_request.as_ref() {
            Self::note_mixer_receipt(rows, &bp.sys_status, Some(req.request));
        } else if let Some(note) = self.per_app_terminal_note.as_ref() {
            rows.note(&note.mixer_label(publication));
        }
        false
    }

    pub(super) fn mixer_button_id() -> egui::Id {
        qa_id("audio-mixer")
    }

    pub(super) fn dismiss_mixer(&mut self) -> bool {
        // Drop row leases, terminal note, and opener witness synchronously before returning.
        self.mixer.reset();
        self.mixer_opener.retire();
        self.per_app_mixer_request = None;
        self.per_app_terminal_note = None;
        std::mem::take(&mut self.mixer_open)
    }


    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn game_audio_open(&self)->bool { self.game_audio.origin.is_some() }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn game_audio_pan_owner(&self, scope: super::quick_settings::QuickSettingsDragScope,
        instance: u64, wake: u64, state: &client::State, scale: u32, text_scale: u32)
        -> Option<egui::Id>
    {
        let (recall, game, epoch) = self.game_audio.origin?;
        if !self.audio_visit.as_ref().is_some_and(|lease| lease.load(Ordering::Acquire))
            || !recall.same_identity(state, scope.login, scope.viewport, scope.pixels_per_point)
        { return None; }
        game_audio_pan_id(recall, scope, game, epoch, instance, wake, scale, text_scale)
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn open_game_audio(&mut self,recall:super::AudioQamRecall,instance:u64,wake:u64)->bool {
        if instance==0||recall.scope.game.is_none()||recall.scope.configure.is_none()
            ||self.game_audio_open(){return false;}
        let Some(lease)=self.audio_visit.as_ref().filter(|v|v.load(Ordering::Acquire)).cloned()else{return false;};
        self.game_audio.readback.begin(lease);
        self.game_audio.origin=Some((recall,instance,wake));
        self.game_audio.painted.clear();self.game_audio.entering=true;true
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn dismiss_game_audio(&mut self)->Option<(super::AudioQamRecall,u64,u64)>{
        let origin=self.game_audio.origin;
        self.game_audio.retire();
        origin
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn take_game_audio_return(&mut self)->Option<(super::AudioQamRecall,u64,u64)>{
        if self.game_audio.return_requested{self.dismiss_game_audio()}else{None}
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(super) fn draw_game_audio(&mut self,rows:&mut DrawerRows<'_>,bp:&mut BigPicture,f:&mut Frame<'_>,
        scope:Option<super::quick_settings::QuickSettingsDragScope>,instance:u64,wake:u64,
        eligible:bool,gesture_allowed:bool) {
        let ctx=rows.ui.ctx().clone();
        let valid=eligible&&rows.active&&!ctx.will_discard()&&bp.in_game_normal_play()
            &&scope.is_some_and(|scope|self.game_audio.current(scope,instance,wake))
            &&self.game_audio.origin.is_some_and(|(recall,_,_)|
                recall.same_identity(&f.app.state,f.app.qam_identity_epochs().0,ctx.viewport_id(),ctx.pixels_per_point().to_bits()))
            && matches!(bp.playback,Playback::Steam(id) if Some(id)==f.app.state.playing);
        if !valid{self.game_audio.retire();ctx.request_repaint();return;}
        let Some((recall,_,_))=self.game_audio.origin else{return;};
        let view=self.game_audio.readback.view(bp,f,&ctx,recall.direction);
        qa_caption(rows,match recall.direction {
            super::AudioDirection::Output=>t!("Audio Output"),
            super::AudioDirection::Input=>t!("Microphone"),
        });
        rows.note(&view.current);
        if !view.reason.is_empty(){rows.note(view.reason);}
        let before=std::mem::take(&mut self.game_audio.painted);
        let mut chosen=None;
        let mut first_visible=None;
        for choice in view.choices {
            let item=egui::Id::new(("qam-game-audio-choice",recall.direction.settings_key(),&choice.key));
            let glyph=if choice.selected{icons::CHECK}else{icons::SPEAKER_HIGH};
            let value=if choice.current{t!("Current")}else if choice.selected{t!("Selected")}else if !choice.enabled{t!("Read-only")}else{""};
            let (whole, selected) = draw_game_audio_row(rows, item, choice.stamp(),
                &choice.label, value, glyph, choice.enabled, gesture_allowed,
                &before, &mut self.game_audio.painted);
            if whole && first_visible.is_none() { first_visible=Some(item); }
            if selected && chosen.is_none() { chosen=Some(choice); }
        }
        // The reference selector has a separate Cancel row. It is only a
        // navigation receipt: no audio request can follow its gesture.
        let cancel=egui::Id::new(("qam-game-audio-cancel",recall.direction.settings_key()));
        let (whole, returned) = draw_game_audio_row(rows, cancel, (instance, recall.scope.visit),
            t!("Cancel"), "", icons::CARET_LEFT, true, gesture_allowed,
            &before, &mut self.game_audio.painted);
        if returned {
            self.game_audio.return_requested=true;
            self.game_audio.readback.retire();
            self.game_audio.painted.clear();
            play_sound(&ctx,bp,f,Cue::Back);
            ctx.request_repaint();
            return;
        }
        if whole&&first_visible.is_none()&&view.reason.is_empty(){first_visible=Some(cancel);}
        if self.game_audio.entering && gesture_allowed && let Some(first)=first_visible {
            self.game_audio.entering=false;
            rows.focus.current=Some(first);
            rows.focus.by_pointer=false;
            ctx.request_repaint();
        }
        if let Some(choice)=chosen {
            // The chosen immutable ticket and freshly registered item are
            // consumed once. The same worker checks the actual route again.
            if self.game_audio.readback.submit(bp,f,&ctx,choice){
                self.game_audio.painted.clear();
                play_sound(&ctx,bp,f,Cue::Confirm);
            }
            ctx.request_repaint();
        }
    }

    fn revoke_audio_visit(&mut self) {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        self.game_audio.retire();
        if let Some(visit) = self.audio_visit.take() {
            visit.store(false, Ordering::Release);
        }
    }

    pub(super) fn reset_app_volume(&mut self) {
        self.revoke_audio_visit();
        self.app_volume.retire_steam_launch();
        self.dismiss_mixer();
        self.audio_owner = None;
        self.mic_mute = MicMuteGate::default();
        self.game_volume_view = None;
        self.game_mixer_request = None;
        self.game_terminal_note = None;
        self.mic_mute_request = None;
    }

    pub(super) fn show_mic_mute(
        &mut self,
        rows: &mut DrawerRows<'_>,
        bp: &mut BigPicture,
        f: &Frame<'_>,
        step: Step,
        action_free: bool,
        owner: Option<AudioScope>,
    ) -> bool {
        let ctx = rows.ui.ctx().clone();
        let sent = self.show_mic_mute_in_scope(rows, &bp.sys_status, &mut bp.system, step, action_free, owner);
        if sent {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        }
        sent
    }

    fn show_mic_mute_in_scope(
        &mut self,
        rows: &mut DrawerRows<'_>,
        sys: &SystemStatus,
        system: &mut SystemMonitor,
        step: Step,
        action_free: bool,
        owner: Option<AudioScope>,
    ) -> bool {
        let ctx = rows.ui.ctx().clone();
        let control = &sys.controls;
        let frame = ctx.cumulative_frame_nr();
        let viewport = ctx.viewport_id();
        let prior_item = self.mic_mute.item(viewport);
        let receipt = control.qam_mixer_receipt().map(|receipt| MicReceiptStamp {
            request: receipt.request_id(),
            state: if receipt.is_pending() {
                MicReceiptState::Pending
            } else if let Some((_, muted)) = receipt.confirmed_levels() {
                MicReceiptState::Confirmed(muted)
            } else if receipt.is_timed_out() {
                MicReceiptState::TimedOut
            } else if receipt.is_rejected_stale() {
                MicReceiptState::Stale
            } else {
                MicReceiptState::Unconfirmed
            },
        });
        let current_owner = owner.is_some() && self.audio_owner == owner
            && self.audio_visit.as_ref().is_some_and(|visit| visit.load(Ordering::Acquire));
        let Some((target, source, _, muted)) = control.qam_microphone_readback()
            .filter(|_| current_owner) else {
            self.mic_mute.clear_endpoint();
            // Timeout or a temporary missing sample can remove readback while
            // an operation is still visible. Retain only its known row slot,
            // not its stale value or any ability to write.
            if let Some(item) = prior_item.filter(|_| current_owner
                && (control.pending_mixer || receipt.is_some_and(|r| Some(r.request) == self.mic_mute_request))) {
                self.mic_mute.observe(frame, MicMuteSample { item, viewport, muted: None, receipt, busy: true });
                qa_button(rows, item, icons::SPEAKER_HIGH, t!("Microphone mute"), t!("Unknown"), false);
            } else {
                self.mic_mute = MicMuteGate::default();
                self.mic_mute_request = None;
            }
            Self::note_mixer_receipt(rows, sys, self.mic_mute_request);
            return false;
        };
        let item = mic_mute_id(source);
        let endpoint = Output { target: target.clone(), label: String::new() };
        if prior_item.is_some_and(|prior| prior != item) || self.mic_mute.endpoint_changed(&endpoint, source) {
            self.mic_mute_request = None;
            self.mic_mute.clear_endpoint();
        }
        // The worker serializes requests and checks Target/lease/request again.
        // Fence the UI during the frame gap before its new acceptance is visible.
        let awaiting = self.mic_mute_request.is_some_and(|own| {
            receipt.is_none_or(|r| r.request < own || (r.request == own && r.state == MicReceiptState::Pending))
        });
        let busy = control.pending_mixer || awaiting;
        let settled = self.mic_mute.observe_exact(frame, MicMuteSample { item, viewport, muted, receipt, busy }, endpoint, source);
        if !settled && !busy && muted.is_some() {
            ctx.request_repaint();
        }
        let Some(muted) = muted else {
            qa_button(rows, item, icons::SPEAKER_HIGH, t!("Microphone mute"), t!("Unknown"), false);
            Self::note_mixer_receipt(rows, sys, self.mic_mute_request);
            return false;
        };
        if let Some(next) = mic_mute_intent(rows, step, &mut self.mic_mute, item, muted, settled && action_free) {
            let result = system.set_qam_mic_mute_receipted(target, source, next, &ctx);
            if let Some(request_id) = result.accepted_request_id() {
                self.mic_mute_request = Some(request_id);
                ctx.request_repaint();
                return true;
            }
            rows.note(if result.is_busy() { t!("Audio change pending.") } else { t!("Audio source changed.") });
        } else {
            Self::note_mixer_receipt(rows, sys, self.mic_mute_request);
        }
        false
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.output_press = None;
        self.preview.take().is_some()
    }

    fn output_choice(
        &mut self, rows: &mut DrawerRows<'_>, rect: egui::Rect, step: Step,
        current: &Output, outputs: &[Output], ready: bool,
    ) -> (super::super::focus::Hit, bool, Option<Output>) {
        let item = qa_id("system-output");
        if rows.focus.current != Some(item) {
            self.preview = None;
        }
        let ctx = rows.ui.ctx().clone();
        let viewport = rows.clip.intersect(rows.ui.clip_rect());
        let whole = super::super::steam_ui::qam::rail::complete_activity_row(rect, viewport).is_some();
        let active = rows.active;
        let live = whole && active && ready && rows.ui.is_enabled() && rows.ui.is_visible() && !ctx.will_discard();
        // Keep the logical row and its natural height for controller reveal,
        // but a partial row cannot expose a pointer response or authorize A.
        rows.active = live;
        let (hit, steam_skin) = qa_tile(rows, item, rect);
        rows.active = active;
        if !live {
            self.cancel();
            return (hit, steam_skin, None);
        }

        let (down, pressed, released, pos) = ctx.input(|i| {
            let p = &i.pointer;
            (p.primary_down(), p.primary_pressed(), p.primary_released(), p.interact_pos())
        });
        let (delta, confirm) = if down || pressed || released {
            let response = hit.response.as_ref();
            let owns_row = response.is_some_and(|r| {
                (r.is_pointer_button_down_on() || r.clicked()) && pos.is_some_and(|p| rect.contains(p))
            });
            if pressed {
                self.output_press = owns_row.then_some(rect);
            }
            if released {
                let armed = self.output_press.take() == Some(rect);
                let pos = response.filter(|r| r.clicked()).and_then(|r| r.interact_pointer_pos())
                    .filter(|p| rect.contains(*p));
                // A release after clipping never inherits the revealed row,
                // even if egui still recognizes the original contact.
                let Some(pos) = pos.filter(|_| armed) else { return (hit, steam_skin, None) };
                let delta = if pos.x > rect.right() - 52.0 * rows.s { 1 }
                    else if pos.x < rect.left() + 52.0 * rows.s { -1 } else { 0 };
                (delta, true)
            } else {
                if !owns_row || self.output_press != Some(rect) {
                    self.output_press = None;
                }
                return (hit, steam_skin, None);
            }
        } else {
            self.output_press = None;
            if !Self::directed_at(rows, step, "system-output") {
                return (hit, steam_skin, None);
            }
            (step.delta, hit.activated)
        };
        let next = self.choose(current, outputs, delta, confirm);
        (hit, steam_skin, next)
    }

    // One step previews a stable identity. Only a separate confirmation
    // commits it. Never reinterpret an old list position after hotplug.
    fn choose(&mut self, current: &Output, outputs: &[Output], step: i32, confirm: bool) -> Option<Output> {
        if !unique_targets(outputs) {
            self.cancel();
            return None;
        }
        let valid = self.preview.as_ref().is_some_and(|(from, to)| {
            current == from && to.target != from.target && outputs.contains(to)
        });
        if self.preview.is_some() && !valid {
            self.cancel();
            return None;
        }
        if step == 0
            && confirm
            && let Some((_, to)) = self.preview.take()
        {
            return (to.target != current.target).then_some(to);
        }
        if outputs.len() < 2 || (step == 0 && !confirm) {
            return None;
        }
        let selected = self.preview.as_ref().map_or(current, |(_, o)| o);
        let index = outputs.iter().position(|o| o == selected)?;
        let next = if step < 0 { (index + outputs.len() - 1) % outputs.len() } else { (index + 1) % outputs.len() };
        let to = &outputs[next];
        self.preview = (to.target != current.target).then(|| (current.clone(), to.clone()));
        None
    }

    // A queued step belongs to the displayed level. Allow coalescing our
    // own pending steps, but not a jump on a corrected device readback.
    fn level_ready(last: &mut Option<u8>, shown: Option<u8>, pending: bool, writable: bool) -> bool {
        // A read-only row was not a focus target on the preceding frame.
        let shown = shown.filter(|_| writable).map(clamp_percent);
        let previous = std::mem::replace(last, shown);
        shown.is_some() && previous.is_some() && (pending || previous == shown)
    }

    fn volume_ready(&mut self, sys: &super::super::system::SystemStatus) -> bool {
        // The worker checks mute from snapshot to write. Also cover the
        // preceding frame: a step entered while muted must not become audible.
        let unmuted = crossed_unmute(self.last_mute, sys.volume_muted);
        Self::level_ready(&mut self.last_volume, sys.volume_percent, sys.controls.pending_audio, sys.can_set_volume)
            && !unmuted
    }

    // Hover can move focus while rows are being drawn. A pad activation
    // belongs to the previous focus. A simultaneous click or touch drag owns its own row.
    fn directed_at(rows: &DrawerRows<'_>, step: Step, key: &str) -> bool {
        let id = qa_id(key);
        let ctx = rows.ui.ctx();
        if ctx.input(|i| i.pointer.primary_clicked() || i.pointer.primary_down()) {
            ctx.read_response(id).is_some_and(|r| r.clicked() || r.hovered() || r.is_pointer_button_down_on())
        } else {
            step.item == Some(id) && rows.focus.current == Some(id)
        }
    }

    fn observe(&mut self, sys: &super::super::system::SystemStatus) -> (bool, bool, bool) {
        let controls = &sys.controls;
        // An activation belongs to the values seen on the preceding frame.
        // A new default or reversed mute action must not inherit that press.
        let current_mute = (sys.volume_muted, controls.raw_volume, controls.pending_audio);
        // Validate even when the row is clipped and choose() is not called.
        let lost = self.preview.as_ref().is_some_and(|(from, to)| {
            controls.current.as_ref() != Some(from)
                || to.target == from.target
                || !unique_targets(&controls.outputs)
                || !controls.outputs.contains(to)
        });
        if lost {
            self.cancel();
        }
        let same_output = !lost && self.last_output == controls.current;
        let same_mute = same_output && self.last_mute == Some(current_mute);
        let same_light = self.last_light == controls.light;
        // Avoid cloning host strings/device descriptors every settled frame.
        if self.last_output != controls.current { self.last_output.clone_from(&controls.current); }
        self.last_mute = Some(current_mute);
        if !same_light { self.last_light.clone_from(&controls.light); }
        (same_output, same_mute, same_light)
    }

    fn observe_bluetooth(&mut self, sys: &super::super::system::SystemStatus) -> bool {
        let current = (sys.bluetooth_toggle_target(), sys.controls.pending_radio);
        let same = self.last_bluetooth == Some(current);
        self.last_bluetooth = Some(current);
        same
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &Frame<'_>, step: Step) {
        let owner = self.sync_audio_scope(bp, f, rows.active
            && super::super::handoff::focused(rows.ui.ctx()) && !rows.ui.ctx().will_discard());
        let sys = &bp.sys_status;
        let controls = &sys.controls;
        let ctx = rows.ui.ctx().clone();
        let volume = sys.volume_percent.map(clamp_percent);
        let reading = handheld_backlight(sys, f.app.demo);
        let brightness_display = host_brightness_display(
            reading.map(|seen| (seen.percent, seen.raw)), controls.pending_light,
            controls.light.is_some(), f.app.demo || controls.unavailable,
            sys.brightness_percent, controls.light_raw,
        );
        let brightness = brightness_display.map(|(percent, _)| percent);
        let mute_changed = self.last_mute.is_some_and(|(was_muted, _, _)| was_muted != sys.volume_muted);
        let volume_ready = self.volume_ready(sys);
        let shown = reading.filter(|_| sys.can_set_brightness).map(|seen| (seen.percent, seen.raw, seen.revision));
        let previous = std::mem::replace(&mut self.last_brightness, shown);
        let brightness_ready = shown.is_some() && shown == previous;
        let (same_output, same_mute, same_light) = self.observe(sys);
        let same_bluetooth = self.observe_bluetooth(sys);
        if host_snapshot_needs_settle(same_output, same_light, same_mute, same_bluetooth) {
            if !same_output {
                self.cancel();
                self.reset_app_volume();
            }
            ctx.request_repaint();
        }
        let palette = SteamSkinPalette::steam_deck_dark();
        let is_steam_skin = super::is_steam_skin(rows.ui.ctx());
        let (brightness_first, volume_first) = quick_settings_level_front(
            is_steam_skin,
            !f.app.demo && !controls.unavailable,
            controls.light.is_some(),
            controls.current.is_some(),
        );
        let rhythm = FrontLevelRhythm::new(rows, brightness_first, volume_first);
        let volume_icon = if sys.volume_muted { icons::SPEAKER_X } else { icons::SPEAKER_HIGH };
        let volume_intent = |track: &mut HostLevelTrack, rows: &mut DrawerRows<'_>| {
            host_level(rows, step, "volume", volume_icon, t!("Volume"), volume, 0, sys.can_set_volume,
                special_level_readout(is_steam_skin, sys.volume_muted, volume, None),
                track, same_output && !mute_changed, same_output && volume_ready)
                .map(|intent| intent.value)
        };
        let brightness_intent = |track: &mut HostLevelTrack, rows: &mut DrawerRows<'_>, key: &Backlight| {
            let intent = host_level(
                rows,
                step,
                "brightness",
                icons::SPARKLE,
                t!("Brightness"),
                brightness,
                5,
                sys.can_set_brightness && reading.is_some(),
                special_level_readout(is_steam_skin, false, brightness, brightness_display.map(|(_, raw)| raw)),
                track, same_light, same_light && brightness_ready,
            ).and_then(|intent| key.level_target(brightness, intent.value, intent.pointer))
                .filter(|value| Some(*value) != brightness);
            if controls.pending_light {
                rows.note(t!("Brightness change pending."));
            } else if !sys.can_set_brightness {
                rows.note(t!("Brightness is read-only."));
            }
            intent
        };
        // The first row already labels Brightness. Avoid painting a second
        // heading over it; Audio groups Volume before the device/status rows.
        if brightness_first && let Some(key) = &controls.light {
            if let Some(value) = brightness_intent(&mut self.brightness_track, rows, key)
                && let Some(seen) = reading
                && bp.system.set_light_from_readback(seen, value, &ctx)
            {
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                ctx.request_repaint();
            }
            rhythm.after_brightness(rows);
        }
        if volume_first && let Some(output) = &controls.current {
            rhythm.audio_heading(rows, &palette);
            if let Some(value) = volume_intent(&mut self.volume_track, rows) {
                // This legacy setter has no admission receipt; even after the call
                // a success cue could falsely confirm a rejected step.
                bp.system.set_levels(output, Some(value.min(100)), false, &ctx);
                ctx.request_repaint();
            }
            rhythm.after_volume(rows);
        }
        qa_caption(rows, t!("System"));
        // Read-only focus targets let the D-pad reveal each status even on
        // the game layer where no wheel or right-stick event is available.
        for (key, label, detail) in [
            ("system-battery", t!("Battery"), sys.battery_detail()),
            ("system-wifi", t!("Wi-Fi"), sys.wifi_detail()),
        ] {
            if is_steam_skin {
                draw_steam_status_row(rows, key, label, &detail, 3, &palette);
            } else {
                let text = format!("{label} · {detail}");
                let rect = rows.next_rect(84.0);
                let (hit, steam_skin) = qa_tile(rows, qa_id(key), rect);
                let s = rows.s;
                let fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
                paint::wrapped(rows.ui.painter(), pos2(rect.left() + 12.0 * s, rect.top() + 10.0 * s),
                    &text, w::font(17.5 * s), fg, (rect.width() - 24.0 * s).max(40.0), 3);
            }
        }
        // Bluetooth: safe toggle when controllable, read-only status otherwise.
        let bt_detail = sys.bluetooth_detail();
        let bt_action = bluetooth_toggle_action(
            sys.bluetooth_toggle_target(),
            controls.pending_radio,
            f.app.demo,
            controls.unavailable,
        );
        if bt_action.is_some() || controls.pending_radio {
            if qa_button(rows, qa_id("system-bluetooth"), icons::PLUGS, t!("Bluetooth"), &bt_detail, false)
                && rows.active
                && same_bluetooth
                && Self::directed_at(rows, step, "system-bluetooth")
                && rows.focus.focused().is_some_and(|(rect, _)| rows.clip.contains(rect.center()))
                && let Some(enable) = bt_action
            {
                play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                bp.system.set_bluetooth(enable, &ctx);
                ctx.request_repaint();
            }
        } else {
            if is_steam_skin {
                draw_steam_status_row(rows, "system-bluetooth", t!("Bluetooth"), &bt_detail, 2, &palette);
            } else {
                let text = format!("{} · {bt_detail}", t!("Bluetooth"));
                let rect = rows.next_rect(64.0);
                let (hit, steam_skin) = qa_tile(rows, qa_id("system-bluetooth"), rect);
                let s = rows.s;
                let fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
                paint::wrapped(rows.ui.painter(), pos2(rect.left() + 12.0 * s, rect.top() + 10.0 * s),
                    &text, w::font(17.5 * s), fg, (rect.width() - 24.0 * s).max(40.0), 2);
            }
        }
        // Inline hci*-only Bluetooth Quick Connect when Bluetooth is active.
        // Losing a pre-command device sample does not remove the focused row while its worker is live.
        if (sys.bluetooth_active() || controls.quick_connect_pending()) && !f.app.demo && !controls.unavailable {
            let connected = sys.health.bluetooth.connected_devices.len();
            let quick_value = if controls.pending_radio {
                t!("Checking changes…").to_owned()
            } else if connected > 0 {
                format!("hci0 · {connected}")
            } else {
                "hci0".to_owned()
            };
            if qa_button(
                rows,
                qa_id("system-bt-quick-connect"),
                icons::PLUGS,
                t!("Bluetooth quick connect"),
                &quick_value,
                false,
            ) && rows.active
                && !controls.pending_radio
                && same_bluetooth
                && Self::directed_at(rows, step, "system-bt-quick-connect")
            {
                if bp.system.quick_connect_bluetooth("hci0", None, &ctx) {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                } else {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Back);
                }
                ctx.request_repaint();
            }
        }
        // SSH-safe Airplane mode toggle: strictly blocks radio disable while SSH is active.
        if !controls.radios.ssh_active {
            self.airplane_ssh_blocked = false;
        }
        let airplane_current = sys.airplane_mode_is_on();
        let same_airplane = airplane_snapshot_unchanged(&mut self.last_airplane, airplane_current);
        if let Some(desired) = draw_airplane_mode(rows, step, airplane_current, same_airplane, &palette) {
            match airplane_toggle_decision(
                airplane_current,
                desired,
                controls.radios.ssh_active,
                controls.pending_radio,
                f.app.demo,
                controls.unavailable,
            ) {
                AirplaneToggleDecision::Set(enable) => {
                    self.airplane_ssh_blocked = false;
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                    bp.system.set_airplane_mode(enable, &ctx);
                    ctx.request_repaint();
                }
                AirplaneToggleDecision::BlockedBySsh => {
                    self.airplane_ssh_blocked = true;
                    play_sound(rows.ui.ctx(), bp, f, Cue::Back);
                    ctx.request_repaint();
                }
                AirplaneToggleDecision::Ignored => {}
            }
        }
        if controls.radios.ssh_active || self.airplane_ssh_blocked {
            rows.note(t!("Airplane mode blocked while SSH is active."));
        }
        if let Some(note) = controls.quick_connect_note() {
            rows.note(note);
        }
        if let Some(note) = radio_error_note(controls.radio_error)
            && controls.quick_connect_error() != Some(controls.radio_error)
            && !(controls.radio_error == RadioError::SshSessionActive
                && (controls.radios.ssh_active || self.airplane_ssh_blocked))
        {
            rows.note(note);
        }
        if f.app.demo || controls.unavailable {
            self.cancel();
            rows.note(t!("System controls unavailable."));
            return;
        }
        if qa_button(rows, qa_id("system-refresh"), icons::GEAR, t!("Refresh devices"), "", false) && rows.active {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            self.cancel();
            bp.system.refresh_now(Some(&ctx));
        }
        if controls.loading {
            rows.note(t!("Reading devices…"));
        }
        if controls.audio_error {
            rows.note(t!("Audio change not confirmed."));
        }
        if controls.light_error {
            rows.note(t!("Brightness change not confirmed."));
        }
        if controls.pending_audio || controls.pending_light || controls.pending_radio || controls.switching {
            rows.note(t!("Checking changes…"));
        }
        if let Some(output) = &controls.current {
            // Keep the focus target registered during readback. Otherwise
            // Focus::end moves the controller back to the first status tile.
            if controls.outputs.len() > 1 {
                // Register the full tile, including both the title and selected device.
                let rect = rows.next_rect(super::OUTPUT_CHOICE_HEIGHT);
                let ready = same_output && !controls.switching && !controls.pending_audio;
                let (hit, steam_skin, next) = self.output_choice(rows, rect, step, output, &controls.outputs, ready);
                if let Some(next) = next {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                    bp.system.switch_output(output, &next, &ctx);
                    ctx.request_repaint();
                }
                let s = rows.s;
                let title_fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
                let sub_fg = if steam_skin && hit.focused { palette.focus_subtext } else { rows.theme.text_dim };
                let name_at = pos2(rect.center().x, rect.bottom() - 26.0 * s);
                let text = if self.preview.is_some() { t!("Apply output") } else { t!("Default output") };
                let p = rows.ui.painter();
                let title_y = rect.top() + 26.0 * s;
                for (icon, x) in
                    [(icons::CARET_LEFT, rect.left() + 26.0 * s), (icons::CARET_RIGHT, rect.right() - 26.0 * s)]
                {
                    p.text(pos2(x, title_y), Align2::CENTER_CENTER, icon, w::font(21.0 * s), title_fg);
                }
                let (title_width, name_width) = output_tile_widths(rect.width(), s);
                paint::line(
                    p,
                    pos2(rect.center().x, title_y),
                    Align2::CENTER_CENTER,
                    text,
                    w::font_semibold(20.0 * s),
                    title_fg,
                    title_width,
                );
                let selected = self.preview.as_ref().map_or(output, |(_, to)| to);
                let idx = controls.outputs.iter().position(|o| o == selected).unwrap_or(0);
                let name = format!("{}/{}  {}", idx + 1, controls.outputs.len(), selected.label);
                paint::line(p, name_at, Align2::CENTER_CENTER, &name, w::font(16.0 * s), sub_fg, name_width);
            } else {
                self.cancel();
                qa_caption(rows, t!("Default output"));
                rows.note(&output.label);
            }
            if self.preview.is_some() {
                rows.note(t!("Confirm to switch. Back cancels."));
            }
            if controls.outputs.is_empty() {
                rows.note(t!("Output selection unavailable."));
            }
            if controls.raw_volume.is_some_and(|v| v > 100) {
                rows.note(t!("Volume exceeds 100%."));
            }
            if !volume_first && let Some(value) = volume_intent(&mut self.volume_track, rows) {
                // This legacy setter has no admission receipt; even after the call
                // a success cue could falsely confirm a rejected step.
                bp.system.set_levels(output, Some(value.min(100)), false, &ctx);
                ctx.request_repaint();
            }
            let action = if sys.volume_muted { t!("Unmute") } else { t!("Mute") };
            let toggle = mute_action(sys.volume_muted, controls.raw_volume, controls.pending_audio, sys.can_set_volume);
            if (sys.can_set_volume || controls.pending_audio)
                && qa_button(rows, qa_id("mute"), volume_icon, action, "", false)
                && rows.active
                && same_mute
                && Self::directed_at(rows, step, "mute")
                // A sliver of the tile can remain interactive after a status
                // note shifts the action text beyond the viewport.
                && rows.focus.focused().is_some_and(|(rect, _)| rows.clip.contains(rect.center()))
                && let Some(toggle) = toggle
            {
                play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                match toggle {
                    MuteAction::Mute => bp.system.set_levels(output, None, true, &ctx),
                    MuteAction::Unmute(seen) => bp.system.unmute(output, seen, &ctx),
                }
                ctx.request_repaint();
            }
            let publication = (!f.app.demo && !controls.loading && !controls.unavailable && !controls.switching)
                .then(|| controls.app_stream_backend.map(|backend| super::app_volume_target::Publication {
                    backend, owner, streams: &controls.app_streams,
                })).flatten();
            let now = Instant::now();
            let global_rev = controls.global_track_route_revision();
            let latest_receipt_id = controls.qam_mixer_receipt().map(|r| r.request_id());
            if let Some(kind) = self.game_mixer_request.as_ref()
                .and_then(|req| receipt_terminal_kind(sys, req.request))
                && let Some(req) = self.game_mixer_request.take()
            {
                self.app_volume.cancel_receipt_gesture(&req.target);
                if let (Some(scope), Some(visit)) = (owner, self.audio_visit.as_ref().filter(|v| v.load(Ordering::Acquire))) {
                    self.game_terminal_note = MixerTerminalNote::new(
                        scope, Arc::clone(visit), global_rev,
                        req.request, req.target.note_identity(), kind, now,
                    );
                }
            }
            let publication = publication.filter(|_| f.app.state.playing.is_none()
                || !matches!(&f.app.state.link, client::Link::Reconnecting { .. }));
            let intent = self.app_volume.draw(
                rows, step, f.app.state.playing, publication, owner.is_some(), controls.pending_mixer,
            );
            self.game_mixer_request = self.game_mixer_request.take()
                .filter(|r| self.app_volume.owns_receipt(&r.target));
            if self.game_terminal_note.as_ref().is_some_and(|note| {
                !note.valid(owner, self.audio_visit.as_ref(), global_rev, latest_receipt_id, publication, now)
            }) {
                self.game_terminal_note = None;
            }
            let mut action_claimed = false;
            if let Some(intent) = intent {
                let target = intent.clone();
                let result = bp.system.set_qam_stream_volume_receipted(intent, bp.sys_status.controls.track_route_revision(), &ctx);
                if let Some(request) = result.accepted_request_id() {
                    self.game_terminal_note = None;
                    self.game_mixer_request = Some(TrackReceipt::new(request, target));
                    action_claimed = true;
                    play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                    ctx.request_repaint();
                } else {
                    if !result.is_busy() {
                        self.app_volume.cancel_receipt_gesture(&target);
                        self.game_terminal_note = refused_track_note(&target, owner, self.audio_visit.as_ref(),
                            global_rev, latest_receipt_id, publication, now);
                    }
                    rows.note(if result.is_busy() { t!("Audio change pending.") } else { t!("Audio source changed.") });
                }
            } else if let Some(req) = self.game_mixer_request.as_ref() {
                Self::note_mixer_receipt(rows, sys, Some(req.request));
            } else if let Some(note) = self.game_terminal_note.as_ref() {
                rows.note(note.kind().label());
            }
            if self.show_mic_mute_in_scope(rows, sys, &mut bp.system, step, !action_claimed, owner) {
                play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            }
        } else {
            self.cancel();
            self.reset_app_volume();
            if !controls.loading {
                rows.note(t!("Cannot read audio output."));
            }
        }
        if !brightness_first {
            if let Some(key) = &controls.light {
                if let Some(value) = brightness_intent(&mut self.brightness_track, rows, key)
                    && let Some(seen) = reading
                    && bp.system.set_light_from_readback(seen, value, &ctx)
                {
                    play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                    ctx.request_repaint();
                }
            } else if !controls.loading {
                rows.note(t!("Cannot read brightness."));
            }
        }
        // The fallback host section exposes the same exact-track mixer.
        // Steam Quick Settings may call this widget in its native section.
        if !controls.unavailable {
            self.show_mixer(rows, bp, f, step, true, None);
        }
        rows.separator();
    }
}

fn output_tile_widths(rect_width: f32, s: f32) -> (f32, f32) {
    let title_width = (rect_width - 108.0 * s).max(1.0);
    let name_width = (rect_width - 28.0 * s).max(1.0);
    (title_width, name_width)
}

#[cfg(test)]
mod tests {
    use super::super::super::system::Target;
    use super::*;
    #[test]
    fn w53_native_stock_reveal_preserves_expanded_mixer_until_real_retirement() {
        use super::super::{NativeAudioPaint, QuickAccess, Section, Dir, Place, Press,
            clipped_child, quick_settings as qs, rail};
        use super::super::app_volume_target::{Publication, StreamBackend};
        use super::super::super::system::audio_mixer::{AppAudioStream, PulseStreamReceipt, PulseTrackOwner};
        use egui::{Id, Rect, Rangef, Pos2, vec2};
        use ui::Theme;

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
                    super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode));
                let s = 1.42_f32 * 1.50;
                let view = Rect::from_min_size(pos2(300.0, 100.0),
                    vec2(300.0 * (1.50 / 1.30), 261.05 * s));
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
                let theme = Theme::default();
                let opener = Panel::mixer_button_id();
                let output = qa_id("system-output");
                let auto = qa_id("auto-scale-ui");
                let tab = Id::new("m42q-native-stock-rail");
                let owner = AudioScope { account: 1, login: 2, playing: Some(42), playing_revision: 5 };
                let visit = Arc::new(AtomicBool::new(true));
                let mut drawer = QuickAccess::new(0.0, Section::System);
                drawer.controls.audio_owner = Some(owner);
                drawer.controls.audio_visit = Some(Arc::clone(&visit));
                drawer.controls.mixer_open = true;
                drawer.sections[Section::System.index()].focus.current = Some(output);
                let streams = [41_u32, 42].map(|id| AppAudioStream {
                    stream_id: id.to_string(), app_identity: Default::default(),
                    app_name: format!("Synthetic track {id}"), binary_name: "fixture".into(),
                    app_id: Some(42), secure_pid: Some(id),
                    pulse_receipt: Some(PulseStreamReceipt {
                        sink: 7, serial: 300 + u64::from(id), game: Some(42),
                        process_pid: Some(id), secure_pid: Some(id), observed_gain: true,
                        observed_mute: Some(false),
                        track_owner: Some(PulseTrackOwner { daemon_cookie: 9, process_start: u64::from(id),
                            sink_serial: 33 }),
                    }),
                    volume_pct: 26, muted: false,
                });
                let publication = Publication { streams: &streams,
                    owner: Some(owner), backend: StreamBackend::ObservedPulseSinkInput };
                let model = qs::QuickSettingsSectionsModel {
                    brightness_pct: Some(48), can_set_brightness: true,
                    volume_pct: Some(52), volume_muted: false, can_set_volume: true,
                    microphone_pct: Some(41), airplane_mode: Some(false), wifi_enabled: Some(false),
                    bluetooth_enabled: Some(false), night_mode: Some(false), auto_scale_ui: Some(false),
                };
                let availability = qs::QuickSettingsAvailability {
                    airplane_disabled: Some("Unavailable"), wifi_disabled: Some("Unavailable"),
                    bluetooth_disabled: Some("Unavailable"), ..Default::default()
                };
                let mut now = 2.0;
                let mut run = |drawer: &mut QuickAccess, scroll_css: f32, dir, press: bool,
                    current_visit: bool, clear: bool| {
                    now += 0.025;
                    let pos = scroll_css * s;
                    let section = &mut drawer.sections[Section::System.index()];
                    let panel = &mut drawer.controls;
                    let mut record = None;
                    let mut sent_opener_focus = false;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                        ..Default::default() }, |ui| {
                        let body = clipped_child(ui, view, view);
                        let frame = rail::begin_focus(&body, &mut section.focus, rail::RailInput {
                            preferred_entry: &[], visible_tabs: &[tab], active_tab: tab,
                            decky_subpage: false, dir, pressed: press, active: clear,
                        });
                        section.focus.item(&body, tab, Rect::from_min_size(
                            pos2(view.right(), view.top()), vec2(48.0, 48.0)), ui.clip_rect(), Place::Bar);
                        qs::begin_row_reveal_pass(&ctx, pos, false);
                        let drag = qs::QuickSettingsDragTargets {
                            scope: Some(qs::QuickSettingsDragScope {
                                account: owner.account, login: owner.login, launch_epoch: 3,
                                game: owner.playing, launch_revision: owner.playing_revision,
                                drawer: 6, visit: 1, page_visit: 7, configure: Some(8),
                                viewport: ctx.viewport_id(), pixels_per_point: ctx.pixels_per_point().to_bits(),
                                bounds: view,
                            }),
                            ..Default::default()
                        };
                        let (end, action) = qs::draw_scoped_quick_settings_sections(
                            &body, &mut section.focus, frame.step.0, frame.step.1, view, view,
                            view.top() - pos, s, clear, pos > 0.5, Place::Page, &model, availability, drag);
                        let (offer, settled) = super::super::take_stock_row_reveal(&ctx, &mut section.focus);
                        let revealing = offer.is_some() || settled;
                        // Same native Output anchor as the stock-parent W48 regression.
                        let span = super::super::super::steam_ui::qam::panel_paint::qam_content_span(view, s);
                        let output_rect = Rect::from_min_size(pos2(span.min, end), vec2(span.span(), 88.0 * s));
                        if !revealing && clear {
                            section.focus.item(&body, output, output_rect, view, Place::Page);
                        }
                        let paint = NativeAudioPaint::for_parent(clear,
                            current_visit && panel.presented_audio_owner().is_some(), clear, revealing);
                        let mut rows = DrawerRows { ui: &body, focus: &mut section.focus,
                            theme: &theme, clip: view, span, y: output_rect.bottom(), s,
                            active: paint == NativeAudioPaint::Live, place: Place::Page, open_style: true };
                        let reveal_ui = (paint == NativeAudioPaint::Reveal).then(|| {
                            let mut disabled = clipped_child(ui, body.max_rect(), body.clip_rect());
                            disabled.disable();
                            disabled
                        });
                        let (toggled, sent, height) = super::super::with_qam_mixer_rows(
                            &mut rows, reveal_ui.as_ref(), |rows| {
                                let toggled = panel.paint_mixer_opener(rows, paint, action.is_none() && !revealing);
                                let start = rows.y;
                                let mut sent = false;
                                if panel.mixer_open {
                                    if paint == NativeAudioPaint::Reveal {
                                        super::super::paint_qam_mixer_reveal(&mut panel.mixer, rows, Some(publication), false);
                                    } else {
                                        sent = panel.mixer.draw(rows, Step { item: frame.step.0, delta: frame.step.1 },
                                            Some(publication), action.is_none(), false).is_some();
                                    }
                                }
                                (toggled, sent, rows.y - start)
                            });
                        if paint == NativeAudioPaint::Reveal {
                            // Capture observations only; assert after consuming the frame.
                            sent_opener_focus = rows.focus.exists(opener);
                        }
                        let open = panel.mixer_open;
                        let probes = panel.mixer.probe_targets().len();
                        let auto_visible = rows.focus.exists(auto);
                        if offer.is_none() {
                            if frame.entered_empty { rows.focus.end_drawer_entry(&[], tab); }
                            else { rows.focus.end(&[], tab); }
                        }
                        record = Some((offer, settled, action, height, open, toggled, sent, probes,
                            rows.focus.current, auto_visible));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert!(!sent_opener_focus, "passive opener leaked into the parent's focus set");
                    record.expect("real parent and mixer painted")
                };

                let before = run(&mut drawer, 550.0, None, false, true, true);
                assert!(before.4 && before.3 > 0.0 && !before.9);
                assert_eq!(before.8, Some(output));
                let first = run(&mut drawer, 550.0, Some(Dir::Up), true, true, true);
                let (key, rect) = first.0.expect("clipped stock row offered a real reveal");
                assert_eq!(key, auto);
                let target = rect.top() / s - 8.0;
                let middle = run(&mut drawer, rect.top() / s + 1.0, None, true, true, true);
                let settle = run(&mut drawer, target, None, true, true, true);
                assert!(middle.0.is_some() && !middle.1, "interpolation is still a read-only reveal");
                assert!(settle.1 && settle.8 == Some(auto), "same visit lands on Auto");
                for frame in [first, middle, settle] {
                    assert!(frame.4 && !frame.5 && !frame.6 && frame.7 == 0 && frame.2.is_none());
                    assert!((frame.3 - before.3).abs() < 0.1, "expanded cohort must not collapse or jump");
                }
                assert!(Arc::ptr_eq(drawer.controls.audio_visit.as_ref().unwrap(), &visit));
                assert!(visit.load(Ordering::Acquire));
                drawer.input(&[(Press::B, false)], 10.0);
                assert!(!drawer.controls.mixer_open && drawer.closing.is_none());
                assert_eq!(drawer.sections[Section::System.index()].focus.current, Some(opener));

                // A real invalid/obscured visit goes through the actual
                // opener's retirement path, rather than preserving the layout.
                for (current_visit, clear) in [(false, true), (true, false)] {
                    drawer.controls.mixer_open = true;
                    let retired = run(&mut drawer, 550.0, None, false, current_visit, clear);
                    assert!(!retired.4 && retired.3 == 0.0 && !retired.6 && retired.7 == 0);
                }
                drawer.controls.mixer_open = true;
                drawer.controls.reset_app_volume();
                assert!(!drawer.controls.mixer_open && !visit.load(Ordering::Acquire));
            });
        }
    }
    #[test]
    fn w34_dedicated_volume_requires_a_unique_consistent_playback_and_retires_receipts() {
        use crate::builtin::library::RunningShortcut;
        let one = RunningShortcut { launch_id: 7, pid: 1234, app_id: None };
        let two = RunningShortcut { launch_id: 8, ..one };
        for (raw, shortcuts, expected) in [
            (None, &[][..], None),
            (Some(42), &[][..], Some(GameVolumeView::Steam(42))),
            (None, &[one][..], Some(GameVolumeView::Shortcut { serial: 7, proof: None })),
            (Some(42), &[one][..], Some(GameVolumeView::Ambiguous)),
            (None, &[one, two][..], Some(GameVolumeView::Ambiguous)),
        ] {
            assert_eq!(GameVolumeView::resolve(Playback::resolve(raw, shortcuts), raw), expected);
        }
        for (playback, raw) in [(Playback::Idle, Some(42)), (Playback::Steam(42), Some(43)),
            (Playback::Steam(42), None), (Playback::Shortcut { serial: 7, profile: None }, Some(42)),
        ] {
            assert_eq!(GameVolumeView::resolve(playback, raw), Some(GameVolumeView::Ambiguous));
        }

        let mut panel = Panel::default();
        let single = GameVolumeView::resolve(Playback::Steam(42), Some(42));
        panel.set_game_volume_view(single);
        panel.game_mixer_request = Some(TrackReceipt::new(12, Intent::receipt_fixture()));
        panel.per_app_mixer_request = Some(TrackReceipt::new(13, Intent::receipt_fixture()));
        panel.mixer_open = true;
        let invocation = Arc::new(AtomicBool::new(true));
        panel.audio_visit = Some(Arc::clone(&invocation));
        panel.set_game_volume_view(single);
        assert_eq!(panel.game_mixer_request.as_ref().map(|r| r.request), Some(12));
        for raw in [Some(42), None] {
            panel.set_game_volume_view(GameVolumeView::resolve(Playback::Multiple, raw));
            assert!(panel.game_mixer_request.is_none(), "old dedicated receipt cannot follow Multiple");
            assert_eq!(panel.app_volume.current_track(), None);
            assert_eq!(panel.per_app_mixer_request.as_ref().map(|r| r.request), Some(13));
            assert!(panel.mixer_open && invocation.load(Ordering::Acquire));
        }
        panel.set_game_volume_view(single);
        assert!(panel.game_mixer_request.is_none(), "a late old receipt is not readmitted on return");
    }

    fn w19_mic_sample(source: &str, muted: bool) -> MicMuteSample {
        MicMuteSample {
            item: mic_mute_id(source), viewport: egui::ViewportId::ROOT,
            muted: Some(muted), receipt: None, busy: false,
        }
    }

    #[test]
    fn w19_mic_mute_focus_identity_is_endpoint_not_receipt_or_readback_value() {
        let mut gate = MicMuteGate::default();
        let mut sample = w19_mic_sample("wire:17:81:fixture", false);
        let id = sample.item;
        assert!(!gate.observe(10, sample));
        assert!(gate.observe(11, sample));
        assert!(gate.observe(11, sample)); // same-frame extra pass does not break or advance stability
        assert!(gate.accepts(11, true, true));
        assert!(!gate.accepts(11, true, true));
        sample.busy = true;
        sample.receipt = Some(MicReceiptStamp { request: 14, state: MicReceiptState::Pending });
        assert!(!gate.observe(12, sample));
        assert_eq!(gate.item(sample.viewport), Some(id));
        sample.muted = Some(true);
        sample.busy = false;
        sample.receipt = Some(MicReceiptStamp { request: 14, state: MicReceiptState::Confirmed(Some(true)) });
        assert!(!gate.observe(13, sample));
        assert!(!gate.observe(13, sample)); // re-paint cannot redeem the stale A
        assert_eq!(gate.item(sample.viewport), Some(id));
        assert!(gate.observe(14, sample));
        assert!(gate.accepts(14, true, true)); // one fresh A
        assert!(!gate.accepts(14, true, true));
        assert_ne!(id, mic_mute_id("wire:17:82:fixture"));
    }

    #[test]
    fn w19_mic_mute_rejects_old_touch_after_hotplug_and_receipt_edges() {
        let a = w19_mic_sample("wire:17:81:fixture", false);
        let b = w19_mic_sample("wire:17:82:fixture", false);
        let press = MicPointer { down: true, pressed: true, released: false, owns_row: true, clicked: false };
        let release = MicPointer { down: false, pressed: false, released: true, owns_row: true, clicked: true };
        let mut gate = MicMuteGate::default();
        assert!(!gate.observe(1, a));
        assert!(gate.observe(2, a));
        assert!(!gate.pointer_action(a.item, true, press));
        assert!(!gate.observe(3, b));
        assert!(!gate.observe(4, a));
        assert!(gate.observe(5, a));
        assert!(!gate.pointer_action(a.item, true, release));
        assert!(!gate.pointer_action(a.item, true, press));
        let failed = MicMuteSample {
            receipt: Some(MicReceiptStamp { request: 12, state: MicReceiptState::TimedOut }),
            ..a
        };
        assert!(!gate.observe(6, failed));
        assert!(gate.observe(7, failed));
        assert!(!gate.pointer_action(a.item, true, release));
        assert!(!gate.pointer_action(a.item, true, press));
        assert!(gate.observe(8, failed));
        assert!(gate.pointer_action(a.item, true, release));
        assert!(!gate.pointer_action(a.item, true, release));
    }

    #[test]
    fn w19_mic_mute_native_row_keeps_focus_while_mixer_outcomes_change() {
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(800.0, 520.0));
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        let mut gate = MicMuteGate::default();
        let mut sample = w19_mic_sample("wire:17:81:fixture", false);
        let item = sample.item;
        focus.current = Some(item);
        for (i, (muted, busy, receipt, pressed, expected)) in [
            (false, false, None, false, None),
            (false, false, None, true, Some(true)),
            (false, true, Some((41, MicReceiptState::Pending)), true, None),
            (false, false, Some((41, MicReceiptState::Unconfirmed)), true, None),
            (false, false, Some((41, MicReceiptState::Unconfirmed)), true, Some(true)),
            (true, false, Some((42, MicReceiptState::Confirmed(Some(true)))), true, None),
            (true, true, Some((43, MicReceiptState::Pending)), true, None),
            (true, false, Some((43, MicReceiptState::Confirmed(None))), false, None),
            (true, false, Some((43, MicReceiptState::Confirmed(None))), true, Some(false)),
        ].into_iter().enumerate() {
            sample.muted = Some(muted);
            sample.busy = busy;
            sample.receipt = receipt.map(|(request, state)| MicReceiptStamp { request, state });
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(1.0 + 0.016 * i as f64), ..Default::default()
            }, |ui| {
                let ready = gate.observe(ui.ctx().cumulative_frame_nr(), sample);
                focus.begin(ui, None, pressed);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen, span: egui::Rangef::new(200.0, 620.0),
                    y: 120.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                };
                intent = mic_mute_intent(&mut rows, Step { item: Some(item), delta: 0 }, &mut gate, item, muted, ready);
                let next = rows.next_rect(48.0);
                let neighbor = qa_id("w19-mic-neighbor");
                assert!(!rows.focus.item(rows.ui, neighbor, next, screen, Place::Page).activated);
                assert!(rows.focus.exists(item));
                rows.focus.end(&[neighbor], neighbor);
            });
            textures.finish(&mut out);
            assert_eq!(intent, expected, "mock frame {i}");
            assert_eq!(focus.current, Some(item), "mock frame {i}");
        }
    }

    #[test]
    fn w52_qam_native_mic_mute_requires_full_row_at_150_percent() {
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 520.0));
        let pane = Rect::from_min_max(pos2(180.0, 0.0), pos2(640.0, 520.0));
        let bottom_clip = Rect::from_min_max(pane.min, pos2(pane.right(), 174.0));
        let right_clip = Rect::from_min_max(pane.min, pos2(pane.right() - 6.0, pane.bottom()));
        let pos = pos2(410.0, 156.0);
        let span = super::super::super::steam_ui::qam::panel_paint::qam_content_span(pane, 1.5);
        assert!(span.max + 16.0 * 1.5 > pane.right(), "fixture uses the real asymmetric inset");
        let theme = ui::Theme::daylight();
        let mut focus = Focus::default();
        let mut gate = MicMuteGate::default();
        let sample = w19_mic_sample("wire:17:81:fixture", false);
        let item = sample.item;
        focus.current = Some(item);
        let contact = |down| vec![
            Event::Touch {
                device_id: TouchDeviceId(1), id: TouchId(1),
                phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None,
            },
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
        ];
        // Both the drawer clip and the underlying Ui clip can cut the real row.
        for (i, (drawer_cut, ui_clip, a, events, expected, held)) in [
            (false, pane, false, vec![], None, false),
            (true, pane, true, vec![], None, false),         // drawer bottom
            (false, bottom_clip, true, vec![], None, false), // Ui bottom
            (false, right_clip, true, vec![], None, false),  // genuine side clip, not legal ink bleed
            (false, pane, true, vec![], Some(true), false),
            (false, pane, false, contact(true), None, true),
            (true, pane, false, vec![], None, false), // clipping retires this contact
            (false, pane, false, contact(false), None, false),
            (false, pane, false, contact(true), None, true),
            (false, pane, false, contact(false), Some(true), false),
            (false, pane, false, vec![], None, false),
        ].into_iter().enumerate() {
            let mut actual = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.0 + 0.1 * i as f64), events,
                ..Default::default()
            }, |ui| {
                let mut body = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                body.set_clip_rect(ui_clip);
                let ready = gate.observe(body.ctx().cumulative_frame_nr(), sample);
                focus.begin(&body, None, a);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus,
                    clip: if drawer_cut { bottom_clip } else { pane },
                    span, y: 120.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                actual = mic_mute_intent(&mut rows, Step { item: Some(item), delta: 0 }, &mut gate, item, false, ready);
                let (row, _) = rows.focus.focused().expect("clipped row keeps logical focus");
                assert!(pane.contains_rect(row) && row.contains(pos));
                assert_eq!(row.right(), pane.right());
                assert!(bottom_clip.contains(row.center()) && !bottom_clip.contains_rect(row));
                assert!(right_clip.contains(row.center()) && !right_clip.contains_rect(row));
                if (drawer_cut || ui_clip != pane) && a {
                    assert!(rows.focus.moved, "clipped A requests reveal");
                }
                let neighbor = qa_id("w52-qam-mic-neighbor");
                let next = rows.next_rect(48.0);
                assert!(!rows.focus.item(rows.ui, neighbor, next, rows.clip, Place::Page).activated);
                rows.focus.end(&[neighbor], neighbor);
            });
            textures.finish(&mut out);
            assert_eq!(actual, expected, "frame {i}");
            assert_eq!(gate.pointer, held.then_some(item), "contact lifetime in frame {i}");
            assert_eq!(focus.current, Some(item), "focus in frame {i}");
        }
    }

    #[test]
    fn m6_w19_exact_endpoint_and_receipt_gate_share_one_fresh_action() {
        let endpoint = |serial, label: &str| Output {
            target: Target::Wire { id: 17, serial, name: "capture".into() }, label: label.into(),
        };
        // Deliberately hold the presentation/source row stable while the actual
        // producer endpoint changes: focus does not confer a backend lease.
        let source = "wire:17:81:fixture";
        let sample = w19_mic_sample(source, false);
        let press = MicPointer { down: true, pressed: true, released: false, owns_row: true, clicked: false };
        let release = MicPointer { down: false, pressed: false, released: true, owns_row: true, clicked: true };
        let mut gate = MicMuteGate::default();
        assert!(!gate.observe_exact(1, sample, endpoint(81, "first"), source));
        assert!(gate.observe_exact(2, sample, endpoint(81, "renamed"), source));
        assert!(gate.observe_exact(2, sample, endpoint(81, "renamed"), source));
        assert!(!gate.pointer_action(sample.item, true, press));
        assert!(gate.endpoint_changed(&endpoint(82, "renamed"), source));
        assert!(!gate.observe_exact(3, sample, endpoint(82, "renamed"), source));
        assert!(!gate.observe_exact(3, sample, endpoint(82, "renamed"), source));
        assert!(gate.observe_exact(4, sample, endpoint(82, "renamed"), source));
        assert!(!gate.pointer_action(sample.item, true, release));
        assert!(!gate.pointer_action(sample.item, true, press));
        assert!(gate.observe_exact(5, sample, endpoint(82, "renamed"), source));
        assert!(gate.pointer_action(sample.item, true, release));
        assert!(gate.accepts(5, true, true));
        assert!(!gate.accepts(5, true, true));
        gate.clear_endpoint();
        assert!(gate.endpoint_changed(&endpoint(83, "renamed"), source));
        assert!(!gate.observe_exact(5, sample, endpoint(82, "renamed"), source));
        assert!(!gate.accepts(5, true, true));
        // Owner/visit renewal constructs a fresh gate; no released touch or
        // retired sample may write in the first new frame.
        let mut gate = MicMuteGate::default();
        assert!(!gate.observe_exact(6, sample, endpoint(82, "renamed"), source));
        assert!(!gate.pointer_action(sample.item, false, release));
    }

    fn output(index: u32) -> Output {
        Output { target: Target::Pulse { name: format!("sink_{index}"), index }, label: "Headphones".into() }
    }
    #[test]
    fn w16_mic_mute_observation_retains_exact_endpoint_identity() {
        let endpoint = |serial, label: &str| Output {
            target: Target::Wire { id: 17, serial, name: "capture".into() },
            label: label.into(),
        };
        let mut last = None;
        assert!(!observe_mic_mute(&mut last, 1, endpoint(82, "before"), "source", false));
        assert!(observe_mic_mute(&mut last, 2, endpoint(82, "after"), "source", false));
        assert!(!observe_mic_mute(&mut last, 3, endpoint(83, "after"), "source", false));
        assert!(!observe_mic_mute(&mut last, 4, endpoint(83, "after"), "other", false));
        assert!(!observe_mic_mute(&mut last, 5, endpoint(83, "after"), "other", true));
        assert!(!observe_mic_mute(&mut last, 7, endpoint(83, "after"), "other", true));
        assert!(observe_mic_mute(&mut last, 8, endpoint(83, "after"), "other", true));
    }

    struct W29AudioProbe {
        before: f32,
        volume: egui::Rect,
        system_y: f32,
        output: egui::FullOutput,
    }

    fn w29_render_front_levels(width: f32, both_sources: bool, high_contrast: bool) -> W29AudioProbe {
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            data.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), high_contrast);
        });
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        let theme = ui::Theme::daylight();
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut focus = Focus::default();
        let (mut before, mut volume, mut system_y) = (0.0, egui::Rect::NOTHING, 0.0);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                span: egui::Rangef::new(1380.4, 1380.4 + width), y: 224.51, s: 1.495,
                active: true, place: Place::Page, open_style: true,
            };
            let rhythm = FrontLevelRhythm::new(&rows, both_sources, true);
            // Exercise the same physical 64pt level row allocation. No device method runs.
            let _ = super::super::steam_qam_field_rect(&mut rows, 64.0);
            rhythm.after_brightness(&mut rows);
            before = rows.y;
            rhythm.audio_heading(&mut rows, &palette);
            volume = super::super::steam_qam_field_rect(&mut rows, 64.0);
            rhythm.after_volume(&mut rows);
            system_y = rows.y;
        });
        textures.finish(&mut output);
        W29AudioProbe { before, volume, system_y, output }
    }

    #[test]
    fn w29_wide_audio_section_and_real_volume_align_without_shifting_the_system_block() {
        let before = w29_render_front_levels(509.2, false, false);
        let after = w29_render_front_levels(509.2, true, false);
        assert!((after.before - before.before - 24.0 * 1.495).abs() < 0.03);
        assert!((after.volume.top() - before.volume.top() - 14.0 * 1.495).abs() < 0.03);
        assert!((after.volume.height() - before.volume.height()).abs() < 0.03);
        assert!((after.system_y - before.system_y).abs() < 0.03);
        assert!((414.0..=418.0).contains(&after.volume.top()));
    }

    #[test]
    fn w29_audio_caption_preserves_compact_fallback_and_high_contrast() {
        let compact = w29_render_front_levels(318.0, true, false);
        let one_source = w29_render_front_levels(318.0, false, false);
        assert!((compact.before - one_source.before).abs() < 0.03);
        assert_eq!(compact.volume, one_source.volume);
        assert_eq!(compact.system_y, one_source.system_y);

        for high_contrast in [false, true] {
            let wide = w29_render_front_levels(509.2, true, high_contrast);
            let (title, clip) = w29_label_shapes(&wide.output, t!("Audio")).expect("real native section heading");
            let galley = egui::Rect::from_min_size(title.pos, title.galley.size());
            assert!(clip.contains_rect(galley));
            assert!(galley.center().y < wide.volume.top());
            let color = if high_contrast { SteamSkinPalette::steam_deck_dark().text_primary }
                else { egui::Color32::from_rgb(183, 185, 187) };
            assert_eq!(title.fallback_color, color);
        }
    }

    fn w29_label_shapes<'a>(
        out: &'a egui::FullOutput,
        text: &str,
    ) -> Option<(&'a egui::epaint::TextShape, egui::Rect)> {
        out.shapes.iter().find_map(|d| match &d.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some((t, d.clip_rect)),
            _ => None,
        })
    }

    #[test]
    fn w10_qam_front_levels_require_steam_and_a_real_host_source() {
        for (light, output) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(quick_settings_level_front(true, true, light, output), (light, output));
            assert_eq!(quick_settings_level_front(false, true, light, output), (false, false));
            assert_eq!(quick_settings_level_front(true, false, light, output), (false, false));
        }
    }

    #[test]
    fn volume_step_does_not_cross_an_external_unmute() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.raw_volume = Some(40);
        sys.can_set_volume = true;
        sys.volume_percent = Some(40);
        sys.volume_muted = true;
        assert!(!p.volume_ready(&sys));
        p.observe(&sys);
        sys.volume_muted = false;
        assert!(!p.volume_ready(&sys));
        p.observe(&sys);
        assert!(p.volume_ready(&sys));
    }

    #[test]
    fn pending_confirm_cannot_cross_an_output_or_mute_change() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.raw_volume = Some(22);
        assert_eq!(p.observe(&sys), (false, false, true));
        assert_eq!(p.observe(&sys), (true, true, true));
        sys.volume_muted = true;
        assert_eq!(p.observe(&sys), (true, false, true));
        sys.controls.raw_volume = Some(97);
        assert_eq!(p.observe(&sys), (true, false, true));
        sys.controls.current = Some(output(2));
        assert_eq!(p.observe(&sys), (false, false, true));
    }
    #[test]
    fn focus_loss_or_section_entry_cancels_previous_confirmation() {
        let ctx = egui::Context::default();
        let mut p = Panel::default();
        p.enter();
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
        p.preview = Some((output(1), output(2)));
        p.focus(false);
        assert!(p.preview.is_none());
        assert!(!p.ready(&ctx));
        p.focus(true);
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
    }
    #[test]
    fn preview_is_revoked_even_while_the_row_is_clipped() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.outputs = vec![output(1), output(2)];
        p.observe(&sys);
        p.choose(&output(1), &sys.controls.outputs, 1, false);
        sys.controls.outputs[1] = output(3);
        assert!(!p.observe(&sys).0);
        assert!(p.preview.is_none());
        sys.controls.outputs[1] = output(2);
        p.observe(&sys);
        assert!(p.choose(&output(1), &sys.controls.outputs, 0, true).is_none());
    }

    #[test]
    fn output_selection_never_follows_a_reused_slot_or_label() {
        let mut p = Panel::default();
        let a = output(1);
        let b = output(2);
        let c = output(3);
        let choices = [a.clone(), b.clone()];
        assert_eq!(p.choose(&a, &[], 1, false), None);
        assert_eq!(p.choose(&a, &choices, 1, true), None);
        assert_eq!(p.choose(&a, &[a.clone(), c], 0, true), None);
        assert!(p.preview.is_none());
        assert_eq!(p.choose(&a, &choices, 0, true), None);
        assert!(p.cancel());
        assert_eq!(p.choose(&a, &choices, -1, false), None);
        assert_eq!(p.choose(&a, &choices, 0, true), Some(b.clone()));
        assert!(!p.cancel());
    }

    #[test]
    fn malformed_percentages_are_clamped_before_display_and_step_baseline() {
        assert_eq!(clamp_percent(0), 0);
        assert_eq!(clamp_percent(100), 100);
        assert_eq!(clamp_percent(255), 100);

        let mut last = None;
        // First observation only records the baseline; out-of-range values clamp to 100.
        assert!(!Panel::level_ready(&mut last, Some(250), false, true));
        assert_eq!(last, Some(100));
        assert!(Panel::level_ready(&mut last, Some(120), false, true));
        assert_eq!(last, Some(100));
        // A real readback change requires a fresh baseline before another step.
        assert!(!Panel::level_ready(&mut last, Some(95), false, true));
        assert_eq!(last, Some(95));
        // Coalescing our own pending step stays allowed.
        assert!(Panel::level_ready(&mut last, Some(90), true, true));
        assert_eq!(last, Some(90));
        // Read-only rows drop the baseline instead of writing queued steps.
        assert!(!Panel::level_ready(&mut last, Some(90), true, false));
        assert_eq!(last, None);
        assert!(!Panel::level_ready(&mut last, Some(90), true, false));
        assert_eq!(last, None);
        assert!(!Panel::level_ready(&mut last, Some(90), false, true));
        assert_eq!(last, Some(90));
        assert!(!Panel::level_ready(&mut last, None, false, true));
        assert_eq!(last, None);
    }

    #[test]
    fn m56w_pending_brightness_keeps_measured_readout_but_retires_old_contact_and_volume_retries() {
        use egui::{Event, Modifiers, PointerButton, Rect, TouchDeviceId, TouchId, TouchPhase};
        let read = host_brightness_display;
        // Pending brightness remains *measured*, never the requested target.
        assert_eq!(read(Some((0,41)),false,true,false,Some(0),Some(41)),Some((0,41)));
        assert_eq!(read(None,true,true,false,Some(0),Some(41)),Some((0,41)));
        assert_eq!(read(None,true,true,false,Some(42),Some(1024)),Some((42,1024)));
        let floor=read(None,true,true,false,Some(0),Some(41)).unwrap();
        assert_eq!(special_level_readout(true,false,Some(floor.0),Some(floor.1)),Some(t!("Minimum")));
        let dark=read(None,true,true,false,Some(0),Some(0)).unwrap();
        assert_eq!(special_level_readout(true,false,Some(dark.0),Some(dark.1)),None);
        for v in [
            read(None,true,false,false,Some(42),Some(1024)),
            read(None,true,true,true,Some(42),Some(1024)),
            read(None,true,true,false,None,Some(1024)),
            read(None,true,true,false,Some(42),None),
            read(None,true,true,false,Some(255),Some(1024)),
            read(None,false,true,false,Some(42),Some(1024)),
        ] { assert_eq!(v,None,"unknown/unavailable/nonpending cannot fabricate readback"); }
        // Retaining a visible numeric readout is not permission to keep the
        // pending backlight's gesture. An actual readback then re-arms on a
        // fresh contact only, not an old release.
        let rect=Rect::from_min_max(pos2(10.,10.),pos2(350.,80.));
        let bar=Rect::from_min_max(pos2(40.,54.),pos2(320.,60.));
        let view=Some(HostTrackView{viewport:egui::ViewportId::ROOT,rect,visible:rect,travel:bar,
            ink:bar,radius:12.,drag_radius:15.});
        let center=bar.center();let end=pos2(bar.right(),center.y);
        let touch=|id,phase,p|vec![
            Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),phase,pos:p,force:None},
            Event::PointerMoved(p),
            Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:phase==TouchPhase::Start,modifiers:Modifiers::NONE},
        ];
        let mut track=HostLevelTrack::default();
        assert!(track.pointer(1,view,0.42,&[],None,false,false,true,true).is_none());
        assert_eq!(track.pointer(2,view,0.42,&touch(1,TouchPhase::Start,center),Some(center),true,true,true,true),Some(center));
        assert!(track.pointer(3,None,0.42,&[],Some(center),true,false,true,false).is_none());
        assert_eq!(read(None,true,true,false,Some(42),Some(1024)),Some((42,1024)));
        assert!(track.pointer(4,view,0.42,&touch(1,TouchPhase::End,end),Some(end),false,false,true,false).is_none());
        assert!(track.pointer(5,view,0.42,&[],None,false,false,true,true).is_none());
        assert_eq!(track.pointer(6,view,0.42,&touch(2,TouchPhase::Start,end),Some(end),true,true,true,true),Some(end));
        assert_eq!(view.unwrap().value(end,5),Some(100));
        assert_eq!(view.unwrap().value(pos2(bar.left(),bar.center().y),5),Some(5));
        // Actual volume admission coalesces the producer's pending preview,
        // and a correcting failure waits one matching frame before retry.
        let mut panel=Panel::default();let mut sys=super::super::super::system::SystemStatus::default();
        sys.controls.current=Some(output(1));
        sys.can_set_volume=true;sys.volume_percent=Some(40);sys.controls.raw_volume=Some(40);
        assert!(!panel.volume_ready(&sys));let (a,b,c)=panel.observe(&sys);
        assert!(host_snapshot_needs_settle(a,c,b,true));
        assert!(panel.volume_ready(&sys));let (a,b,c)=panel.observe(&sys);
        assert!(!host_snapshot_needs_settle(a,c,b,true));
        sys.controls.pending_audio=true;
        for preview in [45,50,55] {
            sys.volume_percent=Some(preview);
            assert!(panel.volume_ready(&sys));panel.observe(&sys);
        }
        let (a,b,c)=panel.observe(&sys);assert!(!host_snapshot_needs_settle(a,c,b,true),"settled pending preview must not spin repaint");
        sys.controls.pending_audio=false;sys.controls.audio_error=true;
        sys.volume_percent=Some(40);
        assert!(!panel.volume_ready(&sys));let (a,b,c)=panel.observe(&sys);
        assert!(host_snapshot_needs_settle(a,c,b,true));
        assert!(panel.volume_ready(&sys));let (a,b,c)=panel.observe(&sys);
        assert!(!host_snapshot_needs_settle(a,c,b,true),"failure corrected once, fresh retry available");
        sys.volume_muted=true;panel.observe(&sys);
        assert_eq!(special_level_readout(true,true,Some(40),None),Some(t!("Muted")));
        sys.volume_muted=false;assert!(!panel.volume_ready(&sys),"external unmute must not inherit action");
    }

    #[test]
    fn volume_ready_clamps_malformed_readings_and_blocks_external_unmute() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.raw_volume = Some(40);
        sys.can_set_volume = true;
        sys.volume_muted = true;
        sys.volume_percent = Some(250);
        assert!(!p.volume_ready(&sys));
        assert_eq!(p.last_volume, Some(100));
        // The clamped reading is stable, so a volume step is allowed only after
        // observing the mute state as well.
        assert!(p.volume_ready(&sys));
        p.last_mute = Some((true, Some(40), false));
        sys.volume_muted = false;
        assert!(!p.volume_ready(&sys));
        p.observe(&sys);
        assert!(p.volume_ready(&sys));
    }

    #[test]
    fn mute_toggle_invariants_preserve_seen_raw_volume_and_pending_guards() {
        assert_eq!(mute_action(false, None, false, true), Some(MuteAction::Mute));
        assert_eq!(mute_action(false, None, true, true), Some(MuteAction::Mute));
        assert_eq!(mute_action(true, Some(97), false, true), Some(MuteAction::Unmute(97)));
        assert_eq!(mute_action(true, Some(125), false, true), Some(MuteAction::Unmute(125)));
        assert_eq!(mute_action(true, None, false, true), None);
        assert_eq!(mute_action(true, Some(97), true, true), None);
        assert_eq!(mute_action(false, Some(97), false, false), None);
        assert_eq!(mute_action(true, Some(97), false, false), None);

        assert!(crossed_unmute(Some((true, Some(40), false)), false));
        assert!(!crossed_unmute(Some((true, Some(40), false)), true));
        assert!(!crossed_unmute(Some((false, Some(40), false)), false));
        assert!(!crossed_unmute(Some((false, Some(40), false)), true));
        assert!(!crossed_unmute(None, false));
    }

    #[test]
    fn preview_rejects_same_target_aliases_and_corrupted_pairs() {
        let mut p = Panel::default();
        let a = output(1);
        let b = output(2);
        let mut alias = b.clone();
        alias.label = "Speakers".into();
        let duplicated = [a.clone(), b.clone(), alias];
        assert!(!unique_targets(&duplicated));
        assert!(unique_targets(&[a.clone(), b.clone()]));
        p.preview = Some((a.clone(), b.clone()));
        assert_eq!(p.choose(&a, &duplicated, 0, true), None);
        assert!(p.preview.is_none());

        p.preview = Some((a.clone(), a.clone()));
        assert_eq!(p.choose(&a, &[a.clone(), b.clone()], 0, true), None);
        assert!(p.preview.is_none());

        p.preview = Some((output(3), b.clone()));
        assert_eq!(p.choose(&a, &[a.clone(), b.clone()], 0, true), None);
        assert!(p.preview.is_none());
    }

    #[test]
    fn output_cycling_wraps_once_per_step_and_confirms_only_a_preview() {
        let mut p = Panel::default();
        let a = output(1);
        let b = output(2);
        let c = output(3);
        let choices = [a.clone(), b.clone(), c.clone()];
        // A large delta still moves one slot rather than skipping a destination.
        assert_eq!(p.choose(&a, &choices, 100, false), None);
        assert_eq!(p.preview, Some((a.clone(), b.clone())));
        assert_eq!(p.choose(&a, &choices, 1, false), None);
        assert_eq!(p.preview, Some((a.clone(), c.clone())));
        assert_eq!(p.choose(&a, &choices, 1, false), None);
        assert!(p.preview.is_none());
        assert_eq!(p.choose(&a, &choices, -7, false), None);
        assert_eq!(p.preview, Some((a.clone(), c.clone())));
        // Confirmation without a preview arms a preview first, never switches directly.
        assert_eq!(p.choose(&a, &choices, 0, true), Some(c.clone()));
        assert!(p.preview.is_none());
        assert_eq!(p.choose(&a, &choices, 0, true), None);
        assert_eq!(p.preview, Some((a.clone(), b.clone())));
        assert_eq!(p.choose(&a, &choices, 0, true), Some(b.clone()));
        assert!(p.preview.is_none());
        // Confirmation cannot survive the displayed output changing.
        assert_eq!(p.choose(&a, &choices, 1, false), None);
        assert_eq!(p.choose(&b, &choices, 0, true), None);
        assert!(p.preview.is_none());
        // A vanished target or current output cancels instead of reinterpreting a slot.
        assert_eq!(p.choose(&a, &choices, 1, false), None);
        assert_eq!(p.choose(&a, &[a.clone(), c.clone()], 0, true), None);
        assert!(p.preview.is_none());
        assert_eq!(p.choose(&c, &[a.clone(), b.clone()], 1, false), None);
        assert!(p.preview.is_none());
    }

    #[test]
    fn w52_output_choice_loses_clipped_preview_and_requires_fresh_touch_or_a() {
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 520.0));
        let pane = Rect::from_min_max(pos2(180.0, 60.0), pos2(700.0, 445.0));
        let span = super::super::super::steam_ui::qam::panel_paint::qam_content_span(pane, 1.5);
        let y = 110.0;
        let row = Rect::from_min_size(pos2(span.min, y), egui::vec2(span.span(), super::super::OUTPUT_CHOICE_HEIGHT * 1.5));
        let pos = row.center();
        let name_at = pos2(pos.x, row.bottom() - 26.0 * 1.5);
        let cut_top = Rect::from_min_max(pos2(pane.left(), y + 44.0 * 1.5), pane.max);
        let cut_side = Rect::from_min_max(pane.min, pos2(row.right() - 6.0, pane.bottom()));
        assert!(cut_top.contains(name_at) && !cut_top.contains_rect(row));
        assert!(cut_side.contains(name_at) && !cut_side.contains_rect(row));
        let theme = ui::Theme::daylight();
        let item = qa_id("system-output");
        let mut focus = Focus::default();
        focus.current = Some(item);
        let mut panel = Panel::default();
        let a = output(1);
        let b = output(2);
        let choices = [a.clone(), b.clone()];
        let contact = |down| vec![
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
        ];
        // Drive the same focus registration and selection reducer as show().
        // The switch result is the sole intent that may reach the audio worker.
        for (i, (drawer_clip, ui_clip, press, delta, events, preview, switch)) in [
            (pane, pane, false, 0, vec![], false, false),
            (cut_top, pane, false, 1, vec![], false, false),
            (pane, pane, false, 1, vec![], true, false),
            (cut_top, pane, true, 0, vec![], false, false),
            (pane, pane, false, 1, vec![], true, false),
            (pane, cut_side, true, 0, vec![], false, false),
            (cut_top, pane, false, 0, contact(true), false, false),
            (pane, pane, false, 0, contact(false), false, false),
            (pane, pane, false, 1, vec![], true, false),
            (pane, pane, false, 0, contact(true), true, false),
            (cut_top, pane, false, 0, vec![], false, false),
            (pane, pane, false, 0, contact(false), false, false),
            (pane, pane, false, 0, contact(true), false, false),
            (pane, pane, false, 0, contact(false), true, false),
            (pane, pane, false, 0, contact(true), true, false),
            (pane, pane, false, 0, contact(false), false, true),
            (pane, pane, true, 0, vec![], true, false),
            (pane, pane, true, 0, vec![], false, true),
        ].into_iter().enumerate() {
            let mut next = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.0 + 0.2 * i as f64), events,
                ..Default::default()
            }, |ui| {
                let mut body = ui.new_child(egui::UiBuilder::new().max_rect(pane));
                body.set_clip_rect(ui_clip);
                focus.begin(&body, None, press);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus, clip: drawer_clip,
                    span, y, s: 1.5, active: true, place: Place::Page, open_style: true,
                };
                let actual = rows.next_rect(super::super::OUTPUT_CHOICE_HEIGHT);
                assert_eq!(actual, row);
                let (hit, _, chosen) = panel.output_choice(&mut rows, actual, Step { item: Some(item), delta }, &a, &choices, true);
                next = chosen;
                assert_eq!(rows.focus.focused().map(|(r, _)| r), Some(row), "logical row in frame {i}");
                if drawer_clip != pane || ui_clip != pane {
                    assert!(hit.response.is_none(), "partial pointer hit in frame {i}");
                    if press { assert!(rows.focus.moved, "clipped A still reveals frame {i}"); }
                }
                rows.focus.end(&[item], item);
            });
            textures.finish(&mut out);
            assert_eq!(focus.current, Some(item), "focus in frame {i}");
            assert_eq!(panel.preview.is_some(), preview, "preview in frame {i}");
            assert_eq!(next.as_ref(), switch.then_some(&b), "write intent in frame {i}");
        }
    }

    #[test]
    fn aliasing_inventory_revokes_preview_and_blocks_switching() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        let a = output(1);
        let b = output(2);
        sys.controls.current = Some(a.clone());
        sys.controls.outputs = vec![a.clone(), b.clone()];
        assert_eq!(p.observe(&sys), (false, false, true));
        assert_eq!(p.choose(&a, &sys.controls.outputs, 1, false), None);
        assert!(p.preview.is_some());
        let mut alias = b.clone();
        alias.label = "Speakers".into();
        sys.controls.outputs.push(alias);
        assert_eq!(p.observe(&sys), (false, false, true));
        assert!(p.preview.is_none());
    }

    #[test]
    fn focus_transitions_resettle_once_without_resetting_stable_focus() {
        let ctx = egui::Context::default();
        let mut p = Panel::default();
        p.focus(false);
        assert!(!p.ready(&ctx));
        p.focus(true);
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
        // Repeated focus(true) frames must not re-arm the settle guard.
        p.focus(true);
        assert!(p.ready(&ctx));
        p.focus(false);
        assert!(!p.ready(&ctx));
        assert!(!p.ready(&ctx));
        p.focus(false);
        assert!(!p.ready(&ctx));
        p.focus(true);
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
    }

    #[test]
    fn bluetooth_toggle_action_and_observer_guard_against_stale_state() {
        use super::super::super::system::RadioState;

        assert_eq!(bluetooth_toggle_action(Some(true), false, false, false), Some(true));
        assert_eq!(bluetooth_toggle_action(Some(true), true, false, false), None);
        assert_eq!(bluetooth_toggle_action(Some(true), false, true, false), None);
        assert_eq!(bluetooth_toggle_action(Some(true), false, false, true), None);
        assert_eq!(bluetooth_toggle_action(None, false, false, false), None);

        assert_eq!(radio_error_note(RadioError::None), None);
        assert!(radio_error_note(RadioError::SshSessionActive).is_some());
        assert!(radio_error_note(RadioError::Unavailable).is_some());
        assert!(radio_error_note(RadioError::Unconfirmed).is_some());

        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.radios.bluetooth = RadioState::Off;
        // First observation seeds state and returns false so a held press cannot fire immediately.
        assert!(!p.observe_bluetooth(&sys));
        assert!(p.observe_bluetooth(&sys));
        // External state change revokes same_bluetooth for one frame.
        sys.controls.radios.bluetooth = RadioState::On;
        assert!(!p.observe_bluetooth(&sys));
        assert!(p.observe_bluetooth(&sys));
        // Pending radio transition also resets stability.
        sys.controls.pending_radio = true;
        assert!(!p.observe_bluetooth(&sys));
    }

    #[test]
    fn output_tile_device_label_uses_full_inner_width() {
        let s = 2.07_f32;
        let rect_w = 292.0 * s;
        let (title_w, name_w) = output_tile_widths(rect_w, s);
        assert!((title_w - 184.0 * s).abs() < 1e-2);
        assert!((name_w - 264.0 * s).abs() < 1e-2);
        assert!(name_w > title_w * 1.40, "device label should gain >40% horizontal width over caret-bounded row");
    }

    #[test]
    fn airplane_mode_toggle_is_strictly_blocked_while_ssh_is_active() {
        // Enabling Airplane mode while SSH is active MUST be blocked.
        assert_eq!(
            airplane_toggle_decision(Some(false), true, true, false, false, false),
            AirplaneToggleDecision::BlockedBySsh
        );
        // Even if current state is unknown, enabling Airplane mode while SSH is active stays blocked.
        assert_eq!(
            airplane_toggle_decision(None, true, true, false, false, false),
            AirplaneToggleDecision::BlockedBySsh
        );
        // Turning Airplane mode OFF (restoring radios) is safe even if SSH flag is set.
        assert_eq!(
            airplane_toggle_decision(Some(true), false, true, false, false, false),
            AirplaneToggleDecision::Set(false)
        );
        // Without SSH, enabling/disabling Airplane mode proceeds when controllable.
        assert_eq!(
            airplane_toggle_decision(Some(false), true, false, false, false, false),
            AirplaneToggleDecision::Set(true)
        );
        // Pending, demo, unavailable, or unknown non-SSH states are ignored safely.
        assert_eq!(
            airplane_toggle_decision(Some(false), true, false, true, false, false),
            AirplaneToggleDecision::Ignored
        );
        assert_eq!(
            airplane_toggle_decision(Some(false), true, false, false, true, false),
            AirplaneToggleDecision::Ignored
        );
        assert_eq!(
            airplane_toggle_decision(Some(false), true, false, false, false, true),
            AirplaneToggleDecision::Ignored
        );
        assert_eq!(
            radio_error_note(RadioError::SshSessionActive),
            Some(t!("Airplane mode blocked while SSH is active."))
        );
    }

    fn w25_label_shapes<'a>(
        out: &'a egui::FullOutput,
        text: &str,
    ) -> Option<(&'a egui::epaint::TextShape, egui::Rect)> {
        out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(g) if g.galley.text() == text => Some((g, shape.clip_rect)),
            _ => None,
        })
    }

    #[test]
    fn w25_qam_status_rows_are_flat_and_keep_real_level_and_connection_readbacks() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        let span = egui::Rangef::new(1380.0, 1890.0);
        let theme = ui::Theme::daylight();
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut focus = super::super::super::focus::Focus::default();
        let mut y = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen, span,
                y: 565.0, s: 1.495, active: true,
                place: super::super::super::focus::Place::Page, open_style: true,
            };
            draw_steam_status_row(&mut rows, "system-battery", "Battery", "100% · Fully charged · 34.0 °C", 3, &palette);
            draw_steam_status_row(&mut rows, "system-wifi", "Wi-Fi", "Connected · Example (81%)", 3, &palette);
            y = rows.y;
        });
        textures.finish(&mut out);
        assert!(focus.exists(qa_id("system-battery")) && focus.exists(qa_id("system-wifi")));
        assert!((y - (565.0 + 96.0 * 1.495)).abs() < 0.04);
        assert!(!out.shapes.iter().any(|d| matches!(&d.shape,
            egui::Shape::Rect(r) if r.fill == palette.value_pill_bg)));
        let rule_count = out.shapes.iter().filter(|d| matches!(&d.shape,
            egui::Shape::LineSegment { points, stroke } if
                (points[1].x - points[0].x - span.span()).abs() < 0.02
                && stroke.color == super::super::super::steam_skin::SpPalette::FIELD_SEPARATOR)).count();
        assert_eq!(rule_count, 2);
        for (label, detail) in [
            ("Battery", "100% · Fully charged · 34.0 °C"),
            ("Wi-Fi", "Connected · Example (81%)"),
        ] {
            let (title, clip) = w25_label_shapes(&out, label).expect("real localized control label");
            let (value, detail_clip) = w25_label_shapes(&out, detail).expect("real readback, no emulated toggle");
            let a = egui::Rect::from_min_size(title.pos, title.galley.size());
            let b = egui::Rect::from_min_size(value.pos, value.galley.size());
            assert!(!title.galley.elided && !value.galley.elided);
            assert!((a.center().y - b.center().y).abs() < 0.01 && a.right() + 12.0 < b.left());
            assert!(clip.contains_rect(a) && detail_clip.contains_rect(b));
            assert_eq!(value.fallback_color, palette.text_secondary);
        }
    }

    #[test]
    fn w25_qam_status_stacks_on_narrow_panes_and_focus_does_not_activate_the_next_item() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(550.0, 410.0));
        let span = egui::Rangef::new(312.0, 525.0);
        let theme = ui::Theme::daylight();
        let palette = SteamSkinPalette::steam_deck_dark();
        let page = super::super::super::focus::Place::Page;
        let key = qa_id("system-wifi");
        let mut focus = super::super::super::focus::Focus::default();
        let detail = "Connected · A very long but genuine wireless network 99%";
        let mut rect = egui::Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(key);
            focus.begin(ui, None, true);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen, span,
                y: 60.0, s: 1.25, active: true, place: page, open_style: true,
            };
            draw_steam_status_row(&mut rows, "system-wifi", "Wi-Fi", detail, 3, &palette);
            rect = rows.focus.focused().expect("read-only row must still scroll into view").0;
            let next = rows.next_rect(48.0);
            assert!(!rows.focus.item(ui, qa_id("following-live-switch"), next, screen, page).activated);
        });
        textures.finish(&mut out);
        let (title, _) = w25_label_shapes(&out, "Wi-Fi").expect("title");
        let (value, clip) = w25_label_shapes(&out, detail).expect("full wrapped detail");
        assert!(rect.height() > 60.0);
        assert!((2..=3).contains(&value.galley.rows.len()) && !value.galley.elided);
        assert_eq!(title.pos.x, value.pos.x);
        assert!(title.pos.y + title.galley.size().y < value.pos.y);
        assert!(clip.contains_rect(egui::Rect::from_min_size(value.pos, value.galley.size())));
        assert!(out.shapes.iter().any(|d| matches!(&d.shape, egui::Shape::Rect(r) if
            r.rect == rect && r.fill == super::super::super::steam_skin::SpPalette::GREYNEUTRAL_8)));
        assert_eq!(value.fallback_color, palette.text_primary);
    }

    #[test]
    fn w26_qam_airplane_unknown_is_read_only_and_known_state_keeps_the_ssh_gate() {
        use super::super::super::steam_skin::SpPalette;
        use super::super::super::steam_skin_switch::ActiveSkin;

        let palette = SteamSkinPalette::steam_deck_dark();
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        let theme = ui::Theme::daylight();
        for (steam, state, mut prior, active, expected) in [
            (true, None, Some(false), true, None),
            (true, Some(false), None, true, None),
            (true, Some(false), Some(true), true, None),
            (true, Some(false), Some(false), true, Some(true)),
            (true, Some(true), Some(true), true, Some(false)),
            (true, Some(false), Some(false), false, None),
            (false, None, None, true, Some(true)),
        ] {
            let same = airplane_snapshot_unchanged(&mut prior, state);
            assert_eq!(prior, state);
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let skin = if steam { ActiveSkin::SteamGameMode } else { ActiveSkin::AuroraDefault };
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), skin));
            let mut focus = super::super::super::focus::Focus::default();
            let mut intent = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.current = Some(qa_id("system-airplane"));
                    focus.begin(ui, None, active);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: egui::Rangef::new(1380.0, 1890.0), y: 720.0, s: 1.495,
                        active, place: super::super::super::focus::Place::Page, open_style: true,
                    };
                    intent = draw_airplane_mode(&mut rows, Step { item: None, delta: 0 }, state, same, &palette);
                },
            );
            textures.finish(&mut out);
            assert_eq!(intent, expected);
            assert!(focus.exists(qa_id("system-airplane")));
            let thumb = out.shapes.iter().any(|d| matches!(&d.shape,
                egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG));
            assert_eq!(thumb, steam && state.is_some());
            if steam && state.is_none() {
                assert!(w25_label_shapes(&out, t!("Unknown")).is_some());
            }
            if let Some(desired) = intent {
                let after = airplane_toggle_decision(state, desired, true, false, false, false);
                assert_eq!(after, if desired {
                    AirplaneToggleDecision::BlockedBySsh
                } else {
                    AirplaneToggleDecision::Set(false)
                });
            }
        }
    }

    #[test]
    fn steam_status_card_height_compacts_single_line_expands_multiline_and_sanitizes_inputs() {
        // Single-line text clamps cleanly to 48.0 logical height across display scales.
        for (text_h, s) in [(18.0_f32, 1.0_f32), (27.0, 1.5), (12.0, 0.67), (0.0, 1.0)] {
            let h = steam_status_card_height(text_h, s);
            assert!(
                (h - 48.0).abs() < 1e-3,
                "single-line status card should clamp to 48.0, got {h} for text_h={text_h}, s={s}"
            );
        }

        // 2-line and 3-line telemetry expand proportionally with >= 24.0 * s vertical padding.
        for (text_h, s) in [(36.0_f32, 1.0_f32), (54.0, 1.0), (54.0, 1.5), (81.0, 1.5)] {
            let h = steam_status_card_height(text_h, s);
            assert!(h > 48.0, "multi-line text_h={text_h} at s={s} should expand past 48.0, got {h}");
            assert!(
                h * s >= text_h + 24.0 * s - 1e-3,
                "card pixel height {} must leave >= 24*s padding for text_h={text_h}, s={s}",
                h * s
            );
        }

        // Non-finite, zero, and negative inputs never produce NaN or infinite heights.
        for (text_h, s) in [
            (20.0_f32, 0.0_f32),
            (20.0, -1.0),
            (20.0, f32::NAN),
            (20.0, f32::INFINITY),
            (20.0, f32::NEG_INFINITY),
            (-15.0, 1.0),
            (f32::NAN, 1.0),
            (f32::INFINITY, 1.0),
            (f32::NEG_INFINITY, 1.0),
            (f32::MAX, 0.01),
        ] {
            let h = steam_status_card_height(text_h, s);
            assert!(h.is_finite(), "height must be finite for text_h={text_h}, s={s}");
            assert!(
                (h - 48.0).abs() < 1e-3,
                "invalid input (text_h={text_h}, s={s}) should clamp to 48.0, got {h}"
            );
        }
    }
}
