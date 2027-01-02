//! Only the selected native Home status may own this reader and its page attempts.
use super::{BigPicture, Frame, Page, Tab, community_news::View, current_home_shared_post};
use super::super::steam_ui::home::{self, HomeActivityObject, HomeActivityTarget, HomeTab, status_thread};
use client::{FriendThreadActionPending, FriendThreadActionReply, HomeFriendThreadAccess,
    HomeFriendThreadPending, HomeFriendThreadReply, HomeFriendThreadVisit};
use client::feed::{FriendThreadActionEffect, FriendThreadIntent, FriendThreadRating};
use crate::app::SteamApp;
use crate::bigpicture::{focus::Scroller, input::Press, osk::ActivityCursor};
use crate::bigpicture::steam_ui::detail::{FriendOverflowBack, thread_action_card::{self as card, Actions, Choice}};
use client::feed::{FriendStatusThread, FriendThreadComment, FriendThreadCursor, FriendThreadReadError, FriendThreadView, Post, PostKind};
use egui::{Context, Id, Ui};
use std::{collections::HashSet, sync::{Arc, Mutex}, time::Duration};

use status_thread::{Action, Stage};

const MAX_COMMENTS: usize = 240;

pub(super) fn status_object(
    mut objects: Vec<HomeActivityObject>, state: &client::State, post: &Post,
    language: &str, event: Id, unique_event: bool,
) -> Vec<HomeActivityObject> {
    if unique_event && post.kind == PostKind::Status
        && HomeFriendThreadVisit::verified_home_family(state).is_some()
        && FriendStatusThread::from_current_home_activity(FriendThreadView {
            viewer: state.steam_id, login_generation: state.launch_epoch, link_generation: state.launch_epoch,
            access_generation: 1, reader_visit: 1, language: language.into(),
        }, state, post).is_some()
    {
        // These are display checks, not a read lease. The actual open
        // independently mints the visit from the selected current row.
        objects.push(HomeActivityObject {
            focus_id: home::status_thread_object(event),
            label: i18n::tr_dyn("Comments"),
            target: HomeActivityTarget::StatusThread,
        });
    }
    objects
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    owner: model::SteamId,
    event: Id,
    object: Id,
    launch: u64,
    login: u64,
    language: &'static str,
    reader_epoch: u64,
}

impl Origin {
    fn of_page(bp: &BigPicture) -> Option<Self> {
        let Page::CommunityNews(owner, View::Feed { event, origin, launch, login, language }) = bp.page()
            else { return None; };
        if origin != home::status_thread_object(event) { return None; }
        Some(Self { owner, event, object: origin, launch, login, language, reader_epoch: bp.page_focus_epoch })
    }

    fn source<'a>(self, bp: &BigPicture, app: &'a SteamApp) -> Option<&'a Post> {
        if !route_available(bp, app) || self.login != app.qam_identity_epochs().0
            || self.language != i18n::language().steam_name() || Self::of_page(bp) != Some(self)
        { return None; }
        current_home_shared_post(&app.state, self.owner, self.launch, self.language, self.event)
    }

    fn screen(self, viewport: egui::ViewportId) -> Id {
        Id::new(("native-status-thread",self.owner,self.event,self.object,self.launch,self.login,
            self.language,self.reader_epoch,viewport))
    }

    fn back_witness(self, ctx: &Context, valid: bool) {
        home::observe_friend_reader(ctx, self.owner, self.launch, self.login, self.language,
            self.event, self.object, self.reader_epoch, valid);
    }
}

#[derive(Clone, Copy, Default)]
struct HistoryReveal {
    armed: bool,
}

impl HistoryReveal {
    fn begin(older: bool) -> Self {
        Self { armed: older }
    }

    fn observe(&mut self, anchor_focused: bool, manual_scroll: bool) {
        // Once the reader takes over, a quiet later frame cannot re-arm this attempt.
        self.armed &= anchor_focused && !manual_scroll;
    }

    fn allows(self, previous: Stage, anchor_focused: bool) -> bool {
        anchor_focused && (previous != Stage::LoadingOlder || self.armed)
    }
}

fn manual_history_scroll(ui: &Ui, view: egui::Rect, stick_scroll: f32) -> bool {
    // The outer page accepts vertical stick input and vertical wheel input
    // over the reader; a consumed wheel or a wheel outside it does not count.
    stick_scroll != 0.0 || (!super::super::reader_frame_marked(ui.ctx(), "wheel")
        && ui.rect_contains_pointer(view) && ui.input(|i| i.smooth_scroll_delta.y != 0.0))
}

fn history_anchor_focused(bp: &BigPicture, screen: Id) -> bool {
    bp.focus.current == Some(status_thread::history_anchor(screen)) && bp.focus.last_dir.is_none()
}

fn apply_history_receipt_focus(
    bp: &mut BigPicture, ctx: &Context, screen: Id, before: (Stage, usize),
    stage: Stage, rows: &[FriendThreadComment], reveal: HistoryReveal,
) -> bool {
    let (previous, previous_count) = before;
    let anchor_focused = history_anchor_focused(bp, screen);
    let allowed = reveal.allows(previous, anchor_focused);
    let keep_reading = previous == Stage::LoadingOlder && anchor_focused
        && !allowed && stage.has_verified_content();
    if let Some(focus) = status_thread::history_receipt_focus(
        screen, previous, previous_count, stage, rows, allowed,
    ) {
        bp.focus.current = Some(focus);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        ctx.request_repaint();
    } else if !keep_reading {
        return false;
    }
    // A loading-frame edge must not activate a replacement Retry/Load Older control.
    bp.focus.take_press();
    bp.recording_fresh_a = false;
    keep_reading
}

fn settle_unrevealed_history_focus(bp: &mut BigPicture, screen: Id) {
    let anchor = status_thread::history_anchor(screen);
    if bp.focus.current == Some(anchor) && !bp.focus.exists(anchor) && !bp.focus.moved {
        // At the end of history there is no longer a Load Older control.
        // Reconcile with already-painted geometry here so ROOT does not
        // treat the fallback as a second request to reveal off-screen content.
        let _ = bp.focus.end(&[screen.with("heading")], anchor);
    }
}

struct Reader {
    origin: Origin,
    visit: HomeFriendThreadVisit,
    stage: Stage,
    rows: Vec<FriendThreadComment>,
    cursor: Option<FriendThreadCursor>,
    pending: Option<HomeFriendThreadPending>,
    pending_home_snapshot: Option<client::hub::HomeStatusSnapshot>,
    history_reveal: HistoryReveal,
    access: Option<HomeFriendThreadAccess>,
    revision: u64,
    actions: Actions,
    intent: Option<ActionIntent>,
    resume: Option<ParkedReply>,
    suspended: Option<SuspendedReply>,
    unconfirmed: Option<UnconfirmedReply<HomeFriendThreadAccess>>,
    editor_scroll: Option<ThreadScroll>,
    editor_comment: Option<ReplyReadingAnchor>,
    scale: f32,
}

// An exact reader whose access witness was retired may retain only local,
// never-submitted text until its next explicit read. No input or review survives.
struct SuspendedReply {
    text: String,
    cursor: Option<ActivityCursor>,
    scroll: ThreadScroll,
}

// An uncertain send is not an ordinary draft. Keep it off the card and out
// of Home's parked/suspended state until a user-requested, positive reread.
// The old access witness must still be alive, not just a new positive lease.
struct UnconfirmedReply<A> {
    target: FriendStatusThread,
    access: A,
    text: String,
}

fn unconfirmed_reply_result(sending: bool, intent: Option<ActionIntent>, reply: &Option<FriendThreadActionReply>) -> bool {
    sending && intent == Some(ActionIntent::Reply) && matches!(reply, Some(FriendThreadActionReply::Unknown))
}

// A negative/retired result closes an earlier recovery even during a new
// read-only review. A later permission grant must not resurrect that text.
fn may_keep_review_failure(sending: bool, recovered: bool, reply: &Option<FriendThreadActionReply>) -> bool {
    !sending && (!recovered || matches!(reply, Some(FriendThreadActionReply::Unknown)))
}

impl<A> UnconfirmedReply<A> {
    fn capture(target: &FriendStatusThread, access: Option<A>, live: impl FnOnce(&A) -> bool,
        actions: &mut Actions) -> Option<Self>
    {
        let access = access.filter(live)?;
        (actions.availability.0 == Some(true) && card::valid_reply(&actions.draft)).then(|| Self {
            target: target.clone(), access, text: std::mem::take(&mut actions.draft),
        })
    }

    fn restore(self, target: &FriendStatusThread, live: impl FnOnce(&A) -> bool,
        verified: bool, reading: bool, actions: &mut Actions) -> bool
    {
        if self.target != *target || !live(&self.access) || actions.engaged()
            || !may_restore_suspended_reply(actions.availability.0, verified, reading)
        { return false; }
        actions.draft = self.text;
        actions.recovered_reply = true;
        actions.cursor = None;
        actions.set_return(Choice::Edit);
        actions.advance();
        true
    }
}

fn may_suspend_draft(actions: &Actions) -> bool {
    !actions.recovered_reply && !actions.sending && actions.pending.is_none() && actions.offer.is_none()
        && card::valid_reply(&actions.draft)
}

fn suspend_local_reply(actions: &mut Actions, scroll: ThreadScroll) -> Option<SuspendedReply> {
    may_suspend_draft(actions).then(|| SuspendedReply {
        text: std::mem::take(&mut actions.draft),
        cursor: actions.cursor.take(),
        scroll,
    })
}

fn settle_read_actions(actions: &mut Actions, next: (Option<bool>, Option<FriendThreadRating>)) {
    if next.0 != Some(true) && (actions.availability.0 == Some(true)
        || !actions.draft.is_empty() || actions.cursor.is_some())
    {
        actions.cancel();
    }
    actions.availability = next;
    actions.advance();
}

fn revoked_reply_focus(screen: Id, focus: Option<Id>) -> bool {
    ["reply", "prepare", "confirm", "cancel"].into_iter()
        .any(|tag| focus == Some(screen.with(("thread-action-card", tag))))
}

fn focus_reading_heading(bp: &mut BigPicture, screen: Id) {
    bp.focus.current = Some(screen.with("heading"));
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.focus.suppress_drawer_pointer();
    bp.focus.take_press();
    bp.recording_fresh_a = false;
}

fn read_only_back(reading: bool, actions: &Actions) -> bool {
    reading && !actions.busy()
}

fn may_restore_suspended_reply(can_post: Option<bool>, verified_read: bool, reading: bool) -> bool {
    can_post == Some(true) && verified_read && !reading
}

// A Home parent may hold at most one settled, local draft. The handoff
// contains no visit lease, rows, action offer, pending request or input.
struct ParkedReply {
    origin: Origin,
    home_epoch: u64,
    family: u64,
    text: String,
    cursor: Option<ActivityCursor>,
    scroll: ThreadScroll,
}

impl ParkedReply {
    fn matches(&self, origin: Origin, home_epoch: u64, family: u64) -> bool {
        self.origin == (Origin { reader_epoch: self.origin.reader_epoch, ..origin })
            && self.home_epoch == home_epoch && self.family == family
    }

    fn parent_current(&self, bp: &BigPicture, app: &SteamApp, ctx: &Context) -> bool {
        bp.page() == Page::Tab(Tab::Home) && bp.page_focus_epoch == self.home_epoch
            && uncovered(bp, app, ctx) && app.qam_identity_epochs().0 == self.origin.login
            && i18n::language().steam_name() == self.origin.language
            && HomeFriendThreadVisit::verified_home_family(&app.state) == Some(self.family)
            && current_home_shared_post(&app.state, self.origin.owner, self.origin.launch,
                self.origin.language, self.origin.event).is_some()
    }
}

#[derive(Clone, Copy)]
struct ThreadScroll { pos: f32, target: f32, scale: f32 }

impl ThreadScroll {
    fn capture(scroll: &Scroller, scale: f32) -> Self {
        Self { pos: scroll.pos, target: scroll.target, scale }
    }

    fn restore(self, scale: f32) -> Scroller {
        let factor = if self.scale.is_finite() && self.scale > 0.0
            && scale.is_finite() && scale > 0.0 { scale / self.scale } else { 1.0 };
        let finite = |value: f32| { let scaled=value*factor; if scaled.is_finite() { scaled.max(0.0) } else { 0.0 } };
        let mut scroll=Scroller::default();
        scroll.pos=finite(self.pos);
        scroll.target=finite(self.target);
        scroll
    }
}

/// A display-only reply return coordinate. It never identifies a write target.
#[derive(Clone, Copy)]
struct ReplyReadingAnchor {
    comment: u64,
    author: model::SteamId,
    gap: f32,
    preferred: Id,
}

