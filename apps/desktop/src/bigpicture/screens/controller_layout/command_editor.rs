//! Native ordinary command draft: no storage, device or runtime operations.
//! Every transition yields a typed proposal; only the owning ConfigReview
//! may compare/write the exact scope after explicit Save.
use client::pads::{NativeActivator, NativeCommand, NativeCommandEdit, NativeCommandProgram,
    NativeTarget, MAX_NATIVE_COMMANDS, MAX_NATIVE_SUBCOMMANDS};
use i18n::t;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Slot { New, Main(u32), AddSub(u32), Sub(u32, usize) }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Page { List, Discard, Main(u32), Sub(u32, NativeTarget), Target(Slot), Activator(u32), Timing(u32) }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Row {
    Main(u32), AddMain, Inherit, Unbound, Save, Cancel,
    EditTarget(Slot), EditActivator(u32), EditTiming(u32), OpenSub(u32,usize),
    AddSub(u32), RemoveMain(u32), RemoveSub(u32,usize),
    MoveMain(u32,bool), MoveSub(u32,usize,bool),
    ChooseTarget(NativeTarget), ChooseActivator(NativeActivator), ChooseTiming(u16), Back,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Decision { Continue, Cancel, Unchanged, Save(NativeCommandEdit) }

pub(super) struct Draft {
    original: NativeCommandEdit,
    edit: NativeCommandEdit,
    // Non-program fallback preserved when all commands are removed from a draft.
    empty_edit: NativeCommandEdit,
    // Draft-local values, keyed by stable command ID and activation kind.
    // Switching kinds must not reset a previously configured duration.
    remembered_timings: Vec<(u32, NativeActivator)>,
    page: Page,
    focus: Option<Row>,
    painted_list_focus: Option<Row>,
    painted_surface_focus: Option<Row>,
    compact_status_surface: Option<bool>,
    discard_restore: Option<Row>,
    // A just-reached movement boundary remains a stable inert row until
    // leaving this subpage. The opposite direction needs deliberate navigation.
    movement_boundary: Option<Row>,
    save_failed: bool,
    revision: u64,
    next_id: u32,
    before_first_paint: bool,
    armed: bool,
}

// Native A/B are the existing XInput face masks in the editor's already
// sampled live roster. Check both raw and layout-projected values so either
// confirm/back assignment drains on a replacement page.
pub(super) fn face_neutral(states: impl IntoIterator<Item=(u16,u16)>) -> bool {
    const FACE_CONFIRM_OR_BACK:u16=0x1000|0x2000;
    states.into_iter().all(|(raw,mapped)|(raw|mapped)&FACE_CONFIRM_OR_BACK==0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InputPass { Live, Repeated, Unfocused }

// egui-winit emits Touch(Cancel) immediately followed by PointerGone for
// the projected touch, without a PointerButton release. PointerGone alone
// also comes from a real mouse leaving the viewport, and is not cancellation.
fn projected_touch_cancel(events: &[egui::Event]) -> Option<usize> {
    events.windows(2).rposition(|pair| matches!(pair,
        [egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }, egui::Event::PointerGone]))
}

fn accepts_raw_input(input: &egui::InputState, projected_cancel: bool) -> bool {
    !projected_cancel && input.raw.focused && input.viewport().focused != Some(false)
        && input.viewport().minimized != Some(true)
        && !input.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
}

pub(super) fn raw_input_live(ui: &egui::Ui) -> bool {
    ui.input(|i| accepts_raw_input(i, projected_touch_cancel(&i.raw.events).is_some()))
}


// Compare the exact opaque source and endpoint, never a display caption or row index.
pub(super) fn exact_return_scope<S:PartialEq,E:PartialEq>(expected:(&S,&E), current:(Option<&S>,Option<&E>))->bool {
    current.0==Some(expected.0) && current.1==Some(expected.1)
}

pub(super) fn raw_neutral(ui: &egui::Ui, pad_neutral: bool) -> (bool, InputPass) {
    use egui::{Event, PointerButton};
    let (neutral_except_pointer, pass, press, projected_press, primary_event, other_down) = ui.input(|i| {
        let keys = [egui::Key::Enter, egui::Key::Space, egui::Key::Escape];
        let events = &i.raw.events;
        let cancelled = projected_touch_cancel(events);
        let live = accepts_raw_input(i, cancelled.is_some());
        let repeating = events.iter().any(|e| matches!(e,
            Event::Key { key, pressed: true, repeat: true, .. } if keys.contains(key)));
        let touch = events.iter().any(|e| matches!(e,
            Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::Move, .. }));
        let pressed_event = events.iter().any(|e| match e {
            Event::PointerButton { pressed: true, .. } => true,
            Event::Key { key, pressed: true, .. } => keys.contains(key),
            _ => false,
        });
        let primary = events.iter().rposition(|e|
            matches!(e, Event::PointerButton { button: PointerButton::Primary, .. }));
        let projected_press = primary
            .and_then(|idx| idx.checked_sub(2).map(|start| &events[start..=idx]))
            .is_some_and(|group| matches!(group, [
                Event::Touch { phase: egui::TouchPhase::Start, pos: touch, .. },
                Event::PointerMoved(moved),
                Event::PointerButton { button: PointerButton::Primary, pressed: true, pos: down, .. },
            ] if touch == moved && moved == down));
        let press = i.pointer.primary_down().then(|| {
            Some((i.pointer.press_start_time()?.to_bits(), i.pointer.press_origin()?))
        });
        let other_down = [PointerButton::Secondary, PointerButton::Middle,
            PointerButton::Extra1, PointerButton::Extra2].into_iter().any(|b| i.pointer.button_down(b));
        let pass = if !live { InputPass::Unfocused } else if repeating {
            InputPass::Repeated
        } else { InputPass::Live };
        // A non-primary touch need not project a pointer button. An owner
        // change must not turn its quiet-but-held frame into neutral input.
        (live && pad_neutral && !i.any_touches() && !touch && !pressed_event
            && keys.iter().all(|&k| !i.key_down(k)), pass, press, projected_press, primary.is_some(), other_down)
    });
    // Remember only the proven touch projection, even if the active action set
    // is retired before it can paint the cancellation frame. A still-active
    // touch blocks neutrality above. Once all touches are gone, ignore only
    // an unchanged projection for which egui still reports Down; a new primary
    // press at the same position remains real. Do not synthesize a release.
    type Press = (u64, egui::Pos2);
    let id = egui::Id::new(("native-command-touch-press", ui.ctx().viewport_id()));
    let ignore_primary = ui.ctx().data_mut(|data| match (press.flatten(), primary_event) {
        (Some(current), _) if projected_press => {
            data.insert_temp(id, current);
            true
        }
        (Some(current), false) if data.get_temp::<Press>(id) == Some(current) => true,
        _ => {
            data.remove::<Press>(id);
            false
        }
    });
    (neutral_except_pointer && !other_down && (press.is_none() || ignore_primary), pass)
}


fn activator_choice(a:NativeActivator)->NativeActivator {
    match a {
        NativeActivator::Press=>NativeActivator::Press,
        NativeActivator::LongPress{..}=>NativeActivator::LongPress{hold_ms:500},
        NativeActivator::DoublePress{..}=>NativeActivator::DoublePress{window_ms:300},
        NativeActivator::HoldRepeat{..}=>NativeActivator::HoldRepeat{period_ms:100},
    }
}

use super::super::controller_view::{native_activator_label as activator_label, native_activator_timing as timing};
fn with_timing(a: NativeActivator, ms:u16) -> Option<NativeActivator> {
    let next = match a {
        NativeActivator::Press => return None,
        NativeActivator::LongPress { .. } => NativeActivator::LongPress { hold_ms:ms },
        NativeActivator::DoublePress { .. } => NativeActivator::DoublePress { window_ms:ms },
        NativeActivator::HoldRepeat { .. } => NativeActivator::HoldRepeat { period_ms:ms },
    };
    next.valid().then_some(next)
}
fn timing_choices(a: NativeActivator) -> &'static [u16] {
    match a {
        NativeActivator::Press => &[],
        NativeActivator::LongPress { .. } => &[150,300,500,750,1000,1500,2000],
        NativeActivator::DoublePress { .. } => &[100,200,300,400,500,600],
        NativeActivator::HoldRepeat { .. } => &[80,100,150,200,300,500,750,1000],
    }
}
fn command_label(c:&NativeCommand) -> String {
    let mut label=format!("{} · {}",c.target.label(),activator_label(c.activator));
    if let Some(ms)=timing(c.activator) { label.push_str(&format!(" ({ms} ms)")); }
    for t in &c.subcommands { label.push_str(&format!(" + {}",t.label())); }
    label
}

// IDs from a checked program are opaque nonzero u32s, not a contiguous
// counter. At the numeric boundary, skip live IDs and original IDs removed
// in this draft: a replacement must never impersonate a saved command.
fn next_command_id(after: u32, live: &[NativeCommand], original: &[NativeCommand]) -> u32 {
    let mut id = after;
    loop {
        id = id.wrapping_add(1).max(1);
        if !live.iter().chain(original).any(|c| c.id == id) { return id; }
        // Each validated list has at most MAX_NATIVE_COMMANDS entries.
    }
}

