//! Store: microtrailers on hover, adapted from upstream work by `madonchik123`
//! (PR #64 `2e6e660` & PR #113 `c23b851`).
//!
//! A card's art swaps into the game's short silent clip while the pointer rests
//! on it. Guarded with `video::supported()` and failure tracking so Linux/Windows
//! hosts without a video backend keep static art cleanly without memory churn.

use super::{Load, Store};
use egui::{Color32, CornerRadius, Rect, Ui, pos2};
use model::AppId;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const PREFERENCES_REFRESH: Duration = Duration::from_secs(20);
const PREFERENCES_AGE: Duration = Duration::from_secs(30);
const PREFERENCES_TIMEOUT: Duration = Duration::from_secs(13);
const PREFERENCES_POLL: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: model::SteamId,
    epoch: u64,
    connection: u64,
}

impl Scope {
    fn current(state: &client::State) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(state)?;
        // The attempt belongs to pre-authentication. State::apply clears it
        // on accepted LoggedIn, while the floor identifies the last attempt
        // (zero is valid for the established unscoped login route).
        // The current catalogue epoch is the accepted LaunchEpoch fence,
        // not a requirement to have a populated catalogue. LoggedIn and
        // non-online Link clear it before the next authenticated epoch.
        Some(Self { owner, epoch: state.launch_epoch,
            connection: state.store_preferences_connection()? })
    }
}

struct Pending {
    _lease: Arc<()>,
    reply: oneshot::Receiver<Result<client::StoreAccountPreferences, String>>,
    deadline: Instant,
}

/// Per-session, in-memory readback; navigation may stop a player without
/// forgetting a fresh preference. No account or video operations in tests.
#[derive(Default)]
pub(super) struct Preferences {
    scope: Option<Scope>,
    pending: Option<Pending>,
    observed: Option<(bool, Instant)>,
    tag_ids: Option<(Arc<[u32]>, Instant)>,
    next_read: Option<Instant>,
    refresh: client::state::StorePreferencesRefresh,
    wanted: bool,
    // A lost current receipt is distinct from a first public fallback.
    require_tags: bool,
}

impl Preferences {
    fn sync(&mut self, scope: Option<Scope>) -> bool {
        if self.scope == scope {
            return false;
        }
        let require_tags = self.scope.is_some() || self.require_tags;
        *self = Self { scope, require_tags, ..Self::default() };
        true
    }

    fn observe_change(&mut self, revision: u64, now: Instant) -> bool {
        if self.scope.is_none() || !self.refresh.observe(revision, now) { return false; }
        // Revoke evidence synchronously, even if a prior reply is already in
        // the channel. Neither missing nor partial notifications grant a clip.
        self.pending = None;
        self.observed = None;
        self.tag_ids = None;
        self.require_tags = true;
        self.next_read = None;
        true
    }

    fn allows(&self, now: Instant) -> bool {
        // Automatic playback is optional. Missing/ambiguous wire flags,
        // failures and stale observations are not permission to start a clip.
        self.observed.is_some_and(|(disabled, valid_until)| !disabled && now < valid_until)
    }

    fn expire_tag_ids(&mut self, now: Instant) -> bool {
        if self.tag_ids.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.tag_ids = None;
            self.require_tags = true;
            return true;
        }
        false
    }

    fn tag_ids(&mut self, now: Instant) -> Option<(Arc<[u32]>, Instant)> {
        self.expire_tag_ids(now);
        self.tag_ids.clone()
    }

    fn read(&mut self, now: Instant) -> Option<client::Command> {
        let scope = self.scope?;
        if !self.wanted || self.pending.is_some() || self.next_read.is_some_and(|next| next > now)
            || self.refresh.deadline().is_some_and(|due| due > now) {
            return None;
        }
        let lease = Arc::new(());
        let (tx, reply) = oneshot::channel();
        let request = Arc::downgrade(&lease);
        self.pending = Some(Pending { _lease: lease, reply, deadline: now + PREFERENCES_TIMEOUT });
        self.refresh.sent(now);
        Some(client::Command::StoreAccountPreferences {
            owner: scope.owner,
            launch_epoch: scope.epoch,
            request,
            reply: client::StoreAccountPreferencesReply::new(tx),
        })
    }

    fn poll(&mut self, now: Instant) -> bool {
        let Some(pending) = &mut self.pending else { return false };
        let observed = if now >= pending.deadline {
            None
        } else {
            match pending.reply.try_recv() {
                Ok(Ok(prefs)) => Some(prefs),
                Err(oneshot::error::TryRecvError::Empty) => return false,
                Ok(Err(_)) | Err(oneshot::error::TryRecvError::Closed) => None,
            }
        };
        self.pending = None;
        let until = now + PREFERENCES_AGE;
        self.observed = observed.and_then(|prefs| prefs.disable_microtrailers)
            .map(|disabled| (disabled, until));
        self.require_tags |= self.tag_ids.is_some();
        self.tag_ids = observed.and_then(|prefs| prefs.excluded_tag_ids)
            .map(|tags| (Arc::from(tags.as_slice()), until));
        if self.tag_ids.is_some() { self.require_tags = true; }
        self.next_read = Some(now + PREFERENCES_REFRESH);
        true
    }
}

