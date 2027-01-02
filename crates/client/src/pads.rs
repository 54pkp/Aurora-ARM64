//! Cross-platform controller management, detection, live input testing,
//! calibration, and Steam Input override resolution.
//!
//! - **Windows**: reads non-Xbox controllers (PlayStation, Switch, Steam
//!   Controller, generic DirectInput pads) via dynamically loaded `SDL3.dll`
//!   while a game with our `steamclient` runs (publishing enabled families
//!   to shared memory `Local\sir-pads-*` with deadzones/calibration applied),
//!   and enumerates/tests all controllers (including Xbox via SDL3 or XInput)
//!   when Settings → Controller is open.
//! - **Linux**: enumerates/tests controllers via dynamically loaded
//!   `libSDL3.so.0` when installed, falling back cleanly to kernel
//!   `/sys/class/input` + `/dev/input/event*` / `/dev/input/js*` when SDL3
//!   is unavailable.

#[path = "../../steamclient/src/pads_shm.rs"]
mod shm;

pub use crate::input_config::active_game_app_id;
pub use crate::input_config::{GameControllerRuntimeConfig, RearProgramGroup, paddle_binding_readback};
pub use crate::input_config::{NativeBindingGroup,NativeMenuPage,NativeMenuBinding,NativeSource,NativeTarget,native_binding_written,NativeAxisGroup,ScopedAxisTuning,NativeDpadMode,GyroBehaviorMode as ScopedGyroMode,ScopedGyroGate,ScopedGyroResponse,gyro_edit_layer_scopes,gyro_parent_scope,selected_gyro_scope,selected_gyro_scope_for_review,gyro_scope_needs_exact_set,gyro_source_review_pending,gyro_device_scope};
pub use crate::input_config::{NativeActivator, NativeCommand, NativeCommandBank, NativeCommandEdit,
    NativeCommandProgram, MAX_NATIVE_COMMANDS, MAX_NATIVE_SUBCOMMANDS};
mod native_commands;
mod trigger_stages;
mod stick_ring;
mod axis_controls;
pub use crate::input_config::{NativeStickMode, NativeStickOptions, NativeStickSide, NativeTouchMode, NativeTriggerOptions, NativeTriggerOutput};
/// Exact single connection, supplied by the native SDL producer. A slot/name
/// alone is not an address; a new hot-plug generation must be selected again.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct NativeEndpoint { id:String,generation:u32,vendor:u16,product:u16,epoch:String,gyro_source:Option<String> }
impl NativeEndpoint {
    pub fn id(&self)->&str{&self.id}
    pub fn generation(&self)->u32{self.generation}
    fn identity(&self)->serde_json::Value{
        let mut value=serde_json::json!({"id":&self.id,"backend":"SDL3","vendor":self.vendor,"product":self.product,"generation":self.generation,"epoch":&self.epoch});
        if let Some(source)=self.gyro_source.as_ref(){value["gyro_source"]=serde_json::json!(source);}
        value
    }
}
// A physical connection without a current IMU source is useful only to
// retain a previously selected programme's denial. It is never a gyro
// producer identity and must not be passed to scoped_gyro_route.
fn gyro_denial_endpoint(source:Option<&NativeEndpoint>,physical:Option<&NativeEndpoint>)
    ->Option<serde_json::Value>{
    source.or(physical).map(NativeEndpoint::identity)
}

#[cfg(test)]
pub(crate) fn cursor_fixture_endpoint(generation:u32)->NativeEndpoint {
    NativeEndpoint{id:format!("fixture-{generation}"),generation,vendor:1,product:2,epoch:"fixture".into(),gyro_source:None}
}
type NativeEndpointSnapshot=(ActionDeviceInstant,Vec<NativeEndpoint>);
static NATIVE_ENDPOINTS:OnceLock<Mutex<NativeEndpointSnapshot>>=OnceLock::new();
/// Producer evidence, not a VID/PID-only inference. Indices 0/1 denote a
/// proved side-addressed pair; index 2 denotes one independently named surface.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct NativeTouchCapabilities { pub paired:bool, pub single:bool, pub contact:[bool;3], pub click:[bool;3] }
impl NativeTouchCapabilities {
    pub fn supports(self,source:NativeSource)->bool {
        let n=source as usize;
        if n<8{return true;}
        let side=(n-8)/6;
        if side>=3{return false;}
        if side==2 && !self.single || side<2 && !self.paired{return false;}
        if (n-8)%6==0{self.click[side]}else{self.contact[side]}
    }
    pub fn supports_mode(self,side:usize)->bool {
        self.contact.get(side).copied().unwrap_or(false)
            && if side==2{self.single}else{self.paired}
    }
}
/// Passive topology readback, distinct from the per-source action gates.
/// ConfirmedAbsent requires an independent complete zero-surface witness.
/// An empty SDL sample alone is not such a witness (zero may be an error).
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum NativeTouchSurfaceEvidence {
    #[default]
    Unverified,
    ConfirmedAbsent,
    Present,
}
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct NativeTouchReadout {
    capabilities:NativeTouchCapabilities,
    surface:NativeTouchSurfaceEvidence,
}
impl NativeTouchReadout {
    fn from_capabilities(capabilities:NativeTouchCapabilities)->Self {
        // Preserve the existing proved side admission, including incomplete
        // individual contact/button queries. Never infer confirmed absence
        // from a zero/default/failed or non-side-addressable SDL sample.
        let surface=if capabilities.single ^ capabilities.paired {
            NativeTouchSurfaceEvidence::Present
        }else{NativeTouchSurfaceEvidence::Unverified};
        Self{capabilities,surface}
    }
    pub fn capabilities(self)->NativeTouchCapabilities{self.capabilities}
    pub fn surface(self)->NativeTouchSurfaceEvidence{self.surface}
}
type NativeTouchSnapshot=(ActionDeviceInstant,Vec<(NativeEndpoint,NativeTouchReadout)>);
static NATIVE_TOUCH_ENDPOINTS:OnceLock<Mutex<NativeTouchSnapshot>>=OnceLock::new();
fn publish_native_touch_endpoints(now:ActionDeviceInstant,devices:Vec<(NativeEndpoint,NativeTouchCapabilities)>){
    let readouts=devices.into_iter().map(|(endpoint,caps)|(endpoint,NativeTouchReadout::from_capabilities(caps))).collect();
    *NATIVE_TOUCH_ENDPOINTS.get_or_init(||Mutex::new((now,vec![]))).lock().unwrap_or_else(|e|e.into_inner())=(now,readouts);
}
fn current_native_touch_readout(endpoint:&NativeEndpoint,now:ActionDeviceInstant,
    roster:&NativeEndpointSnapshot,proof:&NativeTouchSnapshot)->Option<NativeTouchReadout>{
    if now.checked_duration_since(roster.0)?>ActionDeviceDuration::from_millis(250)
        || unique_native_endpoint(&roster.1,endpoint.id(),Some(endpoint.generation()))!=Some(endpoint)
        || proof.0!=roster.0 || now.checked_duration_since(proof.0)?>ActionDeviceDuration::from_millis(250){return None;}
    let mut matches=proof.1.iter().filter(|(e,_)|e.id()==endpoint.id() || e.generation()==endpoint.generation());
    let (one,readout)=matches.next()?;
    (one==endpoint && matches.next().is_none()).then_some(*readout)
}
pub fn native_touch_readout(endpoint:&NativeEndpoint)->Option<NativeTouchReadout>{
    let roster=NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
    let proof=NATIVE_TOUCH_ENDPOINTS.get()?.try_lock().ok()?;
    current_native_touch_readout(endpoint,ActionDeviceInstant::now(),&roster,&proof)
}
pub fn native_touch_capabilities(endpoint:&NativeEndpoint)->Option<NativeTouchCapabilities>{
    // The existing source/contact/click writer/configuration gate still sees
    // exactly the original capabilities, never a display-only zero reason.
    native_touch_readout(endpoint).map(NativeTouchReadout::capabilities)
}
// A zero SDL axis sample is not capability evidence. Publish each actual
// side from the same physical connection roster; do not infer from model/name.
/// Two floats encoded losslessly to make an immutable Eq review witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTriggerRange { floor:u32, ceiling:u32 }
impl NativeTriggerRange {
    pub fn from_readback(floor:f32, full:f32)->Option<Self>{
        if !floor.is_finite() || !full.is_finite(){return None;}
        let floor=floor.clamp(0.0,0.5);
        Some(Self{floor:floor.to_bits(),ceiling:full.max(floor+0.05).to_bits()})
    }
    pub fn effective(self,options:NativeTriggerOptions)->Option<(f32,f32)>{
        if !options.valid(){return None;}
        let floor=f32::from_bits(self.floor);
        let start=options.start_pct.map_or(floor,|p|f32::from(p)/100.0).max(floor);
        let end=options.end_pct.map_or(f32::from_bits(self.ceiling),|p|f32::from(p)/100.0);
        (start<end).then_some((start,end))
    }
    pub fn valid_start(self,pct:u8)->bool{f32::from(pct)/100.0>=f32::from_bits(self.floor)}
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTriggerProof { pub caps:[bool;2], pub ranges:[Option<NativeTriggerRange>;2] }
type NativeTriggerSnapshot=(ActionDeviceInstant,Vec<(NativeEndpoint,NativeTriggerProof)>);
static NATIVE_TRIGGER_ENDPOINTS:OnceLock<Mutex<NativeTriggerSnapshot>>=OnceLock::new();
fn publish_native_trigger_endpoints(now:ActionDeviceInstant,devices:Vec<(NativeEndpoint,NativeTriggerProof)>){
    *NATIVE_TRIGGER_ENDPOINTS.get_or_init(||Mutex::new((now,vec![]))).lock().unwrap_or_else(|e|e.into_inner())=(now,devices);
}
pub fn native_trigger_proof(endpoint:&NativeEndpoint)->Option<NativeTriggerProof>{
    let roster=NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
    if roster.0.elapsed()>ActionDeviceDuration::from_millis(250)
        || unique_native_endpoint(&roster.1,endpoint.id(),Some(endpoint.generation()))!=Some(endpoint){return None;}
    let proof=NATIVE_TRIGGER_ENDPOINTS.get()?.try_lock().ok()?;
    if proof.0!=roster.0 || proof.0.elapsed()>ActionDeviceDuration::from_millis(250){return None;}
    let mut matches=proof.1.iter().filter(|(e,_)|e.id()==endpoint.id() || e.generation()==endpoint.generation());
    let (one,caps)=matches.next()?;
    (one==endpoint && matches.next().is_none()).then_some(*caps)
}
pub fn native_trigger_capabilities(endpoint:&NativeEndpoint)->Option<[bool;2]>{
    native_trigger_proof(endpoint).map(|p|p.caps)
}
// Capability facts are parallel to the existing exact IMU roster, not
// additional identity fields. A capability change cannot invalidate W29's
// scoped gyro identity or make an InputPlumber companion a binding target.
type NativeGyroSnapshot=(ActionDeviceInstant,Vec<NativeEndpoint>,Vec<GyroActivationCapabilities>,Vec<GyroOutputCapability>);
static NATIVE_GYRO_ENDPOINTS:OnceLock<Mutex<NativeGyroSnapshot>>=OnceLock::new();
type GyroActionWindows = (ActionDeviceInstant, Vec<(NativeEndpoint, ActionDeviceInstant)>);
static GYRO_ACTION_WINDOWS: OnceLock<Mutex<GyroActionWindows>> = OnceLock::new();

// This registry is denial-only until a client asks for a layered route.
// It does not publish a pad or a game input receipt. Keep the first instant of
// continuous presence of the exact IMU, not the timestamp of each repaint.
fn gyro_action_windows(old: &GyroActionWindows, endpoints: &[NativeEndpoint], now: ActionDeviceInstant)
    -> GyroActionWindows {
    let continuous = now.checked_duration_since(old.0)
        .is_some_and(|age| age <= ActionDeviceDuration::from_millis(250));
    let next = endpoints.iter().filter(|e|e.gyro_source.is_some() &&
        unique_native_endpoint(endpoints,&e.id,Some(e.generation))==Some(*e))
        .map(|e|{
            let since = if continuous { old.1.iter().find(|(p,_)|p==e).map(|(_,at)|*at).unwrap_or(now) }
                else { now };
            (e.clone(),since)
        }).collect();
    (now,next)
}


#[cfg(test)]
#[test]
fn w52_gyro_layer_source_window_restarts_on_replug_gap_swap_or_ambiguity(){
    let t=ActionDeviceInstant::now();
    let ms=ActionDeviceDuration::from_millis;
    let a=NativeEndpoint{id:"sdl-fixture".into(),generation:7,vendor:1,product:2,epoch:"trial".into(),gyro_source:Some("sdl3:7".into())};
    let b=NativeEndpoint{gyro_source:Some("odin:1".into()),..a.clone()};
    let first=gyro_action_windows(&(t,vec![]),std::slice::from_ref(&a),t);
    let next=gyro_action_windows(&first,std::slice::from_ref(&a),t+ms(8));
    assert_eq!(next.1[0].1,t);
    let swap=gyro_action_windows(&next,std::slice::from_ref(&b),t+ms(12));
    assert_eq!(swap.1[0].1,t+ms(12));
    let stale=gyro_action_windows(&swap,std::slice::from_ref(&b),t+ms(300));
    assert_eq!(stale.1[0].1,t+ms(300));
    let dup=gyro_action_windows(&stale,&[b.clone(),b.clone()],t+ms(305));
    assert!(dup.1.is_empty());
    let after=gyro_action_windows(&dup,std::slice::from_ref(&b),t+ms(309));
    assert_eq!(after.1[0].1,t+ms(309));
}

pub(crate) fn gyro_action_generation(exact:&serde_json::Value)->Option<(u32,ActionDeviceInstant)>{
    let now=ActionDeviceInstant::now();
    let state=GYRO_ACTION_WINDOWS.get_or_init(||Mutex::new((now,vec![]))).try_lock().ok()?;
    if now.checked_duration_since(state.0)? > ActionDeviceDuration::from_millis(250){return None;}
    let (e, since)=state.1.iter().find(|(e,_)|Some(e.id.as_str())==exact["id"].as_str())?;
    if e.identity()!=*exact || e.gyro_source.is_none(){return None;}
    let roster=ACTION_INPUT_DEVICES.get()?.try_lock().ok()?;
    let (device,route_since)=roster.continuous_route(&e.id,now)?;
    (device==e.generation).then_some((device,route_since.max(*since)))
}


mod gyro_overview;
mod odin_gyro;
pub use odin_gyro::game::{odin_gyro_game_enable, odin_gyro_game_enabled,
    odin_gyro_game_disable, odin_gyro_game_available, odin_gyro_game_endpoint, authorize_odin_gyro_game,
    odin_gyro_game_calibration, odin_gyro_game_output_capability,
    OwnedAnalogConsumer, OwnedAnalogPhysicalFrame, OwnedAnalogReport, OwnedAnalogTicket};
pub use odin_gyro::{OdinGyroCalibration, OdinGyroCalibrationAction, odin_gyro_calibration,
    OdinGyroSample, OdinGyroStatus, odin_gyro_end_test, odin_gyro_generation,
    odin_gyro_sample, odin_gyro_status};
pub use gyro_overview::{gyro_overview, GyroOverview};

#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum GyroActivationCapability {
    #[default]
    Unknown,
    Missing,
    Supported,
}

#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct GyroActivationCapabilities {
    pub trackpad_touch:GyroActivationCapability,
    pub back_paddle:GyroActivationCapability,
}

impl GyroActivationCapabilities {
    pub fn for_mode(self,mode:gyro::GyroActivation)->GyroActivationCapability {
        match mode {
            gyro::GyroActivation::StickTouch=>self.trackpad_touch,
            gyro::GyroActivation::BackPaddle=>self.back_paddle,
            _=>GyroActivationCapability::Supported,
        }
    }
}

/// Capability of a producer's actual route, not a kernel write or game ACK.
/// The verified companion's native pad belongs to InputPlumber, not Aurora.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum GyroOutputCapability {
    #[default] Unavailable,
    RelativeOnly,
    NativePad,
}
impl GyroOutputCapability {
    pub fn allows(self,mode:ScopedGyroMode)->bool{
        match mode{
            ScopedGyroMode::Inherit|ScopedGyroMode::Off=>true,
            ScopedGyroMode::AsMouse=>matches!(self,Self::RelativeOnly|Self::NativePad),
            ScopedGyroMode::AsRightStick=>self==Self::NativePad,
        }
    }
}
fn gyro_output_capability(native_route:bool,relative_companion:bool)->GyroOutputCapability{
    if native_route {GyroOutputCapability::NativePad}
    else if relative_companion {GyroOutputCapability::RelativeOnly}
    else{GyroOutputCapability::Unavailable}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct GyroEditorCapabilities {
    pub output:GyroOutputCapability,
    pub activation:GyroActivationCapabilities,
}
fn gyro_editor_capabilities_in(snapshot:&NativeGyroSnapshot,endpoint:&NativeEndpoint)->Option<GyroEditorCapabilities>{
    if snapshot.0.elapsed()>ActionDeviceDuration::from_millis(250)
        || endpoint.gyro_source.is_none()
        || unique_native_endpoint(&snapshot.1,&endpoint.id,Some(endpoint.generation))!=Some(endpoint){return None;}
    let index=snapshot.1.iter().position(|e|e==endpoint)?;
    Some(GyroEditorCapabilities{output:*snapshot.3.get(index)?,activation:*snapshot.2.get(index)?})
}
pub fn gyro_editor_capabilities(endpoint:&NativeEndpoint)->Option<GyroEditorCapabilities>{
    let snapshot=NATIVE_GYRO_ENDPOINTS.get()?.try_lock().ok()?;
    gyro_editor_capabilities_in(&snapshot,endpoint)
}

/// A capability receipt from the same current physical SDL connection and
/// motion source. Revalidate it at dispatch; a menu cannot inherit a new
/// connection's capabilities, even when its model/path/name match.
#[derive(Clone,Debug)]
pub struct GyroActivationReceipt {
    endpoint:NativeEndpoint,
    capabilities:GyroActivationCapabilities,
}
impl GyroActivationReceipt {
    pub fn capabilities(&self)->GyroActivationCapabilities{self.capabilities}
    pub fn allows_now(&self,mode:gyro::GyroActivation)->bool {
        let Some(guard)=NATIVE_GYRO_ENDPOINTS.get().and_then(|s|s.try_lock().ok()) else{return false;};
        gyro_activation_receipt_current(&guard,&self.endpoint,mode)
    }
}

fn gyro_activation_receipt_current(snapshot:&NativeGyroSnapshot,endpoint:&NativeEndpoint,mode:gyro::GyroActivation)->bool {
    if snapshot.0.elapsed()>ActionDeviceDuration::from_millis(250)
        || unique_native_endpoint(&snapshot.1,&endpoint.id,Some(endpoint.generation))!=Some(endpoint) {return false;}
    snapshot.1.iter().position(|e|e==endpoint).and_then(|i|snapshot.2.get(i))
        .is_some_and(|caps|caps.for_mode(mode)==GyroActivationCapability::Supported)
}

fn physical_gyro_activation_capabilities(
    connected:bool, touchpads:Option<i32>, contact_query:Option<bool>,
    sdl_paddles:Option<bool>, deck_paddles_authorized:bool, confirmed_aux_paddles:bool,
)->GyroActivationCapabilities{
    use GyroActivationCapability::*;
    if !connected {return Default::default();}
    let trackpad_touch=match touchpads {
        Some(0)=>Missing,
        Some(n) if n>0 && contact_query==Some(true)=>Supported,
        _=>Unknown,
    };
    let back_paddle=if !deck_paddles_authorized {Unknown}
        else if confirmed_aux_paddles || sdl_paddles==Some(true){Supported}
        else if sdl_paddles==Some(false){Missing}
        else{Unknown};
    GyroActivationCapabilities{trackpad_touch,back_paddle}
}
/// Do not revive a stored connection ticket if the SDL reader's process is
/// restarted and the native numeric IDs happen to be reused.
fn native_endpoint_epoch()->Option<&'static str>{
    static EPOCH:OnceLock<Option<String>>=OnceLock::new();
    EPOCH.get_or_init(||std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
        .map(|t|format!("{}-{}",std::process::id(),t.as_nanos()))).as_deref()
}
fn unique_native_endpoint<'a>(devices:&'a [NativeEndpoint],id:&str,generation:Option<u32>)->Option<&'a NativeEndpoint>{
    let mut matches=devices.iter().filter(|e|e.id==id);
    let one=matches.next()?;
    if one.id.is_empty() || one.generation==0 || one.epoch.is_empty() || matches.next().is_some()
        || generation.is_some_and(|g|g!=one.generation)
        || devices.iter().filter(|e|e.generation==one.generation).count()!=1 {return None;}
    Some(one)
}
fn publish_native_endpoints(devices:Vec<NativeEndpoint>)->ActionDeviceInstant{
    let now=ActionDeviceInstant::now();
    *NATIVE_ENDPOINTS.get_or_init(||Mutex::new((now,vec![]))).lock().unwrap_or_else(|e|e.into_inner())=(now,devices);
    now
}
/// Read only the latest producer roster, not a model-key or synthetic probe.
pub fn native_edit_endpoint(pad:&DetectedController)->Option<NativeEndpoint>{
    if pad.backend!="SDL3"{return None;}
    let guard=NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
    if guard.0.elapsed()>ActionDeviceDuration::from_millis(250){return None;}
    let one=unique_native_endpoint(&guard.1,&pad.id,None)?;
    (one.vendor==pad.vendor_id && one.product==pad.product_id).then(||one.clone())
}
/// Match a scoped saved endpoint against both current producer rosters.
pub(crate) fn native_action_generation(device: &serde_json::Value) -> Option<(u32, ActionDeviceInstant)> {
    let id = device.get("id")?.as_str()?;
    let roster = ACTION_INPUT_DEVICES.get()?.try_lock().ok()?;
    let (generation, since) = roster.continuous_route(id, ActionDeviceInstant::now())?;
    let snapshot = NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
    if snapshot.0.elapsed() > ActionDeviceDuration::from_millis(250) { return None; }
    let endpoint = unique_native_endpoint(&snapshot.1, id, Some(generation))?;
    (endpoint.identity() == *device).then_some((generation, since))
}

/// Cursor auto-selection has no multi-seat chooser. Accept only the sole
/// fresh native SDL generation AND its independently published shared route.
/// A detached, anonymous, additional or reused endpoint is not a fallback.
pub(crate) fn cursor_route_endpoint(device:u32, slot:u8, connection:u32)->Option<NativeEndpoint>{
    if device==0 || slot>=4 || !action_input_legacy_route_is_current(device,slot,connection){return None;}
    let endpoint={
        let snapshot=NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
        if snapshot.0.elapsed()>ActionDeviceDuration::from_millis(250){return None;}
        let [one]=snapshot.1.as_slice() else{return None;};
        unique_native_endpoint(&snapshot.1,&one.id,Some(device))?.clone()
    };
    let (generation,_)=native_action_generation(&endpoint.identity())?;
    (generation==device && action_input_legacy_route_is_current(device,slot,connection)).then_some(endpoint)
}
/// Build a persisted route identity only against the same fresh exact endpoint.
/// The editor additionally verifies current authenticated owner/copy/document.
pub fn scoped_native_editor_scope(owner:u64,login:u64,app:AppId,choice:&crate::BindingChoice,
    digest:&str,install:&std::path::Path,device:&NativeEndpoint)->Option<serde_json::Value>{
    let guard=NATIVE_ENDPOINTS.get()?.try_lock().ok()?;
    if guard.0.elapsed()>ActionDeviceDuration::from_millis(250)
        || unique_native_endpoint(&guard.1,&device.id,Some(device.generation))!=Some(device){return None;}
    crate::input_config::scoped_native_base(owner,login,app,choice,digest,install,&device.identity())
}
/// A separate producer roster authorizes IMU editing only. In particular an
/// InputPlumber-owned native companion cannot become an Aurora vpad/binding target.
fn publish_native_gyro_endpoints(devices:Vec<(NativeEndpoint,GyroActivationCapabilities,GyroOutputCapability)>){
    let now=ActionDeviceInstant::now();
    let mut endpoints=Vec::with_capacity(devices.len());
    let mut caps=Vec::with_capacity(devices.len());
    let mut outputs=Vec::with_capacity(devices.len());
    for (endpoint,cap,output) in devices {endpoints.push(endpoint);caps.push(cap);outputs.push(output);}
    if let Some(windows)=GYRO_ACTION_WINDOWS.get() {
        let mut g=windows.lock().unwrap_or_else(|e|e.into_inner());
        *g=gyro_action_windows(&g,&endpoints,now);
    }
    *NATIVE_GYRO_ENDPOINTS.get_or_init(||Mutex::new((now,vec![],vec![],vec![]))).lock().unwrap_or_else(|e|e.into_inner())=(now,endpoints,caps,outputs);
}
pub fn native_gyro_activation_receipt(pad:&DetectedController)->Option<GyroActivationReceipt>{
    if pad.backend!="SDL3" || !pad.has_gyro{return None;}
    let guard=NATIVE_GYRO_ENDPOINTS.get()?.try_lock().ok()?;
    if guard.0.elapsed()>ActionDeviceDuration::from_millis(250){return None;}
    let one=unique_native_endpoint(&guard.1,&pad.id,None)?;
    if one.gyro_source.is_none() || one.vendor!=pad.vendor_id || one.product!=pad.product_id{return None;}
    let index=guard.1.iter().position(|e|e==one)?;
    Some(GyroActivationReceipt{endpoint:one.clone(),capabilities:*guard.2.get(index)?})
}
pub fn native_gyro_edit_endpoint(pad:&DetectedController)->Option<NativeEndpoint>{
    if pad.backend!="SDL3" || !pad.has_gyro{return None;}
    let guard=NATIVE_GYRO_ENDPOINTS.get()?.try_lock().ok()?;
    if guard.0.elapsed()>ActionDeviceDuration::from_millis(250){return None;}
    let one=unique_native_endpoint(&guard.1,&pad.id,None)?;
    (one.gyro_source.is_some() && one.vendor==pad.vendor_id && one.product==pad.product_id).then(||one.clone())
}
pub fn scoped_gyro_editor_scope(owner:u64,login:u64,app:AppId,choice:&crate::BindingChoice,
    digest:&str,install:&std::path::Path,device:&NativeEndpoint)->Option<serde_json::Value>{
    let guard=NATIVE_GYRO_ENDPOINTS.get()?.try_lock().ok()?;
    if device.gyro_source.is_none() || guard.0.elapsed()>ActionDeviceDuration::from_millis(250)
        || unique_native_endpoint(&guard.1,&device.id,Some(device.generation))!=Some(device){return None;}
    crate::input_config::scoped_native_base(owner,login,app,choice,digest,install,&device.identity())
}
pub fn set_active_game_app_id(app:model::AppId){
    let mut state=gyro_output_state().lock().unwrap_or_else(|e|e.into_inner());
    if active_game_app_id()!=app { state.clear(); state.endpoint=None; odin_gyro_game_disable(); }
    crate::input_config::set_active_game_app_id(app);
}
pub use shm::{
    ENV_INPUT_CALIBRATION, ENV_INPUT_FAMILIES, ENV_PADS, ENV_STEAM_INPUT, FAMILY_GENERIC,
    FAMILY_PLAYSTATION, FAMILY_SWITCH_PRO, FAMILY_XBOX, PadCalibration,
};

pub mod gyro;
mod inspection;
pub use inspection::{apply_gyro_calibration, gyro_calibration_snapshot, GyroCalibrationScope};
pub mod action_layers;
pub mod emulation;
pub mod virtual_controller_face;
pub mod reorder;
pub mod templates;
pub mod chords;
pub mod haptics;
mod idle;
mod sdl_mapping;
pub mod transport_origin;
mod sdl_odin_origin;
pub use sdl_odin_origin::{SdlOdinSourceObservation, LocalButtonOrigin, local_button_origin};
pub use sdl_mapping::LocalButtonObservation;

pub(crate) use sdl_mapping::repair_sdl_mapping_line;
pub use sdl_mapping::SdlMappingEvidence;
#[cfg(test)]
pub(crate) use sdl_mapping::{EvdevGamepadLayout, sanitize_observed_sdl_mapping};

use model::AppId;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration as ActionDeviceDuration, Instant as ActionDeviceInstant};

// Windows reports only identifiable SDL slots on the shared native route;
// Linux reports the virtual output's physical source generation, never a
// native SDK receipt. Anonymous XInput slots have no such correlation.
type ActionInputDevice = (u32, String, Option<(u8, u32)>);
struct ActionDeviceSnapshot {
    at: ActionDeviceInstant,
    devices: Vec<ActionInputDevice>,
    // A recreated virtual route can use the same still-connected physical
    // handle. Do not revive a receipt across the missing output interval.
    since: Vec<ActionDeviceInstant>,
}

impl ActionDeviceSnapshot {
    fn publish(&mut self, devices: Vec<ActionInputDevice>, now: ActionDeviceInstant) {
        let gap = now.saturating_duration_since(self.at) > ActionDeviceDuration::from_millis(250);
        if self.devices != devices || gap {
            self.since = devices.iter().map(|device| {
                if gap { return now; }
                self.devices.iter().position(|old| old == device)
                    .filter(|_| self.devices.iter().filter(|old| old.0 == device.0 || old.1 == device.1).count() == 1)
                    .and_then(|idx| self.since.get(idx).copied()).unwrap_or(now)
            }).collect();
            self.devices = devices;
        }
        self.at = now;
    }

    fn continuous_route(&self, id: &str, now: ActionDeviceInstant) -> Option<(u32, ActionDeviceInstant)> {
        if now.checked_duration_since(self.at)? > ActionDeviceDuration::from_millis(250) { return None; }
        let index = self.devices.iter().position(|entry| entry.1 == id)?;
        let generation = self.devices[index].0;
        (generation != 0 && self.devices.iter().filter(|e| e.0 == generation || e.1 == id).count() == 1)
            .then_some((generation, *self.since.get(index)?))
    }
}
#[test]
fn w52_native_route_lifetime_is_per_device_and_ends_on_gap_or_ambiguity() {
    let start = ActionDeviceInstant::now();
    let at = |ms| start + ActionDeviceDuration::from_millis(ms);
    let mut snapshot = ActionDeviceSnapshot { at: start, devices: vec![], since: vec![] };
    let a: ActionInputDevice = (1, "one".into(), None);
    let b: ActionInputDevice = (2, "two".into(), None);
    snapshot.publish(vec![a.clone(), b.clone()], start);
    snapshot.publish(vec![b.clone(), a.clone()], at(50));
    assert_eq!(snapshot.continuous_route("one", at(70)), Some((1, start)));
    snapshot.publish(vec![b.clone()], at(80));
    assert_eq!(snapshot.continuous_route("one", at(80)), None);
    snapshot.publish(vec![a.clone(), b.clone()], at(90));
    assert_eq!(snapshot.continuous_route("one", at(90)), Some((1, at(90))));
    assert_eq!(snapshot.continuous_route("two", at(90)), Some((2, start)));
    snapshot.publish(vec![a.clone(), (1, "duplicate".into(), None)], at(100));
    assert_eq!(snapshot.continuous_route("one", at(100)), None);
    snapshot.publish(vec![a.clone()], at(110));
    assert_eq!(snapshot.continuous_route("one", at(110)), Some((1, at(110))));
    assert_eq!(snapshot.continuous_route("one", at(361)), None);
    snapshot.publish(vec![a], at(362));
    assert_eq!(snapshot.continuous_route("one", at(362)), Some((1, at(362))));
}

static ACTION_INPUT_DEVICES: OnceLock<Mutex<ActionDeviceSnapshot>> = OnceLock::new();

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn publish_action_input_devices(devices: Vec<ActionInputDevice>) {
    let now = ActionDeviceInstant::now();
    let cell = ACTION_INPUT_DEVICES.get_or_init(|| Mutex::new(ActionDeviceSnapshot {
        at: now, devices: Vec::new(), since: Vec::new(),
    }));
    cell.lock().unwrap_or_else(|e| e.into_inner()).publish(devices, now);
}

fn current_action_input_device(test: impl Fn(&ActionInputDevice) -> bool,
    route: impl Fn(&ActionInputDevice) -> bool) -> Option<u32> {
    let snapshot = ACTION_INPUT_DEVICES.get()?.lock().ok()?;
    if snapshot.at.elapsed() > ActionDeviceDuration::from_millis(250) { return None; }
    let mut matches = snapshot.devices.iter().filter(|entry| test(entry));
    let entry = matches.next()?;
    (entry.0 != 0 && matches.next().is_none() && route(entry)).then_some(entry.0)
}

pub(crate) fn action_input_device_is_current(generation: u32) -> bool {
    current_action_input_device(|entry| entry.0 == generation, |_| true).is_some()
}

pub(crate) fn action_input_legacy_route_is_current(generation: u32, slot: u8, connection: u32) -> bool {
    connection != 0 && current_action_input_device(|entry| entry.0 == generation,
        |entry| entry.2 == Some((slot, connection))).is_some()
}

pub(crate) fn action_input_device_generation(connection: &str) -> Option<u32> {
    current_action_input_device(|entry| entry.1 == connection, |_| true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ControllerFamily {
    Xbox,
    PlayStation,
    SwitchPro,
    Generic,
}

impl ControllerFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
            Self::SwitchPro => "Switch Pro",
            Self::Generic => "Generic",
        }
    }

    pub fn slot_family(self) -> u8 {
        match self {
            Self::Xbox => shm::SLOT_FAMILY_XBOX,
            Self::PlayStation => shm::SLOT_FAMILY_PLAYSTATION,
            Self::SwitchPro => shm::SLOT_FAMILY_SWITCH_PRO,
            Self::Generic => shm::SLOT_FAMILY_GENERIC,
        }
    }

    pub fn bit(self) -> u32 {
        match self {
            Self::Xbox => FAMILY_XBOX,
            Self::PlayStation => FAMILY_PLAYSTATION,
            Self::SwitchPro => FAMILY_SWITCH_PRO,
            Self::Generic => FAMILY_GENERIC,
        }
    }

    /// Classify a controller from its SDL3 `SDL_GamepadType` (if known), USB/BT
    /// vendor ID, and device name.
    pub fn classify(sdl_type: i32, vendor: u16, name: &str) -> Self {
        match sdl_type {
            2 | 3 => return Self::Xbox,           // XBOX360 / XBOXONE
            4 | 5 | 6 => return Self::PlayStation, // PS3 / PS4 / PS5
            7..=10 => return Self::SwitchPro,      // SWITCH_PRO / JOYCON_*
            _ => {}
        }
        match vendor {
            0x045e => return Self::Xbox,        // Microsoft
            0x054c => return Self::PlayStation, // Sony
            0x057e => return Self::SwitchPro,   // Nintendo
            _ => {}
        }
        let lower = name.to_ascii_lowercase();
        if lower.contains("xbox") || lower.contains("x-box") || lower.contains("xinput") {
            Self::Xbox
        } else if lower.contains("dualsense")
            || lower.contains("dualshock")
            || lower.contains("playstation")
            || lower.contains("sony")
            || lower.contains("ps3")
            || lower.contains("ps4")
            || lower.contains("ps5")
        {
            Self::PlayStation
        } else if lower.contains("nintendo")
            || lower.contains("switch")
            || lower.contains("joy-con")
            || lower.contains("pro controller")
        {
            Self::SwitchPro
        } else {
            Self::Generic
        }
    }
}

fn yes() -> bool {
    true
}

/// Global Steam Input enable toggles per controller family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FamilyToggles {
    #[serde(default = "yes")]
    pub xbox: bool,
    #[serde(default = "yes")]
    pub playstation: bool,
    #[serde(default = "yes")]
    pub switch_pro: bool,
    #[serde(default = "yes")]
    pub generic: bool,
}

impl Default for FamilyToggles {
    fn default() -> Self {
        Self { xbox: true, playstation: true, switch_pro: true, generic: true }
    }
}

impl FamilyToggles {
    pub fn is_enabled(&self, family: ControllerFamily) -> bool {
        match family {
            ControllerFamily::Xbox => self.xbox,
            ControllerFamily::PlayStation => self.playstation,
            ControllerFamily::SwitchPro => self.switch_pro,
            ControllerFamily::Generic => self.generic,
        }
    }

    pub fn bitmask(&self) -> u32 {
        let mut mask = 0u32;
        if self.xbox {
            mask |= FAMILY_XBOX;
        }
        if self.playstation {
            mask |= FAMILY_PLAYSTATION;
        }
        if self.switch_pro {
            mask |= FAMILY_SWITCH_PRO;
        }
        if self.generic {
            mask |= FAMILY_GENERIC;
        }
        mask
    }

    pub fn any_enabled(&self) -> bool {
        self.bitmask() != 0
    }

    pub fn any_non_xbox(&self) -> bool {
        self.playstation || self.switch_pro || self.generic
    }
}

/// Build a stable per-device calibration key from USB/BT vendor+product IDs or
/// normalized device name.
pub fn device_calibration_key(vendor_id: u16, product_id: u16, name: &str) -> String {
    if vendor_id != 0 || product_id != 0 {
        format!("{vendor_id:04x}:{product_id:04x}")
    } else {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            String::new()
        } else {
            format!("name:{}", trimmed.to_ascii_lowercase())
        }
    }
}

/// Persisted global controller settings (Steam Input family toggles, global +
/// per-device calibration, and per-game Steam Input overrides).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ControllerSettings {
    pub families: FamilyToggles,
    pub calibration: PadCalibration,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub device_calibrations: BTreeMap<String, PadCalibration>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_overrides: BTreeMap<AppId, u8>,
}

impl ControllerSettings {
    /// Resolve effective calibration for a specific controller, preferring a
    /// per-device override when configured and falling back to global calibration.
    pub fn calibration_for(&self, device_key: &str) -> PadCalibration {
        let key = device_key.trim();
        if !key.is_empty()
            && let Some(cal) = self.device_calibrations.get(key)
        {
            return cal.clamped();
        }
        self.calibration.clamped()
    }

    pub fn set_device_calibration(&mut self, device_key: impl Into<String>, cal: PadCalibration) {
        let key = device_key.into().trim().to_owned();
        if !key.is_empty() {
            self.device_calibrations.insert(key, cal.clamped());
        }
    }

    pub fn clear_device_calibration(&mut self, device_key: &str) -> bool {
        self.device_calibrations.remove(device_key.trim()).is_some()
    }
}

/// Per-launch resolution of `GameSettings.controller` (`0` default, `1` enable, `2` disable)
/// combined with global controller family toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SteamInputDecision {
    pub enabled: bool,
    pub families_mask: u32,
    pub use_shm_bridge: bool,
}

/// Resolve whether Aurora's Steam Input and XInput SHM bridge are active for a launch.
///
/// - `2` ("Disable Steam Input"): disables Steam Input and XInput bridging unconditionally.
/// - `0` ("Use default settings") or `1` ("Enable Steam Input"): honors global controller family toggles.
pub fn resolve_steam_input(app_override: u8, global: &FamilyToggles) -> SteamInputDecision {
    if app_override == 2 {
        return SteamInputDecision { enabled: false, families_mask: 0, use_shm_bridge: false };
    }
    let mask = global.bitmask();
    SteamInputDecision {
        enabled: mask != 0,
        families_mask: mask,
        use_shm_bridge: mask != 0,
    }
}

/// Decide whether an SDL-detected controller should be published into Windows
/// shared memory. Non-Xbox families are always published when enabled; Xbox-
/// classified controllers backed by native XInput (no HID path) are skipped up
/// to the number of connected native XInput slots, while third-party HID/BT
/// controllers that SDL classifies as Xbox (but native XInput misses) still
/// reach the game without duplicating genuine XInput pads.
#[cfg(any(windows, test))]
pub(crate) fn should_publish_to_shm(
    family: ControllerFamily,
    has_hid_path: bool,
    families: &FamilyToggles,
    real_xinput_count: usize,
    xbox_skipped: &mut usize,
) -> bool {
    if !families.is_enabled(family) {
        return false;
    }
    if family == ControllerFamily::Xbox && !has_hid_path && *xbox_skipped < real_xinput_count {
        *xbox_skipped += 1;
        return false;
    }
    true
}

// Packet numbers belong to the published slot, not the physical pad. On
// replacement, suppress pre-held digital controls until each is released.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Default)]
struct PublishedSlot {
    last: Option<shm::State>,
    packet: u32,
    held: u16,
    paddles: u8,
}

#[cfg(any(windows, test))]
impl PublishedSlot {
    fn release(&mut self) {
        self.last = None;
        self.held = 0;
        self.paddles = 0;
    }

    fn next(&mut self, mut state: shm::State) -> shm::State {
        if self.last.is_none_or(|prior| prior.device_id != state.device_id) {
            self.held = state.buttons;
            self.paddles = state.paddles;
        }
        self.held &= state.buttons;
        self.paddles &= state.paddles;
        state.buttons &= !self.held;
        state.paddles &= !self.paddles;
        state.packet = self.packet;
        if Some(state) != self.last { self.packet = self.packet.wrapping_add(1); }
        state.packet = self.packet;
        self.last = Some(state);
        state
    }
}

static SETTINGS: OnceLock<Mutex<Arc<ControllerSettings>>> = OnceLock::new();
static SETTINGS_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static APP_CONTROLLERS: OnceLock<Mutex<BTreeMap<AppId, u8>>> = OnceLock::new();

fn settings_lock() -> &'static Mutex<Arc<ControllerSettings>> {
    SETTINGS.get_or_init(|| Mutex::new(Arc::new(ControllerSettings::default())))
}

fn app_controllers_lock() -> &'static Mutex<BTreeMap<AppId, u8>> {
    APP_CONTROLLERS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Per-thread revision-checked cache of `Arc<ControllerSettings>`.
///
/// The hot gamepad polling loops (83–500 Hz) check a single `AtomicU64` load
/// and only acquire `SETTINGS` / bump the `Arc` refcount when settings actually
/// change, eliminating per-iteration `BTreeMap` deep clones.
struct SettingsCache {
    rev: u64,
    cfg: Arc<ControllerSettings>,
}

impl SettingsCache {
    fn new() -> Self {
        let guard = settings_lock().lock().unwrap_or_else(|e| e.into_inner());
        let rev = SETTINGS_REV.load(std::sync::atomic::Ordering::Acquire);
        Self { rev, cfg: Arc::clone(&guard) }
    }

    fn get(&mut self) -> &ControllerSettings {
        let rev = SETTINGS_REV.load(std::sync::atomic::Ordering::Acquire);
        if rev != self.rev {
            let guard = settings_lock().lock().unwrap_or_else(|e| e.into_inner());
            self.rev = SETTINGS_REV.load(std::sync::atomic::Ordering::Acquire);
            self.cfg = Arc::clone(&guard);
        }
        &self.cfg
    }
}

pub fn settings() -> ControllerSettings {
    settings_lock().lock().unwrap_or_else(|e| e.into_inner()).as_ref().clone()
}

pub fn set_settings(mut next: ControllerSettings) {
    next.calibration = next.calibration.clamped();
    if !next.calibration.gyro_enabled || !next.families.generic { odin_gyro_game_disable(); }
    next.device_calibrations = next
        .device_calibrations
        .into_iter()
        .filter_map(|(k, v)| {
            let trimmed = k.trim().to_owned();
            (!trimmed.is_empty()).then_some((trimmed, v.clamped()))
        })
        .collect();
    next.app_overrides.retain(|_, v| matches!(*v, 1 | 2));
    {
        let mut settings_guard = settings_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut app_guard = app_controllers_lock().lock().unwrap_or_else(|e| e.into_inner());
        *app_guard = next.app_overrides.clone();
        if haptics::diagnostic_calibration_policy_changed(&settings_guard, &next) {
            haptics::diagnostic_gain_changed();
        }
        haptics::game_calibration_changed(&settings_guard, &next);
        *settings_guard = Arc::new(next);
        SETTINGS_REV.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    crate::preferences_changed();
}

pub fn set_app_controllers(map: BTreeMap<AppId, u8>) {
    let mut settings_guard = settings_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut app_guard = app_controllers_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut changed = false;
    for (id, mode) in map {
        if matches!(mode, 1 | 2) {
            app_guard.entry(id).or_insert(mode);
            if !settings_guard.app_overrides.contains_key(&id) {
                Arc::make_mut(&mut *settings_guard).app_overrides.insert(id, mode);
                changed = true;
            }
        }
    }
    if changed {
        SETTINGS_REV.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

pub fn set_app_controller(app_id: AppId, mode: u8) {
    {
        let mut settings_guard = settings_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut app_guard = app_controllers_lock().lock().unwrap_or_else(|e| e.into_inner());
        if matches!(mode, 1 | 2) {
            app_guard.insert(app_id, mode);
            Arc::make_mut(&mut *settings_guard).app_overrides.insert(app_id, mode);
        } else {
            app_guard.remove(&app_id);
            Arc::make_mut(&mut *settings_guard).app_overrides.remove(&app_id);
        }
        SETTINGS_REV.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    crate::preferences_changed();
}

pub fn app_controllers() -> BTreeMap<AppId, u8> {
    app_controllers_lock().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn app_controller(app_id: AppId) -> u8 {
    app_controllers_lock().lock().unwrap_or_else(|e| e.into_inner()).get(&app_id).copied().unwrap_or(0)
}

/// Effective per-game override: an explicit non-default launch argument wins,
/// otherwise falls back to the stored per-game override.
pub fn effective_controller_override(app_id: AppId, launch_arg: u8) -> u8 {
    if launch_arg != 0 { launch_arg } else { app_controller(app_id) }
}

// ------------------------------------------------------------ UI inspection types

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    Unknown,
    Wired,
    Wireless,
}

/// The transport's own report clock, never a UI or polling clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroReportSource {
    SdlEvent,
    SdlDevice,
    OdinEvdev,
    OdinHost,
}

pub const GYRO_REPORT_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(150);

/// Identity of the raw sample delivered with this LiveInput. Reader time only
/// expires the lease; it is never used as a replacement hardware report stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GyroReportStamp {
    pub source: GyroReportSource,
    pub generation: u64,
    pub timestamp_ns: u64,
    pub received_at: std::time::Instant,
}

impl GyroReportStamp {
    pub fn is_fresh_at(self, now: std::time::Instant) -> bool {
        self.generation != 0 && self.timestamp_ns != 0
            && now.checked_duration_since(self.received_at).is_some_and(|age| age < GYRO_REPORT_MAX_AGE)
    }

    pub fn same_stream(self, other: Self) -> bool {
        self.source == other.source && self.generation == other.generation
    }

    fn from_rate(rate: gyro::TimedRate, generation: u64, received_at: std::time::Instant) -> Self {
        let source = match rate.clock {
            gyro::MotionClock::Sdl => GyroReportSource::SdlEvent,
            gyro::MotionClock::SdlDevice => GyroReportSource::SdlDevice,
            gyro::MotionClock::Evdev(_) => GyroReportSource::OdinEvdev,
            gyro::MotionClock::OdinHost(_) => GyroReportSource::OdinHost,
        };
        Self { source, generation, timestamp_ns: rate.ns, received_at }
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
struct SdlUiMotion {
    acceleration: Option<[f32; 3]>,
    rate_deg_s: [f32; 3],
    stamp: GyroReportStamp,
}

/// The Linux SDL UI consumes one selected endpoint's already-admitted event:
/// the sample and the stamp must describe that same report.
/// Polling is optional and supplies acceleration only.
#[cfg(any(target_os = "linux", test))]
fn selected_sdl_gyro_report(
    timed: Option<(gyro::TimedRate, std::time::Instant)>,
    selected_generation: Option<u64>,
    acceleration: Option<[f32; 3]>,
    now: std::time::Instant,
) -> Option<SdlUiMotion> {
    let (rate, received_at) = timed?;
    let stamp = GyroReportStamp::from_rate(rate, selected_generation?, received_at);
    if !matches!(stamp.source, GyroReportSource::SdlEvent | GyroReportSource::SdlDevice)
        || !stamp.is_fresh_at(now)
    {
        return None;
    }
    Some(SdlUiMotion {
        acceleration,
        rate_deg_s: rate.degrees_per_second,
        stamp,
    })
}

/// Read-only evidence carried with one input publication, never a mapping or output gate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PadTestObservation {
    /// SDL order: LX, LY, RX, RY, LT, RT. None: unknown; Some(false): absent.
    pub axes: [Option<bool>; 6],
    /// An independent physical click from a proved pair on this endpoint.
    pub paired_click: bool,
}

impl PadTestObservation {
    pub fn observe_pair(&mut self, caps: NativeTouchCapabilities, sample: &[TouchpadFinger; 3]) {
        self.paired_click = caps.paired && (0..2).any(|i| caps.click[i] && sample[i].click);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveInput {
    pub pad_test: PadTestObservation,
    /// Launcher button mask before applying the optional Nintendo game layout.
    pub raw_buttons: u16,
    /// XInput button bitmask (plus `shm::GUIDE` = `0x0400`).
    pub buttons: u16,
    pub misc: bool,
    pub touchpad: bool,
    /// `[R1, L1, R2, L2]` back paddles.
    pub paddles: [bool; 4],
    /// Calibrated normalized sticks in `[-1.0, 1.0]` (X right +, Y up +).
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    /// Raw sticks before deadzone.
    pub raw_lx: f32,
    pub raw_ly: f32,
    pub raw_rx: f32,
    pub raw_ry: f32,
    /// Calibrated triggers in `[0.0, 1.0]`.
    pub lt: f32,
    pub rt: f32,
    pub raw_lt: f32,
    pub raw_rt: f32,
    pub has_motion: bool,
    pub accel: [f32; 3],
    pub gyro: [f32; 3],
    /// Raw gyro rate in degrees/second for calibration, before bias and sensitivity.
    /// SDL's public live `gyro` display remains in radians/second.
    pub raw_gyro: [f32; 3],
    /// None for cached values without a verified source stamp, or without motion.
    pub raw_gyro_report: Option<GyroReportStamp>,
    /// Display-only transport observation from this exact open input
    /// instance, never an input permission or binding/slot identity.
    pub transport_origin: Option<transport_origin::Observation>,
    /// Physical source identity for this SDL connection, not a guest or output grant.
    pub sdl_odin_source: Option<SdlOdinSourceObservation>,
    /// Read-only button bindings from this exact SDL handle, never a Steam/game layout.
    pub local_buttons: Option<LocalButtonObservation>,
    pub fallback_quicktest: Option<FallbackQuickTestStamp>,
}

impl LiveInput {
    fn set_raw_gyro_report(&mut self, report: Option<GyroReportStamp>) {
        self.raw_gyro_report = report.filter(|_| self.has_motion);
    }
}

#[derive(Debug, Clone)]
pub struct DetectedController {
    pub id: String,
    pub name: String,
    pub family: ControllerFamily,
    pub vendor_id: u16,
    pub product_id: u16,
    pub connection: ConnectionKind,
    pub slot: Option<usize>,
    pub battery_percent: Option<u8>,
    pub backend: &'static str,
    pub has_rumble: bool,
    pub has_gyro: bool,
    pub live: LiveInput,
}

impl DetectedController {
    /// Pure display projection of the current published observation. Old
    /// snapshots expire even when the worker stopped or has not yet scanned.
    pub fn observed_transport_origin(&self) -> transport_origin::TransportOrigin {
        self.live.transport_origin.map_or(transport_origin::TransportOrigin::Unknown,
            |proof| proof.current_at(std::time::Instant::now()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct DetectionSnapshot {
    pub backend: &'static str,
    pub controllers: Vec<DetectedController>,
    pub note: Option<String>,
}

/// Normalized single-finger touchpad contact for a handheld/controller trackpad (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TouchpadFinger {
    pub down: bool,
    pub click: bool,
    pub x: f32,
    pub y: f32,
}

/// Device glyph provenance for launcher display only, not a layout mapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherGlyphFamily {
    Xbox,
    PlayStation,
    Nintendo,
    SteamDeck,
}

impl LauncherGlyphFamily {
    fn from_device(family: ControllerFamily, vendor: u16, name: &str) -> Option<Self> {
        match family {
            ControllerFamily::Xbox => Some(Self::Xbox),
            ControllerFamily::PlayStation => Some(Self::PlayStation),
            ControllerFamily::SwitchPro => Some(Self::Nintendo),
            ControllerFamily::Generic if vendor == 0x28de && {
                let n = name.to_ascii_lowercase();
                n.contains("steam deck") || n.contains("neptune")
            } => Some(Self::SteamDeck),
            ControllerFamily::Generic => None,
        }
    }
}

/// Normalized gamepad snapshot streamed to Aurora's launcher / Big Picture UI.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LauncherPadSample {
    pub id: u32,
    /// A live device classification for hints; absent on synthetic release samples.
    pub glyph_family: Option<LauncherGlyphFamily>,
    pub fallback_quicktest: Option<FallbackQuickTestStamp>,
    /// XInput button bitmask (plus `0x0400` for Guide).
    pub buttons: u16,
    /// Dedicated misc / Share / Steam Deck Quick Access (`⋯`) button.
    pub misc: bool,
    /// Left stick in `[-1.0, 1.0]` (`+Y` is up).
    pub lx: f32,
    pub ly: f32,
    /// Right stick in `[-1.0, 1.0]` (`+Y` is up).
    pub rx: f32,
    pub ry: f32,
    /// Triggers in `[0.0, 1.0]`.
    pub lt: f32,
    pub rt: f32,
    /// Up to 2 trackpad contacts (`[left, right]` on dual-pad controllers like Steam Deck; `[0]` on DualSense).
    pub touchpads: [TouchpadFinger; 2],
}

impl LauncherPadSample {
    fn with_glyph_family(mut self, family: Option<LauncherGlyphFamily>) -> Self {
        self.glyph_family = family;
        self
    }
}

/// Read-only Quick Test provenance: the sampled fallback reader and exact
/// continuously observed connection, never an action/gyro/haptic authority.
/// The sample sequence advances only when the existing launcher sample changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackQuickTestStamp {
    producer: u64,
    incarnation: u64,
    launcher: u32,
    observation: u64,
}

impl FallbackQuickTestStamp {
    pub fn launcher_id(self)->u32 { self.launcher }
    pub fn same_source(self,other:Self)->bool {
        (self.producer,self.incarnation,self.launcher)==(other.producer,other.incarnation,other.launcher)
    }
    pub fn at_or_after(self,other:Self)->bool {
        self.same_source(other) && self.observation>=other.observation
    }
}

const FALLBACK_QUICKTEST_TTL: ActionDeviceDuration=ActionDeviceDuration::from_millis(250);
const FALLBACK_QUICKTEST_MAX:usize=64;

#[derive(Clone)]
struct FallbackQuickTestCandidate {
    connection:String,
    backend:&'static str,
    transport:ConnectionKind,
    sample:Option<LauncherPadSample>,
}
struct FallbackQuickTestEntry {
    connection:String,
    backend:&'static str,
    transport:ConnectionKind,
    sample:LauncherPadSample,
}
#[derive(Default)]
struct FallbackQuickTestSnapshot {
    producer:u64,
    sequence:u64,
    at:Option<ActionDeviceInstant>,
    entries:Vec<FallbackQuickTestEntry>,
}
impl FallbackQuickTestSnapshot {
    fn begin(&mut self)->u64 {
        self.entries.clear();self.at=None;
        let Some(next)=self.producer.checked_add(1) else {return 0;}; self.producer=next;
        self.sequence=0;
        self.producer
    }
    fn retire(&mut self,producer:u64) {
        if self.producer==producer {self.entries.clear();self.at=None;}
    }
    fn retain_live(&mut self,producer:u64,live:impl Fn(u32)->bool) {
        if self.producer==producer {self.entries.retain(|entry|live(entry.sample.id));}
    }
    fn fresh(&self,now:ActionDeviceInstant)->bool {
        self.at.and_then(|at|now.checked_duration_since(at)).is_some_and(|age|age<FALLBACK_QUICKTEST_TTL)
    }
    fn publish(&mut self,producer:u64,candidates:&[FallbackQuickTestCandidate],now:ActionDeviceInstant)
        ->Vec<Option<FallbackQuickTestStamp>> {
        let mut result=vec![None;candidates.len()];
        if producer==0 || self.producer!=producer {return result;}
        if candidates.len()>FALLBACK_QUICKTEST_MAX || !self.fresh(now) {self.entries.clear();}
        let Some(sequence)=self.sequence.checked_add(1) else {self.retire(producer);return result;};
        self.sequence=sequence;
        let mut entries=Vec::new();
        if candidates.len()<=FALLBACK_QUICKTEST_MAX {
            for (i,candidate) in candidates.iter().enumerate() {
                let Some(mut sample)=candidate.sample else {continue;};
                if sample.id==0 || candidate.connection.is_empty()
                    || !matches!(candidate.backend,"evdev"|"js")
                    || candidates.iter().filter(|other|other.connection==candidate.connection
                        || other.sample.is_some_and(|p|p.id==sample.id)).count()!=1 {continue;}
                let previous=self.entries.iter().find(|old|old.connection==candidate.connection
                    && old.backend==candidate.backend && old.transport==candidate.transport
                    && old.sample.id==sample.id);
                let mut stamp=FallbackQuickTestStamp{producer,incarnation:sequence,launcher:sample.id,observation:sequence};
                sample.fallback_quicktest=None;
                if let Some(old)=previous {
                    if let Some(prior)=old.sample.fallback_quicktest {
                        stamp.incarnation=prior.incarnation;
                        let mut previous_sample=old.sample;previous_sample.fallback_quicktest=None;
                        if previous_sample==sample {stamp.observation=prior.observation;}
                    }
                }
                sample.fallback_quicktest=Some(stamp);
                result[i]=Some(stamp);
                entries.push(FallbackQuickTestEntry{connection:candidate.connection.clone(),
                    backend:candidate.backend,transport:candidate.transport,sample});
            }
        }
        self.entries=entries;self.at=Some(now);result
    }
    fn source(&self,pad:&DetectedController,now:ActionDeviceInstant)->Option<FallbackQuickTestStamp>{
        if !self.fresh(now){return None;}
        let proof=pad.live.fallback_quicktest?;
        self.entries.iter().find(|entry|entry.connection==pad.id && entry.backend==pad.backend
            && entry.transport==pad.connection && entry.sample.fallback_quicktest.is_some_and(|stamp|stamp.at_or_after(proof)))
            .map(|_|proof)
    }
    fn current(&self,proof:FallbackQuickTestStamp,now:ActionDeviceInstant)->Option<LauncherPadSample>{
        if !self.fresh(now){return None;}
        self.entries.iter().find(|entry|entry.sample.fallback_quicktest.is_some_and(|stamp|stamp.at_or_after(proof)))
            .map(|entry|entry.sample)
    }
}
#[cfg(test)]
mod fallback_quicktest_tests {
    use super::*;

    fn candidate(connection:&str,id:u32,buttons:u16)->FallbackQuickTestCandidate {
        FallbackQuickTestCandidate { connection:connection.into(),backend:"evdev",
            transport:ConnectionKind::Wired,
            sample:Some(LauncherPadSample{id,buttons,..Default::default()}) }
    }
    fn detected(row:&FallbackQuickTestCandidate,proof:Option<FallbackQuickTestStamp>)->DetectedController {
        DetectedController{id:row.connection.clone(),name:"synthetic twin".into(),
            family:ControllerFamily::Generic,vendor_id:1,product_id:2,connection:row.transport,
            slot:None,battery_percent:None,backend:row.backend,has_rumble:false,has_gyro:false,
            live:LiveInput{fallback_quicktest:proof,..Default::default()}}
    }

    #[test]
    fn w52_fallback_quicktest_exact_roster_current_hold_release_and_expiry() {
        let mut roster=FallbackQuickTestSnapshot::default();
        let producer=roster.begin();
        let now=ActionDeviceInstant::now();
        let first=candidate("a#observed",11,0x2000);
        let peer=candidate("b#observed",22,0x1000);
        let tokens=roster.publish(producer,&[first.clone(),peer.clone()],now);
        let a=tokens[0].unwrap();let b=tokens[1].unwrap();
        assert!(!a.same_source(b));
        assert_eq!(roster.source(&detected(&first,Some(a)),now),Some(a));
        assert!(roster.source(&detected(&peer,Some(a)),now).is_none());
        assert!(roster.source(&detected(&first,None),now).is_none());
        let mut wrong=detected(&first,Some(a));wrong.connection=ConnectionKind::Wireless;
        assert!(roster.source(&wrong,now).is_none());
        let tick=now+ActionDeviceDuration::from_millis(50);
        assert_eq!(roster.publish(producer,&[first.clone(),peer.clone()],tick),tokens);
        assert_eq!(roster.current(a,tick).unwrap().buttons,0x2000);
        let released=candidate("a#observed",11,0);
        let next=roster.publish(producer,&[released,peer.clone()],tick);
        let new=next[0].unwrap();
        assert!(new.at_or_after(a) && !a.at_or_after(new));
        assert_eq!(next[1],Some(b));
        assert_eq!(roster.current(a,tick).unwrap().buttons,0);
        assert_eq!(roster.current(b,tick).unwrap().buttons,0x1000);
        assert_eq!(roster.source(&detected(&first,Some(a)),tick),Some(a));
        assert!(roster.current(a,tick+FALLBACK_QUICKTEST_TTL).is_none());
        assert!(roster.current(a,now).is_none(),"clock rollback is unknown");
        let replacement=roster.publish(producer,&[first.clone(),peer.clone()],tick+FALLBACK_QUICKTEST_TTL);
        assert!(!replacement[0].unwrap().same_source(a));
        assert!(roster.current(a,tick+FALLBACK_QUICKTEST_TTL).is_none());
    }

    #[test]
    fn w52_fallback_quicktest_missing_ambiguous_disconnect_and_reopen_revoke() {
        let mut roster=FallbackQuickTestSnapshot::default();
        let producer=roster.begin();let now=ActionDeviceInstant::now();
        let a=candidate("exact-a",11,0x2000);let b=candidate("exact-b",22,0);
        let first=roster.publish(producer,&[a.clone(),b.clone()],now);
        let old=first[0].unwrap();let peer=first[1].unwrap();
        let missing=FallbackQuickTestCandidate{sample:None,..a.clone()};
        let duplicate=roster.publish(producer,&[a.clone(),missing,b.clone()],now);
        assert_eq!(duplicate,[None,None,Some(peer)]);
        assert!(roster.current(old,now).is_none());
        let new=roster.publish(producer,&[a.clone(),b.clone()],now)[0].unwrap();
        assert!(!new.same_source(old));
        let duplicate_id=candidate("exact-c",11,0);
        assert_eq!(roster.publish(producer,&[a.clone(),duplicate_id,b.clone()],now),[None,None,Some(peer)]);
        let unsupported=FallbackQuickTestCandidate{backend:"sysfs",..a.clone()};
        assert_eq!(roster.publish(producer,&[unsupported,b.clone()],now),[None,Some(peer)]);
        let no_id=candidate("",11,0);
        assert_eq!(roster.publish(producer,&[no_id,b.clone()],now),[None,Some(peer)]);
        let selected=roster.publish(producer,&[a.clone(),b.clone()],now)[0].unwrap();
        roster.retain_live(producer,|id|id==22);
        assert!(roster.current(selected,now).is_none());
        assert!(roster.current(peer,now).is_some());
        roster.retire(producer);
        assert!(roster.current(peer,now).is_none());
        let restarted=roster.begin();
        assert!(roster.publish(producer,&[a.clone()],now)[0].is_none());
        let next=roster.publish(restarted,&[a],now)[0].unwrap();
        assert!(!next.same_source(selected));
    }
}

static FALLBACK_QUICKTEST:OnceLock<Mutex<FallbackQuickTestSnapshot>>=OnceLock::new();
fn fallback_quicktest_snapshot()->&'static Mutex<FallbackQuickTestSnapshot>{
    FALLBACK_QUICKTEST.get_or_init(||Mutex::new(FallbackQuickTestSnapshot::default()))
}
/// A current read-only binding for the exact producer-tagged detection row.
pub fn fallback_quicktest_source(pad:&DetectedController)->Option<FallbackQuickTestStamp>{
    FALLBACK_QUICKTEST.get()?.lock().ok()?.source(pad,ActionDeviceInstant::now())
}
/// Recheck and copy the current already-sampled launcher state. Unlock before
/// handing the value to any input gate; no callback or device read in this lock.
pub fn fallback_quicktest_current(proof:FallbackQuickTestStamp)->Option<LauncherPadSample>{
    FALLBACK_QUICKTEST.get()?.lock().ok()?.current(proof,ActionDeviceInstant::now())
}


/// One controller state frame emitted by Aurora's unified SDL3 host reader.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LauncherPadFrame {
    pub connected: usize,
    pub pads: Vec<LauncherPadSample>,
}

/// Published by the Linux reader, not inferred from the number or order of pads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakePadTransport { BuiltIn, Usb, Bluetooth, Unknown }

#[cfg(any(not(windows), test))]
impl WakePadTransport {
    // Generic SDL "wireless" is not Bluetooth proof. Only classify an already
    // associated physical sysfs input; a virtual endpoint may claim BUS_USB.
    fn from_kernel(kernel: Option<&std::path::Path>, bus: impl FnOnce() -> u16) -> Self {
        if !kernel.is_some_and(|k| k.starts_with("/sys/devices") && !k.starts_with("/sys/devices/virtual")) {
            return Self::Unknown;
        }
        match bus() { 0x0003 => Self::Usb, 0x0005 => Self::Bluetooth, _ => Self::Unknown }
    }
    fn with_builtin(self, bound_primary: bool) -> Self {
        if bound_primary { Self::BuiltIn } else { self }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectedPadIdentity {
    pub device_id: String,
    pub transport: WakePadTransport,
}

static WAKE_IDENTITIES: std::sync::RwLock<Vec<ConnectedPadIdentity>> =
    std::sync::RwLock::new(Vec::new());

/// Last observed inventory. Does not start a reader, open devices or grant control.
pub fn connected_pad_identities() -> Vec<ConnectedPadIdentity> {
    WAKE_IDENTITIES.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(not(windows))]
fn publish_wake_identities(rows: Vec<ConnectedPadIdentity>) {
    *WAKE_IDENTITIES.write().unwrap_or_else(|e| e.into_inner()) = rows;
}

// Prefer proved physical keys across reconnects. If a model lacks a unique
// hardware token, its real connection ID is safer than rebinding a twin.
#[cfg(any(not(windows), test))]
fn wake_inventory<'a>(pads: impl Iterator<Item = (&'a str, u16, u16, WakePadTransport)>)
    -> Vec<ConnectedPadIdentity>
{
    let rows: Vec<_> = pads.map(|(connection, vid, pid, transport)| {
        let stable = if transport == WakePadTransport::BuiltIn {
            Some("inputplumber:odin-0".to_owned())
        } else {
            connection.split_once("#hw=").and_then(|(_, hw)| {
                let key = hw.split('#').next()?;
                (!key.is_empty()).then(|| format!("{vid:04x}:{pid:04x}:hw:{key}"))
            })
        };
        (connection, stable, transport)
    }).collect();
    rows.iter().map(|(connection, stable, transport)| {
        let unique = stable.as_ref().filter(|s|
            rows.iter().filter(|(_, other, _)| other.as_ref() == Some(*s)).count() == 1);
        ConnectedPadIdentity {
            device_id: unique.map_or_else(|| (*connection).to_owned(), Clone::clone),
            transport: *transport,
        }
    }).collect()
}

/// A bit per control (each stick is one two-axis control). Capture on a
/// discontinuity; only an actual neutral observation releases its own bit.
#[cfg(any(not(windows), test))]
#[derive(Default)]
struct WakeHeld(u32);

#[cfg(any(not(windows), test))]
impl WakeHeld {
    fn mask(&mut self, active: u32, boundary: bool) -> u32 {
        self.0 = if boundary { active } else { self.0 & active };
        self.0
    }

    // Capture physical inputs before game curves, remaps and synthetic input.
    // Exact raw rest is not required: use the controller's calibrated neutral.
    fn physical(&mut self, buttons: u16, mut rear: PaddleSample, mut sticks: [i16; 4],
        mut triggers: [i16; 2], stick_dz: [f32; 2], trigger_dz: f32, boundary: bool)
        -> (u16, PaddleSample, [i16; 4], [i16; 2])
    {
        let mut active = u32::from(buttons);
        for side in 0..2 {
            let [x,y] = [sticks[2*side], sticks[2*side+1]].map(|v| f32::from(v) / 32767.);
            if x.hypot(y) > stick_dz[side] { active |= 1 << (16+side); }
            if f32::from(triggers[side].max(0)) / 32767. > trigger_dz { active |= 1 << (18+side); }
        }
        for (i, held) in rear.physical.iter().enumerate() {
            if *held { active |= 1 << (20+i); }
        }
        let old = self.0;
        let mask = self.mask(active, boundary);
        // The boundary/release sample itself remains neutral even when inside
        // the calibration tolerance but nonzero under a different action curve.
        let analog = if boundary { 0xf << 16 } else { old };
        for side in 0..2 {
            if analog & (1 << (16+side)) != 0 { sticks[2*side..2*side+2].fill(0); }
            if analog & (1 << (18+side)) != 0 { triggers[side] = 0; }
        }
        for i in 0..4 {
            if mask & (1 << (20+i)) != 0 { rear.physical[i] = false; rear.effective[i] = false; }
        }
        (buttons & !(mask as u16), rear, sticks, triggers)
    }

    fn launcher(&mut self, p: &mut LauncherPadSample, flush: bool) {
        // Already deadzoned by build_launcher_sample. Keep provenance, glyphs and IDs.
        let mut active = u32::from(p.buttons);
        for (bit, held) in [
            p.lx != 0. || p.ly != 0., p.rx != 0. || p.ry != 0., p.lt > 0., p.rt > 0.,
            p.misc, p.touchpads[0].down || p.touchpads[0].click, p.touchpads[1].down || p.touchpads[1].click,
        ].into_iter().enumerate() {
            if held { active |= 1 << (16+bit); }
        }
        let mask = self.mask(active, flush);
        if flush {
            *p = LauncherPadSample { id: p.id, glyph_family: p.glyph_family, ..Default::default() };
            return;
        }
        p.buttons &= !(mask as u16);
        if mask & (1<<16) != 0 { (p.lx,p.ly) = (0.,0.); }
        if mask & (1<<17) != 0 { (p.rx,p.ry) = (0.,0.); }
        if mask & (1<<18) != 0 { p.lt = 0.; }
        if mask & (1<<19) != 0 { p.rt = 0.; }
        if mask & (1<<20) != 0 { p.misc = false; }
        for i in 0..2 {
            if mask & (1 << (21+i)) != 0 { p.touchpads[i] = Default::default(); }
        }
    }
}

#[cfg(any(not(windows), test))]
#[derive(Default)]
struct WakeLauncherFence(std::collections::HashMap<u32, WakeHeld>);

#[cfg(any(not(windows), test))]
impl WakeLauncherFence {
    fn frame(&mut self, mut pads: Vec<LauncherPadSample>, flush: bool) -> LauncherPadFrame {
        if flush { self.0.clear(); }
        for p in &mut pads {
            if flush { self.0.entry(p.id).or_default().launcher(p, true); }
            else if let Some(held) = self.0.get_mut(&p.id) { held.launcher(p, false); }
        }
        self.0.retain(|id, held| held.0 != 0 && pads.iter().any(|p| p.id == *id));
        LauncherPadFrame { connected: pads.len(), pads }
    }
}

#[cfg(test)]
mod wake_guard_tests {
    use super::*;

    #[test]
    fn m29h_flush_neutral_emits_neutral_without_zero_drop_or_same_tick_clobber() {
        let mut fence = WakeLauncherFence::default();
        let mut held = LauncherPadSample { id: 17, buttons: 0x1000, lx: 1., rt: 1.,
            glyph_family: Some(LauncherGlyphFamily::Xbox), ..Default::default() };
        let mut other = LauncherPadSample { id: 44, ..Default::default() };
        let before = fence.frame(vec![held, other], false);
        assert_eq!(before.pads[0].buttons, 0x1000);
        for _ in 0..2 {
            let flushed = fence.frame(vec![held, other], true);
            assert_eq!(flushed.connected, 2);
            assert_eq!(flushed.pads, vec![
                LauncherPadSample { id: 17, glyph_family: held.glyph_family, ..Default::default() },
                LauncherPadSample { id: 44, ..Default::default() }]);
        }
        held.buttons |= 0x0020; // a fresh Back on the still-held A device
        other.buttons = 0x1000; // a different pad's A remains immediately useful
        let after = fence.frame(vec![other, held], false);
        assert_eq!(after.connected, 2);
        assert_eq!(after.pads[0], other);
        assert_eq!((after.pads[1].buttons, after.pads[1].lx, after.pads[1].rt), (0x0020,0.,0.));
        held.buttons = 0; held.lx = 0.; held.rt = 0.;
        fence.frame(vec![held, other], false);
        held.buttons = 0x1000; held.lx = 1.; held.rt = 1.;
        assert_eq!(fence.frame(vec![held, other], false).pads[0], held);
        // A real removal, unlike sleep, still publishes a zero-device inventory.
        assert_eq!(fence.frame(Vec::new(), false), LauncherPadFrame::default());
    }

    #[test]
    fn m29h_vpad_hotplug_and_post_flush_fence_held_controls_independently() {
        let mut fence = WakeHeld::default();
        let mut tick = |keys, left, right, lt, rt, rear: [bool;4], boundary| {
            let (keys,paddles,sticks,triggers) = fence.physical(keys, rear.into(),
                [left,0,right,0], [lt,rt], [0.08;2], 0.05, boundary);
            (keys,paddles.effective,sticks,triggers)
        };
        let rear = [true,false,false,false];
        for _ in 0..3 { // fresh vpad, parked vpad reattach, suspend boundary
            assert_eq!(tick(0x1000,24000,0,21000,0,rear,true),
                       (0,[false;4],[0;4],[0;2]));
            let unrelated = tick(0x1020,25000,17000,22000,19000,[true,true,false,false],false);
            assert_eq!(unrelated,(0x0020,[false,true,false,false],[0,0,17000,0],[0,19000]));
            let lift = tick(0,5,0,3,0,[false;4],false);
            assert_eq!(lift,(0,[false;4],[0;4],[0;2]));
            assert_eq!(tick(0x1000,23000,0,22000,0,rear,false),
                       (0x1000,rear,[23000,0,0,0],[22000,0]));
        }
    }

    #[test]
    fn m29h_connected_pad_identities_publish_stable_id_and_transport() {
        use WakePadTransport::*;
        let inventory = |rows: &[(&str,u16,u16,WakePadTransport)]| wake_inventory(rows.iter().copied());
        let kernel = std::path::Path::new("/sys/devices/platform/usb/input/input7");
        assert_eq!(WakePadTransport::from_kernel(Some(kernel), || 3), Usb);
        assert_eq!(WakePadTransport::from_kernel(Some(kernel), || 5), Bluetooth);
        assert_eq!(WakePadTransport::from_kernel(Some(kernel), || 6), Unknown);
        let virtual_input = std::path::Path::new("/sys/devices/virtual/input/input7");
        let v = WakePadTransport::from_kernel(Some(virtual_input), || panic!("not a physical bus"));
        assert_eq!(v.with_builtin(false), Unknown);
        assert_eq!(v.with_builtin(true), BuiltIn);
        let first = inventory(&[("sdl-2-11#hw=4142",1,2,Usb),("linux-event8-3",3,4,BuiltIn),
            ("linux-event9-4#hw=4344",5,6,Bluetooth)]);
        let reordered = inventory(&[("sdl-19-90#hw=4344",5,6,Bluetooth),("sdl-21-91#hw=4142",1,2,Usb),
            ("sdl-22-92",3,4,BuiltIn)]);
        assert_eq!([&first[2],&first[0],&first[1]], [&reordered[0],&reordered[1],&reordered[2]]);
        assert_ne!(first[0].device_id,first[2].device_id);
        let ambiguous = inventory(&[("sdl-1-1#hw=aa",1,2,Usb),("sdl-2-2#hw=aa",1,2,Usb),
            ("linux-event3-7",1,2,Unknown)]);
        assert_eq!(ambiguous[0].device_id,"sdl-1-1#hw=aa");
        assert_eq!(ambiguous[1].device_id,"sdl-2-2#hw=aa");
        assert_eq!(ambiguous[2],ConnectedPadIdentity{device_id:"linux-event3-7".into(),transport:Unknown});
    }
}

/// Live inventory of connected controllers used by launch routing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectedPadSummary {
    pub total: usize,
    pub xbox_enabled: usize,
    pub non_xbox_enabled: usize,
    /// Physical `(vendor_id, product_id)` pairs of enabled non-Xbox controllers.
    pub non_xbox_vid_pids: Vec<(u16, u16)>,
    /// SDL3 mapping strings for connected controllers (`SDL_GAMECONTROLLERCONFIG`).
    pub sdl_mappings: Vec<String>,
    /// Parallel to sdl_mappings. None marks conflicting classifications.
    pub sdl_mapping_families: Vec<Option<ControllerFamily>>,
    /// Exact opened-controller evidence, parallel to sdl_mappings.
    /// Empty only for older/other-backend inventories with no such evidence.
    pub sdl_mapping_evidence: Vec<SdlMappingEvidence>,
    pub sdl_active: bool,
}

impl ConnectedPadSummary {
    pub(crate) fn sdl_evidence_aligned(&self) -> bool {
        self.sdl_mapping_evidence.is_empty()
            || self.sdl_mapping_evidence.len() == self.sdl_mappings.len()
    }

    pub(crate) fn record_sdl_linux_mapping(
        &mut self, mapping: &str, family: ControllerFamily, evidence: &SdlMappingEvidence,
    ) {
        // The Linux builder starts from an empty summary and calls this once
        // for each opened controller. Exact duplicate lines still have to
        // agree on their own capability/family witnesses.
        debug_assert_eq!(self.sdl_mapping_families.len(), self.sdl_mappings.len());
        debug_assert_eq!(self.sdl_mapping_evidence.len(), self.sdl_mappings.len());
        if let Some(i) = self.sdl_mappings.iter().position(|known| known == mapping) {
            if self.sdl_mapping_families[i] != Some(family) {
                self.sdl_mapping_families[i] = None;
            }
            self.sdl_mapping_evidence[i].combine(evidence);
        } else {
            self.sdl_mappings.push(mapping.to_owned());
            self.sdl_mapping_families.push(Some(family));
            self.sdl_mapping_evidence.push(evidence.clone());
        }
    }

    /// Whether this launch needs Aurora's controller translation (either a
    /// non-Xbox enabled pad is connected, a custom layout is selected, or
    /// Steam Input was explicitly forced on for the game).
    pub fn needs_translation(
        &self,
        app_override: u8,
        families: &FamilyToggles,
        has_custom_binding: bool,
    ) -> bool {
        if !resolve_steam_input(app_override, families).enabled {
            return false;
        }
        app_override == 1 || has_custom_binding || self.non_xbox_enabled > 0
    }
}

pub fn virtual_pad_available() -> bool {
    crate::vpad::is_available()
}

pub fn virtual_pad_backend() -> &'static str {
    crate::vpad::backend_name()
}

pub fn virtual_pad_hint() -> &'static str {
    crate::vpad::unavailable_hint()
}

/// Build a calibrated [`LauncherPadSample`] for the live launcher / Big Picture
/// input pipeline so configured stick deadzones and trigger thresholds apply
/// live (not only in UI inspection). Face buttons remain unswapped here because
/// Big Picture applies `bigpicture_swap_ab` at the UI/pad-reader layer.
#[allow(clippy::too_many_arguments)]
fn build_launcher_sample(
    id: u32,
    buttons: u16,
    misc: bool,
    raw_lx: f32,
    raw_ly: f32,
    raw_rx: f32,
    raw_ry: f32,
    raw_lt: f32,
    raw_rt: f32,
    touchpads: [TouchpadFinger; 2],
    cal: &PadCalibration,
) -> LauncherPadSample {
    let c = cal.clamped();
    let (lx, ly) = shm::apply_stick_f32(raw_lx, raw_ly, c.left_deadzone);
    let (rx, ry) = shm::apply_stick_f32(raw_rx, raw_ry, c.right_deadzone);
    let lt = shm::apply_trigger_f32(raw_lt, c.trigger_threshold);
    let rt = shm::apply_trigger_f32(raw_rt, c.trigger_threshold);
    LauncherPadSample {
        id,
        glyph_family: None,
        fallback_quicktest: None,
        buttons,
        misc,
        lx,
        ly,
        rx,
        ry,
        lt,
        rt,
        touchpads,
    }
}

fn sanitize_gyro(raw: [f32; 3]) -> [f32; 3] {
    [
        if raw[0].is_finite() { raw[0] } else { 0.0 },
        if raw[1].is_finite() { raw[1] } else { 0.0 },
        if raw[2].is_finite() { raw[2] } else { 0.0 },
    ]
}

/// Build a [`LiveInput`] from raw normalized axes + XInput buttons and apply [`PadCalibration`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_live_input(
    buttons: u16,
    misc: bool,
    touchpad: bool,
    paddles: [bool; 4],
    raw_lx: f32,
    raw_ly: f32,
    raw_rx: f32,
    raw_ry: f32,
    raw_lt: f32,
    raw_rt: f32,
    accel: [f32; 3],
    gyro: [f32; 3],
    has_motion: bool,
    cal: &PadCalibration,
) -> LiveInput {
    let c = cal.clamped();
    let raw_buttons = buttons;
    let buttons = if c.nintendo_layout { shm::swap_nintendo_buttons(buttons) } else { buttons };
    let (lx, ly) = shm::apply_stick_f32(raw_lx, raw_ly, c.left_deadzone);
    let (rx, ry) = shm::apply_stick_f32(raw_rx, raw_ry, c.right_deadzone);
    let lt = shm::apply_trigger_f32(raw_lt, c.trigger_threshold);
    let rt = shm::apply_trigger_f32(raw_rt, c.trigger_threshold);
    let (has_motion, accel, gyro, raw_gyro) = if c.gyro_enabled && has_motion {
        let raw_gyro = sanitize_gyro(gyro);
        (
            true,
            accel,
            [
                raw_gyro[0] * c.gyro_sensitivity,
                raw_gyro[1] * c.gyro_sensitivity,
                raw_gyro[2] * c.gyro_sensitivity,
            ],
            raw_gyro,
        )
    } else {
        (false, [0.0; 3], [0.0; 3], [0.0; 3])
    };
    LiveInput {
        raw_buttons,
        buttons,
        misc,
        touchpad,
        paddles,
        lx,
        ly,
        rx,
        ry,
        raw_lx: raw_lx.clamp(-1.0, 1.0),
        raw_ly: raw_ly.clamp(-1.0, 1.0),
        raw_rx: raw_rx.clamp(-1.0, 1.0),
        raw_ry: raw_ry.clamp(-1.0, 1.0),
        lt,
        rt,
        raw_lt: raw_lt.clamp(0.0, 1.0),
        raw_rt: raw_rt.clamp(0.0, 1.0),
        has_motion,
        accel,
        gyro,
        raw_gyro,
        raw_gyro_report: None,
        transport_origin: None,
        sdl_odin_source: None,
        local_buttons: None,
        fallback_quicktest: None,
        pad_test: Default::default(),
    }
}

// ------------------------------------------------------------ Runtime Ergonomics, Gyro Bias & Slot Order

const ERGONOMICS_FILENAME: &str = "controller_ergonomics.json";
const CONTROLLER_SLOTS_FILENAME: &str = "controller_slots.json";
const CONTROLLER_SLOTS_SCHEMA_VERSION: u32 = 1;

fn load_ergonomics_from_path(path: &std::path::Path) -> haptics::ControllerErgonomicsProfile {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return haptics::ControllerErgonomicsProfile::default();
    };
    if !meta.file_type().is_file() || meta.len() > 128 * 1024 {
        return haptics::ControllerErgonomicsProfile::default();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| haptics::ControllerErgonomicsProfile::from_json(&raw).ok())
        .unwrap_or_default()
}

fn ergonomics_lock() -> &'static Mutex<haptics::ControllerErgonomicsProfile> {
    static STORE: OnceLock<Mutex<haptics::ControllerErgonomicsProfile>> = OnceLock::new();
    STORE.get_or_init(|| {
        let path = crate::store::config_dir().join(ERGONOMICS_FILENAME);
        Mutex::new(load_ergonomics_from_path(&path))
    })
}

/// Snapshot the active global controller ergonomics profile (rumble, UI haptics,
/// stick curves, dual-stage triggers).
pub fn ergonomics() -> haptics::ControllerErgonomicsProfile {
    ergonomics_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clamped()
}

/// Push an updated ergonomics profile into the live controller runtime immediately.
pub fn reload_ergonomics(profile: haptics::ControllerErgonomicsProfile) {
    let next = profile.clamped();
    let mut current = ergonomics_lock().lock().unwrap_or_else(|e| e.into_inner());
    if current.rumble.test_motors(true) != next.rumble.test_motors(true) {
        haptics::diagnostic_gain_changed();
    }
    if current.rumble.test_motors(true) != (0,0) && next.rumble.test_motors(true) == (0,0) {
        haptics::game_rumble_off();
    }
    if current.rumble.ui_haptics != haptics::HapticUiStrength::Off
        && next.rumble.ui_haptics == haptics::HapticUiStrength::Off
    {
        retire_ui_haptics();
    }
    *current = next;
}

/// Whether global UI haptics (OSK hover/click/long-press pulses) are currently enabled.
pub fn ui_haptics_enabled() -> bool {
    ergonomics().rumble.ui_haptics != haptics::HapticUiStrength::Off
}

/// Scale raw low/high rumble motor magnitudes according to global [`haptics::RumbleConfig`]
/// and per-controller `pad_rumble_enabled`, short-circuiting cleanly at `0%`.
pub fn scale_rumble_motors(
    rumble: haptics::RumbleConfig,
    pad_rumble_enabled: bool,
    low: u16,
    high: u16,
) -> (u16, u16) {
    let cfg = rumble.clamped();
    if !pad_rumble_enabled || !cfg.enabled || cfg.intensity_pct == 0 {
        return (0, 0);
    }
    (cfg.scale_motor(low), cfg.scale_motor(high))
}

fn scale_haptic_pulse(
    pulse: (u16, u16, u32),
    ui_haptics: haptics::HapticUiStrength,
) -> Option<(u16, u16, u32)> {
    let gain = ui_haptics.gain();
    if gain <= 0.0 {
        return None;
    }
    let scale = |v: u16| (f32::from(v) * gain).round().clamp(0.0, f32::from(u16::MAX)) as u16;
    Some((scale(pulse.0), scale(pulse.1), pulse.2))
}

/// All reads on the default (unbound) polling path avoid locking, disk I/O,
/// allocations and walking the per-game map after the initial snapshot.
struct RuntimePaddles {
    cfg: Mutex<reorder::PaddleConfig>,
    any_bound: std::sync::atomic::AtomicBool,
}

impl RuntimePaddles {
    fn has_bindings(cfg: &reorder::PaddleConfig) -> bool {
        !cfg.global.is_all_unbound() || cfg.per_game.values().any(|m| !m.is_all_unbound())
    }

    fn new(cfg: reorder::PaddleConfig) -> Self {
        Self { any_bound: Self::has_bindings(&cfg).into(), cfg: Mutex::new(cfg) }
    }

    fn publish(&self, cfg: reorder::PaddleConfig) {
        let any = Self::has_bindings(&cfg);
        let mut guard = self.cfg.lock().unwrap_or_else(|e| e.into_inner());
        *guard = cfg;
        self.any_bound.store(any, std::sync::atomic::Ordering::Release);
    }

    fn save_and_publish(&self, path: &std::path::Path, cfg: reorder::PaddleConfig) -> std::io::Result<()> {
        reorder::save_paddle_config(path, &cfg)?;
        self.publish(cfg);
        Ok(())
    }

    fn effective_mapping(&self, app_id: AppId) -> Option<reorder::PaddleMapping> {
        if !self.any_bound.load(std::sync::atomic::Ordering::Acquire) { return None; }
        self.cfg.lock().unwrap_or_else(|e| e.into_inner()).effective_mapping(app_id)
    }
}

const PADDLE_CONFIG_FILE: &str = "paddle_config.json";

static RUNTIME_PADDLES: OnceLock<RuntimePaddles> = OnceLock::new();

fn runtime_paddles() -> &'static RuntimePaddles {
    RUNTIME_PADDLES.get_or_init(|| RuntimePaddles::new(reorder::load_paddle_config(
        &crate::store::config_dir().join(PADDLE_CONFIG_FILE),
    )))
}

/// Existing resolved reorder config for a current app/slot. Never initialize
/// or read storage on UI readback; caller supplies the independently observed
/// action-set/physical-device gate and applies the existing extended/R5 gates.
pub(crate) fn cached_reorder_mask(app: u32, slot: usize) -> Option<u16> {
    if app == 0 || app != active_game_app_id() { return None; }
    let paddle = *reorder::Paddle::ALL.get(slot)?;
    let cfg = RUNTIME_PADDLES.get()?.cfg.try_lock().ok()?;
    let bit = cfg.effective_mapping(app).map_or(0, |map| map.get(paddle).xinput_bit());
    drop(cfg);
    (app == active_game_app_id()).then_some(bit)
}

/// Snapshot only the already-loaded global and one explicit app override.
/// A missing cache/contended lock is unknown, not an unbound mapping.
pub fn cached_paddle_pair(app: u32) -> Option<(reorder::PaddleMapping, Option<reorder::PaddleMapping>)> {
    if app != 0 && app != active_game_app_id() { return None; }
    let cfg = RUNTIME_PADDLES.get()?.cfg.try_lock().ok()?;
    let pair = (cfg.global, (app != 0).then(|| cfg.per_game.get(&app).copied()).flatten());
    drop(cfg);
    (app == 0 || app == active_game_app_id()).then_some(pair)
}

/// A cheap UI snapshot; opening a detail page need not clone all per-game settings.
pub fn global_paddle_mapping() -> reorder::PaddleMapping {
    runtime_paddles().effective_mapping(0).unwrap_or_default()
}

/// Read the full private profile for editing. Pollers only copy a resolved four-button mapping.
pub fn paddle_config() -> reorder::PaddleConfig {
    runtime_paddles().cfg.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Save before publishing. A failure leaves both the previous mapping and file intact.
pub fn reload_paddle_config(cfg: reorder::PaddleConfig) -> std::io::Result<()> {
    static WRITER: Mutex<()> = Mutex::new(());
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    runtime_paddles().save_and_publish(&crate::store::config_dir().join(PADDLE_CONFIG_FILE), cfg)
}

#[inline]
fn apply_configured_paddles(
    mapping: Option<reorder::PaddleMapping>, buttons: u16, paddles: [bool; 4],
) -> u16 {
    mapping.map_or(buttons, |m| m.apply_to_buttons(buttons, paddles))
}

fn gyro_config_lock() -> &'static Mutex<gyro::GyroConfig> {
    static CONFIG: OnceLock<Mutex<gyro::GyroConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| Mutex::new(gyro::load_config(&crate::store::config_dir().join("gyro_config.json"))))
}

/// The shared, bounded gyro mapping; independent of the controller's motion-enable switch.
pub fn gyro_config() -> gyro::GyroConfig {
    *gyro_config_lock().lock().unwrap_or_else(|e| e.into_inner())
}

/// Atomically replace the Aurora-private configuration, then publish it to the pollers.
pub fn reload_gyro_config(cfg: gyro::GyroConfig) -> std::io::Result<()> {
    // Serialize writers without holding the pollers' snapshot lock across disk I/O.
    static SAVING: Mutex<()> = Mutex::new(());
    let _writing = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = cfg.clamped();
    let active = gyro_config_lock();
    if !cfg.behavior.is_enabled() {
        *active.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
    }
    gyro::save_config(&crate::store::config_dir().join("gyro_config.json"), cfg)?;
    *active.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
    Ok(())
}

/// Subtract calibrated [`gyro::GyroBias`] from raw SDL3 `SENSOR_GYRO` readings.
pub fn apply_gyro_bias(raw_gyro: [f32; 3], bias: gyro::GyroBias) -> [f32; 3] {
    if !bias.calibrated {
        return [
            if raw_gyro[0].is_finite() { raw_gyro[0] } else { 0.0 },
            if raw_gyro[1].is_finite() { raw_gyro[1] } else { 0.0 },
            if raw_gyro[2].is_finite() { raw_gyro[2] } else { 0.0 },
        ];
    }
    bias.apply(raw_gyro)
}

/// Persisted P1–P4 controller slot preference (`controller_slots.json`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PersistedSlotOrder {
    pub schema_version: u32,
    pub preferred_order: Vec<reorder::PhysicalDeviceKey>,
}

impl Default for PersistedSlotOrder {
    fn default() -> Self {
        Self {
            schema_version: CONTROLLER_SLOTS_SCHEMA_VERSION,
            preferred_order: Vec::new(),
        }
    }
}

fn load_slot_order_from_path(path: &std::path::Path) -> Vec<reorder::PhysicalDeviceKey> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() || meta.len() > 64 * 1024 {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedSlotOrder>(&raw).ok())
        .filter(|doc| doc.schema_version == CONTROLLER_SLOTS_SCHEMA_VERSION)
        .map(|doc| doc.preferred_order)
        .unwrap_or_default()
}

fn save_slot_order_to_path(
    path: &std::path::Path,
    order: &[reorder::PhysicalDeviceKey],
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let doc = PersistedSlotOrder {
        schema_version: CONTROLLER_SLOTS_SCHEMA_VERSION,
        preferred_order: order.to_vec(),
    };
    let json = serde_json::to_string_pretty(&doc)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

fn slot_order_lock() -> &'static Mutex<Vec<reorder::PhysicalDeviceKey>> {
    static STORE: OnceLock<Mutex<Vec<reorder::PhysicalDeviceKey>>> = OnceLock::new();
    STORE.get_or_init(|| {
        let path = crate::store::config_dir().join(CONTROLLER_SLOTS_FILENAME);
        Mutex::new(load_slot_order_from_path(&path))
    })
}

/// Snapshot the persisted P1–P4 controller slot preference order.
pub fn slot_order() -> Vec<reorder::PhysicalDeviceKey> {
    slot_order_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Update the in-memory P1–P4 slot preference order immediately.
pub fn reload_slot_order(order: Vec<reorder::PhysicalDeviceKey>) {
    *slot_order_lock().lock().unwrap_or_else(|e| e.into_inner()) = order;
}

/// Atomically persist the P1–P4 controller slot order to `controller_slots.json`
/// and push it into the live controller runtime immediately.
pub fn save_slot_order(order: &[reorder::PhysicalDeviceKey]) -> std::io::Result<()> {
    let path = crate::store::config_dir().join(CONTROLLER_SLOTS_FILENAME);
    save_slot_order_to_path(&path, order)?;
    reload_slot_order(order.to_vec());
    Ok(())
}

/// Compute the deterministic sort rank of a live controller against `preferred` P1–P4 keys.
/// Matches exact `(vid, pid, conn_id, name)` first, then hardware `(vid, pid, name)`,
/// then `(vid, pid)` prefix so P1/P2 swaps survive SDL connection-ID churn across restarts.
pub fn slot_order_rank(
    preferred: &[reorder::PhysicalDeviceKey],
    vendor: u16,
    product: u16,
    conn_id: &str,
    name: &str,
) -> usize {
    slot_order_rank_for_live(preferred, vendor, product, conn_id, name, true)
}

fn live_slot_models(
    models: impl IntoIterator<Item = (u16, u16)>,
) -> BTreeMap<(u16, u16), usize> {
    let mut counts = BTreeMap::new();
    for model in models {
        *counts.entry(model).or_default() += 1;
    }
    counts
}

/// Remember the same observed conflicts for each production backend and the
/// settings inventory. No real device is queried here; only the caller's
/// existing discovery rows participate.
pub fn observe_slot_identity_conflicts(discovered: &[reorder::DiscoveredDevice]) -> reorder::IdentityConflicts {
    static CONFLICTS: OnceLock<Mutex<reorder::IdentityConflicts>> = OnceLock::new();
    let mut current = CONFLICTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    current.observe(discovered);
    current.clone()
}

fn live_slot_inventory(
    rows: impl IntoIterator<Item = (u16, u16, String, String)>,
    source: reorder::InputSourceKind,
) -> Vec<reorder::DiscoveredDevice> {
    rows.into_iter().enumerate().map(|(index, (vendor_id, product_id, id, name))| {
        let physical_key = reorder::PhysicalDeviceKey::from_hardware(vendor_id, product_id, Some(&id), &name);
        let transport = reorder::TransportKind::classify(&name, Some(&id), ConnectionKind::Unknown);
        reorder::DiscoveredDevice {
            stream_id: (index as u32).saturating_add(1), physical_key, name, vendor_id, product_id,
            transport, source, device_path: Some(id),
        }
    }).collect()
}

fn slot_order_rank_for_inventory(
    preferred: &[reorder::PhysicalDeviceKey], vendor: u16, product: u16,
    conn_id: &str, name: &str, model_is_unique: bool, conflicts: &reorder::IdentityConflicts,
) -> usize {
    let exact = reorder::PhysicalDeviceKey::from_hardware(vendor, product, Some(conn_id), name);
    if conflicts.blocks(&exact) { return usize::MAX; }
    slot_order_rank_for_live(preferred, vendor, product, conn_id, name, model_is_unique)
}

fn slot_order_rank_for_live(
    preferred: &[reorder::PhysicalDeviceKey],
    vendor: u16,
    product: u16,
    conn_id: &str,
    name: &str,
    model_is_unique: bool,
) -> usize {
    if preferred.is_empty() {
        return usize::MAX;
    }
    let exact = reorder::PhysicalDeviceKey::from_hardware(vendor, product, Some(conn_id), name);
    if let Some(pos) = preferred.iter().position(|k| k == &exact) {
        return pos;
    }
    // Two concurrently observed twins cannot both consume a single historical
    // model preference. A live exact hardware/connection match still wins.
    if !model_is_unique {
        return usize::MAX;
    }
    let by_name = reorder::PhysicalDeviceKey::from_hardware(vendor, product, None, name);
    if let Some(pos) = preferred.iter().position(|k| k == &by_name) {
        return pos;
    }
    if vendor != 0 || product != 0 {
        let prefix = format!("{vendor:04x}:{product:04x}:");
        // Keep legacy bindings for a unique model, never guess between two identical pads.
        let mut matches = preferred.iter().enumerate().filter(|(_, k)| k.as_str().starts_with(&prefix));
        if let Some((pos, binding)) = matches.next() && matches.next().is_none() {
            // Only historical names and transient connection IDs lack contrary hardware evidence.
            // An explicit #hw token is stored losslessly as hex, never as an SDL generation.
            let id = binding.as_str().strip_prefix(&prefix).unwrap_or_default();
            if id == "unnamed" || ["name:", "id:sdl-", "id:linux-event", "id:xinput-"].iter().any(|tag| id.starts_with(*tag)) {
                return pos;
            }
        }
    }
    usize::MAX
}

// Encode the hardware token losslessly so separators or a malicious device label cannot
// inject identity delimiters. Generation stays in the full ID used for commands.
fn with_hardware_token(id: String, hardware: Option<&str>) -> String {
    use std::fmt::Write;
    let Some(hardware) = hardware.map(str::trim).filter(|s| !s.is_empty() && s.len() <= 256) else { return id; };
    let mut key = id;
    key.push_str("#hw=");
    for byte in hardware.bytes() { let _ = write!(key, "{byte:02x}"); }
    key
}

/// Response shared by the calibrated axes and their physical ring commands.
/// Each consumer normalizes it with the same curve rules.
fn configured_stick_response(
    cal_deadzone: f32,
    stick_cfg: haptics::StickCurveConfig,
    game_deadzone: Option<f32>,
) -> haptics::StickCurveConfig {
    let clamped = stick_cfg.clamped();
    let inner_deadzone = match game_deadzone {
        Some(gd) => gd.clamp(0.0, haptics::STICK_INNER_DEADZONE_MAX),
        None => cal_deadzone.max(clamped.inner_deadzone),
    };
    haptics::StickCurveConfig {
        inner_deadzone,
        outer_deadzone: clamped.outer_deadzone,
        anti_deadzone: clamped.anti_deadzone,
        curve: clamped.curve,
    }
}

/// Shape a raw normalized stick vector `(raw_x, raw_y)` with radial deadzone and
/// [`haptics::StickResponseCurve`], honoring per-game `stick_deadzone_pct` when active.
fn apply_stick_ergonomics(
    raw_x: f32,
    raw_y: f32,
    cal_deadzone: f32,
    stick_cfg: haptics::StickCurveConfig,
    game_deadzone: Option<f32>,
) -> (f32, f32) {
    let eff = configured_stick_response(cal_deadzone, stick_cfg, game_deadzone);
    haptics::apply_stick_curve(raw_x, raw_y, &eff)
}

/// Shape a raw normalized trigger pull (`0.0..=1.0`) with calibration threshold,
/// [`haptics::DualStageTriggerConfig`] soft/full pull thresholds, and optional per-game
/// [`crate::input_config::TriggerCurvePreset`].
fn apply_trigger_ergonomics(
    raw: f32,
    cal_threshold: f32,
    trig: haptics::DualStageTriggerConfig,
    game_curve: Option<crate::input_config::TriggerCurvePreset>,
) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0.0;
    }
    let raw = raw.clamp(0.0, 1.0);
    let cfg = trig.clamped();
    let floor = cal_threshold.clamp(0.0, 0.50);
    if raw <= floor {
        return 0.0;
    }
    let ceiling = cfg.full_pull_threshold.max(floor + 0.05);
    if raw >= ceiling {
        return 1.0;
    }
    let t = ((raw - floor) / (ceiling - floor)).clamp(0.0, 1.0);
    let shaped = match game_curve.unwrap_or(crate::input_config::TriggerCurvePreset::Linear) {
        crate::input_config::TriggerCurvePreset::Inherit | crate::input_config::TriggerCurvePreset::Linear => t,
        crate::input_config::TriggerCurvePreset::Relaxed => t.powf(1.5),
        crate::input_config::TriggerCurvePreset::Aggressive => t.powf(0.65),
        crate::input_config::TriggerCurvePreset::HairTrigger => {
            if raw >= cfg.soft_pull_threshold { 1.0 } else { t }
        }
    };
    shaped.clamp(0.0, 1.0)
}

/// Explicit analog saturation endpoints are percentages of physical trigger
/// travel. Keep the calibrated neutral floor, existing response curve and
/// digital stage thresholds independent. An impossible overlap with the
/// current physical calibration is unavailable (zero), never a synthetic press.
fn scoped_trigger_analog(raw: i16, legacy: u8, cal_floor: f32,
    config: haptics::DualStageTriggerConfig, curve: Option<crate::input_config::TriggerCurvePreset>,
    options: NativeTriggerOptions) -> u8 {
    if !options.valid() || !cal_floor.is_finite() { return 0; }
    if options.start_pct.is_none() && options.end_pct.is_none() { return legacy; }
    let cfg=config.clamped();
    let Some((start,end))=NativeTriggerRange::from_readback(cal_floor,cfg.full_pull_threshold)
        .and_then(|range|range.effective(options)) else{return 0;};
    let value=f32::from(raw.max(0))/32767.0;
    if value<=start {return 0;}
    if value>=end {return 255;}
    let t=(value-start)/(end-start);
    use crate::input_config::TriggerCurvePreset::*;
    let shaped=match curve.unwrap_or(Linear) {
        Inherit|Linear=>t, Relaxed=>t.powf(1.5), Aggressive=>t.powf(0.65),
        HairTrigger=>if value>=cfg.soft_pull_threshold {1.0}else{t},
    };
    (shaped.clamp(0.0,1.0)*255.0).round() as u8
}
#[cfg(test)]
#[test]
fn w52_scoped_trigger_analog_range_keeps_default_and_digital_projection_independent() {
    let config=haptics::DualStageTriggerConfig::default();
    let raw=|v:f32|(v*32767.0).round() as i16;
    let default=NativeTriggerOptions::default();
    assert_eq!(scoped_trigger_analog(raw(0.5),77,0.1,config,None,default),77);
    let options=NativeTriggerOptions{start_pct:Some(20),end_pct:Some(80),..default};
    let project=|v|scoped_trigger_analog(raw(v),77,0.1,config,None,options);
    assert_eq!((project(0.1),project(0.5),project(0.95)),(0,128,255));
    let blocked=NativeTriggerOptions{start_pct:Some(0),end_pct:Some(20),..default};
    assert_eq!(scoped_trigger_analog(raw(0.9),77,0.4,config,None,blocked),0);
    let dedicated=NativeTriggerOptions{output:NativeTriggerOutput::Off,..default};
    let mut gate=trigger_stages::TriggerStages::default();
    gate.sample([0;2],[config;2],0.1,true);
    let output=gate.sample([32767;2],[config;2],0.1,false);
    assert!(output.outputs[0].full_active && output.outputs[1].full_active);
    // Analog mode does not modify either digital configuration.
    assert_eq!(scoped_trigger_analog(32767,255,0.1,config,None,dedicated),255);
    let mut pad=crate::vpad::VirtualPadState{lt:0,rt:103,..Default::default()};
    NativeProjection{full_lt:true,..Default::default()}.apply(&mut pad);
    assert_eq!((pad.lt,pad.rt),(255,103));
}

/// Carry physical samples separately from game-output samples. Gyro triggers and
/// controller diagnostics still observe the real paddle state even when remaps are off.
#[derive(Clone, Copy)]
struct PaddleSample {
    physical: [bool; 4],
    effective: [bool; 4],
}
impl From<[bool; 4]> for PaddleSample {
    fn from(physical: [bool; 4]) -> Self {
        Self { physical, effective: physical }
    }
}
impl PaddleSample {
    fn gated(gate: &mut action_layers::ExtendedButtonsGate,
        cfg: Option<&crate::input_config::GameControllerRuntimeConfig>, physical: [bool; 4],
    ) -> Self {
        Self { physical, effective: gate.sample(cfg.is_none_or(|g| g.extended_buttons_enabled), physical) }
    }
}
fn runtime_configured_paddles(
    cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    mapping: Option<reorder::PaddleMapping>, buttons: u16, mut paddles: [bool; 4],
) -> u16 {
    if let Some(g) = cfg {
        if !g.extended_buttons_enabled { return buttons; }
        // Every configured program owns only its own physical source, even
        // during delay or an unbound primary. Other legacy/reorder inputs live.
        paddles = rear_programs(Some(g)).unowned(paddles);
    }
    apply_configured_paddles(mapping, buttons, paddles)
}

/// Only consume the identity-bound snapshot supplied by the existing foreground gate.
fn rear_programs(cfg: Option<&GameControllerRuntimeConfig>) -> action_layers::RearPrograms {
    cfg.map(GameControllerRuntimeConfig::active_rear_programs).unwrap_or_default()
}

/// Read one gated paddle sample per SDL tick for both virtual pad and UI monitor.
fn rear_sample(
    state: &mut action_layers::RearRuntime,
    app: u32,
    cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    paddles: [bool; 4],
    buttons: u16,
) -> action_layers::RearFrame {
    static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();
    let elapsed = CLOCK
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64;
    state.tick(app, cfg.map_or(0, |g| g.active_action_set), rear_programs(cfg),
        paddles, buttons, elapsed)
}

// Direct single-key compatibility fixtures exercise the same activator used
// by each member of the rear bank.
#[cfg(test)]
fn r5_sample_at(
    state: &mut action_layers::R5Runtime,
    app: u32,
    cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    paddles: [bool; 4],
    buttons: u16,
    elapsed: u64,
) -> u16 {
    state.tick(
        app,
        cfg.map_or(0, |g| g.active_action_set),
        cfg.and_then(|g| g.active_r5_program()),
        paddles[2],
        buttons,
        elapsed,
    )
}

/// Build a live [`LiveInput`] applying calibration, ergonomics stick curves & dual-stage
/// triggers, calibrated gyro bias subtraction, and per-game back-paddle remapping.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_live_input_runtime(
    buttons: u16, misc: bool, touchpad: bool, paddles: impl Into<PaddleSample>,
    raw_lx: f32, raw_ly: f32, raw_rx: f32, raw_ry: f32, raw_lt: f32, raw_rt: f32,
    accel: [f32; 3], gyro: [f32; 3], has_motion: bool, cal: &PadCalibration,
    ergo: &haptics::ControllerErgonomicsProfile, bias: gyro::GyroBias,
    game_cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    paddle_mapping: Option<reorder::PaddleMapping>,
) -> LiveInput {
    build_live_input_runtime_with_deadzone(buttons, misc, touchpad, paddles,
        raw_lx, raw_ly, raw_rx, raw_ry, raw_lt, raw_rt, accel, gyro, has_motion,
        cal, ergo, bias, game_cfg, (game_cfg.map(crate::input_config::GameControllerRuntimeConfig::stick_deadzone_f32),game_cfg.and_then(|g|g.effective_trigger_curve(false))),
        paddle_mapping)
}

#[allow(clippy::too_many_arguments)]
fn build_live_input_runtime_with_deadzone(
    buttons: u16,
    misc: bool,
    touchpad: bool,
    paddles: impl Into<PaddleSample>,
    raw_lx: f32,
    raw_ly: f32,
    raw_rx: f32,
    raw_ry: f32,
    raw_lt: f32,
    raw_rt: f32,
    accel: [f32; 3],
    gyro: [f32; 3],
    has_motion: bool,
    cal: &PadCalibration,
    ergo: &haptics::ControllerErgonomicsProfile,
    bias: gyro::GyroBias,
    game_cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    (game_dz,game_trig): (Option<f32>,Option<crate::input_config::TriggerCurvePreset>),
    paddle_mapping: Option<reorder::PaddleMapping>,
) -> LiveInput {
    let c = cal.clamped();
    let raw_buttons = buttons;
    let sample = paddles.into();
    let paddles = sample.physical;
    let effective = sample.effective;
    let paddle_mask = game_cfg.map_or(0, |g| g.legacy_paddle_mask(rear_programs(Some(g)).unowned(effective)));
    let mapped_buttons =
        (if c.nintendo_layout { shm::swap_nintendo_buttons(buttons) } else { buttons }) | paddle_mask;
    let mapped_buttons = runtime_configured_paddles(game_cfg, paddle_mapping, mapped_buttons, effective);
    let (lx, ly) = apply_stick_ergonomics(raw_lx, raw_ly, c.left_deadzone, ergo.left_stick, game_dz);
    let (rx, ry) = apply_stick_ergonomics(raw_rx, raw_ry, c.right_deadzone, ergo.right_stick, game_dz);
    let lt = apply_trigger_ergonomics(raw_lt, c.trigger_threshold, ergo.left_trigger, game_trig);
    let rt = apply_trigger_ergonomics(raw_rt, c.trigger_threshold, ergo.right_trigger, game_trig);
    let (has_motion, accel, gyro, raw_gyro) = if c.gyro_enabled && has_motion {
        let raw_gyro = sanitize_gyro(gyro);
        let unbiased = apply_gyro_bias(raw_gyro, bias);
        (
            true,
            accel,
            [
                unbiased[0] * c.gyro_sensitivity,
                unbiased[1] * c.gyro_sensitivity,
                unbiased[2] * c.gyro_sensitivity,
            ],
            raw_gyro,
        )
    } else {
        (false, [0.0; 3], [0.0; 3], [0.0; 3])
    };
    LiveInput {
        raw_buttons,
        buttons: mapped_buttons,
        misc,
        touchpad,
        paddles,
        lx,
        ly,
        rx,
        ry,
        raw_lx: raw_lx.clamp(-1.0, 1.0),
        raw_ly: raw_ly.clamp(-1.0, 1.0),
        raw_rx: raw_rx.clamp(-1.0, 1.0),
        raw_ry: raw_ry.clamp(-1.0, 1.0),
        lt,
        rt,
        raw_lt: raw_lt.clamp(0.0, 1.0),
        raw_rt: raw_rt.clamp(0.0, 1.0),
        has_motion,
        accel,
        gyro,
        raw_gyro,
        raw_gyro_report: None,
        transport_origin: None,
        sdl_odin_source: None,
        local_buttons: None,
        fallback_quicktest: None,
        pad_test: Default::default(),
    }
}

/// Receipt describes the actual output operation, not a game/native ACK.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GyroOutputReceipt {
    #[default]
    Unavailable,
    Idle,
    VirtualPadWritten,
    TargetRelativeWritten,
}

/// Different real output boundaries; neither says the game consumed a sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GyroWriteKind {
    VirtualPadWritten,
    TargetRelativeEnqueued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GyroLastWrite {
    pub sequence: u64,
    pub kind: GyroWriteKind,
    pub written_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GyroOutputReadback {
    pub current: GyroOutputReceipt,
    pub last_write: Option<GyroLastWrite>,
}

/// Non-blocking weak witness for the exact live gyro layer/epoch admitted by
/// the producer. `None` preserves non-layered, legacy sole-device and managed
/// paths; `Some` must return `true` at enqueue, wire send/flush, and positive ACK.
pub type GyroLayerWitness = Arc<dyn Fn() -> bool + Send + Sync>;

/// Nonblocking observation of one compositor request in the current lease.
/// The worker sends a monotonic time only after a valid target-bound ACK.
pub struct GyroRelativePending {
    deadline: std::time::Instant,
    proof: std::sync::mpsc::Receiver<Option<std::time::Instant>>,
    gate: Arc<std::sync::atomic::AtomicBool>,
    layer_current: Option<GyroLayerWitness>,
}

enum RelativeProof {
    Waiting,
    Enqueued(std::time::Instant),
    Rejected,
}

impl GyroRelativePending {
    pub fn new(
        deadline: std::time::Instant,
        proof: std::sync::mpsc::Receiver<Option<std::time::Instant>>,
        gate: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self { Self { deadline, proof, gate, layer_current: None } }

    pub fn with_layer_witness(mut self, layer_current: Option<GyroLayerWitness>) -> Self {
        self.layer_current = layer_current;
        self
    }

    fn layer_allowed(&self) -> bool {
        self.layer_current.as_ref().is_none_or(|current| current())
    }

    fn poll(&self, now: std::time::Instant) -> RelativeProof {
        use std::sync::{atomic::Ordering, mpsc::TryRecvError};
        if !self.gate.load(Ordering::Acquire) || !self.layer_allowed() {
            return RelativeProof::Rejected;
        }
        match self.proof.try_recv() {
            Ok(Some(at))
                if at < self.deadline
                    && at <= now.max(std::time::Instant::now())
                    && self.gate.load(Ordering::Acquire)
                    && self.layer_allowed() => RelativeProof::Enqueued(at),
            Err(TryRecvError::Empty) if now < self.deadline => RelativeProof::Waiting,
            _ => RelativeProof::Rejected,
        }
    }

    fn abort(self) { self.gate.store(false, std::sync::atomic::Ordering::Release); }
}

/// Only the native compositor's target-bound write path may supply this sink.
/// It enqueues at most one bounded request and returns immediately; must not
/// reenter any pad lease or use a global mouse. A request alone is not an ACK.
pub type GyroTargetRelativeSink =
    Arc<dyn Fn(i32, i32, Option<GyroLayerWitness>) -> Option<GyroRelativePending> + Send + Sync>;

#[derive(Clone)]
struct GyroOutputTarget {
    epoch: u64,
    session: u64,
    app: model::AppId,
    device: u32,
    id: String,
    expires: std::time::Instant,
    relative: Option<GyroTargetRelativeSink>,
}
/// Actual sole sampled physical instance for virtual-pad or verified native
/// companion relative delivery. Not focus authority.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct GyroInputEndpoint {pub app:model::AppId,pub device_generation:u32,pub id:String}
#[derive(Default)]
struct GyroOutputState {
    generation: u64,
    endpoint: Option<(GyroInputEndpoint,std::time::Instant)>,
    target: Option<GyroOutputTarget>,
    receipt: GyroOutputReceipt,
    last_write: Option<GyroLastWrite>,
    last_sequence: u64,
    pending_relative: Option<GyroRelativePending>,
    native_read_gate: Option<NativeReadGate>,
    native_right: Option<NativeRightSample>,
}
impl GyroOutputState {
    fn clear(&mut self) {
        if let Some(pending) = self.pending_relative.take() { pending.abort(); }
        self.target = None;
        self.receipt = GyroOutputReceipt::Unavailable;
        self.last_write = None;
        self.native_right = None;
        self.native_read_gate = None;
        self.last_sequence = 0;
    }
    fn valid(&mut self, app:model::AppId, device:u32, id:&str, ready:bool)->Option<GyroOutputTarget> {
        let now=std::time::Instant::now();
        if ready && self.target.as_ref().is_some_and(|t|t.app==app && t.device==device && t.id==id && now<t.expires) {
            self.receipt=GyroOutputReceipt::Idle;
            self.target.clone()
        } else {
            // Retire the grant on source/foreground loss; renew cannot resurrect it.
            self.clear();
            None
        }
    }
    fn observe(&mut self, app:model::AppId,device:u32,id:&str,valid:bool){
        self.native_right = None; // each real producer iteration must replace its own observation
        if valid && app!=0 && device!=0 {self.endpoint=Some((GyroInputEndpoint{app,device_generation:device,id:id.to_owned()},std::time::Instant::now()));}
        else {self.endpoint=None;self.clear();}
    }
    fn readback(&self, epoch: u64, now: std::time::Instant) -> GyroOutputReadback {
        let current_endpoint = self.target.as_ref().is_some_and(|target| {
            target.epoch == epoch && target.expires > now
                && self.endpoint.as_ref().is_some_and(|(endpoint, sampled)| {
                    endpoint.app == target.app && endpoint.device_generation == target.device
                        && endpoint.id == target.id
                        && now.checked_duration_since(*sampled).is_some_and(|age|
                            age < std::time::Duration::from_millis(100))
                })
        });
        if current_endpoint {
            GyroOutputReadback { current: self.receipt, last_write: self.last_write }
        } else { GyroOutputReadback::default() }
    }

    fn record_write(&mut self, kind: GyroWriteKind, at: std::time::Instant) {
        if self.target.is_none() || self.last_write.is_some_and(|last| at < last.written_at) { return; }
        if let Some(sequence) = self.last_sequence.checked_add(1) {
            self.last_sequence = sequence;
            self.last_write = Some(GyroLastWrite { sequence, kind, written_at: at });
        }
    }

    fn settle_relative(&mut self, now: std::time::Instant, from_current_sample: bool) -> bool {
        match self.pending_relative.as_ref().map(|pending| pending.poll(now)) {
            Some(RelativeProof::Rejected) => { self.clear(); false }
            Some(RelativeProof::Enqueued(at)) => {
                self.pending_relative = None;
                self.record_write(GyroWriteKind::TargetRelativeEnqueued, at);
                if from_current_sample { self.receipt = GyroOutputReceipt::TargetRelativeWritten; }
                true
            }
            _ => true,
        }
    }

    fn cancel_pending_relative(&mut self) {
        if let Some(pending) = self.pending_relative.take() { pending.abort(); }
    }

    /// Shared foreground gate for the virtual-pad and existing native companion.
    /// Releasing the activation button cancels an in-flight request before
    /// its proof can be accepted, while retaining the still-valid focus lease.
    #[allow(clippy::too_many_arguments)]
    fn prepare_aim_scope(
        &mut self, aim: &mut gyro::AimStream,
        scope: &mut Option<(u64, u64, gyro::MotionClock)>,
        app: model::AppId, device: u32, id: &str, ready: bool,
        clock: Option<gyro::MotionClock>, fresh: bool,
        config: Option<gyro::GyroConfig>, trigger: gyro::GyroTriggerState,
    ) -> (Option<GyroOutputTarget>, bool) {
        self.observe(app, device, id, ready);
        let mut target = self.valid(app, device, id, ready);
        let active = config.filter(|cfg| cfg.behavior.is_enabled() && cfg.activation_active(trigger));
        let mut next = target.as_ref().and_then(|t| {
            active.and(clock).map(|c| (t.epoch, t.session, c))
        });
        let relative_active = active.is_some_and(|cfg| cfg.behavior == gyro::GyroBehavior::AsMouse);
        if *scope != next || next.is_none() {
            self.cancel_pending_relative();
            aim.retire_scope();
        } else if !relative_active {
            // Ordinary absolute-stick frames do not retire their live gate.
            self.cancel_pending_relative();
            aim.reset_motion();
        }
        // A proof from a previous sample is history only. Never wait under this lock.
        if target.is_some() && !self.settle_relative(std::time::Instant::now(), false) {
            target = None;
            next = None;
            self.endpoint = None;
            aim.retire_scope();
        }
        let scope_changed = *scope != next;
        if scope_changed { aim.retire_scope(); }
        // Releasing the gate retires the aim scope, not the foreground lease.
        // Reactivation must anchor on a fresh report, not a held stick reading
        // or a batch collected before the new activation was observed.
        *scope = if !scope_changed || next.is_none() || fresh { next } else { None };
        (target, !scope_changed && next.is_some())
    }

    /// Recheck at the write boundary even for the global-config fallback.
    /// Never leave a queued relative request alive after loss of the endpoint.
    fn revoke_aim_if_stale(
        &mut self, aim: &mut gyro::AimStream,
        scope: &mut Option<(u64, u64, gyro::MotionClock)>,
        context_current: bool, now: std::time::Instant,
    ) -> bool {
        if context_current && self.target.as_ref().is_none_or(|t| now < t.expires) {
            return false;
        }
        self.endpoint = None;
        self.clear();
        *scope = None;
        aim.retire_live();
        true
    }

    /// Only the compositor's current target sink may receive relative input.
    /// Do not accumulate, replay or integrate while a prior request is in flight.
    fn drive_relative(
        &mut self, aim: &mut gyro::AimStream, target: Option<&GyroOutputTarget>,
        current_scope: bool, trigger: gyro::GyroTriggerState,
        samples: impl Iterator<Item = gyro::TimedRate>,
        layer_current: Option<GyroLayerWitness>,
    ) -> bool {
        let sink = target.and_then(|t| t.relative.as_ref());
        if !current_scope || sink.is_none() || !aim.begin_relative(target.is_some(), trigger) {
            aim.reset_motion();
            return true;
        }
        if self.pending_relative.is_some() {
            aim.reset_motion();
            return true;
        }
        let rel = aim.relative_batch(samples, trigger);
        if rel.is_empty() { return true; }
        if layer_current.as_ref().is_some_and(|current| !current()) {
            aim.retire_live();
            self.endpoint = None;
            self.clear();
            return false;
        }
        // An enqueue without an ACK is not current output.
        let pending = sink.and_then(|send| send(rel.dx, rel.dy, layer_current.clone()));
        self.pending_relative = pending.map(|pending| pending.with_layer_witness(layer_current));
        if self.pending_relative.is_none() || !self.settle_relative(std::time::Instant::now(), true) {
            aim.retire_live();
            self.endpoint = None;
            self.clear();
            return false;
        }
        true
    }

    fn ack_virtual(&mut self) {
        self.receipt = GyroOutputReceipt::VirtualPadWritten;
        self.record_write(GyroWriteKind::VirtualPadWritten, std::time::Instant::now());
    }
}
/// An already verified InputPlumber companion owns its gamepad; only the
/// relative compositor path may use it, never an Aurora-generated second pad.
fn companion_relative_route(
    game_forwarding: bool, want_vpad: bool, family_enabled: bool, verified_bound: bool,
    config: Option<gyro::GyroConfig>,
) -> bool {
    game_forwarding && !want_vpad && family_enabled && verified_bound
        && config.is_some_and(|cfg| cfg.behavior == gyro::GyroBehavior::AsMouse)
}

// Last-moment source/owner fence applies equally to scoped mode and
// legacy sole-pad output. Do not let a missing scoped mode bypass it.
fn gyro_write_boundary_current(connected: bool, inspecting: bool, game_matches: bool, scoped_current: bool) -> bool {
    connected && !inspecting && game_matches && scoped_current
}

fn gyro_relative_samples<'a>(
    events: &'a [(u32, gyro::TimedRate, bool)], sdl_selected: bool, instance: u32,
    evdev: &'a [gyro::TimedRate], clock: Option<gyro::MotionClock>,
) -> impl Iterator<Item = gyro::TimedRate> + 'a {
    events.iter().filter_map(move |(id, sample, accepted)| {
        (sdl_selected && *id == instance && *accepted && Some(sample.clock) == clock).then_some(*sample)
    }).chain(evdev.iter().copied().filter(move |sample| !sdl_selected && Some(sample.clock) == clock))
}

fn gyro_output_state()-> &'static Mutex<GyroOutputState> {
    static STATE:OnceLock<Mutex<GyroOutputState>>=OnceLock::new();
    STATE.get_or_init(||Mutex::new(GyroOutputState::default()))
}

/// A live selected-device, same-foreground-session grant. Drop synchronously
/// revokes relative delivery; the host reader restores the unmodified actual
/// physical axes on its next sample. The focus owner must renew from current
/// compositor authority, not playing/AppID, a UI snapshot, or GET_TREE alone.
#[must_use]
pub struct GyroForegroundLease { epoch:u64, output:&'static Mutex<GyroOutputState> }
impl GyroForegroundLease {
    pub fn renew(&self)->bool {
        let mut state=self.output.lock().unwrap_or_else(|e|e.into_inner());
        let now=std::time::Instant::now();
        let endpoint_ok=state.target.as_ref().is_some_and(|t|state.endpoint.as_ref().is_some_and(|(e,when)|
            t.app==e.app && t.device==e.device_generation && t.id==e.id
            && when.elapsed()<std::time::Duration::from_millis(100)));
        if let Some(t)=state.target.as_mut() && t.epoch==self.epoch && t.expires>now
            && endpoint_ok && t.app==crate::input_config::active_game_app_id() {
            t.expires=now+std::time::Duration::from_millis(100);
            return true;
        }
        false
    }
    pub fn readback(&self) -> GyroOutputReadback {
        let state = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if state.target.as_ref().is_none_or(|target| target.app != crate::input_config::active_game_app_id()) {
            return GyroOutputReadback::default();
        }
        // No new observation or permission; only the exact existing lease's
        // sampled endpoint and output ACK may be read by its current owner.
        state.readback(self.epoch, std::time::Instant::now())
    }

    pub fn receipt(&self) -> GyroOutputReceipt { self.readback().current }

    /// History of the exact still-live lease, distinct from this sample's Idle.
    pub fn last_write(&self) -> Option<GyroLastWrite> { self.readback().last_write }
}
// Read-only native Steam Input, bound to the very same sampler and real
// compositor lease. A display proof or virtual-pad count cannot install it.
struct NativeReadGate {
    owner:u64, login:u64, pid:u32, born:u64, epoch:u64,
    current:std::sync::Arc<dyn Fn()->bool + Send + Sync>,
}
struct NativeRightSample {
    epoch:u64,device:u32,settings:(u64,u64),physical:[i16;2],axes:[i16;2],at:std::time::Instant,
    layer_current: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// Final projection of an already authenticated sample. The native IPC reader
/// must revalidate the exact layer witnessed by the producer, even if the
/// settings revision and the report's original 20ms lifetime have not changed.
fn native_right_sample_frame(
    sample: &NativeRightSample,
    settings: impl FnOnce() -> Option<(u64,u64)>,
    now: impl FnOnce() -> std::time::Instant,
    expires: std::time::Instant,
) -> Option<(u64,u32,[i16;2],[i16;2],u32)> {
    if !odin_gyro::analog_consumer::native_settings_match(sample.settings, settings())
        || sample.layer_current.as_ref().is_some_and(|current| !current()) { return None; }
    let now = now();
    if now >= expires { return None; }
    let left = std::time::Duration::from_millis(20).checked_sub(now.checked_duration_since(sample.at)?)?;
    let us = u32::try_from(left.as_micros()).ok()?;
    let axes = if sample.physical == [0,0] { sample.axes } else { sample.physical };
    (us > 0).then_some((sample.epoch,sample.device,sample.physical,axes,us))
}

#[cfg(test)]
#[path = "../../steamclient/src/native_right_wire.rs"]
mod native_layer_test_wire;

#[cfg(test)]
#[test]
fn native_right_sample_rechecks_exact_layer_before_wire_read_even_within_report_ttl() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use native_layer_test_wire as wire;
    let at = Instant::now();
    let expires = at + Duration::from_millis(100);
    let time = |ms| at + Duration::from_millis(ms);
    let stack = |layer: &str| vec![layer.to_owned()];
    let observed = Arc::new(Mutex::new(Some((1,stack("Aim")))));
    let witness = |epoch, name| crate::input_config::NativeRoute::synthetic_native_gyro_layer_witness(
        epoch,stack(name),Arc::clone(&observed));
    let sample = NativeRightSample {
        epoch:9, device:7, settings:(3,4), physical:[0,0], axes:[900,-700], at,
        layer_current:Some(witness(1,"Aim")),
    };
    let read = |sample: &NativeRightSample, ms, revision| {
        wire::selected([("right_joystick","joystick_move",1)].into_iter(), || {
            let response = wire::make_response(wire::READ,(9,7),||true,||
                native_right_sample_frame(sample,||revision,||time(ms),expires))?;
            Some(wire::Axes::decode(&response,(9,7),Duration::ZERO)?.output)
        })
    };
    assert_eq!(read(&sample,1,Some((3,4))),Some([900,-700]));
    *observed.lock().unwrap()=Some((1,stack("Aim"))); // same-layer heartbeat retains proof
    assert_eq!(read(&sample,2,Some((3,4))),Some([900,-700]));
    {
        let _busy = observed.lock().unwrap();
        assert_eq!(read(&sample,3,Some((3,4))),None,"contended witness never blocks or sends cached aim");
    }
    *observed.lock().unwrap()=Some((2,stack("Off")));
    assert_eq!(read(&sample,4,Some((3,4))),None,"layer retired before next SDL sample");
    *observed.lock().unwrap()=Some((3,stack("Aim")));
    assert_eq!(read(&sample,5,Some((3,4))),None,"returning stack must not resurrect epoch 1");
    let mut next = NativeRightSample {
        layer_current:Some(witness(3,"Aim")), at:time(6), ..sample
    };
    assert_eq!(read(&next,7,Some((3,4))),Some([900,-700]));
    next.physical=[42,-17];
    assert_eq!(read(&next,8,Some((3,4))),Some([42,-17]),"manual pair wins");
    assert_eq!(read(&next,8,Some((3,5))),None,"settings still checked");
    assert_eq!(read(&next,26,Some((3,4))),None,"original report TTL is exclusive");
    *observed.lock().unwrap()=None;
    assert_eq!(read(&next,9,Some((3,4))),None,"lost witness supplies no sample");
}

#[cfg(test)]
#[test]
fn m30zu_native_right_sample_rechecks_exact_base_set_without_layers() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use native_layer_test_wire as wire;
    let at = Instant::now();
    let expires = at + Duration::from_millis(100);
    let time = |ms| at + Duration::from_millis(ms);
    // Already admitted base observations: a different set or no set is
    // None, not an empty-layer match. The gyro_layers receipt fixture
    // exercises that production identity filter.
    let observed = Arc::new(Mutex::new(Some((1, Vec::<String>::new()))));
    let witness = |epoch| crate::input_config::NativeRoute::synthetic_native_gyro_layer_witness(
        epoch, vec![], Arc::clone(&observed));
    let sample = NativeRightSample {
        epoch: 9, device: 7, settings: (3,4), physical: [0,0], axes: [900,-700], at,
        layer_current: Some(witness(1)),
    };
    let read = |sample: &NativeRightSample, ms| {
        wire::selected([("right_joystick","joystick_move",1)].into_iter(), || {
            let response = wire::make_response(wire::READ,(9,7),||true,||
                native_right_sample_frame(sample,||Some((3,4)),||time(ms),expires))?;
            Some(wire::Axes::decode(&response,(9,7),Duration::ZERO)?.output)
        })
    };
    assert_eq!(read(&sample,1),Some([900,-700]));
    *observed.lock().unwrap() = Some((1, vec![])); // same A heartbeat
    assert_eq!(read(&sample,2),Some([900,-700]));
    *observed.lock().unwrap() = None; // B/None, still within old report TTL
    assert_eq!(read(&sample,3),None);
    *observed.lock().unwrap() = Some((3, vec![])); // new A interval
    assert_eq!(read(&sample,4),None,"never replay the old A output");
    let mut next = NativeRightSample {
        layer_current: Some(witness(3)), at: time(5), ..sample
    };
    assert_eq!(read(&next,6),Some([900,-700]));
    next.physical = [42,-17];
    assert_eq!(read(&next,7),Some([42,-17]),"physical pair is not replaced by scoped gyro");
    *observed.lock().unwrap() = None;
    assert_eq!(read(&next,8),None,"missing exact set retires cached sample");
}

impl GyroForegroundLease {
    pub fn bind_native_right_reader(&self, owner:u64, login:u64, pid:u32, born:u64,
        current:std::sync::Arc<dyn Fn()->bool + Send + Sync>) {
        if !std::ptr::eq(self.output,gyro_output_state()) || owner==0 || login==0 || pid<=1 || born==0 {return;}
        let Ok(mut s)=self.output.lock() else{return};
        if s.target.as_ref().is_some_and(|t|t.epoch==self.epoch) && current(){
            s.native_read_gate=Some(NativeReadGate{owner,login,pid,born,epoch:self.epoch,current});
        }
    }
}
pub(crate) fn native_right_frame(owner:u64,login:u64,app:u32,pid:u32)
    -> Option<(u64,u32,[i16;2],[i16;2],u32)> {
    let (epoch,session,born,gate)={
        let s=gyro_output_state().try_lock().ok()?;let g=s.native_read_gate.as_ref()?;let t=s.target.as_ref()?;
        if g.epoch!=t.epoch || (owner,login,pid)!=(g.owner,g.login,g.pid) || t.app!=app {return None;}
        (g.epoch,t.session,g.born,g.current.clone())
    };
    if !gate() || !crate::verify_managed_launch_process(owner,login,app,session,pid,born) {return None;}
    let s=gyro_output_state().try_lock().ok()?;
    let x=s.native_right.as_ref()?;let t=s.target.as_ref()?;let (d,_)=s.endpoint.as_ref()?;
    let now=std::time::Instant::now();
    if !gate() || t.expires<=now || x.epoch!=epoch || t.epoch!=epoch || t.session!=session
        || t.app!=app || t.device!=x.device || d.device_generation!=x.device || d.id!=t.id
        || d.app!=app || active_game_app_id()!=app || inspection::active(){return None;}
    native_right_sample_frame(x,||crate::input_config::native_gyro_read_revision(app),
        std::time::Instant::now,t.expires)
}
impl Drop for GyroForegroundLease {
    fn drop(&mut self){
        let mut state=self.output.lock().unwrap_or_else(|e|e.into_inner());
        if state.target.as_ref().is_some_and(|t|t.epoch==self.epoch) { state.clear(); }
    }
}

pub fn gyro_live_endpoint()->Option<GyroInputEndpoint>{
    let state=gyro_output_state().lock().unwrap_or_else(|e|e.into_inner());
    state.endpoint.as_ref().filter(|(e,when)|when.elapsed()<std::time::Duration::from_millis(100)
        && e.app==crate::input_config::active_game_app_id()).map(|(e,_)|e.clone())
}

/// For the compositor focus owner only, after it verifies a present game
/// session and exact selected physical device generation. This doesn't grant
/// permission from a saved controller preference or from active_game_app_id.
pub fn authorize_gyro_foreground(app:model::AppId, session:u64, device:u32, id:&str,
    relative:Option<GyroTargetRelativeSink>) -> Option<GyroForegroundLease> {
    authorize_gyro_output(gyro_output_state(),app,session,device,id,relative)
}

fn authorize_gyro_output(output:&'static Mutex<GyroOutputState>,app:model::AppId,session:u64,device:u32,id:&str,
    relative:Option<GyroTargetRelativeSink>)->Option<GyroForegroundLease>{
    if app==0 || session==0 || device==0 || id.is_empty() || id.len()>1024
        || app!=crate::input_config::active_game_app_id() || !vpad_active() || inspection::active() {return None;}
    let mut state=output.lock().unwrap_or_else(|e|e.into_inner());
    if !state.endpoint.as_ref().is_some_and(|(e,when)|e.app==app && e.device_generation==device && e.id==id
        &&when.elapsed()<std::time::Duration::from_millis(100)) {return None;}
    state.generation=state.generation.checked_add(1)?;
    let epoch=state.generation;
    state.clear();
    state.target=Some(GyroOutputTarget{epoch,session,app,device,id:id.to_owned(),expires:std::time::Instant::now()+std::time::Duration::from_millis(100),relative});
    Some(GyroForegroundLease{epoch,output})
}
fn revoke_gyro_foreground(){
    let mut state=gyro_output_state().lock().unwrap_or_else(|e|e.into_inner()); state.clear(); state.endpoint=None;
}
fn apply_gyro_projection(output:gyro::GyroOutput, state:&mut crate::vpad::VirtualPadState){
    let add=|base:i16,n:f32| ((f32::from(base)+ n*32767.0).round().clamp(-32768.0,32767.0)) as i16;
    match output {
        gyro::GyroOutput::RightStick{x,y}=>{state.rx=add(state.rx,x);state.ry=add(state.ry,y);}
        gyro::GyroOutput::LeftStick{x,y}=>{state.lx=add(state.lx,x);state.ly=add(state.ly,y);}
        gyro::GyroOutput::Dpad(dpad)=>{
            let bits=dpad.to_xinput_bits();
            if state.buttons&0x03==0 {state.buttons|=bits&0x03;}
            if state.buttons&0x0c==0 {state.buttons|=bits&0x0c;}
        }
        _=>{}
    }
}


// A disappearing pad must not revoke a different current endpoint.
fn revoke_gyro_device(device: u32) {
    let mut state = gyro_output_state().lock().unwrap_or_else(|e| e.into_inner());
    if state.endpoint.as_ref().is_some_and(|(e, _)| e.device_generation == device) {
        state.endpoint = None;
    }
    if state.target.as_ref().is_some_and(|t| t.device == device) {
        state.clear();
    }
}


/// Resolve the game's explicit value before checking Off; the physical
/// per-device enable gate still wins over all profiles.
fn effective_gyro_config(
    enabled: bool,
    config: gyro::GyroConfig,
    game: Option<&crate::input_config::GameControllerRuntimeConfig>,
) -> Option<gyro::GyroConfig> {
    effective_scoped_gyro_config(enabled,config,game,None)
}
fn effective_scoped_gyro_config(
    enabled:bool,mut config:gyro::GyroConfig,
    game:Option<&crate::input_config::GameControllerRuntimeConfig>,
    mode:Option<ScopedGyroMode>,
)->Option<gyro::GyroConfig>{
    if !enabled {return None;}
    let mode=mode.filter(|&mode|mode!=ScopedGyroMode::Inherit).or_else(||game.map(|g|g.gyro_behavior));
    if let Some(mode)=mode {
        use crate::input_config::GyroBehaviorMode;
        config.behavior = match mode {
            GyroBehaviorMode::Inherit => config.behavior,
            GyroBehaviorMode::Off => gyro::GyroBehavior::Off,
            GyroBehaviorMode::AsRightStick => gyro::GyroBehavior::AsRightStick,
            GyroBehaviorMode::AsMouse => gyro::GyroBehavior::AsMouse,
        };
    }
    config.behavior.is_enabled().then_some(config)
}

/// Apply a selected set's explicit gate only if its independently sampled
/// physical input and output route still exist. Invalid/unknown is Off, not
/// AlwaysOn. No gate changes the physical sample or the existing output grant.
fn gyro_with_scoped_gate(config:Option<gyro::GyroConfig>,gate:Option<ScopedGyroGate>,
    caps:GyroActivationCapabilities,output:GyroOutputCapability)->Option<gyro::GyroConfig>{
    let mut config=config?;
    if let Some(gate)=gate{
        if !gate.valid() || caps.for_mode(gate.activation)!=GyroActivationCapability::Supported{return None;}
        config.activation=gate.activation;config.activation_button_mask=gate.button_mask;
    }
    match config.behavior {
        gyro::GyroBehavior::AsMouse if !output.allows(ScopedGyroMode::AsMouse)=>None,
        gyro::GyroBehavior::AsRightStick if !output.allows(ScopedGyroMode::AsRightStick)=>None,
        _=>Some(config),
    }
}
/// Apply only the current exact route's response after the existing output
/// capability and activation checks. These fields neither enable a sensor nor
/// create an output path; the processor still requires the live source/grant.
fn gyro_with_scoped_response(config:Option<gyro::GyroConfig>,tuning:Option<ScopedAxisTuning>)->Option<gyro::GyroConfig>{
    let mut config=config?;
    let mode=match config.behavior{
        gyro::GyroBehavior::AsMouse=>ScopedGyroMode::AsMouse,
        gyro::GyroBehavior::AsRightStick=>ScopedGyroMode::AsRightStick,
        _=>return Some(config),
    };
    if let Some(response)=tuning.and_then(|t|t.gyro_response(mode)){
        if !response.valid(){return None;}
        if let Some(v)=response.sensitivity_pct{config.sensitivity=f32::from(v)/100.0;}
        if let Some(v)=response.deadzone_deg_s{config.deadzone_deg_s=f32::from(v);}
    }
    Some(config)
}

#[test]
fn w52_gyro_provenance_denial_uses_physical_endpoint_without_grant_or_gate(){
    use gyro::{GyroActivation,GyroBehavior,GyroConfig};
    let physical=NativeEndpoint{id:"sdl-9-101#hw=3132".into(),generation:101,
        vendor:1,product:2,epoch:"fixture".into(),gyro_source:None};
    let mut source=physical.clone();source.gyro_source=Some("sdl3:4".into());
    assert_eq!(gyro_denial_endpoint(Some(&source),Some(&physical)),Some(source.identity()));
    let observed=gyro_denial_endpoint(None,Some(&physical)).unwrap();
    assert_eq!(observed,physical.identity());
    assert!(observed.get("gyro_source").is_none());
    assert!(gyro_denial_endpoint(None,None).is_none());
    let other=NativeEndpoint{generation:102,id:"sdl-9-102#hw=3132".into(),..physical.clone()};
    assert_ne!(gyro_denial_endpoint(None,Some(&physical)),gyro_denial_endpoint(None,Some(&other)));
    let global=GyroConfig{behavior:GyroBehavior::AsMouse,activation:GyroActivation::AlwaysOn,..Default::default()};
    let caps=GyroActivationCapabilities::default();
    // The denial path has neither a positive output config nor old hold
    // state. No input or output is opened by these pure value assertions.
    assert!(gyro_with_scoped_gate(effective_scoped_gyro_config(false,global,None,None),
        None,caps,GyroOutputCapability::RelativeOnly).is_none());
    assert!(gyro_with_scoped_gate(effective_scoped_gyro_config(true,global,None,Some(ScopedGyroMode::Off)),
        None,caps,GyroOutputCapability::RelativeOnly).is_none());
    assert!(gyro_with_scoped_gate(effective_scoped_gyro_config(true,global,None,None),
        None,caps,GyroOutputCapability::RelativeOnly).is_some());
    let explicit=ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200};
    let confirmed=gyro_with_scoped_gate(effective_scoped_gyro_config(true,global,None,Some(ScopedGyroMode::AsMouse)),
        Some(explicit),caps,GyroOutputCapability::RelativeOnly).unwrap();
    assert_eq!((confirmed.activation,confirmed.activation_button_mask),(GyroActivation::ButtonHold,0x0200));
}

#[test]
fn w52_gyro_set_gate_requires_exact_route_and_valid_physical_hold(){
    use gyro::{GyroActivation,GyroBehavior,GyroConfig};
    let caps=GyroActivationCapabilities::default();
    let cfg=GyroConfig{behavior:GyroBehavior::AsMouse,..Default::default()};
    let hold=ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200};
    let scoped=gyro_with_scoped_gate(Some(cfg),Some(hold),caps,GyroOutputCapability::RelativeOnly).unwrap();
    assert_eq!((scoped.activation,scoped.activation_button_mask),(GyroActivation::ButtonHold,0x0200));
    assert!(gyro_with_scoped_gate(Some(cfg),Some(ScopedGyroGate{activation:GyroActivation::StickTouch,button_mask:0}),caps,GyroOutputCapability::RelativeOnly).is_none());
    let stick=GyroConfig{behavior:GyroBehavior::AsRightStick,..cfg};
    assert!(gyro_with_scoped_gate(Some(stick),Some(hold),caps,GyroOutputCapability::RelativeOnly).is_none());
    assert!(gyro_with_scoped_gate(Some(stick),Some(hold),caps,GyroOutputCapability::NativePad).is_some());
    assert!(gyro_with_scoped_gate(Some(cfg),Some(ScopedGyroGate{button_mask:0x0300,..hold}),caps,GyroOutputCapability::NativePad).is_none());
}

#[test]
fn w52_gyro_mode_specific_response_uses_existing_processor_and_live_output_capability(){
    use gyro::{GyroActivation,GyroBehavior,GyroConfig,GyroOutput,GyroProcessor,GyroTriggerState};
    let global=GyroConfig{behavior:GyroBehavior::AsMouse,activation:GyroActivation::AlwaysOn,
        sensitivity:1.0,deadzone_deg_s:0.0,mouse_counts_per_deg:10.0,stick_full_scale_deg_s:100.0,
        ..Default::default()};
    let tuning=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,
        gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(200),deadzone_deg_s:Some(5)},
        gyro_stick_response:ScopedGyroResponse{sensitivity_pct:Some(50),deadzone_deg_s:Some(10)},
        ..Default::default()};
    let caps=GyroActivationCapabilities::default();
    let response=|enabled,mode,output|gyro_with_scoped_response(
        gyro_with_scoped_gate(effective_scoped_gyro_config(enabled,global,None,Some(mode)),None,caps,output),
        Some(tuning));
    let mouse=response(true,ScopedGyroMode::AsMouse,GyroOutputCapability::RelativeOnly).unwrap();
    assert_eq!((mouse.sensitivity,mouse.deadzone_deg_s),(2.0,5.0));
    let trigger=GyroTriggerState::default();
    let mouse=GyroProcessor::new(mouse,true);
    let raw=[0.0,-20.0,0.0];
    let GyroOutput::MouseDelta{dx,dy}=mouse.step(raw,trigger,0.1)else{panic!("mouse output")};
    assert!((dx-30.0).abs()<0.001 && dy==0.0);
    assert_eq!(mouse.step([0.0,-5.0,0.0],trigger,0.1),GyroOutput::MouseDelta{dx:0.0,dy:0.0});
    let stick=response(true,ScopedGyroMode::AsRightStick,GyroOutputCapability::NativePad).unwrap();
    assert_eq!((stick.sensitivity,stick.deadzone_deg_s),(0.5,10.0));
    let stick=GyroProcessor::new(stick,true);
    let GyroOutput::RightStick{x,y}=stick.step(raw,trigger,0.1)else{panic!("stick output")};
    assert!((x-0.05).abs()<0.001 && y==0.0);
    assert_eq!(stick.step([0.0,-10.0,0.0],trigger,0.1),GyroOutput::RightStick{x:0.0,y:0.0});
    assert!(response(true,ScopedGyroMode::AsRightStick,GyroOutputCapability::RelativeOnly).is_none());
    assert!(response(true,ScopedGyroMode::AsMouse,GyroOutputCapability::Unavailable).is_none());
    assert!(response(false,ScopedGyroMode::AsMouse,GyroOutputCapability::NativePad).is_none());
    assert!(response(true,ScopedGyroMode::Off,GyroOutputCapability::NativePad).is_none());
    assert_eq!(gyro_with_scoped_response(Some(global),None),Some(global));
    let missing=GyroProcessor::new(mouse.config(),false);
    assert_eq!(missing.step(raw,trigger,0.1),GyroOutput::NoImuSensor);
}

#[test]
fn w29_scoped_gyro_mode_preserves_global_fallback_and_companion_gate(){
    use crate::input_config::GameControllerRuntimeConfig;
    let global=gyro::GyroConfig{behavior:gyro::GyroBehavior::Off,..Default::default()};
    let game=GameControllerRuntimeConfig{gyro_behavior:ScopedGyroMode::AsRightStick,..Default::default()};
    let mouse=effective_scoped_gyro_config(true,global,Some(&game),Some(ScopedGyroMode::AsMouse)).unwrap();
    assert_eq!(mouse.behavior,gyro::GyroBehavior::AsMouse);
    assert!(companion_relative_route(true,false,true,true,Some(mouse)));
    assert!(!companion_relative_route(true,true,true,true,Some(mouse)));
    assert!(!companion_relative_route(true,false,true,false,Some(mouse)));
    assert!(effective_scoped_gyro_config(false,global,Some(&game),Some(ScopedGyroMode::AsMouse)).is_none());
    assert!(effective_scoped_gyro_config(true,global,Some(&game),Some(ScopedGyroMode::Off)).is_none());
    for mode in [None,Some(ScopedGyroMode::Inherit),Some(ScopedGyroMode::AsRightStick)]{
        let stick=effective_scoped_gyro_config(true,global,Some(&game),mode).unwrap();
        assert_eq!(stick.behavior,gyro::GyroBehavior::AsRightStick);
        assert!(!companion_relative_route(true,false,true,true,Some(stick)));
    }
    assert!(effective_scoped_gyro_config(true,global,None,None).is_none());
    let mut endpoint=NativeEndpoint{id:"A".into(),generation:7,vendor:1,product:2,epoch:"fixture".into(),gyro_source:None};
    let native=endpoint.identity();endpoint.gyro_source=Some("sdl3:7".into());
    let source=endpoint.identity();
    assert!(native.get("gyro_source").is_none());
    assert_ne!(native,source);endpoint.gyro_source=Some("odin:8".into());
    assert_ne!(source,endpoint.identity());
}

fn apply_gyro_to_pad(output: Option<gyro::GyroOutput>, live: &mut LiveInput) {
    match output {
        Some(gyro::GyroOutput::RightStick { x, y }) => {
            live.rx = (live.rx + x).clamp(-1.0, 1.0);
            live.ry = (live.ry + y).clamp(-1.0, 1.0);
        }
        Some(gyro::GyroOutput::LeftStick { x, y }) => {
            live.lx = (live.lx + x).clamp(-1.0, 1.0);
            live.ly = (live.ly + y).clamp(-1.0, 1.0);
        }
        Some(gyro::GyroOutput::Dpad(dpad)) => {
            // Physical directions win on their own axis.
            let bits = dpad.to_xinput_bits();
            if live.buttons & 0x03 == 0 { live.buttons |= bits & 0x03; }
            if live.buttons & 0x0c == 0 { live.buttons |= bits & 0x0c; }
        }
        _ => {} // Relative output never enters a gamepad report.
    }
}

/// A real angular velocity frame, not a synthesized zero from an absent IMU.
#[derive(Clone, Copy)]
struct GyroPadFrame {
    config: gyro::GyroConfig,
    corrected_deg_s: [f32; 3],
    touch: bool,
}

impl GyroPadFrame {
    fn capture(
        enabled: bool, raw_deg_s: Option<[f32; 3]>, bias: gyro::GyroBias, touch: bool,
        game: Option<&crate::input_config::GameControllerRuntimeConfig>,
    ) -> Option<Self> {
        let rate = raw_deg_s.filter(|r| r.iter().all(|x| x.is_finite()))?;
        let config=effective_gyro_config(enabled,gyro_config(),game)?;
        Some(Self { config, corrected_deg_s: apply_gyro_bias(rate, bias), touch })
    }
}

fn gyro_trigger(
    physical_buttons: u16,
    activation_button_mask: u16,
    triggers: [i16; 2],
    paddles: PaddleSample,
    cal: &PadCalibration,
    ergo: &haptics::ControllerErgonomicsProfile,
    curve: Option<crate::input_config::TriggerCurvePreset>,
    touch: bool,
) -> gyro::GyroTriggerState {
    let cal = cal.clamped();
    let [lt, rt] = triggers.map(|v| (v.max(0) as f32 / 32767.0).clamp(0.0, 1.0));
    gyro::GyroTriggerState::from_live_input(&LiveInput {
        raw_buttons: physical_buttons,
        lt: apply_trigger_ergonomics(lt, cal.trigger_threshold, ergo.left_trigger, curve),
        rt: apply_trigger_ergonomics(rt, cal.trigger_threshold, ergo.right_trigger, curve),
        paddles: paddles.physical,
        ..Default::default()
    }, touch, activation_button_mask)
}

// A false returned for an unmapped button is indistinguishable from an up
// value. Never combine the bulk pad report with a later capability query.
#[derive(Debug, PartialEq, Eq)]
struct SdlButtonSource {
    instance: u32,
    mapping: String,
}

fn fenced_gyro_button_value(
    expected: u32,
    mut probe: impl FnMut() -> Option<SdlButtonSource>,
    read: impl FnOnce() -> bool,
) -> Option<(SdlButtonSource, bool)> {
    if expected == 0 { return None; }
    let before = probe().filter(|source| source.instance == expected)?;
    let down = read();
    (probe().as_ref() == Some(&before)).then_some((before, down))
}

// Per opened pad, not shared by instance ID or a saved profile. Changing
// source between valid polls also has to retire a previously active hold.
#[derive(Default)]
struct ReverseGyroButton {
    last: Option<(u16, SdlButtonSource)>,
}

impl ReverseGyroButton {
    fn apply(&mut self, trigger: &mut gyro::GyroTriggerState,
        config: Option<gyro::GyroConfig>, read: impl FnOnce(u16) -> Option<(SdlButtonSource, bool)>)
    {
        let Some(cfg) = config.filter(|c| c.activation == gyro::GyroActivation::ButtonNotHeld) else {
            self.last = None;
            return; // Other inputs keep their ordinary batch values.
        };
        let mask = trigger.observed_button_mask;
        trigger.observed_button_mask = 0;
        trigger.button_hold = false;
        let sample = (mask != 0 && mask == cfg.activation_button_mask).then(|| read(mask)).flatten();
        let Some((source, down)) = sample else {
            self.last = None;
            return; // An unobserved gate makes AimStream retire its old motion.
        };
        let next = (mask, source);
        let changed = self.last.as_ref().is_some_and(|last| last != &next);
        self.last = Some(next);
        if !changed {
            trigger.observed_button_mask = mask;
            trigger.button_hold = down;
        }
    }
}

/// Scoped axis output is gated by the same route generation. A replacement
/// or revoked route emits neutral on affected axes once, and reacquisition
/// awaits a genuine centered stick/released pad, not an idle timeout.
#[derive(Default)]
struct NativeAxisGate { lease:Option<(u64,u64,u64,u64)>,armed:bool, sticks:axis_controls::StickGate, triggers:trigger_stages::AnalogTriggers }
impl NativeAxisGate {
    fn revoke(&mut self) {
        self.lease=None; self.armed=false; self.sticks.revoke(); self.triggers.revoke();
    }
    fn project(&mut self,route:Option<((u64,u64,u64,u64),ScopedAxisTuning)>,
        state:&mut crate::vpad::VirtualPadState,pads:&mut [TouchpadFinger;2]){
        let Some((lease,tuning))=route.filter(|(_,t)|t.valid()) else{
            if self.lease.take().is_some(){state.rx=0;state.ry=0;pads[1]=TouchpadFinger::default();}
            self.armed=false;return;
        };
        if self.lease!=Some(lease){self.lease=Some(lease);self.armed=false;}
        if !self.armed{
            self.armed=state.rx==0 && state.ry==0 && !pads[1].down && !pads[1].click;
            state.rx=0;state.ry=0;pads[1]=TouchpadFinger::default();return;
        }
        let gain=|v:i16,pct:u16,invert:bool|{
            let v=i32::from(v)*i32::from(pct)*(if invert{-1}else{1})/100;
            v.clamp(-32767,32767) as i16
        };
        // Dual-stick routes project from the original physical vector once,
        // after actual menu reservation; legacy right tuning remains here.
        if !tuning.stick_adjusted() {
            state.rx=gain(state.rx,tuning.right_stick_gain_pct,false);
            state.ry=gain(state.ry,tuning.right_stick_gain_pct,tuning.right_stick_invert_y);
        }
        // Apply only to the real paired right touch contact used by the
        // existing directional native sources. No invented analog/mouse mode.
        let p=&mut pads[1];
        if p.down && p.x.is_finite() && p.y.is_finite() && (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y){
            let gain=f32::from(tuning.right_pad_gain_pct)/100.0;
            p.x=(0.5+(p.x-0.5)*gain).clamp(0.0,1.0);
            p.y=(0.5+(p.y-0.5)*gain*(if tuning.right_pad_invert_y{-1.0}else{1.0})).clamp(0.0,1.0);
        }
    }
}
#[test]
fn w30_gyro_physical_caps_are_capability_not_pressed_samples(){
    use GyroActivationCapability::*;
    let live=physical_gyro_activation_capabilities(true,Some(1),Some(true),Some(true),true,false);
    assert_eq!(live.trackpad_touch,Supported);
    assert_eq!(live.back_paddle,Supported);
    let absent=physical_gyro_activation_capabilities(true,Some(0),None,Some(false),true,false);
    assert_eq!(absent,GyroActivationCapabilities{trackpad_touch:Missing,back_paddle:Missing});
    assert_eq!(physical_gyro_activation_capabilities(true,None,None,None,true,false),Default::default());
    assert_eq!(physical_gyro_activation_capabilities(false,Some(1),Some(true),Some(true),true,true),Default::default());
    let incomplete=physical_gyro_activation_capabilities(true,Some(1),Some(false),None,true,false);
    assert_eq!(incomplete.trackpad_touch,Unknown);
    assert_eq!(incomplete.back_paddle,Unknown);
    let deck_unverified=physical_gyro_activation_capabilities(true,Some(2),Some(true),Some(true),false,false);
    assert_eq!(deck_unverified.back_paddle,Unknown);
    let bound_aux=physical_gyro_activation_capabilities(true,Some(0),None,Some(false),true,true);
    assert_eq!(bound_aux.back_paddle,Supported);
}

#[test]
fn w30_gyro_activation_receipt_refuses_other_connection_generation_and_stale_snapshot(){
    use gyro::GyroActivation::{StickTouch,BackPaddle,AlwaysOn};
    use GyroActivationCapability::*;
    let endpoint=|id:&str,generation,source:&str|NativeEndpoint{
        id:id.into(),generation,vendor:7,product:8,epoch:"fixture".into(),gyro_source:Some(source.into())
    };
    let a=endpoint("same-model-a",1,"sdl3:11");
    let b=endpoint("same-model-b",2,"sdl3:22");
    let yes=GyroActivationCapabilities{trackpad_touch:Supported,back_paddle:Missing};
    let no=GyroActivationCapabilities{trackpad_touch:Missing,back_paddle:Supported};
    // Reorder does not pick the first/default device or its distinct proof.
    let snapshot=(ActionDeviceInstant::now(),vec![b.clone(),a.clone()],vec![no,yes],vec![GyroOutputCapability::NativePad,GyroOutputCapability::RelativeOnly]);
    assert_eq!(gyro_editor_capabilities_in(&snapshot,&a).unwrap().output,GyroOutputCapability::RelativeOnly);
    assert!(!gyro_editor_capabilities_in(&snapshot,&a).unwrap().output.allows(ScopedGyroMode::AsRightStick));
    assert!(gyro_editor_capabilities_in(&snapshot,&b).unwrap().output.allows(ScopedGyroMode::AsRightStick));
    assert!(gyro_activation_receipt_current(&snapshot,&a,StickTouch));
    assert!(!gyro_activation_receipt_current(&snapshot,&a,BackPaddle));
    assert!(gyro_activation_receipt_current(&snapshot,&b,BackPaddle));
    assert!(!gyro_activation_receipt_current(&snapshot,&b,StickTouch));
    let changed=(ActionDeviceInstant::now(),vec![a.clone()],vec![no],vec![GyroOutputCapability::NativePad]);
    assert!(!gyro_activation_receipt_current(&changed,&a,StickTouch));
    assert!(gyro_activation_receipt_current(&changed,&a,AlwaysOn));
    let replug=(ActionDeviceInstant::now(),vec![endpoint("same-model-a",3,"sdl3:33")],vec![yes],vec![GyroOutputCapability::NativePad]);
    assert!(!gyro_activation_receipt_current(&replug,&a,StickTouch));
    assert!(!gyro_activation_receipt_current(&replug,&a,AlwaysOn));
    let changed_sensor=(ActionDeviceInstant::now(),vec![endpoint("same-model-a",1,"sdl3:33")],vec![yes],vec![GyroOutputCapability::NativePad]);
    assert!(!gyro_activation_receipt_current(&changed_sensor,&a,StickTouch));
    let stale=(ActionDeviceInstant::now()-ActionDeviceDuration::from_millis(251),vec![a.clone()],vec![yes],vec![GyroOutputCapability::RelativeOnly]);
    assert!(!gyro_activation_receipt_current(&stale,&a,StickTouch));
    assert!(gyro_editor_capabilities_in(&stale,&a).is_none());
    assert!(gyro_editor_capabilities_in(&replug,&a).is_none());
    let ambiguous=(ActionDeviceInstant::now(),vec![a.clone(),a.clone()],vec![yes,yes],vec![GyroOutputCapability::RelativeOnly;2]);
    assert!(!gyro_activation_receipt_current(&ambiguous,&a,StickTouch));
    let unknown=(ActionDeviceInstant::now(),vec![a.clone()],vec![Default::default()],vec![GyroOutputCapability::Unavailable]);
    assert!(!gyro_activation_receipt_current(&unknown,&a,StickTouch));
}

#[test]
fn w26_native_endpoint_selection_not_slot_or_model_and_axis_neutral(){
    let endpoint=|id:&str,generation|NativeEndpoint{id:id.into(),generation,vendor:7,product:8,epoch:"fixture".into(),gyro_source:None};
    let a=endpoint("sdl-a",1);let b=endpoint("sdl-b",2);
    assert_eq!(unique_native_endpoint(&[b.clone(),a.clone()],a.id(),Some(1)),Some(&a));
    assert!(unique_native_endpoint(&[a.clone(),a.clone()],a.id(),Some(1)).is_none());
    assert!(unique_native_endpoint(&[endpoint("sdl-a",3),b.clone()],a.id(),Some(1)).is_none());
    assert!(unique_native_endpoint(&[a.clone(),endpoint("other",1)],a.id(),Some(1)).is_none());
    let mut gate=NativeAxisGate::default();
    let tuning=ScopedAxisTuning{right_stick_gain_pct:150,right_pad_gain_pct:50,right_stick_invert_y:true,right_pad_invert_y:true,..Default::default()};
    let lease=((1,2,3,4),tuning);
    let mut state=crate::vpad::VirtualPadState{lx:4000,rx:10000,ry:5000,..Default::default()};
    let mut pads=[TouchpadFinger::default();2];
    gate.project(Some(lease),&mut state,&mut pads);
    assert_eq!((state.lx,state.rx,state.ry),(4000,0,0));
    gate.project(Some(lease),&mut state,&mut pads);
    state.rx=10000;state.ry=5000;
    pads[0]=TouchpadFinger{down:true,x:1.0,y:0.0,..Default::default()};
    pads[1]=TouchpadFinger{down:true,x:1.0,y:1.0,..Default::default()};
    gate.project(Some(lease),&mut state,&mut pads);
    assert_eq!((state.lx,state.rx,state.ry),(4000,15000,-7500));
    assert_eq!((pads[0].x,pads[0].y,pads[1].x,pads[1].y),(1.0,0.0,0.75,0.25));
    gate.project(None,&mut state,&mut pads);
    assert_eq!((state.rx,state.ry),(0,0));assert!(!pads[1].down && pads[0].down);
}

/// Physical SDL direction bits before calibration, legacy/reorder mapping,
/// native synthetic actions or gyro. Never filter the outputs of those mappings.
const NATIVE_DPAD_MASK:u16=0x000f;
fn nonopposing_dpad(raw:u16)->u16 {
    let mut d=raw & NATIVE_DPAD_MASK;
    if d&0x0003==0x0003{d &= !0x0003;}
    if d&0x000c==0x000c{d &= !0x000c;}
    d
}
#[derive(Default)]
struct NativeDpadGate {
    lease:Option<((u64,u64,u64,u64),NativeDpadMode)>,
    awaiting_neutral:bool,
    previous:u16,
    selected:u16,
}
impl NativeDpadGate {
    fn has_boundary(&self)->bool{self.lease.is_some() || self.awaiting_neutral}
    fn revoke(&mut self){
        self.awaiting_neutral=self.has_boundary();
        self.lease=None;self.previous=0;self.selected=0;
    }
    fn project(&mut self,route:Option<((u64,u64,u64,u64),NativeDpadMode)>,physical:u16)->u16 {
        let rest=physical & !NATIVE_DPAD_MASK;
        let raw=physical & NATIVE_DPAD_MASK;
        let Some(ticket)=route.filter(|(_,m)|*m!=NativeDpadMode::Unchanged) else{
            if self.lease.is_some(){self.revoke();}
            if self.awaiting_neutral{
                if raw==0{self.awaiting_neutral=false;}
                return rest;
            }
            return physical; // Missing/default old setting changes no historic behavior.
        };
        if self.lease!=Some(ticket){
            self.lease=Some(ticket);self.awaiting_neutral=true;self.previous=0;self.selected=0;
        }
        if self.awaiting_neutral{
            if raw==0{self.awaiting_neutral=false;}
            return rest;
        }
        let directions=nonopposing_dpad(raw);
        let result=if ticket.1==NativeDpadMode::Combined {directions}else{
            // Most recent unopposed direction wins. A simultaneous tie uses
            // fixed Up, Down, Left, Right order, not SDL enumeration order.
            // Releasing the winner reveals another *still held* direction.
            let pick=|d:u16|[1u16,2,4,8].into_iter().find(|b|d & *b!=0).unwrap_or(0);
            let newly_pressed=directions & !self.previous;
            if newly_pressed!=0{pick(newly_pressed)}
            else if self.selected & directions!=0{self.selected}
            else{pick(directions)}
        };
        self.previous=directions;self.selected=result;
        rest | result
    }
}
#[test]
fn w28_native_dpad_same_frame_diagonals_release_opposites_and_generation(){
    use NativeDpadMode::{Combined,FourWay,Unchanged};
    let mut gate=NativeDpadGate::default();
    let four=Some(((1,2,3,4),FourWay));
    let combined=Some(((1,2,3,5),Combined));
    assert_eq!(gate.project(None,0x100f),0x100f); // old absent field exact
    assert_eq!(gate.project(four,0x1009),0x1000); // no held input after admission
    assert_eq!(gate.project(four,0x1003),0x1000); // opposing is not raw neutral
    assert_eq!(gate.project(four,0x1000),0x1000);
    assert_eq!(gate.project(four,0x1009),0x1001); // simultaneous tie
    assert_eq!(gate.project(four,0x1008),0x1008); // released up, still right
    assert_eq!(gate.project(four,0x100a),0x1002); // new down wins
    assert_eq!(gate.project(four,0x1008),0x1008);
    assert_eq!(gate.project(four,0x100c),0x1000); // opposing horizontal canceled
    assert_eq!(gate.project(four,0x1004),0x1004);
    assert_eq!(gate.project(four,0x1000),0x1000);
    assert_eq!(gate.project(combined,0x1009),0x1000); // config generation changed
    assert_eq!(gate.project(combined,0),0);
    assert_eq!(gate.project(combined,0x100a),0x100a);
    assert_eq!(gate.project(combined,0x100b),0x1008); // opposed vertical canceled
    assert_eq!(gate.project(combined,0x1000),0x1000);
    assert_eq!(gate.project(combined,0x1009),0x1009);
    gate.revoke();assert_eq!(gate.project(None,0x1009),0x1000);
    assert_eq!(gate.project(None,0x1009),0x1000);
    assert_eq!(gate.project(None,0x1000),0x1000);
    assert_eq!(gate.project(Some(((1,2,3,6),Unchanged)),0x1009),0x1009);
    assert_eq!(gate.project(four,0x1009),0x1000);
    gate.revoke();assert_eq!(gate.project(four,0x1009),0x1000);
    assert_eq!(gate.project(four,0),0);assert_eq!(gate.project(four,4),4);
    let same_generation_mode_change=Some(((1,2,3,4),Combined));
    assert_eq!(gate.project(same_generation_mode_change,5),0);
    assert_eq!(gate.project(same_generation_mode_change,5),0);
    assert_eq!(gate.project(same_generation_mode_change,0),0);
    assert_eq!(gate.project(same_generation_mode_change,5),5);
}

// Per SDL connection, separate from the projection gate. Once a route has
// had the opportunity to publish a receipt, remember the exact producer id
// until its native output is retired. Do not guess at a default device or
// clear all receipts. The id includes the physical connection serial and
// any actual InputPlumber lease suffix.
#[derive(Default)]
struct NativeReceiptOwner {
    device:Option<String>,
}
impl NativeReceiptOwner {
    fn retire(&mut self,mut revoke:impl FnMut(&str)){
        if let Some(old)=self.device.take(){revoke(&old);}
    }
    fn rebind(&mut self,device_id:&str,revoke:impl FnMut(&str)){
        if self.device.as_deref().is_some_and(|old|old!=device_id){
            self.retire(revoke);
        }
    }
    // Call after the output write and after its host guards have been
    // dropped. An unchanged healthy route need not take the action-runtime
    // lock at polling frequency. A loss transition clears synchronously.
    fn reconcile_after_write(&mut self,device_id:&str,route_current:bool,revoked:bool,
        write_ok:bool,vpad_live:bool,mut revoke:impl FnMut(&str))->bool{
        self.rebind(device_id,&mut revoke);
        let live=route_current && !revoked && write_ok && vpad_live && !device_id.is_empty();
        if live{
            if self.device.is_none(){self.device=Some(device_id.to_owned());}
        }else{
            self.retire(revoke);
        }
        live
    }
    // Reader teardown holds its lifecycle lock; take the exact id there and
    // revoke it only after that lock is released.
    fn take(&mut self)->Option<String>{self.device.take()}
}

#[cfg(test)]
#[test]
fn w30_host_native_receipts_loss_removes_only_real_endpoint_once(){
    use std::collections::BTreeSet;
    // The four independent output-boundary reasons all clear the endpoint's
    // old measured receipt, while another current device remains untouched.
    for (route_current,revoked,write_ok,vpad_live) in [
        (false,false,true,true), // no route
        (true,true,true,true),  // explicit revoke at write boundary
        (true,false,false,true),// kernel write error
        (true,false,true,false),// virtual pad no longer valid
    ]{
        let mut a=NativeReceiptOwner::default();
        let mut b=NativeReceiptOwner::default();
        let mut receipts=BTreeSet::from(["sdl-4-101".to_owned(),"sdl-7-102".to_owned()]);
        let mut cleared=Vec::new();
        assert!(a.reconcile_after_write("sdl-4-101",true,false,true,true,|_|panic!("healthy new route")));
        assert!(b.reconcile_after_write("sdl-7-102",true,false,true,true,|_|panic!("healthy other route")));
        assert!(a.reconcile_after_write("sdl-4-101",true,false,true,true,|_|panic!("healthy retained route")));
        assert!(!a.reconcile_after_write("sdl-4-101",route_current,revoked,write_ok,vpad_live,|id|{
            cleared.push(id.to_owned());receipts.remove(id);
        }));
        assert_eq!(cleared,vec!["sdl-4-101".to_owned()]);
        assert!(!receipts.contains("sdl-4-101") && receipts.contains("sdl-7-102"));
        assert!(!a.reconcile_after_write("sdl-4-101",false,false,true,true,|_|panic!("already revoked")));
        assert!(b.reconcile_after_write("sdl-7-102",true,false,true,true,|_|panic!("other route unchanged")));
    }
}

#[cfg(test)]
#[test]
fn w30_host_native_receipts_scoped_rebind_and_deferred_old_generation_are_exact(){
    use std::collections::BTreeSet;
    let mut old=NativeReceiptOwner::default();
    let old_id="sdl-9-101#ip=odin-uhid-3";
    let changed_id="sdl-9-101#ip=odin-uhid-4";
    let reconnect_id="sdl-9-105#ip=odin-uhid-4";
    assert!(old.reconcile_after_write(old_id,true,false,true,true,|_|panic!("new route")));
    let mut receipts=BTreeSet::from([old_id.to_owned(),changed_id.to_owned(),reconnect_id.to_owned()]);
    old.rebind(changed_id,|id|{assert_eq!(id,old_id);receipts.remove(id);});
    assert!(!receipts.contains(old_id) && receipts.contains(changed_id) && receipts.contains(reconnect_id));
    assert!(old.reconcile_after_write(changed_id,true,false,true,true,|_|panic!("new scoped route")));
    // Reader exit takes precisely the former producer id under the lifecycle
    // lock; another connection can publish before deferred lock-free cleanup.
    let to_retire=old.take().unwrap();
    assert_eq!(to_retire,changed_id);
    let mut new=NativeReceiptOwner::default();
    assert!(new.reconcile_after_write(reconnect_id,true,false,true,true,|_|panic!("new generation")));
    receipts.remove(&to_retire);
    assert!(!receipts.contains(changed_id) && receipts.contains(reconnect_id));
    old.retire(|_|panic!("old owner already drained"));
    assert!(new.reconcile_after_write(reconnect_id,true,false,true,true,|_|panic!("new generation retained")));
}

type NativeMenuLease = ((u64, u64, u64, u64), u32);

/// One native menu session per actual pad. Ownership of a physical input
/// group and permission to emit a menu target are separate: an ambiguous or
/// retired menu still must not turn a held gesture into ordinary game input.
#[derive(Default)]
struct NativeMenuGate {
    lease: Option<NativeMenuLease>,
    claimed: u32,
    blocked: u32,
    page: Option<NativeSource>,
    selected: Option<NativeTarget>,
}

#[derive(Default)]
struct MenuProjection {
    reserved: u32,
    consumed: u16,
    sticks: u8,
    input: NativeProjection,
}

impl MenuProjection {
    fn reserve(&mut self, source: NativeSource, held: bool) {
        use NativeSource as S;
        self.reserved |= source.bit();
        match source {
            S::LeftStickClick => {
                self.consumed |= 0x0040;
                if held {
                    self.sticks |= 0b01;
                }
            }
            S::RightStickClick => {
                self.consumed |= 0x0080;
                if held {
                    self.sticks |= 0b10;
                }
            }
            S::LeftPadTouch if held => self.reserved |= 0x3f << (S::LeftPadClick as u8),
            S::RightPadTouch if held => self.reserved |= 0x3f << (S::RightPadClick as u8),
            _ => {}
        }
    }

    fn neutralize_sticks(&self, base: &mut crate::vpad::VirtualPadState) {
        if self.sticks & 0b01 != 0 {
            base.lx = 0;
            base.ly = 0;
        }
        if self.sticks & 0b10 != 0 {
            base.rx = 0;
            base.ry = 0;
        }
    }
}
impl NativeMenuGate {
    const TRIGGERS: [NativeSource; 4] = [
        NativeSource::LeftStickClick,
        NativeSource::RightStickClick,
        NativeSource::LeftPadTouch,
        NativeSource::RightPadTouch,
    ];

    /// Use the same physically paired pads before axis tuning can zero an
    /// effective sample. A pad gesture has not ended until contact AND click
    /// are released, even when the hardware reports them on different frames.
    fn physical_held(buttons: u16, pads: [TouchpadFinger; 2]) -> u32 {
        let held = [
            buttons & 0x0040 != 0,
            buttons & 0x0080 != 0,
            pads[0].down || pads[0].click,
            pads[1].down || pads[1].click,
        ];
        Self::TRIGGERS
            .into_iter()
            .zip(held)
            .fold(0, |mask, (source, down)| mask | if down { source.bit() } else { 0 })
    }
    fn slot(page:NativeMenuPage,source:NativeSource,count:usize,sticks:[i16;4],pads:[TouchpadFinger;2])->Option<usize>{
        if !(4..=8).contains(&count){return None;}
        let (x,y)=match source {
            NativeSource::LeftStickClick|NativeSource::RightStickClick if page==NativeMenuPage::Radial=>{
                let i=if source==NativeSource::LeftStickClick{0}else{2};
                (f32::from(sticks[i])/32768.0,f32::from(sticks[i+1])/32768.0)
            }
            NativeSource::LeftPadTouch|NativeSource::RightPadTouch=>{
                let p=pads[usize::from(source==NativeSource::RightPadTouch)];
                if !p.down || !(0.0..=1.0).contains(&p.x) || !(0.0..=1.0).contains(&p.y){return None;}
                if page==NativeMenuPage::Touch {
                    let cols=count.div_ceil(2);let col=((p.x*cols as f32) as usize).min(cols-1);
                    let idx=col+usize::from(p.y>=0.5)*cols;return (idx<count).then_some(idx);
                }
                (p.x*2.0-1.0,p.y*2.0-1.0)
            }
            _=>return None,
        };
        if x*x+y*y<0.25*0.25{return None;}
        let sector=std::f32::consts::TAU/count as f32;
        Some(((x.atan2(-y)/sector).round() as i32).rem_euclid(count as i32) as usize)
    }
    fn project(
        &mut self,
        route: Option<(NativeMenuLease, &crate::input_config::NativeMenus)>,
        raw: u32,
        physical_held: u32,
        sticks: [i16; 4],
        pads: [TouchpadFinger; 2],
    ) -> MenuProjection {
        let Some((lease, menus)) = route else {
            *self = Self::default();
            return MenuProjection::default();
        };
        let configured = menus
            .values()
            .filter_map(|menu| menu.source)
            .fold(0, |mask, source| mask | source.bit());
        let held = configured & physical_held;
        let pressed = held & raw;
        if self.lease != Some(lease) {
            let ((epoch, launch, _, _), device) = lease;
            // The proof/readback revision no longer authorizes targets.
            // Only the neutral reservation can survive within this exact
            // launch and physical endpoint, and only until physical release.
            let claimed = self.lease
                .filter(|&((e, l, _, _), d)| (e, l, d) == (epoch, launch, device))
                .map_or(0, |_| self.claimed & physical_held);
            *self = Self {
                lease: Some(lease),
                claimed,
                blocked: held,
                ..Self::default()
            };
        }
        self.claimed = (self.claimed & physical_held) | held;
        self.blocked &= held;
        let mut out = MenuProjection::default();
        for source in Self::TRIGGERS {
            let bit = source.bit();
            if (configured | self.claimed) & bit != 0 {
                out.reserve(source, self.claimed & bit != 0);
            }
        }

        let previous_page = self.page;
        if let Some(source) = previous_page
            && pressed & source.bit() == 0
        {
            // Stop the target on loss of its effective trigger now, but do
            // not permit a new target on a resumed sample of the same hold.
            self.blocked |= held & source.bit();
            self.page = None;
            self.selected = None;
        }
        if pressed == 0 {
            return out;
        }
        if pressed.count_ones() != 1
            || self.blocked != 0
            || previous_page.is_some_and(|source| source.bit() != pressed)
        {
            self.blocked |= held;
            self.page = None;
            self.selected = None;
            return out;
        }
        let Some((&page, menu, source)) = menus.iter().find_map(|(page, menu)| {
            menu.source.filter(|source| source.bit() == pressed).map(|source| (page, menu, source))
        }) else {
            return out;
        };
        self.page = Some(source);
        if self.selected.is_none() {
            self.selected = Self::slot(page, source, menu.targets.len(), sticks, pads)
                .and_then(|index| menu.targets.get(index))
                .copied();
        }
        match self.selected {
            Some(NativeTarget::Lt) => out.input.full_lt = true,
            Some(NativeTarget::Rt) => out.input.full_rt = true,
            Some(target) => out.input.buttons = target.mask(),
            None => {}
        }
        out
    }
}

#[derive(Default)]
struct NativeSourceGate {
    menu:NativeMenuGate,
    trigger_stages: trigger_stages::TriggerStages,
    ring_gate: stick_ring::RingGate,
    lease: Option<((u64,u64,u64,u64),Option<u32>)>,
    scopes: Option<(serde_json::Value,Option<serde_json::Value>)>,
    admitted_sources: u32,
    held_at_change:u32,
    previous:Option<crate::vpad::VirtualPadState>,
    reset_receipts:bool,
    last_sample: Option<ActionDeviceInstant>,
    programs: NativeCommandBank,
    clocks: [native_commands::SourceClock; NativeSource::COUNT],
    contributions: [native_commands::Targets; NativeSource::COUNT],
}
#[derive(Clone,Copy,Default,Debug,PartialEq,Eq)]
struct NativeProjection {
    consumed_buttons:u16, buttons:u16, full_lt:bool, full_rt:bool,
}
impl NativeProjection {
    fn apply(self,output:&mut crate::vpad::VirtualPadState) {
        output.buttons |= self.buttons;
        if self.full_lt {output.lt=u8::MAX;}
        if self.full_rt {output.rt=u8::MAX;}
    }
}

type NativeProgramRoute<'a> = ((u64,u64,u64,u64), Option<u32>,
    Option<(&'a serde_json::Value,Option<&'a serde_json::Value>)>,
    &'a std::collections::BTreeMap<NativeSource,NativeTarget>, &'a NativeCommandBank);

impl NativeSourceGate {
    /// Each source contributes an independent target mask. Report only a
    /// newly introduced actual kernel edge unique to one source, never an
    /// existing physical/paddle/gyro/menu or other native source contribution.
    fn introduced_targets(&self, unmapped:crate::vpad::VirtualPadState,
        written:crate::vpad::VirtualPadState)->[Option<NativeTarget>;NativeSource::COUNT] {
        let mut witnesses = [None;NativeSource::COUNT];
        let Some(previous)=self.previous else{return witnesses;};
        for (i, &outputs) in self.contributions.iter().enumerate() {
            for target in NativeTarget::CHOICES {
                if !outputs.has(target) || self.contributions.iter().enumerate()
                    .any(|(j, other)| j != i && other.has(target)) { continue; }
                let edge=match target {
                    NativeTarget::Lt=>unmapped.lt<255 && previous.lt<255 && written.lt==255,
                    NativeTarget::Rt=>unmapped.rt<255 && previous.rt<255 && written.rt==255,
                    _=>target.mask() & !previous.buttons & !unmapped.buttons & written.buttons!=0
                };
                if edge { witnesses[i] = Some(target); break; }
            }
        }
        witnesses
    }

    #[cfg(test)]
    fn project(&mut self, route:Option<((u64,u64,u64,u64),&std::collections::BTreeMap<NativeSource,NativeTarget>)>, down:u32)->NativeProjection {
        let empty = NativeCommandBank::new();
        self.project_programs(route.map(|(lease, entries)| (lease,None,None,entries,&empty)), down, 0, ActionDeviceInstant::now())
    }

    fn route_identity_changed(&self, lease: ((u64,u64,u64,u64),Option<u32>),
        scopes: Option<(&serde_json::Value,Option<&serde_json::Value>)>) -> bool {
        let scope_changed=match (&self.scopes,scopes) {
            (Some((prior,old)),Some((now,legacy)))=>prior!=now || old.as_ref()!=legacy,
            (None,None)=>false,_=>true
        };
        self.lease!=Some(lease) || scope_changed
    }

    fn sample_native_sources(&mut self, route:Option<NativeProgramRoute<'_>>,
        buttons:u16, triggers:[i16;2], configs:[haptics::DualStageTriggerConfig;2],
        floor:f32, pads:[TouchpadFinger;2], stick_touch:[Option<bool>;2],
        present:[bool;2], now:ActionDeviceInstant)->(u32,u32) {
        let Some((generation,device,scopes,_,_))=route else {
            self.trigger_stages=Default::default();
            return (0,0);
        };
        // Observe the same admitted route/clock that project_programs will
        // consume. Even a legacy threshold-only binding needs fresh samples.
        let gap=self.last_sample.is_some_and(|at| now.checked_duration_since(at)
            .is_none_or(|age| age > ActionDeviceDuration::from_millis(250)));
        let boundary=self.route_identity_changed((generation,device),scopes) || gap;
        let sample=self.trigger_stages.sample_with_presence(triggers,configs,floor,boundary,present);
        let mut blocked=0;
        if sample.blocked[0] {blocked|=NativeSource::LtSoft.bit()|NativeSource::LtFull.bit();}
        if sample.blocked[1] {blocked|=NativeSource::RtSoft.bit()|NativeSource::RtFull.bit();}
        // Retire only those command clocks while awaiting real release. The
        // caller separately preserves the existing native menu reservation.
        (native_source_sample(buttons,sample.outputs,pads,stick_touch),blocked)
    }

    fn sample_stick_rings(&mut self, route:Option<NativeProgramRoute<'_>>, raw:[i16;4],
        effective:crate::vpad::VirtualPadState, menu:u8, now:ActionDeviceInstant,
        response:[haptics::StickCurveConfig;2])->(u32,u32) {
        let Some((generation,device,scopes,entries,commands))=route else {
            self.ring_gate=Default::default();
            return (0,0);
        };
        let mapped=NativeSource::RINGS.into_iter()
            .filter(|s|entries.contains_key(s)||commands.contains_key(s))
            .fold(0,|bits,s|bits|s.bit());
        let gap=self.last_sample.is_some_and(|at| now.checked_duration_since(at)
            .is_none_or(|age| age > ActionDeviceDuration::from_millis(250)));
        let boundary=self.route_identity_changed((generation,device),scopes) || gap;
        self.ring_gate.sample_with_response(raw,[[effective.lx,effective.ly],[effective.rx,effective.ry]],mapped,menu,boundary,response)
    }

    fn project_programs(&mut self, route:Option<NativeProgramRoute<'_>>, physical:u32, reserved:u32,
        now:ActionDeviceInstant)->NativeProjection {
        let Some((generation,device,scopes,entries,commands))=route else {
            *self=Self::default();return Default::default();
        };
        let lease=(generation,device);
        // A stale/missing poll or wake may not advance a paused hold/repeat
        // or preserve a previous double tap. Require real lift/re-arm.
        let command_bits=commands.keys().fold(0,|bits,source|bits|source.bit());
        let mapped=entries.keys().fold(command_bits,|bits,source|bits|source.bit());
        let logical=physical & !reserved;
        let held=logical | (physical & command_bits);
        let gap = !commands.is_empty() && self.last_sample.is_some_and(|at| now.checked_duration_since(at)
            .is_none_or(|age| age > ActionDeviceDuration::from_millis(250)));
        self.reset_receipts=self.route_identity_changed(lease,scopes) || gap;
        if self.reset_receipts {
            self.previous=None;
            self.lease=Some(lease);
            self.scopes=scopes.map(|(current,legacy)|(current.clone(),legacy.cloned()));
            self.clocks=Default::default();
            self.programs.clear();
            self.held_at_change=held;
        }
        self.last_sample=Some(now);
        // Same-scope/same-lease program edits (reordering commands or changing
        // activator parameters within <=250ms) reset only that source's clock
        // and require physical release before re-arming if currently held.
        let mut changed_programs=0;
        for source in NativeSource::all() {
            let next=commands.get(&source);
            if self.programs.get(&source)!=next {
                changed_programs|=source.bit();
                self.clocks[source as usize]=Default::default();
                match next {
                    Some(program)=>{self.programs.insert(source,program.clone());}
                    None=>{self.programs.remove(&source);}
                }
            }
        }
        // Per-source admission can disappear even while the same endpoint's
        // other mappings survive. A re-admitted held source is not a new
        // edge. Preserve the old simple masked-menu behavior, but program
        // clocks require real physical release across a reservation.
        self.held_at_change |= (mapped & !self.admitted_sources) & held;
        self.held_at_change |= changed_programs & held;
        self.held_at_change |= physical & reserved & command_bits;
        self.held_at_change &= held;
        self.admitted_sources=mapped;
        let active=logical & !self.held_at_change;
        self.contributions=Default::default();
        let mut out=NativeProjection::default();
        let mut all=native_commands::Targets::default();
        for source in NativeSource::all() {
            let entry=entries.get(&source);
            let program=commands.get(&source);
            let idx=source as usize;
            if entry.is_none() && program.is_none() {
                self.clocks[idx]=Default::default();
                continue;
            }
            // Remove only the original physical stick click. The existing
            // paddle/rear/menu/gyro/other-source contributions remain separate.
            match source { NativeSource::LeftStickClick=>out.consumed_buttons|=0x0040,
                NativeSource::RightStickClick=>out.consumed_buttons|=0x0080,_=>{} }
            let down=active & source.bit()!=0;
            let admitted=(reserved | self.held_at_change) & source.bit()==0;
            let mut targets=native_commands::Targets::default();
            if !admitted { self.clocks[idx]=Default::default(); }
            else if let Some(program)=program {
                // A malformed bank is already rejected before routing; never
                // fall through to a legacy target on an explicit program.
                targets=self.clocks[idx].sample(program,down,now);
            } else {
                self.clocks[idx]=Default::default();
                if down && let Some(&target)=entry { targets.add(target); }
            }
            self.contributions[idx]=targets;
            all.union(targets);
        }
        out.buttons=all.buttons;out.full_lt=all.lt;out.full_rt=all.rt;
        out
    }
}
/// Native mapped stages are selected by the per-endpoint trigger state;
/// the inherited analog axes still use their independent calibrated path.
fn native_source_sample(buttons:u16,triggers:[haptics::TriggerOutput;2],pads:[TouchpadFinger;2],stick_touch:[Option<bool>;2])->u32 {
    let mut bits=0;
    let mut add=|s:NativeSource,on:bool|if on{bits |= s.bit();};
    for (axis,full,soft) in [(0,NativeSource::LtFull,NativeSource::LtSoft),(1,NativeSource::RtFull,NativeSource::RtSoft)] {
        add(full,triggers[axis].full_active);
        add(soft,triggers[axis].soft_active);
    }
    add(NativeSource::LeftStickClick,buttons&0x0040!=0);
    add(NativeSource::RightStickClick,buttons&0x0080!=0);
    add(NativeSource::LeftStickTouch,stick_touch[0]==Some(true));
    add(NativeSource::RightStickTouch,stick_touch[1]==Some(true));
    for (i,p) in pads.into_iter().enumerate() {
        let b=8+6*i;
        add(NativeSource::ROWS[b],p.click);
        add(NativeSource::ROWS[b+1],p.down);
        if p.down && p.x.is_finite() && p.y.is_finite() && (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y) {
            let (x,y)=(p.x-0.5,p.y-0.5);
            if x.abs().max(y.abs())>=0.25 {
                let dir=if y.abs()>=x.abs(){if y<0.0{2}else{3}}else if x<0.0{4}else{5};
                add(NativeSource::ROWS[b+dir],true);
            }
        }
    }
    bits
}

// A missing/failed sample is not a physical lift, even for hold/release or
// toggle programs. Arm contact and click independently only after a real
// released report on this exact route. Retire on capability or lease loss.
#[derive(Default)]
struct NativeTouchGate {
    lease:Option<((u64,u64,u64,u64),u32)>,
    scopes:Option<(serde_json::Value,Option<serde_json::Value>)>,
    contact_armed:[bool;3],click_armed:[bool;3],
    last:Option<ActionDeviceInstant>,
}
fn touch_sources(side:usize)->[NativeSource;6] {
    if side==2{NativeSource::SINGLE}else{
        std::array::from_fn(|i|NativeSource::ROWS[8+6*side+i])
    }
}
fn touch_direction(p:TouchpadFinger)->Option<usize>{
    if !p.down || !p.x.is_finite() || !p.y.is_finite()
        || !(0.0..=1.0).contains(&p.x) || !(0.0..=1.0).contains(&p.y){return None;}
    let(x,y)=(p.x-0.5,p.y-0.5);
    (x.abs().max(y.abs())>=0.25).then(||if y.abs()>=x.abs(){if y<0.0{2}else{3}}else if x<0.0{4}else{5})
}
fn touch_bits(side:usize,p:TouchpadFinger)->u32{
    let rows=touch_sources(side);
    (if p.click{rows[0].bit()}else{0}) | (if p.down{rows[1].bit()}else{0})
        | touch_direction(p).map_or(0,|i|rows[i].bit())
}
impl NativeTouchGate {
    fn revoke(&mut self){*self=Self::default();}
    fn sample(&mut self,lease:Option<((u64,u64,u64,u64),u32)>,
        scopes:Option<(&serde_json::Value,Option<&serde_json::Value>)>,caps:NativeTouchCapabilities,
        physical:[TouchpadFinger;3],now:ActionDeviceInstant)->([TouchpadFinger;3],u32){
        let changed=match (&self.scopes,scopes){
            (Some((a,b)),Some((x,y)))=>a!=x || b.as_ref()!=y,
            (None,None)=>false,_=>true,
        };
        if lease.is_none() || self.lease!=lease || changed || self.last.is_none_or(|at|
            now.checked_duration_since(at).is_none_or(|age|age>ActionDeviceDuration::from_millis(250))){
            self.contact_armed=[false;3];self.click_armed=[false;3];
            self.scopes=scopes.map(|(a,b)|(a.clone(),b.cloned()));
        }
        self.lease=lease;self.last=Some(now);
        let mut out=[TouchpadFinger::default();3];let mut blocked=0;
        for i in 0..3 {
            let rows=touch_sources(i);
            let contact=lease.is_some() && caps.supports_mode(i);
            let click=lease.is_some() && caps.supports(rows[0]);
            if !contact{self.contact_armed[i]=false;}
            if !click{self.click_armed[i]=false;}
            if contact && self.contact_armed[i] {
                out[i]=TouchpadFinger{click:false,..physical[i]};
            }else{
                blocked|=rows[1..].iter().fold(0,|m,s|m|s.bit());
                if contact && !physical[i].down{self.contact_armed[i]=true;}
            }
            if click && self.click_armed[i]{out[i].click=physical[i].click;}
            else{
                blocked|=rows[0].bit();
                if click && !physical[i].click{self.click_armed[i]=true;}
            }
        }
        (out,blocked)
    }
    /// Manual source bindings/programs and menus always precede new mode
    /// fallback. Physical right-axis output wins; no output beyond native pad.
    fn project_modes(&mut self,tuning:Option<ScopedAxisTuning>,pads:[TouchpadFinger;3],
        reserved:u32,mapped:u32,sticks_reserved:u8,physical_neutral:bool,
        base:&mut crate::vpad::VirtualPadState)->u16 {
        let mut fallback_buttons=0;
        if let Some(tuning)=tuning {
            for (i,mode) in tuning.touch_modes.into_iter().enumerate(){
                let rows=touch_sources(i);
                let mask=rows[1..].iter().fold(0,|m,s|m|s.bit());
                if mode==NativeTouchMode::Directions {
                    if let Some(dir)=touch_direction(pads[i]) {
                        // Direction-specific explicit mapping (including Unbound)
                        // shadows the fallback; a menu reservation owns the pad.
                        if (reserved&mask)==0 && (mapped&rows[dir].bit())==0{
                            let button=[0,0,1,2,4,8][dir];
                            let oppose=[0,0,2,1,8,4][dir];
                            if base.buttons&oppose==0{fallback_buttons|=button;}
                        }
                    }
                }else if i==1 && mode==NativeTouchMode::RightStick
                    && (reserved&mask)==0 && (mapped&mask)==0
                    && sticks_reserved&0b10==0 && physical_neutral && pads[i].down
                    && (0.0..=1.0).contains(&pads[i].x) && (0.0..=1.0).contains(&pads[i].y){
                    // The real right-pad gain/inversion was already applied by
                    // NativeAxisGate; never apply physical-stick tuning again.
                    base.rx=((pads[i].x-0.5)*65534.0).round() as i16;
                    base.ry=(-(pads[i].y-0.5)*65534.0).round() as i16;
                }
            }
        }
        // A lost/lifted/revoked virtual analog hold has no retained value.
        // Base is freshly rebuilt from physical input every frame.
        if fallback_buttons&3==3{fallback_buttons&=!3;}
        if fallback_buttons&12==12{fallback_buttons&=!12;}
        base.buttons|=fallback_buttons;
        fallback_buttons
    }
}

#[test]
fn w52_touch_sources_probe_count_click_slots_and_failed_sample(){
    use NativeSource as S;
    let (mut single,slots)=sdl_dyn::native_touch_layout(Some(1),false);
    assert_eq!(slots,&[(2,0,20)]);
    single.contact[2]=true;
    assert!(single.supports(S::SinglePadUp) && single.supports(S::SinglePadTouch));
    assert!(!single.supports(S::SinglePadClick) && !single.supports(S::LeftPadTouch));
    single.click[2]=true;assert!(single.supports(S::SinglePadClick));
    assert_eq!(sdl_dyn::native_touch_layout(Some(2),true).1,&[(0,0,20),(1,1,21)]);
    for count in [None,Some(-1),Some(0),Some(2),Some(3)]{
        let (caps,sides)=sdl_dyn::native_touch_layout(count,false);
        assert!(sides.is_empty());
        let readout=NativeTouchReadout::from_capabilities(caps);
        assert_eq!(readout.surface(),NativeTouchSurfaceEvidence::Unverified,
            "raw zero, missing, failed or not side-addressable is not a proved absence");
        assert_eq!(readout.capabilities(),caps);
    }
    assert_eq!(NativeTouchReadout::from_capabilities(single).surface(),NativeTouchSurfaceEvidence::Present);
    assert_eq!(NativeTouchReadout::from_capabilities(sdl_dyn::native_touch_layout(Some(2),true).0).surface(),
        NativeTouchSurfaceEvidence::Present);
    assert!(sdl_dyn::native_touch_contact(0,|_|Some((false,0.0,0.0))).is_none());
    assert!(sdl_dyn::native_touch_contact(2,|i|(i==0).then_some((true,0.1,0.5))).is_none());
    assert!(sdl_dyn::native_touch_contact(1,|_|Some((true,f32::NAN,0.5))).is_none());
    let sample=sdl_dyn::native_touch_contact(2,|i|Some((i==1,0.5,0.5))).unwrap();
    assert_eq!(touch_bits(2,sample),S::SinglePadTouch.bit());
    for (x,y,source) in [(0.5,0.0,S::SinglePadUp),(0.5,1.0,S::SinglePadDown),
        (0.0,0.5,S::SinglePadLeft),(1.0,0.5,S::SinglePadRight)]{
        let p=TouchpadFinger{down:true,click:true,x,y};
        assert_eq!(touch_bits(2,p),source.bit()|S::SinglePadTouch.bit()|S::SinglePadClick.bit());
    }
}

#[test]
fn w53_touch_readout_exact_roster_keeps_verified_topology_and_unproven_zero_separate(){
    use NativeTouchSurfaceEvidence as E;
    let now=ActionDeviceInstant::now();
    let ms=ActionDeviceDuration::from_millis;
    let a=NativeEndpoint{id:"same-model-a".into(),generation:7,vendor:1,product:2,epoch:"fixture".into(),gyro_source:None};
    let b=NativeEndpoint{id:"same-model-b".into(),generation:8,..a.clone()};
    let paired=NativeTouchCapabilities{paired:true,contact:[true,true,false],click:[true,true,false],..Default::default()};
    let positive=NativeTouchReadout::from_capabilities(paired);
    // Independent synthetic complete zero witness, deliberately not the
    // current SDL producer. Product cannot manufacture this from count=0.
    let independent_zero=NativeTouchReadout{capabilities:Default::default(),surface:E::ConfirmedAbsent};
    let unknown=NativeTouchReadout::from_capabilities(Default::default());
    let roster=(now,vec![a.clone(),b.clone()]);
    let positive_and_zero=(now,vec![(a.clone(),positive),(b.clone(),independent_zero)]);
    let exact=|endpoint:&NativeEndpoint,observed:&NativeTouchSnapshot,t|
        current_native_touch_readout(endpoint,t,&roster,observed);
    assert_eq!(exact(&a,&positive_and_zero,now),Some(positive));
    assert_eq!(exact(&b,&positive_and_zero,now),Some(independent_zero));
    assert_eq!(exact(&b,&positive_and_zero,now+ms(251)),None);
    assert_eq!(exact(&b,&(now+ms(1),positive_and_zero.1.clone()),now+ms(1)),None);
    assert_eq!(exact(&b,&(now,vec![(a.clone(),positive)]),now),None);
    assert_eq!(exact(&b,&(now,vec![(b.clone(),unknown)]),now),Some(unknown));
    assert_eq!(unknown.surface(),E::Unverified);
    let replacement=NativeEndpoint{generation:9,..b.clone()};
    assert_eq!(exact(&replacement,&positive_and_zero,now),None);
    let wrong_epoch=NativeEndpoint{epoch:"next-fixture".into(),..b.clone()};
    assert_eq!(exact(&wrong_epoch,&positive_and_zero,now),None);
    let ambiguous=(now,vec![(b.clone(),independent_zero),(b.clone(),unknown)]);
    assert_eq!(exact(&b,&ambiguous,now),None);
    // The existing action-gate projection never obtains a new capability
    // from negative or unverified evidence.
    for result in [independent_zero,unknown]{
        assert!(!result.capabilities().supports(NativeSource::LeftPadTouch));
        assert!(!result.capabilities().supports_mode(2));
    }
}

#[test]
fn w52_touch_sources_independent_release_failure_generation_and_program_slots(){
    use NativeSource as S;
    let now=ActionDeviceInstant::now();
    let mut gate=NativeTouchGate::default();
    let mut caps=NativeTouchCapabilities{single:true,contact:[false,false,true],click:[false,false,true],..Default::default()};
    let mut p=[TouchpadFinger::default();3];let lease=Some(((1,2,3,4),5));
    let scope=serde_json::json!({"fixture":1});let other=serde_json::json!({"fixture":2});
    let scopes=Some((&scope,None));
    let (_,blocked)=gate.sample(lease,scopes,caps,p,now);
    assert_ne!(blocked&S::SinglePadTouch.bit(),0);
    p[2]=TouchpadFinger{down:true,click:true,x:1.0,y:0.5};
    let (armed,b)=gate.sample(lease,scopes,caps,p,now);
    assert_eq!(b&S::SinglePadClick.bit(),0);
    let bits=touch_bits(2,armed[2]);assert_ne!(bits&S::SinglePadRight.bit(),0);
    let targets=std::collections::BTreeMap::from([(S::SinglePadClick,NativeTarget::R3),(S::LeftPadClick,NativeTarget::A)]);
    let mut sources=NativeSourceGate::default();
    let program=Some(((1,2,3,4),&targets));
    assert_eq!(sources.project(program,0).buttons,0);
    assert_eq!(sources.project(program,bits).buttons,NativeTarget::R3.mask());
    caps.contact[2]=false;
    let (failed,blocked)=gate.sample(lease,scopes,caps,p,now);
    assert_eq!(touch_bits(2,failed[2]),S::SinglePadClick.bit()); // independent proved button only
    assert_ne!(blocked&S::SinglePadRight.bit(),0);
    caps.contact[2]=true;
    assert!(!gate.sample(lease,scopes,caps,p,now).0[2].down);
    p[2]=TouchpadFinger::default();gate.sample(lease,scopes,caps,p,now);
    p[2].down=true;p[2].x=1.0;p[2].y=0.5;
    assert!(gate.sample(lease,scopes,caps,p,now).0[2].down);
    assert!(!gate.sample(lease,Some((&other,None)),caps,p,now).0[2].down);
    assert!(!gate.sample(Some(((1,2,3,4),6)),scopes,caps,p,now).0[2].down);
    assert!(!gate.sample(None,None,caps,p,now).0[2].down);
    p[2]=TouchpadFinger::default();gate.sample(lease,scopes,caps,p,now);
    p[2].down=true;p[2].x=0.8;p[2].y=0.5;
    assert!(gate.sample(lease,scopes,caps,p,now).0[2].down);
    assert!(!gate.sample(lease,scopes,caps,p,now+ActionDeviceDuration::from_millis(251)).0[2].down);
}

#[test]
fn w52_touch_sources_explicit_dual_modes_continuous_gain_manual_priority_and_lift(){
    use NativeTouchMode::*;use NativeSource as S;
    let mut gate=NativeTouchGate::default();
    let now=ActionDeviceInstant::now();
    let lease=(1,2,3,4);
    let mut axis=NativeAxisGate::default();
    let t=ScopedAxisTuning{right_pad_gain_pct:50,right_pad_invert_y:true,
        touch_modes:[Directions,RightStick,Inherit],..Default::default()};
    let mut pair=[TouchpadFinger::default();2];
    let mut out=crate::vpad::VirtualPadState::default();
    axis.project(Some((lease,t)),&mut out,&mut pair); // real neutral sample
    pair=[TouchpadFinger{down:true,x:0.0,y:0.5,..Default::default()},
        TouchpadFinger{down:true,click:true,x:1.0,y:0.0}];
    axis.project(Some((lease,t)),&mut out,&mut pair);
    let pads=[pair[0],pair[1],TouchpadFinger::default()];
    let b=gate.project_modes(Some(t),pads,0,S::RightPadClick.bit(),0,true,&mut out);
    assert_eq!(b,4);assert_eq!(out.buttons&4,4);
    assert_eq!((out.rx,out.ry),(16384,-16384)); // once, continuous nonbinary
    let mut physical=crate::vpad::VirtualPadState{rx:7000,ry:-4000,..Default::default()};
    gate.project_modes(Some(t),pads,0,0,0,false,&mut physical);
    assert_eq!((physical.rx,physical.ry),(7000,-4000));
    let mut manual=crate::vpad::VirtualPadState::default();
    gate.project_modes(Some(t),pads,0,S::LeftPadLeft.bit()|S::RightPadTouch.bit(),0,true,&mut manual);
    assert_eq!(manual,Default::default());
    let mut reserved=crate::vpad::VirtualPadState::default();
    gate.project_modes(Some(t),pads,S::LeftPadTouch.bit()|S::RightPadTouch.bit(),0,0,true,&mut reserved);
    assert_eq!(reserved,Default::default());
    let mut lifted=crate::vpad::VirtualPadState::default();
    gate.project_modes(Some(t),[TouchpadFinger::default();3],0,0,0,true,&mut lifted);
    assert_eq!(lifted,Default::default());
    let mut old=crate::vpad::VirtualPadState::default();
    gate.project_modes(Some(ScopedAxisTuning{right_pad_gain_pct:50,..Default::default()}),pads,0,0,0,true,&mut old);
    assert_eq!(old,Default::default());
    // A missing click capability must not block independently proved contact.
    let caps=NativeTouchCapabilities{paired:true,contact:[true,true,false],..Default::default()};
    let _=gate.sample(Some((lease,5)),None,caps,[TouchpadFinger::default();3],now);
    let (gated,blocked)=gate.sample(Some((lease,5)),None,caps,pads,now);
    let mut contact_only=crate::vpad::VirtualPadState::default();
    gate.project_modes(Some(t),gated,blocked,0,0,true,&mut contact_only);
    assert_eq!(contact_only.buttons&4,4);assert_ne!(contact_only.rx,0);
}
/// Build a [`crate::vpad::VirtualPadState`] applying calibration, ergonomics stick curves,
/// dual-stage triggers, and per-game back-paddle remapping.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_virtual_pad_state(
    buttons: u16, paddles: impl Into<PaddleSample>, sticks: [i16; 4], triggers: [i16; 2],
    cal: &PadCalibration, ergo: &haptics::ControllerErgonomicsProfile,
    game_cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    paddle_mapping: Option<reorder::PaddleMapping>, gyro_output: Option<gyro::GyroOutput>,
) -> crate::vpad::VirtualPadState {
    build_virtual_pad_state_with_deadzone(buttons, paddles, sticks, triggers, cal, ergo,
        game_cfg, (game_cfg.map(crate::input_config::GameControllerRuntimeConfig::stick_deadzone_f32),game_cfg.and_then(|g|g.effective_trigger_curve(false))),
        paddle_mapping, gyro_output)
}

#[allow(clippy::too_many_arguments)]
fn build_virtual_pad_state_with_deadzone(
    buttons: u16,
    paddles: impl Into<PaddleSample>,
    sticks: [i16; 4],
    triggers: [i16; 2],
    cal: &PadCalibration,
    ergo: &haptics::ControllerErgonomicsProfile,
    game_cfg: Option<&crate::input_config::GameControllerRuntimeConfig>,
    (game_dz,game_trig): (Option<f32>,Option<crate::input_config::TriggerCurvePreset>),
    paddle_mapping: Option<reorder::PaddleMapping>,
    gyro_output: Option<gyro::GyroOutput>,
) -> crate::vpad::VirtualPadState {
    let c = cal.clamped();
    let effective = paddles.into().effective;
    let paddle_mask = game_cfg.map_or(0, |g| g.legacy_paddle_mask(rear_programs(Some(g)).unowned(effective)));
    let mapped_buttons =
        (if c.nintendo_layout { shm::swap_nintendo_buttons(buttons) } else { buttons }) | paddle_mask;
    let mapped_buttons = runtime_configured_paddles(game_cfg, paddle_mapping, mapped_buttons, effective);
    let raw_lx = (sticks[0] as f32 / 32767.0).clamp(-1.0, 1.0);
    let raw_ly = (sticks[1] as f32 / 32767.0).clamp(-1.0, 1.0);
    let raw_rx = (sticks[2] as f32 / 32767.0).clamp(-1.0, 1.0);
    let raw_ry = (sticks[3] as f32 / 32767.0).clamp(-1.0, 1.0);
    let raw_lt = (triggers[0].max(0) as f32 / 32767.0).clamp(0.0, 1.0);
    let raw_rt = (triggers[1].max(0) as f32 / 32767.0).clamp(0.0, 1.0);
    let (lx, ly) = apply_stick_ergonomics(raw_lx, raw_ly, c.left_deadzone, ergo.left_stick, game_dz);
    let (rx, ry) = apply_stick_ergonomics(raw_rx, raw_ry, c.right_deadzone, ergo.right_stick, game_dz);
    let lt = apply_trigger_ergonomics(raw_lt, c.trigger_threshold, ergo.left_trigger, game_trig);
    let rt = apply_trigger_ergonomics(raw_rt, c.trigger_threshold, ergo.right_trigger, game_trig);
    let to_i16 = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8;
    let mut live = LiveInput { buttons: mapped_buttons, lt, rt, lx, ly, rx, ry, ..Default::default() };
    if c.gyro_enabled { apply_gyro_to_pad(gyro_output, &mut live); }
    crate::vpad::VirtualPadState {
        buttons: live.buttons,
        lx: to_i16(live.lx),
        ly: to_i16(live.ly),
        rx: to_i16(live.rx),
        ry: to_i16(live.ry),
        lt: to_u8(lt),
        rt: to_u8(rt),
    }
}

#[cfg(test)]
#[test]
fn w52_sparse_stick_deadzone_reaches_both_builders_without_other_overrides() {
    let cal = PadCalibration { left_deadzone: 0.22, right_deadzone: 0.18, ..Default::default() };
    let ergo = haptics::ControllerErgonomicsProfile::default();
    let live = |dz| build_live_input_runtime_with_deadzone(
        0, false, false, [false; 4], 0.15, 0.0, 0.15, 0.0, 0.43, 0.72,
        [0.0; 3], [0.0; 3], false, &cal, &ergo, Default::default(), None, (dz,None), None);
    let pad = |dz| build_virtual_pad_state_with_deadzone(
        0, [false; 4], [4915, 0, 4915, 0], [14090, 23592], &cal, &ergo, None, (dz,None), None, None);
    let inherited = live(None);
    let explicit = live(Some(0.10));
    assert_eq!((inherited.lx, inherited.rx), (0.0, 0.0));
    assert!(explicit.lx > 0.0 && explicit.rx > 0.0);
    assert_eq!((inherited.lt, inherited.rt, inherited.buttons), (explicit.lt, explicit.rt, explicit.buttons));
    let inherited = pad(None);
    let explicit = pad(Some(0.10));
    assert_eq!((inherited.lx, inherited.rx), (0, 0));
    assert!(explicit.lx > 0 && explicit.rx > 0);
    assert_eq!((inherited.lt, inherited.rt, inherited.buttons), (explicit.lt, explicit.rt, explicit.buttons));
}

// ------------------------------------------------------------ Shared SDL3 loader

mod sdl_dyn {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::OnceLock;

    pub const INIT_GAMEPAD: u32 = 0x2000;
    pub const INIT_HAPTIC: u32 = 0x1000;
    pub const SENSOR_ACCEL: i32 = 1;
    pub const SENSOR_GYRO: i32 = 2;

    pub type Gp = *mut c_void;

    // Optional SDL3 properties are capability observations, never a test write.
    pub fn has_rumble(sdl: &Sdl, gp: Gp) -> bool {
        let (Some(props), Some(boolean)) = (sdl.gamepad_properties, sdl.boolean_property) else { return false; };
        let id = unsafe { props(gp) };
        id != 0 && unsafe { boolean(id, c"SDL.joystick.cap.rumble".as_ptr(), false) }
    }

    pub fn serial(sdl: &Sdl, gp: Gp) -> Option<String> {
        let value = cstr_lossy(unsafe { sdl.get_serial?(gp) });
        (!value.trim().is_empty()).then_some(value)
    }

    pub struct Sdl {
        pub set_hint: unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
        pub init: unsafe extern "C" fn(u32) -> bool,
        pub init_subsystem: Option<unsafe extern "C" fn(u32) -> bool>,
        pub quit_subsystem: unsafe extern "C" fn(u32),
        pub pump_events: Option<unsafe extern "C" fn()>,
        pub get_error: unsafe extern "C" fn() -> *const c_char,
        pub free: unsafe extern "C" fn(*mut c_void),
        #[cfg_attr(not(windows), allow(dead_code))]
        pub set_joystick_events: unsafe extern "C" fn(bool),
        #[cfg_attr(not(windows), allow(dead_code))]
        pub set_gamepad_events: unsafe extern "C" fn(bool),
        pub get_gamepads: unsafe extern "C" fn(*mut i32) -> *mut u32,
        pub type_for_id: unsafe extern "C" fn(u32) -> i32,
        pub vendor_for_id: unsafe extern "C" fn(u32) -> u16,
        pub product_for_id: Option<unsafe extern "C" fn(u32) -> u16>,
        pub name_for_id: unsafe extern "C" fn(u32) -> *const c_char,
        pub open: unsafe extern "C" fn(u32) -> Gp,
        pub close: unsafe extern "C" fn(Gp),
        pub connected: unsafe extern "C" fn(Gp) -> bool,
        pub update: unsafe extern "C" fn(),
        pub button: unsafe extern "C" fn(Gp, i32) -> bool,
        pub has_button: Option<unsafe extern "C" fn(Gp, i32) -> bool>,
        lock_joysticks: Option<unsafe extern "C" fn()>,
        unlock_joysticks: Option<unsafe extern "C" fn()>,
        pub axis: unsafe extern "C" fn(Gp, i32) -> i16,
        pub has_axis: Option<unsafe extern "C" fn(Gp, i32) -> bool>,
        pub rumble: unsafe extern "C" fn(Gp, u16, u16, u32) -> bool,
        pub has_sensor: Option<unsafe extern "C" fn(Gp, i32) -> bool>,
        pub set_sensor_enabled: Option<unsafe extern "C" fn(Gp, i32, bool) -> bool>,
        pub get_sensor_data: Option<unsafe extern "C" fn(Gp, i32, *mut f32, i32) -> bool>,
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        set_event_enabled: Option<unsafe extern "C" fn(u32, bool)>,
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        peep_events: Option<unsafe extern "C" fn(*mut SdlEvent, i32, i32, u32, u32) -> i32>,
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        flush_event: Option<unsafe extern "C" fn(u32)>,
        pub connection_state: Option<unsafe extern "C" fn(Gp) -> i32>,
        pub power_info: Option<unsafe extern "C" fn(Gp, *mut i32) -> i32>,
        pub get_path: Option<unsafe extern "C" fn(Gp) -> *const c_char>,
        pub gamepad_id: Option<unsafe extern "C" fn(Gp) -> u32>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub path_for_gamepad_id: Option<unsafe extern "C" fn(u32) -> *const c_char>,
        pub get_serial: Option<unsafe extern "C" fn(Gp) -> *const c_char>,
        pub gamepad_properties: Option<unsafe extern "C" fn(Gp) -> u32>,
        pub boolean_property: Option<unsafe extern "C" fn(u32, *const c_char, bool) -> bool>,
        pub add_mappings_from_file: Option<unsafe extern "C" fn(*const c_char) -> i32>,
        pub add_mapping: Option<unsafe extern "C" fn(*const c_char) -> i32>,
        pub get_mapping: Option<unsafe extern "C" fn(Gp) -> *mut c_char>,
        pub get_mapping_for_id: Option<unsafe extern "C" fn(u32) -> *mut c_char>,
        pub get_joysticks: Option<unsafe extern "C" fn(*mut i32) -> *mut u32>,
        pub joystick_name_for_id: Option<unsafe extern "C" fn(u32) -> *const c_char>,
        pub joystick_vendor_for_id: Option<unsafe extern "C" fn(u32) -> u16>,
        pub joystick_product_for_id: Option<unsafe extern "C" fn(u32) -> u16>,
        pub num_touchpads: Option<unsafe extern "C" fn(Gp) -> i32>,
        pub num_touchpad_fingers: Option<unsafe extern "C" fn(Gp, i32) -> i32>,
        pub touchpad_finger: Option<unsafe extern "C" fn(Gp, i32, i32, *mut bool, *mut f32, *mut f32, *mut f32) -> bool>,
    }

    unsafe impl Send for Sdl {}
    unsafe impl Sync for Sdl {}

    #[cfg(windows)]
    fn load_lib() -> Option<*mut c_void> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        }
        const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;
        let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let mut candidates = vec![exe_dir.join("SDL3.dll")];
        if cfg!(debug_assertions) {
            let mut cur = exe_dir.as_path();
            for _ in 0..4 {
                candidates.push(cur.join("vendor").join("sdl3").join("SDL3.dll"));
                let Some(parent) = cur.parent() else { break };
                cur = parent;
            }
        }
        let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
            tracing::warn!("controllers: SDL3.dll not found next to the app; falling back to XInput only");
            return None;
        };
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if m.is_null() {
            tracing::warn!("controllers: couldn't load {}", path.display());
            return None;
        }
        tracing::info!("controllers: loaded {}", path.display());
        Some(m)
    }

    #[cfg(windows)]
    unsafe fn sym(m: *mut c_void, name: *const c_char) -> *mut c_void {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        unsafe { GetProcAddress(m, name) }
    }

    #[cfg(not(windows))]
    fn load_lib() -> Option<*mut c_void> {
        use std::ffi::CString;
        let mut candidates: Vec<CString> = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            for name in ["libSDL3.so.0", "libSDL3.so"] {
                let p = dir.join(name);
                if p.is_file()
                    && let Ok(c) = CString::new(p.to_string_lossy().as_bytes())
                {
                    candidates.push(c);
                }
            }
        }
        candidates.push(CString::new("libSDL3.so.0").unwrap());
        candidates.push(CString::new("libSDL3.so").unwrap());
        for c in candidates {
            let m = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !m.is_null() {
                return Some(m);
            }
        }
        tracing::info!("controllers: libSDL3 not found; using Linux sysfs/evdev fallback");
        None
    }

    #[cfg(not(windows))]
    unsafe fn sym(m: *mut c_void, name: *const c_char) -> *mut c_void {
        unsafe { libc::dlsym(m, name) }
    }

    fn load_sdl() -> Option<Sdl> {
        let m = load_lib()?;
        macro_rules! f {
            ($name:literal) => {{
                let p = unsafe { sym(m, concat!($name, "\0").as_ptr().cast()) };
                if p.is_null() {
                    tracing::warn!("controllers: SDL3 library has no {}", $name);
                    return None;
                }
                unsafe { std::mem::transmute::<*mut c_void, _>(p) }
            }};
        }
        macro_rules! opt {
            ($name:literal) => {{
                let p = unsafe { sym(m, concat!($name, "\0").as_ptr().cast()) };
                if p.is_null() { None } else { Some(unsafe { std::mem::transmute::<*mut c_void, _>(p) }) }
            }};
        }
        Some(Sdl {
            set_hint: f!("SDL_SetHint"),
            init: f!("SDL_Init"),
            init_subsystem: opt!("SDL_InitSubSystem"),
            quit_subsystem: f!("SDL_QuitSubSystem"),
            pump_events: opt!("SDL_PumpEvents"),
            get_error: f!("SDL_GetError"),
            free: f!("SDL_free"),
            set_joystick_events: f!("SDL_SetJoystickEventsEnabled"),
            set_gamepad_events: f!("SDL_SetGamepadEventsEnabled"),
            get_gamepads: f!("SDL_GetGamepads"),
            type_for_id: f!("SDL_GetGamepadTypeForID"),
            vendor_for_id: f!("SDL_GetGamepadVendorForID"),
            product_for_id: opt!("SDL_GetGamepadProductForID"),
            name_for_id: f!("SDL_GetGamepadNameForID"),
            open: f!("SDL_OpenGamepad"),
            close: f!("SDL_CloseGamepad"),
            connected: f!("SDL_GamepadConnected"),
            update: f!("SDL_UpdateGamepads"),
            button: f!("SDL_GetGamepadButton"),
            has_button: opt!("SDL_GamepadHasButton"),
            lock_joysticks: opt!("SDL_LockJoysticks"),
            unlock_joysticks: opt!("SDL_UnlockJoysticks"),
            axis: f!("SDL_GetGamepadAxis"),
            has_axis: opt!("SDL_GamepadHasAxis"),
            rumble: f!("SDL_RumbleGamepad"),
            has_sensor: opt!("SDL_GamepadHasSensor"),
            set_sensor_enabled: opt!("SDL_SetGamepadSensorEnabled"),
            get_sensor_data: opt!("SDL_GetGamepadSensorData"),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            set_event_enabled: opt!("SDL_SetEventEnabled"),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            peep_events: opt!("SDL_PeepEvents"),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            flush_event: opt!("SDL_FlushEvent"),
            connection_state: opt!("SDL_GetGamepadConnectionState"),
            power_info: opt!("SDL_GetGamepadPowerInfo"),
            get_path: opt!("SDL_GetGamepadPath"),
            gamepad_id: opt!("SDL_GetGamepadID"),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            path_for_gamepad_id: opt!("SDL_GetGamepadPathForID"),
            get_serial: opt!("SDL_GetGamepadSerial"),
            gamepad_properties: opt!("SDL_GetGamepadProperties"),
            boolean_property: opt!("SDL_GetBooleanProperty"),
            add_mappings_from_file: opt!("SDL_AddGamepadMappingsFromFile"),
            add_mapping: opt!("SDL_AddGamepadMapping"),
            get_mapping: opt!("SDL_GetGamepadMapping"),
            get_mapping_for_id: opt!("SDL_GetGamepadMappingForID"),
            get_joysticks: opt!("SDL_GetJoysticks"),
            joystick_name_for_id: opt!("SDL_GetJoystickNameForID"),
            joystick_vendor_for_id: opt!("SDL_GetJoystickVendorForID"),
            joystick_product_for_id: opt!("SDL_GetJoystickProductForID"),
            num_touchpads: opt!("SDL_GetNumGamepadTouchpads"),
            num_touchpad_fingers: opt!("SDL_GetNumGamepadTouchpadFingers"),
            touchpad_finger: opt!("SDL_GetGamepadTouchpadFinger"),
        })
    }

    /// Load optional user-supplied SDL gamepad mappings from
    /// `<config_dir>/gamecontrollerdb.txt`, `SDL_GAMECONTROLLERCONFIG_FILE`,
    /// and `SDL_GAMECONTROLLERCONFIG`.
    pub fn load_user_mappings(sdl: &Sdl) {
        use std::ffi::CString;
        if let Some(add_file) = sdl.add_mappings_from_file {
            let mut paths = vec![crate::store::config_dir().join("gamecontrollerdb.txt")];
            if let Some(env_file) = std::env::var_os("SDL_GAMECONTROLLERCONFIG_FILE") {
                paths.push(std::path::PathBuf::from(env_file));
            }
            for path in paths {
                if !path.is_file() {
                    continue;
                }
                if let Ok(cpath) = CString::new(path.to_string_lossy().as_bytes()) {
                    let added = unsafe { add_file(cpath.as_ptr()) };
                    if added >= 0 {
                        tracing::info!("controllers: loaded {added} SDL mapping(s) from {}", path.display());
                    } else {
                        tracing::warn!("controllers: failed loading mappings from {}: {}", path.display(), cstr_lossy(unsafe { (sdl.get_error)() }));
                    }
                }
            }
        }
        if let Some(add_one) = sdl.add_mapping
            && let Ok(env_cfg) = std::env::var("SDL_GAMECONTROLLERCONFIG")
        {
            let mut count = 0usize;
            for line in env_cfg.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                if let Ok(c) = CString::new(line)
                    && unsafe { add_one(c.as_ptr()) } >= 0
                {
                    count += 1;
                }
            }
            if count > 0 {
                tracing::info!("controllers: loaded {count} SDL mapping(s) from SDL_GAMECONTROLLERCONFIG");
            }
        }
    }

    pub fn mapping_for_gamepad(sdl: &Sdl, gp: Gp) -> Option<String> {
        let f = sdl.get_mapping?;
        let p = unsafe { f(gp) };
        if p.is_null() {
            return None;
        }
        let s = cstr_lossy(p);
        unsafe { (sdl.free)(p.cast()) };
        (!s.is_empty()).then_some(s)
    }

    pub fn mapping_for_id(sdl: &Sdl, id: u32) -> Option<String> {
        let f = sdl.get_mapping_for_id?;
        let p = unsafe { f(id) };
        if p.is_null() {
            return None;
        }
        let s = cstr_lossy(p);
        unsafe { (sdl.free)(p.cast()) };
        (!s.is_empty()).then_some(s)
    }

    #[cfg(not(windows))]
    pub fn add_mapping(sdl: &Sdl, mapping: &str) -> bool {
        let Some(add_one) = sdl.add_mapping else {
            return false;
        };
        let Ok(c) = std::ffi::CString::new(mapping) else {
            return false;
        };
        unsafe { add_one(c.as_ptr()) >= 0 }
    }

    /// Log any connected raw SDL joystick that did not match a gamepad mapping
    /// so users/maintainers can see exact VID:PID details in `aurora.log`.
    pub fn log_unmapped_joysticks(sdl: &Sdl, mapped_ids: &[u32], seen: &mut std::collections::HashSet<u32>) {
        let Some(get_joys) = sdl.get_joysticks else { return };
        let mut n = 0;
        let ids = unsafe { get_joys(&mut n) };
        if ids.is_null() {
            return;
        }
        let list: Vec<u32> = unsafe { std::slice::from_raw_parts(ids, n.max(0) as usize) }.to_vec();
        unsafe { (sdl.free)(ids.cast()) };
        seen.retain(|id| list.contains(id));
        for id in list {
            if mapped_ids.contains(&id) || !seen.insert(id) {
                continue;
            }
            let name = sdl.joystick_name_for_id.map(|f| cstr_lossy(unsafe { f(id) })).unwrap_or_default();
            let vid = sdl.joystick_vendor_for_id.map_or(0, |f| unsafe { f(id) });
            let pid = sdl.joystick_product_for_id.map_or(0, |f| unsafe { f(id) });
            tracing::warn!(
                "controllers: unmapped joystick \"{name}\" (VID:PID {vid:04x}:{pid:04x}, id={id}) — add an SDL mapping to {}",
                crate::store::config_dir().join("gamecontrollerdb.txt").display()
            );
        }
    }

    pub fn sdl() -> Option<&'static Sdl> {
        static SDL: OnceLock<Option<Sdl>> = OnceLock::new();
        SDL.get_or_init(load_sdl).as_ref()
    }

    pub fn cstr_lossy(p: *const c_char) -> String {
        if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
    }

    pub const BUTTONS: [(i32, u16); 15] = [
        (0, 0x1000),      // south -> A
        (1, 0x2000),      // east -> B
        (2, 0x4000),      // west -> X
        (3, 0x8000),      // north -> Y
        (4, 0x0020),      // back
        (5, super::shm::GUIDE), // guide
        (6, 0x0010),      // start
        (7, 0x0040),      // left stick
        (8, 0x0080),      // right stick
        (9, 0x0100),      // left shoulder
        (10, 0x0200),     // right shoulder
        (11, 0x0001),     // d-pad up
        (12, 0x0002),     // d-pad down
        (13, 0x0004),     // d-pad left
        (14, 0x0008),     // d-pad right
    ];

    pub fn flip(v: i16) -> i16 {
        (-(v as i32)).clamp(-32768, 32767) as i16
    }

    /// Keep the independently valid accelerometer sample even if reading
    /// the polled gyro fails. Legacy consumers still see the original pair.
    #[derive(Default)]
    pub struct SensorPoll {
        #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
        pub acceleration: Option<[f32; 3]>,
        #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
        pub legacy_motion: Option<([f32; 3], [f32; 3])>,
    }

    impl SensorPoll {
        pub fn from_reads(has_accel: bool, accel: [f32; 3], has_gyro: bool, gyro: [f32; 3]) -> Self {
            Self {
                acceleration: (has_accel && accel.iter().all(|axis| axis.is_finite())).then_some(accel),
                legacy_motion: super::gyro::sdl_motion_frame(has_accel, accel, has_gyro, gyro),
            }
        }
    }

    /// Existing SDL handle only; inability to prove capability never
    /// manufactures a physical side or changes the legacy read path.
    pub fn native_trigger_capabilities(sdl:&Sdl,gp:Gp)->[bool;2] {
        sdl.has_axis.map_or([false;2],|has| {
            if !unsafe{(sdl.connected)(gp)} {return [false;2];}
            [unsafe{has(gp,4)},unsafe{has(gp,5)}]
        })
    }

    /// Sample only the configured reverse button; the bulk read remains
    /// untouched for ordinary buttons and positive hold. SDL's recursive
    /// joystick lock prevents a remap-away-and-back during the value read.
    pub(super) fn reverse_button_value(sdl: &Sdl, gp: Gp, expected: u32, mask: u16)
        -> Option<(super::SdlButtonSource, bool)>
    {
        let &(index, _) = BUTTONS.iter().find(|(_, bit)| *bit == mask)?;
        let (id, has) = (sdl.gamepad_id?, sdl.has_button?);
        let (lock, unlock) = (sdl.lock_joysticks?, sdl.unlock_joysticks?);
        struct Unlock(unsafe extern "C" fn());
        impl Drop for Unlock {
            fn drop(&mut self) { unsafe { (self.0)() }; }
        }
        unsafe { lock() };
        let _guard = Unlock(unlock);
        super::fenced_gyro_button_value(expected, || {
            if !unsafe { (sdl.connected)(gp) } { return None; }
            let instance = unsafe { id(gp) };
            if instance != expected || !unsafe { has(gp, index) } { return None; }
            // The open handle's current mapping, not the cached launch/ID lookup.
            let mapping = mapping_for_gamepad(sdl, gp)?;
            Some(super::SdlButtonSource { instance, mapping })
        }, || unsafe { (sdl.button)(gp, index) })
    }

    // The capabilities describe these exact reads. Without the optional SDL
    // fence/ID ABI the game still gets its normal values; the tester gets no proof.
    pub(super) fn read_axes_with_presence(
        mut axis: impl FnMut(i32) -> i16, mut present: impl FnMut(i32) -> Option<bool>,
    ) -> ([i16; 4], [i16; 2], [Option<bool>; 6]) {
        let axes = std::array::from_fn(|i| present(i as i32));
        ([axis(0), flip(axis(1)), axis(2), flip(axis(3))], [axis(4), axis(5)], axes)
    }

    fn read_axes(sdl: &Sdl, gp: Gp, instance: Option<u32>) -> ([i16; 4], [i16; 2], [Option<bool>; 6]) {
        struct Unlock(unsafe extern "C" fn());
        impl Drop for Unlock { fn drop(&mut self) { unsafe { (self.0)() }; } }
        let probe = instance.zip(sdl.has_axis).zip(sdl.gamepad_id)
            .zip(sdl.lock_joysticks.zip(sdl.unlock_joysticks));
        let Some((((expected, has), id), (lock, unlock))) = probe else {
            return read_axes_with_presence(|i| unsafe { (sdl.axis)(gp, i) }, |_| None);
        };
        // The same opened handle's current mapping cannot change between HasAxis
        // and GetAxis under SDL's recursive joystick lock. Do not use a cached map.
        unsafe { lock() };
        let _guard = Unlock(unlock);
        let current = || unsafe { (sdl.connected)(gp) && id(gp) == expected };
        let valid = current();
        let (sticks, triggers, axes) = read_axes_with_presence(
            |i| unsafe { (sdl.axis)(gp, i) }, |i| valid.then(|| unsafe { has(gp, i) }));
        (sticks, triggers, if valid && current() { axes } else { [None; 6] })
    }

    pub fn read_raw_with_sensor_poll(sdl: &Sdl, gp: Gp, poll_sensors: bool, axis_instance: Option<u32>)
        -> (u16, bool, bool, [bool; 4], [i16; 4], [i16; 2], SensorPoll, [Option<bool>; 6]) {
        let b = |i| unsafe { (sdl.button)(gp, i) };
        let buttons = BUTTONS.iter().filter(|(i, _)| b(*i)).fold(0, |acc, (_, bit)| acc | bit);
        let misc = b(15);
        let paddles = [b(16), b(17), b(18), b(19)];
        let touchpad = b(20);
        let (sticks, triggers, axes) = read_axes(sdl, gp, axis_instance);
        let sensors = sdl.get_sensor_data.filter(|_| poll_sensors).map_or_else(SensorPoll::default, |get_data| {
            let mut accel = [0.0f32; 3];
            let mut gyro = [0.0f32; 3];
            let has_a = unsafe { get_data(gp, SENSOR_ACCEL, accel.as_mut_ptr(), 3) };
            let has_g = unsafe { get_data(gp, SENSOR_GYRO, gyro.as_mut_ptr(), 3) };
            SensorPoll::from_reads(has_a, accel, has_g, gyro)
        });
        (buttons, misc, touchpad, paddles, sticks, triggers, sensors, axes)
    }

    #[cfg(test)]
    #[test]
    fn m30n_pad_test_unmapped_axes_never_claim_neutral_sdl_sampler() {
        // One synthetic handle, remapped between samples. The SDL value fallback
        // remains zero for an absent binding; unknown ABI is distinct from absent.
        let missing = [true, true, false, false, true, false];
        for capabilities in [Some([true; 6]), Some(missing), None, Some([true; 6])] {
            let raw = if capabilities == Some(missing) { [900, -100, 0, 0, 250, 0] } else { [0; 6] };
            let (sticks, triggers, seen) = read_axes_with_presence(
                |i| raw[i as usize], |i| capabilities.map(|c| c[i as usize]));
            assert_eq!(sticks, [raw[0], flip(raw[1]), raw[2], flip(raw[3])]);
            assert_eq!(triggers, [raw[4], raw[5]]);
            assert_eq!(seen, std::array::from_fn(|i| capabilities.map(|c| c[i])));
        }
    }

    // SDL3 SDL_Event is a 128-byte union with 64-bit timestamps. Read
    // SDL_GamepadSensorEvent only after SDL_PeepEvents selected that type.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    const GAMEPAD_SENSOR_UPDATE: u32 = 0x659;
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GamepadSensorEvent {
        kind: u32,
        reserved: u32,
        timestamp_ns: u64,
        joystick: u32,
        sensor: i32,
        data: [f32; 3],
        sensor_timestamp_ns: u64,
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[repr(C)]
    #[derive(Clone, Copy)]
    union SdlEvent {
        sensor: GamepadSensorEvent,
        padding: [u8; 128],
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn enable_timed_gyro(sdl: &Sdl) -> bool {
        if let (Some(toggle), Some(_), Some(flush)) = (sdl.set_event_enabled, sdl.peep_events, sdl.flush_event) {
            unsafe {
                flush(GAMEPAD_SENSOR_UPDATE);
                toggle(GAMEPAD_SENSOR_UPDATE, true);
            }
            true
        } else {
            false
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn gyro_events(sdl: &Sdl, out: &mut Vec<(u32, super::gyro::TimedRate, bool)>) -> bool {
        out.clear();
        let (Some(peep), Some(flush)) = (sdl.peep_events, sdl.flush_event) else { return false; };
        let mut buf = [SdlEvent { padding: [0; 128] }; 32];
        for _ in 0..8 {
            let n = unsafe { peep(buf.as_mut_ptr(), 32, 2, GAMEPAD_SENSOR_UPDATE, GAMEPAD_SENSOR_UPDATE) };
            if !(0..=32).contains(&n) {
                out.clear();
                return false;
            }
            for item in &buf[..n as usize] {
                let e = unsafe { item.sensor };
                if e.kind != GAMEPAD_SENSOR_UPDATE || e.sensor != SENSOR_GYRO { continue; }
                // Prefer the per-device sensor clock. SDL's own monotonically
                // stamped receipt is used only when the driver has no clock.
                let (clock, ns) = if e.sensor_timestamp_ns != 0 {
                    (super::gyro::MotionClock::SdlDevice, e.sensor_timestamp_ns)
                } else {
                    (super::gyro::MotionClock::Sdl, e.timestamp_ns)
                };
                out.push((e.joystick, super::gyro::TimedRate {
                    clock,
                    ns,
                    degrees_per_second: e.data.map(f32::to_degrees),
                }, false));
            }
            if n < 32 { return true; }
        }
        // Under a stalled reader do not replay a backlog into a new session.
        unsafe { flush(GAMEPAD_SENSOR_UPDATE) };
        out.clear();
        false
    }

    // Query capabilities, never the instantaneous button or finger state.
    // Contact activation uses the first two actual SDL touchpads, just as the
    // existing physical poll does. The four rear buttons use the same SDL
    // identities as read_raw; an absent optional symbol means unknown.
    pub fn gyro_activation_capabilities(sdl:&Sdl,gp:Gp,deck_paddles_authorized:bool,
        confirmed_aux_paddles:bool)->super::GyroActivationCapabilities {
        if !unsafe{(sdl.connected)(gp)}{return Default::default();}
        let touchpads=sdl.num_touchpads.map(|n|unsafe{n(gp)});
        let contacts=match (touchpads,sdl.num_touchpad_fingers,sdl.touchpad_finger) {
            (Some(n),Some(fingers),Some(_)) if n>0=>Some((0..n.min(2)).any(|i|unsafe{fingers(gp,i)}>0)),
            _=>None,
        };
        let paddles=sdl.has_button.map(|has|(16..=19).any(|i|unsafe{has(gp,i)}));
        super::physical_gyro_activation_capabilities(unsafe{(sdl.connected)(gp)},touchpads,contacts,
            paddles,deck_paddles_authorized,confirmed_aux_paddles)
    }

    pub fn read_touchpads(sdl: &Sdl, gp: Gp, touchpad_btn: bool) -> [super::TouchpadFinger; 2] {
        let mut out = [super::TouchpadFinger::default(); 2];
        let (Some(n_pads), Some(n_fingers), Some(get_finger)) =
            (sdl.num_touchpads, sdl.num_touchpad_fingers, sdl.touchpad_finger)
        else {
            return out;
        };
        let count = unsafe { n_pads(gp) }.clamp(0, 2) as usize;
        for (pad_idx, slot) in out.iter_mut().take(count).enumerate() {
            let fingers = unsafe { n_fingers(gp, pad_idx as i32) };
            for f_idx in 0..fingers {
                let (mut down, mut x, mut y, mut pressure) = (false, 0.0f32, 0.0f32, 0.0f32);
                if unsafe { get_finger(gp, pad_idx as i32, f_idx, &mut down, &mut x, &mut y, &mut pressure) } && down {
                    slot.down = true;
                    slot.x = x.clamp(0.0, 1.0);
                    slot.y = y.clamp(0.0, 1.0);
                    break;
                }
            }
        }
        // SDL3's HIDAPI Steam Deck driver maps left pad click to `SDL_GAMEPAD_BUTTON_TOUCHPAD`
        // (index 20) and right pad click to `SDL_GAMEPAD_BUTTON_MISC2` (index 21).
        let right_btn = unsafe { (sdl.button)(gp, 21) };
        out[0].click = touchpad_btn && (out[0].down || !out[1].down || right_btn);
        if count >= 2 {
            out[1].click = right_btn || (touchpad_btn && out[1].down && !out[0].down);
        }
        out
    }

    pub(super) fn native_touch_layout(count:Option<i32>,deck_buttons:bool)->(super::NativeTouchCapabilities,&'static [(usize,i32,i32)]){
        let mut caps=super::NativeTouchCapabilities::default();
        let sides:&[(usize,i32,i32)]=match count{
            Some(1)=>{caps.single=true;&[(2,0,20)]},
            Some(2) if deck_buttons=>{caps.paired=true;&[(0,0,20),(1,1,21)]},
            _=>&[],
        };
        (caps,sides)
    }
    pub(super) fn native_touch_contact(slots:i32,mut query:impl FnMut(i32)->Option<(bool,f32,f32)>)
        ->Option<super::TouchpadFinger>{
        if !(1..=32).contains(&slots){return None;}
        let mut out=super::TouchpadFinger::default();
        for f in 0..slots{
            let (down,x,y)=query(f)?;
            if down && (!(0.0..=1.0).contains(&x)||!(0.0..=1.0).contains(&y)){return None;}
            if down && !out.down{out.down=true;out.x=x;out.y=y;}
        }
        Some(out)
    }
    /// Sample only actual SDL-reported surfaces. A single surface has no side.
    /// Two are admitted only with the established Deck driver side proof.
    pub fn native_touch_sample(sdl:&Sdl,gp:Gp,deck_buttons:bool)
        ->(super::NativeTouchCapabilities,[super::TouchpadFinger;3]) {
        let mut out=[super::TouchpadFinger::default();3];
        if !unsafe{(sdl.connected)(gp)}{return Default::default();}
        let (mut caps,sides)=native_touch_layout(sdl.num_touchpads.map(|n|unsafe{n(gp)}),deck_buttons);
        for &(side,pad,button) in sides {
            caps.click[side]=sdl.has_button.is_some_and(|has|unsafe{has(gp,button)});
            if caps.click[side]{out[side].click=unsafe{(sdl.button)(gp,button)};}
            let (Some(fingers),Some(get))=(sdl.num_touchpad_fingers,sdl.touchpad_finger)else{continue;};
            let slots=unsafe{fingers(gp,pad)};
            // Do not mistake zero/failed or unbounded slot reports for valid
            // contact input. All actual queries must succeed, not just finger 0.
            if let Some(contact)=native_touch_contact(slots,|f|{
                let(mut down,mut x,mut y,mut pressure)=(false,0.0,0.0,0.0);
                unsafe{get(gp,pad,f,&mut down,&mut x,&mut y,&mut pressure)}.then_some((down,x,y))
            }){
                caps.contact[side]=true;
                out[side]=super::TouchpadFinger{click:out[side].click,..contact};
            }
        }
        if !unsafe{(sdl.connected)(gp)}{return Default::default();}
        (caps,out)
    }

    pub fn enable_sensors(sdl: &Sdl, gp: Gp) -> bool {
        let (Some(has), Some(enable)) = (sdl.has_sensor, sdl.set_sensor_enabled) else {
            return false;
        };
        unsafe {
            if has(gp, SENSOR_ACCEL) {
                let _ = enable(gp, SENSOR_ACCEL, true);
            }
            has(gp, SENSOR_GYRO) && enable(gp, SENSOR_GYRO, true)
        }
    }

    /// The Deck UHID route authenticates timed gyroscope events only.
    /// Called on its existing SDL handle after the current owner lease is
    /// proven, never by the UI and never via a sibling motion device.
    #[cfg(not(windows))]
    pub fn enable_deck_gyro(sdl: &Sdl, gp: Gp) -> bool {
        let (Some(has), Some(enable)) = (sdl.has_sensor, sdl.set_sensor_enabled) else {
            tracing::debug!("controllers: Deck timed gyro SDL sensor API unavailable");
            return false;
        };
        if !unsafe { (sdl.connected)(gp) } || !unsafe { has(gp, SENSOR_GYRO) } {
            tracing::debug!("controllers: proven Deck handle does not currently advertise SDL gyro");
            return false;
        }
        let enabled = unsafe { enable(gp, SENSOR_GYRO, true) };
        tracing::debug!(enabled, "controllers: proven Deck SDL gyro enable receipt");
        enabled
    }

    pub fn connection_and_battery(sdl: &Sdl, gp: Gp) -> (super::ConnectionKind, Option<u8>) {
        let conn = match sdl.connection_state.map(|f| unsafe { f(gp) }) {
            Some(1) => super::ConnectionKind::Wired,
            Some(2) => super::ConnectionKind::Wireless,
            _ => super::ConnectionKind::Unknown,
        };
        let batt = sdl.power_info.and_then(|f| {
            let mut pct = -1i32;
            let state = unsafe { f(gp, &mut pct) };
            matches!(state, 1 | 3 | 4).then(|| (0..=100).contains(&pct).then_some(pct as u8)).flatten()
        });
        (conn, batt)
    }
}

// ------------------------------------------------------------ Shared UI, launcher & virtual pad state

static SNAPSHOT: OnceLock<Mutex<DetectionSnapshot>> = OnceLock::new();
static SUMMARY: OnceLock<Mutex<ConnectedPadSummary>> = OnceLock::new();
static UI_LAST_POLL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FORCE_RESCAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SOFT_REPROBE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FLUSH_NEUTRAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TEST_PULSES: std::sync::LazyLock<Mutex<haptics::InstancePulses>> =
    std::sync::LazyLock::new(Default::default);
enum LauncherSubscriber {
    Plain(std::sync::mpsc::Sender<LauncherPadFrame>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Stamped {
        needs_initial: bool,
        forward: Box<dyn FnMut(Option<LauncherPadFrame>) -> bool + Send>,
    },
}

impl LauncherSubscriber {
    fn send(&mut self, frame: LauncherPadFrame) -> bool {
        match self {
            Self::Plain(tx) => tx.send(frame).is_ok(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            // A subscription installed in mid-sample must wait for a frame
            // that actually started with this subscriber.
            Self::Stamped { needs_initial, forward } => *needs_initial || forward(Some(frame)),
        }
    }
}

static LAUNCHER_SUB: OnceLock<Mutex<Option<LauncherSubscriber>>> = OnceLock::new();
static VPAD_USERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static VPAD_INCLUDE_XBOX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn snapshot_lock() -> &'static Mutex<DetectionSnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(DetectionSnapshot::default()))
}

fn summary_lock() -> &'static Mutex<ConnectedPadSummary> {
    SUMMARY.get_or_init(|| Mutex::new(ConnectedPadSummary::default()))
}

fn launcher_sub_lock() -> &'static Mutex<Option<LauncherSubscriber>> {
    LAUNCHER_SUB.get_or_init(|| Mutex::new(None))
}

fn has_launcher_subscriber() -> bool {
    launcher_sub_lock().lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

// Called by the single host reader before any device I/O. Neither the
// subscription lock nor the watch borrow survives the start of a sample.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn begin_launcher_sample(output: &mut inspection::LauncherOutput) {
    let mut guard = launcher_sub_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(LauncherSubscriber::Stamped { needs_initial, forward }) = guard.as_mut() {
        if std::mem::take(needs_initial) {
            // The host may have been running before the UI subscribed.
            // Start this subscriber with one complete inventory snapshot.
            output.last = None;
        }
        forward(None);
    }
}

type PulseStamp = haptics::PulseStamp;

fn take_test_rumble() -> BTreeMap<String, PulseStamp> {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).take(std::time::Instant::now())
}

fn cancel_pulse(id: &str) {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).cancel(id);
}

fn pulse_active_for(id: &str, stamp: PulseStamp) -> bool {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner())
        .active_for(id, stamp, std::time::Instant::now())
}

fn pulse_source_for(id: &str, stamp: PulseStamp) -> Option<haptics::MotorSource> {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner())
        .source_for(id, stamp, std::time::Instant::now())
}

fn pulse_source(stamp: Option<PulseStamp>, motors: (u16, u16)) -> Option<haptics::MotorSource> {
    match stamp {
        None => Some(haptics::MotorSource::Other),
        Some(stamp) => TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner())
            .source_with_motors(stamp, std::time::Instant::now(), motors),
    }
}

fn pulse_accepted_current(stamp: PulseStamp) -> bool {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner())
        .accepted_current(stamp, std::time::Instant::now())
}

#[cfg(not(windows))]
fn pulse_accepted_endpoint(stamp: PulseStamp) -> Option<String> {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner())
        .accepted_endpoint(stamp, std::time::Instant::now()).map(str::to_owned)
}

// One ledger per actual native open gamepad handle, also used by an evdev
// fallback worker. No lookup or open happens at diagnostic cancellation.
fn write_sdl_motor(owner: &haptics::MotorOwner, sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp,
    source: haptics::MotorSource, low: u16, high: u16, ms: u32,
) -> haptics::MotorWrite {
    write_sdl_motor_checked(owner,sdl,gp,source,low,high,ms,false,None,||true)
}

fn write_sdl_motor_checked(owner: &haptics::MotorOwner, sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp,
    source: haptics::MotorSource, low:u16, high:u16, ms:u32, refresh:bool,
    signal: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>, policy:impl FnOnce() -> bool,
) -> haptics::MotorWrite {
    let mut motor = owner.lock().unwrap_or_else(|e| e.into_inner());
    if (refresh && !motor.can_refresh_game(source,std::time::Instant::now())) || !policy() {
        return haptics::MotorWrite::Blocked;
    }
    let result = motor.write(source, haptics::MotorTransport::Sdl, (low, high), ms, std::time::Instant::now(), || {
        let current = match source {
            haptics::MotorSource::Diagnostic(stamp) => pulse_source(Some(stamp), (low, high)) == Some(source),
            haptics::MotorSource::Game { .. } | haptics::MotorSource::Other => true,
        };
        (current && unsafe { (sdl.connected)(gp) } && unsafe { (sdl.rumble)(gp, low, high, ms) })
            .then(std::time::Instant::now)
    });
    if result.accepted() && let Some(signal) = signal { motor.bind_game(source,signal); }
    result
}

fn other_sdl_motor(owner: &haptics::MotorOwner, sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp,
    low: u16, high: u16, ms: u32,
) -> bool {
    write_sdl_motor(owner, sdl, gp, haptics::MotorSource::Other, low, high, ms).accepted()
}

fn submit_sdl_ui(owner: &haptics::MotorOwner, sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp,
    playback: HapticPlayback,
) -> bool {
    let (low, high, ms) = playback.motors;
    owner.lock().unwrap_or_else(|e| e.into_inner()).write(
        haptics::MotorSource::Other, haptics::MotorTransport::Sdl, (low, high), ms,
        std::time::Instant::now(),
        || playback.submit_if_current(|| {
            (unsafe { (sdl.connected)(gp) }) && unsafe { (sdl.rumble)(gp, low, high, ms) }
        }).then(std::time::Instant::now),
    ).accepted()
}

fn release_sdl_motor(owner: &haptics::MotorOwner, sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp, retire: bool) {
    let mut motor = owner.lock().unwrap_or_else(|e| e.into_inner());
    motor.release_sdl(std::time::Instant::now(), |stamp| !retire && pulse_accepted_current(stamp),
        || unsafe { (sdl.connected)(gp) } && unsafe { (sdl.rumble)(gp, 0, 0, 0) });
    if retire {
        motor.reconcile_game(std::time::Instant::now(), |_,_| None,
            |_,_| unsafe { (sdl.connected)(gp) } && unsafe { (sdl.rumble)(gp, 0, 0, 0) });
        motor.retire();
    }
}

#[cfg(not(windows))]
fn pulse_active(stamp: Option<PulseStamp>) -> bool {
    stamp.is_none_or(|stamp| {
        TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).active(stamp, std::time::Instant::now())
    })
}

fn emit_launcher_frame(output: &mut inspection::LauncherOutput, mut frame: LauncherPadFrame) -> bool {
    output.filter(&mut frame, inspection::active());
    let last = &mut output.last;
    if last.as_ref() == Some(&frame) {
        return false;
    }
    let mut guard = launcher_sub_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = guard.as_mut() {
        if !tx.send(frame.clone()) {
            *guard = None;
            return true;
        }
    }
    *last = Some(frame);
    true
}

fn publish_summary_if_changed(last: &mut Option<ConnectedPadSummary>, next: ConnectedPadSummary) -> bool {
    if last.as_ref() == Some(&next) {
        return false;
    }
    let mut guard = summary_lock().lock().unwrap_or_else(|e| e.into_inner());
    if *guard != next {
        *guard = next.clone();
    }
    drop(guard);
    *last = Some(next);
    true
}

pub fn connected_summary() -> ConnectedPadSummary {
    summary_lock().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Subscribe to normalized gamepad frames from Aurora's single SDL3 host reader.
pub fn subscribe_launcher_pads() -> std::sync::mpsc::Receiver<LauncherPadFrame> {
    let (tx, rx) = std::sync::mpsc::channel();
    *launcher_sub_lock().lock().unwrap_or_else(|e| e.into_inner()) = Some(LauncherSubscriber::Plain(tx));
    platform::ensure_ui_reader();
    rx
}

/// Same change-only stream, tagged before sampling so a delayed reader can
/// distinguish queued frames from a new press after a sleep transition.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn subscribe_launcher_pads_stamped<T: Copy + Default + Send + Sync + 'static>(
    generation: Option<tokio::sync::watch::Receiver<T>>,
) -> std::sync::mpsc::Receiver<(T, LauncherPadFrame)> {
    subscribe_launcher_pads_with_stamp(move || generation.as_ref().map(|rx| *rx.borrow()).unwrap_or_default())
}

/// Same existing pre-sample callback, allowing a caller to bind additional
/// input-only evidence at capture, rather than when queued data is consumed.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn subscribe_launcher_pads_with_stamp<T: Copy + Default + Send + Sync + 'static>(
    mut capture: impl FnMut() -> T + Send + 'static,
) -> std::sync::mpsc::Receiver<(T, LauncherPadFrame)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut stamp = T::default();
    let forward = move |frame| match frame {
        None => {
            stamp = capture();
            true
        }
        Some(frame) => tx.send((stamp, frame)).is_ok(),
    };
    *launcher_sub_lock().lock().unwrap_or_else(|e| e.into_inner()) =
        Some(LauncherSubscriber::Stamped { needs_initial: true, forward: Box::new(forward) });
    platform::ensure_ui_reader();
    rx
}

fn vpad_active() -> bool {
    VPAD_USERS.load(std::sync::atomic::Ordering::Acquire) > 0
}

fn vpad_include_xbox() -> bool {
    VPAD_INCLUDE_XBOX.load(std::sync::atomic::Ordering::Acquire) > 0
}

/// Start forwarding translated physical controllers to OS virtual Xbox 360 pads
/// (`uinput` on Linux, optional `ViGEmBus` on Windows) for the duration of a launch.
pub(crate) fn start_virtual_pads(include_xbox: bool) -> bool {
    if !crate::vpad::is_available() {
        return false;
    }
    VPAD_USERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    if include_xbox {
        VPAD_INCLUDE_XBOX.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    platform::ensure_ui_reader();
    true
}

pub(crate) fn stop_virtual_pads(include_xbox: bool) {
    odin_gyro_game_disable();
    revoke_gyro_foreground();
    let mut n = VPAD_USERS.load(std::sync::atomic::Ordering::Acquire);
    while n > 0 {
        match VPAD_USERS.compare_exchange_weak(
            n,
            n - 1,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => {
                if n == 1 {
                    crate::input_config::set_active_game_app_id(0);
                }
                break;
            }
            Err(now) => n = now,
        }
    }
    if include_xbox {
        let mut x = VPAD_INCLUDE_XBOX.load(std::sync::atomic::Ordering::Acquire);
        while x > 0 {
            match VPAD_INCLUDE_XBOX.compare_exchange_weak(
                x,
                x - 1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => x = now,
            }
        }
    }
}

type PassiveListener = dyn Fn(&DetectionSnapshot) + Send + Sync;

#[derive(Default)]
struct PassiveBus {
    callbacks: Mutex<Vec<std::sync::Weak<PassiveListener>>>,
    active: std::sync::atomic::AtomicBool,
}

impl PassiveBus {
    fn attach(&self, callback: Arc<PassiveListener>) -> PassiveReader<'_> {
        let mut observers = self.callbacks.lock().unwrap_or_else(|e| e.into_inner());
        observers.push(Arc::downgrade(&callback));
        self.active.store(true, std::sync::atomic::Ordering::Release);
        PassiveReader { bus: self, callback }
    }

    fn notify(&self, frame: &DetectionSnapshot) {
        if !self.active.load(std::sync::atomic::Ordering::Acquire) { return; }
        let observers: Vec<_> = self.callbacks.lock().unwrap_or_else(|e| e.into_inner())
            .iter().filter_map(std::sync::Weak::upgrade).collect();
        for callback in observers { callback(frame); }
    }
}

struct PassiveReader<'a> { bus: &'a PassiveBus, callback: Arc<PassiveListener> }

impl Drop for PassiveReader<'_> {
    fn drop(&mut self) {
        let id = Arc::downgrade(&self.callback);
        let mut observers = self.bus.callbacks.lock().unwrap_or_else(|e| e.into_inner());
        observers.retain(|cb| !cb.ptr_eq(&id));
        self.bus.active.store(!observers.is_empty(), std::sync::atomic::Ordering::Release);
    }
}

static PASSIVE_BUS: OnceLock<PassiveBus> = OnceLock::new();

impl DetectionSnapshot {
    /// A read-only tap: does not replace an inspection, suspend launcher frames,
    /// claim an input device, or change any binding/target. Drop stops observation.
    pub fn observe_inputs(callback: impl Fn(&Self) + Send + Sync + 'static) -> impl Drop + Send + Sync {
        let guard = PASSIVE_BUS.get_or_init(PassiveBus::default).attach(Arc::new(callback));
        platform::ensure_ui_reader();
        guard
    }
}

/// Minimal controller metadata only; no control events, serials or motion stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadInventoryEntry {
    pub instance_generation: u32,
    pub connection: ConnectionKind,
    pub battery_percent: Option<u8>,
}

/// A real (possibly empty) inventory heartbeat, not a retained low-battery bit.
/// No source, a stopped reader, or a stale snapshot is not a valid inventory.
#[derive(Clone, Debug, Default)]
pub struct PadInventorySnapshot {
    pub valid: bool,
    pub sampled_at: Option<std::time::Instant>,
    pub devices: Vec<PadInventoryEntry>,
}

const INVENTORY_STALE: std::time::Duration = std::time::Duration::from_secs(3);
type InventoryCallback = dyn Fn(&PadInventorySnapshot) + Send + Sync;

struct InventoryListener {
    callback: Box<InventoryCallback>,
    enabled: std::sync::atomic::AtomicBool,
    delivered: Mutex<Option<u64>>,
}

impl InventoryListener {
    fn deliver(&self, serial: u64, snapshot: &PadInventorySnapshot) {
        use std::sync::atomic::Ordering;
        // Serialize the initial cached delivery against a fresh producer frame.
        // The bus lock is never held during user callbacks.
        let mut delivered = self.delivered.lock().unwrap_or_else(|e| e.into_inner());
        if self.enabled.load(Ordering::Acquire) && delivered.is_none_or(|old| old < serial) {
            *delivered = Some(serial);
            (self.callback)(snapshot);
        }
    }
}

#[derive(Default)]
struct InventoryState {
    listeners: Vec<std::sync::Weak<InventoryListener>>,
    activation: u64,
    serial: u64,
    snapshot: PadInventorySnapshot,
}

#[derive(Default)]
struct InventoryBus(Mutex<InventoryState>);

impl InventoryBus {
    fn attach(&self, callback: impl Fn(&PadInventorySnapshot) + Send + Sync + 'static) -> InventoryReader<'_> {
        let listener = Arc::new(InventoryListener {
            callback: Box::new(callback),
            enabled: std::sync::atomic::AtomicBool::new(true),
            delivered: Mutex::new(None),
        });
        let (serial, initial) = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.listeners.is_empty() {
                state.activation = state.activation.saturating_add(1);
                state.snapshot = PadInventorySnapshot::default();
            }
            state.listeners.push(Arc::downgrade(&listener));
            let current = state.snapshot.sampled_at.is_some_and(|t| t.elapsed() < INVENTORY_STALE);
            (state.serial, if current { state.snapshot.clone() } else { PadInventorySnapshot::default() })
        };
        listener.deliver(serial, &initial);
        InventoryReader { bus: self, listener }
    }

    fn activation(&self) -> Option<u64> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (!state.listeners.is_empty()).then_some(state.activation)
    }

    fn publish(&self, activation: u64, snapshot: PadInventorySnapshot) {
        let (serial, listeners) = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.activation != activation || state.listeners.is_empty() { return; }
            let Some(serial) = state.serial.checked_add(1) else { return; };
            state.serial = serial;
            state.snapshot = snapshot.clone();
            (serial, state.listeners.iter().filter_map(std::sync::Weak::upgrade).collect::<Vec<_>>())
        };
        for listener in listeners { listener.deliver(serial, &snapshot); }
    }
}

struct InventoryReader<'a> {
    bus: &'a InventoryBus,
    listener: Arc<InventoryListener>,
}

impl Drop for InventoryReader<'_> {
    fn drop(&mut self) {
        self.listener.enabled.store(false, std::sync::atomic::Ordering::Release);
        let id = Arc::downgrade(&self.listener);
        let mut state = self.bus.0.lock().unwrap_or_else(|e| e.into_inner());
        state.listeners.retain(|cb| !cb.ptr_eq(&id));
        if state.listeners.is_empty() { state.snapshot = PadInventorySnapshot::default(); }
    }
}

static INVENTORY: OnceLock<InventoryBus> = OnceLock::new();

/// Subscribe to the native Linux controller inventory. This independent guard
/// never starts the full input/inspection reader or a gyro/IMU source.
pub fn observe_inventory(
    callback: impl Fn(&PadInventorySnapshot) + Send + Sync + 'static,
) -> impl Drop + Send + Sync {
    let guard = INVENTORY.get_or_init(InventoryBus::default).attach(callback);
    #[cfg(not(windows))]
    platform::ensure_inventory_reader();
    guard
}

#[cfg(any(not(windows), test))]
struct InventoryInstances<K> {
    known: std::collections::HashMap<K, PadInventoryEntry>,
}

#[cfg(any(not(windows), test))]
impl<K: std::hash::Hash + Eq> InventoryInstances<K> {
    fn new() -> Self { Self { known: std::collections::HashMap::new() } }

    fn replace(
        &mut self,
        devices: impl IntoIterator<Item = (K, ConnectionKind, Option<u8>)>,
        at: std::time::Instant,
    ) -> PadInventorySnapshot {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let new_generation = || {
            let mut current = NEXT.load(Ordering::Relaxed);
            loop {
                let next = current.checked_add(1)?;
                match NEXT.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => return Some(current),
                    Err(observed) => current = observed,
                }
            }
        };
        let mut known = std::collections::HashMap::new();
        let mut rows = Vec::new();
        for (key, connection, battery_percent) in devices {
            if known.contains_key(&key) { continue; }
            let generation = self.known.get(&key).filter(|entry| entry.connection == connection)
                .map(|entry| entry.instance_generation)
                .or_else(new_generation);
            let Some(instance_generation) = generation else { continue; };
            let entry = PadInventoryEntry {
                instance_generation,
                connection,
                battery_percent: battery_percent.filter(|pct| *pct <= 100),
            };
            known.insert(key, entry);
            rows.push(entry);
        }
        self.known = known;
        PadInventorySnapshot { valid: true, sampled_at: Some(at), devices: rows }
    }
}
#[cfg(test)]
mod w17_inventory_receipt_tests {
    use super::*;
    use std::sync::{atomic::{AtomicBool, Ordering}, mpsc};
    use std::time::{Duration, Instant};

    fn target(now: Instant, epoch: u64) -> GyroOutputTarget {
        GyroOutputTarget {
            epoch, session: 8, app: 42, device: 7, id: "synthetic-instance".into(),
            expires: now + Duration::from_millis(100), relative: None,
        }
    }

    #[test]
    fn w17_inventory_only_uses_its_own_guard_and_valid_empty_heartbeat() {
        assert!(INVENTORY_STALE > Duration::from_secs(1));
        let input_bus = PassiveBus::default();
        let inventory = InventoryBus::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let writes = seen.clone();
        let guard = inventory.attach(move |s| writes.lock().unwrap().push((s.valid, s.devices.len())));
        let epoch = inventory.activation().unwrap();
        let mut instances = InventoryInstances::<u32>::new();
        let now = Instant::now();
        inventory.publish(epoch, instances.replace([], now));
        assert_eq!(*seen.lock().unwrap(), [(false, 0), (true, 0)]);
        assert!(!input_bus.active.load(Ordering::Acquire));
        {
            let input_guard = input_bus.attach(Arc::new(|_| {}));
            assert!(input_bus.active.load(Ordering::Acquire));
            drop(input_guard);
        }
        assert!(!input_bus.active.load(Ordering::Acquire));
        assert_eq!(inventory.activation(), Some(epoch));
        drop(guard);
        assert!(inventory.activation().is_none());
        let next = inventory.attach(|state| assert!(!state.valid));
        assert_ne!(inventory.activation(), Some(epoch));
        inventory.publish(epoch, instances.replace([(1, ConnectionKind::Wireless, Some(9))], now));
        drop(next);
    }

    #[test]
    fn w17_inventory_same_name_replug_and_reclassification_never_reuse_battery() {
        let mut instances = InventoryInstances::<u32>::new();
        let now = Instant::now();
        let a = instances.replace([(1, ConnectionKind::Wireless, Some(12))], now);
        let id = a.devices[0].instance_generation;
        let b = instances.replace([(1, ConnectionKind::Wireless, Some(11))], now + Duration::from_secs(1));
        assert_eq!(b.devices[0].instance_generation, id);
        assert!(b.sampled_at > a.sampled_at);
        let c = instances.replace([(1, ConnectionKind::Wired, None)], now);
        assert_ne!(c.devices[0].instance_generation, id);
        assert_eq!(c.devices[0].battery_percent, None);
        assert!(instances.replace([], now).devices.is_empty());
        let d = instances.replace([(1, ConnectionKind::Wireless, None)], now);
        assert_ne!(d.devices[0].instance_generation, id);
        assert_eq!(d.devices[0].battery_percent, None);
    }

    #[test]
    fn w17_success_then_neutral_preserves_history_not_current_readiness() {
        let now = Instant::now();
        let endpoint = GyroInputEndpoint { app:42, device_generation:7, id:"synthetic-instance".into() };
        let mut state = GyroOutputState { target: Some(target(now, 1)),
            endpoint:Some((endpoint,now)), ..Default::default() };
        state.ack_virtual();
        let first = state.readback(1, now).last_write.unwrap();
        assert_eq!(first.kind, GyroWriteKind::VirtualPadWritten);
        assert_eq!(first.sequence, 1);
        assert!(state.valid(42, 7, "synthetic-instance", true).is_some());
        let later = state.readback(1, now + Duration::from_millis(25));
        assert_eq!(later.current, GyroOutputReceipt::Idle);
        assert_eq!(later.last_write, Some(first));
        assert_eq!(state.readback(1, now + Duration::from_millis(100)), GyroOutputReadback::default());
        state.clear();
        state.target = Some(target(now, 2));
        assert_eq!(state.readback(1, now).last_write, None);
        assert_eq!(state.readback(2, now).last_write, None);
    }

    #[test]
    fn w50_gyro_readback_needs_current_matching_sample_even_before_lease_expiry() {
        let now=Instant::now();
        let endpoint=GyroInputEndpoint{app:42,device_generation:7,id:"synthetic-instance".into()};
        let mut lease=target(now,1);
        lease.expires=now+Duration::from_secs(1);
        let mut state=GyroOutputState{target:Some(lease),endpoint:Some((endpoint.clone(),now)),
            receipt:GyroOutputReceipt::TargetRelativeWritten,..Default::default()};
        state.record_write(GyroWriteKind::TargetRelativeEnqueued,now);
        let verified=state.readback(1,now);
        assert_eq!(verified.current,GyroOutputReceipt::TargetRelativeWritten);
        assert_eq!(verified.last_write.unwrap().kind,GyroWriteKind::TargetRelativeEnqueued);
        assert_eq!(state.readback(2,now),GyroOutputReadback::default());
        assert_eq!(state.readback(1,now+Duration::from_millis(100)),GyroOutputReadback::default());
        for changed in [
            GyroInputEndpoint{app:43,..endpoint.clone()},
            GyroInputEndpoint{device_generation:8,..endpoint.clone()},
            GyroInputEndpoint{id:"other-instance".into(),..endpoint.clone()},
        ] {
            state.endpoint=Some((changed,now));
            assert_eq!(state.readback(1,now),GyroOutputReadback::default());
        }
        state.endpoint=Some((endpoint,now+Duration::from_millis(1)));
        assert_eq!(state.readback(1,now),GyroOutputReadback::default());
        state.endpoint=None;
        assert_eq!(state.readback(1,now),GyroOutputReadback::default());
    }

    #[test]
    fn w19_raw_report_identity_never_renews_from_cached_ui_motion() {
        let now = Instant::now();
        let rate = gyro::TimedRate {
            clock: gyro::MotionClock::SdlDevice, ns: 83_000_000,
            degrees_per_second: [1.0, -2.0, 3.0],
        };
        let stamp = GyroReportStamp::from_rate(rate, 21, now);
        assert!(stamp.is_fresh_at(now));
        assert!(stamp.is_fresh_at(now + GYRO_REPORT_MAX_AGE - Duration::from_millis(1)));
        assert!(!stamp.is_fresh_at(now + GYRO_REPORT_MAX_AGE));
        // The same observed report has the same device stamp even when the
        // UI is sampled later; a clock change or replug is another stream.
        assert_eq!(GyroReportStamp::from_rate(rate, 21, now), stamp);
        let replug = GyroReportStamp::from_rate(rate, 22, now);
        let other_clock = GyroReportStamp::from_rate(
            gyro::TimedRate { clock: gyro::MotionClock::Sdl, ..rate }, 21, now);
        assert!(!stamp.same_stream(replug));
        assert!(!stamp.same_stream(other_clock));
        assert!(!GyroReportStamp::from_rate(rate, 0, now).is_fresh_at(now));

        let mut live = LiveInput::default();
        live.set_raw_gyro_report(Some(stamp));
        assert_eq!(live.raw_gyro_report, None);
        live.has_motion = true;
        live.raw_gyro = rate.degrees_per_second;
        live.set_raw_gyro_report(Some(stamp));
        assert_eq!(live.raw_gyro_report, Some(stamp));
        // A cached direct read may keep displaying motion, but cannot retain
        // a report when the producer has no current independent witness.
        live.set_raw_gyro_report(None);
        assert!(live.has_motion);
        assert_eq!(live.raw_gyro_report, None);
    }

    #[test]
    fn w17_relative_ack_does_not_block_120hz_and_only_latched_exact_lease_survives() {
        let now = Instant::now();
        let deadline = now + Duration::from_millis(12);
        let gate = Arc::new(AtomicBool::new(true));
        let (send, proof) = mpsc::sync_channel(1);
        let mut state = GyroOutputState {
            target: Some(target(now, 1)),
            receipt: GyroOutputReceipt::Idle,
            pending_relative: Some(GyroRelativePending::new(deadline, proof, gate.clone())),
            ..Default::default()
        };
        assert!(state.settle_relative(now + Duration::from_micros(8_333), false));
        assert!(state.pending_relative.is_some());
        assert_eq!(state.last_write, None);
        send.try_send(Some(now + Duration::from_millis(10))).unwrap();
        assert!(state.settle_relative(now + Duration::from_millis(25), false));
        assert_eq!(state.receipt, GyroOutputReceipt::Idle);
        assert_eq!(state.last_write.unwrap().kind, GyroWriteKind::TargetRelativeEnqueued);
        let (late, proof) = mpsc::sync_channel(1);
        state.pending_relative = Some(GyroRelativePending::new(deadline, proof, gate.clone()));
        late.try_send(Some(deadline)).unwrap();
        assert!(!state.settle_relative(now + Duration::from_millis(25), false));
        assert!(state.last_write.is_none());
        assert!(!gate.load(Ordering::Acquire));
        assert_eq!(state.receipt, GyroOutputReceipt::Unavailable);
        let (late, proof) = mpsc::sync_channel(1);
        let next_gate = Arc::new(AtomicBool::new(true));
        state.target = Some(target(now, 2));
        state.pending_relative = Some(GyroRelativePending::new(deadline, proof, next_gate.clone()));
        state.clear(); // Focus loss or newer device rejects the old sender.
        assert!(!next_gate.load(Ordering::Acquire));
        assert!(late.try_send(Some(now)).is_err());
        assert_eq!(state.last_write, None);
    }

    #[test]
    fn w17_relative_current_receipt_needs_confirmed_same_sample_write() {
        let now = Instant::now();
        let deadline = now + Duration::from_millis(12);
        let (send, proof) = mpsc::sync_channel(1);
        let gate = Arc::new(AtomicBool::new(true));
        let mut state = GyroOutputState {
            target: Some(target(now, 1)),
            receipt: GyroOutputReceipt::Idle,
            pending_relative: Some(GyroRelativePending::new(deadline, proof, gate)),
            ..Default::default()
        };
        assert!(state.settle_relative(now, true));
        assert_eq!(state.receipt, GyroOutputReceipt::Idle);
        assert!(state.last_write.is_none());
        send.try_send(Some(now + Duration::from_millis(1))).unwrap();
        assert!(state.settle_relative(now + Duration::from_millis(2), true));
        assert_eq!(state.receipt, GyroOutputReceipt::TargetRelativeWritten);
        let actual = state.last_write.unwrap();
        assert_eq!(actual.sequence, 1);
        assert_eq!(actual.kind, GyroWriteKind::TargetRelativeEnqueued);
        assert!(state.pending_relative.is_none());
        assert!(state.valid(42, 7, "synthetic-instance", true).is_some());
        assert!(state.settle_relative(now + Duration::from_millis(3), false));
        assert_eq!(state.receipt, GyroOutputReceipt::Idle);
        assert_eq!(state.last_write, Some(actual));
        state.clear();
        assert_eq!(state.receipt, GyroOutputReceipt::Unavailable);
        assert!(state.last_write.is_none());
    }
}

fn publish_pad_snapshot(next: DetectionSnapshot) {
    if let Some(bus) = PASSIVE_BUS.get() { bus.notify(&next); }
    inspection::publish(next);
}

fn ui_active() -> bool {
    let last = UI_LAST_POLL_MS.load(std::sync::atomic::Ordering::Relaxed);
    inspection::active()
        || PASSIVE_BUS.get().is_some_and(|bus| bus.active.load(std::sync::atomic::Ordering::Acquire))
        || (last != 0 && shm::now_ms().saturating_sub(last) < 2000)
}

pub fn poll_ui() -> DetectionSnapshot {
    UI_LAST_POLL_MS.store(shm::now_ms(), std::sync::atomic::Ordering::Relaxed);
    platform::ensure_ui_reader();
    snapshot_lock().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn refresh_ui() {
    FORCE_RESCAN.store(true, std::sync::atomic::Ordering::Release);
    UI_LAST_POLL_MS.store(shm::now_ms(), std::sync::atomic::Ordering::Relaxed);
    platform::ensure_ui_reader();
}

/// Non-destructive controller reprobe safe while a game is running.
/// Never calls `SDL_QuitSubSystem` or tears down live `VirtualXboxPad` handles;
/// probes device health, reopens dead/stale evdev/hidraw fds, and triggers an immediate scan.
pub fn soft_reprobe_controllers() {
    SOFT_REPROBE.store(true, std::sync::atomic::Ordering::Release);
    platform::ensure_ui_reader();
}

/// Flush neutral state (all buttons released, all sticks/triggers centered) to all
/// active virtual gamepads before entering suspend so no button or axis stays latched.
pub fn flush_neutral_for_sleep() {
    // Retire old UI/OSK feedback even when no reader polls during suspend.
    retire_ui_haptics();
    // Diagnostic tickets are separate: their original readers/workers observe
    // the revoked receipt and release only their exact owned motor effect.
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).cancel_scoped_for_sleep();
    FLUSH_NEUTRAL.store(true, std::sync::atomic::Ordering::Release);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapticSide {
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchpadHaptic {
    /// Light tick when a finger crosses into a new OSK key (optional setting).
    KeyCross,
    /// Firm click feedback when a touchpad or trigger activates a key.
    PressClick,
    /// Distinct pulse when a long-press triggers a secondary symbol.
    LongPress,
}

impl TouchpadHaptic {
    fn pulse(self, side: HapticSide) -> (u16, u16, u32) {
        let (strength, ms) = match self {
            Self::KeyCross => (0x3000, 14),
            Self::PressClick => (0x8500, 28),
            Self::LongPress => (0xB000, 42),
        };
        match side {
            HapticSide::Left => (strength, 0, ms),
            HapticSide::Right => (0, strength, ms),
            HapticSide::Both => (strength, strength, ms),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HapticOrigin {
    GlobalUi,
    Keyboard(haptics::HapticUiStrength, u64),
}

impl HapticOrigin {
    fn is_keyboard(self) -> bool { matches!(self, Self::Keyboard(..)) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HapticIntent {
    side: HapticSide,
    kind: TouchpadHaptic,
    origin: HapticOrigin,
}

#[derive(Clone, Copy)]
struct HapticPlayback {
    motors: (u16, u16, u32),
    generation: u64,
    keyboard_revision: Option<u64>,
    #[cfg(any(target_os = "linux", test))]
    side: HapticSide,
    #[cfg(any(target_os = "linux", test))]
    kind: TouchpadHaptic,
}

impl HapticPlayback {
    fn current_in(self, queue: &HapticQueue) -> bool {
        self.generation != u64::MAX
            && self.generation == queue.generation
            && queue.target.is_some()
            && self.keyboard_revision.is_none_or(|revision| {
                revision == OSK_HAPTIC_REVISION.load(std::sync::atomic::Ordering::Acquire)
            })
    }

    #[cfg(target_os = "linux")]
    fn current(self) -> bool {
        self.current_in(&HAPTICS.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn submit_if_current(self, send: impl FnOnce() -> bool) -> bool {
        self.submit_in(&HAPTICS, send)
    }

    fn submit_in(self, mailbox: &Mutex<HapticQueue>, send: impl FnOnce() -> bool) -> bool {
        // Keep validation and the immediate driver send on one side of a
        // retirement boundary. The caller already owns the motor. The closure
        // must not perform discovery or acquire another runtime lock.
        let queue = mailbox.lock().unwrap_or_else(|e| e.into_inner());
        self.current_in(&queue) && send()
    }
}

impl HapticIntent {
    fn prepare(self, global: haptics::HapticUiStrength, revision: u64, generation: u64)
        -> Option<HapticPlayback>
    {
        use haptics::HapticUiStrength::Off;
        if global == Off { return None; }
        let (strength, keyboard_revision) = match self.origin {
            HapticOrigin::GlobalUi => (global, None),
            HapticOrigin::Keyboard(strength, stamp) if stamp == revision && strength != Off =>
                (strength, Some(stamp)),
            HapticOrigin::Keyboard(..) => return None,
        };
        // Prepare once. SDL and its native fallback must use identical amplitudes.
        let motors = scale_haptic_pulse(self.kind.pulse(self.side), strength)?;
        Some(HapticPlayback {
            motors, generation, keyboard_revision,
            #[cfg(any(target_os = "linux", test))]
            side: self.side,
            #[cfg(any(target_os = "linux", test))]
            kind: self.kind,
        })
    }
}

#[derive(Default)]
struct HapticQueue {
    target: Option<String>,
    generation: u64,
    pending: std::collections::VecDeque<HapticIntent>,
    // The keyboard setting/revocation must not affect other UI pulses.
    last_cross: [[Option<std::time::Instant>; 2]; 2],
}

impl HapticQueue {
    fn bind(&mut self, target: Option<String>) {
        if self.target != target {
            self.target = target;
            self.retire_all();
        }
    }

    fn retire_all(&mut self) {
        // Never reuse an old generation; exhaustion fails closed.
        self.generation = self.generation.saturating_add(1);
        self.pending.clear();
        self.last_cross = [[None; 2]; 2];
    }

    fn retire_keyboard(&mut self) {
        self.pending.retain(|request| !request.origin.is_keyboard());
        self.last_cross[1] = [None; 2];
    }

    fn push(&mut self, mut intent: HapticIntent, now: std::time::Instant) {
        if self.generation == u64::MAX { return; }
        let mut side = intent.side;
        if intent.kind == TouchpadHaptic::KeyCross {
            let bank = if intent.origin.is_keyboard() { 1 } else { 0 };
            let last_cross = &mut self.last_cross[bank];
            let ready = |i: usize| last_cross[i].is_none_or(|last| now.duration_since(last).as_millis() >= 28);
            side = match (side != HapticSide::Right && ready(0), side != HapticSide::Left && ready(1)) {
                (true, true) => HapticSide::Both,
                (true, false) => HapticSide::Left,
                (false, true) => HapticSide::Right,
                (false, false) => return,
            };
            intent.side = side;
            if self.pending.len() == 16 || self.pending.contains(&intent) { return; }
            if side != HapticSide::Right { last_cross[0] = Some(now); }
            if side != HapticSide::Left { last_cross[1] = Some(now); }
        } else if self.pending.len() == 16 {
            let oldest_cross = self.pending.iter().position(|request| request.kind == TouchpadHaptic::KeyCross);
            self.pending.remove(oldest_cross.unwrap_or(0));
        }
        self.pending.push_back(intent);
    }
}

static HAPTICS: std::sync::LazyLock<Mutex<HapticQueue>> = std::sync::LazyLock::new(Default::default);
static HAPTICS_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OSK_HAPTIC_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(not(windows))]
fn haptics_pending() -> bool {
    HAPTICS_PENDING.load(std::sync::atomic::Ordering::Acquire)
}

fn unique_haptic_target(targets: impl IntoIterator<Item = (String, u8)>) -> Option<String> {
    let mut best = None;
    let mut best_priority = 0;
    let mut ambiguous = false;
    for (id, priority) in targets {
        if best.is_none() || priority > best_priority {
            best = Some(id);
            best_priority = priority;
            ambiguous = false;
        } else if priority == best_priority && best.as_deref() != Some(id.as_str()) {
            ambiguous = true;
        }
    }
    if ambiguous { None } else { best }
}

fn update_haptic_scope(targets: impl IntoIterator<Item = (String, u8)>) {
    let target = unique_haptic_target(targets);
    let mut queue = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
    queue.bind(target);
    HAPTICS_PENDING.store(!queue.pending.is_empty(), std::sync::atomic::Ordering::Release);
}

fn retire_ui_haptics() {
    let mut queue = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
    queue.retire_all();
    HAPTICS_PENDING.store(false, std::sync::atomic::Ordering::Release);
}

fn sdl_haptic_priority(sdl: &sdl_dyn::Sdl, gp: sdl_dyn::Gp, vendor: u16,
    touchpads: &[TouchpadFinger; 2]) -> Option<u8>
{
    let touch_device = vendor == 0x28de || sdl.num_touchpads.is_some_and(|count| unsafe { count(gp) > 0 });
    (touch_device || sdl_dyn::has_rumble(sdl, gp)).then(|| {
        if touchpads.iter().any(|t| t.down || t.click) { 3 } else if touch_device { 2 } else { 1 }
    })
}

// Encode the very same motor magnitudes offered to SDL, not a second application
// of the user's gain. hid-steam uses signed amplitude dB relative to each kind's
// full-strength profile. Both pads always receive equal amplitudes in this report.
#[cfg(any(target_os = "linux", test))]
fn submit_hidraw_ui(owner: &haptics::MotorOwner, side: HapticSide, kind: TouchpadHaptic,
    motors: (u16, u16), ms: u32, send: impl FnOnce(&mut [u8; 65]) -> bool,
) -> bool {
    let (left, right, duration) = kind.pulse(side);
    let full = left.max(right);
    let amplitude = match (side, motors) {
        (HapticSide::Left, (v, 0)) | (HapticSide::Right, (0, v)) => v,
        (HapticSide::Both, (l, r)) if l == r => l,
        _ => return false,
    };
    if amplitude == 0 || amplitude > full || ms != duration { return false; }
    let nominal_db: i8 = match kind {
        TouchpadHaptic::KeyCross => -12, TouchpadHaptic::PressClick => 0, TouchpadHaptic::LongPress => 4,
    };
    let ratio = f32::from(amplitude) / f32::from(full);
    let gain_db = (f32::from(nominal_db) + 20.0 * ratio.log10()).round() as i8;
    let mut report = [0u8; 65];
    report[1..4].copy_from_slice(&[0x8f, 8, match side {
        HapticSide::Left => 1, HapticSide::Right => 0, HapticSide::Both => 2,
    }]);
    report[4..6].copy_from_slice(&500u16.to_le_bytes());
    report[6..8].copy_from_slice(&500u16.to_le_bytes());
    report[8..10].copy_from_slice(&(duration as u16).to_le_bytes());
    report[10] = gain_db as u8;
    owner.lock().unwrap_or_else(|e| e.into_inner()).write(haptics::MotorSource::Other,
        haptics::MotorTransport::Hidraw, motors, ms, std::time::Instant::now(),
        || send(&mut report).then(std::time::Instant::now)).accepted()
}

/// Queue feedback for the controller reader. Device I/O stays on its polling thread.
pub fn trigger_touchpad_haptic(side: HapticSide, kind: TouchpadHaptic) {
    enqueue_touchpad_haptic(side, kind, None);
}

/// OSK feedback still goes through the admitted native connection and motor
/// owner. The keyboard level does not change global UI or game rumble.
pub fn trigger_osk_haptic(side: HapticSide, kind: TouchpadHaptic, strength: haptics::HapticUiStrength) {
    enqueue_touchpad_haptic(side, kind, Some(strength));
}

/// Invalidate only the keyboard queue at a confirmed setting transition,
/// including a pulse taken from the queue but not yet submitted to a motor.
pub fn retire_osk_haptics() {
    let mut q = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
    OSK_HAPTIC_REVISION.fetch_add(1, std::sync::atomic::Ordering::Release);
    q.retire_keyboard();
    HAPTICS_PENDING.store(!q.pending.is_empty(), std::sync::atomic::Ordering::Release);
}

fn enqueue_touchpad_haptic(
    side: HapticSide, kind: TouchpadHaptic, keyboard: Option<haptics::HapticUiStrength>,
) {
    use haptics::HapticUiStrength::Off;
    if keyboard == Some(Off) { return; }
    {
        // Pair the enabled check with enqueue. Both this path and the profile
        // writer take ergonomics before the mailbox; neither can straddle Off.
        let profile = ergonomics_lock().lock().unwrap_or_else(|e| e.into_inner());
        if profile.rumble.ui_haptics == Off { return; }
        let mut q = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
        if q.target.is_some() {
            let origin = keyboard.map_or(HapticOrigin::GlobalUi, |strength| HapticOrigin::Keyboard(
                strength, OSK_HAPTIC_REVISION.load(std::sync::atomic::Ordering::Acquire),
            ));
            q.push(HapticIntent { side, kind, origin }, std::time::Instant::now());
        }
        if !q.pending.is_empty() {
            HAPTICS_PENDING.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    UI_LAST_POLL_MS.store(shm::now_ms(), std::sync::atomic::Ordering::Relaxed);
    platform::ensure_ui_reader();
}

fn next_haptic() -> Option<(String, HapticIntent, u64)> {
    if !HAPTICS_PENDING.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let mut q = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
    let item = q.pending.pop_front();
    if q.pending.is_empty() {
        HAPTICS_PENDING.store(false, std::sync::atomic::Ordering::Release);
    }
    Some((q.target.clone()?, item?, q.generation))
}

fn dispatch_ui_haptic(deliver: impl FnOnce(&str, HapticPlayback) -> bool) -> bool {
    let Some((target, intent, generation)) = next_haptic() else { return false; };
    let revision = OSK_HAPTIC_REVISION.load(std::sync::atomic::Ordering::Acquire);
    deliver_ui_haptic(&target, intent, ergonomics().rumble.ui_haptics, revision, generation, deliver)
}

fn deliver_ui_haptic(target: &str, intent: HapticIntent, level: haptics::HapticUiStrength,
    revision: u64, generation: u64, deliver: impl FnOnce(&str, HapticPlayback) -> bool,
) -> bool {
    let Some(playback) = intent.prepare(level, revision, generation) else { return false; };
    // Readers revalidate the connection and mailbox generation at submission.
    deliver(target, playback)
}

pub fn diagnostic_pulse_feedback(id: &str) -> Option<haptics::PulseFeedback> {
    TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).feedback(id, std::time::Instant::now())
}

fn record_pulse(stamp: Option<PulseStamp>, success: bool) {
    if let Some(stamp) = stamp {
        TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).record(stamp, success, std::time::Instant::now());
    }
}

/// Inventory only. A named platform node does not imply readable button events or motor motion.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn odin_source_paths() -> [Option<String>; 2] { platform::odin_source_paths() }

pub fn trigger_test_rumble(controller_id: &str) {
    // Only a live observation may identify a hardware connection. A later
    // unplug is fenced again at dispatch and before any asynchronous write.
    if !snapshot_lock().lock().unwrap_or_else(|e| e.into_inner()).controllers.iter()
        .any(|pad| pad.id == controller_id)
    {
        return;
    }
    if TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).request(controller_id, std::time::Instant::now()) {
        UI_LAST_POLL_MS.store(shm::now_ms(), std::sync::atomic::Ordering::Relaxed);
        platform::ensure_ui_reader();
    }
}

#[cfg(any(not(windows), test))]
const SDL_ACTIVE_HOLD_MS: u64 = 250;

#[cfg(any(not(windows), test))]
fn has_active_launcher_input(pads: &[LauncherPadSample]) -> bool {
    pads.iter().any(|p| {
        p.buttons != 0
            || p.misc
            || p.lx != 0.0
            || p.ly != 0.0
            || p.rx != 0.0
            || p.ry != 0.0
            || p.lt != 0.0
            || p.rt != 0.0
            || p.touchpads.iter().any(|t| t.down || t.click)
    })
}

#[cfg(any(not(windows), test))]
fn adaptive_sdl_interval_ms(
    virtual_on: bool,
    pads_empty: bool,
    last_activity: Option<std::time::Instant>,
    now: std::time::Instant,
) -> u64 {
    if virtual_on {
        2
    } else if pads_empty {
        100
    } else if last_activity.is_some_and(|t| {
        now.saturating_duration_since(t) < std::time::Duration::from_millis(SDL_ACTIVE_HOLD_MS)
    }) {
        4
    } else {
        16
    }
}

#[cfg(not(windows))]
pub fn start() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn stop() {}

#[cfg(windows)]
pub use platform::{start, stop};
#[cfg(windows)]
pub(crate) use platform::native_xinput_slots;

#[cfg(windows)]
mod platform {
    use super::shm::{self, Shared, State};
    use super::{
        ConnectedPadSummary, ConnectionKind, ControllerFamily, DetectedController, DetectionSnapshot, FLUSH_NEUTRAL,
        FORCE_RESCAN, FamilyToggles, LauncherPadFrame, SOFT_REPROBE, SettingsCache, build_launcher_sample,
        build_live_input_runtime_with_deadzone, build_virtual_pad_state_with_deadzone, device_calibration_key, emit_launcher_frame,
        has_launcher_subscriber, publish_summary_if_changed,
        sdl_dyn::{self, Gp, Sdl},
        take_test_rumble, ui_active, vpad_active, vpad_include_xbox,
    };
    use std::collections::HashSet;
    use std::ffi::{c_char, c_void};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    fn mapping() -> Option<(&'static Shared, &'static str)> {
        static MAP: OnceLock<Option<shm::Shm>> = OnceLock::new();
        let shm = MAP
            .get_or_init(|| {
                let created = shm::Shm::create();
                if created.is_none() {
                    tracing::warn!("controllers: couldn't create the shared memory");
                }
                created
            })
            .as_ref()?;
        Some((shm.shared(), shm.name()))
    }

    static USERS: AtomicUsize = AtomicUsize::new(0);
    static RUNNING: Mutex<bool> = Mutex::new(false);

    fn reader_needed() -> bool {
        USERS.load(Ordering::Acquire) != 0 || ui_active() || has_launcher_subscriber() || vpad_active()
    }

    pub fn ensure_ui_reader() {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if !*running {
            if std::thread::Builder::new().name("pads".into()).spawn(move || read_loop(false)).is_ok() {
                *running = true;
            }
        }
    }

    pub fn start() -> Option<String> {
        let _sdl = sdl_dyn::sdl()?;
        let (_, name) = mapping()?;
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        USERS.fetch_add(1, Ordering::AcqRel);
        if !*running {
            if std::thread::Builder::new().name("pads".into()).spawn(move || read_loop(true)).is_err() {
                USERS.fetch_sub(1, Ordering::AcqRel);
                return None;
            }
            *running = true;
        }
        Some(name.to_string())
    }

    pub fn stop() {
        let mut n = USERS.load(Ordering::Acquire);
        while n > 0 {
            match USERS.compare_exchange_weak(n, n - 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => n = now,
            }
        }
    }

    fn next_connection() -> u32 {
        static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        SERIAL.fetch_add(1, Ordering::Relaxed)
    }

    fn next_gyro_instance() -> Option<u64> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()
    }

    struct OpenPad {
        gyro_instance: Option<u64>,
        sdl_rates: super::gyro::FreshSdlRates,
        reverse_button: super::ReverseGyroButton,
        gyro_endpoint: super::inspection::GyroEndpoint,
        r5: super::action_layers::RearRuntime,
        extended_gate: super::action_layers::ExtendedButtonsGate,
        id: u32,
        gp: Gp,
        name: String,
        cal_key: String,
        conn_id: String,
        family: ControllerFamily,
        has_hid_path: bool,
        vendor: u16,
        product: u16,
        mapping: Option<String>,
        has_gyro: bool,
        aim: super::gyro::AimStream,
        rumble: (u16, u16),
        rumbled: Instant,
        motor_owner: super::haptics::MotorOwner,
        vpad: Option<crate::vpad::VirtualXboxPad>,
        vpad_link: crate::vpad::LinkRecovery,
    }

    fn build_sdl_summary(pads: &[OpenPad], families: &FamilyToggles) -> ConnectedPadSummary {
        let mut summary = ConnectedPadSummary { sdl_active: true, ..Default::default() };
        for o in pads {
            summary.total += 1;
            if let Some(m) = &o.mapping {
                if !summary.sdl_mappings.contains(m) {
                    summary.sdl_mappings.push(m.clone());
                }
            }
            if families.is_enabled(o.family) {
                if o.family == ControllerFamily::Xbox && !o.has_hid_path {
                    summary.xbox_enabled += 1;
                } else {
                    summary.non_xbox_enabled += 1;
                    if o.vendor != 0 || o.product != 0 {
                        let vp = (o.vendor, o.product);
                        if !summary.non_xbox_vid_pids.contains(&vp) {
                            summary.non_xbox_vid_pids.push(vp);
                        }
                    }
                }
            }
        }
        summary
    }

    fn read_loop(has_shm_user: bool) {
        let _ = has_shm_user;
        let sdl = sdl_dyn::sdl();
        let shared = mapping().map(|(s, _)| s);
        if let Some(sdl) = sdl {
            run_sdl_loop(sdl, shared);
        } else {
            run_xinput_ui_loop();
        }
    }

    /// Bit i is set when XInputGetState succeeds for player index i.
    pub(crate) fn native_xinput_slots() -> Option<u8> {
        type GetState = unsafe extern "system" fn(u32, *mut [u8; 16]) -> u32;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        static GET_STATE: OnceLock<Option<GetState>> = OnceLock::new();
        let get = GET_STATE
            .get_or_init(|| {
                for dll in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
                    let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
                    let m = unsafe { LoadLibraryW(wide.as_ptr()) };
                    if m.is_null() {
                        continue;
                    }
                    let g = unsafe { GetProcAddress(m, c"XInputGetState".as_ptr()) };
                    if !g.is_null() {
                        return Some(unsafe { std::mem::transmute::<*mut c_void, GetState>(g) });
                    }
                }
                None
            })
            .as_ref()?;
        let mut slots = 0u8;
        for i in 0..4u32 {
            let mut buf = [0u8; 16];
            if unsafe { get(i, &mut buf) } == 0 {
                slots |= 1 << i;
            }
        }
        Some(slots)
    }

    fn run_sdl_loop(sdl: &'static Sdl, shared: Option<&'static Shared>) {
        unsafe {
            for (k, v) in [
                (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
                (c"SDL_JOYSTICK_THREAD", c"1"),
                (c"SDL_JOYSTICK_HIDAPI_STEAMDECK", c"1"),
            ] {
                (sdl.set_hint)(k.as_ptr(), v.as_ptr());
            }
        }
        if !unsafe { (sdl.init)(sdl_dyn::INIT_GAMEPAD) } {
            let e = sdl_dyn::cstr_lossy(unsafe { (sdl.get_error)() });
            tracing::warn!("controllers: SDL couldn't start: {e}");
            run_xinput_ui_loop();
            return;
        }
        unsafe {
            (sdl.set_joystick_events)(false);
            (sdl.set_gamepad_events)(false);
        }
        sdl_dyn::load_user_mappings(sdl);
        tracing::info!("controllers: SDL3 unified host reader active (Windows)");
        let mut pads: Vec<OpenPad> = Vec::new();
        let mut seen_unmapped: HashSet<u32> = HashSet::new();
        let mut last_launcher = super::inspection::LauncherOutput::default();
        let mut settings_cache = SettingsCache::new();
        let mut last_summary: Option<ConnectedPadSummary> = None;
        let mut last_families: Option<FamilyToggles> = None;
        let mut summary_dirty = true;
        let mut scanned: Option<Instant> = None;
        let mut published = [super::PublishedSlot::default(); shm::SLOTS];
        let mut real_xinput_count = 0usize;
        let mut timed_gyro = sdl_dyn::enable_timed_gyro(sdl);
        let mut gyro_events = Vec::new();
        loop {
            if !reader_needed() {
                let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !reader_needed() {
                    publish_summary_if_changed(&mut last_summary, ConnectedPadSummary::default());
                    for mut o in pads.drain(..) {
                        super::cancel_pulse(&o.conn_id);
                        if o.vpad_link.disabled() && unsafe { (sdl.connected)(o.gp) } {
                            super::other_sdl_motor(&o.motor_owner, sdl, o.gp, 0, 0, 0);
                        }
                        drop(o.vpad);
                        super::release_sdl_motor(&o.motor_owner, sdl, o.gp, true);
                        unsafe { (sdl.close)(o.gp) };
                    }
                    if let Some(s) = shared {
                        for slot in &s.slots {
                            slot.write(None);
                        }
                    }
                    unsafe { (sdl.quit_subsystem)(sdl_dyn::INIT_GAMEPAD) };
                    *running = false;
                    tracing::info!("controllers: stopped reading pads");
                    return;
                }
            }
            if let Some(pump) = sdl.pump_events {
                unsafe { pump() };
            }
            unsafe { (sdl.update)() };
            let force = FORCE_RESCAN.swap(false, Ordering::AcqRel);
            let soft = SOFT_REPROBE.swap(false, Ordering::AcqRel);
            let flush_neutral = FLUSH_NEUTRAL.swap(false, Ordering::AcqRel);
            let mut gyro_fence = force || soft || flush_neutral;
            if flush_neutral {
                for o in &mut pads {
                    if let Some(Err(err)) = o.vpad.as_mut().map(|vp| vp.update(crate::vpad::VirtualPadState::default())) {
                        tracing::warn!("controllers: virtual pad neutral write failed for {}: {err}", o.name);
                        drop(o.vpad.take());
                        if o.vpad_link.failed(Instant::now()) && unsafe { (sdl.connected)(o.gp) } {
                            super::other_sdl_motor(&o.motor_owner, sdl, o.gp, 0, 0, 0);
                        }
                    }
                }
            }
            if force {
                sdl_dyn::load_user_mappings(sdl);
            }
            if force || soft || scanned.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
                scanned = Some(Instant::now());
                real_xinput_count = native_xinput_slots().unwrap_or_default().count_ones() as usize;
                let mut n = 0;
                let ids = unsafe { (sdl.get_gamepads)(&mut n) };
                let list: Vec<u32> = if !ids.is_null() {
                    let v = unsafe { std::slice::from_raw_parts(ids, n.max(0) as usize) }.to_vec();
                    unsafe { (sdl.free)(ids.cast()) };
                    v
                } else {
                    Vec::new()
                };
                sdl_dyn::log_unmapped_joysticks(sdl, &list, &mut seen_unmapped);
                for id in list {
                    if pads.iter().any(|o| o.id == id) {
                        continue;
                    }
                    let gp = unsafe { (sdl.open)(id) };
                    if gp.is_null() {
                        continue;
                    }
                    let name = sdl_dyn::cstr_lossy(unsafe { (sdl.name_for_id)(id) });
                    let kind = unsafe { (sdl.type_for_id)(id) };
                    let vendor = unsafe { (sdl.vendor_for_id)(id) };
                    let product = sdl.product_for_id.map_or(0, |f| unsafe { f(id) });
                    // Skip newly-appeared ViGEmBus virtual Xbox 360 pads created by Aurora
                    // while virtual pad forwarding is active so we never re-read our own output.
                    if vpad_active()
                        && pads.iter().any(|p| p.vpad.is_some())
                        && vendor == 0x045e
                        && product == 0x028e
                    {
                        unsafe { (sdl.close)(gp) };
                        continue;
                    }
                    let family = ControllerFamily::classify(kind, vendor, &name);
                    let mapping = sdl_dyn::mapping_for_gamepad(sdl, gp)
                        .or_else(|| sdl_dyn::mapping_for_id(sdl, id));
                    let has_hid_path = sdl.get_path.is_some_and(|f| {
                        let s = sdl_dyn::cstr_lossy(unsafe { f(gp) }).to_ascii_lowercase();
                        s.contains("hid#") || s.contains("usb#") || s.contains("bthenum#")
                    });
                    let has_gyro = sdl_dyn::enable_sensors(sdl, gp);
                    tracing::info!(
                        "controllers: detected \"{}\" ({}, vid={:04x}, pid={:04x}, hid_path={})",
                        name,
                        family.label(),
                        vendor,
                        product,
                        has_hid_path
                    );
                    let cal_key = device_calibration_key(vendor, product, &name);
                    let conn_id = super::with_hardware_token(format!("sdl-{id}-{}", next_connection()), sdl_dyn::serial(sdl, gp).as_deref());
                    pads.push(OpenPad {
                        gyro_instance: next_gyro_instance(),
                        sdl_rates: Default::default(),
                        reverse_button: Default::default(),
                        gyro_endpoint: Default::default(),
                        r5: Default::default(),
                        extended_gate: Default::default(),
                        id,
                        gp,
                        name,
                        cal_key,
                        conn_id,
                        family,
                        has_hid_path,
                        vendor,
                        product,
                        mapping,
                        has_gyro,
                        aim: Default::default(),
                        rumble: (0, 0),
                        rumbled: Instant::now(),
                        motor_owner: Default::default(),
                        vpad: None,
                        vpad_link: Default::default(),
                    });
                    summary_dirty = true;
                    gyro_fence = true;
                }
            }

            if gyro_fence {
                timed_gyro = sdl_dyn::enable_timed_gyro(sdl);
                for pad in &mut pads {
                    pad.sdl_rates.discard();
                    pad.gyro_endpoint.revoke();
                    pad.aim.retire_live();
                }
            }
            gyro_events.clear();
            let gyro_stream_ok = timed_gyro && !flush_neutral && sdl_dyn::gyro_events(sdl, &mut gyro_events);

            let cfg = settings_cache.get();
            let ergo = super::ergonomics();
            let gyro_config = super::gyro_config();
            let game_id = crate::input_config::active_game_app_id();
            let (game_cfg, game_deadzone, game_trigger_curve) = crate::input_config::game_controller_config_with_deadzone(game_id);
            let paddle_mapping = super::runtime_paddles().effective_mapping(game_id);
            let preferred_slots = super::slot_order();
            if pads.len() > 1 {
                let inventory = super::live_slot_inventory(pads.iter().filter(|pad| unsafe { (sdl.connected)(pad.gp) })
                    .map(|pad| (pad.vendor, pad.product, pad.conn_id.clone(), pad.name.clone())),
                    super::reorder::InputSourceKind::Sdl3);
                let conflicts = super::observe_slot_identity_conflicts(&inventory);
                if !preferred_slots.is_empty() {
                    let models = super::live_slot_models(inventory.iter().map(|pad| (pad.vendor_id, pad.product_id)));
                    pads.sort_by_key(|o| {
                        super::slot_order_rank_for_inventory(&preferred_slots, o.vendor, o.product, &o.conn_id, &o.name,
                            models.get(&(o.vendor, o.product)) == Some(&1), &conflicts)
                    });
                }
            }
            if last_families != Some(cfg.families) {
                last_families = Some(cfg.families);
                summary_dirty = true;
            }
            for pad in &pads { super::release_sdl_motor(&pad.motor_owner, sdl, pad.gp, false); }
            let mut rumble_targets = take_test_rumble();
            let game_active = USERS.load(Ordering::Acquire) > 0;
            let virtual_on = vpad_active();
            let virtual_include_xbox = vpad_include_xbox();
            let ui_on = ui_active();
            let mut ui_list = if ui_on { Vec::with_capacity(pads.len()) } else { Vec::new() };
            let mut launcher_pads = Vec::with_capacity(pads.len());
            let mut haptic_targets = Vec::new();
            let mut shm_idx = 0usize;
            let mut action_devices = Vec::new();
            let mut vpad_idx = 0usize;
            let mut xbox_skipped = 0usize;

            pads.retain_mut(|o| {
                if !unsafe { (sdl.connected)(o.gp) } {
                    super::cancel_pulse(&o.conn_id);
                    tracing::info!("controllers: {} disconnected", o.name);
                    drop(o.vpad.take());
                    super::release_sdl_motor(&o.motor_owner, sdl, o.gp, true);
                    unsafe { (sdl.close)(o.gp) };
                    summary_dirty = true;
                    return false;
                }
                let pad_cal = cfg.calibration_for(&o.cal_key);
                let (buttons, misc, touchpad, paddles, sticks, triggers, sensors, observed_axes) =
                    sdl_dyn::read_raw_with_sensor_poll(sdl, o.gp, true, (ui_on && !flush_neutral).then_some(o.id));
                let motion = sensors.legacy_motion;
                let report_now = Instant::now();
                let expired = o.sdl_rates.expire(report_now);
                if expired {
                    o.gyro_endpoint.revoke();
                    o.aim.retire_live();
                }
                let mut fresh = false;
                if o.has_gyro && gyro_stream_ok {
                    for (_, sample, _) in gyro_events.iter().filter(|(id, _, _)| *id == o.id) {
                        fresh |= o.sdl_rates.accept(*sample, report_now);
                    }
                } else {
                    o.sdl_rates.discard();
                }
                let discontinuity = o.sdl_rates.take_discontinuity() | o.sdl_rates.take_clock_change();
                if discontinuity {
                    o.gyro_endpoint.revoke();
                    o.aim.retire_live();
                }
                let timed = o.sdl_rates.current_report(report_now);
                let report = timed.zip(o.gyro_instance).map(|((rate, received_at), generation)|
                    super::GyroReportStamp::from_rate(rate, generation, received_at))
                    .filter(|stamp| !flush_neutral && stamp.is_fresh_at(report_now));
                let gyro_bias = o.gyro_endpoint.observe(Some(&o.conn_id), report
                    .filter(|_| pad_cal.gyro_enabled && motion.is_some())
                    .map(|_| super::inspection::GyroSource::Sdl3));
                let paddles = super::PaddleSample::gated(&mut o.extended_gate, game_cfg.as_ref(), paddles);
                o.r5.bind(&o.conn_id);
                let rear_cfg = if !flush_neutral && !super::inspection::active()
                    && cfg.families.is_enabled(o.family) && (game_active || virtual_on) {
                    game_cfg.as_ref()
                } else { None };
                let mut r5_mask = super::rear_sample(&mut o.r5, game_id, rear_cfg,
                    paddles.effective, buttons).mask();
                let lx_f = sticks[0] as f32 / 32767.0;
                let ly_f = sticks[1] as f32 / 32767.0;
                let rx_f = sticks[2] as f32 / 32767.0;
                let ry_f = sticks[3] as f32 / 32767.0;
                let lt_f = triggers[0].max(0) as f32 / 32767.0;
                let rt_f = triggers[1].max(0) as f32 / 32767.0;
                let touchpads = sdl_dyn::read_touchpads(sdl, o.gp, touchpad);
                if pad_cal.rumble_enabled && let Some(priority) = super::sdl_haptic_priority(sdl, o.gp, o.vendor, &touchpads) {
                    haptic_targets.push((o.conn_id.clone(), priority));
                }
                launcher_pads.push(build_launcher_sample(
                    o.id,
                    super::runtime_configured_paddles(game_cfg.as_ref(), paddle_mapping, buttons, paddles.effective),
                    misc,
                    lx_f,
                    ly_f,
                    rx_f,
                    ry_f,
                    lt_f,
                    rt_f,
                    touchpads,
                    &pad_cal,
                ).with_glyph_family(super::LauncherGlyphFamily::from_device(o.family, o.vendor, &o.name)));

                let touch = touchpads.iter().any(|t| t.down);
                let effective = super::effective_gyro_config(pad_cal.gyro_enabled, gyro_config, game_cfg.as_ref());
                let hold_mask = effective.filter(|_| report.is_some()).map_or(0, |cfg| cfg.activation_button_mask);
                let mut trigger = super::gyro_trigger(buttons, hold_mask, triggers, paddles, &pad_cal, &ergo, game_trigger_curve, touch);
                o.reverse_button.apply(&mut trigger, effective,
                    |mask| sdl_dyn::reverse_button_value(sdl, o.gp, o.id, mask));
                let mode_changed = o.aim.configure(game_id, effective, gyro_bias);
                // Existing SDL virtual/SHM pad route: the native timed report
                // alone is not authority to reuse the activation/inspection
                // boundary's already-drained sample.
                let gyro_output = o.aim.admit_scoped_live(
                    report.is_some() && !flush_neutral && !super::inspection::active(),
                    !mode_changed && !expired && !discontinuity, fresh, trigger,
                ).then(|| o.aim.gamepad(
                    timed.filter(|_| report.is_some()).map(|(rate, _)| rate.degrees_per_second), trigger,
                )).flatten();
                let mut vstate = build_virtual_pad_state_with_deadzone(
                    buttons,
                    paddles,
                    sticks,
                    triggers,
                    &pad_cal,
                    &ergo,
                    game_cfg.as_ref(),
                    (game_deadzone,game_trigger_curve),
                    paddle_mapping,
                    gyro_output,
                );
                vstate.buttons |= r5_mask;
                let raw_state = {
                    let mut st = State {
                        packet: 0,
                        buttons: vstate.buttons,
                        paddles: paddles.effective.iter().enumerate().fold(0, |mask, (i, down)| mask | (u8::from(*down) << i)),
                        lx: vstate.lx,
                        ly: vstate.ly,
                        rx: vstate.rx,
                        ry: vstate.ry,
                        lt: vstate.lt,
                        rt: vstate.rt,
                        family: o.family.slot_family(),
                        device_id: o.id,
                        ..Default::default()
                    };
                    // Shared memory carries only actual, current timed rates.
                    if pad_cal.gyro_enabled && report.is_some()
                        && let (Some((accel, _)), Some((rate, _))) = (motion, timed)
                    {
                        let corrected = super::apply_gyro_bias(rate.degrees_per_second, gyro_bias);
                        st.set_motion(accel, corrected.map(f32::to_radians));
                    }
                    st
                };

                if let Some(stamp) = rumble_targets.remove(&o.conn_id) {
                    let (low, high) = ergo.rumble.test_motors(pad_cal.rumble_enabled);
                    let accepted = (low != 0 || high != 0)
                        && super::pulse_source_for(&o.conn_id, stamp).is_some_and(|source|
                            super::write_sdl_motor(&o.motor_owner, sdl, o.gp, source, low, high,
                                super::haptics::RumbleConfig::TEST_PULSE_MS).accepted());
                    super::record_pulse(Some(stamp), accepted);
                }

                // A reserved OS virtual slot is not a successful assignment.
                let vpad_slot = crate::vpad::reserve_slot(virtual_on && !game_active
                    && cfg.families.is_enabled(o.family)
                    && (virtual_include_xbox || o.family != ControllerFamily::Xbox || o.has_hid_path), &mut vpad_idx);
                if vpad_slot.is_none() {
                    drop(o.vpad.take());
                    // Retire the old virtual motor before a newly admitted SHM route writes.
                    if o.vpad_link.disabled() {
                        super::other_sdl_motor(&o.motor_owner, sdl, o.gp, 0, 0, 0);
                    }
                }
                // Publish enabled controllers not already backed by a native XInput slot.
                let mut assigned_slot = None;
                let want_shm = game_active
                    && shm_idx < shm::SLOTS
                    && super::should_publish_to_shm(o.family, o.has_hid_path, &cfg.families, real_xinput_count, &mut xbox_skipped);
                if want_shm {
                    if let Some(s) = shared {
                        let calibrated = published[shm_idx].next(raw_state);
                        s.slots[shm_idx].write(Some(calibrated));
                        action_devices.push((o.id, o.conn_id.clone(), Some((shm_idx as u8, s.slots[shm_idx].rumble_generation()))));
                        let raw_want = s.slots[shm_idx].rumble();
                        let want = super::scale_rumble_motors(
                            ergo.rumble,
                            pad_cal.rumble_enabled,
                            raw_want.0,
                            raw_want.1,
                        );
                        if want != o.rumble || (want != (0, 0) && o.rumbled.elapsed() > Duration::from_secs(20)) {
                            let ms = if want == (0, 0) { 0 } else { 30_000 };
                            super::other_sdl_motor(&o.motor_owner, sdl, o.gp, want.0, want.1, ms);
                            o.rumble = want;
                            o.rumbled = Instant::now();
                        }
                        assigned_slot = Some(shm_idx);
                        shm_idx += 1;
                    }
                }

                // Optional OS virtual Xbox 360 gamepad (ViGEmBus) for HeadlessHost launches.
                if let Some(planned_slot) = vpad_slot {
                    if o.vpad.is_none() && !flush_neutral && o.vpad_link.may_create(Instant::now()) {
                        match crate::vpad::VirtualXboxPad::create(&o.name) {
                            Ok(vp) => {
                                tracing::info!("controllers: created {} virtual Xbox pad for {}", crate::vpad::backend_name(), o.name);
                                o.vpad = Some(vp);
                            }
                            Err(e) => {
                                tracing::warn!("controllers: virtual pad for {} failed: {e}", o.name);
                                if o.vpad_link.failed(Instant::now()) {
                                    super::other_sdl_motor(&o.motor_owner, sdl, o.gp, 0, 0, 0);
                                }
                            }
                        }
                    }
                    let mut link_failed = false;
                    if let Some(vp) = o.vpad.as_mut() {
                        match vp.update(vstate) {
                            Ok(()) => {
                                o.vpad_link.healthy();
                                if let Some((raw_low, raw_high)) = vp.poll_rumble() {
                                    let (low, high) = super::scale_rumble_motors(
                                        ergo.rumble, pad_cal.rumble_enabled, raw_low, raw_high,
                                    );
                                    let ms = if low == 0 && high == 0 { 0 } else { 30_000 };
                                    if super::other_sdl_motor(&o.motor_owner, sdl, o.gp, low, high, ms) {
                                        o.vpad_link.rumble(low, high);
                                    }
                                }
                                assigned_slot = Some(planned_slot);
                            }
                            Err(err) => {
                                tracing::warn!("controllers: virtual pad write failed for {}: {err}", o.name);
                                link_failed = true;
                            }
                        }
                    }
                    if link_failed {
                        drop(o.vpad.take());
                        if o.vpad_link.failed(Instant::now()) {
                            super::other_sdl_motor(&o.motor_owner, sdl, o.gp, 0, 0, 0);
                        }
                        o.aim.retire_live();
                    }
                }
                if assigned_slot.is_none() {
                    o.r5 = Default::default();
                    r5_mask = 0;
                }

                if ui_on {
                    let (conn, batt) = sdl_dyn::connection_and_battery(sdl, o.gp);
                    let (accel, gyro, has_m) = match motion {
                        Some((a, g)) => (a, timed.map_or(g.map(f32::to_degrees), |(r, _)| r.degrees_per_second), true),
                        None => ([0.0; 3], [0.0; 3], false),
                    };
                    let mut live = build_live_input_runtime_with_deadzone(
                        buttons,
                        misc,
                        touchpad,
                        paddles,
                        lx_f,
                        ly_f,
                        rx_f,
                        ry_f,
                        lt_f,
                        rt_f,
                        accel,
                        gyro,
                        has_m,
                        &pad_cal,
                        &ergo,
                        gyro_bias,
                        game_cfg.as_ref(),
                        (game_deadzone,game_trigger_curve),
                        paddle_mapping,
                    );
                    super::apply_gyro_to_pad(gyro_output, &mut live);
                    live.pad_test.axes = observed_axes;
                    live.set_raw_gyro_report(report);
                    live.gyro = live.gyro.map(f32::to_radians); // preserve existing SDL display/inspection units
                    live.buttons |= r5_mask;
                    ui_list.push(DetectedController {
                        id: o.conn_id.clone(),
                        name: o.name.clone(),
                        family: o.family,
                        vendor_id: o.vendor,
                        product_id: o.product,
                        connection: conn,
                        slot: assigned_slot,
                        battery_percent: batt,
                        backend: "SDL3",
                        has_rumble: sdl_dyn::has_rumble(sdl, o.gp),
                        has_gyro: o.has_gyro,
                        live,
                    });
                }
                true
            });

            super::publish_action_input_devices(action_devices);
            for (_, stamp) in rumble_targets { super::record_pulse(Some(stamp), false); }
            super::update_haptic_scope(haptic_targets);
            let _ = super::dispatch_ui_haptic(|id, playback| {
                pads.iter().find(|pad| pad.conn_id == id && unsafe { (sdl.connected)(pad.gp) })
                    .is_some_and(|pad| super::submit_sdl_ui(&pad.motor_owner, sdl, pad.gp, playback))
            });
            for pad in &pads { super::release_sdl_motor(&pad.motor_owner, sdl, pad.gp, false); }
            if summary_dirty {
                summary_dirty = false;
                let summary = build_sdl_summary(&pads, &cfg.families);
                publish_summary_if_changed(&mut last_summary, summary);
            }
            emit_launcher_frame(&mut last_launcher, LauncherPadFrame { connected: launcher_pads.len(), pads: launcher_pads });

            if let Some(s) = shared {
                for slot in shm_idx..shm::SLOTS {
                    published[slot].release();
                    s.slots[slot].write(None);
                }
                if game_active {
                    s.heartbeat.store(shm::now_ms(), Ordering::Relaxed);
                }
            }
            if ui_on {
                super::publish_pad_snapshot(DetectionSnapshot {
                    backend: "SDL3",
                    controllers: ui_list,
                    note: None,
                });
            }
            let interval = if game_active || virtual_on { 2 } else if pads.is_empty() { 100 } else { 12 };
            std::thread::sleep(Duration::from_millis(interval));
        }
    }

    /// Fallback when `SDL3.dll` is missing next to Aurora on Windows: expose Xbox XInput pads.
    fn run_xinput_ui_loop() {
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct XPad {
            packet: u32,
            buttons: u16,
            lt: u8,
            rt: u8,
            lx: i16,
            ly: i16,
            rx: i16,
            ry: i16,
        }
        type GetState = unsafe extern "system" fn(u32, *mut XPad) -> u32;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        let mut input: Option<GetState> = None;
        for dll in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
            let m = unsafe { LoadLibraryW(wide.as_ptr()) };
            if m.is_null() {
                continue;
            }
            // The extended function returns the Guide bit alongside the normal buttons.
            let mut g = unsafe { GetProcAddress(m, 100usize as *const c_char) };
            if g.is_null() {
                g = unsafe { GetProcAddress(m, c"XInputGetState".as_ptr()) };
            }
            if !g.is_null() {
                input = Some(unsafe { std::mem::transmute::<*mut c_void, GetState>(g) });
                break;
            }
        }
        const XINPUT_NAMES: [&str; 4] = [
            "Xbox Controller #1",
            "Xbox Controller #2",
            "Xbox Controller #3",
            "Xbox Controller #4",
        ];
        let mut connection_epochs = [None; 4];
        const XINPUT_CAL_KEY: &str = "045e:0000";

        let mut last_launcher = super::inspection::LauncherOutput::default();
        let mut settings_cache = SettingsCache::new();
        let mut last_summary: Option<ConnectedPadSummary> = None;
        loop {
            if !reader_needed() {
                let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !reader_needed() {
                    publish_summary_if_changed(&mut last_summary, ConnectedPadSummary::default());
                    *running = false;
                    return;
                }
            }
            let cfg = settings_cache.get();
            let ergo = super::ergonomics();
            let (game_cfg, game_deadzone, game_trigger_curve) = crate::input_config::game_controller_config_with_deadzone(crate::input_config::active_game_app_id());
            let mut rumble_targets = take_test_rumble();
            let ui_on = ui_active();
            let mut list = Vec::new();
            let mut launcher_pads = Vec::new();
            if let Some(get) = input {
                for i in 0..4usize {
                    let mut xp = XPad::default();
                    if unsafe { get(i as u32, &mut xp) } == 0 {
                        let epoch = connection_epochs[i].get_or_insert_with(next_connection);
                        let conn_id = format!("xinput-{i}-{epoch}");
                        let pad_cal = cfg.calibration_for(XINPUT_CAL_KEY);
                        let lx_f = (xp.lx as f32 / 32767.0).clamp(-1.0, 1.0);
                        let ly_f = (xp.ly as f32 / 32767.0).clamp(-1.0, 1.0);
                        let rx_f = (xp.rx as f32 / 32767.0).clamp(-1.0, 1.0);
                        let ry_f = (xp.ry as f32 / 32767.0).clamp(-1.0, 1.0);
                        let lt_f = (xp.lt as f32 / 255.0).clamp(0.0, 1.0);
                        let rt_f = (xp.rt as f32 / 255.0).clamp(0.0, 1.0);
                        launcher_pads.push(build_launcher_sample(
                            i as u32 + 1,
                            xp.buttons,
                            false,
                            lx_f,
                            ly_f,
                            rx_f,
                            ry_f,
                            lt_f,
                            rt_f,
                            Default::default(),
                            &pad_cal,
                        ).with_glyph_family(Some(super::LauncherGlyphFamily::Xbox)));
                        if let Some(stamp) = rumble_targets.remove(&conn_id) {
                            // XInput exposes a slot, not a verifiable hardware identity.
                            // An invisible same-slot replacement must not receive a diagnostic.
                            super::record_pulse(Some(stamp), false);
                        }
                        if ui_on {
                            let live = build_live_input_runtime_with_deadzone(
                                xp.buttons,
                                false,
                                false,
                                [false; 4],
                                lx_f,
                                ly_f,
                                rx_f,
                                ry_f,
                                lt_f,
                                rt_f,
                                [0.0; 3],
                                [0.0; 3],
                                false,
                                &pad_cal,
                                &ergo,
                                super::gyro::GyroBias::default(),
                                game_cfg.as_ref(),
                                (game_deadzone,game_trigger_curve),
                                None,
                            );
                            list.push(DetectedController {
                                id: conn_id.clone(),
                                name: XINPUT_NAMES[i].to_owned(),
                                family: ControllerFamily::Xbox,
                                vendor_id: 0x045e,
                                product_id: 0,
                                connection: ConnectionKind::Unknown,
                                slot: Some(i),
                                battery_percent: None,
                                backend: "XInput",
                                has_rumble: false,
                                has_gyro: false,
                                live,
                            });
                        }
                    } else if let Some(epoch) = connection_epochs[i].take() {
                        super::cancel_pulse(&format!("xinput-{i}-{epoch}"));
                    }
                }
            }
            for (_, stamp) in rumble_targets { super::record_pulse(Some(stamp), false); }
            let total = launcher_pads.len();
            publish_summary_if_changed(
                &mut last_summary,
                ConnectedPadSummary {
                    total,
                    xbox_enabled: if cfg.families.xbox { total } else { 0 },
                    non_xbox_enabled: 0,
                    non_xbox_vid_pids: Vec::new(),
                    sdl_mappings: Vec::new(),
                    sdl_mapping_families: Vec::new(),
                    sdl_mapping_evidence: Vec::new(),
                    sdl_active: false,
                },
            );
            emit_launcher_frame(&mut last_launcher, LauncherPadFrame { connected: total, pads: launcher_pads });
            let interval = if total == 0 { 100 } else { 16 };
            if ui_on {
                super::publish_pad_snapshot(DetectionSnapshot {
                    backend: "XInput",
                    controllers: list,
                    note: Some("SDL3.dll is missing next to Aurora; only Xbox XInput controllers are visible.".into()),
                });
            }
            std::thread::sleep(Duration::from_millis(interval));
        }
    }
}

#[cfg(any(not(windows), test))]
mod deck_uhid_identity {
    use std::{collections::HashSet, path::{Path, PathBuf}, time::{Duration, Instant}};

    // This identity is deliberately separate from an evdev input directory.
    // Never pass it to sibling IMU discovery, sysfs mapping repair or evdev FF.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct DeckHidraw {
        pub(super) device: PathBuf,
        pub(super) parent: PathBuf,
        pub(super) node_key: (u64, u64, u64),
        pub(super) parent_key: (u64, u64),
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct DeckBinding {
        pub(super) instance: u32,
        pub(super) connection: u32,
        pub(super) raw: DeckHidraw,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct DeckTarget {
        pub(super) owner: String,
        object: String,
    }

    pub(super) fn deck_target_with(query: impl Fn(&[&str]) -> Option<String>) -> Option<DeckTarget> {
        const BUS: &str = "org.shadowblip.InputPlumber";
        const COMPOSITE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
        const IFACE: &str = "org.shadowblip.Input.CompositeDevice";
        const TARGET: &str = "org.shadowblip.Input.Target";
        fn scalar(s: &str) -> Option<&str> {
            s.trim().strip_prefix("s \"")?.strip_suffix('"')
        }
        let owner_call = || query(&["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus", "GetNameOwner", "s", BUS]);
        let owner_value = owner_call()?;
        let owner = scalar(&owner_value)?;
        let unique = owner.strip_prefix(':')?;
        if !unique.contains('.') || unique.split('.').any(|part| part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))) {
            return None;
        }
        let prop = |p: &str, iface: &str, key: &str| query(&["get-property", owner, p, iface, key]);
        if scalar(&prop(COMPOSITE, IFACE, "Name")?)? != "AYN Odin 3" { return None; }
        let paths = prop(COMPOSITE, IFACE, "TargetDevices")?;
        let mut fields = paths.split_ascii_whitespace();
        if !matches!(fields.next(), Some("ao" | "as")) { return None; }
        let count = fields.next()?.parse::<usize>().ok().filter(|n| matches!(*n, 3 | 4))?;
        let mut seen = HashSet::new();
        let (mut deck, mut keyboard, mut mouse, mut xb) = (None, false, false, false);
        for field in fields {
            let p = field.strip_prefix('"')?.strip_suffix('"')?;
            let tail = p.strip_prefix("/org/shadowblip/InputPlumber/")?;
            if seen.len() >= count || !seen.insert(p) || tail.split('/').any(|s| s.is_empty()
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) { return None; }
            match scalar(&prop(p, TARGET, "DeviceType")?)? {
                "deck-uhid" if deck.is_none() => deck = Some(p),
                "keyboard" if !keyboard => keyboard = true,
                "mouse" if !mouse => mouse = true,
                "xb360" if !xb => xb = true, // never a candidate for the Deck lease
                _ => return None,
            }
        }
        let object = deck?;
        if !keyboard || !mouse || seen.len() != count || xb != (count == 4)
            || prop(COMPOSITE, IFACE, "TargetDevices")?.trim() != paths.trim()
            || scalar(&prop(object, TARGET, "DeviceType")?)? != "deck-uhid"
            || scalar(&owner_call()?)? != owner {
            return None;
        }
        Some(DeckTarget { owner: owner.to_owned(), object: object.to_owned() })
    }

    pub(super) fn numbered(name: &str, prefix: &str) -> bool {
        name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }

    pub(super) fn deck_uhid_parent_name(name: &str) -> bool {
        name.strip_prefix("0003:28DE:12F0.")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    pub(super) fn keep_deck_binding(
        candidates: impl IntoIterator<Item = DeckBinding>,
        path_views: impl Fn(&Path) -> usize,
        observe: impl Fn(&Path) -> Option<DeckHidraw>,
    ) -> Option<DeckBinding> {
        let mut candidates = candidates.into_iter();
        let binding = candidates.next()?;
        if candidates.next().is_some() || binding.connection == 0 || binding.instance == 0
            || path_views(&binding.raw.device) != 1
            || observe(&binding.raw.device).as_ref() != Some(&binding.raw) { return None; }
        Some(binding)
    }

    const DECK_OWNER_MAX_AGE: Duration = Duration::from_millis(1800);


    pub(super) fn proof_required(odin_session: bool, has_kernel_input: bool, vendor: u16, product: u16) -> bool {
        odin_session && !has_kernel_input && (vendor, product) == (0x28de, 0x12f0)
    }

    pub(super) fn sample_ready(generation: Option<u32>, changed: bool, neutral: bool) -> bool {
        generation.is_some() && !changed && !neutral
    }

    // Opening the SDL gamepad can precede InputPlumber's owner proof and
    // sensor initialization. A single early false result must not strand a
    // legitimate live connection forever. Only the exact current proof
    // generation may invoke the already-supported SDL gyro enable operation.
    const DECK_GYRO_RETRY: Duration = Duration::from_millis(500);

    #[derive(Default)]
    pub(super) struct DeckGyroEnable {
        generation: Option<u32>,
        last_attempt: Option<Instant>,
        enabled: bool,
    }

    impl DeckGyroEnable {
        pub(super) fn ready(&mut self, generation: Option<u32>, now: Instant,
            enable: impl FnOnce() -> bool) -> bool {
            let generation = generation.filter(|g| *g != 0);
            if self.generation != generation {
                *self = Self { generation, ..Self::default() };
            }
            if generation.is_none() { return false; }
            if self.enabled { return true; }
            if self.last_attempt.is_some_and(|at| now.checked_duration_since(at)
                .is_none_or(|age| age < DECK_GYRO_RETRY)) { return false; }
            self.last_attempt = Some(now);
            self.enabled = enable();
            // This iteration's event batch was already drained before the
            // enable call. A successful enable permits only later reports.
            false
        }
    }

    #[derive(Default)]
    pub(super) struct DeckProof {
        candidate: Option<DeckBinding>,
        // The proof owns the only strong incarnation token. A consumer can
        // observe its weak identity but cannot prolong a retired proof.
        live: Option<(DeckTarget, Instant, u32, std::sync::Arc<()>)>,
    }

    impl DeckProof {
        pub(super) fn select(&mut self, candidate: Option<DeckBinding>) -> bool {
            if self.candidate == candidate { return false; }
            *self = Self { candidate, ..Self::default() };
            true
        }

        pub(super) fn candidate(&self) -> Option<&DeckBinding> {
            self.candidate.as_ref()
        }

        pub(super) fn observe(
            &mut self, proven: Option<(DeckTarget, Instant)>, now: Instant, allocate: impl FnOnce() -> u32,
        ) {
            self.live = proven
                .filter(|(_, sampled)| self.candidate.is_some()
                    && now.checked_duration_since(*sampled).is_some_and(|age| age < DECK_OWNER_MAX_AGE))
                .map(|(target, sampled)| {
                    let (generation, witness) = self.live.as_ref()
                        .filter(|(old, at, _, _)| *old == target
                            && now.checked_duration_since(*at).is_some_and(|age| age < DECK_OWNER_MAX_AGE))
                        .map(|(_, _, generation, witness)| (*generation, witness.clone()))
                        .unwrap_or_else(|| (allocate(), std::sync::Arc::new(())));
                    (target, sampled, generation, witness)
                });
        }

        // Read the very same live owner observation used by generation().
        // Its original deadline, not the caller's poll time, bounds the
        // independently held consumer identity; this never refreshes it.
        pub(super) fn current_binding(&self, now: Instant) -> Option<(&DeckBinding, &DeckTarget, u32, Instant, std::sync::Weak<()>)> {
            let selected = self.candidate.as_ref()?;
            let (target, sampled, generation, witness) = self.live.as_ref()?;
            if selected.instance == 0 || selected.connection == 0 || *generation == 0
                || self.generation(selected.instance, selected.connection, now) != Some(*generation) {
                return None;
            }
            Some((selected, target, *generation, sampled.checked_add(DECK_OWNER_MAX_AGE)?, std::sync::Arc::downgrade(witness)))
        }

        pub(super) fn generation(&self, instance: u32, connection: u32, now: Instant) -> Option<u32> {
            let selected = self.candidate.as_ref()?;
            let (_, sampled, generation, _) = self.live.as_ref()?;
            (selected.instance == instance && selected.connection == connection
                && now.checked_duration_since(*sampled).is_some_and(|age| age < DECK_OWNER_MAX_AGE))
                .then_some(*generation)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;

        fn binding() -> DeckBinding {
            DeckBinding {
                instance: 42,
                connection: 11,
                raw: DeckHidraw {
                    device: "/dev/hidraw0".into(),
                    parent: "/sys/devices/virtual/misc/uhid/0003:28DE:12F0.0001".into(),
                    node_key: (1, 2, 3),
                    parent_key: (4, 5),
                },
            }
        }

        #[test]
        fn ui_w20_deck_uhid_unique_binding_without_evdev() {
            assert!(proof_required(true, false, 0x28de, 0x12f0));
            assert!(!proof_required(true, true, 0x28de, 0x12f0)); // legacy evdev remains primary
            assert!(!proof_required(false, false, 0x28de, 0x12f0));
            assert!(!proof_required(true, false, 0x28de, 0x11ff));
            assert!(!proof_required(true, false, 0x045e, 0x028e));
            assert!(deck_uhid_parent_name("0003:28DE:12F0.0001"));
            assert!(!deck_uhid_parent_name("0003:28DE:11FF.0001"));
            assert!(!deck_uhid_parent_name("0005:28DE:12F0.0001"));
            assert!(!deck_uhid_parent_name("0003:28DE:12F0.fake"));
            assert!(numbered("hidraw0", "hidraw"));
            assert!(!numbered("hidraw", "hidraw"));

            let a = binding();
            let exact = |p: &Path| (p == a.raw.device.as_path()).then(|| a.raw.clone());
            assert_eq!(keep_deck_binding([a.clone()], |_| 1, exact), Some(a.clone()));
            assert!(keep_deck_binding([], |_| 1, exact).is_none());
            assert!(keep_deck_binding([a.clone(), a.clone()], |_| 2, exact).is_none());
            assert!(keep_deck_binding([a.clone()], |_| 2, exact).is_none()); // second view even unproven
            assert!(keep_deck_binding([a.clone()], |_| 0, exact).is_none());
            assert!(keep_deck_binding([a.clone()], |_| 1, |_| None).is_none()); // refuse access failure
            let mut reused = a.raw.clone();
            reused.node_key.1 += 1;
            assert!(keep_deck_binding([a.clone()], |_| 1, |_| Some(reused.clone())).is_none());
            reused = a.raw.clone();
            reused.parent_key.1 += 1;
            assert!(keep_deck_binding([a], |_| 1, |_| Some(reused.clone())).is_none());
        }

        #[derive(Clone, Copy)]
        enum BusFixture {
            Stable, StableWithoutXb, OwnerSwitch, TargetSwap, DuplicateDeck, NoDeck, Denied, WrongComposite,
        }

        fn bus(f: BusFixture) -> Option<DeckTarget> {
            const P: &str = "/org/shadowblip/InputPlumber/";
            let owners = Cell::new(0);
            let lists = Cell::new(0);
            deck_target_with(|args| {
                let scalar = |value: &str| Some(format!("s \"{value}\"\n"));
                if args[0] == "call" {
                    assert_eq!(&args[4..], &["GetNameOwner", "s", "org.shadowblip.InputPlumber"]);
                    let n = owners.get();
                    owners.set(n + 1);
                    return scalar(if n != 0 && matches!(f, BusFixture::OwnerSwitch) { ":1.8" } else { ":1.7" });
                }
                assert_eq!(args[0], "get-property");
                assert_eq!(args[1], ":1.7"); // not the well-known name after pinning
                let obj = args[2].strip_prefix(P)?;
                match (obj, args[4]) {
                    ("CompositeDevice0", "Name") => scalar(if matches!(f, BusFixture::WrongComposite) {
                        "Other device"
                    } else { "AYN Odin 3" }),
                    ("CompositeDevice0", "TargetDevices") => {
                        let n = lists.get();
                        lists.set(n + 1);
                        let deck = if n != 0 && matches!(f, BusFixture::TargetSwap) { "Deck1" } else { "Deck0" };
                        if matches!(f, BusFixture::StableWithoutXb) {
                            Some(format!("ao 3 \"{P}{deck}\" \"{P}Keys\" \"{P}Mouse\"\n"))
                        } else {
                            Some(format!("ao 4 \"{P}{deck}\" \"{P}Keys\" \"{P}Mouse\" \"{P}XB0\"\n"))
                        }
                    }
                    ("Deck0", "DeviceType") => match f {
                        BusFixture::Denied => None,
                        BusFixture::NoDeck => scalar("xb360"),
                        _ => scalar("deck-uhid"),
                    },
                    ("Keys", "DeviceType") => scalar("keyboard"),
                    ("Mouse", "DeviceType") => scalar("mouse"),
                    ("XB0", "DeviceType") => scalar(if matches!(f, BusFixture::DuplicateDeck) { "deck-uhid" } else { "xb360" }),
                    _ => None,
                }
            })
        }

        #[test]
        fn ui_w20_deck_uhid_owner_and_legitimate_target_are_pinned() {
            let t = bus(BusFixture::Stable).unwrap();
            assert_eq!(t.owner, ":1.7");
            assert!(t.object.ends_with("/Deck0")); // optional Xbox never substitutes
            assert_eq!(bus(BusFixture::StableWithoutXb), Some(t));
            for rejected in [BusFixture::OwnerSwitch, BusFixture::TargetSwap, BusFixture::DuplicateDeck,
                BusFixture::NoDeck, BusFixture::Denied, BusFixture::WrongComposite] {
                assert!(bus(rejected).is_none());
            }
        }

        #[test]
        fn ui_w20_deck_uhid_lease_retires_on_topology_owner_target_or_disconnect() {
            let now = Instant::now();
            let a = binding();
            let target = |owner: &str, object: &str| DeckTarget { owner: owner.into(), object: object.into() };
            let mut state = DeckProof::default();
            assert!(state.select(Some(a.clone())));
            assert!(!state.select(Some(a.clone())));
            assert_eq!(state.candidate(), Some(&a));
            assert_eq!(state.generation(42, 11, now), None);
            let sample = |s: &mut DeckProof, owner, object, allocate| {
                s.observe(Some((target(owner, object), now)), now, || allocate);
            };
            sample(&mut state, ":1.7", "/Deck0", 20);
            assert_eq!(state.generation(42, 11, now), Some(20));
            assert_eq!(state.generation(43, 11, now), None);
            assert_eq!(state.generation(42, 12, now), None);
            sample(&mut state, ":1.7", "/Deck0", 21);
            assert_eq!(state.generation(42, 11, now), Some(20));
            sample(&mut state, ":1.8", "/Deck0", 21);
            assert_eq!(state.generation(42, 11, now), Some(21));
            sample(&mut state, ":1.8", "/Deck1", 22);
            assert_eq!(state.generation(42, 11, now), Some(22));
            assert_eq!(state.generation(42, 11, now + DECK_OWNER_MAX_AGE), None);
            state.observe(None, now, || panic!("failed probe cannot allocate"));
            assert_eq!(state.generation(42, 11, now), None);
            sample(&mut state, ":1.8", "/Deck1", 23);
            let mut reused = a;
            reused.raw.node_key.1 += 1;
            assert!(state.select(Some(reused)));
            assert_eq!(state.generation(42, 11, now), None);
            sample(&mut state, ":1.8", "/Deck1", 24);
            assert_eq!(state.generation(42, 11, now), Some(24));
            assert!(state.select(None));
            assert_eq!(state.generation(42, 11, now), None);
        }

        #[test]
        fn w51_deck_gyro_cold_enable_retries_only_on_fresh_proof_and_fences_queued_events() {
            let start = Instant::now();
            let mut gate = DeckGyroEnable::default();
            let calls = Cell::new(0);
            let enable = |success| { calls.set(calls.get() + 1); success };
            assert!(!gate.ready(None, start, || panic!("no owner proof")));
            assert!(!gate.ready(Some(0), start, || panic!("zero generation")));
            assert!(!gate.ready(Some(21), start, || enable(false)));
            assert_eq!(calls.get(), 1);
            assert!(!gate.ready(Some(21), start + Duration::from_millis(499), || panic!("too early")));
            assert!(!gate.ready(Some(21), start + DECK_GYRO_RETRY, || enable(true))); // already-drained batch
            assert_eq!(calls.get(), 2);
            assert!(gate.ready(Some(21), start + DECK_GYRO_RETRY + Duration::from_millis(1),
                || panic!("do not re-enable on every poll")));
            assert!(!gate.ready(None, start + DECK_GYRO_RETRY + Duration::from_millis(2), || panic!("lost proof")));
            assert!(!gate.ready(Some(22), start + DECK_GYRO_RETRY + Duration::from_millis(3), || enable(true)));
            assert!(gate.ready(Some(22), start + DECK_GYRO_RETRY + Duration::from_millis(4),
                || panic!("same new owner")));
            assert!(!gate.ready(Some(23), start + DECK_GYRO_RETRY + Duration::from_millis(5), || enable(false)));
            assert!(!gate.ready(Some(23), start + DECK_GYRO_RETRY + Duration::from_millis(6),
                || panic!("old enable never transfers")));
            assert_eq!(calls.get(), 4);
        }

        #[test]
        fn w51_deck_gyro_current_owner_can_publish_only_a_later_timed_sample() {
            use super::super::{gyro, selected_sdl_gyro_report};
            let now = Instant::now();
            let mut proof = DeckProof::default();
            let mut sensor = DeckGyroEnable::default();
            let mut reports = gyro::FreshSdlRates::default();
            assert!(proof.select(Some(binding())));
            assert!(!sensor.ready(proof.generation(42, 11, now), now, || panic!("unproven owner")));
            proof.observe(Some((bus(BusFixture::Stable).unwrap(), now)), now, || 51);
            let generation = proof.generation(42, 11, now);
            assert!(!sensor.ready(generation, now, || true)); // enable success cannot reuse queued event
            assert!(reports.current_report(now).is_none());
            let later = now + Duration::from_millis(1);
            assert!(sensor.ready(proof.generation(42, 11, later), later, || panic!("already enabled")));
            let report = gyro::TimedRate { clock: gyro::MotionClock::SdlDevice, ns: 73,
                degrees_per_second: [1.0, 2.0, 3.0] };
            assert!(reports.accept(report, later));
            let sample = selected_sdl_gyro_report(reports.current_report(later),
                proof.generation(42, 11, later).map(u64::from), None, later).unwrap();
            assert_eq!(sample.stamp.generation, 51);
            assert_eq!(sample.stamp.timestamp_ns, 73);
            assert_eq!(sample.acceleration, None);
            assert!(!reports.accept(report, later)); // duplicate is not new live motion
            proof.observe(None, later, || panic!("failed owner proof cannot mint"));
            assert!(!sensor.ready(proof.generation(42, 11, later), later, || panic!("lost owner")));
            reports.discard(); // same production retirement path
            assert!(selected_sdl_gyro_report(reports.current_report(later),
                proof.generation(42, 11, later).map(u64::from), None, later).is_none());
            assert!(reports.current_report(later).is_none());
        }

        #[test]
        fn ui_w20_deck_uhid_frames_and_back_buttons_are_never_manufactured() {
            use super::super::{action_layers::ExtendedButtonsGate, gyro, selected_sdl_gyro_report,
                GYRO_REPORT_MAX_AGE};
            let t0 = Instant::now();
            let mut cache = gyro::FreshSdlRates::default();
            let mut accepted = 0;
            assert!(!sample_ready(None, false, false));
            assert!(!sample_ready(Some(7), true, false)); // batch drained during proof change
            assert!(!sample_ready(Some(7), false, true)); // neutralization
            assert!(sample_ready(Some(7), false, false));
            assert!(selected_sdl_gyro_report(None, Some(7), None, t0).is_none());
            for n in 1..=120 {
                let at = t0 + Duration::from_millis(n * 5);
                let rate = gyro::TimedRate { clock: gyro::MotionClock::SdlDevice, ns: n, degrees_per_second: [1.0; 3] };
                if cache.accept(rate, at) { accepted += 1; }
                assert!(!cache.accept(rate, at));
                let report = cache.current_report(at);
                assert!(selected_sdl_gyro_report(report, None, None, at).is_none());
                let sample = selected_sdl_gyro_report(report, Some(7), None, at).unwrap();
                assert_eq!(sample.stamp.generation, 7);
                assert_eq!(sample.stamp.timestamp_ns, n);
                assert_eq!(sample.acceleration, None);
                assert!(selected_sdl_gyro_report(report, Some(7), None, at + GYRO_REPORT_MAX_AGE).is_none());
            }
            assert_eq!(accepted, 120);
            cache.discard();
            assert!(cache.current_report(t0 + Duration::from_millis(700)).is_none());

            let mut gate = ExtendedButtonsGate::default();
            let held = [false, true, false, false];
            let clear = [false; 4];
            assert_eq!(gate.sample(false, held), clear);
            assert_eq!(gate.sample(true, held), clear);
            assert_eq!(gate.sample(true, clear), clear);
            assert_eq!(gate.sample(true, held), held);
            assert_eq!(gate.sample(false, held), clear);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::deck_uhid_identity::{self, DeckBinding, DeckHidraw, DeckProof, DeckTarget,
        deck_target_with, deck_uhid_parent_name, keep_deck_binding, numbered};
    use super::{
        ConnectedPadSummary, ConnectionKind, ControllerFamily, DetectedController, DetectionSnapshot, FLUSH_NEUTRAL,
        FORCE_RESCAN, FamilyToggles, LiveInput, SOFT_REPROBE, SettingsCache,
        adaptive_sdl_interval_ms, build_launcher_sample, build_live_input_runtime_with_deadzone, build_virtual_pad_state_with_deadzone,
        device_calibration_key, emit_launcher_frame, has_active_launcher_input, has_launcher_subscriber,
        haptics_pending, publish_summary_if_changed,
        sdl_dyn::{self, Gp, Sdl},
        take_test_rumble, ui_active, vpad_active, vpad_include_xbox,
    };
    use std::collections::{HashMap, HashSet};
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    static RUNNING: Mutex<bool> = Mutex::new(false);

    fn reader_needed() -> bool {
        ui_active() || has_launcher_subscriber() || vpad_active()
    }

    pub fn ensure_ui_reader() {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if !*running {
            if std::thread::Builder::new().name("pads-linux".into()).spawn(read_loop).is_ok() {
                *running = true;
            }
        }
    }

    // The top-bar subscriber runs only this metadata worker. Do not share the
    // SDL/evdev reader lifetime: it initializes gamepads, haptics and OdinMotion.
    static INVENTORY_RUNNING: Mutex<bool> = Mutex::new(false);

    pub(super) fn ensure_inventory_reader() {
        let mut running = INVENTORY_RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if !*running && std::thread::Builder::new().name("pads-inventory".into())
            .spawn(inventory_loop).is_ok()
        {
            *running = true;
        }
    }

    #[derive(Hash, PartialEq, Eq)]
    struct InventoryDevice {
        kernel: PathBuf,
        device: u64,
        inode: u64,
        vendor: u16,
        product: u16,
        family: ControllerFamily,
    }

    // Follow only the controller's own kernel input/HID parent, never the
    // handset battery or a same-name/serial guess in the global power tree.
    fn scoped_pad_battery(kernel: &Path) -> Option<u8> {
        for node in kernel.ancestors().take(3) {
            let hid = std::fs::read_link(node.join("subsystem")).ok()
                .is_some_and(|p| p.file_name() == Some(std::ffi::OsStr::new("hid")));
            if node != kernel && !hid { continue; }
            if let Ok(entries) = std::fs::read_dir(node.join("power_supply")) {
                let mut batteries = entries.filter_map(Result::ok).map(|e| e.path()).filter(|path| {
                    std::fs::read_to_string(path.join("type")).is_ok_and(|t| t.trim() == "Battery")
                        && match std::fs::read_to_string(path.join("scope")) {
                            Ok(scope) => scope.trim() == "Device",
                            // Some drivers do not export scope. Only the exact
                            // physical HID parent's own battery may omit it.
                            Err(err) => hid && err.kind() == std::io::ErrorKind::NotFound,
                        }
                });
                let first = batteries.next()?;
                if batteries.next().is_some() { return None; }
                if std::fs::read_to_string(first.join("present")).is_ok_and(|p| p.trim() != "1") { return None; }
                return std::fs::read_to_string(first.join("capacity")).ok()?
                    .trim().parse::<u8>().ok().filter(|pct| *pct <= 100);
            }
            if hid { break; }
        }
        None
    }

    fn inventory_loop() {
        use std::os::unix::fs::MetadataExt;
        let Some(bus) = super::INVENTORY.get() else { return; };
        let mut activation = None;
        let mut instances = super::InventoryInstances::new();
        let events = UeventMonitor::open();
        loop {
            let Some(current) = bus.activation() else {
                let mut running = INVENTORY_RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if bus.activation().is_none() { *running = false; return; }
                continue;
            };
            if activation != Some(current) {
                activation = Some(current);
                instances = super::InventoryInstances::new();
            }
            let now = Instant::now();
            let snapshot = match try_discover_sysfs_pads(Path::new("/sys/class/input"), Path::new("/dev/input")) {
                Ok(pads) => instances.replace(pads.into_iter().filter_map(|pad| {
                    let kernel = pad.kernel_path?;
                    let event = pad.event_node?;
                    let before = std::fs::metadata(&kernel).ok()?;
                    let battery = if pad.connection == ConnectionKind::Wireless {
                        scoped_pad_battery(&kernel)
                    } else { None };
                    let after = std::fs::metadata(&kernel).ok()?;
                    if (before.dev(), before.ino()) != (after.dev(), after.ino())
                        || evdev_identity(&event).as_ref() != Some(&kernel)
                    { return None; }
                    Some((InventoryDevice { kernel, device: before.dev(), inode: before.ino(),
                        vendor: pad.vendor_id, product: pad.product_id, family: pad.family }, pad.connection, battery))
                }), now),
                Err(_) => {
                    instances = super::InventoryInstances::new();
                    super::PadInventorySnapshot::default()
                }
            };
            bus.publish(current, snapshot);
            // Input/hidraw hotplug wakes the next observation immediately.
            // The 1s timeout provides real fresh evidence even with no changes.
            if let Some(events) = &events { events.wait_or_sleep(1000); }
            else { std::thread::sleep(Duration::from_secs(1)); }
        }
    }

    // An SDL instance number can be reused after a forced scan. Keep
    // the connection serial alive across reader restarts as well.
    fn next_sdl_connection() -> u32 {
        static SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        loop {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            if serial != 0 {
                return serial;
            }
        }
    }

    fn sdl_connection_id(instance: u32, serial: u32) -> String {
        format!("sdl-{instance}-{serial}")
    }

    #[test]
    fn rescanned_sdl_instance_cannot_receive_a_stale_selection() {
        let first = next_sdl_connection();
        let second = next_sdl_connection();
        let selected = sdl_connection_id(1, first);
        assert_eq!(selected, sdl_connection_id(1, first));
        assert_ne!(selected, sdl_connection_id(1, second));
        assert_ne!(selected, sdl_connection_id(2, first));
    }

    /// Kernel signatures alone cannot prove a common controller. Pair only the unique virtual
    /// outputs of a confirmed AYN Odin composite; physical USB/BT twins are never candidates.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum OdinFace { Deck, Ds5, Xb360 }
    fn odin_face(kernel: &Path, vendor: u16, product: u16) -> Option<OdinFace> {
        let face = match (vendor, product) {
            (0x28de, 0x1205 | 0x12f0) if kernel.starts_with("/sys/devices/virtual/misc/uhid") => OdinFace::Deck,
            (0x054c, 0x0ce6) if kernel.starts_with("/sys/devices/virtual/misc/uhid") => OdinFace::Ds5,
            (0x045e, 0x028e) if kernel.starts_with("/sys/devices/virtual/input") => OdinFace::Xb360,
            _ => return None,
        };
        let bus = read_hex_u16(&kernel.join("id/bustype"));
        if bus != 3 && !(face == OdinFace::Ds5 && bus == 5) { return None; }
        let name = std::fs::read_to_string(kernel.join("name")).ok()?;
        let phys = std::fs::read_to_string(kernel.join("phys")).ok()?;
        let valid = match face {
            OdinFace::Deck => matches!(name.trim(), "Generic Steam Controller" | "Steam Controller" | "Steam Deck"),
            OdinFace::Ds5 => matches!(name.trim(), "Wireless Controller" | "DualSense Wireless Controller"
                | "Sony Interactive Entertainment Wireless Controller" | "Sony Interactive Entertainment DualSense Wireless Controller"),
            OdinFace::Xb360 => name.trim() == "Microsoft X-Box 360 pad" && phys.trim().is_empty()
                && read_hex_u16(&kernel.join("id/version")) == 1,
        };
        (valid && !is_aurora_virtual_phys(&phys)).then_some(face)
    }

    // InputPlumber v0.83 exposes types, not devnodes. Pin the read-only lookup to one
    // daemon owner and one composite, with bounded calls off the controller sampling thread.
    pub(super) fn inputplumber_read(args: &[&str]) -> Option<String> {
        let output = std::process::Command::new("/usr/bin/busctl").args([
            "--system", "--no-pager", "--auto-start=no", "--allow-interactive-authorization=no", "--timeout=300ms",
        ]).args(args).output().ok()?;
        (output.status.success() && output.stdout.len() < 4096)
            .then(|| String::from_utf8(output.stdout).ok())?
    }

    fn confirmed_odin_pair(primary: &'static str, has_xb: bool) -> Option<()> {
        odin_pair_with(primary, has_xb, inputplumber_read)
    }
    fn odin_pair_with(primary: &str, has_xb: bool, query: impl Fn(&[&str]) -> Option<String>) -> Option<()> {
        const BUS: &str = "org.shadowblip.InputPlumber";
        const DEV: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
        const IFACE: &str = "org.shadowblip.Input.CompositeDevice";
        let scalar = |s: String| -> Option<String> {
            Some(s.trim().strip_prefix("s \"")?.strip_suffix('"')?.to_owned())
        };
        let owner = scalar(query(&["call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus", "GetNameOwner", "s", BUS])?)?;
        if !owner.starts_with(':') { return None; }
        let prop = |p: &str, iface: &str, key: &str| query(&["get-property", &owner, p, iface, key]);
        if scalar(prop(DEV, IFACE, "Name")?)? != "AYN Odin 3" { return None; }
        let paths = prop(DEV, IFACE, "TargetDevices")?;
        let mut fields = paths.split_ascii_whitespace();
        if !matches!(fields.next(), Some("ao" | "as")) || fields.next() != Some(if has_xb { "4" } else { "3" }) { return None; }
        let mut seen = HashSet::new();
        let mut types = Vec::new();
        for field in fields {
            let p = field.strip_prefix('"')?.strip_suffix('"')?;
            if !p.starts_with("/org/shadowblip/InputPlumber/") || !seen.insert(p) || seen.len() > 4 { return None; }
            types.push(scalar(prop(p, "org.shadowblip.Input.Target", "DeviceType")?)?);
        }
        types.sort_unstable();
        if !matches!(primary, "deck-uhid" | "ds5") { return None; }
        let mut expected = vec![primary, "keyboard", "mouse"];
        if has_xb { expected.push("xb360"); }
        expected.sort_unstable();
        types.iter().map(String::as_str).eq(expected).then_some(())
    }

    #[test]
    fn pair_proof_is_owner_pinned_never_merges_foreign_or_duplicate_targets() {
        let run = |name: &str, primary: &str, types: [&str; 4], duplicate: bool| odin_pair_with(primary, true, |a| {
            if a[0] == "call" { return Some(r#"s ":1.9""#.into()); }
            assert_eq!(a[1], ":1.9");
            match a[4] {
                "Name" => Some(format!("s \"{name}\"")),
                "TargetDevices" => Some(format!("ao 4 {}", (0..4).map(|i| format!("\"/org/shadowblip/InputPlumber/TargetDevice{}\"", if duplicate {0} else {i})).collect::<Vec<_>>().join(" "))),
                "DeviceType" => Some(format!("s \"{}\"", types[usize::from(*a[2].as_bytes().last().unwrap() - b'0')])),
                _ => None,
            }
        });
        let full = ["mouse", "xb360", "deck-uhid", "keyboard"];
        assert!(run("AYN Odin 3", "deck-uhid", full, false).is_some());
        assert!(run("AYN Odin 3", "deck-uhid", full, true).is_none());
        assert!(run("Other", "deck-uhid", full, false).is_none());
        assert!(run("AYN Odin 3", "deck-uhid", ["mouse", "deck-uhid", "ds5", "keyboard"], false).is_none());
        let ds5 = ["ds5", "keyboard", "xb360", "mouse"];
        assert!(run("AYN Odin 3", "ds5", ds5, false).is_some());
        assert!(run("AYN Odin 3", "deck-uhid", ds5, false).is_none());
        let route = OdinPair { primary: Some("/deck".into()), xb: Some("/xb".into()), verified: true, ..Default::default() };
        assert!(route.defer_input(Some(Path::new("/xb"))));
        assert!(!route.defer_input(Some(Path::new("/physical-xbox"))));
        assert!(!route.defer_input(None));
        assert!(!OdinPair::default().is_companion(None));
    }

    // event3/event6 are observations, not stable identifiers. Only use one named
    // platform endpoint, never a USB namesake, virtual device or recycled event.
    pub(super) fn named_platform_event(class: &Path, dev: &Path, wanted: &str) -> Option<(PathBuf, PathBuf)> {
        let mut found = None;
        for entry in std::fs::read_dir(class).ok()?.flatten() {
            let name = entry.file_name();
            let Some(n) = name.to_str().and_then(|s| s.strip_prefix("event")) else { continue; };
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) { continue; }
            let Ok(kernel) = std::fs::canonicalize(entry.path().join("device")) else { continue; };
            if !kernel.starts_with("/sys/devices/platform") || kernel.components().any(|c| c.as_os_str().to_str()
                .is_some_and(|s| s.starts_with("usb") || s.starts_with("bluetooth"))) { continue; }
            if std::fs::read_to_string(kernel.join("name")).ok().as_deref().map(str::trim) != Some(wanted) { continue; }
            if found.is_some() { return None; }
            found = Some((dev.join(&name), kernel));
        }
        found
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn odin_source_paths() -> [Option<String>; 2] {
        ["gpio-keys-paddles", "qcom-hv-haptics"].map(|name|
            named_platform_event(Path::new("/sys/class/input"), Path::new("/dev/input"), name)
                .map(|(p, _)| p.display().to_string()))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn motion_monotonic_ns() -> Option<u64> {
        OdinMotion::kernel_ns()
    }

    struct OdinMotionSample {
        accel: [f32; 3],
        rate_deg_s: [f32; 3],
        fresh: Vec<super::gyro::TimedRate>,
        report: Option<super::GyroReportStamp>,
        generation: u32,
    }

    struct OdinMotion {
        kernel: PathBuf,
        file: File,
        reports: super::gyro::EvdevReports,
        latest: Option<(super::gyro::EvdevFrame, Instant)>,
        clock: Option<super::gyro::MotionClock>,
        read_failed: bool,
        generation: u32,
    }
    impl OdinMotion {
        // Only the IMU of this specific virtual HID input parent is eligible. A
        // Bluetooth twin, the handheld's unrelated IIO sensors, and accelerometer-
        // only nodes must never calibrate the selected gamepad.
        fn sibling(primary: &Path) -> Option<(PathBuf, PathBuf)> {
            let mut found = None;
            for entry in std::fs::read_dir(primary.parent()?).ok()?.flatten().take(64) {
                let k = entry.path();
                if k == primary || !std::fs::read_to_string(k.join("properties")).ok().is_some_and(|v| has_cap_bit(&v, 6)) { continue; }
                let caps = std::fs::read_to_string(k.join("capabilities/abs")).ok()?;
                if !(3..=5).all(|n| has_cap_bit(&caps, n)) { continue; }
                for node in std::fs::read_dir(&k).ok()?.flatten().take(64) {
                    let path = Path::new("/dev/input").join(node.file_name());
                    if evdev_identity(&path).as_deref() != Some(k.as_path()) { continue; }
                    if found.is_some() { return None; }
                    found = Some((path, k.clone()));
                }
            }
            found
        }
        fn discard_report(&mut self) {
            self.reports.discard();
            self.latest = None;
        }

        fn kernel_ns() -> Option<u64> {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 { return None; }
            u64::try_from(ts.tv_sec).ok()?.checked_mul(1_000_000_000)?
                .checked_add(u64::try_from(ts.tv_nsec).ok()?)
        }

        fn seed_after_drain(&mut self) {
            let axes: [(i32, i32); 6] = std::array::from_fn(|i| {
                let mut abs = [0_i32; 6]; // input_absinfo: value, min, max, fuzz, flat, resolution
                let req = ((2u32 << 30) | (24u32 << 16) | ((b'E' as u32) << 8) | (0x40 + i as u32)) as libc::Ioctl;
                if unsafe { libc::ioctl(self.file.as_raw_fd(), req, abs.as_mut_ptr()) } < 0 {
                    (0, 0)
                } else {
                    (abs[0], abs[5])
                }
            });
            if Self::kernel_ns().is_some_and(|fence| self.reports.seed(axes, fence)) {
                // Loss/reopen cannot share the previous integration, bias-capture or grant identity.
                self.generation = next_sdl_connection();
                self.clock = Some(super::gyro::MotionClock::Evdev(u64::from(self.generation)));
            }
        }

        fn sample(&mut self) -> Option<OdinMotionSample> {
            if self.read_failed { return None; }
            let clock = self.clock?; // clocks that cannot be compared to CLOCK_MONOTONIC are not input
            if self.latest.is_some_and(|(_, t)| t.elapsed() >= super::GYRO_REPORT_MAX_AGE) {
                self.discard_report();
            }
            let mut fresh = Vec::new();
            let mut drained = false;
            let size = std::mem::size_of::<InputEvent>();
            let mut buf = [0u8; std::mem::size_of::<InputEvent>() * 32];
            for _ in 0..8 {
                use std::io::ErrorKind;
                let n = match self.file.read(&mut buf) {
                    Ok(n) if n != 0 && n % size == 0 => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => { drained = true; break; }
                    _ => {
                        self.discard_report();
                        self.read_failed = true;
                        return None;
                    }
                };
                let Some(now_ns) = Self::kernel_ns() else { self.discard_report(); return None; };
                let now = Instant::now();
                for b in buf[..n].chunks_exact(size) {
                    let e = unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<InputEvent>()) };
                    let stamp = u64::try_from(e.time.tv_sec).ok().zip(u64::try_from(e.time.tv_usec).ok())
                        .filter(|(_, us)| *us < 1_000_000)
                        .and_then(|(s, us)| s.checked_mul(1_000_000_000)?.checked_add(us * 1000));
                    match self.reports.event(e.kind, e.code, e.value, stamp, now_ns) {
                        Ok(Some(frame)) => {
                            let age = Duration::from_nanos(now_ns - frame.ns);
                            let Some(received) = now.checked_sub(age) else {
                                self.discard_report(); fresh.clear(); continue;
                            };
                            self.latest = Some((frame, received));
                            fresh.push(super::gyro::TimedRate { clock, ns: frame.ns, degrees_per_second: frame.rate });
                        }
                        Ok(None) => {}
                        Err(()) => { self.latest = None; fresh.clear(); }
                    }
                }
            }
            if !drained { self.discard_report(); return None; }
            if self.reports.needs_seed() { self.seed_after_drain(); return None; }
            let (frame, received_at) = self.latest?;
            if received_at.elapsed() >= super::GYRO_REPORT_MAX_AGE
                || fresh.first().is_some_and(|first| Self::kernel_ns().and_then(|now| now.checked_sub(first.ns))
                    .is_none_or(|age| Duration::from_nanos(age) >= super::GYRO_REPORT_MAX_AGE))
            {
                self.discard_report();
                return None;
            }
            let rate = super::gyro::TimedRate { clock, ns: frame.ns, degrees_per_second: frame.rate };
            Some(OdinMotionSample {
                accel: frame.accel, rate_deg_s: frame.rate, generation: self.generation, fresh,
                report: Some(super::GyroReportStamp::from_rate(rate, u64::from(self.generation), received_at)),
            })
        }
    }

    #[derive(Default)]
    struct OdinAux {
        checked: Option<Instant>,
        paddles: Option<(PathBuf, File)>,
        imu: Option<OdinMotion>,
        motor: Option<(PathBuf, PathBuf)>,
    }
    impl OdinAux {
        fn refresh(&mut self, primary: &Path) {
            if self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) { return; }
            self.checked = Some(Instant::now());
            let endpoint = |name| named_platform_event(Path::new("/sys/class/input"), Path::new("/dev/input"), name);
            let pads = endpoint("gpio-keys-paddles");
            if self.paddles.as_ref().map(|(key, _)|key) != pads.as_ref().map(|(_, key)|key) {
                self.paddles = pads.and_then(|(path, key)| {
                    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&path).ok()?;
                    (evdev_identity(&path).as_ref() == Some(&key)).then_some((key, file))
                });
            }
            let imu = OdinMotion::sibling(primary);
            if self.imu.as_ref().map(|m| &m.kernel) != imu.as_ref().map(|(_, key)| key)
                || self.imu.as_ref().is_some_and(|m| m.read_failed) {
                self.imu = imu.and_then(|(path, kernel)| {
                    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&path).ok()?;
                    if evdev_identity(&path).as_ref() != Some(&kernel) { return None; }
                    let clock_id = libc::CLOCK_MONOTONIC;
                    // EVIOCSCLOCKID changes only this already-owned read fd.
                    let request = libc::_IOW::<libc::c_int>(u32::from(b'E'), 0xa0);
                    let generation = next_sdl_connection();
                    let clock = (unsafe { libc::ioctl(file.as_raw_fd(), request, &clock_id) } >= 0)
                        .then(|| super::gyro::MotionClock::Evdev(u64::from(generation)));
                    Some(OdinMotion { kernel, file, reports: Default::default(), latest: None,
                        clock, read_failed: false, generation })
                });
            }
            self.motor = endpoint("qcom-hv-haptics").filter(|(_, kernel)| advertises_ff_rumble(Some(kernel)));
        }

        fn sample(&self) -> Option<[bool; 4]> {
            let (_, file) = self.paddles.as_ref()?;
            let mut keys = [0u8; 96];
            let req = ((2u32 << 30) | ((keys.len() as u32) << 16) | ((b'E' as u32) << 8) | 0x18) as libc::Ioctl;
            if unsafe { libc::ioctl(file.as_raw_fd(), req, keys.as_mut_ptr()) } < 0 { return None; }
            Some(odin_paddle_bits(&keys))
        }
    }

    /// An expected auxiliary source with no valid sample is not a release edge.
    /// Ordinary diagnostics retain the same native fallback; programs revoke.
    fn merge_odin_paddle_sample(native: [bool; 4], sample: Option<[bool; 4]>) -> ([bool; 4], bool) {
        match sample {
            Some(aux) => (std::array::from_fn(|i| native[i] || aux[i]), true),
            None => (native, false),
        }
    }

    #[test]
    fn w42_failed_odin_sample_is_not_an_observed_release() {
        let native=[true,false,false,false];
        assert_eq!(merge_odin_paddle_sample(native, None),(native,false));
        assert_eq!(merge_odin_paddle_sample(native, Some([false;4])),(native,true));
        assert_eq!(merge_odin_paddle_sample(native, Some([false,true,false,false])),
            ([true,true,false,false],true));
    }

    fn odin_paddle_bits(keys: &[u8]) -> [bool; 4] {
        let down = |n: usize| keys.get(n / 8).is_some_and(|v| v & (1 << (n % 8)) != 0);
        // Stock Odin M2/C (right) and M1/Z (left) are two buttons, not four.
        // Keep the standard SDL order R1/L1/R2/L2. Only actual GRIP2 bits add rear inputs.
        [down(0x132) || down(0x225), down(0x135) || down(0x224), down(0x227), down(0x226)]
    }

    #[test]
    fn odin_physical_paddles_never_invent_two_more_buttons() {
        let mut keys = [0_u8; 96];
        for (code, slot) in [(0x132_usize, 0), (0x135, 1), (0x227, 2), (0x226, 3)] {
            keys[code / 8] |= 1 << (code % 8);
            let mut expected = [false; 4]; expected[slot] = true;
            assert_eq!(odin_paddle_bits(&keys), expected);
            keys[code / 8] = 0;
            assert_eq!(odin_paddle_bits(&keys), [false; 4]);
        }
    }

    #[derive(Default)]
    struct OdinPair {
        primary: Option<PathBuf>,
        primary_type: &'static str,
        aux: OdinAux,
        xb: Option<PathBuf>,
        verified: bool,
        source_bound: bool,
        ambiguous_xb: bool,
        settled: bool,
        checked: Option<Instant>,
        pending: Option<std::sync::mpsc::Receiver<bool>>,
    }
    impl OdinPair {
        fn refresh<'a>(&mut self, entries: impl Iterator<Item = (Option<&'a Path>, u16, u16)>) {
            if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
                || std::env::var_os("AURORA_ODIN_SESSION").as_deref() != Some(std::ffi::OsStr::new("1")) { return; }
            let mut primary = Vec::new(); let mut xb = Vec::new();
            for (path, face) in entries.filter_map(|(p,v,d)| Some((p?, odin_face(p?, v, d)?))) {
                match face {
                    OdinFace::Deck => primary.push((path, "deck-uhid")),
                    OdinFace::Ds5 => primary.push((path, "ds5")),
                    OdinFace::Xb360 => xb.push(path),
                }
            }
            let one = |v: Vec<&Path>| (v.len() == 1).then(|| v[0].to_owned());
            let ambiguous_xb = xb.len() > 1;
            let (motion, primary_type) = if let [(p, kind)] = primary.as_slice() {
                (Some((*p).to_owned()), *kind)
            } else { (None, "") };
            let next = (motion, one(xb));
            if self.primary != next.0 || self.primary_type != primary_type || self.xb != next.1 || self.ambiguous_xb != ambiguous_xb {
                *self = Self { primary: next.0, primary_type, xb: next.1, ambiguous_xb, ..Default::default() };
            }
            if self.primary.is_none() || ambiguous_xb { return; }
            if let Some(rx) = &self.pending {
                match rx.try_recv() {
                    Ok(ok) => { self.source_bound = ok; self.verified = ok && self.xb.is_some(); self.settled = true; self.pending = None; }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => { self.source_bound = false; self.verified = false; self.settled = true; self.pending = None; }
                    Err(std::sync::mpsc::TryRecvError::Empty) => return,
                }
            }
            if self.source_bound && let Some(primary) = &self.primary { self.aux.refresh(primary); }
            if self.checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                self.checked = Some(Instant::now());
                let (tx, rx) = std::sync::mpsc::channel();
                let has_xb = self.xb.is_some();
                if std::thread::Builder::new().name("odin-pad-inventory".into()).spawn(move || {
                    let _ = tx.send(confirmed_odin_pair(primary_type, has_xb).is_some());
                }).is_ok() { self.pending = Some(rx); }
            }
        }
        fn bound_primary(&self, p: Option<&Path>) -> bool { self.source_bound && self.is_primary(p) }
        fn paddles(&self, p: Option<&Path>, native: [bool; 4]) -> [bool; 4] {
            self.paddles_with_quality(p, native).0
        }
        fn paddles_with_quality(&self, p: Option<&Path>, native: [bool; 4])
            -> ([bool; 4], bool, Option<&Path>) {
            let source = if self.bound_primary(p) {
                self.aux.paddles.as_ref().map(|(key, _)| key.as_path())
            } else { None };
            let Some(key) = source else { return (native, true, None); };
            let (bits, valid) = merge_odin_paddle_sample(native, self.aux.sample());
            (bits, valid, Some(key))
        }
        fn is_primary(&self, p: Option<&Path>) -> bool { p.is_some() && self.primary.as_deref() == p }
        fn is_companion(&self, p: Option<&Path>) -> bool {
            self.verified && p.is_some() && self.xb.as_deref() == p
        }
        fn defer_input(&self, p: Option<&Path>) -> bool {
            self.is_companion(p) || (!self.settled && self.pending.is_some()
                && self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                && p.is_some() && self.xb.as_deref() == p)
        }
        fn bound_id<'a>(&self, p: Option<&Path>, id: &'a str) -> std::borrow::Cow<'a,str> {
            if self.source_bound && self.is_primary(p) { format!("{id}#ip=odin-0").into() } else { id.into() }
        }
        fn note(&self) -> Option<String> {
            // Technical inventory, not an assertion that either motor physically actuated.
            self.primary.as_ref()?;
            if self.verified && self.primary_type == "ds5" {
                return Some(i18n::t!("InputPlumber: ds5 input; xb360 companion verified. Rumble requires advertised support.").to_string());
            }
            Some(if self.verified { i18n::t!("InputPlumber: deck-uhid input; xb360 companion verified. Rumble requires advertised support.") }
                 else if self.xb.is_some() || self.ambiguous_xb { i18n::t!("InputPlumber: xb360 companion not verified; no shared rumble route.") }
                 else { i18n::t!("InputPlumber: no xb360 companion detected. Rumble depends on the selected device's advertised support.") }.to_owned())
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn probe_deck_hidraw(device: &Path) -> Option<DeckHidraw> {
        use std::os::unix::{ffi::OsStrExt, fs::{FileTypeExt, MetadataExt}};
        let name = device.file_name()?.to_str()?;
        if device.parent()? != Path::new("/dev") || !numbered(name, "hidraw") { return None; }

        // Refuse lookalikes and ambiguity even if the other Deck node is
        // unreadable to us. The class link must lead to this exact virtual HID.
        let root = Path::new("/sys/devices/virtual/misc/uhid");
        let mut unique = None;
        for entry in std::fs::read_dir(root).ok()? {
            let entry = entry.ok()?;
            if entry.file_name().to_str().is_some_and(deck_uhid_parent_name)
                && unique.replace(entry.path()).is_some() { return None; }
        }
        let parent = unique?;
        let class = Path::new("/sys/class/hidraw").join(name);
        if std::fs::canonicalize(class.join("device")).ok()? != parent
            || std::fs::canonicalize(&class).ok()? != parent.join("hidraw").join(name) {
            return None;
        }
        // One raw interface may back this candidate, not an arbitrary choice
        // among multiple raw interfaces associated with the same HID parent.
        let mut raw_nodes = std::fs::read_dir(parent.join("hidraw")).ok()?;
        if raw_nodes.next()?.ok()?.file_name().as_os_str() != std::ffi::OsStr::new(name)
            || raw_nodes.next().is_some() { return None; }
        // Recheck that no primary gamepad evdev has materialized (including
        // multiple contenders). Motion-only sibling nodes are not primaries.
        match std::fs::read_dir(parent.join("input")) {
            Ok(inputs) => for input in inputs {
                let input = input.ok()?;
                if !input.file_name().to_str().is_some_and(|s| numbered(s, "input")) { continue; }
                let input = input.path();
                for node in std::fs::read_dir(&input).ok()? {
                    if node.ok()?.file_name().to_str().is_some_and(|s| numbered(s, "event")) {
                        let keys = std::fs::read_to_string(input.join("capabilities/key")).ok()?;
                        let props = std::fs::read_to_string(input.join("properties")).ok()?;
                        if is_gamepad_caps(&keys, &props) { return None; }
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return None,
        }
        let before = std::fs::symlink_metadata(device).ok()?;
        let parent_meta = std::fs::metadata(&parent).ok()?;
        let dev_number = std::fs::read_to_string(class.join("dev")).ok()?;
        let (major, minor) = dev_number.trim().split_once(':')?;
        let rdev = before.rdev();
        if !before.file_type().is_char_device()
            || major.parse::<u32>().ok()? != libc::major(rdev)
            || minor.parse::<u32>().ok()? != libc::minor(rdev) {
            return None;
        }
        // Check access metadata only. No additional raw-device open, read, or ioctl.
        let c_path = std::ffi::CString::new(device.as_os_str().as_bytes()).ok()?;
        if unsafe { libc::faccessat(libc::AT_FDCWD, c_path.as_ptr(), libc::R_OK,
            libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW) } != 0 { return None; }
        let after = std::fs::symlink_metadata(device).ok()?;
        let after_parent = std::fs::metadata(&parent).ok()?;
        let node_key = (before.dev(), before.ino(), rdev);
        let parent_key = (parent_meta.dev(), parent_meta.ino());
        if !after.file_type().is_char_device() || node_key != (after.dev(), after.ino(), after.rdev())
            || parent_key != (after_parent.dev(), after_parent.ino())
            || std::fs::canonicalize(class.join("device")).ok()? != parent { return None; }
        Some(DeckHidraw { device: device.to_owned(), parent, node_key, parent_key })
    }

    #[cfg(not(target_os = "linux"))]
    fn probe_deck_hidraw(_: &Path) -> Option<DeckHidraw> { None }

    const DECK_OWNER_REPROBE: Duration = Duration::from_millis(900);

    #[derive(Default)]
    struct DeckUhidLease {
        proof: DeckProof,
        checked: Option<Instant>,
        pending: Option<std::sync::mpsc::Receiver<Option<(DeckTarget, Instant)>>>,
    }
    impl DeckUhidLease {
        fn select(&mut self, candidate: Option<DeckBinding>) {
            let had_candidate = self.proof.candidate().is_some();
            if self.proof.select(candidate) {
                if had_candidate { super::publish_native_gyro_endpoints(Vec::new()); }
                tracing::debug!(candidate_ready = self.proof.candidate().is_some(),
                    "controllers: Deck raw binding changed; retired prior owner proof");
                self.checked = None;
                self.pending = None;
            }
        }

        fn poll(&mut self, now: Instant) {
            use std::sync::mpsc::{self, TryRecvError};
            if let Some(rx) = &self.pending {
                let reply = match rx.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Disconnected) => None,
                    Err(TryRecvError::Empty) => return,
                };
                self.pending = None;
                let sampled_at = Instant::now();
                let identity = self.proof.candidate().map(|b| (b.instance, b.connection));
                let old = identity.and_then(|(instance, connection)|
                    self.proof.generation(instance, connection, sampled_at));
                tracing::debug!(owner_proven = reply.is_some(), "controllers: Deck owner probe receipt");
                self.proof.observe(reply, sampled_at, next_sdl_connection);
                let new = identity.and_then(|(instance, connection)|
                    self.proof.generation(instance, connection, sampled_at));
                if old != new { super::publish_native_gyro_endpoints(Vec::new()); }
            }
            let Some(binding) = self.proof.candidate() else { return; };
            if self.checked.is_some_and(|t| now.saturating_duration_since(t) < DECK_OWNER_REPROBE) { return; }
            self.checked = Some(now);
            let raw = binding.raw.clone();
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new().name("odin-deck-uhid-proof".into()).spawn(move || {
                let prove = || {
                    if probe_deck_hidraw(&raw.device).as_ref() != Some(&raw) { return None; }
                    let target = deck_target_with(inputplumber_read)?;
                    (probe_deck_hidraw(&raw.device).as_ref() == Some(&raw)).then(|| (target, Instant::now()))
                };
                let _ = tx.send(prove());
            }).is_ok() {
                self.pending = Some(rx);
            } else {
                self.proof.observe(None, now, next_sdl_connection);
            }
        }
    }

    struct SdlPad {
        r5: super::action_layers::RearRuntime,
        r5_scope: Option<crate::input_config::VirtualActionScope>,
        rear_legacy_gate: super::action_layers::RearLegacyGate,
        r5_aux_source: Option<PathBuf>,
        extended_gate: super::action_layers::ExtendedButtonsGate,
        id: u32,
        // SDL may recycle its ID after the subsystem is reinitialized.
        launcher_id: u32,
        last_action_vpad_buttons: Option<u16>,
        native_source_gate: super::NativeSourceGate,
        native_receipt_owner: super::NativeReceiptOwner,
        native_axis_gate: super::NativeAxisGate,
        odin_right_manual: Option<Instant>,
        odin_right_released: bool,
        native_dpad_gate: super::NativeDpadGate,
        native_touch_gate: super::NativeTouchGate,
        gp: Gp,
        name: String,
        cal_key: String,
        conn_id: String,
        family: ControllerFamily,
        vendor: u16,
        product: u16,
        mapping: Option<String>,
        mapping_evidence: super::SdlMappingEvidence,
        has_gyro: bool,
        has_rumble: bool,
        motor_owner: super::haptics::MotorOwner,
        kernel_input: Option<PathBuf>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        transport_origin: super::transport_origin::Binding,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        sdl_source_fenced: bool,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        local_buttons: super::sdl_mapping::LocalButtonReader,
        deck_proof_required: bool,
        deck_open: Option<DeckHidraw>,
        deck_generation: Option<u32>,
        deck_gyro: deck_uhid_identity::DeckGyroEnable,
        deck_button_gate: super::action_layers::ExtendedButtonsGate,
        vpad: Option<crate::vpad::VirtualXboxPad>,
        vpad_link: crate::vpad::LinkRecovery,
        wake_fence: super::WakeHeld,
        wake_transport: super::WakePadTransport,
        aim: super::gyro::AimStream,
        gyro_endpoint: super::inspection::GyroEndpoint,
        idle: super::idle::Activity,
        sdl_rates: super::gyro::FreshSdlRates,
        reverse_button: super::ReverseGyroButton,
        gyro_output_aim: super::gyro::AimStream,
        gyro_route_clock: Option<super::gyro::MotionClock>,
        gyro_scope: Option<(u64, u64, super::gyro::MotionClock)>,
        gyro_mode_ticket:Option<((u64,u64,u64,u64),super::NativeEndpoint,serde_json::Value)>,
        gyro_companion_route: bool,
    }

    impl SdlPad {
        fn scoped_id(&self, pair: &OdinPair) -> std::borrow::Cow<'_, str> {
            if let Some(generation) = self.deck_generation {
                let suffix = format!("#ip=odin-uhid-{generation}");
                if let Some((id, hw)) = self.conn_id.split_once("#hw=") {
                    return format!("{id}{suffix}#hw={hw}").into();
                }
                return format!("{}{suffix}", self.conn_id).into();
            }
            pair.bound_id(self.kernel_input.as_deref(), &self.conn_id)
        }
    }

    fn live_deck_binding(pads: &[SdlPad], sdl: &Sdl) -> Option<DeckBinding> {
        let path_of = sdl.get_path?;
        let views: Vec<_> = pads.iter().filter(|pad| unsafe { (sdl.connected)(pad.gp) })
            .map(|pad| (pad, sdl_dyn::cstr_lossy(unsafe { path_of(pad.gp) }))).collect();
        // A main evdev route wins even if its inventory proof is pending.
        // Multiple main candidates are ambiguous, not permission to fall back to UHID.
        if views.iter().any(|(pad, _)| pad.kernel_input.as_deref()
            .and_then(|kernel| odin_face(kernel, pad.vendor, pad.product))
            .is_some_and(|face| matches!(face, OdinFace::Deck | OdinFace::Ds5))) {
            return None;
        }
        let candidates = views.iter().filter_map(|(pad, path)| {
            if !pad.deck_proof_required { return None; }
            let raw = pad.deck_open.as_ref()?;
            // A main evdev node may have appeared under this exact HID after open.
            if sdl_kernel_input(raw.device.as_path()).is_some() { return None; }
            (Path::new(path) == raw.device.as_path())
                .then(|| DeckBinding { instance: pad.id, connection: pad.launcher_id, raw: raw.clone() })
        });
        keep_deck_binding(candidates, |device| {
            views.iter().filter(|(_, path)| Path::new(path) == device).count()
        }, probe_deck_hidraw)
    }

    fn build_sdl_linux_summary(pads: &[SdlPad], families: &FamilyToggles, pair: &OdinPair) -> ConnectedPadSummary {
        let mut summary = ConnectedPadSummary { sdl_active: true, ..Default::default() };
        for o in pads {
            if pair.defer_input(o.kernel_input.as_deref()) { continue; }
            summary.total += 1;
            if let Some(m) = &o.mapping {
                summary.record_sdl_linux_mapping(m, o.family, &o.mapping_evidence);
            }
            if families.is_enabled(o.family) {
                if o.family == ControllerFamily::Xbox || (pair.verified && pair.is_primary(o.kernel_input.as_deref())) {
                    summary.xbox_enabled += 1;
                } else {
                    summary.non_xbox_enabled += 1;
                    if o.vendor != 0 || o.product != 0 {
                        let vp = (o.vendor, o.product);
                        if !summary.non_xbox_vid_pids.contains(&vp) {
                            summary.non_xbox_vid_pids.push(vp);
                        }
                    }
                }
            }
        }
        summary
    }

    fn read_loop() {
        if let Some(sdl) = sdl_dyn::sdl() {
            unsafe {
                for (k, v) in [
                    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
                    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
                    (c"SDL_JOYSTICK_HIDAPI_STEAMDECK", c"1"),
                ] {
                    (sdl.set_hint)(k.as_ptr(), v.as_ptr());
                }
            }
            let init_flags = sdl_dyn::INIT_GAMEPAD | sdl_dyn::INIT_HAPTIC;
            if unsafe { (sdl.init)(init_flags) || (sdl.init)(sdl_dyn::INIT_GAMEPAD) } {
                run_sdl_linux(sdl);
                return;
            }
            tracing::warn!("controllers: SDL3 gamepad init failed ({}); falling back to Linux evdev/js", sdl_dyn::cstr_lossy(unsafe { (sdl.get_error)() }));
        }
        run_native_linux();
    }

    // Hardware serial/topology is for reorder and virtual-handle ownership only. The
    // kernel input directory and full connection ID continue to gate rumble and input.
    fn sysfs_hardware(kernel: Option<&Path>) -> Option<String> {
        let kernel = kernel?;
        ["uniq", "phys"].into_iter().find_map(|key| {
            let value = std::fs::read_to_string(kernel.join(key)).ok()?;
            let value = value.trim();
            (!value.is_empty() && value.len() <= 192).then(|| format!("{key}:{value}"))
        })
    }

    // SDL instance IDs and Linux event numbers are both reusable. Keep the
    // kernel input directory seen when this particular connection opened.
    fn evdev_identity(path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?.to_str()?;
        let number = name.strip_prefix("event")?;
        if path.parent()? != Path::new("/dev/input") || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        std::fs::canonicalize(Path::new("/sys/class/input").join(name).join("device")).ok()
    }

    fn sdl_kernel_input(path: &Path) -> Option<PathBuf> {
        if let Some(input) = evdev_identity(path) { return Some(input); }
        // SDL HIDAPI may open hidraw rather than eventN. Resolve only one gamepad
        // below that exact HID parent, never a sibling identified merely by VID/PID.
        let name = path.file_name()?.to_str()?;
        let n = name.strip_prefix("hidraw")?;
        if path.parent()? != Path::new("/dev") || n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let hid = std::fs::canonicalize(Path::new("/sys/class/hidraw").join(name).join("device")).ok()?;
        let pads = discover_sysfs_pads(Path::new("/sys/class/input"), Path::new("/dev/input"));
        let mut matches = pads.into_iter().filter_map(|p| p.kernel_path).filter(|p| p.starts_with(&hid));
        let input = matches.next()?;
        matches.next().is_none().then_some(input)
    }

    fn exact_target<'a>(pads: &'a [SysfsPad], kernel: &Path, vendor: u16, product: u16) -> Option<&'a Path> {
        let mut matching = pads.iter().filter(|p| p.kernel_path.as_deref() == Some(kernel));
        let p = matching.next()?;
        if matching.next().is_some() || (vendor != 0 && p.vendor_id != vendor) || (product != 0 && p.product_id != product) {
            return None;
        }
        p.event_node.as_deref()
    }

    #[test]
    fn rumble_requires_the_original_input_device_even_for_identical_models() {
        let make = |id: &str, event: &str| SysfsPad {
            id: id.into(), name: "Twin".into(), family: ControllerFamily::Generic,
            vendor_id: 1, product_id: 2, connection: ConnectionKind::Wired,
            kernel_path: Some(id.into()), launcher_id: 0, event_node: Some(event.into()), js_node: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            transport_origin: Default::default(),
        };
        let key = Path::new("input-b");
        let mut pads = vec![make("input-a", "event0"), make("input-b", "event1")];
        assert_eq!(exact_target(&pads, key, 1, 2), Some(Path::new("event1")));
        pads.reverse();
        assert_eq!(exact_target(&pads, key, 0, 0), Some(Path::new("event1")));
        assert!(exact_target(&pads, key, 3, 2).is_none());
        pads.push(make("input-b", "event2"));
        assert!(exact_target(&pads, key, 1, 2).is_none());
        pads.pop();
        pads[0] = make("input-c", "event1");
        assert!(exact_target(&pads, key, 1, 2).is_none());
    }

    fn advertises_ff_rumble(kernel: Option<&Path>) -> bool {
        kernel.and_then(|p| std::fs::read_to_string(p.join("capabilities/ff")).ok())
            .is_some_and(|bits| has_cap_bit(&bits, 0x50))
    }

    struct GameAdmission {
        source: super::haptics::MotorSource,
        key: String,
        epoch: (u64,u64,u64),
        raw: (u16,u16),
        signal: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl GameAdmission {
        fn current(&self,motors:(u16,u16)) -> bool {
            if !self.signal.load(Ordering::Acquire) { return false; }
            let (epoch,config,enabled) = super::haptics::game_policy(&self.key);
            self.epoch == epoch && super::scale_rumble_motors(config,enabled,self.raw.0,self.raw.1) == motors
        }
    }

    /// Trigger a short rumble pulse directly via Linux evdev `EVIOCSFF` + `EV_FF`
    /// as a fallback when SDL3 rumble returns false (common on Bluetooth Xbox pads).
    fn evdev_rumble_fallback(
        identity: Option<&Path>, vendor: u16, product: u16,
        strong_magnitude: u16, weak_magnitude: u16, stamp: Option<super::PulseStamp>,
        vpad_feedback: Option<std::sync::Weak<()>>, owner: Option<super::haptics::MotorOwner>, game: Option<GameAdmission>,
    ) {
        let Some(kernel) = identity.filter(|p| advertises_ff_rumble(Some(p))) else { super::record_pulse(stamp, false); return; };
        let pads = discover_sysfs_pads(Path::new("/sys/class/input"), Path::new("/dev/input"));
        let Some(path) = exact_target(&pads, kernel, vendor, product) else { super::record_pulse(stamp, false); return; };
        bounded_evdev_pulse(path.to_owned(), kernel.to_owned(), strong_magnitude, weak_magnitude, stamp, vpad_feedback, owner, game);
    }

    fn bounded_evdev_pulse(ev_path: PathBuf, kernel: PathBuf, strong_magnitude: u16, weak_magnitude: u16,
        stamp: Option<super::PulseStamp>, vpad_feedback: Option<std::sync::Weak<()>>, owner: Option<super::haptics::MotorOwner>, game: Option<GameAdmission>) {
        if strong_magnitude == 0 && weak_magnitude == 0 { super::record_pulse(stamp, false); return; }
        let Some(source) = game.as_ref().map(|g|g.source).or_else(|| super::pulse_source(stamp, (strong_magnitude, weak_magnitude)))
        else { super::record_pulse(stamp, false); return; };
        let owner = owner.unwrap_or_default();
        let (generation, pending_serial) = owner.lock().unwrap_or_else(|e| e.into_inner()).cursor();
        // The queued pathname alone does not identify an opened event node.
        // Check the observed node's exact file identity against the original
        // FD after open; cleanup never resolves that path again.
        let Ok(metadata) = std::fs::metadata(&ev_path) else { super::record_pulse(stamp, false); return; };
        let witness = (metadata.dev(), metadata.ino(), metadata.rdev());
        static RUMBLE_BUSY: std::sync::LazyLock<Mutex<HashSet<PathBuf>>> =
            std::sync::LazyLock::new(Default::default);
        if !super::pulse_active(stamp) || vpad_feedback.as_ref().is_some_and(|lease|lease.strong_count()==0) { return; }
        let lease = kernel.clone();
        if !RUMBLE_BUSY.lock().unwrap_or_else(|e| e.into_inner()).insert(lease.clone()) {
            super::record_pulse(stamp, false);
            return;
        }
        if std::thread::Builder::new().name("pad-ff".into()).spawn(move || {
            struct ClearGuard(PathBuf, Option<super::PulseStamp>);
            impl Drop for ClearGuard {
                fn drop(&mut self) {
                    RUMBLE_BUSY.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
                    // Won't clobber an accepted result.
                    super::record_pulse(self.1, false);
                }
            }
            let _guard = ClearGuard(kernel.clone(), stamp);
            let current = || game.as_ref().map_or_else(|| super::pulse_source(stamp,(strong_magnitude,weak_magnitude)) == Some(source),
                |g| g.current((strong_magnitude,weak_magnitude)))
                && vpad_feedback.as_ref().is_none_or(|lease|lease.strong_count()!=0);
            if !current() || !owner.lock().unwrap_or_else(|e| e.into_inner()).route_is_current(generation) { return; }
            use std::io::Write;
            let Ok(mut f) = File::options().read(true).write(true).open(&ev_path) else {
                tracing::debug!("controllers: evdev rumble cannot open {} rw", ev_path.display());
                return;
            };
            // Recheck after opening. If the event number changed hands,
            // never send an effect to the replacement device.
            if evdev_identity(&ev_path).as_deref() != Some(kernel.as_path()) || !current()
                || !f.metadata().is_ok_and(|m| (m.dev(), m.ino(), m.rdev()) == witness)
                || !owner.lock().unwrap_or_else(|e| e.into_inner()).route_is_current(generation) {
                return;
            }
            // Use libc's target ABI: the rumble union is aligned after replay, not
            // immediately after replay_delay. A handwritten packed prefix misroutes motors.
            let mut eff: libc::ff_effect = unsafe { std::mem::zeroed() };
            eff.type_ = 0x50; // FF_RUMBLE
            eff.id = -1;
            eff.replay.length = super::haptics::RumbleConfig::TEST_PULSE_MS as u16;
            unsafe { eff.u.as_mut_ptr().cast::<libc::ff_rumble_effect>().write(libc::ff_rumble_effect {
                strong_magnitude, weak_magnitude,
            }) };
            let eviocsff = libc::_IOW::<libc::ff_effect>(u32::from(b'E'), 0x80);
            // EVIOCRMFF = _IOW('E', 0x81, int)
            let eviocrmff = ((1u32 << 30) | (4u32 << 16) | ((b'E' as u32) << 8) | 0x81) as libc::Ioctl;
            if unsafe { libc::ioctl(f.as_raw_fd(), eviocsff, &raw mut eff) } < 0 {
                return;
            }
            let play = InputEvent {
                time: libc::timeval { tv_sec: 0, tv_usec: 0 },
                kind: 0x15, // EV_FF
                code: eff.id as u16,
                value: 1,
            };
            let bytes = unsafe {
                std::slice::from_raw_parts((&play as *const InputEvent).cast::<u8>(), std::mem::size_of::<InputEvent>())
            };
            let accepted = {
                let mut motor = owner.lock().unwrap_or_else(|e| e.into_inner());
                let result = motor.write_pending_evdev(
                    (generation, pending_serial), source, (strong_magnitude, weak_magnitude),
                    super::haptics::RumbleConfig::TEST_PULSE_MS, Instant::now(),
                    || (current() && f.write_all(bytes).is_ok()).then(Instant::now),
                );
                // Publish the accepted receipt before releasing the motor
                // ledger; the reader cannot mistake a just-accepted effect
                // for a still-pending request and retire it.
                if result.accepted() && let Some(g) = &game { motor.bind_game(source,g.signal.clone()); }
                super::record_pulse(stamp, result.accepted());
                result
            };
            if let super::haptics::MotorWrite::Accepted(Some(serial)) = accepted {
                let until = Instant::now() + Duration::from_millis(u64::from(super::haptics::RumbleConfig::TEST_PULSE_MS) + 50);
                // Pending admission is no longer live after DriverAccepted.
                // Poll the exact accepted ticket and retained owner instead.
                let mut applied = (strong_magnitude,weak_magnitude);
                while Instant::now() < until && vpad_feedback.as_ref().is_none_or(|lease| lease.strong_count() != 0)
                    && match source {
                        super::haptics::MotorSource::Diagnostic(stamp) => super::pulse_accepted_current(stamp),
                        _ => true,
                    } {
                    {
                        let owner = owner.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(motors) = owner.evdev_motors(serial,Instant::now()) else { break; };
                        if motors != applied {
                            // EVIOCSFF updates the same id on the same open file. No
                            // second EV_FF play, new lookup or extension of the deadline.
                            unsafe { eff.u.as_mut_ptr().cast::<libc::ff_rumble_effect>().write(libc::ff_rumble_effect {
                                strong_magnitude:motors.0, weak_magnitude:motors.1,
                            }) };
                            if unsafe { libc::ioctl(f.as_raw_fd(), eviocsff, &raw mut eff) } < 0 { break; }
                            applied = motors;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())));
                }
                // Remove only the effect this original FD uploaded. Never
                // send an unscoped zero, reopen the path, or affect a new owner.
                let _ = unsafe { libc::ioctl(f.as_raw_fd(), eviocrmff, eff.id as libc::c_int) };
                owner.lock().unwrap_or_else(|e| e.into_inner()).finish_evdev(serial);
            } else {
                // An uploaded but not accepted effect is still this FD's.
                let _ = unsafe { libc::ioctl(f.as_raw_fd(), eviocrmff, eff.id as libc::c_int) };
            }
        }).is_err() {
            RUMBLE_BUSY.lock().unwrap_or_else(|e| e.into_inner()).remove(&lease);
            super::record_pulse(stamp, false);
        }
    }

    /// Grace window keeping `/dev/uinput` `VirtualXboxPad` alive across transient
    /// suspend/resume or InputPlumber target reconnects so running games never lose their handle.
    const VPAD_DISCONNECT_GRACE: Duration = Duration::from_millis(1500);

    struct ParkedVpad {
        // Never lend a disconnected player's handle to another same-model controller.
        hardware: String,
        vendor: u16,
        product: u16,
        vpad: crate::vpad::VirtualXboxPad,
        parked_at: Instant,
    }

    #[cfg(any(test, target_os = "linux"))]
    fn is_input_or_hidraw_uevent(payload: &[u8]) -> bool {
        payload.split(|&b| b == 0).any(|field| {
            field == b"SUBSYSTEM=input"
                || field == b"SUBSYSTEM=hidraw"
                || field.windows(7).any(|w| w == b"/input/")
                || field.windows(8).any(|w| w == b"/hidraw/")
        })
    }

    /// Lightweight `NETLINK_KOBJECT_UEVENT` listener waking the controller thread
    /// in `< 5 ms` when `/dev/input` or `/dev/hidraw` devices are added/removed/rebound.
    struct UeventMonitor {
        #[cfg(target_os = "linux")]
        fd: std::os::fd::OwnedFd,
    }

    impl UeventMonitor {
        #[cfg(target_os = "linux")]
        fn open() -> Option<Self> {
            use std::os::fd::FromRawFd;
            let fd = unsafe {
                libc::socket(
                    libc::AF_NETLINK,
                    libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    libc::NETLINK_KOBJECT_UEVENT,
                )
            };
            if fd < 0 {
                return None;
            }
            let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            addr.nl_groups = 1; // KOBJ_UEVENT
            let rc = unsafe {
                libc::bind(
                    fd,
                    (&raw const addr).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if rc < 0 {
                unsafe { libc::close(fd) };
                return None;
            }
            Some(Self {
                fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
            })
        }

        #[cfg(not(target_os = "linux"))]
        fn open() -> Option<Self> {
            None
        }

        #[cfg(target_os = "linux")]
        fn raw_fd(&self) -> libc::c_int {
            self.fd.as_raw_fd()
        }

        #[cfg(target_os = "linux")]
        fn drain_hotplug(&self) -> bool {
            let mut relevant = false;
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe {
                    libc::recv(
                        self.fd.as_raw_fd(),
                        buf.as_mut_ptr().cast(),
                        buf.len(),
                        libc::MSG_DONTWAIT,
                    )
                };
                if n <= 0 {
                    break;
                }
                if is_input_or_hidraw_uevent(&buf[..n as usize]) {
                    relevant = true;
                }
            }
            relevant
        }

        #[cfg(target_os = "linux")]
        fn wait_or_sleep(&self, timeout_ms: u64) -> bool {
            let mut pfd = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe {
                libc::poll(&raw mut pfd, 1, timeout_ms.min(i32::MAX as u64) as libc::c_int)
            };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                return self.drain_hotplug();
            }
            false
        }

        #[cfg(not(target_os = "linux"))]
        fn wait_or_sleep(&self, timeout_ms: u64) -> bool {
            std::thread::sleep(Duration::from_millis(timeout_ms));
            false
        }
    }

    fn sanitize_linux_sdl_mapping(
        raw: Option<String>,
        evdev_kernel: Option<&Path>,
        vendor: u16,
        product: u16,
        name: &str,
    ) -> (Option<String>, bool, super::SdlMappingEvidence) {
        let Some(raw) = raw else {
            return (None, false, super::SdlMappingEvidence::default());
        };
        let layout = evdev_kernel.and_then(|dir| {
            let key_caps = std::fs::read_to_string(dir.join("capabilities/key")).ok()?;
            let abs_caps = std::fs::read_to_string(dir.join("capabilities/abs")).ok()?;
            super::sdl_mapping::EvdevGamepadLayout::from_sysfs_caps(
                &key_caps, &abs_caps, vendor, product, name,
            )
        });
        super::sdl_mapping::sanitize_observed_sdl_mapping(Some(raw), layout)
    }

    #[test]
    fn linux_sysfs_evdev_sanitize_repairs_broken_xb360_mapping() {
        let dir = std::env::temp_dir().join(format!(
            "aurora-evdev-cap-test-{}",
            std::process::id()
        ));
        let caps = dir.join("capabilities");
        std::fs::create_dir_all(&caps).unwrap();
        std::fs::write(caps.join("key"), "7cdb000000000000 0 0 0 0\n").unwrap();
        std::fs::write(caps.join("abs"), "3003f\n").unwrap();
        let broken = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,x:b2,y:b3,platform:Linux,".to_owned();
        let (fixed, repaired, evidence) = sanitize_linux_sdl_mapping(
            Some(broken),
            Some(&dir),
            0x045e,
            0x028e,
            "Microsoft X-Box 360 pad",
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(repaired);
        let fixed = fixed.expect("repaired mapping");
        assert!(evidence.validate_launch_line(&fixed).is_ok());
        assert!(matches!(evidence.launch_line(&fixed), Some(std::borrow::Cow::Borrowed(_))));
        assert!(fixed.contains("leftx:a0") && fixed.contains("lefty:a1"));
        assert!(fixed.contains("rightx:a3") && fixed.contains("righty:a4"));
        assert!(fixed.contains("lefttrigger:a2") && fixed.contains("righttrigger:a5"));
        assert!(fixed.contains("dpup:h0.1") && fixed.contains("dpdown:h0.4"));
        assert!(fixed.contains("dpleft:h0.8") && fixed.contains("dpright:h0.2"));
        assert!(fixed.contains("leftstick:b9") && fixed.contains("rightstick:b10"));
        assert!(!fixed.contains("dpup:b9") && !fixed.contains("dpright:b12"));
    }

    fn release_linux_motors(pads: &[SdlPad], pair: &OdinPair, sdl: &Sdl, game: bool) {
        for target in pads {
            let keep = |stamp| {
                let Some(endpoint) = super::pulse_accepted_endpoint(stamp) else { return false; };
                let Some(origin) = pads.iter().find(|p| unsafe { (sdl.connected)(p.gp) }
                    && !pair.defer_input(p.kernel_input.as_deref()) && p.scoped_id(pair).as_ref() == endpoint.as_str())
                    else { return false; };
                let actual = if pair.is_primary(origin.kernel_input.as_deref()) {
                    pads.iter().find(|p| pair.is_companion(p.kernel_input.as_deref()) && p.has_rumble)
                } else { None }.unwrap_or(origin);
                actual.launcher_id == target.launcher_id && unsafe { (sdl.connected)(target.gp) }
            };
            let mut motor = target.motor_owner.lock().unwrap_or_else(|e| e.into_inner());
            motor.release_sdl(Instant::now(), &keep,
                || unsafe { (sdl.connected)(target.gp) } && unsafe { (sdl.rumble)(target.gp, 0, 0, 0) });
            motor.revoke_evdev(&keep);
            if game {
                motor.reconcile_game(Instant::now(), |origin,ticket| {
                    let source = pads.iter().find(|p| p.launcher_id == origin && p.vpad.is_some()
                        && !pair.defer_input(p.kernel_input.as_deref()) && unsafe { (sdl.connected)(p.gp) })?;
                    let actual = if pair.is_primary(source.kernel_input.as_deref()) {
                        pads.iter().find(|p| pair.is_companion(p.kernel_input.as_deref()) && p.has_rumble)
                    } else { None }.unwrap_or(source);
                    if actual.launcher_id != target.launcher_id || !unsafe { (sdl.connected)(target.gp) } { return None; }
                    let (epoch,raw) = source.vpad_link.game_evidence(ticket)?;
                    let (current,config,enabled) = super::haptics::game_policy(&source.cal_key);
                    (epoch == current).then(|| super::scale_rumble_motors(config,enabled,raw.0,raw.1))
                }, |(low,high),ms| unsafe { (sdl.connected)(target.gp) } && unsafe { (sdl.rumble)(target.gp,low,high,ms) });
            }
        }
    }

    // SDL's "wired/wireless" doesn't tell USB from proprietary RF. Use
    // only the already associated physical kernel input, never its slot.
    fn wake_bus_transport(kernel: Option<&Path>) -> super::WakePadTransport {
        super::WakePadTransport::from_kernel(kernel, ||
            kernel.map_or(0, |p| read_hex_u16(&p.join("id/bustype"))))
    }

    fn run_sdl_linux(sdl: &'static Sdl) {
        sdl_dyn::load_user_mappings(sdl);
        tracing::info!("controllers: SDL3 unified host reader active (Linux)");
        let mut pads: Vec<SdlPad> = Vec::new();
        let mut pair = OdinPair::default();
        let mut deck_uhid = DeckUhidLease::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut odin_source = super::sdl_odin_origin::Tracker::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut gyro_monitor = super::odin_gyro::managed::Monitor::default();
        let odin_session = cfg!(all(target_os = "linux", target_arch = "aarch64"))
            && std::env::var_os("AURORA_ODIN_SESSION").as_deref() == Some(std::ffi::OsStr::new("1"));
        let mut parked_vpads: Vec<ParkedVpad> = Vec::new();
        let uevent = UeventMonitor::open();
        let mut seen_unmapped: HashSet<u32> = HashSet::new();
        let mut last_launcher = super::inspection::LauncherOutput::default();
        let mut wake_launcher = super::WakeLauncherFence::default();
        let mut settings_cache = SettingsCache::new();
        let mut last_summary: Option<ConnectedPadSummary> = None;
        let mut last_families: Option<FamilyToggles> = None;
        let mut summary_dirty = true;
        let mut last_activity: Option<Instant> = None;
        let mut scanned: Option<Instant> = None;
        let mut timed_gyro = sdl_dyn::enable_timed_gyro(sdl);
        let mut gyro_events = Vec::new();
        let init_flags = sdl_dyn::INIT_GAMEPAD | sdl_dyn::INIT_HAPTIC;
        loop {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            super::begin_launcher_sample(&mut last_launcher);
            if !reader_needed() {
                let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !reader_needed() {
                    super::publish_wake_identities(Vec::new());
                    publish_summary_if_changed(&mut last_summary, ConnectedPadSummary::default());
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    gyro_monitor.reset();
                    super::publish_native_gyro_endpoints(Vec::new());
                    parked_vpads.clear();
                    let mut retired_receipts=Vec::new();
                    let mut retired_r5=Vec::new();
                    for mut o in pads.drain(..) {
                        retired_r5.push(o.launcher_id);
                        if let Some(id)=o.native_receipt_owner.take(){retired_receipts.push(id);}
                        super::cancel_pulse(&o.conn_id);
                        super::cancel_pulse(&format!("{}#ip=odin-0", o.conn_id));
                        o.vpad_link.disabled();
                        if let Some(mut vp) = o.vpad { let _ = vp.flush_neutral(); }
                        super::release_sdl_motor(&o.motor_owner, sdl, o.gp, true);
                        unsafe { (sdl.close)(o.gp) };
                    }
                    unsafe { (sdl.quit_subsystem)(init_flags) };
                    *running = false;
                    drop(running);
                    for id in retired_receipts{crate::input_config::revoke_native_source_receipts(&id);}
                    for generation in retired_r5{crate::input_config::retire_scoped_r5_device(generation);}
                    return;
                }
            }
            if let Some(pump) = sdl.pump_events {
                unsafe { pump() };
            }
            unsafe { (sdl.update)() };
            let force = FORCE_RESCAN.swap(false, Ordering::AcqRel);
            let soft_reprobe = SOFT_REPROBE.swap(false, Ordering::AcqRel);
            let flush_neutral = FLUSH_NEUTRAL.swap(false, Ordering::AcqRel);
            if flush_neutral {
                last_launcher.last = None; // emit this boundary once even when already neutral
                super::revoke_gyro_foreground();
                if let Some(imu) = pair.aux.imu.as_mut() { imu.discard_report(); }
                for o in &mut pads {
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    o.native_source_gate=Default::default();
                    o.native_touch_gate.revoke();
                    o.gyro_endpoint.revoke();
                    o.r5 = Default::default();
                    o.aim.retire_live();
                    o.sdl_rates.discard();
                    o.gyro_output_aim.retire_live();
                    o.gyro_route_clock = None;
                    o.gyro_scope = None;
                    super::revoke_gyro_device(o.launcher_id);
                    o.vpad_link.stop_rumble();
                    if let Some(Err(e)) = o.vpad.as_mut().map(|vp| vp.flush_neutral().and_then(|_| vp.reset_feedback())) {
                        tracing::warn!("controllers: virtual pad neutral flush failed for {} ({e}); retiring handle", o.name);
                        drop(o.vpad.take());
                        o.vpad_link.failed(Instant::now());
                    }
                }
                parked_vpads.retain_mut(|parked| parked.vpad.flush_neutral()
                    .and_then(|_| parked.vpad.reset_feedback()).is_ok());
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if force || soft_reprobe || flush_neutral { odin_source.clear(); }
            if force {
                deck_uhid.select(None);
                super::publish_native_gyro_endpoints(Vec::new());
                super::revoke_gyro_foreground();
                // Retire the old launch inventory before SDL teardown. A
                // concurrent launch must not inherit the previous device.
                super::publish_wake_identities(Vec::new());
                publish_summary_if_changed(&mut last_summary, ConnectedPadSummary::default());
                summary_dirty = true;
                parked_vpads.clear();
                for mut o in pads.drain(..) {
                    crate::input_config::retire_scoped_r5_device(o.launcher_id);
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    super::cancel_pulse(o.scoped_id(&pair).as_ref());
                    super::cancel_pulse(&o.conn_id);
                    super::cancel_pulse(&format!("{}#ip=odin-0", o.conn_id));
                    o.vpad_link.disabled();
                    if let Some(mut vp) = o.vpad { let _ = vp.flush_neutral(); }
                    super::release_sdl_motor(&o.motor_owner, sdl, o.gp, true);
                    unsafe { (sdl.close)(o.gp) };
                }
                unsafe {
                    (sdl.quit_subsystem)(init_flags);
                    if let Some(init_sub) = sdl.init_subsystem {
                        if !init_sub(init_flags) {
                            let _ = init_sub(sdl_dyn::INIT_GAMEPAD);
                        }
                    } else if !(sdl.init)(init_flags) {
                        let _ = (sdl.init)(sdl_dyn::INIT_GAMEPAD);
                    }
                    if let Some(pump) = sdl.pump_events {
                        pump();
                    }
                    (sdl.update)();
                }
                sdl_dyn::load_user_mappings(sdl);
                timed_gyro = sdl_dyn::enable_timed_gyro(sdl);
                scanned = None;
            } else if soft_reprobe {
                // Non-destructive in-game SoftReprobe: never tear down live VirtualXboxPad
                // handles or call SDL_QuitSubSystem; force an immediate gamepad enumeration.
                deck_uhid.select(None);
                scanned = None;
            }
            if force || soft_reprobe || scanned.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
                scanned = Some(Instant::now());
                let mut n = 0;
                let ids = unsafe { (sdl.get_gamepads)(&mut n) };
                let list: Vec<u32> = if !ids.is_null() {
                    let v = unsafe { std::slice::from_raw_parts(ids, n.max(0) as usize) }.to_vec();
                    unsafe { (sdl.free)(ids.cast()) };
                    v
                } else {
                    Vec::new()
                };
                sdl_dyn::log_unmapped_joysticks(sdl, &list, &mut seen_unmapped);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                for pad in &mut pads {
                    // Only the existing enumeration cadence: SDL's exact
                    // still-connected handle and its path, no extra reader.
                    if !list.contains(&pad.id) || !unsafe { (sdl.connected)(pad.gp) } {
                        pad.transport_origin.retire();
                        continue;
                    }
                    let path = sdl.get_path.map(|f| sdl_dyn::cstr_lossy(unsafe { f(pad.gp) }))
                        .unwrap_or_default();
                    pad.transport_origin.refresh(Path::new(&path), pad.kernel_input.as_deref(),
                        None, Instant::now());
                }
                for &id in &list {
                    // An old disconnected handle is still in the vector
                    // until retain_mut below. Do not skip a new instance
                    // with the same numeric id for another scan interval.
                    if pads.iter().any(|o| o.id == id && unsafe { (sdl.connected)(o.gp) }) {
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let source_before = (odin_session && id != 0).then(|| {
                        let path = PathBuf::from(sdl_dyn::cstr_lossy(unsafe { (sdl.path_for_gamepad_id?)(id) }));
                        let input = evdev_identity(&path)?;
                        if !input.starts_with("/sys/devices/platform") { return None; }
                        super::transport_origin::event_endpoint(&path, &input)
                    }).flatten();
                    let gp = unsafe { (sdl.open)(id) };
                    if gp.is_null() {
                        continue;
                    }
                    let name = sdl_dyn::cstr_lossy(unsafe { (sdl.name_for_id)(id) });
                    // Skip Aurora's own virtual Xbox 360 pads (identified by sysfs phys prefix
                    // `aurora-vpad/`) so physical Xbox 360 controllers are never filtered out.
                    let path_str = sdl.get_path.map(|f| sdl_dyn::cstr_lossy(unsafe { f(gp) })).unwrap_or_default();
                    if is_aurora_virtual_event_node(&path_str) {
                        unsafe { (sdl.close)(gp) };
                        continue;
                    }
                    let kind = unsafe { (sdl.type_for_id)(id) };
                    let vendor = unsafe { (sdl.vendor_for_id)(id) };
                    let product = sdl.product_for_id.map_or(0, |f| unsafe { f(id) });
                    let family = ControllerFamily::classify(kind, vendor, &name);
                    let evdev_kernel = evdev_identity(Path::new(&path_str));
                    let kernel_input = evdev_kernel
                        .clone()
                        .or_else(|| sdl_kernel_input(Path::new(&path_str)));
                    let deck_proof_required =
                        deck_uhid_identity::proof_required(odin_session, kernel_input.is_some(), vendor, product);
                    let deck_open = deck_proof_required.then(|| probe_deck_hidraw(Path::new(&path_str))).flatten();
                    let direct_mapping = sdl_dyn::mapping_for_gamepad(sdl, gp);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let before_repair = direct_mapping.as_deref().and_then(|line| {
                        let get_id=sdl.gamepad_id?;
                        let has=sdl.has_button?;
                        super::sdl_mapping::fenced_button_read(id,
                            || unsafe { (sdl.connected)(gp).then(|| get_id(gp)) },
                            || Some(super::sdl_mapping::opened_button_rows(line, |i| unsafe {has(gp,i)})))
                    });
                    let raw_mapping = direct_mapping.or_else(|| sdl_dyn::mapping_for_id(sdl, id));
                    let (mapping, repaired, mapping_evidence) = sanitize_linux_sdl_mapping(
                        raw_mapping,
                        evdev_kernel.as_deref(),
                        vendor,
                        product,
                        &name,
                    );
                    if repaired && let Some(ref fixed) = mapping {
                        tracing::warn!(
                            "controllers: repaired incomplete SDL mapping for \"{}\" (vid={:04x}, pid={:04x})",
                            name,
                            vendor,
                            product
                        );
                        sdl_dyn::add_mapping(sdl, fixed);
                    }
                    // The Deck UHID path cannot enable its sensor before
                    // the matching fresh owner lease; an ordinary SDL pad
                    // retains the original enable behavior.
                    let has_gyro = !deck_proof_required && sdl_dyn::enable_sensors(sdl, gp);
                    tracing::info!(
                        "controllers: detected \"{}\" ({}, vid={:04x}, pid={:04x})",
                        name,
                        family.label(),
                        vendor,
                        product
                    );
                    let launcher_id = next_sdl_connection();
                    let cal_key = device_calibration_key(vendor, product, &name);
                    let hardware = sysfs_hardware(kernel_input.as_deref()).or_else(|| sdl_dyn::serial(sdl, gp));
                    let conn_id = super::with_hardware_token(sdl_connection_id(id, launcher_id), hardware.as_deref());
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let (transport_origin, sdl_source_fenced) = {
                        let now = Instant::now();
                        let path = Path::new(&path_str);
                        let binding = super::transport_origin::Binding::opened(path, evdev_kernel.as_deref(), None, now);
                        let fenced = source_before.is_some() && super::sdl_odin_origin::fenced_open(
                            id, sdl.gamepad_id.map(|f| unsafe { f(gp) }), unsafe { (sdl.connected)(gp) },
                            source_before.as_ref(), binding.sdl_platform_event(path, now).as_ref());
                        (binding, fenced)
                    };
                    let wake_transport = wake_bus_transport(kernel_input.as_deref());
                    pads.push(SdlPad {
                        r5: Default::default(),
                        r5_scope: None,
                        rear_legacy_gate: Default::default(),
                        r5_aux_source: None,
                        extended_gate: Default::default(),
                        id,
                        launcher_id,
                        last_action_vpad_buttons: None,
                        native_source_gate: Default::default(),
                        native_receipt_owner: Default::default(),
                        native_axis_gate: Default::default(),
                        odin_right_manual: None,
                        odin_right_released: true,
                        native_dpad_gate: Default::default(),
                        native_touch_gate: Default::default(),
                        gp,
                        name,
                        cal_key,
                        conn_id,
                        family,
                        vendor,
                        product,
                        mapping,
                        mapping_evidence,
                        has_gyro,
                        has_rumble: sdl_dyn::has_rumble(sdl, gp) || advertises_ff_rumble(kernel_input.as_deref()),
                        motor_owner: Default::default(),
                        kernel_input,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        transport_origin,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        sdl_source_fenced,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        local_buttons: super::sdl_mapping::LocalButtonReader::new(
                            (repaired || before_repair.is_none()).then(|| before_repair.unwrap_or_default())),
                        deck_proof_required, deck_open, deck_generation: None,
                        deck_gyro: Default::default(),
                        deck_button_gate: Default::default(),
                        vpad: None,
                        vpad_link: Default::default(),
                        wake_fence: Default::default(),
                        wake_transport,
                        aim: Default::default(),
                        gyro_endpoint: Default::default(),
                        idle: Default::default(),
                        sdl_rates: Default::default(),
                        reverse_button: Default::default(),
                        gyro_output_aim: Default::default(),
                        gyro_route_clock: None,
                        gyro_scope: None,
                        gyro_mode_ticket:None,
                        gyro_companion_route: false,
                    });
                    summary_dirty = true;
                }
                // Fence queued observations at enumeration/replug before accepting per-instance events.
                if summary_dirty { timed_gyro = sdl_dyn::enable_timed_gyro(sdl); }
                let old = (pair.verified, pair.defer_input(pair.xb.as_deref()), pair.primary.clone(), pair.xb.clone());
                let motor_route = (pair.source_bound, pair.aux.motor.clone());
                pair.refresh(pads.iter().filter(|p| unsafe { (sdl.connected)(p.gp) })
                    .map(|p| (p.kernel_input.as_deref(), p.vendor, p.product)));
                let pair_changed = old != (pair.verified, pair.defer_input(pair.xb.as_deref()), pair.primary.clone(), pair.xb.clone());
                summary_dirty |= pair_changed || motor_route.0 != pair.source_bound;
                if pair_changed || motor_route != (pair.source_bound, pair.aux.motor.clone()) {
                    for pad in pads.iter_mut().filter(|p| p.kernel_input.as_ref().is_some_and(|kernel|
                        old.2.as_ref() == Some(kernel) || old.3.as_ref() == Some(kernel)
                        || pair.primary.as_ref() == Some(kernel) || pair.xb.as_ref() == Some(kernel))) {
                        pad.vpad_link.stop_rumble();
                        pad.motor_owner.lock().unwrap_or_else(|e| e.into_inner()).invalidate_route();
                    }
                }
                if odin_session { deck_uhid.select(live_deck_binding(&pads, sdl)); }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    // Enumerated instance, independently allocated connection and exact
                    // currently attached SDL handle, not a slot or product/model name.
                    let candidate = (odin_session && !flush_neutral).then(|| {
                        let (path_of, id_of) = (sdl.get_path?, sdl.gamepad_id?);
                        let views: Vec<_> = pads.iter().filter(|p| unsafe { (sdl.connected)(p.gp) })
                            .map(|p| (p, sdl_dyn::cstr_lossy(unsafe { path_of(p.gp) }))).collect();
                        let mut found = views.iter().filter_map(|(p, path)| {
                            if !p.sdl_source_fenced || !list.contains(&p.id) || p.id == 0 || p.launcher_id == 0
                                || unsafe { id_of(p.gp) } != p.id { return None; }
                            let node = p.transport_origin.sdl_platform_event(Path::new(path), Instant::now())?;
                            Some((p.id, p.launcher_id, path, node))
                        });
                        let (instance, connection, path, node) = found.next()?;
                        (found.next().is_none() && views.iter().filter(|(_, view)| view == path).count() == 1)
                            .then_some((instance, connection, node))
                    }).flatten();
                    odin_source.scan(candidate, Instant::now(), super::sdl_odin_origin::native::verify);
                }
            }
            deck_uhid.poll(Instant::now());
            let cfg = settings_cache.get();
            let ergo = super::ergonomics();
            let gyro_config = super::gyro_config();
            let game_id = crate::input_config::active_game_app_id();
            let native_settings_before = crate::input_config::native_gyro_read_revision(game_id);
            let (game_cfg, game_deadzone, game_trigger_curve) = crate::input_config::game_controller_config_with_deadzone(game_id);
            let sole_input = pads.iter().filter(|pad| unsafe { (sdl.connected)(pad.gp) }
                && !pair.defer_input(pad.kernel_input.as_deref())).count() == 1;
            let paddle_mapping = super::runtime_paddles().effective_mapping(game_id);
            let preferred_slots = super::slot_order();
            if pads.len() > 1 {
                let inventory = super::live_slot_inventory(pads.iter().filter(|pad| unsafe { (sdl.connected)(pad.gp) }
                    && !pair.defer_input(pad.kernel_input.as_deref()))
                    .map(|pad| (pad.vendor, pad.product, pad.scoped_id(&pair).into_owned(), pad.name.clone())),
                    super::reorder::InputSourceKind::Sdl3);
                let conflicts = super::observe_slot_identity_conflicts(&inventory);
                if !preferred_slots.is_empty() {
                    let models = super::live_slot_models(inventory.iter().map(|pad| (pad.vendor_id, pad.product_id)));
                    pads.sort_by_key(|o| super::slot_order_rank_for_inventory(&preferred_slots, o.vendor, o.product,
                        &o.scoped_id(&pair), &o.name,
                        models.get(&(o.vendor, o.product)) == Some(&1), &conflicts));
                }
            }
            if last_families != Some(cfg.families) {
                last_families = Some(cfg.families);
                summary_dirty = true;
            }
            let mut rumble_targets = take_test_rumble();
            let virtual_on = vpad_active();
            let virtual_include_xbox = vpad_include_xbox();
            let ui_on = ui_active();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            gyro_monitor.tick(ui_on, cfg.calibration.gyro_enabled && pads.len()<=1
                && pads.iter().all(|p| (p.vendor,p.product)==(0x28de,0x11ff)),
                odin_session && !force && !soft_reprobe && !flush_neutral
                && cfg.families.generic && pair.primary.is_none()
                && !pads.iter().any(|p| p.deck_proof_required || (p.vendor, p.product) == (0x28de, 0x12f0)));
            let imu_frame = if (ui_on || virtual_on) && pair.source_bound && !flush_neutral {
                pair.aux.imu.as_mut().and_then(OdinMotion::sample)
            } else { None };
            let imu_clock = pair.aux.imu.as_ref().and_then(|m|m.clock);
            let mut ui_list = if ui_on { Vec::with_capacity(pads.len()) } else { Vec::new() };
            let mut launcher_pads = Vec::with_capacity(pads.len());
            let mut haptic_targets = Vec::new();
            let mut slot_idx = 0usize;
            let mut vpad_idx = 0usize;
            // Same connected native handles as the existing poll, independent
            // of list/slot order. Only eligible, non-companion sources.
            let native_candidates:Vec<_>=pads.iter().filter(|p|unsafe{(sdl.connected)(p.gp)}
                && !pair.defer_input(p.kernel_input.as_deref())
                && !(pair.verified && pair.is_primary(p.kernel_input.as_deref()))
                && cfg.families.is_enabled(p.family))
                .filter_map(|p|Some(super::NativeEndpoint{id:p.scoped_id(&pair).into_owned(),generation:p.launcher_id,
                    vendor:p.vendor,product:p.product,epoch:super::native_endpoint_epoch()?.to_owned(),gyro_source:None})).collect();
            let gyro_candidates:Vec<_>=pads.iter().filter(|p|unsafe{(sdl.connected)(p.gp)}
                && !pair.defer_input(p.kernel_input.as_deref()) && cfg.families.is_enabled(p.family))
                .filter_map(|p|Some(super::NativeEndpoint{id:p.scoped_id(&pair).into_owned(),generation:p.launcher_id,
                    vendor:p.vendor,product:p.product,epoch:super::native_endpoint_epoch()?.to_owned(),gyro_source:None})).collect();
            let mut gyro_devices=Vec::new();
            let mut native_devices=Vec::new();
            let mut native_touch_devices=Vec::new();
            let mut native_trigger_devices=Vec::new();
            let mut action_devices = Vec::new();
            gyro_events.clear();
            let gyro_stream_ok = timed_gyro && sdl_dyn::gyro_events(sdl,&mut gyro_events);
            let companion_rumble = pads.iter().any(|p| pair.is_companion(p.kernel_input.as_deref()) && p.has_rumble);
            let mut motor_requests = Vec::new();
            if !virtual_on || !sole_input || flush_neutral || super::inspection::active() {
                super::revoke_gyro_foreground();
            }
            if !virtual_on {
                parked_vpads.clear();
            } else {
                parked_vpads.retain(|p| p.parked_at.elapsed() < VPAD_DISCONNECT_GRACE);
            }
            // A parked handle may only return to an unambiguous live
            // hardware identity. Duplicate serial/token reports must not let
            // either connection claim the previous game's device/effects.
            let may_reuse = virtual_on && (!parked_vpads.is_empty()
                || pads.iter().any(|p| p.vpad.is_some() && !unsafe { (sdl.connected)(p.gp) }));
            let ambiguous_hardware: Vec<u32> = if may_reuse {
                pads.iter().filter(|p| unsafe { (sdl.connected)(p.gp) })
                    .filter(|p| p.conn_id.split_once("#hw=").is_some_and(|(_, key)| {
                        pads.iter().any(|other| other.launcher_id != p.launcher_id
                            && unsafe { (sdl.connected)(other.gp) }
                            && other.vendor == p.vendor && other.product == p.product
                            && other.conn_id.split_once("#hw=").is_some_and(|(_, other_key)| other_key == key))
                    })).map(|p|p.launcher_id).collect()
            } else { Vec::new() };
            pads.retain_mut(|o| {
                if !unsafe { (sdl.connected)(o.gp) } {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    odin_source.disconnect(o.id, o.launcher_id);
                    crate::input_config::retire_scoped_r5_device(o.launcher_id);
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    super::cancel_pulse(o.scoped_id(&pair).as_ref());
                    super::cancel_pulse(&o.conn_id);
                    super::cancel_pulse(&format!("{}#ip=odin-0", o.conn_id));
                    o.gyro_endpoint.revoke();
                    super::revoke_gyro_device(o.launcher_id);
                    if virtual_on && let Some(mut vp) = o.vpad.take() {
                        // Never carry a dead/partially neutralized handle or old FF
                        // commands into a new physical connection, even within grace.
                        if vp.flush_neutral().and_then(|_| vp.reset_feedback()).is_ok()
                            && let Some((_, identity)) = o.conn_id.split_once("#hw=") {
                            tracing::info!(
                                "controllers: {} disconnected; retaining neutral virtual Xbox pad for {} ms grace",
                                o.name, VPAD_DISCONNECT_GRACE.as_millis()
                            );
                            parked_vpads.push(ParkedVpad {
                                hardware: identity.to_owned(), vendor: o.vendor, product: o.product,
                                vpad: vp, parked_at: Instant::now(),
                            });
                        }
                    } else {
                        tracing::info!("controllers: {} disconnected", o.name);
                        drop(o.vpad.take());
                    }
                    super::release_sdl_motor(&o.motor_owner, sdl, o.gp, true);
                    unsafe { (sdl.close)(o.gp) };
                    summary_dirty = true;
                    return false;
                }
                if pair.defer_input(o.kernel_input.as_deref()) {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    o.local_buttons.retire();
                    crate::input_config::retire_scoped_r5_device(o.launcher_id);
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    o.vpad_link.disabled();
                    if let Some(mut vp) = o.vpad.take() { let _ = vp.flush_neutral(); }
                    o.r5 = Default::default();
                    o.r5_scope = None;
                    o.last_action_vpad_buttons = None;
                    o.aim.retire_live();
                    o.gyro_endpoint.revoke();
                    o.sdl_rates.discard();
                    o.idle.reset();
                    o.gyro_output_aim.retire_live();
                    o.gyro_route_clock = None;
                    o.gyro_scope = None;
                    o.gyro_mode_ticket=None;
                    super::revoke_gyro_device(o.launcher_id);
                    o.native_source_gate=Default::default();
                    o.native_axis_gate.revoke();o.native_touch_gate.revoke();
                    o.native_dpad_gate.revoke();
                    return true; // Keep the verified output handle for rumble, not input.
                }
                let deck_generation = deck_uhid.proof.generation(o.id, o.launcher_id, Instant::now());
                let deck_changed = o.deck_generation != deck_generation;
                if deck_changed {
                    o.vpad_link.stop_rumble();
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    super::cancel_pulse(o.scoped_id(&pair).as_ref());
                    o.deck_generation = deck_generation;
                    o.sdl_rates.discard();
                    o.gyro_endpoint.revoke();
                    if o.gyro_scope.take().is_some() { super::revoke_gyro_foreground(); }
                    o.aim.retire_live();
                    o.gyro_output_aim.retire_live();
                    o.gyro_route_clock = None;
                    super::revoke_gyro_device(o.launcher_id);
                    o.r5 = Default::default();
                    o.last_action_vpad_buttons = None;
                }
                // Even a valid new lease cannot consume the already-drained
                // event batch that predates its publication.
                let deck_ready = deck_uhid_identity::sample_ready(deck_generation, deck_changed, flush_neutral);
                if o.deck_proof_required {
                    let now = Instant::now();
                    let generation = deck_generation.filter(|g| !deck_changed && !flush_neutral
                        && cfg.families.is_enabled(o.family)
                        && deck_uhid.proof.generation(o.id, o.launcher_id, now) == Some(*g));
                    let was_gyro = o.has_gyro;
                    let gp = o.gp;
                    o.has_gyro = o.deck_gyro.ready(generation, now, || {
                        (unsafe { (sdl.connected)(gp) }) && sdl_dyn::enable_deck_gyro(sdl, gp)
                    });
                    if was_gyro && !o.has_gyro {
                        o.sdl_rates.discard();
                        o.gyro_endpoint.revoke();
                        o.aim.retire_live();
                        o.gyro_output_aim.retire_live();
                        o.gyro_route_clock = None;
                        o.gyro_scope = None;
                        super::revoke_gyro_device(o.launcher_id);
                    }
                }
                if deck_changed {o.native_source_gate=Default::default();o.native_touch_gate.revoke();o.native_dpad_gate.revoke();o.r5=Default::default();o.r5_scope=None;}
                let pad_cal = cfg.calibration_for(&o.cal_key);
                if let Some(stamp) = rumble_targets.remove(o.scoped_id(&pair).as_ref()) {
                    let (low, high) = ergo.rumble.test_motors(pad_cal.rumble_enabled);
                    if low != 0 || high != 0 {
                        motor_requests.push((o.launcher_id, low, high, super::haptics::RumbleConfig::TEST_PULSE_MS, Some(stamp), None, None));
                    } else {
                        super::record_pulse(Some(stamp), false);
                    }
                }
                // Bracket a potentially scoped digital trigger sample on the
                // existing eligible SDL handle. Proof appearing only after a
                // missing-axis zero is not a physical release.
                let digital_trigger_caps_before=if native_candidates.iter().any(|e|e.generation()==o.launcher_id){
                    sdl_dyn::native_trigger_capabilities(sdl,o.gp)
                }else{[false;2]};
                // The proof-required Deck route never consumes polled acceleration/gyro.
                let test_instance = (ui_on && !flush_neutral && (!o.deck_proof_required || deck_ready)).then_some(o.id);
                let (buttons, misc, touchpad, paddles, sticks, triggers, sensors, observed_axes) =
                    sdl_dyn::read_raw_with_sensor_poll(sdl, o.gp, !o.deck_proof_required, test_instance);
                let (paddles, rear_sample_valid, rear_aux_source) = if o.deck_proof_required {
                    (o.deck_button_gate.sample(deck_ready, paddles), deck_ready, None)
                } else {
                    pair.paddles_with_quality(o.kernel_input.as_deref(), paddles)
                };
                // An auxiliary endpoint can disappear/rebind without dropping the
                // primary SDL handle. It must not generate a fake Release action.
                if o.r5_aux_source.as_deref() != rear_aux_source || !rear_sample_valid {
                    o.r5=Default::default();
                    o.r5_scope=None;
                    o.r5_aux_source=rear_aux_source.map(Path::to_path_buf);
                }
                let paddles = super::PaddleSample::gated(&mut o.extended_gate, game_cfg.as_ref(), paddles);
                // Same actual instance identity used by DetectedController and
                // the editor. No saved-device data participates in its creation.
                let slot = (slot_idx < 4).then(|| { let s=slot_idx; slot_idx+=1; s });
                let (conn,batt) = if ui_on || (sole_input && game_id != 0) {
                    sdl_dyn::connection_and_battery(sdl,o.gp)
                } else { (super::ConnectionKind::Unknown,None) };
                let device_id = o.scoped_id(&pair).into_owned();
                // A physical connection's scoped identity can change when
                // its paired lease changes. Retire the remembered old id
                // before any current route/receipt can be produced.
                o.native_receipt_owner.rebind(&device_id,crate::input_config::revoke_native_source_receipts);
                let native_endpoint=super::unique_native_endpoint(&native_candidates,&device_id,Some(o.launcher_id));
                let (native_touch_caps,native_touch_physical)=if native_endpoint.is_some(){
                    sdl_dyn::native_touch_sample(sdl,o.gp,o.vendor==0x28de && matches!(o.product,0x1205|0x12f0))
                }else{Default::default()};
                let native_trigger_caps=if native_endpoint.is_some(){
                    sdl_dyn::native_trigger_capabilities(sdl,o.gp)
                }else{[false;2]};
                if let Some(endpoint)=native_endpoint{
                    native_devices.push(endpoint.clone());
                    native_touch_devices.push((endpoint.clone(),native_touch_caps));
                    let ranges=[ergo.left_trigger,ergo.right_trigger].map(|c|
                        super::NativeTriggerRange::from_readback(pad_cal.trigger_threshold,c.clamped().full_pull_threshold));
                    native_trigger_devices.push((endpoint.clone(),super::NativeTriggerProof{caps:native_trigger_caps,ranges}));
                }
                let device = sole_input.then(|| serde_json::json!({
                    "id": &device_id,
                    "backend": "SDL3", "vendor": o.vendor, "product": o.product,
                    "slot": slot, "transport": format!("{:?}",conn),
                }));
                let mut r5_mask=0;
                let lx_f = (sticks[0] as f32 / 32767.0).clamp(-1.0, 1.0);
                let ly_f = (sticks[1] as f32 / 32767.0).clamp(-1.0, 1.0);
                let rx_f = (sticks[2] as f32 / 32767.0).clamp(-1.0, 1.0);
                let ry_f = (sticks[3] as f32 / 32767.0).clamp(-1.0, 1.0);
                let lt_f = (triggers[0].max(0) as f32 / 32767.0).clamp(0.0, 1.0);
                let rt_f = (triggers[1].max(0) as f32 / 32767.0).clamp(0.0, 1.0);
                let touchpads = sdl_dyn::read_touchpads(sdl, o.gp, touchpad);
                if pad_cal.rumble_enabled && let Some(priority) = super::sdl_haptic_priority(sdl, o.gp, o.vendor, &touchpads) {
                    haptic_targets.push((device_id.clone(), priority));
                }
                let launcher_sample = build_launcher_sample(
                    o.launcher_id,
                    super::runtime_configured_paddles(game_cfg.as_ref(), paddle_mapping, buttons, paddles.effective),
                    misc,
                    lx_f,
                    ly_f,
                    rx_f,
                    ry_f,
                    lt_f,
                    rt_f,
                    touchpads,
                    &pad_cal,
                ).with_glyph_family(super::LauncherGlyphFamily::from_device(o.family, o.vendor, &o.name));
                o.idle.observe(Instant::now(), has_active_launcher_input(std::slice::from_ref(&launcher_sample)));
                launcher_pads.push(launcher_sample);


                // Drive /dev/uinput virtual Xbox 360 gamepad when active for a game launch.
                let want_vpad = crate::vpad::reserve_slot(virtual_on
                    && cfg.families.is_enabled(o.family)
                    && !(pair.verified && pair.is_primary(o.kernel_input.as_deref()))
                    && (virtual_include_xbox || o.family != ControllerFamily::Xbox), &mut vpad_idx).is_some();
                let bound_imu = imu_frame.as_ref().filter(|_| pair.bound_primary(o.kernel_input.as_deref()));
                let report_now = Instant::now();
                // A proof-required UHID handle is never permitted to fall through to another source.
                // On lease change/loss or expired proof the same handle has no admitted report.
                let sdl_gyro_selected = o.has_gyro || o.deck_proof_required;
                let sdl_generation = if o.deck_proof_required {
                    deck_generation.filter(|generation| deck_ready &&
                        deck_uhid.proof.generation(o.id, o.launcher_id, report_now) == Some(*generation))
                } else {
                    Some(o.launcher_id)
                };
                let sdl_admitted = o.has_gyro && sdl_generation.is_some() && gyro_stream_ok && !flush_neutral;
                let sdl_expired = o.sdl_rates.expire(report_now);
                if sdl_expired {
                    o.aim.retire_live();
                    o.gyro_endpoint.revoke();
                }
                if sdl_admitted {
                    for (id, sample, accepted) in &mut gyro_events {
                        if *id == o.id {
                            *accepted = o.sdl_rates.accept(*sample, report_now);
                        }
                    }
                } else {
                    o.sdl_rates.discard();
                }
                let sdl_discontinuity = o.sdl_rates.take_discontinuity() | o.sdl_rates.take_clock_change();
                if sdl_discontinuity {
                    o.aim.retire_live();
                    o.gyro_endpoint.revoke();
                }
                // One admitted SDL event supplies rate and the identical calibration receipt.
                // A failed acceleration poll must not hide a valid gyro report.
                let sdl_report = super::selected_sdl_gyro_report(
                    o.sdl_rates.current_report(report_now),
                    sdl_generation.filter(|_| sdl_admitted).map(u64::from),
                    // UHID authenticates a timed gyro report, not a polled accelerometer.
                    if o.deck_proof_required { None } else { sensors.acceleration },
                    report_now,
                );
                let sdl_rate = sdl_report.map(|motion| motion.rate_deg_s);
                let report = if sdl_gyro_selected {
                    sdl_report.map(|motion| motion.stamp)
                } else {
                    bound_imu.and_then(|motion| motion.report)
                }.filter(|stamp| !flush_neutral && stamp.is_fresh_at(report_now));
                let degree_rate = if sdl_gyro_selected {
                    sdl_rate
                } else {
                    bound_imu.map(|m| m.rate_deg_s).filter(|_| !flush_neutral)
                }.filter(|_| report.is_some());
                let source = if sdl_gyro_selected {
                    report.map(|_| super::inspection::GyroSource::Sdl3)
                } else if ui_on || virtual_on {
                    bound_imu.filter(|_| report.is_some())
                        .map(|imu| super::inspection::GyroSource::OdinImu(imu.generation))
                } else {
                    // An existing calibrated connection survives deliberate idle.
                    // There is no current report when the sensor is unopened.
                    pair.aux.imu.as_ref().filter(|imu| pair.bound_primary(o.kernel_input.as_deref())
                        && imu.clock.is_some())
                        .map(|imu| super::inspection::GyroSource::OdinImu(imu.generation))
                };
                let gyro_endpoint_id = device_id.clone();
                let gyro_bias = o.gyro_endpoint.observe(Some(gyro_endpoint_id.as_ref()),
                    source.filter(|_| pad_cal.gyro_enabled && !flush_neutral));
                // Use actual current motion-generation proof independently of the
                // native vpad roster. The verified companion can use AsMouse,
                // but never gains a second pad or action-set binding authority.
                let source_id=if sdl_gyro_selected {
                    // On the timed-only Deck route a successful enable is
                    // not an editor endpoint if SDL's timed queue is unavailable
                    // or this drain failed. An idle but healthy queue is valid
                    // for configuration only, still not a calibration sample.
                    sdl_generation.filter(|_|o.has_gyro && (!o.deck_proof_required || gyro_stream_ok))
                        .map(|g|format!("sdl3:{g}"))
                }else if pair.bound_primary(o.kernel_input.as_deref()){
                    bound_imu.map(|imu|format!("odin:{}",imu.generation)).or_else(||{
                        pair.aux.imu.as_ref().filter(|imu|imu.clock.is_some()).map(|imu|format!("odin:{}",imu.generation))
                    })
                }else{None};
                let gyro_connection_endpoint=super::unique_native_endpoint(
                    &gyro_candidates,&device_id,Some(o.launcher_id));
                let gyro_mode_endpoint=source_id.and_then(|source|{
                    let mut endpoint=gyro_connection_endpoint?.clone();
                    endpoint.gyro_source=Some(source);Some(endpoint)
                });
                // Same producer eligibility as want_vpad, even at an idle
                // editor (no device creation is performed). While output is
                // active, a slot-excluded endpoint has no certified pad route.
                let native_gyro_output=native_endpoint.is_some()
                    && (virtual_include_xbox || o.family!=ControllerFamily::Xbox)
                    && (!virtual_on || (want_vpad && o.vpad.is_some()));
                let gyro_output_cap=super::gyro_output_capability(native_gyro_output,
                    pair.verified && pair.bound_primary(o.kernel_input.as_deref()));
                let mut gyro_activation_caps=super::GyroActivationCapabilities::default();
                if let Some(endpoint)=gyro_mode_endpoint.as_ref(){
                    // The bound Odin auxiliary paddle endpoint is already
                    // identity-verified and opened by the normal producer.
                    // Do not promote arbitrary companion pads or read input
                    // on the settings thread. Deck requires its existing lease.
                    let aux_paddles=!o.deck_proof_required && pair.bound_primary(o.kernel_input.as_deref())
                        && pair.aux.paddles.is_some();
                    let caps=sdl_dyn::gyro_activation_capabilities(sdl,o.gp,
                        !o.deck_proof_required || deck_ready,aux_paddles);
                    gyro_activation_caps=caps;
                    gyro_devices.push((endpoint.clone(),caps,gyro_output_cap));
                }
                let scoped_gyro=if crate::STANDALONE_ARM && !flush_neutral && !super::inspection::active() {
                    gyro_mode_endpoint.as_ref().and_then(|e|crate::input_config::scoped_gyro_route(game_id,&e.identity()))
                        .filter(|r|r.still_current())
                }else{None};
                let next_gyro_ticket=scoped_gyro.as_ref().zip(gyro_mode_endpoint.as_ref())
                    .map(|(r,e)|(r.generation,e.clone(),r.gyro_scope_identity().clone()));
                let gyro_mode_changed=o.gyro_mode_ticket!=next_gyro_ticket;
                if gyro_mode_changed{
                    o.gyro_mode_ticket=next_gyro_ticket;
                    o.aim.retire_live();o.gyro_output_aim.retire_live();o.gyro_scope=None;
                    super::revoke_gyro_device(o.launcher_id);
                }
                let scoped_tuning=scoped_gyro.as_ref().and_then(|r|r.tuning);
                let has_unproven_set=crate::STANDALONE_ARM && scoped_gyro.is_none()
                    && crate::input_config::has_scoped_gyro_set(game_id,
                        super::gyro_denial_endpoint(gyro_mode_endpoint.as_ref(),gyro_connection_endpoint).as_ref());
                let gyro_config=super::gyro_with_scoped_response(super::gyro_with_scoped_gate(
                    super::effective_scoped_gyro_config(pad_cal.gyro_enabled && !has_unproven_set,
                        gyro_config,game_cfg.as_ref(),scoped_tuning.map(|t|t.gyro_mode)),
                    scoped_tuning.and_then(|t|t.gyro_gate),gyro_activation_caps,gyro_output_cap,
                ),scoped_tuning);
                let hold_mask = gyro_config.filter(|_| report.is_some()).map_or(0, |cfg| cfg.activation_button_mask);
                let mut trigger = super::gyro_trigger(buttons, hold_mask, triggers, paddles, &pad_cal, &ergo, game_trigger_curve,
                    touchpads.iter().any(|t| t.down));
                o.reverse_button.apply(&mut trigger, gyro_config,
                    |mask| sdl_dyn::reverse_button_value(sdl, o.gp, o.id, mask));
                o.aim.configure(game_id, gyro_config, gyro_bias);
                // Inspection may retain its own projection. Output has a separate
                // integrator, tied to a timed device report and foreground grant.
                use super::gyro::MotionClock;
                let is_sdl_clock = |clock: MotionClock| matches!(clock, MotionClock::Sdl | MotionClock::SdlDevice);
                let previous_clock = o.gyro_route_clock;
                let (rate, clock, fresh) = if sdl_gyro_selected {
                    let report_clock = gyro_events.iter().rev()
                        .find(|(id, _, accepted)| *id == o.id && *accepted)
                        .map(|(_, sample, _)| sample.clock);
                    let clock = sdl_rate.and(report_clock.or_else(|| previous_clock.filter(|c| is_sdl_clock(*c))));
                    (sdl_rate, clock, report_clock.is_some())
                } else {
                    let bound = bound_imu.filter(|_| !flush_neutral && imu_clock.is_some() && report.is_some());
                    (bound.map(|m| m.rate_deg_s), bound.and(imu_clock),
                        bound.is_some_and(|m| !m.fresh.is_empty()))
                };
                let rate = rate.filter(|xyz| report.is_some() && xyz.iter().all(|v| v.is_finite()));
                if previous_clock.is_some_and(|old| Some(old) != clock)
                    || ((sdl_expired || sdl_discontinuity)
                        && (sdl_gyro_selected || previous_clock.is_some_and(is_sdl_clock)))
                {
                    o.gyro_output_aim.retire_live();
                    o.gyro_scope = None;
                    super::revoke_gyro_device(o.launcher_id);
                }
                // Inspection is a separate, non-output stream but must not
                // present a cached deflection as a newly activated gyro.
                let inspect_current = !gyro_mode_changed && !sdl_discontinuity && !sdl_expired
                    && degree_rate.is_some() && report.is_some();
                let gyro_output = o.aim.admit_scoped_live(inspect_current,
                    previous_clock == clock && !gyro_mode_changed, fresh, trigger)
                    .then(|| o.aim.gamepad(degree_rate, trigger)).flatten();
                o.gyro_route_clock = clock;
                if o.gyro_output_aim.configure(game_id, gyro_config, gyro_bias) {
                    o.gyro_scope = None;
                    super::revoke_gyro_device(o.launcher_id);
                }
                let want_relative_companion = super::companion_relative_route(
                    virtual_on, want_vpad, cfg.families.is_enabled(o.family),
                    pair.verified && pair.bound_primary(o.kernel_input.as_deref()), gyro_config,
                );
                if o.gyro_companion_route != want_relative_companion {
                    // Switching either output route invalidates the old endpoint/grant.
                    o.gyro_companion_route = want_relative_companion;
                    o.gyro_output_aim.retire_live();
                    o.gyro_scope = None;
                    super::revoke_gyro_device(o.launcher_id);
                }
                // Do not duplicate the verified InputPlumber-owned game device.
                if want_vpad {
                    let opening_link = o.vpad.is_none();
                    if opening_link && !flush_neutral && o.vpad_link.may_create(Instant::now()) {
                        o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                        let reused = (!ambiguous_hardware.contains(&o.launcher_id))
                            .then(|| o.conn_id.split_once("#hw=")).flatten().and_then(|(_, key)| {
                            let mut matches = parked_vpads.iter().enumerate().filter(|(_, p)| {
                                p.hardware == key && p.vendor == o.vendor && p.product == o.product
                            });
                            let (idx, _) = matches.next()?;
                            matches.next().is_none().then_some(idx)
                        }).map(|idx| parked_vpads.remove(idx).vpad);
                        if let Some(mut vp) = reused {
                            match vp.reset_feedback() {
                                Ok(()) => {
                                    tracing::info!("controllers: re-attached grace-window virtual Xbox pad for {}", o.name);
                                    o.vpad = Some(vp);
                                }
                                Err(err) => {
                                    tracing::warn!("controllers: retiring unusable parked virtual pad for {}: {err}", o.name);
                                    drop(vp);
                                    o.vpad_link.failed(Instant::now());
                                }
                            }
                        } else {
                            match crate::vpad::VirtualXboxPad::create(&o.name) {
                                Ok(vp) => {
                                    tracing::info!("controllers: created {} virtual Xbox pad for {}", crate::vpad::backend_name(), o.name);
                                    o.vpad = Some(vp);
                                }
                                Err(e) => {
                                    tracing::warn!("controllers: virtual pad for {} failed: {e}", o.name);
                                    o.vpad_link.failed(Instant::now());
                                }
                            }
                        }
                    }
                    let mut link_failed = false;
                    if let Some(vp) = o.vpad.as_mut() {
                        let (game_epoch,game_config,game_enabled) = super::haptics::game_policy(&o.cal_key);
                        let c = pad_cal.clamped();
                        let (buttons, paddles, sticks, triggers) = o.wake_fence.physical(
                            buttons, paddles, sticks, triggers,
                            [game_deadzone.unwrap_or(c.left_deadzone), game_deadzone.unwrap_or(c.right_deadzone)],
                            c.trigger_threshold, opening_link || flush_neutral);
                        let allowed=!flush_neutral && !super::inspection::active() && (!o.deck_proof_required || deck_ready);
                        // Independently produced V2 connection identity does not
                        // depend on position or count. Only old SDL uses the sole slot.
                        use crate::input_config::ScopedActionSet;
                        let exact=allowed.then(||native_endpoint.map(|e|e.identity())).flatten();
                        let scoped=if allowed {
                            crate::input_config::runtime_action_set_for_device(game_id,o.launcher_id,device.as_ref(),exact.as_ref())
                        }else{ScopedActionSet::Unavailable};
                        let (r5_cfg,next_r5_scope)=match &scoped{
                            ScopedActionSet::Legacy if sole_input=>(game_cfg.as_ref(),None),
                            ScopedActionSet::Ready(config,stamp)=>(Some(config),Some(&stamp.scope)),
                            _=>(None,None),
                        };
                        if o.r5_scope.as_ref()!=next_r5_scope{
                            o.vpad_link.stop_rumble();
                            o.r5=Default::default();
                            o.r5_scope=next_r5_scope.cloned();
                        }
                        // Only the local rear bank consumes the selected set,
                        // not the game's native action-set receiver.
                        o.r5.bind(&device_id);
                        let rear_frame=super::rear_sample(&mut o.r5,game_id,r5_cfg.filter(|_|rear_sample_valid),paddles.effective,buttons);
                        r5_mask=rear_frame.mask();
                        let v2=exact.as_ref().and_then(|identity|
                            crate::input_config::scoped_native_route(game_id,identity)).filter(|r|r.still_current());
                        // Preserve the existing exact sole-device legacy
                        // admission, but do not discard its noncolliding
                        // sources merely because V2 has a native entry.
                        let legacy=(allowed && sole_input).then(||
                            crate::input_config::native_route(game_id,device.as_ref(),&scoped)).flatten().filter(|r|r.still_current());
                        let combined=crate::input_config::merge_native_sources(v2.as_ref(),legacy.as_ref());
                        let mut native_route=combined.as_ref();
                        // A D-pad-only saved setting must not gate unrelated axes.
                        let tune_route=v2.as_ref().filter(|r|r.tuning.is_some_and(|t|
                            (t.dpad_mode==super::NativeDpadMode::Unchanged && !t.trigger_adjusted())
                            || t.axis_adjusted_without_triggers()));
                        let trigger_route=v2.as_ref().filter(|r|r.tuning.is_some_and(|t|t.trigger_adjusted()));
                        let dpad_route=v2.as_ref().filter(|r|r.tuning.is_some_and(|t|t.dpad_mode!=super::NativeDpadMode::Unchanged));
                        // Only this independently matched vpad receives the
                        // new route. Legacy selection and gyro retain the old sole gate.
                        let touch_lease=native_route.or(tune_route)
                            .and_then(|r|native_endpoint.map(|e|(r.generation,e.generation())));
                        let (mut gated_touch,touch_blocked)=o.native_touch_gate.sample(touch_lease,
                            native_route.or(tune_route).map(|r|r.command_scopes()),native_touch_caps,
                            native_touch_physical,Instant::now());
                        let mut native_pads=[gated_touch[0],gated_touch[1]];
                        // Suppress just the admitted advanced sources at legacy/reorder
                        // projection. Physical button bits and other paddles remain intact.
                        let paddles = super::PaddleSample {
                            effective: o.rear_legacy_gate.sample(super::rear_programs(r5_cfg.filter(|_| rear_sample_valid)),
                                paddles.physical, paddles.effective, rear_sample_valid),
                            ..paddles
                        };
                        let untuned_physical_base=build_virtual_pad_state_with_deadzone(buttons,paddles,sticks,triggers,&pad_cal,&ergo,
                            game_cfg.as_ref(),(game_deadzone,game_trigger_curve),paddle_mapping,None);
                        let physical_buttons=o.native_dpad_gate.project(dpad_route.and_then(|r|r.tuning.map(|t|(r.generation,t.dpad_mode))),buttons);
                        let mut physical_base=if physical_buttons==buttons{untuned_physical_base}else{
                            build_virtual_pad_state_with_deadzone(physical_buttons,paddles,sticks,triggers,&pad_cal,&ergo,
                                game_cfg.as_ref(),(game_deadzone,game_trigger_curve),paddle_mapping,None)
                        };
                        // Missing contact evidence is not a physical lift for a
                        // retained menu. Keep that trigger held but never pressed.
                        let mut menu_held=super::NativeMenuGate::physical_held(physical_buttons,
                            [native_touch_physical[0],native_touch_physical[1]]);
                        for side in 0..2{
                            if !native_touch_caps.contact[side]{menu_held|=super::touch_sources(side)[1].bit();}
                        }
                        o.native_axis_gate.project(tune_route.and_then(|r|r.tuning.map(|t|(r.generation,t))),
                            &mut physical_base,&mut native_pads);
                        // SDL3 standard controls carry no independent stick-capacitive channels.
                        let program_route=native_route.as_ref().map(|r|
                            (r.generation,r.command_device_generation(),Some(r.command_scopes()),&r.entries,&r.commands));
                        let source_now=Instant::now();
                        let legacy_analog=[physical_base.lt,physical_base.rt];
                        let trigger_configs=[ergo.left_trigger,ergo.right_trigger];
                        let curve=game_trigger_curve;
                        let analog=o.native_axis_gate.triggers.sample(
                            trigger_route.and_then(|r|r.tuning.map(|t|(r.generation,r.command_scopes().0,t.triggers()))),
                            triggers,pad_cal.trigger_threshold,native_trigger_caps,source_now, |side,options|
                                super::scoped_trigger_analog(triggers[side],legacy_analog[side],pad_cal.trigger_threshold,
                                    trigger_configs[side],curve,options));
                        physical_base.lt=analog[0];physical_base.rt=analog[1];
                        let required=o.native_axis_gate.triggers.required_sources();
                        // Only explicit V2 stages require this independent
                        // capability proof; leave inherited legacy semantics
                        // unchanged when there is no scoped digital source.
                        let digital_required=v2.as_ref().filter(|_|native_route.is_some())
                            .map_or([false;2],|r|super::trigger_stages::digital_required(&r.entries,&r.commands));
                        let present=super::trigger_stages::physical_presence(required,digital_required,
                            digital_trigger_caps_before,native_trigger_caps);
                        let (raw,trigger_blocked)=o.native_source_gate.sample_native_sources(program_route,
                            physical_buttons,triggers,[ergo.left_trigger,ergo.right_trigger],
                            pad_cal.trigger_threshold,native_pads,[None,None],present,source_now);
                        gated_touch[0]=native_pads[0];gated_touch[1]=native_pads[1];
                        let raw=raw|super::touch_bits(2,gated_touch[2]);
                        // A capability loss cannot leave a fresh prior edge
                        // looking current to the editor; retire this endpoint's
                        // recorded edges at the established route boundary.
                        if let Some(r)=native_route{
                            let affected=(touch_blocked|trigger_blocked) & r.entries.keys().chain(r.commands.keys())
                                .fold(0,|bits,s|bits|s.bit());
                            crate::input_config::revoke_native_source_receipts_mask(&device_id,affected);
                        }
                        // A legacy-only route cannot retain a V2 menu reservation.
                        let menu_route=native_route.filter(|r|v2.is_some()
                            && (!r.menus.is_empty() || o.native_source_gate.menu.claimed!=0))
                            .and_then(|r|native_endpoint.map(|e|((r.generation,e.generation()),&r.menus)));
                        let menu=o.native_source_gate.menu.project(menu_route,raw,menu_held,sticks,native_pads);
                        o.native_axis_gate.sticks.project(tune_route.and_then(|r|r.tuning.map(|t|(r.generation,t))),
                            sticks,&pad_cal,&ergo,game_deadzone,menu.sticks,&untuned_physical_base,&mut physical_base);
                        // Use the same calibrated physical side before swapped, disabled,
                        // touch or gyro output axes. A menu consumes that physical side
                        // and its retired ring gesture cannot replay on menu release.
                        let ring_response = [
                            super::configured_stick_response(c.left_deadzone, ergo.left_stick, game_deadzone),
                            super::configured_stick_response(c.right_deadzone, ergo.right_stick, game_deadzone),
                        ];
                        let (rings,ring_blocked)=o.native_source_gate.sample_stick_rings(
                            program_route,sticks,untuned_physical_base,menu.sticks,source_now,ring_response);
                        if ring_blocked!=0 {
                            crate::input_config::revoke_native_source_receipts_mask(&device_id,ring_blocked);
                        }
                        let mut native=o.native_source_gate.project_programs(program_route,
                            raw|rings,menu.reserved | trigger_blocked | touch_blocked | ring_blocked,source_now);
                        native.consumed_buttons|=menu.consumed;
                        let mut base=if native.consumed_buttons!=0 {
                            build_virtual_pad_state_with_deadzone(physical_buttons & !native.consumed_buttons,paddles,sticks,triggers,&pad_cal,&ergo,
                                game_cfg.as_ref(),(game_deadzone,game_trigger_curve),paddle_mapping,None)
                        }else{physical_base};
                        base.lx=physical_base.lx;base.ly=physical_base.ly;
                        base.rx=physical_base.rx;base.ry=physical_base.ry;
                        // A reconstructed button frame must not resurrect the
                        // original analog mapping. Explicit digital commands
                        // are applied afterwards and keep their own priority.
                        base.lt=physical_base.lt;base.rt=physical_base.rt;
                        menu.neutralize_sticks(&mut base);
                        native.apply(&mut base);
                        menu.input.apply(&mut base);
                        let mapped=native_route.map_or(0,|r|r.entries.keys().chain(r.commands.keys())
                            .fold(0,|bits,s|bits|s.bit()));
                        let physical_neutral=base.rx==0 && base.ry==0
                            && untuned_physical_base.rx==0 && untuned_physical_base.ry==0;
                        let touch_fallback=o.native_touch_gate.project_modes(tune_route.and_then(|r|r.tuning),gated_touch,
                            menu.reserved|touch_blocked,mapped,menu.sticks,physical_neutral,&mut base);
                        let mut scope_guard = super::gyro_output_state()
                            .lock().unwrap_or_else(|e| e.into_inner());
                        let ready = sole_input && !flush_neutral && !super::inspection::active()
                            && game_id == crate::input_config::active_game_app_id()
                            && rate.is_some() && clock.is_some() && gyro_config.is_some()
                            && !gyro_mode_changed && scoped_gyro.as_ref().is_none_or(|r|r.still_current());
                        let (target, current_scope) = scope_guard.prepare_aim_scope(
                            &mut o.gyro_output_aim, &mut o.gyro_scope, game_id, o.launcher_id,
                            gyro_endpoint_id.as_ref(), ready, clock, fresh, gyro_config, trigger,
                        );
                        // A fresh lease anchor may register the activation edge,
                        // but may not project or enqueue that same input batch.
                        let gyro_live = o.gyro_output_aim.admit_scoped_live(
                            o.gyro_scope.is_some(), current_scope, fresh, trigger,
                        );
                        // The explicit Odin native game route owns this same calibrated
                        // controller. A manual vector (including a bound touch/remap)
                        // wins as a pair; its release must not replay prior motion.
                        let odin_right = odin_session && native_gyro_output
                            && (o.deck_proof_required && deck_ready || pair.bound_primary(o.kernel_input.as_deref()))
                            && gyro_config.is_some_and(|c| c.behavior == super::gyro::GyroBehavior::AsRightStick)
                            && (scoped_tuning.is_some_and(|t| t.gyro_mode == super::ScopedGyroMode::AsRightStick)
                                || game_cfg.as_ref().is_some_and(|g| g.gyro_behavior == super::ScopedGyroMode::AsRightStick));
                        let allow_right = !odin_right || super::odin_gyro::analog_consumer::allow_native_right(
                            &mut o.odin_right_manual, &mut o.odin_right_released,
                            [untuned_physical_base.rx, untuned_physical_base.ry], [base.rx, base.ry],
                            report.map(|stamp| stamp.received_at), Instant::now());
                        let mut vstate = base;
                        if gyro_live && allow_right
                            && let Some(output) = o.gyro_output_aim.gamepad(rate, trigger)
                        {
                            super::apply_gyro_projection(output, &mut vstate);
                        }
                        // Recheck at the actual write boundary; a revoked
                        // route cannot leak already projected synthetic input.
                        let revoked=native_route.into_iter().chain(tune_route).chain(dpad_route).chain(trigger_route).any(|r|!r.still_current()
                            || !unsafe{(sdl.connected)(o.gp)} || super::inspection::active())
                            || ((trigger_route.is_some() || digital_required.into_iter().any(|required|required)) && {
                                let current=sdl_dyn::native_trigger_capabilities(sdl,o.gp);
                                (trigger_route.is_some() && current!=native_trigger_caps)
                                    || super::trigger_stages::digital_capabilities_changed(digital_required,native_trigger_caps,current)
                            });
                        if revoked{
                            let tuned=tune_route.is_some();
                            let neutral_dpad=o.native_dpad_gate.has_boundary();
                            let dual=o.native_axis_gate.sticks.has_boundary();
                            let analog=o.native_axis_gate.triggers.has_boundary();
                            native_route=None;o.native_source_gate=Default::default();o.native_axis_gate.revoke();o.native_touch_gate.revoke();
                            o.native_dpad_gate.revoke();
                            vstate=if !unsafe{(sdl.connected)(o.gp)}{Default::default()}else if neutral_dpad{
                                build_virtual_pad_state_with_deadzone(buttons & !super::NATIVE_DPAD_MASK,paddles,sticks,triggers,&pad_cal,&ergo,
                                    game_cfg.as_ref(),(game_deadzone,game_trigger_curve),paddle_mapping,None)
                            }else{untuned_physical_base};
                            if tuned || dual{vstate.rx=0;vstate.ry=0;}
                            if dual{vstate.lx=0;vstate.ly=0;}
                            if analog{vstate.lt=0;vstate.rt=0;}
                        }
                        let connected = unsafe { (sdl.connected)(o.gp) };
                        let gyro_now = Instant::now();
                        let gyro_current = super::gyro_write_boundary_current(
                            connected, super::inspection::active(),
                            game_id == crate::input_config::active_game_app_id(),
                            scoped_gyro.as_ref().is_none_or(|r| r.still_current()),
                        ) && report.is_none_or(|stamp| stamp.is_fresh_at(gyro_now));
                        // The legacy fallback can still publish this pad's endpoint
                        // without a scoped row; do not retain that endpoint on stale proof.
                        let owns_gyro_boundary = target.is_some() || scoped_gyro.is_some()
                            || scope_guard.endpoint.as_ref().is_some_and(|(e, _)| e.device_generation == o.launcher_id);
                        let gyro_revoked = owns_gyro_boundary && scope_guard.revoke_aim_if_stale(
                            &mut o.gyro_output_aim, &mut o.gyro_scope, gyro_current, gyro_now,
                        );
                        if !connected { vstate = Default::default(); }
                        if gyro_revoked {
                            o.aim.retire_live();
                            o.gyro_mode_ticket = None;
                            if connected && !revoked { vstate = base; }
                        }
                        let projected = !revoked && !gyro_revoked && vstate != base;
                        // Revalidate proof at the actual output boundary. Dropping
                        // this pad's synthetic bits does not clear its physical
                        // buttons or another pad's state or receipts.
                        let r5_live=allowed && rear_sample_valid && !revoked && unsafe{(sdl.connected)(o.gp)}
                            && !super::inspection::active() && game_id==crate::input_config::active_game_app_id()
                            && match &scoped{
                                ScopedActionSet::Ready(_,stamp)=>stamp.still_current(o.launcher_id,&device_id),
                                ScopedActionSet::Legacy=>sole_input,
                                ScopedActionSet::Unavailable=>false,
                            };
                        if !r5_live{
                            r5_mask=0;
                            o.r5=Default::default();
                            o.r5_scope=None;
                        }
                        // Never treat L4/R4/L5 or a same-bit collision as a legacy R5 receipt.
                        let new_r5_buttons=if r5_live { rear_frame.exclusive_r5() & !vstate.buttons } else { 0 };
                        vstate.buttons|=r5_mask;
                        let mut witness_base=physical_base; witness_base.buttons|=r5_mask|touch_fallback;menu.input.apply(&mut witness_base);
                        // Kernel write receipt is distinct from native game consumption.
                        let introduced = o.last_action_vpad_buttons
                            .filter(|_| !revoked && !flush_neutral && !super::inspection::active())
                            .is_some_and(|previous| (vstate.buttons & new_r5_buttons & !previous) != 0);
                        if flush_neutral { vstate = Default::default(); }
                        // Treat feedback transport loss as a link failure even if
                        // this unchanged input sample was deduplicated. No stale
                        // feedback, receipt or scope can survive that result.
                        o.vpad_link.game_scope(game_id,native_settings_before);
                        let game_allowed = allowed && !revoked && connected && game_id == crate::input_config::active_game_app_id()
                            && game_enabled && game_config.test_motors(true) != (0,0);
                        let withdraw = o.vpad_link.prepare_game_poll(game_epoch,game_allowed);
                        let (written, feedback) = match vp.update_written(vstate) {
                            Ok(did_write) => match if flush_neutral { Ok(None) } else { vp.poll_game_feedback(withdraw,game_allowed) } {
                                Ok(feedback) => (Ok(did_write), feedback),
                                Err(err) => (Err(err), None),
                            },
                            Err(err) => (Err(err), None),
                        };
                        o.last_action_vpad_buttons = written.as_ref().ok().map(|_| vstate.buttons);
                        if let Ok(did_write) = &written {
                            if odin_right && allowed && connected && gyro_current && !revoked && !gyro_revoked
                                && let (Some(t),Some(stamp),Some(settings))=(target.as_ref(),report,native_settings_before)
                                && super::odin_gyro::analog_consumer::native_settings_match(settings,crate::input_config::native_gyro_read_revision(game_id))
                                && scope_guard.native_read_gate.as_ref().is_some_and(|g|g.epoch==t.epoch && (g.current)())
                                && scoped_gyro.as_ref().is_none_or(|r|r.still_current()) {
                                let physical=[base.rx,base.ry];
                                scope_guard.native_right=Some(super::NativeRightSample{epoch:t.epoch,device:o.launcher_id,settings,
                                    physical,axes:if physical==[0,0] && allow_right {[vstate.rx,vstate.ry]}else{physical},
                                    at:stamp.received_at,
                                    layer_current:scoped_gyro.as_ref().and_then(|r|r.native_gyro_layer_witness())});
                            }
                            if target.is_some() && projected && *did_write {
                                scope_guard.ack_virtual();
                            }
                            let samples = super::gyro_relative_samples(&gyro_events, sdl_gyro_selected,
                                o.id, bound_imu.map_or(&[][..], |m| m.fresh.as_slice()), clock);
                            // The pad write may have taken time; recheck the
                            // exact scoped mode again at relative enqueue.
                            let gyro_now = Instant::now();
                            let relative_current = !gyro_revoked
                                && super::gyro_write_boundary_current(
                                    unsafe { (sdl.connected)(o.gp) }, super::inspection::active(),
                                    game_id == crate::input_config::active_game_app_id(),
                                    scoped_gyro.as_ref().is_none_or(|r| r.still_current()),
                                ) && report.is_none_or(|stamp| stamp.is_fresh_at(gyro_now));
                            // The legacy fallback can still publish this pad's endpoint
                            // without a scoped row; do not retain that endpoint on stale proof.
                            let owns_gyro_boundary = target.is_some() || scoped_gyro.is_some()
                                || scope_guard.endpoint.as_ref().is_some_and(|(e, _)| e.device_generation == o.launcher_id);
                            let relative_revoked = owns_gyro_boundary && scope_guard.revoke_aim_if_stale(
                                &mut o.gyro_output_aim, &mut o.gyro_scope, relative_current, gyro_now,
                            );
                            if relative_revoked {
                                o.aim.retire_live();
                                o.gyro_mode_ticket = None;
                            }
                            if !scope_guard.drive_relative(&mut o.gyro_output_aim, target.as_ref(),
                                gyro_live && relative_current && !relative_revoked, trigger, samples,
                                scoped_gyro.as_ref().and_then(|r| r.native_gyro_layer_witness())) {
                                o.gyro_scope = None;
                            }
                        } else {
                            // Failure retires only this endpoint/grant, never a
                            // different physical pad's independently-owned state.
                            if scope_guard.endpoint.as_ref().is_some_and(|(e, _)| e.device_generation == o.launcher_id) {
                                scope_guard.endpoint = None;
                            }
                            if scope_guard.target.as_ref().is_some_and(|t| t.device == o.launcher_id) {
                                scope_guard.clear();
                            }
                            o.gyro_output_aim.retire_live();
                            o.gyro_scope = None;
                            o.gyro_mode_ticket = None;
                            if let Err(err) = &written {
                                tracing::warn!("controllers: virtual pad link failed for {} ({err}); retiring before retry", o.name);
                            }
                            link_failed = true;
                        }
                        drop(scope_guard);
                        if !r5_live || written.is_err() || link_failed{
                            crate::input_config::retire_scoped_r5_device(o.launcher_id);
                            r5_mask=0;
                            o.r5=Default::default();
                            o.r5_scope=None;
                        }
                        // C13's synchronous revocation must never run under
                        // the gyro/foreground write guard. Recheck the same
                        // route and actual output result after that guard.
                        let route_current=!revoked && written.is_ok() && !link_failed
                            && native_route.is_some_and(|r|r.still_current())
                            && unsafe{(sdl.connected)(o.gp)} && !super::inspection::active();
                        let receipt_route_live=o.native_receipt_owner.reconcile_after_write(&device_id,
                            route_current,revoked,written.is_ok(),!link_failed,
                            crate::input_config::revoke_native_source_receipts);
                        if receipt_route_live {
                            if o.native_source_gate.reset_receipts {
                                crate::input_config::revoke_native_source_receipts(&device_id);
                            }
                            if let Some(route)=native_route.as_ref() {
                                if !projected && matches!(written,Ok(true)) {
                                    // A simultaneous gyro transition is not evidence for this binding.
                                    let edges=o.native_source_gate.introduced_targets(witness_base,vstate);
                                    route.receipt(super::NativeSource::all().zip(edges)
                                        .filter_map(|(source,target)| target.map(|target|(source,target))));
                                }
                                o.native_source_gate.previous=written.as_ref().ok().map(|_|vstate);
                            }
                        }else{
                            o.native_source_gate=Default::default();
                        }
                        if r5_live && introduced && matches!(written, Ok(true))
                            && let ScopedActionSet::Ready(_, stamp) = &scoped {
                            stamp.record_kernel_write(o.launcher_id, &device_id);
                        }
                        if link_failed || !allowed || revoked || !connected
                            || game_id != crate::input_config::active_game_app_id() {
                            o.vpad_link.stop_rumble();
                        } else {
                            if let Some((ticket,(low,high),fresh)) = o.vpad_link.observe_game(feedback,game_epoch,
                                |(lo,hi)| super::scale_rumble_motors(game_config,game_enabled,lo,hi)) {
                                motor_requests.push((o.launcher_id,low,high,30_000,None,
                                    o.vpad_link.feedback_lease(),Some((ticket,fresh))));
                            }
                        }
                    }
                    if link_failed {
                        drop(o.vpad.take());
                        o.vpad_link.failed(Instant::now());
                    }
                    if o.vpad.is_some() {
                        o.vpad_link.healthy();
                        action_devices.push((o.launcher_id, device_id.clone(), None));
                    } else {
                        crate::input_config::retire_scoped_r5_device(o.launcher_id);
                        o.r5=Default::default();
                        o.r5_scope=None;
                        o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                        o.native_source_gate=Default::default();
                        o.native_axis_gate.revoke();o.native_touch_gate.revoke();
                        o.native_dpad_gate.revoke();
                        o.last_action_vpad_buttons = None;
                        super::revoke_gyro_device(o.launcher_id);
                        o.gyro_scope = None;
                        o.gyro_output_aim.retire_live();
                    }
                } else {
                    crate::input_config::retire_scoped_r5_device(o.launcher_id);
                    o.r5=Default::default();
                    o.r5_scope=None;
                    o.native_receipt_owner.retire(crate::input_config::revoke_native_source_receipts);
                    o.native_source_gate=Default::default();
                    o.native_axis_gate.revoke();o.native_touch_gate.revoke();
                    o.native_dpad_gate.revoke();
                    o.last_action_vpad_buttons = None;
                    o.vpad_link.disabled();
                    if let Some(mut vp) = o.vpad.take() {
                        let _ = vp.flush_neutral();
                        super::revoke_gyro_device(o.launcher_id);
                        o.gyro_scope = None;
                        o.gyro_output_aim.retire_live();
                    }
                    if want_relative_companion {
                        // Keep InputPlumber's existing gamepad untouched. Only the same
                        // compositor-authorized relative sink may output AsMouse motion.
                        let mut scope_guard = super::gyro_output_state()
                            .lock().unwrap_or_else(|e| e.into_inner());
                        let ready = sole_input && !flush_neutral && !super::inspection::active()
                            && game_id == crate::input_config::active_game_app_id()
                            && rate.is_some() && clock.is_some() && !gyro_mode_changed
                            && scoped_gyro.as_ref().is_none_or(|r|r.still_current());
                        let (target, current_scope) = scope_guard.prepare_aim_scope(
                            &mut o.gyro_output_aim, &mut o.gyro_scope, game_id, o.launcher_id,
                            gyro_endpoint_id.as_ref(), ready, clock, fresh, gyro_config, trigger,
                        );
                        // A fresh lease anchor may register the activation edge,
                        // but may not project or enqueue that same input batch.
                        let gyro_live = o.gyro_output_aim.admit_scoped_live(
                            o.gyro_scope.is_some(), current_scope, fresh, trigger,
                        );
                        let samples = super::gyro_relative_samples(&gyro_events, sdl_gyro_selected,
                            o.id, bound_imu.map_or(&[][..], |m| m.fresh.as_slice()), clock);
                        let gyro_now = Instant::now();
                        let gyro_current = super::gyro_write_boundary_current(
                            unsafe { (sdl.connected)(o.gp) }, super::inspection::active(),
                            game_id == crate::input_config::active_game_app_id(),
                            scoped_gyro.as_ref().is_none_or(|r| r.still_current()),
                        ) && report.is_none_or(|stamp| stamp.is_fresh_at(gyro_now));
                        // The legacy fallback can still publish this pad's endpoint
                        // without a scoped row; do not retain that endpoint on stale proof.
                        let owns_gyro_boundary = target.is_some() || scoped_gyro.is_some()
                            || scope_guard.endpoint.as_ref().is_some_and(|(e, _)| e.device_generation == o.launcher_id);
                        let gyro_revoked = owns_gyro_boundary && scope_guard.revoke_aim_if_stale(
                            &mut o.gyro_output_aim, &mut o.gyro_scope, gyro_current, gyro_now,
                        );
                        if gyro_revoked {
                            o.aim.retire_live();
                            o.gyro_mode_ticket = None;
                        }
                        if !scope_guard.drive_relative(&mut o.gyro_output_aim, target.as_ref(),
                            gyro_live && gyro_current && !gyro_revoked, trigger, samples,
                            scoped_gyro.as_ref().and_then(|r| r.native_gyro_layer_witness())) {
                            o.gyro_scope = None;
                        }
                    } else {
                        super::revoke_gyro_device(o.launcher_id);
                        o.gyro_scope = None;
                        o.gyro_output_aim.retire_live();
                    }
                }


                if ui_on {
                    let (accel, gyro, has_m) = if sdl_gyro_selected {
                        sdl_report.map_or(([0.0; 3], [0.0; 3], false), |motion| {
                            // Acceleration is optional; the admitted timed gyro determines has_motion.
                            (motion.acceleration.unwrap_or_default(), motion.rate_deg_s, true)
                        })
                    } else {
                        bound_imu.filter(|_| !flush_neutral)
                            .map_or(([0.; 3], [0.; 3], false), |m| (m.accel, m.rate_deg_s, true))
                    };
                    let mut live = build_live_input_runtime_with_deadzone(
                        buttons,
                        misc,
                        touchpad,
                        paddles,
                        lx_f,
                        ly_f,
                        rx_f,
                        ry_f,
                        lt_f,
                        rt_f,
                        accel,
                        gyro,
                        has_m,
                        &pad_cal,
                        &ergo,
                        gyro_bias,
                        game_cfg.as_ref(),
                        (game_deadzone,game_trigger_curve),
                        paddle_mapping,
                    );
                    super::apply_gyro_to_pad(gyro_output, &mut live);
                    live.pad_test.axes = observed_axes;
                    if test_instance.is_some() && native_endpoint.is_some() {
                        live.pad_test.observe_pair(native_touch_caps, &native_touch_physical);
                    }
                    live.set_raw_gyro_report(report.filter(|_| !flush_neutral));
                    live.gyro = live.gyro.map(f32::to_radians); // preserve existing SDL display/inspection units
                    live.buttons |= r5_mask;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        live.transport_origin = o.transport_origin.observation();
                        live.sdl_odin_source = odin_source.observation(o.id, o.launcher_id);
                        // The virtual Deck target alone does not prove physical controls.
                        // Signed Odin source or a positively observed physical USB/BT pad only.
                        let physical = super::local_button_origin(live.sdl_odin_source.as_ref(), live.transport_origin);
                        if physical.is_none() { o.local_buttons.retire(); }
                        else {
                        let gp = o.gp;
                        let instance = o.id;
                        live.local_buttons = o.local_buttons.sample(&gyro_endpoint_id, o.launcher_id,
                            Instant::now(), || {
                                let get_id = sdl.gamepad_id?;
                                let has = sdl.has_button?;
                                let live_id = || unsafe { (sdl.connected)(gp).then(|| get_id(gp)) };
                                super::sdl_mapping::fenced_button_read(instance, live_id, || {
                                    // Query the opened object, not the ID lookup/launch cache.
                                    let line = sdl_dyn::mapping_for_gamepad(sdl, gp)?;
                                    let rows = super::sdl_mapping::opened_button_rows(&line, |i| unsafe {has(gp,i)});
                                    // Reject a remap concurrent with per-button capability checks.
                                    (sdl_dyn::mapping_for_gamepad(sdl, gp)?.as_str() == line.as_str()).then_some(rows)
                                })
                            });
                        }
                    }
                    ui_list.push(DetectedController {
                        id: gyro_endpoint_id,
                        name: o.name.clone(),
                        family: o.family,
                        vendor_id: o.vendor,
                        product_id: o.product,
                        connection: conn,
                        slot,
                        battery_percent: batt,
                        backend: "SDL3",
                        has_rumble: o.has_rumble || (pair.bound_primary(o.kernel_input.as_deref()) && (companion_rumble || pair.aux.motor.is_some())),
                        has_gyro: (o.has_gyro && sdl_generation.is_some())
                            || (!sdl_gyro_selected && bound_imu.is_some()),
                        live,
                    });
                }
                true
            });
            super::publish_action_input_devices(action_devices);
            let native_publication=super::publish_native_endpoints(native_devices);
            super::publish_native_touch_endpoints(native_publication,native_touch_devices);
            super::publish_native_trigger_endpoints(native_publication,native_trigger_devices);
            super::publish_native_gyro_endpoints(gyro_devices);
            // Dispatch after retiring disconnected handles. Never send to a same-model
            // replacement or a purported companion that wasn't verified with this composite.
            release_linux_motors(&pads, &pair, sdl, false);
            let rumble_dispatched = !motor_requests.is_empty();
            for (id, low, high, ms, stamp, vpad_feedback, game) in motor_requests {
                if vpad_feedback.as_ref().is_some_and(|lease|lease.strong_count()==0) { continue; }
                let Some(origin) = pads.iter().find(|p| p.launcher_id == id && unsafe { (sdl.connected)(p.gp) }) else {
                    super::record_pulse(stamp, false);
                    continue;
                };
                let endpoint = origin.scoped_id(&pair);
                let source = match stamp {
                    Some(stamp) => super::pulse_source_for(endpoint.as_ref(), stamp),
                    None => game.and_then(|(ticket,_)| (origin.vpad_link.game_motors(ticket) == Some((low,high)))
                        .then_some(super::haptics::MotorSource::Game { origin:id,ticket })) ,
                };
                let Some(source) = source else {
                    super::record_pulse(stamp, false);
                    continue;
                };
                let target = if pair.is_primary(origin.kernel_input.as_deref()) {
                    pads.iter().find(|p| pair.is_companion(p.kernel_input.as_deref()) && p.has_rumble)
                } else { None }.unwrap_or(origin);
                let admission = if let Some((ticket,_)) = game {
                    let (Some((epoch,raw)),Some(signal)) = (origin.vpad_link.game_evidence(ticket),origin.vpad_link.owner_signal())
                        else { continue };
                    Some(GameAdmission { source, key:origin.cal_key.clone(), epoch, raw, signal })
                } else { None };
                match super::write_sdl_motor_checked(&target.motor_owner,sdl,target.gp,source,low,high,ms,
                    game.is_some_and(|(_,fresh)| !fresh), admission.as_ref().map(|g| g.signal.clone()),
                    || admission.as_ref().is_none_or(|g| g.current((low,high)))) {
                    super::haptics::MotorWrite::Accepted(_) => super::record_pulse(stamp, true),
                    // Ownership denial is not a driver failure; a fallback
                    // must not bypass an active game/UI/other pulse owner.
                    super::haptics::MotorWrite::Blocked => super::record_pulse(stamp, false),
                    super::haptics::MotorWrite::Rejected => {
                        let owner = Some(target.motor_owner.clone());
                        if stamp.is_some() && pair.bound_primary(origin.kernel_input.as_deref())
                            && let Some((path, kernel)) = &pair.aux.motor {
                            bounded_evdev_pulse(path.clone(), kernel.clone(), low, high, stamp, vpad_feedback, owner, None);
                        } else {
                            evdev_rumble_fallback(target.kernel_input.as_deref(), target.vendor, target.product,
                                low, high, stamp, vpad_feedback, owner, admission);
                        }
                    }
                }
            }
            for (_, stamp) in rumble_targets { super::record_pulse(Some(stamp), false); }
            super::update_haptic_scope(haptic_targets);
            let dispatched_haptic = super::dispatch_ui_haptic(|id, playback| {
                let Some(pad) = pads.iter().find(|pad| !pair.defer_input(pad.kernel_input.as_deref())
                    && pad.scoped_id(&pair) == id
                    && unsafe { (sdl.connected)(pad.gp) }) else { return false; };
                if !playback.current() { return false; }
                if super::submit_sdl_ui(&pad.motor_owner, sdl, pad.gp, playback) { return true; }
                pad.kernel_input.as_deref().is_some_and(|kernel|
                    other_hidraw_motor(&pad.motor_owner, kernel, playback))
            });
            release_linux_motors(&pads, &pair, sdl, true);
            if summary_dirty {
                summary_dirty = false;
                let ids = super::wake_inventory(pads.iter()
                    .filter(|o| !pair.defer_input(o.kernel_input.as_deref()))
                    .map(|o| (o.conn_id.as_str(), o.vendor, o.product,
                        o.wake_transport.with_builtin(pair.bound_primary(o.kernel_input.as_deref())))));
                super::publish_wake_identities(ids);
                let summary = build_sdl_linux_summary(&pads, &cfg.families, &pair);
                publish_summary_if_changed(&mut last_summary, summary);
            }
            let now = Instant::now();
            let input_activity = pads.iter().filter(|pad| pad.idle.is_recent(now,
                Duration::from_millis(super::SDL_ACTIVE_HOLD_MS))).filter_map(|pad| pad.idle.last_input()).max();
            let frame_changed = emit_launcher_frame(
                &mut last_launcher,
                wake_launcher.frame(launcher_pads, flush_neutral),
            );
            if frame_changed || dispatched_haptic || rumble_dispatched {
                last_activity = Some(now);
            }
            if ui_on {
                super::publish_pad_snapshot(DetectionSnapshot {
                    backend: "SDL3",
                    controllers: ui_list,
                    note: pair.note(),
                });
            }
            let interval = adaptive_sdl_interval_ms(virtual_on, pads.is_empty(),
                last_activity.max(input_activity), now);
            if !FORCE_RESCAN.load(Ordering::Acquire)
                && !SOFT_REPROBE.load(Ordering::Acquire)
                && !FLUSH_NEUTRAL.load(Ordering::Acquire)
            {
                if let Some(uev) = &uevent {
                    if uev.wait_or_sleep(interval) {
                        deck_uhid.select(None);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        gyro_monitor.reset();
                        scanned = None;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(interval));
                }
            }
        }
    }

    // -------------------------------------------------------- Linux sysfs / evdev / js fallback

    #[derive(Debug, Clone)]
    pub(super) struct SysfsPad {
        pub id: String,
        pub name: String,
        pub family: ControllerFamily,
        pub vendor_id: u16,
        pub product_id: u16,
        pub connection: ConnectionKind,
        kernel_path: Option<PathBuf>,
        launcher_id: u32,
        pub event_node: Option<PathBuf>,
        pub js_node: Option<PathBuf>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        transport_origin: super::transport_origin::Binding,
    }

    /// Check if a bit in Linux `/sys/class/input/*/device/capabilities/key` is set.
    /// Words are hex `usize` values listed most-significant word first.
    pub(super) fn has_cap_bit(caps: &str, bit: usize) -> bool {
        let bits_per_word = usize::BITS as usize;
        let words: Vec<&str> = caps.split_whitespace().collect();
        let word_from_lsb = bit / bits_per_word;
        if word_from_lsb >= words.len() {
            return false;
        }
        let idx = words.len() - 1 - word_from_lsb;
        usize::from_str_radix(words[idx], 16).is_ok_and(|w| (w >> (bit % bits_per_word)) & 1 != 0)
    }

    pub(super) fn is_gamepad_caps(key_caps: &str, props: &str) -> bool {
        // Skip dedicated accelerometer/IMU nodes (`INPUT_PROP_ACCELEROMETER = 6`).
        if has_cap_bit(props, 6) {
            return false;
        }
        // BTN_JOYSTICK (0x120..=0x12f) or BTN_GAMEPAD (0x130..=0x13e).
        (0x120usize..=0x13e).any(|b| has_cap_bit(key_caps, b))
    }

    fn read_hex_u16(path: &Path) -> u16 {
        std::fs::read_to_string(path).ok().and_then(|s| u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()).unwrap_or(0)
    }

    fn is_aurora_virtual_phys(phys: &str) -> bool {
        phys.trim().starts_with("aurora-vpad/")
    }

    fn is_aurora_virtual_event_node(dev_path: &str) -> bool {
        let Some(fname) = Path::new(dev_path).file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let phys_path = Path::new("/sys/class/input").join(fname).join("device/phys");
        std::fs::read_to_string(phys_path).is_ok_and(|p| is_aurora_virtual_phys(&p))
    }

    pub(super) fn discover_sysfs_pads(sys_class_input: &Path, dev_input: &Path) -> Vec<SysfsPad> {
        try_discover_sysfs_pads(sys_class_input, dev_input).unwrap_or_default()
    }

    fn try_discover_sysfs_pads(sys_class_input: &Path, dev_input: &Path) -> std::io::Result<Vec<SysfsPad>> {
        let rd = std::fs::read_dir(sys_class_input)?;
        let mut js_by_dev: HashMap<PathBuf, PathBuf> = HashMap::new();
        let mut events: Vec<(String, PathBuf)> = Vec::new();
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            if fname.starts_with("js") && fname[2..].bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(dev) = std::fs::canonicalize(path.join("device")) {
                    js_by_dev.insert(dev, dev_input.join(&fname));
                }
            } else if fname.starts_with("event") && fname[5..].bytes().all(|b| b.is_ascii_digit()) {
                events.push((fname, path));
            }
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));

        let mut out = Vec::new();
        for (fname, path) in events {
            let dev_dir = path.join("device");
            if std::fs::read_to_string(dev_dir.join("phys")).is_ok_and(|p| is_aurora_virtual_phys(&p)) {
                continue;
            }
            let key_caps = std::fs::read_to_string(dev_dir.join("capabilities/key")).unwrap_or_default();
            let props = std::fs::read_to_string(dev_dir.join("properties")).unwrap_or_default();
            if !is_gamepad_caps(&key_caps, &props) {
                continue;
            }
            let name = std::fs::read_to_string(dev_dir.join("name")).map(|s| s.trim().to_string()).unwrap_or_else(|_| fname.clone());
            if cfg!(all(target_os = "linux", target_arch = "aarch64")) && name == "gpio-keys-paddles"
                && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
                && std::fs::canonicalize(&dev_dir).ok().is_some_and(|d| d.starts_with("/sys/devices/platform")) {
                continue; // two GPIO keys are not a player slot
            }
            let vendor_id = read_hex_u16(&dev_dir.join("id/vendor"));
            let product_id = read_hex_u16(&dev_dir.join("id/product"));
            let bustype = read_hex_u16(&dev_dir.join("id/bustype"));
            let connection = match bustype {
                0x0005 => ConnectionKind::Wireless,
                0x0003 => ConnectionKind::Wired,
                _ => ConnectionKind::Unknown,
            };
            let canon = std::fs::canonicalize(&dev_dir).ok();
            let js_node = canon.as_ref().and_then(|c| js_by_dev.get(c).cloned());
            let ev_path = dev_input.join(&fname);
            let family = ControllerFamily::classify(0, vendor_id, &name);
            out.push(SysfsPad {
                id: format!("linux-{fname}"),
                name,
                family,
                vendor_id,
                product_id,
                connection,
                kernel_path: canon,
                launcher_id: 0,
                event_node: Some(ev_path),
                js_node,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                transport_origin: Default::default(),
            });
        }
        Ok(out)
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InputEvent {
        time: libc::timeval,
        kind: u16,
        code: u16,
        value: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JsEvent {
        time: u32,
        value: i16,
        kind: u8,
        number: u8,
    }

    #[derive(Default)]
    pub(super) struct RawLinuxState {
        pub(super) buttons: u16,
        pub(super) misc: bool,
        pub(super) paddles: [bool; 4],
        pub(super) lx: f32,
        pub(super) ly: f32,
        pub(super) rx: f32,
        pub(super) ry: f32,
        pub(super) lt: f32,
        pub(super) rt: f32,
        hat_x: i32,
        hat_y: i32,
        pub(super) touchpads: [super::TouchpadFinger; 2],
    }

    pub(super) fn is_steam_deck_evdev(vendor_id: u16, product_id: u16, name: &str) -> bool {
        vendor_id == 0x28de && (product_id == 0x1205 || name.to_ascii_lowercase().contains("steam deck"))
    }

    enum OpenNode {
        Evdev { file: File, bounds: HashMap<u16, (i32, i32)>, raw: RawLinuxState, is_deck: bool },
        Js { file: File, raw: RawLinuxState },
        MetadataOnly,
    }

    fn query_abs_bounds(fd: i32) -> HashMap<u16, (i32, i32)> {
        let mut map = HashMap::new();
        for code in [0u16, 1, 2, 3, 4, 5, 16, 17, 18, 19, 20, 21] {
            let mut info = [0i32; 6];
            let req = ((2u32 << 30) | (24u32 << 16) | ((b'E' as u32) << 8) | (0x40 + code as u32)) as libc::Ioctl;
            if unsafe { libc::ioctl(fd, req, info.as_mut_ptr()) } >= 0 {
                map.insert(code, (info[1], info[2]));
            }
        }
        map
    }

    fn norm_axis(val: i32, min: i32, max: i32) -> f32 {
        if max <= min {
            return 0.0;
        }
        let span = (max - min) as f32;
        (((val - min) as f32 / span) * 2.0 - 1.0).clamp(-1.0, 1.0)
    }

    fn norm_trigger(val: i32, min: i32, max: i32) -> f32 {
        if max <= min {
            return 0.0;
        }
        ((val - min) as f32 / (max - min) as f32).clamp(0.0, 1.0)
    }

    fn set_bit(buttons: &mut u16, bit: u16, down: bool) {
        if down {
            *buttons |= bit;
        } else {
            *buttons &= !bit;
        }
    }

    fn open_node(p: &SysfsPad) -> OpenNode {
        if let Some(ev) = &p.event_node
            && let Ok(f) = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(ev)
        {
            let bounds = query_abs_bounds(f.as_raw_fd());
            let is_deck = is_steam_deck_evdev(p.vendor_id, p.product_id, &p.name);
            return OpenNode::Evdev { file: f, bounds, raw: RawLinuxState::default(), is_deck };
        }
        if let Some(js) = &p.js_node
            && let Ok(f) = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(js)
        {
            return OpenNode::Js { file: f, raw: RawLinuxState::default() };
        }
        OpenNode::MetadataOnly
    }

    pub(super) fn apply_evdev_event(
        bounds: &HashMap<u16, (i32, i32)>,
        raw: &mut RawLinuxState,
        is_deck: bool,
        kind: u16,
        code: u16,
        value: i32,
    ) {
        match kind {
            0x01 => {
                let down = value != 0;
                match code {
                    0x100 => raw.misc = down,                           // BTN_MISC (Deck Quick Access `⋯`)
                    0x121 if is_deck => raw.touchpads[0].click = down,  // BTN_THUMB (Deck left pad click)
                    0x122 if is_deck => raw.touchpads[1].click = down,  // BTN_THUMB2 (Deck right pad click)
                    0x126 if is_deck => raw.touchpads[0].down = down,   // BTN_BASE (Deck left pad touch)
                    0x127 if is_deck => raw.touchpads[1].down = down,   // BTN_BASE2 (Deck right pad touch)
                    // Linux BTN_GRIP{R,L,R2,L2}; never alias face buttons on generic pads.
                    0x225 if is_deck => raw.paddles[0] = down,
                    0x224 if is_deck => raw.paddles[1] = down,
                    0x227 if is_deck => raw.paddles[2] = down,
                    0x226 if is_deck => raw.paddles[3] = down,
                    0x130 => set_bit(&mut raw.buttons, 0x1000, down),   // BTN_SOUTH
                    0x131 => set_bit(&mut raw.buttons, 0x2000, down),   // BTN_EAST
                    0x134 => set_bit(&mut raw.buttons, 0x4000, down),   // BTN_WEST (X)
                    0x133 => set_bit(&mut raw.buttons, 0x8000, down),   // BTN_NORTH (Y)
                    0x136 => set_bit(&mut raw.buttons, 0x0100, down),   // BTN_TL
                    0x137 => set_bit(&mut raw.buttons, 0x0200, down),   // BTN_TR
                    0x13a => set_bit(&mut raw.buttons, 0x0020, down),   // BTN_SELECT
                    0x13b => set_bit(&mut raw.buttons, 0x0010, down),   // BTN_START
                    0x13c => set_bit(&mut raw.buttons, super::shm::GUIDE, down), // BTN_MODE
                    0x13d => set_bit(&mut raw.buttons, 0x0040, down),   // BTN_THUMBL
                    0x13e => set_bit(&mut raw.buttons, 0x0080, down),   // BTN_THUMBR
                    0x220 => set_bit(&mut raw.buttons, 0x0001, down),   // DPAD_UP
                    0x221 => set_bit(&mut raw.buttons, 0x0002, down),   // DPAD_DOWN
                    0x222 => set_bit(&mut raw.buttons, 0x0004, down),   // DPAD_LEFT
                    0x223 => set_bit(&mut raw.buttons, 0x0008, down),   // DPAD_RIGHT
                    0x138 => raw.lt = if down { 1.0 } else { 0.0 },     // BTN_TL2
                    0x139 => raw.rt = if down { 1.0 } else { 0.0 },     // BTN_TR2
                    _ => {}
                }
            }
            0x03 => {
                let (min, max) = bounds.get(&code).copied().unwrap_or((-32768, 32767));
                match code {
                    0x00 => raw.lx = norm_axis(value, min, max),
                    0x01 => raw.ly = -norm_axis(value, min, max),
                    0x03 => raw.rx = norm_axis(value, min, max),
                    0x04 => raw.ry = -norm_axis(value, min, max),
                    0x02 if !is_deck => raw.lt = norm_trigger(value, if min < 0 { 0 } else { min }, max),
                    0x05 if !is_deck => raw.rt = norm_trigger(value, if min < 0 { 0 } else { min }, max),
                    // Linux `hid-steam` maps Deck RT to ABS_HAT2X (0x14) and LT to ABS_HAT2Y (0x15),
                    // and puts Left/Right Trackpad axes on ABS_HAT0X/Y (0x10/0x11) and ABS_HAT1X/Y (0x12/0x13).
                    0x14 if is_deck => raw.rt = norm_trigger(value, if min < 0 { 0 } else { min }, max),
                    0x15 if is_deck => raw.lt = norm_trigger(value, if min < 0 { 0 } else { min }, max),
                    0x10 if is_deck => raw.touchpads[0].x = norm_trigger(value, min, max),
                    0x11 if is_deck => raw.touchpads[0].y = norm_trigger(value, min, max),
                    0x12 if is_deck => raw.touchpads[1].x = norm_trigger(value, min, max),
                    0x13 if is_deck => raw.touchpads[1].y = norm_trigger(value, min, max),
                    0x10 => {
                        raw.hat_x = value;
                        set_bit(&mut raw.buttons, 0x0004, value < 0);
                        set_bit(&mut raw.buttons, 0x0008, value > 0);
                    }
                    0x11 => {
                        raw.hat_y = value;
                        set_bit(&mut raw.buttons, 0x0001, value < 0);
                        set_bit(&mut raw.buttons, 0x0002, value > 0);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // A drained nonblocking queue is still connected. EOF, an incomplete
    // record or a lost device must retire the old state before publishing.
    fn input_batch(reader: &mut impl Read, buf: &mut [u8], size: usize) -> std::io::Result<usize> {
        use std::io::ErrorKind;
        match reader.read(buf) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) if n % size != 0 => Err(ErrorKind::InvalidData.into()),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(0),
            result => result,
        }
    }

    #[test]
    fn fallback_read_distinguishes_idle_from_lost_input() {
        use std::io::{Error, ErrorKind, Result};
        struct Failed(ErrorKind);
        impl Read for Failed {
            fn read(&mut self, _: &mut [u8]) -> Result<usize> {
                Err(Error::from(self.0))
            }
        }
        let mut buf = [0_u8; 16];
        for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
            assert_eq!(input_batch(&mut Failed(kind), &mut buf, 8).unwrap(), 0);
        }
        assert!(input_batch(&mut Failed(ErrorKind::BrokenPipe), &mut buf, 8).is_err());
        assert!(input_batch(&mut &[][..], &mut buf, 8).is_err());
        assert!(input_batch(&mut &[1_u8; 9][..], &mut buf, 8).is_err());
        assert_eq!(input_batch(&mut &[1_u8; 16][..], &mut buf, 8).unwrap(), 16);
    }

    /// Recover full button + axis state after `SYN_DROPPED` via `EVIOCGKEY` and `EVIOCGABS`
    /// so transient kernel queue overflows across suspend/resume never drop a live evdev node.
    fn resync_evdev_state(
        fd: libc::c_int,
        bounds: &HashMap<u16, (i32, i32)>,
        raw: &mut RawLinuxState,
        is_deck: bool,
    ) -> bool {
        let mut key_bits = [0u8; 96]; // Covers KEY_MAX (0x2ff = 767 bits).
        let key_req = ((2u32 << 30)
            | ((key_bits.len() as u32) << 16)
            | ((b'E' as u32) << 8)
            | 0x18) as libc::Ioctl;
        if unsafe { libc::ioctl(fd, key_req, key_bits.as_mut_ptr()) } < 0 {
            return false;
        }
        *raw = RawLinuxState::default();
        const KEY_CODES: &[u16] = &[
            0x100, 0x121, 0x122, 0x126, 0x127, 0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x138,
            0x139, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e, 0x220, 0x221, 0x222, 0x223, 0x224, 0x225, 0x226, 0x227,
        ];
        for &code in KEY_CODES {
            let idx = (code as usize) / 8;
            let bit = 1u8 << ((code as usize) % 8);
            if idx < key_bits.len() && (key_bits[idx] & bit) != 0 {
                apply_evdev_event(bounds, raw, is_deck, 0x01, code, 1);
            }
        }
        for &code in bounds.keys() {
            let mut info = [0i32; 6];
            let abs_req = ((2u32 << 30)
                | (24u32 << 16)
                | ((b'E' as u32) << 8)
                | (0x40 + code as u32)) as libc::Ioctl;
            if unsafe { libc::ioctl(fd, abs_req, info.as_mut_ptr()) } >= 0 {
                apply_evdev_event(bounds, raw, is_deck, 0x03, code, info[0]);
            }
        }
        true
    }

    fn poll_open_node(node: &mut OpenNode) -> std::io::Result<()> {
        match node {
            OpenNode::Evdev { file, bounds, raw, is_deck } => {
                let mut buf = [0u8; std::mem::size_of::<InputEvent>() * 16];
                let sz = std::mem::size_of::<InputEvent>();
                loop {
                    let n = input_batch(file, &mut buf, sz)?;
                    if n == 0 {
                        break;
                    }
                    for chunk in buf[..n].chunks_exact(sz) {
                        let ev = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<InputEvent>()) };
                        // SYN_DROPPED: resync full button/axis state via EVIOCGKEY/EVIOCGABS;
                        // only retire the node if the ioctl itself fails (dead fd).
                        if ev.kind == 0 && ev.code == 3 {
                            if !resync_evdev_state(file.as_raw_fd(), bounds, raw, *is_deck) {
                                return Err(std::io::ErrorKind::InvalidData.into());
                            }
                            continue;
                        }
                        apply_evdev_event(bounds, raw, *is_deck, ev.kind, ev.code, ev.value);
                    }
                }
            }
            OpenNode::Js { file, raw } => {
                let mut buf = [0u8; std::mem::size_of::<JsEvent>() * 16];
                let sz = std::mem::size_of::<JsEvent>();
                loop {
                    let n = input_batch(file, &mut buf, sz)?;
                    if n == 0 {
                        break;
                    }
                    for chunk in buf[..n].chunks_exact(sz) {
                        let ev = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<JsEvent>()) };
                        match ev.kind & !0x80 {
                            1 => {
                                let down = ev.value != 0;
                                match ev.number {
                                    0 => set_bit(&mut raw.buttons, 0x1000, down),
                                    1 => set_bit(&mut raw.buttons, 0x2000, down),
                                    2 => set_bit(&mut raw.buttons, 0x4000, down),
                                    3 => set_bit(&mut raw.buttons, 0x8000, down),
                                    4 => set_bit(&mut raw.buttons, 0x0100, down),
                                    5 => set_bit(&mut raw.buttons, 0x0200, down),
                                    6 => set_bit(&mut raw.buttons, 0x0020, down),
                                    7 => set_bit(&mut raw.buttons, 0x0010, down),
                                    8 => set_bit(&mut raw.buttons, super::shm::GUIDE, down),
                                    9 => set_bit(&mut raw.buttons, 0x0040, down),
                                    10 => set_bit(&mut raw.buttons, 0x0080, down),
                                    _ => {}
                                }
                            }
                            2 => {
                                let v = ev.value as f32 / 32767.0;
                                match ev.number {
                                    0 => raw.lx = v.clamp(-1.0, 1.0),
                                    1 => raw.ly = (-v).clamp(-1.0, 1.0),
                                    2 => raw.lt = ((v + 1.0) * 0.5).clamp(0.0, 1.0),
                                    3 => raw.rx = v.clamp(-1.0, 1.0),
                                    4 => raw.ry = (-v).clamp(-1.0, 1.0),
                                    5 => raw.rt = ((v + 1.0) * 0.5).clamp(0.0, 1.0),
                                    6 => {
                                        set_bit(&mut raw.buttons, 0x0004, ev.value < -16000);
                                        set_bit(&mut raw.buttons, 0x0008, ev.value > 16000);
                                    }
                                    7 => {
                                        set_bit(&mut raw.buttons, 0x0001, ev.value < -16000);
                                        set_bit(&mut raw.buttons, 0x0002, ev.value > 16000);
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            OpenNode::MetadataOnly => {}
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn other_hidraw_motor(owner: &super::haptics::MotorOwner, kernel: &Path,
        playback: super::HapticPlayback,
    ) -> bool {
        let (low, high, ms) = playback.motors;
        playback.current() && super::submit_hidraw_ui(owner, playback.side, playback.kind, (low, high), ms,
            |report| hidraw_haptic(kernel, report, playback))
    }

    #[cfg(target_os = "linux")]
    fn hidraw_haptic(kernel: &Path, report: &mut [u8; 65], playback: super::HapticPlayback) -> bool {
        let Ok(nodes) = std::fs::read_dir("/sys/class/hidraw") else { return false; };
        let mut target = None;
        for node in nodes.flatten().take(128) {
            let Ok(identity) = node.path().join("device").canonicalize() else { continue; };
            if !kernel.starts_with(&identity) { continue; }
            let Ok(info) = std::fs::read_to_string(identity.join("uevent")) else { continue; };
            if !info.lines().filter_map(|line| line.strip_prefix("HID_ID=")).any(|id| {
                matches!(id.split_once(':').map(|(_, ids)| ids), Some("000028DE:00001205" | "000028DE:00001206"))
            }) {
                continue;
            }
            if target.is_some() { return false; }
            target = Some((node.path().join("device"), node.file_name(), identity));
        }
        let Some((sysfs, name, identity)) = target else { return false; };
        let Ok(fd) = File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK)
            .open(Path::new("/dev").join(name)) else { return false; };
        if sysfs.canonicalize().ok().as_ref() != Some(&identity) { return false; }
        let request = libc::_IOWR::<[u8; 65]>(u32::from(b'H'), 6);
        playback.submit_if_current(|| unsafe {
            libc::ioctl(fd.as_raw_fd(), request, report.as_mut_ptr()) >= 0
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn refresh_native_origin(pad: &mut SysfsPad, node: &OpenNode, opened: bool) {
        // JS fallback and metadata-only records do not own a confirmed event
        // descriptor. Do not borrow their sibling event node's provenance.
        let (Some(path), Some(kernel), OpenNode::Evdev { file, .. }) =
            (pad.event_node.as_deref(), pad.kernel_path.as_deref(), node)
        else { pad.transport_origin.retire(); return; };
        // The existing open fd's metadata must agree with the enumerated
        // node, not merely a reused /dev/input/eventN filename.
        if opened {
            pad.transport_origin = super::transport_origin::Binding::opened(
                path, Some(kernel), Some(file), Instant::now());
        } else {
            pad.transport_origin.refresh(path, Some(kernel), Some(file), Instant::now());
        }
    }

    /// A slot is presentation order, not identity. Devices shift slots when a
    /// lower-index pad is unplugged and the kernel can reuse eventN after a
    /// reconnect. Preserve the reader and its edge/repeat state only while the
    /// same sysfs input device is still present.
    fn reconcile_nodes(
        nodes: &mut Vec<(SysfsPad, OpenNode)>,
        found: Vec<SysfsPad>,
        serial: &mut u32,
        force: bool,
    ) {
        let mut next = Vec::with_capacity(found.len());
        for mut pad in found {
            let old = nodes.iter().position(|(existing, _)| {
                existing.id == pad.id
                    && existing.kernel_path == pad.kernel_path
                    && existing.vendor_id == pad.vendor_id
                    && existing.product_id == pad.product_id
                    && existing.name == pad.name
            });
            if let Some(pos) = old {
                let (previous, node) = nodes.swap_remove(pos);
                if !force {
                    pad.launcher_id = previous.launcher_id;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        pad.transport_origin = previous.transport_origin;
                        refresh_native_origin(&mut pad, &node, false);
                    }
                    next.push((pad, node));
                    continue;
                }
                // On force/SoftReprobe, reopen stale/dead evdev & js fds cleanly
                // while preserving the existing launcher_id slot identity.
                drop(node);
                pad.launcher_id = previous.launcher_id;
                let reopened = open_node(&pad);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                refresh_native_origin(&mut pad, &reopened, true);
                next.push((pad, reopened));
                continue;
            }
            *serial = serial.wrapping_add(1).max(1);
            pad.launcher_id = *serial;
            let node = open_node(&pad);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            refresh_native_origin(&mut pad, &node, true);
            let kind = match node {
                OpenNode::Evdev { .. } => "evdev",
                OpenNode::Js { .. } => "js",
                OpenNode::MetadataOnly => "sysfs",
            };
            tracing::info!(
                "controllers: detected \"{}\" via fallback ({}, vid={:04x}, pid={:04x})",
                pad.name,
                kind,
                pad.vendor_id,
                pad.product_id
            );
            next.push((pad, node));
        }
        *nodes = next;
    }

    #[test]
    fn fallback_identity_survives_reorder_and_rejects_a_recycled_node() {
        // No device paths: the test never opens a real input node.
        let pad = |event: u32, input: u32| SysfsPad {
            id: format!("linux-event{event}"),
            name: "Identical controllers".into(),
            family: ControllerFamily::Generic,
            vendor_id: 0,
            product_id: 0,
            connection: ConnectionKind::Wired,
            kernel_path: Some(PathBuf::from(format!("input{input}"))),
            launcher_id: 0,
            event_node: None,
            js_node: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            transport_origin: Default::default(),
        };
        let mut nodes = Vec::new();
        let mut serial = 0;
        reconcile_nodes(&mut nodes, vec![pad(1, 20), pad(5, 35)], &mut serial, false);
        let first = nodes[0].0.launcher_id;
        let second = nodes[1].0.launcher_id;
        assert_ne!(first, second);
        reconcile_nodes(&mut nodes, vec![pad(5, 35)], &mut serial, false);
        assert_eq!(nodes[0].0.launcher_id, second);
        reconcile_nodes(&mut nodes, vec![pad(1, 20), pad(5, 35)], &mut serial, false);
        assert_ne!(nodes[0].0.launcher_id, first);
        assert_eq!(nodes[1].0.launcher_id, second);
        reconcile_nodes(&mut nodes, vec![pad(5, 60)], &mut serial, false);
        assert_ne!(nodes[0].0.launcher_id, second);
        assert!(matches!(nodes[0].1, OpenNode::MetadataOnly));

        // Force/SoftReprobe preserves launcher_id while reopening nodes cleanly.
        let id_before = nodes[0].0.launcher_id;
        reconcile_nodes(&mut nodes, vec![pad(5, 60)], &mut serial, true);
        assert_eq!(nodes[0].0.launcher_id, id_before);

        assert!(is_input_or_hidraw_uevent(b"add@/devices/virtual/input/input12/event12\0SUBSYSTEM=input\0"));
        assert!(is_input_or_hidraw_uevent(b"add@/devices/virtual/misc/uhid/0003:28DE:12F0/hidraw/hidraw0\0SUBSYSTEM=hidraw\0"));
        assert!(!is_input_or_hidraw_uevent(b"change@/devices/platform/soc/battery\0SUBSYSTEM=power_supply\0"));
    }

    /// Event-driven wait on open evdev/js descriptors with a bounded timeout so
    /// idle CPU drops to ~0% while hotplug/shutdown/rescan stay responsive.
    pub(super) fn poll_fds(fds: &mut [libc::pollfd], timeout_ms: i32) -> i32 {
        if fds.is_empty() {
            if timeout_ms > 0 {
                std::thread::sleep(Duration::from_millis(timeout_ms as u64));
            }
            return 0;
        }
        let rc = unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as libc::nfds_t,
                timeout_ms as libc::c_int,
            )
        };
        if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            return 0;
        }
        rc
    }

    fn build_native_linux_summary(
        nodes: &[(SysfsPad, OpenNode)],
        families: &FamilyToggles,
        pair: &OdinPair,
    ) -> ConnectedPadSummary {
        let mut summary = ConnectedPadSummary { sdl_active: false, ..Default::default() };
        for (pad, _) in nodes {
            summary.total += 1;
            if families.is_enabled(pad.family) {
                if pad.family == ControllerFamily::Xbox || (pair.verified && pair.is_primary(pad.kernel_path.as_deref())) {
                    summary.xbox_enabled += 1;
                } else {
                    summary.non_xbox_enabled += 1;
                    if pad.vendor_id != 0 || pad.product_id != 0 {
                        let vp = (pad.vendor_id, pad.product_id);
                        if !summary.non_xbox_vid_pids.contains(&vp) {
                            summary.non_xbox_vid_pids.push(vp);
                        }
                    }
                }
            }
        }
        summary
    }

    fn sync_native_pad_keys(
        nodes: &[(SysfsPad, OpenNode)],
        pad_keys: &mut HashMap<u32, (String, String)>,
    ) {
        pad_keys.retain(|id, (_, connection)| {
            let attached = nodes.iter().any(|(pad, _)| pad.launcher_id == *id);
            if !attached {
                super::cancel_pulse(connection);
                super::cancel_pulse(&format!("{connection}#ip=odin-0"));
            }
            attached
        });
        for (pad, _) in nodes {
            pad_keys.entry(pad.launcher_id).or_insert_with(|| {
                (
                    device_calibration_key(pad.vendor_id, pad.product_id, &pad.name),
                    super::with_hardware_token(format!("{}-{}", pad.id, pad.launcher_id),
                        sysfs_hardware(pad.kernel_path.as_deref()).as_deref()),
                )
            });
        }
    }

    fn run_native_linux() {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut gyro_monitor = super::odin_gyro::managed::Monitor::default();
        let mut launcher_serial = 0;
        let fallback_producer=super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).begin();
        // A synthetic sleep-neutral raw reset is not a physical release.
        // Do not publish a new identity on that old handle until its existing
        // native reopen or actual removal; no extra device sampling.
        let mut fallback_blocked=HashSet::<u32>::new();
        let mut pair = OdinPair::default();
        let mut companion_ff: Option<(PathBuf, u16, u16)> = None;
        let mut ff_capable: HashSet<PathBuf> = HashSet::new();
        let mut nodes: Vec<(SysfsPad, OpenNode)> = Vec::new();
        let mut pad_keys: HashMap<u32, (String, String)> = HashMap::new();
        let mut motor_owners: HashMap<u32, super::haptics::MotorOwner> = HashMap::new();
        let mut extended_gates: HashMap<u32, super::action_layers::ExtendedButtonsGate> = HashMap::new();
        let mut pollfds: Vec<libc::pollfd> = Vec::new();
        let mut poll_node_indices: Vec<usize> = Vec::new();
        let uevent = UeventMonitor::open();
        let mut scanned: Option<Instant> = None;
        let mut last_launcher = super::inspection::LauncherOutput::default();
        let mut wake_launcher = super::WakeLauncherFence::default();
        let mut settings_cache = SettingsCache::new();
        let mut last_summary: Option<ConnectedPadSummary> = None;
        let mut last_families: Option<FamilyToggles> = None;
        let mut summary_dirty = true;
        let mut native_aim = std::collections::BTreeMap::<u32,
            (super::gyro::AimStream, super::inspection::GyroEndpoint)>::new();
        loop {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            super::begin_launcher_sample(&mut last_launcher);
            if !reader_needed() {
                let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !reader_needed() {
                    super::publish_wake_identities(Vec::new());
                    publish_summary_if_changed(&mut last_summary, ConnectedPadSummary::default());
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    gyro_monitor.reset();
                    for (_, owner) in motor_owners.drain() {
                        owner.lock().unwrap_or_else(|e| e.into_inner()).retire();
                    }
                    super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retire(fallback_producer);
                    *running = false;
                    return;
                }
            }
            let force = FORCE_RESCAN.swap(false, Ordering::AcqRel)
                | SOFT_REPROBE.swap(false, Ordering::AcqRel);
            let flush_neutral = FLUSH_NEUTRAL.swap(false, Ordering::AcqRel);
            if flush_neutral {
                last_launcher.last = None; // emit this boundary once even when already neutral
                super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retire(fallback_producer);
                fallback_blocked.extend(nodes.iter().map(|(pad,_)|pad.launcher_id));
                for (aim, endpoint) in native_aim.values_mut() {
                    aim.retire_live();
                    endpoint.revoke();
                }
                if let Some(imu) = pair.aux.imu.as_mut() { imu.discard_report(); }
                // evdev/js reports deltas: a synthetic zero here would look like a
                // real release and admit held controls. Preserve physical samples;
                // wake_launcher emits neutral and masks each hold to its real lift.
            }
            if force || scanned.is_none_or(|t| t.elapsed() > Duration::from_millis(800)) {
                if force {
                    super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retire(fallback_producer);
                    fallback_blocked.clear(); // actual existing forced native reopen below
                }
                scanned = Some(Instant::now());
                let mut found = discover_sysfs_pads(Path::new("/sys/class/input"), Path::new("/dev/input"));
                let old_motor_route = (pair.primary.clone(), pair.xb.clone(), pair.source_bound,
                    pair.verified, pair.aux.motor.clone(), companion_ff.clone());
                pair.refresh(found.iter().map(|p| (p.kernel_path.as_deref(), p.vendor_id, p.product_id)));
                ff_capable = found.iter().filter_map(|p| p.kernel_path.as_ref())
                    .filter(|p| advertises_ff_rumble(Some(p))).cloned().collect();
                companion_ff = found.iter().find(|p| pair.is_companion(p.kernel_path.as_deref())
                    && p.kernel_path.as_ref().is_some_and(|k| ff_capable.contains(k)))
                    .and_then(|p| Some((p.kernel_path.clone()?, p.vendor_id, p.product_id)));
                if old_motor_route != (pair.primary.clone(), pair.xb.clone(), pair.source_bound,
                    pair.verified, pair.aux.motor.clone(), companion_ff.clone()) {
                    for (pad, _) in nodes.iter().filter(|(p, _)| p.kernel_path.as_ref().is_some_and(|kernel|
                        old_motor_route.0.as_ref() == Some(kernel) || pair.primary.as_ref() == Some(kernel))) {
                        if let Some(owner) = motor_owners.get(&pad.launcher_id) {
                            owner.lock().unwrap_or_else(|e| e.into_inner()).invalidate_route();
                        }
                    }
                }
                found.retain(|p| !pair.defer_input(p.kernel_path.as_deref()));
                reconcile_nodes(&mut nodes, found, &mut launcher_serial, force);
                super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retain_live(
                    fallback_producer,|id|nodes.iter().any(|(pad,_)|pad.launcher_id==id));
                fallback_blocked.retain(|id|nodes.iter().any(|(pad,_)|pad.launcher_id==*id));
                sync_native_pad_keys(&nodes, &mut pad_keys);
                motor_owners.retain(|id, owner| {
                    let live = pad_keys.contains_key(id);
                    if !live { owner.lock().unwrap_or_else(|e| e.into_inner()).retire(); }
                    live
                });
                summary_dirty = true;
            }

            let cfg = settings_cache.get();
            if last_families != Some(cfg.families) {
                last_families = Some(cfg.families);
                summary_dirty = true;
            }
            let ui_on = ui_active();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            gyro_monitor.tick(ui_on, cfg.calibration.gyro_enabled && nodes.len()<=1
                && nodes.iter().all(|(p,_)| (p.vendor_id,p.product_id)==(0x28de,0x11ff)),
                !force && !flush_neutral && cfg.families.generic && pair.primary.is_none());
            let imu_frame = if ui_on && pair.source_bound && !flush_neutral {
                pair.aux.imu.as_mut().and_then(OdinMotion::sample)
            } else { None };
            let preferred = super::slot_order();
            if nodes.len() > 1 {
                let inventory = super::live_slot_inventory(nodes.iter().filter_map(|(pad, _)| {
                    let (_, id) = pad_keys.get(&pad.launcher_id)?;
                    Some((pad.vendor_id, pad.product_id, pair.bound_id(pad.kernel_path.as_deref(), id).to_string(), pad.name.clone()))
                }), super::reorder::InputSourceKind::Evdev);
                let conflicts = super::observe_slot_identity_conflicts(&inventory);
                if !preferred.is_empty() {
                    let models = super::live_slot_models(nodes.iter().map(|(pad, _)| (pad.vendor_id, pad.product_id)));
                    nodes.sort_by_key(|(pad, _)| pad_keys.get(&pad.launcher_id).map_or(usize::MAX, |(_, id)|
                        super::slot_order_rank_for_inventory(&preferred, pad.vendor_id, pad.product_id,
                            &pair.bound_id(pad.kernel_path.as_deref(), id), &pad.name,
                            models.get(&(pad.vendor_id, pad.product_id)) == Some(&1), &conflicts)));
                }
            }
            let mut list = if ui_on { Vec::with_capacity(nodes.len()) } else { Vec::new() };
            let mut launcher_pads = Vec::with_capacity(nodes.len());
            let mut fallback_rows=Vec::new();
            let mut fallback_indices=Vec::new();
            let mut haptic_targets = Vec::new();
            let mut rumble_targets = take_test_rumble();
            let mut any_readonly = false;
            // Existing periodic discovery will assign a fresh launcher ID
            // on reopen. Never busy-loop on a permanently failed node.
            let before_len = nodes.len();
            nodes.retain_mut(|(_, node)| poll_open_node(node).is_ok());
            if nodes.len() != before_len {
                super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retain_live(
                    fallback_producer,|id|nodes.iter().any(|(pad,_)|pad.launcher_id==id));
                fallback_blocked.retain(|id|nodes.iter().any(|(pad,_)|pad.launcher_id==*id));
                sync_native_pad_keys(&nodes, &mut pad_keys);
                motor_owners.retain(|id, owner| {
                    let live = pad_keys.contains_key(id);
                    if !live { owner.lock().unwrap_or_else(|e| e.into_inner()).retire(); }
                    live
                });
                summary_dirty = true;
            }
            let ergo = super::ergonomics();
            let gyro_config = super::gyro_config();
            let game_id = crate::input_config::active_game_app_id();
            let (game_cfg, game_deadzone, game_trigger_curve) = crate::input_config::game_controller_config_with_deadzone(game_id);
            let paddle_mapping = super::runtime_paddles().effective_mapping(game_id);
            extended_gates.retain(|id, _| nodes.iter().any(|(pad, _)| pad.launcher_id == *id));
            native_aim.retain(|id, _| nodes.iter().any(|(pad, _)| pad.launcher_id == *id));
            for (idx, (pad, node)) in nodes.iter_mut().enumerate() {
                let backend = match node {
                    OpenNode::Evdev { .. } => "evdev",
                    OpenNode::Js { .. } => "js",
                    OpenNode::MetadataOnly => {
                        any_readonly = true;
                        "sysfs"
                    }
                };
                let (cal_key, conn_id) = match pad_keys.get(&pad.launcher_id) {
                    Some((ck, cid)) => (ck.as_str(), Some(cid.as_str())),
                    None => ("", None),
                };
                let bound = conn_id.map(|id| pair.bound_id(pad.kernel_path.as_deref(), id));
                let pad_cal = cfg.calibration_for(cal_key);
                if let Some((id, stamp)) = bound.as_deref().and_then(|id| rumble_targets.remove(id).map(|stamp| (id, stamp)))
                    && super::pulse_active_for(id, stamp) {
                    let pulse_stamp = Some(stamp);
                    let (low, high) = ergo.rumble.test_motors(pad_cal.rumble_enabled);
                    let owner = Some(motor_owners.entry(pad.launcher_id).or_default().clone());
                    if pair.is_primary(pad.kernel_path.as_deref()) && let Some((path, vid, pid)) = &companion_ff {
                        evdev_rumble_fallback(Some(path), *vid, *pid, low, high, pulse_stamp, None, owner, None);
                    } else if pair.bound_primary(pad.kernel_path.as_deref()) && let Some((path, kernel)) = &pair.aux.motor {
                        bounded_evdev_pulse(path.clone(), kernel.clone(), low, high, pulse_stamp, None, owner, None);
                    } else {
                        evdev_rumble_fallback(pad.kernel_path.as_deref(), pad.vendor_id, pad.product_id, low, high, pulse_stamp, None, owner, None);
                    }
                }
                let mut launcher_index=None;
                let mut paddles = super::PaddleSample::from([false; 4]);
                if let OpenNode::Evdev { raw, .. } | OpenNode::Js { raw, .. } = node {
                    // Always observe the actual release, including during an OFF period
                    // with UI closed and no reorder mapping. Do not synthesize neutral.
                    if pad_cal.rumble_enabled && pad.vendor_id == 0x28de && pad.kernel_path.is_some()
                        && let Some(id) = bound.as_deref()
                    {
                        let priority = if raw.touchpads.iter().any(|t| t.down || t.click) { 3 } else { 2 };
                        haptic_targets.push((id.to_owned(), priority));
                    }
                    let physical = pair.paddles(pad.kernel_path.as_deref(), raw.paddles);
                    paddles = super::PaddleSample::gated(extended_gates.entry(pad.launcher_id).or_default(),
                        game_cfg.as_ref(), physical);
                    launcher_index=Some(launcher_pads.len());
                    launcher_pads.push(build_launcher_sample(
                        pad.launcher_id,
                        super::runtime_configured_paddles(game_cfg.as_ref(), paddle_mapping, raw.buttons, paddles.effective),
                        raw.misc,
                        raw.lx,
                        raw.ly,
                        raw.rx,
                        raw.ry,
                        raw.lt,
                        raw.rt,
                        raw.touchpads,
                        &pad_cal,
                    ).with_glyph_family(super::LauncherGlyphFamily::from_device(pad.family, pad.vendor_id, &pad.name)));
                }
                let owns_imu = pair.bound_primary(pad.kernel_path.as_deref()) && !matches!(node, OpenNode::MetadataOnly);
                let motion = imu_frame.as_ref().filter(|_| owns_imu);
                let report = motion.and_then(|imu| imu.report)
                    .filter(|stamp| !flush_neutral && stamp.is_fresh_at(Instant::now()));
                let (aim, gyro_endpoint) = native_aim.entry(pad.launcher_id).or_default();
                // Do not declare sensor loss solely because the read-only
                // projection is intentionally unopened while UI is idle.
                let gyro_source = if ui_on {
                    motion.filter(|_| report.is_some())
                        .map(|imu| super::inspection::GyroSource::OdinImu(imu.generation))
                } else {
                    pair.aux.imu.as_ref().filter(|imu| owns_imu && imu.clock.is_some())
                        .map(|imu| super::inspection::GyroSource::OdinImu(imu.generation))
                };
                let gyro_bias = gyro_endpoint.observe(bound.as_deref(),
                    gyro_source.filter(|_| pad_cal.gyro_enabled && !flush_neutral));
                if !ui_on { aim.retire_live(); }
                // Keep the same roster proof alive across a passive observer's
                // teardown while the existing launcher consumer still reads.
                // No extra scan, input read or guessed connection identifier.
                let has_exact_connection=bound.is_some();
                let detected_id=bound.map(|id|id.into_owned())
                    .unwrap_or_else(||format!("{}-{}",pad.id,pad.launcher_id));
                fallback_rows.push(super::FallbackQuickTestCandidate {
                    connection:detected_id.clone(),backend,transport:pad.connection,
                    sample:launcher_index.filter(|_|has_exact_connection&&!flush_neutral
                        && !fallback_blocked.contains(&pad.launcher_id))
                        .map(|i|launcher_pads[i]),
                });
                fallback_indices.push((ui_on.then_some(list.len()),launcher_index));
                if ui_on {
                    let (accel, degrees) = motion.map_or(([0.; 3], [0.; 3]), |m| (m.accel, m.rate_deg_s));
                    let mut live = match node {
                        OpenNode::Evdev { raw, .. } | OpenNode::Js { raw, .. } => build_live_input_runtime_with_deadzone(
                            raw.buttons,
                            raw.misc,
                            raw.touchpads[0].click || raw.touchpads[1].click,
                            paddles,
                            raw.lx,
                            raw.ly,
                            raw.rx,
                            raw.ry,
                            raw.lt,
                            raw.rt,
                            accel,
                            degrees,
                            motion.is_some(),
                            &pad_cal,
                            &ergo,
                            gyro_bias,
                            game_cfg.as_ref(),
                            (game_deadzone,game_trigger_curve),
                            paddle_mapping,
                        ),
                        OpenNode::MetadataOnly => LiveInput::default(),
                    };
                    // No native virtual-output owner here; keep this as an inspection projection.
                    let effective = super::effective_gyro_config(pad_cal.gyro_enabled && live.has_motion,
                        gyro_config, game_cfg.as_ref());
                    let mode_changed = aim.configure(game_id, effective, gyro_bias);
                    let touch = match node {
                        OpenNode::Evdev { raw, .. } | OpenNode::Js { raw, .. } => raw.touchpads.iter().any(|pad| pad.down),
                        OpenNode::MetadataOnly => false,
                    };
                    let hold_mask = effective.filter(|_| report.is_some()).map_or(0, |cfg| cfg.activation_button_mask);
                    let mut trigger = super::gyro::GyroTriggerState::from_live_input(&live, touch, hold_mask);
                    // Fallback inspection has no current SDL per-button
                    // presence proof. Do not promote an absent button to a
                    // released reverse gate even in this non-output stream.
                    super::ReverseGyroButton::default().apply(&mut trigger, effective, |_| None);
                    trigger.back_paddle = paddles.physical.iter().any(|down| *down);
                    let fresh = motion.is_some_and(|m| !m.fresh.is_empty());
                    let output = aim.admit_scoped_live(report.is_some() && !flush_neutral,
                        !mode_changed, fresh, trigger).then(|| aim.gamepad(
                            motion.filter(|_| report.is_some()).map(|m| m.rate_deg_s), trigger,
                        )).flatten();
                    super::apply_gyro_to_pad(output, &mut live);
                    live.set_raw_gyro_report(report);
                    live.gyro = live.gyro.map(f32::to_radians);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { live.transport_origin = pad.transport_origin.observation(); }
                    list.push(DetectedController {
                        id: detected_id,
                        name: pad.name.clone(),
                        family: pad.family,
                        vendor_id: pad.vendor_id,
                        product_id: pad.product_id,
                        connection: pad.connection,
                        slot: (idx < 4).then_some(idx),
                        battery_percent: None,
                        backend,
                        has_rumble: pad.kernel_path.as_ref().is_some_and(|k| ff_capable.contains(k))
                            || (pair.bound_primary(pad.kernel_path.as_deref()) && (companion_ff.is_some() || pair.aux.motor.is_some())),
                        has_gyro: motion.is_some() && !matches!(node, OpenNode::MetadataOnly),
                        live,
                    });
                }
            }
            for (_, stamp) in rumble_targets { super::record_pulse(Some(stamp), false); }
            super::update_haptic_scope(haptic_targets);
            #[cfg(target_os = "linux")]
            let _ = super::dispatch_ui_haptic(|target, playback| {
                let Some((generation, kernel)) = nodes.iter().find_map(|(pad, _)| {
                    let (_, id) = pad_keys.get(&pad.launcher_id)?;
                    let kernel = pad.kernel_path.as_deref()?;
                    (pair.bound_id(Some(kernel), id) == target).then_some((pad.launcher_id, kernel))
                }) else { return false; };
                let owner = motor_owners.entry(generation).or_default();
                other_hidraw_motor(owner, kernel, playback)
            });
            if summary_dirty {
                summary_dirty = false;
                let ids = super::wake_inventory(nodes.iter().filter_map(|(p, _)| {
                    let (_, id) = pad_keys.get(&p.launcher_id)?;
                    // Native discovery sets ConnectionKind only from this node's
                    // sysfs bustype (USB/BT), not SDL's generic wired/wireless.
                    let transport = super::WakePadTransport::from_kernel(p.kernel_path.as_deref(), ||
                        match p.connection { ConnectionKind::Wired => 3, ConnectionKind::Wireless => 5, _ => 0 })
                        .with_builtin(pair.bound_primary(p.kernel_path.as_deref()));
                    Some((id.as_str(), p.vendor_id, p.product_id, transport))
                }));
                super::publish_wake_identities(ids);
                let summary = build_native_linux_summary(&nodes, &cfg.families, &pair);
                publish_summary_if_changed(&mut last_summary, summary);
            }
            // Only the continuously observed, non-exclusive fallback reader
            // can arm passive Quick Test. No new I/O or action roster writes.
            if super::inspection::active() {
                for row in &mut fallback_rows {row.sample=None;}
            }
            let tags=super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).publish(
                fallback_producer,&fallback_rows,Instant::now());
            for ((row,launcher),tag) in fallback_indices.into_iter().zip(tags) {
                if let Some(row)=row {list[row].live.fallback_quicktest=tag;}
                if let Some(i)=launcher {launcher_pads[i].fallback_quicktest=tag;}
            }
            emit_launcher_frame(&mut last_launcher, wake_launcher.frame(launcher_pads, flush_neutral));
            if ui_on {
                let note = Some(if any_readonly {
                    "libSDL3.so.0 not found and device permissions restrict evdev reading; check udev / input group permissions.".to_string()
                } else {
                    "libSDL3.so.0 not found next to Aurora; using basic Linux evdev/js fallback.".to_string()
                });
                super::publish_pad_snapshot(DetectionSnapshot {
                    backend: "Linux evdev/js",
                    controllers: list,
                    note: match (note, pair.note()) {
                        (Some(base), Some(route)) => Some(format!("{base} [{route}]")),
                        (base, route) => base.or(route),
                    },
                });
            }
            if !FORCE_RESCAN.load(Ordering::Acquire)
                && !SOFT_REPROBE.load(Ordering::Acquire)
                && !FLUSH_NEUTRAL.load(Ordering::Acquire)
                && !haptics_pending()
                && reader_needed()
            {
                pollfds.clear();
                poll_node_indices.clear();
                for (node_idx, (_, node)) in nodes.iter().enumerate() {
                    if let OpenNode::Evdev { file, .. } | OpenNode::Js { file, .. } = node {
                        pollfds.push(libc::pollfd {
                            fd: file.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        });
                        poll_node_indices.push(node_idx);
                    }
                }
                #[cfg(target_os = "linux")]
                let uevent_poll_idx = if let Some(uev) = &uevent {
                    let idx = pollfds.len();
                    pollfds.push(libc::pollfd {
                        fd: uev.raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                    Some(idx)
                } else {
                    None
                };
                let timeout_ms = if ui_on { 50 } else { 100 };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let timeout_ms = if gyro_monitor.playing() { 2 } else { timeout_ms };
                let rc = poll_fds(&mut pollfds, timeout_ms);
                if rc < 0 {
                    std::thread::sleep(Duration::from_millis(16));
                } else if rc > 0 {
                    #[cfg(target_os = "linux")]
                    if let (Some(idx), Some(uev)) = (uevent_poll_idx, &uevent)
                        && (pollfds[idx].revents & libc::POLLIN) != 0
                        && uev.drain_hotplug()
                    {
                        #[cfg(target_arch = "aarch64")]
                        gyro_monitor.reset();
                        scanned = None;
                    }
                    let mut dead_nodes: Vec<usize> = Vec::new();
                    for (poll_idx, &node_idx) in poll_node_indices.iter().enumerate() {
                        if (pollfds[poll_idx].revents
                            & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL))
                            != 0
                        {
                            dead_nodes.push(node_idx);
                        }
                    }
                    if !dead_nodes.is_empty() {
                        for idx in dead_nodes.into_iter().rev() {
                            nodes.remove(idx);
                        }
                        super::fallback_quicktest_snapshot().lock().unwrap_or_else(|e|e.into_inner()).retain_live(
                            fallback_producer,|id|nodes.iter().any(|(pad,_)|pad.launcher_id==id));
                        fallback_blocked.retain(|id|nodes.iter().any(|(pad,_)|pad.launcher_id==*id));
                        sync_native_pad_keys(&nodes, &mut pad_keys);
                        summary_dirty = true;
                        scanned = None;
                    }
                }
            }
        }
    }
}


#[cfg(test)]
mod w25_native_sample_tests {
    use super::*;

    // Existing raw-source tests use SimpleThreshold with an observed neutral
    // sample first, then the same production evaluator/bit projection.
    fn native_source_sample(buttons:u16,triggers:[i16;2],thresholds:[(f32,f32);2],
        floor:f32,pads:[TouchpadFinger;2],stick_touch:[Option<bool>;2])->u32 {
        let configs=thresholds.map(|(soft_pull_threshold,full_pull_threshold)|
            haptics::DualStageTriggerConfig{soft_pull_threshold,full_pull_threshold,..Default::default()});
        let mut stages=trigger_stages::TriggerStages::default();
        stages.sample([0;2],configs,floor,true);
        let sample=stages.sample(triggers,configs,floor,false);
        super::native_source_sample(buttons,sample.outputs,pads,stick_touch)
    }

    #[test]
    fn w52_native_trigger_stage_route_rearms_only_on_release_and_dispatches_selected_modes() {
        use NativeSource as S;
        use NativeTarget as T;
        use haptics::{DualStageTriggerConfig as Config,TriggerResponseMode as Mode};
        let entries=std::collections::BTreeMap::from([
            (S::LtSoft,T::A),(S::LtFull,T::B),(S::RtSoft,T::X),(S::RtFull,T::Y)]);
        let commands=NativeCommandBank::new();
        let scope=serde_json::json!({"device":"one","set":"Default"});
        let revised=serde_json::json!({"device":"one","set":"Changed"});
        let r7=Some(((1,2,3,4),Some(7),Some((&scope,None)),&entries,&commands));
        let r8=Some(((1,2,3,4),Some(8),Some((&scope,None)),&entries,&commands));
        let r9=Some(((1,2,3,5),Some(8),Some((&revised,None)),&entries,&commands));
        let cfg=[Config{mode:Mode::HipFireExclusive,..Default::default()};2];
        let start=ActionDeviceInstant::now();
        let mut gate=NativeSourceGate::default();
        let advance=|gate:&mut NativeSourceGate,route,travel:[f32;2],ms|{
            let now=start+ActionDeviceDuration::from_millis(ms);
            let triggers=travel.map(|v|(v*32767.0).round() as i16);
            let (raw,blocked)=gate.sample_native_sources(route,0,triggers,cfg,0.1,
                [Default::default();2],[None,None],[true;2],now);
            gate.project_programs(route,raw,blocked,now).buttons
        };
        assert_eq!(advance(&mut gate,r7,[0.15,0.0],0),0);
        assert_eq!(advance(&mut gate,r7,[0.95,0.4],10),T::X.mask());
        assert_eq!(advance(&mut gate,r7,[0.95,0.95],20),T::X.mask());
        assert_eq!(advance(&mut gate,r7,[0.0,0.0],30),0);
        assert_eq!(advance(&mut gate,r7,[0.95,0.4],40),T::B.mask()|T::X.mask());
        assert_eq!(advance(&mut gate,r8,[0.95,0.4],50),0);
        assert_eq!(advance(&mut gate,r8,[0.15,0.0],60),0);
        assert_eq!(advance(&mut gate,r8,[0.95,0.95],70),T::Y.mask());
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],80),0);
        assert_eq!(advance(&mut gate,r9,[0.0,0.0],90),0);
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],100),T::B.mask()|T::Y.mask());
        // Lost poll even on a legacy-only/simple bank, then explicit grant loss.
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],400),0);
        assert_eq!(advance(&mut gate,None,[0.95,0.95],410),0);
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],420),0);
        assert_eq!(advance(&mut gate,r9,[0.0,0.0],430),0);
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],440),T::B.mask()|T::Y.mask());
        let mut other=NativeSourceGate::default();
        assert_eq!(advance(&mut other,r9,[0.95,0.95],440),0);
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],450),T::B.mask()|T::Y.mask());
        // Existing native wake/reset entry resets this same per-endpoint gate.
        gate=Default::default();
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],460),0);
        assert_eq!(advance(&mut gate,r9,[0.0,0.0],470),0);
        assert_eq!(advance(&mut gate,r9,[0.95,0.95],480),T::B.mask()|T::Y.mask());
    }

    #[test]
    fn m27a_saved_trigger_thresholds_do_not_retrigger_or_leak_across_layers() {
        use NativeSource as S;
        use NativeTarget as T;
        use haptics::{ControllerErgonomicsProfile as Profile, DualStageTriggerConfig as Config,
            TriggerResponseMode as Mode};
        let manual = Profile {
            left_trigger: Config {
                soft_pull_threshold: 0.36, full_pull_threshold: 0.76, ..Default::default()
            },
            right_trigger: Config {
                mode: Mode::HipFireAggressive, soft_pull_threshold: 0.27,
                full_pull_threshold: 0.88, ..Default::default()
            },
            ..Default::default()
        };
        let saved = manual.to_json().unwrap();
        let readback = Profile::from_json(&saved).unwrap();
        assert_eq!(readback.left_trigger, manual.left_trigger);
        assert_eq!(readback.right_trigger, manual.right_trigger);
        let cfg = [readback.left_trigger, readback.right_trigger];

        let entries = std::collections::BTreeMap::from([
            (S::LtSoft, T::A), (S::LtFull, T::B), (S::RtSoft, T::X), (S::RtFull, T::Y),
        ]);
        let replacement = std::collections::BTreeMap::from([
            (S::LtSoft, T::X), (S::LtFull, T::Y), (S::RtSoft, T::A), (S::RtFull, T::B),
        ]);
        let commands = NativeCommandBank::new();
        let a = serde_json::json!({"device":"synthetic","set":"walking"});
        let b = serde_json::json!({"device":"synthetic","set":"driving"});
        let lane_a = Some(((1,2,3,4),Some(7),Some((&a,None)),&entries,&commands));
        let lane_b = Some(((1,2,3,4),Some(7),Some((&b,None)),&replacement,&commands));
        let start = ActionDeviceInstant::now();
        let mut gate = NativeSourceGate::default();
        let mut update = |route, travel: [f32; 2], present, ms| {
            let now = start + ActionDeviceDuration::from_millis(ms);
            let raw = travel.map(|v| (v * 32767.0).round() as i16);
            let (down, blocked) = gate.sample_native_sources(
                route, 0, raw, cfg, 0.1, [Default::default(); 2], [None; 2], present, now,
            );
            let mut output = crate::vpad::VirtualPadState::default();
            gate.project_programs(route, down, blocked, now).apply(&mut output);
            output.buttons
        };
        let soft = T::A.mask() | T::X.mask();
        let both = soft | T::B.mask() | T::Y.mask();
        let known = [true; 2];
        assert_eq!(update(lane_a, [0.0, 0.0], known, 0), 0);
        // Press points honor the saved thresholds, not built-in defaults.
        assert_eq!(update(lane_a, [0.355, 0.265], known, 10), 0);
        assert_eq!(update(lane_a, [0.365, 0.275], known, 11), soft);
        assert_eq!(update(lane_a, [0.355, 0.265], known, 12), soft);
        assert_eq!(update(lane_a, [0.365, 0.275], known, 13), soft);
        assert_eq!(update(lane_a, [0.765, 0.885], known, 14), both);
        assert_eq!(update(lane_a, [0.755, 0.875], known, 15), both);
        assert_eq!(update(lane_a, [0.765, 0.885], known, 16), both);
        assert_eq!(update(lane_a, [0.72, 0.84], known, 17), soft);
        // Switching twice while held retires both mappings immediately.
        assert_eq!(update(lane_b, [0.82, 0.92], known, 18), 0);
        assert_eq!(update(lane_b, [0.0, 0.0], [false, true], 19), 0);
        assert_eq!(update(lane_b, [0.82, 0.92], known, 20), T::B.mask());
        assert_eq!(update(lane_a, [0.82, 0.92], known, 21), 0);
        assert_eq!(update(lane_a, [0.0, 0.0], known, 22), 0);
        assert_eq!(update(lane_a, [0.365, 0.275], known, 23), soft);
        assert_eq!(update(lane_a, [0.0, 0.0], known, 24), 0);
    }

    #[test]
    fn w52_native_trigger_config_edit_does_not_seed_double_press() {
        use NativeSource as S;
        use NativeTarget as T;
        use haptics::DualStageTriggerConfig as Config;
        let entries=std::collections::BTreeMap::new();
        let commands=NativeCommandBank::from([(S::LtSoft,NativeCommandProgram{
            commands:vec![NativeCommand{id:1,target:T::A,subcommands:vec![],
                activator:NativeActivator::DoublePress{window_ms:300}}]})]);
        let route=Some(((1,2,3,4),Some(7),None,&entries,&commands));
        let base=[Config::default();2];
        let changed=[Config{soft_pull_threshold:0.30,..base[0]},base[1]];
        let start=ActionDeviceInstant::now();
        let mut gate=NativeSourceGate::default();
        let mut advance=|configs,travel:f32,ms|{
            let now=start+ActionDeviceDuration::from_millis(ms);
            let (raw,blocked)=gate.sample_native_sources(route,0,[(travel*32767.0).round() as i16,0],
                configs,0.1,[Default::default();2],[None,None],[true;2],now);
            gate.project_programs(route,raw,blocked,now).buttons
        };
        assert_eq!(advance(base,0.0,0),0);
        assert_eq!(advance(base,0.4,10),0);
        assert_eq!(advance(base,0.0,20),0);
        assert_eq!(advance(changed,0.0,25),0);
        assert_eq!(advance(changed,0.4,30),0); // old pair retired
        assert_eq!(advance(changed,0.0,40),0);
        assert_eq!(advance(changed,0.4,50),T::A.mask());
    }

    #[test]
    fn native_trigger_stick_and_each_pad_are_not_digital_proxies() {
        use NativeSource as S;
        let triggers=[(0.35,0.9);2];
        let home=TouchpadFinger{down:true,click:true,x:0.5,y:0.5};
        let bits=native_source_sample(0x0040,[13_000,31_000],triggers,0.1,[home,Default::default()],[None,None]);
        assert_eq!(bits,S::LeftStickClick.bit()|S::LtSoft.bit()|S::RtFull.bit()|S::RtSoft.bit()|S::LeftPadClick.bit()|S::LeftPadTouch.bit());
        for (idx,(x,y)) in [(0.5,0.0),(0.5,1.0),(0.0,0.5),(1.0,0.5)].into_iter().enumerate(){
            for side in 0..2 {
                let mut pads=[TouchpadFinger::default();2];
                pads[side]=TouchpadFinger{down:true,click:false,x,y};
                assert_eq!(native_source_sample(0,[0,0],triggers,0.1,pads,[None,None]),
                    S::ROWS[8+side*6+1].bit()|S::ROWS[8+side*6+2+idx].bit());
            }
        }
        assert_eq!(native_source_sample(0,[0,0],triggers,0.1,[Default::default();2],[Some(true),None]),S::LeftStickTouch.bit());
        assert_eq!(native_source_sample(0,[3200,0],[(0.05,0.9);2],0.2,[Default::default();2],[None,None]),0);
    }
    #[test]
    fn w35_menu_one_press_release_and_pages_rearm_after_every_route_boundary(){
        use NativeMenuPage as P; use NativeSource as S; use NativeTarget as T;
        let menus=std::collections::BTreeMap::from([
            (P::Radial,NativeMenuBinding{source:Some(S::LeftStickClick),targets:vec![T::A,T::B,T::X,T::Y]}),
            (P::Touch,NativeMenuBinding{source:Some(S::RightPadTouch),targets:vec![T::B,T::Rt,T::A,T::X,T::Y]})]);
        let mut g=NativeMenuGate::default();let a=S::LeftStickClick.bit();let b=S::RightPadTouch.bit();
        let l=((1u64,2u64,3u64,4u64),7u32);let d=((1,2,3,4),8);let game=((2,5,6,7),8);
        let mut sample=|lease:Option<((u64,u64,u64,u64),u32)>,raw:u32,pos:[i16;4],x:f32,y:f32|{
            let p=[TouchpadFinger::default(),TouchpadFinger{down:raw&b!=0,click:false,x,y}];
            let buttons=if raw&a!=0{0x0040}else{0};
            let m=g.project(lease.map(|l|(l,&menus)),raw,NativeMenuGate::physical_held(buttons,p),pos,p);
            let mut state=crate::vpad::VirtualPadState::default();m.input.apply(&mut state);(state.buttons,state.rt)
        };
        let n=[0,-30000,0,0];let east=[30000,0,0,0];let zero=(0,0);
        let mut prev=0;let mut downs=0;let mut ups=0;
        for (raw,stick) in [(0,n),(a,n),(a,east),(a,east),(0,n),(0,n)] {
            let (v,_)=sample(Some(l),raw,stick,0.5,0.1);
            downs+=u32::from(prev==0 && v==T::A.mask());ups+=u32::from(prev==T::A.mask() && v==0);prev=v;
        }
        assert_eq!((downs,ups),(1,1));
        assert_eq!(sample(Some(l),b,n,0.5,0.1),(0,255));
        assert_eq!(sample(Some(l),a|b,n,0.5,0.1),zero); // ambiguous pages revoke
        assert_eq!(sample(Some(l),a,n,0.0,0.0),zero);sample(Some(l),0,n,0.0,0.0);
        assert_eq!(sample(Some(l),a,east,0.0,0.0),(T::B.mask(),0));
        // Device generation, then app/launch, and an absent focus/overlay grant.
        for lease in [d,game] {
            assert_eq!(sample(Some(lease),a,east,0.0,0.0),zero);
            sample(Some(lease),0,n,0.0,0.0);
            assert_eq!(sample(Some(lease),a,n,0.0,0.0),(T::A.mask(),0));
        }
        assert_eq!(sample(None,a,n,0.0,0.0),zero);
        assert_eq!(sample(Some(game),a,n,0.0,0.0),zero);sample(Some(game),0,n,0.0,0.0);
        assert_eq!(sample(Some(game),b,n,1.0,1.0),zero); // empty last grid cell
        assert_eq!(sample(Some(game),b,n,f32::NAN,0.0),zero);
        assert_eq!(sample(Some(game),b,n,0.0,0.1),(T::B.mask(),0));
        assert_eq!(sample(Some(game),0,n,0.0,0.0),zero);
    }

    #[test]
    fn w52_menu_conflict_neutralizes_both_groups_without_losing_other_sources() {
        use crate::input_config::{NativeMenuBinding, NativeMenuPage as P, NativeMenus, NativeSource as S, NativeTarget as T};
        use crate::vpad::VirtualPadState;
        let menus = NativeMenus::from([
            (P::Radial, NativeMenuBinding {
                source: Some(S::LeftStickClick),
                targets: vec![T::A; 4],
            }),
            (P::Touch, NativeMenuBinding {
                source: Some(S::RightPadTouch),
                targets: vec![T::B; 4],
            }),
        ]);
        let entries = std::collections::BTreeMap::from([
            (S::RightPadClick, T::X),
            (S::RightPadRight, T::Lt),
            (S::LeftPadClick, T::Rt),
        ]);
        let mut gate = NativeSourceGate::default();
        let lease = (1, 2, 3, 4);
        let sticks = [25000, 10, 5100, -6100];
        let y = T::Y.mask();
        let mut sample = |l3: bool, right_down: bool, right_click: bool, left_click: bool| {
            let buttons = y | if l3 { 0x0040 } else { 0 };
            let pads = [
                TouchpadFinger { click: left_click, ..Default::default() },
                TouchpadFinger { down: right_down, click: right_click, x: 0.94, y: 0.45 },
            ];
            let raw = native_source_sample(buttons, [0, 0], [(0.25, 0.75); 2], 0.1, pads, [None, None]);
            let menu = gate.menu.project(
                Some(((lease, 7), &menus)), raw, NativeMenuGate::physical_held(buttons, pads), sticks, pads,
            );
            let ordinary = gate.project(Some((lease, &entries)), raw & !menu.reserved);
            let mut out = VirtualPadState {
                buttons: buttons & !(menu.consumed | ordinary.consumed_buttons),
                lx: sticks[0], ly: sticks[1], rx: sticks[2], ry: sticks[3],
                ..Default::default()
            };
            menu.neutralize_sticks(&mut out);
            ordinary.apply(&mut out);
            menu.input.apply(&mut out);
            out
        };
        assert_eq!(sample(false, false, false, false).lx, sticks[0]);
        let touch = sample(false, true, false, true);
        assert_eq!((touch.buttons, touch.lx, touch.lt, touch.rt), (y | T::B.mask(), sticks[0], 0, 255));
        let conflict = sample(true, true, true, true);
        assert_eq!((conflict.buttons, conflict.lx, conflict.ly, conflict.rx, conflict.ry, conflict.lt, conflict.rt),
            (y, 0, 0, sticks[2], sticks[3], 0, 255));
        let delayed_click = sample(false, false, true, true);
        assert_eq!((delayed_click.buttons, delayed_click.lx, delayed_click.lt, delayed_click.rt),
            (y, sticks[0], 0, 255));
        let contact_returns_before_release = sample(false, true, true, true);
        assert_eq!((contact_returns_before_release.buttons, contact_returns_before_release.lt), (y, 0));
        assert_eq!(sample(false, false, false, false).buttons, y);
        let fresh = sample(true, false, false, false);
        assert_eq!((fresh.buttons, fresh.lx, fresh.ly, fresh.rx, fresh.ry), (y | T::A.mask(), 0, 0, sticks[2], sticks[3]));
        assert_eq!(sample(false, true, false, false).buttons, y); // no same-sample page replacement
        assert_eq!(sample(false, true, true, false).buttons, y);
        sample(false, false, false, false);
        assert_eq!(sample(false, true, false, false).buttons, y | T::B.mask());
    }

    #[test]
    fn w52_menu_click_and_contact_are_physical_until_both_release() {
        use crate::input_config::{NativeMenuBinding, NativeMenuPage as P, NativeMenus, NativeSource as S, NativeTarget as T};
        let menus = NativeMenus::from([(P::Touch, NativeMenuBinding {
            source: Some(S::RightPadTouch), targets: vec![T::B; 4],
        })]);
        let lease = ((1, 2, 3, 4), 7);
        let group = S::RightPadClick.bit() | S::RightPadUp.bit() | S::RightPadRight.bit();
        for click_first in [false, true] {
            let mut gate = NativeMenuGate::default();
            let mut sample = |current_lease, down, click, visible| {
                let physical = [TouchpadFinger::default(), TouchpadFinger { down, click, x: 0.1, y: 0.1 }];
                let pads = if visible { physical } else { [TouchpadFinger::default(); 2] };
                let raw = native_source_sample(0, [0, 0], [(0.25, 0.75); 2], 0.1, pads, [None, None]);
                gate.project(Some((current_lease, &menus)), raw, NativeMenuGate::physical_held(0, physical), [0; 4], pads)
            };
            sample(lease, false, false, true);
            let first = sample(lease, !click_first, click_first, true);
            assert_eq!(first.reserved & group, group);
            assert_eq!(first.input.buttons, if click_first { 0 } else { T::B.mask() });
            assert_eq!(sample(lease, true, true, true).input.buttons, T::B.mask());
            let masked_by_axis_gate = sample(lease, true, true, false);
            assert_eq!(masked_by_axis_gate.input, NativeProjection::default());
            assert_eq!(masked_by_axis_gate.reserved & group, group);
            let change = ((1, 2, 3, 5), 7);
            let contact_finishes_first = sample(change, false, true, true);
            assert_eq!(contact_finishes_first.reserved & group, group);
            assert_eq!(sample(change, true, true, true).input, NativeProjection::default());
            assert_eq!(sample(change, false, false, true).reserved & group, 0);
            assert_eq!(sample(change, true, false, true).input.buttons, T::B.mask());
        }
    }

    #[test]
    fn w52_menu_changed_configuration_keeps_only_same_scope_physical_hold() {
        use crate::input_config::{NativeMenuBinding, NativeMenuPage as P, NativeMenus, NativeSource as S, NativeTarget as T};
        let old = NativeMenus::from([(P::Radial, NativeMenuBinding {
            source: Some(S::LeftStickClick), targets: vec![T::A; 4],
        })]);
        let new = NativeMenus::from([(P::Radial, NativeMenuBinding {
            source: Some(S::RightStickClick), targets: vec![T::B; 4],
        })]);
        let left = S::LeftStickClick.bit();
        let right = S::RightStickClick.bit();
        let sticks = [25000, 0, 25000, 0];
        let mut gate = NativeMenuGate::default();
        let l = ((1, 2, 3, 4), 7);
        gate.project(Some((l, &old)), 0, 0, sticks, [Default::default(); 2]);
        assert_eq!(gate.project(Some((l, &old)), left, left, sticks, [Default::default(); 2]).input.buttons, T::A.mask());
        let rev = ((1, 2, 5, 6), 7);
        let stale = gate.project(Some((rev, &new)), left, left, sticks, [Default::default(); 2]);
        assert_eq!((stale.reserved, stale.sticks, stale.input.buttons), (left | right, 0b01, 0));
        let other_group = gate.project(Some((rev, &new)), left | right, left | right, sticks, [Default::default(); 2]);
        assert_eq!((other_group.sticks, other_group.input.buttons), (0b11, T::B.mask()));
        let left_released = gate.project(Some((rev, &new)), right, right, sticks, [Default::default(); 2]);
        assert_eq!((left_released.reserved, left_released.sticks), (right, 0b10));

        for reacquired in [((1, 2, 5, 7), 8), ((2, 3, 7, 8), 7)] {
            let mut gate = NativeMenuGate::default();
            gate.project(Some((l, &old)), 0, 0, sticks, [Default::default(); 2]);
            gate.project(Some((l, &old)), left, left, sticks, [Default::default(); 2]);
            let different = gate.project(Some((reacquired, &new)), left, left, sticks, [Default::default(); 2]);
            assert_eq!((different.reserved, different.sticks, different.input.buttons), (right, 0, 0));
        }
        let absent = gate.project(None, right, right, sticks, [Default::default(); 2]);
        assert_eq!((absent.reserved, absent.consumed, absent.sticks, absent.input.buttons), (0, 0, 0, 0));
        let returned_while_held = gate.project(Some((rev, &new)), right, right, sticks, [Default::default(); 2]);
        assert_eq!((returned_while_held.sticks, returned_while_held.input.buttons), (0b10, 0));
        let neutral = gate.project(Some((rev, &new)), 0, 0, sticks, [Default::default(); 2]);
        assert_eq!(neutral.sticks, 0);
        assert_eq!(gate.project(Some((rev, &new)), right, right, sticks, [Default::default(); 2]).input.buttons, T::B.mask());
    }

    #[test]
    fn w52_native_command_gate_or_contributions_and_unique_receipts_rearm_on_exact_scope_loss() {
        use NativeSource as S;use NativeTarget as T;
        let start=ActionDeviceInstant::now();
        let at=|ms|start+ActionDeviceDuration::from_millis(ms);
        let entries=std::collections::BTreeMap::from([(S::RtSoft,T::A)]);
        let program=|id,target,subcommands,activator|NativeCommandProgram{
            commands:vec![NativeCommand{id,target,subcommands,activator}]};
        let commands=NativeCommandBank::from([
            (S::LtSoft,program(1,T::A,vec![T::B],NativeActivator::Press)),
            (S::LeftPadClick,program(2,T::Rt,vec![],NativeActivator::LongPress{hold_ms:300})),
        ]);
        let first=serde_json::json!({"device":"one","set":"Default"});
        let changed=serde_json::json!({"device":"one","set":"Changed"});
        let lease=(1,2,3,4);
        let r7=Some((lease,Some(7),Some((&first,None)),&entries,&commands));
        let r8=Some((lease,Some(8),Some((&first,None)),&entries,&commands));
        let changed_route=Some((lease,Some(8),Some((&changed,None)),&entries,&commands));
        let mut gate=NativeSourceGate::default();
        let left=S::LtSoft.bit();let right=S::RtSoft.bit();let long=S::LeftPadClick.bit();
        assert_eq!(gate.project_programs(r7,left,0,at(0)).buttons,0);
        gate.project_programs(r7,0,0,at(10));
        gate.previous=Some(crate::vpad::VirtualPadState::default());
        let both=gate.project_programs(r7,left|right,0,at(20));
        assert_eq!(both.buttons,T::A.mask()|T::B.mask());
        let mut actual=crate::vpad::VirtualPadState::default();both.apply(&mut actual);
        // Only B is unique to the left source; right's A is shared, never
        // mistaken for a second successful source receipt.
        let witnesses=gate.introduced_targets(Default::default(),actual);
        assert_eq!(witnesses[S::LtSoft as usize],Some(T::B));
        assert_eq!(witnesses[S::RtSoft as usize],None);
        gate.previous=Some(actual);
        let only_right=gate.project_programs(r7,right,0,at(30));
        assert_eq!(only_right.buttons,T::A.mask());
        gate.project_programs(r7,long,0,at(40));
        assert!(!gate.project_programs(r7,long,0,at(190)).full_rt);
        assert!(gate.project_programs(r7,long,0,at(340)).full_rt);
        assert!(!gate.project_programs(r8,long,0,at(350)).full_rt);
        assert!(!gate.project_programs(r8,long,0,at(500)).full_rt);
        gate.project_programs(r8,0,0,at(510));
        assert_eq!(gate.project_programs(r8,left,0,at(520)).buttons,T::A.mask()|T::B.mask());
        assert_eq!(gate.project_programs(changed_route,left,0,at(530)).buttons,0);
        gate.project_programs(changed_route,0,0,at(540));
        gate.project_programs(changed_route,left,left,at(550));
        assert_eq!(gate.project_programs(changed_route,left,0,at(560)).buttons,0);
        gate.project_programs(changed_route,0,0,at(570));
        assert_ne!(gate.project_programs(changed_route,left,0,at(580)).buttons,0);
        // Lost observation, explicit route revocation and held re-entry all
        // return neutral until a physical release.
        assert_eq!(gate.project_programs(changed_route,left,0,at(900)).buttons,0);
        assert_eq!(gate.project_programs(None,left,0,at(910)).buttons,0);
        assert_eq!(gate.project_programs(changed_route,left,0,at(920)).buttons,0);
        gate.project_programs(changed_route,0,0,at(930));
        assert_ne!(gate.project_programs(changed_route,left,0,at(940)).buttons,0);
    }

    #[test]
    fn simulated_virtual_pad_releases_on_loss_rearms_on_generation_and_preserves_other_sources(){
        use NativeSource as S;use NativeTarget as T;
        let cfg=std::collections::BTreeMap::from([(S::LtSoft,T::A),(S::RightStickClick,T::A),(S::LeftPadClick,T::Rt)]);
        let mut gate=NativeSourceGate::default();
        let mut sample=|lease:Option<(u64,u64,u64,u64)>,down:u32| {
            let projection=gate.project(lease.map(|x|(x,&cfg)),down);
            let mut state=crate::vpad::VirtualPadState::default();state.buttons=0x0001;projection.apply(&mut state);state
        };
        let lease=Some((1,2,3,4));assert_eq!(sample(lease,S::LtSoft.bit()).buttons,1);
        sample(lease,0);
        let both=sample(lease,S::LtSoft.bit()|S::LeftPadClick.bit());assert_eq!((both.buttons,both.rt),(0x1001,255));
        assert_eq!(sample(lease,S::RightStickClick.bit()).buttons,0x1001);
        assert_eq!(sample(None,S::RightStickClick.bit()).buttons,1);
        let next=Some((1,2,3,5));assert_eq!(sample(next,S::RightStickClick.bit()).buttons,1);
        sample(next,0);assert_eq!(sample(next,S::RightStickClick.bit()).buttons,0x1001);
        assert_eq!(sample(next,0).buttons,1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn w13_game_override_wins_over_global_off_but_device_gate_wins(){
        use crate::input_config::{GameControllerRuntimeConfig,GyroBehaviorMode};
        let global=gyro::GyroConfig{behavior:gyro::GyroBehavior::Off,..Default::default()};
        let mut game=GameControllerRuntimeConfig{gyro_behavior:GyroBehaviorMode::AsRightStick,..Default::default()};
        assert!(effective_gyro_config(true,global,None).is_none());
        assert_eq!(effective_gyro_config(true,global,Some(&game)).unwrap().behavior,gyro::GyroBehavior::AsRightStick);
        assert!(effective_gyro_config(false,global,Some(&game)).is_none());
        game.gyro_behavior=GyroBehaviorMode::Off;
        assert!(effective_gyro_config(true,global,Some(&game)).is_none());
    }

    #[test]
    fn w23_inherit_retains_global_behavior_without_overriding_device_gate() {
        use crate::input_config::{GameControllerRuntimeConfig, GyroBehaviorMode};
        let game = GameControllerRuntimeConfig { gyro_behavior: GyroBehaviorMode::Inherit, ..Default::default() };
        for behavior in [gyro::GyroBehavior::AsMouse, gyro::GyroBehavior::AsRightStick,
            gyro::GyroBehavior::AsLeftStick, gyro::GyroBehavior::AsDpad] {
            let global = gyro::GyroConfig { behavior, ..Default::default() };
            assert_eq!(effective_gyro_config(true, global, Some(&game)), Some(global));
            assert!(effective_gyro_config(false, global, Some(&game)).is_none());
        }
        assert!(effective_gyro_config(true, gyro::GyroConfig::default(), Some(&game)).is_none());
    }

    #[test]
    fn w13_output_grant_is_exact_and_retired_on_loss() {
        use std::time::{Instant,Duration};
        let mut state=GyroOutputState::default();
        let target=GyroOutputTarget{epoch:1,session:4,app:42,device:9,id:"pad-9".into(),
            expires:Instant::now()+Duration::from_secs(1),relative:None};
        state.target=Some(target.clone());
        assert!(state.valid(42,9,"pad-9",true).is_some());
        assert!(state.valid(42,9,"pad-9",false).is_none());
        assert!(state.valid(42,9,"pad-9",true).is_none());
        state.target=Some(target.clone());
        assert!(state.valid(42,10,"pad-9",true).is_none());
        state.target=Some(target.clone());
        assert!(state.valid(43,9,"pad-9",true).is_none());
        state.target=Some(GyroOutputTarget{expires:Instant::now(),..target});
        assert!(state.valid(42,9,"pad-9",true).is_none());
        assert_eq!(state.receipt,GyroOutputReceipt::Unavailable);
    }

    #[test]
    fn w23_native_companion_route_requires_existing_verified_owner_and_relative_mode() {
        let mouse = Some(gyro::GyroConfig { behavior: gyro::GyroBehavior::AsMouse, ..Default::default() });
        assert!(companion_relative_route(true, false, true, true, mouse));
        assert!(!companion_relative_route(true, true, true, true, mouse));
        assert!(!companion_relative_route(true, false, true, false, mouse));
        assert!(!companion_relative_route(true, false, false, true, mouse));
        assert!(!companion_relative_route(false, false, true, true, mouse));
        assert!(!companion_relative_route(true, false, true, true, None));
        assert!(!companion_relative_route(true, false, true, true,
            Some(gyro::GyroConfig { behavior: gyro::GyroBehavior::AsRightStick, ..Default::default() })));
    }

    #[test]
    fn w23_relative_samples_are_exclusive_to_admitted_current_instance_and_clock() {
        use gyro::{MotionClock, TimedRate};
        let rate = |clock, ns| TimedRate { clock, ns, degrees_per_second: [1.0, 2.0, 3.0] };
        let events = [(9, rate(MotionClock::Sdl, 1), true),
            (9, rate(MotionClock::Sdl, 2), false),
            (10, rate(MotionClock::Sdl, 3), true),
            (9, rate(MotionClock::SdlDevice, 4), true),
            (9, rate(MotionClock::Sdl, 5), true)];
        let evdev = &[rate(MotionClock::Evdev(7), 6), rate(MotionClock::Evdev(7), 7)];
        let selected = gyro_relative_samples(&events, true, 9, evdev, Some(MotionClock::Sdl))
            .map(|s| s.ns).collect::<Vec<_>>();
        assert_eq!(selected, vec![1, 5]);
        assert_eq!(gyro_relative_samples(&events, true, 9, evdev, Some(MotionClock::Evdev(7))).count(), 0);
        let native = gyro_relative_samples(&events, false, 9, evdev, Some(MotionClock::Evdev(7)))
            .map(|s| s.ns).collect::<Vec<_>>();
        assert_eq!(native, vec![6, 7]);
        assert_eq!(gyro_relative_samples(&events, false, 9, evdev, Some(MotionClock::Evdev(8))).count(), 0);
    }

    #[test]
    fn w23_relative_release_cancels_pending_before_accepting_proof() {
        use std::sync::{mpsc, atomic::{AtomicBool, Ordering}};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let (send, proof) = mpsc::sync_channel(1);
        let gate = Arc::new(AtomicBool::new(true));
        let mut state = GyroOutputState {
            target: Some(GyroOutputTarget { epoch: 1, session: 4, app: 42, device: 9,
                id: "pad-9".into(), expires: now + Duration::from_secs(10), relative: None }),
            pending_relative: Some(GyroRelativePending::new(now + Duration::from_secs(1), proof, gate.clone())),
            ..Default::default()
        };
        // A success waiting in the receiver must not be accepted after release.
        send.try_send(Some(now)).unwrap();
        let cfg = gyro::GyroConfig { behavior: gyro::GyroBehavior::AsMouse,
            activation: gyro::GyroActivation::ButtonHold, activation_button_mask: 0x1000,
            ..Default::default() };
        let mut aim = gyro::AimStream::default();
        let mut scope = Some((1, 4, gyro::MotionClock::Sdl));
        aim.configure(42, Some(cfg), gyro::GyroBias::default());
        let (target, current) = state.prepare_aim_scope(&mut aim, &mut scope,
            42, 9, "pad-9", true, Some(gyro::MotionClock::Sdl), true,
            Some(cfg), gyro::GyroTriggerState::default());
        assert!(target.is_some() && !current); // release loses aim, not foreground authority
        assert!(scope.is_none());
        assert!(!gate.load(Ordering::Acquire));
        assert!(state.pending_relative.is_none());
        assert!(state.last_write.is_none());
        assert_eq!(state.receipt, GyroOutputReceipt::Idle);
    }

    #[test]
    fn w53_relative_drive_revalidates_exact_layer_witness_across_wire_and_ack() {
        use gyro::{
            AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState,
            MotionClock, TimedRate,
        };
        use std::sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant};

        let cfg = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            sensitivity: 2.0,
            deadzone_deg_s: 0.0,
            mouse_counts_per_deg: 3.0,
            ..Default::default()
        };
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let stack = |name: &str| vec![name.to_owned()];
        let observed = Arc::new(Mutex::new(Some((1u64, stack("Aim")))));
        let witness = |epoch: u64, name: &str| {
            crate::input_config::NativeRoute::synthetic_native_gyro_layer_witness(
                epoch,
                stack(name),
                Arc::clone(&observed),
            )
        };
        let step = std::cell::Cell::new(0u64);
        let next_sample = || {
            let next = step.get() + 1;
            step.set(next);
            TimedRate {
                clock: MotionClock::Sdl,
                ns: 10_000_000 * next,
                degrees_per_second: [50.0, -100.0, 0.0],
            }
        };

        type QueuedMove = (
            (i32, i32),
            Option<GyroLayerWitness>,
            Arc<AtomicBool>,
            mpsc::SyncSender<Option<Instant>>,
        );
        let setup = |epoch: u64, now: Instant| -> (GyroOutputState, mpsc::Receiver<QueuedMove>) {
            let (tx, rx) = mpsc::channel();
            let sink: GyroTargetRelativeSink = Arc::new(move |dx, dy, layer| {
                let gate = Arc::new(AtomicBool::new(true));
                let (reply, proof) = mpsc::sync_channel(1);
                let deadline = Instant::now() + Duration::from_secs(2);
                tx.send(((dx, dy), layer, gate.clone(), reply)).unwrap();
                Some(GyroRelativePending::new(deadline, proof, gate))
            });
            let mut state = GyroOutputState::default();
            state.observe(42, 9, "pad-9", true);
            state.target = Some(GyroOutputTarget {
                epoch,
                session: 4,
                app: 42,
                device: 9,
                id: "pad-9".into(),
                expires: now + Duration::from_secs(10),
                relative: Some(sink),
            });
            (state, rx)
        };
        let enqueue_once = |state: &mut GyroOutputState,
                            aim: &mut AimStream,
                            scope: &mut Option<(u64, u64, MotionClock)>,
                            sample: TimedRate,
                            layer: Option<GyroLayerWitness>| {
            let (target, current) = state.prepare_aim_scope(
                aim, scope, 42, 9, "pad-9", true, Some(MotionClock::Sdl), true, Some(cfg), held,
            );
            let live = aim.admit_scoped_live(scope.is_some(), current, true, held);
            state.drive_relative(aim, target.as_ref(), live, held, std::iter::once(sample), layer)
        };
        let produce_suspended = |epoch: u64, layer: Option<GyroLayerWitness>| {
            let now = Instant::now();
            let (mut state, rx) = setup(epoch, now);
            let mut aim = AimStream::default();
            aim.configure(42, Some(cfg), Default::default());
            let mut scope = None;
            assert!(enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), layer.clone()));
            assert!(rx.try_recv().is_err());
            assert!(enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), layer.clone()));
            assert!(rx.try_recv().is_err());
            assert!(enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), layer));
            let queued = rx.try_recv().expect("non-zero relative move enqueued");
            assert_eq!(queued.0, (6, -3));
            (state, aim, scope, queued)
        };
        let wire_consume = |queued: QueuedMove, delivered: &mut Vec<(i32, i32)>| -> bool {
            let (delta, layer, gate, reply) = queued;
            let allowed = gate.load(Ordering::Acquire) && layer.as_ref().is_none_or(|w| w());
            if allowed {
                delivered.push(delta);
                let _ = reply.try_send(Some(Instant::now()));
                true
            } else {
                gate.store(false, Ordering::Release);
                let _ = reply.try_send(None);
                false
            }
        };

        // Suspended A -> Off, A -> Stick, and A -> B -> A all reject wire delivery and positive ACK.
        for transition in [
            vec![(2u64, "Off")],
            vec![(2u64, "Stick")],
            vec![(2u64, "Menu"), (3u64, "Aim")],
        ] {
            *observed.lock().unwrap() = Some((1, stack("Aim")));
            let (mut state, _aim, _scope, queued) = produce_suspended(1, Some(witness(1, "Aim")));
            for (next_epoch, next_layer) in transition {
                *observed.lock().unwrap() = Some((next_epoch, stack(next_layer)));
            }
            let mut delivered = Vec::new();
            assert!(!wire_consume(queued, &mut delivered));
            assert!(delivered.is_empty());
            assert!(!state.settle_relative(Instant::now(), false));
            assert!(state.pending_relative.is_none() && state.last_write.is_none());
            assert_eq!(state.receipt, GyroOutputReceipt::Unavailable);
        }

        // Contended layer witness fails closed immediately without waiting on any lock.
        *observed.lock().unwrap() = Some((1, stack("Aim")));
        let (mut state, _aim, _scope, queued) = produce_suspended(2, Some(witness(1, "Aim")));
        {
            let _busy = observed.lock().unwrap();
            let mut delivered = Vec::new();
            assert!(!wire_consume(queued, &mut delivered));
            assert!(delivered.is_empty());
            assert!(!state.settle_relative(Instant::now(), false));
            assert!(state.last_write.is_none());
        }

        // Even an already-queued worker ACK cannot settle once the exact layer retires.
        *observed.lock().unwrap() = Some((1, stack("Aim")));
        let (mut state, _aim, _scope, (_, _, _, reply)) = produce_suspended(3, Some(witness(1, "Aim")));
        reply.try_send(Some(Instant::now())).unwrap();
        *observed.lock().unwrap() = Some((2, stack("Off")));
        assert!(!state.settle_relative(Instant::now(), false));
        assert!(state.pending_relative.is_none() && state.last_write.is_none());
        assert_eq!(state.receipt, GyroOutputReceipt::Unavailable);

        // Fresh same-layer A heartbeat delivers and records TargetRelativeEnqueued.
        *observed.lock().unwrap() = Some((1, stack("Aim")));
        let (mut state, _aim, _scope, queued) = produce_suspended(4, Some(witness(1, "Aim")));
        *observed.lock().unwrap() = Some((1, stack("Aim")));
        let mut delivered = Vec::new();
        assert!(wire_consume(queued, &mut delivered));
        assert_eq!(delivered, vec![(6, -3)]);
        assert!(state.settle_relative(Instant::now(), false));
        assert_eq!(state.last_write.unwrap().kind, GyroWriteKind::TargetRelativeEnqueued);

        // Genuine re-entry on new layer epoch 3 (after A -> B -> A) recovers with a new request.
        *observed.lock().unwrap() = Some((3, stack("Aim")));
        let (mut state, _aim, _scope, queued) = produce_suspended(5, Some(witness(3, "Aim")));
        let mut delivered = Vec::new();
        assert!(wire_consume(queued, &mut delivered));
        assert_eq!(delivered, vec![(6, -3)]);
        assert!(state.settle_relative(Instant::now(), false));
        assert_eq!(state.last_write.unwrap().kind, GyroWriteKind::TargetRelativeEnqueued);

        // Legacy/non-layered sole-device path (layer_current = None) remains intact.
        *observed.lock().unwrap() = None;
        let (mut state, _aim, _scope, queued) = produce_suspended(6, None);
        assert!(queued.1.is_none());
        let mut delivered = Vec::new();
        assert!(wire_consume(queued, &mut delivered));
        assert_eq!(delivered, vec![(6, -3)]);
        assert!(state.settle_relative(Instant::now(), false));
        assert_eq!(state.last_write.unwrap().kind, GyroWriteKind::TargetRelativeEnqueued);

        // A stale witness at enqueue boundary rejects before touching the sink.
        *observed.lock().unwrap() = Some((1, stack("Aim")));
        let now = Instant::now();
        let (mut state, rx) = setup(7, now);
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg), Default::default());
        let mut scope = None;
        assert!(enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), Some(witness(1, "Aim"))));
        assert!(enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), Some(witness(1, "Aim"))));
        *observed.lock().unwrap() = Some((2, stack("Off")));
        assert!(!enqueue_once(&mut state, &mut aim, &mut scope, next_sample(), Some(witness(1, "Aim"))));
        assert!(rx.try_recv().is_err());
        assert!(state.target.is_none() && state.pending_relative.is_none());
    }

    #[test]
    fn w39_gated_virtual_projection_requires_post_press_new_report_and_preserves_physical_axes() {
        let cfg=gyro::GyroConfig {behavior:gyro::GyroBehavior::AsRightStick,
            activation:gyro::GyroActivation::ButtonHold,activation_button_mask:0x1000,
            deadzone_deg_s:0.,stick_full_scale_deg_s:90.,..Default::default()};
        let mut aim=gyro::AimStream::default();
        let held=gyro::GyroTriggerState {button_hold:true,..Default::default()};
        let release=gyro::GyroTriggerState::default();
        let base=crate::vpad::VirtualPadState {rx:500,ry:-250,..Default::default()};
        let rate=[0.,-45.,0.];
        aim.configure(42,Some(cfg),gyro::GyroBias::default());
        let project=|aim:&mut gyro::AimStream,owned,fresh,trigger| {
            let mut state=base;
            if aim.admit_live(owned,fresh,trigger) {
                if let Some(output)=aim.gamepad(Some(rate),trigger) {
                    apply_gyro_projection(output,&mut state);
                }
            }
            state
        };
        assert_eq!(project(&mut aim,true,true,held),base); // activation batch retired
        assert_eq!(project(&mut aim,true,false,held),base); // cached value is not proof
        let rotating=project(&mut aim,true,true,held);
        assert!(rotating.rx>base.rx && rotating.ry==base.ry);
        // Final native write checks apply even with no scoped tuning entry
        // (scoped_current=true in that case). An old projection is not proof.
        assert!(gyro_write_boundary_current(true,false,true,true));
        for (connected,inspecting,game_matches,scoped_current) in [
            (false,false,true,true),(true,true,true,true),(true,false,false,true),(true,false,true,false),
        ] {
            assert!(!gyro_write_boundary_current(connected,inspecting,game_matches,scoped_current));
        }
        assert_eq!(project(&mut aim,true,false,held),rotating); // current timed held report
        assert_eq!(project(&mut aim,true,false,release),base);
        assert_eq!(project(&mut aim,true,false,held),base);
        assert_eq!(project(&mut aim,true,true,held),rotating);
        assert_eq!(project(&mut aim,false,true,held),base); // revoked endpoint
        assert_eq!(project(&mut aim,true,true,held),base);
        assert_eq!(project(&mut aim,true,true,held),rotating);
        // Profile/bias replacement cannot retain the old deflection.
        aim.configure(42,Some(gyro::GyroConfig {behavior:gyro::GyroBehavior::AsLeftStick,..cfg}),
            gyro::GyroBias {offset_deg_s:rate,calibrated:true});
        assert_eq!(project(&mut aim,true,true,held),base);
        assert_eq!(project(&mut aim,true,true,held),base); // actual stationary corrected sample
    }

    #[test]
    fn w44_replaced_live_gyro_scope_requires_a_post_boundary_fresh_report() {
        use gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState, MotionClock};
        use std::time::{Duration, Instant};

        for activation in [GyroActivation::AlwaysOn, GyroActivation::ButtonHold] {
            for behavior in [GyroBehavior::AsMouse, GyroBehavior::AsRightStick] {
                let cfg = GyroConfig { behavior, activation, activation_button_mask: 0x1000,
                    deadzone_deg_s: 0.0, ..Default::default() };
                let mut state = GyroOutputState {
                    target: Some(GyroOutputTarget {
                        epoch: 1, session: 4, app: 42, device: 9, id: "pad-9".into(),
                        expires: Instant::now() + Duration::from_secs(60), relative: None,
                    }),
                    ..Default::default()
                };
                let mut aim = AimStream::default();
                aim.configure(42, Some(cfg), Default::default());
                let mut scope = Some((1, 4, MotionClock::Sdl));
                let trigger = GyroTriggerState { button_hold: true, ..Default::default() };
                // Identical short-circuit order to the native vpad and
                // companion production callsites, with no output sink.
                let tick = |state: &mut GyroOutputState, aim: &mut AimStream,
                            scope: &mut Option<(u64, u64, MotionClock)>, clock, fresh| {
                    let (target, current) = state.prepare_aim_scope(aim, scope, 42, 9, "pad-9",
                        true, Some(clock), fresh, Some(cfg), trigger);
                    assert!(target.is_some());
                    aim.admit_live(scope.is_some(), fresh, trigger) && current
                };

                let _ = tick(&mut state, &mut aim, &mut scope, MotionClock::Sdl, true);
                assert!(tick(&mut state, &mut aim, &mut scope, MotionClock::Sdl, true));
                assert!(tick(&mut state, &mut aim, &mut scope, MotionClock::Sdl, false));
                // Each independent replacement must retire Active, even
                // when the scope-registration batch contains a fresh report.
                for (epoch, session, clock) in [
                    (2, 4, MotionClock::Sdl),
                    (2, 5, MotionClock::Sdl),
                    (2, 5, MotionClock::SdlDevice),
                ] {
                    let target = state.target.as_mut().unwrap();
                    target.epoch = epoch;
                    target.session = session;
                    assert!(!tick(&mut state, &mut aim, &mut scope, clock, true));
                    assert!(!tick(&mut state, &mut aim, &mut scope, clock, false));
                    assert!(!tick(&mut state, &mut aim, &mut scope, clock, false));
                    assert!(tick(&mut state, &mut aim, &mut scope, clock, true));
                    assert!(tick(&mut state, &mut aim, &mut scope, clock, false));
                }
            }
        }
    }

    #[test]
    fn w37_stick_release_and_reactivation_do_not_reuse_cached_motion() {
        use gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState, MotionClock};
        use std::time::{Duration, Instant};

        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            ..Default::default()
        };
        let mut state = GyroOutputState {
            target: Some(GyroOutputTarget {
                epoch: 1, session: 4, app: 42, device: 9, id: "pad-9".into(),
                expires: Instant::now() + Duration::from_secs(60), relative: None,
            }),
            ..Default::default()
        };
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg), Default::default());
        let clock = MotionClock::SdlDevice;
        let mut scope = Some((1, 4, clock));
        let physical = crate::vpad::VirtualPadState { rx: 500, ry: -250, ..Default::default() };
        let mut tick = |button_hold, fresh| {
            let trigger = GyroTriggerState { button_hold, ..Default::default() };
            let (target, current) = state.prepare_aim_scope(&mut aim, &mut scope, 42, 9,
                "pad-9", true, Some(clock), fresh, Some(cfg), trigger);
            assert!(target.is_some());
            let mut out = physical;
            if aim.admit_scoped_live(scope.is_some(), current, fresh, trigger)
                && let Some(output) = aim.gamepad(Some([0., -45., 0.]), trigger)
            {
                apply_gyro_projection(output, &mut out);
            }
            out
        };

        assert_eq!(tick(true, true), physical); // first observed press retires this batch
        assert!(tick(true, true).rx > physical.rx);
        assert_eq!(tick(false, false), physical);
        assert_eq!(tick(true, false), physical); // cached report from the old hold
        assert_eq!(tick(true, true), physical); // new anchor
        assert_eq!(tick(true, false), physical); // no fresh post-anchor motion
        assert!(tick(true, true).rx > physical.rx);
        assert!(tick(true, false).rx > physical.rx);
    }

    #[test]
    fn w53_m29f_sdl_button_value_brackets_capability_mapping_and_instance() {
        let a = Some((9, "a:b0,"));
        let b = Some((9, "a:b3,"));
        let reconnect = Some((10, "a:b0,"));
        for (expected, before, after, down, reads, want) in [
            (9, a, a, false, 1, Some(false)), (9, a, a, true, 1, Some(true)),
            (9, None, a, false, 0, None), // false while absent is not a release
            (9, a, None, false, 1, None), // disconnected or lost HasButton
            (9, a, b, false, 1, None),   // still capable, but a different binding
            (9, a, reconnect, false, 1, None),
            (9, reconnect, reconnect, false, 0, None),
            (0, a, a, false, 0, None),
        ] {
            let mut ends = [before, after].into_iter();
            let mut count = 0;
            let out = fenced_gyro_button_value(expected,
                || ends.next().unwrap().map(|(instance, map)| SdlButtonSource {
                    instance, mapping: map.into(),
                }),
                || { count += 1; down });
            assert_eq!((count, out.map(|(_, held)| held)), (reads, want));
        }
    }

    #[test]
    fn w53_m29f_sdl_reverse_retires_stale_hold_and_rearms_only_with_fresh_motion() {
        use gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState};
        let mask = 0x0200;
        let cfg = GyroConfig { behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonNotHeld, activation_button_mask: mask,
            deadzone_deg_s: 0.0, ..Default::default() };
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg), Default::default());
        let mut reverse = ReverseGyroButton::default();
        let a = Some((9, "rightshoulder:b5,"));
        let b = Some((9, "rightshoulder:b9,"));
        let new_pad = Some((10, "rightshoulder:b9,"));
        let mut tick = |expected, before: Option<(u32, &str)>, after: Option<(u32, &str)>,
                        bulk, down, fresh| {
            let mut trigger = GyroTriggerState::from_live_input(
                &LiveInput { raw_buttons: bulk, ..Default::default() }, false, mask);
            let mut ends = [before, after].into_iter();
            reverse.apply(&mut trigger, Some(cfg), |bit| {
                assert_eq!(bit, mask);
                fenced_gyro_button_value(expected, || ends.next().unwrap().map(|(instance, map)|
                    SdlButtonSource { instance, mapping: map.into() }), || down)
            });
            let physical = crate::vpad::VirtualPadState { rx: 500, ry: -250, ..Default::default() };
            let mut out = physical;
            if aim.admit_scoped_live(true, true, fresh, trigger)
                && let Some(output) = aim.gamepad(Some([0.0, -45.0, 0.0]), trigger)
            {
                apply_gyro_projection(output, &mut out);
            }
            (trigger.observed_button_mask, trigger.button_hold, out != physical)
        };
        // An earlier batch false cannot override a currently observed hold.
        assert_eq!(tick(9, a, a, 0, true, true), (mask, true, false));
        assert_eq!(tick(9, a, a, mask, false, true), (mask, false, false));
        assert_eq!(tick(9, a, a, mask, false, true), (mask, false, true));
        assert_eq!(tick(9, a, b, 0, false, false), (0, false, false));
        assert_eq!(tick(9, b, b, 0, false, false), (mask, false, false));
        assert_eq!(tick(9, b, b, 0, false, false), (mask, false, false));
        assert_eq!(tick(9, b, b, 0, false, true), (mask, false, true));
        // Remapped entirely between two valid polls: neutral despite a fresh report.
        assert_eq!(tick(9, a, a, 0, false, true), (0, false, false));
        assert_eq!(tick(9, a, a, 0, false, true), (mask, false, false));
        assert_eq!(tick(9, a, a, 0, false, true), (mask, false, true));
        assert_eq!(tick(9, a, None, 0, false, true), (0, false, false));
        assert_eq!(tick(9, new_pad, new_pad, 0, false, true), (0, false, false));
        assert_eq!(tick(10, new_pad, new_pad, 0, false, false), (mask, false, false));
        assert_eq!(tick(10, new_pad, new_pad, 0, false, true), (mask, false, true));
    }

    #[test]
    fn w53_m28u_reverse_stick_clears_projection_on_hold_unobserved_and_disabled_route() {
        use gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState, MotionClock};
        use std::time::{Duration, Instant};
        let mask=0x0200;
        let base=GyroConfig{behavior:GyroBehavior::AsRightStick,deadzone_deg_s:0.0,..Default::default()};
        let gate=ScopedGyroGate{activation:GyroActivation::ButtonNotHeld,button_mask:mask};
        let cfg=gyro_with_scoped_gate(Some(base),Some(gate),
            GyroActivationCapabilities::default(),GyroOutputCapability::NativePad).unwrap();
        assert_eq!(cfg.activation, GyroActivation::ButtonNotHeld);
        let mut missing=GyroTriggerState::from_live_input(&LiveInput::default(),false,mask);
        let mut reverse = ReverseGyroButton::default();
        reverse.apply(&mut missing, Some(cfg), |seen| { assert_eq!(seen, mask); None });
        assert!(!cfg.activation_active(missing));
        let mut available=GyroTriggerState::from_live_input(&LiveInput::default(),false,mask);
        reverse.apply(&mut available, Some(cfg), |seen| {
            assert_eq!(seen, mask);
            Some((SdlButtonSource { instance: 9, mapping: "map-a".into() }, false))
        });
        assert!(cfg.activation_active(available));
        let mut positive=GyroTriggerState::from_live_input(&LiveInput{raw_buttons:mask,..Default::default()},false,mask);
        let old=GyroConfig{activation:GyroActivation::ButtonHold,..cfg};
        reverse.apply(&mut positive, Some(old), |_| panic!("old gate unchanged"));
        assert!(old.activation_active(positive));
        assert!(gyro_with_scoped_gate(Some(base),Some(gate),
            GyroActivationCapabilities::default(),GyroOutputCapability::RelativeOnly).is_none());
        let mut state=GyroOutputState{target:Some(GyroOutputTarget{
            epoch:1,session:4,app:42,device:9,id:"pad-9".into(),
            expires:Instant::now()+Duration::from_secs(60),relative:None,
        }),..Default::default()};
        let mut aim=AimStream::default();
        aim.configure(42,Some(cfg),Default::default());
        let clock=MotionClock::SdlDevice;
        let mut scope=Some((1,4,clock));
        let physical=crate::vpad::VirtualPadState{rx:500,ry:-250,..Default::default()};
        let mut tick=|raw:Option<u16>,fresh,config:Option<GyroConfig>| {
            let trigger=raw.map(|raw_buttons|GyroTriggerState::from_live_input(
                &LiveInput{raw_buttons,..Default::default()},false,mask)).unwrap_or_default();
            aim.configure(42,config,Default::default());
            let (_,current)=state.prepare_aim_scope(&mut aim,&mut scope,42,9,"pad-9",true,
                Some(clock),fresh,config,trigger);
            let mut out=physical;
            if aim.admit_scoped_live(scope.is_some(),current,fresh,trigger)
                && let Some(output)=aim.gamepad(Some([0.,-45.,0.]),trigger)
            {
                apply_gyro_projection(output,&mut out);
            }
            out
        };
        assert_eq!(tick(Some(0),true,Some(cfg)),physical);
        assert!(tick(Some(0),true,Some(cfg)).rx>physical.rx);
        assert_eq!(tick(Some(mask),false,Some(cfg)),physical);
        assert_eq!(tick(Some(0),false,Some(cfg)),physical);
        assert_eq!(tick(Some(0),true,Some(cfg)),physical);
        assert!(tick(Some(0),true,Some(cfg)).rx>physical.rx);
        assert_eq!(tick(None,false,Some(cfg)),physical);
        assert_eq!(tick(Some(0),true,Some(cfg)),physical);
        assert!(tick(Some(0),true,Some(cfg)).rx>physical.rx);
        assert_eq!(tick(Some(0),true,None),physical);
        assert_eq!(tick(Some(0),false,Some(cfg)),physical);
    }

    #[test]
    fn w46_always_on_native_scope_requires_report_after_source_and_calibration_boundary() {
        use gyro::{AimStream, GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState, MotionClock};
        use std::time::{Duration, Instant};
        let target = |epoch| GyroOutputTarget {
            epoch, session: 4, app: 42, device: 9, id: "pad-9".into(),
            expires: Instant::now() + Duration::from_secs(60), relative: None,
        };
        let mut state = GyroOutputState { target: Some(target(1)), ..Default::default() };
        let config = GyroConfig { behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::AlwaysOn, deadzone_deg_s: 0.0,
            stick_full_scale_deg_s: 90.0, ..Default::default() };
        let mut aim = AimStream::default();
        aim.configure(42, Some(config), Default::default());
        let mut scope = None;
        let physical = crate::vpad::VirtualPadState { rx: 500, ry: -250, ..Default::default() };
        let tick = |state: &mut GyroOutputState, aim: &mut AimStream, scope: &mut Option<(u64, u64, MotionClock)>,
                    ready: bool, clock: Option<MotionClock>, fresh: bool| {
            let trigger = GyroTriggerState::default();
            let (_, current) = state.prepare_aim_scope(aim, scope, 42, 9,
                "pad-9", ready, clock, fresh, Some(config), trigger);
            let mut out = physical;
            if aim.admit_scoped_live(scope.is_some(), current, fresh, trigger)
                && let Some(output) = aim.gamepad(Some([0., -45., 0.]), trigger)
            {
                apply_gyro_projection(output, &mut out);
            }
            out
        };
        let a = Some(MotionClock::SdlDevice);
        let b = Some(MotionClock::Evdev(4));
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, a, true), physical);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, a, false), physical);
        assert!(tick(&mut state, &mut aim, &mut scope, true, a, true).rx > physical.rx);
        assert!(tick(&mut state, &mut aim, &mut scope, true, a, false).rx > physical.rx);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, true), physical);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, false), physical);
        assert!(tick(&mut state, &mut aim, &mut scope, true, b, true).rx > physical.rx);

        // The inspection/calibration/no-report boundary revokes the actual
        // output lease, not physical stick axes or a previously committed bias.
        assert_eq!(tick(&mut state, &mut aim, &mut scope, false, None, false), physical);
        assert!(scope.is_none() && state.target.is_none());
        state.target = Some(target(2));
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, false), physical);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, true), physical);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, false), physical);
        assert!(tick(&mut state, &mut aim, &mut scope, true, b, true).rx > physical.rx);

        assert!(aim.configure(42, Some(config), gyro::GyroBias {
            offset_deg_s: [0., -45., 0.], calibrated: true,
        }));
        scope = None;
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, true), physical);
        assert_eq!(tick(&mut state, &mut aim, &mut scope, true, b, true), physical);
    }

    #[test]
    fn w37_output_boundary_cancels_pending_and_reanchors_replacement() {
        use gyro::{AimStream, GyroBehavior, GyroConfig, GyroTriggerState, MotionClock, TimedRate};
        use std::sync::{atomic::{AtomicBool, Ordering}, mpsc};
        use std::time::{Duration, Instant};

        let now = Instant::now();
        for context_current in [false, true] {
            let (_send, proof) = mpsc::sync_channel(1);
            let gate = Arc::new(AtomicBool::new(true));
            let mut state = GyroOutputState {
                target: Some(GyroOutputTarget {
                    epoch: 1, session: 4, app: 42, device: 9, id: "pad-9".into(),
                    expires: if context_current { now } else { now + Duration::from_secs(60) },
                    relative: None,
                }),
                pending_relative: Some(GyroRelativePending::new(now + Duration::from_secs(1), proof, gate.clone())),
                ..Default::default()
            };
            let mut aim = AimStream::default();
            let mut scope = Some((1, 4, MotionClock::Sdl));
            let mouse = GyroConfig { behavior: GyroBehavior::AsMouse, deadzone_deg_s: 0., ..Default::default() };
            aim.configure(42, Some(mouse), Default::default());
            let trigger = GyroTriggerState::default();
            let sample = |ns| TimedRate { clock: MotionClock::Sdl, ns, degrees_per_second: [0., -8., 0.] };
            assert!(aim.relative_batch([sample(1), sample(50_000_001)].into_iter(), trigger).is_empty());
            assert!(state.revoke_aim_if_stale(&mut aim, &mut scope, context_current, now));
            assert!(!gate.load(Ordering::Acquire));
            assert!(state.target.is_none() && state.pending_relative.is_none() && scope.is_none());
            assert!(aim.relative_batch([sample(100_000_001), sample(150_000_001)].into_iter(), trigger).is_empty());
        }
    }

    #[test]
    fn w13_virtual_gyro_projection_preserves_physical_and_centers_after_revocation() {
        let base=crate::vpad::VirtualPadState {rx:500,ry:-250,..Default::default()};
        let mut current=base;
        apply_gyro_projection(gyro::GyroOutput::RightStick{x:0.5,y:-0.25},&mut current);
        assert!(current.rx>base.rx && current.ry<base.ry);
        current=base;
        assert_eq!(current,base);
    }

    use super::*;
    use shm::FAMILY_ALL;

    fn w19_sdl_ui_rate(ns: u64, clock: gyro::MotionClock) -> gyro::TimedRate {
        gyro::TimedRate {
            clock,
            ns,
            degrees_per_second: [10.0, -4.0, 0.5],
        }
    }

    #[test]
    fn ui_w19_sdl_timed_report_survives_missing_and_failed_poll() {
        let received_at = std::time::Instant::now();
        let mut cache = gyro::FreshSdlRates::default();
        let rate = w19_sdl_ui_rate(19, gyro::MotionClock::SdlDevice);
        assert!(cache.accept(rate, received_at));

        let accel = [0.0, 9.8, 0.0];
        for (sensors, expected_accel) in [
            (sdl_dyn::SensorPoll::default(), None),
            (sdl_dyn::SensorPoll::from_reads(true, accel, false, [0.0; 3]), Some(accel)),
            (sdl_dyn::SensorPoll::from_reads(true, [f32::NAN; 3], false, [1.0; 3]), None),
        ] {
            assert!(sensors.legacy_motion.is_none());
            let motion = selected_sdl_gyro_report(
                cache.current_report(received_at), Some(7), sensors.acceleration, received_at,
            ).unwrap();
            assert_eq!(motion.acceleration, expected_accel);
            assert_eq!(motion.rate_deg_s, rate.degrees_per_second);
            assert_eq!(motion.stamp, GyroReportStamp {
                source: GyroReportSource::SdlDevice,
                generation: 7,
                timestamp_ns: 19,
                received_at,
            });

            let cal = PadCalibration { gyro_enabled: true, gyro_sensitivity: 2.0, ..Default::default() };
            let mut live = build_live_input_runtime(
                0, false, false, [false; 4], 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                motion.acceleration.unwrap_or_default(), motion.rate_deg_s, true, &cal,
                &haptics::ControllerErgonomicsProfile::default(),
                gyro::GyroBias { offset_deg_s: [1.0, -1.0, 0.5], calibrated: true }, None, None,
            );
            live.set_raw_gyro_report(Some(motion.stamp));
            live.gyro = live.gyro.map(f32::to_radians);
            assert!(live.has_motion);
            assert_eq!(live.accel, expected_accel.unwrap_or_default());
            assert_eq!(live.raw_gyro, rate.degrees_per_second);
            assert_eq!(live.gyro, [18.0_f32, -6.0, 0.0].map(f32::to_radians));
            assert_eq!(live.raw_gyro_report, Some(motion.stamp));

            // Keep the existing emission filter: a disabled/no-motion
            // consumer cannot acquire calibration merely from the stamp.
            let mut disabled = LiveInput::default();
            disabled.set_raw_gyro_report(Some(motion.stamp));
            assert!(disabled.raw_gyro_report.is_none());
        }
    }

    #[test]
    fn ui_w19_sdl_timed_report_never_uses_poll_only_or_stale_input() {
        let now = std::time::Instant::now();
        let sensor_poll = sdl_dyn::SensorPoll::from_reads(true, [0.0, 9.8, 0.0], true, [0.2; 3]);
        assert!(sensor_poll.legacy_motion.is_some());
        assert!(selected_sdl_gyro_report(None, Some(7), sensor_poll.acceleration, now).is_none());

        let rate = w19_sdl_ui_rate(4, gyro::MotionClock::Sdl);
        let timed = Some((rate, now));
        assert!(selected_sdl_gyro_report(timed, None, None, now).is_none());
        assert!(selected_sdl_gyro_report(timed, Some(0), None, now).is_none());
        assert!(selected_sdl_gyro_report(
            Some((w19_sdl_ui_rate(4, gyro::MotionClock::Evdev(5)), now)),
            Some(7), None, now,
        ).is_none());
        assert!(selected_sdl_gyro_report(
            Some((w19_sdl_ui_rate(0, gyro::MotionClock::Sdl), now)), Some(7), None, now,
        ).is_none());
        assert!(selected_sdl_gyro_report(timed, Some(7), None, now + GYRO_REPORT_MAX_AGE).is_none());
        assert!(selected_sdl_gyro_report(
            timed, Some(7), None, now + std::time::Duration::from_millis(149),
        ).is_some());
    }

    #[test]
    fn ui_w19_sdl_timed_report_repeats_do_not_add_or_renew_tickets() {
        let start = std::time::Instant::now();
        for frame_ms in [8, 16, 33] {
            let mut cache = gyro::FreshSdlRates::default();
            let mut last_stamp = None;
            let mut independent = 0;
            for ns in 1..=120 {
                let at = start + std::time::Duration::from_millis(ns * 6 * frame_ms);
                let rate = w19_sdl_ui_rate(ns, gyro::MotionClock::Sdl);
                assert!(cache.accept(rate, at));
                let motion = selected_sdl_gyro_report(cache.current_report(at), Some(7), None, at).unwrap();
                assert_ne!(last_stamp, Some(motion.stamp));
                last_stamp = Some(motion.stamp);
                independent += 1;
                for repeat in 1..=5 {
                    let later = at + std::time::Duration::from_millis(repeat * frame_ms);
                    assert!(!cache.accept(rate, later));
                    if let Some(held) = selected_sdl_gyro_report(cache.current_report(later), Some(7), None, later) {
                        assert_eq!(held.stamp, motion.stamp);
                        assert_eq!(held.rate_deg_s, motion.rate_deg_s);
                    } else {
                        assert!(later - at >= GYRO_REPORT_MAX_AGE);
                    }
                }
                if ns > 1 {
                    assert!(!cache.accept(w19_sdl_ui_rate(ns - 1, gyro::MotionClock::Sdl), at));
                }
            }
            assert_eq!(independent, 120);
        }
    }

    #[test]
    fn ui_w19_sdl_timed_report_retires_clock_and_endpoint_identity() {
        let now = std::time::Instant::now();
        let mut first = gyro::FreshSdlRates::default();
        let mut replacement = gyro::FreshSdlRates::default();
        let old_event = w19_sdl_ui_rate(7, gyro::MotionClock::Sdl);
        assert!(first.accept(old_event, now));
        let old = selected_sdl_gyro_report(first.current_report(now), Some(7), None, now).unwrap();
        assert!(selected_sdl_gyro_report(replacement.current_report(now), Some(8), None, now).is_none());

        assert!(first.accept(w19_sdl_ui_rate(2, gyro::MotionClock::SdlDevice), now));
        assert!(first.take_clock_change());
        let new_clock = selected_sdl_gyro_report(first.current_report(now), Some(7), None, now).unwrap();
        assert!(!new_clock.stamp.same_stream(old.stamp));
        first.discard();
        assert!(!first.accept(old_event, now));
        assert!(selected_sdl_gyro_report(first.current_report(now), Some(7), None, now).is_none());

        assert!(replacement.accept(old_event, now));
        let new_endpoint = selected_sdl_gyro_report(replacement.current_report(now), Some(8), None, now).unwrap();
        assert!(!new_endpoint.stamp.same_stream(old.stamp));
    }

    #[test]
    fn passive_observers_do_not_evict_one_another_and_drop_stops_delivery() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let bus = PassiveBus::default();
        let n = Arc::new(AtomicUsize::new(0));
        let callback = |n: Arc<AtomicUsize>| Arc::new(move |_: &DetectionSnapshot| {
            n.fetch_add(1, Ordering::Relaxed);
        }) as Arc<PassiveListener>;
        let a = bus.attach(callback(n.clone()));
        let b = bus.attach(callback(n.clone()));
        bus.notify(&DetectionSnapshot::default());
        drop(a);
        bus.notify(&DetectionSnapshot::default());
        drop(b);
        bus.notify(&DetectionSnapshot::default());
        assert_eq!(n.load(Ordering::Relaxed), 3);
        assert!(!bus.active.load(Ordering::Acquire));
    }

    #[test]
    fn replacement_or_reconnect_releases_preheld_buttons_without_replaying_them() {
        let state = |id, buttons, paddles| shm::State { device_id: id, buttons, paddles, ..Default::default() };
        let mut slot = PublishedSlot::default();
        slot.next(state(4, 0, 0));
        let old = slot.next(state(4, 3, 1));
        assert_eq!(old.buttons, 3);
        let new = slot.next(state(7, 3, 1));
        assert_ne!(old.packet, new.packet);
        assert_eq!((new.buttons, new.paddles), (0, 0));
        assert_eq!(slot.next(state(7, 6, 3)).buttons, 4);
        slot.next(state(7, 0, 0));
        assert_eq!(slot.next(state(7, 2, 1)).buttons, 2);
        slot.release();
        assert_eq!(slot.next(state(7, 2, 1)).buttons, 0);
    }


    #[test]
    fn touchpad_pulse_routes_each_strength_to_requested_motors() {
        for (kind, strength, ms) in [
            (TouchpadHaptic::KeyCross, 0x3000, 14),
            (TouchpadHaptic::PressClick, 0x8500, 28),
            (TouchpadHaptic::LongPress, 0xB000, 42),
        ] {
            assert_eq!(kind.pulse(HapticSide::Left), (strength, 0, ms));
            assert_eq!(kind.pulse(HapticSide::Right), (0, strength, ms));
            assert_eq!(kind.pulse(HapticSide::Both), (strength, strength, ms));
        }
    }

    #[test]
    fn haptic_queue_coalesces_crossings_and_prioritizes_clicks() {
        use HapticSide::*;
        use TouchpadHaptic::*;
        let mut q = HapticQueue::default();
        let now = std::time::Instant::now();
        let request = |side, kind| HapticIntent { side, kind, origin: HapticOrigin::GlobalUi };
        q.push(request(Left, KeyCross), now);
        q.push(request(Both, KeyCross), now);
        q.push(request(Both, KeyCross), now);
        q.push(request(Left, KeyCross), now + std::time::Duration::from_millis(28));
        assert_eq!(q.pending.len(), 2);
        assert_eq!(q.pending.pop_front(), Some(request(Left, KeyCross)));
        assert_eq!(q.pending.pop_front(), Some(request(Right, KeyCross)));
        q.push(request(Both, KeyCross), now + std::time::Duration::from_millis(29));
        assert_eq!(q.pending.front(), Some(&request(Both, KeyCross)));
        for _ in 0..15 { q.push(request(Left, PressClick), now); }
        q.push(request(Right, LongPress), now);
        assert_eq!(q.pending.len(), 16);
        assert_eq!(q.pending.front(), Some(&request(Left, PressClick)));
        assert_eq!(q.pending.back(), Some(&request(Right, LongPress)));
    }

    #[test]
    fn keyboard_haptic_gain_is_independent_in_sdl_and_hidraw_and_global_off_still_wins() {
        use haptics::HapticUiStrength::{High, Low, Medium, Off};
        use HapticSide::{Both, Left, Right};
        use TouchpadHaptic::{KeyCross, LongPress, PressClick};
        for kind in [KeyCross, PressClick, LongPress] {
            for side in [Left, Right, Both] {
                let keyboard = |strength| HapticIntent { side, kind, origin: HapticOrigin::Keyboard(strength, 12) };
                let ordinary = HapticIntent { side, kind, origin: HapticOrigin::GlobalUi };
                let (left, right, ms) = kind.pulse(side);
                assert!(keyboard(Off).prepare(Medium, 12, 0).is_none());
                assert!(keyboard(High).prepare(Off, 12, 0).is_none());
                assert!(keyboard(High).prepare(High, 13, 0).is_none());
                assert!(ordinary.prepare(Off, 12, 0).is_none());
                let [low, medium, high] = [Low, Medium, High].map(|level| {
                    let output = keyboard(level).prepare(Medium, 12, 0).unwrap();
                    for global in [Low, High] {
                        let another = keyboard(level).prepare(global, 12, 0).unwrap();
                        assert_eq!(output.motors, another.motors);
                    }
                    assert_eq!(output.motors, scale_haptic_pulse((left, right, ms), level).unwrap());
                    assert_eq!((output.side, output.kind), (side, kind));
                    output
                });
                assert!(low.motors.0.max(low.motors.1) < medium.motors.0.max(medium.motors.1));
                assert!(medium.motors.0.max(medium.motors.1) < high.motors.0.max(high.motors.1));
                let control = ordinary.prepare(Medium, 13, 0).unwrap();
                assert_eq!(control.motors, medium.motors);
                let gain = |playback: HapticPlayback| {
                    let (l, r, duration) = playback.motors;
                    let mut db = None;
                    assert!(submit_hidraw_ui(&haptics::MotorOwner::default(), playback.side,
                        playback.kind, (l, r), duration, |report| {
                            db = Some(report[10] as i8);
                            true
                        }));
                    db.unwrap()
                };
                assert_eq!(gain(control), gain(medium));
                assert_eq!(gain(low), gain(high) - 9);
                assert_eq!(gain(medium), gain(high) - 3);
            }
        }
    }

    #[test]
    fn retiring_keyboard_queue_cancels_only_keyboard_and_rebind_cancels_every_pending_pulse() {
        use haptics::HapticUiStrength::High;
        use HapticSide::Left;
        use TouchpadHaptic::KeyCross;
        let mut q = HapticQueue::default();
        q.bind(Some("same-model-old".into()));
        let now = std::time::Instant::now();
        let ui = HapticIntent { side: Left, kind: KeyCross, origin: HapticOrigin::GlobalUi };
        let key = HapticIntent { side: Left, kind: KeyCross, origin: HapticOrigin::Keyboard(High, 7) };
        q.push(ui, now);
        q.push(key, now);
        q.push(key, now);
        assert_eq!(q.pending.iter().copied().collect::<Vec<_>>(), [ui, key]);
        q.retire_keyboard();
        q.push(ui, now); // ordinary throttling remains
        assert_eq!(q.pending.iter().copied().collect::<Vec<_>>(), [ui]);
        q.push(key, now);
        assert_eq!(q.pending.len(), 2);
        q.bind(Some("same-model-reconnected".into()));
        assert!(q.pending.is_empty());
    }

    #[test]
    fn m46j_retired_ui_claims_cannot_reenter_same_connection_or_reuse_epoch() {
        let mailbox = Mutex::new(HapticQueue::default());
        let claim = |queue: &HapticQueue| HapticIntent {
            side: HapticSide::Left,
            kind: TouchpadHaptic::PressClick,
            origin: HapticOrigin::GlobalUi,
        }.prepare(haptics::HapticUiStrength::Medium, 0, queue.generation).unwrap();

        let first = {
            let mut queue = mailbox.lock().unwrap();
            queue.bind(Some("same-connection".into()));
            let first = claim(&queue);
            queue.retire_all();
            assert_eq!(queue.target.as_deref(), Some("same-connection"));
            first
        };
        assert!(!first.submit_in(&mailbox, || panic!("retired pulse reached driver")));

        let next = claim(&mailbox.lock().unwrap());
        assert!(next.submit_in(&mailbox, || true));
        {
            let mut queue = mailbox.lock().unwrap();
            queue.bind(None);
            queue.bind(Some("same-connection".into()));
        }
        assert!(!next.submit_in(&mailbox, || panic!("rebinding revived an old claim")));

        let exhausted = {
            let mut queue = mailbox.lock().unwrap();
            queue.generation = u64::MAX - 1;
            let last = claim(&queue);
            queue.retire_all();
            queue.retire_all();
            assert_eq!(queue.generation, u64::MAX);
            queue.push(HapticIntent {
                side: HapticSide::Left, kind: TouchpadHaptic::PressClick, origin: HapticOrigin::GlobalUi,
            }, std::time::Instant::now());
            assert!(queue.pending.is_empty());
            assert_ne!(last.generation, queue.generation);
            claim(&queue)
        };
        assert!(!exhausted.submit_in(&mailbox, || panic!("epoch exhaustion admitted a pulse")));
    }

    #[test]
    fn family_classification_handles_sdl_vendor_and_name() {
        assert_eq!(ControllerFamily::classify(3, 0, "Controller"), ControllerFamily::Xbox);
        assert_eq!(ControllerFamily::classify(6, 0, "Controller"), ControllerFamily::PlayStation);
        assert_eq!(ControllerFamily::classify(7, 0, "Controller"), ControllerFamily::SwitchPro);
        assert_eq!(ControllerFamily::classify(0, 0x054c, "Wireless Controller"), ControllerFamily::PlayStation);
        assert_eq!(ControllerFamily::classify(0, 0x057e, "Pro Controller"), ControllerFamily::SwitchPro);
        assert_eq!(ControllerFamily::classify(0, 0x045e, "Pad"), ControllerFamily::Xbox);
        assert_eq!(ControllerFamily::classify(0, 0x1234, "8BitDo Ultimate Xbox"), ControllerFamily::Xbox);
        assert_eq!(ControllerFamily::classify(0, 0x1234, "DualSense Wireless Controller"), ControllerFamily::PlayStation);
        assert_eq!(ControllerFamily::classify(0, 0x1234, "Generic USB Gamepad"), ControllerFamily::Generic);
    }

    #[test]
    fn resolve_steam_input_honors_override_and_global_toggles() {
        let all = FamilyToggles::default();
        assert_eq!(
            resolve_steam_input(0, &all),
            SteamInputDecision { enabled: true, families_mask: FAMILY_ALL, use_shm_bridge: true }
        );
        assert_eq!(
            resolve_steam_input(1, &all),
            SteamInputDecision { enabled: true, families_mask: FAMILY_ALL, use_shm_bridge: true }
        );
        // Disable Steam Input for game (2) disables both ISteamInput and SHM bridge.
        assert_eq!(
            resolve_steam_input(2, &all),
            SteamInputDecision { enabled: false, families_mask: 0, use_shm_bridge: false }
        );

        // Only Xbox enabled globally -> SHM bridge stays active so Xbox-classified
        // third-party pads that native XInput misses can still reach the game.
        let xbox_only = FamilyToggles { xbox: true, playstation: false, switch_pro: false, generic: false };
        assert_eq!(
            resolve_steam_input(0, &xbox_only),
            SteamInputDecision { enabled: true, families_mask: FAMILY_XBOX, use_shm_bridge: true }
        );
        assert_eq!(
            resolve_steam_input(1, &xbox_only),
            SteamInputDecision { enabled: true, families_mask: FAMILY_XBOX, use_shm_bridge: true }
        );

        // All global families disabled -> Default and Enable both stay disabled.
        let none = FamilyToggles { xbox: false, playstation: false, switch_pro: false, generic: false };
        assert_eq!(
            resolve_steam_input(0, &none),
            SteamInputDecision { enabled: false, families_mask: 0, use_shm_bridge: false }
        );
        assert_eq!(
            resolve_steam_input(1, &none),
            SteamInputDecision { enabled: false, families_mask: 0, use_shm_bridge: false }
        );
    }

    #[test]
    fn settings_persistence_roundtrip_and_clamping() {
        let s = ControllerSettings {
            families: FamilyToggles { xbox: false, playstation: true, switch_pro: false, generic: true },
            calibration: PadCalibration {
                left_deadzone: 0.22,
                right_deadzone: 0.18,
                trigger_threshold: 0.12,
                gyro_enabled: false,
                gyro_sensitivity: 1.75,
                rumble_enabled: false,
                nintendo_layout: true,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: ControllerSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);

        set_settings(ControllerSettings {
            families: s.families,
            calibration: PadCalibration { left_deadzone: 0.99, gyro_sensitivity: 9.0, ..s.calibration },
            ..Default::default()
        });
        let stored = settings();
        assert_eq!(stored.calibration.left_deadzone, 0.50);
        assert_eq!(stored.calibration.gyro_sensitivity, 4.0);
        set_settings(ControllerSettings::default());
    }

    #[test]
    fn build_launcher_sample_applies_deadzones_and_trigger_thresholds_live() {
        let cal = PadCalibration {
            left_deadzone: 0.30,
            right_deadzone: 0.25,
            trigger_threshold: 0.20,
            nintendo_layout: true,
            ..Default::default()
        };
        // Inputs inside deadzone / below trigger threshold must zero out live.
        let inside = build_launcher_sample(
            1,
            0x1000,
            false,
            0.20,
            -0.15,
            0.10,
            0.18,
            0.15,
            0.19,
            Default::default(),
            &cal,
        );
        assert_eq!((inside.lx, inside.ly), (0.0, 0.0));
        assert_eq!((inside.rx, inside.ry), (0.0, 0.0));
        assert_eq!((inside.lt, inside.rt), (0.0, 0.0));
        // Face buttons stay unswapped in LauncherPadSample so Big Picture swap_ab does not double-swap.
        assert_eq!(inside.buttons, 0x1000);

        // Inputs past deadzone / trigger threshold rescale smoothly into (0.0..=1.0).
        let outside = build_launcher_sample(
            2,
            0x2000,
            true,
            0.65,
            0.0,
            0.0,
            -0.625,
            0.60,
            1.0,
            Default::default(),
            &cal,
        );
        assert!((outside.lx - 0.5).abs() < 0.01);
        assert_eq!(outside.ly, 0.0);
        assert_eq!(outside.rx, 0.0);
        assert!((outside.ry + 0.5).abs() < 0.01);
        assert!((outside.lt - 0.5).abs() < 0.01);
        assert!((outside.rt - 1.0).abs() < 0.001);
    }

    #[test]
    fn per_device_calibration_overrides_global_and_persists_clamped() {
        let mut cfg = ControllerSettings::default();
        cfg.calibration.left_deadzone = 0.12;
        let ds5_key = device_calibration_key(0x054c, 0x0ce6, "DualSense");
        assert_eq!(ds5_key, "054c:0ce6");
        let generic_key = device_calibration_key(0, 0, "  Odin Builtin Pad ");
        assert_eq!(generic_key, "name:odin builtin pad");

        cfg.set_device_calibration(
            &ds5_key,
            PadCalibration {
                left_deadzone: 0.35,
                right_deadzone: 0.90, // clamps to 0.50
                trigger_threshold: 0.25,
                ..Default::default()
            },
        );
        let ds5_cal = cfg.calibration_for(&ds5_key);
        assert_eq!(ds5_cal.left_deadzone, 0.35);
        assert_eq!(ds5_cal.right_deadzone, 0.50);
        assert_eq!(ds5_cal.trigger_threshold, 0.25);

        // Other devices fall back to global calibration.
        let xbox_cal = cfg.calibration_for(&device_calibration_key(0x045e, 0x028e, "Xbox 360"));
        assert_eq!(xbox_cal.left_deadzone, 0.12);

        // Round-trip through JSON preserves per-device overrides.
        let json = serde_json::to_string(&cfg).unwrap();
        let restored: ControllerSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.calibration_for(&ds5_key).left_deadzone, 0.35);
        assert!(cfg.clear_device_calibration(&ds5_key));
        assert_eq!(cfg.calibration_for(&ds5_key).left_deadzone, 0.12);
    }

    #[test]
    fn per_game_steam_input_override_persists_across_restart_and_legacy_merge() {
        const APP_A: AppId = 900_101;
        const APP_B: AppId = 900_102;
        const APP_C: AppId = 900_103;
        let before_rev = crate::preferences_revision();

        set_app_controller(APP_A, 2);
        set_app_controller(APP_B, 1);
        assert!(crate::preferences_revision() > before_rev);
        assert_eq!(app_controller(APP_A), 2);
        assert_eq!(app_controller(APP_B), 1);

        // Snapshot persisted settings (as SteamApp::sync_client_preferences does).
        let saved = settings();
        assert_eq!(saved.app_overrides.get(&APP_A), Some(&2));
        assert_eq!(saved.app_overrides.get(&APP_B), Some(&1));
        let json = serde_json::to_string(&saved).unwrap();

        // Simulate restart: reset in-memory state, then reload from JSON.
        set_settings(ControllerSettings::default());
        assert_eq!(app_controller(APP_A), 0);
        assert_eq!(app_controller(APP_B), 0);

        let reloaded: ControllerSettings = serde_json::from_str(&json).unwrap();
        set_settings(reloaded);
        assert_eq!(app_controller(APP_A), 2);
        assert_eq!(app_controller(APP_B), 1);

        // Legacy library map load must not clobber persisted overrides, but migrates new entries.
        let mut legacy = BTreeMap::new();
        legacy.insert(APP_A, 1); // stale vs persisted 2
        legacy.insert(APP_C, 2); // legacy-only -> migrated
        set_app_controllers(legacy);
        assert_eq!(app_controller(APP_A), 2);
        assert_eq!(app_controller(APP_B), 1);
        assert_eq!(app_controller(APP_C), 2);

        // Reset back to default removes persisted entry.
        set_app_controller(APP_A, 0);
        set_app_controller(APP_B, 0);
        set_app_controller(APP_C, 0);
        assert_eq!(app_controller(APP_A), 0);
        assert!(!settings().app_overrides.contains_key(&APP_A));
    }

    #[test]
    fn build_live_input_applies_calibration() {
        let cal = PadCalibration {
            left_deadzone: 0.25,
            right_deadzone: 0.10,
            trigger_threshold: 0.20,
            gyro_enabled: true,
            gyro_sensitivity: 2.0,
            rumble_enabled: true,
            nintendo_layout: true,
        };
        let live = build_live_input(
            0x1000 | 0x4000,
            true,
            false,
            [true, false, false, false],
            0.15,
            0.0,
            0.55,
            0.0,
            0.10,
            0.60,
            [0.0, 9.8, 0.0],
            [0.5, -0.25, 0.0],
            true,
            &cal,
        );
        assert_eq!(live.raw_buttons, 0x1000 | 0x4000);
        assert_eq!(live.buttons, 0x2000 | 0x8000);
        assert_eq!((live.lx, live.ly), (0.0, 0.0));
        assert!((live.raw_lx - 0.15).abs() < 0.001);
        assert!(live.rx > 0.49 && live.rx < 0.51);
        assert_eq!(live.lt, 0.0);
        assert!((live.rt - 0.5).abs() < 0.001);
        assert!(live.has_motion);
        assert_eq!(live.gyro, [1.0, -0.5, 0.0]);
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_sysfs_discovery_filters_gamepads_and_ignores_mice_and_imus() {
        let root = std::env::temp_dir().join(format!("sir-sysfs-pads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = root.join("sys");
        let dev = root.join("dev");
        std::fs::create_dir_all(&dev).unwrap();

        // Gamepad event0 (DualSense, BTN_SOUTH = 0x130 -> word index 4 from LSB on 64-bit, bit 0x10000).
        let gp_dev = sys.join("event0/device");
        std::fs::create_dir_all(gp_dev.join("id")).unwrap();
        std::fs::create_dir_all(gp_dev.join("capabilities")).unwrap();
        std::fs::write(gp_dev.join("name"), "Sony Interactive Entertainment DualSense Wireless Controller\n").unwrap();
        std::fs::write(gp_dev.join("id/vendor"), "054c\n").unwrap();
        std::fs::write(gp_dev.join("id/product"), "0ce6\n").unwrap();
        std::fs::write(gp_dev.join("id/bustype"), "0005\n").unwrap();
        // Bit 0x130: word 4 (bits 256..319) on 64-bit, or word 9 (bits 288..319) on 32-bit.
        let bits = usize::BITS as usize;
        let word_idx = 0x130 / bits;
        let bit_val = 1usize << (0x130 % bits);
        let mut words = vec!["0".to_string(); word_idx + 1];
        words[0] = format!("{bit_val:x}");
        std::fs::write(gp_dev.join("capabilities/key"), words.join(" ")).unwrap();
        std::fs::write(gp_dev.join("capabilities/abs"), "0\n").unwrap();
        std::fs::write(gp_dev.join("properties"), "0\n").unwrap();

        // IMU event1 (same key/abs or none, with INPUT_PROP_ACCELEROMETER bit 6 = 0x40).
        let imu_dev = sys.join("event1/device");
        std::fs::create_dir_all(imu_dev.join("id")).unwrap();
        std::fs::create_dir_all(imu_dev.join("capabilities")).unwrap();
        std::fs::write(imu_dev.join("name"), "DualSense Motion Sensors\n").unwrap();
        std::fs::write(imu_dev.join("capabilities/key"), words.join(" ")).unwrap();
        std::fs::write(imu_dev.join("properties"), "40\n").unwrap();

        // Mouse event2 (BTN_LEFT = 0x110).
        let mouse_dev = sys.join("event2/device");
        std::fs::create_dir_all(mouse_dev.join("id")).unwrap();
        std::fs::create_dir_all(mouse_dev.join("capabilities")).unwrap();
        std::fs::write(mouse_dev.join("name"), "USB Gaming Mouse\n").unwrap();
        let m_idx = 0x110 / bits;
        let m_bit = 1usize << (0x110 % bits);
        let mut m_words = vec!["0".to_string(); m_idx + 1];
        m_words[0] = format!("{m_bit:x}");
        std::fs::write(mouse_dev.join("capabilities/key"), m_words.join(" ")).unwrap();
        std::fs::write(mouse_dev.join("properties"), "0\n").unwrap();

        let pads = platform::discover_sysfs_pads(&sys, &dev);
        assert_eq!(pads.len(), 1);
        assert_eq!(pads[0].family, ControllerFamily::PlayStation);
        assert_eq!(pads[0].vendor_id, 0x054c);
        assert_eq!(pads[0].product_id, 0x0ce6);
        assert_eq!(pads[0].connection, ConnectionKind::Wireless);
        assert_eq!(pads[0].id, "linux-event0");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shm_publish_gate_publishes_unbacked_xbox_pads_without_duplicating_real_xinput() {
        let all = FamilyToggles::default();
        // 1 real native XInput pad + 1 HID Xbox-classified pad enumerated FIRST:
        // the HID pad must be published and must NOT consume the native XInput skip!
        let mut skipped = 0;
        assert!(should_publish_to_shm(ControllerFamily::Xbox, true, &all, 1, &mut skipped));
        assert_eq!(skipped, 0);
        assert!(!should_publish_to_shm(ControllerFamily::Xbox, false, &all, 1, &mut skipped));
        assert_eq!(skipped, 1);
        assert!(should_publish_to_shm(ControllerFamily::Xbox, false, &all, 1, &mut skipped));
        assert!(should_publish_to_shm(ControllerFamily::PlayStation, true, &all, 1, &mut skipped));

        // 0 real native XInput pads connected: Xbox-classified pad is published.
        let mut skipped_zero = 0;
        assert!(should_publish_to_shm(ControllerFamily::Xbox, false, &all, 0, &mut skipped_zero));
        assert_eq!(skipped_zero, 0);

        // Disabled family stays blocked.
        let no_xbox = FamilyToggles { xbox: false, ..all };
        let mut skipped_off = 0;
        assert!(!should_publish_to_shm(ControllerFamily::Xbox, true, &no_xbox, 0, &mut skipped_off));
        assert!(should_publish_to_shm(ControllerFamily::SwitchPro, true, &no_xbox, 0, &mut skipped_off));
    }

    #[test]
    fn demand_driven_translation_only_triggers_when_needed() {
        let all = FamilyToggles::default();
        let xbox_only = ConnectedPadSummary {
            total: 1,
            xbox_enabled: 1,
            non_xbox_enabled: 0,
            ..Default::default()
        };
        // Native Xbox pad + default Auto layout stays on HeadlessHost (no translation needed).
        assert!(!xbox_only.needs_translation(0, &all, false));
        // Custom layout or explicit per-game Enable triggers translation.
        assert!(xbox_only.needs_translation(0, &all, true));
        assert!(xbox_only.needs_translation(1, &all, false));
        // Per-game Disable suppresses translation even with a non-Xbox pad.
        let switch_pad = ConnectedPadSummary {
            total: 1,
            xbox_enabled: 0,
            non_xbox_enabled: 1,
            non_xbox_vid_pids: vec![(0x057e, 0x2009)],
            ..Default::default()
        };
        assert!(switch_pad.needs_translation(0, &all, false));
        assert!(!switch_pad.needs_translation(2, &all, true));
    }

    #[cfg(not(windows))]
    #[test]
    fn steam_deck_evdev_maps_triggers_touchpads_and_qam_without_dpad_collision() {
        let mut bounds = std::collections::HashMap::new();
        bounds.insert(0x10, (-32767, 32767));
        bounds.insert(0x11, (-32767, 32767));
        bounds.insert(0x12, (-32767, 32767));
        bounds.insert(0x13, (-32767, 32767));
        bounds.insert(0x14, (0, 32767));
        bounds.insert(0x15, (0, 32767));

        let mut raw = platform::RawLinuxState::default();
        assert!(platform::is_steam_deck_evdev(0x28de, 0x1205, "Steam Deck"));
        // ABS_HAT2Y (LT) and ABS_HAT2X (RT) drive triggers.
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x03, 0x15, 32767);
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x03, 0x14, 16384);
        assert!((raw.lt - 1.0).abs() < 0.001);
        assert!((raw.rt - 0.5).abs() < 0.01);
        // ABS_HAT0X/Y drives left trackpad on Deck, NOT D-pad.
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x03, 0x10, -32767);
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x03, 0x11, 32767);
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x01, 0x126, 1);
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x01, 0x121, 1);
        assert_eq!(raw.buttons, 0);
        assert!(raw.touchpads[0].down && raw.touchpads[0].click);
        assert!(raw.touchpads[0].x < 0.01 && raw.touchpads[0].y > 0.99);
        // BTN_MISC maps QAM (`⋯`).
        platform::apply_evdev_event(&bounds, &mut raw, true, 0x01, 0x100, 1);
        assert!(raw.misc);

        // Generic evdev controller still uses ABS_HAT0X/Y for D-pad and ABS_Z/RZ for LT/RT.
        let mut generic = platform::RawLinuxState::default();
        bounds.insert(0x02, (0, 255));
        bounds.insert(0x05, (0, 255));
        platform::apply_evdev_event(&bounds, &mut generic, false, 0x03, 0x10, -1);
        platform::apply_evdev_event(&bounds, &mut generic, false, 0x03, 0x02, 255);
        assert_eq!(generic.buttons & 0x0004, 0x0004);
        assert!((generic.lt - 1.0).abs() < 0.001);
    }

    #[test]
    fn settings_cache_tracks_revision_updates() {
        const APP_TEST: AppId = 900_999;
        let mut cache = SettingsCache::new();
        let rev0 = cache.rev;
        let _ = cache.get();
        set_app_controller(APP_TEST, 2);
        let _ = cache.get();
        assert!(cache.rev > rev0);
        let rev1 = cache.rev;
        set_app_controller(APP_TEST, 0);
        let _ = cache.get();
        assert!(cache.rev > rev1);
    }

    #[test]
    fn publish_summary_if_changed_deduplicates_identical_snapshots() {
        let mut last: Option<ConnectedPadSummary> = None;
        let s1 = ConnectedPadSummary {
            total: 1,
            xbox_enabled: 1,
            sdl_active: true,
            ..Default::default()
        };
        assert!(publish_summary_if_changed(&mut last, s1.clone()));
        assert!(!publish_summary_if_changed(&mut last, s1));
        let s2 = ConnectedPadSummary {
            total: 2,
            xbox_enabled: 1,
            non_xbox_enabled: 1,
            non_xbox_vid_pids: vec![(0x054c, 0x0ce6)],
            sdl_active: true,
            ..Default::default()
        };
        assert!(publish_summary_if_changed(&mut last, s2.clone()));
        assert!(!publish_summary_if_changed(&mut last, s2));
        let _ = publish_summary_if_changed(&mut last, ConnectedPadSummary::default());
    }

    #[test]
    fn adaptive_sdl_cadence_switches_between_active_idle_empty_and_vpad() {
        let now = std::time::Instant::now();
        // Virtual pad forwarding always keeps 2 ms low-latency cadence.
        assert_eq!(adaptive_sdl_interval_ms(true, false, None, now), 2);
        assert_eq!(adaptive_sdl_interval_ms(true, true, None, now), 2);
        // No pads connected uses 100 ms idle scan cadence.
        assert_eq!(adaptive_sdl_interval_ms(false, true, Some(now), now), 100);
        // Active input uses 4 ms cadence for SDL_ACTIVE_HOLD_MS, then backs off to 16 ms.
        assert_eq!(adaptive_sdl_interval_ms(false, false, None, now), 16);
        assert_eq!(adaptive_sdl_interval_ms(false, false, Some(now), now), 4);
        assert_eq!(
            adaptive_sdl_interval_ms(
                false,
                false,
                Some(now),
                now + std::time::Duration::from_millis(SDL_ACTIVE_HOLD_MS - 1),
            ),
            4
        );
        assert_eq!(
            adaptive_sdl_interval_ms(
                false,
                false,
                Some(now),
                now + std::time::Duration::from_millis(SDL_ACTIVE_HOLD_MS),
            ),
            16
        );

        let neutral = LauncherPadSample::default();
        assert!(!has_active_launcher_input(&[]));
        assert!(!has_active_launcher_input(&[neutral]));
        assert!(has_active_launcher_input(&[LauncherPadSample { buttons: 0x1000, ..neutral }]));
        assert!(has_active_launcher_input(&[LauncherPadSample { misc: true, ..neutral }]));
        assert!(has_active_launcher_input(&[LauncherPadSample { lx: 0.4, ..neutral }]));
        assert!(has_active_launcher_input(&[LauncherPadSample { rt: 0.3, ..neutral }]));
        assert!(has_active_launcher_input(&[LauncherPadSample {
            touchpads: [TouchpadFinger { down: true, ..Default::default() }, TouchpadFinger::default()],
            ..neutral
        }]));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_poll_fds_wakes_immediately_on_readable_fd_and_bounds_idle_timeout() {
        let mut pipe_fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let read_fd = pipe_fds[0];
        let write_fd = pipe_fds[1];

        let mut pfd = [libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        // Idle pipe times out cleanly with rc == 0.
        assert_eq!(platform::poll_fds(&mut pfd, 5), 0);

        // Writing a byte wakes poll() immediately with POLLIN set.
        let byte = 0x5Au8;
        assert_eq!(unsafe { libc::write(write_fd, (&byte as *const u8).cast(), 1) }, 1);
        pfd[0].revents = 0;
        let rc = platform::poll_fds(&mut pfd, 1000);
        assert_eq!(rc, 1);
        assert_ne!(pfd[0].revents & libc::POLLIN, 0);

        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
    }

    #[test]
    fn ui_haptic_levels_survive_native_and_sdl_rejected_fallback() {
        use haptics::HapticUiStrength::{Off, Low, Medium, High};
        use haptics::{MotorOwner, MotorSource, MotorTransport};
        for (kind, baseline_db) in [(TouchpadHaptic::KeyCross, -12i8),
            (TouchpadHaptic::PressClick, 0), (TouchpadHaptic::LongPress, 4)] {
            for (side, wire_side) in [(HapticSide::Left, 1), (HapticSide::Right, 0), (HapticSide::Both, 2)] {
                let (l, r, duration) = kind.pulse(side);
                for (level, pct, delta_db) in [(Off, 0u32, 0i8), (Low, 35, -9), (Medium, 70, -3), (High, 100, 0)] {
                    for sdl_reject in [false, true] {
                        let owner = MotorOwner::default();
                        let mut sends = 0;
                        let intent = HapticIntent { side, kind, origin: HapticOrigin::GlobalUi };
                        let delivered = deliver_ui_haptic("bound", intent, level, 0, 0, |id, playback| {
                            let (l_scaled, r_scaled, ms) = playback.motors;
                            let (s, k) = (playback.side, playback.kind);
                            assert_eq!((id, s, k, ms), ("bound", side, kind, duration));
                            let pct_of = |v: u16| ((u32::from(v) * pct + 50) / 100) as u16;
                            assert_eq!((l_scaled, r_scaled), (pct_of(l), pct_of(r)));
                            if sdl_reject {
                                assert!(!owner.lock().unwrap().write(MotorSource::Other, MotorTransport::Sdl,
                                    (l_scaled, r_scaled), ms, std::time::Instant::now(), || None).accepted());
                            }
                            submit_hidraw_ui(&owner, s, k, (l_scaled, r_scaled), ms, |report| {
                                sends += 1;
                                assert_eq!(&report[..4], &[0, 0x8f, 8, wire_side]);
                                assert_eq!(&report[4..8], &[244, 1, 244, 1]);
                                assert_eq!(u16::from_le_bytes([report[8], report[9]]), duration as u16);
                                assert_eq!(report[10] as i8, baseline_db + delta_db);
                                assert!(report[11..].iter().all(|v| *v == 0));
                                true
                            })
                        });
                        assert_eq!((delivered, sends), (level != Off, usize::from(level != Off)));
                    }
                }
            }
        }
    }

    #[test]
    fn hidraw_ui_rejects_invalid_pulses_and_respects_motor_retirement() {
        let owner = haptics::MotorOwner::default();
        let (s, k) = (HapticSide::Left, TouchpadHaptic::PressClick);
        for (motors, ms) in [((0, 0), 28), ((0x8501, 0), 28), ((1, 1), 28), ((1, 0), 0)] {
            assert!(!submit_hidraw_ui(&owner, s, k, motors, ms, |_| panic!("invalid request reached transport")));
        }
        assert!(!submit_hidraw_ui(&owner, s, k, (0x8500, 0), 28, |_| false));
        owner.lock().unwrap().retire();
        assert!(!submit_hidraw_ui(&owner, s, k, (0x8500, 0), 28, |_| panic!("retired owner reached transport")));
    }

    #[test]
    fn rumble_scaling_and_ui_haptics_gating_enforce_ergonomics_profile() {
        let zero = haptics::RumbleConfig {
            enabled: true,
            intensity_pct: 0,
            ui_haptics: haptics::HapticUiStrength::Off,
        };
        assert_eq!(scale_rumble_motors(zero, true, 0xFFFF, 0xFFFF), (0, 0));
        assert!(scale_haptic_pulse(TouchpadHaptic::PressClick.pulse(HapticSide::Both), zero.ui_haptics).is_none());

        let half = haptics::RumbleConfig {
            enabled: true,
            intensity_pct: 50,
            ui_haptics: haptics::HapticUiStrength::Low,
        };
        let (low_half, high_half) = scale_rumble_motors(half, true, 0xFFFF, 0x8000);
        assert!((low_half as i32 - 32768).abs() <= 1);
        assert!((high_half as i32 - 16384).abs() <= 1);
        assert_eq!(scale_rumble_motors(half, false, 0xFFFF, 0xFFFF), (0, 0));

        let full = haptics::RumbleConfig {
            enabled: true,
            intensity_pct: 100,
            ui_haptics: haptics::HapticUiStrength::High,
        };
        assert_eq!(scale_rumble_motors(full, true, 0xFFFF, 0xC000), (0xFFFF, 0xC000));
        assert_eq!(
            scale_haptic_pulse(TouchpadHaptic::PressClick.pulse(HapticSide::Left), full.ui_haptics),
            Some((0x8500, 0, 28))
        );

        let disabled = haptics::RumbleConfig {
            enabled: false,
            intensity_pct: 100,
            ui_haptics: haptics::HapticUiStrength::Medium,
        };
        assert_eq!(scale_rumble_motors(disabled, true, 0xFFFF, 0xFFFF), (0, 0));
    }

    #[test]
    fn runtime_stick_curves_dual_stage_triggers_gyro_bias_and_back_paddles_apply_live() {
        let cal = PadCalibration {
            left_deadzone: 0.10,
            right_deadzone: 0.10,
            trigger_threshold: 0.05,
            gyro_enabled: true,
            gyro_sensitivity: 1.0,
            rumble_enabled: true,
            nintendo_layout: false,
        };
        let mut ergo = haptics::ControllerErgonomicsProfile::default();
        ergo.left_stick.curve = haptics::StickResponseCurve::Aggressive;
        ergo.right_stick.curve = haptics::StickResponseCurve::Wide;
        ergo.left_trigger.soft_pull_threshold = 0.25;
        ergo.left_trigger.full_pull_threshold = 0.75;
        ergo.right_trigger.soft_pull_threshold = 0.25;
        ergo.right_trigger.full_pull_threshold = 0.90;

        let bias = gyro::GyroBias {
            offset_deg_s: [0.042, -0.031, 0.019],
            calibrated: true,
        };
        let game_cfg = crate::input_config::GameControllerRuntimeConfig {
            active_action_set: 0,
            extended_buttons_enabled: true,
            r5_program: None,
            rear_programs: Default::default(),
            rear_program_groups: Vec::new(),
            gyro_behavior: crate::input_config::GyroBehaviorMode::Off,
            stick_deadzone_pct: 15,
            stick_deadzone_override_pct: None,
            trigger_curve: crate::input_config::TriggerCurvePreset::HairTrigger,
            trigger_curve_override:None,
            back_paddles: crate::input_config::BackPaddleBindings {
                l4: "A".to_owned(),
                r4: "B".to_owned(),
                l5: "X".to_owned(),
                r5: "Y".to_owned(),
            },
        };

        // Stationary gyro reading equal to calibrated bias must zero out within |ω| < 0.01 rad/s.
        let live = build_live_input_runtime(
            0,
            false,
            false,
            [true, true, false, false], // SDL3 [R4, L4, R5, L5] -> B | A
            0.55,
            0.0,
            0.55,
            0.0,
            0.30, // above soft_pull_threshold with HairTrigger -> snaps to 1.0
            0.90, // at full_pull_threshold -> 1.0
            [0.0, 9.8, 0.0],
            [0.0425, -0.0308, 0.0192],
            true,
            &cal,
            &ergo,
            bias,
            Some(&game_cfg),
            None,
        );
        assert_eq!(live.buttons, 0x1000 | 0x2000);
        // Aggressive left stick yields larger deflection than Wide right stick for identical raw 0.55.
        assert!(live.lx > live.rx && live.rx > 0.0);
        assert!((live.lt - 1.0).abs() < 1e-5);
        assert!((live.rt - 1.0).abs() < 1e-5);
        let gyro_mag = (live.gyro[0].powi(2) + live.gyro[1].powi(2) + live.gyro[2].powi(2)).sqrt();
        assert!(gyro_mag < 0.01, "expected stationary drift < 0.01 rad/s, got {gyro_mag}");

        // VirtualPadState also receives remapped paddle buttons & shaped sticks/triggers.
        let vstate = build_virtual_pad_state(
            0,
            [false, true, false, true], // L4 -> A (0x1000), L5 -> X (0x4000)
            [18_000, 0, 18_000, 0],
            [24_576, 0], // LT = 0.75 -> full_pull_threshold -> 255
            &cal,
            &ergo,
            Some(&game_cfg),
            None,
            None,
        );
        assert_eq!(vstate.buttons, 0x1000 | 0x4000);
        assert!(vstate.lx > vstate.rx && vstate.rx > 0);
        assert_eq!(vstate.lt, 255);
        assert_eq!(vstate.rt, 0);
    }

    #[test]
    fn w43_rear_resolved_bank_is_consumed_once_without_ordinary_button_loss() {
        use action_layers::{R5Button, R5Program, RearPrograms, RearRuntime};
        let program = |main| R5Program { main, ..Default::default() };
        let mut cfg = GameControllerRuntimeConfig { rear_programs: RearPrograms {
            r4:Some(program(R5Button::A)), l4:Some(program(R5Button::B)),
            l5:Some(program(R5Button::X)), ..Default::default()
        }, active_action_set:1, ..Default::default() };
        let cal = PadCalibration::default();
        let ergo = haptics::ControllerErgonomicsProfile::default();
        let raw=0x40; // physical L3 never masked by an advanced rear source
        let all=[true;4];
        let vpad=build_virtual_pad_state(raw,all,[0;4],[0;2],&cal,&ergo,Some(&cfg),None,None);
        assert_eq!(vpad.buttons,raw|0x8000); // only legacy R5 is not owned
        let mut rear=RearRuntime::default(); rear.bind("synthetic-controller");
        assert_eq!(rear.tick(42,1,rear_programs(Some(&cfg)),[false;4],raw,0).mask(),0);
        let frame=rear.tick(42,1,rear_programs(Some(&cfg)),all,raw,10);
        assert_eq!(frame.mask(),0x1000|0x2000|0x4000);
        assert_eq!(frame.exclusive_r5(),0);
        assert_eq!(vpad.buttons | frame.mask(),raw|0xF000);
        // New set/scope must retire old clocks; held keys cannot start or release.
        cfg.active_action_set=2;
        assert_eq!(rear.tick(42,2,rear_programs(Some(&cfg)),all,raw,20).mask(),0);
        assert_eq!(rear.tick(42,2,rear_programs(Some(&cfg)),[false;4],raw,30).mask(),0);
        assert_eq!(rear.tick(42,2,rear_programs(Some(&cfg)),all,raw,40).mask(),0x7000);
        cfg.extended_buttons_enabled=false;
        assert_eq!(rear.tick(42,2,rear_programs(Some(&cfg)),all,raw,50).mask(),0);
        assert_eq!(build_virtual_pad_state(raw,all,[0;4],[0;2],&cal,&ergo,Some(&cfg),None,None).buttons,raw);
    }

    #[test]
    fn ui_w06_rear14_sdl_game_output_off_keeps_gyro_physical_inputs_and_other_buttons() {
        use crate::input_config::GameControllerRuntimeConfig;
        use reorder::{PaddleAction as A, PaddleMapping};
        let mut cfg = GameControllerRuntimeConfig::default();
        let mapping = Some(PaddleMapping::new(A::B, A::Unbound, A::A, A::Lb));
        let raw = 0x40; // physical L3
        let cal = PadCalibration::default();
        let ergo = haptics::ControllerErgonomicsProfile::default();
        let mut gate = action_layers::ExtendedButtonsGate::default();
        cfg.extended_buttons_enabled = false;
        let sample = PaddleSample::gated(&mut gate, Some(&cfg), [true; 4]);
        let live = build_live_input_runtime(raw,false,false,sample,0.,0.,0.,0.,0.,0.,[0.;3],[0.;3],false,
            &cal,&ergo,Default::default(),Some(&cfg),mapping);
        assert_eq!(live.buttons, raw);
        assert_eq!(live.paddles, [true; 4]); // raw diagnostic/gyro trigger, not an emitted remap
        assert_eq!(build_virtual_pad_state(raw,sample,[0;4],[0;2],&cal,&ergo,Some(&cfg),mapping,None).buttons, raw);
        cfg.extended_buttons_enabled = true;
        cfg.r5_program = Some(Default::default());
        let held = PaddleSample::gated(&mut gate, Some(&cfg), [true; 4]);
        assert_eq!(held.effective, [false; 4]);
        let _ = PaddleSample::gated(&mut gate, Some(&cfg), [false; 4]);
        let fresh = PaddleSample::gated(&mut gate, Some(&cfg), [false,false,true,false]);
        // Both legacy R5 and the global reorder R5 must yield to the active program.
        assert_eq!(build_virtual_pad_state(raw,fresh,[0;4],[0;2],&cal,&ergo,Some(&cfg),mapping,None).buttons, raw);
        cfg.r5_program = None;
        assert_ne!(build_virtual_pad_state(raw,fresh,[0;4],[0;2],&cal,&ergo,Some(&cfg),mapping,None).buttons, raw);
        assert_eq!(build_virtual_pad_state(raw,[false,false,true,false],[0;4],[0;2],&cal,&ergo,None,mapping,None).buttons, raw|A::A.xinput_bit());
    }

    #[test]
    fn ui_w06_rear14_r5_disable_cancels_release_delay_and_waits_for_actual_rearm() {
        use crate::input_config::GameControllerRuntimeConfig;
        use action_layers::{R5Button, R5Press, R5Program, R5Runtime};
        let mut cfg = GameControllerRuntimeConfig { r5_program: Some(R5Program {
            press: R5Press::Release, main: R5Button::A, sub: R5Button::X,
            delay_ms: 100, duration_ms: 200, ..Default::default()
        }), ..Default::default() };
        let mut rt = R5Runtime::default();
        let mut gate = action_layers::ExtendedButtonsGate::default();
        let mut tick = |app, cfg: &GameControllerRuntimeConfig, down, time| {
            let p = PaddleSample::gated(&mut gate, Some(cfg), [false,false,down,false]);
            r5_sample_at(&mut rt, app, Some(cfg), p.effective, 0, time)
        };
        assert_eq!(tick(42,&cfg,false,0),0);
        assert_eq!(tick(42,&cfg,true,10),0);
        assert_eq!(tick(42,&cfg,false,20),0x1000); // delay pending
        cfg.extended_buttons_enabled = false;
        assert_eq!(tick(42,&cfg,true,50),0);
        assert_eq!(tick(42,&cfg,true,120),0);
        cfg.extended_buttons_enabled = true;
        assert_eq!(tick(43,&cfg,true,130),0);
        assert_eq!(tick(43,&cfg,false,140),0); // held from OFF cannot trigger release
        assert_eq!(tick(43,&cfg,false,220),0); // no stale helper
        assert_eq!(tick(43,&cfg,true,230),0);
        assert_eq!(tick(43,&cfg,false,240),0x1000);
        assert_eq!(tick(43,&cfg,false,340),0x4000);
    }

    #[test]
    fn ui_w06_rear14_r5_held_program_releases_immediately_and_no_config_does_not_inherit() {
        use crate::input_config::GameControllerRuntimeConfig;
        use action_layers::{R5Button, R5Program, R5Runtime};
        let mut cfg = GameControllerRuntimeConfig {
            r5_program: Some(R5Program { main: R5Button::A, sub: R5Button::X,
                delay_ms: 100, duration_ms: 200, ..Default::default() }),
            ..Default::default()
        };
        let mut rt = R5Runtime::default();
        let mut gate = action_layers::ExtendedButtonsGate::default();
        let mut tick = |app, cfg: Option<&GameControllerRuntimeConfig>, down, time| {
            let p = PaddleSample::gated(&mut gate, cfg, [false,false,down,false]);
            r5_sample_at(&mut rt, app, cfg, p.effective, 0, time)
        };
        assert_eq!(tick(42,Some(&cfg),false,0),0);
        assert_eq!(tick(42,Some(&cfg),true,10),0x1000);
        assert_eq!(tick(42,Some(&cfg),true,110),0x5000);
        cfg.extended_buttons_enabled = false;
        assert_eq!(tick(42,Some(&cfg),true,111),0);
        assert_eq!(tick(0,None,true,112),0);
        cfg.extended_buttons_enabled = true;
        assert_eq!(tick(42,Some(&cfg),true,113),0);
        assert_eq!(tick(42,Some(&cfg),false,114),0);
        assert_eq!(tick(42,Some(&cfg),true,115),0x1000);
    }

    #[test]
    fn w34_r5_one_pad_scope_loss_neutralizes_only_it_and_requires_fresh_press() {
        use crate::input_config::GameControllerRuntimeConfig;
        use action_layers::{R5Button, R5Program, R5Runtime};
        let config=GameControllerRuntimeConfig{active_action_set:1,r5_program:Some(R5Program{
            main:R5Button::A,sub:R5Button::X,delay_ms:100,duration_ms:200,..Default::default()
        }),..Default::default()};
        let mut a=R5Runtime::default();
        let mut b=R5Runtime::default();
        let sample=|rt:&mut R5Runtime,cfg,down,time|
            r5_sample_at(rt,42,cfg,[false,false,down,false],0,time);
        assert_eq!(sample(&mut a,Some(&config),false,0),0);
        assert_eq!(sample(&mut b,None,true,10),0); // B is not selected.
        assert_eq!(sample(&mut a,Some(&config),true,10),0x1000);
        assert_eq!(sample(&mut b,None,true,110),0); // B polled first again.
        assert_eq!(sample(&mut a,Some(&config),true,110),0x5000);
        assert_eq!(sample(&mut a,None,true,111),0); // Revoke A's scope.
        assert_eq!(sample(&mut a,Some(&config),true,112),0);
        assert_eq!(sample(&mut a,Some(&config),false,113),0); // Prior held gesture is not replayed.
        assert_eq!(sample(&mut a,Some(&config),true,114),0x1000);
    }

    #[test]
    fn paddles_resolve_per_game_and_merge_with_physical_and_legacy_bits() {
        use reorder::{Paddle, PaddleAction as A, PaddleConfig, PaddleMapping};
        let store = RuntimePaddles::new(PaddleConfig::default());
        let mut legacy = crate::input_config::GameControllerRuntimeConfig::default();
        legacy.back_paddles.r4 = "Y".into();
        legacy.back_paddles.l5 = "Unbound".into();
        let pressed = [true, false, false, true];
        let physical = 0x0004;
        let output = |id| build_virtual_pad_state(
            physical, pressed, [0; 4], [0; 2], &PadCalibration::default(),
            &haptics::ControllerErgonomicsProfile::default(), Some(&legacy),
            store.effective_mapping(id), None,
        );
        let original = output(0);
        assert_eq!(original.buttons, physical | A::Y.xinput_bit());
        assert_eq!(store.effective_mapping(570), None);
        let mut cfg = PaddleConfig::default();
        cfg.global.set(Paddle::Paddle1, A::A);
        cfg.global.set(Paddle::Paddle4, A::Rb);
        cfg.set_app_override(570, PaddleMapping::new(A::B, A::Unbound, A::Unbound, A::L3)).unwrap();
        cfg.set_app_override(42, PaddleMapping::default()).unwrap();
        store.publish(cfg);
        assert_eq!(output(0).buttons, original.buttons | A::A.xinput_bit() | A::Rb.xinput_bit());
        assert_eq!(output(999), output(0));
        assert_eq!(output(570).buttons, original.buttons | A::B.xinput_bit() | A::L3.xinput_bit());
        assert_eq!(output(42), original); // explicit all-unbound overrides a bound global profile
        let bad_target = tempfile::tempdir().unwrap();
        assert!(store.save_and_publish(bad_target.path(), PaddleConfig::default()).is_err());
        assert_eq!(output(570).buttons, original.buttons | A::B.xinput_bit() | A::L3.xinput_bit());
        let live = build_live_input_runtime(
            physical, false, false, pressed, 0., 0., 0., 0., 0., 0., [0.; 3], [0.; 3], false,
            &PadCalibration::default(), &haptics::ControllerErgonomicsProfile::default(),
            gyro::GyroBias::default(), Some(&legacy), store.effective_mapping(570),
        );
        assert_eq!(live.raw_buttons, physical);
        assert_eq!(live.buttons, output(570).buttons);
        store.publish(PaddleConfig::default());
        assert_eq!(output(570), original);
        assert_eq!(apply_configured_paddles(store.effective_mapping(0), physical, pressed), physical);
    }

    #[test]
    fn w10_k6_same_model_order_never_guesses_an_unmatched_live_twin() {
        let (vid, pid) = (0x054c, 0x0ce6);
        let key = reorder::PhysicalDeviceKey::from_hardware(vid, pid, Some("sdl-2-1#hw=3132"), "Twin");
        let order = [key];
        let models = live_slot_models([(vid, pid), (vid, pid)]);
        let unique = models.get(&(vid, pid)) == Some(&1);
        assert_eq!(slot_order_rank_for_live(&order, vid, pid, "sdl-2-1#hw=3132", "Twin", unique), 0);
        assert_eq!(slot_order_rank_for_live(&order, vid, pid, "sdl-3-2#hw=3536", "Twin", unique), usize::MAX);
        assert_eq!(models.get(&(vid, pid)), Some(&2));
        assert_eq!(slot_order_rank_for_live(&order, vid, pid, "sdl-3-2#hw=3536", "Twin", true), usize::MAX);
    }

    #[test]
    fn w53_reorder_rejects_proven_other_twin_after_original_leaves() {
        use reorder::PhysicalDeviceKey as Key;
        let (v, p) = (0x054c, 0x0ce6);
        let order = [Key::from_hardware(v, p, Some("sdl-2-1#hw=3132"), "Twin"),
            Key::from_hardware(0x28de, 0x1205, Some("sdl-1-1#ip=odin-0"), "Odin")];
        let rank = |id, unique| slot_order_rank_for_live(&order, v, p, id, "Twin", unique);
        for unique in [false, true] {
            assert_eq!(rank("sdl-9-5#hw=3536", unique), usize::MAX);
            assert_eq!(rank("sdl-9-5#hw=3132", unique), 0);
        }
        assert_eq!(slot_order_rank_for_live(&order, 0x28de, 0x1205, "sdl-8-3#ip=odin-0", "Odin", true), 1);
        let legacy = [Key::from_hardware(v, p, Some("sdl-2-1"), "Twin")];
        assert_eq!(slot_order_rank_for_live(&legacy, v, p, "sdl-9-5", "Twin", true), 0);
        assert_eq!(slot_order_rank_for_live(&legacy, v, p, "sdl-9-5", "Twin", false), usize::MAX);
        let named = [Key::from_hardware(v,p,None,"Old label")];
        assert_eq!(slot_order_rank_for_live(&named,v,p,"sdl-7-3","New label",true),0);
    }

    #[test]
    fn persisted_slot_order_roundtrips_and_ranks_swapped_p1_p2_across_restarts() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("sir-slot-order-{}-{unique}", std::process::id()));
        let path = dir.join(CONTROLLER_SLOTS_FILENAME);

        let key_ds5 = reorder::PhysicalDeviceKey::from_hardware(
            0x054c,
            0x0ce6,
            Some("sdl-2-1"),
            "DualSense Wireless",
        );
        let key_odin = reorder::PhysicalDeviceKey::from_hardware(
            0x28de,
            0x1205,
            Some("sdl-1-1"),
            "AYN Odin 3",
        );
        // User swapped DualSense ahead of built-in Odin 3 (P1=DS5, P2=Odin3).
        let order = vec![key_ds5.clone(), key_odin.clone()];
        save_slot_order_to_path(&path, &order).expect("save slot order");
        let loaded = load_slot_order_from_path(&path);
        assert_eq!(loaded, order);

        // Even after restart with new SDL connection IDs (`sdl-9-1`, `sdl-8-1`), DS5 still ranks before Odin 3.
        let rank_ds5 = slot_order_rank(&loaded, 0x054c, 0x0ce6, "sdl-9-1", "DualSense Wireless");
        let rank_odin = slot_order_rank(&loaded, 0x28de, 0x1205, "sdl-8-1", "AYN Odin 3");
        let rank_unknown = slot_order_rank(&loaded, 0x045e, 0x028e, "sdl-7-1", "Xbox 360");
        assert_eq!(rank_ds5, 0);
        assert_eq!(rank_odin, 1);
        assert_eq!(rank_unknown, usize::MAX);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gamepad_gyro_sticks_dpad_and_neutral_gates() {
        use gyro::{GyroActivation, GyroBehavior, GyroConfig};
        let sample = |behavior, activation| {
            let mut aim = gyro::AimStream::default();
            aim.configure(1, Some(GyroConfig { behavior, activation, deadzone_deg_s: 0.0, ..Default::default() }),
                gyro::GyroBias::default());
            aim.gamepad(Some([0.0, -90.0, 0.0]), gyro::GyroTriggerState::default()).unwrap()
        };
        let pad = |enabled, frame, buttons| build_virtual_pad_state(
            buttons, [false; 4], [0, 0, 20_000, 0], [0; 2],
            &PadCalibration { gyro_enabled: enabled, ..Default::default() },
            &haptics::ControllerErgonomicsProfile::default(), None, None, frame,
        );
        let base = pad(true, None, 0);
        let right = sample(GyroBehavior::AsRightStick, GyroActivation::AlwaysOn);
        assert_eq!(pad(true, Some(right), 0).rx, i16::MAX);
        assert_eq!(pad(false, Some(right), 0).rx, base.rx);
        assert_eq!(pad(true, Some(sample(GyroBehavior::Off, GyroActivation::AlwaysOn)), 0).rx, base.rx);
        assert_eq!(pad(true, Some(sample(GyroBehavior::AsRightStick, GyroActivation::LeftTriggerPull)), 0).rx, base.rx);
        assert_eq!(pad(true, Some(sample(GyroBehavior::AsLeftStick, GyroActivation::AlwaysOn)), 0).lx, i16::MAX);
        let dpad = sample(GyroBehavior::AsDpad, GyroActivation::AlwaysOn);
        assert_eq!(pad(true, Some(dpad), 0x1000).buttons, 0x1008);
        assert_eq!(pad(true, Some(dpad), 0x1004).buttons, 0x1004);
        assert!(gyro::AimStream::default().gamepad(None, gyro::GyroTriggerState::default()).is_none());
    }

    #[test]
    fn w08_k6_touch_haptics_reject_ambiguous_twins_and_cancel_pending_on_reconnect() {
        let twins = || [("sdl-1-a".into(), 2), ("sdl-2-b".into(), 2)];
        assert_eq!(unique_haptic_target(twins()), None);
        let touch = [("sdl-1-a".into(), 2), ("sdl-2-b".into(), 3)];
        let mut queue = HapticQueue::default();
        queue.bind(unique_haptic_target(touch));
        assert_eq!(queue.target.as_deref(), Some("sdl-2-b"));
        queue.push(HapticIntent {
            side: HapticSide::Left, kind: TouchpadHaptic::PressClick, origin: HapticOrigin::GlobalUi,
        }, std::time::Instant::now());
        assert_eq!(queue.pending.len(), 1);
        queue.bind(Some("sdl-2-c".into())); // same controller model or SDL ID, new connection
        assert!(queue.pending.is_empty());
    }

    #[test]
    fn w08_k6_override_resolves_before_off_but_never_enables_disabled_hardware() {
        use crate::input_config::{GameControllerRuntimeConfig, GyroBehaviorMode};
        let global = gyro::GyroConfig::default();
        let game = GameControllerRuntimeConfig { gyro_behavior: GyroBehaviorMode::AsMouse, ..Default::default() };
        let effective = effective_gyro_config(true, global, Some(&game)).unwrap();
        assert_eq!(effective.behavior, gyro::GyroBehavior::AsMouse);
        assert!(effective_gyro_config(false, global, Some(&game)).is_none());
        assert!(effective_gyro_config(true, global, None).is_none());
        let game_off = GameControllerRuntimeConfig { gyro_behavior: GyroBehaviorMode::Off, ..game };
        assert!(effective_gyro_config(true, effective, Some(&game_off)).is_none());
    }

    #[test]
    fn repeated_gyro_calibration_from_raw_gyro_converges_with_nonzero_bias_and_sensitivity() {
        let mut cal = PadCalibration::default();
        cal.gyro_enabled = true;
        cal.gyro_sensitivity = 1.75;
        let ergo = haptics::ControllerErgonomicsProfile::default();
        let true_raw_bias = [0.42_f32, -0.31, 0.19];

        // Non-finite raw gyro readings are sanitized to 0.0 in `raw_gyro`.
        let bad = build_live_input_runtime(
            0,
            false,
            false,
            [false; 4],
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            [0.0, 9.8, 0.0],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            true,
            &cal,
            &ergo,
            gyro::GyroBias::default(),
            None,
            None,
        );
        assert_eq!(bad.raw_gyro, [0.0, 0.0, 0.0]);

        let mut active_bias = gyro::GyroBias::default();
        for pass in 0..3 {
            let mut calibrator = gyro::GyroCalibrator::with_params(true, 4, 15.0);
            calibrator.start().expect("start calibration");
            let mut completed = None;
            for _ in 0..4 {
                let live = build_live_input_runtime(
                    0,
                    false,
                    false,
                    [false; 4],
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    [0.0, 9.8, 0.0],
                    true_raw_bias,
                    true,
                    &cal,
                    &ergo,
                    active_bias,
                    None,
                    None,
                );
                if pass > 0 {
                    // Processed `live.gyro` is already ~0 after pass 1, whereas `live.raw_gyro` retains raw bias.
                    assert!(live.gyro.iter().all(|v| v.abs() < 1e-4));
                }
                if let Ok(gyro::CalibrationSampleOutcome::Completed(b)) =
                    calibrator.push_sample(live.raw_gyro)
                {
                    completed = Some(b);
                }
            }
            active_bias = completed.expect("calibration pass should complete");
            assert!(active_bias.calibrated);
            for axis in 0..3 {
                assert!(
                    (active_bias.offset_deg_s[axis] - true_raw_bias[axis]).abs() < 1e-4,
                    "pass {pass} axis {axis}: expected {}, got {}",
                    true_raw_bias[axis],
                    active_bias.offset_deg_s[axis]
                );
            }
        }
    }

    #[test]
    fn m29r_native_source_gate_resets_clock_and_rearms_on_same_scope_program_reorder_and_double_window_edit() {
        use NativeSource as S;
        use NativeTarget as T;
        let start = ActionDeviceInstant::now();
        let at = |ms| start + ActionDeviceDuration::from_millis(ms);
        let cmd = |id, target, activator| NativeCommand { id, target, activator, subcommands: vec![] };
        let entries = std::collections::BTreeMap::new();
        let scope = serde_json::json!({"device": "one", "set": "Default"});
        let lease = (1, 2, 3, 4);

        let c1 = cmd(1, T::A, NativeActivator::DoublePress { window_ms: 300 });
        let c2 = cmd(2, T::B, NativeActivator::DoublePress { window_ms: 100 });
        let right_hold = NativeCommandProgram {
            commands: vec![cmd(10, T::X, NativeActivator::LongPress { hold_ms: 200 })],
        };
        let bank_12 = NativeCommandBank::from([
            (S::LtSoft, NativeCommandProgram { commands: vec![c1.clone(), c2.clone()] }),
            (S::RtSoft, right_hold.clone()),
        ]);
        let bank_21 = NativeCommandBank::from([
            (S::LtSoft, NativeCommandProgram { commands: vec![c2, c1] }),
            (S::RtSoft, right_hold),
        ]);
        let bank_wide = NativeCommandBank::from([(
            S::LtSoft,
            NativeCommandProgram { commands: vec![cmd(1, T::A, NativeActivator::DoublePress { window_ms: 500 })] },
        )]);
        let bank_narrow = NativeCommandBank::from([(
            S::LtSoft,
            NativeCommandProgram { commands: vec![cmd(1, T::A, NativeActivator::DoublePress { window_ms: 100 })] },
        )]);
        let r_12 = Some((lease, Some(7), Some((&scope, None)), &entries, &bank_12));
        let r_21 = Some((lease, Some(7), Some((&scope, None)), &entries, &bank_21));
        let r_wide = Some((lease, Some(7), Some((&scope, None)), &entries, &bank_wide));
        let r_narrow = Some((lease, Some(7), Some((&scope, None)), &entries, &bank_narrow));

        let left = S::LtSoft.bit();
        let right = S::RtSoft.bit();
        let mut gate = NativeSourceGate::default();

        // 1. Same lease/scope command reorder [1,2] -> [2,1] within <=250ms:
        //    LtSoft resets and requires physical release to re-arm; untouched RtSoft continues uninterrupted.
        assert_eq!(gate.project_programs(r_12, 0, 0, at(0)).buttons, 0);
        assert_eq!(gate.project_programs(r_12, left | right, 0, at(10)).buttons, 0);
        assert_eq!(gate.project_programs(r_12, right, 0, at(160)).buttons, 0);
        assert_eq!(gate.project_programs(r_21, left | right, 0, at(210)).buttons, T::X.mask());
        assert_eq!(gate.project_programs(r_21, right, 0, at(230)).buttons, T::X.mask());
        assert_eq!(gate.project_programs(r_21, left | right, 0, at(240)).buttons, T::X.mask());
        assert_eq!(gate.project_programs(r_21, right, 0, at(270)).buttons, T::X.mask());
        assert_eq!(
            gate.project_programs(r_21, left | right, 0, at(320)).buttons,
            T::A.mask() | T::B.mask() | T::X.mask(),
        );

        // 2. Same lease/scope DoublePress window edit (500ms -> 100ms) within <=250ms while released:
        //    prior 200ms click cannot false-trigger under the new 100ms window.
        assert_eq!(gate.project_programs(r_wide, 0, 0, at(330)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, left, 0, at(340)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, 0, 0, at(540)).buttons, 0);
        assert_eq!(gate.project_programs(r_narrow, 0, 0, at(560)).buttons, 0);
        assert_eq!(gate.project_programs(r_narrow, left, 0, at(590)).buttons, 0);
        assert_eq!(gate.project_programs(r_narrow, 0, 0, at(620)).buttons, 0);
        assert_eq!(gate.project_programs(r_narrow, left, 0, at(680)).buttons, T::A.mask());

        // 3. Same lease/scope DoublePress window edit while still physically held (<=250ms):
        //    immediately drops neutral, requires physical release, and release does not seed tap 1.
        assert_eq!(gate.project_programs(r_wide, left, 0, at(700)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, left, 0, at(750)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, 0, 0, at(770)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, left, 0, at(800)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, 0, 0, at(830)).buttons, 0);
        assert_eq!(gate.project_programs(r_wide, left, 0, at(900)).buttons, T::A.mask());
    }
}


#[cfg(test)]
#[test]
fn w52_stick_ring_live_route_menu_gap_collision_and_receipt_gate(){
    use NativeSource as S;
    use NativeTarget as T;
    let start=ActionDeviceInstant::now();
    let at=|ms|start+ActionDeviceDuration::from_millis(ms);
    let entries=std::collections::BTreeMap::from([(S::LeftStickRing,T::A)]);
    let commands=NativeCommandBank::from([(S::RightStickRing,NativeCommandProgram{
        commands:vec![NativeCommand{id:1,target:T::A,activator:NativeActivator::Press,subcommands:vec![]}],
    })]);
    let scope=serde_json::json!({"fixture":1});
    let route=|generation|Some(((1,2,3,4),Some(generation),Some((&scope,None)),&entries,&commands));
    let mut gate=NativeSourceGate::default();
    let sample=|gate:&mut NativeSourceGate, route, raw:[i16;4], menu, ms|{
        let [lx,ly,rx,ry]=raw;
        let original=crate::vpad::VirtualPadState{lx,ly,rx,ry,..Default::default()};
        let (levels,blocked)=gate.sample_stick_rings(
            route,raw,original,menu,at(ms),[haptics::StickCurveConfig::default();2]);
        let projected=gate.project_programs(route,levels,blocked,at(ms));
        let mut actual=original;
        projected.apply(&mut actual);
        assert_eq!([actual.lx,actual.ly,actual.rx,actual.ry],raw);
        actual
    };
    let pair=[30000,0,0,-30000];
    assert_eq!(sample(&mut gate,route(7),pair,0,0).buttons,0); // held on entry
    sample(&mut gate,route(7),[0;4],0,10);
    gate.previous=Some(Default::default());
    let both=sample(&mut gate,route(7),pair,0,20);
    assert_eq!(both.buttons,T::A.mask());
    let witnesses=gate.introduced_targets(Default::default(),both);
    assert!(witnesses.iter().all(Option::is_none)); // shared target, no false receipt
    gate.previous=Some(both);
    assert_eq!(sample(&mut gate,route(7),pair,1,30).buttons,T::A.mask());
    assert_eq!(sample(&mut gate,route(7),[30000,0,0,0],0,40).buttons,0);
    sample(&mut gate,route(7),[0;4],0,50);
    gate.previous=Some(Default::default());
    let one=sample(&mut gate,route(7),[30000,0,0,0],0,60);
    assert_eq!(one.buttons,T::A.mask());
    assert_eq!(gate.introduced_targets(Default::default(),one)[S::LeftStickRing as usize],Some(T::A));
    assert_eq!(gate.introduced_targets(one,one)[S::LeftStickRing as usize],None); // physical target already down
    assert_eq!(sample(&mut gate,route(7),pair,0,400).buttons,0); // stale clock
    assert_eq!(sample(&mut gate,route(8),pair,0,410).buttons,0);
    assert_eq!(sample(&mut gate,None,pair,0,420).buttons,0);
    assert_eq!(sample(&mut gate,route(8),pair,0,430).buttons,0);
    sample(&mut gate,route(8),[0;4],0,440);
    assert_eq!(sample(&mut gate,route(8),pair,0,450).buttons,T::A.mask());
    // Existing production post-write failure retires the gate/receipt owner.
    // Here a failed delivery cannot become a successful witness on re-entry.
    gate=NativeSourceGate::default();
    assert_eq!(sample(&mut gate,route(8),pair,0,460).buttons,0);
    assert!(gate.introduced_targets(Default::default(),Default::default()).iter().all(Option::is_none));
    let empty_entries=std::collections::BTreeMap::new();
    let empty_commands=NativeCommandBank::new();
    let unbound=Some(((1,2,3,4),Some(8),Some((&scope,None)),&empty_entries,&empty_commands));
    assert_eq!(sample(&mut gate,unbound,[0;4],0,470).buttons,0);
    assert_eq!(sample(&mut gate,unbound,pair,0,480).buttons,0);
}

#[cfg(test)]
#[test]
fn m55e_relaunch_drops_old_tap_and_latches_only_the_still_held_source() {
    use std::collections::BTreeMap;
    use NativeSource::{LeftStickClick, RightStickClick};
    use NativeTarget::{B, X};
    let entries = BTreeMap::from([(LeftStickClick, B)]);
    let programs = NativeCommandBank::from([(
        RightStickClick,
        NativeCommandProgram {
            commands: vec![NativeCommand {
                id: 1, target: X, activator: NativeActivator::DoublePress { window_ms: 200 },
                subcommands: vec![],
            }],
        },
    )]);
    // Same controller, settings and active AppId; only the launch instance changes.
    let generation = |instance| ((9, instance, 5, 7), Some(3), None, &entries, &programs);
    let old = Some(generation(11));
    let new = Some(generation(12));
    let mut gate = NativeSourceGate::default();
    let now = ActionDeviceInstant::now();
    let mut frame = |route, raw, ms| {
        let sources = native_source_sample(raw, Default::default(), Default::default(), [None; 2]);
        let out = gate.project_programs(route, sources, 0, now + ActionDeviceDuration::from_millis(ms));
        assert_eq!(out.consumed_buttons & shm::GUIDE, 0, "a game cannot consume Guide");
        let mut written = crate::vpad::VirtualPadState {
            buttons: raw & !out.consumed_buttons,
            ..Default::default()
        };
        out.apply(&mut written);
        written.buttons
    };
    let (left, right, guide) = (0x0040, 0x0080, shm::GUIDE);
    assert_eq!(frame(old, 0, 0), 0);
    assert_eq!(frame(old, right, 10), 0);
    assert_eq!(frame(old, left, 20), B.mask()); // old right release seeded a double tap
    assert_eq!(frame(new, left, 30), 0); // the held left press did not start in this launch
    assert_eq!(frame(new, right, 40), 0); // simultaneous old left lift and new right down
    assert_eq!(frame(new, left, 50), B.mask()); // rearmed left is independent of the right timer
    assert_eq!(frame(new, right, 60), X.mask()); // two right presses *in the new launch*

    // No admitted Steam publication (e.g. only a non-Steam shortcut is running).
    // Physical bits still exist; game-authored output, including prior X, must not.
    assert_eq!(frame(None, guide | right, 70), guide | right);
    assert_eq!(frame(None, guide, 80), guide);
    let returned = Some(generation(13));
    assert_eq!(frame(returned, guide, 90), guide);
    assert_eq!(frame(returned, guide | right, 100), guide); // no pre-shortcut tap
    assert_eq!(frame(returned, 0, 110), 0); // Guide release is never a game action
    assert_eq!(frame(returned, right, 120), X.mask());
    assert_eq!(frame(returned, 0, 130), 0);
    assert_eq!(frame(returned, guide, 140), guide); // fresh bare Guide after the route is armed
    assert_eq!(frame(returned, 0, 150), 0);
}

#[cfg(test)]
mod m55i_identity_regressions {
use super as pads;
use pads::reorder::{IdentityConflicts,InputSourceKind,PhysicalDeviceKey,TransportKind,ControllerSlotManager,DiscoveredDevice};
fn twin(id:u32, typ:TransportKind, source:InputSourceKind)->DiscoveredDevice{
 let path=pads::with_hardware_token(format!("endpoint-{source:?}-{id}-7"),Some("identical firmware serial"));
 DiscoveredDevice{stream_id:id,physical_key:PhysicalDeviceKey::from_hardware(42,2,Some(&path),"Twin"),name:"Twin".into(),vendor_id:42,product_id:2,transport:typ,source,device_path:Some(path)}
}
fn ranked(d:&DiscoveredDevice, pref:&[PhysicalDeviceKey], c:&IdentityConflicts)->usize{pads::slot_order_rank_for_inventory(pref,d.vendor_id,d.product_id,d.device_path.as_deref().unwrap(),&d.name,false,c)}
#[test]
fn duplicate_firmware_tag_probe(){
 let a=twin(10,TransportKind::Bluetooth,InputSourceKind::Sdl3);let b=twin(20,TransportKind::Usb,InputSourceKind::Sdl3);
 let pref=[a.physical_key.clone()];let mut c=IdentityConflicts::default(); c.observe(&[a.clone(),b.clone()]);
 let ranks=[ranked(&a,&pref,&c),ranked(&b,&pref,&c)];
 let mut mgr=ControllerSlotManager::with_saved_order(pref.to_vec());
 let got=mgr.reconcile_with_conflicts(&[a.clone(),b],&c);
 assert_eq!((ranks,got.slots.len()),([usize::MAX,usize::MAX],2),"a non-unique explicit hardware tag must not identify a single owner");
 assert!(got.slots.iter().all(|s|s.physical_key.is_session_endpoint()));
 assert!(got.suppressed_stream_ids.is_empty());
 assert_eq!(mgr.preferred_order(),&pref);
 let got=mgr.reconcile(&[a.clone()]);
 assert!(got.slots[0].physical_key.is_session_endpoint());
 assert_eq!(ranked(&a,&pref,&c),usize::MAX);
}
#[test]
fn real_cross_backend_alias_and_independent_transport(){
 let a=twin(10,TransportKind::Bluetooth,InputSourceKind::Sdl3);let e=twin(11,TransportKind::Bluetooth,InputSourceKind::Evdev);let b=twin(20,TransportKind::Usb,InputSourceKind::Sdl3);
 let mut mgr=ControllerSlotManager::default();
 let mut c=IdentityConflicts::default();c.observe(&[a.clone(),e.clone()]); assert!(!c.blocks(&a.physical_key));
 let x=mgr.reconcile(&[a.clone(),e.clone()]);
 assert_eq!(x.slots.len(),1);assert_eq!(x.slots[0].stream_id,10);assert_eq!(x.suppressed_stream_ids,vec![11]);
 let x=mgr.reconcile(&[b,a,e]);assert_eq!(x.slots.iter().map(|s|s.stream_id).collect::<Vec<_>>(),vec![20,10]);assert_eq!(x.suppressed_stream_ids,vec![11]);
}
#[test]
fn same_transport_twins_and_exact_duplicate_rows(){
 let a=twin(10,TransportKind::Usb,InputSourceKind::Sdl3);let b=twin(20,TransportKind::Usb,InputSourceKind::Sdl3);let mut mgr=ControllerSlotManager::default();
 let one=mgr.reconcile(&[a.clone(),a.clone()]);assert_eq!(one.slots.len(),1);assert!(!one.slots[0].physical_key.is_session_endpoint());
 let two=mgr.reconcile(&[a,b]);assert_eq!(two.slots.len(),2);assert!(two.slots.iter().all(|s|s.physical_key.is_session_endpoint()));
}
#[test]
fn fresh_manager_inherits_disproved_token_not_seat(){
 let a=twin(10,TransportKind::Usb,InputSourceKind::Sdl3);let b=twin(20,TransportKind::Usb,InputSourceKind::Sdl3);let raw=a.physical_key.clone();
 let mut conflicts=IdentityConflicts::default();conflicts.observe(&[a.clone(),b]);let mut fresh=ControllerSlotManager::with_saved_order(vec![raw.clone()]);
 let x=fresh.reconcile_with_conflicts(&[a],&conflicts);assert_ne!(x.slots[0].physical_key,raw);assert_eq!(fresh.preferred_order(),&[raw]);assert!(x.slots[0].physical_key.is_session_endpoint());
}
#[test]
fn runtime_live_projection_and_manual_priority_use_same_identity_conflicts() {
    let id = |n| pads::with_hardware_token(format!("sdl-{n}-7"), Some("twins"));
    let stable_id = pads::with_hardware_token("sdl-9-7".to_string(), Some("verified different hardware"));
    let input = pads::live_slot_inventory([
        (42,2,id(1),"Twin Bluetooth".into()),
        (42,2,id(2),"Twin USB".into()),
        (42,2,stable_id,"Other".into())
    ],InputSourceKind::Sdl3);
    assert_eq!(input[0].physical_key,input[1].physical_key);
    let preferences=[input[2].physical_key.clone(),input[0].physical_key.clone()];
    let mut c=IdentityConflicts::default();c.observe(&input);
    assert_eq!([ranked(&input[0],&preferences,&c),ranked(&input[1],&preferences,&c),ranked(&input[2],&preferences,&c)],[usize::MAX,usize::MAX,0]);
    let mut mgr=ControllerSlotManager::with_saved_order(preferences.to_vec());
    let slots=mgr.reconcile_with_conflicts(&input,&c).slots;
    assert_eq!(slots.len(),3);assert_eq!(slots[0].physical_key,preferences[0]);
    assert!(mgr.capture_reorder(0,1).is_none());assert!(!mgr.reorder(0,1));assert_eq!(mgr.preferred_order(),&preferences);
}
#[test]
fn explicit_owner_pinned_composite_keeps_verified_cross_backend_alias() {
    let id_s="sdl-17-8#ip=odin-0".to_string();let id_e="linux-event21-7#ip=odin-0".to_string();
    let mut a=twin(10,TransportKind::BuiltIn,InputSourceKind::Sdl3);
    let mut e=twin(11,TransportKind::Usb,InputSourceKind::Evdev);
    a.device_path=Some(id_s.clone());a.physical_key=PhysicalDeviceKey::from_hardware(42,2,Some(&id_s),"Twin");
    e.device_path=Some(id_e.clone());e.physical_key=PhysicalDeviceKey::from_hardware(42,2,Some(&id_e),"Twin");
    assert_eq!(a.physical_key,e.physical_key);assert_eq!(a.physical_key.as_str(),"inputplumber:odin-0");
    let mut c=IdentityConflicts::default();c.observe(&[a.clone(),e.clone()]);assert!(!c.blocks(&a.physical_key));
    let mut m=ControllerSlotManager::default();let x=m.reconcile_with_conflicts(&[a,e],&c);
    assert_eq!(x.slots.len(),1);assert_eq!(x.slots[0].stream_id,10);assert_eq!(x.suppressed_stream_ids,[11]);
}

}
