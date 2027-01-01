//! Explicit, visit-local wishlist category notification checklist.
//! Private labels are borrowed only from the live backend snapshot for visible paint.
use super::*;
#[path = "wishlist_category_picker/actions.rs"]
mod actions;
use client::{WishlistCategory, WishlistCategoryEdit, WishlistCategoryReadout,
    WishlistCategoryResult, WishlistCategorySnapshot, WishlistCategoryWatch};
use crate::bigpicture::{Press, focus::{Focus, Place}};
use egui::{Color32, FontId, Stroke, StrokeKind};
use tokio::sync::oneshot::{Receiver, error::TryRecvError};

pub(super) const ROW_KEY: &str = "wish-category-notifications";
fn opener() -> Id { Id::unique(("bp-set-row", NOTIFICATIONS, ROW_KEY)) }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    owner: model::SteamId,
    epoch: u64,
    login: u64,
    connection: Option<u64>,
    generation: u64,
    page: u64,
    entered_at: u64,
    viewport: egui::ViewportId,
}

fn root(bp: &BigPicture, ctx: &egui::Context) -> bool {
    listed_dropdown_root(bp) && bp.active && !bp.in_game()
        && bp.settings.section == NOTIFICATIONS && !bp.is_lock_screen_active()
        && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
        && bp.shortcut_picker.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.settings.quick_chat_owned
        && !bp.settings.steam_theme_nav.is_open()
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && crate::bigpicture::handoff::focused(ctx)
}

impl Scope {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        let state = &f.app.state;
        if !root(bp,ctx) || f.app.demo || f.app.exiting || !state.online()
            || state.phase != client::state::Phase::LoggedIn || state.launch_epoch == 0
        { return None; }
        let owner = crate::bigpicture::identity::viewer(state)?;
        let login = f.app.qam_identity_epochs().0;
        let generation = super::security::personal_action_generation();
        if login == 0 || generation == u64::MAX { return None; }
        Some(Self {
            owner, epoch: state.launch_epoch, login,
            connection: state.store_preferences_connection(), generation,
            page: bp.page_focus_epoch, entered_at: bp.page_since.to_bits(),
            viewport: ctx.viewport_id(),
        })
    }
    fn visit_matches(self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        root(bp,ctx) && self.page == bp.page_focus_epoch
            && self.entered_at == bp.page_since.to_bits() && self.viewport == ctx.viewport_id()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Choice { Category(u64), DisableAll, Refresh }

impl Choice {
    fn id(self, root: Id) -> Id { root.with(self) }
    fn edit(self) -> Option<WishlistCategoryEdit> {
        match self {
            Self::Category(id) => Some(WishlistCategoryEdit::Flip(id)),
            Self::DisableAll => Some(WishlistCategoryEdit::DisableAllOptedIn),
            Self::Refresh => None,
        }
    }
}

// No private text enters the input model, ID ordering, QA, or widget metadata.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RowModel { choice: Choice, checked: bool, count: u32 }

fn project_values(rows: impl IntoIterator<Item=(u64,u32,bool)>) -> Option<Vec<RowModel>> {
    let mut items = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for (id,count,checked) in rows {
        if id == 0 || id == u64::MAX || !ids.insert(id) || items.len() == 256 {
            return None;
        }
        items.push(RowModel { choice: Choice::Category(id), checked, count });
    }
    if items.len() >= 10 {
        items.retain(|row| row.count > 0 || row.checked);
    }
    // Stable order within the two actual groups. Never sort by a private name.
    items.sort_by_key(|row| !row.checked);
    if items.iter().any(|row| row.checked) {
        items.insert(0, RowModel { choice: Choice::DisableAll, checked: false, count: 0 });
    }
    Some(items)
}

fn project(rows: &[WishlistCategory]) -> Option<Vec<RowModel>> {
    project_values(rows.iter().map(|row| (row.id(),row.item_count(),row.notification_opt_in())))
}

#[derive(Default)]
struct Surface {
    focus: Focus,
    geometry: SettingsPickerGeometry,
    offset: f32,
    painted: Option<u64>,
    readback: actions::ReadbackMemory,
    // Once a Ready list removes the focused choice, only a fresh intentional
    // navigation or a fresh click can select another row in this visit.
    choice_retired: bool,
    reselection_frame: Option<u64>,
    blocked_contact: Option<u64>,
    mixed_frame: Option<u64>,
    drag: Option<(egui::Pos2,egui::Pos2,bool)>,
    scroll_settle: bool,
    inspect_frame: Option<u64>,
    // Only an exact ID and viewport offset, never a name or galley.
    detail: Option<CategoryDetail>,
    detail_back_press: Option<Rect>,
    #[cfg(test)]
    visible_rows: Vec<(Choice,Rect)>,
}

struct CategoryDetail {
    id: u64,
    version: u64,
    scroll: f32,
}

impl Surface {
    fn retire_contact(&mut self, frame: u64) {
        self.blocked_contact = Some(frame);
        self.detail_back_press = None;
        self.drag = None;
        self.focus.take_press();
        self.focus.retire_drawer_pointer_for_repaint();
    }

    fn observe_reselection(&mut self, frame: u64, presses: &[(Press,bool)]) {
        self.reselection_frame=presses.iter().any(|&(press,repeat)|
            !repeat&&matches!(press,Press::Move(Dir::Up|Dir::Down))).then_some(frame);
    }

    fn continuous(&self, frame: u64) -> bool {
        self.painted.is_some_and(|last| last == frame || last.checked_add(1) == Some(frame))
    }
}

#[derive(Clone, Copy)]
struct EntryGate {
    scope: Scope,
    frame: u64,
    blocked_contact: Option<u64>,
    armed: bool,
}

impl EntryGate {
    fn observe(prior:Option<Self>,scope:Scope,frame:u64,contact:bool)->Self {
        let same=prior.filter(|old|old.scope==scope
            && (old.frame==frame||old.frame.checked_add(1)==Some(frame)));
        let mut blocked=same.and_then(|old|old.blocked_contact);
        if same.is_none() && contact {blocked=Some(frame);}
        if blocked.is_some() {
            if contact {blocked=Some(frame);}
            else if blocked!=Some(frame) {blocked=None;}
        }
        let armed=blocked.is_none() && same.is_some_and(|old|
            old.frame.checked_add(1)==Some(frame)||(old.frame==frame&&old.armed));
        Self{scope,frame,blocked_contact:blocked,armed}
    }
}

struct Recovery {
    opened: u64,
    surface: Surface,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PickerFailure {
    WriteUnconfirmed,
    RefreshUnavailable,
}

pub(super) struct Picker {
    scope: Scope,
    opened: u64,
    root_scroll: (f32,f32),
    watch: WishlistCategoryWatch,
    pending: Option<Receiver<WishlistCategoryResult>>,
    failure: Option<PickerFailure>,
    recovery: Option<Recovery>,
    surface: Surface,
}

impl Picker {
    pub(super) fn visit_matches(&self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        self.scope.visit_matches(bp,ctx)
            && (self.opened == ctx.cumulative_frame_nr() || self.surface.continuous(ctx.cumulative_frame_nr()))
    }
}

pub(in crate::bigpicture::settings) fn append(rows: &mut Vec<Row>, bp: &BigPicture, f: &Frame, ctx: &egui::Context) {
    let label = t!("Wishlist category notifications");
    let Some(scope) = Scope::current(bp,f,ctx) else {
        rows.push(Row::Info { label: label.into(), value: t!("Unavailable").into() });
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let contact=ctx.input(|i|i.pointer.primary_pressed()||i.pointer.primary_down()
        ||i.pointer.primary_released()||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})));
    let gate_id=opener().with(("current-entry",ctx.viewport_id()));
    let gate=ctx.data_mut(|data|{
        let next=EntryGate::observe(data.get_temp::<EntryGate>(gate_id),scope,frame,contact);
        data.insert_temp(gate_id,next);
        next
    });
    // Only a current user activation of this actual root row opens a watch.
    // An opener rebuilt for another scope must first see a fresh neutral contact.
    rows.push(action_row(ROW_KEY, icons::BELL, label, act(move |bp,f,ctx| {
        if !gate.armed || Scope::current(bp,f,ctx) != Some(scope) || frame != ctx.cumulative_frame_nr()
            || pass != ctx.cumulative_pass_nr() || ctx.will_discard() || ctx.current_pass_index() != 0
            || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp,ctx)
        { return; }
        let Some(watch) = f.app.client.try_watch_wishlist_categories(&f.app.state) else {
            f.actions.push(Action::Toast(t!("Wishlist categories are unavailable.").into()));
            return;
        };
        if watch.owner() != scope.owner || watch.login_epoch() != scope.epoch { return; }
        let scroll=bp.scroller("rows");
        let picker=Picker{scope,opened:frame,root_scroll:(scroll.pos,scroll.target),
            watch,pending:None,failure:None,recovery:None,surface:Surface::default()};
        bp.settings.listed_dropdown.context=Some(ctx.clone());
        bp.settings.listed_dropdown.wishlist_categories=Some(picker);
        restore_listed_choice(bp,NOTIFICATIONS,opener());
        ctx.request_repaint();
    })));
}

pub(super) fn cancel(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    let Some(picker)=bp.settings.listed_dropdown.wishlist_categories.take() else { return false; };
    let restore=picker.scope.visit_matches(bp,ctx);
    let scroll=picker.root_scroll;
    // Revoke the non-Clone lease and any pending receipt *before* restoring focus.
    drop(picker);
    bp.settings.listed_dropdown.context=None;
    bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
    if restore { return_to_root(bp,scroll); }
    ctx.request_repaint();
    true
}

fn return_to_root(bp:&mut BigPicture,scroll:(f32,f32)) {
    let root=bp.scroller("rows");
    (root.pos,root.target)=scroll;
    restore_listed_choice(bp,NOTIFICATIONS,opener());
}

fn input_batch(presses:&[(Press,bool)],escape:bool)->(bool,SettingsDropdownFrame) {
    let mut out=SettingsDropdownFrame{blocks_background:true,..Default::default()};
    let back=escape||presses.iter().any(|&(p,repeat)|p==Press::B&&!repeat);
    if back {return (true,out);}
    out.raw_move=presses.iter().any(|&(p,_)|matches!(p,Press::Move(_)));
    for &(p,_) in presses {
        if let Press::Move(dir @ (Dir::Up | Dir::Down))=p {out.dir=Some(dir);}
    }
    out.confirm=!out.raw_move && presses.iter().filter(|&&(p,repeat)|p==Press::A&&!repeat).count()==1
        && !presses.iter().any(|&(p,repeat)|p==Press::A&&repeat);
    (false,out)
}

pub(super) fn capture(bp:&mut BigPicture,ctx:&egui::Context,
    presses:&[(Press,bool)],focused:bool)->SettingsDropdownFrame {
    let valid=focused&&bp.settings.listed_dropdown.wishlist_categories.as_ref()
        .is_some_and(|p|p.visit_matches(bp,ctx));
    let escape=ctx.input(|i|i.events.iter().any(|e|matches!(e,egui::Event::Key{
        key:egui::Key::Escape,pressed:true,repeat:false,..})));
    let (back,out)=input_batch(presses,escape);
    if valid && back
        && let Some(picker)=bp.settings.listed_dropdown.wishlist_categories.as_mut()
        && picker.surface.detail.take().is_some()
    {
        picker.surface.readback.suspend();
        picker.surface.retire_contact(ctx.cumulative_frame_nr());
        ctx.request_repaint();
        return SettingsDropdownFrame{blocks_background:true,..Default::default()};
    }
    if !valid||back {
        cancel(bp,ctx);
        SettingsDropdownFrame{blocks_background:true,..Default::default()}
    } else {
        let contact = ctx.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down()
            || i.pointer.primary_released() || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })));
        // Include repeated/duplicate A: input_batch intentionally strips them
        // from confirm, but they still contest a simultaneous pointer gesture.
        let pad_edge = presses.iter().any(|(press, _)| matches!(press, Press::A | Press::Move(_)));
        let mixed=actions::mixed_contact(contact,pad_edge);
        if let Some(picker)=bp.settings.listed_dropdown.wishlist_categories.as_mut() {
            let frame=ctx.cumulative_frame_nr();
            picker.surface.observe_reselection(frame,presses);
            picker.surface.inspect_frame=matches!(presses,[(Press::Y,false)]).then_some(frame);
            if mixed {picker.surface.mixed_frame=Some(frame);}
        }
        if mixed {return SettingsDropdownFrame { blocks_background: true, ..Default::default() };}
        out
    }
}

fn body_rect(ui: &Ui, screen: Rect) -> Option<Rect> {
    let body=screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    (ui.is_enabled() && ui.is_visible() && body.is_positive() && body.is_finite()).then_some(body)
}

fn message(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, text:&str) {
    let s=primitives::sanitize_scale(scale);
    let width=(620.0*s).min(screen.width()*0.94);
    let text_pct=crate::bigpicture::steam_ui::settings_paint::native_text_scale_pct(ui.ctx()) as f32/100.0;
    let font=FontId::proportional(20.0*s*text_pct);
    let lines=((screen.height()-32.0*s)/(font.size*1.22)).floor().max(1.0) as usize;
    let g=visible_label(ui.painter(),text,font,Color32::WHITE,(width-32.0*s).max(1.0),lines);
    let card=Rect::from_center_size(screen.center(),vec2(width,(g.size().y+32.0*s).min(screen.height())));
    let _=primitives::sp_modal_shell(ui,screen,card,1.0,None,s);
    ui.painter().with_clip_rect(card).galley(card.center()-g.size()*0.5,g,Color32::WHITE);
    suspend_list(surface,ui);
}

fn suspend_list(surface: &mut Surface, ui: &Ui) {
    // Preserve only the last confirmed logical focus and scroll. A status
    // or recovery paint offers neither stale private data nor a write witness.
    surface.readback.suspend();
    surface.detail=None;
    surface.detail_back_press=None;
    surface.focus.take_press();
    surface.focus.retire_drawer_pointer_for_repaint();
    surface.drag=None;
    surface.scroll_settle=false;
    // Keep the same real category focus/scroll while a confirmed reply is pending.
    if picker_pointer_active(ui) { surface.blocked_contact=Some(ui.ctx().cumulative_frame_nr()); }
    surface.painted=Some(ui.ctx().cumulative_frame_nr());
}

fn category_widget_info(row:RowModel,enabled:bool)->egui::WidgetInfo {
    match row.choice {
        Choice::Category(_)=>egui::WidgetInfo::selected(
            egui::WidgetType::CheckBox,enabled,row.checked,t!("Wishlist category")),
        Choice::DisableAll=>egui::WidgetInfo::labeled(
            egui::WidgetType::Button,enabled,t!("Disable all category notifications")),
        Choice::Refresh=>egui::WidgetInfo::labeled(
            egui::WidgetType::Button,enabled,t!("Refresh")),
    }
}

fn visible_label(p:&egui::Painter, text:&str, font:FontId, ink:Color32, width:f32, lines:usize)
    -> std::sync::Arc<egui::Galley> {
    let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,ink,width.max(1.0));
    job.wrap.max_rows=lines.max(1);
    job.wrap.break_anywhere=true;
    p.layout_job(job)
}

