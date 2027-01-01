//! Startup movie ownership and presentation are local to the actual launcher.
//! Never use arbitrary URLs or read another account's cached media. The only
//! admitted assets are the current authenticated owner's owned-item receipts
//! and integrity-verified copies cached for that exact owner/item/version.
pub(crate) mod owned_cache;
mod playback;

use std::hash::{BuildHasher, Hash, Hasher};
use std::time::{Duration, Instant};
use egui::{Context, Id, Rect, Ui};
use model::ProfileItemChoice;
use crate::app::SteamApp;
use super::input::Press;

const ENTRY_WINDOW: Duration = Duration::from_secs(3);
const MAX_FAILED_SOURCES: usize = 32;
const LOAD_LIMIT: Duration = Duration::from_secs(4);
const PLAY_LIMIT: Duration = Duration::from_secs(60);
const FAILED_SOURCE_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope { owner:u64, epoch:u64 }
impl Scope {
    fn live(app:&SteamApp) -> Option<Self> {
        Self::from_state(&app.state, !app.demo && !app.exiting)
    }

    fn from_state(s: &client::State, permitted: bool) -> Option<Self> {
        (permitted && s.phase==client::state::Phase::LoggedIn
            && s.account!="demo" && s.steam_id!=0 && s.launch_epoch!=0)
            .then_some(Self { owner:s.steam_id,epoch:s.launch_epoch })
    }

