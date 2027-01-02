//! A switch to the official client always needs a fresh action on this notice.
//! Keep the controller out of the shared, next-frame Tab/Enter injection queue.
use super::{BigPicture, Dir, Press};
use egui::{Color32, Context, Event, Key, ModalResponse, PointerButton, Rect, Response};
use std::time::{Duration, Instant};

const TAP: Duration = Duration::from_millis(650);
// Local UI upper bound; the session's owner, request ID and login generation
// checks remain authoritative and can revoke an offer much earlier.
const MAX_HANDOFF_REVIEW: Duration = Duration::from_secs(5 * 60);

// Per-login UI witness, revoked by the existing account-change hook even
// when logout and login are delivered between two paints. Inputs hold Weak
// references and cannot keep a retired login alive.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct LoginWatch {
    observed: bool,
    owner_steam_id: model::SteamId,
    login_generation: u64,
    witness: Option<std::sync::Arc<()>>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LoginWatch {
    pub(super) fn retire(&mut self) {
        self.observed = true;
        self.witness = None;
        self.owner_steam_id = 0;
        self.login_generation = self.login_generation.wrapping_add(1);
    }

    pub(super) fn observe(&mut self, state: &client::State) -> bool {
        let owner = if state.phase == client::state::Phase::LoggedIn { state.steam_id } else { 0 };
        if self.observed && owner == self.owner_steam_id { return false; }
        self.retire();
        self.owner_steam_id = owner;
        self.witness = (owner != 0).then(|| std::sync::Arc::new(()));
        true
    }

    fn stamp(&self) -> LoginStamp {
        LoginStamp { owner_steam_id: self.owner_steam_id, login_generation: self.login_generation,
            witness: self.witness.as_ref().map(std::sync::Arc::downgrade) }
    }
}

#[derive(Clone)]
struct LoginStamp {
    owner_steam_id: model::SteamId,
    login_generation: u64,
    witness: Option<std::sync::Weak<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RequestKey {
    // Older desktop callers without the ARM session observer still have
    // the engine's globally unique request and its per-notice owner check.
    login: Option<(model::SteamId, u64)>,
    request_id: u64,
}

#[derive(Default)]
pub(crate) struct Input {
    login: Option<LoginStamp>,
    back: bool,
    next: Option<bool>,
    body_step: Option<f32>,
    down: Option<Button>,
    up: Option<Button>,
    tap: Option<Instant>,
    ambiguous: bool,
}

#[derive(Copy, Clone, PartialEq)]
enum Button {
    Pad,
    Key(Key),
    Pointer,
}

// These higher scopes own the pad and keyboard, including a locked session
// whose PIN prompt has not yet painted. ROOT uses this before and after draw.
pub(crate) fn launch_notices_uncovered(bp: &BigPicture) -> bool {
    !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.is_lock_screen_active()
}

impl Input {
    pub(crate) fn take_for_notice(
        bp: &mut BigPicture, consent: &mut Consent, eligible: bool,
    ) -> Option<Self> {
        if eligible && launch_notices_uncovered(bp) {
            Some(Self::take(bp))
        } else {
            *consent = Consent::default();
            // Retire only the handoff release, not the higher owner's queue,
            // modal keys or pointer hint.
            bp.handoff_tap = None;
            None
        }
    }

    fn press(&mut self, button: Button) {
        // Input is reduced to one press and one release per frame. Never
        // pair a release left over from an earlier press with a later down.
        self.ambiguous |= self.down.replace(button).is_some() || self.up.is_some();
    }

    fn release(&mut self, button: Button) {
        self.ambiguous |= self.up.replace(button).is_some();
    }

    pub(crate) fn take(bp: &mut BigPicture) -> Self {
        let mut input = Self::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if bp.odin.handoff_login.observed { input.login = Some(bp.odin.handoff_login.stamp()); }
        let tap = bp.handoff_tap.take();
        if bp.active {
            bp.modal_keys.clear();
            bp.pointer_hint = None;
            input.tap = tap;
            for press in bp.queued.drain(..) {
                match press {
                    Press::B => input.back = true,
                    Press::A => input.press(Button::Pad),
                    Press::Move(dir) => {
                        input.next = Some(matches!(dir, Dir::Down | Dir::Right));
                        input.body_step = match dir {
                            Dir::Up => Some(64.0),
                            Dir::Down => Some(-64.0),
                            _ => None,
                        };
                    }
                    _ => input.ambiguous = true,
                }
            }
        }
        input
    }

    fn keys(&mut self, open: &Response, selected: bool) {
        open.ctx.input_mut(|i| {
            i.events.retain(|event| {
                if matches!(*event, Event::Key {
                    key: Key::Escape, physical_key: Some(_), pressed: true, repeat: false, modifiers,
                } if !modifiers.any()) {
                    self.back = true;
                    return false;
                }
                match *event {
                    // Native arrows, Tab and action keys have a physical key.
                    // BigPicture::feed_input injects synthetic keys without one.
                    Event::Key { key, physical_key: Some(_), pressed, repeat, modifiers } => match key {
                        Key::Enter | Key::Space if repeat || modifiers.any() => self.ambiguous = true,
                        Key::Enter | Key::Space if pressed => self.press(Button::Key(key)),
                        Key::Enter | Key::Space => self.release(Button::Key(key)),
                        Key::Tab if pressed && !repeat && !modifiers.alt && !modifiers.ctrl
                            && !modifiers.command && !modifiers.mac_cmd => {
                            self.next = Some(!self.next.unwrap_or(selected));
                        }
                        Key::ArrowUp | Key::ArrowLeft if pressed && !repeat && !modifiers.any() => self.next = Some(false),
                        Key::ArrowDown | Key::ArrowRight if pressed && !repeat && !modifiers.any() => self.next = Some(true),
                        Key::Tab | Key::ArrowUp | Key::ArrowLeft | Key::ArrowDown | Key::ArrowRight if pressed => {
                            self.ambiguous = true;
                        }
                        _ => {}
                    },
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                        if !pressed {
                            self.release(Button::Pointer);
                        } else if open.rect.contains(pos) {
                            self.press(Button::Pointer);
                        } else {
                            self.ambiguous = true;
                        }
                    }
                    _ => {}
                }
                true
            });
        });
        if self.tap.is_some() {
            self.release(Button::Pad);
        }
    }
}

/// Only the explanatory body scrolls. A vertical pad step scrolls long
/// copy instead of changing the action; short notices retain the old route.
pub(crate) fn review_body(
    ui: &mut egui::Ui,
    max_height: f32,
    input: &mut Input,
    content: impl FnOnce(&mut egui::Ui),
) {
    if max_height <= 0.0 {
        return;
    }
    let step = input.body_step.filter(|_| !input.back && ui.ctx().current_pass_index() == 0);
    let scroll = egui::ScrollArea::vertical()
        .id_salt("steam-handoff-review-body")
        .max_height(max_height)
        .min_scrolled_height(0.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if let Some(dy) = step {
                ui.scroll_with_delta(egui::vec2(0.0, dy));
            }
            content(ui);
        });
    if step.is_some() && scroll.content_size.y > scroll.inner_rect.height() {
        input.next = None;
        input.ambiguous = true;
    }
}

