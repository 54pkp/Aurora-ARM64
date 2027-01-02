//! Keyboard-only inline rails. Geometry, discrete picks and the current paint
//! receipt share the original Settings row identities, never another range.
use super::{ChoiceChange, WideSlider, WideSliderKind, current_wake_epoch};
use crate::bigpicture::settings::{KEYBOARD, notifications::{
    OSK_SCALE_STEPS_PCT, OSK_OPACITY_STEPS_PCT, OSK_TRACKPAD_SENS_STEPS_PCT,
}};
use crate::bigpicture::{paint, steam_skin::SpPalette, steam_skin_settings};
use crate::bigpicture::steam_ui::{primitives, settings_paint::SettingsPaintPass};
use i18n::t;
use egui::{Align2, Color32, Context, FontId, Id, Painter, Rect, Stroke, pos2, vec2};
#[cfg(test)]
use ui::widgets as w;
#[cfg(test)]
use crate::test_textures::FrameTextures;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture::settings) enum Kind { Scale, Opacity, Sensitivity }

impl Kind {
    pub(in crate::bigpicture::settings) const ALL:[Self;3]=[Self::Scale,Self::Opacity,Self::Sensitivity];
    pub(in crate::bigpicture::settings) fn key(self)->&'static str {
        match self { Self::Scale=>"osk-scale",Self::Opacity=>"osk-opacity",Self::Sensitivity=>"osk-trackpad-sens" }
    }
    pub(in crate::bigpicture::settings) fn steps(self)->&'static [u8] {
        match self { Self::Scale=>&OSK_SCALE_STEPS_PCT,Self::Opacity=>&OSK_OPACITY_STEPS_PCT,
            Self::Sensitivity=>&OSK_TRACKPAD_SENS_STEPS_PCT }
    }
    pub(in crate::bigpicture::settings) fn fraction(self,value:u8)->Option<f32> {
        let steps=self.steps();
        let (min,max)=(*steps.first()?,*steps.last()?);
        (min..=max).contains(&value).then(||f32::from(value-min)/f32::from(max-min))
    }
    pub(in crate::bigpicture::settings) fn value(self,pct:u8)->String {
        if self!=Self::Sensitivity { return format!("{pct}%"); }
        let (whole,decimal)=(pct/100,pct%100);
        if decimal==0 { format!("{whole}x") }
        else if decimal%10==0 {format!("{whole}.{}x",decimal/10)}
        else {format!("{whole}.{decimal:02}x")}
    }
    // The native rail does not skip an adjacent rung when a saved value is
    // off-grid, or wrap at an endpoint. Legacy non-rail steps are untouched.
    pub(in crate::bigpicture::settings) fn target(self,current:u8,change:ChoiceChange)->Option<u8> {
        self.fraction(current)?;
        let steps=self.steps();
        let target=match change {
            ChoiceChange::Step(-1)=>steps.iter().rev().copied().find(|&v|v<current),
            ChoiceChange::Step(1)=>steps.iter().copied().find(|&v|v>current),
            ChoiceChange::Pick(index)=>steps.get(index).copied(),
            _=>None,
        }?;
        (target!=current).then_some(target)
    }
}

pub(in crate::bigpicture::settings) fn row_kind(section:usize,key:&str)->Option<Kind> {
    if section!=KEYBOARD {return None;}
    Kind::ALL.into_iter().find(|kind|kind.key()==key)
}

pub(in crate::bigpicture::settings) fn focus_kind(row:Id)->Option<Kind> {
    Kind::ALL.into_iter().find(|kind|Id::unique(("bp-set-row",KEYBOARD,kind.key()))==row)
}

#[derive(Clone, Copy)]
struct Columns { pad:f32, gap:f32, label:f32, value:f32, field:f32, stacked:bool }

fn columns(width:f32,scale:f32)->Option<Columns> {
    let s=primitives::sanitize_scale(scale);
    if !width.is_finite() || width<=0.0 {return None;}
    let pad=steam_skin_settings::settings_field_inset(width,s);
    let inner=width-2.0*pad;
    if inner<=0.0{return None;}
    let gap=(10.0*s).min(inner*0.035);
    let stacked=inner<420.0*s;
    let value=(65.0*s).min(inner*0.20);
    let field=(250.0*s).min(if stacked {inner-value-gap}else{inner*0.46});
    let label=if stacked {inner}else{inner-value-field-2.0*gap};
    if field<=24.0*s || label<=0.0 || value<=0.0 {return None;}
    Some(Columns{pad,gap,label,value,field,stacked})
}

#[derive(Clone, Copy, Debug)]
pub(in crate::bigpicture::settings) struct Geometry {
    pub(in crate::bigpicture::settings) field:Rect,
    // The complete visual range, including its real tick strip.
    pub(in crate::bigpicture::settings) control:Rect,
    label:Rect,
    value:Rect,
}

pub(in crate::bigpicture::settings) fn geometry(row:Rect,scale:f32)->Option<Geometry> {
    if !row.is_finite() || !row.is_positive(){return None;}
    let s=primitives::sanitize_scale(scale);
    let c=columns(row.width(),s)?;
    let rail_height=36.0*s;
    let top=if c.stacked {row.bottom()-c.pad-rail_height}
        else {row.center().y-rail_height*0.5};
    let field=Rect::from_min_size(pos2(row.right()-c.pad-c.field,top),vec2(c.field,24.0*s));
    let control=Rect::from_min_size(field.min,vec2(c.field,rail_height));
    let value=Rect::from_min_size(pos2(field.left()-c.gap-c.value,top),vec2(c.value,24.0*s));
    let label_bottom=if c.stacked {top-c.gap}else{row.bottom()-c.pad};
    let label=Rect::from_min_max(pos2(row.left()+c.pad,row.top()+c.pad),
        pos2(row.left()+c.pad+c.label,label_bottom));
    if !label.is_positive() || !row.contains_rect(label) || !row.contains_rect(control)
        || !row.contains_rect(value) || label.intersects(value) || label.intersects(control) {return None;}
    Some(Geometry{field,control,label,value})
}

