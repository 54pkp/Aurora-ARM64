//! Independent gyro settings are keyed by the selected base *and* the layer.
//! Only a live native observation may supply the runtime stack. Editor targets
//! and persisted rows are never observations.
use super::*;
use serde_json::Value;

const LAYER: &str = "gyro_layer";
const ORDINAL: &str = "gyro_layer_index";

pub(super) fn well_formed(scope: &Value) -> bool {
    if scope.get("gyro_live_stack").is_some() || scope.get("gyro_live_epoch").is_some() {
        return false; // transient producer keys cannot become persisted programs
    }
    match (scope.get(LAYER), scope.get(ORDINAL)) {
        (None, None) => true,
        (Some(name), Some(index)) => {
            scope["gyro_set_version"].as_u64() == Some(1)
                && scope["device"]["gyro_source"].as_str().is_some()
                && scope["set"].as_str().is_some()
                && scope["index"].as_u64().zip(index.as_u64()).is_some_and(|(base, layer)| {
                    base != layer && usize::try_from(layer).is_ok()
                })
                && name.as_str().is_some_and(|s| !s.is_empty() && s != scope["set"].as_str().unwrap_or(""))
        }
        _ => false,
    }
}

pub fn gyro_parent_scope(scope: &Value) -> Option<Value> {
    if scope["gyro_set_version"].as_u64() != Some(1) || !well_formed(scope) {
        return None;
    }
    let mut parent = scope.clone();
    parent.as_object_mut()?.remove(LAYER);
    parent.as_object_mut()?.remove(ORDINAL);
    Some(parent)
}

#[derive(Debug)]
pub(super) struct Catalog(Vec<(String, usize, Option<String>)>);

impl Catalog {
    pub(super) fn new(doc: &LayoutDocument, sets: &[ActionSetSummary]) -> Self {
        let mappings = doc.mappings();
        let mut defs = mappings.iter().filter(|(key, _)| key.eq_ignore_ascii_case("action_layers"));
        let Some(layers) = defs.next().and_then(|(_, v)| v.as_obj()) else { return Self(vec![]) };
        if defs.next().is_some() { return Self(vec![]) }
        let presets: Vec<_> = mappings.iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset"))
            .map(|(_, v)| v.as_obj().and_then(|p| p.str("name"))).collect();
        // Imported layers have no parent declaration in Steam Input. The row
        // still belongs to one concrete base, and must be observed on it.
        let mut result = vec![];
        let authored = OnceLock::new();
        for (i, item) in sets.iter().enumerate().filter(|(_, item)| item.is_layer) {
            let key = item.name.as_str();
            if key.is_empty() || sets.iter().filter(|s| s.name.eq_ignore_ascii_case(key)).count() != 1
                || presets.get(i) != Some(&Some(key))
                || presets.iter().flatten().filter(|n| n.eq_ignore_ascii_case(key)).count() != 1 {
                continue;
            }
            let mut matches = layers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(key));
            let Some((actual, def)) = matches.next() else { continue };
            let Some(def) = def.as_obj() else { continue };
            if matches.next().is_some() || actual != key { continue }
            let parent = if def.get("aurora_parent_set_key").is_some() || def.get("aurora_layer_author_version").is_some() {
                let Some(parent) = authored.get_or_init(|| doc.editable_action_layers().unwrap_or_default())
                    .iter().find(|(id, _, _)| id == key).map(|(_, _, p)| p.clone()) else { continue };
                Some(parent)
            } else { None };
            result.push((key.to_owned(), i, parent));
        }
        Self(result)
    }

    fn scope(&self, parent: &Value, key: &str) -> Option<Value> {
        let (_, index, _) = self.0.iter().find(|(id, _, owner)| {
            id == key && owner.as_deref().is_none_or(|owner| parent["set"].as_str() == Some(owner))
        })?;
        let mut value = parent.clone();
        value[LAYER] = key.into();
        value[ORDINAL] = (*index).into();
        Some(value)
    }
}

