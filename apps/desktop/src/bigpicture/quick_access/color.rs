//! Query compositor counts once. Never sample the game, change its LUTs
//! or start a recurring monitoring job from the Performance page.
use super::{DrawerRows, Frame, qa_id};
use crate::odin_sway::color::{self, Report};
use crate::odin_sway::feedback::{OutputSummary, Request, View};
use i18n::t;
use tokio::{sync::oneshot, task::JoinHandle};
use ui::icons;

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<(oneshot::Receiver<Option<Report>>, JoinHandle<()>)>,
    result: Option<Option<Report>>,
    requested: bool,
    demo: Option<bool>,
    counters: Option<(oneshot::Receiver<Option<OutputSummary>>, JoinHandle<()>)>,
    snapshot: Option<View>,
    summary: Option<OutputSummary>,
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
        *self = Self::default();
        self.requested = true;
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

    pub(super) fn summary(&self) -> Option<&OutputSummary> {
        self.summary.as_ref()
    }

    pub(super) fn report(&self) -> Option<&Report> {
        self.result.as_ref().and_then(|r| r.as_ref())
    }

    pub(super) fn label(&self) -> &'static str {
        match self.result {
            Some(Some(_)) => "capabilities",
            Some(None) => "unavailable",
            None if self.snapshot.is_some_and(|v| matches!(v, View::Virtual(_))) => "before-menu",
            None => "performance",
        }
    }
    pub(super) fn before(&mut self, rows: &mut DrawerRows<'_>, frame: &Frame<'_>) {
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
                other => {
                    self.summary = other.unwrap_or(None);
                    self.snapshot = self.summary.as_ref().and_then(|s| s.view);
                    self.counters = None;
                }
            }
        }
        let Some(snapshot) = self.snapshot else { return };
        rows.caption(t!("Before opening the menu · Last 2 s"));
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
        rows.caption(t!("Direct scanout and color"));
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
        }
        if rows.button(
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
