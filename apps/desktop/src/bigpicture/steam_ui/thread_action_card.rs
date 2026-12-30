//! Visit-local friend status action card. No transport or global draft.
use crate::bigpicture::{BigPicture, Frame, focus::Place, input::Press, osk, paint};
use client::{FriendThreadActionOffer, FriendThreadActionPending};
use client::feed::{FriendThreadIntent, FriendThreadRating};
use egui::{Color32, Context, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

const LIMIT: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum Choice { Edit, PrepareReply, PrepareRating(bool), Confirm, Cancel }

pub(in crate::bigpicture) struct Editor {
    keyboard: osk::OskState,
    input: Option<(u64, osk::OskInput)>,
    opened: u64,
    target: Id,
    // Local to this exact editor. Retained across keyboard reflow, not visits.
    scroll_y: f32,
    blurred: Option<BlurCursor>,
}

#[derive(Clone, Copy)]
struct BlurCursor {
    target: Id,
    viewport: egui::ViewportId,
    cursor: Option<osk::ActivityCursor>,
}

fn context_witness(target: Id) -> Id { target.with("thread-editor-context") }

pub(in crate::bigpicture) fn focus_only_blur(ctx: &Context) -> bool {
    !crate::bigpicture::handoff::focused(ctx)
        && ctx.input(|i| i.viewport().minimized != Some(true))
}

impl Editor {
    fn pause_focus(&mut self, ctx: &Context, draft: &str) {
        if self.blurred.is_none() {
            self.blurred = Some(BlurCursor { target: self.target, viewport: ctx.viewport_id(),
                cursor: self.keyboard.activity_cursor(self.target, draft) });
        }
        self.input = None;
        // The shared OSK retires composition, candidate undo, selection
        // surface, held triggers and pending input on real focus loss.
        self.keyboard.accepts_input(ctx);
        self.keyboard.discard_presses();
    }

    /// Call only after this exact field was registered in a fresh visible
    /// pass. This frame never consumes text, IME, or a review/input edge.
    fn resume_focus(&mut self, ctx: &Context, draft: &str) {
        if let Some(saved) = self.blurred.take()
            && saved.target == self.target && saved.viewport == ctx.viewport_id()
            && ctx.data(|d| d.get_temp::<bool>(context_witness(self.target)) == Some(true))
            && let Some(cursor) = saved.cursor.filter(|c| c.current(draft))
        {
            self.keyboard.restore_activity_cursor(draft, cursor);
        }
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct Actions {
    pub(in crate::bigpicture) availability: (Option<bool>, Option<FriendThreadRating>),
    pub(in crate::bigpicture) draft: String,
    pub(in crate::bigpicture) cursor: Option<osk::ActivityCursor>,
    pub(in crate::bigpicture) editor: Option<Editor>,
    pub(in crate::bigpicture) offer: Option<FriendThreadActionOffer>,
    pub(in crate::bigpicture) pending: Option<FriendThreadActionPending>,
    pub(in crate::bigpicture) sending: bool,
    pub(in crate::bigpicture) feedback: Option<&'static str>,
    revision: u64,
    return_tag: Option<&'static str>,
}

pub(in crate::bigpicture) fn valid_reply(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 4000 && text.chars().count() <= LIMIT
        && text.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

// The local keyboard's Done is review-only. A composition, physical
// edit, or mixed overlay batch must not promote a draft in that same frame.
fn reply_review_allowed(
    submitted: bool, single: bool, composing_before: bool, composing_after: bool,
    unchanged: bool, physical_edit: bool,
) -> bool {
    submitted && single && !composing_before && !composing_after && unchanged && !physical_edit
}

// A hidden or stale field from the other layout cannot own a review edge.
fn reply_field_painted(detail: bool, home_painted: bool, detail_painted: bool) -> bool {
    if detail { detail_painted } else { home_painted }
}

#[cfg(test)]
#[test]
fn w52_detail_reply_candidate_review_requires_its_own_later_edge() {
    for detail in [false, true] {
        for home in [false, true] {
            for detail_field in [false, true] {
                let painted = reply_field_painted(detail, home, detail_field);
                let active_layout_painted = matches!((detail,home,detail_field), (false,true,_) | (true,_,true));
                assert_eq!(painted && reply_review_allowed(true,true,false,false,true,false), active_layout_painted);
                assert!(!(painted && reply_review_allowed(true,true,false,false,true,true)));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w52_thread_reply_candidate_review_requires_its_own_later_edge() {
    assert!(reply_review_allowed(true, true, false, false, true, false));
    // A same-text physical edit can preserve bytes but still owns this frame.
    assert!(!reply_review_allowed(true, true, false, false, true, true));
    for (submitted, single, composing_before, composing_after, unchanged, physical_edit) in [
        (false,true,false,false,true,false),
        (true,false,false,false,true,false),
        (true,true,true,false,true,false),
        (true,true,false,true,true,false),
        (true,true,false,false,false,false),
        (true,true,false,false,true,true),
    ] {
        assert!(!reply_review_allowed(submitted,single,composing_before,composing_after,unchanged,physical_edit));
    }
}

impl Actions {
    pub(in crate::bigpicture) fn advance(&mut self) { self.revision = self.revision.saturating_add(1); }
    pub(in crate::bigpicture) fn busy(&self) -> bool {
        self.editor.is_some() || self.pending.is_some() || self.offer.is_some() || self.sending
    }
    pub(in crate::bigpicture) fn engaged(&self) -> bool {
        self.busy() || !self.draft.is_empty()
    }
    pub(in crate::bigpicture) fn cancel_transient(&mut self, feedback: Option<&'static str>) {
        debug_assert!(!self.sending);
        self.editor = None;
        self.pending = None;
        self.offer = None;
        self.sending = false;
        self.feedback = feedback;
        self.advance();
    }
    pub(in crate::bigpicture) fn cancel(&mut self) {
        let uncertain = self.sending;
        self.editor = None;
        self.pending = None;
        self.offer = None;
        self.sending = false;
        self.draft.clear();
        self.cursor = None;
        self.feedback = uncertain.then_some("Action unconfirmed. Reload before trying again.");
        if uncertain { self.availability=(None,None); }
        self.advance();
    }
    pub(in crate::bigpicture) fn focus(&self,scope: Id) -> Id { scope.with(("thread-action-card", self.return_tag.unwrap_or("reply"))) }
    pub(super) fn retired_focus(&self, scope: Id, focus: Option<Id>, visible: bool) -> bool {
        let Some(focus) = focus else { return false; };
        let (can_post, rating) = self.availability;
        let rows = if let Some(offer) = self.offer.as_ref() {
            [false, false, false, offer.is_live(), true]
        } else if self.pending.is_some() {
            [false, false, false, false, true]
        } else {
            [can_post == Some(true), can_post == Some(true) && valid_reply(&self.draft),
                rating.is_some(), false, !self.draft.is_empty()]
        };
        ["reply", "prepare", "rating", "confirm", "cancel"].into_iter().zip(rows)
            .any(|(tag, present)| focus == scope.with(("thread-action-card", tag)) && !(visible && present))
    }
    pub(in crate::bigpicture) fn set_return(&mut self, choice:Choice) {
        self.return_tag=Some(if matches!(choice,Choice::PrepareRating(_)) {"rating"} else {"reply"});
    }
    pub(in crate::bigpicture) fn open_editor(&mut self, ctx: &Context, scope: Id) {

        self.advance();
        let mut keyboard = osk::OskState::local_draft();
        let target = scope.with(("thread-local-reply", self.revision));
        keyboard.bind_activity_cursor(target, &self.draft, self.cursor);
        keyboard.discard_presses();
        ctx.data_mut(|d| d.insert_temp(context_witness(target), true));
        self.editor = Some(Editor { keyboard, input: None, opened: ctx.cumulative_frame_nr(), target,
            scroll_y: 0.0, blurred: None });
    }
    pub(in crate::bigpicture) fn pause_editor_focus(&mut self, ctx: &Context) {
        if let Some(editor) = self.editor.as_mut() {
            editor.pause_focus(ctx, &self.draft);
        }
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_)
            | egui::Event::Ime(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
    }

    pub(in crate::bigpicture) fn route_editor(&mut self, ctx: &Context, presses: &mut Vec<(Press, bool)>) {
        let Some(editor) = self.editor.as_mut() else { return; };
        if editor.blurred.is_some() {
            // Refocus is not fresh input. The actual visible field must be
            // painted and restore/retire its selection first.
            presses.clear();
            editor.input = None;
            editor.keyboard.discard_presses();
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_)
                | egui::Event::Ime(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
            return;
        }
        let mut input = osk::OskInput::default();
        // Ambiguous batches cannot type/finish on the same release.
        if presses.len()==1 { let (press,from_keys)=presses[0]; input.handle_press(press,from_keys); }
        else if presses.iter().any(|(p,_)|*p==Press::B) {input.back=true;}
        // No ordinary page controls, screenshot or save-clip through a private draft.
        // Guide/QAM are handled by the parent after retiring this exact draft.
        presses.clear();
        editor.input = Some((ctx.cumulative_frame_nr(), input));
    }
    pub(in crate::bigpicture) fn draw_editor(&mut self, bp: &mut BigPicture, ui: &mut Ui, f: &Frame, scope: Id) {
        self.draw_editor_inner(bp, ui, f, scope, false);
    }

    pub(super) fn draw_editor_detail(&mut self, bp: &mut BigPicture, ui: &mut Ui, f: &Frame, scope: Id) {
        self.draw_editor_inner(bp, ui, f, scope, true);
    }

    fn draw_editor_inner(&mut self, bp: &mut BigPicture, ui: &mut Ui, f: &Frame, scope: Id, detail: bool) {
        let Some(ed) = self.editor.as_mut() else { return; };
        // Keep the same context without retaining a borrow of the parent UI
        // across new_child's mutable access.
        let ctx = &ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let bounds = f.view.intersect(ui.clip_rect());
        let stable = ctx.current_pass_index() == 0 && !ctx.will_discard();
        // Home keeps its scoped field and caret. Detail is positioned from
        // the actual current keyboard paint below, never the predicted dock.
        let home_field = (!detail).then(|| editor_field(ctx,bounds,f.s,&ed.keyboard)).flatten();
        if !bounds.is_finite() || !bounds.is_positive() || !f.s.is_finite() || f.s <= 0.0
            || (!detail && home_field.is_none())
        {
            if stable {
                self.editor=None;
                self.advance();
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e,egui::Event::Text(_)
                    | egui::Event::Ime(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
                bp.focus.current=Some(scope.with(("thread-action-card","reply")));
                bp.focus.take_press();
                bp.recording_fresh_a=false;
                ctx.request_repaint();
            }
            return;
        }
        let input = ed.input.take().filter(|(n, _)| *n == frame).map(|(_, e)| e);
        let presented = ui.is_visible() && ui.is_enabled() && ui.opacity() >= 0.99;
        if stable && focus_only_blur(ctx) {
            ed.pause_focus(ctx, &self.draft);
        }
        let focused = ed.keyboard.accepts_input(ctx);
        let owned = stable && presented && frame > ed.opened && input.is_some()
            && focused && ed.blurred.is_none();
        let input = input.unwrap_or_default();
        let before = self.draft.clone();
        let before_edit = ed.keyboard.activity_cursor(ed.target,&self.draft);
        // This visit-local field does not issue a launcher clipboard request
        // or accept a delayed provider reply. Physical Text/IME uses the local
        // editor only. A Paste event has no current scoped provider proof here.
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
        if owned {
            // Even on Back, let the IME owner see the frame before stripping
            // text. A coalesced preedit/cancel belongs to the composition,
            // not the editor below it. The overlay owns that cancellation.
            ed.keyboard.route_activity_ime(ctx,ed.target);
        }
        if owned && !input.back && !input.toggle {
            osk::edit_template_search_physical(&mut ed.keyboard, &mut self.draft, ctx,
                i18n::language() == i18n::Lang::SimplifiedChinese);
        } else {
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_) | egui::Event::Ime(_))));
        }
        let p=ui.painter().with_clip_rect(bounds);
        p.rect_filled(bounds, 0.0, Color32::from_rgb(21,28,38));
        // Home retains its field geometry. Detail uses the actual painted
        // keyboard and a wrapped galley after applying this frame's edits.
        if let Some((field,inner)) = home_field {
            p.rect_filled(field, 4.0*f.s, Color32::from_rgb(43,53,67));
            if stable && presented && focused && bounds.contains_rect(inner) {
                ed.keyboard.observe_activity_selection(ctx,ed.target);
                ed.resume_focus(ctx,&self.draft);
            }
            osk::paint_single_line_selection(&p,inner,&self.draft,t!("Reply"),w::font(18.0*f.s),&f.t,
                f.now,true,ed.keyboard.caret,ed.keyboard.activity_selection_range(&self.draft));
        }
        ed.keyboard.field_rect=home_field.map(|(field,_)| field);
        ed.keyboard.sync_target(ed.target,&self.draft);
        let composing=ed.keyboard.composing();
        let before_overlay = ed.keyboard.activity_cursor(ed.target,&self.draft);
        let mut child=ui.new_child(egui::UiBuilder::new().id_salt(ed.target).max_rect(bounds));
        child.set_clip_rect(bounds);
        let ops=osk::draw_overlay(&mut ed.keyboard, &child, &f.t, f.s, bounds, f.now,
            t!("Done"), if owned { input } else { Default::default() });
        // Detail owns the actual painted keyboard region, not an estimated
        // field that can change the auto-dock decision on the next pass.
        let detail_field = detail.then(|| osk::painted_keyboard_rect(ctx))
            .flatten().and_then(|keyboard| super::activity_compose_rects(bounds, keyboard, f.s, false));
        if stable && presented && focused && detail_field.is_some_and(|(_, inner, _)| bounds.contains_rect(inner)) {
            ed.keyboard.observe_activity_selection(ctx,ed.target);
            ed.resume_focus(ctx,&self.draft);
        }
        let single=ops.len()==1;
        let mut close=false;
        let mut apply=false;
        if owned {
            for op in ops {
                let out=osk::apply_overlay_action(&mut ed.keyboard,&mut self.draft,op,Some(LIMIT),false);
                if out.hide { close=true; break; }
                let field_painted = reply_field_painted(detail, home_field.is_some(), detail_field.is_some());
                let review = field_painted && reply_review_allowed(out.submitted, single, composing,
                    ed.keyboard.composing(), before == self.draft, ed.keyboard.physical_draft_frame(ctx));
                if review { apply=true; break; }
                // Never use out.request_paste/copy/cut: no current provider receipt.
            }
        } else { ed.keyboard.discard_presses(); }
        if self.draft.chars().count()>LIMIT || self.draft.len()>4000 {
            self.draft=before.clone();
            ed.keyboard.sync_target(ed.target,&self.draft);
            if let Some(saved)=before_edit { ed.keyboard.restore_activity_cursor(&self.draft,saved); }
            ed.keyboard.discard_presses();
            self.feedback=Some("Reply is too long.");
        }
        if let Some((field, inner, _)) = detail_field {
            p.rect_filled(field, 4.0*f.s, Color32::from_rgb(43,53,67));
            let blink = if paint::is_reduced_motion_ctx(ctx) || ((f.now * 2.0) as u64).is_multiple_of(2) {
                1.0
            } else { 0.25 };
            paint_wrapped_reply(
                &p, inner, &self.draft, w::font((18.0*f.s).min(inner.height()*0.76)),
                f.t.text, f.t.text_faint, f.t.accent, blink, ed.keyboard.caret,
                ed.keyboard.activity_selection_range(&self.draft), &mut ed.scroll_y,
            );
        }
        // draw_overlay alone decides whether B dismisses a popup, candidate,
        // emoji board or this OSK. An empty action list is not a second Back.
        if close || apply {
            self.cursor = before_overlay.filter(|c| c.current(&self.draft))
                .or_else(|| ed.keyboard.activity_cursor(ed.target,&self.draft));
            self.editor=None;
            self.advance();
            bp.focus.current=Some(scope.with(("thread-action-card",if apply && valid_reply(&self.draft) {"prepare"} else {"reply"})));
            bp.focus.by_pointer=false;
            bp.focus.moved=true;
            bp.recording_fresh_a=false;
            ctx.request_repaint();
        }
        bp.focus.take_press();
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

/// Keep the prior visible range when the caret fits. When the actual OSK
/// panel grows, move just enough to expose the caret's shaped row.
fn reply_scroll_y(previous: f32, body: f32, view: f32, top: f32, bottom: f32) -> f32 {
    if !body.is_finite() || !view.is_finite() || view <= 0.0 || !top.is_finite() || !bottom.is_finite() {
        return 0.0;
    }
    let previous = if previous.is_finite() { previous } else { 0.0 };
    let offset = if top < previous || bottom - top > view {
        top
    } else if bottom > previous + view {
        bottom - view
    } else {
        previous
    };
    offset.clamp(0.0, (body - view).max(0.0))
}

#[allow(clippy::too_many_arguments)]
fn paint_wrapped_reply(
    p: &egui::Painter, inner: Rect, text: &str, font: egui::FontId,
    ink: Color32, faint: Color32, accent: Color32, blink: f32, caret: usize,
    selection: Option<std::ops::Range<usize>>, scroll_y: &mut f32,
) {
    let clip = inner.intersect(p.clip_rect());
    if !clip.is_finite() || !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let cursor = egui::text::CCursor::new;
    let stroke_width = 2.0_f32.min(inner.width());
    let pad = stroke_width * 0.5;
    let caret = if text.is_empty() {
        *scroll_y = 0.0;
        // The placeholder does not become part of the editable galley.
        p.text(inner.left_center(), egui::Align2::LEFT_CENTER, t!("Reply"), font, faint);
        Rect::from_center_size(inner.left_center(), vec2(0.0, inner.height().min(20.0) * 0.76))
    } else {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, ink, (inner.width()-stroke_width).max(1.0));
        job.wrap.break_anywhere = true;
        let galley = p.layout_job(job);
        let caret = galley.pos_from_cursor(cursor(caret.min(text.chars().count())));
        *scroll_y = reply_scroll_y(*scroll_y, galley.size().y.max(caret.bottom()), inner.height(),
            caret.top(), caret.bottom());
        let origin = inner.min + vec2(pad, -*scroll_y);
        if let Some(range) = selection {
            let mut start = 0;
            for row in &galley.rows {
                let end = start + row.glyphs.len();
                let next = end + row.ends_with_newline as usize;
                let from = range.start.max(start);
                let to = range.end.min(next);
                if from < to {
                    let x = |index: usize| origin.x + row.pos.x + row.x_offset(cursor(index.min(end) - start).index);
                    let extra = if to > end { stroke_width * 2.0 } else { 0.0 };
                    let selected = Rect::from_min_max(
                        pos2(x(from), origin.y + row.min_y()),
                        pos2(x(to) + extra, origin.y + row.max_y()),
                    );
                    if selected.is_positive() {
                        p.rect_filled(selected, 0.0, accent.gamma_multiply(0.35));
                    }
                }
                if next >= range.end { break; }
                start = next;
            }
        }
        p.galley(origin, galley, ink);
        caret.translate(origin.to_vec2())
    };
    let x = caret.left().clamp(inner.left() + pad, (inner.right() - pad).max(inner.left() + pad));
    let y = caret.top().max(inner.top())..=caret.bottom().min(inner.bottom());
    if !y.is_empty() {
        p.vline(x, y, egui::Stroke::new(stroke_width, accent.gamma_multiply(blink)));
    }
}

#[cfg(test)]
#[test]
fn w52_wrapped_reply_keeps_its_row_across_candidate_panel_reflow() {
    let offset = reply_scroll_y(0.0, 240.0, 56.0, 150.0, 168.0);
    assert_eq!(offset, 112.0);
    assert_eq!(reply_scroll_y(offset, 240.0, 80.0, 150.0, 168.0), offset);
    assert_eq!(reply_scroll_y(offset, 240.0, 28.0, 150.0, 168.0), 140.0);
    assert_eq!(reply_scroll_y(140.0, 240.0, 28.0, 30.0, 48.0), 30.0);
    assert_eq!(reply_scroll_y(140.0, 20.0, 56.0, 0.0, 20.0), 0.0);
    assert_eq!(reply_scroll_y(f32::NAN, 50.0, 10.0, 22.0, 38.0), 22.0);
}

#[cfg(test)]
#[test]
fn w52_wrapped_reply_uses_the_current_osk_band_for_mixed_text() {
    let ctx = Context::default();
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(280.0, 200.0));
    let draft = "English zhongwen\n\u{4e2d}\u{6587} & pinyin\n".repeat(7);
    let mut scroll_y = 0.0;
    let mut offsets = Vec::new();
    for (top_dock, height) in [(false, 146.0), (true, 160.0)] {
        let y = if top_dock { 0.0 } else { view.bottom() - height };
        let keyboard = Rect::from_min_size(pos2(0.0, y), vec2(view.width(), height));
        let (field, inner, _) = super::activity_compose_rects(view, keyboard, 1.5, false).unwrap();
        assert!(!field.intersect(keyboard).is_positive());
        let mut output = ctx.run_ui(egui::RawInput{screen_rect: Some(view), ..Default::default()}, |ui| {
            let end = draft.chars().count();
            paint_wrapped_reply(
                ui.painter(), inner, &draft, egui::FontId::proportional(20.0),
                Color32::WHITE, Color32::GRAY, Color32::BLUE, 1.0, end,
                Some((end - 16)..(end - 2)), &mut scroll_y,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        offsets.push(scroll_y);
    }
    assert!(offsets[0] > 0.0 && offsets[1] >= offsets[0]);
}


fn editor_field(ctx: &Context, bounds: Rect, scale: f32, keyboard: &osk::OskState) -> Option<(Rect,Rect)> {
    if !bounds.is_finite() || !bounds.is_positive() || !scale.is_finite() || scale<=0.0 {
        return None;
    }
    reply_field(bounds,scale,osk::overlay_height_for_ctx(ctx,bounds,scale,keyboard),
        osk::overlay_dock_at_top_for_ctx(ctx,bounds,scale,keyboard))
}

fn reply_field(bounds: Rect, scale: f32, keyboard_height: f32, dock_top: bool) -> Option<(Rect,Rect)> {
    if !bounds.is_finite() || !bounds.is_positive() || !scale.is_finite() || scale<=0.0
        || !keyboard_height.is_finite() || keyboard_height<0.0 { return None; }
    let band=osk::activity_editor_band(bounds,keyboard_height,dock_top);
    if !band.is_positive() { return None; }
    let margin=(12.0*scale).min(band.height()*0.10);
    let width=band.width().min(900.0*scale);
    let h=(bounds.height()*0.24).min(108.0*scale).min(band.height()-2.0*margin);
    let y=if dock_top {band.bottom()-margin-h} else {band.top()+margin};
    let field=Rect::from_min_size(pos2(band.center().x-width*0.5,y),vec2(width,h));
    let pad=(8.0*scale).min(width*0.2).min(h*0.2);
    let inner=field.shrink(pad);
    (field.is_positive() && inner.is_positive() && band.contains_rect(field)).then_some((field,inner))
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
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    }
    let activated=super::observe_detail_gesture(ui, ("thread-action-card",id),
        Some(scope.with((tag,rev))),rect,bounds,&hit,visible,controller);
    p.rect_filled(rect,0.0,if hit.focused && enabled {Color32::from_rgb(68,100,135)} else {Color32::from_rgb(42,52,68)});
    p.galley(rect.center()-galley.size()*0.5,galley,if enabled {Color32::WHITE} else {dim});
    if hit.focused && enabled { bp.focus.ring_around(rect,0.0); }
    (rect.bottom()+8.0*s,activated)
}

/// The native Home reader uses the very same complete-geometry, revision,
/// adjacent actual paint and fresh controller/touch witness as the card.
pub(in crate::bigpicture) fn home_reader_control(ui:&Ui,scope:Id,revision:u64,id:Id,rect:Rect,bounds:Rect,
    hit:&crate::bigpicture::focus::Hit,active:bool,controller:bool)->bool
{
    super::observe_detail_gesture(ui,("home-status-reader-control",id),Some(scope.with((id,revision))),
        rect,bounds,hit,active,controller)
}

// Pure presentation; the caller decides if the actual current visit may
// prepare/confirm. No Home storage, shared editor or network action.
pub(in crate::bigpicture) fn draw(actions:&Actions,bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Id,author:&str,status:&str,
    left:f32,width:f32,y:f32,bounds:Rect,active:bool)->(f32,Option<Choice>)
{
    draw_inner(actions,bp,ui,f,scope,author,status,left,width,y,bounds,active,false)
}

/// Home's longer reviewed content has non-action reading stops, so a pad can
/// inspect every viewport-sized segment before reaching the confirm row.
pub(in crate::bigpicture) fn draw_home(actions:&Actions,bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Id,author:&str,status:&str,
    left:f32,width:f32,y:f32,bounds:Rect,active:bool)->(f32,Option<Choice>)
{
    draw_inner(actions,bp,ui,f,scope,author,status,left,width,y,bounds,active,true)
}

fn draw_inner(actions:&Actions,bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Id,author:&str,status:&str,
    left:f32,width:f32,mut y:f32,bounds:Rect,active:bool,home_stops:bool)->(f32,Option<Choice>)
{
    let p=ui.painter().with_clip_rect(bounds);
    let s=f.s;
    let mut choice=None;
    let mut text_slot=0u32;
    let mut text=|bp:&mut BigPicture,y:f32, value:&str| {
        let area={
            // Literal Home review/draft text is private even when it happens
            // to equal a QA control label. Do not register it with QA paint.
            let mut job=egui::text::LayoutJob::simple(value.to_owned(),w::font(18.0*s),Color32::WHITE,width.max(1.0));
            if !home_stops { job.wrap.break_anywhere=true; job.round_output_to_gui=false; }
            let galley=p.layout_job(job);
            let rect=Rect::from_min_size(pos2(left,y),galley.size());
            p.galley(rect.min,galley,Color32::WHITE);
            rect
        };
        if area.is_finite() && area.is_positive() {
            let step=(bounds.height()*0.45).max(24.0*s);
            if area.height()>step && step.is_finite() && step>0.0 {
                let mut at=0.0;
                let mut part=0u32;
                while at<area.height() {
                    let h=(area.height()-at).min(step);
                    let rect=Rect::from_min_size(pos2(left,y+at),vec2(width,h));
                    let tag=if home_stops {"home-thread-reading-stop"} else {"detail-thread-reading-stop"};
                    let id=scope.with((tag,actions.revision,text_slot,part));
                    if bp.focus.current==Some(id){bp.focus.take_press();}
                    if bp.focus.item(ui,id,rect,Rect::NOTHING,Place::Page).focused {bp.focus.hide_ring();}
                    at+=h; part+=1;
                }
            }
        }
        text_slot+=1;
        area.bottom()+8.0*s
    };
    if let Some(feedback)=actions.feedback { y=text(bp,y,&i18n::tr_dyn(feedback)); }
    let mut row=|bp:&mut BigPicture,y:f32,tag,label:&str,enabled,c| {
        let (bottom,accepted)=button(bp,ui,s,f.t.text_dim,scope,actions.revision,tag,label,left,y,width,bounds,active&&enabled);
        if accepted && choice.is_none() {choice=Some(c);}
        bottom
    };
    if let Some(offer)=actions.offer.as_ref() {
        y=text(bp,y,author);
        y=text(bp,y,status);
        match offer.intent() {
            FriendThreadIntent::Reply(reply)=>{y=text(bp,y,t!("Reply")); y=text(bp,y,reply);}
            FriendThreadIntent::SetUpvoted(v)=>{ let label=if *v {t!("Like").to_owned()} else {i18n::tr_dyn("Remove like")}; y=text(bp,y,&label); }
        }
        if let Some(rating)=offer.rating() { y=text(bp,y,&format!("{}: {}",t!("Likes"),rating.upvotes)); }
        y=row(bp,y,"confirm",t!("Confirm"),offer.is_live(),Choice::Confirm);
        y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
    } else if actions.pending.is_some() {
        y=text(bp,y,&i18n::tr_dyn(if actions.sending {"Waiting for confirmation"} else {"Checking thread"}));
        y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
    } else {
        let (can_post,rating)=actions.availability;
        if !actions.draft.is_empty() { y=text(bp,y,&actions.draft); }
        y=row(bp,y,"reply",t!("Reply"),can_post==Some(true),Choice::Edit);
        if !actions.draft.is_empty() {
            y=row(bp,y,"prepare",&i18n::tr_dyn("Review reply"),can_post==Some(true)&&valid_reply(&actions.draft),Choice::PrepareReply);
            y=row(bp,y,"cancel",t!("Cancel"),true,Choice::Cancel);
        }
        if let Some(rating)=rating {
            let label=format!("{} · {}",if rating.upvoted {i18n::tr_dyn("Remove like")} else {t!("Like").into()},rating.upvotes);
            y=row(bp,y,"rating",&label,true,Choice::PrepareRating(!rating.upvoted));
        } else { y=text(bp,y,&format!("{}: {}",t!("Likes"),t!("Unavailable"))); }
        if can_post!=Some(true) { y=text(bp,y,&format!("{}: {}",t!("Reply"),t!("Unavailable"))); }
    }
    (y+12.0*s,choice)
}

#[cfg(test)]
#[test]
fn w52_m24s_detail_status_retired_action_is_never_the_next_focus() {
    let scope = Id::new("fixture-visit");
    let focus = |tag| Some(scope.with(("thread-action-card", tag)));
    let mut actions = Actions::default();
    actions.availability.0 = Some(true);
    actions.draft = "Entwurf".into();
    assert!(!actions.retired_focus(scope, focus("reply"), true));
    assert!(!actions.retired_focus(scope, focus("prepare"), true));
    assert!(!actions.retired_focus(scope, focus("cancel"), true));
    assert!(actions.retired_focus(scope, focus("confirm"), true));
    assert!(actions.retired_focus(scope, focus("prepare"), false));
    actions.cancel();
    assert!(actions.retired_focus(scope, focus("cancel"), true));
    actions.availability.0 = None;
    assert!(actions.retired_focus(scope, focus("reply"), true));
    assert!(!actions.retired_focus(scope, Some(scope.with("heading")), false));
    let other = Id::new("replacement-visit");
    assert!(!actions.retired_focus(other, focus("reply"), true));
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
    assert!(state.engaged() && !state.busy());
    let before_rev = state.revision;
    state.cancel_transient(Some("Could not verify the thread action."));
    assert_eq!(state.draft, "synthetic");
    assert_eq!(state.feedback, Some("Could not verify the thread action."));
    assert!(state.revision > before_rev && !state.busy() && state.engaged());
    state.cancel();
    assert!(!state.engaged() && !state.busy());
    assert_eq!(state.availability,(None,None));
    state.availability=(Some(true),Some(FriendThreadRating{upvoted:true,upvotes:1}));
    state.sending=true;
    state.cancel();
    assert_eq!(state.availability,(None,None));
    assert!(state.feedback.is_some());
}

#[cfg(test)]
#[test]
fn w52_thread_reply_field_stays_out_of_both_keyboard_docks() {
    for s in [1.0,1.25,1.5,2.0] {
        for size in [vec2(240.0,140.0),vec2(640.0,360.0),vec2(1920.0,1080.0)] {
            let bounds=Rect::from_min_size(pos2(15.0,21.0),size);
            for fraction in [0.0,0.6,0.9] {
                let h=bounds.height()*fraction;
                for top in [false,true] {
                    let (field,inner)=reply_field(bounds,s,h,top).unwrap();
                    assert!(osk::activity_editor_band(bounds,h,top).contains_rect(field));
                    assert!(field.contains_rect(inner) && inner.is_positive());
                }
            }
            assert!(reply_field(bounds,s,bounds.height(),false).is_none());
        }
    }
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
    assert!(state.editor.as_ref().unwrap().blurred.is_none());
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
fn w53_thread_reply_preserves_committed_selection_but_retires_preedit_on_blur() {
    use crate::test_textures::FrameTextures;
    use egui::{Event,ImeEvent,RawInput};
    for (zh,inserted) in [(false,"X"),(true,"\u{65b0}")] {
        let ctx=Context::default();
        let mut textures=FrameTextures::default();
        let scope=Id::new("synthetic-reply-blur");
        let mut state=Actions::default();
        state.draft="A\u{4f60}e\u{301}B".into();
        let original=state.draft.clone();
        let selected=osk::ActivityCursor::capture(&original,1,Some(4),false);
        let mut out=ctx.run_ui(RawInput{focused:true,..Default::default()},|_|{
            state.open_editor(&ctx,scope);
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.observe_activity_selection(&ctx,ed.target);
            ed.keyboard.restore_activity_cursor(&state.draft,selected);
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(RawInput{focused:true,events:vec![Event::Ime(ImeEvent::Preedit{text:"".into(),active_range_chars:None}),
            Event::Ime(ImeEvent::Preedit{text:"old".into(),active_range_chars:None})],..Default::default()},|_|{
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.route_activity_ime(&ctx,ed.target);
            assert!(ed.keyboard.physical_draft_frame(&ctx)); // IME ownership, not pinyin state
            assert_eq!(ed.keyboard.activity_cursor(ed.target,&state.draft),Some(selected));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(RawInput{focused:false,events:vec![Event::WindowFocused(false),
            Event::Ime(ImeEvent::Commit("stale".into()))],..Default::default()},|_|{
            state.pause_editor_focus(&ctx);
            let ed=state.editor.as_ref().unwrap();
            assert_eq!(ed.blurred.and_then(|b|b.cursor),Some(selected));
            assert!(!ed.keyboard.composing() && ed.input.is_none());
            assert_eq!(state.draft,original);
            assert!(!ctx.input(|i|i.events.iter().any(|e|matches!(e,Event::Ime(_)|Event::Text(_)))));
        });
        textures.finish(&mut out);
        // A queued RT/commit on the refocus edge cannot enter the editor.
        let mut out=ctx.run_ui(RawInput{focused:true,events:vec![Event::WindowFocused(true),
            Event::Ime(ImeEvent::Commit("late".into()))],..Default::default()},|_|{
            let mut presses=vec![(Press::A,true)];
            state.route_editor(&ctx,&mut presses);
            let ed=state.editor.as_mut().unwrap();
            assert!(ed.blurred.is_some() && presses.is_empty() && ed.input.is_none());
            assert!(!ctx.input(|i|i.events.iter().any(|e|matches!(e,Event::Ime(_)|Event::Text(_)))));
            ed.keyboard.observe_activity_selection(&ctx,ed.target);
            ed.resume_focus(&ctx,&state.draft);
            assert_eq!(ed.keyboard.activity_cursor(ed.target,&state.draft),Some(selected));
            assert!(!ed.keyboard.composing());
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(RawInput{focused:true,events:vec![Event::Ime(ImeEvent::Commit("later stale".into()))],..Default::default()},|_|{
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.route_activity_ime(&ctx,ed.target);
            assert!(!ctx.input(|i|i.events.iter().any(|e|matches!(e,Event::Text(_)))));
            assert_eq!(ed.keyboard.activity_cursor(ed.target,&state.draft),Some(selected));
            ed.keyboard.observe_activity_selection(&ctx,ed.target);
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(RawInput{focused:true,events:vec![Event::Text(inserted.into())],..Default::default()},|_|{
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.route_activity_ime(&ctx,ed.target);
            osk::edit_template_search_physical(&mut ed.keyboard,&mut state.draft,&ctx,zh);
            assert_eq!(state.draft,format!("A{inserted}B"));
            assert!(state.offer.is_none() && state.pending.is_none() && !state.sending);
        });
        textures.finish(&mut out);
        // New thread cannot inherit the old selection or old composition.
        state.open_editor(&ctx,scope.with("different"));
        let ed=state.editor.as_ref().unwrap();
        assert!(ed.blurred.is_none() && !ed.keyboard.composing());
        assert!(ed.keyboard.activity_selection_range(&state.draft).is_none());

        // A text-version change during the pause invalidates the committed
        // selection even if the same editor id and viewport are retained.
        let before_change=state.draft.clone();
        let mut out=ctx.run_ui(RawInput{focused:true,..Default::default()},|_|{
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.observe_activity_selection(&ctx,ed.target);
            ed.keyboard.restore_activity_cursor(&state.draft,osk::ActivityCursor::capture(&before_change,0,Some(1),false));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(RawInput{focused:false,events:vec![Event::WindowFocused(false)],..Default::default()},|_|{
            state.pause_editor_focus(&ctx);
        });
        textures.finish(&mut out);
        state.draft.push('!');
        let mut out=ctx.run_ui(RawInput{focused:true,events:vec![Event::WindowFocused(true)],..Default::default()},|_|{
            let ed=state.editor.as_mut().unwrap();
            ed.keyboard.observe_activity_selection(&ctx,ed.target);
            ed.resume_focus(&ctx,&state.draft);
            assert!(ed.blurred.is_none());
            assert!(ed.keyboard.activity_selection_range(&state.draft).is_none());
        });
        textures.finish(&mut out);
    }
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
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_home_thread_confirm_touch_rejects_replaced_read_and_disabled_review_at_all_scales() {
    use egui::{Pos2,RawInput};
    for scale in [1.0,1.42,1.5] {
        let ctx=Context::default(); ui::install_fonts(&ctx);
        let scope=Id::new(("synthetic-home-confirm",7u64,42u32,3u64));
        let id=scope.with(("thread-action-card","confirm"));
        let view=Rect::from_min_size(Pos2::ZERO,vec2(640.0,360.0));
        let point=pos2(100.0,110.0);
        let click=|pressed|egui::Event::PointerButton{pos:point,button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE};
        let mut bp=BigPicture::default();
        for (revision,events,enabled,expected) in [
            (1,vec![],true,false),
            (1,vec![egui::Event::PointerMoved(point),click(true)],true,false),
            (2,vec![click(false)],true,false), // replaced read, old release
            (2,vec![click(true)],true,false),
            (2,vec![click(false)],false,false), // expired/unavailable review
            (3,vec![],true,false),
            (3,vec![click(true)],true,false),
            (3,vec![click(false)],true,true),
            (4,vec![],true,false), // consumed review cannot replay
        ] {
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                bp.focus.current=Some(id); bp.recording_fresh_a=false;
                bp.focus.begin(ui,None,false);
                let (bottom,accepted)=button(&mut bp,ui,scale,Color32::GRAY,scope,revision,"confirm",
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,view,enabled);
                assert!(bottom>=80.0+48.0*scale);
                assert_eq!(accepted,expected);
                bp.focus.end(&[id],id);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_home_thread_confirm_needs_fresh_empty_repeat_and_new_painted_revision() {
    use egui::{Pos2,RawInput};
    for scale in [1.0,1.42,1.5] {
        let ctx=Context::default(); ui::install_fonts(&ctx);
        let scope=Id::new(("synthetic-home-pad-confirm",7u64,42u32,3u64));
        let id=scope.with(("thread-action-card","confirm"));
        let view=Rect::from_min_size(Pos2::ZERO,vec2(640.0,360.0));
        let clipped=Rect::from_min_max(view.min,pos2(640.0,90.0));
        let mut bp=BigPicture::default();
        for (rev,fresh,clip,allowed,expected) in [
            (1,true,view,true,false),(1,true,view,true,true),
            (2,true,view,true,false),(2,false,view,true,false),
            (2,true,view,true,true),(3,true,clipped,true,false),
            (3,true,view,true,false),(3,true,view,false,false),
            (3,true,view,true,false),(3,true,view,true,true),
        ] {
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                ui.set_clip_rect(clip);
                bp.focus.current=Some(id); bp.focus.by_pointer=false; bp.recording_fresh_a=fresh;
                bp.focus.begin(ui,None,fresh);
                let (bottom,accepted)=button(&mut bp,ui,scale,Color32::GRAY,scope,rev,"confirm",
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,clip,allowed);
                assert!(bottom>=80.0+48.0*scale);
                assert_eq!(accepted,expected); bp.focus.end(&[id],id);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}
