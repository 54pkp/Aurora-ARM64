//! Visit-local friend status action card. No transport or global draft.
use crate::bigpicture::{BigPicture, Frame, focus::Place, input::Press, osk, paint};
use client::{FriendThreadActionOffer, FriendThreadActionPending};
use client::feed::{FriendThreadIntent, FriendThreadRating};
use egui::{Color32, Context, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

const LIMIT: usize = 1000;
const REPLY_TOO_LONG: &str = "Reply is too long.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum Choice { Edit, PrepareReply, PrepareRating(bool), Confirm, Cancel }

pub(in crate::bigpicture) struct Editor {
    keyboard: osk::OskState,
    input: Option<(u64, osk::OskInput)>,
    opened: u64,
    target: Id,
    scope: Id,
    viewport: egui::ViewportId,
    // Local to this exact editor. Retained across keyboard reflow, not visits.
    scroll_y: f32,
    blurred: Option<BlurCursor>,
    concealed: bool,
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

fn drain_reply_events(ctx: &Context) {
    ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
        egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut
        | egui::Event::Key { key: egui::Key::Backspace | egui::Key::Delete | egui::Key::Home | egui::Key::End
            | egui::Key::ArrowLeft | egui::Key::ArrowRight | egui::Key::ArrowUp | egui::Key::ArrowDown, .. }
    )));
}

fn clear_reply_ime(ctx: &Context) {
    if ctx.current_pass_index() == 0 {
        ctx.output_mut(|out| out.ime = None);
    }
}


// A context witness proves the editor was created here, not that this draw
// still belongs to its activity. Retire the old local input at a real pass;
// a discarded pass never transfers a draft or focus to the replacement.
fn reject_reassigned_reply(ctx: &Context, opened_scope: Id, painted_scope: Id, target: Id) -> bool {
    if opened_scope == painted_scope { return false; }
    if ctx.current_pass_index() == 0 && !ctx.will_discard() {
        drain_reply_events(ctx);
        clear_reply_ime(ctx);
        ctx.data_mut(|d| d.remove::<bool>(context_witness(target)));
    }
    true
}

