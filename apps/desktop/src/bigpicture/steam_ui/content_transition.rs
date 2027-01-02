//! MT-14: paint-only horizontal tab motion. Capture outgoing ink only on
//! a real switch; never rerun widgets, providers or input handling.
use egui::epaint::{ClippedShape, TextureId};
use egui::layers::{LayerId, ShapeIdx};
use egui::{Context, Id, Rect, Shape, Ui, vec2};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const EXIT: f64 = 0.080;
const ENTER: f64 = 0.320;
// Official SteamGameMode ContentTransition enter/exit start geometry.
const EXIT_TRAVEL: f32 = 0.10;
const ENTER_TRAVEL: f32 = 0.40;
#[cfg(test)]
const TOTAL: f64 = EXIT + ENTER;
const LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Exit(f32, f32),
    Enter(f32, f32),
    Done,
}

use super::super::ui_motion::{css_tab_transition, lerp, tab_motion_adjacent_pass, tab_motion_contact_fence};

/// Identity of the existing native resume/input monitor, not a new clock or
/// route. A window can resume with no intervening paint and a still-valid
/// page id; old translated ink and pointer fences must not cross that edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::bigpicture) struct TabMotionBoundary {
    wake: u64,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    input: Option<crate::odin_resume::InputStamp>,
}

pub(in crate::bigpicture) fn tab_motion_boundary(ctx: &egui::Context) -> (TabMotionBoundary, bool) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wake = crate::odin_resume::recovery::global_wake_epoch();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let wake = 0;
    tab_motion_boundary_at(ctx, wake)
}

fn tab_motion_boundary_at(ctx: &egui::Context, wake: u64) -> (TabMotionBoundary, bool) {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(egui::Id::NULL));
        let stamp = input.as_ref().map(crate::odin_resume::Input::stamp);
        // The read-only stamp already belongs to the native input owner.
        // Never keep a motion source while that owner is preparing/retired.
        let blocked = input.as_ref().zip(stamp)
            .is_some_and(|(input, stamp)| !input.accepts(stamp));
        (TabMotionBoundary { wake, input: stamp }, blocked)
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    { let _ = ctx; (TabMotionBoundary { wake }, false) }
}