/// How long the pointer rests on a card before its clip starts (seconds).
const DELAY: Duration = Duration::from_millis(450);
/// Cooldown before retrying the same failing microtrailer source.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);
/// Maximum number of failing microtrailer sources retained per session.
const FAILURE_CACHE_LIMIT: usize = 64;

struct FailedClip {
    id: AppId,
    source: String,
    retry_at: Instant,
}

#[derive(Default)]
pub(super) struct Micro {
    /// The card under the pointer, and since when.
    hovered: Option<(AppId, egui::Id, egui::ViewportId, Instant)>,
    /// At most one active decoded clip at a time across the entire Store.
    player: Option<(AppId, String, video::Player)>,
    /// Bounded, source-aware cooldowns for clips that failed to decode or download.
    failed: Vec<FailedClip>,
    /// A card was hovered this frame (else the active clip is dropped).
    seen: bool,
}

impl Micro {
    fn dwell(&mut self, id: AppId, card: egui::Id, viewport: egui::ViewportId, now: Instant) -> Duration {
        self.seen = true;
        let since = match self.hovered {
            Some((old_id, old_card, old_viewport, since))
                if (old_id, old_card, old_viewport) == (id, card, viewport) => since,
            _ => {
                self.player = None;
                self.hovered = Some((id, card, viewport, now));
                now
            }
        };
        DELAY.saturating_sub(now.saturating_duration_since(since))
    }

    fn prune_expired_failures(&mut self, now: Instant) {
        self.failed.retain(|entry| now < entry.retry_at);
    }

    fn is_failed(&mut self, id: AppId, source: &str, now: Instant) -> bool {
        self.prune_expired_failures(now);
        self.failed.iter().any(|entry| entry.id == id && entry.source == source)
    }

    fn record_failure(&mut self, id: AppId, source: impl Into<String>, now: Instant) {
        let source = source.into();
        self.prune_expired_failures(now);
        let retry_at = now + FAILURE_COOLDOWN;
        if let Some(pos) = self.failed.iter().position(|entry| entry.id == id && entry.source == source) {
            self.failed.remove(pos);
        } else if self.failed.len() >= FAILURE_CACHE_LIMIT {
            if let Some(oldest) = self.failed.iter().enumerate()
                .min_by_key(|(_, entry)| entry.retry_at)
                .map(|(idx, _)| idx)
            {
                self.failed.remove(oldest);
            }
        }
        self.failed.push(FailedClip { id, source, retry_at });
    }

    pub(super) fn stop(&mut self) {
        self.hovered = None;
        self.player = None;
        self.seen = false;
    }
}

impl Store {
    pub(super) fn sync_micro_scope(&mut self, state: &client::State) {
        if self.micro_preferences.sync(Scope::current(state)) {
            self.micro_preferences.refresh = client::state::StorePreferencesRefresh::with_revision(state.store_preferences_revision);
            self.micro_preferences.require_tags |= state.store_preferences_revision != 0;
            self.micro = Micro::default();
            // Same account plus a new transport is a different search lease.
            self.retire_native_search();
            self.sync_recommendation_preference();
        } else if self.micro_preferences.observe_change(state.store_preferences_revision, Instant::now()) {
            self.micro.stop();
            self.sync_native_search_account_tags(None);
            self.sync_recommendation_preference();
            self.egui.request_repaint();
        }
    }

    fn sync_recommendation_preference(&mut self) {
        use super::RecommendationPreference::*;
        let next = match self.micro_preferences.tag_ids.as_ref() {
            Some((ids, _)) => Known(ids.clone()),
            None if self.micro_preferences.scope.is_some() && self.micro_preferences.require_tags => Awaiting,
            None => Public,
        };
        if self.recommendation_preference != next {
            self.recommendation_preference = next;
            self.home_platforms.retire();
            self.invalidate_discovery_projection();
            self.micro.stop();
            self.egui.request_repaint();
        }
    }

    pub(super) fn retire_recommendation_preferences(&mut self) {
        self.micro_preferences.sync(None);
        self.sync_recommendation_preference();
    }

    pub(super) fn prepare_recommendation_preferences(&mut self, state: &client::State) {
        self.sync_micro_scope(state);
        self.refresh_micro_readback(Instant::now());
        if self.micro_preferences.scope.is_some() {
            self.micro_preferences.wanted = true;
            // The registry tick submits the shared lease and schedules its
            // existing bounded poll/refresh deadline.
        }
    }