impl Editor {
    fn retire_occluded_input(&mut self, draft: &str, cursor: Option<osk::ActivityCursor>) {
        self.keyboard.retire_occluded_activity_input();
        self.keyboard.sync_target(self.target, draft);
        if let Some(cursor) = cursor {
            self.keyboard.restore_activity_cursor(draft, cursor);
        }
    }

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
        clear_reply_ime(ctx);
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
    // This text may already have been posted. Never park it as a new, unsent draft.
    pub(in crate::bigpicture) recovered_reply: bool,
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
// Called only for a committed, visible editor that still owns this input.
// Rejected picker choices do not change the draft, just like oversized words.
fn reply_edit_feedback(
    feedback: &mut Option<&'static str>, physical_word: bool,
    out: &osk::BoundedOverlayOutcome, changed: bool,
) -> bool {
    let rejected = physical_word || out.rejected_word || out.rejected_emoji;
    if rejected {
        *feedback = Some(REPLY_TOO_LONG);
    } else if changed && *feedback == Some(REPLY_TOO_LONG) {
        *feedback = None;
    }
    rejected
}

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
        self.recovered_reply = false;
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
        keyboard.sync_prefs(ctx);
        keyboard.configure_private_field_pinyin(true, i18n::language() == i18n::Lang::SimplifiedChinese);
        let target = scope.with(("thread-local-reply", self.revision));
        keyboard.bind_activity_cursor(target, &self.draft, self.cursor);
        keyboard.discard_presses();
        ctx.data_mut(|d| d.insert_temp(context_witness(target), true));
        self.editor = Some(Editor { keyboard, input: None, opened: ctx.cumulative_frame_nr(), target, scope,
            viewport: ctx.viewport_id(), scroll_y: 0.0, blurred: None, concealed: false });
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
        self.draw_reply_frame(bp, ui, f.view, f.s, &f.t, f.now, scope, detail, f.app.tray.wayland());
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_reply_frame(
        &mut self, bp: &mut BigPicture, ui: &mut Ui, view: Rect, scale: f32,
        theme: &ui::Theme, now: f64, scope: Id, detail: bool, native_wayland: bool,
    ) {
        let Some(ed) = self.editor.as_mut() else { return; };
        let ctx = &ui.ctx().clone();
        if ed.viewport != ctx.viewport_id()
            || ctx.data(|d| d.get_temp::<bool>(context_witness(ed.target))) != Some(true)
        {
            ed.input = None;
            return;
        }
        if reject_reassigned_reply(ctx, ed.scope, scope, ed.target) {
            ed.input = None;
            if ctx.current_pass_index() == 0 && !ctx.will_discard() {
                // The old activity's draft/availability and return row are
                // not authority to edit, review, or focus the new activity.
                self.cancel();
                self.availability = (None, None);
                self.return_tag = None;
                bp.focus.take_press();
                bp.recording_fresh_a = false;
                ctx.request_repaint();
            }
            return;
        }
        let frame = ctx.cumulative_frame_nr();
        let bounds = view.intersect(ui.clip_rect());
        let stable = ctx.current_pass_index() == 0 && !ctx.will_discard();
        let presented = ui.is_visible() && ui.is_enabled() && ui.opacity() >= 0.99;
        let input = ed.input.take().filter(|(n, _)| *n == frame).map(|(_, e)| e);
        if stable && focus_only_blur(ctx) {
            ed.pause_focus(ctx, &self.draft);
        }
        let focused = ed.keyboard.accepts_input(ctx);
        let routed = stable && presented && frame > ed.opened && input.is_some()
            && focused && ed.blurred.is_none();
        let input = input.unwrap_or_default();
        let before_edit = ed.keyboard.activity_cursor(ed.target, &self.draft);
        if !bounds.is_finite() || !bounds.is_positive() || !scale.is_finite() || scale <= 0.0 {
            drain_reply_events(ctx);
            clear_reply_ime(ctx);
            if stable {
                ed.concealed = true;
                ed.retire_occluded_input(&self.draft, before_edit);
                if routed && input.back {
                    self.close_reply_editor(bp, ctx, scope, before_edit, false);
                }
            }
            bp.focus.take_press();
            return;
        }

        // Home predicts its field before the keyboard paints. A settings
        // publish can change this already-open editor's first dock frame.
        // Detail uses this pass's real painted dock instead.
        if !detail {
            ed.keyboard.prepare_overlay_preferences(ctx);
        }
        let home_field = (!detail).then(|| editor_field(ctx, bounds, scale, &ed.keyboard)).flatten();
        let owned = routed && !ed.concealed;
        let mut draft = self.draft.clone();
        if owned {
            // The spelling strip can change the *same* pass's dock. Stage
            // physical changes without publishing them to the editor draft.
            ed.keyboard.route_activity_ime_from(ctx, ed.target, native_wayland);
        }
        // Establish IME adjacency on the original event order before removing clipboard commands.
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut)));
        let physical_word_rejected = if owned && !input.back && !input.toggle {
            osk::edit_bounded_reply_physical(&mut ed.keyboard, &mut draft, ctx,
                i18n::language() == i18n::Lang::SimplifiedChinese, LIMIT)
        } else {
            drain_reply_events(ctx);
            false
        };

        let p = ui.painter().with_clip_rect(bounds);
        p.rect_filled(bounds, 0.0, Color32::from_rgb(21, 28, 38));
        ed.keyboard.field_rect = home_field.map(|(field, _)| field);
        ed.keyboard.sync_target(ed.target, &draft);
        let composing = ed.keyboard.composing();
        let before_overlay = ed.keyboard.activity_cursor(ed.target, &draft);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt(ed.target).max_rect(bounds));
        child.set_clip_rect(bounds);
        let overlay_input = if owned { input } else {
            osk::OskInput { back: routed && input.back, ..Default::default() }
        };
        let previous_keyboard = osk::painted_keyboard_rect(ctx);
        let ops = osk::draw_bounded_overlay_with_reply_back(&mut ed.keyboard, &draft, LIMIT,
            &child, theme, scale, bounds, now, t!("Done"), overlay_input, detail && routed && input.back);
        // This context's keyboard receipt is scoped by viewport and paint
        // pass. Never borrow a last-frame estimate or the other layout.
        let keyboard = osk::painted_keyboard_rect(ctx).filter(|_| previous_keyboard.is_none());
        let detail_field = if detail {
            keyboard.and_then(|dock| super::activity_compose_rects(bounds, dock, scale, false))
                .map(|(field, inner, _)| (field, inner))
        } else { None };
        let contains_ink = |(_, inner): (Rect, Rect)| inner.width() >= 4.0 && inner.height() >= 4.0 && bounds.contains_rect(inner)
            && ctx.content_rect().contains_rect(inner)
            && keyboard.is_some_and(|dock| !dock.intersect(inner).is_positive());
        let home_field = home_field.filter(|field| contains_ink(*field));
        let detail_field = detail_field.filter(|field| contains_ink(*field));
        let field_painted = reply_field_painted(detail, home_field.is_some(), detail_field.is_some());
        let committed_pass = stable && !ctx.will_discard();
        let visible = committed_pass && presented && focused && field_painted;
        // Back never borrows a field witness. On an occluded frame only this
        // exact Back can dismiss; the overlay still handles its own layers.
        let mut close = committed_pass && routed && (input.back || (owned && input.toggle))
            && ops.contains(osk::OverlayAction::Hide);
        let mut apply = false;
        if visible {
            let reappeared = std::mem::replace(&mut ed.concealed, false);
            ed.keyboard.observe_activity_selection(ctx, ed.target);
            if reappeared {
                ed.keyboard.discard_presses();
                ed.keyboard.cancel_confirm();
                // Observe may replace an expired selection-surface stamp.
                if let Some(saved) = before_edit { ed.keyboard.restore_activity_cursor(&self.draft, saved); }
            }
            ed.resume_focus(ctx, &self.draft);
            if owned && !close {
                let single = ops.single_action();
                let out = ops.apply(&mut ed.keyboard, &mut draft, single);
                close |= out.hide;
                let rejected = reply_edit_feedback(
                    &mut self.feedback, physical_word_rejected, &out, self.draft != draft,
                );
                if !rejected && !close && reply_review_allowed(out.submitted, single, composing,
                    ed.keyboard.composing(), self.draft == draft, ed.keyboard.physical_draft_frame(ctx))
                {
                    apply = true;
                }
                // No literal clipboard operation has a scoped provider receipt here.
                if draft.chars().count() > LIMIT || draft.len() > 4000 {
                    ed.keyboard.sync_target(ed.target, &self.draft);
                    if let Some(saved) = before_edit { ed.keyboard.restore_activity_cursor(&self.draft, saved); }
                    ed.keyboard.discard_presses();
                    self.feedback = Some(REPLY_TOO_LONG);
                } else {
                    self.draft = draft;
                }
            }
        } else if stable && !close {
            ed.concealed = true;
            ed.retire_occluded_input(&self.draft, before_edit);
        }
        let offer_ime = cfg!(any(test, target_os = "linux"))
            && visible && !close && !apply && !ed.keyboard.has_extended_popup();
        let mut ime_target: Option<(Rect, Rect)> = None;
        if let Some((field, inner)) = home_field {
            p.rect_filled(field, 4.0 * scale, Color32::from_rgb(43, 53, 67));
            let font = w::font(18.0 * scale);
            osk::paint_single_line_selection(&p, inner, &self.draft, t!("Reply"), font.clone(), theme,
                now, true, ed.keyboard.caret, ed.keyboard.activity_selection_range(&self.draft));
            if offer_ime {
                let column = osk::single_line_ime_cursor_rect(
                    &p.with_clip_rect(inner), inner, &self.draft, font, theme.text, ed.keyboard.caret,
                );
                let clip = inner.intersect(p.clip_rect());
                if let Some((x, y, width)) = osk::single_line_caret_stroke(clip, column.left()) {
                    ime_target = reply_ime_stroke(clip, x, y, width).map(|cursor| (inner, cursor));
                }
            }
        }
        if let Some((field, inner)) = detail_field {
            p.rect_filled(field, 4.0 * scale, Color32::from_rgb(43, 53, 67));
            let blink = if paint::is_reduced_motion_ctx(ctx) || ((now * 2.0) as u64).is_multiple_of(2) {
                1.0
            } else { 0.25 };
            let cursor_rect = paint_wrapped_reply(
                &p, inner, &self.draft, w::font((18.0 * scale).min(inner.height() * 0.76)),
                theme.text, theme.text_faint, theme.accent, blink, ed.keyboard.caret,
                ed.keyboard.activity_selection_range(&self.draft), &mut ed.scroll_y,
            );
            if offer_ime && let Some(cursor_rect) = cursor_rect {
                ime_target = Some((inner, cursor_rect));
            }
        }
        // The thread card is behind this private editor. Show a rejected
        // composition here, in the current field's free band, without
        // replacing the text/selection or drawing over the candidate rail.
        if visible && !close && !apply && self.feedback == Some(REPLY_TOO_LONG)
            && let (Some((field, _)), Some(dock)) = (detail_field.or(home_field), keyboard)
            && let Some(notice) = reply_limit_notice_rect(bounds, field, dock, scale)
        {
            paint::line(&p.with_clip_rect(notice), notice.left_center(), egui::Align2::LEFT_CENTER,
                &i18n::tr_dyn(REPLY_TOO_LONG), w::font(17.0 * scale),
                Color32::from_rgb(255, 183, 160), notice.width());
        }
        if let Some((rect, cursor_rect)) = ime_target
            && rect.is_finite() && rect.is_positive() && rect.contains_rect(cursor_rect)
            && cursor_rect.is_finite() && cursor_rect.is_positive()
        {
            let to_global = ctx.layer_transform_to_global(ui.layer_id()).unwrap_or_default();
            ctx.output_mut(|out| {
                out.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: to_global * rect,
                    cursor_rect: to_global * cursor_rect,
                    should_interrupt_composition: false,
                });
            });
        } else {
            clear_reply_ime(ctx);
        }
        if close || apply {
            let cursor = if close && !visible { before_edit } else {
                before_overlay.filter(|c| c.current(&self.draft))
                    .or_else(|| ed.keyboard.activity_cursor(ed.target, &self.draft))
            };
            self.close_reply_editor(bp, ctx, scope, cursor, apply);
        }
        bp.focus.take_press();
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }

    fn close_reply_editor(
        &mut self, bp: &mut BigPicture, ctx: &Context, scope: Id,
        cursor: Option<osk::ActivityCursor>, review: bool,
    ) {
        self.cursor = cursor;
        self.editor = None;
        self.advance();
        bp.focus.current = Some(scope.with(("thread-action-card",
            if review && valid_reply(&self.draft) { "prepare" } else { "reply" })));
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.recording_fresh_a = false;
        clear_reply_ime(ctx);
        ctx.request_repaint();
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

// The native candidate window needs the area of the painted stroke. A galley
// insertion column has zero width even when the caret is fully visible.
fn reply_ime_stroke(clip: Rect, x: f32, y: std::ops::RangeInclusive<f32>, width: f32) -> Option<Rect> {
    let stroke = Rect::from_min_max(
        pos2(x - width * 0.5, *y.start()), pos2(x + width * 0.5, *y.end()),
    );
    if !clip.is_finite() || !stroke.is_finite() { return None; }
    let visible = stroke.intersect(clip);
    visible.is_positive().then_some(visible)
}

#[allow(clippy::too_many_arguments)]
fn paint_wrapped_reply(
    p: &egui::Painter, inner: Rect, text: &str, font: egui::FontId,
    ink: Color32, faint: Color32, accent: Color32, blink: f32, caret: usize,
    selection: Option<std::ops::Range<usize>>, scroll_y: &mut f32,
) -> Option<Rect> {
    let clip = inner.intersect(p.clip_rect());
    if !clip.is_finite() || !clip.is_positive() {
        return None;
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
    if y.is_empty() { return None; }
    p.vline(x, y.clone(), egui::Stroke::new(stroke_width, accent.gamma_multiply(blink)));
    reply_ime_stroke(clip, x, y, stroke_width)
}

#[cfg(test)]
#[test]
fn w53_reply_native_cursor_uses_only_visible_caret_ink() {
    let field = Rect::from_min_max(pos2(15.25, 10.5), pos2(60.75, 33.5));
    for column in [field.left(), field.center().x, field.right()] {
        let (x, y, width) = osk::single_line_caret_stroke(field, column).unwrap();
        let cursor = reply_ime_stroke(field, x, y.clone(), width).unwrap();
        assert!(field.contains_rect(cursor) && cursor.is_positive());
        assert_eq!(cursor.center().x, x);
        assert_eq!(cursor.width(), width);
        assert_eq!((cursor.top(), cursor.bottom()), (*y.start(), *y.end()));
    }
    // Wrapped caret partially revealed on a fractional clip. Never move an
    // offscreen caret to the edge and present it as an active input target.
    assert_eq!(reply_ime_stroke(field, 15., 4.0..=29., 2.),
        Some(Rect::from_min_max(field.min, pos2(16., 29.))));
    for (x, y, width) in [(14., 12.0..=24., 2.), (32., 0.0..=10.5, 2.),
        (32., 20.0..=20., 2.), (32., 12.0..=25., 0.), (f32::NAN, 12.0..=25., 2.)] {
        assert_eq!(reply_ime_stroke(field, x, y, width), None);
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


fn reply_limit_notice_rect(bounds: Rect, field: Rect, dock: Rect, scale: f32) -> Option<Rect> {
    let gap = 5.0 * scale;
    let height = 24.0 * scale;
    let (top, bottom) = if field.bottom() <= dock.top() {
        (bounds.top(), dock.top().min(bounds.bottom()))
    } else if field.top() >= dock.bottom() {
        (dock.bottom().max(bounds.top()), bounds.bottom())
    } else {
        return None;
    };
    let y = if bottom - field.bottom() >= height + gap {
        field.bottom() + gap
    } else if field.top() - top >= height + gap {
        field.top() - height - gap
    } else {
        return None;
    };
    let rect = Rect::from_min_size(pos2(field.left(), y), vec2(field.width(), height));
    (bounds.contains_rect(rect) && rect.is_positive()).then_some(rect)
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

// Shared geometry is kept separate from focus/dispatch so a real headless
// paint can check layout without constructing a social action or service.
fn action_card_button_layout(p:&egui::Painter,s:f32,left:f32,y:f32,width:f32,label:&str)
    -> (Rect,std::sync::Arc<egui::Galley>)
{
    let mut job=egui::text::LayoutJob::simple(label.to_owned(),w::font(19.0*s),Color32::WHITE,(width-20.0*s).max(1.0));
    job.wrap.break_anywhere=true;
    let galley=p.layout_job(job);
    let height=(48.0*s).max(galley.size().y+16.0*s).max(paint::MIN_HIT_TARGET_PX);
    let rect=Rect::from_min_size(pos2(left,y),vec2(width,height));
    (rect,galley)
}

fn action_card_text(p:&egui::Painter,s:f32,left:f32,width:f32,y:f32,value:&str)->Rect {
    // Literal Home review/draft text is private even when it happens
    // to equal a QA control label. Do not register it with QA paint.
    let mut job=egui::text::LayoutJob::simple(value.to_owned(),w::font(18.0*s),Color32::WHITE,width.max(1.0));
    job.wrap.break_anywhere=true;
    job.round_output_to_gui=false;
    let galley=p.layout_job(job);
    let rect=Rect::from_min_size(pos2(left,y),galley.size());
    p.galley(rect.min,galley,Color32::WHITE);
    rect
}

fn button(bp:&mut BigPicture,ui:&Ui,s:f32,dim:Color32,scope:Id,rev:u64,tag:&'static str,label:&str,
    left:f32,y:f32,width:f32,bounds:Rect,active:bool,available:bool)->(f32,bool)
{
    let p=ui.painter().with_clip_rect(bounds);
    let (rect,galley)=action_card_button_layout(&p,s,left,y,width,label);
    let id=scope.with(("thread-action-card",tag));
    let enabled=active && available;
    let visible=enabled && bounds.contains_rect(super::detail_secondary_hit_rect(rect));
    let controller=super::detail_secondary_controller(bp,id);
    if !enabled && bp.focus.current==Some(id) { bp.focus.take_press(); }
    // A clipped or temporarily covered live action remains in the logical
    // scroll order. An unavailable action is only painted; an empty pointer
    // clip alone would still add it to the D-pad focus chain.
    let hit=if available {
        bp.focus.item(ui,id,rect,if visible {bounds} else {Rect::NOTHING},Place::Page)
    } else {
        crate::bigpicture::focus::Hit { focused:false, activated:false, glow:0.0, response:None }
    };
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
    draw_inner(actions,bp,ui,f.s,f.t.text_dim,scope,author,status,left,width,y,bounds,active,false)
}

/// Home's longer reviewed content has non-action reading stops, so a pad can
/// inspect every viewport-sized segment before reaching the confirm row.
pub(in crate::bigpicture) fn draw_home(actions:&Actions,bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Id,author:&str,status:&str,
    left:f32,width:f32,y:f32,bounds:Rect,active:bool)->(f32,Option<Choice>)
{
    draw_inner(actions,bp,ui,f.s,f.t.text_dim,scope,author,status,left,width,y,bounds,active,true)
}

#[allow(clippy::too_many_arguments)]
fn draw_inner(actions:&Actions,bp:&mut BigPicture,ui:&Ui,s:f32,dim:Color32,scope:Id,author:&str,status:&str,
    left:f32,width:f32,mut y:f32,bounds:Rect,active:bool,home_stops:bool)->(f32,Option<Choice>)
{
    let p=ui.painter().with_clip_rect(bounds);
    let mut choice=None;
    let mut text_slot=0u32;
    let mut text=|bp:&mut BigPicture,y:f32, value:&str| {
        let area=action_card_text(&p,s,left,width,y,value);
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
    if actions.recovered_reply {
        y=text(bp,y,&i18n::tr_dyn("This reply may already be posted. Check the thread before sending it again."));
    }
    if let Some(feedback)=actions.feedback { y=text(bp,y,&i18n::tr_dyn(feedback)); }
    let mut row=|bp:&mut BigPicture,y:f32,tag,label:&str,enabled,c| {
        let (bottom,accepted)=button(bp,ui,s,dim,scope,actions.revision,tag,label,left,y,width,bounds,active,enabled);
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
fn w53_reply_rejected_emoji_blocks_review_and_only_a_fresh_edit_clears_the_notice() {
    let mut feedback = None;
    let refused = osk::BoundedOverlayOutcome { rejected_emoji: true, ..Default::default() };
    let idle = osk::BoundedOverlayOutcome::default();
    assert!(reply_edit_feedback(&mut feedback, false, &refused, false));
    assert_eq!(feedback, Some(REPLY_TOO_LONG));
    assert!(!reply_edit_feedback(&mut feedback, false, &idle, false));
    assert_eq!(feedback, Some(REPLY_TOO_LONG));
    assert!(!reply_edit_feedback(&mut feedback, false, &idle, true));
    assert_eq!(feedback, None);
    feedback = Some("other");
    assert!(!reply_edit_feedback(&mut feedback, false, &idle, true));
    assert_eq!(feedback, Some("other"));
}

#[cfg(test)]
#[test]
fn w53_dlc_filter_and_thread_reply_keep_pinyin_candidate_atomic_at_limit() {
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use crate::test_textures::FrameTextures;
    use egui::{Event, Key, Modifiers, RawInput, ViewportId};

    for (scale, detail) in [(1.0_f32, false), (1.5, true)] {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
            let scope = Id::new("bounded-pinyin-reply");
            let draft = "🙂".repeat(LIMIT - 1);
            let caret = 3;
            let mut reply = Actions::default();
            reply.draft = draft.clone();
            reply.cursor = Some(osk::ActivityCursor::capture(&draft, caret, None, false));
            fn painted_limit_notice(shape: &egui::Shape, label: &str) -> bool {
                match shape {
                    egui::Shape::Text(text) => text.galley.job.text == label,
                    egui::Shape::Vec(items) => items.iter().any(|item| painted_limit_notice(item, label)),
                    _ => false,
                }
            }
            let label = i18n::tr_dyn(REPLY_TOO_LONG);
            let mut step = |reply: &mut Actions, press: Option<Press>, events: Vec<Event>, open: bool| {
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 * 0.15;
                let mut raw = RawInput { screen_rect: Some(bounds), time: Some(now),
                    focused: true, events, ..Default::default() };
                let viewport = raw.viewports.entry(ViewportId::ROOT).or_default();
                viewport.native_pixels_per_point = Some(scale);
                viewport.focused = Some(true);
                let mut out = ctx.run_ui(raw, |ui| {
                    if open { reply.open_editor(&ctx, scope); }
                    let mut presses = press.into_iter().map(|p| (p, false)).collect();
                    reply.route_editor(&ctx, &mut presses);
                    reply.draw_reply_frame(&mut bp, ui, bounds, scale, &ui::Theme::default(), now, scope, detail, false);
                });
                textures.finish(&mut out);
                out.shapes.iter().any(|shape| painted_limit_notice(&shape.shape, &label))
            };
            step(&mut reply, None, vec![], true);
            step(&mut reply, None, vec![], false);
            let set_spelling = |reply: &mut Actions, raw| {
                reply.editor.as_mut().unwrap().keyboard.seed_bounded_pinyin_fixture(raw);
            };
            let retained = |reply: &Actions, raw, page| {
                let ed = reply.editor.as_ref().expect("rejected candidate must not close or submit the reply");
                assert_eq!((reply.draft.as_str(), ed.keyboard.caret), (draft.as_str(), caret));
                let (actual, actual_page, words) = ed.keyboard.bounded_pinyin_fixture();
                assert_eq!((actual, actual_page), (raw,page));
                assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
                words.first().copied()
            };
            let key_text = |key, text: &str| vec![
                Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE },
                Event::Text(text.into()),
            ];

            set_spelling(&mut reply, "nihao");
            step(&mut reply, None, vec![], false);
            assert_eq!(retained(&reply, "nihao", 1), Some("你好"));
            assert!(step(&mut reply, Some(Press::Y), vec![], false), "render localized rejection in the visible editor");
            retained(&reply, "nihao", 1);
            assert_eq!(reply.feedback, Some(REPLY_TOO_LONG));

            set_spelling(&mut reply, "shijie");
            step(&mut reply, None, vec![], false);
            step(&mut reply, Some(Press::Rb), vec![], false);
            step(&mut reply, None, vec![], false);
            assert!(retained(&reply, "shijie", 2).unwrap().chars().count() > 1);
            reply.feedback = None;
            step(&mut reply, None, key_text(Key::Num1, "1"), false);
            retained(&reply, "shijie", 2);
            assert_eq!(reply.feedback, Some(REPLY_TOO_LONG));

            set_spelling(&mut reply, "fps");
            step(&mut reply, None, vec![], false);
            assert_eq!(retained(&reply, "fps", 0), None);
            reply.feedback = None;
            step(&mut reply, None, key_text(Key::Space, " "), false);
            retained(&reply, "fps", 0);
            assert_eq!(reply.feedback, Some(REPLY_TOO_LONG));
            reply.feedback = None;
            step(&mut reply, Some(Press::Rt), vec![], false);
            retained(&reply, "fps", 0);
            assert_eq!(reply.feedback, Some(REPLY_TOO_LONG));

            set_spelling(&mut reply, "shi");
            step(&mut reply, None, vec![], false);
            let word = retained(&reply, "shi", 1).unwrap();
            assert_eq!(word.chars().count(), 1);
            assert!(!step(&mut reply, Some(Press::Y), vec![], false), "accepted word clears the obsolete warning");
            let ed = reply.editor.as_ref().expect("word selection must not review or send");
            let offset = osk::char_to_byte(&draft, caret);
            assert_eq!(reply.draft, format!("{}{word}{}", &draft[..offset], &draft[offset..]));
            assert_eq!((reply.draft.chars().count(), ed.keyboard.caret), (LIMIT, caret + 1));
            assert!(reply.draft.len() <= 4000 && !ed.keyboard.composing());
            assert!(reply.feedback.is_none() && reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
        });
    }
}

#[cfg(test)]
#[test]
#[allow(deprecated)] // Old backends' lifecycle events are not Wayland transaction receipts.
fn w53_m41q_home_and_detail_reply_clear_keeps_only_owned_commits() {
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use crate::test_textures::FrameTextures;
    use egui::{Event, ImeEvent, RawInput, ViewportId};

    let original = "A\u{754c}e\u{301}B";
    let same = "\u{540c}";
    let selected = osk::ActivityCursor::capture(original, 1, Some(4), false);
    let pre = |s: &str| Event::Ime(ImeEvent::Preedit { text: s.into(), active_range_chars: None });
    let commit = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
    let text = |s: &str| Event::Text(s.into());
    for (detail, scale) in [(false, 1.0_f32), (true, 1.5)] {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
        let scope = Id::unique(("m41q-reply", detail));
        let opener = scope.with(("thread-action-card", "reply"));
        bp.focus.current = Some(opener);
        let mut reply = Actions::default();
        reply.draft = original.into();
        reply.cursor = Some(selected);

        // The two identical Commit strings are separate transactions. The later
        // equal Text has no native echo receipt at all and is a separate edit.
        for frame in 0..=16 {
            let events = match frame {
                2 => vec![pre("previous")],
                4 | 7 | 12 => vec![pre("ni")],
                5 | 8 => vec![pre("")],
                6 | 11 => vec![commit("stale"), text("stale")],
                9 => vec![Event::Ime(ImeEvent::Disabled)],
                10 => vec![Event::Ime(ImeEvent::Enabled)],
                13 | 14 => vec![pre(""), commit(same), text(same)],
                15 => vec![text(same)],
                _ => Vec::new(),
            };
            let mut raw = RawInput { screen_rect: Some(bounds), time: Some(1.0 + f64::from(frame)),
                focused: true, events, ..Default::default() };
            let vp = raw.viewports.entry(ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            let mut out = ctx.run_ui(raw, |ui| {
                if frame == 0 { reply.open_editor(&ctx, scope); }
                let mut presses = match frame {
                    3 | 16 => vec![(Press::B, false)],
                    6 | 11 | 13 | 14 => vec![(Press::Rt, false)],
                    _ => Vec::new(),
                };
                reply.route_editor(&ctx, &mut presses);
                reply.draw_reply_frame(&mut bp, ui, bounds, scale, &ui::Theme::default(),
                    1.0 + f64::from(frame), scope, detail, true);
            });
            textures.finish(&mut out);
            let count = (frame as usize).saturating_sub(12).min(3);
            let expected = if count == 0 { original.to_string() } else { format!("A{}B", same.repeat(count)) };
            assert_eq!(reply.draft, expected, "detail={detail} frame={frame}");
            assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending, "frame={frame}");
            assert_eq!(bp.focus.current, Some(opener), "frame={frame}");
            if (1..16).contains(&frame) {
                let receipt = out.platform_output.ime.expect("the actual Home/Detail field offered native editing");
                assert!(receipt.rect.is_positive() && receipt.cursor_rect.is_positive());
                let ed = reply.editor.as_ref().expect("the first Back only retires composition");
                let cursor = if count == 0 { selected } else {
                    osk::ActivityCursor::capture(&expected, 1+count, None, false)
                };
                assert_eq!(ed.keyboard.activity_cursor(ed.target, &reply.draft), Some(cursor), "frame={frame}");
            } else if frame == 16 {
                assert!(reply.editor.is_none() && out.platform_output.ime.is_none());
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w53_m41j_reply_cleared_preedit_cannot_rearm_home_or_detail_after_back() {
    use crate::bigpicture::{input, steam_skin_switch::ActiveSkin};
    use crate::test_textures::FrameTextures;
    use egui::{Event, ImeEvent, Key, Modifiers, RawInput, ViewportId};

    let original = "A\u{754c}e\u{301}B";
    let selection = osk::ActivityCursor::capture(original, 1, Some(4), false);
    let accepted = "A\u{65b0}B";
    let preedit = |s: &str| Event::Ime(ImeEvent::Preedit {text: s.into(), active_range_chars: None});
    let terminal = |s: &str| vec![Event::Ime(ImeEvent::Commit(s.into())), Event::Text(s.into())];

    for (detail, scale) in [(false, 1.0_f32), (true, 1.5)] {
        for escape in [false, true] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
            let scope = Id::unique(("m41j-reply", detail, escape));
            let opener = scope.with(("thread-action-card", "reply"));
            bp.focus.current = Some(opener);
            let mut reply = Actions::default();
            reply.draft = original.into();
            reply.cursor = Some(selection);

            for step in 0..=8 {
                let now = 1.0 + f64::from(step);
                let mut events = match step {
                    2 => vec![preedit("old")],
                    3 => terminal("cancelled"),
                    4 => vec![preedit("late"), preedit("")],
                    5 => terminal("stale"),
                    6 => vec![preedit("fresh")],
                    7 => terminal("\u{65b0}"),
                    _ => vec![],
                };
                if step == 3 && escape {
                    events.push(Event::Key {key: Key::Escape, physical_key: Some(Key::Escape),
                        pressed: true, repeat: false, modifiers: Modifiers::NONE});
                }
                let mut raw = RawInput {screen_rect: Some(bounds), time: Some(now), focused: true,
                    events, ..Default::default()};
                let viewport = raw.viewports.entry(ViewportId::ROOT).or_default();
                viewport.native_pixels_per_point = Some(scale);
                viewport.focused = Some(true);
                let mut dock = None;
                let mut mapped_back = false;
                let mut out = ctx.run_ui(raw, |ui| {
                    if step == 0 { reply.open_editor(&ctx, scope); }
                    let mut presses: Vec<_> = input::keyboard(&ctx, true).into_iter().map(|p| (p, true)).collect();
                    mapped_back = presses.iter().any(|(p, _)| *p == Press::B);
                    if step == 3 && !escape { presses.push((Press::B, false)); }
                    // A mixed terminal/trigger batch never advances the review.
                    if matches!(step, 3 | 7 | 8) { presses.push((Press::Rt, false)); }
                    reply.route_editor(&ctx, &mut presses);
                    reply.draw_reply_frame(&mut bp, ui, bounds, scale, &ui::Theme::default(), now, scope, detail, false);
                    dock = osk::painted_keyboard_rect(&ctx);
                });
                textures.finish(&mut out);

                let case = format!("detail={detail} escape={escape} step={step}");
                assert_eq!(mapped_back, step == 3 && escape, "actual Escape-to-Back route: {case}");
                assert_eq!(reply.draft, if step < 7 { original } else { accepted }, "{case}");
                assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending, "{case}");
                if (1..=7).contains(&step) {
                    let dock = dock.expect("current keyboard draw receipt");
                    let ime = out.platform_output.ime.expect("current visible reply field");
                    assert!(dock.is_positive() && ime.rect.is_positive() && !dock.intersect(ime.rect).is_positive(), "{case}");
                    assert!(!ime.should_interrupt_composition, "{case}");
                    let ed = reply.editor.as_ref().expect("only retire the composition, not the editor");
                    let expected = if step < 7 { selection } else { osk::ActivityCursor::capture(accepted, 2, None, false) };
                    assert_eq!(ed.keyboard.activity_cursor(ed.target, &reply.draft), Some(expected), "{case}");
                    assert_eq!(bp.focus.current, Some(opener), "{case}");
                } else if step == 8 {
                    assert!(reply.editor.is_none() && out.platform_output.ime.is_none(), "{case}");
                    assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "prepare"))), "{case}");
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w53_thread_reply_never_edits_until_actual_field_visible() {
    use crate::bigpicture::{osk_prefs::{OskPositionMode, OskPreferences}, steam_skin_switch::ActiveSkin};
    use crate::test_textures::FrameTextures;
    use egui::{Event, ImeEvent, Key, Modifiers, RawInput, ViewportId};
    let original = "A中文字B";
    let selection = osk::ActivityCursor::capture(original, 1, Some(4), false);
    let commit = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
    let text = |s: &str| Event::Text(s.into());
    let preedit = |s: &str| Event::Ime(ImeEvent::Preedit { text: s.into(), active_range_chars: None });
    let repeat = || Event::Key { key: Key::Backspace, physical_key: Some(Key::Backspace),
        pressed: true, repeat: true, modifiers: Modifiers::NONE };

    for scale in [1.0, 1.42, 1.5] {
        for dock_top in [false, true] {
            for detail in [false, true] {
                let ctx = Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let theme = ui::Theme::default();
                let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
                let clip_y = if dock_top { bounds.top() } else { bounds.bottom() - 4.0 };
                let tiny = Rect::from_min_size(pos2(0.0, clip_y), vec2(bounds.width(), 4.0));
                let scope = Id::new(("fixture-reply", dock_top, detail));
                let mut reply = Actions::default();
                reply.draft = original.into();
                reply.cursor = Some(selection);
                let position = if dock_top { OskPositionMode::DockTop } else { OskPositionMode::DockBottom };
                let new_text = if dock_top { "✓" } else { "新" };
                for (step, clip, events, button, expected, concealed) in [
                    (0, bounds, vec![], None, original.to_owned(), false),
                    (1, bounds, vec![], None, original.to_owned(), false),
                    (2, bounds, vec![preedit("preedit")], None, original.to_owned(), false),
                    (3, tiny, vec![commit("不可见"), text("不可见"), text("blind"), repeat()], Some(Press::Rt), original.to_owned(), true),
                    (4, tiny, vec![text("again"), repeat()], Some(Press::Y), original.to_owned(), true),
                    (5, bounds, vec![commit("late"), text("late"), text("reopen")], Some(Press::X), original.to_owned(), false),
                    (6, bounds, vec![text(new_text)], None, format!("A{new_text}B"), false),
                    (7, tiny, vec![text("do not change")], Some(Press::B), format!("A{new_text}B"), true),
                ] {
                    let now = 1.0 + step as f64;
                    let mut input = RawInput { screen_rect: Some(bounds), time: Some(now),
                        focused: true, events, ..Default::default() };
                    let viewport = input.viewports.entry(ViewportId::ROOT).or_default();
                    viewport.native_pixels_per_point = Some(scale);
                    viewport.focused = Some(true);
                    let mut out = ctx.run_ui(input, |ui| {
                        ui.set_clip_rect(clip);
                        if step == 0 {
                            reply.open_editor(&ctx, scope);
                            let ed = reply.editor.as_mut().unwrap();
                            ed.keyboard.apply_preferences(OskPreferences { position, ..Default::default() });
                            ed.keyboard.restore_activity_cursor(original, selection);
                        }
                        let mut presses: Vec<_> = button.into_iter().map(|p| (p, false)).collect();
                        reply.route_editor(&ctx, &mut presses);
                        assert!(presses.is_empty());
                        reply.draw_reply_frame(&mut bp, ui, bounds, scale, &theme, now, scope, detail, false);
                        assert_eq!(reply.draft, expected, "step={step} scale={scale} top={dock_top} detail={detail}");
                        assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
                        assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Ime(_)))));
                        if step == 7 {
                            assert!(reply.editor.is_none());
                            assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "reply"))));
                        } else {
                            let ed = reply.editor.as_ref().unwrap();
                            if step > 0 {
                                assert_eq!(ed.concealed, concealed, "step={step} detail={detail}");
                            }
                            if (1..=5).contains(&step) {
                                assert_eq!(ed.keyboard.activity_cursor(ed.target, original), Some(selection));
                            }
                            if step == 1 {
                                let actual = osk::painted_keyboard_rect(&ctx).expect("real keyboard paint");
                                assert_eq!(actual.center().y < bounds.center().y, dock_top);
                            }
                        }
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w53_thread_reply_publishes_wayland_ime_rect_only_when_visible_and_focused() {
    check_thread_reply_wayland_ime(false);
}

#[cfg(test)]
#[test]
fn w53_thread_reply_retires_missing_popup_anchor_without_losing_current_ime() {
    check_thread_reply_wayland_ime(true);
}

#[cfg(test)]
fn check_thread_reply_wayland_ime(missing_anchor: bool) {
    use crate::bigpicture::{osk_prefs::{OskPositionMode, OskPreferences}, steam_skin_switch::ActiveSkin};
    use crate::test_textures::FrameTextures;
    use egui::{Event, IMEPurpose, RawInput, ViewportId};
    let draft = "中文回复 / 日本語テスト\n第二行ひらがな・カタカナ🙂";
    let cursor = osk::ActivityCursor::capture(draft, draft.chars().count(), None, false);

    for scale in [1.0_f32, 1.42, 1.5] {
        for dock_top in [false, true] {
            for detail in [false, true] {
                let ctx = Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let theme = ui::Theme::default();
                let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
                let clip_y = if dock_top { bounds.top() } else { bounds.bottom() - 4.0 };
                let tiny = Rect::from_min_size(pos2(0.0, clip_y), vec2(bounds.width(), 4.0));
                let scope = Id::new(("fixture-reply-wayland-ime", dock_top, detail));
                let position = if dock_top { OskPositionMode::DockTop } else { OskPositionMode::DockBottom };
                let mut reply = Actions::default();
                reply.draft = draft.into();
                reply.cursor = Some(cursor);
                let key_a = Id::unique(("bp-osk-k", 2usize, 1usize));
                let stale_anchor = Id::new(("fixture-reply-ime-popup", dock_top, detail));
                let mut painted_anchor = None;
                let mut previous_ime = None;
                let mut pre_popup_ime = None;

                // A new OSK Area measures invisibly in the first single pass. A
                // cold open must not lend Wayland a predicted field/caret.
                // The real B cancellation retires the extended layer before
                // draw_panel (no actual keyboard receipt). Its requested
                // repaint is exactly one new neutral frame, not a timed wait.
                for step in -1_i32..=8 {
                    let now = match step {
                        7 => 7.0 + 1.0 / 60.0,
                        8 => 8.0, // preserve the original final B timestamp
                        _ => 1.0 + f64::from(step),
                    };
                    let scenario = format!(
                        "step={step} scale={scale} top={dock_top} detail={detail} missing_anchor={missing_anchor} anchor={:?}",
                        if missing_anchor { stale_anchor } else { key_a }
                    );
                    let (clip, focused, events, button) = match step {
                        -1 => (bounds, true, vec![Event::Text("stale".into())], None),
                        0 | 2 | 5 | 7 => (bounds, true, vec![], None),
                        1 => (tiny, true, vec![], None),
                        3 => (bounds, false, vec![Event::WindowFocused(false)], None),
                        4 => (bounds, true, vec![Event::WindowFocused(true)], None),
                        6 | 8 => (bounds, true, vec![], Some(Press::B)),
                        _ => unreachable!(),
                    };
                    let mut input = RawInput {
                        screen_rect: Some(bounds),
                        time: Some(now),
                        focused,
                        events,
                        ..Default::default()
                    };
                    let viewport = input.viewports.entry(ViewportId::ROOT).or_default();
                    viewport.native_pixels_per_point = Some(scale);
                    viewport.focused = Some(focused);
                    viewport.minimized = Some(false);
                    let mut actual_keyboard = None;
                    let mut current_pass_ime = None;
                    let mut preexisting_ime = false;
                    let mut preexisting_keyboard = None;
                    let mut same_pass_anchor = None;
                    let mut stale_anchor_registered = false;
                    let mut popup_was_open = false;
                    // Explicitly give the retirement frame the last *real*
                    // published rectangle, as if an earlier same-pass painter
                    // had left it behind. A fresh egui run itself starts empty.
                    let retiring = matches!(step, 1 | 3 | 6 | 8) || (step == 5 && !missing_anchor);
                    let old_output = if step == 6 {
                        // Step 5 correctly withheld IME under the real accent
                        // popup. Seed the genuine step-4 output to also prove
                        // that B's no-paint boundary clears a stale owner.
                        pre_popup_ime
                    } else if retiring { previous_ime } else { None };
                    let mut out = ctx.run_ui(input, |ui| {
                        ui.set_clip_rect(clip);
                        preexisting_ime = ctx.output(|o| o.ime.is_some());
                        preexisting_keyboard = osk::painted_keyboard_rect(&ctx);
                        if let Some(old) = old_output {
                            ctx.output_mut(|o| o.ime = Some(old));
                        }
                        if step == -1 {
                            reply.open_editor(&ctx, scope);
                            let ed = reply.editor.as_mut().unwrap();
                            ed.keyboard.apply_preferences(OskPreferences { position, ..Default::default() });
                            ed.keyboard.restore_activity_cursor(draft, cursor);
                        }
                        if step == 3 {
                            assert!(focus_only_blur(&ctx), "actual blur {scenario}");
                        }
                        if step == 5 {
                            let ed = reply.editor.as_mut().unwrap();
                            // Steam OSK re-resolves the anchor against the
                            // current visible caps. The open API alone does
                            // not establish an owner: an arbitrary ID is
                            // correctly retired by the real overlay.
                            let rect = painted_anchor.unwrap_or_else(|| panic!("step 4 painted the real a cap {scenario}"));
                            let anchor = if missing_anchor { stale_anchor } else { key_a };
                            assert!(ed.keyboard.open_extended_popup(anchor, rect, 'a'), "{scenario}");
                            assert!(ed.keyboard.has_extended_popup(), "{scenario}");
                        }
                        if step == 6 {
                            popup_was_open = reply.editor.as_ref()
                                .is_some_and(|ed| ed.keyboard.has_extended_popup());
                        }
                        let mut presses: Vec<_> = button.into_iter().map(|p| (p, false)).collect();
                        reply.route_editor(&ctx, &mut presses);
                        assert!(presses.is_empty(), "private editor consumed routed batch {scenario}");
                        reply.draw_reply_frame(&mut bp, ui, bounds, scale, &theme, now, scope, detail, false);
                        actual_keyboard = osk::painted_keyboard_rect(&ctx);
                        current_pass_ime = ctx.output(|o| o.ime);
                        if step == 4 {
                            // Take the anchor witness inside this very paint
                            // pass, after the actual keyboard producer ran.
                            same_pass_anchor = ctx.read_response(key_a).map(|cap| cap.rect);
                            stale_anchor_registered = ctx.read_response(stale_anchor).is_some();
                        }
                    });
                    textures.finish(&mut out);
                    assert_eq!(out.platform_output.num_completed_passes, 1, "{scenario}");
                    assert!(!preexisting_ime, "old output must not cross egui runs {scenario}");
                    assert!(preexisting_keyboard.is_none(), "old keyboard receipt must not cross egui runs {scenario}");
                    if retiring {
                        assert!(old_output.is_some(), "retirement must clear a real preceding rectangle {scenario}");
                    }
                    assert_eq!(
                        current_pass_ime.map(|ime| (ime.rect, ime.cursor_rect)),
                        out.platform_output.ime.map(|ime| (ime.rect, ime.cursor_rect)),
                        "distinguish actual pass ownership from appended output {scenario}",
                    );
                    previous_ime = out.platform_output.ime;
                    if step == 4 {
                        pre_popup_ime = previous_ime;
                    }
                    assert_eq!(reply.draft, draft, "IME rectangle lifecycle must not edit the draft {scenario}");
                    assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending,
                        "no review/send state or submission {scenario}");

                    // The original post-accent positive assertions belong to
                    // the first *actual* restored paint (step 7), never the
                    // consumed B layer-retirement pass (step 6).
                    let expect_ime = matches!(step, 0 | 2 | 4 | 7) || (step == 5 && missing_anchor);
                    if expect_ime {
                        let keyboard = actual_keyboard.unwrap_or_else(|| panic!(
                            "real keyboard paint {scenario}; actual IME={:?} editor={}",
                            current_pass_ime.map(|ime| (ime.rect, ime.cursor_rect)), reply.editor.is_some()
                        ));
                        assert_eq!(keyboard.center().y < bounds.center().y, dock_top, "{scenario}");
                        let ime = out.platform_output.ime.unwrap_or_else(|| panic!(
                            "expected Wayland IME output when visible and focused {scenario}; keyboard={keyboard:?}"
                        ));
                        assert_eq!(ime.purpose, IMEPurpose::Normal, "{scenario}");
                        assert!(!ime.should_interrupt_composition, "{scenario}");
                        assert!(ime.rect.is_finite() && ime.rect.is_positive(),
                            "{scenario}");
                        assert!(ime.cursor_rect.is_finite(),
                            "{scenario}");
                        assert!(bounds.contains_rect(ime.rect),
                            "ime.rect={:?} outside bounds={:?} {scenario}",
                            ime.rect, bounds);
                        assert!(ime.rect.contains_rect(ime.cursor_rect),
                            "cursor_rect={:?} outside ime.rect={:?} {scenario}",
                            ime.cursor_rect, ime.rect);
                        assert!(!keyboard.intersect(ime.rect).is_positive(),
                            "ime.rect={:?} overlaps keyboard={:?} {scenario}",
                            ime.rect, keyboard);
                        assert!(!keyboard.intersect(ime.cursor_rect).is_positive(),
                            "cursor_rect={:?} overlaps keyboard={:?} {scenario}",
                            ime.cursor_rect, keyboard);
                        if step == 4 {
                            let cap = same_pass_anchor.unwrap_or_else(|| panic!("a cap in the actual returned keyboard {scenario}"));
                            assert!(cap.is_positive() && keyboard.contains_rect(cap),
                                "a cap must be fully in the real keyboard {scenario}");
                            assert!(!stale_anchor_registered,
                                "the deliberately absent anchor must not be a registered widget {scenario}");
                            painted_anchor = Some(cap);
                            assert_eq!(reply.editor.as_ref().unwrap().keyboard.activity_cursor(
                                reply.editor.as_ref().unwrap().target, draft), Some(cursor),
                                "refocused field retains the original cursor before accent {scenario}");
                        }
                        if step == 5 && missing_anchor {
                            assert!(!reply.editor.as_ref().unwrap().keyboard.has_extended_popup(),
                                "the absent cap must retire even though the current focused field remains valid {scenario}");
                            break;
                        }
                        if step == 7 {
                            let ed = reply.editor.as_ref().unwrap_or_else(|| panic!(
                                "first neutral repaint must keep the editor open {scenario}"
                            ));
                            assert!(!ed.keyboard.has_extended_popup() && !ed.concealed && ed.blurred.is_none(),
                                "actual visible editor restored on this one neutral frame {scenario}");
                            assert_eq!(ed.keyboard.activity_cursor(ed.target, draft), Some(cursor),
                                "neutral repaint must retain original cursor {scenario}");
                        }
                    } else {
                        assert!(out.platform_output.ime.is_none(),
                            "IME must be cleared {scenario}");
                        match step {
                            -1 => {
                                assert!(actual_keyboard.is_none(), "sizing is not a keyboard paint {scenario}");
                                assert!(reply.editor.as_ref().unwrap().concealed, "{scenario}");
                                assert_eq!(reply.draft, draft, "cold input cannot edit an unpainted field {scenario}");
                            }
                            1 => assert!(reply.editor.as_ref().unwrap().concealed, "{scenario}"),
                            3 => assert!(reply.editor.as_ref().unwrap().blurred.is_some(), "{scenario}"),
                            5 => {
                                assert!(actual_keyboard.is_some(), "the actual covered keyboard must paint {scenario}");
                                assert!(reply.editor.as_ref().unwrap().keyboard.has_extended_popup(),
                                    "genuine accent owner must remain open {scenario}");
                            }
                            6 => {
                                assert!(popup_was_open, "B must cancel a genuinely open accent {scenario}");
                                assert!(actual_keyboard.is_none(),
                                    "B cancels before draw_panel; no current keyboard receipt {scenario}");
                                let ed = reply.editor.as_ref().unwrap_or_else(|| panic!(
                                    "B on extended popup must keep editor open {scenario}"
                                ));
                                assert!(!ed.keyboard.has_extended_popup() && ed.concealed,
                                    "accent retired; no field witness yet {scenario}");
                                assert_eq!(ed.keyboard.activity_cursor(ed.target, draft), Some(cursor),
                                    "B retirement must retain original cursor {scenario}");
                            }
                            8 => {
                                assert!(actual_keyboard.is_none(), "second B must not lend a keyboard receipt {scenario}");
                                assert!(reply.editor.is_none(), "second B closes the editor {scenario}");
                                assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "reply"))),
                                    "return to actual reply control {scenario}");
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w53_home_reply_first_paint_after_dock_preference_publish_avoids_actual_keyboard() {
    use crate::bigpicture::{
        osk_prefs::{OskPositionMode, OskPreferences}, steam_skin_switch::ActiveSkin,
    };
    use crate::test_textures::FrameTextures;

    for scale in [1.0, 1.42, 1.5] {
        for first_top in [false, true] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
            let scope = Id::new("fixture-home-live-dock-preference");
            let theme = ui::Theme::default();
            let mut reply = Actions::default();
            reply.draft = "Synthetic reply".into();

            // Measure the real foreground Area before publishing either
            // changed preference; both publications still require a paint
            // in their very first frame (not a later settling frame).
            for (step, top, scale_pct) in [(-1_i32, first_top, 85), (0, first_top, 85), (1, !first_top, 125), (2, !first_top, 125)] {
                if (0..=1).contains(&step) {
                    osk::publish_overlay_preferences_for_test(&ctx, OskPreferences {
                        position: if top { OskPositionMode::DockTop } else { OskPositionMode::DockBottom },
                        scale_pct,
                        ..Default::default()
                    });
                }
                let now = 1.0 + f64::from(step);
                let mut input = egui::RawInput {
                    screen_rect: Some(bounds), focused: true, time: Some(now), ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                let mut dock = None;
                let mut presses = if step == 2 { vec![(Press::B, false)] } else { Vec::new() };
                let mut out = ctx.run_ui(input, |ui| {
                    ui.set_clip_rect(bounds);
                    if step == -1 { reply.open_editor(&ctx, scope); }
                    reply.route_editor(&ctx, &mut presses);
                    reply.draw_reply_frame(&mut bp, ui, bounds, scale, &theme, now, scope, false, false);
                    dock = osk::painted_keyboard_rect(&ctx);
                });
                textures.finish(&mut out);

                assert!(presses.is_empty());
                assert_eq!(reply.draft, "Synthetic reply");
                assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
                if step == -1 {
                    assert!(dock.is_none() && out.platform_output.ime.is_none(),
                        "sizing-only pass must not publish a keyboard or IME rect");
                    assert!(reply.editor.as_ref().unwrap().concealed);
                } else if step == 2 {
                    assert!(reply.editor.is_none());
                    assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "reply"))));
                } else {
                    let dock = dock.expect("actual same-frame keyboard");
                    let field = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == Color32::from_rgb(43, 53, 67) => Some(rect.rect),
                        _ => None,
                    }).expect("actual same-frame Home reply field");
                    assert!(bounds.contains_rect(field) && field.is_positive());
                    assert_eq!(dock.center().y < bounds.center().y, top);
                    assert!(if top { dock.bottom() <= field.top() } else { field.bottom() <= dock.top() },
                        "step={step} scale={scale} top={top} field={field:?} dock={dock:?}");
                }
            }
        }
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
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,clip,true,allowed);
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
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,view,true,enabled);
                assert!(bottom>=80.0+48.0*scale);
                assert_eq!(accepted,expected);
                bp.focus.end(&[id],id);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}

#[cfg(test)]
fn w53_collect_text_galleys(
    shape: &egui::Shape,
    clip: Rect,
    out: &mut Vec<(Rect, std::sync::Arc<egui::Galley>)>,
) {
    match shape {
        egui::Shape::Text(text) => out.push((clip, std::sync::Arc::clone(&text.galley))),
        egui::Shape::Vec(shapes) => {
            for inner in shapes {
                w53_collect_text_galleys(inner, clip, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[test]
fn w53_detail_multiline_reply_enables_pinyin_on_open_and_pointer_only_roundtrip() {
    use crate::bigpicture::{
        osk_prefs::{OskInputLanguage, OskPositionMode, OskPreferences},
        steam_skin_switch::ActiveSkin,
    };
    use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton, RawInput, ViewportId};

    fn qwerty_key_id(ch: char) -> Id {
        let (row, col) = match ch {
            'q' => (1usize, 1usize), 'w' => (1, 2), 'e' => (1, 3), 'r' => (1, 4), 't' => (1, 5),
            'y' => (1, 6), 'u' => (1, 7), 'i' => (1, 8), 'o' => (1, 9), 'p' => (1, 10),
            'a' => (2, 1), 's' => (2, 2), 'd' => (2, 3), 'f' => (2, 4), 'g' => (2, 5),
            'h' => (2, 6), 'j' => (2, 7), 'k' => (2, 8), 'l' => (2, 9),
            'z' => (3, 1), 'x' => (3, 2), 'c' => (3, 3), 'v' => (3, 4), 'b' => (3, 5),
            'n' => (3, 6), 'm' => (3, 7),
            other => panic!("unsupported qwerty test key {other:?}"),
        };
        Id::unique(("bp-osk-k", row, col))
    }

    let ctx = Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let mut textures = FrameTextures::default();
    let theme = ui::Theme::default();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
    let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
    let first_candidate = Id::unique(("bp-osk-pinyin", 2usize));
    let seed = "这是一段用于详情页多行自动换行与软键盘停靠回归测试的离线中文长拟文，用来验证打开首帧即启用拼音布局与语言切换键且软键盘不遮挡多行文本。\n第二行纯指针回环继续输入：";
    let mut now = 1.0_f64;

    for (visit, scale) in [1.0_f32, 1.5].into_iter().enumerate() {
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        let prefs = OskPreferences {
            position: OskPositionMode::DockBottom,
            overlay_position: Some(OskPositionMode::DockBottom),
            current_layout: Some(OskInputLanguage::ZhCnPinyin),
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            key_hover_haptics: false,
            ..Default::default()
        };
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_osk_prefs"), prefs));

        let scope = Id::new(("w53-detail-multiline-pinyin-roundtrip", scale.to_bits()));
        let mut reply = Actions::default();
        reply.draft = seed.to_owned();

        let mut step_frame = |textures: &mut FrameTextures,
                              reply: &mut Actions,
                              open: bool,
                              route: bool,
                              events: Vec<Event>|
                              -> (Option<&'static str>, Option<Id>, Option<Rect>, Vec<egui::epaint::ClippedShape>) {
            now += 0.04;
            let mut input = RawInput {
                screen_rect: Some(bounds),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            let vp = input.viewports.entry(ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            vp.minimized = Some(false);
            let mut opened_lang = None;
            let mut opened_target = None;
            let mut keyboard_rect = None;
            let mut out = ctx.run_ui(input, |ui| {
                if open {
                    reply.open_editor(&ctx, scope);
                    if let Some(ed) = reply.editor.as_ref() {
                        opened_lang = Some(ed.keyboard.qa_language());
                        opened_target = Some(ed.target);
                    }
                }
                if route {
                    let mut presses = Vec::new();
                    reply.route_editor(&ctx, &mut presses);
                    debug_assert!(presses.is_empty());
                }
                reply.draw_reply_frame(&mut bp, ui, bounds, scale, &theme, now, scope, true, false);
                keyboard_rect = osk::painted_keyboard_rect(&ctx);
            });
            textures.finish(&mut out);
            (opened_lang, opened_target, keyboard_rect, out.shapes)
        };

        let verify_geometry = |reply: &Actions,
                               initial_target: Id,
                               keyboard_rect: Option<Rect>,
                               shapes: &[egui::epaint::ClippedShape],
                               stage: &str| {
            let ed = reply.editor.as_ref().expect("detail reply editor must stay open");
            assert_eq!(ed.target, initial_target, "target changed at {stage} scale={scale}");
            assert!(ed.scroll_y.is_finite() && ed.scroll_y >= 0.0, "invalid scroll_y at {stage} scale={scale}");
            let kb = keyboard_rect.expect("real keyboard paint");
            let (field, inner, _) = super::activity_compose_rects(bounds, kb, scale, false)
                .expect("detail multiline compose field outside keyboard");
            assert!(bounds.contains_rect(field) && field.contains_rect(inner),
                "compose field out of bounds at {stage} scale={scale}");
            assert!(!kb.intersect(field).is_positive() && !kb.intersect(inner).is_positive(),
                "keyboard overlaps multiline field at {stage} scale={scale}: kb={kb:?} field={field:?}");
            let mut galleys = Vec::new();
            for clipped in shapes {
                w53_collect_text_galleys(&clipped.shape, clipped.clip_rect, &mut galleys);
            }
            let (clip, draft_galley) = galleys.into_iter()
                .find(|(_, g)| g.job.text == reply.draft)
                .expect("painted multiline draft galley");
            assert!(draft_galley.rows.len() >= 2,
                "expected multiline wrap at {stage} scale={scale}, rows={}", draft_galley.rows.len());
            assert!(!kb.intersect(clip).is_positive(),
                "keyboard overlaps draft clip at {stage} scale={scale}");
            assert!(draft_galley.size().x <= inner.width() + 1.0,
                "draft galley width {} exceeds inner width {} at {stage} scale={scale}",
                draft_galley.size().x, inner.width());
            assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
        };

        if visit == 0 {
            // Keep the persistent Context/texture consumer across visits.
            // A genuinely cold Area has no paint during measurement, but
            // Pinyin must already be chosen and editing must not be armed.
            let (lang, target, sizing, _) = step_frame(&mut textures, &mut reply, true, false, vec![]);
            assert_eq!(lang, Some("ZhCnPinyin"));
            assert!(sizing.is_none() && reply.editor.as_ref().unwrap().concealed);
            assert_eq!(reply.draft, seed);
            let (_, _, first, shapes) = step_frame(&mut textures, &mut reply, false, false, vec![]);
            verify_geometry(&reply, target.unwrap(), first, &shapes, "cold-first-visible");
            assert!(reply.editor.as_ref().unwrap().keyboard.focus.exists(globe));
            reply.cancel_transient(None);
        }

        // Frame 0 (frame == ed.opened, routed == false, owned == false):
        // ZhCnPinyin and Globe must be active immediately on open.
        let (opened_lang, opened_target, kb0, shapes0) = step_frame(&mut textures, &mut reply, true, false, vec![]);
        assert_eq!(opened_lang, Some("ZhCnPinyin"), "open_editor must initialize ZhCnPinyin scale={scale}");
        let initial_target = opened_target.expect("opened editor target");
        verify_geometry(&reply, initial_target, kb0, &shapes0, "open-frame-0");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin", "frame 0 must stay ZhCnPinyin scale={scale}");
            assert!(ed.keyboard.focus.exists(globe), "Globe must be visible on open frame scale={scale}");
        }

        // Frame 1 (unrouted pointer-only frame: input.is_none(), owned == false):
        // Layout must remain ZhCnPinyin with visible Globe and zero fallback.
        let (_, _, kb1, shapes1) = step_frame(&mut textures, &mut reply, false, false, vec![]);
        verify_geometry(&reply, initial_target, kb1, &shapes1, "unrouted-frame-1");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin", "unrouted frame must keep ZhCnPinyin scale={scale}");
            assert!(ed.keyboard.focus.exists(globe), "Globe must stay registered on unrouted frame scale={scale}");
            let globe_rect = ctx.read_response(globe).expect("visible Globe response").rect;
            assert!(globe_rect.is_positive() && bounds.contains_rect(globe_rect));
        }

        // Frame 2 (routed pointer-only frame with zero gamepad presses):
        // Entering owned == true must not jump layout or clear state.
        let (_, _, kb2, shapes2) = step_frame(&mut textures, &mut reply, false, true, vec![]);
        verify_geometry(&reply, initial_target, kb2, &shapes2, "routed-settle-frame-2");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin", "first owned frame must not jump layout scale={scale}");
            assert!(ed.keyboard.focus.exists(globe));
            assert!(!ed.keyboard.composing());
        }

        let mut tap_cap = |textures: &mut FrameTextures, reply: &mut Actions, cap_id: Id, label: &str| {
            let pos = ctx.read_response(cap_id)
                .unwrap_or_else(|| panic!("missing painted cap {label} at scale={scale}"))
                .rect
                .center();
            let down = vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            ];
            let up = vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
            ];
            let (_, _, kb_down, shapes_down) = step_frame(textures, reply, false, true, down);
            verify_geometry(reply, initial_target, kb_down, &shapes_down, label);
            let (_, _, kb_up, shapes_up) = step_frame(textures, reply, false, true, up);
            verify_geometry(reply, initial_target, kb_up, &shapes_up, label);
            let (_, _, kb_settle, shapes_settle) = step_frame(textures, reply, false, true, vec![]);
            verify_geometry(reply, initial_target, kb_settle, &shapes_settle, label);
        };

        // Pure pointer/touch Chinese Pinyin composition & candidate commit.
        for ch in "nihao".chars() {
            tap_cap(&mut textures, &mut reply, qwerty_key_id(ch), "pinyin-nihao");
        }
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin");
            assert!(ed.keyboard.composing() && ed.keyboard.qa_preedit_len() == 5);
            assert!(ed.keyboard.focus.exists(first_candidate), "first Pinyin candidate must be visible");
        }
        tap_cap(&mut textures, &mut reply, first_candidate, "commit-nihao");
        assert_eq!(reply.draft, format!("{seed}你好"), "scale={scale}");
        assert!(!reply.editor.as_ref().unwrap().keyboard.composing());

        for ch in "zhongwen".chars() {
            tap_cap(&mut textures, &mut reply, qwerty_key_id(ch), "pinyin-zhongwen");
        }
        {
            let ed = reply.editor.as_ref().unwrap();
            assert!(ed.keyboard.composing() && ed.keyboard.qa_preedit_len() == 8);
            assert!(ed.keyboard.focus.exists(first_candidate));
        }
        tap_cap(&mut textures, &mut reply, first_candidate, "commit-zhongwen");
        assert_eq!(reply.draft, format!("{seed}你好中文"), "scale={scale}");
        assert!(!reply.editor.as_ref().unwrap().keyboard.composing());

        // Pointer Globe switch: ZhCnPinyin -> EnUsQwerty, type English directly.
        tap_cap(&mut textures, &mut reply, globe, "globe-to-en");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "EnUsQwerty", "Globe must switch to EnUsQwerty scale={scale}");
            assert!(ed.keyboard.focus.exists(globe), "Globe must remain visible in EnUsQwerty scale={scale}");
            assert_eq!(ed.target, initial_target);
        }
        for ch in "ok".chars() {
            tap_cap(&mut textures, &mut reply, qwerty_key_id(ch), "en-ok");
        }
        assert_eq!(reply.draft, format!("{seed}你好中文ok"), "scale={scale}");
        assert!(!reply.editor.as_ref().unwrap().keyboard.composing());

        // Pointer Globe switch back: EnUsQwerty -> ZhCnPinyin, commit another Chinese word.
        tap_cap(&mut textures, &mut reply, globe, "globe-to-zh");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin", "Globe must switch back to ZhCnPinyin scale={scale}");
            assert!(ed.keyboard.focus.exists(globe));
            assert_eq!(ed.target, initial_target);
        }
        for ch in "youxi".chars() {
            tap_cap(&mut textures, &mut reply, qwerty_key_id(ch), "pinyin-youxi");
        }
        {
            let ed = reply.editor.as_ref().unwrap();
            assert!(ed.keyboard.composing() && ed.keyboard.qa_preedit_len() == 5);
            assert!(ed.keyboard.focus.exists(first_candidate));
        }
        tap_cap(&mut textures, &mut reply, first_candidate, "commit-youxi");
        {
            let ed = reply.editor.as_ref().unwrap();
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin");
            assert!(!ed.keyboard.composing());
            assert_eq!(ed.target, initial_target);
        }
        assert_eq!(reply.draft, format!("{seed}你好中文ok游戏"), "scale={scale}");
    }
}

#[cfg(test)]
#[test]
fn w53_home_thread_card_wraps_long_spaceless_url_and_generates_reading_stops() {
    use crate::test_textures::FrameTextures;
    use egui::{RawInput, ViewportId};

    let ctx = Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let mut textures = FrameTextures::default();
    let theme = ui::Theme::default();
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    let bounds = Rect::from_min_size(pos2(16.0, 16.0), vec2(320.0, 260.0));
    let card_width = 220.0_f32;
    let left = bounds.left() + 8.0;
    let top_y = bounds.top() + 8.0;
    let long_mixed = "https://example.invalid/aurora/home-thread/0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_unbroken_identifier/中文状态讨论串动作卡混排验证不溢出不裁切_mixed_zhCN_enUS_payload_9876543210_continue_wrapping_across_reading_stops_继续测试长无空格链接与中英混排自动换行";
    let mut now = 1.0_f64;

    for scale in [1.0_f32, 1.42, 1.5] {
        for home_stops in [true, false] {
            now += 0.1;
            let scope = Id::new(("w53-home-thread-card-wrap", scale.to_bits(), home_stops));
            let mut actions = Actions::default();
            actions.availability = (Some(true), Some(FriendThreadRating { upvoted: false, upvotes: 5 }));
            actions.draft = long_mixed.to_owned();
            let expected_tag = if home_stops { "home-thread-reading-stop" } else { "detail-thread-reading-stop" };
            let other_tag = if home_stops { "detail-thread-reading-stop" } else { "home-thread-reading-stop" };
            let stop0 = scope.with((expected_tag, actions.revision, 0u32, 0u32));
            let stop1 = scope.with((expected_tag, actions.revision, 0u32, 1u32));
            let other_stop0 = scope.with((other_tag, actions.revision, 0u32, 0u32));

            let mut bp = BigPicture::default();
            let mut input = RawInput {
                screen_rect: Some(view),
                time: Some(now),
                focused: true,
                ..Default::default()
            };
            let vp = input.viewports.entry(ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            vp.minimized = Some(false);

            let mut bottom = 0.0_f32;
            let mut choice = None;
            let mut has_stop0 = false;
            let mut has_stop1 = false;
            let mut has_other_stop0 = false;
            let mut out = ctx.run_ui(input, |ui| {
                bp.focus.begin(ui, None, false);
                let (next_y, picked) = draw_inner(
                    &actions, &mut bp, ui, scale, theme.text_dim, scope,
                    "SyntheticFriend", long_mixed,
                    left, card_width, top_y, bounds, true, home_stops,
                );
                bottom = next_y;
                choice = picked;
                has_stop0 = bp.focus.exists(stop0);
                has_stop1 = bp.focus.exists(stop1);
                has_other_stop0 = bp.focus.exists(other_stop0);
                bp.focus.end(&[stop0], stop0);
            });
            textures.finish(&mut out);

            let step = (bounds.height() * 0.45).max(24.0 * scale);
            assert!(choice.is_none(), "idle frame must not emit choice at scale={scale} home={home_stops}");
            assert!(bottom > top_y + step,
                "wrapped card bottom {bottom} must exceed reading step {step} at scale={scale} home={home_stops}");
            assert!(has_stop0 && has_stop1,
                "must register multiple {expected_tag} targets at scale={scale} home={home_stops} (stop0={has_stop0}, stop1={has_stop1})");
            assert!(!has_other_stop0, "must not register {other_tag} when home={home_stops}");

            let mut galleys = Vec::new();
            for clipped in &out.shapes {
                w53_collect_text_galleys(&clipped.shape, clipped.clip_rect, &mut galleys);
            }
            assert!(!galleys.is_empty(), "must paint text galleys at scale={scale} home={home_stops}");
            let mut saw_long_mixed = false;
            for (_, galley) in &galleys {
                assert!(
                    galley.size().x <= card_width + 0.01,
                    "galley width {} exceeded card width {} at scale={scale} home={home_stops} text={:?}",
                    galley.size().x, card_width, galley.job.text
                );
                if galley.job.text == long_mixed {
                    saw_long_mixed = true;
                    assert!(
                        galley.rows.len() >= 4,
                        "long spaceless mixed text must wrap across multiple rows at scale={scale} home={home_stops}, rows={}",
                        galley.rows.len()
                    );
                    assert!(
                        galley.size().y > step,
                        "wrapped text height {} must exceed reading stop step {} at scale={scale} home={home_stops}",
                        galley.size().y, step
                    );
                }
            }
            assert!(saw_long_mixed, "must observe painted long mixed draft galley at scale={scale} home={home_stops}");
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
                    "Synthetic confirmation · 确认 · длинный текст",24.0,80.0,250.0,clip,true,allowed);
                assert!(bottom>=80.0+48.0*scale);
                assert_eq!(accepted,expected); bp.focus.end(&[id],id);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}

#[cfg(test)]
#[test]
fn w53_thread_card_skips_unavailable_actions_before_cancel_without_replaying_input() {
    use crate::bigpicture::focus::Dir;
    use crate::test_textures::FrameTextures;
    use egui::{Event, Modifiers, PointerButton, RawInput, ViewportId};

    for (scale, home) in [(1.0_f32, true), (1.42, false), (1.5, true), (1.5, false)] {
        let ctx = Context::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut actions = Actions::default();
        actions.draft = "离线合成：long_unbroken_identifier_abcdefghijklmnop_abcdefg".repeat(3);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 760.0));
        let card = Rect::from_min_size(pos2(20.0, 0.0), vec2(220.0, 760.0));
        let scope = Id::new(("thread-card-action-availability", home));
        let anchor = scope.with("heading");
        let row = |tag| scope.with(("thread-action-card", tag));
        let mut now = 0.0;
        let mut frame = |actions: &Actions, active: bool, dir, fresh, events: Vec<Event>| {
            now += 0.05;
            let mut input = RawInput {
                screen_rect: Some(view), time: Some(now), focused: true, events, ..Default::default()
            };
            let vp = input.viewports.entry(ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            let mut observed = None;
            let mut output = ctx.run_ui(input, |ui| {
                bp.recording_fresh_a = fresh;
                bp.focus.begin(ui, dir, fresh);
                bp.focus.item(ui, anchor, Rect::from_min_size(pos2(20.0, 2.0), vec2(220.0, 44.0)),
                    view, Place::Page);
                let (_, choice) = draw_inner(&actions, &mut bp, ui, scale, Color32::GRAY, scope, "Fixture",
                    "Offline", 20.0, 220.0, 55.0, card, active, home);
                let registered = [bp.focus.exists(row("reply")), bp.focus.exists(row("prepare")),
                    bp.focus.exists(row("cancel"))];
                bp.focus.end(&[anchor], anchor);
                observed = Some((bp.focus.current, choice, registered));
            });
            textures.finish(&mut output);
            observed.unwrap()
        };

        assert_eq!(frame(&actions, true, None, false, vec![]).1, None);
        assert_eq!(frame(&actions, true, Some(Dir::Down), true, vec![]),
            (Some(row("cancel")), None, [false, false, true]));
        // Owner inactivity does not delete a still-available row from focus.
        assert_eq!(frame(&actions, false, None, true, vec![]),
            (Some(row("cancel")), None, [false, false, true]));
        assert_eq!(frame(&actions, true, None, true, vec![]).1, None);
        assert_eq!(frame(&actions, true, None, true, vec![]).1, Some(Choice::Cancel));

        // Use the exact painted Reply hit. Unavailability retires that
        // contact; reappearing before its up still cannot borrow the release.
        actions.availability.0 = Some(true);
        assert_eq!(frame(&actions, true, None, false, vec![]).2, [true, true, true]);
        let pointer = ctx.read_response(row("reply")).expect("visible reply").rect.center();
        assert_eq!(frame(&actions, true, None, false, vec![]).1, None);
        let touch = |pressed| Event::PointerButton { pos: pointer, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        assert_eq!(frame(&actions, true, None, false, vec![Event::PointerMoved(pointer), touch(true)]).1, None);
        actions.availability.0 = None;
        assert_eq!(frame(&actions, true, None, true, vec![]).1, None);
        actions.availability.0 = Some(true);
        assert_eq!(frame(&actions, true, None, false, vec![touch(false)]).1, None);
        assert_eq!(frame(&actions, true, None, false, vec![touch(true)]).1, None);
        assert_eq!(frame(&actions, true, None, false, vec![touch(false)]).1, Some(Choice::Edit));
    }
}

#[cfg(test)]
#[test]
fn m54o_card_placeholder_reflow_keeps_button_ink_and_retires_old_contact() {
    let ctx = Context::default();
    ui::install_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let view = Rect::from_min_size(pos2(0.0,0.0),vec2(680.0,720.0));
    let long = "Synthetic_guide_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".repeat(1);
    for scale in [1.0_f32,1.25,1.42,1.5] {
        for width in [92.0_f32,157.25,228.5] {
            let mut measured = Vec::new();
            let bounds=Rect::from_min_size(pos2(10.25,12.5), vec2(width+16.0,650.0));
            let mut gesture = super::DetailPrimaryGesture::default();
            let binding = Id::new(("synthetic-thread-card",scale.to_bits(),width.to_bits()));
            for body in ["Loading",long.as_str()] {
                let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(view),..Default::default()},|ui| {
                    let p=ui.painter().with_clip_rect(bounds);
                    let left=bounds.left()+8.0;
                    let top=bounds.top()+6.0;
                    let content=action_card_text(&p,scale,left,width,top,body);
                    let (button,caption)=action_card_button_layout(&p,scale,left,content.bottom()+8.0*scale,
                        width,"Synthetic long review action");
                    let (cancel,cancel_label)=action_card_button_layout(&p,scale,left,button.bottom()+8.0*scale,
                        width,"Cancel");
                    assert!(content.width()<=width+0.01);
                    assert!(button.top()>content.bottom() && cancel.top()>button.bottom());
                    for (row,ink) in [(button,caption),(cancel,cancel_label)] {
                        assert!(row.height()>=paint::MIN_HIT_TARGET_PX);
                        assert!(ink.size().x<=row.width()+0.01 && ink.size().y<=row.height());
                        let rect=Rect::from_center_size(row.center(),ink.size());
                        assert!(row.contains_rect(rect));
                        p.rect_filled(row,0.0,Color32::DARK_GRAY);
                        p.galley(rect.min,ink,Color32::WHITE);
                    }
                    let raw_hit=super::detail_secondary_hit_rect(button);
                    assert!(raw_hit.width()>=paint::MIN_HIT_TARGET_PX && raw_hit.height()>=paint::MIN_HIT_TARGET_PX);
                    // Source geometry can exceed the viewport on narrow text.
                    // Do not assert a contact for a clipped row: remeasure the
                    // exact box after a synthetic vertical reveal.
                    let reveal=(raw_hit.bottom()-bounds.bottom()+8.0*scale).max(0.0);
                    let visible_row=button.translate(vec2(0.0,-reveal));
                    let hit=super::detail_secondary_hit_rect(visible_row);
                    assert!(bounds.contains_rect(hit));
                    let key=super::detail_gesture_geometry(binding,hit,bounds);
                    measured.push((content,button,key));
                });
                textures.finish(&mut out);
            }
            let (placeholder,old_row,old_key)=measured[0];
            let (loaded,new_row,new_key)=measured[1];
            assert!(loaded.height()>placeholder.height() && new_row.top()>old_row.top());
            assert_ne!(old_key,new_key);
            // Exact shared gesture reducer: opening and hold may never carry a
            // release to a newly laid out action, even if its ID is unchanged.
            assert!(!gesture.observe_presented(0,Some(old_key),false,false,false,false,false,true,false));
            assert!(!gesture.observe_presented(1,Some(old_key),true,true,true,false,false,false,false));
            assert!(!gesture.observe_presented(2,Some(new_key),false,true,false,true,true,true,false));
            // After adopting new paint, a distinct fresh touch is accepted.
            assert!(!gesture.observe_presented(3,Some(new_key),true,true,true,false,false,false,false));
            assert!(gesture.observe_presented(4,Some(new_key),false,true,false,true,true,true,false));
            // A controller edge in a moved/revealing batch cannot activate.
            assert!(!gesture.observe_presented(5,Some(new_key),false,false,false,false,false,true,true));
            assert!(gesture.observe_presented(6,Some(new_key),false,false,false,false,false,true,false));
        }
    }
}

#[cfg(test)]
#[test]
fn m54o_reply_placeholder_clears_old_scroll_and_reopens_with_real_visible_ink() {
    let ctx=Context::default();
    ui::install_fonts(&ctx);
    let mut textures=crate::test_textures::FrameTextures::default();
    let view=Rect::from_min_size(pos2(0.0,0.0),vec2(320.0,280.0));
    let text="Synthetic_unbroken_ABCDEFGHIJKLM0123456789 中文\n".repeat(9);
    for scale in [1.0_f32,1.42,1.5] {
        let field=Rect::from_min_size(pos2(25.25,32.5),vec2(140.25,52.0*scale));
        let clip=field.shrink(0.25);
        let mut scroll=0.0;
        for (draft,end) in [(text.as_str(),text.chars().count()),("",0),("New",3)] {
            let mut observed=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(view),..Default::default()},|ui| {
                observed=paint_wrapped_reply(&ui.painter().with_clip_rect(clip),field,draft,
                    egui::FontId::proportional(18.0*scale),Color32::WHITE,Color32::GRAY,
                    Color32::BLUE,1.0,end,None,&mut scroll);
            });
            textures.finish(&mut out);
            let cursor=observed.expect("real caret ink intersects field");
            assert!(clip.contains_rect(cursor)&&cursor.is_positive());
            if draft==text.as_str() {assert!(scroll>0.0);}
            else {assert_eq!(scroll,0.0,"placeholder or short new content cannot retain old offset");}
        }
    }
}

