//! Query compositor counts once. Never sample the game, change its LUTs
//! or start a recurring monitoring job from the Performance page.
use super::{DrawerRows, Frame, qa_button, qa_caption, qa_id};
use crate::odin_sway::color::{self, Report};
use crate::bigpicture::color_pass::{ColorOutputObservation, DisplayColorSettings, scoped_color_feedback_for_wake};
use crate::odin_sway::feedback::{LiveDisplayFeedback, OutputSummary, Request, View};
use i18n::t;
use tokio::{sync::oneshot, task::JoinHandle};
use ui::icons;

// Both labels come from the very same expiring broker value. Raw signal
// can be SDR while an actual native/Auto mapping has already been applied.
fn current_color_labels(sampled: Option<LiveDisplayFeedback>) -> (String, String) {
    let observed = sampled.map(LiveDisplayFeedback::color_observation).unwrap_or_else(ColorOutputObservation::default);
    (observed.signaling_readout(), observed.mapping_readout())
}

// Color edits are scoped to the same passive, authenticated SDR output
// revision that Settings uses. Keep unmanaged fallback distinct from a
// managed sample which is missing, protected or no longer current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditOutput {
    Legacy { wake: u64 },
    Sdr { wake: u64, identity: (u64, u64) },
}

pub(super) fn edit_output() -> Option<EditOutput> {
    let wake_now = crate::odin_resume::recovery::global_wake_epoch;
    let wake = wake_now();
    let output = if let Some(identity) = crate::odin_sway::feedback::live_night_sdr_identity(wake) {
        EditOutput::Sdr { wake, identity }
    } else if scoped_color_feedback_for_wake(wake).is_some_and(|sample| !sample.managed) {
        EditOutput::Legacy { wake }
    } else {
        return None;
    };
    (wake_now() == wake).then_some(output)
}

pub(super) fn matching_edit_output(
    before: Option<EditOutput>, after: Option<EditOutput>,
) -> Option<EditOutput> {
    before.filter(|&output| after == Some(output))
}

// Validate the paint again at the consuming boundary, not merely at pointer
// release. A successful read of some other SDR output is not a renewal.
pub(super) fn current_readback<T: Eq>(painted: Option<T>, read: impl FnOnce() -> Option<T>) -> bool {
    painted.is_some_and(|shown| read() == Some(shown))
}

// Historical values are disclosure only. A lost or replaced scope deletes
// the old value and a recovered read never returns a historical marker.
fn historical_readback<S: Copy + Eq, T: Copy>(
    last: &mut Option<(S, T)>,
    scope: Option<S>,
    confirmed: Option<T>,
) -> Option<T> {
    let Some(scope) = scope else {
        *last = None;
        return None;
    };
    if let Some(confirmed) = confirmed {
        *last = Some((scope, confirmed));
        return None;
    }
    if last.is_some_and(|(owner, _)| owner != scope) {
        *last = None;
    }
    last.map(|(_, value)| value)
}

// The read-only requests belong to the menu's captured wake and live/demo
// surface. This is not a hardware/color application or connector lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReadScope {
    wake: u64,
    demo: bool,
}

// Signaling and mapping are one observation. Recheck their scope before
// projecting both: a connector, activation, or mapping can change without
// changing the wake. A normal flip on the same output is not a scope change.
fn same_color_labels_sample(before: LiveDisplayFeedback, after: LiveDisplayFeedback) -> bool {
    let target = |sample: LiveDisplayFeedback| {
        sample.output_flip.map(|flip| (flip.output_node, flip.activation))
    };
    let before_color = before.color_observation();
    let after_color = after.color_observation();
    target(before) == target(after)
        && before_color.managed == after_color.managed
        && before_color.hdr == after_color.hdr
        && before_color.mapping == after_color.mapping
}

fn sampled_labels(
    scope: ReadScope,
    mut sample: impl FnMut(u64) -> Option<LiveDisplayFeedback>,
    wake_now: impl FnOnce() -> u64,
) -> (u64, (String, String), bool) {
    let receipt = sample(scope.wake);
    let current = sample(scope.wake);
    let wake = wake_now();
    let settled = wake == scope.wake && match (receipt, current) {
        (Some(before), Some(after)) => same_color_labels_sample(before, after),
        (None, None) => true,
        _ => false,
    };
    (wake, current_color_labels(if settled { current } else { None }), settled)
}

struct ScopedRead<T> {
    scope: ReadScope,
    receiver: oneshot::Receiver<Option<T>>,
    task: JoinHandle<()>,
}

impl<T> ScopedRead<T> {
    fn poll(&mut self) -> Option<(ReadScope, Option<T>)> {
        match self.receiver.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => None,
            result => Some((self.scope, result.unwrap_or_default())),
        }
    }
}

impl<T> Drop for ScopedRead<T> {
    fn drop(&mut self) {
        // Receiver retirement is the authority boundary, even if the async
        // completion was already queued before abort took effect.
        self.task.abort();
    }
}

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<ScopedRead<Report>>,
    result: Option<Option<Report>>,
    requested: bool,
    demo: Option<bool>,
    counters: Option<ScopedRead<OutputSummary>>,
    snapshot: Option<View>,
    summary: Option<OutputSummary>,
    last_wake_epoch: u64,
    last_color_preference: Option<((egui::Id, EditOutput), DisplayColorSettings)>,
}

impl Panel {
    pub(super) fn historical_preference(
        &mut self,
        owner: egui::Id,
        output: Option<EditOutput>,
        confirmed: Option<DisplayColorSettings>,
    ) -> Option<DisplayColorSettings> {
        // The unmanaged path remains supported for input, but it does not
        // have an output identity with which to associate an old display read.
        let scope = output.filter(|proof| matches!(proof, EditOutput::Sdr { .. }))
            .map(|proof| (owner, proof));
        historical_readback(&mut self.last_color_preference, scope, confirmed)
    }

    pub(super) fn clear_historical_preference(&mut self) {
        self.last_color_preference = None;
    }

