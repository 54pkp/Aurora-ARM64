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

// Replay the real draft and transactional commit with an in-memory writer
// for the sibling Settings Preview integration fixture.
#[cfg(test)]
pub(in crate::bigpicture::settings) fn m46j_commit_draft_for_preview(
    actual: &mut OskPreferences,
    move_earlier: Option<OskInputLanguage>,
    remove: Option<OskInputLanguage>,
) {
    let mut draft = LayoutValues::new(actual.clone());
    if let Some(layout) = move_earlier {
        assert!(draft.choose(Item::Earlier(layout)));
    }
    if let Some(layout) = remove {
        assert!(draft.choose(Item::Check(layout)));
    }
    assert!(draft.commit(actual, |_, _| Ok(())).unwrap());
}

// Enable the final catalogue row through the same visit draft and CAS path
// used by the live picker; the test writer never reaches the user's settings.
#[cfg(test)]
pub(in crate::bigpicture::settings) fn m56c_enable_last_for_preview(actual: &mut OskPreferences) {
    let last = *OskInputLanguage::ALL.last().unwrap();
    let mut draft = LayoutValues::new(actual.clone());
    assert!(!actual.enabled_languages.contains(&last));
    assert!(draft.choose(Item::Check(last)));
    assert!(draft.commit(actual, |_, next| {
        assert_eq!(next.enabled_languages.last(), Some(&last));
        Ok(())
    }).unwrap());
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

/// The surviving crossings are precedence constraints, not insertion commands.
/// Their edges agree with the final draft, so they cannot form a cycle. Pull
/// each row's unmet predecessors just before it, in the latest order, rather
/// than allowing the old action sequence to invert unchanged relationships.
fn rebase_layout_order(
    latest: &[OskInputLanguage],
    crossings: &[(OskInputLanguage, OskInputLanguage)],
) -> Vec<OskInputLanguage> {
    fn place(
        layout: OskInputLanguage,
        latest: &[OskInputLanguage],
        crossings: &[(OskInputLanguage, OskInputLanguage)],
        ordered: &mut Vec<OskInputLanguage>,
    ) {
        if ordered.contains(&layout) { return; }
        for &earlier in latest {
            if crossings.contains(&(earlier, layout)) {
                place(earlier, latest, crossings, ordered);
            }
        }
        ordered.push(layout);
    }

    let mut ordered = Vec::with_capacity(latest.len());
    for &layout in latest {
        place(layout, latest, crossings, &mut ordered);
    }
    ordered
}

#[derive(Clone, Debug)]
struct LayoutValues {
    before: OskPreferences,
    next: OskPreferences,
    // Checkbox undo restores the visit's order, not an implicit move to last.
    // Keep positions of temporarily unchecked rows until a publication retires them.
    order: Vec<OskInputLanguage>,
    // A move is owned by a language and the exact neighbor it crossed,
    // never by a row index that a backend refresh can reuse.
    moves: Vec<(OskInputLanguage, OskInputLanguage)>,
}

impl LayoutValues {
    fn new(before: OskPreferences) -> Self {
        Self {
            order: before.enabled_languages.clone(),
            next: before.clone(),
            before,
            moves: Vec::new(),
        }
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
        if !self.moves.is_empty() {
            next.enabled_languages = rebase_layout_order(&next.enabled_languages, &self.moves);
        }

        next.current_layout = actual.current_layout.and_then(|old|
            if next.enabled_languages.contains(&old) { Some(old) }
            else { next.enabled_languages.first().copied() });
        // A publication establishes a new order witness. Preserve its rank
        // for temporarily unchecked published rows, without replaying retired
        // crossings or reordering any visible rows around such a row.
        self.order.clone_from(&next.enabled_languages);
        let published = &actual.enabled_languages;
        for (i, &lang) in published.iter().enumerate() {
            if self.order.contains(&lang) { continue; }
            let rank = |candidate: &OskInputLanguage| self.order.iter().position(|item| item == candidate);
            let index = published[..i].iter().rev().find_map(rank).map(|i| i + 1)
                .or_else(|| published[i + 1..].iter().find_map(rank))
                .unwrap_or(self.order.len());
            self.order.insert(index, lang);
        }
        self.before = actual.clone();
        self.next = next;
        true
    }
    fn opening_item(&self, effective: Option<OskInputLanguage>) -> Option<Item> {
        // The native Settings Current Layout can be a real ordinary
        // observation or locale fallback even when no explicit value has
        // been saved. This witness changes focus alone, not preferences.
        self.before.current_layout.or(effective)
            .filter(|lang| self.before.enabled_languages.contains(lang))
            .map(Item::Check)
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
                if !self.order.contains(&lang) { self.order.push(lang); }
                true
            }
            Item::Check(lang) => {
                let adding = !self.next.enabled_languages.contains(&lang);
                let changed = self.next.toggle_language(lang);
                if changed && adding {
                    if !self.order.contains(&lang) { self.order.push(lang); }
                    self.next.enabled_languages = self.order.iter().copied()
                        .filter(|lang| self.next.enabled_languages.contains(lang)).collect();
                }
                changed
            }
            Item::Earlier(lang) => {
                let anchor = self.next.enabled_languages.iter().position(|&item| item == lang)
                    .and_then(|i| i.checked_sub(1)).map(|i| self.next.enabled_languages[i]);
                if let Some(anchor) = anchor && self.next.move_layout_earlier(lang) {
                    // Move before the same enabled neighbour, keeping unchecked
                    // rows in the witness without letting them block the move.
                    if let Some(index) = self.order.iter().position(|&item| item == lang)
                        && let Some(anchor_index) = self.order.iter().position(|&item| item == anchor)
                    {
                        self.order.remove(index);
                        self.order.insert(anchor_index, lang);
                    }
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
    fn commit(&self, actual: &mut OskPreferences,
        save: impl FnOnce(&OskPreferences,&OskPreferences) -> std::io::Result<()>) -> std::io::Result<bool> {
        if *actual != self.before || self.next == self.before || self.next.enabled_languages.is_empty() {
            return Ok(false);
        }
        save(&self.before,&self.next)?;
        *actual = self.next.clone();
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SaveNotice { Rejected, Review }

impl SaveNotice {
    fn message(self) -> &'static str {
        match self {
            Self::Rejected => t!("Keyboard setting save could not be confirmed."),
            Self::Review => t!("Keyboard settings changed. Review the layouts before confirming again."),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveDisposition { Keep, ReadConflict, Close, Saved }

pub(super) struct LayoutDraft {
    scope: Scope,
    values: LayoutValues,
    save_notice: Option<SaveNotice>,
    opened: u64,
    opening_effective: Option<OskInputLanguage>,
    painted: Option<u64>,
    back: Option<u64>,
    focus: Focus,
    geometry: SettingsPickerGeometry,
    offset: f32,
    root_scroll: (f32,f32),
    last_items: Vec<Item>,
    presentation: Option<Id>,
    snapshot_frame: Option<u64>,
    presentation_contact: bool,
    #[cfg(test)]
    visible_rows: Vec<(Item,Rect)>,
    drag: Option<(egui::Pos2, egui::Pos2, bool)>,
}

impl LayoutDraft {
    fn new(scope: Scope, before: OskPreferences, opened: u64) -> Self {
        Self { scope, values: LayoutValues::new(before), save_notice: None, opened, opening_effective: None, painted: None, back: None,
            focus: Focus::default(), geometry: SettingsPickerGeometry::default(), offset: 0.0,
            root_scroll:(0.0,0.0), last_items:Vec::new(), drag: None,
            presentation:None, snapshot_frame:None, presentation_contact:false,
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

    fn retire_input(&mut self, frame: u64) {
        self.snapshot_frame = Some(frame);
        self.painted = None;
        self.back = None;
        self.drag = None;
        self.focus.take_press();
        self.focus.retire_drawer_pointer_for_repaint();
    }

    fn refresh_snapshot(&mut self, frame: u64, actual: Option<&OskPreferences>) {
        let Some(actual) = actual else { self.retire_input(frame); return; };
        if self.values.refresh(actual) {
            if self.save_notice.is_some() { self.save_notice = Some(SaveNotice::Review); }
            self.retire_input(frame);
        }
    }

    fn keep_with_notice(&mut self, frame: u64, notice: SaveNotice) -> SaveDisposition {
        self.save_notice = Some(notice);
        self.retire_input(frame);
        SaveDisposition::Keep
    }

    fn finish_back(&mut self, frame: u64, actual: &mut OskPreferences,
        save: impl FnOnce(&OskPreferences, &OskPreferences) -> std::io::Result<()>) -> SaveDisposition {
        if *actual != self.values.before {
            self.values.refresh(actual);
            return self.keep_with_notice(frame, SaveNotice::Review);
        }
        match self.values.commit(actual, save) {
            Ok(true) => SaveDisposition::Saved,
            Ok(false) => SaveDisposition::Close,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                self.keep_with_notice(frame, SaveNotice::Rejected);
                SaveDisposition::ReadConflict
            }
            Err(_) => self.keep_with_notice(frame, SaveNotice::Rejected),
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
    let language=i18n::language();
    let recent=bp.osk.recent_settings_layout(before,language);
    draft.opening_effective=before.settings_current_layout(language,recent);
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
    result.raw_move = presses.iter().any(|&(p,_)| matches!(p, Press::Move(_)));
    if back {
        draft.request_back(ctx.cumulative_frame_nr());
        return result;
    }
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
    let screen = screen.intersect(ctx.content_rect()).intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if !screen.is_positive() || !screen.is_finite() || screen.width()<24.0 || screen.height()<24.0 {
        draft.back = None;
        return false;
    }
    let s = option_sheet::checklist_fit_scale(screen, primitives::sanitize_scale(scale));
    let p = ui.painter();
    let width = (640.0*s).min(screen.width()*0.94);
    let pad = (16.0*s).min(width * 0.1);
    let check = (26.0*s).min(width * 0.12);
    // This is the published accessibility preference, not the on-screen
    // keyboard's own scale or the Accessibility page's transient preview.
    use crate::bigpicture::steam_ui::settings_paint::{native_text_scale_pct, text_scale_factor};
    let text_pct = native_text_scale_pct(ctx);
    let text_scale = text_scale_factor(text_pct);
    let check_font = FontId::proportional(21.0*s);
    let font = FontId::proportional(21.0*s*text_scale);
    let card_max = screen.height() * 0.90;
    let row_min = 48.0*s;
    // Cap the notice even for long translations. Give each band its own
    // wrapping room and keep an entire real row below both bands.
    let chrome_room = card_max - row_min;
    let notice_room = if draft.save_notice.is_some() {
        (card_max * 0.22 * text_scale).min(row_min * text_scale).min(chrome_room * 0.45)
    } else { 0.0 };
    let title_room = (card_max * 0.4).min(chrome_room - notice_room).max(1.0);
    let title_pad = pad.min(title_room * 0.2);
    let title = t!("Select Available Keyboards");
    let title_g = option_sheet::fitted_label(p, title, font.clone(), Color32::WHITE,
        (width-2.0*pad).max(1.0), (title_room-2.0*title_pad).max(1.0));
    let title_h = (title_g.size().y+2.0*title_pad).max(row_min).min(title_room);
    let notice = draft.save_notice.map(|notice| {
        let ink = Color32::from_rgb(255, 211, 138);
        let notice_pad = pad.min(notice_room * 0.25);
        let g = option_sheet::fitted_label(p, notice.message(), FontId::proportional(17.0*s*text_scale),
            ink, (width-2.0*pad).max(1.0), (notice_room-notice_pad).max(1.0));
        let h = (g.size().y+notice_pad).min(notice_room);
        (g, h, ink)
    });
    let notice_h = notice.as_ref().map_or(0.0, |(_, h, _)| *h);
    let body_capacity = (card_max - title_h - notice_h).max(1.0);
    let row_pad = pad.min(body_capacity * 0.2);
    // Reserve the real scrollbar lane permanently so a contact on its edge
    // cannot toggle a language. Measure labels in the actual remaining width.
    let gutter = (6.0*s).max(3.0).min(width*0.08);
    let row_width = (width-gutter).max(1.0);
    let items = draft.values.items();
    let rows: Vec<_> = items.iter().map(|&item| {
        let label_room = if matches!(item,Item::Check(_)) { row_width-3.0*pad-check }
            else { row_width-2.0*pad };
        let g = option_sheet::fitted_label(p, &item.label(), font.clone(), Color32::PLACEHOLDER,
            label_room.max(1.0), (body_capacity-2.0*row_pad).max(1.0));
        let h = (g.size().y+2.0*row_pad).max(row_min).min(body_capacity);
        (item,g,h)
    }).collect();
    let total: f32 = rows.iter().map(|x|x.2).sum();
    let body_h = total.min(body_capacity);
    let card = Rect::from_center_size(screen.center(), vec2(width,title_h+notice_h+body_h));
    let body = Rect::from_min_max(pos2(card.left(),card.top()+title_h+notice_h),card.max);
    let _shell = primitives::sp_modal_shell(ui, screen, card, 1.0, None, s);
    let title_bottom = card.top()+title_h;
    let title_band = Rect::from_min_max(card.min, pos2(card.right(),title_bottom));
    let chrome = p.with_clip_rect(title_band);
    chrome.galley(pos2(card.left()+pad,card.top()+(title_h-title_g.size().y)*0.5),title_g,Color32::WHITE);
    if let Some((g, h, ink)) = notice {
        let band = Rect::from_min_max(pos2(card.left(),title_bottom),pos2(card.right(),body.top()));
        p.with_clip_rect(band).galley(pos2(card.left()+pad,title_bottom+(h-g.size().y)*0.5),g,ink);
    }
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
    // Reopen the confirmed current layout at its newly measured row, never
    // at a scroll position inherited from an older checklist.
    let first_presentation = draft.presentation.is_none();
    // Same BCP47 row does not imply the same touch surface: localized
    // wrapping can move its boundary without changing viewport or scale.
    // Include requested text scale even if compact fitting makes the band
    // geometry identical. Old touch edges and this frame's Back must retire.
    let presentation = rows.iter().fold(Id::new((title, title_h.to_bits(), draft.save_notice, notice_h.to_bits(), text_pct)), |id, (item, g, h)|
        id.with((*item, g.job.text.as_str(), h.to_bits())));
    let changed = draft.presentation.replace(presentation).is_some_and(|old| old != presentation)
        || draft.snapshot_frame == Some(frame);
    if changed && contact { draft.presentation_contact = true; }
    if !changed && !contact { draft.presentation_contact = false; }
    let reflow = reflow || changed;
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
    let allowed = fresh && !reflow && !retired && !draft.presentation_contact;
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
        let opening_item = if first_presentation { draft.values.opening_item(draft.opening_effective) } else { None };
        draft.focus.current = opening_item.or_else(|| items.first().copied()).map(|item| item.id(root));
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
            if checked { row.text(square.center(),Align2::CENTER_CENTER,"✓",check_font.clone(),ink); }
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

pub(in crate::bigpicture::settings) fn owns_conflict_read(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    bp.settings.listed_dropdown.keyboard_layout.as_ref().is_some_and(|draft|
        Scope::current(bp, f, ctx) == Some(draft.scope) && draft.visit_matches(bp, ctx))
        && super::visible_settings_dropdown(bp).is_none()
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
        && super::visible_settings_dropdown(bp).is_none() && ui.is_enabled();
    let frame=ctx.cumulative_frame_nr();
    if valid {
        let owner = notifications::keyboard_read_owner(draft.scope.visit, f);
        // The live checklist itself, rather than a covered background row,
        // owns this read. Keep the draft, retire input even on an equal read.
        let _ = notifications::recover_keyboard_read(&mut bp.settings, ctx, owner, true, OskPreferences::load_for_settings);
        let current=published_prefs(bp,ctx);
        if ctx.current_pass_index() == 0 && !ctx.will_discard() {
            draft.refresh_snapshot(frame,current);
            if draft.presentation.is_none() && current.is_some() {
                // A publication can arrive between Open and first paint.
                // Recompute from that coherent snapshot, never from the
                // draft's unsaved checkbox or order changes. After paint,
                // controller/pointer focus belongs to the user.
                let language=i18n::language();
                let actual=&draft.values.before;
                let recent=bp.osk.recent_settings_layout(actual,language);
                draft.opening_effective=actual.settings_current_layout(language,recent);
            }
            if notifications::keyboard_review_frame(ctx) == Some(frame) {
                draft.retire_input(frame);
            }
        }
        // A fresh, coherent, explicitly confirmed frame is the only save path.
        // The draft stays out of the modal slot during the synchronous CAS;
        // a failure returns that same draft, not a new sheet or a queued write.
        // Bind the modal to the confirmed Settings value on every platform,
        // independently of the surrounding page or color pass being painted.
        let text_pct = bp.settings.ensure_accessibility_loaded().ui_text_scale_pct;
        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ctx, text_pct);
        // The same live page paint that registers the opener owns its scale.
        // ROOT's Frame scale is only a fallback without a same-pass witness.
        let scale = display::recorded_settings_page_scale(ctx).unwrap_or(f.s);
        let close=draw_draft(&mut draft,ui,super::settings_picker_body(screen,f.view),scale,input);
        if !close || published_prefs(bp,ctx).is_none() {
            bp.settings.listed_dropdown.keyboard_layout=Some(draft);
            return;
        }
        match draft.finish_back(frame,&mut bp.settings.osk_prefs,OskPreferences::save_layout_set_confirmed) {
            disposition @ (SaveDisposition::Keep | SaveDisposition::ReadConflict) => {
                if disposition == SaveDisposition::ReadConflict {
                    notifications::request_keyboard_read(&mut bp.settings, ctx, owner);
                }
                bp.settings.listed_dropdown.keyboard_layout=Some(draft);
                ctx.request_repaint();
                return;
            }
            SaveDisposition::Saved => notifications::publish_osk_prefs(ctx,&bp.settings.osk_prefs),
            SaveDisposition::Close => (),
        }
        return_to_root(bp,draft.root_scroll);
    }
    // Wrong owner/epoch/visit/focus retires without ever entering persistence.
    bp.settings.listed_dropdown.context=None;
    bp.settings.listed_dropdown.closed_frame=Some(frame);
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;

    #[test]
    fn m52t_legacy_english_current_is_opening_focus_without_saving_a_selection() {
        use OskInputLanguage::*;
        use i18n::Lang::{English,SimplifiedChinese};
        let mut actual=OskPreferences { enabled_languages:vec![EnUsQwerty,EnUsDvorak,EnUsColemak],
            current_layout:None,..Default::default() };
        let before=actual.clone();
        let mut values=LayoutValues::new(actual.clone());
        let root=egui::Id::unique("m52t-layout-draft");
        let initial=|values:&LayoutValues,lang,recent|values.opening_item(
            values.before.settings_current_layout(lang,recent))
            .or_else(||values.items().first().copied()).unwrap().id(root);
        assert_eq!(initial(&values,English,None),Item::Check(EnUsQwerty).id(root));
        assert_eq!(initial(&values,English,Some(EnUsColemak)),Item::Check(EnUsColemak).id(root));
        assert_ne!(Item::Check(EnUsDvorak).id(root),Item::Check(EnUsColemak).id(root));
        assert_ne!(EnUsDvorak.bcp47(),EnUsColemak.bcp47());

        // Add Pinyin and undo before "Done": no explicit active layout, no
        // changed persisted/preview snapshot and no later reopen pollution.
        assert!(values.choose(Item::Check(ZhCnPinyin)));
        assert!(values.next.enabled_languages.contains(&ZhCnPinyin));
        assert_eq!(actual,before);
        assert_eq!(actual.selected_layout_for_field(true),None);
        assert!(values.choose(Item::Check(ZhCnPinyin)));
        assert_eq!(values.next,before);
        assert!(!values.commit(&mut actual,|_,_|panic!("exact undo must not write")).unwrap());
        let reopened=LayoutValues::new(actual.clone());
        assert_eq!(initial(&reopened,English,None),Item::Check(EnUsQwerty).id(root));

        // An actual selected alternative is different from UI language and
        // any stale ordinary/preview observation. The committed codec and
        // selected-layout-for-field (used by private preview) agree.
        assert!(actual.select_layout(EnUsColemak));
        let selected=OskPreferences::try_from_json(&actual.to_json().unwrap()).unwrap();
        let reopened=LayoutValues::new(selected.clone());
        assert_eq!(initial(&reopened,English,Some(EnUsDvorak)),Item::Check(EnUsColemak).id(root));
        assert_eq!(selected.selected_layout_for_field(true),Some(EnUsColemak));
        assert_eq!(selected.current_layout,Some(EnUsColemak));

        // A recent item not in the publication cannot acquire the opening.
        let changed=OskPreferences {enabled_languages:vec![ZhCnPinyin,EnUsQwerty],
            current_layout:None,..Default::default()};
        let mut values=LayoutValues::new(selected);
        assert!(values.refresh(&changed));
        assert_eq!(initial(&values,English,Some(EnUsColemak)),Item::Check(EnUsQwerty).id(root));
        assert_eq!(initial(&values,SimplifiedChinese,None),Item::Check(ZhCnPinyin).id(root));
        assert_eq!(values.next,changed);
    }

    #[test]
    fn m52t_localized_layout_labels_never_own_picker_identity() {
        let root=egui::Id::unique("m52t-localized-layouts");
        for locale in [i18n::Lang::English,i18n::Lang::SimplifiedChinese,i18n::Lang::French,
            i18n::Lang::Spanish,i18n::Lang::Russian] {
            let rows=OskInputLanguage::ALL.map(|layout|(layout,layout.display_name(locale)));
            let mut equal_labels=0;
            for (i,(layout,name)) in rows.iter().enumerate() {
                assert!(!name.is_empty());
                for (other,other_name) in &rows[i+1..] {
                    if name==other_name {equal_labels+=1;}
                    assert_ne!(layout.bcp47(),other.bcp47());
                    assert_ne!(Item::Check(*layout).id(root),Item::Check(*other).id(root));
                    assert_ne!(Item::Earlier(*layout).id(root),Item::Earlier(*other).id(root));
                }
                assert_ne!(Item::Check(*layout).id(root),Item::Earlier(*layout).id(root));
            }
            eprintln!("locale={locale:?}, repeated actual display-name pairs={equal_labels}");
        }
    }

    #[test]
    fn m52t_native_picker_first_effective_focus_reveal_then_undo_keeps_current() {
        use OskInputLanguage::*;
        crate::builtin::with_language(i18n::Lang::English,|| {
            let ctx=egui::Context::default();
            ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures=FrameTextures::default();
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.,360.));
            let mut bp=BigPicture::default();
            bp.open_settings_at(KEYBOARD,0.);
            let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
            let before=OskPreferences{enabled_languages:vec![EnUsQwerty,EnUsColemak,EnUsDvorak],
                current_layout:None,..Default::default()};
            let mut actual=before.clone();
            let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr());
            draft.opening_effective=before.settings_current_layout(i18n::Lang::English,Some(EnUsColemak));
            let root=opener().with(("keyboard-checklist",draft.opened));
            let mut time=0.;
            let mut paint=|draft:&mut LayoutDraft,presses:&[(Press,bool)],events:Vec<egui::Event>|{
                time+=1./120.;
                let mut back=false;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),
                    events,..Default::default()},|ui|{
                    let input=capture(draft,&ctx,presses);
                    back=draw_draft(draft,ui,screen,1.5,&input);
                });
                textures.finish(&mut out);back
            };
            // Focus the genuinely effective Colemak row, even out of the
            // initial catalogue viewport; the opening A is never replayed.
            assert!(!paint(&mut draft,&[(Press::A,false)],vec![]));
            assert_eq!(draft.focus.current,Some(Item::Check(EnUsColemak).id(root)));
            assert!(draft.offset>0.);
            assert_eq!(draft.values.next,before);
            assert!(!paint(&mut draft,&[],vec![]));
            let row=draft.visible_rows.iter().find(|(item,_)|*item==Item::Check(EnUsColemak)).unwrap().1;
            let edge=|pos,pressed|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
            // Finger starts on the alternative, moves more than a page,
            // then releases at the old point after the viewport changed.
            assert!(!paint(&mut draft,&[],edge(row.center(),true)));
            assert!(!paint(&mut draft,&[],edge(row.center()+vec2(0.,180.),false)));
            assert_eq!(draft.values.next,before);
            // Navigate back across the checklist on fresh controller
            // edges, then add and undo Pinyin through the real painted row.
            let zh=Item::Check(ZhCnPinyin).id(root);
            assert!(!paint(&mut draft,&[],vec![]));
            for _ in 0..OskInputLanguage::ALL.len()+before.enabled_languages.len() {
                if draft.focus.current==Some(zh){break;}
                assert!(!paint(&mut draft,&[(Press::Move(Dir::Up),false)],vec![]));
                assert!(!paint(&mut draft,&[],vec![]));
            }
            assert_eq!(draft.focus.current,Some(zh));
            assert!(!paint(&mut draft,&[(Press::A,false)],vec![]));
            assert!(draft.values.next.enabled_languages.contains(&ZhCnPinyin));
            assert!(!paint(&mut draft,&[],vec![]));
            assert!(!paint(&mut draft,&[],vec![]));
            assert!(!paint(&mut draft,&[(Press::A,false)],vec![]));
            assert_eq!(draft.values.next,before);
            assert!(!paint(&mut draft,&[],vec![]));
            assert!(!paint(&mut draft,&[],vec![]));
            assert!(paint(&mut draft,&[(Press::B,false)],vec![]));
            assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut actual,|_,_|panic!("no save")),
                SaveDisposition::Close);
            assert_eq!(actual,before);
            let mut reopened=LayoutDraft::new(scope,actual.clone(),ctx.cumulative_frame_nr());
            reopened.opening_effective=actual.settings_current_layout(i18n::Lang::English,Some(EnUsDvorak));
            assert!(!paint(&mut reopened,&[],vec![]));
            assert_eq!(reopened.focus.current,Some(Item::Check(EnUsDvorak)
                .id(opener().with(("keyboard-checklist",reopened.opened)))));
            assert_eq!(reopened.values.next,actual);
        });
    }

    #[test]
    fn m52w_layout_parent_reflow_retires_drag_and_reopen_honors_explicit_current() {
        use OskInputLanguage::*;
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640., 360.));
            let mut bp = BigPicture::default();
            bp.open_settings_at(KEYBOARD, 0.);
            let scope = Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
            let before = OskPreferences { enabled_languages: vec![EnUsQwerty, EnUsDvorak, EnUsColemak],
                current_layout: None, ..Default::default() };
            let mut actual = before.clone();
            let mut draft = LayoutDraft::new(scope, before.clone(), ctx.cumulative_frame_nr());
            draft.opening_effective = before.settings_current_layout(i18n::Lang::English, Some(EnUsColemak));
            let root = opener().with(("keyboard-checklist", draft.opened));
            let mut time = 0.;
            let mut paint = |draft: &mut LayoutDraft, scale: f32, text_pct: u8,
                presses: &[(Press, bool)], events: Vec<egui::Event>| {
                time += 1./120.;
                let mut raw = egui::RawInput { focused:true, screen_rect:Some(screen), time:Some(time),
                    events, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                publish_native_text_scale(&ctx, text_pct);
                let mut close = false;
                let mut out = ctx.run_ui(raw, |ui| {
                    let input = capture(draft, &ctx, presses);
                    close = draw_draft(draft, ui, screen, scale, &input);
                });
                textures.finish(&mut out);
                close
            };
            let point = |draft: &LayoutDraft, item| draft.visible_rows.iter()
                .find(|(row, rect)| *row == item && screen.contains_rect(*rect))
                .expect("actual complete visible row").1.center();
            let edge = |pos, pressed| vec![egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {pos, button:egui::PointerButton::Primary, pressed,
                    modifiers:egui::Modifiers::NONE}];
            assert!(!paint(&mut draft,1.42,100,&[(Press::A,false)],vec![]));
            assert_eq!(draft.focus.current,Some(Item::Check(EnUsColemak).id(root)));
            assert!(draft.offset > 0.);
            assert_eq!(draft.values.next,before);
            assert!(!paint(&mut draft,1.42,100,&[],vec![]));
            let old = point(&draft,Item::Check(EnUsColemak));
            let offset = draft.offset;
            // A real multi-frame touch drag crosses several rows, not a same-frame tap.
            assert!(!paint(&mut draft,1.42,100,&[],edge(old,true)));
            assert!(!paint(&mut draft,1.42,100,&[],vec![egui::Event::PointerMoved(old+vec2(0.,120.))]));
            assert!(draft.offset<offset);
            assert_eq!(draft.values.next,before);
            // Changed DPR and text scale while held invalidate the old physical release and B.
            assert!(!paint(&mut draft,1.5,150,&[(Press::B,false)],edge(old+vec2(0.,120.),false)));
            assert_eq!(draft.values.next,before);
            assert!(!paint(&mut draft,1.5,150,&[],vec![]));
            assert!(draft.visible_rows.iter().any(|(row,rect)| Some(row.id(root))==draft.focus.current
                && screen.contains_rect(*rect)));
            assert!(paint(&mut draft,1.5,150,&[(Press::B,false)],vec![]));
            assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut actual,|_,_|panic!("unchanged draft cannot save")),
                SaveDisposition::Close);
            assert_eq!(actual,before);
            // Without a recent witness the legacy English default is QWERTY,
            // not the first catalog item (disabled Pinyin).
            let mut defaulted = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
            defaulted.opening_effective = actual.settings_current_layout(i18n::Lang::English, None);
            let default_root = opener().with(("keyboard-checklist",defaulted.opened));
            assert!(!paint(&mut defaulted,1.5,150,&[(Press::A,false)],vec![]));
            assert_eq!(defaulted.focus.current,Some(Item::Check(EnUsQwerty).id(default_root)));
            point(&defaulted,Item::Check(EnUsQwerty));
            assert_eq!(defaulted.values.next,before);
            assert!(!paint(&mut defaulted,1.5,150,&[],vec![]));
            assert!(paint(&mut defaulted,1.5,150,&[(Press::B,false)],vec![]));
            assert_eq!(defaulted.finish_back(ctx.cumulative_frame_nr(),&mut actual,|_,_|panic!("default focus cannot save")),
                SaveDisposition::Close);
            assert_eq!(actual,before);
            // Now an explicit selected layout outvotes a stale recent alternative.
            assert!(actual.select_layout(EnUsDvorak));
            let explicit = actual.clone();
            let mut reopened = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
            reopened.opening_effective = actual.settings_current_layout(i18n::Lang::English, Some(EnUsColemak));
            let root = opener().with(("keyboard-checklist",reopened.opened));
            assert!(!paint(&mut reopened,1.5,150,&[(Press::A,false)],vec![]));
            assert_eq!(reopened.focus.current,Some(Item::Check(EnUsDvorak).id(root)));
            point(&reopened,Item::Check(EnUsDvorak));
            assert_eq!(reopened.values.next,explicit);
            assert_eq!(reopened.values.next.current_layout,Some(EnUsDvorak));
        });
    }

    #[test]
    fn m43a_current_keyboard_layout_reopens_on_its_real_bottom_row_without_replaying_input() {
        use OskInputLanguage::*;
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;

        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                for scale in [1.42, 1.5] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                    ui::install_fonts(&ctx);
                    publish_native_text_scale(&ctx, 150);
                    let mut textures = FrameTextures::default();
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640., 360.));
                    let mut bp = BigPicture::default();
                    bp.open_settings_at(KEYBOARD, 0.0);
                    let scope = Scope {
                        visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
                        owner: 42,
                        epoch: 1,
                    };
                    let mut actual = OskPreferences {
                        enabled_languages: vec![ElGr],
                        current_layout: Some(ElGr),
                        ..Default::default()
                    };
                    let mut draft = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
                    draft.root_scroll = (27., 53.);
                    let root = opener().with(("keyboard-checklist", draft.opened));
                    let current = Item::Check(ElGr);
                    let mut time = 0.0;
                    let mut paint = |draft: &mut LayoutDraft, actual: &OskPreferences,
                        presses: &[(Press, bool)], events: Vec<egui::Event>| {
                        time += 1.0 / 120.0;
                        let mut close = false;
                        let mut raw = egui::RawInput {
                            focused: true, screen_rect: Some(screen), time: Some(time), events,
                            ..Default::default()
                        };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT)
                            .unwrap().native_pixels_per_point = Some(scale);
                        let mut out = ctx.run_ui(raw, |ui| {
                            let input = capture(draft, &ctx, presses);
                            draft.refresh_snapshot(ctx.cumulative_frame_nr(), Some(actual));
                            close = draw_draft(draft, ui, screen, scale, &input);
                        });
                        textures.finish(&mut out);
                        close
                    };
                    let center = |draft: &LayoutDraft, item| draft.visible_rows.iter()
                        .find(|(row, rect)| *row == item && screen.contains_rect(*rect))
                        .expect("the actual focused row is completely painted").1.center();
                    let pointer = |pos, pressed| vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos, button: egui::PointerButton::Primary, pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ];

                    // The opener's confirm cannot toggle the first real row.
                    assert!(!paint(&mut draft, &actual, &[(Press::A, false)], vec![]));
                    assert_eq!(draft.focus.current, Some(current.id(root)));
                    assert!(draft.offset > 0.0);
                    assert!(!paint(&mut draft, &actual, &[(Press::A, true)], vec![]));
                    assert!(!paint(&mut draft, &actual, &[(Press::A, false)], vec![]));
                    assert_eq!(draft.values.next, actual, "cannot remove the last enabled layout");

                    // Scroll away with a real contact. Controller navigation
                    // must find the same language again via the real row order.
                    let old_center = center(&draft, current);
                    let old_offset = draft.offset;
                    assert!(!paint(&mut draft, &actual, &[], pointer(old_center, true)));
                    assert!(!paint(&mut draft, &actual, &[], pointer(old_center + vec2(0., 100.), false)));
                    assert!(draft.offset < old_offset);
                    assert_eq!(draft.values.next, actual);
                    for _ in 0..OskInputLanguage::ALL.len() {
                        if draft.focus.current == Some(current.id(root)) { break; }
                        assert!(!paint(&mut draft, &actual, &[(Press::Move(Dir::Down), false)], vec![]));
                        assert!(!paint(&mut draft, &actual, &[], vec![]));
                    }
                    assert_eq!(draft.focus.current, Some(current.id(root)));
                    let old_center = center(&draft, current);
                    assert!(!paint(&mut draft, &actual, &[], pointer(old_center, true)));

                    // An authoritative membership/order refresh changes the
                    // bottom section while a contact is held. Neither that
                    // release nor simultaneous Done can edit or save.
                    actual.enabled_languages = vec![SvSeQwerty, ElGr, RuRu];
                    assert!(!paint(&mut draft, &actual, &[(Press::B, false)], pointer(old_center, false)));
                    assert_eq!(draft.values.next, actual);
                    assert_eq!(draft.focus.current, Some(current.id(root)));
                    center(&draft, current);
                    assert!(!paint(&mut draft, &actual, &[], vec![]));
                    assert!(paint(&mut draft, &actual, &[(Press::B, false)], vec![]));
                    assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(), &mut actual, |_, _| {
                        panic!("unchanged keyboard list must never call the preference writer")
                    }), SaveDisposition::Close);
                    return_to_root(&mut bp, draft.root_scroll);
                    assert_eq!(bp.focus.current, Some(opener()));
                    assert_eq!(bp.settings.last_focus, Some(opener()));
                    let scroll = bp.scroller("rows");
                    assert_eq!((scroll.pos, scroll.target), (27., 53.));

                    let mut reopened = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
                    let reopened_root = opener().with(("keyboard-checklist", reopened.opened));
                    assert_ne!(root, reopened_root);
                    assert!(!paint(&mut reopened, &actual, &[(Press::A, false)], pointer(old_center, false)));
                    assert!(!paint(&mut reopened, &actual, &[(Press::A, true)], vec![]));
                    assert_eq!(reopened.values.next, actual);
                    assert_eq!(reopened.focus.current, Some(current.id(reopened_root)));
                    center(&reopened, current);

                    // A fresh, fully painted neighboring row accepts one
                    // genuine seat-local pointer activation, as before.
                    let next = Item::Check(UkUa);
                    assert!(!paint(&mut reopened, &actual, &[(Press::Move(Dir::Up), false)], vec![]));
                    assert!(!paint(&mut reopened, &actual, &[], vec![]));
                    assert_eq!(reopened.focus.current, Some(next.id(reopened_root)));
                    let next_center = center(&reopened, next);
                    assert!(!paint(&mut reopened, &actual, &[], pointer(next_center, true)));
                    assert!(!paint(&mut reopened, &actual, &[], pointer(next_center, false)));
                    assert_eq!(reopened.values.next.enabled_languages, [SvSeQwerty, ElGr, RuRu, UkUa]);
                    assert_eq!(reopened.values.next.current_layout, Some(ElGr));
                    assert_eq!(actual.enabled_languages, [SvSeQwerty, ElGr, RuRu]);
                }
            });
        }
    }

    #[test]
    fn w53_keyboard_layout_picker_uses_live_settings_body_and_returns_focus() {
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
        for language in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language,|| {
                for size in [vec2(1353.5,761.5),vec2(640.,360.)] {
                    for pct in [100,150] {
                        let screen=Rect::from_min_size(egui::Pos2::ZERO,size);
                        let body=Rect::from_min_max(pos2(0.,40.),pos2(size.x,size.y-42.));
                        let ctx=egui::Context::default();
                        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
                        ui::install_fonts(&ctx);
                        publish_native_text_scale(&ctx,pct);
                        let mut textures=FrameTextures::default();
                        let mut bp=BigPicture::default();
                        bp.open_settings_at(KEYBOARD,0.);
                        let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),
                            owner:42,epoch:1};
                        let mut actual=OskPreferences::default();
                        let mut draft=LayoutDraft::new(scope,actual.clone(),ctx.cumulative_frame_nr());
                        draft.root_scroll=(27.,53.);
                        let mut back=false;
                        for frame in 0..4 {
                            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                                time:Some(f64::from(frame)*0.25),..Default::default()},|ui| {
                                draft.refresh_snapshot(ctx.cumulative_frame_nr(),Some(&actual));
                                let presses=if frame==3 {vec![(Press::B,false)]} else {vec![]};
                                let input=capture(&mut draft,&ctx,&presses);
                                back=draw_draft(&mut draft,ui,super::super::settings_picker_body(screen,body),1.,&input);
                            });
                            textures.finish(&mut out);
                            if frame==2 {
                                let card=out.shapes.iter().filter_map(|shape| {
                                    let egui::Shape::Rect(r)=&shape.shape else {return None;};
                                    (r.fill==Color32::from_rgb(35,38,46)).then_some(r.rect)
                                }).max_by(|a,b|(a.width()*a.height()).total_cmp(&(b.width()*b.height()))).expect("painted checklist card");
                                assert!(body.contains_rect(card));
                                assert!(!draft.visible_rows.is_empty());
                                for (_,hot) in &draft.visible_rows {assert!(body.contains_rect(*hot));}
                                for shape in &out.shapes {
                                    if let egui::Shape::Text(text)=&shape.shape {
                                        let ink=Rect::from_min_size(text.pos,text.galley.size()).intersect(shape.clip_rect);
                                        if ink.is_positive(){assert!(body.contains_rect(ink));}
                                    }
                                }
                            }
                        }
                        assert!(back,"fresh Back closes the actual untouched checklist");
                        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut actual,|_,_| panic!("unchanged checklist cannot save")),SaveDisposition::Close);
                        return_to_root(&mut bp,draft.root_scroll);
                        assert_eq!(bp.focus.current,Some(opener()));
                        assert_eq!(bp.settings.last_focus,Some(opener()));
                        assert_eq!(bp.scroller("rows").target,53.);
                    }
                }
            });
        }
    }
    #[test]
    fn m29d_failed_checklist_retains_draft_focus_scroll_and_retries_only_fresh_back() {
        use OskInputLanguage::*;
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.,360.));
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        let mut actual=OskPreferences::default();
        let before=actual.clone();
        let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
        let mut draft=LayoutDraft::new(scope,actual.clone(),ctx.cumulative_frame_nr());
        let root=opener().with(("keyboard-checklist",draft.opened));
        draft.root_scroll=(27.,53.);
        assert!(draft.values.choose(Item::Check(RuRu)));
        let edited=draft.values.next.clone();
        let mut now=0.;
        let mut paint=|draft:&mut LayoutDraft, actual:&OskPreferences, scale:f32, presses:&[(Press,bool)]| {
            now+=1./120.;
            let mut close=false;
            let mut output=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(now),
                ..Default::default()},|ui| {
                let input=capture(draft,&ctx,presses);
                draft.refresh_snapshot(ctx.cumulative_frame_nr(),Some(actual));
                close=draw_draft(draft,ui,screen,scale,&input);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            close
        };
        assert!(!paint(&mut draft,&actual,1.5,&[]));
        assert!(!paint(&mut draft,&actual,1.5,&[]));
        for _ in OskInputLanguage::ALL.into_iter().skip(1) {
            assert!(!paint(&mut draft,&actual,1.5,&[(Press::Move(Dir::Down),false)]));
            assert!(!paint(&mut draft,&actual,1.5,&[]));
        }
        let last=Item::Check(ElGr).id(root);
        assert_eq!(draft.focus.current,Some(last));
        let offset=draft.offset;
        assert!(offset>0.);
        assert!(!paint(&mut draft,&actual,1.5,&[(Press::B,false),(Press::Move(Dir::Up),false)]));
        assert!(paint(&mut draft,&actual,1.5,&[(Press::B,false)]));
        let mut calls=0;
        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut actual,|old,next| {
            calls+=1;
            assert_eq!(old,&before);
            assert_eq!(next,&edited);
            Err(std::io::ErrorKind::PermissionDenied.into())
        }),SaveDisposition::Keep);
        assert_eq!(actual,before);
        assert_eq!(draft.values.next,edited);
        assert_eq!(draft.save_notice,Some(SaveNotice::Rejected));
        assert_eq!(draft.focus.current,Some(last));
        assert_eq!(draft.offset,offset);
        assert_eq!(draft.root_scroll,(27.,53.));

        assert!(!paint(&mut draft,&actual,1.5,&[(Press::B,true)]));
        assert!(!paint(&mut draft,&actual,1.42,&[(Press::B,false)])); // resized geometry can't save
        assert_eq!(draft.focus.current,Some(last));
        assert!(draft.offset>0.);
        assert!(draft.visible_rows.iter().any(|(item,rect)|item.id(root)==last && screen.contains_rect(*rect)));
        assert!(paint(&mut draft,&actual,1.42,&[(Press::B,false)]));
        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut actual,|old,next|{
            calls+=1;
            assert_eq!(old,&before);
            assert_eq!(next,&edited);
            Ok(())
        }),SaveDisposition::Saved);
        assert_eq!(calls,2);
        assert_eq!(actual,edited);
        return_to_root(&mut bp,draft.root_scroll);
        assert_eq!(bp.focus.current,Some(opener()));
        let scroll=bp.scroller("rows");
        assert_eq!((scroll.pos,scroll.target),(27.,53.));
    }

    #[test]
    fn m29d_rejected_checklist_rebases_publication_without_replaying_back() {
        use OskInputLanguage::*;
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        let mut actual=OskPreferences::default();
        let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
        let mut draft=LayoutDraft::new(scope,actual.clone(),0);
        assert!(draft.values.choose(Item::Check(RuRu)));
        assert_eq!(draft.finish_back(2,&mut actual,|_,_|Err(std::io::ErrorKind::WouldBlock.into())),
            SaveDisposition::ReadConflict);
        draft.painted=Some(2);
        draft.request_back(3);
        actual.enabled_languages.insert(0,FrFrAzerty);
        actual.current_layout=Some(FrFrAzerty);
        actual.scale_pct=125;
        draft.refresh_snapshot(3,Some(&actual));
        assert_eq!(draft.save_notice,Some(SaveNotice::Review));
        assert!(!safe_back(&mut draft,3,true));
        assert_eq!(draft.values.before,actual);
        assert_eq!(draft.values.next.enabled_languages.first(),Some(&FrFrAzerty));
        assert!(draft.values.next.enabled_languages.contains(&RuRu));
        assert_eq!(draft.values.next.current_layout,Some(FrFrAzerty));
        assert_eq!(draft.values.next.scale_pct,125);
        assert!(draft.visit_matches(&bp,&ctx));
        bp.open_settings_at(KEYBOARD,1.);
        assert!(!draft.visit_matches(&bp,&ctx));
    }

    #[test]
    fn w52_layout_checklist_one_save_after_multiple_edits_and_last_guard() {
        use OskInputLanguage::*;
        let mut actual=OskPreferences{enabled_languages:vec![RuRu,EnUsQwerty],current_layout:Some(EnUsQwerty),..Default::default()};
        let before=actual.clone();
        let mut d=LayoutValues::new(before.clone());
        assert!(d.choose(Item::Check(ZhCnPinyin)));
        assert!(d.choose(Item::Check(EnUsQwerty)));
        assert!(d.choose(Item::Check(ZhCnPinyin)));
        assert!(!d.choose(Item::Check(RuRu)));
        assert!(d.choose(Item::Check(EnUsQwerty)));
        // Rechecking restores Qwerty behind Russian, giving it a real predecessor.
        assert_eq!(d.next.enabled_languages, [RuRu,EnUsQwerty]);
        assert!(!d.choose(Item::Earlier(RuRu)));
        assert!(d.choose(Item::Earlier(EnUsQwerty)));
        assert_eq!(actual,before);
        let mut saves=0;
        assert!(d.commit(&mut actual,|old,next|{assert_eq!(old,&before);saves+=1;assert_eq!(next.enabled_languages,vec![EnUsQwerty,RuRu]);Ok(())}).unwrap());
        assert_eq!(saves,1);
        assert_eq!(actual.enabled_languages, [EnUsQwerty,RuRu]);
        assert_eq!(actual.current_layout,Some(EnUsQwerty));
    }
    #[test]
    fn w52_layout_checklist_real_multiframe_controller_pointer_and_back_at_scales() {
        use OskInputLanguage::*;
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1100.0,740.0));
        for scale in [1.0,1.25,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut textures = FrameTextures::default();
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
                textures.finish(&mut out);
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
            let mut textures = FrameTextures::default();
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
                textures.finish(&mut out);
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
            let mut textures = FrameTextures::default();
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
                textures.finish(&mut out);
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
        let mut textures = FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(250.0,140.0));
        let s=option_sheet::checklist_fit_scale(screen,1.5);
        assert!(s<1.5 && s>0.0);
        // The short view reserves both real bands, including one full row.
        let room=screen.height()*0.90;
        assert!(room>=96.0*s);
        let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui|{
            let text="Déplacer le clavier norvégien (QWERTY) plus tôt dans la liste".to_owned();
            let g=option_sheet::fitted_label(ui.painter(),&text,FontId::proportional(21.0*s),
                Color32::WHITE,130.0,45.0);
            assert_eq!(g.job.text,text);
            assert!(g.size().y<=45.5);
            assert!(g.size().x<=130.5);
        });
        textures.finish(&mut out);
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
    fn w53_layout_order_rebase_keeps_concurrent_untouched_order_and_retires_missing_anchors() {
        use OskInputLanguage::*;
        let before=OskPreferences{enabled_languages:vec![EnUsQwerty,RuRu,FrFrAzerty],
            current_layout:Some(EnUsQwerty),..Default::default()};
        let mut values=LayoutValues::new(before.clone());
        for lang in [FrFrAzerty,FrFrAzerty,RuRu,RuRu] {
            assert!(values.choose(Item::Earlier(lang)));
        }
        assert_eq!(values.next.enabled_languages,[RuRu,FrFrAzerty,EnUsQwerty]);

        let mut actual=before;
        actual.current_layout=Some(FrFrAzerty);
        assert!(values.refresh(&actual));
        assert_eq!(values.next.enabled_languages,[RuRu,FrFrAzerty,EnUsQwerty]);
        assert_eq!(values.next.current_layout,Some(FrFrAzerty));

        // Fr/Ru ended in their original relative order; a concurrent
        // publication reversing them is not overwritten by the draft.
        actual.enabled_languages=vec![EnUsQwerty,FrFrAzerty,ElGr,RuRu];
        assert!(values.refresh(&actual));
        assert_eq!(values.next.enabled_languages,[FrFrAzerty,RuRu,EnUsQwerty,ElGr]);
        // Once the crossed anchor is removed, neither refresh nor a later
        // re-add may resurrect that retired move.
        actual.enabled_languages=vec![ElGr,FrFrAzerty,RuRu];
        assert!(values.refresh(&actual));
        assert_eq!(values.next.enabled_languages,actual.enabled_languages);
        actual.enabled_languages.insert(0,EnUsQwerty);
        assert!(values.refresh(&actual));
        assert_eq!(values.next,actual);
        assert!(!values.commit(&mut actual,|_,_|panic!("no edits left to save")).unwrap());
    }

    #[test]
    fn m43n_layout_check_undo_preserves_order_current_and_explicit_moves() {
        use OskInputLanguage::*;
        let mut actual = OskPreferences {
            enabled_languages: vec![EnUsQwerty, RuRu, FrFrAzerty],
            current_layout: Some(RuRu),
            ..Default::default()
        };
        let before = actual.clone();
        let mut values = LayoutValues::new(before.clone());
        assert!(values.choose(Item::Check(RuRu)));
        assert_eq!(values.next.enabled_languages, [EnUsQwerty, FrFrAzerty]);
        assert_eq!(values.next.current_layout, Some(EnUsQwerty));
        assert!(values.choose(Item::Check(RuRu)));
        assert_eq!(values.next, before, "rechecking must not silently reorder");
        assert!(!values.commit(&mut actual, |_, _| panic!("undo must not save")).unwrap());

        assert!(values.choose(Item::Earlier(FrFrAzerty)));
        actual.enabled_languages.insert(0, ElGr);
        actual.current_layout = Some(FrFrAzerty);
        assert!(values.refresh(&actual));
        assert!(values.choose(Item::Check(RuRu)));
        assert!(values.choose(Item::Check(RuRu)));
        let expected = [ElGr, EnUsQwerty, FrFrAzerty, RuRu];
        assert_eq!(values.next.enabled_languages, expected);
        assert_eq!(values.next.current_layout, Some(FrFrAzerty));
        assert!(values.commit(&mut actual, |old, next| {
            assert_eq!(old.enabled_languages, [ElGr, EnUsQwerty, RuRu, FrFrAzerty]);
            assert_eq!(next.enabled_languages, expected);
            Ok(())
        }).unwrap());

        let mut latest = actual.clone();
        let mut removed = LayoutValues::new(latest.clone());
        assert!(removed.choose(Item::Check(RuRu)));
        latest.enabled_languages = vec![RuRu, ElGr, EnUsQwerty, FrFrAzerty];
        assert!(removed.refresh(&latest));
        assert!(removed.choose(Item::Check(RuRu)));
        assert_eq!(removed.next, latest, "recheck follows newly published rank");

        let mut reopened = LayoutValues::new(actual.clone());
        for lang in [ElGr, EnUsQwerty, RuRu] {
            assert!(reopened.choose(Item::Check(lang)));
        }
        assert!(!reopened.choose(Item::Check(FrFrAzerty)));
        assert_eq!(reopened.next.enabled_languages, [FrFrAzerty]);
        assert_eq!(reopened.next.current_layout, Some(FrFrAzerty));
    }

    #[test]
    fn m43n_keyboard_touch_undo_done_and_reopen_keep_order_and_current() {
        use OskInputLanguage::*;
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100., 740.));
        let mut bp = BigPicture::default();
        bp.open_settings_at(KEYBOARD, 0.);
        let scope = Scope {
            visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
            owner: 42,
            epoch: 1,
        };
        let before = OskPreferences {
            enabled_languages: vec![EnUsQwerty, RuRu, FrFrAzerty],
            current_layout: Some(RuRu),
            ..Default::default()
        };
        let mut actual = before.clone();
        let mut draft = LayoutDraft::new(scope, before.clone(), ctx.cumulative_frame_nr());
        let mut time = 0.;
        let mut pass = |draft: &mut LayoutDraft, presses: &[(Press, bool)], events: Vec<egui::Event>| {
            time += 1. / 120.;
            let mut closed = false;
            let mut raw = egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            let mut out = ctx.run_ui(raw, |ui| {
                let input = capture(draft, &ctx, presses);
                closed = draw_draft(draft, ui, screen, 1.5, &input);
            });
            textures.finish(&mut out);
            closed
        };
        assert!(!pass(&mut draft, &[], vec![]));
        assert!(!pass(&mut draft, &[], vec![]));
        let row = Item::Check(RuRu);
        let root = opener().with(("keyboard-checklist", draft.opened));
        assert_eq!(draft.focus.current, Some(row.id(root)));
        assert!(!pass(&mut draft, &[(Press::A, false)], vec![]));
        assert_eq!(draft.values.next.enabled_languages, [EnUsQwerty, FrFrAzerty]);
        assert_eq!(draft.values.next.current_layout, Some(EnUsQwerty));
        assert!(!pass(&mut draft, &[(Press::A, true)], vec![]));
        assert!(!pass(&mut draft, &[], vec![]));

        let pos = draft.visible_rows.iter().find(|(item, _)| *item == row).unwrap().1.center();
        let touch = |pressed| vec![
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos, force: None,
            },
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
        ];
        assert!(!pass(&mut draft, &[], touch(true)));
        let mut cancelled = touch(false);
        if let egui::Event::Touch { phase, .. } = &mut cancelled[0] {
            *phase = egui::TouchPhase::Cancel;
        }
        assert!(!pass(&mut draft, &[], cancelled));
        assert_eq!(draft.values.next.enabled_languages, [EnUsQwerty, FrFrAzerty]);
        assert!(!pass(&mut draft, &[], vec![]));
        assert!(!pass(&mut draft, &[], touch(true)));
        assert!(!pass(&mut draft, &[], touch(false)));
        assert_eq!(draft.values.next, before);
        assert!(!pass(&mut draft, &[(Press::B, true)], vec![]));
        assert!(!pass(&mut draft, &[], vec![]));
        assert!(pass(&mut draft, &[(Press::B, false)], vec![]));
        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(), &mut actual, |_, _| {
            panic!("closing after a checkbox undo must not write")
        }), SaveDisposition::Close);
        assert_eq!(actual, before);

        // Reopen a new visit-owned checklist with no inherited release or held A.
        let mut reopened = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
        assert!(!pass(&mut reopened, &[(Press::A, true)], touch(false)));
        assert!(!pass(&mut reopened, &[], vec![]));
        let root = opener().with(("keyboard-checklist", reopened.opened));
        assert_eq!(reopened.focus.current, Some(row.id(root)));
        assert_eq!(reopened.values.next, before);
        assert!(!pass(&mut reopened, &[(Press::A, false)], vec![]));
        assert!(!pass(&mut reopened, &[], vec![]));
        assert!(pass(&mut reopened, &[(Press::B, false)], vec![]));
        assert_eq!(reopened.finish_back(ctx.cumulative_frame_nr(), &mut actual, |old, next| {
            assert_eq!(old, &before);
            assert_eq!(next.enabled_languages, [EnUsQwerty, FrFrAzerty]);
            assert_eq!(next.current_layout, Some(EnUsQwerty));
            Ok(())
        }), SaveDisposition::Saved);
        assert_eq!(actual.enabled_languages, [EnUsQwerty, FrFrAzerty]);
        assert_eq!(actual.current_layout, Some(EnUsQwerty));
    }

    #[test]
    fn w53_layout_order_real_four_moves_survive_publication_and_fresh_done() {
        use OskInputLanguage::*;
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1100.,740.));
        let mut bp=BigPicture::default();
        bp.open_settings_at(KEYBOARD,0.);
        bp.settings.osk_prefs_loaded=true;
        let before=OskPreferences{enabled_languages:vec![EnUsQwerty,RuRu,FrFrAzerty],
            current_layout:Some(EnUsQwerty),..Default::default()};
        bp.settings.osk_prefs=before.clone();
        notifications::publish_osk_prefs(&ctx,&before);
        let scope=Scope{visit:osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp,&ctx),owner:42,epoch:1};
        let mut draft=LayoutDraft::new(scope,before.clone(),ctx.cumulative_frame_nr());
        let root=opener().with(("keyboard-checklist",draft.opened));
        let mut time=0.;
        let mut pass=|bp:&BigPicture,draft:&mut LayoutDraft,presses:&[(Press,bool)]| {
            time+=1./120.;
            let mut closed=false;
            let mut raw=egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(time),..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(1.5);
            let mut out=ctx.run_ui(raw,|ui| {
                let input=capture(draft,&ctx,presses);
                draft.refresh_snapshot(ctx.cumulative_frame_nr(),published_prefs(bp,&ctx));
                closed=draw_draft(draft,ui,screen,1.5,&input);
            });
            textures.finish(&mut out);
            closed
        };
        assert!(!pass(&bp,&mut draft,&[]));
        assert!(!pass(&bp,&mut draft,&[]));
        for (lang,expected) in [
            (FrFrAzerty,[EnUsQwerty,FrFrAzerty,RuRu]),
            (FrFrAzerty,[FrFrAzerty,EnUsQwerty,RuRu]),
            (RuRu,[FrFrAzerty,RuRu,EnUsQwerty]),
            (RuRu,[RuRu,FrFrAzerty,EnUsQwerty]),
        ] {
            let goal=Item::Earlier(lang);
            let items=draft.values.items();
            let goal_index=items.iter().position(|item|*item==goal).unwrap();
            let current=items.iter().position(|item|Some(item.id(root))==draft.focus.current).unwrap();
            let dir=if current<goal_index {Dir::Down} else {Dir::Up};
            for _ in 0..current.abs_diff(goal_index) {
                assert!(!pass(&bp,&mut draft,&[(Press::Move(dir),false)]));
                assert!(!pass(&bp,&mut draft,&[]));
            }
            assert_eq!(draft.focus.current,Some(goal.id(root)));
            assert!(draft.visible_rows.iter().any(|(item,rect)|*item==goal && screen.contains_rect(*rect)));
            assert!(!pass(&bp,&mut draft,&[(Press::A,false)]));
            assert_eq!(draft.values.next.enabled_languages,expected);
            assert!(!pass(&bp,&mut draft,&[]));
            assert!(!pass(&bp,&mut draft,&[]));
        }
        let expected=[RuRu,FrFrAzerty,EnUsQwerty];
        assert_eq!(bp.settings.osk_prefs,before);
        bp.settings.osk_prefs.current_layout=Some(FrFrAzerty);
        notifications::publish_osk_prefs(&ctx,&bp.settings.osk_prefs);
        let reviewed=bp.settings.osk_prefs.clone();
        // A B/Done edge captured against the old publication must retire.
        assert!(!pass(&bp,&mut draft,&[(Press::B,false)]));
        assert_eq!(draft.values.next.enabled_languages,expected);
        assert_eq!(draft.values.next.current_layout,Some(FrFrAzerty));
        assert_eq!(bp.settings.osk_prefs,reviewed);
        assert!(!pass(&bp,&mut draft,&[]));
        assert!(pass(&bp,&mut draft,&[(Press::B,false)]));

        // Keep settings I/O isolated. The unchanged Done path receives the
        // exact current CAS witness and the ordered settings codec readback.
        let mut readback=None;
        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(),&mut bp.settings.osk_prefs,|old,next| {
            assert_eq!(old,&reviewed);
            assert!(readback.is_none());
            readback=Some(OskPreferences::try_from_json(&next.to_json().unwrap()).unwrap());
            Ok(())
        }),SaveDisposition::Saved);
        assert_eq!(readback.as_ref(),Some(&bp.settings.osk_prefs));
        assert_eq!(bp.settings.osk_prefs.enabled_languages,expected);
        assert_eq!(bp.settings.osk_prefs.current_layout,Some(FrFrAzerty));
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
        let mut textures = FrameTextures::default();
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
            textures.finish(&mut out);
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


    #[test]
    fn w53_keyboard_checklist_uses_committed_text_scale_without_stale_confirm() {
        use crate::bigpicture::steam_ui::settings_paint::{
            publish_native_text_scale, publish_settings_text_preview,
        };

        for language in [i18n::Lang::SimplifiedChinese, i18n::Lang::Russian] {
            crate::builtin::with_language(language, || {
                for scale in [1.25, 1.5] {
                    for (size, spacious) in [(vec2(1100., 740.), true), (vec2(250., 140.), false)] {
                        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                        let ctx = egui::Context::default();
                        let mut textures = FrameTextures::default();
                        let mut bp = BigPicture::default();
                        bp.open_settings_at(KEYBOARD, 0.);
                        let before = OskPreferences::default();
                        let first = Item::Check(OskInputLanguage::ZhCnPinyin);
                        let scope = Scope {
                            visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
                            owner: 42,
                            epoch: 1,
                        };
                        let mut draft = LayoutDraft::new(scope, before.clone(), ctx.cumulative_frame_nr());
                        draft.save_notice = Some(SaveNotice::Rejected);
                        assert!(draft.values.choose(Item::Check(OskInputLanguage::RuRu)));
                        let edited = draft.values.next.clone();
                        let labels = [
                            t!("Select Available Keyboards").to_owned(),
                            SaveNotice::Rejected.message().to_owned(),
                            first.label(),
                        ];
                        let mut time = 0.;
                        let mut pass = |draft: &mut LayoutDraft, pct, presses: &[(Press, bool)], events| {
                            time += 1. / 120.;
                            publish_native_text_scale(&ctx, pct);
                            let mut back = false;
                            let mut out = ctx.run_ui(egui::RawInput {
                                focused: true, screen_rect: Some(screen), time: Some(time), events,
                                ..Default::default()
                            }, |ui| {
                                // Deliberately conflicting current-pass preview: not a saved value.
                                publish_settings_text_preview(ui.ctx(), Some(if pct == 100 { 150 } else { 100 }));
                                let input = capture(draft, &ctx, presses);
                                back = draw_draft(draft, ui, screen, scale, &input);
                            });
                            let galleys = labels.each_ref().map(|label| out.shapes.iter().find_map(|clipped| {
                                let egui::Shape::Text(shape) = &clipped.shape else { return None; };
                                let galley = &shape.galley;
                                if galley.job.text.as_str() != label.as_str() { return None; }
                                let point_size = galley.job.sections.first()?.format.font_id.size;
                                Some((point_size, Rect::from_min_size(shape.pos, galley.size()), clipped.clip_rect))
                            }));
                            textures.finish(&mut out);
                            (back, galleys)
                        };

                        let (back, regular) = pass(&mut draft, 100, &[], vec![]);
                        assert!(!back);
                        let (back, large) = pass(&mut draft, 150, &[], vec![]);
                        assert!(!back);
                        let regular = regular.map(|text| text.expect("painted title, notice and focused row"));
                        let large = large.map(|text| text.expect("painted title, notice and focused row"));
                        if spacious {
                            for (regular, large) in regular.iter().zip(&large) {
                                assert!(large.0 > regular.0 * 1.35, "actual painted font did not follow T");
                                assert!(large.1.height() > regular.1.height());
                            }
                        }
                        let (_, title, title_clip) = large[0];
                        let (_, notice, notice_clip) = large[1];
                        let (_, label, _) = large[2];
                        let root = opener().with(("keyboard-checklist", draft.opened));
                        let row = draft.visible_rows.iter().find(|(item, _)| *item == first)
                            .expect("full real focus row").1;
                        assert_eq!(draft.focus.current, Some(first.id(root)));
                        assert!(title_clip.contains_rect(title) && notice_clip.contains_rect(notice));
                        assert!(title.bottom() <= notice.top() && notice.bottom() <= row.top());
                        assert!(screen.contains_rect(row) && row.contains_rect(label));
                        assert!(title_clip.right() - row.right() >= 3., "dedicated right gutter");

                        // Retire a Back edge even on a neutral text reflow.
                        assert!(!pass(&mut draft, 100, &[(Press::B, false)], vec![]).0);
                        assert!(!pass(&mut draft, 100, &[], vec![]).0);
                        let pos = draft.visible_rows.iter().find(|(item, _)| *item == first).unwrap().1.center();
                        let touch = |pressed| vec![
                            egui::Event::Touch {
                                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                                pos, force: None,
                            },
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                            },
                        ];
                        assert!(!pass(&mut draft, 100, &[], touch(true)).0);
                        assert!(!pass(&mut draft, 150, &[(Press::B, false)], touch(false)).0);
                        assert_eq!(draft.values.next, edited);
                        assert!(!pass(&mut draft, 150, &[], vec![]).0);

                        let row = draft.visible_rows.iter().find(|(item, _)| *item == first).unwrap().1;
                        let gutter = pos2(row.right() + 0.5, row.center().y);
                        let edge = |pressed| vec![
                            egui::Event::PointerMoved(gutter),
                            egui::Event::PointerButton {
                                pos: gutter, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                            },
                        ];
                        assert!(!pass(&mut draft, 150, &[], edge(true)).0);
                        assert!(!pass(&mut draft, 150, &[], edge(false)).0);
                        assert_eq!(draft.values.next, edited);
                        assert!(pass(&mut draft, 150, &[(Press::B, false)], vec![]).0);

                        let mut actual = before.clone();
                        let mut attempts = 0;
                        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(), &mut actual, |old, next| {
                            attempts += 1;
                            assert_eq!(old, &before);
                            assert_eq!(next, &edited);
                            Err(std::io::ErrorKind::PermissionDenied.into())
                        }), SaveDisposition::Keep);
                        assert_eq!(attempts, 1);
                        assert_eq!(actual, before);
                        assert_eq!(draft.values.next, edited);
                    }
                }
            });
        }
    }

    #[test]
    fn m46a_picker_repairs_unavailable_current_and_retargets_near_named_rows_only_after_reflow() {
        use OskInputLanguage::*;
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;

        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640., 360.));
        let mut bp = BigPicture::default();
        bp.open_settings_at(KEYBOARD, 0.);
        let scope = Scope {
            visit: osk_position_dropdown::KeyboardPrefsVisit::for_root(&bp, &ctx),
            owner: 42,
            epoch: 1,
        };
        let mut actual = OskPreferences {
            enabled_languages: vec![EnUsColemak, EnUsDvorak],
            current_layout: Some(RuRu),
            ..Default::default()
        }.sanitized();
        assert_eq!(actual.current_layout, Some(EnUsColemak));
        let before = actual.clone();
        let target = Item::Check(EnUsColemak);
        let neighbor = Item::Check(EnUsDvorak);
        let mut draft = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
        let first_root = opener().with(("keyboard-checklist", draft.opened));
        assert_ne!(target.id(first_root), neighbor.id(first_root));
        assert_ne!(EnUsDvorak.bcp47(), EnUsColemak.bcp47());
        draft.root_scroll = (22., 46.);
        let mut time = 0.;
        let mut pass = |draft: &mut LayoutDraft, pct, presses: &[(Press, bool)], events| {
            time += 1. / 120.;
            publish_native_text_scale(&ctx, pct);
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), events,
                ..Default::default()
            }, |ui| {
                let input = capture(draft, &ctx, presses);
                closed = draw_draft(draft, ui, screen, 1.5, &input);
            });
            textures.finish(&mut out);
            closed
        };
        let center = |draft: &LayoutDraft, target| {
            draft.visible_rows.iter().find(|(item, rect)| *item == target && screen.contains_rect(*rect))
                .expect("the target is a fully painted row at the end of the checklist").1.center()
        };
        let touch = |pos, pressed| vec![
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos, force: None,
            },
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
        ];

        assert!(!pass(&mut draft, 100, &[(Press::A, false)], vec![]));
        assert_eq!(draft.focus.current, Some(target.id(first_root)));
        assert!(draft.offset > 0.);
        assert_eq!(draft.values.next, before);
        assert!(!pass(&mut draft, 100, &[], vec![]));
        let old_pos = center(&draft, target);
        assert!(!pass(&mut draft, 100, &[], touch(old_pos, true)));
        assert!(!pass(&mut draft, 150, &[(Press::A, false)], touch(old_pos, false)));
        assert!(!pass(&mut draft, 150, &[], vec![]));
        assert_eq!(draft.values.next, before);

        // A newly measured target handles native A, with the neighbor as
        // the only remaining family member. A second tap may not clear it.
        assert_eq!(draft.focus.current, Some(target.id(first_root)));
        assert!(!pass(&mut draft, 150, &[(Press::A, false)], vec![]));
        assert_eq!(draft.values.next.enabled_languages, [EnUsDvorak]);
        assert_eq!(draft.values.next.current_layout, Some(EnUsDvorak));
        assert!(!pass(&mut draft, 150, &[], vec![]));
        assert!(!pass(&mut draft, 150, &[(Press::Move(Dir::Up), false)], vec![]));
        assert!(!pass(&mut draft, 150, &[], vec![]));
        assert_eq!(draft.focus.current, Some(neighbor.id(first_root)));
        let guard_pos = center(&draft, neighbor);
        assert!(!pass(&mut draft, 150, &[], touch(guard_pos, true)));
        assert!(!pass(&mut draft, 150, &[], touch(guard_pos, false)));
        assert_eq!(draft.values.next.enabled_languages, [EnUsDvorak]);
        assert!(!pass(&mut draft, 150, &[(Press::Move(Dir::Down), false)], vec![]));
        assert!(!pass(&mut draft, 150, &[], vec![]));
        assert_eq!(draft.focus.current, Some(target.id(first_root)));
        let target_pos = center(&draft, target);
        assert!(!pass(&mut draft, 150, &[], touch(target_pos, true)));
        assert!(!pass(&mut draft, 150, &[], touch(target_pos, false)));
        assert_eq!(draft.values.next, before, "fresh touch toggles the same row A targeted; order and current undo exactly");
        assert!(!pass(&mut draft, 150, &[], vec![]));
        assert!(pass(&mut draft, 150, &[(Press::B, false)], vec![]));
        assert_eq!(draft.finish_back(ctx.cumulative_frame_nr(), &mut actual, |_, _| {
            panic!("an exact undo followed by Done must not call the writer")
        }), SaveDisposition::Close);
        return_to_root(&mut bp, draft.root_scroll);
        assert_eq!(bp.focus.current, Some(opener()));
        assert_eq!(bp.settings.last_focus, Some(opener()));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (22., 46.));

        let mut reopened = LayoutDraft::new(scope, actual.clone(), ctx.cumulative_frame_nr());
        assert!(!pass(&mut reopened, 150, &[(Press::A, true)], touch(target_pos, false)));
        assert_eq!(reopened.values.next, before);
        assert_eq!(reopened.focus.current, Some(target.id(opener().with(("keyboard-checklist", reopened.opened)))));
    }
}
