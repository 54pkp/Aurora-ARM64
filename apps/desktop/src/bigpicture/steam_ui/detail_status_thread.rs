//! Native Details' independent scoped status thread visit. Reuses the
//! paint-only Home reader; no Home Post, global draft or inferred write grant.
use super::{DetailActivityTarget, DetailNavIntent, DetailNavScope, DetailNavTarget,
    DetailTab, GameDetailModel, FriendOverflowBack, detail_language, detail_visible_activity,
    detail_secondary_controller, detail_secondary_hit_rect, observe_detail_gesture};
use crate::{app::SteamApp, bigpicture::{BigPicture, Frame, Page, focus::{Place, Scroller}}};
use client::{DetailFriendThreadVisit, HomeFriendThreadAccess, HomeFriendThreadPending, HomeFriendThreadReply, HomeFriendThreadVisit};
use client::feed::{FriendThreadComment, FriendThreadCursor, FriendThreadReadError};
use egui::{Color32, Context, Id, Rect, Ui, pos2, vec2};
use model::detail_social::AppUserNewsEvent;
use std::{collections::{HashMap, HashSet}, sync::{Arc, Mutex}, time::Duration};
use i18n::t;
use ui::widgets as w;

// The existing Home module is native ARM-only. Reuse the exact same local
// paint source in other desktop/test builds, not a second painter implementation.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::super::home::status_thread as painter;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[path = "home_status_thread.rs"]
mod painter;
use painter::{Action, Stage};
use super::thread_action_card::{self as card, Actions, Choice};
use client::{FriendThreadActionReply};
use client::feed::{FriendThreadActionEffect, FriendThreadIntent, FriendThreadRating};
use crate::bigpicture::input::Press;

const MAX_COMMENTS: usize = 240;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    nav: DetailNavScope,
    target: DetailActivityTarget,
    login: u64,
    snapshot: u64,
    opened: u64,
}

impl Origin {
    fn source(self, state: &client::State) -> Option<&AppUserNewsEvent> {
        if state.steam_id != self.nav.owner || state.launch_epoch != self.nav.epoch
            || self.nav.language != detail_language()
        { return None; }
        detail_visible_activity(state, self.nav.app)
            .find_map(|(identity, _, event)| (identity == self.target).then_some(event))
    }

    fn owner_current(self, app: &SteamApp) -> bool {
        !app.demo && !app.exiting && app.state.online()
            && app.qam_identity_epochs().0 == self.login
            && app.state.launch_epoch == self.nav.epoch
            && crate::offline_ui::session_owner(&app.state) == Some(self.nav.owner)
    }

    fn same_page(self, bp: &BigPicture, app: &SteamApp) -> bool {
        self.owner_current(app) && bp.page() == Page::Game(self.nav.app)
            && bp.page_focus_epoch == self.nav.visit && bp.page_since.to_bits() == self.nav.arrived
            && bp.steam_detail_tab == DetailTab::Activity
            && self.nav.language == detail_language()
    }

    fn focus(self) -> Id { self.nav.focus_id(DetailNavTarget::Comments(self.target)) }
    fn screen(self) -> Id { Id::new(("native-detail-status-reader", self.nav, self.target, self.snapshot, self.opened)) }
}

struct Reader {
    origin: Origin,
    visit: DetailFriendThreadVisit,
    parent_scroll: Scroller,
    // The saved parent coordinates belong to the opening frame, not the
    // most recent scale of the independently drawn reader/editor.
    parent_scale: f32,
    parent_gap: Option<f32>,
    parent_key: String,
    scale: f32,
    last_focus: Option<Id>,
    first_draw: bool,
    resume_pending: bool,
    editor_scroll: Option<(Scroller, f32)>,
    reading_anchor: Option<ReadingAnchor>,
    reading_reload: bool,
    stage: Stage,
    rows: Vec<FriendThreadComment>,
    cursor: Option<FriendThreadCursor>,
    pending: Option<HomeFriendThreadPending>,
    access: Option<HomeFriendThreadAccess>,
    revision: u64,
    actions: Actions,
    intent: Option<ActionIntent>,
    suspended: Option<SuspendedReply>,
    #[cfg(test)]
    test_access: Option<bool>,
    #[cfg(test)]
    test_transient: (bool, bool),
}

/// An inert reading coordinate from this exact Reader, not a reply/gesture
/// token. Keep the first visible comment by receipt ID, not by array index.
#[derive(Clone, Copy)]
struct ReadingAnchor {
    comment: u64,
    offset: f32,
    clip_in_view: f32,
    gap: f32,
    scale: f32,
    frame: u64,
}

impl ReadingAnchor {
    fn observe(comment: u64, row: Rect, clip: Rect, top: f32, view_top: f32, scale: f32, frame: u64) -> Option<Self> {
        if comment == 0 || !row.is_positive() || !row.is_finite()
            || !clip.is_positive() || !clip.is_finite() || !scale.is_finite() || scale <= 0.0
        {
            return None;
        }
        let offset = row.top() - top;
        let clip_in_view = clip.top() - view_top;
        let gap = (row.top() - clip.top()) / scale;
        (offset.is_finite() && clip_in_view.is_finite() && gap.is_finite()).then_some(Self {
            comment, offset, clip_in_view, gap, scale, frame,
        })
    }

    fn reflow(self, next: Self, row: Rect, clip: Rect, editor_return: bool) -> Option<f32> {
        if self.comment != next.comment
            || (!editor_return && next.frame.checked_sub(self.frame) != Some(1))
        {
            return None;
        }
        // Scroll-only changes affect gap, but must not pull the new reading
        // position back to an old one. Compare content-space geometry instead.
        if !editor_return && self.scale == next.scale
            && (next.offset - self.offset).abs() < 0.5
            && (next.clip_in_view - self.clip_in_view).abs() < 0.5
        {
            return None;
        }
        let desired = (self.gap * next.scale)
            .clamp(-(row.height() - 1.0).max(0.0), (clip.height() - 1.0).max(0.0));
        let delta = row.top() - clip.top() - desired;
        (delta.is_finite() && delta.abs() >= 0.5).then_some(delta)
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_reading_anchor(
    anchor: &mut Option<ReadingAnchor>, geometry: &painter::CommentGeometry<'_>,
    scroll: &mut Scroller, top: f32, view_top: f32, scale: f32, frame: u64,
    manual: bool, scoped_return: bool,
) -> (f32, bool) {
    let clip = geometry.bounds;
    let sampled = |id, rect, shifted_top| ReadingAnchor::observe(
        id, rect, clip, shifted_top, view_top, scale, frame);
    let mut actual_shift = 0.0;
    if !manual && scroll.pos.is_finite() && let Some(old) = *anchor
        && let Some(mut matches) = geometry.rows().map(|r| r.filter(|(id, _)| *id == old.comment))
        && let Some((id, row)) = matches.next()
        && matches.next().is_none()
        && let Some(next) = sampled(id, row, top)
        && let Some(delta) = old.reflow(next, row, clip, scoped_return)
    {
        let target = (scroll.pos + delta).max(0.0);
        if target.is_finite() && target != scroll.pos {
            actual_shift = scroll.pos - target;
            scroll.pos = target;
            scroll.target = target;
        }
    }
    // Read-only geometry, never a hidden response or a reply target.
    let moved = vec2(0.0, actual_shift);
    *anchor = geometry.rows().and_then(|mut rows| rows.find_map(|(id, rect)| {
        let row = rect.translate(moved);
        (row.intersect(clip).is_positive()).then(|| sampled(id, row, top + actual_shift)).flatten()
    }));
    // The prefix was already painted. When any part remains visible
    // on either side, repaint the entire frame using the corrected
    // scroll instead of shifting only the comment/footer subtree.
    let shift = if geometry.content_top().max(geometry.content_top() + actual_shift) <= clip.top() {
        actual_shift
    } else {
        0.0
    };
    (shift, actual_shift != 0.0)
}

// An exact reader whose access witness was retired or pre-flight failed may
// retain only local, never-submitted text until its next explicit read.
struct SuspendedReply {
    text: String,
    cursor: Option<crate::bigpicture::osk::ActivityCursor>,
    scroll: (Scroller, f32),
}

// Read-only refresh is not a second publish attempt. Keep its outcome
// distinct from a failed/changed listing, until another action or retirement
// of this exact reader. Do not retain review/editor feedback as a receipt.
fn publish_feedback(feedback: Option<&'static str>) -> Option<&'static str> {
    feedback.filter(|message| matches!(*message, "Reply posted" | "Rating confirmed"
        | "Action unconfirmed. Reload before trying again."))
}

fn may_suspend_draft(actions: &Actions) -> bool {
    !actions.sending && actions.pending.is_none() && actions.offer.is_none()
        && card::valid_reply(&actions.draft)
}

fn may_restore_suspended_reply(can_post: Option<bool>, verified_read: bool, reading: bool) -> bool {
    can_post == Some(true) && verified_read && !reading
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionIntent { Reply, Rating(bool) }
impl ActionIntent {
    fn matches(self, intent: &FriendThreadIntent, draft: &str) -> bool {
        match (self, intent) {
            (Self::Reply, FriendThreadIntent::Reply(text)) => card::valid_reply(draft) && text.as_str() == draft,
            (Self::Rating(wanted), FriendThreadIntent::SetUpvoted(actual)) => wanted == *actual,
            _ => false,
        }
    }
    fn accepts_review(self, sending: bool, live: bool, intent: &FriendThreadIntent, draft: &str) -> bool {
        !sending && live && self.matches(intent, draft)
    }
    fn accepts(self, sending: bool, effect: FriendThreadActionEffect) -> bool {
        if !sending { return false; }
        match (self, effect) {
            (Self::Reply, FriendThreadActionEffect::ReplyPosted { comment_id, .. }) => comment_id != 0,
            (Self::Rating(wanted), FriendThreadActionEffect::RatingChanged { upvoted, .. }) => wanted == upvoted,
            _ => false,
        }
    }
}

// Small, in-memory, visit-local cache. Store only committed local text,
// scalar selection and numeric scroll positions, never a grant or gesture.
#[derive(Clone)]
struct ParkedReply {
    origin: Origin, family: u64, text: String, cursor: Option<crate::bigpicture::osk::ActivityCursor>,
    pos: f32, target: f32, scale: f32,
}

impl Origin {
    fn same_thread(self, other: Self) -> bool {
        self.nav == other.nav && self.target == other.target
            && self.login == other.login && self.snapshot == other.snapshot
    }
}
fn parked_key(ctx: &Context) -> Id { Id::unique(("detail-local-reply-bookmarks",ctx.viewport_id())) }
fn take_parked(ctx: &Context, origin: Origin, family: Option<u64>) -> Option<ParkedReply> {
    let key=parked_key(ctx);
    ctx.data_mut(|d| {
        let list=d.get_temp_mut_or_default::<Vec<ParkedReply>>(key);
        let i=list.iter().position(|p| p.origin.same_thread(origin))?;
        let candidate=list.remove(i);
        (family==Some(candidate.family)).then_some(candidate)
    })
}
fn put_parked(ctx: &Context, parked: ParkedReply) {
    let key=parked_key(ctx);
    ctx.data_mut(|d| {
        let list=d.get_temp_mut_or_default::<Vec<ParkedReply>>(key);
        list.retain(|p| !p.origin.same_thread(parked.origin));
        if list.len() >= 8 { list.remove(0); }
        list.push(parked);
    });
}
type Stored = Arc<Mutex<Reader>>;
fn key(ctx: &Context) -> Id { Id::unique(("detail-friend-thread-visit", ctx.viewport_id())) }
fn back_key(ctx: &Context) -> Id { Id::unique(("detail-friend-thread-back-fence", ctx.viewport_id())) }
// Only a current accepted opener supplies a measured bookmark. It never
// stores a response, input edge, or capability and is local to this viewport.
#[derive(Clone, Copy)]
struct OpenGap { intent: DetailNavIntent, snapshot: u64, frame: u64, gap: f32 }
#[derive(Clone, Copy)]
struct ReturnGap { origin: Origin, frame: u64, gap: f32 }

fn gap_key(ctx: &Context, returning: bool) -> Id {
    Id::unique(("detail-friend-thread-opener-gap", ctx.viewport_id(), returning))
}

fn measured_gap(rect: Rect, clip: Rect, scale: f32) -> Option<f32> {
    let valid = |rect: Rect| rect.is_positive()
        && [rect.left(), rect.top(), rect.right(), rect.bottom()].into_iter().all(f32::is_finite);
    (valid(rect) && valid(clip) && scale.is_finite() && scale > 0.0)
        .then(|| (rect.top() - clip.top()) / scale).filter(|gap| gap.is_finite())
}

fn correct_return_gap(bp: &mut BigPicture, ui: &Ui, intent: DetailNavIntent, snapshot: u64,
    rect: Rect, clip: Rect, scale: f32, interactive: bool) -> bool
{
    let ctx = ui.ctx();
    if !real_pass(ctx) { return false; }
    let key = gap_key(ctx, true);
    let Some(anchor) = ctx.data(|d| d.get_temp::<ReturnGap>(key)) else { return false; };
    if anchor.origin.nav != intent.scope || intent.target != DetailNavTarget::Comments(anchor.origin.target) {
        return false;
    }
    // Matching the row consumes the one-shot bookmark, even if the live
    // snapshot changed or this pass cannot safely correct its geometry.
    ctx.data_mut(|d| d.remove::<ReturnGap>(key));
    if !interactive || anchor.origin.snapshot != snapshot
        || bp.focus.current != Some(anchor.origin.focus())
    { return false; }
    let Some(gap) = measured_gap(rect, clip, scale) else { return false; };
    let desired = (anchor.gap * scale).clamp(0.0, (clip.height() - rect.height()).max(0.0));
    let scroll = bp.scroller("page");
    let pos = scroll.pos + (gap * scale - desired);
    if !pos.is_finite() { return false; }
    // The root clamps against the real content extent after painting. The
    // next frame uses these corrected coordinates; this frame must not also
    // reveal or activate the old geometry.
    scroll.pos = pos.max(0.0);
    scroll.target = scroll.pos;
    bp.focus.moved = false;
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.recording_fresh_a = false;
    ctx.request_repaint();
    true
}

fn saved(ctx: &Context) -> Option<Stored> {
    let key = key(ctx);
    ctx.data(|d| d.get_temp::<Stored>(key))
}
fn real_pass(ctx: &Context) -> bool { ctx.current_pass_index() == 0 && !ctx.will_discard() }
fn active_surface_without_focus(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game() && !f.app.demo && !f.app.exiting
        && f.app.state.playing.is_none() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.launch_modal_owns_input() && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && bp.game_gear_menu.is_none() && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.osk_open() && ui.is_visible() && ui.is_enabled() && ui.opacity() >= 0.99
}
fn active_surface(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    active_surface_without_focus(bp, ui, f) && crate::bigpicture::handoff::focused(ui.ctx())
}

fn current_source(reader: &Reader, app: &SteamApp) -> bool {
    reader.origin.source(&app.state).is_some_and(|post|
        client::DetailFriendThreadVisit::source_revision(&app.state, post, reader.origin.nav.language)
            == Some(reader.origin.snapshot)
            && reader.visit.is_current(&app.state, post, reader.origin.nav.language))
}

/// One independently measured real Comments target; the original profile row
/// and long read-only stops remain unchanged and separately navigable.
pub(super) fn opener(bp: &mut BigPicture, ui: &Ui, intent: DetailNavIntent, snapshot: u64,
    area: Rect, clip: Rect, s: f32, interactive: bool) -> (f32, bool)
{
    let mut job = egui::text::LayoutJob::simple(t!("Comments").to_owned(), w::font(15.0 * s),
        Color32::PLACEHOLDER, (area.width() - 24.0 * s).max(1.0));
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let height = (44.0 * s).max(crate::bigpicture::paint::MIN_HIT_TARGET_PX).max(galley.size().y + 16.0 * s);
    let rect = Rect::from_min_size(area.min, vec2(area.width(), height));
    let id = intent.scope.focus_id(intent.target);
    let viewport = clip.intersect(ui.clip_rect());
    let correcting = correct_return_gap(bp, ui, intent, snapshot, rect, viewport, s, interactive);
    let visible = interactive && !correcting && detail_secondary_hit_rect(rect).is_positive()
        && viewport.contains_rect(detail_secondary_hit_rect(rect));
    let controller = detail_secondary_controller(bp, id);
    let hit = bp.focus.item(ui, id, rect, if visible { clip } else { Rect::NOTHING }, Place::Page);
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, interactive, t!("Comments")));
    }
    let accepted = observe_detail_gesture(ui, ("detail-comments", id), Some(Id::new((intent.scope, intent.target, snapshot))),
        rect, clip, &hit, visible, controller);
    if accepted && real_pass(ui.ctx()) && let Some(gap) = measured_gap(rect, viewport, s) {
        let ctx = ui.ctx();
        let key = gap_key(ctx, false);
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(key, OpenGap { intent, snapshot, frame, gap }));
    }
    if rect.intersects(clip) {
        let p = ui.painter().with_clip_rect(clip.intersect(rect));
        let ink = super::paint_detail_activity_event_surface(&p, rect, hit.focused, hit.glow);
        p.galley(pos2(rect.left() + 12.0 * s, rect.center().y - galley.size().y * 0.5), galley, ink);
    }
    (height, accepted)
}

/// A known real status source with unavailable/unknown comment authority
/// remains a profile item; this caption has no hit, focus or dispatch.
pub(super) fn unavailable(ui: &Ui, area: Rect, clip: Rect, s: f32) -> f32 {
    let text = format!("{}: {}", t!("Comments"), t!("Unavailable"));
    let p = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let bounds = crate::bigpicture::paint::wrapped(&p, area.min + vec2(12.0 * s, 0.0),
        &text, w::font(13.0 * s), Color32::from_white_alpha(180), (area.width() - 24.0 * s).max(1.0), usize::MAX);
    bounds.height() + 10.0 * s
}

