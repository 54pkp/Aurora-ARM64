//! Pure chooser mapping for the versioned exact IMU/base-set editor.
use super::*;
use client::pads::{GyroActivationCapability, GyroEditorCapabilities, ScopedGyroGate, ScopedGyroResponse};
use client::pads::gyro::{GyroActivation, activation_buttons};
use super::super::controller_view::activation_label;

// A calibration connection proof is independent of the editor visit that
// authorized its capture. A valid sensor cannot finish a retired editor.
#[derive(Clone, Copy)]
pub(super) struct CalibrationLease {
    visit: Visit,
    epoch: u64,
    stamp: (u64, u64, u64, u64),
}

impl CalibrationLease {
    pub(super) fn new(visit: Visit, epoch: u64, stamp: (u64, u64, u64, u64)) -> Self {
        Self { visit, epoch, stamp }
    }

    pub(super) fn current(
        self, visit: Visit, epoch: u64, stamp: (u64, u64, u64, u64),
    ) -> bool {
        self.visit == visit && self.epoch == epoch && self.stamp == stamp
    }

    pub(super) fn retain_current(
        lease: &mut Option<Self>, visit: Visit, epoch: u64,
        stamp: (u64, u64, u64, u64), endpoint_current: bool,
    ) -> bool {
        let current = endpoint_current && lease.is_some_and(|lease| lease.current(visit, epoch, stamp));
        if !current { *lease = None; }
        current
    }
}

pub(super) fn calibration_stamp(f: &Frame, id: AppId) -> (u64, u64, u64, u64) {
    (f.app.state.launch_epoch, f.app.qam_identity_epochs().0,
        client::preferences_revision(), client::ActionSetSummary::selection_revision(id))
}

pub(super) fn scope_for_document(base:serde_json::Value, doc:&LayoutDocument, cfg:&GameControllerConfig)->Option<serde_json::Value>{
    let (_,sets)=client::parse_vdf_summary(&doc.write());
    let mut identities=cfg.action_set_history.clone();
    if let Some(scope)=cfg.action_set_scope.as_ref().filter(|scope|!identities.contains(scope)){identities.push(scope.clone());}
    let selected=client::pads::selected_gyro_scope_for_review(&base,doc,&sets,&identities,&cfg.native_axes);
    if selected.is_none() && client::pads::gyro_scope_needs_exact_set(&cfg.native_axes,&base){return None;}
    selected.or(Some(base))
}
/// Targets are captured only on opening/revalidating an edit, never from the
/// current output stack. An imported name without a unique preset is absent.
pub(super) fn edit_targets(parent:&serde_json::Value,doc:&LayoutDocument,cfg:&GameControllerConfig)->Vec<serde_json::Value>{
    if !is_set(parent) || client::pads::gyro_source_review_pending(&cfg.native_axes,parent){return vec![];}
    let layers=client::pads::gyro_edit_layer_scopes(parent,doc);
    if layers.is_empty(){return vec![];}
    std::iter::once(parent.clone()).chain(layers).collect()
}
pub(super) fn target_labels(ticket:&ScopedAxisEdit)->Vec<String>{
    ticket.gyro_targets.iter().map(|s|{
        let (kind,name)=s["gyro_layer"].as_str().map(|name|(t!("Action layer"),name))
            .unwrap_or((t!("Action set"),s["set"].as_str().unwrap_or("")));
        format!("{kind}: {name}{}",if *s==ticket.scope{format!(" · {}",t!("Current"))}else{String::new()})
    }).collect()
}
pub(super) fn pick(ticket:&mut ScopedAxisEdit,target:&serde_json::Value)->bool{
    if !ticket.gyro || !ticket.gyro_targets.contains(target){return false;}
    let Some(tuning)=NativeAxisGroup::desired(ticket.visit.game,&ticket.expected.native_axes,target)else{return false;};
    ticket.scope=target.clone();ticket.tuning=tuning;true
}
fn is_set(scope:&serde_json::Value)->bool{scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)}
fn inherited_mode(cfg:&GameControllerConfig, id:AppId, scope:&serde_json::Value)->GyroBehaviorMode{
    if scope.get("gyro_layer").is_some() && let Some(parent)=client::pads::gyro_parent_scope(scope) &&
        let Some(t)=NativeAxisGroup::desired(id,&cfg.native_axes,&parent) && t.gyro_mode!=ScopedGyroMode::Inherit {
        return GyroBehaviorMode::from_scoped(t.gyro_mode);
    }
    let old=client::pads::gyro_device_scope(scope).and_then(|base|NativeAxisGroup::desired(id,&cfg.native_axes,&base))
        .map(|t|GyroBehaviorMode::from_scoped(t.gyro_mode)).unwrap_or_default();
    if old!=GyroBehaviorMode::Inherit{old}else{cfg.gyro_behavior}
}
pub(super) fn saved_label(mode:GyroBehaviorMode,scope:&serde_json::Value,cfg:&GameControllerConfig,id:AppId)->String{
    if client::pads::gyro_source_review_pending(&cfg.native_axes,scope){return t!("Unavailable").into();}
    if !is_set(scope){return mode.label().into();}
    let Some(tuning)=NativeAxisGroup::desired(id,&cfg.native_axes,scope) else{return t!("Unavailable").into();};
    // Keep the exact saved gate for editing, but an explicit local Off
    // must not advertise that dormant gate as activation on the return card.
    if mode == GyroBehaviorMode::Off { return mode.label().into(); }
    format!("{} · {}: {}",mode.label(),t!("Activation"),activation_label(tuning.gyro_gate))
}
// The quick row shows the saved output mode, and only a valid activation
// setting for the same active-capable mode. Off/Inherit cannot promise an
// active gate, and replacement-source review must still show Unavailable.
pub(super) fn overview_saved_label(mode: GyroBehaviorMode, scope: &serde_json::Value,
    cfg: &GameControllerConfig, id: AppId) -> String {
    if client::pads::gyro_source_review_pending(&cfg.native_axes, scope) {
        return t!("Unavailable").to_owned();
    }
    if !is_set(scope) || matches!(mode, GyroBehaviorMode::Off | GyroBehaviorMode::Inherit) {
        return mode.label().to_owned();
    }
    let Some(tuning) = NativeAxisGroup::desired(id, &cfg.native_axes, scope) else {
        return t!("Unavailable").to_owned();
    };
    let gate = tuning.gyro_gate.filter(|gate| gate.valid());
    gate.map_or_else(|| mode.label().to_owned(), |gate|
        format!("{} \u{00b7} {} \u{00b7} {}: {}", mode.label(), t!("Saved"), t!("Activation"), activation_label(Some(gate))))
}

// Only this native activation editor owns a candidate. Keep its ticket's
// original tuning immutable: the ordinary scoped writer compares it with
// independent readback, never with the candidate itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActivationPick { Target(usize), Direct(usize), Stage(usize), Save }

#[derive(Default)]
pub(super) struct ActivationReview {
    draft: Option<ActivationDraft>,
    revision: u64,
}
struct ActivationDraft {
    scope: serde_json::Value,
    original: ScopedAxisTuning,
    candidate: ScopedAxisTuning,
    frame: u64,
}

pub(super) struct ActivationRows {
    pub labels: Vec<String>,
    pub intents: Vec<Option<ActivationPick>>,
    pub selected: usize,
}

fn activation_indices(selected_set: bool) -> std::ops::Range<usize> {
    let start = GyroBehaviorMode::CHOICES.len();
    // None, five non-button activation modes, two polarities per physical button.
    start..start + if selected_set { 6 + 2 * activation_buttons().len() } else { 0 }
}

impl ActivationReview {
    pub(super) fn revision(&self) -> u64 { self.revision }
    pub(super) fn has_draft(&self) -> bool { self.draft.is_some() }

    pub(super) fn retarget(&mut self) {
        self.draft = None;
        self.revision = self.revision.wrapping_add(1);
    }

    fn candidate(&self, scope: &serde_json::Value, original: ScopedAxisTuning) -> Option<&ActivationDraft> {
        self.draft.as_ref().filter(|draft| &draft.scope == scope && draft.original == original)
    }

    pub(super) fn stage(&mut self, ticket: &ScopedAxisEdit, choice: usize, frame: u64) -> bool {
        let Some(caps) = ticket.gyro_caps else { return false; };
        if !ticket.gyro || !activation_indices(is_set(&ticket.scope)).contains(&choice) { return false; }
        let Some(next) = choices(ticket).get(choice).and_then(|(_, next)| *next) else { return false; };
        self.stage_candidate(&ticket.scope, ticket.tuning, next, caps, is_set(&ticket.scope),
            client::pads::gyro_source_review_pending(&ticket.expected.native_axes,&ticket.scope), frame)
    }

    fn stage_candidate(&mut self, scope: &serde_json::Value, original: ScopedAxisTuning,
        next: ScopedAxisTuning, caps: GyroEditorCapabilities, selected_set: bool, pending: bool, frame: u64) -> bool {
        if !selected_set || next != (ScopedAxisTuning { gyro_gate: next.gyro_gate, ..original })
            || !next.valid() || !can_write_choice(original, next, caps, selected_set, pending)
        { return false; }
        if self.draft.is_some() && self.candidate(scope, original).is_none() { return false; }
        self.revision = self.revision.wrapping_add(1);
        self.draft = (next != original).then(|| ActivationDraft {
            scope: scope.clone(), original, candidate: next, frame,
        });
        true
    }

    pub(super) fn save_candidate(&self, ticket: &ScopedAxisEdit, frame: u64) -> Option<ScopedAxisTuning> {
        if !ticket.gyro { return None; }
        self.save_candidate_for(&ticket.scope, ticket.tuning, ticket.gyro_caps?,
            is_set(&ticket.scope), client::pads::gyro_source_review_pending(&ticket.expected.native_axes,&ticket.scope), frame)
    }
    fn save_candidate_for(&self, scope: &serde_json::Value, original: ScopedAxisTuning,
        caps: GyroEditorCapabilities, selected_set: bool, pending: bool, frame: u64) -> Option<ScopedAxisTuning> {
        let draft = self.candidate(scope, original)?;
        (frame > draft.frame && draft.candidate.valid()
            && can_write_choice(original,draft.candidate,caps,selected_set,pending)).then_some(draft.candidate)
    }

    pub(super) fn status(&self, ticket: &ScopedAxisEdit) -> Option<String> {
        let draft = self.candidate(&ticket.scope, ticket.tuning)?;
        Some(format!("{}: {} · {}: {}", t!("Saved"), activation_label(draft.original.gyro_gate),
            t!("Pending"), activation_label(draft.candidate.gyro_gate)))
    }

    pub(super) fn rows(&self, ticket: &ScopedAxisEdit) -> ActivationRows {
        self.project(&ticket.scope, ticket.tuning, target_labels(ticket), choices(ticket), is_set(&ticket.scope))
    }

