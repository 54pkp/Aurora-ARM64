//! Pure chooser mapping for the versioned exact IMU/base-set editor.
use super::*;
use client::pads::{GyroActivationCapability, GyroEditorCapabilities, ScopedGyroGate};
use client::pads::gyro::{GyroActivation, activation_buttons};

pub(super) fn scope_for_document(base:serde_json::Value, doc:&LayoutDocument, cfg:&GameControllerConfig)->Option<serde_json::Value>{
    let (_,sets)=client::parse_vdf_summary(&doc.write());
    let mut identities=cfg.action_set_history.clone();
    if let Some(scope)=cfg.action_set_scope.as_ref().filter(|scope|!identities.contains(scope)){identities.push(scope.clone());}
    let selected=client::pads::selected_gyro_scope(&base,doc,&sets,&identities);
    if selected.is_none() && cfg.native_axes.iter().any(|group|group.scope.get("gyro_set_version").is_some()
        && client::pads::gyro_device_scope(&group.scope).as_ref()==Some(&base)){
        return None;
    }
    selected.or(Some(base))
}
fn is_set(scope:&serde_json::Value)->bool{scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)}
fn inherited_mode(cfg:&GameControllerConfig, id:AppId, scope:&serde_json::Value)->GyroBehaviorMode{
    let old=client::pads::gyro_device_scope(scope).and_then(|base|NativeAxisGroup::desired(id,&cfg.native_axes,&base))
        .map(|t|GyroBehaviorMode::from_scoped(t.gyro_mode)).unwrap_or_default();
    if old!=GyroBehaviorMode::Inherit{old}else{cfg.gyro_behavior}
}
// The persisted StickTouch gate is driven by physical SDL trackpad contact.
fn activation_caption_key(activation: GyroActivation) -> &'static str {
    match activation {
        GyroActivation::StickTouch => "Trackpad Touch",
        other => other.label(),
    }
}

pub(super) fn activation_label(gate:Option<ScopedGyroGate>)->String {
    match gate {
        None=>t!("Inherit").into(),
        Some(g) if g.activation==GyroActivation::ButtonHold=>{
            let button=activation_buttons().iter().find(|(_,mask)|*mask==g.button_mask).map(|(label,_)|i18n::tr(label)).unwrap_or(t!("Unknown"));
            format!("{}: {}",t!("Button Hold"),button)
        }
        Some(g)=>i18n::tr(activation_caption_key(g.activation)).into(),
    }
}
pub(super) fn saved_label(mode:GyroBehaviorMode,scope:&serde_json::Value,cfg:&GameControllerConfig,id:AppId)->String{
    if !is_set(scope){return mode.label().into();}
    let gate=NativeAxisGroup::desired(id,&cfg.native_axes,scope).map(|v|v.gyro_gate).unwrap_or(None);
    format!("{} · {}: {}",mode.label(),t!("Activation"),activation_label(gate))
}
/// The dropdown stays in the existing review workflow. Unavailable entries
/// retain their label and reason but map to no action; never shift indices at
/// apply. The displayed gate is persisted independently from the behavior.
pub(super) fn choices(ticket:&ScopedAxisEdit)->Vec<(String,Option<ScopedAxisTuning>)>{
    let Some(caps)=ticket.gyro_caps else{return vec![]};
    choices_for(ticket.tuning,caps,is_set(&ticket.scope),inherited_mode(&ticket.expected,ticket.visit.game,&ticket.scope))
}
fn choices_for(tuning:ScopedAxisTuning,caps:GyroEditorCapabilities,selected_set:bool,inherited:GyroBehaviorMode)
    ->Vec<(String,Option<ScopedAxisTuning>)>{
    let available=|label:String,allowed:bool|if allowed{label}else{format!("{} · {}",label,t!("Unavailable"))};
    let mut out:Vec<_>=GyroBehaviorMode::CHOICES.iter().map(|&mode|{
        let label=if mode==GyroBehaviorMode::Inherit {
            format!("{}: {}",t!("Inherit"),if inherited==GyroBehaviorMode::Inherit{t!("Follow global")}else{inherited.label()})
        }else{mode.label().to_owned()};
        let allowed=caps.output.allows(mode.scoped());
        (available(label,allowed),allowed.then_some(ScopedAxisTuning{gyro_mode:mode.scoped(),..tuning}))
    }).collect();
    if !selected_set{return out;}
    let mut gate_choices=vec![None];
    for activation in [GyroActivation::AlwaysOn,GyroActivation::LeftTriggerPull,GyroActivation::RightTriggerPull,
        GyroActivation::StickTouch,GyroActivation::BackPaddle]{
        gate_choices.push(Some(ScopedGyroGate{activation,button_mask:0}));
    }
    gate_choices.extend(activation_buttons().iter().map(|&(_,mask)|Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:mask})));
    for gate in gate_choices {
        let allowed=gate.is_none_or(|gate|gate.valid() && caps.activation.for_mode(gate.activation)==GyroActivationCapability::Supported);
        let label=format!("{}: {}{}",t!("Activation"),activation_label(gate),if gate==tuning.gyro_gate{format!(" · {}",t!("Current"))}else{String::new()});
        out.push((available(label,allowed),allowed.then_some(ScopedAxisTuning{gyro_gate:gate,..tuning})));
    }
    out
}
pub(super) fn can_write(ticket:&ScopedAxisEdit,next:ScopedAxisTuning)->bool{
    let Some(caps)=ticket.gyro_caps else{return false};
    caps.output.allows(next.gyro_mode) && next.gyro_gate.is_none_or(|gate|{
        is_set(&ticket.scope) && gate.valid() && caps.activation.for_mode(gate.activation)==GyroActivationCapability::Supported
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::pads::{GyroActivationCapabilities,GyroOutputCapability};
    #[test]
    fn w52_scoped_gyro_trackpad_caption_reuses_existing_locales() {
        let key = activation_caption_key(GyroActivation::StickTouch);
        for (locale, caption) in [
            ("en", "Trackpad Touch"),
            ("zh-CN", "触控板触摸"),
            ("es", "Toque del panel táctil"),
            ("fr", "Contact sur le pavé tactile"),
            ("ru", "Касание трекпада"),
        ] {
            assert_eq!(i18n::tr_for_code(locale, key), caption);
        }
        for activation in [
            GyroActivation::AlwaysOn,
            GyroActivation::LeftTriggerPull,
            GyroActivation::RightTriggerPull,
            GyroActivation::BackPaddle,
            GyroActivation::ButtonHold,
        ] {
            assert_eq!(activation_caption_key(activation), activation.label());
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
}
