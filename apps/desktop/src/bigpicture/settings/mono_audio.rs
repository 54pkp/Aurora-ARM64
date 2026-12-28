//! Launcher-owned, receipt-driven Mono Audio settings row.
use super::*;
use crate::bigpicture::system::audio_mixer::mono::{MonoController, MonoSnapshot};

const ROW_KEY: &str = "disp-acc-mono-audio";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    viewport: egui::ViewportId,
    visit: u64,
    opened: u64,
}

impl Visit {
    fn capture(bp: &BigPicture, ctx: &egui::Context) -> Option<Self> {
        (bp.active && bp.is_steam_skin() && !bp.in_game()
            && bp.page() == Page::Settings && bp.settings.section == ACCESSIBILITY
            && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
            .then_some(Self { viewport: ctx.viewport_id(), visit: bp.page_focus_epoch,
                opened: bp.page_since.to_bits() })
    }

    fn current(self, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
        Self::capture(bp, ctx) == Some(self) && !f.app.demo && !f.app.exiting
            && !settings_dropdown_open(bp) && !ctx.will_discard()
            && ctx.current_pass_index() == 0 && crate::bigpicture::handoff::focused(ctx)
            && bp.w21_settings_body_confirm_scope()
            && bp.focus.current == Some(Id::unique(("bp-set-row", ACCESSIBILITY, ROW_KEY)))
    }
}

/// These are READBACK flags, never the requested preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Observed {
    enabled: bool,
    pending: bool,
    failed: bool,
}
impl From<MonoSnapshot> for Observed {
    fn from(value: MonoSnapshot) -> Self {
        Self { enabled: value.enabled, pending: value.pending, failed: value.failed }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Presented {
    visit: Visit,
    frame: u64,
    actual: Observed,
    blocked: bool,
}

#[derive(Debug, Default)]
struct EdgeFence {
    shown: Option<Presented>,
    last_request: Option<(Visit, u64)>,
    retire_pointer: bool,
}
impl EdgeFence {
    fn present(&mut self, visit: Option<Visit>, frame: u64, actual: Observed,
        down: bool, edge: bool) -> Option<Presented>
    {
        let Some(visit) = visit else {
            self.shown = None;
            self.retire_pointer |= down || edge;
            return None;
        };
        let previous = self.shown;
        let changed = !previous.is_some_and(|old| old.visit == visit
            && frame >= old.frame && frame <= old.frame.saturating_add(1)
            && old.actual == actual);
        self.retire_pointer |= (changed || actual.pending) && (down || edge);
        let blocked = changed || actual.pending
            || previous.is_some_and(|old| old.frame == frame && old.blocked)
            || (self.retire_pointer && (down || edge));
        if !down && !edge { self.retire_pointer = false; }
        let shown = Presented { visit, frame, actual, blocked };
        self.shown = Some(shown);
        Some(shown)
    }

    fn accept(&mut self, shown: Presented, live: Observed, admitted: bool) -> Option<bool> {
        if !admitted || shown.blocked || shown.actual.pending || shown.actual != live
            || self.shown != Some(shown) || self.last_request == Some((shown.visit, shown.frame))
        {
            return None;
        }
        self.last_request = Some((shown.visit, shown.frame));
        // Retry is an explicit inverse of confirmed routing, never of
        // a speculative desired/pending value.
        Some(!live.enabled)
    }
}

/// Persistent for the launcher SettingsState lifetime, NOT the Accessibility
/// page, focus, render pass or drawer. Back never silently toggles audio.
/// Core owns reversible graph resources and session-release cleanup.
#[derive(Default, Debug)]
pub(super) struct Panel {
    controller: MonoController,
    edge: EdgeFence,
}

fn native_supported() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
}

fn description(actual: Observed, supported: bool, active_visit: bool) -> String {
    let note = t!("Combine all channels into one audio channel that plays on all speakers.");
    let status = if !supported || !active_visit { Some(t!("Unavailable").to_owned()) }
        else if actual.pending { Some(t!("Pending").to_owned()) }
        else if actual.failed { Some(format!("{} · {}", t!("Failed"), t!("Try again"))) }
        else { None };
    status.map_or_else(|| note.to_owned(), |status| format!("{note} · {status}"))
}

pub(super) fn row(bp: &mut BigPicture, ctx: &egui::Context) -> Row {
    let visit = Visit::capture(bp, ctx).filter(|_| crate::bigpicture::handoff::focused(ctx));
    let supported = native_supported();
    let frame = ctx.cumulative_frame_nr();
    let (down, edge) = ctx.input(|i| (i.pointer.primary_down(),
        i.pointer.primary_pressed() || i.pointer.primary_released()));
    let panel = &mut bp.settings.mono_audio;
    let actual = Observed::from(panel.controller.snapshot());
    let shown = panel.edge.present(visit.filter(|_| supported), frame, actual, down, edge);
    let enabled = shown.is_some_and(|shown| !shown.blocked && !shown.actual.pending);
    // A pending worker receipt needs repaint on this page, not a permanent
    // system poll or a wake loop after Back. A new visit also needs one fresh
    // neutral frame to replace previous geometry/action receipts.
    if actual.pending && visit.is_some() && supported {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    } else if shown.is_some_and(|shown| shown.blocked) && !down {
        ctx.request_repaint();
    }
    toggle_enabled(ROW_KEY, t!("Mono Audio"), &description(actual, supported, visit.is_some()),
        actual.enabled, enabled, act(move |bp, f, ctx| {
            let Some(shown) = shown else { return; };
            let admitted = native_supported() && shown.frame == ctx.cumulative_frame_nr()
                && shown.visit.current(bp, f, ctx);
            let panel = &mut bp.settings.mono_audio;
            let live = Observed::from(panel.controller.snapshot());
            if let Some(desired) = panel.edge.accept(shown, live, admitted) {
                panel.controller.request(desired);
            }
            // Repaint only from real receipt, no speculative checkmark.
            ctx.request_repaint();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn visit() -> Visit {
        Visit { viewport: egui::ViewportId::ROOT, visit: 1, opened: 2 }
    }

    #[test]
    fn w50_mono_audio_real_receipt_pending_failure_and_retry() {
        let mut gate = EdgeFence::default();
        let off = Observed::default();
        let first = gate.present(Some(visit()), 1, off, false, false).unwrap();
        assert_eq!(gate.accept(first, off, true), None);
        let ready = gate.present(Some(visit()), 2, off, false, false).unwrap();
        assert_eq!(gate.accept(ready, off, true), Some(true));
        assert_eq!(gate.accept(ready, off, true), None);
        let pending = Observed { pending: true, ..off };
        let busy = gate.present(Some(visit()), 3, pending, false, false).unwrap();
        assert!(!busy.actual.enabled);
        assert_eq!(gate.accept(busy, pending, true), None);
        let failed = Observed { failed: true, ..off };
        let transition = gate.present(Some(visit()), 4, failed, false, false).unwrap();
        assert_eq!(gate.accept(transition, failed, true), None);
        let retry = gate.present(Some(visit()), 5, failed, false, false).unwrap();
        assert_eq!(gate.accept(retry, failed, true), Some(true));
        let on = Observed { enabled: true, ..off };
        gate.present(Some(visit()), 6, on, false, false);
        let confirmed = gate.present(Some(visit()), 7, on, false, false).unwrap();
        assert!(confirmed.actual.enabled);
        assert_eq!(gate.accept(confirmed, on, true), Some(false));
        let disabling = Observed { pending: true, ..on };
        let pending_off = gate.present(Some(visit()), 8, disabling, false, false).unwrap();
        assert!(pending_off.actual.enabled);
        assert_eq!(gate.accept(pending_off, disabling, true), None);
    }

    #[test]
    fn w50_mono_audio_stale_scope_touch_release_and_mixed_edges_rejected() {
        let mut gate = EdgeFence::default();
        let off = Observed::default();
        gate.present(Some(visit()), 10, off, false, false);
        let pressed = gate.present(Some(visit()), 11, off, true, true).unwrap();
        assert!(!pressed.blocked);
        let actual = Observed { enabled: true, ..off };
        let change = gate.present(Some(visit()), 12, actual, true, false).unwrap();
        assert!(change.blocked);
        assert_eq!(gate.accept(pressed, actual, true), None);
        let same_frame = gate.present(Some(visit()), 12, actual, true, false).unwrap();
        assert!(same_frame.blocked);
        let release = gate.present(Some(visit()), 13, actual, false, true).unwrap();
        assert!(release.blocked);
        assert_eq!(gate.accept(release, actual, true), None);
        let stable = gate.present(Some(visit()), 14, actual, false, false).unwrap();
        assert_eq!(gate.accept(stable, actual, false), None);
        assert_eq!(gate.accept(stable, off, true), None);
        let changed_visit = Visit { visit: 99, ..visit() };
        let reentered = gate.present(Some(changed_visit), 15, actual, false, false).unwrap();
        assert_eq!(gate.accept(stable, actual, true), None);
        assert_eq!(gate.accept(reentered, actual, true), None);
        let fresh = gate.present(Some(changed_visit), 16, actual, false, false).unwrap();
        assert_eq!(gate.accept(fresh, actual, true), Some(false));
    }
}
