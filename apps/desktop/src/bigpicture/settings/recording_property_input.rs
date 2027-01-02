//! Input/row projection for Steam GameMode Properties > Game Recording.
//! Passive readback and explicit account-scoped policy warmup; no media, capture permissions or persistence writes.

use egui::Id;
use model::AppId;
use crate::bigpicture::system::recording::{
    self, RecordingCapabilityReadback, RecordingManager, RecordingMode, RecordingReadbackPhase,
    RecordingState, SaveJobPhase,
};
use crate::bigpicture::{RecordingControlSnapshot, project_recording_controls, recording_identity};
use crate::app::{SteamApp, client_lifecycle::RecordingSurface};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use crate::bigpicture::{GameRecordingPolicy, GameRecordingPolicies, GAME_RECORDING_POLICIES,
    read_game_recording_policy, game_recording_policy_cache};
use crate::app::client_lifecycle::RecentRecordingState;

// The only passive manager admission: an absent, busy or poisoned lock is
// unknown. This never calls RecordingManager::global() or warms a backend.
fn recording_property_try_observe<T, R>(manager: Option<&Mutex<T>>,
    project: impl FnOnce(&T) -> R) -> Option<R>
{
    let guard = manager?.try_lock().ok()?;
    Some(project(&guard))
}

/// Shared passive readback for Properties and Settings. The exact worker
/// record cannot be synthesized from a global Saving flag or cold disk note.
pub(in crate::bigpicture) struct SettingsSaveFeedback {
    pub label: String,
    pub busy: bool,
    pub state: RecentRecordingState,
    pub cancel: Option<SettingsSaveCancel>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct SettingsSaveCancel {
    scope: crate::bigpicture::system::recording::RecordingScope,
    login: u64,
    job: u64,
}

impl SettingsSaveCancel {
    pub(in crate::bigpicture) fn witness(&self) -> Id {
        Id::new((self.scope.account, self.scope.app_id, self.scope.session,
            self.scope.output.as_str(), self.login, self.job))
    }

    pub(in crate::bigpicture) fn request(&self, app: &mut SteamApp) -> bool {
        let Some(launch) = recording_identity(app).filter(|launch|
            *launch == (self.scope.account, self.scope.app_id, self.scope.session)) else { return false; };
        if app.state.launch_epoch != self.login || app.recording_private_surface()
            || app.recording_ui.has_review() { return false; }
        app.recording_ui.request_qam_save_cancel(launch, self.login, &self.scope, self.job, || {
            RecordingManager::try_global().and_then(|global| global.try_lock().ok())
                .is_some_and(|manager| manager.try_cancel_qam_save_job(&self.scope, self.job))
        })
    }
}

// A Properties page can browse a different game while the original launch
// remains active. Only the viewed AppID may consume its exact passive receipt.
fn settings_save_receipt_for_view(
    lifecycle: &crate::app::client_lifecycle::RecordingUiLifecycle,
    launch: crate::app::client_lifecycle::RecordingIdentity,
    game: Option<AppId>,
    login: u64,
    now: Instant,
) -> Option<(&recording::RecordingScope, u64, RecentRecordingState)> {
    if game.is_some_and(|game| launch.1 != game) {
        return None;
    }
    lifecycle.settings_save_reentry(launch, login, now)
}

pub(in crate::bigpicture) fn observed_settings_save(
    app: &SteamApp, game: Option<AppId>,
) -> Option<SettingsSaveFeedback> {
    if app.recording_private_surface() { return None; }
    let launch = recording_identity(app)?;
    let login = app.state.launch_epoch;
    let (scope, job, state) = settings_save_receipt_for_view(
        &app.recording_ui, launch, game, login, Instant::now(),
    )?;
    let mut cancel = None;
    let busy = matches!(state, RecentRecordingState::Saving);
    // The exact lifecycle receipt proves admission even during a worker-lock
    // miss. Only the finer phase and cancellation require a fresh worker read.
    let phase = if busy {
        RecordingManager::try_global().and_then(|global| global.try_lock().ok()).and_then(|manager| {
            let phase = manager.try_recording_save_phase(scope, job)?;
            if phase.can_cancel() && !app.recording_ui.has_review()
                && app.recording_ui.pending_qam_save(launch, login) == Some((scope, job, false))
                && manager.try_qam_save_job_phase(scope, job).is_some_and(SaveJobPhase::can_cancel)
            {
                cancel = Some(SettingsSaveCancel { scope: scope.clone(), login, job });
            }
            Some(phase)
        })
    } else { None };
    Some(SettingsSaveFeedback { label: recording_save_status(state, phase), busy, state, cancel })
}

pub(in crate::bigpicture) fn recording_save_status(state: RecentRecordingState, phase: Option<SaveJobPhase>) -> String {
    match state {
        RecentRecordingState::Saving if phase == Some(SaveJobPhase::Cancelling) =>
            i18n::t!("Cancelling recording save…").into(),
        RecentRecordingState::Saving => i18n::t!("Saving recording clip…").into(),
        RecentRecordingState::Saved { duration_ms } => {
            let seconds = recording::saved_clip_seconds(duration_ms);
            i18n::t!("Clip saved locally ({seconds}s)", seconds = seconds).into()
        }
        RecentRecordingState::Failed { reason } => reason.message().into(),
    }
}

#[derive(Clone, Copy, Default)]
pub(in crate::bigpicture) struct RecordingPropertyReadback {
    pub source: Option<RecordingCapabilityReadback>,
    pub backend_unavailable: Option<&'static str>,
}


pub(in crate::bigpicture) fn try_recording_property_config() -> Option<(RecordingMode, u16)> {
    recording_property_try_observe(RecordingManager::try_global(), |manager|
        (manager.config().mode, manager.config().buffer_minutes))
}

/// Passive backend failure evidence is not a review grant. Require an exact,
/// still-live output observation (not a covered/sealed scope) and an Idle
/// read from the same manager. A second read can race worker transitions;
/// only its own Idle failure qualifies.
pub(in crate::bigpicture) fn recording_property_backend_failure(
    master: RecordingMode,
    ctl: &RecordingControlSnapshot,
    target: &recording::RecordingScope,
    live: Option<&recording::RecordingScope>,
    read: impl FnOnce() -> Option<(RecordingState, Result<(), &'static str>)>,
) -> Option<&'static str> {
    if master == RecordingMode::Off || ctl.mode == RecordingMode::Off
        || ctl.app_id != Some(target.app_id) || live != Some(target)
        || !matches!(ctl.state.as_ref(), Some(RecordingState::Idle))
        || ctl.reviewing || ctl.awaiting_return || ctl.review_elsewhere
        || ctl.manual_ticket.is_some() || ctl.can_revoke || ctl.recent.is_some()
    { return None; }
    match read()? {
        (RecordingState::Idle, Err(reason)) => Some(reason),
        _ => None,
    }
}

/// A failed backend can explain the idle card even when no Review row is
/// authorized. It never creates an action or changes the existing review gate.
pub(in crate::bigpicture) fn recording_property_idle_backend(
    current: bool, saving: bool, ctl: &RecordingControlSnapshot, failure: Option<&'static str>,
) -> (Option<&'static str>, bool) {
    let idle = current && matches!(ctl.state.as_ref(), Some(RecordingState::Idle));
    let failure = failure.filter(|_| idle && !saving && !ctl.reviewing
        && !ctl.awaiting_return && !ctl.review_elsewhere && ctl.manual_ticket.is_none());
    let review_eligible = idle && !saving && ctl.can_review && failure.is_none();
    (failure, review_eligible)
}

/// The same owner/login/launch witness as project_recording_controls is
/// required for both passive reads. A matching app number alone is not proof.
pub(in crate::bigpicture) fn recording_property_scope_target<'a>(
    ui: &'a crate::app::client_lifecycle::RecordingUiLifecycle,
    observed: Option<(u64, AppId, u64)>, login: u64, app_id: Option<AppId>,
) -> Option<&'a recording::RecordingScope> {
    let launch = observed.filter(|&(owner, _, _)| ui.matches_session(owner, login, observed));
    ui.target(launch).filter(|scope| app_id == Some(scope.app_id))
}

pub(in crate::bigpicture) fn try_recording_property_snapshot(app: &SteamApp)
    -> Option<(RecordingMode, u16, RecordingControlSnapshot, RecordingPropertyReadback)>
{
    recording_property_try_observe(RecordingManager::try_global(), |manager| {
        let config = manager.config();
        let ctl = project_recording_controls(app, RecordingSurface::Settings, manager, true)?;
        // Both reads remain passive and are bound to this exact projected target.
        let target = (!app.recording_private_surface() && !app.demo && !app.exiting)
            .then(|| recording_property_scope_target(&app.recording_ui, recording_identity(app),
                app.state.launch_epoch, ctl.app_id)).flatten();
        let source = target.and_then(|scope| manager.scope_capability_readback(scope));
        let backend_unavailable = target.and_then(|scope| recording_property_backend_failure(
            config.mode, &ctl, scope, manager.running_scope().as_ref(),
            || manager.try_qam_readback(scope),
        ));
        Some((config.mode, config.buffer_minutes, ctl, RecordingPropertyReadback { source, backend_unavailable }))
    }).flatten()
}

/// Read-only presentation, not a grant. Only a current observed master Off
/// is decisive without the independent per-game preference/runtime receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) enum RecordingPropertyPresentation {
    MasterOff,
    Unavailable,
    GamePolicy,
}

pub(in crate::bigpicture) fn recording_property_presentation(
    master: Option<RecordingMode>,
    snapshot_available: bool,
    policy: Option<Result<GameRecordingPolicy, &'static str>>,
) -> RecordingPropertyPresentation {
    match master {
        Some(RecordingMode::Off) => RecordingPropertyPresentation::MasterOff,
        Some(_) if snapshot_available && policy.is_some_and(|policy| policy.is_ok()) =>
            RecordingPropertyPresentation::GamePolicy,
        _ => RecordingPropertyPresentation::Unavailable,
    }
}

/// A master-Off card may disclose an independently observed saved override,
/// without changing its effective disabled face or offering a mutation.
pub(in crate::bigpicture) fn recording_property_off_saved_choice(
    master_off: bool,
    observed: Option<Result<GameRecordingPolicy, &'static str>>,
) -> Option<GameRecordingPolicy> {
    if !master_off { return None; }
    observed.and_then(Result::ok).filter(|choice| *choice != GameRecordingPolicy::Inherit)
}

/// Only the current game's own pending/terminal feedback belongs in its
/// disabled card. The master ceiling still owns all authorization actions.
pub(in crate::bigpicture) fn recording_property_off_feedback(
    master_off: bool,
    same_game: bool,
    state: Option<&RecordingState>,
    recent: Option<RecentRecordingState>,
) -> Option<RecentRecordingState> {
    recording_property_feedback(master_off && same_game, state, recent)
}

/// A disabled dropdown stays explanatory. Append only a known real saved
/// override; absent/corrupt cache data is not an extra "Unavailable" row.
pub(in crate::bigpicture) fn recording_property_card_cue(
    base: &str,
    saved: Option<(&str, &str)>,
) -> String {
    match saved {
        Some((label, value)) => format!("{base}\n{label}: {value}"),
        None => base.to_owned(),
    }
}

pub(in crate::bigpicture) fn recording_policy_option_label(choice: GameRecordingPolicy) -> &'static str {
    match choice {
        GameRecordingPolicy::Inherit => i18n::t!("Use global settings"),
        GameRecordingPolicy::Disabled => i18n::t!("Off"),
        GameRecordingPolicy::RequestManual => i18n::t!("Manual recording"),
        GameRecordingPolicy::RequestBackground => i18n::t!("Background recording"),
    }
}

pub(in crate::bigpicture) fn recording_mode_short_label(mode: RecordingMode) -> &'static str {
    match mode {
        RecordingMode::Off => i18n::t!("Off"),
        RecordingMode::Manual => i18n::t!("Manual"),
        RecordingMode::Background => i18n::t!("Background"),
    }
}

/// Read-only Default/Custom detail for the per-game recording policy card.
/// Master Off stays disabled and only surfaces a known saved override.
pub(in crate::bigpicture) fn recording_property_policy_detail(
    presentation: RecordingPropertyPresentation,
    global_mode: RecordingMode,
    policy: Option<Result<GameRecordingPolicy, &'static str>>,
) -> Option<(&'static str, String)> {
    match presentation {
        RecordingPropertyPresentation::MasterOff => recording_property_off_saved_choice(true, policy)
            .map(|choice| (
                i18n::t!("Saved recording preference"),
                format!("{} · {}", i18n::t!("Custom"), recording_policy_option_label(choice)),
            )),
        RecordingPropertyPresentation::Unavailable => None,
        RecordingPropertyPresentation::GamePolicy => match policy {
            Some(Ok(GameRecordingPolicy::Inherit)) => Some((
                i18n::t!("Recording mode"),
                format!("{} · {}", i18n::t!("Default"), recording_mode_short_label(global_mode)),
            )),
            Some(Ok(custom)) => {
                let effective = super::property_input::recording_preference_readout(global_mode, Ok(custom)).effective;
                Some((
                    i18n::t!("Recording mode"),
                    format!("{} · {}", i18n::t!("Custom"), recording_mode_short_label(effective)),
                ))
            }
            _ => None,
        },
    }
}

pub(in crate::bigpicture) fn recording_property_hotkey_info(
    app: &SteamApp,
    viewer: Option<u64>,
    mode: RecordingMode,
) -> Option<(String, String)> {
    super::SettingsPageLayout::recording_property_hotkey_info(app, viewer, mode)
}

pub(in crate::bigpicture) fn recording_property_recent_shortcut(
    app: &SteamApp,
    viewer: Option<u64>,
) -> Option<String> {
    super::SettingsPageLayout::recording_property_recent_shortcut(app, viewer)
}
/// Internal no-action projection only. A busy pane never displays Off/Idle
/// or any of these absent values as a recording observation.
pub(in crate::bigpicture) fn recording_property_unknown() -> RecordingControlSnapshot {
    RecordingControlSnapshot { mode: RecordingMode::Off, state: None, reviewing: false,
        awaiting_return: false, review_elsewhere: false, can_review: false, can_save: false,
        sealed_ticket: None, manual_ticket: None, savable_ms: None, recent: None,
        can_revoke: false, elapsed: 0, app_id: None }
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct RecordingPropertyAvailability {
    scope: Id,
    frame: u64,
    available: bool,
    blocked_frame: bool,
    wait_pointer_up: bool,
}

impl RecordingPropertyAvailability {
    pub(in crate::bigpicture) fn observe(prior: Option<Self>, scope: Id, frame: u64,
        available: bool, pointer_active: bool) -> (Self, bool)
    {
        let adjacent=prior.filter(|old| old.scope==scope && frame>=old.frame && frame-old.frame<=1);
        let changed=adjacent.is_none_or(|old| old.available!=available);
        // Clearing wait_pointer_up on a neutral observation must not make
        // another paint in this same logical frame a fresh input witness.
        let draining=prior.is_some_and(|old| old.wait_pointer_up);
        let blocked_frame=!available || changed || draining || adjacent.is_some_and(|old|
            old.frame==frame && old.blocked_frame);
        let held=draining || (blocked_frame && pointer_active);
        let ready=available && !blocked_frame && !held;
        // The neutral release frame itself never re-arms the old contact.
        let wait_pointer_up=held && pointer_active;
        (Self {scope,frame,available,blocked_frame,wait_pointer_up},ready)
    }
}

/// Only an already observed policy cache may supply a passive property row.
/// Cold or contended is distinct from a stored Inherit or stored error.
pub(in crate::bigpicture) fn try_recording_property_policy(owner: Option<u64>, app: AppId)
    -> Option<Result<GameRecordingPolicy, &'static str>>
{
    try_recording_property_entry(owner, app).map(|row| row.map(crate::bigpicture::GameRecordingEntry::mode))
}
pub(in crate::bigpicture) fn try_recording_property_entry(owner: Option<u64>, app: AppId)
    -> Option<Result<crate::bigpicture::GameRecordingEntry, &'static str>>
{
    let Some(owner)=owner.filter(|owner|*owner!=0 && app!=0) else {
        return Some(Err("Recording account unavailable"));
    };
    let cache=GAME_RECORDING_POLICIES.get()?.try_lock().ok()?;
    Some(match cache.get(&owner)? {
        Ok(values)=>Ok(values.get(&app).copied().unwrap_or_default()),
        Err(reason)=>Err(*reason),
    })
}

/// The only allowed cold-policy read is after a successful explicit native
/// Manage Game Recording navigation. Its original direct B-return page and
/// login generations are the sole context that may publish a result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct RecordingPolicyWarmKey {
    pub owner:u64, pub login:u64, pub account_epoch:u64, pub app:AppId,
    pub depth:usize, pub return_visit:u64, pub viewport:egui::ViewportId,
}

type PolicyWarmResult=Result<GameRecordingPolicies,&'static str>;
// Viewport IDs (including ROOT) repeat in independent egui contexts. One
// tiny context-local receipt identifies the actual successful Manage; it
// neither keeps a Context alive nor gives a passive paint any authority.
fn policy_warm_surface_id(viewport:egui::ViewportId)->Id {
    Id::unique(("recording-policy-warm-surface",viewport))
}
struct PolicyWarmPending {
    key:RecordingPolicyWarmKey,
    serial:u64,
    retry_error:Option<&'static str>,
    surface:std::sync::Arc<()>,
    deadline:Instant,
    receiver:mpsc::Receiver<PolicyWarmResult>,
    result:Option<PolicyWarmResult>,
    returned_frame:Option<u64>,
    retired:bool,
}
impl PolicyWarmPending {
    #[cfg(test)]
    fn observe(&mut self, current:Option<RecordingPolicyWarmKey>, frame:u64,
        direct_return:bool, now:Instant)
    {
        self.retired |= !policy_warm_return_current(self.key,self.deadline,self.returned_frame,
            current,frame,direct_return,now);
        self.returned_frame=Some(frame);
    }
    // Each viewport has its own frame clock. A paint from another viewport
    // is not a departure from this opener, nor proof of its direct return.
    fn owns_surface(&self, viewport:egui::ViewportId, surface:Option<&std::sync::Arc<()>>)->bool {
        viewport==self.key.viewport && surface.is_some_and(|local|std::sync::Arc::ptr_eq(local,&self.surface))
    }
    #[cfg(test)]
    fn poll_from_viewport(&mut self, viewport:egui::ViewportId, surface:Option<&std::sync::Arc<()>>,
        current:Option<RecordingPolicyWarmKey>, frame:u64, direct_return:bool, now:Instant)->bool
    {
        if !self.owns_surface(viewport,surface) {return false;}
        self.observe(current,frame,direct_return,now);
        self.collect()
    }
    fn collect(&mut self)->bool {
        if self.result.is_none() {
            match self.receiver.try_recv() {
                Ok(result)=>self.result=Some(result),
                Err(mpsc::TryRecvError::Empty)=>return false,
                Err(mpsc::TryRecvError::Disconnected)=>self.result=Some(Err("Capture settings unavailable")),
            }
        }
        true
    }
}
// A successful navigation leaves one context-local, time-bounded receipt even
// if the global slot or cache is momentarily busy. Only the newest serial is
// eligible globally; older contexts cannot queue a second successor or replay.
#[derive(Clone)]
struct PolicyWarmRequest {
    key:RecordingPolicyWarmKey,
    serial:u64,
    surface:std::sync::Arc<()>,
    deadline:Instant,
    returned_frame:Option<u64>,
    retired:bool,
}
impl PolicyWarmRequest {
    fn new(key:RecordingPolicyWarmKey,serial:u64,now:Instant)->Self {
        Self {key,serial,surface:std::sync::Arc::new(()),deadline:now+Duration::from_secs(15),
            returned_frame:None,retired:false}
    }
    fn observe(&mut self,current:Option<RecordingPolicyWarmKey>,frame:u64,direct_return:bool,now:Instant) {
        self.retired |= !policy_warm_return_current(self.key,self.deadline,self.returned_frame,
            current,frame,direct_return,now);
        self.returned_frame=Some(frame);
    }
}
fn policy_warm_return_current(key:RecordingPolicyWarmKey,deadline:Instant,last:Option<u64>,
    current:Option<RecordingPolicyWarmKey>,frame:u64,direct_return:bool,now:Instant)->bool
{
    current==Some(key) && now<deadline && last.map_or(direct_return,|last|frame>=last && frame-last<=1)
}