    /// Native Search and Micro use the same current-session preference read,
    /// including one in-flight request, timeout, owner and reconnect fence.
    pub(super) fn native_search_tag_ids(&mut self, ctx: &extensions::Ctx<'_>) -> Option<Arc<[u32]>> {
        self.sync_micro_scope(ctx.state);
        self.micro_preferences.wanted = true;
        self.tick_micro_preferences(ctx);
        let now = Instant::now();
        let (tags, until) = self.micro_preferences.tag_ids(now)?;
        self.egui.request_repaint_after(until.saturating_duration_since(now));
        Some(tags)
    }

    // A hover paint can receive the reply before the registry tick. Both
    // consumers must project the same receipt/expiry to the search lease;
    // a paint must never consume it and leave the old tag admission active.
    fn refresh_micro_readback(&mut self, now: Instant) {
        let latest = self.micro_preferences.poll(now);
        let expired = self.micro_preferences.expire_tag_ids(now);
        if latest || expired {
            let tags = self.micro_preferences.tag_ids.as_ref().map(|(ids, _)| ids.clone());
            self.sync_native_search_account_tags(tags);
            self.sync_recommendation_preference();
            self.egui.request_repaint();
        }
        if !self.micro_preferences.allows(now) {
            self.micro.stop();
        }
    }

    pub(super) fn tick_micro_preferences(&mut self, ctx: &extensions::Ctx<'_>) {
        self.sync_micro_scope(ctx.state);
        let now = Instant::now();
        self.refresh_micro_readback(now);
        let preferences = &mut self.micro_preferences;
        if let Some(cmd) = preferences.read(now) {
            ctx.send(cmd);
        }
        if std::mem::take(&mut preferences.wanted) {
            if let Some(pending) = &preferences.pending {
                self.egui.request_repaint_after(PREFERENCES_POLL.min(pending.deadline.saturating_duration_since(now)));
            } else if let Some(next) = preferences.refresh.deadline().or(preferences.next_read) {
                self.egui.request_repaint_after(next.saturating_duration_since(now));
            }
        }
    }

    /// Reuse the Store's single player for the native Store tab's visible card.
    pub(crate) fn native_store_micro(&mut self, ctx: &extensions::Ctx<'_>, ui: &Ui, id: AppId,
        card: egui::Id, img: Rect, corner: CornerRadius)
    {
        self.prepare_recommendation_view(ctx);
        if self.recommendation_shown(id) != Some(true) {
            self.micro.stop();
            return;
        }
        self.micro(ui, id, card, img, corner, true);
    }

    /// Draw a hovering microtrailer over `img` when the pointer rests on card `id`.
    pub(super) fn micro(&mut self, ui: &Ui, id: AppId, card: egui::Id, img: Rect, corner: CornerRadius, hovered: bool) {
        if !hovered || id == 0 || !ui.is_enabled() || !ui.is_visible() || !ui.is_rect_visible(img) || !video::supported()
            || self.micro_preferences.scope.is_none()
            || crate::bigpicture::is_reduced_motion_ctx(ui.ctx()) || !crate::bigpicture::handoff::focused(ui.ctx())
            || self.safe(id) != Some(true)
        {
            return;
        }
        let now = Instant::now();
        self.micro_preferences.wanted = true;
        self.refresh_micro_readback(now);
        if !self.micro_preferences.allows(now)
            || self.recommendation_tag_visible(id) != Some(true) {
            self.micro.stop();
            return;
        }
        let delay = self.micro.dwell(id, card, ui.ctx().viewport_id(), now);
        if !delay.is_zero() {
            ui.ctx().request_repaint_after(delay);
            return;
        }
        if self.micro.player.is_none() {
            let Some(info) = self.browse_info(id) else {
                // Only keep checking while BrowseInfo is loading, not after a failure.
                if self.browse.get(&id).is_some_and(|s| matches!(&*s.lock().unwrap(), Load::Loading)) {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
                }
                return;
            };
            let Some(url) = info.trailers.iter().find_map(|t| t.micro_mp4.clone()) else { return };
            if self.micro.is_failed(id, &url, now) {
                return;
            }
            let opts = video::Options { autoplay: true, muted: true, volume: 0.0, looping: true, width: 480 };
            let player = video::Player::new(&self.rt, ui.ctx(), video::Source::Mp4(url.clone()), opts);
            self.micro.player = Some((id, url, player));
        }
        let failed = {
            let Some((_, _, p)) = self.micro.player.as_mut() else { return };
            p.poll(ui.ctx());
            p.status() == video::Status::Failed
        };
        if failed {
            if let Some((failed_id, failed_source, _)) = self.micro.player.take() {
                self.micro.record_failure(failed_id, failed_source, now);
            }
            return;
        }
        let Some((_, _, p)) = self.micro.player.as_mut() else { return };
        if let Some((tex, size)) = p.texture() {
            // Cover the card art (crop sides or top/bottom cleanly to preserve aspect).
            let (want, have) = (img.width() / img.height().max(1.0), size.x / size.y.max(1.0));
            let uv = if have > want {
                let w = want / have;
                Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
            } else {
                let h = have / want;
                Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0))
            };
            let painter = ui.painter_at(img);
            painter.add(egui::epaint::RectShape::filled(img, corner, Color32::WHITE).with_texture(tex, uv));
        }
    }

    /// Drop any clip whose card is no longer hovered.
    pub(super) fn micro_end_frame(&mut self) {
        if !std::mem::take(&mut self.micro.seen) {
            self.micro.stop();
        }
    }
}