#[cfg(test)]
#[test]
fn w52_tab_boundary_keeps_real_input_epochs_across_sleep() {
    use crate::odin_resume::{Action, Input};

    let ctx = egui::Context::default();
    let (input, notify) = Input::test_pair();
    ctx.data_mut(|data| data.insert_temp(egui::Id::NULL, input));

    let (before, blocked) = tab_motion_boundary_at(&ctx, 1);
    assert!(!blocked);
    notify(Action::PrepareForSleep);
    let (sleeping, blocked) = tab_motion_boundary_at(&ctx, 1);
    assert!(blocked);
    assert_ne!(sleeping, before);
    notify(Action::Resume);
    let (resumed, blocked) = tab_motion_boundary_at(&ctx, 1);
    assert!(!blocked);
    assert_ne!(resumed, before);
    assert_ne!(resumed, sleeping);
    assert_ne!(tab_motion_boundary_at(&ctx, 2).0, resumed);
}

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
            exit_to: -dir * EXIT_TRAVEL,
            enter_from: (dir * ENTER_TRAVEL, 0.0),
        }
    }

    // When policy forbids an outgoing snapshot (Home), exiting would only
    // erase the actual incoming page. Keep the existing short, opaque
    // live entrance instead of revealing the full 40% from a retained frame.
    fn live_entry(start: f64, off: f32) -> Self {
        Self {
            start,
            exit_secs: 0.0,
            enter_secs: ENTER,
            exit_from: (0.0, 1.0),
            exit_to: 0.0,
            enter_from: (off.clamp(-EXIT_TRAVEL, EXIT_TRAVEL), 1.0),
        }
    }

    fn reverse(start: f64, off: f32, alpha: f32) -> Self {
        // Return only over the distance already travelled. Keep a t=0
        // sample even for an instantaneous A->B->A on the first frame.
        let distance = (off.abs() / EXIT_TRAVEL).max(1.0 - alpha).clamp(0.0, 1.0);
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
        let exit_end = self.start + self.exit_secs;
        if !elapsed.is_finite() || elapsed < 0.0 || now >= self.start + (self.exit_secs + self.enter_secs) {
            Phase::Done
        } else if now < exit_end {
            let k = css_tab_transition((elapsed / self.exit_secs) as f32, false);
            Phase::Exit(lerp(self.exit_from.0, self.exit_to, k), lerp(self.exit_from.1, 0.0, k))
        } else {
            // Use the same absolute boundary that admitted this segment;
            // subtracting the durations in reverse can miss the exact zero.
            let k = css_tab_transition(((now - exit_end) / self.enter_secs) as f32, true);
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

#[derive(Clone, PartialEq)]
struct PaintDomain {
    scope: Id,
    // Real hidden-set proof, not a per-frame Arc address or revision alone.
    hidden: Option<Arc<BTreeSet<u32>>>,
    view: Rect,
    body: Rect,
    clip: Rect,
    ppp: f32,
    // Accessibility text scaling can change without changing pane geometry
    // or the native pixel ratio. Do not retain glyphs across that boundary.
    text_pct: u8,
    viewport: egui::ViewportId,
    layer: LayerId,
    boundary: TabMotionBoundary,
}

#[derive(Clone)]
struct Pending {
    domain: PaintDomain,
    from: u32,
    to: u32,
    timeline: Timeline,
    sampled_at: f64,
    frame: u64,
    pass: u64,
    // A newly captured range in a discarded pass is not presented ink.
    snapshot_frame: Option<u64>,
    old: Vec<ClippedShape>,
}

// A pointer snap removes the transition. Keep only the compact authorization
// fence for the rest of this logical frame, not the captured body. A repeated
// paint cannot grant the old down/release a different settled hit.
#[derive(Clone)]
struct PointerFence {
    domain: PaintDomain,
    frame: u64,
    current: u32,
    // The same logical frame may paint again after the rail has committed
    // this exact tab. That paint did not acquire a fresh pointer edge.
    selected: Option<u32>,
}

// A down on translated ink never owns a later release on stationary
// content. Carry only the input fence across adjacent paints of the same
// logical visit; never retain any shapes or consume the pointer event.
#[derive(Clone)]
struct RetiredContact {
    domain: PaintDomain,
    frame: u64,
    current: u32,
}

// Selection may commit during a pass that never reaches the display. Keep
// only its logical owner, never another snapshot or an input event. If the
// next pass has no valid presented source, it must not capture that
// intermediate selection as a new outgoing image.
#[derive(Clone)]
struct UnpresentedSelection {
    domain: PaintDomain,
    frame: u64,
    pass: u64,
    to: u32,
}

fn contact_domain(a: &PaintDomain, b: &PaintDomain) -> bool {
    a.scope == b.scope && a.hidden == b.hidden && a.viewport == b.viewport
        && a.boundary == b.boundary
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
        let (boundary, blocked) = tab_motion_boundary(ui.ctx());
        Self::begin_at_boundary(
            ui, key, scope, hidden, view, body, now, current, switch, interrupted,
            boundary, blocked,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_at_boundary(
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
        boundary: TabMotionBoundary,
        boundary_blocked: bool,
    ) -> (Option<Self>, bool) {
        let ctx = ui.ctx();
        let (old, fence, contact, selection) = ctx.data_mut(|d| (
            d.remove_temp::<Option<Pending>>(key).flatten(),
            d.remove_temp::<Option<PointerFence>>(key).flatten(),
            d.remove_temp::<Option<RetiredContact>>(key).flatten(),
            d.remove_temp::<Option<UnpresentedSelection>>(key).flatten(),
        ));
        let frame = ctx.cumulative_frame_nr();
        let pass = ctx.cumulative_pass_nr();
        let ppp = ctx.pixels_per_point();
        let layer = ui.layer_id();
        let clip = visible_body_clip(ui, body);
        let domain = scope.filter(|_| {
            !boundary_blocked && now.is_finite() && view.is_finite() && body.is_finite()
                && clip.is_positive()
                && view.is_positive() && body.is_positive() && ppp.is_finite() && ppp > 0.0
        }).map(|scope| PaintDomain {
            scope, hidden: hidden.cloned(), view, body, clip, ppp,
            text_pct: super::settings_paint::native_text_scale_pct(ctx),
            viewport: ctx.viewport_id(), layer, boundary,
        });
        let adjacent = |p: &Pending| {
            p.to == current && tab_motion_adjacent_pass(p.frame, p.pass, frame, pass)
                && now >= p.sampled_at
                && (p.old.is_empty() || p.snapshot_frame != Some(frame))
        };
        // Reflow invalidates a shape snapshot, not the fact that the last
        // presented moving pixels belonged to this same input owner.
        // A new contact at that boundary must still not activate the new
        // stationary geometry. Different visits/hidden sets retire both.
        let was_moving = old.as_ref().is_some_and(|p| adjacent(p)
            && domain.as_ref().is_some_and(|d| contact_domain(d, &p.domain)));
        // If geometry changes while the last presented pass was still showing the
        // predecessor's exit, the logical current tab has supplied no visible
        // source ink. A simultaneous redirect must snap to its new destination,
        // not capture that unpresented intermediate page for another 80 ms.
        let (old, lost_exit_source) = match old {
            Some(p) if adjacent(&p) && Some(&p.domain) == domain.as_ref() => (Some(p), false),
            Some(p) => (None, was_moving && matches!(p.timeline.sample(p.sampled_at), Phase::Exit(..))),
            None => (None, false),
        };
        let switch = switch.filter(|(to, dir)| *to != current && dir.is_finite() && dir.abs() == 1.0);
        let unpresented = old.is_none() && selection.is_some_and(|p| {
            p.frame == frame && p.pass < pass && p.to == current
                && domain.as_ref().is_some_and(|d| contact_domain(d, &p.domain))
        });
        if let Some(domain) = domain.as_ref()
            && (switch.is_some() || unpresented)
        {
            // This is a same-frame receipt only. Carry across another
            // discarded paint, but a new visit/epoch or frame retires it.
            ctx.data_mut(|d| d.insert_temp(key, Some(UnpresentedSelection {
                domain: domain.clone(), frame, pass,
                to: switch.map_or(current, |(to, _)| to),
            })));
        }
        // Scope retirement wins before pointer fencing. Modal, account,
        // viewport, native wake, reduced motion and reflow are independent
        // boundaries. A real pointer addressed to earlier translated ink
        // fences every pass of this frame, including the terminal tick.
        let inherited_fence = fence.is_some_and(|f| {
            f.frame == frame && (f.current == current || f.selected == Some(current))
                && Some(&f.domain) == domain.as_ref()
        });
        let (down, pressed, released) = ctx.input(|i| (
            i.pointer.any_down(), i.pointer.any_pressed(), i.pointer.any_released()));
        let retired = contact.filter(|c| {
            frame >= c.frame && frame.saturating_sub(c.frame) <= 1
                && c.current == current
                && domain.as_ref().is_some_and(|d| contact_domain(d, &c.domain))
                && (!pressed || c.frame == frame)
        });
        let (block_pointer, carry_contact) = tab_motion_contact_fence(
            inherited_fence, was_moving, retired.is_some(), down, pressed, released);
        if carry_contact && let Some(domain) = domain.as_ref() {
            // A real tab switch changes the current logical destination on
            // the next pass. Preserve the fence only for that known owner.
            let next = switch.map_or(current, |(to, _)| to);
            ctx.data_mut(|d| d.insert_temp(key, Some(RetiredContact {
                domain: domain.clone(), frame, current: next,
            })));
        }
        if block_pointer && let Some(domain) = domain.as_ref() {
            ctx.data_mut(|d| d.insert_temp(key, Some(PointerFence {
                domain: domain.clone(), frame, current, selected: switch.map(|(to, _)| to),
            })));
        }
        let transition = (|| {
            let domain = domain?;
            if lost_exit_source || unpresented { return None; }
            let make_pending = |to, dir, origin| Pending {
                domain: domain.clone(), from: current, to,
                timeline: Timeline::new(now, dir, origin), sampled_at: now, frame, pass,
                snapshot_frame: None, old: Vec::new(),
            };
            let (pending, capture, reverse_snapshot) = if let Some((to, dir)) = switch {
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
                            p.timeline.enter_from = (dir * ENTER_TRAVEL, 0.0);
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
        self.pending.snapshot_frame = None;
    }

    /// Paint only the range owned by the existing body. Input/actual action
    /// interruptions win, and old texture/callback failure snaps to live ink.
    pub(in crate::bigpicture) fn finish(self, ui: &Ui, interrupted: bool) {
        let (boundary, blocked) = tab_motion_boundary(ui.ctx());
        self.finish_at_boundary(ui, interrupted, boundary, blocked);
    }

    fn finish_at_boundary(mut self, ui: &Ui, interrupted: bool,
        boundary: TabMotionBoundary, boundary_blocked: bool,
    ) {
        // A native monitor update during the existing widget paint retires
        // the source before any old shapes or altered geometry can be used.
        let ctx = ui.ctx();
        if interrupted || boundary_blocked || boundary != self.pending.domain.boundary
            || ctx.will_discard() || ctx.pixels_per_point() != self.pending.domain.ppp
            || visible_body_clip(ui, self.body) != self.pending.domain.clip
            || super::settings_paint::native_text_scale_pct(ctx) != self.pending.domain.text_pct
        {
            return;
        }
        let end = ctx.graphics(|g| g.get(self.layer).map_or(self.first, |l| l.next_idx()));
        let clip = self.pending.domain.clip;
        let has_live_ink = ctx.graphics(|g| {
            g.get(self.layer).is_some_and(|list| {
                list.all_entries()
                    .skip(self.first.0)
                    .take(end.0.saturating_sub(self.first.0))
                    .any(|c| visible_shape_ink(&c.shape, c.clip_rect.intersect(clip)))
            })
        });
        // A mounted body can emit no ink (hidden, clipped or deferred).
        // Do not replay an old layer or schedule its tail on such a pass,
        // even if the previous tab still has a valid snapshot and clock.
        if !has_live_ink {
            return;
        }
        if self.capture {
            let outgoing = self.pending.timeline.sample(self.now);
            // A redirect can land exactly on the clear boundary of the
            // previous entrance. There is then no visible ink to exit again.
            // Keep the switch pass faithful, but do not spend the next 80 ms
            // hiding live content behind a retained, fully transparent body.
            let visible_source = !matches!(outgoing, Phase::Exit(_, alpha) if alpha <= 0.0);
            if self.retain_snapshot && visible_source {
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
                self.pending.snapshot_frame = (!snapshot.is_empty()).then_some(self.frame);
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
            if let Phase::Exit(off, alpha) = outgoing {
                if off != 0.0 || alpha != 1.0 {
                    ctx.graphics_mut(|g| {
                        let list = g.entry(self.layer);
                        for i in self.first.0..end.0 {
                            list.mutate_shape(ShapeIdx(i), |c| {
                                translate_fade(c, clip, self.pending.domain.view.width() * off, alpha)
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
                                clip,
                                self.pending.domain.view.width() * off,
                                alpha,
                            );
                            let i = list.add(paint.clip_rect, Shape::Noop);
                            list.mutate_shape(i, |c| *c = paint);
                        }
                    });
                    if self.reverse_snapshot {
                        // Only this reversal pass uses the captured image.
                        // Drop its payload now even if a modal owns the next
                        // frame and the live body never calls begin.
                        self.pending.old = Vec::new();
                        self.pending.snapshot_frame = None;
                    }
                }
                Phase::Enter(off, alpha) => {
                    self.pending.old = Vec::new();
                    self.pending.snapshot_frame = None;
                    ctx.graphics_mut(|g| {
                        let list = g.entry(self.layer);
                        for i in self.first.0..end.0 {
                            list.mutate_shape(ShapeIdx(i), |c| {
                                translate_fade(c, clip, self.pending.domain.view.width() * off, alpha)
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
        self.pending.pass = ctx.cumulative_pass_nr();
        self.pending.sampled_at = self.now;
        if let Some(delay) = self.pending.timeline.next_delay(self.now) {
            ctx.data_mut(|d| d.insert_temp(self.key, Some(self.pending)));
            ctx.request_repaint_after(delay);
        }
    }
}

fn visible_body_clip(ui: &Ui, body: Rect) -> Rect {
    let clip = body.intersect(ui.clip_rect());
    if ui.is_visible() && clip.is_finite() && clip.is_positive() {
        clip
    } else {
        Rect::NOTHING
    }
}

// Clip existence alone is not a paint witness. A virtualized child may
// register a shape far outside that clip, or submit an empty/transparent
// layer. Do not retain an outgoing snapshot or its wake on these passes.
fn visible_shape_ink(shape: &Shape, clip: Rect) -> bool {
    if !clip.is_finite() || !clip.is_positive() { return false; }
    match shape {
        Shape::Vec(items) => items.iter().any(|item| visible_shape_ink(item, clip)),
        Shape::Mesh(mesh) if mesh.vertices.iter().all(|v| v.color == egui::Color32::TRANSPARENT) => false,
        _ => {
            let ink = shape.visual_bounding_rect().intersect(clip);
            ink.is_finite() && ink.is_positive()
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

// Both axes need a usable destination span. UVs are allowed to flip, extend
// outside [0,1] (e.g. clamped fade ramps), or sample a constant coordinate.
// Just keep the finite mapping and original texture identifier unchanged.
fn brush_mapping_is_valid(rect: Rect, uv: Rect) -> bool {
    rect.is_finite()
        && rect.is_positive()
        && rect.size().is_finite()
        && uv.is_finite()
        && uv.size().is_finite()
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
            Shape::Rect(r) => r.brush.as_ref().is_none_or(|brush| {
                brush_mapping_is_valid(r.rect, brush.uv) && live(brush.fill_texture_id)
            }),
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
    use crate::test_textures::FrameTextures;
    #[test]
    fn m57e_retarget_release_follows_only_the_committed_tab_through_repass() {
        for (replacement, same_visit, fenced) in [(1, true, true), (2, true, true),
                                                   (3, true, false), (2, false, false)] {
            let ctx = Context::default();
            ctx.options_mut(|options| options.max_passes = std::num::NonZeroUsize::new(2).unwrap());
            let mut textures = FrameTextures::default();
            let key = Id::new("m57e-retarget-release");
            let visit = Id::new("m57e-owner");
            let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
            let ink = Rect::from_min_size(egui::pos2(200.0, 220.0), vec2(48.0, 42.0));
            let mut paint = |time, events, f: &mut dyn FnMut(&mut Ui)| {
                let mut output = ctx.run_ui(egui::RawInput {
                    time: Some(time), screen_rect: Some(view), events, ..Default::default()
                }, |ui| f(ui));
                textures.finish(&mut output);
                output
            };
            paint(1.0, vec![], &mut |ui| {
                let (motion, _) = BodyPaint::begin(ui, key, Some(visit), None,
                    view, view, 1.0, 0, Some((1, 1.0)), false);
                ui.painter().rect_filled(ink, 0.0, egui::Color32::RED);
                if let Some(motion) = motion { motion.finish(ui, false); }
            });
            let tap = |pressed| egui::Event::PointerButton {
                pos: ink.center(), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE,
            };
            let mut result = Vec::new();
            let output = paint(1.12, vec![tap(true), tap(false)], &mut |ui| {
                let first = result.is_empty();
                let current = if first { 1 } else { replacement };
                let scope = Some(if first || same_visit { visit } else { Id::new("m57e-other-visit") });
                let released = ui.input(|i| i.pointer.any_released());
                let (motion, block) = BodyPaint::begin(ui, key, scope, None,
                    view, view, 1.12, current, first.then_some((2, 1.0)), true);
                result.push((motion.is_some(), block, released));
                ui.painter().rect_filled(ink, 0.0,
                    if first { egui::Color32::GREEN } else { egui::Color32::BLUE });
                if let Some(motion) = motion { motion.finish(ui, false); }
                if first { ui.ctx().request_discard("commit selection before replacement pass"); }
            });
            assert_eq!(result, [(true, true, true), (false, fenced, false)],
                "replacement tab {replacement}, same visit {same_visit}");
            let ink = output.shapes.iter().find_map(|c| match &c.shape {
                Shape::Rect(r) if r.rect == ink => Some(r.fill),
                _ => None,
            });
            assert_eq!(ink, Some(egui::Color32::BLUE));
            assert!(ctx.data(|data| data.get_temp::<Option<Pending>>(key).flatten().is_none()));

            let mut blocked = false;
            paint(1.14, vec![tap(true), tap(false)], &mut |ui| {
                blocked = BodyPaint::begin(ui, key, Some(visit), None,
                    view, view, 1.14, replacement, None, true).1;
            });
            assert!(!blocked, "the retired pass must not block a fresh next-frame tap");
        }
    }


    #[test]
    fn m48j_tab_reverse_releases_snapshot_after_its_last_paint() {
        let ctx = Context::default();
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(1).unwrap());
        let mut textures = FrameTextures::default();
        let key = Id::unique("m48j-textured-reverse");
        let scope = Some(Id::unique("m48j-owner"));
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let card = Rect::from_min_size(egui::pos2(280.0, 180.0), vec2(80.0, 48.0));
        let cover = |name, size, color| {
            ctx.load_texture(name, egui::ColorImage::filled(size, color), egui::TextureOptions::NEAREST)
        };
        let mut old_a = Some(cover("m48j-old-a", [32, 16], egui::Color32::RED));
        let b = cover("m48j-b", [32, 16], egui::Color32::GREEN);
        let old_id = old_a.as_ref().unwrap().id();
        let mut fresh_a = None;
        let mut peak_retained_mesh_bytes = 0;
        let mut peak_resident_cover_bytes = 0;
        let mut after_reverse = Vec::new();

        // Switch, sample the textured exit, reverse, cover the body entirely,
        // then return to a replacement cover at a new native pixel ratio.
        for (step, (time, current, switch, expected_motion)) in [
            (1.00, 0, Some((1, 1.0)), true),
            (1.02, 1, None, true),
            (1.04, 1, Some((0, -1.0)), true),
            (1.05, 0, None, false),
            (1.06, 0, None, false),
            (1.10, 0, Some((1, 1.0)), true),
            (1.15, 1, None, true),
            (1.52, 1, None, false),
        ].into_iter().enumerate() {
            if step == 3 {
                drop(old_a.take());
            }
            if step == 4 {
                fresh_a = Some(cover("m48j-fresh-a", [48, 16], egui::Color32::BLUE));
            }
            let ppp = if step < 4 { 1.0 } else { 1.5 };
            let mut input = egui::RawInput {
                screen_rect: Some(view), time: Some(time), ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let fresh_id = fresh_a.as_ref().map(egui::TextureHandle::id);
            let known = [Some(old_id), Some(b.id()), fresh_id];
            let expected = match step {
                0..=2 => Some(old_id),
                3 => None,
                4..=6 => fresh_id,
                _ => Some(b.id()),
            };

            let mut output = ctx.run_ui(input, |ui| {
                assert_eq!(ui.ctx().pixels_per_point(), ppp);
                if step == 3 {
                    // A modal can own the whole frame, so the body is not
                    // even mounted to clear its previous temporary state.
                    ui.painter().rect_filled(card, 0.0, egui::Color32::GRAY);
                    return;
                }
                let (motion, blocked) =
                    BodyPaint::begin(ui, key, scope, None, view, view, time, current, switch, false);
                assert_eq!((motion.is_some(), blocked), (expected_motion, false));
                let textured_id = match step {
                    0 => old_id, 1 | 2 | 6 | 7 => b.id(), _ => fresh_id.unwrap(),
                };
                let mut mesh = egui::epaint::Mesh::with_texture(textured_id);
                mesh.add_rect_with_uv(card, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE);
                ui.painter().add(Shape::mesh(mesh));
                if let Some(motion) = motion { motion.finish(ui, false); }
            });
            textures.with_frame(&mut output, |frame, out| {
                let mut actually_painted = BTreeSet::new();
                for p in ctx.tessellate(out.shapes.clone(), out.pixels_per_point) {
                    if let egui::epaint::Primitive::Mesh(mesh) = p.primitive
                        && known.contains(&Some(mesh.texture_id))
                    {
                        assert!(mesh.is_valid() && !mesh.indices.is_empty());
                        assert!(frame.image(mesh.texture_id).is_some(), "draw used a freed cover");
                        actually_painted.insert(mesh.texture_id);
                    }
                }
                assert_eq!(actually_painted, expected.into_iter().collect(), "frame {step}");
                let bytes: usize = known.into_iter().flatten().filter_map(|id| frame.image(id))
                    .map(|image| image.pixels.len() * std::mem::size_of::<egui::Color32>())
                    .sum();
                peak_resident_cover_bytes = peak_resident_cover_bytes.max(bytes);
            });
            if step >= 3 { assert!(textures.image(old_id).is_none()); }
            let (count, capacity, mesh_bytes) = ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<Option<Pending>>(key).as_ref().map_or((0, 0, 0), |p| {
                    let bytes = p.old.iter().map(|c| match &c.shape {
                        Shape::Mesh(m) => m.vertices.len() * std::mem::size_of::<egui::epaint::Vertex>()
                            + m.indices.len() * std::mem::size_of::<u32>(),
                        _ => panic!("the saved body must contain only the synthetic cover mesh"),
                    }).sum();
                    (p.old.len(), p.old.capacity(), bytes)
                })
            });
            peak_retained_mesh_bytes = peak_retained_mesh_bytes.max(mesh_bytes);
            if step == 2 || step == 3 {
                after_reverse.push((count, capacity, mesh_bytes));
            } else {
                assert_eq!(count, usize::from(matches!(step, 0 | 1 | 5 | 6)), "frame {step}");
            }
        }
        let mesh_bytes = 4 * std::mem::size_of::<egui::epaint::Vertex>() + 6 * std::mem::size_of::<u32>();
        assert_eq!(peak_retained_mesh_bytes, mesh_bytes);
        assert_eq!(peak_resident_cover_bytes, (32 + 48) * 16 * std::mem::size_of::<egui::Color32>());

        eprintln!("peak saved mesh payload={peak_retained_mesh_bytes} B; peak resident cover RGBA={peak_resident_cover_bytes} B; saved after reverse and omitted body={after_reverse:?}");
        assert_eq!(after_reverse, [(0, 0, 0), (0, 0, 0)], "the single reversal paint spent the snapshot");
    }

    #[test]
    fn m42b_three_page_return_after_scale_or_reduced_motion_uses_live_mesh_and_fresh_click() {
        for reduced in [false, true] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(1).unwrap());
            let mut textures = FrameTextures::default();
            let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
            let key = Id::unique("m42b-three-tabs");
            let scope = Id::unique("one-search-visit");
            let covers = [egui::Color32::RED, egui::Color32::GREEN, egui::Color32::BLUE]
                .map(|c| ctx.load_texture("m42b-cover", egui::ColorImage::filled([2, 2], c),
                                          egui::TextureOptions::NEAREST));
            let mut clicks = Vec::new();
            let pos = egui::pos2(250.0, 230.0);
            let edge = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            // Real Search paints the old tab only for is_start(); redirects or a snap
            // instead draw the selected tab immediately. Its row input is disabled
            // on a switch or a BodyPaint fence, while the rail commits the tab once.
            for (i, (time, current, switch, events, expected)) in [
                (1.000, 0, None, vec![], 0),
                (1.010, 0, Some((1, 1.0)), vec![], 0),
                (1.030, 1, Some((2, 1.0)), vec![], 0),
                (1.055, 2, Some((0, -1.0)), vec![egui::Event::PointerMoved(pos), edge(true)], 0),
                (1.068, 0, None, vec![edge(false)], 0),
                (1.085, 0, None, vec![], 0),
                (1.095, 0, None, vec![edge(true)], 0),
                (1.110, 0, None, vec![edge(false)], 0),
                (1.550, 0, None, vec![], 0),
            ].into_iter().enumerate() {
                let changed = i >= 3;
                let ppp = if changed && !reduced { 1.5 } else { 1.0 };
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, changed && reduced);
                let scope = (!crate::bigpicture::paint::is_reduced_motion_ctx(&ctx)).then_some(scope);
                let mut input = egui::RawInput {
                    screen_rect: Some(view), time: Some(time), events, ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(ppp);
                let card = Rect::from_min_size(
                    egui::pos2(if changed { 220.0 } else { 200.0 }, 200.0), vec2(96.0, 72.0));
                let mut out = ctx.run_ui(input, |ui| {
                    let (motion, fence) = BodyPaint::begin(ui, key, scope, None, view, view,
                        time, current, switch, pointer_or_key(&ctx));
                    let page = if motion.as_ref().is_some_and(BodyPaint::is_start) { current }
                        else { switch.map_or(current, |(to, _)| to) };
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
                    if switch.is_some() || fence { child.disable(); }
                    let hit = child.interact(card, Id::unique(("m42b-row", page)), egui::Sense::click());
                    if hit.clicked() { clicks.push(page); hit.request_focus(); }
                    egui::Image::from_texture(egui::load::SizedTexture::new(
                        covers[page as usize].id(), vec2(2.0, 2.0))).paint_at(ui, card);
                    if hit.has_focus() {
                        ui.painter().rect_stroke(card, 0.0, (2.0, egui::Color32::YELLOW),
                                                 egui::StrokeKind::Inside);
                    }
                    if let Some(motion) = motion { motion.finish(ui, false); }
                });
                textures.with_frame(&mut out, |frame, output| {
                    let cover = covers[expected].id();
                    let ours = |id| covers.iter().any(|h| h.id() == id);
                    let brushes: Vec<_> = output.shapes.iter().filter_map(|s| {
                        if let Shape::Rect(r) = &s.shape
                            && let Some(b) = &r.brush && ours(b.fill_texture_id)
                        { Some((b.fill_texture_id, r)) } else { None }
                    }).collect();
                    assert_eq!(brushes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                               [cover], "frame {i}, reduced={reduced}: only presented tab ink");
                    let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    let ink: Vec<_> = meshes.iter().filter_map(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) if ours(m.texture_id) => Some(m),
                        _ => None,
                    }).collect();
                    assert_eq!(ink.len(), 1);
                    assert!(ink[0].is_valid() && ink[0].texture_id == cover && !ink[0].indices.is_empty());
                    assert_eq!(frame.image(cover).unwrap().pixels[0], egui::Color32::RED);
                    if changed {
                        let live = egui::emath::GuiRounding::round_to_pixels(card, output.pixels_per_point);
                        assert_eq!(brushes[0].1.rect, live);
                        assert_eq!(brushes[0].1.fill, egui::Color32::WHITE);
                        let uv = brushes[0].1.brush.as_ref().unwrap().uv;
                        assert_eq!(uv, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)));
                        assert!(ink[0].vertices.iter().any(|v| v.color == egui::Color32::WHITE));
                        assert!(ink[0].vertices.iter().all(|v| {
                            live.expand(1.0).contains(v.pos)
                                && (v.uv.x - (v.pos.x-live.left())/live.width()).abs() < 0.0002
                                && (v.uv.y - (v.pos.y-live.top())/live.height()).abs() < 0.0002
                        }));
                    }
                    if i == 8 {
                        assert!(output.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                            if r.rect == card && r.stroke.color == egui::Color32::YELLOW)));
                    }
                });
                if changed {
                    assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
                    assert_eq!(&clicks[..], if i < 7 { &[][..] } else { &[0][..] });
                }
            }
        }
    }

    #[test]
    fn mt14_css_timeline() {
        assert_eq!(phase(0., 1.), Phase::Exit(0., 1.));
        assert_eq!(phase(EXIT, 1.), Phase::Enter(0.4, 0.));
        assert_eq!(phase(EXIT, -1.), Phase::Enter(-0.4, 0.));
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
        ctx: &Context, textures: &mut FrameTextures, key: Id, scope: Option<Id>, now: f64,
        current: u32, switch: Option<(u32, f32)>, color: egui::Color32,
        events: Vec<egui::Event>,
    ) -> (bool, bool, Option<(Rect, egui::Color32)>) {
        motion_frame_with_retention(ctx, textures, key, scope, now, current, switch, color, events, true)
    }

    fn motion_frame_with_retention(
        ctx: &Context, textures: &mut FrameTextures, key: Id, scope: Option<Id>, now: f64,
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
        textures.finish(&mut frame);
        let ink = frame.shapes.iter().find_map(|c| match &c.shape {
            Shape::Rect(r) if (r.rect.top() - ink.top()).abs() < 0.01 && (r.rect.width() - ink.width()).abs() < 0.01 => {
                Some((r.rect, r.fill))
            }
            _ => None,
        });
        assert!(!first);
        (active, blocked, ink)
    }

    #[test]
    fn m32p_mt14_live_managed_brush_replays_and_retired_brush_snaps() {
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let clip = view.shrink(20.0);
        let card = Rect::from_min_size(egui::pos2(390.0, 200.0), vec2(106.0, 146.0));
        let uv = Rect::from_min_max(egui::pos2(0.1, 0.0), egui::pos2(0.9, 1.0));
        let options = egui::TextureOptions::NEAREST;
        for ppp in [1.0, 1.42, 1.5] {
            for hz in [60.0, 120.0] {
                let dt = 1.0 / hz;
                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let key = Id::new("mt14-live-cover");
                let scope = Some(Id::new("synthetic-library-visit"));
                let image = egui::ColorImage::new([2, 2], vec![
                    egui::Color32::RED, egui::Color32::BLUE,
                    egui::Color32::GREEN, egui::Color32::WHITE,
                ]);
                let mut handle = Some(ctx.load_texture("synthetic-cropped-cover", image.clone(), options));
                let id = handle.as_ref().unwrap().id();
                let mut frame = |time, current, switch, draw_cover, watch: Option<(f32, f32)>, events| {
                    let mut input = egui::RawInput {
                        screen_rect: Some(view), time: Some(time), events, ..Default::default()
                    };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default()
                        .native_pixels_per_point = Some(ppp);
                    let mut first = true;
                    let mut output = ctx.run_ui(input, |ui| {
                        if !std::mem::take(&mut first) { return; }
                        ui.set_clip_rect(clip);
                        let (motion, _) = BodyPaint::begin(
                            ui, key, scope, None, view, view, time, current, switch,
                            pointer_or_key(&ctx),
                        );
                        if draw_cover {
                            egui::Image::from_texture(egui::load::SizedTexture::new(id, vec2(2.0, 2.0)))
                                .uv(uv).paint_at(ui, card);
                        } else {
                            ui.painter().rect_filled(card, 0.0, egui::Color32::YELLOW);
                        }
                        if let Some(motion) = motion {
                            motion.finish(ui, false);
                        }
                    });
                    textures.with_frame(&mut output, |frame, out| {
                        let mut rects = out.shapes.iter().filter_map(|c| match &c.shape {
                            Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == id) => {
                                Some((r, c.clip_rect))
                            }
                            _ => None,
                        });
                        let primitives = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                        let mut meshes = primitives.iter().filter_map(|p| match &p.primitive {
                            egui::epaint::Primitive::Mesh(m) if m.texture_id == id => Some((m, p.clip_rect)),
                            _ => None,
                        });
                        if let Some((offset, alpha)) = watch {
                            let (rect, painted_clip) = rects.next().expect("real retained cover brush");
                            let expected_color = egui::Color32::WHITE.gamma_multiply(alpha);
                            // Image::paint_at first snaps the live source. BodyPaint
                            // then translates that captured rectangle, not the layout rect.
                            let live_rect = egui::emath::GuiRounding::round_to_pixels(card, out.pixels_per_point);
                            let expected = live_rect.translate(vec2(view.width() * offset, 0.0));
                            assert!(rect.rect.min.distance(expected.min) < 0.02);
                            assert!(rect.rect.max.distance(expected.max) < 0.02);
                            assert_eq!(rect.fill, expected_color);
                            assert_eq!(rect.brush.as_ref().unwrap().uv, uv);
                            assert!(clip.contains_rect(painted_clip));
                            let (mesh, mesh_clip) = meshes.next().expect("cover reached tessellated output");
                            assert_eq!(mesh_clip, painted_clip);
                            assert!(mesh.vertices.iter().any(|v| v.color == expected_color));
                            assert!(mesh.is_valid() && !mesh.indices.is_empty());
                            let ppp = out.pixels_per_point;
                            let snap = rect.round_to_pixels
                                .unwrap_or_else(|| ctx.tessellation_options(|o| o.round_rects_to_pixels));
                            let mapped = if snap { egui::emath::GuiRounding::round_to_pixels(expected, ppp) } else { expected };
                            assert!(mesh.vertices.iter().all(|v| {
                                let x = uv.left() + uv.width() * ((v.pos.x - mapped.left()) / mapped.width());
                                let y = uv.top() + uv.height() * ((v.pos.y - mapped.top()) / mapped.height());
                                (v.uv.x - x).abs() + (v.uv.y - y).abs() < 0.0002
                            }));
                            assert_eq!(frame.image(id), Some(&image));
                            assert_eq!(frame.options(id), Some(options));
                        } else {
                            assert!(out.shapes.iter().any(|c| matches!(&c.shape, Shape::Rect(r)
                                if r.brush.is_none() && r.rect == card && r.fill == egui::Color32::YELLOW
                            )), "retired brush must leave the unchanged live body");
                        }
                        assert!(rects.next().is_none());
                        assert!(meshes.next().is_none());
                    });
                };
                frame(1.0, 0, Some((1, 1.0)), true, Some((0.0, 1.0)), vec![]);
                let Phase::Exit(off, alpha) = phase(dt, 1.0) else { panic!("exit sample") };
                frame(1.0 + dt, 1, None, false, Some((off, alpha)), vec![]);
                let Phase::Exit(off, alpha) = phase(2.0 * dt, 1.0) else { panic!("reverse sample") };
                frame(1.0 + 2.0 * dt, 1, Some((0, -1.0)), false, Some((off, alpha)), vec![]);
                frame(1.5, 0, None, true, Some((0.0, 1.0)), vec![]);
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));

                frame(2.0, 0, Some((1, 1.0)), true, Some((0.0, 1.0)), vec![]);
                drop(handle.take()); // Manager and renderer must both retire the old id.
                frame(2.0 + dt, 1, None, false, None, vec![]);
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));

                // New navigation still starts normally after a stale source.
                frame(2.0 + 2.0 * dt, 1, Some((0, -1.0)), false, None, vec![]);
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_some()));
                // The real key edge interrupts motion rather than being consumed.
                let back = egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: true,
                    repeat: false, modifiers: egui::Modifiers::NONE,
                };
                frame(2.0 + 3.0 * dt, 0, None, false, None, vec![back]);
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
                assert!(textures.image(id).is_none());
            }
        }
    }

    #[test]
    fn m33i_tab_brush_mapping_keeps_cropped_flipped_and_clamped_uv() {
        let rect = Rect::from_min_size(egui::pos2(10.0, 10.0), vec2(30.0, 40.0));
        let uv = |a, b, c, d| Rect::from_min_max(egui::pos2(a, b), egui::pos2(c, d));
        assert!(brush_mapping_is_valid(rect, uv(0.1, 0.0, 0.9, 1.0)));
        assert!(brush_mapping_is_valid(rect, uv(0.0, 2.0, 1.0, 0.0)));
        assert!(brush_mapping_is_valid(rect, uv(0.5, 0.5, 0.5, 0.5)));
        assert!(!brush_mapping_is_valid(rect, uv(f32::NAN, 0.0, 1.0, 1.0)));
        assert!(!brush_mapping_is_valid(rect, uv(-f32::MAX, 0.0, f32::MAX, 1.0)));
        assert!(!brush_mapping_is_valid(uv(1.0, 0.0, 1.0, 1.0), rect));
        assert!(!brush_mapping_is_valid(uv(-f32::MAX, 0.0, f32::MAX, 1.0), rect));
        assert!(!brush_mapping_is_valid(uv(f32::NEG_INFINITY, 0.0, 1.0, 1.0), rect));
    }

    #[test]
    fn m33i_tab_brush_nested_replay_requires_live_managed_and_finite_mapping() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let handle = ctx.load_texture(
            "synthetic-brush-map", egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let id = handle.id();
        let rect = Rect::from_min_size(egui::pos2(10.0, 10.0), vec2(30.0, 40.0));
        let uv = Rect::from_min_max(egui::pos2(0.0, 2.0), egui::pos2(1.0, 0.0));
        let nested = |id, uv| [ClippedShape::new(
            rect,
            Shape::Vec(vec![Shape::Vec(vec![
                egui::epaint::RectShape::filled(rect, 0.0, egui::Color32::WHITE)
                    .with_texture(id, uv).into(),
            ])]),
        )];
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);
        assert!(replayable(&ctx, &nested(id, uv)), "flipped clamp UV is valid");
        assert!(!replayable(&ctx, &nested(TextureId::User(42), uv)));
        let invalid = Rect::from_min_max(egui::pos2(f32::NAN, 0.0), egui::pos2(1.0, 1.0));
        assert!(!replayable(&ctx, &nested(id, invalid)));
        drop(handle);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);
        assert!(!replayable(&ctx, &nested(id, uv)));
        assert!(textures.image(id).is_none());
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
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-continuous");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let blue = egui::Color32::BLUE;
        let first = motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, 1.0)), red, vec![]);
        assert!(first.0 && !first.1);
        assert_sampled_ink(first.2, 0.0, 1.0, red);

        let onward = motion_frame(&ctx, &mut textures, key, scope, 0.04, 1, Some((2, 1.0)), green, vec![]);
        let Phase::Exit(off, alpha) = phase(0.04, 1.0) else { panic!() };
        assert_sampled_ink(onward.2, off, alpha, red);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!((p.from, p.to, p.timeline.start), (0, 2, 0.0));

        let enter = motion_frame(&ctx, &mut textures, key, scope, 0.12, 2, None, blue, vec![]);
        let Phase::Enter(off, alpha) = phase(0.12, 1.0) else { panic!() };
        assert_sampled_ink(enter.2, off, alpha, blue);
        let reroute = motion_frame(&ctx, &mut textures, key, scope, 0.14, 2, Some((1, -1.0)), blue, vec![]);
        let Phase::Enter(off, alpha) = phase(0.14, 1.0) else { panic!() };
        assert_sampled_ink(reroute.2, off, alpha, blue);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!(p.timeline.sample(0.14), Phase::Exit(off, alpha));
        assert_eq!((p.from, p.to), (2, 1));

        // A delayed low-rate frame will settle by the absolute deadline,
        // rather than advancing a fixed number of frames or resurrecting ink.
        let final_frame = motion_frame(&ctx, &mut textures, key, scope, 0.55, 1, None, green, vec![]);
        assert!(!final_frame.0 && !final_frame.1);
        assert_sampled_ink(final_frame.2, 0.0, 1.0, green);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn w52_tab_redirect_on_clear_boundary_has_no_second_invisible_exit() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("w52-clear-redirect");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let blue = egui::Color32::BLUE;
        let start = 1.0;
        let clear = start + EXIT;
        motion_frame(&ctx, &mut textures, key, scope, start, 0, Some((1, 1.0)), red, vec![]);

        let switched = motion_frame(&ctx, &mut textures, key, scope, clear, 1, Some((2, -1.0)), green, vec![]);
        assert!(switched.0 && switched.2.is_none(), "do not flash the invisible predecessor");
        let pending = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!((pending.from, pending.to), (1, 2));
        assert!(pending.old.is_empty());
        assert_eq!(pending.timeline.sample(clear), Phase::Enter(-0.1, 1.0));

        let tick = clear + 1.0 / 120.0;
        let Phase::Enter(off, alpha) = pending.timeline.sample(tick) else { panic!() };
        assert!(off > -0.1 && off < 0.0 && alpha == 1.0);
        let incoming = motion_frame(&ctx, &mut textures, key, scope, tick, 2, None, blue, vec![]);
        assert_sampled_ink(incoming.2, off, 1.0, blue);

        let settled_at = clear + ENTER + 0.001;
        assert!(pending.timeline.next_delay(settled_at).is_none());
        let settled = motion_frame(&ctx, &mut textures, key, scope, settled_at, 2, None, blue, vec![]);
        assert!(!settled.0 && !settled.1);
        assert_sampled_ink(settled.2, 0.0, 1.0, blue);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn w52_tab_text_scale_change_retires_old_ink_without_native_pixel_resize() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("w52-text-reflow");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        for (i, (before, after)) in [(100, 125), (125, 150), (150, 100)].into_iter().enumerate() {
            let t = i as f64 + 1.0;
            super::super::settings_paint::publish_native_text_scale(&ctx, before);
            assert!(motion_frame(&ctx, &mut textures, key, scope, t, 0, Some((1, 1.0)), red, vec![]).0);
            let ppp = ctx.pixels_per_point();
            let Phase::Exit(off, alpha) = Timeline::new(t, 1.0, (0.0, 1.0)).sample(t + 0.02)
                else { panic!() };
            let same = motion_frame(&ctx, &mut textures, key, scope, t + 0.02, 1, None, green, vec![]);
            assert_sampled_ink(same.2, off, alpha, red);

            super::super::settings_paint::publish_native_text_scale(&ctx, after);
            assert_eq!(ctx.pixels_per_point(), ppp);
            let reflow = motion_frame(&ctx, &mut textures, key, scope, t + 0.04, 1, None, green, vec![]);
            assert!(!reflow.0 && !reflow.1);
            assert_sampled_ink(reflow.2, 0.0, 1.0, green);
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
        }
    }

    #[test]
    fn mt14_reverse_exit_is_continuous_and_never_restarts_from_transparent() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-reverse");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, 1.0)), red, vec![]);
        let reverse = motion_frame(&ctx, &mut textures, key, scope, 0.04, 1, Some((0, -1.0)), green, vec![]);
        let Phase::Exit(off, alpha) = phase(0.04, 1.0) else { panic!() };
        assert_sampled_ink(reverse.2, off, alpha, red);
        let p = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap());
        assert_eq!(p.timeline.sample(0.04), Phase::Enter(off, alpha));
        let tick = 0.04 + 1.0 / 120.0;
        let Phase::Enter(next_off, next_alpha) = p.timeline.sample(tick) else { panic!() };
        assert!(next_off > off && next_off <= 0.0 && next_alpha > alpha);
        let restored = motion_frame(&ctx, &mut textures, key, scope, tick, 0, None, red, vec![]);
        assert_sampled_ink(restored.2, next_off, next_alpha, red);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().unwrap().old.is_empty()));
        let t = 0.04 + p.timeline.enter_secs + 0.001;
        let final_frame = motion_frame(&ctx, &mut textures, key, scope, t, 0, None, red, vec![]);
        assert!(!final_frame.0);
        assert_sampled_ink(final_frame.2, 0.0, 1.0, red);
    }

    #[test]
    fn w52_tab_content_translation_uses_distinct_official_entry_and_exit_extents() {
        // Raw geometry from the official right/left ContentTransition
        // selectors: 10% outward, 40% inward, with separate timing curves.
        // Invert each reported CSS cubic-bezier independently for these samples.
        for direction in [-1.0, 1.0] {
            let timeline = Timeline::new(0.0, direction, (0.0, 1.0));
            let Phase::Exit(out, out_alpha) = timeline.sample(0.040) else { panic!() };
            let Phase::Enter(in_start, start_alpha) = timeline.sample(0.080) else { panic!() };
            let Phase::Enter(in_quarter, in_alpha) = timeline.sample(0.160) else { panic!() };
            for width in [800.0, 1000.0, 1136.0, 1200.0] {
                assert!((out * width - (-0.023_401_13 * direction * width)).abs() < 0.001);
                assert_eq!(in_start * width, 0.4 * direction * width);
                assert!((in_quarter * width - (0.145_620_42 * direction * width)).abs() < 0.001);
            }
            assert!((out_alpha - 0.765_988_7).abs() < 0.000_002);
            assert_eq!(start_alpha, 0.0);
            assert!((in_alpha - 0.635_948_96).abs() < 0.000_002);
            assert_eq!(timeline.sample(0.400), Phase::Done);
            assert_eq!(timeline.next_delay(0.400), None);
            let unretained = Timeline::live_entry(0.0, 0.4 * direction);
            assert_eq!(unretained.sample(0.0), Phase::Enter(0.1 * direction, 1.0));
        }
    }

    #[test]
    fn w52_tab_three_shoulder_reversals_use_the_visible_pose_each_time() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let scope = Some(Id::new("owner-visit"));
        let key = Id::new("w52-tab-three-edges");
        let previous = egui::Color32::RED;
        let next = egui::Color32::GREEN;

        // Independent samples of the CSS cubic-beziers at 40, 52, 68 and
        // 88 ms. The first 40 ms traverse half of the 80 ms exit timeline,
        // not half of the 80 pt horizontal translation.
        let rb = direction(0, 1, 2, false, true);
        let lb = direction(1, 0, 2, true, false);
        let start = motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, rb)), previous, vec![]);
        assert_sampled_ink(start.2, 0.0, 1.0, previous);
        let first = motion_frame(&ctx, &mut textures, key, scope, 0.040, 1, Some((0, lb)), next, vec![]);
        assert_sampled_ink(first.2, -0.023_401_13, 0.765_988_7, previous);
        let second = motion_frame(&ctx, &mut textures, key, scope, 0.052, 0, Some((1, rb)), previous, vec![]);
        assert_sampled_ink(second.2, -0.011_796_78, 0.882_032_16, previous);
        let third = motion_frame(&ctx, &mut textures, key, scope, 0.068, 1, Some((0, lb)), next, vec![]);
        assert_sampled_ink(third.2, -0.015_068_43, 0.849_315_64, previous);
        let live = motion_frame(&ctx, &mut textures, key, scope, 0.088, 0, None, previous, vec![]);
        assert_sampled_ink(live.2, -0.002_906_81, 0.970_931_95, previous);
        for frame in [start, first, second, third, live] {
            assert!(frame.0 && !frame.1);
        }

        // Both page exit and reduced motion revoke the existing render scope.
        let cancelled = motion_frame(&ctx, &mut textures, key, None, 0.094, 0, None, previous, vec![]);
        assert!(!cancelled.0 && !cancelled.1);
        assert_sampled_ink(cancelled.2, 0.0, 1.0, previous);
        let resumed = motion_frame(&ctx, &mut textures, key, scope, 0.100, 0, None, previous, vec![]);
        assert!(!resumed.0 && !resumed.1);
        assert_sampled_ink(resumed.2, 0.0, 1.0, previous);
    }

    #[test]
    fn w52_tab_no_paint_or_no_visible_body_holds_no_repaint_lease() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let scope = Some(Id::new("owner-visit"));
        let key = Id::new("w52-tab-hidden");
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let body = Rect::from_min_max(egui::pos2(0.0, 120.0), view.max);
        let header_clip = Rect::from_min_max(view.min, egui::pos2(800.0, 100.0));
        let mut run = |time, clip, invisible, current, switch, draw| {
            let mut active = false;
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), ..Default::default()
            }, |ui| {
                let builder = egui::UiBuilder::new().max_rect(view);
                let builder = if invisible { builder.invisible() } else { builder };
                let mut child = ui.new_child(builder);
                child.set_clip_rect(clip);
                let (motion, fence) = BodyPaint::begin(
                    &child, key, scope, None, view, body, time, current, switch, false,
                );
                assert!(!fence);
                active = motion.is_some();
                if draw {
                    child.painter().rect_filled(body.shrink(25.0), 0.0, egui::Color32::RED);
                }
                if let Some(motion) = motion { motion.finish(&child, false); }
            });
            textures.finish(&mut frame);
            let pending = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_some());
            let repaint = frame.viewport_output.get(&egui::ViewportId::ROOT)
                .expect("root repaint output").repaint_delay;
            (active, pending, repaint)
        };

        for time in [0.0, 0.01, 0.02] {
            run(time, view, false, 0, None, true);
        }
        let idle = run(0.03, view, false, 0, None, true);
        assert_eq!(idle, (false, false, Duration::MAX));

        let started = run(0.04, view, false, 0, Some((1, 1.0)), true);
        assert!(started.0 && started.1 && started.2 < idle.2);
        let clipped = run(0.05, header_clip, false, 1, None, true);
        assert_eq!(clipped, idle, "the mounted but fully clipped body owns no wake");
        assert_eq!(run(0.06, view, false, 1, None, true), idle, "no stale slide on return");

        let empty = run(0.07, view, false, 1, Some((0, -1.0)), false);
        assert_eq!(empty, (true, false, Duration::MAX), "an empty capture has no live entry to repaint");
        let invisible = run(0.08, view, true, 0, Some((1, 1.0)), true);
        assert_eq!(invisible, idle, "positive body geometry does not make a hidden UI visible");
    }

    #[test]
    fn m26c_tab_lease_retires_on_partial_clip_or_no_live_ink() {
        for hz in [60.0, 120.0] {
            for edge in 0..6 {
                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let key = Id::new("m26c-live-tab-ink");
                let scope = Some(Id::new("same-visit"));
                let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
                let narrow = Rect::from_min_max(egui::pos2(300.0, 0.0), view.max);
                let mut paint = |time, clip, current, switch, kind: u8| {
                    let mut first = true;
                    let mut output = ctx.run_ui(egui::RawInput {
                        time: Some(time),
                        screen_rect: Some(view),
                        ..Default::default()
                    }, |ui| {
                        if !std::mem::take(&mut first) { return; }
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                        child.set_clip_rect(clip);
                        let (motion, block) = BodyPaint::begin(
                            &child, key, scope, None, view, view, time, current, switch, false,
                        );
                        assert!(!block);
                        match kind {
                            0 => { child.painter().rect_filled(
                                Rect::from_min_size(egui::pos2(50.0, 200.0), vec2(40.0, 40.0)),
                                0.0, egui::Color32::RED,
                            ); }
                            1 => { child.painter().rect_filled(
                                Rect::from_min_size(egui::pos2(400.0, 260.0), vec2(40.0, 40.0)),
                                0.0, egui::Color32::GREEN,
                            ); }
                            2 => { child.painter().add(Shape::Noop); }
                            3 => { child.painter().with_clip_rect(Rect::from_min_max(
                                egui::pos2(0.0, 610.0), egui::pos2(50.0, 650.0),
                            )).rect_filled(view, 0.0, egui::Color32::BLUE); }
                            // Positive shared clip, but no actual painted
                            // geometry/ink in it from a virtualized row.
                            5 => { child.painter().add(Shape::rect_filled(
                                Rect::from_min_size(egui::pos2(40.0, 700.0), vec2(40.0, 40.0)),
                                0.0, egui::Color32::RED,
                            )); }
                            6 => { child.painter().add(Shape::rect_filled(
                                Rect::from_min_size(egui::pos2(40.0, 300.0), vec2(40.0, 40.0)),
                                0.0, egui::Color32::TRANSPARENT,
                            )); }
                            _ => {}
                        }
                        if let Some(motion) = motion { motion.finish(&child, false); }
                    });
                    textures.finish(&mut output);
                    let old_ink = output.shapes.iter().any(|s| {
                        matches!(&s.shape, Shape::Rect(r) if r.rect.top() == 200.0)
                    });
                    let current_ink = output.shapes.iter().any(|s| {
                        matches!(&s.shape, Shape::Rect(r) if r.rect.top() == 260.0)
                    });
                    let lease = ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_some());
                    (old_ink, current_ink, lease)
                };
                assert_eq!(paint(1.0, view, 0, Some((1, 1.0)), 0), (true, false, true));
                let current = 1.0 + 1.0 / hz;
                let (clip, kind) = [(narrow, 1), (view, 2), (view, 3), (view, 4),
                    (view, 5), (view, 6)][edge];
                assert_eq!(paint(current, clip, 1, None, kind), (false, edge == 0, false));
                assert_eq!(paint(current + 1.0 / hz, view, 1, None, 1), (false, true, false));
            }
        }
    }

    #[test]
    fn mt14_home_live_redirect_never_retains_viewer_ink() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-home-private");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let mut run = |now, current, switch, color| {
            let frame = motion_frame_with_retention(
                &ctx, &mut textures, key, scope, now, current, switch, color, vec![], false,
            );
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none_or(|p| p.old.is_empty())));
            frame
        };
        assert_sampled_ink(run(0.0, 0, Some((1, 1.0)), red).2, 0.0, 1.0, red);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.0, 0.4).sample(0.04) else { panic!() };
        assert!(off > 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.04, 1, None, green).2, off, alpha, green);

        // Two reversals at controller speed, during the old exit window.
        // The switch pass reuses the visible offset on fresh outgoing ink,
        // never a replay of the other tab or an all-Noop frame.
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.0, 0.4).sample(0.05) else { panic!() };
        assert_sampled_ink(run(0.05, 1, Some((0, -1.0)), green).2, off, alpha, green);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.05, -0.4).sample(0.06) else { panic!() };
        assert!(off < 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.06, 0, Some((1, 1.0)), red).2, off, alpha, red);
        let Phase::Enter(off, alpha) = Timeline::live_entry(0.06, 0.4).sample(0.07) else { panic!() };
        assert!(off > 0.0 && alpha == 1.0);
        assert_sampled_ink(run(0.07, 1, None, green).2, off, alpha, green);

        let settled = run(0.4, 1, None, green);
        assert!(!settled.0 && !settled.1);
        assert_sampled_ink(settled.2, 0.0, 1.0, green);
    }

    #[test]
    fn w53_home_live_body_redirect_does_not_move_big_art_or_replay_its_title() {
        use egui::{Align2, Color32, ColorImage, FontId, Pos2, TextureHandle, TextureOptions};
        use super::super::home::home_scene_paint::{big_art_mesh, big_art_stage};

        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("home-layer-body");
        let owner = Id::new("home-layer-visit");
        let view = Rect::from_min_size(Pos2::ZERO, vec2(740.5, 490.0));
        let stage = big_art_stage(view, 0.0, view.height(), 1.0);
        let body = view.with_min_y(230.0);
        let position = egui::pos2(260.0, 278.0);
        let mut hero: Option<TextureHandle> = None;
        let mut original_hero = None;

        // The Hero is the still-resident A supplied by the fixture. Readiness
        // is not a BodyPaint responsibility. What must stay independent is
        // paint ownership on the *same egui layer*, as in the Home caller.
        for (now, tab, switch, moving, title) in [
            (1.000, 0, Some((1, 1.0)), true,  "Alpha feed"),
            (1.024, 1, None,           true,  "Beta feed"),
            (1.048, 1, Some((0,-1.0)), true,  "Beta feed"),
            (1.072, 0, None,           true,  "Alpha feed"),
            (1.092, 0, None,           false, "Alpha feed"),
            (6.020, 0, None,           true,  "Alpha feed"),
        ] {
            let mut raw = egui::RawInput {
                screen_rect: Some(view), time: Some(now), ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                Some(1.42);
            let mut output = ctx.run_ui(raw, |ui| {
                ui.set_clip_rect(view);
                let hero = hero.get_or_insert_with(|| ctx.load_texture(
                    "held hero a", ColorImage::filled([16, 6], Color32::DARK_BLUE),
                    TextureOptions::LINEAR,
                ));
                ui.painter().add(Shape::mesh(big_art_mesh(
                    hero.id(), vec2(16.0, 6.0), stage, stage, view,
                ).unwrap()));
                ui.set_clip_rect(body);
                let (motion, _) = BodyPaint::begin(
                    ui, key, moving.then_some(owner), None, view, body, now, tab, switch, false,
                );
                ui.painter().text(position, Align2::LEFT_TOP, title,
                    FontId::proportional(18.0), Color32::WHITE);
                if let Some(mut motion) = motion {
                    motion.forbid_retaining_snapshot();
                    motion.finish(ui, false);
                }
            });
            textures.with_frame(&mut output, |resident, frame| {
                let id = hero.as_ref().unwrap().id();
                assert_eq!(resident.image(id).unwrap().pixels[0], Color32::DARK_BLUE);
                let mut backdrop = frame.shapes.iter().filter_map(|c| match &c.shape {
                    Shape::Mesh(m) if m.texture_id == id => {
                        assert_eq!(c.clip_rect, view);
                        Some(m)
                    }
                    _ => None,
                });
                let actual = backdrop.next().expect("resident Hero remains painted");
                assert!(backdrop.next().is_none(), "Hero cannot enter a body snapshot");
                assert!(actual.vertices == *original_hero
                    .get_or_insert_with(|| actual.vertices.clone()),
                    "body transform cannot move or fade backdrop vertices");

                let labels: Vec<_> = frame.shapes.iter().filter_map(|c| match &c.shape {
                    Shape::Text(t) => Some((t.galley.job.text.as_str(), t.pos, c.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(labels.len(), 1, "only the current live caption may be painted");
                assert_eq!(labels[0].0, title);
                assert!(body.contains_rect(labels[0].2));
                if now == 1.024 || now == 1.072 {
                    assert_ne!(labels[0].1.x, position.x, "live motion must actually translate the title");
                }
                if now >= 1.092 {
                    assert_eq!(labels[0].1, position, "snap must end the motion");
                }
            });
            if !moving {
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()),
                    "reduced motion must retire the in-flight body lease");
            }
        }
        let id = hero.take().unwrap().id();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut output);
        assert!(textures.image(id).is_none());
    }

    #[test]
    fn mt14_modal_reduced_or_revoked_scope_discards_old_pointer_fence() {
        for new_scope in [None, Some(Id::new("new-account-or-visit"))] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let key = Id::new("mt14-retirement");
            let scope = Some(Id::new("old-owner-visit"));
            motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
            let click = egui::Event::PointerButton {
                pos: egui::pos2(120.0, 220.0), button: egui::PointerButton::Primary,
                pressed: true, modifiers: egui::Modifiers::NONE,
            };
            let retired = motion_frame(&ctx, &mut textures, key, new_scope, 0.04, 1, None, egui::Color32::GREEN, vec![click]);
            assert!(!retired.0 && !retired.1);
            assert_sampled_ink(retired.2, 0.0, 1.0, egui::Color32::GREEN);
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
            let live = motion_frame(&ctx, &mut textures, key, scope, 0.06, 1, None, egui::Color32::GREEN, vec![]);
            assert!(!live.0 && !live.1);
        }
    }

    #[test]
    fn mt14_terminal_pointer_snap_fences_once_and_does_not_consume_events() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-terminal-fence");
        let scope = Some(Id::new("owner-visit"));
        motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
        motion_frame(&ctx, &mut textures, key, scope, 0.39, 1, None, egui::Color32::GREEN, vec![]);
        // The current press is based on the preceding shifted paint even
        // though now is past the deadline. Fence until settled, not forever.
        let event = egui::Event::PointerButton {
            pos: egui::pos2(120.0, 220.0), button: egui::PointerButton::Primary,
            pressed: true, modifiers: egui::Modifiers::NONE,
        };
        let terminal = motion_frame(&ctx, &mut textures, key, scope, 0.41, 1, None, egui::Color32::GREEN, vec![event]);
        assert!(!terminal.0 && terminal.1);
        assert_sampled_ink(terminal.2, 0.0, 1.0, egui::Color32::GREEN);
        assert!(ctx.input(|i| i.pointer.any_down()));
        let next = motion_frame(&ctx, &mut textures, key, scope, 0.42, 1, None, egui::Color32::GREEN, vec![]);
        assert!(!next.0 && !next.1);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn w51_tab_snap_fence_survives_real_same_frame_repaint_then_retires() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-snap-repaint");
        let scope = Some(Id::new("owner-visit"));
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), vec2(40.0, 40.0));
        motion_frame(&ctx, &mut textures, key, scope, 1.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let click = egui::Event::PointerButton {
            pos: ink.center(), button: egui::PointerButton::Primary,
            pressed: true, modifiers: egui::Modifiers::NONE,
        };
        let mut passes = 0;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(1.04), events: vec![click],
            ..Default::default()
        }, |ui| {
            let (motion, fence) = BodyPaint::begin(
                ui, key, scope, None, view, view, 1.04, 1, None, pointer_or_key(ui.ctx()),
            );
            assert!(motion.is_none() && fence, "each pass must fence the old translated hit");
            ui.painter().rect_filled(ink, 0.0, egui::Color32::GREEN);
            if passes == 0 { ui.ctx().request_discard("synthetic same-frame tab snap"); }
            passes += 1;
        });
        textures.finish(&mut output);
        assert_eq!(passes, 2);
        assert!(ctx.input(|i| i.pointer.any_down()), "do not consume the pointer");
        let settled = motion_frame(&ctx, &mut textures, key, scope, 1.06, 1, None, egui::Color32::GREEN, vec![]);
        assert!(!settled.0 && !settled.1);
        assert_sampled_ink(settled.2, 0.0, 1.0, egui::Color32::GREEN);
        assert!(ctx.data(|d| d.get_temp::<Option<PointerFence>>(key).flatten().is_none()));
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn m54y_same_frame_double_switch_late_discard() {
        m54y_same_frame_double_switch(false);
    }

    #[test]
    fn m54y_same_frame_double_switch_early_discard() {
        m54y_same_frame_double_switch(true);
    }

    fn m54y_same_frame_double_switch(early_discard: bool) {
            for destination in [0_u32, 2] {
                let ctx = Context::default();
                ctx.options_mut(|opt| opt.max_passes = std::num::NonZeroUsize::new(2).unwrap());
                let mut textures = FrameTextures::default();
                let key = Id::unique("m54y-double-switch");
                let scope = Some(Id::unique("m54y-visit"));
                let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
                let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), vec2(40.0, 40.0));
                let colors = [egui::Color32::RED, egui::Color32::GREEN, egui::Color32::BLUE];
                let (input, notify) = crate::odin_resume::Input::test_pair();
                ctx.data_mut(|data| data.insert_temp(Id::NULL, input));
                let mut passes = 0;
                let mut observed = Vec::new();
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), time: Some(1.0), ..Default::default()
                }, |ui| {
                    // The real Search body uses is_start to choose outgoing
                    // paint; otherwise it paints the committed destination.
                    let current = u32::from(passes != 0);
                    let to = if passes == 0 { 1 } else { destination };
                    let dir = if to > current { 1.0 } else { -1.0 };
                    let (motion, fence) = BodyPaint::begin(ui, key, scope, None,
                        view, view, 1.0, current, Some((to, dir)), false);
                    let start = motion.as_ref().is_some_and(BodyPaint::is_start);
                    let painted = if start { current } else { to };
                    observed.push((motion.is_some(), fence, painted));
                    ui.painter().rect_filled(ink, 0.0, colors[painted as usize]);
                    if passes == 0 && early_discard {
                        ui.ctx().request_discard("first selection discarded before finish");
                    }
                    if let Some(motion) = motion { motion.finish(ui, false); }
                    if passes == 0 && !early_discard {
                        ui.ctx().request_discard("first selection discarded after finish");
                    }
                    passes += 1;
                });
                textures.finish(&mut output);
                assert_eq!(passes, 2);
                assert_eq!(observed, [(true, false, 0), (false, false, destination)],
                    "discarded first pass must not animate the never-presented middle tab: early={early_discard}");
                let shape = output.shapes.iter().find_map(|c| match &c.shape {
                    Shape::Rect(r) if r.rect == ink => Some((r.rect, r.fill)),
                    _ => None,
                });
                assert_sampled_ink(shape, 0.0, 1.0, colors[destination as usize]);
                assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));

                // A subsequent ordinary shoulder edge still captures the
                // currently presented source. Back/owner exit and an input
                // epoch reset retire the lease even before EXIT completes.
                let ordinary = motion_frame(&ctx, &mut textures, key, scope,
                    1.02, destination, Some((1, if destination == 0 { 1.0 } else { -1.0 })),
                    colors[destination as usize], vec![]);
                assert!(ordinary.0 && !ordinary.1);
                notify(crate::odin_resume::Action::PrepareForSleep);
                notify(crate::odin_resume::Action::Resume);
                let back = motion_frame(&ctx, &mut textures, key, None, 1.04, 1,
                    None, colors[1], vec![]);
                assert!(!back.0 && !back.1);
                assert_sampled_ink(back.2, 0.0, 1.0, colors[1]);
                let direct = motion_frame(&ctx, &mut textures, key, scope, 1.06, 1,
                    Some((2, 1.0)), colors[1],
                    vec![egui::Event::PointerButton {
                        pos: ink.center(), button: egui::PointerButton::Primary,
                        pressed: true, modifiers: egui::Modifiers::NONE,
                    }, egui::Event::PointerButton {
                        pos: ink.center(), button: egui::PointerButton::Primary,
                        pressed: false, modifiers: egui::Modifiers::NONE,
                    }]);
                assert!(direct.0 && !direct.1);
            }
    }

    #[test]
    fn w51_discarded_capture_never_replays_unpresented_outgoing_ink() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let key = Id::new("mt14-discarded-capture");
        let scope = Some(Id::new("owner-visit"));
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), vec2(40.0, 40.0));
        let mut passes = 0;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(1.0), ..Default::default()
        }, |ui| {
            let switched = passes == 0;
            let (motion, _) = BodyPaint::begin(
                ui, key, scope, None, view, view, 1.0,
                u32::from(!switched), switched.then_some((1, 1.0)), false,
            );
            assert_eq!(motion.is_some(), switched,
                "the discarded pass did not present its newly captured source");
            ui.painter().rect_filled(ink, 0.0,
                if switched { egui::Color32::RED } else { egui::Color32::GREEN });
            if let Some(motion) = motion { motion.finish(ui, false); }
            // A different widget can request the re-pass after BodyPaint has
            // already finished. Do not rely only on will_discard at finish.
            if switched { ui.ctx().request_discard("synthetic late discard"); }
            passes += 1;
        });
        textures.finish(&mut output);
        assert_eq!(passes, 2);
        let painted = output.shapes.iter().find_map(|c| match &c.shape {
            Shape::Rect(r) if r.rect == ink => Some((r.rect, r.fill)),
            _ => None,
        });
        assert_sampled_ink(painted, 0.0, 1.0, egui::Color32::GREEN);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
    }

    #[test]
    fn w52_tab_discarded_capture_cannot_cross_an_unmounted_replacement_pass() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let key = Id::new("tab-unmounted-replacement");
        let scope = Some(Id::new("owner-visit"));
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), vec2(40.0, 40.0));
        let mut passes = 0;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(1.0), ..Default::default()
        }, |ui| {
            if passes == 0 {
                let (motion, _) = BodyPaint::begin(ui, key, scope, None, view, view,
                    1.0, 0, Some((1, 1.0)), false);
                ui.painter().rect_filled(ink, 0.0, egui::Color32::RED);
                motion.unwrap().finish(ui, false);
                ui.ctx().request_discard("synthetic owner omitted next pass");
            } else {
                // Another surface owns the replacement pass and never calls
                // BodyPaint. Do not resurrect its omitted predecessor later.
                ui.painter().rect_filled(ink, 0.0, egui::Color32::GREEN);
            }
            passes += 1;
        });
        textures.finish(&mut output);
        assert_eq!(passes, 2);
        let next = motion_frame(&ctx,&mut textures,key,scope,1.02,1,None,egui::Color32::GREEN,vec![]);
        assert!(!next.0 && !next.1);
        assert_sampled_ink(next.2,0.0,1.0,egui::Color32::GREEN);
    }

    #[test]
    fn w52_tab_touch_skip_and_retired_release_follow_current_focus() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("tab-touch-skip");
        let scope = Some(Id::new("owner-visit"));
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        let blue = egui::Color32::BLUE;
        let touch = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(120.0, 220.0), button:egui::PointerButton::Primary,
            pressed, modifiers:egui::Modifiers::NONE,
        };
        motion_frame(&ctx,&mut textures,key,scope,1.0,0,Some((1,1.0)),red,vec![]);
        // Real tap selects tab 3 skipping 2 while tab 0 is still exiting.
        let skip = motion_frame(&ctx,&mut textures,key,scope,1.04,1,Some((3,1.0)),green,vec![touch(true),touch(false)]);
        assert!(skip.0 && skip.1);
        let Phase::Exit(off,alpha) = Timeline::new(1.0,1.0,(0.0,1.0)).sample(1.04) else {panic!()};
        assert_sampled_ink(skip.2,off,alpha,red);
        let enter = motion_frame(&ctx,&mut textures,key,scope,1.10,3,None,blue,vec![]);
        let Phase::Enter(off,alpha) = Timeline::new(1.0,1.0,(0.0,1.0)).sample(1.10) else {panic!()};
        assert_sampled_ink(enter.2,off,alpha,blue);
        // New down on translated content must not release onto newly
        // stationary geometry, even if the current page reflows meanwhile.
        let down = motion_frame(&ctx,&mut textures,key,scope,1.14,3,None,blue,vec![touch(true)]);
        assert!(!down.0 && down.1);
        let held = motion_frame(&ctx,&mut textures,key,scope,1.16,3,None,blue,vec![]);
        assert!(!held.0 && !held.1);
        super::super::settings_paint::publish_native_text_scale(&ctx,150);
        let up = motion_frame(&ctx,&mut textures,key,scope,1.18,3,None,blue,vec![touch(false)]);
        assert!(!up.0 && up.1);
        assert_sampled_ink(up.2,0.0,1.0,blue);
        assert!(ctx.input(|i|i.pointer.any_released()));
        let fresh = motion_frame(&ctx,&mut textures,key,scope,1.20,3,None,blue,vec![touch(true)]);
        assert!(!fresh.0 && !fresh.1);
        let reduced = motion_frame(&ctx,&mut textures,key,None,1.22,3,None,blue,vec![touch(false)]);
        assert!(!reduced.0 && !reduced.1);
    }

    #[test]
    fn w52_tab_reflow_retires_old_snapshot_but_fences_its_new_contact() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let key=Id::new("tab-reflow-contact");
        let scope=Some(Id::new("same-owner-visit"));
        let red=egui::Color32::RED;
        let green=egui::Color32::GREEN;
        super::super::settings_paint::publish_native_text_scale(&ctx,100);
        motion_frame(&ctx,&mut textures,key,scope,1.0,0,Some((1,1.0)),red,vec![]);
        super::super::settings_paint::publish_native_text_scale(&ctx,150);
        let touch=|pressed|egui::Event::PointerButton {
            pos:egui::pos2(120.0,220.0),button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE,
        };
        let down=motion_frame(&ctx,&mut textures,key,scope,1.04,1,None,green,vec![touch(true)]);
        assert!(!down.0&&down.1);
        assert_sampled_ink(down.2,0.0,1.0,green);
        assert!(ctx.data(|d|d.get_temp::<Option<Pending>>(key).flatten().is_none()));
        let release=motion_frame(&ctx,&mut textures,key,scope,1.06,1,None,green,vec![touch(false)]);
        assert!(!release.0&&release.1);
        assert!(ctx.input(|i|i.pointer.any_released()));
        let fresh=motion_frame(&ctx,&mut textures,key,scope,1.08,1,None,green,vec![touch(true)]);
        assert!(!fresh.0&&!fresh.1);
    }

    #[test]
    fn w51_native_tab_boundary_retires_ink_even_without_intervening_paint() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let (input, notify) = crate::odin_resume::Input::test_pair();
        ctx.data_mut(|d| d.insert_temp(Id::NULL, input));
        let key = Id::new("mt14-native-boundary");
        let scope = Some(Id::new("same-owner-visit"));
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let ink = Rect::from_min_size(egui::pos2(100.0, 200.0), vec2(40.0, 40.0));
        let run = |textures: &mut FrameTextures, time, wake, current, switch, color, expected, screen: Rect| {
            let mut first = true;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                if !std::mem::take(&mut first) { return; }
                let (boundary, blocked) = tab_motion_boundary_at(&ctx, wake);
                let (motion, fence) = BodyPaint::begin_at_boundary(
                    ui, key, scope, None, screen, screen, time, current, switch, false,
                    boundary, blocked,
                );
                assert_eq!((motion.is_some(), fence), (expected, false));
                ui.painter().rect_filled(ink, 0.0, color);
                if let Some(motion) = motion {
                    motion.finish_at_boundary(ui, false, boundary, blocked);
                }
            });
            textures.finish(&mut output);
            let actual = output.shapes.iter().find_map(|c| match &c.shape {
                Shape::Rect(r) if r.rect == ink => Some((r.rect, r.fill)),
                _ => None,
            });
            actual
        };
        let red = egui::Color32::RED;
        let green = egui::Color32::GREEN;
        assert_sampled_ink(run(&mut textures, 2.0, 7, 0, Some((1, 1.0)), red, true, view), 0.0, 1.0, red);
        // No frame was drawn during the native prepare/resume. GUI time is
        // still inside EXIT. Even with identical owner/page geometry the
        // monitor's new generation invalidates captured red ink.
        notify(crate::odin_resume::Action::PrepareForSleep);
        notify(crate::odin_resume::Action::Resume);
        assert_sampled_ink(run(&mut textures, 2.04, 7, 1, None, green, false, view), 0.0, 1.0, green);
        assert_sampled_ink(run(&mut textures, 2.06, 7, 1, Some((0, -1.0)), green, true, view), 0.0, 1.0, green);
        // The process-wide wake epoch can advance independently of the
        // monitor; this is still an actual boundary, not elapsed CSS time.
        assert_sampled_ink(run(&mut textures, 2.08, 8, 0, None, red, false, view), 0.0, 1.0, red);
        assert_sampled_ink(run(&mut textures, 2.10, 8, 0, Some((1, 1.0)), red, true, view), 0.0, 1.0, red);
        let resized = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 720.0));
        assert_sampled_ink(run(&mut textures, 2.12, 8, 1, None, green, false, resized), 0.0, 1.0, green);
        notify(crate::odin_resume::Action::PrepareForSleep);
        assert_sampled_ink(run(&mut textures, 2.14, 8, 1, Some((0, -1.0)), green, false, resized), 0.0, 1.0, green);
        assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));

        // A boundary may also arrive *during* the existing body paint,
        // after begin admitted it but before finish could retain the range.
        notify(crate::odin_resume::Action::Resume);
        let mut first = true;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(resized), time: Some(2.18), ..Default::default()
        }, |ui| {
            if !std::mem::take(&mut first) { return; }
            let (boundary, blocked) = tab_motion_boundary_at(&ctx, 8);
            let (motion, fence) = BodyPaint::begin_at_boundary(
                ui, key, scope, None, resized, resized, 2.18, 1, Some((0, -1.0)), false,
                boundary, blocked,
            );
            assert!(!fence);
            ui.painter().rect_filled(ink, 0.0, green);
            notify(crate::odin_resume::Action::PrepareForSleep);
            let (boundary, blocked) = tab_motion_boundary_at(&ctx, 8);
            assert!(blocked);
            motion.expect("initially admitted").finish_at_boundary(ui, false, boundary, blocked);
            assert!(ctx.data(|d| d.get_temp::<Option<Pending>>(key).flatten().is_none()));
        });
        textures.finish(&mut output);
        let actual = output.shapes.iter().find_map(|c| match &c.shape {
            Shape::Rect(r) if r.rect == ink => Some((r.rect, r.fill)),
            _ => None,
        });
        assert_sampled_ink(actual, 0.0, 1.0, green);
    }

    #[test]
    fn mt14_exit_interruption_never_consumes_the_current_key_edge() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let key = Id::new("mt14-key-edge");
        let scope = Some(Id::new("owner-visit"));
        motion_frame(&ctx, &mut textures, key, scope, 0.0, 0, Some((1, 1.0)), egui::Color32::RED, vec![]);
        let key_event = egui::Event::Key {
            key: egui::Key::F2, physical_key: Some(egui::Key::F2),
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let stopped = motion_frame(&ctx, &mut textures, key, scope, 0.04, 1, None, egui::Color32::GREEN, vec![key_event]);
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
        let mut textures = FrameTextures::default();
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
            textures.finish(&mut frame);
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