    // Even a stop and restart of the same game invalidates this menu window.
    pub(super) fn invalidate(&mut self) {
        self.invalidate_at(crate::odin_resume::recovery::global_wake_epoch());
    }

    fn invalidate_at(&mut self, wake_epoch: u64) {
        *self = Self::default();
        self.last_wake_epoch = wake_epoch;
        self.requested = true;
    }

    /// Clear stale compositor feedback on system wake while keeping the panel
    /// eligible for one fresh `read_summary()` query on the next `before()`.
    pub(super) fn reset_for_wake(&mut self, wake_epoch: u64) {
        *self = Self::default();
        self.last_wake_epoch = wake_epoch;
        self.requested = false;
    }

    /// Abort any stale compositor feedback task and allow a fresh one-shot
    /// query whenever the process-wide wake epoch advances.
    pub(super) fn sync_wake_epoch(&mut self, wake_epoch: u64) -> bool {
        if wake_epoch != self.last_wake_epoch {
            self.reset_for_wake(wake_epoch);
            true
        } else {
            false
        }
    }

    pub(super) fn clear_check(&mut self) {
        self.clear_historical_preference();
        self.result = None;
        self.pending = None;
    }

    pub(super) fn enter(&mut self, demo: bool) {
        self.prepare_view(demo, crate::odin_resume::recovery::global_wake_epoch());
    }

    fn prepare_view(&mut self, demo: bool, wake: u64) -> ReadScope {
        // A wake reset removes the old surface flag. Rebind the actual
        // current surface after resetting, before admitting any reply.
        self.sync_wake_epoch(wake);
        if self.demo.is_some_and(|old| old != demo) {
            self.invalidate_at(wake);
        }
        self.demo = Some(demo);
        ReadScope { wake, demo }
    }

    fn poll_summary(&mut self, demo: bool, wake_now: impl FnOnce() -> u64) -> ReadScope {
        let reply = self.counters.as_mut().and_then(ScopedRead::poll);
        // Read the real epoch after draining the channel, not only before
        // it. A wake can retire an already-delivered old result mid-pass.
        let current = self.prepare_view(demo, wake_now());
        if let Some((scope, summary)) = reply {
            self.counters = None;
            if scope == current {
                self.record_before_menu(summary);
            }
        } else if self.counters.as_ref().is_some_and(|read| read.scope != current) {
            self.counters = None;
        }
        current
    }

    fn poll_check(&mut self, demo: bool, wake_now: impl FnOnce() -> u64) -> ReadScope {
        let reply = self.pending.as_mut().and_then(ScopedRead::poll);
        let current = self.prepare_view(demo, wake_now());
        if let Some((scope, report)) = reply {
            self.pending = None;
            if scope == current {
                self.result = Some(report);
            }
        } else if self.pending.as_ref().is_some_and(|read| read.scope != current) {
            self.pending = None;
        }
        current
    }

    /// Before-menu receipt readiness is not a current output observation.
    /// Keep the actual one-shot result for the explicitly historical note,
    /// including a valid summary without frame counters.
    pub(super) fn before_menu_ready(&self) -> bool {
        self.summary.is_some()
    }

    pub(super) fn summary(&self) -> Option<&OutputSummary> {
        // PerfStatus consumes this as current topology/refresh/HDR/scanout.
        // The one-shot before-menu result carries no current output/wake
        // generation witness after a mode/connector change in an open QAM.
        // Real diagnostics use their independent current readbacks; only the
        // isolated demo may project a recorded sample into the status row.
        if self.demo == Some(true) { self.summary.as_ref() } else { None }
    }