impl ReplyReadingAnchor {
    fn exact_row(comment: u64, rows: &[FriendThreadComment]) -> Option<&FriendThreadComment> {
        let mut matches = rows.iter().filter(|row| row.id == comment && row.id != 0);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    fn capture(
        rows: &[FriendThreadComment], geometry: &status_thread::CommentGeometry<'_>,
        scale: f32, focus: Option<Id>,
    ) -> Option<Self> {
        let clip = geometry.bounds;
        if !clip.is_finite() || !clip.is_positive() || !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let visible = || geometry.rows().into_iter().flatten()
            .filter(|(_, rect)| rect.is_finite() && rect.intersect(clip).is_positive());
        let (comment, rect) = focus.and_then(|focus| visible().find(|(comment, _)| {
            geometry.visible_reading_stop(*comment, 0.0, Some(focus)) == Some(focus)
        })).or_else(|| visible().next())?;
        let row = Self::exact_row(comment, rows)?;
        let gap = (rect.top() - clip.top()) / scale;
        let preferred = geometry.visible_reading_stop(comment, 0.0, focus)?;
        gap.is_finite().then_some(Self { comment, author: row.author, gap, preferred })
    }

    fn matches(self, rows: &[FriendThreadComment]) -> bool {
        Self::exact_row(self.comment, rows).is_some_and(|row| row.author == self.author)
    }

    fn delta(self, row_top: f32, row_height: f32, clip_top: f32, clip_height: f32, scale: f32) -> Option<f32> {
        if ![row_top, row_height, clip_top, clip_height, scale, self.gap].into_iter().all(f32::is_finite)
            || row_height <= 0.0 || clip_height <= 0.0 || scale <= 0.0 { return None; }
        // The old paragraph may wrap to fewer lines; keep a current reading
        // segment visible rather than aligning a point outside the comment.
        let desired = (self.gap * scale).clamp(-(row_height - 1.0).max(0.0), (clip_height - 1.0).max(0.0));
        let delta = row_top - clip_top - desired;
        delta.is_finite().then_some(delta)
    }

    fn restore(
        self, rows: &[FriendThreadComment], geometry: &status_thread::CommentGeometry<'_>,
        scroll: &mut Scroller, scale: f32,
    ) -> Option<(f32, Id)> {
        if !scroll.pos.is_finite() { return None; }
        if !self.matches(rows) {
            // Only a genuinely missing comment can use a passive neighbor.
            // An ambiguous or reused identity still fails closed.
            if rows.iter().any(|row| row.id == self.comment) { return None; }
            let clip = geometry.bounds;
            if !clip.is_finite() || !clip.is_positive() || !scale.is_finite() || scale <= 0.0 {
                return None;
            }
            let gap = self.gap * scale;
            if !gap.is_finite() { return None; }
            let y = clip.top() + gap.clamp(0.0, clip.height());
            let focus = geometry.rows()?
                .filter_map(|(id, rect)| {
                    let visible = rect.intersect(clip);
                    if id == 0 || !rect.is_finite() || !visible.is_positive() { return None; }
                    let stop = geometry.visible_reading_stop(id, 0.0, None)?;
                    Some(((y - y.clamp(visible.top(), visible.bottom())).abs(), stop))
                })
                .min_by(|(a, _), (b, _)| a.total_cmp(b))?.1;
            return Some((0.0, focus));
        }
        let (_, row) = geometry.rows()?.find(|(comment, _)| *comment == self.comment)?;
        let clip = geometry.bounds;
        let delta = self.delta(row.top(), row.height(), clip.top(), clip.height(), scale)?;
        let target = (scroll.pos + delta).max(0.0);
        if !target.is_finite() { return None; }
        let shift = if delta.abs() >= 0.5 { scroll.pos - target } else { 0.0 };
        let focus = geometry.visible_reading_stop(self.comment, shift, Some(self.preferred))?;
        if shift != 0.0 {
            scroll.pos = target;
            scroll.target = target;
        }
        Some((shift, focus))
    }
}

fn restore_reply_reading(
    bp: &mut BigPicture, ctx: &Context, anchor: ReplyReadingAnchor,
    rows: &[FriendThreadComment], geometry: &status_thread::CommentGeometry<'_>, scale: f32,
) -> Option<f32> {
    let (shift, focus) = anchor.restore(rows, geometry, bp.scroller("page"), scale)?;
    bp.focus.current = Some(focus);
    bp.focus.by_pointer = false;
    // This coordinate is positioned already; no second reveal.
    bp.focus.moved = false;
    bp.focus.take_press();
    bp.recording_fresh_a = false;
    if shift != 0.0 { ctx.request_repaint(); }
    // The prefix was already painted. If it remains visible, repaint
    // the full reader at the corrected scroll instead.
    Some(if geometry.content_top().max(geometry.content_top() + shift) <= geometry.bounds.top() {
        shift
    } else { 0.0 })
}

fn restore_suspended_reply(actions: &mut Actions, suspended: SuspendedReply) -> ThreadScroll {
    actions.draft = suspended.text;
    actions.cursor = suspended.cursor.filter(|c| c.current(&actions.draft));
    actions.set_return(Choice::Edit);
    actions.advance();
    suspended.scroll
}

fn park_key(ctx: &Context) -> Id { Id::new(("native-home-thread-draft-return",ctx.viewport_id())) }

fn take_parked(ctx: &Context, origin: Origin, home_epoch: u64, family: u64) -> Option<ParkedReply> {
    let key=park_key(ctx);
    ctx.data_mut(|d| {
        let candidate=d.get_temp::<Arc<ParkedReply>>(key);
        d.remove::<Arc<ParkedReply>>(key);
        candidate.filter(|p| p.matches(origin,home_epoch,family))
            .and_then(|p| Arc::try_unwrap(p).ok())
    })
}

/// Correlates the exact current UI intent with the actor's opaque review
/// and readback. The actor still owns all permissions and write admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionIntent { Reply, Rating(bool) }
impl ActionIntent {
    fn matches(self,intent:&FriendThreadIntent,draft:&str)->bool {
        match (self,intent) {
            (Self::Reply,FriendThreadIntent::Reply(text))=>card::valid_reply(draft)&&text.as_str()==draft,
            (Self::Rating(wanted),FriendThreadIntent::SetUpvoted(actual))=>wanted==*actual,
            _=>false,
        }
    }
    fn accepts_review(self,sending:bool,live:bool,intent:&FriendThreadIntent,draft:&str)->bool {
        !sending && live && self.matches(intent,draft)
    }
    fn accepts(self,sending:bool,effect:FriendThreadActionEffect)->bool {
        if !sending{return false;}
        match (self,effect) {
            (Self::Reply,FriendThreadActionEffect::ReplyPosted{comment_id,..})=>comment_id!=0,
            (Self::Rating(wanted),FriendThreadActionEffect::RatingChanged{upvoted,..})=>wanted==upvoted,
            _=>false,
        }
    }
}

type Stored = Arc<Mutex<Reader>>;

// Context::viewport_id takes the context lock; never call it from data/data_mut.
fn key(viewport: egui::ViewportId) -> Id { Id::new(("native-home-status-reader", viewport)) }


fn retire_withdrawn_route(bp:&mut BigPicture,ctx:&Context,origin:Origin,screen:Id,was_editing:bool) {
    origin.back_witness(ctx,false);
    let parked=park_key(ctx);
    let stored=key(ctx.viewport_id());
    ctx.data_mut(|d|{
        if d.get_temp::<Arc<ParkedReply>>(parked).is_some_and(|p|
            p.origin.owner==origin.owner && p.origin.event==origin.event
            && p.origin.launch==origin.launch && p.origin.login==origin.login
            && p.origin.language==origin.language){
            d.remove::<Arc<ParkedReply>>(parked);
        }
        d.remove::<Stored>(stored);
    });
    if was_editing {
        ctx.input_mut(|i|i.events.retain(|e|!matches!(e,
            egui::Event::Text(_)|egui::Event::Ime(_)|egui::Event::Paste(_)
            |egui::Event::Copy|egui::Event::Cut)));
    }
    focus_reading_heading(bp,screen);
    ctx.request_repaint();
}

fn saved(ctx:&Context)->Option<Stored> {
    let slot=key(ctx.viewport_id());
    ctx.data(|data|data.get_temp::<Stored>(slot))
}
fn real_pass(ctx:&Context)->bool {ctx.current_pass_index()==0&&!ctx.will_discard()}
fn retire(ctx:&Context) {
    // Drop the visit as well as its one-shot offer and pending handles;
    // never keep them in a temp entry for another page/account.
    if let Some(stored)=saved(ctx) {
        if let Ok(mut reader)=stored.lock() {reader.set_failed(Stage::Unavailable);}
        let slot=key(ctx.viewport_id());
        ctx.data_mut(|data|data.remove::<Stored>(slot));
    }
}
pub(super) fn retire_elsewhere(bp: &BigPicture, ctx: &Context) {
    if !real_pass(ctx) { return; }
    if Origin::of_page(bp).is_none() { retire(ctx); }
    let key=park_key(ctx);
    ctx.data_mut(|d| {
        if d.get_temp::<Arc<ParkedReply>>(key).is_some_and(|p| bp.page()!=Page::Tab(Tab::Home)
            || bp.steam_home_tab!=HomeTab::Friends || bp.page_focus_epoch!=p.home_epoch) {
            d.remove::<Arc<ParkedReply>>(key);
        }
    });
}
pub(super) fn owns_page(bp:&BigPicture)->bool {Origin::of_page(bp).is_some()}
pub(super) fn editor_open(ctx:&Context)->bool {
    saved(ctx).is_some_and(|stored|stored.lock().is_ok_and(|reader|reader.actions.editor.is_some()))
}
pub(super) fn private_surface(ctx:&Context)->bool {
    saved(ctx).is_some_and(|stored|stored.lock().map_or(true,|reader|reader.actions.engaged()))
}

fn route_available(bp: &BigPicture, app: &SteamApp) -> bool {
    bp.active && bp.is_steam_skin() && bp.steam_home_tab == HomeTab::Friends
        && !app.demo && !app.exiting && !bp.in_game() && app.state.playing.is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
}
fn uncovered_without_focus(bp:&BigPicture,app:&SteamApp,ctx:&Context)->bool {
    route_available(bp,app) && !app.overlay.is_visible() && !bp.launch_dialog
        && !bp.launch_modal_owns_input() && !bp.cloud_conflict.is_open()
        && !bp.osk_open() && !bp.guide_chord_sheet && bp.game_gear_menu.is_none()
        && bp.menu.is_none() && bp.quick_access.is_none()
        && !super::super::reader_frame_marked(ctx,"covered")
}
fn uncovered(bp:&BigPicture,app:&SteamApp,ctx:&Context)->bool {
    uncovered_without_focus(bp,app,ctx) && super::super::handoff::focused(ctx)
}

pub(super) fn capture_editor(bp:&mut BigPicture,ctx:&Context,app:&SteamApp,
    presses:&mut Vec<(Press,bool)>,allowed:bool)
{
    if !real_pass(ctx) {return;}
    let cover=presses.iter().find(|(p,_)|matches!(p,Press::Guide|Press::QuickAccess)).copied();
    let key_parked=park_key(ctx);
    let parked=ctx.data(|d| d.get_temp::<Arc<ParkedReply>>(key_parked));
    if parked.is_some_and(|p| !allowed || cover.is_some() || !p.parent_current(bp,app,ctx)) {
        ctx.data_mut(|d| d.remove::<Arc<ParkedReply>>(key_parked));
    }
    let Some(stored)=saved(ctx) else{return;};
    let Ok(mut reader)=stored.lock() else {return;};
    let same_reader=allowed && uncovered_without_focus(bp,app,ctx) && reader.origin.source(bp,app)
        .is_some_and(|post|reader.visit.is_current(&app.state,post,reader.origin.language));
    let editor=reader.actions.editor.is_some();
    let private=reader.actions.engaged();
    let access=reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current);
    if editor && same_reader && access && cover.is_none() && card::focus_only_blur(ctx) {
        reader.actions.pause_editor_focus(ctx);
        presses.clear(); bp.focus.take_press(); bp.recording_fresh_a=false;
        return;
    }
    let owned=same_reader && super::super::handoff::focused(ctx);
    if owned && cover.is_none() && private && !access {
        // Exact scope survives, but its read/access proof does not.
        let scroll = ThreadScroll::capture(bp.scroller("page"), reader.scale);
        reader.suspend_for_readback(scroll);
        reader.revision=reader.revision.saturating_add(1);
        bp.focus.current=Some(reader.origin.screen(ctx.viewport_id()).with("heading"));
        bp.focus.by_pointer=false; bp.focus.take_press(); bp.recording_fresh_a=false;
        ctx.input_mut(|i|i.events.retain(|e|!matches!(e,egui::Event::Text(_)|egui::Event::Ime(_)
            |egui::Event::Paste(_)|egui::Event::Copy|egui::Event::Cut)));
        presses.clear(); ctx.request_repaint(); return;
    }
    if !owned || cover.is_some() {
        reader.origin.back_witness(ctx,false);
        reader.set_failed(Stage::Unavailable);
        drop(reader);
        let slot=key(ctx.viewport_id());
        ctx.data_mut(|data|data.remove::<Stored>(slot));
        bp.focus.take_press();
        bp.recording_fresh_a=false;
        if private {
            ctx.input_mut(|i|i.events.retain(|e|!matches!(e,egui::Event::Text(_)|egui::Event::Ime(_)
                |egui::Event::Paste(_)|egui::Event::Copy|egui::Event::Cut)));
            presses.clear();
            if allowed {if let Some(edge)=cover {presses.push(edge);}}
        }
        return;
    }
    if editor {
        reader.actions.route_editor(ctx,presses);
        bp.focus.take_press();
    }
}

