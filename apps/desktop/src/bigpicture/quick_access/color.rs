//! Query compositor counts once. Never sample the game, change its LUTs
//! or start a recurring monitoring job from the Performance page.
use super::{DrawerRows, Frame, qa_button, qa_caption, qa_id};
use crate::odin_sway::color::{self, Report};
use crate::odin_sway::feedback::{OutputSummary, Request, View};
use i18n::t;
use tokio::{sync::oneshot, task::JoinHandle};
use ui::icons;

/// Read-only snapshot of existing Auto-HDR settings that must never be silently
/// overwritten or destroyed when HDR/VRR/frame-generation effects are unavailable
/// in the current display mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AutoHdrSettings {
    pub enabled: bool,
    pub dxvk_hdr: Option<String>,
    pub proton_enable_hdr: Option<String>,
    pub enable_hdr_wsi: Option<String>,
}

impl AutoHdrSettings {
    pub(super) fn from_process_env() -> Self {
        let get = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
        let dxvk_hdr = get("DXVK_HDR");
        let proton_enable_hdr = get("PROTON_ENABLE_HDR");
        let enable_hdr_wsi = get("ENABLE_HDR_WSI");
        let is_on = |v: &Option<String>| {
            v.as_deref().map(str::trim).is_some_and(|s| {
                s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
            })
        };
        let enabled = is_on(&dxvk_hdr) || is_on(&proton_enable_hdr) || is_on(&enable_hdr_wsi);
        Self {
            enabled,
            dxvk_hdr,
            proton_enable_hdr,
            enable_hdr_wsi,
        }
    }
}

/// Capability snapshot of display effects for the active output mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DisplayEffectAvailability {
    pub hdr_supported: bool,
    pub vrr_supported: bool,
    pub framegen_supported: bool,
    pub virtual_output: bool,
}

/// Result of evaluating unavailable display effects: emits a clear Chinese
/// fallback notice while returning the existing `AutoHdrSettings` untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DisplayEffectFallback {
    pub fallback_notice_zh: Option<String>,
    pub preserved_auto_hdr: AutoHdrSettings,
    pub auto_hdr_overwritten: bool,
}

fn dsi_hdr_supported_by_report(configured: bool, summary: &OutputSummary, report: Option<&Report>) -> bool {
    crate::bigpicture::color_pass::dsi_hdr_650_available(
        configured, summary.active_connector.as_deref(),
        summary.internal_active && !summary.external_active && !summary.virtual_active, summary.hdr,
        report.is_some_and(Report::dsi_lut_candidate),
    )
}

pub(super) fn availability_from_panel(
    summary: Option<&OutputSummary>,
    report: Option<&Report>,
    framegen_unavailable: bool,
) -> DisplayEffectAvailability {
    let virtual_output = summary.is_some_and(|s| {
        (s.virtual_active && !s.internal_active && !s.external_active)
            || matches!(s.view, Some(View::Virtual(_)))
    });
    let is_dsi = summary.is_some_and(|s| s.active_connector.as_deref() == Some("DSI-1"));
    let dsi_experiment = is_dsi && color::dsi_hdr_requested();
    let hdr_supported = !virtual_output && if dsi_experiment {
        summary.is_some_and(|s| dsi_hdr_supported_by_report(dsi_experiment, s, report))
    } else {
        // An unselected experiment must not hide stock HDR capabilities.
        summary.is_some_and(|s| s.hdr == Some(true)) || report.is_some_and(|r| r.hdr_metadata_property)
    };
    let vrr_supported = !virtual_output
        && summary.is_some_and(|s| s.external_active && s.refresh_mhz.is_some_and(|hz| hz > 0));
    let framegen_supported = !virtual_output && !framegen_unavailable;
    DisplayEffectAvailability {
        hdr_supported,
        vrr_supported,
        framegen_supported,
        virtual_output,
    }
}

