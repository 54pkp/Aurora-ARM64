//! Store: interactive Discovery Queue walkthrough, ported and adapted from
//! upstream work by `madonchik123` (PR #62 `731cef2`).
//!
//! Steps through recommended games one at a time with Previous, Follow,
//! Not interested, Wishlist, Next in queue, and Start another queue.

use super::{Store, View};
use client::store_recs::{
    StoreManagementAction, StoreManagementBlocked, prepare_store_management,
};
use egui::{Align, Layout, Margin, Ui};
use extensions::Ctx;
use i18n::t;
use model::AppId;
use ui::{Theme, icons, widgets as w};

/// How long to wait for Steam to send a queue before timing out.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Sample discovery queue apps when offline `--demo` is rebuilt locally.
const DEMO_QUEUE: [AppId; 6] = [1145360, 413150, 367520, 646570, 268910, 477160];

pub(super) fn sanitize_queue(mut ids: Vec<AppId>) -> Vec<AppId> {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|&id| id != 0 && seen.insert(id));
    ids
}

// A stale online link alone is not proof that a session can mutate the queue.
fn queue_live(state: &client::State) -> bool {
    state.steam_id != 0 && state.online() && state.phase == client::state::Phase::LoggedIn
}

fn discovery_step_matches(queue: &[AppId], from: usize, app: AppId, pos: usize) -> bool {
    from == pos && app != 0 && queue.get(pos) == Some(&app)
}

// Visit every row to enqueue its existing tag lookup. Publishing only the
// resolved prefix/subset would make Next look like Finish before the queue
// length is known and could move an old offset to a different card.
fn resolve_discovery_projection(
    raw: &[AppId],
    mut admitted: impl FnMut(AppId) -> Option<bool>,
) -> Option<Vec<AppId>> {
    let mut unresolved = false;
    let mut visible = Vec::with_capacity(raw.len());
    for &app in raw {
        match admitted(app) {
            Some(true) => visible.push(app),
            Some(false) => {}
            None => unresolved = true,
        }
    }
    (!unresolved).then_some(visible)
}

/// A rendered native card, not an index that can be reused by another queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BpDiscoveryCard {
    visit: u64,
    lease: u64,
    instance: u64,
    position: usize,
    app_id: AppId,
}

impl BpDiscoveryCard {
    pub(crate) fn focus_id(self, action: &'static str) -> egui::Id {
        // B gives the parent a new action visit, but the same queue/card must
        // still match its saved focus. A replacement queue never matches it.
        egui::Id::unique((action, self.instance, self.position, self.app_id))
    }
}

fn discovery_frame_contiguous(previous: Option<u64>, frame: u64) -> bool {
    previous.is_some_and(|last| frame >= last && frame <= last.saturating_add(1))
}

fn queue_scope(state:&client::State)->Option<(u64,u64)> {
    (state.account!="demo" && queue_live(state) && state.launch_epoch!=0)
        .then_some((state.steam_id,state.launch_epoch))
}

pub(super) struct QueueRequest {
    owner:u64,
    epoch:u64,
    connection_attempt: Option<u64>,
    country: String,
    native:bool,
    // Only a pending request has callback authority. After publication the
    // same object records the connection and region of the cached queue.
    token: Option<std::sync::Arc<()>>,
    reply:Option<Result<Vec<AppId>,String>>,
}

impl QueueRequest {
    fn scope_is_current(&self, state: &client::State) -> bool {
        queue_scope(state) == Some((self.owner, self.epoch))
            && self.connection_attempt == state.connection_attempt
            && self.country.trim().eq_ignore_ascii_case(state.country.trim())
    }

    fn matches(&self, owner:u64, epoch:u64, request:&std::sync::Weak<()>, state:&client::State)->bool {
        self.scope_is_current(state)
            && (self.owner,self.epoch)==(owner,epoch)
            && self.token.as_ref().is_some_and(|token| request.ptr_eq(&std::sync::Arc::downgrade(token)))
    }
}

