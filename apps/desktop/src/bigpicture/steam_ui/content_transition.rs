//! MT-14: paint-only horizontal tab motion. Capture outgoing ink only on
//! a real switch; never rerun widgets, providers or input handling.
use egui::epaint::{ClippedShape, TextureId};
use egui::layers::{LayerId, ShapeIdx};
use egui::{Context, Id, Rect, Shape, Ui, vec2};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const EXIT: f64 = 0.080;
const ENTER: f64 = 0.320;
#[cfg(test)]
const TOTAL: f64 = EXIT + ENTER;
const LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Exit(f32, f32),
    Enter(f32, f32),
    Done,
}

use super::super::ui_motion::{css_tab_transition, lerp};

// Store segment origins and the absolute monotonic deadline, not a frame
// counter. A new logical tab can redirect the still-visible outgoing ink.
#[derive(Clone, Copy, Debug)]
struct Timeline {
    start: f64,
    exit_secs: f64,
    enter_secs: f64,
    exit_from: (f32, f32),
    exit_to: f32,
    enter_from: (f32, f32),
}

impl Timeline {
    fn new(start: f64, dir: f32, origin: (f32, f32)) -> Self {
        Self {
            start,
            exit_secs: EXIT,
            enter_secs: ENTER,
            exit_from: origin,
            exit_to: -dir * 0.1,
            enter_from: (dir * 0.1, 0.0),
        }
    }

    // When policy forbids an outgoing snapshot (Home), exiting would only
    // erase the actual incoming page. Keep the directional CSS entrance on
    // live ink, fully readable from its first pass, without retaining a frame.
    fn live_entry(start: f64, off: f32) -> Self {
        Self {
            start,
            exit_secs: 0.0,
            enter_secs: ENTER,
            exit_from: (0.0, 1.0),
            exit_to: 0.0,
            enter_from: (off, 1.0),
        }
    }

    fn reverse(start: f64, off: f32, alpha: f32) -> Self {
        // Return only over the distance already travelled. Keep a t=0
        // sample even for an instantaneous A->B->A on the first frame.
        let distance = (off.abs() / 0.1).max(1.0 - alpha).clamp(0.0, 1.0);
        Self {
            start,
            exit_secs: 0.0,
            enter_secs: (ENTER * f64::from(distance)).max(0.001),
            exit_from: (off, alpha),
            exit_to: off,
            enter_from: (off, alpha),
        }
    }

    fn sample(self, now: f64) -> Phase {
        let elapsed = now - self.start;
        if !elapsed.is_finite() || elapsed < 0.0 || now >= self.start + (self.exit_secs + self.enter_secs) {
            Phase::Done
        } else if now < self.start + self.exit_secs {
            let k = css_tab_transition((elapsed / self.exit_secs) as f32, false);
            Phase::Exit(lerp(self.exit_from.0, self.exit_to, k), lerp(self.exit_from.1, 0.0, k))
        } else {
            let k = css_tab_transition(((elapsed - self.exit_secs) / self.enter_secs) as f32, true);
            Phase::Enter(lerp(self.enter_from.0, 0.0, k), lerp(self.enter_from.1, 1.0, k))
        }
    }

    fn next_delay(self, now: f64) -> Option<Duration> {
        if self.sample(now) == Phase::Done {
            return None;
        }
        let exit_end = self.start + self.exit_secs;
        let end = self.start + (self.exit_secs + self.enter_secs);
        let left = if now < exit_end { exit_end - now } else { end - now };
        (left > 0.0).then(|| Duration::from_secs_f64(left.min(0.016)))
    }
}

#[cfg(test)]
fn phase(t: f64, dir: f32) -> Phase {
    Timeline::new(0.0, dir, (0.0, 1.0)).sample(t)
}

pub(in crate::bigpicture) fn direction(
    from: usize,
    to: usize,
    len: usize,
    lb: bool,
    rb: bool,
) -> f32 {
    if len > 1 && from < len && to < len {
        if lb && !rb && (from + len - 1) % len == to {
            return -1.0;
        }
        if rb && !lb && (from + 1) % len == to {
            return 1.0;
        }
    }
    if to < from { -1.0 } else { 1.0 }
}