    fn project(&self, scope: &serde_json::Value, tuning: ScopedAxisTuning,
        targets: Vec<String>, choices: Vec<(String, Option<ScopedAxisTuning>)>, selected_set: bool) -> ActivationRows {
        let gates = activation_indices(selected_set);
        if self.draft.is_some() {
            let Some(draft) = self.candidate(scope, tuning) else {
                return ActivationRows { labels: vec![], intents: vec![], selected: usize::MAX };
            };
            // Explicit Save is a new distinct row, not a changed meaning for
            // the original selection. Other settings/targets cannot commit it.
            let save = choices.iter().enumerate().any(|(i, (_, next))|
                gates.contains(&i) && *next == Some(draft.candidate));
            let save_label = format!("{}: {}", t!("Save"), activation_label(draft.candidate.gyro_gate));
            let mut rows = ActivationRows { labels: vec![], intents: vec![], selected: usize::MAX };
            if !save {
                rows.labels.push(save_label.clone());
                rows.intents.push(None);
            }
            for (i, (label, next)) in choices.into_iter().enumerate().filter(|(i, _)| gates.contains(i)) {
                let selected = next == Some(draft.candidate);
                if selected {
                    // Keep Save next to the pending row (including a long
                    // translated label / narrow scroller); never default focus
                    // to Save on the stage that opened this new owner.
                    rows.labels.push(save_label.clone());
                    rows.intents.push(Some(ActivationPick::Save));
                    rows.selected = rows.labels.len();
                }
                rows.labels.push(if selected { format!("{label} · {}", t!("Pending")) } else { label });
                rows.intents.push(next.map(|_| ActivationPick::Stage(i)));
            }
            return rows;
        }
        // Before a proposal, preserve all original target/mode/activation/
        // response row indices, including unavailable non-actionable rows.
        let start = targets.len();
        let selected = GyroBehaviorMode::CHOICES.iter()
            .position(|m| *m == GyroBehaviorMode::from_scoped(tuning.gyro_mode))
            .map_or(usize::MAX, |i| start + i);
        let mut rows = ActivationRows { labels: targets,
            intents: (0..start).map(|i| Some(ActivationPick::Target(i))).collect(), selected };
        for (i, (label, next)) in choices.into_iter().enumerate() {
            rows.labels.push(label);
            rows.intents.push(next.map(|_| if gates.contains(&i) { ActivationPick::Stage(i) } else { ActivationPick::Direct(i) }));
        }
        rows
    }
}

/// The dropdown stays in the existing review workflow. Unavailable entries
/// retain their label and reason but map to no action; never shift indices at
/// apply. The displayed gate is persisted independently from the behavior.
pub(super) fn choices(ticket:&ScopedAxisEdit)->Vec<(String,Option<ScopedAxisTuning>)>{
    let Some(caps)=ticket.gyro_caps else{return vec![]};
    choices_for_review(ticket.tuning,caps,is_set(&ticket.scope),
        inherited_mode(&ticket.expected,ticket.visit.game,&ticket.scope),
        client::pads::gyro_source_review_pending(&ticket.expected.native_axes,&ticket.scope))
}
#[cfg(test)]
fn choices_for(tuning:ScopedAxisTuning,caps:GyroEditorCapabilities,selected_set:bool,inherited:GyroBehaviorMode)
    ->Vec<(String,Option<ScopedAxisTuning>)>{
    choices_for_review(tuning,caps,selected_set,inherited,false)
}
fn choices_for_review(tuning:ScopedAxisTuning,caps:GyroEditorCapabilities,selected_set:bool,
    inherited:GyroBehaviorMode,pending_source:bool)->Vec<(String,Option<ScopedAxisTuning>)>{
    // A selectable row must pass the same capability policy as the eventual
    // write. Preserve row order even when the saved gate became unavailable.
    let row = |label: String, candidate: Option<ScopedAxisTuning>| {
        let next = candidate.filter(|next| can_write_choice(tuning, *next, caps, selected_set, pending_source));
        if next.is_some() { (label, next) }
        else { (format!("{label} · {}", t!("Unavailable")), None) }
    };
    let mut out:Vec<_>=GyroBehaviorMode::CHOICES.iter().map(|&mode|{
        let label=if mode==GyroBehaviorMode::Inherit {
            format!("{}: {}",t!("Inherit"),if inherited==GyroBehaviorMode::Inherit{t!("Follow global")}else{inherited.label()})
        }else{mode.label().to_owned()};
        row(label, Some(ScopedAxisTuning{gyro_mode:mode.scoped(),..tuning}))
    }).collect();
    if !selected_set{return out;}
    let mut gate_choices=vec![None];
    for activation in [GyroActivation::AlwaysOn,GyroActivation::LeftTriggerPull,GyroActivation::RightTriggerPull,
        GyroActivation::StickTouch,GyroActivation::BackPaddle]{
        gate_choices.push(Some(ScopedGyroGate{activation,button_mask:0}));
    }
    for activation in [GyroActivation::ButtonHold,GyroActivation::ButtonNotHeld] {
        gate_choices.extend(activation_buttons().iter().map(|&(_,mask)|Some(ScopedGyroGate{activation,button_mask:mask})));
    }
    for gate in gate_choices {
        let label=format!("{}: {}{}",t!("Activation"),activation_label(gate),if gate==tuning.gyro_gate{format!(" · {}",t!("Current"))}else{String::new()});
        // Pending source review also keeps its existing unselectable gate rows.
        let candidate = (!pending_source).then_some(ScopedAxisTuning{gyro_gate:gate,..tuning});
        out.push(row(label, candidate));
    }
    // Only an explicitly selected, actually supported output mode has response
    // options. Unknown or inherited/global mode, a replacement IMU source, or
    // an unsupported right-stick output never becomes an edit authority.
    if !pending_source && caps.output.allows(tuning.gyro_mode){
        if let Some(response)=tuning.gyro_response(tuning.gyro_mode){
            out.extend(response_choices(tuning,response).into_iter().map(|(label, next)| row(label, next)));
        }
    }
    out
}
fn response_choices(tuning:ScopedAxisTuning,response:ScopedGyroResponse)->Vec<(String,Option<ScopedAxisTuning>)>{
    let mut out=Vec::new();
    let mut push=|label:String,next:ScopedGyroResponse|{
        let mut candidate=tuning;
        let allowed=candidate.set_gyro_response(tuning.gyro_mode,next);
        out.push((format!("{label}{}",if response==next{format!(" · {}",t!("Current"))}else{String::new()}),
            allowed.then_some(candidate)));
    };
    push(format!("{}: {}",t!("Gyro sensitivity"),t!("Inherit")),ScopedGyroResponse{sensitivity_pct:None,..response});
    // Keep the coarse picks, plus one-percent neighbors of an exact saved
    // value for keyboard/pad fine adjustment. Inherit has no guessed value.
    let mut gains:Vec<_>=(10u16..=500).step_by(10).collect();
    if let Some(saved) = response.sensitivity_pct.filter(|v| (10..=500).contains(v)) {
        gains.extend(saved.saturating_sub(1).max(10)..=saved.saturating_add(1).min(500));
        gains.sort_unstable();
        gains.dedup();
    }
    for v in gains{
        push(format!("{}: {v}%",t!("Gyro sensitivity")),ScopedGyroResponse{sensitivity_pct:Some(v),..response});
    }
    push(format!("{}: {}",t!("Gyro deadzone"),t!("Inherit")),ScopedGyroResponse{deadzone_deg_s:None,..response});
    for v in 0..=45{
        push(format!("{}: {v}°/s",t!("Gyro deadzone")),ScopedGyroResponse{deadzone_deg_s:Some(v),..response});
    }
    out
}
pub(super) fn can_write(ticket:&ScopedAxisEdit,next:ScopedAxisTuning)->bool{
    let Some(caps)=ticket.gyro_caps else{return false};
    can_write_choice(ticket.tuning, next, caps, is_set(&ticket.scope),
        client::pads::gyro_source_review_pending(&ticket.expected.native_axes,&ticket.scope))
}