impl Draft {
    pub(super) fn new(single:Option<NativeTarget>,program:Option<&NativeCommandProgram>) -> Option<Self> {
        let edit=match (single,program) {
            (None,Some(p)) if p.valid()=>NativeCommandEdit::Program(p.clone()),
            (Some(t),None) if t!=NativeTarget::Unbound =>NativeCommandEdit::Program(NativeCommandProgram{
                commands:vec![NativeCommand{id:1,target:t,activator:NativeActivator::Press,subcommands:vec![]}]}),
            (Some(NativeTarget::Unbound),None)=>NativeCommandEdit::Unbound,
            (None,None)=>NativeCommandEdit::Inherit,
            _=>return None,
        };
        let empty_edit=match &edit {
            NativeCommandEdit::Unbound=>NativeCommandEdit::Unbound,
            _=>NativeCommandEdit::Inherit,
        };
        let next_id=match &edit {NativeCommandEdit::Program(p)=>next_command_id(
            p.commands.iter().map(|c|c.id).max().unwrap_or(0), &p.commands, &[]),_=>1};
        Some(Self{original:edit.clone(),edit,empty_edit,remembered_timings:Vec::new(),page:Page::List,focus:None,painted_list_focus:None,painted_surface_focus:None,compact_status_surface:None,discard_restore:None,
            movement_boundary:None,save_failed:false,revision:1,next_id,before_first_paint:true,armed:false})
    }
    pub(super) fn revision(&self)->u64 {self.revision}
    pub(super) fn changed(&self)->bool {self.edit!=self.original}
    pub(super) fn awaiting_paint(&self)->bool {self.before_first_paint}
    pub(super) fn retire_input(&mut self) {
        if !self.before_first_paint || self.armed {
            self.revision=self.revision.saturating_add(1);
        }
        self.before_first_paint=true;
        self.armed=false;
    }
    pub(super) fn allow_pass(&mut self, real:bool, neutral:bool, pass:InputPass)->bool {
        // Root Back happens before this paint. Never re-arm a replacement
        // row merely because a second frame has passed with A/Enter held.
        // The actual neutral/release frame is consumed as well.
        // Losing the window retires an already armed draft. A pad edge
        // sampled when focus returns must wait for a new neutral frame.
        if pass == InputPass::Unfocused {
            self.armed = false;
            return false;
        }
        if !real {return false;}
        if std::mem::take(&mut self.before_first_paint) || !self.armed {
            self.armed=neutral && pass == InputPass::Live;
            return false;
        }
        pass == InputPass::Live
    }
    pub(super) fn mode_label(&self)->&'static str {
        match &self.edit {
            NativeCommandEdit::Inherit=>t!("Use layout default"),
            NativeCommandEdit::Unbound=>t!("Unbound"),
            NativeCommandEdit::Program(_)=>t!("Edit binding commands"),
        }
    }
    pub(super) fn status_label(&self, live: bool) -> String {
        let status = if self.changed() {
            t!("Not saved")
        } else if live {
            t!("Virtual pad write observed; game consumption unverified.")
        } else {
            t!("Saved layout does not confirm output. No current virtual pad write observed.")
        };
        let label=format!("{} · {}", self.mode_label(), status);
        if self.save_failed {format!("{label} · {}",t!("Could not save controller settings."))}else{label}
    }
    // Only the unsaved/retryable-denial status is essential when vertical
    // space is short. Never abbreviate it into a claim that Save succeeded.
    pub(super) fn critical_status_label(&self) -> Option<String> {
        match (self.changed(), self.save_failed) {
            (true, true) => Some(format!("{} · {}", t!("Not saved"),
                t!("Could not save controller settings."))),
            (true, false) => Some(t!("Not saved").into()),
            (false, true) => Some(t!("Could not save controller settings.").into()),
            (false, false) => None,
        }
    }
    #[cfg(test)]
    fn status_label_for(&self, live: bool, lang: i18n::Lang) -> String {
        let mode = match &self.edit {
            NativeCommandEdit::Inherit => "Use layout default",
            NativeCommandEdit::Unbound => "Unbound",
            NativeCommandEdit::Program(_) => "Edit binding commands",
        };
        let status = if self.changed() {
            "Not saved"
        } else if live {
            "Virtual pad write observed; game consumption unverified."
        } else {
            "Saved layout does not confirm output. No current virtual pad write observed."
        };
        let label=format!("{} · {}", i18n::tr_for_language(lang, mode), i18n::tr_for_language(lang, status));
        if self.save_failed {format!("{label} · {}",i18n::tr_for_language(lang,"Could not save controller settings."))}else{label}
    }
    fn commands(&self)->&[NativeCommand] {
        match &self.edit {NativeCommandEdit::Program(p)=>&p.commands,_=>&[]}
    }
    fn command(&self,id:u32)->Option<&NativeCommand> {self.commands().iter().find(|c|c.id==id)}
    fn commands_mut(&mut self)->Option<&mut Vec<NativeCommand>> {
        if let NativeCommandEdit::Program(p)=&mut self.edit {Some(&mut p.commands)}else{None}
    }
    fn command_mut(&mut self,id:u32)->Option<&mut NativeCommand> {
        self.commands_mut()?.iter_mut().find(|c|c.id==id)
    }
    fn remember_timing(&mut self,id:u32,activator:NativeActivator) {
        if timing(activator).is_none() {return;}
        if let Some((_,old))=self.remembered_timings.iter_mut().find(|(command,old)|
            *command==id && activator_choice(*old)==activator_choice(activator)) {
            *old=activator;
        }else{self.remembered_timings.push((id,activator));}
    }
    fn remembered_activator(&self,id:u32,choice:NativeActivator)->NativeActivator {
        if let Some(c)=self.command(id) && activator_choice(c.activator)==choice {return c.activator;}
        self.remembered_timings.iter().find(|(command,a)|*command==id && activator_choice(*a)==choice)
            .map(|(_,a)|*a).unwrap_or(choice)
    }
    fn go(&mut self,page:Page,focus:Option<Row>) {
        self.page=page;self.focus=focus;
        self.painted_list_focus=None;self.painted_surface_focus=None;self.movement_boundary=None;
        self.revision=self.revision.saturating_add(1);
        self.before_first_paint=true;
        self.armed=false;
    }

    // Only an index proven by the actual owned, visible dropdown is usable.
    // Do not change `focus`/selected: that would rekey the live menu signature.
    pub(super) fn remember_painted_focus(&mut self,row:Row) {
        if self.options().1.iter().any(|(actual,_)|*actual==row) {
            self.painted_surface_focus=Some(row);
            if self.page==Page::List {self.painted_list_focus=Some(row);}
        }
    }

    // A headerless compact surface and the ordinary titled dropdown have
    // different real signatures. Preserve only the exact previously painted
    // row, and consume old input before either replacement surface can act.
    pub(super) fn observe_status_layout(&mut self, compact:bool, actual:bool)->bool {
        if !actual {return false;}
        if self.compact_status_surface.replace(compact).is_some_and(|old|old!=compact) {
            if let Some(row)=self.painted_surface_focus
                && self.options().1.iter().any(|(actual,_)|*actual==row)
            {
                self.focus=Some(row);
            }
            self.retire_input();
            return true;
        }
        false
    }

    fn safe_list_focus(&self,preferred:Option<Row>)->Row {
        let candidates=[preferred,self.painted_list_focus,self.focus];
        for row in candidates.into_iter().flatten() {
            match row {
                Row::Main(id) if self.command(id).is_some()=>return row,
                Row::AddMain if self.commands().len()<MAX_NATIVE_COMMANDS=>return row,
                Row::Inherit|Row::Unbound=>return row,
                _=>{},
            }
        }
        self.commands().first().map(|c|Row::Main(c.id)).unwrap_or(Row::AddMain)
    }
    // Retain the exact typed edit and visit, but not the confirmation edge.
    // A new deliberate Save is required, with a neutral frame in between.
    pub(super) fn save_failed(&mut self) {
        self.save_failed=true;
        let preferred=self.discard_restore.take();
        let focus=self.safe_list_focus(preferred);
        self.go(Page::List,Some(focus));
    }

    pub(super) fn back(&mut self)->bool {
        match self.page {
            // Never silently discard edited commands on accidental B/Esc/outside tap.
            Page::List if self.changed()=>{
                self.discard_restore=Some(self.safe_list_focus(self.painted_list_focus));
                self.go(Page::Discard,Some(Row::Back));
            },
            Page::List=>return false,
            Page::Discard=>{
                let preferred=self.discard_restore.take();
                self.go(Page::List,Some(self.safe_list_focus(preferred)));
            },
            Page::Main(id)=>self.go(Page::List,Some(Row::Main(id))),
            Page::Sub(id,target)=>{
                let focus=self.command(id)
                    .and_then(|c|c.subcommands.iter().position(|&t|t==target))
                    .map(|i|Row::OpenSub(id,i))
                    .unwrap_or(Row::AddSub(id));
                self.go(Page::Main(id),Some(focus));
            }
            Page::Target(Slot::New)=>self.go(Page::List,Some(Row::AddMain)),
            Page::Target(Slot::Main(id))=>self.go(Page::Main(id),Some(Row::EditTarget(Slot::Main(id)))),
            Page::Target(Slot::AddSub(id))=>self.go(Page::Main(id),Some(Row::AddSub(id))),
            Page::Target(Slot::Sub(id,i))=>{
                if let Some(target)=self.command(id).and_then(|c|c.subcommands.get(i).copied()){
                    self.go(Page::Sub(id,target),Some(Row::EditTarget(Slot::Sub(id,i))));
                }else{
                    self.go(Page::Main(id),Some(Row::AddSub(id)));
                }
            }
            Page::Activator(id)=>self.go(Page::Main(id),Some(Row::EditActivator(id))),
            Page::Timing(id)=>self.go(Page::Main(id),Some(Row::EditTiming(id))),
        }
        true
    }

    fn eligible_targets(&self, slot:Slot)->Vec<NativeTarget> {
        NativeTarget::CHOICES.into_iter().filter(|&target| {
            if target==NativeTarget::Unbound {return false;}
            match slot {
                Slot::New=>self.commands().len()<MAX_NATIVE_COMMANDS,
                Slot::Main(id)=>self.command(id).is_some_and(|c|!c.subcommands.contains(&target)),
                Slot::AddSub(id)=>self.command(id).is_some_and(|c|c.target!=target
                    && c.subcommands.len()<MAX_NATIVE_SUBCOMMANDS && !c.subcommands.contains(&target)),
                Slot::Sub(id,index)=>self.command(id).is_some_and(|c|index<c.subcommands.len() && c.target!=target
                    && !c.subcommands.iter().enumerate().any(|(i,&t)|i!=index && t==target)),
            }
        }).collect()
    }

    pub(super) fn options(&self)->(&'static str,Vec<(Row,String)>,usize) {
        use Row::*;
        let mut rows=Vec::new();
        let title=match self.page {
            Page::List=>{
                let multi=self.commands().len()>1;
                for (idx,c) in self.commands().iter().enumerate() {
                    let label=if multi{format!("{}. {}",idx+1,command_label(c))}else{command_label(c)};
                    rows.push((Main(c.id),label));
                }
                if self.commands().len()<MAX_NATIVE_COMMANDS {rows.push((AddMain,t!("Add command").into()));}
                rows.push((Inherit,t!("Use layout default").into()));
                rows.push((Unbound,t!("Clear this source binding").into()));
                rows.push((Save,t!("Save").into()));
                rows.push((Cancel,t!("Cancel").into()));
                t!("Edit binding commands")
            }
            Page::Discard=>{
                if !matches!(&self.edit,NativeCommandEdit::Program(p) if !p.valid()){
                    rows.push((Save,t!("Save").into()));
                }
                rows.push((Back,t!("Back").into()));
                rows.push((Cancel,t!("Discard").into()));
                t!("Discard unsaved changes?")
            }
            Page::Main(id)=>{
                if let Some(c)=self.command(id) {
                    rows.push((EditTarget(Slot::Main(id)),format!("{}: {}",t!("Select binding"),c.target.label())));
                    rows.push((EditActivator(id),format!("{}: {}",t!("Activation"),activator_label(c.activator))));
                    if let Some(ms)=timing(c.activator){rows.push((EditTiming(id),format!("{}: {ms} ms",t!("Timing"))));}
                    for (i,target) in c.subcommands.iter().enumerate(){
                        rows.push((OpenSub(id,i),format!("{} {}: {}",t!("Subcommand"),i+1,target.label())));
                    }
                    if c.subcommands.len()<MAX_NATIVE_SUBCOMMANDS {rows.push((AddSub(id),t!("Add subcommand").into()));}
                    if let Some(i)=self.commands().iter().position(|c|c.id==id){
                        for (down,available,label) in [(false,i>0,t!("Move up")),(true,i+1<self.commands().len(),t!("Move down"))] {
                            let row=MoveMain(id,down);
                            if available {rows.push((row,label.into()));}
                            else if self.movement_boundary==Some(row){rows.push((row,format!("{label} · {}",t!("Unavailable"))));}
                        }
                    }
                    rows.push((RemoveMain(id),t!("Remove command").into()));
                }
                rows.push((Back,t!("Back").into()));
                t!("Edit command")
            }
            Page::Sub(id,target)=>{
                if let Some(c)=self.command(id)
                    && let Some(i)=c.subcommands.iter().position(|&t|t==target)
                {
                    rows.push((EditTarget(Slot::Sub(id,i)),format!("{}: {}",t!("Select binding"),target.label())));
                    for (down,available,label) in [(false,i>0,t!("Move up")),(true,i+1<c.subcommands.len(),t!("Move down"))] {
                        let row=MoveSub(id,i,down);
                        if available {rows.push((row,label.into()));}
                        else if self.movement_boundary==Some(row){rows.push((row,format!("{label} · {}",t!("Unavailable"))));}
                    }
                    rows.push((RemoveSub(id,i),t!("Remove subcommand").into()));
                }
                rows.push((Back,t!("Back").into()));
                t!("Edit subcommand")
            }
            Page::Target(slot)=>{
                for t in self.eligible_targets(slot){rows.push((ChooseTarget(t),t.label().to_owned()));}
                rows.push((Back,t!("Cancel").into()));
                t!("Select binding")
            }
            Page::Activator(id)=>{
                if self.command(id).is_some(){
                    for a in [NativeActivator::Press,NativeActivator::LongPress{hold_ms:500},
                        NativeActivator::DoublePress{window_ms:300},NativeActivator::HoldRepeat{period_ms:100}] {
                        let value=self.remembered_activator(id,a);
                        let label=if let Some(ms)=timing(value){format!("{} ({ms} ms)",activator_label(a))}
                            else{activator_label(a).into()};
                        rows.push((ChooseActivator(a),label));
                    }
                }
                rows.push((Back,t!("Cancel").into()));
                t!("Activation")
            }
            Page::Timing(id)=>{
                if let Some(c)=self.command(id){
                    let mut choices=timing_choices(c.activator).to_vec();
                    if let Some(ms)=timing(c.activator).filter(|&ms|with_timing(c.activator,ms).is_some())
                        && !choices.contains(&ms) {choices.push(ms);choices.sort_unstable();}
                    for ms in choices{rows.push((ChooseTiming(ms),format!("{ms} ms")));}
                }
                rows.push((Back,t!("Cancel").into()));
                t!("Timing")
            }
        };
        // Stable typed row identity, not caption or old ordinal. Reopened
        // subpages restore the exact command while it exists.
        let selected=self.focus.map_or(0,|row|rows.iter().position(|(r,_)|*r==row)
            .or_else(||rows.iter().position(|(r,_)|matches!(r,Back|Cancel))).unwrap_or(0));
        (title,rows,selected)
    }

    pub(super) fn choose(&mut self,row:Row)->Decision {
        use Row::*;
        if !self.options().1.iter().any(|(actual,_)|*actual==row){return Decision::Continue;}
        if self.movement_boundary==Some(row){return Decision::Continue;}
        match row {
            Cancel=>return Decision::Cancel,
            Save=>return if !self.changed(){Decision::Unchanged}else if matches!(&self.edit,
                NativeCommandEdit::Program(p) if !p.valid()){Decision::Continue}else{Decision::Save(self.edit.clone())},
            Inherit=>{self.empty_edit=NativeCommandEdit::Inherit;self.edit=NativeCommandEdit::Inherit;self.remembered_timings.clear();self.go(Page::List,Some(Save));}
            Unbound=>{self.empty_edit=NativeCommandEdit::Unbound;self.edit=NativeCommandEdit::Unbound;self.remembered_timings.clear();self.go(Page::List,Some(Save));}
            Main(id)=>self.go(Page::Main(id),None),
            AddMain=>self.go(Page::Target(Slot::New),None),
            EditTarget(slot)=>{
                let selected=match slot {
                    Slot::Main(id)=>self.command(id).map(|c|c.target),
                    Slot::Sub(id,i)=>self.command(id).and_then(|c|c.subcommands.get(i).copied()),
                    _=>None,
                };
                self.go(Page::Target(slot),selected.map(ChooseTarget));
            },
            EditActivator(id)=>{
                let selected=self.command(id).map(|c|ChooseActivator(activator_choice(c.activator)));
                self.go(Page::Activator(id),selected);
            }
            EditTiming(id)=>{
                let selected=self.command(id).and_then(|c|timing(c.activator)).map(ChooseTiming);
                self.go(Page::Timing(id),selected);
            },
            AddSub(id)=>self.go(Page::Target(Slot::AddSub(id)),None),
            OpenSub(id,i)=>{
                if let Some(target)=self.command(id).and_then(|c|c.subcommands.get(i).copied()){
                    self.go(Page::Sub(id,target),None);
                }
            }
            Back=>{self.back();}
            ChooseTarget(target)=>if let Page::Target(slot)=self.page {
                match slot {
                    Slot::New=>{
                        let id=self.next_id;
                        let original = match &self.original {NativeCommandEdit::Program(p)=>p.commands.as_slice(),_=>&[]};
                        self.next_id=next_command_id(id,self.commands(),original);
                        if !matches!(&self.edit,NativeCommandEdit::Program(_)){
                            self.edit=NativeCommandEdit::Program(NativeCommandProgram{commands:vec![]});
                        }
                        if let Some(commands)=self.commands_mut(){
                            commands.push(NativeCommand{id,target,activator:NativeActivator::Press,subcommands:vec![]});
                        }
                        self.go(Page::Main(id),Some(EditActivator(id)));
                    }
                    Slot::Main(id)=>{
                        if let Some(c)=self.command_mut(id){c.target=target;}
                        self.go(Page::Main(id),Some(EditTarget(slot)));
                    }
                    Slot::AddSub(id)=>{
                        let mut added=None;
                        if let Some(c)=self.command_mut(id){added=Some(c.subcommands.len());c.subcommands.push(target);}
                        self.go(Page::Main(id),added.map(|i|OpenSub(id,i)));
                    }
                    Slot::Sub(id,i)=>{
                        if let Some(t)=self.command_mut(id).and_then(|c|c.subcommands.get_mut(i)){*t=target;}
                        self.go(Page::Sub(id,target),Some(EditTarget(slot)));
                    }
                }
            },
            ChooseActivator(a)=>if let Page::Activator(id)=self.page {
                if let Some(old)=self.command(id).map(|c|c.activator){
                    let next=self.remembered_activator(id,a);
                    self.remember_timing(id,old);
                    if let Some(c)=self.command_mut(id){c.activator=next;}
                }
                self.go(Page::Main(id),Some(EditActivator(id)));
            },
            ChooseTiming(ms)=>if let Page::Timing(id)=self.page {
                if let Some(a)=self.command(id).and_then(|c|with_timing(c.activator,ms)){
                    if let Some(c)=self.command_mut(id){c.activator=a;}
                    self.remember_timing(id,a);
                }
                self.go(Page::Main(id),Some(EditTiming(id)));
            },
            MoveMain(id,down)=>{
                let mut focus=None;
                let mut boundary=None;
                if let Some(cs)=self.commands_mut() && let Some(i)=cs.iter().position(|c|c.id==id){
                    let j=if down{i.checked_add(1)}else{i.checked_sub(1)};
                    if let Some(j)=j.filter(|&j|j<cs.len()){
                        cs.swap(i,j);
                        // At the boundary the same direction stays visible but
                        // inert. A subsequent fresh A cannot undo the movement.
                        let still=if down {j+1<cs.len()} else {j>0};
                        focus=Some(MoveMain(id,down));
                        if !still {boundary=focus;}
                    }
                }
                self.go(Page::Main(id),focus);
                self.movement_boundary=boundary;
            }
            RemoveMain(id)=>{
                let mut neighbor=None;
                if let Some(cs)=self.commands_mut() && let Some(i)=cs.iter().position(|c|c.id==id){
                    cs.remove(i);
                    neighbor=cs.get(i).or_else(||i.checked_sub(1).and_then(|j|cs.get(j))).map(|c|Main(c.id));
                }
                self.remembered_timings.retain(|(command,_)|*command!=id);
                if self.commands().is_empty(){self.edit=self.empty_edit.clone();}
                self.go(Page::List,neighbor.or(Some(AddMain)));
            }
            MoveSub(id,i,down)=>{
                let j=if down{i.checked_add(1)}else{i.checked_sub(1)};
                if let Some(c)=self.command_mut(id) && let Some(j)=j.filter(|&j|i<c.subcommands.len()&&j<c.subcommands.len()){
                    c.subcommands.swap(i,j);
                    let target=c.subcommands[j];
                    let still=if down{j+1<c.subcommands.len()}else{j>0};
                    let row=MoveSub(id,j,down);
                    self.go(Page::Sub(id,target),Some(row));
                    if !still{self.movement_boundary=Some(row);}
                }
            }
            RemoveSub(id,i)=>{
                let mut neighbor=None;
                if let Some(c)=self.command_mut(id) && i<c.subcommands.len(){
                    c.subcommands.remove(i);
                    if !c.subcommands.is_empty(){neighbor=Some(OpenSub(id,i.min(c.subcommands.len()-1)));}
                }
                self.go(Page::Main(id),neighbor.or(Some(AddSub(id))));
            }
        }
        Decision::Continue
    }
}

pub(super) struct BannerLayout {
    pub(super) banner_band: egui::Rect,
    pub(super) text_rect: egui::Rect,
    pub(super) overlay_screen: egui::Rect,
    pub(super) compact: bool,
    galley: std::sync::Arc<egui::Galley>,
}

impl BannerLayout {
    pub(super) fn dropdown_title<'a>(&self, original: &'a str) -> &'a str {
        if self.compact { "" } else { original }
    }
}