pub(in crate::bigpicture::settings) fn height(p:&Painter,width:f32,scale:f32,
    label:&str,note:&str,label_font:&FontId,note_font:&FontId)->f32 {
    let s=primitives::sanitize_scale(scale);
    let Some(c)=columns(width,s)else{return 64.0*s;};
    let title=p.layout(label.to_owned(),label_font.clone(),Color32::PLACEHOLDER,c.label);
    let text_h=title.size().y+if note.is_empty(){0.0}else{
        3.0*s+p.layout(note.to_owned(),note_font.clone(),Color32::PLACEHOLDER,c.label).size().y};
    let need=if c.stacked {text_h+c.gap+36.0*s+2.0*c.pad}
        else {text_h.max(36.0*s)+2.0*c.pad};
    need.max(64.0*s)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture::settings) fn draw(p:&Painter,row:Rect,slider:WideSlider,
    fraction:Option<f32>,label:&str,note:&str,value:&str,focused:bool,scale:f32,
    label_font:&FontId,note_font:&FontId,motion:Option<primitives::SpSliderFocus>)->Option<Geometry> {
    let s=primitives::sanitize_scale(scale);
    let Some(g)=geometry(row,s)else{
        // Degenerate viewport: retain truthful readable labels if room
        // exists, but never invent a draggable target.
        if row.is_finite() && row.is_positive() {
            let p=p.with_clip_rect(row.intersect(p.clip_rect()));
            let caption=format!("{label} · {value}");
            paint::line(&p,row.center(),Align2::CENTER_CENTER,&caption,label_font.clone(),
                steam_skin_settings::COLOR_TEXT_SECONDARY,row.width());
        }
        return None;
    };
    let WideSliderKind::Keyboard(kind)=slider.kind else{return None;};
    let p=p.with_clip_rect(row.intersect(p.clip_rect()));
    let enabled=super::settings_wide_slider_can_edit(slider,false,fraction);
    let ink=if enabled {steam_skin_settings::COLOR_SETTING_LABEL}else{steam_skin_settings::COLOR_TEXT_SECONDARY};
    let title=p.layout(label.to_owned(),label_font.clone(),ink,g.label.width());
    let subtitle=(!note.is_empty()).then(||p.layout(note.to_owned(),note_font.clone(),
        steam_skin_settings::COLOR_SETTING_SECONDARY,g.label.width()));
    let text_height=title.size().y+subtitle.as_ref().map_or(0.0,|galley|3.0*s+galley.size().y);
    let origin=pos2(g.label.left(),g.label.center().y-text_height*0.5);
    let text_p=p.with_clip_rect(g.label.intersect(p.clip_rect()));
    text_p.galley(origin,title.clone(),ink);
    if let Some(galley)=subtitle {
        text_p.galley(origin+vec2(0.0,title.size().y+3.0*s),galley,steam_skin_settings::COLOR_SETTING_SECONDARY);
    }
    paint::line(&p.with_clip_rect(g.value.intersect(p.clip_rect())),g.value.right_center(),
        Align2::RIGHT_CENTER,value,label_font.clone(),ink,g.value.width());
    let known=fraction.filter(|v|(0.0..=1.0).contains(v));
    let rail=primitives::compute_sp_slider_geometry(g.field,known.unwrap_or(0.0),s);
    if enabled {
        primitives::paint_sp_slider_control(&p,g.field,known.unwrap_or(0.0),None,focused,false,s,false,motion);
    } else if rail.track.is_positive() {
        p.rect_filled(rail.track,paint::radius(rail.track_radius),SpPalette::SLIDER_TRACK_UNFILLED);
        if known.is_some() && rail.handle_radius>0.0 {
            p.circle_filled(rail.handle_center,rail.handle_radius,SpPalette::GREYNEUTRAL_11);
        }
    }
    // The real existing range is seven, eleven or nine steps. Official five
    // sensitivity ticks are not a reason to delete Aurora's 0.5x/0.75x.
    if rail.track.is_positive() {
        let ticks=kind.steps().len();
        for index in 0..ticks {
            let frac=index as f32/(ticks-1) as f32;
            let x=rail.track.left()+frac*rail.track.width();
            let tick=if enabled && known.is_some_and(|v|frac<=v+0.0001) {
                SpPalette::BLUE_8
            }else{SpPalette::SLIDER_TRACK_UNFILLED};
            p.line_segment([pos2(x,g.field.bottom()+1.0*s),pos2(x,g.control.bottom()-1.0*s)],
                Stroke::new((3.0*s).min(rail.track.width()/(ticks-1) as f32),tick));
        }
    }
    Some(g)
}

pub(in crate::bigpicture::settings) fn pointer_id(id:Id,kind:Kind,visit:u64,opened:u64,
    owner:u64,login:u64,wake:u64,fraction:Option<f32>)->Id {
    id.with(("keyboard-rail",kind,visit,opened,owner,login,wake,fraction.map(f32::to_bits)))
}

fn intersect_control_clips(clips:[Rect;5])->Rect {
    if clips.iter().any(|r|!r.is_finite() || !r.is_positive()) {return Rect::NOTHING;}
    clips.into_iter().reduce(|a,b|a.intersect(b)).unwrap_or(Rect::NOTHING)
}
fn effective_clip(body:&super::W21BodyInput,ui:&egui::Ui,row_clip:Rect)->Rect {
    intersect_control_clips([body.clip,row_clip,ui.clip_rect(),ui.painter().clip_rect(),ui.ctx().content_rect()])
}

// A native rail must have painted the complete tick-bearing control.
// Retain the W21 whole-row rule for normal-height rows; for an oversized
// translated row the complete control, not the 24s value field, is the target.
pub(super) fn control_visible(row:Rect,control:Rect,clip:Rect)->bool {
    whole(control,row) && whole(control,clip)
        && super::w21_body_visible(row,Some(control),clip)
}

fn native_input_live(body:&super::W21BodyInput,ui:&egui::Ui)->bool {
    body.active && ui.is_enabled() && ui.is_visible()
        && ui.ctx().viewport_id()==egui::ViewportId::ROOT
        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
}

pub(super) fn pick_pointer(body:&super::W21BodyInput,ui:&egui::Ui,range:Id,row:Rect,shown:Rect,
    painted:Option<Geometry>,row_clip:Rect,slider:WideSlider,fraction:Option<f32>,scale:f32,
    editable:bool)->Option<usize> {
    if !body.native {
        let field=painted.filter(|_|editable)?.field;
        let touch=field.expand2(vec2(0.0,10.0*scale)).intersect(shown).intersect(row_clip);
        if !touch.is_positive(){return None;}
        let reply=ui.interact(touch,range,egui::Sense::click_and_drag());
        return (reply.clicked_by(egui::PointerButton::Primary)||reply.drag_stopped())
            .then(||reply.interact_pointer_pos()).flatten()
            .and_then(|pos|super::settings_wide_slider_pick(slider,fraction,field,scale,pos.x));
    }
    let clip=effective_clip(body,ui,row_clip);
    let live=painted.filter(|g|editable && native_input_live(body,ui) && !body.scrolling
        && control_visible(row,g.control,clip));
    let rect_bits=|r:Rect|[r.min.x.to_bits(),r.min.y.to_bits(),r.max.x.to_bits(),r.max.y.to_bits()];
    let scope=live.map(|g|range.with(("keyboard-complete-control",rect_bits(g.control),rect_bits(clip))));
    let touch=live.map_or(Rect::NOTHING,|g|
        g.field.expand2(vec2(0.0,10.0*scale)).intersect(shown).intersect(clip));
    let reply=touch.is_positive().then(||ui.interact(touch,range,egui::Sense::click_and_drag()));
    let clicked=reply.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary)||r.drag_stopped());
    // Visit the same range even on clipped, disabled or invalid geometry.
    // A held contact cannot become a fresh release if its ticks become visible again.
    let accepted=body.pointer_scoped(ui,range,touch,reply.as_ref(),clicked,clip,scope);
    accepted.then(||reply.and_then(|r|r.interact_pointer_pos())).flatten()
        .and_then(|pos|super::settings_wide_slider_pick(slider,fraction,live?.field,scale,pos.x))
}

// No native A/Enter setting change. The current scoped body consumes its
// real reveal/directional edge and shares back the same logical row target.
pub(super) fn reveal_and_step(body:&super::W21BodyInput,ui:&egui::Ui,id:Id,hit:&super::Hit,
    row:Rect,painted:Option<Geometry>,row_clip:Rect,pending:Option<i32>)->Option<i32> {
    if !body.native {
        let field=painted.map_or(Rect::NOTHING,|g|g.field);
        body.activate(ui,id,hit,row,Some(field));
        return body.step(ui,id,hit,row,Some(field),pending);
    }
    let g=painted?;
    let clip=effective_clip(body,ui,row_clip);
    let scoped=super::W21BodyInput{native:true,active:native_input_live(body,ui),
        scrolling:body.scrolling,direction:body.direction,clip,reveal:std::cell::Cell::new(None)};
    scoped.reveal_range(ui,id,hit,row,g.control);
    let delta=scoped.step(ui,id,hit,row,Some(g.control),pending);
    if let Some(reveal)=scoped.reveal.get(){body.reveal.set(Some(reveal));}
    delta.filter(|_|control_visible(row,g.control,clip))
}

