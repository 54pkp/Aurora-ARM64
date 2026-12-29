//! Local managed-game network address sharing preference.
//! No IP readout, network action, protocol or provider lookup occurs here.
use super::*;
use crate::app::{NetworkShareView, network_share_requires_confirmation, network_share_valid};

const KEY: &str = "ov-network-share-ip";
const CONFIRM: &str = "ov-network-share-confirm";
const CANCEL: &str = "ov-network-share-cancel";
const RETRY: &str = "ov-network-share-retry";
const MODES: [u8;4] = [0,1,2,3];

fn mode_label(mode: u8) -> &'static str {
    match mode {
        0 => t!("Default"),
        1 => t!("Never"),
        2 => t!("Confirmed friends only"),
        3 => t!("Always"),
        _ => t!("Unavailable"),
    }
}

fn mode_pick(change: ChoiceChange) -> Option<u8> {
    let ChoiceChange::Pick(index) = change else { return None };
    MODES.get(index).copied()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    owner: ScreenshotUiScope,
    visit: u64,
    opened: u64,
    viewport: egui::ViewportId,
}

impl Visit {
    fn capture(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        // Permit the ordinary listed chooser to refresh its exact origin.
        // Applying an option additionally requires it to have closed.
        if !bp.active || !bp.is_steam_skin() || bp.in_game() || bp.page() != Page::Settings
            || bp.settings.section != OVERLAY || !listed_dropdown_root(bp)
            || ctx.viewport_id() != egui::ViewportId::ROOT
            || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
            || !crate::bigpicture::handoff::focused(ctx)
        { return None; }
        Some(Self { owner: f.app.network_share_scope()?, visit: bp.page_focus_epoch,
            opened: bp.page_since.to_bits(), viewport: ctx.viewport_id() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown {
    visit: Visit,
    frame: u64,
    view: NetworkShareView,
    blocked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Confirmation {
    visit: Visit,
    before: NetworkShareView,
    desired: u8,
    opened: u64,
    last: u64,
    // The first later neutral presentation is not itself a confirmation.
    neutral_frame: Option<u64>,
}

#[derive(Clone, Copy, Default)]
struct Gate {
    shown: Option<Shown>,
    retired_pointer: bool,
    accepted: Option<(Visit,u64)>,
    confirmation: Option<Confirmation>,
}

impl Gate {
    fn present(&mut self, visit: Option<Visit>, frame: u64, view: NetworkShareView,
        down: bool, edge: bool, body: bool, escape: bool) -> Option<Shown> {
        let Some(visit) = visit else {
            self.shown = None;
            self.confirmation = None;
            self.retired_pointer |= down || edge;
            return None;
        };
        let stable = self.shown.is_some_and(|old| old.visit == visit && old.view == view
            && frame >= old.frame && frame <= old.frame.saturating_add(1));
        self.retired_pointer |= !stable && (down || edge);
        let blocked = !stable || (self.retired_pointer && (down || edge))
            || self.shown.is_some_and(|old| old.frame == frame && old.blocked);
        if !down && !edge { self.retired_pointer = false; }
        let shown = Shown { visit, frame, view, blocked };
        self.shown = Some(shown);
        self.confirmation = self.confirmation.filter(|c| body && !escape
            && c.visit == visit && c.before == view
            && frame >= c.last && frame <= c.last.saturating_add(1));
        if let Some(c) = self.confirmation.as_mut() {
            c.last = frame;
            if frame > c.opened && !down && !edge && c.neutral_frame.is_none() {
                c.neutral_frame = Some(frame);
            }
        }
        Some(shown)
    }

    fn accept(&mut self, shown: Shown, actual: NetworkShareView, admitted: bool) -> bool {
        if !admitted || shown.blocked || self.shown != Some(shown) || shown.view != actual
            || self.accepted == Some((shown.visit, shown.frame))
        { return false; }
        self.accepted = Some((shown.visit, shown.frame));
        true
    }

    fn stage(&mut self, shown: Shown, desired: u8) -> bool {
        if !network_share_valid(desired) || !network_share_requires_confirmation(shown.view.mode, desired)
            || shown.view.pending.is_some()
        { return false; }
        self.confirmation = Some(Confirmation { visit: shown.visit, before: shown.view, desired,
            opened: shown.frame, last: shown.frame, neutral_frame: None });
        true
    }

    fn take_confirmed(&mut self, shown: Shown, expected: Confirmation) -> Option<u8> {
        if self.confirmation != Some(expected) || expected.visit != shown.visit
            || expected.before != shown.view || shown.frame <= expected.opened
            || expected.last != shown.frame
            || !expected.neutral_frame.is_some_and(|neutral| shown.frame > neutral)
        { return None; }
        self.confirmation = None;
        Some(expected.desired)
    }
}

fn gate_key(ctx: &egui::Context) -> Id {
    Id::unique(("w50-network-privacy", ctx.viewport_id()))
}

fn row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", OVERLAY, key))
}

fn admitted(bp: &BigPicture, f: &Frame, ctx: &egui::Context, shown: Shown, key: &str) -> bool {
    Visit::capture(bp, f, ctx) == Some(shown.visit) && ctx.cumulative_frame_nr() == shown.frame
        && !settings_dropdown_open(bp) && !ctx.will_discard() && ctx.current_pass_index() == 0
        && (key == KEY || !settings_dropdown_closed_this_frame(bp, ctx))
        && !crate::bigpicture::input::menu_chords::modal_fenced(ctx)
        && bp.w21_settings_body_confirm_scope() && bp.focus.current == Some(row_id(key))
}

fn accept_choice(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    shown: Shown, key: &str, desired: u8) {
    let allowed = admitted(bp, f, ctx, shown, key) && network_share_valid(desired);
    let actual = f.app.network_privacy_view();
    let id = gate_key(ctx); // no Context access from inside data_mut
    let relaxation = network_share_requires_confirmation(shown.view.mode, desired);
    let accepted = ctx.data_mut(|data| {
        let mut gate = data.get_temp::<Gate>(id).unwrap_or_default();
        let accepted = gate.accept(shown, actual, allowed);
        let proceed = if accepted && relaxation { gate.stage(shown, desired); false }
            else if accepted { gate.confirmation = None; true } else { false };
        data.insert_temp(id, gate);
        proceed
    });
    if accepted {
        f.app.request_network_privacy(shown.visit.owner, shown.view, desired, false);
    }
    ctx.request_repaint();
}

fn note(view: Option<NetworkShareView>) -> String {
    let mut text = t!("Allow games to share my IP address using Steam Networking for faster connections.").to_owned();
    text.push(' ');
    text.push_str(t!("Applies only to future managed game launches; existing privacy protections still apply."));
    let state = match view {
        None => Some(t!("Unavailable")),
        Some(view) if view.pending.is_some() => Some(t!("Pending")),
        Some(view) if view.failed.is_some() => Some(t!("Failed")),
        Some(view) if !view.published => Some(t!("Unavailable")),
        Some(_) => None,
    };
    if let Some(state) = state { text.push_str(" · "); text.push_str(state); }
    text
}

fn unavailable_row() -> Row {
    // The explanation describes the policy, not a prior account's setting.
    Row::Info { label: t!("Steam Networking").into(), value: note(None) }
}

pub(super) fn append_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, rows: &mut Vec<Row>) {
    let visit = Visit::capture(bp, f, ctx);
    let view = f.app.network_privacy_view();
    let frame = ctx.cumulative_frame_nr();
    let id = gate_key(ctx);
    let body = bp.w21_settings_body_confirm_scope() && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx)
        && !crate::bigpicture::input::menu_chords::modal_fenced(ctx);
    let (down, edge, escape) = ctx.input(|i| (i.pointer.primary_down(),
        i.pointer.primary_pressed() || i.pointer.primary_released(), i.key_pressed(egui::Key::Escape)));
    let mut gate = ctx.data(|d| d.get_temp::<Gate>(id)).unwrap_or_default();
    let shown = gate.present(visit, frame, view, down, edge, body, escape);
    let confirmation = gate.confirmation;
    ctx.data_mut(|d| d.insert_temp(id, gate));

    rows.push(Row::Info { label: t!("More").into(), value: String::new() });
    let Some(shown) = shown else {
        rows.push(unavailable_row());
        return;
    };
    let selected = MODES.iter().position(|mode| *mode == view.mode).unwrap_or(0);
    let options = MODES.into_iter().map(|mode| (mode.to_string(), mode_label(mode).to_owned()));
    rows.push(choice(KEY, t!("Steam Networking"), &note(Some(view)), mode_label(view.mode).into(),
        selected == 0, selected + 1 == MODES.len(),
        keyed_menu_step(options, Some(selected), move |bp, f, ctx, change| {
            if let Some(desired) = mode_pick(change) {
                accept_choice(bp, f, ctx, shown, KEY, desired);
            }
        })));
    if shown.blocked && !down { ctx.request_repaint(); }
    if view.pending.is_some() { ctx.request_repaint_after(std::time::Duration::from_millis(250)); }

    if let Some(expected) = confirmation {
        if !expected.neutral_frame.is_some_and(|neutral| frame > neutral) && !down {
            ctx.request_repaint();
        }
        // Distinct retained frame and a second visible explicit action. The
        // first dropdown selection cannot publish a broader policy.
        rows.push(Row::Info {
            label: t!("Confirm broader network address sharing").into(),
            value: format!("{} → {}", mode_label(expected.before.mode), mode_label(expected.desired)),
        });
        rows.push(action_row(CONFIRM, "", t!("Confirm"), act(move |bp, f, ctx| {
            let allowed = admitted(bp, f, ctx, shown, CONFIRM);
            let actual = f.app.network_privacy_view();
            let id = gate_key(ctx);
            let desired = ctx.data_mut(|d| {
                let mut gate = d.get_temp::<Gate>(id).unwrap_or_default();
                let value = if gate.accept(shown, actual, allowed) {
                    gate.take_confirmed(shown, expected)
                } else { None };
                d.insert_temp(id, gate);
                value
            });
            if let Some(desired) = desired {
                f.app.request_network_privacy(shown.visit.owner, shown.view, desired, true);
                bp.focus.current = Some(row_id(KEY));
                bp.preferred = Some(row_id(KEY));
                bp.focus.pause_frame();
            }
            ctx.request_repaint();
        })));
        rows.push(action_row(CANCEL, "", t!("Cancel"), act(move |bp, f, ctx| {
            let allowed = admitted(bp, f, ctx, shown, CANCEL);
            let actual = f.app.network_privacy_view();
            let id = gate_key(ctx);
            let removed = ctx.data_mut(|d| {
                let mut gate = d.get_temp::<Gate>(id).unwrap_or_default();
                let removed = gate.accept(shown, actual, allowed) && gate.confirmation == Some(expected);
                if removed { gate.confirmation = None; }
                d.insert_temp(id, gate);
                removed
            });
            if removed {
                bp.focus.current = Some(row_id(KEY));
                bp.preferred = Some(row_id(KEY));
                bp.focus.pause_frame();
            }
            ctx.request_repaint();
        })));
    } else if view.pending.is_some_and(|desired| desired != view.mode) {
        // A pending relaxation can be cancelled before storage confirms it.
        rows.push(action_row(CANCEL, "", t!("Cancel"), act(move |bp, f, ctx| {
            accept_choice(bp, f, ctx, shown, CANCEL, shown.view.mode);
        })));
    } else if view.pending.is_none() && (view.failed.is_some() || !view.published) {
        rows.push(action_row(RETRY, "", t!("Try again"), act(move |bp, f, ctx| {
            accept_choice(bp, f, ctx, shown, RETRY, shown.view.failed.unwrap_or(shown.view.mode));
        })));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(owner: u64, epoch: u64) -> Visit {
        Visit { owner: ScreenshotUiScope::synthetic(owner, epoch, Some(3)),
            visit: 4, opened: 5, viewport: egui::ViewportId::ROOT }
    }

    #[test]
    fn w52_network_privacy_keeps_a_read_only_explanation_without_a_current_scope() {
        let Row::Info { label, value } = unavailable_row() else {
            panic!("network privacy without a live scope must not offer an action");
        };
        assert_eq!(label, t!("Steam Networking"));
        assert!(value.contains(t!("Applies only to future managed game launches; existing privacy protections still apply.")));
        assert!(value.ends_with(t!("Unavailable")));
    }

    #[test]
    fn w50_network_share_dropdown_rejects_movement_and_stale_confirmation() {
        for (index, mode) in MODES.into_iter().enumerate() {
            assert_eq!(mode_pick(ChoiceChange::Pick(index)), Some(mode));
        }
        assert_eq!(mode_pick(ChoiceChange::Pick(4)), None);
        assert_eq!(mode_pick(ChoiceChange::Step(1)), None);
        let view = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let mut gate = Gate::default();
        let v = visit(7,8);
        let initial = gate.present(Some(v), 1, view, false, false, true, false).unwrap();
        assert!(!gate.accept(initial, view, true));
        let shown = gate.present(Some(v), 2, view, false, false, true, false).unwrap();
        assert!(gate.accept(shown, view, true));
        assert!(gate.stage(shown, 3));
        let expected = gate.confirmation.unwrap();
        assert_eq!(gate.take_confirmed(shown, expected), None);
        // The privacy choice may have been made by touch; its held/release
        // gesture must not become a click on the just-inserted Confirm row.
        let held = gate.present(Some(v), 3, view, true, false, true, false).unwrap();
        let expected = gate.confirmation.unwrap();
        assert_eq!(gate.take_confirmed(held, expected), None);
        let released = gate.present(Some(v), 4, view, false, true, true, false).unwrap();
        assert_eq!(gate.take_confirmed(released, gate.confirmation.unwrap()), None);
        let neutral = gate.present(Some(v), 5, view, false, false, true, false).unwrap();
        assert_eq!(gate.take_confirmed(neutral, gate.confirmation.unwrap()), None);
        let next = gate.present(Some(v), 6, view, false, false, true, false).unwrap();
        let expected = gate.confirmation.unwrap();
        assert!(gate.accept(next, view, true));
        assert_eq!(gate.take_confirmed(next, expected), Some(3));

        let shown = gate.present(Some(v), 7, view, false, false, true, false).unwrap();
        assert!(gate.stage(shown, 2));
        gate.present(Some(visit(7,9)), 8, view, false, false, true, false);
        assert!(gate.confirmation.is_none());
        let returned = gate.present(Some(v), 9, view, false, false, true, false).unwrap();
        assert!(!gate.accept(returned, view, true));
        let shown = gate.present(Some(v), 10, view, false, false, true, false).unwrap();
        assert!(gate.accept(shown, view, true));
        assert!(gate.stage(shown, 2));
        gate.present(Some(v), 11, view, false, false, false, false); // covered/closed editor
        assert!(gate.confirmation.is_none());
        gate.present(None, 12, view, true, true, false, false);
        let blocked = gate.present(Some(v), 13, view, false, true, true, false).unwrap();
        assert!(!gate.accept(blocked, view, true));
    }
}
