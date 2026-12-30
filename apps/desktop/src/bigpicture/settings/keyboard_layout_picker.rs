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
    // A move is owned by a language and the exact neighbor it crossed,
    // never by a row index that a backend refresh can reuse.
    moves: Vec<(OskInputLanguage, OskInputLanguage)>,
}

impl LayoutValues {
    fn new(before: OskPreferences) -> Self {
        Self { next: before.clone(), before, moves: Vec::new() }
    }
    fn refresh(&mut self, actual: &OskPreferences) -> bool {
        if &self.before == actual { return false; }

        let before = &self.before.enabled_languages;
        let draft = &self.next.enabled_languages;
        let mut next = actual.clone();
        // Take membership and relative order from the newly published settings.
        // Replay only this visit's net checkbox edits, never its whole old list.
        next.enabled_languages.retain(|lang| !before.contains(lang) || draft.contains(lang));
        for lang in draft.iter().copied().filter(|lang| !before.contains(lang)) {
            if !next.enabled_languages.contains(&lang) { next.enabled_languages.push(lang); }
        }
        if next.enabled_languages.is_empty() {
            // Edits valid in isolation could remove the backend's last item
            // after a concurrent removal. Keep the published set, not a default.
            next.enabled_languages.clone_from(&actual.enabled_languages);
        }

        let precedes = |items: &[OskInputLanguage], left, right| {
            items.iter().position(|&lang| lang == left)
                .zip(items.iter().position(|&lang| lang == right))
                .is_some_and(|(left, right)| left < right)
        };
        self.moves.retain(|&(lang, anchor)| {
            !precedes(before, lang, anchor) && precedes(draft, lang, anchor)
                && next.enabled_languages.contains(&lang) && next.enabled_languages.contains(&anchor)
        });
        for &(lang, anchor) in &self.moves {
            let (Some(from), Some(to)) = (
                next.enabled_languages.iter().position(|&item| item == lang),
                next.enabled_languages.iter().position(|&item| item == anchor),
            ) else { continue; };
            if from > to {
                next.enabled_languages.remove(from);
                next.enabled_languages.insert(to, lang);
            }
        }

        next.current_layout = actual.current_layout.and_then(|old|
            if next.enabled_languages.contains(&old) { Some(old) }
            else { next.enabled_languages.first().copied() });
        self.before = actual.clone();
        self.next = next;
        true
    }
    fn items(&self) -> Vec<Item> {
        OskInputLanguage::ALL.into_iter().map(Item::Check)
            .chain(self.next.enabled_languages.iter().skip(1).copied().map(Item::Earlier)).collect()
    }
    fn choose(&mut self, item: Item) -> bool {
        let changed = match item {
            // A defensive empty draft can recover with exactly the explicitly
            // selected genuine layout, not an implicit default insertion.
            Item::Check(lang) if self.next.enabled_languages.is_empty() => {
                self.next.enabled_languages.push(lang);
                true
            }
            Item::Check(lang) => {
                let removing = self.next.enabled_languages.contains(&lang);
                let changed = self.next.toggle_language(lang);
                if changed && removing { self.moves.retain(|&(left, right)| left != lang && right != lang); }
                changed
            }
            Item::Earlier(lang) => {
                let anchor = self.next.enabled_languages.iter().position(|&item| item == lang)
                    .and_then(|i| i.checked_sub(1)).map(|i| self.next.enabled_languages[i]);
                if let Some(anchor) = anchor && self.next.move_layout_earlier(lang) {
                    self.moves.retain(|&pair| pair != (lang, anchor));
                    self.moves.push((lang, anchor));
                    true
                } else { false }
            }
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
    snapshot_frame: Option<u64>,
    snapshot_contact: bool,
    #[cfg(test)]
    visible_rows: Vec<(Item,Rect)>,
    drag: Option<(egui::Pos2, egui::Pos2, bool)>,
}

impl LayoutDraft {
    fn new(scope: Scope, before: OskPreferences, opened: u64) -> Self {
        Self { scope, values: LayoutValues::new(before), opened, painted: None, back: None,
            focus: Focus::default(), geometry: SettingsPickerGeometry::default(), offset: 0.0,
            root_scroll:(0.0,0.0), last_items:Vec::new(), drag: None,
            snapshot_frame:None, snapshot_contact:false,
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
    }

    fn refresh_snapshot(&mut self, frame: u64, actual: Option<&OskPreferences>) {
        if actual.is_none_or(|actual| self.values.refresh(actual)) {
            self.snapshot_frame = Some(frame);
            self.painted = None;
            self.back = None;
            self.drag = None;
        }
    }
}

// Use only a coherent, currently published root snapshot. A transient copy
// mismatch never closes the owner's sheet or changes its on-disk CAS witness.
pub(in crate::bigpicture::settings) fn published_prefs<'a>(bp: &'a BigPicture, ctx: &egui::Context) -> Option<&'a OskPreferences> {
    let prefs = &bp.settings.osk_prefs;
    (bp.settings.osk_prefs_loaded
        && ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))).as_ref() == Some(prefs))
        .then_some(prefs)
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