    pub(super) fn report(&self) -> Option<&Report> {
        // PerfStatus merges this into the selected output's live row.
        // --color-caps describes the built-in panel, not the active connector
        // or its mode generation. Keep live inventory in the "Last check"
        // section instead of labeling another output capable or unsupported.
        if self.demo == Some(true) {
            self.result.as_ref().and_then(|r| r.as_ref())
        } else {
            None
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self.result {
            Some(Some(_)) => "capabilities",
            Some(None) => "unavailable",
            None if self.snapshot.is_some_and(|v| matches!(v, View::Virtual(_))) => "before-menu",
            None => "performance",
        }
    }
    fn record_before_menu(&mut self, mut summary: Option<OutputSummary>) {
        // These counters describe the two seconds before opening the menu.
        // They can belong to a now-retired output. Never publish as live
        // HDR/scanout protection; only the scoped feedback broker may do so.
        self.snapshot = summary.as_ref().and_then(|s| s.view);
        // Keep the raw historical receipt separate from live PerfStatus.
        // Even within the old receipt, live HDR is not established.
        if self.demo != Some(true)
            && let Some(summary) = &mut summary
        {
            summary.hdr = None;
        }
        self.summary = summary;
        self.counters = None;
    }

    pub(super) fn before(&mut self, rows: &mut DrawerRows<'_>, frame: &Frame<'_>) {
        let scope = self.prepare_view(frame.app.demo, crate::odin_resume::recovery::global_wake_epoch());
        if !self.requested {
            self.requested = true;
            if let Some(request) = Request::detect(frame.app.demo) {
                let (tx, rx) = oneshot::channel();
                let ctx = rows.ui.ctx().clone();
                let task = frame.app._rt.spawn(async move {
                    if tx.send(request.read_summary().await).is_ok() {
                        ctx.request_repaint();
                    }
                });
                self.counters = Some(ScopedRead { scope, receiver: rx, task });
            }
        }
        let current = self.poll_summary(frame.app.demo, crate::odin_resume::recovery::global_wake_epoch);
        if current != scope {
            // A mid-pass wake retired the old receiver before a new query
            // could be started. One repaint permits the new one-shot read.
            rows.ui.ctx().request_repaint();
        }
        let Some(snapshot) = self.snapshot else { return };
        qa_caption(rows, t!("Before opening the menu · Last 2 s"));
        match snapshot {
            View::NoFrames => rows.note(t!("No recent display frames.")),
            View::Virtual(frames) => rows.note(&t!(
                "Virtual display · {frames} frames, no panel measurement",
                frames = frames
            )),
            View::Incomplete => rows.note(t!("Hardware feedback incomplete. Direct scanout is unconfirmed.")),
            View::Output { frames, confirmed } => rows.note(&t!(
                "Internal panel · {confirmed} of {frames} frames scanned out directly",
                confirmed = confirmed,
                frames = frames
            )),
        }
        rows.separator();
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, frame: &Frame<'_>) {
        rows.separator();
        qa_caption(rows, t!("Direct scanout and color"));
        let painted_scope = self.poll_check(frame.app.demo, crate::odin_resume::recovery::global_wake_epoch);
        if !frame.app.demo {
            let (wake, (signaling, mapping), settled) = sampled_labels(painted_scope,
                scoped_color_feedback_for_wake, crate::odin_resume::recovery::global_wake_epoch);
            rows.note(&signaling);
            rows.note(&mapping);
            if wake != painted_scope.wake {
                self.prepare_view(frame.app.demo, wake);
                rows.ui.ctx().request_repaint();
                return;
            }
            if !settled {
                rows.ui.ctx().request_repaint();
            }
        }
        if self.pending.is_some() {
            rows.note(t!("Reading display capabilities…"));
        }
        if let Some(result) = &self.result {
            if frame.app.demo {
                rows.note(t!("Recorded sample · No access to the physical display."));
            } else if result.is_some() {
                rows.note(t!("Last check · Internal panel"));
            }
            match result {
                Some(r) => {
                    rows.note(if r.hdr_metadata_property {
                        t!("HDR metadata property detected. HDR status unknown.")
                    } else {
                        t!("HDR metadata property unconfirmed. HDR status unknown.")
                    });
                    if r.plane_color_api {
                        rows.note(&t!(
                            "Color LUTs · {primary} primary · {overlay} overlay",
                            primary = r.primary,
                            overlay = r.overlay
                        ));
                        rows.note(&t!(
                            "LUT-capable primary planes advertising 270° · AR24 × {argb} · XR24 × {xrgb}",
                            argb = r.rotated_argb,
                            xrgb = r.rotated_xrgb
                        ));
                    } else {
                        rows.note(t!("Per-plane color query unavailable. LUT support unknown."));
                    }
                    rows.note(t!("Hardware capabilities only. Direct scanout and Auto HDR need separate verification."));
                }
                None if frame.app.demo => rows.note(t!("Could not read the recorded sample.")),
                None => rows.note(t!("Could not read the internal panel. No display settings were changed.")),
            }
            if !frame.app.demo {
                // Configuration is not an applied output mode or a
                // calibrated brightness reading. The local inventory and
                // before-menu output have no common generation to join.
                if color::dsi_hdr_requested() {
                    rows.note(t!("DSI-1 HDR experiment: 650 nits configured; panel brightness and scanout are not verified."));
                }
                let framegen = super::framegen_status::detect_framegen_live();
                if matches!(framegen.state, super::framegen_status::FrameGenState::Unavailable) {
                    rows.note(&super::framegen_status::format_framegen_summary(&framegen));
                }
            }
        }
        if qa_button(
            rows,
            qa_id("plane-check"),
            icons::MONITOR,
            t!("Check the internal panel"),
            t!("Read only"),
            false,
        ) && self.pending.is_none()
        {
            let scope = self.prepare_view(frame.app.demo, crate::odin_resume::recovery::global_wake_epoch());
            if scope != painted_scope {
                // The press belonged to the retired diagnostics paint.
                // Only a fresh choice on the new surface starts a read.
                rows.ui.ctx().request_repaint();
                return;
            }
            let (tx, rx) = oneshot::channel();
            let ctx = rows.ui.ctx().clone();
            let demo = frame.app.demo;
            let task = frame.app._rt.spawn(async move {
                let report = if demo {
                    tokio::task::spawn_blocking(color::sample).await.unwrap_or_default()
                } else {
                    color::read().await
                };
                if tx.send(report).is_ok() {
                    ctx.request_repaint();
                }
            });
            self.pending = Some(ScopedRead { scope, receiver: rx, task });
            self.result = None;
            rows.ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m43c_color_final_readback_rejects_changed_output_and_night_boundary() {
        let a = EditOutput::Sdr { wake: 7, identity: (11, 3) };
        let b = EditOutput::Sdr { wake: 7, identity: (12, 4) };
        assert_eq!(matching_edit_output(Some(a), Some(a)), Some(a)); // pointer release
        assert!(!current_readback(Some(a), || Some(b))); // refresh/replace, still SDR
        assert!(!current_readback(Some(a), || None)); // pending/failed or HDR
        assert!(!current_readback(None, || Some(a))); // not a fresh gesture
        assert!(current_readback(Some(b), || Some(b)));
        assert!(!current_readback(Some((a, true, 300)), || Some((a, false, 300))));
        assert!(!current_readback(Some((a, false, 300)), || Some((a, false, 480))));
        assert!(current_readback(Some((a, false, 480)), || Some((a, false, 480))));
    }

    #[test]
    fn m43c_color_history_discloses_only_same_confirmed_scope_and_retires_on_loss() {
        let mut last = None;
        let a = (1, EditOutput::Sdr { wake: 7, identity: (11, 3) });
        let b = (1, EditOutput::Sdr { wake: 7, identity: (12, 4) });
        let other_owner = (2, b.1);
        assert_eq!(historical_readback(&mut last, Some(a), Some(5100)), None);
        assert_eq!(historical_readback(&mut last, Some(a), None), Some(5100));
        assert_eq!(historical_readback(&mut last, Some(b), None), None);
        assert_eq!(historical_readback(&mut last, Some(a), None), None);
        assert_eq!(historical_readback(&mut last, Some(b), Some(6300)), None);
        assert_eq!(historical_readback(&mut last, Some(other_owner), None), None);
        assert_eq!(historical_readback(&mut last, Some(b), Some(6100)), None);
        assert_eq!(historical_readback(&mut last, None, None), None);
        assert_eq!(historical_readback(&mut last, Some(b), None), None);
        assert_eq!(historical_readback(&mut last, Some(b), Some(4500)), None);
        assert_eq!(historical_readback(&mut last, Some(b), None), Some(4500));
    }

    #[test]
    fn w53_qam_color_historical_receipts_stay_with_the_painted_panel_after_cancel() {
        let mut qam = Panel::default();
        let mut companion = Panel::default();
        let owner = egui::Id::unique(("color drawer", 1));
        let other = egui::Id::unique(("color drawer", 2));
        let live = EditOutput::Sdr { wake: 12, identity: (40, 3) };
        let replacement = EditOutput::Sdr { wake: 12, identity: (40, 4) };

        let mut saved = DisplayColorSettings::default();
        saved.set_temperature_k(5400);
        saved.set_vibrancy(1.35);
        let mut latest = saved;
        latest.set_temperature_k(7100);
        latest.set_vibrancy(0.8);
        qam.prepare_view(false, 12);
        companion.prepare_view(false, 12);
        assert_eq!(qam.historical_preference(owner, Some(live), Some(saved)), None);
        assert_eq!(qam.historical_preference(owner, Some(live), None), Some(saved));

        // A second surface may open on the same output before its own
        // confirmed read is available. Do not borrow the other drawer's note.
        assert_eq!(companion.historical_preference(other, Some(live), None), None);
        assert_eq!(companion.historical_preference(other, Some(live), Some(latest)), None);

        // Returning from Performance clears the native panel's history even
        // when its next opening has the same output, wake and owner identity.
        qam.clear_check();
        qam.prepare_view(false, 12);
        assert_eq!(qam.historical_preference(owner, Some(live), None), None);
        assert_eq!(companion.historical_preference(other, Some(live), None), Some(latest));

        // The next confirmed receipt can update its own note but must not
        // become history until fresh readback is unavailable again.
        assert_eq!(qam.historical_preference(owner, Some(live), Some(latest)), None);
        assert_eq!(qam.historical_preference(owner, Some(live), None), Some(latest));

        assert!(!current_readback(Some(live), || Some(replacement)));
        assert_eq!(qam.historical_preference(owner, Some(replacement), None), None);
        assert_eq!(qam.historical_preference(owner, Some(live), None), None);
        assert!(current_readback(Some(replacement), || Some(replacement)));
        assert_eq!(qam.historical_preference(owner, Some(replacement), Some(saved)), None);
        assert_eq!(qam.historical_preference(owner, Some(replacement), None), Some(saved));
    }

    #[test]
    fn m51w_qam_alternating_drawer_retains_confirmed_plan_not_late_output_history() {
        use crate::bigpicture::color_pass::{
            ColorPassPlan, ColorPreset, DisplayColorEngine, evaluate_color_pipeline_for_scanout,
        };

        // Same unchanged synthetic preference/game preset throughout the
        // Guide/QAM round-trip. The historical disclosure is not the engine.
        let mut root = DisplayColorEngine::default();
        root.settings.apply_preset(ColorPreset::Custom);
        root.settings.set_vibrancy(1.35);
        root.settings.set_temperature_k(5400);
        let confirmed = root.settings;
        let effective = root.to_pass_params(true, 0.42).with_confirmed_night_target(4900);
        let software = evaluate_color_pipeline_for_scanout(&effective, false, false, false);
        let hardware = evaluate_color_pipeline_for_scanout(&effective, false, true, false);
        assert!(matches!(software, ColorPassPlan::Tier2ViewportOverlay { .. }));
        assert!(matches!(hardware, ColorPassPlan::Tier1DrmCtm { .. }));
        let assert_unchanged = |engine: &DisplayColorEngine| {
            let params = engine.to_pass_params(true, 0.42).with_confirmed_night_target(4900);
            assert_eq!(params, effective);
            assert_eq!(evaluate_color_pipeline_for_scanout(&params, false, false, false), software);
            assert_eq!(evaluate_color_pipeline_for_scanout(&params, false, true, false), hardware);
            assert_eq!(evaluate_color_pipeline_for_scanout(&params, true, true, false), ColorPassPlan::BypassedForHdr);
            assert_eq!(evaluate_color_pipeline_for_scanout(&params, false, false, true), ColorPassPlan::BypassedForDirectScanout);
            assert_eq!(engine.settings, confirmed);
        };

        let mut qam = Panel::default();
        let first = egui::Id::unique(("same game", "qam", 1));
        let returned = egui::Id::unique(("same game", "qam", 2));
        let dsi = EditOutput::Sdr { wake: 12, identity: (10, 21) };
        let hdmi = EditOutput::Sdr { wake: 12, identity: (11, 22) };
        let dsi_again = EditOutput::Sdr { wake: 12, identity: (12, 23) };
        // QAM -> close -> Guide -> focus return -> QAM while DSI is current.
        qam.prepare_view(false, 12);
        assert_eq!(qam.historical_preference(first, Some(dsi), Some(confirmed)), None);
        assert_eq!(qam.historical_preference(first, Some(dsi), None), Some(confirmed));
        assert_unchanged(&root);
        qam.clear_check();
        qam.invalidate_at(12);
        assert_unchanged(&root);
        qam.prepare_view(false, 12);
        assert_eq!(qam.historical_preference(returned, Some(dsi), None), None);
        assert_eq!(qam.historical_preference(returned, Some(dsi), Some(confirmed)), None);
        assert_unchanged(&root);

        // While QAM reads, the active output changes, but wake and SDR
        // eligibility alone do not change. A late old read is deliberately
        // different from the preference; use the production two-sample gate.
        let mut late = confirmed;
        late.set_temperature_k(8200);
        late.set_vibrancy(0.65);
        assert_ne!(late, confirmed);
        let retired = matching_edit_output(Some(dsi), Some(hdmi));
        assert_eq!(retired, None);
        assert_eq!(qam.historical_preference(returned, retired, Some(late)), None);
        assert!(!current_readback(Some(dsi), || Some(hdmi)));
        assert_eq!(qam.historical_preference(returned, Some(hdmi), None), None);
        assert_unchanged(&root);
        assert_eq!(qam.historical_preference(returned, Some(hdmi), Some(confirmed)), None);

        // A real return to DSI carries a new output observation generation,
        // not either old DSI/HDMI historical receipt.
        let retired = matching_edit_output(Some(hdmi), Some(dsi_again));
        assert_eq!(qam.historical_preference(returned, retired, Some(late)), None);
        assert_eq!(qam.historical_preference(returned, Some(dsi_again), None), None);
        assert!(current_readback(Some(dsi_again), || Some(dsi_again)));
        assert_eq!(qam.historical_preference(returned, Some(dsi_again), Some(confirmed)), None);
        assert_eq!(qam.historical_preference(returned, Some(dsi_again), None), Some(confirmed));
        assert_unchanged(&root);
    }

    #[test]
    fn dsi_request_requires_both_exact_values() {
        for gate in [None, Some("0"), Some("true"), Some("01")] {
            assert!(!color::dsi_hdr_configured(gate, Some("650")));
        }
        for peak in [None, Some("0"), Some("650.0"), Some("1000")] {
            assert!(!color::dsi_hdr_configured(Some("1"), peak));
        }
        assert!(color::dsi_hdr_configured(Some("1"), Some("650")));
    }

    fn summary_of(connector: &str, hdr: bool) -> OutputSummary {
        OutputSummary {
            view: Some(View::Output { frames: 60, confirmed: 54 }),
            internal_active: connector == "DSI-1",
            external_active: connector != "DSI-1",
            virtual_active: false,
            active_connector: Some(connector.into()),
            refresh_mhz: Some(120_000),
            hdr: Some(hdr),
        }
    }

    fn panel_report() -> Report {
        Report {
            primary: 1, overlay: 0, rotated_argb: 1, rotated_xrgb: 1,
            plane_color_api: true, hdr_metadata_property: true, crtc_lut: false,
        }
    }

    #[test]
    fn w52_qam_actual_mapping_and_signal_remain_separate_on_the_same_receipt() {
        use crate::odin_sway::feedback::DsiAppliedMode;
        for (mode, raw, expected_mapping) in [
            (DsiAppliedMode::NativePq, false, format!("{} PQ", t!("Native"))),
            (DsiAppliedMode::Auto, false, format!("{} HDR", t!("Auto"))),
            (DsiAppliedMode::StandardPq, true, "HDR10 (PQ)".to_owned()),
        ] {
            let sample = LiveDisplayFeedback { managed: true, hdr: Some(raw),
                dsi_applied: Some(mode), ..Default::default() };
            let (signaling, mapping) = current_color_labels(Some(sample));
            assert_eq!(signaling, format!("{} · {}", t!("HDR signaling"), if raw { t!("HDR on") } else { t!("SDR") }));
            assert_eq!(mapping, format!("{} · {expected_mapping}", t!("Applied color mapping")));
            let expired = LiveDisplayFeedback { dsi_applied: None, dsi_mapping_unconfirmed: true, ..sample };
            let (same_signal, not_confirmed) = current_color_labels(Some(expired));
            assert_eq!(same_signal, signaling);
            assert_eq!(not_confirmed, format!("{} · {}", t!("Applied color mapping"), t!("Unknown")));
        }
    }

    #[test]
    fn w52_qam_reopen_samples_only_current_mapping_and_rejects_midpaint_retired_wake() {
        use crate::odin_sway::feedback::DsiAppliedMode;
        let old = LiveDisplayFeedback { managed: true, hdr: Some(false),
            dsi_applied: Some(DsiAppliedMode::Auto), ..Default::default() };
        let new = LiveDisplayFeedback { managed: true, hdr: Some(true),
            dsi_applied: Some(DsiAppliedMode::StandardPq), ..Default::default() };
        let mut panel = Panel::default();
        let first = panel.prepare_view(false, 7);
        panel.record_before_menu(Some(summary_of("DSI-1", false)));
        assert_eq!(sampled_labels(first, |w| { assert_eq!(w, 7); Some(old) }, || 7).1,
            current_color_labels(Some(old)));
        panel.clear_check();
        panel.invalidate_at(7);
        let reopened = panel.prepare_view(false, 7);
        assert!(panel.summary().is_none() && panel.report().is_none());
        assert_eq!(sampled_labels(reopened, |_| Some(new), || 7).1,
            current_color_labels(Some(new)));
        let (wake, labels, settled) = sampled_labels(reopened, |_| Some(new), || 8);
        assert_eq!(wake, 8);
        assert!(!settled);
        assert_eq!(labels, current_color_labels(None));
        let fresh = panel.prepare_view(false, 8);
        assert_eq!(sampled_labels(fresh, |_| Some(new), || 8).1,
            current_color_labels(Some(new)));
    }

    #[test]
    fn m42v_qam_same_wake_reopen_retires_old_color_labels_but_not_new_flips() {
        use crate::odin_sway::feedback::{DrmOutputFlip, DsiAppliedMode};
        let old_flip = DrmOutputFlip { output_node: 1, activation: 7, commit_seq: 22,
            present_ns: 100, asynchronous: false };
        let old = LiveDisplayFeedback { managed: true, hdr: Some(false),
            output_flip: Some(old_flip), ..Default::default() };
        let replaced = LiveDisplayFeedback {
            output_flip: Some(DrmOutputFlip { output_node: 2, ..old_flip }), ..old
        };
        let hdr = LiveDisplayFeedback { dsi_applied: Some(DsiAppliedMode::Auto), ..replaced };
        let unconfirmed = LiveDisplayFeedback { managed: true, ..Default::default() };
        let advanced_flip = LiveDisplayFeedback {
            output_flip: Some(DrmOutputFlip { commit_seq: 23, present_ns: 110, ..old_flip }), ..old
        };
        let mut panel = Panel::default();
        panel.prepare_view(false, 9);
        panel.invalidate_at(9);
        let reopened = panel.prepare_view(false, 9);
        let paint = |before, after| {
            let mut reads = [before, after].into_iter();
            sampled_labels(reopened, |wake| {
                assert_eq!(wake, 9);
                reads.next().unwrap()
            }, || 9)
        };

        for (before, after) in [(old, replaced), (replaced, hdr), (hdr, unconfirmed)] {
            assert_eq!(paint(Some(before), Some(after)), (9, current_color_labels(None), false));
        }
        assert_eq!(paint(Some(hdr), None), (9, current_color_labels(None), false));
        assert_eq!(paint(Some(old), Some(advanced_flip)), (9, current_color_labels(Some(old)), true));
        assert_eq!(paint(Some(hdr), Some(hdr)), (9, current_color_labels(Some(hdr)), true));
    }

    #[test]
    fn w39_active_hdr_readout_keeps_unknown_distinct_from_confirmed_sdr() {
        for signal in [None, Some(true), Some(false)] {
            let sample = LiveDisplayFeedback { hdr: signal, managed: true, ..Default::default() };
            let (raw, mapping) = current_color_labels(Some(sample));
            let expected = match signal { None => t!("Unknown"), Some(true) => t!("HDR on"), Some(false) => t!("SDR") };
            assert_eq!(raw, format!("{} · {expected}", t!("HDR signaling")));
            assert_eq!(mapping, format!("{} · {}", t!("Applied color mapping"), t!("Unknown")));
        }
        assert_eq!(current_color_labels(None), current_color_labels(Some(LiveDisplayFeedback::default())));
    }

    #[test]
    fn w39_before_menu_hdr_never_overwrites_current_output_status() {
        let mut panel = Panel::default();
        panel.enter(false);
        panel.record_before_menu(Some(summary_of("HDMI-A-1", true)));
        assert!(matches!(panel.snapshot, Some(View::Output { frames: 60, confirmed: 54 })));
        assert!(panel.before_menu_ready());
        // No stale connector, refresh, scanout or HDR may flow into the
        // separate current display status; the historical note still has it.
        assert!(panel.summary().is_none());
        panel.record_before_menu(Some(summary_of("DSI-1", false)));
        assert!(panel.before_menu_ready() && panel.summary().is_none());
        assert!(matches!(panel.snapshot, Some(View::Output { frames: 60, confirmed: 54 })));
        panel.record_before_menu(None);
        assert!(!panel.before_menu_ready() && panel.snapshot.is_none() && panel.summary().is_none());
    }

    #[test]
    fn w51_before_menu_receipt_without_counters_is_ready_but_never_live() {
        let mut panel = Panel::default();
        panel.enter(false);
        let mut historical=summary_of("HDMI-A-1",true);
        historical.view=None;
        panel.record_before_menu(Some(historical.clone()));
        assert!(panel.before_menu_ready());
        assert!(panel.snapshot.is_none() && panel.summary().is_none());

        // A wake revokes readiness, and a recorded demo sample remains
        // explicitly available to its own isolated telemetry surface.
        panel.reset_for_wake(14);
        assert!(!panel.before_menu_ready() && panel.summary().is_none());
        panel.enter(true);
        panel.record_before_menu(Some(historical.clone()));
        assert!(panel.before_menu_ready());
        assert_eq!(panel.summary(),Some(&historical));
        panel.enter(false);
        assert!(!panel.before_menu_ready() && panel.summary().is_none());
    }

    #[test]
    fn w39_internal_inventory_is_not_current_output_capability_even_after_reentry() {
        let mut panel = Panel::default();
        panel.enter(false);
        panel.record_before_menu(Some(summary_of("HDMI-A-1", true)));
        panel.result = Some(Some(panel_report()));
        assert!(panel.result.as_ref().unwrap().is_some());
        assert!(panel.report().is_none());

        panel.enter(true);
        assert!(panel.result.is_none());
        panel.result = Some(Some(panel_report()));
        assert!(panel.report().is_some()); // isolated fixture only
        panel.enter(false);
        assert!(panel.result.is_none() && panel.report().is_none());
    }

    #[test]
    fn wake_epoch_rollover_aborts_stale_counters_and_resets_requested() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _guard = rt.enter();

        let mut panel = Panel::default();
        panel.requested = true;
        panel.last_wake_epoch = 2;
        panel.result = Some(None);
        panel.snapshot = Some(View::Incomplete);
        let (_tx, rx) = oneshot::channel();
        let task = rt.spawn(async {
            std::future::pending::<()>().await;
        });
        panel.counters = Some(ScopedRead { scope: ReadScope { wake: 2, demo: false }, receiver: rx, task });
        let (caps_tx, caps_rx) = oneshot::channel();
        let caps_task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: ReadScope { wake: 2, demo: false }, receiver: caps_rx, task: caps_task });

        // Same wake epoch is a no-op: no recurring refresh.
        assert!(!panel.sync_wake_epoch(2));
        assert!(panel.requested);
        assert!(panel.counters.is_some());

        // Advancing wake epoch aborts stale counters, clears requested, and records new epoch.
        assert!(panel.sync_wake_epoch(3));
        assert!(!panel.requested);
        assert_eq!(panel.last_wake_epoch, 3);
        assert!(panel.counters.is_none());
        assert!(panel.pending.is_none());
        assert!(caps_tx.send(Some(panel_report())).is_err());
        assert!(panel.result.is_none());
        assert!(panel.snapshot.is_none());

        // Subsequent calls at the new epoch stay idle once requested again.
        panel.requested = true;
        assert!(!panel.sync_wake_epoch(3));
        assert!(panel.requested);
    }

