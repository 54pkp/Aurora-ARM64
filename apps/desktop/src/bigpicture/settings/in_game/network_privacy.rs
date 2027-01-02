//! Local managed-game network address sharing preference.
//! No IP readout, network action, protocol or provider lookup occurs here.
use super::*;
use crate::app::{NetworkShareView, network_share_requires_confirmation, network_share_valid};

const KEY: &str = "ov-network-share-ip";
const CONFIRM: &str = "ov-network-share-confirm";
const CANCEL: &str = "ov-network-share-cancel";
const RETRY: &str = "ov-network-share-retry";
const MODES: [u8; 4] = [0, 1, 2, 3];
const NEVER: u8 = 1;

fn mode_label(mode: u8) -> &'static str {
    mode_label_for(mode, i18n::language())
}

fn mode_label_for(mode: u8, lang: i18n::Lang) -> &'static str {
    i18n::tr_for_language(lang, match mode {
        0 => "Default",
        1 => "Never",
        2 => "Confirmed friends only",
        3 => "Always",
        _ => "Unavailable",
    })
}

fn offered_modes(view: NetworkShareView) -> impl Iterator<Item = u8> {
    // An unpublished cache cannot authorize broadening. While a write is
    // pending, only strict narrowing is a choice; selecting the current
    // mode to cancel is reserved for the explicit Cancel action.
    let published = selected_mode(view).is_some();
    MODES.into_iter().filter(move |&mode| {
        (published || mode == NEVER)
            && (view.pending.is_none()
                || (mode != view.mode && !network_share_requires_confirmation(view.mode, mode)))
    })
}

fn mode_pick(view: NetworkShareView, change: ChoiceChange) -> Option<u8> {
    let ChoiceChange::Pick(index) = change else { return None };
    offered_modes(view).nth(index)
}

fn offer_entries(shown: Shown, lang: i18n::Lang) -> impl Iterator<Item = (String, String)> {
    offered_modes(shown.view).map(move |mode| {
        // The listed picker refreshes its callback by comparing these keys.
        // Exclude account data; a scope or readback discontinuity changes the
        // process-local offer even when the available labels are identical.
        (format!("network-privacy:{}:{mode}", shown.offer), mode_label_for(mode, lang).to_owned())
    })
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
    offer: u64,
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
    offer: u64,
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
        if !stable {
            let Some(offer) = self.offer.checked_add(1) else {
                self.shown = None;
                self.confirmation = None;
                return None;
            };
            self.offer = offer;
        }
        self.retired_pointer |= !stable && (down || edge);
        let blocked = !stable || (self.retired_pointer && (down || edge))
            || self.shown.is_some_and(|old| old.frame == frame && old.blocked);
        if !down && !edge { self.retired_pointer = false; }
        let shown = Shown { visit, frame, view, offer: self.offer, blocked };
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

    fn cancel(&mut self, expected: Confirmation) -> bool {
        if self.confirmation != Some(expected) { return false; }
        self.confirmation = None;
        true
    }

    fn accepts_back(&self, visit: Option<Visit>, request: Option<(u64, u64, bool)>) -> bool {
        request.is_some_and(|(page, opened, armed)| armed
            && self.confirmation.is_some_and(|old| Some(old.visit) == visit
                && old.visit.visit == page && old.visit.opened == opened))
    }
}

fn gate_key(ctx: &egui::Context) -> Id {
    Id::unique(("w50-network-privacy", ctx.viewport_id()))
}

fn row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", OVERLAY, key))
}

fn focus_row(bp: &mut BigPicture, key: &str) {
    let id = row_id(key);
    bp.focus.take_press();
    bp.focus.pause_frame();
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.preferred = Some(id);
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
    let (review, apply) = ctx.data_mut(|data| {
        let mut gate = data.get_temp::<Gate>(id).unwrap_or_default();
        let offered = key != KEY || (gate.confirmation.is_none() && offered_modes(shown.view).any(|mode| mode == desired));
        let accepted = gate.accept(shown, actual, allowed && offered);
        let review = accepted && relaxation && gate.stage(shown, desired);
        let apply = accepted && !relaxation;
        if apply { gate.confirmation = None; }
        data.insert_temp(id, gate);
        (review, apply)
    });
    if review {
        // The option chooser opened a new confirmation, not an immediate
        // write. Start on the non-mutating choice for controller/keyboard.
        focus_row(bp, CANCEL);
        bp.settings.network_privacy_back = Some((shown.visit.visit, shown.visit.opened, false));
    } else if apply && f.app.request_network_privacy(shown.visit.owner, shown.view, desired, false)
        && key != KEY {
        focus_row(bp, KEY);
    }
    ctx.request_repaint();
}

fn note(view: Option<NetworkShareView>) -> String {
    note_for(view, i18n::language())
}

