//! Scoped, display-only DLC inspection. Reuses the existing Properties
//! editor input bridge, with its own local keyboard and exact distinct opener.
use super::*;
use super::dlc_filter::{self,Sort,Status};
use std::sync::{Arc,Mutex};

pub(super) type Binding=(model::SteamId,u64,AppId,u64,u64);
pub(super) fn binding(bp:&BigPicture,owner:Option<model::SteamId>,epoch:u64)->Option<Binding>{
    let (Page::GameManage(app),Some(owner))=(bp.page(),owner) else{return None;};
    (bp.manage.property_tab==GamePropertiesTab::Dlc && owner!=0 && app!=0 && epoch!=0)
        .then_some((owner,epoch,app,bp.page_since.to_bits(),bp.page_focus_epoch))
}
pub(super) fn field_id(scope:Binding)->Id{Id::unique(("m25f-dlc-search",scope))}
fn key(ctx:&egui::Context)->Id{Id::unique(("m25f-dlc-view",ctx.viewport_id()))}
type Handle=Arc<Mutex<View>>;
#[derive(Default)]
struct View{
    scope:Option<Binding>,
    query:String,
    sort:Sort,
    anchor:Option<AppId>,
    focused_child:Option<AppId>,
    suspended_child:Option<AppId>,
    drawn_frame:Option<u64>,
    editor_closed_frame:Option<u64>,
    editor:Option<Editor>,
    cache:dlc_filter::ProjectionCache,
    painted_order: Option<PaintedOrder>,
    // Display-only controller waypoint while a verified projection is empty.
    empty_return: Option<EmptyReturn>,
}

struct EmptyReturn {
    painted: PaintedOrder,
    fallback: Id,
}

impl EmptyReturn {
    fn park(
        painted: PaintedOrder, presentation: (u64, Sort, &str), app: AppId,
        current: Option<Id>, fallback: Id, full_catalog_empty: bool,
    ) -> Option<Self> {
        let (frame, sort, query) = presentation;
        (painted.frame.checked_add(1) == Some(frame) && painted.sort == sort
            && painted.query == query && (current == Some(dlc_payload_row_id(app, painted.child))
                || (full_catalog_empty && current == Some(fallback))))
            .then_some(Self { painted, fallback })
    }

    fn returning_child(
        &self, copy: Option<Id>, sort: Sort, query: &str, current: Option<Id>,
        rows: &[(AppId, String)], indices: &[usize],
    ) -> Option<AppId> {
        (copy == Some(self.painted.copy) && self.painted.sort == sort
            && self.painted.query == query && current == Some(self.fallback)
            && unique_child_rank(rows, indices, self.painted.child).is_some())
            .then_some(self.painted.child)
    }
}

struct PaintedOrder {
    frame: u64,
    copy: Id,
    sort: Sort,
    query: String,
    child: AppId,
    index: usize,
    geometry: RowGeometry,
}

// Page-relative bounds distinguish a reflow from an ordinary scroll, even
// when the previous visible row now registers entirely outside the aperture.
#[derive(Clone, Copy)]
struct RowGeometry {
    content_top: f32,
    height: f32,
    aperture: f32,
}

impl RowGeometry {
    fn measured(row: Rect, clip: Rect, page_top: f32) -> Self {
        Self { content_top: row.top() - page_top, height: row.height(), aperture: clip.height() }
    }

    fn needs_reveal(self, rank_changed: bool, row: Rect, clip: Rect, page_top: f32) -> bool {
        if !row.is_finite() || !clip.is_finite() || !row.is_positive() || !clip.is_positive()
            || row.height() > clip.height() || row.left() < clip.left() || row.right() > clip.right()
            || complete_row_clip(row, clip) {
            return false;
        }
        let now = Self::measured(row, clip, page_top);
        rank_changed || (now.content_top - self.content_top).abs() > 0.5
            || (now.height - self.height).abs() > 0.5 || now.aperture < self.aperture - 0.5
    }
}

impl PaintedOrder {
    fn remains_current(&self, copy: Option<Id>, frame: u64, sort: Sort, query: &str) -> bool {
        Some(self.copy) == copy && self.frame.checked_add(1) == Some(frame)
            && self.sort == sort && self.query == query
    }
}

fn unique_child_rank(rows: &[(AppId, String)], indices: &[usize], child: AppId) -> Option<usize> {
    let mut matches = indices.iter().enumerate().filter_map(|(slot, &row)| {
        rows.get(row).filter(|row| row.0 == child).map(|_| slot)
    });
    let rank = matches.next()?;
    matches.next().is_none().then_some(rank)
}

struct Editor{
    opened:u64,
    painted:u64,
    draft:String,
    keyboard:osk::OskState,
    keyboard_shown:Option<PropertiesInputShown>,
}

fn handle(ctx:&egui::Context)->Handle{
    let k=key(ctx);
    ctx.data_mut(|d|{
        if let Some(h)=d.get_temp::<Handle>(k){h}else{
            let h=Arc::new(Mutex::new(View::default()));
            d.insert_temp(k,h.clone());h
        }
    })
}
fn publish(ctx:&egui::Context,h:&Handle,scope:Binding,ed:&Editor){
    let opened=ed.opened;
    let weak=Arc::downgrade(h);
    let check=weak.clone();
    let back_check=weak.clone();
    let opener=field_id(scope);
    publish_private_beta_back(ctx,PrivateBetaBackReceipt{
        scope,frame:ed.painted,opener,viewport:ctx.viewport_id(),
        is_live:Arc::new(move|frame|check.upgrade().is_some_and(|h|{
            let v=h.lock().unwrap_or_else(|e|e.into_inner());
            v.scope==Some(scope)&&v.editor.as_ref().is_some_and(|e|e.opened==opened
                && (e.painted..=e.painted.saturating_add(1)).contains(&frame))
        })),
        close:Arc::new(move|close_frame|weak.upgrade().is_some_and(|h|{
            let mut v=h.lock().unwrap_or_else(|e|e.into_inner());
            if v.scope==Some(scope)&&v.editor.as_ref().is_some_and(|e|e.opened==opened){
                v.editor=None;
                v.editor_closed_frame=Some(close_frame);
                true
            }else{false}
        })),
    });
    publish_private_beta_local_back(ctx,scope,opener,Arc::new(move|frame|{
        back_check.upgrade().is_some_and(|h|{
            let v=h.lock().unwrap_or_else(|e|e.into_inner());
            v.scope==Some(scope)&&v.editor.as_ref().is_some_and(|e|e.opened==opened
                && (e.painted..=e.painted.saturating_add(1)).contains(&frame)
                && (e.keyboard.composing() || e.keyboard.has_extended_popup()))
        })
    }));
}
pub(super) fn reserve_enter(ctx:&egui::Context){
    let pass=ctx.cumulative_pass_nr();
    let stable=ctx.current_pass_index()==0&&!ctx.will_discard();
    let enter=ctx.input_mut(|i|{
        let n=i.events.iter().filter(|event|matches!(event,egui::Event::Key{key:egui::Key::Enter,
            pressed:true,repeat:false,modifiers,..} if modifiers.is_none())).count();
        i.events.retain(|event|!matches!(event,egui::Event::Key{key:egui::Key::Enter,..}));
        n==1&&stable
    });
    let k=key(ctx).with("enter");
    ctx.data_mut(|d|{if enter{d.insert_temp(k,pass);}else{d.remove::<u64>(k);}});
}
fn take_enter(ctx:&egui::Context)->bool{
    let k=key(ctx).with("enter");let pass=ctx.cumulative_pass_nr();
    ctx.data_mut(|d|{let v=d.get_temp::<u64>(k);d.remove::<u64>(k);v==Some(pass)})
}

/// No previous/offline display cache may prove today's empty owned DLC list.
/// A malformed child record revokes the complete projection instead of
/// inventing a partial 'all' catalog for review.
pub(super) fn catalog(state:&client::State,app:AppId)->Option<Vec<(AppId,String)>>{
    if !state.has_current_catalog_license(app){return None;}
    let apps=state.apps.as_ref()?;
    let parent=apps.get(&app)?;
    if parent.app_id!=app||parent.is_dlc(){return None;}
    if apps.iter().any(|(&id,row)|row.is_dlc()&&row.parent==Some(app)
        && (id==0||row.app_id!=id||!state.has_current_catalog_license(id))){return None;}
    // A non-shared depot on this exact parent can point at an already
    // licensed DLC whose parent metadata has not arrived yet. It is evidence
    // of an incomplete presentation, not proof of a parent relationship,
    // installability or entitlement. Do not call that corpus complete/empty.
    if parent.depots.iter().filter(|depot| depot.id != 0 && !depot.shared_install)
        .filter_map(|depot| depot.dlc_app).any(|child| {
            child != app && state.has_current_catalog_license(child)
                && apps.get(&child).is_some_and(|row| row.is_dlc() && row.parent.is_none())
        })
    {
        return None;
    }
    Some(manage::dlc_rows(apps.values(),app))
}

#[derive(Clone,Copy,Debug)]
struct Controls{field:Rect,clear:Rect,sort:Rect,bottom:f32}

fn sort_label_for(sort:Sort,lang:i18n::Lang)->String{
    match sort{
        Sort::NameAsc=>format!("{} \u{2191}",t!("Name",@lang lang)),
        Sort::NameDesc=>format!("{} \u{2193}",t!("Name",@lang lang)),
        Sort::DiskDesc=>format!("{} \u{2193}",t!("Size on disk",@lang lang)),
    }
}

fn measure_control_width(p:&egui::Painter,label:&str,min_w:f32,s:f32)->f32{
    let active_w=paint::text_width(p,label,w::font_bold(SpTypography::FIELD_LABEL*s));
    let muted_w=paint::text_width(p,label,w::font_semibold(16.0*s));
    let pad_x=14.0*s;
    (active_w.max(muted_w)+pad_x*2.0+4.0*s)
        .max(min_w)
        .max(paint::MIN_HIT_TARGET_PX)
}

fn controls_for_widths(left:f32,y:f32,width:f32,clear_need:f32,sort_need:f32,s:f32)->Controls{
    let h=paint::row_height(48.0,s).max(paint::MIN_HIT_TARGET_PX);
    let gap=(8.0*s).min((width/12.0).max(0.0));
    let rect=|x,y,w|Rect::from_min_size(pos2(x,y),vec2(w,h));
    let field_min=(180.0*s).max(paint::MIN_HIT_TARGET_PX);
    let (field,clear,sort)=if field_min+clear_need+sort_need+2.0*gap<=width{
        let cw=clear_need;
        let sw=sort_need;
        let fw=width-cw-sw-2.0*gap;
        (rect(left,y,fw),rect(left+fw+gap,y,cw),rect(left+fw+gap+cw+gap,y,sw))
    }else if clear_need+sort_need+gap<=width{
        let extra=width-clear_need-sort_need-gap;
        let cw=clear_need+extra*0.35;
        let sw=width-cw-gap;
        (rect(left,y,width),rect(left,y+h+gap,cw),rect(left+cw+gap,y+h+gap,sw))
    }else{
        (rect(left,y,width),rect(left,y+h+gap,width),rect(left,y+2.0*(h+gap),width))
    };
    Controls{field,clear,sort,bottom:sort.bottom()+gap}
}

fn controls_measured(p:&egui::Painter,left:f32,y:f32,width:f32,lang:i18n::Lang,s:f32)->Controls{
    let clear_need=measure_control_width(p,t!("Clear",@lang lang),82.0*s,s);
    let sort_need=[Sort::NameAsc,Sort::NameDesc,Sort::DiskDesc]
        .into_iter()
        .map(|sort|measure_control_width(p,&sort_label_for(sort,lang),145.0*s,s))
        .fold(145.0*s,f32::max);
    controls_for_widths(left,y,width,clear_need,sort_need,s)
}

pub(super) struct Projection{
    pub(super) indices:Arc<[usize]>,
    pub(super) blocked:bool,
    pub(super) identity:Id,
    pub(super) status:Status,
}

fn restore_focus(bp:&mut BigPicture,ctx:&egui::Context,at:Id){
    bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.set_first_page_entry(false);bp.focus.current=Some(at);
    bp.focus.by_pointer=false;bp.focus.moved=true;bp.preferred=Some(at);ctx.request_repaint();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame<'_>,app:AppId,
    owner:Option<model::SteamId>,loaded:bool,rows:&[(AppId,String)],sizes:&[Option<u64>],
    review:bool,clear:bool,rows_actionable:bool,transient_lock:bool,
    clip:Rect,left:f32,y:&mut f32,width:f32,s:f32)->Projection{
    draw_inner(bp,ui,f.app.state.launch_epoch,&f.t,f.now,i18n::language(),app,
        owner,loaded,rows,sizes,review,clear,rows_actionable,transient_lock,clip,left,y,width,s,
        f.stick_scroll != 0.0)
}