    #[test]
    fn w52_color_replies_recheck_the_real_wake_after_channel_drain() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let mut panel = Panel::default();
        let old = panel.prepare_view(true, 10);
        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.counters = Some(ScopedRead { scope: old, receiver, task });
        panel.requested = true;
        assert!(tx.send(Some(summary_of("DSI-1", true))).is_ok());
        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: old, receiver, task });
        assert!(tx.send(Some(panel_report())).is_ok());

        // The old message was already delivered before the epoch changed.
        // The after-drain witness wins and keeps the actual demo binding.
        let current = panel.poll_summary(true, || 11);
        assert_eq!(current, ReadScope { wake: 11, demo: true });
        assert_eq!(panel.demo, Some(true));
        assert!(panel.summary.is_none() && panel.snapshot.is_none() && panel.result.is_none());
        assert!(panel.counters.is_none() && panel.pending.is_none());
        assert!(!panel.requested, "next paint may request exactly one fresh summary");

        let fresh = summary_of("HDMI-A-1", false);
        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.counters = Some(ScopedRead { scope: current, receiver, task });
        panel.requested = true;
        assert!(tx.send(Some(fresh.clone())).is_ok());
        assert_eq!(panel.poll_summary(true, || 11), current);
        assert_eq!(panel.summary.as_ref(), Some(&fresh), "the fresh demo keeps its actual sampled HDR bit");
        assert_eq!(panel.demo, Some(true));

        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: current, receiver, task });
        assert!(tx.send(Some(panel_report())).is_ok());
        assert_eq!(panel.poll_check(true, || 12), ReadScope { wake: 12, demo: true });
        assert!(panel.result.is_none() && panel.pending.is_none() && panel.summary.is_none());
    }

    #[test]
    fn w52_color_leave_and_surface_switch_retire_only_owned_requests() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let mut panel = Panel::default();
        let live = panel.prepare_view(false, 21);
        let (old_tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: live, receiver, task });
        panel.clear_check(); // production leave-section/close-check path
        assert!(old_tx.send(Some(panel_report())).is_err());

        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: live, receiver, task });
        assert!(tx.send(Some(panel_report())).is_ok());
        let demo = panel.poll_check(true, || 21);
        assert_eq!(demo, ReadScope { wake: 21, demo: true });
        assert!(panel.result.is_none() && panel.pending.is_none());
        let (tx, receiver) = oneshot::channel();
        let task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some(ScopedRead { scope: demo, receiver, task });
        assert!(tx.send(Some(panel_report())).is_ok());
        assert_eq!(panel.poll_check(true, || 21), demo);
        assert!(matches!(panel.result, Some(Some(_))), "fresh exact-surface read remains usable");
        panel.clear_check();
        assert!(panel.result.is_none());
    }

    #[test]
    fn reset_for_wake_clears_stale_feedback_and_stays_idempotent_for_next_before() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _guard = rt.enter();

        let mut panel = Panel::default();
        panel.requested = true;
        panel.last_wake_epoch = 2;
        panel.summary = Some(OutputSummary {
            view: Some(View::Output { frames: 60, confirmed: 60 }),
            internal_active: true,
            external_active: false,
            virtual_active: false,
            active_connector: Some("DSI-1".into()),
            refresh_mhz: Some(120_000),
            hdr: Some(false),
        });
        panel.snapshot = Some(View::Output { frames: 60, confirmed: 60 });
        let (_tx, rx) = oneshot::channel();
        let task = rt.spawn(async {
            std::future::pending::<()>().await;
        });
        panel.counters = Some(ScopedRead { scope: ReadScope { wake: 2, demo: false }, receiver: rx, task });

        panel.reset_for_wake(3);
        assert!(panel.summary.is_none());
        assert!(panel.snapshot.is_none());
        assert!(panel.counters.is_none());
        assert_eq!(panel.last_wake_epoch, 3);
        assert!(!panel.requested, "reset_for_wake must leave requested=false so before() fires one fresh query");

        // Subsequent sync_wake_epoch(3) in before() is an idempotent no-op and preserves requested=false.
        assert!(!panel.sync_wake_epoch(3));
        assert!(!panel.requested);

        // Once before() dispatches the fresh query, sync_wake_epoch(3) stays idle.
        panel.requested = true;
        assert!(!panel.sync_wake_epoch(3));
        assert!(panel.requested);
    }

    #[test]
    fn m53z_alternating_drawers_wake_and_output_never_reuse_global_color_receipt() {
        use crate::odin_sway::feedback::{DrmOutputFlip, DsiAppliedMode};
        use crate::bigpicture::color_pass::{DisplayColorEngine, ColorPassPlan,
            evaluate_color_pipeline_for_scanout};
        let engine = DisplayColorEngine::default();
        let prefs = engine.settings;
        let grade = engine.to_pass_params(true, 0.7).with_confirmed_night_target(3400);
        let plan = evaluate_color_pipeline_for_scanout(&grade, false, false, false);
        assert!(matches!(plan, ColorPassPlan::Tier2ViewportOverlay { .. }));
        let mut panels = [Panel::default(), Panel::default()];
        // The actual QAM edit witness uses observed_generation/revision,
        // distinct from the output node/activation of a flip in labels.
        let owners = [egui::Id::unique(("Guide", 7)), egui::Id::unique(("QAM", 7))];
        let edit_old = EditOutput::Sdr { wake: 17, identity: (51, 4) };
        let edit_new = EditOutput::Sdr { wake: 18, identity: (52, 5) };
        let flip = DrmOutputFlip { output_node: 3, activation: 40, commit_seq: 1,
            present_ns: 1, asynchronous: false };
        let old = LiveDisplayFeedback { managed: true, hdr: Some(false), direct_scanout: Some(false),
            output_flip: Some(flip), ..Default::default() };
        let hdr = LiveDisplayFeedback { output_flip: Some(DrmOutputFlip { output_node: 4,
            activation: 41, ..flip }), hdr: Some(false), dsi_applied: Some(DsiAppliedMode::Auto), ..old };
        for i in [0, 1, 0, 1] {
            let scope = panels[i].prepare_view(false, 17);
            assert!(sampled_labels(scope, |_| Some(old), || 17).2);
            assert_eq!(panels[i].historical_preference(owners[i], Some(edit_old), Some(prefs)), None);
            assert_eq!(panels[i].historical_preference(owners[i], Some(edit_old), None), Some(prefs));
            panels[i].clear_check();
        }
        // Same raw SDR signal on the new mapped-HDR output is not the old
        // grade. A retired wake's completed receipt cannot seed either UI.
        let mut late = [Some(old), Some(hdr)].into_iter();
        let scope = panels[0].prepare_view(false, 17);
        assert_eq!(sampled_labels(scope, |_| late.next().unwrap(), || 18),
            (18, current_color_labels(None), false));
        assert!(!current_readback(Some(edit_old), || Some(edit_new)));
        for (i, p) in panels.iter_mut().enumerate() {
            let scope = p.prepare_view(false, 18);
            assert_eq!(p.historical_preference(owners[i], Some(edit_new), None), None);
            assert_eq!(sampled_labels(scope, |_| Some(hdr), || 18).1, current_color_labels(Some(hdr)));
            assert!(p.summary().is_none());
            assert!(!current_readback(Some(edit_old), || Some(edit_new)));
        }
        assert_eq!(evaluate_color_pipeline_for_scanout(&grade, hdr.color_observation().hdr_protected(false, false),
            false, false), ColorPassPlan::BypassedForHdr);
        assert_eq!(engine.settings, prefs, "drawer/readback must not modify the global preference");
        assert_eq!(engine.to_pass_params(true, 0.7).with_confirmed_night_target(3400), grade);
    }

    #[test]
    fn m56i_qam_legacy_boosted_receipt_cancel_and_hdr_return_preserve_single_basic_grade() {
        use crate::bigpicture::color_pass::{
            ColorGamutProfile, ColorPassPlan, ColorPreset, DisplayColorEngine,
            evaluate_color_pipeline_for_scanout,
        };
        use crate::odin_sway::feedback::{DrmOutputFlip, DsiAppliedMode};

        // A legacy Boosted receipt is deliberately not its UI projection.
        // The historical note must keep the exact persistent bytes/values;
        // projecting 1.15 for the controls must not silently normalize the
        // receipt or scale the preset a second time in the color pass.
        let mut root = DisplayColorEngine::default();
        root.settings.set_vibrancy(1.4);
        root.settings.set_temperature_k(5700);
        root.settings.apply_preset(ColorPreset::Boosted);
        root.settings.vibrancy = 1.25;
        let confirmed = root.settings;
        let shown = confirmed.for_controls();
        assert_eq!(shown.preset, ColorPreset::Boosted);
        assert_eq!(shown.vibrancy, 1.15);
        assert_ne!(confirmed, shown);
        let daytime = root.to_pass_params(false, 0.0);
        assert_eq!(daytime.color_profile, ColorGamutProfile::Boosted);
        assert_eq!(daytime.vibrancy, 1.0);
        let night = root.to_pass_params(true, 0.75).with_confirmed_night_target(4200);
        assert_eq!(night.temperature_k, 4200);
        assert!(!night.night_mode_enabled);
        assert_eq!(night.night_mode_strength, 0.0);
        assert_eq!(night.with_confirmed_night_target(4200), night);
        let single_grade = evaluate_color_pipeline_for_scanout(&night, false, false, false);
        let ColorPassPlan::Tier2ViewportOverlay { tint_rgba, night: curve, saturation_hint } = single_grade
            else { panic!("expected one composited basic tint") };
        assert_eq!(tint_rgba[3], 58);
        assert_eq!(curve, None);
        assert_eq!(saturation_hint, 1.15);

        let mut panel = Panel::default();
        let owner = egui::Id::unique(("QAM", "legacy boosted"));
        let output = EditOutput::Sdr { wake: 37, identity: (12, 4) };
        let fresh = EditOutput::Sdr { wake: 37, identity: (12, 5) };
        let flip = DrmOutputFlip { output_node: 8, activation: 10, commit_seq: 5,
            present_ns: 100, asynchronous: false };
        let sdr = LiveDisplayFeedback { managed: true, hdr: Some(false),
            direct_scanout: Some(false), output_flip: Some(flip), ..Default::default() };
        let hdr = LiveDisplayFeedback { dsi_applied: Some(DsiAppliedMode::Auto), ..sdr };
        let unknown_mapping = LiveDisplayFeedback { dsi_mapping_unconfirmed: true, ..sdr };

        let scope = panel.prepare_view(false, 37);
        assert_eq!(panel.historical_preference(owner, Some(output), Some(confirmed)), None);
        assert_eq!(panel.historical_preference(owner, Some(output), None), Some(confirmed));
        // A different transient projection with the same visible preset is
        // not evidence of the original revision, even on the same output.
        assert!(!current_readback(Some((output, 41)), || Some((output, 42))));
        panel.clear_check(); // Cancel / leave
        assert_eq!(panel.historical_preference(owner, Some(output), None), None);
        for protected in [hdr, unknown_mapping] {
            let mut observations = [Some(sdr), Some(protected)].into_iter();
            assert!(!sampled_labels(scope, |_| observations.next().unwrap(), || 37).2);
            assert_eq!(
                evaluate_color_pipeline_for_scanout(
                    &night, protected.color_observation().hdr_protected(false, false), false, false,
                ),
                ColorPassPlan::BypassedForHdr,
            );
            assert_eq!(panel.historical_preference(owner, None, Some(confirmed)), None);
        }

        // Returning to same menu and same wake, but new output generation,
        // cannot revive the cancelled disclosure. Fresh SDR can read again.
        panel.prepare_view(false, 37);
        assert_eq!(panel.historical_preference(owner, Some(fresh), None), None);
        assert!(!current_readback(Some(output), || Some(fresh)));
        assert!(current_readback(Some(fresh), || Some(fresh)));
        assert_eq!(panel.historical_preference(owner, Some(fresh), Some(confirmed)), None);
        assert_eq!(panel.historical_preference(owner, Some(fresh), None), Some(confirmed));
        let reread = root.to_pass_params(true, 0.75).with_confirmed_night_target(4200);
        assert_eq!(reread, night);
        assert_eq!(evaluate_color_pipeline_for_scanout(&reread, false, false, false), single_grade);
        assert_eq!(evaluate_color_pipeline_for_scanout(&reread, false, false, true),
            ColorPassPlan::BypassedForDirectScanout);
        assert_eq!(root.settings, confirmed);
        // The saved Custom controls survived both preset selection and
        // read-only return. Only an explicit later selection restores them.
        let mut chosen = root.settings;
        chosen.apply_preset(ColorPreset::Custom);
        assert_eq!((chosen.vibrancy, chosen.temperature_k), (1.4, 5700));
    }
}