fn note_for(view: Option<NetworkShareView>, lang: i18n::Lang) -> String {
    let tr = |key| i18n::tr_for_language(lang, key);
    let mut text = tr("Allow games to share my IP address using Steam Networking for faster connections.").to_owned();
    text.push(' ');
    text.push_str(tr("Applies only to future managed game launches; existing privacy protections still apply."));
    let state = match view {
        None => Some(tr("Unavailable")),
        Some(view) if view.pending.is_some() || view.failed.is_some() => {
            let (target, state) = if let Some(desired) = view.pending {
                text.push_str(" · ");
                text.push_str(tr("Saving settings…"));
                (desired, "Pending")
            } else {
                (view.failed.unwrap_or(u8::MAX), "Failed")
            };
            // The current policy stays in the value field; show the scoped
            // proposal in the status even when the chooser has no options.
            // Never publish a cached or unrecognized target as a live draft.
            if selected_mode(view).is_some() && network_share_valid(target) {
                text.push_str(" · ");
                text.push_str(mode_label_for(target, lang));
            }
            Some(tr(state))
        }
        Some(view) if !view.published => Some(tr("Unavailable")),
        Some(_) => None,
    };
    if let Some(state) = state { text.push_str(" · "); text.push_str(state); }
    text
}

fn observed_mode(view: NetworkShareView) -> &'static str {
    observed_mode_for(view, i18n::language())
}

fn observed_mode_for(view: NetworkShareView, lang: i18n::Lang) -> &'static str {
    // Never render an unconfirmed proposal as the actual mode.
    selected_mode(view).map_or_else(
        || i18n::tr_for_language(lang, "Unavailable"),
        |index| mode_label_for(MODES[index], lang),
    )
}

fn picker_row(shown: Shown, lang: i18n::Lang) -> Row {
    let view = shown.view;
    let label = i18n::tr_for_language(lang, "Steam Networking");
    let value = observed_mode_for(view, lang);
    let note = note_for(Some(view), lang);
    let entries: Vec<_> = offer_entries(shown, lang).collect();
    if entries.is_empty() {
        // No action means no focusable dead combobox. Keep the actual value and
        // save status visible; the explicit Cancel row has its own authority.
        return Row::Info { label: label.into(), value: format!("{value} · {note}") };
    }
    let selected = selected_mode(view).and_then(|index| {
        offered_modes(view).position(|mode| mode == MODES[index])
    });
    choice(KEY, label, &note, value.into(),
        selected == Some(0), selected == Some(entries.len() - 1),
        keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
            if let Some(desired) = mode_pick(shown.view, change) {
                accept_choice(bp, f, ctx, shown, KEY, desired);
            }
        }))
}

fn selected_mode(view: NetworkShareView) -> Option<usize> {
    view.published.then(|| MODES.iter().position(|mode| *mode == view.mode)).flatten()
}

/// Only management rows which really existed on this presentation may return
/// focus to the owning choice when an asynchronous readback removes them.
fn pending_action(view: NetworkShareView) -> Option<&'static str> {
    if view.pending.is_some_and(|desired| desired != view.mode) {
        Some(CANCEL)
    } else if view.pending.is_none() && retry_target(view).is_some() {
        Some(RETRY)
    } else {
        None
    }
}

fn retry_target(view: NetworkShareView) -> Option<u8> {
    if selected_mode(view).is_some() {
        view.failed.filter(|&mode| network_share_valid(mode))
    } else {
        // The cached mode is not the live baseline. The dropdown still
        // offers Never, but retry must not silently republish a broader mode.
        (view.mode == NEVER).then_some(NEVER)
    }
}

fn retired_pending_action(previous: Option<Shown>, current: Option<Shown>) -> Option<&'static str> {
    let (old, new) = (previous?, current?);
    if old.visit != new.visit || new.frame.checked_sub(old.frame)? != 1 {
        return None;
    }
    pending_action(old.view).filter(|&key| pending_action(new.view) != Some(key))
}

