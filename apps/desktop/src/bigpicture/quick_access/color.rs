//! Query compositor counts once. Never sample the game, change its LUTs
//! or start a recurring monitoring job from the Performance page.
use super::{DrawerRows, Frame, qa_button, qa_caption, qa_id};
use crate::odin_sway::color::{self, Report};
use crate::bigpicture::color_pass::scoped_color_feedback_for_wake;
use crate::odin_sway::feedback::{OutputSummary, Request, View};
use i18n::t;
use tokio::{sync::oneshot, task::JoinHandle};
use ui::icons;

// The compositor's scoped, expiring readback is the only source of live HDR
// status here. SDR is an observation, not proof that HDR is unsupported.
fn current_hdr_label(sampled: Option<bool>) -> String {
    match sampled {
        Some(true) => t!("HDR on").into(),
        Some(false) => t!("SDR").into(),
        None => format!("HDR · {}", t!("Unknown")),
    }
}

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<(oneshot::Receiver<Option<Report>>, JoinHandle<()>)>,
    result: Option<Option<Report>>,
    requested: bool,
    demo: Option<bool>,
    counters: Option<(oneshot::Receiver<Option<OutputSummary>>, JoinHandle<()>)>,
    snapshot: Option<View>,
    summary: Option<OutputSummary>,
    last_wake_epoch: u64,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some((_, task)) = self.counters.take() {
            task.abort();
        }
        self.clear_check();
    }
}

impl Panel {
    // Even a stop and restart of the same game invalidates this menu window.
    pub(super) fn invalidate(&mut self) {
        let wake_epoch = crate::odin_resume::recovery::global_wake_epoch();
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
        self.result = None;
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }

    pub(super) fn enter(&mut self, demo: bool) {
        if self.demo.is_some_and(|old| old != demo) {
            self.invalidate();
        }
        self.demo = Some(demo);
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
        let _ = self.sync_wake_epoch(crate::odin_resume::recovery::global_wake_epoch());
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
                self.counters = Some((rx, task));
            }
        }
        if let Some((rx, _)) = &mut self.counters {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {}
                other => self.record_before_menu(other.unwrap_or(None)),
            }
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
        let wake = crate::odin_resume::recovery::global_wake_epoch();
        let _ = self.sync_wake_epoch(wake);
        if !frame.app.demo {
            let sampled = scoped_color_feedback_for_wake(wake).and_then(|receipt| receipt.hdr);
            rows.note(&current_hdr_label(sampled));
        }
        if let Some((rx, _)) = self.pending.as_mut() {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {
                    rows.note(t!("Reading display capabilities…"));
                }
                result => {
                    self.result = Some(result.unwrap_or_default());
                    self.pending = None;
                }
            }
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
            self.pending = Some((rx, task));
            self.result = None;
            rows.ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn w39_active_hdr_readout_keeps_unknown_distinct_from_confirmed_sdr() {
        assert_eq!(current_hdr_label(Some(true)), t!("HDR on"));
        assert_eq!(current_hdr_label(Some(false)), t!("SDR"));
        assert_eq!(current_hdr_label(None), format!("HDR · {}", t!("Unknown")));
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
        panel.counters = Some((rx, task));
        let (caps_tx, caps_rx) = oneshot::channel();
        let caps_task = rt.spawn(std::future::pending::<()>());
        panel.pending = Some((caps_rx, caps_task));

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
        panel.counters = Some((rx, task));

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
}