#[derive(Clone,Copy)]
struct BackFence { origin:Origin, frame:u64, keyboard:bool }
impl BackFence {
    fn blocks(self,origin:Origin,frame:u64,from_keys:bool,fresh:bool)->bool {
        self.origin==origin && (self.frame==frame || (from_keys&&!fresh&&self.keyboard))
    }
}
fn back_key(ctx:&Context)->Id {Id::new(("native-home-thread-back",ctx.viewport_id()))}
pub(super) fn consume_back(bp:&mut BigPicture,ctx:&Context,app:&SteamApp,from_keys:bool)->Option<FriendOverflowBack> {
    let origin=Origin::of_page(bp)?;
    let frame=ctx.cumulative_frame_nr();
    let fresh=!from_keys || ctx.input(|i|i.raw.events.iter().any(|e|matches!(e,
        egui::Event::Key{key:egui::Key::Escape,pressed:true,repeat:false,modifiers,..}
            if modifiers.matches_logically(egui::Modifiers::NONE))));
    let fence_key=back_key(ctx);
    if ctx.data(|d|d.get_temp::<BackFence>(fence_key)).is_some_and(|f|f.blocks(origin,frame,from_keys,fresh)) {
        return Some(FriendOverflowBack::Duplicate);
    }
    let stored=saved(ctx)?;
    let mut reader=stored.lock().ok()?;
    if reader.origin!=origin || !uncovered(bp,app,ctx) || !reader.actions.engaged() {return None;}
    if !fresh || reader.actions.editor.is_some() {return Some(FriendOverflowBack::Duplicate);}
    if read_only_back(reader.pending.is_some(), &reader.actions) {
        // In-flight read content cannot authorize parking a draft. Retire its
        // ticket and let ordinary Back use the existing parent return witness.
        reader.set_failed(Stage::Unavailable);
        return None;
    }
    // A reviewed, pending or unconfirmed send is still cancelled by the
    // original action path; a settled local draft alone may follow the pop.
    if may_suspend_draft(&reader.actions) && reader.pending.is_none()
        && reader.actions.availability.0==Some(true)
        && reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
        && origin.source(bp,app).is_some_and(|post|reader.visit.is_current(&app.state,post,origin.language))
        && let Some(family)=HomeFriendThreadVisit::verified_home_family(&app.state) {
        let scroll=reader.editor_scroll.unwrap_or_else(||ThreadScroll::capture(bp.scroller("page"),reader.scale));
        let parked=ParkedReply {origin,home_epoch:origin.reader_epoch.wrapping_add(1),family,
            text:std::mem::take(&mut reader.actions.draft),cursor:reader.actions.cursor.take(),scroll};
        let slot=park_key(ctx);
        ctx.data_mut(|d|d.insert_temp(slot,Arc::new(parked)));
        reader.set_failed(Stage::Unavailable);
        return None; // ROOT owns the existing ordinary Back and parent restore.
    }
    let focus=reader.cancel_action(ctx);
    ctx.data_mut(|d|d.insert_temp(fence_key,BackFence{origin,frame,keyboard:from_keys}));
    bp.focus.take_press();
    bp.recording_fresh_a=false;
    bp.focus.moved=true;
    Some(FriendOverflowBack::Collapsed(focus))
}

pub(super) fn open(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, owner: model::SteamId, event: Id, object: Id,
) {
    let login = f.app.qam_identity_epochs().0;
    let launch = f.app.state.launch_epoch;
    let language = i18n::language().steam_name();
    if login == 0 || bp.page() != Page::Tab(Tab::Home) || !uncovered(bp, f.app, ui.ctx())
        || object != home::status_thread_object(event) || !ui.is_enabled() || !ui.is_visible()
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
    { return; }
    let Some(post) = current_home_shared_post(&f.app.state, owner, launch, language, event) else { return; };
    let Some(visit) = HomeFriendThreadVisit::open(&f.app.state, post, language) else { return; };
    let Some(family)=HomeFriendThreadVisit::verified_home_family(&f.app.state) else {return;};
    let home_epoch=bp.page_focus_epoch;
    bp.focus.current = Some(object);
    bp.open(Page::CommunityNews(owner, View::feed(event, object, launch, login, language)), f.now);
    let Some(origin) = Origin::of_page(bp).filter(|p| p.owner == owner && p.event == event
        && p.object == object && p.launch == launch && p.login == login && p.language == language)
    else { return; };
    let resume=take_parked(ui.ctx(),origin,home_epoch,family);
    let key = key(ui.ctx().viewport_id());
    ui.ctx().data_mut(|d| d.insert_temp(key, Arc::new(Mutex::new(Reader {
        origin, visit, stage: Stage::Initial, rows: Vec::new(), cursor: None, pending: None,
        pending_home_snapshot:None, history_reveal: HistoryReveal::default(),
        access: None, revision: 0, actions:Actions::default(), intent:None,
        resume, suspended:None, unconfirmed:None, editor_scroll:None, editor_comment:None, scale:f.s,
    }))));
}

fn can_append(rows: &[FriendThreadComment], next: &[FriendThreadComment]) -> bool {
    let mut seen: HashSet<_> = rows.iter().map(|r| r.id).collect();
    rows.len() == seen.len() && next.iter().all(|r| r.id != 0 && seen.insert(r.id))
}

fn cancel_action_state(
    actions: &mut Actions,
    intent: &mut Option<ActionIntent>,
    suspended: &mut Option<SuspendedReply>,
    rows: &mut Vec<FriendThreadComment>,
    cursor: &mut Option<FriendThreadCursor>,
    access: &mut Option<HomeFriendThreadAccess>,
    stage: &mut Stage,
    revision: &mut u64,
    screen: Id,
    has_transient: bool,
) -> Id {
    *intent = None;
    if actions.sending {
        actions.cancel();
        *suspended = None;
        rows.clear();
        *cursor = None;
        *access = None;
        *stage = Stage::Unknown;
        *revision = revision.saturating_add(1);
        return screen.with("heading");
    }
    if has_transient && !actions.recovered_reply {
        actions.cancel_transient(None);
    } else {
        actions.cancel();
        *suspended = None;
    }
    actions.focus(screen)
}

fn settle_failed_reply_return(stage: Stage, suspended: &mut Option<SuspendedReply>,
    editor_scroll: &mut Option<ThreadScroll>, editor_comment: &mut Option<ReplyReadingAnchor>)
{
    if stage == Stage::Unavailable {
        *suspended = None;
    }
    *editor_scroll = None;
    // A failed same-visit Retry retains only the settled local draft. Its
    // display-only reading coordinate must survive alongside that draft,
    // not with an old action or reader grant. A later verified read still
    // checks exact comment/author, geometry, and current posting permission.
    if suspended.is_none() {
        *editor_comment = None;
    }
}

impl Reader {
    fn set_failed(&mut self, stage: Stage) {
        self.visit.cancel_actions();
        self.actions.cancel();
        self.actions.availability=(None,None);
        self.intent=None;
        self.resume=None;
        if matches!(stage, Stage::Unavailable | Stage::Changed)
            || self.unconfirmed.as_ref().is_some_and(|held| !held.access.is_current()) {
            self.unconfirmed = None;
        }
        settle_failed_reply_return(stage, &mut self.suspended,
            &mut self.editor_scroll, &mut self.editor_comment);
        self.rows.clear();
        self.cursor = None;
        self.pending = None;
        self.pending_home_snapshot=None;
        self.history_reveal = HistoryReveal::default();
        self.access = None;
        self.stage = stage;
    }

    fn suspend_for_readback(&mut self, fallback_scroll: ThreadScroll) {
        let scroll = self.editor_scroll.unwrap_or(fallback_scroll);
        let suspended = suspend_local_reply(&mut self.actions, scroll).or_else(|| self.suspended.take());
        let editor_comment = self.editor_comment;
        self.set_failed(Stage::Unknown);
        self.editor_comment = suspended.as_ref().and(editor_comment);
        self.suspended = suspended;
    }

    fn begin(&mut self, f: &Frame, ctx: &Context, older: bool) {
        if self.pending.is_some() || self.actions.busy() { return; }
        let cursor = if older {
            let Some(cursor) = self.cursor.clone() else { return; };
            Some(cursor)
        } else { None };
        // Every fresh reader attempt invalidates old reviewed action geometry.
        self.visit.cancel_actions();
        self.actions.advance();
        self.intent=None;
        let wake = ctx.clone();
        self.pending = f.app.client.try_read_home_friend_thread(&self.visit, cursor, move || wake.request_repaint());
        // Same synchronous UI admission; bind the actual returned attempt
        // and current answer, rather than a guessed ordinal or a later feed.
        self.pending_home_snapshot=self.pending.as_ref().and_then(|pending|
            f.app.state.hub.home_status_snapshot(self.origin.owner,self.origin.launch,self.origin.language,
                self.visit.target(),pending.attempt()));
        if self.pending.is_none() {
            self.set_failed(Stage::Unknown);
        } else {
            self.history_reveal = HistoryReveal::begin(older);
            self.stage = if older { Stage::LoadingOlder } else { Stage::LoadingFirst };
        }
        ctx.request_repaint();
    }

    fn poll(&mut self, f:&mut Frame) -> Option<(HistoryReveal,bool)> {
        let reply = self.pending.as_mut().and_then(HomeFriendThreadPending::poll)?;
        let ticket = self.pending.take()?;
        let snapshot=self.pending_home_snapshot.take();
        let mut withdrawn=false;
        let reveal = std::mem::take(&mut self.history_reveal);
        let older = self.stage == Stage::LoadingOlder;
        self.revision = self.revision.saturating_add(1);
        match reply {
            HomeFriendThreadReply::Receipt(receipt, access) if access.is_current() => {
                // The caller just revalidated current visible source/family
                // and visit. Only an exact parent negative receipt may retire
                // the exact Home snapshot captured with this pending attempt.
                withdrawn=snapshot.as_ref().is_some_and(|snapshot|
                    f.app.state.hub.retire_home_status(snapshot,&receipt,self.visit.target(),ticket.attempt()));
                match receipt.into_current(Some((self.visit.target(), ticket.attempt()))) {
                    Some(Ok(page)) if (!page.confirmed_empty || (!older && page.comments.is_empty() && page.next.is_none()))
                        && can_append(&self.rows, &page.comments) =>
                    {
                        self.access = Some(access);
                        let next = page.action_state();
                        if next != self.actions.availability {
                            self.visit.cancel_actions();
                            self.intent = None;
                        }
                        settle_read_actions(&mut self.actions, next);
                        if next.0 != Some(true) {
                            self.unconfirmed = None;
                            self.suspended = None;
                            self.resume = None;
                            self.editor_scroll = None;
                            self.editor_comment = None;
                        }
                        let filtered = page.comments.is_empty() && !page.confirmed_empty;
                        let remaining = MAX_COMMENTS.saturating_sub(self.rows.len());
                        let terminal_limit = page.comments.len() > remaining
                            || (page.comments.len() == remaining && page.next.is_some());
                        self.rows.extend(page.comments.into_iter().take(remaining));
                        self.cursor = if terminal_limit { None } else { page.next };
                        self.stage = if page.confirmed_empty { Stage::Empty }
                            else if terminal_limit { Stage::Limit }
                            else if filtered { Stage::Filtered }
                            else { Stage::Ready };
                    }
                    Some(Ok(_)) | Some(Err(FriendThreadReadError::PageChanged)) => self.set_failed(Stage::Changed),
                    Some(Err(FriendThreadReadError::Unavailable)) => self.set_failed(Stage::Unavailable),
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
                        self.set_failed(Stage::Error),
                    None | Some(Err(FriendThreadReadError::Retired)) => self.set_failed(Stage::Unknown),
                }
            }
            _ => self.set_failed(Stage::Unknown),
        }
        Some((reveal,withdrawn))
    }