#[allow(clippy::too_many_arguments)]
fn draw_inner(bp:&mut BigPicture,ui:&mut Ui,launch_epoch:u64,frame_theme:&ui::Theme,now:f64,
    lang:i18n::Lang,app:AppId,owner:Option<model::SteamId>,loaded:bool,rows:&[(AppId,String)],
    sizes:&[Option<u64>],review:bool,clear:bool,rows_actionable:bool,transient_lock:bool,
    clip:Rect,left:f32,y:&mut f32,width:f32,s:f32,stick_scrolling:bool)->Projection{
    let ctx=ui.ctx().clone();let frame=ctx.cumulative_frame_nr();
    let scope=binding(bp,owner,launch_epoch);
    let h=handle(&ctx);let mut guard=h.lock().unwrap_or_else(|e|e.into_inner());
    let v=&mut *guard;
    if v.scope!=scope{
        if v.editor.is_some(){
            let _=take_enter(&ctx);
            retire_private_beta_back(&ctx);
            fence_private_beta_input(&ctx);
            discard_private_beta_events(&ctx);
        }
        *v=View{scope,..Default::default()};
    }
    let Some(scope)=scope else{
        let indices=v.cache.project(rows,sizes,"",Sort::NameAsc);
        return Projection{status:dlc_filter::status(loaded,rows.len(),indices.len()),indices,blocked:true,identity:Id::new("dlc-unowned")};
    };
    if !v.drawn_frame.is_some_and(|last| frame.checked_sub(last).is_some_and(|gap| gap <= 1)) {
        v.focused_child = None;
        v.suspended_child = None;
        v.empty_return = None;
    }
    v.drawn_frame = Some(frame);
    let manual_scroll = stick_scrolling || ui.input(|i| {
        i.smooth_scroll_delta != Vec2::ZERO
            || i.raw.events.iter().any(|event| matches!(event,
                egui::Event::MouseWheel { delta, .. } if *delta != Vec2::ZERO))
    });
    if manual_scroll {
        // Manual scroll owns the viewport, including on the frame a
        // download parks the child. A later idle frame must not undo it.
        v.painted_order = None;
        v.empty_return = None;
        v.suspended_child = None;
    }
    let mut blocked=private_beta_input_fenced(&ctx);
    let mut reanchor=false;
    let mut sort_activated=false;
    let l=controls_measured(ui.painter(),left,*y,width,lang,s);
    let controls_visible=loaded&&!rows.is_empty()&&!review;
    let interactive=controls_visible&&clear;
    let visible=complete_row_clip(l.field,clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect()));
    let stable=ctx.current_pass_index()==0&&!ctx.will_discard();
    let field=field_id(scope);
    let clear_id=field.with("clear");
    let sort_id=field.with("sort");
    let fallback=if controls_visible{field}else{GamePropertiesTab::Dlc.id()};
    // The Search gate may consume a controller edge before the projection is
    // drawn. Even a rejected edge must win over an automatic focus return.
    let controller_confirm = bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id));
    if v.editor_closed_frame.take().is_some_and(|closed|closed==frame){
        let _=take_enter(&ctx);
        restore_focus(bp,&ctx,fallback);
        blocked=true;
    }
    if v.editor.is_some()&&(!interactive||!visible){
        v.editor=None;
        let _=take_enter(&ctx);
        finish_private_beta_editor_back(bp,&ctx,fallback);blocked=true;
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    // The previous genuine focus is also evidence when the catalog has just
    // removed that child. Never decode another app/row or use a list index,
    // and never let an open OSK or unfocused cover overwrite the anchor.
    let focused=if v.editor.is_none()&&interactive&&stable&&!blocked{
        let hit=rows.iter().map(|row|row.0).chain(v.focused_child)
            .find(|&child|bp.focus.current==Some(dlc_payload_row_id(app,child)));
        v.focused_child=hit;
        if hit.is_some(){v.anchor=hit;}
        hit
    }else{
        None
    };
    // In the review, controls are not another editable surface. Keep the
    // current projection without touching any full-corpus choices.
    if controls_visible {
        if !interactive { blocked=true; }
        let opened_now;
        if v.editor.is_none(){
            let sig=Id::new((scope,&v.query,v.sort,rows,s.to_bits(),ctx.pixels_per_point().to_bits()));
            let field_clip=if interactive{clip}else{Rect::NOTHING};
            opened_now=guarded_complete_property_row(ui,&mut bp.focus,field,l.field,field_clip,
                (interactive&&stable&&!blocked).then_some(sig),|ui,focus|{
                    let hit=focus.item(ui,field,l.field,field_clip,Place::Page);
                    if hit.focused{focus.hide_ring();}
                    if interactive {
                        if let Some(r)=hit.response{r.on_hover_cursor(egui::CursorIcon::Text);}
                    }
                    interactive&&hit.activated
                });
            if opened_now{
                let mut keyboard=osk::OskState::local_draft();
                keyboard.configure_private_field_pinyin(true,lang==i18n::Lang::SimplifiedChinese);
                keyboard.sync_target(field,&v.query);keyboard.reset_focus();
                v.editor=Some(Editor{opened:frame,painted:frame,draft:v.query.clone(),keyboard,keyboard_shown:None});
                fence_private_beta_input(&ctx);discard_private_beta_events(&ctx);bp.focus.take_press();
                blocked=true;ctx.request_repaint();
            }
        }else{
            opened_now=false;
            // Keep the opener registered (without a pointer hit target) so
            // Focus::end never falls back to a DLC row and clobbers the anchor.
            let _=bp.focus.item(ui,field,l.field,Rect::NOTHING,Place::Page);
            bp.focus.hide_ring();
            bp.focus.current=Some(field);bp.preferred=Some(field);bp.focus.take_press();blocked=true;
        }
        let p=ui.painter().with_clip_rect(clip.intersect(l.field));
        let editing=v.editor.is_some();let focused=bp.focus.current==Some(field);
        let fill=if focused||editing{SpPalette::FOCUS_BG}else{SpPalette::GREYNEUTRAL_6};
        p.rect_filled(l.field,primitives::corner_radius(2.0*s),fill);
        let mut theme=frame_theme.clone();
        if focused||editing{theme.text=SpPalette::FOCUS_INK;theme.text_faint=SpPalette::GREYNEUTRAL_10;}
        let inner=l.field.shrink2(vec2((12.0*s).min(l.field.width()*0.12),4.0*s));
        let (text,caret,selected)=v.editor.as_ref().map_or((v.query.as_str(),v.query.chars().count(),false),
            |e|(e.draft.as_str(),e.keyboard.caret,e.keyboard.selected_all));
        let search_label=t!("Search",@lang lang);
        osk::paint_single_line_field(&p,inner,text,search_label,w::font_semibold(18.0*s),
            &theme,now,editing,caret,selected);
        let clear_label=t!("Clear",@lang lang);
        let sort_label=sort_label_for(v.sort,lang);
        if !editing && interactive {
            let sig=Id::new((scope,&v.query,v.sort,rows,s.to_bits(),ctx.pixels_per_point().to_bits()));
            let clear_hit=guarded_complete_property_row(ui,&mut bp.focus,clear_id,l.clear,clip,
                (stable&&!blocked).then_some(sig.with("clear")),|ui,focus|primitives::sp_button(
                ui,focus,clear_id,l.clear,clip,None,clear_label,SpButtonKind::Neutral,None,s).activated);
            let sort_hit=guarded_complete_property_row(ui,&mut bp.focus,sort_id,l.sort,clip,
                (stable&&!blocked&&!clear_hit).then_some(sig.with("sort")),|ui,focus|primitives::sp_button(
                ui,focus,sort_id,l.sort,clip,None,&sort_label,SpButtonKind::Neutral,None,s).activated);
            if clear_hit {
                if !v.query.is_empty() {
                    v.query.clear();
                    reanchor=true;
                }
            }
            else if sort_hit {
                v.sort=v.sort.next();
                sort_activated=true;
                blocked=true;
                restore_focus(bp,&ctx,sort_id);
            }
        }else{
            retire_dlc_payload_input(&ctx,clear_id);
            retire_dlc_payload_input(&ctx,sort_id);
            // No underlying control is registered as clickable under the keyboard or unfocused cover.
            for (rect,label) in [(l.clear,clear_label),(l.sort,sort_label.as_str())]{
                let p=ui.painter().with_clip_rect(rect.intersect(clip));
                p.rect_filled(rect,primitives::corner_radius(2.0*s),SpPalette::GREYNEUTRAL_6);
                let pad_x=(14.0*s).min(rect.width()*0.12);
                paint::line(&p,rect.center(),Align2::CENTER_CENTER,label,w::font_semibold(16.0*s),
                    SpPalette::GREYNEUTRAL_11,(rect.width()-2.0*pad_x).max(1.0));
            }
        }
        let mut submit=None;
        let mut cancel=false;
        if let Some(ed)=v.editor.as_mut(){
            ed.painted=frame;ed.keyboard.field_rect=Some(l.field);
            let bounds=ctx.content_rect();
            let geometry=Id::new((
                s.to_bits(),
                ctx.pixels_per_point().to_bits(),
                [bounds.min,bounds.max,l.field.min,l.field.max].map(|p|(p.x.to_bits(),p.y.to_bits())),
            ));
            let touching=ctx.input(|i|i.pointer.any_down()||i.pointer.any_released()
                ||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})));
            let shown=PropertiesInputShown::observe(ed.keyboard_shown,geometry,frame,touching);
            ed.keyboard_shown=Some(shown);
            if !shown.ready||(shown.wait_pointer_up&&!touching){ctx.request_repaint();}
            let armed=stable&&!opened_now&&frame>ed.opened&&bounds.is_positive()&&shown.ready&&!shown.wait_pointer_up;
            let before=ed.draft.clone();
            let was_composing=ed.keyboard.composing();
            let had_popup=ed.keyboard.has_extended_popup();
            let mut osk_input=take_private_beta_osk(&ctx,Some(scope));
            let enter=take_enter(&ctx);
            if armed && !osk_input.back {
                osk::edit_alias_physical(&mut ed.keyboard,&mut ed.draft,&ctx,96);
            } else {
                discard_private_beta_events(&ctx);
                if !armed { ed.keyboard.discard_presses(); }
            }
            let editing=before!=ed.draft;
            let composing=ed.keyboard.composing();
            let has_pad_input=osk_input.dir.is_some()||osk_input.confirm||osk_input.back
                ||osk_input.x||osk_input.y||osk_input.lt||osk_input.rt
                ||osk_input.lb||osk_input.rb||osk_input.l3;
            let draw_input=if armed{
                if osk_input.back{
                    osk::OskInput{back:true,..Default::default()}
                }else if editing{
                    osk::OskInput::default()
                }else{
                    osk_input.confirm=osk_input.confirm&&osk_input.dir.is_none()&&!enter;
                    if enter&&composing{osk_input.rt=true;}
                    osk_input
                }
            }else{
                Default::default()
            };
            let mut overlay=ui.new_child(egui::UiBuilder::new().id_salt(field.with("osk")).max_rect(bounds));
            overlay.set_clip_rect(bounds);
            let actions=osk::draw_bounded_overlay(&mut ed.keyboard,&ed.draft,96,
                &overlay,frame_theme,s,bounds,now,search_label,draw_input);
            if !armed{ed.keyboard.discard_presses();}
            if armed{
                if enter&&!was_composing&&!composing&&!had_popup&&!editing&&!has_pad_input{
                    submit=Some(ed.draft.clone());
                }
                let out=actions.apply(&mut ed.keyboard,&mut ed.draft,true);
                if out.hide{cancel=true;}
                if out.submitted && !out.rejected_word{submit=Some(ed.draft.clone());}
            }
        }
        if cancel||submit.is_some(){
            if !cancel{if let Some(text)=submit{v.query=text;reanchor=true;}}
            v.editor=None;finish_private_beta_editor_back(bp,&ctx,field);
            bp.focus.retire_drawer_pointer_for_repaint();blocked=true;
        }else if let Some(ed)=v.editor.as_ref(){publish(&ctx,&h,scope,ed);blocked=true;}
        *y=l.bottom;
    }
    if !controls_visible {
        retire_dlc_payload_input(&ctx,clear_id);
        retire_dlc_payload_input(&ctx,sort_id);
    }
    let indices=v.cache.project(rows,sizes,&v.query,v.sort);
    let status=dlc_filter::status(loaded,rows.len(),indices.len());
    let mut next_focus = None;
    // A passive committed-search miss can be as temporary as a verified
    // empty catalog. Park the last painted child on its actual fallback
    // (Search or the rail), not on a rank or an old input gesture.
    if stable && (indices.is_empty() || v.empty_return.is_some()) {
        let current = bp.focus.current;
        let contact_or_navigation = ui.input(|i| {
            i.pointer.any_down() || i.pointer.any_released()
                || i.smooth_scroll_delta != Vec2::ZERO
                || i.raw.events.iter().any(|event| matches!(event,
                    egui::Event::Touch { .. } | egui::Event::Key { .. }
                    | egui::Event::MouseWheel { .. } | egui::Event::PointerButton { .. }))
        }) || bp.focus.by_pointer || bp.focus.last_dir.is_some() || controller_confirm;
        let exposed = property_view_clear(bp, ui, app, false)
            && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open() && bp.active;
        if !loaded || !rows_actionable || review || blocked || !exposed
            || v.editor.is_some() || contact_or_navigation || manual_scroll || reanchor
            || (controls_visible && !clear)
        {
            v.empty_return = None;
        } else if indices.is_empty() {
            if let Some(waypoint) = v.painted_order.take().and_then(|painted|
                EmptyReturn::park(painted, (frame, v.sort, &v.query), app,
                    current, fallback, !controls_visible))
            {
                v.empty_return = Some(waypoint);
            }
            if let Some(waypoint) = &mut v.empty_return {
                if waypoint.fallback != fallback {
                    // A verified refresh can move between a committed-search
                    // miss and an empty catalog. Transfer only the passive
                    // waypoint, never focus obtained from another control.
                    if clear && current == Some(waypoint.fallback) {
                        waypoint.fallback = fallback;
                        next_focus = Some(fallback);
                    } else {
                        v.empty_return = None;
                    }
                } else if current != Some(fallback) {
                    if current == Some(dlc_payload_row_id(app, waypoint.painted.child)) {
                        next_focus = Some(fallback);
                    } else {
                        v.empty_return = None;
                    }
                }
            }
        } else if !clear || v.empty_return.as_ref().is_some_and(|waypoint|
            current != Some(waypoint.fallback)) {
            v.empty_return = None;
        }
    }
    if sort_activated {
        // Sorting does not transfer either the current focus or the remembered selection.
    } else if reanchor {
        // A committed search or clear explicitly returns to the retained child.
        let anchor_target = dlc_filter::restore_anchor(v.anchor, rows, &indices);
        if rows_actionable {
            v.suspended_child = None;
            next_focus = Some(anchor_target.map(|child| dlc_payload_row_id(app, child)).unwrap_or(field));
        } else {
            v.suspended_child = (transient_lock && !manual_scroll).then_some(anchor_target).flatten();
            next_focus = Some(field);
        }
    } else if !stable {
        // Discarded/repeated layout passes cannot acquire a restoration.
    } else if review || v.editor.is_some() {
        v.suspended_child = None;
    } else if !clear {
        // Focus loss or a temporary cover pauses restoration without dropping
        // a suspended selection waiting on a transient download lock.
    } else if let Some(child) = focused {
        let visible_child = dlc_filter::restore_anchor(Some(child), rows, &indices);
        if !rows_actionable || visible_child.is_none() {
            // Only a known, still-present child behind a temporary busy gate
            // can be restored. Removal, an unverified copy, and complete loss
            // of the catalog go to a real control or the tab.
            v.suspended_child = (transient_lock && !manual_scroll).then_some(visible_child).flatten();
            next_focus = Some(if controls_visible { field } else { GamePropertiesTab::Dlc.id() });
        }
    } else if let Some(child) = v.suspended_child {
        let (new_pointer, contact) = ui.input(|i| (
            i.pointer.primary_pressed(),
            i.pointer.primary_down() || i.pointer.primary_released(),
        ));
        let keep = interactive && (transient_lock || rows_actionable)
            && bp.focus.current == Some(field) && !bp.focus.moved
            && bp.focus.last_dir.is_none() && !new_pointer
            && dlc_filter::restore_anchor(Some(child), rows, &indices).is_some();
        // The old finger may still be down when work finishes. Do not use its
        // release for the restored row, and do not discard the selection on
        // that release: wait for a neutral frame instead.
        if !keep { v.suspended_child = None; }
        if keep && rows_actionable && !blocked && !contact {
            v.suspended_child = None;
            next_focus = Some(dlc_payload_row_id(app, child));
        }
    }
    if let Some(target) = next_focus {
        restore_focus(bp,&ctx,target);
        blocked = true;
    }
    let identity=Id::new((scope,&v.query,v.sort,indices.as_ref(),v.cache.presented_rows(),
        loaded,s.to_bits(),ctx.pixels_per_point().to_bits()));
    Projection{indices,status,blocked,identity}
}


