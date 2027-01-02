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

/// Only an exact persisted base programme may impose set-specific positive
/// tuning. A pure Inherit/Off marker, or a device-only preference, intentionally
/// preserves its independent route. A set-local gate can affect an inherited
/// positive mode too; global selection alone does not authorize that override.
pub(super) fn base_requires_observation(groups: &[NativeAxisGroup], parent: &Value, tuning: ScopedAxisTuning) -> bool {
    tuning.gyro_mode != GyroBehaviorMode::Off && groups.iter().any(|g| g.scope == *parent
        && (matches!(g.tuning.gyro_mode, GyroBehaviorMode::AsRightStick | GyroBehaviorMode::AsMouse)
            || g.tuning.gyro_gate.is_some())
    )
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
        Self::receipt_matches(receipt, current, device, since, generation, index, now)
            .then_some(receipt)
    }

    fn receipt_matches(receipt: &RuntimeActionReceipt, current: &CurrentAction, device: u32,
        since: Instant, generation: u64, index: usize, now: Instant) -> bool {
        receipt.at >= since && receipt.native_matches(current, device, generation, index, now)
    }

    fn from_receipt(source: Value, index: usize, receipt: &RuntimeActionReceipt) -> Self {
        Self { source, index, stack: receipt.observation.layers.clone(), epoch: receipt.layer_epoch }
    }

    fn observe(base: &Value, parent: &Value, current: &CurrentAction, generation: u64) -> Option<Self> {
        // A saved parent and exact native endpoint have already been verified
        // by the route selector. The receipt, not that selection, grants aim.
        let source = base.get("device")?.clone();
        source.get("gyro_source")?.as_str()?;
        let index = usize::try_from(parent["index"].as_u64()?).ok()?;
        let runtime = action_runtime().try_lock().ok()?;
        let receipt = Self::read(&source, index, &runtime, current, generation)?;
        Some(Self::from_receipt(source, index, receipt))
    }

    fn bind(self, current: CurrentAction, parent: &Value, tuning: ScopedAxisTuning, generation: u64) -> NativeRoute {
        let mut output_id = parent.clone();
        output_id["gyro_live_stack"] = serde_json::json!(&self.stack);
        output_id["gyro_live_epoch"] = self.epoch.into();
        let mut result = NativeRoute::new(current, output_id, generation, BTreeMap::new(), Some(tuning), None);
        result.gyro_layer_lease = Some(self);
        result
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
    let lease = Lease::observe(base, parent, &current, generation)?;
    let catalog = current.proof.gyro_layers.get_or_init(|| Catalog::new(&current.proof.document, &current.proof.sets));
    let tuning = resolve(catalog, base, parent, groups, &lease.stack)?;
    Some(lease.bind(current, parent, tuning, generation))
}