fn whole(rect:Rect,clip:Rect)->bool {
    rect.is_finite() && clip.is_finite() && rect.is_positive() && clip.is_positive() && clip.contains_rect(rect)
}
pub(in crate::bigpicture::settings) fn directions(allowed:bool,kind:Kind,slider:WideSlider,
    fraction:Option<f32>,(at_start,at_end):(bool,bool),control:Rect,clip:Rect)->(bool,bool) {
    let Some(frac)=fraction.filter(|v|(0.0..=1.0).contains(v))else{return (false,false);};
    if !allowed || !slider.enabled || slider.kind!=WideSliderKind::Keyboard(kind)
        || slider.steps!=kind.steps().len() || !whole(control,clip){return (false,false);}
    (!at_start && frac>0.0,!at_end && frac<1.0)
}

#[derive(Clone,Copy)]
struct Footer {
    pass:SettingsPaintPass, row:Id, visit:u64, opened:u64, wake:u64,
    control:Rect, clip:Rect, steps:(bool,bool),
}
fn footer_key(ctx:&Context)->Id {Id::unique(("w52-keyboard-rail-footer",ctx.viewport_id()))}
pub(in crate::bigpicture::settings) fn clear(ctx:&Context) {
    let key=footer_key(ctx);
    ctx.data_mut(|d|d.remove::<Footer>(key));
}
pub(in crate::bigpicture::settings) fn publish(ctx:&Context,row:Id,visit:u64,opened:u64,
    control:Rect,clip:Rect,steps:(bool,bool)) {
    if focus_kind(row).is_none(){return;}
    let key=footer_key(ctx);
    let stamp=Footer{pass:SettingsPaintPass::current(ctx),row,visit,opened,wake:current_wake_epoch(),control,clip,steps};
    ctx.data_mut(|d|d.insert_temp(key,stamp));
}
pub(in crate::bigpicture::settings) fn read(ctx:&Context,row:Id,visit:u64,opened:u64)->Option<(bool,bool)> {
    focus_kind(row)?;
    if ctx.viewport_id()!=egui::ViewportId::ROOT || ctx.will_discard(){return Some((false,false));}
    let key=footer_key(ctx);
    let pass=SettingsPaintPass::current(ctx);
    let wake=current_wake_epoch();
    let clip=ctx.content_rect();
    Some(ctx.data(|d|d.get_temp::<Footer>(key))
        .filter(|p|p.pass==pass && p.row==row && p.visit==visit && p.opened==opened
            && p.wake==wake && whole(p.control,p.clip.intersect(clip)))
        .map_or((false,false),|p|p.steps))
}

#[test]
fn w52_keyboard_rails_exact_steps_labels_geometry_and_adjustment() {
    use Kind::*;
    assert_eq!(Sensitivity.value(50),"0.5x");
    assert_eq!(Sensitivity.value(75),"0.75x");
    assert_eq!(Sensitivity.value(100),"1x");
    assert_eq!(Sensitivity.value(175),"1.75x");
    assert_eq!(Sensitivity.value(200),"2x");
    assert_eq!(Opacity.value(92),"92%");
    for kind in Kind::ALL {
        let steps=kind.steps();let min=steps[0];let max=steps[steps.len()-1];
        assert_eq!(kind.target(min,ChoiceChange::Step(-1)),None);
        assert_eq!(kind.target(max,ChoiceChange::Step(1)),None);
        assert_eq!(kind.target(max,ChoiceChange::Step(2)),None);
        assert_eq!(kind.target(min,ChoiceChange::Pick(steps.len())),None);
        for pair in steps.windows(2) {
            assert_eq!(kind.target(pair[0],ChoiceChange::Step(1)),Some(pair[1]));
            assert_eq!(kind.target(pair[1],ChoiceChange::Step(-1)),Some(pair[0]));
        }
        assert_eq!(kind.target(min,ChoiceChange::Pick(steps.len()-1)),Some(max));
    }
    assert_eq!(Opacity.target(92,ChoiceChange::Step(-1)),Some(90));
    assert_eq!(Opacity.target(92,ChoiceChange::Step(1)),Some(95));
    let ctx=Context::default();ui::install_fonts(&ctx);
    let mut textures = FrameTextures::default();
    ctx.options_mut(|options|options.max_passes=1.try_into().unwrap());
    for scale in [1.0,1.42,1.5] {
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1800.0,1100.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let p=ui.painter();
            for width in [1007.0*scale,310.0*scale] {
                for kind in Kind::ALL {
                    let label="Very long keyboard control label for a translated and larger layout";
                    let note="Long descriptive keyboard-only setting text wraps into its measured row rather than crossing the numeric value or rail.";
                    let lf=w::font(16.0*scale);let nf=w::font(12.0*scale);
                    let h=height(p,width,scale,label,note,&lf,&nf);
                    let row=Rect::from_min_size(pos2(2.0,2.0),vec2(width,h));
                    let g=geometry(row,scale).unwrap();
                    assert!(row.contains_rect(g.control) && !g.label.intersects(g.control));
                    let slider=WideSlider{kind:WideSliderKind::Keyboard(kind),steps:kind.steps().len(),enabled:true};
                    let frac=kind.fraction(kind.steps()[1]).unwrap();
                    let painted=draw(p,row,slider,Some(frac),label,note,&kind.value(kind.steps()[1]),true,scale,&lf,&nf,None).unwrap();
                    assert_eq!(painted.field,g.field);
                    assert_eq!(painted.control,g.control);
                    assert_eq!(super::settings_wide_slider_pick(slider,Some(frac),painted.field,scale,painted.field.left()),Some(0));
                    assert_eq!(super::settings_wide_slider_pick(slider,Some(frac),painted.field,scale,painted.field.right()),Some(kind.steps().len()-1));
                    assert_eq!(directions(true,kind,slider,Some(frac),(false,false),g.control,row),(true,true));
                    assert_eq!(directions(true,kind,slider,None,(false,false),g.control,row),(false,false));
                    assert_eq!(directions(true,kind,WideSlider{enabled:false,..slider},Some(frac),(false,false),g.control,row),(false,false));
                    assert_eq!(directions(true,kind,slider,Some(frac),(false,false),g.control,g.field),(false,false));
                }
            }
        });
        textures.with_frame(&mut out, |_, out| {
            assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                if text.galley.job.text=="Very long keyboard control label for a translated and larger layout"
                    && !text.galley.elided)));
            assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)
                if text.galley.job.text=="Long descriptive keyboard-only setting text wraps into its measured row rather than crossing the numeric value or rail."
                    && !text.galley.elided)));
        });
    }
}

#[test]
fn w52_keyboard_rails_actual_pointer_click_drag_and_return_reject_old_scope() {
    use egui::{Event,Modifiers,PointerButton};
    let kind=Kind::Sensitivity;
    for scale in [1.0,1.42,1.5] {
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1200.0,700.0));
        let row=Rect::from_min_size(pos2(20.0,30.0),vec2(700.0,64.0*scale));
        let g=geometry(row,scale).unwrap();
        let fraction=kind.fraction(100).unwrap();
        let rail=primitives::compute_sp_slider_geometry(g.field,fraction,scale);
        let end=pos2(rail.track.right(),g.field.center().y);
        let slider=WideSlider{kind:WideSliderKind::Keyboard(kind),steps:kind.steps().len(),enabled:true};
        let id=Id::unique(("bp-set-row",KEYBOARD,kind.key()));
        for case in 0..6 {
            let ctx=Context::default();
            let mut textures = FrameTextures::default();
            ctx.options_mut(|options|options.max_passes=1.try_into().unwrap());
            let start=if case==0 {end}else{rail.handle_center};
            let button=|pos,pressed|Event::PointerButton{pos,pressed,button:PointerButton::Primary,modifiers:Modifiers::NONE};
            let mut picks=Vec::new();
            for (phase,events) in [vec![Event::PointerMoved(start)],vec![button(start,true)],
                vec![Event::PointerMoved(end)],vec![button(end,false)]].into_iter().enumerate() {
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),events,
                    ..Default::default()},|ui|{
                    let retiring=phase>=2;
                    let visit=if retiring&&case==2{8}else{7};
                    let value=if retiring&&case==3{Some(0.6)}else{Some(fraction)};
                    let clip=if retiring&&case==4{Rect::from_min_max(screen.min,pos2(g.field.center().x,screen.bottom()))}
                        else{screen};
                    let body=super::W21BodyInput{native:true,active:!(retiring&&case==5),
                        scrolling:false,direction:None,clip,reveal:std::cell::Cell::new(None)};
                    let range=pointer_id(id,kind,visit,1,3,4,5,value);
                    picks.push(pick_pointer(&body,ui,range,row,row,Some(g),clip,slider,value,scale,true));
                });
                textures.finish(&mut out);
            }
            assert_eq!(picks,[None,None,None,(case<2).then_some(kind.steps().len()-1)],
                "stable actual click/drag once; old visit/value/clip/owner never acts, case {case}");
        }
    }
}

