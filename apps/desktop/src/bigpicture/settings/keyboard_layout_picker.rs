//! Visit-owned native keyboard checklist. Drafts never write preferences.
use super::*;
use crate::bigpicture::{Press, focus::{Focus, Place}};
use egui::{Color32, FontId, Stroke, StrokeKind};

pub(in crate::bigpicture::settings) const EDIT_KEY: &str = "osk-edit-layouts";

fn opener() -> Id { Id::unique(("bp-set-row", KEYBOARD, EDIT_KEY)) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    visit: osk_position_dropdown::KeyboardPrefsVisit,
    owner: model::SteamId,
    epoch: u64,
}

impl Scope {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        if !listed_dropdown_root(bp) || !bp.active || bp.in_game() || bp.settings.section != KEYBOARD
            || bp.is_lock_screen_active() || bp.launch_modal_owns_input() || bp.guide_chord_sheet
            || bp.shortcut_picker.is_some() || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some()
            || bp.settings.quick_chat_owned || f.app.demo || f.app.exiting || !crate::bigpicture::handoff::focused(ctx)
        { return None; }
        let owner = crate::bigpicture::identity::viewer(&f.app.state)?;
        let epoch = f.app.state.launch_epoch;
        (epoch != 0).then(|| Self {
            owner, epoch, visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Item { Check(OskInputLanguage), Earlier(OskInputLanguage) }

impl Item {
    fn id(self, root: Id) -> Id { root.with(self) }
    fn label(self) -> String {
        match self {
            Self::Check(lang) => lang.display_name(i18n::language()).to_owned(),
            Self::Earlier(lang) => t!("Move {layout} earlier", layout=lang.display_name(i18n::language())).to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
struct LayoutValues {
    before: OskPreferences,
    next: OskPreferences,
}

impl LayoutValues {
    fn new(before: OskPreferences) -> Self { Self { next: before.clone(), before } }
    fn items(&self) -> Vec<Item> {
        OskInputLanguage::ALL.into_iter().map(Item::Check)
            .chain(self.next.enabled_languages.iter().skip(1).copied().map(Item::Earlier)).collect()
    }
    fn choose(&mut self, item: Item) -> bool {
        let changed = match item {
            Item::Check(lang) => self.next.toggle_language(lang),
            Item::Earlier(lang) => self.next.move_layout_earlier(lang),
        };
        if changed {
            // A temporary remove/re-add must not discard the user's original current
            // layout. Only the final checked set may choose the existing first fallback.
            self.next.current_layout = self.before.current_layout.map(|old|
                if self.next.enabled_languages.contains(&old) { old } else { self.next.enabled_languages[0] });
        }
        changed
    }
    fn commit(self, actual: &mut OskPreferences,
        save: impl FnOnce(&OskPreferences,&OskPreferences) -> std::io::Result<()>) -> std::io::Result<bool> {
        if *actual != self.before || self.next == self.before || self.next.enabled_languages.is_empty() {
            return Ok(false);
        }
        save(&self.before,&self.next)?;
        *actual = self.next;
        Ok(true)
    }
}

pub(super) struct LayoutDraft {
    scope: Scope,
    values: LayoutValues,
    opened: u64,
    painted: Option<u64>,
    back: Option<u64>,
    focus: Focus,
    geometry: SettingsPickerGeometry,
    offset: f32,
    root_scroll: (f32,f32),
    last_items: Vec<Item>,
    #[cfg(test)]
    visible_rows: Vec<(Item,Rect)>,
    drag: Option<(egui::Pos2, egui::Pos2, bool)>,
}

impl LayoutDraft {
    fn new(scope: Scope, before: OskPreferences, opened: u64) -> Self {
        Self { scope, values: LayoutValues::new(before), opened, painted: None, back: None,
            focus: Focus::default(), geometry: SettingsPickerGeometry::default(), offset: 0.0,
            root_scroll:(0.0,0.0), last_items:Vec::new(), drag: None,
            #[cfg(test)]
            visible_rows:Vec::new(),
        }
    }
    pub(super) fn request_back(&mut self, frame: u64) {
        if frame > self.opened && self.painted.is_some_and(|last| last == frame || last.checked_add(1) == Some(frame)) {
            self.back = Some(frame);
        }
    }
    pub(super) fn visit_matches(&self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        bp.settings.section == KEYBOARD
            && self.scope.visit == osk_position_dropdown::KeyboardPrefsVisit::for_root(bp, ctx)
            && self.values.before == bp.settings.osk_prefs
    }
}

pub(in crate::bigpicture::settings) fn can_edit(bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool {
    Scope::current(bp,f,ctx).is_some() && bp.settings.osk_prefs_loaded
}
pub(in crate::bigpicture::settings) fn is_current_key(bp:&BigPicture,ctx:&egui::Context,key:&str)->bool {
    let visit=osk_position_dropdown::KeyboardPrefsVisit::for_root(bp,ctx);
    OskInputLanguage::ALL.into_iter().any(|lang|key==visit.option_key(&format!("osk-current:{}",lang.bcp47())))
}

pub(in crate::bigpicture::settings) fn open(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    visit: osk_position_dropdown::KeyboardPrefsVisit, before: &OskPreferences) {
    let Some(scope) = Scope::current(bp, f, ctx) else { return; };
    if scope.visit != visit || bp.settings.osk_prefs != *before || !bp.settings.osk_prefs_loaded
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
        || ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let frame = ctx.cumulative_frame_nr();
    let scroll=bp.scroller("rows");
    let mut draft=LayoutDraft::new(scope,before.clone(),frame);
    draft.root_scroll=(scroll.pos,scroll.target);
    let listed = &mut bp.settings.listed_dropdown;
    listed.context = Some(ctx.clone());
    listed.keyboard_layout = Some(draft);
    restore_listed_choice(bp, KEYBOARD, opener());
    ctx.request_repaint();
}

fn safe_back(draft: &mut LayoutDraft, frame: u64, allowed: bool) -> bool {
    draft.back.take() == Some(frame) && allowed
}

/// Pre-body capture: repeats never toggle/commit. Real B/Escape is intentional
/// close/commit according to the official onCancel=onOK checklist contract.
pub(super) fn capture(draft: &mut LayoutDraft, ctx: &egui::Context,
    presses: &[(Press, bool)]) -> SettingsDropdownFrame {
    let mut result = SettingsDropdownFrame { blocks_background: true, ..Default::default() };
    let escape = ctx.input(|i| i.events.iter().any(|e| matches!(e,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. })));
    let back = escape || presses.iter().any(|&(p, repeat)| p == Press::B && !repeat);
    if back {
        draft.request_back(ctx.cumulative_frame_nr());
        return result;
    }
    result.raw_move = presses.iter().any(|&(p,_)| matches!(p, Press::Move(_)));
    for &(p, repeat) in presses {
        match p {
            Press::Move(dir @ (Dir::Up | Dir::Down)) => result.dir = Some(dir),
            Press::A if !repeat => result.confirm = true,
            _ => (),
        }
    }
    result.confirm &= !result.raw_move;
    result
}

fn draw_draft(draft: &mut LayoutDraft, ui: &Ui, screen: Rect, scale: f32,
    input: &SettingsDropdownFrame) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let fresh = frame != draft.opened && draft.painted.is_some_and(|last|last.checked_add(1)==Some(frame))
        && !ctx.will_discard() && ctx.current_pass_index() == 0;
    let s = primitives::sanitize_scale(scale);
    let screen = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if !screen.is_positive() || !screen.is_finite() { draft.back = None; return false; }
    let p = ui.painter();
    let width = (640.0*s).min(screen.width()*0.94);
    let pad = (16.0*s).min(width * 0.1);
    let check = (26.0*s).min(width * 0.12);
    let font = FontId::proportional(21.0*s);
    let title = t!("Select Available Keyboards");
    let title_g = p.layout(title.into(), font.clone(), Color32::WHITE, (width-2.0*pad).max(1.0));
    let title_h = (title_g.size().y+2.0*pad).max(48.0*s).min(screen.height()*0.4);
    let items = draft.values.items();
    let rows: Vec<_> = items.iter().map(|&item| {
        let g = p.layout(item.label(), font.clone(), Color32::PLACEHOLDER,
            (width-3.0*pad-check).max(1.0));
        let h = (g.size().y+2.0*pad).max(48.0*s);
        (item,g,h)
    }).collect();
    let total: f32 = rows.iter().map(|x|x.2).sum();
    let body_h = total.min((screen.height()*0.90-title_h).max(1.0));
    let card = Rect::from_center_size(screen.center(), vec2(width,title_h+body_h));
    let body = Rect::from_min_max(pos2(card.left(),card.top()+title_h),card.max);
    let _shell = primitives::sp_modal_shell(ui, screen, card, 1.0, None, s);
    let chrome = p.with_clip_rect(card);
    chrome.galley(pos2(card.left()+pad,card.top()+(title_h-title_g.size().y)*0.5),title_g,Color32::WHITE);
    let (wheel, pos, pressed, down, released, contact) = ui.input(|i| {
        let pointer = &i.pointer;
        let wheel = if pointer.hover_pos().is_some_and(|pt|body.contains(pt)) { i.smooth_scroll_delta.y } else { 0.0 };
        let pressed=pointer.primary_pressed(); let down=pointer.primary_down(); let released=pointer.primary_released();
        (wheel,pointer.interact_pos(),pressed,down,released,
            pressed||down||released||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})))
    });
    let (reflow, retired) = draft.geometry.observe_surface(ctx, screen, s, None, contact);
    let reflow=reflow||(!draft.last_items.is_empty()&&draft.last_items!=items);
    draft.last_items=items.clone();
    #[cfg(test)]
    draft.visible_rows.clear();
    let allowed = fresh && !reflow && !retired;
    if safe_back(draft, frame, allowed && !contact && !input.raw_move) { return true; }
    let mut drag_delta=0.0;
    let mut scrolling=false;
    if allowed {
        if pressed { draft.drag=pos.filter(|pt|body.contains(*pt)).map(|pt|(pt,pt,false)); }
        if let Some((start,last,dragging))=draft.drag.as_mut() {
            if let Some(pos)=pos {
                if down && (pos.y-start.y).abs()>8.0*s { *dragging=true; }
                if *dragging { drag_delta=pos.y-last.y; *last=pos; scrolling=true; }
            }
        }
        if released || !down { draft.drag=None; }
    } else { draft.drag=None; }
    let root=opener().with(("keyboard-checklist",draft.opened));
    let previous=draft.focus.current;
    draft.focus.begin_drawer(ui,input.dir.filter(|_|allowed&&!contact),allowed&&!contact&&input.confirm&&!input.raw_move, |_|false,false);
    if draft.focus.current.is_none() || !items.iter().any(|item|Some(item.id(root))==draft.focus.current) {
        draft.focus.current=items.first().map(|item|item.id(root));
    }
    if !allowed || scrolling || input.raw_move || wheel.abs()>0.01 {
        draft.focus.take_press();
        draft.focus.retire_drawer_pointer_for_repaint();
    }
    let active = rows.iter().position(|(item,_,_)|Some(item.id(root))==draft.focus.current).unwrap_or(0);
    let top: f32=rows.iter().take(active).map(|x|x.2).sum();
    let height=rows.get(active).map_or(0.0,|x|x.2);
    if allowed { draft.offset=(draft.offset-wheel-drag_delta).clamp(0.0,(total-body_h).max(0.0)); }
    if previous != draft.focus.current || reflow || draft.focus.moved {
        if top < draft.offset { draft.offset=top; }
        else if top+height>draft.offset+body_h { draft.offset=top+height-body_h; }
    }
    draft.offset=draft.offset.clamp(0.0,(total-body_h).max(0.0));
    let mut y=body.top()-draft.offset;
    let mut picked=None;
    let mut paint_rows=Vec::new();
    for (item,g,h) in rows {
        let rect=Rect::from_min_size(pos2(body.left(),y),vec2(body.width(),h)); y+=h;
        let visible=rect.intersect(body);
        let fully_visible=visible.height()+0.5>=rect.height();
        #[cfg(test)]
        if fully_visible {draft.visible_rows.push((item,rect));}
        let hit=draft.focus.item(ui,item.id(root),rect,
            if fully_visible&&!scrolling{body}else{Rect::NOTHING},Place::Page);
        if let Some(response)=&hit.response {
            let checked=matches!(item,Item::Check(lang) if draft.values.next.enabled_languages.contains(&lang));
            response.widget_info(||egui::WidgetInfo::selected(
                if matches!(item,Item::Check(_)){egui::WidgetType::CheckBox}else{egui::WidgetType::Button},
                ui.is_enabled(),checked,item.label()));
        }
        if allowed && !scrolling && wheel.abs()<=0.01 && !input.raw_move && hit.activated {
            if fully_visible {picked=Some(item);}
            else {
                let start=rect.top()-body.top()+draft.offset;
                draft.offset=if start<draft.offset{start}else{start+h-body_h};
                draft.offset=draft.offset.clamp(0.0,(total-body_h).max(0.0));
                ctx.request_repaint(); // reveal only; a new confirm is required
            }
        }
        paint_rows.push((item,g,rect));
    }
    if let Some(item)=picked {
        if draft.values.choose(item) {
            // A move-to-first action disappears; return to its real checklist row.
            if let Item::Earlier(lang)=item && !draft.values.items().contains(&item) {
                draft.focus.current=Some(Item::Check(lang).id(root));
            }
            ctx.request_repaint();
        }
    }
    let painter=p.with_clip_rect(body);
    for (item,g,rect) in paint_rows {
        if !rect.intersect(body).is_positive(){continue;}
        let focused=draft.focus.current==Some(item.id(root));
        let ink=if focused{Color32::from_rgb(35,38,46)}else{Color32::from_rgb(220,222,223)};
        if focused { painter.rect_filled(rect,0,Color32::WHITE); }
        let row=painter.with_clip_rect(rect.intersect(body));
        row.galley(pos2(rect.left()+pad,rect.center().y-g.size().y*0.5),g,ink);
        if let Item::Check(lang)=item {
            let checked=draft.values.next.enabled_languages.contains(&lang);
            let square=Rect::from_center_size(pos2(rect.right()-pad-check*0.5,rect.center().y),vec2(check,check));
            row.rect_stroke(square,2,Stroke::new(1.5*s,ink),StrokeKind::Inside);
            if checked { row.text(square.center(),Align2::CENTER_CENTER,"✓",font.clone(),ink); }
        }
    }
    if total>body_h+0.5 {
        let h=(body_h*body_h/total).max(4.0).min(body_h);
        let top=body.top()+(body_h-h)*draft.offset/(total-body_h);
        painter.rect_filled(Rect::from_min_size(pos2(body.right()-3.0,top),vec2(3.0,h)),1,Color32::GRAY);
    }
    draft.focus.hide_ring();
    draft.painted=Some(frame);
    false
}

fn return_to_root(bp:&mut BigPicture,scroll:(f32,f32)) {
    let root=bp.scroller("rows");
    (root.pos,root.target)=scroll;
    restore_listed_choice(bp,KEYBOARD,opener());
}

pub(super) fn current_valid(bp:&BigPicture,ui:&Ui,f:&Frame)->bool {
    let ctx=ui.ctx();
    bp.settings.listed_dropdown.keyboard_layout.as_ref().is_some_and(|draft|
        Scope::current(bp,f,ctx)==Some(draft.scope) && draft.visit_matches(bp,ctx)
        && ui.is_enabled() && bp.settings.osk_prefs_loaded
        && ctx.data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))).as_ref()==Some(&draft.values.before))
}

