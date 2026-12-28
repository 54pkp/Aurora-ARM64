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

impl Input {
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
        open.ctx.input(|i| {
            for event in &i.events {
                match *event {
                    Event::Key { key: Key::Escape, pressed: true, .. } => self.back = true,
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
            }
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

        // Egui's top-modal flag uses the previous frame. Also look at paint
        // already present in this pass, including non-interactive overlays.
        // At equal ordering, treat potentially overlapping layers as
        // obscurers rather than guessing whether focus still grants consent.
        let foreground = ctx.memory(|m| m.areas().visible_layer_ids());
        let targets = [cancel.rect, open.rect];
        let covered = foreground.into_iter().filter(|l| *l != layer && l.order >= layer.order).any(|l| {
            let to_global = ctx.layer_transform_to_global(l);
            ctx.graphics(|g| g.get(l).is_some_and(|paint| paint.all_entries().any(|entry| {
                let bounds = entry.clip_rect.intersect(entry.shape.visual_bounding_rect());
                let bounds = to_global.map_or(bounds, |t| t * bounds);
                targets.iter().any(|r| r.intersect(bounds).is_positive())
            })))
        });
        (!covered).then_some(Self {
            viewport, pixels_per_point, layer,
            cancel: (cancel.id, cancel.rect),
            open: (open.id, open.rect),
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
            self.decide(input, modal, accent)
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

    pub(crate) fn decide(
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
        input.keys(open, self.selected.is_some());
        let close = modal.should_close();
        if input.back || close || cancel.clicked_by(PointerButton::Primary) {
            return Some(false);
        }
        if !focused(ctx) || !modal.is_top_modal || modal.any_popup_open || ctx.will_discard() {
            self.reset_interaction();
            return None;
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
    use super::*;

    fn frame(ctx: &Context, gate: &mut Consent, mut input: Input, raw: egui::RawInput) -> Option<bool> {
        let mut decision = None;
        ctx.run_ui(raw, |_| {
            let modal = egui::Modal::new(egui::Id::unique("switch")).show(ctx, |ui| (ui.button("cancel"), ui.button("open")));
            decision = decision.or_else(|| gate.decide(std::mem::take(&mut input), &modal, Color32::WHITE));
        }).textures_delta.clear();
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
            let _ = ctx.run_ui(Default::default(), |_| {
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
        let _ = ctx.run_ui(Default::default(), |_| {});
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
                let mut out = ctx.run_ui(raw, |_| {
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
                out.textures_delta.clear();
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
            ctx.run_ui(Default::default(), |_| {
                let modal = egui::Modal::new(egui::Id::unique(("switch-req", request_id)))
                    .show(&ctx, |ui| (ui.button("cancel"), ui.button("open")));
                decision = decision.or_else(|| {
                    gate.decide_for_request(request_id, std::mem::take(&mut input), &modal, Color32::WHITE)
                });
            })
            .textures_delta
            .clear();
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
        let mut out = ctx.run_ui(Default::default(), |_| {
            let modal = egui::Modal::new(egui::Id::unique(("receipt", id)))
                .show(ctx, |ui| (ui.button("cancel"), ui.button("open")));
            decision = decision.or_else(|| gate.decide_for_request_at(
                id, std::mem::take(&mut input), &modal, Color32::WHITE, now,
            ));
        });
        out.textures_delta.clear();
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
            ctx.run_ui(Default::default(), |_| {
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
            })
            .textures_delta
            .clear();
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
