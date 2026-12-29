//! Visit-local friend status action card. No transport or global draft.
use crate::bigpicture::{BigPicture, Frame, focus::Place, input::Press, osk, paint};
use client::{FriendThreadActionOffer, FriendThreadActionPending};
use client::feed::{FriendThreadIntent, FriendThreadRating};
use egui::{Color32, Context, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

const LIMIT: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice { Edit, PrepareReply, PrepareRating(bool), Confirm, Cancel }

pub(super) struct Editor {
    keyboard: osk::OskState,
    input: Option<(u64, osk::OskInput)>,
    opened: u64,
    target: Id,
}

#[derive(Default)]
pub(super) struct Actions {
    pub(super) availability: (Option<bool>, Option<FriendThreadRating>),
    pub(super) draft: String,
    pub(super) editor: Option<Editor>,
    pub(super) offer: Option<FriendThreadActionOffer>,
    pub(super) pending: Option<FriendThreadActionPending>,
    pub(super) sending: bool,
    pub(super) feedback: Option<&'static str>,
    revision: u64,
    return_tag: Option<&'static str>,
}

fn valid_reply(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 4000 && text.chars().count() <= LIMIT
        && text.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

impl Actions {
    pub(super) fn advance(&mut self) { self.revision = self.revision.saturating_add(1); }
    pub(super) fn engaged(&self) -> bool {
        self.editor.is_some() || self.pending.is_some() || self.offer.is_some() || !self.draft.is_empty()
    }
    pub(super) fn cancel(&mut self) {
        let uncertain = self.sending;
        self.editor = None;
        self.pending = None;
        self.offer = None;
        self.sending = false;
        self.draft.clear();
        self.feedback = uncertain.then_some("Action unconfirmed. Reload before trying again.");
        if uncertain { self.availability=(None,None); }
        self.advance();
    }
    pub(super) fn focus(&self,scope: Id) -> Id { scope.with(("thread-action-card", self.return_tag.unwrap_or("reply"))) }
    pub(super) fn set_return(&mut self, choice:Choice) {
        self.return_tag=Some(if matches!(choice,Choice::PrepareRating(_)) {"rating"} else {"reply"});
    }
    pub(super) fn open_editor(&mut self, ctx: &Context, scope: Id) {
        self.advance();
        let mut keyboard = osk::OskState::local_draft();
        let target = scope.with(("thread-local-reply", self.revision));
        keyboard.sync_target(target, &self.draft);
        keyboard.discard_presses();
        self.editor = Some(Editor { keyboard, input: None, opened: ctx.cumulative_frame_nr(), target });
    }
    pub(super) fn route_editor(&mut self, ctx: &Context, presses: &mut Vec<(Press, bool)>) {
        let Some(editor) = self.editor.as_mut() else { return; };
        let mut input = osk::OskInput::default();
        // Ambiguous batches cannot type/finish on the same release.
        if presses.len()==1 { let (press,from_keys)=presses[0]; input.handle_press(press,from_keys); }
        else if presses.iter().any(|(p,_)|*p==Press::B) {input.back=true;}
        // No ordinary page controls, screenshot or save-clip through a private draft.
        // Guide/QAM are handled by the parent after retiring this exact draft.
        presses.clear();
        editor.input = Some((ctx.cumulative_frame_nr(), input));
    }
    pub(super) fn draw_editor(&mut self, bp: &mut BigPicture, ui: &Ui, f: &Frame, scope: Id) {
        let Some(ed) = self.editor.as_mut() else { return; };
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let bounds = f.view.intersect(ui.clip_rect());
        let stable = ctx.current_pass_index() == 0 && !ctx.will_discard();
        if !bounds.is_finite() || !bounds.is_positive() || !f.s.is_finite() || f.s<=0.0 {
            ed.keyboard.discard_presses();
            self.editor=None;
            self.draft.clear();
            self.advance();
            bp.focus.take_press();
            return;
        }
        let input = ed.input.take().filter(|(n, _)| *n == frame).map(|(_, e)| e);
        let owned = stable && frame > ed.opened && input.is_some() && ed.keyboard.accepts_input(ctx);
        let input = input.unwrap_or_default();
        let cancel_edge=input.back || input.toggle;
        let before = self.draft.clone();
        // This visit-local field does not issue a launcher clipboard request
        // or accept a delayed provider reply. Physical Text/IME uses the local
        // editor only. A Paste event has no current scoped provider proof here.
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
        if owned && !input.back && !input.toggle {
            osk::edit_template_search_physical(&mut ed.keyboard, &mut self.draft, ctx,
                i18n::language() == i18n::Lang::SimplifiedChinese);
        } else {
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_) | egui::Event::Ime(_))));
        }
        let field_w = bounds.width().min(900.0*f.s).max(1.0);
        let field = Rect::from_min_size(pos2(bounds.center().x-field_w*0.5,bounds.top()+12.0*f.s),
            vec2(field_w, (bounds.height()*0.24).min(108.0*f.s).max(1.0)));
        let p=ui.painter().with_clip_rect(bounds);
        p.rect_filled(bounds, 0.0, Color32::from_rgb(21,28,38));
        p.rect_filled(field, 4.0*f.s, Color32::from_rgb(43,53,67));
        // The existing local single-line editor scrolls horizontally to
        // its real scalar caret instead of clipping long replies at the end.
        osk::paint_single_line_field(&p,field.shrink(8.0*f.s),&self.draft,t!("Reply"),
            w::font(18.0*f.s),&f.t,f.now,true,ed.keyboard.caret,ed.keyboard.selected_all);
        ed.keyboard.field_rect=Some(field);
        ed.keyboard.sync_target(ed.target,&self.draft);
        let composing=ed.keyboard.composing();
        let mut child=ui.new_child(egui::UiBuilder::new().id_salt(ed.target).max_rect(bounds));
        child.set_clip_rect(bounds);
        let ops=osk::draw_overlay(&mut ed.keyboard, &child, &f.t, f.s, bounds, f.now,
            t!("Done"), if owned { input } else { Default::default() });
        let single=ops.len()==1;
        let mut close=false;
        let mut apply=false;
        if owned {
            for op in ops {
                let out=osk::apply_overlay_action(&mut ed.keyboard,&mut self.draft,op,Some(LIMIT),false);
                if out.hide { close=true; break; }
                if out.submitted && single && !composing && !ed.keyboard.composing()
                    && before==self.draft { apply=true; break; }
                // Never use out.request_paste/copy/cut: no current provider receipt.
            }
        } else { ed.keyboard.discard_presses(); }
        if self.draft.chars().count()>LIMIT || self.draft.len()>4000 {
            self.draft=before.clone();
            ed.keyboard.sync_target(ed.target,&self.draft);
            ed.keyboard.discard_presses();
            self.feedback=Some("Reply is too long.");
        }
        if owned && cancel_edge && !composing && !ed.keyboard.has_extended_popup() { close=true; }
        if close || apply {
            self.editor=None;
            if close && !apply { self.draft.clear(); }
            self.advance();
            bp.focus.current=Some(scope.with(("thread-action-card",if apply && valid_reply(&self.draft) {"prepare"} else {"reply"})));
            bp.focus.by_pointer=false;
        }
        bp.focus.take_press();
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