// Scroll owns its moving viewport, not a stale offscreen selection. Prefer
// the nearest complete row; if the viewport fits only one row, keep the
// nearest visible row during motion and reveal it on the neutral settle pass.
fn visible_focus_index(active:usize,offset:f32,row_h:f32,body_h:f32,len:usize)->usize {
    if len==0 {return 0;}
    let first=((offset-0.5).max(0.0)/row_h).ceil() as usize;
    let end=(((offset+body_h+0.5)/row_h).floor() as usize).min(len);
    if first<end {active.clamp(first,end-1)}
    else {(((offset+body_h*0.5)/row_h).floor() as usize).min(len-1)}
}

fn reveal_row_offset(offset:f32,index:usize,row_h:f32,body_h:f32,total:f32)->f32 {
    let top=index as f32*row_h;
    let wanted=if top<offset {top} else if top+row_h>offset+body_h {top+row_h-body_h} else {offset};
    wanted.clamp(0.0,(total-body_h).max(0.0))
}

struct RowColumns { label:Rect, count:Rect, check:Rect }

fn row_columns(rect:Rect,pad:f32,check:f32,stacked:bool,count_width:f32)->RowColumns {
    let square=Rect::from_center_size(pos2(rect.right()-pad-check*0.5,rect.center().y),
        vec2(check,check.min(rect.height())));
    let text=Rect::from_min_max(pos2(rect.left()+pad,rect.top()+pad.min(rect.height()*0.2)),
        pos2((square.left()-pad).max(rect.left()+pad),rect.bottom()-pad.min(rect.height()*0.2)));
    if stacked {
        let split=text.top()+text.height()*0.65;
        let gap=pad.min(text.height()*0.05);
        RowColumns {label:Rect::from_min_max(text.min,pos2(text.right(),split-gap)),
            count:Rect::from_min_max(pos2(text.left(),split+gap),text.max),check:square}
    } else {
        let count_left=text.right()-count_width.min(text.width()*0.55);
        RowColumns {label:Rect::from_min_max(text.min,pos2((count_left-pad).max(text.left()),text.bottom())),
            count:Rect::from_min_max(pos2(count_left,text.top()),text.max),check:square}
    }
}

// Geometry is bounded independently of private label length. Only visible
// rows borrow private labels; the count and actual check occupy independent
// clipped columns, with a stacked count when the viewport is too narrow.
fn draw_list<'a>(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, opened:u64, version:u64,
    items:Vec<RowModel>, name:impl Fn(u64)->Option<&'a str>, input:&SettingsDropdownFrame) -> Option<Choice> {
    draw_rows(surface,ui,screen,scale,opened,version,items,name,input,
        t!("Wishlist category notifications"),false)
}

// Use original IDs for stable, visual-only disambiguation. Private names
// never enter focus state, widget metadata or a readback witness.
fn duplicate_visual_ordinals<'a>(
    items: &[RowModel], name: &impl Fn(u64) -> Option<&'a str>,
) -> std::collections::HashMap<u64, (usize, usize)> {
    let mut names: std::collections::HashMap<&str, Vec<u64>> = Default::default();
    for row in items {
        if let Choice::Category(id) = row.choice
            && let Some(label) = name(id)
        {
            names.entry(label.trim()).or_default().push(id);
        }
    }
    let mut ordinals = std::collections::HashMap::new();
    for mut ids in names.into_values().filter(|ids| ids.len() > 1) {
        ids.sort_unstable();
        let count = ids.len();
        ordinals.extend(ids.into_iter().enumerate().map(|(index, id)| (id, (index + 1, count))));
    }
    ordinals
}

// Compare the glyphs that survived the very layout used by the row,
// including font fallback. Source text and cropped suffixes are not keys.
fn painted_label_key(galley:&egui::Galley, clip:egui::Vec2) -> Vec<(u32,u32,[u16;2],[u16;2])> {
    let top=(clip.y-galley.size().y)*0.5;
    galley.rows.iter().flat_map(|row| {
        row.glyphs.iter().filter_map(move |glyph| {
            let uv=glyph.uv_rect;
            let x=row.pos.x+glyph.pos.x+uv.offset.x;
            let y=top+row.pos.y+glyph.pos.y+uv.offset.y;
            (!uv.is_nothing() && x<clip.x && x+uv.size.x>0.0 && y<clip.y && y+uv.size.y>0.0)
                .then_some((x.to_bits(),y.to_bits(),uv.min,uv.max))
        })
    }).collect()
}

fn row_label(p:&egui::Painter, label:&str, font:&FontId, ink:Color32, rect:Rect)
    -> std::sync::Arc<egui::Galley>
{
    let lines=(rect.height()/(font.size*1.22)).floor().max(1.0) as usize;
    visible_label(p,label,font.clone(),ink,rect.width(),lines)
}

fn label_origin(rect:Rect, galley:&egui::Galley) -> egui::Pos2 {
    pos2(rect.left(),rect.center().y-galley.size().y*0.5)
}

fn label_needs_details(galley:&egui::Galley, rect:Rect, visible:Rect, half_pixel:f32) -> bool {
    // The same layout and clip used for visible paint. Besides an ellipsis,
    // the last line can lose ink when the available row height is capped.
    galley.elided || (galley.mesh_bounds.is_positive()
        && !rect.intersect(visible).expand(half_pixel)
            .contains_rect(galley.mesh_bounds.translate(label_origin(rect,galley).to_vec2())))
}

fn category_info_rect(label:Rect, scale:f32) -> Rect {
    let width=(22.0*scale).min(label.width()*0.22).max(0.0);
    Rect::from_min_max(pos2(label.right()-width,label.top()),label.right_bottom())
}

fn reserve_category_info(label:&mut Rect, info:Rect, pad:f32) {
    label.max.x=(info.left()-pad*0.2).max(label.left());
}

// Match the common leading text with the same layout as the rows, separately
// from comparing glyph UVs. Native font fallback and clipping can rasterize
// the same unreadable leading text differently in two row geometries.
fn shared_label_prefix<'a>(first: &'a str, second: &str) -> &'a str {
    let end = first.char_indices().zip(second.chars())
        .take_while(|((_, a), b)| a == b)
        .last()
        .map_or(0, |((index, ch), _)| index + ch.len_utf8());
    &first[..end]
}

fn detail_page(galley: &egui::Galley, scroll: f32, height: f32, dir: Option<Dir>) -> f32 {
    // Align the first partly hidden line, not a nominal font-size step.
    // A single tall line still moves by a fraction of the viewport.
    match dir {
        Some(Dir::Down) => {
            let end = scroll + height;
            galley.rows.iter().find(|row| row.rect().bottom() > end)
                .map(|row| row.pos.y)
                .filter(|top| *top > scroll + 0.5)
                .unwrap_or(scroll + height * 0.75)
                .min(end)
        }
        Some(Dir::Up) => galley.rows.iter().rev().find(|row| row.pos.y < scroll)
            .map(|row| row.rect().bottom() - height)
            .filter(|top| *top < scroll - 0.5)
            .unwrap_or(scroll - height * 0.75)
            .max(scroll - height),
        _ => scroll,
    }
}

fn draw_category_detail(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, font:FontId,
    label:&str, input:&SettingsDropdownFrame, frame:u64, accept_input:bool)
{
    let ctx=ui.ctx();
    let card=screen.shrink((12.0*scale).min(screen.width().min(screen.height())*0.08));
    let pad=(12.0*scale).min(card.width()*0.06);
    let title_h=(font.size*2.0).min(card.height()*0.25);
    let title=Rect::from_min_max(card.min,pos2(card.right(),card.top()+title_h));
    let inner=Rect::from_min_max(title.left_bottom(),card.max).shrink(pad);
    let _=primitives::sp_modal_shell(ui,screen,card,1.0,None,scale);
    let p=ui.painter();
    let heading=visible_label(p,&format!("Y  ·  {}",t!("Back")),font.clone(),
        Color32::WHITE,(title.width()-2.0*pad).max(1.0),1);
    p.with_clip_rect(title).galley(pos2(title.left()+pad,title.center().y-heading.size().y*0.5),
        heading,Color32::WHITE);
    let title_hit=title.intersect(ui.clip_rect()).intersect(p.clip_rect());
    let (pressed,down,released,clicked,press,up,cancelled,wheel,drag)=ui.input(|i| {
        let pointer=&i.pointer;
        let origin=pointer.press_origin();
        (pointer.primary_pressed(),pointer.primary_down(),pointer.primary_released(),pointer.primary_clicked(),
         wishlist_primary_edge(&i.raw.events,true),wishlist_primary_edge(&i.raw.events,false),
         i.raw.events.iter().any(|e|matches!(e,egui::Event::Touch{phase:egui::TouchPhase::Cancel,..})),
         if pointer.hover_pos().is_some_and(|pt|inner.contains(pt)){i.smooth_scroll_delta.y}else{0.0},
         if pointer.primary_down()&&origin.is_some_and(|pt|inner.contains(pt)){pointer.delta().y}else{0.0})
    });
    // A click routed by egui is not proof that this Back target owned the
    // down edge. Use physical edges on the same still-visible title.
    let mixed=surface.mixed_frame==Some(frame)||input.raw_move||input.confirm;
    let back=if !accept_input||cancelled||mixed||!title_hit.is_positive()||wheel.abs()>0.01 {
        surface.detail_back_press=None;
        false
    } else {
        if surface.detail_back_press!=Some(title_hit) {surface.detail_back_press=None;}
        if pressed {
            surface.detail_back_press=press.filter(|&(index,pt)|
                wishlist_row_owns_up(title,title_hit,pt)
                    && (!released||up.is_some_and(|(i,_)|index<i)))
                .map(|_|title_hit);
        }
        let back=clicked&&released&&!down&&surface.detail_back_press==Some(title_hit)
            && up.is_some_and(|(_,pt)|wishlist_row_owns_up(title,title_hit,pt));
        if released||!down {surface.detail_back_press=None;}
        back
    };
    if accept_input && (surface.inspect_frame==Some(frame)||back) {
        suspend_list(surface,ui);
        surface.retire_contact(frame);
        ctx.request_repaint();
    } else {
        if inner.is_positive() {
            let mut job=egui::text::LayoutJob::simple(label.to_owned(),font.clone(),Color32::WHITE,inner.width());
            job.wrap.break_anywhere=true;
            let g=p.layout_job(job);
            if let Some(detail)=surface.detail.as_mut() {
                let content_height = g.size().y.max(g.mesh_bounds.bottom());
                let maximum=(content_height-inner.height()).max(0.0);
                if accept_input {
                    detail.scroll = detail_page(&g, detail.scroll, inner.height(), input.dir) - wheel - drag;
                }
                detail.scroll=detail.scroll.clamp(0.0,maximum);
                if maximum>0.0 {
                    let thumb=(inner.height()*inner.height()/content_height).clamp(2.0_f32.min(inner.height()),inner.height());
                    let top=inner.top()+(inner.height()-thumb)*detail.scroll/maximum;
                    p.with_clip_rect(inner).rect_filled(
                        Rect::from_min_size(pos2(inner.right()-2.0,top),vec2(2.0,thumb)),1,Color32::GRAY);
                }
                p.with_clip_rect(inner).galley(pos2(inner.left(),inner.top()-detail.scroll),g,Color32::WHITE);
            }
        }
        surface.painted=Some(frame);
    }
    #[cfg(test)]
    surface.visible_rows.clear();
}

// Egui may keep a click owned by the down widget after a small movement
// across a row seam. The final position must come from the unique physical
// up edge, not later PointerMoved or PointerGone events in the same frame.
fn wishlist_primary_edge(events: &[egui::Event], down:bool) -> Option<(usize,egui::Pos2)> {
    let mut edges = events.iter().enumerate().filter_map(|(index,event)| match event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, ..
        } if *pressed==down => Some((index,*pos)),
        _ => None,
    });
    let (index,pos) = edges.next()?;
    (edges.next().is_none() && pos.x.is_finite() && pos.y.is_finite()).then_some((index,pos))
}

fn wishlist_terminal_up(events: &[egui::Event]) -> Option<egui::Pos2> {
    wishlist_primary_edge(events,false).map(|(_,pos)|pos)
}

fn wishlist_row_owns_up(row: Rect, visible: Rect, up: egui::Pos2) -> bool {
    // A shared bottom edge belongs only to the following row, even when
    // egui's inclusive rectangle test keeps the previous widget's click.
    visible.contains(up) && up.y >= row.top() && up.y < row.bottom()
}