pub(super) fn draw(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, screen: Rect,
    input: &SettingsDropdownFrame) {
    let Some(mut draft)=bp.settings.listed_dropdown.keyboard_layout.take() else {return;};
    let ctx=ui.ctx();
    let valid=Scope::current(bp,f,ctx)==Some(draft.scope) && draft.visit_matches(bp,ctx)
        && ui.is_enabled() && bp.settings.osk_prefs_loaded
        && ctx.data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))).as_ref()==Some(&draft.values.before);
    let commit=valid && draw_draft(&mut draft,ui,screen,f.s,input);
    if valid && !commit { bp.settings.listed_dropdown.keyboard_layout=Some(draft); return; }
    // Retire before the save; no repeated B/touch can reach this transaction.
    bp.settings.listed_dropdown.context=None;
    bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
    if valid {
        return_to_root(bp,draft.root_scroll);
    }
    if commit {
        let before=&draft.values.before;
        if ctx.data(|d|d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))).as_ref()==Some(before) {
            match draft.values.commit(&mut bp.settings.osk_prefs,OskPreferences::save_layout_set_confirmed) {
                Ok(true)=>notifications::publish_osk_prefs(ctx,&bp.settings.osk_prefs),
                Ok(false)=>(),
                Err(_)=>f.actions.push(Action::Toast(t!("Keyboard setting save could not be confirmed.").into())),
            }
        }
    }
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_layout_checklist_one_save_after_multiple_edits_and_last_guard() {
        use OskInputLanguage::*;
        let mut actual=OskPreferences{enabled_languages:vec![EnUsQwerty,ZhCnPinyin],current_layout:Some(EnUsQwerty),..Default::default()};
        let before=actual.clone();
        let mut d=LayoutValues::new(before.clone());
        assert!(d.choose(Item::Check(RuRu)));
        assert!(d.choose(Item::Check(EnUsQwerty)));
        assert!(d.choose(Item::Check(ZhCnPinyin)));
        assert!(!d.choose(Item::Check(RuRu)));
        assert!(d.choose(Item::Check(EnUsQwerty)));
        assert!(d.choose(Item::Earlier(EnUsQwerty)));
        assert_eq!(actual,before);
        let mut saves=0;
        assert!(d.commit(&mut actual,|old,next|{assert_eq!(old,&before);saves+=1;assert_eq!(next.enabled_languages,vec![EnUsQwerty,RuRu]);Ok(())}).unwrap());
        assert_eq!(saves,1);
        assert_eq!(actual.current_layout,Some(EnUsQwerty));
    }
    #[test]
    fn w52_layout_checklist_real_multiframe_controller_pointer_and_back_at_scales() {
        use OskInputLanguage::*;
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1100.0,740.0));
        for scale in [1.0,1.25,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut bp=BigPicture::default();
            bp.open_settings_at(KEYBOARD,0.0);
            bp.settings.osk_prefs_loaded=true;
            let before=OskPreferences::default();
            bp.settings.osk_prefs=before.clone();
            let scope=Scope {visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
            let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr()); draft.root_scroll=(27.0,53.0);
            let mut time=0.0;
            let mut pass=|draft:&mut LayoutDraft,scale:f32,presses:&[(Press,bool)],events:Vec<egui::Event>|{
                time+=1.0/120.0;
                let mut closed=false;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),events,..Default::default()},|ui|{
                    let input=capture(draft,&ctx,presses);
                    closed=draw_draft(draft,ui,screen,scale,&input);
                });
                out.textures_delta.clear();
                closed
            };
            assert!(!pass(&mut draft,scale,&[(Press::A,false)],vec![])); // opening edge cannot toggle
            assert!(!pass(&mut draft,scale,&[(Press::A,true)],vec![]));
            assert_eq!(draft.values.next,before);
            assert!(!pass(&mut draft,scale,&[(Press::A,false)],vec![]));
            assert!(!draft.values.next.enabled_languages.contains(&ZhCnPinyin));
            assert_eq!(draft.values.next.enabled_languages,vec![EnUsQwerty]);
            assert!(!pass(&mut draft,scale,&[],vec![])); // offer updated row geometry
            let (_,rect)=draft.visible_rows.iter().find(|(item,_)|*item==Item::Check(RuRu)).copied().expect("real visible target");
            let pos=rect.center();
            let touch=|pressed|vec![
                egui::Event::Touch {device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
                    phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE},
            ];
            assert!(!pass(&mut draft,scale,&[],touch(true)));
            assert!(!pass(&mut draft,scale,&[],touch(false)));
            assert!(draft.values.next.enabled_languages.contains(&RuRu));
            assert!(!pass(&mut draft,scale,&[],vec![]));
            let (_,rect)=draft.visible_rows.iter().find(|(item,_)|*item==Item::Check(EnUsQwerty)).copied().unwrap();
            let pos=rect.center();
            let button=|pressed|egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
            let changed=draft.values.next.clone();
            assert!(!pass(&mut draft,scale,&[],vec![egui::Event::PointerMoved(pos),button(true)]));
            assert!(!pass(&mut draft,scale+0.1,&[],vec![button(false)])); // scale retires old contact
            assert_eq!(draft.values.next,changed);
            assert!(!pass(&mut draft,scale+0.1,&[(Press::B,true)],vec![]));
            assert!(!pass(&mut draft,scale+0.1,&[],vec![]));
            assert!(pass(&mut draft,scale+0.1,&[(Press::B,false)],vec![]));
            return_to_root(&mut bp,draft.root_scroll);
            assert_eq!(bp.focus.current,Some(opener()));
            let scroll=bp.scroller("rows"); assert_eq!((scroll.pos,scroll.target),(27.0,53.0));
            assert_eq!(bp.settings.osk_prefs,before); // only the local test draft changed
            assert_eq!(draft.values.next,changed);
            assert_ne!(scope,Scope{epoch:2,..scope});
            assert_ne!(scope,Scope{owner:43,..scope});
        }
    }

    #[test]
    fn w52_nordic_checklist_small_150_percent_reaches_first_last_and_restores_root() {
        use OskInputLanguage::*;
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
        for scale in [1.0,1.25,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut bp=BigPicture::default();
            bp.open_settings_at(KEYBOARD,0.0);
            bp.settings.osk_prefs_loaded=true;
            let before=OskPreferences::default();
            bp.settings.osk_prefs=before.clone();
            let scope=Scope {visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
            let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr());
            draft.root_scroll=(27.0,53.0);
            let root=opener().with(("keyboard-checklist",draft.opened));
            let mut time=0.0;
            let mut pass=|draft:&mut LayoutDraft,scale:f32,presses:&[(Press,bool)],events:Vec<egui::Event>| {
                time+=1.0/120.0;
                let mut closed=false;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),events,..Default::default()},|ui|{
                    let input=capture(draft,&ctx,presses);
                    closed=draw_draft(draft,ui,screen,scale,&input);
                });
                out.textures_delta.clear();
                closed
            };
            assert!(!pass(&mut draft,scale,&[],vec![]));
            assert!(!pass(&mut draft,scale,&[],vec![]));
            let first=Item::Check(ZhCnPinyin);
            assert_eq!(draft.focus.current,Some(first.id(root)));
            assert!(draft.visible_rows.iter().any(|(item,rect)|*item==first && screen.contains_rect(*rect)));
            assert!(!pass(&mut draft,scale,&[(Press::A,false)],vec![]));
            assert_eq!(draft.values.next.enabled_languages,[EnUsQwerty]);
            assert!(!pass(&mut draft,scale,&[],vec![]));
            assert!(!pass(&mut draft,scale,&[],vec![]));

            // Each actual Focus direction follows the registry even when the
            // next row starts below the clipped 150%-scale scroll viewport.
            for lang in OskInputLanguage::ALL.into_iter().skip(1) {
                assert!(!pass(&mut draft,scale,&[(Press::Move(Dir::Down),false)],vec![]));
                assert!(!pass(&mut draft,scale,&[],vec![]));
                assert_eq!(draft.focus.current,Some(Item::Check(lang).id(root)));
                assert!(draft.visible_rows.iter().any(|(item,rect)|*item==Item::Check(lang) && screen.contains_rect(*rect)));
            }
            let last=Item::Check(ElGr);
            assert!(draft.offset>0.0);
            let rect=draft.visible_rows.iter().find(|(item,_)|*item==last).unwrap().1;
            let edge=|pos,pressed|vec![
                egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
                    phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE},
            ];
            let prior=draft.values.next.clone();
            assert!(!pass(&mut draft,scale,&[],edge(rect.center(),true)));
            assert!(!pass(&mut draft,scale+0.1,&[],edge(rect.center(),false)));
            assert_eq!(draft.values.next,prior); // old geometry cannot commit
            assert!(!pass(&mut draft,scale,&[],vec![]));
            assert!(!pass(&mut draft,scale,&[],vec![]));
            let rect=draft.visible_rows.iter().find(|(item,_)|*item==last).unwrap().1;
            assert!(screen.contains_rect(rect));
            assert!(!pass(&mut draft,scale,&[],edge(rect.center(),true)));
            assert!(!pass(&mut draft,scale,&[],edge(rect.center(),false)));
            assert_eq!(draft.values.next.enabled_languages,[EnUsQwerty,ElGr]);
            assert!(!pass(&mut draft,scale,&[],vec![]));
            assert!(!pass(&mut draft,scale,&[(Press::B,true)],vec![]));
            // A redraw at new scale still has the previous row geometry at
            // capture time: do not apply the edited draft or restore too early.
            assert!(!pass(&mut draft,scale+0.1,&[(Press::B,false)],vec![]));
            assert_eq!(draft.values.next.enabled_languages,[EnUsQwerty,ElGr]);
            assert!(pass(&mut draft,scale+0.1,&[(Press::B,false)],vec![]));
            return_to_root(&mut bp,draft.root_scroll);
            assert_eq!(bp.focus.current,Some(opener()));
            let scroll=bp.scroller("rows");
            assert_eq!((scroll.pos,scroll.target),(27.0,53.0));
            assert_eq!(bp.settings.osk_prefs,before); // no production preference I/O in this fixture
        }
    }

    #[test]
    fn w52_layout_checklist_stale_or_failed_save_retains_every_old_value() {
        let before=OskPreferences::default();
        let mut d=LayoutValues::new(before.clone());
        d.choose(Item::Check(OskInputLanguage::RuRu));
        let mut actual=before.clone();
        assert!(d.clone().commit(&mut actual, |_,_|Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert_eq!(actual,before);
        actual.current_layout=Some(OskInputLanguage::EnUsQwerty);
        let old=actual.clone();
        assert!(!d.commit(&mut actual,|_,_|panic!("stale draft must not save")).unwrap());
        assert_eq!(actual,old);
    }
}