pub(super) fn open(bp: &mut BigPicture, ui: &Ui, f: &Frame, nav: DetailNavScope,
    target: DetailActivityTarget, snapshot: u64)
{
    let ctx = ui.ctx();
    if !real_pass(ctx) || !active_surface(bp, ui, f) || saved(ctx).is_some()
        || nav.tab != DetailTab::Activity || snapshot == 0
        || f.app.qam_identity_epochs().0 == 0 || f.lb || f.rb || f.start
    { return; }
    let origin = Origin { nav, target, login: f.app.qam_identity_epochs().0, snapshot,
        opened: ctx.cumulative_frame_nr() };
    if !origin.same_page(bp, f.app) || bp.focus.current != Some(origin.focus()) { return; }
    let Some(post) = origin.source(&f.app.state) else { return; };
    if DetailFriendThreadVisit::source_revision(&f.app.state, post, nav.language) != Some(snapshot) {
        return;
    }
    let Some(visit) = DetailFriendThreadVisit::open(&f.app.state, post, nav.language) else { return; };
    // Explicitly opening another source retires the previous local draft,
    // even within an unchanged Activity parent. Never copy it to this source.
    let park=parked_key(ctx);
    ctx.data_mut(|d|d.get_temp_mut_or_default::<Vec<ParkedReply>>(park)
        .retain(|p|p.origin.same_thread(origin)));
    let gap_slot = gap_key(ctx, false);
    let parent_gap = ctx.data(|d| d.get_temp::<OpenGap>(gap_slot)).filter(|mark|
        mark.frame == origin.opened && mark.snapshot == snapshot
            && mark.intent.scope == nav && mark.intent.target == DetailNavTarget::Comments(target))
        .map(|mark| mark.gap);
    ctx.data_mut(|d| d.remove::<OpenGap>(gap_slot));
    let parent_scroll = *bp.scroller("page");
    let parent_key = bp.page_state_key();
    *bp.scroller("page") = Scroller::default();
    bp.focus.take_press();
    bp.focus.current = Some(origin.screen().with("heading"));
    bp.focus.by_pointer = false;
    let key = key(ctx);
    ctx.data_mut(|d| d.insert_temp(key, Arc::new(Mutex::new(Reader {
        origin, visit, parent_scroll, parent_scale: f.s, parent_gap, parent_key,
        scale: f.s, last_focus: None, first_draw: true,
        resume_pending: true, editor_scroll: None, reading_anchor: None, reading_reload: false,
        stage: Stage::Initial, rows: Vec::new(), cursor: None, pending: None,
        access: None, revision: 0, actions: Actions::default(), intent: None, suspended: None,
        #[cfg(test)]
        test_access: None,
        #[cfg(test)]
        test_transient: (false, false),
    }))));
    ctx.request_repaint();
}

fn restored_scroll(mut original: Scroller, original_scale: f32, scale: Option<f32>) -> Scroller {
    let factor = scale.filter(|new| new.is_finite() && *new > 0.0)
        .filter(|_| original_scale.is_finite() && original_scale > 0.0)
        .map_or(1.0, |new| new / original_scale);
    original.pos *= factor;
    original.target *= factor;
    original
}

// Authorization to return to the saved feed is distinct from authorization
// to focus a particular comment thread. A changed or vanished source keeps
// only inert view coordinates for this exact visit, never its gestures.
fn parent_view(parent: Option<(Scroller, f32)>, scale: Option<f32>, opener: Option<Id>, tab: Id) -> (Scroller, Id) {
    let Some((scroll, original_scale)) = parent else { return (Scroller::default(), tab); };
    let saved = restored_scroll(scroll, original_scale, scale);
    if let Some(id) = opener { return (saved, id); }
    let mut position = Scroller::default();
    position.pos = saved.pos;
    position.target = saved.target;
    (position, tab)
}

// Navigation writes the retiring reader's focus into the hidden parent's memory.
// Only replace that exact entry. A missing or revised source may restore inert
// coordinates and the Activity tab, not the no-longer-present Comments opener.
fn repair_inactive_parent(
    memory: &mut HashMap<String, Id>, scroll: &mut HashMap<String, Scroller>,
    key: &str, last_focus: Option<Id>, parent: (Scroller, f32), opener: Option<Id>, tab: Id,
) {
    let Some(last_focus) = last_focus else { return; };
    let Some(remembered) = memory.get_mut(key).filter(|id| **id == last_focus) else { return; };
    let (position, focus) = parent_view(Some(parent), None, opener, tab);
    *remembered = focus;
    scroll.insert(format!("{key}/page"), position);
}

fn can_append(rows: &[FriendThreadComment], next: &[FriendThreadComment]) -> bool {
    let mut seen: HashSet<_> = rows.iter().map(|row| row.id).collect();
    rows.len() == seen.len() && next.iter().all(|row| row.id != 0 && seen.insert(row.id))
}

impl Reader {
    fn access_current(&self) -> bool {
        #[cfg(test)]
        if let Some(access) = self.test_access {
            return access;
        }
        self.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
    }

    fn has_offer(&self) -> bool {
        #[cfg(test)]
        if self.test_transient.0 {
            return true;
        }
        self.actions.offer.is_some()
    }

    fn has_pending(&self) -> bool {
        #[cfg(test)]
        if self.test_transient.1 {
            return true;
        }
        self.actions.pending.is_some()
    }

    fn cancel_action(&mut self, scroll: Option<(Scroller, f32)>) -> Id {
        let screen = self.origin.screen();
        if self.actions.sending {
            self.finish_unconfirmed_publish(scroll);
            self.revision = self.revision.saturating_add(1);
            return screen.with("heading");
        }
        self.visit.cancel_actions();
        self.intent = None;
        if self.has_offer() || self.has_pending() {
            self.actions.cancel_transient(None);
            #[cfg(test)]
            { self.test_transient = (false, false); }
        } else {
            self.actions.cancel();
            self.suspended = None;
        }
        self.actions.focus(screen)
    }

    fn fail(&mut self, stage: Stage) {
        self.visit.cancel_actions();
        let previous_publish = publish_feedback(self.actions.feedback);
        self.actions.cancel();
        // cancel() reports uncertainty on the first interrupted send. A
        // second failed read must neither erase that result nor convert a
        // confirmed post into a failed publish. A retired source cannot
        // donate any outcome to the next reader.
        self.actions.feedback = if stage == Stage::Unavailable { None }
            else { self.actions.feedback.or(previous_publish) };
        #[cfg(test)]
        { self.test_transient = (false, false); self.test_access = None; }
        self.actions.availability=(None,None);
        self.intent=None;
        if stage == Stage::Unavailable {
            self.suspended = None;
        }
        self.rows.clear(); self.cursor = None; self.pending = None; self.access = None;
        self.reading_anchor = None;
        self.reading_reload = false;
        self.stage = stage;
    }

    fn can_suspend_local_reply(&self) -> bool {
        // Only Rating has proved that its outstanding receipt does not
        // represent the text in this editor. An uncertain Reply never does.
        (matches!(self.intent, Some(ActionIntent::Rating(_))) && card::valid_reply(&self.actions.draft))
            || may_suspend_draft(&self.actions)
    }

    fn suspend_for_readback(&mut self, fallback_scroll: (Scroller, f32)) {
        let suspended = self.can_suspend_local_reply().then(|| SuspendedReply {
            text: std::mem::take(&mut self.actions.draft),
            cursor: self.actions.cursor.take(),
            scroll: self.editor_scroll.unwrap_or(fallback_scroll),
        }).or_else(|| self.suspended.take());
        self.fail(Stage::Unknown);
        self.suspended = suspended;
    }

    fn finish_unconfirmed_publish(&mut self, scroll: Option<(Scroller, f32)>) {
        if let Some(scroll) = scroll && matches!(self.intent, Some(ActionIntent::Rating(_))) {
            self.suspend_for_readback(scroll);
        } else {
            self.suspended = None;
            self.fail(Stage::Unknown);
        }
        self.actions.feedback = Some("Action unconfirmed. Reload before trying again.");
    }

    fn accept_confirmed_action(&mut self, sending: bool, effect: FriendThreadActionEffect) -> bool {
        if !self.intent.is_some_and(|kind| kind.accepts(sending, effect)) { return false; }
        self.intent = None;
        match effect {
            FriendThreadActionEffect::ReplyPosted { .. } => {
                self.actions.draft.clear();
                self.actions.cursor = None;
                self.suspended = None;
                self.actions.feedback = Some("Reply posted");
            }
            FriendThreadActionEffect::RatingChanged { upvoted, upvotes } => {
                self.actions.availability.1 = Some(FriendThreadRating { upvoted, upvotes });
                self.actions.feedback = Some("Rating confirmed");
            }
        }
        true
    }

    fn lose_visibility(&mut self, stage: Stage, scroll: Scroller) {
        if stage == Stage::Unknown && self.can_suspend_local_reply() {
            self.suspend_for_readback((scroll, self.scale));
        } else {
            self.fail(stage);
        }
    }

    fn begin(&mut self, f: &Frame, ctx: &Context, older: bool) {
        if self.pending.is_some() || self.actions.busy() || !current_source(self, f.app) { return; }
        let cursor = if older {
            let Some(cursor) = self.cursor.clone() else { return; };
            Some(cursor)
        } else { None };
        self.visit.cancel_actions();
        self.actions.advance();
        self.intent = None;
        let wake = ctx.clone();
        self.pending = f.app.client.try_read_detail_friend_thread(&self.visit, cursor, move || wake.request_repaint());
        if self.pending.is_some() {
            self.stage = if older { Stage::LoadingOlder } else { Stage::LoadingFirst };
        } else { self.fail(Stage::Unknown); }
        ctx.request_repaint();
    }

    fn poll(&mut self) {
        let Some(reply) = self.pending.as_mut().and_then(HomeFriendThreadPending::poll) else { return; };
        let Some(ticket) = self.pending.take() else { return; };
        let older = self.stage == Stage::LoadingOlder;
        self.revision = self.revision.saturating_add(1);
        match reply {
            HomeFriendThreadReply::Receipt(receipt, access) if access.is_current() => {
                match receipt.into_current(Some((self.visit.target(), ticket.attempt()))) {
                    Some(Ok(page)) if (!page.confirmed_empty || (!older && page.comments.is_empty() && page.next.is_none()))
                        && can_append(&self.rows, &page.comments) => {
                        self.access = Some(access);
                        let next_actions=page.action_state();
                        if self.actions.availability!=next_actions {
                            self.visit.cancel_actions();
                            self.intent=None;
                            if self.actions.busy() || (next_actions.0 != Some(true) && !self.actions.draft.is_empty()) {
                                if !self.actions.sending && next_actions.0 == Some(true) {
                                    self.actions.cancel_transient(None);
                                } else {
                                    self.actions.cancel();
                                }
                            }
                            self.actions.availability=next_actions;
                            self.actions.advance();
                        }
                        let filtered = page.comments.is_empty() && !page.confirmed_empty;
                        let remaining = MAX_COMMENTS.saturating_sub(self.rows.len());
                        let limit = page.comments.len() > remaining || (page.comments.len() == remaining && page.next.is_some());
                        self.rows.extend(page.comments.into_iter().take(remaining));
                        self.cursor = if limit { None } else { page.next };
                        self.stage = if page.confirmed_empty { Stage::Empty } else if limit { Stage::Limit }
                            else if filtered { Stage::Filtered } else { Stage::Ready };
                    }
                    Some(Ok(_)) | Some(Err(FriendThreadReadError::PageChanged)) => self.fail(Stage::Changed),
                    Some(Err(FriendThreadReadError::Unavailable)) => self.fail(Stage::Unavailable),
                    Some(Err(FriendThreadReadError::OlderPageTimeout))
                        if self.stage.retains_on_older_timeout(self.cursor.is_some(),
                            self.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current))
                            && !self.actions.busy() =>
                    {
                        // Keep the exact verified projection and cursor. This
                        // receipt cannot reauthorize any reply or reaction.
                        self.access = Some(access);
                        self.stage = Stage::OlderTimeout;
                    }
                    Some(Err(FriendThreadReadError::Unverified | FriendThreadReadError::OlderPageTimeout)) =>
                        self.fail(Stage::Error),
                    None | Some(Err(FriendThreadReadError::Retired)) => self.fail(Stage::Unknown),
                }
            }
            _ => self.fail(Stage::Unknown),
        }
    }

    fn action_poll(&mut self, bp:&mut BigPicture, f:&Frame, ctx:&Context) {
        let screen = self.origin.screen();
        if self.actions.offer.as_ref().is_some_and(|offer| !offer.is_live()) {
            self.visit.cancel_actions();
            self.intent=None;
            self.actions.cancel_transient(Some("Review expired. Check the thread again."));
            bp.focus.current=Some(self.actions.focus(screen));
            bp.focus.by_pointer=false;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
            ctx.request_repaint();
            return;
        }
        let Some(post)=self.origin.source(&f.app.state) else {return;};
        let Some(pending)=self.actions.pending.as_mut() else {return;};
        let reply=pending.poll_detail(&self.visit,&f.app.state,post,self.origin.nav.language);
        if reply.is_none() && !pending.is_finished() { return; }
        self.actions.pending=None;
        let sending=std::mem::take(&mut self.actions.sending);
        self.actions.advance();
        match reply {
            Some(FriendThreadActionReply::Review(offer)) if self.intent.is_some_and(|kind|
                kind.accepts_review(sending, offer.is_live(), offer.intent(), &self.actions.draft))=>{
                self.actions.offer=Some(offer);
                self.actions.feedback=None;
                bp.focus.current=Some(screen.with(("thread-action-card","confirm")));
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.recording_fresh_a=false;
            }
            Some(FriendThreadActionReply::Confirmed(effect)) if self.accept_confirmed_action(sending, effect)=>{
                match effect {
                    FriendThreadActionEffect::ReplyPosted{..}=>{
                        // The action receipt is authoritative; only the ordinary
                        // scoped reader may fetch and display the actual new row.
                        self.rows.clear(); self.cursor=None; self.access=None;
                        self.actions.availability=(None,None);
                        self.revision=self.revision.saturating_add(1);
                        self.begin(f,ctx,false);
                        // A confirmed reply can reload this same visit's listing.
                        // Park only its inert reading coordinate during that exact
                        // read; a failed/replaced read still clears it in fail().
                        self.reading_reload = self.pending.is_some() && self.reading_anchor.is_some();
                        bp.focus.current=Some(screen.with("heading"));
                    }
                    FriendThreadActionEffect::RatingChanged{..}=>{
                        bp.focus.current=Some(self.actions.focus(screen));
                    }
                }
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.recording_fresh_a=false;
            }
            _=>{
                let scroll = (*bp.scroller("page"), self.scale);
                let reason = if sending {
                    self.finish_unconfirmed_publish(Some(scroll));
                    "Action unconfirmed. Reload before trying again."
                } else {
                    self.actions.offer=None;
                    self.suspend_for_readback(scroll);
                    "Could not verify the thread action."
                };
                // Read-only reload, not a mutation or retry of that action.
                self.revision=self.revision.saturating_add(1);
                bp.focus.current=Some(screen.with("heading"));
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.recording_fresh_a=false;
                self.begin(f,ctx,false);
                self.actions.feedback=Some(reason);
            }
        }
        ctx.request_repaint();
    }

    fn action_choice(&mut self, choice:Choice, bp:&mut BigPicture, f:&Frame,ctx:&Context) {
        if !current_source(self,f.app) || !self.access_current()
            || self.pending.is_some() || self.stage.retries_older() {return;}
        let screen=self.origin.screen();
        if choice==Choice::Cancel {
            let focus=self.cancel_action(Some((*bp.scroller("page"), self.scale)));
            bp.focus.current=Some(focus);
            bp.focus.by_pointer=false;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
            return;
        }
        if self.actions.editor.is_some() || self.actions.pending.is_some() {return;}
        if choice==Choice::Edit && self.actions.availability.0==Some(true) && self.actions.offer.is_none() {
            self.visit.cancel_actions();
            self.intent=None;
            self.actions.set_return(Choice::Edit);
            self.editor_scroll=Some((*bp.scroller("page"),f.s));
            self.actions.open_editor(ctx,screen);
            self.actions.feedback=None;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
            crate::overlay::revoke_pending_screenshot();
            ctx.request_repaint();
            return;
        }
        let Some(post)=self.origin.source(&f.app.state) else{return;};
        let language=self.origin.nav.language;
        let wake=ctx.clone();
        let (pending, intent, sending) = match choice {
            Choice::Confirm=>{
                let Some(kind)=self.intent else{return;};
                let Some(offer)=self.actions.offer.take().filter(|offer|offer.is_live()
                    && kind.matches(offer.intent(), &self.actions.draft)) else {
                    self.visit.cancel_actions();
                    self.intent=None;
                    self.actions.cancel_transient(Some("Review expired. Check the thread again."));
                    bp.focus.current=Some(self.actions.focus(screen));
                    bp.focus.by_pointer=false;
                    bp.focus.take_press();
                    bp.recording_fresh_a=false;
                    ctx.request_repaint();
                    return;
                };
                (f.app.client.try_confirm_detail_friend_thread_action(&self.visit,&f.app.state,post,language,offer,
                    move || wake.request_repaint()), kind, true)
            }
            Choice::PrepareReply if self.actions.availability.0==Some(true) && self.actions.offer.is_none()
                && card::valid_reply(&self.actions.draft)=>{
                (f.app.client.try_prepare_detail_friend_thread_action(&self.visit,&f.app.state,post,language,
                    FriendThreadIntent::Reply(self.actions.draft.clone()),move || wake.request_repaint()), ActionIntent::Reply, false)
            }
            Choice::PrepareRating(v) if self.actions.offer.is_none() && self.actions.availability.1.is_some_and(|r|r.upvoted!=v)=>{
                (f.app.client.try_prepare_detail_friend_thread_action(&self.visit,&f.app.state,post,language,
                    FriendThreadIntent::SetUpvoted(v),move || wake.request_repaint()), ActionIntent::Rating(v), false)
            }
            _=>return,
        };
        if !sending {self.actions.set_return(choice);}
        if pending.is_none() {
            self.intent=None;
            self.actions.feedback=Some("Could not verify the thread action.");
            self.actions.advance();
            bp.focus.take_press();
            bp.recording_fresh_a=false;
            ctx.request_repaint();
            return;
        }
        self.intent=Some(intent);
        self.actions.pending=pending;
        self.actions.sending=sending;
        self.actions.feedback=None;
        self.actions.advance();
        crate::overlay::revoke_pending_screenshot();
        bp.focus.take_press();
        bp.recording_fresh_a=false;
        ctx.request_repaint();
    }

    fn restore(&self, bp: &mut BigPicture, app: &SteamApp, scale: Option<f32>) -> Id {
        let same = self.origin.same_page(bp, app);
        let opener = (same && current_source(self, app)).then(|| self.origin.focus());
        let (scroll, focus) = parent_view(same.then_some((self.parent_scroll, self.parent_scale)),
            scale, opener, bp.steam_detail_tab.id());
        *bp.scroller("page") = scroll;
        focus
    }
}

pub(super) fn editor_open(ctx:&Context)->bool {
    saved(ctx).is_some_and(|v|v.lock().is_ok_and(|r|r.actions.editor.is_some()))
}