/// A confirmed change can temporarily replace the focused picker with an
/// info row. Keep focus on its live Cancel (not a missing choice or another
/// settings row), and only while the original presentation is continuous.
fn pending_picker_cancel(previous: Option<Shown>, current: Option<Shown>) -> bool {
    let (Some(old), Some(new)) = (previous, current) else { return false };
    old.visit == new.visit
        && new.frame.checked_sub(old.frame) == Some(1)
        && offered_modes(old.view).next().is_some()
        && offered_modes(new.view).next().is_none()
        && pending_action(new.view) == Some(CANCEL)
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
    let previous = gate.confirmation;
    let previous_shown = gate.shown;
    let back = gate.accepts_back(visit, bp.settings.network_privacy_back.take());
    let shown = gate.present(visit, frame, view, down, edge, body, escape || back);
    let confirmation = gate.confirmation;
    bp.settings.network_privacy_back = confirmation.map(|c| (c.visit.visit, c.visit.opened, false));
    ctx.data_mut(|d| d.insert_temp(id, gate));
    let review_closed = previous.is_some_and(|old| Some(old.visit) == visit)
        && confirmation.is_none()
        && (back || bp.focus.current.is_some_and(|id| id == row_id(CONFIRM) || id == row_id(CANCEL)));
    let pending_action_retired = previous.is_none() && confirmation.is_none()
        && retired_pending_action(previous_shown, shown)
            .is_some_and(|key| bp.focus.current == Some(row_id(key)));
    if body && (review_closed || pending_action_retired) {
        // A refreshed readback or Escape removed the review. Do not strand
        // focus on a missing action, or restore it into another session.
        focus_row(bp, KEY);
    }

    if body && confirmation.is_none() && bp.focus.current == Some(row_id(KEY))
        && pending_picker_cancel(previous_shown, shown)
    {
        // focus_row retires this frame's press before the new action is drawn.
        focus_row(bp, CANCEL);
    }
    rows.push(Row::Info { label: t!("More").into(), value: String::new() });
    let Some(shown) = shown else {
        bp.settings.listed_dropdown.retire_row(OVERLAY, row_id(KEY));
        rows.push(unavailable_row());
        return;
    };
    let row = if confirmation.is_some() {
        // The explicit review owns Cancel/Back; do not let a second picker
        // open behind it and compete for the same Back edge.
        Row::Info { label: t!("Steam Networking").into(), value: note(Some(view)) }
    } else {
        picker_row(shown, i18n::language())
    };
    if matches!(&row, Row::Info { .. }) {
        // Invalidate a retained sheet before it can consume the old indices.
        bp.settings.listed_dropdown.retire_row(OVERLAY, row_id(KEY));
    }
    rows.push(row);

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
            value: format!("{} → {}", observed_mode(expected.before), mode_label(expected.desired)),
        });
        rows.push(action_row(CANCEL, "", t!("Cancel"), act(move |bp, f, ctx| {
            let allowed = admitted(bp, f, ctx, shown, CANCEL);
            let actual = f.app.network_privacy_view();
            let id = gate_key(ctx);
            let removed = ctx.data_mut(|d| {
                let mut gate = d.get_temp::<Gate>(id).unwrap_or_default();
                let removed = gate.accept(shown, actual, allowed) && gate.cancel(expected);
                d.insert_temp(id, gate);
                removed
            });
            if removed {
                bp.settings.network_privacy_back = None;
                focus_row(bp, KEY);
            }
            ctx.request_repaint();
        })));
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
                bp.settings.network_privacy_back = None;
                focus_row(bp, KEY);
            }
            ctx.request_repaint();
        })));
    } else if pending_action(view) == Some(CANCEL) {
        // A pending relaxation can be cancelled before storage confirms it.
        rows.push(action_row(CANCEL, "", t!("Cancel"), act(move |bp, f, ctx| {
            accept_choice(bp, f, ctx, shown, CANCEL, shown.view.mode);
        })));
    } else if pending_action(view) == Some(RETRY) && let Some(desired) = retry_target(view) {
        rows.push(action_row(RETRY, "", t!("Try again"), act(move |bp, f, ctx| {
            accept_choice(bp, f, ctx, shown, RETRY, desired);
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
    fn m24l_network_privacy_does_not_display_a_pending_or_failed_relaxation_as_current() {
        let before = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let pending = NetworkShareView { pending: Some(3), ..before };
        let rejected = NetworkShareView { failed: Some(3), ..before };
        let observed = NetworkShareView { mode: 3, ..before };
        assert_eq!(observed_mode(before), t!("Never"));
        assert_eq!(observed_mode(pending), t!("Never"));
        assert_eq!(observed_mode(rejected), t!("Never"));
        assert!(note(Some(pending)).ends_with(t!("Pending")));
        assert!(note(Some(rejected)).ends_with(t!("Failed")));
        assert_eq!(observed_mode(observed), t!("Always"));
        assert_eq!(observed_mode(NetworkShareView::default()), t!("Unavailable"));
    }

    #[test]
    fn m25n_network_privacy_never_selects_an_unpublished_readback() {
        for mode in 0..=4 {
            let view = NetworkShareView { mode, ..Default::default() };
            assert_eq!(selected_mode(view), None);
            assert_eq!(observed_mode(view), t!("Unavailable"));
            let live = NetworkShareView { published: true, ..view };
            assert_eq!(selected_mode(live), (mode < 4).then_some(mode as usize));
        }
    }

    #[test]
    fn m25n_network_privacy_return_is_only_for_the_same_painted_visit() {
        let live = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let old = Shown { visit: visit(7, 8), frame: 10, view: NetworkShareView {
            pending: Some(3), ..live
        }, offer: 1, blocked: false };
        let fail = Shown { frame: 11, view: NetworkShareView { failed: Some(3), ..live }, ..old };
        let ready = Shown { frame: 12, view: live, ..old };
        assert_eq!(retired_pending_action(Some(old), Some(fail)), Some(CANCEL));
        assert_eq!(retired_pending_action(Some(fail), Some(ready)), Some(RETRY));
        assert_eq!(retired_pending_action(Some(old), Some(ready)), None);
        for wrong in [visit(6, 8), visit(7, 9), Visit { visit: 99, ..old.visit }] {
            assert_eq!(retired_pending_action(Some(fail), Some(Shown { visit: wrong, ..ready })), None);
        }
        assert_eq!(retired_pending_action(Some(old), Some(Shown { frame: 11, ..old })), None);
        assert_eq!(retired_pending_action(Some(old), None), None);
    }

    #[test]
    fn m24l_network_privacy_cancel_drops_only_the_exact_review() {
        let view = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let mut gate = Gate::default();
        let v = visit(7, 8);
        gate.present(Some(v), 1, view, false, false, true, false);
        let shown = gate.present(Some(v), 2, view, false, false, true, false).unwrap();
        assert!(gate.accept(shown, view, true));
        assert!(gate.stage(shown, 3));
        let stale = gate.confirmation.unwrap();
        let next = gate.present(Some(v), 3, view, false, false, true, false).unwrap();
        let current = gate.confirmation.unwrap();
        assert!(!gate.cancel(stale));
        assert!(gate.accept(next, view, true));
        assert!(gate.cancel(current));
        assert_eq!(gate.take_confirmed(next, current), None);
        assert_eq!(observed_mode(next.view), t!("Never"));
    }

    #[test]
    fn m24l_network_privacy_back_cancels_only_the_retained_visit() {
        let view = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let mut gate = Gate::default();
        let v = visit(7, 8);
        gate.present(Some(v), 1, view, false, false, true, false);
        let shown = gate.present(Some(v), 2, view, false, false, true, false).unwrap();
        assert!(gate.accept(shown, view, true) && gate.stage(shown, 3));
        let previous = gate.confirmation.unwrap();
        assert!(!gate.accepts_back(Some(v), Some((v.visit, v.opened, false))));
        assert!(!gate.accepts_back(Some(v), Some((v.visit + 1, v.opened, true))));
        assert!(!gate.accepts_back(Some(v), Some((v.visit, v.opened + 1, true))));
        assert!(!gate.accepts_back(Some(visit(7, 9)), Some((v.visit, v.opened, true))));
        let back = gate.accepts_back(Some(v), Some((v.visit, v.opened, true)));
        assert!(back);
        let returned = gate.present(Some(v), 3, view, false, false, true, back).unwrap();
        assert!(gate.confirmation.is_none());
        assert_eq!(gate.take_confirmed(returned, previous), None);
        assert_eq!(observed_mode(returned.view), t!("Never"));
    }

    #[test]
    fn m26l_network_privacy_real_picker_retires_when_the_offer_changes() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let v = visit(7, 8);
            let live = NetworkShareView { mode: 1, published: true, ..Default::default() };
            let mut gate = Gate::default();
            let frame = ctx.cumulative_frame_nr();
            let initial = gate.present(Some(v), frame, live, false, false, true, false).unwrap();
            let mut dropdown = ListedDropdown::default();
            let mut route = |shown: Shown, open| {
                let step = keyed_menu_step(offer_entries(shown, i18n::language()), selected_mode(shown.view), |_, _, _, _| {});
                let origin = ListedChoiceOrigin { section: OVERLAY, row: row_id(KEY),
                    title: t!("Steam Networking").into(), value: observed_mode(shown.view).into(),
                    options: step.menu.clone().unwrap() };
                dropdown.route_row(ctx, origin, step, open);
                dropdown.fresh.is_some()
            };
            assert!(route(initial, true));
            let identical = gate.present(Some(v), frame, live, false, false, true, false).unwrap();
            assert!(route(identical, false));
            // A changed attempt with the same owner, epoch and visible value.
            let same_owner_reconnected = Visit { owner: ScreenshotUiScope::synthetic(7, 8, Some(4)), ..v };
            let reconnected = gate.present(Some(same_owner_reconnected), frame, live,
                false, false, true, false).unwrap();
            assert!(!route(reconnected, false));
            // Returning to the identical visible value in the same frame may
            // not revive the original menu or its callback (ABA).
            let returned = gate.present(Some(v), frame, live, false, false, true, false).unwrap();
            assert!(!route(returned, false));
            assert!(!gate.accept(initial, live, true));
            assert_eq!(dropdown.close(ctx), Some((OVERLAY, row_id(KEY))));
            assert!(dropdown.fresh.is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn m26l_network_privacy_offline_or_readback_change_cannot_reuse_offer() {
        let v = visit(7, 8);
        let live = NetworkShareView { mode: 1, published: true, ..Default::default() };
        let mut gate = Gate::default();
        let first = gate.present(Some(v), 10, live, false, false, true, false).unwrap();
        let stable = gate.present(Some(v), 11, live, false, false, true, false).unwrap();
        assert_eq!(first.offer, stable.offer);
        let failed = NetworkShareView { failed: Some(3), ..live };
        let failure = gate.present(Some(v), 12, failed, false, false, true, false).unwrap();
        assert_ne!(stable.offer, failure.offer);
        assert_eq!(observed_mode(failed), observed_mode(live));
        assert!(!gate.accept(stable, failed, true));
        assert!(gate.present(None, 13, NetworkShareView::default(), true, false, false, false).is_none());
        let switched = gate.present(Some(visit(9, 8)), 14, live, false, true, true, false).unwrap();
        assert_ne!(failure.offer, switched.offer);
        assert!(!gate.accept(switched, live, true));
        let returned = gate.present(Some(v), 15, live, false, false, true, false).unwrap();
        assert_ne!(first.offer, returned.offer);
        assert!(!gate.accept(first, live, true));
    }

    #[test]
    fn m26l_network_privacy_unpublished_recovery_never_selects_cached_broader_intent() {
        for mode in MODES {
            let unavailable = NetworkShareView { mode, failed: Some(3), ..Default::default() };
            assert_eq!(offered_modes(unavailable).collect::<Vec<_>>(), [NEVER]);
            assert_eq!(selected_mode(unavailable), None);
            assert_eq!(mode_pick(unavailable, ChoiceChange::Pick(0)), Some(NEVER));
            assert_eq!(mode_pick(unavailable, ChoiceChange::Pick(1)), None);
            assert_eq!(mode_pick(unavailable, ChoiceChange::Step(1)), None);
            assert_eq!(retry_target(unavailable), (mode == NEVER).then_some(NEVER));
            assert_eq!(pending_action(unavailable), (mode == NEVER).then_some(RETRY));
            assert!(note(Some(unavailable)).ends_with(t!("Failed")));
        }
        let reopened = NetworkShareView { mode: NEVER, published: true, failed: Some(3), ..Default::default() };
        assert_eq!(offered_modes(reopened).collect::<Vec<_>>(), MODES);
        assert_eq!(retry_target(reopened), Some(3));
        assert!(network_share_requires_confirmation(reopened.mode, retry_target(reopened).unwrap()));
    }

    #[test]
    fn w53_network_privacy_pending_picker_lists_only_actionable_modes() {
        use crate::bigpicture::settings::dropdowns::SettingsDropdownFrame;

        let never = NetworkShareView { mode: NEVER, published: true, ..Default::default() };
        let no_action = NetworkShareView { pending: Some(3), ..never };
        let narrower = NetworkShareView { mode: 2, ..no_action };
        assert_eq!(pending_action(no_action), Some(CANCEL));
        assert_eq!(pending_action(narrower), Some(CANCEL));
        assert_eq!(pending_action(NetworkShareView { pending: Some(NEVER), ..never }), None);
        assert_eq!(mode_pick(no_action, ChoiceChange::Pick(0)), None);
        assert_eq!(mode_pick(narrower, ChoiceChange::Pick(0)), Some(NEVER));
        assert_eq!(mode_pick(narrower, ChoiceChange::Pick(1)), None);
        assert_eq!(mode_pick(NetworkShareView { published: false, ..narrower }, ChoiceChange::Pick(0)), Some(NEVER));

        let failed = NetworkShareView { failed: Some(3), ..never };
        let saved = NetworkShareView { mode: 3, ..never };
        assert_eq!(pending_action(failed), Some(RETRY));
        assert_eq!(pending_action(saved), None);
        for (lang, scale) in [(i18n::Lang::SimplifiedChinese, 1.0), (i18n::Lang::French, 1.5)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1090.0, 750.0));
            let mut dropdown = ListedDropdown::default();
            let mut gate = Gate::default();
            let v = visit(7, 8);
            let mut time = 0.0;

            // Feed the production Settings row into its actual retained sheet
            // renderer, not an imitation or an account-backed writer.
            let mut drive = |view, open, select, events: Vec<egui::Event>, expected: &[u8]| {
                time += 0.25;
                let mut result = None;
                let mut offer = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(time), events,
                    ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    let (down, edge) = ctx.input(|i| (i.pointer.primary_down(),
                        i.pointer.primary_pressed() || i.pointer.primary_released()));
                    let shown = gate.present(Some(v), ctx.cumulative_frame_nr(), view,
                        down, edge, true, false).unwrap();
                    offer = Some(shown);
                    match picker_row(shown, lang) {
                        Row::Info { label, value } => {
                            assert!(expected.is_empty());
                            assert_eq!(label, i18n::tr_for_language(lang, "Steam Networking"));
                            assert!(value.starts_with(observed_mode_for(view, lang)));
                            assert!(value.contains(i18n::tr_for_language(lang, "Saving settings…")));
                            assert!(value.ends_with(i18n::tr_for_language(lang, "Pending")));
                            dropdown.retire_row(OVERLAY, row_id(KEY));
                        }
                        Row::Choice { label, note, value, step, .. } => {
                            let options = step.menu.clone().expect("a live picker has at least one option");
                            assert_eq!(options.entries.iter().map(|(_, label)| label.as_str()).collect::<Vec<_>>(),
                                expected.iter().map(|&mode| mode_label_for(mode, lang)).collect::<Vec<_>>());
                            assert_eq!(options.selected, expected.iter().position(|&mode| mode == view.mode));
                            assert_eq!(value, observed_mode_for(view, lang));
                            if view.pending.is_some() {
                                assert!(note.contains(i18n::tr_for_language(lang, "Saving settings…")));
                            }
                            let origin = ListedChoiceOrigin { section: OVERLAY, row: row_id(KEY), title: label, value, options };
                            dropdown.route_row(ctx, origin, step, open);
                        }
                        _ => panic!("network privacy row acquired an unexpected action"),
                    }
                    let input = SettingsDropdownFrame { confirm: select, ..Default::default() };
                    result = dropdown.draw(ui, screen, scale, &input, None)
                        .map(|(section, source, pick)| {
                            assert_eq!((section, source), (OVERLAY, row_id(KEY)));
                            pick.map(|(_, index)| mode_pick(shown.view, ChoiceChange::Pick(index))
                                .expect("draw can only return a currently actionable index"))
                        });
                    if result.flatten().is_some() {
                        assert!(gate.accept(shown, view, true));
                    }
                });
                textures.finish(&mut out);
                (result, offer.unwrap())
            };

            drive(never, true, false, vec![], &MODES);
            let (_, ready) = drive(never, false, false, vec![], &MODES);
            let pos = screen.center();
            let edge = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            // A full old gesture and confirm on the readback-change frame cannot
            // select the old wider entry or reach any policy callback.
            let (stale, blocked) = drive(no_action, true, true, vec![edge(true), edge(false)], &[]);
            assert_eq!(stale, Some(None));
            assert_ne!(ready.offer, blocked.offer);
            assert_eq!(drive(no_action, true, true, vec![], &[]).0, None);

            // A new sheet for Friends -> pending Always really paints only Never.
            assert_eq!(drive(narrower, true, false, vec![], &[NEVER]).0, None);
            drive(narrower, false, false, vec![], &[NEVER]);
            assert_eq!(drive(narrower, false, true, vec![], &[NEVER]).0, Some(Some(NEVER)));

            drive(narrower, true, false, vec![], &[NEVER]);
            let (_, old) = drive(narrower, false, false, vec![], &[NEVER]);
            let (retired, new) = drive(failed, false, true, vec![], &MODES);
            assert_eq!(retired, Some(None));
            assert_ne!(old.offer, new.offer);
            drive(failed, true, false, vec![], &MODES);
            drive(failed, false, false, vec![], &MODES);
            assert_eq!(drive(saved, false, true, vec![], &MODES).0, Some(None));
        }
    }

    #[test]
    fn m43c_network_privacy_pending_picker_follows_current_cancel_and_readback() {
        let v = visit(7, 8);
        let never = NetworkShareView { mode: NEVER, published: true, ..Default::default() };
        let mut gate = Gate::default();
        gate.present(Some(v), 1, never, false, false, true, false);
        let choice = gate.present(Some(v), 2, never, false, false, true, false).unwrap();
        assert!(gate.accept(choice, never, true) && gate.stage(choice, 3));
        gate.present(Some(v), 3, never, false, false, true, false);
        let confirm = gate.present(Some(v), 4, never, false, false, true, false).unwrap();
        let review = gate.confirmation.unwrap();
        assert!(gate.accept(confirm, never, true));
        assert_eq!(gate.take_confirmed(confirm, review), Some(3));

        let pending = NetworkShareView { pending: Some(3), ..never };
        let waiting = gate.present(Some(v), 5, pending, false, false, true, false).unwrap();
        assert!(pending_picker_cancel(Some(confirm), Some(waiting)));
        assert_eq!(pending_action(waiting.view), Some(CANCEL));
        assert_eq!(observed_mode(waiting.view), t!("Never"));
        assert!(!gate.accept(confirm, pending, true));
        assert!(!pending_picker_cancel(Some(confirm), Some(Shown { frame: 4, ..waiting })));
        assert!(!pending_picker_cancel(Some(confirm), Some(Shown { frame: 6, ..waiting })));
        assert!(!pending_picker_cancel(Some(confirm), Some(Shown { visit: visit(7, 9), ..waiting })));
        assert!(!pending_picker_cancel(Some(confirm), None));
        let narrower = NetworkShareView { mode: 2, ..pending };
        assert!(!pending_picker_cancel(Some(Shown { view: NetworkShareView { mode: 2, ..never }, ..confirm }),
            Some(Shown { view: narrower, ..waiting })));
        assert!(!pending_picker_cancel(Some(confirm),
            Some(Shown { view: NetworkShareView { pending: Some(NEVER), ..never }, ..waiting })));

        let failed = NetworkShareView { failed: Some(3), ..never };
        let readback = gate.present(Some(v), 6, failed, false, false, true, false).unwrap();
        assert_eq!(retired_pending_action(Some(waiting), Some(readback)), Some(CANCEL));
        assert_eq!(pending_action(readback.view), Some(RETRY));
        assert_eq!(observed_mode(readback.view), t!("Never"));
        assert!(!gate.accept(waiting, failed, true));
    }

    #[test]
    fn w50_network_share_dropdown_rejects_movement_and_stale_confirmation() {
        let view = NetworkShareView { mode: 1, published: true, ..Default::default() };
        for (index, mode) in MODES.into_iter().enumerate() {
            assert_eq!(mode_pick(view, ChoiceChange::Pick(index)), Some(mode));
        }
        assert_eq!(mode_pick(view, ChoiceChange::Pick(4)), None);
        assert_eq!(mode_pick(view, ChoiceChange::Step(1)), None);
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
    #[test]
    fn m46n_network_privacy_pending_and_failed_target_stay_separate_from_actual() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut gate = Gate::default();
            let v = visit(7, 8);
            let actual = NetworkShareView { mode: NEVER, published: true, ..Default::default() };
            let waiting = NetworkShareView { pending: Some(3), ..actual };
            let failed = NetworkShareView { failed: Some(3), ..actual };
            let tr = |s| i18n::tr_for_language(lang, s);
            let pending_suffix = format!("{} · {}", mode_label_for(3, lang), tr("Pending"));
            let failed_suffix = format!("{} · {}", mode_label_for(3, lang), tr("Failed"));

            // Real row constructors read the current presentation. The pending
            // broadening has no actionable choices; readback failure restores
            // the chooser, not the failed value as the current selection.
            for (owner, view, expected) in [
                (Some(v), actual, ""),
                (Some(v), waiting, pending_suffix.as_str()),
                (Some(v), failed, failed_suffix.as_str()),
                (Some(v), actual, ""), // explicit cancellation cleared the draft
                (None, failed, ""), // former owner's data must not be displayed
                (Some(visit(7, 9)), NetworkShareView { published: false, ..failed }, ""),
                (Some(visit(7, 9)), actual, ""),
            ] {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let shown = gate.present(owner, ui.ctx().cumulative_frame_nr(), view,
                        false, false, true, false);
                    let row = match shown {
                        Some(shown) => picker_row(shown, lang),
                        None => unavailable_row(),
                    };
                    match row {
                        Row::Info { value, .. } if owner.is_none() => {
                            assert!(!value.contains(mode_label_for(3, i18n::language())));
                        }
                        Row::Info { value, .. } => {
                            assert_eq!(view, waiting);
                            assert!(value.starts_with(mode_label_for(NEVER, lang)));
                            assert!(value.ends_with(expected), "pending action target is absent: {value}");
                        }
                        Row::Choice { note, value, step, .. } => {
                            if view.published {
                                assert_eq!(value, mode_label_for(NEVER, lang));
                                assert_eq!(step.menu.unwrap().selected, Some(usize::from(NEVER)));
                            } else {
                                assert_eq!(value, tr("Unavailable"));
                                assert_eq!(step.menu.unwrap().selected, None);
                            }
                            if expected.is_empty() {
                                assert!(!note.contains(mode_label_for(3, lang)));
                            } else {
                                assert!(note.ends_with(expected), "failed action target is absent: {note}");
                            }
                        }
                        _ => panic!("unexpected network privacy row"),
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            for view in [
                NetworkShareView { pending: Some(4), ..actual },
                NetworkShareView { failed: Some(4), ..actual },
            ] {
                let note = note_for(Some(view), lang);
                // Do not describe an invalid mode as the edit target.
                assert!(!note.contains(tr("Unavailable")));
            }
        }
    }


    #[test]
    fn m49b_network_privacy_fail_retry_cancel_requires_fresh_input() {
        let v = visit(7, 8);
        let live = NetworkShareView { mode: NEVER, published: true, ..Default::default() };
        let saving = NetworkShareView { pending: Some(3), ..live };
        let failed = NetworkShareView { failed: Some(3), ..live };
        let mut gate = Gate::default();
        gate.present(Some(v), 1, live, false, false, true, false);
        let picker = gate.present(Some(v), 2, live, false, false, true, false).unwrap();
        assert!(gate.accept(picker, live, true) && gate.stage(picker, 3));
        let neutral = gate.present(Some(v), 3, live, false, false, true, false).unwrap();
        assert_eq!(gate.take_confirmed(neutral, gate.confirmation.unwrap()), None);
        let confirm = gate.present(Some(v), 4, live, true, true, true, false).unwrap();
        let first_review = gate.confirmation.unwrap();
        assert!(gate.accept(confirm, live, true));
        assert_eq!(gate.take_confirmed(confirm, first_review), Some(3));
        assert!(!gate.accept(confirm, live, true));

        let pending = gate.present(Some(v), 5, saving, true, false, true, false).unwrap();
        assert_eq!(selected_mode(pending.view), Some(usize::from(NEVER)));
        assert!(pending_picker_cancel(Some(confirm), Some(pending)));
        assert_eq!(pending_action(pending.view), Some(CANCEL));
        assert!(!gate.accept(pending, saving, true));
        let failure = gate.present(Some(v), 6, failed, false, true, true, false).unwrap();
        assert_eq!(retired_pending_action(Some(pending), Some(failure)), Some(CANCEL));
        assert_eq!(selected_mode(failure.view), Some(usize::from(NEVER)));
        assert_eq!(pending_action(failure.view), Some(RETRY));
        assert!(!gate.accept(pending, failed, true));
        assert!(!gate.accept(failure, failed, true));

        gate.present(Some(v), 7, failed, false, false, true, false);
        let fresh = gate.present(Some(v), 8, failed, true, true, true, false).unwrap();
        let retry = retry_target(fresh.view).unwrap();
        assert_eq!(retry, 3);
        assert!(gate.accept(fresh, failed, true) && gate.stage(fresh, retry));
        assert!(!gate.accept(fresh, failed, true));
        assert_eq!(gate.take_confirmed(fresh, first_review), None);
        let review = gate.confirmation.unwrap();
        assert_eq!(gate.take_confirmed(fresh, review), None);
        gate.present(Some(v), 9, failed, false, true, true, false);
        gate.present(Some(v), 10, failed, false, false, true, false);
        let cancel = gate.present(Some(v), 11, failed, true, true, true, false).unwrap();
        let current = gate.confirmation.unwrap();
        assert!(!gate.cancel(review));
        assert!(gate.accept(cancel, failed, true) && gate.cancel(current));
        assert_eq!(gate.take_confirmed(cancel, current), None);
        assert!(!gate.accept(cancel, failed, true));
        assert_eq!(selected_mode(cancel.view), Some(usize::from(NEVER)));

        // Reopening with the same labels and account is not the same visit.
        assert!(gate.present(None, 12, failed, true, false, false, false).is_none());
        let reopened = Visit { visit: v.visit + 1, ..v };
        let release = gate.present(Some(reopened), 13, failed, false, true, true, false).unwrap();
        assert!(!gate.accept(release, failed, true));
        assert!(!gate.accept(cancel, failed, true));
        assert!(gate.confirmation.is_none());
        gate.present(Some(reopened), 14, failed, false, false, true, false);
        let independent = gate.present(Some(reopened), 15, failed, true, true, true, false).unwrap();
        assert!(gate.accept(independent, failed, true));
        assert!(gate.stage(independent, retry_target(independent.view).unwrap()));
        assert_ne!(gate.confirmation.unwrap().visit.visit, current.visit.visit);
    }

    #[test]
    fn m55x_network_choice_return_keeps_unknown_and_confirmed_values_distinct() {
        let known = NetworkShareView { mode: 2, published: true, ..Default::default() };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut gate = Gate::default();
            let initial = visit(7, 8);
            let returned = Visit { visit: initial.visit + 1, ..initial };
            let mut offers = Vec::new();
            for (owner, view, expected, selected) in [
                (Some(initial), known, 2, Some(2)),
                (None, known, u8::MAX, None),
                (Some(returned), NetworkShareView { mode: 254, ..known }, u8::MAX, None),
                (Some(returned), NetworkShareView { published: false, ..known }, u8::MAX, None),
                (Some(returned), known, 2, Some(2)),
                // The narrower request is not the selected value until readback.
                (Some(returned), NetworkShareView { pending: Some(NEVER), ..known }, 2, None),
                (Some(returned), NetworkShareView { mode: NEVER, ..known }, NEVER, Some(1)),
            ] {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let shown = gate.present(owner, ui.ctx().cumulative_frame_nr(), view,
                        false, false, true, false);
                    let Some(shown) = shown else {
                        assert!(matches!(unavailable_row(), Row::Info { .. }));
                        return;
                    };
                    offers.push(shown.offer);
                    let Row::Choice { value, step, .. } = picker_row(shown, lang) else {
                        panic!("expected an explicit available choice");
                    };
                    let menu = step.menu.unwrap();
                    assert_eq!(value, mode_label_for(expected, lang));
                    assert_eq!(menu.selected, selected);
                    if expected == u8::MAX {
                        assert_eq!(menu.entries.len(), 1);
                        assert_eq!(menu.entries[0].1, mode_label_for(NEVER, lang));
                        assert_eq!(mode_pick(view, ChoiceChange::Pick(0)), Some(NEVER));
                        assert_eq!(mode_pick(view, ChoiceChange::Pick(1)), None);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
            }
            assert!(offers.windows(2).all(|w| w[0] != w[1]));
        }
    }

    #[test]
    fn m55x_network_choice_escape_and_return_drop_only_the_local_review() {
        let live = NetworkShareView { mode: 0, published: true, ..Default::default() };
        let v = visit(7, 8);
        let mut gate = Gate::default();
        gate.present(Some(v), 1, live, false, false, true, false);
        let origin = gate.present(Some(v), 2, live, false, false, true, false).unwrap();
        let desired = mode_pick(live, ChoiceChange::Pick(2)).unwrap();
        assert_eq!(desired, 2);
        assert!(gate.accept(origin, live, true) && gate.stage(origin, desired));
        let review = gate.confirmation.unwrap();
        assert_eq!(selected_mode(origin.view), Some(0));

        let escaped = gate.present(Some(v), 3, live, false, false, true, true).unwrap();
        assert!(gate.confirmation.is_none());
        assert_eq!(gate.take_confirmed(escaped, review), None);
        assert_eq!(selected_mode(escaped.view), Some(0));
        assert!(!gate.accept(origin, live, true));

        assert!(gate.present(None, 4, live, false, false, false, false).is_none());
        let returned = Visit { visit: v.visit + 1, ..v };
        let reentered = gate.present(Some(returned), 5, live, false, false, true, false).unwrap();
        assert_ne!(origin.offer, reentered.offer);
        assert_eq!(selected_mode(reentered.view), Some(0));
        assert!(gate.confirmation.is_none());
        assert!(!gate.accept(reentered, live, true));
        let fresh = gate.present(Some(returned), 6, live, false, false, true, false).unwrap();
        assert!(gate.accept(fresh, live, true));
        assert!(gate.stage(fresh, desired));
        assert!(gate.cancel(gate.confirmation.unwrap()));
        assert_eq!(selected_mode(fresh.view), Some(0));
    }
}