impl Store {
    pub(crate) fn discovery_next_label(pos: usize, len: usize) -> &'static str {
        if pos + 1 >= len {
            t!("Finish queue")
        } else {
            t!("Next in queue")
        }
    }
    pub(super) fn replace_discovery_queue(&mut self, queue: Option<Result<Vec<AppId>, String>>) {
        self.cancel_discovery_step();
        self.discovery_request = None;
        self.discovery_bp_instance = self.discovery_bp_instance.wrapping_add(1);
        self.discovery_visible = None;
        self.discovery_projection_pending = false;
        self.discovery = queue.map(|r| r.map(sanitize_queue));
    }

    pub(super) fn invalidate_discovery_projection(&mut self) {
        if self.discovery.as_ref().is_some_and(Result::is_ok) {
            // Keep the last publication for identity comparison only. It has
            // no action authority until current preference evidence is ready.
            // A previous projection's timeout must not poison fresh evidence.
            self.discovery_asked = None;
            self.discovery_projection_pending = true;
            self.revoke_bp_discovery_card();
        }
    }

    fn discovery_active_ids(&self) -> Option<&[AppId]> {
        let raw = self.discovery.as_ref()?.as_ref().ok()?;
        Some(self.discovery_visible.as_deref().unwrap_or(raw))
    }

    pub(super) fn discovery_published_app(&self, position: usize) -> Option<AppId> {
        if self.discovery_wait || self.discovery_late || self.discovery_projection_pending {
            return None;
        }
        let app_id = *self.discovery_active_ids()?.get(position)?;
        (app_id != 0).then_some(app_id)
    }

    fn project_discovery_ids(&mut self, ctx: &Ctx, raw: Vec<AppId>) -> Option<Result<Vec<AppId>, String>> {
        // The queue already came from the current account; keep the existing
        // descriptor gate/explicit View Page action on each admitted card.
        // Excluded tags, by contrast, remove a card from the projected queue.
        self.prepare_recommendation_view(ctx);
        if ctx.state.account != "demo" && !self.sync_locale(ctx) {
            self.invalidate_discovery_projection();
            return None;
        }
        // A failed tag lookup can otherwise enqueue again on every repaint.
        // The queue transport is no longer waiting here; reuse its deadline
        // clock for this separate, bounded projection phase.
        if self.discovery_asked.is_some_and(|at| at.elapsed() >= QUEUE_WAIT) {
            return Some(Err(t!("Store unavailable").into()));
        }
        let visible = resolve_discovery_projection(&raw, |id| self.recommendation_tag_visible(id));
        self.flush_ratings();
        let Some(visible) = visible else {
            if !self.discovery_projection_pending {
                self.discovery_projection_pending = true;
                self.revoke_bp_discovery_card();
            }
            if matches!(&self.recommendation_preference, super::RecommendationPreference::Known(ids) if !ids.is_empty())
                && self.ratings_pending.is_empty() && !*self.ratings_busy.lock().unwrap() {
                return Some(Err(t!("Store unavailable").into()));
            }
            let started = self.discovery_asked.get_or_insert_with(std::time::Instant::now);
            self.egui.request_repaint_after(QUEUE_WAIT.saturating_sub(started.elapsed()));
            return None;
        };
        self.discovery_asked = None;
        if self.discovery_active_ids().is_none_or(|current| current != visible.as_slice()) {
            self.discovery_bp_instance = self.discovery_bp_instance.wrapping_add(1);
            self.revoke_bp_discovery_card();
        }
        self.discovery_visible = Some(visible.clone());
        self.discovery_projection_pending = false;
        Some(Ok(visible))
    }

    pub(super) fn ask_queue(&mut self, ctx: &Ctx, rebuild: bool) {
        self.ask_queue_for(ctx, rebuild, false);
    }

    fn ask_queue_for(&mut self, ctx: &Ctx, rebuild: bool, native: bool) {
        self.touch_queue_presentation(native);
        self.retire_discovery_read();
        if ctx.state.account == "demo" {
            self.discovery_wait = false;
            self.discovery_late = false;
            self.discovery_asked = None;
            let next = match &mut self.discovery {
                Some(Ok(q)) if !q.is_empty() => {
                    if rebuild && q.len() > 1 {
                        q.rotate_left(1);
                    }
                    q.clone()
                }
                _ => DEMO_QUEUE.to_vec(),
            };
            self.replace_discovery_queue(Some(Ok(next)));
            return;
        }
        let action = if rebuild {
            StoreManagementAction::StartAnotherDiscoveryQueue
        } else {
            StoreManagementAction::LoadDiscoveryQueue
        };
        let (Some((owner,epoch)), Ok(client::Command::LoadDiscoveryQueue {country,rebuild}))=
            (queue_scope(ctx.state),prepare_store_management(ctx.state,action)) else {
            self.discovery_wait = false;
            self.discovery_late = false;
            self.discovery_asked = None;
            self.replace_discovery_queue(None);
            self.discovery_cache_scope = None;
            return;
        };
        // Replacing a queue also retires the old card's one-shot step lease.
        self.replace_discovery_queue(None);
        self.discovery_cache_scope = None;
        let token=std::sync::Arc::new(());
        let request=std::sync::Arc::downgrade(&token);
        self.discovery_request = Some(QueueRequest {
            owner, epoch, connection_attempt: ctx.state.connection_attempt,
            country: country.clone(), native, token: Some(token), reply: None,
        });
        self.discovery_wait = true;
        self.discovery_late = false;
        self.discovery_asked = Some(std::time::Instant::now());
        ctx.send(client::Command::LoadDiscoveryQueueScoped{country,rebuild,owner,launch_epoch:epoch,request});
    }

    // Independent of the step/route state machine.
    pub(super) fn retire_discovery_read(&mut self) {
        if self.discovery_request.as_ref().is_some_and(|read| read.token.is_some()) {
            self.discovery_request = None;
        }
        self.discovery_wait=false;
        self.discovery_late=false;
        self.discovery_asked=None;
    }

    fn touch_queue_presentation(&mut self,native:bool) {
        let contiguous=self.discovery_queue_frame.is_some_and(|(frame,route)|
            route==native && discovery_frame_contiguous(Some(frame),self.frames));
        if !contiguous { self.retire_discovery_read(); }
        self.discovery_queue_frame=Some((self.frames,native));
    }

    // Registry tick follows both desktop and native drawing. No other Store
    // page can renew the pending read, even when it renews shared drawn_frame.
    pub(super) fn tick_queue_read(&mut self) {
        if self.discovery_request.as_ref().is_some_and(|read|
            read.token.is_some() && self.discovery_queue_frame!=Some((self.frames,read.native))) {
            self.retire_discovery_read();
        }
    }

    pub(super) fn finish_queue_read(&mut self,ctx:&Ctx,owner:u64,epoch:u64,request:&std::sync::Weak<()>,
        result:&Result<Vec<AppId>,String>) -> bool {
        if !self.discovery_wait || self.discovery_asked.is_none_or(|at|at.elapsed()>=QUEUE_WAIT) {return false;}
        let Some(read)=self.discovery_request.as_mut() else {return false;};
        if !read.matches(owner,epoch,request,ctx.state) || read.reply.is_some() {return false;}
        // Stage only. Actual next same-route drawing commits the read.
        read.reply=Some(result.clone());
        self.egui.request_repaint();
        true
    }

    pub(super) fn reconcile_discovery_scope(&mut self,state:&client::State) {
        let scope=queue_scope(state);
        let stale_read = self.discovery_request.as_ref().is_some_and(|read| !read.scope_is_current(state));
        let stale_publication = stale_read
            && self.discovery_request.as_ref().is_some_and(|read| read.token.is_none());
        if stale_publication || self.discovery_cache_scope.is_some_and(|old| Some(old) != scope) {
            self.replace_discovery_queue(None);
            self.discovery_cache_scope = None;
        }
        // The same fence applies to a staged reply not yet drawn. Discard it
        // and let the current presentation issue a non-rebuild read.
        if stale_read {
            self.retire_discovery_read();
        }
    }

    pub(super) fn queue_state_for(&mut self, ctx: &Ctx, native:bool) -> Option<Result<Vec<AppId>, String>> {
        self.touch_queue_presentation(native);
        self.reconcile_discovery_scope(ctx.state);
        let scope=queue_scope(ctx.state);
        if ctx.state.account != "demo" && scope.is_none() {
            // Retire the wait immediately; a late reply must not advance a page on reconnect.
            self.bp_discovery_cancel();
            return Some(Err(t!("Offline. Connect to load your discovery queue.").into()));
        }
        if self.discovery_wait
            && self.discovery_asked.is_some_and(|at|at.elapsed()<QUEUE_WAIT)
            && let Some(read)=self.discovery_request.as_mut()
            && let Some(result)=read.reply.take()
        {
            // Retain the admitted connection/region across same-queue Back,
            // but drop its one-shot token before publishing the data.
            let published = self.discovery_request.take().map(|mut read| {
                read.token = None;
                read
            });
            self.retire_discovery_read();
            self.discovery_cache_scope = scope;
            // Background, navigation, and copied URLs share these sanitized indices.
            self.replace_discovery_queue(Some(result));
            self.discovery_request = published;
        }
        if self.discovery.is_none() && !self.discovery_wait && !self.discovery_late {
            self.ask_queue_for(ctx,false,native);
        }
        if self.discovery_wait {
            let asked = self.discovery_asked.get_or_insert_with(std::time::Instant::now);
            let elapsed = asked.elapsed();
            if elapsed < QUEUE_WAIT {
                self.egui.request_repaint_after(QUEUE_WAIT.saturating_sub(elapsed));
                return None;
            }
            self.retire_discovery_read();
            self.discovery_late = true;
        }
        if self.discovery_late {
            return Some(Err(t!("Steam didn't send a queue. Try again in a moment.").to_string()));
        }
        match self.discovery.clone()? {
            Ok(raw) => self.project_discovery_ids(ctx, raw),
            Err(error) => Some(Err(error)),
        }
    }

    fn next_in_queue(&mut self, ctx: &mut Ctx, pos: usize, id: AppId) {
        if ctx.state.account == "demo" {
            self.open(View::Discovery(pos + 1));
        } else {
            self.begin_live_discovery_step(ctx, id);
        }
    }

    fn begin_live_discovery_step(&mut self, ctx: &mut Ctx, id: AppId) -> bool {
        if self.discovery_skip.is_some() {
            return false;
        }
        let request = std::sync::Arc::new(());
        let action = StoreManagementAction::MarkDiscoveryItemSeen {
            app_id: id, request: std::sync::Arc::downgrade(&request),
        };
        let Ok(command) = prepare_store_management(ctx.state, action) else {
            ctx.toast(t!("Steam didn't confirm this queue step. Try again."));
            return false;
        };
        self.discovery_skip = Some((request, std::time::Instant::now()));
        ctx.send(command);
        self.egui.request_repaint_after(QUEUE_WAIT);
        true
    }

    pub(super) fn finish_skip(&mut self, ctx: &mut Ctx, request: &std::sync::Arc<()>, confirmed: bool) -> bool {
        if !self.discovery_skip.as_ref().is_some_and(|(current, _)| std::sync::Arc::ptr_eq(current, request)) {
            return false;
        }
        self.prepare_recommendation_view(ctx);
        self.reconcile_discovery_scope(ctx.state);
        let Some((_, started)) = &self.discovery_skip else { return false };
        let success = confirmed && queue_live(ctx.state) && started.elapsed() < QUEUE_WAIT;
        self.discovery_skip = None;
        let bp_pending = self.discovery_bp_pending.take();
        if let Some(card) = bp_pending {
            if success && self.bp_discovery_card(card.position) == Some(card) {
                self.discovery_bp_ready = Some(card);
            } else {
                ctx.toast(t!("Steam didn't confirm this queue step. Try again."));
            }
            return true;
        }
        if let View::Discovery(pos) = self.view {
            if success {
                self.open(View::Discovery(pos + 1));
            } else {
                ctx.toast(t!("Steam didn't confirm this queue step. Try again."));
            }
        }
        true
    }

    /// Discovery-only presentation witness. Other Store pages also renew
    /// drawn_frame, so it cannot establish continuity for a queue step.
    fn touch_bp_discovery(&mut self) {
        let frame = self.frames;
        let key = egui::Id::new("bp-discovery-presentation-frame");
        let previous = self.egui.data_mut(|data| {
            let previous = data.get_temp::<u64>(key);
            data.insert_temp(key, frame);
            previous
        });
        if !discovery_frame_contiguous(previous, frame) {
            self.revoke_bp_discovery_card();
        }
        self.drawn_frame = frame;
    }

    /// Each route arrival has its own action lease, including a same-frame Back.
    pub(crate) fn bp_discovery_enter_visit(&mut self, visit: u64) -> bool {
        self.touch_bp_discovery();
        if self.discovery_bp_visit == Some(visit) {
            return false;
        }
        self.cancel_discovery_step();
        // A same-frame Back and re-entry cannot renew the prior visit's read.
        // Keep completed scoped cache data for the restored visit.
        self.retire_discovery_read();
        self.discovery_queue_frame = None;
        self.discovery_bp_visit = Some(visit);
        true
    }

    pub(crate) fn bp_discovery_card(&self, position: usize) -> Option<BpDiscoveryCard> {
        let visit = self.discovery_bp_visit?;
        let app_id = self.discovery_published_app(position)?;
        Some(BpDiscoveryCard {
            visit,
            lease: self.discovery_bp_lease,
            instance: self.discovery_bp_instance,
            position,
            app_id,
        })
    }

    /// Big Picture: current discovery queue state (requests the queue if not loaded).
    pub(crate) fn bp_discovery_state(&mut self, ctx: &Ctx) -> Option<Result<Vec<AppId>, String>> {
        self.touch_bp_discovery();
        self.queue_state_for(ctx,true)
    }

    /// Big Picture: request or rebuild the discovery queue.
    pub(crate) fn bp_discovery_ask(&mut self, ctx: &Ctx, rebuild: bool) {
        self.touch_bp_discovery();
        self.ask_queue_for(ctx,rebuild,true);
    }

    /// Big Picture: whether a step-advance request is currently in flight.
    pub(crate) fn bp_discovery_advancing(&self) -> bool {
        self.discovery_skip.is_some() || self.discovery_bp_ready.is_some()
    }

    /// An old step has no authority to move a newly visited queue card.
    fn cancel_discovery_step(&mut self) {
        self.discovery_skip = None;
        self.discovery_bp_pending = None;
        self.discovery_bp_ready = None;
    }

    fn revoke_bp_discovery_card(&mut self) {
        self.cancel_discovery_step();
        self.discovery_bp_lease = self.discovery_bp_lease.wrapping_add(1);
    }

    fn bp_discovery_can_step(&self, card: BpDiscoveryCard) -> bool {
        self.bp_discovery_card(card.position) == Some(card)
            && self.discovery_bp_spent != Some(card)
            && !self.bp_discovery_advancing()
    }

    /// Big Picture: clear any pending step-advance and wait state when exiting the queue.
    pub(crate) fn bp_discovery_cancel(&mut self) {
        self.revoke_bp_discovery_card();
        self.discovery_bp_visit = None;
        self.retire_discovery_read();
        self.discovery_queue_frame = None;
    }

    /// Big Picture: advance one item forward in the discovery queue.
    /// Demo steps are immediate; live steps require the actor's exact confirmation.
    pub(crate) fn bp_discovery_advance(&mut self, ctx: &mut Ctx, card: BpDiscoveryCard) -> Option<usize> {
        self.touch_bp_discovery();
        self.prepare_recommendation_view(ctx);
        self.reconcile_discovery_scope(ctx.state);
        if self.recommendation_tag_visible(card.app_id) != Some(true) || !self.bp_discovery_can_step(card) {
            return None;
        }
        if ctx.state.account == "demo" {
            self.discovery_bp_spent = Some(card);
            return Some(card.position + 1);
        }
        if self.begin_live_discovery_step(ctx, card.app_id) {
            self.discovery_bp_pending = Some(card);
        }
        None
    }

    /// Poll only once the painted page's own navigation inputs have been handled.
    pub(crate) fn bp_discovery_poll_advance(&mut self, ctx: &mut Ctx, card: BpDiscoveryCard) -> Option<usize> {
        self.touch_bp_discovery();
        self.prepare_recommendation_view(ctx);
        self.reconcile_discovery_scope(ctx.state);
        if self.recommendation_tag_visible(card.app_id) != Some(true) { return None; }
        if ctx.state.account != "demo" && !queue_live(ctx.state) {
            self.bp_discovery_cancel();
            return None;
        }
        if self.bp_discovery_card(card.position) != Some(card) {
            return None;
        }
        if self.discovery_bp_pending.is_some_and(|pending| pending != card) {
            self.cancel_discovery_step();
        }
        if let Some((request, started)) = &self.discovery_skip
            && started.elapsed() >= QUEUE_WAIT
        {
            self.finish_skip(ctx, &request.clone(), false);
        }
        let ready = self.discovery_bp_ready.take()?;
        let queue = self.discovery_active_ids()?;
        if ready != card || !discovery_step_matches(queue, ready.position, ready.app_id, card.position) {
            return None;
        }
        self.discovery_bp_spent = Some(card);
        Some(card.position + 1)
    }

    /// Big Picture: whether the user is following `id`.
    pub(crate) fn bp_discovery_is_followed(&self, ctx: &Ctx, id: AppId) -> bool {
        self.is_followed(ctx, id)
    }

    /// Big Picture: whether the user has marked `id` as Not interested.
    pub(crate) fn bp_discovery_is_ignored(&self, ctx: &Ctx, id: AppId) -> bool {
        self.is_ignored(ctx, id)
    }

    fn request_live_preference(ctx: &mut Ctx, action: StoreManagementAction) -> bool {
        match prepare_store_management(ctx.state, action) {
            Ok(command) => {
                ctx.send(command);
                true
            }
            Err(StoreManagementBlocked::Offline) => {
                ctx.toast(t!("You're offline"));
                false
            }
            Err(_) => false,
        }
    }

    /// Big Picture: request a follow change. The return value is the requested,
    /// not the confirmed, state; live labels still come from the client result.
    pub(crate) fn bp_discovery_toggle_follow(&mut self, ctx: &mut Ctx, id: AppId) -> Option<bool> {
        self.touch_bp_discovery();
        self.prepare_recommendation_view(ctx);
        self.reconcile_discovery_scope(ctx.state);
        if self.recommendation_tag_visible(id) != Some(true)
            || !self.discovery_active_ids().is_some_and(|ids| ids.contains(&id)) { return None; }
        let next = !self.is_followed(ctx, id);
        if ctx.state.account == "demo" {
            self.demo_followed.insert(id, next);
            ctx.toast(if next { t!("Following") } else { t!("Follow") });
            return Some(next);
        }
        Self::request_live_preference(ctx, StoreManagementAction::SetFollowing { app_id: id, following: next })
            .then_some(next)
    }

    /// Big Picture: request an interest change and, when marking not interested,
    /// separately advance only after the server confirms the queue step.
    pub(crate) fn bp_discovery_ignore_and_advance(
        &mut self,
        ctx: &mut Ctx,
        card: BpDiscoveryCard,
    ) -> Option<usize> {
        self.touch_bp_discovery();
        self.prepare_recommendation_view(ctx);
        self.reconcile_discovery_scope(ctx.state);
        if self.recommendation_tag_visible(card.app_id) != Some(true) || !self.bp_discovery_can_step(card) {
            return None;
        }
        let id = card.app_id;
        let next = !self.is_ignored(ctx, id);
        if ctx.state.account == "demo" {
            self.demo_ignored.insert(id, next);
            ctx.toast(if next { t!("Not interested") } else { t!("Interested again") });
        } else if !Self::request_live_preference(ctx, StoreManagementAction::SetNotInterested {
            app_id: id, ignored: next,
        }) {
            return None;
        }
        if next { self.bp_discovery_advance(ctx, card) } else { None }
    }

    fn is_followed(&self, ctx: &Ctx, id: AppId) -> bool {
        if ctx.state.account == "demo" {
            if let Some(&v) = self.demo_followed.get(&id) {
                return v;
            }
        }
        ctx.state.followed_apps.contains(&id)
    }

    fn is_ignored(&self, ctx: &Ctx, id: AppId) -> bool {
        if ctx.state.account == "demo" {
            if let Some(&v) = self.demo_ignored.get(&id) {
                return v;
            }
        }
        ctx.state.ignored_apps.contains(&id)
    }

    /// Walkthrough bar at `pos` above the game's store page, or the end card.
    pub(super) fn discovery_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, pos: usize) {
        let before = self.discovery_bp_instance;
        let queue: Vec<AppId> = match self.queue_state_for(ctx,false) {
            Some(Ok(q)) => q,
            Some(Err(e)) => {
                self.discovery_skip = None;
                egui::Frame::new().inner_margin(Margin::same(32)).show(ui, |ui| {
                    w::empty(ui, t, icons::WARNING, t!("Couldn't load your discovery queue"), &e);
                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Primary, w::Size::Md).clicked() {
                            self.ask_queue(ctx, false);
                        }
                    });
                });
                return;
            }
            None => {
                ui.add_space(40.0);
                w::loading(ui, t, t!("Loading your discovery queue…"));
                return;
            }
        };
        if before != self.discovery_bp_instance && pos != 0 {
            self.open(View::Discovery(0));
            self.egui.request_repaint();
            return;
        }
        let Some(&id) = queue.get(pos) else {
            self.discovery_skip = None;
            self.discovery_done(ui, t, ctx, queue.len());
            return;
        };

        if let Some((request, started)) = &self.discovery_skip
            && (!queue_live(ctx.state) || started.elapsed() >= QUEUE_WAIT) {
            self.finish_skip(ctx, &request.clone(), false);
        }
        let demo = ctx.state.account == "demo";
        w::centered(ui, 1200.0, 28.0, |ui| {
            egui::Frame::new()
                .fill(t.bg.gamma_multiply(0.88))
                .stroke(egui::Stroke::new(1.0, t.border.gamma_multiply(0.7)))
                .corner_radius(t.corner_small())
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                        ui.label(w::text(icons::STACK, 18.0, t.accent));
                        ui.vertical(|ui| {
                            ui.label(w::text_semibold(t!("Your discovery queue"), 15.0, t.text));
                            ui.label(w::text(t!("{n} of {total}", n = pos + 1, total = queue.len()), 12.5, t.text_dim));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                            let last = pos + 1 == queue.len();
                            let label = if last { t!("Finish queue") } else { t!("Next in queue") };
                            if self.discovery_skip.is_some() {
                                ui.label(w::text(t!("Saving…"), 14.0, t.text_dim));
                                return;
                            }
                            if w::button(ui, t, Some(icons::ARROW_RIGHT), label, w::Kind::Primary, w::Size::Md).clicked() {
                                self.next_in_queue(ctx, pos, id);
                                return;
                            }
                            let wished = self.is_wishlisted(ctx, id);
                            let owned = self.owned.contains(&id);
                            if !owned && self.wishlist_editable(ctx) {
                                let (icon, label) = if wished { (icons::CHECK, t!("On wishlist")) } else { (icons::HEART, t!("Add to wishlist")) };
                                if w::button(ui, t, Some(icon), label, w::Kind::Secondary, w::Size::Md).clicked() {
                                    self.toggle_wishlist(ctx, id, wished);
                                }
                            }
                            let followed = self.is_followed(ctx, id);
                            let (icon, label) = if followed { (icons::CHECK, t!("Following")) } else { (icons::BELL, t!("Follow")) };
                            if w::button(ui, t, Some(icon), label, w::Kind::Secondary, w::Size::Md).clicked() {
                                if demo {
                                    self.demo_followed.insert(id, !followed);
                                } else {
                                    Self::request_live_preference(ctx, StoreManagementAction::SetFollowing {
                                        app_id: id, following: !followed,
                                    });
                                }
                            }
                            let ignored = self.is_ignored(ctx, id);
                            let (icon, label) = if ignored { (icons::EYE, t!("Interested again")) } else { (icons::EYE_SLASH, t!("Not interested")) };
                            if w::button(ui, t, Some(icon), label, w::Kind::Ghost, w::Size::Md).clicked() {
                                let requested = if demo {
                                    self.demo_ignored.insert(id, !ignored);
                                    true
                                } else {
                                    Self::request_live_preference(ctx, StoreManagementAction::SetNotInterested {
                                        app_id: id, ignored: !ignored,
                                    })
                                };
                                if requested && !ignored {
                                    self.next_in_queue(ctx, pos, id);
                                }
                            }
                            if pos > 0 && w::button(ui, t, Some(icons::ARROW_LEFT), t!("Previous"), w::Kind::Ghost, w::Size::Md).clicked() {
                                self.open(View::Discovery(pos - 1));
                            }
                        });
                    });
                });
        });

        if !self.allowed.contains(&id) && self.details_mature(id) {
            self.mature_gate(ui, t, id);
        } else {
            self.app_page(ui, t, ctx, id);
        }
    }

    /// End of the queue: start another queue, or return to Store Home.
    fn discovery_done(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx, count: usize) {
        ui.add_space(56.0);
        w::centered(ui, 640.0, 28.0, |ui| {
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(10.0);
                    ui.label(w::text(icons::CHECK, 34.0, t.play));
                    ui.add_space(6.0);
                    let title = if count == 0 { t!("Your discovery queue is empty") } else { t!("You've been through your queue") };
                    ui.label(w::text_bold(title, 20.0, t.text));
                    ui.add_space(4.0);
                    ui.label(w::text(t!("Steam picks a new set of games for you each time."), 13.5, t.text_dim));
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 360.0).max(0.0) / 2.0);
                        if w::button(ui, t, Some(icons::REFRESH), t!("Start another queue"), w::Kind::Primary, w::Size::Md).clicked() {
                            self.ask_queue(ctx, true);
                            self.open(View::Discovery(0));
                        }
                        if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Back to the store"), w::Kind::Ghost, w::Size::Md).clicked() {
                            self.open(View::Home);
                        }
                    });
                    ui.add_space(10.0);
                });
            });
        });
    }
}