// Take the immediately preceding, fully visible controller row only once.
pub(super) struct PassiveReflow {
    target: Id,
    rank_changed: bool,
    geometry: RowGeometry,
    empty_fallback: Option<Id>,
}

pub(super) fn take_passive_reflow(
    ctx: &egui::Context, bp: &BigPicture, app: AppId, copy: Option<Id>,
    rows: &[(AppId, String)], indices: &[usize],
) -> Option<PassiveReflow> {
    let frame = ctx.cumulative_frame_nr();
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
    let h = handle(ctx);
    let mut v = h.lock().unwrap_or_else(|e| e.into_inner());
    if indices.is_empty() { return None; }
    if let Some(waypoint) = v.empty_return.take() {
        // The draw caller independently withholds the verified copy on
        // manual scroll, a contact, or a non-interactive presentation.
        if !bp.focus.by_pointer && !bp.focus.moved && bp.focus.last_dir.is_none() {
            if let Some(child) = waypoint.returning_child(copy, v.sort, &v.query,
                bp.focus.current, rows, indices)
            {
                return Some(PassiveReflow {
                    target: dlc_payload_row_id(app, child),
                    rank_changed: false,
                    geometry: waypoint.painted.geometry,
                    empty_fallback: Some(waypoint.fallback),
                });
            }
        }
    }
    let previous = v.painted_order.take()?;
    if !previous.remains_current(copy, frame, v.sort, &v.query) || v.editor.is_some()
        || bp.focus.by_pointer || bp.focus.moved || bp.focus.last_dir.is_some() { return None; }
    let target = dlc_payload_row_id(app, previous.child);
    if bp.focus.current != Some(target) { return None; }
    let rank = unique_child_rank(rows, indices, previous.child)?;
    Some(PassiveReflow {
        target, rank_changed: rank != previous.index, geometry: previous.geometry,
        empty_fallback: None,
    })
}

impl PassiveReflow {
    // Called at the actual measured row, before either offscreen registration
    // or the toggle. Never scroll an already visible row or select by rank.
    pub(super) fn protect(&self, ctx: &egui::Context, bp: &mut BigPicture, target: Id,
        row: Rect, clip: Rect, page_top: f32) -> bool {
        let from = self.empty_fallback.unwrap_or(target);
        if target != self.target || bp.focus.current != Some(from) || bp.focus.by_pointer
            || bp.focus.moved || bp.focus.last_dir.is_some() { return false; }
        if self.empty_fallback.is_some() {
            if !row.is_finite() || !clip.is_finite() || !row.is_positive() || !clip.is_positive()
                || row.height() > clip.height() || row.left() < clip.left() || row.right() > clip.right()
            {
                return false;
            }
            restore_focus(bp, ctx, target);
            // Request root scroll only if this exact fitting row needs it.
            bp.focus.moved = !complete_row_clip(row, clip);
            return true;
        }
        if self.geometry.needs_reveal(self.rank_changed, row, clip, page_top) {
            restore_focus(bp, ctx, target);
            return true;
        }
        if self.rank_changed {
            // Order still changed. Fence its old input even without scrolling.
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
        self.rank_changed
    }
}

// Observe the actual row after painting: a touch can change focus during
// registration, after the projection was built.
#[allow(clippy::too_many_arguments)]
pub(super) fn remember_painted_child(ctx:&egui::Context,bp:&BigPicture,app:AppId,
    owner:Option<model::SteamId>,epoch:u64,rows:&[(AppId,String)],indices:&[usize],
    blocked: bool, copy: Option<Id>, clip: Rect, page_top: f32) {
    if blocked || ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    let Some(scope) = binding(bp,owner,epoch) else { return; };
    let h = handle(ctx);
    let mut v = h.lock().unwrap_or_else(|e| e.into_inner());
    if v.scope != Some(scope) || v.editor.is_some()
        || private_beta_input_fenced(ctx) || !crate::bigpicture::handoff::focused(ctx)
    {
        return;
    }
    v.focused_child = indices.iter().filter_map(|&i| rows.get(i)).map(|row| row.0)
        .find(|&child| bp.focus.current == Some(dlc_payload_row_id(app,child)));
    if v.focused_child.is_some() { v.anchor = v.focused_child; }

    let frame = ctx.cumulative_frame_nr();
    v.painted_order = copy.zip(v.focused_child)
        .filter(|_| !bp.focus.by_pointer)
        .and_then(|(copy, child)| {
            let (row, place) = bp.focus.focused()?;
            if place != Place::Page || !complete_row_clip(row, clip) { return None; }
            let index = unique_child_rank(rows, indices, child)?;
            let geometry = RowGeometry::measured(row, clip, page_top);
            Some(PaintedOrder { frame, copy, sort: v.sort, query: v.query.clone(), child, index, geometry })
        });
}

#[cfg(test)]
#[test]
fn m34d_passive_name_rank_receipt_preserves_exact_child_and_boundaries() {
    let selected = 201;
    let copy = Id::new(7u32);
    let query = "Pack";
    for sort in [Sort::NameAsc, Sort::NameDesc] {
        let mut rows = vec![(selected, "Pack 000".to_owned()), (202, "Pack 500".to_owned()),
            (203, "Pack 500".to_owned()), (204, "Other".to_owned())];
        let (front, end) = if sort == Sort::NameAsc { ("Pack 000", "Pack 999") }
            else { ("Pack 999", "Pack 000") };
        rows[0].1 = front.to_owned();
        let mut projection = dlc_filter::ProjectionCache::default();
        let before = projection.project(&rows, &[], query, sort);
        let index = unique_child_rank(&rows, &before, selected).unwrap();
        assert_eq!(index, 0);
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 180.0));
        let row = Rect::from_min_size(pos2(0.0, 110.0), vec2(360.0, 60.0));
        let geometry = RowGeometry::measured(row, clip, -40.0);
        let receipt = PaintedOrder { copy, frame: 20, sort, query: query.to_owned(),
            child: selected, index, geometry };
        rows[0].1 = end.to_owned();
        let after = projection.project(&rows, &[], query, sort);
        assert!(receipt.remains_current(Some(copy), 21, sort, query));
        assert_eq!(unique_child_rank(&rows, &after, receipt.child), Some(2));
        assert_eq!(after.iter().map(|&i| rows[i].0).collect::<Vec<_>>(), [202, 203, 201]);
        assert!(!receipt.remains_current(Some(Id::new(8u32)), 21, sort, query));
        assert!(!receipt.remains_current(None, 21, sort, query));
        assert!(!receipt.remains_current(Some(copy), 22, sort, query));
        assert!(!receipt.remains_current(Some(copy), 21, sort.next(), query));
        assert!(!receipt.remains_current(Some(copy), 21, sort, "500"));
        rows[0].1 = "Outside".to_owned();
        let filtered = projection.project(&rows, &[], query, sort);
        assert_eq!(unique_child_rank(&rows, &filtered, receipt.child), None);
        rows[0].1 = front.to_owned();
        rows.push((selected, end.to_owned()));
        let duplicate = projection.project(&rows, &[], query, sort);
        assert_eq!(unique_child_rank(&rows, &duplicate, receipt.child), None);
        rows.pop();
        let returned = projection.project(&rows, &[], query, sort);
        assert_eq!(unique_child_rank(&rows, &returned, receipt.child), Some(receipt.index));
        // Same rank after a larger preceding title or shorter viewport. An
        // equal translation of both row and page is scrolling, not reflow.
        let down = vec2(0.0, 80.0);
        assert!(geometry.needs_reveal(false, row.translate(down), clip, -40.0));
        assert!(!geometry.needs_reveal(false, row.translate(down), clip, 40.0));
        assert!(!geometry.needs_reveal(true, row, clip, -40.0));
        let short = Rect::from_min_size(clip.min, vec2(clip.width(), 100.0));
        assert!(geometry.needs_reveal(false, row, short, -40.0));
    }
}

#[cfg(test)]
#[test]
fn w53_m47f_dlc_disk_refresh_cannot_restore_a_same_title_replacement() {
    let parent = 42;
    let selected = 90;
    let peer = 91;
    let replacement = 92;
    let long: String = "\u{6269}\u{5c55} \u{00e9}dition ".repeat(17);
    let query = "\u{6269}\u{5c55}";
    let rows = [(selected, long.clone()), (peer, long.clone())];
    let sort = Sort::DiskDesc;
    let copy = Id::new("m47f-copy");
    let fallback = Id::new("m47f-search");
    let target = dlc_payload_row_id(parent, selected);
    let mut projection = dlc_filter::ProjectionCache::default();

    let before = projection.project(&rows, &[Some(4096), None], query, sort);
    assert_eq!(before.as_ref(), [0, 1]);
    let before_signature = projection.presented_rows();
    let old_clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    let old_row = Rect::from_min_size(pos2(0.0, 210.0), vec2(640.0, 70.0));
    let parked = EmptyReturn::park(PaintedOrder {
        frame: 9, copy, sort, query: query.into(), child: selected, index: 0,
        geometry: RowGeometry::measured(old_row, old_clip, 0.0),
    }, (10, sort, query), parent, Some(target), fallback, false).unwrap();
    let misses = projection.project(&[(selected, "Renamed".into())], &[], query, sort);
    assert!(misses.is_empty());
    assert_eq!(dlc_filter::status(true, 1, misses.len()), Status::NoMatch);

    let refreshed = projection.project(&rows, &[Some(4096), Some(8192)], query, sort);
    assert_eq!(unique_child_rank(&rows, &refreshed, selected), Some(1));
    assert_ne!(projection.presented_rows(), before_signature);
    assert_eq!(parked.returning_child(Some(copy), sort, query, Some(fallback), &rows, &refreshed),
        Some(selected));

    let small_clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(380.0, 265.0));
    let wrapped = Rect::from_min_size(pos2(0.0, 210.0), vec2(380.0, 100.0));
    assert!(parked.painted.geometry.needs_reveal(false, wrapped, small_clip, 0.0));
    assert!(!complete_row_clip(wrapped, small_clip));
    let too_tall = Rect::from_min_size(wrapped.min, vec2(380.0, 300.0));
    assert!(!parked.painted.geometry.needs_reveal(true, too_tall, small_clip, 0.0));

    let replaced = [(replacement, long.clone()), (peer, long.clone())];
    let substituted = projection.project(&replaced, &[Some(4096), Some(8192)], query, sort);
    assert_eq!(substituted.as_ref(), refreshed.as_ref(), "same numeric ranks");
    assert_eq!(parked.returning_child(Some(copy), sort, query, Some(fallback), &replaced, &substituted),
        None, "same title and rank cannot impersonate the old child");
    let duplicate = [(selected, long.clone()), (selected, long)];
    let ambiguous = projection.project(&duplicate, &[], query, sort);
    assert_eq!(parked.returning_child(Some(copy), sort, query, Some(fallback), &duplicate, &ambiguous),
        None, "ambiguous exact IDs refuse restoration");
}