#[derive(Default)]
struct PolicyWarmSlot {
    active:Option<PolicyWarmPending>,
    claimed:u64,
}
impl PolicyWarmSlot {
    // Called only from the explicit navigation or its exact observed return.
    // Reap even a retired worker only after its channel resolves. A contended
    // cache retains the receipt (or completed result), not another thread.
    fn advance(&mut self,request:&PolicyWarmRequest,now:Instant,
        newest:impl Fn()->u64,
        cache:&Mutex<std::collections::BTreeMap<u64,PolicyWarmResult>>,
        spawn:impl FnOnce(RecordingPolicyWarmKey)->Option<mpsc::Receiver<PolicyWarmResult>>)
    {
        if let Some(active)=self.active.as_mut() {
            let same=active.serial==request.serial && active.key==request.key
                && active.owns_surface(request.key.viewport,Some(&request.surface));
            active.retired |= active.serial!=newest() || now>=active.deadline;
            if same {
                active.retired |= request.retired;
                active.returned_frame=request.returned_frame;
            }
            if active.collect() {
                if active.retired || active.serial!=newest() {
                    self.active=None;
                } else if same && request.returned_frame.is_some() {
                    let serial=active.serial;
                    if publish_policy_warm_if(cache,active,||serial==newest()) {self.active=None;}
                }
            }
            if self.active.is_some(){return;}
        }
        if request.retired || now>=request.deadline || request.serial!=newest()
            || request.serial<=self.claimed {return;}
        let retry_error= {
            let Ok(policies)=cache.try_lock() else{return;};
            match policies.get(&request.key.owner) {
                Some(Ok(_))=>{self.claimed=request.serial;return;}
                Some(Err(reason))=>Some(*reason),
                None=>None,
            }
        };
        // Never retry a failed/disconnected worker automatically. Another
        // successful Manage produces a new serial, even for the same owner/app.
        if request.serial!=newest(){return;}
        self.claimed=request.serial;
        if let Some(receiver)=spawn(request.key) {
            self.active=Some(PolicyWarmPending{key:request.key,serial:request.serial,retry_error,
                surface:request.surface.clone(),deadline:request.deadline,receiver,result:None,
                returned_frame:request.returned_frame,retired:false});
        }
    }
}
static POLICY_WARM:OnceLock<Mutex<PolicyWarmSlot>>=OnceLock::new();
static POLICY_WARM_SERIAL:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
fn newest_policy_warm()->u64 {
    POLICY_WARM_SERIAL.load(std::sync::atomic::Ordering::SeqCst)
}
fn spawn_policy_warm(key:RecordingPolicyWarmKey,ctx:&egui::Context)->Option<mpsc::Receiver<PolicyWarmResult>> {
    let (tx,receiver)=mpsc::sync_channel(1);
    let repaint=ctx.clone();
    std::thread::Builder::new().name("recording-policy-readback".into()).spawn(move||{
        // Existing read-only parser, without a registry/recording lock. No
        // manager init, capture grant, or stored-value write.
        let result=read_game_recording_policy(key.owner);
        let _=tx.try_send(result);
        repaint.request_repaint_of(key.viewport);
    }).ok()?;
    Some(receiver)
}

pub(in crate::bigpicture) fn start_recording_policy_warm(key:RecordingPolicyWarmKey,ctx:&egui::Context) {
    if key.owner==0 || key.login==0 || key.app==0 || key.viewport!=ctx.viewport_id(){return;}
    let serial=POLICY_WARM_SERIAL.fetch_add(1,std::sync::atomic::Ordering::SeqCst).wrapping_add(1);
    let now=Instant::now();
    let request=PolicyWarmRequest::new(key,serial,now);
    // Store authority before any try_lock; no ctx calls under data_mut.
    let id=policy_warm_surface_id(key.viewport);
    ctx.data_mut(|d|d.insert_temp(id,request.clone()));
    let cache=game_recording_policy_cache();
    let Ok(mut slot)=POLICY_WARM.get_or_init(Default::default).try_lock() else{return;};
    slot.advance(&request,now,newest_policy_warm,cache,|key|spawn_policy_warm(key,ctx));
}

#[cfg(test)]
fn publish_policy_warm(cache:&Mutex<std::collections::BTreeMap<u64,PolicyWarmResult>>,
    pending:&mut PolicyWarmPending)->bool
{
    publish_policy_warm_if(cache,pending,||true)
}
fn publish_policy_warm_if(cache:&Mutex<std::collections::BTreeMap<u64,PolicyWarmResult>>,
    pending:&mut PolicyWarmPending,current:impl FnOnce()->bool)->bool
{
    if pending.retired{return true;}
    let Ok(mut policies)=cache.try_lock() else{return false;};
    if !current(){return true;}
    // Only the exact cached error observed on a fresh explicit retry may be
    // replaced. A newer successful snapshot or CAS always wins over disk.
    let admissible=match (policies.get(&pending.key.owner),pending.retry_error) {
        (None,None)=>true,
        (Some(Err(current)),Some(expected))=>*current==expected,
        _=>false,
    };
    if !admissible{return true;}
    if let Some(result)=pending.result.take(){
        policies.insert(pending.key.owner,result);
        true
    } else {false}
}

/// Only called by the real recording Properties body, never by the worker.
/// A passive paint cannot synthesize another request, including after an Err.
pub(in crate::bigpicture) fn poll_recording_policy_warm(ctx:&egui::Context,
    current:Option<RecordingPolicyWarmKey>,frame:u64,direct_return:bool) {
    let viewport=ctx.viewport_id();
    let id=policy_warm_surface_id(viewport);
    let now=Instant::now();
    let Some(request)=ctx.data_mut(|d| {
        let mut request=d.get_temp::<PolicyWarmRequest>(id)?;
        request.observe(current,frame,direct_return,now);
        d.insert_temp(id,request.clone());
        Some(request)
    }) else{return;};
    let Some(cache)=GAME_RECORDING_POLICIES.get() else{return;};
    let Some(slot)=POLICY_WARM.get() else{return;};
    let Ok(mut slot)=slot.try_lock() else{return;};
    slot.advance(&request,now,newest_policy_warm,cache,|key|spawn_policy_warm(key,ctx));
}

/// Per-game equivalent of the manager's non-Off mode-change preflight.
/// A pending save in another game must not lock this game's preferences.
/// This is only an offer filter; the manager still validates the actual choice.
pub(in crate::bigpicture) fn recording_property_policy_hold(
    game: AppId, launched_game: Option<AppId>, ctl: &RecordingControlSnapshot,
) -> Option<&'static str> {
    if game == 0 || launched_game != Some(game) || ctl.app_id != Some(game) { return None; }
    if ctl.manual_ticket.is_some() { return Some("Manual recording stopped. Save or discard this recording."); }
    if matches!(ctl.state.as_ref(), Some(RecordingState::Saving)) {
        return Some("Wait for the manual recording to finish saving");
    }
    (ctl.recent == Some(RecentRecordingState::Saving)).then_some("Replay save is busy")
}

pub(in crate::bigpicture) fn recording_property_policy_offered(
    initial: GameRecordingPolicy, next: GameRecordingPolicy, hold: Option<&str>,
) -> bool {
    // Keep both the current stored choice and the deliberate hard Off escape.
    hold.is_none() || next == initial || next == GameRecordingPolicy::Disabled
}

/// A newer, same-game save has priority over a previous terminal receipt.
/// In particular a disk-full failure is not a destination report for another game.
pub(in crate::bigpicture) fn recording_property_feedback(
    current: bool, state: Option<&RecordingState>, recent: Option<RecentRecordingState>,
) -> Option<RecentRecordingState> {
    if !current { return None; }
    if matches!(state, Some(RecordingState::Saving)) { Some(RecentRecordingState::Saving) }
    else { recent }
}

/// A Settings re-entry terminal can outlive a capture authorization. Only the
/// current lifecycle receipt may describe a newly observed live capture.
/// Busy saves are real admitted jobs, including those with a retired notice.
/// An eligible, stopped manual segment is current work, even when a
/// previously completed Settings-only receipt survived reauthorization.
pub(in crate::bigpicture) fn recording_property_closed_manual_tail(
    current: bool, ctl: &RecordingControlSnapshot,
    source: Option<RecordingCapabilityReadback>, saving: bool,
) -> bool {
    current && !saving && ctl.mode == RecordingMode::Manual
        && ctl.manual_ticket.is_some_and(|ticket| ticket != 0)
        && !ctl.reviewing && !ctl.awaiting_return && !ctl.review_elsewhere && !ctl.can_revoke
        && source.is_none_or(|readback| matches!(readback.phase, RecordingReadbackPhase::Idle))
        && !matches!(ctl.state.as_ref(), Some(RecordingState::Recording { .. } | RecordingState::Saving))
}

/// Keep a current manual tail or the master-Off ceiling as primary copy.
/// A current terminal failure remains visible, rather than becoming a
/// misleading current-session status or disappearing.
pub(in crate::bigpicture) fn recording_property_card_status(
    reason: &str, save_label: Option<&str>, retain_primary: bool,
) -> String {
    match save_label {
        Some(label) if retain_primary && label != reason => format!("{reason}\n{label}"),
        Some(label) => label.to_owned(),
        None => reason.to_owned(),
    }
}

pub(in crate::bigpicture) fn recording_property_receipt(
    state: Option<&RecordingState>,
    source: Option<RecordingCapabilityReadback>,
    recent: Option<RecentRecordingState>,
    reentry: Option<RecentRecordingState>,
    manual_tail: bool,
) -> Option<RecentRecordingState> {
    if reentry == Some(RecentRecordingState::Saving) {
        return reentry;
    }
    let current_capture = match source {
        Some(readback) => !matches!(readback.phase, RecordingReadbackPhase::Idle),
        None => matches!(state, Some(RecordingState::Recording { .. } | RecordingState::Saving)),
    };
    recent.or(reentry.filter(|_| !current_capture && !manual_tail))
}

/// Shared status for Settings and Properties. A coarse Recording state does
/// not prove the approved stream started. Sanitize the source's failure.
pub(in crate::bigpicture) fn recording_live_label(source: Option<RecordingCapabilityReadback>) -> Option<&'static str> {
    Some(match source?.phase {
        RecordingReadbackPhase::Starting => i18n::t!("Waiting for the approved game stream"),
        RecordingReadbackPhase::RebuildingGameAudio => i18n::t!("Rebuilding game audio. Saving needs a new complete 30-second window."),
        RecordingReadbackPhase::Healthy { .. } => i18n::t!("Recording"),
        RecordingReadbackPhase::Stopping => i18n::t!("Recording is busy"),
        RecordingReadbackPhase::Failed { reason } => recording::capture_unavailable_label(reason),
        RecordingReadbackPhase::Idle => return None,
    })
}

pub(in crate::bigpicture) fn recording_storage_issue(
    state: Option<RecentRecordingState>, safe_capture_label: Option<&str>,
) -> bool {
    use crate::app::client_lifecycle::RecordingSaveFailure::*;
    let reasons = [StorageLimit, DestinationFull, FilesystemQuota];
    matches!(state, Some(RecentRecordingState::Failed { reason }) if reasons.contains(&reason))
        || safe_capture_label.is_some_and(|label| reasons.iter().any(|reason| reason.message() == label))
}

/// The chord still runs in the uncovered game. Only the same source's
/// healthy readback with a nonempty closed window can advertise it.
pub(in crate::bigpicture) fn recording_replay_instruction(
    target: Option<AppId>,
    mode: RecordingMode,
    state: Option<&RecordingState>,
    source: Option<RecordingCapabilityReadback>,
    recent: Option<RecentRecordingState>,
) -> Option<(&'static str, &'static str)> {
    let game = target?;
    (mode == RecordingMode::Background
        && matches!(state, Some(RecordingState::Recording { app_id: Some(id), .. }) if *id == game)
        && source.is_some_and(|readback| matches!(readback.phase, RecordingReadbackPhase::Healthy { .. })
            && readback.sealed_replay_ms.is_some_and(|ms| ms > 0))
        && !matches!(recent, Some(RecentRecordingState::Saving))
        && !recording_storage_issue(recent, None))
        .then(|| (
            i18n::t!("Save up to 30 seconds of available footage"),
            i18n::t!("Return to the game and press Guide + Select to save a clip."),
        ))
}

/// Properties only: report the current observed closed window, bounded by
/// the existing 30-second replay limit. The generic Settings hint still
/// describes the maximum, not a live estimate. No save or permission is
/// granted by this readback; the game shortcut must revalidate its source.
pub(in crate::bigpicture) fn recording_replay_instruction_with_shortcut(
    target: Option<AppId>,
    mode: RecordingMode,
    state: Option<&RecordingState>,
    source: Option<RecordingCapabilityReadback>,
    recent: Option<RecentRecordingState>,
    custom_shortcut: Option<&str>,
) -> Option<(String, String)> {
    let (_, base) = recording_replay_instruction(target, mode, state, source, recent)?;
    let ms = source?.sealed_replay_ms?.min(30_000);
    // The shared admission above rejects zero, stale/unhealthy source,
    // wrong game, busy save and known storage failure before formatting.
    // Keep sub-second precision without rounding past the readback.
    let label = if ms == 30_000 {
        i18n::t!("Save last 30 seconds").to_owned()
    } else {
        let seconds = recording::saved_clip_seconds(ms);
        i18n::t!("Save last {seconds}s", seconds = seconds).to_owned()
    };
    let detail = match custom_shortcut.filter(|s| !s.is_empty()) {
        Some(shortcut) => format!("{base} ({shortcut})"),
        None => base.to_owned(),
    };
    Some((label, detail))
}

/// Preferences still use their original account/visit/policy CAS. Language
/// is presentation provenance, not permission: an old painted choice must
/// not send a confirmation after either language changes.
pub(in crate::bigpicture) fn recording_property_presentation_scope(
    scope: Id,
    ui_locale: &str,
    game_language: &str,
) -> Id {
    scope.with((ui_locale, game_language))
}

/// Re-derive the same presentation key before applying an action. The raw
/// account/visit key and the localized key are deliberately different.
pub(in crate::bigpicture) fn recording_property_presentation_is_current(
    shown: Option<Id>,
    live: Option<Id>,
    ui_locale: &str,
    game_language: &str,
) -> bool {
    shown.is_some()
        && shown == live.map(|scope| recording_property_presentation_scope(scope, ui_locale, game_language))
}

/// Keep the opener's page provenance separate from the changing choice.
/// Only that page may get focus back when the old picker is retired.
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct RecordingPropertyPickerWitness {
    opener: Id,
    shown: Id,
}

impl RecordingPropertyPickerWitness {
    pub(in crate::bigpicture) fn new(opener: Id, shown: Id) -> Self {
        Self { opener, shown }
    }

    pub(in crate::bigpicture) fn owns_opener(self, current: Option<Id>) -> bool {
        current == Some(self.opener)
    }

    pub(in crate::bigpicture) fn is_current(self, opener: Option<Id>, shown: Option<Id>) -> bool {
        self.owns_opener(opener) && shown == Some(self.shown)
    }
}

/// Only the fully painted parent body can supply a scroll extent. The
/// picker paints no body, so its height cannot replace the parent's extent.
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct RecordingPropertyPickerParent {
    geometry: Id,
    frame: u64,
    pub extent: f32,
    pub offset: f32,
}

impl RecordingPropertyPickerParent {
    pub(in crate::bigpicture) fn new(geometry: Id, frame: u64, extent: f32,
        viewport_height: f32, offset: f32) -> Option<Self>
    {
        if !extent.is_finite() || !viewport_height.is_finite() || viewport_height <= 0.0
            || extent < viewport_height || !offset.is_finite()
        {
            return None;
        }
        let offset = offset.clamp(0.0, extent - viewport_height);
        Some(Self { geometry, frame, extent, offset })
    }

    pub(in crate::bigpicture) fn reobserve(self, geometry: Option<Id>, frame: u64) -> Option<Self> {
        (geometry == Some(self.geometry)
            && frame.checked_sub(self.frame).is_some_and(|age| age <= 1))
            .then_some(Self { frame, ..self })
    }
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) enum PropertyRetentionAction {
    Shorter = -1,
    Longer = 1,
    Inherit = 0,
    KeepCurrent = 2,
}

impl PropertyRetentionAction {
    pub(in crate::bigpicture) const ALL: [Self; 4] =
        [Self::Shorter, Self::Longer, Self::Inherit, Self::KeepCurrent];

    pub(in crate::bigpicture) fn slot(self) -> usize {
        (self as i8 + 1) as usize
    }

    /// Outer None omits a no-op row; inner None restores inheritance.
    /// Keeping the painted value is an explicit transition, not a slider step.
    pub(in crate::bigpicture) fn target(self, shown: u16, saved: Option<u16>) -> Option<Option<u16>> {
        match self {
            Self::Inherit => saved.map(|_| None),
            Self::KeepCurrent => saved.is_none().then_some(Some(shown)),
            Self::Shorter | Self::Longer => {
                let n = super::step_recording_buffer_minutes(shown, self as i32);
                (n != shown).then_some(Some(n))
            }
        }
    }
}

/// The manager's saved setting governs the next background authorization.
/// This is not available history, a live grant, or the 30-second shortcut.
pub(in crate::bigpicture) fn recording_property_replay_retention(
    effective: RecordingMode,
    saved_minutes: u16,
) -> Option<u16> {
    use crate::bigpicture::system::recording::{MAX_BUFFER_MINUTES, MIN_BUFFER_MINUTES};
    (effective == RecordingMode::Background)
        .then(|| saved_minutes.clamp(MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES))
}

pub(in crate::bigpicture) fn recording_property_stack(
    label: f32, description: f32, value: f32, label_lane: f32, value_lane: f32,
) -> bool {
    label > label_lane || description > label_lane || value > value_lane
}

/// Paint Existing-profile policy readback below the original focusable face.
/// The passive area is measured even when scrolled out, and never owns input.
pub(in crate::bigpicture) fn paint_recording_property_existing_cue(
    painter: &egui::Painter,
    face: egui::Rect,
    clip: egui::Rect,
    cue: &str,
    font: egui::FontId,
    scale: f32,
    ink: egui::Color32,
) -> f32 {
    let pad = (14.0 * scale).min((face.width() - 1.0).max(0.0) * 0.5);
    let galley = super::property_input::recording_wrapped_galley(
        painter, cue, font, face.width() - 2.0 * pad,
    );
    let text_top = face.bottom() + 4.0 * scale;
    let bottom = text_top + galley.size().y + 6.0 * scale;
    let passive = egui::Rect::from_min_max(
        egui::pos2(face.left(), face.bottom()),
        egui::pos2(face.right(), bottom),
    );
    let visible = passive.intersect(clip).intersect(painter.clip_rect());
    if visible.is_positive() {
        let p = painter.with_clip_rect(visible);
        crate::bigpicture::paint::line_galley(
            &p, egui::pos2(face.left() + pad, text_top),
            egui::Align2::LEFT_TOP, cue, galley, ink,
        );
    }
    bottom
}