#[test]
fn queue_commands_require_a_live_signed_in_owner() {
    let mut state = client::State::default();
    state.steam_id = 7;
    state.link = client::Link::Online;
    assert!(!queue_live(&state)); // lingering identity/link after logout
    state.phase = client::state::Phase::LoggedIn;
    assert!(queue_live(&state));
    state.steam_id = 0;
    assert!(!queue_live(&state));
}

#[test]
fn w42_discovery_presentation_gap_retires_step_even_if_store_stayed_visible() {
    assert!(discovery_frame_contiguous(Some(10), 10));
    assert!(discovery_frame_contiguous(Some(10), 11));
    assert!(!discovery_frame_contiguous(Some(10), 12));
    assert!(!discovery_frame_contiguous(Some(10), 9));
    assert!(!discovery_frame_contiguous(None, 10));
}

#[test]
fn w42_discovery_step_matches_exact_card_not_reused_index() {
    assert!(discovery_step_matches(&[91, 92], 0, 91, 0));
    assert!(!discovery_step_matches(&[93, 92], 0, 91, 0));
    assert!(!discovery_step_matches(&[92, 91], 0, 91, 1));
    assert!(!discovery_step_matches(&[], 0, 91, 0));
    assert!(!discovery_step_matches(&[0], 0, 0, 0));
}