#[cfg(test)]
#[test]
fn m57m_reassigned_reply_retires_only_old_context_and_private_events() {
    use egui::{Event, ImeEvent, Key, Modifiers, RawInput};
    let ctx = Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
    let old_scope = Id::unique(("reply-activity", 1));
    let new_scope = Id::unique(("reply-activity", 2));
    let old_target = old_scope.with(("thread-local-reply", 7_u64));
    let new_target = new_scope.with(("thread-local-reply", 8_u64));
    let mut textures = crate::test_textures::FrameTextures::default();
    for (idx, scope) in [old_scope, new_scope, new_scope].into_iter().enumerate() {
        let events = vec![Event::Text("synthetic".into()), Event::Ime(ImeEvent::Commit("old".into())),
            Event::Paste("local".into()), Event::Key { key: Key::Backspace, physical_key: Some(Key::Backspace),
                pressed: true, repeat: false, modifiers: Modifiers::NONE }];
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), focused: true, events,
            ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            if idx == 0 {
                ctx.data_mut(|d| {
                    d.insert_temp(context_witness(old_target), true);
                    d.insert_temp(context_witness(new_target), true);
                });
            }
            ctx.output_mut(|o| o.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal, rect: screen,
                cursor_rect: Rect::from_min_size(screen.min, vec2(2.0, 20.0)),
                should_interrupt_composition: false,
            }));
            assert_eq!(reject_reassigned_reply(ctx, old_scope, scope, old_target), idx != 0);
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(context_witness(new_target))), Some(true));
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(context_witness(old_target))),
                (idx == 0).then_some(true));
            assert_eq!(ctx.input(|i| i.events.iter().any(|e| matches!(e,
                Event::Text(_) | Event::Ime(_) | Event::Paste(_) | Event::Key { key: Key::Backspace, .. }))), idx == 0);
            assert_eq!(ctx.output(|o| o.ime.is_some()), idx == 0);
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
#[test]
fn m57m_reassigned_reply_full_card_never_moves_focus_or_transfers_draft() {
    use crate::bigpicture::{osk_prefs::{OskPositionMode, OskPreferences}, steam_skin_switch::ActiveSkin};
    use egui::{Event, ImeEvent, RawInput};
    for (scale, preference) in [(1.0, OskPositionMode::AutoAvoidFocus), (1.5, OskPositionMode::DockBottom)] {
        for detail in [false, true] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let theme = ui::Theme::default();
            let bounds = Rect::from_min_size(pos2(0.0,0.0),vec2(1120.0,800.0));
            let old_scope = Id::unique(("m57m-reply", 1));
            let new_scope = Id::unique(("m57m-reply", 2));
            let reading = new_scope.with("heading");
            let mut reply = Actions::default();
            reply.draft = "synthetic old draft".into();
            reply.availability.0 = Some(true);
            for step in 0..4 {
                let scope = if step < 2 { old_scope } else { new_scope };
                let events = if step == 2 { vec![Event::Ime(ImeEvent::Commit("old".into())), Event::Text("late".into())] } else { vec![] };
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
                    time: Some(1.0 + step as f64), events, ..Default::default() }, |ui| {
                    if step == 0 {
                        reply.open_editor(&ctx, old_scope);
                        reply.editor.as_mut().unwrap().keyboard.apply_preferences(OskPreferences { position: preference, ..Default::default() });
                    }
                    if step == 2 {
                        bp.focus.current = Some(reading);
                    }
                    let mut presses = if step == 2 { vec![(Press::Rt, false)] } else { vec![] };
                    reply.route_editor(&ctx, &mut presses);
                    reply.draw_reply_frame(&mut bp, ui, bounds, scale, &theme, 1.0+step as f64, scope, detail, false);
                    assert!(reply.offer.is_none() && reply.pending.is_none() && !reply.sending);
                    if step < 2 { assert_eq!(reply.draft, "synthetic old draft"); }
                    else {
                        assert!(reply.editor.is_none() && reply.draft.is_empty() && reply.cursor.is_none());
                        assert_eq!(bp.focus.current, Some(reading));
                        assert_eq!(reply.availability, (None, None));
                        assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Ime(_)))));
                    }
                });
                textures.finish(&mut out);
            }
        }
    }
}