pub(in crate::bigpicture) fn pointer_or_key(ctx: &Context) -> bool {
    ctx.input(|i| {
        i.pointer.any_down()
            || i.pointer.any_released()
            || i.pointer.delta() != egui::Vec2::ZERO
            // Match the page scroll path, including inertial frames after
            // the wheel event. Observe only: the page still owns the delta.
            || i.smooth_scroll_delta != egui::Vec2::ZERO
            || i.events
                .iter()
                .any(|e| matches!(e, egui::Event::Key { pressed: true, .. })
                    || matches!(e, egui::Event::MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO))
    })
}

#[derive(Clone)]
struct Pending {
    scope: Id,
    // Real hidden-set proof, not a per-frame Arc address or revision alone.
    hidden: Option<Arc<BTreeSet<u32>>>,
    from: u32,
    to: u32,
    view: Rect,
    body: Rect,
    ppp: f32,
    timeline: Timeline,
    sampled_at: f64,
    frame: u64,
    old: Vec<ClippedShape>,
}

pub(in crate::bigpicture) struct BodyPaint {
    key: Id,
    layer: LayerId,
    first: ShapeIdx,
    now: f64,
    frame: u64,
    body: Rect,
    pending: Pending,
    // On a new capture Search must still render the actual outgoing tab.
    capture: bool,
    retain_snapshot: bool,
    // A reversed exit paints the already-authorized outgoing snapshot on
    // this pass only; the next pass must use the live restored target.
    reverse_snapshot: bool,
}