fn draw_rows<'a>(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, opened:u64, version:u64,
    items:Vec<RowModel>, name:impl Fn(u64)->Option<&'a str>, input:&SettingsDropdownFrame,
    title_text:&str, recovery:bool) -> Option<Choice> {
    let ctx=ui.ctx();
    let frame=ctx.cumulative_frame_nr();
    let fresh=frame>opened && surface.painted.is_some_and(|last|last.checked_add(1)==Some(frame))
        && !ctx.will_discard() && ctx.current_pass_index()==0;
    let s=primitives::sanitize_scale(scale);
    let text_pct=crate::bigpicture::steam_ui::settings_paint::native_text_scale_pct(ctx) as f32/100.0;
    let font=FontId::proportional(18.0*s*text_pct);
    if let Some(detail)=surface.detail.as_ref() {
        if surface.continuous(frame) && !recovery && detail.version==version
            && items.iter().any(|row|row.choice==Choice::Category(detail.id))
            && let Some(label)=name(detail.id)
        {
            draw_category_detail(surface,ui,screen,s,font,label,input,frame,fresh);
            return None;
        }
        // Invalidate before painting or accepting input for a replacement list.
        suspend_list(surface,ui);
        surface.retire_contact(frame);
        ctx.request_repaint();
    }
    let width=(720.0*s).min(screen.width()*0.94);
    let pad=(12.0*s).min(width*0.05);
    let check=(24.0*s).min(width*0.12);
    let title_limit=screen.height()*if recovery {0.48} else {0.25};
    let title_lines=((title_limit-2.0*pad)/(font.size*1.22)).floor().max(1.0) as usize;
    let title=visible_label(ui.painter(),title_text,font.clone(),
        Color32::WHITE,(width-2.0*pad).max(1.0),title_lines);
    let title_h=(title.size().y+2.0*pad).max(42.0*s).min(title_limit);
    let max_body=(screen.height()*0.92-title_h).max(1.0);
    // Measure a bounded numeric width independently of category names.
    // All rows use the same height, so focus and scroll remain index-stable.
    let worst_count=ui.painter().layout_no_wrap("8888888888".to_owned(),font.clone(),Color32::WHITE).size().x;
    let stacked=width-3.0*pad-check < worst_count+font.size*4.0+pad;
    let row_h=(font.size*(if stacked {3.6} else {2.6})+2.0*pad).max(48.0*s).min(max_body);
    let total=row_h*items.len() as f32;
    let body_h=total.min(max_body);
    if body_h<=0.0 { return None; }
    let card=Rect::from_center_size(screen.center(),vec2(width,title_h+body_h));
    let body=Rect::from_min_max(pos2(card.left(),card.top()+title_h),card.max);
    let _=primitives::sp_modal_shell(ui,screen,card,1.0,None,s);
    let p=ui.painter();
    let header=Rect::from_min_max(card.min,pos2(card.right(),body.top()));
    let title_width=title.size().x;
    p.with_clip_rect(header).galley(pos2(card.left()+pad,card.top()+(title_h-title.size().y)*0.5),title,Color32::WHITE);
    let (wheel,pos,pressed,down,released,contact,cancelled,terminal_up)=ui.input(|i| {
        let pointer=&i.pointer;
        let wheel=if pointer.hover_pos().is_some_and(|pt|body.contains(pt)){i.smooth_scroll_delta.y}else{0.0};
        let pressed=pointer.primary_pressed();let down=pointer.primary_down();let released=pointer.primary_released();
        (wheel,pointer.interact_pos(),pressed,down,released,
            pressed||down||released||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})),
            i.events.iter().any(|e|matches!(e,egui::Event::Touch{phase:egui::TouchPhase::Cancel,..})),
            wishlist_terminal_up(&i.raw.events))
    });
    let (geom_changed,retired)=surface.geometry.observe_surface(ctx,body,s,Some(row_h),contact);
    let changed=surface.readback.changed(version,&items);
    if changed||geom_changed {
        if contact {surface.blocked_contact=Some(frame);}
        surface.drag=None;
        surface.scroll_settle=false;
    }
    let mixed=surface.mixed_frame==Some(frame)||actions::mixed_contact(contact,input.confirm||input.raw_move);
    if cancelled||(contact&&wheel.abs()>0.01) {
        surface.blocked_contact=Some(frame);
        surface.drag=None;
    }
    if surface.blocked_contact.is_some() {
        if contact {surface.blocked_contact=Some(frame);}
        else if surface.blocked_contact!=Some(frame) {surface.blocked_contact=None;}
    }
    let allowed=fresh&&!changed&&!geom_changed&&!retired&&surface.blocked_contact.is_none();
    let mut drag_delta=0.0;
    let mut scrolling=false;
    let mut contact_start=None;
    if allowed {
        if pressed {surface.drag=pos.filter(|pt|body.contains(*pt)).map(|pt|(pt,pt,false));}
        if let Some((start,last,dragging))=surface.drag.as_mut() {
            contact_start=Some(*start);
            if let Some(pos)=if released { terminal_up } else { pos } {
                // A coalesced touch can first cross the drag threshold in
                // its release frame. That contact is still a scroll, not A.
                if (down||released) && (pos-*start).length()>8.0*s {*dragging=true;}
                if *dragging {drag_delta=pos.y-last.y;*last=pos;scrolling=true;}
            }
        }
        if released||!down {surface.drag=None;}
    } else {surface.drag=None;}
    let scroll_motion=allowed&&(scrolling||wheel.abs()>0.01);
    let settling=allowed&&surface.scroll_settle&&!scroll_motion;
    if allowed {surface.scroll_settle=scroll_motion;}
    if settling&&contact {surface.blocked_contact=Some(frame);surface.drag=None;}
    // No action can cross a moving or newly settled geometry. Retain real
    // row registration so the following independent touch may hit it.
    if mixed {
        // Navigation-only drag/wheel may settle and keep its actual visible
        // focus. Never award a toggle to either simultaneous input owner.
        surface.retire_contact(frame);
    }
    let actionable=allowed&&!scroll_motion&&!settling&&!mixed;
    let root=if recovery { opener().with(("wishlist-read-again",opened)) }
        else { opener().with(("wishlist-checklist",opened)) };
    let previous=surface.focus.current;
    // A Ready reload may preserve the exact ID, never a name or ordinal.
    // Do not let the shared drawer's default focus turn a removed choice
    // into a different write target, even after the reload frame settles.
    if !recovery && matches!(items.as_slice(), [row] if row.choice == Choice::Refresh) {
        // A confirmed empty projection has no replacement write target.
        // Focus its only read action; changed/geometry/contact still fence
        // the arriving frame and any gesture from the previous list.
        let refresh = Choice::Refresh.id(root);
        if previous != Some(refresh) {
            surface.focus.current = Some(refresh);
            surface.focus.by_pointer = false;
        }
        surface.choice_retired = false;
    } else if changed && !recovery && previous.is_some()
        && !items.iter().any(|row|Some(row.choice.id(root))==previous)
    {
        surface.choice_retired=true;
    }
    if !surface.choice_retired
        && let Some(choice)=surface.readback.returning(&items)
    {
        surface.focus.current=Some(choice.id(root));
    }
    let navigating=actionable&&!contact&&input.dir.is_some();
    let retired=surface.choice_retired;
    surface.focus.begin_drawer(ui,input.dir.filter(|_|navigating&&!retired),
        actionable&&!contact&&!retired&&input.confirm&&!input.raw_move, |_|false,false);
    let reselect=retired&&navigating&&surface.reselection_frame==Some(frame);
    if retired {
        // No logical focus on idle, A, or hover. A direction starts a new
        // selection, never a write; an independent pointer click can also
        // choose one exact row through the existing pointer/geometry guard.
        surface.focus.current=None;
        if reselect {surface.choice_retired=false;}
    }
    if !surface.choice_retired
        && !items.iter().any(|row|Some(row.choice.id(root))==surface.focus.current)
    {
        // This is a new selection, not a match for the retired ID. Start
        // near the current viewport rather than jumping a long list to the
        // top. Clamp against the new extent when a refresh removes many rows.
        let start=if reselect {
            (surface.offset.clamp(0.0,(total-body_h).max(0.0))/row_h).floor() as usize
        } else {0};
        let is_category=|row: &&RowModel|matches!(row.choice,Choice::Category(_));
        surface.focus.current=items.iter().skip(start).find(is_category)
            .or_else(||items[..start.min(items.len())].iter().rev().find(is_category))
            .or_else(||items.first()).map(|row|row.choice.id(root));
        surface.focus.by_pointer=false;
    }
    if !actionable||input.raw_move {
        surface.focus.take_press();
        surface.focus.retire_drawer_pointer_for_repaint();
    }
    let active=items.iter().position(|row|Some(row.choice.id(root))==surface.focus.current).unwrap_or(0);
    if scroll_motion {
        surface.offset=(surface.offset-wheel-drag_delta).clamp(0.0,(total-body_h).max(0.0));
        let visible=visible_focus_index(active,surface.offset,row_h,body_h,items.len());
        if !surface.choice_retired {
            surface.focus.current=Some(items[visible].choice.id(root));
            surface.focus.by_pointer=false;
        }
    } else if !surface.choice_retired
        && (settling||previous!=surface.focus.current||geom_changed||changed||surface.focus.moved)
    {
        surface.offset=reveal_row_offset(surface.offset,active,row_h,body_h,total);
    }
    surface.offset=surface.offset.clamp(0.0,(total-body_h).max(0.0));
    #[cfg(test)]
    surface.visible_rows.clear();
    let mut picked=None;
    let duplicates = duplicate_visual_ordinals(&items, &name);
    let paint_offset=surface.offset;
    let row_rect=|i:usize|Rect::from_min_size(
        pos2(body.left(),body.top()+i as f32*row_h-paint_offset),vec2(body.width(),row_h));
    let row_visibility=|rect:Rect| {
        let visible=rect.intersect(body).intersect(ui.clip_rect());
        let full=visible.is_positive()&&visible.height()+0.5>=rect.height()&&visible.width()+0.5>=rect.width();
        (visible,full)
    };
    let half_pixel=0.5/ctx.pixels_per_point();
    let mut truncated=std::collections::HashSet::new();
    let mut cropped_labels = Vec::new();
    let mut by_paint=std::collections::HashMap::<_,Vec<(u64,&str)>>::new();
    for (i,row) in items.iter().enumerate() {
        let rect=row_rect(i);
        let Choice::Category(id)=row.choice else {continue;};
        let (visible,full)=row_visibility(rect);
        if !full {continue;}
        let Some(label)=name(id) else {continue;};
        let count_width=p.layout_no_wrap(row.count.to_string(),font.clone(),Color32::WHITE).size().x;
        let label_rect=row_columns(rect,pad,check,stacked,count_width).label;
        if !label_rect.is_positive() {continue;}
        let decorated=duplicates.get(&id).map(|(ordinal,total)|format!("{ordinal}/{total}  {label}"));
        let text=decorated.as_deref().unwrap_or(label);
        let g=row_label(p,text,&font,Color32::WHITE,label_rect);
        let original_key=painted_label_key(&g,label_rect.size());
        let key=if label_needs_details(&g,label_rect,visible,half_pixel) {
            truncated.insert(id);
            let mut actual=label_rect;
            reserve_category_info(&mut actual,category_info_rect(label_rect,s),pad);
            if actual.is_positive() && decorated.is_none() {
                cropped_labels.push((id, label, actual, visible));
            }
            let g=row_label(p,text,&font,Color32::WHITE,actual);
            painted_label_key(&g,actual.size())
        } else {original_key.clone()};
        // Preserve pre-existing badges, and also disambiguate collisions
        // introduced by reserving the trailing Details cue.
        by_paint.entry((false,original_key)).or_default().push((id,label.trim()));
        by_paint.entry((true,key)).or_default().push((id,label.trim()));
    }
    let mut colliding=std::collections::HashSet::new();
    for group in by_paint.into_values() {
        if let Some((_,first))=group.first() && group.iter().any(|(_,label)|label!=first) {
            colliding.extend(group.into_iter().map(|(id,_)|id));
        }
    }
    // Comparing UVs alone misses ambiguity when two different counts produce
    // different clip widths: one row can show a little more of the same
    // prefix without either showing any distinguishing part of its name.
    for (index, &(id, label, rect, visible)) in cropped_labels.iter().enumerate() {
        for &(other_id, other, other_rect, other_visible) in &cropped_labels[..index] {
            if (colliding.contains(&id) && colliding.contains(&other_id))
                || label.trim() == other.trim()
            {
                continue;
            }
            let prefix = shared_label_prefix(label, other);
            if prefix.is_empty() {
                continue;
            }
            let clips_prefix = |rect, visible| {
                let g = row_label(p, prefix, &font, Color32::WHITE, rect);
                label_needs_details(&g, rect, visible, half_pixel)
            };
            if clips_prefix(rect, visible) && clips_prefix(other_rect, other_visible) {
                colliding.insert(id);
                colliding.insert(other_id);
            }
        }
    }
    let mut stable_ids=if colliding.is_empty(){Vec::new()}else{
        items.iter().filter_map(|row|match row.choice {Choice::Category(id)=>Some(id),_=>None}).collect::<Vec<_>>()
    };
    stable_ids.sort_unstable();
    if !colliding.is_empty() || !truncated.is_empty() {
        let cue=format!("Y  ·  {}",t!("Details"));
        let cue=p.layout_no_wrap(cue,FontId::proportional(font.size*0.65),Color32::GRAY);
        if title_width + cue.size().x + 3.0*pad <= header.width() {
            p.with_clip_rect(header).galley(pos2(header.right()-pad-cue.size().x,header.center().y-cue.size().y*0.5),
                cue,Color32::GRAY);
        }
    }
    for (i,row) in items.iter().enumerate() {
        let rect=row_rect(i);
        let (visible,full)=row_visibility(rect);
        #[cfg(test)]
        if full {surface.visible_rows.push((row.choice,rect));}
        let row_id=row.choice.id(root);
        let released_rect=terminal_up.filter(|up| wishlist_row_owns_up(rect,visible,*up))
            .and_then(|_| full.then_some(visible));
        surface.focus.witness_next_pointer_click(row_id,released_rect);
        let hit=surface.focus.item(ui,row_id,rect,if full{body}else{Rect::NOTHING},Place::Page);
        if let Some(response)=&hit.response {
            // Deliberately static class label and checked bit only.
            response.widget_info(||category_widget_info(*row,ui.is_enabled()));
        }
        let is_collision=matches!(row.choice,Choice::Category(id) if colliding.contains(&id));
        let has_details=matches!(row.choice,Choice::Category(id)
            if is_collision || truncated.contains(&id));
        let category=matches!(row.choice,Choice::Category(_));
        let count_width=if category {p.layout_no_wrap(row.count.to_string(),font.clone(),Color32::WHITE).size().x}else{0.0};
        let cols=row_columns(rect,pad,check,stacked,count_width);
        // Keep the details target at the trailing edge of the label only.
        let info=category_info_rect(cols.label,s);
        let started_on_info=contact_start.is_some_and(|pt|info.contains(pt));
        let ended_on_info=terminal_up.is_some_and(|pt|info.contains(pt));
        let info_contact=has_details && released && (started_on_info||ended_on_info);
        let inspect_by_touch=hit.activated && released && started_on_info && ended_on_info;
        let inspect_by_pad=!contact && surface.inspect_frame==Some(frame)
            && surface.focus.current==Some(row.choice.id(root));
        if actionable && full && has_details && !input.raw_move
            && let Choice::Category(id)=row.choice
            && (inspect_by_touch||inspect_by_pad)
            && surface.readback.select_detail(version,&items,row.choice)
        {
            // Details is a fresh read-only selection of this exact category.
            // The early return otherwise skips the ordinary list readback.
            surface.choice_retired=false;
            surface.detail=Some(CategoryDetail{id,version,scroll:0.0});
            surface.focus.current=Some(row.choice.id(root));
            surface.retire_contact(frame);
            surface.painted=Some(frame);
            ctx.request_repaint();
            return None;
        }
        // A tap that crosses the info boundary is neither a read nor a flip.
        if actionable&&!input.raw_move&&hit.activated&&!info_contact {
            if full && picked.is_none() {
                picked=Some(row.choice);
                if surface.choice_retired {
                    surface.choice_retired=false;
                    surface.focus.current=Some(row.choice.id(root));
                }
            }
            else if !full {
                let top=i as f32*row_h;
                surface.offset=if top<surface.offset{top}else{top+row_h-body_h};
                ctx.request_repaint();
            }
        }
        if !visible.is_positive() {continue;}
        let focus=!surface.choice_retired&&surface.focus.current==Some(row.choice.id(root));
        let ink=if focus{Color32::from_rgb(35,38,46)}else{Color32::from_rgb(220,222,223)};
        let painter=p.with_clip_rect(visible);
        if focus {painter.rect_filled(rect,0,Color32::WHITE);}
        let count=category.then(||painter.layout_no_wrap(row.count.to_string(),font.clone(),ink));
        let mut label_rect=if category{cols.label}else{
            Rect::from_min_max(rect.min+vec2(pad,0.0),rect.max-vec2(pad,0.0))
        };
        if label_rect.is_positive() {
            let decorated;
            let label=match row.choice {
                Choice::Category(id)=>{
                    let label = name(id).unwrap_or("");
                    if is_collision {
                        // A distinct badge cannot be spoofed by a category's text.
                        let rank=stable_ids.partition_point(|other|*other<id)+1;
                        let mut badge_font=FontId::proportional(font.size*0.72);
                        let mut badge=painter.layout_no_wrap(rank.to_string(),badge_font.clone(),ink);
                        let limit=(label_rect.width()*0.35).max(1.0);
                        if badge.size().x>limit {
                            badge_font.size*=limit/badge.size().x;
                            badge=painter.layout_no_wrap(rank.to_string(),badge_font,ink);
                        }
                        let badge_rect=Rect::from_min_size(pos2(label_rect.left(),label_rect.center().y-badge.size().y*0.5),
                            badge.size()+vec2(pad*0.5,0.0));
                        let label_p=painter.with_clip_rect(label_rect);
                        label_p.rect_filled(badge_rect,2,if focus {Color32::from_gray(217)} else {Color32::from_gray(58)});
                        label_p.galley(badge_rect.min+vec2(pad*0.25,0.0),badge,ink);
                        label_rect.min.x=(badge_rect.right()+pad*0.45).min(label_rect.right());

                        label
                    } else if let Some((ordinal,total)) = duplicates.get(&id) {
                        // Prefix the hint so long names cannot truncate away
                        // their only distinct part.
                        decorated = format!("{ordinal}/{total}  {label}");
                        decorated.as_str()
                    } else { label }
                }
                Choice::DisableAll=>t!("Disable all category notifications"),
                Choice::Refresh=>t!("Refresh"),
            };
            if has_details && info.is_positive() {
                painter.rect_stroke(info.shrink(1.0),3,Stroke::new(1.0,ink),StrokeKind::Inside);
                painter.with_clip_rect(info).text(info.center(),egui::Align2::CENTER_CENTER,"i",
                    FontId::proportional(font.size*0.68),ink);
                reserve_category_info(&mut label_rect,info,pad);
            }
            if label_rect.is_positive() {
                let g=row_label(&painter,label,&font,ink,label_rect);
                painter.with_clip_rect(label_rect.intersect(visible)).galley(
                    label_origin(label_rect,&g),g,ink);
            }
        }
        if let Some(mut count)=count {
            if cols.count.is_positive() {
                // Preserve the actual complete count at narrow widths; fit
                // its own secondary column, never the user's label/check.
                let mut count_size=font.size;
                // Font layout quantizes glyphs. Re-measure the formatted
                // number after fitting, with one physical pixel of slack
                // only when its measured dimensions do not already fit.
                let pixel=1.0/ctx.pixels_per_point();
                for _ in 0..3 {
                    if count.size().x<=cols.count.width()&&count.size().y<=cols.count.height(){break;}
                    let factor=((cols.count.width()-pixel).max(1.0)/count.size().x.max(1.0))
                        .min((cols.count.height()-pixel).max(1.0)/count.size().y.max(1.0)).min(1.0);
                    count_size=(count_size*factor).max(1.0);
                    count=painter.layout_no_wrap(row.count.to_string(),FontId::proportional(count_size),ink);
                }
                if count.size().x>cols.count.width()||count.size().y>cols.count.height() {
                    // On a physically impossible surface, an ellipsis is
                    // honest; a clipped prefix/suffix is a different count.
                    count=painter.layout_no_wrap("…".to_owned(),FontId::proportional(count_size),ink);
                }
                if count.size().x<=cols.count.width()&&count.size().y<=cols.count.height() {
                    painter.with_clip_rect(cols.count.intersect(visible)).galley(
                        pos2(cols.count.right()-count.size().x,cols.count.center().y-count.size().y*0.5),count,ink);
                }
            }
            let square=cols.check;
            let cp=painter.with_clip_rect(square.intersect(visible));
            let check_extent=square.width().min(square.height());
            cp.rect_stroke(square,2,Stroke::new((1.5*s).min(check_extent*0.15),ink),StrokeKind::Inside);
            if row.checked {
                // The mark belongs to the actual check rectangle even at
                // large accessibility fonts, not a full-size text glyph.
                let stroke=Stroke::new((2.0*s).min(check_extent*0.15),ink);
                let a=pos2(square.left()+square.width()*0.2,square.top()+square.height()*0.5);
                let b=pos2(square.left()+square.width()*0.42,square.top()+square.height()*0.72);
                let c=pos2(square.left()+square.width()*0.8,square.top()+square.height()*0.25);
                cp.line_segment([a,b],stroke);
                cp.line_segment([b,c],stroke);
            }
        }
    }
    if total>body_h+0.5 {
        let thumb=(body_h*body_h/total).max(4.0).min(body_h);
        let top=body.top()+(body_h-thumb)*surface.offset/(total-body_h);
        p.with_clip_rect(body).rect_filled(Rect::from_min_size(pos2(body.right()-3.0,top),vec2(3.0,thumb)),1,Color32::GRAY);
    }
    surface.focus.hide_ring();
    if surface.choice_retired {surface.focus.current=None;}
    let selected=items.iter().find(|row|Some(row.choice.id(root))==surface.focus.current)
        .map(|row|row.choice);
    surface.readback.record(version,items,selected);
    surface.painted=Some(frame);
    picked
}