#[cfg(test)]
pub(super) fn set_committed_name_order_for_fixture(ctx: &egui::Context, query: &str, sort: Sort) {
    let h = handle(ctx);
    let mut view = h.lock().unwrap_or_else(|e| e.into_inner());
    view.query = query.into();
    view.sort = sort;
}

#[cfg(test)]
pub(super) fn set_disk_sort_for_fixture(ctx: &egui::Context) {
    handle(ctx).lock().unwrap_or_else(|e| e.into_inner()).sort = Sort::DiskDesc;
}

#[cfg(test)]
pub(super) fn exercise_fixture(app:&mut crate::app::SteamApp,parent:AppId,child:AppId,sibling:AppId){
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use model::DownloadPhase;
    let owner=app.state.steam_id;
    let deep=catalog(&app.state,parent).and_then(|rows|rows.last().map(|r|r.0))
        .filter(|&id|id!=child).unwrap_or(sibling);
    let enter_key=|pressed|egui::Event::Key{key:egui::Key::Enter,physical_key:Some(egui::Key::Enter),pressed,repeat:false,modifiers:egui::Modifiers::NONE};
    for base_scale in [1.0,1.5]{
        let ctx=egui::Context::default();
        // Both tick entry points feed the same renderer for this Context.
        let textures = std::cell::RefCell::new(crate::test_textures::FrameTextures::default());
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,900.0));
        paint::set_reduced_motion_ctx(&ctx,true);
        let view=screen.shrink2(vec2(0.0,48.0));
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open(Page::GameManage(parent),0.0);
        let tick_full=|app:&mut crate::app::SteamApp,bp:&mut BigPicture,scale:f32,focused:bool,accept:bool,back:bool,events:Vec<egui::Event>,stick_scroll:f32|{
            let now=1.0+ctx.cumulative_frame_nr() as f64/60.0;
            let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(now),focused,events,..Default::default()};
            let vp=raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            vp.focused=Some(focused);
            vp.native_pixels_per_point=Some(scale);
            let mut out = ctx.run_ui(raw,|ui|{
                let editing=prepare_private_beta_input(bp,ui.ctx(),Some(owner),app.state.launch_epoch,true);
                if back{
                    assert!(consume_private_beta_editor_back(bp,ui.ctx(),Some(owner),app.state.launch_epoch));
                }else if editing{route_private_beta_edges(ui.ctx(),None,false);}
                bp.focus.begin(ui,None,accept&&!editing&&!back);
                let mut actions=Vec::new();
                let mut f=Frame{app:&mut *app,actions:&mut actions,t:ui::Theme::default(),s:scale,view,pad:24.0,now,
                    x:false,y:false,lb:false,rb:false,lt:false,rt:false,start:false,stick_scroll};
                manage::page(bp,ui,&mut f,view.top(),parent);
                let preferred=bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                bp.focus.end(&[preferred],preferred);
                assert!(actions.is_empty());
            });
            textures.borrow_mut().finish(&mut out);
        };
        let tick=|app:&mut crate::app::SteamApp,bp:&mut BigPicture,accept:bool,back:bool,events:Vec<egui::Event>|{
            tick_full(app,bp,base_scale,true,accept,back,events,0.0);
        };
        tick(app,&mut bp,false,false,vec![]);
        bp.manage.property_tab=GamePropertiesTab::Dlc;
        bp.focus.current=Some(dlc_payload_row_id(parent,child));
        tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,false,false,vec![]);
        let scope=binding(&bp,Some(owner),app.state.launch_epoch).unwrap();
        let field=field_id(scope);
        assert!(bp.focus.exists(field)&&bp.focus.exists(dlc_payload_row_id(parent,sibling)));
        let before=bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone()));
        bp.focus.current=Some(field);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,true,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some());
        tick(app,&mut bp,false,false,vec![egui::Event::Text(child.to_string())]);
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,child.to_string());
        tick(app,&mut bp,false,false,vec![enter_key(true)]);
        tick(app,&mut bp,false,false,vec![enter_key(false)]);
        assert_eq!(handle(&ctx).lock().unwrap().query,child.to_string());
        assert!(bp.focus.exists(dlc_payload_row_id(parent,child)));
        assert!(!bp.focus.exists(dlc_payload_row_id(parent,sibling)));
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());
        // Reopen the same field; B cancels only the unpublished text and
        // restores the exact opener, not the parent Properties page.
        bp.focus.current=Some(field);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![egui::Event::Text("0".into())]);
        tick(app,&mut bp,false,true,vec![]);
        assert_eq!(bp.page(),Page::GameManage(parent));
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(handle(&ctx).lock().unwrap().query,child.to_string());
        assert!(handle(&ctx).lock().unwrap().editor.is_none());
        // The production controls must keep Sort focused through all three modes.
        let sort=field.with("sort");
        bp.focus.current=Some(sort);
        for expected in [Sort::NameDesc,Sort::DiskDesc,Sort::NameAsc] {
            tick(app,&mut bp,false,false,vec![]);
            tick(app,&mut bp,false,false,vec![]);
            tick(app,&mut bp,true,false,vec![]);
            let h=handle(&ctx);
            let v=h.lock().unwrap();
            assert_eq!(v.sort,expected);
            assert_eq!(v.anchor,Some(child));
            assert!(v.editor.is_none()&&!bp.osk_open());
            assert_eq!(bp.focus.current,Some(sort));
            assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        }
        // Actual touch down/release in the visible Clear row is display only.
        let clear=field.with("clear");bp.focus.current=Some(clear);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        let pos=bp.focus.focused().expect("clear row is registered").0.center();
        let pointer=|pressed|egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let touch=|phase|egui::Event::Touch{device_id:egui::TouchDeviceId(7),id:egui::TouchId(8),phase,pos,force:None};
        tick(app,&mut bp,false,false,vec![egui::Event::PointerMoved(pos),touch(egui::TouchPhase::Start),pointer(true)]);
        tick(app,&mut bp,false,false,vec![touch(egui::TouchPhase::End),pointer(false)]);
        tick(app,&mut bp,false,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        assert!(bp.focus.exists(dlc_payload_row_id(parent,sibling)));
        assert_eq!(bp.focus.current,Some(dlc_payload_row_id(parent,child)));
        bp.focus.current=Some(sort);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        assert_eq!(handle(&ctx).lock().unwrap().sort,Sort::NameDesc);
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());

        // Select a non-first item deep in the long list. Opening OSK and losing
        // window focus must cancel unpublished text without clobbering the opener,
        // losing the anchored row, or toggling any DLC checkbox.
        let deep_row=dlc_payload_row_id(parent,deep);
        bp.focus.current=Some(deep_row);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep));
        bp.focus.current=Some(field);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,true,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some());
        tick(app,&mut bp,false,false,vec![egui::Event::Text("draft".into())]);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep),"OSK frames must not overwrite anchor with first row");
        tick_full(app,&mut bp,base_scale,false,true,false,vec![egui::Event::Text("!".into()),enter_key(true),egui::Event::WindowFocused(false)],0.0);
        assert!(handle(&ctx).lock().unwrap().editor.is_none(),"focus loss cancels OSK");
        assert!(handle(&ctx).lock().unwrap().query.is_empty(),"focus loss discards unpublished draft");
        assert_eq!(bp.focus.current,Some(field),"focus loss keeps Search opener");
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep),"focus loss preserves anchored row");
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep));

        // No-match query -> B-cancel inside OSK -> Clear returns to the long list
        // at the exact previously anchored row with zero checkbox mutations.
        tick(app,&mut bp,true,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"search reopens cleanly after focus loss");
        tick(app,&mut bp,false,false,vec![egui::Event::Text("no-such-dlc-xyz".into())]);
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"no-such-dlc-xyz");
        tick(app,&mut bp,false,false,vec![enter_key(true)]);
        tick(app,&mut bp,false,false,vec![enter_key(false)]);
        assert_eq!(handle(&ctx).lock().unwrap().query,"no-such-dlc-xyz");
        assert!(!bp.focus.exists(deep_row));
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep));
        tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![egui::Event::Text("2".into())]);
        tick(app,&mut bp,false,true,vec![]);
        assert_eq!(bp.page(),Page::GameManage(parent));
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(handle(&ctx).lock().unwrap().query,"no-such-dlc-xyz");
        bp.focus.current=Some(clear);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        assert!(bp.focus.exists(deep_row)&&bp.focus.exists(dlc_payload_row_id(parent,child)));
        assert_eq!(bp.focus.current,Some(deep_row),"Clear restores anchored row in long list");
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());

        // Screen scale change mid-OSK disarms the reflow frame so stray text/Enter
        // cannot corrupt or prematurely submit the draft; held repeat Enter stays
        // rejected until release, and a fresh Enter on the settled frame submits.
        let other_scale=if base_scale>1.25{1.0}else{1.5};
        bp.focus.current=Some(field);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![egui::Event::Text(deep.to_string())]);
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,deep.to_string());
        tick_full(app,&mut bp,other_scale,true,false,false,vec![egui::Event::Text("9".into()),enter_key(true)],0.0);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"scale change keeps OSK open while disarming reflow frame");
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,deep.to_string());
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep));
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(true)],0.0);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"held Enter auto-repeat must not submit after reflow");
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,deep.to_string());
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(false)],0.0);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"Enter release alone must not submit");
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(true)],0.0);
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(false)],0.0);
        assert_eq!(handle(&ctx).lock().unwrap().query,deep.to_string());
        assert_eq!(bp.focus.current,Some(deep_row));
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        bp.focus.current=Some(clear);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(deep_row));

        // Downloading read-only -> available while filtering/clearing preserves the
        // anchored row and never toggles a checkbox on the release transition frame.
        let old_download=app.state.downloads.insert(parent,model::DownloadStatus{
            app_id:parent,phase:DownloadPhase::Downloading,downloaded:50,download_total:100,
            disk_done:50,disk_total:100,..Default::default()
        });
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(field));
        assert!(!bp.focus.exists(deep_row));
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![egui::Event::Text(deep.to_string())]);
        tick(app,&mut bp,false,false,vec![enter_key(true)]);
        tick(app,&mut bp,false,false,vec![enter_key(false)]);
        assert_eq!(handle(&ctx).lock().unwrap().query,deep.to_string());
        assert_eq!(bp.focus.current,Some(field));
        app.state.downloads.get_mut(&parent).unwrap().phase=DownloadPhase::Done;
        tick(app,&mut bp,false,false,vec![touch(egui::TouchPhase::End),pointer(false)]);
        assert_eq!(bp.focus.current,Some(field),"pointer release on download-done transition must not refocus or toggle");
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(deep_row),"neutral frame after download restores anchored DLC row");
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());
        // A manual scroll owns the filtered viewport. It must cancel not
        // only the current unlock-frame return, but any deferred neutral
        // return; it may not destroy the exact child used by explicit Clear.
        for scroll_frame in 0..3 {
            app.state.downloads.get_mut(&parent).unwrap().phase=DownloadPhase::Downloading;
            tick_full(app,&mut bp,base_scale,true,false,false,vec![],
                if scroll_frame==0 { -1.0 } else { 0.0 });
            assert_eq!(bp.focus.current,Some(field));
            assert_eq!(handle(&ctx).lock().unwrap().suspended_child,
                if scroll_frame==0 { None } else { Some(deep) });
            tick_full(app,&mut bp,base_scale,true,false,false,vec![],
                if scroll_frame==1 { -1.0 } else { 0.0 });
            app.state.downloads.get_mut(&parent).unwrap().phase=DownloadPhase::Done;
            tick_full(app,&mut bp,base_scale,true,false,false,vec![],
                if scroll_frame==2 { -1.0 } else { 0.0 });
            tick(app,&mut bp,false,false,vec![]);
            assert_eq!(bp.focus.current,Some(field),"manual scroll must win over download focus restoration");
            {
                let h=handle(&ctx);
                let v=h.lock().unwrap();
                assert_eq!(v.suspended_child,None);
                assert_eq!(v.anchor,Some(deep));
                assert_eq!(v.query,deep.to_string());
            }
            assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
            assert!(bp.manage.dlc_plan.is_none());
            // Re-select exactly this child to exercise the next transition.
            bp.focus.current=Some(deep_row);
            tick(app,&mut bp,false,false,vec![]);
        }
        app.state.downloads.remove(&parent);
        if let Some(prev)=old_download{app.state.downloads.insert(parent,prev);}
        bp.focus.current=Some(clear);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![]);

        // The child disappears while the host owns focus and Properties cannot
        // register input. The host then returns the saved row ID, with a fresh A.
        let old_row = dlc_payload_row_id(parent, child);
        bp.focus.current = Some(old_row);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(handle(&ctx).lock().unwrap().focused_child,Some(child));
        bp.focus.current=Some(chrome::top_search_id());
        tick_full(app,&mut bp,base_scale,false,false,false,vec![],0.0);
        let removed = app.state.apps.as_mut().unwrap().remove(&child).unwrap();
        tick_full(app,&mut bp,base_scale,false,false,false,vec![],0.0);
        assert_eq!(handle(&ctx).lock().unwrap().focused_child,Some(child));
        bp.focus.current=Some(old_row);
        tick(app,&mut bp,true,false,vec![]);
        assert!(!bp.focus.exists(old_row));
        assert_eq!(bp.focus.current,Some(field));
        assert!(bp.focus.exists(dlc_payload_row_id(parent,sibling)));
        assert!(handle(&ctx).lock().unwrap().editor.is_none());
        assert!(!bp.osk_open());
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());
        app.state.apps.as_mut().unwrap().insert(child,removed);
        tick(app,&mut bp,false,false,vec![]);
        assert_eq!(bp.focus.current,Some(field), "the removed child must not re-steal focus");

        // Leaving the DLC tab while the search OSK is open closes the editor
        // and discards its unpublished draft before returning.
        tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some());
        tick(app,&mut bp,false,false,vec![egui::Event::Text("tab-leave-draft".into())]);
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"tab-leave-draft");
        bp.manage.property_tab=GamePropertiesTab::General;
        tick(app,&mut bp,false,false,vec![egui::Event::Text("x".into()),enter_key(true),enter_key(false)]);
        assert!(handle(&ctx).lock().unwrap().editor.is_none(),"leaving DLC tab closes search OSK");
        assert!(handle(&ctx).lock().unwrap().query.is_empty(),"leaving DLC tab discards unpublished draft");
        bp.manage.property_tab=GamePropertiesTab::Dlc;
        bp.focus.current=Some(field);
        tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"search reopens after returning to DLC tab");
        assert!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft.is_empty(),"reopened draft starts from committed query");
        tick(app,&mut bp,false,true,vec![]);
        assert!(handle(&ctx).lock().unwrap().editor.is_none());
        assert_eq!(bp.focus.current,Some(field));
        assert_eq!(bp.manage.dlc_draft.as_ref().map(|d|(d.enabled.clone(),d.disabled.clone())),before);
        assert!(bp.manage.dlc_plan.is_none());
    }
}