pub fn gyro_edit_layer_scopes(parent: &Value, doc: &LayoutDocument) -> Vec<Value> {
    let Some(base) = gyro_device_scope(parent) else { return vec![] };
    let Some(i) = parent["index"].as_u64().and_then(|i| usize::try_from(i).ok()) else { return vec![] };
    let Some(name) = parent["set"].as_str() else { return vec![] };
    let (_, sets) = parse_vdf_summary(&doc.write());
    if gyro_scope_for_preset(&base, doc, &sets, i, name).as_ref() != Some(parent) {
        return vec![];
    }
    let catalog = Catalog::new(doc, &sets);
    catalog.0.iter().filter_map(|(key, _, _)| catalog.scope(parent, key)).collect()
}

pub(super) fn required(groups: &[NativeAxisGroup], parent: &Value) -> bool {
    groups.iter().filter(|g| g.scope.get(LAYER).is_some()).any(|g| {
        gyro_parent_scope(&g.scope).is_some_and(|p| same_gyro_denial_scope(&p, parent))
    })
}

fn overlay(mut lower: ScopedAxisTuning, layer: ScopedAxisTuning) -> ScopedAxisTuning {
    if layer.gyro_mode != GyroBehaviorMode::Inherit {
        // A response belongs to exactly one output type. Do not carry the
        // old mode's parameters onto a different destination.
        let same_mode = layer.gyro_mode == lower.gyro_mode;
        lower.gyro_mode = layer.gyro_mode;
        if let Some(local) = layer.gyro_response(layer.gyro_mode) {
            let inherited = same_mode.then(|| lower.gyro_response(layer.gyro_mode)).flatten().unwrap_or_default();
            lower.set_gyro_response(layer.gyro_mode, ScopedGyroResponse {
                sensitivity_pct: local.sensitivity_pct.or(inherited.sensitivity_pct),
                deadzone_deg_s: local.deadzone_deg_s.or(inherited.deadzone_deg_s),
            });
        }
    }
    lower.gyro_gate = layer.gyro_gate.or(lower.gyro_gate);
    // Only the resolved destination is live. Discard inactive response data
    // in this projection (not in the saved layout) on every stack transition.
    if lower.gyro_mode != GyroBehaviorMode::AsMouse {
        lower.gyro_mouse_response = Default::default();
    }
    if lower.gyro_mode != GyroBehaviorMode::AsRightStick {
        lower.gyro_stick_response = Default::default();
    }
    lower
}

fn resolve(catalog: &Catalog, base: &Value, parent: &Value, groups: &[NativeAxisGroup],
    stack: &[String]) -> Option<ScopedAxisTuning> {
    // A matching layer label is not permission to read another game's or
    // manual layout's base tuning. Reject mixed proofs before any fallback.
    if gyro_parent_scope(parent).as_ref() != Some(parent)
        || gyro_device_scope(parent).as_ref() != Some(base)
        || gyro_source_review_pending(groups, parent) { return None; }
    let mut effect = gyro_route_tuning(groups, base, Some(parent)).unwrap_or_default();
    for (i, key) in stack.iter().enumerate() {
        if stack[..i].contains(key) { return None; }
        let scope = catalog.scope(parent, key)?;
        if gyro_source_review_pending(groups, &scope) { return None; }
        if let Some(local) = groups.iter().find(|g| g.scope == scope) {
            effect = overlay(effect, local.tuning);
        }
    }
    Some(effect)
}

#[derive(Clone)]
pub(super) struct Lease {
    source: Value,
    index: usize,
    stack: Vec<String>,
    epoch: u64,
}
impl Lease {
    fn read<'a>(source: &Value, index: usize, runtime: &'a ActionRuntime,
        current: &CurrentAction, generation: u64) -> Option<&'a RuntimeActionReceipt> {
        let (device, since) = crate::pads::gyro_action_generation(source)?;
        let now = Instant::now();
        // Read-side consumers must not wait for the selector while holding the
        // runtime (or native output) guard. Match the same foreground checks.
        let selected = APP_BINDINGS.get()?.try_lock().ok()?;
        let app = current.proof.app;
        let selection = (selected.revisions.get(&app).copied().unwrap_or(0),
            selected.choices.get(&app).cloned().unwrap_or_default());
        let fg = checked_foreground(runtime, app, active_game_app_id(),
            ACTIVE_ACTIVATION.load(Acquire), &selection, now)?;
        if !same_publication(&fg, current) { return None; }
        let receipt = runtime.native.get(&device)?;
        (receipt.at >= since && receipt.native_matches(current, device, generation, index, now))
            .then_some(receipt)
    }

    pub(super) fn current(&self, runtime: &ActionRuntime, current: &CurrentAction, generation: u64) -> bool {
        Self::read(&self.source, self.index, runtime, current, generation)
            .is_some_and(|r| self.matches_observation(r.layer_epoch, &r.observation.layers))
    }

    fn matches_observation(&self, epoch: u64, layers: &[String]) -> bool {
        epoch == self.epoch && layers == self.stack.as_slice()
    }
}