/// Instructions and failure reasons must fit the actual native card.
pub(in crate::bigpicture) struct RecordingPropertyInfoLayout {
    pub label: std::sync::Arc<egui::Galley>,
    pub value: std::sync::Arc<egui::Galley>,
    pub stacked: bool,
    pub pad: f32,
    pub line_gap: f32,
    pub height: f32,
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn recording_property_info_layout(
    painter: &egui::Painter,
    label: &str,
    value: &str,
    label_font: egui::FontId,
    value_font: egui::FontId,
    width: f32,
    minimum_height: f32,
    scale: f32,
    inset: f32,
) -> RecordingPropertyInfoLayout {
    use super::property_input::recording_wrapped_galley;
    let pad = inset.clamp(0.0, (width - 1.0).max(0.0) * 0.5);
    let inner = (width - 2.0 * pad).max(1.0);
    let label_width = painter.layout_no_wrap(label.to_owned(), label_font.clone(), egui::Color32::WHITE).size().x;
    let value_width = painter.layout_no_wrap(value.to_owned(), value_font.clone(), egui::Color32::WHITE).size().x;
    let value_lane = value_width.min(inner * 0.55).max(1.0);
    let label_lane = (inner - value_lane - 12.0 * scale).max(1.0);
    let stacked = recording_property_stack(label_width, 0.0, value_width, label_lane, value_lane);
    let label = recording_wrapped_galley(painter, label, label_font, if stacked { inner } else { label_lane });
    let value = recording_wrapped_galley(painter, value, value_font, if stacked { inner } else { value_lane });
    let line_gap = 4.0 * scale;
    let content = if stacked {
        label.size().y + line_gap + value.size().y
    } else {
        label.size().y.max(value.size().y)
    };
    let height = minimum_height.max(content + 20.0 * scale);
    RecordingPropertyInfoLayout { label, value, stacked, pad, line_gap, height }
}

/// The recording properties must never route a press from a provisional
/// pass or replay that frame's input during egui's layout rerun.
pub(in crate::bigpicture) fn recording_property_input_pass(ctx: &egui::Context) -> bool {
    ctx.current_pass_index() == 0 && !ctx.will_discard()
}

/// Focus returns only to the current live page. A revoked/unavailable
/// selector cannot receive the canceled pick's old confirm.
pub(in crate::bigpicture) fn recording_property_exit_focus(
    view_clear: bool, policy_ready: bool, policy: Id, settings: Id,
) -> Option<Id> {
    view_clear.then_some(if policy_ready {policy} else {settings})
}

/// Reconcile stale focus on controls whose availability depends on the latest
/// recording state (e.g. after returning from Manage Game Recording).
pub(in crate::bigpicture) fn recording_property_stale_focus_target(
    current: Option<Id>,
    view_clear: bool,
    policy_ready: bool,
    media_available: bool,
    policy_id: Id,
    settings_id: Id,
    media_id: Id,
) -> Option<Option<Id>> {
    let stale_policy = !policy_ready && current == Some(policy_id);
    let stale_media = !media_available && current == Some(media_id);
    (stale_policy || stale_media)
        .then(|| recording_property_exit_focus(view_clear, policy_ready, policy_id, settings_id))
}

/// Actual row geometry for narrow or magnified recording action labels.
/// The ordinary inline face keeps its known reference placement. A stacked
/// action uses the same complete row as its existing consent/press witness.
pub(in crate::bigpicture) struct RecordingPropertyActionLayout {
    pub label: std::sync::Arc<egui::Galley>,
    pub button: std::sync::Arc<egui::Galley>,
    pub stacked: bool,
    pub button_only: bool,
    pub pad: f32,
    pub gap: f32,
    pub button_height: f32,
    pub content_height: f32,
    pub height: f32,
}

pub(in crate::bigpicture) fn recording_property_action_layout(
    painter: &egui::Painter, label: &str, button: &str, font: egui::FontId,
    width: f32, minimum_height: f32, scale: f32,
) -> RecordingPropertyActionLayout {
    use super::property_input::recording_wrapped_galley;
    let pad=(12.0*scale).min(width*0.08);
    let inner=(width-2.0*pad).max(1.0);
    let label_width=painter.layout_no_wrap(label.to_owned(),font.clone(),egui::Color32::WHITE).size().x;
    let button_width=painter.layout_no_wrap(button.to_owned(),font.clone(),egui::Color32::WHITE).size().x;
    let inline_button=(button_width+32.0*scale).clamp(140.0*scale,260.0*scale).min(inner*0.48);
    let inline_label=(inner-inline_button-12.0*scale).max(1.0);
    let inline_button_text=(inline_button-16.0*scale).max(1.0);
    let stacked=label_width>inline_label || button_width>inline_button_text;
    let button_only=stacked && label==button;
    let label=recording_wrapped_galley(painter,label,font.clone(),if stacked {inner} else {inline_label});
    let button=recording_wrapped_galley(painter,button,font,
        if stacked {(inner-16.0*scale).max(1.0)} else {inline_button_text});
    let gap=8.0*scale;
    let button_height=(40.0*scale).max(button.size().y+12.0*scale);
    let content_height=if button_only {button_height} else if stacked {
        label.size().y+gap+button_height
    } else {label.size().y.max(button_height)};
    let height=minimum_height.max(content_height+20.0*scale);
    RecordingPropertyActionLayout {label,button,stacked,button_only,pad,gap,button_height,content_height,height}
}

/// The review prepaint lifetime and actual drawn action rows use the same
/// heights and gap. A partially shown last row can never prove a live review.
pub(in crate::bigpicture) fn recording_property_review_visible(
    left: f32, top: f32, width: f32, heights: &[f32], gap: f32,
    clip: egui::Rect, ui_clip: egui::Rect,
) -> bool {
    let mut y=top;
    for &height in heights {
        let row=egui::Rect::from_min_size(egui::pos2(left,y),egui::vec2(width,height));
        if row.is_finite() && row.is_positive() && clip.contains_rect(row) && ui_clip.contains_rect(row) {
            return true;
        }
        y+=height+gap;
    }
    false
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::bigpicture) enum RecordingPropertyRow {
    Review, ReviewCancel, Audio, Confirm, AwaitingCancel, Save, Discard, Revoke,
}

impl RecordingPropertyRow {
    const ALL: [Self; 8] = [
        Self::Review, Self::ReviewCancel, Self::Audio, Self::Confirm,
        Self::AwaitingCancel, Self::Save, Self::Discard, Self::Revoke,
    ];

    pub(in crate::bigpicture) fn id(self, app_id: AppId) -> Id {
        let tag = match self {
            Self::Review => "bp-game-recording-review",
            Self::ReviewCancel => "bp-game-recording-review-cancel",
            Self::Audio => "bp-game-recording-audio",
            Self::Confirm => "bp-game-recording-confirm",
            Self::AwaitingCancel => "bp-game-recording-awaiting-cancel",
            Self::Save => "bp-game-recording-save-manual",
            Self::Discard => "bp-game-recording-discard-manual",
            Self::Revoke => "bp-game-recording-revoke",
        };
        Id::unique((tag, app_id))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::bigpicture) enum RecordingPropertyRows {
    None,
    Review,
    Confirm { audio_available: bool, audio: bool },
    AwaitingReturn,
    ManualTicket(u64),
    Revoke,
}

impl RecordingPropertyRows {
    fn contains(self, row: RecordingPropertyRow) -> bool {
        use RecordingPropertyRow as Row;
        match self {
            Self::None => false,
            Self::Review => row == Row::Review,
            Self::Confirm { audio_available, .. } =>
                matches!(row, Row::ReviewCancel | Row::Confirm) || audio_available && row == Row::Audio,
            Self::AwaitingReturn => row == Row::AwaitingCancel,
            Self::ManualTicket(_) => matches!(row, Row::Save | Row::Discard),
            Self::Revoke => row == Row::Revoke,
        }
    }

    // A deliberate audio toggle changes what Confirm will grant, so its
    // gesture scope changes, but the still-present Audio row keeps focus.
    pub(in crate::bigpicture) fn focus_scope(self, scope: Id) -> Id {
        scope.with(match self {
            Self::Confirm { audio_available, .. } => Self::Confirm { audio_available, audio: false },
            _ => self,
        })
    }

    pub(in crate::bigpicture) fn should_retire(
        self, focus: Option<Id>, app_id: AppId, previous: Option<Id>, current: Option<Id>,
    ) -> bool {
        RecordingPropertyRow::ALL.into_iter().any(|row| {
            focus == Some(row.id(app_id))
                && (!self.contains(row) || current.is_none() || previous != current)
        })
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct RecordingPropertyInput {
    pub current: bool,
    pub manual: bool,
    pub active: bool,
    pub awaiting_return: bool,
    pub confirming: Option<(bool, bool)>,
    pub other_review: bool,
    pub manual_ticket: Option<u64>,
    pub can_revoke: bool,
    pub can_review: bool,
}

impl RecordingPropertyInput {
    pub(in crate::bigpicture) fn rows(self) -> RecordingPropertyRows {
        use RecordingPropertyRows as Rows;
        if !self.current {
            Rows::None
        } else if self.awaiting_return {
            // A confirmed return lease is not a new consent prompt.
            Rows::AwaitingReturn
        } else if let Some((audio_available, audio)) = self.confirming {
            Rows::Confirm { audio_available, audio: audio_available && audio }
        } else if let Some(ticket) = self.manual_ticket.filter(|_| self.manual) {
            Rows::ManualTicket(ticket)
        } else if self.can_revoke && (!self.manual || self.active) {
            Rows::Revoke
        } else if self.can_review && !self.active && !self.other_review {
            Rows::Review
        } else {
            Rows::None
        }
    }
}


/// The Properties discard review is a separate, visit-bound intent.  The
/// first row can never produce a destructive root action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) enum PropertyManualAction {
    Save(u64),
    AskDiscard(u64),
    Revoke,
}

impl PropertyManualAction {
    pub(in crate::bigpicture) fn root(self) -> Option<crate::bigpicture::RecordingUiAction> {
        use crate::bigpicture::RecordingUiAction as Root;
        match self {
            Self::Save(ticket) => Some(Root::SaveManual(ticket)),
            Self::AskDiscard(_) => None,
            Self::Revoke => Some(Root::Revoke),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) struct PropertyDiscardKey {
    pub owner: u64,
    pub login: u64,
    pub launch: crate::app::client_lifecycle::RecordingIdentity,
    pub visit: u64,
    pub focus_epoch: u64,
    pub viewport: egui::ViewportId,
    pub authority: Id,
    pub ticket: u64,
}

impl PropertyDiscardKey {
    pub(in crate::bigpicture) fn app(self) -> AppId { self.launch.1 }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::bigpicture) struct PropertyDiscardReview {
    pub key: PropertyDiscardKey,
    pub opened: u64,
    pub last: u64,
    pub origin_scroll: f32,
    pub parent_extent: f32,
    presented: Option<(u64, Id)>,
    deadline: f64,
}

impl PropertyDiscardReview {
    pub(in crate::bigpicture) fn new(key: PropertyDiscardKey, frame: u64, now: f64,
        origin_scroll: f32, parent_extent: f32) -> Option<Self> {
        (key.owner != 0 && key.login != 0 && key.launch.0 == key.owner
            && key.launch.1 != 0 && key.launch.2 != 0 && key.ticket != 0
            && now.is_finite() && origin_scroll.is_finite() && origin_scroll >= 0.0
            && parent_extent.is_finite() && parent_extent > 0.0)
            .then_some(Self { key, opened: frame, last: frame, origin_scroll, parent_extent,
                presented: None, deadline: now + 10.0 })
    }
    pub(in crate::bigpicture) fn current(self, key: Option<PropertyDiscardKey>,
        frame: u64, now: f64) -> bool {
        key == Some(self.key) && now.is_finite() && now < self.deadline
            && frame.checked_sub(self.last).is_some_and(|gap| gap <= 1)
    }
    pub(in crate::bigpicture) fn row(self, confirm: bool) -> Id {
        self.key.authority.with(("property-manual-discard-review", self.opened, confirm))
    }
    pub(in crate::bigpicture) fn owns(self, focus: Option<Id>) -> bool {
        focus == Some(self.row(false)) || focus == Some(self.row(true))
    }
    pub(in crate::bigpicture) fn ready(self, frame: u64, geometry: Id) -> bool {
        self.presented.is_some_and(|(seen, shown)| frame > seen && shown == geometry)
    }
    pub(in crate::bigpicture) fn observe(&mut self, frame: u64, full: bool,
        neutral: bool, geometry: Id) {
        self.last = frame;
        if !full || self.presented.is_some_and(|(_, shown)| shown != geometry) {
            self.presented = None;
        }
        if full && neutral && frame > self.opened && self.presented.is_none() {
            self.presented = Some((frame, geometry));
        }
    }
    pub(in crate::bigpicture) fn cancel(slot: &mut Option<Self>, key: Option<PropertyDiscardKey>,
        frame: u64, now: f64) -> Option<PropertyDiscardReturn> {
        let review = slot.take()?;
        review.current(key, frame, now).then_some(PropertyDiscardReturn { review, frame })
    }
    pub(in crate::bigpicture) fn confirm(slot: &mut Option<Self>,
        key: Option<PropertyDiscardKey>, frame: u64, now: f64, geometry: Id,
        deliberate: bool) -> Option<crate::bigpicture::RecordingUiAction> {
        let review = (*slot)?;
        if !review.current(key, frame, now) {
            *slot = None;
            return None;
        }
        if !deliberate || !review.ready(frame, geometry) { return None; }
        let ticket = slot.take()?.key.ticket;
        Some(crate::bigpicture::RecordingUiAction::DiscardManual(ticket))
    }
}
pub(in crate::bigpicture) fn property_discard_review_key(ctx: &egui::Context) -> Id {
    Id::unique(("property-manual-discard-review", ctx.viewport_id()))
}
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct PropertyDiscardReturn {
    pub review: PropertyDiscardReview,
    pub frame: u64,
}
impl PropertyDiscardReturn {
    pub(in crate::bigpicture) fn current(self, key: Option<PropertyDiscardKey>, frame: u64) -> bool {
        key == Some(self.review.key) && frame.checked_sub(self.frame).is_some_and(|gap| gap <= 1)
    }
}


pub(in crate::bigpicture) struct PropertyDiscardLayout {
    pub panel: egui::Rect,
    pub warning_rect: egui::Rect,
    pub cancel_rect: egui::Rect,
    pub confirm_rect: egui::Rect,
    pub warning: std::sync::Arc<egui::Galley>,
    pub cancel: std::sync::Arc<egui::Galley>,
    pub confirm: std::sync::Arc<egui::Galley>,
}
impl PropertyDiscardLayout {
    pub(in crate::bigpicture) fn whole(&self, clip: egui::Rect, ui_clip: egui::Rect) -> bool {
        self.panel.is_finite() && self.panel.is_positive()
            && clip.contains_rect(self.panel) && ui_clip.contains_rect(self.panel)
            && [(&self.warning, self.warning_rect), (&self.cancel, self.cancel_rect),
                (&self.confirm, self.confirm_rect)].into_iter().all(|(galley, rect)|
                !galley.elided && galley.size().x <= rect.width()+0.5
                    && galley.size().y <= rect.height()+0.5)
    }
    pub(in crate::bigpicture) fn geometry(&self) -> Id {
        let bits = |r: egui::Rect| (r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits());
        Id::new((bits(self.panel), bits(self.warning_rect), bits(self.cancel_rect), bits(self.confirm_rect)))
    }
}
pub(in crate::bigpicture) fn property_discard_layout(painter: &egui::Painter,
    view: egui::Rect, scale: f32, font: egui::FontId, warning: &str,
    cancel: &str, confirm: &str) -> PropertyDiscardLayout {
    use super::property_input::recording_wrapped_galley;
    let width = (560.0 * scale).min(view.width() - 8.0 * scale).max(1.0);
    let pad = (16.0 * scale).min(width * 0.09);
    let inner = (width - 2.0 * pad).max(1.0);
    let gap = 8.0 * scale;
    let warning = recording_wrapped_galley(painter, warning, font.clone(), inner);
    let cancel = recording_wrapped_galley(painter, cancel, font.clone(), (inner - 2.0*pad).max(1.0));
    let confirm = recording_wrapped_galley(painter, confirm, font, (inner - 2.0*pad).max(1.0));
    let cancel_h = (48.0 * scale).max(cancel.size().y + 2.0*pad);
    let confirm_h = (48.0 * scale).max(confirm.size().y + 2.0*pad);
    let height = 2.0*pad + warning.size().y + 2.0*gap + cancel_h + confirm_h;
    let panel = egui::Rect::from_center_size(view.center(), egui::vec2(width, height));
    let left = panel.left() + pad;
    let warning_rect = egui::Rect::from_min_size(egui::pos2(left, panel.top()+pad),
        egui::vec2(inner, warning.size().y));
    let cancel_rect = egui::Rect::from_min_size(egui::pos2(left, warning_rect.bottom()+gap),
        egui::vec2(inner, cancel_h));
    let confirm_rect = egui::Rect::from_min_size(egui::pos2(left, cancel_rect.bottom()+gap),
        egui::vec2(inner, confirm_h));
    PropertyDiscardLayout { panel, warning_rect, cancel_rect, confirm_rect, warning, cancel, confirm }
}

pub(in crate::bigpicture) fn property_discard_key(app: &SteamApp,
    authority: Option<Id>, ticket: Option<u64>, visit: u64, focus_epoch: u64,
    viewport: egui::ViewportId) -> Option<PropertyDiscardKey> {
    let authority = authority?;
    let launch = crate::bigpicture::recording_identity(app)?;
    let ticket = ticket?;
    let (seal, actual) = app.recording_ui.sealed_manual(Some(launch), Instant::now())?;
    if actual != ticket || !seal.valid() || (seal.account, seal.app_id, seal.session) != launch {
        return None;
    }
    Some(PropertyDiscardKey { owner: launch.0, login: app.state.launch_epoch,
        launch, visit, focus_epoch, viewport, ticket,
        authority: authority.with((seal.account, seal.app_id, seal.session, seal.output.as_str(),
            app.qam_identity_epochs().0)) })
}


/// Called only by ROOT's existing B chain. This consumes a current review
/// without executing a recording action. The body must recheck the full
/// policy/actor/ticket key again before it restores the exact old row.
pub(in crate::bigpicture) fn consume_property_discard_back(
    bp: &mut crate::bigpicture::BigPicture, ctx: &egui::Context, app: &SteamApp, now: f64,
) -> bool {
    use crate::bigpicture::{Page, steam_ui::game_menus::GamePropertiesTab};
    let key = property_discard_review_key(ctx);
    let Some(review) = ctx.data(|d| d.get_temp::<PropertyDiscardReview>(key)) else { return false; };
    let frame = ctx.cumulative_frame_nr();
    let binding = review.key;
    let current = review.current(Some(binding), frame, now)
        && bp.active && bp.is_steam_skin()
        && bp.page() == Page::GameManage(binding.app())
        && bp.manage.property_tab == GamePropertiesTab::GameRecording
        && bp.page_since.to_bits() == binding.visit && bp.page_focus_epoch == binding.focus_epoch
        && ctx.viewport_id() == binding.viewport && crate::bigpicture::handoff::focused(ctx)
        && crate::bigpicture::signed_recording_owner(app) == Some(binding.owner)
        && app.state.launch_epoch == binding.login
        && crate::bigpicture::recording_identity(app) == Some(binding.launch)
        && app.recording_ui.sealed_manual(Some(binding.launch), Instant::now())
            .is_some_and(|(_, ticket)| ticket == binding.ticket)
        && (review.last == review.opened || review.owns(bp.focus.current))
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.launch_dialog && !bp.osk_open();
    let mut slot = Some(review);
    let receipt = current.then(|| PropertyDiscardReview::cancel(&mut slot, Some(binding), frame, now)).flatten();
    ctx.data_mut(|d| {
        d.remove::<PropertyDiscardReview>(key);
        if let Some(receipt) = receipt { d.insert_temp(key.with("return"), receipt); }
    });
    if receipt.is_none() { return false; }
    bp.focus.take_press();
    bp.focus.set_first_page_entry(false);
    // Do not publish a focus/scroll receipt before the body revalidates.
    ctx.request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::{RecordingPropertyInput as Input, RecordingPropertyRow as Row, RecordingPropertyRows as Rows};
    use egui::Id;


    fn discard_key() -> super::PropertyDiscardKey {
        super::PropertyDiscardKey {
            owner: 7, login: 3, launch: (7, 42, 5), visit: 17, focus_epoch: 19,
            viewport: egui::ViewportId::ROOT, authority: Id::new((3, 42, 5, "Manual", 8)),
            ticket: 8,
        }
    }

    #[test]
    fn w53_m43v_property_save_pending_back_other_app_then_original_terminal() {
        use crate::app::client_lifecycle::{
            RecordingSaveFailure, RecordingUiLifecycle,
            RecentRecordingState::{Failed, Saving},
        };
        use crate::bigpicture::system::recording::RecordingScope;
        use std::time::{Duration, Instant};

        let login = 3;
        let launch = (7, 42, 5);
        let scope = RecordingScope {
            account: launch.0,
            app_id: launch.1,
            session: launch.2,
            output: "fixture-output".into(),
        };
        let now = Instant::now();
        let mut lifecycle = RecordingUiLifecycle::default();
        lifecycle.bind_session(Some(launch.0), login, Some(launch));
        lifecycle.observe(&scope);
        lifecycle.record_recent_admission(scope.clone(), 80, false);
        let view = |lifecycle: &RecordingUiLifecycle, app, at| {
            super::settings_save_receipt_for_view(lifecycle, launch, app, login, at)
                .map(|(scope, job, state)| (scope.app_id, job, state))
        };
        assert_eq!(view(&lifecycle, Some(42), now), Some((42, 80, Saving)));

        // B leaves the property view; visiting app 43 does not change the
        // active launch. Even the current worker receipt is not on its card.
        assert_eq!(view(&lifecycle, Some(43), now), None);
        let other_output = RecordingScope { output: "other-output".into(), ..scope.clone() };
        assert!(!lifecycle.record_recent_terminal(&other_output, 80, Ok(15_000), now));
        assert!(!lifecycle.record_recent_terminal(&scope, 79, Ok(15_000), now));
        assert!(lifecycle.record_recent_terminal(
            &scope, 80, Err(RecordingSaveFailure::DestinationFull), now,
        ));
        assert_eq!(view(&lifecycle, Some(43), now), None);
        assert_eq!(view(&lifecycle, Some(42), now), Some((42, 80, Failed {
            reason: RecordingSaveFailure::DestinationFull,
        })));
        assert_eq!(view(&lifecycle, None, now), view(&lifecycle, Some(42), now));
        assert_eq!(view(&lifecycle, Some(42), now + Duration::from_secs(30)), None);

        // A newly admitted save on the original launch is independent of
        // the old terminal, and only its own cancellation may be admitted.
        lifecycle.record_recent_admission(scope.clone(), 81, false);
        let old_cancel = super::SettingsSaveCancel { scope: scope.clone(), login, job: 80 };
        let new_cancel = super::SettingsSaveCancel { scope: scope.clone(), login, job: 81 };
        assert_ne!(old_cancel.witness(), new_cancel.witness());
        assert!(!lifecycle.request_qam_save_cancel(launch, login, &scope, 80, || panic!("old job")));
        assert!(lifecycle.request_qam_save_cancel(launch, login, &scope, 81, || true));
        assert!(!lifecycle.request_qam_save_cancel(launch, login, &scope, 81, || panic!("repeat")));
        assert!(!lifecycle.record_recent_terminal(&scope, 80, Ok(15_000), now));
        assert_eq!(view(&lifecycle, Some(42), now), Some((42, 81, Saving)));
        assert!(lifecycle.record_recent_terminal(&scope, 81, Err(RecordingSaveFailure::Cancelled), now));
        assert_eq!(view(&lifecycle, Some(43), now), None);
        assert_eq!(view(&lifecycle, Some(42), now), Some((42, 81, Failed {
            reason: RecordingSaveFailure::Cancelled,
        })));
        assert!(lifecycle.pending_qam_save(launch, login).is_none());
    }

    #[test]
    fn w53_m43v_property_discard_cancel_return_and_fresh_confirm_stay_in_visit() {
        use super::{PropertyDiscardKey as Key, PropertyDiscardReview as Review};
        use crate::bigpicture::RecordingUiAction as Root;

        let key = discard_key();
        let other = Key { launch: (key.owner, 43, key.launch.2), ..key };
        let reopened = Key { visit: key.visit + 1, focus_epoch: key.focus_epoch + 1, ..key };
        let geometry = Id::unique("full review geometry");
        let original = Review::new(key, 10, 1.0, 84.0, 1050.0).unwrap();
        assert!(original.owns(Some(original.row(false))));
        assert!(!original.owns(Some(Row::Discard.id(key.app()))));

        let mut first = Some(original);
        let back = Review::cancel(&mut first, Some(key), 11, 1.1).unwrap();
        assert!(first.is_none());
        assert!(back.current(Some(key), 12));
        // Adjacent-frame timing alone cannot restore the old game's row or
        // scroll, nor the same row ID if A was left and opened on a new visit.
        assert!(!back.current(Some(other), 12));
        assert!(!back.current(Some(reopened), 12));
        assert_eq!((back.review.origin_scroll, back.review.key.app()), (84.0, 42));

        let mut review = Review::new(reopened, 12, 1.2, 30.0, 1050.0).unwrap();
        assert!(!review.owns(Some(original.row(false))));
        assert!(!review.owns(Some(original.row(true))));
        review.observe(13, true, false, geometry);
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(reopened), 14, 1.4, geometry, true), None);
        let mut review = slot.unwrap();
        review.observe(14, true, true, geometry);
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(reopened), 15, 1.5, geometry, true),
            Some(Root::DiscardManual(reopened.ticket)));
        assert_eq!(Review::confirm(&mut slot, Some(reopened), 15, 1.5, geometry, true), None);
    }

