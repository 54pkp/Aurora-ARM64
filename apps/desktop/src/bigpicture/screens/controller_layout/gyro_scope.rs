//! Pure chooser mapping for the versioned exact IMU/base-set editor.
use super::*;
use client::pads::{GyroActivationCapability, GyroEditorCapabilities, ScopedGyroGate, ScopedGyroResponse};
use client::pads::gyro::{GyroActivation, activation_buttons};
use super::super::controller_view::activation_label;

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
}
