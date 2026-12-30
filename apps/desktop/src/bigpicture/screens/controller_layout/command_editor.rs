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

pub(super) fn raw_input_live(ui:&egui::Ui)->bool {
    ui.input(|i|i.raw.focused && i.viewport().focused!=Some(false) && i.viewport().minimized!=Some(true)
        && !i.raw.events.iter().any(|e|matches!(e,egui::Event::WindowFocused(false))))
}

// Compare the exact opaque source and endpoint, never a display caption or row index.
pub(super) fn exact_return_scope<S:PartialEq,E:PartialEq>(expected:(&S,&E), current:(Option<&S>,Option<&E>))->bool {
    current.0==Some(expected.0) && current.1==Some(expected.1)
}

pub(super) fn raw_neutral(ui:&egui::Ui,pad_neutral:bool)->(bool,InputPass) {
    ui.input(|i|{
        let keys=[egui::Key::Enter,egui::Key::Space,egui::Key::Escape];
        let repeating=i.raw.events.iter().any(|e|matches!(e,egui::Event::Key{key,pressed:true,repeat:true,..}if keys.contains(key)));
        let live=i.raw.focused && i.viewport().focused!=Some(false) && i.viewport().minimized!=Some(true)
            && !i.raw.events.iter().any(|e|matches!(e,egui::Event::WindowFocused(false)));
        let touch=i.raw.events.iter().any(|e|matches!(e,egui::Event::Touch{phase:egui::TouchPhase::Start|egui::TouchPhase::Move,..}));
        let pressed_event=i.raw.events.iter().any(|e|match e {
            egui::Event::PointerButton{pressed:true,..}=>true,
            egui::Event::Key{key,pressed:true,..}=>keys.contains(key),
            _=>false,
        });
        let pass = if !live { InputPass::Unfocused } else if repeating {
            InputPass::Repeated
        } else { InputPass::Live };
        (live && pad_neutral && !i.pointer.any_down() && !touch && !pressed_event && keys.iter().all(|&k|!i.key_down(k)),pass)
    })
}

fn activator_choice(a:NativeActivator)->NativeActivator {
    match a {
        NativeActivator::Press=>NativeActivator::Press,
        NativeActivator::LongPress{..}=>NativeActivator::LongPress{hold_ms:500},
        NativeActivator::DoublePress{..}=>NativeActivator::DoublePress{window_ms:300},
        NativeActivator::HoldRepeat{..}=>NativeActivator::HoldRepeat{period_ms:100},
    }
}

fn activator_label(activator: NativeActivator) -> &'static str {
    match activator {
        NativeActivator::Press => t!("Regular press"),
        NativeActivator::LongPress { .. } => t!("Long press"),
        NativeActivator::DoublePress { .. } => t!("Double press"),
        NativeActivator::HoldRepeat { .. } => t!("Hold to repeat"),
    }
}
fn timing(a: NativeActivator) -> Option<u16> {
    match a {
        NativeActivator::Press => None,
        NativeActivator::LongPress { hold_ms } => Some(hold_ms),
        NativeActivator::DoublePress { window_ms } => Some(window_ms),
        NativeActivator::HoldRepeat { period_ms } => Some(period_ms),
    }
}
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
        Some(Self{original:edit.clone(),edit,empty_edit,remembered_timings:Vec::new(),page:Page::List,focus:None,revision:1,next_id,before_first_paint:true,armed:false})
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
        self.revision=self.revision.saturating_add(1);
        self.before_first_paint=true;
        self.armed=false;
    }

    pub(super) fn back(&mut self)->bool {
        match self.page {
            // Never silently discard edited commands on accidental B/Esc/outside tap.
            Page::List if self.changed()=>self.go(Page::Discard,Some(Row::Back)),
            Page::List=>return false,
            Page::Discard=>self.go(Page::List,Some(Row::Save)),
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
                        if i>0{rows.push((MoveMain(id,false),t!("Move up").into()));}
                        if i+1<self.commands().len(){rows.push((MoveMain(id,true),t!("Move down").into()));}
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
                    if i>0{rows.push((MoveSub(id,i,false),t!("Move up").into()));}
                    if i+1<c.subcommands.len(){rows.push((MoveSub(id,i,true),t!("Move down").into()));}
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
                if let Some(cs)=self.commands_mut() && let Some(i)=cs.iter().position(|c|c.id==id){
                    let j=if down{i.checked_add(1)}else{i.checked_sub(1)};
                    if let Some(j)=j.filter(|&j|j<cs.len()){
                        cs.swap(i,j);
                        // Keep the same command's movement controls in view;
                        // at the boundary the only remaining move is opposite.
                        let still=if down {j+1<cs.len()} else {j>0};
                        focus=Some(MoveMain(id,if still{down}else{!down}));
                    }
                }
                self.go(Page::Main(id),focus);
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
                    self.go(Page::Sub(id,target),Some(MoveSub(id,j,if still{down}else{!down})));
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

#[cfg(test)]
mod tests {
    use super::*;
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
                out.textures_delta.clear();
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
            out.textures_delta.clear();armed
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
            output.textures_delta.clear();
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
        assert_eq!(d.choose(OpenSub(2,1)),Decision::Continue);
        assert_eq!(d.choose(MoveSub(2,1,false)),Decision::Continue);
        assert_eq!(selected(&d),MoveSub(2,0,true));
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
        assert_eq!(selected(&draft), Save);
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
                out.textures_delta.clear();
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
            assert_eq!(draft.options().1[draft.options().2].0, Row::Save);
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
        assert_eq!(selected(&draft), Save);
        assert!(draft.awaiting_paint());
    }
}