// One bounded entry per egui context, not one timer per historical request.
// Losing window focus resets Consent in the caller; it must not extend a
// displayed notice's life or resurrect a choice already sent to the client.
#[derive(Clone, Copy)]
struct ReviewWindow {
    layer: egui::LayerId,
    key: RequestKey,
    created: Instant,
    resolved: bool,
}

// Coordinates alone are insufficient: a DPI/zoom change can keep the
// logical rectangles identical while moving the real hit target.
#[derive(Clone, Copy, PartialEq)]
struct ActionLayout {
    viewport: Rect,
    pixels_per_point: f32,
    layer: egui::LayerId,
    cancel: (egui::Id, Rect),
    open: (egui::Id, Rect),
}

impl ActionLayout {
    fn visible(cancel: &Response, open: &Response) -> Option<Self> {
        let ctx = &open.ctx;
        let viewport = ctx.content_rect();
        let pixels_per_point = ctx.pixels_per_point();
        let layer = open.layer_id;
        // These are native (untransformed) modal controls. Do not reuse the
        // token if a host starts transforming the layer independently.
        if cancel.layer_id != layer
            || !viewport.is_finite()
            || !viewport.is_positive()
            || ctx.layer_transform_to_global(layer)
                .is_some_and(|t| t != egui::emath::TSTransform::IDENTITY)
            || !pixels_per_point.is_finite()
            || pixels_per_point <= 0.0
            || ![cancel, open].into_iter().all(|r| {
                r.enabled()
                    && r.rect.is_finite()
                    && r.rect.is_positive()
                    && viewport.contains_rect(r.rect)
                    && r.interact_rect.contains_rect(r.rect)
            })
        {
            return None;
        }

        Some(Self {
            viewport, pixels_per_point, layer,
            cancel: (cancel.id, cancel.rect),
            open: (open.id, open.rect),
        })
    }

    fn covered(cancel: &Response, open: &Response) -> bool {
        let ctx = &open.ctx;
        let layer = open.layer_id;
        // Egui's top-modal flag uses the previous frame. Also look at paint
        // already present in this pass, including non-interactive overlays.
        // At equal ordering, treat potentially overlapping layers as
        // obscurers rather than guessing whether focus still grants consent.
        let foreground = ctx.memory(|m| m.areas().visible_layer_ids());
        let viewport_rect = ctx.content_rect();
        let targets = [cancel.rect, open.rect];
        foreground.into_iter().filter(|l| *l != layer && l.order >= layer.order).any(|l| {
            let to_global = ctx.layer_transform_to_global(l);
            // A newly shown egui Modal registers its input-blocking backdrop
            // before it has visible paint. During Area sizing the child is
            // invisible, so neither the old top-modal flag nor paint alone
            // can establish that this lower notice still owns Back.
            let has_current_backdrop = viewport_rect.is_finite()
                && viewport_rect.is_positive()
                && ctx.viewport(|viewport| {
                    viewport.this_pass.widgets.get_layer(l).any(|widget| {
                        if widget.parent_id != l.id
                            || widget.sense != (egui::Sense::CLICK | egui::Sense::DRAG)
                        {
                            return false;
                        }
                        let bounds = widget.interact_rect.intersect(widget.rect);
                        let bounds = to_global.map_or(bounds, |transform| transform * bounds);
                        bounds.is_finite() && bounds.contains_rect(viewport_rect)
                    })
                });
            has_current_backdrop || ctx.graphics(|g| g.get(l).is_some_and(|paint| paint.all_entries().any(|entry| {
                let bounds = entry.clip_rect.intersect(entry.shape.visual_bounding_rect());
                let bounds = to_global.map_or(bounds, |t| t * bounds);
                targets.iter().any(|r| r.intersect(bounds).is_positive())
            })))
        })
    }
}

pub(crate) struct Consent {
    created: Instant,
    bound_request: Option<RequestKey>,
    shown: Option<u64>,
    last_frame: Option<u64>,
    layout: Option<ActionLayout>,
    selected: Option<Instant>,
    held: Option<(Button, f64)>,
    resolved_request: Option<RequestKey>,
}

impl Default for Consent {
    fn default() -> Self {
        Self {
            created: Instant::now(), bound_request: None, shown: None,
            last_frame: None, layout: None, selected: None, held: None, resolved_request: None,
        }
    }
}

pub(crate) fn focused(ctx: &Context) -> bool {
    ctx.input(|i| {
        i.raw.focused && i.viewport().focused != Some(false) && i.viewport().minimized != Some(true)
            && !i.events.iter().any(|e| matches!(e, Event::WindowFocused(false)))
    })
}

fn focus_ring_style(steam_skin: bool) -> (f32, f32, f32) {
    if steam_skin {
        (3.0, 4.0, 2.5)
    } else {
        (3.0, 6.0, 2.0)
    }
}

impl Consent {
    /// Single-use per-`request_id` wrapper around [`Self::decide`]. Once a
    /// `request_id` has been resolved (approved or cancelled), duplicate `A` /
    /// `Enter` releases in rapid frames or extra UI passes can never emit a
    /// second `ResolveSteamHandoff`.
    pub(crate) fn decide_for_request(
        &mut self,
        request_id: u64,
        input: Input,
        modal: &ModalResponse<(Response, Response)>,
        accent: Color32,
    ) -> Option<bool> {
        self.decide_for_request_at(request_id, input, modal, accent, Instant::now())
    }

    fn decide_for_request_at(
        &mut self, request_id: u64, input: Input,
        modal: &ModalResponse<(Response, Response)>, accent: Color32, now: Instant,
    ) -> Option<bool> {
        let cancel = &modal.inner.0;
        let ctx = &cancel.ctx;
        if !self.owns_pass(modal) {
            return None;
        }
        let login = input.login.as_ref().map(|s| (s.owner_steam_id, s.login_generation));
        let key = RequestKey { login, request_id };
        let revoked = input.login.as_ref().is_some_and(|s| s.owner_steam_id == 0
            || s.witness.as_ref().is_some_and(|w| w.strong_count() == 0));
        if revoked || self.bound_request.is_some_and(|old| old.login != login) {
            // Fail closed before looking at an A release, key, pointer or Back.
            let first = self.resolved_request.is_none();
            self.resolved_request = Some(self.bound_request.unwrap_or(key));
            self.reset_interaction();
            cancel.request_focus();
            return first.then_some(false);
        }
        if self.bound_request.is_some_and(|old| old != key) {
            self.reset_interaction();
            cancel.request_focus();
            return None;
        }
        self.bound_request = Some(key);
        let slot = egui::Id::unique("aurora-steam-handoff-review-window");
        let mut window = ctx.data_mut(|d| {
            let old = d.get_temp::<ReviewWindow>(slot);
            let current = old.filter(|w| w.layer == cancel.layer_id && w.key == key)
                .unwrap_or(ReviewWindow {
                    layer: cancel.layer_id, key, created: self.created, resolved: false,
                });
            d.insert_temp(slot, current);
            current
        });
        if self.resolved_request == Some(key) || window.resolved {
            self.reset_interaction();
            return None;
        }
        let remaining = now.checked_duration_since(window.created)
            .and_then(|age| MAX_HANDOFF_REVIEW.checked_sub(age))
            .filter(|time| !time.is_zero());
        let decision = if let Some(remaining) = remaining {
            ctx.request_repaint_after(remaining);
            self.decide_owned(input, modal, accent)
        } else {
            // Check before consuming a same-frame click or A/Enter release.
            cancel.request_focus();
            Some(false)
        };
        if decision.is_some() {
            self.resolved_request = Some(key);
            self.reset_interaction();
            window.resolved = true;
            ctx.data_mut(|d| d.insert_temp(slot, window));
        }
        decision
    }

