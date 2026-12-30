//! Launcher-only shortcut value, exact event admission, and scoped edit state.
use egui::{Context, Event, Id, Key, Modifiers, ViewportId};
use serde::{Deserialize, Serialize};
use crate::app::ScreenshotUiScope;
use super::Press;

/// Fixed ROOT actions that overlap the launcher capture surface. Gameplay
/// Shift+Tab overlay and Ctrl+Shift+Tab cycling have a separate foreground
/// owner and are intentionally not reservations of the launcher menu pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FixedAction { Screenshot, ExitBigPicture }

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
pub(crate) enum Which { Guide, Quick }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MenuChords {
    guide: Option<Chord>,
    quick: Option<Chord>,
}

impl Default for MenuChords {
    fn default() -> Self {
        Self {
            guide: Chord::new(Key::Tab, true, false, false),
            quick: Chord::new(Key::Tab, true, true, false),
        }
    }
}

impl MenuChords {
    pub(crate) fn get(&self, which: Which) -> Option<&Chord> {
        match which { Which::Guide => self.guide.as_ref(), Which::Quick => self.quick.as_ref() }
    }
    pub(crate) fn set(&mut self, which: Which, value: Option<Chord>) {
        match which { Which::Guide => self.guide = value, Which::Quick => self.quick = value }
    }
    pub(crate) fn valid(&self) -> bool {
        self.guide.as_ref().is_none_or(Chord::valid) && self.quick.as_ref().is_none_or(Chord::valid)
            && !(self.guide.is_some() && self.guide == self.quick)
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

pub(crate) fn guide_owns_frame(ctx: &Context, shown: bool) -> bool {
    ctx.viewport_id() == ViewportId::ROOT && (shown || {
        let frame = ctx.cumulative_frame_nr();
        ctx.data(|d| d.get_temp::<u64>(guide_closed_id()) == Some(frame))
    })
}

// Invoke solely at the real foreground launcher root dispatch after all
// text/OSK/modal/quick-chat shields, never at shared widget keyboard helpers.
pub(crate) fn take_press(ctx: &Context, pair: &MenuChords, allowed: bool) -> Option<Press> {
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
        take_events(&mut i.events, pair)
    })
}