#[test]
fn discovery_indices_agree_after_removing_invalid_entries() {
    let ids = sanitize_queue(vec![0, 1001, 1001, 0, 1002]);
    assert_eq!(ids, vec![1001, 1002]);
    assert!(sanitize_queue(vec![0, 0]).is_empty());
}

#[test]
fn discovery_queue_witness_retains_scope_but_not_callback_authority() {
    let mut state = client::State::default();
    state.steam_id = 7;
    state.launch_epoch = 11;
    state.phase = client::state::Phase::LoggedIn;
    state.link = client::Link::Online;
    state.country = " JP ".into();
    state.connection_attempt = Some(1);
    let token = std::sync::Arc::new(());
    let request = std::sync::Arc::downgrade(&token);
    let mut witness = QueueRequest {
        owner: 7, epoch: 11, connection_attempt: Some(1), country: "jp".into(),
        native: true, token: Some(token), reply: None,
    };
    assert!(witness.matches(7, 11, &request, &state));
    witness.token = None;
    assert!(request.upgrade().is_none());
    assert!(witness.scope_is_current(&state));
    assert!(!witness.matches(7, 11, &request, &state));

    state.connection_attempt = Some(2);
    assert!(!witness.scope_is_current(&state));
    state.connection_attempt = Some(1);
    state.country = "us".into();
    assert!(!witness.scope_is_current(&state));
}

