//! Scoped editor for menu and recording bindings. Only the launcher menu
//! commands can be admitted through the egui key path.
use egui::{Context, Event, Id, Key, Modifiers, ViewportId};
use serde::{Deserialize, Serialize};
use crate::app::ScreenshotUiScope;
use super::Press;

/// Fixed ROOT actions that overlap the launcher capture surface. Gameplay
/// Shift+Tab overlay and Ctrl+Shift+Tab cycling have a separate foreground
/// owner and are intentionally not reservations of the launcher menu pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FixedAction { Screenshot, ExitBigPicture, InGameOverlay }

pub(crate) fn fixed_action(key: Key, mods: Modifiers) -> Option<FixedAction> {
    if key == Key::F12 && mods.is_none() {
        Some(FixedAction::Screenshot)
    } else if !mods.alt && !mods.mac_cmd && mods.shift
        && match key { Key::Escape => !mods.ctrl, Key::B => mods.ctrl, _ => false }
    {
        Some(FixedAction::ExitBigPicture)
    } else {
        None
    }
}

/// System combinations that remain reserved when capturing a game recording
/// or replay shortcut, even if the launcher menu binding was changed/unbound.
fn recording_system_conflict(key: Key, mods: Modifiers) -> Option<FixedAction> {
    fixed_action(key, mods).or_else(|| {
        (key == Key::Tab && mods.shift && !mods.ctrl && !mods.alt && !mods.mac_cmd)
            .then_some(FixedAction::InGameOverlay)
    })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Chord {
    key: String,
    shift: bool,
    ctrl: bool,
    alt: bool,
}

impl Chord {
    fn new(key: Key, shift: bool, ctrl: bool, alt: bool) -> Option<Self> {
        // A small local-only key namespace: no bare ordinary navigation,
        // system/meta shortcuts, function keys, or special editor control keys.
        let name = key.name();
        let local_letter_or_digit = name.len() == 1
            && name.as_bytes()[0].is_ascii_alphanumeric();
        let tab = key == Key::Tab && shift && !alt;
        if !(tab || local_letter_or_digit && (shift || ctrl || alt))
            || (!shift && !ctrl && !alt) || (ctrl && alt)
        { return None; }
        Some(Self { key: name.into(), shift, ctrl, alt })
    }

    fn from_edge(key: Key, mods: Modifiers) -> Option<Self> {
        if mods.mac_cmd || mods.command && !mods.ctrl { return None; }
        Self::new(key, mods.shift, mods.ctrl, mods.alt)
    }

    fn valid(&self) -> bool {
        Key::from_name(&self.key).and_then(|key| Self::new(key, self.shift, self.ctrl, self.alt))
            .as_ref() == Some(self)
    }

    fn matches(&self, key: Key, mods: Modifiers) -> bool {
        !mods.mac_cmd && (!mods.command || mods.ctrl)
            && key.name() == self.key && mods.shift == self.shift
            && mods.ctrl == self.ctrl && mods.alt == self.alt
    }

    pub(crate) fn fixed_conflict(&self) -> Option<FixedAction> {
        fixed_action(Key::from_name(&self.key)?, Modifiers {
            shift: self.shift, ctrl: self.ctrl, alt: self.alt,
            command: self.ctrl, ..Modifiers::NONE
        })
    }

    /// A deliberately small compositor namespace. No bare text, AltGr,
    /// Meta, system/function/Guide key or free-form IPC command is accepted.
    pub(crate) fn recording_symbol(&self) -> Option<char> {
        let bytes = self.key.as_bytes();
        (self.ctrl && self.shift && !self.alt && bytes.len() == 1
            && bytes[0].is_ascii_alphanumeric() && self.fixed_conflict().is_none())
            .then(|| char::from(bytes[0]).to_ascii_lowercase())
    }

    pub(crate) fn label(&self) -> String {
        let mut result = String::new();
        if self.shift { result.push_str("Shift+"); }
        if self.ctrl { result.push_str("Ctrl+"); }
        if self.alt { result.push_str("Alt+"); }
        result.push_str(&self.key);
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which { Guide, Quick, Manual, Recent }
impl Which {
    pub(crate) const ALL: [Self; 4] = [Self::Guide, Self::Quick, Self::Manual, Self::Recent];
    pub(crate) fn recording(self) -> bool { matches!(self, Self::Manual | Self::Recent) }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MenuChords {
    guide: Option<Chord>,
    quick: Option<Chord>,
    // Older settings contain only the two menu bindings. Neither an absent
    // field nor Reset registers a shortcut or changes the native Guide chord.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manual: Option<Chord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recent: Option<Chord>,
}

impl Default for MenuChords {
    fn default() -> Self {
        Self {
            guide: Chord::new(Key::Tab, true, false, false),
            quick: Chord::new(Key::Tab, true, true, false),
            manual: None,
            recent: None,
        }
    }
}

impl MenuChords {
    pub(crate) fn get(&self, which: Which) -> Option<&Chord> {
        match which { Which::Guide => self.guide.as_ref(), Which::Quick => self.quick.as_ref(), Which::Manual => self.manual.as_ref(), Which::Recent => self.recent.as_ref() }
    }
    pub(crate) fn set(&mut self, which: Which, value: Option<Chord>) {
        match which { Which::Guide => self.guide = value, Which::Quick => self.quick = value, Which::Manual => self.manual = value, Which::Recent => self.recent = value }
    }
    pub(crate) fn valid(&self) -> bool {
        Which::ALL.into_iter().all(|which| self.get(which).is_none_or(|chord| {
            chord.valid() && (!which.recording() || chord.recording_symbol().is_some())
                && !Which::ALL.into_iter().any(|other| other != which && self.get(other) == Some(chord))
        }))
    }
    pub(crate) fn replaced(&self, which: Which, value: Option<Chord>) -> Option<Self> {
        // Do not make persisted historical collisions invalidate the whole
        // pair: keep the other binding exact. New/changed bindings cannot
        // claim a fixed action; clearing or replacing it remains possible.
        if value.as_ref().is_some_and(|chord| chord.fixed_conflict().is_some()) {
            return None;
        }
        let mut next = self.clone(); next.set(which, value);
        next.valid().then_some(next)
    }
    fn matches(&self, key: Key, mods: Modifiers) -> Option<Press> {
        if fixed_action(key, mods).is_some() { return None; }
        if self.guide.as_ref().is_some_and(|c| c.matches(key, mods)) { Some(Press::Guide) }
        else if self.quick.as_ref().is_some_and(|c| c.matches(key, mods)) { Some(Press::QuickAccess) }
        else { None }
    }
    pub(crate) fn matches_recording(&self, key: Key, mods: Modifiers) -> Option<Which> {
        if fixed_action(key, mods).is_some() { return None; }
        if self.manual.as_ref().is_some_and(|c| c.matches(key, mods)) { Some(Which::Manual) }
        else if self.recent.as_ref().is_some_and(|c| c.matches(key, mods)) { Some(Which::Recent) }
        else { None }
    }
}

/// Only a drawn sheet can lend its current physical hold to the lens. An
/// ordinary release clears the offer but cannot invent or duplicate an edge.
pub(in crate::bigpicture) struct GuideZoom<S> {
    offered: Option<(super::GuideSheetHold, S)>,
    painted: bool,
    pending: Option<(super::GuideSheetHold, S)>,
}
impl<S> Default for GuideZoom<S> {
    fn default() -> Self { Self { offered: None, painted: false, pending: None } }
}
impl<S: Copy> GuideZoom<S> {
    pub(in crate::bigpicture) fn sheet(&mut self, shown: bool, hold: Option<super::GuideSheetHold>, scope: Option<S>) {
        self.painted = false;
        if shown { self.pending = None; }
        self.offered = hold.filter(|h| shown && h.live()).zip(scope);
    }
    pub(in crate::bigpicture) fn available(&self) -> bool {
        self.offered.as_ref().is_some_and(|(h, _)| h.live())
    }
    pub(in crate::bigpicture) fn presented(&mut self, painted: bool) {
        self.painted = painted && self.available();
    }
    pub(in crate::bigpicture) fn edge(&mut self, hold: &super::GuideSheetHold, current: bool) {
        if current && self.painted && hold.live()
            && self.offered.as_ref().is_some_and(|(h, _)| h == hold)
        {
            self.pending = self.offered.take();
            self.painted = false;
        }
    }
    pub(in crate::bigpicture) fn take(&mut self) -> Option<S> {
        self.pending.take().filter(|(h, _)| h.live()).map(|(_, scope)| scope)
    }
}

// The display flag alone loses the owner of the release frame: SDL can
// deliver sheet(false) and the keyboard can deliver a remapped menu edge
// before the same ROOT paint. A duplicate false is not a new dismissal.
fn guide_closed_id() -> Id { Id::unique("qam-guide-help-closed-root-frame") }

// None is a paint/revalidation, not a new physical edge. Once a page
// transition retires a held sheet, its eventual release is still consumed.
pub(crate) fn set_guide_sheet(
    ctx: &Context, visible: &mut bool, origin: &mut Option<u64>, visit: u64, signal: Option<bool>,
) {
    let was_shown = *visible;
    let released = match signal {
        Some(true) => {
            let held_visit = *origin.get_or_insert(visit);
            *visible = held_visit == visit;
            false
        }
        Some(false) => { *visible = false; origin.take().is_some() }
        None => {
            if origin.is_some_and(|old| old != visit) { *visible = false; }
            false
        }
    };
    if (was_shown && !*visible || released) && ctx.viewport_id() == ViewportId::ROOT {
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(guide_closed_id(), frame));
    }
}

pub(crate) fn clear_guide_visit(visible: &mut bool, origin: &mut Option<u64>) {
    *visible = false;
    *origin = None;
}
pub(crate) fn retire_covered_guide(
    ctx: &Context, visible: &mut bool, origin: &mut Option<u64>, visit: u64, covered: bool,
) {
    set_guide_sheet(ctx, visible, origin, visit, if covered { Some(false) } else { None });
}

pub(crate) fn guide_owns_frame(ctx: &Context, shown: bool) -> bool {
    ctx.viewport_id() == ViewportId::ROOT && (shown || {
        let frame = ctx.cumulative_frame_nr();
        ctx.data(|d| d.get_temp::<u64>(guide_closed_id()) == Some(frame))
    })
}

/// A configured edge plus presentation-only provenance. Never retain the
/// actual physical key or make its presence a condition of the action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScopedMenuPress {
    pub(crate) press: Press,
    pub(crate) physical: bool,
}

// Invoke solely at the real foreground launcher root dispatch after all
// text/OSK/modal/quick-chat shields, never at shared widget keyboard helpers.
fn take_press_with_source(ctx: &Context, pair: &MenuChords, allowed: bool) -> Option<ScopedMenuPress> {
    if !allowed || !pair.valid() || ctx.viewport_id() != ViewportId::ROOT
        || ctx.will_discard() || ctx.current_pass_index() != 0
    { return None; }
    // A focus-loss then regain can be delivered in one root pass. A former
    // surface's edge does not become a menu action merely because final focus
    // is true again.
    ctx.input_mut(|i| {
        if i.events.iter().any(|e|matches!(e,Event::WindowFocused(false))) {
            return None;
        }
        take_events_with_source(&mut i.events, pair)
    })
}

#[cfg(test)]
pub(crate) fn take_press(ctx: &Context, pair: &MenuChords, allowed: bool) -> Option<Press> {
    take_press_with_source(ctx, pair, allowed).map(|edge| edge.press)
}

// A ROOT route must see the frames with no candidate as well: the settings
// modal, a game, a changed binding, or focus loss can retire a held modifier.
// Keep only its scoped binding values and state, never raw keyboard contents.
#[derive(Clone, Default)]
struct RuntimeHold {
    route: Option<(ScreenshotUiScope, MenuChords)>,
    retired_pair: Option<MenuChords>,
    retire_legacy_tab: bool,
    frame: Option<u64>,
    held: bool,
    waiting: bool,
    spent_locally: bool,
    await_modifier_release: bool,
}

fn modified_batch(held: Modifiers, events: &[Event]) -> bool {
    held != Modifiers::NONE || events.iter().any(|event| match event {
        Event::ModifiersChanged(mods) | Event::Key { modifiers: mods, .. }
        | Event::PointerButton { modifiers: mods, .. }
        | Event::MouseWheel { modifiers: mods, .. } => *mods != Modifiers::NONE,
        _ => false,
    })
}

impl RuntimeHold {
    fn retire(&mut self, pair: Option<&MenuChords>) {
        self.waiting = true;
        self.spent_locally = false;
        if let Some(pair) = pair {
            self.retire_legacy_tab |= pair.matches(Key::Tab, Modifiers::SHIFT).is_some();
            if self.retired_pair.is_none() {
                self.retired_pair = Some(pair.clone());
            }
        }
    }

    fn clear_hold(&mut self) {
        self.waiting = false;
        self.spent_locally = false;
        self.await_modifier_release = false;
        self.retired_pair = None;
        self.retire_legacy_tab = false;
    }
}

/// Presentation-only projection of the same ROOT route observed by input.
pub(crate) fn current_root_pair(ctx: &Context, owner: ScreenshotUiScope) -> Option<MenuChords> {
    if ctx.viewport_id() != ViewportId::ROOT || !super::super::handoff::focused(ctx) {
        return None;
    }
    let id = Id::unique("w52-menu-chord-runtime-hold-root");
    let frame = ctx.cumulative_frame_nr();
    let state = ctx.data(|d| d.get_temp::<RuntimeHold>(id))?;
    let (seen_owner, pair) = state.route?;
    (state.frame == Some(frame) && owner == seen_owner).then_some(pair)
}

/// Observe the exact ROOT owner and committed configuration on every
/// first pass. Ineligible surfaces are observed only; their events stay
/// with their original owner. If a modifier hold has been retired, even
/// another mapped key cannot dispatch until an eligible quiet frame.
pub(crate) fn take_scoped_press_with_source(ctx: &Context,
    route: Option<(ScreenshotUiScope, &MenuChords)>) -> Option<ScopedMenuPress>
{
    if ctx.viewport_id() != ViewportId::ROOT || ctx.current_pass_index() != 0
        || ctx.will_discard()
    { return None; }
    let route = route.filter(|(_, pair)| pair.valid());
    let id = Id::unique("w52-menu-chord-runtime-hold-root");
    let frame = ctx.cumulative_frame_nr();
    let mut state = ctx.data(|d| d.get_temp::<RuntimeHold>(id)).unwrap_or_default();
    if state.frame == Some(frame) { return None; }
    let changed = state.route.as_ref().map(|(owner, pair)| (*owner, pair)) != route;
    let gap = state.frame.is_none_or(|old| old.checked_add(1) != Some(frame));
    let (held, modified, key_down, lost, released, ended_neutral) = ctx.input(|i| {
        let release = i.events.iter().rposition(|event|
            matches!(event, Event::ModifiersChanged(mods) if *mods == Modifiers::NONE));
        (
            i.modifiers != Modifiers::NONE,
            modified_batch(i.modifiers, &i.events),
            i.events.iter().any(|event| matches!(event, Event::Key { pressed: true, .. })),
            !i.raw.focused || i.viewport().focused == Some(false) || i.viewport().minimized == Some(true)
                || i.raw.events.iter().any(|event| matches!(event, Event::WindowFocused(false)))
                || i.events.iter().any(|event| matches!(event, Event::WindowFocused(false))),
            release.is_some(),
            release.is_some_and(|at| !modified_batch(i.modifiers, &i.events[at + 1..])),
        )
    });
    if lost && (state.held || modified) || gap && state.held {
        // egui can clear its held snapshot on focus loss without receiving
        // a release. Do not mistake that synthetic neutral value for a
        // physical release across a missing or disconnected ROOT frame.
        state.await_modifier_release = true;
    }
    if !lost && released && !held {
        state.await_modifier_release = false;
    }
    if lost || ((changed || gap || route.is_none()) && (state.held || modified)) {
        let previous = state.route.as_ref().map(|(_, pair)| pair.clone());
        state.retire(previous.as_ref());
        state.retire(route.map(|(_, pair)| pair));
    }
    if changed || gap || lost || route.is_none() {
        state.spent_locally = false;
    }
    if changed {
        state.route = route.map(|(owner, pair)| (owner, pair.clone()));
    }
    state.frame = Some(frame);
    state.held = held;

    let press = if let Some((_, pair)) = route {
        if state.waiting {
            // Retire only the configured chord(s) and any old Shift+Tab
            // binding that could otherwise turn into the legacy shoulder.
            // Never suppress fixed, text/private, or unmodified owners.
            ctx.input_mut(|i| i.events.retain(|event| {
                let Event::Key { key, pressed: true, modifiers, .. } = event else { return true; };
                !(pair.matches(*key, *modifiers).is_some()
                    || pair.matches_recording(*key, *modifiers).is_some()
                    || state.retired_pair.as_ref().is_some_and(|p|
                        p.matches(*key, *modifiers).is_some()
                            || p.matches_recording(*key, *modifiers).is_some())
                    || state.retire_legacy_tab && *key == Key::Tab && *modifiers == Modifiers::SHIFT)
            }));
            // A locally spent hold can end in a release-only pass that
            // still carries the old modifiers on the key-up. A retired
            // owner must still see the existing quiet recovery pass.
            if !lost && !state.await_modifier_release
                && ((!modified && !key_down) || (state.spent_locally && ended_neutral))
            {
                state.clear_hold();
            }
            None
        } else {
            // A matching edge spends the hold even if a competing menu
            // edge, or the caller's real pad/pointer batch, wins this frame.
            let matched = ctx.input(|i| i.events.iter().any(|event| matches!(event,
                Event::Key { key, pressed: true, modifiers, .. }
                    if pair.matches(*key, *modifiers).is_some())));
            let action = take_press_with_source(ctx, pair, true);
            // A rapid complete tap can contain its real neutral edge in
            // the very pass that spent the hold. Do not demand a later
            // idle paint; the next physical hold is already independent.
            if matched && !ended_neutral {
                state.retire(Some(pair));
                state.spent_locally = true;
            }
            action
        }
    } else { None };
    if route.is_some() && state.waiting && !held && !lost
        && !state.await_modifier_release {
        // Ensure an idle launcher paints the quiet frame after a mixed
        // press/release batch, instead of waiting for a new candidate.
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
    press
}

#[cfg(test)]
pub(crate) fn take_scoped_press(ctx: &Context, route: Option<(ScreenshotUiScope, &MenuChords)>) -> Option<Press> {
    take_scoped_press_with_source(ctx, route).map(|edge| edge.press)
}

#[cfg(test)]
fn take_events(events: &mut Vec<Event>, pair: &MenuChords) -> Option<Press> {
    take_events_with_source(events, pair).map(|edge| edge.press)
}

fn take_events_with_source(events: &mut Vec<Event>, pair: &MenuChords) -> Option<ScopedMenuPress> {
    let mut accepted = None;
    let mut count = 0;
    events.retain(|e| {
        let Event::Key { key, physical_key, pressed: true, repeat, modifiers, .. } = e else { return true };
        let Some(press) = pair.matches(*key, *modifiers) else { return true; };
        if !*repeat {
            count += 1;
            accepted = Some(ScopedMenuPress { press, physical: physical_key.is_some() });
        }
        // Matching repeats cannot reach the old Shift+Tab LB mapping.
        false
    });
    if count != 1 {
        return None;
    }
    // The root drains the legacy key map after this function and inserts our
    // action before those presses. A Back or another explicit menu key in
    // this batch must keep its original owner; the configured edge has
    // already been consumed and must not replay through the Tab fallback.
    let legacy = super::key_map(false);
    let competing_menu_edge = events.iter().any(|event| {
        let Event::Key { key, pressed: true, modifiers, .. } = event else {
            return false;
        };
        modifiers.matches_logically(Modifiers::NONE)
            && legacy.iter().any(|(mapped, press)| {
                mapped == key && matches!(press, Press::B | Press::Guide | Press::QuickAccess | Press::Start)
            })
    });
    accepted.filter(|_| !competing_menu_edge)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EditScope {
    pub(crate) owner: ScreenshotUiScope,
    pub(crate) visit: u64,
    pub(crate) opened: u64,
    pub(crate) viewport: ViewportId,
}

#[derive(Clone, Debug)]
pub(crate) struct Draft {
    pub(crate) scope: EditScope,
    pub(crate) which: Which,
    pub(crate) initial: MenuChords,
    pub(crate) value: Option<Chord>,
    pub(crate) frame: u64,
    pub(crate) conflict: bool,
    pub(crate) reserved: Option<FixedAction>,
    pub(crate) invalid: bool,
    pad: Option<(u64,DraftEdge,Option<u64>)>,
}

impl Draft {
    pub(crate) fn new(scope: EditScope, which: Which, initial: MenuChords, frame: u64) -> Self {
        let value = initial.get(which).cloned();
        let reserved = value.as_ref().and_then(Chord::fixed_conflict);
        let conflict = initial.replaced(which, value.clone()).is_none();
        Self { scope, which, initial, value, frame, conflict, reserved, invalid: false, pad: None }
    }
    pub(crate) fn retire_pad(&mut self) { self.pad = None; }
    /// Read the reducer's exact queued pad edge without consuming it.
    pub(crate) fn current_pad_edge(&self, frame: u64, mark: Option<u64>) -> Option<DraftEdge> {
        self.pad.filter(|(at, _, proof)| *at == frame && *proof == mark
            && proof.is_none_or(|m| m & 1 != 0)).map(|(_, edge, _)| edge)
    }
    pub(crate) fn fresh_inventory_pad(&self, ctx: &Context) -> bool {
        let frame = ctx.cumulative_frame_nr();
        self.pad.is_some_and(|(at, _, mark)| at == frame && mark.is_some()
            && mark == super::capture_pad_mark(ctx) && mark.is_some_and(|m| m & 1 != 0))
    }
    pub(crate) fn update(&mut self, value: Option<Chord>) {
        self.reserved = value.as_ref().and_then(Chord::fixed_conflict);
        self.conflict = self.initial.replaced(self.which, value.clone()).is_none();
        self.invalid = false;
        self.value = value;
    }
    fn cycle_recording(&mut self, forward: bool) {
        if !self.which.recording() { return; }
        // Directional controls can reach every offered combination or Unbound.
        // B is already reserved by Exit Big Picture.
        const SYMBOLS: &[u8] = b"0123456789ACDEFGHIJKLMNOPQRSTUVWXYZ";
        let n = SYMBOLS.len() + 1;
        let index = self.value.as_ref().and_then(Chord::recording_symbol)
            .and_then(|c| SYMBOLS.iter().position(|b| char::from(*b).eq_ignore_ascii_case(&c)))
            .map_or(0, |i| i + 1);
        let next = (index + if forward { 1 } else { n - 1 }) % n;
        self.update(next.checked_sub(1).and_then(|i| Key::from_name(&char::from(SYMBOLS[i]).to_string()))
            .and_then(|k| Chord::new(k, true, true, false)));
    }

    pub(crate) fn reset(&mut self) {
        self.update(MenuChords::default().get(self.which).cloned());
    }
    pub(crate) fn replacement(&self) -> Option<MenuChords> {
        if self.invalid || self.conflict || self.reserved.is_some() { return None; }
        self.initial.replaced(self.which, self.value.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DraftEdge { None, Cancel, Confirm, Previous, Next, Reset }

fn input_focused(i: &egui::InputState) -> bool {
    i.raw.focused
        && i.viewport().focused != Some(false)
        && i.viewport().minimized != Some(true)
        && !i.raw.events.iter().any(|e| matches!(e, Event::WindowFocused(false)))
        && !i.events.iter().any(|e| matches!(e, Event::WindowFocused(false)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaptureRelease {
    pub(crate) scope: EditScope,
    pub(crate) which: Which,
    pub(crate) opened: u64,
}

impl From<&Draft> for CaptureRelease {
    fn from(draft: &Draft) -> Self {
        Self { scope: draft.scope, which: draft.which, opened: draft.frame }
    }
}

fn release_key(ctx: &Context) -> Id {
    Id::unique(("w52-menu-chord-capture-release", ctx.viewport_id()))
}

pub(crate) fn set_waiting_release(ctx: &Context, draft: Option<&Draft>) {
    let key = release_key(ctx);
    ctx.data_mut(|d| {
        if let Some(draft) = draft {
            d.insert_temp(key, CaptureRelease::from(draft));
        } else {
            d.remove::<CaptureRelease>(key);
        }
    });
}

pub(crate) fn waiting_release(ctx: &Context, draft: &Draft) -> bool {
    let key = release_key(ctx);
    ctx.data(|d| d.get_temp::<CaptureRelease>(key)) == Some(CaptureRelease::from(draft))
}

fn draft_id(ctx: &Context) -> Id { Id::unique(("w50-menu-chord-edit", ctx.viewport_id())) }
pub(crate) fn draft(ctx: &Context) -> Option<Draft> {
    let id = draft_id(ctx); ctx.data(|d| d.get_temp(id))
}
pub(crate) fn store_draft(ctx: &Context, draft: Option<Draft>) {
    let id = draft_id(ctx);
    let closed = id.with("closed-frame");
    let release = release_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let retired = ctx.data_mut(|d| {
        if let Some(draft) = draft {
            d.insert_temp(id, draft);
            false
        } else {
            let retired = d.get_temp::<Draft>(id).is_some();
            if retired { d.insert_temp(closed, frame); }
            d.remove::<Draft>(id);
            d.remove::<CaptureRelease>(release);
            retired
        }
    });
    if retired {
        // The modal still owns this batch when it closes. A changed prefs
        // view can retire it before take_draft_edge gets to drain the input.
        retire_draft_keys(ctx);
    }
}
pub(crate) fn modal_fenced(ctx:&Context)->bool {
    let id=draft_id(ctx);
    let closed=id.with("closed-frame");
    let frame=ctx.cumulative_frame_nr();
    ctx.data(|d|d.get_temp::<Draft>(id).is_some() || d.get_temp::<u64>(closed)==Some(frame))
}

/// Native/Sway F12 may bypass the egui key stream. The ROOT capture owner
/// consumes that fixed screenshot intent as the same explanatory conflict,
/// including the close frame; it does not forward or retain a screenshot.
pub(crate) fn capture_external_screenshot(ctx: &Context) -> bool {
    if !modal_fenced(ctx) { return false; }
    if ctx.viewport_id() != ViewportId::ROOT || !ctx.input(input_focused) {
        return true;
    }
    if let Some(mut active) = draft(ctx) && !waiting_release(ctx, &active) {
        active.reserved = Some(FixedAction::Screenshot);
        active.conflict = true;
        active.invalid = false;
        store_draft(ctx, Some(active));
        ctx.request_repaint();
    }
    true
}

/// Direct fallback screenshot edge. Modal capture (including its close
/// frame) owns the key. The held/repeated or released edge after closing
/// never triggers a screenshot; a new bare F12 press behaves as before.
pub(crate) fn direct_screenshot_edge(ctx: &Context) -> bool {
    ctx.viewport_id() == ViewportId::ROOT
        && !modal_fenced(ctx) && !ctx.egui_wants_keyboard_input()
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && ctx.input(|i| input_focused(i) && i.events.iter().any(|event| matches!(event,
            Event::Key {key, pressed:true, repeat:false, modifiers, ..}
                if fixed_action(*key,*modifiers)==Some(FixedAction::Screenshot))))
}

/// True only while the real settings visit still owns this modal. The ROOT
/// dispatcher must withhold ordinary key navigation when this returns true.
pub(crate) fn retain_draft(ctx: &Context, expected: Option<EditScope>) -> bool {
    let Some(current) = draft(ctx) else { return false };
    if expected != Some(current.scope) || ctx.viewport_id() != ViewportId::ROOT
        || !ctx.input(input_focused)
    {
        store_draft(ctx, None);
        false
    } else { true }
}

fn retire_draft_keys(ctx:&Context) {
    if ctx.viewport_id()!=ViewportId::ROOT { return; }
    ctx.input_mut(|i|i.events.retain(|e| !matches!(e,Event::Key{..}|Event::Text(_)|Event::Ime(_)|Event::Paste(_)|Event::Copy|Event::Cut)));
}

/// ROOT calls this only for a fresh real A/B from its current modal-owned pad
/// queue, before retiring lower page actions. No pointer hint/synthetic edge.
pub(crate) fn queue_draft_pad(ctx: &Context, edge: DraftEdge) {
    let frame = ctx.cumulative_frame_nr();
    if ctx.will_discard() || ctx.current_pass_index()!=0 { return; }
    if let Some(mut current)=draft(ctx) && frame>current.frame {
        let mark = super::captured_drain_mark(ctx, &current);
        if super::capture_pad_mark(ctx).is_some() && mark.is_none() { return; }
        current.pad = Some((frame,edge,mark));
        store_draft(ctx,Some(current));
    }
}

pub(crate) fn take_draft_edge(ctx: &Context, draft: &mut Draft) -> DraftEdge {
    let frame = ctx.cumulative_frame_nr();
    if frame <= draft.frame || ctx.will_discard() || ctx.current_pass_index() != 0 { return DraftEdge::None; }
    // Only while the explicit current modal owns the view, consume physical
    // key/text/IME events. Do not save any raw events or log keys.
    let mut edges = Vec::new();
    ctx.input_mut(|i| i.events.retain(|e| match e {
        Event::Key { key, pressed, repeat, modifiers, .. } => {
            if *pressed && !*repeat { edges.push((*key, *modifiers)); }
            false
        }
        Event::Text(_) | Event::Ime(_) | Event::Paste(_) | Event::Copy | Event::Cut => false,
        _ => true,
    }));
    let mark = super::capture_pad_mark(ctx);
    let pad = draft.current_pad_edge(frame, mark);
    draft.retire_pad();
    // Cancel is safe even when another input owner in this batch would
    // make confirmation ambiguous. Treat fresh bare Escape like pad Back.
    if pad == Some(DraftEdge::Cancel)
        || edges.contains(&(Key::Escape, Modifiers::NONE))
    {
        return DraftEdge::Cancel;
    }
    if edges.is_empty() {
        match pad {
            Some(DraftEdge::Previous | DraftEdge::Next) if draft.which.recording() => {
                draft.cycle_recording(pad == Some(DraftEdge::Next));
                return DraftEdge::None;
            }
            Some(DraftEdge::Reset) if draft.which.recording() => {
                draft.reset();
                return DraftEdge::None;
            }
            Some(DraftEdge::Previous | DraftEdge::Next | DraftEdge::Reset) => return DraftEdge::None,
            _ => return pad.unwrap_or(DraftEdge::None),
        }
    }
    if edges.len() != 1 || pad.is_some() { return DraftEdge::None; }
    let (key, mods) = edges[0];
    if mods == Modifiers::NONE && key == Key::Enter { return DraftEdge::Confirm; }
    if let Some(value) = Chord::from_edge(key, mods) {
        let other_owner = Which::ALL.into_iter()
            .any(|other| other != draft.which && draft.initial.get(other) == Some(&value));
        let recording_reserved = draft.which.recording()
            .then(|| recording_system_conflict(key, mods)).flatten();
        let unsupported = draft.which.recording() && value.recording_symbol().is_none()
            && value.fixed_conflict().is_none() && recording_reserved.is_none() && !other_owner;
        draft.update(Some(value));
        if !other_owner && let Some(reserved) = recording_reserved {
            draft.reserved = Some(reserved);
            draft.conflict = true;
            draft.invalid = false;
        } else if unsupported {
            draft.invalid = true;
            draft.conflict = false;
        }
    } else if let Some(reserved) = fixed_action(key, mods) {
        // F12/Shift+Escape cannot become menu chords; retain only the
        // reservation category for the explanatory UI, not a raw key log.
        draft.reserved = Some(reserved);
        draft.conflict = true;
        draft.invalid = false;
    } else {
        draft.reserved = None;
        draft.invalid = true;
        draft.conflict = false;
    }
    DraftEdge::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    fn edge(key: Key, shift: bool, ctrl: bool, repeat: bool) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat,
            modifiers: Modifiers { shift, ctrl, command: ctrl, ..Modifiers::NONE } }
    }
    fn runtime_key(key: Key, mods: Modifiers, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods }
    }

    fn runtime_frame(ctx: &Context, textures: &mut FrameTextures, route: Option<(ScreenshotUiScope, &MenuChords)>,
        events: Vec<Event>, focused: bool, competing: bool) -> (Option<Press>, Vec<Event>)
    {
        let mut result = (None, Vec::new());
        let mut out = ctx.run_ui(egui::RawInput { events, focused, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            // Mirrors the actual ROOT pad/pointer gate, but the only target
            // is a fake dispatcher returning its action and remaining keys.
            result.0 = take_scoped_press(ctx, route).filter(|_| !competing);
            result.1 = ctx.input(|i| i.events.clone());
            assert_eq!(take_scoped_press(ctx, route), None);
        });
        textures.finish(&mut out);
        result
    }



    #[test]
    fn m56i_menu_alternation_retires_unreleased_hold_across_scope_loss() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let pair = MenuChords::default();
        let guide = Modifiers::SHIFT;
        let quick = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let tap = |mods| vec![Event::ModifiersChanged(mods),
            runtime_key(Key::Tab, mods, true), runtime_key(Key::Tab, mods, false),
            Event::ModifiersChanged(Modifiers::NONE)];
        let begin = |mods| vec![Event::ModifiersChanged(mods), runtime_key(Key::Tab, mods, true)];
        let end = |mods| vec![runtime_key(Key::Tab, mods, false),
            Event::ModifiersChanged(Modifiers::NONE)];
        let old = Some((ScreenshotUiScope::synthetic(42, 1, Some(2)), &pair));
        let new = Some((ScreenshotUiScope::synthetic(42, 2, Some(3)), &pair));
        runtime_frame(&ctx, &mut textures, old, vec![], true, false);
        // Alternating fully released holds may act without an invented idle frame.
        for (mods, expected) in [(guide, Press::Guide), (quick, Press::QuickAccess),
                                (guide, Press::Guide)] {
            let (action, residual) = runtime_frame(&ctx, &mut textures, old, tap(mods), true, false);
            assert_eq!(action, Some(expected));
            assert!(!residual.iter().any(|e| matches!(e, Event::Key { pressed: true, .. })));
        }
        assert_eq!(runtime_frame(&ctx, &mut textures, old, begin(quick), true, false).0,
            Some(Press::QuickAccess));
        // Focus loss and replacement scope clear the visible drawer, but they
        // are not physical release evidence. A new owner must not inherit it.
        assert_eq!(runtime_frame(&ctx, &mut textures, None,
            vec![Event::WindowFocused(false)], false, false).0, None);
        assert_eq!(runtime_frame(&ctx, &mut textures, new,
            vec![Event::WindowFocused(true)], true, false).0, None);
        runtime_frame(&ctx, &mut textures, new, vec![], true, false);
        let (stale, residual) = runtime_frame(&ctx, &mut textures, new, begin(guide), true, false);
        assert_eq!(stale, None, "a lost hold must not open the replacement drawer");
        assert!(!residual.iter().any(|e| matches!(e, Event::Key { key: Key::Tab, pressed: true, .. })));
        assert_eq!(runtime_frame(&ctx, &mut textures, new, end(guide), true, false).0, None);
        runtime_frame(&ctx, &mut textures, new, vec![], true, false);
        for (mods, expected) in [(quick, Press::QuickAccess), (guide, Press::Guide)] {
            let (action, residual) = runtime_frame(&ctx, &mut textures, new, tap(mods), true, false);
            assert_eq!(action, Some(expected), "real neutral enables fresh alternating gestures");
            assert!(!residual.iter().any(|e| matches!(e, Event::Key { pressed: true, .. })));
        }
    }

    #[test]
    fn m56i_sheet_release_consumes_new_drawer_key_then_fresh_alternation_recovers() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let pair = MenuChords::default();
        let guide = Modifiers::SHIFT;
        let quick = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let mut visible = false;
        let mut origin = None;
        let route = Some((ScreenshotUiScope::synthetic(42, 1, Some(2)), &pair));
        let frames = [
            (7, Some(true), guide, None),
            (8, None, quick, None),  // old visit retires on draw
            (8, Some(false), guide, None), // old owner's physical release still owns this frame
            (8, Some(false), Modifiers::NONE, None), // duplicate false + quiet recovery is no new dismissal
            (8, None, quick, Some(Press::QuickAccess)),
            (8, None, guide, Some(Press::Guide)),
        ];
        for (step, (visit, signal, mods, expected)) in frames.into_iter().enumerate() {
            let events = if mods == Modifiers::NONE { vec![] } else { vec![Event::ModifiersChanged(mods), runtime_key(Key::Tab, mods, true),
                runtime_key(Key::Tab, mods, false), Event::ModifiersChanged(Modifiers::NONE)] };
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                set_guide_sheet(ctx, &mut visible, &mut origin, visit, signal);
                let owns = guide_owns_frame(ctx, visible);
                assert_eq!(owns, step < 3);
                if owns { super::super::super::retire_root_return_events(ctx); }
                assert_eq!(take_scoped_press(ctx, if owns { None } else { route }), expected);
            });
            textures.finish(&mut out);
        }
        assert!(origin.is_none());
    }

    #[test]
    fn m46u_rapid_released_menu_taps_rearm_without_an_idle_frame() {
        let pair = MenuChords::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let route = Some((owner, &pair));
        let shift_ctrl = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        for (mods, expected) in [(Modifiers::SHIFT, Press::Guide), (shift_ctrl, Press::QuickAccess)] {
            for split_release in [false, true] {
                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let start = || [Event::ModifiersChanged(mods), runtime_key(Key::Tab, mods, true)];
                let end = || [runtime_key(Key::Tab, mods, false), Event::ModifiersChanged(Modifiers::NONE)];
                runtime_frame(&ctx, &mut textures, route, vec![], true, false);
                let mut first = start().to_vec();
                if !split_release {
                    first.extend(end());
                }
                assert_eq!(runtime_frame(&ctx, &mut textures, route, first, true, false).0, Some(expected));
                if split_release {
                    assert_eq!(runtime_frame(&ctx, &mut textures, route, end().to_vec(), true, false).0, None);
                }
                let (second, residual) = runtime_frame(
                    &ctx, &mut textures, route, start().into_iter().chain(end()).collect(), true, false);
                assert_eq!(second, Some(expected), "fresh tap immediately after real neutral: {expected:?}, split={split_release}");
                assert!(!residual.iter().any(|event| matches!(event, Event::Key { key: Key::Tab, pressed: true, .. })));
            }
        }
    }

    #[test]
    fn m46u_rapid_menu_taps_preserve_cancel_and_ambiguous_batch_fences() {
        let pair = MenuChords::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let new_owner = ScreenshotUiScope::synthetic(42, 1, Some(3));
        let old_route = Some((owner, &pair));
        let new_route = Some((new_owner, &pair));
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mods = Modifiers::SHIFT;
        let down = || runtime_key(Key::Tab, mods, true);
        let up = || runtime_key(Key::Tab, mods, false);
        let neutral = || Event::ModifiersChanged(Modifiers::NONE);
        let tap = || vec![Event::ModifiersChanged(mods), down(), up(), neutral()];
        runtime_frame(&ctx, &mut textures, old_route, vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, old_route,
            vec![Event::ModifiersChanged(mods), down()], true, false).0, Some(Press::Guide));

        // No physical release was delivered with the cancelled scope.
        let (lost, _) = runtime_frame(&ctx, &mut textures, None,
            vec![Event::WindowFocused(false)], false, false);
        assert_eq!(lost, None);
        assert_eq!(runtime_frame(&ctx, &mut textures, new_route,
            vec![Event::WindowFocused(true)], true, false).0, None);
        assert_eq!(runtime_frame(&ctx, &mut textures, new_route, vec![], true, false).0, None);
        let (stale, residual) = runtime_frame(&ctx, &mut textures, new_route, vec![down()], true, false);
        assert_eq!(stale, None);
        assert!(!residual.iter().any(|event| matches!(event, Event::Key { key: Key::Tab, pressed: true, .. })));
        runtime_frame(&ctx, &mut textures, new_route, vec![up(), neutral()], true, false);
        runtime_frame(&ctx, &mut textures, new_route, vec![], true, false);

        // Two fully separate edges in one ambiguous consumer pass still
        // cannot reserve two menus or fall through to the legacy shortcut.
        let mut ambiguous = tap();
        ambiguous.extend(tap());
        let (sent, residual) = runtime_frame(&ctx, &mut textures, new_route, ambiguous, true, false);
        assert_eq!(sent, None);
        assert!(!residual.iter().any(|event| matches!(event, Event::Key { key: Key::Tab, pressed: true, .. })));
    }

    #[test]
    fn m46u_later_modified_edge_cannot_use_earlier_neutral_to_rearm() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let pair = MenuChords::default().replaced(
            Which::Quick, Chord::new(Key::K, true, false, false)
        ).unwrap();
        let route = Some((owner, &pair));
        let mods = Modifiers::SHIFT;
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        let (sent, _) = runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::NONE),
            // ROOT can see a modified key snapshot even if the modifier
            // change itself was not included in this frame.
            runtime_key(Key::Tab, mods, true),
        ], true, false);
        assert_eq!(sent, Some(Press::Guide));
        let (sent, residual) = runtime_frame(&ctx, &mut textures, route, vec![
            runtime_key(Key::K, mods, true),
        ], true, false);
        assert_eq!(sent, None);
        assert!(!residual.iter().any(|event| matches!(event, Event::Key { key: Key::K, pressed: true, .. })));
    }

    #[test]
    fn w52_recording_chords_are_opt_in_distinct_and_do_not_become_raw_menu_presses() {
        let defaults = MenuChords::default();
        let wire = serde_json::to_value(&defaults).unwrap();
        assert!(wire.get("manual").is_none() && wire.get("recent").is_none());
        let old: MenuChords = serde_json::from_value(wire).unwrap();
        assert_eq!(old, defaults);
        let key = Chord::new(Key::R, true, true, false).unwrap();
        let configured = old.replaced(Which::Manual, Some(key.clone())).unwrap();
        assert_eq!(configured.get(Which::Manual).unwrap().recording_symbol(), Some('r'));
        for other in [Which::Guide, Which::Quick, Which::Recent] {
            assert!(configured.replaced(other, Some(key.clone())).is_none());
        }
        assert!(old.replaced(Which::Manual, Chord::new(Key::B, true, true, false)).is_none());
        assert!(old.replaced(Which::Recent, Chord::new(Key::R, false, true, false)).is_none());
        assert_eq!(configured.matches(Key::R, Modifiers {
            ctrl: true, shift: true, command: true, ..Modifiers::NONE
        }), None);
        assert_eq!(configured.replaced(Which::Manual, None), Some(old));
    }

    #[test]
    fn m52t_guide_release_batch_cannot_spend_recording_for_the_replacement_game() {
        use crate::bigpicture::{
            ReplayQueueIntent, ReplayQueueOwner, ReplayQueueTarget, recording_batch_entry_allowed,
            manual_clip_key::{ManualClipKey, Phase},
            quick_access::chord_bridge::ReplayGuardHold,
            system::recording::RecordingScope,
        };
        use std::time::{Duration, Instant};

        for (which, key) in [(Which::Recent, Key::R), (Which::Manual, Key::K)] {
            let manual = which == Which::Manual;
            let defaults = MenuChords::default();
            assert!(defaults.get(which).is_none());
            let pair = defaults.replaced(which, Chord::new(key, true, true, false)).unwrap();
            let mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
            assert_eq!(pair.matches_recording(key, mods), Some(which));
            assert_eq!(pair.matches(key, mods), None);

            let ctx = Context::default();
            let mut shown = false;
            let mut visit = None;
            let first = ReplayQueueTarget {
                scope: RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() },
                launch_epoch: 4, login_generation: 5, game_instance: 6,
            };
            // A relaunch of the same AppID must not inherit the old hold.
            let next = ReplayQueueTarget {
                scope: RecordingScope { session: 8, ..first.scope.clone() },
                game_instance: 7,
                ..first.clone()
            };
            let now = Instant::now();
            let later = now + Duration::from_millis(250);
            let expiry = now + Duration::from_secs(20);
            let mut segment = ManualClipKey::default();
            let mut queue = ReplayQueueOwner::default();
            let mut held = ReplayGuardHold::default();
            let original_intent = if manual {
                assert!(segment.phase(&first.scope, now, true, None).is_none());
                assert!(segment.arm(first.scope.clone(), now, expiry));
                ReplayQueueIntent::Manual(segment.phase(&first.scope, now, true, None).unwrap())
            } else { ReplayQueueIntent::Background };
            queue.publish_intent(Some(first.clone()), original_intent);
            let original = queue.guard_publication().unwrap();
            let old = queue.stamp_registered_key(original, manual, now).unwrap();
            held.taking(Some(original));

            let mut frame = |step| {
                let mut allowed = None;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 { return; }
                    match step {
                        0 => set_guide_sheet(ctx, &mut shown, &mut visit, 1, Some(true)),
                        1 => {
                            set_guide_sheet(ctx, &mut shown, &mut visit, 2, None);
                            set_guide_sheet(ctx, &mut shown, &mut visit, 2, Some(false));
                        }
                        _ => set_guide_sheet(ctx, &mut shown, &mut visit, 2, Some(false)),
                    }
                    // Explicitly model a ready gameplay witness and no other
                    // cover edge, so only the real Guide release frame fences it.
                    allowed = Some(recording_batch_entry_allowed(
                        !shown, false, guide_owns_frame(ctx, shown)));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                allowed.unwrap()
            };
            assert!(!frame(0));
            queue.publish(None);
            segment.retire();

            let start = if manual {
                assert!(segment.phase(&next.scope, later, true, None).is_none());
                assert!(segment.arm(next.scope.clone(), later, expiry));
                segment.phase(&next.scope, later, true, None)
            } else { None };
            queue.publish_intent(Some(next.clone()),
                start.map_or(ReplayQueueIntent::Background, ReplayQueueIntent::Manual));
            let publication = queue.guard_publication().unwrap();
            assert_ne!(publication, original);
            assert!(!queue.admit(&old, Some(&next), later));
            assert!(queue.stamp_registered_key(original, manual, later).is_none());
            assert!(queue.stamp_guard_hold(held.take(true).unwrap(), later).is_none());

            let closing = queue.stamp_registered_key(publication, manual, later).unwrap();
            assert!(!(frame(1) && queue.admit(&closing, Some(&next), later)),
                "same-frame Guide dismissal must consume the action batch");
            // Production drops the denied envelope, not a pending intent.
            let fresh_at = later + Duration::from_millis(250);
            assert!(frame(2), "duplicate release cannot fence a new physical edge");
            assert!(queue.stamp_registered_key(publication, !manual, fresh_at).is_none());
            let fresh = queue.stamp_registered_key(publication, manual, fresh_at).unwrap();
            assert!(queue.admit(&fresh, Some(&next), fresh_at));
            assert!(!queue.admit(&fresh, Some(&next), fresh_at));
            if let Some(start @ Phase::Start { segment: id }) = start {
                assert!(segment.spend(&next.scope, start, fresh_at, fresh_at, true, None));
                segment.start_result(&next.scope, id, Some(41));
                assert!(segment.phase(&next.scope, fresh_at, false, None).is_none());
                let stop = segment.phase(&next.scope, fresh_at, false, Some(41)).unwrap();
                queue.publish_intent(Some(next.clone()), ReplayQueueIntent::Manual(stop));
                let stop_pub = queue.guard_publication().unwrap();
                assert!(queue.stamp_registered_key(publication, true, fresh_at).is_none());
                assert!(queue.stamp_registered_key(stop_pub, false, fresh_at).is_none());
                let stop_at = fresh_at + Duration::from_millis(250);
                let stop_key = queue.stamp_registered_key(stop_pub, true, stop_at).unwrap();
                assert!(queue.admit(&stop_key, Some(&next), stop_at));
                assert!(segment.spend(&next.scope, stop, stop_at, stop_at, false, Some(41)));
                assert!(!queue.admit(&stop_key, Some(&next), stop_at));
            } else {
                assert!(!manual);
            }
        }
    }


    #[test]
    fn w52_recording_pad_cycle_skips_exit_and_reset_cancels_only_the_draft() {
        let scope = EditScope { owner: ScreenshotUiScope::synthetic(3, 2, Some(5)),
            visit: 4, opened: 7, viewport: ViewportId::ROOT };
        let mut draft = Draft::new(scope, Which::Recent, MenuChords::default(), 1);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..35 {
            draft.cycle_recording(true);
            assert!(seen.insert(draft.value.as_ref().unwrap().recording_symbol().unwrap()));
        }
        assert!(!seen.contains(&'b'));
        draft.cycle_recording(true);
        assert!(draft.value.is_none());
        draft.cycle_recording(false);
        assert!(draft.value.is_some());
        draft.reset();
        assert_eq!(draft.replacement(), Some(MenuChords::default()));
    }

    #[test]
    fn w52_runtime_hold_modal_and_binding_change_retire_old_and_new_keys() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let pair = MenuChords::default();
        let mut changed = pair.clone();
        changed.set(Which::Guide, Chord::new(Key::J, true, false, false));
        let old = |key| runtime_key(key, Modifiers::SHIFT, true);
        let release = || Event::ModifiersChanged(Modifiers::NONE);
        let route = Some((owner, &pair));
        let new = Some((owner, &changed));

        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        runtime_frame(&ctx, &mut textures, route, vec![Event::ModifiersChanged(Modifiers::SHIFT)], true, false);
        let blocked = runtime_frame(&ctx, &mut textures, None, vec![old(Key::J)], true, false);
        assert!(blocked.1.contains(&old(Key::J))); // the editor/game still owns its input
        // A new committed binding and a retired old Tab cannot become
        // either a menu press or the legacy shoulder when the editor closes.
        let (sent, remaining) = runtime_frame(&ctx, &mut textures, new, vec![old(Key::Tab), old(Key::J)], true, false);
        assert_eq!(sent, None);
        assert!(!remaining.iter().any(|event| matches!(event,
            Event::Key { key: Key::Tab | Key::J, pressed: true, .. })));
        runtime_frame(&ctx, &mut textures, new, vec![
            runtime_key(Key::Tab, Modifiers::SHIFT, false),
            runtime_key(Key::J, Modifiers::SHIFT, false), release()], true, false);
        runtime_frame(&ctx, &mut textures, new, vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, new, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), old(Key::J)], true, false).0, Some(Press::Guide));
    }

    #[test]
    fn w52_runtime_hold_focus_loss_without_release_waits_for_explicit_neutral() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let pair = MenuChords::default();
        let route = Some((owner, &pair));
        let tab = || runtime_key(Key::Tab, Modifiers::SHIFT, true);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), tab()], true, false).0, Some(Press::Guide));
        // The focus transition clears egui's held snapshot, but the hardware
        // release never made it to ROOT. A regained idle pass is not proof.
        let (sent, remaining) = runtime_frame(&ctx, &mut textures, route,
            vec![Event::WindowFocused(false), tab()], false, false);
        assert_eq!(sent, None);
        assert!(!remaining.iter().any(|event| matches!(event,
            Event::Key { key: Key::Tab, pressed: true, .. })));
        runtime_frame(&ctx, &mut textures, route, vec![Event::WindowFocused(true)], true, false);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        let (sent, remaining) = runtime_frame(&ctx, &mut textures, route, vec![tab()], true, false);
        assert_eq!(sent, None);
        assert!(!remaining.iter().any(|event| matches!(event,
            Event::Key { key: Key::Tab, pressed: true, .. })));
        runtime_frame(&ctx, &mut textures, route, vec![runtime_key(Key::Tab, Modifiers::SHIFT, false),
            Event::ModifiersChanged(Modifiers::NONE)], true, false);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), tab()], true, false).0, Some(Press::Guide));
    }

    #[test]
    fn w52_runtime_hold_guide_qam_and_competing_pad_spend_only_their_own_hold() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let owner = ScreenshotUiScope::synthetic(42, 1, Some(2));
        let base = MenuChords::default();
        let pair = base.replaced(Which::Guide, Chord::new(Key::J, true, false, false)).unwrap()
            .replaced(Which::Quick, Chord::new(Key::K, true, false, false)).unwrap();
        let route = Some((owner, &pair));
        let down = |key| runtime_key(key, Modifiers::SHIFT, true);
        let up = |key| runtime_key(key, Modifiers::SHIFT, false);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        // Real legacy QAM has precedence over the configured candidate and
        // still sees its key; a second configured candidate cannot reuse it.
        let (sent, remaining) = runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), down(Key::J),
            runtime_key(Key::F2, Modifiers::NONE, true)], true, false);
        assert_eq!(sent, None);
        assert!(remaining.iter().any(|event| matches!(event, Event::Key { key: Key::F2, .. })));
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![down(Key::K)], true, false).0, None);
        runtime_frame(&ctx, &mut textures, route, vec![up(Key::J), up(Key::K), Event::ModifiersChanged(Modifiers::NONE)], true, false);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        // A real pad/pointer batch defeats mapped Guide; reusing its hold to
        // trigger QAM later is also disallowed. A fresh hold may route QAM.
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), down(Key::J)], true, true).0, None);
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![down(Key::K)], true, false).0, None);
        runtime_frame(&ctx, &mut textures, route, vec![up(Key::J), up(Key::K), Event::ModifiersChanged(Modifiers::NONE)], true, false);
        runtime_frame(&ctx, &mut textures, route, vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![
            Event::ModifiersChanged(Modifiers::SHIFT), down(Key::K)], true, false).0, Some(Press::QuickAccess));
        assert_eq!(runtime_frame(&ctx, &mut textures, route, vec![down(Key::J)], true, false).0, None);
    }

    #[test]
    fn w52_fixed_action_chords_preserve_legacy_pair_and_contextual_overlay_share() {
        let defaults=MenuChords::default();
        let exit=Chord::new(Key::B,true,true,false).unwrap();
        let mods=Modifiers {shift:true,ctrl:true,command:true,..Modifiers::NONE};
        assert_eq!(fixed_action(Key::B,mods),Some(FixedAction::ExitBigPicture));
        assert_eq!(fixed_action(Key::B,Modifiers {command:false,..mods}),Some(FixedAction::ExitBigPicture));
        assert_eq!(fixed_action(Key::B,Modifiers {alt:true,..mods}),None);
        assert_eq!(fixed_action(Key::Escape,Modifiers::SHIFT),Some(FixedAction::ExitBigPicture));
        assert_eq!(fixed_action(Key::F12,Modifiers::NONE),Some(FixedAction::Screenshot));
        assert_eq!(fixed_action(Key::F12,Modifiers::SHIFT),None);
        assert_eq!(fixed_action(Key::Tab,Modifiers::SHIFT),None);
        assert!(defaults.replaced(Which::Guide,Some(exit.clone())).is_none());
        // Never silently default the unrelated user's existing shortcut.
        let mut legacy=defaults.clone();
        legacy.set(Which::Guide,Some(exit));
        assert!(legacy.valid());
        assert_eq!(legacy.matches(Key::B,mods),None);
        let cleared=legacy.replaced(Which::Guide,None).unwrap();
        assert_eq!(cleared.get(Which::Quick),defaults.get(Which::Quick));
        let rebound=cleared.replaced(Which::Guide,defaults.get(Which::Guide).cloned()).unwrap();
        assert_eq!(rebound,defaults);
        let reassigned=cleared.replaced(Which::Quick,defaults.get(Which::Guide).cloned()).unwrap();
        assert!(reassigned.get(Which::Guide).is_none());
        assert_eq!(reassigned.matches(Key::Tab,Modifiers::SHIFT),Some(Press::QuickAccess));
    }

    #[test]
    fn w52_capture_fixed_screenshot_never_dispatches_modal_close_or_repeat_only_new_press() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let key=|pressed,repeat| Event::Key {key:Key::F12,physical_key:None,pressed,repeat,modifiers:Modifiers::NONE};
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui| {
            let ctx=ui.ctx();
            let draft=Draft::new(EditScope{owner:ScreenshotUiScope::synthetic(11,12,Some(13)),
                visit:1,opened:2,viewport:ViewportId::ROOT},Which::Guide,MenuChords::default(),ctx.cumulative_frame_nr());
            store_draft(ctx,Some(draft));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            let ctx=ui.ctx();
            assert!(!direct_screenshot_edge(ctx));
            assert!(capture_external_screenshot(ctx)); // Sway producer without a key edge
            let mut active=draft(ctx).unwrap();
            assert_eq!(active.reserved,Some(FixedAction::Screenshot));
            assert_eq!(take_draft_edge(ctx,&mut active),DraftEdge::None);
            assert_eq!(active.reserved,Some(FixedAction::Screenshot));
            assert!(active.replacement().is_none());
            store_draft(ctx,None);
            ctx.input_mut(|i|i.events.push(key(true,false)));
            assert!(!direct_screenshot_edge(ctx));
            assert!(capture_external_screenshot(ctx));
        });
        textures.finish(&mut out);
        for event in [key(true,true),key(false,false)] {
            let mut out = ctx.run_ui(egui::RawInput {events:vec![event],..Default::default()},|ui| {
                assert!(!direct_screenshot_edge(ui.ctx()));
            });
            textures.finish(&mut out);
        }
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(true,false)],focused:false,..Default::default()},|ui| {
            assert!(!direct_screenshot_edge(ui.ctx()));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(false,false)],..Default::default()},|_| {});
        textures.finish(&mut out);
        let mut minimized = egui::RawInput {events:vec![key(true,false)],..Default::default()};
        minimized.viewports.entry(ViewportId::ROOT).or_default().minimized = Some(true);
        let mut out = ctx.run_ui(minimized,|ui| {
            assert!(!direct_screenshot_edge(ui.ctx()));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(false,false)],..Default::default()},|_| {});
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            assert!(direct_screenshot_edge(ui.ctx()));
            assert!(!capture_external_screenshot(ui.ctx()));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_direct_screenshot_edge_rejects_unfocused_and_focus_loss_batches() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let f12 = |pressed| Event::Key {
            key: Key::F12, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE,
        };
        let mut unfocused_viewport = egui::RawInput { events: vec![f12(true)], ..Default::default() };
        unfocused_viewport.viewports.entry(ViewportId::ROOT).or_default().focused = Some(false);
        let mut minimized_viewport = egui::RawInput { events: vec![f12(true)], ..Default::default() };
        minimized_viewport.viewports.entry(ViewportId::ROOT).or_default().minimized = Some(true);
        let secondary = ViewportId::from_hash_of("w53-direct-screenshot-secondary");
        let mut secondary_raw = egui::RawInput {
            viewport_id: secondary,
            events: vec![f12(true)],
            ..Default::default()
        };
        // As in the native backend, changing the active ID must also supply
        // that viewport's metadata. Keep the child and root in the map.
        secondary_raw.viewports.insert(secondary, egui::ViewportInfo {
            parent: Some(ViewportId::ROOT),
            focused: Some(true),
            ..Default::default()
        });
        secondary_raw.viewports.entry(ViewportId::ROOT).or_default().focused = Some(false);

        let mut check_edge = |raw: egui::RawInput, expected| {
            let viewport = raw.viewport_id;
            let mut observed = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() == 0 {
                    observed = Some((ctx.viewport_id(), direct_screenshot_edge(ctx)));
                }
            });
            textures.finish(&mut out);
            assert_eq!(observed, Some((viewport, expected)));
        };

        for raw in [
            egui::RawInput { events: vec![f12(true)], focused: false, ..Default::default() },
            unfocused_viewport,
            minimized_viewport,
            egui::RawInput {
                events: vec![Event::WindowFocused(false), f12(true), Event::WindowFocused(true)],
                focused: true,
                ..Default::default()
            },
            secondary_raw,
        ] {
            // The release belongs to the same viewport as the rejected edge.
            // Retain its metadata while replacing the per-frame events.
            let release = egui::RawInput { events: vec![f12(false)], ..raw.clone() };
            check_edge(raw, false);
            check_edge(release, false);
        }

        // Returning to ROOT must not dispatch an old edge. Only a fresh
        // press is accepted, not a held repeat or the release.
        check_edge(egui::RawInput::default(), false);
        check_edge(egui::RawInput { events: vec![f12(true)], ..Default::default() }, true);
        check_edge(egui::RawInput { events: vec![f12(true)], ..Default::default() }, false);
        check_edge(egui::RawInput { events: vec![f12(false)], ..Default::default() }, false);
    }

    #[test]
    fn w52_capture_exit_chord_owns_root_then_retires_release_and_repeats() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let key=|pressed,repeat| Event::Key {key:Key::B,physical_key:None,pressed,repeat,
            modifiers:Modifiers {shift:true,ctrl:true,command:true,..Modifiers::NONE}};
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui| {
            let ctx=ui.ctx();
            store_draft(ctx,Some(Draft::new(EditScope{owner:ScreenshotUiScope::synthetic(11,12,Some(13)),
                visit:1,opened:2,viewport:ViewportId::ROOT},Which::Guide,MenuChords::default(),ctx.cumulative_frame_nr())));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            let ctx=ui.ctx();
            assert!(!super::super::super::exit_shortcut(ctx));
            let mut active=draft(ctx).unwrap();
            assert_eq!(take_draft_edge(ctx,&mut active),DraftEdge::None);
            assert_eq!(active.reserved,Some(FixedAction::ExitBigPicture));
            assert!(active.replacement().is_none());
            store_draft(ctx,None);
            ctx.input_mut(|i|i.events.push(key(true,false)));
            assert!(!super::super::super::exit_shortcut(ctx));
        });
        textures.finish(&mut out);
        for event in [key(true,true),key(false,false)] {
            let mut out = ctx.run_ui(egui::RawInput {events:vec![event],..Default::default()},|ui| {
                assert!(!super::super::super::exit_shortcut(ui.ctx()));
            });
            textures.finish(&mut out);
        }
        let mut out = ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            assert!(super::super::super::exit_shortcut(ui.ctx()));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w50_menu_exact_modifier_and_single_new_edge() {
        let pair = MenuChords::default();
        let mut events = vec![edge(Key::Tab,true,true,false), edge(Key::Tab,false,false,false)];
        assert_eq!(take_events(&mut events,&pair),Some(Press::QuickAccess));
        assert_eq!(events,[edge(Key::Tab,false,false,false)]);
        let mut events = vec![edge(Key::Tab,true,false,false)];
        assert_eq!(take_events(&mut events,&pair),Some(Press::Guide));
        let mut events = vec![edge(Key::Tab,true,false,true)];
        assert_eq!(take_events(&mut events,&pair),None);
        assert!(events.is_empty());
        let mut events = vec![edge(Key::Tab,true,false,false),edge(Key::Tab,true,true,false)];
        assert_eq!(take_events(&mut events,&pair),None);
        assert!(events.is_empty());
        let mut events = vec![edge(Key::Tab,false,true,false),edge(Key::F2,false,false,false)];
        assert_eq!(take_events(&mut events,&pair),None);
        assert_eq!(events.len(),2);
    }

    #[test]
    fn w53_menu_chord_reports_only_its_accepted_edge_provenance() {
        let pair = MenuChords::default();
        let mut physical = edge(Key::Tab, true, false, false);
        if let Event::Key { physical_key, .. } = &mut physical {
            *physical_key = Some(Key::Tab);
        }
        let synthetic = edge(Key::Tab, true, false, false);
        let mut repeat = physical.clone();
        if let Event::Key { repeat, .. } = &mut repeat {
            *repeat = true;
        }
        let guide = |physical| Some(ScopedMenuPress { press: Press::Guide, physical });
        for (mut events, expected) in [
            (vec![physical.clone()], guide(true)),
            (vec![synthetic.clone(), repeat.clone()], guide(false)),
            (vec![repeat], None),
            (vec![synthetic, physical.clone()], None),
            (vec![physical, edge(Key::Escape, false, false, false)], None),
        ] {
            assert_eq!(take_events_with_source(&mut events, &pair), expected);
            assert!(!events.iter().any(|event| matches!(event, Event::Key { key: Key::Tab, .. })));
        }
    }

    #[test]
    fn w50_menu_root_gate_leaves_editor_events_and_consumes_exact_admitted_chord() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let original=edge(Key::Tab,true,true,false);
        let pair=MenuChords::default();
        let mut out=ctx.run_ui(egui::RawInput { events:vec![original.clone()],..Default::default() },|ui| {
            assert_eq!(take_press(ui.ctx(),&pair,false),None);
            assert!(ui.input(|i|i.events.contains(&original)));
            assert_eq!(take_press(ui.ctx(),&pair,true),Some(Press::QuickAccess));
            assert!(!ui.input(|i|i.events.contains(&original)));
            assert_eq!(take_press(ui.ctx(),&pair,true),None);
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput { events:vec![Event::WindowFocused(false),
            original.clone(),Event::WindowFocused(true)],..Default::default() },|ui| {
            assert_eq!(take_press(ui.ctx(),&pair,true),None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m29v_guide_sheet_direct_clear_and_modal_cover_retire_visit_and_frame_ownership() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pair = MenuChords::default().replaced(Which::Guide, Chord::new(Key::M, true, true, false)).unwrap();
        let mut shown = false;
        let mut visit = None;
        for step in 0..5 {
            let mut out = ctx.run_ui(egui::RawInput { events: vec![edge(Key::M, true, true, false)], ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                match step {
                    0 => { set_guide_sheet(ctx, &mut shown, &mut visit, 7, Some(true)); assert!(shown); }
                    1 => { clear_guide_visit(&mut shown, &mut visit); assert!(!shown && visit.is_none()); }
                    2 => { set_guide_sheet(ctx, &mut shown, &mut visit, 8, Some(true)); assert!(shown); }
                    3 => {
                        retire_covered_guide(ctx, &mut shown, &mut visit, 8, true);
                        assert!(!shown && visit.is_none());
                        assert!(guide_owns_frame(ctx, shown));
                        retire_covered_guide(ctx, &mut shown, &mut visit, 8, false);
                        assert!(guide_owns_frame(ctx, shown));
                    }
                    _ => { assert!(!guide_owns_frame(ctx, shown)); }
                }
                if guide_owns_frame(ctx, shown) {
                    super::super::super::retire_root_return_events(ctx);
                    assert_eq!(take_press(ctx, &pair, true), None);
                }
            });
            textures.finish(&mut out);
        }
        assert!(visit.is_none());
    }

    #[test]
    fn m22_guide_close_and_duplicate_release_do_not_replay_remapped_menu() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let pair = MenuChords::default().replaced(Which::Guide, Chord::new(Key::M, true, true, false)).unwrap();
        let rebound = edge(Key::M, true, true, false);
        let mut visible = false;
        let mut origin = None;
        for step in 0..5 {
            let mut released = rebound.clone();
            if let Event::Key { pressed, .. } = &mut released { *pressed = false; }
            let mut out = ctx.run_ui(egui::RawInput { events: vec![released, rebound.clone()], ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                let visit = if step == 0 { 7 } else { 8 };
                let signal = match step { 0 => Some(true), 1 | 2 => None, _ => Some(false) };
                set_guide_sheet(ctx, &mut visible, &mut origin, visit, signal);
                let owned = guide_owns_frame(ctx, visible);
                assert_eq!(owned, matches!(step, 0 | 1 | 3));
                assert_eq!(visible, step == 0);
                if owned { super::super::super::retire_root_return_events(ctx); }
                assert_eq!(take_press(ctx, &pair, true), (!owned).then_some(Press::Guide));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w50_menu_modal_close_fences_the_same_root_frame() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let mut first=ctx.run_ui(egui::RawInput::default(),|ui|{
            if ui.ctx().current_pass_index()!=0 { return; }
            assert!(!modal_fenced(ui.ctx()));
            let opened_draft=Draft::new(EditScope{owner:ScreenshotUiScope::synthetic(11,12,Some(13)),
                visit:14,opened:15,viewport:ViewportId::ROOT},Which::Guide,MenuChords::default(),
                ui.ctx().cumulative_frame_nr());
            store_draft(ui.ctx(),Some(opened_draft));
            assert!(modal_fenced(ui.ctx()));
            store_draft(ui.ctx(),None);
            assert!(modal_fenced(ui.ctx())); // same-frame Back/click cannot reach lower rail/card
            assert!(draft(ui.ctx()).is_none());
        });
        textures.finish(&mut first);
        let mut next=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(!modal_fenced(ui.ctx()));
        });
        textures.finish(&mut next);
    }

    fn w52_open_draft(ctx: &Context, textures: &mut FrameTextures) -> EditScope {
        let scope = EditScope {
            owner: ScreenshotUiScope::synthetic(11, 12, Some(13)),
            visit: 14,
            opened: 15,
            viewport: ViewportId::ROOT,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() == 0 {
                store_draft(ctx, Some(Draft::new(
                    scope, Which::Guide, MenuChords::default(), ctx.cumulative_frame_nr(),
                )));
            }
        });
        textures.finish(&mut out);
        scope
    }

    #[test]
    fn w52_escape_cancels_shortcut_modal_even_with_competing_input() {
        for competing_pad in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let scope = w52_open_draft(&ctx, &mut textures);
            let mut events = vec![edge(Key::Escape, false, false, false)];
            if !competing_pad {
                events.push(edge(Key::Enter, false, false, false));
            }
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                assert!(retain_draft(ctx, Some(scope)));
                if competing_pad { queue_draft_pad(ctx, DraftEdge::Confirm); }
                let mut current = draft(ctx).unwrap();
                assert_eq!(take_draft_edge(ctx, &mut current), DraftEdge::Cancel);
                assert_eq!(current.replacement(), Some(MenuChords::default()));
                assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { .. }))));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_retired_shortcut_modal_drains_its_batch_without_replaying_into_root() {
        for focus_lost in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let scope = w52_open_draft(&ctx, &mut textures);
            let guide = edge(Key::Tab, true, false, false);
            let pointer = Event::PointerMoved(egui::pos2(30.0, 30.0));
            let mut events = vec![guide, Event::Text("fixture".into()), pointer.clone()];
            if focus_lost { events.push(Event::WindowFocused(false)); }
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                if focus_lost {
                    assert!(!retain_draft(ctx, Some(scope)));
                } else {
                    // Production shortcut editor drops the draft before
                    // capture when its displayed binding becomes stale.
                    store_draft(ctx, None);
                }
                assert!(draft(ctx).is_none());
                assert!(modal_fenced(ctx));
                assert_eq!(take_press(ctx, &MenuChords::default(), true), None);
                ctx.input(|i| {
                    assert!(i.events.contains(&pointer));
                    assert!(!i.events.iter().any(|e| matches!(e, Event::Key { .. } | Event::Text(_))));
                });
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_menu_chord_yields_to_root_back_or_other_menu_key_in_the_same_pass() {
        let pair = MenuChords::default();
        for (key, inherited) in [
            (Key::Escape, Press::B),
            (Key::Home, Press::Guide),
            (Key::F2, Press::QuickAccess),
            (Key::F1, Press::Start),
            (Key::M, Press::Start),
        ] {
            for chord_first in [false, true] {
                let ctx = Context::default();
                let mut textures = FrameTextures::default();
                let configured = edge(Key::Tab, true, true, false);
                let mut events = vec![edge(key, false, false, false), configured.clone()];
                if chord_first {
                    events.reverse();
                }
                let mut competing = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 {
                        return;
                    }
                    assert_eq!(take_press(ctx, &pair, true), None);
                    assert!(!ctx.input(|i| i.events.contains(&configured)));
                    assert_eq!(super::super::keyboard(ctx, false), vec![inherited]);
                });
                textures.finish(&mut competing);

                let up = Event::Key {
                    key: Key::Tab, physical_key: None, pressed: false, repeat: false,
                    modifiers: Modifiers::NONE,
                };
                let mut fresh = ctx.run_ui(egui::RawInput {
                    events: vec![up, configured],
                    ..Default::default()
                }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() != 0 {
                        return;
                    }
                    assert_eq!(take_press(ctx, &pair, true), Some(Press::QuickAccess));
                    assert_eq!(take_press(ctx, &pair, true), None);
                    assert!(super::super::keyboard(ctx, false).is_empty());
                });
                textures.finish(&mut fresh);
            }
        }
    }

    #[test]
    fn w52_duplicate_shortcut_releases_cannot_open_root_drawer() {
        let pair = MenuChords::default();
        let release = Event::Key {
            key: Key::Tab, physical_key: None, pressed: false, repeat: false,
            modifiers: Modifiers::SHIFT,
        };
        let mut events = vec![edge(Key::Tab, true, false, false), release.clone(), release.clone()];
        assert_eq!(take_events(&mut events, &pair), Some(Press::Guide));
        assert_eq!(events, [release.clone(), release]);
        assert_eq!(take_events(&mut events, &pair), None);
    }

    #[test]
    fn w50_menu_rebind_unbind_reset_and_conflict_never_change_original() {
        let pair = MenuChords::default();
        let mut draft = Draft::new(EditScope { owner: ScreenshotUiScope::synthetic(11,12,Some(13)),
            visit: 14, opened: 15, viewport: ViewportId::ROOT }, Which::Guide, pair.clone(), 1);
        draft.update(pair.get(Which::Quick).cloned());
        assert!(draft.conflict && draft.replacement().is_none());
        draft.update(Chord::new(Key::M,true,true,false));
        let rebound = draft.replacement().unwrap();
        assert_eq!(rebound.get(Which::Guide).unwrap().label(),"Shift+Ctrl+M");
        assert_eq!(pair.get(Which::Guide).unwrap().label(),"Shift+Tab");
        draft.update(None); assert!(draft.replacement().unwrap().get(Which::Guide).is_none());
        draft.reset(); assert_eq!(draft.replacement(),Some(pair));
        assert!(Chord::new(Key::F2,true,false,false).is_none());
        assert!(Chord::new(Key::Tab,false,false,true).is_none());
        assert!(Chord::new(Key::A,false,false,false).is_none());
    }

    #[test]
    fn m27a_recording_capture_reports_system_conflicts_and_distinguishes_modifiers() {
        let scope = EditScope {
            owner: ScreenshotUiScope::synthetic(21, 3, Some(4)),
            visit: 7, opened: 8, viewport: ViewportId::ROOT,
        };
        let key = |key, shift, ctrl, alt| Event::Key {
            key, physical_key: None, pressed: true, repeat: false,
            modifiers: Modifiers { shift, ctrl, alt, command: ctrl, ..Modifiers::NONE },
        };
        let release = |key| Event::Key {
            key, physical_key: None, pressed: false, repeat: false,
            modifiers: Modifiers::NONE,
        };
        // Rebind Guide away from Shift+Tab so Shift+Tab tests the fixed
        // gameplay overlay fallback, while Guide holds Shift+R (same key as
        // recording Shift+Ctrl+R with a different modifier set).
        let base = MenuChords::default()
            .replaced(Which::Guide, Chord::new(Key::R, true, false, false)).unwrap();
        assert_eq!(fixed_action(Key::Tab, Modifiers::SHIFT), None);
        assert_eq!(recording_system_conflict(Key::Tab, Modifiers::SHIFT), Some(FixedAction::InGameOverlay));

        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut draft = Draft::new(scope, Which::Manual, base.clone(), 0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);

        // System combinations during recording capture report explicit conflicts.
        for (k, shift, ctrl, alt, expected) in [
            (Key::F12, false, false, false, FixedAction::Screenshot),
            (Key::B, true, true, false, FixedAction::ExitBigPicture),
            (Key::Escape, true, false, false, FixedAction::ExitBigPicture),
            (Key::Tab, true, false, false, FixedAction::InGameOverlay),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { events: vec![key(k, shift, ctrl, alt)], ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                assert_eq!(take_draft_edge(ctx, &mut draft), DraftEdge::None);
                assert_eq!(draft.reserved, Some(expected));
                assert!(draft.conflict && !draft.invalid);
                assert!(draft.replacement().is_none());
            });
            textures.finish(&mut out);
            // egui derives Event::Key.repeat from keys_down across frames;
            // release each physical key before reusing it with other modifiers.
            let mut out = ctx.run_ui(egui::RawInput { events: vec![release(k)], ..Default::default() }, |_| {});
            textures.finish(&mut out);
        }

        // Same key with different modifiers: Shift+R collides with Guide,
        // while Ctrl+R, Alt+R, Shift+Ctrl+Alt+R, bare R, Shift+F12, and
        // Ctrl+Shift+Esc are invalid (not falsely mapped to system/valid chords).
        let mut out = ctx.run_ui(egui::RawInput { events: vec![key(Key::R, true, false, false)], ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert_eq!(take_draft_edge(ctx, &mut draft), DraftEdge::None);
            assert!(draft.conflict && draft.reserved.is_none() && !draft.invalid);
            assert!(draft.replacement().is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { events: vec![release(Key::R)], ..Default::default() }, |_| {});
        textures.finish(&mut out);

        for (k, shift, ctrl, alt) in [
            (Key::R, false, true, false),
            (Key::R, false, false, true),
            (Key::R, true, true, true),
            (Key::R, false, false, false),
            (Key::F12, true, false, false),
            (Key::Escape, true, true, false),
            (Key::B, false, true, false),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { events: vec![key(k, shift, ctrl, alt)], ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                assert_eq!(take_draft_edge(ctx, &mut draft), DraftEdge::None);
                assert!(draft.invalid && !draft.conflict && draft.reserved.is_none());
                assert!(draft.replacement().is_none());
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput { events: vec![release(k)], ..Default::default() }, |_| {});
            textures.finish(&mut out);
        }

        // Shift+Ctrl+R coexists cleanly with Guide = Shift+R because modifiers differ.
        let mut out = ctx.run_ui(egui::RawInput { events: vec![key(Key::R, true, true, false)], ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert_eq!(take_draft_edge(ctx, &mut draft), DraftEdge::None);
            assert!(!draft.invalid && !draft.conflict && draft.reserved.is_none());
            let committed = draft.replacement().unwrap();
            let shift_ctrl = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
            assert_eq!(committed.matches(Key::R, Modifiers::SHIFT), Some(Press::Guide));
            assert_eq!(committed.matches(Key::R, shift_ctrl), None);
            assert_eq!(committed.matches_recording(Key::R, shift_ctrl), Some(Which::Manual));
            assert_eq!(committed.matches_recording(Key::R, Modifiers::SHIFT), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m27a_recording_modal_fences_self_trigger_and_retires_held_chord_on_disconnect() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let owner = ScreenshotUiScope::synthetic(55, 2, Some(3));
        let scope = EditScope { owner, visit: 9, opened: 10, viewport: ViewportId::ROOT };
        let pair = MenuChords::default()
            .replaced(Which::Manual, Chord::new(Key::R, true, true, false)).unwrap();
        let shift_ctrl = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let rec_down = || runtime_key(Key::R, shift_ctrl, true);
        let rec_up = || runtime_key(Key::R, shift_ctrl, false);

        // Open capture on Manual while Manual is already bound to Shift+Ctrl+R.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            store_draft(ctx, Some(Draft::new(scope, Which::Manual, pair.clone(), ctx.cumulative_frame_nr())));
        });
        textures.finish(&mut out);

        // While modal is open, pressing the already-bound recording chord is
        // owned by capture and never triggers menu/screenshot/exit routes.
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![Event::ModifiersChanged(shift_ctrl), rec_down()],
            ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert!(retain_draft(ctx, Some(scope)));
            assert!(modal_fenced(ctx));
            assert_eq!(take_scoped_press(ctx, None), None);
            let mut active = draft(ctx).unwrap();
            assert_eq!(take_draft_edge(ctx, &mut active), DraftEdge::None);
            assert_eq!(active.replacement(), Some(pair.clone()));
            store_draft(ctx, Some(active));
        });
        textures.finish(&mut out);

        // Focus loss / disconnect closes the modal, drains the batch, and
        // retires the held recording chord across return to ROOT until neutral.
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![rec_down()],
            focused: false,
            ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() != 0 { return; }
            assert!(!retain_draft(ctx, Some(scope)));
            assert!(draft(ctx).is_none());
            assert!(modal_fenced(ctx));
            assert_eq!(take_scoped_press(ctx, Some((owner, &pair))), None);
            assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { .. }))));
        });
        textures.finish(&mut out);

        // Regained focus without an explicit neutral modifier release keeps
        // the held recording chord retired from ROOT events.
        let (sent, remaining) = runtime_frame(&ctx, &mut textures, Some((owner, &pair)), vec![rec_down()], true, false);
        assert_eq!(sent, None);
        assert!(!remaining.iter().any(|e| matches!(e, Event::Key { key: Key::R, pressed: true, .. })));

        // Explicit release + quiet frame clears the retired hold.
        runtime_frame(&ctx, &mut textures, Some((owner, &pair)), vec![rec_up(), Event::ModifiersChanged(Modifiers::NONE)], true, false);
        runtime_frame(&ctx, &mut textures, Some((owner, &pair)), vec![], true, false);
        assert_eq!(runtime_frame(&ctx, &mut textures, Some((owner, &pair)), vec![
            Event::ModifiersChanged(Modifiers::SHIFT), runtime_key(Key::Tab, Modifiers::SHIFT, true)
        ], true, false).0, Some(Press::Guide));
    }
}