/// The original ROOT control batch is delivered to exactly one still-current
/// local editor. Its opening frame is never also an editor input frame.
pub(super) fn capture_editor(bp:&mut BigPicture,ctx:&Context,app:&SteamApp,
    presses:&mut Vec<(Press,bool)>,allowed:bool)
{
    let Some(stored)=saved(ctx) else{return;};
    let Ok(mut reader)=stored.lock() else{return;};
    if reader.actions.editor.is_none() {return;}
    let cover=presses.iter().find(|(p,_)|matches!(p,Press::Guide|Press::QuickAccess)).copied();
    let same_editor=allowed && reader.origin.same_page(bp,app) && current_source(&reader,app)
        && bp.active && bp.is_steam_skin() && !bp.in_game()
        && !app.overlay.is_visible() && !bp.osk_open()
        && !bp.is_lock_screen_active() && !bp.guide_chord_sheet
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none();
    let access=reader.access_current();
    if same_editor && access && cover.is_none() && card::focus_only_blur(ctx) {
        reader.actions.pause_editor_focus(ctx);
        presses.clear(); bp.focus.take_press(); bp.recording_fresh_a=false;
        return;
    }
    let owned=same_editor && crate::bigpicture::handoff::focused(ctx);
    if owned && cover.is_none() && !access {
        let scroll = (*bp.scroller("page"), reader.scale);
        reader.suspend_for_readback(scroll);
        reader.revision = reader.revision.saturating_add(1);
        bp.focus.current = Some(reader.origin.screen().with("heading"));
        bp.focus.by_pointer = false;
        bp.focus.take_press();
        bp.recording_fresh_a = false;
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
            egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_)
            | egui::Event::Copy | egui::Event::Cut)));
        presses.clear();
        ctx.request_repaint();
        return;
    }
    if !owned || cover.is_some() {
        reader.visit.cancel_actions();
        reader.intent = None;
        reader.suspended = None;
        reader.actions.cancel();
        bp.focus.take_press();
        bp.recording_fresh_a = false;
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
            egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_)
            | egui::Event::Copy | egui::Event::Cut)));
        // Retired editor edges never dispatch into the newly uncovered
        // owner. Preserve only the intentional parent cover command.
        presses.clear();
        if allowed {if let Some(edge)=cover {presses.push(edge);}}
        return;
    }
    if let Some(from_keys) = editor_back_source(ctx, presses) {
        // Painting may pop this editor later in the same frame. Do not let a
        // redispatch of its Back then pop the underlying reader as well.
        let fence = BackFence { nav: reader.origin.nav, frame: ctx.cumulative_frame_nr(), keyboard: from_keys };
        let slot = back_key(ctx);
        ctx.data_mut(|d| d.insert_temp(slot, fence));
    }
    reader.actions.route_editor(ctx,presses);
    bp.focus.take_press();
}

pub(super) fn owns_page(bp: &BigPicture, ctx: &Context) -> bool {
    saved(ctx).is_some_and(|v| v.lock().is_ok_and(|r| bp.page() == Page::Game(r.origin.nav.app)
        && bp.page_focus_epoch == r.origin.nav.visit && bp.steam_detail_tab == DetailTab::Activity))
}

// Both tab invalidation and bookmark retirement must see the same input,
// ownership and source checks. Only the original Back frame may override a
// generic shape landing; the existing next-frame gap lifetime is unchanged.
fn live_return_gap(bp: &BigPicture, ui: &Ui, f: &Frame, anchor: ReturnGap) -> bool {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let input = f.stick_scroll != 0.0 || f.lb || f.rb || f.start || bp.focus.last_dir.is_some()
        || ui.input(|i| i.smooth_scroll_delta.y != 0.0 || i.pointer.any_down()
            || i.pointer.any_pressed() || i.pointer.any_released()
            || i.raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { delta, .. } if delta.y != 0.0))
            || i.raw.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true,
                key: egui::Key::ArrowUp | egui::Key::ArrowDown | egui::Key::ArrowLeft | egui::Key::ArrowRight
                    | egui::Key::PageUp | egui::Key::PageDown | egui::Key::Home | egui::Key::End, .. })));
    !input && active_surface(bp, ui, f) && anchor.origin.same_page(bp, f.app)
        && bp.focus.current == Some(anchor.origin.focus()) && frame.saturating_sub(anchor.frame) <= 1
        && anchor.origin.source(&f.app.state).is_some_and(|post|
            DetailFriendThreadVisit::source_revision(&f.app.state, post, anchor.origin.nav.language)
                == Some(anchor.origin.snapshot))
}

pub(super) fn owns_shape_return(bp: &BigPicture, ui: &Ui, f: &Frame) -> bool {
    let ctx = ui.ctx();
    let key = gap_key(ctx, true);
    let anchor = ctx.data(|d| d.get_temp::<ReturnGap>(key));
    anchor.is_some_and(|a| a.frame == ctx.cumulative_frame_nr() && real_pass(ctx)
        && live_return_gap(bp, ui, f, a))
}

// Called even if a different ordinary page is about to paint. No read can
// renew when covered, switched or expired; explicitly drop the attempt/lease.
pub(super) fn retire_elsewhere(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) -> Option<f32> {
    let ctx = ui.ctx();
    if !real_pass(ctx) { return None; }
    let gap_slot = gap_key(ctx, true);
    if let Some(anchor) = ctx.data(|d| d.get_temp::<ReturnGap>(gap_slot)) {
        if !live_return_gap(bp, ui, f, anchor) {
            ctx.data_mut(|d| d.remove::<ReturnGap>(gap_slot));
        }
    }
    // Navigation/logout/source replacement must retire hidden drafts too.
    let park=parked_key(ctx);
    let family=HomeFriendThreadVisit::verified_home_family(&f.app.state);
    let can_hold=active_surface(bp,ui,f);
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<ParkedReply>>(park).retain(|p| can_hold && family==Some(p.family) && p.origin.same_page(bp,f.app)
            && p.origin.source(&f.app.state).is_some_and(|post|
                DetailFriendThreadVisit::source_revision(&f.app.state,post,p.origin.nav.language)==Some(p.origin.snapshot)));
    });
    let stored = saved(ctx)?;
    let Ok(mut reader) = stored.lock() else {
        let key = key(ctx);
        ctx.data_mut(|d| d.remove::<Stored>(key));
        return None;
    };
    let blurred_editor = reader.actions.editor.is_some()
        && active_surface_without_focus(bp, ui, f)
        && card::focus_only_blur(ctx)
        && reader.access_current();
    if reader.origin.same_page(bp, f.app) && current_source(&reader, f.app)
        && (active_surface(bp, ui, f) || blurred_editor)
    { return None; }
    let same = bp.page() == Page::Game(reader.origin.nav.app)
        && bp.page_focus_epoch == reader.origin.nav.visit;
    if same {
        let restore = reader.restore(bp, f.app, Some(f.s));
        bp.focus.current = Some(restore);
        bp.focus.by_pointer = false;
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.moved = true;
        bp.recording_fresh_a = false;
        f.lb = false; f.rb = false; f.start = false;
    } else if reader.origin.owner_current(f.app)
        && bp.page() != Page::Game(reader.origin.nav.app)
        && bp.stack.contains(&Page::Game(reader.origin.nav.app))
    {
        // Do not rewrite a newly opened visit of this same AppID, even
        // if it happens to share the parent key.
        let opener = current_source(&reader, f.app).then(|| reader.origin.focus());
        repair_inactive_parent(&mut bp.memory, &mut bp.scroll, &reader.parent_key, reader.last_focus,
            (reader.parent_scroll, reader.parent_scale), opener, reader.origin.nav.tab.id());
    }
    reader.fail(Stage::Unavailable);
    let key = key(ctx);
    ctx.data_mut(|d| d.remove::<Stored>(key));
    ctx.request_repaint();
    same.then(|| bp.scroller("page").pos)
}

#[derive(Clone, Copy)]
struct BackFence { nav: DetailNavScope, frame: u64, keyboard: bool }

fn fresh_back_key(ctx: &Context, accepts: impl Fn(egui::Modifiers) -> bool) -> bool {
    ctx.input(|i| i.raw.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, modifiers, .. }
            if accepts(*modifiers))))
}

// Keep pad edges independent of keyboard repeats. A rejected keyboard Back
// cannot turn a competing A/RT in the same batch into a standalone edit.
fn editor_back_source(ctx: &Context, presses: &mut Vec<(Press, bool)>) -> Option<bool> {
    if presses.contains(&(Press::B, false)) { return Some(false); }
    if !presses.contains(&(Press::B, true)) { return None; }
    if fresh_back_key(ctx, |m| m.is_none()) { return Some(true); }
    presses.clear();
    None
}