fn take_events(events: &mut Vec<Event>, pair: &MenuChords) -> Option<Press> {
    let mut accepted = None;
    let mut count = 0;
    events.retain(|e| {
        let Event::Key { key, pressed: true, repeat, modifiers, .. } = e else { return true };
        let Some(press) = pair.matches(*key, *modifiers) else { return true; };
        if !*repeat { count += 1; accepted = Some(press); }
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
    pad: Option<(u64,DraftEdge)>,
}

impl Draft {
    pub(crate) fn new(scope: EditScope, which: Which, initial: MenuChords, frame: u64) -> Self {
        let value = initial.get(which).cloned();
        let reserved = value.as_ref().and_then(Chord::fixed_conflict);
        let conflict = initial.replaced(which, value.clone()).is_none();
        Self { scope, which, initial, value, frame, conflict, reserved, invalid: false, pad: None }
    }
    pub(crate) fn update(&mut self, value: Option<Chord>) {
        self.reserved = value.as_ref().and_then(Chord::fixed_conflict);
        self.conflict = self.initial.replaced(self.which, value.clone()).is_none();
        self.invalid = false;
        self.value = value;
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
pub(crate) enum DraftEdge { None, Cancel, Confirm }

fn draft_id(ctx: &Context) -> Id { Id::unique(("w50-menu-chord-edit", ctx.viewport_id())) }
pub(crate) fn draft(ctx: &Context) -> Option<Draft> {
    let id = draft_id(ctx); ctx.data(|d| d.get_temp(id))
}
pub(crate) fn store_draft(ctx: &Context, draft: Option<Draft>) {
    let id = draft_id(ctx);
    let closed = id.with("closed-frame");
    let frame = ctx.cumulative_frame_nr();
    let retired = ctx.data_mut(|d| {
        if let Some(draft) = draft {
            d.insert_temp(id, draft);
            false
        } else {
            let retired = d.get_temp::<Draft>(id).is_some();
            if retired { d.insert_temp(closed, frame); }
            d.remove::<Draft>(id);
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
    if let Some(mut active)=draft(ctx) {
        active.reserved=Some(FixedAction::Screenshot);
        active.conflict=true;
        active.invalid=false;
        store_draft(ctx,Some(active));
        ctx.request_repaint();
    }
    true
}

/// Direct fallback screenshot edge. Modal capture (including its close
/// frame) owns the key. The held/repeated or released edge after closing
/// never triggers a screenshot; a new bare F12 press behaves as before.
pub(crate) fn direct_screenshot_edge(ctx: &Context) -> bool {
    !modal_fenced(ctx) && !ctx.egui_wants_keyboard_input()
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && ctx.input(|i| i.events.iter().any(|event| matches!(event,
            Event::Key {key, pressed:true, repeat:false, modifiers, ..}
                if fixed_action(*key,*modifiers)==Some(FixedAction::Screenshot))))
}

/// True only while the real settings visit still owns this modal. The ROOT
/// dispatcher must withhold ordinary key navigation when this returns true.
pub(crate) fn retain_draft(ctx: &Context, expected: Option<EditScope>) -> bool {
    let Some(current) = draft(ctx) else { return false };
    if expected != Some(current.scope) || ctx.viewport_id() != ViewportId::ROOT
        || ctx.input(|i|i.events.iter().any(|e|matches!(e,Event::WindowFocused(false))))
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
        current.pad = Some((frame,edge));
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
    let pad = draft.pad.take().filter(|(at,_)|*at==frame).map(|(_,e)|e);
    // Cancel is safe even when another input owner in this batch would
    // make confirmation ambiguous. Treat fresh bare Escape like pad Back.
    if pad == Some(DraftEdge::Cancel)
        || edges.contains(&(Key::Escape, Modifiers::NONE))
    {
        return DraftEdge::Cancel;
    }
    if edges.is_empty() { return pad.unwrap_or(DraftEdge::None); }
    if edges.len() != 1 || pad.is_some() { return DraftEdge::None; }
    let (key, mods) = edges[0];
    if mods == Modifiers::NONE && key == Key::Enter { return DraftEdge::Confirm; }
    if let Some(value) = Chord::from_edge(key, mods) {
        draft.update(Some(value));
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
    fn edge(key: Key, shift: bool, ctrl: bool, repeat: bool) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat,
            modifiers: Modifiers { shift, ctrl, command: ctrl, ..Modifiers::NONE } }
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
        let key=|pressed,repeat| Event::Key {key:Key::F12,physical_key:None,pressed,repeat,modifiers:Modifiers::NONE};
        ctx.run_ui(egui::RawInput::default(),|ui| {
            let ctx=ui.ctx();
            let draft=Draft::new(EditScope{owner:ScreenshotUiScope::synthetic(11,12,Some(13)),
                visit:1,opened:2,viewport:ViewportId::ROOT},Which::Guide,MenuChords::default(),ctx.cumulative_frame_nr());
            store_draft(ctx,Some(draft));
        }).textures_delta.clear();
        ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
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
        }).textures_delta.clear();
        for event in [key(true,true),key(false,false)] {
            ctx.run_ui(egui::RawInput {events:vec![event],..Default::default()},|ui| {
                assert!(!direct_screenshot_edge(ui.ctx()));
            }).textures_delta.clear();
        }
        ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            assert!(direct_screenshot_edge(ui.ctx()));
            assert!(!capture_external_screenshot(ui.ctx()));
        }).textures_delta.clear();
    }

    #[test]
    fn w52_capture_exit_chord_owns_root_then_retires_release_and_repeats() {
        let ctx=Context::default();
        let key=|pressed,repeat| Event::Key {key:Key::B,physical_key:None,pressed,repeat,
            modifiers:Modifiers {shift:true,ctrl:true,command:true,..Modifiers::NONE}};
        ctx.run_ui(egui::RawInput::default(),|ui| {
            let ctx=ui.ctx();
            store_draft(ctx,Some(Draft::new(EditScope{owner:ScreenshotUiScope::synthetic(11,12,Some(13)),
                visit:1,opened:2,viewport:ViewportId::ROOT},Which::Guide,MenuChords::default(),ctx.cumulative_frame_nr())));
        }).textures_delta.clear();
        ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            let ctx=ui.ctx();
            assert!(!super::super::super::exit_shortcut(ctx));
            let mut active=draft(ctx).unwrap();
            assert_eq!(take_draft_edge(ctx,&mut active),DraftEdge::None);
            assert_eq!(active.reserved,Some(FixedAction::ExitBigPicture));
            assert!(active.replacement().is_none());
            store_draft(ctx,None);
            ctx.input_mut(|i|i.events.push(key(true,false)));
            assert!(!super::super::super::exit_shortcut(ctx));
        }).textures_delta.clear();
        for event in [key(true,true),key(false,false)] {
            ctx.run_ui(egui::RawInput {events:vec![event],..Default::default()},|ui| {
                assert!(!super::super::super::exit_shortcut(ui.ctx()));
            }).textures_delta.clear();
        }
        ctx.run_ui(egui::RawInput {events:vec![key(true,false)],..Default::default()},|ui| {
            assert!(super::super::super::exit_shortcut(ui.ctx()));
        }).textures_delta.clear();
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
    fn w50_menu_root_gate_leaves_editor_events_and_consumes_exact_admitted_chord() {
        let ctx=Context::default();
        let original=edge(Key::Tab,true,true,false);
        let pair=MenuChords::default();
        let mut out=ctx.run_ui(egui::RawInput { events:vec![original.clone()],..Default::default() },|ui| {
            assert_eq!(take_press(ui.ctx(),&pair,false),None);
            assert!(ui.input(|i|i.events.contains(&original)));
            assert_eq!(take_press(ui.ctx(),&pair,true),Some(Press::QuickAccess));
            assert!(!ui.input(|i|i.events.contains(&original)));
            assert_eq!(take_press(ui.ctx(),&pair,true),None);
        });
        out.textures_delta.clear();
        let mut out=ctx.run_ui(egui::RawInput { events:vec![Event::WindowFocused(false),
            original.clone(),Event::WindowFocused(true)],..Default::default() },|ui| {
            assert_eq!(take_press(ui.ctx(),&pair,true),None);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn m22_guide_close_and_duplicate_release_do_not_replay_remapped_menu() {
        let ctx = Context::default();
        let pair = MenuChords::default().replaced(Which::Guide, Chord::new(Key::M, true, true, false)).unwrap();
        let rebound = edge(Key::M, true, true, false);
        let mut visible = false;
        let mut origin = None;
        for step in 0..5 {
            let mut released = rebound.clone();
            if let Event::Key { pressed, .. } = &mut released { *pressed = false; }
            ctx.run_ui(egui::RawInput { events: vec![released, rebound.clone()], ..Default::default() }, |ui| {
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
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w50_menu_modal_close_fences_the_same_root_frame() {
        let ctx=Context::default();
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
        first.textures_delta.clear();
        let mut next=ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(!modal_fenced(ui.ctx()));
        });
        next.textures_delta.clear();
    }

    fn w52_open_draft(ctx: &Context) -> EditScope {
        let scope = EditScope {
            owner: ScreenshotUiScope::synthetic(11, 12, Some(13)),
            visit: 14,
            opened: 15,
            viewport: ViewportId::ROOT,
        };
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() == 0 {
                store_draft(ctx, Some(Draft::new(
                    scope, Which::Guide, MenuChords::default(), ctx.cumulative_frame_nr(),
                )));
            }
        }).textures_delta.clear();
        scope
    }

    #[test]
    fn w52_escape_cancels_shortcut_modal_even_with_competing_input() {
        for competing_pad in [false, true] {
            let ctx = Context::default();
            let scope = w52_open_draft(&ctx);
            let mut events = vec![edge(Key::Escape, false, false, false)];
            if !competing_pad {
                events.push(edge(Key::Enter, false, false, false));
            }
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if ctx.current_pass_index() != 0 { return; }
                assert!(retain_draft(ctx, Some(scope)));
                if competing_pad { queue_draft_pad(ctx, DraftEdge::Confirm); }
                let mut current = draft(ctx).unwrap();
                assert_eq!(take_draft_edge(ctx, &mut current), DraftEdge::Cancel);
                assert_eq!(current.replacement(), Some(MenuChords::default()));
                assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { .. }))));
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52_retired_shortcut_modal_drains_its_batch_without_replaying_into_root() {
        for focus_lost in [false, true] {
            let ctx = Context::default();
            let scope = w52_open_draft(&ctx);
            let guide = edge(Key::Tab, true, false, false);
            let pointer = Event::PointerMoved(egui::pos2(30.0, 30.0));
            let mut events = vec![guide, Event::Text("fixture".into()), pointer.clone()];
            if focus_lost { events.push(Event::WindowFocused(false)); }
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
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
            }).textures_delta.clear();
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
                competing.textures_delta.clear();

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
                fresh.textures_delta.clear();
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
}