#[test]
fn m42m_keyboard_complete_ticks_gate_reveal_and_pointer_across_aperture() {
    use egui::{Event,Modifiers,PointerButton,TouchDeviceId,TouchId,TouchPhase};
    use super::{Dir,Hit};
    for scale in [1.0,1.42,1.5] {
        for kind in Kind::ALL {
            for (label,note) in [
                ("Very long keyboard control label", "A translated note wraps onto enough lines to exceed this small aperture. The printed control is unchanged."),
                ("键盘控制设置的长标签", "这段用于离线合成测试的长说明文本需要换行。正文说明区域比当前可见视区更高。"),
            ] {
                let ctx=Context::default();
                ui::install_fonts(&ctx);
                ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
                let mut textures=FrameTextures::default();
                let screen=Rect::from_min_size(pos2(0.,0.),vec2(1500.,1200.));
                let lf=FontId::proportional(16.*scale);
                let nf=FontId::proportional(12.*scale);
                let fraction=kind.fraction(kind.steps()[kind.steps().len()/2]);
                let slider=WideSlider{kind:WideSliderKind::Keyboard(kind),steps:kind.steps().len(),enabled:true};
                let id=Id::unique(("bp-set-row",KEYBOARD,kind.key()));
                let range=pointer_id(id,kind,7,1,3,4,5,fraction);
                let mut initial=None;
                let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui|{
                    let h=height(ui.painter(),310.*scale,scale,label,note,&lf,&nf);
                    let row=Rect::from_min_size(pos2(50.,50.),vec2(310.*scale,h));
                    let painted=draw(ui.painter(),row,slider,fraction,label,note,
                        &kind.value(kind.steps()[kind.steps().len()/2]),true,scale,&lf,&nf,None);
                    initial=painted.map(|g|(row,g));
                });
                textures.finish(&mut out);
                let (row,g)=initial.expect("actual measured rail");
                let clipped=Rect::from_min_max(pos2(row.left(),g.field.top()-11.*scale),
                    pos2(row.right(),g.field.bottom()+10.25*scale));
                let full=Rect::from_min_max(clipped.min,pos2(row.right(),g.control.bottom()+1.*scale));
                assert!(row.height()>full.height());
                assert!(clipped.contains_rect(g.field));
                assert!(clipped.contains_rect(g.field.expand2(vec2(0.,10.*scale))));
                assert!(!clipped.contains_rect(g.control));
                assert!(super::w21_body_visible(row,Some(g.field),clipped),"old field-only admission would pass");
                assert!(!control_visible(row,g.control,clipped));
                assert!(control_visible(row,g.control,full));
                let rail=primitives::compute_sp_slider_geometry(g.field,fraction.unwrap(),scale);
                let edge=|p,n,down| {
                    let t=Event::Touch{device_id:TouchDeviceId(7),id:TouchId(n),phase:if down{TouchPhase::Start}else{TouchPhase::End},pos:p,force:None};
                    let b=Event::PointerButton{pos:p,pressed:down,button:PointerButton::Primary,modifiers:Modifiers::NONE};
                    if down {vec![t,Event::PointerMoved(p),b]}else{vec![t,b,Event::PointerGone]}
                };
                let left=pos2(rail.track.left(),g.field.center().y);
                let right=pos2(rail.track.right(),g.field.center().y);
                let mut now=1.;
                let mut frame=|aperture:Rect,active:bool,scrolling:bool,confirm:bool,direction:Option<Dir>,
                    pending:Option<i32>,events:Vec<Event>| {
                    now+=1./60.;
                    let mut result=None;
                    let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(now),events,
                        ..Default::default()},|ui|{
                        let body=super::W21BodyInput{native:true,active,scrolling,direction,
                            clip:aperture,reveal:std::cell::Cell::new(None)};
                        let p=ui.painter().with_clip_rect(aperture);
                        let painted=draw(&p,row,slider,fraction,label,note,&kind.value(kind.steps()[kind.steps().len()/2]),
                            true,scale,&lf,&nf,None);
                        let hit=Hit{focused:true,activated:confirm,glow:0.,response:None};
                        let pick=pick_pointer(&body,ui,range,row,row,painted,aperture,slider,fraction,scale,true);
                        let step=reveal_and_step(&body,ui,id,&hit,row,painted,aperture,pending);
                        let repeated=if pending.is_some(){reveal_and_step(&body,ui,id,&hit,row,painted,aperture,pending)}else{None};
                        result=Some((painted,pick,step,repeated,body.reveal.get()));
                    });
                    let (mut any_tick,mut complete_tick)=(false,false);
                    textures.with_frame(&mut out,|_,out|{
                        for clipped_shape in &out.shapes {
                            if let egui::Shape::LineSegment{points,..}=&clipped_shape.shape
                                && points[0].x==points[1].x && points[0].y==g.field.bottom()+1.*scale
                                && points[1].y==g.control.bottom()-1.*scale {
                                any_tick=true;
                                complete_tick|=clipped_shape.clip_rect.contains(points[1]);
                            }
                        }
                    });
                    let (painted,pick,step,repeated,reveal)=result.expect("actual paint/input frame");
                    let painted=painted.expect("same source geometry");
                    assert_eq!((painted.field,painted.control),(g.field,g.control));
                    if aperture==clipped {assert!(any_tick && !complete_tick,"real tick ink is clipped");}
                    if aperture==full {assert!(any_tick && complete_tick,"real tick ink is visible");}
                    assert_eq!(repeated,None,"a directional edge cannot repeat in one frame");
                    (pick,step,reveal)
                };
                assert_eq!(frame(clipped,true,false,false,None,None,vec![]),(None,None,None));
                assert_eq!(frame(clipped,true,false,false,Some(Dir::Right),Some(1),vec![]),
                    (None,None,Some((id,g.control))));
                assert_eq!(frame(clipped,true,false,true,None,Some(-1),vec![]),(None,None,Some((id,g.control))));
                for events in [vec![Event::PointerMoved(right)],edge(right,1,true),edge(right,1,false)] {
                    assert_eq!(frame(clipped,true,false,false,None,None,events).0,None);
                }
                assert_eq!(frame(full,true,false,false,None,None,vec![Event::PointerMoved(right)]).0,None);
                assert_eq!(frame(full,true,false,false,None,None,edge(right,2,true)).0,None);
                assert_eq!(frame(clipped,true,false,false,None,None,vec![]).0,None);
                assert_eq!(frame(full,true,false,false,None,None,edge(right,2,false)).0,None,
                    "old held pointer after tick clip and recovery stays retired");
                for (dir,step) in [(Dir::Left,-1),(Dir::Right,1)] {
                    assert_eq!(frame(full,true,false,false,Some(dir),Some(step),vec![]),(None,Some(step),None));
                }
                assert_eq!(frame(full,true,false,true,None,Some(1),vec![]),(None,None,None));
                for (point,expect,touch) in [(left,0,3),(right,slider.steps-1,4)] {
                    assert_eq!(frame(full,true,false,false,None,None,vec![Event::PointerMoved(point)]).0,None);
                    assert_eq!(frame(full,true,false,false,None,None,edge(point,touch,true)).0,None);
                    assert_eq!(frame(full,true,false,false,None,None,edge(point,touch,false)).0,Some(expect));
                    assert_eq!(frame(full,true,false,false,None,None,vec![]).0,None);
                }
                assert_eq!(frame(full,false,false,false,Some(Dir::Right),Some(1),vec![]).1,None);
                assert_eq!(frame(full,true,true,false,Some(Dir::Left),Some(-1),vec![]).1,None);
            }
        }
    }
}