    fn reset_interaction(&mut self) {
        self.shown = None;
        self.last_frame = None;
        self.layout = None;
        self.selected = None;
        self.held = None;
    }

    fn owns_pass(&mut self, modal: &ModalResponse<(Response, Response)>) -> bool {
        let (cancel, open) = &modal.inner;
        let ctx = &open.ctx;
        // Egui has no previous modal on a genuine first frame. Permit its
        // safe Back only if no current pass paint or popup superseded it.
        let top_or_first = modal.is_top_modal || ctx.memory(|m| m.top_modal_layer().is_none());
        if !top_or_first || modal.any_popup_open || egui::Popup::is_any_open(ctx)
            || ctx.will_discard() || !focused(ctx) || ActionLayout::covered(cancel, open)
        {
            self.reset_interaction();
            return false;
        }
        true
    }

    #[cfg(test)]
    fn decide(
        &mut self, input: Input, modal: &ModalResponse<(Response, Response)>, accent: Color32,
    ) -> Option<bool> {
        if !self.owns_pass(modal) {
            return None;
        }
        self.decide_owned(input, modal, accent)
    }

    fn decide_owned(
        &mut self,
        mut input: Input,
        modal: &ModalResponse<(Response, Response)>,
        accent: Color32,
    ) -> Option<bool> {
        let (cancel, open) = &modal.inner;
        let ctx = &open.ctx;
        let frame = ctx.cumulative_frame_nr();
        let first_pass = ctx.current_pass_index() == 0;
        // A missed modal frame invalidates both the choice and the press
        // that preceded it. Back remains available even on the first frame.
        if first_pass && self.last_frame.is_some_and(|last| frame > last.saturating_add(1)) {
            self.reset_interaction();
        }
        if first_pass {
            input.keys(open, self.selected.is_some());
            // ModalResponse::should_close also consumes untyped Escape,
            // including synthetic Escape from the previous modal owner.
            let close = modal.backdrop_response.clicked() || modal.response.should_close();
            if input.back || close || cancel.clicked_by(PointerButton::Primary) {
                return Some(false);
            }
        }
        let Some(layout) = ActionLayout::visible(cancel, open) else {
            self.reset_interaction();
            return None;
        };
        if self.layout != Some(layout) {
            self.reset_interaction();
            if first_pass {
                self.layout = Some(layout);
            }
        }
        if first_pass {
            self.last_frame = Some(frame);
        }
        let ready = *self.shown.get_or_insert(frame) < frame;
        let lost = self.selected.is_some() && !open.has_focus() && input.next.is_none();
        if lost {
            self.selected = None;
        } else if ready && first_pass && let Some(next) = input.next {
            self.selected = next.then(Instant::now);
        }
        let button = if self.selected.is_some() { open } else { cancel };
        if first_pass && (!ready || lost || input.next.is_some()) {
            button.request_focus();
        }
        let (expand, radius, width) = focus_ring_style(super::is_steam_skin_ctx(ctx));
        ctx.layer_painter(button.layer_id).rect_stroke(
            button.rect.expand(expand),
            radius,
            egui::Stroke::new(width, accent),
            egui::StrokeKind::Outside,
        );
        if !first_pass {
            return None;
        }
        if !ready || lost || input.next.is_some() || input.ambiguous {
            self.held = None;
            return None;
        }
        let now = ctx.input(|i| i.time);
        if let Some(down) = input.down {
            if down != Button::Pointer && self.selected.is_none() {
                return Some(false);
            }
            self.held = Some((down, now));
        }
        let up = input.up?;
        let (down, at) = self.held.take()?;
        if up != down || !(0.0..TAP.as_secs_f64()).contains(&(now - at)) {
            return None;
        }
        let approve = match up {
            Button::Pad => input.tap.zip(self.selected).is_some_and(|(start, choice)| start > choice && start.elapsed() < TAP),
            Button::Key(_) => self.selected.is_some(),
            Button::Pointer => open.clicked_by(PointerButton::Primary),
        };
        approve.then_some(true)
    }
}

#[cfg(test)]
mod tests {
    use crate::bigpicture::test_ui::TestUi;
    use super::*;

    fn frame(ctx: &Context, gate: &mut Consent, mut input: Input, raw: egui::RawInput) -> Option<bool> {
        let mut decision = None;
        ctx.run_unrendered(raw, |_| {
            let modal = egui::Modal::new(egui::Id::unique("switch")).show(ctx, |ui| (ui.button("cancel"), ui.button("open")));
            decision = decision.or_else(|| gate.decide(std::mem::take(&mut input), &modal, Color32::WHITE));
        });
        decision
    }

    fn shown() -> (Context, Consent) {
        let ctx = Context::default();
        let mut gate = Consent::default();
        for _ in 0..3 {
            assert_eq!(frame(&ctx, &mut gate, Input::default(), Default::default()), None);
        }
        (ctx, gate)
    }

    #[test]
    fn a_defaults_to_cancel_and_a_separate_tap_can_choose_steam() {
        let (ctx, mut gate) = shown();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.queued.push(Press::A);
        assert_eq!(frame(&ctx, &mut gate, Input::take(&mut bp), Default::default()), Some(false));
        let (ctx, mut gate) = shown();
        bp.queued.push(Press::Move(Dir::Right));
        assert_eq!(frame(&ctx, &mut gate, Input::take(&mut bp), Default::default()), None);
        let start = Instant::now();
        bp.queued.push(Press::A);
        assert_eq!(frame(&ctx, &mut gate, Input::take(&mut bp), Default::default()), None);
        bp.handoff_tap = Some(start);
        assert_eq!(frame(&ctx, &mut gate, Input::take(&mut bp), Default::default()), Some(true));
    }

