//! Input/row projection for Steam GameMode Properties > Game Recording.
//! Passive readback and explicit account-scoped policy warmup; no media, capture permissions or persistence writes.

use egui::Id;
use model::AppId;
use crate::bigpicture::system::recording::{RecordingManager, RecordingMode, RecordingState};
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

pub(in crate::bigpicture) fn try_recording_property_config() -> Option<(RecordingMode, u16)> {
    recording_property_try_observe(RecordingManager::try_global(), |manager|
        (manager.config().mode, manager.config().buffer_minutes))
}

pub(in crate::bigpicture) fn try_recording_property_snapshot(app: &SteamApp)
    -> Option<(RecordingMode, u16, RecordingControlSnapshot, Option<&'static str>)>
{
    recording_property_try_observe(RecordingManager::try_global(), |manager| {
        let config = manager.config();
        let ctl = project_recording_controls(app, RecordingSurface::Settings, manager, true)?;
        let backend_unavailable = if matches!(ctl.state.as_ref(), Some(RecordingState::Idle))
            && ctl.can_review && !ctl.reviewing && !ctl.awaiting_return
            && !ctl.review_elsewhere && ctl.manual_ticket.is_none()
        {
            app.recording_ui.target(recording_identity(app)).and_then(|scope|
                manager.try_qam_readback(scope).and_then(|(_, readiness)| readiness.err()))
        } else { None };
        Some((config.mode, config.buffer_minutes, ctl, backend_unavailable))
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
        let blocked_frame=!available || changed || adjacent.is_some_and(|old|
            old.frame==frame && old.blocked_frame);
        let held=prior.is_some_and(|old| old.wait_pointer_up) || (blocked_frame && pointer_active);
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
struct PolicyWarmPending {
    key:RecordingPolicyWarmKey,
    deadline:Instant,
    receiver:mpsc::Receiver<PolicyWarmResult>,
    result:Option<PolicyWarmResult>,
    returned_frame:Option<u64>,
    retired:bool,
}
impl PolicyWarmPending {
    fn observe(&mut self, current:Option<RecordingPolicyWarmKey>, frame:u64,
        direct_return:bool, now:Instant)
    {
        let continuous=self.returned_frame.map_or(direct_return,|last|
            frame>=last && frame-last<=1);
        if current!=Some(self.key) || now>=self.deadline || !continuous {
            self.retired=true;
        }
        self.returned_frame=Some(frame);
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
static POLICY_WARM:OnceLock<Mutex<Option<PolicyWarmPending>>>=OnceLock::new();

pub(in crate::bigpicture) fn start_recording_policy_warm(key:RecordingPolicyWarmKey,ctx:&egui::Context) {
    if key.owner==0 || key.login==0 || key.app==0 {return;}
    {
        // Explicit user navigation may initialize only the in-memory policy
        // registry. Passive poll never calls get_or_init.
        let Ok(cache)=game_recording_policy_cache().try_lock() else{return;};
        if cache.contains_key(&key.owner){return;}
    }
    let Ok(mut slot)=POLICY_WARM.get_or_init(Default::default).try_lock() else{return;};
    if let Some(old)=slot.as_mut() {
        // Even a departed or timed-out read still owns the one worker slot
        // until it naturally completes; never pile up background disk reads.
        if !old.collect(){old.retired|=old.key!=key;return;}
        if old.key==key && !old.retired{return;}
        *slot=None;
    }
    let (tx,receiver)=mpsc::sync_channel(1);
    let repaint=ctx.clone();
    if std::thread::Builder::new().name("recording-policy-readback".into()).spawn(move||{
        // Real existing read-only policy parser, performed without any
        // registry or recording lock. No manager init or stored value write.
        let result=read_game_recording_policy(key.owner);
        let _=tx.try_send(result);
        repaint.request_repaint();
    }).is_err(){return;}
    *slot=Some(PolicyWarmPending{key,deadline:Instant::now()+Duration::from_secs(15),
        receiver,result:None,returned_frame:None,retired:false});
}

fn publish_policy_warm(cache:&Mutex<std::collections::BTreeMap<u64,PolicyWarmResult>>,
    pending:&mut PolicyWarmPending)->bool
{
    if pending.retired{return true;}
    let Ok(mut policies)=cache.try_lock() else{return false;};
    if policies.contains_key(&pending.key.owner){return true;}
    if let Some(result)=pending.result.take(){
        // A newer owner CAS/cache load wins. Never replace it with old disk.
        policies.entry(pending.key.owner).or_insert(result);
        true
    } else {false}
}

/// Only called by the real recording Properties body, never by the worker.
/// If navigation/account changed, the worker result cannot become cache data.
pub(in crate::bigpicture) fn poll_recording_policy_warm(current:Option<RecordingPolicyWarmKey>,frame:u64,direct_return:bool) {
    let Some(slot)=POLICY_WARM.get() else{return;};
    let Ok(mut slot)=slot.try_lock() else{return;};
    let Some(pending)=slot.as_mut() else{return;};
    pending.observe(current,frame,direct_return,Instant::now());
    if !pending.collect(){return;}
    if pending.retired || GAME_RECORDING_POLICIES.get().is_some_and(|cache|publish_policy_warm(cache,pending)){*slot=None;}
}

/// The chord runs in the uncovered game. A terminal receipt is independent
/// of the next shortcut, while a pending save still occupies the worker.
pub(in crate::bigpicture) fn recording_replay_instruction(
    target: Option<AppId>,
    mode: RecordingMode,
    state: Option<&RecordingState>,
    recent: Option<&RecentRecordingState>,
) -> Option<(&'static str, &'static str)> {
    let game = target?;
    (mode == RecordingMode::Background
        && matches!(state, Some(RecordingState::Recording { app_id: Some(id), .. }) if *id == game)
        && !matches!(recent, Some(RecentRecordingState::Saving)))
        .then(|| (
            i18n::t!("Save up to 30 seconds of available footage"),
            i18n::t!("Return to the game and press Guide + Select to save a clip."),
        ))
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

#[cfg(test)]
mod tests {
    use super::{RecordingPropertyInput as Input, RecordingPropertyRow as Row, RecordingPropertyRows as Rows};
    use egui::Id;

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
            tx.try_send(Ok(BTreeMap::from([(42,P::RequestBackground)]))).ok().unwrap();
            PolicyWarmPending{key,deadline:now+Duration::from_secs(15),receiver,result:None,returned_frame:None,retired:false}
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
        assert_eq!(cache.lock().unwrap()[&7].as_ref().unwrap()[&42],P::RequestBackground);
        cache.lock().unwrap().insert(7,Ok(BTreeMap::from([(42,P::RequestManual)])));
        let mut late=make(); assert!(late.collect());
        assert!(publish_policy_warm(&cache,&mut late));
        assert_eq!(cache.lock().unwrap()[&7].as_ref().unwrap()[&42],P::RequestManual);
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
    fn w52_replay_hint_survives_a_receipt_only_for_the_active_background_game() {
        use super::{recording_replay_instruction as hint, RecentRecordingState, RecordingMode::*, RecordingState};
        let active = RecordingState::Recording { app_id: Some(7), started_unix_secs: 1 };
        let saved = RecentRecordingState::Saved { duration_ms: 12_345 };
        let initial = hint(Some(7), Background, Some(&active), None);
        assert_eq!(initial, Some((
            i18n::t!("Save up to 30 seconds of available footage"),
            i18n::t!("Return to the game and press Guide + Select to save a clip."),
        )));
        assert_eq!(hint(Some(7), Background, Some(&active), Some(&saved)), initial);
        let failed = RecentRecordingState::Failed {
            reason: crate::app::client_lifecycle::RecordingSaveFailure::Writeback,
        };
        assert_eq!(hint(Some(7), Background, Some(&active), Some(&failed)), initial);
        assert!(hint(Some(7), Background, Some(&active), Some(&RecentRecordingState::Saving)).is_none());
        for mode in [Manual, Off] {
            assert!(hint(Some(7), mode, Some(&active), Some(&saved)).is_none());
        }
        for target in [None, Some(8)] {
            assert!(hint(target, Background, Some(&active), Some(&saved)).is_none());
        }
        for stopped in [
            RecordingState::Idle,
            RecordingState::Saving,
            RecordingState::Unavailable { reason: "Recording authorization revoked" },
        ] {
            assert!(hint(Some(7), Background, Some(&stopped), Some(&saved)).is_none());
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
    fn w50_recording_recent_clip_instruction_remains_readable_at_100_to_150_percent() {
        use super::recording_property_info_layout as layout;
        let ctx = egui::Context::default();
        let long = "Return to the game and press Guide + Select to save a clip. ".repeat(3);
        ctx.run_ui(egui::RawInput::default(), |ui| {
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
        }).textures_delta.clear();
    }

    #[test]
    fn w52_recording_properties_reject_discarded_and_replayed_input_passes() {
        use super::recording_property_input_pass as accepts;
        let ctx = egui::Context::default();
        let mut passes = 0;
        let mut accepted = 0;
        ctx.run_ui(egui::RawInput::default(), |ui| {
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
        }).textures_delta.clear();
        assert_eq!((passes, accepted), (2, 0));

        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(accepts(ui.ctx()), "new frame can accept fresh input");
        }).textures_delta.clear();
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
        output.textures_delta.clear();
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
}