#[test]
fn m42m_keyboard_control_clip_rejects_nonfinite_and_preserves_small_rows() {
    for scale in [1.0,1.42,1.5] {
        let field=Rect::from_min_size(pos2(180.,100.),vec2(100.,24.*scale));
        let control=Rect::from_min_size(field.min,vec2(field.width(),36.*scale));
        let row=Rect::from_min_max(pos2(50.,10.),pos2(320.,control.bottom()+5.*scale));
        let partial=Rect::from_min_max(pos2(row.left(),field.top()-11.*scale),
            pos2(row.right(),field.bottom()+10.25*scale));
        let complete=Rect::from_min_max(partial.min,pos2(row.right(),control.bottom()+1.*scale));
        assert!(super::w21_body_visible(row,Some(field),partial));
        assert!(!control_visible(row,control,partial));
        assert!(control_visible(row,control,complete));
        let small=Rect::from_min_max(pos2(row.left(),control.top()-2.*scale),
            pos2(row.right(),control.bottom()+4.*scale));
        let tall_clip=Rect::from_min_max(pos2(row.left(),control.top()),
            pos2(row.right(),control.bottom()+10.*scale));
        assert!(tall_clip.contains_rect(control) && !tall_clip.contains_rect(small));
        assert!(!control_visible(small,control,tall_clip),"normal rows still require the whole row");
        assert!(!control_visible(row,control,Rect::NOTHING));
        let not_finite=Rect::from_min_max(pos2(f32::NAN,0.),pos2(1000.,1000.));
        assert_eq!(intersect_control_clips([complete,complete,not_finite,complete,complete]),Rect::NOTHING);
        assert_eq!(intersect_control_clips([complete,complete,partial,complete,complete]),partial);
    }
}

#[test]
fn w52_keyboard_rail_footer_and_pointer_retire_exact_visit_value_and_frame() {
    let ctx=Context::default();
    let mut textures = FrameTextures::default();
    ctx.options_mut(|options|options.max_passes=1.try_into().unwrap());
    let row=Id::unique(("bp-set-row",KEYBOARD,Kind::Sensitivity.key()));
    let other=Id::unique(("bp-set-row",KEYBOARD,Kind::Opacity.key()));
    let f=|visit,opened,owner,login,wake,value|pointer_id(row,Kind::Sensitivity,visit,opened,owner,login,wake,Some(value));
    let original=f(7,1,3,4,5,0.2);
    for next in [f(8,1,3,4,5,0.2),f(7,2,3,4,5,0.2),f(7,1,6,4,5,0.2),
        f(7,1,3,9,5,0.2),f(7,1,3,4,6,0.2),f(7,1,3,4,5,0.4)] {assert_ne!(original,next);}
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1000.0,500.0));
    let rect=Rect::from_min_size(pos2(50.0,50.0),vec2(240.0,36.0));
    for frame in 0..2 {
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert_eq!(read(ui.ctx(),row,7,1),Some((false,false)));
            if frame==0 {
                publish(ui.ctx(),row,7,1,rect,screen,(true,false));
                assert_eq!(read(ui.ctx(),row,7,1),Some((true,false)));
                assert_eq!(read(ui.ctx(),row,8,1),Some((false,false)));
                assert_eq!(read(ui.ctx(),row,7,2),Some((false,false)));
                assert_eq!(read(ui.ctx(),other,7,1),Some((false,false)));
                assert_eq!(read(ui.ctx(),Id::unique("unrelated"),7,1),None);
            }else{
                publish(ui.ctx(),row,7,1,rect,screen,(true,true));
                clear(ui.ctx());
                assert_eq!(read(ui.ctx(),row,7,1),Some((false,false)));
            }
        });
        textures.finish(&mut out);
    }
}