    #[test]
    fn out_of_order_and_duplicate_releases_do_not_authorize_steam() {
        let key = |key, pressed| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Default::default(),
        };
        for events in [
            vec![key(Key::Enter, false), key(Key::Enter, true)],
            vec![key(Key::Enter, true), key(Key::Space, false), key(Key::Enter, false)],
        ] {
            let (ctx, mut gate) = shown();
            let select = Input { next: Some(true), ..Default::default() };
            assert_eq!(frame(&ctx, &mut gate, select, Default::default()), None);
            assert!(gate.selected.is_some());
            assert_ne!(frame(&ctx, &mut gate, Input::default(), egui::RawInput { events, ..Default::default() }), Some(true));
            assert!(gate.held.is_none());
        }
    }

    #[test]
    fn modified_navigation_and_a_hidden_frame_cannot_authorize_steam() {
        for (key, repeat, modifiers) in [
            (Key::Tab, false, egui::Modifiers::ALT),
            (Key::Tab, true, egui::Modifiers::NONE),
            (Key::ArrowRight, true, egui::Modifiers::NONE),
        ] {
            let (ctx, mut gate) = shown();
            let event = Event::Key { key, physical_key: Some(key), pressed: true, repeat, modifiers };
            // Feed the normalized repeat bit at the consumer boundary.
            ctx.run_unrendered(Default::default(), |_| {
                ctx.input_mut(|i| i.events.push(event.clone()));
                let modal = egui::Modal::new(egui::Id::unique("switch")).show(&ctx, |ui| (ui.button("cancel"), ui.button("open")));
                let _ = gate.decide(Input::default(), &modal, Color32::WHITE);
            });
            assert!(gate.selected.is_none());
        }
        let (ctx, mut gate) = shown();
        let _ = frame(&ctx, &mut gate, Input { next: Some(true), ..Default::default() }, Default::default());
        let tap = Instant::now();
        let _ = frame(&ctx, &mut gate, Input { down: Some(Button::Pad), ..Default::default() }, Default::default());
        assert!(gate.selected.is_some() && gate.held.is_some());
        ctx.run_unrendered(Default::default(), |_| {});
        assert_eq!(frame(&ctx, &mut gate, Input { tap: Some(tap), ..Default::default() }, Default::default()), None);
        assert!(gate.selected.is_none() && gate.held.is_none());
    }

    #[test]
    fn clipped_covered_or_rescaled_action_needs_a_new_press() {
        for interruption in ["clip", "cover", "scale"] {
            let ctx = Context::default();
            let mut gate = Consent::default();
            let mut time = 0.0;
            let mut step = |input: Input, clip: bool, cover: bool, scale: f32| {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(540.0, 300.0));
                let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                time += 0.025;
                let mut input = input;
                let mut result = None;
                ctx.run_unrendered(raw, |_| {
                    let mut modal = egui::Modal::new(egui::Id::unique("layout-bound-handoff"))
                        .show(&ctx, |ui| (ui.button("Cancel"), ui.button("Open Steam")));
                    if clip {
                        // The current layout painted/accepted only the left
                        // part of a control; its focus bit alone is stale.
                        modal.inner.1.interact_rect.max.x -= 3.0;
                    }
                    if cover {
                        // A same-pass, paint-only overlay covers a small piece
                        // of the CTA after the modal returned a valid response.
                        let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("handoff-cover"));
                        ctx.move_to_top(layer);
                        let open = modal.inner.1.rect;
                        ctx.layer_painter(layer).rect_filled(
                            Rect::from_min_size(open.min + egui::vec2(1.0, 1.0), egui::vec2(3.0, 3.0)),
                            0.0, Color32::WHITE,
                        );
                    }
                    result = result.or_else(|| gate.decide(std::mem::take(&mut input), &modal, Color32::WHITE));
                });
                result
            };
            for _ in 0..5 {
                assert_eq!(step(Input::default(), false, false, 1.0), None);
            }
            let select = || Input { next: Some(true), ..Default::default() };
            let press = || Input { down: Some(Button::Key(Key::Enter)), ..Default::default() };
            let release = || Input { up: Some(Button::Key(Key::Enter)), ..Default::default() };
            assert_eq!(step(select(), false, false, 1.0), None);
            assert_eq!(step(press(), false, false, 1.0), None);

            let scale = if interruption == "scale" { 1.5 } else { 1.0 };
            assert_eq!(step(release(), interruption == "clip", interruption == "cover", scale), None);
            // Merely uncovering or settling the new scale must not revive it.
            for _ in 0..5 {
                assert_eq!(step(release(), false, false, scale), None);
            }
            assert_eq!(step(select(), false, false, scale), None);
            assert_eq!(step(press(), false, false, scale), None);
            assert_eq!(step(release(), false, false, scale), Some(true));
        }
    }

    #[test]
    fn same_batch_focus_loss_and_b_never_accept_a_switch() {
        let (ctx, mut gate) = shown();
        let tap = || Input { down: Some(Button::Pad), tap: Some(Instant::now()), ..Default::default() };
        assert_eq!(frame(&ctx, &mut gate, Input { next: Some(true), ..tap() }, Default::default()), None);
        let raw = egui::RawInput { events: vec![Event::WindowFocused(false), Event::WindowFocused(true)], ..Default::default() };
        assert_eq!(frame(&ctx, &mut gate, tap(), raw), None);
        assert!(gate.selected.is_none());
        assert_eq!(frame(&ctx, &mut gate, Input { back: true, ..tap() }, Default::default()), Some(false));
    }

    #[test]
    fn single_use_request_id_rejects_duplicate_releases_in_rapid_frames() {
        let ctx = Context::default();
        let mut gate = Consent::default();
        let mut bp = BigPicture::default();
        bp.active = true;

        let mut run = |request_id: u64, input: Input| {
            let mut decision = None;
            let mut input = input;
            ctx.run_unrendered(Default::default(), |_| {
                let modal = egui::Modal::new(egui::Id::unique(("switch-req", request_id)))
                    .show(&ctx, |ui| (ui.button("cancel"), ui.button("open")));
                decision = decision.or_else(|| {
                    gate.decide_for_request(request_id, std::mem::take(&mut input), &modal, Color32::WHITE)
                });
            });
            decision
        };

        // Warm up the exact request modal ID so egui promotes it to top modal
        // and the Consent gate passes its initial shown-frame guard.
        for _ in 0..3 {
            assert_eq!(run(77, Input::default()), None);
        }

        // Move focus to "Open Steam" and press A.
        bp.queued.push(Press::Move(Dir::Right));
        assert_eq!(run(77, Input::take(&mut bp)), None);
        let start = Instant::now();
        bp.queued.push(Press::A);
        assert_eq!(run(77, Input::take(&mut bp)), None);
        bp.handoff_tap = Some(start);
        assert_eq!(run(77, Input::take(&mut bp)), Some(true));

        // Rapid duplicate A release or B press for the same request_id must be ignored.
        bp.queued.push(Press::A);
        bp.handoff_tap = Some(Instant::now());
        assert_eq!(run(77, Input::take(&mut bp)), None);
        bp.queued.push(Press::B);
        assert_eq!(run(77, Input::take(&mut bp)), None);
    }

    fn request_frame(
        ctx: &Context, gate: &mut Consent, id: u64, mut input: Input, now: Instant,
    ) -> Option<bool> {
        let mut decision = None;
        ctx.run_unrendered(Default::default(), |_| {
            let modal = egui::Modal::new(egui::Id::unique(("receipt", id)))
                .show(ctx, |ui| (ui.button("cancel"), ui.button("open")));
            decision = decision.or_else(|| gate.decide_for_request_at(
                id, std::mem::take(&mut input), &modal, Color32::WHITE, now,
            ));
        });
        decision
    }

    #[test]
    fn g03_06_handoff_consent_invalidates_immediately_on_account_or_generation_change() {
        for (next_owner, logout) in [(12, false), (11, false), (0, true)] {
            let ctx = Context::default();
            let mut gate = Consent::default();
            let now = gate.created;
            let mut state = client::State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.steam_id = 11;
            let mut watch = LoginWatch::default();
            assert!(watch.observe(&state));
            for _ in 0..3 {
                assert_eq!(request_frame(&ctx, &mut gate, 8, Input { login: Some(watch.stamp()), ..Default::default() }, now), None);
            }
            gate.selected = Some(now); gate.held = Some((Button::Key(Key::Enter), 0.0));
            let prior = watch.stamp();
            if next_owner == 11 { watch.retire(); } // same account, new login before the next paint
            state.steam_id = next_owner;
            if logout { state.phase = client::state::Phase::LoggedOut; }
            assert!(watch.observe(&state));
            assert!(prior.witness.unwrap().upgrade().is_none());
            let input = || Input { login: Some(watch.stamp()), up: Some(Button::Key(Key::Enter)), ..Default::default() };
            assert_eq!(request_frame(&ctx, &mut gate, 8, input(), now), Some(false));
            assert!(gate.selected.is_none() && gate.held.is_none());
            assert_eq!(request_frame(&ctx, &mut gate, 8, input(), now), None);
            if !logout {
                // A newly issued notice must not inherit a prior owner's cached window.
                let mut fresh = Consent { created: now, ..Default::default() };
                assert_eq!(request_frame(&ctx, &mut fresh, 8, input(), now), None);
                assert_ne!(fresh.bound_request.unwrap().login, gate.bound_request.unwrap().login);
            }
        }
    }

    #[test]
    fn displayed_request_expires_even_after_focus_resets_consent() {
        let ctx = Context::default();
        let mut gate = Consent::default();
        let start = gate.created;
        assert_eq!(request_frame(&ctx, &mut gate, 7, Input::default(), start), None);
        // Production can reset the input state while hidden; the request's
        // deadline must not slide when an old A release arrives on return.
        let deadline = start + MAX_HANDOFF_REVIEW;
        let mut restored = Consent { created: deadline, ..Default::default() };
        assert_eq!(request_frame(&ctx, &mut restored, 7,
            Input { up: Some(Button::Pad), tap: Some(start), ..Default::default() }, deadline),
            Some(false));
        let mut duplicate = Consent { created: deadline, ..Default::default() };
        assert_eq!(request_frame(&ctx, &mut duplicate, 7, Input::default(), deadline), None);
    }

    #[test]
    fn replaced_request_cannot_inherit_an_armed_action_or_release() {
        let ctx = Context::default();
        let mut gate = Consent::default();
        let start = gate.created;
        assert_eq!(request_frame(&ctx, &mut gate, 8, Input::default(), start), None);
        gate.selected = Some(start);
        gate.held = Some((Button::Pad, 0.0));
        assert_eq!(request_frame(&ctx, &mut gate, 9,
            Input { up: Some(Button::Pad), ..Default::default() }, start), None);
        assert!(gate.held.is_none() && gate.selected.is_none());
        // A new owner's/request's genuine notice starts neutral on its own gate.
        let mut fresh = Consent::default();
        let now = fresh.created;
        for _ in 0..3 {
            assert_eq!(request_frame(&ctx, &mut fresh, 9, Input::default(), now), None);
        }
        assert_eq!(request_frame(&ctx, &mut fresh, 9,
            Input { down: Some(Button::Pad), ..Default::default() }, now), Some(false));
    }



    #[test]
    fn captured_release_from_retired_login_cancels_once_and_new_notice_needs_fresh_press() {
        // Draw on the same native egui context before and after a same-account
        // relogin. The retired input was collected before the session update.
        let ctx = Context::default();
        let mut watch = LoginWatch::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 11;
        assert!(watch.observe(&state));

        let key = |key, pressed| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Default::default(),
        };
        let draw = |gate: &mut Consent, id, stamp, events| {
            let mut input = Input { login: Some(stamp), ..Default::default() };
            let mut result = None;
            ctx.run_unrendered(egui::RawInput { events, ..Default::default() }, |_| {
                let modal = egui::Modal::new(egui::Id::unique(("handoff-login-transition", id)))
                    .show(&ctx, |ui| (ui.button("Cancel"), ui.button("Open Steam")));
                let pass_input = std::mem::take(&mut input);
                result = result.or_else(|| gate.decide_for_request(id, pass_input, &modal, Color32::WHITE));
            });
            result
        };

        let mut old = Consent::default();
        for _ in 0..4 {
            assert_eq!(draw(&mut old, 19, watch.stamp(), vec![]), None);
        }
        assert_eq!(draw(&mut old, 19, watch.stamp(), vec![key(Key::ArrowRight, true), key(Key::ArrowRight, false)]), None);
        assert_eq!(draw(&mut old, 19, watch.stamp(), vec![key(Key::Enter, true)]), None);
        assert!(old.selected.is_some() && old.held.is_some());

        let captured = watch.stamp();
        watch.retire();
        assert!(watch.observe(&state));
        assert_eq!(draw(&mut old, 19, captured.clone(), vec![key(Key::Enter, false)]), Some(false));
        assert!(old.selected.is_none() && old.held.is_none());
        assert_eq!(draw(&mut old, 19, captured, vec![]), None);

        let mut new = Consent::default();
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::Enter, false)]), None);
        for _ in 0..4 {
            assert_eq!(draw(&mut new, 20, watch.stamp(), vec![]), None);
        }
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::ArrowRight, true), key(Key::ArrowRight, false)]), None);
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::Enter, false)]), None);
        assert!(new.selected.is_some() && new.held.is_none());
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::Enter, true)]), None);
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::Enter, false)]), Some(true));
        assert_eq!(draw(&mut new, 20, watch.stamp(), vec![key(Key::Enter, false)]), None);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum W53Cover { None, Popup, Higher, Discard, SmallForegroundArea }

    struct W53Notice {
        ctx: Context,
        textures: crate::test_textures::FrameTextures,
        screen: Rect,
        text_pct: u8,
        zh: bool,
        time: f64,
    }

    impl W53Notice {
        fn new(zh: bool, text_pct: u8) -> Self {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let zoom = f32::from(text_pct) / 100.0;
            ctx.set_zoom_factor(zoom);
            Self {
                ctx, textures: Default::default(),
                screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1353.5, 761.5) / zoom),
                text_pct, zh, time: 0.0,
            }
        }

        // The real Steam notice and egui owner stack, not a fabricated ModalResponse.
        // Return observations only after this Context's texture cache has consumed the output.
        fn frame(
            &mut self, gate: &mut Consent, mut input: Input,
            mut raw: egui::RawInput, cover: W53Cover,
        ) -> (Option<bool>, bool, bool) {
            use super::super::steam_ui::{modals::draw_handoff_modal, settings_paint::publish_native_text_scale};
            let ctx = &self.ctx;
            let popup = egui::Id::new("w53-handoff-owner-popup");
            let higher = egui::Id::new("w53-handoff-higher-modal");
            raw.screen_rect = Some(self.screen);
            raw.time = Some(self.time);
            self.time += 0.1;
            let mut decision = None;
            let mut saw_cover = false;
            let mut cold_higher_without_ink = false;
            let mut escape_left = false;
            let mut output = ctx.run_ui(raw, |_| {
                publish_native_text_scale(ctx, self.text_pct);
                if cover == W53Cover::Popup {
                    egui::Popup::open_id(ctx, popup);
                } else {
                    egui::Popup::close_id(ctx, popup);
                }
                let (title, body, cancel, confirm) = if self.zh {
                    ("打开 Steam 官方客户端？", "仅为这一次启动请求确认。", "取消", "仅这次打开 Steam")
                } else {
                    ("Open the official Steam client?", "Approval applies only to this launch.", "Cancel", "Open Steam this time")
                };
                let mut pass_input = std::mem::take(&mut input);
                let modal = draw_handoff_modal(
                    ctx, egui::Id::new("w53-handoff-owner-notice"), title, body, None,
                    cancel, confirm, &mut pass_input,
                );
                match cover {
                    W53Cover::Popup => {
                        let shown = egui::Popup::new(popup, ctx.clone(), modal.inner.0.rect.center(), modal.inner.0.layer_id)
                            .open_memory(None)
                            .show(|ui| ui.label("Existing popup"));
                        saw_cover |= modal.any_popup_open && shown.is_some();
                    }
                    W53Cover::Higher => {
                        let top = egui::Modal::new(higher)
                            .area(egui::Modal::default_area(higher).order(egui::Order::Tooltip))
                            .show(ctx, |ui| ui.label("Higher-priority notice"));
                        saw_cover |= top.response.layer_id != modal.response.layer_id;
                        if ctx.current_pass_index() == 0 {
                            let layer = top.response.layer_id;
                            let backdrop = ctx.viewport(|v| {
                                v.this_pass.widgets.get(top.backdrop_response.id).copied()
                            });
                            let has_ink = ctx.graphics(|g| g.get(layer).is_some_and(|p| {
                                p.all_entries().any(|e| {
                                    e.clip_rect.intersect(e.shape.visual_bounding_rect()).is_positive()
                                })
                            }));
                            cold_higher_without_ink = !has_ink && backdrop.is_some_and(|w| {
                                w.layer_id == layer && !w.visible
                                    && w.sense.senses_click() && w.sense.senses_drag()
                            });
                        }
                    }
                    W53Cover::SmallForegroundArea => {
                        let area = egui::Area::new(higher)
                            .order(egui::Order::Tooltip)
                            .fixed_pos(ctx.content_rect().min + egui::vec2(8.0, 8.0))
                            .show(ctx, |ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(24.0, 24.0), egui::Sense::CLICK | egui::Sense::DRAG,
                                );
                                ui.painter().rect_filled(rect, 0.0, Color32::WHITE);
                            });
                        saw_cover |= area.response.layer_id != modal.response.layer_id
                            && !area.response.rect.intersects(modal.inner.0.rect)
                            && !area.response.rect.intersects(modal.inner.1.rect);
                    }
                    W53Cover::Discard if ctx.current_pass_index() == 0 => {
                        ctx.request_discard("w53 abandoned owner pass");
                        saw_cover |= ctx.will_discard();
                    }
                    _ => {}
                }
                decision = decision.or(gate.decide_for_request(71, pass_input, &modal, Color32::WHITE));
                if ctx.current_pass_index() == 0 {
                    escape_left = ctx.input(|i| i.events.iter().any(|event| {
                        matches!(event, Event::Key { key: Key::Escape, pressed: true, .. })
                    }));
                }
            });
            self.textures.finish(&mut output);
            if cover == W53Cover::Higher {
                assert!(cold_higher_without_ink, "must exercise a real higher modal with a sizing backdrop and no ink");
            }
            (decision, saw_cover, escape_left)
        }

        fn warm(&mut self, gate: &mut Consent) {
            for _ in 0..6 {
                assert_eq!(self.frame(gate, Input::default(), Default::default(), W53Cover::None).0, None);
            }
        }
    }

    fn w53_escape(physical: bool, modifiers: egui::Modifiers) -> egui::RawInput {
        let pressed = Event::Key {
            key: Key::Escape, physical_key: physical.then_some(Key::Escape),
            pressed: true, repeat: false, modifiers,
        };
        let released = Event::Key {
            key: Key::Escape, physical_key: physical.then_some(Key::Escape),
            pressed: false, repeat: false, modifiers,
        };
        egui::RawInput { events: vec![pressed, released], ..Default::default() }
    }

    #[test]
    fn m49g_handoff_menu_cancel_then_relaunch_ignores_retired_edges() {
        for pad in [false, true] {
            let ctx = Context::default();
            let mut bp = BigPicture::default();
            bp.active = true;
            let mut time = 0.0;
            let key = |key, pressed| Event::Key {
                key, physical_key: Some(key), pressed, repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let mut draw = |gate: &mut Consent, request, mut input, events, covered| {
                let menu = egui::Id::unique("m49g-launch-covering-menu");
                let raw = egui::RawInput {
                    events, time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 540.0))),
                    ..Default::default()
                };
                time += 0.05;
                let (mut decision, mut saw_menu, mut key_up_left) = (None, false, false);
                let mut output = ctx.run_ui(raw, |_| {
                    if covered {
                        egui::Popup::open_id(&ctx, menu);
                    } else {
                        egui::Popup::close_id(&ctx, menu);
                    }
                    // Match ROOT's distinct egui modal ID per launch request.
                    let modal = egui::Modal::new(egui::Id::unique(("confirm-steam-handoff", false, request)))
                        .show(&ctx, |ui| (ui.button("Cancel"), ui.button("Open Steam")));
                    if covered {
                        saw_menu |= egui::Popup::new(menu, ctx.clone(), modal.inner.0.rect.center(), modal.inner.0.layer_id)
                            .open_memory(None)
                            .show(|ui| ui.label("Launch menu"))
                            .is_some();
                    }
                    decision = decision.or_else(|| gate.decide_for_request(
                        request, std::mem::take(&mut input), &modal, Color32::WHITE,
                    ));
                    if ctx.current_pass_index() == 0 {
                        key_up_left = ctx.input(|i| i.events.iter().any(|event| {
                            matches!(event, Event::Key { key: Key::Enter, pressed: false, .. })
                        }));
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                (decision, saw_menu, key_up_left)
            };
            let first = 201u64;
            let next = 202u64;
            let mut a = Consent::default();
            for _ in 0..4 {
                assert_eq!(draw(&mut a, first, Input::default(), vec![], false).0, None);
            }
            bp.queued.push(Press::Move(Dir::Right));
            assert_eq!(draw(&mut a, first, Input::take(&mut bp), vec![], false).0, None);
            let a_start = Instant::now();
            let a_down = if pad {
                bp.queued.push(Press::A);
                vec![]
            } else {
                vec![key(Key::Enter, true)]
            };
            assert_eq!(draw(&mut a, first, Input::take(&mut bp), a_down, false).0, None);
            assert!(a.selected.is_some() && a.held.is_some(), "A must really be armed");

            // The covering menu owns the old physical release. For the pad,
            // ROOT sees the newly registered popup after it captured Input.
            let a_up = if pad {
                bp.handoff_tap = Some(a_start);
                vec![]
            } else {
                vec![key(Key::Enter, false)]
            };
            assert_eq!(
                draw(&mut a, first, Input::take(&mut bp), a_up.clone(), true),
                (None, true, !pad),
            );
            assert!(a.held.is_none() && a.selected.is_none());
            for _ in 0..4 {
                assert_eq!(draw(&mut a, first, Input::default(), vec![], false).0, None);
            }
            bp.queued.push(Press::B);
            assert_eq!(draw(&mut a, first, Input::take(&mut bp), vec![], false).0, Some(false));

            // A recreated local gate in the same view cannot answer cancelled A again.
            let mut retired = Consent::default();
            bp.queued.push(Press::B);
            assert_eq!(draw(&mut retired, first, Input::take(&mut bp), vec![], false).0, None);

            // B uses a fresh notice ID and actually becomes selectable. A release
            // presented after B shows and selects Open still cannot answer B.
            let mut b = Consent::default();
            for _ in 0..4 {
                assert_eq!(draw(&mut b, next, Input::default(), vec![], false).0, None);
            }
            bp.queued.push(Press::Move(Dir::Right));
            assert_eq!(draw(&mut b, next, Input::take(&mut bp), vec![], false).0, None);
            assert!(b.selected.is_some());
            if pad {
                bp.handoff_tap = Some(a_start);
            }
            assert_eq!(draw(&mut b, next, Input::take(&mut bp), a_up, false).0, None);
            assert!(b.held.is_none() && b.selected.is_some());

            let b_start = Instant::now();
            let b_down = if pad {
                bp.queued.push(Press::A);
                vec![]
            } else {
                vec![key(Key::Enter, true)]
            };
            assert_eq!(draw(&mut b, next, Input::take(&mut bp), b_down, false).0, None);
            assert!(b.held.is_some());
            let b_up = if pad {
                bp.handoff_tap = Some(b_start);
                vec![]
            } else {
                vec![key(Key::Enter, false)]
            };
            assert_eq!(draw(&mut b, next, Input::take(&mut bp), b_up.clone(), false).0, Some(true));
            if pad {
                bp.handoff_tap = Some(b_start);
            }
            assert_eq!(draw(&mut b, next, Input::take(&mut bp), b_up, false).0, None);
        }
    }

    #[test]
    fn w53_handoff_covered_by_popup_or_higher_modal_does_not_consume_escape_or_b() {
        for zh in [false, true] {
            for scale in [100, 150] {
                for cover in [W53Cover::Popup, W53Cover::Higher, W53Cover::Discard] {
                    for physical in [false, true] {
                        let mut view = W53Notice::new(zh, scale);
                        let mut gate = Consent::default();
                        view.warm(&mut gate);
                        let next = Input { next: Some(true), ..Default::default() };
                        assert_eq!(view.frame(&mut gate, next, Default::default(), W53Cover::None).0, None);
                        let press = Input { down: Some(Button::Pad), ..Default::default() };
                        assert_eq!(view.frame(&mut gate, press, Default::default(), W53Cover::None).0, None);
                        assert!(gate.selected.is_some() && gate.held.is_some());
                        let back = Input { back: !physical, ..Default::default() };
                        let raw = if physical { w53_escape(true, egui::Modifiers::NONE) } else { Default::default() };
                        let (decision, observed_cover, escape_left) = view.frame(&mut gate, back, raw, cover);
                        assert!(observed_cover, "{cover:?} at {scale}%, zh={zh}");
                        assert_eq!(decision, None, "{cover:?} at {scale}%, zh={zh}, physical={physical}");
                        assert!(!physical || escape_left, "lower notice must not consume Escape");
                        assert!(gate.selected.is_none() && gate.held.is_none());
                        view.warm(&mut gate);
                        // The old release cannot answer. A new top-owner B may cancel once.
                        let late = Input { tap: Some(Instant::now()), ..Default::default() };
                        assert_eq!(view.frame(&mut gate, late, Default::default(), W53Cover::None).0, None);
                        for expected in [Some(false), None] {
                            let back = Input { back: true, ..Default::default() };
                            assert_eq!(view.frame(&mut gate, back, Default::default(), W53Cover::None).0, expected);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w53_handoff_back_stays_owned_with_a_small_foreground_area() {
        for physical in [false, true] {
            let mut view = W53Notice::new(false, 150);
            let mut gate = Consent::default();
            view.warm(&mut gate);
            for _ in 0..2 {
                let (decision, observed_area, _) = view.frame(
                    &mut gate, Input::default(), Default::default(), W53Cover::SmallForegroundArea,
                );
                assert_eq!(decision, None);
                assert!(observed_area);
            }
            let back = Input { back: !physical, ..Default::default() };
            let raw = if physical { w53_escape(true, egui::Modifiers::NONE) } else { Default::default() };
            assert_eq!(
                view.frame(&mut gate, back, raw, W53Cover::SmallForegroundArea),
                (Some(false), true, false),
            );
            let duplicate = Input { back: true, ..Default::default() };
            assert_eq!(
                view.frame(&mut gate, duplicate, Default::default(), W53Cover::SmallForegroundArea).0,
                None,
            );
        }
    }

    #[test]
    fn w53_handoff_ignores_synthetic_modal_escape_and_yields_to_pin_or_cloud_conflict() {
        use super::super::{
            cloud_conflict::DriveLocation, pin_modal::PinModalPurpose,
            system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord},
        };
        for zh in [false, true] {
            for scale in [100, 150] {
                for cover in ["pin", "cloud", "lock-screen"] {
                    let mut bp = BigPicture::default();
                    bp.active = true;
                    match cover {
                        "pin" => bp.open_pin_modal(PinModalPurpose::ConfigureNew, 100),
                        "cloud" => {
                            let report = model::CloudReport {
                                app_id: 440, review: Some(std::sync::Arc::new(())),
                                conflicts: vec![model::CloudConflict {
                                    name: "fixture.sav".into(), local_time: 30, cloud_time: 25,
                                    local_size: 9, cloud_size: 8,
                                }],
                                // Positive cloud conflict metadata needs the exact
                                // listed remote object, not just an opaque review.
                                files: vec![model::CloudFile {
                                    raw: "fixture.sav".into(), name: "fixture.sav".into(),
                                    size: 8, size_reported: true, time: 25,
                                }],
                                cloud_files: 1, cloud_bytes: 8, finished: 31,
                                ..Default::default()
                            };
                            let mut missing = report.clone();
                            missing.files.clear();
                            bp.cloud_conflict.open_manual(7, 440, "synthetic/install".into(), missing, DriveLocation::Internal, 1);
                            assert!(!bp.cloud_conflict.is_open(), "a token does not authorize an incomplete remote listing");
                            let mut mismatched = report.clone();
                            mismatched.files[0].time += 1;
                            bp.cloud_conflict.open_manual(7, 440, "synthetic/install".into(), mismatched, DriveLocation::Internal, 1);
                            assert!(!bp.cloud_conflict.is_open(), "old remote metadata cannot open a different reviewed version");
                            bp.cloud_conflict.open_manual(7, 440, "synthetic/install".into(), report, DriveLocation::Internal, 1);
                            assert!(bp.cloud_conflict.is_open());
                        }
                        _ => {
                            let code = PinCode::from_digits("1234").unwrap();
                            let record = PinLockRecord::with_salt(&code, "w53-synthetic-handoff", LockScreenPolicy::default());
                            bp.pin_controller = Some(PinLockController::from_record(record));
                            assert!(bp.is_lock_screen_active() && !bp.pin_modal_open());
                        }
                    }
                    let prior = vec![Press::Move(Dir::Right), Press::A, Press::B];
                    bp.queued = prior.clone();
                    bp.modal_keys.push((Key::Escape, egui::Modifiers::NONE));
                    bp.pointer_hint = Some(Press::Move(Dir::Down));
                    let now = Instant::now();
                    bp.handoff_tap = Some(now);
                    let mut gate = Consent { selected: Some(now), held: Some((Button::Pad, 0.0)), ..Default::default() };
                    assert!(Input::take_for_notice(&mut bp, &mut gate, true).is_none());
                    assert_eq!(bp.queued, prior);
                    assert_eq!(bp.modal_keys, [(Key::Escape, egui::Modifiers::NONE)]);
                    assert_eq!(bp.pointer_hint, Some(Press::Move(Dir::Down)));
                    assert!(gate.selected.is_none() && gate.held.is_none() && bp.handoff_tap.is_none());
                    // The old owner consumes its own actions. Its queued synthetic Escape
                    // is then delivered by the real BigPicture key injection path.
                    let mut raw = egui::RawInput::default();
                    bp.feed_input(&mut raw);
                    assert!(raw.events.iter().any(|e| matches!(e, Event::Key {
                        key: Key::Escape, pressed: true, physical_key: None, ..
                    })));
                    bp.queued.clear();
                    bp.close_pin_modal();
                    bp.cloud_conflict.close();
                    bp.pin_controller = None;
                    let mut view = W53Notice::new(zh, scale);
                    view.warm(&mut gate);
                    let input = Input::take_for_notice(&mut bp, &mut gate, true).unwrap();
                    assert_eq!(view.frame(&mut gate, input, raw, W53Cover::None), (None, false, true));
                    let mut modified = w53_escape(true, egui::Modifiers::ALT);
                    modified.events.truncate(1); // hold Escape while Alt is subsequently released
                    assert_eq!(view.frame(&mut gate, Input::default(), modified, W53Cover::None), (None, false, true));
                    let repeated = w53_escape(true, egui::Modifiers::NONE);
                    assert_eq!(view.frame(&mut gate, Input::default(), repeated, W53Cover::None), (None, false, true));
                    bp.queued.push(Press::Move(Dir::Right));
                    let input = Input::take_for_notice(&mut bp, &mut gate, true).unwrap();
                    assert_eq!(view.frame(&mut gate, input, Default::default(), W53Cover::None).0, None);
                    assert!(gate.selected.is_some());
                    let start = Instant::now();
                    bp.queued.push(Press::A);
                    let input = Input::take_for_notice(&mut bp, &mut gate, true).unwrap();
                    assert_eq!(view.frame(&mut gate, input, Default::default(), W53Cover::None).0, None);
                    for expected in [Some(true), None] {
                        bp.handoff_tap = Some(start);
                        let input = Input::take_for_notice(&mut bp, &mut gate, true).unwrap();
                        assert_eq!(view.frame(&mut gate, input, Default::default(), W53Cover::None).0, expected);
                    }
                }

                // Fresh physical Escape (or pad B) is legal on the first
                // presented frame with no other owner, even before layout arms A.
                for physical in [false, true] {
                    let mut view = W53Notice::new(zh, scale);
                    view.ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::MIN);
                    let mut gate = Consent::default();
                    let back = Input { back: !physical, ..Default::default() };
                    let raw = if physical { w53_escape(true, egui::Modifiers::NONE) } else { Default::default() };
                    assert_eq!(view.frame(&mut gate, back, raw, W53Cover::None), (Some(false), false, false));
                }
            }
        }
    }

    #[test]
    fn steam_game_mode_skin_preserves_default_cancel_and_single_use_consent_invariants() {
        use super::super::steam_skin_switch::ActiveSkin;

        assert_eq!(focus_ring_style(false), (3.0, 6.0, 2.0));
        assert_eq!(focus_ring_style(true), (3.0, 4.0, 2.5));

        let ctx = Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                ActiveSkin::SteamGameMode,
            );
        });
        assert!(super::super::is_steam_skin_ctx(&ctx));

        let run = |gate: &mut Consent, request_id: u64, input: Input| {
            let mut decision = None;
            let mut input = input;
            ctx.run_unrendered(Default::default(), |_| {
                let modal = egui::Modal::new(egui::Id::unique(("switch-steam-skin", request_id)))
                    .show(&ctx, |ui| (ui.button("cancel"), ui.button("open")));
                decision = decision.or_else(|| {
                    gate.decide_for_request(
                        request_id,
                        std::mem::take(&mut input),
                        &modal,
                        Color32::WHITE,
                    )
                });
            });
            decision
        };

        // First A defaults strictly to Cancel (Some(false)) under SteamGameMode.
        let mut cancel_gate = Consent::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        for _ in 0..3 {
            assert_eq!(run(&mut cancel_gate, 91, Input::default()), None);
        }
        bp.queued.push(Press::A);
        assert_eq!(run(&mut cancel_gate, 91, Input::take(&mut bp)), Some(false));

        // Explicit Right + fresh A tap approves once, and duplicate tap is ignored.
        let mut approve_gate = Consent::default();
        for _ in 0..3 {
            assert_eq!(run(&mut approve_gate, 92, Input::default()), None);
        }
        bp.queued.push(Press::Move(Dir::Right));
        assert_eq!(run(&mut approve_gate, 92, Input::take(&mut bp)), None);
        let start = Instant::now();
        bp.queued.push(Press::A);
        assert_eq!(run(&mut approve_gate, 92, Input::take(&mut bp)), None);
        bp.handoff_tap = Some(start);
        assert_eq!(run(&mut approve_gate, 92, Input::take(&mut bp)), Some(true));

        bp.queued.push(Press::A);
        bp.handoff_tap = Some(Instant::now());
        assert_eq!(run(&mut approve_gate, 92, Input::take(&mut bp)), None);
    }
}