#[test]
fn native_discovery_retires_prior_country_and_connection_reads() {
    fn with_ctx<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        run: impl FnOnce(&mut Ctx<'_>) -> R,
    ) -> R {
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let client = client::Client::from_sender(tx.clone());
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        run(&mut Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions))
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut store = Store::new(rt.handle().clone(), egui::Context::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
    state.country = "us".into();
    state.connection_attempt = Some(1);
    store.bp_discovery_enter_visit(60);

    let take_read = |command, expected: &str| {
        match command {
            client::Command::LoadDiscoveryQueueScoped {
                country, rebuild: false, owner: 7, launch_epoch: 11, request,
            } if country == expected => request,
            _ => panic!("expected exact non-rebuild read"),
        }
    };
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    let us = take_read(rx.try_recv().unwrap(), "us");
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &us, &Ok(vec![91]))));

    state.country = "jp".into();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    assert!(us.upgrade().is_none()); // Discard staged data before the paint.
    let previous_connection = take_read(rx.try_recv().unwrap(), "jp");
    state.connection_attempt = Some(2);
    assert!(!with_ctx(&state, &tx, |ctx| store.finish_queue_read(
        ctx, 7, 11, &previous_connection, &Ok(vec![92]),
    )));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    assert!(previous_connection.upgrade().is_none());

    let current = take_read(rx.try_recv().unwrap(), "jp");
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &current, &Ok(vec![93]))));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![93])));
    assert!(current.upgrade().is_none());
    let before_back = store.bp_discovery_card(0).unwrap();
    store.bp_discovery_cancel();
    store.bp_discovery_enter_visit(61);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![93])));
    let after_back = store.bp_discovery_card(0).unwrap();
    assert_ne!(after_back, before_back);
    assert_eq!(after_back.focus_id("details"), before_back.focus_id("details"));
    assert!(rx.try_recv().is_err());

    // A committed queue also expires, even if owner and launch ID do not.
    state.connection_attempt = Some(3);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    assert!(store.bp_discovery_card(0).is_none());
    let failed = take_read(rx.try_recv().unwrap(), "jp");
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &failed, &Err("fixture network failure".into()))));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Err("fixture network failure".into())));
    assert!(rx.try_recv().is_err()); // Failure is not an automatic rebuild or retry.
    with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, false));
    let retry = take_read(rx.try_recv().unwrap(), "jp");
    assert!(!with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &failed, &Ok(vec![99]))));
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &retry, &Ok(vec![94, 94, 95, 95]))));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![94, 95])));
    let projected = store.bp_discovery_card(0).unwrap();
    assert_ne!(projected.focus_id("details"), before_back.focus_id("details"));

    // A previous projection clock may have elapsed while preference evidence
    // was absent. Invalidation from new evidence must reproject the cached
    // unique rows, without another load/rebuild/skip or accepting a stale card.
    store.discovery_asked = Some(std::time::Instant::now() - QUEUE_WAIT);
    store.invalidate_discovery_projection();
    assert!(store.bp_discovery_card(0).is_none());
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![94, 95])));

    store.recommendation_preference = super::RecommendationPreference::Awaiting;
    store.invalidate_discovery_projection();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, projected)), None);
    store.bp_discovery_cancel(); // B while the previous publication cannot be acted on.
    store.frames += 1;
    assert!(store.bp_discovery_enter_visit(62));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    assert!(store.bp_discovery_card(0).is_none());

    store.frames += 1;
    store.recommendation_preference = super::RecommendationPreference::Public;
    store.invalidate_discovery_projection();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![94, 95])));
    let restored = store.bp_discovery_card(0).unwrap();
    assert_ne!(restored, projected);
    assert_eq!(restored.focus_id("details"), projected.focus_id("details"));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, projected)), None);
    assert!(rx.try_recv().is_err());

    let take_step = |command| match command {
        client::Command::SkipDiscoveryQueueItem { app_id: 95, owner: 7, request } => request.upgrade().unwrap(),
        _ => panic!("expected last card's exact skip command"),
    };
    let last = store.bp_discovery_card(1).unwrap();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, last)), None);
    let first_step = take_step(rx.try_recv().unwrap());
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &first_step, false)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), None);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, last)), None);
    let retried_step = take_step(rx.try_recv().unwrap());
    assert!(!with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &first_step, true)));
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &retried_step, true)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), Some(2));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), None);
    assert!(rx.try_recv().is_err());

    // Local completion from an exact step is not an empty queue read.
    assert!(store.bp_discovery_enter_visit(63));
    with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, true));
    let restart = match rx.try_recv().unwrap() {
        client::Command::LoadDiscoveryQueueScoped {
            country, rebuild: true, owner: 7, launch_epoch: 11, request,
        } if country == "jp" => request,
        _ => panic!("expected exact explicit rebuild"),
    };
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &restart, &Ok(vec![]))));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![])));
    assert!(store.bp_discovery_card(0).is_none());
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), None);
    assert!(rx.try_recv().is_err()); // Empty is published, not retried or advanced.
}