#[cfg(test)]
mod preference_tests {
    use super::*;

    fn scope(owner: u64, epoch: u64, connection: u64) -> Scope {
        Scope { owner, epoch, connection }
    }

    // Inject only a synthetic response; this fixture never contacts Steam.
    fn pending(prefs: &mut Preferences, now: Instant) -> oneshot::Sender<Result<client::StoreAccountPreferences, String>> {
        let (tx, reply) = oneshot::channel();
        prefs.pending = Some(Pending { _lease: Arc::new(()), reply, deadline: now + PREFERENCES_TIMEOUT });
        tx
    }

    fn flag(disabled: Option<bool>) -> Result<client::StoreAccountPreferences, String> {
        Ok(client::StoreAccountPreferences { disable_microtrailers: disabled, ..Default::default() })
    }

    fn logged_in(owner: u64) -> client::Event {
        client::Event::LoggedIn { steam_id: owner, account: "fixture".into() }
    }

    #[test]
    fn w52_micro_scope_accepts_the_real_login_sequence_and_rejects_reconnect_gap() {
        use client::{Event, Link};
        let mut state = client::State::default();
        let owner = 76561197960265735;
        let other = owner + 1;
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::ConnectingScoped { attempt: 9 });
        assert_eq!(state.connection_attempt, Some(9));
        assert_eq!(Scope::current(&state), None);
        state.apply(&logged_in(owner));
        assert_eq!(state.connection_attempt, None);
        assert_eq!(state.connection_attempt_floor, 9);
        assert_eq!(state.catalog_license_epoch, 0);
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::LaunchEpoch { owner: other, epoch: 11 });
        assert_eq!(state.catalog_license_epoch, 0);
        state.apply(&Event::LaunchEpoch { owner, epoch: 11 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(Scope::current(&state), Some(scope(owner, 11, 9)));
        assert!(state.current_catalog_license.is_none()); // no catalogue completion needed

        // A stale attempt cannot retire or grant a current login.
        state.apply(&Event::ConnectingScoped { attempt: 9 });
        assert_eq!(Scope::current(&state), Some(scope(owner, 11, 9)));
        // A normal same-account LoggedIn clears the old current epoch even
        // when Link is still Online and the old numerical launch_epoch remains.
        state.apply(&logged_in(owner));
        assert!(state.online());
        assert_eq!(state.launch_epoch, 11);
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::LaunchEpoch { owner, epoch: 11 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::LaunchEpoch { owner, epoch: 12 });
        assert_eq!(Scope::current(&state), Some(scope(owner, 12, 9)));

        state.apply(&Event::Link(Link::Offline));
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::Link(Link::Online));
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::LaunchEpoch { owner, epoch: 13 });
        assert_eq!(Scope::current(&state), Some(scope(owner, 13, 9)));
        state.apply(&Event::ConnectingScoped { attempt: 10 });
        assert_eq!(state.connection_attempt, Some(10));
        assert_eq!(Scope::current(&state), None);
        state.apply(&logged_in(other));
        assert_eq!(state.connection_attempt, None);
        assert_eq!(Scope::current(&state), None);
        state.apply(&Event::LaunchEpoch { owner: other, epoch: 14 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(Scope::current(&state), Some(scope(other, 14, 10)));
        state.apply(&Event::LoggedIn { steam_id: other, account: "demo".into() });
        state.apply(&Event::LaunchEpoch { owner: other, epoch: 15 });
        assert_eq!(Scope::current(&state), None);

        // The native unscoped authentication path has no positive attempt
        // floor. An accepted, matching epoch still supplies real authority.
        let mut unscoped = client::State::default();
        unscoped.apply(&Event::Connecting);
        unscoped.apply(&logged_in(owner));
        unscoped.apply(&Event::LaunchEpoch { owner, epoch: 1 });
        unscoped.apply(&Event::Link(Link::Online));
        assert_eq!(unscoped.connection_attempt_floor, 0);
        assert_eq!(Scope::current(&unscoped), Some(scope(owner, 1, 0)));
    }

    #[test]
    fn w52_micro_real_auth_retirement_clears_autoplay_tags_and_search_lease() {
        use client::{Event, Link};
        // Same existing offline Store fixture pattern: runtime is never
        // driven and the only spawned futures below are synthetic pending.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut store = Store::new(rt.handle().clone(), egui::Context::default());
        let owner = 76561197960265735;
        let now = Instant::now();
        let mut state = client::State::default();
        state.apply(&Event::ConnectingScoped { attempt: 1 });
        state.apply(&logged_in(owner));
        state.apply(&Event::LaunchEpoch { owner, epoch: 4 });
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, Some(scope(owner, 4, 1)));
        assert!(!store.micro_preferences.allows(now));

        // Real scoped command is constructed but never sent.
        store.micro_preferences.wanted = true;
        let Some(client::Command::StoreAccountPreferences { owner: actual_owner,
                launch_epoch, request, .. }) = store.micro_preferences.read(now)
            else { panic!("accepted login must schedule the scoped read") };
        assert_eq!((actual_owner, launch_epoch), (owner, 4));
        assert_eq!(request.strong_count(), 1);
        assert!(store.micro_preferences.read(now).is_none());
        // Replace the synthetic unsent receiver with a controlled response.
        assert!(pending(&mut store.micro_preferences, now).send(flag(Some(false))).is_ok());
        store.refresh_micro_readback(now);
        assert!(store.micro_preferences.allows(now));
        assert_eq!(request.strong_count(), 0);

        // StoreAccountExcludedTags' constructor is crate-private in client.
        // Inject the synthetic already-decoded tag identity projection, then
        // exercise the actual production parent search projection/lease.
        let tags: Arc<[u32]> = Arc::from([7]);
        store.micro_preferences.tag_ids = Some((tags.clone(), now + PREFERENCES_AGE));
        let response = serde_json::json!({"response":{"metadata":{"total_matching_records":200},
            "store_items":[
                {"id":17,"appid":17,"item_type":0,"name":"A","tags":[{"tagid":7}]},
                {"id":18,"appid":18,"item_type":0,"name":"B","tags":[{"tagid":11}]},
                {"id":19,"appid":19,"item_type":0,"name":"C","tags":[]},
                {"id":20,"appid":20,"item_type":0,"name":"Unknown tags"}
            ]}}).to_string();
        let page = store::query::decode_suggestion_response(response.as_bytes(), 19).unwrap().0;
        assert_eq!(page.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), [17,18,19,20]);
        let (observed, _) = store.micro_preferences.tag_ids(now).unwrap();
        let projected = super::super::project_native_search_tags(page.clone(), Some(observed.as_ref())).unwrap();
        assert_eq!(projected.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), [18, 19]);
        assert_eq!(super::super::project_native_search_tags(page.clone(), None).unwrap().store_total, None);
        assert!(store.poll_native_search("fixture", vec![], Some(tags.clone()),
            |_,_,_,_|std::future::pending()).is_none());
        let old_page = store.native_search.as_ref().unwrap().slot.clone();
        *old_page.lock().unwrap() = super::super::Load::Ready(page.clone());
        assert!(store.poll_native_search("fixture", vec![], Some(tags.clone()),
            |_,_,_,_|std::future::pending()).unwrap().is_ok());
        let ticket = store.native_search_next().unwrap();
        assert!(store.begin_native_search_next("fixture", vec![], ticket,
            |_,_,_,_|std::future::pending()));
        assert!(store.native_search.as_ref().unwrap().extension.is_some());

        // Paint-side consumption of a current absent/error reply publishes
        // the lost tag evidence immediately, invalidates continuation, and
        // stops optional autoplay instead of using last known true.
        let later = now + PREFERENCES_REFRESH;
        let _ = store.micro.dwell(18, egui::Id::new("fixture"), egui::ViewportId::ROOT, later);
        assert!(store.micro.hovered.is_some());
        assert!(pending(&mut store.micro_preferences, later).send(flag(None)).is_ok());
        store.refresh_micro_readback(later);
        assert!(!store.micro_preferences.allows(later));
        assert!(store.micro.hovered.is_none());
        assert!(store.micro_preferences.tag_ids(later).is_none());
        assert!(store.native_search.as_ref().unwrap().account_tags.is_none());
        assert!(store.native_search.as_ref().unwrap().extension.is_none());
        assert_ne!(store.native_search_next().unwrap().generation, ticket.generation);

        // Warm current playback/tag state and start another bounded read.
        assert!(pending(&mut store.micro_preferences, later).send(flag(Some(false))).is_ok());
        store.refresh_micro_readback(later);
        assert!(store.micro_preferences.allows(later));
        store.micro_preferences.tag_ids = Some((tags.clone(), later + PREFERENCES_AGE));
        store.sync_native_search_account_tags(Some(tags));
        let _ = store.micro.dwell(18, egui::Id::new("fixture"), egui::ViewportId::ROOT, later);
        let late = pending(&mut store.micro_preferences, later);
        let held = Arc::downgrade(&store.micro_preferences.pending.as_ref().unwrap()._lease);
        assert_eq!(held.strong_count(), 1);
        state.apply(&logged_in(owner)); // old numeric epoch, still Link::Online
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, None);
        assert!(!store.micro_preferences.allows(later));
        assert!(store.micro_preferences.tag_ids(later).is_none());
        assert!(store.micro.hovered.is_none());
        assert!(store.native_search.is_none());
        assert_eq!(held.strong_count(), 0);
        assert!(late.send(flag(Some(false))).is_err());
        *old_page.lock().unwrap() = super::super::Load::Ready(page);
        assert!(store.native_search_provider_generation().is_none());
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, None);
        state.apply(&Event::LaunchEpoch { owner, epoch: 5 });
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, Some(scope(owner, 5, 1)));
        assert!(!store.micro_preferences.allows(later));
        assert!(store.micro_preferences.tag_ids(later).is_none());
        assert!(!store.begin_native_search_next("fixture", vec![], ticket,
            |_,_,_,_|std::future::pending()));
        assert!(pending(&mut store.micro_preferences, later).send(flag(Some(true))).is_ok());
        store.refresh_micro_readback(later);
        assert!(!store.micro_preferences.allows(later));
        assert!(pending(&mut store.micro_preferences, later).send(flag(Some(false))).is_ok());
        store.refresh_micro_readback(later);
        assert!(store.micro_preferences.allows(later));
        store.micro_preferences.tag_ids = Some((Arc::from([11]), later + PREFERENCES_AGE));
        let disconnected_reply = pending(&mut store.micro_preferences, later);
        state.apply(&Event::Link(Link::Offline));
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, None);
        assert!(!store.micro_preferences.allows(later));
        assert!(store.micro_preferences.tag_ids(later).is_none());
        assert!(disconnected_reply.send(flag(Some(false))).is_err());
        assert!(store.micro_preferences.read(later).is_none());
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        assert_eq!(store.micro_preferences.scope, None);
    }

    #[test]
    fn m24c_current_tag_projection_retires_discovery_and_old_micro_reply() {
        use super::super::{RecommendationPreference, recommendation_tag_gate};
        let now = Instant::now();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut store = Store::new(rt.handle().clone(), egui::Context::default());
        store.micro_preferences.sync(Some(scope(21,4,1)));
        store.micro_preferences.tag_ids = Some((Arc::from([7]), now + PREFERENCES_AGE));
        store.sync_recommendation_preference();
        assert_eq!(recommendation_tag_gate(&store.recommendation_preference,Some(&[7])),Some(false));
        assert_eq!(recommendation_tag_gate(&store.recommendation_preference,Some(&[11])),Some(true));
        store.replace_discovery_queue(Some(Ok(vec![42,43])));
        store.bp_discovery_enter_visit(1);
        let old_card = store.bp_discovery_card(0).unwrap();
        let before = store.bp_platform_revision();
        let late = pending(&mut store.micro_preferences, now);
        assert!(store.micro_preferences.observe_change(1,now));
        store.sync_recommendation_preference();
        assert_eq!(store.recommendation_preference, RecommendationPreference::Awaiting);
        assert!(store.bp_discovery_card(0).is_none());
        assert!(store.bp_platform_revision() > before);
        assert!(late.send(flag(Some(false))).is_err());
        store.micro_preferences.tag_ids = Some((Arc::from([11]), now + PREFERENCES_AGE));
        store.sync_recommendation_preference();
        assert_eq!(recommendation_tag_gate(&store.recommendation_preference, Some(&[7])),Some(true));
        assert_eq!(recommendation_tag_gate(&store.recommendation_preference, Some(&[11])),Some(false));
        assert!(store.bp_discovery_card(0).is_none());
        assert_ne!(store.bp_discovery_card(0), Some(old_card));
        assert!(store.micro_preferences.sync(None));
        store.sync_recommendation_preference();
        assert!(store.micro_preferences.sync(Some(scope(22,5,2))));
        store.sync_recommendation_preference();
        assert_eq!(store.recommendation_preference, RecommendationPreference::Awaiting);
    }

    #[test]
    fn m24_micro_change_stops_cached_permission_and_rejects_queued_old_reply() {
        let now = Instant::now();
        let mut prefs = Preferences::default();
        prefs.sync(Some(scope(21, 4, 1)));
        prefs.wanted = true;
        let _old_command = prefs.read(now).unwrap();
        assert!(pending(&mut prefs, now).send(flag(Some(false))).is_ok());
        assert!(prefs.poll(now));
        assert!(prefs.allows(now));
        prefs.tag_ids = Some((Arc::from([7]), now + PREFERENCES_AGE));
        assert!(pending(&mut prefs, now).send(flag(Some(false))).is_ok());
        assert!(prefs.observe_change(1, now));
        assert!(!prefs.poll(now)); // the queued old allowing response has no receiver
        assert!(!prefs.allows(now));
        assert!(prefs.tag_ids(now).is_none());
        assert!(prefs.read(now).is_none());
        let due = prefs.refresh.deadline().unwrap();
        assert!(prefs.observe_change(2, now + Duration::from_millis(1)));
        assert_eq!(prefs.refresh.deadline(), Some(due));
        assert!(prefs.read(due).is_some());
        assert!(pending(&mut prefs, due).send(flag(None)).is_ok());
        assert!(prefs.poll(due));
        assert!(!prefs.allows(due)); // incomplete refresh is not a permission
        assert!(prefs.observe_change(3, due + Duration::from_millis(1)));
        let next = prefs.refresh.deadline().unwrap();
        assert!(pending(&mut prefs, next).send(flag(Some(true))).is_ok());
        assert!(prefs.poll(next));
        assert!(!prefs.allows(next));
    }

    #[test]
    fn micro_failure_cache_bounded_and_source_aware() {
        use client::{Event, Link};
        let now = Instant::now();
        let mut micro = Micro::default();
        let card = egui::Id::new("featured");
        let viewport = egui::ViewportId::ROOT;
        let src_a = "https://cdn.example/42/a.mp4";
        let src_b = "https://cdn.example/42/b.mp4";

        // Continuous hover after a transient failure stays in cooldown without a retry storm.
        assert_eq!(micro.dwell(42, card, viewport, now), DELAY);
        let failed_at = now + DELAY;
        assert_eq!(micro.dwell(42, card, viewport, failed_at), Duration::ZERO);
        micro.record_failure(42, src_a, failed_at);
        for offset in [Duration::ZERO, Duration::from_millis(16), FAILURE_COOLDOWN - Duration::from_millis(1)] {
            let t = failed_at + offset;
            assert_eq!(micro.dwell(42, card, viewport, t), Duration::ZERO);
            assert!(micro.is_failed(42, src_a, t));
        }

        // Leaving and re-hovering during cooldown still respects the active cooldown.
        micro.stop();
        assert!(micro.is_failed(42, src_a, failed_at + Duration::from_secs(1)));

        // Switching to a different trailer source for the same AppId recovers immediately.
        assert!(!micro.is_failed(42, src_b, failed_at + Duration::from_secs(1)));
        assert!(micro.is_failed(42, src_a, failed_at + Duration::from_secs(1)));

        // Cooldown expiration recovers the original source and prunes the stale entry.
        let recovered_at = failed_at + FAILURE_COOLDOWN;
        assert!(!micro.is_failed(42, src_a, recovered_at));
        assert!(micro.failed.is_empty());

        // Exceeding FAILURE_CACHE_LIMIT stays bounded and evicts the oldest cooldowns first.
        let overflow = 5usize;
        let total = FAILURE_CACHE_LIMIT + overflow;
        for i in 0..total {
            let id = 1_000 + i as AppId;
            let t = recovered_at + Duration::from_millis(i as u64);
            micro.record_failure(id, format!("https://cdn.example/{id}.mp4"), t);
            assert!(micro.failed.len() <= FAILURE_CACHE_LIMIT);
        }
        let check_at = recovered_at + Duration::from_millis(total as u64);
        assert_eq!(micro.failed.len(), FAILURE_CACHE_LIMIT);
        for i in 0..overflow {
            let id = 1_000 + i as AppId;
            assert!(!micro.is_failed(id, &format!("https://cdn.example/{id}.mp4"), check_at));
        }
        for i in overflow..total {
            let id = 1_000 + i as AppId;
            assert!(micro.is_failed(id, &format!("https://cdn.example/{id}.mp4"), check_at));
        }

        // Refreshing an existing failing source does not grow the cache or evict another entry.
        let newest_id = 1_000 + (total - 1) as AppId;
        let oldest_retained_id = 1_000 + overflow as AppId;
        micro.record_failure(newest_id, format!("https://cdn.example/{newest_id}.mp4"), check_at);
        assert_eq!(micro.failed.len(), FAILURE_CACHE_LIMIT);
        assert!(micro.is_failed(oldest_retained_id, &format!("https://cdn.example/{oldest_retained_id}.mp4"), check_at));

        // Account or connection scope changes clear the failure cache via Store::sync_micro_scope.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut store = Store::new(rt.handle().clone(), egui::Context::default());
        let owner = 76561197960265735;
        let other = owner + 1;
        let mut state = client::State::default();
        state.apply(&Event::ConnectingScoped { attempt: 1 });
        state.apply(&logged_in(owner));
        state.apply(&Event::LaunchEpoch { owner, epoch: 4 });
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        store.micro.record_failure(42, src_a, check_at);
        assert!(store.micro.is_failed(42, src_a, check_at));

        // New connection for the same account clears failures.
        state.apply(&Event::ConnectingScoped { attempt: 2 });
        state.apply(&logged_in(owner));
        state.apply(&Event::LaunchEpoch { owner, epoch: 5 });
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        assert!(store.micro.failed.is_empty());
        assert!(!store.micro.is_failed(42, src_a, check_at));

        // Switching accounts also clears failures.
        store.micro.record_failure(42, src_a, check_at);
        assert!(store.micro.is_failed(42, src_a, check_at));
        state.apply(&Event::ConnectingScoped { attempt: 3 });
        state.apply(&logged_in(other));
        state.apply(&Event::LaunchEpoch { owner: other, epoch: 6 });
        state.apply(&Event::Link(Link::Online));
        store.sync_micro_scope(&state);
        assert!(store.micro.failed.is_empty());
        assert!(!store.micro.is_failed(42, src_a, check_at));
    }

    #[test]
    fn w52_microtrailer_dwell_is_kept_only_for_the_same_visible_card() {
        let now = Instant::now();
        let mut micro = Micro::default();
        let first = egui::Id::new("featured");
        let duplicate_app_card = egui::Id::new("discovery");
        let viewport = egui::ViewportId::ROOT;
        assert_eq!(micro.dwell(42, first, viewport, now), DELAY);
        assert_eq!(micro.dwell(42, first, viewport, now + DELAY), Duration::ZERO);
        assert_eq!(micro.dwell(42, duplicate_app_card, viewport, now + DELAY), DELAY);
        micro.stop(); // Pointer/page/scope loss drops the old claim.
        assert_eq!(micro.dwell(42, duplicate_app_card, viewport, now + DELAY * 2), DELAY);
    }

    #[test]
    fn w52_microtrailers_require_current_readback_and_stop_on_explicit_disable() {
        let now = Instant::now();
        let mut prefs = Preferences::default();
        prefs.sync(Some(scope(21, 4, 1)));
        assert!(!prefs.allows(now));

        assert!(pending(&mut prefs, now).send(flag(Some(false))).is_ok());
        assert!(prefs.poll(now));
        assert!(prefs.allows(now + PREFERENCES_AGE - Duration::from_millis(1)));
        assert!(!prefs.allows(now + PREFERENCES_AGE));

        let refresh = now + PREFERENCES_REFRESH;
        assert!(pending(&mut prefs, refresh).send(flag(Some(true))).is_ok());
        assert!(prefs.poll(refresh));
        assert!(!prefs.allows(refresh));
        assert!(pending(&mut prefs, refresh).send(flag(None)).is_ok());
        assert!(prefs.poll(refresh));
        assert!(!prefs.allows(refresh));
        assert!(pending(&mut prefs, refresh).send(flag(Some(false))).is_ok());
        assert!(prefs.poll(refresh + PREFERENCES_TIMEOUT));
        assert!(!prefs.allows(refresh + PREFERENCES_TIMEOUT));
    }

    #[test]
    fn w52_search_tags_share_read_and_retire_expired_or_replaced_owner() {
        let now = Instant::now();
        let mut prefs = Preferences::default();
        let a = scope(21, 4, 1);
        let b = scope(22, 5, 2);
        assert!(prefs.sync(Some(a)));
        assert!(prefs.tag_ids(now).is_none());
        prefs.tag_ids = Some((Arc::from([7, 11]), now + PREFERENCES_AGE));
        assert_eq!(&*prefs.tag_ids(now).unwrap().0, &[7, 11]);

        // An explicit empty set is known; a missing/rejected reply is not.
        prefs.tag_ids = Some((Arc::from([]), now + PREFERENCES_AGE));
        assert!(prefs.tag_ids(now).unwrap().0.is_empty());
        assert!(prefs.tag_ids(now + PREFERENCES_AGE).is_none());
        prefs.tag_ids = Some((Arc::from([7, 11]), now + PREFERENCES_AGE));
        assert!(pending(&mut prefs, now).send(Err("unavailable".into())).is_ok());
        assert!(prefs.poll(now));
        assert!(prefs.tag_ids(now).is_none());

        prefs.tag_ids = Some((Arc::from([7, 11]), now + PREFERENCES_AGE));
        let stale = pending(&mut prefs, now);
        for next in [Some(b), None, Some(a), Some(scope(21, 4, 3))] {
            assert!(prefs.sync(next));
            assert!(prefs.tag_ids(now).is_none());
        }
        assert!(stale.send(flag(Some(false))).is_err());
    }

    #[test]
    fn w52_microtrailer_reads_are_deduplicated_and_retired_on_scope_change() {
        let now = Instant::now();
        let current = scope(21, 4, 1);
        let mut prefs = Preferences::default();
        assert!(prefs.sync(Some(current)));
        assert!(prefs.read(now).is_none()); // No hovered, eligible card.
        prefs.wanted = true;
        let Some(client::Command::StoreAccountPreferences { owner: 21, launch_epoch: 4, request, .. }) = prefs.read(now)
        else { panic!("expected one scoped read") };
        assert_eq!(request.strong_count(), 1);
        assert!(prefs.read(now).is_none());
        assert!(prefs.poll(now + PREFERENCES_TIMEOUT));
        assert!(prefs.read(now + PREFERENCES_TIMEOUT).is_none());

        let old = pending(&mut prefs, now);
        for next in [Some(scope(21, 4, 2)), Some(scope(22, 5, 2)), None, Some(current)] {
            assert!(prefs.sync(next));
            assert!(!prefs.wanted);
            assert!(!prefs.allows(now));
        }
        assert!(old.send(flag(Some(false))).is_err());
        assert_eq!(request.strong_count(), 0);
    }
}