fn can_write_choice(saved: ScopedAxisTuning, next: ScopedAxisTuning, caps: GyroEditorCapabilities,
    selected_set: bool, pending: bool) -> bool {
    if pending && (next.gyro_gate!=saved.gyro_gate
        || next.gyro_mouse_response!=saved.gyro_mouse_response
        || next.gyro_stick_response!=saved.gyro_stick_response){return false;}
    let response_changed=next.gyro_mouse_response!=saved.gyro_mouse_response
        || next.gyro_stick_response!=saved.gyro_stick_response;
    if response_changed && (!selected_set || saved.gyro_mode!=next.gyro_mode
        || next.gyro_response(next.gyro_mode).is_none()
        || (next.gyro_mode!=ScopedGyroMode::AsMouse && next.gyro_mouse_response!=saved.gyro_mouse_response)
        || (next.gyro_mode!=ScopedGyroMode::AsRightStick && next.gyro_stick_response!=saved.gyro_stick_response)){
        return false;
    }
    // Off is an explicit neutral override: allow it even when the exact
    // saved activation is no longer advertised by the current endpoint.
    // Keep that user's dormant gate and the rest of the row unchanged;
    // re-enabling output or changing a gate still requires live capability.
    if selected_set && next.gyro_mode == ScopedGyroMode::Off
        && next == (ScopedAxisTuning { gyro_mode: ScopedGyroMode::Off, ..saved })
    {
        return caps.output.allows(next.gyro_mode);
    }
    caps.output.allows(next.gyro_mode) && next.gyro_gate.is_none_or(|gate|{
        selected_set && gate.valid() && caps.activation.for_mode(gate.activation)==GyroActivationCapability::Supported
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::pads::{GyroActivationCapabilities,GyroOutputCapability};
    #[test]
    fn m43b_calibration_lease_requires_same_visit_picker_and_edit_revisions() {
        let visit = Visit { owner: 7, game: 42, opened: 1 };
        let stamps = (10, 20, 30, 40);
        let old = CalibrationLease::new(visit, 2, stamps);
        assert!(old.current(visit, 2, stamps));
        for changed in [(11, 20, 30, 40), (10, 21, 30, 40), (10, 20, 31, 40), (10, 20, 30, 41)] {
            assert!(!old.current(visit, 2, changed));
        }
        assert!(!old.current(Visit { owner: 8, ..visit }, 2, stamps));
        assert!(!old.current(Visit { game: 43, ..visit }, 2, stamps));
        assert!(!old.current(Visit { opened: 2, ..visit }, 2, stamps));
        // Same account, source, and action set after close/reopen or even
        // same-count reconnect: the picker epoch is new.
        assert!(!old.current(visit, 3, stamps));
        let fresh = CalibrationLease::new(visit, 3, stamps);
        assert!(fresh.current(visit, 3, stamps));
        assert!(!fresh.current(visit, 2, stamps));
    }

    #[test]
    fn m43b_calibration_retired_owner_never_reauthenticates_a_late_readback() {
        let visit = Visit { owner: 7, game: 42, opened: 1 };
        let stamp = (10, 20, 30, 40);
        let base = CalibrationLease::new(visit, 2, stamp);
        for (rekey, revisions, exact_source) in [
            (2, (10, 20, 30, 41), true), // action set handoff, same connection
            (3, stamp, true),          // same-count reconnect: roster/picker changes
            (2, stamp, false),         // missing, ambiguous, or replaced IMU
        ] {
            let mut lease = Some(base);
            assert!(CalibrationLease::retain_current(&mut lease, visit, 2, stamp, true));
            assert!(!CalibrationLease::retain_current(&mut lease, visit, rekey, revisions, exact_source));
            assert!(lease.is_none());
            assert!(!CalibrationLease::retain_current(&mut lease, visit, 2, stamp, true),
                "a returning old source cannot renew this closed owner");
            let fresh_visit = Visit { opened: 2, ..visit };
            let mut fresh = Some(CalibrationLease::new(fresh_visit, 3, stamp));
            assert!(CalibrationLease::retain_current(&mut fresh, fresh_visit, 3, stamp, true));
        }
    }

    #[test]
    fn w52_scoped_gyro_trackpad_caption_keeps_gate_and_capabilities() {
        let stored = serde_json::json!({"activation": "StickTouch", "button_mask": 0});
        let gate: ScopedGyroGate = serde_json::from_value(stored.clone()).unwrap();
        let tuning = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(gate),
            ..Default::default()
        };
        let caps = |trackpad_touch| GyroEditorCapabilities {
            output: GyroOutputCapability::RelativeOnly,
            activation: GyroActivationCapabilities { trackpad_touch, ..Default::default() },
        };
        let current = format!("{}: {} · {}", t!("Activation"), t!("Trackpad Touch"), t!("Current"));
        let supported = choices_for(tuning, caps(GyroActivationCapability::Supported), true, GyroBehaviorMode::Off);
        let index = supported.iter().position(|(label, _)| label == &current).unwrap();
        assert_eq!(supported[index].1, Some(tuning));
        assert_eq!(serde_json::to_value(supported[index].1.unwrap().gyro_gate.unwrap()).unwrap(), stored);
        for cap in [GyroActivationCapability::Missing, GyroActivationCapability::Unknown] {
            let unavailable = choices_for(tuning, caps(cap), true, GyroBehaviorMode::Off);
            assert_eq!(unavailable.len(), supported.len());
            assert_eq!(unavailable[index], (format!("{} · {}", current, t!("Unavailable")), None));
        }
    }

    #[test]
    fn w52_gyro_response_choices_match_explicit_mode_and_keep_other_mode_dormant(){
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad,activation:Default::default()};
        let mouse=ScopedGyroResponse{sensitivity_pct:Some(125),deadzone_deg_s:Some(0)};
        let stick=ScopedGyroResponse{sensitivity_pct:Some(80),deadzone_deg_s:Some(10)};
        let tuning=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,
            gyro_mouse_response:mouse,gyro_stick_response:stick,..Default::default()};
        let key=format!("{}: 125% · {}",t!("Gyro sensitivity"),t!("Current"));
        let choices=choices_for(tuning,caps,true,GyroBehaviorMode::Off);
        assert_eq!(choices.iter().find(|(label,_)|label==&key).unwrap().1,Some(tuning));
        let next=choices.iter().find(|(label,_)|label==&format!("{}: 140%",t!("Gyro sensitivity"))).unwrap().1.unwrap();
        assert_eq!(next.gyro_mouse_response.sensitivity_pct,Some(140));
        assert_eq!(next.gyro_mouse_response.deadzone_deg_s,Some(0));
        assert_eq!(next.gyro_stick_response,stick);
        let switched=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsRightStick,..next};
        let choices=choices_for(switched,caps,true,GyroBehaviorMode::Off);
        let key=format!("{}: 10°/s · {}",t!("Gyro deadzone"),t!("Current"));
        assert_eq!(choices.iter().find(|(label,_)|label==&key).unwrap().1,Some(switched));
        let relative=GyroEditorCapabilities{output:GyroOutputCapability::RelativeOnly,..caps};
        for choices in [choices_for(switched,relative,true,GyroBehaviorMode::Off),
            choices_for(tuning,caps,false,GyroBehaviorMode::Off),
            choices_for_review(tuning,caps,true,GyroBehaviorMode::Off,true),
            choices_for(ScopedAxisTuning{gyro_mode:ScopedGyroMode::Inherit,..tuning},caps,true,GyroBehaviorMode::AsMouse)]{
            assert!(!choices.iter().any(|(label,_)|label.starts_with(t!("Gyro sensitivity")) || label.starts_with(t!("Gyro deadzone"))));
        }
    }

    #[test]
    fn m24l_reopened_scope_reads_current_gate_gain_and_deadzone_together() {
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad, activation: Default::default(),
        };
        let gate = |button_mask| Some(ScopedGyroGate { activation: GyroActivation::ButtonHold, button_mask });
        let response = |sensitivity_pct, deadzone_deg_s| ScopedGyroResponse {
            sensitivity_pct: Some(sensitivity_pct), deadzone_deg_s: Some(deadzone_deg_s),
        };
        let previous = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsRightStick, gyro_gate: gate(0x0200),
            gyro_stick_response: response(100, 1), ..Default::default()
        };
        let current = ScopedAxisTuning {
            gyro_gate: gate(0x0100), gyro_stick_response: response(225, 9), ..previous
        };
        let choices = choices_for(current, caps, true, GyroBehaviorMode::Off);
        let marked = |caption: String| choices.iter().find(|(label, _)| {
            label == &format!("{} · {}", caption, t!("Current"))
        }).and_then(|(_, value)| *value);
        for caption in [
            format!("{}: {}", t!("Activation"), activation_label(current.gyro_gate)),
            format!("{}: 225%", t!("Gyro sensitivity")),
            format!("{}: 9°/s", t!("Gyro deadzone")),
        ] {
            assert_eq!(marked(caption), Some(current));
        }
        for caption in [
            format!("{}: {}", t!("Activation"), activation_label(previous.gyro_gate)),
            format!("{}: 100%", t!("Gyro sensitivity")),
            format!("{}: 1°/s", t!("Gyro deadzone")),
        ] {
            assert_eq!(marked(caption), None);
        }
    }

    #[test]
    fn m25j_gyro_rows_match_the_write_gate_and_keep_saved_mode_specific_values() {
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad,
            activation: GyroActivationCapabilities {
                trackpad_touch: GyroActivationCapability::Missing, ..Default::default()
            },
        };
        let saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::StickTouch, button_mask: 0 }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(125), deadzone_deg_s: Some(0) },
            gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(500), deadzone_deg_s: Some(45) },
            ..Default::default()
        };
        let candidate = |rows: &[(String, Option<ScopedAxisTuning>)], label: &str| {
            rows.iter().find(|(caption, _)| caption == label).and_then(|(_, next)| *next)
        };
        let marked = |label: String| format!("{label} · {}", t!("Current"));
        let disabled = |label: String| format!("{label} · {}", t!("Unavailable"));
        let gain = |value| format!("{}: {value}%", t!("Gyro sensitivity"));
        let mouse = GyroBehaviorMode::AsMouse.label().to_owned();
        let rows = choices_for(saved, caps, true, GyroBehaviorMode::Off);
        for caption in [disabled(mouse), disabled(gain(124)), disabled(marked(gain(125))), disabled(gain(126))] {
            assert!(rows.iter().any(|(label, next)| *label == caption && next.is_none()), "{caption}");
        }
        assert!(rows.iter().filter_map(|(_, next)| *next)
            .all(|next| can_write_choice(saved, next, caps, true, false)));
        // A different, valid gate is a separate proposal. It cannot silently
        // change or synthesize gain, deadzone, output mode, or the other mode.
        let reopened = candidate(&rows, &format!("{}: {}", t!("Activation"), activation_label(None))).unwrap();
        assert_eq!(reopened, ScopedAxisTuning { gyro_gate: None, ..saved });
        let rows = choices_for(reopened, caps, true, GyroBehaviorMode::Off);
        assert_eq!(candidate(&rows, &marked(gain(125))), Some(reopened));
        let next = candidate(&rows, &gain(126)).unwrap();
        assert_eq!(next.gyro_mouse_response.sensitivity_pct, Some(126));
        assert_eq!(next.gyro_mouse_response.deadzone_deg_s, Some(0));
        assert_eq!(next.gyro_stick_response, saved.gyro_stick_response);
        let switched = candidate(&rows, GyroBehaviorMode::AsRightStick.label()).unwrap();
        let rows = choices_for(switched, caps, true, GyroBehaviorMode::Off);
        assert_eq!(candidate(&rows, &marked(gain(500))), Some(switched));
        assert_eq!(candidate(&rows, &gain(499)).unwrap().gyro_stick_response.sensitivity_pct, Some(499));
        assert!(!rows.iter().any(|(label, _)| *label == gain(501)));
        let minimum = ScopedAxisTuning {
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(10), ..reopened.gyro_mouse_response },
            ..reopened
        };
        let rows = choices_for(minimum, caps, true, GyroBehaviorMode::Off);
        assert_eq!(candidate(&rows, &marked(gain(10))), Some(minimum));
        assert_eq!(candidate(&rows, &gain(11)).unwrap().gyro_mouse_response.sensitivity_pct, Some(11));
        assert!(!rows.iter().any(|(label, _)| *label == gain(9)));
        assert_eq!(reopened.gyro_mouse_response.sensitivity_pct, Some(125)); // discarding proposals is Cancel
    }

    #[test]
    fn m26j_scoped_settings_roundtrip_keeps_off_inheritance_and_neighbor_values_distinct() {
        let app = 42;
        let base = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"fixture","generation":1,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"fixture-source"},
            "gyro_set_version": 1, "set": "Foot", "index": 0,
        });
        let mut drive = base.clone();
        drive["set"] = "Drive".into();
        drive["index"] = 1.into();
        let mut scout = base.clone();
        scout["set"] = "Scout".into();
        scout["index"] = 2.into();

        let inherit = ScopedAxisTuning::default();
        let foot = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::Off,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::ButtonHold, button_mask: 0x100 }),
            ..inherit
        };
        let vehicle = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::ButtonHold, button_mask: 0x200 }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(175), deadzone_deg_s: Some(0) },
            ..inherit
        };
        let mut groups = Vec::new();
        assert!(NativeAxisGroup::set(app, &mut groups, &base, inherit, foot));
        assert!(NativeAxisGroup::set(app, &mut groups, &drive, inherit, vehicle));
        assert!(NativeAxisGroup::set(app, &mut groups, &scout, inherit, inherit));
        let wire = serde_json::to_vec(&groups).unwrap();
        let loaded: Vec<NativeAxisGroup> = serde_json::from_slice(&wire).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(NativeAxisGroup::desired(app, &loaded, &base), Some(foot));
        assert_eq!(NativeAxisGroup::desired(app, &loaded, &drive), Some(vehicle));
        assert_eq!(NativeAxisGroup::desired(app, &loaded, &scout), Some(inherit));
        let mut different_layout = base.clone();
        different_layout["layout_sha256"] = "c".repeat(64).into();
        assert_eq!(NativeAxisGroup::desired(app, &loaded, &different_layout), Some(inherit));

        let cfg = GameControllerConfig { native_axes: loaded, ..Default::default() };
        let caption = |scope| {
            let mode=scoped_gyro_saved(&cfg,app,Some(scope)).unwrap();
            overview_saved_label(mode,scope,&cfg,app)
        };
        assert_eq!(caption(&base),GyroBehaviorMode::Off.label());
        let activation=format!("{}: {}",t!("Activation"),activation_label(vehicle.gyro_gate));
        assert!(caption(&drive).ends_with(&activation));
        assert_eq!(caption(&scout),GyroBehaviorMode::Inherit.label());
        assert_eq!(caption(&different_layout),GyroBehaviorMode::Inherit.label());
        let mut new_source=drive.clone();
        new_source["device"]["gyro_source"]="replacement-fixture-source".into();
        assert!(client::pads::gyro_source_review_pending(&cfg.native_axes,&new_source));
        assert_eq!(overview_saved_label(GyroBehaviorMode::Inherit,&new_source,&cfg,app),t!("Unavailable"));
    }

    #[test]
    fn m26j_missing_activation_cannot_block_explicit_off_or_enable_another_mode() {
        let saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::StickTouch, button_mask: 0 }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(175), deadzone_deg_s: Some(0) },
            ..Default::default()
        };
        let off = ScopedAxisTuning { gyro_mode: ScopedGyroMode::Off, ..saved };
        for trackpad_touch in [GyroActivationCapability::Unknown, GyroActivationCapability::Missing] {
            let caps = GyroEditorCapabilities {
                output: GyroOutputCapability::NativePad,
                activation: GyroActivationCapabilities { trackpad_touch, ..Default::default() },
            };
            let rows = choices_for(saved, caps, true, GyroBehaviorMode::AsRightStick);
            assert!(rows.iter().any(|(label, next)| label == GyroBehaviorMode::Off.label() && *next == Some(off)));
            assert!(can_write_choice(saved, off, caps, true, false));
            assert!(!can_write_choice(saved, off, caps, false, false));
            assert!(!can_write_choice(saved, ScopedAxisTuning {
                gyro_mode: ScopedGyroMode::Inherit, ..saved
            }, caps, true, false));
            assert!(!can_write_choice(off, saved, caps, true, false));
            assert!(!can_write_choice(saved, ScopedAxisTuning {
                gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::BackPaddle, button_mask: 0 }),
                ..off
            }, caps, true, false));
            assert_eq!(serde_json::from_value::<ScopedAxisTuning>(serde_json::to_value(off).unwrap()).unwrap(), off);
        }
    }

    #[test]
    fn m35s_activation_proposal_keeps_saved_polarity_and_button_until_fresh_save() {
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad,
            activation:GyroActivationCapabilities::default()};
        let current_scope=serde_json::json!({"gyro_set_version":1,"set":"Fixture","index":0,
            "device":{"id":"synthetic","generation":1},"copy":"A"});
        let replacement=serde_json::json!({"gyro_set_version":1,"set":"Fixture","index":0,
            "device":{"id":"synthetic","generation":7},"copy":"B"});
        let x=activation_buttons()[0].1;
        let y=activation_buttons()[1].1;
        for (polarity,reverse) in [(GyroActivation::ButtonHold,GyroActivation::ButtonNotHeld),
            (GyroActivation::ButtonNotHeld,GyroActivation::ButtonHold)] {
            let saved=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,
                gyro_gate:Some(ScopedGyroGate{activation:polarity,button_mask:x}),
                gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(165),deadzone_deg_s:Some(4)},
                gyro_stick_response:ScopedGyroResponse{sensitivity_pct:Some(90),deadzone_deg_s:Some(7)},
                ..Default::default()};
            let same_button=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:reverse,button_mask:x}),..saved};
            let another_button=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:reverse,button_mask:y}),..saved};
            let options=||choices_for(saved,caps,true,GyroBehaviorMode::Off);
            let mut proposal=ActivationReview::default();
            let initial=proposal.project(&current_scope,saved,vec!["Fixture target".into()],options(),true);
            assert_eq!(initial.intents[0],Some(ActivationPick::Target(0)));
            assert!(initial.intents.iter().any(|a|matches!(a,Some(ActivationPick::Stage(_)))));
            assert!(!initial.intents.contains(&Some(ActivationPick::Save)));
            let old_config=serde_json::to_value(saved).unwrap();
            assert!(proposal.stage_candidate(&current_scope,saved,same_button,caps,true,false,3));
            assert_eq!(proposal.revision(),1);
            assert_eq!(serde_json::to_value(saved).unwrap(),old_config);
            assert!(proposal.save_candidate_for(&current_scope,saved,caps,true,false,3).is_none(),
                "no same-frame Save");
            let rows=proposal.project(&current_scope,saved,vec!["Fixture target".into()],options(),true);
            assert_eq!(rows.intents[rows.selected-1],Some(ActivationPick::Save));
            assert!(rows.labels[rows.selected].contains(t!("Pending")));
            assert!(rows.labels.iter().any(|s|s.contains(t!("Current"))));
            assert!(!rows.intents.iter().any(|a|matches!(a,Some(ActivationPick::Target(_)|ActivationPick::Direct(_)))));
            assert!(proposal.stage_candidate(&current_scope,saved,another_button,caps,true,false,4));
            assert_eq!(proposal.revision(),2);
            assert!(proposal.save_candidate_for(&current_scope,saved,caps,true,false,4).is_none());
            assert!(proposal.save_candidate_for(&replacement,saved,caps,true,false,5).is_none());
            assert!(proposal.save_candidate_for(&current_scope,same_button,caps,true,false,5).is_none());
            assert!(proposal.save_candidate_for(&current_scope,saved,caps,true,true,5).is_none());
            assert_eq!(proposal.save_candidate_for(&current_scope,saved,caps,true,false,5),Some(another_button));
            let invalid=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:reverse,button_mask:0}),..saved};
            assert!(!proposal.stage_candidate(&current_scope,saved,invalid,caps,true,false,6));
            assert!(!proposal.stage_candidate(&replacement,saved,another_button,caps,true,false,6));
            assert!(!proposal.stage_candidate(&current_scope,saved,another_button,caps,false,false,6));
            // Actual cancel/failed writer retires the entire review; reopening
            // starts with saved tuning and cannot replay a previous candidate.
            drop(proposal);
            let mut reopened=ActivationReview::default();
            assert!(!reopened.has_draft());
            let rows=reopened.project(&current_scope,saved,vec![],options(),true);
            assert!(!rows.intents.contains(&Some(ActivationPick::Save)));
            assert!(reopened.save_candidate_for(&current_scope,saved,caps,true,false,7).is_none());
            assert!(reopened.stage_candidate(&current_scope,saved,same_button,caps,true,false,7));
            assert!(reopened.stage_candidate(&current_scope,saved,saved,caps,true,false,8));
            assert!(!reopened.has_draft()); // selected the original; no write
            assert_eq!(serde_json::to_value(saved).unwrap(),old_config);
        }
    }

    #[test]
    fn m35s_activation_candidate_native_dropdown_and_back_keep_exact_origin() {
        use crate::bigpicture::{focus::Focus,steam_ui::primitives::{self,SpDropdownOutcome}};
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad, activation:Default::default()};
        let scope=serde_json::json!({"gyro_set_version":1,"set":"Synthetic long action set","index":0});
        let saved=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,
            gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:activation_buttons()[0].1}),
            ..Default::default()};
        let next=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonNotHeld,button_mask:activation_buttons()[1].1}),..saved};
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1440.0,1000.0));
        let visit=Visit{owner:7,game:42,opened:1};
        let origin=ReviewOrigin::Card(2,"drop",0);
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,||for scale in [1.0,1.42,1.5] {
                let ctx=egui::Context::default();
                let mut textures=crate::test_textures::FrameTextures::default();
                let mut focus=Focus::default();
                let mut review=ActivationReview::default();
                let labels=||choices_for(saved,caps,true,GyroBehaviorMode::Off);
                let owner=Id::new("m35s-synthetic-gyro");
                let opener=origin.id(visit,7);
                for phase in 0..3 {
                    if phase==1{ assert!(review.stage_candidate(&scope,saved,next,caps,true,false,1)); }
                    let mut rows=review.project(&scope,saved,vec!["Synthetic target".repeat(3)],labels(),true);
                    rows.labels.push(t!("Cancel").into()); // same host explicit cancellation
                    let mut enabled:Vec<_>=rows.intents.iter().map(Option::is_some).collect();enabled.push(true);
                    let refs:Vec<_>=rows.labels.iter().map(String::as_str).collect();
                    let real_owner=owner.with(review.revision());
                    let mut observed=None;
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,
                        time:Some(phase as f64+1.0),..Default::default()},|ui|{
                        focus.begin(ui,None,false);
                        observed=Some(primitives::sp_dropdown_overlay_owned_with_enabled_rows(ui,&mut focus,view,
                            t!("Activation"),&refs,&enabled,rows.selected,scale,real_owner,opener,false));
                    });
                    textures.finish(&mut out);
                    assert_eq!(observed,Some(SpDropdownOutcome::Open)); // stage/repaint never saves
                    if phase>0 {
                        assert_eq!(rows.intents[rows.selected-1],Some(ActivationPick::Save));
                        assert!(rows.labels[rows.selected].contains(t!("Pending")));
                    }
                }
                let mut picker=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
                    kind:ReviewKind::Gyro,origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                    expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,
                    endpoint:None,axis_ticket:None,native_epochs:(0,0,0),virtual_pref:None,
                    deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,gyro_activation:review,
                }),..Default::default()};
                assert!(picker.back() && picker.view==View::Browse && picker.config_review.is_none());
                assert_eq!(picker.config_return.unwrap().id(visit,picker.epoch),origin.id(visit,picker.epoch));
            });
        }
    }

    #[test]
    fn w53_m28u_reverse_hold_rows_are_scoped_physical_and_keep_response_dormant() {
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad,activation:GyroActivationCapabilities::default()};
        let old=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,
            gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(165),deadzone_deg_s:Some(5)},
            gyro_stick_response:ScopedGyroResponse{sensitivity_pct:Some(90),deadzone_deg_s:Some(8)},
            ..Default::default()};
        let rows=choices_for(old,caps,true,GyroBehaviorMode::Off);
        for &(_,mask) in activation_buttons(){
            let gate=ScopedGyroGate{activation:GyroActivation::ButtonNotHeld,button_mask:mask};
            let candidate=rows.iter().find_map(|(_,next)|next.filter(|t|t.gyro_gate==Some(gate))).unwrap();
            assert_eq!(candidate,ScopedAxisTuning{gyro_gate:Some(gate),..old});
            assert!(can_write_choice(old,candidate,caps,true,false));
            assert!(!can_write_choice(old,candidate,caps,false,false));
            assert!(!can_write_choice(old,candidate,caps,true,true));
            assert!(activation_label(Some(gate)).contains(t!("Released")));
        }
        for mask in [0,0x0300,0x0800] {
            let invalid=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonNotHeld,button_mask:mask}),..old};
            assert!(!can_write_choice(old,invalid,caps,true,false));
            assert!(!invalid.valid());
        }
        assert_eq!(choices_for(old,caps,false,GyroBehaviorMode::Off).len(),4);
        assert!(old.gyro_gate.is_none(),"cancel leaves stored source untouched");
    }

    #[test]
    fn w52_gyro_choices_mouse_only_and_per_set_hold_without_implicit_enable(){
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::RelativeOnly,activation:GyroActivationCapabilities::default()};
        let old=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,..Default::default()};
        let choices=choices_for(old,caps,true,GyroBehaviorMode::Off);
        assert!(choices[2].1.is_some() && choices[3].1.is_none());
        assert!(choices.iter().any(|(_,next)|next.is_some_and(|t|t.gyro_mode==ScopedGyroMode::AsMouse
            && t.gyro_gate==Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200}))));
        assert!(!choices.iter().any(|(_,next)|next.is_some_and(|t|t.gyro_gate.is_some_and(|g|g.activation==GyroActivation::StickTouch))));
        assert_eq!(choices_for(old,caps,false,GyroBehaviorMode::Off).len(),4);
    }

    #[test]
    fn m27u_gyro_scope_handoff_covers_mouse_stick_cancel_and_replaced_source() {
        let app = 77;
        let base = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"sdl-1-7","generation":7,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"imu-pad-a"},
            "gyro_set_version": 1, "set": "Aim", "index": 0,
        });
        let mut drive = base.clone();
        drive["set"] = "Drive".into();
        drive["index"] = 1.into();

        let inherit = ScopedAxisTuning::default();
        let mouse_saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::ButtonHold, button_mask: 0x0200 }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(165), deadzone_deg_s: Some(4) },
            gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(90), deadzone_deg_s: Some(8) },
            ..inherit
        };
        let stick_saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsRightStick,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::LeftTriggerPull, button_mask: 0 }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(165), deadzone_deg_s: Some(4) },
            gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(90), deadzone_deg_s: Some(8) },
            ..inherit
        };
        let mut groups = Vec::new();
        assert!(NativeAxisGroup::set(app, &mut groups, &base, inherit, mouse_saved));
        assert!(NativeAxisGroup::set(app, &mut groups, &drive, inherit, stick_saved));
        let cfg = GameControllerConfig { native_axes: groups, ..Default::default() };
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad,
            activation: GyroActivationCapabilities::default(),
        };

        // Both AsMouse and AsRightStick expose their own sensitivity/deadzone
        // proposals while keeping the other mode dormant; discarding proposals
        // (B cancel) leaves both saved records untouched.
        let mouse_rows = choices_for(mouse_saved, caps, true, GyroBehaviorMode::Off);
        let proposed_mouse = mouse_rows.iter()
            .find(|(label, _)| label == &format!("{}: 166%", t!("Gyro sensitivity")))
            .and_then(|(_, next)| *next).unwrap();
        assert_eq!(proposed_mouse.gyro_mouse_response.sensitivity_pct, Some(166));
        assert_eq!(proposed_mouse.gyro_stick_response, mouse_saved.gyro_stick_response);
        let stick_rows = choices_for(stick_saved, caps, true, GyroBehaviorMode::Off);
        let proposed_stick = stick_rows.iter()
            .find(|(label, _)| label == &format!("{}: 12°/s", t!("Gyro deadzone")))
            .and_then(|(_, next)| *next).unwrap();
        assert_eq!(proposed_stick.gyro_stick_response.deadzone_deg_s, Some(12));
        assert_eq!(proposed_stick.gyro_mouse_response, stick_saved.gyro_mouse_response);
        assert_eq!(NativeAxisGroup::desired(app, &cfg.native_axes, &base), Some(mouse_saved));
        assert_eq!(NativeAxisGroup::desired(app, &cfg.native_axes, &drive), Some(stick_saved));

        // Replacing the controller IMU source marks review pending, hides old
        // labels and response rows, and blocks writing previous responses/gates.
        for old_scope in [&base, &drive] {
            let mut replaced = old_scope.clone();
            replaced["device"]["gyro_source"] = "imu-pad-b".into();
            assert!(client::pads::gyro_source_review_pending(&cfg.native_axes, &replaced));
            assert_eq!(saved_label(GyroBehaviorMode::AsMouse, &replaced, &cfg, app), t!("Unavailable"));
            assert_eq!(overview_saved_label(GyroBehaviorMode::AsRightStick, &replaced, &cfg, app), t!("Unavailable"));
            let pending_rows = choices_for_review(inherit, caps, true, GyroBehaviorMode::Off, true);
            assert!(!pending_rows.iter().any(|(label, _)|
                label.starts_with(t!("Gyro sensitivity")) || label.starts_with(t!("Gyro deadzone"))));
            assert!(!can_write_choice(inherit, mouse_saved, caps, true, true));
            assert!(!can_write_choice(inherit, stick_saved, caps, true, true));
        }

        // Mismatched/invalid game scope never fabricates an Inherit label.
        assert_eq!(saved_label(GyroBehaviorMode::AsMouse, &base, &cfg, app + 1), t!("Unavailable"));
        assert_eq!(overview_saved_label(GyroBehaviorMode::AsRightStick, &drive, &cfg, app + 1), t!("Unavailable"));
    }
    #[test]
    fn m42d_gyro_activation_draft_does_not_follow_set_or_source_layout() {
        let app = 88;
        let aim = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"fixture","generation":7,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"synthetic-imu-a"},
            "gyro_set_version": 1, "set": "Aim", "index": 0,
        });
        let mut drive = aim.clone();
        drive["set"] = "Drive".into();
        drive["index"] = 1.into();
        let mut replacement_layout = aim.clone();
        replacement_layout["layout_sha256"] = "c".repeat(64).into();
        let mut replacement_source = aim.clone();
        replacement_source["device"]["gyro_source"] = "synthetic-imu-b".into();
        let mut unmapped = aim.clone();
        unmapped["set"] = "Unmapped".into();
        unmapped["index"] = 2.into();

        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad, activation: Default::default(),
        };
        let previous_gate = Some(ScopedGyroGate {
            activation: GyroActivation::ButtonHold, button_mask: activation_buttons()[0].1,
        });
        let moved_gate = Some(ScopedGyroGate {
            activation: GyroActivation::ButtonNotHeld, button_mask: activation_buttons()[1].1,
        });
        let defaults = ScopedAxisTuning::default();
        for (mode, other_mode) in [(ScopedGyroMode::AsMouse, ScopedGyroMode::AsRightStick),
            (ScopedGyroMode::AsRightStick, ScopedGyroMode::AsMouse)]
        {
            let saved = ScopedAxisTuning {
                gyro_mode: mode, gyro_gate: previous_gate,
                gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(165), deadzone_deg_s: Some(4) },
                gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(90), deadzone_deg_s: Some(7) },
                ..defaults
            };
            let migrated = ScopedAxisTuning { gyro_gate: moved_gate, ..saved };
            let switched = ScopedAxisTuning { gyro_mode: other_mode, ..migrated };
            let mut cfg = GameControllerConfig { gyro_behavior: GyroBehaviorMode::Off, ..Default::default() };
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &aim, defaults, saved));
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &drive, defaults, saved));
            let saved_groups = serde_json::to_value(&cfg.native_axes).unwrap();

            let choices = || choices_for(saved,caps,true,GyroBehaviorMode::Off);
            let mut review = ActivationReview::default();
            assert!(review.stage_candidate(&aim,saved,migrated,caps,true,false,10));
            assert_eq!(review.save_candidate_for(&aim,saved,caps,true,false,10), None);
            assert_eq!(review.save_candidate_for(&aim,saved,caps,true,false,11), Some(migrated));
            // The equal saved input deliberately cannot mask a regression
            // substituting a same-valued row from the wrong editor identity.
            for foreign in [&drive, &replacement_layout, &replacement_source] {
                assert_eq!(review.save_candidate_for(foreign,saved,caps,true,false,11), None);
                assert!(!review.stage_candidate(foreign,saved,migrated,caps,true,false,11));
                let rows = review.project(foreign,saved,vec![],choices(),true);
                assert!(!rows.intents.contains(&Some(ActivationPick::Save)));
            }
            assert!(client::pads::gyro_source_review_pending(&cfg.native_axes,&replacement_source));
            assert_eq!(review.save_candidate_for(&aim,saved,caps,true,true,11),None);
            let mut rejected_groups = cfg.native_axes.clone();
            assert!(!NativeAxisGroup::set(app,&mut rejected_groups,&replacement_source,defaults,
                ScopedAxisTuning{gyro_gate:moved_gate,..defaults}));
            assert_eq!(serde_json::to_value(&rejected_groups).unwrap(),saved_groups);
            assert_eq!(serde_json::to_value(&cfg.native_axes).unwrap(),saved_groups);
            assert_eq!(scoped_gyro_saved(&cfg,app,Some(&unmapped)),Some(GyroBehaviorMode::Inherit));
            assert_eq!(overview_saved_label(GyroBehaviorMode::Inherit,&unmapped,&cfg,app),
                GyroBehaviorMode::Inherit.label());
            assert_eq!(scoped_gyro_saved(&cfg,app,Some(&aim)),Some(GyroBehaviorMode::from_scoped(mode)));

            // Use the same reset as the host target transition; re-entering
            // the original scope must still require a new, explicit stage.
            let old_revision = review.revision();
            review.retarget();
            assert_ne!(review.revision(),old_revision);
            assert!(!review.has_draft());
            assert_eq!(review.save_candidate_for(&aim,saved,caps,true,false,12),None);
            assert!(review.stage_candidate(&drive,saved,migrated,caps,true,false,12));

            // The production host drops the whole review on cancel. A new
            // chooser has no Save row and reloads each independently stored value.
            let visit = Visit{owner:7,game:app,opened:1};
            let origin = ReviewOrigin::Card(2,"drop",0);
            let mut picker = Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
                kind:ReviewKind::Gyro,origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                expected:cfg.clone(),devices:vec![],document:None,sets:None,native_scope:None,
                endpoint:None,axis_ticket:None,native_epochs:(0,0,0),virtual_pref:None,
                deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,gyro_activation:review,
            }),..Default::default()};
            assert!(picker.back());
            assert!(picker.config_review.is_none() && picker.view==View::Browse);
            let mut reopened = ActivationReview::default();
            let readback = NativeAxisGroup::desired(app,&cfg.native_axes,&drive).unwrap();
            assert_eq!(readback,saved);
            assert!(!reopened.project(&drive,readback,vec![],choices(),true).intents.contains(&Some(ActivationPick::Save)));
            assert_eq!(reopened.save_candidate_for(&drive,readback,caps,true,false,13),None);

            assert!(reopened.stage_candidate(&drive,readback,migrated,caps,true,false,13));
            let gate_only = reopened.save_candidate_for(&drive,readback,caps,true,false,14).unwrap();
            assert_eq!(gate_only,migrated);
            assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&drive,readback,gate_only));
            assert!(choices_for(gate_only,caps,true,GyroBehaviorMode::Off)
                .into_iter().any(|(_,next)|next==Some(switched)));
            assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&drive,gate_only,switched));
            assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,&aim),Some(saved));
            assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,&drive),Some(switched));
            assert_eq!(cfg.gyro_behavior,GyroBehaviorMode::Off);
        }
    }

    #[test]
    fn m47f_gyro_layer_reopen_keeps_activation_and_response_with_exact_target() {
        let app = 88;
        let aim = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"sdl-1-7","generation":7,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"synthetic-imu-a"},
            "gyro_set_version": 1, "set": "Aim", "index": 0,
        });
        let layer = |name: &str, ordinal: u64| {
            let mut target = aim.clone();
            target["gyro_layer"] = name.into();
            target["gyro_layer_index"] = ordinal.into();
            target
        };
        let zoom = layer("Zoom", 1);
        let inspect = layer("Inspect", 2);
        let mut drive = zoom.clone();
        drive["set"] = "Drive".into();
        drive["index"] = 3.into();
        let mut replug = zoom.clone();
        replug["device"]["gyro_source"] = "synthetic-imu-b".into();

        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad, activation: Default::default(),
        };
        let empty = ScopedAxisTuning::default();
        let saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonHold, button_mask: activation_buttons()[0].1,
            }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(165), deadzone_deg_s: Some(4) },
            gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(90), deadzone_deg_s: Some(7) },
            ..empty
        };
        let other_gate = ScopedAxisTuning {
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonNotHeld, button_mask: activation_buttons()[1].1,
            }),
            ..saved
        };
        let mut cfg = GameControllerConfig { gyro_behavior: GyroBehaviorMode::Off, ..Default::default() };
        for target in [&aim, &zoom, &inspect, &drive] {
            // Identical tuning deliberately cannot stand in for the exact target.
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, target, empty, saved));
        }
        let initial = cfg.native_axes.clone();
        let mut review = ActivationReview::default();
        let choices = |readback| choices_for(readback, caps, true, GyroBehaviorMode::AsMouse);
        assert!(review.stage_candidate(&zoom, saved, other_gate, caps, true, false, 20));
        assert_eq!(review.save_candidate_for(&zoom, saved, caps, true, false, 20), None);
        assert_eq!(review.save_candidate_for(&zoom, saved, caps, true, false, 21), Some(other_gate));
        for foreign in [&aim, &inspect, &drive, &replug] {
            assert_eq!(review.save_candidate_for(foreign, saved, caps, true, false, 21), None);
            assert!(!review.project(foreign, saved, vec![], choices(saved), true)
                .intents.contains(&Some(ActivationPick::Save)));
        }
        assert!(client::pads::gyro_source_review_pending(&cfg.native_axes, &replug));
        let pending = choices_for_review(empty, caps, true, GyroBehaviorMode::AsMouse, true);
        assert!(!pending.iter().any(|(label, _)| label.starts_with(t!("Gyro sensitivity"))
            || label.starts_with(t!("Gyro deadzone"))));
        let mut rejected = initial.clone();
        assert!(!NativeAxisGroup::set(app, &mut rejected, &replug, empty,
            ScopedAxisTuning { gyro_gate: other_gate.gyro_gate, ..empty }));
        assert_eq!(rejected, initial);

        // The host calls retarget on a selection change. Going back to a
        // previously staged layer does not restore its abandoned proposal.
        let old_rev = review.revision();
        review.retarget();
        assert_ne!(review.revision(), old_rev);
        assert!(review.stage_candidate(&inspect, saved, other_gate, caps, true, false, 22));
        review.retarget();
        assert_eq!(review.save_candidate_for(&zoom, saved, caps, true, false, 23), None);
        assert!(!review.has_draft());
        assert_eq!(cfg.native_axes, initial);

        // A fresh chooser reads saved values. Applying response rows changes
        // only this layer and only the active mode's component.
        let restored = NativeAxisGroup::desired(app, &cfg.native_axes, &zoom).unwrap();
        assert_eq!(restored, saved);
        let gain = choices(restored).into_iter().filter_map(|(_, next)| next)
            .find(|next| next.gyro_mouse_response.sensitivity_pct == Some(166)).unwrap();
        assert_eq!(gain, ScopedAxisTuning {
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(166), ..saved.gyro_mouse_response },
            ..saved
        });
        assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &zoom, restored, gain));
        let dz = choices(gain).into_iter().filter_map(|(_, next)| next)
            .find(|next| next.gyro_mouse_response.deadzone_deg_s == Some(12)).unwrap();
        assert_eq!(dz, ScopedAxisTuning {
            gyro_mouse_response: ScopedGyroResponse { deadzone_deg_s: Some(12), ..gain.gyro_mouse_response },
            ..gain
        });
        assert!(!NativeAxisGroup::set(app, &mut cfg.native_axes, &zoom, restored, dz));
        assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &zoom, gain, dz));
        for foreign in [&aim, &inspect, &drive] {
            assert_eq!(NativeAxisGroup::desired(app, &cfg.native_axes, foreign), Some(saved));
        }
        let reopened = NativeAxisGroup::desired(app, &cfg.native_axes, &zoom).unwrap();
        assert_eq!(reopened, dz);
        assert_eq!(reopened.gyro_gate, saved.gyro_gate);
        assert_eq!(reopened.gyro_stick_response, saved.gyro_stick_response);
        assert_eq!(cfg.gyro_behavior, GyroBehaviorMode::Off);
    }


    #[test]
    fn m48p_manual_gate_cancel_then_off_leaves_other_game_and_set_bindings_intact() {
        let app = 42;
        let manual: BindingChoice = serde_json::from_value(serde_json::json!({"Custom":"1".repeat(32)})).unwrap();
        let scope = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": manual,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"sdl-fixture","generation":7,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"imu-a"},
            "gyro_set_version": 1, "set": "Foot", "index": 0,
            "gyro_layer": "Focus", "gyro_layer_index": 2,
        });
        let mut sibling = scope.clone();
        sibling["set"] = "Drive".into();
        sibling["index"] = 1.into();
        let mut foreign_game = scope.clone();
        foreign_game["game"] = 43.into();
        let mut foreign_layout = scope.clone();
        foreign_layout["layout_sha256"] = "c".repeat(64).into();
        let mut replacement = scope.clone();
        replacement["device"]["gyro_source"] = "imu-b".into();
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad,
            activation: GyroActivationCapabilities {
                trackpad_touch: GyroActivationCapability::Supported, ..Default::default()
            },
        };
        let lost = GyroEditorCapabilities {
            activation: GyroActivationCapabilities {
                trackpad_touch: GyroActivationCapability::Missing, ..caps.activation
            },
            ..caps
        };
        let empty = ScopedAxisTuning::default();
        let original = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonHold, button_mask: activation_buttons()[0].1,
            }),
            gyro_mouse_response: ScopedGyroResponse {
                sensitivity_pct: Some(137), deadzone_deg_s: Some(6),
            },
            ..empty
        };
        let new_gate = ScopedAxisTuning {
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::StickTouch, button_mask: 0,
            }),
            ..original
        };
        let mut cfg = GameControllerConfig {
            gyro_behavior: GyroBehaviorMode::AsRightStick, ..Default::default()
        };
        for target in [&scope, &sibling, &foreign_layout] {
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, target, empty, original));
        }
        let mut other_game = vec![];
        assert!(NativeAxisGroup::set(43, &mut other_game, &foreign_game, empty, original));
        let initial = cfg.native_axes.clone();

        let mut review = ActivationReview::default();
        assert!(review.stage_candidate(&scope, original, new_gate, caps, true, false, 20));
        assert_eq!(review.save_candidate_for(&scope, original, caps, true, false, 20), None);
        assert_eq!(review.save_candidate_for(&scope, original, caps, true, false, 21), Some(new_gate));
        for other in [&sibling, &foreign_layout, &foreign_game, &replacement] {
            assert_eq!(review.save_candidate_for(other, original, caps, true, false, 21), None);
        }
        assert_eq!(review.save_candidate_for(&scope, original, lost, true, false, 21), None);
        assert!(!review.project(&scope, original, vec![],
            choices_for(original, lost, true, GyroBehaviorMode::Off), true)
            .intents.contains(&Some(ActivationPick::Save)));
        assert!(client::pads::gyro_source_review_pending(&cfg.native_axes, &replacement));

        let visit = Visit { owner: 7, game: app, opened: 1 };
        let origin = ReviewOrigin::Card(2, "drop", 0);
        let mut picker = Picker {
            view: View::ConfigChoice,
            config_review: Some(ConfigReview {
                kind: ReviewKind::Gyro, origin, scope: visit, saved: manual,
                revision: 0, expected: cfg.clone(), devices: vec![], document: None,
                sets: None, native_scope: None, endpoint: None, axis_ticket: None,
                native_epochs: (0, 0, 0), virtual_pref: None, deadzone: DeadzoneReadback::Unavailable,
                trigger_committed: false, gyro_activation: review,
            }),
            ..Default::default()
        };
        assert!(picker.back());
        assert!(picker.config_review.is_none() && picker.view == View::Browse);
        assert_eq!(picker.config_return.unwrap().id(visit, picker.epoch), origin.id(visit, picker.epoch));
        assert_eq!(cfg.native_axes, initial);
        assert_eq!(ActivationReview::default().save_candidate_for(
            &scope, original, caps, true, false, 22), None);

        // Save a *fresh* proposal, then turn Off after that gate becomes unavailable.
        let mut fresh = ActivationReview::default();
        assert!(fresh.stage_candidate(&scope, original, new_gate, caps, true, false, 23));
        let saved = fresh.save_candidate_for(&scope, original, caps, true, false, 24).unwrap();
        assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &scope, original, saved));
        let off = choices_for(saved, lost, true, GyroBehaviorMode::AsRightStick)
            .into_iter().find(|(caption, _)| caption == GyroBehaviorMode::Off.label()).unwrap().1.unwrap();
        assert_eq!(off, ScopedAxisTuning { gyro_mode: ScopedGyroMode::Off, ..saved });
        assert!(!NativeAxisGroup::set(app, &mut cfg.native_axes, &scope, original, off));
        assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &scope, saved, off));
        assert_eq!(fresh.save_candidate_for(&scope, off, caps, true, false, 25), None);
        let wire = serde_json::to_vec(&cfg.native_axes).unwrap();
        let loaded: Vec<NativeAxisGroup> = serde_json::from_slice(&wire).unwrap();
        assert_eq!(NativeAxisGroup::desired(app, &loaded, &scope), Some(off));
        for other in [&sibling, &foreign_layout] {
            assert_eq!(NativeAxisGroup::desired(app, &loaded, other), Some(original));
        }
        assert_eq!(NativeAxisGroup::desired(43, &other_game, &foreign_game), Some(original));
        assert_eq!(cfg.gyro_behavior, GyroBehaviorMode::AsRightStick);
        assert_eq!(overview_saved_label(GyroBehaviorMode::Off, &scope, &cfg, app), GyroBehaviorMode::Off.label());
    }


    #[test]
    fn m49r_local_off_return_hides_only_the_dormant_activation_for_that_set() {
        // Reopened summaries look up the current exact persisted base, not
        // the last painted row, a device default, or its neighbor's gate.
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "version" "3"
            "controller_type" "controller_xboxone"
            "actions" { "Foot" { "title" "Foot" } "Drive" { "title" "Drive" } }
            "preset" { "id" "0" "name" "Foot" }
            "preset" { "id" "1" "name" "Drive" }
        }"#).unwrap();
        let app = 42;
        let base = serde_json::json!({
            "scope_version":2, "game":app, "owner":76561197960265735_u64,
            "account":7, "login_epoch":1, "choice":BindingChoice::Auto,
            "layout_sha256":"a".repeat(64), "copy_sha256":"b".repeat(64),
            "device":{"id":"pad-fixture","backend":"SDL3","vendor":1,"product":2,
                "generation":7,"epoch":"fixture","gyro_source":"sdl3:7"}
        });
        let choose = |name: &str, index: u64| {
            let mut identity = base.clone();
            identity["device"].as_object_mut().unwrap().remove("gyro_source");
            identity["set"] = name.into();
            identity["index"] = index.into();
            identity
        };
        let foot = choose("Foot", 0);
        let drive = choose("Drive", 1);
        let select = |cfg: &mut GameControllerConfig, selected: &serde_json::Value| {
            cfg.action_set_history = vec![selected.clone()];
            cfg.action_set_scope = Some(selected.clone());
        };

        let defaults = ScopedAxisTuning::default();
        let foot_saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::Off,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::AlwaysOn, button_mask: 0 }),
            ..defaults
        };
        let drive_saved = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::LeftTriggerPull, button_mask: 0 }),
            ..defaults
        };
        let mut cfg = GameControllerConfig { gyro_behavior: GyroBehaviorMode::AsRightStick, ..Default::default() };
        for (name, selected, saved) in [("Foot", &foot, foot_saved), ("Drive", &drive, drive_saved)] {
            select(&mut cfg, selected);
            let exact = scope_for_document(base.clone(), &doc, &cfg).unwrap();
            assert_eq!(exact["gyro_set_version"], 1);
            assert_eq!(exact["set"], name);
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, &exact, defaults, saved));
        }
        let saved_groups = serde_json::to_vec(&cfg.native_axes).unwrap();
        for (name, selected, tuning) in [
            ("Drive", &drive, drive_saved), ("Foot", &foot, foot_saved),
            ("Drive", &drive, drive_saved), ("Foot", &foot, foot_saved),
        ] {
            select(&mut cfg, selected);
            let exact = scope_for_document(base.clone(), &doc, &cfg).unwrap();
            assert_eq!(exact["set"], name);
            let mode = scoped_gyro_saved(&cfg, app, Some(&exact)).unwrap();
            assert_eq!(mode, GyroBehaviorMode::from_scoped(tuning.gyro_mode));
            assert_eq!(NativeAxisGroup::desired(app, &cfg.native_axes, &exact), Some(tuning));
            let card = saved_label(mode, &exact, &cfg, app);
            let quick = overview_saved_label(mode, &exact, &cfg, app);
            if mode == GyroBehaviorMode::Off {
                assert_eq!(quick, GyroBehaviorMode::Off.label());
                assert_eq!(card, quick, "the return card must not announce the dormant gate as activation while Off");
                assert_eq!(saved_label(mode, &exact, &cfg, app + 1), t!("Unavailable"));
            } else {
                let activation = format!("{}: {}", t!("Activation"), activation_label(tuning.gyro_gate));
                assert!(card.starts_with(mode.label()) && quick.starts_with(mode.label()));
                assert!(card.ends_with(&activation) && quick.ends_with(&activation));
            }
        }
        // An ambiguous selected set must not fall back to the device/global
        // mode, and a new unconfirmed source must not show the old caption.
        cfg.action_set_history.push(drive.clone());
        assert!(scope_for_document(base.clone(), &doc, &cfg).is_none());
        select(&mut cfg, &foot);
        let mut changed = base.clone();
        changed["device"]["gyro_source"] = "sdl3:8".into();
        let exact = scope_for_document(changed, &doc, &cfg).unwrap();
        assert_eq!(saved_label(GyroBehaviorMode::Off, &exact, &cfg, app), t!("Unavailable"));
        assert_eq!(overview_saved_label(GyroBehaviorMode::Off, &exact, &cfg, app), t!("Unavailable"));
        assert_eq!(serde_json::to_vec(&cfg.native_axes).unwrap(), saved_groups);
        assert_eq!(cfg.gyro_behavior, GyroBehaviorMode::AsRightStick);
    }

    #[test]
    fn m51a_inherited_same_name_layer_cancel_and_reopen_use_the_current_base() {
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "actions" {"Desktop" {"title" "Desktop"} "Game" {"title" "Game"}}
            "action_layers" {"Aim" {"title" "Shared"}}
            "preset" {"id" "0" "name" "Desktop"}
            "preset" {"id" "1" "name" "Game"}
            "preset" {"id" "2" "name" "Aim"}
        }"#).unwrap();
        let app=42;
        let base=serde_json::json!({"scope_version":2,"game":app,
            "owner":76561197960265735_u64,"account":7,"login_epoch":3,"choice":BindingChoice::Auto,
            "layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"fixture","generation":7,"epoch":"fixture",
                "vendor":1,"product":2,"gyro_source":"sdl3:7"}});
        let identity=|name:&str,index:u64| {
            let mut v=base.clone();v["device"].as_object_mut().unwrap().remove("gyro_source");
            v["set"]=name.into();v["index"]=index.into();v
        };
        let desktop=identity("Desktop",0);
        let game=identity("Game",1);
        let mut cfg=GameControllerConfig{gyro_behavior:GyroBehaviorMode::Off,..Default::default()};
        let select=|cfg:&mut GameControllerConfig,id:&serde_json::Value| {
            cfg.action_set_history=vec![id.clone()];cfg.action_set_scope=Some(id.clone());
        };
        let mut parents=Vec::new();
        let mut layers=Vec::new();
        let empty=ScopedAxisTuning::default();
        let original=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,
            button_mask:activation_buttons()[0].1}),
            gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(173),deadzone_deg_s:Some(4)},
            gyro_stick_response:ScopedGyroResponse{sensitivity_pct:Some(92),deadzone_deg_s:Some(9)},..empty};
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad,activation:Default::default()};
        for (id,mode) in [(&desktop,ScopedGyroMode::AsMouse),(&game,ScopedGyroMode::AsRightStick)]{
            select(&mut cfg,id);
            let parent=scope_for_document(base.clone(),&doc,&cfg).unwrap();
            let targets=edit_targets(&parent,&doc,&cfg);
            assert_eq!(targets.len(),2);
            assert_eq!(targets[0],parent);
            let target=targets[1].clone();
            assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&parent,empty,ScopedAxisTuning{gyro_mode:mode,..empty}));
            assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&target,empty,original));
            parents.push(parent);layers.push(target);
        }
        assert_eq!(layers[0]["gyro_layer"],layers[1]["gyro_layer"]);
        assert_eq!(layers[0]["gyro_layer_index"],layers[1]["gyro_layer_index"]);
        assert_ne!(layers[0],layers[1]);
        let old=cfg.native_axes.clone();
        let mut review=ActivationReview::default();
        let proposal=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonNotHeld,
            button_mask:activation_buttons()[1].1}),..original};
        assert!(review.stage_candidate(&layers[0],original,proposal,caps,true,false,20));
        assert_eq!(review.save_candidate_for(&layers[1],original,caps,true,false,21),None);
        review.retarget(); // real chooser retarget discards pending proposal
        for (i,id,mode) in [(1,&game,GyroBehaviorMode::AsRightStick),(0,&desktop,GyroBehaviorMode::AsMouse)]{
            select(&mut cfg,id);
            let parent=scope_for_document(base.clone(),&doc,&cfg).unwrap();
            assert_eq!(parent,parents[i]);
            let target=edit_targets(&parent,&doc,&cfg)[1].clone();
            assert_eq!(target,layers[i]);
            assert_eq!(inherited_mode(&cfg,app,&target),mode);
            let tuning=NativeAxisGroup::desired(app,&cfg.native_axes,&target).unwrap();
            assert_eq!(tuning,original);
            assert_eq!(review.save_candidate_for(&target,tuning,caps,true,false,22),None);
            assert_eq!(overview_saved_label(GyroBehaviorMode::Inherit,&target,&cfg,app),GyroBehaviorMode::Inherit.label());
            let choices=choices_for_review(tuning,caps,true,mode,false);
            assert!(choices[0].0.ends_with(mode.label()));
            assert!(!choices.iter().any(|(label,_)|label.starts_with(t!("Gyro sensitivity"))));
        }
        assert_eq!(cfg.native_axes,old);
        // Fresh explicit mode enables only its response lane; the other
        // base's persisted dormant response and activation are byte-identical.
        let target=&layers[0];
        let selected=choices_for_review(original,caps,true,GyroBehaviorMode::AsMouse,false)
            .into_iter().filter_map(|(_,n)|n).find(|n|n.gyro_mode==ScopedGyroMode::AsMouse).unwrap();
        assert_eq!(selected,ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,..original});
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,target,original,selected));
        let next=choices_for_review(selected,caps,true,GyroBehaviorMode::AsMouse,false)
            .into_iter().filter_map(|(_,n)|n).find(|n|n.gyro_mouse_response.sensitivity_pct==Some(174)).unwrap();
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,target,selected,next));
        assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,&layers[1]),Some(original));
        assert_eq!(next.gyro_gate,original.gyro_gate);
        assert_eq!(next.gyro_stick_response,original.gyro_stick_response);
    }

    #[test]
    fn m54i_activation_restaged_after_cancel_requires_a_fresh_frame_and_exact_saved_value() {
        // All identities/values are synthetic. The two sets intentionally
        // share the same initial tuning and physical button.
        let first = serde_json::json!({"gyro_set_version":1,"set":"First","index":0});
        let second = serde_json::json!({"gyro_set_version":1,"set":"Second","index":1});
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad,
            activation: GyroActivationCapabilities::default(),
        };
        let mask = activation_buttons()[0].1;
        let original = ScopedAxisTuning { gyro_mode: ScopedGyroMode::AsMouse, ..Default::default() };
        let gate = |activation| ScopedAxisTuning {
            gyro_gate: Some(ScopedGyroGate { activation, button_mask: mask }), ..original
        };
        let held = gate(GyroActivation::ButtonHold);
        let inverse = gate(GyroActivation::ButtonNotHeld);
        let mut review = ActivationReview::default();
        let stage = |review: &mut ActivationReview, scope, next, frame| {
            assert!(review.stage_candidate(scope, original, next, caps, true, false, frame));
            let choices = || choices_for(original, caps, true, GyroBehaviorMode::Inherit);
            let rows = review.project(scope, original, Vec::new(), choices(), true);
            let save = rows.intents.iter().filter(|row| **row == Some(ActivationPick::Save)).count();
            assert_eq!(save, 1);
            assert!(matches!(rows.intents[rows.selected], Some(ActivationPick::Stage(_))));
        };
        stage(&mut review, &first, held, 30);
        assert_eq!(review.save_candidate_for(&second, original, caps, true, false, 31), None);
        review.retarget();
        assert_eq!(review.save_candidate_for(&first, original, caps, true, false, 31), None);
        stage(&mut review, &second, inverse, 31);
        // Even if a stale/duplicated selected-row request reaches the chooser
        // twice this frame, it cannot acquire Save authority for the new set.
        for _ in 0..2 {
            assert_eq!(review.save_candidate_for(&second, original, caps, true, false, 31), None);
        }
        // A later request still cannot rebase a draft onto changed saved data.
        assert_eq!(review.save_candidate_for(&second, held, caps, true, false, 32), None);
        assert_eq!(review.save_candidate_for(&first, original, caps, true, false, 32), None);
        // Holding/repeating the pending row over multiple frames remains Stage,
        // including after focus-owner revision changes. A repeated pad press
        // cannot reinterpret that row as Save.
        for frame in 32..=34 {
            let rows = review.project(&second, original, Vec::new(),
                choices_for(original, caps, true, GyroBehaviorMode::Inherit), true);
            let Some(ActivationPick::Stage(_)) = rows.intents[rows.selected] else {
                panic!("repeated pad confirm on the selected pending row became a write intent");
            };
            stage(&mut review, &second, inverse, frame);
            assert_eq!(review.save_candidate_for(&second, original, caps, true, false, frame), None);
        }
        assert_eq!(review.save_candidate_for(&second, original, caps, true, false, 35), Some(inverse));
    }

    #[test]
    fn m55z_response_extremes_follow_saved_output_and_cancel_keeps_both_sets() {
        let app = 77;
        let aim = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735_u64, "account": 7,
            "login_epoch": 3, "game": app, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3","id":"fixture","generation":7,"epoch":"fixture",
                       "vendor":1,"product":2,"gyro_source":"synthetic-imu"},
            "gyro_set_version": 1, "set": "Aim", "index": 0,
        });
        let mut drive = aim.clone();
        drive["set"] = "Drive".into();
        drive["index"] = 1.into();
        let caps = GyroEditorCapabilities {
            output: GyroOutputCapability::NativePad, activation: Default::default(),
        };
        let init = ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsMouse,
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonHold, button_mask: activation_buttons()[0].1,
            }),
            gyro_mouse_response: ScopedGyroResponse { sensitivity_pct: Some(10), deadzone_deg_s: Some(0) },
            gyro_stick_response: ScopedGyroResponse { sensitivity_pct: Some(500), deadzone_deg_s: Some(45) },
            ..Default::default()
        };
        let mut cfg = GameControllerConfig::default();
        for scope in [&aim, &drive] {
            assert!(NativeAxisGroup::set(app, &mut cfg.native_axes, scope, Default::default(), init));
        }

        let rows = |tuning| choices_for(tuning, caps, true, GyroBehaviorMode::Off);
        let current = |tuning: ScopedAxisTuning, label: String| {
            let matching: Vec<_> = rows(tuning).into_iter()
                .filter(|(title, _)| title == &format!("{label} · {}", t!("Current"))).collect();
            assert_eq!(matching, vec![(format!("{label} · {}", t!("Current")), Some(tuning))]);
        };
        current(init, format!("{}: 10%", t!("Gyro sensitivity")));
        current(init, format!("{}: 0°/s", t!("Gyro deadzone")));
        let numeric = |old, caption: String| {
            rows(old).into_iter().find(|(label, _)| label == &caption).unwrap().1.unwrap()
        };
        let mouse_fine = numeric(init, format!("{}: 11%", t!("Gyro sensitivity")));
        assert_eq!(mouse_fine.gyro_mouse_response.sensitivity_pct, Some(11));
        assert_eq!(mouse_fine.gyro_stick_response,init.gyro_stick_response);
        let explicit_inherit = numeric(init, format!("{}: {}", t!("Gyro deadzone"),t!("Inherit")));
        assert_eq!(explicit_inherit.gyro_mouse_response.deadzone_deg_s, None);
        assert_ne!(explicit_inherit, init);

        let mut review = ActivationReview::default();
        let pending = ScopedAxisTuning {
            gyro_gate: Some(ScopedGyroGate {
                activation: GyroActivation::ButtonNotHeld, button_mask: activation_buttons()[1].1,
            }),
            ..init
        };
        assert!(review.stage_candidate(&aim, init, pending, caps, true, false, 10));
        let stick = numeric(init, GyroBehaviorMode::AsRightStick.label().to_owned());
        // A confirmed mode change on the other set must use that set's readback.
        assert_eq!(stick, ScopedAxisTuning { gyro_mode: ScopedGyroMode::AsRightStick, ..init });
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&drive,init,stick));
        assert_eq!(review.save_candidate_for(&drive,init,caps,true,false,11),None);
        assert_eq!(review.save_candidate_for(&aim,stick,caps,true,false,11),None);
        review.retarget();
        assert_eq!(review.save_candidate_for(&aim,init,caps,true,false,12),None);
        let bytes = serde_json::to_vec(&cfg.native_axes).unwrap();
        let persisted: Vec<NativeAxisGroup> = serde_json::from_slice(&bytes).unwrap();
        let drive_after = NativeAxisGroup::desired(app,&persisted,&drive).unwrap();
        let aim_after = NativeAxisGroup::desired(app,&persisted,&aim).unwrap();
        assert_eq!(drive_after,stick);
        assert_eq!(aim_after,init);
        assert_eq!(aim_after.gyro_gate,drive_after.gyro_gate);
        current(drive_after,format!("{}: 500%",t!("Gyro sensitivity")));
        current(drive_after,format!("{}: 45°/s",t!("Gyro deadzone")));
        current(aim_after,format!("{}: 10%",t!("Gyro sensitivity")));
        let stick_fine = numeric(drive_after,format!("{}: 499%",t!("Gyro sensitivity")));
        assert_eq!(stick_fine.gyro_stick_response.sensitivity_pct,Some(499));
        assert_eq!(stick_fine.gyro_mouse_response,init.gyro_mouse_response);
        assert!(!can_write_choice(aim_after,stick_fine,caps,true,false),
            "selecting a mode must not smuggle an edit into the other response");
        assert!(!can_write_choice(drive_after,stick_fine,caps,true,true),
            "a replacement pending source cannot authorize an old edit");
        let returned = ActivationReview::default().project(&drive,drive_after,Vec::new(),rows(drive_after),true);
        assert!(!returned.intents.contains(&Some(ActivationPick::Save)));
    }

    #[test]
    fn m58e_device_default_set_off_and_inherited_layer_follow_only_the_exact_parent() {
        // Same document and IMU, distinct base sets, identically named layer.
        let document = LayoutDocument::parse(r#""controller_mappings" {
            "actions" {"Foot" {"title" "Foot"} "Drive" {"title" "Drive"}}
            "action_layers" {"Aim" {"title" "Aim"}}
            "preset" {"id" "0" "name" "Foot"}
            "preset" {"id" "1" "name" "Drive"}
            "preset" {"id" "2" "name" "Aim"}
        }"#).unwrap();
        let app = 81;
        let base = serde_json::json!({
            "scope_version":2, "owner":76561197960265735_u64, "account":7,
            "login_epoch":3, "game":app, "choice":BindingChoice::Auto,
            "layout_sha256":"a".repeat(64), "copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"fixture","generation":7,"epoch":"fixture",
                "vendor":1,"product":2,"gyro_source":"synthetic-imu"}
        });
        let identity = |name:&str,index:u64| {
            let mut result=base.clone();
            result["device"].as_object_mut().unwrap().remove("gyro_source");
            result["set"]=name.into();
            result["index"]=index.into();
            result
        };
        let foot=identity("Foot",0);
        let drive=identity("Drive",1);
        let mut cfg=GameControllerConfig{gyro_behavior:GyroBehaviorMode::AsRightStick,..Default::default()};
        let caps=GyroEditorCapabilities{output:GyroOutputCapability::NativePad,activation:Default::default()};
        let empty=ScopedAxisTuning::default();
        let device_saved=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,..empty};
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&base,empty,device_saved));
        let select=|cfg:&mut GameControllerConfig, identity:&serde_json::Value| {
            cfg.action_set_scope=Some(identity.clone());
            cfg.action_set_history=vec![identity.clone()];
            scope_for_document(base.clone(),&document,cfg).unwrap()
        };
        let a=select(&mut cfg,&foot);
        let b=select(&mut cfg,&drive);
        let la=edit_targets(&a,&document,&cfg)[1].clone();
        let lb=edit_targets(&b,&document,&cfg)[1].clone();
        assert_ne!(la,lb);
        let dormant=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{
            activation:GyroActivation::ButtonHold,button_mask:activation_buttons()[0].1}),
            gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(137),deadzone_deg_s:Some(8)},
            ..empty};
        for target in [&a,&b,&la,&lb] {
            assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,target,empty,dormant));
        }
        let row=|cfg:&GameControllerConfig,target:&serde_json::Value,which:GyroBehaviorMode| {
            let saved=NativeAxisGroup::desired(app,&cfg.native_axes,target).unwrap();
            let inherited=inherited_mode(cfg,app,target);
            let index=GyroBehaviorMode::CHOICES.iter().position(|&m|m==which).unwrap();
            let rows=choices_for_review(saved,caps,true,inherited,false);
            if which==GyroBehaviorMode::Inherit {
                assert_eq!(rows[index].0,format!("{}: {}",t!("Inherit"),inherited.label()));
            } else {
                assert_eq!(rows[index].0,which.label());
            }
            rows[index].1.unwrap()
        };
        let off=row(&cfg,&a,GyroBehaviorMode::Off);
        assert_eq!(off,ScopedAxisTuning{gyro_mode:ScopedGyroMode::Off,..dormant});
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&a,dormant,off));
        // Parent Off must outrank a live device AsMouse, while the other
        // parent's Inherit still resolves through the device, not the global.
        for (id,parent,layer,expected) in [
            (&drive,&b,&lb,GyroBehaviorMode::AsMouse),
            (&foot,&a,&la,GyroBehaviorMode::Off),
            (&drive,&b,&lb,GyroBehaviorMode::AsMouse),
        ] {
            assert_eq!(select(&mut cfg,id),*parent);
            assert_eq!(edit_targets(parent,&document,&cfg),vec![parent.clone(),layer.clone()]);
            assert_eq!(inherited_mode(&cfg,app,layer),expected);
            assert_eq!(scoped_gyro_saved(&cfg,app,Some(layer)),Some(GyroBehaviorMode::Inherit));
            assert_eq!(row(&cfg,layer,GyroBehaviorMode::Inherit),dormant);
        }
        let explicit=row(&cfg,&lb,GyroBehaviorMode::AsRightStick);
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&lb,dormant,explicit));
        let restored=row(&cfg,&a,GyroBehaviorMode::Inherit);
        assert_eq!(restored,dormant);
        assert!(NativeAxisGroup::set(app,&mut cfg.native_axes,&a,off,restored));
        // A delayed compare/write carrying the retired Off cannot undo the new Inherit.
        assert!(!NativeAxisGroup::set(app,&mut cfg.native_axes,&a,off,off));
        assert_eq!(inherited_mode(&cfg,app,&la),GyroBehaviorMode::AsMouse);
        let encoded=serde_json::to_vec(&cfg.native_axes).unwrap();
        cfg.native_axes=serde_json::from_slice(&encoded).unwrap();
        assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,&base),Some(device_saved));
        for target in [&a,&b,&la] {
            assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,target),Some(dormant));
        }
        assert_eq!(NativeAxisGroup::desired(app,&cfg.native_axes,&lb),Some(explicit));
        assert_eq!(cfg.gyro_behavior,GyroBehaviorMode::AsRightStick);
    }
}