fn confirmed_request(receipt:u64,receipt_current:bool,ready:Option<(u64,bool)>)->bool {
    receipt_current&&ready==Some((receipt,true))
}

fn recovery_available(failure: Option<PickerFailure>, pending: bool, readout: &WishlistCategoryReadout) -> bool {
    use client::WishlistCategoryError as Error;
    use WishlistCategoryReadout::*;
    if pending { return false; }
    match readout {
        Loading | Saving | Unavailable(Error::NotCurrent | Error::TooLarge) => false,
        Ready(_) => failure.is_some(),
        // In particular an ambiguous save gets a new read, not another flip.
        Unavailable(_) => true,
    }
}

fn recovery_label(failure: Option<PickerFailure>) -> &'static str {
    match failure {
        Some(PickerFailure::WriteUnconfirmed) => t!("Wishlist category change could not be confirmed."),
        Some(PickerFailure::RefreshUnavailable) | None => t!("Wishlist categories are unavailable."),
    }
}

fn refresh_admission_failure(prior: Option<PickerFailure>) -> Option<PickerFailure> {
    match prior {
        // Keep an already unconfirmed write visible until a fresh watch succeeds.
        Some(PickerFailure::WriteUnconfirmed) => Some(PickerFailure::WriteUnconfirmed),
        Some(PickerFailure::RefreshUnavailable) | None => Some(PickerFailure::RefreshUnavailable),
    }
}

fn draw_recovery(picker: &mut Picker, ui: &Ui, body: Rect, scale: f32,
    input: &SettingsDropdownFrame, label: &str) -> bool {
    suspend_list(&mut picker.surface, ui);
    let frame = ui.ctx().cumulative_frame_nr();
    let mixed = picker.surface.mixed_frame == Some(frame);
    let recovery = picker.recovery.get_or_insert_with(|| Recovery {
        opened: frame, surface: Surface::default(),
    });
    if mixed { recovery.surface.mixed_frame = Some(frame); }
    let rows = vec![RowModel { choice: Choice::Refresh, checked: false, count: 0 }];
    draw_rows(&mut recovery.surface,ui,body,scale,recovery.opened,picker.watch.view_id(),
        rows, |_| None, input, label, true) == Some(Choice::Refresh)
}

fn refresh_watch(picker: &mut Picker, f: &Frame) {
    // A refresh is a new read, never an edit or a cached receipt.
    if let Some(watch) = f.app.client.try_watch_wishlist_categories(&f.app.state)
        && watch.owner() == picker.scope.owner && watch.login_epoch() == picker.scope.epoch
    {
        picker.watch = watch;
        picker.failure = None;
    } else {
        picker.failure = refresh_admission_failure(picker.failure);
    }
}

fn draw_ready<'a>(
    surface: &mut Surface, ui: &Ui, body: Rect, scale: f32, opened: u64, version: u64,
    mut items: Vec<RowModel>, name: impl Fn(u64) -> Option<&'a str>, input: &SettingsDropdownFrame,
) -> Option<Choice> {
    let is_empty = items.is_empty();
    items.push(RowModel { choice: Choice::Refresh, checked: false, count: 0 });
    if is_empty {
        draw_rows(surface,ui,body,scale,opened,version,items,
            name,input,t!("No wishlist categories to show."),false)
    } else {
        draw_list(surface,ui,body,scale,opened,version,items,name,input)
    }
}