    fn cancel_action(&mut self,ctx:&Context)->Id {
        let screen=self.origin.screen(ctx.viewport_id());
        self.visit.cancel_actions();
        self.unconfirmed = None;
        let has_transient=self.actions.offer.is_some() || self.actions.pending.is_some();
        cancel_action_state(&mut self.actions,&mut self.intent,&mut self.suspended,
            &mut self.rows,&mut self.cursor,&mut self.access,
            &mut self.stage,&mut self.revision,screen,has_transient)
    }
    fn action_failed(&mut self,bp:&mut BigPicture,ctx:&Context,reason:&'static str,preserve_draft:bool) {
        let scroll = ThreadScroll::capture(bp.scroller("page"), self.scale);
        if preserve_draft && self.actions.recovered_reply {
            let held = UnconfirmedReply::capture(self.visit.target(), self.access.take(),
                HomeFriendThreadAccess::is_current, &mut self.actions);
            self.suspended = None;
            self.set_failed(Stage::Unknown);
            self.unconfirmed = held;
        } else if preserve_draft {
            self.actions.pending=None;
            self.actions.offer=None;
            self.actions.sending=false;
            self.suspend_for_readback(scroll);
        } else {
            self.suspended=None;
            self.set_failed(Stage::Unknown);
        }
        self.actions.feedback=Some(reason);
        self.revision=self.revision.saturating_add(1);
        bp.focus.take_press(); bp.recording_fresh_a=false;
        bp.focus.current=Some(self.origin.screen(ctx.viewport_id()).with("heading"));
        bp.focus.by_pointer=false;
        ctx.request_repaint();
    }
    fn action_poll(&mut self,bp:&mut BigPicture,f:&Frame,ctx:&Context) {
        if self.actions.offer.as_ref().is_some_and(|offer|!offer.is_live()) {
            self.action_failed(bp,ctx,"Review expired. Check the thread again.",true); return;
        }
        let Some(post)=self.origin.source(bp,f.app) else{return;};
        let Some(pending)=self.actions.pending.as_mut() else{return;};
        let reply=pending.poll_home(&self.visit,&f.app.state,post,self.origin.language);
        if reply.is_none() && !pending.is_finished(){return;}
        self.actions.pending=None;
        let sending=std::mem::take(&mut self.actions.sending);
        self.actions.advance();
        let screen=self.origin.screen(ctx.viewport_id());
        match reply {
            Some(FriendThreadActionReply::Review(offer)) if self.intent.is_some_and(|kind|
                kind.accepts_review(sending,offer.is_live(),offer.intent(),&self.actions.draft))=>{
                self.actions.offer=Some(offer);
                self.actions.feedback=None;
                bp.focus.current=Some(screen.with(("thread-action-card","confirm")));
                bp.focus.by_pointer=false; bp.focus.take_press(); bp.recording_fresh_a=false;
            }
            Some(FriendThreadActionReply::Confirmed(effect)) if self.intent.is_some_and(|kind|kind.accepts(sending,effect))=>{
                self.intent=None;
                match effect {
                    FriendThreadActionEffect::ReplyPosted{..}=>{
                        self.unconfirmed = None;
                        self.actions.recovered_reply = false;
                        self.actions.draft.clear();
                        self.actions.cursor=None;
                        self.suspended=None;
                        self.rows.clear(); self.cursor=None; self.access=None;
                        self.actions.availability=(None,None);
                        self.revision=self.revision.saturating_add(1);
                        // Only the ordinary scoped reader refreshes comments;
                        // a confirmed action is never replayed.
                        self.begin(f,ctx,false);
                        self.actions.feedback=Some("Reply posted");
                        bp.focus.current=Some(screen.with("heading"));
                    }
                    FriendThreadActionEffect::RatingChanged{upvoted,upvotes}=>{
                        self.actions.availability.1=Some(FriendThreadRating{upvoted,upvotes});
                        self.actions.feedback=Some("Rating confirmed");
                        bp.focus.current=Some(self.actions.focus(screen));
                    }
                }
                bp.focus.by_pointer=false; bp.focus.take_press(); bp.recording_fresh_a=false;
            }
            ref outcome if unconfirmed_reply_result(sending, self.intent, outcome) => {
                let held = UnconfirmedReply::capture(self.visit.target(), self.access.take(),
                    HomeFriendThreadAccess::is_current, &mut self.actions);
                self.action_failed(bp,ctx,if held.is_some() {
                    "Reply not confirmed. Reload to check the thread and recover your text. Nothing was resent."
                } else { "Action unconfirmed. Reload before trying again." },false);
                self.unconfirmed = held;
            }
            ref outcome=>self.action_failed(bp,ctx,if sending {"Action unconfirmed. Reload before trying again."}
                else {"Could not verify the thread action."},
                may_keep_review_failure(sending, self.actions.recovered_reply, outcome)),
        }
        ctx.request_repaint();
    }
    fn action_choice(
        &mut self, choice: Choice, bp: &mut BigPicture, f: &Frame, ctx: &Context,
        reading: Option<ReplyReadingAnchor>,
    ) {
        if !real_pass(ctx) || !uncovered(bp,f.app,ctx) || self.pending.is_some()
            || self.stage.retries_older() || !self.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current) {return;}
        let Some(post)=self.origin.source(bp,f.app).filter(|post|self.visit.is_current(&f.app.state,post,self.origin.language)) else{return;};
        if choice==Choice::Cancel {
            let focus=self.cancel_action(ctx); bp.focus.current=Some(focus);
            bp.focus.by_pointer=false; bp.focus.take_press(); bp.recording_fresh_a=false;
            return;
        }
        if self.actions.editor.is_some() || self.actions.pending.is_some(){return;}
        let screen=self.origin.screen(ctx.viewport_id());
        if choice==Choice::Edit && self.actions.availability.0==Some(true) && self.actions.offer.is_none() {
            self.visit.cancel_actions(); self.intent=None;
            self.editor_scroll=Some(ThreadScroll::capture(bp.scroller("page"),f.s));
            self.editor_comment=reading;
            self.actions.set_return(choice); self.actions.open_editor(ctx,screen);
            self.actions.feedback=None; bp.focus.take_press(); bp.recording_fresh_a=false;
            crate::overlay::revoke_pending_screenshot(); ctx.request_repaint(); return;
        }
        let wake=ctx.clone();
        let (pending,intent,sending):(Option<FriendThreadActionPending>,ActionIntent,bool)=match choice {
            Choice::Confirm=>{
                let Some(kind)=self.intent else{return;};
                let Some(offer)=self.actions.offer.take().filter(|offer|offer.is_live()
                    && kind.matches(offer.intent(),&self.actions.draft)) else {
                    self.action_failed(bp,ctx,"Review expired. Check the thread again.",true); return;
                };
                (f.app.client.try_confirm_home_friend_thread_action(&self.visit,&f.app.state,post,
                    self.origin.language,offer,move||wake.request_repaint()),kind,true)
            }
            Choice::PrepareReply if self.actions.availability.0==Some(true)&&self.actions.offer.is_none()
                && card::valid_reply(&self.actions.draft)=>{
                (f.app.client.try_prepare_home_friend_thread_action(&self.visit,&f.app.state,post,self.origin.language,
                    FriendThreadIntent::Reply(self.actions.draft.clone()),move||wake.request_repaint()),ActionIntent::Reply,false)
            }
            Choice::PrepareRating(v) if self.actions.offer.is_none()
                && self.actions.availability.1.is_some_and(|r|r.upvoted!=v)=>{
                (f.app.client.try_prepare_home_friend_thread_action(&self.visit,&f.app.state,post,self.origin.language,
                    FriendThreadIntent::SetUpvoted(v),move||wake.request_repaint()),ActionIntent::Rating(v),false)
            }
            _=>return,
        };
        if !sending {self.actions.set_return(choice);}
        // No ticket was admitted: this gesture did not send anything.
        if pending.is_none() {self.action_failed(bp,ctx,"Could not verify the thread action.",true);return;}
        self.intent=Some(intent);
        self.actions.pending=pending; self.actions.sending=sending;
        self.actions.feedback=None; self.actions.advance();
        crate::overlay::revoke_pending_screenshot();
        bp.focus.take_press(); bp.recording_fresh_a=false;
        ctx.request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn page(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: model::SteamId,
    event: Id, object: Id, launch: u64, login: u64, language: &'static str,
) -> f32 {
    let origin = Origin { owner, event, object, launch, login, language, reader_epoch: bp.page_focus_epoch };
    let real_pass = real_pass(ui.ctx());
    let active = uncovered(bp,f.app,ui.ctx()) && ui.is_enabled() && ui.is_visible() && ui.opacity()>=0.99;
    let viewport = ui.ctx().viewport_id();
    let key = key(viewport);
    let saved = ui.ctx().data(|d| d.get_temp::<Stored>(key));
    let screen = origin.screen(viewport);
    let Some(saved) = saved else {
        return status_thread::draw(bp, ui, f, top, screen, 0, Stage::Unavailable, &[], false, false).0;
    };
    let Ok(mut reader) = saved.lock() else {
        return status_thread::draw(bp, ui, f, top, screen, 0, Stage::Unknown, &[], false, false).0;
    };
    if reader.origin == origin && reader.actions.editor.is_some()
        && uncovered_without_focus(bp,f.app,ui.ctx()) && ui.is_enabled() && ui.is_visible() && ui.opacity()>=0.99
        && card::focus_only_blur(ui.ctx()) && origin.source(bp,f.app).is_some_and(|post|
            reader.visit.is_current(&f.app.state,post,language))
        && reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
    {
        if real_pass { reader.actions.pause_editor_focus(ui.ctx()); }
        return f.view.height();
    }
    let source = (reader.origin == origin && active).then(|| origin.source(bp, f.app)).flatten();
    let valid = source.is_some_and(|post| {
        if real_pass { reader.visit.keep_visible(&f.app.state, post, language) }
        else { reader.visit.is_current(&f.app.state, post, language) }
    });
    if !valid {
        let still_current = real_pass && source.is_some_and(|post|
            reader.visit.is_current(&f.app.state, post, language));
        let stage = if still_current { Stage::Unknown } else { Stage::Unavailable };
        if real_pass {
            if still_current {
                // Dropping the old attempt frees the exact visit for an
                // explicit fresh read. Keep the return witness, not the ticket.
                let repaint = reader.stage != Stage::Unknown || reader.pending.is_some();
                let scroll = ThreadScroll::capture(bp.scroller("page"), reader.scale);
                let was_editing = reader.actions.editor.is_some();
                reader.suspend_for_readback(scroll);
                origin.back_witness(ui.ctx(), true);
                if was_editing {
                    ui.ctx().input_mut(|i| i.events.retain(|e| !matches!(e,
                        egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_)
                        | egui::Event::Copy | egui::Event::Cut)));
                }
                if was_editing || revoked_reply_focus(screen, bp.focus.current) {
                    focus_reading_heading(bp, screen);
                }
                if repaint {
                    reader.revision = reader.revision.saturating_add(1);
                    ui.ctx().request_repaint();
                }
            } else {
                origin.back_witness(ui.ctx(), false);
                reader.set_failed(Stage::Unavailable);
                ui.ctx().data_mut(|d| d.remove::<Stored>(key));
            }
            bp.focus.take_press(); bp.recording_fresh_a=false;
        }
        return status_thread::draw(bp, ui, f, top, screen, reader.revision, stage, &[], false, false).0;
    }
    let mut keep_reading_position = false;
    let manual_scroll = real_pass && manual_history_scroll(ui, f.view, f.stick_scroll);
    if real_pass {
        origin.back_witness(ui.ctx(), true);
        if reader.access.as_ref().is_some_and(|access| !access.is_current()) {
            let scroll = ThreadScroll::capture(bp.scroller("page"), reader.scale);
            let was_editing = reader.actions.editor.is_some();
            reader.suspend_for_readback(scroll);
            if was_editing {
                ui.ctx().input_mut(|i| i.events.retain(|e| !matches!(e,
                    egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_)
                    | egui::Event::Copy | egui::Event::Cut)));
            }
            reader.revision = reader.revision.saturating_add(1);
            bp.focus.current=Some(screen.with("heading"));
            bp.focus.take_press(); bp.recording_fresh_a=false;
        }
        let previous=reader.stage;
        let previous_count=reader.rows.len();
        let could_post = reader.actions.availability.0 == Some(true);
        if previous == Stage::LoadingOlder {
            reader.history_reveal.observe(history_anchor_focused(bp, screen), manual_scroll);
        }
        let was_editing=reader.actions.editor.is_some();
        let receipt_reveal = reader.poll(f);
        if receipt_reveal.as_ref().is_some_and(|(_,withdrawn)|*withdrawn) {
            // The old card, all of its object routes, and the reader's return
            // anchor have lost their exact source. Do not paint its prefix or
            // replay input/parked draft on the replacement frame.
            reader.set_failed(Stage::Unavailable);
            retire_withdrawn_route(bp,ui.ctx(),origin,screen,was_editing);
            return status_thread::draw(bp,ui,f,top,screen,reader.revision,Stage::Unavailable,&[],false,false).0;
        }
        if could_post && reader.actions.availability.0 != Some(true)
            && revoked_reply_focus(screen, bp.focus.current)
        {
            focus_reading_heading(bp, screen);
        }
        if let Some((reveal,_)) = receipt_reveal {
            keep_reading_position = apply_history_receipt_focus(bp, ui.ctx(), screen,
                (previous, previous_count), reader.stage, &reader.rows, reveal);
        }
        reader.action_poll(bp,f,ui.ctx());
        if reader.stage == Stage::Initial {
            reader.begin(f, ui.ctx(), false);
        }
        if reader.pending.is_some() || reader.access.is_some() || reader.actions.engaged() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
    let display = reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current);
    if real_pass && display && let Some(held) = reader.unconfirmed.take() {
        let reader = &mut *reader;
        if held.restore(reader.visit.target(), HomeFriendThreadAccess::is_current,
            reader.stage.has_verified_content(), reader.pending.is_some(), &mut reader.actions)
        {
            bp.focus.current = Some(reader.actions.focus(screen));
            bp.focus.by_pointer = false;
            bp.focus.take_press();
            bp.recording_fresh_a = false;
        }
    }
    if real_pass && display && let Some(suspended) = reader.suspended.take() {
        // The exact Origin/visit/author/family is checked above. This is a
        // new read that authorizes drafting, not permission to post.
        if may_restore_suspended_reply(reader.actions.availability.0,
            reader.stage.has_verified_content(), reader.pending.is_some())
        {
            reader.editor_scroll = Some(restore_suspended_reply(&mut reader.actions, suspended));
            bp.focus.current = Some(reader.actions.focus(screen));
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
            bp.focus.take_press();
            bp.recording_fresh_a = false;
        } else {
            reader.editor_comment = None;
        }
    }
    if real_pass && display && let Some(parked)=reader.resume.take() {
        if reader.actions.availability.0==Some(true)
            && HomeFriendThreadVisit::verified_home_family(&f.app.state)==Some(parked.family) {
            reader.actions.draft=parked.text;
            reader.actions.cursor=parked.cursor.filter(|c| c.current(&reader.actions.draft));
            reader.actions.set_return(Choice::Edit);
            reader.actions.advance();
            reader.editor_scroll=Some(parked.scroll);
            bp.focus.current=Some(reader.actions.focus(screen));
            bp.focus.by_pointer=false;
            bp.focus.moved=true;
            bp.focus.take_press();
            bp.recording_fresh_a=false;
        }
    }
    if reader.actions.editor.is_some() && display {
        reader.actions.draw_editor(bp,ui,f,screen);
        if real_pass && reader.actions.editor.is_none()
            && bp.focus.current != Some(screen.with(("thread-action-card", "reply")))
        {
            // A successful review handoff still focuses its action card.
            // Only local editor cancellation restores the reading position.
            reader.editor_comment = None;
        }
        return f.view.height();
    }
    let mut top=top;
    let editor_comment = if real_pass && display { reader.editor_comment.take() } else { None };
    if real_pass && display {
        reader.scale=f.s;
        if let Some(scroll)=reader.editor_scroll.take() {
            let before=bp.scroller("page").pos;
            let restored=scroll.restore(f.s);
            *bp.scroller("page")=restored;
            top+=before-restored.pos;
        }
    }
    let rows = if display { &reader.rows[..] } else { &[] };
    let stage = if !display && reader.stage.has_verified_content() { Stage::Unknown } else { reader.stage };
    let revision=reader.revision;
    let source=origin.source(bp,f.app);
    let selection = std::cell::Cell::new(None);
    let mut reading = None;
    let mut restored_reading = false;
    let prior_focus = bp.focus.current;
    let action_active=display && !stage.retries_older() && real_pass && reader.pending.is_none();
    let (height, action) = status_thread::draw_home_scoped_with_prefix(bp,ui,f,top,screen,revision,
        stage,rows,display&&reader.cursor.is_some(),real_pass&&!reader.actions.busy(),
        |bp,ui,f,left,width,y,bounds|{
            if let Some(post)=source {
                if display || reader.actions.feedback.is_some() {
                    let (next,choice)=card::draw_home(&reader.actions,bp,ui,f,screen,&post.author_name,
                        &post.text,left,width,y,bounds,action_active);
                    selection.set(choice); return next;
                }
            }
            y
        },
        |_,ui,id,rect,bounds,hit,active,controller|card::home_reader_control(ui,screen,revision,id,rect,bounds,hit,active,controller),
        |bp,ui,geometry| {
            if !real_pass || !display || !stage.has_verified_content() { return 0.0; }
            if let Some(anchor) = editor_comment
                && !manual_scroll && bp.focus.last_dir.is_none()
                && let Some(shift) = restore_reply_reading(bp, ui.ctx(), anchor, rows, geometry, f.s)
            {
                restored_reading = true;
                return shift;
            }
            if action_active && selection.get() == Some(Choice::Edit) {
                reading = ReplyReadingAnchor::capture(rows, geometry, f.s, prior_focus);
            }
            0.0
        });
    if real_pass {
        if keep_reading_position {
            settle_unrevealed_history_focus(bp, screen);
        }
        if restored_reading {
            // No control may consume an event against pre-return geometry.
            bp.focus.take_press();
            bp.recording_fresh_a = false;
        } else if let Some(choice)=selection.get() {reader.action_choice(choice,bp,f,ui.ctx(),reading);}
        else {match action {
            Some(Action::Older) if display && matches!(stage, Stage::Ready | Stage::Filtered) =>
                reader.begin(f, ui.ctx(), true),
            Some(Action::Retry) if stage.retryable() => {
                let older = stage.retries_older();
                if !older { reader.actions.feedback = None; }
                reader.begin(f, ui.ctx(), older);
            }
            _ => {}
        }}
        if reader.stage == Stage::LoadingOlder && manual_scroll {
            // A manual scroll may be admitted on the same frame that starts a page.
            reader.history_reveal.observe(true, true);
        }
    }
    height
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(id: u64) -> FriendThreadComment {
        FriendThreadComment { id, author: 1, timestamp: 1, text: "fixture".into() }
    }

    #[test]
    fn w52_home_status_empty_root_retire_completes_first_and_continuous_frames() {
        // This is the actual pre-Home retirement path. Bound the harness wait
        // so a regression to recursively locking Context cannot hang the suite.
        let (done, completed) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let ctx = Context::default();
            let bp = BigPicture::default();
            assert!(Origin::of_page(&bp).is_none());
            let mut frames = 0;
            for _ in 0..4 {
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    assert_eq!(ctx.viewport_id(), egui::ViewportId::ROOT);
                    if ctx.current_pass_index() == 0 {
                        assert!(!ctx.will_discard());
                        assert!(ctx.data(|data| data.get_temp::<Stored>(
                            key(egui::ViewportId::ROOT))).is_none());
                        retire_elsewhere(&bp, ctx);
                        assert!(ctx.data(|data| data.get_temp::<Stored>(
                            key(egui::ViewportId::ROOT))).is_none());
                        frames += 1;
                    }
                }));
            }
            done.send(frames).unwrap();
        });
        assert_eq!(completed.recv_timeout(Duration::from_secs(15))
            .expect("empty ROOT retirement must finish without recursively locking Context"), 4);
        worker.join().unwrap();
    }

    #[test]
    fn w52_home_reply_parks_once_for_exact_return_epoch_thread_and_family() {
        let ctx=Context::default();
        let event=Id::new("synthetic-reply-a");
        let origin=Origin{owner:7,event,object:home::status_thread_object(event),launch:2,login:3,
            language:"english",reader_epoch:4};
        let slot=park_key(&ctx);
        let make=|| Arc::new(ParkedReply{origin,home_epoch:5,family:9,text:"\u{56de}\u{590d}\u{1f642}".repeat(96),
            cursor:None,scroll:ThreadScroll{pos:72.0,target:80.0,scale:1.0}});
        let reopened=Origin{reader_epoch:6,..origin};
        for (next,parent,family) in [
            (Origin{event:Id::new("other"),..reopened},5,9), (Origin{owner:8,..reopened},5,9),
            (Origin{login:4,..reopened},5,9), (Origin{launch:3,..reopened},5,9),
            (Origin{language:"schinese",..reopened},5,9), (reopened,6,9), (reopened,5,10),
        ] {
            ctx.data_mut(|d|d.insert_temp(slot,make()));
            assert!(take_parked(&ctx,next,parent,family).is_none());
            assert!(take_parked(&ctx,reopened,5,9).is_none());
        }
        ctx.data_mut(|d|d.insert_temp(slot,make()));
        let draft=take_parked(&ctx,reopened,5,9).unwrap();
        assert_eq!(draft.text,"\u{56de}\u{590d}\u{1f642}".repeat(96));
        assert_eq!((draft.scroll.restore(1.5).pos,draft.scroll.restore(1.5).target),(108.0,120.0));
        assert!(take_parked(&ctx,reopened,5,9).is_none());
    }

    #[test]
    fn w52_home_status_reader_key_isolates_actual_viewports() {
        let ctx = Context::default();
        let root = egui::ViewportId::ROOT;
        let secondary = egui::ViewportId::from_hash_of("w52-home-status-reader-secondary");
        let root_key = key(root);
        let secondary_key = key(secondary);
        assert_eq!(root_key, Id::new(("native-home-status-reader", root)));
        assert_ne!(root_key, secondary_key);
        // Test the storage namespace with anonymous markers, not a fabricated
        // authorized Reader. Each actual viewport resolves its own key.
        for (viewport, marker) in [(root, 1u32), (secondary, 2u32)] {
            let mut raw = egui::RawInput { viewport_id: viewport, ..Default::default() };
            if viewport != root {
                raw.viewports.insert(viewport, egui::ViewportInfo {
                    parent: Some(root), ..Default::default()
                });
            }
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(raw, |ui| {
                let actual = ui.ctx().viewport_id();
                assert_eq!(actual, viewport);
                let key = key(actual);
                ui.ctx().data_mut(|data| data.insert_temp(key, marker));
                assert_eq!(ui.ctx().data(|data| data.get_temp::<u32>(key)), Some(marker));
            }));
        }
        assert_eq!(ctx.data(|data| data.get_temp::<u32>(root_key)), Some(1));
        assert_eq!(ctx.data(|data| data.get_temp::<u32>(secondary_key)), Some(2));
    }


    #[test]
    fn w53_m35k_withdrawn_home_route_retires_old_focus_and_exact_parked_draft() {
        let ctx=Context::default();
        let mut bp=BigPicture::default();
        let event=Id::new("synthetic status");
        let origin=Origin{owner:7,event,object:home::status_thread_object(event),launch:2,login:3,
            language:"english",reader_epoch:4};
        let peer=Origin{event:event.with("other"),object:Id::new("peer"),..origin};
        let parked=|origin|Arc::new(ParkedReply{origin,home_epoch:3,family:9,
            text:"synthetic draft".into(),cursor:None,scroll:ThreadScroll{pos:0.0,target:0.0,scale:1.0}});
        let mut checked=None;
        let mut out=ctx.run_ui(Default::default(),|ui|{
            let ctx=ui.ctx();
            let screen=origin.screen(ctx.viewport_id());
            let key=park_key(ctx);
            bp.focus.current=Some(screen.with(("thread-action-card","confirm")));
            bp.recording_fresh_a=true;
            ctx.data_mut(|d|d.insert_temp(key,parked(origin)));
            retire_withdrawn_route(&mut bp,ctx,origin,screen,false);
            let own_retired=ctx.data(|d|d.get_temp::<Arc<ParkedReply>>(key)).is_none();
            let focused=bp.focus.current==Some(screen.with("heading"))&&!bp.recording_fresh_a;
            ctx.data_mut(|d|d.insert_temp(key,parked(peer)));
            retire_withdrawn_route(&mut bp,ctx,origin,screen,false);
            let peer_preserved=ctx.data(|d|d.get_temp::<Arc<ParkedReply>>(key))
                .is_some_and(|p|p.origin==peer);
            checked=Some((own_retired,focused,peer_preserved));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
        assert_eq!(checked,Some((true,true,true)));
    }

    #[test]
    fn w52_home_status_back_restores_the_exact_origin_and_scroll() {
        let event = Id::new("synthetic-status");
        let object = home::status_thread_object(event);
        let mut bp = BigPicture::default();
        let home_page = bp.page();
        bp.steam_home_tab = HomeTab::Friends;
        bp.focus.current = Some(object);
        bp.scroller("page").pos = 176.0;
        bp.open(Page::CommunityNews(7, View::feed(event, object, 2, 3, "english")), 1.0);
        let origin = Origin::of_page(&bp).expect("native comments route");
        assert_eq!((origin.event, origin.object), (event, object));
        bp.back(2.0);
        assert_eq!(bp.page(), home_page);
        assert_eq!(bp.focus.current, Some(object));
        assert_eq!(bp.scroller("page").pos, 176.0);
        assert!(Origin::of_page(&bp).is_none());
        bp.open(Page::CommunityNews(7, View::feed(event, Id::new("generic-post"), 2, 3, "english")), 3.0);
        assert!(Origin::of_page(&bp).is_none());
    }

    #[test]
    fn w52_home_thread_review_and_effect_are_exact_and_never_optimistic() {
        let reply=FriendThreadIntent::Reply("synthetic 中文".into());
        let reply_effect=FriendThreadActionEffect::ReplyPosted{comment_id:9,total:4};
        let forged=FriendThreadActionEffect::ReplyPosted{comment_id:0,total:4};
        let rating=FriendThreadActionEffect::RatingChanged{upvoted:true,upvotes:7};
        assert!(ActionIntent::Reply.accepts_review(false,true,&reply,"synthetic 中文"));
        assert!(!ActionIntent::Reply.accepts_review(false,false,&reply,"synthetic 中文")); // expired/denied
        assert!(!ActionIntent::Reply.accepts_review(true,true,&reply,"synthetic 中文")); // late prepare
        assert!(!ActionIntent::Reply.accepts_review(false,true,&reply,"different"));
        assert!(!ActionIntent::Reply.accepts_review(false,true,&reply," "));
        assert!(!ActionIntent::Reply.accepts(false,reply_effect)); // prepare is never success
        assert!(ActionIntent::Reply.accepts(true,reply_effect));
        assert!(!ActionIntent::Reply.accepts(true,forged));
        assert!(!ActionIntent::Reply.accepts(true,rating));
        assert!(!ActionIntent::Rating(false).accepts(true,rating));
        assert!(ActionIntent::Rating(true).accepts(true,rating));
        assert!(!ActionIntent::Rating(true).accepts(false,rating));
        assert!(ActionIntent::Rating(false).accepts_review(false,true,&FriendThreadIntent::SetUpvoted(false),""));
        assert!(!ActionIntent::Rating(false).accepts_review(false,true,&FriendThreadIntent::SetUpvoted(true),""));
    }

    #[test]
    fn w52_home_thread_back_fence_and_private_revision_do_not_cross_visit() {
        let event=Id::new("synthetic-status");
        let origin=Origin{owner:7,event,object:home::status_thread_object(event),launch:2,login:3,
            language:"english",reader_epoch:4};
        let fence=BackFence{origin,frame:12,keyboard:true};
        assert!(fence.blocks(origin,12,false,true));
        assert!(fence.blocks(origin,13,true,false));
        assert!(!fence.blocks(origin,13,true,true));
        let screen=origin.screen(egui::ViewportId::ROOT);
        for changed in [Origin{owner:8,..origin},Origin{launch:3,..origin},Origin{login:4,..origin},
            Origin{language:"schinese",..origin},Origin{event:Id::new("other"),..origin},
            Origin{reader_epoch:5,..origin}] {
            assert_ne!(screen,changed.screen(egui::ViewportId::ROOT));
            assert!(!fence.blocks(changed,12,true,false));
        }
        let mut actions=Actions::default();
        actions.draft="private synthetic draft".into();
        actions.availability=(Some(true),Some(FriendThreadRating{upvoted:false,upvotes:5}));
        actions.sending=true;
        actions.cancel();
        assert!(!actions.engaged() && actions.draft.is_empty());
        assert_eq!(actions.availability,(None,None));
        assert_eq!(actions.feedback,Some("Action unconfirmed. Reload before trying again."));
    }

    #[test]
    fn w52_home_thread_expanding_comments_preserves_exact_old_reader_position() {
        let scope=Id::new(("synthetic-reader",1u64));
        let anchor=status_thread::history_anchor(scope);
        let same_named_other=status_thread::history_anchor(scope.with(2));
        assert_ne!(anchor,same_named_other);
        let rows=[comment(10),comment(20),comment(30),comment(40)];
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::Ready,&rows,true),
            Some(scope.with((30u64,0i32))));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::Filtered,&rows[..2],true),Some(anchor));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::OlderTimeout,&rows[..2],true),Some(anchor));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::OlderTimeout,&rows[..2],false),None);
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::Limit,&rows,true),
            Some(scope.with((30u64,0i32))));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::Unknown,&[],true),Some(scope.with("heading")));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingFirst,0,Stage::Error,&[],true),Some(scope.with("heading")));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingFirst,0,Stage::Empty,&[],true),Some(anchor));
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::LoadingOlder,2,Stage::Ready,&rows,false),None);
        assert_eq!(status_thread::history_receipt_focus(scope,Stage::Ready,2,Stage::Ready,&rows,true),None);

        let mut uninterrupted = HistoryReveal::begin(true);
        uninterrupted.observe(true, false);
        assert!(uninterrupted.allows(Stage::LoadingOlder, true));
        // An off-anchor pass or a direction pressed while loading retires this
        // attempt, even if focus is back on the history control at delivery.
        uninterrupted.observe(false, false);
        uninterrupted.observe(true, false);
        assert!(!uninterrupted.allows(Stage::LoadingOlder, true));
        assert!(HistoryReveal::begin(true).allows(Stage::LoadingOlder, true));
        assert!(HistoryReveal::default().allows(Stage::LoadingFirst, true));
        assert!(!HistoryReveal::begin(true).allows(Stage::LoadingOlder, false));
    }

    #[test]
    fn w53_home_history_receipt_preserves_manual_reader_at_native_scales() {
        use crate::bigpicture::paint;
        use egui::{Color32, Event, MouseWheelSource, MouseWheelUnit, RawInput, Rect, TouchPhase, pos2, vec2};

        for scale in [1.0, 1.42, 1.5] {
            for (locale, phrase) in [("en", "Older text still visible. "), ("zh-CN", "回看较早的留言，已读内容保持原位。")] {
                for (source, retry) in [("wheel", false), ("stick", false), ("wheel", true), ("none", false)] {
                    let ctx = Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 380.0));
                    let scope = Id::new(("w53-home-history-receipt", locale, source, retry));
                    let anchor = status_thread::history_anchor(scope);
                    let old_stop = scope.with((10u64, 0i32));
                    let new_stop = scope.with((20u64, 0i32));
                    let rows = [
                        FriendThreadComment { text: phrase.repeat(36), ..comment(10) },
                        FriendThreadComment { text: phrase.repeat(18), ..comment(20) },
                    ];
                    let mut bp = BigPicture::default();
                    bp.focus.current = Some(anchor);
                    let mut reveal = HistoryReveal::begin(true);
                    let mut sc = Scroller::default();
                    sc.pos = 190.0 * scale;
                    sc.target = sc.pos;
                    let mut previous_layout = None;
                    let mut previous_offset = sc.target;
                    for frame in 0..4 {
                        let mut input = RawInput { screen_rect: Some(view), focused: true, ..Default::default() };
                        if frame == 0 {
                            input.events.push(Event::PointerMoved(view.center()));
                        } else if frame == 1 && source == "wheel" {
                            input.events.push(Event::MouseWheel {
                                unit: MouseWheelUnit::Point, delta: vec2(0.0, 76.0),
                                phase: TouchPhase::Move, source: MouseWheelSource::Wheel,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                        let mut observed = None;
                        let received = frame == 3;
                        let mut out = ctx.run_ui(input, |ui| {
                            ui.set_clip_rect(view);
                            // A later real idle pass models arrival after both stick or wheel momentum have stopped.
                            if frame >= 2 {
                                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
                            }
                            bp.focus.begin(ui, None, false);
                            let stick = if frame == 1 && source == "stick" { -76.0 } else { 0.0 };
                            let manual = manual_history_scroll(ui, view, stick);
                            reveal.observe(history_anchor_focused(&bp, scope), manual);
                            if manual {
                                let wheel = ui.input(|i| i.smooth_scroll_delta.y);
                                sc.target += stick - wheel;
                                // Place the next paint at the settled offset, rather than testing interpolation.
                                sc.pos = sc.target;
                            }
                            let stage = if !received { Stage::LoadingOlder }
                                else if retry { Stage::OlderTimeout } else { Stage::Ready };
                            let visible_rows = if !received || retry { &rows[..1] } else { &rows[..] };
                            let keep_reading = received && apply_history_receipt_focus(
                                &mut bp, ui.ctx(), scope, (Stage::LoadingOlder, 1), stage, visible_rows, reveal,
                            );
                            // Real wrapping and registered reader stops, with the initial history
                            // control at the bottom and the second comment beyond this viewport.
                            let old_rect = paint::wrapped(ui.painter(), pos2(16.0, 200.0 * scale - sc.pos),
                                &visible_rows[0].text, ui::widgets::font(22.0 * scale),
                                Color32::WHITE, 268.0, usize::MAX);
                            let first_stop = Rect::from_min_size(old_rect.min, vec2(268.0, view.height() * 0.45));
                            bp.focus.passive_page_geometry(ui, [(old_stop, first_stop)].into_iter());
                            let next_top = old_rect.bottom() + 32.0 * scale;
                            if visible_rows.len() > 1 {
                                let rect = paint::wrapped(ui.painter(), pos2(16.0, next_top),
                                    &visible_rows[1].text, ui::widgets::font(22.0 * scale),
                                    Color32::WHITE, 268.0, usize::MAX);
                                bp.focus.passive_page_geometry(ui, [(new_stop, rect)].into_iter());
                            } else {
                                let rect = Rect::from_min_size(pos2(16.0, next_top), vec2(268.0, 46.0 * scale));
                                bp.focus.passive_page_geometry(ui, [(anchor, rect)].into_iter());
                            }
                            if keep_reading {
                                settle_unrevealed_history_focus(&mut bp, scope);
                            }
                            let reassigned = bp.focus.end(&[], anchor);
                            if (bp.focus.moved || reassigned)
                                && let Some((rect, crate::bigpicture::focus::Place::Page)) = bp.focus.focused()
                            {
                                let top = rect.top() - view.top() + sc.pos;
                                sc.reveal(top, top + rect.height(), view.height(), view.height() * 0.2);
                            }
                            observed = Some((manual, keep_reading, old_rect, bp.focus.current, bp.focus.moved, reassigned));
                        });
                        textures.finish(&mut out);
                        let (manual, keep_reading, old_rect, focus, moved, reassigned) = observed.unwrap();
                        assert_eq!(manual, frame == 1 && source != "none", "{locale}/{scale}/{source}/{frame}");
                        assert!(old_rect.height() > view.height(), "fixture must contain a long comment");
                        if frame == 2 {
                            previous_layout = Some(old_rect);
                            previous_offset = sc.target;
                        }
                        if received {
                            assert_eq!(old_rect, previous_layout.unwrap(), "same rendered old comment position");
                            assert_eq!(sc.pos, previous_offset);
                            assert!(!reassigned, "ROOT must not reveal a reconciled or still-present target");
                            assert_eq!(keep_reading, source != "none");
                            assert_eq!(moved, source == "none");
                            if source == "none" {
                                assert_eq!(focus, Some(new_stop));
                                assert!(sc.target > previous_offset, "untouched anchor still reveals the new comment");
                            } else {
                                assert_eq!(sc.target, previous_offset);
                                if retry { assert_eq!(focus, Some(anchor)); }
                                else { assert_ne!(focus, Some(anchor), "terminal history control disappeared"); }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w53_home_history_pagination_exact_bilingual_labels_and_narrow_timeout() {
        use i18n::{Lang, tr_dyn_for_language};

        const LOAD: &str = "Load older comments";
        const LOADING: &str = "Loading older comments…";
        const TIMEOUT: &str = "Could not load older comments. Previously loaded comments are still shown.";
        let labels = [
            (LOAD, "加载较早的留言"),
            (LOADING, "正在加载较早的留言…"),
            (TIMEOUT, "无法加载较早的留言。已加载的留言仍会显示。"),
        ];
        let painter_source = include_str!("../steam_ui/home_status_thread.rs");
        for (key, zh) in labels {
            assert!(painter_source.contains(&format!("i18n::tr_dyn(\"{key}\")")));
            assert_eq!(tr_dyn_for_language(Lang::English, key), key);
            assert_eq!(tr_dyn_for_language(Lang::SimplifiedChinese, key), zh);
        }
        for lang in [Lang::English, Lang::SimplifiedChinese] {
            let timeout = tr_dyn_for_language(lang, TIMEOUT);
            for other in ["No comments are visible on this page.", "Could not load comments.",
                "Comment access or status could not be verified."] {
                assert_ne!(timeout, tr_dyn_for_language(lang, other));
            }
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut layout = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let galley = crate::bigpicture::paint::wrapped_galley(ui.painter(), &timeout,
                    ui::widgets::font(20.0 * 1.5), egui::Color32::WHITE, 190.0, usize::MAX);
                layout = Some((galley.rows.len(), galley.size().x, galley.job.text.clone()));
                ui.painter().galley(ui.clip_rect().min, galley, egui::Color32::WHITE);
            });
            textures.finish(&mut out);
            let (lines, width, full_label) = layout.unwrap();
            assert!(lines > 1 && width <= 191.0, "{lang:?}: timeout must fit rather than truncate");
            assert_eq!(full_label, timeout);
        }
    }

    #[test]
    fn w52_m26c_same_visit_readback_restores_only_unsent_local_text() {
        let mut actions = Actions::default();
        assert!(!may_suspend_draft(&actions));
        actions.draft = "local synthetic draft".into();
        assert!(may_suspend_draft(&actions));
        actions.sending = true;
        assert!(!may_suspend_draft(&actions));
        actions.cancel();
        assert!(!may_suspend_draft(&actions));
        assert_eq!(actions.feedback, Some("Action unconfirmed. Reload before trying again."));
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
    fn w53_home_read_loss_parks_only_local_reply_and_revocation_retires_reply_focus() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for scale in [1.0, 1.42, 1.5] {
            for (language, message) in [("english", "local draft"), ("schinese", "\u{672a}\u{53d1}\u{8349}\u{7a3f}")] {
                let event = Id::new(("w53-read-loss", language));
                let origin = Origin { owner: 7, event, object: home::status_thread_object(event),
                    launch: 2, login: 3, language, reader_epoch: 4 };
                let scroll = ThreadScroll { pos: 54.0, target: 72.0, scale: 1.0 };
                let mut actions = Actions::default();
                let mut bp = BigPicture::default();
                let mut parked = None;
                let mut rating_focus_retired = false;
                let mut offer_activation = true;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let screen = origin.screen(ui.ctx().viewport_id());
                    actions.availability.0 = Some(true);
                    actions.draft = message.into();
                    actions.cursor = Some(ActivityCursor::capture(message, 2, Some(1), false));
                    parked = suspend_local_reply(&mut actions, scroll);

                    // A fresh reply-enabled read can restore only local text.
                    settle_read_actions(&mut actions, (Some(true), None));
                    if may_restore_suspended_reply(actions.availability.0, true, false)
                        && let Some(draft) = parked.as_ref()
                    {
                        actions.draft = draft.text.clone();
                        actions.cursor = draft.cursor;
                    }
                    bp.focus.current = Some(screen.with(("thread-action-card", "prepare")));
                    bp.recording_fresh_a = true;
                    // A later exact page with revoked posting must not keep
                    // a draft or leave a vanished action holding focus.
                    settle_read_actions(&mut actions, (Some(false), None));
                    if revoked_reply_focus(screen, bp.focus.current) {
                        focus_reading_heading(&mut bp, screen);
                    }
                    rating_focus_retired = revoked_reply_focus(screen,
                        Some(screen.with(("thread-action-card", "rating"))));
                    offer_activation = bp.recording_fresh_a;
                });
                textures.finish(&mut out);
                let parked = parked.expect("only settled text should survive a visibility gap");
                assert_eq!(parked.text, message);
                assert!(parked.cursor.is_some_and(|c| c.current(message)));
                assert_eq!(parked.scroll.restore(scale).pos, 54.0 * scale);
                assert_eq!(actions.availability.0, Some(false));
                assert!(actions.draft.is_empty() && actions.cursor.is_none());
                assert!(!actions.busy() && !offer_activation && !rating_focus_retired);
                assert_eq!(bp.focus.current, Some(origin.screen(egui::ViewportId::ROOT).with("heading")));
            }
        }
    }

    #[test]
    fn m57l_same_visit_error_retry_preserves_only_suspended_draft_reading_anchor() {
        let scope = Id::new("m57l-reply-return");
        let row = FriendThreadComment { author: 7, ..comment(20) };
        let anchor = ReplyReadingAnchor { comment: row.id, author: row.author,
            gap: -52.0, preferred: scope.with((20u64, 0i32)) };
        let read_pos = ThreadScroll { pos: 112.0, target: 128.0, scale: 1.0 };
        let text = "synthetic unsent reply";
        let caret = ActivityCursor::capture(text, 6, Some(2), false);
        let mut actions = Actions::default();
        actions.availability.0 = Some(true);
        actions.draft = text.into();
        actions.cursor = Some(caret);
        let mut editor_scroll = Some(read_pos);
        let mut editor_comment = Some(anchor);
        // Same operation order as Reader::suspend_for_readback: take the
        // local draft/current coordinate, fail the old read, then retain
        // only the suspended local return.
        let saved = suspend_local_reply(&mut actions, read_pos).unwrap();
        let mut suspended = None;
        let saved_anchor = editor_comment;
        settle_failed_reply_return(Stage::Unknown, &mut suspended,
            &mut editor_scroll, &mut editor_comment);
        actions.cancel();
        actions.availability = (None, None);
        suspended = Some(saved);
        editor_comment = saved_anchor;
        assert!(!actions.engaged() && !actions.busy());

        // An explicit first retry fails. A second page revision is also
        // changed, then a third read fails closed. None reauthorizes a
        // draft or consumes its passive position; only the exact visit
        // still has the suspended text (send/review remains retired).
        for stage in [Stage::Error, Stage::Changed, Stage::Unknown] {
            settle_failed_reply_return(stage, &mut suspended,
                &mut editor_scroll, &mut editor_comment);
            assert!(editor_scroll.is_none());
            assert_eq!(suspended.as_ref().unwrap().text, text);
            let retained = editor_comment.expect("same-visit error retry retains draft-owned reading anchor");
            assert_eq!((retained.comment, retained.author, retained.gap, retained.preferred),
                (anchor.comment, anchor.author, anchor.gap, anchor.preferred));
            assert!(!may_restore_suspended_reply(actions.availability.0, false, false));
            assert!(actions.draft.is_empty() && actions.cursor.is_none() && !actions.busy());
        }
        settle_read_actions(&mut actions, (Some(true), None));
        assert!(may_restore_suspended_reply(actions.availability.0, true, false));
        let restored_scroll = restore_suspended_reply(&mut actions, suspended.take().unwrap());
        let retained = editor_comment.take().unwrap();
        assert_eq!((actions.draft.as_str(), actions.cursor), (text, Some(caret)));
        assert!(!actions.busy() && actions.offer.is_none() && actions.pending.is_none());
        for scale in [1.0, 1.42, 1.5] {
            let scroller = restored_scroll.restore(scale);
            assert!((scroller.pos - 112.0 * scale).abs() < 0.001);
            assert!(retained.matches(&[comment(40), row.clone()]));
            assert!(!retained.matches(&[comment(40)]));
            assert!(!retained.matches(&[FriendThreadComment { author: 8, ..row.clone() }]));
            assert!(!retained.matches(&[row.clone(), row.clone()]));
            // The rewrapped anchor stays relative to the new clip and scale.
            let delta = retained.delta(100.0, 200.0, 40.0, 240.0, scale).unwrap();
            assert!((delta - (60.0 + 52.0 * scale)).abs() < 0.001);
        }

        // A vanished source/page switch cannot carry either the local
        // draft or its coordinate into another visit.
        let mut suspended = suspend_local_reply(&mut actions, read_pos);
        let mut editor_scroll = Some(read_pos);
        let mut editor_comment = Some(anchor);
        settle_failed_reply_return(Stage::Unavailable, &mut suspended,
            &mut editor_scroll, &mut editor_comment);
        assert!(suspended.is_none() && editor_scroll.is_none() && editor_comment.is_none());
        // A failure without an exact unsent local draft must also clear
        // the coordinate, not give review or a remote receipt ownership.
        let mut editor_comment = Some(anchor);
        settle_failed_reply_return(Stage::Error, &mut suspended,
            &mut editor_scroll, &mut editor_comment);
        assert!(editor_comment.is_none());
    }

    #[test]
    fn w53_home_loading_older_back_remains_ordinary_parent_return() {
        let event = Id::new("w53-loading-older-back");
        let object = home::status_thread_object(event);
        let mut bp = BigPicture::default();
        let home = bp.page();
        bp.steam_home_tab = HomeTab::Friends;
        bp.focus.current = Some(object);
        bp.scroller("page").pos = 176.0;
        bp.open(Page::CommunityNews(7, View::feed(event, object, 2, 3, "english")), 1.0);
        let mut actions = Actions::default();
        actions.availability.0 = Some(true);
        actions.draft = "settled local draft".into();
        assert!(read_only_back(true, &actions));
        assert!(!read_only_back(false, &actions));
        actions.sending = true;
        assert!(!read_only_back(true, &actions), "unconfirmed actions still use cancellation");
        actions.cancel();
        bp.back(2.0);
        assert_eq!(bp.page(), home);
        assert_eq!(bp.focus.current, Some(object));
        assert_eq!(bp.scroller("page").pos, 176.0);
        assert!(Origin::of_page(&bp).is_none());
    }

    #[test]
    fn w52_home_status_does_not_append_duplicates_across_pages() {
        assert!(can_append(&[comment(1), comment(2)], &[comment(3), comment(4)]));
        assert!(!can_append(&[comment(1), comment(2)], &[comment(1), comment(4)]));
        assert!(!can_append(&[comment(1)], &[comment(4), comment(4)]));
        assert!(!can_append(&[comment(1)], &[comment(0)]));
    }

    #[test]
    fn w52_m28o_home_settled_draft_does_not_block_history_or_retry() {
        let mut actions = Actions::default();
        actions.draft = "settled home draft".into();
        assert!(actions.engaged() && !actions.busy());
        actions.cancel_transient(Some("Could not verify the thread action."));
        assert_eq!(actions.draft, "settled home draft");
        assert_eq!(actions.feedback, Some("Could not verify the thread action."));
        assert!(!actions.busy());
        actions.sending = true;
        assert!(actions.busy());
        actions.cancel();
        assert!(!actions.engaged() && !actions.busy());
    }

    #[test]
    fn w53_home_draft_return_reanchors_actual_reordered_long_reply_by_id_and_author() {
        use egui::{RawInput, Rect, pos2, vec2};

        for (scale, keep_identity) in [(1.42_f32, true), (1.5, true), (1.42, false)] {
            let ctx = Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let scope = Id::new(("home-long-reply-return", scale.to_bits(), keep_identity));
            let mut bp = BigPicture::default();
            let text = "同一段长回复和多行说明 · identical words · 🧭 ".repeat(40);
            let first = FriendThreadComment { author: 7, text: text.clone(), ..comment(10) };
            let second = FriendThreadComment { author: 8, text: text.clone(), ..comment(20) };
            let added = FriendThreadComment { text: "older page · 更早的回复 ".repeat(50), ..comment(30) };
            let original = [first.clone(), second.clone()];
            let old_view = Rect::from_min_size(pos2(0.0, 0.0), vec2(340.0, 380.0));
            bp.scroller("page").pos = 212.0;
            bp.scroller("page").target = 212.0;
            let mut anchor = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(old_view), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(old_view);
                let focus = scope.with((10u64, 1i32));
                bp.focus.current = Some(focus);
                bp.focus.begin(ui, None, false);
                status_thread::draw_home_reply_return_rows_for_test(
                    &mut bp, ui, scope, 1, &original, old_view, 1.0, -52.0,
                    |_, _, geometry| {
                        anchor = ReplyReadingAnchor::capture(&original, geometry, 1.0, Some(focus));
                        0.0
                    },
                );
                bp.focus.end(&[], scope.with("heading"));
            });
            textures.finish(&mut out);
            let anchor = anchor.expect("the original long, clipped reply was painted");
            assert_eq!((anchor.comment, anchor.author), (10, 7));
            assert_eq!(anchor.gap, -52.0);
            assert!(can_append(&original, std::slice::from_ref(&added)));

            // The existing exact readback cancellation preserves only local text
            // and its current selection, not an action/offer.
            let draft = "未发送的长草稿🙂与选择范围".repeat(12);
            let cursor = ActivityCursor::capture(&draft, 6, Some(2), false);
            let mut actions = Actions::default();
            actions.availability.0 = Some(true);
            actions.draft = draft.clone();
            actions.cursor = Some(cursor);
            let scroll = ThreadScroll::capture(bp.scroller("page"), 1.0);
            let suspended = suspend_local_reply(&mut actions, scroll).unwrap();
            settle_read_actions(&mut actions, (Some(true), None));
            assert!(may_restore_suspended_reply(actions.availability.0, true, false));
            let scroll = restore_suspended_reply(&mut actions, suspended);
            assert_eq!(actions.draft, draft);
            assert_eq!(actions.cursor, Some(cursor));
            assert!(!actions.busy());

            let mut current = vec![second, added, first];
            if !keep_identity { current[2].author = 9; }
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(292.0, 340.0));
            *bp.scroller("page") = scroll.restore(scale);
            let unchanged = bp.scroller("page").pos;
            let mut observed = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(view), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(actions.focus(scope));
                bp.focus.begin(ui, None, true);
                bp.recording_fresh_a = true;
                status_thread::draw_home_reply_return_rows_for_test(
                    &mut bp, ui, scope, 2, &current, view, scale, 160.0 * scale - unchanged,
                    |bp, ui, geometry| {
                        let rect = geometry.rows().and_then(|mut rows| rows.find(|(id, _)| *id == 10)).map(|(_, row)| row);
                        let result = restore_reply_reading(bp, ui.ctx(), anchor, &current, geometry, scale);
                        let reading = rect.and_then(|row| result.map(|shift| row.top() + shift));
                        let focus = bp.focus.current;
                        let right_row = focus.is_some_and(|id| {
                            geometry.visible_reading_stop(10, result.unwrap_or(0.0), Some(id)) == Some(id)
                        });
                        observed = Some((result, reading, right_row));
                        result.unwrap_or(0.0)
                    },
                );
            });
            textures.finish(&mut out);
            let (result, reading, right_row) = observed.expect("actual Home wrapping ran");
            if keep_identity {
                assert!(result.is_some_and(|shift| shift < 0.0));
                assert!((reading.unwrap() - anchor.gap * scale).abs() < 0.5);
                assert!(right_row, "focus is a visible stop of the original author/ID");
                assert!(bp.focus.current.is_some_and(|id| bp.focus.exists(id)));
                assert!(!bp.recording_fresh_a && !bp.focus.moved);
                assert!(bp.scroller("page").pos > unchanged);
            } else {
                assert!(result.is_none() && reading.is_none() && !right_row);
                assert_eq!(bp.scroller("page").pos, unchanged);
                assert_eq!(bp.focus.current, Some(actions.focus(scope)));
            }
        }
    }


    #[test]
    fn w53_home_reply_return_uses_nearest_painted_comment_when_original_is_removed() {
        use egui::{RawInput, Rect, pos2, vec2};

        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(290.0, 340.0));
            let scope = Id::new(("m46l-home-reply-fallback", scale.to_bits()));
            let mut bp = BigPicture::default();
            let rows = [comment(30), comment(40), comment(50)];
            let mut observed = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                status_thread::draw_home_reply_return_rows_for_test(
                    &mut bp, ui, scope, 1, &rows, view, scale, 60.0 * scale,
                    |_, _, geometry| {
                        let (_, target) = geometry.rows().unwrap().find(|(id, _)| *id == 40).unwrap();
                        let anchor = ReplyReadingAnchor {
                            comment: 20, author: 7,
                            gap: (target.center().y - view.top()) / scale,
                            preferred: scope.with((20u64, 0i32)),
                        };
                        let mut scroll = Scroller::default();
                        scroll.pos = 88.0;
                        scroll.target = 112.0;
                        let restored = anchor.restore(&rows, geometry, &mut scroll, scale);
                        let expected = geometry.visible_reading_stop(40, 0.0, None).unwrap();
                        observed = Some((restored, expected, scroll.pos, scroll.target));
                        0.0
                    },
                );
            });
            textures.finish(&mut out);
            let (restored, expected, pos, target) = observed.unwrap();
            assert_eq!(restored, Some((0.0, expected)));
            assert_eq!((pos, target), (88.0, 112.0));
        }
    }


    #[test]
    fn w53_home_reply_return_keeps_exact_identity_and_rejects_unproved_fallback() {
        use egui::{RawInput, Rect, pos2, vec2};

        for (case, rows, top, expected) in [
            ("exact", vec![FriendThreadComment { author: 7, ..comment(20) }, comment(40)], 60.0, Some(20)),
            ("reused", vec![FriendThreadComment { author: 8, ..comment(20) }, comment(40)], 60.0, None),
            ("duplicate-original", vec![FriendThreadComment { author: 7, ..comment(20) }, comment(20), comment(40)], 60.0, None),
            ("unproved-neighbor", vec![comment(0), comment(40), comment(40)], 60.0, None),
            ("empty", Vec::new(), 60.0, None),
            ("offscreen", vec![comment(40)], 500.0, None),
        ] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(290.0, 340.0));
            let scope = Id::new(("m46l-home-fail-closed", case));
            let mut bp = BigPicture::default();
            let mut observed = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                status_thread::draw_home_reply_return_rows_for_test(
                    &mut bp, ui, scope, 1, &rows, view, 1.0, top,
                    |_, _, geometry| {
                        let anchor = ReplyReadingAnchor {
                            comment: 20, author: 7, gap: 60.0, preferred: scope.with((20u64, 0i32)),
                        };
                        let mut scroll = Scroller::default();
                        let actual = anchor.restore(&rows, geometry, &mut scroll, 1.0);
                        let expected = expected.map(|id| geometry.visible_reading_stop(id, 0.0, None).unwrap());
                        observed = Some((actual, expected, scroll.pos, scroll.target));
                        0.0
                    },
                );
            });
            textures.finish(&mut out);
            let (actual, expected, pos, target) = observed.unwrap();
            assert_eq!(actual, expected.map(|id| (0.0, id)), "{case}");
            assert_eq!((pos, target), (0.0, 0.0), "{case}");
        }
    }

    #[test]
    fn m52h_paged_long_reply_reorders_then_retires_without_reusing_review_or_draft() {
        use egui::{RawInput, Rect, pos2, vec2};
        let parent = FriendThreadComment {author: 7, text: "synthetic parent".into(), ..comment(10)};
        let expanded = FriendThreadComment {author: 8,
            text: "\u{7f16}\u{8f91}\u{5185}\u{5bb9} long expanded reply ".repeat(48), ..comment(20)};
        let sibling = FriendThreadComment {author: 9, text: "another reply".into(), ..comment(30)};
        let older = FriendThreadComment {author: 11, text: "older receipt".into(), ..comment(40)};
        let original = [parent.clone(), expanded.clone(), sibling.clone()];
        assert!(can_append(&original, std::slice::from_ref(&older)));
        assert!(!can_append(&original, &[older.clone(), expanded.clone()]));
        assert!(!can_append(&original, &[comment(0)]));
        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx=Context::default();
            ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let scope=Id::new(("m52h-paged-long",scale.to_bits()));
            let view=Rect::from_min_size(pos2(0.0,0.0),vec2(340.0,420.0));
            let mut bp=BigPicture::default();
            let mut anchor=None;
            let mut output=ctx.run_ui(RawInput{screen_rect:Some(view),focused:true,..Default::default()},|ui|{
                ui.set_clip_rect(view);
                bp.focus.begin(ui,None,false);
                status_thread::draw_home_reply_return_rows_for_test(&mut bp,ui,scope,1,&original,view,1.0,12.0,|_,_,geometry|{
                    let focus=geometry.visible_reading_stop(20,0.0,None).expect("expanded visible");
                    anchor=ReplyReadingAnchor::capture(&original,geometry,1.0,Some(focus));
                    0.0
                });
            });
            textures.finish(&mut output);
            let anchor=anchor.expect("exact expanded reading anchor");
            assert_eq!((anchor.comment,anchor.author),(20,8));
            let narrowed=Rect::from_min_size(pos2(0.0,0.0),vec2(288.0,370.0));
            let mut current=vec![older.clone(),sibling.clone(),expanded.clone()];
            for case in 0..3 {
                if case==1 {
                    // Old parent and expanded row both disappeared; the
                    // nearest same-ID duplicate is not a trustworthy stop.
                    current=vec![comment(41),comment(41),comment(50)];
                }
                if case==2 {
                    current=vec![FriendThreadComment{author:99,..expanded.clone()},comment(50)];
                }
                let mut observed=None;
                let mut output=ctx.run_ui(RawInput{screen_rect:Some(narrowed),focused:true,..Default::default()},|ui|{
                    ui.set_clip_rect(narrowed);
                    bp.focus.begin(ui,None,false);
                    status_thread::draw_home_reply_return_rows_for_test(&mut bp,ui,scope,2+case,&current,narrowed,scale,10.0,|_,_,geometry|{
                        let mut scroll=Scroller::default();scroll.pos=2000.0;scroll.target=2000.0;
                        let restored=anchor.restore(&current,geometry,&mut scroll,scale);
                        let expected=if case==0 {20} else {50};
                        let focus_current=restored.is_some_and(|(shift,id)|
                            geometry.visible_reading_stop(expected,shift,Some(id))==Some(id));
                        observed=Some((restored,focus_current,scroll.pos,scroll.target));
                        restored.map_or(0.0,|(shift,_)|shift)
                    });
                });
                textures.finish(&mut output);
                let (restored,belongs,pos,target)=observed.unwrap();
                if case==0 {
                    assert!(restored.is_some() && belongs,"reordered surviving ID and author");
                    assert_eq!(pos,target);
                } else if case==1 {
                    assert_eq!(restored.map(|(shift,_)|shift),Some(0.0));
                    assert!(belongs,"verified passive neighbor only; duplicated nearest row is excluded");
                    assert_eq!((pos,target),(2000.0,2000.0));
                } else {
                    assert!(restored.is_none() && !belongs,"reused ID with changed author is not deletion fallback");
                    assert_eq!((pos,target),(2000.0,2000.0));
                }
            }

            let draft="\u{672a}\u{53d1}\u{8349}\u{7a3f} local reply";
            let cursor=ActivityCursor::capture(draft,4,Some(2),false);
            let mut actions=Actions::default();
            actions.availability.0=Some(true);
            actions.draft=draft.into(); actions.cursor=Some(cursor);
            let suspended=suspend_local_reply(&mut actions,ThreadScroll {pos:37.0,target:41.0,scale:1.0}).unwrap();
            assert!(actions.draft.is_empty());
            settle_read_actions(&mut actions,(Some(true),None));
            assert!(!may_restore_suspended_reply(actions.availability.0,true,true),"older attempt still pending");
            assert!(may_restore_suspended_reply(actions.availability.0,true,false));
            assert_eq!(restore_suspended_reply(&mut actions,suspended).restore(scale).pos,37.0*scale);
            assert_eq!((actions.draft.as_str(),actions.cursor),(draft,Some(cursor)));
            assert!(!actions.busy());
            let mut intent=Some(ActionIntent::Reply);
            let mut suspended=None;let mut rows=original.to_vec();let mut page_cursor=None;let mut access=None;
            let mut stage=Stage::Ready;let mut revision=7;
            let cancelled=cancel_action_state(&mut actions,&mut intent,&mut suspended,&mut rows,&mut page_cursor,
                &mut access,&mut stage,&mut revision,scope,true);
            assert_eq!(cancelled,scope.with(("thread-action-card","reply")));
            assert!(intent.is_none()&&!actions.busy());
            assert_eq!((actions.draft.as_str(),actions.cursor),(draft,Some(cursor)));
            let revised=format!("{draft} fresh");
            assert!(!cursor.current(&revised));
            actions.draft=revised.clone();
            actions.cursor=Some(ActivityCursor::capture(&revised,2,None,false));
            assert!(ActionIntent::Reply.matches(&FriendThreadIntent::Reply(revised.clone()),&actions.draft));
            assert!(!ActionIntent::Reply.matches(&FriendThreadIntent::Reply(draft.into()),&actions.draft));
            settle_read_actions(&mut actions,(None,None));
            assert!(actions.draft.is_empty()&&actions.cursor.is_none()&&!actions.busy());
            settle_read_actions(&mut actions,(Some(true),None));
            assert!(actions.draft.is_empty(),"renewed permission must not resurrect revoked draft");
            assert!(!ActionIntent::Reply.matches(&FriendThreadIntent::Reply(revised),&actions.draft));
            actions.draft="new legal local draft".into();
            assert!(ActionIntent::Reply.matches(&FriendThreadIntent::Reply(actions.draft.clone()),&actions.draft));
        }
    }

    #[test]
    fn w53_thread_review_cancel_and_back_preserve_unsent_draft_only_before_send() {
        let event = Id::new("w53-home-review-cancel");
        let origin = Origin {
            owner: 7,
            event,
            object: home::status_thread_object(event),
            launch: 2,
            login: 3,
            language: "english",
            reader_epoch: 4,
        };
        let screen = origin.screen(egui::ViewportId::ROOT);
        let draft = "长回复草稿 typo check · review before send";
        let cursor = ActivityCursor::capture(draft, 6, Some(3), false);

        // (A) offer.is_some() / !sending pending.is_some(): preserves draft & cursor, clears intent, returns focus to card, BackFence blocks same-frame duplicate B.
        for (choice_tag, expected_tag) in [(Choice::PrepareReply, "reply"), (Choice::PrepareRating(true), "rating")] {
            let mut actions = Actions::default();
            actions.availability.0 = Some(true);
            actions.draft = draft.to_owned();
            actions.cursor = Some(cursor);
            actions.set_return(choice_tag);
            let mut intent = Some(if matches!(choice_tag, Choice::PrepareReply) {
                ActionIntent::Reply
            } else {
                ActionIntent::Rating(true)
            });
            let mut suspended = None;
            let mut rows = vec![comment(10)];
            let mut page_cursor = None;
            let mut access = None;
            let mut stage = Stage::Ready;
            let mut revision = 3u64;

            let focus = cancel_action_state(
                &mut actions, &mut intent, &mut suspended, &mut rows, &mut page_cursor,
                &mut access, &mut stage, &mut revision, screen, true,
            );
            assert_eq!(focus, screen.with(("thread-action-card", expected_tag)));
            assert_eq!(actions.draft, draft);
            assert_eq!(actions.cursor, Some(cursor));
            assert_eq!(intent, None);
            assert_eq!(actions.feedback, None);
            assert_eq!(stage, Stage::Ready);
            assert_eq!(rows.len(), 1);
            assert_eq!(revision, 3);

            let fence = BackFence { origin, frame: 12, keyboard: true };
            assert!(fence.blocks(origin, 12, false, true));
            assert!(fence.blocks(origin, 13, true, false));
            assert!(!fence.blocks(origin, 13, true, true));
        }

        // (B) Settled draft card explicit Cancel (has_transient == false, !sending): discards draft & cursor.
        {
            let mut actions = Actions::default();
            actions.availability.0 = Some(true);
            actions.draft = draft.to_owned();
            actions.cursor = Some(cursor);
            actions.set_return(Choice::Edit);
            let mut intent = None;
            let mut suspended = None;
            let mut rows = vec![comment(10)];
            let mut page_cursor = None;
            let mut access = None;
            let mut stage = Stage::Ready;
            let mut revision = 4u64;

            let focus = cancel_action_state(
                &mut actions, &mut intent, &mut suspended, &mut rows, &mut page_cursor,
                &mut access, &mut stage, &mut revision, screen, false,
            );
            assert_eq!(focus, screen.with(("thread-action-card", "reply")));
            assert!(actions.draft.is_empty());
            assert!(actions.cursor.is_none());
            assert_eq!(stage, Stage::Ready);
        }

        // (C) sending == true: keeps uncertain-send Stage::Unknown, clears draft & rows, focuses heading with original feedback.
        {
            let mut actions = Actions::default();
            actions.availability.0 = Some(true);
            actions.draft = draft.to_owned();
            actions.cursor = Some(cursor);
            actions.sending = true;
            let mut intent = Some(ActionIntent::Reply);
            let mut suspended = None;
            let mut rows = vec![comment(10)];
            let mut page_cursor = None;
            let mut access = None;
            let mut stage = Stage::Ready;
            let mut revision = 5u64;

            let focus = cancel_action_state(
                &mut actions, &mut intent, &mut suspended, &mut rows, &mut page_cursor,
                &mut access, &mut stage, &mut revision, screen, true,
            );
            assert_eq!(focus, screen.with("heading"));
            assert_eq!(stage, Stage::Unknown);
            assert!(actions.draft.is_empty());
            assert!(actions.cursor.is_none());
            assert!(rows.is_empty());
            assert_eq!(actions.availability, (None, None));
            assert_eq!(actions.feedback, Some("Action unconfirmed. Reload before trying again."));
            assert_eq!(revision, 6);
        }
    }

    #[test]
    fn m55a_only_an_unconfirmed_dispatched_reply_is_recoverable() {
        use FriendThreadActionReply as R;
        let reply = Some(ActionIntent::Reply);
        assert!(unconfirmed_reply_result(true, reply, &Some(R::Unknown)));
        assert!(!unconfirmed_reply_result(false, reply, &Some(R::Unknown)));
        assert!(!unconfirmed_reply_result(true, Some(ActionIntent::Rating(true)), &Some(R::Unknown)));
        // None after poll has finished means a retired lease, not a lost receipt.
        for terminal in [None, Some(R::Unavailable), Some(R::Changed),
            Some(R::Confirmed(FriendThreadActionEffect::ReplyPosted { comment_id: 7, total: 1 }))] {
            assert!(!unconfirmed_reply_result(true, reply, &terminal));
            assert!(!may_keep_review_failure(false, true, &terminal));
            assert!(may_keep_review_failure(false, false, &terminal), "ordinary unsent draft rule is unchanged");
        }
        assert!(may_keep_review_failure(false, true, &Some(R::Unknown)));
        assert!(!may_keep_review_failure(true, true, &Some(R::Unknown)));
    }

    #[test]
    fn m55a_uncertain_text_requires_same_visit_original_access_and_new_positive_read() {
        use model::detail_social::{AppUserNewsEvent, AppUserNewsKind};
        use std::cell::Cell;
        let make = |viewer: u32, visit, login, post_id| {
            let viewer=model::account_to_steam_id(viewer);
            let actor=model::account_to_steam_id(23);
            let mut state=client::State::default();
            state.phase=client::state::Phase::LoggedIn;
            state.steam_id=viewer;
            state.friends.insert(actor,model::Relationship::Friend);
            FriendStatusThread::from_native_post(FriendThreadView { viewer, login_generation:login,
                link_generation:1, access_generation:1, reader_visit:visit, language:"english".into() },
                &state, &AppUserNewsEvent { app_id:42, actor, time:post_id,
                    kind:AppUserNewsKind::UserStatus("synthetic post".into()) }).unwrap()
        };
        let original=make(21,1,1,101);
        for (current, original_live, can_post, settled, reading, expected) in [
            (original.clone(),true,Some(true),true,false,true),
            (make(22,1,1,101),true,Some(true),true,false,false), // other account
            (make(21,1,2,101),true,Some(true),true,false,false), // account ABA
            (make(21,2,1,101),true,Some(true),true,false,false), // exit and re-enter
            (make(21,1,1,102),true,Some(true),true,false,false), // different post
            (original.clone(),false,Some(true),true,false,false), // loss then new access
            (original.clone(),true,Some(false),true,false,false),
            (original.clone(),true,None,true,false,false),
            (original.clone(),true,Some(true),false,false,false),
            (original.clone(),true,Some(true),true,true,false),
        ] {
            let old_access=Cell::new(true);
            let text="synthetic🙂\n<b>literal</b>";
            let mut card=Actions::default();
            card.availability.0=Some(true);
            card.draft=text.into();
            let held=UnconfirmedReply::capture(&original,Some(&old_access), |a|a.get(), &mut card).unwrap();
            assert!(card.draft.is_empty());
            card.cancel();
            old_access.set(original_live);
            card.availability.0=can_post;
            assert_eq!(held.restore(&current, |a|a.get(), settled, reading, &mut card), expected);
            assert_eq!(card.recovered_reply,expected);
            assert_eq!(card.draft, if expected {text} else {""});
            assert!(!card.busy(), "restoring is not review, confirmation, or resubmission");
            assert!(!may_suspend_draft(&card), "an uncertain reply never enters the Home return cache");
            if expected {
                let screen=Id::new("synthetic-recovery");
                assert_eq!(card.focus(screen),screen.with(("thread-action-card","reply")));
                let mut intent=Some(ActionIntent::Reply);
                let focus=cancel_action_state(&mut card,&mut intent,&mut None,&mut vec![],&mut None,
                    &mut None,&mut Stage::Ready,&mut 0, screen, true);
                assert_eq!(focus,card.focus(screen));
                assert!(card.draft.is_empty() && !card.recovered_reply && intent.is_none());
                settle_read_actions(&mut card,(Some(true),None));
                assert!(card.draft.is_empty(), "permission refresh cannot resurrect cancelled text");
            }
        }
    }
}