#[test]
fn discovery_projection_has_no_last_item_while_any_tag_is_unknown() {
    let mut examined = Vec::new();
    let raw = [91, 92, 93];
    assert_eq!(
        resolve_discovery_projection(&raw, |id| {
            examined.push(id);
            match id {
                91 => Some(true),
                92 => None,
                _ => Some(false),
            }
        }),
        None
    );
    assert_eq!(examined, raw);
    assert_eq!(
        resolve_discovery_projection(&raw, |id| Some(id != 93)),
        Some(vec![91, 92])
    );
    assert_eq!(resolve_discovery_projection(&raw, |_| Some(false)), Some(vec![]));
}

#[test]
fn discovery_next_label_switches_to_finish_on_last_item() {
    crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
        assert_eq!(Store::discovery_next_label(0, 6), t!("Next in queue"));
        assert_eq!(Store::discovery_next_label(4, 6), t!("Next in queue"));
        assert_eq!(Store::discovery_next_label(5, 6), t!("Finish queue"));
        assert_eq!(Store::discovery_next_label(0, 1), t!("Finish queue"));
        assert!(Store::discovery_next_label(0, 6).contains("下一个"));
        assert!(Store::discovery_next_label(5, 6).contains("完成"));
    });
}

#[test]
fn discovery_locale_switch_invalidates_projection_and_preserves_reprojected_card_tags() {
    fn with_ctx<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        run: impl FnOnce(&mut Ctx<'_>) -> R,
    ) -> R {
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let client = client::Client::from_sender(tx.clone());
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        run(&mut Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions))
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut store = Store::new(rt.handle().clone(), egui::Context::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
    state.country = "us".into();
    state.connection_attempt = Some(1);
    store.bp_discovery_enter_visit(70);

    let old_card = crate::builtin::with_language(i18n::Lang::English, || {
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let req = match rx.try_recv().unwrap() {
            client::Command::LoadDiscoveryQueueScoped {
                country, rebuild: false, owner: 7, launch_epoch: 11, request,
            } if country == "us" => request,
            _ => panic!("expected scoped discovery queue read"),
        };
        assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &req, &Ok(vec![91, 92]))));
        with_ctx(&state, &tx, |ctx| store.prepare_recommendation_view(ctx));
        store.recommendation_preference =
            super::RecommendationPreference::Known(std::sync::Arc::from([17u32]));
        store.recommendation_item_tags.lock().unwrap().extend([(91, vec![1u32]), (92, vec![2u32])]);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));
        store.bp_discovery_card(0).expect("published card in English")
    });

    crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
        // Switching UI language immediately invalidates the old projection and
        // revokes the prior card lease in the same frame, instead of waiting for
        // big_picture_access() to wipe recommendation_item_tags mid-frame.
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        assert!(store.discovery_projection_pending);
        assert!(store.recommendation_item_tags.lock().unwrap().is_empty());
        assert!(store.bp_discovery_card(0).is_none());
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, old_card)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_toggle_follow(ctx, 91)), None);
        assert_eq!(
            with_ctx(&state, &tx, |ctx| store.bp_discovery_ignore_and_advance(ctx, old_card)),
            None
        );
        assert!(rx.try_recv().is_err());

        // Once the new locale's tag lookup finishes, re-projection publishes a
        // fresh card and same-frame big_picture_access() keeps its tag evidence.
        *store.ratings_busy.lock().unwrap() = false;
        store.ratings_pending.clear();
        store.recommendation_item_tags.lock().unwrap().extend([(91, vec![1u32]), (92, vec![2u32])]);
        store.ratings.lock().unwrap().extend([(91, vec![]), (92, vec![])]);
        store.frames += 1;
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));
        assert!(!store.discovery_projection_pending);
        let new_card = store.bp_discovery_card(0).expect("reprojected card in SimplifiedChinese");
        assert_ne!(new_card, old_card);

        assert_eq!(with_ctx(&state, &tx, |ctx| store.big_picture_access(ctx, 91)), Some(Ok(true)));
        assert!(!store.recommendation_item_tags.lock().unwrap().is_empty());
        assert!(!store.discovery_projection_pending);
        assert_eq!(store.bp_discovery_card(0), Some(new_card));

        // Stale card remains rejected while actions on the fresh card succeed.
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, old_card)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_toggle_follow(ctx, 91)), Some(true));
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::FollowApp { app_id: 91, follow: true })
        ));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, new_card)), None);
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::SkipDiscoveryQueueItem { app_id: 91, owner: 7, .. })
        ));
        assert!(store.bp_discovery_advancing());
    });
}