impl NativeRoute {
    /// Keep the already admitted layer's exact source and epoch, not an
    /// independently resolved replacement. Weak publication ownership cannot
    /// extend the lifetime of a retiring foreground/layout.
    pub(crate) fn native_gyro_layer_witness(&self) -> Option<Arc<dyn Fn() -> bool + Send + Sync>> {
        let lease = self.gyro_layer_lease.clone()?;
        let launch = Arc::downgrade(&self.current.launch);
        let proof = Arc::downgrade(&self.current.proof);
        let active_epoch = self.current.active_epoch;
        let generation = self.generation.3;
        Some(Arc::new(move || {
            let (Some(launch), Some(proof)) = (launch.upgrade(), proof.upgrade()) else { return false; };
            let current = CurrentAction { launch, proof, active_epoch };
            ACTION_RUNTIME.get().and_then(|lock| lock.try_lock().ok())
                .is_some_and(|runtime| lease.current(&runtime, &current, generation))
        }))
    }

    #[cfg(test)]
    pub(crate) fn synthetic_native_gyro_layer_witness(
        epoch: u64, stack: Vec<String>, observed: Arc<Mutex<Option<(u64, Vec<String>)>>>,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        // Synthetic observation only; deliberately not a source, foreground,
        // config or device grant. Exercise the production epoch/stack matcher.
        let lease = Lease { source: Value::Null, index: 0, stack, epoch };
        Arc::new(move || observed.try_lock().ok().is_some_and(|runtime|
            runtime.as_ref().is_some_and(|(epoch, stack)| lease.matches_observation(*epoch, stack))))
    }
}