// Exercise the body's paint -> reveal -> step order with a synthetic sequence of
// focused rows. Drive idle frames only when the scroller or its caller owes one;
// blindly drawing a fixed number of frames hides the missing last-frame wake.
#[cfg(test)]
pub(in crate::bigpicture::settings) fn assert_settled_field(
    final_paint: impl Fn(f32, f32, bool) -> bool,
) {
    use crate::bigpicture::{focus::Scroller, settings::SettingsPageLayout};
    use egui::{Event, Modifiers, PointerButton};

    let kind = Kind::Sensitivity;
    let id = Id::unique(("bp-set-row", KEYBOARD, kind.key()));
    let slider = WideSlider { kind: WideSliderKind::Keyboard(kind), steps: kind.steps().len(), enabled: true };
    let fraction = kind.fraction(100);
    for scale in [1.0, 1.25, 1.42, 1.5] {
        for (width, reduced) in [(840.0, false), (310.0, false), (310.0, true)] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            paint::set_reduced_motion_ctx(&ctx, reduced);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1650.0, 1000.0));
            let clip = Rect::from_min_size(pos2(52.0, 43.0), vec2(width * scale, 320.0 * scale));
            let view = clip.height() - 8.0 * scale;
            let mut sc = Scroller::default();
            let mut paused = None;
            let mut now = 1.0;
            let mut last = None;
            let mut saw_animation = false;
            let mut saw_final_paint = false;

            // A twelve-row projection without a live preference store. Row 9
            // is the last active layout; the unregistered Trackpad Input heading
            // precedes 10 (trigger click) and 11 (sensitivity).
            let visits = (0..12).map(|i| (i, false)).chain([
                (10, false), (9, true), (10, true), (11, true),
                (10, false), (9, true), (10, false), (11, true),
            ]);
            for (slot, settle) in visits {
                for frame in 0..100 {
                    now += 1.0 / 60.0;
                    let mut wake = false;
                    let mut whole_row = false;
                    let mut arrows = (false, false);
                    let mut out = ctx.run_ui(egui::RawInput { time: Some(now),
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        let card = |i| match i {
                            11 => id,
                            10 => Id::unique(("bp-set-row", KEYBOARD, "osk-trigger-clicks")),
                            _ => id.with(("synthetic layout/setting", i)),
                        };
                        let rail_height = height(ui.painter(), clip.width(), scale,
                            "Dual-trackpad sensitivity", "Pointer speed when typing with trackpads",
                            &FontId::proportional(16.0 * scale), &FontId::proportional(12.0 * scale));
                        let y = |i: usize| 18.0 * scale + i as f32 * 73.0 * scale
                            + if i >= 10 { 48.0 * scale } else { 0.0 };
                        let h = if slot == 11 { rail_height } else { 64.0 * scale };
                        let row = Rect::from_min_size(pos2(clip.left(), clip.top() + y(slot) - sc.pos),
                            vec2(clip.width(), h));
                        whole_row = clip.contains_rect(row);
                        let scrolling = (sc.pos - sc.target).abs() > 0.5;
                        if slot == 11 {
                            let g = geometry(row, scale).expect("measured rail and value");
                            let painter = ui.painter().with_clip_rect(clip);
                            let painted_field = draw(&painter, row, slider, fraction, "Dual-trackpad sensitivity",
                                "Pointer speed when typing with trackpads", &kind.value(100), true, scale,
                                &FontId::proportional(16.0 * scale), &FontId::proportional(12.0 * scale), None).unwrap();
                            assert_eq!(painted_field.field, g.field);
                            assert_eq!(painted_field.control, g.control);
                            let body = super::W21BodyInput { native: true, active: true, scrolling,
                                direction: None, clip, reveal: std::cell::Cell::new(None) };
                            let steps = directions(!scrolling && control_visible(row,g.control,clip), kind,
                                slider, fraction, (false, false), g.control, clip);
                            publish(ui.ctx(), id, 7, 1, g.control, clip, steps);
                            arrows = read(ui.ctx(), id, 7, 1).unwrap();
                            if scrolling || !whole_row {
                                assert_eq!(arrows, (false, false), "no actionable arrows in transit");
                            }
                            if whole_row && !scrolling {
                                assert!(clip.contains_rect(g.value) && clip.contains_rect(g.control));
                                last = Some((row, g));
                            }
                        }
                        let (a, b) = SettingsPageLayout::follow_row(&mut paused,
                            Some((card(slot), y(slot), y(slot) + h)), false, frame == 0).unwrap();
                        let painted = sc.pos;
                        sc.reveal(a, b, view, 20.0 * scale);
                        sc.clamp(y(11) + rail_height + 60.0 * scale, view);
                        if reduced { sc.pos = sc.target; }
                        let moving = sc.step(ui);
                        let final_wake = final_paint(painted, sc.pos, moving);
                        saw_animation |= moving;
                        saw_final_paint |= final_wake;
                        wake = moving || final_wake;
                        if settle && !wake {
                            assert_eq!(painted, sc.target, "the frame at the destination was never painted");
                        }
                    });
                    textures.with_frame(&mut out, |_, out| {
                        if settle && !wake {
                            assert!(whole_row, "focus must fit after settling in either direction");
                            if slot == 11 {
                                assert_eq!(arrows, (true, true), "settled interior value");
                                let (_, g) = last.unwrap();
                                let track = primitives::compute_sp_slider_geometry(g.field, fraction.unwrap(), scale).track;
                                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                                    if r.rect == track && s.clip_rect.contains_rect(track))), "whole painted track");
                                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                                    if t.galley.job.text == "1x" && !t.galley.elided
                                        && clip.contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                                        && s.clip_rect.contains_rect(t.galley.rect.translate(t.pos.to_vec2())))),
                                    "complete, unelided value in real paint output");
                            }
                        }
                    });
                    if !settle || !wake { break; }
                    assert!(frame < 99, "no perpetual repaint");
                }
            }
            assert_eq!(saw_animation, !reduced);
            assert!(saw_final_paint);
            let (row, g) = last.expect("settled sensitivity geometry");
            let rail = primitives::compute_sp_slider_geometry(g.field, fraction.unwrap(), scale);
            let range = pointer_id(id, kind, 7, 1, 3, 4, 5, fraction);
            for (x, expect) in [(rail.track.left(), 0), (rail.track.right(), slider.steps - 1)] {
                let pos = pos2(x, g.field.center().y);
                let button = |pressed| Event::PointerButton { pos, pressed,
                    button: PointerButton::Primary, modifiers: Modifiers::NONE };
                let mut picks = Vec::new();
                for events in [vec![Event::PointerMoved(pos)], vec![button(true)], vec![button(false)]] {
                    now += 1.0 / 60.0;
                    let mut out = ctx.run_ui(egui::RawInput { time: Some(now),
                        screen_rect: Some(screen), focused: true, events, ..Default::default()
                    }, |ui| {
                        let body = super::W21BodyInput { native: true, active: true, scrolling: false,
                            direction: None, clip, reveal: std::cell::Cell::new(None) };
                        picks.push(pick_pointer(&body, ui, range, row, row, Some(g), clip, slider, fraction, scale, true));
                    });
                    textures.finish(&mut out);
                }
                assert_eq!(picks, [None, None, Some(expect)], "fresh settled rail click, exactly once");
            }
        }
    }
}

// BEGIN active layout editor
// Presentation only: this row never acquires a Globe/Quick Chat action.
// Reserve the icon's advance on the first note line, not a persistent column;
// each remaining line can use all of the measured text width.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutEditorNote {
    None,
    Unavailable,
    Globe,
}
impl LayoutEditorNote {
    fn from_state(allowed: bool, enabled_layouts: usize) -> Self {
        match (allowed, enabled_layouts > 1) {
            (false, _) => Self::Unavailable,
            (true, true) => Self::Globe,
            (true, false) => Self::None,
        }
    }
}

pub(in crate::bigpicture::settings) struct LayoutEditorCard {
    pub(in crate::bigpicture::settings) height: f32,
    pub(in crate::bigpicture::settings) pad: f32,
    button_size: egui::Vec2,
    stacked: bool,
    text_size: egui::Vec2,
    title: std::sync::Arc<egui::Galley>,
    note: Option<std::sync::Arc<egui::Galley>>,
    note_top: f32,
    globe: Option<Rect>,
}