    #[test]
    fn w52_property_discard_review_first_zero_cancel_retains_and_second_consumes_once() {
        use super::{PropertyDiscardReview as Review, PropertyManualAction as Action};
        use crate::bigpicture::RecordingUiAction as Root;
        assert_eq!(Action::Save(8).root(), Some(Root::SaveManual(8)));
        assert_eq!(Action::Revoke.root(), Some(Root::Revoke));
        assert_eq!(Action::AskDiscard(8).root(), None);
        let key = discard_key();
        let geometry = Id::new("whole");
        let initial = Review::new(key, 10, 1.0, 84.0, 1050.0).unwrap();
        assert_ne!(initial.row(false), initial.row(true));
        let mut slot = Some(initial);
        assert_eq!(Review::confirm(&mut slot, Some(key), 10, 1.0, geometry, true), None);
        // B/Cancel consumes review, not the sealed ticket, and returns the
        // exact parent row/offset only while the same projected key survives.
        let returned = Review::cancel(&mut slot, Some(key), 11, 1.1).unwrap();
        assert!(slot.is_none());
        assert_eq!(returned.review.origin_scroll, 84.0);
        assert_eq!(returned.review.parent_extent, 1050.0);
        assert_eq!(returned.review.key.ticket, 8);
        assert!(returned.current(Some(key), 11));
        assert!(returned.current(Some(key), 12));
        assert!(!returned.current(Some(key), 13));
        assert!(!returned.current(Some(super::PropertyDiscardKey { ticket: 9, ..key }), 11));
        assert!(Review::cancel(&mut slot, Some(key), 11, 1.1).is_none());
        let mut reopened = Review::new(key, 12, 1.2, 84.0, 1050.0).unwrap();
        assert_ne!(initial.row(true), reopened.row(true));
        reopened.observe(13, true, true, geometry);
        let mut active = Some(reopened);
        assert_eq!(Review::confirm(&mut active, Some(key), 13, 1.3, geometry, true), None);
        assert_eq!(Review::confirm(&mut active, Some(key), 14, 1.4, geometry, false), None);
        assert_eq!(Review::confirm(&mut active, Some(key), 14, 1.4, geometry, true),
            Some(Root::DiscardManual(8)));
        assert!(active.is_none());
        assert_eq!(Review::confirm(&mut active, Some(key), 14, 1.4, geometry, true), None);
    }

