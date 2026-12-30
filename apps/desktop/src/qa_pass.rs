//! QA-only binding from a completed root egui pass to the following swap.
//! This does not establish presentation, or that any particular card was drawn.
use egui::{Context, ViewportId};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Mark {
    frame: u64,
    pass: u64,
    index: usize,
}

impl Mark {
    fn read(ctx: &Context) -> Option<Self> {
        (ctx.viewport_id() == ViewportId::ROOT).then(|| Self {
            frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(),
            index: ctx.current_pass_index(),
        })
    }
}

#[derive(Clone, Default)]
struct Passes {
    depth: usize,
    open: Option<Mark>,
    complete: Option<Mark>,
}

impl Passes {
    fn begin(&mut self, mark: Option<Mark>) {
        self.complete = None;
        // A nested viewport invalidates the outer observation as well.
        self.open = if self.depth == 0 { mark } else { None };
        self.depth = self.depth.saturating_add(1);
    }

    fn end(&mut self, mark: Option<Mark>, discard: bool) {
        self.complete = if self.depth == 1 && !discard && self.open.take() == mark {
            mark
        } else {
            None
        };
        self.open = None;
        self.depth = self.depth.saturating_sub(1);
    }

    fn consume(&mut self, frame_count: u64, pass_count: u64) -> Option<u64> {
        let seen = self.complete.take()?;
        (self.depth == 0 && seen.frame.checked_add(1) == Some(frame_count)
            && seen.pass.checked_add(1) == Some(pass_count)).then_some(seen.pass)
    }
}

fn id() -> egui::Id { egui::Id::unique("qa-root-submission-pass") }

pub(super) fn install(ctx: &Context) {
    ctx.on_begin_pass("qa-root-begin", Arc::new(|ui| {
        let ctx = ui.ctx();
        let mark = Mark::read(ctx);
        ctx.data_mut(|data| data.get_temp_mut_or_default::<Passes>(id()).begin(mark));
    }));
    ctx.on_end_pass("qa-root-end", Arc::new(|ui| {
        let ctx = ui.ctx();
        let mark = Mark::read(ctx);
        let discarded = ctx.will_discard();
        ctx.data_mut(|data| data.get_temp_mut_or_default::<Passes>(id()).end(mark, discarded));
    }));
}

pub(super) fn take(ctx: &Context) -> Option<u64> {
    let frames = ctx.cumulative_frame_nr_for(ViewportId::ROOT);
    let passes = ctx.cumulative_pass_nr_for(ViewportId::ROOT);
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Passes>(id()).consume(frames, passes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w114_root_swap_tracks_only_the_retained_egui_paint_and_never_reuses_it() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        install(&ctx);
        assert_eq!(take(&ctx), None);
        let mut observed = Vec::new();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let c = ui.ctx();
            observed.push(c.cumulative_pass_nr());
            let first = c.current_pass_index() == 0;
            let color = if first { egui::Color32::RED } else { egui::Color32::GREEN };
            ui.painter().circle_filled(egui::pos2(10., 10.), 4., color);
            if first { c.request_discard("fixture relayout"); }
            assert_eq!(c.will_discard(), first);
            assert_eq!(take(c), None);
        });
        textures.finish(&mut out);
        assert_eq!(out.platform_output.num_completed_passes, 2);
        assert_eq!(observed.len(), 2);
        let colors: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Circle(c) => Some(c.fill),
            _ => None,
        }).collect();
        assert_eq!(colors, vec![egui::Color32::GREEN]);
        assert_eq!(take(&ctx), Some(observed[1]));
        assert_eq!(take(&ctx), None);
        // Logic-only ticks have no submit hook. They must not mint a new pass.
        let _ = ctx.run_logic(&Default::default(), |_| {});
        assert_eq!(take(&ctx), None);
        // If a paint was never swapped, a later paint replaces, not replays, it.
        let mut unsubmitted = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut unsubmitted);
        let mut next = None;
        let mut replacement = ctx.run_ui(Default::default(), |ui| next = Some(ui.ctx().cumulative_pass_nr()));
        textures.finish(&mut replacement);
        assert!(next.is_some());
        assert_eq!(take(&ctx), next);
    }

    #[test]
    fn w114_root_swap_rejects_nested_nonroot_discard_and_counter_mismatch() {
        let mut state = Passes::default();
        let mark = Some(Mark { frame: 4, pass: 12, index: 1 });
        for inner in [None, mark] {
            state.begin(mark);
            state.begin(inner);
            state.end(inner, false);
            state.end(mark, false);
            assert_eq!(state.consume(5, 13), None);
        }
        state.begin(None);
        state.end(None, false);
        assert_eq!(state.consume(5, 13), None);
        state.begin(mark);
        state.end(mark, true);
        assert_eq!(state.consume(5, 13), None);
        for (frame, pass) in [(6, 13), (5, 12), (5, 14)] {
            state.begin(mark);
            state.end(mark, false);
            assert_eq!(state.consume(frame, pass), None);
            assert_eq!(state.consume(5, 13), None);
        }
    }
}