impl LayoutEditorCard {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::bigpicture::settings) fn measure(
        p: &Painter,
        width: f32,
        scale: f32,
        title: &str,
        title_font: &FontId,
        note_font: &FontId,
        allowed: bool,
        enabled_layouts: usize,
        unavailable: &str,
        switch_hint: &str,
    ) -> Self {
        // This is the same token and fallback as the parent paints in the
        // button. Text scale belongs to title_font, not the rail scale.
        let edit = i18n::steam_loc_or("#Settings_Keyboard_ActiveKeyboards_Edit", t!("Edit"));
        Self::measure_with_caption(p, width, scale, title, title_font, note_font,
            allowed, enabled_layouts, unavailable, switch_hint, &edit)
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_with_caption(
        p: &Painter,
        width: f32,
        scale: f32,
        title: &str,
        title_font: &FontId,
        note_font: &FontId,
        allowed: bool,
        enabled_layouts: usize,
        unavailable: &str,
        switch_hint: &str,
        edit: &str,
    ) -> Self {
        let s = primitives::sanitize_scale(scale);
        let caption = p.layout_no_wrap(edit.to_owned(), title_font.clone(), Color32::PLACEHOLDER);
        let pixel = 1.0 / p.ctx().pixels_per_point();
        let ink_width = caption.size().x + pixel;
        // In a very narrow stacked card, spend excess padding before letters.
        // The caller uses the same pad on both sides of the caption.
        let pad = (12.0 * s).min(width * 0.08)
            .min(((width - ink_width) * 0.25).max(2.0 * s));
        let default_button = (160.0 * s).min(width * 0.38);
        let caption_width = ink_width + 2.0 * pad;
        let stacked = caption_width > default_button && width - 3.0 * pad - caption_width < width * 0.4;
        let max_button = (width - 2.0 * pad).max(1.0);
        let button_size = vec2(default_button.max(caption_width).min(max_button),
            (40.0 * s).max(caption.size().y + 8.0 * s + pixel));
        let text_width = (if stacked { max_button } else { width - 3.0 * pad - button_size.x }).max(1.0);
        let title = p.layout(title.to_owned(), title_font.clone(), Color32::PLACEHOLDER, text_width);
        let note_top = title.size().y + 3.0 * s;
        let mut globe = None;
        let note = match LayoutEditorNote::from_state(allowed, enabled_layouts) {
            LayoutEditorNote::None => None,
            LayoutEditorNote::Unavailable => Some(p.layout(
                unavailable.to_owned(), note_font.clone(), Color32::PLACEHOLDER, text_width,
            )),
            LayoutEditorNote::Globe => {
                let side = note_font.size.max(1.0);
                let reserve = side + 4.0 * s;
                let mut job = egui::text::LayoutJob::default();
                job.wrap.max_width = text_width;
                // At a degenerate width keep the spoken/textual meaning, not a
                // clipped icon. In ordinary widths the original copy is intact.
                let inset = if reserve <= text_width * 0.5 && !switch_hint.is_empty() {
                    reserve
                } else {
                    0.0
                };
                job.append(switch_hint, inset,
                    egui::TextFormat::simple(note_font.clone(), Color32::PLACEHOLDER));
                let galley = p.layout_job(job);
                if let Some(line) = galley.rows.first().filter(|_| inset > 0.0) {
                    let side = side.min(line.rect().height());
                    globe = Some(Rect::from_min_size(
                        pos2(0.0, note_top + line.rect().center().y - side * 0.5),
                        vec2(side, side),
                    ));
                }
                Some(galley)
            }
        };
        let text_height = note.as_ref().map_or(title.size().y, |g| note_top + g.size().y);
        let content_height = if stacked { text_height + pad + button_size.y }
            else { text_height.max(button_size.y) };
        Self { height: content_height + 2.0 * pad, pad, button_size, stacked,
            text_size: vec2(text_width, text_height), title, note, note_top, globe }
    }

    pub(in crate::bigpicture::settings) fn button(&self, row: Rect) -> Rect {
        let top = if self.stacked { row.bottom() - self.pad - self.button_size.y }
            else { row.center().y - self.button_size.y * 0.5 };
        Rect::from_min_size(pos2(row.right() - self.pad - self.button_size.x, top),
            self.button_size)
    }

    fn text(&self, row: Rect) -> Rect {
        let top = if self.stacked { row.top() + self.pad }
            else { row.center().y - self.text_size.y * 0.5 };
        Rect::from_min_size(pos2(row.left() + self.pad, top), self.text_size)
    }

    pub(in crate::bigpicture::settings) fn paint_text(&self, p: &Painter, row: Rect, ink: Color32, note_ink: Color32) {
        let text = self.text(row);
        let p = p.with_clip_rect(p.clip_rect().intersect(row).intersect(text));
        p.galley(text.min, self.title.clone(), ink);
        if let Some(note) = &self.note {
            p.galley(text.min + vec2(0.0, self.note_top), note.clone(), note_ink);
        }
        if let Some(globe) = self.globe {
            paint_layout_globe(&p, globe.translate(text.min.to_vec2()), note_ink);
        }
    }
}

fn paint_layout_globe(p: &Painter, bounds: Rect, ink: Color32) {
    use crate::bigpicture::steam_ui::osk::{SteamOskUtilityIcon, paint_steam_osk_utility_icon};
    paint_steam_osk_utility_icon(p, bounds, SteamOskUtilityIcon::Globe, ink, bounds.width()/24.0);
}

#[test]
fn w53_m43f_layout_globe_wrap_stays_outside_the_only_edit_target() {
    let ctx = Context::default();
    let mut textures = FrameTextures::default();
    for density in [1.0, 1.42, 1.5] {
        for (width, scale, text_scale, title, hint) in [
            (904.5, 1.0, 1.0, "Select Available Keyboards", "Use the Globe key to switch among active keyboards."),
            (264.0, 1.0, 1.5, "Claviers utilisables", "Utilisez la touche Globe pour passer d’un clavier actif à l’autre."),
            (300.0, 1.5, 1.5, "选择可用的键盘", "使用地球键在已启用的键盘之间切换。"),
        ] {
            for (allowed, count, expected) in [(true, 2, true), (true, 1, false), (false, 2, false)] {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 900.0))),
                    ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(density);
                let ink = Color32::from_rgb(224, 228, 234);
                let note_ink = Color32::from_rgb(164, 170, 174);
                let mut geom = None;
                let mut out = ctx.run_ui(input, |ui| {
                    let p = ui.painter();
                    let card = LayoutEditorCard::measure(p, width, scale, title,
                        &FontId::proportional(16.0 * scale * text_scale),
                        &FontId::proportional(12.0 * scale * text_scale),
                        allowed, count, "Unavailable", hint);
                    let row = Rect::from_min_size(pos2(30.0, 30.0), vec2(width, card.height));
                    card.paint_text(p, row, ink, note_ink);
                    let text = card.text(row);
                    let button = card.button(row);
                    let note = card.note.as_ref().map(|g| (g.text().to_owned(),
                        g.rows.first().map(|r| r.visuals.mesh_bounds.translate(r.pos.to_vec2())), g.rows.len(), g.elided));
                    geom = Some((row, text, button, card.globe, note));
                });
                textures.with_frame(&mut out, |frame, out| {
                    let (row, text, button, globe, note) = geom.unwrap();
                    assert!(row.contains_rect(button) && row.contains_rect(text));
                    assert!(!text.intersects(button));
                    let icons: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Mesh(mesh) if !mesh.vertices.is_empty()
                            && mesh.vertices.iter().all(|v| v.color == note_ink) =>
                            Some((mesh, s.clip_rect)),
                        _ => None,
                    }).collect();
                    assert_eq!(icons.len(), usize::from(expected));
                    if expected {
                        let (spoken, first, num_lines, elided) = note.unwrap();
                        let g = globe.unwrap();
                        assert_eq!(spoken, hint);
                        assert!(!elided);
                        assert!(first.unwrap().left() > g.right(), "the text must not paint under the icon");
                        if width < 300.0 { assert!(num_lines > 1); }
                        let g = g.translate(text.min.to_vec2());
                        assert!(text.contains_rect(g) && !g.intersects(button));
                        let (mesh, clip) = icons[0];
                        assert!(clip.contains_rect(g));
                        let drawn = mesh.calc_bounds();
                        assert!(drawn.is_positive() && g.contains_rect(drawn));
                        let mask = frame.image(mesh.texture_id).expect("resident OSK Globe mask");
                        assert_eq!(mask.size, [96, 96]);
                        assert!(mask.pixels.iter().any(|p| p.a() == 0));
                        assert!(mask.pixels.iter().any(|p| p.a() == 255));
                    } else {
                        assert!(globe.is_none());
                        assert_eq!(note.as_ref().map(|n| n.0.as_str()), (!allowed).then_some("Unavailable"));
                    }
                });
            }
        }
    }
}
#[test]
fn m57v_layout_editor_keeps_localized_caption_at_150_percent() {
    let ctx = Context::default();
    ui::install_fonts(&ctx);
    let mut textures = FrameTextures::default();
    for (width, density, text, title, note, edit, allowed) in [
        (905.0, 1.42, 1.0, "Select Available Keyboards", "Unavailable", "Edit", true),
        (312.0, 1.42, 1.0, "Select Available Keyboards", "Unavailable", "Edit", true),
        (312.0, 1.42, 1.5, "Выбор доступных клавиатур", "Настройка недоступна", "Редактировать", true),
        (265.0, 1.5, 1.5, "Claviers utilisables", "Indisponible", "Modifier", true),
        (210.0, 1.42, 1.5, "Выбор доступных клавиатур", "Настройка недоступна", "Редактировать", false),
        (312.0, 1.42, 1.0, "Select Available Keyboards", "Unavailable", "Edit", true),
    ] {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 900.0))),
            ..Default::default()
        };
        input.viewports.entry(egui::ViewportId::ROOT).or_default()
            .native_pixels_per_point = Some(density);
        let mut bounds = None;
        let mut out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            let font = FontId::proportional(16.0 * text);
            let card = LayoutEditorCard::measure_with_caption(p, width, 1.0, title,
                &font, &FontId::proportional(12.0 * text), allowed, 1, note, "", edit);
            let row = Rect::from_min_size(pos2(21.5, 30.25), vec2(width, card.height));
            let button = card.button(row);
            card.paint_text(p, row, Color32::WHITE, Color32::GRAY);
            let caption = paint::line(&p.with_clip_rect(button), button.center(),
                Align2::CENTER_CENTER, edit, font, Color32::WHITE,
                (button.width() - 2.0 * card.pad).max(1.0));
            bounds = Some((row, button, card.text(row), caption, card.stacked));
        });
        textures.with_frame(&mut out, |_, out| {
            let (row, button, labels, caption, stacked) = bounds.unwrap();
            assert!(row.contains_rect(button) && row.contains_rect(labels) && !labels.intersects(button), "{width}/{text}/{density}: label/action overlap or overflow");
            assert!(button.contains_rect(caption));
            if text == 1.0 {
                assert!(!stacked);
                assert!((button.width() - (160.0_f32).min(width * 0.38)).abs() < 0.001);
            }
            for expected in [Some(title), Some(edit), (!allowed).then_some(note)].into_iter().flatten() {
                let (shape, clip) = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == expected => Some((t, s.clip_rect)),
                    _ => None,
                }).expect("the current locale's caption is painted");
                assert!(!shape.galley.elided, "{width}/{text}/{density}: {expected}");
                let ink = shape.galley.rect.translate(shape.pos.to_vec2());
                assert!(clip.expand(1.0 / density).contains_rect(ink));
            }
        });
    }
}

