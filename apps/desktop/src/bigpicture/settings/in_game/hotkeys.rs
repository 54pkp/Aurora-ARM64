//! Steam launcher In-Game hotkey cards and explicit scoped key-capture modal.
use super::super::host::*;
use super::Visit;
use crate::app::MenuChordView;
use crate::bigpicture::input::menu_chords::{self, CaptureRelease, Draft, DraftEdge, EditScope, FixedAction, Which};

const GUIDE: &str = "w50-menu-chord-guide";
const QUICK: &str = "w50-menu-chord-quick";
pub(super) const MANUAL: &str = "w52-recording-manual-shortcut";
pub(super) const RECENT: &str = "w52-recording-save30-shortcut";

fn which(key: &str) -> Option<Which> {
    match key { GUIDE => Some(Which::Guide), QUICK => Some(Which::Quick), MANUAL => Some(Which::Manual), RECENT => Some(Which::Recent), _ => None }
}
fn title(which: Which) -> String {
    match which {
        Which::Guide => t!("Main Menu shortcut key(s)").to_owned(),
        Which::Quick => t!("Quick Access Menu shortcut key(s)").to_owned(),
        Which::Manual => format!("{} / {}", t!("Start recording"), t!("Stop recording")),
        Which::Recent => t!("Save last 30 seconds").to_owned(),
    }
}
fn value(chord: Option<&menu_chords::Chord>) -> String {
    chord.map_or_else(|| t!("Not bound").into(), |key| key.label())
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConflictTarget { Fixed(FixedAction), Menu(Which) }

fn conflict_target(draft: &Draft) -> Option<ConflictTarget> {
    if let Some(action)=draft.reserved { return Some(ConflictTarget::Fixed(action)); }
    if !draft.conflict || draft.value.is_none() { return None; }
    Which::ALL.into_iter().find(|&other| other != draft.which && draft.initial.get(other) == draft.value.as_ref())
        .map(ConflictTarget::Menu)
}

fn conflict_caption(target: ConflictTarget) -> String {
    let owner=match target {
        ConflictTarget::Fixed(FixedAction::Screenshot)=>format!("{} (F12)",t!("Screenshot")),
        ConflictTarget::Fixed(FixedAction::ExitBigPicture)=>format!("{} (Shift+Ctrl+B / Shift+Esc)",t!("Exit Big Picture")),
        ConflictTarget::Fixed(FixedAction::InGameOverlay)=>format!("{} (Shift+Tab)",t!("In-Game")),
        ConflictTarget::Menu(which)=>title(which),
    };
    format!("{} · {}",t!("Shortcut already in use"),owner)
}

fn edit_scope(visit: Visit) -> EditScope {
    EditScope { owner: visit.owner, visit: visit.visit, opened: visit.opened, viewport: visit.viewport }
}
pub(super) fn card_value(app: &crate::app::SteamApp, key: &str) -> Option<(String,bool)> {
    let which = which(key)?;
    let scope = (!app.demo && !app.exiting).then(|| crate::app::ScreenshotUiScope::current(&app.state)).flatten();
    let view = app.prefs.menu_chord_view(scope);
    Some((saved_binding_label(&view, which), scope.is_some() && !view.pending))
}

// A preference readback only, never an indication that the runtime is armed.
fn saved_binding_label(view: &MenuChordView, which: Which) -> String {
    let chord=view.pair.get(which);
    let label = value(chord);
    let text = if view.failed && view.pending {
        format!("{} · {} · {}", label, t!("Failed"), t!("Pending"))
    } else if view.pending { format!("{} · {}", label, t!("Pending")) }
        else if view.failed { format!("{} · {}",label,t!("Failed")) }
        else if chord.and_then(menu_chords::Chord::fixed_conflict).is_some() {
            // The compact original 160x40 card keeps the binding legible;
            // opening it explains the exact owning fixed action.
            format!("{} · {}",label,t!("Shortcut already in use"))
        } else { label };
    text
}

pub(super) fn recording_binding_row(view: &MenuChordView) -> Row {
    Row::Info {
        label: t!("Hotkeys").into(),
        value: [Which::Manual, Which::Recent].map(|which|
            format!("{}: {}", title(which), saved_binding_label(view, which))).join("\n"),
    }
}

pub(super) fn recording_property_hotkey_row(
    view: &MenuChordView,
    mode: crate::bigpicture::system::recording::RecordingMode,
) -> Option<(String, String)> {
    use crate::bigpicture::system::recording::RecordingMode;
    match mode {
        RecordingMode::Off => None,
        RecordingMode::Manual => Some((
            t!("Hotkeys").into(),
            format!("{}: {}", title(Which::Manual), saved_binding_label(view, Which::Manual)),
        )),
        RecordingMode::Background => Some((
            t!("Hotkeys").into(),
            format!(
                "{}: {} · Guide + Select",
                title(Which::Recent),
                saved_binding_label(view, Which::Recent)
            ),
        )),
    }
}

pub(super) fn recording_recent_shortcut_label(view: &MenuChordView) -> Option<String> {
    // Match Odin's armed-key readback: a pending edit fences the binding, but
    // a failed edit leaves the previous committed pair in effect. The saved
    // preference card still reports the failure; never preview the failed draft.
    if view.pending {
        return None;
    }
    let chord = view.pair.get(Which::Recent)?;
    chord.recording_symbol().map(|_| chord.label())
}

/// Official card CSS: 64 high, 12 inset, button 160x40 / right aligned.
/// On a narrower high-scale view retain both full positive hit and label.
pub(super) fn card_geometry(card: Rect, scale: f32) -> Option<(Rect,Rect)> {
    if !card.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
    let pad = (12.0 * scale).min(card.width() * 0.12);
    let width = (160.0 * scale).min(card.width() * 0.42).max(1.0);
    let height = (40.0 * scale).min(card.height()).max(1.0);
    let button = Rect::from_center_size(pos2(card.right()-pad-width*0.5,card.center().y),vec2(width,height));
    let label = Rect::from_min_max(pos2(card.left()+pad,card.top()),
        pos2((button.left()-pad).max(card.left()+pad),card.bottom()));
    (card.contains_rect(button) && card.contains_rect(label) && label.is_positive()).then_some((label,button))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ConfirmationView {
    scope: EditScope,
    which: Which,
    opened: u64,
    pair: Option<menu_chords::MenuChords>,
    conflict: Option<ConflictTarget>,
    candidate: Option<menu_chords::Chord>,
    invalid: bool,
}

impl ConfirmationView {
    fn from_draft(draft: &Draft) -> Self {
        Self { scope: draft.scope, which: draft.which, opened: draft.frame,
            pair: draft.replacement(), conflict: conflict_target(draft),
            candidate: draft.value.clone(), invalid: draft.invalid }
    }

    fn confirmed(&self, draft: &Draft, stable: bool, edited: bool, confirm: bool)
        -> Option<menu_chords::MenuChords>
    {
        (stable && !edited && confirm && *self == Self::from_draft(draft))
            .then(|| self.pair.clone()).flatten()
    }
}

#[derive(Clone, Debug, Default)]
struct ConfirmationFence {
    shown: Option<(u64, ConfirmationView)>,
    blocked: bool,
    retire_pointer: bool,
    review: ReviewFence,
    edit: DraftEditFence,
    keyboard_confirm: KeyboardConfirmFence,
}

impl ConfirmationFence {
    #[cfg(test)]
    fn observe(&mut self, frame: u64, shown: ConfirmationView, pointer: bool) -> bool {
        self.observe_input(frame, shown, pointer, false)
    }

    fn observe_input(&mut self, frame: u64, shown: ConfirmationView, pointer: bool,
        competing_keys: bool) -> bool
    {
        let continuous = self.shown.as_ref().is_some_and(|(old_frame, old)| {
            (*old_frame == frame || old_frame.checked_add(1) == Some(frame)) && *old == shown
        });
        let blocked_this_frame = self.blocked
            && self.shown.as_ref().is_some_and(|(old_frame, _)| *old_frame == frame);
        self.retire_pointer |= (!continuous || competing_keys) && pointer;
        self.blocked = !continuous || competing_keys || blocked_this_frame
            || (self.retire_pointer && pointer);
        if !pointer { self.retire_pointer = false; }
        self.shown = Some((frame, shown));
        !self.blocked
    }

    // The reducer can consume a real pad Reset/step and return None,
    // including when it keeps the same candidate. It still competes with
    // this physical pointer contact, from down through its eventual release.
    fn observe_capture(&mut self, frame: u64, shown: ConfirmationView, pointer: bool,
        keys: CaptureKeys, competing_pad: bool) -> bool
    {
        self.observe_input(frame, shown, pointer,
            keys == CaptureKeys::Competing || (competing_pad && pointer))
    }

    fn edited(&mut self, pointer: bool) {
        self.shown = None;
        self.retire_pointer |= pointer;
        self.review.retire(pointer);
        self.edit = DraftEditFence::default();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ReviewGeometry {
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
    candidate: Rect,
    candidate_clip: Rect,
    confirm: Rect,
    cancel: Rect,
    footer_clip: Rect,
    offset: egui::Vec2,
    painted: bool,
}

impl ReviewGeometry {
    fn full(&self) -> bool {
        fn visible(rect: Rect, clip: Rect, screen: Rect) -> bool {
            rect.is_finite() && rect.is_positive() && clip.is_finite()
                && clip.contains_rect(rect) && screen.contains_rect(rect)
        }
        self.painted && self.screen.is_finite() && self.screen.is_positive()
            && self.scale.is_finite() && self.pixels_per_point.is_finite()
            && visible(self.candidate, self.candidate_clip, self.screen)
            && visible(self.confirm, self.footer_clip, self.screen)
            && visible(self.cancel, self.footer_clip, self.screen)
    }
}

// A second fence binds actual geometry to the already existing semantic
// witness. An offscreen review, scroll, resize or stale touch never lends
// its consent to a later layout.
#[derive(Clone, Debug, Default)]
struct ReviewFence {
    shown: Option<(u64, ReviewGeometry)>,
    blocked: bool,
    retire_pointer: bool,
    retire_confirm: bool,
}

impl ReviewFence {
    fn observe(&mut self, frame: u64, geometry: ReviewGeometry, scrolling: bool,
        pointer: bool, confirm: bool, quiet: bool) -> bool
    {
        let continuous = self.shown.is_some_and(|(at, old)| {
            (at == frame || at.checked_add(1) == Some(frame)) && old == geometry && old.full()
        });
        let blocked_this_frame = self.blocked && self.shown.is_some_and(|(at, _)| at == frame);
        let moved = !continuous || !geometry.full() || scrolling || blocked_this_frame;
        self.retire_pointer |= moved && pointer;
        self.retire_confirm |= moved && confirm;
        self.blocked = moved || (self.retire_pointer && pointer)
            || (self.retire_confirm && confirm);
        if !pointer { self.retire_pointer = false; }
        if quiet && !confirm { self.retire_confirm = false; }
        self.shown = Some((frame, geometry));
        !self.blocked
    }

    fn retire(&mut self, pointer: bool) {
        // Keep the scroll position after an edit, but re-review the new
        // semantic value on the next complete layout before any confirm.
        self.blocked = true;
        self.retire_pointer |= pointer;
    }
}

// Inspect the physical key batch before the capture reducer drains it.
// The reducer ignores repeats as chord candidates, but a queued pad A can
// still yield Confirm. A repeat (including Escape), mixed key batch, or
// invalid key is not the same consent as a lone fresh bare Enter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureKeys { Quiet, Enter, Competing }


// A base key is still part of the captured chord even between repeat
// events or after its modifiers were released. It is not a neutral frame
// for consent. Keep explicit Cancel and draft-only Reset independent.
fn confirmation_key_level(ctx: &egui::Context, keys: CaptureKeys) -> bool {
    ctx.input(|i| i.modifiers == egui::Modifiers::NONE && match keys {
        CaptureKeys::Quiet => i.keys_down.is_empty(),
        CaptureKeys::Enter => i.keys_down.iter().all(|&key| key == egui::Key::Enter),
        CaptureKeys::Competing => false,
    })
}

#[derive(Clone, Debug, Default)]
struct KeyboardConfirmFence {
    frame: Option<u64>,
    blocked_this_frame: bool,
    retire_pointer: bool,
}
impl KeyboardConfirmFence {
    fn observe(&mut self, ctx: &egui::Context, keys: CaptureKeys, pointer: bool) -> bool {
        let frame = ctx.cumulative_frame_nr();
        let key_ready = confirmation_key_level(ctx, keys);
        let (pressed, released, down) = ctx.input(|i|
            (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down()));
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            self.blocked_this_frame = false;
            // A distinct fresh down may own a new contact, but not the mixed
            // old-release/new-down batch. The existing layout fence still applies.
            if pressed && !released { self.retire_pointer = false; }
        }
        self.retire_pointer |= !key_ready && pointer;
        self.blocked_this_frame |= !key_ready || (self.retire_pointer && pointer);
        if released && !down { self.retire_pointer = false; }
        !self.blocked_this_frame
    }
}

fn capture_key_batch(ctx: &egui::Context) -> CaptureKeys {
    ctx.input(|i| {
        let mut pressed = i.events.iter().filter(|event|
            matches!(event, egui::Event::Key { pressed: true, .. }));
        match (pressed.next(), pressed.next()) {
            (None, None) if !capture_modified(&i.events, i.modifiers) => CaptureKeys::Quiet,
            (Some(egui::Event::Key { key: egui::Key::Enter, repeat: false, modifiers, .. }), None)
                if *modifiers == egui::Modifiers::NONE
                    && !capture_modified(&i.events, i.modifiers) => CaptureKeys::Enter,
            _ => CaptureKeys::Competing,
        }
    })
}

// Multiple physical presses have no unique candidate, even if one is a
// repeat that the lower reducer normally ignores. A different base key
// still down from an earlier frame also competes before it starts to repeat.
// A later release of a different key cannot prove it was up at the press.
// Read only this pass's native input; do not retain a raw key history.
fn ambiguous_capture_keys(input: &egui::InputState) -> bool {
    let mut fresh = None;
    let mut count = 0;
    let mut later_other_release = false;
    for event in &input.events {
        if let egui::Event::Key { key, pressed, repeat, .. } = event {
            if *pressed {
                if !repeat { fresh = Some(*key); }
                count += 1;
            } else if fresh.is_some_and(|active| active != *key) {
                later_other_release = true;
            }
        }
    }
    fresh.is_some_and(|key| {
        count > 1 || later_other_release || input.keys_down.iter().any(|held| *held != key)
    })
}

fn capture_modified(events: &[egui::Event], held: egui::Modifiers) -> bool {
    held != egui::Modifiers::NONE || events.iter().any(|event| match event {
        egui::Event::ModifiersChanged(modifiers)
        | egui::Event::Key { modifiers, .. }
        | egui::Event::PointerButton { modifiers, .. }
        | egui::Event::MouseWheel { modifiers, .. } => *modifiers != egui::Modifiers::NONE,
        _ => false,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CapturePadSession {
    release: CaptureRelease,
    pads: usize,
    mark: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PadDeviceTransition { Unchanged, Reconnected, Disconnected }

fn pad_session_key(ctx: &egui::Context) -> Id {
    Id::unique(("w52-menu-chord-pad-session", ctx.viewport_id()))
}

fn witness_key(ctx: &egui::Context) -> Id {
    Id::unique(("w52-menu-chord-confirmation", ctx.viewport_id()))
}

fn retire_inventory_review(ctx: &egui::Context, witness: Id) {
    ctx.data_mut(|data| data.remove::<ConfirmationFence>(witness));
}

fn capture_mark_current(ctx: &egui::Context, witness: Id, observed: Option<u64>,
    before_capture: &Draft) -> bool
{
    if observed == crate::bigpicture::input::capture_pad_mark(ctx) { return true; }
    // Neither an old input nor a review observed before replacement/neutral
    // may survive. All Context keys are constructed before taking its lock.
    let mut retired = before_capture.clone();
    retired.retire_pad();
    retire_inventory_review(ctx, witness);
    menu_chords::store_draft(ctx, Some(retired));
    ctx.request_repaint();
    false
}

fn clear_capture_temp(ctx: &egui::Context) {
    menu_chords::set_waiting_release(ctx, None);
    let pads = pad_session_key(ctx);
    let witness = witness_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<CapturePadSession>(pads);
        d.remove::<ConfirmationFence>(witness);
    });
}

fn observe_pad_session(session: &mut Option<CapturePadSession>, release: CaptureRelease,
    pads: usize) -> PadDeviceTransition
{
    observe_pad_session_marked(session, release, pads, None)
}
fn observe_pad_session_marked(session: &mut Option<CapturePadSession>, release: CaptureRelease,
    pads: usize, mark: Option<u64>) -> PadDeviceTransition
{
    match *session {
        Some(current) if current.release == release => {
            if pads < current.pads {
                PadDeviceTransition::Disconnected
            } else if pads > current.pads || current.mark != mark {
                *session = Some(CapturePadSession { release, pads, mark });
                PadDeviceTransition::Reconnected
            } else {
                PadDeviceTransition::Unchanged
            }
        }
        _ => {
            *session = Some(CapturePadSession { release, pads, mark });
            PadDeviceTransition::Unchanged
        }
    }
}

// The keys held when opening or resetting the editor are not a new chord.
// Observe real keyboard state, not just the edges that happened to arrive.
fn capture_keyboard_neutral(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.keys_down.is_empty() && i.modifiers == egui::Modifiers::NONE)
}

fn pad_reset_will_apply(ctx: &egui::Context, draft: &Draft, edge: Option<DraftEdge>) -> bool {
    edge == Some(DraftEdge::Reset) && draft.which.recording()
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && ctx.cumulative_frame_nr() > draft.frame && !menu_chords::waiting_release(ctx, draft)
        && !ctx.input(|i| i.events.iter().any(|e|
            matches!(e, egui::Event::Key { pressed: true, repeat: false, .. })))
}

fn settle_capture_release(ctx: &egui::Context, draft: &Draft, cleared: bool, reset: bool) {
    if reset && !capture_keyboard_neutral(ctx) {
        // Reuse the exact draft witness, including for an already-default value.
        // No keyboard contents survive this boundary.
        menu_chords::set_waiting_release(ctx, Some(draft));
        ctx.request_repaint();
    } else if cleared {
        menu_chords::set_waiting_release(ctx, None);
        ctx.request_repaint();
    }
}

// Never retain the physical keys or let a blocked key become a candidate
// on another pass. Cancel remains independent of the release fence.
fn capture_edge(ctx: &egui::Context, draft: &mut Draft) -> (CaptureKeys, DraftEdge, bool, bool) {
    let waiting = menu_chords::waiting_release(ctx, draft);
    let keys = capture_key_batch(ctx);
    let clear = waiting && keys == CaptureKeys::Quiet && capture_keyboard_neutral(ctx)
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && ctx.cumulative_frame_nr() > draft.frame;
    if waiting && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && ctx.cumulative_frame_nr() > draft.frame
    {
        // Keep fresh bare Escape, and let the existing reducer arbitrate pad
        // Back. All other key edges belong to the retired hold.
        ctx.input_mut(|i| i.events.retain(|e| match e {
            egui::Event::Key { key, pressed, repeat, modifiers, .. } =>
                *key == egui::Key::Escape && *pressed && !*repeat
                    && *modifiers == egui::Modifiers::NONE,
            _ => true,
        }));
    }
    let waiting_snapshot = waiting.then(|| draft.clone());
    let ambiguous = !waiting && ctx.current_pass_index() == 0
        && !ctx.will_discard() && ctx.cumulative_frame_nr() > draft.frame
        && ctx.input(ambiguous_capture_keys);
    let before = ambiguous.then(|| draft.value.clone());
    let edge = menu_chords::take_draft_edge(ctx, draft);
    if let Some(previous) = waiting_snapshot {
        if edge != DraftEdge::Cancel {
            // While held keys are still retiring, pad step/reset/confirm
            // must not mutate or commit the draft or keep their drained edge.
            *draft = previous;
            draft.retire_pad();
            return (CaptureKeys::Competing, DraftEdge::None, true, clear);
        }
        return (CaptureKeys::Competing, DraftEdge::Cancel, true, false);
    }
    if let Some(previous) = before
        && edge != DraftEdge::Cancel
    {
        // Do not leave the previous candidate silently confirmable. Mixed
        // or overlapping presses cannot borrow another action or replace it.
        draft.update(previous);
        draft.reserved = None;
        draft.conflict = false;
        draft.invalid = true;
        return (CaptureKeys::Competing, DraftEdge::None, false, false);
    }
    (keys, edge, false, false)
}

fn capture_edge_if_current(ctx: &egui::Context, draft: &mut Draft, before_capture: &Draft,
    witness: Id, mark: Option<u64>) -> Option<(CaptureKeys, DraftEdge, bool, bool)>
{
    let fresh_escape = ctx.input(|i| i.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false,
            modifiers, .. } if *modifiers == egui::Modifiers::NONE)));
    let input = capture_edge(ctx, draft);
    #[cfg(test)]
    tests::advance_inventory_probe(ctx, tests::InventoryProbePoint::AfterInput);
    // The independent, fresh Escape still owns Cancel. A queued old pad Back
    // is not an Escape and cannot close the replacement's review.
    (capture_mark_current(ctx, witness, mark, before_capture)
        || (input.1 == DraftEdge::Cancel && fresh_escape)).then_some(input)
}

fn confirm_intent(edge: DraftEdge, pointer_confirm: bool, keys: CaptureKeys, pointer_batch: bool) -> bool {
    match edge {
        DraftEdge::Cancel | DraftEdge::Previous | DraftEdge::Next | DraftEdge::Reset => false,
        DraftEdge::Confirm => !pointer_confirm && !pointer_batch && keys != CaptureKeys::Competing,
        DraftEdge::None => pointer_confirm && pointer_batch && keys == CaptureKeys::Quiet,
    }
}

fn opener_id(which: Which) -> Id {
    let key = match which { Which::Guide => GUIDE, Which::Quick => QUICK, Which::Manual => MANUAL, Which::Recent => RECENT };
    Id::unique(("bp-set-row", OVERLAY, key))
}

fn owns_capture(draft: &Draft, current: Option<EditScope>, focus: Option<Id>) -> bool {
    current == Some(draft.scope) && focus == Some(opener_id(draft.which))
}

fn close_capture(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, draft: &Draft) {
    // A modal close is not a navigation request. Only this live opener may
    // reclaim its original Settings row; a different visit/owner/focus wins.
    let current = Visit::current(bp, f, ctx).map(edit_scope);
    if owns_capture(draft, current, bp.focus.current) {
        let id = opener_id(draft.which);
        bp.focus.pause_frame();
        bp.settings.last_focus = Some(id);
        bp.preferred = Some(id);
    }
    menu_chords::store_draft(ctx,None);
    clear_capture_temp(ctx);
    ctx.request_repaint();
}

fn cancel_capture(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, draft: &Draft) {
    f.app.toast(f.now, t!("Hotkeys"), t!("Shortcut unchanged"));
    close_capture(bp, f, ctx, draft);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DraftEdit { Unbind, Reset }

impl DraftEdit {
    const ALL: [Self; 2] = [Self::Unbind, Self::Reset];
    fn index(self) -> usize {
        match self { Self::Unbind => 0, Self::Reset => 1 }
    }
    fn apply(self, draft: &mut Draft) {
        match self { Self::Unbind => draft.update(None), Self::Reset => draft.reset() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditLayout {
    review: ReviewGeometry,
    buttons: [(Id, Rect, Rect); 2],
}

#[derive(Clone, Debug, Default)]
struct DraftEditFence {
    shown: Option<(u64, EditLayout)>,
    held: Option<(u64, DraftEdit, EditLayout)>,
}

impl DraftEditFence {
    fn intent(&mut self, ctx: &egui::Context, panel: &egui::containers::modal::ModalResponse<ReviewPaint>,
        permitted: bool) -> Option<DraftEdit>
    {
        let painted = &panel.inner;
        if !permitted || !panel.is_top_modal || painted.scrolling
            || ctx.current_pass_index() != 0 || ctx.will_discard()
        {
            *self = Self::default();
            return None;
        }

        let layout = EditLayout { review: painted.geometry,
            buttons: std::array::from_fn(|index| {
                let r = &painted.edits[index];
                (r.id, r.rect, r.interact_rect)
            }) };
        let visible = |action: DraftEdit| {
            let (_, rect, hit) = layout.buttons[action.index()];
            rect.is_finite() && rect.is_positive() && hit.is_finite()
                && hit.contains_rect(rect) && layout.review.candidate_clip.contains_rect(rect)
                && layout.review.screen.contains_rect(rect)
        };
        let frame = ctx.cumulative_frame_nr();
        let previously_shown = self.shown.replace((frame, layout));
        let previous_hold = self.held.take();
        let (pressed, released, down, origin, position, exclusive, tap) = ctx.input(|i| {
            let mut boundaries = i.events.iter().filter_map(|event| match event {
                egui::Event::PointerButton { button, pressed, pos, .. } => Some((*button, *pressed, *pos)),
                _ => None,
            });
            let first = boundaries.next();
            let second = boundaries.next();
            let released = i.pointer.primary_released();
            let interrupted = i.events.iter().any(|event| match event {
                egui::Event::WindowFocused(false)
                | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => true,
                egui::Event::PointerGone => !released,
                _ => false,
            });
            let tap = match (first, second) {
                (Some((egui::PointerButton::Primary, true, start)),
                 Some((egui::PointerButton::Primary, false, end))) => Some((start, end)),
                _ => None,
            };
            let exclusive = !interrupted && boundaries.next().is_none()
                && first.is_none_or(|(button, _, _)| button == egui::PointerButton::Primary)
                && (second.is_none() || tap.is_some());
            (i.pointer.primary_pressed(), released, i.pointer.primary_down(),
                i.pointer.press_origin(), i.pointer.interact_pos(), exclusive, tap)
        });
        if !exclusive { return None; }
        let target = |action: DraftEdit| &painted.edits[action.index()];
        let stable_layout = previously_shown.is_some_and(|(at, old)|
            at.checked_add(1) == Some(frame) && old == layout);
        let click = |action| target(action).clicked_by(egui::PointerButton::Primary)
            && DraftEdit::ALL.into_iter().all(|other| other == action
                || !target(other).clicked_by(egui::PointerButton::Primary));
        if let Some((start, end)) = tap {
            // Fast taps can arrive in one render batch. The complete new
            // contact must still match the previous and current actual paint.
            return (pressed && released && !down && previous_hold.is_none() && stable_layout)
                .then(|| DraftEdit::ALL.into_iter().find(|&action| visible(action)
                    && target(action).rect.contains(start) && target(action).rect.contains(end)
                    && click(action))).flatten();
        }
        if pressed {
            if released || !down || !stable_layout { return None; }
            let mut hits = DraftEdit::ALL.into_iter().filter(|&action| {
                let response = target(action);
                visible(action) && response.is_pointer_button_down_on()
                    && origin.is_some_and(|origin| response.rect.contains(origin))
            });
            if let (Some(action), None) = (hits.next(), hits.next()) {
                self.held = Some((frame, action, layout));
            }
            return None;
        }

        let (at, action, old) = previous_hold?;
        let action_response = target(action);
        if at.checked_add(1) != Some(frame) || old != layout || !visible(action)
            || !position.is_some_and(|pos| action_response.rect.contains(pos))
        { return None; }
        if released {
            // A release matching the exact same painted action is a proposal
            // only. The host still checks the live visit, prefs and inventory.
            return (!down && click(action)).then_some(action);
        }
        if down && action_response.is_pointer_button_down_on() {
            self.held = Some((frame, action, layout));
        }
        None
    }
}

struct ReviewPaint {
    geometry: ReviewGeometry,
    scrolling: bool,
    edits: [egui::Response; 2],
    confirm: bool,
    cancel: bool,
}

#[allow(clippy::too_many_arguments)]
fn paint_capture_review(ctx: &egui::Context, scale: f32, stick_scroll: f32,
    draft: &Draft, view: &MenuChordView, shown: &ConfirmationView,
    admitted_pass: bool, waiting_release: bool, stable: bool, key_batch: CaptureKeys,
    edge: DraftEdge, competing_pad: bool, first_review: bool,
) -> egui::containers::modal::ModalResponse<ReviewPaint> {
    let screen = ctx.content_rect();
    let scale = scale.max(0.5);
    let margin = (screen.width().min(screen.height()) * 0.05).clamp(0.0, 24.0).floor();
    let width = (540.0 * scale).min(screen.width() * 0.86)
        .min(screen.width() - 2.0 * margin).max(1.0);
    let height = (screen.height() - 2.0 * margin).max(1.0);
    let scroll_requested = stick_scroll != 0.0 || ctx.input(|i|
        i.smooth_scroll_delta != egui::Vec2::ZERO || i.events.iter().any(|e|
            matches!(e, egui::Event::MouseWheel { .. })));
    egui::Modal::new(Id::unique(("w50-menu-chord-modal",ctx.viewport_id())))
        .backdrop_color(Color32::from_black_alpha(170))
        .frame(egui::Frame::new().fill(Color32::from_rgb(35,38,46))
            .corner_radius(egui::CornerRadius::same(2))
            .inner_margin(egui::Margin::same(margin as i8)))
        .show(ctx, |ui| {
            ui.set_width(width);
            // Keep the action footer out of the scroll area. On a short
            // viewport all review text and draft edits still scroll.
            let gap = ui.spacing().item_spacing.y;
            let footer_h = (40.0 * scale).min(height * 0.33).max(1.0);
            let mut scroll = egui::ScrollArea::vertical().id_salt("hotkey-review-body")
                .max_height((height - footer_h - 2.0 * gap).max(1.0))
                .auto_shrink([false, true]).animated(false);
            if first_review { scroll = scroll.vertical_scroll_offset(0.0); }
            let body = scroll.show(ui, |ui| {
                if stick_scroll.is_finite() && stick_scroll != 0.0 && admitted_pass {
                    ui.scroll_with_delta(vec2(0.0, -stick_scroll));
                }
                ui.label(egui::RichText::new(t!("Configure shortcut")).size(24.0*scale).strong());
                ui.label(egui::RichText::new(title(draft.which)).size(16.0*scale));
                let instruction = if waiting_release {
                    if ctx.input(|i| i.keys_down.is_empty()) {
                        t!("Release the modifier keys to continue.").to_owned()
                    } else {
                        t!("Release the keys to continue.").to_owned()
                    }
                } else if draft.which.recording() {
                    format!("Ctrl+Shift + A–Z / 0–9   ·   ← →   ·   Y {}   ·   B {}",
                        t!("Reset to default"), t!("Cancel"))
                } else { t!("Press a key combination").to_owned() };
                ui.label(egui::RichText::new(instruction).size(16.0*scale));
                if draft.which.recording() {
                    ui.label(format!("{}: {}", t!("Current binding"), saved_binding_label(&view, draft.which)));
                }
                let text = value(draft.value.as_ref());
                // The widget rect snaps to physical pixels, but the scroll body can
                // end between pixels. Size it inward so the review fence can check
                // exact containment without treating genuinely clipped text as visible.
                let pixel = 1.0 / ui.ctx().pixels_per_point();
                let candidate_width = (ui.available_width().min(width) - pixel).max(0.0);
                let candidate = ui.add_sized(vec2(candidate_width, (44.0*scale).max(36.0)),
                    egui::Label::new(egui::RichText::new(text).size(20.0*scale).strong()).wrap());
                // The root modal owns pad A (not lower-page navigation). If
                // the candidate is clipped, A/bare Enter may only reveal
                // it in this scroll area. A later independent edge is needed.
                let clip = ui.clip_rect().intersect(screen);
                let revealing = admitted_pass && !waiting_release && edge == DraftEdge::Confirm
                    && key_batch != CaptureKeys::Competing
                    && (candidate.rect.top() < clip.top() || candidate.rect.bottom() > clip.bottom());
                if revealing { candidate.scroll_to_me(Some(egui::Align::Center)); }
                let candidate = candidate.rect;
                if let Some(target)=conflict_target(&draft) {
                    ui.colored_label(Color32::from_rgb(255,181,100), conflict_caption(target));
                } else if draft.conflict {
                    ui.colored_label(Color32::from_rgb(255,181,100), t!("Shortcut already in use"));
                } else if draft.invalid {
                    ui.colored_label(Color32::from_rgb(255,181,100), t!("Invalid shortcut"));
                }
                if draft.conflict {
                    ui.label(t!("Choose a different key combination."));
                }
                let edits = ui.horizontal_wrapped(|ui| {
                    let enabled = admitted_pass && !waiting_release && stable
                        && key_batch == CaptureKeys::Quiet && edge == DraftEdge::None && !competing_pad;
                    [
                        ui.add_enabled(enabled, egui::Button::new(t!("Unbind"))),
                        ui.add_enabled(enabled, egui::Button::new(t!("Reset to default"))),
                    ]
                }).inner;
                (candidate, ui.clip_rect(), edits, revealing)
            });
            let (candidate, candidate_clip, edits, revealing) = body.inner;
            let candidate_clip = candidate_clip.intersect(body.inner_rect).intersect(screen);
            let candidate_visible = candidate.is_finite() && candidate.is_positive()
                && candidate_clip.contains_rect(candidate) && screen.contains_rect(candidate);
            let edit_released = edits.iter().any(|response|
                response.clicked_by(egui::PointerButton::Primary));
            let valid = admitted_pass && !waiting_release && stable && !edit_released && candidate_visible
                && !scroll_requested && !revealing && confirmation_key_level(ctx, key_batch) && shown.pair.is_some();
            let (confirm, cancel, footer_clip) = ui.horizontal(|ui| {
                let half = ((ui.available_width()-ui.spacing().item_spacing.x)*0.5).max(1.0);
                let size = vec2(half, footer_h);
                let confirm = ui.add_enabled(valid, egui::Button::new(t!("Confirm")).wrap().min_size(size));
                let cancel = ui.add_enabled(admitted_pass, egui::Button::new(t!("Cancel")).wrap().min_size(size));
                (confirm, cancel, ui.clip_rect().intersect(screen))
            }).inner;
            let geometry = ReviewGeometry {
                screen, scale, pixels_per_point:ctx.pixels_per_point(),
                candidate,candidate_clip, confirm:confirm.rect,cancel:cancel.rect,footer_clip,
                offset:body.state.unclamped_offset(),
                painted: ui.is_visible() && confirm.interact_rect.contains_rect(confirm.rect)
                    && cancel.interact_rect.contains_rect(cancel.rect),
            };
            let scrolling = scroll_requested || revealing || body.state.velocity() != egui::Vec2::ZERO
                || body.state.overscroll() != egui::Vec2::ZERO;
            #[cfg(test)]
            tests::advance_inventory_probe(ctx, tests::InventoryProbePoint::InPaint);
            ReviewPaint { geometry, scrolling, edits,
                confirm:confirm.clicked_by(egui::PointerButton::Primary),
                cancel:cancel.clicked() && footer_clip.contains_rect(cancel.rect) }
        })
}
fn review_admission(fence: &mut ReviewFence, ctx: &egui::Context,
    panel: &egui::containers::modal::ModalResponse<ReviewPaint>, pointer: bool,
    edge: DraftEdge, keys: CaptureKeys, waiting_release: bool) -> bool
{
    let review = &panel.inner;
    let stable = fence.observe(ctx.cumulative_frame_nr(), review.geometry,
        review.scrolling || !panel.is_top_modal, pointer, edge == DraftEdge::Confirm,
        keys == CaptureKeys::Quiet && !pointer && !review.scrolling);
    stable && !waiting_release && ctx.current_pass_index() == 0 && !ctx.will_discard()
}

fn show_capture(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, current: Option<EditScope>) {
    let had_draft = menu_chords::draft(ctx).is_some();
    if !menu_chords::retain_draft(ctx,current) {
        if had_draft {
            clear_capture_temp(ctx);
            ctx.request_repaint();
        }
        return;
    }
    let Some(mut draft) = menu_chords::draft(ctx) else { return; };
    let admitted_pass = ctx.current_pass_index() == 0 && !ctx.will_discard();
    if admitted_pass && !owns_capture(&draft, current, bp.focus.current) {
        // The root modal fence still drains the original batch, but a
        // replaced row must never resume or commit its old draft.
        menu_chords::store_draft(ctx,None);
        clear_capture_temp(ctx);
        ctx.request_repaint();
        return;
    }
    let mark = crate::bigpicture::input::capture_pad_mark(ctx);
    let witness = witness_key(ctx);
    let pad_transition = if admitted_pass {
        let key = pad_session_key(ctx);
        let mut session = ctx.data(|d| d.get_temp::<CapturePadSession>(key));
        let transition = observe_pad_session_marked(&mut session, CaptureRelease::from(&draft), bp.pads, mark);
        ctx.data_mut(|d| {
            if let Some(live) = session { d.insert_temp(key, live); }
        });
        transition
    } else {
        PadDeviceTransition::Unchanged
    };
    if pad_transition == PadDeviceTransition::Disconnected {
        cancel_capture(bp, f, ctx, &draft);
        return;
    }
    let view = f.app.prefs.menu_chord_view(Some(draft.scope.owner));
    if view.pair != draft.initial || view.pending {
        close_capture(bp,f,ctx,&draft);
        return;
    }
    // Keep only the fact of a competing key batch, never the input contents.
    // Inspect before take_draft_edge consumes even rejected keys.
    let reconnected = pad_transition == PadDeviceTransition::Reconnected;
    // Retire the whole old pad batch before the reducer (including Back).
    // Keyboard Escape remains the independent owner. A held replacement
    // cannot borrow the previous physical confirmation fence.
    let fresh_pad = draft.fresh_inventory_pad(ctx);
    if reconnected || mark.is_some_and(|m| m & 1 == 0) {
        if !fresh_pad { draft.retire_pad(); }
        retire_inventory_review(ctx, witness);
    }
    let before_capture = draft.clone();
    let before_reconnect = (reconnected && !fresh_pad).then(|| draft.clone());
    // The reducer applies draft-only pad edits and returns None, including
    // a no-op Reset. Inspect the same admitted pad edge before reducing.
    let pad_edge = draft.current_pad_edge(ctx.cumulative_frame_nr(), mark);
    let competing_pad = pad_edge.is_some();
    let pad_reset = pad_reset_will_apply(ctx, &draft, pad_edge);
    let Some((key_batch, edge, waiting_release, clear_release)) =
        capture_edge_if_current(ctx, &mut draft, &before_capture, witness, mark)
    else { return; };
    if edge == DraftEdge::Cancel {
        cancel_capture(bp,f,ctx,&draft);
        return;
    }
    let (key_batch, edge) = if let Some(previous) = before_reconnect {
        draft = previous;
        (CaptureKeys::Competing, DraftEdge::None)
    } else {
        (key_batch, edge)
    };
    // A confirm only consents to the replacement already presented. A
    // changed key and pointer Confirm, or pad A and a pointer reset/unbind,
    // can arrive in the same frame even though neither intended both actions.
    let shown = ConfirmationView::from_draft(&draft);
    // A raw captured candidate may survive a late discarded paint as a
    // draft only. Unreviewed pointer edits or confirmation never do.
    let captured_draft = draft.clone();
    let (down, pointer_edge) = ctx.input(|i| (i.pointer.primary_down(),
        i.pointer.primary_pressed() || i.pointer.primary_released()));
    let pointer = down || pointer_edge;
    let mut fence = ctx.data(|d| d.get_temp::<ConfirmationFence>(witness)).unwrap_or_default();
    let semantic_stable = fence.observe_capture(ctx.cumulative_frame_nr(), shown.clone(), pointer,
        key_batch, competing_pad);
    let panel = paint_capture_review(ctx, f.s, f.stick_scroll, &draft, &view, &shown,
        admitted_pass, waiting_release, semantic_stable, key_batch, edge, competing_pad,
        fence.review.shown.is_none());
    let review = &panel.inner;
    let geometry = review.geometry;
    let review_stable = review_admission(&mut fence.review, ctx, &panel,
        pointer, edge, key_batch, waiting_release);
    let keyboard_stable = fence.keyboard_confirm.observe(ctx, key_batch, pointer);
    let stable = semantic_stable && review_stable && keyboard_stable;
    if !admitted_pass { return; }
    let cancel = panel.is_top_modal && (review.cancel || panel.should_close());
    let proposed_edit = fence.edit.intent(ctx, &panel, semantic_stable && !waiting_release
        && key_batch == CaptureKeys::Quiet && edge == DraftEdge::None && !competing_pad);
    if !capture_mark_current(ctx, witness, mark, &before_capture) {
        if cancel && !ctx.will_discard() { cancel_capture(bp, f, ctx, &before_capture); }
        return;
    }
    if ctx.will_discard() {
        let mut retained = if pad_reset { before_capture } else { captured_draft };
        retained.retire_pad();
        menu_chords::store_draft(ctx, Some(retained));
        ctx.request_repaint();
        return;
    }
    // A fresh modal cancel wins before either kind of edit. The body painter
    // has no write access to the draft, even on reflow or provisional passes.
    if cancel {
        cancel_capture(bp, f, ctx, &draft);
        return;
    }
    let applied_edit = proposed_edit.filter(|_| {
        owns_capture(&draft, Visit::current(bp, f, ctx).map(edit_scope), bp.focus.current)
            && f.app.prefs.menu_chord_view(Some(draft.scope.owner)) == view
    });
    if let Some(edit) = applied_edit { edit.apply(&mut draft); }
    let edited = pad_reset || applied_edit.is_some();
    settle_capture_release(ctx, &draft, clear_release, pad_reset || applied_edit == Some(DraftEdit::Reset));
    if !clear_release && waiting_release && capture_keyboard_neutral(ctx) {
        // A mixed batch that ends unmodified is not itself neutral. Make
        // sure an idle launcher still paints the quiet frame that follows.
        ctx.request_repaint();
    }
    if edited { fence.edited(pointer); }
    ctx.data_mut(|d| d.insert_temp(witness, fence));
    // Paint a quiet frame after a retired release as well as after a key edit.
    if edited || (!stable && !down && geometry.full()) { ctx.request_repaint(); }
    // B/Escape never confirms or enters lower settings navigation. A stale
    // owner or visit cannot save, and an inventory change retires the batch.
    if let Some(replacement) = shown.confirmed(&draft, stable, edited,
        confirm_intent(edge, review.confirm, key_batch, pointer)) {
        let current = Visit::current(bp,f,ctx).map(edit_scope);
        if owns_capture(&draft, current, bp.focus.current)
            && f.app.prefs.menu_chord_view(Some(draft.scope.owner)) == view
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
        {
            if !capture_mark_current(ctx, witness, mark, &before_capture) { return; }
            if replacement == view.pair {
                // A valid duplicate confirmation (including clearing an
                // already unbound key) does not warrant a preference write.
                f.app.toast(f.now, t!("Hotkeys"), t!("Shortcut unchanged"));
                close_capture(bp, f, ctx, &draft);
                return;
            }
            if f.app.prefs.request_menu_chords(draft.scope.owner,view,replacement) {
                close_capture(bp,f,ctx,&draft);
                return;
            }
        }
    }
    if capture_mark_current(ctx, witness, mark, &before_capture) {
        menu_chords::store_draft(ctx,Some(draft));
    }
}

fn begin_row(key: &'static str, title: &str, visit: Option<Visit>, frame: u64,
    which: Which, shown: MenuChordView) -> Row
{
    action_row(key, "", title, act(move |bp,f,ctx| {
        let Some(visit) = visit else { return };
        if shown.pending || menu_chords::modal_fenced(ctx)
            || settings_dropdown_closed_this_frame(bp, ctx)
            || Visit::current(bp,f,ctx) != Some(visit) || !bp.w21_settings_body_confirm_scope()
            || bp.focus.current != Some(Id::unique(("bp-set-row",OVERLAY,key)))
            || ctx.cumulative_frame_nr() != frame || ctx.current_pass_index()!=0 || ctx.will_discard()
            || f.app.prefs.menu_chord_view(Some(visit.owner))!=shown
        { return; }
        let draft = Draft::new(edit_scope(visit),which,shown.pair,frame);
        let held = !capture_keyboard_neutral(ctx)
            || ctx.input(|i| capture_modified(&i.events, i.modifiers));
        let release = CaptureRelease::from(&draft);
        let pads_key = pad_session_key(ctx);
        let witness = witness_key(ctx);
        let mark = crate::bigpicture::input::capture_pad_mark(ctx);
        menu_chords::set_waiting_release(ctx, held.then_some(&draft));
        ctx.data_mut(|d| {
            d.insert_temp(pads_key, CapturePadSession { release, pads: bp.pads, mark });
            d.remove::<ConfirmationFence>(witness);
        });
        menu_chords::store_draft(ctx,Some(draft));
        ctx.request_repaint();
    }))
}

pub(super) fn project_row_groups(
    visit: Option<Visit>, frame: u64, shown: MenuChordView,
) -> ([Row; 3], [Row; 3]) {
    let button = |key, which| begin_row(key, &title(which), visit, frame, which, shown.clone());
    (
        [
            Row::Info { label: t!("Hotkeys").into(), value: String::new() },
            button(GUIDE, Which::Guide),
            button(QUICK, Which::Quick),
        ],
        [
            Row::Info { label: t!("Game Recording").into(), value: String::new() },
            button(MANUAL, Which::Manual),
            button(RECENT, Which::Recent),
        ],
    )
}

pub(super) fn row_groups(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
) -> ([Row; 3], [Row; 3]) {
    // Both groups share the same retained editor and committed readback.
    // Pump the modal once, not once per group.
    let visit = Visit::current(bp, f, ctx);
    show_capture(bp, f, ctx, visit.map(edit_scope));
    let shown = f.app.prefs.menu_chord_view(visit.map(|v| v.owner));
    project_row_groups(visit, ctx.cumulative_frame_nr(), shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    fn synthetic_draft() -> Draft {
        Draft::new(EditScope { owner: crate::app::ScreenshotUiScope::synthetic(1001, 2, Some(3)),
            visit: 4, opened: 5, viewport: egui::ViewportId::ROOT },
            Which::Guide, menu_chords::MenuChords::default(), 6)
    }

    #[test]
    fn m45s_retry_label_keeps_previous_failure_and_committed_binding() {
        let pair = menu_chords::MenuChords::default();
        for which in Which::ALL {
            let label = value(pair.get(which));
            let view = MenuChordView { pair: pair.clone(), pending: true, failed: true };
            assert_eq!(saved_binding_label(&view, which),
                format!("{} · {} · {}", label, t!("Failed"), t!("Pending")));
        }
    }

    #[test]
    fn m26j_recording_binding_conflict_clear_and_summary_use_committed_pair() {
        use menu_chords::Chord;
        let chord = |key: &str| -> Chord {
            serde_json::from_value(serde_json::json!({
                "key": key, "shift": true, "ctrl": true, "alt": false
            })).unwrap()
        };
        let defaults = menu_chords::MenuChords::default();
        let scope = synthetic_draft().scope;
        for (which, other) in [(Which::Manual, Which::Recent), (Which::Recent, Which::Manual)] {
            let mut draft = Draft::new(scope, which, defaults.clone(), 5);
            assert_eq!(value(draft.initial.get(which)), t!("Not bound"));
            draft.update(Some(chord("R")));
            let configured = ConfirmationView::from_draft(&draft)
                .confirmed(&draft, true, false, true).unwrap();
            assert_eq!(value(configured.get(which)), chord("R").label());
            assert_eq!(configured.get(which).and_then(Chord::recording_symbol), Some('r'));
            let mut second = Draft::new(scope, other, configured.clone(), 8);
            second.update(Some(chord("R")));
            assert_eq!(conflict_target(&second), Some(ConflictTarget::Menu(which)));
            assert!(ConfirmationView::from_draft(&second).confirmed(&second,true,false,true).is_none());
            second.update(Some(chord("K")));
            let both = second.replacement().unwrap();
            assert_eq!(value(both.get(other)), chord("K").label());
            let mut clear = Draft::new(scope, which, both.clone(), 12);
            clear.update(None);
            assert_eq!(value(clear.initial.get(which)), chord("R").label());
            assert_eq!(value(clear.value.as_ref()), t!("Not bound"));
            let cleared = clear.replacement().unwrap();
            assert_eq!(value(cleared.get(which)), t!("Not bound"));
            assert_eq!(cleared.get(other), both.get(other));
            let mut reset = Draft::new(scope,other,cleared,14);
            reset.reset();
            assert_eq!(reset.replacement(), Some(defaults.clone()));
        }
    }

    #[test]
    fn m26j_mixed_recording_keys_retire_confirmable_candidate_until_new_selection() {
        let mods = egui::Modifiers { shift: true, ctrl: true, command: true, ..egui::Modifiers::NONE };
        let press = |key, repeat| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat, modifiers: mods,
        };
        for events in [
            vec![press(egui::Key::K,false), press(egui::Key::K,false)],
            vec![press(egui::Key::K,false), press(egui::Key::R,false)],
            vec![press(egui::Key::K,false), press(egui::Key::R,true)],
            vec![press(egui::Key::K,true), press(egui::Key::R,false)],
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut d = Draft::new(synthetic_draft().scope,Which::Recent,menu_chords::MenuChords::default(),0);
            let k = serde_json::from_value(serde_json::json!({
                "key":"M", "shift":true, "ctrl":true, "alt":false
            })).unwrap();
            d.update(Some(k));
            let old = d.value.clone();
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                // Inject already-normalized synthetic input just as the existing capture tests do.
                ctx.input_mut(|i| i.events.extend(events.clone()));
                let (_,edge,_,_) = capture_edge(ctx,&mut d);
                assert_eq!(edge,DraftEdge::None);
                assert_eq!(d.value,old);
                assert!(d.invalid && d.replacement().is_none());
                assert!(ConfirmationView::from_draft(&d).confirmed(&d,true,false,true).is_none());
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                ctx.input_mut(|i| i.events.push(press(egui::Key::K,false)));
                capture_edge(ctx,&mut d);
                assert_eq!(d.replacement().unwrap().get(Which::Recent)
                    .and_then(menu_chords::Chord::recording_symbol),Some('k'));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_hotkey_cross_action_feedback_requires_clear_or_explicit_other_binding_change() {
        let mut draft=synthetic_draft();
        let original=draft.initial.clone();
        draft.update(original.get(Which::Quick).cloned());
        assert_eq!(conflict_target(&draft),Some(ConflictTarget::Menu(Which::Quick)));
        assert!(conflict_caption(conflict_target(&draft).unwrap()).contains(title(Which::Quick).as_str()));
        assert!(ConfirmationView::from_draft(&draft).pair.is_none());
        draft.reserved=Some(FixedAction::Screenshot);
        draft.conflict=true;
        assert_eq!(conflict_target(&draft),Some(ConflictTarget::Fixed(FixedAction::Screenshot)));
        assert!(conflict_caption(conflict_target(&draft).unwrap()).contains(t!("Screenshot")));
        assert!(ConfirmationView::from_draft(&draft).confirmed(&draft,true,false,true).is_none());
        draft.update(None);
        let cleared=ConfirmationView::from_draft(&draft).confirmed(&draft,true,false,true).unwrap();
        assert!(cleared.get(Which::Guide).is_none());
        assert_eq!(cleared.get(Which::Quick),original.get(Which::Quick));
        draft.reset();
        assert_eq!(ConfirmationView::from_draft(&draft).pair,Some(original));
        assert_eq!(conflict_target(&draft),None);
    }

    #[test]
    fn w52_hotkey_confirmation_only_commits_the_presented_candidate() {
        let mut draft = synthetic_draft();
        let initial = ConfirmationView::from_draft(&draft);
        assert_eq!(initial.confirmed(&draft, true, false, true).as_ref(), initial.pair.as_ref());
        draft.update(None);
        assert!(initial.confirmed(&draft, true, false, true).is_none());
        let unbound = ConfirmationView::from_draft(&draft);
        assert!(unbound.confirmed(&draft, true, true, true).is_none()); // mixed A/Unbind
        assert!(unbound.confirmed(&draft, true, false, false).is_none());
        assert!(unbound.confirmed(&draft, true, false, true).unwrap().get(Which::Guide).is_none());
        let conflict = draft.initial.get(Which::Quick).cloned();
        draft.update(conflict);
        assert!(ConfirmationView::from_draft(&draft).confirmed(&draft, true, false, true).is_none());
        draft.reset();
        assert_eq!(ConfirmationView::from_draft(&draft), initial);
    }

    #[test]
    fn w52_hotkey_same_value_or_ambiguous_key_batch_cannot_confirm_by_pointer() {
        let draft = synthetic_draft();
        let shown = ConfirmationView::from_draft(&draft);
        // A reducer can return None despite a competing captured key(s),
        // including a retyped identical chord. No pointer action can use it.
        assert!(shown.confirmed(&draft, true, false,
            confirm_intent(DraftEdge::None, true, CaptureKeys::Competing, true)).is_none());
        assert!(!confirm_intent(DraftEdge::None, true, CaptureKeys::Quiet, false));
        assert!(!confirm_intent(DraftEdge::Confirm, true, CaptureKeys::Enter, true));
        assert!(!confirm_intent(DraftEdge::Confirm, false, CaptureKeys::Quiet, true)); // pad A + held pointer
        assert!(!confirm_intent(DraftEdge::Cancel, true, CaptureKeys::Quiet, true));
        assert!(shown.confirmed(&draft, true, false,
            confirm_intent(DraftEdge::None, true, CaptureKeys::Quiet, true)).is_some());
        assert!(shown.confirmed(&draft, true, false,
            confirm_intent(DraftEdge::Confirm, false, CaptureKeys::Quiet, false)).is_some()); // pad
        assert!(shown.confirmed(&draft, true, false,
            confirm_intent(DraftEdge::Confirm, false, CaptureKeys::Enter, false)).is_some()); // bare Enter
    }

    #[test]
    fn w52_hotkey_capture_reducer_same_chord_and_ambiguous_batch_keep_pointer_unadmitted() {
        let key = |key, shift, ctrl| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers { shift, ctrl, command: ctrl, ..egui::Modifiers::NONE },
        };
        for events in [
            vec![key(egui::Key::Tab, true, false)],
            vec![key(egui::Key::Tab, true, false), key(egui::Key::Tab, true, true)],
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut first = ctx.run_ui(egui::RawInput::default(), |_| {});
            textures.finish(&mut first);
            let mut output = ctx.run_ui(egui::RawInput { events, focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                let mut draft = synthetic_draft();
                draft.frame = ctx.cumulative_frame_nr().saturating_sub(1);
                let shown = ConfirmationView::from_draft(&draft);
                let competing = capture_key_batch(ctx);
                assert_eq!(competing, CaptureKeys::Competing);
                let edge = menu_chords::take_draft_edge(ctx, &mut draft);
                assert_eq!(edge, DraftEdge::None);
                assert_eq!(ConfirmationView::from_draft(&draft), shown);
                assert_eq!(capture_key_batch(ctx), CaptureKeys::Quiet); // reducer consumed them
                assert!(shown.confirmed(&draft, true, false,
                    confirm_intent(edge, true, competing, true)).is_none());
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_hotkey_repeated_escape_or_chord_cannot_borrow_pad_confirmation() {
        let key = |key, modifiers, repeat| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat, modifiers,
        };
        for repeated in [
            key(egui::Key::Escape, egui::Modifiers::NONE, true),
            key(egui::Key::Tab, egui::Modifiers::SHIFT, true),
            key(egui::Key::Enter, egui::Modifiers::NONE, true),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let initial = synthetic_draft().initial;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                let mut draft = synthetic_draft();
                draft.frame = ctx.cumulative_frame_nr();
                draft.update(None); // reviewed but not yet committed
                menu_chords::store_draft(ctx,Some(draft));
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                // Inject exactly the synthetic repeat that the existing
                // capture reducer receives after native queue admission.
                ctx.input_mut(|i| i.events.push(repeated.clone()));
                menu_chords::queue_draft_pad(ctx,DraftEdge::Confirm);
                let mut draft = menu_chords::draft(ctx).unwrap();
                let presented = ConfirmationView::from_draft(&draft);
                let keys = capture_key_batch(ctx);
                assert_eq!(keys,CaptureKeys::Competing);
                let edge = menu_chords::take_draft_edge(ctx,&mut draft);
                assert_eq!(edge,DraftEdge::Confirm); // existing pad reducer
                assert_eq!(draft.initial,initial);
                assert_eq!(capture_key_batch(ctx),CaptureKeys::Quiet);
                assert!(presented.confirmed(&draft,true,false,
                    confirm_intent(edge,false,keys,false)).is_none());
                // Fresh explicit Back still owns the batch and never stores
                // an exit key, despite the pending valid candidate.
                menu_chords::store_draft(ctx,Some(draft.clone()));
                menu_chords::queue_draft_pad(ctx,DraftEdge::Cancel);
                let mut draft = menu_chords::draft(ctx).unwrap();
                let edge = menu_chords::take_draft_edge(ctx,&mut draft);
                assert_eq!(edge,DraftEdge::Cancel);
                assert!(!confirm_intent(edge,false,CaptureKeys::Quiet,false));
                assert_eq!(draft.initial,initial);
                menu_chords::store_draft(ctx,None);
                assert!(menu_chords::modal_fenced(ctx));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_hotkey_inherited_modifiers_need_a_quiet_release_before_capture() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let key = |key, modifiers| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers,
        };
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = synthetic_draft();
        let mut out = ctx.run_ui(RawInput { events: vec![Event::ModifiersChanged(Modifiers::SHIFT)],
            ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            draft.frame = ctx.cumulative_frame_nr();
            assert!(ctx.input(|i| capture_modified(&i.events, i.modifiers)));
            menu_chords::set_waiting_release(ctx, Some(&draft));
            menu_chords::store_draft(ctx, Some(draft.clone()));
        });
        textures.finish(&mut out);
        let initial = draft.value.clone();

        // The user's modifier was already down. Neither the next key nor
        // a queued pad A may borrow it, even after automatic repeat ages.
        for events in [vec![key(Key::J, Modifiers::SHIFT)],
            vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::ModifiersChanged(Modifiers::NONE),
                Event::Key { key: Key::J, physical_key: None, pressed: false, repeat: false,
                    modifiers: Modifiers::NONE }]]
        {
            let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                menu_chords::queue_draft_pad(ctx, DraftEdge::Confirm);
                let mut draft = menu_chords::draft(ctx).unwrap();
                assert_eq!(capture_edge(ctx, &mut draft),
                    (CaptureKeys::Competing, DraftEdge::None, true, false));
                assert_eq!(draft.value, initial);
                menu_chords::store_draft(ctx, Some(draft));
            });
            textures.finish(&mut out);
        }
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            let mut draft = menu_chords::draft(ctx).unwrap();
            assert_eq!(capture_edge(ctx, &mut draft),
                (CaptureKeys::Competing, DraftEdge::None, true, true));
            menu_chords::set_waiting_release(ctx, None);
            menu_chords::store_draft(ctx, Some(draft));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(RawInput { events: vec![Event::ModifiersChanged(Modifiers::SHIFT),
            key(Key::K, Modifiers::SHIFT)], ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            let mut draft = menu_chords::draft(ctx).unwrap();
            assert_eq!(capture_edge(ctx, &mut draft),
                (CaptureKeys::Competing, DraftEdge::None, false, false));
            assert_eq!(draft.value.as_ref().map(menu_chords::Chord::label).as_deref(), Some("Shift+K"));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_hotkey_waiting_release_still_allows_fresh_cancel() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = synthetic_draft();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            draft.frame = ctx.cumulative_frame_nr();
            menu_chords::set_waiting_release(ctx, Some(&draft));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { events: vec![egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }], ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert_eq!(capture_edge(ctx, &mut draft),
                (CaptureKeys::Competing, DraftEdge::Cancel, true, false));
            assert_eq!(draft.value.as_ref(), draft.initial.get(draft.which));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_hotkey_capture_remains_owned_by_exact_opener_and_visit() {
        let draft = synthetic_draft();
        let original = draft.initial.clone();
        assert!(owns_capture(&draft,Some(draft.scope),Some(opener_id(Which::Guide))));
        assert!(!owns_capture(&draft,Some(draft.scope),Some(opener_id(Which::Quick))));
        assert!(!owns_capture(&draft,Some(draft.scope),None));
        assert!(!owns_capture(&draft,None,Some(opener_id(Which::Guide))));
        let mut next = draft.scope;
        next.visit += 1;
        assert!(!owns_capture(&draft,Some(next),Some(opener_id(Which::Guide))));
        next = draft.scope;
        next.owner = crate::app::ScreenshotUiScope::synthetic(1002,2,Some(3));
        assert!(!owns_capture(&draft,Some(next),Some(opener_id(Which::Guide))));
        assert_eq!(draft.initial,original);
    }

    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum InventoryProbePoint { AfterInput, InPaint }

    #[derive(Clone)]
    struct InventoryProbe {
        point: InventoryProbePoint,
        mark: Arc<AtomicU64>,
        next: u64,
    }

    fn inventory_probe_id() -> Id { Id::new("m33i-hotkey-inventory-test-probe") }

    pub(super) fn advance_inventory_probe(ctx: &egui::Context, point: InventoryProbePoint) {
        let id = inventory_probe_id();
        let probe = ctx.data_mut(|data| {
            let probe = data.get_temp::<InventoryProbe>(id).filter(|p| p.point == point);
            if probe.is_some() { data.remove::<InventoryProbe>(id); }
            probe
        });
        if let Some(probe) = probe { probe.mark.store(probe.next, Ordering::Release); }
    }

    #[test]
    fn w53_hotkey_mid_paint_inventory_swap_retires_without_context_lock() {
        // Keep the watchdog off the Context lock. It must fail rather than
        // waiting forever if a Context key is read inside the retirement lock.
        let (finished, completion) = std::sync::mpsc::channel();
        let test = std::thread::spawn(move || {
            for (point, before, after) in [
                (InventoryProbePoint::AfterInput, 3, 4),
                (InventoryProbePoint::InPaint, 3, 4),
                (InventoryProbePoint::AfterInput, 4, 5),
                (InventoryProbePoint::InPaint, 4, 5),
            ] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let inventory = Arc::new(AtomicU64::new(before));
                // Same typed Context entry read by the production pad reader.
                let inventory_key = Id::new("w53-capture-pad-inventory");
                let mut draft = synthetic_draft();
                let mut warm = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    let witness = witness_key(ctx);
                    ctx.data_mut(|d| {
                        d.insert_temp(inventory_key, inventory.clone());
                        d.insert_temp(witness, ConfirmationFence::default());
                    });
                    draft.frame = ctx.cumulative_frame_nr();
                    menu_chords::store_draft(ctx, Some(draft.clone()));
                });
                textures.finish(&mut warm);
                let original = ConfirmationView::from_draft(&draft);
                let mut retired = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    events: vec![egui::Event::Key { key: egui::Key::J, physical_key: None,
                        pressed: true, repeat: false, modifiers: egui::Modifiers::SHIFT }],
                    ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    let witness = witness_key(ctx);
                    ctx.data_mut(|d| d.insert_temp(inventory_probe_id(),
                        InventoryProbe { point, mark: inventory.clone(), next: after }));
                    let snapshot = draft.clone();
                    let Some((keys, edge, waiting, _)) = capture_edge_if_current(
                        ctx, &mut draft, &snapshot, witness, Some(before),
                    ) else {
                        retired = point == InventoryProbePoint::AfterInput;
                        return;
                    };
                    let view = MenuChordView { pair: draft.initial.clone(), pending: false, failed: false };
                    let shown = ConfirmationView::from_draft(&draft);
                    let _paint = paint_capture_review(ctx, 1.0, 0.0, &draft, &view, &shown,
                        true, waiting, true, keys, edge, false, false);
                    retired = point == InventoryProbePoint::InPaint
                        && !capture_mark_current(ctx, witness, Some(before), &snapshot);
                });
                textures.finish(&mut out);
                assert!(retired, "changed generation/neutral bit did not retire at its input or paint gate");
                assert_eq!(inventory.load(Ordering::Acquire), after);
                assert_eq!(ConfirmationView::from_draft(&menu_chords::draft(&ctx).unwrap()), original);
                let witness = witness_key(&ctx);
                assert!(ctx.data(|d| d.get_temp::<ConfirmationFence>(witness)).is_none());
            }
            finished.send(()).unwrap();
        });
        let complete = completion.recv_timeout(std::time::Duration::from_secs(20));
        if matches!(complete, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            panic!("inventory retirement blocked the real modal paint pass");
        }
        test.join().unwrap();
        complete.unwrap();
    }

    #[test]
    fn w53_hotkey_draft_edit_reflow_and_competing_inputs_require_fresh_contact() {
        use egui::{Event, Modifiers, PointerButton, RawInput};
        let touch = |p, pressed| Event::PointerButton {
            pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let large = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let reflow = Rect::from_min_size(pos2(0.0, 0.0), vec2(1276.0, 720.0));
        let short = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 260.0));
        for scale in [1.0, 1.5, 2.0] {
            for action in DraftEdit::ALL {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut draft = Draft::new(synthetic_draft().scope, Which::Guide,
                    menu_chords::MenuChords::default(), 0);
                if action == DraftEdit::Reset { draft.update(None); }
                let original = ConfirmationView::from_draft(&draft);
                let view = MenuChordView { pair: draft.initial.clone(), pending: false, failed: false };
                let mut fence = ConfirmationFence::default();
                let paint = |textures: &mut FrameTextures, fence: &mut ConfirmationFence,
                    draft: &mut Draft, viewport, stick, events, pad: Option<DraftEdge>| {
                    let mut seen = None;
                    let mut out = ctx.run_ui(RawInput {
                        screen_rect: Some(viewport), events, ..Default::default()
                    }, |ui| {
                        let ctx = ui.ctx();
                        if ctx.current_pass_index() != 0 { return; }
                        if let Some(pad) = pad {
                            menu_chords::store_draft(ctx, Some(draft.clone()));
                            menu_chords::queue_draft_pad(ctx, pad);
                            if let Some(queued) = menu_chords::draft(ctx) { *draft = queued; }
                        }
                        let frame = ctx.cumulative_frame_nr();
                        let competing = draft.current_pad_edge(frame, None).is_some();
                        let shown_before = draft.clone();
                        let witness = witness_key(ctx);
                        let Some((keys, edge, waiting, _)) = capture_edge_if_current(
                            ctx, draft, &shown_before, witness, None,
                        ) else { return; };
                        let pointer = ctx.input(|i| i.pointer.primary_down()
                            || i.pointer.primary_pressed() || i.pointer.primary_released());
                        let shown = ConfirmationView::from_draft(draft);
                        let stable = fence.observe_input(frame, shown.clone(), pointer,
                            keys == CaptureKeys::Competing);
                        let panel = paint_capture_review(ctx, scale, stick, draft, &view, &shown,
                            true, waiting, stable, keys, edge, competing, fence.review.shown.is_none());
                        let _ = review_admission(&mut fence.review, ctx, &panel, pointer,
                            edge, keys, waiting);
                        let edit = fence.edit.intent(ctx, &panel, stable && !waiting
                            && keys == CaptureKeys::Quiet && edge == DraftEdge::None && !competing);
                        if ctx.will_discard() { return; }
                        if let Some(edit) = edit {
                            edit.apply(draft);
                            fence.edited(pointer);
                        }
                        seen = Some((panel.inner.edits[action.index()].rect, edit, edge));
                    });
                    textures.finish(&mut out);
                    seen
                };

                // Settle the real modal before a primary contact. No
                // synthetic response is supplied to the painter or arbiter.
                let mut rect = Rect::NOTHING;
                for _ in 0..6 {
                    rect = paint(&mut textures, &mut fence, &mut draft, large, 0.0,
                        vec![], None).unwrap().0;
                }
                let pos = rect.center();
                let press = || vec![Event::PointerMoved(pos), touch(pos, true)];
                let release = || vec![Event::PointerMoved(pos), touch(pos, false)];
                assert!(paint(&mut textures, &mut fence, &mut draft, large, 0.0,
                    press(), None).unwrap().1.is_none());
                let (moved, edit, _) = paint(&mut textures, &mut fence, &mut draft,
                    reflow, 0.0, release(), None).unwrap();
                assert!(moved.contains(pos), "old contact must still hit the new button");
                assert_eq!(edit, None);
                assert_eq!(ConfirmationView::from_draft(&draft), original);

                for _ in 0..6 {
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0, vec![], None);
                }
                paint(&mut textures, &mut fence, &mut draft, large, 0.0, press(), None);
                assert_eq!(paint(&mut textures, &mut fence, &mut draft, short, 25.0,
                    release(), None).unwrap().1, None);
                assert_eq!(ConfirmationView::from_draft(&draft), original);

                for _ in 0..6 {
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0, vec![], None);
                }
                paint(&mut textures, &mut fence, &mut draft, large, 0.0, press(), None);
                // The Guide reducer returns None and changes nothing for pad
                // Reset, but it remains a competing admitted input in this batch.
                let (_, edit, edge) = paint(&mut textures, &mut fence, &mut draft,
                    large, 0.0, release(), Some(DraftEdge::Reset)).unwrap();
                assert_eq!(edge, DraftEdge::None);
                assert_eq!(edit, None);
                assert_eq!(ConfirmationView::from_draft(&draft), original);

                for _ in 0..6 {
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0, vec![], None);
                }
                let edit = if scale == 2.0 {
                    // A complete fast tap is new contact, not an old release.
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0,
                        vec![Event::PointerMoved(pos), touch(pos, true), touch(pos, false)],
                        None).unwrap().1
                } else {
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0, press(), None);
                    paint(&mut textures, &mut fence, &mut draft, large, 0.0,
                        release(), None).unwrap().1
                };
                assert_eq!(edit, Some(action));
                assert_ne!(ConfirmationView::from_draft(&draft), original);
                assert_eq!(draft.initial, view.pair);
            }
        }
    }

    #[test]
    fn w53_recording_hotkey_noop_pad_reset_retires_footer_pointer_contact() {
        use egui::{Event, Modifiers, PointerButton, RawInput};
        let saved_chord: menu_chords::Chord = serde_json::from_value(serde_json::json!({
            "key": "R", "shift": true, "ctrl": true, "alt": false
        })).unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let contact = |pos, pressed| vec![Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed,
                modifiers: Modifiers::NONE }];
        for which in [Which::Manual, Which::Recent] {
            for reset_on_down in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut saved = menu_chords::MenuChords::default();
                saved.set(which, Some(saved_chord.clone()));
                let mut draft = Draft::new(synthetic_draft().scope, which, saved.clone(), 0);
                // The user has deliberately previewed Unbind, but not saved it.
                // Y Reset now leaves this same candidate because recording defaults are unbound.
                draft.update(None);
                let shown = ConfirmationView::from_draft(&draft);
                let replacement = shown.pair.clone().unwrap();
                assert_ne!(replacement, saved);
                assert!(replacement.get(which).is_none());
                let view = MenuChordView { pair: saved.clone(), pending: false, failed: false };
                let mut fence = ConfirmationFence::default();
                let paint = |textures: &mut FrameTextures, fence: &mut ConfirmationFence,
                    draft: &mut Draft, events, pad: Option<DraftEdge>| {
                    let mut seen = None;
                    let mut out = ctx.run_ui(RawInput {
                        screen_rect: Some(screen), events, ..Default::default()
                    }, |ui| {
                        let ctx = ui.ctx();
                        if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
                        if let Some(pad) = pad {
                            menu_chords::store_draft(ctx, Some(draft.clone()));
                            menu_chords::queue_draft_pad(ctx, pad);
                            if let Some(queued) = menu_chords::draft(ctx) { *draft = queued; }
                        }
                        let frame = ctx.cumulative_frame_nr();
                        let competing = draft.current_pad_edge(frame, None).is_some();
                        let (keys, edge, waiting, _) = capture_edge(ctx, draft);
                        let pointer = ctx.input(|i| i.pointer.primary_down()
                            || i.pointer.primary_pressed() || i.pointer.primary_released());
                        let shown = ConfirmationView::from_draft(draft);
                        let semantic = fence.observe_capture(frame, shown.clone(), pointer,
                            keys, competing);
                        let panel = paint_capture_review(ctx, 1.0, 0.0, draft, &view, &shown,
                            true, waiting, semantic, keys, edge, competing, fence.review.shown.is_none());
                        let review = review_admission(&mut fence.review, ctx, &panel, pointer,
                            edge, keys, waiting);
                        if ctx.will_discard() { return; }
                        let proposal = shown.confirmed(draft, semantic && review, false,
                            confirm_intent(edge, panel.inner.confirm, keys, pointer));
                        seen = Some((panel.inner.geometry, edge, competing, proposal));
                    });
                    textures.finish(&mut out);
                    seen.expect("committed capture frame")
                };
                let mut geometry = None;
                for _ in 0..6 {
                    let (painted, _, _, proposal) =
                        paint(&mut textures, &mut fence, &mut draft, vec![], None);
                    assert!(proposal.is_none());
                    geometry = Some(painted);
                }
                let geometry = geometry.unwrap();
                assert!(geometry.full());
                let pos = geometry.confirm.center();
                let (_, down, down_pad, down_proposal) = paint(&mut textures, &mut fence,
                    &mut draft, contact(pos, true), reset_on_down.then_some(DraftEdge::Reset));
                assert_eq!((down, down_pad), (DraftEdge::None, reset_on_down));
                assert!(down_proposal.is_none());
                let (painted, up, up_pad, up_proposal) = paint(&mut textures, &mut fence,
                    &mut draft, contact(pos, false), (!reset_on_down).then_some(DraftEdge::Reset));
                assert_eq!((up, up_pad), (DraftEdge::None, !reset_on_down));
                assert_eq!(painted, geometry, "the regression is not a geometry change");
                assert!(up_proposal.is_none(), "a pointer sharing Y cannot save Unbind");
                assert_eq!(ConfirmationView::from_draft(&draft), shown);
                assert_eq!(draft.initial, saved);

                // The retired contact must not suppress the next independent input.
                assert!(paint(&mut textures, &mut fence, &mut draft, vec![], None).3.is_none());
                let next = if reset_on_down {
                    assert!(paint(&mut textures, &mut fence, &mut draft, contact(pos, true),
                        None).3.is_none());
                    paint(&mut textures, &mut fence, &mut draft, contact(pos, false), None).3
                } else {
                    paint(&mut textures, &mut fence, &mut draft, vec![], Some(DraftEdge::Confirm)).3
                };
                assert_eq!(next, Some(replacement));
                assert_eq!(view.pair, saved, "proposals never write real preferences here");
            }
        }
    }

    #[test]
    fn m46l_fractional_scale_confirms_a_fully_reviewed_shortcut() {
        use egui::{Context, Event, Key, Modifiers, RawInput};

        let key = |key, pressed, modifiers| Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        for ppp in [1.0, 1.25, 1.5, 2.0] {
            let ctx = Context::default();
            ctx.set_pixels_per_point(ppp);
            let initial = menu_chords::MenuChords::default();
            let mut draft = Draft::new(synthetic_draft().scope, Which::Guide, initial.clone(), 0);
            let view = MenuChordView { pair: initial.clone(), pending: false, failed: false };
            let mut fence = ConfirmationFence::default();
            let mut observed = None;
            let mut accepted = None;
            for events in [
                vec![],
                vec![Event::ModifiersChanged(Modifiers::SHIFT), key(Key::K, true, Modifiers::SHIFT)],
                vec![Event::ModifiersChanged(Modifiers::NONE), key(Key::K, false, Modifiers::NONE)],
                vec![],
                vec![key(Key::Enter, true, Modifiers::NONE)],
            ] {
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 || ctx.will_discard() {
                        return;
                    }
                    let (keys, edge, waiting, _) = capture_edge(ctx, &mut draft);
                    let shown = ConfirmationView::from_draft(&draft);
                    let stable = fence.observe_capture(
                        ctx.cumulative_frame_nr(), shown.clone(), false, keys, false,
                    );
                    let panel = paint_capture_review(
                        ctx, 1.42, 0.0, &draft, &view, &shown, true, waiting, stable,
                        keys, edge, false, fence.review.shown.is_none(),
                    );
                    let visible = review_admission(
                        &mut fence.review, ctx, &panel, false, edge, keys, waiting,
                    );
                    if edge == DraftEdge::Confirm {
                        observed = Some(panel.inner.geometry);
                    }
                    if let Some(pair) = shown.confirmed(
                        &draft, stable && visible, false,
                        confirm_intent(edge, panel.inner.confirm, keys, false),
                    ) {
                        assert!(accepted.replace(pair).is_none());
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            let geometry = observed.expect("fresh Enter reaches the modal");
            assert_eq!(geometry.pixels_per_point, ppp);
            assert!(geometry.full(), "fractional layout clipped the candidate at {ppp}: {geometry:?}");
            let saved = accepted.expect("reviewed shortcut can be confirmed");
            assert_eq!(saved.get(Which::Guide).unwrap().label(), "Shift+K");
            assert_eq!(saved.get(Which::Quick), initial.get(Which::Quick));
        }
    }


    #[test]
    fn w53_hotkey_capture_requires_visible_candidate_and_confirm_after_reflow() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = Draft::new(synthetic_draft().scope, Which::Guide,
            menu_chords::MenuChords::default(), 0);
        draft.update(None);
        let view = MenuChordView { pair: draft.initial.clone(), pending: false, failed: false };
        let mut fence = ConfirmationFence::default();
        let large = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0, 720.0));
        let short = Rect::from_min_size(pos2(0.0,0.0),vec2(700.0, 210.0));
        let enter = |pressed| egui::Event::Key { key:egui::Key::Enter, physical_key:None,
            pressed, repeat:false, modifiers:egui::Modifiers::NONE };
        let test_frame = |textures: &mut FrameTextures, draft: &mut Draft,
            fence: &mut ConfirmationFence, screen, stick, events:Vec<egui::Event>,
            pad:Option<DraftEdge>| {
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect:Some(screen), events, ..Default::default()
            }, |ui| {
                let ctx=ui.ctx();
                if ctx.current_pass_index()!=0 || ctx.will_discard(){return;}
                if let Some(edge)=pad {
                    menu_chords::store_draft(ctx,Some(draft.clone()));
                    menu_chords::queue_draft_pad(ctx,edge);
                    *draft=menu_chords::draft(ctx).unwrap();
                }
                let (keys,edge,waiting,_)=capture_edge(ctx,draft);
                if edge==DraftEdge::Cancel {
                    seen=Some((None,false,true));
                    return;
                }
                let shown=ConfirmationView::from_draft(draft);
                let pointer=ctx.input(|i| i.pointer.primary_down()
                    || i.pointer.primary_pressed() || i.pointer.primary_released());
                let admitted=fence.observe_input(ctx.cumulative_frame_nr(), shown.clone(),
                    pointer, keys==CaptureKeys::Competing);
                let panel=paint_capture_review(ctx,1.5,stick,draft,&view,&shown,true,waiting,
                    admitted,keys,edge,false,fence.review.shown.is_none());
                let review=review_admission(&mut fence.review,ctx,&panel,pointer,edge,keys,waiting);
                if ctx.will_discard(){return;}
                let painted=&panel.inner;
                let edit = fence.edit.intent(ctx, &panel,
                    admitted && !waiting && keys == CaptureKeys::Quiet && edge == DraftEdge::None);
                if let Some(edit) = edit { edit.apply(draft); fence.edited(pointer); }
                let accepted=shown.confirmed(draft,admitted && review,edit.is_some(),
                    confirm_intent(edge,painted.confirm,keys,pointer)).is_some();
                let cancelled=painted.cancel || panel.should_close();
                seen=Some((Some(painted.geometry),accepted,cancelled));
            });
            textures.finish(&mut out);
            seen.unwrap_or((None,false,false))
        };
        // Actual complete layout: fresh Enter accepts once after quiet review.
        for _ in 0..5 { assert!(!test_frame(&mut textures,&mut draft,&mut fence,
            large,0.0,vec![],None).1); }
        let (geometry,accepted,cancelled)=test_frame(&mut textures,&mut draft,&mut fence,
            large,0.0,vec![enter(true)],None);
        let geometry=geometry.unwrap();
        assert!(geometry.full() && accepted && !cancelled);
        // A touch begun on the old large footer and released after shrink
        // belongs to the old layout, even if the new button is under it.
        let touch=|pos,pressed| egui::Event::PointerButton { pos, button:egui::PointerButton::Primary,
            pressed, modifiers:egui::Modifiers::NONE };
        let old=geometry.confirm.center();
        let _=test_frame(&mut textures,&mut draft,&mut fence,large,0.0,
            vec![enter(false), egui::Event::PointerMoved(old),touch(old,true)],None);
        let (geometry,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![egui::Event::PointerMoved(old),touch(old,false)],None);
        assert!(!accepted);
        let (mut geometry,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,vec![],None);
        assert!(!accepted);
        assert!(!geometry.unwrap().full());
        // Both independent pad A and Enter cannot commit an unreviewed frame.
        assert!(!test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![],Some(DraftEdge::Confirm)).1);
        assert!(!test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![enter(true)],None).1);
        // Scroll is revealing only, even if combined with pad A. Stop at
        // the first wholly visible candidate + footer, then require quiet
        // stable paint and an independent new edge on the same short view.
        let mut revealed=false;
        for _ in 0..6 {
            let (paint,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
                vec![enter(false)],None);
            assert!(!accepted);
            if let Some(paint)=paint {
                if paint.full(){revealed=true;break;}
            }
        }
        if !revealed {
            for _ in 0..24 {
                let (paint,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,short,12.0,
                    vec![],Some(DraftEdge::Confirm));
                assert!(!accepted);
                if let Some(paint)=paint {
                    if paint.full(){revealed=true;break;}
                }
            }
        }
        assert!(revealed);
        for _ in 0..6 {
            let (paint,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,
                short,0.0,vec![],None);
            if let Some(paint)=paint { geometry=Some(paint); }
            assert!(!accepted);
        }
        assert!(geometry.unwrap().full());
        assert!(test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![],Some(DraftEdge::Confirm)).1);
        // The clipped review still exposes Cancel; explicit Back/Escape only
        // cancel the draft. The real host's exact opener guard is untouched.
        let mut short_geometry=None;
        for _ in 0..4 { let (paint,accepted,_)=test_frame(&mut textures,&mut draft,&mut fence,
            short,0.0,vec![],None); assert!(!accepted); if paint.is_some(){short_geometry=paint;} }
        let g=short_geometry.unwrap();
        assert!(g.footer_clip.contains_rect(g.cancel) && short.contains_rect(g.cancel));
        let pos=g.cancel.center();
        let _=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![egui::Event::PointerMoved(pos),touch(pos,true)],None);
        let (_,accepted,cancelled)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![touch(pos,false)],None);
        assert!(!accepted && cancelled);
        let (_,accepted,cancelled)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![],Some(DraftEdge::Cancel));
        assert!(!accepted && cancelled);
        let (_,accepted,cancelled)=test_frame(&mut textures,&mut draft,&mut fence,short,0.0,
            vec![egui::Event::Key { key:egui::Key::Escape, physical_key:None, pressed:true,
                repeat:false, modifiers:egui::Modifiers::NONE }],None);
        assert!(!accepted && cancelled);
        assert!(owns_capture(&draft,Some(draft.scope),Some(opener_id(Which::Guide))));
        assert!(!owns_capture(&draft,Some(draft.scope),Some(opener_id(Which::Quick))));
        assert_eq!(draft.initial,view.pair); // no real preference write in harness
    }

    #[test]
    fn w52_hotkey_confirmation_retires_held_pointer_and_new_visit() {
        let mut draft = synthetic_draft();
        let mut fence = ConfirmationFence::default();
        let at_default = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(7, at_default.clone(), false));
        assert!(!fence.observe(7, at_default.clone(), false)); // same paint pass
        assert!(fence.observe(8, at_default, true));
        draft.update(None);
        let changed = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(9, changed.clone(), true)); // captured key with held pointer
        assert!(!fence.observe(10, changed.clone(), true)); // stale release cannot confirm
        assert!(fence.observe(11, changed.clone(), false));
        assert!(fence.observe(12, changed.clone(), true)); // new press
        assert!(fence.observe(13, changed.clone(), true)); // new release
        fence.edited(true); // reset/unbind button won this batch
        assert!(!fence.observe(14, changed.clone(), true));
        assert!(fence.observe(15, changed, false));
        draft.scope.visit += 1;
        let replacement = ConfirmationView::from_draft(&draft);
        assert!(!fence.observe(16, replacement.clone(), false));
        assert!(fence.observe(17, replacement.clone(), false));
        assert!(!fence.observe(19, replacement, false)); // the modal wasn't presented in between
    }

    #[test]
    fn w50_hotkey_card_preserves_separate_positive_label_and_button_at_scales() {
        for factor in [1.0,1.25,1.5] {
            for width in [1007.0/factor,420.0/factor] {
                let card=Rect::from_min_size(pos2(0.0,0.0),vec2(width,64.0*factor));
                let (label,button)=card_geometry(card,factor).unwrap();
                assert!(card.contains_rect(label)&&card.contains_rect(button));
                assert!(label.right()<=button.left() && button.height()>0.0);
            }
        }
        assert_eq!(value(menu_chords::MenuChords::default().get(Which::Guide)),"Shift+Tab");
        assert_eq!(value(menu_chords::MenuChords::default().get(Which::Quick)),"Shift+Ctrl+Tab");
    }

    #[test]
    fn m27a_recording_system_conflicts_unbind_and_b_cancel_restore_opener() {
        let scope = synthetic_draft().scope;
        let base = menu_chords::MenuChords::default();
        let mut draft = Draft::new(scope, Which::Manual, base.clone(), 10);
        assert_eq!(value(draft.value.as_ref()), t!("Not bound"));
        for (action, needle) in [
            (FixedAction::Screenshot, t!("Screenshot")),
            (FixedAction::ExitBigPicture, t!("Exit Big Picture")),
            (FixedAction::InGameOverlay, t!("In-Game")),
        ] {
            draft.reserved = Some(action);
            draft.conflict = true;
            assert_eq!(conflict_target(&draft), Some(ConflictTarget::Fixed(action)));
            let caption = conflict_caption(conflict_target(&draft).unwrap());
            assert!(caption.contains(t!("Shortcut already in use")) && caption.contains(needle));
            assert!(ConfirmationView::from_draft(&draft).confirmed(&draft, true, false, true).is_none());
        }
        // Unbinding clears conflict/value and leaves the sibling slot intact.
        draft.update(None);
        assert_eq!(conflict_target(&draft), None);
        assert_eq!(ConfirmationView::from_draft(&draft).confirmed(&draft, true, false, true), Some(base));
        // Only the exact recording opener row reclaims focus on Unbind/B close.
        assert!(owns_capture(&draft, Some(scope), Some(opener_id(Which::Manual))));
        assert!(!owns_capture(&draft, Some(scope), Some(opener_id(Which::Recent))));
        assert!(!owns_capture(&draft, Some(scope), Some(opener_id(Which::Guide))));
    }

    #[test]
    fn m27a_recording_repeat_and_waiting_release_block_premature_confirm_or_pad_edit() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let shift_ctrl = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let key = |k, repeat| Event::Key {
            key: k, physical_key: None, pressed: true, repeat, modifiers: shift_ctrl,
        };
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = Draft::new(synthetic_draft().scope, Which::Manual,
            menu_chords::MenuChords::default(), 0);
        // 1. Waiting for inherited modifier release blocks pad step/reset/confirm,
        //    while pad B Cancel still cancels cleanly.
        let mut out = ctx.run_ui(RawInput { events: vec![Event::ModifiersChanged(shift_ctrl)], ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            draft.frame = ctx.cumulative_frame_nr();
            menu_chords::set_waiting_release(ctx, Some(&draft));
            menu_chords::store_draft(ctx, Some(draft.clone()));
        });
        textures.finish(&mut out);
        for pad_edge in [DraftEdge::Next, DraftEdge::Previous, DraftEdge::Reset, DraftEdge::Confirm] {
            let mut out = ctx.run_ui(RawInput { events: vec![key(Key::R, true)], ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                menu_chords::queue_draft_pad(ctx, pad_edge);
                let mut active = menu_chords::draft(ctx).unwrap();
                assert_eq!(capture_edge(ctx, &mut active),
                    (CaptureKeys::Competing, DraftEdge::None, true, false));
                assert!(active.value.is_none());
                menu_chords::store_draft(ctx, Some(active));
            });
            textures.finish(&mut out);
        }
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            menu_chords::queue_draft_pad(ctx, DraftEdge::Cancel);
            let mut active = menu_chords::draft(ctx).unwrap();
            assert_eq!(capture_edge(ctx, &mut active),
                (CaptureKeys::Competing, DraftEdge::Cancel, true, false));
            assert!(active.value.is_none());
        });
        textures.finish(&mut out);

        // 2. Auto-repeating a newly captured recording key keeps ConfirmationFence
        //    blocked until a quiet unmodified frame arrives.
        let mut fence = ConfirmationFence::default();
        let mut rec = Draft::new(synthetic_draft().scope, Which::Manual,
            menu_chords::MenuChords::default(), 5);
        let chord: menu_chords::Chord = serde_json::from_value(serde_json::json!({
            "key": "R", "shift": true, "ctrl": true, "alt": false
        })).unwrap();
        rec.update(Some(chord));
        let shown = ConfirmationView::from_draft(&rec);
        assert!(!fence.observe_input(6, shown.clone(), false, true)); // fresh capture
        assert!(!fence.observe_input(7, shown.clone(), false, true)); // held repeat tick
        assert!(!fence.observe_input(8, shown.clone(), true, true));  // pointer during repeat
        assert!(!fence.observe_input(9, shown.clone(), true, false)); // retired pointer release
        assert!(fence.observe_input(10, shown.clone(), false, false)); // quiet unmodified frame
        assert!(shown.confirmed(&rec, true, false,
            confirm_intent(DraftEdge::Confirm, false, CaptureKeys::Enter, false)).is_some());
    }

    #[test]
    fn m27a_pad_disconnect_cancels_capture_and_reconnect_fences_confirmation() {
        let draft = Draft::new(synthetic_draft().scope, Which::Recent,
            menu_chords::MenuChords::default(), 12);
        let release = CaptureRelease::from(&draft);
        let mut session = None;
        assert_eq!(observe_pad_session(&mut session, release, 1), PadDeviceTransition::Unchanged);
        assert_eq!(observe_pad_session(&mut session, release, 1), PadDeviceTransition::Unchanged);
        // Dropping from 1 -> 0 or 2 -> 1 signals disconnect to cancel cleanly.
        assert_eq!(observe_pad_session(&mut session, release, 0), PadDeviceTransition::Disconnected);
        assert_eq!(observe_pad_session(&mut session, release, 2), PadDeviceTransition::Reconnected);
        assert_eq!(observe_pad_session(&mut session, release, 1), PadDeviceTransition::Disconnected);
        // A new capture session resets its own device count baseline.
        let next = CaptureRelease { opened: release.opened + 1, ..release };
        assert_eq!(observe_pad_session(&mut session, next, 0), PadDeviceTransition::Unchanged);
        assert_eq!(observe_pad_session(&mut session, next, 1), PadDeviceTransition::Reconnected);
    }

    #[test]
    fn m28c_recording_property_hotkey_row_tracks_mode_and_committed_bindings() {
        use crate::bigpicture::system::recording::RecordingMode;
        let chord = |key: &str| -> menu_chords::Chord {
            serde_json::from_value(serde_json::json!({
                "key": key, "shift": true, "ctrl": true, "alt": false
            })).unwrap()
        };
        let default_view = MenuChordView {
            pair: menu_chords::MenuChords::default(),
            pending: false,
            failed: false,
        };
        assert!(recording_property_hotkey_row(&default_view, RecordingMode::Off).is_none());
        let (label, manual_default) = recording_property_hotkey_row(&default_view, RecordingMode::Manual).unwrap();
        assert_eq!(label, t!("Hotkeys"));
        assert!(manual_default.contains(t!("Not bound")));
        let (_, bg_default) = recording_property_hotkey_row(&default_view, RecordingMode::Background).unwrap();
        assert!(bg_default.contains(t!("Not bound")) && bg_default.contains("Guide + Select"));
        assert_eq!(recording_recent_shortcut_label(&default_view), None);

        let mut custom_pair = default_view.pair.clone();
        custom_pair.set(Which::Manual, Some(chord("R")));
        custom_pair.set(Which::Recent, Some(chord("K")));
        let custom_view = MenuChordView { pair: custom_pair, pending: false, failed: false };
        assert!(recording_property_hotkey_row(&custom_view, RecordingMode::Off).is_none());
        let (_, manual_custom) = recording_property_hotkey_row(&custom_view, RecordingMode::Manual).unwrap();
        assert!(manual_custom.contains(&chord("R").label()));
        let (_, bg_custom) = recording_property_hotkey_row(&custom_view, RecordingMode::Background).unwrap();
        assert!(bg_custom.contains(&chord("K").label()) && bg_custom.contains("Guide + Select"));
        assert_eq!(recording_recent_shortcut_label(&custom_view), Some(chord("K").label()));

        let pending = MenuChordView { pending: true, ..custom_view.clone() };
        assert_eq!(recording_recent_shortcut_label(&pending), None);
        assert!(recording_property_hotkey_row(&pending, RecordingMode::Background)
            .unwrap().1.contains(t!("Pending")));
        // Prefs rolls a failed write back to this committed pair. Its value
        // remains the live key, without hiding the edit failure on the card.
        let failed = MenuChordView { failed: true, ..custom_view };
        assert_eq!(recording_recent_shortcut_label(&failed), Some(chord("K").label()));
        assert!(recording_property_hotkey_row(&failed, RecordingMode::Background)
            .unwrap().1.contains(t!("Failed")));
        assert!(recording_property_hotkey_row(&failed, RecordingMode::Off).is_none());
        let retrying = MenuChordView { pending: true, ..failed.clone() };
        assert_eq!(recording_recent_shortcut_label(&retrying), None);
        let mut committed = failed.pair.clone();
        committed.set(Which::Recent, Some(chord("L")));
        let replaced = MenuChordView { pair: committed, pending: false, failed: false };
        assert_eq!(recording_recent_shortcut_label(&replaced), Some(chord("L").label()));
        let mut unsupported = replaced;
        unsupported.pair.set(Which::Recent, Some(serde_json::from_value(serde_json::json!({
            "key": "L", "shift": false, "ctrl": true, "alt": false
        })).unwrap()));
        assert_eq!(recording_recent_shortcut_label(&unsupported), None);
    }

    #[test]
    fn w53_external_screenshot_during_waiting_release_consumes_without_mutating_draft() {
        use egui::{Context, Event, Modifiers, RawInput, ViewportId};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = synthetic_draft();
        let mut out = ctx.run_ui(RawInput {
            events: vec![Event::ModifiersChanged(Modifiers::SHIFT)],
            ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            draft.frame = ctx.cumulative_frame_nr();
            menu_chords::set_waiting_release(ctx, Some(&draft));
            menu_chords::store_draft(ctx, Some(draft.clone()));
        });
        textures.finish(&mut out);
        let initial = draft.value.clone();

        // While waiting_release is active, overlay.rs calls capture_external_screenshot
        // before hotkeys::show_capture. It must consume/revoke the screenshot without
        // polluting draft.reserved/conflict before waiting_snapshot clones it.
        let mut out = ctx.run_ui(RawInput {
            events: vec![Event::ModifiersChanged(Modifiers::SHIFT)],
            ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert!(menu_chords::capture_external_screenshot(ctx));
            let mut active = menu_chords::draft(ctx).unwrap();
            assert_eq!(active.reserved, None);
            assert!(!active.conflict && !active.invalid);
            assert_eq!(active.value, initial);
            assert_eq!(capture_edge(ctx, &mut active),
                (CaptureKeys::Competing, DraftEdge::None, true, false));
            assert_eq!(active.reserved, None);
            assert!(!active.conflict && active.value == initial);
            menu_chords::store_draft(ctx, Some(active));
        });
        textures.finish(&mut out);

        // Release modifiers and pass a quiet frame to clear waiting_release:
        // no conflict lingers from the earlier Sway F12.
        let mut out = ctx.run_ui(RawInput {
            events: vec![Event::ModifiersChanged(Modifiers::NONE)],
            ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            let mut active = menu_chords::draft(ctx).unwrap();
            assert_eq!(capture_edge(ctx, &mut active),
                (CaptureKeys::Competing, DraftEdge::None, true, true));
            menu_chords::set_waiting_release(ctx, None);
            assert_eq!(active.reserved, None);
            assert!(!active.conflict && active.replacement() == Some(active.initial.clone()));
            menu_chords::store_draft(ctx, Some(active));
        });
        textures.finish(&mut out);

        // Unfocused ROOT and focus-loss batches still consume the external
        // screenshot without mutating the draft.
        for raw in [
            RawInput { focused: false, ..Default::default() },
            RawInput {
                events: vec![Event::WindowFocused(false), Event::WindowFocused(true)],
                focused: true,
                ..Default::default()
            },
        ] {
            let mut out = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                assert!(menu_chords::capture_external_screenshot(ctx));
                let active = menu_chords::draft(ctx).unwrap();
                assert_eq!(active.reserved, None);
                assert!(!active.conflict && active.value == initial);
            });
            textures.finish(&mut out);
        }

        // Non-ROOT viewport with a fenced draft also consumes without mutating.
        let secondary = ViewportId::from_hash_of("w53-external-shot-secondary");
        let mut sec_raw = RawInput { viewport_id: secondary, ..Default::default() };
        // Use a focused child so that only the viewport rule, not focus loss,
        // prevents an external screenshot from changing its draft.
        sec_raw.viewports.insert(secondary, egui::ViewportInfo {
            parent: Some(ViewportId::ROOT),
            focused: Some(true),
            ..Default::default()
        });
        sec_raw.viewports.entry(ViewportId::ROOT).or_default().focused = Some(false);
        let mut child_result = None;
        let mut out = ctx.run_ui(sec_raw, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            let mut other = draft.clone();
            other.scope.viewport = secondary;
            menu_chords::store_draft(ctx, Some(other));
            let consumed = menu_chords::capture_external_screenshot(ctx);
            child_result = Some((ctx.viewport_id(), ctx.input(|i| i.viewport().focused),
                consumed, menu_chords::draft(ctx)));
            menu_chords::store_draft(ctx, None);
        });
        textures.finish(&mut out);
        let (id, focused, consumed, active) = child_result.expect("secondary viewport frame");
        assert_eq!((id, focused, consumed), (secondary, Some(true), true));
        let active = active.expect("child draft retained");
        assert_eq!(active.scope.viewport, secondary);
        assert_eq!(active.reserved, None);
        assert!(!active.conflict && !active.invalid);
        assert_eq!(active.value, initial);

        // Once ROOT is focused and waiting_release has cleared, external F12
        // records the explanatory Screenshot reservation conflict as before.
        let mut root_result = None;
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            let before = menu_chords::draft(ctx);
            let consumed = menu_chords::capture_external_screenshot(ctx);
            root_result = Some((before, consumed, menu_chords::draft(ctx)));
        });
        textures.finish(&mut out);
        let (before, consumed, active) = root_result.expect("root frame after child closed");
        let before = before.expect("root draft retained");
        assert_eq!(before.scope, draft.scope);
        assert_eq!(before.value, initial);
        assert!(before.reserved.is_none() && !before.conflict && !before.invalid);
        assert!(consumed);
        let active = active.expect("root draft after fresh F12");
        assert_eq!(active.reserved, Some(FixedAction::Screenshot));
        assert!(active.conflict && !active.invalid && active.replacement().is_none());
    }

    #[test]
    fn w53_menu_hotkey_overlap_and_repeat_batch_retires_candidate_but_keeps_escape_cancel() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let key = |k, modifiers, repeat| Event::Key {
            key: k, physical_key: None, pressed: true, repeat, modifiers,
        };
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(RawInput::default(), |_| {});
        textures.finish(&mut out);

        for which in [Which::Guide, Which::Quick] {
            for events in [
                vec![key(Key::K, Modifiers::SHIFT, true), key(Key::J, Modifiers::SHIFT, false)],
                vec![key(Key::Escape, Modifiers::NONE, true), key(Key::J, Modifiers::SHIFT, false)],
                vec![key(Key::F12, Modifiers::NONE, false), key(Key::J, Modifiers::SHIFT, false)],
            ] {
                let mut d = Draft::new(synthetic_draft().scope, which, menu_chords::MenuChords::default(), 0);
                let old = d.value.clone();
                let mut out = ctx.run_ui(RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    ctx.input_mut(|i| i.events.extend(events.clone()));
                    let (keys, edge, waiting, clear) = capture_edge(ctx, &mut d);
                    assert_eq!((keys, edge, waiting, clear),
                        (CaptureKeys::Competing, DraftEdge::None, false, false));
                    assert_eq!(d.value, old);
                    assert!(d.invalid && !d.conflict && d.reserved.is_none());
                    assert!(d.replacement().is_none());
                    assert!(ConfirmationView::from_draft(&d).confirmed(&d, true, false, true).is_none());
                });
                textures.finish(&mut out);

                // A subsequent single fresh chord clears invalid and becomes confirmable.
                let mut out = ctx.run_ui(RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    ctx.input_mut(|i| i.events.push(key(Key::J, Modifiers::SHIFT, false)));
                    let (_, edge, _, _) = capture_edge(ctx, &mut d);
                    assert_eq!(edge, DraftEdge::None);
                    assert!(!d.invalid && !d.conflict && d.reserved.is_none());
                    assert_eq!(d.replacement().unwrap().get(which).map(menu_chords::Chord::label).as_deref(),
                        Some("Shift+J"));
                });
                textures.finish(&mut out);
            }

            // Fresh bare Escape still cancels even when overlapping another key or repeat.
            for cancel_events in [
                vec![key(Key::Escape, Modifiers::NONE, false), key(Key::J, Modifiers::SHIFT, false)],
                vec![key(Key::K, Modifiers::SHIFT, true), key(Key::Escape, Modifiers::NONE, false)],
            ] {
                let mut d = Draft::new(synthetic_draft().scope, which, menu_chords::MenuChords::default(), 0);
                let initial = d.initial.clone();
                let mut out = ctx.run_ui(RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    ctx.input_mut(|i| i.events.extend(cancel_events.clone()));
                    let (_, edge, _, _) = capture_edge(ctx, &mut d);
                    assert_eq!(edge, DraftEdge::Cancel);
                    assert_eq!(d.initial, initial);
                });
                textures.finish(&mut out);
            }
        }
    }



    #[test]
    fn m51h_recording_confirm_requires_released_base_key_between_repeat_ticks() {
        use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, Sense, pos2, vec2};
        let chord_mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let edge = |key, pressed, modifiers| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        };
        for which in [Which::Manual, Which::Recent] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let defaults = menu_chords::MenuChords::default();
            let mut draft = Draft::new(synthetic_draft().scope, which, defaults.clone(), 0);
            let mut fence = KeyboardConfirmFence::default();
            let target = Rect::from_min_size(pos2(20.0, 20.0), vec2(180.0, 55.0));
            let at = target.center();
            let contact = |pressed| Event::PointerButton {
                button: PointerButton::Primary, pressed, pos: at, modifiers: Modifiers::NONE,
            };
            let mut run = |draft: &mut Draft, events, pad| {
                let mut observed = None;
                let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    menu_chords::store_draft(ctx, Some(draft.clone()));
                    if let Some(pad) = pad { menu_chords::queue_draft_pad(ctx, pad); }
                    *draft = menu_chords::draft(ctx).unwrap();
                    let (keys, edge, _, _) = capture_edge(ctx, draft);
                    let pointer = ctx.input(|i| i.pointer.primary_down()
                        || i.pointer.primary_pressed() || i.pointer.primary_released());
                    let clicked = ui.interact(target, Id::unique("m51h-confirm-fixture"), Sense::click()).clicked();
                    let confirmed = ConfirmationView::from_draft(draft).confirmed(
                        draft, fence.observe(ctx, keys, pointer), false,
                        confirm_intent(edge, clicked, keys, pointer));
                    observed = Some((edge, clicked, confirmed));
                });
                textures.finish(&mut out);
                observed.unwrap()
            };
            assert!(run(&mut draft, vec![], None).2.is_none());
            run(&mut draft, vec![Event::ModifiersChanged(chord_mods), edge(Key::R, true, chord_mods)], None);
            assert_eq!(draft.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('r'));
            let intended = draft.replacement().unwrap();
            run(&mut draft, vec![Event::ModifiersChanged(Modifiers::NONE)], None);
            run(&mut draft, vec![], None);
            // A held R with modifiers up emits no repeat or fresh event.
            // The lower reducer may report a new pad A; it is not consent.
            let (proposal, _, confirmed) = run(&mut draft, vec![], Some(DraftEdge::Confirm));
            assert_eq!(proposal, DraftEdge::Confirm);
            assert!(confirmed.is_none());
            assert_eq!(draft.replacement(), Some(intended.clone()));

            // A pointer begun while R was down cannot confirm on the later
            // up even if the keyboard is by then neutral. Fresh tap succeeds.
            run(&mut draft, vec![Event::PointerMoved(at), contact(true)], None);
            run(&mut draft, vec![edge(Key::R, false, Modifiers::NONE)], None);
            let (_, clicked, confirmed) = run(&mut draft, vec![contact(false)], None);
            assert!(clicked && confirmed.is_none());
            run(&mut draft, vec![contact(true)], None);
            let (_, clicked, confirmed) = run(&mut draft, vec![contact(false)], None);
            assert!(clicked && confirmed == Some(intended.clone()));

            // Back while the keyboard is still held is still Cancel only.
            run(&mut draft, vec![Event::ModifiersChanged(chord_mods), edge(Key::K, true, chord_mods)], None);
            run(&mut draft, vec![Event::ModifiersChanged(Modifiers::NONE)], None);
            assert_eq!(run(&mut draft, vec![], Some(DraftEdge::Cancel)).0, DraftEdge::Cancel);
            assert_eq!(draft.initial, defaults); // never a real config write
        }
    }

    #[test]
    fn m51h_real_recording_modal_requires_key_level_for_confirm_only() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,800.0));
        let mut textures = FrameTextures::default();
        let mods = Modifiers { shift:true,ctrl:true,command:true,..Modifiers::NONE };
        let key = |key, pressed, modifiers| Event::Key {
            key, physical_key:Some(key), pressed, repeat:false, modifiers,
        };
        let initial = menu_chords::MenuChords::default();
        let mut draft = Draft::new(synthetic_draft().scope, Which::Recent, initial.clone(), 0);
        let view = MenuChordView { pair:initial.clone(),pending:false,failed:false };
        let mut fence = ConfirmationFence::default();
        let mut run = |events, pad| {
            let mut observed = None;
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                let ctx=ui.ctx();
                if ctx.current_pass_index()!=0 || ctx.will_discard(){return;}
                menu_chords::store_draft(ctx,Some(draft.clone()));
                if let Some(pad)=pad {menu_chords::queue_draft_pad(ctx,pad);}
                draft=menu_chords::draft(ctx).unwrap();
                let competing=draft.current_pad_edge(ctx.cumulative_frame_nr(),None).is_some();
                let (keys,edge,waiting,_)=capture_edge(ctx,&mut draft);
                let shown=ConfirmationView::from_draft(&draft);
                let pointer=ctx.input(|i|i.pointer.primary_down()||i.pointer.primary_pressed()||i.pointer.primary_released());
                let semantic=fence.observe_capture(ctx.cumulative_frame_nr(),shown.clone(),pointer,keys,competing);
                let panel=paint_capture_review(ctx,1.0,0.0,&draft,&view,&shown,true,waiting,semantic,
                    keys,edge,competing,fence.review.shown.is_none());
                let review=review_admission(&mut fence.review,ctx,&panel,pointer,edge,keys,waiting);
                let stable=semantic&&review&&fence.keyboard_confirm.observe(ctx,keys,pointer);
                if ctx.will_discard(){return;}
                let proposal=shown.confirmed(&draft,stable,false,
                    confirm_intent(edge,panel.inner.confirm,keys,pointer));
                observed=Some((panel.inner.geometry,edge,proposal));
            });
            textures.finish(&mut out);
            observed.unwrap()
        };
        run(vec![],None);
        run(vec![Event::ModifiersChanged(mods),key(Key::R,true,mods)],None);
        run(vec![Event::ModifiersChanged(Modifiers::NONE)],None);
        for _ in 0..5 {assert!(run(vec![],None).2.is_none());}
        let (geometry,edge,proposal)=run(vec![],Some(DraftEdge::Confirm));
        assert!(geometry.full());
        assert_eq!(edge,DraftEdge::Confirm);
        assert!(proposal.is_none());
        // Releasing R and receiving an independent Enter on a later paint
        // must preserve the exact requested recording binding.
        run(vec![key(Key::R,false,Modifiers::NONE)],None);
        run(vec![],None);
        let (_,edge,proposal)=run(vec![key(Key::Enter,true,Modifiers::NONE)],None);
        assert_eq!(edge,DraftEdge::Confirm);
        let proposed=proposal.expect("fresh Enter after full review");
        assert_eq!(proposed.get(Which::Recent).and_then(menu_chords::Chord::recording_symbol),Some('r'));
        assert_eq!(proposed.get(Which::Manual),None);
        assert_eq!(draft.initial,initial);
    }

    #[test]
    fn m48b_recording_capture_rejects_fresh_key_over_another_held_key() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let key = |key, physical_key, pressed, modifiers| Event::Key {
            key, physical_key: Some(physical_key), pressed, repeat: false, modifiers,
        };
        for (which, second, expected) in [
            (Which::Manual, Key::K, Some('k')),
            (Which::Recent, Key::Enter, None),
        ] {
            // 0: R remains down. 1: release R before the second down.
            // 2: release R after the second down in the same batch.
            for release_order in 0..3 {
                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let mut draft = Draft::new(synthetic_draft().scope, which,
                    menu_chords::MenuChords::default(), 0);
                let mut run = |events, _modifiers, f: &mut dyn FnMut(&Context)| {
                    let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                        if ui.ctx().current_pass_index() == 0 { f(ui.ctx()); }
                    });
                    textures.finish(&mut out);
                };
                run(vec![], Modifiers::NONE, &mut |ctx| draft.frame = ctx.cumulative_frame_nr());
                run(vec![Event::ModifiersChanged(Modifiers::CTRL), Event::ModifiersChanged(mods),
                    key(Key::R, Key::R, true, mods)], mods, &mut |ctx| {
                    assert_eq!(capture_edge(ctx, &mut draft).1, DraftEdge::None);
                    assert_eq!(draft.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('r'));
                });
                let second_mods = if second == Key::Enter { Modifiers::NONE } else { mods };
                run(vec![Event::ModifiersChanged(second_mods)], second_mods, &mut |ctx| {
                    assert!(ctx.input(|i| i.keys_down.contains(&Key::R)));
                });
                let mut events = vec![];
                if release_order == 1 { events.push(key(Key::R, Key::R, false, second_mods)); }
                events.push(key(second, second, true, second_mods));
                if release_order == 2 { events.push(key(Key::R, Key::R, false, second_mods)); }
                run(events, second_mods, &mut |ctx| {
                    assert_eq!(ctx.input(|i| i.keys_down.contains(&Key::R)), release_order == 0);
                    assert!(ctx.input(|i| i.events.iter().any(|event| matches!(event,
                        Event::Key { key, pressed: true, repeat: false, .. } if *key == second))));
                    let presented = ConfirmationView::from_draft(&draft);
                    let (keys, edge, _, _) = capture_edge(ctx, &mut draft);
                    if release_order == 1 {
                        assert_eq!(edge, if second == Key::Enter { DraftEdge::Confirm } else { DraftEdge::None });
                        assert_eq!(draft.value.as_ref().and_then(menu_chords::Chord::recording_symbol),
                            expected.or(Some('r')));
                    } else {
                        assert_eq!((keys, edge), (CaptureKeys::Competing, DraftEdge::None));
                        assert_eq!(draft.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('r'));
                        assert!(draft.invalid && draft.replacement().is_none());
                        assert!(presented.confirmed(&draft, true, false, true).is_none());
                    }
                });
                // Escape owns Cancel even while another key is held. Its
                // own trailing release in a fresh visit is not an input.
                run(vec![key(Key::Escape, Key::Escape, true, Modifiers::NONE)],
                    Modifiers::NONE, &mut |ctx| {
                        assert_eq!(capture_edge(ctx, &mut draft).1, DraftEdge::Cancel);
                        menu_chords::store_draft(ctx, Some(draft.clone()));
                        menu_chords::store_draft(ctx, None);
                    });
                run(vec![key(Key::Escape, Key::Escape, false, Modifiers::NONE),
                    key(second, second, false, Modifiers::NONE),
                    key(Key::R, Key::R, false, Modifiers::NONE)], Modifiers::NONE, &mut |ctx| {
                    draft = Draft::new(draft.scope, which, draft.initial.clone(), ctx.cumulative_frame_nr() - 1);
                    assert_eq!(capture_edge(ctx, &mut draft).1, DraftEdge::None);
                    assert!(draft.value.is_none());
                });
                run(vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::ModifiersChanged(mods),
                    key(Key::K, Key::K, true, mods)], mods, &mut |ctx| {
                    capture_edge(ctx, &mut draft);
                    assert_eq!(draft.replacement().unwrap().get(which)
                        .and_then(menu_chords::Chord::recording_symbol), Some('k'));
                });
            }
        }
    }

    #[test]
    fn m49w_pad_back_retires_partial_recording_chord_across_owner_handoff() {
        use crate::{app::ScreenshotUiScope, test_textures::finish_frame};
        use egui::{Context, Event, Key, Modifiers, RawInput, ViewportId};
        let mods = Modifiers { ctrl: true, shift: true, command: true, ..Modifiers::NONE };
        let key = |key, pressed, modifiers| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        };
        for which in [Which::Manual, Which::Recent] {
            for return_immediately in [false, true] {
                let ctx = Context::default();
                let draw = |events, f: &mut dyn FnMut(&Context)| {
                    let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                        if ui.ctx().current_pass_index() == 0 { f(ui.ctx()); }
                    });
                    finish_frame(&ctx, &mut out);
                };
                let old_owner = ScreenshotUiScope::synthetic(1001, 2, Some(3));
                let new_owner = ScreenshotUiScope::synthetic(1001, 5, Some(6));
                let scope = EditScope { owner: old_owner, visit: 7, opened: 8, viewport: ViewportId::ROOT };
                let defaults = menu_chords::MenuChords::default();
                let mut saved = defaults.clone();
                let mut setup = Draft::new(scope, Which::Manual, defaults.clone(), 0);
                draw(vec![], &mut |ctx| setup.frame = ctx.cumulative_frame_nr());
                draw(vec![Event::ModifiersChanged(mods), key(Key::R, true, mods)], &mut |ctx| {
                    assert_eq!(capture_edge(ctx, &mut setup).1, DraftEdge::None);
                    saved = setup.replacement().unwrap();
                });
                assert_eq!(saved.get(Which::Manual).unwrap().recording_symbol(), Some('r'));
                assert!(saved.get(Which::Recent).is_none());
                draw(vec![key(Key::R, false, mods), Event::ModifiersChanged(Modifiers::NONE)], &mut |ctx| {
                    let active = Draft::new(scope, which, saved.clone(), ctx.cumulative_frame_nr());
                    menu_chords::store_draft(ctx, Some(active));
                });
                draw(vec![Event::ModifiersChanged(mods), key(Key::K, true, mods)], &mut |ctx| {
                    assert!(menu_chords::retain_draft(ctx, Some(scope)));
                    assert!(menu_chords::take_scoped_press(ctx, None).is_none());
                    let mut active = menu_chords::draft(ctx).unwrap();
                    assert_eq!(capture_edge(ctx, &mut active).1, DraftEdge::None);
                    assert_eq!(active.value.as_ref().unwrap().recording_symbol(), Some('k'));
                    menu_chords::store_draft(ctx, Some(active));
                });
                draw(vec![key(Key::K, false, mods), key(Key::R, true, mods)], &mut |ctx| {
                    assert!(menu_chords::take_scoped_press(ctx, None).is_none());
                    menu_chords::queue_draft_pad(ctx, DraftEdge::Cancel);
                    let mut active = menu_chords::draft(ctx).unwrap();
                    assert_eq!(capture_edge(ctx, &mut active).1, DraftEdge::Cancel);
                    assert_eq!(active.value.as_ref().unwrap().recording_symbol(), Some('k'));
                    assert_eq!(active.initial, saved);
                    menu_chords::store_draft(ctx, None); // close_capture's real draft retirement
                    assert!(menu_chords::modal_fenced(ctx) && menu_chords::draft(ctx).is_none());
                });
                if !return_immediately {
                    draw(vec![key(Key::R, true, mods)], &mut |ctx| {
                        assert!(menu_chords::take_scoped_press(ctx, None).is_none());
                    });
                }
                draw(vec![key(Key::R, true, mods)], &mut |ctx| {
                    assert!(menu_chords::take_scoped_press(ctx, Some((new_owner, &saved))).is_none());
                    assert!(ctx.input(|i| !i.events.iter().any(|e| matches!(e,
                        Event::Key { key: Key::R, pressed: true, .. }))));
                });
                // Releasing only the base is not neutral. A fresh configured
                // menu key with the old held modifiers must still be drained.
                draw(vec![key(Key::R, false, mods), key(Key::Tab, true, mods)], &mut |ctx| {
                    assert!(menu_chords::take_scoped_press(ctx, Some((new_owner, &saved))).is_none());
                });
                draw(vec![key(Key::Tab, false, mods), Event::ModifiersChanged(Modifiers::NONE)], &mut |ctx| {
                    assert!(menu_chords::take_scoped_press(ctx, Some((new_owner, &saved))).is_none());
                });
                draw(vec![], &mut |ctx| {
                    assert!(menu_chords::take_scoped_press(ctx, Some((new_owner, &saved))).is_none());
                });
                draw(vec![Event::ModifiersChanged(mods), key(Key::Tab, true, mods)], &mut |ctx| {
                    assert_eq!(menu_chords::take_scoped_press(ctx, Some((new_owner, &saved))),
                        Some(crate::bigpicture::input::Press::QuickAccess));
                });
                assert_eq!(saved.get(Which::Manual).unwrap().recording_symbol(), Some('r'));
                assert!(saved.get(Which::Recent).is_none());
            }
        }
    }

    #[test]
    fn m43m_reset_uses_a_real_quiet_keyboard_before_another_binding() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let key = |key, pressed, modifiers| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        };
        for from_pad in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let mut initial = menu_chords::MenuChords::default();
            initial.set(Which::Recent, Some(serde_json::from_value(serde_json::json!({
                "key": "R", "shift": true, "ctrl": true, "alt": false
            })).unwrap()));
            let mut draft = Draft::new(synthetic_draft().scope, Which::Recent, initial.clone(), 0);
            let mut frame = |mut events: Vec<Event>, modifiers, op: &mut dyn FnMut(&egui::Context)| {
                events.insert(0, Event::ModifiersChanged(modifiers));
                let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                    if ui.ctx().current_pass_index() == 0 { op(ui.ctx()); }
                });
                textures.finish(&mut out);
            };
            // R is held even after releasing the modifier keys. Do not fake
            // a repeat flag: egui builds held/repeat state from these frames.
            frame(vec![key(Key::R, true, mods)], mods, &mut |_| {});
            frame(vec![Event::ModifiersChanged(Modifiers::NONE)], Modifiers::NONE, &mut |ctx| {
                draft.frame = ctx.cumulative_frame_nr() - 1;
                if from_pad {
                    menu_chords::store_draft(ctx, Some(draft.clone()));
                    menu_chords::queue_draft_pad(ctx, DraftEdge::Reset);
                    draft = menu_chords::draft(ctx).unwrap();
                    let pad = draft.current_pad_edge(ctx.cumulative_frame_nr(),
                        crate::bigpicture::input::capture_pad_mark(ctx));
                    let reset = pad_reset_will_apply(ctx, &draft, pad);
                    let (_, edge, _, _) = capture_edge(ctx, &mut draft);
                    assert!(reset && edge == DraftEdge::None);
                    settle_capture_release(ctx, &draft, false, reset);
                } else {
                    DraftEdit::Reset.apply(&mut draft);
                    settle_capture_release(ctx, &draft, false, true);
                }
            });

            let mut quiet_held = None;
            frame(vec![], Modifiers::NONE, &mut |ctx| {
                quiet_held = Some(capture_edge(ctx, &mut draft));
            });
            assert_eq!(quiet_held, Some((CaptureKeys::Competing, DraftEdge::None, true, false)));

            let mut mixed = None;
            frame(vec![key(Key::K, true, mods)], mods, &mut |ctx| {
                mixed = Some(capture_edge(ctx, &mut draft));
            });
            assert_eq!(mixed, Some((CaptureKeys::Competing, DraftEdge::None, true, false)));
            assert!(draft.value.is_none() && !draft.invalid && !draft.conflict);
            assert_eq!(draft.initial, initial);

            let mut released = None;
            frame(vec![key(Key::R, false, Modifiers::NONE),
                key(Key::K, false, Modifiers::NONE)], Modifiers::NONE, &mut |ctx| {
                let r = capture_edge(ctx, &mut draft);
                settle_capture_release(ctx, &draft, r.3, false);
                released = Some(r);
            });
            assert_eq!(released, Some((CaptureKeys::Competing, DraftEdge::None, true, true)));

            frame(vec![key(Key::K, true, mods)], mods, &mut |ctx| {
                capture_edge(ctx, &mut draft);
            });
            assert_eq!(draft.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('k'));
            assert_eq!(draft.initial, initial);
        }
    }


    fn m54i_frame(ctx: &egui::Context, events: Vec<egui::Event>,
        mut check: impl FnMut(&egui::Context)) {
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() == 0 { check(ui.ctx()); }
        });
        crate::test_textures::finish_frame(ctx, &mut out);
    }

    fn m54i_key(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }
    }

    fn m54i_recording_modifiers() -> egui::Modifiers {
        egui::Modifiers { ctrl: true, shift: true, command: true, ..egui::Modifiers::NONE }
    }

    fn m54i_tap(key: egui::Key) -> Vec<egui::Event> {
        use egui::{Event::ModifiersChanged, Modifiers};
        let mods = m54i_recording_modifiers();
        vec![ModifiersChanged(mods), m54i_key(key, true, mods),
            m54i_key(key, false, mods), ModifiersChanged(Modifiers::NONE)]
    }

    #[test]
    fn m54i_same_frame_recording_tap_preserves_live_owner_of_conflict() {
        use egui::{Context, Key};
        let ctx = Context::default();
        let mut manual = Draft::new(synthetic_draft().scope, Which::Manual,
            menu_chords::MenuChords::default(), 0);
        m54i_frame(&ctx, vec![], |ctx| manual.frame = ctx.cumulative_frame_nr());
        m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
            assert!(capture_keyboard_neutral(ctx), "key and modifiers ended together");
            assert_eq!(capture_edge(ctx, &mut manual).1, DraftEdge::None);
            assert_eq!(manual.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('r'));
        });
        let saved = manual.replacement().expect("clean tap produces a draft proposal only");
        let mut recent = Draft::new(manual.scope, Which::Recent, saved.clone(), 0);
        m54i_frame(&ctx, vec![], |ctx| recent.frame = ctx.cumulative_frame_nr());
        m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
            assert_eq!(capture_edge(ctx, &mut recent).1, DraftEdge::None);
            assert_eq!(conflict_target(&recent), Some(ConflictTarget::Menu(Which::Manual)));
            assert!(ConfirmationView::from_draft(&recent).confirmed(&recent, true, false, true).is_none());
        });
        m54i_frame(&ctx, m54i_tap(Key::K), |ctx| {
            assert_eq!(capture_edge(ctx, &mut recent).1, DraftEdge::None);
            assert_eq!(conflict_target(&recent), None);
            let next = recent.replacement().expect("unowned tap is a distinct valid draft");
            assert_eq!(next.get(Which::Manual), saved.get(Which::Manual));
            assert_eq!(next.get(Which::Recent).and_then(menu_chords::Chord::recording_symbol), Some('k'));
        });
    }

    #[test]
    fn m54i_escape_and_full_chord_release_in_one_batch_leave_saved_pair_untouched() {
        use egui::{Context, Event, Key, Modifiers};
        for escape_first in [false, true] {
            let ctx = Context::default();
            let saved = menu_chords::MenuChords::default();
            let mut active = Draft::new(synthetic_draft().scope, Which::Recent, saved.clone(), 0);
            m54i_frame(&ctx, vec![], |ctx| active.frame = ctx.cumulative_frame_nr());
            m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
                assert_eq!(capture_edge(ctx, &mut active).1, DraftEdge::None);
                menu_chords::store_draft(ctx, Some(active.clone()));
            });
            let mut mixed = m54i_tap(Key::K);
            let escape = [m54i_key(Key::Escape, true, Modifiers::NONE),
                m54i_key(Key::Escape, false, Modifiers::NONE)];
            let at = if escape_first { 0 } else { mixed.len() };
            mixed.splice(at..at, escape);
            m54i_frame(&ctx, mixed, |ctx| {
                assert_eq!(capture_edge(ctx, &mut active).1, DraftEdge::Cancel);
                assert_eq!(active.initial, saved);
                assert_eq!(active.value.as_ref().and_then(menu_chords::Chord::recording_symbol), Some('r'));
                menu_chords::store_draft(ctx, None);
                clear_capture_temp(ctx);
                assert!(menu_chords::modal_fenced(ctx));
                assert!(menu_chords::draft(ctx).is_none());
                assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { .. }))));
            });
            m54i_frame(&ctx, vec![m54i_key(Key::ArrowDown, true, Modifiers::NONE)], |ctx| {
                assert!(!menu_chords::modal_fenced(ctx));
                assert!(ctx.input(|i| i.key_pressed(Key::ArrowDown)),
                    "the first next-frame navigation key must not be drained by the closed modal");
            });
            assert!(saved.get(Which::Recent).is_none());
        }
    }

    #[test]
    fn m54i_reopened_visit_retires_old_conflict_and_admits_first_tap_after_release() {
        use egui::{Context, Event, Key, Modifiers};
        let ctx = Context::default();
        let original = synthetic_draft().scope;
        let mut revisited = original;
        revisited.visit += 1;
        let saved = menu_chords::MenuChords::default();
        let mods = m54i_recording_modifiers();
        let mut old = Draft::new(original, Which::Manual, saved.clone(), 0);
        m54i_frame(&ctx, vec![], |ctx| old.frame = ctx.cumulative_frame_nr());
        m54i_frame(&ctx, vec![m54i_key(Key::F12, true, Modifiers::NONE)], |ctx| {
            assert_eq!(capture_edge(ctx, &mut old).1, DraftEdge::None);
            assert_eq!(conflict_target(&old), Some(ConflictTarget::Fixed(FixedAction::Screenshot)));
            assert!(old.replacement().is_none());
            menu_chords::store_draft(ctx, Some(old.clone()));
        });
        let mut next = Draft::new(revisited, Which::Manual, saved.clone(), 0);
        m54i_frame(&ctx, vec![m54i_key(Key::F12, false, Modifiers::NONE),
            Event::ModifiersChanged(mods), m54i_key(Key::K, true, mods)], |ctx| {
            assert!(!owns_capture(&old, Some(revisited), Some(opener_id(Which::Manual))));
            assert!(!menu_chords::retain_draft(ctx, Some(revisited)));
            assert!(menu_chords::modal_fenced(ctx));
            assert!(!ctx.input(|i| i.key_pressed(Key::K)), "stale visit owns the transition batch");
        });
        m54i_frame(&ctx, vec![], |ctx| {
            assert!(!menu_chords::modal_fenced(ctx));
            assert!(!capture_keyboard_neutral(ctx), "K is still physically held");
            next.frame = ctx.cumulative_frame_nr();
            menu_chords::set_waiting_release(ctx, Some(&next));
            menu_chords::store_draft(ctx, Some(next.clone()));
        });
        m54i_frame(&ctx, vec![m54i_key(Key::K, false, Modifiers::NONE),
            Event::ModifiersChanged(Modifiers::NONE)], |ctx| {
            let edge = capture_edge(ctx, &mut next);
            assert_eq!(edge, (CaptureKeys::Competing, DraftEdge::None, true, true));
            settle_capture_release(ctx, &next, edge.3, false);
            assert!(!menu_chords::waiting_release(ctx, &next));
            assert!(next.value.is_none());
        });
        m54i_frame(&ctx, m54i_tap(Key::K), |ctx| {
            assert_eq!(capture_edge(ctx, &mut next).1, DraftEdge::None);
            assert_eq!(next.replacement().unwrap().get(Which::Manual)
                .and_then(menu_chords::Chord::recording_symbol), Some('k'));
            assert_eq!(next.initial, saved);
        });
    }


    #[test]
    fn m56k_recording_conflict_clears_before_confirmed_ownership_transfer() {
        use egui::{Context, Key, Modifiers};
        use crate::bigpicture::system::recording::RecordingMode;

        let ctx = Context::default();
        let mods = m54i_recording_modifiers();
        let bare_tap = |key| {
            vec![
                m54i_key(key, true, Modifiers::NONE),
                m54i_key(key, false, Modifiers::NONE),
            ]
        };
        let open = |which, pair| {
            let mut scope = synthetic_draft().scope;
            scope.visit = ctx.cumulative_frame_nr() + 1;
            let mut draft = Draft::new(scope, which, pair, 0);
            m54i_frame(&ctx, vec![], |ctx| draft.frame = ctx.cumulative_frame_nr());
            draft
        };
        let confirm = |draft: &mut Draft, reviewed: &ConfirmationView| {
            let mut result = None;
            m54i_frame(&ctx, bare_tap(Key::Enter), |ctx| {
                let (keys, edge, waiting, _) = capture_edge(ctx, draft);
                assert_eq!((keys, edge, waiting), (CaptureKeys::Enter, DraftEdge::Confirm, false));
                result = reviewed.confirmed(draft, true, false, true);
            });
            result
        };
        let check_saved = |pair: &menu_chords::MenuChords, expected| {
            let view = MenuChordView { pair: pair.clone(), pending: false, failed: false };
            assert_eq!(pair.matches_recording(Key::R, mods), expected);
            assert_eq!(pair.matches_recording(Key::F12, Modifiers::NONE), None);
            for (which, mode) in [
                (Which::Manual, RecordingMode::Manual),
                (Which::Recent, RecordingMode::Background),
            ] {
                let label = if expected == Some(which) {
                    pair.get(which).expect("only the confirmed owner has a chord").label()
                } else {
                    assert!(pair.get(which).is_none());
                    t!("Not bound").to_owned()
                };
                assert_eq!(saved_binding_label(&view, which), label);
                let (_, row) = recording_property_hotkey_row(&view, mode).unwrap();
                assert!(row.starts_with(&format!("{}: {}", title(which), label)));
            }
            assert_eq!(
                recording_recent_shortcut_label(&view),
                (expected == Some(Which::Recent)).then(|| pair.get(Which::Recent).unwrap().label()),
            );
        };
        for (owner, next) in [(Which::Manual, Which::Recent), (Which::Recent, Which::Manual)] {
            let mut first = open(owner, menu_chords::MenuChords::default());
            m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
                assert_eq!(capture_edge(ctx, &mut first).1, DraftEdge::None);
                assert_eq!(conflict_target(&first), None);
            });
            let old_review = ConfirmationView::from_draft(&first);
            let saved = confirm(&mut first, &old_review).expect("first explicit confirmation wins");
            check_saved(&saved, Some(owner));

            let mut duplicate = open(next, saved.clone());
            m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
                assert_eq!(capture_edge(ctx, &mut duplicate).1, DraftEdge::None);
                let target = conflict_target(&duplicate).expect("current saved owner is reported");
                assert_eq!(target, ConflictTarget::Menu(owner));
                assert!(conflict_caption(target).ends_with(&title(owner)));
            });
            let duplicate_review = ConfirmationView::from_draft(&duplicate);
            assert!(confirm(&mut duplicate, &duplicate_review).is_none());

            m54i_frame(&ctx, bare_tap(Key::F12), |ctx| {
                assert_eq!(capture_edge(ctx, &mut duplicate).1, DraftEdge::None);
                let target = conflict_target(&duplicate).expect("F12 remains reserved");
                assert_eq!(target, ConflictTarget::Fixed(FixedAction::Screenshot));
                assert!(conflict_caption(target).ends_with(&format!("{} (F12)", t!("Screenshot"))));
            });
            let reserved_review = ConfirmationView::from_draft(&duplicate);
            assert!(confirm(&mut duplicate, &reserved_review).is_none());
            m54i_frame(&ctx, bare_tap(Key::Escape), |ctx| {
                assert_eq!(capture_edge(ctx, &mut duplicate).1, DraftEdge::Cancel);
                assert_eq!(duplicate.initial, saved);
            });
            drop(duplicate);
            assert_eq!(menu_chords::fixed_action(Key::F12, Modifiers::NONE), Some(FixedAction::Screenshot));
            check_saved(&saved, Some(owner));

            let mut clear = open(owner, saved.clone());
            DraftEdit::Unbind.apply(&mut clear);
            assert!(confirm(&mut clear, &old_review).is_none(), "old review cannot authorize a clear");
            check_saved(&saved, Some(owner));
            let clear_review = ConfirmationView::from_draft(&clear);
            let cleared = confirm(&mut clear, &clear_review).expect("fresh clear confirmation");
            check_saved(&cleared, None);

            let mut rebind = open(next, cleared.clone());
            m54i_frame(&ctx, m54i_tap(Key::R), |ctx| {
                assert_eq!(capture_edge(ctx, &mut rebind).1, DraftEdge::None);
                assert_eq!(conflict_target(&rebind), None);
            });
            check_saved(&cleared, None);
            let rebind_review = ConfirmationView::from_draft(&rebind);
            let rebound = confirm(&mut rebind, &rebind_review).expect("free chord can be assigned again");
            check_saved(&rebound, Some(next));
        }
    }

}