fn fitted_label(p: &egui::Painter, text: String, mut font: FontId, color: Color32,
    width: f32, room: f32) -> std::sync::Arc<egui::Galley> {
    // Natural wrapping is the ordinary case. Fit only a genuinely oversized
    // label in the short view, keeping the full accessible label on its row.
    let mut g = p.layout(text.clone(), font.clone(), color, width);
    for _ in 0..8 {
        if (g.size().y <= room + 0.25 && g.size().x <= width + 0.25) || font.size <= 4.0 { break; }
        let factor = (room / g.size().y.max(1.0)).min(width / g.size().x.max(1.0));
        let smaller = (font.size * factor.clamp(0.5, 0.92)).max(4.0);
        if smaller >= font.size { break; }
        font.size = smaller;
        g = p.layout(text.clone(), font.clone(), color, width);
    }
    g
}

fn draw_draft(draft: &mut LayoutDraft, ui: &Ui, screen: Rect, scale: f32,
    input: &SettingsDropdownFrame) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let fresh = frame != draft.opened && draft.painted.is_some_and(|last|last.checked_add(1)==Some(frame))
        && !ctx.will_discard() && ctx.current_pass_index() == 0;
    let screen = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if !screen.is_positive() || !screen.is_finite() || screen.width()<24.0 || screen.height()<24.0 {
        draft.back = None;
        return false;
    }
    let s = option_sheet::checklist_fit_scale(screen, primitives::sanitize_scale(scale));
    let p = ui.painter();
    let width = (640.0*s).min(screen.width()*0.94);
    let pad = (16.0*s).min(width * 0.1);
    let check = (26.0*s).min(width * 0.12);
    let font = FontId::proportional(21.0*s);
    let card_max = screen.height() * 0.90;
    let title_room = (card_max * 0.4).min((card_max - 48.0*s).max(1.0)).max(1.0);
    let title = t!("Select Available Keyboards");
    let title_g = fitted_label(p, title.into(), font.clone(), Color32::WHITE,
        (width-2.0*pad).max(1.0), (title_room-2.0*pad).max(1.0));
    let title_h = (title_g.size().y+2.0*pad).max(48.0*s).min(title_room);
    let body_capacity = (card_max - title_h).max(1.0);
    // Reserve the real scrollbar lane permanently so a contact on its edge
    // cannot toggle a language. Measure labels in the actual remaining width.
    let gutter = (6.0*s).max(3.0).min(width*0.08);
    let row_width = (width-gutter).max(1.0);
    let items = draft.values.items();
    let rows: Vec<_> = items.iter().map(|&item| {
        let label_room = if matches!(item,Item::Check(_)) { row_width-3.0*pad-check }
            else { row_width-2.0*pad };
        let g = fitted_label(p, item.label(), font.clone(), Color32::PLACEHOLDER,
            label_room.max(1.0), (body_capacity-2.0*pad).max(1.0));
        let h = (g.size().y+2.0*pad).max(48.0*s).min(body_capacity);
        (item,g,h)
    }).collect();
    let total: f32 = rows.iter().map(|x|x.2).sum();
    let body_h = total.min(body_capacity);
    let card = Rect::from_center_size(screen.center(), vec2(width,title_h+body_h));
    let body = Rect::from_min_max(pos2(card.left(),card.top()+title_h),card.max);
    let _shell = primitives::sp_modal_shell(ui, screen, card, 1.0, None, s);
    let title_band = Rect::from_min_max(card.min, pos2(card.right(),body.top()));
    let chrome = p.with_clip_rect(title_band);
    chrome.galley(pos2(card.left()+pad,card.top()+(title_h-title_g.size().y)*0.5),title_g,Color32::WHITE);
    let (wheel, pos, press_pos, pressed, down, released, contact) = ui.input(|i| {
        let pointer = &i.pointer;
        let wheel = if pointer.hover_pos().is_some_and(|pt|body.contains(pt)) { i.smooth_scroll_delta.y } else { 0.0 };
        let pressed=pointer.primary_pressed(); let down=pointer.primary_down(); let released=pointer.primary_released();
        let edge = i.events.iter().rev().find_map(|event| match event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, .. } => Some(*pos),
            _ => None,
        });
        let press_pos = i.events.iter().rev().find_map(|event| match event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
            _ => None,
        });
        (wheel,edge.or(pointer.interact_pos()),press_pos,pressed,down,released,
            pressed||down||released||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})))
    });
    // Include the original requested scale as well: compact-fitting two
    // different host scales to the same measured size still retires the
    // old input presentation.
    let (reflow, retired) = draft.geometry.observe_surface(ctx, screen,
        primitives::sanitize_scale(scale), Some(s), contact);
    let snapshot_changed = draft.snapshot_frame == Some(frame);
    if snapshot_changed && contact { draft.snapshot_contact = true; }
    if !snapshot_changed && !contact { draft.snapshot_contact = false; }
    let reflow=reflow || snapshot_changed || (!draft.last_items.is_empty()&&draft.last_items!=items);
    let root=opener().with(("keyboard-checklist",draft.opened));
    // When an Earlier row no longer exists, retain the actual language, not
    // the next item occupying its old pixel rectangle.
    if let Some(Item::Earlier(lang)) = draft.last_items.iter().copied()
        .find(|item| Some(item.id(root)) == draft.focus.current && !items.contains(item))
    {
        draft.focus.current=Some(Item::Check(lang).id(root));
    }
    draft.last_items=items.clone();
    #[cfg(test)]
    draft.visible_rows.clear();
    let allowed = fresh && !reflow && !retired && !draft.snapshot_contact;
    // Native B/Escape Done is explicit only on a fresh, neutral pass.
    // A simultaneous scroll/release is not a save or a second edge.
    if safe_back(draft, frame, allowed && !contact && !input.raw_move
        && wheel.abs()<=0.01 && draft.drag.is_none()) { return true; }
    let mut drag_delta=0.0;
    let mut scrolling=false;
    // egui extends small widget hit targets beyond their painted rectangle.
    // Preserve the real down/up pair independently of Response::clicked().
    // A release without this modal's prior down is never an edit.
    let mut tap_endpoints = None;
    if allowed {
        if pressed {
            // If both edges arrived in one frame, the release must not
            // replace the actual down origin before the distance check.
            draft.drag=press_pos.or(pos).filter(|pt|body.contains(*pt)).map(|pt|(pt,pt,false));
        }
        if let Some((start,last,dragging))=draft.drag.as_mut() {
            if let Some(pos)=pos {
                // The first movement sample beyond the threshold can be the
                // release itself. It must not turn into a click on lift.
                if (down || released) && (pos-*start).length()>8.0*s { *dragging=true; }
                if wheel.abs()>0.01 || input.raw_move { *dragging=true; }
                if *dragging { drag_delta=pos.y-last.y; *last=pos; scrolling=true; }
                else if released { tap_endpoints=Some((*start,pos)); }
            }
        }
        if released || !down { draft.drag=None; }
    } else { draft.drag=None; }
    let previous=draft.focus.current;
    draft.focus.begin_drawer(ui,input.dir.filter(|_|allowed&&!contact&&!scrolling&&wheel.abs()<=0.01),
        allowed&&!contact&&input.confirm&&!input.raw_move&&!scrolling&&wheel.abs()<=0.01, |_|false,false);
    if draft.focus.current.is_none() || !items.iter().any(|item|Some(item.id(root))==draft.focus.current) {
        draft.focus.current=items.first().map(|item|item.id(root));
    }
    if !allowed || scrolling || input.raw_move || wheel.abs()>0.01 {
        draft.focus.take_press();
        draft.focus.retire_drawer_pointer_for_repaint();
    }
    let active = rows.iter().position(|(item,_,_)|Some(item.id(root))==draft.focus.current).unwrap_or(0);
    let manual_scroll = allowed && (scrolling || wheel.abs()>0.01);
    if allowed { draft.offset=(draft.offset-wheel-drag_delta).clamp(0.0,(total-body_h).max(0.0)); }
    if manual_scroll {
        // Carry actual focus with the viewport, without snapping the physical
        // drag. Prefer a completely shown row; otherwise the closest visibly
        // intersecting row and let a subsequent controller A reveal only.
        let mut top = 0.0;
        let mut best_full = None;
        let mut best_part = None;
        for (i,(_,_,h)) in rows.iter().enumerate() {
            let visible = (top+*h).min(draft.offset+body_h)-top.max(draft.offset);
            if visible > 0.0 {
                let distance = i.abs_diff(active);
                if best_part.is_none_or(|(d,_)| distance < d) {best_part=Some((distance,i));}
                if visible+0.5>=*h && best_full.is_none_or(|(d,_)| distance<d) {
                    best_full=Some((distance,i));
                }
            }
            top+=*h;
        }
        if let Some((_,i))=best_full.or(best_part) {
            draft.focus.current=Some(rows[i].0.id(root));
        }
    } else if previous != draft.focus.current || reflow || draft.focus.moved {
        let top: f32=rows.iter().take(active).map(|x|x.2).sum();
        let height=rows.get(active).map_or(0.0,|x|x.2);
        draft.offset=option_sheet::checklist_reveal(draft.offset,top,height,body_h,total);
    }
    draft.offset=draft.offset.clamp(0.0,(total-body_h).max(0.0));
    let mut y=body.top()-draft.offset;
    let mut picked=None;
    let mut paint_rows=Vec::new();
    for (item,g,h) in rows {
        let rect=Rect::from_min_size(pos2(body.left(),y),vec2(row_width,h)); y+=h;
        let visible=rect.intersect(body);
        // A pathological tiny label that cannot actually fit is reveal-only,
        // never an invisible or clipped confirmation target.
        let label_width=if matches!(item,Item::Check(_)) {rect.width()-3.0*pad-check}
            else {rect.width()-2.0*pad};
        let fully_visible=visible.is_positive() && visible.height()+0.5>=rect.height()
            && g.size().y<=rect.height()+0.5 && g.size().x<=label_width+0.5;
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
        // A native controller confirm is unchanged. A pointer activation
        // additionally needs both physical edges inside this very row: no
        // scrollbar/gutter slop, release-only hit, or neighbouring row.
        let exact_tap=tap_endpoints.is_some_and(|(start,end)|
            visible.contains(start) && visible.contains(end));
        let controller_confirm=input.confirm && !contact;
        if allowed && !scrolling && wheel.abs()<=0.01 && !input.raw_move
            && hit.activated && (controller_confirm || exact_tap) {
            if fully_visible {picked=Some(item);}
            else {
                let start=rect.top()-body.top()+draft.offset;
                draft.offset=option_sheet::checklist_reveal(draft.offset,start,h,body_h,total);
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
        let label_right=rect.right()-pad-if matches!(item,Item::Check(_)){pad+check}else{0.0};
        let label_band=Rect::from_min_max(pos2(rect.left()+pad,rect.top()),pos2(label_right,rect.bottom()));
        row.with_clip_rect(label_band).galley(pos2(rect.left()+pad,rect.center().y-g.size().y*0.5),g,ink);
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
        let thumb_width=gutter.min(3.0);
        painter.rect_filled(Rect::from_min_size(pos2(body.right()-thumb_width,top),vec2(thumb_width,h)),1,Color32::GRAY);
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
        && ui.is_enabled())
}

pub(super) fn draw(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, screen: Rect,
    input: &SettingsDropdownFrame) {
    let Some(mut draft)=bp.settings.listed_dropdown.keyboard_layout.take() else {return;};
    let ctx=ui.ctx();
    let valid=Scope::current(bp,f,ctx)==Some(draft.scope) && draft.visit_matches(bp,ctx)
        && ui.is_enabled();
    let commit=if valid {
        let current=published_prefs(bp,ctx);
        if ctx.current_pass_index() == 0 && !ctx.will_discard() {
            draft.refresh_snapshot(ctx.cumulative_frame_nr(),current);
        }
        // Paint the real rows even while publication is settling; neither
        // an old input nor a memory-only snapshot may submit a write.
        let close=draw_draft(&mut draft,ui,screen,f.s,input);
        current.is_some() && close
    } else { false };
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
    fn w52_layout_checklist_release_only_drag_and_gutter_leave_edited_set_unchanged() {
        use OskInputLanguage::*;
        for scale in [0.75,1.5] {
            let ctx=egui::Context::default();
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
            let mut bp=BigPicture::default();
            bp.open_settings_at(KEYBOARD,0.0);
            let mut actual=OskPreferences::default();
            let before=actual.clone();
            let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
            let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr());
            draft.root_scroll=(27.0,53.0);
            let root=opener().with(("keyboard-checklist",draft.opened));
            let mut time=0.0;
            let mut pass=|draft:&mut LayoutDraft, presses:&[(Press,bool)],events:Vec<egui::Event>| {
                time+=1.0/120.0;
                let mut closed=false;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),events,..Default::default()},|ui|{
                    let input=capture(draft,&ctx,presses);
                    closed=draw_draft(draft,ui,screen,scale,&input);
                });
                out.textures_delta.clear();
                closed
            };
            let pointer=|pos,pressed|vec![egui::Event::PointerMoved(pos),
                egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(!pass(&mut draft,&[],vec![]));
            let first=draft.visible_rows.iter().find(|(item,_)|*item==Item::Check(ZhCnPinyin)).unwrap().1;
            assert!(!pass(&mut draft,&[],pointer(first.center(),true)));
            // No intervening move frame: the release is the first actual
            // sample beyond the scroll threshold.
            let release=first.center()-vec2(0.0,100.0);
            assert!(!pass(&mut draft,&[],pointer(release,false)));
            assert!(draft.offset>0.0);
            assert_eq!(draft.values.next,before);
            assert!(draft.visible_rows.iter().any(|(item,_)|Some(item.id(root))==draft.focus.current));
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(!pass(&mut draft,&[],vec![]));
            let row=draft.visible_rows[0].1;
            let old_offset=draft.offset;
            let mut both=pointer(row.center(),true);
            both.extend(pointer(row.center()-vec2(0.0,60.0),false));
            assert!(!pass(&mut draft,&[],both));
            assert!(draft.offset>old_offset);
            assert_eq!(draft.values.next,before);
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(!pass(&mut draft,&[],vec![]));
            let row=draft.visible_rows[0].1;
            // The measured row stops before the scrollbar edge.
            let gutter=pos2(row.right()+0.5,row.center().y);
            assert!(!pass(&mut draft,&[],pointer(gutter,true)));
            assert!(!pass(&mut draft,&[],pointer(gutter,false)));
            assert_eq!(draft.values.next,before);
            // The near-edge slop also cannot manufacture a row press when
            // only one of the two physical endpoints is inside the row.
            let inner=pos2(row.right()-0.5,row.center().y);
            for (start,end) in [(gutter,inner),(inner,gutter)] {
                assert!(!pass(&mut draft,&[],vec![]));
                assert!(!pass(&mut draft,&[],pointer(start,true)));
                assert!(!pass(&mut draft,&[],pointer(end,false)));
                assert_eq!(draft.values.next,before);
            }
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(!pass(&mut draft,&[],pointer(inner,false)));
            assert_eq!(draft.values.next,before);
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(!pass(&mut draft,&[],vec![]));
            assert!(pass(&mut draft,&[(Press::B,false)],vec![]));
            return_to_root(&mut bp,draft.root_scroll);
            assert_eq!(bp.focus.current,Some(opener()));
            let scroll=bp.scroller("rows"); assert_eq!((scroll.pos,scroll.target),(27.0,53.0));
            assert!(!draft.values.commit(&mut actual,|_,_|panic!("untouched Done must not save")).unwrap());
            assert_eq!(actual,before);
        }
    }

    #[test]
    fn w52_layout_checklist_short_long_label_and_empty_draft_are_visible_without_fake_layouts() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(250.0,140.0));
        let s=option_sheet::checklist_fit_scale(screen,1.5);
        assert!(s<1.5 && s>0.0);
        // The short view reserves both real bands, including one full row.
        let room=screen.height()*0.90;
        assert!(room>=96.0*s);
        let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui|{
            let text="Déplacer le clavier norvégien (QWERTY) plus tôt dans la liste".to_owned();
            let g=fitted_label(ui.painter(),text.clone(),FontId::proportional(21.0*s),
                Color32::WHITE,130.0,45.0);
            assert_eq!(g.job.text,text);
            assert!(g.size().y<=45.5);
            assert!(g.size().x<=130.5);
        });
        out.textures_delta.clear();
        let before=OskPreferences{enabled_languages:Vec::new(),current_layout:None,..Default::default()};
        let mut actual=before.clone();
        let mut draft=LayoutValues::new(before.clone());
        assert_eq!(draft.items().len(),OskInputLanguage::ALL.len());
        assert!(!draft.clone().commit(&mut actual,|_,_|panic!("empty Done cannot save")).unwrap());
        assert!(draft.choose(Item::Check(OskInputLanguage::FiFiQwerty)));
        assert_eq!(draft.next.enabled_languages,vec![OskInputLanguage::FiFiQwerty]);
        assert!(!draft.choose(Item::Check(OskInputLanguage::FiFiQwerty)));
        assert_eq!(actual,before);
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

    #[test]
    fn w52_live_layout_refresh_rebases_only_explicit_edits_and_preserves_latest_current() {
        use OskInputLanguage::*;
        let before=OskPreferences{enabled_languages:vec![EnUsQwerty,ZhCnPinyin,RuRu],
            current_layout:Some(EnUsQwerty),..Default::default()};
        let mut values=LayoutValues::new(before);
        assert!(values.choose(Item::Check(ZhCnPinyin)));
        assert!(values.choose(Item::Check(EnUsDvorak)));
        assert!(values.choose(Item::Earlier(EnUsDvorak)));
        // Backend removed the old current, reordered, added two layouts,
        // and selected a new current while the sheet was open.
        let mut actual=OskPreferences{enabled_languages:vec![FrFrAzerty,RuRu,ZhCnPinyin,EnUsColemak],
            current_layout:Some(EnUsColemak),scale_pct:125,..Default::default()};
        assert!(values.refresh(&actual));
        assert_eq!(values.next.enabled_languages,[FrFrAzerty,EnUsDvorak,RuRu,EnUsColemak]);
        assert_eq!(values.next.current_layout,Some(EnUsColemak));
        assert_eq!(values.next.scale_pct,125);
        assert!(!values.refresh(&actual));
        // A second refresh removes the anchor. Do not restore it, or flatten
        // the latest untouched order to the original draft.
        actual.enabled_languages=vec![EnUsColemak,FrFrAzerty,ZhCnPinyin,ElGr];
        assert!(values.refresh(&actual));
        assert_eq!(values.next.enabled_languages,[EnUsColemak,FrFrAzerty,ElGr,EnUsDvorak]);
        let before=actual.clone();
        assert!(values.commit(&mut actual,|seen,next|{
            assert_eq!(seen,&before);
            assert_eq!(next.current_layout,Some(EnUsColemak));
            Ok(())
        }).unwrap());
    }

    #[test]
    fn w52_live_layout_refresh_does_not_remove_the_backend_last_item_or_write_untouched() {
        use OskInputLanguage::*;
        let before=OskPreferences{enabled_languages:vec![EnUsQwerty,RuRu],
            current_layout:Some(EnUsQwerty),..Default::default()};
        let mut values=LayoutValues::new(before);
        assert!(values.choose(Item::Check(EnUsQwerty)));
        let mut actual=OskPreferences{enabled_languages:vec![EnUsQwerty],
            current_layout:Some(EnUsQwerty),..Default::default()};
        assert!(values.refresh(&actual));
        assert_eq!(values.next,actual);
        assert!(!values.choose(Item::Check(EnUsQwerty)));
        assert!(!values.commit(&mut actual,|_,_|panic!("never save a no-op")).unwrap());

        let mut values=LayoutValues::new(actual.clone());
        actual.enabled_languages.insert(0,EnUsColemak);
        assert!(values.refresh(&actual));
        assert_eq!(values.next,actual);
        assert!(!values.commit(&mut actual,|_,_|panic!("refresh alone cannot save")).unwrap());
    }

    #[test]
    fn w52_live_layout_refresh_real_picker_retires_touch_and_same_frame_done_at_150_percent() {
        use OskInputLanguage::*;
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1100.,740.));
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        bp.settings.osk_prefs_loaded=true;
        let before=OskPreferences{enabled_languages:vec![EnUsQwerty,RuRu],
            current_layout:Some(EnUsQwerty),..Default::default()};
        bp.settings.osk_prefs=before.clone();
        notifications::publish_osk_prefs(&ctx,&before);
        let scope=Scope {visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
        let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr());
        assert!(draft.values.choose(Item::Check(EnUsDvorak)));
        let mut time=0.;
        let mut pass=|bp:&BigPicture,draft:&mut LayoutDraft,presses:&[(Press,bool)],events:Vec<egui::Event>|{
            time+=1./120.;
            let mut closed=false;
            let mut raw=egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),events,..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(1.5);
            let mut out=ctx.run_ui(raw,|ui|{
                assert!(draft.visit_matches(bp,&ctx));
                let input=capture(draft,&ctx,presses);
                draft.refresh_snapshot(ctx.cumulative_frame_nr(),published_prefs(bp,&ctx));
                closed=draw_draft(draft,ui,screen,1.5,&input);
            });
            out.textures_delta.clear();
            closed
        };
        assert!(!pass(&bp,&mut draft,&[],vec![]));
        assert!(!pass(&bp,&mut draft,&[],vec![]));
        let pos=draft.visible_rows.iter().find(|(item,_)|*item==Item::Check(RuRu)).unwrap().1.center();
        let edge=|pressed|vec![egui::Event::PointerMoved(pos),
            egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert!(!pass(&bp,&mut draft,&[],edge(true)));
        let old=bp.settings.osk_prefs.clone();
        bp.settings.osk_prefs.enabled_languages=vec![RuRu,EnUsColemak,EnUsQwerty];
        // Temporarily mismatched copies are not a new authoritative state.
        assert!(!pass(&bp,&mut draft,&[(Press::B,false)],vec![]));
        assert_eq!(draft.values.before,old);
        notifications::publish_osk_prefs(&ctx,&bp.settings.osk_prefs);
        assert!(!pass(&bp,&mut draft,&[(Press::B,false)],edge(false)));
        assert_eq!(draft.values.next.enabled_languages,[RuRu,EnUsColemak,EnUsQwerty,EnUsDvorak]);
        assert_eq!(draft.values.next.current_layout,Some(EnUsQwerty));
        assert!(!pass(&bp,&mut draft,&[],vec![]));
        assert!(pass(&bp,&mut draft,&[(Press::B,false)],vec![]));
        assert_eq!(bp.settings.osk_prefs.enabled_languages,[RuRu,EnUsColemak,EnUsQwerty]);
        assert_ne!(Item::Check(EnUsDvorak).id(opener()),Item::Check(EnUsColemak).id(opener()));
    }

}