#[cfg(test)]
mod tests{
    use super::*;

    #[test]
    fn w53_m43f_dlc_same_rank_replacement_retires_touch_at_150_percent() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 840.0));
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        let app = 42;
        let child = 101;
        bp.open(Page::GameManage(app), 0.0);
        bp.manage.property_tab = GamePropertiesTab::Dlc;
        let row_id = dlc_payload_row_id(app, child);
        let field = field_id(binding(&bp, Some(7), 1).unwrap());
        bp.focus.current = Some(row_id);
        let lang = i18n::Lang::SimplifiedChinese;
        let scale = 1.5;
        let mut rows = [
            (child, "\u{6269}\u{5c55}\u{4e00}".repeat(24)),
            (102, "\u{6269}\u{5c55}\u{4e8c}".repeat(24)),
        ];
        let step = |bp: &mut BigPicture, rows: &[(AppId, String)],
                    events: Vec<egui::Event>, textures: &mut crate::test_textures::FrameTextures| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now),
                focused: true, events, ..Default::default() };
            let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            viewport.focused = Some(true);
            viewport.native_pixels_per_point = Some(scale);
            let mut result = None;
            let mut out = ctx.run_ui(raw, |ui| {
                bp.focus.begin(ui, None, false);
                let clip = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
                let mut y = 72.0;
                let clear = controls_measured(ui.painter(), 24.0, y, 910.0, lang, scale).clear;
                let projected = draw_inner(bp, ui, 1, &ui::Theme::default(), now, lang, app,
                    Some(7), true, rows, &[], false, true, true, false,
                    clip, 24.0, &mut y, 910.0, scale, false);
                let mut rect = None;
                let mut toggled = false;
                if let Some((_, title)) = projected.indices.iter().filter_map(|&i| rows.get(i))
                    .find(|row| row.0 == child)
                {
                    let layout = dlc_fitting_row_layout(ui.painter(), 910.0, 66.0, title,
                        None, true, scale, clip.height());
                    let row = Rect::from_min_size(pos2(24.0, y), vec2(910.0, layout.height));
                    rect = Some(row);
                    let scope = (!projected.blocked).then_some(projected.identity.with(row_id));
                    toggled = guarded_complete_property_row(ui, &mut bp.focus, row_id, row, clip,
                        scope, |ui, focus| paint_dlc_toggle_row(ui, focus, row_id, row, clip,
                            title, None, &layout, Some(false), true, true, scale));
                }
                let preferred = bp.preferred.unwrap_or(field);
                bp.focus.end(&[preferred], preferred);
                result = Some((projected.identity, rect, clear, toggled));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        let touch = |pos, down| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(8),
                phase: if down { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos, force: None },
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: down,
                modifiers: egui::Modifiers::NONE },
        ];
        step(&mut bp, &rows, vec![], &mut textures);
        set_committed_name_order_for_fixture(&ctx, "\u{6269}\u{5c55}", Sort::NameAsc);
        step(&mut bp, &rows, vec![], &mut textures);
        let (original, rect, _, _) = step(&mut bp, &rows, vec![], &mut textures);
        let rect = rect.unwrap();
        assert!(complete_row_clip(rect, screen));
        let pos = rect.center();
        assert!(!step(&mut bp, &rows, touch(pos, true), &mut textures).3);

        // The retained first row, geometry and numeric indices do not move.
        // A matching peer replacement still retires the old release.
        rows[1].0 = 103;
        let (changed, same_rect, _, toggled) = step(&mut bp, &rows, touch(pos, false), &mut textures);
        assert_eq!(same_rect, Some(rect));
        assert_ne!(changed, original);
        assert!(!toggled);
        step(&mut bp, &rows, vec![], &mut textures);
        step(&mut bp, &rows, touch(pos, true), &mut textures);
        assert!(step(&mut bp, &rows, touch(pos, false), &mut textures).3);

        bp.focus.current = Some(row_id);
        step(&mut bp, &rows, vec![], &mut textures);
        rows[0].1 = "\u{65b0}\u{6807}\u{9898}".repeat(24);
        rows[1].1 = "\u{65b0}\u{6807}\u{9898}\u{4e8c}".repeat(24);
        let (_, hidden, clear, toggled) = step(&mut bp, &rows, vec![], &mut textures);
        assert!(hidden.is_none() && !toggled);
        assert_eq!(bp.focus.current, Some(field));
        step(&mut bp, &rows, vec![], &mut textures);
        step(&mut bp, &rows, touch(clear.center(), true), &mut textures);
        let (_, restored, _, toggled) = step(&mut bp, &rows, touch(clear.center(), false), &mut textures);
        assert!(restored.is_some() && !toggled);
        assert_eq!(bp.focus.current, Some(row_id));
    }



    #[test]
    fn w53_m48p_dlc_lock_entry_respects_manual_wheel_scroll() {
        let parent = 420;
        let child = 421;
        let owner = Some(7);
        let epoch = 2;
        let rows = [
            (child, "Pack Alpha Long ".repeat(20)),
            (422, "Pack Beta Long ".repeat(18)),
        ];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(980.0, 720.0));
        let clip = Rect::from_min_max(pos2(60.0, 30.0), pos2(920.0, 640.0));

        for wheel in [Vec2::ZERO, vec2(0.0, -72.0)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::GameManage(parent), 0.0);
            bp.manage.property_tab = GamePropertiesTab::Dlc;
            let scope = binding(&bp, owner, epoch).unwrap();
            let field = field_id(scope);
            let target = dlc_payload_row_id(parent, child);
            bp.focus.current = Some(target);
            {
                let h = handle(&ctx);
                let mut v = h.lock().unwrap();
                v.scope = Some(scope);
                v.query = "Pack".into();
                v.sort = Sort::DiskDesc;
            }
            for frame in 0..3 {
                let busy = frame == 1;
                let sizes = if frame < 2 { [Some(4096), Some(1024)] }
                    else { [Some(4096), Some(8192)] };
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(f64::from(frame) / 60.0),
                    focused: true, ..Default::default()
                };
                let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                viewport.focused = Some(true);
                viewport.native_pixels_per_point = Some(1.42);
                if busy {
                    raw.events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point, delta: wheel,
                        phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let mut out = ctx.run_ui(raw, |ui| {
                    bp.focus.begin(ui, None, false);
                    let mut y = 52.0;
                    let proj = draw_inner(&mut bp, ui, epoch, &ui::Theme::default(),
                        f64::from(frame) / 60.0, i18n::Lang::English, parent, owner,
                        true, &rows, &sizes, false, true, !busy, busy,
                        clip, 90.0, &mut y, 640.0, 1.5, false);
                    // Use current projection indices rather than assuming that
                    // the first presented row retains its former AppId.
                    if !busy {
                        for (rank, &index) in proj.indices.iter().enumerate() {
                            let id = dlc_payload_row_id(parent, rows[index].0);
                            let rect = Rect::from_min_size(pos2(90.0, y + rank as f32 * 84.0),
                                vec2(640.0, 72.0));
                            let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                            assert!(!hit.activated);
                        }
                    }
                    bp.focus.end(&[field], field);
                    assert_eq!(proj.status, Status::Available);
                    assert_eq!(proj.indices.as_ref(), if frame < 2 { &[0, 1] } else { &[1, 0] });
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let h = handle(&ctx);
                let v = h.lock().unwrap();
                assert_eq!(v.anchor, Some(child), "manual scroll must keep the explicit Clear anchor");
                assert_eq!(v.query, "Pack");
                if busy {
                    assert_eq!(bp.focus.current, Some(field));
                    assert!(!bp.focus.exists(target));
                    assert_eq!(v.suspended_child, (wheel == Vec2::ZERO).then_some(child),
                        "real wheel on the lock-entry frame must not arm deferred row restoration");
                }
                if frame == 2 {
                    assert_eq!(bp.focus.current, Some(if wheel == Vec2::ZERO { target } else { field }));
                    assert_eq!(v.suspended_child, None);
                }
            }
        }
    }

    #[test]
    fn w53_dlc_sort_cycles_without_a_child_or_during_download_lock() {
        let app=100;
        let rows=[(101,"Alpha".into()),(102,"Beta".into())];
        let sizes=[Some(100),Some(400)];
        for (lang,scale,actionable,locked) in [
            (i18n::Lang::English,1.0,true,false),
            (i18n::Lang::SimplifiedChinese,1.5,false,false),
            (i18n::Lang::English,1.5,false,true),
        ] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut bp=BigPicture::default();
            bp.open(Page::GameManage(app),0.0);
            bp.manage.property_tab=GamePropertiesTab::Dlc;
            let sort_id=field_id(binding(&bp,Some(7),2).unwrap()).with("sort");
            bp.focus.current=Some(sort_id);
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
            for expected in [Sort::NameDesc,Sort::DiskDesc,Sort::NameAsc] {
                for activate in [false,false,true] {
                    let now=1.0+ctx.cumulative_frame_nr() as f64/60.0;
                    let mut projection_blocked=false;
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),
                        focused:true,..Default::default()},|ui| {
                        bp.focus.begin(ui,None,activate);
                        let mut y=30.0;
                        let result=draw_inner(&mut bp,ui,2,&ui::Theme::default(),now,lang,app,Some(7),
                            true,&rows,&sizes,false,true,actionable,locked,screen,20.0,&mut y,1000.0,scale, false);
                        projection_blocked=result.blocked;
                        bp.focus.end(&[sort_id],sort_id);
                    });
                    textures.finish(&mut out);
                    if activate { assert!(projection_blocked); }
                }
                let h=handle(&ctx);
                let state=h.lock().unwrap();
                assert_eq!(state.sort,expected);
                assert_eq!(state.anchor,None);
                assert!(state.editor.is_none()&&!bp.osk_open());
                assert_eq!(bp.focus.current,Some(sort_id));
                assert!(bp.manage.dlc_draft.is_none()&&bp.manage.dlc_plan.is_none());
            }
        }
    }

    #[test]
    fn w53_m42d_dlc_loaded_empty_returns_to_exact_current_copy_child_only() {
        exercise_empty_dlc_return(false);
    }

    #[test]
    fn w53_m43q_dlc_late_filtered_results_restore_only_idle_exact_child() {
        exercise_empty_dlc_return(true);
    }

    #[test]
    fn w53_m53w_dlc_empty_presentation_change_keeps_exact_idle_child() {
        exercise_empty_dlc_return_route(false, true);
        exercise_empty_dlc_return_route(true, true);
    }

    fn exercise_empty_dlc_return(filtered: bool) {
        exercise_empty_dlc_return_route(filtered, false);
    }

    fn exercise_empty_dlc_return_route(filtered: bool, switch_empty_form: bool) {
        let parent = 120;
        let child = 121;
        let sibling = 122;
        let rail = GamePropertiesTab::Dlc.id();
        let target = dlc_payload_row_id(parent, child);
        let copy = Id::new("m42d-copy");
        for scale in [1.0, 1.5] {
            // Only an idle, current-copy fallback may restore the original child.
            for (loaded, returned_copy, stale_release, new_confirm, expected) in [
                (true, copy, false, false, true),
                (false, copy, false, false, false),
                (true, copy.with("changed"), false, false, false),
                (true, copy, true, false, false),
                (true, copy, false, true, false),
            ] {
                if (filtered && !loaded) || (!filtered && new_confirm)
                    || (switch_empty_form && (!loaded || stale_release)) { continue; }
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
                let clip = Rect::from_min_max(pos2(72.0, 32.0), pos2(1200.0, 550.0));
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::GameManage(parent), 0.0);
                bp.manage.property_tab = GamePropertiesTab::Dlc;
                bp.focus.current = Some(target);
                let scope = binding(&bp, Some(7), 2).unwrap();
                let first_fallback = if filtered { field_id(scope) } else { rail };
                let second_filtered = filtered ^ switch_empty_form;
                let fallback = if second_filtered { field_id(scope) } else { rail };
                if filtered || switch_empty_form {
                    let handle = handle(&ctx);
                    let mut v = handle.lock().unwrap();
                    v.scope = Some(scope);
                    v.query = "Pack".into();
                    v.sort = Sort::DiskDesc;
                }
                let initial = [(child, "Pack Alpha".to_owned()), (sibling, "Pack Beta".to_owned())];
                let hidden = [(child, "Renamed Alpha".to_owned()), (sibling, "Renamed Beta".to_owned())];
                let refreshed = [(sibling, "Pack Alpha".to_owned()), (child, "Pack Gamma".to_owned())];
                let sizes = [Some(4096), Some(1024)];
                let mut previous_seen = false;
                let mut retired_press = false;
                let mut activated = false;
                for frame in 0..4 {
                    let rows: &[(AppId, String)] = match frame {
                        0 => &initial,
                        1 if filtered => &hidden,
                        2 if second_filtered => &hidden,
                        1 | 2 => &[],
                        _ => &refreshed,
                    };
                    let pos = pos2(300.0, 220.0);
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen), time: Some(frame as f64 / 60.0),
                        focused: true, ..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                    if frame >= 2 && stale_release {
                        let down = frame == 2;
                        raw.events.push(egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(9),
                            phase: if down { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                            pos, force: None,
                        });
                        raw.events.push(egui::Event::PointerButton {
                            pos, button: egui::PointerButton::Primary, pressed: down,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    let mut out = ctx.run_ui(raw, |ui| {
                        bp.focus.begin(ui, None, frame == 3 && new_confirm);
                        let mut y = 50.0;
                        let projection = draw_inner(&mut bp, ui, 2, &ui::Theme::default(),
                            frame as f64 / 60.0, i18n::Lang::English, parent, Some(7),
                            !rows.is_empty() || loaded, rows, &sizes, false, true,
                            !rows.is_empty() || loaded, false, clip, 80.0, &mut y, 820.0, scale, false);
                        let witness = if frame == 0 { copy } else { returned_copy };
                        let reflow = take_passive_reflow(ui.ctx(), &bp, parent,
                            Some(witness), rows, &projection.indices);
                        for (rank, &index) in projection.indices.iter().enumerate() {
                            let id = dlc_payload_row_id(parent, rows[index].0);
                            let top = if frame == 3 && rank == 1 { clip.bottom() + 15.0 }
                                else { 210.0 + rank as f32 * 76.0 * scale };
                            let rect = Rect::from_min_size(pos2(80.0,top), vec2(820.0,48.0 * scale));
                            retired_press |= reflow.as_ref().is_some_and(|a|
                                a.protect(ui.ctx(), &mut bp, id, rect, clip, 32.0));
                            if clip.intersects(rect) {
                                activated |= guarded_complete_property_row(ui, &mut bp.focus, id,
                                    rect, clip, (!projection.blocked && !retired_press)
                                        .then_some(projection.identity.with(id)),
                                    |ui, focus| focus.item(ui, id, rect, clip, Place::Page).activated);
                            } else {
                                bp.focus.item(ui, id, rect, Rect::NOTHING, Place::Page);
                            }
                        }
                        if frame == 0 {
                            remember_painted_child(ui.ctx(), &bp, parent, Some(7), 2,
                                rows, &projection.indices, false, Some(copy), clip, 32.0);
                            previous_seen = handle(ui.ctx()).lock().is_ok_and(|v| v.painted_order.is_some());
                        }
                        if (frame == 1 && !filtered) || (frame == 2 && !second_filtered) {
                            // Real empty-pane fallback: no body selection is drawn.
                            bp.focus.item(ui, rail, Rect::from_min_size(pos2(2.0, 70.0), vec2(50.0, 48.0)),
                                screen, Place::Page);
                        }
                    });
                    textures.finish(&mut out);
                    if frame == 0 {
                        assert!(previous_seen, "requires the visible original, not an injected witness");
                    }
                    if frame == 1 || frame == 2 {
                        // The production page also falls back to the rail when an
                        // unavailable copy has no active body.
                        if !loaded { bp.focus.current = Some(rail); }
                        assert_eq!(bp.focus.current, Some(if frame == 1 { first_fallback } else { fallback }));
                        assert!(!bp.focus.exists(target));
                    }
                }
                assert!(!activated, "no old contact or restored position may activate a row");
                assert_eq!(retired_press, expected);
                assert_eq!(bp.focus.current, Some(if expected { target } else { fallback }));
                assert_eq!(bp.focus.moved, expected, "only the offscreen exact child requests scrolling");
                assert!(handle(&ctx).lock().unwrap().editor.is_none(),
                    "the refresh frame cannot reuse the Search or row confirmation");
            }
        }
    }

    #[test]
    fn w53_dlc_child_witness_survives_blocked_and_discarded_draws() {
        let app=100;
        let rows=[(101,"Alpha".to_string())];
        for scale in [1.0,1.5] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o|o.max_passes=2.try_into().unwrap());
            let mut bp=BigPicture::default();
            bp.open(Page::GameManage(app),0.0);
            bp.manage.property_tab=GamePropertiesTab::Dlc;
            let scope=binding(&bp,Some(7),2);
            let h=handle(&ctx);
            h.lock().unwrap().scope=scope;
            bp.focus.current=Some(dlc_payload_row_id(app,rows[0].0));
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0)*scale);
            for (frame,pass_discard,blocked) in [(1,false,false),(2,false,true),(3,true,false)] {
                if frame>1 { bp.focus.current=Some(chrome::top_search_id()); }
                let mut pass_count=0;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(frame as f64),
                    focused:true,..Default::default()},|ui| {
                    pass_count+=1;
                    if pass_discard&&ui.ctx().current_pass_index()==0 {
                        ui.ctx().request_discard("DLC child witness in discarded layout");
                    }
                    remember_painted_child(ui.ctx(), &bp, app, Some(7), 2, &rows, &[0], blocked, None, screen, screen.top());
                });
                textures.finish(&mut out);
                assert_eq!(pass_count,if pass_discard {2} else {1});
                let state=h.lock().unwrap();
                assert_eq!(state.focused_child,Some(rows[0].0));
                assert_eq!(state.anchor,Some(rows[0].0));
            }
        }
    }

    #[test]
    fn m25f_dlc_controls_reflow_without_colliding_at_150pct(){
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let p=ui.painter();
            for lang in i18n::Lang::ALL{
                let clear_label=t!("Clear",@lang lang);
                for (width,s) in [(930.0,1.0),(930.0,1.5),(620.0,1.0),(620.0,1.5),(500.0,1.5),(290.0,1.5),(240.0,1.5)]{
                    let l=controls_measured(p,12.0,20.0,width,lang,s);
                    for r in [l.field,l.clear,l.sort]{
                        assert!(r.left()>=12.0-0.001&&r.right()<=12.0+width+0.001&&r.height()>=paint::MIN_HIT_TARGET_PX,
                            "{lang:?} width={width} s={s}: rect {r:?} out of bounds");
                    }
                    assert!(!l.field.intersects(l.clear)&&!l.field.intersects(l.sort)&&!l.clear.intersects(l.sort),
                        "{lang:?} width={width} s={s}: overlapping controls");
                    // Whenever the row width can fit a button, measured layout must keep
                    // localized Clear and all Sort labels unclipped (including 14*s horizontal padding).
                    let clear_need=measure_control_width(p,clear_label,82.0*s,s);
                    if width>=clear_need{
                        assert!(l.clear.width()+0.01>=clear_need,
                            "{lang:?} width={width} s={s}: clear clipped {} < {}",l.clear.width(),clear_need);
                    }
                    for sort in [Sort::NameAsc,Sort::NameDesc,Sort::DiskDesc]{
                        let label=sort_label_for(sort,lang);
                        let sort_need=measure_control_width(p,&label,145.0*s,s);
                        if width>=sort_need{
                            assert!(l.sort.width()+0.01>=sort_need,
                                "{lang:?} {sort:?} '{label}' width={width} s={s}: sort clipped {} < {}",l.sort.width(),sort_need);
                        }
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m29yd_dlc_osk_keys_and_composition_back_multiframe(){
        use crate::bigpicture::input::Press;
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        for (lang,is_zh) in [(i18n::Lang::English,false),(i18n::Lang::SimplifiedChinese,true)]{
            for scale in [1.0_f32,1.5_f32]{
                let ctx=egui::Context::default();
                ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
                ctx.set_pixels_per_point(scale);
                paint::set_reduced_motion_ctx(&ctx,true);
                let mut textures=crate::test_textures::FrameTextures::default();
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
                let mut bp=BigPicture::default();
                bp.active=true;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                bp.open(Page::GameManage(42),0.0);
                bp.manage.property_tab=GamePropertiesTab::Dlc;
                let scope=binding(&bp,Some(7),1).unwrap();
                let field=field_id(scope);
                let rows=vec![
                    (101,"Alpha Pack".to_owned()),
                    (102,"Beta Pack".to_owned()),
                    (103,"\u{8349}\u{7a3f}\u{6269}\u{5c55}".to_owned()),
                ];
                let sizes=vec![Some(1024),Some(2048),Some(4096)];

                let mut step=|bp:&mut BigPicture,presses:&[(Press,bool)],events:Vec<egui::Event>,accept_page:bool|->Option<(Press,bool)>{
                    let now=1.0+ctx.cumulative_frame_nr() as f64/60.0;
                    let mut raw=egui::RawInput{
                        screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused=Some(true);
                    let mut parent_edge=None;
                    let mut out=ctx.run_ui(raw,|ui|{
                        let uctx=ui.ctx();
                        let editing=prepare_private_beta_input(bp,uctx,Some(7),1,true);
                        if editing{
                            let local_back=private_beta_editor_consumes_back(bp,uctx,Some(7),1);
                            let routed=crate::bigpicture::private_beta_input_batch_for(presses,local_back);
                            if let Some(edge)=routed.parent{
                                parent_edge=Some(edge);
                                if edge.0==Press::B{
                                    assert!(consume_private_beta_editor_back(bp,uctx,Some(7),1));
                                }
                            }else{
                                route_private_beta_osk(uctx,routed.osk);
                            }
                        }
                        bp.focus.begin(ui,None,accept_page&&!editing&&parent_edge.is_none());
                        let mut y=80.0;
                        let _=draw_inner(
                            bp,ui,1,&ui::Theme::default(),now,lang,
                            42,Some(7),true,&rows,&sizes,
                            false,true,true,false,
                            screen,24.0,&mut y,860.0,scale, false,
                        );
                        let pref=bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                        bp.focus.end(&[pref],pref);
                    });
                    textures.finish(&mut out);
                    parent_edge
                };

                // Open the DLC search editor cleanly on the Search field.
                bp.focus.current=Some(field);
                step(&mut bp,&[],vec![],false);
                step(&mut bp,&[],vec![],false);
                step(&mut bp,&[],vec![],true);
                assert!(handle(&ctx).lock().unwrap().editor.is_some(),"{lang:?} @{scale}");
                step(&mut bp,&[],vec![],false); // settle PropertiesInputShown so editor is armed

                if !is_zh {
                    // X backspaces, Y inserts space, LB/RB move caret, LT/L3 toggle shift/caps, RT submits.
                    step(&mut bp,&[],vec![egui::Event::Text("ab".into())],false);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"ab");
                    assert_eq!(step(&mut bp,&[(Press::Y,false)],vec![],false),None);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"ab ");
                    assert_eq!(step(&mut bp,&[(Press::X,false)],vec![],false),None);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"ab");
                    assert_eq!(step(&mut bp,&[(Press::X,false)],vec![],false),None);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"a");
                    assert_eq!(step(&mut bp,&[(Press::Lb,false)],vec![],false),None);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.caret,0);
                    assert_eq!(step(&mut bp,&[(Press::Rb,false)],vec![],false),None);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.caret,1);
                    let shift_before=handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.shift;
                    let caps_before=handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.caps;
                    assert_eq!(step(&mut bp,&[(Press::Lt,false)],vec![],false),None);
                    assert_ne!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.shift,shift_before);
                    assert_eq!(step(&mut bp,&[(Press::L3,false)],vec![],false),None);
                    assert_ne!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.caps,caps_before);

                    // Extended accent popup: B cancels only the popup and preserves the draft.
                    {
                        let h=handle(&ctx);
                        let mut v=h.lock().unwrap();
                        let ed=v.editor.as_mut().unwrap();
                        assert!(ed.keyboard.open_extended_popup(
                            Id::unique("fixture-accent-a"),
                            Rect::from_min_size(pos2(100.0,500.0),vec2(48.0,48.0)),
                            'a',
                        ));
                        assert!(ed.keyboard.has_extended_popup());
                    }
                    assert_eq!(step(&mut bp,&[(Press::B,false)],vec![],false),None);
                    {
                        let h=handle(&ctx);
                        let v=h.lock().unwrap();
                        let ed=v.editor.as_ref().expect("B on extended popup must keep editor open");
                        assert!(!ed.keyboard.has_extended_popup());
                        assert_eq!(ed.draft,"a");
                    }
                    // RT submits draft into query and closes editor.
                    assert_eq!(step(&mut bp,&[(Press::Rt,false)],vec![],false),None);
                    assert!(handle(&ctx).lock().unwrap().editor.is_none());
                    assert_eq!(handle(&ctx).lock().unwrap().query,"a");
                    assert_eq!(bp.page(),Page::GameManage(42));
                } else {
                    // zh-CN Pinyin: type base draft, enter Pinyin composition via OSK home key ('g'),
                    // verify B cancels only composition while preserving draft, then commit + RT submit.
                    step(&mut bp,&[],vec![egui::Event::Text("\u{8349}\u{7a3f}".into())],false);
                    assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,"\u{8349}\u{7a3f}");
                    assert_eq!(step(&mut bp,&[(Press::A,false)],vec![],false),None);
                    assert!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.composing(),
                        "zh-CN OSK letter press must enter pinyin composition @{scale}");
                    // X while composing erases pinyin preedit without touching committed draft.
                    assert_eq!(step(&mut bp,&[(Press::X,false)],vec![],false),None);
                    {
                        let h=handle(&ctx);
                        let v=h.lock().unwrap();
                        let ed=v.editor.as_ref().unwrap();
                        assert!(!ed.keyboard.composing());
                        assert_eq!(ed.draft,"\u{8349}\u{7a3f}");
                    }
                    // Re-enter pinyin composition; B must cancel only preedit and keep editor + draft.
                    assert_eq!(step(&mut bp,&[(Press::A,false)],vec![],false),None);
                    assert!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.composing());
                    assert_eq!(step(&mut bp,&[(Press::B,false)],vec![],false),None);
                    {
                        let h=handle(&ctx);
                        let v=h.lock().unwrap();
                        let ed=v.editor.as_ref().expect("B while composing pinyin must keep editor open");
                        assert!(!ed.keyboard.composing());
                        assert_eq!(ed.draft,"\u{8349}\u{7a3f}");
                        assert!(v.query.is_empty());
                    }
                    // Compose 'ge' and press RT: first RT commits candidate (keeps editor open), second RT submits.
                    assert_eq!(step(&mut bp,&[(Press::A,false)],vec![],false),None);
                    {
                        let h=handle(&ctx);
                        let mut v=h.lock().unwrap();
                        v.editor.as_mut().unwrap().keyboard.focus.current=Some(Id::unique(("bp-osk-k",1usize,3usize)));
                    }
                    assert_eq!(step(&mut bp,&[(Press::A,false)],vec![],false),None);
                    assert!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().keyboard.composing());
                    assert_eq!(step(&mut bp,&[(Press::Rt,false)],vec![],false),None);
                    {
                        let h=handle(&ctx);
                        let v=h.lock().unwrap();
                        let ed=v.editor.as_ref().expect("RT while composing commits candidate first");
                        assert!(!ed.keyboard.composing());
                        assert!(ed.draft.starts_with("\u{8349}\u{7a3f}") && ed.draft.chars().count()>2);
                    }
                    assert_eq!(step(&mut bp,&[(Press::Rt,false)],vec![],false),None);
                    assert!(handle(&ctx).lock().unwrap().editor.is_none());
                    assert!(handle(&ctx).lock().unwrap().query.starts_with("\u{8349}\u{7a3f}"));
                    assert!(handle(&ctx).lock().unwrap().query.chars().count()>2);

                    // Reopen, edit draft without composing, press B: now closes editor cleanly & restores opener.
                    bp.focus.current=Some(field);
                    step(&mut bp,&[],vec![],false);
                    step(&mut bp,&[],vec![],false);
                    step(&mut bp,&[],vec![],true);
                    step(&mut bp,&[],vec![],false);
                    let saved_query=handle(&ctx).lock().unwrap().query.clone();
                    step(&mut bp,&[],vec![egui::Event::Text("discard".into())],false);
                    assert_eq!(step(&mut bp,&[(Press::B,false)],vec![],false),Some((Press::B,false)));
                    assert!(handle(&ctx).lock().unwrap().editor.is_none());
                    assert_eq!(handle(&ctx).lock().unwrap().query,saved_query);
                    assert_eq!(bp.focus.current,Some(field));
                    assert_eq!(bp.page(),Page::GameManage(42));
                }
            }
        }
    }

    #[test]
    fn w53_dlc_filter_and_thread_reply_keep_pinyin_candidate_atomic_at_limit_dlc() {
        use crate::bigpicture::{input::Press, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton, RawInput, ViewportId};

        for scale in [1.0_f32, 1.5] {
            crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                let app = 42;
                bp.open(Page::GameManage(app), 0.0);
                bp.manage.property_tab = GamePropertiesTab::Dlc;
                let h = handle(&ctx);
                let field = field_id(binding(&bp, Some(7), 1).unwrap());
                bp.focus.current = Some(field);
                let rows = [(101, "DLC".to_owned())];
                let sizes = [Some(1024)];
                let mut step = |bp: &mut BigPicture, press: Option<Press>, events: Vec<Event>, open: bool| {
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 * 0.15;
                    let mut raw = RawInput { screen_rect: Some(screen), time: Some(now),
                        focused: true, events, ..Default::default() };
                    let viewport = raw.viewports.entry(ViewportId::ROOT).or_default();
                    viewport.focused = Some(true);
                    viewport.native_pixels_per_point = Some(scale);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let editing = prepare_private_beta_input(bp, &ctx, Some(7), 1, true);
                        if editing {
                            let presses = press.into_iter().map(|p| (p, false)).collect::<Vec<_>>();
                            let routed = crate::bigpicture::private_beta_input_batch_for(
                                &presses, private_beta_editor_consumes_back(bp, &ctx, Some(7), 1));
                            route_private_beta_osk(&ctx, routed.osk);
                        }
                        bp.focus.begin(ui, None, open && !editing);
                        let mut y = 80.0;
                        let _ = draw_inner(bp, ui, 1, &ui::Theme::default(), now,
                            i18n::Lang::SimplifiedChinese, app, Some(7), true, &rows, &sizes,
                            false, true, true, false, screen, 24.0, &mut y, 860.0, scale, false);
                        let preferred = bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                        bp.focus.end(&[preferred], preferred);
                    });
                    textures.finish(&mut out);
                };
                step(&mut bp, None, vec![], false);
                step(&mut bp, None, vec![], false);
                step(&mut bp, None, vec![], true);
                step(&mut bp, None, vec![], false);
                let draft = "x".repeat(95);
                let caret = 3;
                {
                    let mut state = h.lock().unwrap();
                    let ed = state.editor.as_mut().expect("opened visible DLC search");
                    ed.draft = draft.clone();
                    ed.keyboard.caret = caret;
                }
                let set_spelling = |raw| {
                    h.lock().unwrap().editor.as_mut().unwrap().keyboard.seed_bounded_pinyin_fixture(raw);
                };
                let retained = |raw, page| {
                    let state = h.lock().unwrap();
                    let ed = state.editor.as_ref().expect("rejected candidate must not submit");
                    assert_eq!((ed.draft.as_str(), ed.keyboard.caret), (draft.as_str(), caret));
                    let (actual, actual_page, words) = ed.keyboard.bounded_pinyin_fixture();
                    assert_eq!((actual, actual_page), (raw,page));
                    assert!(state.query.is_empty());
                    words.first().copied()
                };

                set_spelling("nihao");
                step(&mut bp, None, vec![], false);
                assert_eq!(retained("nihao", 1), Some("你好"));
                {
                    let mut state = h.lock().unwrap();
                    let k = &mut state.editor.as_mut().unwrap().keyboard;
                    assert!(k.painted_bounded_candidate_fixture(0).is_some());
                    k.focus.current = Some(Id::unique(("bp-osk-pinyin", 2usize)));
                }
                step(&mut bp, Some(Press::A), vec![], false);
                retained("nihao", 1);

                set_spelling("shijie");
                step(&mut bp, None, vec![], false);
                step(&mut bp, Some(Press::Rb), vec![], false);
                step(&mut bp, None, vec![], false);
                assert!(retained("shijie", 2).unwrap().chars().count() > 1);
                let pos = h.lock().unwrap().editor.as_ref().unwrap().keyboard
                    .painted_bounded_candidate_fixture(0).unwrap().center();
                let edge = |pressed| vec![Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }];
                step(&mut bp, None, edge(true), false);
                step(&mut bp, None, edge(false), false);
                retained("shijie", 2);

                set_spelling("fps");
                step(&mut bp, None, vec![], false);
                assert_eq!(retained("fps", 0), None);
                step(&mut bp, Some(Press::Y), vec![], false);
                retained("fps", 0);
                step(&mut bp, Some(Press::X), vec![], false);
                assert!(retained("fp", 1).is_some());

                set_spelling("shi");
                step(&mut bp, None, vec![], false);
                let word = retained("shi", 1).unwrap();
                assert_eq!(word.chars().count(), 1);
                step(&mut bp, Some(Press::Y), vec![], false);
                let state = h.lock().unwrap();
                let ed = state.editor.as_ref().expect("word selection must not submit");
                assert_eq!(ed.draft, format!("{}{word}{}", &draft[..caret], &draft[caret..]));
                assert_eq!(ed.keyboard.caret, caret + 1);
                assert!(!ed.keyboard.composing());
            });
        }
    }

    #[test]
    fn m29yd_dlc_view_caches_500_row_projection_and_empty_clear_is_noop(){
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        paint::set_reduced_motion_ctx(&ctx,true);
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
        let mut bp=BigPicture::default();
        bp.active=true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open(Page::GameManage(42),0.0);
        bp.manage.property_tab=GamePropertiesTab::Dlc;
        let scope=binding(&bp,Some(7),1).unwrap();
        let field=field_id(scope);
        let clear_id=field.with("clear");
        let rows:Vec<(AppId,String)>=(0..500u32).map(|i|(20_000+i,format!("DLC Item {:03}",500-i))).collect();
        let sizes:Vec<Option<u64>>=(0..500u64).map(|i|Some((i+1)*512)).collect();

        let mut run_frame=|bp:&mut BigPicture,accept:bool|->bool{
            let now=1.0+ctx.cumulative_frame_nr() as f64/60.0;
            let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(now),focused:true,..Default::default()};
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused=Some(true);
            let mut blocked=false;
            let mut out=ctx.run_ui(raw,|ui|{
                bp.focus.begin(ui,None,accept);
                let mut y=80.0;
                let proj=draw_inner(
                    bp,ui,1,&ui::Theme::default(),now,i18n::Lang::English,
                    42,Some(7),true,&rows,&sizes,
                    false,true,true,false,
                    screen,24.0,&mut y,860.0,1.0, false,
                );
                blocked=proj.blocked;
                assert_eq!(proj.indices.len(),500);
                let pref=bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                bp.focus.end(&[pref],pref);
            });
            textures.finish(&mut out);
            blocked
        };

        bp.focus.current=Some(clear_id);
        for _ in 0..60{
            let _=run_frame(&mut bp,false);
        }
        {
            let h=handle(&ctx);
            let v=h.lock().unwrap();
            assert_eq!(v.cache.rebuilds(),1,"500 DLC steady redraw over 60 frames must build projection only once");
            assert_eq!(v.cache.corpus_rebuilds(),1,"lowercase sort keys must build only once");
        }

        // Activating Clear while query is already empty must be a no-op (no focus steal, no 1-frame block).
        assert_eq!(bp.focus.current,Some(clear_id));
        let blocked=run_frame(&mut bp,true);
        assert!(!blocked,"empty Clear must not trigger 1-frame input block");
        assert_eq!(bp.focus.current,Some(clear_id),"empty Clear must not steal focus");
        assert_eq!(handle(&ctx).lock().unwrap().cache.rebuilds(),1);
    }

    #[test]
    fn w53_m49v_dlc_owned_reference_awaits_parent_without_granting_download() {
        let base = model::OwnedApp {
            app_id: 42, kind: "game".into(),
            depots: vec![model::DepotInfo {
                id: 801, dlc_app: Some(43), realm: "steamchina".into(),
                ..Default::default()
            }], ..Default::default()
        };
        let child = model::OwnedApp {
            app_id: 43, kind: "dlc".into(), name: "Zulu".into(), ..Default::default()
        };
        let sibling = model::OwnedApp {
            app_id: 44, kind: "dlc".into(), parent: Some(42), name: "Alpha".into(), ..Default::default()
        };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.account = "fixture".into();
        state.link = client::Link::Online;
        state.launch_epoch = 1;
        state.catalog_license_epoch = 1;
        state.current_catalog_license = Some(client::CurrentCatalogLicense {
            owner: 7, epoch: 1, turn: 1, apps: Some(Arc::new([42,43,44].into_iter().collect())),
        });
        state.apps = Some([base.clone(),child.clone()].into_iter().map(|r|(r.app_id,r)).collect());
        assert!(state.has_current_catalog_license(43));
        assert!(catalog(&state,42).is_none(), "licensed referenced DLC with missing parent is not a verified empty");
        state.apps.as_mut().unwrap().insert(44,sibling);
        assert!(catalog(&state,42).is_none(), "do not present a partial corpus as a complete catalog");
        // A later valid parent resolves the projection; even without a
        // downloadable manifest, the recorded license and child remain visible.
        state.apps.as_mut().unwrap().get_mut(&43).unwrap().parent = Some(42);
        let rows = catalog(&state,42).unwrap();
        assert_eq!(rows, vec![(44,"Alpha".into()),(43,"Zulu".into())]);
        let mut projection = dlc_filter::ProjectionCache::default();
        let first = projection.project(&rows, &[Some(12),None], "", Sort::NameDesc);
        let second = projection.project(&rows, &[Some(12),None], "", Sort::DiskDesc);
        assert_eq!(first.as_ref(), &[1,0]);
        assert_eq!(second.as_ref(), &[0,1]);
        assert_eq!(dlc_filter::restore_anchor(Some(43), &rows, &second),Some(43));
        assert!(state.apps.as_ref().unwrap().get(&42).unwrap().depots[0].manifests.is_empty());
        // An unrelated/other-parent row or shared reference cannot be used
        // to invent a parent or deny a confirmed unrelated catalog.
        state.apps.as_mut().unwrap().get_mut(&43).unwrap().parent = Some(99);
        assert_eq!(catalog(&state,42),Some(vec![(44,"Alpha".into())]));
        state.apps.as_mut().unwrap().get_mut(&43).unwrap().parent = None;
        state.apps.as_mut().unwrap().get_mut(&42).unwrap().depots[0].shared_install = true;
        assert_eq!(catalog(&state,42),Some(vec![(44,"Alpha".into())]));
        state.apps.as_mut().unwrap().get_mut(&42).unwrap().depots[0].shared_install = false;
        // No current license -> no inferred ownership from depot metadata.
        state.current_catalog_license.as_mut().unwrap().apps = Some(Arc::new([42,44].into_iter().collect()));
        assert!(!state.has_current_catalog_license(43));
        assert_eq!(catalog(&state,42),Some(vec![(44,"Alpha".into())]));
        state.link = client::Link::Offline;
        assert!(catalog(&state,42).is_none());
    }

    #[test]
    fn m25f_dlc_catalog_distinguishes_unloaded_empty_and_current_rows(){
        let mut state=client::State::default();
        state.apply(&client::Event::LoggedIn{steam_id:7,account:"fixture".into()});
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:1});
        let parent=model::OwnedApp{app_id:42,kind:"game".into(),..Default::default()};
        let child=model::OwnedApp{app_id:43,kind:"dlc".into(),parent:Some(42),name:"Fixture child".into(),..Default::default()};
        state.apply(&client::Event::Apps(vec![parent.clone()]));
        assert!(catalog(&state,42).is_none());
        let read=|turn,apps:Option<&[AppId]>|client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense{
            owner:7,epoch:1,turn,apps:apps.map(|ids|Arc::new(ids.iter().copied().collect()))});
        state.apply(&read(1,None));state.apply(&read(1,Some(&[42])));
        assert_eq!(catalog(&state,42),Some(vec![]));
        state.apply(&client::Event::Apps(vec![parent,child]));
        assert!(catalog(&state,42).is_none());
        state.apply(&read(2,None));state.apply(&read(2,Some(&[42,43])));
        assert_eq!(catalog(&state,42),Some(vec![(43,"Fixture child".into())]));
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(catalog(&state,42).is_none());
    }
    #[test]
    fn m28li_dlc_reserve_enter_rejects_held_repeat_until_release_or_focus_loss(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let key=|pressed,modifiers|egui::Event::Key{
            key:egui::Key::Enter,physical_key:Some(egui::Key::Enter),pressed,repeat:false,modifiers,
        };
        let mut run=|events:Vec<egui::Event>,consume:bool|{
            let mut reserved=false;
            let mut out = ctx.run_ui(egui::RawInput{focused:true,events,..Default::default()},|ui|{
                reserve_enter(ui.ctx());
                assert!(!ui.ctx().input(|i|i.events.iter().any(|e|matches!(e,egui::Event::Key{key:egui::Key::Enter,..}))));
                if consume{reserved=take_enter(ui.ctx());}
            });
            textures.finish(&mut out);
            reserved
        };
        assert!(run(vec![key(true,egui::Modifiers::NONE)],true),"fresh Enter is reserved");
        assert!(!run(vec![key(true,egui::Modifiers::NONE)],true),"held repeat Enter without release is rejected");
        assert!(!run(vec![key(false,egui::Modifiers::NONE)],true),"release alone never submits");
        assert!(run(vec![key(true,egui::Modifiers::NONE)],true),"fresh Enter after release is reserved");
        assert!(!run(vec![egui::Event::WindowFocused(false)],true),"focus loss clears held keys");
        assert!(run(vec![key(true,egui::Modifiers::NONE),key(false,egui::Modifiers::NONE)],true),"same-frame press+release is accepted and leaves Enter up");
        assert!(run(vec![key(true,egui::Modifiers::NONE),key(false,egui::Modifiers::NONE)],true),"next frame Enter stays fresh after tap");
        assert!(!run(vec![key(true,egui::Modifiers::SHIFT),key(false,egui::Modifiers::SHIFT)],true),"modified Enter is rejected");
        assert!(!run(vec![key(true,egui::Modifiers::NONE),key(false,egui::Modifiers::NONE),key(true,egui::Modifiers::NONE),key(false,egui::Modifiers::NONE)],true),"duplicate Enter presses in one batch are rejected");
        assert!(!run(vec![key(true,egui::Modifiers::NONE),key(false,egui::Modifiers::NONE)],false));
        let mut out = ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui|{
            assert!(!take_enter(ui.ctx()),"unconsumed Enter reservation cannot leak to the next frame");
        });
        textures.finish(&mut out);
    }
}