impl BodyPaint {
    /// Taking the temporary state cancels it even on early page returns.
    /// None scope means covered, offscreen, or reduced motion.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::bigpicture) fn begin(
        ui: &Ui,
        key: Id,
        scope: Option<Id>,
        hidden: Option<&Arc<BTreeSet<u32>>>,
        view: Rect,
        body: Rect,
        now: f64,
        current: u32,
        switch: Option<(u32, f32)>,
        interrupted: bool,
    ) -> (Option<Self>, bool) {
        let ctx = ui.ctx();
        let old = ctx
            .data_mut(|d| d.remove_temp::<Option<Pending>>(key))
            .flatten();
        // A pointer release can be based on the preceding translated paint.
        // Snap to the settled layout, but don't activate an unrelated static
        // hit box on that very frame. The rail and controller remain owned
        // by their existing input paths; no second event consumption.
        let frame = ctx.cumulative_frame_nr();
        let ppp = ctx.pixels_per_point();
        let old = old.filter(|p| {
            Some(p.scope) == scope
                && p.hidden.as_deref() == hidden.map(Arc::as_ref)
                && p.to == current
                && p.view == view && p.body == body && p.ppp == ppp
                && frame >= p.frame && frame.saturating_sub(p.frame) <= 1
                && now.is_finite() && now >= p.sampled_at
        });
        // Scope retirement wins before pointer fencing. A modal, account
        // change, reduced motion or reflow cannot inherit another page's
        // one-frame input fence. A genuine release against the previous
        // shifted/old ink still snaps and fences even at the terminal tick.
        let block_pointer = old.is_some() && ctx.input(|i| i.pointer.any_down() || i.pointer.any_released());
        let transition = (|| {
            let scope = scope?;
            if !now.is_finite()
                || !view.is_finite()
                || !body.is_finite()
                || !view.is_positive()
                || !body.is_positive()
                || !ppp.is_finite() || ppp <= 0.0
            {
                return None;
            }
            let make_pending = |to, dir, origin| Pending {
                scope, hidden: hidden.cloned(), from: current, to, view, body, ppp,
                timeline: Timeline::new(now, dir, origin), sampled_at: now, frame, old: Vec::new(),
            };
            let (pending, capture, reverse_snapshot) = if let Some((to, dir)) =
                switch.filter(|(to, dir)| *to != current && dir.is_finite() && dir.abs() == 1.0)
            {
                match old {
                    Some(mut p) => match p.timeline.sample(now) {
                        Phase::Exit(off, alpha) if to == p.from => {
                            // A->B->A while A is still exiting. Reverse from
                            // the visible sample, not the invisible B layout.
                            p.timeline = Timeline::reverse(now, off, alpha);
                            p.from = current;
                            p.to = to;
                            (p, false, true)
                        }
                        Phase::Exit(_, _) => {
                            // A->B->C: A is still exiting; retain its clock
                            // and paint. Only the destination's entry changes.
                            p.to = to;
                            p.timeline.enter_from = (dir * 0.1, 0.0);
                            (p, false, false)
                        }
                        Phase::Enter(off, alpha) => {
                            (make_pending(to, dir, (off, alpha)), true, false)
                        }
                        Phase::Done => (make_pending(to, dir, (0.0, 1.0)), true, false),
                    },
                    None => (make_pending(to, dir, (0.0, 1.0)), true, false),
                }
            } else {
                let p = old?;
                if interrupted || block_pointer || p.timeline.sample(now) == Phase::Done {
                    return None;
                }
                (p, false, false)
            };
            let layer = ui.layer_id();
            let first = ctx.graphics(|g| g.get(layer).map_or(ShapeIdx(0), |l| l.next_idx()));
            Some(Self {
                key,
                layer,
                first,
                now,
                frame,
                body,
                pending,
                capture,
                retain_snapshot: true,
                reverse_snapshot,
            })
        })();
        (transition, block_pointer)
    }

    pub(in crate::bigpicture) fn is_start(&self) -> bool {
        self.capture
    }

    /// Home's body can contain viewer-scoped ink even outside Friends.
    /// Transform the actual live range on the switch pass but never store
    /// or replay its shapes. No provider or widget is rerun for animation.
    pub(in crate::bigpicture) fn forbid_retaining_snapshot(&mut self) {
        self.retain_snapshot = false;
        self.pending.old.clear();
    }

    /// Paint only the range owned by the existing body. Input/actual action
    /// interruptions win, and old texture/callback failure snaps to live ink.
    pub(in crate::bigpicture) fn finish(mut self, ui: &Ui, interrupted: bool) {
        if interrupted {
            return;
        }
        let ctx = ui.ctx();
        let end = ctx.graphics(|g| g.get(self.layer).map_or(self.first, |l| l.next_idx()));
        if self.capture {
            if self.retain_snapshot {
                let snapshot = ctx.graphics(|g| {
                    let list = g.get(self.layer)?;
                    let n = end.0.checked_sub(self.first.0)?;
                    if n > LIMIT {
                        return None;
                    }
                    Some(
                        list.all_entries()
                            .skip(self.first.0)
                            .take(n)
                            .cloned()
                            .collect::<Vec<_>>(),
                    )
                });
                let Some(snapshot) = snapshot else {
                    return;
                };
                if !replayable(ctx, &snapshot) {
                    return;
                }
                self.pending.old = snapshot;
            } else if !ctx.graphics(|g| {
                g.get(self.layer).is_none_or(|list| {
                    list.all_entries()
                        .skip(self.first.0)
                        .take(end.0.saturating_sub(self.first.0))
                        .all(|c| transformable(&c.shape))
                })
            }) {
                return;
            }
            // Retargeting from an in-progress entrance must preserve the
            // current visible offset and alpha on this very switch frame.
            // Home transforms the existing paint without retaining it.
            if let Phase::Exit(off, alpha) = self.pending.timeline.sample(self.now) {
                if off != 0.0 || alpha != 1.0 {
                    ctx.graphics_mut(|g| {
                        let list = g.entry(self.layer);
                        for i in self.first.0..end.0 {
                            list.mutate_shape(ShapeIdx(i), |c| {
                                translate_fade(c, self.body, self.pending.view.width() * off, alpha)
                            });
                        }
                    });
                }
            }
            if self.pending.old.is_empty() {
                // The switch pass has already drawn only its authorized live
                // outgoing range. The next pass has the real selected body;
                // don't feed it through a fake 80 ms exit with no source ink.
                self.pending.timeline = Timeline::live_entry(
                    self.now,
                    self.pending.timeline.enter_from.0,
                );
            }
        } else {
            let supported = ctx.graphics(|g| {
                g.get(self.layer).is_none_or(|list| {
                    list.all_entries()
                        .skip(self.first.0)
                        .take(end.0.saturating_sub(self.first.0))
                        .all(|c| transformable(&c.shape))
                })
            });
            if !supported {
                return;
            }
            let sample = self.pending.timeline.sample(self.now);
            match sample {
                Phase::Exit(off, alpha) | Phase::Enter(off, alpha) if self.reverse_snapshot || matches!(sample, Phase::Exit(..)) => {
                    if self.pending.old.is_empty() || !replayable(ctx, &self.pending.old) {
                        return;
                    }
                    ctx.graphics_mut(|g| {
                        let list = g.entry(self.layer);
                        for i in self.first.0..end.0 {
                            list.mutate_shape(ShapeIdx(i), |c| c.shape = Shape::Noop);
                        }
                        for old in &self.pending.old {
                            let mut paint = old.clone();
                            translate_fade(
                                &mut paint,
                                self.body,
                                self.pending.view.width() * off,
                                alpha,
                            );
                            let i = list.add(paint.clip_rect, Shape::Noop);
                            list.mutate_shape(i, |c| *c = paint);
                        }
                    });
                }
                Phase::Enter(off, alpha) => {
                    self.pending.old.clear();
                    ctx.graphics_mut(|g| {
                        let list = g.entry(self.layer);
                        for i in self.first.0..end.0 {
                            list.mutate_shape(ShapeIdx(i), |c| {
                                translate_fade(c, self.body, self.pending.view.width() * off, alpha)
                            });
                        }
                    });
                }
                Phase::Done => return,
                // The guarded arm consumes every Exit; retain a total match
                // without making an impossible state paint or schedule work.
                Phase::Exit(..) => return,
            }
        }
        self.pending.frame = self.frame;
        self.pending.sampled_at = self.now;
        if let Some(delay) = self.pending.timeline.next_delay(self.now) {
            ctx.data_mut(|d| d.insert_temp(self.key, Some(self.pending)));
            ctx.request_repaint_after(delay);
        }
    }
}