fn button(bp:&mut BigPicture,ui:&Ui,s:f32,dim:Color32,scope:Id,rev:u64,tag:&'static str,label:&str,
    left:f32,y:f32,width:f32,bounds:Rect,enabled:bool)->(f32,bool)
{
    let p=ui.painter().with_clip_rect(bounds);
    let mut job=egui::text::LayoutJob::simple(label.to_owned(),w::font(19.0*s),Color32::WHITE,(width-20.0*s).max(1.0));
    job.wrap.break_anywhere=true;
    let galley=p.layout_job(job);
    let height=(48.0*s).max(galley.size().y+16.0*s).max(paint::MIN_HIT_TARGET_PX);
    let rect=Rect::from_min_size(pos2(left,y),vec2(width,height));
    let id=scope.with(("thread-action-card",tag));
    let visible=enabled && bounds.contains_rect(super::detail_secondary_hit_rect(rect));
    let controller=super::detail_secondary_controller(bp,id);
    if !enabled && bp.focus.current==Some(id) { bp.focus.take_press(); }
    let hit=bp.focus.item(ui,id,rect,if visible {bounds} else {Rect::NOTHING},Place::Page);
    let activated=super::observe_detail_gesture(ui, ("thread-action-card",id),
        Some(scope.with((tag,rev))),rect,bounds,&hit,visible,controller);
    p.rect_filled(rect,0.0,if hit.focused && enabled {Color32::from_rgb(68,100,135)} else {Color32::from_rgb(42,52,68)});
    p.galley(rect.center()-galley.size()*0.5,galley,if enabled {Color32::WHITE} else {dim});
    if hit.focused && enabled { bp.focus.ring_around(rect,0.0); }
    (rect.bottom()+8.0*s,activated)
}