/// No saved gyro-layer rows: use the already resolved exact base tuning. An
/// observed layer name with no configured gyro row adds no destination; its
/// interval still changes the live identity, so the existing native sampler
/// and cached-wire witness retire at precisely the same observation boundary.
pub(super) fn base_route(current: CurrentAction, base: &Value, parent: &Value,
    tuning: ScopedAxisTuning, generation: u64) -> Option<NativeRoute> {
    let lease = Lease::observe(base, parent, &current, generation)?;
    Some(lease.bind(current, parent, tuning, generation))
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
    fn m30zu_positive_base_set_and_layer_share_exact_live_observation_interval() {
        use crate::ipc::protocol::{InputActionApi, InputActionObservation};
        use crate::pads::gyro::GyroActivation::ButtonHold;
        let doc = LayoutDocument::parse(DOC).unwrap();
        let (_, sets) = parse_vdf_summary(&doc.write());
        let catalog = Catalog::new(&doc, &sets);
        let now = Instant::now();
        let time = |ms| now + Duration::from_millis(ms);
        let owner = 76561197960265729;
        let proof = Arc::new(ActionProof { gyro_layers: OnceLock::new(), app: 42, account: model::account_id(owner),
            revision: 5, choice: BindingChoice::Auto, digest: layout_sha256(&doc), document: doc,
            sets, steam_root: PathBuf::from("fixture-steam"), install_dir: PathBuf::from("fixture-only") });
        let launch = Arc::new(StagedActionLaunch {
            key: ActionLaunchKey::new(owner, 1, 42, "fixture-gyro", 11).unwrap(),
            proof: Arc::downgrade(&proof), live: AtomicBool::new(true), layout_ack: AtomicBool::new(true),
            observation_floor: Mutex::new(now),
        });
        let focus = Arc::new(());
        let current = CurrentAction { launch, proof, active_epoch: 9 };
        let device = json!({"id":"fixture","backend":"SDL3","vendor":1,"product":2,
            "generation":7,"epoch":"trial","gyro_source":"sdl3:7"});
        let base = scoped_native_base(owner, 1, 42, &current.proof.choice, &current.proof.digest,
            &current.proof.install_dir, &device).unwrap();
        let parent = gyro_scope_for_preset(&base, &current.proof.document, &current.proof.sets, 0, "Play").unwrap();
        let gate = ScopedGyroGate { activation: ButtonHold, button_mask: 0x0200 };
        let mut a = row(parent.clone(), GyroBehaviorMode::AsRightStick, 135, 4);
        a.tuning.gyro_gate = Some(gate);
        let plain = vec![a.clone()];
        let mut layered = plain.clone();
        layered.push(row(catalog.scope(&parent, "Aim").unwrap(), GyroBehaviorMode::AsRightStick, 95, 6));
        for groups in [&plain[..], &layered[..]] {
            assert!(NativeAxisGroup::validate(42, groups));
            assert!(base_requires_observation(groups, &parent, gyro_route_tuning(groups, &base, Some(&parent)).unwrap()));
            assert_eq!(required(groups, &parent), groups.len() == 2);
            let make = |old: Option<&RuntimeActionReceipt>, sequence, name: Option<&str>, stack: &[&str], ms| {
                let observation = InputActionObservation { instance: 11, revision: 5, layout_sha256: current.proof.digest.clone(),
                    device: 7, sequence, api: InputActionApi::Native, set: name.map(str::to_owned),
                    layers: stack.iter().map(|s| s.to_string()).collect() };
                assert!(observation.well_formed());
                let launch = Arc::downgrade(&current.launch);
                let focus = Arc::downgrade(&focus);
                let at = time(ms);
                let layer_epoch = RuntimeActionReceipt::next_layer_epoch(old, &launch, &focus, Some(3), &observation, at);
                RuntimeActionReceipt { layer_epoch, focus, config_generation: Some(3), launch,
                    active_epoch: current.active_epoch, at, pid: 42, observation }
            };
            let stack: &[&str] = if required(groups, &parent) { &["Aim"] } else { &[] };
            // Exercise the production receipt matcher, selector and NativeRoute
            // binder with a synthetic current authenticated launch. The live
            // device/foreground preflight itself remains the real producer's job.
            let acquire = |receipt: &RuntimeActionReceipt, ms| {
                if !Lease::receipt_matches(receipt, &current, 7, now, 3, 0, time(ms)) { return None; }
                let lease = Lease::from_receipt(device.clone(), 0, receipt);
                let tuning = if required(groups, &parent) {
                    resolve(&catalog, &base, &parent, groups, &lease.stack)?
                } else {
                    gyro_route_tuning(groups, &base, Some(&parent))?
                };
                Some(lease.bind(current.clone(), &parent, tuning, 3))
            };
            let first = make(None, 1, Some("Play"), stack, 0);
            let heartbeat = make(Some(&first), 2, Some("Play"), stack, 1);
            current.launch.layout_ack.store(false, Release);
            assert!(acquire(&first, 0).is_none(), "missing layout ACK is not a set proof");
            current.launch.layout_ack.store(true, Release);
            let route = acquire(&first, 0).unwrap();
            assert_eq!(route.generation, (9, 11, 5, 3));
            assert_eq!(route.tuning.unwrap().gyro_gate, Some(gate));
            assert_eq!(route.tuning.unwrap().gyro_mode, GyroBehaviorMode::AsRightStick);
            assert_eq!(route.tuning.unwrap().gyro_stick_response.sensitivity_pct,
                Some(if groups.len() == 2 { 95 } else { 135 }));
            assert_eq!(route.gyro_scope_identity()["gyro_live_epoch"], json!(1));
            assert!(route.native_gyro_layer_witness().is_some());
            let lease = route.gyro_layer_lease.as_ref().unwrap();
            assert!(lease.matches_observation(heartbeat.layer_epoch, &heartbeat.observation.layers));
            assert_eq!(acquire(&heartbeat, 1).unwrap().gyro_scope_identity(), route.gyro_scope_identity());
            assert!(!Lease::receipt_matches(&heartbeat, &current, 8, now, 3, 0, time(1)));
            assert!(!Lease::receipt_matches(&heartbeat, &current, 7, now, 4, 0, time(1)));
            assert!(!Lease::receipt_matches(&heartbeat, &current, 7, time(2), 3, 0, time(2)));
            assert!(!Lease::receipt_matches(&heartbeat, &current, 7, now, 3, 0, time(2002)));
            let mut legacy = make(Some(&heartbeat), 3, Some("Play"), stack, 2);
            legacy.observation.api = InputActionApi::Legacy { slot: 0, connection: 9 };
            assert!(acquire(&legacy, 2).is_none());

            // Editor selection, configuration revision, device and foreground
            // are unchanged. Game's observed set B/None retires the old A.
            let b = make(Some(&heartbeat), 3, Some("Menu"), &[], 2);
            assert!(acquire(&b, 2).is_none());
            assert!(!lease.matches_observation(b.layer_epoch, &b.observation.layers));
            assert!(scoped_gyro_set_requires_route(groups, &base, Some(&parent)),
                "failed exact set may not fall back to global positive tuning");
            let direct_return = make(Some(&b), 4, Some("Play"), stack, 3);
            assert!(!lease.matches_observation(direct_return.layer_epoch, &direct_return.observation.layers));
            assert_ne!(acquire(&direct_return, 3).unwrap().gyro_scope_identity(), route.gyro_scope_identity());
            let none = make(Some(&b), 4, None, &[], 3);
            assert!(acquire(&none, 3).is_none());
            let returned = make(Some(&none), 5, Some("Play"), stack, 4);
            assert!(!lease.matches_observation(returned.layer_epoch, &returned.observation.layers),
                "A to B to A cannot resurrect the old output even with no layers");
            let new = acquire(&returned, 4).unwrap();
            assert_eq!(new.generation, route.generation);
            assert_ne!(new.gyro_scope_identity(), route.gyro_scope_identity());
            assert_eq!(new.gyro_scope_identity()["gyro_live_epoch"], json!(5));
            assert_eq!(new.tuning, route.tuning);
        }
    }

    #[test]
    fn m30zu_base_lease_does_not_replace_device_only_or_intentional_compatibility() {
        let (_, base, parent, _) = fixture();
        let device = row(base.clone(), GyroBehaviorMode::AsMouse, 150, 4);
        let compatibility = NativeAxisGroup { scope: parent.clone(), tuning: ScopedAxisTuning::default() };
        let off = NativeAxisGroup { scope: parent.clone(), tuning: ScopedAxisTuning { gyro_mode: GyroBehaviorMode::Off,
            ..Default::default() } };
        for groups in [vec![device.clone()], vec![device.clone(), compatibility], vec![device.clone(), off]] {
            let tuning = gyro_route_tuning(&groups, &base, Some(&parent)).unwrap();
            assert!(!base_requires_observation(&groups, &parent, tuning));
        }
        let mut gate = NativeAxisGroup { scope: parent.clone(), tuning: ScopedAxisTuning::default() };
        gate.tuning.gyro_gate = Some(ScopedGyroGate { activation: crate::pads::gyro::GyroActivation::ButtonHold,
            button_mask: 0x0200 });
        let groups = vec![device, gate];
        assert!(base_requires_observation(&groups, &parent, gyro_route_tuning(&groups, &base, Some(&parent)).unwrap()));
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

    #[test]
    fn m51a_shared_imported_layer_uses_its_exact_base_response_and_gate() {
        use GyroBehaviorMode::{AsMouse,AsRightStick,Inherit,Off};
        use crate::pads::gyro::GyroActivation::{ButtonHold,ButtonNotHeld};
        let (doc,base,play,catalog)=fixture();
        let (_,sets)=parse_vdf_summary(DOC);
        let menu=gyro_scope_for_preset(&base,&doc,&sets,1,"Menu").unwrap();
        let play_aim=catalog.scope(&play,"Aim").unwrap();
        let menu_aim=catalog.scope(&menu,"Aim").unwrap();
        assert_ne!(play_aim,menu_aim);
        assert_eq!(play_aim[LAYER],menu_aim[LAYER]);
        assert_eq!(play_aim[ORDINAL],menu_aim[ORDINAL]);
        let p_gate=ScopedGyroGate{activation:ButtonHold,button_mask:0x0100};
        let m_gate=ScopedGyroGate{activation:ButtonNotHeld,button_mask:0x0200};
        let default=ScopedAxisTuning::default();
        let mut groups=Vec::new();
        let records=[
            (base.clone(),ScopedAxisTuning{gyro_mode:AsMouse,..default}),
            (play.clone(),ScopedAxisTuning{gyro_mode:Inherit,gyro_gate:Some(p_gate),
                gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(191),deadzone_deg_s:Some(7)},..default}),
            (menu.clone(),row(menu.clone(),AsRightStick,83,9).tuning),
            (play_aim.clone(),ScopedAxisTuning{gyro_mode:AsMouse,
                gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(123),deadzone_deg_s:None},..default}),
            (menu_aim.clone(),ScopedAxisTuning{gyro_mode:AsRightStick,gyro_gate:Some(m_gate),
                gyro_stick_response:ScopedGyroResponse{sensitivity_pct:None,deadzone_deg_s:Some(12)},..default}),
            (catalog.scope(&play,"Zoom").unwrap(),ScopedAxisTuning{gyro_mode:Off,..default}),
        ];
        for (scope,tuning) in records {
            assert!(NativeAxisGroup::set(42,&mut groups,&scope,default,tuning));
        }
        let wire=serde_json::to_vec(&groups).unwrap();
        let loaded:Vec<NativeAxisGroup>=serde_json::from_slice(&wire).unwrap();
        let eval=|parent:&Value,stack:&[&str]| resolve(&catalog,&base,parent,&loaded,
            &stack.iter().map(|s|s.to_string()).collect::<Vec<_>>()).unwrap();
        for _ in 0..2 {
            let p=eval(&play,&[]);
            assert_eq!((p.gyro_mode,p.gyro_gate,p.gyro_mouse_response),
                (AsMouse,Some(p_gate),ScopedGyroResponse::default()));
            let aim=eval(&play,&["Aim"]);
            assert_eq!((aim.gyro_mode,aim.gyro_gate,aim.gyro_mouse_response),
                (AsMouse,Some(p_gate),ScopedGyroResponse{sensitivity_pct:Some(123),deadzone_deg_s:None}));
            assert_eq!(aim.gyro_stick_response,ScopedGyroResponse::default());
            assert_eq!(eval(&play,&["Aim","Zoom"]).gyro_mode,Off);
            let m=eval(&menu,&["Aim"]);
            assert_eq!((m.gyro_mode,m.gyro_gate,m.gyro_stick_response),
                (AsRightStick,Some(m_gate),ScopedGyroResponse{sensitivity_pct:Some(83),deadzone_deg_s:Some(12)}));
            assert_eq!(m.gyro_mouse_response,ScopedGyroResponse::default());
            assert_eq!(eval(&menu,&["Aim","Zoom"]),m,"unconfigured same-name layer is not Play's Off");
            assert_eq!(eval(&menu,&[]).gyro_stick_response.deadzone_deg_s,Some(9));
        }
        assert_eq!(serde_json::to_vec(&loaded).unwrap(),wire,"projection must not write dormant settings");
    }

    #[test]
    fn m53l_shared_layer_reparent_preserves_exact_edit_rows_and_inheritance() {
        use GyroBehaviorMode::{AsMouse, AsRightStick, Inherit};
        use crate::pads::gyro::GyroActivation::{ButtonHold, ButtonNotHeld};
        let shared = DOC.replace("\"Aim\"", "\"AuroraLayer_1\"");
        let doc = LayoutDocument::parse(&shared).unwrap();
        let (_, sets) = parse_vdf_summary(&doc.write());
        let device = json!({"id":"fixture","backend":"SDL3","vendor":1,"product":2,
            "generation":7,"epoch":"trial","gyro_source":"sdl3:7"});
        let base = scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,
            &layout_sha256(&doc),Path::new("fixture-only"),&device).unwrap();
        let play = gyro_scope_for_preset(&base,&doc,&sets,0,"Play").unwrap();
        let menu = gyro_scope_for_preset(&base,&doc,&sets,1,"Menu").unwrap();
        let layer = "AuroraLayer_1";
        let target = |parent:&Value, doc:&LayoutDocument|
            gyro_edit_layer_scopes(parent,doc).into_iter().find(|s|s[LAYER].as_str()==Some(layer));
        let play_layer = target(&play,&doc).unwrap();
        let menu_layer = target(&menu,&doc).unwrap();
        assert_ne!(play_layer,menu_layer);
        assert_eq!(play_layer[ORDINAL],menu_layer[ORDINAL]);
        assert_eq!(gyro_parent_scope(&play_layer),Some(play.clone()));
        assert_eq!(gyro_parent_scope(&menu_layer),Some(menu.clone()));
        let gate_a=ScopedGyroGate{activation:ButtonHold,button_mask:0x0100};
        let gate_b=ScopedGyroGate{activation:ButtonNotHeld,button_mask:0x0200};
        let default=ScopedAxisTuning::default();
        let mut groups=Vec::new();
        let mut p = row(play.clone(),AsMouse,145,4).tuning; p.gyro_gate=Some(gate_a);
        let mut m = row(menu.clone(),AsRightStick,87,9).tuning; m.gyro_gate=Some(gate_b);
        let mut local = row(play_layer.clone(),AsMouse,175,6).tuning;
        local.gyro_gate=Some(gate_b);
        local.gyro_stick_response=ScopedGyroResponse{sensitivity_pct:Some(119),deadzone_deg_s:Some(8)};
        for (scope,tuning) in [(&play,p),(&menu,m),(&play_layer,local),(&menu_layer,
            ScopedAxisTuning{gyro_mode:Inherit,..default})] {
            assert!(NativeAxisGroup::set(42,&mut groups,scope,default,tuning));
        }
        let catalog=Catalog::new(&doc,&sets);
        let stack=vec![layer.to_owned()];
        let eval=|parent:&Value, rows:&[NativeAxisGroup]|resolve(&catalog,&base,parent,rows,&stack).unwrap();
        assert_eq!((eval(&play,&groups).gyro_mouse_response.sensitivity_pct,eval(&play,&groups).gyro_gate),
            (Some(175),Some(gate_b)));
        let menu_before=eval(&menu,&groups);
        assert_eq!((menu_before.gyro_mode,menu_before.gyro_stick_response.sensitivity_pct,menu_before.gyro_gate),
            (AsRightStick,Some(87),Some(gate_b)));
        let edited=ScopedAxisTuning{gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(176),
            ..local.gyro_mouse_response},..local};
        assert!(NativeAxisGroup::set(42,&mut groups,&play_layer,local,edited));
        let inherit=ScopedAxisTuning{gyro_mode:Inherit,..edited};
        assert!(NativeAxisGroup::set(42,&mut groups,&play_layer,edited,inherit));
        let inherit_gate=ScopedAxisTuning{gyro_gate:None,..inherit};
        assert!(NativeAxisGroup::set(42,&mut groups,&play_layer,inherit,inherit_gate));
        assert_eq!(eval(&play,&groups),p,"restored mode and gate inherit the exact base");
        assert_eq!(eval(&menu,&groups),menu_before);
        assert_eq!(NativeAxisGroup::desired(42,&groups,&play_layer),Some(inherit_gate));
        assert_eq!(inherit_gate.gyro_mouse_response.sensitivity_pct,Some(176));
        assert_eq!(inherit_gate.gyro_stick_response,local.gyro_stick_response);
        assert!(!NativeAxisGroup::set(42,&mut groups,&play_layer,local,edited),
            "stale edit must not overwrite the restored row");
        let saved=serde_json::to_vec(&groups).unwrap();
        // Reparent the same imported key/ordinal as a validated private layer
        // owned by Menu. Both the old and new documents are real parser input.
        let remounted=shared.replace("\"AuroraLayer_1\" {\"title\" \"Mode\"}",
            "\"AuroraLayer_1\" {\"title\" \"Mode\" \"aurora_parent_set_key\" \"Menu\" \"aurora_layer_author_version\" \"1\"}")
            .replace("\"action_layers\"", "\"aurora_layer_serial\" \"1\" \"action_layers\"");
        let next_doc=LayoutDocument::parse(&remounted).unwrap();
        assert_eq!(next_doc.editable_action_layers().unwrap(),
            vec![(layer.into(),"Mode".into(),"Menu".into())]);
        let (_, next_sets)=parse_vdf_summary(&next_doc.write());
        let mut next_base=base.clone();
        next_base["layout_sha256"]=layout_sha256(&next_doc).into();
        assert_ne!(next_base["layout_sha256"],base["layout_sha256"]);
        let next_play=gyro_scope_for_preset(&next_base,&next_doc,&next_sets,0,"Play").unwrap();
        let next_menu=gyro_scope_for_preset(&next_base,&next_doc,&next_sets,1,"Menu").unwrap();
        assert!(target(&next_play,&next_doc).is_none());
        let fresh=target(&next_menu,&next_doc).unwrap();
        assert_eq!(fresh[ORDINAL],menu_layer[ORDINAL]);
        assert_eq!(fresh[LAYER],menu_layer[LAYER]);
        assert_ne!(fresh,menu_layer);
        assert_ne!(fresh,play_layer);
        assert!(!gyro_edit_layer_scopes(&next_menu,&next_doc).contains(&menu_layer));
        assert_eq!(gyro_parent_scope(&fresh),Some(next_menu.clone()));
        let next_catalog=Catalog::new(&next_doc,&next_sets);
        assert!(resolve(&next_catalog,&next_base,&next_play,&groups,&stack).is_none());
        assert_eq!(resolve(&next_catalog,&next_base,&next_menu,&groups,&stack).unwrap(),default);
        assert_eq!(NativeAxisGroup::desired(42,&groups,&fresh),Some(default));
        assert_eq!(serde_json::to_vec(&groups).unwrap(),saved,"opening/reparenting is read-only");
        assert!(NativeAxisGroup::set(42,&mut groups,&next_menu,default,m));
        assert_eq!(resolve(&next_catalog,&next_base,&next_menu,&groups,&stack).unwrap(),m);
        // Old saved values remain intact, not migrated or deleted.
        let original:Vec<NativeAxisGroup>=serde_json::from_slice(&saved).unwrap();
        assert_eq!(&groups[..original.len()],&original);
    }

    #[test]
    fn m57f_parent_off_keeps_sparse_child_delta_separate_across_action_sets() {
        use GyroBehaviorMode::{AsMouse, Inherit, Off};
        let (doc, base, play, catalog) = fixture();
        let (_, sets) = parse_vdf_summary(&doc.write());
        let menu = gyro_scope_for_preset(&base, &doc, &sets, 1, "Menu").unwrap();
        let aim = catalog.scope(&play, "Aim").unwrap();
        let menu_aim = catalog.scope(&menu, "Aim").unwrap();
        let default = ScopedAxisTuning::default();
        let device = ScopedAxisTuning { gyro_mode: AsMouse, ..default };
        let off = ScopedAxisTuning {
            gyro_mode: Off,
            gyro_mouse_response: ScopedGyroResponse {
                sensitivity_pct: Some(175), deadzone_deg_s: Some(8),
            },
            ..default
        };
        let child = ScopedAxisTuning {
            gyro_mode: AsMouse,
            gyro_mouse_response: ScopedGyroResponse {
                sensitivity_pct: None, deadzone_deg_s: Some(0),
            },
            ..default
        };
        let mut saved = vec![];
        for (scope, tuning) in [(&base, device), (&play, off), (&aim, child)] {
            assert!(NativeAxisGroup::set(42, &mut saved, scope, default, tuning));
        }
        let bytes = serde_json::to_vec(&saved).unwrap();
        let mut saved: Vec<NativeAxisGroup> = serde_json::from_slice(&bytes).unwrap();
        let stack = ["Aim".to_owned()];
        let project = |scope: &Value, rows: &[NativeAxisGroup], layers: &[String]| {
            resolve(&catalog, &base, scope, rows, layers).unwrap()
        };

        assert_eq!(NativeAxisGroup::desired(42, &saved, &menu), Some(default));
        assert_eq!(NativeAxisGroup::desired(42, &saved, &play), Some(off));
        let active = project(&play, &saved, &stack);
        assert_eq!(active.gyro_mode, AsMouse);
        assert_eq!(active.gyro_mouse_response, child.gyro_mouse_response,
            "a zero stays explicit; missing gain cannot borrow a dormant Off response");
        assert_eq!(project(&menu, &saved, &stack), device,
            "same layer name and ordinal in Menu have no authority to read Play's row");
        assert_eq!(project(&play, &saved, &[]).gyro_mode, Off);
        assert_eq!(NativeAxisGroup::desired(42, &saved, &menu_aim), Some(default));
        assert_eq!(serde_json::to_vec(&saved).unwrap(), bytes);

        let inherited = ScopedAxisTuning { gyro_mode: Inherit, ..child };
        assert!(NativeAxisGroup::set(42, &mut saved, &aim, child, inherited));
        let inactive = project(&play, &saved, &stack);
        assert_eq!(inactive.gyro_mode, Off);
        assert_eq!(inactive.gyro_mouse_response, ScopedGyroResponse::default());
        assert_eq!(NativeAxisGroup::desired(42, &saved, &aim), Some(inherited));
        assert!(!NativeAxisGroup::set(42, &mut saved, &aim, child, default));
        assert_eq!(project(&menu, &saved, &stack), device);
        assert!(NativeAxisGroup::set(42, &mut saved, &aim, inherited, child));
        assert_eq!(project(&play, &saved, &stack), active);
        assert_eq!(serde_json::to_vec(&saved).unwrap(), bytes);
    }

    #[test]
    fn m57f_template_reusing_layer_name_and_ordinal_cannot_import_saved_deltas() {
        use GyroBehaviorMode::{AsMouse, Off};
        let doc = LayoutDocument::parse(DOC).unwrap();
        let (_, sets) = parse_vdf_summary(&doc.write());
        let device = json!({"id":"fixture","backend":"SDL3","vendor":1,"product":2,
            "generation":7,"epoch":"trial","gyro_source":"sdl3:7"});
        let base_for = |doc: &LayoutDocument| scoped_native_base(
            76561197960265729, 1, 42, &BindingChoice::Auto,
            &layout_sha256(doc), Path::new("fixture-only"), &device,
        ).unwrap();
        let base = base_for(&doc);
        let play = gyro_scope_for_preset(&base, &doc, &sets, 0, "Play").unwrap();
        let old_aim = gyro_edit_layer_scopes(&play, &doc).remove(0);
        let default = ScopedAxisTuning::default();
        let off = ScopedAxisTuning { gyro_mode: Off, ..default };
        let child = row(old_aim.clone(), AsMouse, 147, 8).tuning;
        let mut saved = vec![];
        assert!(NativeAxisGroup::set(42, &mut saved, &play, default, off));
        assert!(NativeAxisGroup::set(42, &mut saved, &old_aim, default, child));
        let old_bytes = serde_json::to_vec(&saved).unwrap();
        let mut saved: Vec<NativeAxisGroup> = serde_json::from_slice(&old_bytes).unwrap();

        // This synthetic imported template keeps the shared Aim key/index, but
        // swaps the two base-set ordinals. Neither identity alone is authority.
        let template = DOC.replace("\"id\" \"0\" \"name\" \"Play\"", "\"id\" \"0\" \"name\" \"Menu\"")
            .replace("\"id\" \"1\" \"name\" \"Menu\"", "\"id\" \"1\" \"name\" \"Play\"");
        let new_doc = LayoutDocument::parse(&template).unwrap();
        let (_, new_sets) = parse_vdf_summary(&new_doc.write());
        let new_base = base_for(&new_doc);
        let new_menu = gyro_scope_for_preset(&new_base, &new_doc, &new_sets, 0, "Menu").unwrap();
        let new_play = gyro_scope_for_preset(&new_base, &new_doc, &new_sets, 1, "Play").unwrap();
        let new_aim = gyro_edit_layer_scopes(&new_menu, &new_doc).remove(0);
        assert_eq!(new_aim[LAYER], old_aim[LAYER]);
        assert_eq!(new_aim[ORDINAL], old_aim[ORDINAL]);
        assert_ne!(new_base, base);
        let stack = ["Aim".to_owned()];
        let new_catalog = Catalog::new(&new_doc, &new_sets);
        assert_eq!(resolve(&new_catalog, &new_base, &new_menu, &saved, &stack), Some(default));
        assert_eq!(resolve(&new_catalog, &new_base, &new_play, &saved, &stack), Some(default));
        assert_eq!(NativeAxisGroup::desired(42, &saved, &new_aim), Some(default));
        assert!(!NativeAxisGroup::set(42, &mut saved, &new_aim, child, off));
        assert_eq!(serde_json::to_vec(&saved).unwrap(), old_bytes, "import and stale edits cannot rewrite old scope");
        assert!(NativeAxisGroup::set(42, &mut saved, &new_aim, default, off));
        assert_eq!(resolve(&new_catalog, &new_base, &new_menu, &saved, &stack), Some(off));
        assert_eq!(resolve(&new_catalog, &new_base, &new_play, &saved, &stack), Some(default));
        let old_catalog = Catalog::new(&doc, &sets);
        assert_eq!(resolve(&old_catalog, &base, &play, &saved, &stack), Some(child));
        assert_eq!(resolve(&old_catalog, &base, &play, &saved, &[]), Some(off));
    }

}
