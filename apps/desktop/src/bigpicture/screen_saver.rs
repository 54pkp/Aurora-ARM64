//! ROOT-only, cached-art screen saver. An idle UI is not authorization to
//! suspend, change brightness, capture a game or fetch additional artwork.
use egui::{Context, Event, Id, Ui, ViewportId};
use std::time::{Duration, Instant};
use super::input::Press;
mod slideshow;
mod shot_policy;
pub(crate) use shot_policy::{ShotMode,ShotOwner,ShotView,view as shot_view,request as request_shot_mode};

const PREVIEW_LIMIT: Duration = Duration::from_secs(30);
const SAFETY_RECHECK: Duration = Duration::from_secs(5);
const ART_POLL: Duration = Duration::from_secs(5);
const ART_MAX_AGE: Duration = Duration::from_secs(15);

/// Only this account's local source preference; no media, screenshot,
/// startup-movie, power or account history is stored here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecentArtOwner { owner: model::SteamId, login: u64, connection: Option<u64> }
impl RecentArtOwner {
    #[cfg(test)]
    pub(crate) fn synthetic(owner:model::SteamId,login:u64)->Self { Self{owner,login,connection:Some(1)} }
    pub(crate) fn current(state: &client::State) -> Option<Self> {
        let owner=crate::offline_ui::session_owner(state)?;
        (owner!=0 && state.launch_epoch!=0 && state.online()
            && state.phase==client::state::Phase::LoggedIn).then_some(Self {
                owner, login:state.launch_epoch, connection:state.connection_attempt,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct RecentPolicy { version: u8, owner: model::SteamId, enabled: bool }
impl RecentPolicy {
    // The previous native saver included artwork; preserve its default only
    // for a currently authenticated owner, now restricted to personal recent
    // games. A corrupt/wrong-owner record must not fall back to this default.
    fn initial(owner:model::SteamId)->Self { Self {version:1,owner,enabled:true} }
    fn valid(self,owner:model::SteamId)->bool { owner!=0 && self.owner==owner && self.version==1 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecentArtView {
    pub(crate) enabled: Option<bool>,
    pub(crate) busy: bool,
    pub(crate) saving: bool,
    pub(crate) failed: bool,
    revision:u64,
    confirmed:Option<bool>,
}

impl RecentArtView {
    #[cfg(test)]
    pub(crate) fn synthetic(enabled:bool)->Self {
        Self {enabled:Some(enabled),confirmed:Some(enabled),revision:1,..Self::default()}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecentTicket { scope:RecentArtOwner, revision:u64, saving:bool, wanted:Option<bool> }
#[derive(Clone, Copy)]
enum RecentWork { Read, Save {before:RecentPolicy, after:RecentPolicy} }

#[derive(Default)]
struct RecentCache {
    scope:Option<RecentArtOwner>, observed:Option<RecentPolicy>, sampled:Option<Instant>,
    last_attempt:Option<Instant>, pending:Option<RecentTicket>, revision:u64, failed:bool,
}
impl RecentCache {
    fn bump(&mut self) { self.revision=self.revision.saturating_add(1); }
    fn bind(&mut self,scope:Option<RecentArtOwner>)->bool {
        if self.scope==scope { return false; }
        self.scope=scope; self.observed=None; self.sampled=None;
        self.last_attempt=None; self.failed=false; self.bump(); true
        // Old pending worker remains occupied until its receipt is drained.
    }
    fn view(&self,scope:Option<RecentArtOwner>,now:Instant)->RecentArtView {
        if scope.is_none() || self.scope!=scope || self.revision==u64::MAX { return RecentArtView::default(); }
        let fresh=self.sampled.is_some_and(|at|now.saturating_duration_since(at)<ART_MAX_AGE);
        let saving=self.pending.is_some_and(|t|Some(t.scope)==scope && t.revision==self.revision && t.saving);
        let enabled=self.observed.filter(|_|fresh || self.failed || saving).map(|p|p.enabled);
        RecentArtView { enabled, busy:self.pending.is_some(), saving, failed:self.failed, revision:self.revision,
            confirmed:if fresh && !saving { self.observed.map(|p|p.enabled) } else {None} }
    }
    fn begin_read(&mut self,now:Instant)->Option<(RecentTicket,RecentWork)> {
        let scope=self.scope?;
        if self.revision==u64::MAX || self.pending.is_some()
            || self.last_attempt.is_some_and(|at|now.saturating_duration_since(at)<ART_POLL) {return None;}
        let ticket=RecentTicket{scope,revision:self.revision,saving:false,wanted:None};
        self.pending=Some(ticket);self.last_attempt=Some(now);Some((ticket,RecentWork::Read))
    }
    fn begin_edit(&mut self,scope:RecentArtOwner,shown:RecentArtView,now:Instant)->Option<(RecentTicket,RecentWork)> {
        let before=self.observed?;
        if !before.valid(scope.owner) || self.scope!=Some(scope) || self.revision>=u64::MAX-1
            || self.pending.is_some() || self.view(Some(scope),now)!=shown || shown.enabled!=Some(before.enabled) {return None;}
        let after=RecentPolicy{enabled:!before.enabled,..before};
        // Revoke any active/pending old cover immediately. Do not publish the
        // new checkbox value until the explicit write and actual readback agree.
        self.bump();
        let ticket=RecentTicket{scope,revision:self.revision,saving:true,wanted:Some(after.enabled)};
        self.pending=Some(ticket);self.last_attempt=Some(now);self.failed=false;
        Some((ticket,RecentWork::Save{before,after}))
    }
    fn finish(&mut self,ticket:RecentTicket,result:Option<RecentPolicy>,now:Instant)->bool {
        if self.pending!=Some(ticket) {return false;}
        self.pending=None;
        if self.scope!=Some(ticket.scope) || self.revision!=ticket.revision {return true;}
        let old=self.view(self.scope,now).confirmed;
        match result.filter(|p|p.valid(ticket.scope.owner) && ticket.wanted.is_none_or(|wanted|p.enabled==wanted)) {
            Some(actual)=>{
                if old!=Some(actual.enabled) || self.failed {self.bump();}
                self.observed=Some(actual);self.sampled=Some(now);self.failed=false;
            }
            None=>{
                // Preserve the previous visible selection with a failure
                // indication, but an unconfirmed policy cannot source artwork.
                self.sampled=None;self.failed=true;self.bump();
            }
        }
        self.last_attempt=Some(now);true
    }
}

struct RecentWorker {
    ticket:RecentTicket,
    cancelled:std::sync::Arc<std::sync::atomic::AtomicBool>,
    result:std::sync::mpsc::Receiver<Option<RecentPolicy>>,
}
thread_local! {
    static RECENT_PREF:std::cell::RefCell<RecentCache> = std::cell::RefCell::new(RecentCache::default());
    static RECENT_WORKER:std::cell::RefCell<Option<RecentWorker>> = const {std::cell::RefCell::new(None)};
}

pub(crate) fn recent_art_view(scope:Option<RecentArtOwner>)->RecentArtView {
    RECENT_PREF.with(|cache|cache.borrow().view(scope,Instant::now()))
}

fn recent_art_path(owner:model::SteamId)->std::path::PathBuf {
    client::store::config_dir_for_read().join(format!("game_saver_recent_art_v1_{owner}.json"))
}
fn read_recent_art_at(path:&std::path::Path,owner:model::SteamId)->std::io::Result<RecentPolicy> {
    use std::io::{Error,ErrorKind,Read};
    const LIMIT:u64=64*1024;
    if owner==0 {return Err(ErrorKind::InvalidInput.into());}
    let meta=match std::fs::symlink_metadata(path) {
        Err(e) if e.kind()==ErrorKind::NotFound=>return Ok(RecentPolicy::initial(owner)),
        other=>other?,
    };
    if !meta.is_file() || meta.len()>LIMIT {return Err(ErrorKind::InvalidData.into());}
    let mut options=std::fs::OpenOptions::new();options.read(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK); }
    let file=options.open(path)?;
    if !file.metadata()?.is_file() {return Err(ErrorKind::InvalidData.into());}
    let mut bytes=Vec::new();file.take(LIMIT+1).read_to_end(&mut bytes)?;
    if bytes.len() as u64>LIMIT {return Err(ErrorKind::InvalidData.into());}
    let actual:RecentPolicy=serde_json::from_slice(&bytes).map_err(|e|Error::new(ErrorKind::InvalidData,e))?;
    if !actual.valid(owner) {return Err(ErrorKind::InvalidData.into());}
    Ok(actual)
}

fn commit_recent_art_with(before:RecentPolicy,after:RecentPolicy,
    mut read:impl FnMut()->Option<RecentPolicy>, write:impl FnOnce()->Option<RecentPolicy>)->Option<RecentPolicy> {
    if before==after || !before.valid(before.owner) || !after.valid(before.owner)
        || read()!=Some(before) {return None;}
    if write()!=Some(after) {return None;}
    (read()==Some(after)).then_some(after)
}

fn run_recent_work(ticket:RecentTicket,work:RecentWork,cancelled:&std::sync::atomic::AtomicBool)->Option<RecentPolicy> {
    use std::sync::atomic::Ordering::Acquire;
    if cancelled.load(Acquire) {return None;}
    let path=recent_art_path(ticket.scope.owner);
    let read=|| if cancelled.load(Acquire) {None} else {read_recent_art_at(&path,ticket.scope.owner).ok()};
    match work {
        RecentWork::Read=>read(),
        RecentWork::Save{before,after}=>commit_recent_art_with(before,after,read,||{
            if cancelled.load(Acquire) {return None;}
            // Existing private atomic field transaction: byte revision check,
            // original unknown sibling preservation and exact post-readback.
            // An already-issued atomic write is to the original owner only.
            super::system::display_ergonomics::persist_preference_fields(
                &path,&before,&after,RecentPolicy::initial(ticket.scope.owner)).ok()
        }),
    }
}

fn launch_recent_work(ctx:&Context,ticket:RecentTicket,work:RecentWork) {
    debug_assert!(RECENT_WORKER.with(|slot|slot.borrow().is_none()));
    let (send,result)=std::sync::mpsc::sync_channel(1);
    let cancelled=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token=cancelled.clone();let repaint=ctx.clone();
    let spawned=std::thread::Builder::new().name("saver-recent-pref".into()).spawn(move||{
        let receipt=run_recent_work(ticket,work,&token);
        let _=send.send(receipt);repaint.request_repaint();
    });
    if spawned.is_ok() {
        RECENT_WORKER.with(|slot|*slot.borrow_mut()=Some(RecentWorker{ticket,cancelled,result}));
    } else {
        RECENT_PREF.with(|cache|{cache.borrow_mut().finish(ticket,None,Instant::now());});
        ctx.request_repaint();
    }
}

fn drive_recent_art(ctx:&Context,scope:Option<RecentArtOwner>,allow_read:bool) {
    let now=Instant::now();
    let changed=RECENT_PREF.with(|cache|cache.borrow_mut().bind(scope));
    if changed {
        RECENT_WORKER.with(|slot|if let Some(worker)=slot.borrow().as_ref() {
            worker.cancelled.store(true,std::sync::atomic::Ordering::Release);
        });
    }
    let completed=RECENT_WORKER.with(|slot|{
        let mut slot=slot.borrow_mut();
        let worker=slot.as_ref()?;
        let receipt=match worker.result.try_recv() {
            Ok(receipt)=>receipt,
            Err(std::sync::mpsc::TryRecvError::Disconnected)=>None,
            Err(std::sync::mpsc::TryRecvError::Empty)=>return None,
        };
        let ticket=worker.ticket;*slot=None;Some((ticket,receipt))
    });
    if let Some((ticket,result))=completed {
        RECENT_PREF.with(|cache|{cache.borrow_mut().finish(ticket,result,now);});
    }
    if allow_read {
        let work=RECENT_PREF.with(|cache|cache.borrow_mut().begin_read(now));
        if let Some((ticket,work))=work {launch_recent_work(ctx,ticket,work);}
    }
    if allow_read && scope.is_some() {
        // Worker completion explicitly requests a repaint. A slow disk must
        // not create a 100ms idle spinner loop or a second simultaneous job.
        ctx.request_repaint_after(ART_POLL);
    }
}

pub(crate) fn request_recent_art(ctx:&Context,scope:RecentArtOwner,shown:RecentArtView)->bool {
    if !native_source_available() || ctx.viewport_id()!=ViewportId::ROOT || ctx.will_discard()
        || ctx.current_pass_index()!=0 {return false;}
    let work=RECENT_PREF.with(|cache|cache.borrow_mut().begin_edit(scope,shown,Instant::now()));
    let Some((ticket,work))=work else{return false;};
    launch_recent_work(ctx,ticket,work);ctx.request_repaint();true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind { Automatic, Preview }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: model::SteamId,
    login: u64,
    connection: u64,
    playing_revision: u64,
    wake_epoch: u64,
    visit: u64,
    apps: u64,
    local: u64,
    library: u64,
    on_ac: bool,
    // Automatic only: exact contiguous AC/Battery observation generation.
    // A loss/reacquisition or A -> B -> A change cannot keep the old idle.
    power_generation: u64,
    minutes: u16,
    recent_art: Option<bool>,
    recent_revision:u64,
    shot_mode:Option<ShotMode>,
    shot_revision:u64,
    kind: Kind,
}

impl Scope {
    // Continuity of the cover is not authority to reuse any media. These
    // fields only affect the per-frame source projection and its leases.
    fn same_cover(self, next: Self) -> bool {
        Self {
            apps: next.apps, local: next.local, library: next.library,
            recent_art: next.recent_art, recent_revision: next.recent_revision,
            shot_mode: next.shot_mode, shot_revision: next.shot_revision,
            ..self
        } == next
    }
}

#[derive(Clone, Default)]
struct Saver {
    scope: Option<Scope>,
    eligible_since: Option<Instant>,
    last_auto_sample: Option<(Instant, u64)>,
    started: Option<Instant>,
    // An actual, undiscarded fullscreen automatic paint, independent of
    // armed/loading/preview/start timers and input ownership.
    settled_draw_frame: Option<u64>,
    slides: Option<slideshow::Slideshow>,
    prefer_shots:bool,
    source_switch_at:Option<Instant>,
    shot_wait_since:Option<Instant>,
    preview_first_draw:Option<Instant>,
    preview_aperture_since: Option<Instant>,
    exhausted: bool,
    preview_armed: Option<Instant>,
    preview_ticket: Option<PreviewRequest>,
    wake: bool,
    fence: WakeFence,
}

#[derive(Clone, Copy, Debug, Default)]
struct WakeFence {
    active: bool,
    neutral_frame: Option<u64>,
    busy_frame: Option<u64>,
}

impl WakeFence {
    fn begin(&mut self) { self.active = true; self.neutral_frame = None; self.busy_frame = None; }
    // A release can be a click. A discarded egui pass is not another
    // neutral frame: keep the returned UI disabled for the entire frame.
    fn swallow(&mut self, frame: u64, busy: bool) -> bool {
        if !self.active { return false; }
        if busy {
            self.neutral_frame = None;
            self.busy_frame = Some(frame);
            return true;
        }
        // The wake pass already consumed edges; a re-layout pass of that
        // same frame may see no events, but that is not neutral evidence.
        if self.busy_frame == Some(frame) { return true; }
        match self.neutral_frame {
            None => { self.neutral_frame = Some(frame); true }
            Some(previous) if previous == frame => true,
            Some(_) => { self.active = false; self.neutral_frame = None; self.busy_frame = None; false }
        }
    }
}

impl Saver {
    fn pending_preview_back(&self, press: Press) -> bool {
        self.started.is_none() && self.preview_ticket.is_some() && press == Press::B
    }

    fn preview_budget_start(&self) -> Option<Instant> {
        [self.preview_first_draw, self.started, self.preview_aperture_since]
            .into_iter().flatten().min()
    }

    fn owns_visible_or_draining_input(&self) -> bool {
        self.started.is_some() || self.fence.active
    }

    fn consume_confirm_edge(&mut self, gesture: bool) -> bool {
        if !self.owns_visible_or_draining_input() {
            return false;
        }
        // ConfirmDown is a separate stream from Press::A. Its release can
        // enqueue an A in an overlay, even when the accompanying Press was
        // consumed. Producer cancellation alone does not wake a cover.
        if gesture {
            self.wake = true;
            self.fence.begin();
        }
        true
    }

    fn retire_replaced_root(&mut self, frame: u64, now: Instant, busy: bool) -> (bool, bool) {
        // Drop the old visit immediately, but keep its gesture quarantine
        // across the normal account/PIN reconciliation and same-frame passes.
        let new_fence = !self.fence.active && self.started.is_some() && busy;
        terminal_preview(self, PreviewStatus::Revoked);
        self.retire_cover(now);
        self.scope = None;
        if new_fence {
            self.fence.begin();
        }
        let swallow = self.fence.active && self.drain_wake(frame, now, busy);
        (swallow, new_fence)
    }

    fn scope_lost(&self, current: Option<Scope>) -> bool {
        !current.zip(self.scope).is_some_and(|(next, old)|
            old.same_cover(next) && (next.kind != Kind::Automatic || next.minutes != 0))
    }

    fn refresh_media_scope(&mut self, current: Scope, now: Instant) {
        let Some(old) = self.scope.replace(current) else { return; };
        debug_assert!(old.same_cover(current));
        let art_changed = (old.recent_art, old.recent_revision) !=
            (current.recent_art, current.recent_revision);
        let shots_changed = (old.shot_mode, old.shot_revision) !=
            (current.shot_mode, current.shot_revision);
        if art_changed {
            if let Some(art) = self.slides.as_mut() { art.retire_art(now); }
        }
        if shots_changed {
            retire_shot_media();
            self.shot_wait_since = None;
        }
        if art_changed || shots_changed {
            self.source_switch_at = None;
            self.prefer_shots = shots_enabled(current.shot_mode);
        }
        if old != current { self.exhausted = false; }
    }

    fn start_scope(&mut self, current: Option<Scope>, now: Instant) {
        retire_shot_media();
        *self = Self { scope: current, eligible_since: Some(now), ..Self::default() };
    }

    fn stable_for(&self, now: Instant) -> Duration {
        self.eligible_since.and_then(|since| now.checked_duration_since(since))
            .unwrap_or(Duration::ZERO)
    }

    fn automatic_interval_lost(&self, now: Instant, idle: u64, minutes: u16) -> bool {
        // The platform activity clock may reset before ROOT sees (or after
        // another layer consumes) a corresponding local input edge.
        self.last_auto_sample.is_some_and(|(at, previous_idle)| now < at || idle < previous_idle)
            || ((self.started.is_some() || self.slides.is_some())
                && !automatic_due(minutes, idle, self.stable_for(now)))
    }

    fn full_cover(rect:egui::Rect,clip:egui::Rect)->bool {
        // A partial intersection cannot replace ordinary ROOT or create
        // a new wake-input owner; the quiet sample needs the same cover.
        slideshow::paint_clip(rect,clip)==Some(rect)
    }

    fn retain_draw(
        &mut self,
        frame: u64,
        now: Instant,
        kind: Kind,
        full_cover: bool,
        discarded: bool,
    ) -> bool {
        // A pass that will be discarded can draw without ever presenting
        // a cover. Only a retained paint may acquire wake-input ownership.
        if discarded || !full_cover {
            return false;
        }
        self.started.get_or_insert(now);
        self.settled_draw_frame = (kind == Kind::Automatic).then_some(frame);
        true
    }

    fn can_sample_power_only(&self, frame:u64, now:Instant, idle:u64, kind:Kind, wake_epoch:u64,
        ordinary_clear:bool, live_root:bool) -> bool
    {
        ordinary_clear && live_root && !self.fence.active && self.started.is_some()
            && self.settled_draw_frame.is_some_and(|previous|previous.checked_add(1)==Some(frame))
            && kind==Kind::Automatic
            && self.scope.is_some_and(|scope|scope.kind==kind && scope.wake_epoch==wake_epoch
                && !self.automatic_interval_lost(now,idle,scope.minutes))
    }

    fn retire_cover(&mut self, now: Instant) {
        retire_shot_media();
        self.source_switch_at=None;
        self.shot_wait_since=None;
        self.preview_first_draw=None;
        self.preview_aperture_since = None;
        self.prefer_shots=false;
        self.started = None;
        self.settled_draw_frame = None;
        self.slides = None;
        self.eligible_since = Some(now);
        self.last_auto_sample = None;
        self.exhausted = false;
        self.preview_armed = None;
        self.preview_ticket = None;
        self.wake = false;
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn retire_cover_for_wake(&mut self, frame: u64, now: Instant, busy: bool) -> bool {
        self.retire_cover(now);
        self.fence.begin();
        self.drain_wake(frame, now, busy)
    }

    fn retire_cover_for_pending_back(&mut self, frame: u64, now: Instant) {
        self.retire_cover(now);
        self.fence.begin();
        // This admitted Back is busy even after the caller drains its raw
        // and mapped edges. A later layout pass is not neutral evidence.
        self.drain_wake(frame, now, true);
    }

    fn drain_wake(&mut self, frame: u64, now: Instant, busy: bool) -> bool {
        debug_assert!(self.fence.active);
        // Held/repeated wake and the neutral release interval are activity,
        // even if the platform input clock only saw the first down edge.
        self.eligible_since = Some(now);
        self.exhausted = false;
        self.wake = false;
        self.fence.swallow(frame, busy)
    }
}

fn state_id() -> Id { Id::new("w49-root-cached-screen-saver") }
fn preview_id() -> Id { Id::new("w49-root-cached-screen-saver-preview") }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn preview_return_id() -> Id { Id::new("w53-root-screen-saver-preview-return") }

// The final receipt and the one-shot focus return have different lifetimes.
// A discarded pass can retire the preview, but cannot consume its opener.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn take_preview_return(ctx: &Context, current: Option<PreviewVisit>, visible: bool) -> Option<Id> {
    let id = preview_return_id();
    let safe = visible && !ctx.will_discard();
    ctx.data_mut(|data| {
        let ticket = data.get_temp::<PreviewRequest>(id)?;
        let focus = ticket.return_focus(current, safe);
        if focus.is_some() || current != Some(ticket.origin) {
            data.remove::<PreviewRequest>(id);
        }
        focus
    })
}

/// Exact Settings opener; no game or screenshot data in the witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewVisit {
    owner: model::SteamId,
    login: u64,
    visit: u64,
    since: u64,
    wake_epoch: u64,
}
impl PreviewVisit {
    pub(crate) fn new(owner: model::SteamId, login: u64, visit: u64, since: u64) -> Self {
        Self { owner, login, visit, since, wake_epoch: saver_wake_epoch() }
    }
}

/// Bind the confirmed source selectors, not image paths or optimistic drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewSources {
    recent_owner: Option<RecentArtOwner>,
    recent: Option<bool>,
    recent_revision: u64,
    shot_owner: Option<ShotOwner>,
    shots: Option<ShotMode>,
    shot_revision: u64,
}
impl PreviewSources {
    fn observe(state: &client::State) -> (Self, bool) {
        let recent_owner = RecentArtOwner::current(state);
        let shot_owner = ShotOwner::current(state);
        let recent = recent_art_view(recent_owner);
        let shot = shot_view(shot_owner);
        (Self { recent_owner, recent: recent.confirmed, recent_revision: recent.revision,
            shot_owner, shots: shot.confirmed, shot_revision: shot.revision }, recent.saving || shot.saving)
    }
    fn current(state: &client::State) -> Option<Self> {
        let (sources, saving) = Self::observe(state);
        (!saving).then_some(sources)
    }

    // A presented preview may shrink, never acquire another source. A new
    // choice, generation, or owner needs its own explicit Preview gesture.
    fn still_authorized(self, live: Self) -> (bool, bool) {
        (self.recent_owner.is_some() && self.recent_owner == live.recent_owner
            && self.recent == Some(true) && self.recent == live.recent
            && self.recent_revision == live.recent_revision,
         self.shot_owner.is_some() && self.shot_owner == live.shot_owner
            && shots_enabled(self.shots) && self.shots == live.shots
            && self.shot_revision == live.shot_revision)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewRequest {
    frame: u64,
    origin: PreviewVisit,
    opener: Id,
    sources: Option<PreviewSources>,
}
impl PreviewRequest {
    fn valid_at(self, frame: u64, current: Option<PreviewVisit>) -> bool {
        current == Some(self.origin)
            && frame.checked_sub(self.frame).is_some_and(|age| (1..=2).contains(&age))
    }

    fn source_matches(self, current: Option<PreviewSources>) -> bool {
        self.sources.is_some() && self.sources == current
    }

    fn return_focus(self, current: Option<PreviewVisit>, safe: bool) -> Option<Id> {
        (safe && current == Some(self.origin)).then_some(self.opener)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewStatus { Queued, Loading, Started, NotAllowed, NoArt, SourceUnavailable, NoShots, ShotsUnavailable, Revoked, Finished, Cancelled }
impl PreviewStatus {
    fn pending(self) -> bool { matches!(self, Self::Queued | Self::Loading | Self::Started) }
}

#[derive(Clone, Copy)]
struct PreviewReceipt { request: PreviewRequest, status: PreviewStatus }
impl PreviewReceipt {
    fn accepts(self, ticket: PreviewRequest, status: PreviewStatus) -> bool {
        self.request == ticket && self.status.pending()
            && !matches!((self.status, status), (PreviewStatus::Started, PreviewStatus::Queued | PreviewStatus::Loading))
    }
}
thread_local! {
    // Settings row projection has no Context; this UI-thread receipt contains
    // only the exact originating visit and the bounded request outcome.
    static PREVIEW_RECEIPT: std::cell::Cell<Option<PreviewReceipt>> = const { std::cell::Cell::new(None) };
}
pub(crate) fn preview_status(origin: PreviewVisit) -> Option<PreviewStatus> {
    PREVIEW_RECEIPT.with(|slot| {
        let r = slot.get()?;
        if r.request.origin != origin { slot.set(None); return None; }
        Some(r.status)
    })
}
fn report_preview(ticket: PreviewRequest, status: PreviewStatus) {
    PREVIEW_RECEIPT.with(|slot| {
        if slot.get().is_some_and(|r| r.accepts(ticket, status)) {
            slot.set(Some(PreviewReceipt { request: ticket, status }));
        }
    });
}
fn preview_exit_status(kind: Kind, scope_lost: bool, timeout: bool, interaction: bool) -> PreviewStatus {
    if scope_lost { PreviewStatus::Revoked }
    else if kind == Kind::Preview && interaction { PreviewStatus::Cancelled }
    else if timeout { PreviewStatus::Finished }
    else { PreviewStatus::Finished }
}

fn terminal_preview(saver: &mut Saver, status: PreviewStatus) {
    if let Some(ticket) = saver.preview_ticket.take() { report_preview(ticket, status); }
}

pub(super) fn saver_wake_epoch() -> u64 {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_resume::recovery::global_wake_epoch() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { 0 }
}

pub(crate) fn native_source_available() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_session::is_drm_session() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

pub(crate) fn request_preview(ctx: &Context, origin: PreviewVisit, opener: Id, state: &client::State) {
    if ctx.viewport_id() != ViewportId::ROOT || ctx.will_discard() || ctx.current_pass_index()!=0 { return; }
    if preview_status(origin).is_some_and(PreviewStatus::pending) { return; }
    let ticket = PreviewRequest { frame: ctx.cumulative_frame_nr(), origin, opener,
        sources: PreviewSources::current(state) };
    let allowed = native_source_available() && origin.wake_epoch == saver_wake_epoch()
        && origin.owner != 0 && origin.login != 0 && ticket.sources.is_some();
    PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt {
        request: ticket, status: if allowed { PreviewStatus::Queued } else { PreviewStatus::NotAllowed },
    })));
    if allowed {
        ctx.data_mut(|d| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            d.remove::<PreviewRequest>(preview_return_id());
            d.insert_temp(preview_id(), ticket);
        });
    }
    ctx.request_repaint();
}

fn preview_visit(app: &crate::app::SteamApp, ctx: &Context) -> Option<PreviewVisit> {
    let bp = &app.bigpicture;
    let owner = crate::offline_ui::session_owner(&app.state)?;
    (ctx.viewport_id() == ViewportId::ROOT && super::settings::saver_customization_root(bp))
        .then(|| PreviewVisit::new(owner, app.state.launch_epoch, bp.page_focus_epoch, bp.page_since.to_bits()))
}

fn ordinary(press: Press) -> bool {
    matches!(press, Press::Move(_) | Press::A | Press::B | Press::X | Press::Y |
        Press::Lb | Press::Rb | Press::Lt | Press::Rt | Press::L3 | Press::R3 |
        Press::Scroll(_) | Press::Start | Press::Select)
}

/// Called at the existing ROOT delivery boundary, not by the device producer.
/// Hardware/safety presses are never consumed.
pub(super) fn consume_pad_wake(ctx: &Context, press: Press) -> bool {
    if ctx.viewport_id() != ViewportId::ROOT { return false; }
    let owned = ctx.data_mut(|d| {
        let Some(mut saver) = d.get_temp::<Saver>(state_id()) else { return false; };
        // Before first paint, only explicit Back belongs to an already
        // admitted manual preview. Automatic loading keeps its old behavior;
        // the held opener A is not a cancellation.
        let pending_back = saver.pending_preview_back(press);
        if !saver.owns_visible_or_draining_input() && !pending_back { return false; }
        saver.wake = true;
        // Keep an admitted pending-preview Back and later edges in this
        // ROOT drain together. A ConfirmDown release can activate a menu
        // before intercept_native gets a chance to retire the preview.
        if ordinary(press) { saver.fence.begin(); }
        d.insert_temp(state_id(), saver);
        ordinary(press)
    });
    // System/safety presses retain original delivery; nevertheless stop
    // the private media lease on their actual wake edge, outside egui data.
    if ctx.data(|d|d.get_temp::<Saver>(state_id()).is_some_and(|s|s.wake)){
        retire_shot_media();
    }
    if owned {ctx.request_repaint();}
    owned
}

pub(super) fn consume_pad_confirm_wake(ctx: &Context, gesture: bool) -> bool {
    if ctx.viewport_id() != ViewportId::ROOT {
        return false;
    }
    let owned = ctx.data_mut(|d| {
        let Some(mut saver) = d.get_temp::<Saver>(state_id()) else { return false; };
        if !saver.consume_confirm_edge(gesture) {
            return false;
        }
        d.insert_temp(state_id(), saver);
        true
    });
    if owned && gesture {
        retire_shot_media();
        ctx.request_repaint();
    }
    owned
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn automatic_power_policy(
    observed: Option<(super::system::power::IdlePowerSource, u64)>,
    minutes_for: impl FnOnce(bool) -> u16,
) -> Option<(bool, u64, u16)> {
    let (source, generation) = observed?;
    if generation == 0 { return None; }
    let on_ac = source == super::system::power::IdlePowerSource::Ac;
    Some((on_ac, generation, minutes_for(on_ac)))
}

fn automatic_due(minutes: u16, idle: u64, stable: Duration) -> bool {
    let needed = u64::from(minutes) * 60;
    minutes != 0 && idle >= needed && stable.as_secs() >= needed
}

// The cached AC/battery preference expires after 15s, while a configured
// idle interval can last minutes. Keep a quiet launcher sampling the real
// readback; the normal async worker still owns all preference IO.
fn automatic_recheck(minutes: u16, idle: u64, stable: Duration) -> Duration {
    let needed = u64::from(minutes) * 60;
    let left = needed.saturating_sub(idle.min(stable.as_secs()));
    if left == 0 { SAFETY_RECHECK } else { Duration::from_secs(left).min(SAFETY_RECHECK) }
}

fn saver_ui_edge(event: &Event) -> bool {
    matches!(
        event,
        Event::Key { .. } | Event::PointerMoved(_) | Event::PointerButton { .. }
            | Event::MouseWheel { .. } | Event::Touch { .. } | Event::Text(_) | Event::Paste(_)
            | Event::Copy | Event::Cut
            | Event::Ime(
                egui::ImeEvent::Preedit { .. } | egui::ImeEvent::Commit(_)
                    | egui::ImeEvent::DeleteSurrounding { .. }
            )
    )
}

fn inputs(ctx: &Context) -> (bool, bool) {
    ctx.input(|i| {
        // Earlier input layers can consume a mapped edge. Its raw counterpart
        // still matters to the saver, but cannot be delivered a second time.
        let event = i.events.iter().chain(&i.raw.events).any(saver_ui_edge);
        let held = !i.keys_down.is_empty() || i.pointer.any_down() || i.any_touches();
        (event, held)
    })
}

fn remove_saver_ui_edges(ctx: &Context) {
    // Other ROOT branches also consult raw input. Keep lifecycle events and
    // the actual held state, but remove this gesture from both event paths.
    ctx.input_mut(|i| {
        i.events.retain(|event| !saver_ui_edge(event));
        i.raw.events.retain(|event| !saver_ui_edge(event));
    });
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn clear_wake_edges(bp: &mut super::BigPicture, ui: &mut Ui, reset_pad: bool) {
    let ctx = ui.ctx().clone();
    if reset_pad {
        // Same producer generation barrier as the existing PIN input fence.
        super::input::pad_focus_changed(&ctx, false);
        super::input::pad_focus_changed(&ctx, super::handoff::focused(&ctx));
    }
    bp.queued.retain(|p| !ordinary(*p));
    let _ = bp.focus.take_press();
    bp.modal_keys.clear();
    bp.pointer_hint = None;
    bp.handoff_tap = None;
    bp.osk.cancel_confirm();
    ctx.stop_dragging();
    remove_saver_ui_edges(&ctx);
    ui.disable();
}

/// The security scope is reconciled even when normal saver painting is not
/// allowed. Only its previously painted cover/fence can absorb these edges.
pub(super) fn retire_replaced_root(app: &mut crate::app::SteamApp, ui: &mut Ui) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let ctx = ui.ctx().clone();
        if ctx.viewport_id() != ViewportId::ROOT {
            return;
        }
        ctx.data_mut(|d| d.remove::<PreviewRequest>(preview_return_id()));
        let Some(mut saver) = ctx.data(|d| d.get_temp::<Saver>(state_id())) else {
            return;
        };
        let (edge, held) = inputs(&ctx);
        let busy = edge || held || saver.wake || app.bigpicture.queued.iter().any(|p| ordinary(*p));
        let (swallow, reset_pad) =
            saver.retire_replaced_root(ctx.cumulative_frame_nr(), Instant::now(), busy);
        if swallow {
            clear_wake_edges(&mut app.bigpicture, ui, reset_pad);
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = (app, ui);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn scope(app: &crate::app::SteamApp, ctx: &Context, kind: Kind) -> Option<Scope> {
    use super::{Page, Playback, Tab, focus_arbitrator::ForegroundLayer};
    let bp = &app.bigpicture;
    let Some(owner) = crate::offline_ui::session_owner(&app.state) else {
        super::system::SystemStatus::retire_saver_power_origin(ctx);
        return None;
    };
    if !crate::odin_session::is_drm_session() || ctx.viewport_id() != ViewportId::ROOT
        || !super::handoff::focused(ctx) || super::qa_state::ui_enabled(ctx)
        || app.demo || app.exiting || !app.state.online() || app.state.launch_epoch == 0
        || app.state.connection_attempt.is_some()
        || app.state.playing.is_some() || app.state.launching.is_some()
        || app.resume.as_ref().is_none_or(|m| m.preparing() || m.has_pending())
        || app.ask_language.is_some() || app.friend_dialog.is_some() || app.activate.is_some()
        || app.launch_popup.is_some() || app.web_fallback.is_some() || app.overlay.ingame.is_some()
        || !bp.active || bp.in_game() || bp.deck_preview || bp.windowed
        || !bp.skin.active_skin().is_steam_game_mode() || !matches!(bp.playback, Playback::Idle)
        || bp.shortcut_snapshot_owner != Some(owner) || client::pads::active_game_app_id() != 0
        || bp.focus_arbitrator.active_layer() != ForegroundLayer::LauncherBase
        || bp.pin_session_scope != super::system::family_pin::PinSessionScope::new(Some(owner), app.state.launch_epoch)
        || bp.pin_controller.is_none() || bp.pin_modal_open() || bp.is_lock_screen_active() || bp.pin_input_boundary
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.launch_dialog
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open()
        || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some() || bp.shortcut_picker.is_some()
        || bp.magnifier_active || bp.guide_chord_sheet || bp.video_on || bp.embedded.is_some()
        || bp.store_shot_view.is_some() || bp.sys_status.battery_alert()
    {
        super::system::SystemStatus::retire_saver_power_origin(ctx);
        return None;
    }
    let wake_epoch = saver_wake_epoch();
    let (on_ac, power_generation, minutes) = match kind {
        Kind::Automatic => {
            if !matches!(bp.page(), Page::Tab(Tab::Home | Tab::Library)) {
                super::system::SystemStatus::retire_saver_power_origin(ctx);
                return None;
            }
            automatic_power_policy(super::system::SystemStatus::saver_power_origin(ctx, owner,
                app.state.launch_epoch, app.state.playing_revision, bp.page_focus_epoch, wake_epoch),
                |on_ac| super::system::display_ergonomics::saver_minutes(ctx, on_ac))?
        }
        Kind::Preview => {
            // Explicit preview retains its original gate and never spends
            // an automatic source ticket/idle window.
            super::system::SystemStatus::retire_saver_power_origin(ctx);
            if !super::settings::saver_customization_root(bp)
                || bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings) {
                return None;
            }
            let on_ac = bp.sys_status.on_ac_power()?;
            (on_ac, 0, super::system::display_ergonomics::saver_minutes(ctx, on_ac))
        }
    };
    // A game can start and end between launcher draws. The actor's actual
    // play revision prevents an old eligible_since from spanning that gap.
    // A full wake/reconnect cycle may finish before another ROOT draw.
    let recent=recent_art_view(RecentArtOwner::current(&app.state));
    let shots=shot_view(ShotOwner::current(&app.state));
    Some(Scope { owner, login: app.state.launch_epoch, connection: app.state.connection_attempt_floor,
        playing_revision: app.state.playing_revision, wake_epoch, visit: bp.page_focus_epoch,
        apps: app.apps_rev, local: app.local_rev, library: bp.library_cache_rev, on_ac, power_generation,
        minutes, recent_art:recent.confirmed, recent_revision:recent.revision,
        shot_mode:shots.confirmed,shot_revision:shots.revision,kind })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn visible_media_apps(app: &mut crate::app::SteamApp, scope: Scope)
    -> Option<std::collections::BTreeSet<model::AppId>>
{
    let mut actions = Vec::new();
    let visible = super::screens::with_library(app, &mut actions, |lib, cx| {
        if crate::offline_ui::session_owner(cx.state) != Some(scope.owner)
            || cx.state.launch_epoch != scope.login
            || lib.bp_shortcut_count_for(scope.owner).is_none()
            || !lib.running_shortcuts().is_empty()
        { return None; }
        // Reuse the owner's existing hidden + local-private exclusion. A
        // personal license does not in itself authorize displaying its art.
        Some(cx.state.apps.as_ref()?.values()
            .filter(|row| row.kind.eq_ignore_ascii_case("game")
                && lib.visible_to_plugins(row.app_id)
                && cx.state.has_current_catalog_license(row.app_id))
            .map(|row| row.app_id).collect())
    }).flatten();
    if !actions.is_empty() { return None; }
    visible
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sources(app: &crate::app::SteamApp, ctx: &Context, scope: Scope, rect: egui::Rect,
    visible: Option<&std::collections::BTreeSet<model::AppId>>)
    -> Result<Vec<slideshow::Candidate>, PreviewStatus>
{
    // Both explicit preview and automatic use this exact policy and source.
    // Disabled is the existing NoArt path, not a fallback to arbitrary games.
    match scope.recent_art {
        Some(true)=>{},
        Some(false)=>return Err(PreviewStatus::NoArt),
        None=>return Err(PreviewStatus::SourceUnavailable),
    }
    let visible = visible.ok_or(PreviewStatus::SourceUnavailable)?;
    let owned = app.state.apps.as_ref().ok_or(PreviewStatus::SourceUnavailable)?;
    if crate::offline_ui::session_owner(&app.state) != Some(scope.owner)
        || app.state.launch_epoch != scope.login { return Err(PreviewStatus::Revoked); }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().map(|time| time.as_secs());
    let account = app.state.player_games.get(&scope.owner).and_then(|result| result.as_ref().ok())
        .into_iter().flatten().map(|game| (game.app_id,game.last_played));
    let personal_local = crate::offline_ui::personal_games(&app.state,&app.local)
        .iter().map(|game| (game.app_id,game.last_played));
    let ids = slideshow::recent_game_ids(scope.recent_art==Some(true),account,personal_local,now,|id| {
        owned.get(&id).is_some_and(|game| game.app_id==id && game.kind.eq_ignore_ascii_case("game")
            && game.store_assets)
            && visible.contains(&id)
            && { let status = client::family::inspect(&app.state,id);
                status.is_owned_by_viewer() || matches!(status.ownership,client::family::Ownership::NoFamily) }
    });
    let pixels = rect.size() * ctx.pixels_per_point();
    let mut out = Vec::new();
    for id in ids {
        for uri in [model::art::hero(id), model::art::header(id)] {
            if let Some(c) = slideshow::candidate(id, &uri, pixels) { out.push(c); }
        }
    }
    if out.is_empty() { Err(PreviewStatus::NoArt) } else { Ok(out) }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
use super::screens::media::saver_shots as owned_shots;

#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[derive(Default)]
struct ShotRuntime{
    authorization:Option<owned_shots::ShotAuthorization>,
    source:owned_shots::SaverShotSource,
    slides:slideshow::ShotSlides,
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
thread_local!{static SHOT_RUNTIME:std::cell::RefCell<ShotRuntime>=std::cell::RefCell::new(ShotRuntime::default());}

fn retire_shot_media(){
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    SHOT_RUNTIME.with(|runtime|{
        let mut runtime=runtime.borrow_mut();
        runtime.source.revoke();runtime.authorization=None;
        runtime.slides=slideshow::ShotSlides::default();
    });
}

// Actual ROOT no-show/PIN short circuit: retire source lease, pixels and
// outstanding preference work without touching the rest of the launcher.
pub(crate) fn retire_shots(ctx:&Context){
    if ctx.viewport_id()!=ViewportId::ROOT{return;}
    retire_shot_media();
    drive_recent_art(ctx,None,false);
    shot_policy::drive(ctx,None,false);
    let now=Instant::now();
    // Hidden/exiting/logged-out ROOT cannot keep a prior eligible clock,
    // painted cover, slides or pending preview ticket, regardless of shot
    // mode. Preserve an active WakeFence (e.g. left by retire_replaced_root).
    let (active_ticket,queued)=ctx.data_mut(|d|{
        let queued=d.get_temp::<PreviewRequest>(preview_id());
        d.remove::<PreviewRequest>(preview_id());
        let active_ticket=if let Some(mut old)=d.get_temp::<Saver>(state_id()){
            let ticket=old.preview_ticket.take();
            if old.fence.active{
                if old.started.is_some()||old.slides.is_some()||old.scope.is_some()||ticket.is_some(){
                    old.retire_cover(now);
                    old.scope=None;
                    d.insert_temp(state_id(),old);
                }
            }else{
                d.remove::<Saver>(state_id());
            }
            ticket
        }else{
            None
        };
        (active_ticket,queued)
    });
    if let Some(ticket)=active_ticket{report_preview(ticket,PreviewStatus::Revoked);}
    if let Some(ticket)=queued{report_preview(ticket,PreviewStatus::Revoked);}
}

fn shots_enabled(mode:Option<ShotMode>)->bool{
    matches!(mode,Some(ShotMode::All|ShotMode::General))
}

// Bounded initial or revalidation wait without retaining stale pixels.
const SHOT_WAIT_LIMIT:Duration=Duration::from_secs(12);
fn shot_wait_expired(start:Instant,now:Instant)->bool{
    now.checked_duration_since(start).is_none_or(|age|age>=SHOT_WAIT_LIMIT)
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn shot_authorization(app:&mut crate::app::SteamApp,ctx:&Context,current:Scope,
    visible:Option<&std::collections::BTreeSet<model::AppId>>)
    ->Option<owned_shots::ShotAuthorization>{
    if !shots_enabled(current.shot_mode)||scope(app,ctx,current.kind)!=Some(current)
        ||app.exiting
        ||app.bigpicture.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings){
        return None;
    }
    // No separately verified parental app allowlist exists. Fail closed for
    // children/unknown family status rather than assuming that an owned game
    // or a cached library row can authorize showing private media.
    let family=app.state.family.as_ref()?.as_ref().ok()?;
    if !client::family::status_matches_viewer(current.owner,family)
        ||(family.family.is_some()&&family.role!=model::FamilyRole::Adult){return None;}
    let mode=match current.shot_mode?{
        ShotMode::All=>owned_shots::ShotMode::All,
        ShotMode::General=>owned_shots::ShotMode::General,
        ShotMode::None=>return None,
    };
    let visible = visible?;
    let mut actions=Vec::new();
    let choice=owned_shots::ConfirmedShotChoice{owner:current.owner,revision:current.shot_revision,mode};
    let shot_context=owned_shots::ShotContext{normal:true,qa:false,locked:false,wake:current.wake_epoch,visit:current.visit};
    if scope(app,ctx,current.kind)!=Some(current){return None;}
    // Use the existing extension's current cache; never enqueue a store
    // request or substitute a network source. All needs no Store cache.
    let result=if mode==owned_shots::ShotMode::General{
        super::screens::with_store(app,&mut actions,|store,cx|
            owned_shots::ShotAuthorization::current(cx.state,&cx.local.steam_root,Some(choice),shot_context,visible,Some(store))).flatten()
    }else{
        owned_shots::ShotAuthorization::current(&app.state,&app.local.steam_root,Some(choice),shot_context,visible,None)
    };
    if !actions.is_empty()||scope(app,ctx,current.kind)!=Some(current){None}else{result}
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShotPaint { Off, Pending, Empty, Unavailable, Ready, Drawn }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn can_wait_for_preview_art(shot: ShotPaint, art_still_probing: bool) -> bool {
    art_still_probing && matches!(shot, ShotPaint::Empty | ShotPaint::Unavailable)
}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn poll_owned_shots(app:&mut crate::app::SteamApp,ui:&Ui,current:Scope,rect:egui::Rect,now:Instant,
    paint:bool,visible:Option<&std::collections::BTreeSet<model::AppId>>)->ShotPaint{
    if !shots_enabled(current.shot_mode){retire_shot_media();return ShotPaint::Off;}
    let authorization=shot_authorization(app,ui.ctx(),current,visible);
    SHOT_RUNTIME.with(|runtime|{
        let mut runtime=runtime.borrow_mut();
        if runtime.authorization!=authorization{
            runtime.source.revoke();runtime.slides.reset();
            runtime.authorization=authorization.clone();
        }
        let ShotRuntime{source,slides,..}=&mut *runtime;
        if authorization.is_none() { source.revoke(); slides.reset(); return ShotPaint::Unavailable; }
        match source.poll(authorization, ui.ctx()) {
            owned_shots::ShotReadout::Ready(images) => match slides.update_and_paint(ui, rect, now, images, paint) {
                slideshow::ShotDraw::Drawn => ShotPaint::Drawn,
                slideshow::ShotDraw::Ready => ShotPaint::Ready,
                slideshow::ShotDraw::Unavailable => ShotPaint::Unavailable,
            },
            owned_shots::ShotReadout::Pending => { slides.clear_pixels(); ShotPaint::Pending }
            owned_shots::ShotReadout::Empty => { slides.reset(); ShotPaint::Empty }
            owned_shots::ShotReadout::Unavailable => { slides.reset(); ShotPaint::Unavailable }
        }
    })
}

/// Only the ordinary ROOT launcher can be covered. Every early return gives
/// the existing UI its normal draw path; a missing cached image never makes
/// a black screen.
pub(super) fn intercept(app: &mut crate::app::SteamApp, ui: &mut Ui) -> bool {
    if ui.ctx().viewport_id() == ViewportId::ROOT {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use super::{Page,Tab};
            let bp=&app.bigpicture;
            let relevant=matches!(bp.page(),Page::Tab(Tab::Home|Tab::Library))
                || super::settings::saver_customization_root(bp);
            let current=(native_source_available() && !app.demo && !app.exiting
                && bp.active && !bp.windowed && !bp.deck_preview
                && bp.skin.active_skin().is_steam_game_mode() && !super::qa_state::ui_enabled(ui.ctx()))
                .then(||RecentArtOwner::current(&app.state)).flatten();
            // Keep a fresh verified same-owner checkbox across a short
            // submenu/B return, but no new read when not a relevant live view.
            let allow_read=relevant && !bp.in_game() && super::handoff::focused(ui.ctx());
            drive_recent_art(ui.ctx(),current,allow_read);
            // The screenshot choice is a distinct, explicit, fail-closed
            // account preference; the artwork toggle cannot authorize it.
            let shot_owner=if current.is_some()&&!bp.is_lock_screen_active()
                &&!bp.pin_modal_open()&&super::handoff::focused(ui.ctx())
                {ShotOwner::current(&app.state)}else{None};
            shot_policy::drive(ui.ctx(),shot_owner,allow_read&&shot_owner.is_some());
        }
        let origin = preview_visit(app, ui.ctx());
        PREVIEW_RECEIPT.with(|slot| {
            if slot.get().is_some_and(|r| Some(r.request.origin) != origin) { slot.set(None); }
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let mut sampled_quiet = false;
        let painted = intercept_native(app, ui,&mut sampled_quiet);
        if !painted && sampled_quiet {
            // An art or authority loss after a power-only poll returns to
            // normal sampling before any next visible page can use it.
            if let Some(status)=app.bigpicture.system.finish_saver_power_snapshot(ui.ctx()) {
                app.bigpicture.sys_status=status;
            }
        }
        return painted;
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (app, ui); false }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn finish_preview_return(saver:&mut Saver,status:PreviewStatus,app:&mut crate::app::SteamApp,ctx:&Context,visible_root:bool) {
    let Some(ticket) = saver.preview_ticket else { return; };
    terminal_preview(saver, status);
    ctx.data_mut(|d| d.insert_temp(preview_return_id(), ticket));
    restore_preview_return(app, ctx, visible_root);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn restore_preview_return(app: &mut crate::app::SteamApp, ctx: &Context, visible_root: bool) {
    // Do not run the preview authority checks on ordinary frames. Recheck
    // the exact visit and foreground before a queued opener can move focus.
    if ctx.data(|d| d.get_temp::<PreviewRequest>(preview_return_id())).is_none() {
        return;
    }
    let current = preview_visit(app, ctx).filter(|_| scope(app, ctx, Kind::Preview).is_some());
    if let Some(row) = take_preview_return(ctx, current, visible_root) {
        let bp = &mut app.bigpicture;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.redirect_direction(row);
        bp.preferred = Some(row);
        // Ordinary Settings draw projects focus.current into its private last_focus.
        ctx.request_repaint();
    } else if current.is_some() && visible_root && ctx.will_discard() {
        ctx.request_repaint();
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn intercept_native(app: &mut crate::app::SteamApp, ui: &mut Ui, sampled_quiet:&mut bool) -> bool {
    let ctx = ui.ctx().clone();
    if ctx.viewport_id() != ViewportId::ROOT { return false; }
    restore_preview_return(app, &ctx, ui.is_enabled() && ui.is_visible());
    let now = Instant::now();
    let frame = ctx.cumulative_frame_nr();
    let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap_or_default();
    let wake_epoch = saver_wake_epoch();
    let origin = preview_visit(app, &ctx);
    let observed_sources = origin.map(|_| PreviewSources::observe(&app.state));
    let sources_witness = observed_sources.and_then(|(sources, saving)| (!saving).then_some(sources));
    let preview = ctx.data_mut(|d| {
        let ticket = d.get_temp::<PreviewRequest>(preview_id())?;
        if ticket.frame == frame && origin == Some(ticket.origin) { return None; }
        d.remove::<PreviewRequest>(preview_id());
        if ticket.valid_at(frame, origin) && ticket.source_matches(sources_witness) { Some(ticket) }
        else { report_preview(ticket, PreviewStatus::Revoked); None }
    });
    let preview_media = preview.or(saver.preview_ticket)
        .filter(|ticket| Some(ticket.origin) == origin)
        .and_then(|ticket| {
            let (live, _) = observed_sources?;
            let (art, shots) = ticket.sources?.still_authorized(live);
            (ticket.source_matches(sources_witness) || art || shots).then_some((art, shots))
        });
    let (edge, held) = inputs(&ctx);
    let idle = app.screensaver_idle_secs(now);
    let was_active = saver.started.is_some();
    let kind = if preview.is_some() || saver.preview_ticket.is_some() || saver.preview_armed.is_some() || (saver.scope.is_some_and(|s| s.kind == Kind::Preview) && (saver.started.is_some() || saver.slides.is_some())) {
        Kind::Preview
    } else { Kind::Automatic };

    // Preserve original launcher PIN wake bookkeeping before we can skip
    // normal drawing. The existing monitor cache owns power observations.
    let needs_sample = was_active || saver.slides.is_some() || preview.is_some();
    if needs_sample { app.bigpicture.poll_resume_pin_lock(); }
    let queued = app.bigpicture.queued.iter().any(|p| ordinary(*p));
    let interaction = edge || held || queued || saver.wake;
    if needs_sample {
        let hud_time=ctx.input(|i|i.time);
        let visible_hud=app.bigpicture.level_hud.alive(app.bigpicture.level_hud.presentation_time(hud_time));
        let quiet = saver.can_sample_power_only(frame,now,idle,kind,wake_epoch,
            !interaction && preview.is_none() && !visible_hud,
            ui.is_enabled() && !ctx.will_discard() && Saver::full_cover(ui.max_rect(),ui.clip_rect()))
            && saver.scope == scope(app,&ctx,kind);
        app.bigpicture.sys_status = if quiet {
            *sampled_quiet=true;
            app.bigpicture.system.snapshot_saver_power(&ctx).into_status()
        } else {
            app.bigpicture.system.snapshot(false,Some(&ctx))
        };
    }
    // Recheck all authority, including the newly projected power state,
    // before painting. Suppressing link polls never changes cover policy.
    let current = if ui.is_enabled() {
        scope(app, &ctx, kind).filter(|s| s.wake_epoch == wake_epoch
            && (s.kind != Kind::Preview || preview_media.is_some()))
    } else {
        super::system::SystemStatus::retire_saver_power_origin(&ctx);
        None
    };
    let timeout = kind == Kind::Preview && saver.preview_budget_start()
        .is_some_and(|t| now.checked_duration_since(t).is_none_or(|elapsed| elapsed >= PREVIEW_LIMIT));
    let scope_lost = saver.scope_lost(current);
    let automatic_reset = !scope_lost && current.is_some_and(|s| s.kind == Kind::Automatic
        && saver.automatic_interval_lost(now, idle, s.minutes));

    // A valid pending Back must beat the timeout branch. A Back already
    // consumed at the pad boundary also needs its neutral release fence.
    let explicit_back = app.bigpicture.queued.iter().any(|p| *p == Press::B)
        || ctx.input(|i| i.events.iter().any(|e| matches!(e,
            Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. })))
        || (saver.wake && !was_active && saver.preview_ticket.is_some());
    if kind == Kind::Preview && !was_active && explicit_back
        && (preview.is_some() || saver.preview_ticket.is_some())
        && (current.is_some() || saver.wake)
    {
        let status = if current.is_some() && (preview.is_some() || !scope_lost) {
            PreviewStatus::Cancelled
        } else { PreviewStatus::Revoked };
        if saver.preview_ticket.is_none() { saver.preview_ticket = preview; }
        finish_preview_return(&mut saver, status, app, &ctx, ui.is_enabled() && ui.is_visible());
        saver.retire_cover_for_pending_back(frame, now);
        clear_wake_edges(&mut app.bigpicture, ui, true);
        ctx.request_repaint_after(Duration::from_millis(50));
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    let mut wake_swallow = None;
    if automatic_reset || timeout || (was_active && (scope_lost || interaction)) {
        // Pending art has the same idle authority as a painted cover, but
        // only a cover that actually drew may consume a wake gesture.
        let status = preview_exit_status(kind, scope_lost, timeout, interaction);
        finish_preview_return(&mut saver, status, app, &ctx, ui.is_enabled() && ui.is_visible());
        if was_active && interaction {
            // Preserve pre-retire wake busy state (`interaction`); `retire_cover`
            // clears `saver.wake` when exiting a painted cover.
            wake_swallow = Some(saver.retire_cover_for_wake(frame, now, interaction));
            clear_wake_edges(&mut app.bigpicture, ui, true);
        } else {
            saver.retire_cover(now);
        }
    }
    if saver.fence.active || wake_swallow.is_some() {
        retire_shot_media();
        if let Some(ticket) = preview { report_preview(ticket, PreviewStatus::NotAllowed); }
        let swallow = wake_swallow.unwrap_or_else(|| saver.drain_wake(frame, now, interaction));
        if swallow {
            clear_wake_edges(&mut app.bigpicture, ui, false);
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if scope_lost {
        finish_preview_return(&mut saver, PreviewStatus::Revoked, app, &ctx, ui.is_enabled() && ui.is_visible());
        saver.start_scope(current, now);
    }
    let Some(current) = current else {
        if let Some(ticket) = preview { report_preview(ticket, PreviewStatus::NotAllowed); }
        ctx.data_mut(|d| d.insert_temp(state_id(), Saver::default()));
        return false;
    };
    saver.refresh_media_scope(current, now);
    let allow_art = current.recent_art == Some(true)
        && (kind == Kind::Automatic || preview_media.is_some_and(|(art, _)| art));
    let allow_shots = shots_enabled(current.shot_mode)
        && (kind == Kind::Automatic || preview_media.is_some_and(|(_, shots)| shots));
    if current.kind == Kind::Automatic {
        saver.last_auto_sample = Some((now, idle));
    }
    // Other pending, unpainted gestures may cancel and proceed normally.
    if current.kind == Kind::Preview && saver.started.is_none()
        && saver.slides.is_some() && interaction {
        terminal_preview(&mut saver, PreviewStatus::Cancelled);
        saver.retire_cover(now);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if interaction && saver.started.is_none() {
        retire_shot_media();
        saver.eligible_since = Some(now);
        saver.exhausted = false;
        if preview.is_none() && saver.preview_armed.is_none() { saver.slides = None; }
    }
    if let Some(ticket) = preview {
        retire_shot_media();
        saver.source_switch_at=None;saver.prefer_shots=allow_shots;
        saver.shot_wait_since=None;saver.preview_first_draw=None;
        saver.preview_aperture_since = None;
        saver.preview_ticket = Some(ticket);
        saver.exhausted = false;
        saver.slides = None;
        saver.preview_armed = Some(now);
    }
    if saver.preview_armed.is_some_and(|t| {
        now.checked_duration_since(t).is_none_or(|elapsed| elapsed > Duration::from_secs(2))
    }) {
        saver.preview_armed = None;
        finish_preview_return(&mut saver, PreviewStatus::NotAllowed, app, &ctx, ui.is_enabled() && ui.is_visible());
    }
    let stable = saver.stable_for(now);
    let ready = match current.kind {
        Kind::Automatic => automatic_due(current.minutes, idle, stable) && !interaction,
        Kind::Preview => (saver.preview_armed.is_some() || saver.slides.is_some()) && !interaction,
    };
    // A visible but quiet ROOT must not let its confirmed preference expire
    // before the long idle deadline. Zero/unknown still stays off.
    if current.kind == Kind::Automatic {
        ctx.request_repaint_after(automatic_recheck(current.minutes, idle, stable));
    }
    if !ready && (current.kind == Kind::Automatic
        || (saver.started.is_none() && saver.slides.is_none())) {
        retire_shot_media();
        if saver.preview_armed.is_some() { ctx.request_repaint_after(Duration::from_millis(50)); }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if saver.exhausted {
        retire_shot_media();
        saver.preview_armed = None;
        finish_preview_return(&mut saver,if allow_shots{PreviewStatus::NoShots}else{PreviewStatus::NoArt}, app, &ctx, ui.is_enabled() && ui.is_visible());
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    // Re-evaluate hidden/ownership and availability immediately before any
    // paint; pending art and scope changes never grant input ownership.
    let rect = ui.max_rect();
    let full_cover = ui.is_visible() && Saver::full_cover(rect, ui.clip_rect());
    let discarded = ctx.will_discard();
    let can_cover = full_cover && !discarded;
    if current.kind == Kind::Preview && slideshow::paint_clip(rect, ui.clip_rect()).is_none() {
        finish_preview_return(&mut saver, PreviewStatus::NotAllowed, app, &ctx, ui.is_enabled() && ui.is_visible());
        saver.retire_cover(now);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    // Both tracks use the same exact per-frame library visibility view.
    let visible = (allow_art || allow_shots).then(|| visible_media_apps(app, current)).flatten();
    let next = if current.recent_art == Some(true) && !allow_art {
        Err(PreviewStatus::NoArt)
    } else {
        sources(app,&ctx,current,rect,visible.as_ref())
    };
    let next=if allow_shots{
        // A disabled/missing art source is not a no-screenshots verdict.
        match next{
            Err(PreviewStatus::NoArt|PreviewStatus::SourceUnavailable)=>Ok(Vec::new()),
            other=>other,
        }
    }else{next};
    let invalid = if let Err(reason) = &next { Some(*reason) }
        else if scope(app, &ctx, kind) != Some(current)
            || (current.kind == Kind::Preview && (preview_visit(app, &ctx) != origin
                || observed_sources != Some(PreviewSources::observe(&app.state)))) {
            Some(PreviewStatus::Revoked)
        } else { None };
    if let Some(reason) = invalid {
        finish_preview_return(&mut saver, reason, app, &ctx, ui.is_enabled() && ui.is_visible());
        retire_shot_media();
        saver.started = None;
        saver.slides = None;
        saver.exhausted = true;
        saver.preview_armed = None;
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if let Ok(candidates) = next {
        if let Some(art) = saver.slides.as_mut() {
            // A cached older size can be lent only to this still-authorized
            // ROOT with fresh passive output evidence; it grants no lease.
            let output_proven = !art.needs_variant_output_proof(&candidates)
                || crate::odin_sway::feedback::live_display_feedback(wake_epoch)
                    .output_flip.is_some();
            art.reconcile_sources(candidates, now, output_proven);
        } else if ready {
            saver.preview_armed = None;
            saver.slides = Some(slideshow::Slideshow::new(candidates, now));
            if let Some(ticket) = saver.preview_ticket { report_preview(ticket, PreviewStatus::Loading); }
        }
    }
    let reduced = super::is_reduced_motion_ctx(&ctx);
    // Keep artwork's original cached-source behavior. If both sources
    // really have content, alternate source groups on the existing hold;
    // if art is absent, screenshots can own the first real painted frame.
    if allow_shots&&saver.source_switch_at.is_some_and(|at|now>=at){
        saver.prefer_shots=!saver.prefer_shots;saver.source_switch_at=Some(now+slideshow::HOLD);
    }
    let art_ready=saver.slides.as_mut().is_some_and(|slides|{
        slides.tick(&ctx, now, reduced, current.kind == Kind::Automatic);
        slides.has_art()
    });
    let paint_shots = (saver.prefer_shots || !art_ready) && can_cover;
    let shot = if allow_shots {
        poll_owned_shots(app, ui, current, rect, now, paint_shots, visible.as_ref())
    } else {
        retire_shot_media();
        ShotPaint::Off
    };
    let drawn = can_cover && (shot == ShotPaint::Drawn
        || saver.slides.as_ref().is_some_and(|slides| slides.paint(ui, rect, now, reduced)));
    let owns_root = drawn && saver.retain_draw(frame, now, current.kind, full_cover, discarded);
    if drawn&&allow_shots&&saver.source_switch_at.is_none(){
        saver.source_switch_at=Some(now+slideshow::HOLD);
    }
    if let Some(at)=saver.source_switch_at{ctx.request_repaint_after(at.saturating_duration_since(now));}
    if owns_root {
        if current.kind == Kind::Preview {
            saver.preview_first_draw.get_or_insert(now);
        }
        saver.shot_wait_since = None;
        if let Some(ticket) = saver.preview_ticket { report_preview(ticket, PreviewStatus::Started); }
        // A caller skipping normal drawing must not postpone security/power
        // observation until the next slideshow transition.
        ctx.request_repaint_after(SAFETY_RECHECK);
    } else if !discarded {
        // Let ordinary ROOT draw. A retained partial pass has no cover.
        // Do not make an old preview's maximum lifetime start over on resize.
        if !can_cover && current.kind == Kind::Preview
            && (art_ready || shot == ShotPaint::Ready) {
            saver.preview_aperture_since.get_or_insert(now);
            ctx.request_repaint_after(SAFETY_RECHECK);
        }
        saver.started = None;
        saver.settled_draw_frame = None;
        if saver.slides.as_ref().is_some_and(|s| s.exhausted_without_art())
            &&matches!(shot,ShotPaint::Off|ShotPaint::Empty|ShotPaint::Unavailable) {
            saver.exhausted = true;
            saver.slides = None;
            retire_shot_media();
            finish_preview_return(&mut saver,match shot{
                ShotPaint::Unavailable=>PreviewStatus::ShotsUnavailable,
                ShotPaint::Empty=>PreviewStatus::NoShots,
                _=>PreviewStatus::NoArt,
            },app,&ctx,ui.is_enabled() && ui.is_visible());
        } else if matches!(shot,ShotPaint::Pending|ShotPaint::Ready) {
            // A revalidation gap restores the ordinary UI, never old pixels.
            // The exact active request may still finish if no scope/input edge
            // was observed. "Started" is not fabricated before actual paint.
            let waiting=*saver.shot_wait_since.get_or_insert(now);
            if shot_wait_expired(waiting,now){
                finish_preview_return(&mut saver,PreviewStatus::ShotsUnavailable,app,&ctx, ui.is_enabled() && ui.is_visible());
                saver.retire_cover(now);saver.exhausted=true;
            }else{
                if let Some(ticket)=saver.preview_ticket{report_preview(ticket,PreviewStatus::Loading);}
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else if current.kind == Kind::Preview && can_wait_for_preview_art(shot,
            allow_art && saver.slides.as_ref().is_some_and(|s| !s.has_art() && !s.exhausted_without_art()))
        {
            // The screenshot pixels are already retired. Keep only the
            // still-authorized art probe and its existing bounded budget.
            saver.shot_wait_since = None;
            ctx.request_repaint_after(SAFETY_RECHECK);
        } else if can_cover && current.kind == Kind::Preview && (was_active
            || saver.slides.as_ref().is_some_and(|slides| slides.has_art())) {
            saver.slides = None;
            retire_shot_media();
            finish_preview_return(&mut saver, PreviewStatus::Revoked,app,&ctx, ui.is_enabled() && ui.is_visible());
        }
    }
    if current.kind == Kind::Preview {
        if let Some(start) = saver.preview_budget_start() {
            ctx.request_repaint_after(PREVIEW_LIMIT.saturating_sub(now.saturating_duration_since(start)));
        }
    }
    ctx.data_mut(|d| d.insert_temp(state_id(), saver));
    owns_root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m54o_recent_art_late_variant_after_policy_or_owner_change_does_not_paint() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use egui::{Color32, ColorImage, Pos2, RawInput, Rect, TextureId, TextureOptions, vec2};
        use std::{collections::HashMap, sync::{Arc, Mutex}};

        #[derive(Default)]
        struct Cache {
            responses: Mutex<HashMap<String, TexturePoll>>,
            probes: Mutex<Vec<String>>,
        }
        impl TextureLoader for Cache {
            fn id(&self) -> &str { "m54o-offline-saver-cache" }
            fn load(&self, _: &Context, uri: &str, _: TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.probes.lock().unwrap().push(uri.to_owned());
                self.responses.lock().unwrap().get(uri).copied()
                    .ok_or_else(|| LoadError::Loading("fixture cache miss".into()))
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = Context::default();
        let cache = Arc::new(Cache::default());
        ctx.add_texture_loader(cache.clone());
        let now = Instant::now();
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0));
        let scope = Scope {
            owner: 42, login: 1, connection: 1, playing_revision: 1, wake_epoch: 1,
            visit: 1, apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1,
            minutes: 1, recent_art: Some(true), recent_revision: 1,
            shot_mode: Some(ShotMode::None), shot_revision: 1, kind: Kind::Automatic,
        };
        let off = Scope { recent_art: Some(false), recent_revision: 2, ..scope };
        let reenabled = Scope { recent_revision: 3, ..scope };
        let owner_b = Scope { owner: 43, ..reenabled };
        let a = slideshow::candidate(1, "https://fixture.invalid/a.png", vec2(384., 384.)).unwrap();
        let a_big = slideshow::candidate(1, "https://fixture.invalid/a.png", vec2(768., 768.)).unwrap();
        let b = slideshow::candidate(2, "https://fixture.invalid/b.png", vec2(384., 384.)).unwrap();
        let pending = |c: &slideshow::Candidate| {
            cache.responses.lock().unwrap().insert(c.uri.clone(), TexturePoll::Pending { size: None });
        };
        let ready = |c: &slideshow::Candidate, color| {
            let h = ctx.load_texture(&c.uri, ColorImage::filled([2, 2], color), TextureOptions::LINEAR);
            cache.responses.lock().unwrap().insert(c.uri.clone(),
                TexturePoll::Ready { texture: SizedTexture::from_handle(&h) });
            h
        };
        let red = ready(&a, Color32::RED);
        pending(&a_big);
        pending(&b);

        let mut saver = Saver::default();
        saver.start_scope(Some(scope), now);
        let mut textures = crate::test_textures::FrameTextures::default();
        // Replay the production scope, slideshow and retained-frame boundaries.
        // The candidates and cache are the only synthetic inputs.
        let mut pass = |ms, current: Scope, next: &[slideshow::Candidate], wake,
                        expected: Option<(TextureId, Color32)>, probes, scope_lost, retired| {
            let at = now + Duration::from_millis(ms);
            let mut lost = false;
            let mut art_retired = false;
            let mut output = ctx.run_ui(RawInput {
                screen_rect: Some(bounds), time: Some(ms as f64 / 1000.0), ..Default::default()
            }, |ui| {
                let frame = ctx.cumulative_frame_nr();
                if wake {
                    saver.retire_cover_for_wake(frame, at, true);
                    return;
                }
                if saver.fence.active && saver.drain_wake(frame, at, false) { return; }
                lost = saver.scope_lost(Some(current));
                if lost { saver.start_scope(Some(current), at); }
                saver.refresh_media_scope(current, at);
                if current.recent_art != Some(true) {
                    art_retired = saver.slides.as_ref().is_none_or(|slides| !slides.has_art());
                    saver.started = None;
                    saver.settled_draw_frame = None;
                    return;
                }
                let slides = saver.slides.get_or_insert_with(|| slideshow::Slideshow::new(next.to_vec(), at));
                slides.reconcile_sources(next.to_vec(), at, true);
                slides.tick(&ctx, at, false, true);
                if slides.paint(ui, bounds, at, false) {
                    saver.retain_draw(frame, at, current.kind, true, false);
                } else {
                    saver.started = None;
                    saver.settled_draw_frame = None;
                }
            });
            textures.with_frame(&mut output, |resident, output| {
                let meshes: Vec<_> = ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                    .into_iter().filter_map(|item| match item.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty() => Some(mesh.texture_id),
                        _ => None,
                    }).collect();
                assert_eq!(meshes, expected.iter().map(|(id, _)| *id).collect::<Vec<_>>());
                assert_eq!(saver.started.is_some(), expected.is_some());
                assert_eq!(lost, scope_lost, "an owner change ends the previous cover");
                assert_eq!(art_retired, retired, "the disabled preference retires art before any paint");
                assert_eq!(cache.probes.lock().unwrap().len(), probes);
                if let Some((id, color)) = expected {
                    assert_eq!(resident.image(id).unwrap().pixels, vec![color; 4]);
                }
            });
        };
        pass(0, scope, std::slice::from_ref(&a), false, Some((red.id(), Color32::RED)), 1, false, false);
        pass(10, scope, std::slice::from_ref(&a_big), false, Some((red.id(), Color32::RED)), 2, false, false);
        pass(20, scope, std::slice::from_ref(&a_big), false, Some((red.id(), Color32::RED)), 2, false, false);
        pass(30, off, &[], false, None, 2, false, true);
        let yellow = ready(&a_big, Color32::YELLOW);
        pass(450, off, &[], false, None, 2, false, true);
        pass(451, reenabled, std::slice::from_ref(&a_big), false, Some((yellow.id(), Color32::YELLOW)), 3, false, false);
        pass(452, owner_b, std::slice::from_ref(&b), false, None, 4, true, false);
        pass(453, owner_b, std::slice::from_ref(&b), false, None, 4, false, false);
        let blue = ready(&b, Color32::BLUE);
        pass(900, owner_b, std::slice::from_ref(&b), false, Some((blue.id(), Color32::BLUE)), 5, false, false);
        pass(901, owner_b, std::slice::from_ref(&b), true, None, 5, false, false);
        pass(902, owner_b, std::slice::from_ref(&b), false, None, 5, false, false);
    }

    #[test]
    fn w52_saver_shot_only_wait_is_bounded_and_never_equates_pending_to_no_art(){
        let start=Instant::now();
        assert!(shots_enabled(Some(ShotMode::All)));
        assert!(shots_enabled(Some(ShotMode::General)));
        assert!(!shots_enabled(None)&&!shots_enabled(Some(ShotMode::None)));
        assert!(!shot_wait_expired(start,start+SHOT_WAIT_LIMIT-Duration::from_millis(1)));
        assert!(shot_wait_expired(start,start+SHOT_WAIT_LIMIT));
        assert!(shot_wait_expired(start+Duration::from_secs(1),start));
        assert_ne!(PreviewStatus::Loading,PreviewStatus::NoArt);
        assert_ne!(PreviewStatus::ShotsUnavailable,PreviewStatus::NoShots);
    }

    #[test]
    fn w52_saver_recent_pref_keeps_old_value_on_failure_and_rejects_cross_owner_receipts() {
        let now=Instant::now();
        let a=RecentArtOwner::synthetic(11,1);
        let b=RecentArtOwner::synthetic(12,1);
        let mut c=RecentCache::default();
        assert!(c.bind(Some(a)));
        let (read,_)=c.begin_read(now).unwrap();
        assert!(c.begin_read(now).is_none()); // bounded worker
        let initial=RecentPolicy::initial(11);
        assert!(c.finish(read,Some(initial),now));
        let shown=c.view(Some(a),now);
        assert_eq!(shown.confirmed,Some(true));
        let (save,_)=c.begin_edit(a,shown,now).unwrap();
        let pending=c.view(Some(a),now);
        assert_eq!(pending.enabled,Some(true));assert!(pending.saving);
        assert_eq!(pending.confirmed,None); // old cover is retired immediately
        assert!(c.begin_edit(a,shown,now).is_none());
        // Same owner but wrong returned checkbox value is not a save receipt.
        assert!(c.finish(save,Some(initial),now));
        let failed=c.view(Some(a),now);
        assert!(failed.failed);assert_eq!(failed.enabled,Some(true));assert_eq!(failed.confirmed,None);
        let (retry,_)=c.begin_edit(a,failed,now).unwrap();
        let disabled=RecentPolicy{enabled:false,..initial};
        assert!(c.finish(retry,Some(disabled),now));
        let off=c.view(Some(a),now);
        assert_eq!(off.confirmed,Some(false));assert!(!off.failed);
        assert!(c.begin_edit(a,shown,now).is_none()); // stale original row
        let (reopen,_)=c.begin_edit(a,off,now).unwrap();
        assert!(c.bind(Some(b)));
        assert!(c.begin_read(now).is_none()); // old worker still occupied
        assert!(c.bind(Some(a))); // even an A->B->A excursion retires old ticket
        assert!(c.finish(reopen,Some(initial),now));
        assert_eq!(c.view(Some(a),now).confirmed,None);
        assert_eq!(c.view(Some(b),now).enabled,None);
        let (read,_)=c.begin_read(now).unwrap();
        assert!(c.finish(read,Some(disabled),now));
        assert_eq!(c.view(Some(a),now+ART_MAX_AGE).confirmed,None);
    }

    #[test]
    fn w52_saver_recent_atomic_transaction_requires_exact_injected_readback() {
        let before=RecentPolicy::initial(11);
        let after=RecentPolicy{enabled:false,..before};
        let disk=std::cell::Cell::new(Some(before));
        assert_eq!(commit_recent_art_with(before,after,||disk.get(),||None),None);
        assert_eq!(disk.get(),Some(before)); // rejected write preserves old record
        assert_eq!(commit_recent_art_with(before,after,||Some(RecentPolicy::initial(12)),
            ||panic!("wrong-owner record must never write")),None);
        assert_eq!(commit_recent_art_with(before,after,||disk.get(),||Some(after)),None); // no readback
        assert_eq!(disk.get(),Some(before));
        assert_eq!(commit_recent_art_with(before,after,||disk.get(),||{disk.set(Some(after));Some(after)}),Some(after));
        assert_eq!(disk.get(),Some(after));
        assert_eq!(commit_recent_art_with(before,after,||disk.get(),
            ||panic!("stale before must not write")),None);
    }

    #[test]
    fn w49_saver_requires_current_stable_idle_and_enabled_policy() {
        assert!(!automatic_due(0, 999, Duration::from_secs(999)));
        assert!(!automatic_due(1, 60, Duration::from_secs(59)));
        assert!(!automatic_due(1, 59, Duration::from_secs(60)));
        assert!(automatic_due(1, 60, Duration::from_secs(60)));
    }
    #[test]
    fn w49_saver_scope_changes_revoke_previous_session_and_policy() {
        let a = Scope { owner: 42, login: 1, connection: 1, playing_revision: 10, wake_epoch: 1, visit: 1,
            apps: 1, local: 1, library: 1,
            on_ac: true, power_generation: 1, minutes: 5, recent_art:Some(true),recent_revision:1,shot_mode:Some(ShotMode::None),shot_revision:1,kind: Kind::Automatic };
        assert_ne!(a, Scope { owner: 43, ..a });
        assert_ne!(a, Scope { login: 2, ..a });
        // GameStarted followed by GameStopped even if no in-game UI drew.
        assert_ne!(a, Scope { playing_revision: 12, ..a });
        assert_ne!(a, Scope { visit: 2, ..a });
        assert_ne!(a, Scope { apps: 2, ..a });
        assert_ne!(a, Scope { library: 2, ..a });
        assert_ne!(a, Scope { on_ac: false, ..a });
        assert_ne!(a, Scope { power_generation: 2, ..a });
        assert_ne!(a, Scope { minutes: 0, ..a });
        assert_ne!(a, Scope { recent_art:Some(false), ..a });
        assert_ne!(a, Scope { recent_art:None, ..a });
        assert_ne!(a, Scope { recent_revision:2, ..a });
        assert_ne!(a, Scope { shot_mode:Some(ShotMode::All),..a });
        assert_ne!(a, Scope { shot_revision:2,..a });
        assert_ne!(a, Scope { shot_mode:None,..a });
        assert_ne!(a, Scope { kind: Kind::Preview, ..a });
    }

    #[test]
    fn w52_saver_media_changes_preserve_only_the_unchanged_cover_authority() {
        let now = Instant::now();
        let scope = Scope { owner: 42, login: 1, connection: 2, playing_revision: 10,
            wake_epoch: 3, visit: 4, apps: 1, local: 1, library: 1, on_ac: true,
            power_generation: 5, minutes: 1, recent_art: Some(true), recent_revision: 6,
            shot_mode: Some(ShotMode::All), shot_revision: 7, kind: Kind::Automatic };
        let start = now + Duration::from_secs(60);
        let mut saver = Saver { scope: Some(scope), eligible_since: Some(now), started: Some(start),
            slides: Some(slideshow::Slideshow::new(Vec::new(), start)), ..Saver::default() };
        let narrowed = Scope { shot_mode: None, shot_revision: 8, library: 2, ..scope };
        assert!(!saver.scope_lost(Some(narrowed)));
        saver.refresh_media_scope(narrowed, start);
        assert_eq!(saver.scope, Some(narrowed));
        assert_eq!(saver.started, Some(start));
        assert_eq!(saver.stable_for(start), Duration::from_secs(60));
        assert!(saver.slides.is_some(), "shot revoke must not restart the artwork track");
        for lost in [Scope { connection: 3, ..narrowed }, Scope { owner: 43, ..narrowed },
            Scope { wake_epoch: 4, ..narrowed }, Scope { power_generation: 6, ..narrowed },
            Scope { minutes: 0, ..narrowed }] {
            assert!(saver.scope_lost(Some(lost)));
        }
        assert!(saver.scope_lost(None));
    }

    #[test]
    fn w52_saver_preview_only_retains_the_unchanged_source_without_a_new_gesture() {
        let both = PreviewSources {
            recent_owner: Some(RecentArtOwner::synthetic(42, 1)), recent: Some(true), recent_revision: 1,
            shot_owner: Some(ShotOwner::synthetic(42, 1)), shots: Some(ShotMode::All), shot_revision: 2,
        };
        assert_eq!(both.still_authorized(both), (true, true));
        for mode in [None, Some(ShotMode::None), Some(ShotMode::General), Some(ShotMode::All)] {
            assert_eq!(both.still_authorized(PreviewSources { shots: mode, shot_revision: 3, ..both }),
                (true, false));
        }
        assert_eq!(both.still_authorized(PreviewSources { recent: None, ..both }), (false, true));
        assert_eq!(both.still_authorized(PreviewSources { recent_revision: 2, ..both }), (false, true));
        assert_eq!(both.still_authorized(PreviewSources {
            recent_owner: Some(RecentArtOwner::synthetic(42, 2)),
            shot_owner: Some(ShotOwner::synthetic(42, 2)), ..both
        }), (false, false));
    }

    #[test]
    fn w52_saver_power_lite_requires_prior_settled_automatic_paint_and_live_scope() {
        let now=Instant::now()+Duration::from_secs(301);
        let scope=Scope{owner:42,login:1,connection:1,playing_revision:10,wake_epoch:4,visit:1,
            apps:1,local:1,library:1,on_ac:true,power_generation:1,minutes:5,
            recent_art:Some(true),recent_revision:1,shot_mode:Some(ShotMode::None),shot_revision:1,kind:Kind::Automatic};
        let full=egui::Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(960.,540.));
        assert!(Saver::full_cover(full,full));
        assert!(!Saver::full_cover(full,full.shrink(1.)));
        assert!(!Saver::full_cover(full,egui::Rect::NOTHING));
        let mut saver=Saver::default();
        saver.start_scope(Some(scope),now-Duration::from_secs(301));
        saver.last_auto_sample=Some((now-Duration::from_secs(1),301));
        saver.started=Some(now-Duration::from_secs(1));
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,4,true,true),
            "a timer alone or discarded/loading pass is not a painted cover");
        saver.settled_draw_frame=Some(10);
        assert!(saver.can_sample_power_only(11,now,302,Kind::Automatic,4,true,true));
        assert!(!saver.can_sample_power_only(10,now,302,Kind::Automatic,4,true,true));
        assert!(!saver.can_sample_power_only(12,now,302,Kind::Automatic,4,true,true));
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Preview,4,true,true));
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,5,true,true));
        assert!(!saver.can_sample_power_only(11,now,2,Kind::Automatic,4,true,true));
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,4,false,true),
            "wake input or visible HUD");
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,4,true,false),
            "disabled or discarded pass");
        assert!(saver.scope_lost(None));
        assert!(saver.scope_lost(Some(Scope{on_ac:false,power_generation:2,..scope})));
        assert!(saver.scope_lost(Some(Scope{login:2,..scope})));
        saver.fence.begin();
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,4,true,true));
        saver.retire_cover(now);
        assert!(saver.settled_draw_frame.is_none());
        assert!(!saver.can_sample_power_only(11,now,302,Kind::Automatic,4,true,true));
    }

    #[test]
    fn w52_saver_automatic_profile_requires_exact_power_and_full_new_idle_after_source_edge() {
        use super::super::system::power::IdlePowerSource::{Ac, Battery};
        let off_on_battery = |on_ac| if on_ac { 5 } else { 0 };
        let off_on_ac = |on_ac| if on_ac { 0 } else { 30 };
        assert_eq!(automatic_power_policy(None, |_| panic!("unknown must not select a profile")), None);
        assert_eq!(automatic_power_policy(Some((Ac, 0)), |_| panic!("unproved generation")), None);
        assert_eq!(automatic_power_policy(Some((Battery, 1)), off_on_battery), Some((false, 1, 0)));
        assert_eq!(automatic_power_policy(Some((Ac, 1)), off_on_ac), Some((true, 1, 0)));
        let a = automatic_power_policy(Some((Ac, 1)), off_on_battery).unwrap();
        let now = Instant::now();
        let scope = Scope { owner: 42, login: 1, connection: 1, playing_revision: 10, wake_epoch: 4, visit: 1,
            apps: 1, local: 1, library: 1, on_ac: a.0, power_generation: a.1, minutes: a.2, recent_art:Some(true),recent_revision:1,shot_mode:Some(ShotMode::None),shot_revision:1,kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(scope), now);
        let due = now + Duration::from_secs(300);
        assert!(automatic_due(scope.minutes, 300, saver.stable_for(due)));
        let battery = automatic_power_policy(Some((Battery, 2)), off_on_ac).unwrap();
        let switched = Scope { on_ac: battery.0, power_generation: battery.1, minutes: battery.2, ..scope };
        assert!(saver.scope_lost(Some(switched)));
        saver.start_scope(Some(switched), due);
        assert!(!automatic_due(switched.minutes, 3600, saver.stable_for(due + Duration::from_secs(1799))));
        assert!(automatic_due(switched.minutes, 3600, saver.stable_for(due + Duration::from_secs(1800))));
        assert!(saver.scope_lost(None), "missing source revokes both pending and active interval");
        let returned = Scope { power_generation: 3, ..scope };
        saver.start_scope(None, due);
        assert!(saver.scope_lost(Some(returned)));
        saver.start_scope(Some(returned), due);
        assert!(!automatic_due(returned.minutes, 9999, saver.stable_for(due)));
        assert!(saver.scope_lost(Some(Scope { power_generation: 4, ..returned })),
            "same shown source after A-B-A readback still resets the window");
    }

    #[test]
    fn w52_saver_game_roundtrip_before_next_draw_restarts_real_eligible_window() {
        let now = Instant::now();
        let a = Scope { owner: 42, login: 1, connection: 1, playing_revision: 10, wake_epoch: 1, visit: 1,
            apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1, minutes: 5, recent_art:Some(true),recent_revision:1,shot_mode:Some(ShotMode::None),shot_revision:1,kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(a), now);
        let returned = now + Duration::from_secs(600);
        assert!(automatic_due(a.minutes, 600, returned.duration_since(saver.eligible_since.unwrap())));
        assert!(saver.scope_lost(None), "game currently running");
        let after_game = Scope { playing_revision: 12, ..a };
        assert!(saver.scope_lost(Some(after_game)), "game ended between draws");
        saver.start_scope(Some(after_game), returned);
        assert!(!saver.scope_lost(Some(after_game)));
        assert_eq!(saver.eligible_since, Some(returned));
        assert!(!automatic_due(after_game.minutes, 600, returned.duration_since(saver.eligible_since.unwrap())));
    }

    #[test]
    fn w53_m57l_saver_wake_survives_scope_loss_without_reusing_idle() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let now = Instant::now();
        let original = Scope {
            owner: 42, login: 1, connection: 1, playing_revision: 7,
            wake_epoch: 3, visit: 4, apps: 1, local: 1, library: 1,
            on_ac: true, power_generation: 1, minutes: 1, recent_art: Some(true),
            recent_revision: 1, shot_mode: Some(ShotMode::None), shot_revision: 1,
            kind: Kind::Automatic,
        };
        let returned = Scope { playing_revision: 9, visit: 5, ..original };
        let mut saver = Saver::default();
        saver.start_scope(Some(original), now);
        let covered = now + Duration::from_secs(65);
        assert!(automatic_due(1, 65, saver.stable_for(covered)));
        assert!(saver.retain_draw(1, covered, Kind::Automatic, true, false));

        let key = |pressed| Event::Key {
            key: egui::Key::Enter, physical_key: Some(egui::Key::Enter),
            pressed, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        // The None witness is what the production scope gate returns when
        // game/recording-related playback or a modal owns the foreground.
        // No platform service or device is invoked here.
        for (offset, events, observed, replace_root, discard, blocked) in [
            (1, vec![key(true)], None, false, true, true),
            (2, vec![], None, true, false, true),
            (3, vec![key(false)], Some(returned), false, true, true),
            (4, vec![], Some(returned), false, true, true),
            (5, vec![], Some(returned), false, false, false),
        ] {
            let tick = covered + Duration::from_millis(offset * 17);
            let mut passes = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, events, ..Default::default() },
                |ui| {
                    let ctx = ui.ctx();
                    let (edge, held) = inputs(ctx);
                    let frame = ctx.cumulative_frame_nr();
                    let lost = saver.scope_lost(observed);
                    let block = if replace_root {
                        saver.retire_replaced_root(frame, tick, edge || held).0
                    } else if saver.started.is_some() && lost && (edge || held) {
                        saver.retire_cover_for_wake(frame, tick, edge || held)
                    } else {
                        saver.fence.active && saver.drain_wake(frame, tick, edge || held)
                    };
                    if block {
                        remove_saver_ui_edges(ctx);
                        ui.disable();
                    }
                    passes.push((frame, block, inputs(ui.ctx()).0, lost));
                    if discard && ui.ctx().current_pass_index() == 0 {
                        ui.ctx().request_discard("saver wake quarantine must span relayout");
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(passes.len(), if discard { 2 } else { 1 });
            for (frame, block, edge, lost) in &passes {
                assert_eq!(*frame, passes[0].0, "replace pass is not a new frame");
                assert_eq!(*block, blocked, "wake return at step {offset}");
                assert!(!edge, "old Enter gesture reached the replacement ROOT at step {offset}");
                assert!(*lost, "the retired cover cannot acquire authority from another visit");
            }
            assert!(saver.started.is_none());
        }
        assert!(!saver.fence.active);
        let restored = covered + Duration::from_millis(5 * 17);
        assert_eq!(saver.eligible_since, Some(restored));
        assert!(saver.scope_lost(Some(returned)));
        assert!(!automatic_due(1, 900, saver.stable_for(restored + Duration::from_millis(59_999))));
        assert!(automatic_due(1, 900, saver.stable_for(restored + Duration::from_secs(60))));

        saver.start_scope(Some(returned), restored);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        assert!(!consume_pad_wake(&ctx, Press::A), "fresh A belongs to returned ROOT");
        assert!(!consume_pad_confirm_wake(&ctx, true), "fresh confirm tap belongs to returned ROOT");
    }

    #[test]
    fn w52_saver_pending_art_retires_on_activity_without_a_root_edge() {
        let start = Instant::now();
        let due = start + Duration::from_secs(60);
        let mut saver = Saver {
            eligible_since: Some(start),
            last_auto_sample: Some((due, 60)),
            slides: Some(slideshow::Slideshow::new(Vec::new(), due)),
            ..Saver::default()
        };
        let next = due + Duration::from_millis(1);
        assert!(saver.started.is_none() && saver.slides.is_some());
        assert!(!saver.automatic_interval_lost(next, 60, 1));
        assert!(saver.automatic_interval_lost(next, 0, 1), "app received unseen activity");
        saver.retire_cover(next);
        assert!(saver.slides.is_none() && saver.started.is_none());
        assert!(!saver.fence.active, "unpainted art never owned the gesture");
        assert!(!automatic_due(1, 60, saver.stable_for(next + Duration::from_secs(59))));
        assert!(automatic_due(1, 60, saver.stable_for(next + Duration::from_secs(60))));
    }

    #[test]
    fn w52_saver_rollbacks_and_consumed_wakes_restart_the_full_window() {
        let start = Instant::now();
        let later = start + Duration::from_secs(80);
        let earlier = start + Duration::from_secs(70);
        let scope = Scope { owner: 42, login: 1, connection: 1, playing_revision: 10, wake_epoch: 4,
            visit: 1, apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1, minutes: 1, recent_art:Some(true),recent_revision:1,shot_mode:Some(ShotMode::None),shot_revision:1,kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(scope), start);
        saver.last_auto_sample = Some((later, 70));
        assert!(automatic_due(1, 70, saver.stable_for(earlier)), "old timer would already be due");
        assert!(saver.automatic_interval_lost(earlier, 70, 1), "clock regressed");
        saver.retire_cover(earlier);
        assert_eq!(saver.stable_for(earlier), Duration::ZERO);
        let after_wake = Scope { wake_epoch: 5, ..scope };
        assert!(saver.scope_lost(Some(after_wake)), "pending sleep state can already be drained");
        saver.start_scope(Some(after_wake), later);
        assert!(!automatic_due(1, 300, saver.stable_for(later)));
        assert!(automatic_due(1, 360, saver.stable_for(later + Duration::from_secs(60))));
    }

    #[test]
    fn w52_saver_preview_is_only_next_two_frames_of_its_wake_epoch() {
        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let request = PreviewRequest { frame: 40, origin, opener:Id::new("fixture"), sources:None };
        assert!(!request.valid_at(40, Some(origin)));
        assert!(request.valid_at(41, Some(origin)));
        assert!(request.valid_at(42, Some(origin)));
        assert!(!request.valid_at(43, Some(origin)));
        assert!(!request.valid_at(39, Some(origin)));
        for other in [PreviewVisit { owner: 43, ..origin }, PreviewVisit { login: 2, ..origin },
            PreviewVisit { visit: 6, ..origin }, PreviewVisit { since: 10, ..origin },
            PreviewVisit { wake_epoch: 7, ..origin }] {
            assert!(!request.valid_at(41, Some(other)));
        }
        assert!(!request.valid_at(41, None));
    }

    #[test]
    fn w52_saver_manual_back_pending_or_painted_returns_only_exact_entry() {
        let origin=PreviewVisit {owner:42,login:1,visit:5,since:9,wake_epoch:6};
        let opener=Id::new("fixture-preview-opener");
        let source=PreviewSources {
            recent_owner:Some(RecentArtOwner::synthetic(42,1)), recent:Some(false),recent_revision:2,
            shot_owner:Some(ShotOwner::synthetic(42,1)),shots:Some(ShotMode::All),shot_revision:3,
        };
        let ticket=PreviewRequest {frame:40,origin,opener,sources:Some(source)};
        assert!(ticket.source_matches(Some(source)));
        assert!(!ticket.source_matches(Some(PreviewSources {shots:Some(ShotMode::General),..source})));
        assert!(!ticket.source_matches(Some(PreviewSources {shot_revision:4,..source})));
        assert!(!ticket.source_matches(None));
        let mut saver=Saver::default();
        assert!(!saver.pending_preview_back(Press::B));
        saver.preview_ticket=Some(ticket);
        assert!(saver.pending_preview_back(Press::B));
        assert!(!saver.pending_preview_back(Press::A));
        saver.started=Some(Instant::now());
        assert!(!saver.pending_preview_back(Press::B)); // existing visible wake path
        assert_eq!(preview_exit_status(Kind::Preview,false,false,true),PreviewStatus::Cancelled);
        assert_eq!(preview_exit_status(Kind::Preview,false,true,false),PreviewStatus::Finished);
        assert_eq!(preview_exit_status(Kind::Preview,false,true,true),PreviewStatus::Cancelled);
        assert_eq!(preview_exit_status(Kind::Preview,true,false,true),PreviewStatus::Revoked);
        assert_eq!(preview_exit_status(Kind::Automatic,false,false,true),PreviewStatus::Finished);
        assert_eq!(ticket.return_focus(Some(origin),true),Some(opener));
        assert_eq!(ticket.return_focus(Some(origin),false),None);
        assert_eq!(ticket.return_focus(Some(PreviewVisit{visit:6,..origin}),true),None);
        // Existing fence blocks held/released input until a distinct neutral
        // frame, with no synthetic media or physical input.
        saver.fence.begin();
        assert!(saver.fence.swallow(50,true));
        assert!(saver.fence.swallow(50,false));
        assert!(saver.fence.swallow(51,false));
        assert!(!saver.fence.swallow(52,false));
    }

    #[test]
    fn w53_saver_preview_opener_survives_discard_and_is_taken_once_on_retained_pass() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let opener = Id::new("fixture-preview-opener");
        let ticket = PreviewRequest { frame: 40, origin, opener, sources: None };
        let mut returned = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() == 0 {
                ctx.data_mut(|d| d.insert_temp(preview_return_id(), ticket));
                ctx.request_discard("fixture relayout after preview retirement");
            }
            returned.push(take_preview_return(ctx, Some(origin), true));
        });
        textures.finish(&mut out);
        assert_eq!(returned, [None, Some(opener)]);
        assert_eq!(take_preview_return(&ctx, Some(origin), true), None);
        ctx.data_mut(|d| d.insert_temp(preview_return_id(), ticket));
        assert_eq!(take_preview_return(&ctx, Some(PreviewVisit { wake_epoch: 7, ..origin }), true), None);
        assert_eq!(take_preview_return(&ctx, Some(origin), true), None);
    }

    #[test]
    fn w53_saver_preview_shot_loss_defers_to_active_art_probe_only() {
        for loss in [ShotPaint::Empty, ShotPaint::Unavailable] {
            assert!(can_wait_for_preview_art(loss, true));
            assert!(!can_wait_for_preview_art(loss, false));
        }
        for other in [ShotPaint::Off, ShotPaint::Pending, ShotPaint::Ready, ShotPaint::Drawn] {
            assert!(!can_wait_for_preview_art(other, true));
        }
    }

    #[test]
    fn w52_saver_receipt_only_exact_ticket_and_terminal() {
        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let ticket = PreviewRequest { frame: 40, origin, opener:Id::new("fixture"), sources:None };
        let other = PreviewRequest { frame: 41, ..ticket };
        PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt { request: ticket, status: PreviewStatus::Queued })));
        report_preview(other, PreviewStatus::Started);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Queued));
        report_preview(ticket, PreviewStatus::Loading);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Loading));
        report_preview(ticket, PreviewStatus::NoArt);
        report_preview(ticket, PreviewStatus::Started);
        assert_eq!(preview_status(origin), Some(PreviewStatus::NoArt));
        assert_eq!(preview_status(PreviewVisit { visit: 6, ..origin }), None);
        assert_eq!(preview_status(origin), None);
        PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt { request: ticket, status: PreviewStatus::Loading })));
        report_preview(ticket, PreviewStatus::Started);
        report_preview(ticket, PreviewStatus::Loading);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Started));
        let mut saver = Saver { preview_ticket: Some(ticket), ..Saver::default() };
        terminal_preview(&mut saver, PreviewStatus::Finished);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Finished));
        assert!(saver.preview_ticket.is_none() && !saver.fence.active);
        PREVIEW_RECEIPT.with(|slot| slot.set(None));
    }

    #[test]
    fn w52_saver_touch_release_never_activates_returned_row() {
        use egui::{Modifiers, PointerButton, TouchPhase};
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let now = Instant::now();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let row = egui::Rect::from_min_size(egui::pos2(24.0, 32.0), egui::vec2(180.0, 56.0));
        let point = row.center();
        let pointer = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(1), phase, pos: point, force: None,
        };
        let mut saver = Saver::default();
        saver.fence.begin();
        let mut time = 0u64;
        let mut frame = |textures: &mut crate::test_textures::FrameTextures,
                         events: Vec<Event>, blocked: bool, clicked: bool| {
            time += 50;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(time as f64 / 1000.0),
                events, ..Default::default()
            }, |ui| {
                let (edge, held) = inputs(ui.ctx());
                let disabled = saver.fence.active && saver.drain_wake(
                    ui.ctx().cumulative_frame_nr(), now + Duration::from_millis(time), edge || held);
                assert_eq!(disabled, blocked);
                if disabled { ui.disable(); }
                let response = ui.interact(row, Id::new("w52-saver-return-row"), egui::Sense::click());
                assert_eq!(response.clicked(), clicked);
            });
            textures.finish(&mut out);
        };
        frame(&mut textures, vec![Event::PointerMoved(point), touch(TouchPhase::Start), pointer(true)], true, false);
        frame(&mut textures, vec![], true, false);
        frame(&mut textures, vec![touch(TouchPhase::End), pointer(false)], true, false);
        frame(&mut textures, vec![], true, false);
        frame(&mut textures, vec![], false, false);
        // A genuinely new touch after the neutral fence still activates.
        frame(&mut textures, vec![touch(TouchPhase::Start), pointer(true)], false, false);
        frame(&mut textures, vec![touch(TouchPhase::End), pointer(false)], false, true);
    }


    #[test]
    fn w53_m49s_cache_change_and_missing_frame_do_not_survive_pad_wake() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use egui::{Color32, ColorImage, Pos2, RawInput, Rect, TextureId, TextureOptions, vec2};
        use std::{collections::HashMap, sync::{Arc, Mutex}};

        #[derive(Default)]
        struct Cache(Mutex<HashMap<String, TexturePoll>>);
        impl TextureLoader for Cache {
            fn id(&self) -> &str { "w53-m49s-offline-saver-cache" }
            fn load(&self, _: &Context, uri: &str, _: TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.0.lock().unwrap().get(uri).copied()
                    .ok_or_else(|| LoadError::Loading("synthetic cache miss".into()))
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = Context::default();
        let cache = Arc::new(Cache::default());
        ctx.add_texture_loader(cache.clone());
        let now = Instant::now();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0));
        let choice = |app, source, side| slideshow::candidate(app, source, vec2(side, side)).unwrap();
        let a = choice(1, "https://fixture.invalid/a.png", 384.0);
        let b = choice(2, "https://fixture.invalid/b.png", 384.0);
        let c = choice(3, "https://fixture.invalid/c.png", 384.0);
        let c_hd = choice(3, "https://fixture.invalid/c.png", 768.0);
        let load = |choice: &slideshow::Candidate, color| {
            let handle = ctx.load_texture(
                &choice.uri, ColorImage::filled([2, 2], color), TextureOptions::LINEAR,
            );
            cache.0.lock().unwrap().insert(choice.uri.clone(),
                TexturePoll::Ready { texture: SizedTexture::from_handle(&handle) });
            handle
        };
        let red = load(&a, Color32::RED);
        let blue = load(&b, Color32::BLUE);
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|data| data.insert_temp(state_id(), Saver {
            slides: Some(slideshow::Slideshow::new(vec![a.clone(), b.clone()], now)),
            ..Saver::default()
        }));

        // Replay the real slideshow and ROOT wake boundaries; the unavailable
        // source is supplied by an in-memory visibility/cache fixture.
        let mut frame = |elapsed: Duration, next: &[slideshow::Candidate], pad_wake,
                         expected: &[(TextureId, Color32)]| {
            let at = now + elapsed;
            let mut pad_taken = false;
            let mut output = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(elapsed.as_secs_f64()), ..Default::default()
            }, |ui| {
                if pad_wake {
                    pad_taken = consume_pad_wake(&ctx, Press::A);
                }
                let mut saver = ctx.data(|data| data.get_temp::<Saver>(state_id())).unwrap();
                if saver.started.is_some() && saver.wake {
                    let interaction = saver.wake;
                    saver.retire_cover_for_wake(ctx.cumulative_frame_nr(), at, interaction);
                } else if !saver.fence.active {
                    if let Some(slides) = saver.slides.as_mut() {
                        slides.reconcile_sources(next.to_vec(), at, true);
                        slides.tick(&ctx, at, false, true);
                        if slides.paint(ui, screen, at, false) {
                            saver.retain_draw(ctx.cumulative_frame_nr(), at, Kind::Automatic, true, false);
                        } else {
                            // Mirror the retained no-cover branch in intercept_native.
                            saver.started = None;
                            saver.settled_draw_frame = None;
                        }
                    }
                }
                ctx.data_mut(|data| data.insert_temp(state_id(), saver));
            });
            let owns_cover = ctx.data(|data| data.get_temp::<Saver>(state_id()).unwrap().started.is_some());
            textures.with_frame(&mut output, |resident, output| {
                let drawn: Vec<_> = ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                    .into_iter()
                    .filter_map(|p| match p.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty() => Some(mesh.texture_id),
                        _ => None,
                    }).collect();
                assert_eq!(drawn, expected.iter().map(|(id, _)| *id).collect::<Vec<_>>());
                assert_eq!(pad_taken, pad_wake);
                assert_eq!(owns_cover, !expected.is_empty());
                for &(id, color) in expected {
                    assert_eq!(resident.image(id).unwrap().pixels, vec![color; 4]);
                }
            });
        };

        const STEP: Duration = Duration::from_millis(400);
        let rotation = slideshow::HOLD;
        frame(Duration::ZERO, &[a.clone(), b.clone()], false, &[(red.id(), Color32::RED)]);
        frame(rotation, &[a.clone(), b.clone()], false,
            &[(red.id(), Color32::RED), (blue.id(), Color32::BLUE)]);
        cache.0.lock().unwrap().remove(&b.uri);
        // Both prior textures still have handles; neither source is still
        // authorized by the current snapshot. A pending C does not draw.
        cache.0.lock().unwrap().insert(c.uri.clone(), TexturePoll::Pending { size: None });
        frame(rotation + STEP / 4, std::slice::from_ref(&c), false, &[]);
        let green = load(&c, Color32::GREEN);
        frame(rotation + STEP + STEP / 4, std::slice::from_ref(&c), false,
            &[(green.id(), Color32::GREEN)]);

        // A cache bucket update may retain C briefly, then must use the new
        // pixels, without resurrecting B or crossfading to the same artwork.
        let resize = rotation + STEP * 2;
        cache.0.lock().unwrap().insert(c_hd.uri.clone(), TexturePoll::Pending { size: None });
        frame(resize, std::slice::from_ref(&c_hd), false, &[(green.id(), Color32::GREEN)]);
        let yellow = load(&c_hd, Color32::YELLOW);
        frame(resize + STEP, std::slice::from_ref(&c_hd), false, &[(yellow.id(), Color32::YELLOW)]);
        frame(resize + STEP + Duration::from_millis(1), std::slice::from_ref(&c_hd), true, &[]);
        let retired = ctx.data(|data| data.get_temp::<Saver>(state_id())).unwrap();
        assert!(retired.slides.is_none() && retired.started.is_none() && retired.fence.active);
        frame(resize + STEP + Duration::from_millis(17), std::slice::from_ref(&c_hd), false, &[]);
    }

    #[test]
    fn m49c_saver_wake_mixed_repeat_restarts_neutral_and_returns_fresh_input() {
        use egui::{Key, Modifiers, PointerButton, TouchPhase};

        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let now = Instant::now();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let row = egui::Rect::from_min_size(egui::pos2(24.0, 32.0), egui::vec2(180.0, 56.0));
        let point = row.center();
        let pointer = |pressed| Event::PointerButton {
            pos: point,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(7),
            id: egui::TouchId(1),
            phase,
            pos: point,
            force: None,
        };
        let key = |pressed, repeat| Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        };

        // Each step feeds the real ROOT pad boundaries before the saver
        // intercept and a real egui button. Inspect both input streams.
        let mut elapsed = Duration::ZERO;
        let mut step = |name: &str,
                        events: Vec<Event>,
                        pad: Option<Press>,
                        confirm: Option<bool>,
                        relayout: bool,
                        blocked: bool,
                        clicked: bool| {
            elapsed += Duration::from_millis(17);
            let mut observations = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(elapsed.as_secs_f64()),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let ctx = ui.ctx().clone();
                    let pass = ctx.current_pass_index();
                    let frame = ctx.cumulative_frame_nr();
                    let (pad_taken, confirm_taken) = if pass == 0 {
                        (pad.map(|press| consume_pad_wake(&ctx, press)),
                         confirm.map(|edge| consume_pad_confirm_wake(&ctx, edge)))
                    } else { (None, None) };
                    let mut saver = ctx
                        .data(|data| data.get_temp::<Saver>(state_id()))
                        .unwrap_or_default();
                    let (edge, held) = inputs(&ctx);
                    let busy = edge || held || saver.wake;
                    let swallowed = if saver.started.is_some() && busy {
                        saver.retire_cover_for_wake(frame, now + elapsed, busy)
                    } else {
                        saver.fence.active && saver.drain_wake(frame, now + elapsed, busy)
                    };
                    if swallowed {
                        remove_saver_ui_edges(&ctx);
                        ui.disable();
                    }
                    let (mapped, raw) = ctx.input(|input| {
                        (
                            input.events.iter().any(saver_ui_edge),
                            input.raw.events.iter().any(saver_ui_edge),
                        )
                    });
                    let response = ui.interact(
                        row,
                        Id::new("m49c-returned-saver-row"),
                        egui::Sense::click(),
                    );
                    observations.push((
                        frame, swallowed, response.clicked(), pad_taken, confirm_taken, mapped, raw,
                    ));
                    ctx.data_mut(|data| data.insert_temp(state_id(), saver));
                    if relayout && pass == 0 {
                        ctx.request_discard("first neutral saver layout; not a second frame");
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(observations.len(), if relayout { 2 } else { 1 }, "{name}");
            let first_frame = observations[0].0;
            for (pass, (frame, swallowed, actual_click, pad_taken, confirm_taken, mapped, raw))
                in observations.into_iter().enumerate()
            {
                assert_eq!(frame, first_frame, "{name}: same physical frame");
                assert_eq!(swallowed, blocked, "{name}: saver ownership on pass {pass}");
                assert_eq!(actual_click, clicked, "{name}: returned row on pass {pass}");
                if pass == 0 {
                    assert_eq!(pad_taken, pad.map(|_| blocked), "{name}: Press delivery");
                    assert_eq!(confirm_taken, confirm.map(|_| blocked), "{name}: ConfirmDown delivery");
                }
                if blocked {
                    assert!(!mapped && !raw, "{name}: wake edges drained from both paths");
                } else if clicked {
                    assert!(mapped && raw, "{name}: new release visible to both paths");
                }
            }
        };

        step("register a real click target", vec![Event::PointerMoved(point)], None, None, false, false, false);
        ctx.data_mut(|data| {
            data.insert_temp(state_id(), Saver { started: Some(now), ..Saver::default() });
        });
        step(
            "touch is the first wake edge",
            vec![touch(TouchPhase::Start), pointer(true)],
            None, None, false, true, false,
        );
        assert!(ctx.data(|data| data.get_temp::<Saver>(state_id()).unwrap().started.is_none()));
        step("silent held touch", vec![], None, None, false, true, false);
        step("joined keyboard and pad", vec![key(true, false)], Some(Press::A), Some(true), false, true, false);
        step(
            "old contact releases while keyboard repeats",
            vec![touch(TouchPhase::End), pointer(false), key(true, true)],
            Some(Press::A), None, false, true, false,
        );
        step("held key without events", vec![], None, None, false, true, false);
        step("old key and confirm release", vec![key(false, false)], None, Some(false), false, true, false);
        step("first neutral plus discarded pass", vec![], None, None, true, true, false);
        // An old confirm pulse arriving after one neutral frame restarts the
        // fence. Its release tap is a gesture even when down=false.
        step("late repeated pad and confirm tap", vec![], Some(Press::A), Some(true), false, true, false);
        step("new first neutral", vec![], None, None, false, true, false);
        step("distinct second neutral releases", vec![], None, None, false, false, false);
        step("new pad press and confirm reach ROOT", vec![], Some(Press::A), Some(true), false, false, false);
        step("new touch goes down", vec![touch(TouchPhase::Start), pointer(true)], None, None, false, false, false);
        step("new touch clicks only on release", vec![touch(TouchPhase::End), pointer(false)], None, None, false, false, true);
    }

    #[test]
    fn w52_saver_native_touch_only_stays_busy_until_release() {
        use egui::{Modifiers, PointerButton, TouchPhase};
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let point = egui::pos2(30.0, 40.0);
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(7),
            id: egui::TouchId(1),
            phase,
            pos: point,
            force: None,
        };
        let mut fence = WakeFence::default();
        fence.begin();
        let mut frame = |events: Vec<Event>, native_held, blocked| {
            let mut out = ctx.run_ui(egui::RawInput { events, focused: true, ..Default::default() }, |ui| {
                let (edge, held) = inputs(ui.ctx());
                assert_eq!(held, native_held);
                assert_eq!(fence.swallow(ui.ctx().cumulative_frame_nr(), edge || held), blocked);
                assert!(!ui.ctx().input(|i| i.pointer.any_down()), "no synthetic pointer hold");
            });
            textures.finish(&mut out);
        };
        // A native contact need not have an accompanying pointer press.
        frame(vec![touch(TouchPhase::Start)], true, true);
        frame(vec![], true, true);
        frame(vec![], true, true);
        frame(vec![
            touch(TouchPhase::End),
            Event::PointerButton {
                pos: point, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
            },
        ], false, true);
        frame(vec![], false, true);
        frame(vec![], false, false);
    }

    #[test]
    fn w52_saver_drains_mapped_and_raw_edges_but_preserves_lifecycle() {
        use egui::ImeEvent;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                events: vec![
                    Event::WindowFocused(true),
                    Event::Ime(ImeEvent::Commit("synthetic".into())),
                    Event::PointerMoved(egui::pos2(10.0, 20.0)),
                ],
                ..Default::default()
            },
            |ui| {
                ui.ctx().input_mut(|i| i.events.retain(|e| !saver_ui_edge(e)));
                assert_eq!(inputs(ui.ctx()), (true, false), "a raw-only edge still wakes");
                remove_saver_ui_edges(ui.ctx());
                assert_eq!(inputs(ui.ctx()), (false, false));
                assert!(ui.ctx().input(|i| i.raw.events.iter().any(|e| {
                    matches!(e, Event::WindowFocused(true))
                })));
            },
        );
        textures.finish(&mut out);
    }

    #[test]
    fn w52_saver_confirm_stream_and_pin_scope_change_keep_one_fence() {
        let mut saver = Saver::default();
        assert!(!saver.consume_confirm_edge(true), "unpainted loading is not the recipient");
        let now = Instant::now();
        saver.started = Some(now);
        assert!(saver.consume_confirm_edge(false), "producer cancellation is isolated");
        assert!(!saver.wake);
        assert!(saver.consume_confirm_edge(true));
        assert!(saver.wake);
        assert_eq!(saver.retire_replaced_root(5, now, true), (true, false));
        assert!(saver.started.is_none() && saver.scope.is_none());
        assert_eq!(saver.retire_replaced_root(5, now, false), (true, false));
        assert_eq!(saver.retire_replaced_root(6, now, false), (true, false));
        assert_eq!(saver.retire_replaced_root(7, now, false), (false, false));
        assert!(!saver.consume_confirm_edge(true), "fresh input reaches the returned page");
        // A touch with no preceding pad wake still owns the old cover as PIN
        // authority changes, without keeping the old preview/bookmark alive.
        saver.started = Some(now);
        assert_eq!(saver.retire_replaced_root(8, now, true), (true, true));
    }

    #[test]
    fn w52_m28o_saver_discarded_draw_cannot_acquire_wake_input() {
        let start = Instant::now();
        let mut saver = Saver::default();
        assert!(!saver.retain_draw(10, start, Kind::Automatic, true, true));
        assert!(!saver.consume_confirm_edge(true), "no visible cover can eat the edge");
        assert!(saver.settled_draw_frame.is_none());
        assert_eq!(saver.retire_replaced_root(11, start, true), (false, false));

        let visible = start + Duration::from_millis(50);
        assert!(saver.retain_draw(12, visible, Kind::Automatic, true, false));
        assert_eq!(saver.started, Some(visible));
        assert_eq!(saver.settled_draw_frame, Some(12));
        assert!(!saver.retain_draw(13, visible, Kind::Automatic, true, true));
        assert_eq!(saver.settled_draw_frame, Some(12), "discard is not a new quiet-sample witness");
        assert!(saver.consume_confirm_edge(true), "retain the previous visible cover's wake ownership");
    }

    #[test]
    fn w53_saver_partial_first_cover_leaves_root_input_unowned() {
        let now = Instant::now();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 100.0));
        let partial = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
        assert_eq!(slideshow::paint_clip(rect, partial), Some(partial));
        for kind in [Kind::Automatic, Kind::Preview] {
            let mut saver = Saver::default();
            assert!(!saver.retain_draw(1, now, kind, Saver::full_cover(rect, partial), false));
            assert!(!saver.retain_draw(1, now, kind, true, true));
            assert!(!saver.consume_confirm_edge(true));
            assert!(!saver.owns_visible_or_draining_input());
            assert!(saver.started.is_none());
            if kind == Kind::Preview {
                saver.preview_aperture_since = Some(now);
            }
            let later = now + Duration::from_secs(5);
            assert!(saver.retain_draw(2, later, kind, Saver::full_cover(rect, rect), false));
            if kind == Kind::Preview {
                saver.preview_first_draw = Some(later);
                assert_eq!(saver.preview_budget_start(), Some(now));
            }
            assert!(saver.consume_confirm_edge(true));
            assert!(saver.fence.swallow(2, true));
            assert!(saver.fence.swallow(2, false));
            assert!(saver.fence.swallow(3, false));
            assert!(!saver.fence.swallow(4, false));
        }
    }

    #[test]
    fn w52_m28o_saver_pending_back_consumes_no_same_frame_neutral() {
        let now = Instant::now();
        let mut saver = Saver::default();
        saver.retire_cover_for_pending_back(20, now);
        assert!(saver.drain_wake(20, now, false), "repeat paint after clearing the Back");
        assert_eq!(saver.fence.neutral_frame, None);
        assert!(saver.drain_wake(21, now, false), "first genuinely neutral frame");
        assert!(saver.drain_wake(21, now, false), "another pass, not another frame");
        assert!(!saver.drain_wake(22, now, false), "later clean frame returns to the opener");
        assert!(!saver.fence.active);
    }

    #[test]
    fn w52_saver_wake_drain_keeps_last_visible_activity_and_real_frame_boundary() {
        let now = Instant::now();
        let mut saver = Saver { eligible_since: Some(now), exhausted: true, ..Saver::default() };
        saver.fence.begin();
        assert!(saver.drain_wake(7, now, true));
        let held = now + Duration::from_secs(300);
        assert!(saver.drain_wake(8, held, true));
        assert!(saver.drain_wake(8, held, false));
        assert!(saver.fence.neutral_frame.is_none(), "consumed-edge pass cannot prove release");
        assert!(saver.drain_wake(9, held, false));
        assert!(saver.drain_wake(9, held, false));
        let restored = held + Duration::from_millis(50);
        assert!(!saver.drain_wake(10, restored, false));
        assert!(!saver.fence.active && !saver.exhausted);
        assert_eq!(saver.eligible_since, Some(restored));
        // Even if only the first raw press reset the app clock, the next
        // automatic saver still needs a full new stable idle interval.
        let before = restored + Duration::from_secs(299);
        assert!(!automatic_due(5, 600, before.duration_since(saver.eligible_since.unwrap())));
        assert!(automatic_due(5, 600, Duration::from_secs(300)));
    }

    #[test]
    fn w52_saver_long_deadline_preserves_async_preference_refresh_without_arming_off() {
        assert_eq!(automatic_recheck(0, 999, Duration::from_secs(999)), SAFETY_RECHECK);
        assert!(!automatic_due(0, 999, Duration::from_secs(999)));
        assert_eq!(automatic_recheck(60, 0, Duration::ZERO), SAFETY_RECHECK);
        assert_eq!(automatic_recheck(5, 299, Duration::from_secs(300)), Duration::from_secs(1));
        assert_eq!(automatic_recheck(5, 300, Duration::from_secs(298)), Duration::from_secs(2));
        assert_eq!(automatic_recheck(5, 300, Duration::from_secs(300)), SAFETY_RECHECK);
        assert!(automatic_due(5, 300, Duration::from_secs(300)));
    }

    #[test]
    fn w49_wake_swallows_hold_and_release_but_never_system_buttons() {
        let mut f = WakeFence::default();
        f.begin();
        assert!(f.swallow(1, true));
        assert!(f.swallow(2, false));
        assert!(f.swallow(2, false), "discarded pass is not a second frame");
        assert!(f.swallow(3, true));
        assert!(f.swallow(4, false));
        assert!(!f.swallow(5, false));
        assert!(ordinary(Press::A));
        assert!(ordinary(Press::B));
        assert!(!ordinary(Press::Guide));
        assert!(!ordinary(Press::VolumeMute));
        assert!(!ordinary(Press::ForceQuitPrompt));
    }


    #[test]
    fn m45e_pending_preview_back_quarantines_the_rest_of_the_root_pad_batch() {
        let now = Instant::now();
        let ctx = Context::default();
        let ticket = PreviewRequest {
            frame: 10,
            origin: PreviewVisit::new(42, 1, 2, 3),
            opener: Id::new("m45e-saver-preview"),
            sources: None,
        };
        ctx.data_mut(|d| {
            d.insert_temp(state_id(), Saver {
                preview_ticket: Some(ticket),
                ..Saver::default()
            });
        });
        assert!(!consume_pad_wake(&ctx, Press::A), "the opener is still unowned");
        assert!(!consume_pad_confirm_wake(&ctx, false));
        assert!(consume_pad_wake(&ctx, Press::B));
        assert!(consume_pad_wake(&ctx, Press::B), "queued Back repeat");
        // ROOT drains the whole batch before intercept_native runs. A genuine
        // ConfirmDown/tap here would otherwise reach menu/OSK release handling.
        assert!(consume_pad_confirm_wake(&ctx, true), "same-drain release is owned");
        assert!(consume_pad_wake(&ctx, Press::A), "same-drain ordinary press is owned");
        assert!(!consume_pad_wake(&ctx, Press::Guide), "system route is unchanged");

        let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        saver.retire_cover_for_pending_back(11, now);
        assert!(saver.drain_wake(11, now, false), "same-frame repaint is not neutral");
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        assert!(consume_pad_confirm_wake(&ctx, false), "producer cancellation is not a tap");
        assert!(consume_pad_wake(&ctx, Press::B), "late Back repeat remains owned");
        let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        assert!(saver.drain_wake(12, now, saver.wake));
        assert!(saver.drain_wake(13, now, false), "first neutral frame");
        assert!(!saver.drain_wake(14, now, false));
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        assert!(!consume_pad_wake(&ctx, Press::A), "fresh independent selection is delivered");
        assert!(!consume_pad_confirm_wake(&ctx, true));
    }

    #[test]
    fn m45e_preview_cancel_fence_survives_root_replacement_before_paint() {
        let now = Instant::now();
        let ctx = Context::default();
        let ticket = PreviewRequest {
            frame: 10,
            origin: PreviewVisit::new(42, 1, 2, 3),
            opener: Id::new("m45e-replaced-saver-preview"),
            sources: None,
        };
        ctx.data_mut(|d| {
            d.insert_temp(state_id(), Saver {
                preview_ticket: Some(ticket),
                ..Saver::default()
            });
        });
        assert!(consume_pad_wake(&ctx, Press::B));
        let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        let (swallow, _) = saver.retire_replaced_root(11, now, saver.wake);
        assert!(swallow, "ROOT replacement cannot expose the admitted Back");
        assert!(saver.preview_ticket.is_none());
        assert!(saver.drain_wake(11, now, false));
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        assert!(consume_pad_confirm_wake(&ctx, false), "retired controller contract");
        assert!(consume_pad_confirm_wake(&ctx, true), "a queued real release stays owned");
        let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        assert!(saver.drain_wake(12, now, saver.wake));
        assert!(saver.drain_wake(13, now, false));
        assert!(!saver.drain_wake(14, now, false));
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        assert!(!consume_pad_confirm_wake(&ctx, true), "fresh tap after neutral");
    }

    #[test]
    fn w53_m30zw_saver_pad_only_wake_retire_keeps_busy_frame_and_two_frame_fence() {
        let now = Instant::now();
        let ctx = Context::default();
        let mut saver = Saver { started: Some(now), ..Saver::default() };
        ctx.data_mut(|d| d.insert_temp(state_id(), saver.clone()));
        // ROOT boundary pad wake sets saver.wake=true with no egui edge/held/queued input.
        assert!(consume_pad_wake(&ctx, Press::A));
        saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        assert!(saver.wake);
        let interaction = saver.wake; // edge=false, held=false, queued=false
        assert!(saver.retire_cover_for_wake(10, now, interaction));
        assert!(saver.started.is_none() && !saver.wake);
        assert!(saver.fence.active);
        assert_eq!(saver.fence.busy_frame, Some(10));
        assert_eq!(saver.fence.neutral_frame, None);
        // Same-frame re-layout pass stays busy without advancing to neutral.
        assert!(saver.drain_wake(10, now, false));
        assert_eq!(saver.fence.neutral_frame, None);
        // Frame N+1 is the first neutral frame; still swallowed.
        let t1 = now + Duration::from_millis(16);
        assert!(saver.drain_wake(11, t1, false));
        assert!(saver.fence.active);
        assert_eq!(saver.fence.neutral_frame, Some(11));
        assert!(saver.drain_wake(11, t1, false));
        // Frame N+2 releases the fence.
        let t2 = now + Duration::from_millis(32);
        assert!(!saver.drain_wake(12, t2, false));
        assert!(!saver.fence.active);
        assert_eq!(saver.fence.busy_frame, None);
        assert_eq!(saver.fence.neutral_frame, None);

        // ConfirmDown-only wake at ROOT boundary follows the same 2-frame contract.
        let mut confirm_saver = Saver { started: Some(t2), ..Saver::default() };
        ctx.data_mut(|d| d.insert_temp(state_id(), confirm_saver.clone()));
        assert!(consume_pad_confirm_wake(&ctx, true));
        confirm_saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap();
        assert!(confirm_saver.wake);
        assert!(confirm_saver.retire_cover_for_wake(20, t2, confirm_saver.wake));
        assert_eq!(confirm_saver.fence.busy_frame, Some(20));
        assert_eq!(confirm_saver.fence.neutral_frame, None);
        assert!(confirm_saver.drain_wake(21, t2 + Duration::from_millis(16), false));
        assert_eq!(confirm_saver.fence.neutral_frame, Some(21));
        assert!(!confirm_saver.drain_wake(22, t2 + Duration::from_millis(32), false));
        assert!(!confirm_saver.fence.active);
    }

    #[test]
    fn w53_m30zw_saver_retire_shots_clears_default_recent_art_and_preserves_active_fence() {
        let now = Instant::now();
        let ctx = Context::default();
        let owner = RecentArtOwner::synthetic(42, 1);
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_keep_tx, rx) = std::sync::mpsc::sync_channel(1);
        RECENT_PREF.with(|cache| {
            let mut c = cache.borrow_mut();
            *c = RecentCache::default();
            assert!(c.bind(Some(owner)));
            let (ticket, _) = c.begin_read(now).unwrap();
            assert!(c.finish(ticket, Some(RecentPolicy::initial(42)), now));
            RECENT_WORKER.with(|slot| {
                *slot.borrow_mut() = Some(RecentWorker {
                    ticket,
                    cancelled: cancelled.clone(),
                    result: rx,
                });
            });
        });
        assert_eq!(recent_art_view(Some(owner)).confirmed, Some(true));

        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let ticket = PreviewRequest { frame: 40, origin, opener: Id::new("fixture"), sources: None };
        PREVIEW_RECEIPT.with(|slot| {
            slot.set(Some(PreviewReceipt { request: ticket, status: PreviewStatus::Started }));
        });
        let default_scope = Scope {
            owner: 42, login: 1, connection: 1, playing_revision: 10, wake_epoch: 6, visit: 5,
            apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1, minutes: 5,
            recent_art: Some(true), recent_revision: 1, shot_mode: Some(ShotMode::None),
            shot_revision: 1, kind: Kind::Preview,
        };
        let saver = Saver {
            scope: Some(default_scope),
            started: Some(now),
            slides: Some(slideshow::Slideshow::new(Vec::new(), now)),
            preview_ticket: Some(ticket),
            ..Saver::default()
        };
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));

        retire_shots(&ctx);

        assert!(ctx.data(|d| d.get_temp::<Saver>(state_id())).is_none());
        assert_eq!(preview_status(origin), Some(PreviewStatus::Revoked));
        assert!(cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(recent_art_view(Some(owner)).enabled, None);
        assert!(!consume_pad_wake(&ctx, Press::A));
        assert!(!consume_pad_confirm_wake(&ctx, true));

        // Active WakeFence left by retire_replaced_root must survive retire_shots.
        let mut fenced = Saver::default();
        fenced.fence.begin();
        assert!(fenced.drain_wake(30, now, true));
        ctx.data_mut(|d| d.insert_temp(state_id(), fenced));

        retire_shots(&ctx);

        let kept = ctx.data(|d| d.get_temp::<Saver>(state_id()))
            .expect("active WakeFence must not be deleted by retire_shots");
        assert!(kept.fence.active);
        assert_eq!(kept.fence.busy_frame, Some(30));

        // Clean up thread-local state for sibling tests.
        RECENT_WORKER.with(|slot| *slot.borrow_mut() = None);
        RECENT_PREF.with(|cache| *cache.borrow_mut() = RecentCache::default());
        PREVIEW_RECEIPT.with(|slot| slot.set(None));
    }
}