pub(super) fn evaluate_display_effect_fallback(
    avail: DisplayEffectAvailability,
    auto_hdr: &AutoHdrSettings,
) -> DisplayEffectFallback {
    let mut missing: Vec<&'static str> = Vec::new();
    if !avail.hdr_supported {
        missing.push("HDR");
    }
    if !avail.vrr_supported {
        missing.push("VRR");
    }
    if !avail.framegen_supported {
        missing.push("帧生成");
    }
    let fallback_notice_zh = if missing.is_empty() && !avail.virtual_output {
        None
    } else {
        let joined = if missing.is_empty() {
            "HDR/VRR".to_owned()
        } else {
            missing.join("、")
        };
        let suffix = if auto_hdr.enabled {
            "现有 Auto-HDR 设置已保留，未被覆盖。"
        } else {
            "未修改现有显示与 Auto-HDR 设置。"
        };
        let notice = if avail.virtual_output {
            format!("当前为虚拟输出模式，不支持 {joined} 等硬件显示效果，已安全回退至标准渲染；{suffix}")
        } else {
            format!("当前显示模式不支持 {joined}，已优雅回退至兼容显示模式；{suffix}")
        };
        Some(notice)
    };
    DisplayEffectFallback {
        fallback_notice_zh,
        preserved_auto_hdr: auto_hdr.clone(),
        auto_hdr_overwritten: false,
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
    fn record_before_menu(&mut self, summary: Option<OutputSummary>) {
        // These counters describe the two seconds before opening the menu.
        // They can belong to a now-retired output. Never publish as live
        // HDR/scanout protection; only the scoped feedback broker may do so.
        self.snapshot = summary.as_ref().and_then(|s| s.view);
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
            let fg_snapshot = super::framegen_status::detect_framegen_live();
            let framegen_unavailable = matches!(
                fg_snapshot.state,
                super::framegen_status::FrameGenState::Unavailable
            );
            let avail = availability_from_panel(
                self.summary.as_ref(),
                result.as_ref(),
                framegen_unavailable,
            );
            if !frame.app.demo && color::dsi_hdr_requested()
                && self.summary.as_ref().and_then(|s| s.active_connector.as_deref()) == Some("DSI-1") {
                rows.note(if avail.hdr_supported {
                    t!("DSI-1 HDR experiment: 650 nits configured; panel brightness and scanout are not verified.")
                } else {
                    t!("DSI-1 HDR experiment: output or plane support is unconfirmed; HDR application status could not be verified.")
                });
            }
            let fallback = evaluate_display_effect_fallback(avail, &AutoHdrSettings::from_process_env());
            if let Some(notice) = fallback.fallback_notice_zh {
                rows.note(&notice);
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

    fn dsi_hdr_output() -> OutputSummary {
        OutputSummary {
            view: Some(View::Output { frames: 60, confirmed: 60 }),
            internal_active: true,
            external_active: false,
            virtual_active: false,
            active_connector: Some("DSI-1".into()),
            refresh_mhz: Some(120_000),
            hdr: Some(true),
        }
    }

    #[test]
    fn dsi_hdr_missing_report_cannot_confirm_support() {
        let summary = dsi_hdr_output();
        let mut panel = Panel::default();
        // No check yet and a check that returned no report carry no plane evidence.
        assert!(!dsi_hdr_supported_by_report(true, &summary, panel.report()));
        panel.result = Some(None);
        assert!(!dsi_hdr_supported_by_report(true, &summary, panel.report()));
    }

    #[test]
    fn dsi_hdr_report_from_previous_wake_cannot_confirm_support() {
        let mut panel = Panel::default();
        panel.summary = Some(dsi_hdr_output());
        panel.result = Some(Some(Report {
            primary: 1, overlay: 0, rotated_argb: 1, rotated_xrgb: 1,
            plane_color_api: true, hdr_metadata_property: true, crtc_lut: false,
        }));
        assert!(dsi_hdr_supported_by_report(true, panel.summary().unwrap(), panel.report()));
        assert!(panel.sync_wake_epoch(1));
        assert!(panel.summary().is_none() && panel.report().is_none());
        // Even a new, otherwise eligible output sample needs a fresh plane report.
        panel.summary = Some(dsi_hdr_output());
        assert!(!dsi_hdr_supported_by_report(true, panel.summary().unwrap(), panel.report()));
    }

    fn sample_auto_hdr() -> AutoHdrSettings {
        AutoHdrSettings {
            enabled: true,
            dxvk_hdr: Some("1".into()),
            proton_enable_hdr: Some("1".into()),
            enable_hdr_wsi: Some("1".into()),
        }
    }

    #[test]
    fn unavailable_hdr_and_vrr_emit_chinese_fallback_notice_without_overwriting_auto_hdr() {
        let auto_hdr = sample_auto_hdr();
        let avail = DisplayEffectAvailability {
            hdr_supported: false,
            vrr_supported: false,
            framegen_supported: true,
            virtual_output: false,
        };
        let res = evaluate_display_effect_fallback(avail, &auto_hdr);
        let notice = res.fallback_notice_zh.expect("expected Chinese fallback notice");
        assert!(notice.contains("HDR"), "{notice}");
        assert!(notice.contains("VRR"), "{notice}");
        assert!(notice.contains("回退"), "{notice}");
        assert!(notice.contains("Auto-HDR"), "{notice}");
        assert!(notice.contains("保留"), "{notice}");
        assert!(!res.auto_hdr_overwritten);
        assert_eq!(res.preserved_auto_hdr, auto_hdr);
    }

    #[test]
    fn virtual_output_and_unavailable_framegen_preserve_auto_hdr_settings() {
        let auto_hdr = sample_auto_hdr();
        let summary = OutputSummary {
            view: Some(View::Virtual(60)),
            internal_active: false,
            external_active: false,
            virtual_active: true,
            active_connector: Some("HEADLESS-1".into()),
            refresh_mhz: Some(60_000),
            hdr: Some(false),
        };
        let avail = availability_from_panel(Some(&summary), None, true);
        assert!(avail.virtual_output);
        assert!(!avail.hdr_supported);
        assert!(!avail.vrr_supported);
        assert!(!avail.framegen_supported);

        let res = evaluate_display_effect_fallback(avail, &auto_hdr);
        let notice = res.fallback_notice_zh.expect("expected virtual fallback notice");
        assert!(notice.contains("虚拟输出"), "{notice}");
        assert!(notice.contains("HDR"), "{notice}");
        assert!(notice.contains("VRR"), "{notice}");
        assert!(notice.contains("帧生成"), "{notice}");
        assert!(notice.contains("Auto-HDR"), "{notice}");
        assert!(!res.auto_hdr_overwritten);
        assert_eq!(res.preserved_auto_hdr, auto_hdr);
    }

    #[test]
    fn retired_output_readback_is_kept_only_as_before_menu_history() {
        let mut panel = Panel::default();
        panel.record_before_menu(Some(OutputSummary {
            view: Some(View::Output { frames: 60, confirmed: 54 }),
            internal_active: false,
            external_active: true,
            virtual_active: false,
            active_connector: Some("HDMI-A-1".into()),
            refresh_mhz: Some(120_000),
            hdr: Some(true),
        }));
        assert!(matches!(panel.snapshot, Some(View::Output { frames: 60, confirmed: 54 })));
        assert_eq!(panel.summary().and_then(|s| s.hdr), Some(true));
        // An absent later result is not a verified transition back to SDR.
        panel.record_before_menu(None);
        assert!(panel.snapshot.is_none());
        assert!(panel.summary().is_none());
    }

    #[test]
    fn fully_supported_external_hdr_vrr_mode_needs_no_fallback_notice() {
        let auto_hdr = sample_auto_hdr();
        let summary = OutputSummary {
            view: Some(View::Output { frames: 60, confirmed: 60 }),
            internal_active: false,
            external_active: true,
            virtual_active: false,
            active_connector: Some("HDMI-A-1".into()),
            refresh_mhz: Some(120_000),
            hdr: Some(true),
        };
        let avail = availability_from_panel(Some(&summary), None, false);
        assert!(!avail.virtual_output);
        assert!(avail.hdr_supported);
        assert!(avail.vrr_supported);
        assert!(avail.framegen_supported);

        let res = evaluate_display_effect_fallback(avail, &auto_hdr);
        assert_eq!(res.fallback_notice_zh, None);
        assert!(!res.auto_hdr_overwritten);
        assert_eq!(res.preserved_auto_hdr, auto_hdr);
    }

    #[test]
    fn unavailable_panel_report_preserves_auto_hdr_and_notes_sdr_fallback() {
        let disabled_hdr = AutoHdrSettings::default();
        let report = Report {
            primary: 1,
            overlay: 0,
            rotated_argb: 1,
            rotated_xrgb: 1,
            plane_color_api: false,
            hdr_metadata_property: false,
            crtc_lut: false,
        };
        let avail = availability_from_panel(None, Some(&report), false);
        assert!(!avail.hdr_supported);
        assert!(!avail.vrr_supported);
        let res = evaluate_display_effect_fallback(avail, &disabled_hdr);
        let notice = res.fallback_notice_zh.expect("expected fallback notice");
        assert!(notice.contains("HDR"), "{notice}");
        assert!(notice.contains("未修改"), "{notice}");
        assert!(!res.auto_hdr_overwritten);
        assert_eq!(res.preserved_auto_hdr, disabled_hdr);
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

        // Same wake epoch is a no-op: no recurring refresh.
        assert!(!panel.sync_wake_epoch(2));
        assert!(panel.requested);
        assert!(panel.counters.is_some());

        // Advancing wake epoch aborts stale counters, clears requested, and records new epoch.
        assert!(panel.sync_wake_epoch(3));
        assert!(!panel.requested);
        assert_eq!(panel.last_wake_epoch, 3);
        assert!(panel.counters.is_none());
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