// Pure presentation; the caller decides if the actual current visit may
// prepare/confirm. No Home storage, shared editor or network action.
pub(super) fn draw(actions:&Actions,bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Id,author:&str,status:&str,
    left:f32,width:f32,mut y:f32,bounds:Rect,active:bool)->(f32,Option<Choice>)
{
    let p=ui.painter().with_clip_rect(bounds);
    let s=f.s;
    let mut choice=None;
    let text=|y:f32, value:&str| paint::wrapped(&p,pos2(left,y),value,w::font(18.0*s),Color32::WHITE,width,usize::MAX).bottom()+8.0*s;
    if let Some(feedback)=actions.feedback { y=text(y,&i18n::tr_dyn(feedback)); }
    let mut row=|bp:&mut BigPicture,y:f32,tag,label:&str,enabled,c| {
        let (bottom,accepted)=button(bp,ui,s,f.t.text_dim,scope,actions.revision,tag,label,left,y,width,bounds,active&&enabled);
        if accepted && choice.is_none() {choice=Some(c);}
        bottom
    };
    if let Some(offer)=actions.offer.as_ref() {
        y=text(y,author);
        y=text(y,status);
        match offer.intent() {
            FriendThreadIntent::Reply(reply)=>{y=text(y,t!("Reply")); y=text(y,reply);}
            FriendThreadIntent::SetUpvoted(v)=>{ let label=if *v {t!("Like").to_owned()} else {i18n::tr_dyn("Remove like")}; y=text(y,&label); }
        }
        if let Some(rating)=offer.rating() { y=text(y,&format!("{}: {}",t!("Likes"),rating.upvotes)); }
        y=row(bp,y,"confirm",t!("Confirm"),offer.is_live(),Choice::Confirm);
        y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
    } else if actions.pending.is_some() {
        y=text(y,&i18n::tr_dyn(if actions.sending {"Waiting for confirmation"} else {"Checking thread"}));
        y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
    } else {
        let (can_post,rating)=actions.availability;
        if !actions.draft.is_empty() { y=text(y,&actions.draft); }
        y=row(bp,y,"reply",t!("Reply"),can_post==Some(true),Choice::Edit);
        if !actions.draft.is_empty() {
            y=row(bp,y,"prepare",&i18n::tr_dyn("Review reply"),can_post==Some(true)&&valid_reply(&actions.draft),Choice::PrepareReply);
            y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
        }
        if let Some(rating)=rating {
            let label=format!("{} · {}",if rating.upvoted {i18n::tr_dyn("Remove like")} else {t!("Like").into()},rating.upvotes);
            y=row(bp,y,"rating",&label,true,Choice::PrepareRating(!rating.upvoted));
        } else { y=text(y,&format!("{}: {}",t!("Likes"),t!("Unavailable"))); }
        if can_post!=Some(true) { y=text(y,&format!("{}: {}",t!("Reply"),t!("Unavailable"))); }
    }
    (y+12.0*s,choice)
}

#[cfg(test)]
#[test]
fn w52_detail_reply_validation_keeps_empty_control_and_unicode_limits() {
    assert!(!valid_reply(" \n\t"));
    assert!(valid_reply("fixture 中文"));
    assert!(!valid_reply("bad\u{0}"));
    assert!(valid_reply(&"🙂".repeat(1000)));
    assert!(!valid_reply(&"🙂".repeat(1001)));
    let mut state=Actions::default();
    state.draft="synthetic".into();
    state.cancel();
    assert!(!state.engaged());
    assert_eq!(state.availability,(None,None));
    state.availability=(Some(true),Some(FriendThreadRating{upvoted:true,upvotes:1}));
    state.sending=true;
    state.cancel();
    assert_eq!(state.availability,(None,None));
    assert!(state.feedback.is_some());
}

#[cfg(test)]
#[test]
fn w52_detail_thread_local_editor_owns_only_its_fresh_batch() {
    let ctx=Context::default();
    let scope=Id::new("synthetic-thread");
    let mut state=Actions::default();
    state.set_return(Choice::PrepareRating(true));
    assert_eq!(state.focus(scope),scope.with(("thread-action-card","rating")));
    state.set_return(Choice::Edit);
    state.open_editor(&ctx,scope);
    let mut presses=vec![(Press::A,false),(Press::Move(crate::bigpicture::focus::Dir::Down),false)];
    state.route_editor(&ctx,&mut presses);
    let input=state.editor.as_ref().unwrap().input.unwrap().1;
    assert!(presses.is_empty()&&!input.confirm&&input.dir.is_none());
    let mut presses=vec![(Press::B,false)];
    state.route_editor(&ctx,&mut presses);
    assert!(presses.is_empty()&&state.editor.as_ref().unwrap().input.unwrap().1.back);
    state.cancel();
    assert!(!state.engaged());
}

#[cfg(test)]
#[test]
fn w52_detail_thread_confirm_requires_new_full_painted_revision_at_all_scales() {
    use egui::{Pos2,RawInput};
    let scope=Id::new("synthetic-thread-confirm");
    let id=scope.with(("thread-action-card","confirm"));
    for scale in [1.0,1.42,1.5] {
        let ctx=Context::default();
        ui::install_fonts(&ctx);
        let view=Rect::from_min_size(Pos2::ZERO,vec2(640.0,360.0));
        let clipped=Rect::from_min_max(view.min,pos2(640.0,90.0));
        let mut bp=BigPicture::default();
        for (rev,fresh,clip,allowed,expected) in [
            (1,true,view,true,false),(1,true,view,true,true),
            (2,true,view,true,false),(2,true,view,true,true),
            (2,true,clipped,true,false),(2,true,view,true,false),
            (2,true,view,false,false),(2,true,view,true,false),
            (2,true,view,true,true)
        ] {
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                ui.set_clip_rect(clip);
                bp.focus.current=Some(id);
                bp.focus.by_pointer=false;
                bp.recording_fresh_a=fresh;
                bp.focus.begin(ui,None,fresh);
                let (bottom,accepted)=button(&mut bp,ui,scale,Color32::GRAY,scope,rev,"confirm",
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,clip,allowed);
                assert!(bottom>=80.0+48.0*scale);
                assert_eq!(accepted,expected);
                bp.focus.end(&[id],id);
            });
            out.textures_delta.clear();
        }
    }
}