/// Partition the current visible surface into a passive status band and
/// owned dropdown. Normally preserve the full titled card layout. At the
/// one-row height floor, use its existing header budget for the critical
/// status instead of clipping it away; never reserve space from that row.
pub(super) fn layout_status_banner_with_priority(
    painter: &egui::Painter,
    view: egui::Rect,
    pad: f32,
    scale: f32,
    label: &str,
    priority: Option<(&str, &str)>, // localized critical state, page title
    color: egui::Color32,
) -> BannerLayout {
    use crate::bigpicture::{paint, steam_skin::SpMetrics, steam_ui::settings_paint};
    // Keep the original owner viewport; clipping is evidence, not permission
    // to move an otherwise occluded option into a newly actionable region.
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let text = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(painter.ctx()));
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let pad_x = pad.max(0.0).min(view.width().max(0.0) * 0.25);
    let pad_y = 10.0 * s;
    let max_width = (view.width() - 2.0 * pad_x).max(1.0);
    let available_height = view.height().max(0.0);
    // The normal primitive owns a 48*s title header, 16*s vertical padding,
    // and a row. Reserve the same minimum normal height, including the
    // accessibility header scale. The primitive caps larger title metrics.
    let min_overlay_h = ((16.0 * s + 48.0 * s * text.max(1.0) + row_h) / 0.85)
        .ceil().min(available_height);
    let max_band_h = (available_height - min_overlay_h).max(0.0);
    let layout = |value: &str, size: f32, width: f32, max_rows: usize| {
        let mut job = egui::text::LayoutJob::simple(value.to_owned(),
            ui::widgets::font(size), color, width);
        job.wrap.max_rows = max_rows;
        job.wrap.overflow_character = Some('…');
        painter.layout_job(job)
    };
    let regular = layout(label, 16.0 * s * text, max_width, 4);
    let regular_h = regular.size().y + 2.0 * pad_y;
    let mut band = (regular, regular_h.min(max_band_h), pad_x, false);

    if (band.0.elided || band.0.size().x > max_width || band.0.size().y > band.1) && view.is_positive()
        && let Some((critical, page_title)) = priority
    {
        // Without a duplicate card title the shared primitive still owns
        // 16*s vertical padding and an unchanged base selectable row.
        let row_floor = ((16.0 * s + row_h) / 0.85).ceil();
        let compact_h = (available_height - row_floor).max(0.0);
        let compact_pad_x = (8.0 * s).min(view.width() * 0.1);
        let compact_pad_y = 2.0 * s;
        let compact_w = (view.width() - 2.0 * compact_pad_x).max(1.0);
        // Honor the native text setting first. A compact label may use a
        // smaller status style if needed, but never shrink option typography
        // or hit geometry. Keep the actual page title too, especially the
        // Discard question: a passive status must not hide consent context.
        // If even the compact header cannot fit, preserve the ordinary card.
        let with_title = format!("{critical}\n{page_title}");
        for size in [16.0 * s * text, 14.0 * s * text, 16.0 * s, 14.0 * s, 13.0 * s] {
            let candidate = layout(&with_title, size, compact_w, usize::MAX);
            let needed = candidate.size().y + 2.0 * compact_pad_y;
            let text_pos = egui::pos2(view.left()+compact_pad_x, view.top()+compact_pad_y);
            let ink = candidate.rect.translate(text_pos.to_vec2());
            if !candidate.elided && candidate.size().x <= compact_w && needed <= compact_h
                && painter.clip_rect().contains_rect(ink)
            {
                band = (candidate, needed, compact_pad_x, true);
                break;
            }
        }
    }
    let (galley, band_h, pad_x, compact) = band;
    let split_y = if view.is_positive() {
        (view.top()+band_h).clamp(view.top(),view.bottom())
    }else{view.top()};
    let banner_band = egui::Rect::from_min_max(view.min, egui::pos2(view.right(), split_y));
    let text_top = banner_band.top() + ((banner_band.height() - galley.size().y) * 0.5).max(0.0);
    let text_rect = egui::Rect::from_min_size(egui::pos2(view.left() + pad_x, text_top), galley.size());
    let overlay_screen = egui::Rect::from_min_max(egui::pos2(view.left(), split_y), view.max);
    BannerLayout { banner_band, text_rect, overlay_screen, compact, galley }
}

#[cfg(test)]
fn layout_status_banner(
    painter: &egui::Painter, view: egui::Rect, pad: f32, scale: f32,
    label: &str, color: egui::Color32,
) -> BannerLayout {
    layout_status_banner_with_priority(painter, view, pad, scale, label, None, color)
}

