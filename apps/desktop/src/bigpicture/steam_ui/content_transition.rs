//! MT-14: paint-only horizontal tab motion. Capture outgoing ink only on
//! a real switch; never rerun widgets, providers or input handling.
use egui::epaint::{ClippedShape, TextureId};
use egui::layers::{LayerId, ShapeIdx};
use egui::{Context, Id, Rect, Shape, Ui, vec2};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const EXIT: f64 = 0.080;
const ENTER: f64 = 0.320;
const TOTAL: f64 = EXIT + ENTER;
const LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Exit(f32, f32),
    Enter(f32, f32),
    Done,
}

// Invert CSS bezier x(t); both curves have y1=0, y2=1.
fn curve(t: f32, x1: f32, x2: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..18 {
        let u = (lo + hi) * 0.5;
        let v = 1.0 - u;
        if 3.0 * v * v * u * x1 + 3.0 * v * u * u * x2 + u * u * u < t {
            lo = u;
        } else {
            hi = u;
        }
    }
    let u = (lo + hi) * 0.5;
    u * u * (3.0 - 2.0 * u)
}

fn phase(t: f64, dir: f32) -> Phase {
    if !t.is_finite() || t < 0.0 || t >= TOTAL {
        Phase::Done
    } else if t < EXIT {
        let k = curve((t / EXIT) as f32, 0.6, 1.0);
        Phase::Exit(-dir * 0.1 * k, 1.0 - k)
    } else {
        let k = curve(((t - EXIT) / ENTER) as f32, 0.0, 0.1);
        Phase::Enter(dir * 0.1 * (1.0 - k), k)
    }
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
    to: u32,
    view: Rect,
    ppp: f32,
    start: f64,
    frame: u64,
    dir: f32,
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
    start: bool,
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
        let block_pointer = old.as_ref().is_some_and(|p| {
            p.to == current && frame >= p.frame && frame.saturating_sub(p.frame) <= 1
        }) && ctx.input(|i| i.pointer.any_down() || i.pointer.any_released());
        let transition = (|| {
            let scope = scope?;
            if !now.is_finite()
                || !view.is_finite()
                || !body.is_finite()
                || !view.is_positive()
                || !body.is_positive()
            {
                return None;
            }
            let ppp = ctx.pixels_per_point();
            let (pending, start) = if let Some((to, dir)) = switch.filter(|(to, _)| *to != current)
            {
                (
                    Pending {
                        scope,
                        hidden: hidden.cloned(),
                        to,
                        view,
                        ppp,
                        start: now,
                        frame,
                        dir,
                        old: Vec::new(),
                    },
                    true,
                )
            } else {
                let p = old?;
                if interrupted
                    || p.scope != scope
                    || p.hidden.as_deref() != hidden.map(Arc::as_ref)
                    || p.to != current
                    || p.view != view
                    || p.ppp != ppp
                    || frame < p.frame
                    || frame.saturating_sub(p.frame) > 1
                    || phase(now - p.start, p.dir) == Phase::Done
                {
                    return None;
                }
                (p, false)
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
                start,
            })
        })();
        (transition, block_pointer)
    }

    pub(in crate::bigpicture) fn is_start(&self) -> bool {
        self.start
    }

    /// Paint only the range owned by the existing body. Input/actual action
    /// interruptions win, and old texture/callback failure snaps to live ink.
    pub(in crate::bigpicture) fn finish(mut self, ui: &Ui, interrupted: bool) {
        if interrupted {
            return;
        }
        let ctx = ui.ctx();
        let end = ctx.graphics(|g| g.get(self.layer).map_or(self.first, |l| l.next_idx()));
        if self.start {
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
            match phase(self.now - self.pending.start, self.pending.dir) {
                Phase::Exit(off, alpha) => {
                    if !replayable(ctx, &self.pending.old) {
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
            }
        }
        self.pending.frame = self.frame;
        let elapsed = self.now - self.pending.start;
        let left = if elapsed < EXIT {
            EXIT - elapsed
        } else {
            TOTAL - elapsed
        };
        if left > 0.0 {
            ctx.data_mut(|d| d.insert_temp(self.key, Some(self.pending)));
            ctx.request_repaint_after(Duration::from_secs_f64(left.min(0.016)));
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