pub(super) fn route(current: CurrentAction, base: &Value, parent: &Value, groups: &[NativeAxisGroup],
    generation: u64) -> Option<NativeRoute> {
    let source = base.get("device")?.clone();
    source.get("gyro_source")?.as_str()?;
    let index = usize::try_from(parent["index"].as_u64()?).ok()?;
    let (stack, epoch) = {
        let runtime = action_runtime().try_lock().ok()?;
        let observed = Lease::read(&source, index, &runtime, &current, generation)?;
        (observed.observation.layers.clone(), observed.layer_epoch)
    };
    let catalog = current.proof.gyro_layers.get_or_init(|| Catalog::new(&current.proof.document, &current.proof.sets));
    let tuning = resolve(catalog, base, parent, groups, &stack)?;
    let mut output_id = parent.clone();
    output_id["gyro_live_stack"] = serde_json::json!(&stack);
    output_id["gyro_live_epoch"] = epoch.into();
    let mut result = NativeRoute::new(current, output_id, generation, BTreeMap::new(), Some(tuning), None);
    result.gyro_layer_lease = Some(Lease { source, index, stack, epoch });
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const DOC: &str = r#""controller_mappings" {
        "actions" {"Play" {"title" "Play"} "Menu" {"title" "Menu"}}
        "action_layers" {"Aim" {"title" "Mode"} "Zoom" {"title" "Mode"}}
        "preset" {"id" "0" "name" "Play"}
        "preset" {"id" "1" "name" "Menu"}
        "preset" {"id" "2" "name" "Aim"}
        "preset" {"id" "3" "name" "Zoom"}
    }"#;
    fn fixture() -> (LayoutDocument, Value, Value, Catalog) {
        let d = LayoutDocument::parse(DOC).unwrap();
        let (_, sets) = parse_vdf_summary(DOC);
        let device=json!({"id":"fixture","backend":"SDL3","vendor":1,"product":2,"generation":7,"epoch":"trial","gyro_source":"sdl3:7"});
        let base=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),Path::new("fixture-only"),&device).unwrap();
        let parent=gyro_scope_for_preset(&base,&d,&sets,0,"Play").unwrap();
        let catalog=Catalog::new(&d,&sets);
        (d,base,parent,catalog)
    }
    fn row(scope: Value, mode: GyroBehaviorMode, gain:u16, dz:u8) -> NativeAxisGroup {
        let mut tuning = ScopedAxisTuning { gyro_mode: mode, ..Default::default() };
        assert!(tuning.set_gyro_response(mode,ScopedGyroResponse{sensitivity_pct:Some(gain),deadzone_deg_s:Some(dz)}));
        NativeAxisGroup{scope,tuning}
    }

    #[test]
    fn w52_gyro_layer_picker_and_receiver_share_scope_and_unwind() {
        use GyroBehaviorMode::{AsMouse,AsRightStick};
        let (doc,base,parent,catalog)=fixture();
        let choices=gyro_edit_layer_scopes(&parent,&doc);
        assert_eq!(choices.len(),2);
        assert_eq!(choices[0],catalog.scope(&parent,"Aim").unwrap());
        assert_eq!(choices[1],catalog.scope(&parent,"Zoom").unwrap());
        let mut aim=row(choices[0].clone(),AsRightStick,90,5);
        let gate=ScopedGyroGate{activation:crate::pads::gyro::GyroActivation::ButtonHold,button_mask:0x0200};
        aim.tuning.gyro_gate=Some(gate);
        let groups=vec![row(parent.clone(),AsMouse,115,2),aim,row(choices[1].clone(),AsMouse,150,9)];
        assert!(NativeAxisGroup::validate(42,&groups));
        let eval=|layers:&[&str]|resolve(&catalog,&base,&parent,&groups,&layers.iter().map(|n|n.to_string()).collect::<Vec<_>>()).unwrap();
        let base_only=eval(&[]);
        assert_eq!(base_only.gyro_mode,AsMouse);
        assert_eq!(base_only.gyro_mouse_response.sensitivity_pct,Some(115));
        let lower=eval(&["Aim"]);
        assert_eq!((lower.gyro_mode,lower.gyro_stick_response.deadzone_deg_s,lower.gyro_gate),(AsRightStick,Some(5),Some(gate)));
        let upper=eval(&["Aim","Zoom"]);
        assert_eq!((upper.gyro_mode,upper.gyro_mouse_response.sensitivity_pct,upper.gyro_gate),(AsMouse,Some(150),Some(gate)));
        assert_eq!(lower.gyro_mouse_response,ScopedGyroResponse::default());
        assert_eq!(upper.gyro_stick_response,ScopedGyroResponse::default());
        assert_eq!(eval(&["Aim"]),lower);
        assert_eq!(eval(&[]),base_only);
        assert!(resolve(&catalog,&base,&parent,&groups,&["Aim".into(),"Aim".into()]).is_none());
        assert!(resolve(&catalog,&base,&parent,&groups,&["Mode".into()]).is_none());
        assert!(resolve(&catalog,&base,&parent,&groups,&["play".into()]).is_none());
    }

    #[test]
    fn w53_m28u_reverse_gate_and_dormant_response_restore_across_layers_and_template() {
        use GyroBehaviorMode::{AsMouse,AsRightStick,Off};
        use crate::pads::gyro::GyroActivation::{ButtonHold,ButtonNotHeld};
        let (_,base,parent,catalog)=fixture();
        let reverse=ScopedGyroGate{activation:ButtonNotHeld,button_mask:0x0200};
        let forward=ScopedGyroGate{activation:ButtonHold,button_mask:0x0100};
        let mut mouse=row(parent.clone(),AsMouse,165,4);
        mouse.tuning.gyro_gate=Some(reverse);
        let mut stick=row(catalog.scope(&parent,"Aim").unwrap(),AsRightStick,90,8);
        stick.tuning.gyro_gate=Some(forward);
        let off=NativeAxisGroup { scope:catalog.scope(&parent,"Zoom").unwrap(),
            tuning:ScopedAxisTuning { gyro_mode:Off, gyro_gate:Some(reverse),
                gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(175),deadzone_deg_s:Some(7)},
                ..Default::default() } };
        let groups=vec![mouse,stick,off];
        assert!(NativeAxisGroup::validate(42,&groups));
        let wire=serde_json::to_string(&groups).unwrap();
        let loaded:Vec<NativeAxisGroup>=serde_json::from_str(&wire).unwrap();
        let eval=|layers:&[&str]|resolve(&catalog,&base,&parent,&loaded,&layers.iter().map(|n|n.to_string()).collect::<Vec<_>>()).unwrap();
        let original=eval(&[]);
        assert_eq!((original.gyro_mode,original.gyro_gate,original.gyro_mouse_response.sensitivity_pct,
            original.gyro_mouse_response.deadzone_deg_s),(AsMouse,Some(reverse),Some(165),Some(4)));
        let aimed=eval(&["Aim"]);
        assert_eq!((aimed.gyro_mode,aimed.gyro_gate,aimed.gyro_stick_response.sensitivity_pct,
            aimed.gyro_stick_response.deadzone_deg_s),(AsRightStick,Some(forward),Some(90),Some(8)));
        let disabled=eval(&["Aim","Zoom"]);
        assert_eq!(disabled.gyro_mode,Off);
        assert_eq!(disabled.gyro_mouse_response,ScopedGyroResponse::default());
        assert_eq!(disabled.gyro_stick_response,ScopedGyroResponse::default());
        assert_eq!(eval(&["Aim"]),aimed);
        assert_eq!(eval(&[]),original);
        assert_eq!(loaded[2].tuning.gyro_mouse_response.sensitivity_pct,Some(175),"disable cannot erase dormant settings");
        let mut other_base=base.clone();
        other_base["layout_sha256"]="b".repeat(64).into();
        let mut other_parent=parent.clone();
        other_parent["layout_sha256"]="b".repeat(64).into();
        assert!(!required(&loaded,&other_parent));
        let other=resolve(&catalog,&other_base,&other_parent,&loaded,&["Aim".into()]).unwrap();
        assert_eq!(other.gyro_mode,GyroBehaviorMode::Inherit);
        assert!(other.gyro_gate.is_none() && other.gyro_stick_response==ScopedGyroResponse::default());
        assert_eq!(eval(&[]),original);
    }

    #[test]
    fn w52_gyro_layer_never_borrows_another_source_parent_or_game() {
        let (doc,base,parent,catalog)=fixture();
        let aim=catalog.scope(&parent,"Aim").unwrap();
        let groups=vec![row(aim.clone(),GyroBehaviorMode::AsMouse,160,12)];
        let mut replacement=parent.clone(); replacement["device"]["gyro_source"]="odin:8".into();
        let replacement_base=gyro_device_scope(&replacement).unwrap();
        assert!(required(&groups,&replacement)); // same physical connection: denial only
        assert!(resolve(&catalog,&replacement_base,&replacement,&groups,&["Aim".into()]).is_none());
        for (key,value) in [("game",json!(43)),("choice",json!({"Custom":"different"})),
            ("layout_sha256",json!("b".repeat(64)))] {
            let mut foreign=parent.clone();foreign[key]=value;
            assert!(resolve(&catalog,&base,&foreign,&groups,&["Aim".into()]).is_none());
        }
        let mut another=parent.clone(); another["set"]="Menu".into();another["index"]=1.into();
        assert!(!required(&groups,&another));
        let local=resolve(&catalog,&base,&another,&groups,&["Aim".into()]).unwrap();
        assert_ne!(local.gyro_mouse_response.sensitivity_pct,Some(160));
        another=parent.clone();another["game"]=43.into();assert!(!required(&groups,&another));
        another=parent.clone();another["device"]["generation"]=9.into();assert!(!required(&groups,&another));
        let mut broken=aim.clone();broken.as_object_mut().unwrap().remove(ORDINAL);
        assert!(!NativeAxisGroup::validate(42,&[row(broken,GyroBehaviorMode::AsMouse,100,2)]));
        let mut transient=aim;transient["gyro_live_epoch"]=12.into();assert!(!well_formed(&transient));
        assert!(gyro_edit_layer_scopes(&base,&doc).is_empty());
    }

    #[test]
    fn w52_gyro_layer_broken_parent_and_ambiguous_keys_are_not_editable() {
        let (_,_,p,_)=fixture();
        for text in [DOC.replace("\"Zoom\"","\"aim\""),
            DOC.replace("\"Aim\" {\"title\" \"Mode\"}", "\"Aim\" {\"title\" \"Mode\" \"aurora_parent_set_key\" \"Menu\"}")] {
            let d=LayoutDocument::parse(&text).unwrap();
            assert!(!gyro_edit_layer_scopes(&p,&d).iter().any(|s|s[LAYER].as_str()==Some("Aim")));
        }
    }
}
