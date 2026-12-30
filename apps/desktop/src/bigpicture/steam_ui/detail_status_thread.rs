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
use std::{collections::HashSet, sync::{Arc, Mutex}, time::Duration};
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
    parent_key: String,
    scale: f32,
    last_focus: Option<Id>,
    first_draw: bool,
    resume_pending: bool,
    editor_scroll: Option<(Scroller, f32)>,
    stage: Stage,
    rows: Vec<FriendThreadComment>,
    cursor: Option<FriendThreadCursor>,
    pending: Option<HomeFriendThreadPending>,
    access: Option<HomeFriendThreadAccess>,
    revision: u64,
    actions: Actions,
    intent: Option<ActionIntent>,
    suspended: Option<SuspendedReply>,
}

// An exact reader whose access witness was retired or pre-flight failed may
// retain only local, never-submitted text until its next explicit read.
struct SuspendedReply {
    text: String,
    cursor: Option<crate::bigpicture::osk::ActivityCursor>,
    scroll: (Scroller, f32),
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
    let visible = interactive && detail_secondary_hit_rect(rect).is_positive()
        && clip.intersect(ui.clip_rect()).contains_rect(detail_secondary_hit_rect(rect));
    let controller = detail_secondary_controller(bp, id);
    let hit = bp.focus.item(ui, id, rect, if visible { clip } else { Rect::NOTHING }, Place::Page);
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, interactive, t!("Comments")));
    }
    let accepted = observe_detail_gesture(ui, ("detail-comments", id), Some(Id::new((intent.scope, intent.target, snapshot))),
        rect, clip, &hit, visible, controller);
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
    let parent_scroll = *bp.scroller("page");
    let parent_key = bp.page_state_key();
    *bp.scroller("page") = Scroller::default();
    bp.focus.take_press();
    bp.focus.current = Some(origin.screen().with("heading"));
    bp.focus.by_pointer = false;
    let key = key(ctx);
    ctx.data_mut(|d| d.insert_temp(key, Arc::new(Mutex::new(Reader {
        origin, visit, parent_scroll, parent_key, scale: f.s, last_focus: None, first_draw: true,
        resume_pending: true, editor_scroll: None,
        stage: Stage::Initial, rows: Vec::new(), cursor: None, pending: None,
        access: None, revision: 0, actions: Actions::default(), intent: None, suspended: None,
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

fn can_append(rows: &[FriendThreadComment], next: &[FriendThreadComment]) -> bool {
    let mut seen: HashSet<_> = rows.iter().map(|row| row.id).collect();
    rows.len() == seen.len() && next.iter().all(|row| row.id != 0 && seen.insert(row.id))
}

impl Reader {
    fn fail(&mut self, stage: Stage) {
        self.visit.cancel_actions();
        self.actions.cancel();
        self.actions.availability=(None,None);
        self.intent=None;
        if stage == Stage::Unavailable {
            self.suspended = None;
        }
        self.rows.clear(); self.cursor = None; self.pending = None; self.access = None;
        self.stage = stage;
    }

    fn suspend_for_readback(&mut self, fallback_scroll: (Scroller, f32)) {
        let suspended = may_suspend_draft(&self.actions).then(|| SuspendedReply {
            text: std::mem::take(&mut self.actions.draft),
            cursor: self.actions.cursor.take(),
            scroll: self.editor_scroll.unwrap_or(fallback_scroll),
        }).or_else(|| self.suspended.take());
        self.fail(Stage::Unknown);
        self.suspended = suspended;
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
            Some(FriendThreadActionReply::Confirmed(effect)) if self.intent.is_some_and(|kind| kind.accepts(sending, effect))=>{
                self.intent=None;
                match effect {
                    FriendThreadActionEffect::ReplyPosted{..}=>{
                        self.actions.draft.clear();
                        self.actions.cursor=None;
                        self.suspended=None;
                        // The action receipt is authoritative; only the ordinary
                        // scoped reader may fetch and display the actual new row.
                        self.rows.clear(); self.cursor=None; self.access=None;
                        self.actions.availability=(None,None);
                        self.revision=self.revision.saturating_add(1);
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
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.recording_fresh_a=false;
            }
            _=>{
                let scroll = (*bp.scroller("page"), self.scale);
                let reason = if sending {
                    self.suspended=None;
                    self.fail(Stage::Unknown);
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
        if !current_source(self,f.app) || !self.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
            || self.pending.is_some() || self.stage.retries_older() {return;}
        let screen=self.origin.screen();
        if choice==Choice::Cancel {
            let uncertain=self.actions.sending;
            self.visit.cancel_actions();
            self.actions.cancel();
            self.intent=None;
            self.suspended=None;
            if uncertain {
                self.rows.clear(); self.cursor=None; self.access=None;
                self.stage=Stage::Unknown;
                self.revision=self.revision.saturating_add(1);
                bp.focus.current=Some(screen.with("heading"));
            } else {
                bp.focus.current=Some(self.actions.focus(screen));
            }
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
        let (scroll, focus) = parent_view(same.then_some((self.parent_scroll, self.scale)),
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
    let access=reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current);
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
    reader.actions.route_editor(ctx,presses);
    bp.focus.take_press();
}

pub(super) fn owns_page(bp: &BigPicture, ctx: &Context) -> bool {
    saved(ctx).is_some_and(|v| v.lock().is_ok_and(|r| bp.page() == Page::Game(r.origin.nav.app)
        && bp.page_focus_epoch == r.origin.nav.visit && bp.steam_detail_tab == DetailTab::Activity))
}

// Called even if a different ordinary page is about to paint. No read can
// renew when covered, switched or expired; explicitly drop the attempt/lease.
pub(super) fn retire_elsewhere(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) -> Option<f32> {
    let ctx = ui.ctx();
    if !real_pass(ctx) { return None; }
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
    if reader.origin.same_page(bp, f.app) && active_surface(bp, ui, f)
        && current_source(&reader, f.app)
    { return None; }
    let same = bp.page() == Page::Game(reader.origin.nav.app)
        && bp.page_focus_epoch == reader.origin.nav.visit;
    if same {
        let restore = reader.restore(bp, f.app, Some(f.s));
        bp.focus.current = Some(restore);
        bp.focus.by_pointer = false;
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.recording_fresh_a = false;
        f.lb = false; f.rb = false; f.start = false;
    } else if reader.origin.owner_current(f.app) && current_source(&reader, f.app)
        && bp.stack.contains(&Page::Game(reader.origin.nav.app))
        && reader.last_focus.is_some_and(|id| bp.memory.get(&reader.parent_key) == Some(&id))
    {
        // Navigation that left the detail page remembered only the retired
        // reader focus. Restore just that exact saved parent, not another page.
        bp.memory.insert(reader.parent_key.clone(), reader.origin.focus());
        bp.scroll.insert(format!("{}/page", reader.parent_key), reader.parent_scroll);
    }
    reader.fail(Stage::Unavailable);
    let key = key(ctx);
    ctx.data_mut(|d| d.remove::<Stored>(key));
    ctx.request_repaint();
    same.then(|| bp.scroller("page").pos)
}

#[derive(Clone, Copy)]
struct BackFence { nav: DetailNavScope, frame: u64, keyboard: bool }

pub(super) fn consume_back(bp: &mut BigPicture, ctx: &Context, app: &SteamApp, from_keys: bool, scale: f32)
    -> Option<FriendOverflowBack>
{
    let frame = ctx.cumulative_frame_nr();
    let fresh_key = !from_keys || ctx.input(|i| i.raw.events.iter().any(|event| matches!(event,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, modifiers, .. }
            if modifiers.matches_logically(egui::Modifiers::NONE))));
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
    if reader.actions.pending.is_some() || reader.actions.offer.is_some() || reader.actions.sending {
        let uncertain=reader.actions.sending;
        reader.visit.cancel_actions();
        reader.actions.cancel();
        reader.intent=None;
        reader.suspended=None;
        let restore=if uncertain {
            reader.rows.clear(); reader.cursor=None; reader.access=None;
            reader.stage=Stage::Unknown;
            reader.revision=reader.revision.saturating_add(1);
            reader.origin.screen().with("heading")
        } else {
            reader.actions.focus(reader.origin.screen())
        };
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
        && reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
        && reader.actions.availability.0 == Some(true)
        && let Some(family)=HomeFriendThreadVisit::verified_home_family(&app.state) {
        let (scroll,scale)=reader.editor_scroll.take()
            .unwrap_or_else(||(*bp.scroller("page"),scale));
        let parked=ParkedReply { origin:reader.origin, family, text:std::mem::take(&mut reader.actions.draft),
            cursor:reader.actions.cursor.take(), pos:scroll.pos,target:scroll.target,scale };
        put_parked(ctx,parked);
    }
    let restore = reader.restore(bp, app, Some(scale));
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
        && reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current)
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
            reader.fail(stage);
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
    let display = reader.access.as_ref().is_some_and(HomeFriendThreadAccess::is_current);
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
        });
    if real_pass(ctx) {
        if let Some(choice)=selection {
            reader.action_choice(choice,bp,f,ctx);
        } else { match action {
            Some(Action::Older) if display && matches!(stage, Stage::Ready | Stage::Filtered) =>
                reader.begin(f, ctx, true),
            Some(Action::Retry) if stage.retryable() => {
                let older = stage.retries_older();
                if !older { reader.actions.feedback = None; }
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
}