// END active layout editor

#[test]
fn m48r_keyboard_manual_text_reflow_retires_old_rail_press_and_preserves_copy() {
    use crate::bigpicture::steam_ui::settings_paint::{
        publish_settings_text_preview, settings_text_scale_pct, text_scale_factor, with_text_scale,
    };
    use egui::{Event, Modifiers, PointerButton};

    let scale = 1.42;
    let width = 310.0 * scale;
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 1200.0));
    for (label, note) in [
        (
            "Adjust the speed used when typing with the left and right trackpads on the on-screen keyboard",
            "Choose how quickly the pointer moves across both halves of the on-screen keyboard. This explanation remains fully readable when the system uses enlarged text.",
        ),
        (
            "调整屏幕键盘上使用左右触控板输入时的指针移动速度",
            "选择使用左右触控板在屏幕键盘的不同区域之间移动时的指针速度。系统字体放大后也应完整保留这些说明文字。",
        ),
    ] {
        let kind = Kind::Sensitivity;
        let frac = kind.fraction(100);
        let slider = WideSlider { kind: WideSliderKind::Keyboard(kind), steps: kind.steps().len(), enabled: true };
        let id = Id::unique(("bp-set-row", KEYBOARD, kind.key()));
        let range = pointer_id(id, kind, 7, 1, 3, 4, 5, frac);
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut frame = |pct, events, clip: Rect, scrolling, pending| {
            let mut result = None;
            let mut input = egui::RawInput {
                screen_rect: Some(screen), focused: true, events, ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default()
                .native_pixels_per_point = Some(1.42);
            let mut out = ctx.run_ui(input, |ui| {
                publish_settings_text_preview(ui.ctx(), Some(pct));
                let factor = text_scale_factor(settings_text_scale_pct(ui.ctx()));
                let lf = with_text_scale(w::font(16.0 * scale), factor);
                let nf = with_text_scale(w::font(12.0 * scale), factor);
                assert_eq!(lf.size, 16.0 * scale * (f32::from(pct) / 100.0));
                let p = ui.painter().with_clip_rect(clip);
                let row = Rect::from_min_size(
                    pos2(48.0, 36.0), vec2(width, height(&p, width, scale, label, note, &lf, &nf)),
                );
                let g = draw(&p, row, slider, frac, label, note, &kind.value(100), true,
                    scale, &lf, &nf, None).expect("current measured and painted keyboard row");
                assert_eq!(g.control, geometry(row, scale).unwrap().control);
                assert!(row.contains_rect(g.label) && row.contains_rect(g.control));
                assert!(!g.label.intersects(g.value) && !g.label.intersects(g.control));

                let body = super::W21BodyInput { native: true, active: true, scrolling,
                    direction: None, clip, reveal: std::cell::Cell::new(None) };
                let hit = super::Hit { focused: true, activated: false, glow: 0.0, response: None };
                let pick = pick_pointer(&body, ui, range, row, row, Some(g), clip, slider, frac, scale, true);
                let step = reveal_and_step(&body, ui, id, &hit, row, Some(g), clip, pending);
                let arrows = directions(!scrolling && control_visible(row, g.control, clip),
                    kind, slider, frac, (false, false), g.control, clip);
                publish(ui.ctx(), id, 7, 1, g.control, clip, arrows);
                result = Some((row, g, pick, step, body.reveal.get(), read(ui.ctx(), id, 7, 1).unwrap()));
            });
            textures.with_frame(&mut out, |_, out| {
                let (row, g, pick, step, reveal, arrows) = result.unwrap();
                if clip.contains_rect(row) {
                    for expected in [label, note] {
                        let (shape, aperture) = out.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.job.text == expected => Some((t, s.clip_rect)),
                            _ => None,
                        }).expect("full label and description in actual paint");
                        assert!(!shape.galley.elided);
                        let within = shape.galley.rect.translate(shape.pos.to_vec2());
                        // One physical pixel allows egui's independent origin/clip rounding.
                        assert!(g.label.expand(1.0 / 1.42).contains_rect(within));
                        assert!(aperture.expand(1.0 / 1.42).contains_rect(within));
                    }
                }
                (row, g, pick, step, reveal, arrows)
            })
        };
        let (old_row, old, ..) = frame(100, vec![], screen, false, None);
        let (large_row, large, ..) = frame(150, vec![], screen, false, None);
        assert!(large_row.height() > old_row.height() && large.control.top() > old.control.top());
        let end = |g: Geometry| pos2(
            primitives::compute_sp_slider_geometry(g.field, frac.unwrap(), scale).track.right(),
            g.field.center().y,
        );
        let (a, b) = (end(old), end(large));
        let button = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        assert_eq!(frame(100, vec![Event::PointerMoved(a)], screen, false, None).2, None);
        assert_eq!(frame(100, vec![button(a, true)], screen, false, None).2, None);
        assert_eq!(frame(150, vec![Event::PointerMoved(b)], screen, false, None).2, None);
        assert_eq!(frame(150, vec![button(b, false)], screen, false, None).2, None,
            "a held press cannot migrate to different painted geometry");

        let clipped = Rect::from_min_max(screen.min, pos2(screen.right(), large.field.bottom()));
        let (_, _, _, hidden_step, reveal, hidden_arrows) = frame(150, vec![], clipped, false, Some(1));
        assert_eq!(hidden_step, None);
        assert_eq!(hidden_arrows, (false, false));
        assert_eq!(reveal.map(|(row_id, _)| row_id), Some(id), "reveal preserves logical row focus");
        assert_eq!(frame(150, vec![], screen, true, Some(1)).3, None);
        let (_, _, _, visible_step, _, arrows) = frame(150, vec![], screen, false, Some(1));
        assert_eq!(visible_step, Some(1));
        assert_eq!(arrows, (true, true));
        assert_eq!(frame(150, vec![Event::PointerMoved(b)], screen, false, None).2, None);
        assert_eq!(frame(150, vec![button(b, true)], screen, false, None).2, None);
        assert_eq!(frame(150, vec![button(b, false)], screen, false, None).2, Some(slider.steps - 1));
        assert_eq!(frame(150, vec![], screen, false, None).2, None);
    }
}