pub(super) fn draw(bp:&mut BigPicture, ui:&Ui, f:&mut Frame, screen:Rect,input:&SettingsDropdownFrame) {
    let ctx=ui.ctx();
    let Some(mut picker)=bp.settings.listed_dropdown.wishlist_categories.take() else {return;};
    let valid=Scope::current(bp,f,ctx)==Some(picker.scope) && picker.visit_matches(bp,ctx);
    let body=body_rect(ui,screen.intersect(f.view));
    if !valid || body.is_none() {
        // No retained watch / rows when the actual private surface cannot paint.
        let scroll=picker.root_scroll;
        drop(picker);
        bp.settings.listed_dropdown.context=None;
        bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
        if valid {return_to_root(bp,scroll);}
        ctx.request_repaint();
        return;
    }
    let body=body.unwrap();
    let mut readout=picker.watch.readout(&f.app.state);
    use WishlistCategoryReadout::*;
    if matches!(&readout,Unavailable(client::WishlistCategoryError::NotCurrent)) {
        let restore=Scope::current(bp,f,ctx)==Some(picker.scope);
        let scroll=picker.root_scroll;
        drop(picker);
        bp.settings.listed_dropdown.context=None;
        bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
        if restore {return_to_root(bp,scroll);}
        ctx.request_repaint();
        return;
    }
    let mut confirmed:Option<WishlistCategorySnapshot>=None;
    if let Some(rx)=picker.pending.as_mut() {
        match rx.try_recv() {
            Err(TryRecvError::Empty)=>{},
            Ok(Ok(snapshot))=>{
                picker.pending=None;
                readout=picker.watch.readout(&f.app.state);
                let live=match &readout {Ready(live)=>Some((live.request_id(),live.is_current(&f.app.state))),_=>None};
                if confirmed_request(snapshot.request_id(),snapshot.is_current(&f.app.state),live) {
                    confirmed=Some(snapshot);
                } else {picker.failure=Some(PickerFailure::WriteUnconfirmed);}
            }
            Ok(Err(_))|Err(TryRecvError::Closed)=>{picker.pending=None;picker.failure=Some(PickerFailure::WriteUnconfirmed);}
        }
    }
    let may_refresh = recovery_available(picker.failure,picker.pending.is_some(),&readout);
    if !may_refresh { picker.recovery=None; }
    if may_refresh {
        let label=recovery_label(picker.failure);
        if draw_recovery(&mut picker,ui,body,f.s,input,label)
            && Scope::current(bp,f,ctx)==Some(picker.scope) && picker.pending.is_none()
            && !ctx.will_discard() && ctx.current_pass_index()==0
        {
            // This path never calls Set and holds no edit or stale snapshot.
            // Retire the recovery button even on failed admission, so a
            // repeated pass/contact cannot produce a second request.
            picker.recovery=None;
            refresh_watch(&mut picker,f);
            ctx.request_repaint();
        }
    } else if let Some(failure) = picker.failure {
        message(&mut picker.surface,ui,body,f.s,recovery_label(Some(failure)));
        if matches!(&readout,Loading|Saving) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    } else if picker.pending.is_some() {
        message(&mut picker.surface,ui,body,f.s,t!("Saving…"));
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    } else {
        let ready=confirmed.or_else(||match &readout {Ready(snapshot)=>Some(snapshot.clone()),_=>None});
        if let Some(snapshot)=ready {
            if let Some(rows)=snapshot.categories(&f.app.state) {
                match project(rows) {
                    Some(items)=>{
                        let choice=draw_ready(&mut picker.surface,ui,body,f.s,picker.opened,snapshot.request_id(),items,
                            |id|rows.iter().find(|r|r.id()==id).map(WishlistCategory::name_for_current_visual_ui),input);
                        if let Some(choice) = choice
                            && Scope::current(bp,f,ctx)==Some(picker.scope)
                            && snapshot.is_current(&f.app.state) && !ctx.will_discard()
                            && ctx.current_pass_index()==0
                        {
                            if choice == Choice::Refresh {
                                refresh_watch(&mut picker,f);
                            } else if let Some(edit) = choice.edit() {
                                picker.pending=f.app.client.try_set_wishlist_category_notifications(
                                    &f.app.state,&picker.watch,&snapshot,edit);
                                if picker.pending.is_none(){picker.failure=Some(PickerFailure::WriteUnconfirmed);}
                            }
                            ctx.request_repaint();
                        }
                    }
                    None=>message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable.")),
                }
            } else {
                message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable."));
            }
        } else {
            match &readout {
                Loading|Saving=>{
                    message(&mut picker.surface,ui,body,f.s,t!("Loading…"));
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                _=>message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable.")),
            }
        }
    }
    bp.settings.listed_dropdown.wishlist_categories=Some(picker);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m43m_wishlist_terminal_edge_cannot_flip_neighbor_or_replay_mixed_input() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 480.0));
        let opened = ctx.cumulative_frame_nr();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut surface = Surface::default();
        let mut time = 0.0;
        let mut paint = |presses: &[(Press, bool)], events, version| {
            let (back, input) = input_batch(presses, false);
            time += 1.0 / 120.0;
            let mut picked = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), events,
                ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
                if !back {
                    picked = draw_ready(&mut surface, ui, screen, 1.0, opened, version,
                        project_values([(7, 2, false), (9, 2, false)]).unwrap(),
                        |_| Some("Synthetic matching group"), &input);
                }
            });
            textures.finish(&mut out);
            (picked.and_then(Choice::edit), surface.visible_rows.clone())
        };
        let a = [(Press::A, false)];
        let _ = paint(&[], vec![], 1);
        let rows = paint(&[], vec![], 1).1;
        let row = |id| rows.iter().find(|(choice, _)| *choice == Choice::Category(id)).unwrap().1;
        let first = row(7);
        let second = row(9);
        let press = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let below = pos2(first.center().x, first.bottom() + 0.5);
        let above = pos2(first.center().x, first.bottom() - 0.5);
        assert!(second.contains(below));
        assert_eq!(paint(&[], vec![egui::Event::PointerMoved(above), press(above, true)], 1).0, None);
        assert_eq!(paint(&[], vec![press(below, false), egui::Event::PointerMoved(above)], 1).0, None);

        let fresh = second.center();
        assert_eq!(paint(&[], vec![egui::Event::PointerMoved(fresh), press(fresh, true)], 1).0, None);
        assert_eq!(paint(&a, vec![press(fresh, false)], 1).0, None);
        let _ = paint(&[], vec![], 1);
        assert_eq!(paint(&[], vec![egui::Event::PointerMoved(fresh), press(fresh, true)], 1).0, None);
        assert_eq!(paint(&[], vec![press(fresh, false)], 1).0, Some(WishlistCategoryEdit::Flip(9)));
        assert_eq!(paint(&[], vec![], 1).0, None);
        assert_eq!(paint(&[(Press::B,false), a[0]], vec![], 1).0, None);
    }

    #[test]
    fn m28v_wishlist_duplicate_visual_hint_keeps_exact_id_across_reorder() {
        let name = |id| match id {
            7 => Some("Synthetic group"), 9 => Some("Synthetic group "),
            23 => Some("Other group"), _ => None,
        };
        let before = project_values([(9,1,true),(23,1,false),(7,1,false)]).unwrap();
        let after = project_values([(7,1,true),(9,1,false),(23,1,false)]).unwrap();
        let duplicates = duplicate_visual_ordinals(&before,&name);
        assert_eq!(duplicates, duplicate_visual_ordinals(&after,&name));
        assert_eq!(duplicates.get(&7),Some(&(1,2)));
        assert_eq!(duplicates.get(&9),Some(&(2,2)));
        assert!(!duplicates.contains_key(&23));
        assert_eq!(Choice::Category(9).edit(),Some(WishlistCategoryEdit::Flip(9)));
        assert_eq!(Choice::Refresh.edit(),None);
    }

    #[test]
    fn m28v_wishlist_known_empty_refresh_never_becomes_a_late_edit() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO,vec2(720.0,480.0));
        let opened = ctx.cumulative_frame_nr();
        let mut surface = Surface::default();
        let mut time = 0.0;
        let mut frame = |version, rows: Option<Vec<RowModel>>, confirm| {
            time += 1.0/120.0;
            let mut selected = None;
            let mut out = ctx.run_ui(egui::RawInput{
                focused:true,screen_rect:Some(screen),time:Some(time),..Default::default()
            },|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if let Some(rows) = rows.clone() {
                    selected = draw_ready(&mut surface,ui,screen,1.5,opened,version,rows,
                        |_|Some("Synthetic group"),&SettingsDropdownFrame{confirm,..Default::default()});
                } else {
                    message(&mut surface,ui,screen,1.5,"Synthetic pending");
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            selected
        };
        let loaded = project_values([(71,0,false)]).unwrap();
        assert_eq!(frame(1,Some(vec![]),true),None);
        assert_eq!(frame(1,Some(vec![]),false),None);
        assert_eq!(frame(1,Some(vec![]),true),Some(Choice::Refresh));
        assert_eq!(frame(2,None,true),None);
        assert_eq!(frame(3,Some(loaded.clone()),true),None);
        assert_eq!(frame(3,Some(loaded.clone()),false),None);
        assert_eq!(frame(3,Some(loaded),true),Some(Choice::Refresh));
    }

    #[test]
    fn m34e_wishlist_confirmed_empty_focuses_only_refresh_after_saving() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 360.0));
        let opened = ctx.cumulative_frame_nr();
        let root = opener().with(("wishlist-checklist", opened));
        let mut surface = Surface::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut time = 0.0;
        let mut pass = |surface: &mut Surface,
                        version,
                        ready: Option<&[RowModel]>,
                        status,
                        presses: &[(Press, bool)],
                        events| {
            time += 1.0 / 120.0;
            let (back, input) = input_batch(presses, false);
            let mut picked = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
                    if !back {
                        surface.observe_reselection(ctx.cumulative_frame_nr(), presses);
                        if let Some(rows) = ready {
                            picked = draw_ready(
                                surface, ui, screen, 1.5, opened, version, rows.to_vec(),
                                |_| Some("Synthetic category"), &input,
                            );
                        } else {
                            message(surface, ui, screen, 1.5, status);
                        }
                    }
                },
            );
            textures.finish(&mut out);
            (back, picked)
        };
        let a = [(Press::A, false)];
        let repeat = [(Press::A, true)];
        let initial = project_values((1..=10).map(|id| (id, 0, id == 7))).unwrap();
        let empty = project_values((1..=10).map(|id| (id, 0, false))).unwrap();
        assert!(empty.is_empty());
        assert_eq!(pass(&mut surface, 1, Some(&initial), "", &[], vec![]), (false, None));
        assert_eq!(pass(&mut surface, 1, Some(&initial), "", &[], vec![]), (false, None));
        assert_eq!(surface.focus.current, Some(Choice::Category(7).id(root)));
        let old_pos = surface.visible_rows.iter().find(|(choice, _)| *choice == Choice::Category(7))
            .unwrap().1.center();
        let edit = pass(&mut surface, 1, Some(&initial), "", &a, vec![]).1;
        assert_eq!(edit.and_then(Choice::edit), Some(WishlistCategoryEdit::Flip(7)));

        let touch_edge = |pressed| vec![
            egui::Event::PointerMoved(old_pos),
            egui::Event::PointerButton {
                pos: old_pos, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(7), pos: old_pos,
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                force: None,
            },
        ];
        assert_eq!(pass(&mut surface, 1, None, "Saving…", &a, touch_edge(true)), (false, None));
        assert_eq!(surface.focus.current, Some(Choice::Category(7).id(root)));
        assert!(confirmed_request(2, true, Some((2, true))));
        assert_eq!(pass(&mut surface, 2, Some(&empty), "", &a, vec![]), (false, None));
        assert_eq!(surface.focus.current, Some(Choice::Refresh.id(root)));
        assert_eq!(surface.visible_rows.iter().map(|(choice, _)| *choice).collect::<Vec<_>>(),
            [Choice::Refresh]);
        assert_eq!(pass(&mut surface, 2, Some(&empty), "", &a, touch_edge(false)), (false, None));
        assert_eq!(pass(&mut surface, 2, Some(&empty), "", &[], vec![]), (false, None));
        assert_eq!(pass(&mut surface, 2, Some(&empty), "", &repeat, vec![]), (false, None));
        assert_eq!(pass(&mut surface, 2, Some(&empty), "", &[a[0], a[0]], vec![]), (false, None));
        let read = pass(&mut surface, 2, Some(&empty), "", &a, vec![]).1;
        assert_eq!(read, Some(Choice::Refresh));
        assert_eq!(read.and_then(Choice::edit), None);
        assert_eq!(pass(&mut surface, 2, None, "Loading…", &repeat, vec![]), (false, None));

        // 7 can reappear, but cannot reclaim focus or be edited by the old A.
        let reappeared = project_values((1..=10).map(|id| (id, u32::from(id == 7), false))).unwrap();
        assert_eq!(pass(&mut surface, 3, Some(&reappeared), "", &a, vec![]), (false, None));
        assert_eq!(pass(&mut surface, 3, Some(&reappeared), "", &[], vec![]), (false, None));
        assert_eq!(surface.focus.current, Some(Choice::Refresh.id(root)));
        let up = [(Press::Move(Dir::Up), false)];
        assert_eq!(pass(&mut surface, 3, Some(&reappeared), "", &up, vec![]), (false, None));
        let new_edit = pass(&mut surface, 3, Some(&reappeared), "", &a, vec![]).1;
        assert_eq!(new_edit.and_then(Choice::edit), Some(WishlistCategoryEdit::Flip(7)));

        // Production capture gives B priority before the empty picker can draw.
        assert_eq!(pass(&mut surface, 3, None, "Saving…", &[], vec![]), (false, None));
        assert_eq!(pass(&mut surface, 4, Some(&empty), "", &[], vec![]), (false, None));
        assert_eq!(pass(&mut surface, 4, Some(&empty), "", &[a[0], (Press::B, false)], vec![]),
            (true, None));
    }

    #[test]
    fn m26a_wishlist_failed_edit_can_only_read_again_after_a_fresh_paint() {
        use client::WishlistCategoryError as Error;
        use WishlistCategoryReadout::*;
        for readout in [
            Loading, Saving, Unavailable(Error::NotCurrent), Unavailable(Error::TooLarge),
        ] {
            assert!(!recovery_available(Some(PickerFailure::WriteUnconfirmed),false,&readout));
        }
        for error in [Error::WriteUnconfirmed, Error::ReadbackMismatch, Error::TimedOut] {
            assert!(recovery_available(Some(PickerFailure::WriteUnconfirmed),false,&Unavailable(error)));
            assert!(!recovery_available(Some(PickerFailure::WriteUnconfirmed),true,&Unavailable(error)));
        }
        assert_eq!(Choice::Refresh.edit(),None);
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let opened=ctx.cumulative_frame_nr();
        let mut surface=Surface::default();
        let mut tick=0.0;
        let mut paint=|surface:&mut Surface,width:f32,presses:&[(Press,bool)]| {
            tick+=1.0/60.0;
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(width,360.0));
            let (_,input)=input_batch(presses,false);
            let mut picked=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(tick),..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                picked=draw_rows(surface,ui,screen,1.5,opened,1,vec![RowModel {
                    choice:Choice::Refresh,checked:false,count:0,
                }], |_| None, &input, "The synthetic write could not be confirmed.", true);
            });
            textures.finish(&mut out);
            picked
        };
        assert_eq!(paint(&mut surface,460.0,&[(Press::A,false)]),None);
        assert_eq!(paint(&mut surface,420.0,&[(Press::A,false)]),None);
        assert_eq!(paint(&mut surface,420.0,&[],),None);
        assert_eq!(paint(&mut surface,420.0,&[(Press::A,true)]),None);
        assert_eq!(paint(&mut surface,420.0,&[(Press::A,false)]),Some(Choice::Refresh));
    }

    #[test]
    fn w52_wish_category_picker_nine_ten_hidden_zero_and_exact_edit() {
        let nine=project_values((1..=9).map(|id|(id,0,id==7))).unwrap();
        assert_eq!(nine.len(),10); // 9 actual categories + separate disable-all action
        assert_eq!(nine[0].choice,Choice::DisableAll);
        assert_eq!(nine[1].choice,Choice::Category(7));
        assert!(nine.iter().any(|r|r.choice==Choice::Category(1)));
        let ten=project_values((1..=10).map(|id|(id,if id==4{1}else{0},id==7))).unwrap();
        assert_eq!(ten.iter().map(|r|r.choice).collect::<Vec<_>>(),
            [Choice::DisableAll,Choice::Category(7),Choice::Category(4)]);
        assert_eq!(Choice::Category(7).edit(),Some(WishlistCategoryEdit::Flip(7)));
        assert_eq!(Choice::DisableAll.edit(),Some(WishlistCategoryEdit::DisableAllOptedIn));
        assert_eq!(Choice::Refresh.edit(),None);
        assert!(project_values(std::iter::empty()).unwrap().is_empty());
        assert!(project_values((1..=10).map(|id|(id,0,false))).unwrap().is_empty());
        assert!(project_values([(3,4,false),(3,5,true)]).is_none());
        assert!(project_values([(0,1,false)]).is_none());
        assert!(project_values((1..=257).map(|id|(id,1,false))).is_none());
    }

    #[test]
    fn w52_wish_category_picker_duplicate_batch_receipt_and_static_metadata() {
        let (back,incoming)=input_batch(&[(Press::A,false),(Press::A,false)],false);
        assert!(!back&&!incoming.confirm);
        let (_,repeat)=input_batch(&[(Press::A,true)],false);
        assert!(!repeat.confirm);
        let (_,move_a)=input_batch(&[(Press::Move(Dir::Down),false),(Press::A,false)],false);
        assert!(!move_a.confirm&&move_a.raw_move);
        let (back,both)=input_batch(&[(Press::A,false),(Press::B,false)],false);
        assert!(back&&!both.confirm);
        let (back,repeat_b)=input_batch(&[(Press::B,true)],false);
        assert!(!back&&!repeat_b.confirm);
        let (_,fresh)=input_batch(&[(Press::A,false)],false);
        assert!(fresh.confirm);

        assert!(confirmed_request(8,true,Some((8,true))));
        assert!(!confirmed_request(8,true,Some((9,true))));
        assert!(!confirmed_request(8,false,Some((8,true))));
        assert!(!confirmed_request(8,true,Some((8,false))));
        assert!(!confirmed_request(8,true,None)); // unconfirmed/error/stale watch never equals actual success

        let scope=Scope{owner:42,epoch:5,login:6,connection:Some(9),generation:3,page:7,entered_at:0,viewport:egui::ViewportId::ROOT};
        let first=EntryGate::observe(None,scope,1,false);
        assert!(!first.armed);
        let next=EntryGate::observe(Some(first),scope,2,true);
        assert!(next.armed);
        let switched=Scope{owner:43,..scope};
        let stale_down=EntryGate::observe(Some(next),switched,3,true);
        assert!(!stale_down.armed);
        let stale_release=EntryGate::observe(Some(stale_down),switched,4,true);
        assert!(!stale_release.armed);
        assert!(EntryGate::observe(Some(stale_release),switched,5,false).armed);
        assert!(!EntryGate::observe(Some(next),scope,7,false).armed);

        let row=RowModel{choice:Choice::Category(3),checked:true,count:123};
        let widget=category_widget_info(row,true);
        let info=format!("{widget:?}");
        assert!(info.contains(t!("Wishlist category")));
        assert!(!info.contains("PRIVATE-SYNTHETIC-CATEGORY")&&!info.contains("123"));
    }

    #[test]
    fn w52_wish_category_picker_narrow_large_label_count_check_paint_separate() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(240.0,360.0));
        let opened=ctx.cumulative_frame_nr();
        let row=RowModel{choice:Choice::Category(7),checked:true,count:u32::MAX};
        let items=vec![row];
        let mut surface=Surface::default();
        let synthetic="PRIVATE-SYNTHETIC-CATEGORY ".repeat(12);
        let (_,input)=input_batch(&[],false);
        let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui|{
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
            assert_eq!(draw_list(&mut surface,ui,screen,1.5,opened,1,items.clone(),
                |_|Some(synthetic.as_str()),&input),None);
        });
        // Actual visible row, text and vector check shapes (no fabricated
        // pointer geometry, and none of the label text exported in metadata).
        textures.finish(&mut out);
        assert!(!format!("{:?}",out.platform_output.events).contains("PRIVATE-SYNTHETIC-CATEGORY"));
        let actual=surface.visible_rows.iter().find(|(choice,_)|*choice==row.choice).unwrap().1;
        let mut label=None;
        let mut count=None;
        let mut check=None;
        let mut mark=0;
        for shape in &out.shapes {
            match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text.starts_with("PRIVATE-SYNTHETIC-CATEGORY") => {
                    label=Some(shape.clip_rect);
                }
                egui::Shape::Text(text) if text.galley.job.text=="4294967295" => {
                    let layout=Rect::from_min_size(text.pos,text.galley.size());
                    assert!(shape.clip_rect.expand(0.5).contains_rect(layout));
                    count=Some(shape.clip_rect);
                }
                egui::Shape::Rect(r) if r.stroke.width>0.0&&actual.contains_rect(r.rect)
                    && (r.rect.width()-r.rect.height()).abs()<0.5 => {check=Some(r.rect);}
                egui::Shape::LineSegment{points,stroke} if actual.contains(points[0])&&actual.contains(points[1]) => {
                    let ink=Rect::from_two_pos(points[0],points[1]).expand(stroke.width*0.5);
                    assert!(shape.clip_rect.expand(0.5).contains_rect(ink));
                    mark+=1;
                }
                _=>{}
            }
        }
        let (label,count,check)=(label.unwrap(),count.unwrap(),check.unwrap());
        assert!(label.is_positive()&&count.is_positive()&&check.is_positive());
        assert!(actual.contains_rect(label)&&actual.contains_rect(count)&&actual.contains_rect(check));
        assert!(label.bottom()<=count.top(), "narrow count must stack, not crowd the label");
        assert!(label.right()<=check.left()&&count.right()<=check.left());
        assert_eq!(mark,2);
    }

    #[test]
    fn w53_wishlist_clipped_category_names_keep_distinct_painted_identity() {
        for (scale,prefix) in [
            (1.0,"synthetic category for long wishlist names "),
            (1.42,"合成愿望单类别名称用于长标题核对"),
            (1.5,"синтетическая категория для списка желаемого "),
        ] {
            let a=format!("{}-A",prefix.repeat(9));
            let b=format!("{}-B",prefix.repeat(9));
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(320.0,620.0));
            let opened=ctx.cumulative_frame_nr();
            let root_id=opener().with(("wishlist-checklist",opened));
            let mut surface=Surface::default();
            let original=project_values([(81,424,false),(19,424,false)]).unwrap();
            let reordered=project_values([(19,424,false),(81,424,false)]).unwrap();
            let replacement=project_values([(77,424,false)]).unwrap();
            let mut time=0.0;
            let mut pass=|surface:&mut Surface, version:u64, items:&[RowModel], presses:&[(Press,bool)],
                          events:Vec<egui::Event>| {
                time+=1.0/120.0;
                let (_,input)=input_batch(presses,false);
                let mut choice=None;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                    time:Some(time),events,..Default::default()},|ui|{
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                    surface.inspect_frame=matches!(presses,[(Press::Y,false)]).then(||ctx.cumulative_frame_nr());
                    choice=draw_ready(surface,ui,screen,scale,opened,version,items.to_vec(),|id|match id{
                        81=>Some(a.as_str()),19=>Some(b.as_str()),77=>Some("Replacement"),_=>None,
                    },&input);
                });
                textures.finish(&mut out);
                let metadata=format!("{:?}",out.platform_output.events);
                assert!(!metadata.contains(a.as_str())&&!metadata.contains(b.as_str()));
                (choice,out)
            };
            let rank=|out:&egui::FullOutput,rect:Rect,n:&str|out.shapes.iter().any(|shape|
                rect.contains_rect(shape.clip_rect)&&matches!(&shape.shape,egui::Shape::Text(text)
                    if text.galley.job.text==n && !text.galley.elided));
            let detail_name=|out:&egui::FullOutput,name:&str|out.shapes.iter().any(|shape|
                matches!(&shape.shape,egui::Shape::Text(text)
                    if text.galley.job.text==name && !text.galley.elided));
            let row=|surface:&Surface,id:u64|surface.visible_rows.iter()
                .find(|(choice,_)|*choice==Choice::Category(id)).unwrap().1;
            let (picked,paint)=pass(&mut surface,1,&original,&[],vec![]);
            assert_eq!(picked,None);
            assert!(rank(&paint,row(&surface,81),"2")&&rank(&paint,row(&surface,19),"1"));
            assert!(rank(&paint,row(&surface,81),"424")&&rank(&paint,row(&surface,19),"424"));
            assert_eq!(pass(&mut surface,1,&original,&[(Press::Move(Dir::Down),false)],vec![]).0,None);
            assert_eq!(pass(&mut surface,1,&original,&[],vec![]).0,None);
            assert_eq!(surface.focus.current,Some(Choice::Category(19).id(root_id)));
            assert_eq!(pass(&mut surface,1,&original,&[(Press::Y,false)],vec![]).0,None);
            let (picked,detail)=pass(&mut surface,1,&original,&[(Press::A,false)],vec![]);
            assert_eq!(picked,None,"inspection must never offer an edit");
            assert!(detail_name(&detail,&b)&&!detail_name(&detail,&a));
            for _ in 0..8 {
                assert_eq!(pass(&mut surface,1,&original,&[(Press::Move(Dir::Down),false)],vec![]).0,None);
            }
            let (_,bottom)=pass(&mut surface,1,&original,&[],vec![]);
            assert!(bottom.shapes.iter().any(|shape|{
                let egui::Shape::Text(text)=&shape.shape else{return false;};
                text.galley.job.text==b && text.galley.rows.last().is_some_and(|line|{
                    let rect=line.rect().translate(text.pos.to_vec2());
                    shape.clip_rect.expand(1.0).contains(rect.center())
                })
            }),"controller can bring the exact final line into view");
            let (picked,_)=pass(&mut surface,1,&original,&[(Press::Y,false)],vec![]);
            assert_eq!(picked,None);
            assert!(surface.detail.is_none());
            let (picked,paint)=pass(&mut surface,2,&reordered,&[],vec![]);
            assert_eq!(picked,None);
            assert!(rank(&paint,row(&surface,81),"2")&&rank(&paint,row(&surface,19),"1"));
            let (_picked,paint)=pass(&mut surface,2,&reordered,&[],vec![]);
            let target=row(&surface,81);
            let tap=paint.shapes.iter().find_map(|shape|{
                (target.contains_rect(shape.clip_rect)&&matches!(&shape.shape,egui::Shape::Text(text)
                    if text.galley.job.text=="i")).then_some(shape.clip_rect.center())
            }).unwrap();
            let edge=|pos,pressed|vec![egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
                phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,
                    pressed,modifiers:egui::Modifiers::NONE}];
            assert_eq!(pass(&mut surface,2,&reordered,&[],edge(tap,true)).0,None);
            assert_eq!(pass(&mut surface,2,&reordered,&[],edge(tap,false)).0,None);
            let (picked,detail)=pass(&mut surface,2,&reordered,&[],vec![]);
            assert_eq!(picked,None);
            assert!(detail_name(&detail,&a)&&!detail_name(&detail,&b));
            let (picked,paint)=pass(&mut surface,3,&replacement,&[(Press::A,false)],vec![]);
            assert_eq!(picked,None);
            assert!(surface.detail.is_none()&&!detail_name(&paint,&a)&&!detail_name(&paint,&b));
            assert!(!rank(&paint,row(&surface,77),"1"),"no badge without a current collision");
        }
    }



    #[test]
    fn m34x_wishlist_unequal_count_columns_keep_cropped_identifiers_independent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(450.0, 380.0));
        let opened = ctx.cumulative_frame_nr();
        let prefix = "Common synthetic category name ".repeat(14);
        let first = format!("{prefix}Unique A");
        let second = format!("{prefix}Unique B");
        let mut surface = Surface::default();
        let (_, input) = input_batch(&[], false);
        let rows = [(81, 101, false), (19, u32::MAX, false), (77, 42, false)];
        for (index, ordered) in [rows, [rows[2], rows[1], rows[0]]].into_iter().enumerate() {
            let mut choice = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                choice = draw_list(&mut surface, ui, screen, 1.0, opened, (index + 1) as u64,
                    project_values(ordered).unwrap(),
                    |id| match id { 81 => Some(first.as_str()), 19 => Some(second.as_str()),
                        77 => Some("Unique short name"), _ => None }, &input);
            });
            textures.finish(&mut out);
            assert_eq!(choice, None);
            let row = |id| surface.visible_rows.iter()
                .find(|(choice, _)| *choice == Choice::Category(id)).unwrap().1;
            let text = |id, name: &str| out.shapes.iter().find(|shape|
                row(id).contains_rect(shape.clip_rect)
                    && matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == name));
            let first_label = text(81, &first).unwrap();
            let second_label = text(19, &second).unwrap();
            assert!(first_label.clip_rect.width() > second_label.clip_rect.width());
            assert!(matches!(&first_label.shape, egui::Shape::Text(t) if t.galley.elided));
            assert!(matches!(&second_label.shape, egui::Shape::Text(t) if t.galley.elided));
            assert!(text(81, "3").is_some() && text(19, "1").is_some());
            assert!(text(81, "101").is_some() && text(19, "4294967295").is_some());
            assert!(text(81, "i").is_some() && text(19, "i").is_some());
            assert!(text(77, "Unique short name").is_some());
            assert!(text(77, "2").is_none() && text(77, "i").is_none());
            let metadata = format!("{:?}", out.platform_output.events);
            assert!(!metadata.contains(first.as_str()) && !metadata.contains(second.as_str()));
        }
    }

    #[test]
    fn m34p_wishlist_label_proof_detects_elision_and_real_ink_clip() {
        for (scale, font_size, prefix) in [
            (1.0, 27.0, "Synthetic long wishlist category "),
            (1.42, 38.34, "离线合成长愿望类别名称"),
            (1.5, 40.5, "Synthetic long wishlist category "),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(240.0, 150.0));
            let rect = Rect::from_min_size(pos2(12.0, 20.0), vec2(185.0, 53.0));
            let long = format!("{}-尾-42", prefix.repeat(10));
            let mut proofs = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let font = FontId::proportional(font_size);
                let painter = ui.painter();
                let ink = Color32::WHITE;
                let half_pixel = 0.5/ctx.pixels_per_point();
                let long_g = row_label(painter,&long,&font,ink,rect);
                let short = row_label(painter,"OK",&font,ink,rect);
                let ink_rect = short.mesh_bounds.translate(label_origin(rect,&short).to_vec2());
                let clipped = Rect::from_min_max(rect.min,pos2(rect.right(),ink_rect.center().y));
                let info = category_info_rect(rect,scale);
                let mut reserved=rect;
                reserve_category_info(&mut reserved,info,12.0*scale);
                let actual = row_label(painter,&long,&font,ink,reserved);
                proofs = Some((
                    long_g.elided,
                    label_needs_details(&long_g,rect,rect,half_pixel),
                    label_needs_details(&short,rect,rect,half_pixel),
                    label_needs_details(&short,rect,clipped,half_pixel),
                    actual.elided,
                    reserved.right() <= info.left() && rect.contains_rect(info),
                ));
                painter.with_clip_rect(reserved).galley(label_origin(reserved,&actual),actual,ink);
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(proofs,Some((true,true,false,true,true,true)));
                assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.job.text==long && t.galley.elided && frame.image(egui::TextureId::Managed(0)).is_some())));
            });
        }
    }

    #[test]
    fn m46a_wishlist_detail_back_requires_current_owned_edges() {
        let title_tap=|pos,pressed|egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
        };
        for (name,start_y,end_y,later_y,shift,expected_closed) in [
            ("content-down cannot become Back",43.0,41.0,None,0.0,false),
            ("title-down then content-up with later title hover",41.0,43.0,Some(41.0),0.0,false),
            ("resize retires the old title",30.0,31.0,None,1.0,false),
            ("independent title tap still returns",30.0,31.0,None,0.0,true),
        ] {
            let ctx=egui::Context::default();
            let font=FontId::proportional(24.0);
            let label="Synthetic group / A very long subcategory / leaf".repeat(10);
            let mut surface=Surface::default();
            surface.detail=Some(CategoryDetail{id:7,version:3,scroll:0.0});
            let mut time=0.0;
            let mut paint=|surface:&mut Surface,events,shift| {
                time+=1.0/120.0;
                // Card top=12, bottom=132; its 30pt title ends at y=42.
                let screen=Rect::from_min_size(pos2(shift,0.0),vec2(240.0,144.0));
                let mut out=ctx.run_ui(egui::RawInput{
                    focused:true,screen_rect:Some(screen),time:Some(time),events,
                    ..Default::default()
                },|ui| {
                    draw_category_detail(surface,ui,screen,1.0,font.clone(),&label,
                        &SettingsDropdownFrame::default(),ctx.cumulative_frame_nr(),true);
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)
                    if t.galley.job.text.ends_with("Back"))));
            };
            paint(&mut surface,vec![],0.0);
            let from=pos2(120.0,start_y);
            let to=pos2(120.0,end_y);
            paint(&mut surface,vec![egui::Event::PointerMoved(from),title_tap(from,true)],0.0);
            let mut events=vec![title_tap(to,false)];
            if let Some(y)=later_y {events.push(egui::Event::PointerMoved(pos2(120.0,y)));}
            paint(&mut surface,events,shift);
            assert_eq!(surface.detail.is_none(),expected_closed,"{name}");
            if let Some(detail)=surface.detail.as_ref() {assert_eq!((detail.id,detail.version),(7,3));}
        }
    }


    #[test]
    fn m34p_wishlist_one_visible_truncated_row_opens_exact_readonly_details() {
        for (scale, text_pct, prefix) in [
            (1.0, 150, "A long synthetic wishlist group "),
            (1.42, 150, "离线合成愿望类别显示文字"),
            (1.5, 150, "A long synthetic wishlist group "),
        ] {
            let a = format!("{}-A", prefix.repeat(7));
            let b = format!("{}-B", prefix.repeat(7));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(240.0, 145.0));
            let opened = ctx.cumulative_frame_nr();
            let root = opener().with(("wishlist-checklist", opened));
            let mut surface = Surface::default();
            let single = project_values([(81, 424, false)]).unwrap();
            let several = project_values([(81, 424, false), (19, 424, false), (77, 424, false)]).unwrap();
            let mut time = 0.0;
            let mut pass = |surface: &mut Surface, version: u64, rows: &[RowModel],
                            presses: &[(Press, bool)], events, clipped: bool| {
                time += 1.0 / 120.0;
                let (back, input) = input_batch(presses, false);
                let mut picked = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(time), events,
                    ..Default::default()
                }, |ui| {
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
                    if back { return; }
                    if clipped {
                        ui.set_clip_rect(Rect::from_min_max(screen.min, pos2(screen.right(),screen.center().y)));
                    }
                    surface.inspect_frame = matches!(presses, [(Press::Y, false)])
                        .then(|| ctx.cumulative_frame_nr());
                    picked = draw_ready(surface, ui, screen, scale, opened, version, rows.to_vec(),
                        |id| match id { 81=>Some(a.as_str()), 19=>Some(b.as_str()), 77=>Some("OK"), _=>None },
                        &input);
                });
                textures.finish(&mut out);
                let metadata = format!("{:?}", out.platform_output.events);
                assert!(!metadata.contains(a.as_str()) && !metadata.contains(b.as_str()));
                (back, picked, out)
            };
            let info = |out: &egui::FullOutput| out.shapes.iter().find_map(|shape| {
                matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text=="i")
                    .then_some(shape.clip_rect.center())
            });
            let paints_full = |out: &egui::FullOutput, name: &str| out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.job.text==name && !t.galley.elided)
            });
            let y = [(Press::Y, false)];
            let a_press = [(Press::A, false)];
            let down = [(Press::Move(Dir::Down), false)];
            let (_, _, list) = pass(&mut surface, 1, &single, &[], vec![], false);
            assert_eq!(surface.visible_rows.len(), 1);
            assert!(list.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text==a && t.galley.elided)));
            assert!(info(&list).is_some(), "the only category needs a read-only details target");

            let (_, picked, clipped) = pass(&mut surface, 1, &single, &y, vec![], true);
            assert_eq!(picked, None);
            assert!(info(&clipped).is_none() && surface.detail.is_none());

            assert_eq!(pass(&mut surface, 1, &single, &y, vec![], false).1, None);
            assert_eq!(surface.detail.as_ref().map(|d| (d.id,d.version)), Some((81,1)));
            let (_, picked, detail) = pass(&mut surface, 1, &single, &a_press, vec![], false);
            assert_eq!(picked, None);
            assert!(paints_full(&detail, &a) && !paints_full(&detail, &b));
            let next_line = detail.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None; };
                (text.galley.job.text == a).then(|| text.galley.rows.iter().position(|line|
                    line.rect().translate(text.pos.to_vec2()).bottom() > shape.clip_rect.bottom()))
                    .flatten()
            }).expect("the measured short viewport must hide a subsequent line");
            let (_, picked, page) = pass(&mut surface, 1, &single, &down, vec![], false);
            assert_eq!(picked, None);
            assert!(page.shapes.iter().any(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return false; };
                text.galley.job.text == a && text.galley.rows.get(next_line).is_some_and(|line| {
                    let moved = line.rect().translate(text.pos.to_vec2());
                    shape.clip_rect.expand(1.0).contains(moved.center())
                })
            }), "one real Down paints the next measured line, even at large text scale");
            for _ in 1..60 {
                assert_eq!(pass(&mut surface, 1, &single, &down, vec![], false).1, None);
            }
            let (_, _, bottom) = pass(&mut surface, 1, &single, &[], vec![], false);
            assert!(bottom.shapes.iter().any(|shape| {
                let egui::Shape::Text(text)=&shape.shape else{return false;};
                text.galley.job.text==a && text.galley.rows.last().is_some_and(|line|
                    shape.clip_rect.expand(1.0).contains(line.rect().translate(text.pos.to_vec2()).center()))
            }));

            // An old Y cannot reopen detail on a replacement readback.
            assert_eq!(pass(&mut surface, 2, &several, &y, vec![], false).1, None);
            assert!(surface.detail.is_none());
            assert_eq!(pass(&mut surface, 2, &several, &down, vec![], false).1, None);
            let (_, _, list) = pass(&mut surface, 2, &several, &[], vec![], false);
            assert_eq!(surface.focus.current, Some(Choice::Category(19).id(root)));
            assert_eq!(surface.visible_rows.len(), 1);
            let tap = info(&list).expect("the second long name retains details after scrolling");
            let edge = |pressed| vec![
                egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed {egui::TouchPhase::Start} else {egui::TouchPhase::End},
                    pos: tap, force: None },
                egui::Event::PointerMoved(tap),
                egui::Event::PointerButton { pos: tap, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
            ];
            assert_eq!(pass(&mut surface, 2, &several, &[], edge(true), false).1, None);
            assert_eq!(pass(&mut surface, 3, &several, &[], edge(false), false).1, None);
            assert!(surface.detail.is_none());
            assert_eq!(pass(&mut surface, 3, &several, &[], vec![], false).1, None);
            assert_eq!(pass(&mut surface, 3, &several, &[], edge(true), false).1, None);
            assert_eq!(pass(&mut surface, 3, &several, &[], edge(false), false).1, None);
            let (_, picked, detail) = pass(&mut surface, 3, &several, &a_press, vec![], false);
            assert_eq!(picked, None);
            assert!(paints_full(&detail, &b) && !paints_full(&detail, &a));

            assert_eq!(pass(&mut surface, 3, &several, &y, vec![], false).1, None);
            assert!(surface.detail.is_none());
            assert_eq!(pass(&mut surface, 3, &several, &[], vec![], false).1, None);
            assert_eq!(pass(&mut surface, 3, &several, &down, vec![], false).1, None);
            let (_, picked, short) = pass(&mut surface, 3, &several, &y, vec![], false);
            assert_eq!(surface.focus.current, Some(Choice::Category(77).id(root)));
            assert!(info(&short).is_none() && surface.detail.is_none());
            assert_eq!(picked, None);
            let (back, picked, _) = pass(&mut surface, 3, &several,
                &[(Press::B, false), (Press::A, false)], vec![], false);
            assert!(back);
            assert_eq!(picked, None);
        }
    }

    #[test]
    fn w52_wish_category_picker_coalesced_release_scroll_settles_visible_focus() {
        // Include a short surface on which only one whole row fits.
        for size in [vec2(360.0,360.0),vec2(240.0,180.0)] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let screen=Rect::from_min_size(egui::Pos2::ZERO,size);
            let opened=ctx.cumulative_frame_nr();
            let root_id=opener().with(("wishlist-checklist",opened));
            let items=project_values((1..=32).map(|id|(id,1,false))).unwrap();
            let mut surface=Surface::default();
            let mut now=0.0;
            let mut pass=|surface:&mut Surface, presses:&[(Press,bool)],events:Vec<egui::Event>| {
                now+=1.0/120.0;
                let (_,input)=input_batch(presses,false);
                let mut picked=None;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                    time:Some(now),events,..Default::default()},|ui|{
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                    picked=draw_list(surface,ui,screen,1.5,opened,1,items.clone(),
                        |_|Some("Anonymous synthetic category"),&input);
                });
                textures.finish(&mut out);
                picked
            };
            assert_eq!(pass(&mut surface,&[],vec![]),None);
            assert_eq!(pass(&mut surface,&[],vec![]),None);
            let row=surface.visible_rows.iter().find(|(c,_)|*c==Choice::Category(1)).unwrap().1;
            let edge=|pos,pressed|vec![egui::Event::Touch{device_id:egui::TouchDeviceId(1),
                id:egui::TouchId(1),phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},
                pos,force:None},egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                    pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
            let start=row.center();
            let end=start-vec2(0.0,row.height()*0.8);
            assert_eq!(pass(&mut surface,&[],edge(start,true)),None);
            // No intermediate moving frame: the release crosses the threshold,
            // and same-batch controller A cannot target a row underneath it.
            assert_eq!(pass(&mut surface,&[(Press::A,false)],edge(end,false)),None);
            assert!(surface.offset>0.0&&surface.scroll_settle);
            assert_eq!(pass(&mut surface,&[],vec![]),None);
            assert!(!surface.scroll_settle);
            let selected=surface.visible_rows.iter().find(|(c,_)|
                Some(c.id(root_id))==surface.focus.current).unwrap().0;
            assert_ne!(selected,Choice::Category(1));
            assert_eq!(pass(&mut surface,&[(Press::A,false)],vec![]),Some(selected));
        }
    }

    #[test]
    fn m24t_merged_reordered_ready_after_empty_preserves_identity_and_rejects_mixed_tap() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,420.0));
        let opened=ctx.cumulative_frame_nr();
        let root_id=opener().with(("wishlist-checklist",opened));
        let a=RowModel{choice:Choice::Category(7),checked:true,count:23};
        let b=RowModel{choice:Choice::Category(9),checked:false,count:4};
        let confirmed=RowModel{choice:Choice::Category(7),checked:false,count:25};
        let mut surface=Surface::default();
        let mut now=0.0;
        let mut pass=|surface:&mut Surface,version:u64,rows:Option<Vec<RowModel>>,presses:&[(Press,bool)],events:Vec<egui::Event>| {
            now+=1.0/120.0;
            let (_,input)=input_batch(presses,false);
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(now),events,..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if let Some(rows)=rows.clone() {
                    result=draw_list(surface,ui,screen,1.5,opened,version,rows,
                        |_|Some("Synthetic category"),&input);
                } else {
                    message(surface,ui,screen,1.5,"Synthetic loading");
                }
            });
            textures.finish(&mut out);
            result
        };
        assert_eq!(pass(&mut surface,1,Some(vec![a,b]),&[],vec![]),None);
        assert_eq!(pass(&mut surface,1,Some(vec![a,b]),&[],vec![]),None);
        assert_eq!(surface.focus.current,Some(a.choice.id(root_id)));
        assert_eq!(pass(&mut surface,1,Some(vec![a,b]),&[(Press::A,false)],vec![]),Some(a.choice));

        // Pending and empty observations own no actions or updated counts.
        assert_eq!(pass(&mut surface,2,None,&[(Press::A,false)],vec![]),None);
        assert_eq!(pass(&mut surface,2,None,&[],vec![]),None);
        assert_eq!(surface.focus.current,Some(a.choice.id(root_id)));
        // A merge/reorder may preserve exactly 7 while changing its count.
        let rows=vec![b,confirmed];
        assert_eq!(pass(&mut surface,3,Some(rows.clone()),&[(Press::A,false)],vec![]),None);
        assert_eq!(surface.focus.current,Some(a.choice.id(root_id)));
        assert_eq!(pass(&mut surface,3,Some(rows.clone()),&[],vec![]),None);
        let other=surface.visible_rows.iter().find(|(choice,_)|*choice==b.choice).unwrap().1.center();
        let edge=|pressed|vec![egui::Event::PointerMoved(other),egui::Event::PointerButton{
            pos:other,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(pass(&mut surface,3,Some(rows.clone()),&[],edge(true)),None);
        assert_eq!(pass(&mut surface,3,Some(rows.clone()),&[(Press::A,false)],edge(false)),None);
        assert_eq!(pass(&mut surface,3,Some(rows.clone()),&[],vec![]),None);
        let current=surface.focus.current.unwrap();
        let choice=rows.iter().find(|row|row.choice.id(root_id)==current).unwrap().choice;
        assert_eq!(pass(&mut surface,3,Some(rows),&[(Press::A,false)],vec![]),Some(choice));

        // Existing global Search, not an invented picker-specific search.
        // B first closes Search OSK, then returns via real page stack to
        // the actual notifications opener, with no copied category authority.
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.open_settings_at(NOTIFICATIONS,1.0);
        return_to_root(&mut bp,(27.0,53.0));
        bp.open(Page::Search,2.0);
        assert_eq!(bp.page(),Page::Search);
        assert!(bp.search_osk_open && bp.close_osk());
        assert_eq!(bp.page(),Page::Search);
        bp.back(4.0);
        assert_eq!(bp.page(),Page::Settings);
        assert_eq!(bp.settings.section,NOTIFICATIONS);
        assert_eq!(bp.focus.current,Some(opener()));
    }

    #[test]
    fn m46r_wishlist_retired_choice_detail_returns_exact_category_or_neutral() {
        for removed in [false,true] {
            let ctx=egui::Context::default();
            let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
            let opened=ctx.cumulative_frame_nr();
            let root=opener().with(("wishlist-checklist",opened));
            let duplicate="Synthetic duplicate wishlist category ".repeat(20);
            let mut surface=Surface::default();
            let mut time=0.0;
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut pass=|surface:&mut Surface,version:u64,ids:&[u64],presses:&[(Press,bool)],events:Vec<egui::Event>| {
                time+=1.0/120.0;
                let (back,input)=input_batch(presses,false);
                let mut picked=None;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                    time:Some(time),events,..Default::default()},|ui|{
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                    if back {
                        // The capture branch consumes B before any underlying
                        // list input or changed Ready data can become an edit.
                        if surface.detail.take().is_some() {
                            surface.readback.suspend();
                            surface.retire_contact(ctx.cumulative_frame_nr());
                        }
                        return;
                    }
                    surface.observe_reselection(ctx.cumulative_frame_nr(),presses);
                    let rows=project_values(ids.iter().copied().map(|id|(id,42,false))).unwrap();
                    picked=draw_list(surface,ui,screen,1.0,opened,version,rows,
                        |_|Some(duplicate.as_str()),&input);
                });
                textures.finish(&mut out);
                assert!(!format!("{:?}",out.platform_output.events).contains(duplicate.as_str()));
                let info=surface.visible_rows.iter().find(|(choice,_)|*choice==Choice::Category(9))
                    .and_then(|(_,row)|out.shapes.iter().find_map(|shape|
                        (row.contains(shape.clip_rect.center()) && matches!(&shape.shape,egui::Shape::Text(t)
                            if t.galley.job.text=="i")).then_some(shape.clip_rect.center())));
                (picked,info)
            };
            let id=|key|Some(Choice::Category(key).id(root));
            let neutral:&[(Press,bool)]=&[];
            assert_eq!(pass(&mut surface,1,&[7,9,11],neutral,vec![]).0,None);
            assert_eq!(surface.focus.current,id(7));
            assert_eq!(pass(&mut surface,2,&[9,11],neutral,vec![]).0,None);
            assert!(surface.choice_retired && surface.focus.current.is_none());
            let pos=pass(&mut surface,2,&[9,11],neutral,vec![]).1
                .expect("visible category 9 retains its Details cue");
            let edge=|pressed| vec![
                egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
                    phase:if pressed {egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE},
            ];
            assert_eq!(pass(&mut surface,2,&[9,11],neutral,edge(true)).0,None);
            assert_eq!(pass(&mut surface,2,&[9,11],neutral,edge(false)).0,None);
            assert_eq!(surface.detail.as_ref().map(|d|d.id),Some(9));
            assert_eq!(surface.focus.current,id(9));
            assert!(!surface.choice_retired);
            assert_eq!(pass(&mut surface,2,&[9,11],&[(Press::A,false)],vec![]).0,None);
            let next=if removed {[11,12]} else {[11,9]};
            assert_eq!(pass(&mut surface,3,&next,&[(Press::B,false),(Press::A,false)],vec![]).0,None);
            assert!(surface.detail.is_none());
            assert_eq!(pass(&mut surface,3,&next,neutral,vec![]).0,None);
            if removed {
                assert!(surface.choice_retired && surface.focus.current.is_none());
                assert_eq!(pass(&mut surface,3,&next,&[(Press::A,false)],vec![]).0,None);
                assert!(surface.focus.current.is_none());
            } else {
                assert!(!surface.choice_retired);
                assert_eq!(surface.focus.current,id(9));
                assert_eq!(pass(&mut surface,3,&next,&[(Press::A,false)],vec![]).0,Some(Choice::Category(9)));
            }
        }
    }

    #[test]
    fn m26w_removed_wishlist_choice_waits_for_new_selection() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
        let opened=ctx.cumulative_frame_nr();
        let root=opener().with(("wishlist-checklist",opened));
        let mut surface=Surface::default();
        let duplicate="合成测试同名愿望单分类长标签".repeat(20);
        let first_visible=std::cell::Cell::new(None);
        let mut time=0.0;
        // Headless frames share the common test texture store across frames,
        // including first-frame font atlas upload, CJK patches, and drop cleanup.
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut frames=0usize;
        let mut pass=|version:u64, ids:&[u64], presses:&[(Press,bool)], events:Vec<egui::Event>| {
            time+=1.0/120.0;
            let (back,input)=input_batch(presses,false);
            let mut edit=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(time),events,..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if !back {
                    surface.observe_reselection(ctx.cumulative_frame_nr(),presses);
                    let rows=project_values(ids.iter().copied().map(|id|(id,42,false))).unwrap();
                    edit=draw_list(&mut surface,ui,screen,1.5,opened,version,rows,
                        |_|Some(duplicate.as_str()),&input).and_then(Choice::edit);
                    first_visible.set(surface.visible_rows.first().map(|(_,rect)|rect.center()));
                }
            });
            let uploaded=out.textures_delta.set.len();
            let meshes=textures.with_frame(&mut out,|frame,output|{
                assert!(frame.image(egui::TextureId::default()).is_some());
                let mut meshes=0usize;
                for primitive in ctx.tessellate(output.shapes.clone(),output.pixels_per_point) {
                    if let egui::epaint::Primitive::Mesh(mesh)=primitive.primitive {
                        assert!(frame.image(mesh.texture_id).is_some(),"mesh used an unbound texture");
                        meshes+=1;
                    }
                }
                meshes
            });
            assert!(!format!("{:?}",out.platform_output.events).contains(duplicate.as_str()));
            if !back {
                assert!(meshes>0,"visible checklist frame must paint resident meshes");
            }
            frames+=1;
            if frames==1 {
                assert!(uploaded>0);
            }
            assert!(out.textures_delta.is_empty());
            drop(out);
            (edit,surface.focus.current)
        };
        let confirm=[(Press::A,false)];
        let down=[(Press::Move(Dir::Down),false)];
        let back_and_confirm=[(Press::B,false),(Press::A,false)];
        let id=|key|Some(Choice::Category(key).id(root));
        assert_eq!(pass(1,&[7,9],&[],vec![]),(None,id(7)));
        assert_eq!(pass(1,&[7,9],&[],vec![]),(None,id(7)));
        // Same real identity survives reordered Ready even when every
        // display name and item count is indistinguishable.
        assert_eq!(pass(2,&[9,7],&confirm,vec![]),(None,id(7)));
        assert_eq!(pass(2,&[9,7],&confirm,vec![]),(Some(WishlistCategoryEdit::Flip(7)),id(7)));
        // Delete the selection and put a visually identical different ID
        // at its ordinal. Neither the arrival nor later A may edit it.
        assert_eq!(pass(3,&[9,70],&confirm,vec![]),(None,None));
        assert_eq!(pass(3,&[9,70],&[],vec![]),(None,None));
        assert_eq!(pass(3,&[9,70],&confirm,vec![]),(None,None));
        // An additional Ready must not autonomously reselect; a fresh
        // directional input does, without writing on that same event.
        assert_eq!(pass(4,&[70,9],&confirm,vec![]),(None,None));
        assert_eq!(pass(4,&[70,9],&[(Press::Move(Dir::Down),true)],vec![]),(None,None));
        assert_eq!(pass(4,&[70,9],&down,vec![]),(None,id(70)));
        assert_eq!(pass(4,&[70,9],&confirm,vec![]),(Some(WishlistCategoryEdit::Flip(70)),id(70)));
        assert_eq!(pass(4,&[70,9],&back_and_confirm,vec![]),(None,id(70)));
        // In a new transition, hover over a replacement is not a choice.
        // A distinct down/up on its current paint is the only pointer write.
        assert_eq!(pass(5,&[9],&[],vec![]),(None,None));
        let pos=first_visible.get().unwrap();
        assert_eq!(pass(5,&[9],&[],vec![egui::Event::PointerMoved(pos)]),(None,None));
        let edge=|pressed|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(pass(5,&[9],&[],edge(true)),(None,None));
        assert_eq!(pass(5,&[9],&[],edge(false)),(Some(WishlistCategoryEdit::Flip(9)),id(9)));
        // A following idle frame keeps focus on the chosen item without re-emitting an edit.
        assert_eq!(pass(5,&[9],&[],vec![]),(None,id(9)));
        assert!(frames>=17);
    }

    #[test]
    fn w52_m28e_removed_wishlist_focus_reselects_near_the_scrolled_window() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
        let opened=ctx.cumulative_frame_nr();
        let root=opener().with(("wishlist-checklist",opened));
        let mut surface=Surface::default();
        let mut time=0.0;
        let mut pass=|surface:&mut Surface,version:u64,len:u64,presses:&[(Press,bool)]| {
            time+=1.0/120.0;
            let (back,input)=input_batch(presses,false);
            let mut edit=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(time),..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if !back {
                    surface.observe_reselection(ctx.cumulative_frame_nr(),presses);
                    if len==0 {message(surface,ui,screen,1.5,"Synthetic unavailable");}
                    else {
                        let rows=project_values((1..=len).map(|id|(id,42,false))).unwrap();
                        edit=draw_list(surface,ui,screen,1.5,opened,version,rows,
                            |_|Some("Identically named synthetic category"),&input).and_then(Choice::edit);
                    }
                }
            });
            textures.finish(&mut out);
            edit
        };

        let down=[(Press::Move(Dir::Down),false)];
        let confirm=[(Press::A,false)];
        assert_eq!(pass(&mut surface,1,64,&[]),None);
        assert_eq!(pass(&mut surface,1,64,&[]),None);
        for _ in 1..64 {
            assert_eq!(pass(&mut surface,1,64,&down),None);
            assert_eq!(pass(&mut surface,1,64,&[]),None);
        }
        assert_eq!(surface.focus.current,Some(Choice::Category(64).id(root)));
        let old_offset=surface.offset;
        assert!(old_offset>0.0);

        // The old selection vanishes after an unavailable frame. Neither
        // A nor a held direction can pick another group while data settles.
        assert_eq!(pass(&mut surface,1,0,&confirm),None);
        assert_eq!(pass(&mut surface,2,60,&confirm),None);
        assert_eq!(pass(&mut surface,2,60,&[(Press::Move(Dir::Down),true)]),None);
        assert_eq!(surface.focus.current,None);
        assert_eq!(pass(&mut surface,2,60,&confirm),None);

        // Move+A selects, but only a later independent A can edit.
        assert_eq!(pass(&mut surface,2,60,&[(Press::Move(Dir::Down),false),(Press::A,false)]),None);
        let focus=(56..=60).find(|&id|surface.focus.current==Some(Choice::Category(id).id(root))).unwrap();
        assert!(surface.offset>old_offset*0.85);
        assert_eq!(pass(&mut surface,2,60,&confirm),Some(WishlistCategoryEdit::Flip(focus)));
        assert_eq!(pass(&mut surface,2,60,&[(Press::B,false),(Press::A,false)]),None);
    }


    #[test]
    fn w52_wish_category_picker_256_long_names_150_scroll_and_reorder() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
        let opened=ctx.cumulative_frame_nr();
        let mut surface=Surface::default();
        let mut items=project_values((1..=256).map(|id|(id,1,false))).unwrap();
        let private_name="PRIVATE-SYNTHETIC-CATEGORY ".repeat(19);
        let root_id=opener().with(("wishlist-checklist",opened));
        let mut time=0.0;
        let mut pass=|surface:&mut Surface, version:u64, rows:&[RowModel], scale:f32,
            presses:&[(Press,bool)], events:Vec<egui::Event>| {
            time+=1.0/120.0;
            let (back,input)=input_batch(presses,false);
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(time),events,..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if !back {result=draw_list(surface,ui,screen,scale,opened,version,rows.to_vec(),
                    |_|Some(private_name.as_str()),&input);}
            });
            textures.finish(&mut out);
            // No private string in any outgoing widget event. Actual self-painted
            // text in shapes is permitted for this current synthetic visit.
            assert!(!format!("{:?}",out.platform_output.events).contains("PRIVATE-SYNTHETIC-CATEGORY"));
            result
        };
        assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::A,false)],vec![]),None);
        assert_eq!(pass(&mut surface,1,&items,1.5,&[],vec![]),None);
        assert_eq!(surface.focus.current,Some(Choice::Category(1).id(root_id)));
        assert!(surface.visible_rows.iter().any(|(c,r)|*c==Choice::Category(1)&&screen.contains_rect(*r)));
        assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::A,false)],vec![]),Some(Choice::Category(1)));
        // The next actual registered row follows controller movement, not private names.
        for id in 2..=256 {
            assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::Move(Dir::Down),false)],vec![]),None);
            assert_eq!(pass(&mut surface,1,&items,1.5,&[],vec![]),None);
            assert_eq!(surface.focus.current,Some(Choice::Category(id).id(root_id)));
            assert!(surface.visible_rows.iter().any(|(c,r)|*c==Choice::Category(id)&&screen.contains_rect(*r)));
        }
        assert!(surface.offset>0.0);
        let rect=surface.visible_rows.iter().find(|(c,_)|*c==Choice::Category(256)).unwrap().1;
        let edge=|pos,pressed|vec![egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
            phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
            egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,
                pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(pass(&mut surface,1,&items,1.5,&[],edge(rect.center(),true)),None);
        items.rotate_right(1); // same stable ID, new order and new backend receipt
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),false)),None);
        assert_eq!(surface.focus.current,Some(Choice::Category(256).id(root_id)));
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],vec![]),None);
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],vec![]),None);
        let rect=surface.visible_rows.iter().find(|(c,_)|*c==Choice::Category(256)).unwrap().1;
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),true)),None);
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),false)),Some(Choice::Category(256)));
        assert_eq!(pass(&mut surface,2,&items,1.5,&[(Press::B,false),(Press::A,false)],vec![]),None);
        let mut bp=BigPicture::default();
        bp.open_settings_at(NOTIFICATIONS,0.0);
        return_to_root(&mut bp,(27.0,53.0));
        assert_eq!(bp.focus.current,Some(opener()));
        let scroll=bp.scroller("rows");
        assert_eq!((scroll.pos,scroll.target),(27.0,53.0));
    }

    #[test]
    fn w53_m30zy_wishlist_bottom_reselect_keeps_last_category_and_scroll_window() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(240.0, 180.0));
        let opened = ctx.cumulative_frame_nr();
        let root = opener().with(("wishlist-checklist", opened));
        let mut surface = Surface::default();
        let mut time = 0.0;
        let mut pass = |surface: &mut Surface, version: u64, len: u64, presses: &[(Press, bool)]| {
            time += 1.0 / 120.0;
            let (back, input) = input_batch(presses, false);
            let mut picked = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
                if !back {
                    surface.observe_reselection(ctx.cumulative_frame_nr(), presses);
                    let rows = project_values((1..=len).map(|id| (id, 42, false))).unwrap();
                    picked = draw_ready(surface, ui, screen, 1.5, opened, version, rows,
                        |_| Some("Synthetic bottom category"), &input);
                }
            });
            textures.finish(&mut out);
            picked
        };

        let down = [(Press::Move(Dir::Down), false)];
        let confirm = [(Press::A, false)];
        assert_eq!(pass(&mut surface, 1, 16, &[]), None);
        assert_eq!(pass(&mut surface, 1, 16, &[]), None);
        for _ in 1..16 {
            assert_eq!(pass(&mut surface, 1, 16, &down), None);
            assert_eq!(pass(&mut surface, 1, 16, &[]), None);
        }
        assert_eq!(surface.focus.current, Some(Choice::Category(16).id(root)));
        let bottom_offset = surface.offset;
        assert!(bottom_offset > 0.0);

        // Removing the focused tail category retires focus without jumping to index 0.
        assert_eq!(pass(&mut surface, 2, 15, &confirm), None);
        assert_eq!(surface.focus.current, None);
        assert_eq!(pass(&mut surface, 2, 15, &[]), None);
        assert_eq!(surface.focus.current, None);

        // In 240x180@1.5x (150% text scale), start lands on the trailing Refresh row.
        // Reselecting with Down must pick the last remaining category (15) and stay near bottom.
        assert_eq!(pass(&mut surface, 2, 15, &down), None);
        assert_eq!(surface.focus.current, Some(Choice::Category(15).id(root)));
        assert_ne!(surface.focus.current, Some(Choice::Category(1).id(root)));
        assert!(surface.offset > bottom_offset * 0.85);
        assert_eq!(pass(&mut surface, 2, 15, &confirm), Some(Choice::Category(15)));
    }

    #[test]
    fn w53_m30zy_wishlist_readonly_refresh_admission_failure_reports_unavailable_not_write_unconfirmed() {
        use client::WishlistCategoryError as Error;
        use WishlistCategoryReadout::*;

        let unavailable_text = t!("Wishlist categories are unavailable.");
        let write_unconfirmed_text = t!("Wishlist category change could not be confirmed.");

        let refresh_failed = refresh_admission_failure(None);
        assert_eq!(refresh_failed, Some(PickerFailure::RefreshUnavailable));
        assert_eq!(refresh_admission_failure(refresh_failed), Some(PickerFailure::RefreshUnavailable));
        assert_eq!(recovery_label(refresh_failed), unavailable_text);
        assert_ne!(recovery_label(refresh_failed), write_unconfirmed_text);
        assert_eq!(recovery_label(None), unavailable_text);

        let write_failed = Some(PickerFailure::WriteUnconfirmed);
        assert_eq!(recovery_label(write_failed), write_unconfirmed_text);
        assert_eq!(refresh_admission_failure(write_failed), write_failed);

        for failure in [refresh_failed, write_failed] {
            for readout in [
                Loading, Saving, Unavailable(Error::NotCurrent), Unavailable(Error::TooLarge),
            ] {
                assert!(!recovery_available(failure, false, &readout));
            }
            for error in [Error::WriteUnconfirmed, Error::ReadbackMismatch, Error::TimedOut] {
                assert!(recovery_available(failure, false, &Unavailable(error)));
                assert!(!recovery_available(failure, true, &Unavailable(error)));
            }
        }

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 360.0));
        let mut tick = 0.0;
        let mut paint_recovery = |surface: &mut Surface, opened: u64, label: &str, presses: &[(Press, bool)]| {
            tick += 1.0 / 60.0;
            let (_, input) = input_batch(presses, false);
            let mut picked = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                time: Some(tick),
                ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
                picked = draw_rows(surface, ui, screen, 1.5, opened, 1, vec![RowModel {
                    choice: Choice::Refresh, checked: false, count: 0,
                }], |_| None, &input, label, true);
            });
            let texts: Vec<String> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                _ => None,
            }).collect();
            textures.finish(&mut out);
            (picked, texts)
        };

        // Read-only Refresh admission failure paints unavailable recovery, never write-unconfirmed.
        let mut read_surface = Surface::default();
        let read_opened = ctx.cumulative_frame_nr();
        let (picked, texts) = paint_recovery(&mut read_surface, read_opened, recovery_label(refresh_failed), &[(Press::A, false)]);
        assert_eq!(picked, None);
        assert!(texts.iter().any(|text| text == unavailable_text));
        assert!(!texts.iter().any(|text| text == write_unconfirmed_text));
        let (picked, texts) = paint_recovery(&mut read_surface, read_opened, recovery_label(refresh_failed), &[(Press::A, false)]);
        assert_eq!(picked, Some(Choice::Refresh));
        assert_eq!(picked.and_then(Choice::edit), None);
        assert!(texts.iter().any(|text| text == unavailable_text));
        assert!(!texts.iter().any(|text| text == write_unconfirmed_text));

        // Write failure recovery path continues to paint write-unconfirmed and allow read-only Refresh.
        let mut write_surface = Surface::default();
        let write_opened = ctx.cumulative_frame_nr();
        let (picked, texts) = paint_recovery(&mut write_surface, write_opened, recovery_label(write_failed), &[(Press::A, false)]);
        assert_eq!(picked, None);
        assert!(texts.iter().any(|text| text == write_unconfirmed_text));
        let (picked, texts) = paint_recovery(&mut write_surface, write_opened, recovery_label(write_failed), &[(Press::A, false)]);
        assert_eq!(picked, Some(Choice::Refresh));
        assert!(texts.iter().any(|text| text == write_unconfirmed_text));
    }
}