fn transformable(s: &Shape) -> bool {
    match s {
        Shape::Callback(_) => false,
        Shape::Vec(v) => v.iter().all(transformable),
        _ => true,
    }
}

fn replayable(ctx: &Context, shapes: &[ClippedShape]) -> bool {
    let manager = ctx.tex_manager();
    let textures = manager.read();
    let live = |id| matches!(id, TextureId::Managed(_)) && textures.meta(id).is_some();
    fn shape_live(s: &Shape, live: &impl Fn(TextureId) -> bool) -> bool {
        match s {
            Shape::Callback(_) => false,
            Shape::Vec(v) => v.iter().all(|s| shape_live(s, live)),
            Shape::Mesh(m) => live(m.texture_id),
            Shape::Text(_) => live(TextureId::Managed(0)),
            Shape::Rect(r) if r.brush.is_some() => false,
            _ => true,
        }
    }
    shapes.iter().all(|c| shape_live(&c.shape, &live))
}

fn translate_fade(c: &mut ClippedShape, body: Rect, dx: f32, alpha: f32) {
    if alpha <= 0.0 {
        c.shape = Shape::Noop;
        return;
    }
    c.transform(egui::emath::TSTransform::from_translation(vec2(dx, 0.0)));
    c.clip_rect = c.clip_rect.intersect(body);
    egui::epaint::shape_transform::adjust_colors(&mut c.shape, move |color| {
        if *color != egui::Color32::PLACEHOLDER {
            *color = color.gamma_multiply(alpha);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mt14_css_timeline() {
        assert_eq!(phase(0., 1.), Phase::Exit(0., 1.));
        assert_eq!(phase(EXIT, 1.), Phase::Enter(0.1, 0.));
        assert_eq!(phase(EXIT, -1.), Phase::Enter(-0.1, 0.));
        assert_eq!(phase(TOTAL, 1.), Phase::Done);
        assert_eq!(phase(f64::NAN, 1.), Phase::Done);
        assert_eq!(phase(-0.01, 1.), Phase::Done);
        let Phase::Exit(off, alpha) = phase(0.04, 1.) else {
            panic!()
        };
        assert!(off < 0. && off > -0.1 && alpha > 0. && alpha < 1.);
        let Phase::Enter(off, alpha) = phase(0.24, -1.) else {
            panic!()
        };
        assert!(off < 0. && off > -0.1 && alpha > 0. && alpha < 1.);
    }
    // Drive the actual begin/draw/finish handoff with synthetic ink only.
    // The first pass represents a real tab edge, and the next pass the
    // committed current tab. Discard the unsubmitted test texture delta.
    fn motion_frame(
        ctx: &Context, key: Id, scope: Option<Id>, now: f64,
        current: u32, switch: Option<(u32, f32)>, color: egui::Color32,
        events: Vec<egui::Event>,
    ) -> (bool, bool, Option<(Rect, egui::Color32)>) {
        motion_frame_with_retention(ctx, key, scope, now, current, switch, color, events, true)
    }

    fn motion_frame_with_retention(
        ctx: &Context, key: Id, scope: Option<Id>, now: f64,
        current: u32, switch: Option<(u32, f32)>, color: egui::Color32,
        events: Vec<egui::Event>, retain: bool,
    ) -> (bool, bool, Option<(Rect, egui::Color32)>) {
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), egui::vec2(40.0, 40.0));
        let mut active = false;
        let mut blocked = false;
        let mut first = true;
        let mut frame = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(now), events, ..Default::default()
        }, |ui| {
            if !std::mem::take(&mut first) { return; }
            let interrupt = pointer_or_key(ctx);
            let (motion, fence) = BodyPaint::begin(
                ui, key, scope, None, view, view, now, current, switch, interrupt,
            );
            active = motion.is_some();
            blocked = fence;
            ui.painter().rect_filled(ink, 0.0, color);
            if let Some(mut motion) = motion {
                if !retain { motion.forbid_retaining_snapshot(); }
                motion.finish(ui, false);
            }
        });
        let ink = frame.shapes.iter().find_map(|c| match &c.shape {
            Shape::Rect(r) if (r.rect.top() - ink.top()).abs() < 0.01 && (r.rect.width() - ink.width()).abs() < 0.01 => {
                Some((r.rect, r.fill))
            }
            _ => None,
        });
        frame.textures_delta.clear();
        assert!(!first);
        (active, blocked, ink)
    }

    fn assert_sampled_ink(
        ink: Option<(Rect, egui::Color32)>, off: f32, alpha: f32, color: egui::Color32,
    ) {
        let (rect, actual) = ink.expect("one visible synthetic body");
        assert!((rect.left() - (100.0 + 800.0 * off)).abs() < 0.01);
        assert_eq!(actual, color.gamma_multiply(alpha));
    }

    #[test]
    fn mt14_onward_switch_keeps_original_exit_and_restarts_from_live_enter_sample() {
        let ctx = Context::default();
        let key = Id::new("mt14-continuous");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let blue = egui::Color32::BLUE;
        let first = motion_frame(&ctx, key, scope, 0.0, 0, Some((1, 1.0)), red, vec![]);
        assert!(first.0 && !first.1);
        assert_sampled_ink(first.2, 0.0, 1.0, red);

        let onward = motion_frame(&ctx, key, scope, 0.04, 1, Some((2, 1.0)), green, vec![]);
        let Phase::Exit(off, alpha) = phase(0.04, 1.0) else { panic!() };
        assert_sampled_ink(onward.2, off, alpha, red);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!((p.from, p.to, p.timeline.start), (0, 2, 0.0));

        let enter = motion_frame(&ctx, key, scope, 0.12, 2, None, blue, vec![]);
        let Phase::Enter(off, alpha) = phase(0.12, 1.0) else { panic!() };
        assert_sampled_ink(enter.2, off, alpha, blue);
        let reroute = motion_frame(&ctx, key, scope, 0.14, 2, Some((1, -1.0)), blue, vec![]);
        let Phase::Enter(off, alpha) = phase(0.14, 1.0) else { panic!() };
        assert_sampled_ink(reroute.2, off, alpha, blue);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!(p.timeline.sample(0.14), Phase::Exit(off, alpha));
        assert_eq!((p.from, p.to), (2, 1));

        // A delayed low-rate frame will settle by the absolute deadline,
        // rather than advancing a fixed number of frames or resurrecting ink.
        let final_frame = motion_frame(&ctx, key, scope, 0.55, 1, None, green, vec![]);
        assert!(!final_frame.0 && !final_frame.1);
        assert_sampled_ink(final_frame.2, 0.0, 1.0, green);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn mt14_reverse_exit_is_continuous_and_never_restarts_from_transparent() {
        let ctx = Context::default();
        let key = Id::new("mt14-reverse");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        motion_frame(&ctx, key, scope, 0.0, 0, Some((1, 1.0)), red, vec![]);
        let reverse = motion_frame(&ctx, key, scope, 0.04, 1, Some((0, -1.0)), green, vec![]);
        let Phase::Exit(off, alpha) = phase(0.04, 1.0) else { panic!() };
        assert_sampled_ink(reverse.2, off, alpha, red);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!(p.timeline.sample(0.04), Phase::Enter(off, alpha));
        let tick = 0.04 + 1.0 / 120.0;
        let Phase::Enter(next_off, next_alpha) = p.timeline.sample(tick) else { panic!() };
        assert!(next_off > off && next_off <= 0.0 && next_alpha > alpha);
        let restored = motion_frame(&ctx, key, scope, tick, 0, None, red, vec![]);
        assert_sampled_ink(restored.2, next_off, next_alpha, red);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap().old.is_empty()));
        let t = 0.04 + p.timeline.enter_secs + 0.001;
        let final_frame = motion_frame(&ctx, key, scope, t, 0, None, red, vec![]);
        assert!(!final_frame.0);
        assert_sampled_ink(final_frame.2, 0.0, 1.0, red);
    }

    #[test]
    fn mt14_home_live_redirect_never_retains_viewer_ink() {
        let ctx = Context::default();
        let key = Id::new("mt14-home-private");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let run = |now, current, switch, color| {
            let frame = motion_frame_with_retention(
                &ctx, key, scope, now, current, switch, color, vec![], false,
            );
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none_or(|p| p.old.is_empty())));
            frame
        };
        assert_sampled_ink(run(0.0, 0, Some((1, 1.0)), red).2, 0.0, 1.0, red);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.0, 0.1).sample(0.04) else { panic!() };
        assert!(off > 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.04, 1, None, green).2, off, alpha, green);

        // Two reversals at controller speed, during the old exit window.
        // The switch pass reuses the visible offset on fresh outgoing ink,
        // never a replay of the other tab or an all-Noop frame.
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.0, 0.1).sample(0.05) else { panic!() };
        assert_sampled_ink(run(0.05, 1, Some((0, -1.0)), green).2, off, alpha, green);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.05, -0.1).sample(0.06) else { panic!() };
        assert!(off < 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.06, 0, Some((1, 1.0)), red).2, off, alpha, red);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.06, 0.1).sample(0.07) else { panic!() };
        assert!(off > 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.07, 1, None, green).2, off, alpha, green);

        let settled = run(0.4, 1, None, green);
        assert!(!settled.0 && !settled.1);
        assert_sampled_ink(settled.2, 0.0, 1.0, green);
    }

    #[test]
    fn mt14_modal_reduced_or_revoked_scope_discards_old_pointer_fence() {
        for new_scope in [None, Some(Id::new("new-account-or-visit"))] {
            let ctx = Context::default();
            let key = Id::new("mt14-retirement");
            let scope = Some(Id::new("old-owner-visit"));
            motion_frame(&ctx, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
            let click = egui::Event::PointerButton {
                pos: egui::pos2(120.0, 220.0), button: egui::PointerButton::Primary,
                pressed: true, modifiers: egui::Modifiers::NONE,
            };
            let retired = motion_frame(&ctx, key, new_scope, 0.04, 1, None, egui::Color32::GREEN, vec![click]);
            assert!(!retired.0 && !retired.1);
            assert_sampled_ink(retired.2, 0.0, 1.0, egui::Color32::GREEN);
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
            let live = motion_frame(&ctx, key, scope, 0.06, 1, None, egui::Color32::GREEN, vec![]);
            assert!(!live.0 && !live.1);
        }
    }

    #[test]
    fn mt14_terminal_pointer_snap_fences_once_and_does_not_consume_events() {
        let ctx = Context::default();
        let key = Id::new("mt14-terminal-fence");
        let scope = Some(Id::new("owner-visit"));
        motion_frame(&ctx, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
        motion_frame(&ctx, key, scope, 0.39, 1, None, egui::Color32::GREEN, vec![]);
        // The current press is based on the preceding shifted paint even
        // though now is past the deadline. Fence until settled, not forever.
        let event = egui::Event::PointerButton {
            pos: egui::pos2(120.0, 220.0), button: egui::PointerButton::Primary,
            pressed: true, modifiers: egui::Modifiers::NONE,
        };
        let terminal = motion_frame(&ctx, key, scope, 0.41, 1, None, egui::Color32::GREEN, vec![event]);
        assert!(!terminal.0 && terminal.1);
        assert_sampled_ink(terminal.2, 0.0, 1.0, egui::Color32::GREEN);
        assert!(ctx.input(|i| i.pointer.any_down()));
        let next = motion_frame(&ctx, key, scope, 0.42, 1, None, egui::Color32::GREEN, vec![]);
        assert!(!next.0 && !next.1);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn mt14_exit_interruption_never_consumes_the_current_key_edge() {
        let ctx = Context::default();
        let key = Id::new("mt14-key-edge");
        let scope = Some(Id::new("owner-visit"));
        motion_frame(&ctx, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
        let key_event = egui::Event::Key {
            key: egui::Key::F2, physical_key: Some(egui::Key::F2),
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let stopped = motion_frame(&ctx, key, scope, 0.04, 1, None, egui::Color32::GREEN, vec![key_event]);
        assert!(!stopped.0 && !stopped.1);
        assert_sampled_ink(stopped.2, 0.0, 1.0, egui::Color32::GREEN);
        assert!(ctx.input(|i| i.key_pressed(egui::Key::F2)));
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn mt14_repaint_deadline_is_absolute_under_120hz_and_low_rate_sampling() {
        let clock = Timeline::new(1.0, 1.0, (0.0, 1.0));
        for hz in [12.0, 120.0] {
            let mut n = 0;
            loop {
                let now = 1.0 + f64::from(n) / hz;
                let Some(delay) = clock.next_delay(now) else {
                    assert!(now >= 1.0 + EXIT + ENTER - 1e-12);
                    break;
                };
                assert!(delay.as_secs_f64() <= 0.016 && now <= 1.0 + EXIT + ENTER);
                n += 1;
                assert!(n <= 50);
            }
        }
        assert!(clock.next_delay(1.0 + TOTAL).is_none());
        assert!(clock.next_delay(1.0 + TOTAL + 1e-9).is_none());
        assert!(clock.next_delay(f64::NAN).is_none());
        assert!(clock.next_delay(0.99).is_none());
    }

    #[test]
    fn mt14_wrapping_and_pointer() {
        assert_eq!(direction(4, 0, 5, false, true), 1.);
        assert_eq!(direction(0, 4, 5, true, false), -1.);
        assert_eq!(direction(4, 0, 5, false, false), -1.);
        assert_eq!(direction(0, 4, 5, false, false), 1.);
    }
    #[test]
    fn mt14_wheel_drops_the_pending_paint_without_consuming_scroll() {
        let ctx = Context::default();
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let key = Id::new("mt14-wheel-test");
        for (index, time) in [1.0, 1.04, 1.07].into_iter().enumerate() {
            let mut raw = egui::RawInput { screen_rect: Some(view), time: Some(time), ..Default::default() };
            if index == 1 {
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -36.0),
                    phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut first = true;
            let mut frame = ctx.run_ui(raw, |ui| {
                if !std::mem::take(&mut first) { return; }
                let delta = ctx.input(|i| i.smooth_scroll_delta);
                let interrupted = pointer_or_key(&ctx);
                if index == 1 {
                    assert!(interrupted && delta.y < 0.0);
                    assert_eq!(ctx.input(|i| i.smooth_scroll_delta), delta);
                    assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_some()));
                }
                let (paint, blocked) = BodyPaint::begin(
                    ui, key, Some(Id::new("mt14-scope")), None, view, view, time,
                    u32::from(index != 0), (index == 0).then_some((1, 1.0)), interrupted,
                );
                assert!(!blocked);
                assert_eq!(paint.is_some(), index == 0);
                ui.painter().rect_filled(view, 0.0, egui::Color32::WHITE);
                if let Some(paint) = paint { paint.finish(ui, interrupted); }
            });
            frame.textures_delta.clear();
            assert!(!first);
        }
    }
    #[test]
    fn mt14_fixed_clip_and_alpha() {
        let body = Rect::from_min_max(egui::pos2(0., 40.), egui::pos2(100., 100.));
        let mut c = ClippedShape::new(
            body,
            Shape::rect_filled(body, egui::CornerRadius::ZERO, egui::Color32::WHITE),
        );
        translate_fade(&mut c, body, 10., 0.5);
        assert_eq!(
            c.clip_rect,
            Rect::from_min_max(egui::pos2(10., 40.), egui::pos2(100., 100.))
        );
        let Shape::Rect(r) = &c.shape else { panic!() };
        assert_eq!(r.rect.left(), 10.);
        assert!(r.fill.a() > 0 && r.fill.a() < 255);
        translate_fade(&mut c, body, 0., 0.);
        assert!(matches!(c.shape, Shape::Noop));
    }
}