    #[test]
    fn w52_property_discard_review_does_not_cross_policy_login_relaunch_or_old_input() {
        use super::{PropertyDiscardKey as Key, PropertyDiscardReview as Review};
        let key = discard_key();
        let geometry = Id::new("full");
        let other_geometry = geometry.with("resized");
        let mut review = Review::new(key, 20, 1.0, 0.0, 600.0).unwrap();
        // Held/duplicate A and pointer release on reveal do not count as
        // an independent neutral complete presentation.
        review.observe(21, true, false, geometry);
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(key), 22, 1.2, geometry, true), None);
        review.observe(22, true, true, geometry);
        // Even a later paint cannot follow a relayout or a different contact.
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(key), 23, 1.3, other_geometry, true), None);
        review.observe(23, false, true, geometry);
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(key), 24, 1.4, geometry, true), None);
        review.observe(24, true, true, geometry);
        for stale in [None,
            Some(Key { owner: 99, ..key }), Some(Key { login: 4, ..key }),
            Some(Key { launch: (7, 42, 6), ..key }), Some(Key { visit: 18, ..key }),
            Some(Key { focus_epoch: 20, ..key }), Some(Key { ticket: 9, ..key }),
            Some(Key { authority: key.authority.with("other policy/output"), ..key }),
            Some(Key { viewport: egui::ViewportId::from_hash_of("other"), ..key })] {
            let mut slot = Some(review);
            assert_eq!(Review::confirm(&mut slot, stale, 25, 1.5, geometry, true), None);
            assert!(slot.is_none(), "stale review is retired, not retained for a later tap");
        }
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(key), 26, 1.5, geometry, true), None);
        assert!(slot.is_none(), "missed paint retires");
        let mut slot = Some(review);
        assert_eq!(Review::confirm(&mut slot, Some(key), 25, 11.0, geometry, true), None);
        assert!(slot.is_none(), "expired review retires");
        assert!(review.owns(Some(review.row(false))) && review.owns(Some(review.row(true))));
        assert!(!review.owns(Some(Row::Discard.id(key.app()))));
    }


    #[test]
    fn w52_property_discard_review_actual_pointer_gate_no_cross_pass_or_old_contact() {
        use crate::bigpicture::{focus::{Focus, Place}, RecordingUiAction as Root,
            steam_ui::game_menus::begin_complete_property_row};
        use super::{PropertyDiscardReview as Review, recording_property_input_pass};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0,540.0));
        let rect = egui::Rect::from_min_size(egui::pos2(300.0,220.0),egui::vec2(260.0,60.0));
        let at = rect.center();
        let pointer = |pressed| egui::Event::PointerButton { pos:at,
            button:egui::PointerButton::Primary, pressed, modifiers:egui::Modifiers::NONE };
        let key = discard_key();
        let geom = Id::new("whole actual press row");
        let mut focus = Focus::default();
        let mut slot = Some(Review::new(key,ctx.cumulative_frame_nr(),0.0,30.0,900.0).unwrap());
        let row = slot.unwrap().row(true);
        let mut draw = |events: Vec<egui::Event>, neutral: bool| {
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), events,
                ..Default::default() },|ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let Some(mut review) = slot else { return; };
                let now = frame as f64 * 0.01;
                assert!(review.current(Some(key),frame,now));
                focus.begin(ui,None,false);
                let ready = review.ready(frame,geom);
                let witness = begin_complete_property_row(ui,&mut focus,row,rect,screen,Some(row));
                let hit = focus.item(ui,row,rect,screen,Place::Page);
                let deliberate = witness.accept(ui,row,hit.activated)
                    && recording_property_input_pass(ui.ctx()) && ready;
                review.observe(frame,true,neutral && !hit.activated,geom);
                slot=Some(review);
                result=Review::confirm(&mut slot,Some(key),frame,now,geom,deliberate);
                focus.end(&[row],row);
            });
            textures.finish(&mut output);
            result
        };
        // The new row did not own the contact when it began; its release
        // over the row cannot be mistaken for a new deliberate confirm.
        assert_eq!(draw(vec![egui::Event::PointerMoved(at),pointer(true)],false),None);
        assert_eq!(draw(vec![pointer(false)],false),None);
        assert_eq!(draw(vec![],true),None);
        assert_eq!(draw(vec![],true),None);
        // Actual independent down/release on the already painted same row.
        assert_eq!(draw(vec![pointer(true)],false),None);
        assert_eq!(draw(vec![pointer(false)],false),Some(Root::DiscardManual(8)));
        assert_eq!(draw(vec![],true),None);
        assert_eq!(slot.map(|r| r.key.ticket),None);
    }

    #[test]
    fn w52_property_discard_review_warning_and_two_complete_targets_at_zoom() {
        use super::property_discard_layout as layout;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for warning in [
                    "Discard this recording? This cannot be undone.",
                    "¿Descartar esta grabación? No se puede deshacer.",
                    "Supprimer cet enregistrement ? Cette action est irréversible.",
                    "Удалить эту запись? Это действие нельзя отменить.",
                    "要丢弃这段录制吗？此操作无法撤销。",
                ] {
                    let view = egui::Rect::from_min_size(egui::pos2(20.0, 50.0), egui::vec2(310.0, 530.0));
                    let g = layout(ui.painter(), view, scale, egui::FontId::proportional(16.0*scale),
                        warning, "Cancel", "Discard recording");
                    assert_eq!(g.warning.job.text, warning);
                    assert!(!g.warning.elided);
                    assert!(g.warning_rect.bottom() < g.cancel_rect.top());
                    assert!(g.cancel_rect.bottom() < g.confirm_rect.top());
                    assert!(g.whole(view, view), "complete warning and both genuine row targets");
                    let clip = egui::Rect::from_min_max(view.min,
                        egui::pos2(view.right(), g.confirm_rect.bottom()-1.0));
                    assert!(!g.whole(view, clip), "clipped confirmation cannot arm");
                    let warning_clip = egui::Rect::from_min_max(
                        egui::pos2(view.left(), g.warning_rect.top()+1.0), view.max);
                    assert!(!g.whole(warning_clip, view), "clipped warning cannot arm");
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_recording_property_passive_snapshot_never_initializes_and_never_waits() {
        use super::recording_property_try_observe as observe;
        use std::sync::{Mutex,OnceLock};
        let cold=OnceLock::<Mutex<(u8,u16)>>::new();
        assert_eq!(observe(cold.get(), |_| panic!("cold read must not initialize")),None::<(u8,u16)>);
        assert!(cold.get().is_none());
        let ready=Mutex::new((1u8,15u16));
        let held=ready.lock().unwrap();
        assert_eq!(observe(Some(&ready), |_| panic!("busy read must not project")),None::<(u8,u16)>);
        drop(held);
        assert_eq!(observe(Some(&ready), |value| *value),Some((1,15)));
        let held=ready.lock().unwrap();
        assert_eq!(observe(Some(&ready), |value| *value),None,
            "a previously ready paint is not a submit receipt while busy");
        drop(held);
        assert_eq!(observe(Some(&ready), |value| *value),Some((1,15)));
    }

    #[test]
    fn w52_property_off_card_shows_only_known_saved_override_and_current_feedback() {
        use super::{GameRecordingPolicy as P, RecordingState as State, RecentRecordingState as Recent,
            recording_property_off_saved_choice as choice, recording_property_off_feedback as feedback,
            recording_property_card_cue as cue};
        for observed in [None, Some(Err("not loaded")), Some(Ok(P::Inherit))] {
            assert_eq!(choice(true, observed), None);
        }
        for policy in [P::Disabled, P::RequestManual, P::RequestBackground] {
            assert_eq!(choice(true, Some(Ok(policy))), Some(policy));
            assert_eq!(choice(false, Some(Ok(policy))), None);
        }
        assert_eq!(feedback(true, false, Some(&State::Saving), Some(Recent::Saving)), None);
        assert_eq!(feedback(true, true, Some(&State::Saving), None), Some(Recent::Saving));
        assert_eq!(feedback(true, true, None, None), None);
        assert_eq!(feedback(false, true, Some(&State::Saving), None), None);
        let saved = Recent::Saved { duration_ms: 33 };
        assert_eq!(feedback(true, true, Some(&State::Idle), Some(saved)), Some(saved));
        assert_eq!(feedback(true, true, Some(&State::Saving), Some(saved)), Some(Recent::Saving));
        assert_eq!(feedback(true, false, None, Some(saved)), None);
        assert_eq!(cue("Disabled", None), "Disabled");
        assert_eq!(cue("Disabled",Some(("Saved preference","Manual"))),
            "Disabled\nSaved preference: Manual");
    }

    #[test]
    fn w52_property_off_card_wraps_full_saved_preference_at_large_text() {
        use super::recording_property_card_cue as cue;
        use super::super::property_input::recording_wrapped_galley as wrap;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let label = "Synthetic saved recording preference".repeat(8);
            let text = cue("This game will not be recorded.", Some((&label,"Manual recording")));
            for s in [1.0, 1.25, 1.5] {
                let galley = wrap(ui.painter(), &text, egui::FontId::proportional(14.0*s), 180.0);
                assert_eq!(galley.job.text, text);
                assert!(!galley.elided);
                assert!(galley.size().x <= 181.0);
                assert!(galley.rows.len() > 2);
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_recording_property_known_master_off_is_independent_of_game_policy() {
        use super::{GameRecordingPolicy as Policy, RecordingMode as Mode,
            RecordingPropertyPresentation as Presentation, recording_property_presentation as present};
        use super::recording_property_try_observe as observe;
        use std::sync::{Mutex, OnceLock};
        let cold = OnceLock::<Mutex<Mode>>::new();
        let unknown_master = observe(cold.get(), |mode| *mode);
        assert!(cold.get().is_none());
        for policy in [None, Some(Err("policy read failed")), Some(Ok(Policy::Inherit)),
                       Some(Ok(Policy::RequestBackground)), Some(Ok(Policy::Disabled))] {
            assert_eq!(present(unknown_master, false, policy), Presentation::Unavailable);
            assert_eq!(present(Some(Mode::Off), true, policy), Presentation::MasterOff);
            // Even a cold/busy/failed runtime projection cannot erase a
            // separately observed master ceiling. It still cannot edit.
            assert_eq!(present(Some(Mode::Off), false, policy), Presentation::MasterOff);
        }
        for mode in [Mode::Manual, Mode::Background] {
            for policy in [None, Some(Err("policy read failed"))] {
                assert_eq!(present(Some(mode), true, policy), Presentation::Unavailable);
            }
            assert_eq!(present(Some(mode), false, Some(Ok(Policy::Inherit))), Presentation::Unavailable);
            assert_eq!(present(Some(mode), true, Some(Ok(Policy::Inherit))), Presentation::GamePolicy);
        }
        // The proof is per paint, not a remembered last mode. A busy manager
        // after an Off observation cannot inherit the previous disabled face.
        let master = Mutex::new(Mode::Off);
        assert_eq!(present(observe(Some(&master), |mode| *mode), false, None), Presentation::MasterOff);
        let mut held = master.lock().unwrap();
        assert_eq!(present(observe(Some(&master), |mode| *mode), false, None), Presentation::Unavailable);
        *held = Mode::Manual;
        drop(held);
        assert_eq!(present(observe(Some(&master), |mode| *mode), true, None), Presentation::Unavailable);
    }

    #[test]
    fn w52_recording_property_master_change_retires_picker_focus_and_old_press() {
        use super::{GameRecordingPolicy as Policy, RecordingMode as Mode,
            RecordingPropertyPresentation as Presentation, recording_property_presentation as present,
            recording_property_exit_focus as exit_focus, RecordingPropertyAvailability as Gate,
            RecordingPropertyPickerWitness as Witness};
        use super::super::property_input::recording_preference_readout;
        let opener = Id::new((21u64, 3u64, 42u32, 8u64));
        let policy_id = Id::new("policy");
        let settings_id = Id::new("manage");
        let policy = Some(Ok(Policy::RequestBackground));
        let project = |master: Option<Mode>, snapshot, policy: Option<Result<Policy, &'static str>>| {
            let preference = recording_preference_readout(master.unwrap_or(Mode::Off),
                policy.unwrap_or(Err("unobserved")));
            let identity = preference.selected.map(|index| {
                let code = match master.unwrap_or(Mode::Off) {
                    Mode::Off => 0u8, Mode::Manual => 1, Mode::Background => 2,
                };
                opener.with((code, index))
            });
            (present(master, snapshot, policy) == Presentation::GamePolicy && preference.editable, identity)
        };
        let (on, identity) = project(Some(Mode::Background), true, policy);
        assert!(on);
        let picker = Witness::new(opener, identity.unwrap());
        assert!(picker.is_current(Some(opener), identity));
        assert_eq!(exit_focus(true, on, policy_id, settings_id), Some(policy_id));
        for (master, snapshot, policy) in [
            (Some(Mode::Off), true, policy),
            (Some(Mode::Off), true, None),
            (None, false, None),
            (Some(Mode::Manual), true, None),
        ] {
            let (editable, identity) = project(master, snapshot, policy);
            assert!(!editable);
            assert!(!picker.is_current(Some(opener), identity));
            assert_eq!(exit_focus(true, editable, policy_id, settings_id), Some(settings_id));
            assert_eq!(exit_focus(false, editable, policy_id, settings_id), None);
        }
        let (on, new_identity) = project(Some(Mode::Manual), true, policy);
        assert!(on);
        assert!(!picker.is_current(Some(opener), new_identity));
        assert!(!picker.owns_opener(Some(opener.with("other account"))));
        // Separately exercise the actual availability gate: a lost snapshot
        // or cold policy retires an old held contact even if master is known.
        let (gate, _) = Gate::observe(None, opener, 1, true, false);
        let (gate, ready) = Gate::observe(Some(gate), opener, 2, true, true);
        assert!(ready);
        let (gate, ready) = Gate::observe(Some(gate), opener, 3, false, true);
        assert!(!ready);
        let (gate, ready) = Gate::observe(Some(gate), opener, 4, true, true);
        assert!(!ready, "old held input cannot act on recovered observation");
        let (gate, ready) = Gate::observe(Some(gate), opener, 5, true, false);
        assert!(!ready);
        assert!(Gate::observe(Some(gate), opener, 6, true, true).1);
    }

    #[test]
    fn w52_recording_property_busy_transition_retires_old_release_and_same_frame_replay() {
        use super::RecordingPropertyAvailability as Gate;
        let scope=Id::new("recording-property-fixture");
        let (g,ready)=Gate::observe(None,scope,1,true,false);
        assert!(!ready);
        let (g,ready)=Gate::observe(Some(g),scope,2,true,true);
        assert!(ready);
        let (g,ready)=Gate::observe(Some(g),scope,3,false,true);
        assert!(!ready);
        let (g,ready)=Gate::observe(Some(g),scope,3,true,true);
        assert!(!ready,"same frame cannot reuse the held receipt after busy");
        let (g,ready)=Gate::observe(Some(g),scope,4,true,true);
        assert!(!ready,"old release is not a new action");
        let (g,ready)=Gate::observe(Some(g),scope,5,true,false);
        assert!(!ready,"neutral frame itself is not the old release");
        let (g,ready)=Gate::observe(Some(g),scope,6,true,true);
        assert!(ready,"fresh input after neutral recovery remains possible");
        assert!(!Gate::observe(Some(g),scope.with("other visit"),7,true,true).1);
    }

    #[test]
    fn w52_recording_policy_warm_same_return_only_and_never_overwrites_newer_cache() {
        use super::{PolicyWarmPending,RecordingPolicyWarmKey as Key,publish_policy_warm,GameRecordingPolicy as P};
        use std::{collections::BTreeMap,sync::{Mutex,mpsc},time::{Duration,Instant}};
        let now=Instant::now();
        let key=Key{owner:7,login:8,account_epoch:9,app:42,depth:2,
            return_visit:11,viewport:egui::ViewportId::ROOT};
        let make=|| {
            let (tx,receiver)=mpsc::sync_channel(1);
            tx.try_send(Ok(BTreeMap::from([(42,P::RequestBackground.into())]))).ok().unwrap();
            PolicyWarmPending{key,serial:0,retry_error:None,surface:std::sync::Arc::new(()),deadline:now+Duration::from_secs(15),receiver,result:None,returned_frame:None,retired:false}
        };
        let cache=Mutex::new(BTreeMap::new());
        let mut pending=make();
        pending.observe(Some(key),1,true,now);
        assert!(pending.collect());
        let held=cache.lock().unwrap();
        assert!(!publish_policy_warm(&cache,&mut pending),"busy cache retains result without waiting");
        assert!(held.is_empty());
        drop(held);
        assert!(publish_policy_warm(&cache,&mut pending));
        assert_eq!(cache.lock().unwrap()[&7].as_ref().unwrap()[&42].mode(),P::RequestBackground);
        cache.lock().unwrap().insert(7,Ok(BTreeMap::from([(42,P::RequestManual.into())])));
        let mut late=make(); assert!(late.collect());
        assert!(publish_policy_warm(&cache,&mut late));
        assert_eq!(cache.lock().unwrap()[&7].as_ref().unwrap()[&42].mode(),P::RequestManual);
        let empty=Mutex::new(BTreeMap::new());
        for changed in [None,Some(Key{owner:99,..key}),Some(Key{login:99,..key}),
            Some(Key{account_epoch:99,..key}),Some(Key{return_visit:12,..key}),
            Some(Key{app:43,..key}),Some(Key{depth:3,..key})] {
            let mut retired=make();
            retired.observe(changed,1,true,now);
            assert!(retired.collect());
            assert!(publish_policy_warm(&empty,&mut retired));
            assert!(empty.lock().unwrap().is_empty());
        }
        let mut expired=make();
        expired.observe(Some(key),1,true,now+Duration::from_secs(16));
        assert!(expired.collect() && publish_policy_warm(&empty,&mut expired));
        assert!(empty.lock().unwrap().is_empty());
        // A return that was not the original opener, or a recording-tab
        // paint gap after return, must not publish delayed data.
        let mut no_opener=make();
        no_opener.observe(Some(key),1,false,now);
        assert!(no_opener.collect() && publish_policy_warm(&empty,&mut no_opener));
        let mut gap=make();
        gap.observe(Some(key),1,true,now);
        gap.observe(Some(key),3,true,now);
        assert!(gap.collect() && publish_policy_warm(&empty,&mut gap));
        assert!(empty.lock().unwrap().is_empty());
    }

    #[test]
    fn m26g_manage_readback_ignores_other_viewports_but_not_owner_departure() {
        use super::{GameRecordingPolicy as P, PolicyWarmPending, RecordingPolicyWarmKey as Key,
            publish_policy_warm};
        use std::{collections::BTreeMap, sync::{Mutex, mpsc}, time::{Duration, Instant}};
        let now = Instant::now();
        let origin = egui::ViewportId::ROOT;
        let surface = std::sync::Arc::new(());
        let foreign_surface = std::sync::Arc::new(());
        let other = egui::ViewportId::from_hash_of("other-properties-window");
        let key = Key { owner: 7, login: 8, account_epoch: 9, app: 42, depth: 2,
            return_visit: 11, viewport: origin };
        let make = || {
            let (tx, receiver) = mpsc::sync_channel(1);
            (tx, PolicyWarmPending { key, serial:0, retry_error:None, surface: surface.clone(), deadline: now + Duration::from_secs(15),
                receiver, result: None, returned_frame: None, retired: false })
        };
        let (tx, mut pending) = make();
        // The second window may be signed out, show game 43, or even paint
        // the same game. None can consume, publish or retire window one's read.
        let foreign = Key { app: 43, viewport: other, ..key };
        for current in [None, Some(foreign), Some(key)] {
            assert!(!pending.poll_from_viewport(other, Some(&surface), current, 900, true, now));
        }
        // Another complete egui context can have the same ROOT and frame.
        for local in [None, Some(&foreign_surface)] {
            assert!(!pending.poll_from_viewport(origin, local, Some(key), 20, true, now));
        }
        assert!(!pending.retired && pending.returned_frame.is_none());
        assert!(!pending.poll_from_viewport(origin, Some(&surface), Some(key), 20, true, now));
        tx.send(Ok(BTreeMap::from([(42, P::RequestBackground.into()), (43, P::Disabled.into())]))).unwrap();
        assert!(!pending.poll_from_viewport(other, Some(&foreign_surface), None, 901, false, now));
        assert!(pending.result.is_none() && pending.returned_frame == Some(20));
        assert!(pending.poll_from_viewport(origin, Some(&surface), Some(key), 21, false, now));
        let cache = Mutex::new(BTreeMap::new());
        assert!(publish_policy_warm(&cache, &mut pending));
        let stored = cache.lock().unwrap();
        let policies = stored[&key.owner].as_ref().unwrap();
        assert_eq!((policies[&42].mode(), policies[&43].mode()), (P::RequestBackground, P::Disabled));

        // Loss of authority or a different game in the actual opener still
        // retires the result, as do an unproven Back and the existing deadline.
        for (current, direct, elapsed) in [
            (None, true, 0), (Some(Key { app: 43, ..key }), true, 0),
            (Some(Key { account_epoch: 10, ..key }), true, 0), (Some(key), false, 0),
            (Some(key), true, 15),
        ] {
            let (tx, mut denied) = make();
            tx.send(Ok(BTreeMap::from([(42, P::RequestBackground.into())]))).unwrap();
            assert!(denied.poll_from_viewport(origin, Some(&surface), current, 20, direct,
                now + Duration::from_secs(elapsed)));
            assert!(denied.retired);
            let empty = Mutex::new(BTreeMap::new());
            assert!(publish_policy_warm(&empty, &mut denied));
            assert!(empty.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn w53_recording_policy_manage_handoff_keeps_new_exact_return_when_worker_busy() {
        use super::{PolicyWarmRequest as Request, PolicyWarmSlot as Slot, RecordingPolicyWarmKey as Key,
            GameRecordingPolicy as P, RecordingPropertyPresentation as Pres, RecordingMode as M,
            recording_property_presentation as present};
        use std::{collections::BTreeMap,sync::{Mutex,mpsc},time::{Duration,Instant}};
        let now=Instant::now();
        let a=Key{owner:7,login:8,account_epoch:9,app:42,depth:2,return_visit:11,viewport:egui::ViewportId::ROOT};
        let b=Key{app:43,return_visit:15,..a};
        let cache=Mutex::new(BTreeMap::new());
        let mut slot=Slot::default();
        let ar=Request::new(a,1,now);
        let (atx,arx)=mpsc::sync_channel(1);
        slot.advance(&ar,now,||1,&cache,|key|{assert_eq!(key,a);Some(arx)});
        let mut br=Request::new(b,2,now);
        // B successful Manage while A still reads must not spawn concurrently.
        slot.advance(&br,now,||2,&cache,|_|panic!("second worker while A runs"));
        br.observe(Some(b),10,true,now);
        slot.advance(&br,now,||2,&cache,|_|panic!("second worker on B return"));
        assert_eq!(present(Some(M::Manual),true,None),Pres::Unavailable);
        assert!(slot.active.as_ref().unwrap().retired);
        atx.send(Ok(BTreeMap::from([(42,P::RequestBackground.into())]))).unwrap();
        // A cannot spend B's newer receipt even if painted in its other context.
        slot.advance(&ar,now,||2,&cache,|_|panic!("old context cannot start"));
        assert!(slot.active.is_none() && cache.lock().unwrap().is_empty());
        br.observe(Some(b),11,false,now);
        let (btx,brx)=mpsc::sync_channel(1);
        slot.advance(&br,now,||2,&cache,|key|{assert_eq!(key,b);Some(brx)});
        assert_eq!(slot.active.as_ref().unwrap().key,b);
        btx.send(Ok(BTreeMap::from([(43,P::RequestManual.into())]))).unwrap();
        // Same viewport number from another Context is not the receipt.
        let mut foreign=Request::new(b,2,now);
        foreign.observe(Some(b),11,true,now);
        slot.advance(&foreign,now,||2,&cache,|_|panic!("foreign Context cannot start"));
        assert!(cache.lock().unwrap().is_empty());
        br.observe(Some(b),12,false,now);
        slot.advance(&br,now,||2,&cache,|_|panic!("no duplicate B read"));
        assert_eq!(cache.lock().unwrap()[&b.owner].as_ref().unwrap()[&b.app].mode(),P::RequestManual);
        assert!(!cache.lock().unwrap()[&b.owner].as_ref().unwrap().contains_key(&a.app));
        assert_eq!(present(Some(M::Manual),true,Some(Ok(P::RequestManual))),Pres::GamePolicy);
        assert_eq!(present(Some(M::Off),true,Some(Ok(P::RequestManual))),Pres::MasterOff);
        assert!(slot.active.is_none());

        // On loss of exact identity, cover, unproven return, expiry or a paint
        // gap, the queued successor must not launch once the old worker exits.
        for (current,direct,elapsed, gap) in [
            (None,true,0,false),(Some(Key{owner:99,..b}),true,0,false),
            (Some(Key{login:99,..b}),true,0,false),(Some(Key{account_epoch:99,..b}),true,0,false),
            (Some(Key{app:44,..b}),true,0,false),(Some(Key{return_visit:16,..b}),true,0,false),
            (Some(Key{depth:3,..b}),true,0,false),
            (Some(Key{viewport:egui::ViewportId::from_hash_of("other"),..b}),true,0,false),
            (Some(b),false,0,false),(Some(b),true,15,false),(Some(b),true,0,true),
        ] {
            let cache=Mutex::new(BTreeMap::new());
            let mut slot=Slot::default();
            let (tx,rx)=mpsc::sync_channel(1);
            slot.advance(&ar,now,||1,&cache,|_|Some(rx));
            let mut request=Request::new(b,2,now);
            slot.advance(&request,now,||2,&cache,|_|panic!("busy worker"));
            let later=now+Duration::from_secs(elapsed);
            if gap {request.observe(Some(b),1,true,now);}
            request.observe(current,3,direct,later);
            tx.send(Ok(BTreeMap::new())).unwrap();
            slot.advance(&request,later,||2,&cache,|_|panic!("lost return cannot launch"));
            assert!(request.retired && slot.active.is_none());
            assert!(cache.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn w53_recording_policy_manage_retries_transient_error_without_reusing_stale_scope() {
        use super::{PolicyWarmRequest as Request, PolicyWarmSlot as Slot, RecordingPolicyWarmKey as Key,
            GameRecordingPolicy as P, RecordingPropertyPresentation as Pres, RecordingMode as M,
            recording_property_presentation as present,recording_property_policy_detail as detail,
            recording_property_card_cue as cue};
        use std::{collections::BTreeMap,sync::{Mutex,mpsc},time::Instant};
        let now=Instant::now();
        let key=Key{owner:7,login:8,account_epoch:9,app:42,depth:2,return_visit:11,viewport:egui::ViewportId::ROOT};
        let cache=Mutex::new(BTreeMap::new());
        let mut slot=Slot::default();
        let mut first=Request::new(key,1,now);
        let held=cache.lock().unwrap();
        slot.advance(&first,now,||1,&cache,|_|panic!("busy cache cannot start"));
        assert!(slot.active.is_none());
        drop(held);
        first.observe(Some(key),1,true,now);
        let (tx,rx)=mpsc::sync_channel(1);
        slot.advance(&first,now,||1,&cache,|_|Some(rx));
        tx.send(Err("fixture transient read error")).unwrap();
        first.observe(Some(key),2,false,now);
        slot.advance(&first,now,||1,&cache,|_|panic!("no repeat"));
        assert_eq!(cache.lock().unwrap()[&key.owner],Err("fixture transient read error"));
        assert!(slot.active.is_none());
        first.observe(Some(key),3,false,now);
        slot.advance(&first,now,||1,&cache,|_|panic!("passive paint cannot retry"));
        let read_error=Some(Err("fixture transient read error"));
        assert_eq!(present(Some(M::Manual),true,read_error),Pres::Unavailable);
        // New successful Manage, but this read also fails; no automatic retry.
        let second_key=Key{return_visit:13,..key};
        let mut second=Request::new(second_key,2,now);
        let (tx,rx)=mpsc::sync_channel(1);
        slot.advance(&second,now,||2,&cache,|_|Some(rx));
        tx.send(Err("fixture second read error")).unwrap();
        second.observe(Some(second_key),4,true,now);
        slot.advance(&second,now,||2,&cache,|_|panic!("no passive retry"));
        assert_eq!(cache.lock().unwrap()[&key.owner],Err("fixture second read error"));
        slot.advance(&second,now,||2,&cache,|_|panic!("no repeated error retry"));
        // Third explicit Manage recovers from the error. Stale context cannot
        // publish or reissue; a successful cache from another path wins.
        let third_key=Key{return_visit:15,..key};
        let mut third=Request::new(third_key,3,now);
        let (tx,rx)=mpsc::sync_channel(1);
        slot.advance(&third,now,||3,&cache,|_|Some(rx));
        tx.send(Ok(BTreeMap::from([(42,P::RequestBackground.into())]))).unwrap();
        slot.advance(&second,now,||3,&cache,|_|panic!("stale scope"));
        assert_eq!(cache.lock().unwrap()[&key.owner],Err("fixture second read error"));
        third.observe(Some(third_key),5,true,now);
        slot.advance(&third,now,||3,&cache,|_|panic!("no fourth read"));
        assert_eq!(cache.lock().unwrap()[&key.owner].as_ref().unwrap()[&key.app].mode(),P::RequestBackground);
        let recovered=Some(Ok(P::RequestBackground));

        let cache=Mutex::new(BTreeMap::from([(key.owner,Err("fixture retry"))]));
        let mut slot=Slot::default();
        let (tx,rx)=mpsc::sync_channel(1);
        slot.advance(&third,now,||3,&cache,|_|Some(rx));
        tx.send(Ok(BTreeMap::from([(42,P::RequestBackground.into())]))).unwrap();
        cache.lock().unwrap().insert(key.owner,Ok(BTreeMap::from([(42,P::Disabled.into())])));
        third.observe(Some(third_key),6,false,now);
        slot.advance(&third,now,||3,&cache,|_|panic!("new successful value wins"));
        assert_eq!(cache.lock().unwrap()[&key.owner].as_ref().unwrap()[&key.app].mode(),P::Disabled);

        // Production preference projection, cue and text layout at all target
        // scales/locales, using only local synthetic policy readbacks.
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,|| {
                let ctx=egui::Context::default();
                let mut textures=crate::test_textures::FrameTextures::default();
                for scale in [1.0_f32,1.42,1.5] {
                    for (mode,observed) in [(M::Off,read_error),(M::Off,recovered),(M::Manual,read_error),(M::Manual,recovered)] {
                        let projection=present(Some(mode),true,observed);
                        let pref=super::super::property_input::recording_preference_readout(mode,
                            observed.unwrap_or(Err("Capture settings unavailable")));
                        let enabled=projection==Pres::GamePolicy && pref.editable;
                        assert_eq!(enabled,mode!=M::Off && observed.is_some_and(|v|v.is_ok()));
                        let labels=detail(projection,mode,observed);
                        let text=cue(i18n::t!("Capture settings"),labels.as_ref().map(|(label,value)|(*label,value.as_str())));
                        let mut measured=None;
                        let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
                            measured=Some(super::super::property_input::recording_wrapped_galley(ui.painter(),&text,
                                egui::FontId::proportional(14.0*scale),200.0));
                        });
                        textures.finish(&mut out);
                        let galley=measured.unwrap();
                        assert_eq!(galley.job.text,text);
                        assert!(!galley.elided && galley.size().x<=201.0 && galley.size().y>0.0);
                    }
                }
            });
        }
    }

    #[test]
    fn w52_property_busy_choices_belong_only_to_the_original_game() {
        use super::{GameRecordingPolicy as P, RecentRecordingState as Recent, RecordingState,
            recording_property_policy_hold as hold, recording_property_policy_offered as offered,
            recording_property_unknown};
        let mut ctl = recording_property_unknown();
        ctl.app_id = Some(42);
        ctl.recent = Some(Recent::Saving);
        let protected = hold(42, Some(42), &ctl);
        assert_eq!(protected, Some("Replay save is busy"));
        for initial in P::OPTIONS {
            let visible: Vec<_> = P::OPTIONS.into_iter().filter(|next| offered(initial, *next, protected)).collect();
            assert!(visible.contains(&initial) && visible.contains(&P::Disabled));
            assert!(visible.iter().all(|next| *next == initial || *next == P::Disabled));
            for foreign in [hold(43, Some(42), &ctl), hold(42, Some(43), &ctl), hold(42, None, &ctl)] {
                assert!(foreign.is_none());
                assert!(P::OPTIONS.into_iter().all(|next| offered(initial, next, foreign)));
            }
        }
        ctl.state = Some(RecordingState::Saving);
        assert_eq!(hold(42, Some(42), &ctl), Some("Wait for the manual recording to finish saving"));
        ctl.manual_ticket = Some(9);
        assert_eq!(hold(42, Some(42), &ctl), Some("Manual recording stopped. Save or discard this recording."));
        ctl.manual_ticket = None;
        ctl.state = Some(RecordingState::Idle);
        ctl.recent = Some(Recent::Saved { duration_ms: 125 });
        assert_eq!(hold(42, Some(42), &ctl), None);
    }

    #[test]
    fn w52_property_full_destination_receipt_is_not_another_game_or_a_new_save() {
        use super::{recording_property_feedback as feedback, RecentRecordingState as Recent, RecordingState};
        use crate::app::client_lifecycle::RecordingSaveFailure;
        let failed = Some(Recent::Failed { reason: RecordingSaveFailure::DestinationFull });
        assert_eq!(feedback(true, Some(&RecordingState::Idle), failed), failed);
        assert_eq!(feedback(true, Some(&RecordingState::Saving), failed), Some(Recent::Saving));
        assert_eq!(feedback(false, Some(&RecordingState::Saving), failed), None);
        assert_eq!(feedback(false, None, Some(Recent::Saved { duration_ms: 5 })), None);
    }

    #[test]
    fn w52_replay_hint_tracks_preparing_available_saving_failed_and_a_new_game() {
        use super::{recording_replay_instruction as hint,
            recording_live_label, recording_save_status, recording_storage_issue, RecordingCapabilityReadback, RecordingReadbackPhase as Phase,
            RecentRecordingState as Recent, RecordingMode::*, RecordingState, SaveJobPhase};
        use crate::app::client_lifecycle::RecordingSaveFailure as Failed;
        let active = RecordingState::Recording { app_id: Some(7), started_unix_secs: 1 };
        let healthy = Phase::Healthy { started_unix_secs: 1 };
        let source = |phase, sealed_replay_ms| Some(RecordingCapabilityReadback {phase, sealed_replay_ms});
        let ready = source(healthy, Some(2_000));
        let check = |game, readback, receipt| hint(game, Background, Some(&active), readback, receipt);

        // Same game and coarse state throughout; only a verified, closed
        // interval advertises the shortcut, even on a re-entered Settings view.
        assert!(check(Some(7), None, None).is_none());
        assert!(check(Some(7), source(Phase::Starting, Some(2_000)), None).is_none());
        assert!(check(Some(7), source(healthy, Some(0)), None).is_none());
        assert!(check(Some(7), source(healthy, None), None).is_none());
        assert_eq!(recording_live_label(source(Phase::Starting, Some(0))),
            Some(i18n::t!("Waiting for the approved game stream")));
        let initial = check(Some(7), ready, None);
        assert_eq!(initial, Some((
            i18n::t!("Save up to 30 seconds of available footage"),
            i18n::t!("Return to the game and press Guide + Select to save a clip."),
        )));
        assert!(check(Some(7), ready, Some(Recent::Saving)).is_none());
        assert_eq!(recording_save_status(Recent::Saving, None), i18n::t!("Saving recording clip…"));
        assert_eq!(recording_save_status(Recent::Saving, Some(SaveJobPhase::Cancelling)),
            i18n::t!("Cancelling recording save…"));
        assert_eq!(recording_save_status(Recent::Saved { duration_ms: 29_999 }, None),
            i18n::t!("Clip saved locally ({seconds}s)", seconds = "29.999"));
        for reason in [Failed::StorageLimit, Failed::DestinationFull, Failed::FilesystemQuota] {
            let failure = Recent::Failed { reason };
            assert_eq!(recording_save_status(failure, None), reason.message());
            assert!(recording_storage_issue(Some(failure), None));
            assert!(recording_storage_issue(None, Some(reason.message())));
            assert!(check(Some(7), ready, Some(failure)).is_none());
        }
        let full = source(Phase::Failed { reason: "Recording destination volume is full" }, Some(2_000));
        assert_eq!(recording_live_label(full), Some(Failed::DestinationFull.message()));
        assert!(check(Some(7), full, None).is_none());
        let mux = Recent::Failed { reason: Failed::UnverifiedOutput };
        assert_eq!(recording_save_status(mux, None), Failed::UnverifiedOutput.message());
        assert!(!recording_storage_issue(Some(mux), None));
        assert_eq!(check(Some(7), ready, Some(mux)), initial);
        assert_eq!(check(Some(7), ready, Some(Recent::Saved { duration_ms: 12_345 })), initial);
        for mode in [Manual, Off] {
            assert!(hint(Some(7), mode, Some(&active), ready, None).is_none());
        }
        for target in [None, Some(8)] {
            assert!(check(target, ready, None).is_none());
        }
        for stopped in [
            RecordingState::Idle,
            RecordingState::Saving,
            RecordingState::Unavailable { reason: "Recording authorization revoked" },
        ] {
            assert!(hint(Some(7), Background, Some(&stopped), ready, None).is_none());
        }
    }

    fn project_property_save_and_replay(
        ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
        launch: crate::app::client_lifecycle::RecordingIdentity,
        now: std::time::Instant, state: Option<&super::RecordingState>,
        source: Option<super::RecordingCapabilityReadback>, mode: super::RecordingMode,
        cancellation: Option<super::SaveJobPhase>,
    ) -> (String, &'static str, Option<(String, String)>) {
        use super::{
        recording_property_receipt, recording_property_off_feedback, recording_property_feedback,
        recording_save_status, recording_live_label, recording_storage_issue,
        recording_replay_instruction_with_shortcut, settings_save_receipt_for_view,
        RecordingMode, RecentRecordingState,
    };
        let master_off = mode == RecordingMode::Off;
        let runtime_current = !master_off;
        let recent = recording_property_feedback(runtime_current, state, ui.recent_state_at(Some(launch), now));
        struct FixtureFeedback { state: RecentRecordingState, label: String, busy: bool }
        let reentry = settings_save_receipt_for_view(ui, launch, Some(42), 3, now).map(|(_, _, state)| {
            FixtureFeedback { state, label: recording_save_status(state, cancellation), busy: state == RecentRecordingState::Saving }
        });
        let off_feedback = recording_property_off_feedback(master_off, reentry.is_none(), state, recent);
        let saving = recent == Some(RecentRecordingState::Saving)
            || reentry.as_ref().is_some_and(|save| save.busy);
        let reason = if master_off { i18n::t!("Game recording is disabled for all games.") }
            else { recording_live_label(source).unwrap_or_else(|| i18n::t!("No active recording")) };
        let mut replay = None;
            let receipt = recording_property_receipt(state, source, off_feedback.or(recent),
                reentry.as_ref().map(|save| save.state), false);
            let save_label = reentry.as_ref().filter(|save| Some(save.state) == receipt)
                .map(|save| save.label.clone())
                .or_else(|| receipt.map(|state| recording_save_status(state, None)));
            // The user sees the exact in-flight or terminal result on the main
            // card without scrolling to a repeated diagnostic/status row.
            let status_text = save_label.as_ref().map_or_else(|| reason.to_owned(), |label| {
                if master_off { format!("{reason}\n{label}") } else { label.clone() }
            });
            let local_hint = i18n::t!("Existing recordings remain on this device.");
            let hint = if recording_storage_issue(receipt, Some(reason)) { i18n::t!("Manage recordings") }
                else if master_off { i18n::t!("Enable recording in Settings first") }
                else if save_label.is_some() && reason != status_text.as_str() { reason }
                else { local_hint };

            if runtime_current && !saving && !recording_storage_issue(receipt, Some(reason)) {
                if let Some((label, value)) = recording_replay_instruction_with_shortcut(
                    Some(42), mode, state, source, receipt, None,
                ) {
                    replay = Some((label, value));
                }
            }

        (status_text, hint, replay)
    }


    #[test]
    fn m51a_properties_reopened_manual_tail_does_not_report_prior_clip_as_saved() {
        use super::{recording_property_card_status, recording_property_closed_manual_tail,
            recording_property_receipt, recording_save_status, settings_save_receipt_for_view,
            RecordingCapabilityReadback as Readback, RecordingReadbackPhase as Phase,
            RecordingMode as Mode, RecordingState as State, RecentRecordingState as Recent};
        use crate::app::client_lifecycle::{identity, RecordingSaveFailure as Failure, RecordingUiLifecycle};
        use crate::bigpicture::{RecordingControlSnapshot, system::recording::RecordingScope};
        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
        let launch = identity(&scope);
        let now = std::time::Instant::now();
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(7), 3, Some(launch));
        ui.observe(&scope);
        ui.record_recent_admission(scope.clone(), 8, false);
        assert!(ui.record_recent_terminal(&scope, 8, Ok(12_000), now));
        // Reauthorization of the same output retains the Settings-only receipt,
        // not its old capture grant or its old visible terminal.
        ui.revoke();
        ui.observe(&scope);
        ui.remember_manual_seal(scope.clone(), 14, now);
        assert_eq!(ui.sealed_manual(Some(launch), now), Some((&scope, 14)));
        assert!(ui.recent_state_at(Some(launch), now).is_none());
        let prior = settings_save_receipt_for_view(&ui, launch, Some(42), 3, now).unwrap().2;
        assert_eq!(prior, Recent::Saved { duration_ms: 12_000 });
        let mut ctl = RecordingControlSnapshot { mode: Mode::Manual, state: Some(State::Idle),
            reviewing: false, awaiting_return: false, review_elsewhere: false, can_review: false,
            can_save: false, sealed_ticket: None, manual_ticket: Some(14), savable_ms: None,
            recent: None, can_revoke: false, elapsed: 0, app_id: Some(42) };
        let idle = Some(Readback { phase: Phase::Idle, sealed_replay_ms: None });
        let reason = i18n::t!("Manual recording stopped. Save or discard this recording.");
        let tail = recording_property_closed_manual_tail(true, &ctl, idle, false);
        assert!(tail);
        let receipt = recording_property_receipt(ctl.state.as_ref(), idle, ctl.recent, Some(prior), tail);
        let label = receipt.map(|state| recording_save_status(state, None));
        assert_eq!(recording_property_card_status(reason, label.as_deref(), tail), reason);
        // A new admitted job and its terminal still outrank the old save.
        ui.record_recent_admission(scope.clone(), 9, false);
        let busy = settings_save_receipt_for_view(&ui, launch, Some(42), 3, now).unwrap().2;
        assert_eq!(busy, Recent::Saving);
        assert!(!recording_property_closed_manual_tail(true, &ctl, idle, true));
        assert_eq!(recording_property_receipt(ctl.state.as_ref(), idle, None, Some(busy), false), Some(Recent::Saving));
        assert!(ui.record_recent_terminal(&scope, 9, Err(Failure::DestinationFull), now));
        ctl.recent = ui.recent_state_at(Some(launch), now);
        let fail = recording_property_receipt(ctl.state.as_ref(), idle, ctl.recent, None, tail);
        let label = fail.map(|state| recording_save_status(state, None)).unwrap();
        assert_eq!(label, Failure::DestinationFull.message());
        assert_eq!(recording_property_card_status(reason, Some(&label), tail),
            format!("{reason}\n{}", Failure::DestinationFull.message()));
        for phase in [Phase::Starting, Phase::RebuildingGameAudio, Phase::Stopping, Phase::Healthy { started_unix_secs: 1 }] {
            assert!(!recording_property_closed_manual_tail(true, &ctl, Some(Readback {phase, sealed_replay_ms: None}), false));
        }
        assert!(!recording_property_closed_manual_tail(false, &ctl, idle, false));
        ctl.manual_ticket = None;
        assert!(!recording_property_closed_manual_tail(true, &ctl, idle, false));
        assert_eq!(recording_property_receipt(ctl.state.as_ref(), idle, None, Some(prior), false), Some(prior));
        assert!(settings_save_receipt_for_view(&ui, launch, Some(43), 3, now).is_none());
    }

    #[test]
    fn m45v_properties_prior_quota_does_not_block_a_new_closed_window() {
        use super::{RecordingCapabilityReadback as Readback, RecordingMode as Mode,
            RecordingReadbackPhase as Phase, RecordingState as State};
        use crate::app::client_lifecycle::{identity, RecordingSaveFailure as Failure, RecordingUiLifecycle};
        use crate::bigpicture::system::recording::RecordingScope;
        use std::time::Instant;

        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
        let launch = identity(&scope);
        let now = Instant::now();
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(7), 3, Some(launch));
        ui.observe(&scope);
        ui.record_recent_admission(scope.clone(), 8, false);
        assert!(ui.record_recent_terminal(&scope, 8, Err(Failure::FilesystemQuota), now));
        ui.revoke();
        ui.observe(&scope);
        let active = State::Recording { app_id: Some(42), started_unix_secs: 10 };
        let source = Some(Readback { phase: Phase::Healthy { started_unix_secs: 10 }, sealed_replay_ms: Some(30_000) });
        let (_, _, replay) = project_property_save_and_replay(&ui, launch, now,
            Some(&active), source, Mode::Background, None);
        assert_eq!(replay.as_ref().map(|(label, _)| label.as_str()), Some(i18n::t!("Save last 30 seconds")));
    }

    #[test]
    fn m45v_properties_reentry_terminal_yields_to_the_live_source() {
        use super::{
            recording_live_label, recording_property_info_layout,
            recording_save_status,
            recording_storage_issue, settings_save_receipt_for_view,
            RecordingCapabilityReadback as Readback, RecordingMode as Mode,
            RecordingReadbackPhase as Phase, RecordingState as State,
            RecentRecordingState as Recent, SaveJobPhase,
        };
        use crate::app::client_lifecycle::{identity, RecordingSaveFailure as Failure, RecordingUiLifecycle};
        use crate::bigpicture::system::recording::RecordingScope;
        use egui::{pos2, vec2, FontId, Rect};
        use std::time::{Duration, Instant};

        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture".into() };
        let launch = identity(&scope);
        let now = Instant::now();
        let healthy = Phase::Healthy { started_unix_secs: 10 };
        let active = State::Recording { app_id: Some(42), started_unix_secs: 10 };
        let idle = State::Idle;
        let read = |phase, ms| Some(Readback { phase, sealed_replay_ms: ms });
        let project = |ui: &RecordingUiLifecycle, state, source, mode, cancel| {
            project_property_save_and_replay(ui, launch, now, state, source, mode, cancel)
        };
        let t = egui::Color32::WHITE;
        let ctx = egui::Context::default();
        for outcome in [Ok(12_000), Err(Failure::FilesystemQuota)] {
            let mut ui = RecordingUiLifecycle::default();
            ui.bind_session(Some(7), 3, Some(launch));
            ui.observe(&scope);
            ui.record_recent_admission(scope.clone(), 8, false);
            assert!(ui.record_recent_terminal(&scope, 8, outcome, now));
            let old = ui.recent_state_at(Some(launch), now).unwrap();
            let old_label = recording_save_status(old, None);

            ui.revoke();
            ui.observe(&scope);
            assert_eq!(ui.recent_state_at(Some(launch), now), None);
            assert_eq!(settings_save_receipt_for_view(&ui, launch, Some(42), 3, now),
                Some((&scope, 8, old)));

            for (phase, ms, should_offer) in [
                (Phase::Starting, Some(0), false),
                (Phase::RebuildingGameAudio, Some(29_999), false),
                (healthy, Some(0), false),
                (healthy, Some(29_999), true),
                (healthy, Some(30_000), true),
            ] {
                let source = read(phase, ms);
                let (status, hint, replay) = project(&ui, Some(&active), source, Mode::Background, None);
                let expected_status = recording_live_label(source).unwrap();
                assert_eq!(status.as_str(), expected_status);
                assert_ne!(status, old_label);
                assert_ne!(hint, i18n::t!("Manage recordings"));
                assert_eq!(replay.is_some(), should_offer);
                if let Some((ref label, _)) = replay {
                    let expected = if ms == Some(30_000) { i18n::t!("Save last 30 seconds").to_owned() }
                        else { i18n::t!("Save last {seconds}s", seconds = "29.999").to_owned() };
                    assert_eq!(label, &expected);
                }

                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 540.0))),
                    ..Default::default()
                }, |p| {
                    let card = crate::bigpicture::BigPicture::measure_recording_manage_card(
                        p.painter(), pos2(12.0, 12.0), 295.0, 1.5, 72.0,
                        i18n::t!("Game Recording"), &status, hint, i18n::t!("Manage Game Recording"),
                        FontId::proportional(22.0), FontId::proportional(19.0)
                    );
                    assert_eq!(card.status.text(), expected_status);
                    assert!(card.status_at.y + card.status.size().y <= card.card.bottom());
                    p.painter().galley(card.status_at, card.status, t);
                    if let Some((label, detail)) = replay.as_ref() {
                        let row = recording_property_info_layout(p.painter(), label, detail,
                            FontId::proportional(22.0), FontId::proportional(19.0), 295.0, 54.0, 1.5, 16.0);
                        assert_eq!(row.label.text(), label);
                        assert_eq!(row.value.text(), detail);
                        let at = pos2(12.0 + row.pad, card.card.bottom() + 16.0);
                        let value_at = if row.stacked { at + vec2(0.0, row.label.size().y + row.line_gap) }
                            else { pos2(307.0 - row.pad - row.value.size().x, at.y) };
                        p.painter().galley(at, row.label, t);
                        p.painter().galley(value_at, row.value, t);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }

            assert_eq!(project(&ui, Some(&idle), read(Phase::Idle, None), Mode::Background, None).0, old_label);
            let off = project(&ui, None, None, Mode::Off, None);
            assert!(off.0.ends_with(&old_label));
            assert!(off.2.is_none());
            assert!(settings_save_receipt_for_view(&ui, launch, Some(43), 3, now).is_none());
            assert!(settings_save_receipt_for_view(&ui, (7, 42, 10), Some(42), 3, now).is_none());
            assert!(settings_save_receipt_for_view(&ui, (8, 42, 9), Some(42), 3, now).is_none());
            assert!(settings_save_receipt_for_view(&ui, launch, Some(42), 4, now).is_none());
            assert!(settings_save_receipt_for_view(&ui, launch, Some(42), 3, now + Duration::from_secs(30)).is_none());

            ui.record_recent_admission(scope.clone(), 9, false);
            let busy = project(&ui, Some(&State::Saving), read(Phase::Stopping, None), Mode::Background, None);
            assert_eq!(busy.0, recording_save_status(Recent::Saving, None));
            assert!(busy.2.is_none());
            assert!(ui.request_qam_save_cancel(launch, 3, &scope, 9, || true));
            let cancelling = project(&ui, Some(&State::Saving), read(Phase::Stopping, None), Mode::Background,
                Some(SaveJobPhase::Cancelling));
            assert_eq!(cancelling.0, recording_save_status(Recent::Saving, Some(SaveJobPhase::Cancelling)));
            assert!(cancelling.2.is_none());

            assert!(ui.record_recent_terminal(&scope, 9, Err(Failure::FilesystemQuota), now));
            let failure = project(&ui, Some(&active), read(healthy, Some(30_000)), Mode::Background, None);
            assert_eq!(failure.0, Failure::FilesystemQuota.message());
            assert!(failure.2.is_none());
            assert!(recording_storage_issue(ui.recent_state_at(Some(launch), now), None));
            let other_output = RecordingScope { output: "new-output".into(), ..scope.clone() };
            ui.observe(&other_output);
            assert!(settings_save_receipt_for_view(&ui, launch, Some(42), 3, now).is_none());
        }
    }
    #[test]
    fn w52_retiring_recording_picker_only_restores_its_own_opener() {
        use super::RecordingPropertyPickerWitness as Witness;
        // The real opener includes the account, login, app, tab visit and viewport.
        let opener = Id::new((21u64, 3u64, 42u32, 8u64, 1u8, 0u8));
        let inherit = opener.with((2u8, 0usize, "en"));
        let explicit_background = opener.with((2u8, 3usize, "en"));
        let picker = Witness::new(opener, inherit);

        assert!(picker.is_current(Some(opener), Some(inherit)));
        assert!(!picker.is_current(Some(opener), Some(explicit_background)));
        assert!(!picker.is_current(Some(opener), None)); // master Off
        assert!(picker.owns_opener(Some(opener)));
        assert!(!picker.owns_opener(None)); // covered/unfocused page
        for stale in [
            Id::new((22u64, 3u64, 42u32, 8u64, 1u8, 0u8)), // other account
            Id::new((21u64, 4u64, 42u32, 8u64, 1u8, 0u8)), // relogin
            Id::new((21u64, 3u64, 43u32, 8u64, 1u8, 0u8)), // other game
            Id::new((21u64, 3u64, 42u32, 9u64, 1u8, 0u8)), // new visit
            Id::new((21u64, 3u64, 42u32, 8u64, 2u8, 0u8)), // other tab
            Id::new((21u64, 3u64, 42u32, 8u64, 1u8, 1u8)), // other viewport
        ] {
            assert!(!picker.is_current(Some(stale), Some(inherit)));
            assert!(!picker.owns_opener(Some(stale)));
        }
    }

    #[test]
    fn w52_recording_picker_preserves_only_its_live_parent_scroll() {
        use super::RecordingPropertyPickerParent as Parent;

        let geometry = Id::new(("scope", 1.42f32.to_bits(), 1000));
        let modal = Parent::new(geometry, 10, 1250.0, 800.0, 380.0).unwrap();
        // Open, idle across multiple modal frames, then close to the same
        // long parent. Modal repaint passes do not shrink that parent's body.
        let mut origin = modal;
        for frame in [11, 12, 12, 13, 14] {
            origin = origin.reobserve(Some(geometry), frame).unwrap();
            assert_eq!((origin.extent, origin.offset), (1250.0, 380.0));
        }
        assert!(origin.reobserve(Some(geometry), 16).is_none());
        assert!(origin.reobserve(Some(geometry), 13).is_none());
        assert!(origin.reobserve(None, 15).is_none());
        for changed in [Id::new(("other owner", 1.42f32.to_bits(), 1000)),
            Id::new(("scope", 1.5f32.to_bits(), 1000)), Id::new(("scope", 1.42f32.to_bits(), 800))]
        {
            assert!(origin.reobserve(Some(changed), 15).is_none());
        }
        assert_eq!(Parent::new(geometry, 10, 1250.0, 800.0, 500.0).unwrap().offset, 450.0);
        assert!(Parent::new(geometry, 10, 799.0, 800.0, 0.0).is_none());
        assert!(Parent::new(geometry, 10, 1250.0, 800.0, f32::NAN).is_none());
    }

    #[test]
    fn w52_recording_retention_tracks_the_real_effective_mode_not_the_previous_game() {
        use super::recording_property_replay_retention as retention;
        use super::super::property_input::recording_preference_readout;
        use super::RecordingMode as M;
        use crate::bigpicture::GameRecordingPolicy as P;

        let project = |global, per_game, minutes| {
            retention(recording_preference_readout(global, per_game).effective, minutes)
        };
        let choices = [
            (M::Off, Ok(P::Inherit), None),
            (M::Off, Ok(P::RequestBackground), None),
            (M::Manual, Ok(P::Inherit), None),
            (M::Manual, Ok(P::RequestBackground), Some(45)),
            (M::Background, Ok(P::Inherit), Some(45)),
            (M::Background, Ok(P::RequestManual), None),
            (M::Background, Ok(P::Disabled), None),
            (M::Background, Err("Capture settings unavailable"), None),
        ];
        for (global, per_game, shown) in choices {
            assert_eq!(project(global, per_game, 45), shown);
        }
        assert_eq!(project(M::Background, Ok(P::Inherit), 75), Some(75));
        assert_eq!(project(M::Background, Ok(P::Inherit), 0), Some(5));
        assert_eq!(project(M::Background, Ok(P::Inherit), u16::MAX), Some(120));
        use crate::bigpicture::{GameRecordingEntry as Entry, GameRecordingPolicies, changed_game_retention as edit};
        let original=GameRecordingPolicies::new();
        let inherited=Entry::new(P::Inherit, None);
        let cfg=(M::Background, 30);
        let a=edit(Some(7),7,41,inherited,cfg,cfg,Ok(&original),Some(15)).unwrap();
        assert_eq!(a[&41].effective_minutes(cfg.0,cfg.1),Some(15));
        assert_eq!(a.get(&42).copied().unwrap_or_default().effective_minutes(cfg.0,cfg.1),Some(30));
        assert!(original.is_empty(), "the other account/global never changes");
        assert_eq!(edit(Some(7),7,41,a[&41],cfg,cfg,Ok(&a),None).unwrap(),original);
        assert!(edit(Some(8),7,41,a[&41],cfg,cfg,Ok(&a),None).is_err());
        assert!(edit(Some(7),7,41,inherited,cfg,cfg,Ok(&a),None).is_err(), "stale shown value");
        assert!(edit(Some(7),7,41,inherited,cfg,cfg,Err("synthetic read failure"),Some(15)).is_err());
        assert!(edit(Some(7),7,41,inherited,cfg,(M::Background,45),Ok(&original),Some(15)).is_err());
        for master in [M::Off,M::Manual] {
            assert!(edit(Some(7),7,41,inherited,(master,30),(master,30),Ok(&original),Some(15)).is_err());
        }
        let row=Entry::new(P::RequestBackground,Some(15));
        assert_eq!(row.effective_minutes(M::Manual,30),Some(15));
        assert_eq!(row.effective_minutes(M::Off,30),None);
    }

    #[test]
    fn m45a_retention_row_pins_exact_inherited_minutes_once_through_cas() {
        use super::PropertyRetentionAction as Row;
        use super::RecordingMode as M;
        use crate::bigpicture::{
            GameRecordingEntry as Entry, GameRecordingPolicies, GameRecordingPolicy as P,
            changed_game_retention as edit,
        };

        for minutes in [29, 120] {
            let cfg = (M::Background, minutes);
            let inherited = Entry::default();
            let other = Entry::new(P::RequestBackground, Some(45));
            let original = GameRecordingPolicies::from([(42, other)]);
            let shown = inherited.effective_minutes(cfg.0, cfg.1).unwrap();
            assert_eq!(shown, minutes);
            assert_eq!(Row::Inherit.target(shown, inherited.minutes()), None);
            let next = Row::KeepCurrent.target(shown, inherited.minutes()).unwrap();
            assert_eq!(next, Some(minutes));
            let pinned = edit(Some(7), 7, 41, inherited, cfg, cfg, Ok(&original), next).unwrap();
            let entry = pinned[&41];
            assert_eq!(entry.mode(), inherited.mode());
            assert_eq!(entry.minutes(), Some(minutes));
            assert_eq!(entry.effective_minutes(cfg.0, cfg.1), Some(minutes));
            assert_eq!(pinned[&42], other);
            assert_eq!(Row::KeepCurrent.target(shown, entry.minutes()), None);
            assert!(edit(Some(7), 7, 41, inherited, cfg, cfg, Ok(&pinned), next).is_err());
            assert!(edit(Some(8), 7, 41, inherited, cfg, cfg, Ok(&original), next).is_err());
            assert!(edit(Some(7), 7, 41, inherited, cfg, (M::Background, 30), Ok(&original), next).is_err());

            let reset = Row::Inherit.target(shown, entry.minutes()).unwrap();
            assert_eq!(reset, None);
            assert_eq!(edit(Some(7), 7, 41, entry, cfg, cfg, Ok(&pinned), reset).unwrap(), original);
        }
    }

    #[test]
    fn m45a_retention_pin_is_distinct_from_steps_and_uses_a_separate_row_slot() {
        use super::PropertyRetentionAction as Row;
        assert_eq!(Row::Shorter.target(29, None), Some(Some(15)));
        assert_eq!(Row::Longer.target(29, None), Some(Some(30)));
        assert_eq!(Row::Longer.target(120, None), None);
        assert_eq!(Row::KeepCurrent.target(120, None), Some(Some(120)));
        assert_eq!(Row::ALL.map(Row::slot), [0, 2, 1, 3]);
        assert_eq!([Row::Shorter as i8, Row::Longer as i8, Row::Inherit as i8], [-1, 1, 0]);
    }

    #[test]
    fn w48_recording_choice_does_not_follow_a_different_game_or_language() {
        use super::recording_property_presentation_scope as scope;
        let first_visit = Id::new((1u32, 10u64));
        let next_visit = Id::new((2u32, 11u64));
        let shown = scope(first_visit, "en", "english");
        assert_eq!(shown, scope(first_visit, "en", "english"));
        assert_ne!(shown, scope(next_visit, "en", "english"));
        assert_ne!(shown, scope(first_visit, "fr", "english"));
        assert_ne!(shown, scope(first_visit, "en", "french"));
    }

    #[test]
    fn w50_recording_runtime_accepts_only_the_same_localized_live_scope() {
        use super::{recording_property_presentation_scope as scope,
            recording_property_presentation_is_current as current};
        let raw = Id::new((42u32, 101u64, 7u64, 8u64));
        let shown = Some(scope(raw, "en", "english"));
        // The old Save/Discard/Revoke path compared the raw Id to this
        // derived Id, so even a current same-session action always failed.
        assert_ne!(Some(raw), shown);
        assert!(current(shown, Some(raw), "en", "english"));

        for stale in [
            Id::new((43u32, 101u64, 7u64, 8u64)), // different app
            Id::new((42u32, 102u64, 7u64, 8u64)), // different owner
            Id::new((42u32, 101u64, 9u64, 8u64)), // new login
            Id::new((42u32, 101u64, 7u64, 9u64)), // new visit
        ] {
            assert!(!current(shown, Some(stale), "en", "english"));
        }
        assert!(!current(shown, Some(raw), "fr", "english"));
        assert!(!current(shown, Some(raw), "en", "french"));
        assert!(!current(shown, None, "en", "english"));
        assert!(!current(None, None, "en", "english"));
        assert!(!current(None, Some(raw), "en", "english"));
    }

    #[test]
    fn w48_recording_stacks_when_any_localized_lane_overflows() {
        use super::recording_property_stack as stack;
        assert!(!stack(70.0, 140.0, 86.0, 148.0, 90.0));
        assert!(stack(149.0, 140.0, 86.0, 148.0, 90.0));
        assert!(stack(70.0, 190.0, 86.0, 148.0, 90.0));
        assert!(stack(70.0, 140.0, 91.0, 148.0, 90.0));
    }

    #[test]
    fn w53_recording_properties_replay_hint_projects_live_bounded_duration_without_changing_settings() {
        use super::{recording_replay_instruction as generic, recording_replay_instruction_with_shortcut as property,
            RecordingCapabilityReadback, RecordingReadbackPhase as Phase, RecentRecordingState as Recent,
            RecordingMode, RecordingState};
        use crate::app::client_lifecycle::RecordingSaveFailure;
        let active = RecordingState::Recording { app_id: Some(7), started_unix_secs: 1 };
        let healthy = Phase::Healthy { started_unix_secs: 1 };
        let source = |phase, sealed_replay_ms| Some(RecordingCapabilityReadback { phase, sealed_replay_ms });
        let project = |target, readback, recent| property(target, RecordingMode::Background,
            Some(&active), readback, recent, Some("Shift+Ctrl+K"));
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut observed = Vec::new();
                for (ms, seconds) in [(2_000, "2"), (4_000, "4"), (29_999, "29.999"), (30_000, "30"), (u64::MAX, "30"), (1, "0.001")] {
                    let readback = source(healthy, Some(ms));
                    let (label, detail) = project(Some(7), readback, None).unwrap();
                    let expected = if ms >= 30_000 { i18n::t!("Save last 30 seconds").to_owned() }
                        else { i18n::t!("Save last {seconds}s", seconds = seconds).to_owned() };
                    assert_eq!(label, expected);
                    assert!(label.contains(seconds));
                    assert_eq!(generic(Some(7), RecordingMode::Background, Some(&active), readback, None).unwrap().0,
                        i18n::t!("Save up to 30 seconds of available footage"));
                    assert!(detail.contains("Shift+Ctrl+K"));
                    assert!(detail.contains(i18n::t!("Return to the game and press Guide + Select to save a clip.")));
                    let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                        for scale in [1.0, 1.42, 1.5] {
                            let layout = super::recording_property_info_layout(ui.painter(), &label, &detail,
                                egui::FontId::proportional(16.0 * scale), egui::FontId::proportional(12.0 * scale),
                                280.0, 64.0 * scale, scale, 14.0 * scale);
                            observed.push((layout.label.job.text.clone(), layout.value.job.text.clone(),
                                layout.label.elided || layout.value.elided, layout.height > 0.0));
                        }
                    });
                    textures.finish(&mut frame);
                    assert_eq!(observed.len(), 3);
                    assert!(observed.iter().all(|(l, d, elided, height)| l == &label && d == &detail && !*elided && *height));
                    observed.clear();
                }
            });
        }
        for readback in [None, source(healthy, None), source(healthy, Some(0)),
            source(Phase::Starting, Some(4_000)), source(Phase::RebuildingGameAudio, Some(30_000)),
            source(Phase::Stopping, Some(4_000)),
            source(Phase::Failed { reason: "Recording destination volume is full" }, Some(4_000))] {
            assert!(project(Some(7), readback, None).is_none());
        }
        let ready = source(healthy, Some(4_000));
        for target in [None, Some(8)] { assert!(project(target, ready, None).is_none()); }
        assert!(project(Some(7), ready, Some(Recent::Saving)).is_none());
        for reason in [RecordingSaveFailure::StorageLimit, RecordingSaveFailure::DestinationFull, RecordingSaveFailure::FilesystemQuota] {
            assert!(project(Some(7), ready, Some(Recent::Failed { reason })).is_none());
        }
        assert!(property(Some(7), RecordingMode::Manual, Some(&active), ready, None, None).is_none());
        assert!(property(Some(7), RecordingMode::Background, Some(&RecordingState::Saving), ready, None, None).is_none());
    }

    #[test]
    fn w50_recording_recent_clip_instruction_remains_readable_at_100_to_150_percent() {
        use super::recording_property_info_layout as layout;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let long = "Return to the game and press Guide + Select to save a clip. ".repeat(3);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            for scale in [1.0, 1.25, 1.5] {
                let label_font = egui::FontId::proportional(16.0 * scale);
                let value_font = egui::FontId::proportional(12.0 * scale);
                let short = layout(painter, "Mode", "Off", label_font.clone(),
                    value_font.clone(), 1000.0, 64.0 * scale, scale, 12.0 * scale);
                assert!(!short.stacked);
                assert_eq!(short.height, 64.0 * scale);
                let width = 280.0;
                for inset in [(12.0 * scale).min(width * 0.08), 14.0 * scale] {
                    let path = format!("/synthetic/{}/clip.mp4", "no_whitespace".repeat(25));
                    let path_info = layout(painter, "Destination", &path, label_font.clone(),
                        value_font.clone(), width, 64.0 * scale, scale, inset);
                    assert!(path_info.stacked && !path_info.value.elided);
                    assert_eq!(path_info.value.job.text, path);
                    assert!(path_info.value.size().x <= width - 2.0 * inset + 1.0);
                    let info = layout(painter, "Save recent clip", &long, label_font.clone(),
                        value_font.clone(), width, 64.0 * scale, scale, inset);
                    assert!(info.stacked);
                    assert!(!info.label.elided && !info.value.elided);
                    assert_eq!(info.value.job.text, long);
                    assert_eq!(info.pad, inset);
                    assert!(info.height + 0.01 >= info.label.size().y + info.value.size().y
                        + info.line_gap + 20.0 * scale);
                    assert!(info.value.size().x <= width - 2.0 * info.pad + 1.0);
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn m43b_recording_shortcut_retires_before_another_properties_visit() {
        use crate::app::ScreenshotUiScope;
        use crate::bigpicture::input::menu_chords::{
            draft, modal_fenced, queue_draft_pad, retain_draft, store_draft, take_draft_edge,
            Draft, DraftEdge, EditScope, MenuChords, Which,
        };
        use egui::{Context, Event, Key, Modifiers, RawInput, ViewportId};

        enum Exit {
            Confirm,
            Back,
            GameChange,
            FocusLoss,
        }

        let scope = EditScope {
            owner: ScreenshotUiScope::synthetic(11, 12, Some(13)),
            visit: 14,
            opened: 15,
            viewport: ViewportId::ROOT,
        };
        let committed = MenuChords::default();
        let mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let key = |pressed, repeat| Event::Key {
            key: Key::R, physical_key: None, pressed, repeat, modifiers: mods,
        };
        for exit in [Exit::Confirm, Exit::Back, Exit::GameChange, Exit::FocusLoss] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut output = ctx.run_ui(RawInput::default(), |ui| {
                let ctx = ui.ctx();
                store_draft(ctx, Some(Draft::new(
                    scope, Which::Manual, committed.clone(), ctx.cumulative_frame_nr(),
                )));
            });
            textures.finish(&mut output);

            let mut accepted = Vec::new();
            // One scope owns the fresh physical chord. Capturing it only
            // updates the review draft; no Confirm edge is emitted.
            let mut output = ctx.run_ui(RawInput {
                events: vec![Event::ModifiersChanged(mods), key(true, false)],
                ..Default::default()
            }, |ui| {
                let ctx = ui.ctx();
                let mut active = draft(ctx).unwrap();
                accepted.push(take_draft_edge(ctx, &mut active));
                store_draft(ctx, Some(active));
            });
            textures.finish(&mut output);
            assert_eq!(accepted, [DraftEdge::None]);
            let candidate = draft(&ctx).unwrap().replacement().unwrap();
            assert_eq!(candidate.get(Which::Manual).and_then(|chord| chord.recording_symbol()), Some('r'));
            for other in [Which::Guide, Which::Quick, Which::Recent] {
                assert_eq!(candidate.get(other), committed.get(other));
            }

            // Repeat while held must not change the candidate. For B, the
            // competing repeat and queued physical Cancel belong to one frame.
            let mut next = Vec::new();
            let mut keys_retired = false;
            let mut fenced = false;
            let mut observed = None;
            let mut output = ctx.run_ui(RawInput {
                events: if matches!(exit, Exit::FocusLoss) {
                    vec![key(true, true), Event::WindowFocused(false)]
                } else {
                    vec![key(true, true)]
                },
                ..Default::default()
            }, |ui| {
                let ctx = ui.ctx();
                // The root derives no editor scope at GameManage; focus
                // loss makes even the previous scope ineligible.
                let expected = (!matches!(exit, Exit::GameChange)).then_some(scope);
                if retain_draft(ctx, expected) {
                    if matches!(exit, Exit::Back) { queue_draft_pad(ctx, DraftEdge::Cancel); }
                    if let Some(mut active) = draft(ctx) {
                        let edge = take_draft_edge(ctx, &mut active);
                        observed = active.replacement();
                        next.push(edge);
                        if edge == DraftEdge::Cancel { store_draft(ctx, None); }
                        else { store_draft(ctx, Some(active)); }
                    }
                }
                fenced = modal_fenced(ctx);
                keys_retired = !ctx.input(|i| i.events.iter().any(|event| matches!(event, Event::Key { .. })));
            });
            textures.finish(&mut output);
            assert!(fenced && keys_retired);
            match exit {
                Exit::Back => assert_eq!(next, [DraftEdge::Cancel]),
                Exit::Confirm => assert_eq!(next, [DraftEdge::None]),
                Exit::GameChange | Exit::FocusLoss => assert!(next.is_empty()),
            }
            if matches!(exit, Exit::Back | Exit::Confirm) {
                assert_eq!(observed.as_ref(), Some(&candidate));
            }

            let mut confirmed = Vec::new();
            let mut output = ctx.run_ui(RawInput {
                events: vec![key(false, false), Event::ModifiersChanged(Modifiers::NONE)],
                ..Default::default()
            }, |ui| {
                if let Some(mut active) = draft(ui.ctx()) {
                    take_draft_edge(ui.ctx(), &mut active);
                    store_draft(ui.ctx(), Some(active));
                }
            });
            textures.finish(&mut output);

            // Releasing an old chord never reconstitutes its old draft. A
            // fresh A can confirm a replacement only on the surviving visit.
            let mut output = ctx.run_ui(RawInput::default(), |ui| {
                let ctx = ui.ctx();
                queue_draft_pad(ctx, DraftEdge::Confirm);
                if let Some(mut active) = draft(ctx)
                    && take_draft_edge(ctx, &mut active) == DraftEdge::Confirm
                {
                    confirmed.extend(active.replacement());
                    store_draft(ctx, None);
                }
            });
            textures.finish(&mut output);
            if matches!(exit, Exit::Confirm) { assert_eq!(confirmed, [candidate]); }
            else { assert!(confirmed.is_empty()); }
            assert!(draft(&ctx).is_none());
        }
    }

    #[test]
    fn m54l_recording_dual_chord_conflict_and_exit_keep_confirmed_pair() {
        use crate::app::ScreenshotUiScope;
        use crate::bigpicture::input::menu_chords::{
            draft, modal_fenced, queue_draft_pad, retain_draft, store_draft, take_draft_edge,
            Draft, DraftEdge, EditScope, MenuChords, Which,
        };
        use egui::{Context, Event, Key, Modifiers, RawInput, ViewportId};

        let mods = Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE };
        let key = |key, pressed, modifiers| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers,
        };
        let chord = |key| serde_json::from_value(serde_json::json!({
            "key": key, "shift": true, "ctrl": true, "alt": false,
        })).unwrap();
        let mut committed = MenuChords::default();
        committed.set(Which::Manual, Some(chord("R")));
        committed.set(Which::Recent, Some(chord("K")));
        for (first, other, collision, back) in [
            (Which::Manual, Which::Recent, Key::K, true),
            (Which::Recent, Which::Manual, Key::R, false),
        ] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let scope = EditScope {
                owner: ScreenshotUiScope::synthetic(11, 12, Some(13)),
                visit: 14, opened: 15, viewport: ViewportId::ROOT,
            };
            let reopened = EditScope { visit: 16, opened: 17, ..scope };
            let mut frame = |events: Vec<Event>, callback: &mut dyn FnMut(&Context)| {
                let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                    let ctx = ui.ctx();
                    if ctx.current_pass_index() == 0 && !ctx.will_discard() {
                        callback(ctx);
                    }
                });
                textures.finish(&mut out);
            };

            frame(vec![], &mut |ctx| {
                store_draft(ctx, Some(Draft::new(
                    scope, first, committed.clone(), ctx.cumulative_frame_nr(),
                )));
            });
            let mut captured = None;
            frame(vec![Event::ModifiersChanged(mods), key(collision, true, mods)], &mut |ctx| {
                if let Some(mut active) = draft(ctx) {
                    let edge = take_draft_edge(ctx, &mut active);
                    captured = Some((edge, active.conflict, active.replacement(), modal_fenced(ctx)));
                    store_draft(ctx, Some(active));
                }
            });
            assert_eq!(captured, Some((DraftEdge::None, true, None, true)));
            let mut blocked = false;
            frame(vec![key(collision, false, mods), Event::ModifiersChanged(Modifiers::NONE)], &mut |ctx| {
                if draft(ctx).is_some() {
                    queue_draft_pad(ctx, DraftEdge::Confirm);
                    if let Some(mut queued) = draft(ctx) {
                        let edge = take_draft_edge(ctx, &mut queued);
                        blocked = edge == DraftEdge::Confirm && queued.replacement().is_none();
                        store_draft(ctx, Some(queued));
                    }
                }
            });
            assert!(blocked, "a conflict cannot produce a replacement even on Confirm");

            // The same key is a real recording shortcut in the committed pair.
            // B and a side-rail scope change both drain it without dispatch.
            let mut exit = None;
            frame(vec![Event::ModifiersChanged(mods), key(collision, true, mods)], &mut |ctx| {
                let retained = retain_draft(ctx, back.then_some(scope));
                let mut edge = DraftEdge::None;
                if retained && back {
                    queue_draft_pad(ctx, DraftEdge::Cancel);
                    if let Some(mut active) = draft(ctx) {
                        edge = take_draft_edge(ctx, &mut active);
                        if edge == DraftEdge::Cancel {
                            store_draft(ctx, None);
                        }
                    }
                }
                let drained = !ctx.input(|i| i.events.iter().any(|event| matches!(event, Event::Key { .. })));
                exit = Some((retained, edge, drained, modal_fenced(ctx)));
            });
            assert_eq!(exit, Some((back, if back { DraftEdge::Cancel } else { DraftEdge::None }, true, true)));
            assert!(draft(&ctx).is_none());
            assert_eq!(committed.matches_recording(Key::R, mods), Some(Which::Manual));
            assert_eq!(committed.matches_recording(Key::K, mods), Some(Which::Recent));

            let mut original = None;
            frame(vec![key(collision, false, mods), Event::ModifiersChanged(Modifiers::NONE)], &mut |ctx| {
                let fresh = Draft::new(reopened, other, committed.clone(), ctx.cumulative_frame_nr());
                original = fresh.replacement();
                store_draft(ctx, Some(fresh));
            });
            assert_eq!(original.as_ref(), Some(&committed));
            let mut changed = None;
            frame(vec![Event::ModifiersChanged(mods), key(Key::L, true, mods)], &mut |ctx| {
                if let Some(mut active) = draft(ctx) {
                    let edge = take_draft_edge(ctx, &mut active);
                    changed = Some((edge, active.replacement()));
                    store_draft(ctx, Some(active));
                }
            });
            let (edge, replacement) = changed.unwrap();
            assert_eq!(edge, DraftEdge::None, "capture alone is not confirmation");
            let replacement = replacement.unwrap();
            assert_eq!(replacement.matches_recording(Key::L, mods), Some(other));
            assert_eq!(replacement.get(first), committed.get(first));
            assert_eq!(replacement.get(Which::Guide), committed.get(Which::Guide));
            assert_eq!(replacement.get(Which::Quick), committed.get(Which::Quick));
            let default = MenuChords::default();
            assert!(default.get(Which::Manual).is_none() && default.get(Which::Recent).is_none());
        }
    }

    #[test]
    fn w52_recording_properties_reject_discarded_and_replayed_input_passes() {
        use super::recording_property_input_pass as accepts;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut passes = 0;
        let mut accepted = 0;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() == 0 {
                assert!(accepts(ctx));
                ctx.request_discard("synthetic recording properties relayout");
                assert!(ctx.will_discard());
            }
            if accepts(ctx) {
                accepted += 1;
            }
            passes += 1;
        });
        textures.finish(&mut output);
        assert_eq!((passes, accepted), (2, 0));

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(accepts(ui.ctx()), "new frame can accept fresh input");
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w51_recording_choice_exit_never_reanchors_an_obsolete_policy() {
        use super::recording_property_exit_focus as focus;
        let policy=Id::new("current-policy");
        let settings=Id::new("current-settings");
        assert_eq!(focus(true,true,policy,settings),Some(policy));
        assert_eq!(focus(true,false,policy,settings),Some(settings));
        assert_eq!(focus(false,true,policy,settings),None);
        assert_eq!(focus(false,false,policy,settings),None);
    }

    #[test]
    fn w51_recording_long_action_rows_have_measured_complete_review_geometry() {
        use super::{recording_property_action_layout as layout, recording_property_review_visible as visible};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let long="Review and confirm the exact recording authorization for this game";
        let value="Include game audio only after the explicit reviewed choice";
        let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
            for s in [1.0,1.25,1.5] {
                let font=egui::FontId::proportional(16.0*s);
                let wide=layout(ui.painter(),"Stop recording","Stop recording",font.clone(),1100.0,64.0*s,s);
                assert!(!wide.stacked && !wide.button_only);
                let button=layout(ui.painter(),long,long,font.clone(),280.0,64.0*s,s);
                assert!(button.stacked && button.button_only && !button.button.elided);
                assert_eq!(button.button.job.text,long);
                let confirm=layout(ui.painter(),long,value,font,280.0,64.0*s,s);
                assert!(confirm.stacked && !confirm.button_only && !confirm.label.elided && !confirm.button.elided);
                assert_eq!(confirm.label.job.text,long);
                assert_eq!(confirm.button.job.text,value);
                assert!(confirm.height>=confirm.label.size().y+confirm.gap+confirm.button_height+20.0*s);
                let gap=6.0*s;
                let top=10.0;
                let heights=[button.height,confirm.height];
                let second_y=top+button.height+gap;
                let complete=egui::Rect::from_min_size(egui::pos2(0.0,second_y),egui::vec2(280.0,confirm.height+1.0));
                let clipped=egui::Rect::from_min_size(complete.min,egui::vec2(280.0,confirm.height-1.0));
                assert!(visible(0.0,top,280.0,&heights,gap,complete,complete));
                assert!(!visible(0.0,top,280.0,&heights,gap,complete,clipped));
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w42_properties_recording_return_and_other_review_never_offer_new_review() {
        assert_eq!(Input { current: true, can_review: true, awaiting_return: true,
            ..Input::default() }.rows(), Rows::AwaitingReturn);
        assert_eq!(Input { current: true, can_review: true, other_review: true,
            ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, can_review: true, ..Input::default() }.rows(), Rows::Review);
    }

    #[test]
    fn w42_properties_recording_revocation_then_recovery_never_inherits_active_controls() {
        assert_eq!(Input { manual: true, manual_ticket: Some(7), active: true, can_revoke: true,
            can_review: true, ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, manual: true, manual_ticket: Some(7),
            ..Input::default() }.rows(), Rows::ManualTicket(7));
        assert_eq!(Input { current: true, manual: true, can_revoke: true,
            ..Input::default() }.rows(), Rows::None);
        assert_eq!(Input { current: true, manual: true, can_revoke: true, active: true,
            ..Input::default() }.rows(), Rows::Revoke);
        assert_eq!(Input { current: true, can_revoke: true, ..Input::default() }.rows(), Rows::Revoke);
    }

    #[test]
    fn w42_properties_recording_audio_toggle_preserves_focus_but_not_gesture() {
        let scope = Id::new("synthetic-recording-visit");
        let off = Rows::Confirm { audio_available: true, audio: false };
        let on = Rows::Confirm { audio_available: true, audio: true };
        assert_ne!(scope.with(off), scope.with(on));
        assert!(!on.should_retire(Some(Row::Audio.id(42)), 42,
            Some(off.focus_scope(scope)), Some(on.focus_scope(scope))));
    }

    #[test]
    fn w42_properties_recording_retire_only_owned_or_rebound_focus() {
        let old = Some(Id::new((1, Rows::Revoke)));
        let new = Some(Id::new((2, Rows::Revoke)));
        let focus = Some(Row::Revoke.id(42));
        assert!(Rows::None.should_retire(focus, 42, old, None));
        assert!(Rows::Revoke.should_retire(focus, 42, old, new));
        assert!(!Rows::Revoke.should_retire(focus, 42, new, new));
        assert!(!Rows::None.should_retire(focus, 43, old, None));
        assert!(Rows::Confirm { audio_available: false, audio: false }
            .should_retire(Some(Row::Audio.id(42)), 42, new, new));
    }

    #[test]
    fn w53_recording_existing_policy_paints_current_cue_without_moving_the_target() {
        use super::{
            GameRecordingPolicy as P, RecordingMode as M, RecordingPropertyPresentation as Pres,
            paint_recording_property_existing_cue as paint_cue, recording_property_card_cue,
            recording_property_policy_detail as detail, recording_mode_short_label as mode_name,
        };
        use egui::{Color32, FontId, Pos2, RawInput, Rect, Shape, pos2, vec2};

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 560.0));
                for (s, width) in [(1.0, 560.0), (1.42, 295.0), (1.5, 248.0)] {
                    let face = Rect::from_min_size(pos2(12.0, 16.0), vec2(width, 60.0 * s));
                    let unavailable = i18n::t!("Capture settings unavailable");
                    let busy = i18n::t!("Changing recording mode ends the current authorization.");
                    for (pres, mode, saved, base, tail) in [
                        (Pres::GamePolicy, M::Manual, Some(Ok(P::Inherit)), busy,
                            Some(format!("{} · {}", i18n::t!("Default"), mode_name(M::Manual)))),
                        (Pres::GamePolicy, M::Background, Some(Ok(P::Inherit)), busy,
                            Some(format!("{} · {}", i18n::t!("Default"), mode_name(M::Background)))),
                        (Pres::GamePolicy, M::Background, Some(Ok(P::RequestManual)), busy,
                            Some(format!("{} · {}", i18n::t!("Custom"), mode_name(M::Manual)))),
                        (Pres::Unavailable, M::Off, Some(Err("unavailable")), unavailable, None),
                    ] {
                        let observed = detail(pres, mode, saved);
                        let cue = recording_property_card_cue(
                            base, observed.as_ref().map(|(l, v)| (*l, v.as_str())),
                        );
                        for covered in [false, true] {
                            let mut next_y = face.bottom();
                            let clip = if covered { face } else { screen };
                            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen),
                                ..Default::default() }, |ui| {
                                next_y = paint_cue(ui.painter(), face, clip, &cue,
                                    FontId::proportional(15.0 * s), s, Color32::WHITE);
                            });
                            textures.finish(&mut output);
                            let draws: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                                Shape::Text(text) if text.galley.job.text == cue => Some((shape, text)),
                                _ => None,
                            }).collect();
                            assert!(next_y > face.bottom());
                            if covered {
                                assert!(draws.is_empty());
                            } else {
                                assert_eq!(draws.len(), 1);
                                let (shape, text) = draws[0];
                                assert!(!text.galley.elided);
                                assert!(shape.clip_rect.top() >= face.bottom());
                                assert!(text.galley.size().x <= face.width() + 0.5);
                                assert!(text.pos.y + text.galley.size().y <= next_y + 0.5);
                                assert!(text.galley.job.text.starts_with(base));
                                match &tail {
                                    Some(tail) => assert!(text.galley.job.text.ends_with(tail)),
                                    None => assert_eq!(text.galley.job.text, base),
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn m28c_policy_detail_and_focus_follow_global_off_to_manage_return_path() {
        use super::{
            GameRecordingPolicy as P, RecordingCapabilityReadback, RecordingMode as M,
            RecordingPropertyPresentation as Pres, RecordingReadbackPhase as Phase, RecordingState,
            recording_property_card_cue, recording_property_policy_detail as detail,
            recording_property_stale_focus_target as stale_focus,
            recording_replay_instruction_with_shortcut as replay_with_shortcut,
        };
        // 1. Global Off: Inherit stays clean; Custom surfaces saved preference.
        assert_eq!(detail(Pres::MasterOff, M::Off, Some(Ok(P::Inherit))), None);
        assert_eq!(detail(Pres::MasterOff, M::Off, None), None);
        let (_, saved) = detail(Pres::MasterOff, M::Off, Some(Ok(P::RequestBackground))).unwrap();
        assert!(saved.contains(i18n::t!("Custom")) && saved.contains(i18n::t!("Background recording")));

        // 2. After Manage -> Background / Manual -> Return: Default vs Custom follow latest mode.
        let (_, inherit_bg) = detail(Pres::GamePolicy, M::Background, Some(Ok(P::Inherit))).unwrap();
        assert!(inherit_bg.contains(i18n::t!("Default")) && inherit_bg.contains(i18n::t!("Background")));
        let (_, inherit_manual) = detail(Pres::GamePolicy, M::Manual, Some(Ok(P::Inherit))).unwrap();
        assert!(inherit_manual.contains(i18n::t!("Default")) && inherit_manual.contains(i18n::t!("Manual")));
        let (_, custom_off) = detail(Pres::GamePolicy, M::Background, Some(Ok(P::Disabled))).unwrap();
        assert!(custom_off.contains(i18n::t!("Custom")) && custom_off.contains(i18n::t!("Off")));
        let (_, custom_bg) = detail(Pres::GamePolicy, M::Manual, Some(Ok(P::RequestBackground))).unwrap();
        assert!(custom_bg.contains(i18n::t!("Custom")) && custom_bg.contains(i18n::t!("Background")));
        assert_eq!(detail(Pres::Unavailable, M::Background, None), None);

        // 3. Replay hint appends committed custom shortcut while preserving default Guide + Select.
        let active = RecordingState::Recording { app_id: Some(7), started_unix_secs: 1 };
        let ready = Some(RecordingCapabilityReadback {
            phase: Phase::Healthy { started_unix_secs: 1 },
            sealed_replay_ms: Some(4_000),
        });
        let (_, default_hint) = replay_with_shortcut(Some(7), M::Background, Some(&active), ready, None, None).unwrap();
        assert!(default_hint.contains("Guide + Select") && !default_hint.contains("Shift+Ctrl+K"));
        let (_, custom_hint) = replay_with_shortcut(
            Some(7), M::Background, Some(&active), ready, None, Some("Shift+Ctrl+K"),
        ).unwrap();
        for ms in [0,29_999] {
            let warming=Some(RecordingCapabilityReadback{phase:Phase::RebuildingGameAudio,sealed_replay_ms:Some(ms)});
            assert_eq!(super::recording_live_label(warming),Some(i18n::t!("Rebuilding game audio. Saving needs a new complete 30-second window.")));
            assert!(replay_with_shortcut(Some(7), M::Background, Some(&active), warming, None, None).is_none());
        }
        let complete=Some(RecordingCapabilityReadback{phase:Phase::Healthy{started_unix_secs:1},sealed_replay_ms:Some(30_000)});
        assert!(replay_with_shortcut(Some(7), M::Background, Some(&active),complete,None,None).is_some());
        for reason in ["game playback changed audio output","game playback is muted","private fixture"] {
            let failed=Some(RecordingCapabilityReadback{phase:Phase::Failed{reason},sealed_replay_ms:Some(0)});
            assert_eq!(super::recording_live_label(failed),Some(super::recording::capture_unavailable_label(reason)));
            assert!(replay_with_shortcut(Some(7),M::Background,Some(&active),failed,None,None).is_none());
        }
        assert!(custom_hint.contains("Guide + Select") && custom_hint.contains("Shift+Ctrl+K"));

        // 4. Stale focus reconciliation follows latest policy_ready & media_available.
        let policy_id = Id::new("policy");
        let settings_id = Id::new("settings");
        let media_id = Id::new("media");
        assert_eq!(stale_focus(Some(settings_id), true, false, false, policy_id, settings_id, media_id), None);
        assert_eq!(stale_focus(Some(settings_id), true, true, true, policy_id, settings_id, media_id), None);
        assert_eq!(stale_focus(Some(policy_id), true, true, true, policy_id, settings_id, media_id), None);
        assert_eq!(stale_focus(Some(policy_id), true, false, false, policy_id, settings_id, media_id),
            Some(Some(settings_id)));
        assert_eq!(stale_focus(Some(media_id), true, false, false, policy_id, settings_id, media_id),
            Some(Some(settings_id)));
        assert_eq!(stale_focus(Some(media_id), true, true, false, policy_id, settings_id, media_id),
            Some(Some(policy_id)));
        assert_eq!(stale_focus(Some(media_id), false, true, false, policy_id, settings_id, media_id),
            Some(None));

        // 5. Multi-scale wrapping check (100% / 125% / 150%) for Default/Custom cue.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cue = recording_property_card_cue(i18n::t!("Capture settings"), Some((i18n::t!("Recording mode"), &inherit_bg)));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0f32, 1.25, 1.5] {
                let galley = super::super::property_input::recording_wrapped_galley(
                    ui.painter(), &cue, egui::FontId::proportional(14.0 * scale), 200.0,
                );
                assert!(!galley.elided && galley.size().x <= 201.0 && galley.size().y > 0.0);
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn m52f_recording_neutral_drain_repaint_never_reopens_same_frame() {
        use super::{RecordingPropertyAvailability as Gate, recording_property_input_pass};
        use egui::{Event, Modifiers, PointerButton, RawInput, Rect, Pos2, pos2, vec2};
        let ctx = egui::Context::default();
        ctx.options_mut(|opts| opts.max_passes = 2.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let scope = Id::unique("recording-neutral-drain-repaint");
        let at = pos2(400.0, 260.0);
        let button = |pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut gate = None;
        let mut frame_visible = Vec::new();
        let steps = [
            (vec![], true, false), // initial snapshot warms, no input
            (vec![Event::PointerMoved(at), button(true)], true, false),
            (vec![], false, false), // manager busy while the old touch is held
            (vec![], true, false), // same visit recovers while still held
            (vec![button(false)], true, false),
            (vec![], true, true), // neutral drain; text/layout asks for rerun
            (vec![button(true)], true, false), // next frame is genuinely new
        ];
        for (events, available, rerun) in steps {
            let mut readiness = Vec::new();
            let mut accepted = Vec::new();
            let mut output = ctx.run_ui(RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let ctx = ui.ctx();
                let frame = ctx.cumulative_frame_nr();
                let pointer_active=ui.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
                    || i.pointer.primary_released() || i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})));
                let (next, ready) = Gate::observe(gate, scope, frame, available, pointer_active);
                gate = Some(next);
                readiness.push(ready);
                if rerun && ctx.current_pass_index() == 0 {
                    ctx.request_discard("synthetic recording text reflow");
                }
                accepted.push(ready && recording_property_input_pass(ctx));
            });
            textures.finish(&mut output);
            if rerun {
                // Outer input-pass policy is still a distinct defense. The
                // recovery witness itself must never change in this frame.
                assert_eq!(accepted, [false, false]);
            }
            frame_visible.push(readiness);
        }
        assert_eq!(frame_visible, vec![
            vec![false], vec![true], vec![false], vec![false], vec![false],
            vec![false,false], vec![true],
        ]);
    }

    #[test]
    fn m52f_recording_neutral_drain_duplicate_first_pass_observation_is_sticky() {
        use super::RecordingPropertyAvailability as Gate;
        let scope = Id::unique("recording-recovery-first-pass");
        let (gate, _) = Gate::observe(None,scope,20,false,true);
        let (gate, ready) = Gate::observe(Some(gate),scope,21,true,true);
        assert!(!ready);
        let (gate, ready) = Gate::observe(Some(gate),scope,22,true,false);
        assert!(!ready);
        // Even repeated observations from the same logical paint cannot
        // turn the neutral recovery into transferable input authority.
        let (gate, ready) = Gate::observe(Some(gate),scope,22,true,false);
        assert!(!ready);
        let (gate, ready) = Gate::observe(Some(gate),scope,22,true,true);
        assert!(!ready);
        let (gate, ready) = Gate::observe(Some(gate),scope,23,true,false);
        assert!(!ready);
        assert!(Gate::observe(Some(gate),scope,24,true,true).1);
    }
}