#[cfg(test)]
#[test]
fn m56i_multilingual_query_clear_reflow_and_controller_readback_receipts() {
    // Same parent fields as draw_inner + draw_properties_inner, but only
    // synthetic catalog, installation status and complete-row receipts.
    // Neither a controller edge nor a pointer event performs a DLC action.
    let parent = 42;
    let selected = 102;
    let peer = 103;
    let rows = vec![
        (101, "Expansion ".repeat(24)),
        (selected, "扩展 Édition ".repeat(24)),
        (peer, "扩展 Édition ".repeat(24)),
        (104, "Дополнение ".repeat(24)),
    ];
    let sizes = [Some(4096), None, Some(8192), None];
    for s in [1.0_f32, 1.5] {
        for odin_body in [false, true] {
            let mut cache = dlc_filter::ProjectionCache::default();
            let sort = Sort::DiskDesc;
            let query = "扩展";
            let initial = cache.project(&rows, &sizes, query, sort);
            assert_eq!(initial.as_ref(), &[2, 1]); // installed peer and pending selected
            let copy = Id::new(("fixture-copy", parent));
            let selected_id = dlc_payload_row_id(parent, selected);
            let peer_id = dlc_payload_row_id(parent, peer);
            assert_ne!(selected_id, peer_id);
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 500.0));
            let clip = Rect::from_min_size(pos2(20.0, 40.0), vec2(320.0, 112.0));
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                // Real fitted layout/track, not fixed synthetic row heights.
                let layout = dlc_fitting_row_layout(
                    ui.painter(), clip.width(), 60.0 * s, &rows[1].1,
                    Some("Size on disk: 8 KiB / 已安装 / Установлено"), odin_body, s, clip.height(),
                );
                assert!(layout.height <= clip.height(), "a fitting row must be revealable");
                let row = Rect::from_min_size(clip.min, vec2(clip.width(), layout.height));
                let track = dlc_row_track_rect(row, &layout, true, s);
                assert!(row.contains_rect(track));
                assert!(row.left() + layout.text_x + layout.text_w < track.left(),
                    "the title lane cannot cover the checkbox lane");
                let clipped = row.translate(vec2(0.0, clip.height() - row.height() * 0.5));
                assert!(!complete_row_clip(clipped, clip));
                let geom = RowGeometry::measured(row, clip, 0.0);
                let translation = clipped.top() - row.top();
                assert!(geom.needs_reveal(false, clipped, clip, 0.0),
                    "content reflow can reveal the exact child");
                assert!(!geom.needs_reveal(false, clipped, clip, translation),
                    "equal page movement is scrolling, not reflow");

                let painted = PaintedOrder {
                    frame: 10, copy, sort, query: query.to_owned(), child: selected,
                    index: unique_child_rank(&rows, &initial, selected).unwrap(), geometry: geom,
                };
                let narrow = cache.project(&rows, &sizes, "102", sort);
                assert_eq!(narrow.as_ref(), &[1]);
                assert_eq!(unique_child_rank(&rows, &narrow, selected), Some(0));
                assert!(!painted.remains_current(Some(copy), 11, sort, "102"),
                    "an explicit search edit cannot spend the old passive scroll receipt");
                let no_match = cache.project(&rows, &sizes, "missing", sort);
                assert_eq!(dlc_filter::status(true, rows.len(), no_match.len()), Status::NoMatch);
                assert_eq!(dlc_filter::restore_anchor(Some(selected), &rows, &no_match), None);
                let cleared = cache.project(&rows, &sizes, "", sort);
                assert_eq!(cleared.len(), rows.len());
                assert_eq!(dlc_filter::restore_anchor(Some(selected), &rows, &cleared), Some(selected));

                // The actual parent CompleteRowInput observes row scope and
                // geometry. Mirror the draw's scope ingredients: projection,
                // locale, child AppId and latest on/read-back, even if rank
                // and geometry did not change between two frames.
                let signature = |child, on, locale, rect: Rect| {
                    Id::new((parent, "", sort, cleared.as_ref(), cache.presented_rows(),
                        locale, child, on, s.to_bits(),
                        (rect.min.x.to_bits(), rect.min.y.to_bits(), rect.max.x.to_bits(), rect.max.y.to_bits())))
                };
                let old = signature(selected, false, "zh", row);
                let new = signature(selected, true, "ru", row);
                let other = signature(peer, true, "ru", row);
                let mut gate = super::CompleteRowInput::default();
                let mut peer_gate = super::CompleteRowInput::default();
                // Old paint and explicit controller confirm.
                assert!(!gate.observe(Some(old), 20, false, false, false, false));
                assert!(gate.observe(Some(old), 21, false, false, false, false));
                gate.consume(21);
                // Same row/id, new saved state/locale: cannot consume old A.
                assert!(!gate.observe(Some(new), 22, false, false, false, false));
                assert!(!peer_gate.observe(Some(other), 22, false, false, false, false));
                assert!(!gate.observe(Some(new), 22, false, false, false, false),
                    "another pass of the same frame is not a fresh paint");
                // Manual wheel or a clipped fragment retires the row.
                assert!(!gate.observe(Some(new), 23, false, false, false, true));
                assert!(!gate.observe(None, 24, false, false, false, false));
                // The fully revealed exact row is initially not actionable.
                assert!(!gate.observe(Some(new), 25, false, false, false, false));
                assert!(gate.observe(Some(new), 26, false, false, false, false),
                    "a later independent controller gesture can use this exact visible child");
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }
}