pub(super) fn consume_back(bp: &mut BigPicture, ctx: &Context, app: &SteamApp, from_keys: bool, scale: f32)
    -> Option<FriendOverflowBack>
{
    let frame = ctx.cumulative_frame_nr();
    let fresh_key = !from_keys || fresh_back_key(ctx, |m| m.matches_logically(egui::Modifiers::NONE));
    let back_key = back_key(ctx);
    let fence = ctx.data(|d| d.get_temp::<BackFence>(back_key));
    if fence.is_some_and(|f| bp.page() == Page::Game(f.nav.app) && bp.page_focus_epoch == f.nav.visit
        && bp.steam_detail_tab == DetailTab::Activity && app.state.steam_id == f.nav.owner
        && app.state.launch_epoch == f.nav.epoch && f.nav.language == detail_language()
        && (f.frame == frame || (from_keys && !fresh_key && f.keyboard))) {
        return Some(FriendOverflowBack::Duplicate);
    }
    let stored = saved(ctx)?;
    let mut reader = stored.lock().ok()?;
    if !reader.origin.same_page(bp, app) { return None; }
    if !fresh_key { return Some(FriendOverflowBack::Duplicate); }
    // capture_editor is the only owner of editor B; a redispatch in this
    // frame cannot skip its popup/IME or erase the draft underneath it.
    if reader.actions.editor.is_some() {return Some(FriendOverflowBack::Duplicate);}
    if reader.has_pending() || reader.has_offer() || reader.actions.sending {
        let scroll = current_source(&reader, app).then(|| (*bp.scroller("page"), reader.scale));
        let restore=reader.cancel_action(scroll);
        let fence=BackFence {nav: reader.origin.nav, frame, keyboard:from_keys};
        ctx.data_mut(|d|d.insert_temp(back_key,fence));
        bp.focus.take_press();
        bp.recording_fresh_a=false;
        bp.focus.moved=true;
        return Some(FriendOverflowBack::Collapsed(restore));
    }
    // Back from the reader parks only a still-authorized local draft for
    // this exact thread in this parent visit. Cancel on the card still erases it.
    if reader.pending.is_none() && card::valid_reply(&reader.actions.draft) && current_source(&reader,app)
        && reader.access_current()
        && reader.actions.availability.0 == Some(true)
        && let Some(family)=HomeFriendThreadVisit::verified_home_family(&app.state) {
        let (scroll,scale)=reader.editor_scroll.take()
            .unwrap_or_else(||(*bp.scroller("page"),scale));
        let parked=ParkedReply { origin:reader.origin, family, text:std::mem::take(&mut reader.actions.draft),
            cursor:reader.actions.cursor.take(), pos:scroll.pos,target:scroll.target,scale };
        put_parked(ctx,parked);
    }
    let restore = reader.restore(bp, app, Some(scale));
    let gap_slot = gap_key(ctx, true);
    let anchor = reader.parent_gap.filter(|_| restore == reader.origin.focus())
        .map(|gap| ReturnGap { origin: reader.origin, frame, gap });
    ctx.data_mut(|d| {
        d.remove::<ReturnGap>(gap_slot);
        if let Some(anchor) = anchor { d.insert_temp(gap_slot, anchor); }
    });
    reader.fail(Stage::Unavailable);
    let slot = key(ctx);
    let fence = BackFence { nav: reader.origin.nav, frame, keyboard: from_keys };
    ctx.data_mut(|d| { d.remove::<Stored>(slot); d.insert_temp(back_key, fence); });
    bp.focus.take_press();
    bp.focus.moved = true;
    Some(FriendOverflowBack::Collapsed(restore))
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, top: f32, model: &GameDetailModel) -> Option<f32> {
    let ctx = &ui.ctx().clone();
    let stored = saved(ctx)?;
    let mut reader = stored.lock().ok()?;
    if !reader.origin.same_page(bp, f.app) || model.app_id != reader.origin.nav.app
        || model.active_tab != DetailTab::Activity || model.is_soundtrack || model.full_game.is_some()
    {
        // Model admission can change while the same AppID stays on screen.
        // Do not renew or render the previous reader, or activate a row below
        // that just-retired surface during this pass.
        if real_pass(ctx) {
            reader.fail(Stage::Unavailable);
            let slot = key(ctx);
            ctx.data_mut(|d| d.remove::<Stored>(slot));
            bp.focus.take_press();
            bp.focus.suppress_drawer_pointer();
            bp.focus.by_pointer = false;
            bp.recording_fresh_a = false;
            *bp.scroller("page") = Scroller::default();
            bp.focus.current = Some(DetailTab::Activity.id());
            ctx.request_repaint();
        }
        return Some(f.view.height());
    }
    let top = if reader.first_draw {
        if real_pass(ctx) {
            reader.first_draw = false;
            *bp.scroller("page") = Scroller::default();
            bp.focus.current = Some(reader.origin.screen().with("heading"));
            bp.focus.take_press();
        }
        f.view.top()
    } else { top };
    if reader.actions.editor.is_some() && active_surface_without_focus(bp, ui, f)
        && card::focus_only_blur(ctx) && current_source(&reader, f.app)
        && reader.access_current()
    {
        // Hold only committed editor state. Do not paint private text or
        // renew the reader lease while the window is unfocused.
        if real_pass(ctx) { reader.actions.pause_editor_focus(ctx); }
        return Some(f.view.height());
    }
    let active = active_surface(bp, ui, f);
    let source = reader.origin.source(&f.app.state);
    let valid = active && source.is_some_and(|post| {
        if real_pass(ctx) { reader.visit.keep_visible(&f.app.state, post, reader.origin.nav.language) }
        else { reader.visit.is_current(&f.app.state, post, reader.origin.nav.language) }
    });
    let screen = reader.origin.screen();
    let was_editing = reader.actions.editor.is_some();
    if !valid {
        // A stale in-flight lease cannot be renewed. After cancelling it,
        // an explicit Retry may admit the same still-current source, never
        // the old receipt. Unavailable source stays disabled until Back.
        let stage = if active && current_source(&reader, f.app) { Stage::Unknown } else { Stage::Unavailable };
        if real_pass(ctx) {
            reader.lose_visibility(stage, *bp.scroller("page"));
            if active && (was_editing || reader.actions.retired_focus(screen, bp.focus.current, false)) {
                reader.editor_scroll = None;
                bp.focus.take_press();
                bp.focus.suppress_drawer_pointer();
                bp.focus.current = Some(screen.with("heading"));
                bp.focus.by_pointer = false;
                bp.focus.moved = true;
            }
            ctx.request_repaint();
        }
        return Some(painter::draw(bp, ui, f, top, screen, 0, stage, &[], false, false).0);
    }
    if real_pass(ctx) {
        reader.last_focus = bp.focus.current;
        if reader.access.as_ref().is_some_and(|access| !access.is_current()) {
            let scroll = (*bp.scroller("page"), reader.scale);
            reader.suspend_for_readback(scroll);
            if was_editing {
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
                    egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_)
                    | egui::Event::Copy | egui::Event::Cut)));
            }
            reader.revision = reader.revision.saturating_add(1);
        }
        let previous=reader.stage;
        let previous_count=reader.rows.len();
        let previous_revision=reader.revision;
        let anchor_focused=bp.focus.current==Some(painter::history_anchor(screen))
            && bp.focus.last_dir.is_none();
        reader.poll();
        if reader.revision!=previous_revision
            && let Some(focus)=painter::history_receipt_focus(screen,previous,previous_count,
                reader.stage,&reader.rows,anchor_focused) {
            reader.reading_anchor = None; // Explicit history landing takes precedence.
            bp.focus.current=Some(focus);
            bp.focus.by_pointer=false;
            bp.focus.moved=true;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
            ctx.request_repaint();
        }
        reader.action_poll(bp,f,ctx);
        if reader.stage == Stage::Initial && ctx.cumulative_frame_nr() != reader.origin.opened {
            reader.begin(f, ctx, false);
        }
        if reader.pending.is_some() || reader.access.is_some() || reader.actions.engaged() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
    let display = reader.access_current();
    if active && real_pass(ctx) && ((!display && was_editing)
        || reader.actions.retired_focus(screen, bp.focus.current, display))
    {
        // The old action lost its receipt or was replaced. A fallback is only
        // a reading target, never an implicit activation or a reused release.
        if !display { reader.editor_scroll = None; }
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.current = Some(screen.with("heading"));
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
    }
    if real_pass(ctx) && display && let Some(suspended) = reader.suspended.take() {
        if may_restore_suspended_reply(reader.actions.availability.0,
            reader.stage.has_verified_content(), reader.pending.is_some())
        {
            reader.actions.draft = suspended.text;
            reader.actions.cursor = suspended.cursor.filter(|c| c.current(&reader.actions.draft));
            reader.actions.set_return(Choice::Edit);
            reader.editor_scroll = Some(suspended.scroll);
            reader.actions.advance();
            bp.focus.current = Some(reader.actions.focus(screen));
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
            bp.focus.take_press();
            bp.recording_fresh_a = false;
        }
    }
    if real_pass(ctx) && display && reader.resume_pending {
        reader.resume_pending=false;
        if let Some(parked)=take_parked(ctx,reader.origin,HomeFriendThreadVisit::verified_home_family(&f.app.state))
            && reader.actions.availability.0==Some(true) {
            reader.actions.draft=parked.text;
            reader.actions.cursor=parked.cursor.filter(|c| c.current(&reader.actions.draft));
            reader.actions.set_return(Choice::Edit);
            let mut scroll=Scroller::default(); scroll.pos=parked.pos; scroll.target=parked.target;
            reader.editor_scroll=Some((scroll,parked.scale));
            reader.actions.advance();
            bp.focus.current=Some(reader.actions.focus(reader.origin.screen()));
            bp.focus.by_pointer=false;
            bp.focus.moved=true;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
        }
    }
    if reader.actions.editor.is_some() && display {
        reader.actions.draw_editor_detail(bp,ui,f,screen);
        if real_pass(ctx) && reader.actions.editor.is_none() {
            // The old editor frame's A/B cannot act on the restored reader.
            bp.recording_fresh_a = false;
            bp.focus.take_press();
            bp.focus.moved = true;
            ctx.request_repaint();
        }
        return Some(f.view.height());
    }
    // The editor temporarily reports a viewport-sized page. Restore the
    // underlying scroll only when the reader can paint its real content.
    let mut top=top;
    let scoped_return = reader.editor_scroll.is_some() || reader.reading_reload;
    if real_pass(ctx) && display {
        reader.scale = f.s;
        if let Some((scroll,old_scale))=reader.editor_scroll.take() {
            let before=bp.scroller("page").pos;
            let restored=restored_scroll(scroll,old_scale,Some(f.s));
            *bp.scroller("page")=restored;
            top += before-restored.pos;
        }
    }
    let rows = if display { &reader.rows[..] } else { &[] };
    let stage = if !display && reader.stage.has_verified_content() { Stage::Unknown } else { reader.stage };
    let revision = reader.revision;
    let author=source.and_then(|post|f.app.state.personas.get(&post.actor))
        .map(|persona|persona.nickname.as_deref().filter(|name|!name.trim().is_empty()).unwrap_or(&persona.name));
    let target_status=source.and_then(|post|match &post.kind {
        model::detail_social::AppUserNewsKind::UserStatus(text)=>Some(text.as_str()),_=>None
    });
    let mut selection=None;
    let mut reflowed = false;
    let mut anchor = reader.reading_anchor;
    let observe_reading = active && display && stage.has_verified_content() && real_pass(ctx);
    let action_active=display && !stage.retries_older() && real_pass(ctx) && reader.pending.is_none();
    let (height, action) = painter::draw_detail_scoped_with_prefix(bp, ui, f, top, screen, revision,
        stage, rows, display && reader.cursor.is_some(), real_pass(ctx) && !reader.actions.busy(),
        action_active && !reader.actions.engaged(),
        |bp,ui,f,left,width,y,bounds|{
            if let (Some(author),Some(status))=(author,target_status) {
                if display || reader.actions.feedback.is_some() {
                    let (next,choice)=card::draw(&reader.actions,bp,ui,f,screen,author,status,left,width,y,bounds,action_active);
                    selection=choice;
                    return next;
                }
            }
            y
        },
        |_, ui, id, rect, bounds, hit, active, controller| {
            observe_detail_gesture(ui, ("detail-thread-action",id), Some(screen.with((id,revision))),
                rect, bounds, hit, active, controller)
        },
        |bp, ui, geometry| {
            if !observe_reading { return 0.0; }
            let manual = f.stick_scroll != 0.0 || f.lb || f.rb || f.start
                || f.x || f.y || f.lt || f.rt
                || bp.focus.last_dir.is_some() || bp.recording_fresh_a
                || ui.input(|i| i.smooth_scroll_delta.y != 0.0 || i.pointer.any_down()
                    || i.raw.events.iter().any(|e| matches!(e,
                        egui::Event::Touch { .. } | egui::Event::PointerButton { .. }
                        | egui::Event::MouseWheel { .. } | egui::Event::Key { pressed: true, .. })));
            let (shift, changed) = restore_reading_anchor(
                &mut anchor, geometry, bp.scroller("page"), top, f.view.top(), f.s,
                ui.ctx().cumulative_frame_nr(), manual, scoped_return,
            );
            reflowed = changed;
            if changed { ui.ctx().request_repaint(); }
            shift
        });
    if real_pass(ctx) {
        if !reader.reading_reload || reader.stage != Stage::LoadingFirst {
            reader.reading_anchor = observe_reading.then_some(anchor).flatten();
            reader.reading_reload = false;
        }
        if reflowed {
            // The corrected frame cannot donate a pointer/controller edge to
            // the old geometry. A deliberate fresh input skipped reflow.
            bp.focus.take_press();
            bp.recording_fresh_a = false;
        } else if let Some(choice)=selection {
            reader.action_choice(choice,bp,f,ctx);
        } else { match action {
            Some(Action::Older) if display && matches!(stage, Stage::Ready | Stage::Filtered) =>
                reader.begin(f, ctx, true),
            Some(Action::Retry) if stage.retryable() => {
                let older = stage.retries_older();
                if !older {
                    reader.actions.feedback = publish_feedback(reader.actions.feedback);
                }
                reader.begin(f, ctx, older);
            }
            Some(Action::Link(link)) if action_active && !reader.actions.engaged()
                && reader.revision == revision && reader.origin.same_page(bp,f.app)
                && current_source(&reader,f.app)
                && reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
                && link.is_current(&reader.rows) => {
                // No generic web_action/route_link: those allow browser or commands.
                // The verified in-app read route alone may leave this visit.
                bp.recording_fresh_a=false;
                bp.focus.take_press();
                drop(reader);
                let (page,arg)=link.destination();
                bp.navigate(ctx,page,Some(arg));
                return Some(height);
            }
            _ => {}
        }}
    }
    Some(height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, RawInput};

    fn origin() -> DetailNavScope {
        DetailNavScope { owner: model::account_to_steam_id(7), epoch: 3, app: 42,
            visit: 6, arrived: 0, tab: DetailTab::Activity, language: "english" }
    }

    #[test]
    fn w52_detail_thread_opener_uses_fresh_visible_same_snapshot_at_all_scales() {
        let nav = origin();
        let target = DetailActivityTarget { actor: model::account_to_steam_id(8), event: Id::new("fixture") };
        let intent = DetailNavIntent { scope: nav, target: DetailNavTarget::Comments(target) };
        let id = nav.focus_id(intent.target);
        assert_ne!(id, nav.focus_id(DetailNavTarget::Activity(target)));
        for scale in [1.0, 1.42, 1.5] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
            let area = Rect::from_min_size(pos2(24.0, 80.0), vec2(250.0, 1.0));
            let mut bp = BigPicture::default();
            // First draw cannot dispatch. Snapshot changes invalidate old A;
            // only a new press following a full unchanged paint is accepted.
            for (snapshot, fresh, clip, expected) in [
                (1, true, view, false), (1, true, view, true),
                (2, true, view, false), (2, false, view, false),
                (2, true, view, true),
                (2, true, Rect::from_min_max(view.min, pos2(640.0, 90.0)), false),
                (2, true, view, false), (2, true, view, true),
            ] {
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                    ui.set_clip_rect(clip);
                    bp.focus.current = Some(id);
                    bp.focus.by_pointer = false;
                    bp.recording_fresh_a = fresh;
                    bp.focus.begin(ui, None, fresh);
                    let (height, opened) = opener(&mut bp, ui, intent, snapshot, area, clip, scale, true);
                    assert!(height >= 44.0 * scale);
                    assert!(bp.focus.exists(id));
                    bp.focus.end(&[id], id);
                    assert_eq!(opened, expected);
                });
                textures.finish(&mut output);
            }
        }
    }

    #[test]
    fn w52_detail_thread_touch_cannot_release_on_replacement_snapshot() {
        let nav = origin();
        let target = DetailActivityTarget { actor: model::account_to_steam_id(8), event: Id::new("fixture-touch") };
        let intent = DetailNavIntent { scope: nav, target: DetailNavTarget::Comments(target) };
        let id = nav.focus_id(intent.target);
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let area = Rect::from_min_size(pos2(24.0, 80.0), vec2(250.0, 1.0));
        let mut bp = BigPicture::default();
        let point = pos2(100.0, 110.0);
        let click = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        for (snapshot, events, expected) in [
            (1, vec![], false),
            (1, vec![egui::Event::PointerMoved(point), click(true)], false),
            (2, vec![click(false)], false),
            (2, vec![click(true)], false),
            (2, vec![click(false)], true),
        ] {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true, events, ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, false);
                assert_eq!(opener(&mut bp, ui, intent, snapshot, area, view, 1.42, true).1, expected);
                bp.focus.end(&[id], id);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m29v_detail_comment_internal_link_requires_current_visible_reply() {
        use crate::test_textures::FrameTextures;
        let scope = Id::new("synthetic-detail-comment-visit");
        let row = FriendThreadComment { id: 71, author: 8, timestamp: 1,
            text: "before \u{4e2d}\u{6587} (https://store.steampowered.com/app/42/) ordinary\nhttps://example.invalid/no steam://run/41 https://steamcommunity.com.evil/app/42 https://store.steampowered.com/cart/ steam://openurl/https://store.steampowered.com/app/42/ https://store.steampowered.com/app/42/../43/ \u{672b} steam://open/games/details/43".into() };
        let links = painter::comment_links(&row);
        assert_eq!(links.len(),2);
        assert_eq!(links[0].destination(),("store","app:42"));
        assert_eq!(links[1].destination(),("library","43"));
        assert!(links[0].is_current(std::slice::from_ref(&row)));
        let copy = |id| FriendThreadComment { id, author: row.author, timestamp: row.timestamp, text: row.text.clone() };
        let replacement = copy(72);
        assert!(!links[0].is_current(std::slice::from_ref(&replacement)));
        assert!(!links[0].is_current(&[copy(71),copy(71)]));
        let changed_body = FriendThreadComment { text: format!("{} changed",row.text), ..copy(71) };
        assert!(!links[0].is_current(std::slice::from_ref(&changed_body)));

        for scale in [1.0f32,1.5] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let view = Rect::from_min_size(Pos2::ZERO,vec2(640.0,480.0));
            let mut bp = BigPicture::default();
            // Real wrapped text and exact fragment geometry, not whole-row CTA.
            let mut fragment = None;
            let mut warm = ctx.run_ui(RawInput {screen_rect:Some(view),focused:true,..Default::default()}, |ui| {
                let galley = painter::linked_galley(ui.painter(),&row.text,&links,520.0,scale);
                let parts = painter::link_fragments(&galley,&row.text,&links[0],pos2(24.0,24.0));
                assert!(!parts.is_empty());
                fragment = parts.into_iter().enumerate().find(|(_,r)|
                    r.width() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX
                    && r.height() >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
            });
            textures.finish(&mut warm);
            let (part,rect) = fragment.expect("complete link fragment");
            let point = rect.center();
            let click = |pressed| egui::Event::PointerButton {
                pos:point,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
            };
            let clip = Rect::from_min_max(view.min,pos2(view.right(),rect.center().y));
            // Same visible receipt allows a fresh controller edge, a replaced
            // receipt cancels the old press/release, and hidden/clipped frames
            // invalidate both controller and touch witnesses.
            let other_scope=scope.with("other-owner-or-visit");
            for (visit,rev,active,bounds,fresh,events,expected) in [
                (scope,1,true,view,false,vec![],false),
                (scope,1,true,view,true,vec![],true),
                (scope,1,true,view,false,vec![egui::Event::PointerMoved(point),click(true)],false),
                (scope,2,true,view,false,vec![click(false)],false),
                (scope,2,true,view,false,vec![click(true)],false),
                (scope,2,true,view,false,vec![click(false)],true),
                (scope,2,true,clip,true,vec![],false),
                (scope,2,false,view,true,vec![],false),
                (scope,2,true,view,true,vec![],false),
                (scope,2,true,view,true,vec![],true),
                (scope,2,true,view,false,vec![click(true)],false),
                (other_scope,2,true,view,false,vec![click(false)],false),
            ] {
                let id=painter::comment_link_id(visit,rev,&row,&links[0],part);
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                    ui.set_clip_rect(view);
                    bp.focus.current=Some(id);
                    bp.focus.by_pointer=false;
                    bp.recording_fresh_a=fresh;
                    bp.focus.begin(ui,None,fresh);
                    let accepted=painter::link_hit(&mut bp,ui,id,rect,bounds,"synthetic link",active,
                        &mut |_,ui,id,r,clip,hit,eligible,controller|
                            observe_detail_gesture(ui,("detail-thread-action",id),Some(visit.with((id,rev))),r,clip,hit,eligible,controller));
                    assert_eq!(accepted,expected,"rev={rev} scale={scale} active={active}");
                    bp.focus.end(&[id],id);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w53_thread_scroll_bounds_visible_paint_with_full_reading_geometry() {
        painter::replay_bounded_comment_stream(|ui,visit,rev,id,r,clip,hit,enabled,controller|
            observe_detail_gesture(ui, ("detail-thread-action",id), Some(visit.with((id,rev))),
                r,clip,hit,enabled,controller));
    }

    #[test]
    fn w52_detail_thread_scroll_restores_exact_original_and_scales_without_guess() {
        let mut scroll = Scroller::default();
        scroll.pos = 176.0;
        scroll.target = 180.0;
        let same = restored_scroll(scroll, 1.0, Some(1.0));
        assert_eq!((same.pos, same.target), (176.0, 180.0));
        let scaled = restored_scroll(scroll, 1.0, Some(1.5));
        assert_eq!((scaled.pos, scaled.target), (264.0, 270.0));
        let unknown = restored_scroll(scroll, 1.0, Some(f32::NAN));
        assert_eq!((unknown.pos, unknown.target), (176.0, 180.0));
    }

    #[test]
    fn m27y_detail_thread_refresh_preserves_only_same_visit_position_and_clamps_new_extent() {
        let opener = Id::new("synthetic-comments");
        let tab = DetailTab::Activity.id();
        let mut parent = Scroller::default();
        parent.pos = 640.0;
        parent.target = 680.0;
        for scale in [1.0, 1.5] {
            let (same, focus) = parent_view(Some((parent, 1.0)), Some(scale), Some(opener), tab);
            assert_eq!((focus, same.pos, same.target), (opener, 640.0 * scale, 680.0 * scale));
            let (mut fresh, focus) = parent_view(Some((parent, 1.0)), Some(scale), None, tab);
            assert_eq!((focus, fresh.pos, fresh.target), (tab, same.pos, same.target));
            fresh.clamp(740.0 * scale, 320.0 * scale);
            assert_eq!((fresh.pos, fresh.target), (420.0 * scale, 420.0 * scale));
            let (other, focus) = parent_view(None, Some(scale), Some(opener), tab);
            assert_eq!((focus, other.pos, other.target), (tab, 0.0, 0.0));
        }
    }


    #[test]
    fn m53h_same_comment_identity_in_distinct_activity_visits_keeps_local_draft_scroll_and_back() {
        let ctx = Context::default();
        let owner = origin();
        let target = DetailActivityTarget { actor: model::account_to_steam_id(8), event: Id::new("synthetic discussion A") };
        let a = Origin { nav: owner, target, login: 12, snapshot: 21, opened: 1 };
        let b = Origin { target: DetailActivityTarget { event: Id::new("synthetic discussion B"), ..target }, ..a };
        let draft_a = "local detail A \u{4e2d}";
        let draft_b = "local detail B";
        let cursor_a = crate::bigpicture::osk::ActivityCursor::capture(draft_a, 5, Some(1), false);
        let cursor_b = crate::bigpicture::osk::ActivityCursor::capture(draft_b, 3, None, false);
        put_parked(&ctx, ParkedReply { origin:a, family:31, text:draft_a.into(), cursor:Some(cursor_a),
            pos:240.0, target:256.0, scale:1.0 });
        put_parked(&ctx, ParkedReply { origin:b, family:31, text:draft_b.into(), cursor:Some(cursor_b),
            pos:60.0, target:64.0, scale:1.0 });
        let reopened_b = Origin { opened:2, ..b };
        let reopened_a = Origin { opened:3, ..a };
        let wrong_snapshot = Origin { snapshot:22, ..reopened_b };
        assert!(take_parked(&ctx, wrong_snapshot, Some(31)).is_none());
        let recovered_b = take_parked(&ctx, reopened_b, Some(31)).unwrap();
        let recovered_a = take_parked(&ctx, reopened_a, Some(31)).unwrap();
        assert_eq!((&*recovered_b.text, recovered_b.cursor, recovered_b.pos, recovered_b.target),
            (draft_b, Some(cursor_b), 60.0, 64.0));
        assert_eq!((&*recovered_a.text, recovered_a.cursor, recovered_a.pos, recovered_a.target),
            (draft_a, Some(cursor_a), 240.0, 256.0));
        assert!(take_parked(&ctx, reopened_a, Some(31)).is_none());
        assert!(take_parked(&ctx, reopened_b, Some(31)).is_none());
        let mut scroll = Scroller::default();
        scroll.pos = recovered_a.pos; scroll.target = recovered_a.target;
        let resized = restored_scroll(scroll, recovered_a.scale, Some(1.5));
        assert_eq!((resized.pos,resized.target), (360.0,384.0));

        // A stable comment number is useful only in the exact reader scope.
        // The shared Home painter's history control must not restore a
        // different row/visit, including when both receipts list the same ID.
        let old = [FriendThreadComment { id:42,author:target.actor,timestamp:7,text:"synthetic".into() }];
        for other in [b, reopened_a, wrong_snapshot] {
            assert_ne!(a.screen(), other.screen());
            let focus_a = painter::history_receipt_focus(a.screen(),Stage::LoadingOlder,0,Stage::Ready,&old,true).unwrap();
            let focus_b = painter::history_receipt_focus(other.screen(),Stage::LoadingOlder,0,Stage::Ready,&old,true).unwrap();
            assert_ne!(focus_a, focus_b);
            assert!(painter::history_receipt_focus(other.screen(),Stage::LoadingOlder,0,Stage::Ready,&old,false).is_none());
        }

        // A repeated Escape paired with a late IME commit is not a new B.
        // The raw gate must not expose RT in that retired batch, whereas
        // a genuinely independent pad B still routes to the current editor.
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut seed=ctx.run_ui(RawInput { events:vec![egui::Event::Key {
            key:egui::Key::Escape,physical_key:None,pressed:true,repeat:false,
            modifiers:egui::Modifiers::NONE }],..Default::default() }, |_| {});
        textures.finish(&mut seed);
        for pad in [false,true] {
            let events = vec![egui::Event::Key { key:egui::Key::Escape,physical_key:None,
                pressed:true,repeat:true,modifiers:egui::Modifiers::NONE },
                egui::Event::Ime(egui::ImeEvent::Commit("synthetic late edit".into()))];
            let mut edges = vec![(Press::B,true),(Press::Rt,false)];
            if pad { edges.push((Press::B,false)); }
            let mut out=ctx.run_ui(RawInput {events,..Default::default()}, |_| {
                assert_eq!(editor_back_source(&ctx,&mut edges),pad.then_some(false));
                if !pad { assert!(edges.is_empty()); }
            });
            textures.finish(&mut out);
        }
        assert!(ActionIntent::Reply.accepts_review(false,true,&FriendThreadIntent::Reply(draft_b.into()),draft_b));
        assert!(!ActionIntent::Reply.accepts_review(false,true,&FriendThreadIntent::Reply(draft_a.into()),draft_b));
        assert!(!ActionIntent::Reply.accepts(false,FriendThreadActionEffect::ReplyPosted {comment_id:42,total:1}));
    }

    #[test]
    fn w52_activity_replies_return_only_to_the_same_real_thread_and_visit() {
        let ctx=Context::default();
        let target=DetailActivityTarget {actor:model::account_to_steam_id(8),event:Id::new("fixture-A")};
        let a=Origin {nav:origin(),target,login:10,snapshot:3,opened:1};
        let text="中Ab👩‍🚀".repeat(42);
        let cursor=crate::bigpicture::osk::ActivityCursor::capture(&text,6,Some(3),false);
        put_parked(&ctx,ParkedReply {origin:a,family:21,text:text.clone(),cursor:Some(cursor),pos:112.0,target:128.0,scale:1.25});
        for other in [Origin {target:DetailActivityTarget{event:Id::new("fixture-B"),..target},..a},
            Origin {login:11,..a},Origin {snapshot:4,..a},
            Origin {nav:DetailNavScope{visit:7,..a.nav},..a}] {
            assert!(take_parked(&ctx,other,Some(21)).is_none());
        }
        let restored=take_parked(&ctx,Origin{opened:99,..a},Some(21)).unwrap();
        assert_eq!(restored.text,text); assert_eq!(restored.cursor,Some(cursor));
        assert_eq!((restored.pos,restored.target,restored.scale),(112.0,128.0,1.25));
        assert!(take_parked(&ctx,a,Some(21)).is_none());
        put_parked(&ctx,ParkedReply {origin:a,family:21,text, cursor:None,pos:0.0,target:0.0,scale:1.0});
        assert!(take_parked(&ctx,a,Some(22)).is_none());
        assert!(take_parked(&ctx,a,Some(21)).is_none());
    }

    #[test]
    fn w52_detail_thread_never_appends_duplicate_or_zero_comment_identity() {
        let row = |id| FriendThreadComment { id, author: 7, timestamp: 1, text: "fixture".into() };
        assert!(can_append(&[row(1), row(2)], &[row(3), row(4)]));
        assert!(!can_append(&[row(1), row(2)], &[row(2)]));
        assert!(!can_append(&[row(1)], &[row(3), row(3)]));
        assert!(!can_append(&[row(1)], &[row(0)]));
    }

    #[test]
    fn w52_m28o_detail_action_intent_and_suspended_draft_readback_rules() {
        let reply = FriendThreadIntent::Reply("synthetic 中文".into());
        let reply_effect = FriendThreadActionEffect::ReplyPosted { comment_id: 9, total: 4 };
        let forged = FriendThreadActionEffect::ReplyPosted { comment_id: 0, total: 4 };
        let rating = FriendThreadActionEffect::RatingChanged { upvoted: true, upvotes: 7 };
        assert!(ActionIntent::Reply.accepts_review(false, true, &reply, "synthetic 中文"));
        assert!(!ActionIntent::Reply.accepts_review(false, false, &reply, "synthetic 中文"));
        assert!(!ActionIntent::Reply.accepts_review(true, true, &reply, "synthetic 中文"));
        assert!(!ActionIntent::Reply.accepts_review(false, true, &reply, "other"));
        assert!(!ActionIntent::Reply.accepts(false, reply_effect));
        assert!(ActionIntent::Reply.accepts(true, reply_effect));
        assert!(!ActionIntent::Reply.accepts(true, forged));
        assert!(!ActionIntent::Reply.accepts(true, rating));
        assert!(ActionIntent::Rating(true).accepts(true, rating));
        assert!(!ActionIntent::Rating(false).accepts(true, rating));

        let mut actions = Actions::default();
        assert!(!may_suspend_draft(&actions));
        actions.draft = "unsent local detail draft".into();
        assert!(may_suspend_draft(&actions));
        actions.sending = true;
        assert!(!may_suspend_draft(&actions));
        actions.cancel();
        assert!(!may_suspend_draft(&actions));
        for post in [None, Some(false), Some(true)] {
            for verified in [false, true] {
                for reading in [false, true] {
                    assert_eq!(may_restore_suspended_reply(post, verified, reading),
                        post == Some(true) && verified && !reading);
                }
            }
        }
    }

    #[test]
    fn w52_m28o_detail_settled_draft_allows_history_and_retry_across_scales() {
        let scope = Id::new("w52-m28o-detail-history-retry");
        let anchor = painter::history_anchor(scope);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let mut actions = Actions::default();
        actions.draft = "settled draft".into();
        assert!(actions.engaged() && !actions.busy());
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            let rect = Rect::from_min_size(pos2(24.0, 80.0), vec2(280.0, (48.0 * scale).max(crate::bigpicture::paint::MIN_HIT_TARGET_PX)));
            for (rev, sending, expected) in [
                (1u64, false, false),
                (1, false, true),
                (2, false, false),
                (2, false, true),
                (3, true, false),
                (3, true, false),
            ] {
                actions.sending = sending;
                let active = !actions.busy();
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(anchor);
                    bp.focus.by_pointer = false;
                    bp.recording_fresh_a = true;
                    bp.focus.begin(ui, None, true);
                    let controller = active && bp.recording_fresh_a && bp.focus.controller_press_on(anchor)
                        && bp.focus.last_dir.is_none() && !bp.focus.moved;
                    let hit = bp.focus.item(ui, anchor, rect, if active { view } else { Rect::NOTHING }, Place::Page);
                    let accepted = observe_detail_gesture(ui, ("detail-thread-action", anchor),
                        Some(scope.with((anchor, rev))), rect, view, &hit, active, controller);
                    assert_eq!(accepted, expected, "rev={rev} sending={sending} scale={scale}");
                    bp.focus.end(&[anchor], anchor);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
        let rows = [
            FriendThreadComment { id: 10, author: 7, timestamp: 1, text: "a".into() },
            FriendThreadComment { id: 20, author: 7, timestamp: 2, text: "b".into() },
        ];
        assert_eq!(painter::history_receipt_focus(scope, Stage::LoadingOlder, 1, Stage::Ready, &rows, true),
            Some(scope.with((20u64, 0i32))));
        assert_eq!(painter::history_receipt_focus(scope, Stage::LoadingFirst, 0, Stage::Error, &[], true),
            Some(scope.with("heading")));
    }

    // Retain the explicit fixture reset, without putting a second by-value State
    // temporary in the constructor/tuple/caller frame.
    #[inline(never)]
    fn reset_reader_state(state: &mut client::State) {
        *state = client::State::default();
    }

    // Event and Command are wide enums even for the two small replies used
    // here. Do not reserve their debug-build temporaries in the frame that
    // calls SteamApp::new, resets State, and constructs the second BigPicture.
    #[inline(never)]
    fn seed_reader_news(
        state: &mut client::State, app_id: u32, viewer: u64, actor: u64, lang: &'static str,
    ) -> DetailActivityTarget {
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = viewer;
        state.account = "fixture".into();
        state.friends.insert(actor, model::Relationship::Friend);
        state.personas.insert(actor, model::Persona {
            steam_id: actor,
            name: "Friend".into(),
            ..Default::default()
        });
        state.apply(&client::Event::LaunchEpoch { owner: viewer, epoch: 2 });
        state.family = Some(Ok(model::FamilyStatus {
            role: model::FamilyRole::Adult,
            family: Some(model::Family {
                id: 2,
                members: vec![model::FamilyMember {
                    steam_id: viewer,
                    role: model::FamilyRole::Adult,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }));
        let post = model::detail_social::AppUserNewsEvent {
            app_id,
            actor,
            time: 101,
            kind: model::detail_social::AppUserNewsKind::UserStatus("friend status 中文".into()),
        };
        let target = DetailActivityTarget::from_event(&post);
        let client::Command::LoadAppUserNews { read, .. } = state.refresh_app_user_news(app_id, lang).unwrap()
            else { panic!("detail news read ticket"); };
        state.apply(&client::Event::DetailUserNews { read, result: Ok(vec![post]) });
        target
    }

    // Write directly to unbuffered stderr (not libtest's print capture). Fixed
    // bytes only: no formatting, payload data, deferred logger, or panic on I/O.
    #[inline(never)]
    fn retire_phase(line: &'static [u8]) {
        use std::io::Write;
        let _ = std::io::stderr().write_all(line);
    }

    // Save only locale metadata across construction. SteamApp::new changes
    // these preferences before the synthetic source/read ticket is created.
    struct ReaderHostLocale {
        locale: i18n::Lang,
        preferred: Option<&'static str>,
        lang: &'static str,
    }

    impl ReaderHostLocale {
        fn capture() -> Self {
            Self {
                locale: i18n::language(),
                preferred: client::ipc::preferred_steam_ui_language(),
                lang: detail_language(),
            }
        }
    }

    // Keep construction and replay on the test thread. As in the retirement
    // replay below, let the pinned storage own the real app and the separate
    // page. Returning Box::new(SteamApp::new(...)) still materializes a large
    // temporary in debug builds while the caller's replay locals are live.
    #[inline(never)]
    fn with_reader_env(
        ctx: &Context, app_id: u32,
        replay: impl FnOnce(&mut SteamApp, &mut BigPicture, Origin, u64),
    ) {
        let saved = ReaderHostLocale::capture();
        m39m_with_reader_fixture(
            || {
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                SteamApp::new(&cc, None)
            },
            |app| {
                let seed = seed_reader_host::<false>(app, saved, app_id);
                m39m_with_reader_fixture(BigPicture::default, |bp| {
                    let (origin, family) = seed_reader_page::<false>(app, bp, app_id, seed);
                    replay(app, bp, origin, family);
                });
            },
        );
    }

    #[inline(never)]
    fn seed_reader_host<const TRACE_RETIRE: bool>(
        app: &mut SteamApp, saved: ReaderHostLocale, app_id: u32,
    ) -> (u64, u64, &'static str, DetailActivityTarget) {
        let ReaderHostLocale { locale, preferred, lang } = saved;
        let viewer = model::account_to_steam_id(21);
        let actor = model::account_to_steam_id(22);
        i18n::set_language(locale);
        client::ipc::set_preferred_steam_ui_language(preferred);
        assert_eq!(detail_language(), lang);
        app.demo = false;
        if TRACE_RETIRE { retire_phase(b"m38g state/reset\n"); }
        reset_reader_state(&mut app.state);
        if TRACE_RETIRE { retire_phase(b"m38g state/seed\n"); }
        let target = seed_reader_news(&mut app.state, app_id, viewer, actor, lang);
        (viewer, actor, lang, target)
    }

    #[inline(never)]
    fn seed_reader_page<const TRACE_RETIRE: bool>(
        app: &SteamApp, bp: &mut BigPicture, app_id: u32,
        seed: (u64, u64, &'static str, DetailActivityTarget),
    ) -> (Origin, u64) {
        let (viewer, actor, lang, target) = seed;
        bp.active = true;
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        if TRACE_RETIRE { retire_phase(b"m38g second-page/open\n"); }
        bp.open(Page::Game(app_id), 1.0);
        if TRACE_RETIRE { retire_phase(b"m38g second-page/opened\n"); }
        bp.steam_detail_tab = DetailTab::Activity;

        let nav = DetailNavScope {
            owner: viewer,
            epoch: app.state.launch_epoch,
            app: app_id,
            visit: bp.page_focus_epoch,
            arrived: bp.page_since.to_bits(),
            tab: DetailTab::Activity,
            language: lang,
        };
        let post_ref = detail_visible_activity(&app.state, app_id)
            .find_map(|(id, _, ev)| (id == target).then_some(ev))
            .expect("visible detail activity row");
        let snapshot = DetailFriendThreadVisit::source_revision(&app.state, post_ref, lang)
            .expect("detail source revision");
        let origin = Origin {
            nav,
            target,
            login: app.qam_identity_epochs().0,
            snapshot,
            opened: 0,
        };
        // The heap allocation is only a fixture lifetime/stack change. Check
        // the real source and page gates here too, so every previously failing
        // entry still starts from an exact admitted row, not a relaxed mock.
        assert!(origin.source(&app.state).is_some());
        assert!(origin.same_page(bp, app));
        let wrong_owner = Origin {
            nav: DetailNavScope { owner: actor, ..origin.nav },
            ..origin
        };
        assert!(wrong_owner.source(&app.state).is_none());
        assert!(!wrong_owner.same_page(bp, app));
        let other_visit = Origin {
            nav: DetailNavScope { visit: origin.nav.visit.wrapping_add(1), ..origin.nav },
            ..origin
        };
        assert!(!other_visit.same_page(bp, app));
        (origin, 2)
    }

    // Same-thread staged construction from the successful M39A pattern.
    // Keep the unpolled future allocation separate; only borrow its stored
    // fixture. No executor or stack changes, and unwinding still drops it.
    #[inline(never)]
    fn m39m_reader_storage<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut fixture = make();
            std::future::ready(()).await;
            visit(&mut fixture);
        })
    }

    #[inline(never)]
    fn m39m_with_reader_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};

        let mut storage = m39m_reader_storage(make, visit);
        // The only await is ready. No executor, worker thread, or stack override.
        assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    fn install_synthetic_reader(
        ctx: &Context,
        app: &SteamApp,
        origin: Origin,
        scale: f32,
        draft: &str,
        open_editor: bool,
        access: bool,
    ) -> (Stored, Option<crate::bigpicture::osk::ActivityCursor>) {
        let post = origin.source(&app.state).expect("origin source");
        let visit = DetailFriendThreadVisit::open(&app.state, post, origin.nav.language)
            .expect("detail visit");
        let mut actions = Actions::default();
        actions.availability.0 = Some(true);
        actions.draft = draft.to_owned();
        let cursor = crate::bigpicture::osk::ActivityCursor::capture(&actions.draft, 6, Some(3), false);
        actions.cursor = Some(cursor);
        let screen = origin.screen();
        if open_editor {
            actions.open_editor(ctx, screen);
        }
        let stored = Arc::new(Mutex::new(Reader {
            origin,
            visit,
            parent_scroll: Scroller::default(),
            parent_scale: scale,
            parent_gap: None,
            parent_key: String::new(),
            scale,
            last_focus: None,
            first_draw: false,
            resume_pending: false,
            editor_scroll: None,
            reading_anchor: None,
            reading_reload: false,
            stage: Stage::Ready,
            rows: vec![FriendThreadComment { id: 11, author: 22, timestamp: 101, text: "existing".into() }],
            cursor: None,
            pending: None,
            access: None,
            revision: 1,
            actions,
            intent: None,
            suspended: None,
            test_access: Some(access),
            test_transient: (false, false),
        }));
        let slot = key(ctx);
        ctx.data_mut(|d| d.insert_temp(slot, Arc::clone(&stored)));
        (stored, Some(cursor))
    }

    #[test]
    fn w53_detail_thread_return_remeasures_exact_comment_gap_after_parent_reflow() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let clip = view.with_min_y(80.0);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42, 1.5] {
                    for (manual, stale) in [(false, false), (true, false), (false, true)] {
                        let ctx = Context::default();
                        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);
                        with_reader_env(&ctx, 42, |app, bp, origin, _| {
                            let intent = DetailNavIntent { scope: origin.nav,
                                target: DetailNavTarget::Comments(origin.target) };
                            let focus = origin.focus();
                            let original_pos = 140.0 * scale;
                            let original_gap = 120.0 * scale;
                            let reflow = 86.0 * scale;
                            let mut input = RawInput { screen_rect: Some(view), focused: true, ..Default::default() };
                            input.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                            bp.scroller("page").pos = original_pos;
                            bp.scroller("page").target = original_pos;
                            for (frame, fresh) in [false, true].into_iter().enumerate() {
                                let mut opened = false;
                                let mut actions = Vec::new();
                                let f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                                    s: scale, view, pad: 24.0, now: 0.1 * frame as f64, x: false, y: false,
                                    lb: false, rb: false, lt: false, rt: false, start: false, stick_scroll: 0.0 };
                                let mut out = ctx.run_ui(input.clone(), |ui| {
                                    ui.set_clip_rect(clip);
                                    bp.focus.current = Some(focus);
                                    bp.focus.by_pointer = false;
                                    bp.recording_fresh_a = fresh;
                                    bp.focus.begin(ui, None, fresh);
                                    let rect = Rect::from_min_size(pos2(24.0, clip.top() + original_gap), vec2(320.0, 1.0));
                                    opened = opener(bp, ui, intent, origin.snapshot, rect, clip, scale, true).1;
                                    if opened { open(bp, ui, &f, origin.nav, origin.target, origin.snapshot); }
                                    bp.focus.end(&[focus], focus);
                                });
                                textures.finish(&mut out);
                                assert_eq!(opened, fresh);
                            }
                            let stored = saved(&ctx).expect("the accepted Comments row opens its real reader");
                            let gap = stored.lock().unwrap().parent_gap.expect("measured opener gap");
                            assert!((gap - 120.0).abs() < 0.01);
                            let result = consume_back(bp, &ctx, app, false, scale);
                            assert!(matches!(result, Some(FriendOverflowBack::Collapsed(id)) if id == focus));
                            bp.focus.current = Some(focus);

                            let mut opened = false;
                            let mut actions = Vec::new();
                            let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                                s: scale, view, pad: 24.0, now: 1.0, x: false, y: false, lb: false, rb: false,
                                lt: false, rt: false, start: false, stick_scroll: if manual { 12.0 } else { 0.0 } };
                            let mut out = ctx.run_ui(input.clone(), |ui| {
                                ui.set_clip_rect(clip);
                                bp.focus.begin(ui, None, false);
                                let _ = retire_elsewhere(bp, ui, &mut f);
                                let rect = Rect::from_min_size(pos2(24.0, clip.top() + original_gap + reflow),
                                    vec2(320.0, 1.0));
                                let snapshot = if stale { origin.snapshot.wrapping_add(1) } else { origin.snapshot };
                                opened = opener(bp, ui, intent, snapshot, rect, clip, scale, true).1;
                                bp.focus.end(&[focus], focus);
                            });
                            textures.finish(&mut out);
                            assert!(!opened);
                            let scroll = *bp.scroller("page");
                            let adjustment = if manual || stale { 0.0 } else { reflow };
                            assert!((scroll.pos - original_pos - adjustment).abs() < 0.01);
                            assert!((scroll.target - scroll.pos).abs() < 0.01);
                            let slot = gap_key(&ctx, true);
                            assert!(ctx.data(|d| d.get_temp::<ReturnGap>(slot)).is_none());
                        });
                    }
                }
            });
        }
    }

    fn offline_reader_model(app_id: u32) -> GameDetailModel {
        GameDetailModel {
            app_id,
            name: "Synthetic game".into(),
            is_soundtrack: false,
            full_game: None,
            favorite: false,
            active_tab: DetailTab::Activity,
            primary_cta: super::super::PrimaryCtaKind::Play,
            exit_problem: None,
            cloud_status: String::new(),
            cloud_syncing: false,
            cloud_requires_attention: false,
            last_played: String::new(),
            last_played_unix: None,
            play_time: String::new(),
            compat_badge: super::super::DetailCompatBadge::Verified,
            compat_summary: String::new(),
            install_launch_preview: None,
            game_info_features: [false; 3],
            achievements_unlocked: 0,
            achievements_total: 0,
            achievements: Vec::new(),
            dlc_count: 0,
            collections: Vec::new(),
            category_badges: Vec::new(),
            friends_playing: Vec::new(),
            activities: Vec::new(),
            has_media_page: false,
            has_workshop_page: false,
            has_community_news_page: false,
            controller_summary: String::new(),
            developer_publisher: String::new(),
            game_info_summary: None,
        }
    }

    // Replay the root Back owner, screen retirement/preparation, normal Activity
    // draw (including its real opener and finish), and the root extent clamp.
    // The only injected edge is the physical controller confirmation bit.
    #[derive(Default)]
    struct LandingPaint {
        row: Option<Rect>, body: Option<Rect>, title: Option<f32>, painted_pos: f32,
        height: f32, enabled: bool, collapsed: Option<Id>, duplicate: bool,
        visible_focus: Option<Id>, action: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum LandingCase { Resize, Scale, Dpr, Unchanged, Revision, Missing, Language, Visit }

    #[inline(never)]
    fn landing_frame(ctx: &Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut SteamApp, bp: &mut BigPicture, model: &GameDetailModel, target: Id,
        size: egui::Vec2, scale: f32, dpr: f32, fresh_a: bool, back: bool) -> LandingPaint {
        use crate::bigpicture::steam_ui::detail;
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let view = screen.shrink2(vec2(0.0, 32.0));
        let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
        let mut input = RawInput { screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default() };
        let vp = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        vp.focused = Some(true);
        vp.native_pixels_per_point = Some(dpr);
        if back {
            input.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        }
        let mut sample = LandingPaint::default();
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            ui.set_clip_rect(view);
            let mut press = fresh_a;
            if back {
                if let Some(FriendOverflowBack::Collapsed(id)) =
                    detail::consume_friend_overflow_back(bp, ctx, app, true, scale) {
                    sample.collapsed = Some(id);
                    bp.focus.current = Some(id);
                    bp.focus.by_pointer = false;
                    press = false; // same batch as B: root never forwards A to the parent
                    sample.duplicate = matches!(detail::consume_friend_overflow_back(bp, ctx, app, true, scale),
                        Some(FriendOverflowBack::Duplicate));
                }
            }
            bp.recording_fresh_a = press;
            bp.focus.begin(ui, None, press);
            let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(), s: scale, view,
                pad: 24.0, now, x: false, y: false, lb: false, rb: false, lt: false, rt: false,
                start: false, stick_scroll: 0.0 };
            let pos = bp.scroller("page").pos;
            sample.painted_pos = detail::retire_status_reader_elsewhere(bp, ui, &mut f)
                .unwrap_or_else(|| detail::prepare_detail_tab_resume(bp, ui, &mut f, pos));
            sample.enabled = ui.is_enabled();
            let (height, action) = detail::draw(bp, ui, &mut f, view.top() - sample.painted_pos, model);
            sample.height = height;
            sample.action = action.is_some();
            if let Some(g) = detail::resume_geometry(bp, ctx, model.app_id, DetailTab::Activity) {
                sample.body = Some(g.body);
                sample.title = Some(g.title);
            }
            bp.focus.end(&[DetailTab::Activity.id()], DetailTab::Activity.id());
            if bp.focus.current == Some(target) {
                sample.row = bp.focus.focused().map(|(r, _)| r);
            }
            sample.visible_focus = bp.focus.reader_visible_focus(ctx);
            if saved(ctx).is_none() && !detail::detail_tab_transition_frame(bp, ctx) {
                bp.scroller("page").clamp(height, view.height());
            }
        });
        textures.finish(&mut out);
        sample
    }

    // Use only the synthetic detail feed and in-memory command sink. A long
    // leading status changes the actual measured row when the viewport narrows.
    #[inline(never)]
    fn replay_landing_case(case: LandingCase) {
        use crate::bigpicture::steam_ui::detail;
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        with_reader_env(&ctx, 42, |app, bp, mut origin, _| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            let actor = origin.target.actor;
            let post = AppUserNewsEvent { actor, app_id: 42, time: 101,
                kind: model::detail_social::AppUserNewsKind::UserStatus("Same-language wrapping status. ".repeat(36)) };
            let publish = |state: &mut client::State, rows| {
                let Some(client::Command::LoadAppUserNews { read, .. }) = state.refresh_app_user_news(42, origin.nav.language)
                    else { panic!("expected synthetic detail ticket"); };
                state.apply(&client::Event::DetailUserNews { read, result: Ok(rows) });
            };
            let mut feed = vec![post.clone()];
            for index in 0..12 {
                feed.push(AppUserNewsEvent { actor, app_id: 42, time: 80 - index,
                    kind: model::detail_social::AppUserNewsKind::UserStatus(format!("Offline trailing post {index}")) });
            }
            publish(&mut app.state, feed.clone());
            origin.target = DetailActivityTarget::from_event(&post);
            origin.snapshot = DetailFriendThreadVisit::source_revision(&app.state, origin.source(&app.state).unwrap(), origin.nav.language).unwrap();
            let target = origin.focus();
            let tab = DetailTab::Activity.id();
            let old = vec2(720.0, 820.0);
            let (size, scale, dpr) = match case {
                LandingCase::Unchanged => (old, 1.0, 1.0),
                LandingCase::Scale => (old, 1.15, 1.0),
                LandingCase::Dpr => (old, 1.0, 1.25),
                _ => (vec2(530.0, 780.0), 1.0, 1.0),
            };
            let model = offline_reader_model(42);
            bp.focus.current = Some(target);
            bp.focus.by_pointer = false;
            let mut paint = |bp: &mut BigPicture, app: &mut SteamApp, size, s, d, fresh, back| {
                landing_frame(&ctx, &mut textures, app, bp, &model, target, size, s, d, fresh, back)
            };
            let seed = paint(bp, app, old, 1.0, 1.0, false, false);
            let title = seed.title.expect("normal Activity registered its actual tab geometry");
            let scroll = bp.scroller("page");
            scroll.pos = (title - 80.0).max(0.0); scroll.target = scroll.pos;
            let marked = paint(bp, app, old, 1.0, 1.0, false, false);
            let key = detail::resume_slot(&ctx);
            let old_memory = ctx.data(|d| d.get_temp::<detail::DetailTabResume>(key)).expect("normal Activity wrote tab memory");
            assert!(old_memory.points[DetailTab::Activity.index()].is_some());
            let p = marked.painted_pos + marked.row.unwrap().top() - marked.body.unwrap().top() - 180.0;
            let scroll = bp.scroller("page");
            scroll.pos = p; scroll.target = p;
            scroll.clamp(marked.height, old.y - 64.0);
            let neutral = paint(bp, app, old, 1.0, 1.0, false, false);
            assert_eq!(neutral.visible_focus, Some(target), "the original row really fits");
            let original_gap = neutral.row.unwrap().top() - neutral.body.unwrap().top();
            assert!(original_gap > 0.0);
            paint(bp, app, old, 1.0, 1.0, true, false);
            let reader = saved(&ctx).expect("real controller A opened the actual Comments row");
            {
                let mut reader = reader.lock().unwrap();
                assert_eq!(reader.origin.snapshot, origin.snapshot);
                assert!((reader.parent_gap.unwrap() - original_gap).abs() < 0.51);
                reader.test_access = Some(true);
                reader.stage = Stage::Ready;
                reader.rows.push(FriendThreadComment { id: 11, author: actor, timestamp: 101,
                    text: "offline reply".into() });
            }
            paint(bp, app, old, 1.0, 1.0, false, false);
            assert!(saved(&ctx).is_some());
            let old_language = client::ipc::preferred_steam_ui_language();
            match case {
                LandingCase::Revision => publish(&mut app.state, feed),
                LandingCase::Missing => publish(&mut app.state, vec![]),
                LandingCase::Language => { client::ipc::set_preferred_steam_ui_language(Some("german")); }
                LandingCase::Visit => {
                    bp.open(Page::Game(43), 1.5); bp.open(Page::Game(42), 1.75);
                    bp.steam_detail_tab = DetailTab::Activity;
                }
                _ => {}
            }
            let first = paint(bp, app, size, scale, dpr, true, true);
            let first_scroll = *bp.scroller("page");
            assert!(saved(&ctx).is_none() && !first.action, "{case:?}: no A escaped to parent");
            if matches!(case, LandingCase::Revision | LandingCase::Missing | LandingCase::Language | LandingCase::Visit) {
                assert_ne!(first.collapsed, Some(target));
                assert_eq!(bp.focus.current, Some(tab), "{case:?}: unsafe row never owns landing");
                let next = paint(bp, app, size, scale, dpr, false, false);
                assert_eq!(bp.focus.current, Some(tab));
                assert!(saved(&ctx).is_none() && !next.action);
                client::ipc::set_preferred_steam_ui_language(old_language);
                return;
            }
            assert_eq!(first.collapsed, Some(target), "{case:?}");
            assert!(first.enabled && first.duplicate && bp.focus.current == Some(target));
            let body = first.body.expect("first parent actually painted");
            let row = first.row.expect("first parent registered the original Comments row");
            let gap = row.top() - body.top();
            let wanted = (original_gap * scale).clamp(0.0, (body.height() - row.height()).max(0.0));
            let expected = (first.painted_pos + gap - wanted).clamp(0.0, (first.height - size.y + 64.0).max(0.0));
            assert!((first_scroll.pos - expected).abs() < 0.51 && first_scroll.target == first_scroll.pos, "{case:?}");
            if case == LandingCase::Resize { assert!((first_scroll.pos - first.painted_pos).abs() > 1.0, "actual rewrap moved row"); }
            let gap_key = gap_key(&ctx, true);
            assert!(ctx.data(|d| d.get_temp::<ReturnGap>(gap_key)).is_none(), "consumed once");
            let next = paint(bp, app, size, scale, dpr, false, false);
            assert_eq!(next.visible_focus, Some(target), "{case:?}: neutral repaint restored real hit");
            assert!(next.body.unwrap().contains_rect(detail_secondary_hit_rect(next.row.unwrap())));
            assert!(((next.row.unwrap().top() - next.body.unwrap().top()) - (gap - expected + first.painted_pos)).abs() < 0.51);
            assert_eq!(bp.scroller("page").pos, first_scroll.pos, "no second correction");
            paint(bp, app, size, scale, dpr, true, false);
            assert!(saved(&ctx).is_some(), "{case:?}: fresh A after neutral reopened the reader");
        });
    }

    #[test]
    fn w53_m39z_reader_back_on_first_changed_activity_shape() {
        const CHILD: &str = "AURORA_M39Z_OFFLINE_READER_CHILD";
        const DONE: &str = "M39Z_READER_REPLAY_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_m39z_reader_back_on_first_changed_activity_shape");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                "--skip", "--no-auto-login"]).env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1")
                .env_remove("AURORA_ODIN_SESSION").env_remove("AURORA_SWAY_PID").env_remove("SWAYSOCK");
            for key in ["HOME","USERPROFILE","APPDATA","LOCALAPPDATA","XDG_CONFIG_HOME","XDG_DATA_HOME",
                "XDG_CACHE_HOME","STEAM_ROOT","TMP","TEMP","TMPDIR"] { child.env(key, home.path()); }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap()
            .expect("all three offline startup flags required");
        store::disable_for_preview().unwrap();
        crate::builtin::with_language(i18n::Lang::English, || {
            for case in [LandingCase::Resize, LandingCase::Scale, LandingCase::Dpr, LandingCase::Unchanged,
                LandingCase::Revision, LandingCase::Missing, LandingCase::Language, LandingCase::Visit] {
                replay_landing_case(case);
            }
        });
        println!("{DONE}");
    }

    #[test]
    fn w53_detail_thread_return_uses_open_scale_after_live_reader_frames() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let clip = view.with_min_y(80.0);
        for (open_scale, read_scale) in [(1.0_f32, 1.42_f32), (1.0, 1.5), (1.42, 1.0), (1.5, 1.0)] {
            // Cover normal B, readback retiring the original row, and a
            // different game or new visit to the same game.
            for exit in 0..4 {
                let ctx = Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                with_reader_env(&ctx, 42, |app, bp, origin, _| {
                    let intent = DetailNavIntent { scope: origin.nav,
                        target: DetailNavTarget::Comments(origin.target) };
                    let focus = origin.focus();
                    let tab = DetailTab::Activity.id();
                    bp.scroller("page").pos = 640.0 * open_scale;
                    bp.scroller("page").target = 680.0 * open_scale;

                    let input = |scale, time| {
                        let mut input = RawInput { screen_rect: Some(view), focused: true, time: Some(time),
                            ..Default::default() };
                        let vp = input.viewports.entry(egui::ViewportId::ROOT).or_default();
                        vp.focused = Some(true);
                        vp.native_pixels_per_point = Some(scale);
                        input
                    };
                    for (turn, fresh) in [false, true].into_iter().enumerate() {
                        let mut opened = false;
                        let mut actions = Vec::new();
                        let f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                            s: open_scale, view, pad: 24.0, now: turn as f64 * 0.1, x: false, y: false,
                            lb: false, rb: false, lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        let mut out = ctx.run_ui(input(open_scale, f.now), |ui| {
                            ui.set_clip_rect(clip);
                            bp.focus.current = Some(focus);
                            bp.focus.by_pointer = false;
                            bp.recording_fresh_a = fresh;
                            bp.focus.begin(ui, None, fresh);
                            let rect = Rect::from_min_size(pos2(24.0, clip.top() + 120.0 * open_scale),
                                vec2(320.0, 1.0));
                            opened = opener(bp, ui, intent, origin.snapshot, rect, clip, open_scale, true).1;
                            if opened { open(bp, ui, &f, origin.nav, origin.target, origin.snapshot); }
                            bp.focus.end(&[focus], focus);
                        });
                        textures.finish(&mut out);
                        assert_eq!(opened, fresh);
                    }
                    let stored = saved(&ctx).expect("real Comments opener installs reader");
                    {
                        let mut reader = stored.lock().unwrap();
                        // Supply only the same synthetic access witness used by
                        // the other reader tests. The scoped visit, rendering,
                        // owner gates and retirement are the production path.
                        reader.test_access = Some(true);
                        reader.stage = Stage::Ready;
                        reader.rows.push(FriendThreadComment {
                            id: 11, author: origin.target.actor, timestamp: 101, text: "synthetic reply".into(),
                        });
                    }
                    let mut actions = Vec::new();
                    let f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                        s: read_scale, view, pad: 24.0, now: 1.0, x: false, y: false,
                        lb: false, rb: false, lt: false, rt: false, start: false, stick_scroll: 0.0 };
                    // A local presentation fixture: don't request achievements,
                    // store art or other account data from the normal model builder.
                    let model = offline_reader_model(origin.nav.app);
                    let mut painted = false;
                    let mut out = ctx.run_ui(input(read_scale, f.now), |ui| {
                        bp.focus.begin(ui, None, false);
                        painted = page(bp, ui, &f, view.top(), &model).is_some();
                    });
                    textures.finish(&mut out);
                    assert!(painted);
                    assert_eq!(stored.lock().unwrap().scale, read_scale, "verified reader frame changed scale");
                    assert!((stored.lock().unwrap().parent_gap.unwrap() - 120.0).abs() < 0.01);

                    if exit == 0 {
                        let result = consume_back(bp, &ctx, app, false, read_scale);
                        assert!(matches!(result, Some(FriendOverflowBack::Collapsed(id)) if id == focus));
                        let restored = *bp.scroller("page");
                        assert!((restored.pos - 640.0 * read_scale).abs() < 0.01);
                        assert!((restored.target - 680.0 * read_scale).abs() < 0.01);
                        bp.focus.current = Some(focus);
                        let mut out = ctx.run_ui(input(read_scale, 2.0), |ui| {
                            ui.set_clip_rect(clip);
                            bp.focus.begin(ui, None, false);
                            let rect = Rect::from_min_size(pos2(24.0, clip.top() + 120.0 * read_scale + 48.0),
                                vec2(320.0, 1.0));
                            let _ = opener(bp, ui, intent, origin.snapshot, rect, clip, read_scale, true);
                            bp.focus.end(&[focus], focus);
                        });
                        textures.finish(&mut out);
                        let corrected = *bp.scroller("page");
                        assert!((corrected.pos - (640.0 * read_scale + 48.0)).abs() < 0.01);
                        assert_eq!(corrected.target, corrected.pos);
                    } else {
                        if exit == 1 {
                            let Some(client::Command::LoadAppUserNews { read, .. }) =
                                app.state.refresh_app_user_news(origin.nav.app, origin.nav.language)
                            else { panic!("replacement detail feed ticket"); };
                            app.state.apply(&client::Event::DetailUserNews { read, result: Ok(vec![]) });
                        } else {
                            bp.open(Page::Game(43), 1.5);
                            if exit == 3 { bp.open(Page::Game(origin.nav.app), 1.75); }
                            bp.steam_detail_tab = DetailTab::Activity;
                            bp.scroller("page").pos = 91.0;
                            bp.scroller("page").target = 113.0;
                        }
                        let mut actions = Vec::new();
                        let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                            s: read_scale, view, pad: 24.0, now: 2.0, x: false, y: false,
                            lb: false, rb: false, lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        let mut retired = None;
                        let mut out = ctx.run_ui(input(read_scale, f.now), |ui| {
                            retired = retire_elsewhere(bp, ui, &mut f);
                        });
                        textures.finish(&mut out);
                        let restored = bp.scroller("page");
                        if exit == 1 {
                            assert!(retired.is_some());
                            assert!((restored.pos - 640.0 * read_scale).abs() < 0.01);
                            assert!((restored.target - 680.0 * read_scale).abs() < 0.01);
                            restored.clamp(950.0 * read_scale, 300.0 * read_scale);
                            assert!((restored.pos - 640.0 * read_scale).abs() < 0.01);
                            assert!((restored.target - 650.0 * read_scale).abs() < 0.01);
                            assert_eq!(bp.focus.current, Some(tab));
                        } else {
                            assert!(retired.is_none());
                            assert_eq!((restored.pos, restored.target), (91.0, 113.0));
                        }
                    }
                    assert!(saved(&ctx).is_none());
                });
            }
        }
    }

    #[test]
    fn w53_detail_thread_visibility_gap_keeps_only_local_draft_for_verified_retry() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42, 1.5] {
                    let ctx = Context::default();
                    with_reader_env(&ctx, 42, |app, bp, origin, _| {
                        let draft = "本地草稿 · local draft";
                        let (stored, cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                        let mut reader = stored.lock().unwrap();
                        reader.stage = Stage::LoadingOlder;
                        let scroll = bp.scroller("page");
                        scroll.pos = 110.0 * scale;
                        scroll.target = scroll.pos;
                        // This is the branch taken after the real visible lease
                        // refuses renewal but the source is still current. No
                        // engine/network request is needed to exercise the branch.
                        reader.lose_visibility(Stage::Unknown, *scroll);
                        let saved = reader.suspended.as_ref().expect("same-source unsent draft");
                        assert_eq!(saved.text, draft);
                        assert_eq!(saved.cursor, cursor);
                        assert_eq!(saved.scroll.0.pos, scroll.pos);
                        assert_eq!(saved.scroll.1, scale);
                        assert!(reader.actions.draft.is_empty() && reader.access.is_none() && reader.pending.is_none());
                        assert_eq!(reader.stage, Stage::Unknown);
                        assert!(!may_restore_suspended_reply(Some(true), false, false));
                        assert!(!may_restore_suspended_reply(Some(true), true, true));
                        assert!(may_restore_suspended_reply(Some(true), true, false));
                        reader.lose_visibility(Stage::Unavailable, *scroll);
                        assert!(reader.suspended.is_none());

                        reader.stage = Stage::LoadingOlder;
                        reader.actions.draft = draft.into();
                        reader.actions.sending = true;
                        reader.lose_visibility(Stage::Unknown, *scroll);
                        assert!(reader.suspended.is_none() && reader.actions.draft.is_empty());
                    });
                }
            });
        }
    }

    #[test]
    fn w53_detail_thread_retire_elsewhere_holds_only_focus_only_blurred_editor() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let draft = "本地草稿 reply draft";
        for scale in [1.0_f32, 1.42, 1.5] {
            retire_phase(if scale == 1.0 { b"m38g scale/100\n" }
                else if scale == 1.42 { b"m38g scale/142\n" } else { b"m38g scale/150\n" });
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            retire_phase(b"m38g env/enter\n");
            // The real large host and second page are now independently pinned
            // before replay. No boxed by-value host return or page return slots.
            let saved = ReaderHostLocale::capture();
            retire_phase(b"m38g app/new\n");
            m39m_with_reader_fixture(
                || {
                    retire_phase(b"m39b host/enter\n");
                    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                    retire_phase(b"m39b kittest/ready\n");
                    SteamApp::new(&cc, None)
                },
                |app| {
                    // Keep the established marker for the now pinned host.
                    retire_phase(b"m39b host/boxed\n");
                    retire_phase(b"m38g app/ready\n");
                    let seed = seed_reader_host::<true>(app, saved, 42);
                    retire_phase(b"m38g second-page/new\n");
                    m39m_with_reader_fixture(BigPicture::default, |bp| {
                        let (origin, family) = seed_reader_page::<true>(app, bp, 42, seed);
                        retire_phase(b"m38g replay/enter\n");
                        replay(&ctx, &mut textures, bp, app, origin, family, scale, view, draft);
                        // The next scale (or done) is after both fixture drops.
                        retire_phase(b"m38g fixtures/drop\n");
                    });
                },
            );
        }
        retire_phase(b"m38g done\n");

        // Borrow both completed fixtures, preserving the nine-frame replay.
        #[inline(never)]
        fn replay(
            ctx: &Context, textures: &mut crate::test_textures::FrameTextures,
            bp: &mut BigPicture, app: &mut SteamApp, origin: Origin, family: u64,
            scale: f32, view: Rect, draft: &str,
        ) {
            let run_retire = |ctx: &Context,
                              textures: &mut crate::test_textures::FrameTextures,
                              bp: &mut BigPicture,
                              app: &mut SteamApp,
                              focused: bool,
                              minimized: bool,
                              now: f64| -> Option<f32> {
                let mut input = RawInput {
                    screen_rect: Some(view),
                    time: Some(now),
                    focused,
                    ..Default::default()
                };
                let vp = input.viewports.entry(egui::ViewportId::ROOT).or_default();
                vp.native_pixels_per_point = Some(scale);
                vp.focused = Some(focused);
                vp.minimized = Some(minimized);
                let mut retired = None;
                let mut out = ctx.run_ui(input, |ui| {
                    let mut actions = Vec::new();
                    let mut f = Frame {
                        app,
                        actions: &mut actions,
                        t: ui::Theme::default(),
                        s: scale,
                        view,
                        pad: 24.0,
                        now,
                        x: false,
                        y: false,
                        lt: false,
                        rt: false,
                        lb: false,
                        rb: false,
                        start: false,
                        stick_scroll: 0.0,
                    };
                    retire_phase(b"m38g retire/enter\n");
                    retired = retire_elsewhere(bp, ui, &mut f);
                    retire_phase(b"m38g retire/returned\n");
                });
                textures.finish(&mut out);
                retire_phase(b"m38g frame/consumed\n");
                retired
            };

            // 1. Focused editor -> focus_only_blur holds editor/draft/cursor while retiring ParkedReply -> refocus keeps draft/cursor.
            let (stored, expected_cursor) = install_synthetic_reader(ctx, app, origin, scale, draft, true, true);
            retire_phase(b"m38g frame/1\n");
            assert!(run_retire(ctx, textures, bp, app, true, false, 1.0).is_none());
            assert!(saved(ctx).is_some());

            put_parked(ctx, ParkedReply {
                origin,
                family,
                text: "parked draft".into(),
                cursor: expected_cursor,
                pos: 24.0,
                target: 24.0,
                scale,
            });
            retire_phase(b"m38g frame/2\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 2.0).is_none());
            assert!(saved(ctx).is_some(), "focus_only_blur must hold active detail editor at scale={scale}");
            assert!(take_parked(ctx, origin, Some(family)).is_none(), "ParkedReply must still retire on blur");
            {
                let reader = stored.lock().unwrap();
                assert!(reader.actions.editor.is_some());
                assert_eq!(reader.actions.draft, draft);
                assert_eq!(reader.actions.cursor, expected_cursor);
                assert!(!reader.actions.sending && reader.actions.pending.is_none() && reader.intent.is_none(),
                    "losing focus must not submit the draft");
            }
            // Refocus back to window: draft and cursor remain intact.
            retire_phase(b"m38g frame/3\n");
            assert!(run_retire(ctx, textures, bp, app, true, false, 3.0).is_none());
            assert!(saved(ctx).is_some());
            {
                let reader = stored.lock().unwrap();
                assert!(reader.actions.editor.is_some());
                assert_eq!(reader.actions.draft, draft);
                assert_eq!(reader.actions.cursor, expected_cursor);
                assert!(!reader.actions.sending && reader.actions.pending.is_none() && reader.intent.is_none(),
                    "regaining focus must not submit the draft");
            }

            // 2. Minimized while editing -> retires immediately and clears draft.
            retire_phase(b"m38g frame/4\n");
            assert!(run_retire(ctx, textures, bp, app, false, true, 4.0).is_some());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());

            // 3. Lost access while focus_only_blur -> retires immediately.
            let (stored, _) = install_synthetic_reader(ctx, app, origin, scale, draft, true, false);
            retire_phase(b"m38g frame/5\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 5.0).is_some());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());

            // 4. Non-editing blur -> retires immediately.
            let (stored, _) = install_synthetic_reader(ctx, app, origin, scale, draft, false, true);
            retire_phase(b"m38g frame/6\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 6.0).is_some());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());

            // 5. Popup occlusion (QAM) while blurred editor -> retires immediately.
            let (stored, _) = install_synthetic_reader(ctx, app, origin, scale, draft, true, true);
            retire_phase(b"m38g qam/open\n");
            bp.open_quick_access(ctx, crate::bigpicture::quick_access::Section::System, 7.0);
            retire_phase(b"m38g qam/opened\n");
            assert!(bp.quick_access.is_some(), "the observed blur is actually occluded by QAM");
            retire_phase(b"m38g frame/7\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 7.0).is_some());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());
            retire_phase(b"m38g qam/clear\n");
            clear_qam(bp);
            retire_phase(b"m38g qam/cleared\n");

            // 6. Tab switch while blurred editor -> retires immediately.
            let (stored, _) = install_synthetic_reader(ctx, app, origin, scale, draft, true, true);
            bp.steam_detail_tab = DetailTab::GameInfo;
            retire_phase(b"m38g frame/8\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 8.0).is_some());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());
            bp.steam_detail_tab = DetailTab::Activity;

            // 7. Game switch while blurred editor -> retires immediately.
            let (stored, _) = install_synthetic_reader(ctx, app, origin, scale, draft, true, true);
            retire_phase(b"m38g game/switch\n");
            bp.open(Page::Game(99), 9.0);
            retire_phase(b"m38g frame/9\n");
            assert!(run_retire(ctx, textures, bp, app, false, false, 9.0).is_none());
            assert!(saved(ctx).is_none());
            assert!(stored.lock().unwrap().actions.draft.is_empty());
            retire_phase(b"m38g replay/drop\n");
        }

        // QuickAccess embeds the native panels by value. At opt-level 0 an
        // assignment can reserve an Option<QuickAccess> temporary even for
        // None. The slot must not be live while opening QAM or running egui.
        #[inline(never)]
        fn clear_qam(bp: &mut BigPicture) {
            bp.quick_access = None;
        }
    }


    #[test]
    fn m48p_deleted_status_and_app_switch_restore_only_ancestor_activity() {
        for scale in [1.0_f32, 1.5] {
            for deleted in [false, true] {
                let ctx = Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                with_reader_env(&ctx, 42, |app, bp, origin, _| {
                    let draft = "synthetic multiline draft\\nnot published";
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    app.client = client::Client::from_sender(tx);
                    let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, true, true);
                    let parent_key = bp.page_state_key();
                    let parent_scroll_key = format!("{parent_key}/page");
                    let old_focus = origin.screen().with(("thread-action-card", "reply"));
                    {
                        let mut reader = stored.lock().unwrap();
                        reader.parent_key = parent_key.clone();
                        reader.parent_scroll.pos = 108.0 * scale;
                        reader.parent_scroll.target = 120.0 * scale;
                        reader.last_focus = Some(old_focus);
                        assert!(current_source(&reader, app));
                    }
                    bp.focus.current = Some(old_focus);
                    bp.scroller("page").pos = 485.0 * scale;
                    bp.scroller("page").target = 495.0 * scale;
                    // The normal navigation path must save the actual old reader
                    // focus; do not inject the ancestor's memory after opening B.
                    bp.open(Page::Game(99), 2.0);
                    assert_eq!(bp.memory.get(&parent_key), Some(&old_focus));
                    assert!(bp.stack.contains(&Page::Game(42)));
                    let next_focus = Id::new("other-app-selection");
                    bp.focus.current = Some(next_focus);
                    bp.scroller("page").pos = 9.0;
                    bp.scroller("page").target = 19.0;
                    if deleted {
                        let Some(client::Command::LoadAppUserNews { read, .. }) =
                            app.state.refresh_app_user_news(42, origin.nav.language)
                        else { panic!("expected synthetic detail news refresh"); };
                        app.state.apply(&client::Event::DetailUserNews { read, result: Ok(vec![]) });
                        assert!(origin.source(&app.state).is_none());
                    }
                    let view = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0));
                    let mut raw = RawInput { screen_rect: Some(view), focused: true, time: Some(2.0),
                        ..Default::default() };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let mut actions = Vec::new();
                        let mut frame = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                            s: scale, view, pad: 24.0, now: 2.0, x: false, y: false, lb: false,
                            rb: false, lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        assert!(retire_elsewhere(bp, ui, &mut frame).is_none());
                        assert!(actions.is_empty());
                    });
                    textures.finish(&mut out);
                    assert!(saved(&ctx).is_none());
                    let final_reader = stored.lock().unwrap();
                    assert!(final_reader.actions.draft.is_empty() && final_reader.actions.editor.is_none());
                    assert!(!final_reader.actions.sending && final_reader.actions.pending.is_none());
                    let expected = if deleted { DetailTab::Activity.id() } else { origin.focus() };
                    assert_eq!(bp.memory.get(&parent_key), Some(&expected));
                    let parent = bp.scroll.get(&parent_scroll_key).unwrap();
                    assert_eq!((parent.pos, parent.target), (108.0 * scale, 120.0 * scale));
                    assert_eq!(bp.focus.current, Some(next_focus));
                    let next = bp.scroller("page");
                    assert_eq!((next.pos, next.target), (9.0, 19.0));
                    assert!(rx.try_recv().is_err());
                });
            }
        }
    }

    #[test]
    fn m43k_detail_editor_back_requires_current_escape_or_pad_edge() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (key, pad, expected) in [
            (None, false, None),
            (Some((true, false, egui::Modifiers::NONE)), false, Some(true)),
            (Some((true, true, egui::Modifiers::NONE)), false, None),
            (Some((false, false, egui::Modifiers::NONE)), false, None),
            (Some((true, false, egui::Modifiers::SHIFT)), false, None),
            (Some((true, true, egui::Modifiers::NONE)), true, Some(false)),
        ] {
            let events = key.into_iter().map(|(pressed,repeat,modifiers)| egui::Event::Key {
                key: egui::Key::Escape, physical_key: None, pressed, repeat, modifiers,
            }).collect();
            let mut presses = vec![(Press::Rt, false), (Press::B, true)];
            if pad { presses.push((Press::B, false)); }
            let mut seen = None;
            let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |_| {
                seen = editor_back_source(&ctx, &mut presses);
            });
            textures.finish(&mut out);
            assert_eq!(seen, expected, "key={key:?} pad={pad}");
            assert_eq!(presses.is_empty(), expected.is_none(), "a held B cannot expose the competing RT");
        }
    }

    #[test]
    fn w53_m42h_detail_reader_keeps_live_comment_on_reflow_and_editor_back() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        with_reader_env(&ctx, 42, |app, bp, origin, _| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            let (stored, _) = install_synthetic_reader(&ctx, app, origin, 1.0,
                "synthetic local reply", false, true);
            let model = offline_reader_model(42);
            let scope = origin.screen();
            let target = scope.with((42_u64, 0));
            let comment = |id, text: String| FriendThreadComment {
                id, author: 22, timestamp: id as u32, text,
            };
            {
                let mut reader = stored.lock().unwrap();
                reader.rows = vec![comment(11, "Long earlier comment will wrap. ".repeat(32)),
                    comment(42, "source comment label".into()),
                    comment(51, "Only trailing space below the comment. ".repeat(40))];
                reader.revision += 1;
            }
            let mut frame = |app: &mut SteamApp, bp: &mut BigPicture, w, s, press: Option<Press>,
                             open: bool, probe: bool| {
                let view = Rect::from_min_size(pos2(0.0, 40.0), vec2(w, 440.0));
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut event = RawInput {screen_rect: Some(view), focused: true, time: Some(now),
                    ..Default::default()};
                event.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                let mut commands = Vec::new();
                let mut rect = None;
                let mut ran = false;
                let mut duplicate_back = None;
                let mut out = ctx.run_ui(event, |ui| {
                    ui.set_clip_rect(view);
                    if probe { bp.focus.current = Some(target); }
                    bp.recording_fresh_a = false;
                    bp.focus.begin(ui, None, false);
                    if !open && let Some(press) = press {
                        capture_editor(bp, &ctx, app, &mut vec![(press,false)], true);
                    }
                    let f = Frame {app, actions: &mut commands, t: ui::Theme::default(), s, view,
                        pad: 24.0, now, x:false, y:false, lb:false, rb:false, lt:false, rt:false,
                        start:false, stick_scroll:0.0};
                    let top = view.top() - bp.scroller("page").pos;
                    ran = page(bp,ui,&f,top,&model).is_some();
                    if !open && matches!(press, Some(Press::B)) {
                        duplicate_back = Some(matches!(consume_back(bp, &ctx, f.app, false, s),
                            Some(FriendOverflowBack::Duplicate)));
                    }
                    if probe { rect = bp.focus.focused().map(|(r,_)| r); }
                    if open {
                        let mut reader = stored.lock().unwrap();
                        reader.action_choice(Choice::Edit,bp,&f,&ctx);
                        drop(reader);
                        if let Some(press) = press {
                            // Delayed delivery of the opening batch is not a new editor edge.
                            capture_editor(bp, &ctx, f.app, &mut vec![(press,false)], true);
                        }
                    }
                });
                textures.finish(&mut out);
                assert!(ran, "retained real reader must own the detail view");
                assert_ne!(duplicate_back, Some(false), "a redispatched editor B must not pop the reader");
                assert!(commands.is_empty(), "paint and local editor must not emit commands");
                rect.map(|r|r.top()-view.top())
            };
            let offset=frame(app,bp,770.0,1.0,None,false,true).expect("real comment stop");
            {
                let scroll = bp.scroller("page");
                scroll.pos = offset-18.0;
                scroll.target = scroll.pos;
            }
            let gap=frame(app,bp,770.0,1.0,None,false,true).unwrap();
            assert!((gap-18.0).abs()<0.1);
            assert_eq!(stored.lock().unwrap().reading_anchor.unwrap().comment,42);

            // An older receipt appends only. It cannot move the reading point.
            {
                let mut reader=stored.lock().unwrap();
                reader.rows.push(comment(93,"loaded older comment".into()));
                reader.revision+=1;
            }
            let earlier=frame(app,bp,770.0,1.0,None,false,true).unwrap();
            assert!((earlier-gap).abs()<0.1);
            // Open and close the actual local editor (synthetic controller B).
            frame(app,bp,770.0,1.0,None,true,false);
            assert!(editor_open(&ctx));
            frame(app,bp,435.0,1.42,Some(Press::B),false,false);
            assert!(!editor_open(&ctx));
            assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "reply"))));
            assert_eq!(stored.lock().unwrap().actions.draft, "synthetic local reply");
            assert!(owns_page(bp,&ctx), "one fresh B closes only the editor");
            {
                let mut reader=stored.lock().unwrap();
                reader.rows.insert(0,comment(81,"new comment arrives above the source".into()));
                reader.revision+=1;
            }
            let restored = frame(app,bp,435.0,1.42,None,false,true).unwrap();
            let repeated = frame(app,bp,435.0,1.42,None,false,true).unwrap();
            assert!((restored-gap*1.42).abs()<0.1, "first resumed paint: {restored}");
            assert!((repeated-restored).abs()<0.1, "no second correction");
            assert_eq!(stored.lock().unwrap().reading_anchor.unwrap().comment,42);

            // New visit to the editor, not a settling frame for the original B above.
            frame(app,bp,435.0,1.42,Some(Press::B),true,false);
            frame(app,bp,435.0,1.42,None,false,false);
            assert!(editor_open(&ctx), "the previous opening-frame B is never replayed");
            frame(app,bp,435.0,1.42,Some(Press::B),false,false);
            assert!(!editor_open(&ctx));
            assert_eq!(bp.focus.current, Some(scope.with(("thread-action-card", "reply"))));
            {
                let reader = stored.lock().unwrap();
                assert_eq!(reader.actions.draft, "synthetic local reply");
                assert!(!reader.actions.sending && !reader.has_offer() && !reader.has_pending());
            }
            let back=consume_back(bp,&ctx,app,false,1.42);
            assert!(matches!(back,Some(FriendOverflowBack::Collapsed(id)) if id==origin.focus()));
            assert!(rx.try_recv().is_err(), "no comment was posted or read from a real service");
        });
    }

    #[test]
    fn w53_thread_review_cancel_and_back_preserve_unsent_draft_only_before_send() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let draft = "长回复草稿 typo check · review before send";
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            with_reader_env(&ctx, 42, |app, bp, origin, family| {
                let screen = origin.screen();

                let mut step_frame = |now: f64| {
                    let mut input = RawInput { screen_rect: Some(view), time: Some(now), focused: true, ..Default::default() };
                    let vp = input.viewports.entry(egui::ViewportId::ROOT).or_default();
                    vp.native_pixels_per_point = Some(scale);
                    vp.focused = Some(true);
                    let mut out = ctx.run_ui(input, |_| {});
                    textures.finish(&mut out);
                };

                // (A) offer.is_some() && !sending: B and Cancel both preserve draft & cursor and revoke offer; duplicate B hits BackFence.
                for (i, via_back) in [true, false].into_iter().enumerate() {
                    step_frame(1.0 + i as f64);
                    let (stored, expected_cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                    {
                        let mut r = stored.lock().unwrap();
                        r.actions.set_return(Choice::PrepareReply);
                        r.intent = Some(ActionIntent::Reply);
                        r.test_transient = (true, false);
                    }
                    let expected_focus = screen.with(("thread-action-card", "reply"));
                    if via_back {
                        let first = consume_back(bp, &ctx, app, false, scale);
                        assert!(matches!(first, Some(FriendOverflowBack::Collapsed(id)) if id == expected_focus));
                        let dup = consume_back(bp, &ctx, app, false, scale);
                        assert!(matches!(dup, Some(FriendOverflowBack::Duplicate)), "same-frame duplicate B must hit BackFence");
                    } else {
                        let mut actions = Vec::new();
                        let f = Frame {
                            app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                            view, pad: 24.0, now: 1.0 + i as f64, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0,
                        };
                        stored.lock().unwrap().action_choice(Choice::Cancel, bp, &f, &ctx);
                        assert_eq!(bp.focus.current, Some(expected_focus));
                    }
                    let r = stored.lock().unwrap();
                    assert_eq!(r.actions.draft, draft);
                    assert_eq!(r.actions.cursor, expected_cursor);
                    assert!(!r.has_offer() && !r.has_pending() && !r.actions.sending);
                    assert_eq!(r.intent, None);
                    assert_eq!(r.stage, Stage::Ready);
                }

                // (B) pending.is_some() && !sending: B and Cancel both preserve draft & cursor and revoke pending; duplicate B hits BackFence.
                for (i, via_back) in [true, false].into_iter().enumerate() {
                    step_frame(10.0 + i as f64);
                    let (stored, expected_cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                    {
                        let mut r = stored.lock().unwrap();
                        r.actions.set_return(Choice::PrepareReply);
                        r.intent = Some(ActionIntent::Reply);
                        r.test_transient = (false, true);
                    }
                    let expected_focus = screen.with(("thread-action-card", "reply"));
                    if via_back {
                        let first = consume_back(bp, &ctx, app, false, scale);
                        assert!(matches!(first, Some(FriendOverflowBack::Collapsed(id)) if id == expected_focus));
                        let dup = consume_back(bp, &ctx, app, false, scale);
                        assert!(matches!(dup, Some(FriendOverflowBack::Duplicate)));
                    } else {
                        let mut actions = Vec::new();
                        let f = Frame {
                            app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                            view, pad: 24.0, now: 10.0 + i as f64, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0,
                        };
                        stored.lock().unwrap().action_choice(Choice::Cancel, bp, &f, &ctx);
                        assert_eq!(bp.focus.current, Some(expected_focus));
                    }
                    let r = stored.lock().unwrap();
                    assert_eq!(r.actions.draft, draft);
                    assert_eq!(r.actions.cursor, expected_cursor);
                    assert!(!r.has_offer() && !r.has_pending() && !r.actions.sending);
                    assert_eq!(r.intent, None);
                    assert_eq!(r.stage, Stage::Ready);
                }

                // (C) Settled draft card: explicit Choice::Cancel discards draft; B still parks ParkedReply.
                step_frame(20.0);
                let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                {
                    let mut actions = Vec::new();
                    let f = Frame {
                        app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                        view, pad: 24.0, now: 20.0, x: false, y: false, lb: false, rb: false,
                        lt: false, rt: false, start: false, stick_scroll: 0.0,
                    };
                    stored.lock().unwrap().action_choice(Choice::Cancel, bp, &f, &ctx);
                }
                {
                    let r = stored.lock().unwrap();
                    assert!(r.actions.draft.is_empty());
                    assert!(r.actions.cursor.is_none());
                }

                step_frame(21.0);
                let (_, expected_cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                let parked_back = consume_back(bp, &ctx, app, false, scale);
                assert!(matches!(parked_back, Some(FriendOverflowBack::Collapsed(_))));
                let parked = take_parked(&ctx, origin, Some(family)).expect("settled draft B must park ParkedReply");
                assert_eq!(parked.text, draft);
                assert_eq!(parked.cursor, expected_cursor);

                // (D) sending == true: both Cancel and B take Stage::Unknown and clear draft.
                for (i, via_back) in [true, false].into_iter().enumerate() {
                    step_frame(30.0 + i as f64);
                    let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                    {
                        let mut r = stored.lock().unwrap();
                        r.actions.sending = true;
                        r.intent = Some(ActionIntent::Reply);
                        r.test_transient = (false, true);
                    }
                    let heading = screen.with("heading");
                    if via_back {
                        let res = consume_back(bp, &ctx, app, false, scale);
                        assert!(matches!(res, Some(FriendOverflowBack::Collapsed(id)) if id == heading));
                    } else {
                        let mut actions = Vec::new();
                        let f = Frame {
                            app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                            view, pad: 24.0, now: 30.0 + i as f64, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0,
                        };
                        stored.lock().unwrap().action_choice(Choice::Cancel, bp, &f, &ctx);
                        assert_eq!(bp.focus.current, Some(heading));
                    }
                    let r = stored.lock().unwrap();
                    assert_eq!(r.stage, Stage::Unknown);
                    assert!(r.actions.draft.is_empty());
                    assert!(r.actions.cursor.is_none());
                    assert!(r.rows.is_empty());
                    assert_eq!(r.actions.feedback, Some("Action unconfirmed. Reload before trying again."));
                }
                // (E) A reaction is independent of the local Reply draft. A pending
                // review cancels in place; an already-dispatched rating requires
                // a new read before either text or cursor is made editable again.
                for wanted in [true, false] {
                    for (i, (sending, via_back)) in [(false, true), (false, false), (true, true), (true, false)].into_iter().enumerate() {
                        let now = if wanted { 40.0 } else { 50.0 } + i as f64;
                        step_frame(now);
                        let (stored, cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                        {
                            let mut r = stored.lock().unwrap();
                            r.actions.set_return(Choice::PrepareRating(wanted));
                            r.actions.sending = sending;
                            r.actions.availability.1 = Some(FriendThreadRating { upvoted: !wanted, upvotes: 7 });
                            r.intent = Some(ActionIntent::Rating(wanted));
                            r.test_transient = (false, true);
                        }
                        if via_back {
                            assert!(matches!(consume_back(bp, &ctx, app, false, scale),
                                Some(FriendOverflowBack::Collapsed(_))));
                            assert!(matches!(consume_back(bp, &ctx, app, false, scale),
                                Some(FriendOverflowBack::Duplicate)));
                        } else {
                            let mut actions = Vec::new();
                            let f = Frame {
                                app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                                view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                                lt: false, rt: false, start: false, stick_scroll: 0.0,
                            };
                            stored.lock().unwrap().action_choice(Choice::Cancel, bp, &f, &ctx);
                            assert!(actions.is_empty(), "rating cancel is not another dispatch");
                        }
                        let r = stored.lock().unwrap();
                        assert!(r.intent.is_none() && !r.has_pending() && !r.has_offer() && !r.actions.sending);
                        if sending {
                            let saved = r.suspended.as_ref().expect("independent local Reply");
                            assert_eq!(saved.text, draft);
                            assert_eq!(saved.cursor, cursor);
                            assert!(r.actions.draft.is_empty() && r.actions.cursor.is_none());
                            assert!(r.rows.is_empty() && r.pending.is_none() && !r.access_current());
                            assert_eq!(r.stage, Stage::Unknown);
                        } else {
                            assert_eq!(r.actions.draft, draft);
                            assert_eq!(r.actions.cursor, cursor);
                            assert_eq!(r.stage, Stage::Ready);
                            assert!(r.suspended.is_none());
                        }
                    }

                    // Synthetic replies enter the same narrow result handlers
                    // as action_poll, without a network client or a send offer.
                    let (stored, cursor) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                    let mut r = stored.lock().unwrap();
                    r.intent = Some(ActionIntent::Rating(wanted));
                    assert!(!r.accept_confirmed_action(true, FriendThreadActionEffect::RatingChanged {
                        upvoted: !wanted, upvotes: 7,
                    }));
                    let receipt = FriendThreadActionEffect::RatingChanged { upvoted: wanted, upvotes: 8 };
                    assert!(r.accept_confirmed_action(true, receipt));
                    assert!(!r.accept_confirmed_action(true, receipt), "the same receipt is retired");
                    assert_eq!(r.actions.availability.1, Some(FriendThreadRating { upvoted: wanted, upvotes: 8 }));
                    assert_eq!(r.actions.draft, draft);
                    assert_eq!(r.actions.cursor, cursor);
                    assert!(r.suspended.is_none());

                    r.intent = Some(ActionIntent::Rating(wanted));
                    // action_poll has taken the pending token and sending bit
                    // when an unknown/mismatched response is classified.
                    r.finish_unconfirmed_publish(Some((Scroller::default(), scale)));
                    assert_eq!(r.suspended.as_ref().unwrap().text, draft);
                    assert_eq!(r.suspended.as_ref().unwrap().cursor, cursor);
                    assert_eq!(r.stage, Stage::Unknown);
                    assert!(!may_restore_suspended_reply(Some(true), false, false));
                    assert!(!may_restore_suspended_reply(Some(true), true, true));
                    assert!(!may_restore_suspended_reply(Some(false), true, false));
                    assert!(may_restore_suspended_reply(Some(true), true, false));
                    r.lose_visibility(Stage::Unavailable, Scroller::default());
                    assert!(r.suspended.is_none(), "different title/account must not retain the draft");
                }

                step_frame(60.0);
                let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                {
                    let mut r = stored.lock().unwrap();
                    r.origin.snapshot = r.origin.snapshot.wrapping_add(1);
                    r.actions.sending = true;
                    r.intent = Some(ActionIntent::Rating(true));
                    r.test_transient = (false, true);
                }
                assert!(matches!(consume_back(bp, &ctx, app, false, scale),
                    Some(FriendOverflowBack::Collapsed(_))));
                let r = stored.lock().unwrap();
                assert!(r.suspended.is_none() && r.actions.draft.is_empty(),
                    "a changed source may not park the draft on Back");

            });
        }
    }

    #[test]
    fn m52b_confirmed_or_uncertain_publish_feedback_survives_read_failure_only_in_its_reader() {
        let ctx = Context::default();
        with_reader_env(&ctx, 42, |app, bp, origin, _| {
            let draft = "synthetic reply; no actor or network";
            for scale in [1.0_f32, 1.42, 1.5] {
                let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                let mut reader = stored.lock().unwrap();
                reader.intent = Some(ActionIntent::Reply);
                let effect = FriendThreadActionEffect::ReplyPosted { comment_id: 91, total: 2 };
                assert!(!reader.accept_confirmed_action(false, effect));
                assert_eq!(reader.actions.draft, draft);
                assert!(reader.accept_confirmed_action(true, effect));
                assert!(!reader.accept_confirmed_action(true, effect), "same receipt cannot publish twice");
                assert_eq!(reader.actions.feedback, Some("Reply posted"));
                assert!(reader.actions.draft.is_empty() && reader.actions.cursor.is_none());
                // action_poll next enters the independent read and poll() may
                // classify Error/Changed; neither verdict reverses the publish.
                reader.fail(Stage::Error);
                assert_eq!(reader.actions.feedback, Some("Reply posted"));
                reader.fail(Stage::Changed);
                assert_eq!(reader.actions.feedback, Some("Reply posted"));
                reader.lose_visibility(Stage::Unknown, *bp.scroller("page"));
                assert_eq!(reader.actions.feedback, Some("Reply posted"));
                assert!(reader.rows.is_empty() && reader.access.is_none() && reader.pending.is_none());
                reader.fail(Stage::Unavailable);
                assert_eq!(reader.actions.feedback, None);
                drop(reader);

                let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                let mut reader = stored.lock().unwrap();
                reader.intent = Some(ActionIntent::Reply);
                reader.actions.sending = true;
                reader.lose_visibility(Stage::Unknown, *bp.scroller("page"));
                assert_eq!(reader.actions.feedback, Some("Action unconfirmed. Reload before trying again."));
                assert!(reader.actions.draft.is_empty() && reader.suspended.is_none());
                reader.lose_visibility(Stage::Unknown, *bp.scroller("page"));
                reader.fail(Stage::Error);
                assert_eq!(reader.actions.feedback, Some("Action unconfirmed. Reload before trying again."));
                assert!(!reader.accept_confirmed_action(true, effect), "retired send cannot donate a receipt");
                reader.fail(Stage::Unavailable);
                assert_eq!(reader.actions.feedback, None);
                drop(reader);

                let (stored, _) = install_synthetic_reader(&ctx, app, origin, scale, draft, false, true);
                let mut reader = stored.lock().unwrap();
                assert_eq!(reader.actions.feedback, None);
                reader.actions.feedback = Some("Review expired. Check the thread again.");
                reader.fail(Stage::Error);
                assert_eq!(reader.actions.feedback, None, "review is not a publish receipt");
            }
        });
    }

    #[test]
    fn m56k_activity_reloaded_post_keeps_its_own_receipt_back_and_reading_coordinate() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let owner = DetailNavScope {owner: 7, epoch: 3, app: 42, visit: 6,
            arrived: 0, tab: DetailTab::Activity, language: "english"};
        let target = DetailActivityTarget {actor: 8, event: Id::new("fake-post-a")};
        let a = Origin {nav: owner, target, login: 12, snapshot: 21, opened: 1};
        let b = Origin {target: DetailActivityTarget {event:Id::new("fake-post-b"), ..target},
            opened:2, ..a};
        let renewed = Origin {snapshot:22, opened:3, ..a};
        let later_visit = Origin {nav:DetailNavScope {visit:7,..owner}, opened:4, ..a};
        assert_ne!(a.focus(), b.focus());
        assert_ne!(a.screen(), renewed.screen());
        assert_ne!(a.screen(), later_visit.screen());
        assert!(!a.same_thread(b) && !a.same_thread(renewed) && !a.same_thread(later_visit));
        let home = Id::new(("synthetic-home-post-a", 21u64));
        let row = |id, text: &str| FriendThreadComment {id,author:8,timestamp:9,text:text.into()};
        let first = [row(7, "Long local reading post")];
        let receipt = [first[0].clone(),row(42,"Only the current comment")];
        assert!(can_append(&first,&receipt[1..]));
        assert!(!can_append(&first,&receipt));
        let restored_a = painter::history_receipt_focus(a.screen(),Stage::LoadingOlder,1,
            Stage::Ready,&receipt,true).unwrap();
        assert_eq!(restored_a,a.screen().with((42_u64,0)));
        let home_focus = painter::history_receipt_focus(home,Stage::LoadingOlder,1,
            Stage::Ready,&receipt,true).unwrap();
        assert_ne!(home_focus, restored_a);
        assert_eq!(painter::history_receipt_focus(b.screen(),Stage::LoadingOlder,1,
            Stage::Error,&receipt,true),Some(b.screen().with("heading")));
        // A late success after a reload cannot shift a different, non-history focus.
        assert_eq!(painter::history_receipt_focus(renewed.screen(),Stage::LoadingOlder,1,
            Stage::Ready,&receipt,false),None);
        assert_ne!(painter::history_receipt_focus(renewed.screen(),Stage::LoadingFirst,0,
            Stage::Ready,&receipt,true),Some(restored_a));
        let tab=DetailTab::Activity.id();
        let mut parent=Scroller::default();
        parent.pos=130.0; parent.target=144.0;
        let mut newer=Scroller::default();
        newer.pos=302.0; newer.target=314.0;
        let key="synthetic-detail-page";
        let scroll_key=format!("{key}/page");
        let b_focus=b.screen().with((42_u64,0));
        let mut memory=HashMap::from([(key.to_owned(),b_focus)]);
        let mut scroll=HashMap::from([(scroll_key.clone(),newer)]);
        // The hidden parent's memory was replaced by another post before A retired.
        repair_inactive_parent(&mut memory,&mut scroll,key,Some(restored_a),(parent,1.0),
            Some(a.focus()),tab);
        assert_eq!(memory.get(key),Some(&b_focus));
        assert_eq!((scroll[&scroll_key].pos,scroll[&scroll_key].target),(302.0,314.0));
        // B's actual retirement may restore a matching ancestor, but if its
        // source vanished it restores the Activity tab, not any other opener.
        repair_inactive_parent(&mut memory,&mut scroll,key,Some(b_focus),(newer,1.0),None,tab);
        assert_eq!(memory.get(key),Some(&tab));
        assert_eq!((scroll[&scroll_key].pos,scroll[&scroll_key].target),(302.0,314.0));
        let (restored,focus)=parent_view(Some((parent,1.0)),Some(1.5),Some(renewed.focus()),tab);
        assert_eq!(focus,a.focus());
        assert_eq!((restored.pos,restored.target),(195.0,216.0));
        // Real egui wrap measurement gives us a reflowed long-read row.
        let long="Synthetic long activity content. ".repeat(20);
        let mut bounds=Vec::new();
        for (width,scale) in [(400.0,1.0),(230.0,1.5)] {
            let mut output=ctx.run_ui(RawInput::default(),|ui| {
                let galley=ui.painter().layout(long.clone(),egui::FontId::proportional(22.0*scale),
                    egui::Color32::WHITE,width);
                bounds.push(Rect::from_min_size(pos2(0.0,55.0),galley.size()));
            });
            textures.finish(&mut output);
        }
        assert!(bounds[1].height()>bounds[0].height());
        let clip=Rect::from_min_size(pos2(0.0,40.0),vec2(240.0,200.0));
        let old=ReadingAnchor::observe(42,bounds[0],clip,0.0,0.0,1.0,10).unwrap();
        let moved=bounds[1].translate(vec2(0.0,45.0));
        let after_gap=ReadingAnchor::observe(42,moved,clip,0.0,0.0,1.5,12).unwrap();
        assert!(old.reflow(after_gap,moved,clip,false).is_none(),
            "late reading geometry cannot cross a retired/reloaded visit");
        assert!(old.reflow(after_gap,moved,clip,true).is_some(),
            "an explicit scoped editor return may reflow the same reading row");
        let other=ReadingAnchor::observe(43,moved,clip,0.0,0.0,1.5,11).unwrap();
        assert!(old.reflow(other,moved,clip,true).is_none());
        // A stale keyboard Back paired with controller confirmation must drain
        // the batch before the next post can accept an independent pad Back.
        let initial=egui::Event::Key {key:egui::Key::Escape,physical_key:None,
            pressed:true,repeat:false,modifiers:egui::Modifiers::NONE};
        let mut original=vec![(Press::B,true)];
        let mut output=ctx.run_ui(RawInput{events:vec![initial],..Default::default()},|_|{
            assert_eq!(editor_back_source(&ctx,&mut original),Some(true));
        });
        textures.finish(&mut output);
        let repeated=egui::Event::Key {key:egui::Key::Escape,physical_key:None,
            pressed:true,repeat:true,modifiers:egui::Modifiers::NONE};
        let mut presses=vec![(Press::A,false),(Press::B,true)];
        let mut output=ctx.run_ui(RawInput{events:vec![repeated],..Default::default()},|_|{
            assert_eq!(editor_back_source(&ctx,&mut presses),None);
        });
        textures.finish(&mut output);
        assert!(presses.is_empty());
        let mut fresh=vec![(Press::B,false)];
        let mut output=ctx.run_ui(RawInput::default(),|_|{
            assert_eq!(editor_back_source(&ctx,&mut fresh),Some(false));
        });
        textures.finish(&mut output);
    }
}
