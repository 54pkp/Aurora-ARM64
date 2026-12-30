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
    publish_private_beta_back(ctx,PrivateBetaBackReceipt{
        scope,frame:ed.painted,opener:field_id(scope),viewport:ctx.viewport_id(),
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
    Some(manage::dlc_rows(apps.values(),app))
}

#[derive(Clone,Copy,Debug)]
struct Controls{field:Rect,clear:Rect,sort:Rect,bottom:f32}
fn controls(left:f32,y:f32,width:f32,s:f32)->Controls{
    let h=paint::row_height(48.0,s).max(paint::MIN_HIT_TARGET_PX);
    let gap=(8.0*s).min(width/12.0);
    let rect=|x,y,w|Rect::from_min_size(pos2(x,y),vec2(w,h));
    let (field,clear,sort)=if width>=520.0*s{
        let cw=(width*0.18).max(82.0*s);
        let sw=(width*0.29).max(145.0*s);
        (rect(left,y,width-cw-sw-2.0*gap),rect(left+width-cw-sw-gap,y,cw),rect(left+width-sw,y,sw))
    }else if width>=280.0*s{
        let cw=(width*0.32).max(82.0*s);
        (rect(left,y,width),rect(left,y+h+gap,cw),rect(left+cw+gap,y+h+gap,width-cw-gap))
    }else{
        (rect(left,y,width),rect(left,y+h+gap,width),rect(left,y+2.0*(h+gap),width))
    };
    Controls{field,clear,sort,bottom:sort.bottom()+gap}
}

pub(super) struct Projection{
    pub(super) indices:Vec<usize>,
    pub(super) blocked:bool,
    pub(super) identity:Id,
    pub(super) status:Status,
}

fn restore_focus(bp:&mut BigPicture,ctx:&egui::Context,at:Id){
    bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.set_first_page_entry(false);bp.focus.current=Some(at);
    bp.focus.by_pointer=false;bp.focus.moved=true;bp.preferred=Some(at);ctx.request_repaint();
}

pub(super) fn draw(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame<'_>,app:AppId,
    owner:Option<model::SteamId>,loaded:bool,rows:&[(AppId,String)],sizes:&[Option<u64>],
    review:bool,clear:bool,rows_actionable:bool,transient_lock:bool,
    clip:Rect,left:f32,y:&mut f32,width:f32,s:f32)->Projection{
    let ctx=ui.ctx().clone();let frame=ctx.cumulative_frame_nr();
    let scope=binding(bp,owner,f.app.state.launch_epoch);
    let h=handle(&ctx);let mut v=h.lock().unwrap_or_else(|e|e.into_inner());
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
        let indices=dlc_filter::project(rows,sizes,"",Sort::NameAsc);
        return Projection{status:dlc_filter::status(loaded,rows.len(),indices.len()),indices,blocked:true,identity:Id::new("dlc-unowned")};
    };
    if !v.drawn_frame.is_some_and(|last| frame.checked_sub(last).is_some_and(|gap| gap <= 1)) {
        v.focused_child = None;
        v.suspended_child = None;
    }
    v.drawn_frame = Some(frame);
    let mut blocked=private_beta_input_fenced(&ctx);
    let mut changed=false;
    let l=controls(left,*y,width,s);
    let controls_visible=loaded&&!rows.is_empty()&&!review;
    let interactive=controls_visible&&clear;
    let visible=complete_row_clip(l.field,clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect()));
    let stable=ctx.current_pass_index()==0&&!ctx.will_discard();
    let field=field_id(scope);
    let fallback=if controls_visible{field}else{GamePropertiesTab::Dlc.id()};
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
        let mut theme=f.t.clone();
        if focused||editing{theme.text=SpPalette::FOCUS_INK;theme.text_faint=SpPalette::GREYNEUTRAL_10;}
        let inner=l.field.shrink2(vec2((12.0*s).min(l.field.width()*0.12),4.0*s));
        let (text,caret,selected)=v.editor.as_ref().map_or((v.query.as_str(),v.query.chars().count(),false),
            |e|(e.draft.as_str(),e.keyboard.caret,e.keyboard.selected_all));
        osk::paint_single_line_field(&p,inner,text,t!("Search"),w::font_semibold(18.0*s),
            &theme,f.now,editing,caret,selected);
        let clear_id=field.with("clear");let sort_id=field.with("sort");
        let sort_label=match v.sort{Sort::NameAsc=>format!("{} \u{2191}",t!("Name")),
            Sort::NameDesc=>format!("{} \u{2193}",t!("Name")),Sort::DiskDesc=>format!("{} \u{2193}",t!("Size on disk"))};
        if !editing && interactive {
            let sig=Id::new((scope,&v.query,v.sort,rows,s.to_bits(),ctx.pixels_per_point().to_bits()));
            let clear_hit=guarded_complete_property_row(ui,&mut bp.focus,clear_id,l.clear,clip,
                (stable&&!blocked).then_some(sig.with("clear")),|ui,focus|primitives::sp_button(
                ui,focus,clear_id,l.clear,clip,None,t!("Clear"),SpButtonKind::Neutral,None,s).activated);
            let sort_hit=guarded_complete_property_row(ui,&mut bp.focus,sort_id,l.sort,clip,
                (stable&&!blocked&&!clear_hit).then_some(sig.with("sort")),|ui,focus|primitives::sp_button(
                ui,focus,sort_id,l.sort,clip,None,&sort_label,SpButtonKind::Neutral,None,s).activated);
            if clear_hit {v.query.clear();changed=true;}
            else if sort_hit {v.sort=v.sort.next();changed=true;}
        }else{
            // No underlying control is registered as clickable under the keyboard or unfocused cover.
            for (rect,label) in [(l.clear,t!("Clear")),(l.sort,sort_label.as_str())]{
                let p=ui.painter().with_clip_rect(rect.intersect(clip));
                p.rect_filled(rect,primitives::corner_radius(2.0*s),SpPalette::GREYNEUTRAL_6);
                paint::line(&p,rect.center(),Align2::CENTER_CENTER,label,w::font_semibold(16.0*s),SpPalette::GREYNEUTRAL_11,rect.width());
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
            let (dir,confirm)=take_private_beta_edges(&ctx,Some(scope));
            let enter=take_enter(&ctx);
            if armed{osk::edit_alias_physical(&mut ed.keyboard,&mut ed.draft,&ctx,96);}
            else{discard_private_beta_events(&ctx);ed.keyboard.discard_presses();}
            let editing=before!=ed.draft;
            let composing=ed.keyboard.composing();
            let mut overlay=ui.new_child(egui::UiBuilder::new().id_salt(field.with("osk")).max_rect(bounds));
            overlay.set_clip_rect(bounds);
            let actions=osk::draw_overlay(&mut ed.keyboard,&overlay,&f.t,s,bounds,f.now,t!("Search"),
                if armed{osk::OskInput{dir,confirm:confirm&&dir.is_none()&&!enter&&!editing,
                    rt:enter&&composing,..Default::default()}}else{Default::default()});
            if !armed{ed.keyboard.discard_presses();}
            if armed{
                if enter&&!was_composing&&!composing&&!had_popup&&!editing&&dir.is_none()&&!confirm{submit=Some(ed.draft.clone());}
                for op in actions{
                    let out=osk::apply_overlay_action(&mut ed.keyboard,&mut ed.draft,op,Some(96),false);
                    if out.hide{cancel=true;break;}
                    if out.submitted{submit=Some(ed.draft.clone());break;}
                }
            }
        }
        if cancel||submit.is_some(){
            if !cancel{if let Some(text)=submit{v.query=text;changed=true;}}
            v.editor=None;finish_private_beta_editor_back(bp,&ctx,field);
            bp.focus.retire_drawer_pointer_for_repaint();blocked=true;
        }else if let Some(ed)=v.editor.as_ref(){publish(&ctx,&h,scope,ed);blocked=true;}
        *y=l.bottom;
    }
    let indices=dlc_filter::project(rows,sizes,&v.query,v.sort);
    let status=dlc_filter::status(loaded,rows.len(),indices.len());
    let mut next_focus = None;
    if changed {
        // A deliberate filter/sort command owns this transition over any
        // suspended selection. Display-only changes never edit the draft.
        let anchor_target = dlc_filter::restore_anchor(v.anchor, rows, &indices);
        if rows_actionable {
            v.suspended_child = None;
            next_focus = Some(anchor_target.map(|child| dlc_payload_row_id(app, child)).unwrap_or(field));
        } else {
            v.suspended_child = transient_lock.then_some(anchor_target).flatten();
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
            v.suspended_child = transient_lock.then_some(visible_child).flatten();
            next_focus = Some(if controls_visible { field } else { GamePropertiesTab::Dlc.id() });
        }
    } else if let Some(child) = v.suspended_child {
        let (new_pointer, contact) = ui.input(|i| (
            i.pointer.primary_pressed() || i.smooth_scroll_delta != Vec2::ZERO,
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
    let identity=Id::new((scope,&v.query,v.sort,&indices,loaded,s.to_bits(),ctx.pixels_per_point().to_bits()));
    Projection{indices,status,blocked,identity}
}


// Observe the actual row after painting: a touch can change focus during
// registration, after the projection was built.
pub(super) fn remember_painted_child(ctx:&egui::Context,bp:&BigPicture,app:AppId,
    owner:Option<model::SteamId>,epoch:u64,rows:&[(AppId,String)],indices:&[usize]){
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
        let tick_full=|app:&mut crate::app::SteamApp,bp:&mut BigPicture,scale:f32,focused:bool,accept:bool,back:bool,events:Vec<egui::Event>|{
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
                    x:false,y:false,lb:false,rb:false,lt:false,rt:false,start:false,stick_scroll:0.0};
                manage::page(bp,ui,&mut f,view.top(),parent);
                let preferred=bp.preferred.unwrap_or(GamePropertiesTab::Dlc.id());
                bp.focus.end(&[preferred],preferred);
                assert!(actions.is_empty());
            });
            textures.borrow_mut().finish(&mut out);
        };
        let tick=|app:&mut crate::app::SteamApp,bp:&mut BigPicture,accept:bool,back:bool,events:Vec<egui::Event>|{
            tick_full(app,bp,base_scale,true,accept,back,events);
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
        let sort=field.with("sort");bp.focus.current=Some(sort);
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
        tick_full(app,&mut bp,base_scale,false,true,false,vec![egui::Event::Text("!".into()),enter_key(true),egui::Event::WindowFocused(false)]);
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
        tick_full(app,&mut bp,other_scale,true,false,false,vec![egui::Event::Text("9".into()),enter_key(true)]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"scale change keeps OSK open while disarming reflow frame");
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,deep.to_string());
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        assert_eq!(handle(&ctx).lock().unwrap().anchor,Some(deep));
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(true)]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"held Enter auto-repeat must not submit after reflow");
        assert_eq!(handle(&ctx).lock().unwrap().editor.as_ref().unwrap().draft,deep.to_string());
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(false)]);
        assert!(handle(&ctx).lock().unwrap().editor.is_some(),"Enter release alone must not submit");
        assert!(handle(&ctx).lock().unwrap().query.is_empty());
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(true)]);
        tick_full(app,&mut bp,other_scale,true,false,false,vec![enter_key(false)]);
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
        app.state.downloads.remove(&parent);
        if let Some(prev)=old_download{app.state.downloads.insert(parent,prev);}
        bp.focus.current=Some(clear);
        tick(app,&mut bp,false,false,vec![]);tick(app,&mut bp,false,false,vec![]);
        tick(app,&mut bp,true,false,vec![]);
        tick(app,&mut bp,false,false,vec![]);

        // A real owned-row refresh can remove the focused child. Current
        // corpus membership alone cannot identify the previous focus.
        let old_row = dlc_payload_row_id(parent, child);
        bp.focus.current = Some(old_row);
        tick(app,&mut bp,false,false,vec![]);
        let removed = app.state.apps.as_mut().unwrap().remove(&child).unwrap();
        tick(app,&mut bp,true,false,vec![]);
        assert!(!bp.focus.exists(old_row));
        assert_eq!(bp.focus.current,Some(field));
        assert!(bp.focus.exists(dlc_payload_row_id(parent,sibling)));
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
    fn m25f_dlc_controls_reflow_without_colliding_at_150pct(){
        for (width,s) in [(930.0,1.0),(500.0,1.5),(290.0,1.5),(240.0,1.5)]{
            let l=controls(12.0,20.0,width,s);
            for r in [l.field,l.clear,l.sort]{
                assert!(r.left()>=12.0&&r.right()<=12.0+width+0.001&&r.height()>=paint::MIN_HIT_TARGET_PX);
            }
            assert!(!l.field.intersects(l.clear)&&!l.field.intersects(l.sort)&&!l.clear.intersects(l.sort));
        }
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