/// Paint the top safe-band scrim behind the banner and render the status text
/// above it, after `sp_dropdown_overlay_owned` has painted `overlay_screen`.
pub(super) fn paint_status_banner(ui: &egui::Ui, banner: &BannerLayout, color: egui::Color32) {
    let clip = banner.banner_band.intersect(ui.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = ui.painter().with_clip_rect(clip);
    p.rect_filled(
        banner.banner_band,
        egui::CornerRadius::ZERO,
        crate::bigpicture::steam_skin::SpPalette::MODAL_SCRIM_40,
    );
    p.galley(banner.text_rect.min, banner.galley.clone(), color);
}

#[cfg(test)]
mod tests {
    use super::*;
    // Feed the exact egui-winit Touch/Pointer events, then invoke the same
    // command gate and typed Back transition as the owned dropdown.
    struct CancelFrames {
        ctx: egui::Context,
        time: f64,
        back_down: bool,
    }

    impl CancelFrames {
        fn new() -> Self {
            Self { ctx: egui::Context::default(), time: 1.0, back_down: false }
        }

        fn frame(
            &mut self, draft: &mut Draft, focused: bool, face: (u16, u16),
            events: Vec<egui::Event>,
        ) -> (bool, bool, bool) {
            self.time += 0.05;
            let back_down = (face.0 | face.1) & 0x2000 != 0;
            let was_back_down = std::mem::replace(&mut self.back_down, back_down);
            let back_edge = back_down && !was_back_down;
            let mut result = (false, false, false);
            let mut out = self.ctx.run_ui(egui::RawInput {
                time: Some(self.time), focused, events, ..Default::default()
            }, |ui| {
                let actual = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
                let (neutral, pass) = raw_neutral(ui, face_neutral([face]));
                let live = raw_input_live(ui);
                if actual && !live { draft.retire_input(); }
                let allow = draft.allow_pass(actual, neutral, pass) && live;
                let went_back = allow && back_edge && draft.back();
                let primary_down = ui.input(|i| i.pointer.primary_down());
                result = (allow, went_back, primary_down);
            });
            crate::test_textures::finish_frame(&self.ctx, &mut out);
            result
        }
    }

    fn cancel_touch(phase: egui::TouchPhase) -> egui::Event {
        egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(5),
            phase, pos: egui::pos2(110.0, 90.0), force: None,
        }
    }

    fn cancel_pointer(pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(110.0, 90.0), button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        }
    }

    fn repeat_draft(target: NativeTarget, period_ms: u16) -> (Draft, NativeCommandProgram) {
        let program = NativeCommandProgram { commands: vec![NativeCommand {
            id: 17, target, activator: NativeActivator::HoldRepeat { period_ms },
            subcommands: vec![],
        }] };
        let mut draft = Draft::new(None, Some(&program)).unwrap();
        assert_eq!(draft.choose(Row::Main(17)), Decision::Continue);
        assert_eq!(draft.choose(Row::EditTiming(17)), Decision::Continue);
        (draft, program)
    }

    #[test]
    fn m52v_cancelled_touch_then_fresh_back_preserves_repeat_and_discard() {
        use egui::{Event, TouchPhase};
        const UP: (u16, u16) = (0, 0);
        const B: (u16, u16) = (0x2000, 0);

        let mut frames = CancelFrames::new();
        let (mut draft, original) = repeat_draft(NativeTarget::X, 100);
        assert!(!frames.frame(&mut draft, true, UP, vec![]).0);
        assert!(frames.frame(&mut draft, true, UP, vec![]).0);
        assert_eq!(draft.choose(Row::ChooseTiming(300)), Decision::Continue);
        assert_eq!(draft.page, Page::Main(17));
        assert!(draft.changed());
        assert!(!frames.frame(&mut draft, true, UP, vec![]).0);
        assert!(frames.frame(&mut draft, true, UP, vec![
            cancel_touch(TouchPhase::Start), Event::PointerMoved(egui::pos2(110.0, 90.0)),
            cancel_pointer(true),
        ]).2);
        let revision = draft.revision();
        assert!(!frames.frame(&mut draft, false, UP, vec![Event::WindowFocused(false)]).0);
        assert!(draft.revision() > revision);
        let cancelled = frames.frame(&mut draft, false, B, vec![
            cancel_touch(TouchPhase::Cancel), Event::PointerGone,
        ]);
        assert_eq!(cancelled, (false, false, true), "egui retains the abandoned primary bit");
        assert_eq!(frames.frame(&mut draft, true, B, vec![Event::WindowFocused(true)]),
            (false, false, true), "held B is not a fresh edge");
        assert_eq!(frames.frame(&mut draft, true, UP, vec![]), (false, false, true));
        assert_eq!(frames.frame(&mut draft, true, B, vec![]), (true, true, true),
            "the first new B after a real neutral pad frame must not wait for impossible touch Up");
        assert_eq!(draft.page, Page::List);
        assert!(!frames.frame(&mut draft, true, B, vec![]).1, "held B cannot enter Discard");
        assert!(!frames.frame(&mut draft, true, UP, vec![]).0);
        assert!(frames.frame(&mut draft, true, B, vec![]).1);
        assert_eq!(draft.page, Page::Discard);
        assert_eq!(draft.options().1[draft.options().2].0, Row::Back);
        assert_eq!(draft.choose(Row::Back), Decision::Continue);
        assert_eq!(draft.page, Page::List);
        assert_eq!(draft.command(17).unwrap().activator, NativeActivator::HoldRepeat { period_ms: 300 });
        assert_eq!(original.commands[0].activator, NativeActivator::HoldRepeat { period_ms: 100 });
    }

    #[test]
    fn m52v_pointer_gone_without_projected_touch_cancel_keeps_mouse_held() {
        use egui::{Event, TouchPhase};
        const UP: (u16, u16) = (0, 0);
        const B: (u16, u16) = (0, 0x2000);

        let (mut draft, _) = repeat_draft(NativeTarget::X, 100);
        let mut frames = CancelFrames::new();
        frames.frame(&mut draft, true, UP, vec![]);
        frames.frame(&mut draft, true, UP, vec![cancel_pointer(true)]);
        frames.frame(&mut draft, false, UP, vec![Event::WindowFocused(false), Event::PointerGone]);
        frames.frame(&mut draft, true, UP, vec![Event::WindowFocused(true)]);
        frames.frame(&mut draft, true, UP, vec![cancel_touch(TouchPhase::Start)]);
        // An unprojected contact may be cancelled in the same input packet
        // as an independent mouse CursorLeft. Only an observed projected Down
        // can make the mouse primary eligible to be treated as abandoned.
        assert!(!frames.frame(&mut draft, true, UP, vec![
            cancel_touch(TouchPhase::Cancel), Event::PointerGone,
        ]).0);
        assert_eq!(frames.frame(&mut draft, true, B, vec![]), (false, false, true),
            "leaving a viewport or cancelling an unprojected contact cannot clear real mouse Down");
        assert_eq!(draft.page, Page::Timing(17));
        assert!(!frames.frame(&mut draft, true, UP, vec![cancel_pointer(false)]).0);
        assert!(frames.frame(&mut draft, true, B, vec![]).1);
        assert_eq!(draft.page, Page::Main(17));
    }

    #[test]
    fn m52v_replacement_set_still_drains_held_pad_and_new_pointer() {
        use egui::{Event, TouchPhase};
        const UP: (u16, u16) = (0, 0);
        const B: (u16, u16) = (0, 0x2000);

        let (mut old, _) = repeat_draft(NativeTarget::X, 100);
        let (mut replacement, _) = repeat_draft(NativeTarget::Y, 150);
        let mut frames = CancelFrames::new();
        frames.frame(&mut old, true, UP, vec![]);
        frames.frame(&mut old, true, UP, vec![
            cancel_touch(TouchPhase::Start), Event::PointerMoved(egui::pos2(110.0, 90.0)),
            cancel_pointer(true),
        ]);
        let rev = old.revision();
        assert_eq!(frames.frame(&mut old, true, UP, vec![
            cancel_touch(TouchPhase::Cancel), Event::PointerGone,
        ]), (false, false, true));
        assert!(old.revision() > rev, "focused cancellation retires the old painted owner");
        assert!(!frames.frame(&mut replacement, true, B, vec![]).1);
        assert!(!frames.frame(&mut replacement, true, B, vec![]).1);
        assert!(!frames.frame(&mut replacement, true, UP, vec![cancel_pointer(true)]).0);
        assert_eq!(frames.frame(&mut replacement, true, B, vec![]), (false, false, true),
            "real primary Down at the identical point does not inherit cancelled touch identity");
        assert!(!frames.frame(&mut replacement, true, UP, vec![cancel_pointer(false)]).0);
        assert!(frames.frame(&mut replacement, true, B, vec![]).1);
        assert_eq!(replacement.page, Page::Main(17));
        assert_eq!(replacement.command(17).unwrap().target, NativeTarget::Y);
        assert_eq!(replacement.command(17).unwrap().activator, NativeActivator::HoldRepeat { period_ms: 150 });
        assert_eq!(old.page, Page::Timing(17));
        assert_eq!(old.command(17).unwrap().target, NativeTarget::X);
        assert!(!old.changed() && !replacement.changed());
    }

    #[test]
    fn m52v_cancel_coalesced_with_set_retirement_never_needs_a_synthetic_up() {
        use egui::{Event, TouchPhase};
        const UP: (u16, u16) = (0, 0);
        const B: (u16, u16) = (0x2000, 0);

        let (mut old, _) = repeat_draft(NativeTarget::X, 100);
        let (mut replacement, _) = repeat_draft(NativeTarget::Y, 150);
        let mut frames = CancelFrames::new();
        frames.frame(&mut old, true, UP, vec![]);
        assert!(frames.frame(&mut old, true, UP, vec![
            cancel_touch(TouchPhase::Start), Event::PointerMoved(egui::pos2(110.0, 90.0)),
            cancel_pointer(true),
        ]).2);

        // When exact set proof expires first, the host drops the old draft
        // without invoking its command input gate on that cancellation frame.
        frames.time += 0.05;
        let mut cancelled = frames.ctx.run_ui(egui::RawInput {
            time: Some(frames.time),
            events: vec![cancel_touch(TouchPhase::Cancel), Event::PointerGone],
            ..Default::default()
        }, |_| {});
        crate::test_textures::finish_frame(&frames.ctx, &mut cancelled);
        assert_eq!(frames.frame(&mut replacement, true, UP, vec![]), (false, false, true));
        assert_eq!(frames.frame(&mut replacement, true, B, vec![]), (true, true, true),
            "replacement scope needs its own neutral frame but not an impossible old Up");
        assert_eq!(replacement.page, Page::Main(17));
        assert_eq!(replacement.command(17).unwrap().target, NativeTarget::Y);
        assert_eq!(old.page, Page::Timing(17));
        assert!(!old.changed() && !replacement.changed());
    }

    #[test]
    fn m26h_set_preview_types_known_key_mouse_and_wheel_without_executing_opaque_commands() {
        let raw = r#""controller_mappings" {
            "group" { "id" "1" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" {
                "binding" "key_press SPACE" "binding" "mouse_button RIGHT"
                "binding" "mouse_button WHEEL_DOWN" "binding" "unknown_example OPAQUE"
            } } } } } }
            "preset" { "name" "Walk" "group_source_bindings" { "1" "button_diamond active" } }
        }"#;
        let (_, sets) = client::parse_vdf_summary(raw);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].bindings.len(), 1);
        let (source, input, labels) = &sets[0].bindings[0];
        assert_eq!((source.as_str(), input.as_str()), ("button_diamond", "button_a"));
        assert_eq!(labels, &[
            client::Output::Key(0x20).display_label(), client::Output::MouseButton(2).display_label(),
            client::Output::Wheel(-1).display_label(), "Unknown (unknown_example OPAQUE)".to_owned(),
        ]);
    }

    #[test]
    fn m26h_memory_layout_keys_mouse_and_axis_follow_the_selected_set_and_explicit_clear() {
        use super::super::Preview;
        use client::{Control, LayoutDocument, Output};
        let mut live = LayoutDocument::parse(r#""controller_mappings" {
            "actions" { "Walk" { "title" "Walking" } "Drive" { "title" "Driving" } }
            "group" { "id" "1" "inputs" { "button_a" { "activators" { "Full_Press" {
                "bindings" { "binding" "key_press SPACE" } } } } } }
            "group" { "id" "2" "inputs" { "button_a" { "activators" { "Full_Press" {
                "bindings" { "binding" "mouse_button RIGHT" } } } } } }
            "group" { "id" "3" "mode" "relative_mouse" }
            "group" { "id" "4" "mode" "joystick_move" "settings" { "output_joystick" "1" } }
            "preset" { "id" "0" "name" "Walk" "group_source_bindings"
                { "1" "button_diamond active" "3" "left_joystick active" } }
            "preset" { "id" "1" "name" "Drive" "group_source_bindings"
                { "2" "button_diamond active" "4" "left_joystick active" } }
        }"#).unwrap();
        let check = |doc: &LayoutDocument, set, button: Output, vector: Output| {
            let decoded = LayoutDocument::parse(&doc.write()).unwrap();
            let map = decoded.legacy_map_for_set(Some(set), &[]).unwrap();
            let preview = Preview::new(decoded);
            for (control, out) in [(Control::A, button), (Control::LeftStick, vector)] {
                assert_eq!(map.0.get(&control), Some(&vec![out.clone()]));
                assert_eq!(preview.legacy.get(&control), map.0.get(&control));
                assert!(preview.rows.iter().any(|(name, values)|
                    *name == control.name() && *values == vec![Some(out.display_label())]));
            }
        };
        check(&live, "Walk", Output::Key(0x20), Output::MouseMove);
        let old = live.write();
        let mut draft = live.clone();
        draft.set_binding(Control::A, &Output::MouseButton(5));
        check(&draft, "Walk", Output::MouseButton(5), Output::MouseMove);
        drop(draft); // A discarded in-memory proposal never reaches runtime.
        assert_eq!(live.write(), old);
        live.set_legacy_startup_set(Some("Drive")).unwrap();
        let right = Output::Pad(Control::RightStick);
        check(&live, "Drive", Output::MouseButton(2), right.clone());
        live.set_binding(Control::A, &Output::Unassigned);
        check(&live, "Drive", Output::Unassigned, right.clone());
        live.clear_binding(Control::A); // Remove override, inherit this set, not Walk.
        check(&live, "Drive", Output::MouseButton(2), right);
        live.set_legacy_startup_set(Some("Walk")).unwrap();
        check(&live, "Walk", Output::Key(0x20), Output::MouseMove);
    }

    #[test]
    fn w52_native_command_real_dropdown_rekeys_old_touch_and_controller_after_subview_back() {
        use crate::bigpicture::{focus::Focus,paint,steam_ui::primitives::{sp_dropdown_overlay_owned,SpDropdownOutcome}};
        use egui::{Context,Id,Pos2,Rect,RawInput,Event,PointerButton,Modifiers,vec2};
        for scale in [1.0,1.42,1.5] {
            let ctx=Context::default();
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx,true);
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(900.0,500.0));
            let mut focus=Focus::default();
            let mut d=Draft::new(Some(NativeTarget::X),None).unwrap();
            let mut now=1.0;
            let mut frame=|draft:&mut Draft,events:Vec<Event>,confirm:bool| {
                now+=0.05;
                let mut result=(SpDropdownOutcome::Open,false,None);
                let (title,rows,selected)=draft.options();
                let labels:Vec<_>=rows.iter().map(|(_,name)|name.as_str()).collect();
                let owner=Id::new(("synthetic-command-editor",draft.revision()));
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()},|ui|{
                    focus.begin(ui,None,confirm);
                    let (neutral,repeat)=raw_neutral(ui,true);
                    let allow=draft.allow_pass(ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard(),neutral,repeat);
                    if !allow { focus.take_press(); }
                    let outcome=sp_dropdown_overlay_owned(ui,&mut focus,screen,title,&labels,selected,scale,owner,Id::new("native-row"),false);
                    let hit=focus.current.and_then(|id|ui.ctx().read_response(id)).map(|r|r.interact_rect);
                    result=(outcome,allow,hit);
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                result
            };
            let open=frame(&mut d,vec![],false);
            assert_eq!(open.0,SpDropdownOutcome::Open);
            assert!(!open.1);
            let point=open.2.expect("visible main row").center();
            let click=|p,pressed|Event::PointerButton{pos:p,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
            assert_eq!(frame(&mut d,vec![Event::PointerMoved(point),click(point,true)],false).0,SpDropdownOutcome::Open);
            // An independently changed draft owner retires the held old Main
            // contact. Its up must not choose the new target/activator row.
            assert_eq!(d.choose(Row::Main(1)),Decision::Continue);
            let released=frame(&mut d,vec![click(point,false)],false);
            assert_eq!(released.0,SpDropdownOutcome::Open);
            assert!(!released.1);
            let ready=frame(&mut d,vec![],false);
            assert!(ready.1);
            let hit=ready.2.expect("new target row").center();
            assert_eq!(frame(&mut d,vec![Event::PointerMoved(hit),click(hit,true)],false).0,SpDropdownOutcome::Open);
            let chosen=frame(&mut d,vec![click(hit,false)],false);
            assert!(chosen.1);
            let SpDropdownOutcome::Selected(i)=chosen.0 else{panic!("fresh complete tap");};
            let row=d.options().1[i].0;
            assert_eq!(d.choose(row),Decision::Continue);
            assert!(matches!(d.page,Page::Target(Slot::Main(1))));
            let revision=d.revision();
            assert!(d.back());
            assert_ne!(d.revision(),revision);
            assert_eq!(d.options().1[d.options().2].0,Row::EditTarget(Slot::Main(1)));
            // First replacement paint cannot consume the same old B/A batch.
            assert!(!frame(&mut d,vec![],true).1);
            frame(&mut d,vec![],false);
            let controller=frame(&mut d,vec![],true);
            assert!(controller.1);
            assert!(matches!(controller.0,SpDropdownOutcome::Selected(_)));
        }
    }

    #[test]
    fn w52_native_command_real_keyboard_hold_drains_across_b_and_fresh_edge_rearms(){
        use egui::{Context,Event,Key,Modifiers,RawInput,Rect,Pos2,vec2};
        let ctx=Context::default();
        let mut draft=Draft::new(Some(NativeTarget::X),None).unwrap();
        draft.choose(Row::Main(1));
        draft.choose(Row::EditTarget(Slot::Main(1)));
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(900.0,500.0));
        let mut now=1.0;
        let mut frame=|d:&mut Draft,events:Vec<Event>,pad_neutral:bool|{
            now+=0.05;
            let mut armed=false;
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()},|ui|{
                let (neutral,repeat)=raw_neutral(ui,pad_neutral);
                armed=d.allow_pass(ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard(),neutral,repeat);
            });
            crate::test_textures::finish_frame(&ctx,&mut out);armed
        };
        let key=|pressed,repeat|Event::Key{key:Key::Enter,physical_key:None,pressed,repeat,modifiers:Modifiers::NONE};
        assert!(!frame(&mut draft,vec![key(true,false)],false));
        assert!(draft.back());
        assert!(!frame(&mut draft,vec![key(true,true)],false));
        assert!(!frame(&mut draft,vec![key(false,false)],false),"keyboard up alone is not native face neutral");
        assert!(!frame(&mut draft,vec![],true),"actual combined neutral frame drains");
        assert!(frame(&mut draft,vec![key(true,false)],true),"fresh independent press");
        let (_,rows,selected)=draft.options();
        assert_eq!(rows[selected].0,Row::EditTarget(Slot::Main(1)));
        assert!(!draft.changed());
    }

    #[test]
    fn w52_command_focus_return_drains_old_pad_before_committing_exact_timing() {
        use egui::{Context, Event, RawInput};
        use Row::*;

        let ctx = Context::default();
        let program = NativeCommandProgram { commands: vec![NativeCommand {
            id: 17, target: NativeTarget::X,
            activator: NativeActivator::LongPress { hold_ms: 1500 },
            subcommands: vec![NativeTarget::Y],
        }] };
        let mut draft = Draft::new(None, Some(&program)).unwrap();
        assert_eq!(draft.choose(Main(17)), Decision::Continue);
        assert_eq!(draft.choose(EditTiming(17)), Decision::Continue);
        let selected = |draft: &Draft| {
            let (_, rows, row) = draft.options();
            rows[row].0
        };
        assert_eq!(selected(&draft), ChooseTiming(1500));
        let mut frame = |draft: &mut Draft, focused, events, face_pressed| {
            let mut allowed = false;
            let pad_neutral = face_neutral([(if face_pressed { 0x1000 } else { 0 }, 0)]);
            let mut output = ctx.run_ui(RawInput { focused, events, ..Default::default() }, |ui| {
                let (neutral, pass) = raw_neutral(ui, pad_neutral);
                allowed = draft.allow_pass(
                    ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard(),
                    neutral, pass,
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            allowed
        };
        assert!(!frame(&mut draft, true, vec![], false)); // first neutral arms
        assert!(frame(&mut draft, true, vec![], false));
        assert!(!frame(&mut draft, false, vec![Event::WindowFocused(false)], true));
        assert!(!frame(&mut draft, true, vec![Event::WindowFocused(true)], true));
        assert!(!frame(&mut draft, true, vec![], true)); // old hold still down
        assert_eq!(selected(&draft), ChooseTiming(1500));
        assert!(!draft.changed());
        assert!(!frame(&mut draft, true, vec![], false)); // drain released frame
        assert!(frame(&mut draft, true, vec![], true)); // only fresh A
        assert_eq!(draft.choose(ChooseTiming(2000)), Decision::Continue);
        assert!(draft.back());
        assert_eq!(draft.choose(Cancel), Decision::Cancel);
        assert_eq!(program.commands[0].activator, NativeActivator::LongPress { hold_ms: 1500 });
        assert_eq!(program.commands[0].subcommands, [NativeTarget::Y]);
    }

    #[test]
    fn w52_native_command_nested_return_selects_surviving_exact_target_and_drains_hold(){
        use Row::*;
        let mut d=Draft::new(Some(NativeTarget::X),None).unwrap();
        let selected=|d:&Draft|{let (_,rows,i)=d.options();rows[i].0};
        assert!(!d.allow_pass(true,false,InputPass::Live));
        assert!(!d.allow_pass(true,false,InputPass::Repeated));
        assert!(!d.allow_pass(false,true,InputPass::Live));
        assert!(!d.allow_pass(true,true,InputPass::Live),"real neutral frame is drained");
        assert!(d.allow_pass(true,false,InputPass::Live));
        assert_eq!(d.choose(AddMain),Decision::Continue);
        assert!(!d.allow_pass(true,false,InputPass::Live),"held cannot activate next page");
        assert!(!d.allow_pass(true,false,InputPass::Repeated));
        assert!(!d.allow_pass(true,true,InputPass::Live));
        assert!(!d.allow_pass(true,false,InputPass::Repeated),"repeated keyboard edge rejected");
        assert!(d.allow_pass(true,false,InputPass::Live));
        assert_eq!(d.choose(ChooseTarget(NativeTarget::B)),Decision::Continue);
        assert_eq!(d.choose(AddSub(2)),Decision::Continue);
        assert_eq!(d.choose(ChooseTarget(NativeTarget::Y)),Decision::Continue);
        assert_eq!(selected(&d),OpenSub(2,0));
        assert_eq!(d.choose(AddSub(2)),Decision::Continue);
        assert_eq!(d.choose(ChooseTarget(NativeTarget::X)),Decision::Continue);
        assert_eq!(selected(&d),OpenSub(2,1));
        assert_eq!(d.command(2).unwrap().subcommands,[NativeTarget::Y,NativeTarget::X]);
        assert_eq!(d.choose(OpenSub(2,1)),Decision::Continue);
        assert_eq!(d.choose(MoveSub(2,1,false)),Decision::Continue);
        assert_eq!(d.command(2).unwrap().subcommands,[NativeTarget::X,NativeTarget::Y]);
        // Keep the same direction at the boundary; another confirm cannot undo the move.
        let boundary=MoveSub(2,0,false);
        let moved_revision=d.revision();
        assert_eq!(selected(&d),boundary);
        assert_eq!(d.choose(boundary),Decision::Continue);
        assert_eq!(d.revision(),moved_revision);
        assert_eq!(selected(&d),boundary);
        assert_eq!(d.command(2).unwrap().subcommands,[NativeTarget::X,NativeTarget::Y]);
        assert!(d.back());assert_eq!(selected(&d),OpenSub(2,0));
        assert_eq!(d.choose(OpenSub(2,1)),Decision::Continue);
        assert_eq!(d.choose(RemoveSub(2,1)),Decision::Continue);
        assert_eq!(selected(&d),OpenSub(2,0));
        assert_eq!(d.choose(OpenSub(2,0)),Decision::Continue);
        assert_eq!(d.choose(RemoveSub(2,0)),Decision::Continue);
        assert_eq!(selected(&d),AddSub(2));
        assert_eq!(d.choose(RemoveMain(2)),Decision::Continue);
        assert_eq!(selected(&d),Main(1));
        assert_eq!(d.choose(Main(1)),Decision::Continue);
        assert_eq!(d.choose(RemoveMain(1)),Decision::Continue);
        assert_eq!(selected(&d),AddMain);
        assert_eq!(d.choose(Cancel),Decision::Cancel);
        assert!(face_neutral([(0,0),(0x4000,0)]));
        assert!(!face_neutral([(0x1000,0),(0,0)]));
        assert!(!face_neutral([(0,0x2000)]));
    }

    #[test]
    fn w52_pad_command_timing_roundtrip_keeps_nonpreset_values_by_command_and_kind(){
        use Row::*;
        let starting=NativeCommandProgram{commands:vec![
            NativeCommand{id:7,target:NativeTarget::X,activator:NativeActivator::LongPress{hold_ms:647},
                subcommands:vec![NativeTarget::Y,NativeTarget::B]},
            NativeCommand{id:11,target:NativeTarget::Y,activator:NativeActivator::DoublePress{window_ms:357},
                subcommands:vec![NativeTarget::X]},
        ]};
        let mut d=Draft::new(None,Some(&starting)).unwrap();
        let selected=|d:&Draft|{let (_,rows,i)=d.options();rows[i].0};
        let long=NativeActivator::LongPress{hold_ms:500};
        let double=NativeActivator::DoublePress{window_ms:300};
        d.choose(Main(7));
        d.choose(EditTiming(7));
        assert_eq!(selected(&d),ChooseTiming(647));
        assert_eq!(d.choose(ChooseTiming(646)),Decision::Continue,"unlisted duration cannot silently submit");
        assert_eq!(selected(&d),ChooseTiming(647));
        assert!(d.back());
        d.choose(EditActivator(7));
        assert_eq!(selected(&d),ChooseActivator(long));
        assert!(d.options().1.iter().any(|(r,label)|*r==ChooseActivator(long)&&label.contains("647 ms")));
        assert!(d.back());
        assert!(!d.changed());
        d.choose(EditActivator(7));
        d.choose(ChooseActivator(double));
        d.choose(EditTiming(7));
        d.choose(ChooseTiming(400));
        d.choose(EditActivator(7));
        d.choose(ChooseActivator(long));
        d.choose(EditTiming(7));
        assert_eq!(selected(&d),ChooseTiming(647));
        d.choose(ChooseTiming(750));
        d.choose(EditActivator(7));
        d.choose(ChooseActivator(NativeActivator::Press));
        d.choose(EditActivator(7));
        d.choose(ChooseActivator(double));
        d.choose(EditTiming(7));
        assert_eq!(selected(&d),ChooseTiming(400));
        assert!(d.back());
        d.choose(EditActivator(7));
        d.choose(ChooseActivator(long));
        d.choose(EditTiming(7));
        assert_eq!(selected(&d),ChooseTiming(750));
        assert!(d.back());
        d.choose(OpenSub(7,1));
        d.choose(MoveSub(7,1,false));
        assert!(d.back());
        assert_eq!(selected(&d),OpenSub(7,0));
        d.choose(MoveMain(7,true));
        assert!(d.back());
        assert_eq!(selected(&d),Main(7));
        d.choose(Main(11));
        d.choose(EditTiming(11));
        assert_eq!(selected(&d),ChooseTiming(357),"another command retains its independent exact value");
        assert!(d.back());assert!(d.back());
        let Decision::Save(NativeCommandEdit::Program(p))=d.choose(Save) else{panic!("explicit proposal");};
        assert!(p.valid());
        assert_eq!(p.commands[0],starting.commands[1]);
        assert_eq!(p.commands[1],NativeCommand{id:7,target:NativeTarget::X,activator:NativeActivator::LongPress{hold_ms:750},
            subcommands:vec![NativeTarget::B,NativeTarget::Y]});
        assert_eq!(d.choose(Cancel),Decision::Cancel);
        let mut reopened=Draft::new(None,Some(&starting)).unwrap();
        reopened.choose(Main(7));reopened.choose(EditTiming(7));
        assert_eq!(selected(&reopened),ChooseTiming(647),"cancel leaves source unchanged");
        assert!(reopened.back());assert!(reopened.back());
        assert_eq!(reopened.choose(Save),Decision::Unchanged);
        let mut committed=Draft::new(None,Some(&p)).unwrap();
        committed.choose(Main(7));committed.choose(EditTiming(7));
        assert_eq!(selected(&committed),ChooseTiming(750),"saved exact value survives reopen");
    }

    #[test]
    fn m24s_native_command_loss_retires_input_and_missing_row_never_selects_other_command(){
        use Row::*;
        let starting=NativeCommandProgram{commands:vec![
            NativeCommand{id:7,target:NativeTarget::X,activator:NativeActivator::LongPress{hold_ms:647},subcommands:vec![NativeTarget::B]},
            NativeCommand{id:11,target:NativeTarget::X,activator:NativeActivator::DoublePress{window_ms:357},subcommands:vec![NativeTarget::Y]},
        ]};
        let mut d=Draft::new(None,Some(&starting)).unwrap();
        d.choose(Main(11));d.choose(OpenSub(11,0));d.choose(EditTarget(Slot::Sub(11,0)));
        assert!(!d.allow_pass(true,true,InputPass::Live));assert!(d.allow_pass(true,false,InputPass::Live));
        let prior=d.revision();d.retire_input();assert_ne!(prior,d.revision());
        assert!(!d.allow_pass(true,false,InputPass::Live));assert!(!d.allow_pass(true,true,InputPass::Live));
        assert!(d.allow_pass(true,false,InputPass::Live));assert!(d.back());assert!(d.back());
        assert!(d.back());assert_eq!(d.options().1[d.options().2].0,Main(11));
        d.focus=Some(Main(999));assert_eq!(d.options().1[d.options().2].0,Cancel);
        assert_eq!(d.choose(Cancel),Decision::Cancel);assert!(!d.changed());
        assert!(exact_return_scope((&"drive-key",&7),(Some(&"drive-key"),Some(&7))));
        assert!(!exact_return_scope((&"drive-key",&7),(Some(&"walk-key"),Some(&7))));
        assert!(!exact_return_scope((&"drive-key",&7),(Some(&"drive-key"),Some(&8))));
    }

    #[test]
    fn m26a_sparse_back_grip_ids_keep_both_activators_subcommand_order_and_cancel_scope() {
        use NativeTarget as T;
        use Row::*;
        let mk=|id,target| NativeCommand {id,target,activator:NativeActivator::Press,subcommands:vec![]};
        let saved=NativeCommandProgram {commands:vec![mk(1,T::A),mk(u32::MAX-1,T::B)]};
        let other=NativeCommandProgram {commands:vec![mk(1,T::Y)]};
        let mut draft=Draft::new(None,Some(&saved)).unwrap();
        let mut other_draft=Draft::new(None,Some(&other)).unwrap();
        let step=|d:&mut Draft,row|{
            assert!(d.options().1.iter().any(|(r,_)|*r==row),"missing live row: {row:?}");
            assert_eq!(d.choose(row),Decision::Continue);
        };
        // Remove a saved ID, then allocate on either side of u32::MAX. A
        // command created after wrap must not take the removed command's ID.
        step(&mut draft,Main(1)); step(&mut draft,RemoveMain(1));
        step(&mut draft,AddMain); step(&mut draft,ChooseTarget(T::X));
        step(&mut draft,EditActivator(u32::MAX));
        step(&mut draft,ChooseActivator(NativeActivator::LongPress{hold_ms:500}));
        for target in [T::A,T::B,T::Y] {
            step(&mut draft,AddSub(u32::MAX)); step(&mut draft,ChooseTarget(target));
        }
        step(&mut draft,OpenSub(u32::MAX,2));
        step(&mut draft,MoveSub(u32::MAX,2,false));
        assert!(draft.back()); assert!(draft.back());
        step(&mut draft,AddMain); step(&mut draft,ChooseTarget(T::Y));
        step(&mut draft,EditActivator(2));
        step(&mut draft,ChooseActivator(NativeActivator::DoublePress{window_ms:300}));
        assert!(draft.back());
        let Decision::Save(NativeCommandEdit::Program(proposal))=draft.choose(Save)
            else {panic!("explicit save required")};
        assert!(proposal.valid());
        assert_eq!(proposal.commands.iter().map(|c|c.id).collect::<Vec<_>>(),
            vec![u32::MAX-1,u32::MAX,2]);
        assert_eq!(proposal.commands[1].targets().collect::<Vec<_>>(),vec![T::X,T::A,T::Y,T::B]);
        assert_eq!(proposal.commands[1].activator,NativeActivator::LongPress{hold_ms:500});
        assert_eq!(proposal.commands[2].activator,NativeActivator::DoublePress{window_ms:300});
        // Other action-set/source with the same ID remains independent.
        step(&mut other_draft,Main(1)); step(&mut other_draft,EditActivator(1));
        step(&mut other_draft,ChooseActivator(NativeActivator::LongPress{hold_ms:500}));
        assert!(other_draft.back()); assert_eq!(other_draft.choose(Cancel),Decision::Cancel);
        assert_eq!(Draft::new(None,Some(&other)).unwrap().choose(Save),Decision::Unchanged);
        assert_eq!(saved.commands.len(),2);
        // A reopened valid program already containing MAX must also expose Add.
        let mut again=Draft::new(None,Some(&proposal)).unwrap();
        step(&mut again,AddMain); step(&mut again,ChooseTarget(T::X));
        assert!(again.command(1).is_some()); // not reserved by the reopened program
    }

    #[test]
    fn w52_native_command_draft_add_sub_reorder_restore_and_cancel_are_not_writes(){
        use Row::*;
        let mut d=Draft::new(Some(NativeTarget::X),None).unwrap();
        assert_eq!(d.choose(Save),Decision::Unchanged);
        assert_eq!(d.choose(AddMain),Decision::Continue);
        assert_eq!(d.choose(ChooseTarget(NativeTarget::B)),Decision::Continue);
        assert_eq!(d.choose(AddSub(2)),Decision::Continue);
        assert_eq!(d.choose(ChooseTarget(NativeTarget::Y)),Decision::Continue);
        assert_eq!(d.choose(EditActivator(2)),Decision::Continue);
        assert_eq!(d.choose(ChooseActivator(NativeActivator::DoublePress{window_ms:300})),Decision::Continue);
        assert_eq!(d.choose(EditTiming(2)),Decision::Continue);
        assert_eq!(d.choose(ChooseTiming(400)),Decision::Continue);
        assert_eq!(d.choose(MoveMain(2,false)),Decision::Continue);
        assert!(d.back());
        let Decision::Save(NativeCommandEdit::Program(p))=d.choose(Save) else{panic!("explicit save proposal");};
        assert!(p.valid());
        assert_eq!(p.commands.iter().map(|c|c.id).collect::<Vec<_>>(),vec![2,1]);
        assert_eq!(p.commands[0].subcommands,vec![NativeTarget::Y]);
        assert_eq!(p.commands[0].activator,NativeActivator::DoublePress{window_ms:400});
        assert_eq!(d.choose(Inherit),Decision::Continue);
        assert_eq!(d.choose(Cancel),Decision::Cancel);
        let mut d=Draft::new(None,None).unwrap();
        assert_eq!(d.choose(Unbound),Decision::Continue);
        assert_eq!(d.choose(Save),Decision::Save(NativeCommandEdit::Unbound));
    }

    #[test]
    fn m28j_multiple_bindings_remove_previous_and_discard_guard_keep_exact_target_and_edits() {
        use NativeTarget as T;
        use Row::*;
        let saved = NativeCommandProgram { commands: vec![
            NativeCommand { id: 10, target: T::A, activator: NativeActivator::Press, subcommands: vec![] },
            NativeCommand { id: 20, target: T::A, activator: NativeActivator::LongPress { hold_ms: 500 },
                subcommands: vec![T::B, T::X, T::Y] },
            NativeCommand { id: 30, target: T::Lt, activator: NativeActivator::DoublePress { window_ms: 300 },
                subcommands: vec![T::Rb] },
        ] };
        let mut draft = Draft::new(None, Some(&saved)).unwrap();
        let selected = |d: &Draft| { let (_, rows, i) = d.options(); rows[i].0 };
        // Unchanged root closes immediately on Back.
        assert!(!draft.back());
        // Multiple commands are numbered distinctly even when targets match.
        let (_, list_rows, _) = draft.options();
        assert!(list_rows[0].1.starts_with("1. ") && list_rows[1].1.starts_with("2. ") && list_rows[2].1.starts_with("3. "));
        // Removing item 1 selects surviving command 20 without shifting IDs.
        assert_eq!(draft.choose(Main(10)), Decision::Continue);
        assert_eq!(draft.choose(RemoveMain(10)), Decision::Continue);
        assert_eq!(selected(&draft), Main(20));
        // Edit command 20's subcommands: remove subcommand 0 (B), then verify
        // Page::Sub resolves by exact target rather than stale positional index.
        assert_eq!(draft.choose(Main(20)), Decision::Continue);
        assert_eq!(draft.choose(OpenSub(20, 0)), Decision::Continue);
        assert_eq!(draft.choose(RemoveSub(20, 0)), Decision::Continue);
        assert_eq!(selected(&draft), OpenSub(20, 0));
        assert_eq!(draft.choose(OpenSub(20, 0)), Decision::Continue);
        let (_, sub_rows, _) = draft.options();
        assert!(sub_rows[0].1.contains(T::X.label()));
        // If Page::Sub ever holds a removed target, it fails closed to Back only.
        draft.page = Page::Sub(20, T::B);
        let (_, stale_rows, _) = draft.options();
        assert_eq!(stale_rows.len(), 1);
        assert_eq!(stale_rows[0].0, Back);
        assert!(draft.back());
        assert_eq!(selected(&draft), AddSub(20));
        assert!(draft.back());
        assert_eq!(selected(&draft), Main(20));
        // Accidental B/Esc/outside dismissal with unsaved edits opens Discard
        // focused on Back rather than dropping edits; a second B returns to List.
        assert!(draft.changed());
        assert!(draft.back());
        assert_eq!(selected(&draft), Back);
        assert_eq!(draft.options().0, t!("Discard unsaved changes?"));
        assert!(draft.back());
        assert_eq!(selected(&draft), Main(20));
        assert!(draft.changed());
        let Decision::Save(NativeCommandEdit::Program(out)) = draft.choose(Save)
            else { panic!("save after keeping edits"); };
        assert!(out.valid());
        assert_eq!(out.commands.iter().map(|c| c.id).collect::<Vec<_>>(), vec![20, 30]);
        assert_eq!(out.commands[0].subcommands, vec![T::X, T::Y]);
        assert_eq!(out.commands[1].activator, NativeActivator::DoublePress { window_ms: 300 });
        // Explicit Discard on the guard cancels cleanly.
        assert!(draft.back());
        assert_eq!(draft.choose(Cancel), Decision::Cancel);
        // Removing the sole added command on an Unbound source preserves Unbound.
        let mut unbound = Draft::new(Some(T::Unbound), None).unwrap();
        assert_eq!(unbound.choose(AddMain), Decision::Continue);
        assert_eq!(unbound.choose(ChooseTarget(T::X)), Decision::Continue);
        assert_eq!(unbound.choose(RemoveMain(1)), Decision::Continue);
        assert!(!unbound.changed());
        assert_eq!(unbound.choose(Save), Decision::Unchanged);
    }

    #[test]
    fn m28j_command_dropdown_b_touch_and_one_frame_tap_preserve_draft_at_high_scale() {
        use crate::bigpicture::{focus::Focus, paint, steam_ui::primitives::{sp_dropdown_overlay_owned, SpDropdownOutcome}};
        use egui::{Context, Event, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};
        for scale in [1.0, 1.42, 1.5] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0));
            let mut focus = Focus::default();
            let mut draft = Draft::new(Some(NativeTarget::X), None).unwrap();
            let mut now = 1.0;
            let mut frame = |d: &mut Draft, events: Vec<Event>, confirm: bool| {
                now += 0.05;
                let mut result = (SpDropdownOutcome::Open, false, None);
                let (title, rows, selected) = d.options();
                let labels: Vec<_> = rows.iter().map(|(_, name)| name.as_str()).collect();
                let owner = Id::new(("m28j-cmd-draft", d.revision()));
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                    focused: true, events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, confirm);
                    let (neutral, pass) = raw_neutral(ui, true);
                    let allow = d.allow_pass(ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard(), neutral, pass);
                    if !allow { focus.take_press(); }
                    let outcome = sp_dropdown_overlay_owned(ui, &mut focus, screen, title, &labels,
                        selected, scale, owner, Id::new("m28j-origin"), false);
                    let hit = focus.current.and_then(|id| ui.ctx().read_response(id)).map(|r| r.interact_rect);
                    result = (outcome, allow, hit);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                result
            };
            let click = |p, pressed| Event::PointerButton { pos: p, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            // A same-frame down+up tap on the replacement paint must not arm neutral.
            let p = pos2(450.0, 250.0);
            assert!(!frame(&mut draft, vec![click(p, true), click(p, false)], false).1);
            assert!(!frame(&mut draft, vec![], false).1, "needs a real neutral frame to arm");
            assert!(frame(&mut draft, vec![], false).1);
            // Make an edit: add a second command with Long Press + subcommand.
            assert_eq!(draft.choose(Row::AddMain), Decision::Continue);
            assert_eq!(draft.choose(Row::ChooseTarget(NativeTarget::Y)), Decision::Continue);
            assert_eq!(draft.choose(Row::EditActivator(2)), Decision::Continue);
            assert_eq!(draft.choose(Row::ChooseActivator(NativeActivator::LongPress { hold_ms: 500 })), Decision::Continue);
            assert_eq!(draft.choose(Row::AddSub(2)), Decision::Continue);
            assert_eq!(draft.choose(Row::ChooseTarget(NativeTarget::B)), Decision::Continue);
            assert!(draft.back());
            assert!(draft.changed());
            assert!(!frame(&mut draft, vec![], false).1);
            // Outside click / Esc on dirty root triggers Discard guard, not loss.
            let esc = Event::Key { key: Key::Escape, physical_key: None, pressed: true,
                repeat: false, modifiers: Modifiers::NONE };
            let esc_up = Event::Key { key: Key::Escape, physical_key: None, pressed: false,
                repeat: false, modifiers: Modifiers::NONE };
            let cancelled = frame(&mut draft, vec![esc], false);
            assert_eq!(cancelled.0, SpDropdownOutcome::Cancelled);
            assert!(cancelled.1);
            assert!(draft.back(), "dirty root opens discard confirmation instead of closing");
            assert_eq!(draft.options().0, t!("Discard unsaved changes?"));
            // Held Escape does not arm Discard; releasing Escape drains then arms.
            assert!(!frame(&mut draft, vec![], false).1);
            assert!(!frame(&mut draft, vec![esc_up], false).1);
            // Confirming default focused Back returns to List with edits intact.
            let keep = frame(&mut draft, vec![], true);
            assert!(keep.1);
            let SpDropdownOutcome::Selected(idx) = keep.0 else { panic!("keep editing"); };
            assert_eq!(draft.choose(draft.options().1[idx].0), Decision::Continue);
            assert!(draft.changed());
            assert_eq!(draft.options().1[draft.options().2].0, Row::Main(2));
            let Decision::Save(NativeCommandEdit::Program(saved)) = draft.choose(Row::Save)
                else { panic!("expected saved program"); };
            assert_eq!(saved.commands.len(), 2);
            assert_eq!(saved.commands[1].subcommands, vec![NativeTarget::B]);
        }
    }

    #[test]
    fn m29e_command_draft_awaiting_paint_and_subcommand_return_position_across_back() {
        use NativeTarget as T;
        use Row::*;

        let saved = NativeCommandProgram { commands: vec![
            NativeCommand {
                id: 3, target: T::X,
                activator: NativeActivator::LongPress { hold_ms: 500 },
                subcommands: vec![T::A, T::B, T::Y],
            },
        ] };
        let mut draft = Draft::new(None, Some(&saved)).unwrap();
        let selected = |d: &Draft| { let (_, rows, i) = d.options(); rows[i].0 };
        assert!(draft.awaiting_paint());
        // Discarded / non-real pass must not clear awaiting_paint.
        assert!(!draft.allow_pass(false, true, InputPass::Live));
        assert!(draft.awaiting_paint());
        // First real neutral paint clears awaiting_paint and arms the page.
        assert!(!draft.allow_pass(true, true, InputPass::Live));
        assert!(!draft.awaiting_paint());
        assert!(draft.allow_pass(true, false, InputPass::Live));
        // Losing window focus retires input and requires a fresh paint again.
        draft.retire_input();
        assert!(draft.awaiting_paint());
        assert!(!draft.allow_pass(true, true, InputPass::Live));
        assert!(!draft.awaiting_paint());

        // Enter subcommand 2 (Y), move it up to slot 1, edit its target to Rb,
        // and verify Back restores exact positions at every level and guards Discard.
        assert_eq!(draft.choose(Main(3)), Decision::Continue);
        assert!(draft.awaiting_paint());
        assert_eq!(draft.choose(OpenSub(3, 2)), Decision::Continue);
        assert!(draft.awaiting_paint());
        assert_eq!(draft.choose(MoveSub(3, 2, false)), Decision::Continue);
        assert_eq!(selected(&draft), MoveSub(3, 1, false));
        assert_eq!(draft.choose(EditTarget(Slot::Sub(3, 1))), Decision::Continue);
        assert!(draft.awaiting_paint());
        assert_eq!(draft.choose(ChooseTarget(T::Rb)), Decision::Continue);
        assert_eq!(selected(&draft), EditTarget(Slot::Sub(3, 1)));
        assert!(draft.awaiting_paint());
        assert!(draft.back());
        assert_eq!(selected(&draft), OpenSub(3, 1));
        assert!(draft.awaiting_paint());
        assert!(draft.back());
        assert_eq!(selected(&draft), Main(3));
        assert!(draft.awaiting_paint());
        assert!(draft.changed());
        assert!(draft.back());
        assert_eq!(draft.options().0, t!("Discard unsaved changes?"));
        assert_eq!(selected(&draft), Back);
        assert!(draft.awaiting_paint());
        assert!(draft.back());
        assert_eq!(selected(&draft), Main(3));
        assert!(draft.awaiting_paint());
    }

    // Real owned dropdown and input-pass gate; all proposals remain local.
    struct StatusPaint {
        text: String,
        bounds: egui::Rect,
        clip: egui::Rect,
        band: egui::Rect,
        overlay: egui::Rect,
        card: Option<egui::Rect>,
        compact: bool,
        elided: bool,
    }
    struct DraftFrames {
        ctx:egui::Context,
        textures:crate::test_textures::FrameTextures,
        focus:crate::bigpicture::focus::Focus,
        now:f64,
        scale:f32,
        screen_size:egui::Vec2,
        text_pct:u8,
        owner_turn:u64,
        window_focused:bool,
        status:Option<StatusPaint>,
    }
    impl DraftFrames {
        fn new(scale:f32)->Self {
            let ctx=egui::Context::default();ui::install_fonts(&ctx);
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
            Self{ctx,textures:Default::default(),focus:Default::default(),now:1.0,scale,
                screen_size:egui::vec2(900.0,500.0),text_pct:100,owner_turn:0,window_focused:true,status:None}
        }
        fn frame(&mut self,d:&mut Draft,dir:Option<crate::bigpicture::focus::Dir>,confirm:bool,
            events:Vec<egui::Event>)->(Option<Row>,bool,Option<Row>,Option<egui::Rect>) {
            self.frame_observing_input(d,dir,confirm,events,|_|{})
        }
        fn frame_observing_input(&mut self,d:&mut Draft,dir:Option<crate::bigpicture::focus::Dir>,confirm:bool,
            events:Vec<egui::Event>,mut observe:impl FnMut(&egui::InputState))->(Option<Row>,bool,Option<Row>,Option<egui::Rect>) {
            use crate::bigpicture::steam_ui::primitives::{sp_dropdown_overlay_owned,sp_dropdown_owned_visible_focus,SpDropdownOutcome};
            self.now+=0.05;
            let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,self.screen_size);
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&self.ctx,self.text_pct);
            let mut result=(None,false,None,None);
            let mut foreign_missing=false;
            let mut expected_status=None;
            let scale=self.scale;
            let focus=&mut self.focus;
            let turn=self.owner_turn;
            let focused=self.window_focused;
            let mut out=self.ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(self.now),focused,events,..Default::default()},|ui| {
                if ui.ctx().current_pass_index()==0 {ui.input(&mut observe);}
                focus.begin(ui,dir,confirm);
                let (mut title,mut rows,mut selected)=d.options();
                let critical=d.critical_status_label();
                let banner=layout_status_banner_with_priority(ui.painter(),screen,24.0*scale,scale,&d.status_label(false),
                    critical.as_deref().map(|status|(status,title)),egui::Color32::WHITE);
                let actual=ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard();
                if d.observe_status_layout(banner.compact,actual){(title,rows,selected)=d.options();}
                let title=banner.dropdown_title(title);
                let labels:Vec<_>=rows.iter().map(|(_,label)|label.as_str()).collect();
                let (neutral,pass)=raw_neutral(ui,!confirm);
                let live=raw_input_live(ui);
                if actual && !live { d.retire_input(); }
                let allow=d.allow_pass(actual,neutral,pass) && live;
                let owner=egui::Id::new(("w53-command-draft",turn,d.revision()));
                if !allow{focus.take_press();}
                let outcome=sp_dropdown_overlay_owned(ui,focus,banner.overlay_screen,title,&labels,selected,scale,owner,egui::Id::new("opener"),false);
                let observed=sp_dropdown_owned_visible_focus(ui,focus,owner,title,&labels,selected).map(|i|rows[i].0);
                let foreign=sp_dropdown_owned_visible_focus(ui,focus,owner.with("foreign"),title,&labels,selected);
                if let Some(row)=observed{d.remember_painted_focus(row);}
                let hit=focus.current.and_then(|id|ui.ctx().read_response(id)).map(|r|r.interact_rect);
                let picked=match outcome {SpDropdownOutcome::Selected(i) if allow=>Some(rows[i].0),_=>None};
                result=(picked,allow,observed,hit);
                paint_status_banner(ui,&banner,egui::Color32::WHITE);
                expected_status=Some((banner.galley.job.text.clone(),banner.banner_band,banner.overlay_screen,banner.compact));
                foreign_missing=foreign.is_none();
            });
            let mut status=None;
            self.textures.with_frame(&mut out,|_,output|{
                if let Some((expected,band,overlay,compact))=&expected_status{
                    let card=output.shapes.iter().find_map(|shape|match &shape.shape{
                        egui::Shape::Rect(r) if r.fill==crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_6=>Some(r.rect),
                        _=>None,
                    });
                    status=output.shapes.iter().find_map(|shape|match &shape.shape{
                        egui::Shape::Text(t) if t.galley.job.text==*expected=>Some(StatusPaint{
                            text:t.galley.job.text.clone(),bounds:t.galley.rect.translate(t.pos.to_vec2()),
                            clip:shape.clip_rect,band:*band,overlay:*overlay,card,compact:*compact,elided:t.galley.elided,
                        }),
                        _=>None,
                    });
                }
            });
            self.status=status;
            assert!(foreign_missing);
            result
        }
    }
    fn three_commands()->NativeCommandProgram {
        use NativeTarget as T;
        NativeCommandProgram{commands:vec![
            NativeCommand{id:10,target:T::A,activator:NativeActivator::Press,subcommands:vec![]},
            NativeCommand{id:20,target:T::B,activator:NativeActivator::LongPress{hold_ms:500},subcommands:vec![T::A,T::X,T::Y]},
            NativeCommand{id:30,target:T::Lt,activator:NativeActivator::DoublePress{window_ms:300},subcommands:vec![]},
        ]}
    }
    #[test]
    fn w53_command_move_boundary_never_flips_repeat_focus() {
        use egui::{Event,Key,Modifiers,PointerButton};
        use Row::*;
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,||for scale in [1.0,1.42,1.5] {
                let mut frames=DraftFrames::new(scale);
                let program=three_commands();let mut d=Draft::new(None,Some(&program)).unwrap();
                assert_eq!(d.choose(Main(20)),Decision::Continue);
                assert_eq!(d.choose(MoveMain(20,true)),Decision::Continue);
                let row=MoveMain(20,true);
                assert_eq!(d.options().1[d.options().2].0,row);
                assert_eq!(d.commands().iter().map(|c|c.id).collect::<Vec<_>>(),vec![10,30,20]);
                let revision=d.revision();
                assert!(!frames.frame(&mut d,None,true,vec![]).1);
                assert!(!frames.frame(&mut d,None,false,vec![]).1);
                let enter=|pressed,repeat|Event::Key{key:Key::Enter,physical_key:Some(Key::Enter),pressed,repeat,modifiers:Modifiers::NONE};
                // The parent consumed the first press. Seed the actual key in this Context without forwarding a confirm.
                let down=frames.frame(&mut d,None,false,vec![enter(true,false)]);
                assert!(down.1 && down.0.is_none() && frames.ctx.input(|i|i.key_down(Key::Enter)));
                let mut saw_repeat=false;
                let held=frames.frame_observing_input(&mut d,None,true,vec![enter(true,true)],|i|{
                    saw_repeat=i.raw.events.iter().any(|e|matches!(e,Event::Key{key:Key::Enter,pressed:true,repeat:true,..}));
                });
                assert!(saw_repeat,"egui must have normalized a real held Enter repeat");
                assert!(!held.1 && held.0.is_none(),"repeat cannot confirm the selected boundary");
                let released=frames.frame(&mut d,None,false,vec![enter(false,false)]);
                assert!(released.0.is_none() && !frames.ctx.input(|i|i.key_down(Key::Enter)));
                // A separate controller confirm, after the observed key release, still selects exactly this row.
                let fresh=frames.frame(&mut d,None,true,vec![]);
                assert_eq!(fresh.0,Some(row));
                assert_eq!(d.choose(row),Decision::Continue);
                assert_eq!(d.revision(),revision);
                assert_eq!(d.commands().iter().map(|c|c.id).collect::<Vec<_>>(),vec![10,30,20]);
                // Deliberate navigation/selection of the opposite row still works.
                assert_eq!(d.choose(MoveMain(20,false)),Decision::Continue);
                assert_eq!(d.commands().iter().map(|c|c.id).collect::<Vec<_>>(),vec![10,20,30]);
                assert_eq!(d.choose(OpenSub(20,1)),Decision::Continue);
                assert_eq!(d.choose(MoveSub(20,1,true)),Decision::Continue);
                let boundary=MoveSub(20,2,true);
                assert_eq!(d.options().1[d.options().2].0,boundary);
                frames.frame(&mut d,None,false,vec![]);
                let paint=frames.frame(&mut d,None,false,vec![]);
                let point=paint.3.expect("visible boundary row").center();
                let click=|pressed|Event::PointerButton{pos:point,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
                frames.frame(&mut d,None,false,vec![Event::PointerMoved(point),click(true)]);
                let selected=frames.frame(&mut d,None,false,vec![click(false)]);
                assert_eq!(selected.0,Some(boundary));
                assert_eq!(d.choose(boundary),Decision::Continue);
                assert_eq!(d.command(20).unwrap().subcommands,vec![NativeTarget::A,NativeTarget::Y,NativeTarget::X]);
                assert_eq!(d.choose(MoveSub(20,2,false)),Decision::Continue);
                assert_eq!(d.command(20).unwrap().subcommands,program.commands[1].subcommands);
            });
        }
    }
    #[test]
    fn w53_command_discard_back_restores_live_surviving_row() {
        use crate::bigpicture::focus::Dir;
        use Row::*;
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,||for scale in [1.0,1.42,1.5] {
                let mut frame=DraftFrames::new(scale);
                let mut d=Draft::new(None,Some(&three_commands())).unwrap();
                assert_eq!(d.choose(Main(10)),Decision::Continue);
                assert_eq!(d.choose(RemoveMain(10)),Decision::Continue);
                assert_eq!(d.options().1[d.options().2].0,Main(20));
                frame.frame(&mut d,None,false,vec![]);
                assert_eq!(frame.frame(&mut d,None,false,vec![]).2,Some(Main(20)));
                frame.frame(&mut d,Some(Dir::Down),false,vec![]);
                assert_eq!(frame.frame(&mut d,None,false,vec![]).2,Some(Main(30)));
                // Short/normal refit must retain this same actually painted
                // surviving row and consume the old confirm before Discard.
                frame.screen_size=egui::vec2(420.0,198.0);
                assert!(frame.frame(&mut d,None,true,vec![]).0.is_none());
                frame.frame(&mut d,None,false,vec![]);
                assert_eq!(frame.frame(&mut d,None,false,vec![]).2,Some(Main(30)));
                frame.screen_size=egui::vec2(900.0,500.0);
                assert!(frame.frame(&mut d,None,true,vec![]).0.is_none());
                frame.frame(&mut d,None,false,vec![]);
                assert_eq!(frame.frame(&mut d,None,false,vec![]).2,Some(Main(30)));
                // Real painted focus overrides the original selected row.
                assert!(d.back());
                assert_eq!(d.options().1[d.options().2].0,Back);
                frame.frame(&mut d,None,false,vec![]);
                let keep=frame.frame(&mut d,None,true,vec![]);
                assert_eq!(keep.0,Some(Back));
                assert_eq!(d.choose(Back),Decision::Continue);
                assert_eq!(d.options().1[d.options().2].0,Main(30));
                assert!(d.changed());
                assert!(!frame.frame(&mut d,None,true,vec![]).1);
                assert!(!frame.frame(&mut d,None,false,vec![]).1);
                // An explicit later Save proposes but is not a write, and Discard cancels.
                let Decision::Save(NativeCommandEdit::Program(out))=d.choose(Save)else{panic!("explicit proposal")};
                assert_eq!(out.commands.iter().map(|c|c.id).collect::<Vec<_>>(),vec![20,30]);
                assert!(d.back());assert_eq!(d.choose(Cancel),Decision::Cancel);
            });
        }
    }


    #[test]
    fn m42d_owned_timing_waits_for_held_touch_and_preserves_dirty_discard() {
        use crate::bigpicture::focus::Dir;
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        use Row::*;

        for scale in [1.0, 1.5] {
            let timing_draft = |target| {
                let mut d = Draft::new(Some(target), None).unwrap();
                assert_eq!(d.choose(Main(1)), Decision::Continue);
                assert_eq!(d.choose(EditActivator(1)), Decision::Continue);
                assert_eq!(
                    d.choose(ChooseActivator(NativeActivator::LongPress { hold_ms: 500 })),
                    Decision::Continue,
                );
                assert_eq!(d.choose(EditTiming(1)), Decision::Continue);
                assert!(d.changed());
                d
            };
            let mut frames = DraftFrames::new(scale);
            let mut original = timing_draft(NativeTarget::X);
            frames.frame(&mut original, None, false, vec![]);
            let old = frames.frame(&mut original, None, false, vec![]);
            assert_eq!(old.2, Some(ChooseTiming(500)));
            let at = old.3.expect("registered old timing row").center();
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
                phase, pos: at, force: None,
            };
            // A non-primary contact can be active without a projected pointer
            // button. Prove that state on a later frame without a new event.
            frames.frame(&mut original, None, false, vec![touch(TouchPhase::Start)]);

            // Owner epochs represent different input/source and set projections
            // with the same local command ID and the same timing row geometry.
            let mut intermediate = timing_draft(NativeTarget::Y);
            frames.owner_turn = 1;
            let first = frames.frame(&mut intermediate, None, false, vec![]);
            assert!(first.0.is_none() && !first.1);
            let mut held_without_projection = false;
            let quiet = frames.frame_observing_input(
                &mut intermediate, None, false, vec![],
                |i| held_without_projection = i.any_touches() && !i.pointer.any_down(),
            );
            assert!(held_without_projection, "the held contact survived the owner change");
            assert_eq!(quiet.2, Some(ChooseTiming(500)));
            assert!(quiet.3.expect("replacement timing row").contains(at));
            assert!(!quiet.1, "a quiet frame with a held touch is not the neutral frame");
            assert!(frames.frame(&mut intermediate, None, true, vec![]).0.is_none());

            let mut current = timing_draft(NativeTarget::B);
            frames.owner_turn = 2;
            assert!(!frames.frame(&mut current, None, false, vec![]).1);
            let old_release = frames.frame(&mut current, None, true, vec![touch(TouchPhase::End)]);
            assert!(old_release.0.is_none() && !old_release.1);
            assert_eq!(current.command(1).unwrap().activator, NativeActivator::LongPress { hold_ms: 500 });

            // Same-owner focus interruption drives the actual command input
            // retirement predicate. This is not a device or platform OSK test.
            frames.frame(&mut current, None, false, vec![]);
            assert!(frames.frame(&mut current, None, false, vec![]).1);
            frames.window_focused = false;
            let covered = frames.frame(&mut current, None, true, vec![Event::WindowFocused(false)]);
            assert!(covered.0.is_none() && !covered.1);
            frames.window_focused = true;
            let restore = frames.frame(&mut current, None, true, vec![Event::WindowFocused(true)]);
            assert!(restore.0.is_none() && !restore.1);
            assert!(!frames.frame(&mut current, None, false, vec![]).1);

            frames.frame(&mut current, Some(Dir::Down), false, vec![]);
            let ready = frames.frame(&mut current, None, false, vec![]);
            assert_eq!(ready.2, Some(ChooseTiming(750)));
            let at = ready.3.expect("registered fresh timing row").center();
            let click = |pressed| Event::PointerButton {
                pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let down = frames.frame(&mut current, None, false, vec![Event::PointerMoved(at), click(true)]);
            assert!(down.0.is_none());
            let up = frames.frame(&mut current, None, false, vec![click(false)]);
            assert_eq!(up.0, Some(ChooseTiming(750)));
            assert_eq!(current.choose(ChooseTiming(750)), Decision::Continue);
            assert_eq!(current.command(1).unwrap().activator, NativeActivator::LongPress { hold_ms: 750 });
            assert_eq!(original.command(1).unwrap().activator, NativeActivator::LongPress { hold_ms: 500 });
            assert_eq!(intermediate.command(1).unwrap().activator, NativeActivator::LongPress { hold_ms: 500 });

            assert!(current.back(), "return to the dirty command list");
            assert!(current.back(), "Back from the dirty list requires consent");
            assert_eq!(current.page, Page::Discard);
            let covered_confirm = frames.frame(&mut current, None, true, vec![]);
            assert!(covered_confirm.0.is_none() && !covered_confirm.1);
            frames.frame(&mut current, None, false, vec![]);
            let keep = frames.frame(&mut current, None, true, vec![]);
            assert_eq!(keep.0, Some(Back));
            assert_eq!(current.choose(Back), Decision::Continue);
            assert!(current.changed());
            assert_eq!(current.command(1).unwrap().activator, NativeActivator::LongPress { hold_ms: 750 });
            assert!(current.back());
            frames.frame(&mut current, None, false, vec![]);
            frames.frame(&mut current, Some(Dir::Down), false, vec![]);
            let discard = frames.frame(&mut current, None, true, vec![]);
            assert_eq!(discard.0, Some(Cancel));
            assert_eq!(current.choose(Cancel), Decision::Cancel);
        }
    }

    #[test]
    fn w53_command_short_view_keeps_dirty_denial_status_without_stale_confirm() {
        use crate::bigpicture::focus::Dir;
        use egui::{Event,Modifiers,PointerButton};
        use Row::*;
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,||{
                // Effective Auto/manual scale samples are local paint inputs,
                // not actual preference changes. Include enlarged text.
                for (scale,text_pct) in [(1.5,100),(1.42,125),(1.5,150)] {
                    for case in ["clean","dirty","retryable-denial"] {
                        let mut d=Draft::new(None,Some(&three_commands())).unwrap();
                        if case!="clean"{
                            assert_eq!(d.choose(Main(20)),Decision::Continue);
                            assert_eq!(d.choose(OpenSub(20,1)),Decision::Continue);
                            assert_eq!(d.choose(EditTarget(Slot::Sub(20,1))),Decision::Continue);
                            assert_eq!(d.choose(ChooseTarget(NativeTarget::Rb)),Decision::Continue);
                            assert!(d.back()&&d.back());
                            assert!(d.changed());
                            if case=="retryable-denial" {d.save_failed();}
                        }
                        let original=d.original.clone();
                        let edited=d.edit.clone();
                        let mut frame=DraftFrames::new(scale);
                        frame.text_pct=text_pct;
                        let expected=d.critical_status_label();
                        frame.frame(&mut d,None,false,vec![]);
                        frame.frame(&mut d,Some(Dir::Down),false,vec![]);
                        let normal=frame.frame(&mut d,None,false,vec![]);
                        let row=normal.2.expect("fully visible owned row before resize");
                        let rect=normal.3.expect("real prior selectable row rect");
                        let normal_status=frame.status.as_ref().expect("normal persistent status");
                        assert!(!normal_status.elided);
                        if let Some(expected)=&expected {assert!(normal_status.text.contains(expected.as_str()));}
                        let pointer=rect.center();
                        let press=Event::PointerButton{pos:pointer,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE};
                        let release=Event::PointerButton{pos:pointer,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE};
                        assert!(frame.frame(&mut d,None,false,vec![Event::PointerMoved(pointer),press]).0.is_none());
                        frame.screen_size=egui::vec2(420.0,198.0);
                        // Old pointer release crosses the fitted geometry;
                        // no choice or Save may be granted by that edge.
                        assert!(frame.frame(&mut d,None,false,vec![release]).0.is_none());
                        let settled=frame.frame(&mut d,None,false,vec![]);
                        let hit=frame.frame(&mut d,None,false,vec![]);
                        if case!="clean"{
                            let status=frame.status.as_ref().expect("critical status actually painted");
                            assert!(status.compact && !status.elided, "{case} {lang:?} {scale} {text_pct}");
                            assert!(status.text.contains(expected.as_ref().unwrap().as_str()));
                            assert!(status.text.contains(d.options().0));
                            assert!(status.band.contains_rect(status.bounds) && status.clip.contains_rect(status.bounds));
                            assert!(status.band.bottom()<=status.overlay.top());
                            assert!(!status.card.expect("real dropdown card").intersects(status.bounds));
                            assert_eq!(settled.2.or(hit.2),Some(row),"typed surviving row");
                            assert_eq!(hit.2,Some(row));
                            let active=hit.3.expect("real complete row");
                            assert!(status.overlay.contains_rect(active) && !status.band.intersects(active));
                            assert!(active.height()>=crate::bigpicture::paint::row_height(
                                crate::bigpicture::steam_skin::SpMetrics::FIELD_ROW_HEIGHT,scale)-1.0);
                            // Compact status is passive; only the exact live
                            // dropdown choice can activate on a later A.
                            assert_eq!(frame.frame(&mut d,None,true,vec![]).0,Some(row));
                        }else{
                            assert!(expected.is_none());
                            assert!(frame.status.as_ref().is_none_or(|paint|
                                !paint.text.contains(t!("Not saved")) && !paint.text.contains(t!("Could not save controller settings."))));
                            assert!(!d.changed());
                        }
                        frame.screen_size=egui::vec2(900.0,500.0);
                        // A held across replacement presentation must not choose
                        // a new option, then a neutral pass re-arms.
                        assert!(frame.frame(&mut d,None,true,vec![]).0.is_none());
                        frame.frame(&mut d,None,false,vec![]);
                        let restored=frame.frame(&mut d,None,false,vec![]);
                        let full=frame.status.as_ref().expect("normal full banner restored");
                        assert!(!full.compact && !full.elided && full.clip.contains_rect(full.bounds));
                        if case!="clean"{
                            assert_eq!(restored.2,Some(row));
                            assert!(full.text.contains(expected.as_ref().unwrap().as_str()));
                            let Decision::Save(proposal)=d.choose(Save) else {panic!("only explicit Save yields proposal");};
                            assert_eq!(proposal,edited);
                            assert!(d.back());
                            assert_eq!(d.choose(Cancel),Decision::Cancel);
                        }else{
                            assert_eq!(d.choose(Save),Decision::Unchanged);
                            assert!(!d.back());
                        }
                        assert_eq!(d.original,original);
                        assert_eq!(d.edit,edited);
                    }
                }
            });
        }
    }

    #[test]
    fn m29r_command_draft_banner_sits_above_scrim_and_disjoint_from_dropdown_card() {
        use crate::bigpicture::{
            focus::Focus,
            paint,
            steam_skin::SpPalette,
            steam_ui::primitives::{sp_dropdown_overlay_owned, SpDropdownOutcome},
        };
        use egui::{Color32, Context, Id, Pos2, RawInput, Rect, Shape, vec2};

        let mut target_draft = Draft::new(Some(NativeTarget::X), None).unwrap();
        assert_eq!(target_draft.choose(Row::AddMain), Decision::Continue);
        let (target_title, target_rows, target_sel) = target_draft.options();
        assert_eq!(target_rows.len(), 17, "Page::Target has 16 targets + Cancel");
        let target_labels: Vec<_> = target_rows.iter().map(|(_, s)| s.as_str()).collect();

        let inherit_draft = Draft::new(None, None).unwrap();
        assert!(!inherit_draft.changed());

        let mut dirty_draft = Draft::new(Some(NativeTarget::X), None).unwrap();
        assert_eq!(dirty_draft.choose(Row::Inherit), Decision::Continue);
        assert!(dirty_draft.changed());
        let (list_title, list_rows, list_sel) = dirty_draft.options();
        let list_labels: Vec<_> = list_rows.iter().map(|(_, s)| s.as_str()).collect();

        let ctx = Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut now = 1.0;

        for (view_w, view_h) in [(1280.0_f32, 720.0_f32), (900.0_f32, 500.0_f32)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(view_w, view_h));
            for scale in [1.0_f32, 1.25, 1.5] {
                for lang in i18n::Lang::ALL {
                    for (case_idx, (draft, live, title, labels, selected)) in [
                        (&target_draft, false, target_title, target_labels.as_slice(), target_sel),
                        (&target_draft, true, target_title, target_labels.as_slice(), target_sel),
                        (&inherit_draft, false, target_title, target_labels.as_slice(), target_sel),
                        (&dirty_draft, false, list_title, list_labels.as_slice(), list_sel),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        now += 0.05;
                        let label = draft.status_label_for(live, lang);
                        let mut focus = Focus::default();
                        let mut outcome = SpDropdownOutcome::Cancelled;
                        let mut banner_band = Rect::NOTHING;
                        let mut overlay_screen = Rect::NOTHING;
                        let mut hit_rect = None;
                        let owner = Id::new(("m29r-banner-scrim", view_w as u32, (scale * 100.0) as u32, lang as u8, case_idx));
                        let mut out = ctx.run_ui(RawInput {
                            screen_rect: Some(screen),
                            time: Some(now),
                            focused: true,
                            ..Default::default()
                        }, |ui| {
                            focus.begin(ui, None, false);
                            let banner = layout_status_banner(
                                ui.painter(), screen, 24.0 * scale, scale, &label, Color32::WHITE,
                            );
                            banner_band = banner.banner_band;
                            overlay_screen = banner.overlay_screen;
                            outcome = sp_dropdown_overlay_owned(
                                ui, &mut focus, banner.overlay_screen, title, labels,
                                selected, scale, owner, Id::new("native-row"), false,
                            );
                            hit_rect = focus.current
                                .and_then(|id| ui.ctx().read_response(id))
                                .map(|r| r.interact_rect);
                            paint_status_banner(ui, &banner, Color32::WHITE);
                        });
                        textures.with_frame(&mut out, |frame, output| {
                            let font_atlas = egui::TextureId::Managed(0);
                            assert!(frame.image(font_atlas).is_some());
                            assert!(frame.options(font_atlas).is_some());
                            if let Some(upload) = output.textures_delta.set.get(&font_atlas).and_then(|deltas| deltas.last()) {
                                assert_eq!(frame.options(font_atlas), Some(upload.options));
                            }
                            assert_eq!(outcome, SpDropdownOutcome::Open, "{view_w}x{view_h} @{scale} {lang:?}");
                            assert!(banner_band.is_positive() && overlay_screen.is_positive());
                            assert!(banner_band.bottom() <= overlay_screen.top());
                            let hit = hit_rect.expect("focused dropdown option rect");
                            assert!(overlay_screen.contains_rect(hit));
                            assert!(!hit.intersects(banner_band));

                            let (banner_idx, banner_text, banner_clip) = output.shapes.iter().enumerate()
                                .find_map(|(i, clipped)| match &clipped.shape {
                                    Shape::Text(t) if t.galley.job.text == label => {
                                        Some((i, t, clipped.clip_rect))
                                    }
                                    _ => None,
                                })
                                .expect("status banner text shape");
                            assert!(!banner_text.galley.elided, "banner elided: {label} ({view_w}x{view_h} @{scale})");
                            let banner_bounds = banner_text.galley.rect.translate(banner_text.pos.to_vec2());
                            assert!(banner_clip.contains_rect(banner_bounds), "banner clipped at {view_w}x{view_h} @{scale} {lang:?}");
                            assert!(banner_band.contains_rect(banner_bounds));

                            let (card_idx, card_rect) = output.shapes.iter().enumerate()
                                .find_map(|(i, clipped)| match &clipped.shape {
                                    Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 => Some((i, r.rect)),
                                    _ => None,
                                })
                                .expect("dropdown modal card shape");
                            assert!(card_idx < banner_idx);
                            assert!(card_rect.top() >= banner_band.bottom(), "card overlaps banner band: {card_rect:?} vs {banner_band:?}");
                            assert!(!card_rect.intersects(banner_band));
                            assert!(!card_rect.intersects(banner_bounds));

                            let mut scrim_count = 0usize;
                            for (i, clipped) in output.shapes.iter().enumerate() {
                                if let Shape::Rect(r) = &clipped.shape && r.fill == SpPalette::MODAL_SCRIM_40 {
                                    scrim_count += 1;
                                    assert!(i < banner_idx, "scrim painted after status banner text");
                                    assert!(
                                        r.rect == banner_band || r.rect == overlay_screen,
                                        "scrim rect must stay partitioned: {:?}",
                                        r.rect,
                                    );
                                }
                                if let Shape::Text(t) = &clipped.shape && i != banner_idx {
                                    let visible = t.galley.rect.translate(t.pos.to_vec2()).intersect(clipped.clip_rect);
                                    assert!(clipped.clip_rect.top() >= banner_band.bottom() - 0.5);
                                    assert!(!visible.intersects(banner_band));
                                    assert!(!visible.intersects(banner_bounds));
                                }
                            }
                            assert_eq!(scrim_count, 2, "disjoint overlay and banner scrims");
                        });
                    }
                }
            }
        }

        // Compact micro-viewport floor: overlay stays open and disjoint from banner.
        now += 0.05;
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 260.0));
        let label = target_draft.status_label_for(false, i18n::Lang::Spanish);
        let mut focus = Focus::default();
        let mut outcome = SpDropdownOutcome::Cancelled;
        let mut tiny_band = Rect::NOTHING;
        let mut tiny_overlay = Rect::NOTHING;
        let mut out = ctx.run_ui(RawInput {
            screen_rect: Some(tiny),
            time: Some(now),
            focused: true,
            ..Default::default()
        }, |ui| {
            focus.begin(ui, None, false);
            let banner = layout_status_banner(ui.painter(), tiny, 12.0, 1.5, &label, Color32::WHITE);
            tiny_band = banner.banner_band;
            tiny_overlay = banner.overlay_screen;
            outcome = sp_dropdown_overlay_owned(
                ui, &mut focus, banner.overlay_screen, target_title, &target_labels,
                target_sel, 1.5, Id::new("m29r-banner-tiny"), Id::new("native-row"), false,
            );
            paint_status_banner(ui, &banner, Color32::WHITE);
        });
        textures.with_frame(&mut out, |frame, _| {
            let font_atlas = egui::TextureId::Managed(0);
            assert!(frame.image(font_atlas).is_some());
            assert!(frame.options(font_atlas).is_some());
            assert_eq!(outcome, SpDropdownOutcome::Open);
            assert!(tiny_band.bottom() <= tiny_overlay.top());
        });
        // The precise 420x198 floor now also has a real passive dirty label
        // and a fully presented row, without borrowing the old modal title.
        let mut short = DraftFrames::new(1.5);
        short.screen_size = vec2(420.0, 198.0);
        short.frame(&mut dirty_draft,None,false,vec![]);
        let hit=short.frame(&mut dirty_draft,None,false,vec![]);
        let banner=short.status.as_ref().expect("short status actually painted");
        assert!(banner.compact && !banner.elided && banner.clip.contains_rect(banner.bounds));
        assert!(banner.text.contains(t!("Not saved")) && banner.text.contains(dirty_draft.options().0));
        assert!(banner.band.contains_rect(banner.bounds));
        assert!(banner.overlay.contains_rect(hit.3.expect("complete owned row")));
        assert!(hit.2.is_some());
        assert!(!banner.card.expect("actual dropdown card").intersects(banner.bounds));
    }

    #[test]
    fn m54l_delete_pure_draft_then_reopen_same_source_never_inherits_its_timings() {
        use NativeActivator as A;
        use NativeTarget as T;
        use Row::*;
        let selected = |d: &Draft| d.options().1[d.options().2].0;
        let step = |d: &mut Draft, row| {
            assert!(d.options().1.iter().any(|(r,_)|*r == row), "missing row {row:?}");
            assert_eq!(d.choose(row), Decision::Continue);
        };
        for fallback in [None, Some(T::Unbound)] {
            let mut draft = Draft::new(fallback, None).unwrap();
            step(&mut draft, AddMain);
            step(&mut draft, ChooseTarget(T::X));
            step(&mut draft, EditActivator(1));
            step(&mut draft, ChooseActivator(A::LongPress {hold_ms:500}));
            step(&mut draft, EditTiming(1));
            step(&mut draft, ChooseTiming(750));
            step(&mut draft, EditActivator(1));
            step(&mut draft, ChooseActivator(A::DoublePress {window_ms:300}));
            step(&mut draft, EditTiming(1));
            step(&mut draft, ChooseTiming(400));
            step(&mut draft, EditActivator(1));
            step(&mut draft, ChooseActivator(A::Press));
            step(&mut draft, EditActivator(1));
            step(&mut draft, ChooseActivator(A::LongPress {hold_ms:500}));
            assert_eq!(draft.command(1).unwrap().activator, A::LongPress {hold_ms:750});
            step(&mut draft, AddSub(1));
            step(&mut draft, ChooseTarget(T::Y));
            step(&mut draft, OpenSub(1,0));
            step(&mut draft, EditTarget(Slot::Sub(1,0)));
            assert!(draft.back());
            assert_eq!(selected(&draft), EditTarget(Slot::Sub(1,0)));
            step(&mut draft, RemoveSub(1,0));
            assert_eq!(selected(&draft), AddSub(1));
            step(&mut draft, RemoveMain(1));
            assert_eq!(selected(&draft), AddMain);
            assert!(!draft.changed(), "no explicit save after deleting the entire pure draft");
            assert_eq!(draft.choose(Save), Decision::Unchanged);
            assert!(draft.remembered_timings.is_empty(), "deleted draft cannot retain hidden activation history");
            step(&mut draft, AddMain);
            step(&mut draft, ChooseTarget(T::X));
            assert!(draft.command(1).is_none(), "a stale row must not impersonate a fresh command");
            assert_eq!(draft.choose(RemoveMain(1)), Decision::Continue);
            assert_eq!(draft.command(2).unwrap().activator, A::Press);
            step(&mut draft, EditActivator(2));
            step(&mut draft, ChooseActivator(A::DoublePress {window_ms:300}));
            assert_eq!(draft.command(2).unwrap().activator, A::DoublePress {window_ms:300});
            step(&mut draft, EditActivator(2));
            step(&mut draft, ChooseActivator(A::LongPress {hold_ms:500}));
            assert_eq!(draft.command(2).unwrap().activator, A::LongPress {hold_ms:500});
            assert!(draft.back());
            assert!(draft.back());
            assert_eq!(selected(&draft), Back);
            assert!(draft.back());
            assert_eq!(selected(&draft), Main(2));
            assert_eq!(draft.choose(Cancel), Decision::Cancel);
            let mut reopened = Draft::new(fallback,None).unwrap();
            assert_eq!(reopened.choose(Save), Decision::Unchanged);
            assert_eq!(reopened.commands().len(),0);
        }
    }

    #[test]
    fn m54l_dirty_nested_picker_scope_replacement_drains_back_and_preserves_exact_binding() {
        use NativeActivator as A;
        use NativeTarget as T;
        use Row::*;
        use egui::Event;
        const UP:(u16,u16)=(0,0);
        const B:(u16,u16)=(0,0x2000);
        let original = NativeCommandProgram { commands: vec![
            NativeCommand{id:17,target:T::X,activator:A::LongPress{hold_ms:647},subcommands:vec![T::Y,T::B]},
            NativeCommand{id:29,target:T::X,activator:A::DoublePress{window_ms:357},subcommands:vec![T::A]},
        ]};
        let replacement = NativeCommandProgram { commands: vec![
            NativeCommand{id:17,target:T::X,activator:A::DoublePress{window_ms:517},subcommands:vec![T::B,T::Y]},
            NativeCommand{id:29,target:T::X,activator:A::LongPress{hold_ms:937},subcommands:vec![T::A]},
        ]};
        let step = |d: &mut Draft,row| {
            assert!(d.options().1.iter().any(|(r,_)|*r == row));
            assert_eq!(d.choose(row),Decision::Continue);
        };
        let selected = |d:&Draft| d.options().1[d.options().2].0;
        let mut old=Draft::new(None,Some(&original)).unwrap();
        step(&mut old,Main(17));
        step(&mut old,EditActivator(17));
        step(&mut old,ChooseActivator(A::Press));
        step(&mut old,EditActivator(17));
        step(&mut old,ChooseActivator(A::DoublePress{window_ms:300}));
        step(&mut old,EditTiming(17));
        step(&mut old,ChooseTiming(400));
        step(&mut old,EditActivator(17));
        step(&mut old,ChooseActivator(A::LongPress{hold_ms:500}));
        assert_eq!(old.command(17).unwrap().activator,A::LongPress{hold_ms:647});
        step(&mut old,EditActivator(17));
        step(&mut old,ChooseActivator(A::DoublePress{window_ms:300}));
        assert_eq!(old.command(17).unwrap().activator,A::DoublePress{window_ms:400});
        step(&mut old,OpenSub(17,0));
        step(&mut old,EditTarget(Slot::Sub(17,0)));
        let mut frames=CancelFrames::new();
        assert!(!frames.frame(&mut old,true,UP,vec![]).0);
        assert!(frames.frame(&mut old,true,B,vec![]).1);
        assert_eq!(selected(&old),EditTarget(Slot::Sub(17,0)));
        assert!(old.changed());
        assert_eq!(old.command(29).unwrap(),&original.commands[1]);
        // Same captions, command IDs and physical source ordinal are not scope proof.
        let source=("walk",0,17);
        let other_set=("drive",0,17);
        let endpoint=("fixture-pad",7);
        let other_endpoint=("fixture-pad",8);
        assert!(exact_return_scope((&source,&endpoint),(Some(&source),Some(&endpoint))));
        assert!(!exact_return_scope((&source,&endpoint),(Some(&other_set),Some(&endpoint))));
        assert!(!exact_return_scope((&source,&endpoint),(Some(&source),Some(&other_endpoint))));
        assert!(!exact_return_scope((&source,&endpoint),(None,Some(&endpoint))));
        assert!(!frames.frame(&mut old,false,B,vec![Event::WindowFocused(false)]).0);
        // Drop on retired scope, never choose Save in old or replacement.
        drop(old);
        let mut new=Draft::new(None,Some(&replacement)).unwrap();
        step(&mut new,Main(17));
        step(&mut new,OpenSub(17,0));
        step(&mut new,EditTarget(Slot::Sub(17,0)));
        assert_eq!(selected(&new),ChooseTarget(T::B));
        assert!(!frames.frame(&mut new,true,B,vec![Event::WindowFocused(true)]).0);
        assert!(!frames.frame(&mut new,true,B,vec![]).1);
        assert_eq!(selected(&new),ChooseTarget(T::B),"held B cannot dismiss the replacement popup");
        assert!(!frames.frame(&mut new,true,UP,vec![]).0);
        assert!(frames.frame(&mut new,true,B,vec![]).1);
        assert_eq!(selected(&new),EditTarget(Slot::Sub(17,0)));
        assert!(!frames.frame(&mut new,true,B,vec![]).1);
        assert!(!frames.frame(&mut new,true,UP,vec![]).0);
        assert!(frames.frame(&mut new,true,B,vec![]).1);
        assert_eq!(selected(&new),OpenSub(17,0));
        assert!(!frames.frame(&mut new,true,UP,vec![]).0);
        assert!(frames.frame(&mut new,true,B,vec![]).1);
        assert_eq!(selected(&new),Main(17));
        assert_eq!(new.choose(Save),Decision::Unchanged);
        assert_eq!(new.commands(),replacement.commands.as_slice());
        assert_eq!(original.commands[0].activator,A::LongPress{hold_ms:647});
        assert_eq!(original.commands[0].subcommands,[T::Y,T::B]);
    }


    #[test]
    fn m56d_cancel_back_grip_timing_twice_then_remove_only_the_selected_command() {
        use NativeActivator as A;
        use NativeTarget as T;
        use Row::*;
        const UP: (u16, u16) = (0, 0);
        const BACK_FACE: (u16, u16) = (0x2000, 0);
        const CONFIRM_FACE: (u16, u16) = (0, 0x1000);
        let removed = NativeCommand {
            id: 5, target: T::X, activator: A::LongPress { hold_ms: 625 },
            subcommands: vec![T::Lb, T::Up],
        };
        let survivor = NativeCommand {
            id: 71, target: T::X, activator: A::LongPress { hold_ms: 875 },
            subcommands: vec![T::Lb, T::Down],
        };
        let program = NativeCommandProgram { commands: vec![removed.clone(), survivor.clone()] };
        let mut d = Draft::new(None, Some(&program)).unwrap();
        let mut frames = CancelFrames::new();
        let step = |d: &mut Draft, row| {
            assert!(d.options().1.iter().any(|(r, _)| *r == row), "{row:?}");
            assert_eq!(d.choose(row), Decision::Continue);
        };
        let selected = |d: &Draft| { let (_, rows, i) = d.options(); rows[i].0 };
        step(&mut d, Main(5));
        for _ in 0..2 {
            step(&mut d, EditTiming(5));
            assert_eq!(selected(&d), ChooseTiming(625));
            assert!(!frames.frame(&mut d, true, UP, vec![]).0);
            assert!(frames.frame(&mut d, true, BACK_FACE, vec![]).1);
            assert_eq!(selected(&d), EditTiming(5));
            // A replacement surface must drain held Back and old Confirm.
            assert!(!frames.frame(&mut d, true, BACK_FACE, vec![]).0);
            assert!(!frames.frame(&mut d, true, CONFIRM_FACE, vec![]).0);
            assert!(!frames.frame(&mut d, true, UP, vec![]).0);
            assert!(!d.changed());
            assert_eq!(d.commands(), program.commands);
        }
        step(&mut d, OpenSub(5, 1));
        step(&mut d, RemoveSub(5, 1));
        assert_eq!(selected(&d), OpenSub(5, 0));
        assert_eq!(d.command(5).unwrap().subcommands, [T::Lb]);
        assert_eq!(d.command(71), Some(&survivor));
        step(&mut d, RemoveMain(5));
        assert_eq!(selected(&d), Main(71));
        assert_eq!(d.commands(), [survivor.clone()]);
        // A queued row from the old program cannot remove another command.
        assert_eq!(d.choose(RemoveMain(5)), Decision::Continue);
        let (_, rows, i) = d.options();
        assert_eq!(rows[i], (Main(71), command_label(&survivor)));
        assert!(rows[i].1.contains("875 ms") && rows[i].1.ends_with(" + LB + Down"));
        let Decision::Save(NativeCommandEdit::Program(proposal)) = d.choose(Save) else {
            panic!("expected an explicit typed proposal");
        };
        assert_eq!(proposal.commands, [survivor]);
        assert!(proposal.valid());
        assert!(d.back());
        assert_eq!(selected(&d), Back);
        assert_eq!(d.choose(Cancel), Decision::Cancel);
        let mut reopened = Draft::new(None, Some(&program)).unwrap();
        assert_eq!(reopened.commands(), [removed, program.commands[1].clone()]);
        assert_eq!(reopened.choose(Save), Decision::Unchanged);
    }
    #[test]
    fn m58e_projected_touch_back_drains_old_edges_before_one_new_save() {
        use Row::*;
        use egui::{Event, TouchPhase};
        const UP: (u16, u16) = (0, 0);
        const B: (u16, u16) = (0x2000, 0);
        const AB: (u16, u16) = (0x2000, 0x1000);
        const HELD_A: (u16, u16) = (0, 0x1000);

        // Replay both delivery orders: End travels with the Back frame or
        // arrives after a quiet held frame on the replacement page.
        for end_with_back in [false, true] {
            let (mut draft, original) = repeat_draft(NativeTarget::X, 315);
            assert_eq!(draft.choose(ChooseTiming(500)), Decision::Continue);
            assert_eq!(draft.choose(EditTiming(17)), Decision::Continue);
            let saved_before_back = draft.edit.clone();
            let selected = |d: &Draft| {
                let (_, rows, index) = d.options();
                rows[index].0
            };
            let end = || vec![cancel_touch(TouchPhase::End), cancel_pointer(false), Event::PointerGone];
            let mut frames = CancelFrames::new();
            assert!(!frames.frame(&mut draft, true, UP, vec![]).0);
            let contact = frames.frame(&mut draft, true, UP, vec![
                cancel_touch(TouchPhase::Start), Event::PointerMoved(egui::pos2(110.0, 90.0)),
                cancel_pointer(true),
            ]);
            assert!(contact.0 && contact.2);
            assert_eq!(selected(&draft), ChooseTiming(500));

            // Picker hardware Back is handled before drawing the next overlay.
            assert!(!draft.awaiting_paint());
            let prior_owner = draft.revision();
            assert!(draft.back());
            assert_ne!(draft.revision(), prior_owner);
            assert!(draft.awaiting_paint());
            assert_eq!(selected(&draft), EditTiming(17));

            let frame = frames.frame(&mut draft, true, AB, if end_with_back { end() } else { vec![] });
            assert_eq!(frame, (false, false, !end_with_back), "transition consumes old release and A/B");
            let frame = frames.frame(&mut draft, true, AB, vec![]);
            assert_eq!(frame, (false, false, !end_with_back), "held face cannot arm a new owner");
            if !end_with_back {
                assert_eq!(frames.frame(&mut draft, true, UP, vec![]), (false, false, true),
                    "face release alone is not contact neutral");
            }
            let frame = frames.frame(&mut draft, true, HELD_A, if end_with_back { vec![] } else { end() });
            assert_eq!(frame, (false, false, false), "touch release alone is not face neutral");
            assert_eq!(draft.edit, saved_before_back);
            assert_eq!(selected(&draft), EditTiming(17));
            assert!(!frames.frame(&mut draft, true, UP, vec![]).0, "neutral paint is consumed");

            let fresh_back = frames.frame(&mut draft, true, B, vec![]);
            assert_eq!(fresh_back, (true, true, false));
            assert_eq!(selected(&draft), Main(17));
            assert_eq!(draft.edit, saved_before_back);
            assert!(!frames.frame(&mut draft, true, B, vec![]).0);
            assert!(!frames.frame(&mut draft, true, UP, vec![]).0);

            let fresh_confirm = frames.frame(&mut draft, true, HELD_A, vec![]);
            assert!(fresh_confirm.0 && !fresh_confirm.1);
            let Decision::Save(NativeCommandEdit::Program(proposal)) = draft.choose(Save) else {
                panic!("fresh explicit Save must produce a typed proposal");
            };
            assert_eq!(proposal.commands[0].activator, NativeActivator::HoldRepeat { period_ms: 500 });
            assert_eq!(proposal.commands[0].id, original.commands[0].id);
            assert_eq!(draft.original, NativeCommandEdit::Program(original));
        }
    }
}