    fn login(self) -> owned_cache::LoginScope {
        owned_cache::LoginScope { owner: self.owner, epoch: self.epoch }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Prefs { owner:u64,id:u64,shuffle:bool,resume:bool }
impl Prefs {
    fn from_app(app:&SteamApp)->Self {
        let p=&app.prefs;
        Self { owner:p.bp_startup_movie_owner,id:p.bp_startup_movie_id,
            shuffle:p.bp_startup_movie_shuffle,resume:p.bp_startup_movie_resume }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause { Launch,Wake,Preview(u64) }
impl Cause {
    fn preview(self)->bool { matches!(self,Self::Preview(_)) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice { id:u64, app_id:model::AppId, url:String }

#[derive(Clone)]
struct FailedSource {
    scope: Scope,
    item_id: u64,
    app_id: model::AppId,
    url: String,
    at: Instant,
}
impl FailedSource {
    fn remaining(&self, scope: Scope, now: Instant) -> Option<Duration> {
        if self.scope != scope { return None; }
        let left = FAILED_SOURCE_COOLDOWN.saturating_sub(now.saturating_duration_since(self.at));
        (!left.is_zero()).then_some(left)
    }
}

fn failed_remaining(failures: &[FailedSource], scope: Scope, url: &str, now: Instant) -> Option<Duration> {
    failures.iter().find(|failed| failed.scope == scope && failed.url == url)
        .and_then(|failed| failed.remaining(scope, now))
}

/// The poster is public art from the same admitted inventory item, not a
/// movie URL, app cover, or evidence of local movie availability.
pub(crate) fn public_thumbnail(item: &ProfileItemChoice) -> Option<String> {
    if item.id == 0 { return None; }
    model::art::startup_movie_art_url(item.app_id, &item.image)
        .or_else(|| model::art::startup_movie_art_url(item.app_id, &item.large))
}

/// Shared with the customization row: a valid owner-list item is not
/// necessarily supported by the current decoder. WebM is separate from MP4.
pub(crate) fn playable_url(item:&ProfileItemChoice)->Option<String> {
    if item.id==0 || item.app_id==0 { return None; }
    let url=model::art::startup_movie_url(item.app_id,&item.movie)?;
    playback::source(&url).map(|_|url)
}

fn choose(items:&[ProfileItemChoice], prefs:Prefs, cause:Cause, seed:u64,
    unavailable: impl Fn(&str) -> bool) -> Option<Choice> {
    let mut unique=std::collections::BTreeMap::new();
    for item in items {
        use std::collections::btree_map::Entry;
        match unique.entry(item.id) {
            Entry::Vacant(entry)=>{entry.insert(playable_url(item).map(|url|Choice{id:item.id,app_id:item.app_id,url}));}
            // An ambiguous duplicate economy item ID cannot be selected.
            Entry::Occupied(mut entry)=>{entry.insert(None);}
        }
    }
    let mut candidates: Vec<_> = unique.into_values().flatten()
        .filter(|candidate| cause.preview() || !unavailable(&candidate.url))
        .collect();
    match cause {
        Cause::Preview(id)=>candidates.into_iter().find(|c| c.id==id && id!=0),
        _ if prefs.shuffle && !candidates.is_empty()=>{
            let i=(seed % candidates.len() as u64) as usize;
            Some(candidates.swap_remove(i))
        }
        _=>candidates.into_iter().find(|c|c.id==prefs.id && prefs.id!=0),
    }
}

fn choice_still_owned(items:&[ProfileItemChoice], picked:&Choice)->bool {
    let mut matching=items.iter().filter(|item|item.id==picked.id);
    matching.next().is_some_and(|item|item.app_id==picked.app_id
        && playable_url(item).as_ref()==Some(&picked.url)) && matching.next().is_none()
}

// A remote receipt is authoritative only in the current online login. A
// disconnect can continue a local-only decoder, never an active remote route.
fn current_choice(app: &SteamApp, scope: Scope, choice: &Choice) -> bool {
    Scope::live(app) == Some(scope) && admitted_on_link(&app.state, scope, choice)
}
fn admitted_on_link(state: &client::State, scope: Scope, choice: &Choice) -> bool {
    if state.online() {
        state.owned_startup_movies().is_some_and(|items| choice_still_owned(items, choice))
    } else {
        owned_cache::offline_clip_matching(scope.login(), choice.id, choice.app_id, &choice.url)
            .is_some_and(|clip| clip.format.local_player_supported())
    }
}

fn random_seed()->u64 {
    let mut hash=std::collections::hash_map::RandomState::new().build_hasher();
    Instant::now().hash(&mut hash);
    hash.finish()
}

#[derive(Clone)]
struct Preview { scope:Scope,visit:u64,choice:Choice,prefs:Prefs,frame:u64 }
impl Preview {
    fn current(&self, scope:Scope, prefs:Prefs, visit:Option<u64>, id:u64)->bool {
        self.scope==scope && self.prefs==prefs && Some(self.visit)==visit && self.choice.id==id
    }
}
fn preview_key()->Id { Id::new("owned-startup-movie-preview") }

// Pad A/B arrive as native edges. Some keyboard backends continue sending
// held confirm/back repeats after the cover closes. Retire those repeats,
// not a fresh press; the caller binds the fence to the original safe scope.
const COVER_RETURN_KEYS: [egui::Key; 3] = [egui::Key::Enter, egui::Key::Space, egui::Key::Escape];

struct CoverReturnKeys {
    held: [bool; 3],
}

impl CoverReturnKeys {
    fn capture(ctx: &Context) -> Option<Self> {
        let held = ctx.input(|input| COVER_RETURN_KEYS.map(|key| input.key_down(key)));
        held.into_iter().any(|down| down).then_some(Self { held })
    }

    fn filter(&mut self, ctx: &Context, retire_raw_repeats: bool) -> bool {
        ctx.input_mut(|input| {
            // Keep a same-batch release/repress, other keys, and fresh edges.
            if retire_raw_repeats {
                let mut raw_held = self.held;
                input.raw.events.retain(|event| Self::retain(&mut raw_held, event));
            }
            input.events.retain(|event| Self::retain(&mut self.held, event));
            for (held, key) in self.held.iter_mut().zip(COVER_RETURN_KEYS) {
                *held &= input.key_down(key);
            }
        });
        self.held.into_iter().any(|down| down)
    }

    fn retain(held: &mut [bool; 3], event: &egui::Event) -> bool {
        let egui::Event::Key { key, pressed, repeat, .. } = event else { return true; };
        let Some(slot) = COVER_RETURN_KEYS.iter().position(|wanted| wanted == key) else { return true; };
        if !*pressed || !*repeat {
            held[slot] = false;
        }
        !held[slot]
    }
}

struct PreviewReturn {
    scope: Scope,
    visit: u64,
    keys: CoverReturnKeys,
}

impl PreviewReturn {
    fn capture(ctx: &Context, scope: Scope, visit: u64) -> Option<Self> {
        CoverReturnKeys::capture(ctx).map(|keys| Self { scope, visit, keys })
    }

    fn filter(&mut self, ctx: &Context, scope: Option<Scope>, visit: Option<u64>) -> bool {
        scope == Some(self.scope) && visit == Some(self.visit) && self.keys.filter(ctx, false)
    }
}

/// Bind the originating authenticated settings view and its exact admitted
/// catalog row. The captured URL is only a comparison witness; the player
/// always selects a fresh validated resource from the current owned list
/// (or the owner's verified local cache while offline).
pub(crate) fn request_preview(ctx:&Context,owner:u64,epoch:u64,visit:u64,id:u64,app_id:model::AppId,url:&str,app:&SteamApp)->bool {
    let scope=Scope{owner,epoch};
    let choice=Choice{id,app_id,url:url.to_owned()};
    if Scope::live(app)!=Some(scope) {
        return false;
    }
    let admitted = if app.state.online() {
        app.state.owned_startup_movies().is_some_and(|items| choice_still_owned(items, &choice))
    } else {
        owned_cache::offline_clip_matching(scope.login(), id, app_id, url)
            .is_some_and(|clip| clip.format.local_player_supported())
    };
    if !admitted {
        return false;
    }
    enqueue_preview(ctx,scope,visit,choice,Prefs::from_app(app))
}

fn enqueue_preview(ctx:&Context,scope:Scope,visit:u64,choice:Choice,prefs:Prefs)->bool {
    if scope.owner==0 || scope.epoch==0 || choice.id==0 || choice.app_id==0
        || ctx.viewport_id()!=egui::ViewportId::ROOT || ctx.will_discard() || ctx.current_pass_index()!=0
    {return false;}
    // Context::data_mut holds its exclusive lock. Snapshot the frame
    // before taking that lock; even a read-only frame getter re-enters it.
    let frame=ctx.cumulative_frame_nr();
    let accepted=ctx.data_mut(|d|{
        if d.get_temp::<Preview>(preview_key()).is_some() {return false;}
        d.insert_temp(preview_key(),Preview {scope,visit,choice,prefs,frame});
        true
    });
    if accepted {ctx.request_repaint();}
    accepted
}
fn take_preview(ctx:&Context,scope:Scope,last:Option<Scope>,preview_visit:Option<u64>)->Option<Preview> {
    let preview=ctx.data(|d|d.get_temp::<Preview>(preview_key()))?;
    // Same-frame (e.g. Egui repeated pass) requests wait for the next root
    // frame. A hidden/revisited or relogged surface cannot inherit one.
    let frame=ctx.cumulative_frame_nr();
    if frame==preview.frame { return None; }
    ctx.data_mut(|d|d.remove::<Preview>(preview_key()));
    preview_cause(&preview,scope,last,preview_visit,frame).map(|_|preview)
}

fn preview_cause(preview:&Preview,scope:Scope,last:Option<Scope>,preview_visit:Option<u64>,frame:u64)->Option<Cause> {
    (preview_visit==Some(preview.visit) && last==Some(scope) && preview.scope==scope && preview.choice.id!=0
        && frame.checked_sub(preview.frame)==Some(1)).then_some(Cause::Preview(preview.choice.id))
}

#[derive(Default)]
struct EntryGate {
    pending: bool,
    consumed: bool,
    owner: Option<u64>,
    epoch: Option<u64>,
    since: Option<Instant>,
    last_safe: Option<Scope>,
    // An ordinary overlay invalidates previews/decoders, but is not logout.
    // This witness cannot mint a wake or a preview; only confirmed_wake can.
    covered_safe: Option<Scope>,
    wake: Option<Scope>,
}
impl EntryGate {
    fn arm(&mut self) { if !self.consumed { self.pending = true; } }
    fn cancel_launch(&mut self) {
        self.consumed |= std::mem::take(&mut self.pending);
    }
    // Login events are independent. LoggedIn with epoch zero or offline
    // starts a short permit but is not authority to consume or request media.
    fn watch_login(&mut self, owner: Option<u64>, now: Instant) {
        if !self.pending { return; }
        if self.owner.is_some() && self.owner != owner {
            self.cancel_launch();
        } else if let Some(owner) = owner {
            self.owner = Some(owner);
            let since = *self.since.get_or_insert(now);
            if now.saturating_duration_since(since) >= ENTRY_WINDOW {
                self.cancel_launch();
            }
        }
    }
    fn watch_epoch(&mut self, epoch: u64) {
        if !self.pending || self.owner.is_none() { return; }
        if self.epoch.is_some_and(|old| old != epoch) {
            self.cancel_launch();
        } else if epoch != 0 {
            self.epoch = Some(epoch);
        }
    }
    fn admit_launch(&mut self, owner: Option<u64>, scope: Option<Scope>,
        allowed: bool, interacted: bool, now: Instant) -> bool
    {
        self.watch_login(owner, now);
        if let Some(scope) = scope { self.watch_epoch(scope.epoch); }
        if !self.pending || self.owner.is_none() { return false; }
        if !allowed || interacted { self.cancel_launch(); return false; }
        if !scope.is_some_and(|s| s.epoch != 0 && Some(s.owner) == self.owner) { return false; }
        self.cancel_launch();
        true
    }
    fn confirmed_wake(&mut self) {
        if let Some(scope) = self.last_safe.take().or(self.covered_safe.take()) { self.wake = Some(scope); }
    }
    fn take_wake(&mut self, scope: Scope, interacted: bool) -> bool {
        // Consume even when a fresh action wins. The deferred wake cover
        // must not steal that action or open on the following idle frame.
        self.wake.take() == Some(scope) && !interacted
    }
    fn cover(&mut self, scope: Scope) {
        self.covered_safe = self.last_safe.take().or(self.covered_safe).filter(|old| *old == scope);
        self.wake = self.wake.filter(|old| *old == scope);
    }
    fn retire(&mut self) { self.last_safe = None; self.covered_safe = None; self.wake = None; }
}
struct Attempt {
    scope:Scope,
    cause:Cause,
    prefs:Prefs,
    at:Instant,
    retiring: bool,
    retired_preview_origin: Option<(Scope, u64)>,
    preview:Option<Preview>,
    selected:Option<Choice>,
    source: Option<playback::PlaybackSource>,
    player:Option<playback::Movie>,
}

impl Attempt {
    fn current(&self,scope:Scope,prefs:Prefs,visit:Option<u64>)->bool {
        !self.retiring && self.scope==scope && self.prefs==prefs
            && if let Cause::Preview(id)=self.cause {
                // The preview belongs to the explicitly requested owned card,
                // not necessarily the saved startup selection. Freeze ALL
                // existing preferences for the lifetime of that one attempt.
                self.preview.as_ref().is_some_and(|ticket|ticket.current(scope,prefs,visit,id))
            } else { true }
    }

    fn retire_decoder(&mut self) {
        if let Some(mut player) = self.player.take() {
            // The old worker may still be waking up. Close its audio gate
            // before dropping its independently owned decoder and texture,
            // for an interrupted launch/wake as well as for a preview.
            player.silence();
        }
    }

    fn retain_input_only(&mut self) {
        self.retire_decoder();
        // The resource-free shield still owns input through its last live frame.
        // Keep the exact settings origin for that frame, but no preview ticket or source.
        if let Some(ticket) = self.preview.take() {
            self.retired_preview_origin = Some((ticket.scope, ticket.visit));
        }
        self.selected = None;
        self.source = None;
        self.retiring = true;
    }

    fn remaining(&self, elapsed: Duration) -> Duration {
        let limit = if self.player.as_ref().is_some_and(playback::Movie::has_presented_frame) {
            PLAY_LIMIT
        } else {
            LOAD_LIMIT
        };
        limit.saturating_sub(elapsed)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) { self.retire_decoder(); }
}

/// Movie input never reaches Home. The existing launcher level owner alone
/// handles real volume keys; skip and all other presses remain cover-owned.
pub(super) fn route_cover_presses(presses: &[(Press, bool)], mut apply_volume: impl FnMut(Press)) -> bool {
    let mut skip = false;
    for &(press, _) in presses {
        match press {
            Press::VolumeStep(_) | Press::VolumeMute => apply_volume(press),
            Press::B | Press::Guide | Press::QuickAccess => skip = true,
            _ => {}
        }
    }
    skip
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) enum FrameResult { Pass, Covered, RestartIntro, Completed, PreviewFailed }

/// Observed current source status, not a local download receipt. A valid
/// remote decoder URL and a ready poster are not proof of installed media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CardSourceStatus {
    Unknown,
    Missing,
    RecentFailure(Duration),
}

#[derive(Default)]
pub(super) struct Runtime {
    gate:EntryGate,
    active:Option<Attempt>,
    preview_return: Option<PreviewReturn>,
    runtime_return: Option<(Scope, CoverReturnKeys)>,
    handed_off_home: Option<Scope>,
    failed_sources: Vec<FailedSource>,
    suppress_legacy:bool,
}
impl Runtime {
    pub(super) fn card_source_status(&self, owner: u64, epoch: u64, id: u64,
        inventory: Option<&[ProfileItemChoice]>, now: Instant) -> CardSourceStatus
    {
        let Some(login) = owned_cache::LoginScope::new(owner, epoch) else { return CardSourceStatus::Unknown; };
        let scope = Scope { owner, epoch };
        let Some(items) = inventory else {
            // A disk copy (possibly just rejected) is not ownership. Consult the
            // last confirmed inventory for this exact login, item and version.
            return self.failed_sources.iter().filter(|f| f.item_id == id && f.scope == scope)
                .find_map(|f| f.remaining(scope, now).filter(|_| owned_cache::offline_admits_source(
                    login, id, f.app_id, &f.url)))
                .map_or(CardSourceStatus::Unknown, CardSourceStatus::RecentFailure);
        };
        let mut matching = items.iter().filter(|item| item.id == id);
        let Some(item) = matching.next() else { return CardSourceStatus::Missing; };
        if matching.next().is_some() { return CardSourceStatus::Missing; }
        let Some(url) = playable_url(item) else { return CardSourceStatus::Missing; };
        if let Some(remaining) = failed_remaining(&self.failed_sources, Scope { owner, epoch }, &url, now) {
            return CardSourceStatus::RecentFailure(remaining);
        }
        CardSourceStatus::Unknown
    }

    /// All automatic sources are unavailable only while every exact URL
    /// has a live cooldown. The earliest expiry re-enables a candidate.
    pub(super) fn automatic_fallback_remaining<'a>(&self, owner: u64, epoch: u64, now: Instant,
        mut sources: impl Iterator<Item = &'a str>) -> Option<Duration>
    {
        let scope = Scope { owner, epoch };
        let first = failed_remaining(&self.failed_sources, scope, sources.next()?, now)?;
        sources.try_fold(first, |left, url|
            failed_remaining(&self.failed_sources, scope, url, now).map(|next| left.min(next)))
    }

    pub(super) fn arm_entry(&mut self) {
        self.gate.arm();
        self.suppress_legacy=false;
    }

    pub(super) fn confirmed_wake(&mut self) {
        self.gate.cancel_launch();
        self.active=None; // an older decoder must never resume automatically
        self.preview_return=None;
        self.runtime_return=None;
        self.handed_off_home=None;
        self.gate.confirmed_wake();
    }

    pub(super) fn retire(&mut self,ctx:&Context) {
        self.handed_off_home = None;
        self.failed_sources.clear();
        if self.gate.owner.is_some() { self.gate.cancel_launch(); }
        self.retire_cover(ctx);
    }

    pub(super) fn watch_entry_login(&mut self, owner: Option<u64>, epoch: u64, now: Instant) {
        self.gate.watch_login(owner, now);
        self.gate.watch_epoch(epoch);
    }

    pub(super) fn wait_for_live_login(&mut self, ctx: &Context) {
        self.failed_sources.clear();
        self.retire_cover(ctx);
    }

    fn retire_cover(&mut self,ctx:&Context) {
        self.gate.retire();
        self.drop_cover(ctx);
    }

    fn drop_cover(&mut self,ctx:&Context) {
        if self.active.take().is_some_and(|attempt| !attempt.cause.preview()) {self.suppress_legacy=true;}
        self.preview_return=None;
        self.runtime_return=None;
        ctx.data_mut(|d|d.remove::<Preview>(preview_key()));
    }

    fn cover_same_login(&mut self, ctx: &Context, scope: Scope) {
        self.gate.cover(scope);
        self.drop_cover(ctx);
    }

    /// Called even without a root paint. A hidden player must be dropped,
    /// but a genuine confirmed wake can still be resolved on the next safe
    /// visible frame for the exact previous account/login.
    pub(super) fn hide(&mut self,ctx:&Context) {
        if self.gate.owner.is_some() { self.gate.cancel_launch(); }
        if self.active.take().is_some_and(|attempt| !attempt.cause.preview()) {self.suppress_legacy=true;}
        self.preview_return=None;
        self.runtime_return=None;
        self.handed_off_home=None;
        ctx.data_mut(|d|d.remove::<Preview>(preview_key()));
    }

    /// Also runs when the root is not painting: never drain a prior-account
    /// download or re-admit disk bytes behind the logout/account switch boundary.
    pub(super) fn sync_movie_login(&mut self, ctx: &Context, state: &client::State, permitted: bool) -> bool {
        let live = Scope::from_state(state, permitted);
        self.check_login(ctx, live.map_or(0, |s| s.owner), live.map_or(0, |s| s.epoch));
        if let Some(scope) = live {
            owned_cache::observe_cm(scope.login(), state);
            if !state.online() && self.active.as_ref().is_some_and(|a| {
                a.source.as_ref().is_some_and(|s| !s.local_only()) ||
                a.selected.as_ref().is_some_and(|c|
                    !owned_cache::offline_admits_source(scope.login(), c.id, c.app_id, &c.url))
            }) {
                self.retire_cover(ctx);
            }
        }
        live.is_some()
    }

    pub(super) fn check_login(&mut self,ctx:&Context,owner:u64,epoch:u64) {
        owned_cache::observe_login(owned_cache::LoginScope::new(owner, epoch));
        let next=Scope{owner,epoch};
        if self.handed_off_home != Some(next) { self.handed_off_home=None; }
        self.failed_sources.retain(|failed| failed.scope == next
            && failed.remaining(next, Instant::now()).is_some());
        if self.gate.last_safe.is_some_and(|old|old!=next)
            || self.gate.covered_safe.is_some_and(|old|old!=next)
            || self.gate.wake.is_some_and(|old|old!=next)
            || self.active.as_ref().is_some_and(|a|a.scope!=next)
            || self.runtime_return.as_ref().is_some_and(|(scope, _)| *scope != next)
        {self.retire(ctx);}
    }

    pub(super) fn leave(&mut self,ctx:&Context) {
        self.retire(ctx);
        self.gate.cancel_launch();
    }

    pub(super) fn legacy_intro(&self)->bool { !self.suppress_legacy }

    /// Only a current runtime cover may hand one real Guide edge back to the
    /// launcher. The preview card, pointer hints and keyboard repeats stay
    /// cover-owned. Reuse the original source bit; don't synthesize raw keys.
    pub(super) fn guide_handoff(&self, presses: &[(Press, bool)], native: bool, fresh_home: bool) -> Option<bool> {
        self.active.as_ref().filter(|a| !a.cause.preview() && !a.retiring)?;
        presses.iter().find_map(|&(key, keyboard)| {
            (key == Press::Guide && if keyboard { fresh_home } else { native }).then_some(keyboard)
        })
    }

    /// The normal Guide drawer can open on the handoff, so its held Home
    /// repeats must not become a second toggle even though the movie is gone.
    pub(super) fn route_handed_off_home(&mut self, app: &SteamApp, ctx: &Context, safe: bool, fresh: bool) {
        self.filter_handed_off_home(ctx, Scope::live(app).filter(|_| safe), fresh);
    }

    fn filter_handed_off_home(&mut self, ctx: &Context, scope: Option<Scope>, fresh: bool) {
        if fresh {
            self.handed_off_home = scope.filter(|_| ctx.input(|input| input.key_down(egui::Key::Home)));
            return;
        }
        let Some(old) = self.handed_off_home.take() else { return; };
        if scope != Some(old) { return; }
        let held = ctx.input_mut(|input| {
            fn keep(held: &mut bool, event: &egui::Event) -> bool {
                match event {
                    egui::Event::Key { key: egui::Key::Home, pressed: true, repeat: true, .. } => !*held,
                    egui::Event::Key { key: egui::Key::Home, .. } => { *held = false; true }
                    _ => true,
                }
            }
            let mut held = true;
            input.events.retain(|e| keep(&mut held, e));
            let mut raw_held = true;
            input.raw.events.retain(|e| keep(&mut raw_held, e));
            held && input.key_down(egui::Key::Home)
        });
        self.handed_off_home = held.then_some(old);
    }

    /// Own the entire frame only after checking the actual launcher surface.
    /// This never starts a player while a PIN, exit or game is in foreground.
    pub(super) fn prepare(&mut self,app:&SteamApp,ctx:&Context,safe:bool,preview_visit:Option<u64>, launch_home:bool, interacted:bool)->bool {
        let scope=Scope::live(app);
        let safe_scope = scope.filter(|_| safe);
        self.filter_preview_return(ctx, safe_scope, preview_visit);
        self.filter_runtime_return(ctx, safe_scope);
        // poll() separately retires the entire gate for logout, game and PIN.
        // Never retain even a wake witness across a live launch transition.
        let covered_login = scope.filter(|_| app.state.playing.is_none() && app.state.launching.is_none()
            && app.launch_popup.is_none() && app.overlay.ingame.is_none());
        if ctx.current_pass_index()!=0 || ctx.will_discard() {
            if !safe && let Some(live) = covered_login {
                self.cover_same_login(ctx, live);
                return false;
            }
            return self.prepare_replay(ctx, scope.filter(|_| safe), Prefs::from_app(app), preview_visit,
                |choice| {
                    if app.state.online() {
                        app.state.owned_startup_movies().is_some_and(|items| choice_still_owned(items, choice))
                    } else {
                        scope.is_some_and(|live| owned_cache::offline_clip_matching(
                            live.login(), choice.id, choice.app_id, &choice.url,
                        ).is_some_and(|clip| clip.format.local_player_supported()))
                    }
                });
        }
        let owner = (app.state.phase == client::state::Phase::LoggedIn && app.state.steam_id != 0)
            .then_some(app.state.steam_id);
        // A disconnected launch without an admitted offline clip still waits
        // for the current CM, rather than consuming the bounded entry permit.
        let launch_scope = scope.filter(|s| app.state.online() || (safe && self.gate.pending &&
            owned_cache::offline_catalog(s.login()).iter().any(|clip| clip.format.local_player_supported())));
        let launch = self.gate.admit_launch(owner, launch_scope, safe && launch_home, interacted, Instant::now());
        let last=self.gate.last_safe;
        if !safe || scope.is_none() {
            // An ordinary Guide drawer covers the movie but remains in the
            // same session. The ROOT host will recheck the Home release fence.
            if let Some(live) = covered_login { self.cover_same_login(ctx, live); }
            else { self.wait_for_live_login(ctx); }
            return false;
        }
        let scope=scope.unwrap();
        let prefs=Prefs::from_app(app);
        self.gate.covered_safe=None;
        self.gate.last_safe=Some(scope);
        let preview=take_preview(ctx,scope,last,preview_visit);
        let wake=self.gate.take_wake(scope, interacted);
        let preview_origin = self.preview_origin();
        if self.owns_existing_frame(scope, prefs, preview_visit) {
            if let Some((owner, visit)) = preview_origin
                && self.active.as_ref().is_some_and(|attempt| attempt.retiring)
            {
                self.preview_return = PreviewReturn::capture(ctx, owner, visit);
            }
            return true;
        }
        let cause=if let Some(preview)=&preview {
                if !preview.current(scope,prefs,preview_visit,preview.choice.id) {return false;}
                Cause::Preview(preview.choice.id)
            }
            else if launch {Cause::Launch}
            else if wake && prefs.resume {Cause::Wake}
            else {return false;};
        if !cause.preview() && (prefs.owner!=scope.owner || (!prefs.shuffle && prefs.id==0)) {
            // The zero/default device choice retains the original logo.
            // On a confirmed wake with a current owner request, arrange the
            // same fallback even when no paid/owned movie was selected.
            if cause==Cause::Wake && prefs.owner==scope.owner {
                self.active=Some(Attempt{scope,cause,prefs,at:Instant::now(),
                    retiring:false, retired_preview_origin:None,preview:None,selected:None,source:None,player:None});
                self.suppress_legacy=true;
                return true;
            }
            return false;
        }
        self.active=Some(Attempt{scope,cause,prefs,at:Instant::now(),
            retiring:false, retired_preview_origin:None,preview,selected:None,source:None,player:None});
        if !cause.preview() {
            self.suppress_legacy = true;
            // One CM read at the admitted root entry, before decoder polling.
            // A pending/terminal actor receipt is shared, never duplicated.
            if app.state.online() && app.state.startup_movies_receipt().is_none() {
                app.client.send(client::Command::LoadStartupMovies {
                    language: i18n::language().steam_name().to_owned(),
                });
            }
        }
        true
    }

    fn filter_preview_return(&mut self, ctx: &Context, scope: Option<Scope>, visit: Option<u64>) {
        if self.preview_return.as_mut().is_some_and(|guard| !guard.filter(ctx, scope, visit)) {
            self.preview_return = None;
        }
    }

    fn filter_runtime_return(&mut self, ctx: &Context, scope: Option<Scope>) {
        if self.runtime_return.as_mut().is_some_and(|(owner, keys)|
            scope != Some(*owner) || !keys.filter(ctx, true))
        {
            self.runtime_return = None;
        }
    }

    fn prepare_replay(&mut self, ctx: &Context, safe_scope: Option<Scope>, prefs: Prefs,
        visit: Option<u64>, owned: impl Fn(&Choice) -> bool) -> bool {
        let Some(a) = self.active.as_mut() else { return false; };
        if safe_scope != Some(a.scope) {
            // A lock screen, hidden surface or a different login always wins.
            self.retire(ctx);
            return false;
        }
        if a.retiring { return true; }
        if !a.current(a.scope, prefs, visit)
            || a.preview.as_ref().is_some_and(|preview| !owned(&preview.choice))
            || a.selected.as_ref().is_some_and(|choice| !owned(choice))
        {
            // Do not replay revoked pixels/audio or hand the movie's same raw
            // input to a settings card. Keep only the shield until the next
            // input-owning ROOT pass drains the skip/confirm exactly once.
            if let Some(ticket) = &a.preview {
                self.preview_return = PreviewReturn::capture(ctx, ticket.scope, ticket.visit);
            }
            a.retain_input_only();
            if !a.cause.preview() { self.suppress_legacy = true; }
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        true
    }

    fn owns_existing_frame(&mut self, scope: Scope, prefs: Prefs, visit: Option<u64>) -> bool {
        let Some(attempt) = self.active.as_mut() else {
            return false;
        };
        if !attempt.current(scope, prefs, visit) {
            // A still-safe ROOT surface must take the normal movie-completion
            // path so queued pad/key presses and the pointer edge are retired.
            // Do not start a replacement or poll the retired decoder.
            attempt.retain_input_only();
            if !attempt.cause.preview() { self.suppress_legacy = true; }
        }
        true
    }

    fn finish_if_due(&mut self, skip: bool, now: Instant) -> Option<FrameResult> {
        let attempt = self.active.as_ref()?;
        if skip || attempt.retiring {
            Some(self.finish(false))
        } else if attempt.cause == Cause::Wake && !attempt.prefs.shuffle && attempt.prefs.id == 0 {
            Some(self.finish(true))
        } else if attempt.remaining(now.saturating_duration_since(attempt.at)).is_zero() {
            Some(self.finish_source_timeout(now))
        } else {
            None
        }
    }

    fn finish_late_runtime_poll(&mut self, now: Instant) -> Option<FrameResult> {
        let attempt = self.active.as_ref()?;
        (!attempt.cause.preview() && attempt.remaining(now.saturating_duration_since(attempt.at)).is_zero())
            .then(|| self.finish_source_timeout(now))
    }

    fn finish_source_timeout(&mut self, now: Instant) -> FrameResult {
        if self.active.as_ref().is_some_and(|attempt|
            attempt.player.as_ref().is_some_and(playback::Movie::has_presented_frame))
        {
            // The hard playback cap is not evidence that the source failed.
            self.finish(false)
        } else {
            self.finish_failed_source(now)
        }
    }

    fn finish_failed_source(&mut self, now: Instant) -> FrameResult {
        if let Some(attempt) = self.active.as_ref().filter(|attempt| !attempt.cause.preview())
            && let Some(choice) = &attempt.selected
        {
            // Store only a short-lived, login-scoped identity. Preview, a
            // skipped cover and an ownership change are not decoder failures.
            self.failed_sources.retain(|failed| failed.remaining(attempt.scope, now).is_some()
                && failed.url != choice.url);
            if self.failed_sources.len() >= MAX_FAILED_SOURCES {
                self.failed_sources.remove(0);
            }
            self.failed_sources.push(FailedSource {
                scope: attempt.scope, item_id: choice.id, app_id: choice.app_id,
                url: choice.url.clone(), at: now,
            });
        }
        self.finish(true)
    }

    fn finish(&mut self,fallback:bool)->FrameResult {
        let Some(attempt)=self.active.take() else {return FrameResult::Pass;};
        if attempt.cause.preview() {
            return if fallback { FrameResult::PreviewFailed } else { FrameResult::Completed };
        }
        // Never restart the logo after a visible movie has already run.
        if fallback && !attempt.player.as_ref().is_some_and(playback::Movie::has_presented_frame) {
            self.suppress_legacy=false;
            FrameResult::RestartIntro
        } else {
            FrameResult::Completed
        }
    }

    fn preview_origin(&self) -> Option<(Scope, u64)> {
        self.active.as_ref().and_then(|a| {
            a.preview.as_ref().map(|ticket| (ticket.scope, ticket.visit)).or(a.retired_preview_origin)
        })
    }

    pub(super) fn frame(&mut self,app:&SteamApp,ui:&mut Ui,screen:Rect,cancel:bool,muted:bool,scale:f32)->FrameResult {
        let preview_origin = self.preview_origin();
        let runtime_origin = self.active.as_ref().filter(|a| !a.cause.preview()).map(|a| a.scope);
        let result = self.frame_inner(app, ui, screen, cancel, muted, scale);
        if matches!(result, FrameResult::Completed | FrameResult::PreviewFailed | FrameResult::RestartIntro) {
            if let Some((scope, visit)) = preview_origin {
                self.preview_return = PreviewReturn::capture(ui.ctx(), scope, visit);
            } else if let Some(scope) = runtime_origin {
                self.runtime_return = CoverReturnKeys::capture(ui.ctx()).map(|keys| (scope, keys));
            }
        }
        result
    }

    fn frame_inner(&mut self,app:&SteamApp,ui:&mut Ui,screen:Rect,cancel:bool,muted:bool,scale:f32)->FrameResult {
        let ctx=ui.ctx().clone();
        let Some(attempt) = self.active.as_ref() else {
            return FrameResult::Pass;
        };
        let cover = playback::Cover::layout(ui, screen, scale);
        if ctx.current_pass_index()!=0 || ctx.will_discard() {
            if let Some(cover) = cover {
                cover.paint(scale, attempt.player.as_ref().and_then(playback::Movie::texture));
            }
            return FrameResult::Covered;
        }
        // All skip inputs win over an expiring load or a late decoder result.
        // No catch-up decoder poll or cover paint on a transitioning frame.

        let skip = cancel || cover.as_ref().is_some_and(|cover| cover.skip(ui, attempt.at));
        if !skip && !attempt.retiring && let Some(choice) = &attempt.selected
            && !current_choice(app, attempt.scope, choice) {
            // The exact current offline ownership witness distinguishes a lost
            // local file from a revoke. Skip/retirement still wins this frame.
            if !app.state.online() && Scope::live(app) == Some(attempt.scope)
                && attempt.source.as_ref().is_some_and(|s| s.local_only())
                && owned_cache::offline_admits_source(attempt.scope.login(), choice.id, choice.app_id, &choice.url) {
                if let Some(playback::PlaybackSource::Local { clip, .. }) = &attempt.source {
                    owned_cache::reject_local(attempt.scope.login(), clip);
                }
                return self.finish_failed_source(Instant::now());
            }
            return self.finish(true);
        }
        if let Some(result) = self.finish_if_due(skip, Instant::now()) {
            return result;
        }
        // No drawable cover cannot own playback or the launcher's next
        // visible frame. It must not probe a decoder or resurrect the intro.
        let Some(cover) = cover else { return self.finish(false); };
        let a=self.active.as_mut().unwrap();
        let login = a.scope.login();
        let online = app.state.online();
        // Online mode reads the actor's current authenticated collection.
        // Offline mode reads ONLY this owner's integrity-verified locally
        // playable clips from the managed cache, never initiating network I/O.
        let offline_clips = if online {
            Vec::new()
        } else {
            owned_cache::offline_catalog(login)
                .into_iter()
                .filter(|clip| clip.format.local_player_supported())
                .collect()
        };
        let offline_items: Vec<ProfileItemChoice> = offline_clips
            .iter()
            .map(owned_cache::VerifiedClip::to_profile_choice)
            .collect();
        let items: Option<&[ProfileItemChoice]> = if online {
            app.state.owned_startup_movies()
        } else {
            Some(offline_items.as_slice())
        };
        // A same-ID catalog replacement between the card click and this
        // frame is not permission to preview the new movie. In particular,
        // do not probe/start a decoder for a changed path/AppID.
        if a.cause.preview() && !a.preview.as_ref().is_some_and(|preview|
            items.is_some_and(|items|choice_still_owned(items,&preview.choice))) {
            return self.finish(true);
        }
        if items.is_none() && a.selected.is_some() { return self.finish(true); }
        if a.selected.is_none() {
            if let Some(items)=items {
                let now = Instant::now();
                let failures = &self.failed_sources;
                let Some(choice)=choose(items,a.prefs,a.cause,random_seed(), |url|
                    failed_remaining(failures, a.scope, url, now).is_some())
                    else{return self.finish(true);};
                if a.preview.as_ref().is_some_and(|preview|preview.choice!=choice) {return self.finish(true);}
                let resolved = if online {
                    let item = items.iter().find(|item| item.id == choice.id && item.app_id == choice.app_id);
                    let spec = item.and_then(|item| owned_cache::AssetSpec::from_item(a.scope.owner, item));
                    let cached = spec.as_ref().and_then(|s| owned_cache::verified_clip(login, s));
                    resolve_playback_source(&choice, cached, true)
                } else {
                    let clip = offline_clips
                        .iter()
                        .find(|clip| clip.item_id == choice.id && clip.app_id == choice.app_id && clip.source_url == choice.url)
                        .cloned();
                    resolve_playback_source(&choice, clip, false)
                };
                let Some((source, prefer_local)) = resolved else {
                    return self.finish(true);
                };
                a.selected = Some(choice);
                a.source = Some(source);
                a.player = Some(if prefer_local {
                    playback::Movie::local_ready()
                } else {
                    // Existing FFmpeg capability check may spawn a process on
                    // first use. Probe once on a worker before constructing Player.
                    playback::Movie::probe(app._rt.handle(), &ctx)
                });
            } else {
                if a.cause.preview() || !online {return self.finish(true);}
                if app.state.startup_movies_receipt().is_some_and(|receipt|
                    matches!(receipt.status, model::StartupMovieStatus::Failed(_))) {
                    return self.finish(true);
                }
                // The admitted root attempt already sent/attached to one read.
                // No background polling or replacement request can restart it.
            }
        }
        if let Some(choice)=a.selected.as_ref() {
            if !items.is_some_and(|items|choice_still_owned(items,choice)){return self.finish(true);}
            let Some(source) = a.source.as_ref() else { return self.finish(true); };
            if !online && !source.local_only() {
                return self.finish(true);
            }
            let player=a.player.as_mut().expect("selected movie has its decoder attempt");
            match player.advance(app._rt.handle(),&ctx,source) {
                playback::Progress::Failed => {
                    if player.rejected_local() && let playback::PlaybackSource::Local { clip, .. } = source {
                        owned_cache::reject_local(login, clip);
                        // Fallback is admitted *now*, not captured when the local
                        // decoder opened. A disconnected local lease never probes
                        // the network; an online attempt may try remote only once.
                        if let Some(remote) = remote_retry(online, player.has_presented_frame(),
                            app.state.owned_startup_movies(), choice) {
                            a.retire_decoder();
                            a.source = Some(remote);
                            a.player = Some(playback::Movie::probe(app._rt.handle(), &ctx));
                            cover.paint(scale, None);
                            ctx.request_repaint_of(egui::ViewportId::ROOT);
                            return FrameResult::Covered;
                        }
                    }
                    return self.finish_failed_source(Instant::now());
                }
                playback::Progress::Ended=>return self.finish(false),
                _=>{}
            }
        }
        let now = Instant::now();
        // A poll can cross the first-frame watchdog. A newly decoded but
        // unsubmitted frame must not promote that expired attempt to PLAY_LIMIT.
        if let Some(result) = self.finish_late_runtime_poll(now) {
            return result;
        }
        let a = self.active.as_mut().unwrap();
        let painted = cover.paint(scale, a.player.as_ref().and_then(playback::Movie::texture));
        if let Some(player) = a.player.as_mut() {
            player.finish_paint(painted, muted, now);
        }
        // A retained frame is not liveness. If the player stops requesting
        // paint (e.g. paused), wake once at the earlier watchdog deadline.
        let hard = a.remaining(now.saturating_duration_since(a.at));
        let wake = a.player.as_ref().and_then(|p| p.stall_remaining(now)).map_or(hard, |stall| hard.min(stall));
        ctx.request_repaint_after_for(wake, egui::ViewportId::ROOT);
        FrameResult::Covered
    }
}

fn remote_retry(online: bool, presented: bool, inventory: Option<&[ProfileItemChoice]>,
    choice: &Choice) -> Option<playback::PlaybackSource> {
    (online && !presented && inventory.is_some_and(|items| choice_still_owned(items, choice)))
        .then(|| playback::PlaybackSource::Remote(choice.url.clone()))
}

/// Prefer a verified locally cached clip over remote streaming. While offline,
/// only a locally decodable cached clip is admitted and no remote fallback exists.
fn resolve_playback_source(
    choice: &Choice,
    cached: Option<owned_cache::VerifiedClip>,
    online: bool,
) -> Option<(playback::PlaybackSource, bool)> {
    match cached {
        Some(clip) => {
            let local_ok = clip.format.local_player_supported();
            if !online && !local_ok {
                return None;
            }
            // Once a supported pinned local source is chosen, a loss of link
            // must never hand the decoder an outstanding network fallback.
            let remote_fallback = (online && !local_ok).then(|| choice.url.clone());
            Some((
                playback::PlaybackSource::Local {
                    clip,
                    remote_fallback,
                },
                local_ok,
            ))
        }
        None if online => Some((playback::PlaybackSource::Remote(choice.url.clone()), false)),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    #[test]
    fn w50_preview_context_ticket_is_next_frame_only_and_consumed_or_retired() {
        let ctx=Context::default();
        let mut textures = FrameTextures::default();
        let scope=Scope {owner:41,epoch:7};
        let visit=13;
        let id=8;
        let app_id=10;
        let witness="synthetic comparison witness";
        let prefs=Prefs{owner:41,id:77,shuffle:true,resume:true};
        let request=|ctx:&Context,owner,epoch,visit,id,app_id,url:&str|
            enqueue_preview(ctx,Scope{owner,epoch},visit,Choice{id,app_id,url:url.into()},prefs);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx=ui.ctx();
            for (owner,epoch,id,app_id) in [(0,7,8,10),(41,0,8,10),(41,7,0,10),(41,7,8,0)] {
                assert!(!request(ctx,owner,epoch,visit,id,app_id,witness));
                assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_none());
            }
            // Invoke the actual writer on egui's live Context, not the pure
            // preview_cause surrogate. No player, decoder or IO is constructed.
            let frame=ctx.cumulative_frame_nr();
            assert!(request(ctx,scope.owner,scope.epoch,visit,id,app_id,witness));
            let saved=ctx.data(|d|d.get_temp::<Preview>(preview_key())).expect("actual ticket");
            assert_eq!((saved.scope,saved.visit,saved.frame),(scope,visit,frame));
            assert_eq!(saved.choice,Choice{id,app_id,url:witness.into()});
            assert_eq!(saved.prefs,prefs);
            assert!(!request(ctx,scope.owner,scope.epoch,visit,id+1,app_id,witness));
            assert_eq!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).unwrap().choice.id,id);
            assert!(take_preview(ctx,scope,Some(scope),Some(visit)).is_none());
            assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_some());
        });
        textures.finish(&mut frame);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx=ui.ctx();
            let accepted=take_preview(ctx,scope,Some(scope),Some(visit)).expect("fresh next frame");
            assert_eq!(accepted.choice,Choice{id,app_id,url:witness.into()});
            assert!(take_preview(ctx,scope,Some(scope),Some(visit)).is_none());
            assert!(request(ctx,scope.owner,scope.epoch,visit,id,app_id,witness));
        });
        textures.finish(&mut frame);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx=ui.ctx();
            let next=Scope{owner:scope.owner,epoch:scope.epoch+1};
            assert!(take_preview(ctx,next,Some(scope),Some(visit)).is_none());
            assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_none());
            assert!(request(ctx,scope.owner,scope.epoch,visit,id,app_id,witness));
        });
        textures.finish(&mut frame);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx=ui.ctx();
            assert!(take_preview(ctx,scope,Some(scope),Some(visit+1)).is_none());
            assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_none());
            let mut runtime=Runtime::default();
            assert!(request(ctx,scope.owner,scope.epoch,visit,id,app_id,witness));
            runtime.hide(ctx);
            assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_none());
            assert!(request(ctx,scope.owner,scope.epoch,visit,id,app_id,witness));
            runtime.retire(ctx);
            assert!(ctx.data(|d|d.get_temp::<Preview>(preview_key())).is_none());
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w51_startup_failure_skip_hide_and_leave_retire_the_attempt_once() {
        let ctx=Context::default();
        let scope=Scope{owner:12,epoch:4};
        let make=|shown|Runtime {
            active:Some(Attempt{scope,cause:Cause::Launch,
                prefs:Prefs{owner:12,id:9,shuffle:false,resume:false},
                at:Instant::now(),retiring:false, retired_preview_origin:None,preview:None,selected:None,source:None,
                player:Some(playback::Movie::synthetic(shown))}),
            suppress_legacy:true,
            ..Default::default()
        };
        let mut loading=make(false);
        assert_eq!(loading.finish(true),FrameResult::RestartIntro);
        assert!(loading.legacy_intro());
        let mut visible=make(true);
        assert_eq!(visible.finish(true),FrameResult::Completed);
        assert!(!visible.legacy_intro());
        let mut skip=make(false);
        assert_eq!(skip.finish(false),FrameResult::Completed);
        assert!(!skip.legacy_intro());
        let mut hidden=make(true);
        hidden.hide(&ctx);
        assert!(hidden.active.is_none() && !hidden.legacy_intro());
        let mut leaving=make(true);
        leaving.gate.arm();
        leaving.leave(&ctx);
        assert!(leaving.active.is_none() && !leaving.gate.pending && leaving.gate.consumed);
    }

    #[test]
    fn w51_preview_rechecks_selection_and_expires_before_late_probe() {
        let scope=Scope{owner:12,epoch:4};
        let prefs=Prefs{owner:12,id:9,shuffle:false,resume:false};
        let preview=Preview{scope,visit:8,choice:Choice{id:9,app_id:10,url:"fixture".into()},prefs,frame:4};
        let attempt=Attempt{scope,prefs,cause:Cause::Preview(9),at:Instant::now(),retiring:false, retired_preview_origin:None,preview:Some(preview),selected:None,source:None,player:None};
        assert!(attempt.current(scope,prefs,Some(8)));
        assert!(!attempt.current(scope,Prefs{id:5,..prefs},Some(8)));
        assert!(!attempt.current(scope,Prefs{owner:13,..prefs},Some(8)));
        assert!(!attempt.current(scope,Prefs{shuffle:true,..prefs},Some(8)));
        assert!(!attempt.current(scope,Prefs{resume:true,..prefs},Some(8)));
        assert!(!attempt.current(scope,prefs,Some(9)));
        assert_eq!(attempt.remaining(LOAD_LIMIT - Duration::from_millis(1)), Duration::from_millis(1));
        assert!(attempt.remaining(LOAD_LIMIT).is_zero());
        let mut runtime=Runtime{active:Some(attempt),..Default::default()};
        assert_eq!(runtime.finish(true),FrameResult::PreviewFailed);
        assert_eq!(runtime.finish(true),FrameResult::Pass);
    }

    #[test]
    fn w52_preview_return_strips_only_held_keys_in_the_original_visit() {
        let ctx = Context::default();
        let scope = Scope { owner: 12, epoch: 4 };
        let visit = 8;
        let edge = |key, pressed, repeat| egui::Event::Key {
            key, physical_key: Some(key), pressed, repeat, modifiers: Default::default(),
        };
        let mut runtime = Runtime::default();
        let mut textures = FrameTextures::default();
        let mut key_events = |events, check: &mut dyn FnMut(&mut Runtime, &Context)| {
            let mut frame = ctx.run_ui(egui::RawInput { events, focused: true, ..Default::default() }, |ui| check(&mut runtime, ui.ctx()));
            textures.finish(&mut frame);
        };
        use egui::Key::{ArrowDown, Enter, Escape, Space};
        key_events(vec![edge(Enter,true,false), edge(Escape,true,false), edge(Space,true,false)], &mut |rt,ctx| {
            rt.preview_return = PreviewReturn::capture(ctx, scope, visit);
            assert!(rt.preview_return.is_some());
        });
        key_events(vec![edge(Enter,true,true), edge(Escape,true,true), edge(Space,true,true), edge(ArrowDown,true,false)],
            &mut |rt,ctx| {
                rt.filter_preview_return(ctx, Some(scope), Some(visit));
                assert!(ctx.input(|i| i.key_pressed(ArrowDown)));
                for key in COVER_RETURN_KEYS { assert!(!ctx.input(|i| i.key_pressed(key))); }
            });
        key_events(vec![edge(Enter,true,true), edge(Enter,false,false), edge(Enter,true,false)], &mut |rt,ctx| {
            rt.filter_preview_return(ctx, Some(scope), Some(visit));
            assert_eq!(ctx.input(|i| i.num_presses(Enter)), 1);
        });
        key_events(vec![edge(Escape,true,true)], &mut |rt,ctx| {
            rt.filter_preview_return(ctx, Some(scope), Some(visit+1));
            assert!(ctx.input(|i| i.key_pressed(Escape)));
            assert!(rt.preview_return.is_none());
        });
    }

    #[test]
    fn w52_preview_early_pad_back_and_failed_decode_retire_before_same_url_retry() {
        let at = Instant::now();
        let scope = Scope { owner: 12, epoch: 4 };
        let prefs = Prefs { owner: 12, id: 99, shuffle: true, resume: true };
        let make = |id, url: &str, frame| {
            let choice = Choice { id, app_id: 10, url: url.into() };
            let (player, probe) = playback::Movie::pending_fixture();
            (Attempt {
                scope, cause: Cause::Preview(id), prefs, at, retiring: false, retired_preview_origin: None,
                preview: Some(Preview { scope, visit: 8, choice: choice.clone(), prefs, frame }),
                selected: Some(choice), source: None, player: Some(player),
            }, probe)
        };
        let (first, late_first) = make(17, "same.fixture.webm", 1);
        let mut rt = Runtime { active: Some(first), ..Default::default() };
        // The cover swallows held/queued confirms; same-batch B wins even as
        // the first decoder times out. No press is passed to the picker.
        let skip = route_cover_presses(&[(Press::A,false), (Press::A,false), (Press::B,false)], |_| panic!());
        assert_eq!(rt.finish_if_due(skip, at+LOAD_LIMIT), Some(FrameResult::Completed));
        assert!(late_first.try_send(true).is_err());
        assert!(rt.legacy_intro());

        let (mut failed, failure) = make(18, "different.fixture.mp4", 3);
        assert!(failure.try_send(false).is_ok());
        assert!(matches!(failed.player.as_mut().unwrap().take_probe(), Some(false)));
        rt.active = Some(failed);
        assert_eq!(rt.finish(true), FrameResult::PreviewFailed);
        let (fresh, late_fresh) = make(17, "same.fixture.webm", 5);
        rt.active = Some(fresh);
        let active = rt.active.as_mut().unwrap();
        assert!(active.current(scope, prefs, Some(8)));
        assert!(active.player.as_ref().unwrap().texture().is_none());
        assert!(!active.player.as_ref().unwrap().has_presented_frame());
        assert!(late_fresh.try_send(true).is_ok());
        assert!(matches!(active.player.as_mut().unwrap().take_probe(), Some(true)));
        assert!(rt.legacy_intro());
        assert_eq!(prefs.id, 99);
    }

    fn synthetic_launch(at: Instant, shown: bool) -> Runtime {
        Runtime {
            active: Some(Attempt {
                scope: Scope { owner: 12, epoch: 4 },
                cause: Cause::Launch,
                prefs: Prefs { owner: 12, id: 9, shuffle: false, resume: false },
                at,
                retiring: false, retired_preview_origin: None,
                preview: None,
                selected: None,
                source: None,
                player: shown.then(|| playback::Movie::synthetic(true)),
            }),
            suppress_legacy: true,
            ..Default::default()
        }
    }

    #[test]
    fn w52_preview_other_owned_card_preserves_all_saved_preferences_and_retires_on_change() {
        let scope=Scope{owner:12,epoch:4};
        let prefs=Prefs{owner:12,id:9,shuffle:true,resume:true};
        let item=ProfileItemChoice {id:17,app_id:10,movie:"items/10/fixture.webm".into(),..Default::default()};
        let choice=choose(std::slice::from_ref(&item),prefs,Cause::Preview(17),0, |_| false).expect("real admitted fixture");
        let ticket=Preview{scope,visit:8,choice:choice.clone(),prefs,frame:4};
        assert!(ticket.current(scope,prefs,Some(8),17));
        assert!(!ticket.current(scope,Prefs{id:17,..prefs},Some(8),17));
        assert!(!ticket.current(Scope{epoch:5,..scope},prefs,Some(8),17));
        assert!(!ticket.current(scope,prefs,Some(9),17));
        assert!(choice_still_owned(std::slice::from_ref(&item),&choice));
        assert!(!choice_still_owned(&[],&choice));
        let attempt=Attempt{scope,prefs,cause:Cause::Preview(17),at:Instant::now(),retiring:false, retired_preview_origin:None,preview:Some(ticket),selected:None,source:None,player:None};
        assert!(attempt.current(scope,prefs,Some(8)));
        assert!(!attempt.current(scope,Prefs{resume:false,..prefs},Some(8)));
        assert!(!attempt.current(scope,Prefs{shuffle:false,..prefs},Some(8)));
        let mut runtime=Runtime{active:Some(attempt),..Default::default()};
        assert!(runtime.owns_existing_frame(scope,Prefs{id:4,..prefs},Some(8)));
        assert_eq!(runtime.finish_if_due(false,Instant::now()),Some(FrameResult::Completed));
        assert!(runtime.active.is_none());
        assert_eq!(prefs.id,9);
        assert!(prefs.shuffle && prefs.resume);
    }

    #[test]
    fn w52_start_intro_routes_only_volume_and_preserves_skip() {
        let at = Instant::now();
        let mut routed = Vec::new();
        let skip = route_cover_presses(
            &[
                (Press::VolumeStep(-1), false),
                (Press::A, true),
                (Press::BrightnessStep(1), false),
                (Press::B, true),
                (Press::VolumeMute, false),
            ],
            |press| routed.push(press),
        );
        assert!(skip);
        assert_eq!(routed, [Press::VolumeStep(-1), Press::VolumeMute]);

        let mut runtime = synthetic_launch(at, false);
        assert_eq!(runtime.finish_if_due(skip, at + LOAD_LIMIT), Some(FrameResult::Completed));
        assert_eq!(runtime.finish_if_due(false, at + LOAD_LIMIT), None);
        assert!(!runtime.legacy_intro());

        assert!(!route_cover_presses(&[(Press::VolumeStep(1), false)], |press| routed.push(press)));
        assert_eq!(routed.last(), Some(&Press::VolumeStep(1)));
    }

    #[test]
    fn w52_movie_resume_revoked_replay_keeps_only_input_until_next_live_frame() {
        let ctx = Context::default();
        let at = Instant::now();
        let mut rt = synthetic_launch(at, true);
        let a = rt.active.as_mut().unwrap();
        let (scope, prefs) = (a.scope, a.prefs);
        let choice = Choice { id: 9, app_id: 10, url: "synthetic".into() };
        a.cause = Cause::Preview(choice.id);
        a.selected = Some(choice.clone());
        a.preview = Some(Preview { scope, visit: 4, choice, prefs, frame: 1 });

        assert!(rt.prepare_replay(&ctx, Some(scope), prefs, Some(4), |_| true));
        assert!(rt.active.as_ref().unwrap().player.is_some());
        // Same-ID replacement/revocation on the repeat pass: invalidate
        // the old picture + sound immediately, but don't expose the card to A.
        assert!(rt.prepare_replay(&ctx, Some(scope), prefs, Some(4), |_| false));
        let shield = rt.active.as_ref().unwrap();
        assert!(shield.retiring && shield.player.is_none() && shield.selected.is_none() && shield.preview.is_none());
        assert_eq!(rt.preview_origin(), Some((scope, 4)));
        assert!(rt.prepare_replay(&ctx, Some(scope), prefs, Some(5), |_| panic!("no second probe")));
        assert!(rt.owns_existing_frame(scope, prefs, Some(5)));
        assert_eq!(rt.preview_origin(), Some((scope, 4)), "never retarget the retired preview to the current visit");
        let skip = route_cover_presses(&[(Press::A, true), (Press::B, true)], |_| panic!("not volume"));
        assert_eq!(rt.finish_if_due(skip, at), Some(FrameResult::Completed));
        assert_eq!(rt.finish_if_due(false, at), None);
        assert!(!rt.owns_existing_frame(scope, prefs, Some(5)));
        assert!(rt.preview_origin().is_none(), "the origin lives only with its shield");

        for next in [None, Some(Scope { epoch: scope.epoch + 1, ..scope })] {
            let mut rt = synthetic_launch(at, true);
            assert!(!rt.prepare_replay(&ctx, next, prefs, None, |_| true));
            assert!(rt.active.is_none()); // never cover a PIN or a different login
        }
    }

    #[test]
    fn w52_skip_wins_at_the_load_deadline_and_play_budget_cannot_loop() {
        let at = Instant::now();
        let just_before = at + LOAD_LIMIT - Duration::from_millis(1);
        let mut skipped = synthetic_launch(at, false);
        assert_eq!(skipped.finish_if_due(false, just_before), None);
        assert_eq!(skipped.finish_if_due(true, at + LOAD_LIMIT), Some(FrameResult::Completed));
        assert_eq!(skipped.finish_if_due(false, at + LOAD_LIMIT), None);
        assert!(!skipped.legacy_intro());

        let mut unshown = synthetic_launch(at, false);
        assert_eq!(unshown.finish_if_due(false, at + LOAD_LIMIT), Some(FrameResult::RestartIntro));
        assert!(unshown.legacy_intro());

        let mut shown = synthetic_launch(at, true);
        assert_eq!(shown.active.as_ref().unwrap().remaining(LOAD_LIMIT), PLAY_LIMIT - LOAD_LIMIT);
        assert_eq!(shown.finish_if_due(false, at + PLAY_LIMIT), Some(FrameResult::Completed));
        assert_eq!(shown.finish_if_due(false, at + PLAY_LIMIT), None);
        assert!(!shown.legacy_intro());
    }

    #[test]
    fn w52_launch_and_wake_cannot_promote_a_late_unpainted_first_frame() {
        let at = Instant::now();
        let early = at + LOAD_LIMIT - Duration::from_millis(1);
        for cause in [Cause::Launch, Cause::Wake] {
            let mut runtime = synthetic_launch(at, false);
            let attempt = runtime.active.as_mut().unwrap();
            attempt.cause = cause;
            attempt.player = Some(playback::Movie::synthetic(false));
            assert_eq!(runtime.finish_if_due(false, early), None);
            assert_eq!(runtime.finish_late_runtime_poll(early), None);
            assert_eq!(runtime.finish_late_runtime_poll(at + LOAD_LIMIT), Some(FrameResult::RestartIntro));
            assert_eq!(runtime.finish_late_runtime_poll(at + LOAD_LIMIT), None);

            let mut runtime = synthetic_launch(at, true);
            runtime.active.as_mut().unwrap().cause = cause;
            assert_eq!(runtime.finish_late_runtime_poll(at + LOAD_LIMIT), None);
            assert_eq!(runtime.finish_late_runtime_poll(at + PLAY_LIMIT), Some(FrameResult::Completed));
        }
        // Settings preview is still governed by its separate, existing path.
        let mut preview = synthetic_launch(at, false);
        preview.active.as_mut().unwrap().cause = Cause::Preview(9);
        assert_eq!(preview.finish_late_runtime_poll(at + LOAD_LIMIT), None);
        assert_eq!(preview.finish_if_due(false, at + LOAD_LIMIT), Some(FrameResult::PreviewFailed));
    }

    #[test]
    fn w52_runtime_return_filters_only_movie_held_keys_for_the_same_login() {
        use egui::Key::{Enter, Escape, Home};
        let ctx = Context::default();
        let at = Instant::now();
        let mut rt = synthetic_launch(at, false);
        let scope = rt.active.as_ref().unwrap().scope;
        let edge = |key, pressed, repeat| egui::Event::Key {
            key, physical_key: Some(key), pressed, repeat, modifiers: Default::default(),
        };
        let mut textures = FrameTextures::default();
        let mut key_events = |events, check: &mut dyn FnMut(&mut Runtime, &Context)| {
            let mut frame = ctx.run_ui(egui::RawInput { events, focused: true, ..Default::default() }, |ui| check(&mut rt, ui.ctx()));
            textures.finish(&mut frame);
        };
        key_events(vec![edge(Escape,true,false), edge(Enter,true,false)], &mut |rt,ctx| {
            assert_eq!(rt.finish_if_due(true, at), Some(FrameResult::Completed));
            rt.runtime_return = CoverReturnKeys::capture(ctx).map(|keys| (scope, keys));
        });
        key_events(vec![edge(Escape,true,true), edge(Enter,true,true), edge(Home,true,false)], &mut |rt,ctx| {
            rt.filter_runtime_return(ctx, Some(scope));
            assert_eq!(ctx.input(|i| (i.key_pressed(Escape), i.key_pressed(Enter), i.key_pressed(Home))), (false, false, true));
            assert!(!ctx.input(|i| i.raw.events.contains(&edge(Escape,true,true))));
        });
        key_events(vec![edge(Escape,true,true), edge(Escape,false,false), edge(Escape,true,false)], &mut |rt,ctx| {
            rt.filter_runtime_return(ctx, Some(scope));
            assert_eq!(ctx.input(|i| i.num_presses(Escape)), 1);
        });
        key_events(vec![edge(Enter,true,true)], &mut |rt,ctx| {
            rt.filter_runtime_return(ctx, Some(Scope { epoch: scope.epoch + 1, ..scope }));
            assert!(ctx.input(|i| i.key_pressed(Enter)));
            assert!(rt.runtime_return.is_none());
        });
    }

    #[test]
    fn w52_movie_hands_off_only_one_current_physical_guide_or_fresh_home() {
        let at = Instant::now();
        let mut rt = synthetic_launch(at, false);
        let mixed = [(Press::A,false),(Press::Guide,true),(Press::Guide,false),(Press::B,false),(Press::QuickAccess,false)];
        assert_eq!(rt.guide_handoff(&mixed, true, true), Some(true));
        assert_eq!(rt.guide_handoff(&mixed, true, false), Some(false));
        assert_eq!(rt.guide_handoff(&mixed, false, false), None);
        assert_eq!(rt.guide_handoff(&[(Press::B,false),(Press::QuickAccess,true)], true, true), None);
        rt.active.as_mut().unwrap().cause = Cause::Preview(9);
        assert_eq!(rt.guide_handoff(&mixed, true, true), None);
        rt.active.as_mut().unwrap().cause = Cause::Wake;
        assert_eq!(rt.guide_handoff(&mixed, true, true), Some(true));
        assert_eq!(rt.finish_if_due(route_cover_presses(&mixed, |_| panic!()), at), Some(FrameResult::Completed));
        assert_eq!(rt.guide_handoff(&mixed, true, true), None);
    }

    #[test]
    fn w52_movie_home_handoff_repeats_do_not_toggle_the_revealed_drawer() {
        use egui::Key::Home;
        let ctx = Context::default();
        let scope = Scope { owner: 12, epoch: 4 };
        let mut rt = Runtime::default();
        let edge = |pressed, repeat| egui::Event::Key {
            key: Home, physical_key: Some(Home), pressed, repeat, modifiers: Default::default(),
        };
        let mut textures = FrameTextures::default();
        let mut key_events = |events, check: &mut dyn FnMut(&mut Runtime, &Context)| {
            let mut frame = ctx.run_ui(egui::RawInput { events, focused: true, ..Default::default() }, |ui| check(&mut rt, ui.ctx()));
            textures.finish(&mut frame);
        };
        key_events(vec![edge(true,false)], &mut |rt,ctx| rt.filter_handed_off_home(ctx, Some(scope), true));
        key_events(vec![edge(true,true)], &mut |rt,ctx| {
            rt.filter_handed_off_home(ctx, Some(scope), false);
            assert!(!ctx.input(|i| i.key_pressed(Home)));
            assert!(rt.handed_off_home.is_some());
        });
        key_events(vec![edge(true,true), edge(false,false), edge(true,false)], &mut |rt,ctx| {
            rt.filter_handed_off_home(ctx, Some(scope), false);
            assert_eq!(ctx.input(|i| i.num_presses(Home)), 1);
            assert!(rt.handed_off_home.is_none());
            rt.filter_handed_off_home(ctx, Some(scope), true);
        });
        key_events(vec![edge(true,true)], &mut |rt,ctx| {
            rt.filter_handed_off_home(ctx, Some(Scope {epoch: scope.epoch + 1, ..scope}), false);
            assert!(ctx.input(|i| i.key_pressed(Home)));
            assert!(rt.handed_off_home.is_none());
        });
    }

    #[test]
    fn w52_changed_safe_attempt_uses_the_input_retirement_result_once() {
        let now = Instant::now();
        let mut runtime = synthetic_launch(now, true);
        let attempt = runtime.active.as_ref().unwrap();
        let (scope, prefs) = (attempt.scope, attempt.prefs);
        assert!(runtime.owns_existing_frame(scope, prefs, None));
        assert_eq!(runtime.finish_if_due(false, now), None);
        assert!(runtime.owns_existing_frame(scope, Prefs { id: 10, ..prefs }, None));
        assert_eq!(runtime.finish_if_due(false, now), Some(FrameResult::Completed));
        assert!(!runtime.owns_existing_frame(scope, prefs, None));
        assert_eq!(runtime.finish_if_due(false, now), None);
    }

    #[test]
    fn m32i_cover_keeps_only_real_same_login_wake_and_never_preview_or_reentry() {
        let a = Scope {owner:17, epoch:8};
        let b = Scope {owner:18, epoch:8};
        let next = Scope {owner:17, epoch:9};
        let mut gate = EntryGate::default();
        gate.cover(a);
        gate.confirmed_wake();
        assert!(!gate.take_wake(a, false), "a power menu cannot mint a safe witness");
        gate.last_safe = Some(a);
        gate.cover(a); gate.cover(a);
        assert!(gate.last_safe.is_none(), "a preview may not inherit the covered surface");
        assert!(!gate.take_wake(a, false), "open/cancel is not a system wake");
        gate.confirmed_wake(); gate.confirmed_wake();
        gate.cover(a); // QAM/Guide still covers ROOT for the first wake frame.
        assert!(gate.take_wake(a, false)); assert!(!gate.take_wake(a, false));
        for other in [b, next] {
            gate.last_safe = Some(a); gate.cover(a); gate.cover(other);
            gate.confirmed_wake(); assert!(!gate.take_wake(other, false)); assert!(!gate.take_wake(a, false));
        }
        gate.last_safe = Some(a); gate.cover(a); gate.retire(); // logout/game/PIN path
        gate.confirmed_wake(); assert!(!gate.take_wake(a, false));
    }

    #[test]
    fn m43f_wake_yields_to_first_live_root_input_without_replaying() {
        let now = Instant::now();
        let ctx = Context::default();
        let mut rt = synthetic_launch(now, false);
        let scope = rt.active.as_ref().unwrap().scope;
        let (old_player, old_probe) = playback::Movie::pending_fixture();
        rt.active.as_mut().unwrap().player = Some(old_player);
        rt.gate.last_safe = Some(scope);

        rt.confirmed_wake();
        assert!(rt.active.is_none(), "no old decoder may survive suspend");
        assert!(old_probe.try_send(true).is_err());
        // The safety menu can delay admission. On return to the same live
        // interactive target, an already supplied fresh action takes priority.
        rt.cover_same_login(&ctx, scope);
        assert!(!rt.gate.take_wake(scope, true));
        assert!(!rt.gate.take_wake(scope, false), "the next idle frame must not restart it");
        assert!(!rt.legacy_intro());

        // A distinct genuine wake with no input still admits exactly once.
        rt.gate.last_safe = Some(scope);
        rt.confirmed_wake();
        assert!(rt.gate.take_wake(scope, false));
        assert!(!rt.gate.take_wake(scope, false));
    }

    #[test]
    fn m32i_runtime_power_cover_drops_decoder_then_waits_for_exact_login_wake() {
        let now = Instant::now();
        let ctx = Context::default();
        let mut rt = synthetic_launch(now, false);
        let a = rt.active.as_ref().unwrap().scope;
        rt.gate.last_safe = Some(a);
        rt.cover_same_login(&ctx, a);
        assert!(rt.active.is_none());
        assert!(rt.gate.last_safe.is_none());
        rt.confirmed_wake();
        rt.cover_same_login(&ctx, a);
        assert!(rt.active.is_none(), "confirmed wake never paints over the power menu");
        // Resolving a safe ROOT frame consumes the same gate as prepare().
        assert!(rt.gate.take_wake(a, false));
        assert!(!rt.gate.take_wake(a, false));
        rt.gate.last_safe = Some(a); rt.cover_same_login(&ctx, a);
        rt.check_login(&ctx, a.owner, a.epoch + 1); rt.confirmed_wake();
        assert!(!rt.gate.take_wake(a, false));
        rt.gate.last_safe = Some(a); rt.cover_same_login(&ctx, a);
        rt.retire(&ctx); rt.confirmed_wake(); assert!(!rt.gate.take_wake(a, false));
    }

    #[test]
    fn w49_launch_once_and_confirmed_wake_does_not_cross_login() {
        let old=Scope { owner:1,epoch:2 };
        let new=Scope { owner:1,epoch:3 };
        let mut gate=EntryGate::default();gate.arm();
        let now = Instant::now();
        assert!(!gate.admit_launch(None, None, true, false, now));
        assert!(!gate.admit_launch(Some(old.owner), None, true, false, now));
        assert!(gate.admit_launch(Some(old.owner), Some(old), true, false, now));
        gate.arm();
        assert!(!gate.admit_launch(Some(old.owner), Some(old), true, false, now));
        gate.last_safe=Some(old);gate.confirmed_wake();
        assert!(!gate.take_wake(new, false));assert!(!gate.take_wake(old, false));
        gate.last_safe=Some(new);gate.confirmed_wake();gate.confirmed_wake();
        assert!(gate.take_wake(new, false));assert!(!gate.take_wake(new, false));
        gate.last_safe=Some(new);gate.retire();gate.confirmed_wake();assert!(!gate.take_wake(new, false));
    }

    #[test]
    fn m28g_failed_source_is_skipped_by_automatic_launch_and_wake_only_within_login() {
        fn fixture(id: u64, raw: &str) -> ProfileItemChoice {
            ProfileItemChoice { id, app_id: 10, movie: raw.into(), ..Default::default() }
        }

        let now = Instant::now();
        let mut runtime = synthetic_launch(now, false);
        let (scope, prefs) = { let a = runtime.active.as_ref().unwrap(); (a.scope, a.prefs) };
        let prefs = Prefs { id: 8, shuffle: false, resume: true, ..prefs };
        let first = fixture(8, "items/10/failed.webm");
        let alias = fixture(9, "items/10/failed.webm");
        let other = fixture(10, "items/10/other.mp4");
        let rows = [first.clone(), alias, other];
        let picked = choose(&rows, prefs, Cause::Launch, 0, |_| false).unwrap();
        runtime.active.as_mut().unwrap().selected = Some(picked.clone());
        assert_eq!(runtime.finish_failed_source(now), FrameResult::RestartIntro);
        let failed = runtime.failed_sources[0].clone();
        let window = now + Duration::from_secs(1);
        let current = |url: &str| failed_remaining(&runtime.failed_sources, scope, url, window).is_some();
        assert!(current(&picked.url));
        assert_eq!(runtime.automatic_fallback_remaining(scope.owner, scope.epoch, window,
            [picked.url.as_str(), picked.url.as_str()].into_iter()), Some(FAILED_SOURCE_COOLDOWN - Duration::from_secs(1)));
        let different = playable_url(&rows[2]).unwrap();
        assert_eq!(runtime.automatic_fallback_remaining(scope.owner, scope.epoch, window,
            [picked.url.as_str(), different.as_str()].into_iter()), None);
        assert_eq!(runtime.automatic_fallback_remaining(scope.owner, scope.epoch + 1, window,
            [picked.url.as_str()].into_iter()), None);
        assert!(choose(&rows, prefs, Cause::Wake, 0, current).is_none(),
            "a recently failed fixed source falls back, never chooses a different movie");
        let shuffle = Prefs { shuffle: true, ..prefs };
        for cause in [Cause::Launch, Cause::Wake] {
            assert_eq!(choose(&rows, shuffle, cause, 0, current).unwrap().id, 10);
            assert!(choose(&rows[..2], shuffle, cause, 1, current).is_none());
        }
        assert_eq!(choose(&rows, shuffle, Cause::Preview(8), 0, current).unwrap().id, 8);
        assert_eq!(choose(&rows, shuffle, Cause::Preview(9), 0, current).unwrap().id, 9);
        assert_eq!(failed.remaining(Scope { epoch: scope.epoch + 1, ..scope }, window), None);
        assert_eq!(failed.remaining(Scope { owner: scope.owner + 1, ..scope }, window), None);
        assert_eq!(failed.remaining(scope, now + FAILED_SOURCE_COOLDOWN), None);
        let replacement = fixture(8, "items/10/replacement.webm");
        assert_eq!(choose(&[replacement], prefs, Cause::Wake, 0, current).unwrap().id, 8);
        assert!(choose(&[first.clone(), first], prefs, Cause::Preview(8), 0, current).is_none());
        runtime.check_login(&Context::default(), scope.owner, scope.epoch + 1);
        assert!(runtime.failed_sources.is_empty());
    }

    #[test]
    fn m29yn_launch_waits_for_live_scope_but_never_reopens_after_handoff() {
        let now = Instant::now();
        let a = Scope { owner: 11, epoch: 9 };
        let b = Scope { owner: 22, epoch: 10 };
        let mut gate = EntryGate::default();
        gate.arm();
        assert!(!gate.admit_launch(Some(a.owner), Some(Scope { epoch:0, ..a }), true, false, now));
        assert!(gate.pending && !gate.consumed);
        assert!(gate.admit_launch(Some(a.owner), Some(a), true, false, now + Duration::from_secs(1)));
        assert!(!gate.admit_launch(Some(a.owner), Some(a), true, false, now + Duration::from_secs(2)));
        for (allowed, interacted) in [(false,false), (true,true)] {
            let mut gate = EntryGate::default();
            gate.arm();
            assert!(!gate.admit_launch(Some(a.owner), None, allowed, interacted, now));
            assert!(gate.consumed);
            assert!(!gate.admit_launch(Some(a.owner), Some(a), true, false, now + Duration::from_secs(1)));
        }
        let mut changed = EntryGate::default();
        changed.arm();
        changed.watch_login(Some(a.owner), now);
        assert!(!changed.admit_launch(Some(b.owner), Some(b), true, false, now + Duration::from_secs(1)));
        assert!(!changed.admit_launch(Some(a.owner), Some(a), true, false, now + Duration::from_secs(2)));
        let mut reconnected = EntryGate::default();
        reconnected.arm();
        reconnected.watch_login(Some(a.owner), now);
        reconnected.watch_epoch(a.epoch);
        reconnected.watch_epoch(a.epoch + 1);
        assert!(!reconnected.admit_launch(Some(a.owner), Some(Scope {epoch:a.epoch+1,..a}),
            true, false, now + Duration::from_secs(1)));
        let mut expired = EntryGate::default();
        expired.arm();
        expired.watch_login(Some(a.owner), now);
        assert!(!expired.admit_launch(Some(a.owner), Some(a), true, false, now + ENTRY_WINDOW));
        expired.arm();
        assert!(!expired.pending && expired.consumed);
    }

    #[test]
    fn m29yn_two_failed_urls_stay_retired_until_first_exact_expiry() {
        let now = Instant::now();
        let mut rt = synthetic_launch(now, false);
        let scope = rt.active.as_ref().unwrap().scope;
        let prefs = Prefs { id: 8, shuffle: true, resume: true, ..rt.active.as_ref().unwrap().prefs };
        let rows = [
            ProfileItemChoice{ id:8, app_id:10, movie:"items/10/a.mp4".into(), ..Default::default() },
            ProfileItemChoice{ id:9, app_id:10, movie:"items/10/b.webm".into(), ..Default::default() },
            ProfileItemChoice{ id:10, app_id:10, movie:"items/10/a.mp4".into(), ..Default::default() },
        ];
        let a = choose(&rows, prefs, Cause::Launch, 0, |_| false).unwrap();
        rt.active.as_mut().unwrap().selected = Some(a.clone());
        assert_eq!(rt.finish_failed_source(now), FrameResult::RestartIntro);
        let later = now + Duration::from_secs(2);
        let b = choose(&rows, prefs, Cause::Wake, 0, |url|
            failed_remaining(&rt.failed_sources, scope, url, later).is_some()).unwrap();
        assert_ne!(a.url, b.url);
        rt.active = synthetic_launch(later, false).active.take();
        rt.active.as_mut().unwrap().selected = Some(b.clone());
        assert_eq!(rt.finish_failed_source(later), FrameResult::RestartIntro);
        assert_eq!(rt.failed_sources.len(), 2);
        assert!(choose(&rows, prefs, Cause::Wake, 0, |url|
            failed_remaining(&rt.failed_sources, scope, url, later).is_some()).is_none());
        assert_eq!(rt.automatic_fallback_remaining(scope.owner, scope.epoch, later,
            [a.url.as_str(), b.url.as_str()].into_iter()), Some(FAILED_SOURCE_COOLDOWN - Duration::from_secs(2)));
        let expired = now + FAILED_SOURCE_COOLDOWN;
        assert_eq!(choose(&rows, prefs, Cause::Wake, 0, |url|
            failed_remaining(&rt.failed_sources, scope, url, expired).is_some()).unwrap().url, a.url);
        assert_eq!(rt.automatic_fallback_remaining(scope.owner, scope.epoch, expired,
            [a.url.as_str(), b.url.as_str()].into_iter()), None);
        assert_eq!(choose(&rows, prefs, Cause::Preview(9), 0, |url|
            failed_remaining(&rt.failed_sources, scope, url, later).is_some()).unwrap().url, b.url);
        rt.check_login(&Context::default(), scope.owner, scope.epoch + 1);
        assert!(rt.failed_sources.is_empty());
    }

    #[test]
    fn m28g_failed_source_is_not_inferred_from_skip_or_playback_cap() {
        let now = Instant::now();
        let choice = Choice { id: 8, app_id: 10, url: "synthetic source witness".into() };
        let mut skipped = synthetic_launch(now, false);
        skipped.active.as_mut().unwrap().selected = Some(choice.clone());
        assert_eq!(skipped.finish_if_due(true, now + LOAD_LIMIT), Some(FrameResult::Completed));
        assert!(skipped.failed_sources.is_empty());

        let mut painted = synthetic_launch(now, true);
        painted.active.as_mut().unwrap().selected = Some(choice.clone());
        assert_eq!(painted.finish_if_due(false, now + PLAY_LIMIT), Some(FrameResult::Completed));
        assert!(painted.failed_sources.is_empty());

        let mut expired = synthetic_launch(now, false);
        expired.active.as_mut().unwrap().selected = Some(choice.clone());
        assert_eq!(expired.finish_if_due(false, now + LOAD_LIMIT), Some(FrameResult::RestartIntro));
        assert_eq!(expired.failed_sources[0].url, choice.url);

        let mut preview = synthetic_launch(now, false);
        let active = preview.active.as_mut().unwrap();
        active.cause = Cause::Preview(8);
        active.selected = Some(choice);
        assert_eq!(preview.finish_failed_source(now), FrameResult::PreviewFailed);
        assert!(preview.failed_sources.is_empty());
    }

    #[test]
    fn m29u_movie_card_status_never_confuses_poster_with_download_or_stale_failure() {
        use CardSourceStatus::*;
        let now = Instant::now();
        let item = ProfileItemChoice { id: 7, app_id: 42, image: "items/42/poster.png".into(),
            movie: "items/42/movie.mp4".into(), ..Default::default() };
        let url = playable_url(&item).expect("synthetic canonical decoder URL");
        let mut rt = Runtime::default();
        let status = |rt: &Runtime, owner, epoch, list: Option<&[ProfileItemChoice]>, at|
            rt.card_source_status(owner, epoch, 7, list, at);
        assert_eq!(status(&rt, 11, 1, None, now), Unknown);
        assert_eq!(status(&rt, 11, 1, Some(&[]), now), Missing);
        assert_eq!(status(&rt, 11, 1, Some(std::slice::from_ref(&item)), now), Unknown);
        assert_eq!(status(&rt, 11, 1, Some(&[item.clone(), item.clone()]), now), Missing);
        let mut invalid = item.clone();
        invalid.movie.clear();
        assert_eq!(status(&rt, 11, 1, Some(std::slice::from_ref(&invalid)), now), Missing);
        assert!(public_thumbnail(&invalid).is_some(), "poster is not a playable movie");
        rt.failed_sources.push(FailedSource { scope: Scope { owner: 11, epoch: 1 }, item_id:7, app_id:42,
            url: url.clone(), at: now });
        assert_eq!(status(&rt, 11, 1, Some(std::slice::from_ref(&item)), now),
            RecentFailure(FAILED_SOURCE_COOLDOWN));
        assert_eq!(status(&rt, 12, 1, Some(std::slice::from_ref(&item)), now), Unknown);
        assert_eq!(status(&rt, 11, 2, Some(std::slice::from_ref(&item)), now), Unknown);
        assert_eq!(status(&rt, 0, 0, Some(std::slice::from_ref(&item)), now), Unknown);
        assert_eq!(status(&rt, 11, 1, None, now), Unknown);
        let mut replaced = item.clone();
        replaced.movie = "items/42/replacement.mp4".into();
        assert_eq!(status(&rt, 11, 1, Some(std::slice::from_ref(&replaced)), now), Unknown);
        assert_eq!(status(&rt, 11, 1, Some(std::slice::from_ref(&item)), now + FAILED_SOURCE_COOLDOWN), Unknown);
    }

    #[test]
    fn m32i_recent_failure_uses_current_offline_ownership_not_disk_or_an_old_url() {
        let now = Instant::now();
        let mut rt = synthetic_launch(now, false);
        let a = rt.active.as_ref().unwrap().scope;
        let item = ProfileItemChoice {id:7, app_id:42, movie:"items/42/clip.mp4".into(), ..Default::default()};
        let choice = Choice {id:7, app_id:42, url:playable_url(&item).unwrap()};
        assert!(remote_retry(true, false, Some(std::slice::from_ref(&item)), &choice).is_some());
        assert!(remote_retry(false, false, Some(std::slice::from_ref(&item)), &choice).is_none());
        assert!(remote_retry(true, true, Some(std::slice::from_ref(&item)), &choice).is_none());
        assert!(remote_retry(true, false, None, &choice).is_none());
        assert!(remote_retry(true, false, Some(&[item.clone(), item.clone()]), &choice).is_none());
        rt.active.as_mut().unwrap().selected = Some(choice.clone());
        assert_eq!(rt.finish_failed_source(now), FrameResult::RestartIntro);
        let status = |at, id| rt.card_source_status(a.owner, a.epoch, id, None, at);
        assert_eq!(status(now, 7), CardSourceStatus::Unknown);
        owned_cache::with_fixture_inventory(a.login(), std::slice::from_ref(&item), || {
            assert_eq!(status(now, 7), CardSourceStatus::RecentFailure(FAILED_SOURCE_COOLDOWN));
            assert_eq!(status(now, 8), CardSourceStatus::Unknown);
            assert_eq!(status(now + FAILED_SOURCE_COOLDOWN, 7), CardSourceStatus::Unknown);
            assert_eq!(rt.card_source_status(a.owner, a.epoch + 1, 7, None, now), CardSourceStatus::Unknown);
        });
        let replacement = ProfileItemChoice {movie:"items/42/next.mp4".into(), ..item};
        assert!(remote_retry(true, false, Some(std::slice::from_ref(&replacement)), &choice).is_none());
        owned_cache::with_fixture_inventory(a.login(), &[replacement], || {
            assert_eq!(status(now, 7), CardSourceStatus::Unknown);
        });
    }

    #[test]
    fn w52_m27q_playback_prefers_verified_local_clip_and_fails_closed_offline() {
        let dir = tempfile::tempdir().unwrap();
        let spec = owned_cache::AssetSpec::from_parts(
            1001,
            7,
            42,
            "items/42/intro.mp4",
            "Intro",
            None,
        )
        .unwrap();
        let clip = owned_cache::commit_verified_bytes(
            dir.path(),
            &spec,
            &owned_cache::synthetic_mp4(0x55),
        )
        .unwrap();
        let choice = Choice {
            id: 7,
            app_id: 42,
            url: spec.source_url.clone(),
        };

        // Online + cached -> Local with online fallback.
        let (src_online_cached, prefer_local) =
            resolve_playback_source(&choice, Some(clip.clone()), true).unwrap();
        assert_eq!(prefer_local, clip.format.local_player_supported());
        assert!(matches!(
            src_online_cached,
            playback::PlaybackSource::Local { ref remote_fallback, .. }
                if remote_fallback.is_some() != prefer_local
        ));

        // Online + uncached -> Remote.
        let (src_online_remote, prefer_local) = resolve_playback_source(&choice, None, true).unwrap();
        assert!(!prefer_local);
        assert!(matches!(src_online_remote, playback::PlaybackSource::Remote(_)));

        // Offline + uncached -> None (fail closed, no remote stream).
        assert!(resolve_playback_source(&choice, None, false).is_none());

        // Offline + cached -> matches local_player_supported() with NO remote fallback.
        let offline = resolve_playback_source(&choice, Some(clip.clone()), false);
        if clip.format.local_player_supported() {
            let (src, prefer) = offline.expect("local MP4 playable offline");
            assert!(prefer);
            assert!(matches!(
                src,
                playback::PlaybackSource::Local { remote_fallback: None, .. }
            ));
        } else {
            assert!(offline.is_none());
        }

        // Switching login retires card readouts alongside runtime cover.
        let ctx = Context::default();
        owned_cache::publish_card_readout(
            "startup-movie-0123456789abcdef-select-7".into(),
            7,
            owned_cache::CacheStatus::Downloaded,
            None,
        );
        assert!(owned_cache::lookup_card_status("startup-movie-0123456789abcdef-select-7").is_some());
        let mut rt = Runtime::default();
        rt.check_login(&ctx, 0, 0);
        assert!(owned_cache::lookup_card_status("startup-movie-0123456789abcdef-select-7").is_none());
    }

    #[test]
    fn w49_preview_default_or_other_owner_cannot_start_and_url_format_is_real() {
        let owner=Scope {owner:1,epoch:2};let next=Scope {owner:1,epoch:3};
        let preview=Preview{scope:owner,visit:41,choice:Choice{id:8,app_id:10,
            url:"synthetic witness".into()},prefs:Prefs{owner:1,id:0,shuffle:false,resume:true},frame:20};
        assert_eq!(preview_cause(&preview,owner,Some(owner),Some(41),21),Some(Cause::Preview(8)));
        assert!(preview_cause(&preview,next,Some(owner),Some(41),21).is_none());
        assert!(preview_cause(&preview,next,Some(next),Some(41),21).is_none());
        assert!(preview_cause(&preview,owner,Some(owner),None,21).is_none());
        assert!(preview_cause(&preview,owner,Some(owner),Some(42),21).is_none());
        assert!(preview_cause(&preview,owner,Some(owner),Some(41),22).is_none());
        let p=Prefs{owner:1,id:0,shuffle:false,resume:true};
        assert!(choose(&[],p,Cause::Preview(0),1, |_| false).is_none());
        assert!(choose(&[],p,Cause::Launch,1, |_| false).is_none());
        let item=ProfileItemChoice {id:8,app_id:10,movie:"file:///tmp/test.mp4".into(),..Default::default()};
        assert!(playable_url(&item).is_none());
        let mut item=item;item.movie="https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/10/fixture.webm".into();
        let url=playable_url(&item).expect("owned canonical WebM");
        assert!(matches!(playback::source(&url),Some(video::Source::Webm(_))));
        assert!(choose(std::slice::from_ref(&item),p,Cause::Preview(8),0, |_| false).is_some());
        item.movie="items/11/fixture.webm".into();
        assert!(playable_url(&item).is_none());
        item.movie="items/10/synthetic.mp4".into();
        let mut second=item.clone();second.id=9;second.movie="items/10/synthetic2.mp4".into();
        let mut selected=p;selected.id=item.id;
        let rows=[item.clone(),second.clone()];
        let first=choose(&rows,selected,Cause::Launch,0, |_| false).expect("owned canonical MP4");
        assert_eq!(first.id,item.id);
        assert!(choice_still_owned(&rows,&first));
        assert!(!choice_still_owned(&[second.clone()],&first));
        assert_eq!(choose(&rows,selected,Cause::Preview(second.id),0, |_| false).unwrap().id,second.id);
        selected.shuffle=true;
        assert_eq!(choose(&rows,selected,Cause::Launch,1, |_| false).unwrap().id,second.id);
        // The same admitted A/B set can pick B on wake even though A is
        // remembered. Turning shuffle off still restores A without playback.
        let waking = Prefs { resume: true, ..selected };
        assert_eq!(choose(&rows, waking, Cause::Wake, 1, |_| false).unwrap().id, second.id);
        let fixed = Prefs { shuffle: false, ..waking };
        assert_eq!(choose(&rows, fixed, Cause::Wake, 1, |_| false).unwrap().id, item.id);
        let mut revoked=item.clone();revoked.movie="items/10/changed.mp4".into();
        assert!(!choice_still_owned(&[revoked],&first));
        assert!(choose(&[item.clone(),item.clone()],p,Cause::Preview(item.id),0, |_| false).is_none());
        // Same ID and convenient valid URL are not the exact selected movie.
        let ticket=Preview { scope:owner,visit:41,choice:first.clone(),prefs:selected,frame:21 };
        assert!(choice_still_owned(&rows,&ticket.choice));
        let changed_url=ProfileItemChoice {movie:"items/10/replacement.webm".into(),..item.clone()};
        assert!(choose(std::slice::from_ref(&changed_url),p,Cause::Preview(item.id),0, |_| false).is_some());
        assert!(!choice_still_owned(&[changed_url],&ticket.choice));
        let changed_app=ProfileItemChoice {app_id:11,movie:"items/11/replacement.webm".into(),..item.clone()};
        assert!(choose(std::slice::from_ref(&changed_app),p,Cause::Preview(item.id),0, |_| false).is_some());
        assert!(!choice_still_owned(&[changed_app],&ticket.choice));
        assert!(!choice_still_owned(&[item.clone(),item],&ticket.choice));
    }

    #[test]
    fn m29e_preview_play_cap_b_cancel_and_app_switch_hide_exit_cleanly() {
        let ctx = Context::default();
        let at = Instant::now();
        let scope = Scope { owner: 12, epoch: 4 };
        let prefs = Prefs { owner: 12, id: 9, shuffle: false, resume: true };
        let choice = Choice { id: 17, app_id: 10, url: "synthetic.fixture.webm".into() };
        let make_preview = |player| Attempt {
            scope,
            cause: Cause::Preview(choice.id),
            prefs,
            at,
            retiring: false, retired_preview_origin: None,
            preview: Some(Preview { scope, visit: 8, choice: choice.clone(), prefs, frame: 1 }),
            selected: Some(choice.clone()),
            source: None,
            player: Some(player),
        };

        // 1. A preview that already presented frames hitting PLAY_LIMIT completes
        // cleanly without a bogus failure toast or automatic-source cooldown.
        let mut played = Runtime {
            active: Some(make_preview(playback::Movie::synthetic(true))),
            ..Default::default()
        };
        assert_eq!(played.finish_if_due(false, at + PLAY_LIMIT), Some(FrameResult::Completed));
        assert!(played.active.is_none());
        assert!(played.failed_sources.is_empty());
        assert!(played.legacy_intro());

        // 2. An unpainted preview hitting LOAD_LIMIT still reports PreviewFailed
        // without poisoning automatic launch/wake cooldown.
        let mut load_timed_out = Runtime {
            active: Some(make_preview(playback::Movie::synthetic(false))),
            ..Default::default()
        };
        assert_eq!(load_timed_out.finish_if_due(false, at + LOAD_LIMIT), Some(FrameResult::PreviewFailed));
        assert!(load_timed_out.failed_sources.is_empty());
        assert!(load_timed_out.legacy_intro());

        // 3. B cancel during preview drops the live probe immediately, never
        // hands off Guide, and never records a source failure.
        let (pending_player, probe_tx) = playback::Movie::pending_fixture();
        let mut b_cancel = Runtime { active: Some(make_preview(pending_player)), ..Default::default() };
        let presses = [(Press::Guide, false), (Press::B, false)];
        assert_eq!(b_cancel.guide_handoff(&presses, true, true), None);
        let skip = route_cover_presses(&presses, |_| panic!("not a volume press"));
        assert!(skip);
        assert_eq!(b_cancel.finish_if_due(skip, at), Some(FrameResult::Completed));
        assert!(probe_tx.try_send(true).is_err());
        assert!(b_cancel.failed_sources.is_empty());
        assert!(b_cancel.legacy_intro());

        // 4. App switch (hide) retires an active preview, drops its probe, clears
        // queued next-frame preview ticket and return key fence, without
        // suppressing legacy intro or erasing a confirmed wake ticket.
        let (hide_player, hide_probe_tx) = playback::Movie::pending_fixture();
        let mut hidden = Runtime::default();
        hidden.gate.last_safe = Some(scope);
        hidden.confirmed_wake();
        hidden.active = Some(make_preview(hide_player));
        let escape_down = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let mut out = ctx.run_ui(egui::RawInput { events: vec![escape_down], focused: true, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            assert!(enqueue_preview(ctx, scope, 8, choice.clone(), prefs));
            hidden.preview_return = PreviewReturn::capture(ctx, scope, 8);
            assert!(hidden.preview_return.is_some());
            hidden.hide(ctx);
            assert!(hidden.active.is_none());
            assert!(hidden.preview_return.is_none());
            assert!(ctx.data(|d| d.get_temp::<Preview>(preview_key())).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(hide_probe_tx.try_send(true).is_err());
        assert!(hidden.failed_sources.is_empty());
        assert!(hidden.legacy_intro());
        assert!(hidden.gate.take_wake(scope, false));
    }
}