#[test]
fn native_discovery_previous_discards_ready_step_without_losing_card_focus() {
    fn with_ctx<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        run: impl FnOnce(&mut Ctx<'_>) -> R,
    ) -> R {
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let client = client::Client::from_sender(tx.clone());
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        run(&mut Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions))
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut store = Store::new(rt.handle().clone(), egui::Context::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
    state.country = "us".into();
    state.connection_attempt = Some(1);
    assert!(store.bp_discovery_enter_visit(80));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
    let request = match rx.try_recv().unwrap() {
        client::Command::LoadDiscoveryQueueScoped {
            country, rebuild: false, owner: 7, launch_epoch: 11, request,
        } if country == "us" => request,
        _ => panic!("expected the current queue read"),
    };
    assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(
        ctx, 7, 11, &request, &Ok(vec![0, 91, 91, 92, 0, 92]),
    )));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));

    let mut take_step = |id| match rx.try_recv().unwrap() {
        client::Command::SkipDiscoveryQueueItem { app_id, owner: 7, request } if app_id == id => {
            request.upgrade().expect("in-flight step")
        }
        _ => panic!("expected exact card's skip command"),
    };
    let first = store.bp_discovery_card(0).unwrap();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, first)), None);
    let first_request = take_step(91);
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &first_request, true)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, first)), Some(1));
    assert!(store.bp_discovery_enter_visit(81));

    let second = store.bp_discovery_card(1).unwrap();
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, second)), None);
    let failed = take_step(92);
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &failed, false)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, second)), None);
    assert_eq!(store.bp_discovery_card(1), Some(second));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, second)), None);
    let abandoned = take_step(92);
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &abandoned, true)));
    assert!(store.bp_discovery_advancing());

    // Native Previous is handled before polling: cancel the staged result and
    // use the earlier card's stable focus key, not the abandoned action lease.
    store.bp_discovery_cancel();
    assert!(!store.bp_discovery_advancing());
    assert!(store.bp_discovery_enter_visit(82));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));
    let previous = store.bp_discovery_card(0).unwrap();
    assert_ne!(previous, first);
    assert_eq!(previous.focus_id("bp-dq-next"), first.focus_id("bp-dq-next"));
    assert!(!store.bp_discovery_advancing());
    assert!(!with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &abandoned, true)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, previous)), None);

    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, previous)), None);
    let previous_request = take_step(91);
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &previous_request, true)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, previous)), Some(1));
    assert!(store.bp_discovery_enter_visit(83));
    let last = store.bp_discovery_card(1).unwrap();
    assert_ne!(last, second);
    assert_eq!(last.focus_id("bp-dq-next"), second.focus_id("bp-dq-next"));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), None);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, last)), None);
    let last_request = take_step(92);
    assert!(with_ctx(&state, &tx, |ctx| store.finish_skip(ctx, &last_request, true)));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), Some(2));
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, last)), None);
    assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, last)), None);
    assert!(store.bp_discovery_card(2).is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn m49u_discovery_filter_retires_staged_next_and_preserves_exact_return() {
    fn with_ctx<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        run: impl FnOnce(&mut Ctx<'_>) -> R,
    ) -> R {
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let client = client::Client::from_sender(tx.clone());
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        run(&mut Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions))
    }

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut store = Store::new(rt.handle().clone(), egui::Context::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
    state.country = "us".into();
    state.connection_attempt = Some(1);
    store.bp_discovery_enter_visit(91);
    let read_queue = |command| match command {
        client::Command::LoadDiscoveryQueueScoped { country, rebuild: false,
            owner: 7, launch_epoch: 11, request,
        } if country == "us" => request,
        _ => panic!("expected exact passive queue request"),
    };
    let take_next = |command, id| match command {
        client::Command::SkipDiscoveryQueueItem { app_id, owner: 7, request } if app_id == id => {
            request.upgrade().expect("current step")
        }
        _ => panic!("expected current card's next request"),
    };
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), None);
    let request = read_queue(rx.try_recv().unwrap());
    assert!(with_ctx(&state, &tx, |cx| store.finish_queue_read(
        cx, 7, 11, &request, &Ok(vec![0, 91, 92, 91, 93]),
    )));
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![91, 92, 93])));
    let first = store.bp_discovery_card(0).unwrap();
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_advance(cx, first)), None);
    let step = take_next(rx.try_recv().unwrap(), 91);
    assert!(with_ctx(&state, &tx, |cx| store.finish_skip(cx, &step, true)));
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_poll_advance(cx, first)), Some(1));
    store.bp_discovery_enter_visit(92);
    let second = store.bp_discovery_card(1).unwrap();
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_advance(cx, second)), None);
    let old = take_next(rx.try_recv().unwrap(), 92);
    assert!(with_ctx(&state, &tx, |cx| store.finish_skip(cx, &old, true)));
    assert!(store.bp_discovery_advancing());

    // A new filter with missing classification must not publish a prefix or
    // let the second click's already-confirmed step advance a changed queue.
    store.recommendation_preference = super::RecommendationPreference::Known(std::sync::Arc::from([7u32]));
    store.recommendation_item_tags.lock().unwrap().extend([(91, vec![7]), (92, vec![8])]);
    // Supply classification in memory; do not start the background worker.
    *store.ratings_busy.lock().unwrap() = true;
    store.invalidate_discovery_projection();
    assert!(!store.bp_discovery_advancing());
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), None);
    assert!(store.bp_discovery_card(0).is_none());
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_poll_advance(cx, second)), None);
    assert!(!with_ctx(&state, &tx, |cx| store.finish_queue_read(
        cx, 7, 11, &request, &Ok(vec![91, 92, 93]),
    )));
    assert!(!with_ctx(&state, &tx, |cx| store.finish_skip(cx, &old, true)));
    assert!(rx.try_recv().is_err());

    store.recommendation_item_tags.lock().unwrap().insert(93, vec![8]);
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![92, 93])));
    store.bp_discovery_enter_visit(93); // host starts the replacement projection at its first card
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![92, 93])));
    let replacement = store.bp_discovery_card(0).unwrap();
    assert_eq!(store.discovery_published_app(0), Some(92));
    assert_ne!(replacement.focus_id("bp-dq-next"), second.focus_id("bp-dq-next"));
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_advance(cx, second)), None);
    assert!(rx.try_recv().is_err());

    for (visit, card, app, next_pos) in [(94, replacement, 92, 1), (95, store.bp_discovery_card(1).unwrap(), 93, 2)] {
        let current = store.bp_discovery_card(next_pos - 1).unwrap();
        assert_eq!(current.focus_id("bp-dq-next"), card.focus_id("bp-dq-next"));
        assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_advance(cx, current)), None);
        let step = take_next(rx.try_recv().unwrap(), app);
        assert!(with_ctx(&state, &tx, |cx| store.finish_skip(cx, &step, true)));
        assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_poll_advance(cx, current)), Some(next_pos));
        assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_poll_advance(cx, current)), None);
        store.bp_discovery_enter_visit(visit);
    }
    assert!(store.bp_discovery_card(2).is_none());
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![92, 93])));
    // Returning from exhausted index 2 to last index 1 preserves its card and label.
    store.bp_discovery_enter_visit(96);
    let last = store.bp_discovery_card(1).unwrap();
    assert_eq!(store.discovery_published_app(1), Some(93));
    assert_eq!(Store::discovery_next_label(1, 2), t!("Finish queue"));
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_poll_advance(cx, last)), None);

    store.recommendation_preference = super::RecommendationPreference::Known(std::sync::Arc::from([7u32, 8]));
    store.invalidate_discovery_projection();
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![])));
    assert!(store.bp_discovery_card(0).is_none());
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_advance(cx, last)), None);
    assert!(rx.try_recv().is_err());

    // A late duplicate from the first list must not displace the next
    // passive read, even with identical owner, region, and connection.
    with_ctx(&state, &tx, |cx| store.bp_discovery_ask(cx, false));
    let fresh = read_queue(rx.try_recv().unwrap());
    assert!(!with_ctx(&state, &tx, |cx| store.finish_queue_read(
        cx, 7, 11, &request, &Ok(vec![94]),
    )));
    assert!(with_ctx(&state, &tx, |cx| store.finish_queue_read(
        cx, 7, 11, &fresh, &Ok(vec![]),
    )));
    assert_eq!(with_ctx(&state, &tx, |cx| store.bp_discovery_state(cx)), Some(Ok(vec![])));
    assert!(store.bp_discovery_card(0).is_none());
    assert!(rx.try_recv().is_err());
}
