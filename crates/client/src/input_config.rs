//! Steam Input bindings for a game (ISteamInput in our steamclient): the
//! controller_mappings VDF that maps an Xbox-style pad to the game's actions.
//! Looked up like Steam's client does: the player's own configuration
//! first, then the configuration the game ships, then the game's official
//! configurations (Workshop files listed in its app info), unless the player
//! explicitly picked a configuration in Settings → Controller.

use model::AppId;
use net::Connection;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, Ordering::{Acquire, Release, AcqRel}};
use std::time::{Duration, Instant};
pub use vdf::controller::{Control, LayoutDocument, Output, key_name as controller_key_name};
use vdf::controller::MAX_BYTES;

mod storage;
mod cursor_sets;
mod title_handoff;
mod action_set_editor;
mod axis_controls;
mod gyro_layers;
pub use gyro_layers::{gyro_edit_layer_scopes, gyro_parent_scope};
pub use axis_controls::{NativeStickMode, NativeStickOptions, NativeStickSide};
pub(crate) mod community;
pub(crate) mod current;
pub use community::{CommunityCursor, CommunityQuery, CommunitySort, CommunityDownload, CommunityLayout, CommunityPage, LayoutRequest};

/// Pads we read through XInput, best match first.
const TYPES: &[&str] = &[
    "controller_xboxone",
    "controller_xbox360",
    "controller_xboxelite",
    "controller_generic",
    "controller_ps4",
    "controller_ps5",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingOrigin {
    UserFile,
    UserWorkshop(u64),
    GameFile,
    Official(u64),
    CustomFile,
    Template,
    Community(u64),
    Custom,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BindingChoice {
    #[default]
    Auto,
    LocalFile(PathBuf),
    Workshop(u64),
    Template(TemplateChoice),
    Community(u64),
    Custom(LayoutId),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TemplateChoice {
    BuiltIn(BuiltInTemplate),
    Installed(TemplateFileName),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BuiltInTemplate {
    Gamepad,
    Camera,
    Keyboard,
    Precision,
}

impl BuiltInTemplate {
    pub const ALL: [Self; 4] = [Self::Gamepad, Self::Camera, Self::Keyboard, Self::Precision];

    fn text(self) -> &'static str {
        match self {
            Self::Gamepad => include_str!("input_config/templates/gamepad.vdf"),
            Self::Camera => include_str!("input_config/templates/camera.vdf"),
            Self::Keyboard => include_str!("input_config/templates/keyboard.vdf"),
            Self::Precision => include_str!("input_config/templates/precision.vdf"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String")]
pub struct LayoutId(String);

impl TryFrom<String> for LayoutId {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(s.to_ascii_lowercase()))
        } else {
            Err("expected a 32-digit hexadecimal layout ID")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String")]
pub struct TemplateFileName(String);

impl TryFrom<String> for TemplateFileName {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.len() <= 255 && s.len() > 4 && s.to_ascii_lowercase().ends_with(".vdf")
            && !s.starts_with(['.', ' '])
            && !s.chars().any(|c| c.is_control() || "/\\:<>|?*".contains(c) || c == '"')
        {
            Ok(Self(s))
        } else {
            Err("expected one .vdf basename")
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionSetSummary {
    pub name: String,
    pub title: String,
    pub is_layer: bool,
    /// `(source, input_or_mode, action_names)`
    pub bindings: Vec<(String, String, Vec<String>)>,
}

/// Actual Steam Input API state after a game call. This is not an editor
/// selection, a layout document acknowledgement or a virtual pad sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedInputActionSet {
    pub set: Option<String>,
    pub layers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputActionReadout {
    pub native: Option<ObservedInputActionSet>,
    pub legacy: Option<ObservedInputActionSet>,
    pub virtual_output_verified: bool,
}

impl ActionSetSummary {
    /// Only the exact live foreground launch, document and controller
    /// generation can contribute to the applied runtime layer.
    pub fn input_action_readout(app: AppId, account: u32, revision: u64, digest: &str,
        device: u32) -> Option<InputActionReadout> {
        if !crate::pads::action_input_device_is_current(device) { return None; }
        let config_generation=GAME_CONTROLLER_CONFIG_CACHE.get().and_then(|cache|cache.try_lock().ok())
            .map(|cache|cache.readback_generation);
        let runtime = action_runtime().lock().unwrap_or_else(|e| e.into_inner());
        let current = foreground_current(&runtime, app, Instant::now())?;
        if current.proof.account != account || current.proof.revision != revision
            || current.proof.digest != digest { return None; }
        let summarize = |entry: &RuntimeActionReceipt| {
            use crate::ipc::protocol::InputActionApi;
            (entry.current_for(&current, device, Instant::now())
                && match entry.observation.api {
                    InputActionApi::Native => true,
                    InputActionApi::Legacy { slot, connection } =>
                        crate::pads::action_input_legacy_route_is_current(device, slot, connection),
                })
                .then(|| ObservedInputActionSet {
                    set: entry.observation.set.clone(),
                    layers: entry.observation.layers.clone(),
                })
        };
        let native = runtime.native.get(&device).and_then(summarize);
        let legacy = runtime.legacy.get(&device).and_then(summarize);
        let now = Instant::now();
        let virtual_output_verified = runtime.virtual_write.get(&device).is_some_and(|entry| {
            Some(entry.scope.config_generation)==config_generation
                && entry.scope.launch.ptr_eq(&Arc::downgrade(&current.launch))
                && entry.scope.active_epoch == current.active_epoch && fresh(entry.at, now, SDL_READY_MAX_AGE)
                && runtime.foreground.as_ref().and_then(|fg| fg.sdl_ready.get(&device))
                    .is_some_and(|sdl| sdl.scope == entry.scope && fresh(sdl.at, now, SDL_READY_MAX_AGE))
        });
        Some(InputActionReadout { native, legacy, virtual_output_verified })
    }

    pub fn input_action_device_generation(device_id: &str) -> Option<u32> {
        crate::pads::action_input_device_generation(device_id)
    }
}

struct RuntimeActionReceipt {
    // The first sequence in this uninterrupted set/layer interval; polls cannot
    // reuse an old projection after leaving and re-entering the same layer.
    layer_epoch: u64,
    focus: Weak<()>,
    config_generation: Option<u64>,
    launch: Weak<StagedActionLaunch>,
    active_epoch: u64,
    at: Instant,
    pid: u32,
    observation: crate::ipc::protocol::InputActionObservation,
}

impl RuntimeActionReceipt {
    fn next_layer_epoch(previous: Option<&Self>, launch: &Weak<StagedActionLaunch>, focus: &Weak<()>,
        config_generation: Option<u64>, observation: &crate::ipc::protocol::InputActionObservation, now: Instant) -> u64 {
        previous.filter(|old| old.launch.ptr_eq(launch) && old.focus.ptr_eq(focus)
            && old.config_generation == config_generation && old.observation.revision == observation.revision
            && old.observation.set == observation.set && old.observation.layers == observation.layers
            && fresh(old.at, now, Duration::from_secs(2)))
            .map_or(observation.sequence, |old| old.layer_epoch)
    }

    fn current_for(&self, current: &CurrentAction, device: u32, now: Instant) -> bool {
        self.focus.upgrade().is_some()
            && self.launch.ptr_eq(&Arc::downgrade(&current.launch))
            && self.active_epoch == current.active_epoch
            && fresh(self.at, now, Duration::from_secs(2))
            && self.observation.device == device
            && self.observation.instance == current.launch.key.instance
            && self.observation.revision == current.proof.revision
            && self.observation.layout_sha256 == current.proof.digest
    }

    fn native_matches(&self, current: &CurrentAction, device: u32, generation: u64,
        index: usize, now: Instant) -> bool {
        self.current_for(current, device, now)
            && self.config_generation == Some(generation)
            && current.launch.layout_ack.load(Acquire)
            && matches!(self.observation.api, crate::ipc::protocol::InputActionApi::Native)
            && current.proof.sets.get(index).is_some_and(|set| !set.is_layer
                && self.observation.set.as_deref() == Some(set.name.as_str()))
    }
}

/// SHA-256 over canonical parsed layout, matching the editor's prior SHA256
/// field. Kept here because this crate has no sha2 dependency; use standard
/// FIPS 180-4 compression and known-answer fixtures, not a process hash.
fn layout_sha256(doc: &LayoutDocument) -> String {
    sha256_hex(doc.write().as_bytes())
}
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
        0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
        0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
        0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
        0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
        0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
        0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
        0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2,
    ];
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 { padded.push(0); }
    padded.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    let mut state: [u32; 8] = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().expect("four bytes"));
        }
        for i in 16..64 {
            let s0 = w[i-15].rotate_right(7)^w[i-15].rotate_right(18)^(w[i-15]>>3);
            let s1 = w[i-2].rotate_right(17)^w[i-2].rotate_right(19)^(w[i-2]>>10);
            w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
        }
        let [mut a,mut b,mut c,mut d,mut e,mut f,mut g,mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6)^e.rotate_right(11)^e.rotate_right(25);
            let ch = (e&f)^(!e&g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2)^a.rotate_right(13)^a.rotate_right(22);
            let maj = (a&b)^(a&c)^(b&c);
            let t2 = s0.wrapping_add(maj);
            h=g; g=f; f=e; e=d.wrapping_add(t1); d=c; c=b; b=a; a=t1.wrapping_add(t2);
        }
        for (x,y) in state.iter_mut().zip([a,b,c,d,e,f,g,h]) { *x=x.wrapping_add(y); }
    }
    state.iter().map(|v|format!("{v:08x}")).collect::<Vec<_>>().join("")
}

#[derive(Debug)]
struct ActionProof {
    gyro_layers: OnceLock<gyro_layers::Catalog>,
    app: AppId,
    account: u32,
    revision: u64,
    choice: BindingChoice,
    document: LayoutDocument,
    digest: String,
    sets: Vec<ActionSetSummary>,
    steam_root: PathBuf,
    install_dir: PathBuf,
}
/// An inspection is authorized synchronously by the current actor before a
/// worker starts. Login is the actor's published LaunchEpoch, not the UI QAM
/// counter. Paths are the actual root and explicitly selected copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectionTicket {
    owner: u64, login: u64, request: u64, app: AppId,
    steam_root: PathBuf, install_dir: PathBuf,
    revision: u64, choice: BindingChoice, preferences: u64,
}
impl InspectionTicket {
    fn valid(&self) -> bool {
        self.owner != 0 && model::account_id(self.owner) != 0 && self.login != 0
            && self.request != 0 && self.app != 0 && !self.steam_root.as_os_str().is_empty()
    }
    fn selection_current(&self) -> bool {
        selection(self.app) == (self.revision,self.choice.clone())
            && crate::preferences_revision() == self.preferences
    }
}
// Inspection UI snapshot; never creates runtime launch proof.
struct InspectedDocument {
    ticket: InspectionTicket,
    document: LayoutDocument,
    digest: String,
    sets: Vec<ActionSetSummary>,
}

impl InspectedDocument {
    fn display(&self) -> (LayoutDocument, Vec<ActionSetSummary>, String) {
        // These owned fields are assembled together at publication and never
        // changed in production. The returned document is only a display copy.
        (self.document.clone(), self.sets.clone(), self.digest.clone())
    }
}
#[derive(Default)]
struct InspectionBook {
    latest: Option<InspectionTicket>,
    document: Option<InspectedDocument>,
    completed: bool,
    retired_through: u64,
}
impl InspectionBook {
    fn register(&mut self, ticket: InspectionTicket) -> bool {
        if !ticket.valid() || ticket.login <= self.retired_through
            || self.latest.as_ref().is_some_and(|old|
                old.login > ticket.login || (old.login == ticket.login
                    && (old.owner != ticket.owner || old.request >= ticket.request)))
        { return false; }
        self.document = None;
        self.completed = false;
        self.latest = Some(ticket);
        true
    }
    fn current(&self, ticket: &InspectionTicket) -> bool {
        ticket.valid() && ticket.login > self.retired_through && self.latest.as_ref() == Some(ticket)
    }
    fn retire(&mut self, owner: u64, login: u64) {
        if owner == 0 || login == 0 || self.latest.as_ref().is_some_and(|old|
            old.login == login && old.owner != owner) { return; }
        self.retired_through = self.retired_through.max(login);
        if self.latest.as_ref().is_some_and(|old| old.owner == owner && old.login == login) {
            self.latest = None;
            self.document = None;
            self.completed = false;
        }
    }
    fn finish(&mut self, ticket: &InspectionTicket, document: Option<LayoutDocument>) -> bool {
        if !self.current(ticket) || self.completed { return false; }
        self.completed = true;
        self.document = document.map(|document| {
            let (document, sets, digest) = selected_display_document(document);
            InspectedDocument { ticket: ticket.clone(), document, digest, sets }
        });
        true
    }
    // Reject a session that the existing actor book knows was retired or
    // superseded. An unobserved session still needs the caller's actor scope.
    fn display_session_not_retired(&self, owner: u64, login: u64) -> bool {
        login > self.retired_through && self.latest.as_ref().is_none_or(|ticket|
            ticket.login < login || (ticket.login == login && ticket.owner == owner))
    }

    fn scoped_document(&self, choice: &BindingChoice, root: &Path, owner: u64, login: u64,
        app: AppId, install: &Path, revision: u64, preferences: u64) -> Option<&InspectedDocument> {
        let snapshot = self.document.as_ref()?;
        let t = &snapshot.ticket;
        (self.current(t) && t.owner == owner && t.login == login && t.app == app
            && t.revision == revision && &t.choice == choice && t.preferences == preferences
            && t.steam_root == root && t.install_dir == install).then_some(snapshot)
    }

    fn read(&self, choice: &BindingChoice, root: &Path, owner: u64, login: u64,
        app: AppId, install: &Path, revision: u64, preferences: u64) -> Option<LayoutDocument> {
        // An inspected automatic default is browse-only, not this game's
        // selected device layout and never an editing or runtime authority.
        if *choice == BindingChoice::Auto { return None; }
        let snapshot = self.scoped_document(choice, root, owner, login, app, install, revision, preferences)?;
        (snapshot.digest == layout_sha256(&snapshot.document)).then(|| snapshot.document.clone())
    }
}
static INSPECTED_DOCUMENT: OnceLock<Mutex<InspectionBook>> = OnceLock::new();
fn inspection_book() -> &'static Mutex<InspectionBook> {
    INSPECTED_DOCUMENT.get_or_init(|| Mutex::new(InspectionBook::default()))
}
pub fn begin_inspect(owner: u64, login: u64, request: u64, app_id: AppId,
    steam_root: &Path, install_dir: &Path) -> Option<InspectionTicket> {
    let (revision,choice) = selection(app_id);
    let ticket = InspectionTicket { owner, login, request, app: app_id, revision, choice,
        preferences: crate::preferences_revision(), steam_root: steam_root.to_owned(), install_dir: install_dir.to_owned() };
    if !ticket.valid() || !ticket.selection_current() { return None; }
    inspection_book().lock().unwrap_or_else(|e| e.into_inner()).register(ticket.clone()).then_some(ticket)
}
pub fn inspection_is_current(ticket: &InspectionTicket) -> bool {
    inspection_book().lock().unwrap_or_else(|e| e.into_inner()).current(ticket)
        && ticket.selection_current()
}
pub fn retire_inspections(owner: u64, login: u64, generation: u64) {
    inspection_book().lock().unwrap_or_else(|e| e.into_inner()).retire(owner,login);
    // The actor's existing connection retirement also retires downloads
    // already in flight for that account; it never grants a new request.
    if owner != 0 && login != 0 {
        community::retire_downloads((owner, login, generation));
    }
}
// Resolution is only a candidate. A real, current launch must bind it and
// a independently observed compositor foreground must explicitly publish it.
// The IPC token itself is never put into UI state, logs or persistent config.
#[derive(Clone, PartialEq, Eq)]
struct ActionLaunchKey {
    owner: u64, login_epoch: u64, app: AppId, token_hash: String, instance: u64,
}
impl ActionLaunchKey {
    fn new(owner:u64,login_epoch:u64,app:AppId,token:&str,instance:u64)->Option<Self>{
        if owner==0 || model::account_id(owner)==0 || login_epoch==0 || app==0
            || token.is_empty() || token.len()>256 || instance==0 {return None;}
        Some(Self{owner,login_epoch,app,token_hash:sha256_hex(token.as_bytes()),instance})
    }
}

struct StagedActionLaunch {
    key: ActionLaunchKey,
    proof: Weak<ActionProof>,
    live: AtomicBool,
    layout_ack: AtomicBool,
    observation_floor: Mutex<Instant>,
}
struct SdlReadyReceipt {
    scope: VirtualActionScope,
    at: Instant,
    sole: bool,
}
struct ForegroundPublication {
    // A cover or a gap in foreground evidence ends this interval even when
    // the same process and active AppId return. Keep sequence fences intact.
    focus: Arc<()>,
    launch: Weak<StagedActionLaunch>,
    active_epoch:u64,
    observed_at:Instant,
    sdl_ready:HashMap<u32,SdlReadyReceipt>,
}
#[derive(Default)]
struct ActionRuntime {
    latest: HashMap<AppId,Weak<StagedActionLaunch>>,
    foreground:Option<ForegroundPublication>,
    native: HashMap<u32, RuntimeActionReceipt>,
    legacy: HashMap<u32, RuntimeActionReceipt>,
    virtual_write: HashMap<u32,VirtualActionWrite>,
    native_write:HashMap<(String,NativeSource),NativeWriteReceipt>,
}
static ACTION_RUNTIME: OnceLock<Mutex<ActionRuntime>> = OnceLock::new();
static ACTIVE_ACTIVATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const FOREGROUND_MAX_AGE:Duration=Duration::from_millis(500);
const SDL_READY_MAX_AGE:Duration=Duration::from_millis(250);
fn action_runtime()->&'static Mutex<ActionRuntime>{
    ACTION_RUNTIME.get_or_init(||Mutex::new(ActionRuntime::default()))
}
fn fresh(at:Instant,now:Instant,max_age:Duration)->bool{
    now.checked_duration_since(at).is_some_and(|age|age<=max_age)
}
fn latest_launch(runtime:&ActionRuntime,launch:&Arc<StagedActionLaunch>)->bool{
    launch.live.load(Acquire) && runtime.latest.get(&launch.key.app)
        .is_some_and(|latest|latest.ptr_eq(&Arc::downgrade(launch)))
}
#[derive(Clone)]
struct CurrentAction {
    launch:Arc<StagedActionLaunch>,
    proof:Arc<ActionProof>,
    active_epoch:u64,
}
fn checked_foreground(runtime:&ActionRuntime,app:AppId,active:AppId,activation:u64,
    selected:&(u64,BindingChoice),now:Instant)->Option<CurrentAction>{
    let fg=runtime.foreground.as_ref()?;
    let launch=fg.launch.upgrade()?;
    let proof=launch.proof.upgrade()?;
    if app==0 || active!=app || launch.key.app!=app || proof.app!=app
        || proof.account!=model::account_id(launch.key.owner)
        || fg.active_epoch!=activation
        || !fresh(fg.observed_at,now,FOREGROUND_MAX_AGE)
        || !latest_launch(runtime,&launch)
        || selected!=&(proof.revision,proof.choice.clone()) {return None;}
    Some(CurrentAction{launch,proof,active_epoch:fg.active_epoch})
}
fn foreground_current(runtime:&ActionRuntime,app:AppId,now:Instant)->Option<CurrentAction>{
    checked_foreground(runtime,app,active_game_app_id(),ACTIVE_ACTIVATION.load(Acquire),&selection(app),now)
}
fn current_action_publication(app:AppId)->Option<CurrentAction>{
    let runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
    foreground_current(&runtime,app,Instant::now())
}
fn same_publication(a:&CurrentAction,b:&CurrentAction)->bool{
    a.active_epoch==b.active_epoch && Arc::ptr_eq(&a.launch,&b.launch) && Arc::ptr_eq(&a.proof,&b.proof)
}

fn display_publication_matches(current: &CurrentAction, choice: &BindingChoice, steam_root: &Path,
    owner: u64, login: u64, app_id: AppId, install_dir: &Path, revision: u64) -> bool {
    let key = &current.launch.key;
    let proof = &current.proof;
    key.owner == owner && key.login_epoch == login && key.app == app_id
        && proof.account == model::account_id(owner) && proof.app == app_id
        && &proof.choice == choice && proof.revision == revision
        && proof.steam_root == steam_root && proof.install_dir == install_dir
}
fn clear_sdl_receipt(runtime:&mut ActionRuntime,generation:u32){
    if let Some(fg)=runtime.foreground.as_mut(){fg.sdl_ready.remove(&generation);}
    runtime.virtual_write.remove(&generation);
}

/// A nonmatching or retired SDL handle cannot withdraw its companion's receipt.
pub(crate) fn retire_scoped_r5_device(generation:u32){
    if let Some(lock)=ACTION_RUNTIME.get(){
        clear_sdl_receipt(&mut lock.lock().unwrap_or_else(|e|e.into_inner()),generation);
    }
}
fn note_sdl_ready(stamp:&mut VirtualActionStamp,sole:bool)->bool {
    static NEXT_LEASE:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    let now=Instant::now();
    let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
    let current=&stamp.current;
    if foreground_current(&runtime,current.proof.app,now).is_none_or(|next|!same_publication(current,&next)){return false;}
    let fg=runtime.foreground.as_mut().expect("validated current publication");
    if let Some(ready)=fg.sdl_ready.get_mut(&stamp.generation).filter(|ready|
        ready.scope.same_inputs(&stamp.scope) && fresh(ready.at,now,SDL_READY_MAX_AGE)){
        stamp.scope.lease=ready.scope.lease;
        ready.at=now;
        ready.sole=sole;
    }else{
        // Loss/reacquisition in the same foreground launch is still a new
        // R5 lease. A queued release or chord from the previous lease dies.
        stamp.scope.lease=NEXT_LEASE.fetch_add(1,AcqRel);
        fg.sdl_ready.insert(stamp.generation,SdlReadyReceipt{scope:stamp.scope.clone(),at:now,sole});
        runtime.virtual_write.remove(&stamp.generation);
    }
    true
}

fn independently_scoped_identity(proof: &ActionProof, device: &serde_json::Value, index: usize) -> Option<serde_json::Value> {
    let set = proof.sets.get(index)?;
    if set.is_layer || set.name.is_empty() || proof.sets.iter().filter(|other|other.name == set.name).count()!=1 {
        return None;
    }
    // The presentation summary is bounded and may not expose repeated VDF
    // layer objects. The actual document is the authority for uniqueness
    // and exclusion of every declared layer, not an editor preview row.
    if !native_commands::unique_program_preset_at(&proof.document, &set.name, index) { return None; }
    Some(serde_json::json!({
        "account": proof.account, "game": proof.app, "choice": proof.choice,
        "layout_sha256": proof.digest, "device": device,
        "set": set.name, "index": index,
    }))
}
fn identity_for_current(current:&CurrentAction,device:&serde_json::Value,index:usize)->Option<serde_json::Value>{
    let old=independently_scoped_identity(&current.proof,device,index)?;
    if !valid_native_endpoint(device){return Some(old);}
    let mut base=scoped_native_base(current.launch.key.owner,current.launch.key.login_epoch,current.proof.app,
        &current.proof.choice,&current.proof.digest,&current.proof.install_dir,device)?;
    base["set"]=old["set"].clone();base["index"]=old["index"].clone();
    Some(base)
}
fn saved_identity_well_formed(app:AppId,identity:&serde_json::Value,index:usize)->bool{
    app!=0 && identity.get("game").and_then(serde_json::Value::as_u64)==Some(app as u64)
        && identity.get("index").and_then(serde_json::Value::as_u64)==Some(index as u64)
        && identity.get("account").and_then(serde_json::Value::as_u64).is_some_and(|id|id>0 && id<=u32::MAX as u64)
        && identity.get("choice").is_some_and(|choice|serde_json::from_value::<BindingChoice>(choice.clone()).is_ok())
        && identity.get("layout_sha256").and_then(serde_json::Value::as_str)
            .is_some_and(|sha|sha.len()==64 && sha.bytes().all(|c|c.is_ascii_hexdigit()))
        && identity.get("set").and_then(serde_json::Value::as_str).is_some_and(|set|!set.is_empty())
        && identity.get("device").is_some_and(|d|d.is_object())
}


/// A desired setting is not an activation receipt. In particular the SDL
/// producer gives the local R5 state machine a set index; it never changes
/// a native game's ISteamInput/ISteamController action set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionSetRuntimeStatus {
    Unavailable,
    SavedOnly,
    SdlR5Ready,
    NativeObserved { sdl_r5_ready: bool },
}
impl ActionSetRuntimeStatus {
    pub fn is_saved(self)->bool{self!=Self::Unavailable}
    pub fn is_sdl_r5_ready(self)->bool{
        matches!(self, Self::SdlR5Ready | Self::NativeObserved { sdl_r5_ready: true })
    }
    pub fn native_action_set_applied(self)->bool{matches!(self, Self::NativeObserved { .. })}
    // Legacy observations do not include a set name. A virtual write proves
    // a button transition only. Neither can identify a game's active set.
    pub fn legacy_action_set_applied(self)->bool{false}
    pub fn virtual_action_set_applied(self)->bool{false}
}

impl ActionSetSummary {
    pub fn runtime_action_status(app:AppId,identity:&serde_json::Value,index:usize)->ActionSetRuntimeStatus{
        game_config_cache().lock().unwrap_or_else(|e|e.into_inner())
            .refresh_if_stale(&game_controller_config_path(),false);
        Self::cached_action_status(app,identity,index,Self::selection_revision(app))
    }

    /// The editor must never reload a file on the paint thread. Use the
    /// producer's bounded cache and require the displayed document revision.
    pub fn cached_action_status(app: AppId, identity: &serde_json::Value, index: usize,
        revision: u64) -> ActionSetRuntimeStatus {
        use ActionSetRuntimeStatus::*;
        if !saved_identity_well_formed(app,identity,index) { return Unavailable; }
        let Some(cache) = GAME_CONTROLLER_CONFIG_CACHE.get().and_then(|c| c.try_lock().ok())
            else { return Unavailable };
        if !cache.verified_current() || !cache.scoped_games.contains(&app) || !cache.store.games.contains_key(&app)
            || !cache.identities.get(&app).is_some_and(|ids| ids.contains(identity)) {
            return Unavailable;
        }
        if !cache.last_checked.is_some_and(|at| fresh(at, Instant::now(),
            Duration::from_millis(GAME_CONFIG_RELOAD_POLL_MS))) { return SavedOnly; }
        let config_generation = cache.readback_generation;
        let Ok(runtime) = action_runtime().try_lock() else { return SavedOnly };
        let now = Instant::now();
        let Some(current) = foreground_current(&runtime, app, now) else { return SavedOnly };
        let Some(device) = identity.get("device") else { return SavedOnly };
        if current.proof.revision != revision
            || identity_for_current(&current, device, index).as_ref() != Some(identity) {
            return SavedOnly;
        }
        let sdl_r5_ready = runtime.foreground.as_ref().is_some_and(|fg| fg.sdl_ready.values()
            .any(|receipt| receipt.scope.identity == *identity
                && receipt.scope.config_generation == config_generation
                && fresh(receipt.at, now, SDL_READY_MAX_AGE)));
        // Only a real per-controller native report can promote the saved
        // selection. The game may have independently chosen the same set.
        if let Some((generation, since)) = crate::pads::native_action_generation(device)
            && runtime.native.get(&generation).is_some_and(|entry|
                entry.at >= since && entry.native_matches(&current, generation, config_generation, index, now)) {
            return NativeObserved { sdl_r5_ready };
        }
        if sdl_r5_ready { SdlR5Ready } else { SavedOnly }
    }
    /// Revision transport ACK alone does not prove the native parsed action
    /// or any set was selected. Older legacy receivers do not ACK at all.
    pub fn layout_revision_acknowledged(app:AppId,account:u32,revision:u64,digest:&str)->bool{
        current_action_publication(app).is_some_and(|current|current.proof.account==account
            && current.proof.revision==revision && current.proof.digest==digest
            && current.launch.layout_ack.load(Acquire))
    }
    pub fn selection_revision(app_id: AppId) -> u64 { selection(app_id).0 }
    /// Legacy, cold-only read: never consumes an authenticated inspection or
    /// runtime launch proof without the full actor owner/login scope.
    pub fn selected_document(choice: &BindingChoice, steam_root: &Path, account: u32,
        app_id: AppId, install_dir: &Path) -> Option<LayoutDocument> {
        Self::selected_document_inner(choice, steam_root, account, None, app_id, install_dir)
    }

    /// Real current actor scope. A zero/unknown login may still read local
    /// configuration, but cannot consume any authenticated cached document.
    pub fn selected_document_scoped(choice: &BindingChoice, steam_root: &Path, owner: u64, login: u64,
        app_id: AppId, install_dir: &Path) -> Option<LayoutDocument> {
        if owner == 0 { return None; }
        Self::selected_document_inner(choice, steam_root, model::account_id(owner),
            (login != 0).then_some((owner,login)), app_id, install_dir)
    }

    /// Snapshot for the bounded controller-editor display worker only.
    /// It conveys neither permission to write nor evidence of an applied layout.
    /// Retries, view generations and delivery of this result belong to the caller.
    pub fn selected_display_scoped(choice: &BindingChoice, steam_root: &Path, owner: u64, login: u64,
        app_id: AppId, install_dir: &Path) -> Result<Option<(LayoutDocument, Vec<ActionSetSummary>, String)>, String> {
        let account = model::account_id(owner);
        if owner == 0 || account == 0 || login == 0 || app_id == 0 {
            return Err("controller display scope unavailable".into());
        }
        let selected = selection(app_id);
        let preferences = crate::preferences_revision();
        let selection_current = || selection(app_id) == selected && crate::preferences_revision() == preferences;
        let session_not_retired = || inspection_book().lock().unwrap_or_else(|e| e.into_inner())
            .display_session_not_retired(owner, login);
        if &selected.1 != choice || !session_not_retired() {
            return Err("controller display scope changed".into());
        }

        // The published proof is an immutable Arc with a canonical digest
        // and summaries from the same validated document. Recheck the live
        // publication, not its serialization, before returning those copies.
        if let Some(current) = current_action_publication(app_id)
            && display_publication_matches(&current, choice, steam_root, owner, login, app_id, install_dir, selected.0)
        {
            let proof = &current.proof;
            let display = (proof.document.clone(), proof.sets.clone(), proof.digest.clone());
            if selection_current() && session_not_retired()
                && current_action_publication(app_id).is_some_and(|next| same_publication(&current, &next))
            {
                return Ok(Some(display));
            }
            return Err("controller display publication changed".into());
        }

        // Explicit local choices cannot be Workshop choices. For Workshop,
        // only the exact actor-inspected snapshot is eligible; never pretend
        // a pending, unreadable or other copy's remote source was absent.
        if matches!(choice, BindingChoice::Workshop(_)) {
            let book = inspection_book().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snapshot) = book.scoped_document(choice, steam_root, owner, login,
                app_id, install_dir, selected.0, preferences)
            {
                let display = snapshot.display();
                if selection_current() {
                    return Ok(Some(display));
                }
                return Err("controller display selection changed".into());
            }
            return Err("selected Workshop layout has no current scoped readback".into());
        }

        let document = if matches!(choice, BindingChoice::Auto) {
            if steam_root.as_os_str().is_empty() {
                None
            } else {
                cold_auto_document(
                    cold_mapping(&player_config_dir(steam_root, account, app_id), 1),
                    || cold_workshop(steam_root, account, app_id),
                    || if install_dir.as_os_str().is_empty() { ColdRead::Absent }
                       else { cold_mapping(install_dir, 3) },
                )?
            }
        } else {
            let source = display_explicit_read(read_explicit_layout(choice, steam_root, account, app_id))?;
            source.map(|source| LayoutDocument::parse(&source.text)
                .map_err(|_| String::from("selected controller layout is invalid"))).transpose()?
        };
        let display = document.map(selected_display_document);
        if selection_current() && session_not_retired() {
            Ok(display)
        } else {
            Err("controller display scope changed".into())
        }
    }

    /// The actor's exact current Auto source generation for the display worker.
    /// No disk access, no launch/physical device claim and no editing authority.
    pub fn auto_display_stamp(steam_root: &Path, owner: u64, login: u64,
        app_id: AppId, install_dir: &Path) -> Option<(u8, u64, u64, String)> {
        if owner == 0 || login == 0 || app_id == 0 || model::account_id(owner) == 0 { return None; }
        let (revision, choice) = selection(app_id);
        if choice != BindingChoice::Auto { return None; }
        if !inspection_book().lock().ok()?.display_session_not_retired(owner, login) { return None; }
        if let Some(current) = current_action_publication(app_id)
            && display_publication_matches(&current, &choice, steam_root, owner, login, app_id, install_dir, revision)
        {
            return Some((1, current.launch.key.instance, current.active_epoch, current.proof.digest.clone()));
        }
        let book = inspection_book().lock().ok()?;
        let snapshot = book.scoped_document(&choice, steam_root, owner, login, app_id, install_dir,
            revision, crate::preferences_revision())?;
        Some((2, snapshot.ticket.request, snapshot.ticket.login, snapshot.digest.clone()))
    }

    /// A verified, unambiguous app-wide official default may be browsed, never
    /// treated as the selected device or fed into selected_document_scoped.
    /// Call only after the regular current/strict cold display has no source.
    pub fn selected_auto_default_display_scoped(steam_root: &Path, owner: u64, login: u64,
        app_id: AppId, install_dir: &Path) -> Result<Option<(LayoutDocument, Vec<ActionSetSummary>, String)>, String> {
        let account = model::account_id(owner);
        if owner == 0 || account == 0 || login == 0 || app_id == 0 { return Ok(None); }
        let (revision, choice) = selection(app_id);
        let preferences = crate::preferences_revision();
        if choice != BindingChoice::Auto { return Ok(None); }
        let (ticket, display) = {
            let book = inspection_book().lock().unwrap_or_else(|e| e.into_inner());
            let Some(snapshot) = book.scoped_document(&choice, steam_root, owner, login,
                app_id, install_dir, revision, preferences) else { return Ok(None); };
            (snapshot.ticket.clone(), snapshot.display())
        };
        // Repeat the complete higher-priority read, including non-Xbox
        // device configuration selectors; do not guess that they disappeared.
        if !auto_default_higher_sources_absent(&ticket) { return Ok(None); }
        if !inspection_is_current(&ticket)
            || current_action_publication(app_id).is_some_and(|current|
                 display_publication_matches(&current, &choice, steam_root, owner, login, app_id, install_dir, revision))
        { return Err("controller display publication changed".into()); }
        Ok(Some(display))
    }

    fn selected_document_inner(choice: &BindingChoice, steam_root: &Path, account: u32, scope: Option<(u64,u64)>,
        app_id: AppId, install_dir: &Path) -> Option<LayoutDocument> {
        if account == 0 || app_id == 0 || app_binding(app_id) != *choice { return None; }
        let revision = selection(app_id).0;
        let preferences = crate::preferences_revision();
        if let Some((owner,login)) = scope
            && let Some(current) = current_action_publication(app_id)
            && current.launch.key.owner == owner && current.launch.key.login_epoch == login
            && current.proof.account == account && current.proof.choice == *choice && current.proof.revision == revision
            && current.proof.steam_root == steam_root && current.proof.install_dir == install_dir
            && current.proof.digest == layout_sha256(&current.proof.document)
            && current_action_publication(app_id).is_some_and(|next| same_publication(&current,&next))
        { return Some(current.proof.document.clone()); }
        if let Some(doc) = binding_document(choice, steam_root, account, app_id) {
            return (selection(app_id) == (revision, choice.clone())).then_some(doc);
        }
        if let Some((owner,login)) = scope {
            let guard = inspection_book().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(doc) = guard.read(choice,steam_root,owner,login,app_id,install_dir,revision,preferences)
                && selection(app_id) == (revision, choice.clone()) && crate::preferences_revision() == preferences
            { return Some(doc); }
        }
        if steam_root.as_os_str().is_empty() { return None; }
        if *choice != BindingChoice::Auto { return None; }
        // A discovered user-local file wins before any remote Workshop. Only
        // use a game file when no higher-priority user Workshop could win.
        // Cold reads do not inherit the launch resolver's permissive search.
        // A capped, corrupt or unreadable source is not authoritative absence.
        let candidate = cold_auto_document(
            cold_mapping(&player_config_dir(steam_root, account, app_id), 1),
            || cold_workshop(steam_root, account, app_id),
            || if install_dir.as_os_str().is_empty() { ColdRead::Absent }
               else { cold_mapping(install_dir, 3) },
        ).ok().flatten();
        (selection(app_id) == (revision, choice.clone())).then_some(candidate).flatten()
    }


    /// Exact on-disk readback, not a notification that native or legacy
    /// bindings were applied. The consumer must provide the independently
    /// established account/device/layout identity.
    pub fn runtime_selection_readback(path: &Path, app_id: AppId, identity: &serde_json::Value, index: usize) -> bool {
        if app_id == 0 || identity.get("game").and_then(serde_json::Value::as_u64) != Some(app_id as u64)
            || identity.get("device").is_none() || identity.get("index").and_then(serde_json::Value::as_u64) != Some(index as u64) {
            return false;
        }
        let Ok(raw) = read_runtime_config_bytes(path) else { return false; };
        let Some((document, store)) = parse_runtime_config(&raw) else { return false; };
        let key = app_id.to_string();
        let Some(entry) = document.get("games").and_then(|games| games.get(key.as_str())) else { return false; };
        entry.get("action_set_scope") == Some(identity)
            && store.games.get(&app_id).is_some_and(|config| config.active_action_set == index)
    }

    pub fn runtime_selection_confirmed(app_id: AppId, identity: &serde_json::Value, index: usize) -> bool {
        Self::runtime_selection_readback(&game_controller_config_path(), app_id, identity, index)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingOption {
    pub choice: BindingChoice,
    pub origin: BindingOrigin,
    pub controller_type: String,
    pub label: String,
    pub path: Option<PathBuf>,
    pub workshop_id: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct InputConfigReport {
    pub app_id: AppId,
    pub active_choice: BindingChoice,
    pub active_source: String,
    pub active_path: Option<PathBuf>,
    pub active_workshop_id: Option<u64>,
    pub active_controller_type: String,
    pub action_sets: Vec<ActionSetSummary>,
    pub available: Vec<BindingOption>,
    pub config_dir: Option<PathBuf>,
    pub document: Option<LayoutDocument>,
}

#[derive(Default)]
struct Selections {
    choices: BTreeMap<AppId, BindingChoice>,
    revisions: HashMap<AppId, u64>,
}

static APP_BINDINGS: OnceLock<Mutex<Selections>> = OnceLock::new();

fn bindings_lock() -> &'static Mutex<Selections> {
    APP_BINDINGS.get_or_init(|| Mutex::new(Selections::default()))
}

pub fn app_bindings() -> BTreeMap<AppId, BindingChoice> {
    bindings_lock().lock().unwrap_or_else(|e| e.into_inner()).choices.clone()
}

pub fn set_app_bindings(map: BTreeMap<AppId, BindingChoice>) {
    let mut selections = bindings_lock().lock().unwrap_or_else(|e| e.into_inner());
    let changed: std::collections::HashSet<_> = selections.choices.keys().chain(map.keys()).copied().collect();
    for app_id in changed {
        *selections.revisions.entry(app_id).or_default() += 1;
    }
    selections.choices = map
        .into_iter()
        .filter(|(_, c)| !matches!(c, BindingChoice::Auto))
        .collect();
    drop(selections);
    crate::preferences_changed();
}

pub fn set_app_binding(app_id: AppId, choice: BindingChoice) {
    let mut guard = bindings_lock().lock().unwrap_or_else(|e| e.into_inner());
    update_selection(&mut guard, app_id, choice);
    drop(guard);
    crate::preferences_changed();
}

fn update_selection(guard: &mut Selections, app_id: AppId, choice: BindingChoice) {
    if matches!(choice, BindingChoice::Auto) {
        guard.choices.remove(&app_id);
    } else {
        guard.choices.insert(app_id, choice);
    }
    *guard.revisions.entry(app_id).or_default() += 1;
}

pub fn app_binding(app_id: AppId) -> BindingChoice {
    selection(app_id).1
}

pub(crate) fn selection(app_id: AppId) -> (u64, BindingChoice) {
    let selected = bindings_lock().lock().unwrap_or_else(|e| e.into_inner());
    (selected.revisions.get(&app_id).copied().unwrap_or(0), selected.choices.get(&app_id).cloned().unwrap_or_default())
}

#[derive(Default)]
pub(crate) struct LaunchLayout {
    pub current: Option<(u64, ResolvedLayout)>,
    pub acknowledged: Option<u64>,
    action_launch:Option<Arc<StagedActionLaunch>>,
}

impl LaunchLayout {
    fn candidate(&self)->Option<&Arc<ActionProof>>{
        let (revision,layout)=self.current.as_ref()?;
        let proof=layout._action_proof.as_ref()?;
        if proof.revision!=*revision || selection(proof.app)!=(proof.revision,proof.choice.clone()){return None;}
        Some(proof)
    }

    pub(crate) fn action_document_stamp(&self)->Option<(u64,String)>{
        let proof=self.candidate()?;
        Some((proof.revision,proof.digest.clone()))
    }

    pub(crate) fn action_observation_context(&self, owner: u64, login_epoch: u64,
        app: AppId, token: &str, instance: u64, revision: u64) -> Option<(u64, String)> {
        let key = ActionLaunchKey::new(owner, login_epoch, app, token, instance)?;
        let launch = self.action_launch.as_ref()?;
        let proof = self.candidate()?;
        if launch.key != key || !launch.proof.ptr_eq(&Arc::downgrade(proof))
            || proof.revision != revision || !launch.layout_ack.load(Acquire) { return None; }
        let runtime = action_runtime().lock().unwrap_or_else(|e| e.into_inner());
        latest_launch(&runtime, launch).then(|| (instance, proof.digest.clone()))
    }

    /// The session supplies the authenticated actor, not a PID claimed by the
    /// wire message. Never infer a legacy or virtual output from a native call.
    pub(crate) fn record_action_observation(&self, owner: u64, login_epoch: u64,
        app: AppId, token: &str, instance: u64, pid: u32,
        observation: &crate::ipc::protocol::InputActionObservation) -> bool {
        use crate::ipc::protocol::InputActionApi;
        let current_route = match observation.api {
            InputActionApi::Native => crate::pads::action_input_device_is_current(observation.device),
            InputActionApi::Legacy { slot, connection } =>
                crate::pads::action_input_legacy_route_is_current(observation.device, slot, connection),
        };
        if pid == 0 || !current_route || !observation.well_formed()
            || instance != observation.instance
            || self.action_observation_context(owner, login_epoch, app, token, instance, observation.revision)
                .is_none_or(|(_, digest)| digest != observation.layout_sha256) { return false; }
        let Some(launch) = self.action_launch.as_ref() else { return false; };
        let Some(proof) = self.candidate() else { return false; };
        let unique = |name: &str, layer| proof.sets.iter().filter(|item|
            item.is_layer == layer && item.name.eq_ignore_ascii_case(name)).count() == 1;
        if observation.set.as_deref().is_some_and(|name| !unique(name, false))
            || (observation.set.is_none() && !observation.layers.is_empty())
            || observation.layers.iter().any(|name| !unique(name, true)) { return false; }
        let config_generation = GAME_CONTROLLER_CONFIG_CACHE.get().and_then(|cache| cache.try_lock().ok())
            .map(|cache| cache.readback_generation);
        let mut runtime = action_runtime().lock().unwrap_or_else(|e| e.into_inner());
        if !latest_launch(&runtime, launch) || selection(app) != (proof.revision, proof.choice.clone()) { return false; }
        let weak = Arc::downgrade(launch);
        let focus = runtime.foreground.as_ref().filter(|fg| fg.launch.ptr_eq(&weak)
            && fresh(fg.observed_at, Instant::now(), FOREGROUND_MAX_AGE))
            .map(|fg| Arc::downgrade(&fg.focus)).unwrap_or_default();
        let receipts = match observation.api {
            InputActionApi::Native => &mut runtime.native,
            InputActionApi::Legacy { .. } => &mut runtime.legacy,
        };
        if receipts.get(&observation.device).is_some_and(|old|
            old.launch.ptr_eq(&weak) && (old.pid != pid || old.observation.sequence >= observation.sequence)) {
            return false;
        }
        receipts.retain(|_, old| old.launch.upgrade().is_some_and(|old| old.live.load(Acquire)));
        if receipts.len() >= 16 && !receipts.contains_key(&observation.device) { return false; }
        let now = Instant::now();
        let layer_epoch = RuntimeActionReceipt::next_layer_epoch(receipts.get(&observation.device),
            &weak, &focus, config_generation, observation, now);
        receipts.insert(observation.device, RuntimeActionReceipt {
            layer_epoch, focus, config_generation, launch: weak, active_epoch: ACTIVE_ACTIVATION.load(Acquire), at: Instant::now(),
            pid, observation: observation.clone(),
        });
        true
    }

    /// Called only by the authenticated session after resolving the cache and
    /// rechecking its current full owner, login generation, launch token and
    /// independently identified instance. Staging alone grants no activity.
    pub(crate) fn bind_action_launch(&mut self,owner:u64,login_epoch:u64,app:AppId,token:&str,instance:u64)->bool{
        let Some(key)=ActionLaunchKey::new(owner,login_epoch,app,token,instance) else{
            self.retire_action_foreground();return false;
        };
        let Some(proof)=self.candidate().cloned().filter(|p|p.app==app && p.account==model::account_id(owner)) else{
            self.retire_action_foreground();return false;
        };
        if self.action_launch.as_ref().is_some_and(|old|old.key==key && old.live.load(Acquire)
            && old.proof.ptr_eq(&Arc::downgrade(&proof))){
            let runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
            return latest_launch(&runtime,self.action_launch.as_ref().unwrap());
        }
        self.retire_action_foreground();
        let launch=Arc::new(StagedActionLaunch{key,proof:Arc::downgrade(&proof),
            live:AtomicBool::new(true),layout_ack:AtomicBool::new(false),observation_floor:Mutex::new(Instant::now())});
        let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        runtime.latest.retain(|_,weak|weak.upgrade().is_some_and(|x|x.live.load(Acquire)));
        if let Some(old)=runtime.latest.insert(app,Arc::downgrade(&launch)).and_then(|old|old.upgrade()){
            old.live.store(false,Release);
        }
        if runtime.foreground.as_ref().is_some_and(|fg|fg.launch.upgrade().is_none_or(|old|old.key.app==app)){
            runtime.foreground=None;
        }
        self.action_launch=Some(launch);
        true
    }

    /// 01 must supply the actual compositor observation timestamp (not this
    /// call's time), after matching the same live instance/current login and
    /// launch token. Repeated stale observations cannot renew the 500ms lease.
    /// A false result retires this publication; no playing-AppId fallback.
    pub(crate) fn confirm_action_foreground(&self,owner:u64,login_epoch:u64,app:AppId,token:&str,
        instance:u64,revision:u64,digest:&str,observed_at:Instant)->bool{
        let now=Instant::now();
        let epoch=ACTIVE_ACTIVATION.load(Acquire);
        let valid=(||{
            let key=ActionLaunchKey::new(owner,login_epoch,app,token,instance)?;
            let launch=self.action_launch.as_ref()?;
            let proof=self.candidate()?;
            let (_,layout)=self.current.as_ref()?;
            if launch.key!=key || !launch.proof.ptr_eq(&Arc::downgrade(proof)) || proof.revision!=revision
                || proof.digest!=digest || !fresh(observed_at,now,FOREGROUND_MAX_AGE)
                || active_game_app_id()!=app || !layout.document_digest_matches(digest){return None;}
            Some((launch.clone(),proof.clone(),epoch))
        })();
        let Some((launch,proof,epoch))=valid else{self.clear_foreground_only();return false;};
        let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        let now=Instant::now();
        let mut floor=launch.observation_floor.lock().unwrap_or_else(|e|e.into_inner());
        if !latest_launch(&runtime,&launch) || active_game_app_id()!=app || ACTIVE_ACTIVATION.load(Acquire)!=epoch
            || selection(app)!=(revision,proof.choice.clone()) || !fresh(observed_at,now,FOREGROUND_MAX_AGE)
            || observed_at < *floor {
            drop(floor);drop(runtime);self.clear_foreground_only();return false;
        }
        *floor=observed_at;
        drop(floor);
        let (focus, inherited)=runtime.foreground.take().and_then(|prior|{
            (prior.launch.ptr_eq(&Arc::downgrade(&launch)) && prior.active_epoch==epoch
                && observed_at>=prior.observed_at && fresh(prior.observed_at,now,FOREGROUND_MAX_AGE))
                .then_some((prior.focus, prior.sdl_ready))
        }).unwrap_or_default();
        runtime.foreground=Some(ForegroundPublication{focus,launch:Arc::downgrade(&launch),active_epoch:epoch,
            observed_at,sdl_ready:inherited});
        true
    }

    /// Cover/focus loss may later reacquire the *same* current launch. The
    /// staged document can remain, but its foreground authority is cleared.
    pub(crate) fn clear_foreground_only(&self){
        let Some(launch)=&self.action_launch else{return;};
        let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        // A late/replayed observation from before cover cannot reacquire.
        *launch.observation_floor.lock().unwrap_or_else(|e|e.into_inner())=Instant::now();
        if runtime.foreground.as_ref().is_some_and(|fg|fg.launch.ptr_eq(&Arc::downgrade(launch))){
            runtime.foreground=None;
        }
    }

    /// Exit, logout, same-app restart, or replacement retires this exact
    /// launch irrevocably. A stale cache cannot clear a successor's proof.
    pub(crate) fn retire_action_foreground(&self){
        let Some(launch)=&self.action_launch else{return;};
        launch.live.store(false,Release);
        let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        let weak=Arc::downgrade(launch);
        if runtime.latest.get(&launch.key.app).is_some_and(|old|old.ptr_eq(&weak)){
            runtime.latest.remove(&launch.key.app);
        }
        runtime.native.retain(|_, entry| !entry.launch.ptr_eq(&weak));
        runtime.legacy.retain(|_, entry| !entry.launch.ptr_eq(&weak));
        if runtime.foreground.as_ref().is_some_and(|fg|fg.launch.ptr_eq(&weak)){runtime.foreground=None;}
    }

    pub(crate) fn acknowledge_action_layout(&self,revision:u64)->bool{
        let Some(launch)=&self.action_launch else{return false;};
        let Some(proof)=self.candidate() else{return false;};
        let runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        if !latest_launch(&runtime,launch) || !launch.proof.ptr_eq(&Arc::downgrade(proof))
            || revision!=proof.revision {return false;}
        launch.layout_ack.store(true,Release);true
    }
}
impl Drop for LaunchLayout {
    fn drop(&mut self){self.retire_action_foreground();}
}

fn is_mappings(text: &str) -> bool {
    LayoutDocument::parse(text).is_ok()
}

pub fn read_layout(path: &Path) -> Result<LayoutDocument, String> {
    let text = storage::read_file(path).map_err(|error| error.to_string())?;
    LayoutDocument::parse(&text).map_err(|error| error.to_string())
}

pub fn save_custom_layout(account: u32, app_id: AppId, doc: &LayoutDocument) -> Result<BindingChoice, String> {
    if account == 0 || app_id == 0 { return Err("invalid layout owner or game".into()); }
    let id = LayoutId(crate::ipc::os_random_hex(16));
    let file = format!("{}.vdf", id.0);
    store_layout(account, app_id, "custom", &file, doc)?;
    let text = managed(account, app_id, "custom", false).and_then(|dir| dir.read(&file)).map_err(|err| err.to_string())?;
    if LayoutDocument::parse(&text).ok().as_ref() != Some(doc) { return Err("saved layout readback differs".into()); }
    Ok(BindingChoice::Custom(id))
}

/// Deposit only a previously written, exactly reparsed private Custom VDF
/// into the current selection. This does not acknowledge live device apply
/// or the later app preference persistence callback.
pub fn select_saved_custom_checked(account:u32,app_id:AppId,expected_revision:u64,
    expected_choice:&BindingChoice,choice:&BindingChoice,steam_root:&Path,doc:&LayoutDocument)->bool {
    if account==0 || app_id==0 || !matches!(choice,BindingChoice::Custom(_)){return false;}
    let mut guard=bindings_lock().lock().unwrap_or_else(|e|e.into_inner());
    let revision=guard.revisions.get(&app_id).copied().unwrap_or(0);
    let current=guard.choices.get(&app_id).cloned().unwrap_or_default();
    if revision!=expected_revision || &current!=expected_choice || revision==u64::MAX
        || binding_document(choice,steam_root,account,app_id).as_ref()!=Some(doc){return false;}
    guard.choices.insert(app_id,choice.clone());
    guard.revisions.insert(app_id,revision+1);
    drop(guard);crate::preferences_changed();true
}

pub fn managed_bindings_dir(account: u32, app_id: AppId) -> PathBuf {
    crate::store::config_dir()
        .join("controller-bindings")
        .join(account.to_string())
        .join(app_id.to_string())
}

fn managed(account: u32, app_id: AppId, kind: &str, create: bool) -> std::io::Result<storage::Directory> {
    storage::Directory::open(&crate::store::config_dir(),
        &["controller-bindings", &account.to_string(), &app_id.to_string(), kind], create)
}

fn store_layout(account: u32, app_id: AppId, kind: &str, file: &str, doc: &LayoutDocument) -> Result<(), String> {
    let text = doc.write();
    let checked = LayoutDocument::parse(&text).map_err(|err| err.to_string())?;
    let _compiled = checked.legacy_map();
    managed(account, app_id, kind, true).and_then(|dir| dir.commit_new(file, text.as_bytes())).map_err(|err| err.to_string())
}

// Same selected game and immutable cache version captured before the network
// wait. This is a local publication guard, not permission to apply a device.
struct CommunityCacheVersion {
    root: PathBuf,
    account: u32,
    app: AppId,
    id: u64,
    selected: (u64, BindingChoice),
    preferences: u64,
    previous: Option<String>,
}

impl CommunityCacheVersion {
    fn capture(key: LayoutRequest, id: u64) -> Result<Self, String> {
        Self::capture_in(&crate::store::config_dir_for_read(), bindings_lock(), key, id,
            crate::preferences_revision())
    }

    fn capture_in(root: &Path, selections: &Mutex<Selections>, key: LayoutRequest, id: u64,
        preferences: u64) -> Result<Self, String> {
        if key.account == 0 || key.app_id == 0 || key.request_id == 0 || id == 0 {
            return Err("invalid community layout target".into());
        }
        let selected = {
            let state = selections.lock().unwrap_or_else(|e| e.into_inner());
            (state.revisions.get(&key.app_id).copied().unwrap_or(0),
                state.choices.get(&key.app_id).cloned().unwrap_or_default())
        };
        let account = key.account.to_string();
        let app = key.app_id.to_string();
        let file = format!("{id}.vdf");
        let read = storage::Directory::open(root, &["controller-bindings", &account, &app, "community"], false)
            .and_then(|dir| dir.read(&file));
        let previous = match read {
            Ok(text) => Some(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.to_string()),
        };
        Ok(Self { root: root.to_owned(), account: key.account, app: key.app_id,
            id, selected, preferences, previous })
    }

    fn publish(self, doc: &LayoutDocument) -> Result<BindingChoice, String> {
        if self.root != crate::store::config_dir_for_read() {
            return Err("community layout storage scope changed".into());
        }
        self.publish_in(bindings_lock(), crate::preferences_revision, doc)
    }

    fn publish_in(self, selections: &Mutex<Selections>, preferences: impl FnOnce()->u64,
        doc: &LayoutDocument) -> Result<BindingChoice, String> {
        let text = doc.write();
        let checked = LayoutDocument::parse(&text).map_err(|err| err.to_string())?;
        if &checked != doc { return Err("community layout readback differs".into()); }
        let _compiled = checked.legacy_map();
        let guard = selections.lock().unwrap_or_else(|e| e.into_inner());
        let current = (guard.revisions.get(&self.app).copied().unwrap_or(0),
            guard.choices.get(&self.app).cloned().unwrap_or_default());
        if current != self.selected || preferences() != self.preferences {
            return Err("community layout selection changed; reopen and retry".into());
        }
        let choice = BindingChoice::Community(self.id);
        if current.1 == choice && self.previous.as_ref().is_some_and(|old| old != &text) {
            // Never silently replace the source of the already-selected
            // layout. Switching away and explicitly downloading is supported.
            return Err("selected community layout changed; select another layout before downloading this version".into());
        }
        let dir = storage::Directory::open(&self.root,
            &["controller-bindings", &self.account.to_string(), &self.app.to_string(), "community"], true)
            .map_err(|err| err.to_string())?;
        let name = format!("{}.vdf", self.id);
        match &self.previous {
            Some(original) if original == &text => {
                if dir.read(&name).map_err(|err| err.to_string())? != *original {
                    return Err("community layout changed during download".into());
                }
            }
            Some(original) => dir.replace_checked(&name, original, text.as_bytes())
                .map_err(|err| err.to_string())?,
            None => dir.commit_new(&name, text.as_bytes()).map_err(|err| err.to_string())?,
        }
        drop(guard);
        Ok(choice)
    }
}

fn templates(root: &Path) -> std::io::Result<storage::Directory> {
    if root.as_os_str().is_empty() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    storage::Directory::open(root, &["controller_base", "templates"], false)
}

fn files(dir: &storage::Directory) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(&dir.path).into_iter().flatten().take(256).flatten()
        .filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    names
}

fn rank(text: &str) -> usize {
    TYPES.iter().position(|t| text.contains(&format!("\"{t}\""))).unwrap_or(TYPES.len())
}

fn controller_type_in(text: &str) -> String {
    vdf::parse(text)
        .ok()
        .and_then(|d| d.obj("controller_mappings")?.str("controller_type").map(str::to_string))
        .unwrap_or_default()
}

/// The player's Steam Controller Configs directory for one game.
pub fn player_config_dir(steam_root: &Path, account: u32, app_id: AppId) -> PathBuf {
    steam_root
        .join("steamapps")
        .join("common")
        .join("Steam Controller Configs")
        .join(account.to_string())
        .join("config")
        .join(app_id.to_string())
}

/// All Xbox-style / controller_mappings `.vdf` files under `dir`, best rank first.
fn all_in(dir: &Path, depth: u32) -> Vec<(usize, String, PathBuf)> {
    let mut found: Vec<(usize, String, PathBuf)> = Vec::new();
    fn walk(dir: &Path, depth: u32, budget: &mut usize, found: &mut Vec<(usize, String, PathBuf)>) {
        if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !storage::is_link(&meta)) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let p = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            if storage::is_link(&meta) {
                continue;
            }
            if meta.is_dir() && depth > 0 {
                walk(&p, depth - 1, budget, found);
            } else if meta.is_file()
                && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("vdf"))
                && let Ok(t) = storage::read_file(&p)
                && is_mappings(&t)
            {
                found.push((rank(&t), t, p));
            }
        }
    }
    walk(dir, depth, &mut 256, &mut found);
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    found
}

/// Complete bounded cold-source observation, never a lossy empty vector.
#[derive(Debug, PartialEq, Eq)]
enum ColdRead<T> { Present(T), Absent, Incomplete }
const COLD_SOURCE_LIMIT: usize = 256;

fn cold_auto_document(
    local: ColdRead<LayoutDocument>,
    workshop: impl FnOnce() -> ColdRead<Vec<u64>>,
    game: impl FnOnce() -> ColdRead<LayoutDocument>,
) -> Result<Option<LayoutDocument>, &'static str> {
    match local {
        ColdRead::Present(document) => return Ok(Some(document)),
        ColdRead::Incomplete => return Err("user controller layout could not be read completely"),
        ColdRead::Absent => {}
    }
    match workshop() {
        ColdRead::Present(_) => return Err("user Workshop layout has no current scoped readback"),
        ColdRead::Incomplete => return Err("user Workshop selection could not be read completely"),
        ColdRead::Absent => {}
    }
    match game() {
        ColdRead::Present(document) => Ok(Some(document)),
        ColdRead::Absent => Ok(None),
        ColdRead::Incomplete => Err("game controller layout could not be read completely"),
    }
}

fn cold_directory(dir: &Path) -> Result<Option<std::fs::ReadDir>, ()> {
    // A link or inaccessible ancestor is not evidence of a missing source.
    for ancestor in dir.ancestors().skip(1).filter(|p|!p.as_os_str().is_empty()) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if !meta.is_dir() || storage::is_link(&meta) => return Err(()),
            Ok(_) => {},
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err(()),
        }
    }
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    if !meta.is_dir() || storage::is_link(&meta) { return Err(()); }
    std::fs::read_dir(dir).map(Some).map_err(|_| ())
}

fn cold_mapping(dir: &Path, depth: u32) -> ColdRead<LayoutDocument> {
    fn walk(dir: &Path, depth: u32, left: &mut usize,
        found: &mut Vec<(usize, PathBuf, LayoutDocument)>) -> Result<(), ()>
    {
        let Some(entries) = cold_directory(dir)? else { return Ok(()); };
        for entry in entries {
            let e = entry.map_err(|_| ())?;
            if *left == 0 { return Err(()); }
            *left -= 1;
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path).map_err(|_| ())?;
            if storage::is_link(&meta) { return Err(()); }
            if meta.is_dir() && depth > 0 {
                walk(&path, depth - 1, left, found)?;
            } else if meta.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("vdf")) {
                let text = storage::read_file(&path).map_err(|_| ())?;
                let value = vdf::parse(&text).map_err(|_| ())?;
                if value.obj("controller_mappings").is_some() {
                    let doc = LayoutDocument::parse(&text).map_err(|_| ())?;
                    found.push((rank(&text), path, doc));
                } else if value.iter().any(|(key, _)| key == "controller_mappings") {
                    return Err(());
                }
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    let mut left = COLD_SOURCE_LIMIT;
    if walk(dir, depth, &mut left, &mut found).is_err() { return ColdRead::Incomplete; }
    found.sort_by(|a,b| a.0.cmp(&b.0).then_with(||a.1.cmp(&b.1)));
    found.into_iter().next().map_or(ColdRead::Absent, |(_,_,doc)| ColdRead::Present(doc))
}

fn cold_workshop(steam_root: &Path, account: u32, app_id: AppId) -> ColdRead<Vec<u64>> {
    cold_workshop_scoped(steam_root, account, app_id, false)
}
fn cold_workshop_scoped(steam_root: &Path, account: u32, app_id: AppId, all_devices: bool) -> ColdRead<Vec<u64>> {
    let Some(dir) = player_config_dir(steam_root, account, app_id).parent().map(Path::to_path_buf) else {
        return ColdRead::Incomplete;
    };
    let entries = match cold_directory(&dir) {
        Ok(Some(entries)) => entries,
        Ok(None) => return ColdRead::Absent,
        Err(()) => return ColdRead::Incomplete,
    };
    let mut found = Vec::new();
    let key = app_id.to_string();
    for (index, entry) in entries.enumerate() {
        if index >= COLD_SOURCE_LIMIT { return ColdRead::Incomplete; }
        let Ok(entry) = entry else { return ColdRead::Incomplete; };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n|n.to_str()).map(str::to_ascii_lowercase) else {
            return ColdRead::Incomplete;
        };
        if !name.starts_with("configset_") || !name.ends_with(".vdf") { continue; }
        let relevant = name.starts_with("configset_45e-")
            || name.starts_with("configset_controller_generic") || name.starts_with("configset_controller_xbox");
        if !all_devices && !relevant { continue; }
        let Ok(raw) = storage::read_file(&path) else { return ColdRead::Incomplete; };
        let Ok(root) = vdf::parse(&raw) else { return ColdRead::Incomplete; };
        let Some(config) = root.obj("controller_config") else { return ColdRead::Incomplete; };
        if let Some(app) = config.obj(&key) {
            if let Some(id) = app.u64("workshop").filter(|id| *id != 0) { found.push(id); }
            else if app.iter().any(|(k,_)| k == "workshop") { return ColdRead::Incomplete; }
        } else if config.iter().any(|(k,_)| k == key.as_str()) { return ColdRead::Incomplete; }
    }
    if found.is_empty() { ColdRead::Absent } else { ColdRead::Present(found) }
}

/// The best Xbox-style mappings file under `dir`.
fn best_in(dir: &Path, depth: u32) -> Option<(String, PathBuf)> {
    all_in(dir, depth).into_iter().next().map(|(_, t, p)| (t, p))
}

/// The player's configurations: `<Steam>/steamapps/common/Steam Controller Configs/<account>/config/<app>/`.
fn player_config(steam_root: &Path, account: u32, app_id: AppId) -> Option<(String, PathBuf)> {
    let dir = player_config_dir(steam_root, account, app_id);
    best_in(&dir, 1)
}

/// Workshop configurations the player picked per controller type
/// (`config/configset_<vid>-<pid>-….vdf`: "controller_config" { "<app>" { "workshop" "<id>" } }),
/// Xbox pads (Microsoft, 045e) first.
fn player_workshop_choices(steam_root: &Path, account: u32, app_id: AppId, xbox_only: bool) -> Vec<(u64, String)> {
    let dir = steam_root
        .join("steamapps")
        .join("common")
        .join("Steam Controller Configs")
        .join(account.to_string())
        .join("config");
    if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir() && !storage::is_link(&meta)) {
        return Vec::new();
    }
    let mut sets: Vec<(u8, String, PathBuf)> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.take(256).flatten()
                .map(|e| e.path())
                .filter_map(|p| {
                    let n = p.file_name()?.to_str()?.to_ascii_lowercase();
                    if !n.starts_with("configset_") || !n.ends_with(".vdf") {
                        return None;
                    }
                    let order = if n.starts_with("configset_45e-") {
                        0
                    } else if n.starts_with("configset_controller_generic") || n.starts_with("configset_controller_xbox") {
                        1
                    } else if xbox_only {
                        return None;
                    } else {
                        2
                    };
                    Some((order, n, p))
                })
                .collect()
        })
        .unwrap_or_default();
    sets.sort();
    sets.into_iter()
        .filter_map(|(_, n, p)| {
            let id = vdf::parse(&storage::read_file(&p).ok()?)
                .ok()?
                .obj("controller_config")?
                .obj(&app_id.to_string())?
                .u64("workshop")?;
            Some((id, n))
        })
        .collect()
}

/// A configuration from the Workshop (they belong to Steam's controller
/// configs app, 241100, not to the game).
async fn workshop_file(conn: &Connection, _app_id: AppId, id: u64) -> Option<String> {
    community::download_text(conn, id, None).await.ok()
}

/// Official configurations from the app info:
/// `config/steamcontrollerconfigdetails/<file id>/controller_type`.
async fn official_list(conn: &Connection, app_id: AppId) -> Vec<(usize, u64, String)> {
    official_list_result(conn, app_id).await.unwrap_or_default()
}
async fn official_list_result(conn: &Connection, app_id: AppId) -> Result<Vec<(usize, u64, String)>, String> {
    let info = crate::pics::raw_app_info(conn, app_id).await.ok_or("Official source report unavailable")?;
    let Some(details) = info.path(&["config", "steamcontrollerconfigdetails"]) else { return Ok(Vec::new()) };
    let mut files: Vec<(usize, u64, String)> = details
        .iter()
        .filter_map(|(id, v)| {
            let kind = v.as_obj()?.str("controller_type").unwrap_or_default();
            let branches = v.as_obj()?.str("enabled_branches").unwrap_or("public");
            (branches.is_empty() || branches.split(',').any(|b| b.trim() == "public")).then_some(())?;
            let order = TYPES.iter().position(|t| *t == kind).unwrap_or(TYPES.len());
            Some((order, id.parse().ok()?, kind.to_string()))
        })
        .collect();
    files.sort_by_key(|f| f.0);
    Ok(files)
}

fn official_option(id: u64, kind: &str) -> BindingOption {
    BindingOption { choice: BindingChoice::Workshop(id), origin: BindingOrigin::Official(id),
        controller_type: kind.to_owned(), label: if kind.is_empty() { format!("Official Workshop #{id}") }
            else { format!("Official ({kind}) #{id}") }, path: None, workshop_id: Some(id) }
}

// An authoritative same-game PICS-only projection. Do not resolve an active
// layout, touch a local path, cache a result or infer current effectiveness.
pub(crate) async fn official_source_report(conn: &Connection, app_id: AppId) -> Result<InputConfigReport, String> {
    let source = official_list_result(conn, app_id).await?;
    let available = source.iter().filter(|(_, id, _)| *id != 0
        && source.iter().filter(|(_, other, _)| other == id).count() == 1)
        .map(|(_, id, kind)| official_option(*id, kind)).collect();
    Ok(InputConfigReport { app_id, available, ..Default::default() })
}

#[derive(Default)]
pub(crate) struct ResolvedLayout {
    pub text: String,
    pub source: String,
    path: Option<PathBuf>,
    workshop_id: Option<u64>,
    _action_proof: Option<std::sync::Arc<ActionProof>>,
}

impl ResolvedLayout {
    fn file(text: String, path: PathBuf, label: &str) -> Self {
        let source = format!("{label} ({})", path.display());
        Self { text, source, path: Some(path), workshop_id: None, _action_proof: None }
    }
    fn document_digest_matches(&self,expected:&str)->bool{
        let matches=|text:&str|LayoutDocument::parse(text).ok().is_some_and(|doc|layout_sha256(&doc)==expected);
        matches(&self.text) && self.path.as_ref().is_none_or(|path|
            storage::read_file(path).ok().is_some_and(|current|matches(&current)))
    }
}

struct ExplicitLayoutSource {
    text: String,
    path: Option<PathBuf>,
    workshop_id: Option<u64>,
}

fn read_explicit_layout(choice: &BindingChoice, steam_root: &Path, account: u32, app_id: AppId)
    -> std::io::Result<Option<ExplicitLayoutSource>> {
    let (text, path, workshop_id) = match choice {
        BindingChoice::LocalFile(path) => (storage::read_file(path)?, Some(path.clone()), None),
        BindingChoice::Template(TemplateChoice::BuiltIn(template)) => (template.text().into(), None, None),
        BindingChoice::Template(TemplateChoice::Installed(name)) => {
            let dir = templates(steam_root)?;
            (dir.read(&name.0)?, Some(dir.path.join(&name.0)), None)
        }
        BindingChoice::Community(id) => {
            let dir = managed(account, app_id, "community", false)?;
            let name = format!("{id}.vdf");
            (dir.read(&name)?, Some(dir.path.join(name)), Some(*id))
        }
        BindingChoice::Custom(id) => {
            let dir = managed(account, app_id, "custom", false)?;
            let name = format!("{}.vdf", id.0);
            (dir.read(&name)?, Some(dir.path.join(name)), None)
        }
        BindingChoice::Auto | BindingChoice::Workshop(_) => return Ok(None),
    };
    Ok(Some(ExplicitLayoutSource { text, path, workshop_id }))
}

fn display_explicit_read(source: std::io::Result<Option<ExplicitLayoutSource>>)
    -> Result<Option<ExplicitLayoutSource>, String> {
    match source {
        Ok(source) => Ok(source),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("selected controller layout is unreadable".into()),
    }
}

fn explicit_local(choice: &BindingChoice, steam_root: &Path, account: u32, app_id: AppId) -> Option<ResolvedLayout> {
    let ExplicitLayoutSource { text, path, workshop_id } =
        read_explicit_layout(choice, steam_root, account, app_id).ok()??;
    let doc = LayoutDocument::parse(&text).ok()?;
    let source = doc.title().map(str::to_owned).or_else(|| {
        path.as_ref()?.file_name()?.to_str().map(str::to_owned)
    }).unwrap_or_default();
    Some(ResolvedLayout { text, source, path, workshop_id, _action_proof: None })
}

/// The canonical precedence for Settings, launch-time IPC and live updates.
/// With no online connection, skip remote candidates and use the same local order.
async fn resolve_layout_inner(
    conn: Option<&Connection>, app_id: AppId, account: u32, steam_root: &Path, install_dir: &Path,
    choice: &BindingChoice, officials: Option<&[(usize, u64, String)]>,
) -> ResolvedLayout {
    if let Some(resolved) = explicit_local(choice, steam_root, account, app_id) {
        return resolved;
    }
    if let (BindingChoice::Workshop(id), Some(conn)) = (choice, conn)
        && let Some(text) = workshop_file(conn, app_id, *id).await
    {
        return ResolvedLayout { text, source: format!("Workshop #{id}"), workshop_id: Some(*id), path: None, _action_proof: None };
    }
    if !steam_root.as_os_str().is_empty() {
        if let Some((text, path)) = player_config(steam_root, account, app_id) {
            return ResolvedLayout::file(text, path, "User configuration");
        }
        if let Some(conn) = conn {
            for (id, _) in player_workshop_choices(steam_root, account, app_id, true).into_iter().take(8) {
                if let Some(text) = workshop_file(conn, app_id, id).await {
                    return ResolvedLayout { text, source: format!("User Workshop #{id}"), workshop_id: Some(id), path: None, _action_proof: None };
                }
            }
        }
    }
    if !install_dir.as_os_str().is_empty()
        && let Some((text, path)) = best_in(install_dir, 3)
    {
        return ResolvedLayout::file(text, path, "Game files");
    }
    if let Some(conn) = conn {
        let fetched;
        let list = match officials {
            Some(list) => list,
            None => {
                fetched = official_list(conn, app_id).await;
                &fetched
            }
        };
        for (_, id, _) in list.iter().take(8) {
            if let Some(text) = workshop_file(conn, app_id, *id).await {
                return ResolvedLayout { text, source: format!("Official Workshop #{id}"), workshop_id: Some(*id), path: None, _action_proof: None };
            }
        }
    }
    ResolvedLayout::default()
}

/// Only the authenticated game IPC dispatcher calls this wrapper. Resolve
/// and parse first, but never publish a runtime action proof here. The
/// launch cache must bind the current login/instance and confirm foreground.
/// Inspection/template/community previews use the inner resolver instead.
pub(crate) async fn resolve_layout(
    conn: Option<&Connection>, app_id: AppId, account: u32, steam_root: &Path, install_dir: &Path,
    choice: &BindingChoice, officials: Option<&[(usize, u64, String)]>,
) -> ResolvedLayout {
    let start = selection(app_id);
    let mut resolved = resolve_layout_inner(conn, app_id, account, steam_root, install_dir, choice, officials).await;
    // Never turn a fallback for an explicitly chosen but missing Workshop or
    // other layout into proof of that selected document.
    let exact = match choice {
        BindingChoice::Workshop(id) => resolved.workshop_id == Some(*id),
        BindingChoice::Auto => true,
        other => explicit_local(other, steam_root, account, app_id).is_some_and(|local| local.text == resolved.text),
    };
    if app_id != 0 && account != 0 && exact && start.1 == *choice
        && selection(app_id) == start
        && let Ok(document) = LayoutDocument::parse(&resolved.text)
    {
        let (_, sets) = parse_vdf_summary(&document.write());
        let proof = std::sync::Arc::new(ActionProof {
            gyro_layers: OnceLock::new(),
            app: app_id, account, revision: start.0, choice: choice.clone(),
            digest: layout_sha256(&document), document, sets,
            steam_root: steam_root.to_path_buf(), install_dir: install_dir.to_path_buf(),
        });
        resolved._action_proof = Some(proof);
    }
    resolved
}


pub fn binding_document(choice: &BindingChoice, steam_root: &Path, account: u32, app_id: AppId) -> Option<LayoutDocument> {
    LayoutDocument::parse(&explicit_local(choice, steam_root, account, app_id)?.text).ok()
}

const MAX_SUMMARY_SETS: usize = 64;
const MAX_SUMMARY_BINDINGS_PER_SET: usize = 256;
const MAX_SUMMARY_TOTAL_BINDINGS: usize = 2048;
const MAX_SUMMARY_TOTAL_ACTIONS: usize = 4096;
const MAX_ACTIONS_PER_INPUT: usize = 64;

fn game_actions_in(input: &vdf::Obj) -> Vec<String> {
    let mut out = Vec::new();
    for (_, act) in input.obj("activators").map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_default() {
        let Some(bindings) = act.as_obj().and_then(|a| a.obj("bindings")) else { continue };
        for (k, v) in bindings.iter() {
            if out.len() >= MAX_ACTIONS_PER_INPUT {
                return out;
            }
            let Some(b) = v.as_str().filter(|_| k == "binding") else { continue };
            let command = b.split(',').next().unwrap_or_default().trim();
            let mut words = command.split_whitespace();
            let name = match words.next() {
                Some("game_action") => {
                    let (Some(_set), Some(action)) = (words.next(), words.next()) else { continue };
                    action.to_owned()
                },
                Some("unassigned") if words.next().is_none() => "Unassigned".to_owned(),
                // Ordinary bindings share the same typed labels as the legacy
                // projection. Parsing a caption here never dispatches an input.
                Some(_) => match Output::parse(command) {
                    Some(output @ (Output::Key(_) | Output::MouseButton(_) | Output::Wheel(_)
                        | Output::MouseMove | Output::Pad(_))) => output.display_label(),
                    _ => format!("Unknown ({command})"),
                },
                None => continue,
            };
            if !out.contains(&name) { out.push(name); }
        }
    }
    out
}

/// Extract controller type and human-readable action sets / layers from a
/// `controller_mappings` VDF.
pub fn parse_vdf_summary(text: &str) -> (String, Vec<ActionSetSummary>) {
    let Ok(doc) = LayoutDocument::parse(text) else {
        return (String::new(), Vec::new());
    };
    summarize_layout_document(&doc)
}

fn selected_display_document(document: LayoutDocument) -> (LayoutDocument, Vec<ActionSetSummary>, String) {
    let (_, sets) = summarize_layout_document(&document);
    let digest = layout_sha256(&document);
    (document, sets, digest)
}

fn summarize_layout_document(doc: &LayoutDocument) -> (String, Vec<ActionSetSummary>) {
    let m = doc.mappings();
    let ctrl_type = m.str("controller_type").unwrap_or_default().to_string();

    let mut set_titles: HashMap<&str, Option<&str>> = HashMap::new();
    let mut layer_names: Vec<&str> = Vec::new();
    if let Some(actions) = m.obj("actions") {
        for (name, v) in actions.iter() {
            set_titles.insert(name, v.as_obj().and_then(|o| o.str("title")));
        }
    }
    if let Some(layers) = m.obj("action_layers") {
        for (name, v) in layers.iter() {
            set_titles.insert(name, v.as_obj().and_then(|o| o.str("title")));
            layer_names.push(name);
        }
    }

    struct GroupInfo {
        mode: String,
        output_joystick_right: bool,
        inputs: Vec<(String, Vec<String>)>,
        analog: Vec<String>,
    }
    let mut groups: HashMap<String, GroupInfo> = HashMap::new();
    let mut sets: Vec<ActionSetSummary> = Vec::new();
    let mut total_bindings = 0usize;
    let mut total_actions = 0usize;

    for (k, v) in m.iter() {
        let Some(o) = v.as_obj() else { continue };
        match k {
            "group" => {
                let id = o.str("id").unwrap_or_default().to_string();
                let mode = o.str("mode").unwrap_or_default().to_string();
                let output_joystick_right = o
                    .obj("settings")
                    .and_then(|s| s.str("output_joystick"))
                    == Some("1");
                let mut inputs = Vec::new();
                if let Some(inp) = o.obj("inputs") {
                    for (name, item) in inp.iter() {
                        if inputs.len() >= MAX_SUMMARY_BINDINGS_PER_SET {
                            break;
                        }
                        if let Some(item) = item.as_obj() {
                            let acts = game_actions_in(item);
                            if !acts.is_empty() {
                                inputs.push((name.to_string(), acts));
                            }
                        }
                    }
                }
                let analog = o
                    .obj("gameactions")
                    .map(|ga| ga.iter().filter_map(|(_, a)| a.as_str()).take(MAX_ACTIONS_PER_INPUT).map(str::to_string).collect())
                    .unwrap_or_default();
                groups.insert(id, GroupInfo { mode, output_joystick_right, inputs, analog });
            }
            "preset" => {
                if sets.len() >= MAX_SUMMARY_SETS {
                    break;
                }
                let name = o.str("name").unwrap_or_default().to_string();
                let is_layer = layer_names.contains(&name.as_str());
                // Resolve only displayed rows, and never treat the stable name
                // itself as a localization token.
                let title = set_titles.get(name.as_str()).copied().flatten()
                    .and_then(|raw| doc.resolve_display_title(raw))
                    .unwrap_or(name.as_str()).to_owned();
                let mut bindings = Vec::new();
                let mut seen_gids = std::collections::HashSet::new();
                if let Some(gsb) = o.obj("group_source_bindings") {
                    'gsb: for (gid, val) in gsb.iter() {
                        if !seen_gids.insert(gid) {
                            continue;
                        }
                        let Some(raw) = val.as_str() else { continue };
                        let mut w = raw.split_whitespace();
                        let Some(source) = w.next() else { continue };
                        if w.next() != Some("active") {
                            continue;
                        }
                        if let Some(g) = groups.get(gid) {
                            if !g.analog.is_empty() {
                                if bindings.len() >= MAX_SUMMARY_BINDINGS_PER_SET
                                    || total_bindings >= MAX_SUMMARY_TOTAL_BINDINGS
                                    || total_actions.saturating_add(g.analog.len()) > MAX_SUMMARY_TOTAL_ACTIONS
                                {
                                    break 'gsb;
                                }
                                total_bindings += 1;
                                total_actions += g.analog.len();
                                bindings.push((source.to_string(), g.mode.clone(), g.analog.clone()));
                            } else {
                                let legacy_mode = match g.mode.as_str() {
                                    "absolute_mouse" | "relative_mouse" | "mouse_joystick" => {
                                        Some(Output::MouseMove.display_label())
                                    }
                                    "joystick_move"
                                        if source.eq_ignore_ascii_case("left_joystick")
                                            || source.eq_ignore_ascii_case("right_joystick")
                                            || source.eq_ignore_ascii_case("left_trackpad")
                                            || source.eq_ignore_ascii_case("right_trackpad") =>
                                    {
                                        let stick = if g.output_joystick_right {
                                            Control::RightStick
                                        } else {
                                            Control::LeftStick
                                        };
                                        Some(Output::Pad(stick).display_label())
                                    }
                                    _ => None,
                                };
                                if let Some(label) = legacy_mode {
                                    if bindings.len() >= MAX_SUMMARY_BINDINGS_PER_SET
                                        || total_bindings >= MAX_SUMMARY_TOTAL_BINDINGS
                                        || total_actions.saturating_add(1) > MAX_SUMMARY_TOTAL_ACTIONS
                                    {
                                        break 'gsb;
                                    }
                                    total_bindings += 1;
                                    total_actions += 1;
                                    bindings.push((source.to_string(), g.mode.clone(), vec![label]));
                                }
                            }
                            for (input_name, acts) in &g.inputs {
                                if bindings.len() >= MAX_SUMMARY_BINDINGS_PER_SET
                                    || total_bindings >= MAX_SUMMARY_TOTAL_BINDINGS
                                    || total_actions.saturating_add(acts.len()) > MAX_SUMMARY_TOTAL_ACTIONS
                                {
                                    break 'gsb;
                                }
                                total_bindings += 1;
                                total_actions += acts.len();
                                bindings.push((source.to_string(), input_name.clone(), acts.clone()));
                            }
                        }
                    }
                }
                // Read only validated private ordinary overrides; raw imported
                // group/activator labels remain unchanged if not editable.
                let layer_parent=if is_layer {doc.editable_action_layers().ok().and_then(|rows|rows.into_iter()
                    .find(|(key,_,_)|key==&name).map(|(_,_,parent)|parent))}else{Some(name.clone())};
                if let Some(parent)=layer_parent {
                    for control in [Control::A,Control::B,Control::X,Control::Y,Control::LB,Control::RB] {
                        let Ok(Some(output))=doc.authored_ordinary_binding(&parent,is_layer.then_some(name.as_str()),control) else {continue;};
                        let (src,input)=control.steam();
                        let mut removed_bindings=0;
                        let mut removed_actions=0;
                        bindings.retain(|(s,i,labels)| {
                            let replace=s==src&&i==input;
                            if replace {removed_bindings+=1;removed_actions+=labels.len();}
                            !replace
                        });
                        total_bindings=total_bindings.saturating_sub(removed_bindings);
                        total_actions=total_actions.saturating_sub(removed_actions);
                        if bindings.len()<MAX_SUMMARY_BINDINGS_PER_SET && total_bindings<MAX_SUMMARY_TOTAL_BINDINGS
                            && total_actions<MAX_SUMMARY_TOTAL_ACTIONS {
                            bindings.push((src.to_owned(),input.to_owned(),vec![output.display_label()]));
                            total_bindings+=1;total_actions+=1;
                        }
                    }
                }
                sets.push(ActionSetSummary { name, title, is_layer, bindings });
            }
            _ => {}
        }
    }

    (ctrl_type, sets)
}

/// Inspect local Steam Input configurations for `app_id` without needing network.
pub fn inspect_local(steam_root: &Path, account: u32, app_id: AppId, install_dir: &Path) -> InputConfigReport {
    let mut available: Vec<BindingOption> = Vec::new();
    let cfg_dir = (!steam_root.as_os_str().is_empty()).then(|| player_config_dir(steam_root, account, app_id));

    if let Some(dir) = &cfg_dir {
        for (_, text, path) in all_in(dir, 1) {
            let ct = controller_type_in(&text);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            available.push(BindingOption {
                choice: BindingChoice::LocalFile(path.clone()),
                origin: BindingOrigin::UserFile,
                controller_type: ct,
                label: format!("User: {name}"),
                path: Some(path.clone()),
                workshop_id: None,
            });
        }
    }

    if !steam_root.as_os_str().is_empty() {
        for (id, file) in player_workshop_choices(steam_root, account, app_id, false) {
            if !available.iter().any(|o| o.workshop_id == Some(id)) {
                available.push(BindingOption {
                    choice: BindingChoice::Workshop(id),
                    origin: BindingOrigin::UserWorkshop(id),
                    controller_type: file,
                    label: format!("Workshop #{id}"),
                    path: None,
                    workshop_id: Some(id),
                });
            }
        }
    }

    if !install_dir.as_os_str().is_empty() {
        for (_, text, path) in all_in(install_dir, 3) {
            let ct = controller_type_in(&text);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            available.push(BindingOption {
                choice: BindingChoice::LocalFile(path.clone()),
                origin: BindingOrigin::GameFile,
                controller_type: ct,
                label: format!("Game: {name}"),
                path: Some(path.clone()),
                workshop_id: None,
            });
        }
    }

    available.extend(managed_options(steam_root, account, app_id));
    let active_choice = app_binding(app_id);
    if let BindingChoice::LocalFile(path) = &active_choice
        && !available.iter().any(|o| o.path.as_ref() == Some(path))
    {
        let label = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        available.push(BindingOption {
            choice: active_choice.clone(), origin: BindingOrigin::CustomFile,
            controller_type: read_layout(path).ok().and_then(|doc| doc.mappings().str("controller_type").map(str::to_owned)).unwrap_or_default(),
            label: label.into(), path: Some(path.clone()), workshop_id: None,
        });
    }
    let mut report = InputConfigReport { app_id, active_choice, available, config_dir: cfg_dir, ..Default::default() };
    // With no connection every branch completes immediately.
    use futures_util::FutureExt;
    let resolved = resolve_layout_inner(None, app_id, account, steam_root, install_dir, &report.active_choice, None)
        .now_or_never().expect("local resolution has no asynchronous operations");
    populate(&mut report, resolved);
    report
}

fn is_desktop_steam_template(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    !(lower.starts_with("controller_android_")
        || lower.starts_with("controller_apple_")
        || lower.starts_with("controller_mobile_touch_")
        || lower.contains("touchscreen")
        || lower.contains("webbrowser"))
}

fn steam_template_rank(file_name: &str) -> u8 {
    let lower = file_name.to_ascii_lowercase();
    if !lower.starts_with("controller_") {
        0 // Generic root templates (gamepad_*.vdf, wasd.vdf)
    } else if lower.starts_with("controller_xboxone_") || lower.starts_with("controller_xbox360_") {
        1
    } else if lower.starts_with("controller_generic_") {
        2
    } else if lower.starts_with("controller_ps5_") || lower.starts_with("controller_ps4_") {
        3
    } else if lower.starts_with("controller_switch_pro_") {
        4
    } else if lower.starts_with("controller_neptune_") {
        5
    } else {
        6
    }
}

pub fn managed_options(steam_root: &Path, account: u32, app_id: AppId) -> Vec<BindingOption> {
    let mut options = Vec::new();
    let mut seen_template_titles = std::collections::HashSet::new();
    let mut add = |choice: BindingChoice, origin: BindingOrigin| {
        if let Some(resolved) = explicit_local(&choice, steam_root, account, app_id) {
            if origin == BindingOrigin::Template && !seen_template_titles.insert(resolved.source.to_ascii_lowercase()) {
                return;
            }
            options.push(BindingOption {
                choice, origin, controller_type: controller_type_in(&resolved.text), label: resolved.source,
                path: resolved.path, workshop_id: resolved.workshop_id,
            });
        }
    };
    for template in BuiltInTemplate::ALL {
        add(BindingChoice::Template(TemplateChoice::BuiltIn(template)), BindingOrigin::Template);
    }
    if let Ok(dir) = templates(steam_root) {
        let mut names: Vec<_> = files(&dir)
            .into_iter()
            .filter(|n| is_desktop_steam_template(n))
            .filter_map(|n| TemplateFileName::try_from(n).ok())
            .collect();
        names.sort_by(|a, b| steam_template_rank(&a.0).cmp(&steam_template_rank(&b.0)).then_with(|| a.0.cmp(&b.0)));
        for name in names {
            add(BindingChoice::Template(TemplateChoice::Installed(name)), BindingOrigin::Template);
        }
    }
    if let Ok(dir) = managed(account, app_id, "community", false) {
        for name in files(&dir) {
            if let Some(id) = name.strip_suffix(".vdf").and_then(|n| n.parse::<u64>().ok()).filter(|id| *id != 0) {
                add(BindingChoice::Community(id), BindingOrigin::Community(id));
            }
        }
    }
    if let Ok(dir) = managed(account, app_id, "custom", false) {
        for name in files(&dir) {
            if let Some(id) = name.strip_suffix(".vdf").and_then(|n| LayoutId::try_from(n.to_owned()).ok()) {
                add(BindingChoice::Custom(id), BindingOrigin::Custom);
            }
        }
    }
    options
}

fn populate(report: &mut InputConfigReport, resolved: ResolvedLayout) {
    let (kind, sets) = parse_vdf_summary(&resolved.text);
    report.active_source = resolved.source;
    report.active_path = resolved.path;
    report.active_workshop_id = resolved.workshop_id;
    report.active_controller_type = kind;
    report.action_sets = sets;
    report.document = LayoutDocument::parse(&resolved.text).ok();
}

/// Inspect local and online (Workshop + official PICS) Steam Input configurations.
/// Legacy caller may receive its own raw report but never publish or clear
/// the scoped inspection cache. Only an actor-issued ticket can do that.
pub async fn inspect(conn: &Connection, app_id: AppId, me: u64, steam_root: &Path, install_dir: &Path) -> InputConfigReport {
    inspect_core(conn, app_id, me, steam_root, install_dir).await.0
}
async fn inspect_core(conn: &Connection, app_id: AppId, me: u64, steam_root: &Path, install_dir: &Path)
    -> (InputConfigReport, Vec<(usize,u64,String)>) {
    let account = model::account_id(me);
    let mut report = inspect_local(steam_root, account, app_id, install_dir);
    let officials = official_list(conn, app_id).await;
    for (_, id, kind) in &officials {
        if *id != 0 && !report.available.iter().any(|o| o.workshop_id == Some(*id)) {
            report.available.push(official_option(*id, kind));
        }
    }
    let resolved = resolve_layout_inner(Some(conn), app_id, account, steam_root, install_dir, &report.active_choice, Some(&officials)).await;
    populate(&mut report, resolved);
    (report, officials)
}

// Only an authenticated actor's same-app official list with precisely one
// generic default can qualify as a neutral browse source. If a specific
// device's candidate or another equally plausible default exists, wait for
// actual runtime publication rather than choosing by filename/rank.
fn auto_default_candidate(report: &InputConfigReport, officials: &[(usize,u64,String)], app: AppId)
    -> Option<LayoutDocument> {
    let [(_, id, kind)] = officials else { return None; };
    if app == 0 || report.app_id != app || report.active_choice != BindingChoice::Auto
        || *id == 0 || kind != "controller_generic" || report.active_workshop_id != Some(*id)
        || report.active_path.is_some() || report.active_source != format!("Official Workshop #{id}")
    { return None; }
    let document = report.document.as_ref()?;
    if document.mappings().str("controller_type") != Some(kind.as_str())
        || !summarize_layout_document(document).1.iter().any(|s| !s.is_layer && !s.name.is_empty())
    { return None; }
    Some(document.clone())
}

fn auto_default_higher_sources_absent(ticket: &InspectionTicket) -> bool {
    let account = model::account_id(ticket.owner);
    account != 0 && ticket.app != 0 && ticket.choice == BindingChoice::Auto
        && !ticket.steam_root.as_os_str().is_empty() && !ticket.install_dir.as_os_str().is_empty()
        && cold_directory(&ticket.steam_root).is_ok_and(|d| d.is_some())
        && cold_directory(&ticket.install_dir).is_ok_and(|d| d.is_some())
        && matches!(cold_mapping(&player_config_dir(&ticket.steam_root, account, ticket.app), 1), ColdRead::Absent)
        && matches!(cold_workshop_scoped(&ticket.steam_root, account, ticket.app, true), ColdRead::Absent)
        && matches!(cold_mapping(&ticket.install_dir, 3), ColdRead::Absent)
}

pub async fn inspect_scoped(conn: &Connection, ticket: InspectionTicket) -> InputConfigReport {
    if !inspection_is_current(&ticket) || conn.is_closed() || conn.steam_id() != ticket.owner {
        return InputConfigReport { app_id: ticket.app, ..Default::default() };
    }
    let (report, officials) = inspect_core(conn, ticket.app, ticket.owner, &ticket.steam_root, &ticket.install_dir).await;
    let auto_default = (ticket.choice == BindingChoice::Auto)
        .then(|| auto_default_candidate(&report, &officials, ticket.app)).flatten()
        .filter(|_| auto_default_higher_sources_absent(&ticket));
    let mut book = inspection_book().lock().unwrap_or_else(|e| e.into_inner());
    // Only the same live ticket may clear/publish current evidence. A failed
    // or delayed worker cannot evict a later check or relabel its document.
    if !book.current(&ticket) || !ticket.selection_current() || conn.is_closed() || conn.steam_id() != ticket.owner {
        return InputConfigReport { app_id: ticket.app, ..Default::default() };
    }
    let document = if report.active_choice == ticket.choice
        && matches!(&report.active_choice, BindingChoice::Workshop(id) if Some(*id) == report.active_workshop_id)
    { report.document.clone() } else { auto_default };
    if !book.finish(&ticket,document) {
        return InputConfigReport { app_id: ticket.app, ..Default::default() };
    }
    report
}

// ------------------------------------------------------------ Per-game controller runtime config

const GAME_CONTROLLER_CONFIG_FILENAME: &str = "game_controller_config.json";
const GAME_CONTROLLER_CONFIGS_LEGACY_FILENAME: &str = "game_controller_configs.json";
const GAME_CONTROLLER_CONFIG_SCHEMA_VERSION: u32 = 1;
const MAX_GAME_CONTROLLER_CONFIG_BYTES: usize = 256 * 1024;
const GAME_CONFIG_RELOAD_POLL_MS: u64 = 250;

/// Schema-compatible mirror of per-game gyro behavior mode persisted by `controller_layout.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GyroBehaviorMode {
    #[default]
    Inherit,
    Off,
    AsRightStick,
    AsMouse,
}
impl GyroBehaviorMode{
    fn is_inherit(&self)->bool{*self==Self::Inherit}
}

/// Schema-compatible mirror of per-game trigger curve preset persisted by `controller_layout.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerCurvePreset {
    Inherit,
    #[default]
    Linear,
    Relaxed,
    Aggressive,
    HairTrigger,
}

/// Schema-compatible mirror of per-game back-paddle bindings persisted by `controller_layout.rs`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BackPaddleBindings {
    pub l4: String,
    pub r4: String,
    pub l5: String,
    pub r5: String,
}

impl Default for BackPaddleBindings {
    fn default() -> Self {
        Self {
            l4: "A".to_owned(),
            r4: "B".to_owned(),
            l5: "X".to_owned(),
            r5: "Y".to_owned(),
        }
    }
}

/// Map a configured paddle action label (e.g. `"A"`, `"B"`, `"X"`, `"Y"`, `"L3"`, `"R3"`,
/// `"LB"`, `"RB"`, `"Start"`, `"Back"`, `"Unbound"`) into its XInput button bitmask.
pub fn paddle_action_button_mask(action: &str) -> u16 {
    match action.trim().to_ascii_lowercase().as_str() {
        "a" => 0x1000,
        "b" => 0x2000,
        "x" => 0x4000,
        "y" => 0x8000,
        "lb" | "l1" => 0x0100,
        "rb" | "r1" => 0x0200,
        "l3" => 0x0040,
        "r3" => 0x0080,
        "start" => 0x0010,
        "back" | "select" => 0x0020,
        "dpad_up" | "up" => 0x0001,
        "dpad_down" | "down" => 0x0002,
        "dpad_left" | "left" => 0x0004,
        "dpad_right" | "right" => 0x0008,
        _ => 0,
    }
}

impl BackPaddleBindings {
    /// Remap live SDL3 `PADDLE1..4` booleans (in SDL3 order `[R4, L4, R5, L5]`)
    /// into an XInput button bitmask using this game's configured back-paddle bindings.
    pub fn remap_buttons(&self, paddles: [bool; 4]) -> u16 {
        let mut mask = 0u16;
        if paddles[0] {
            mask |= paddle_action_button_mask(&self.r4);
        }
        if paddles[1] {
            mask |= paddle_action_button_mask(&self.l4);
        }
        if paddles[2] {
            mask |= paddle_action_button_mask(&self.r5);
        }
        if paddles[3] {
            mask |= paddle_action_button_mask(&self.l5);
        }
        mask
    }
}

/// The original twenty wire slots and appended independent single-pad slots.
/// The variant includes exact surface and slot; UI offsets are never wire IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all="snake_case")]
#[repr(u8)]
pub enum NativeSource {
    LtFull, LtSoft, RtFull, RtSoft, LeftStickClick, LeftStickTouch, RightStickClick, RightStickTouch,
    LeftPadClick, LeftPadTouch, LeftPadUp, LeftPadDown, LeftPadLeft, LeftPadRight,
    RightPadClick, RightPadTouch, RightPadUp, RightPadDown, RightPadLeft, RightPadRight,
    // Appended wire identities; a single surface is never a left/right pad.
    SinglePadClick, SinglePadTouch, SinglePadUp, SinglePadDown, SinglePadLeft, SinglePadRight,
    // Physical outer-ring identities; never shift any old source slot.
    LeftStickRing, RightStickRing,
}
impl NativeSource {
    pub const ROWS:[Self;20]=[Self::LtFull,Self::LtSoft,Self::RtFull,Self::RtSoft,
        Self::LeftStickClick,Self::LeftStickTouch,Self::RightStickClick,Self::RightStickTouch,
        Self::LeftPadClick,Self::LeftPadTouch,Self::LeftPadUp,Self::LeftPadDown,Self::LeftPadLeft,Self::LeftPadRight,
        Self::RightPadClick,Self::RightPadTouch,Self::RightPadUp,Self::RightPadDown,Self::RightPadLeft,Self::RightPadRight];
    pub const SINGLE:[Self;6]=[Self::SinglePadClick,Self::SinglePadTouch,Self::SinglePadUp,
        Self::SinglePadDown,Self::SinglePadLeft,Self::SinglePadRight];
    pub const RINGS:[Self;2]=[Self::LeftStickRing,Self::RightStickRing];
    pub const COUNT:usize=28;
    pub fn all()->impl Iterator<Item=Self>{Self::ROWS.into_iter().chain(Self::SINGLE).chain(Self::RINGS)}
    pub fn is_stick_ring(self)->bool{Self::RINGS.contains(&self)}
    pub fn is_single_pad(self)->bool{Self::SINGLE.contains(&self)}
    pub fn bit(self)->u32 {1u32 << self as u8}
    pub fn inherited_label(self)->&'static str {
        match self { Self::LtFull => "LT (analog)", Self::RtFull => "RT (analog)",
            Self::LeftStickClick => "L3", Self::RightStickClick => "R3", _ => "Unbound" }
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum NativeTarget { Unbound,A,B,X,Y,Lb,Rb,L3,R3,Start,Back,Up,Down,Left,Right,Lt,Rt }
impl NativeTarget {
    pub const CHOICES:[Self;17]=[Self::Unbound,Self::A,Self::B,Self::X,Self::Y,Self::Lb,Self::Rb,
        Self::L3,Self::R3,Self::Start,Self::Back,Self::Up,Self::Down,Self::Left,Self::Right,Self::Lt,Self::Rt];
    pub fn label(self)->&'static str { match self { Self::Unbound=>"Unbound",Self::A=>"A",Self::B=>"B",
        Self::X=>"X",Self::Y=>"Y",Self::Lb=>"LB",Self::Rb=>"RB",Self::L3=>"L3",Self::R3=>"R3",Self::Start=>"Start",
        Self::Back=>"Back",Self::Up=>"Up",Self::Down=>"Down",Self::Left=>"Left",Self::Right=>"Right",Self::Lt=>"LT",Self::Rt=>"RT" } }
    pub(crate) fn mask(self)->u16 {match self {Self::A=>0x1000,Self::B=>0x2000,Self::X=>0x4000,Self::Y=>0x8000,
        Self::Lb=>0x0100,Self::Rb=>0x0200,Self::L3=>0x0040,Self::R3=>0x0080,Self::Start=>0x0010,Self::Back=>0x0020,
        Self::Up=>1,Self::Down=>2,Self::Left=>4,Self::Right=>8,_=>0}}
}
/// Virtual menu pages are input programs for one exact V2 controller/copy.
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum NativeMenuPage { Radial, Touch }

impl NativeMenuPage {
    pub fn sources(self)->&'static [NativeSource] {
        use NativeSource::*;
        match self {
            Self::Radial=>&[LeftStickClick,RightStickClick,LeftPadTouch,RightPadTouch],
            Self::Touch=>&[LeftPadTouch,RightPadTouch],
        }
    }
}
#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMenuBinding {
    pub source:Option<NativeSource>,
    pub targets:Vec<NativeTarget>,
}
pub type NativeMenus=BTreeMap<NativeMenuPage,NativeMenuBinding>;

mod native_commands;
pub use native_commands::{NativeActivator, NativeCommand, NativeCommandBank, NativeCommandEdit,
    NativeCommandProgram, MAX_NATIVE_COMMANDS, MAX_NATIVE_SUBCOMMANDS};

// serde_json::Value normally overwrites duplicate object keys before the
// typed bank sees them. Preserve the exact duplicate boundary: only a corrupt
// optional native bank is quarantined, not valid sibling/manual preferences.
#[derive(Clone, Copy)]
enum BindingJsonPath { Root, Games, App, Native, Other }

struct BindingJsonNode { value: serde_json::Value, duplicate_native: bool }
struct BindingJsonSeed(BindingJsonPath);

impl<'de> serde::de::DeserializeSeed<'de> for BindingJsonSeed {
    type Value = BindingJsonNode;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> serde::de::Visitor<'de> for BindingJsonSeed {
    type Value = BindingJsonNode;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a bounded controller configuration JSON value")
    }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: v.into(), duplicate_native: false })
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: v.into(), duplicate_native: false })
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: v.into(), duplicate_native: false })
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
        let n = serde_json::Number::from_f64(v).ok_or_else(|| E::custom("invalid JSON number"))?;
        Ok(BindingJsonNode { value: n.into(), duplicate_native: false })
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: v.into(), duplicate_native: false })
    }
    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: v.into(), duplicate_native: false })
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(BindingJsonNode { value: serde_json::Value::Null, duplicate_native: false })
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let path = if matches!(self.0, BindingJsonPath::Native) { BindingJsonPath::Native } else { BindingJsonPath::Other };
        let mut rows = Vec::new();
        let mut duplicate_native = false;
        while let Some(node) = seq.next_element_seed(BindingJsonSeed(path))? {
            duplicate_native |= node.duplicate_native;
            rows.push(node.value);
        }
        Ok(BindingJsonNode { value: rows.into(), duplicate_native })
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error;
        use BindingJsonPath::*;
        let mut object = serde_json::Map::new();
        let mut duplicate_native = false;
        while let Some(key) = seq.next_key::<String>()? {
            let child = match (self.0, key.as_str()) {
                (Root, "games") => Games,
                (Games, _) => App,
                (App, "native_bindings") | (Native, _) => Native,
                _ => Other,
            };
            let node = seq.next_value_seed(BindingJsonSeed(child))?;
            let repeated = object.contains_key(&key);
            if matches!(self.0, App) && key == "native_bindings" {
                // A sentinel only in the read-only projection; from_entry
                // rejects it even against an expected empty bank.
                object.insert(key, if repeated || node.duplicate_native {
                    serde_json::Value::Null
                } else { node.value });
            } else if matches!(self.0, Native) {
                duplicate_native |= repeated || node.duplicate_native;
                object.insert(key, node.value);
            } else {
                if repeated { return Err(A::Error::custom("ambiguous controller configuration key")); }
                object.insert(key, node.value);
            }
        }
        Ok(BindingJsonNode { value: object.into(), duplicate_native })
    }
}

fn deserialize_native_scope<'de, D: serde::Deserializer<'de>>(d: D) -> Result<serde_json::Value, D::Error> {
    use serde::de::{DeserializeSeed, Error};
    let node = BindingJsonSeed(BindingJsonPath::Native).deserialize(d)?;
    if node.duplicate_native { return Err(D::Error::custom("duplicate native scope key")); }
    Ok(node.value)
}

// Direct typed consumers must reject repeated enum keys as well as the
// raw projection; never silently replace a simple entry or menu.
fn deserialize_native_map<'de, D, K, V>(d: D) -> Result<BTreeMap<K, V>, D::Error>
where D: serde::Deserializer<'de>, K: Ord + serde::Deserialize<'de>, V: serde::Deserialize<'de> {
    struct Unique<K,V>(std::marker::PhantomData<(K,V)>);
    impl<'de, K: Ord + serde::Deserialize<'de>, V: serde::Deserialize<'de>> serde::de::Visitor<'de> for Unique<K,V> {
        type Value = BTreeMap<K,V>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("unique native map") }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value,A::Error> {
            use serde::de::Error;
            let mut result = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<K,V>()? {
                if result.insert(key, value).is_some() { return Err(A::Error::custom("duplicate native map key")); }
            }
            Ok(result)
        }
    }
    d.deserialize_map(Unique(std::marker::PhantomData))
}

fn controller_binding_document(raw: &str) -> Option<serde_json::Value> {
    use serde::de::DeserializeSeed;
    if raw.len() > MAX_GAME_CONTROLLER_CONFIG_BYTES { return None; }
    let mut de = serde_json::Deserializer::from_str(raw);
    let document = BindingJsonSeed(BindingJsonPath::Root).deserialize(&mut de).ok()?.value;
    de.end().ok()?;
    if document.get("schema_version").and_then(serde_json::Value::as_u64)
        != Some(u64::from(GAME_CONTROLLER_CONFIG_SCHEMA_VERSION)) { return None; }
    let games = document.get("games")?.as_object()?;
    if games.keys().any(|key| !key.parse::<AppId>().is_ok_and(|app| app.to_string() == key.as_str())) {
        return None;
    }
    Some(document)
}

#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBindingGroup {
    #[serde(deserialize_with="deserialize_native_scope")]
    pub scope:serde_json::Value,
    #[serde(deserialize_with="deserialize_native_map")]
    pub entries:BTreeMap<NativeSource,NativeTarget>,
    #[serde(default, skip_serializing_if="BTreeMap::is_empty", deserialize_with="native_commands::deserialize_bank")]
    pub commands: NativeCommandBank,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty",deserialize_with="deserialize_native_map")]
    pub menus:NativeMenus,
}
impl NativeBindingGroup {
    pub fn validate(app: AppId, groups:&[Self])->bool {
        app != 0 && groups.len()<=128 && groups.iter().enumerate().all(|(i,g)| {
            let s=&g.scope;
            !g.is_empty() && g.entries.len() + g.commands.len() <= NativeSource::COUNT
                && g.commands.len() <= NativeSource::COUNT
                && (!g.entries.keys().chain(g.commands.keys()).any(|s|s.is_single_pad() || s.is_stick_ring()) ||
                    (scoped_native_v2(app,s) && s.get("device").is_some_and(|d|d.get("gyro_source").is_none())))
                && (g.commands.is_empty() || (scoped_native_v2(app,s)
                    && s.get("device").is_some_and(|d|d.get("gyro_source").is_none())))
                && g.commands.iter().all(|(source, program)| !g.entries.contains_key(source) && program.valid())
                && (g.menus.is_empty() || (scoped_native_v2(app,s) && s.get("device").is_some_and(|d|d.get("gyro_source").is_none())))
                && g.menus.iter().all(|(&page,menu)| (4..=8).contains(&menu.targets.len()) && menu.source.is_none_or(|src|
                    page.sources().contains(&src) && !g.entries.contains_key(&src) && !g.commands.contains_key(&src)
                    && !g.menus.iter().any(|(&p,m)|p!=page && m.source==Some(src)))) && !groups[..i].iter().any(|p|p.scope==*s)
                && s.get("game").and_then(|v|v.as_u64())==Some(u64::from(app))
                && s.get("account").and_then(|v|v.as_u64()).is_some_and(|a|a>0 && a<=u64::from(u32::MAX))
                && s.get("layout_sha256").and_then(|v|v.as_str()).is_some_and(|h|h.len()==64 && h.bytes().all(|b|b.is_ascii_hexdigit()))
                && s.get("choice").is_some_and(|v|serde_json::from_value::<BindingChoice>(v.clone()).is_ok())
                && (s.get("scope_version").is_none() || scoped_native_v2(app,s))
                && s.get("device").is_none_or(|d| d.get("id").and_then(|v|v.as_str()).is_some_and(|id|!id.is_empty())
                    && matches!(d.get("backend").and_then(|v|v.as_str()),Some("SDL3"|"XInput"|"evdev"|"js")))
                && match (s.get("set"),s.get("index")) { (None,None)=>true, (Some(name),Some(index))=>
                    name.as_str().is_some_and(|s|!s.is_empty()) && index.as_u64().is_some(), _=>false }
        })
    }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() && self.commands.is_empty() && self.menus.is_empty() }
    pub fn has_ordinary_bindings(&self) -> bool { !self.entries.is_empty() || !self.commands.is_empty() }

    pub fn set(app:AppId,groups:&mut Vec<Self>,scope:&serde_json::Value,source:NativeSource,target:Option<NativeTarget>)->bool {
        let mut next=groups.clone();
        if let Some(pos)=next.iter().position(|group|&group.scope==scope) {
            // A simple old binding picker must not silently erase a program.
            if next[pos].commands.contains_key(&source) { return false; }
            if let Some(t)=target {next[pos].entries.insert(source,t);} else {next[pos].entries.remove(&source);}
            if next[pos].is_empty(){next.remove(pos);}
        } else if let Some(t)=target {next.push(Self{scope:scope.clone(),entries:BTreeMap::from([(source,t)]),commands:NativeCommandBank::new(),menus:NativeMenus::new()});}
        if !Self::validate(app,&next){return false;}
        *groups=next; true
    }
    /// Explicit scoped program-editor commit. Inherit removes only this source;
    /// Unbound retains an explicit V2 shadow, never falls through to legacy.
    pub fn set_commands(app: AppId, groups: &mut Vec<Self>, scope: &serde_json::Value,
        source: NativeSource, edit: NativeCommandEdit) -> bool
    {
        if !Self::validate(app, groups) || !scoped_native_v2(app,scope)
            || scope.get("device").is_none_or(|d| d.get("gyro_source").is_some())
        { return false; }
        let mut next = groups.clone();
        let pos = if let Some(pos) = next.iter().position(|g| &g.scope == scope) { pos }
            else {
                if edit == NativeCommandEdit::Inherit { return true; }
                next.push(Self { scope: scope.clone(), entries: BTreeMap::new(),
                    commands: NativeCommandBank::new(), menus: NativeMenus::new() });
                next.len() - 1
            };
        let group = &mut next[pos];
        group.entries.remove(&source);
        group.commands.remove(&source);
        match edit {
            NativeCommandEdit::Inherit => {}
            NativeCommandEdit::Unbound => { group.entries.insert(source, NativeTarget::Unbound); }
            NativeCommandEdit::Program(program) => {
                if !program.valid() { return false; }
                group.commands.insert(source, program);
            }
        }
        next.retain(|g| !g.is_empty());
        if !Self::validate(app, &next) { return false; }
        *groups = next;
        true
    }

    /// Mutate a copy: unsupported/duplicate triggers, invalid target lists or an
    /// unverified legacy identity must never erase a previously valid record.
    pub fn set_menu(app:AppId,groups:&mut Vec<Self>,scope:&serde_json::Value,page:NativeMenuPage,menu:Option<NativeMenuBinding>)->bool {
        if !scoped_native_v2(app,scope) {return false;}
        let mut next=groups.clone();
        if let Some(g)=next.iter_mut().find(|g|&g.scope==scope) {
            match menu {Some(m)=>{g.menus.insert(page,m);},None=>{g.menus.remove(&page);} }
            next.retain(|g|!g.is_empty());
        }else if let Some(m)=menu{
            next.push(Self{scope:scope.clone(),entries:BTreeMap::new(),commands:NativeCommandBank::new(),menus:BTreeMap::from([(page,m)])});
        }
        if !Self::validate(app,&next){return false;}
        *groups=next;true
    }
    fn matches_readback(raw:&str,app:AppId,expected:&[Self])->bool {
        let Some(doc)=controller_binding_document(raw) else{return false;};
        let Some(entry)=doc.get("games").and_then(|g|g.get(app.to_string())) else{return false;};
        Self::from_entry(app,entry).as_deref()==Some(expected)
    }
    pub fn readback(path:&Path,app:AppId,expected:&[Self])->bool {
        let Ok(raw)=storage::read_file(path) else{return false;};
        let equal=Self::matches_readback(&raw,app,expected);
        if equal && let Some(cache)=GAME_CONTROLLER_CONFIG_CACHE.get() && let Ok(mut guard)=cache.lock() {
            // Same-size edits within a coarse filesystem clock tick are still new.
            guard.path=None;guard.last_checked=None;guard.readback_generation=guard.readback_generation.wrapping_add(1);
        }
        equal
    }
    fn from_entry(app:AppId,entry:&serde_json::Value)->Option<Vec<Self>>{
        entry.as_object()?;
        let groups=match entry.get("native_bindings"){Some(v)=>serde_json::from_value(v.clone()).ok()?,None=>vec![]};
        Self::validate(app,&groups).then_some(groups)
    }
}

/// Device identity is generated from the native producer, never from a saved slot.
pub(crate) fn scoped_native_base(owner:u64,login_epoch:u64,app:AppId,choice:&BindingChoice,
    digest:&str,install:&Path,device:&serde_json::Value)->Option<serde_json::Value>{
    let account=model::account_id(owner);
    if owner==0 || account==0 || login_epoch==0 || app==0 || install.as_os_str().is_empty()
        || digest.len()!=64 || !digest.bytes().all(|b|b.is_ascii_hexdigit()) || !valid_native_endpoint(device){return None;}
    Some(serde_json::json!({"scope_version":2,"owner":owner,"login_epoch":login_epoch,
        "account":account,"game":app,"choice":choice,"layout_sha256":digest,
        "copy_sha256":sha256_hex(install.to_str()?.as_bytes()),"device":device}))
}
fn valid_native_endpoint(device:&serde_json::Value)->bool{
    device.get("backend").and_then(|v|v.as_str())==Some("SDL3")
        && device.get("id").and_then(|v|v.as_str()).is_some_and(|s|!s.is_empty())
        && device.get("generation").and_then(|v|v.as_u64()).is_some_and(|g|g>0 && g<=u64::from(u32::MAX))
        && device.get("epoch").and_then(|v|v.as_str()).is_some_and(|v|!v.is_empty())
        && ["vendor","product"].iter().all(|k|device.get(*k).and_then(|v|v.as_u64()).is_some_and(|v|v<=u64::from(u16::MAX)))
        && device.get("slot").is_none()
        && device.get("gyro_source").is_none_or(|v|v.as_str().is_some_and(|s|!s.is_empty()))
}
fn scoped_native_v2(app:AppId,s:&serde_json::Value)->bool{
    gyro_layers::well_formed(s) && s.get("scope_version").and_then(|v|v.as_u64())==Some(2)
        && s.get("game").and_then(|v|v.as_u64())==Some(u64::from(app)) && app!=0
        && s.get("owner").and_then(|v|v.as_u64()).is_some_and(|owner|owner!=0 &&
            s.get("account").and_then(|v|v.as_u64())==Some(u64::from(model::account_id(owner))) && model::account_id(owner)!=0)
        && s.get("login_epoch").and_then(|v|v.as_u64()).is_some_and(|v|v!=0)
        && ["layout_sha256","copy_sha256"].iter().all(|k|s.get(*k).and_then(|v|v.as_str()).is_some_and(|v|v.len()==64 && v.bytes().all(|b|b.is_ascii_hexdigit())))
        && s.get("choice").is_some_and(|v|serde_json::from_value::<BindingChoice>(v.clone()).is_ok())
        && s.get("device").is_some_and(valid_native_endpoint)
        && match (s.get("set"),s.get("index")) {(None,None)=>true,(Some(n),Some(i))=>n.as_str().is_some_and(|s|!s.is_empty()) && i.as_u64().is_some(),_=>false}
}

/// Explicit behavior for the *physical* D-pad on an independently authorized
/// native vpad. Old saves leave the original input path untouched.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum NativeDpadMode {
    #[default]
    Unchanged,
    FourWay,
    Combined,
}
impl NativeDpadMode {
    fn is_unchanged(&self)->bool{*self==Self::Unchanged}
}

/// Explicit new output behavior, not inferred from a legacy template or gain.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum NativeTouchMode {
    #[default]
    Inherit,
    Directions,
    RightStick,
}
impl NativeTouchMode {
    pub const fn default_modes()->[Self;3]{[Self::Inherit;3]}
    fn is_default_modes(modes:&[Self;3])->bool{*modes==Self::default_modes()}
}
/// Independent physical trigger analog destinations. Inherit leaves the
/// legacy same-side axis and calibration unchanged; digital stages are separate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum NativeTriggerOutput {
    #[default]
    Inherit,
    Off,
    Lt,
    Rt,
}
impl NativeTriggerOutput {
    pub fn target(self, side: usize) -> Option<usize> {
        match self { Self::Inherit => Some(side), Self::Off => None,
            Self::Lt => Some(0), Self::Rt => Some(1) }
    }
    fn is_inherit(&self) -> bool { *self == Self::Inherit }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NativeTriggerOptions {
    #[serde(skip_serializing_if="NativeTriggerOutput::is_inherit")]
    pub output: NativeTriggerOutput,
    /// Physical travel percent; absent uses the existing calibrated floor.
    #[serde(skip_serializing_if="Option::is_none")]
    pub start_pct: Option<u8>,
    /// Physical travel percent; absent uses the existing analog ceiling.
    #[serde(skip_serializing_if="Option::is_none")]
    pub end_pct: Option<u8>,
}
impl NativeTriggerOptions {
    pub fn is_default(&self) -> bool { *self == Self::default() }
    pub fn valid(self) -> bool {
        self.start_pct.unwrap_or(0) < self.end_pct.unwrap_or(100)
            && self.end_pct.is_none_or(|v| v <= 100)
    }
}

/// Desired gain/inversion, independent for the real right stick and right pad,
/// plus the optional independent physical D-pad behavior. Saved is not output ACK.
#[derive(Clone,Copy,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub struct ScopedAxisTuning{
    pub right_stick_gain_pct:u16,pub right_pad_gain_pct:u16,
    pub right_stick_invert_y:bool,pub right_pad_invert_y:bool,
    #[serde(default,skip_serializing_if="NativeStickOptions::is_default")]
    pub left_stick:NativeStickOptions,
    #[serde(default,skip_serializing_if="NativeStickOptions::is_default")]
    pub right_stick:NativeStickOptions,
    #[serde(default="axis_controls::unity_gain",skip_serializing_if="axis_controls::is_unity_gain")]
    pub left_stick_gain_pct:u16,
    #[serde(default,skip_serializing_if="axis_controls::is_false")]
    pub left_stick_invert_y:bool,
    #[serde(default,skip_serializing_if="NativeDpadMode::is_unchanged")]
    pub dpad_mode:NativeDpadMode,
    // Physical left, right, and independent single surface, in that order.
    // Sparse old preferences never enable any new output.
    #[serde(default="NativeTouchMode::default_modes",skip_serializing_if="NativeTouchMode::is_default_modes")]
    pub touch_modes:[NativeTouchMode;3],
    // Separate proven physical IMU route. Missing or explicit inherit retains
    // exactly the old per-app/global fallback, not another device's choice.
    #[serde(default,skip_serializing_if="GyroBehaviorMode::is_inherit")]
    pub gyro_mode:GyroBehaviorMode,
    // Versioned gyro-only selected base set. Missing inherits the physical
    // device's independently saved activation, never a guessed AlwaysOn.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub gyro_gate:Option<ScopedGyroGate>,
    // The IMU's two output modes have independent response overrides.
    // Physical stick/pad gains are never used as IMU response.
    #[serde(default,skip_serializing_if="ScopedGyroResponse::is_default")]
    pub gyro_mouse_response:ScopedGyroResponse,
    #[serde(default,skip_serializing_if="ScopedGyroResponse::is_default")]
    pub gyro_stick_response:ScopedGyroResponse,
    #[serde(default,skip_serializing_if="NativeTriggerOptions::is_default")]
    pub left_trigger: NativeTriggerOptions,
    #[serde(default,skip_serializing_if="NativeTriggerOptions::is_default")]
    pub right_trigger: NativeTriggerOptions,
}

#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub struct ScopedGyroResponse {
    // Integer percent makes the saved CAS exact; convert once at consumption.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub sensitivity_pct:Option<u16>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub deadzone_deg_s:Option<u8>,
}
impl ScopedGyroResponse {
    fn is_default(&self)->bool{*self==Self::default()}
    pub fn valid(self)->bool{
        self.sensitivity_pct.is_none_or(|v|(10..=500).contains(&v))
            && self.deadzone_deg_s.is_none_or(|v|v<=45)
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub struct ScopedGyroGate {
    pub activation:crate::pads::gyro::GyroActivation,
    pub button_mask:u16,
}
impl ScopedGyroGate {
    pub fn valid(self)->bool {
        if self.activation.requires_button() {
            crate::pads::gyro::activation_buttons().iter().any(|&(_,mask)|mask==self.button_mask)
        } else { self.button_mask==0 }
    }
}
/// The marker keeps old device-only V2 records and formerly invalid set/index
/// records distinct. This identity cannot confer native binding authority.
pub fn gyro_device_scope(scope:&serde_json::Value)->Option<serde_json::Value>{
    scope.get("device")?.get("gyro_source")?.as_str()?;
    let mut base=scope.clone();
    let fields=base.as_object_mut()?;
    fields.remove("gyro_set_version"); fields.remove("set"); fields.remove("index");
    fields.remove("gyro_layer"); fields.remove("gyro_layer_index");
    Some(base)
}
/// Derive a target only from the document's unique actual non-layer preset and
/// the exact saved physical-device selection; never from its label or ordinal.
pub fn selected_gyro_scope(base:&serde_json::Value,document:&LayoutDocument,
    sets:&[ActionSetSummary],identities:&[serde_json::Value])->Option<serde_json::Value>{
    let app=u32::try_from(base.get("game")?.as_u64()?).ok()?;
    if !scoped_native_v2(app,base) || gyro_device_scope(base).as_ref()!=Some(base){return None;}
    let mut physical=base.clone();
    physical.get_mut("device")?.as_object_mut()?.remove("gyro_source")?;
    // First narrow to an exact persisted physical source. Do not clone a
    // candidate for every document set at the motion poll frequency.
    let mut found=identities.iter().filter_map(|identity|{
        let i=usize::try_from(identity.get("index")?.as_u64()?).ok()?;
        let name=identity.get("set")?.as_str()?;
        let mut candidate=physical.clone();candidate["set"]=serde_json::json!(name);candidate["index"]=serde_json::json!(i);
        (candidate==*identity).then_some((i,name))
    });
    let (i,name)=found.next()?;
    if found.next().is_some(){return None;}
    gyro_scope_for_preset(base,document,sets,i,name)
}
fn gyro_scope_for_preset(base:&serde_json::Value,document:&LayoutDocument,
    sets:&[ActionSetSummary],i:usize,name:&str)->Option<serde_json::Value>{
    let set=sets.get(i)?;
    let mappings=document.mappings();
    let presets:Vec<_>=mappings.iter().filter(|(key,_)|*key=="preset").filter_map(|(_,v)|v.as_obj()).collect();
    if set.name!=name || set.is_layer || name.is_empty() || sets.iter().filter(|s|s.name==name).count()!=1
        || presets.iter().filter(|p|p.str("name")==Some(name)).count()!=1
        || presets.get(i).and_then(|p|p.str("name"))!=Some(name)
        || mappings.iter().filter(|(key,_)|key.eq_ignore_ascii_case("action_layers"))
            .filter_map(|(_,v)|v.as_obj()).any(|layers|layers.iter().any(|(layer,_)|layer==name)){return None;}
    let mut result=base.clone();result["gyro_set_version"]=serde_json::json!(1);
    result["set"]=serde_json::json!(name);result["index"]=serde_json::json!(i);Some(result)
}
impl Default for ScopedAxisTuning{
    fn default()->Self{Self{right_stick_gain_pct:100,right_pad_gain_pct:100,right_stick_invert_y:false,right_pad_invert_y:false,left_stick:Default::default(),right_stick:Default::default(),left_stick_gain_pct:100,left_stick_invert_y:false,dpad_mode:NativeDpadMode::Unchanged,touch_modes:NativeTouchMode::default_modes(),gyro_mode:GyroBehaviorMode::Inherit,gyro_gate:None,gyro_mouse_response:Default::default(),gyro_stick_response:Default::default(),left_trigger:Default::default(),right_trigger:Default::default()}}
}
impl ScopedAxisTuning{
    pub fn valid(self)->bool{(25..=200).contains(&self.right_stick_gain_pct) && (25..=200).contains(&self.right_pad_gain_pct)
        && self.gyro_gate.is_none_or(ScopedGyroGate::valid) && self.sticks_valid() && self.triggers_valid()
        && self.gyro_mouse_response.valid() && self.gyro_stick_response.valid()
        && self.touch_modes[0]!=NativeTouchMode::RightStick
        && self.touch_modes[2]!=NativeTouchMode::RightStick}
    pub fn gyro_response(self,mode:GyroBehaviorMode)->Option<ScopedGyroResponse>{
        match mode{
            GyroBehaviorMode::AsMouse=>Some(self.gyro_mouse_response),
            GyroBehaviorMode::AsRightStick=>Some(self.gyro_stick_response),
            _=>None,
        }
    }
    pub fn set_gyro_response(&mut self,mode:GyroBehaviorMode,response:ScopedGyroResponse)->bool{
        if !response.valid(){return false;}
        match mode{
            GyroBehaviorMode::AsMouse=>self.gyro_mouse_response=response,
            GyroBehaviorMode::AsRightStick=>self.gyro_stick_response=response,
            _=>return false,
        }
        true
    }
    fn gyro_response_default(self)->bool{
        self.gyro_mouse_response.is_default() && self.gyro_stick_response.is_default()
    }
    pub fn triggers(self) -> [NativeTriggerOptions; 2] { [self.left_trigger,self.right_trigger] }
    pub fn trigger_mut(&mut self, right: bool) -> &mut NativeTriggerOptions {
        if right { &mut self.right_trigger } else { &mut self.left_trigger }
    }
    pub fn trigger_adjusted(self) -> bool { !self.left_trigger.is_default() || !self.right_trigger.is_default() }
    fn triggers_valid(self) -> bool {
        let left = self.left_trigger.output.target(0);
        let right = self.right_trigger.output.target(1);
        self.left_trigger.valid() && self.right_trigger.valid()
            && (left.is_none() || right.is_none() || left != right)
    }
    pub(crate) fn axis_adjusted_without_triggers(self)->bool{
        self.right_stick_gain_pct!=100 || self.right_pad_gain_pct!=100 || self.right_stick_invert_y || self.right_pad_invert_y || self.stick_adjusted() || self.touch_modes!=NativeTouchMode::default_modes()
    }
    pub(crate) fn axis_adjusted(self)->bool{
        self.axis_adjusted_without_triggers() || self.trigger_adjusted()
    }
}
#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub struct NativeAxisGroup{pub scope:serde_json::Value,pub tuning:ScopedAxisTuning}
impl NativeAxisGroup{
    pub fn validate(app:AppId,groups:&[Self])->bool{
        groups.len()<=128 && groups.iter().enumerate().all(|(i,g)|scoped_native_v2(app,&g.scope)
            && g.tuning.valid() && !groups[..i].iter().any(|other|other.scope==g.scope)
            && if g.scope.get("device").and_then(|d|d.get("gyro_source")).is_some(){
                let set_scope=g.scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
                    && g.scope.get("set").is_some() && g.scope.get("index").is_some();
                let device_scope=g.scope.get("gyro_set_version").is_none() && g.scope.get("set").is_none()
                    && g.scope.get("index").is_none() && g.tuning.gyro_gate.is_none() && g.tuning.gyro_response_default();
                (set_scope || device_scope) && !g.tuning.axis_adjusted() && g.tuning.dpad_mode==NativeDpadMode::Unchanged
            }else{g.tuning.gyro_mode==GyroBehaviorMode::Inherit && g.tuning.gyro_gate.is_none() && g.tuning.gyro_response_default() && g.scope.get("gyro_set_version").is_none()})
    }
    pub fn desired(app:AppId,groups:&[Self],scope:&serde_json::Value)->Option<ScopedAxisTuning>{
        if !scoped_native_v2(app,scope) || !Self::validate(app,groups){return None;}
        Some(groups.iter().find(|g|&g.scope==scope).map_or_else(ScopedAxisTuning::default,|g|g.tuning))
    }
    pub fn set(app:AppId,groups:&mut Vec<Self>,scope:&serde_json::Value,expected:ScopedAxisTuning,next:ScopedAxisTuning)->bool{
        if !next.valid() || Self::desired(app,groups,scope)!=Some(expected){return false;}
        // An explicit exact-source Inherit can confirm a changed IMU route.
        // Keep this otherwise-default marker only where an older source has
        // a same-set program; absence alone is not a new source selection.
        if gyro_source_review_pending(groups,scope) && (next.gyro_gate!=expected.gyro_gate
            || next.gyro_mouse_response!=expected.gyro_mouse_response
            || next.gyro_stick_response!=expected.gyro_stick_response){return false;}
        let confirm_inherit = scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
            && previous_gyro_set_source(groups,scope);
        let mut candidate=groups.clone();
        if let Some(pos)=candidate.iter().position(|g|&g.scope==scope){
            if next==ScopedAxisTuning::default() && !confirm_inherit {candidate.remove(pos);}else{candidate[pos].tuning=next;}
        }else if next!=ScopedAxisTuning::default() || confirm_inherit {candidate.push(Self{scope:scope.clone(),tuning:next});}
        if !Self::validate(app,&candidate){return false;}*groups=candidate;true
    }
    fn from_entry(app:AppId,entry:&serde_json::Value)->Option<Vec<Self>>{
        let groups=match entry.get("native_axes"){Some(v)=>serde_json::from_value(v.clone()).ok()?,None=>vec![]};
        Self::validate(app,&groups).then_some(groups)
    }
    pub fn readback(path:&Path,app:AppId,expected:&[Self])->bool{
        let Ok(raw)=storage::read_file(path) else{return false;};
        let Ok(doc)=serde_json::from_str::<serde_json::Value>(&raw) else{return false;};
        if doc.get("schema_version").and_then(|v|v.as_u64())!=Some(u64::from(GAME_CONTROLLER_CONFIG_SCHEMA_VERSION)){return false;}
        let Some(entry)=doc.get("games").and_then(|g|g.get(app.to_string()))else{return false;};
        let equal=Self::from_entry(app,entry).as_deref()==Some(expected);
        if equal && let Some(cache)=GAME_CONTROLLER_CONFIG_CACHE.get() && let Ok(mut guard)=cache.lock(){
            guard.path=None;guard.last_checked=None;guard.readback_generation=guard.readback_generation.wrapping_add(1);
        }
        equal
    }
}

use crate::pads::action_layers::{R5BankOverride, RearPrograms};

/// A persisted bank is bound to a complete, independently produced action-set
/// identity. Unlike the last-edited preview, it cannot migrate when the editor
/// changes action_set_scope, switches controller or selects a different layout.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RearProgramGroup {
    pub scope: serde_json::Value,
    pub programs: RearPrograms,
    /// Absent on old saves; only an explicit scoped edit sets this marker.
    #[serde(default, skip_serializing_if = "R5BankOverride::is_inherit")]
    pub r5_override: R5BankOverride,
}

impl RearProgramGroup {
    fn exact_scope(app: AppId, scope: &serde_json::Value) -> bool {
        let Some(index) = scope.get("index").and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok()) else { return false; };
        saved_identity_well_formed(app, scope, index)
            && scope.get("device").is_some_and(|d| d.get("gyro_source").is_none() &&
                if scope.get("scope_version").is_some() { scoped_native_v2(app, scope) }
                else { valid_sdl_device(d) })
    }

    pub fn validate(app: AppId, groups: &[Self]) -> bool {
        groups.len() <= 128 && groups.iter().enumerate().all(|(i, group)| {
            Self::exact_scope(app, &group.scope)
                && (group.programs != RearPrograms::default() || !group.r5_override.is_inherit())
                && group.r5_override.is_valid()
                && group.programs.in_sdl_order().into_iter().flatten().all(|p| p.bounded() == p)
                && !groups[..i].iter().any(|old| old.scope == group.scope)
        })
    }

    fn selection(
        app: AppId,
        groups: &[Self],
        scope: &serde_json::Value,
    ) -> Option<(RearPrograms, R5BankOverride)> {
        if !Self::exact_scope(app, scope) || !Self::validate(app, groups) {
            return None;
        }
        Some(
            groups
                .iter()
                .find(|g| g.scope == *scope)
                .map(|g| (g.programs, g.r5_override))
                .unwrap_or_default(),
        )
    }

    /// Original bank data, not a physical or virtual-output receipt.
    pub fn desired(app: AppId, groups: &[Self], scope: &serde_json::Value) -> Option<RearPrograms> {
        Self::selection(app, groups, scope).map(|(programs, _)| programs)
    }

    /// Read the explicit R5 choice for this exact bank. An unedited bank
    /// returns Inherit, not Unbound; None is an invalid scope or bank.
    pub fn desired_r5(
        app: AppId,
        groups: &[Self],
        scope: &serde_json::Value,
    ) -> Option<R5BankOverride> {
        Self::selection(app, groups, scope).map(|(_, r5)| r5)
    }

    /// Compare-and-set a single exact bank in the editor's private candidate;
    /// the caller still commits using its original on-disk CAS/atomic writer.
    pub fn set(
        app: AppId,
        groups: &mut Vec<Self>,
        scope: &serde_json::Value,
        expected: RearPrograms,
        next: RearPrograms,
    ) -> bool {
        let Some((programs, r5)) = Self::selection(app, groups, scope) else {
            return false;
        };
        programs == expected && Self::replace_bank(app, groups, scope, next, r5)
    }

    /// Compare-and-set only this bank's R5 choice; neither the old R5 entry
    /// nor another button is rewritten. The caller must review a current,
    /// independently observed scope, persist via the existing editor writer,
    /// then use readback to verify the exact bank and refresh the cache.
    pub fn set_r5(
        app: AppId,
        groups: &mut Vec<Self>,
        scope: &serde_json::Value,
        expected: R5BankOverride,
        next: R5BankOverride,
    ) -> bool {
        let Some((programs, r5)) = Self::selection(app, groups, scope) else {
            return false;
        };
        r5 == expected && Self::replace_bank(app, groups, scope, programs, next)
    }

    fn replace_bank(
        app: AppId,
        groups: &mut Vec<Self>,
        scope: &serde_json::Value,
        programs: RearPrograms,
        r5_override: R5BankOverride,
    ) -> bool {
        let mut candidate = groups.clone();
        let empty = programs == RearPrograms::default() && r5_override.is_inherit();
        let existing = candidate.iter().position(|g| g.scope == *scope);
        match (existing, empty) {
            (Some(i), true) => {
                candidate.remove(i);
            }
            (Some(i), false) => {
                candidate[i].programs = programs;
                candidate[i].r5_override = r5_override;
            }
            (None, false) => candidate.push(Self { scope: scope.clone(), programs, r5_override }),
            (None, true) => {}
        }
        if !Self::validate(app, &candidate) {
            return false;
        }
        *groups = candidate;
        true
    }

    // Raw bank readback is deliberately stricter than compatible runtime
    // deserialization: a corrupt bank is not an empty bank or successful clear.
    fn matches_readback(raw: &str, app: AppId, expected: &[Self]) -> bool {
        if app == 0 || !Self::validate(app, expected) { return false; }
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(raw) else { return false; };
        if doc.get("schema_version").and_then(|v| v.as_u64()) != Some(u64::from(GAME_CONTROLLER_CONFIG_SCHEMA_VERSION)) {
            return false;
        }
        let key = app.to_string();
        let Some(entry) = doc.get("games").and_then(|games| games.get(key.as_str())).and_then(|v| v.as_object()) else { return false; };
        let actual = match entry.get("rear_program_groups") {
            None => Vec::new(),
            Some(value) => match serde_json::from_value::<Vec<Self>>(value.clone()) {
                Ok(groups) => groups,
                Err(_) => return false,
            },
        };
        Self::validate(app, &actual) && actual.as_slice() == expected
    }

    /// Strict desired-state readback. An unreadable, corrupt or mismatching
    /// document is not a success. Invalidate same-size/coarse-mtime cache on success.
    pub fn readback(path: &Path, app: AppId, expected: &[Self]) -> bool {
        if app == 0 || !Self::validate(app, expected) { return false; }
        let Ok(raw) = storage::read_file(path) else { return false; };
        let matches = Self::matches_readback(&raw, app, expected);
        if matches && let Some(cache) = GAME_CONTROLLER_CONFIG_CACHE.get()
            && let Ok(mut guard) = cache.lock() {
            guard.path = None;
            guard.last_checked = None;
            guard.readback_generation = guard.readback_generation.wrapping_add(1);
        }
        matches
    }
}

// Optional newly introduced fields may be absent in pre-W43 saves. A
// malformed new bank cannot erase unrelated legacy R5/axis preferences, nor
// become an admitted program; the strict editor readback above rejects it.
fn deserialize_rear_programs<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<RearPrograms, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    Ok(serde_json::from_value::<RearPrograms>(value).unwrap_or_default())
}

fn deserialize_rear_groups<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<RearProgramGroup>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    Ok(serde_json::from_value::<Vec<RearProgramGroup>>(value).unwrap_or_default())
}

/// Per-game controller runtime overrides loaded read-only from `game_controller_config.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GameControllerRuntimeConfig {
    pub active_action_set: usize,
    pub gyro_behavior: GyroBehaviorMode,
    pub stick_deadzone_pct: u8,
    /// Explicit stick-only override; sparse action-set records retain all other inheritance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stick_deadzone_override_pct: Option<u8>,
    pub trigger_curve: TriggerCurvePreset,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub trigger_curve_override: Option<TriggerCurvePreset>,
    /// Per-title extended inputs; old documents retain their previous behavior.
    pub extended_buttons_enabled: bool,
    pub back_paddles: BackPaddleBindings,
    pub r5_program: Option<crate::pads::action_layers::R5Program>,
    /// Desired/last-edited bank on disk; resolved from the exact identity at runtime.
    #[serde(default, deserialize_with = "deserialize_rear_programs")]
    pub rear_programs: RearPrograms,
    #[serde(default, deserialize_with = "deserialize_rear_groups", skip_serializing_if = "Vec::is_empty")]
    pub rear_program_groups: Vec<RearProgramGroup>,
}

impl Default for GameControllerRuntimeConfig {
    fn default() -> Self {
        Self {
            active_action_set: 0,
            gyro_behavior: GyroBehaviorMode::Inherit,
            stick_deadzone_pct: 10,
            stick_deadzone_override_pct: None,
            trigger_curve: TriggerCurvePreset::Linear,
            trigger_curve_override: None,
            extended_buttons_enabled: true,
            back_paddles: BackPaddleBindings::default(),
            r5_program: None,
            rear_programs: RearPrograms::default(),
            rear_program_groups: Vec::new(),
        }
    }
}

impl GameControllerRuntimeConfig {
    /// The foreground resolver binds this snapshot before publication. The
    /// original per-game R5 stays authoritative unless this bank overrides it.
    pub fn active_rear_programs(&self) -> RearPrograms {
        if self.extended_buttons_enabled { self.rear_programs.with_legacy_r5(self.r5_program) }
        else { RearPrograms::default() }
    }

    fn with_rear_scope(&self, app: AppId, scope: Option<&serde_json::Value>) -> Self {
        let (programs, r5) = scope
            .and_then(|s| RearProgramGroup::selection(app, &self.rear_program_groups, s))
            .unwrap_or_default();
        let mut snapshot = self.clone();
        snapshot.rear_programs = programs;
        if let Some(program) = r5.runtime_program() {
            // Clear legacy precedence on this live clone only; the next scope
            // resolves from the unmodified persisted config in the cache.
            snapshot.r5_program = None;
            snapshot.rear_programs.r5 = Some(program);
        }
        snapshot
    }

    /// An advanced program and legacy binding must not consume the same source.
    pub(crate) fn legacy_paddle_mask(&self, paddles: [bool; 4]) -> u16 {
        if !self.extended_buttons_enabled { return 0; }
        self.back_paddles.remap_buttons(self.active_rear_programs().unowned(paddles))
    }

    #[cfg(test)]
    pub(crate) fn active_r5_program(&self) -> Option<crate::pads::action_layers::R5Program> {
        self.active_rear_programs().r5
    }

    /// Clamped radial stick deadzone in `0.0..=0.50`.
    pub fn stick_deadzone_f32(&self) -> f32 {
        f32::from(self.stick_deadzone_pct.min(50)) / 100.0
    }

    pub(crate) fn effective_trigger_curve(&self, sparse:bool) -> Option<TriggerCurvePreset> {
        self.trigger_curve_override.or_else(|| (!sparse).then_some(self.trigger_curve))
            .filter(|v| *v != TriggerCurvePreset::Inherit)
    }

    fn effective_stick_deadzone(&self, action_only: bool) -> Option<f32> {
        match self.stick_deadzone_override_pct {
            Some(pct) if pct <= 50 => Some(f32::from(pct) / 100.0),
            Some(_) => None,
            None if action_only => None,
            None => Some(f32::from(self.stick_deadzone_pct.min(50)) / 100.0),
        }
    }
}

/// Read-only document model matching `controller_layout.rs`'s `GameControllerConfigStore`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GameControllerRuntimeStore {
    pub schema_version: u32,
    pub games: BTreeMap<AppId, GameControllerRuntimeConfig>,
}

impl Default for GameControllerRuntimeStore {
    fn default() -> Self {
        Self {
            schema_version: GAME_CONTROLLER_CONFIG_SCHEMA_VERSION,
            games: BTreeMap::new(),
        }
    }
}

fn game_controller_config_path() -> PathBuf {
    game_controller_config_path_in(&crate::store::config_dir_for_read())
}

fn game_controller_config_path_in(dir: &Path) -> PathBuf {
    let primary = dir.join(GAME_CONTROLLER_CONFIG_FILENAME);
    // A present, unreadable or unsafe primary is not proof of absence.
    // Legacy fallback is only for a genuinely missing primary.
    if !matches!(std::fs::symlink_metadata(&primary),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return primary;
    }
    let legacy = dir.join(GAME_CONTROLLER_CONFIGS_LEGACY_FILENAME);
    if matches!(std::fs::symlink_metadata(&legacy),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        primary
    } else {
        legacy
    }
}

fn read_runtime_config_bytes(path: &Path) -> std::io::Result<String> {
    // The storage module reads a bounded stable descriptor (including
    // NOFOLLOW/reparse rejection), not a metadata-checked path reopened later.
    let raw = storage::read_file(path)?;
    if raw.len() > MAX_GAME_CONTROLLER_CONFIG_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,
            "controller runtime config exceeds the supported size"));
    }
    Ok(raw)
}

fn parse_runtime_config(raw: &str) -> Option<(serde_json::Value, GameControllerRuntimeStore)> {
    let document = controller_binding_document(raw)?;
    let mut store: GameControllerRuntimeStore = serde_json::from_str(raw).ok()?;
    if store.schema_version != GAME_CONTROLLER_CONFIG_SCHEMA_VERSION { return None; }
    store.games.remove(&0);
    Some((document, store))
}

/// Read-only, bounded and descriptor-checked loader for the runtime config.
pub fn load_game_controller_configs_from_path(path: &Path) -> GameControllerRuntimeStore {
    read_runtime_config_bytes(path).ok()
        .and_then(|raw| parse_runtime_config(&raw).map(|(_, store)| store))
        .unwrap_or_default()
}

#[derive(PartialEq, Eq)]
enum RuntimeConfigRead {
    Missing,
    Unavailable,
    Bytes(String),
}

impl RuntimeConfigRead {
    fn read(path: &Path) -> Self {
        match read_runtime_config_bytes(path) {
            Ok(raw) => Self::Bytes(raw),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(_) => Self::Unavailable,
        }
    }
}

#[derive(Default)]
struct CachedGameControllerConfigs {
    path: Option<PathBuf>,
    preference_revision: Option<u64>,
    observed: Option<RuntimeConfigRead>,
    verified: bool,
    last_checked: Option<std::time::Instant>,
    store: GameControllerRuntimeStore,
    scoped_games: std::collections::BTreeSet<AppId>,
    action_only_games: std::collections::BTreeSet<AppId>,
    identities: BTreeMap<AppId, Vec<serde_json::Value>>,
    native_groups: BTreeMap<AppId,Vec<NativeBindingGroup>>,
    native_axes: BTreeMap<AppId,Vec<NativeAxisGroup>>,
    invalid_gyro_sets:std::collections::BTreeSet<AppId>,
    readback_generation: u64,
    paddle_poll: Option<(AppId, u64, Instant)>,
}

impl CachedGameControllerConfigs {
    fn scope_current(&self, preference_revision: u64) -> bool {
        self.path.is_some() && self.last_checked.is_some()
            && self.preference_revision == Some(preference_revision)
    }

    fn verified_current(&self) -> bool {
        self.verified && self.scope_current(crate::preferences_revision())
    }

    fn missing_current(&self) -> bool {
        self.scope_current(crate::preferences_revision())
            && matches!(self.observed.as_ref(), Some(RuntimeConfigRead::Missing))
    }

    fn retire_projection(&mut self) {
        self.verified = false;
        self.readback_generation = self.readback_generation.wrapping_add(1);
        self.paddle_poll = None;
        self.store = GameControllerRuntimeStore::default();
        self.scoped_games.clear();
        self.action_only_games.clear();
        self.identities.clear();
        self.native_groups.clear();
        // Retire all positive authorization, but remember a previously
        // witnessed scoped gyro program as a denial-only fence until a
        // newly verified document can replace it.
        self.invalid_gyro_sets.extend(self.native_axes.iter().filter_map(|(&app,groups)|
            groups.iter().any(|g|g.scope.get("gyro_set_version").is_some()).then_some(app)));
        self.native_axes.clear();
    }

    fn refresh_if_stale(&mut self, path: &Path, force: bool) {
        let revision = crate::preferences_revision();
        self.refresh_at(path, force, revision, Instant::now());
        // Do not publish a read spanning a preference/account reload.
        if crate::preferences_revision() != revision {
            self.retire_projection();
            self.path = None;
            self.preference_revision = None;
            self.last_checked = None;
            self.observed = None;
        }
    }

    fn refresh_at(&mut self, path: &Path, force: bool, revision: u64, now: Instant) {
        let same_scope = self.path.as_deref() == Some(path)
            && self.preference_revision == Some(revision);
        if !force && same_scope && self.last_checked.is_some_and(|at|
            now.saturating_duration_since(at) < Duration::from_millis(GAME_CONFIG_RELOAD_POLL_MS))
        {
            return;
        }
        self.last_checked = Some(now);
        // Metadata equality is not content identity. At most once per poll
        // interval, read the bounded bytes and compare exactly, even if a
        // replacement preserved both length and modification time.
        let observed = RuntimeConfigRead::read(path);
        if !force && same_scope && self.observed.as_ref() == Some(&observed) {
            return;
        }
        self.retire_projection();
        self.path = Some(path.to_path_buf());
        self.preference_revision = Some(revision);

        let scoped_gyro_marker = |entry: &serde_json::Value| {
            entry.get("native_axes").and_then(|value| value.as_array()).is_some_and(|rows|
                rows.iter().any(|row| row.get("scope")
                    .and_then(|scope| scope.get("gyro_set_version")).is_some()))
        };
        if let RuntimeConfigRead::Bytes(raw) = &observed
            && let Some((document, store)) = parse_runtime_config(raw)
        {
            // Every derived index is populated only after the same complete
            // typed document and explicit schema were accepted. No partially
            // parsed Value from a rejected version may authorize a route.
            // A verified replacement may clear a prior scoped gyro denial
            // only for an absent app or a validly parsed optional axis bank.
            let prior_gyro_denials = std::mem::take(&mut self.invalid_gyro_sets);
            if let Some(games) = document.get("games").and_then(|g| g.as_object()) {
                for &app in store.games.keys() {
                    let Some(entry) = games.get(&app.to_string()) else { continue; };
                    if entry.get("action_set_scope").is_some_and(|scope| !scope.is_null()) {
                        self.scoped_games.insert(app);
                    }
                    if entry.get("action_set_only").and_then(serde_json::Value::as_bool) == Some(true) {
                        self.action_only_games.insert(app);
                    }
                    let mut identities = entry.get("action_set_history")
                        .and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                    if let Some(scope) = entry.get("action_set_scope").filter(|scope| !scope.is_null())
                        && !identities.contains(scope)
                    {
                        identities.push(scope.clone());
                    }
                    self.identities.insert(app, identities);
                    // Malformed optional native banks stay absent, while
                    // unrelated valid manual/legacy preferences are retained.
                    if let Some(groups) = NativeBindingGroup::from_entry(app,entry)
                        && !groups.is_empty()
                    {
                        self.native_groups.insert(app,groups);
                    }
                    match NativeAxisGroup::from_entry(app,entry) {
                        Some(groups) if !groups.is_empty() => {
                            self.native_axes.insert(app,groups);
                        }
                        Some(_) => {},
                        None => {
                            if scoped_gyro_marker(entry) || prior_gyro_denials.contains(&app) {
                                self.invalid_gyro_sets.insert(app);
                            }
                        }
                    }
                }
            }
            self.store = store;
            self.verified = true;
        } else if let RuntimeConfigRead::Bytes(raw) = &observed
            && let Ok(document) = serde_json::from_str::<serde_json::Value>(raw)
            && document.get("schema_version").and_then(serde_json::Value::as_u64)
                == Some(u64::from(GAME_CONTROLLER_CONFIG_SCHEMA_VERSION))
            && let Some(games) = document.get("games").and_then(|g| g.as_object())
        {
            // The same bounded but rejected bytes confer no positive scope.
            // An explicit marker can only further deny legacy output, including
            // on a cold start where there is no prior accepted axis bank.
            self.invalid_gyro_sets.extend(games.iter().filter_map(|(key, entry)| {
                let app = key.parse::<AppId>().ok()?;
                (app != 0 && app.to_string() == key.as_str() && scoped_gyro_marker(entry))
                    .then_some(app)
            }));
        }
        self.observed = Some(observed);
    }
}

static ACTIVE_GAME_APP_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static GAME_CONTROLLER_CONFIG_CACHE: OnceLock<Mutex<CachedGameControllerConfigs>> = OnceLock::new();

fn game_config_cache() -> &'static Mutex<CachedGameControllerConfigs> {
    GAME_CONTROLLER_CONFIG_CACHE.get_or_init(|| Mutex::new(CachedGameControllerConfigs::default()))
}

/// Set the currently active game `AppId` (or `0` when no game is running) for
/// live per-game controller config lookup, forcing a guarded read on next poll.
pub fn set_active_game_app_id(app_id: AppId) {
    let prev = ACTIVE_GAME_APP_ID.swap(app_id, std::sync::atomic::Ordering::AcqRel);
    if prev != app_id {
        ACTIVE_ACTIVATION.fetch_add(1, AcqRel);
        action_runtime().lock().unwrap_or_else(|e|e.into_inner()).foreground=None;
        let mut guard = game_config_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.last_checked = None;
        guard.paddle_poll = None;
    }
}

pub fn active_game_app_id() -> AppId {
    ACTIVE_GAME_APP_ID.load(std::sync::atomic::Ordering::Acquire)
}

/// Nonblocking identity of the already verified settings used by the SDL producer.
pub(crate) fn native_gyro_read_revision(app: AppId) -> Option<(u64, u64)> {
    let epoch = ACTIVE_ACTIVATION.load(Acquire);
    let cache = GAME_CONTROLLER_CONFIG_CACHE.get()?.try_lock().ok()?;
    if app == 0 || active_game_app_id() != app || !cache.verified_current()
        || ACTIVE_ACTIVATION.load(Acquire) != epoch { return None; }
    Some((epoch, cache.readback_generation))
}

/// Look up per-game controller runtime overrides with bounded content-checked reload.
pub fn game_controller_config(app_id: AppId) -> Option<GameControllerRuntimeConfig> {
    game_controller_config_with_deadzone(app_id).0
}

/// Same bounded cache read as the legacy runtime configuration. A sparse
/// stick-only override must not materialize a trigger, gyro or rear mapping.
/// The separate stick value is valid only for the current activation.
pub(crate) fn game_controller_config_with_deadzone(app_id: AppId)
    -> (Option<GameControllerRuntimeConfig>, Option<f32>, Option<TriggerCurvePreset>)
{
    if app_id == 0 {
        return (None, None, None);
    }
    let epoch = ACTIVE_ACTIVATION.load(Acquire);
    let path = game_controller_config_path();
    let mut guard = game_config_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_if_stale(&path, false);
    if !guard.verified_current() { return (None, None, None); }
    let action_only = guard.action_only_games.contains(&app_id);
    let Some(saved) = guard.store.games.get(&app_id) else { return (None, None, None); };
    let current = active_game_app_id() == app_id && ACTIVE_ACTIVATION.load(Acquire) == epoch;
    let deadzone = current.then(|| saved.effective_stick_deadzone(action_only)).flatten();
    let curve=current.then(||saved.effective_trigger_curve(action_only)).flatten();
    if action_only { return (None, deadzone,curve); }
    let mut config = saved.with_rear_scope(app_id, None);
    // Legacy callers do not carry current account/device/document proof. Keep
    // their unrelated settings but do not consume the scoped action-set index.
    if guard.scoped_games.contains(&app_id) { config.active_action_set = 0; }
    if current {
        guard.paddle_poll = Some((app_id, epoch, Instant::now()));
    }
    (Some(config), deadzone,curve)
}

/// Current scoped SDL handoff, not a physical button or receiver receipt. Use
/// only already-published selection and foreground caches; never initialize,
/// refresh files, block, or hold the selection and runtime locks together.
fn cached_paddle_scope(app: AppId, epoch: u64, now: Instant) -> Option<(ActionLaunchKey, serde_json::Value)> {
    let selected = {
        let bindings = APP_BINDINGS.get()?.try_lock().ok()?;
        (bindings.revisions.get(&app).copied().unwrap_or(0),
            bindings.choices.get(&app).cloned().unwrap_or_default())
    };
    let runtime = ACTION_RUNTIME.get()?.try_lock().ok()?;
    let current = checked_foreground(&runtime, app, active_game_app_id(), epoch, &selected, now)?;
    // This old readback has no endpoint parameter. Never use it to
    // present another pad's scoped selection in a multi-pad session.
    let mut ready = runtime.foreground.as_ref()?.sdl_ready.values()
        .filter(|receipt| receipt.sole && fresh(receipt.at,now,SDL_READY_MAX_AGE));
    let only=ready.next()?;
    if ready.next().is_some(){return None;}
    Some((current.launch.key.clone(), only.scope.identity.clone()))
}

#[derive(PartialEq, Eq)]
struct PaddleConfigSnapshot {
    generation: u64,
    config: GameControllerRuntimeConfig,
    scoped: bool,
}

fn paddle_config_snapshot(cache: &CachedGameControllerConfigs, app: AppId, epoch: u64,
    now: Instant, scope: Option<&serde_json::Value>) -> Option<PaddleConfigSnapshot> {
    let (polled_app, polled_epoch, at) = cache.paddle_poll?;
    if app == 0 || polled_app != app || polled_epoch != epoch
        || !fresh(at, now, SDL_READY_MAX_AGE) || cache.action_only_games.contains(&app) {
        return None;
    }
    let scoped = cache.scoped_games.contains(&app);
    if scoped && !cache.identities.get(&app)?.contains(scope?) { return None; }
    let config = cache.store.games.get(&app)?.with_rear_scope(app, scope.filter(|_| scoped));
    Some(PaddleConfigSnapshot { generation: cache.readback_generation, config, scoped })
}

fn paddle_readback_masks(config: &GameControllerRuntimeConfig, slot: usize, reorder: u16)
    -> Option<(u16, u16, bool, bool)> {
    let mut physical = [false; 4];
    *physical.get_mut(slot)? = true;
    let enabled = config.extended_buttons_enabled;
    let owned = config.rear_programs.with_legacy_r5(config.r5_program).in_sdl_order()[slot].is_some();
    let actual_reorder = if enabled && !owned { reorder } else { 0 };
    Some((config.legacy_paddle_mask(physical), actual_reorder, enabled, owned))
}

/// Configured legacy/reorder contributions (both post-gate) for SDL order
/// R4/L4/R5/L5, plus extended-enabled and this slot's advanced-program ownership. A fresh
/// active-game poll and already-loaded reorder cache are mandatory; None is
/// unknown rather than unbound. This is not physical output/activation proof.
pub fn paddle_binding_readback(app: u32, slot: usize) -> Option<(u16, u16, bool, bool)> {
    if app == 0 || slot >= 4 || active_game_app_id() != app { return None; }
    let epoch = ACTIVE_ACTIVATION.load(Acquire);
    let scope = cached_paddle_scope(app, epoch, Instant::now());
    let cache = GAME_CONTROLLER_CONFIG_CACHE.get()?;
    let snapshot = {
        let guard = cache.try_lock().ok()?;
        if !guard.verified_current() { return None; }
        paddle_config_snapshot(&guard, app, epoch, Instant::now(), scope.as_ref().map(|s| &s.1))?
    };
    // The reorder getter owns its own nonblocking lock. No other lock may
    // be held across it; check the same config/foreground generation again.
    let reorder = crate::pads::cached_reorder_mask(app, slot)?;
    let next_scope = if snapshot.scoped {
        let next = cached_paddle_scope(app, epoch, Instant::now())?;
        if scope.as_ref() != Some(&next) { return None; }
        Some(next)
    } else { None };
    let verified = {
        let guard = cache.try_lock().ok()?;
        if !guard.verified_current() { return None; }
        paddle_config_snapshot(&guard, app, epoch, Instant::now(), next_scope.as_ref().map(|s| &s.1))?
    };
    if snapshot != verified || active_game_app_id() != app || ACTIVE_ACTIVATION.load(Acquire) != epoch {
        return None;
    }
    paddle_readback_masks(&verified.config, slot, reorder)
}

/// Exact scoped consumer entry for the native/legacy receiver. The caller must
/// provide the independently established identity, not the value read from disk.
fn active_game_controller_config_scoped(current:&CurrentAction,identity: &serde_json::Value, index: usize) -> Option<(GameControllerRuntimeConfig,u64)> {
    let app_id = active_game_app_id();
    if identity.get("device").and_then(|device|identity_for_current(current,device,index)).as_ref()!=Some(identity)
        || current_action_publication(app_id).is_none_or(|next|!same_publication(current,&next)){return None;}
    if app_id == 0 || identity.get("game").and_then(serde_json::Value::as_u64) != Some(app_id as u64)
        || identity.get("device").is_none() || identity.get("index").and_then(serde_json::Value::as_u64) != Some(index as u64) {
        return None;
    }
    let path = game_controller_config_path();
    let mut guard = game_config_cache().lock().unwrap_or_else(|e|e.into_inner());
    guard.refresh_if_stale(&path, false);
    if !guard.verified_current() || !guard.identities.get(&app_id)?.contains(identity) || active_game_app_id() != app_id { return None; }
    let mut config = guard.store.games.get(&app_id)?.with_rear_scope(app_id, Some(identity));
    config.active_action_set = index;
    Some((config,guard.readback_generation))
}

/// A lookup never uses an identity from the setting as its own proof. The game
/// foreground and layout digest come from the active launch, the device from
/// the sole SDL handle and (when selected) the action set from the scoped handoff.
#[derive(Clone)]
pub(crate) struct NativeRoute {
    gyro_layer_lease: Option<gyro_layers::Lease>,
    current:CurrentAction,scope:serde_json::Value,
    // Only sources copied from an independently admitted old group use
    // legacy_scope. Explicit V2 Unbound is still a V2-covered source.
    legacy_scope:Option<serde_json::Value>,
    legacy_sources:u32,
    device_generation:Option<u32>,
    pub generation:(u64,u64,u64,u64),
    pub entries:BTreeMap<NativeSource,NativeTarget>,
    pub commands: NativeCommandBank,
    pub tuning:Option<ScopedAxisTuning>,
    pub menus:NativeMenus,
}
struct NativeWriteReceipt {
    scope:serde_json::Value, target:NativeTarget, generation:(u64,u64,u64,u64),
    device_generation:u32, launch:Weak<StagedActionLaunch>, proof:Weak<ActionProof>, at:Instant,
}
impl NativeWriteReceipt {
    fn matches(&self,current:&CurrentAction,scope:&serde_json::Value,generation:u64,device_generation:u32,now:Instant)->bool {
        self.scope==*scope && self.device_generation==device_generation
            && self.launch.ptr_eq(&Arc::downgrade(&current.launch))
            && self.proof.ptr_eq(&Arc::downgrade(&current.proof))
            && self.generation==(current.active_epoch,current.launch.key.instance,current.proof.revision,generation)
            && fresh(self.at,now,SDL_READY_MAX_AGE)
    }
}
impl NativeRoute {
    fn new(current:CurrentAction,scope:serde_json::Value,readback:u64,
        entries:BTreeMap<NativeSource,NativeTarget>,tuning:Option<ScopedAxisTuning>,device_generation:Option<u32>)->Self {
        let generation=(current.active_epoch,current.launch.key.instance,current.proof.revision,readback);
        Self {gyro_layer_lease:None,current,scope,legacy_scope:None,legacy_sources:0,device_generation,generation,entries,commands:NativeCommandBank::new(),tuning,menus:NativeMenus::new()}
    }
    pub(crate) fn gyro_scope_identity(&self)->&serde_json::Value { &self.scope }
    fn device_id(&self)->Option<&str> {
        self.scope.get("device")?.get("id")?.as_str()
    }
    fn origin(&self,source:NativeSource)->Option<&serde_json::Value>{
        if !self.entries.contains_key(&source) && !self.commands.contains_key(&source) { return None; }
        if (self.legacy_sources & source.bit())!=0 {self.legacy_scope.as_ref()}else{Some(&self.scope)}
    }
    fn same_foreground(&self,runtime:&ActionRuntime)->bool {
        foreground_current(runtime,self.current.proof.app,Instant::now())
            .is_some_and(|current|same_publication(&current,&self.current))
    }
    fn device_current(&self)->bool {
        // The independent gyro-only route retains its dedicated producer gate.
        // Button/axis routes must bind to this live physical vpad generation.
        match self.device_generation{
            Some(generation) if generation!=0=>self.device_id().and_then(crate::pads::action_input_device_generation)==Some(generation),
            _=>self.entries.is_empty() && self.commands.is_empty() && self.device_generation.is_none(),
        }
    }
    pub(crate) fn still_current(&self)->bool {
        if !self.device_current() || game_config_cache().lock().map_or(true,|g|
            !g.verified_current() || g.readback_generation!=self.generation.3){return false;}
        action_runtime().lock().is_ok_and(|runtime|self.same_foreground(&runtime)
            && self.gyro_layer_lease.as_ref().is_none_or(|lease| lease.current(&runtime,&self.current,self.generation.3)))
    }
    fn retain_receipts(&self,runtime:&mut ActionRuntime,now:Instant){
        let Some(id)=self.device_id() else{return;};
        let Some(device_generation)=self.device_generation else{return;};
        runtime.native_write.retain(|(device,source),w|fresh(w.at,now,SDL_READY_MAX_AGE) &&
            (device!=id || (self.has_target(*source,w.target) &&
                w.target!=NativeTarget::Unbound && self.origin(*source).is_some_and(|scope|
                    w.matches(&self.current,scope,self.generation.3,device_generation,now)))));
    }
    fn has_target(&self, source: NativeSource, target: NativeTarget) -> bool {
        self.entries.get(&source) == Some(&target)
            || self.commands.get(&source).is_some_and(|program| program.has_target(target))
    }

    pub(crate) fn command_device_generation(&self) -> Option<u32> { self.device_generation }
    pub(crate) fn command_scopes(&self) -> (&serde_json::Value,Option<&serde_json::Value>) {
        (&self.scope,self.legacy_scope.as_ref())
    }

    /// The caller supplies actual uniquely attributed target edges only after
    /// a successful kernel write. Never infer a command from its selection.
    pub(crate) fn receipt(&self, witnesses: impl IntoIterator<Item=(NativeSource,NativeTarget)>) {
        let mut witnesses = witnesses.into_iter().peekable();
        if witnesses.peek().is_none() || !self.device_current(){return;}
        // Bind write acknowledgement to the same checked config read and
        // foreground proof; unknown/contended state is not a receipt.
        let Ok(mut runtime)=action_runtime().try_lock() else{return;};
        if !self.same_foreground(&runtime) || !self.device_current(){return;}
        let Ok(guard)=game_config_cache().try_lock() else{return;};
        if !guard.verified_current() || guard.readback_generation!=self.generation.3{return;}
        let Some(id)=self.device_id() else{return;};
        let Some(device_generation)=self.device_generation else{return;};
        let now=Instant::now();
        self.retain_receipts(&mut runtime,now);
        for (source,target) in witnesses {
            if target==NativeTarget::Unbound || !self.has_target(source,target){continue;}
            let Some(scope)=self.origin(source) else{continue;};
            runtime.native_write.insert((id.to_owned(),source),NativeWriteReceipt {
                scope:scope.clone(),target,generation:self.generation,device_generation,
                launch:Arc::downgrade(&self.current.launch),proof:Arc::downgrade(&self.current.proof),at:now,
            });
        }
    }
}
/// The two saved scope formats differ intentionally. Bind a legacy slot and
/// a V2 endpoint only through independently produced common device identity,
/// then compare the actual producer generation (not a number from old JSON).
fn same_native_device(v2:&serde_json::Value,legacy:&serde_json::Value)->bool {
    valid_native_endpoint(v2) && valid_sdl_device(legacy)
        && ["backend","id","vendor","product"].iter().all(|key|
            v2.get(*key).is_some_and(|value|legacy.get(*key)==Some(value)))
}
fn compatible_native_sets(a:&serde_json::Value,b:&serde_json::Value)->bool{
    let a=(a.get("set"),a.get("index"));let b=(b.get("set"),b.get("index"));
    // An independently admitted layout-wide group may coexist with an exact
    // selected set. Two distinct selected sets must never be mixed.
    a==(None,None) || b==(None,None) || a==b
}
fn compatible_native_routes(v2:&NativeRoute,legacy:&NativeRoute)->bool{
    v2.generation==legacy.generation && same_publication(&v2.current,&legacy.current)
        && v2.device_generation.is_some() && v2.device_generation==legacy.device_generation
        && v2.scope.get("scope_version").and_then(|v|v.as_u64())==Some(2)
        && legacy.scope.get("scope_version").is_none()
        && v2.legacy_scope.is_none() && legacy.legacy_scope.is_none()
        && v2.scope.get("device").zip(legacy.scope.get("device")).is_some_and(|(a,b)|
            same_native_device(a,b) && a.get("generation").and_then(|v|v.as_u64())==v2.device_generation.map(u64::from))
        && ["account","game","choice","layout_sha256"].iter().all(|key|v2.scope.get(*key)==legacy.scope.get(*key))
        && compatible_native_sets(&v2.scope,&legacy.scope)
}
fn merge_native_sources_exact(v2:&NativeRoute,legacy:&NativeRoute)->NativeRoute {
    let mut combined=v2.clone();
    if !compatible_native_routes(v2,legacy){return combined;}
    // A present V2 entry, including explicit Unbound, shadows legacy only
    // for that source. No invented receipt or group-wide overwrite.
    for (&source,&target) in &legacy.entries {
        if combined.commands.contains_key(&source) { continue; }
        if let std::collections::btree_map::Entry::Vacant(entry)=combined.entries.entry(source){
            entry.insert(target);combined.legacy_sources|=source.bit();
        }
    }
    if combined.legacy_sources!=0{combined.legacy_scope=Some(legacy.scope.clone());}
    combined
}
/// Forget only this endpoint's measured source receipts when the host loses
/// the route or the actual output write. The caller supplies its real id.
fn clear_native_source_receipts(runtime:&mut ActionRuntime,device_id:&str){
    runtime.native_write.retain(|(device,_),_|device!=device_id);
}
// Capability failure is local to those touch sources. Do not clear
// independent trigger, stick, or manual mapping receipts on the same pad.
pub(crate) fn revoke_native_source_receipts_mask(device_id:&str,mask:u32){
    if mask==0{return;}
    if let Some(mut runtime)=ACTION_RUNTIME.get().and_then(|m|m.lock().ok()){
        runtime.native_write.retain(|(device,source),_|device!=device_id || source.bit()&mask==0);
    }
}
pub(crate) fn revoke_native_source_receipts(device_id:&str){
    // Call only outside the host write/foreground locks. Once called,
    // revoke this endpoint synchronously rather than leaving a fresh old bit.
    if let Some(mut runtime)=ACTION_RUNTIME.get().and_then(|m|m.lock().ok()){
        clear_native_source_receipts(&mut runtime,device_id);
    }
}
/// Combine source authorizations, not configurations or action-set receipts.
/// The sole-device legacy selection remains the caller's independent gate.
fn merge_native_sources_admitted(v2:Option<&NativeRoute>,legacy:Option<&NativeRoute>,v2_live:bool,legacy_live:bool)->Option<NativeRoute>{
    match v2{
        Some(_) if !v2_live=>None, // known V2 loss is not legacy permission
        Some(new)=>Some(match legacy.filter(|_|legacy_live){
            Some(old)=>merge_native_sources_exact(new,old),
            None=>new.clone(),
        }),
        None=>legacy.filter(|_|legacy_live).cloned(),
    }.filter(|route|!route.entries.is_empty() || !route.commands.is_empty() || !route.menus.is_empty())
}
pub(crate) fn merge_native_sources(v2:Option<&NativeRoute>,legacy:Option<&NativeRoute>)->Option<NativeRoute>{
    let combined=merge_native_sources_admitted(v2,legacy,
        v2.is_some_and(NativeRoute::still_current),legacy.is_some_and(NativeRoute::still_current))
        .filter(NativeRoute::still_current);
    if let Some(route)=&combined{
        if let Some(mut runtime)=ACTION_RUNTIME.get().and_then(|m|m.try_lock().ok()){
            route.retain_receipts(&mut runtime,Instant::now());
        }
    }else{
        // If both are absent, the host must revoke using its actual endpoint;
        // never clear another independently active device as a side effect.
        for route in v2.into_iter().chain(legacy){
            if let Some(id)=route.device_id(){revoke_native_source_receipts(id);}
        }
    }
    combined
}
/// True only for a fresh, attributable kernel transition on the exact source's
/// original scope, current launch, current config and physical generation.
pub fn native_binding_written(app:AppId,scope:&serde_json::Value,source:NativeSource)->bool {
    if app==0 || active_game_app_id()!=app{return false;}
    let Some(id)=scope.get("device").and_then(|d|d.get("id")).and_then(|v|v.as_str()) else{return false;};
    let Some(device_generation)=crate::pads::action_input_device_generation(id) else{return false;};
    if let Some(g)=scope.get("device").and_then(|d|d.get("generation")).and_then(|v|v.as_u64())
        && u64::from(device_generation)!=g{return false;}
    let Some(runtime)=ACTION_RUNTIME.get().and_then(|m|m.try_lock().ok()) else{return false;};
    let Some(w)=runtime.native_write.get(&(id.to_owned(),source)) else{return false;};
    let now=Instant::now();
    let Some(current)=foreground_current(&runtime,app,now) else{return false;};
    let Some(cache)=GAME_CONTROLLER_CONFIG_CACHE.get().and_then(|m|m.try_lock().ok()) else{return false;};
    if crate::pads::action_input_device_generation(id)!=Some(device_generation){return false;}
    cache.verified_current() && w.matches(&current,scope,cache.readback_generation,device_generation,now)
}
pub(crate) fn native_route(app:AppId,device:Option<&serde_json::Value>,selection:&ScopedActionSet)->Option<NativeRoute>{
    let device=device.filter(|d|valid_sdl_device(d))?;
    if app==0 || matches!(selection,ScopedActionSet::Unavailable){return None;}
    // runtime_action_set_for_device in this poll has refreshed the file cache.
    if !game_config_cache().lock().ok()?.native_groups.contains_key(&app){return None;}
    let current=current_action_publication(app)?;
    let device_generation=crate::pads::action_input_device_generation(device.get("id")?.as_str()?)?;
    let scope=match selection {
        ScopedActionSet::Ready(_,stamp) if same_publication(&stamp.current,&current)=>{
            let index=usize::try_from(stamp.scope.identity.get("index")?.as_u64()?).ok()?;
            let selected_device=stamp.scope.identity.get("device")?;
            if identity_for_current(&current,selected_device,index).as_ref()!=Some(&stamp.scope.identity){return None;}
            if selected_device!=device && (!same_native_device(selected_device,device)
                || selected_device.get("generation").and_then(|v|v.as_u64())!=Some(u64::from(device_generation))){return None;}
            // Derive the old identity from the same actual proof and old
            // sole-device address; require its OWN stored native binding group.
            independently_scoped_identity(&current.proof,device,index)?
        }
        ScopedActionSet::Legacy=>serde_json::json!({"account":current.proof.account,"game":app,
            "choice":current.proof.choice,"layout_sha256":current.proof.digest,"device":device}),
        _=>return None,
    };
    let guard=game_config_cache().lock().ok()?;
    if !guard.verified_current(){return None;}
    let group=guard.native_groups.get(&app)?.iter().find(|g|g.scope==scope)?;
    Some(NativeRoute::new(current,scope,guard.readback_generation,group.entries.clone(),None,Some(device_generation)))
}

/// V2 route applies only to the independently enumerated current native
/// endpoint. It can coexist with other device routes; no global R5/gyro or
/// legacy gate is relaxed. Ambiguous action-set identities are fail-closed.
pub(crate) fn scoped_native_route(app:AppId,device:&serde_json::Value)->Option<NativeRoute>{
    let current=current_action_publication(app)?;
    let mut scope=scoped_native_base(current.launch.key.owner,current.launch.key.login_epoch,app,
        &current.proof.choice,&current.proof.digest,&current.proof.install_dir,device)?;
    let guard=game_config_cache().lock().ok()?;
    if !guard.verified_current(){return None;}
    let selected={
        let mut candidates=current.proof.sets.iter().enumerate().filter_map(|(index,_)|{
            let legacy=independently_scoped_identity(&current.proof,device,index)?;
            let mut candidate=scope.clone();
            candidate["set"]=legacy["set"].clone();candidate["index"]=legacy["index"].clone();
            guard.identities.get(&app).is_some_and(|ids|ids.contains(&candidate)).then_some(candidate)
        });
        let selected=candidates.next();
        if candidates.next().is_some(){return None;}
        selected
    };
    if let Some(candidate)=selected{scope=candidate;}
    let group=guard.native_groups.get(&app).and_then(|groups|groups.iter().find(|g|g.scope==scope));
    let entries=group.map(|g|g.entries.clone()).unwrap_or_default();
    let menus=group.map(|g|g.menus.clone()).unwrap_or_default();
    let commands=group.map(|g|g.commands.clone()).unwrap_or_default();
    let tuning=guard.native_axes.get(&app).and_then(|groups|groups.iter().find(|g|g.scope==scope)).map(|g|g.tuning);
    if entries.is_empty() && commands.is_empty() && tuning.is_none() && menus.is_empty(){return None;}
    let device_generation=u32::try_from(device.get("generation")?.as_u64()?).ok()?;
    let mut route=NativeRoute::new(current,scope,guard.readback_generation,entries,tuning,Some(device_generation));
    route.menus=menus;
    route.commands=commands;
    Some(route)
}
// Denial only. The producer can add/remove an Odin companion or Deck UHID
// proof-generation suffix without opening a new SDL connection. Accept only
// its structured SDL instance/serial and known suffix forms; keep the complete
// hardware token, connection serial, endpoint epoch, vendor and product.
// Never use this comparison for a binding, sample, calibration or permission.
fn gyro_denial_connection_id(id:&str,generation:u64)->Option<(&str,Option<&str>)>{
    let mut parts=id.split('#');
    let connection=parts.next()?;
    let (instance,serial)=connection.strip_prefix("sdl-")?.split_once('-')?;
    let _instance=instance.parse::<u32>().ok()?;
    if u64::from(serial.parse::<u32>().ok()?)!=generation || generation==0{return None;}
    let mut hardware=None;
    let mut lease=false;
    for part in parts{
        if let Some(token)=part.strip_prefix("hw="){
            if hardware.is_some() || token.is_empty() || token.len()>512 || token.len()%2!=0
                || !token.bytes().all(|b|b.is_ascii_hexdigit()){return None;}
            hardware=Some(token);
        }else if part=="ip=odin-0" || part.strip_prefix("ip=odin-uhid-")
            .and_then(|g|g.parse::<u32>().ok()).is_some_and(|g|g!=0){
            if lease{return None;}lease=true;
        }else{return None;}
    }
    Some((connection,hardware))
}

fn same_gyro_denial_device(a:&serde_json::Value,b:&serde_json::Value)->bool{
    if !valid_native_endpoint(a) || !valid_native_endpoint(b){return false;}
    let (Some(a),Some(b))=(a.as_object(),b.as_object()) else{return false;};
    let stable=|k:&str|k!="gyro_source" && k!="id";
    if a.iter().filter(|(k,_)|stable(k)).count()!=b.iter().filter(|(k,_)|stable(k)).count()
        || !a.iter().filter(|(k,_)|stable(k)).all(|(k,v)|b.get(k)==Some(v)){return false;}
    let (Some(aid),Some(bid),Some(generation))=(a.get("id").and_then(|v|v.as_str()),
        b.get("id").and_then(|v|v.as_str()),a.get("generation").and_then(|v|v.as_u64()))
        else{return false;};
    aid==bid || gyro_denial_connection_id(aid,generation)
        .is_some_and(|identity|gyro_denial_connection_id(bid,generation)==Some(identity))
}

// All non-device identity fields remain exact (account/login, game, copy,
// layout, choice and, for a selected programme, set name and index).
fn same_gyro_denial_scope(a:&serde_json::Value,b:&serde_json::Value)->bool{
    let (Some(a),Some(b))=(a.as_object(),b.as_object()) else{return false;};
    a.len()==b.len() && a.iter().filter(|(k,_)|k.as_str()!="device").all(|(k,v)|b.get(k)==Some(v))
        && a.get("device").zip(b.get("device")).is_some_and(|(a,b)|same_gyro_denial_device(a,b))
}

fn previous_gyro_set_source(groups:&[NativeAxisGroup],selected:&serde_json::Value)->bool{
    groups.iter().any(|g|g.scope!=*selected
        && g.scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
        && same_gyro_denial_scope(&g.scope,selected))
}
fn any_gyro_set_for_connection(groups:&[NativeAxisGroup],base:&serde_json::Value)->bool{
    groups.iter().any(|g|g.scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
        && gyro_device_scope(&g.scope).is_some_and(|old|same_gyro_denial_scope(&old,base)))
}
// Reconstruct the *current* exact scope for a known previous gyro set if
// the only changed device identity is the verified lease/source on this same
// SDL connection. The old saved program is not a source of output authority.
// Callers must still explicitly save a current-source row; until then the
// existing previous-source denial returns Off. Never select an old layer,
// another owner/layout/copy, or a conflicting historical set.
pub fn selected_gyro_scope_for_review(base:&serde_json::Value,document:&LayoutDocument,
    sets:&[ActionSetSummary],identities:&[serde_json::Value],groups:&[NativeAxisGroup])->Option<serde_json::Value>{
    if let Some(exact)=selected_gyro_scope(base,document,sets,identities){return Some(exact);}
    let app=u32::try_from(base.get("game")?.as_u64()?).ok()?;
    if !scoped_native_v2(app,base) || gyro_device_scope(base).as_ref()!=Some(base){return None;}
    // UI verifies the groups through NativeAxisGroup::desired before a review;
    // the motion consumer uses only GameConfigCache's verified parsed groups.
    // Do not repeat the whole-group O(n²) validation at motion poll frequency.
    let mut physical=base.clone();
    physical.get_mut("device")?.as_object_mut()?.remove("gyro_source")?;
    let fields=physical.as_object()?;
    let device=physical.get("device")?;
    let mut found=None;
    for old in identities {
        let Some(old_fields)=old.as_object() else{continue;};
        let (Some(name),Some(index),Some(old_device))=(old.get("set").and_then(|v|v.as_str()),
            old.get("index").and_then(|v|v.as_u64()).and_then(|v|usize::try_from(v).ok()),
            old.get("device")) else{continue;};
        if old_fields.len()!=fields.len()+2 || old_device.get("gyro_source").is_some()
            || !fields.iter().filter(|(k,_)|k.as_str()!="device").all(|(k,v)|old_fields.get(k)==Some(v)){
            continue;
        }
        // An exact but ambiguous/invalid selection is not repaired from history.
        if old_device==device{return None;}
        if !same_gyro_denial_device(old_device,device){continue;}
        let candidate=(index,name);
        if found.is_some_and(|existing|existing!=candidate){return None;}
        found=Some(candidate);
    }
    let (index,name)=found?;
    let scope=gyro_scope_for_preset(base,document,sets,index,name)?;
    // Only a previously scoped program, or a separately confirmed exact new
    // row, permits this recovery of the selected set. Never copy its tuning.
    (previous_gyro_set_source(groups,&scope) || groups.iter().any(|g|g.scope==scope)
        || gyro_layers::required(groups,&scope)).then_some(scope)
}
pub fn gyro_scope_needs_exact_set(groups:&[NativeAxisGroup],base:&serde_json::Value)->bool{
    any_gyro_set_for_connection(groups,base)
}
pub fn gyro_source_review_pending(groups:&[NativeAxisGroup],scope:&serde_json::Value)->bool{
    scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
        && previous_gyro_set_source(groups,scope) && !groups.iter().any(|g|g.scope==*scope)
}
fn exact_gyro_set_for_source(groups:&[NativeAxisGroup],base:&serde_json::Value)->bool{
    groups.iter().any(|g|g.scope.get("gyro_set_version").is_some()
        && gyro_device_scope(&g.scope).as_ref()==Some(base))
}
fn scoped_gyro_set_requires_route(groups:&[NativeAxisGroup],base:&serde_json::Value,
    selected:Option<&serde_json::Value>)->bool{
    exact_gyro_set_for_source(groups,base) || match selected {
        Some(scope)=>previous_gyro_set_source(groups,scope) || gyro_layers::required(groups,scope),
        None=>any_gyro_set_for_connection(groups,base),
    }
}
// A missing authenticated publication cannot establish an owner or a set.
// A previously seen programme on the exact stable connection is then only
// a temporary denial; a fresh current publication narrows it to full scope.
fn gyro_set_denial_without_publication(groups:&[NativeAxisGroup],device:Option<&serde_json::Value>)->bool{
    groups.iter().any(|group|group.scope.get("gyro_set_version").is_some()
        && device.is_none_or(|d|group.scope.get("device").is_some_and(|old|same_gyro_denial_device(old,d))))
}

/// Merge only the same exact selected gyro set over the old device-only
/// choice. An unverified set or source with a known per-set program is
/// explicitly Off, not the global AlwaysOn default. No authority to layers.
fn gyro_route_tuning(groups:&[NativeAxisGroup],base:&serde_json::Value,
    selected:Option<&serde_json::Value>)->Option<ScopedAxisTuning>{
    let inherited=groups.iter().find(|g|g.scope==*base).map(|g|g.tuning).unwrap_or_default();
    let same_set_program=exact_gyro_set_for_source(groups,base);
    let scoped=selected.and_then(|scope|groups.iter().find(|g|g.scope==*scope)).map(|g|g.tuning);
    let unconfirmed = match selected {
        None => same_set_program || any_gyro_set_for_connection(groups,base),
        Some(scope) => scoped.is_none() && previous_gyro_set_source(groups,scope),
    };
    if unconfirmed {
        // Use only a fresh denial projection; old gates, tuning, samples and
        // positive rights are deliberately absent. An exact current write
        // (including an explicit Inherit marker) can supersede the denial.
        return Some(ScopedAxisTuning{gyro_mode:GyroBehaviorMode::Off,..Default::default()});
    }
    let mut tuning=scoped.unwrap_or_default();
    if tuning.gyro_mode==GyroBehaviorMode::Inherit {
        tuning.gyro_mode=inherited.gyro_mode;
        tuning.gyro_mouse_response=Default::default();
        tuning.gyro_stick_response=Default::default();
    }
    (same_set_program || tuning.gyro_mode!=GyroBehaviorMode::Inherit || tuning.gyro_gate.is_some()).then_some(tuning)
}
/// An exact independent gyro route may use the same authenticated base-set
/// selection without creating an R5 or native binding lease.
pub(crate) fn scoped_gyro_route(app:AppId,device:&serde_json::Value)->Option<NativeRoute>{
    device.get("gyro_source")?.as_str()?;
    let current=current_action_publication(app)?;
    let base=scoped_native_base(current.launch.key.owner,current.launch.key.login_epoch,app,
        &current.proof.choice,&current.proof.digest,&current.proof.install_dir,device)?;
    let guard=game_config_cache().lock().ok()?;
    if !guard.verified_current(){return None;}
    // Only the verified cache may supply the selected set or its tuning.
    let groups=guard.native_axes.get(&app)?;
    let selected=selected_gyro_scope_for_review(&base,&current.proof.document,&current.proof.sets,
        guard.identities.get(&app).map(Vec::as_slice).unwrap_or_default(),groups);
    if let Some(parent)=selected.as_ref().filter(|p| gyro_layers::required(groups,p)) {
        return gyro_layers::route(current,&base,parent,groups,guard.readback_generation);
    }
    let tuning=gyro_route_tuning(groups,&base,selected.as_ref())?;
    // An exact saved base-set programme can emit aim even without a configured
    // gyro layer. Its positive destination or set-local gate is no more
    // authoritative than a layer until that same device observes this set.
    // Denial and intentionally independent device/legacy tuning stay separate.
    if let Some(parent)=selected.as_ref().filter(|p| gyro_layers::base_requires_observation(groups,p,tuning)) {
        return gyro_layers::base_route(current,&base,parent,tuning,guard.readback_generation);
    }
    Some(NativeRoute::new(current,selected.unwrap_or(base),guard.readback_generation,BTreeMap::new(),Some(tuning),None))
}
/// If the authenticated foreground/endpoint is lost, a new set program must
/// never silently become an all-time legacy route. The old device-only path
/// remains compatible for files that have no such program.
pub(crate) fn has_scoped_gyro_set(app:AppId,device:Option<&serde_json::Value>)->bool {
    if app==0{return false;}
    let current=current_action_publication(app);
    game_config_cache().lock().map_or(true,|g|{
        if g.invalid_gyro_sets.contains(&app){return true;}
        let Some(groups)=g.native_axes.get(&app) else{return false;};
        if let Some((current,device))=current.as_ref().zip(device)
            && let Some(base)=scoped_native_base(current.launch.key.owner,current.launch.key.login_epoch,app,
                &current.proof.choice,&current.proof.digest,&current.proof.install_dir,device)
        {
            let selected=selected_gyro_scope_for_review(&base,&current.proof.document,&current.proof.sets,
                g.identities.get(&app).map(Vec::as_slice).unwrap_or_default(),groups);
            // Current authenticated publication narrows denial to its exact
            // full stable scope, even when the physical source has no IMU
            // proof this frame. A different valid selected set is independent.
            return scoped_gyro_set_requires_route(groups,&base,selected.as_ref());
        }
        // No authenticated publication: uncertainty is not permission to
        // resurrect a prior selected programme as global. Narrow this
        // temporary denial by known physical connection when available; do
        // not infer account, layout, selected set, or any positive tuning.
        gyro_set_denial_without_publication(groups,device)
    })
}


#[test]
fn w52_scoped_gyro_set_modes_and_gate_are_independent_and_inherit_only_exact_device(){
    use crate::pads::gyro::GyroActivation;
    let device=serde_json::json!({"id":"a","backend":"SDL3","vendor":1,"product":2,"generation":7,"epoch":"fixture","gyro_source":"sdl3:7"});
    let base=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),Path::new("fixture-copy"),&device).unwrap();
    let make=|name:&str,index:u64|{let mut s=base.clone();s["gyro_set_version"]=1.into();s["set"]=name.into();s["index"]=index.into();s};
    let a=make("A",0);let b=make("B",1);let c=make("C",2);
    let default=ScopedAxisTuning::default();
    let inherited=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,..default};
    let av=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200}),..default};
    let bv=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsRightStick,gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0100}),..default};
    let mut groups=vec![];
    assert!(NativeAxisGroup::set(42,&mut groups,&base,default,inherited));
    assert!(NativeAxisGroup::set(42,&mut groups,&a,default,av));
    assert!(NativeAxisGroup::set(42,&mut groups,&b,default,bv));
    assert_eq!(gyro_route_tuning(&groups,&base,Some(&a)),Some(av));
    assert_eq!(gyro_route_tuning(&groups,&base,Some(&b)),Some(bv));
    assert_eq!(gyro_route_tuning(&groups,&base,Some(&c)),Some(inherited));
    assert_eq!(gyro_route_tuning(&groups,&base,None).unwrap().gyro_mode,GyroBehaviorMode::Off);
    assert!(!NativeAxisGroup::set(42,&mut groups,&base,inherited,av));
    let bad=ScopedAxisTuning{gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0300}),..av};
    assert!(!NativeAxisGroup::set(42,&mut groups,&a,av,bad));
    let mut other=base.clone();other["device"]["generation"]=8.into();
    assert!(gyro_route_tuning(&groups,&other,None).is_none());
    assert!(NativeAxisGroup::set(42,&mut groups,&a,av,default));
    assert_eq!(gyro_route_tuning(&groups,&base,Some(&a)),Some(inherited));
    assert!(NativeAxisGroup::validate(42,&groups));
}

#[test]
fn w52_gyro_changed_source_is_denial_only_until_exact_reselection(){
    use crate::pads::gyro::GyroActivation;
    let owner=76561197960265729;
    let device=serde_json::json!({"id":"sdl-9-101#ip=odin-uhid-3#hw=3132","backend":"SDL3",
        "vendor":1,"product":2,"generation":101,"epoch":"fixture","gyro_source":"sdl3:3"});
    let base=scoped_native_base(owner,1,42,&BindingChoice::Auto,&"a".repeat(64),
        Path::new("fixture-copy"),&device).unwrap();
    let set=|base:&serde_json::Value,name:&str,index:u64|{
        let mut scope=base.clone();scope["gyro_set_version"]=1.into();scope["set"]=name.into();
        scope["index"]=index.into();scope
    };
    let old=set(&base,"A",0);
    let mut new_base=base.clone();
    new_base["device"]["id"]="sdl-9-101#ip=odin-uhid-4#hw=3132".into();
    new_base["device"]["gyro_source"]="sdl3:4".into();
    let new=set(&new_base,"A",0);
    let mut missing=new_base.clone();
    missing["device"]["id"]="sdl-9-101#hw=3132".into();
    missing["device"].as_object_mut().unwrap().remove("gyro_source");
    let default=ScopedAxisTuning::default();
    let off=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::Off,..default};
    let hold=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,
        gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200}),..default};
    for original in [off,hold]{
        let mut groups=vec![];
        assert!(NativeAxisGroup::set(42,&mut groups,&old,default,original));
        assert_eq!(gyro_route_tuning(&groups,&base,Some(&old)),Some(original));
        assert!(scoped_gyro_set_requires_route(&groups,&missing,None));
        assert!(gyro_set_denial_without_publication(&groups,missing.get("device")));
        assert!(gyro_set_denial_without_publication(&groups,new_base.get("device")));
        let mut different=missing["device"].clone();different["generation"]=102.into();
        assert!(!gyro_set_denial_without_publication(&groups,Some(&different)));
        assert_eq!(gyro_route_tuning(&groups,&new_base,None),Some(off));
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&new)),Some(off));
        assert!(scoped_gyro_set_requires_route(&groups,&new_base,Some(&new)));
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&set(&new_base,"B",1))),None);
        assert!(!scoped_gyro_set_requires_route(&groups,&new_base,Some(&set(&new_base,"B",1))));
        for (field,value) in [
            ("owner",serde_json::json!(owner+1)),("login_epoch",serde_json::json!(2)),
            ("game",serde_json::json!(43)),("layout_sha256",serde_json::json!("b".repeat(64))),
            ("copy_sha256",serde_json::json!("c".repeat(64))),
        ]{
            let mut other=new_base.clone();other[field]=value;
            assert!(gyro_route_tuning(&groups,&other,Some(&set(&other,"A",0))).is_none());
        }
        for (field,value) in [
            ("id",serde_json::json!("sdl-10-101#ip=odin-uhid-4#hw=3132")),
            ("id",serde_json::json!("sdl-9-101#ip=odin-uhid-4#hw=3133")),
            ("generation",serde_json::json!(102)),("epoch",serde_json::json!("next")),
            ("vendor",serde_json::json!(3)),("product",serde_json::json!(4)),
            ("id",serde_json::json!("sdl-9-101#ip=spoof-4#hw=3132")),
        ]{
            let mut other=new_base.clone();other["device"][field]=value;
            assert!(gyro_route_tuning(&groups,&other,Some(&set(&other,"A",0))).is_none());
        }
        // The existing compare/write path can explicitly choose Inherit
        // even if the new scope's desired value was already default.
        let mut inherit_confirmation=groups.clone();
        assert!(NativeAxisGroup::set(42,&mut inherit_confirmation,&new,default,default));
        assert_eq!(gyro_route_tuning(&inherit_confirmation,&new_base,Some(&new)),Some(default));
        assert!(inherit_confirmation.iter().any(|g|g.scope==new && g.tuning==default));
        let never=set(&new_base,"C",2);
        assert!(NativeAxisGroup::set(42,&mut inherit_confirmation,&never,default,default));
        assert!(!inherit_confirmation.iter().any(|g|g.scope==never));
        // A gate edit cannot confirm a changed source. The live review
        // first writes a behavior for the exact source, then edits its gate.
        assert!(gyro_source_review_pending(&groups,&new));
        let before=groups.clone();
        assert!(!NativeAxisGroup::set(42,&mut groups,&new,default,hold));
        assert_eq!(groups,before);
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&new)),Some(off));
        let mouse=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,..default};
        assert!(NativeAxisGroup::set(42,&mut groups,&new,default,mouse));
        assert!(!gyro_source_review_pending(&groups,&new));
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&new)),Some(mouse));
        assert!(NativeAxisGroup::set(42,&mut groups,&new,mouse,hold));
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&new)),Some(hold));
        // An explicitly confirmed Inherit remains an exact-source marker,
        // distinct from a never-selected default; old hold is not copied.
        assert!(NativeAxisGroup::set(42,&mut groups,&new,hold,default));
        assert!(groups.iter().any(|g|g.scope==new && g.tuning==default));
        assert_eq!(gyro_route_tuning(&groups,&new_base,Some(&new)),Some(default));
        assert_eq!(NativeAxisGroup::desired(42,&groups,&old),Some(original));
    }
    assert_eq!(gyro_route_tuning(&[],&new_base,Some(&new)),None);
    assert!(!scoped_gyro_set_requires_route(&[],&missing,None));
    // Independent evdev IMU generation: same exact connection id, new token.
    let mut evdev=base.clone();
    evdev["device"]["gyro_source"]="odin:83".into();
    let groups=vec![NativeAxisGroup{scope:old,tuning:hold}];
    assert_eq!(gyro_route_tuning(&groups,&evdev,Some(&set(&evdev,"A",0))),Some(off));
}

#[test]
fn w35_virtual_menus_legacy_roundtrip_and_invalid_edit_preserves_program(){
    let device=serde_json::json!({"id":"fixture-2","backend":"SDL3","vendor":1,"product":2,"generation":7,"epoch":"fixture"});
    let scope=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),Path::new("fixture-copy"),&device).unwrap();
    let legacy=serde_json::json!({"radial_menu":{"enabled":true,"slots":["Fire","1","A","B"]}});
    assert!(NativeBindingGroup::from_entry(42,&legacy).unwrap().is_empty());
    let mut groups=vec![];
    assert!(NativeBindingGroup::set(42,&mut groups,&scope,NativeSource::LtSoft,Some(NativeTarget::X)));
    let old=serde_json::to_value(&groups).unwrap();
    assert!(old[0].get("menus").is_none());
    let binding=NativeMenuBinding{source:Some(NativeSource::LeftPadTouch),targets:vec![NativeTarget::Unbound,NativeTarget::A,NativeTarget::Lt,NativeTarget::Right]};
    assert!(NativeBindingGroup::set_menu(42,&mut groups,&scope,NativeMenuPage::Radial,Some(binding.clone())));
    let wire=serde_json::to_value(&groups).unwrap();let saved=groups.clone();
    assert_eq!(serde_json::from_value::<Vec<NativeBindingGroup>>(wire.clone()).unwrap(),saved);
    let mut corrupt=wire.clone();corrupt[0]["menus"]["radial"]["targets"][1]="key-from-label".into();
    assert!(NativeBindingGroup::from_entry(42,&serde_json::json!({"native_bindings":corrupt})).is_none());
    assert!(!NativeBindingGroup::set_menu(42,&mut groups,&scope,NativeMenuPage::Touch,Some(binding.clone())));
    assert!(!NativeBindingGroup::set_menu(42,&mut groups,&scope,NativeMenuPage::Radial,Some(NativeMenuBinding{targets:vec![],..binding})));
    assert_eq!(groups,saved);
    assert!(NativeBindingGroup::set_menu(42,&mut groups,&scope,NativeMenuPage::Radial,None));
    assert_eq!(serde_json::to_value(&groups).unwrap(),old);
}

#[test]
fn w29_scoped_gyro_mode_isolated_devices_copy_owner_and_reconnect(){
    let owner=76561197960265729u64;
    let make=|owner,login,copy:&str,id:&str,generation,source:&str|
        scoped_native_base(owner,login,42,&BindingChoice::Auto,&"a".repeat(64),Path::new(copy),
            &serde_json::json!({"id":id,"backend":"SDL3","vendor":7,"product":8,
                "generation":generation,"epoch":"fixture","gyro_source":source})).unwrap();
    let a=make(owner,1,"copy-a","A",7,"sdl3:7");
    let b=make(owner,1,"copy-a","B",8,"sdl3:8");
    let mut groups=vec![];let base=ScopedAxisTuning::default();
    let mouse=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,..base};
    let stick=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsRightStick,..base};
    assert!(NativeAxisGroup::set(42,&mut groups,&a,base,mouse));
    assert!(NativeAxisGroup::set(42,&mut groups,&b,base,stick));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&a),Some(mouse));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&b),Some(stick));
    for unmatched in [make(owner+1,1,"copy-a","A",7,"sdl3:7"),make(owner,2,"copy-a","A",7,"sdl3:7"),
        make(owner,1,"copy-b","A",7,"sdl3:7"),make(owner,1,"copy-a","A",9,"sdl3:9"),
        make(owner,1,"copy-a","A",7,"odin:29")]{
        assert_eq!(NativeAxisGroup::desired(42,&groups,&unmatched),Some(base));
    }
    assert!(!NativeAxisGroup::set(42,&mut groups,&a,base,stick));
    let mut not_imu=a.clone();not_imu["device"].as_object_mut().unwrap().remove("gyro_source");
    assert!(!NativeAxisGroup::set(42,&mut groups,&not_imu,base,mouse));
    let mut action=a.clone();action["set"]="game".into();action["index"]=0.into();
    assert!(!NativeAxisGroup::set(42,&mut groups,&action,base,mouse));
    assert!(NativeAxisGroup::set(42,&mut groups,&a,mouse,base));assert_eq!(groups.len(),1);
    let old=serde_json::json!({"right_stick_gain_pct":125,"right_pad_gain_pct":100,
        "right_stick_invert_y":false,"right_pad_invert_y":true,"dpad_mode":"four_way"});
    let parsed:ScopedAxisTuning=serde_json::from_value(old.clone()).unwrap();
    assert_eq!(parsed.gyro_mode,GyroBehaviorMode::Inherit);
    assert_eq!(serde_json::to_value(parsed).unwrap(),old);
}

#[test]
fn w26_scoped_axes_cas_and_binding_identity_isolate_identical_devices(){
    let device=|id:&str,generation:u32|serde_json::json!({"id":id,"backend":"SDL3","vendor":1,"product":2,"generation":generation,"epoch":"fixture"});
    let owner=76561197960265729u64;
    let make=|login,copy:&str,id:&str,generation|scoped_native_base(owner,login,42,&BindingChoice::Auto,&"a".repeat(64),Path::new(copy),&device(id,generation)).unwrap();
    let a=make(7,"copy-a","sdl-3-7",7);let b=make(7,"copy-a","sdl-4-8",8);
    let replaced=make(7,"copy-a","sdl-3-9",9);let other_copy=make(7,"copy-b","sdl-3-7",7);let other_login=make(8,"copy-a","sdl-3-7",7);
    let mut groups=vec![];let default=ScopedAxisTuning::default();
    let tuned=ScopedAxisTuning{right_stick_gain_pct:175,right_pad_invert_y:true,..default};
    assert!(NativeAxisGroup::set(42,&mut groups,&a,default,tuned));
    let mut restarted=a.clone();restarted["device"]["epoch"]="next-reader".into();
    for scope in [&b,&replaced,&other_copy,&other_login,&restarted]{assert_eq!(NativeAxisGroup::desired(42,&groups,scope),Some(default));}
    assert!(!NativeAxisGroup::set(42,&mut groups,&a,default,default));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&a),Some(tuned));
    assert!(NativeAxisGroup::set(42,&mut groups,&a,tuned,default));assert!(groups.is_empty());
    let mut bindings=vec![];assert!(NativeBindingGroup::set(42,&mut bindings,&a,NativeSource::RightPadUp,Some(NativeTarget::A)));
    assert!(bindings.iter().all(|g|g.scope!=b && g.scope!=replaced));
    let mut malformed=a.clone();malformed["device"]["generation"]=0.into();
    assert!(!NativeBindingGroup::set(42,&mut bindings,&malformed,NativeSource::RightPadUp,Some(NativeTarget::B)));
}

#[test]
fn w28_dpad_mode_old_save_and_scoped_cas(){
    let old=serde_json::json!({"right_stick_gain_pct":125,"right_pad_gain_pct":100,
        "right_stick_invert_y":false,"right_pad_invert_y":true});
    let previous:ScopedAxisTuning=serde_json::from_value(old.clone()).unwrap();
    assert_eq!(previous.dpad_mode,NativeDpadMode::Unchanged);
    assert_eq!(serde_json::to_value(previous).unwrap(),old);
    let device=|generation|serde_json::json!({"id":"sdl-fixture","backend":"SDL3","vendor":1,"product":2,"generation":generation,"epoch":"fixture"});
    let make=|generation|scoped_native_base(76561197960265729,7,42,&BindingChoice::Auto,&"a".repeat(64),
        Path::new("copy-a"),&device(generation)).unwrap();
    let scope=make(1);let other=make(2);
    let mut groups=vec![];
    let default=ScopedAxisTuning::default();
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,default,previous));
    let four=ScopedAxisTuning{dpad_mode:NativeDpadMode::FourWay,..previous};
    let combined=ScopedAxisTuning{dpad_mode:NativeDpadMode::Combined,..four};
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,previous,four));
    assert!(!NativeAxisGroup::set(42,&mut groups,&scope,previous,combined));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&other),Some(default));
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,four,combined));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&scope),Some(combined));
    assert_eq!(serde_json::from_value::<ScopedAxisTuning>(serde_json::to_value(combined).unwrap()).unwrap(),combined);
    let mut invalid=old;invalid["dpad_mode"]="unknown".into();
    assert!(serde_json::from_value::<ScopedAxisTuning>(invalid).is_err());
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,combined,previous));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&scope),Some(previous));
    assert!(!ScopedAxisTuning{dpad_mode:NativeDpadMode::FourWay,..default}.axis_adjusted());
}

pub(crate) enum ScopedActionSet {
    Legacy,
    Unavailable,
    Ready(GameControllerRuntimeConfig, VirtualActionStamp),
}

/// Per-handle R5 lease. A retained timer must not bridge a new launch,
/// configuration generation or selected endpoint/action-set identity.
#[derive(Clone)]
pub(crate) struct VirtualActionScope {
    launch: Weak<StagedActionLaunch>,
    active_epoch: u64,
    config_generation: u64,
    identity: serde_json::Value,
    lease:u64,
}
impl VirtualActionScope {
    fn same_inputs(&self,other:&Self)->bool{
        self.launch.ptr_eq(&other.launch) && self.active_epoch==other.active_epoch
            && self.config_generation==other.config_generation && self.identity==other.identity
    }
}
impl PartialEq for VirtualActionScope {
    fn eq(&self,other:&Self)->bool{self.lease==other.lease && self.same_inputs(other)}
}

pub(crate) struct VirtualActionStamp {
    current: CurrentAction,
    generation: u32,
    pub(crate) scope: VirtualActionScope,
}

struct VirtualActionWrite {
    scope: VirtualActionScope,
    at: Instant,
}

impl VirtualActionStamp {
    fn matches_device_and_config(&self,generation:u32,connection:&str)->bool{
        if generation==0 || generation!=self.generation || self.scope.identity.get("device")
            .and_then(|d|d.get("id")).and_then(|v|v.as_str())!=Some(connection){return false;}
        let guard=game_config_cache().lock().unwrap_or_else(|e|e.into_inner());
        guard.verified_current() && guard.readback_generation==self.scope.config_generation
            && guard.identities.get(&self.current.proof.app).is_some_and(|ids|ids.contains(&self.scope.identity))
    }

    fn publication_current(&self,runtime:&ActionRuntime,now:Instant)->bool{
        foreground_current(runtime,self.current.proof.app,now)
            .is_some_and(|next|same_publication(&next,&self.current))
            && runtime.foreground.as_ref().and_then(|fg|fg.sdl_ready.get(&self.generation))
                .is_some_and(|ready|ready.scope==self.scope && fresh(ready.at,now,SDL_READY_MAX_AGE))
    }

    pub(crate) fn still_current(&self,generation:u32,connection:&str)->bool{
        self.matches_device_and_config(generation,connection)
            && self.publication_current(&action_runtime().lock().unwrap_or_else(|e|e.into_inner()),Instant::now())
    }

    /// Report only an actual scoped R5 kernel emission, not native game consumption.
    pub(crate) fn record_kernel_write(&self,generation:u32,connection:&str){
        if !self.matches_device_and_config(generation,connection){return;}
        let mut runtime=action_runtime().lock().unwrap_or_else(|e|e.into_inner());
        let now=Instant::now();
        if self.publication_current(&runtime,now){
            runtime.virtual_write.insert(generation,VirtualActionWrite{scope:self.scope.clone(),at:now});
        }
    }
}

fn valid_sdl_device(device:&serde_json::Value)->bool{
    device.get("backend").and_then(serde_json::Value::as_str)==Some("SDL3")
        && device.get("id").and_then(serde_json::Value::as_str).is_some_and(|id|!id.is_empty())
        && device.get("slot").and_then(serde_json::Value::as_u64).is_some_and(|slot|slot<4)
        && device.get("vendor").and_then(serde_json::Value::as_u64).is_some()
        && device.get("product").and_then(serde_json::Value::as_u64).is_some()
        // Transport label may legitimately be Unknown; the independently
        // produced connection instance + sole slot are the identity proof.
        && device.get("transport").and_then(serde_json::Value::as_str).is_some_and(|t|!t.is_empty())
}
fn selected_r5_identity(current:&CurrentAction,identities:&[serde_json::Value],generation:u32,
    sole_device:Option<&serde_json::Value>,native_device:Option<&serde_json::Value>)->Option<(usize,serde_json::Value)>{
    if generation==0{return None;}
    let choose=|device:&serde_json::Value|{
        let mut matches=current.proof.sets.iter().enumerate().filter_map(|(index,_)|{
            let identity=identity_for_current(current,device,index)?;
            identities.contains(&identity).then_some((index,identity))
        });
        let selected=matches.next();
        if matches.next().is_some(){return None;}
        Some(selected)
    };
    if let Some(device)=native_device {
        if !valid_native_endpoint(device) || device.get("generation").and_then(|v|v.as_u64())!=Some(u64::from(generation)){
            return None;
        }
        if let Some(exact)=choose(device)?{return Some(exact);}
    }
    // An old slot/transport identity can only come from the original
    // sole-device gate, never from sorting or choosing among multiple pads.
    choose(sole_device.filter(|d|valid_sdl_device(d))?)?
}

pub(crate) fn runtime_action_set_for_device(app:AppId,generation:u32,sole_device:Option<&serde_json::Value>,
    native_device:Option<&serde_json::Value>)->ScopedActionSet{
    if app==0 {retire_scoped_r5_device(generation);return ScopedActionSet::Legacy;}
    let identities={
        let path=game_controller_config_path();
        let mut guard=game_config_cache().lock().unwrap_or_else(|e|e.into_inner());
        guard.refresh_if_stale(&path,false);
        if guard.verified_current() || guard.missing_current() {
            Ok(guard.scoped_games.contains(&app).then(||guard.identities.get(&app).cloned().unwrap_or_default()))
        } else {
            Err(())
        }
    };
    let Ok(identities)=identities else{retire_scoped_r5_device(generation);return ScopedActionSet::Unavailable;};
    let Some(identities)=identities else{retire_scoped_r5_device(generation);return ScopedActionSet::Legacy;};
    let result=(||{
        let current=current_action_publication(app)?;
        let (index,identity)=selected_r5_identity(&current,&identities,generation,sole_device,native_device)?;
        let (config,config_generation)=active_game_controller_config_scoped(&current,&identity,index)?;
        let scope=VirtualActionScope{launch:Arc::downgrade(&current.launch),active_epoch:current.active_epoch,
            config_generation,identity,lease:0};
        let mut stamp=VirtualActionStamp{current,generation,scope};
        // Handoff to this SDL R5 consumer only, not an emitted or received event.
        if !note_sdl_ready(&mut stamp,sole_device.is_some()){return None;}
        Some((config,stamp))
    })();
    match result{
        Some((config,stamp))=>ScopedActionSet::Ready(config,stamp),
        None=>{retire_scoped_r5_device(generation);ScopedActionSet::Unavailable}
    }
}

/// Look up per-game controller runtime overrides for the currently active game, if any.
pub fn active_game_controller_config() -> Option<GameControllerRuntimeConfig> {
    let app_id = active_game_app_id();
    game_controller_config(app_id)
}


#[cfg(test)]
mod w25_native_scope_tests {
    use super::*;

    #[test]
    fn w52_stick_only_override_preserves_legacy_inheritance() {
        let legacy: GameControllerRuntimeConfig = serde_json::from_str(r#"{"stick_deadzone_pct":20}"#).unwrap();
        assert_eq!(legacy.effective_stick_deadzone(false), Some(0.20));
        assert_eq!(legacy.effective_stick_deadzone(true), None);
        let sparse: GameControllerRuntimeConfig = serde_json::from_str(r#"{"stick_deadzone_override_pct":10}"#).unwrap();
        assert_eq!(sparse.effective_stick_deadzone(true), Some(0.10));
        assert_eq!(sparse.effective_stick_deadzone(false), Some(0.10));
        assert_eq!(sparse.trigger_curve, GameControllerRuntimeConfig::default().trigger_curve);
        let bad: GameControllerRuntimeConfig = serde_json::from_str(r#"{"stick_deadzone_override_pct":51}"#).unwrap();
        assert_eq!(bad.effective_stick_deadzone(true), None);
        assert_eq!(bad.effective_stick_deadzone(false), None);
    }

    #[test]
    fn source_slot_roundtrip_clear_without_crossing_device_or_layout() {
        let scope=serde_json::json!({"account":7,"game":42,"choice":BindingChoice::Auto,"layout_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"a","slot":0,"transport":"Wired","vendor":1,"product":2}});
        let mut other=scope.clone();other["device"]["id"]="b".into();
        let mut groups=Vec::new();
        for source in NativeSource::ROWS {assert!(NativeBindingGroup::set(42,&mut groups,&scope,source,Some(NativeTarget::A)));}
        assert!(NativeBindingGroup::set(42,&mut groups,&other,NativeSource::LeftPadTouch,Some(NativeTarget::Rt)));
        let raw=serde_json::to_vec(&groups).unwrap();let mut copy:Vec<NativeBindingGroup>=serde_json::from_slice(&raw).unwrap();assert_eq!(copy,groups);
        assert!(NativeBindingGroup::set(42,&mut copy,&scope,NativeSource::LeftPadTouch,None));
        assert_eq!(copy[0].entries.len(),19);
        assert_eq!(copy[1].entries[&NativeSource::LeftPadTouch],NativeTarget::Rt);
        assert!(!NativeBindingGroup::validate(99,&copy));
        let mut dup=copy.clone();dup.push(copy[0].clone());assert!(!NativeBindingGroup::validate(42,&dup));
        assert!(NativeBindingGroup::from_entry(42,&serde_json::json!({"active_action_set":0})).unwrap().is_empty());
        assert!(NativeBindingGroup::from_entry(42,&serde_json::json!({"native_bindings":false})).is_none());
        for t in NativeTarget::CHOICES {assert_eq!(t.mask(),paddle_action_button_mask(t.label()));}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w17_cold_sources_distinguish_cap_corruption_and_known_absence() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let absent = root.join("absent");
        assert!(matches!(cold_mapping(&absent,1),ColdRead::Absent));
        let mappings = root.join("mapping");
        std::fs::create_dir(&mappings).unwrap();
        let chosen = mappings.join("selected.vdf");
        std::fs::write(&chosen, b"malformed {").unwrap();
        assert!(matches!(cold_mapping(&mappings,1),ColdRead::Incomplete));
        std::fs::write(&chosen,SAMPLE_VDF).unwrap();
        assert!(matches!(cold_mapping(&mappings,1),ColdRead::Present(_)));
        for index in 0..256 {
            std::fs::write(mappings.join(format!("item-{index:03}.txt")),b"").unwrap();
        }
        assert!(matches!(cold_mapping(&mappings,1),ColdRead::Incomplete));
    }

    #[test]
    fn w17_cold_workshop_never_treats_unknown_remote_or_corruption_as_absence() {
        let sandbox=tempfile::tempdir().unwrap();
        let root=sandbox.path();
        let app_dir=player_config_dir(root,10,42);
        std::fs::create_dir_all(&app_dir).unwrap();
        assert!(matches!(cold_workshop(root,10,42),ColdRead::Absent));
        let sets=app_dir.parent().unwrap().join("configset_45e-fixture.vdf");
        std::fs::write(&sets,b"corrupt {").unwrap();
        assert!(matches!(cold_workshop(root,10,42),ColdRead::Incomplete));
        std::fs::write(&sets,r#""controller_config" { "42" { "workshop" "123" } }"#).unwrap();
        assert_eq!(cold_workshop(root,10,42),ColdRead::Present(vec![123]));
        assert_eq!(cold_workshop(root,10,43),ColdRead::Absent);
        assert_eq!(cold_workshop(root,11,42),ColdRead::Absent);
    }

    #[test]
    fn w12_layout_digest_matches_existing_sha256() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn w12_independent_scope_rejects_other_account_device_layout_and_layer() {
        let document = LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_, sets) = parse_vdf_summary(&document.write());
        let mut proof = ActionProof {
            gyro_layers: OnceLock::new(),
            app: 42, account: 10, revision: 2,
            choice: BindingChoice::Auto, digest: layout_sha256(&document), document, sets,
            steam_root: PathBuf::new(), install_dir: PathBuf::new(),
        };
        let device = serde_json::json!({"id":"one","slot":0});
        let saved = independently_scoped_identity(&proof, &device, 0).unwrap();
        assert_ne!(independently_scoped_identity(&proof, &serde_json::json!({"id":"two","slot":0}), 0).unwrap(), saved);
        proof.account = 11;
        assert_ne!(independently_scoped_identity(&proof, &device, 0).unwrap(), saved);
        proof.account = 10;
        proof.digest = "changed".into();
        assert_ne!(independently_scoped_identity(&proof, &device, 0).unwrap(), saved);
        let layer = proof.sets.iter().position(|set|set.is_layer).unwrap();
        assert!(independently_scoped_identity(&proof, &device, layer).is_none());
        let duplicate = proof.sets[0].clone();
        proof.sets.push(duplicate);
        assert!(independently_scoped_identity(&proof, &device, 0).is_none());
    }

    fn inspect_ticket_fixture(login:u64, request:u64) -> InspectionTicket {
        InspectionTicket { owner: 76561197960265738, login, request, app:42,
            steam_root: PathBuf::from("fixture-steam"), install_dir:PathBuf::from("fixture-volume-a"),
            revision:5, choice:BindingChoice::Workshop(77), preferences:9 }
    }
    fn inspect_doc_for(book:&InspectionBook, ticket:&InspectionTicket) -> Option<LayoutDocument> {
        book.read(&ticket.choice,&ticket.steam_root,ticket.owner,ticket.login,ticket.app,
            &ticket.install_dir,ticket.revision,ticket.preferences)
    }
    #[test]
    fn w18_inspection_ticket_same_owner_relogin_and_late_worker() {
        let mut book=InspectionBook::default();
        let old=inspect_ticket_fixture(10,1);
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        assert!(book.register(old.clone()));
        assert!(book.finish(&old,Some(doc.clone())));
        assert_eq!(inspect_doc_for(&book,&old),Some(doc.clone()));
        let new_scope=inspect_ticket_fixture(11,1);
        assert!(inspect_doc_for(&book,&new_scope).is_none());
        book.retire(old.owner,old.login);
        assert!(inspect_doc_for(&book,&old).is_none() && !book.current(&old));
        assert!(book.register(new_scope.clone()) && !book.register(old.clone()));
        assert!(book.finish(&new_scope,Some(doc.clone())));
        assert!(!book.finish(&old,None)); // old failure must not clear successor
        book.retire(old.owner,old.login);
        assert!(book.current(&new_scope));
        assert_eq!(inspect_doc_for(&book,&new_scope),Some(doc.clone()));
        assert!(!book.finish(&new_scope,None)); // duplicate terminal
        book.retire(old.owner+1,new_scope.login); // wrong owner at current epoch
        assert_eq!(inspect_doc_for(&book,&new_scope),Some(doc));
    }
    #[test]
    fn w18_inspection_ticket_exact_root_copy_selection_and_digest() {
        let mut book=InspectionBook::default();
        let a=inspect_ticket_fixture(10,1);
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        assert!(book.register(a.clone()));
        assert!(book.finish(&a,Some(doc.clone())));
        for wrong in [
            InspectionTicket { owner:a.owner+1,..a.clone() },
            InspectionTicket {login:0,..a.clone()},
            InspectionTicket {app:43,..a.clone()},
            InspectionTicket {steam_root:"fixture-other-root".into(),..a.clone()},
            InspectionTicket {install_dir:"fixture-volume-b".into(),..a.clone()},
            InspectionTicket {revision:6,..a.clone()},
            InspectionTicket {preferences:10,..a.clone()},
            InspectionTicket {choice:BindingChoice::Auto,..a.clone()},
        ] { assert!(inspect_doc_for(&book,&wrong).is_none()); }
        let b=InspectionTicket { request:2, install_dir:"fixture-volume-b".into(), ..a.clone() };
        assert!(book.register(b.clone()));
        assert!(inspect_doc_for(&book,&a).is_none() && inspect_doc_for(&book,&b).is_none());
        assert!(!book.finish(&a,Some(doc.clone())) && !book.register(a.clone()));
        assert!(book.finish(&b,Some(doc.clone())));
        assert_eq!(inspect_doc_for(&book,&b),Some(doc));
        book.document.as_mut().unwrap().digest="wrong".into();
        assert!(inspect_doc_for(&book,&b).is_none());
    }


    #[test]
    fn w33_display_document_preserves_complex_tree_and_canonical_identity() {
        let input = SAMPLE_VDF.replacen(
            "\"version\"",
            "\"vendor_unknown\" { \"keep\" \"one\" \"keep\" \"two\" }\n    \"version\"",
            1,
        );
        let original = LayoutDocument::parse(&input).unwrap();
        let canonical = original.write();
        let (document, sets, digest) = selected_display_document(original);
        assert_eq!(document.write(), canonical);
        assert!(canonical.contains("\"vendor_unknown\""));
        let retained: Vec<_> = document.mappings().obj("vendor_unknown").unwrap()
            .iter().map(|(key, value)| (key, value.as_str().unwrap())).collect();
        assert_eq!(retained, vec![("keep", "one"), ("keep", "two")]);
        assert_eq!(sets, parse_vdf_summary(&canonical).1);
        assert_eq!(sets.iter().map(|set| set.name.as_str()).collect::<Vec<_>>(), vec!["InGame", "Menu", "Aim"]);
        assert_eq!(sets[0].bindings.len(), 2);
        assert!(sets[2].is_layer);
        assert_eq!(digest, sha256_hex(canonical.as_bytes()));
    }

    #[test]
    fn w33_display_inspection_snapshot_is_scope_exact_and_detached() {
        let mut book = InspectionBook::default();
        let a = inspect_ticket_fixture(10, 1);
        let document = LayoutDocument::parse(SAMPLE_VDF).unwrap();
        assert!(book.register(a.clone()));
        let read = |book: &InspectionBook, ticket: &InspectionTicket| {
            book.scoped_document(&ticket.choice, &ticket.steam_root, ticket.owner, ticket.login,
                ticket.app, &ticket.install_dir, ticket.revision, ticket.preferences)
                .map(InspectedDocument::display)
        };
        assert!(read(&book, &a).is_none());
        assert!(book.finish(&a, Some(document.clone())));
        let (mut owned, mut sets, mut digest) = read(&book, &a).unwrap();
        owned.set_title("detached draft");
        sets.clear();
        digest.clear();
        assert_eq!(read(&book, &a), Some(selected_display_document(document.clone())));
        for wrong in [
            InspectionTicket { owner: a.owner + 1, ..a.clone() },
            InspectionTicket { login: a.login + 1, ..a.clone() },
            InspectionTicket { app: a.app + 1, ..a.clone() },
            InspectionTicket { steam_root: "other-root".into(), ..a.clone() },
            InspectionTicket { install_dir: "another-copy".into(), ..a.clone() },
            InspectionTicket { choice: BindingChoice::Workshop(78), ..a.clone() },
            InspectionTicket { revision: a.revision + 1, ..a.clone() },
            InspectionTicket { preferences: a.preferences + 1, ..a.clone() },
        ] {
            assert!(read(&book, &wrong).is_none());
        }
        let b = InspectionTicket { request: a.request + 1, ..a.clone() };
        assert!(book.register(b.clone()));
        assert!(read(&book, &a).is_none() && read(&book, &b).is_none());
        assert!(!book.finish(&a, Some(document.clone())));
        assert!(book.finish(&b, Some(document)));
        assert!(book.display_session_not_retired(b.owner, b.login));
        assert!(!book.display_session_not_retired(b.owner + 1, b.login));
        book.retire(b.owner, b.login);
        assert!(!book.display_session_not_retired(b.owner, b.login));
        assert!(read(&book, &b).is_none());
    }

    #[test]
    fn w51_auto_inspected_generic_default_is_current_app_browse_only() {
        let generic = LayoutDocument::parse(&SAMPLE_VDF.replace("controller_xboxone", "controller_generic")).unwrap();
        assert_eq!(generic.mappings().str("controller_type"), Some("controller_generic"));
        let a = InspectionTicket { choice: BindingChoice::Auto, ..inspect_ticket_fixture(10,1) };
        let report = InputConfigReport { app_id:a.app, active_choice:BindingChoice::Auto,
            active_source:"Official Workshop #77".into(), active_workshop_id:Some(77),
            document:Some(generic.clone()), ..Default::default() };
        let officials = [(0,77,"controller_generic".to_owned())];
        assert!(auto_default_candidate(&report,&officials,a.app).is_some());
        assert!(auto_default_candidate(&report,&officials,a.app+1).is_none());
        assert!(auto_default_candidate(&report,&[(0,77,"controller_xboxone".to_owned())],a.app).is_none());
        assert!(auto_default_candidate(&report,&[(0,77,"controller_generic".to_owned()),(1,78,"controller_xboxone".to_owned())],a.app).is_none());
        let mut book = InspectionBook::default();
        assert!(book.register(a.clone()));
        assert!(book.finish(&a,Some(generic.clone())));
        assert!(book.scoped_document(&a.choice,&a.steam_root,a.owner,a.login,a.app,
            &a.install_dir,a.revision,a.preferences).is_some());
        assert!(inspect_doc_for(&book,&a).is_none());
        let b = InspectionTicket { request:a.request+1,..a.clone() };
        assert!(book.register(b));
        assert!(book.scoped_document(&a.choice,&a.steam_root,a.owner,a.login,a.app,
            &a.install_dir,a.revision,a.preferences).is_none());
    }

    #[test]
    fn w33_display_current_proof_rejects_scope_and_same_app_replacement() {
        let a = w30_merge_fixture_current("fixture-volume-a", 1);
        let b = w30_merge_fixture_current("fixture-volume-a", 2);
        let owner = a.launch.key.owner;
        let root = Path::new("fixture-steam");
        let copy = Path::new("fixture-volume-a");
        let choice = BindingChoice::Auto;
        assert!(display_publication_matches(&a, &choice, root, owner, 1, 42, copy, 5));
        assert!(!display_publication_matches(&a, &choice, root, owner + 1, 1, 42, copy, 5));
        assert!(!display_publication_matches(&a, &choice, root, owner, 2, 42, copy, 5));
        assert!(!display_publication_matches(&a, &choice, root, owner, 1, 43, copy, 5));
        assert!(!display_publication_matches(&a, &choice, root, owner, 1, 42, Path::new("other-copy"), 5));
        assert!(!display_publication_matches(&a, &choice, root, owner, 1, 42, copy, 6));
        assert!(!display_publication_matches(&a, &BindingChoice::Workshop(9), root, owner, 1, 42, copy, 5));
        assert!(display_publication_matches(&b, &choice, root, owner, 1, 42, copy, 5));
        assert!(!same_publication(&a, &b));
        assert!(same_publication(&a, &a.clone()));
    }

    #[test]
    fn w33_display_auto_obeys_precedence_and_distinguishes_absence() {
        let doc = LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let not_workshop = || -> ColdRead<Vec<u64>> { panic!("higher-priority local source stopped Workshop lookup") };
        let not_game = || -> ColdRead<LayoutDocument> { panic!("higher-priority unresolved source stopped game lookup") };
        assert_eq!(cold_auto_document(ColdRead::Present(doc.clone()), not_workshop, not_game),
            Ok(Some(doc.clone())));
        assert!(cold_auto_document(ColdRead::Incomplete, not_workshop, not_game).is_err());
        assert!(cold_auto_document(ColdRead::Absent, || ColdRead::Present(vec![77]), not_game).is_err());
        assert!(cold_auto_document(ColdRead::Absent, || ColdRead::Incomplete, not_game).is_err());
        assert_eq!(cold_auto_document(ColdRead::Absent, || ColdRead::Absent, || ColdRead::Present(doc.clone())),
            Ok(Some(doc)));
        assert_eq!(cold_auto_document(ColdRead::Absent, || ColdRead::Absent, || ColdRead::Absent), Ok(None));
        assert!(cold_auto_document(ColdRead::Absent, || ColdRead::Absent, || ColdRead::Incomplete).is_err());
    }

    #[test]
    fn w33_display_explicit_absent_errors_and_builtin_are_separate() {
        use std::io::ErrorKind;
        assert!(display_explicit_read(Err(ErrorKind::NotFound.into())).unwrap().is_none());
        assert!(display_explicit_read(Err(ErrorKind::PermissionDenied.into())).is_err());
        assert!(display_explicit_read(Err(ErrorKind::InvalidData.into())).is_err());
        let builtin = BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Gamepad));
        let source = display_explicit_read(read_explicit_layout(&builtin, Path::new(""), 10, 42))
            .unwrap().unwrap();
        assert!(source.path.is_none());
        assert!(LayoutDocument::parse(&source.text).is_ok());
    }

    #[test]
    fn w33_display_rejects_unknown_owner_login_or_game_before_source_access() {
        let never_read = BindingChoice::LocalFile("not-a-user-path".into());
        let path = Path::new("unused");
        let owner = inspect_ticket_fixture(10, 1).owner;
        for (owner, login, app) in [(0, 10, 42), (owner, 0, 42), (owner, 10, 0)] {
            assert!(ActionSetSummary::selected_display_scoped(&never_read, path, owner, login, app, path).is_err());
        }
    }

    #[test]
    fn w14_action_launch_key_rejects_same_app_restart_login_owner_or_instance_change(){
        let a=ActionLaunchKey::new(76561197960265738,7,42,"fixture-token-a",11).unwrap();
        assert!(ActionLaunchKey::new(a.owner,0,42,"fixture-token-a",11).is_none());
        assert!(ActionLaunchKey::new(a.owner,7,42,"",11).is_none());
        assert!(ActionLaunchKey::new(a.owner,7,42,"fixture-token-a",0).is_none());
        assert!(a!=ActionLaunchKey::new(a.owner,7,42,"fixture-token-b",11).unwrap());
        assert!(a!=ActionLaunchKey::new(a.owner,8,42,"fixture-token-a",11).unwrap());
        assert!(a!=ActionLaunchKey::new(a.owner+1,7,42,"fixture-token-a",11).unwrap());
        assert!(a!=ActionLaunchKey::new(a.owner,7,42,"fixture-token-a",12).unwrap());
        assert_ne!(a.token_hash,"fixture-token-a");
    }

    fn w30_merge_fixture_current(copy:&str,instance:u64)->CurrentAction{
        let document=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_,sets)=parse_vdf_summary(&document.write());
        let proof=Arc::new(ActionProof{gyro_layers:OnceLock::new(),app:42,account:10,revision:5,choice:BindingChoice::Auto,
            digest:layout_sha256(&document),document,sets,steam_root:PathBuf::from("fixture-steam"),install_dir:PathBuf::from(copy)});
        let launch=Arc::new(StagedActionLaunch{
            key:ActionLaunchKey::new(76561197960265738,1,42,"fixture-token",instance).unwrap(),
            proof:Arc::downgrade(&proof),live:AtomicBool::new(true),layout_ack:AtomicBool::new(false),
            observation_floor:Mutex::new(Instant::now()),
        });
        CurrentAction{launch,proof,active_epoch:9}
    }
    fn w30_merge_fixture_routes(current:CurrentAction,device_id:&str,device_generation:u32)->(NativeRoute,NativeRoute){
        use NativeSource as S;use NativeTarget as T;
        let native=serde_json::json!({"backend":"SDL3","id":device_id,"vendor":1,"product":2,
            "generation":device_generation,"epoch":"fixture-reader"});
        let old=serde_json::json!({"backend":"SDL3","id":device_id,"vendor":1,"product":2,"slot":0,"transport":"Usb"});
        let scope=scoped_native_base(current.launch.key.owner,current.launch.key.login_epoch,42,
            &current.proof.choice,&current.proof.digest,&current.proof.install_dir,&native).unwrap();
        let legacy=serde_json::json!({"account":current.proof.account,"game":42,"choice":current.proof.choice,
            "layout_sha256":current.proof.digest,"device":old});
        (NativeRoute::new(current.clone(),scope,11,BTreeMap::from([
            (S::RightPadUp,T::Unbound),(S::RightStickClick,T::Y)]),None,Some(device_generation)),
         NativeRoute::new(current,legacy,11,BTreeMap::from([
            (S::LeftPadUp,T::A),(S::RightPadUp,T::B),(S::RightStickClick,T::X)]),None,Some(device_generation)))
    }

    #[test]
    fn w30_native_merge_right_edit_left_legacy_and_explicit_unbound(){
        use NativeSource as S;use NativeTarget as T;
        let (v2,legacy)=w30_merge_fixture_routes(w30_merge_fixture_current("fixture-volume-a",1),"one",7);
        assert!(compatible_native_routes(&v2,&legacy));
        let route=merge_native_sources_admitted(Some(&v2),Some(&legacy),true,true).unwrap();
        assert_eq!(route.entries,BTreeMap::from([(S::LeftPadUp,T::A),(S::RightPadUp,T::Unbound),(S::RightStickClick,T::Y)]));
        assert_eq!(route.origin(S::LeftPadUp),Some(&legacy.scope));
        assert_eq!(route.origin(S::RightPadUp),Some(&v2.scope));
        assert_eq!(route.origin(S::RightStickClick),Some(&v2.scope));
        assert_eq!(route.origin(S::LeftStickTouch),None);
        // A layout-wide V2 edit can coexist with an independently admitted
        // exact old set, but two differing selected sets cannot.
        let mut old_set=legacy.clone();
        old_set.scope["set"]="InGame".into();old_set.scope["index"]=0.into();
        assert!(compatible_native_routes(&v2,&old_set));
        let mut new_set=v2.clone();new_set.scope["set"]="Menu".into();new_set.scope["index"]=1.into();
        assert!(!compatible_native_routes(&new_set,&old_set));
        let only_v2=merge_native_sources_admitted(Some(&v2),None,true,false).unwrap();
        assert_eq!(only_v2.entries,v2.entries); // second device never inherits the sole legacy lease
        assert_eq!(merge_native_sources_admitted(None,Some(&legacy),false,true).unwrap().entries,legacy.entries);
        assert!(merge_native_sources_admitted(Some(&v2),Some(&legacy),false,true).is_none());
        assert!(merge_native_sources_admitted(None,Some(&legacy),false,false).is_none());
        assert_eq!(merge_native_sources_admitted(Some(&v2),Some(&legacy),true,false).unwrap().entries,v2.entries);
    }

    #[test]
    fn w30_native_merge_rejects_device_reconnect_copy_revision_and_generation(){
        use NativeSource as S;
        let current=w30_merge_fixture_current("fixture-volume-a",1);
        let (v2,legacy)=w30_merge_fixture_routes(current.clone(),"one",7);
        let (_,other_device)=w30_merge_fixture_routes(current.clone(),"two",8);
        let (_,replug)=w30_merge_fixture_routes(current.clone(),"one",8);
        let (_,other_copy)=w30_merge_fixture_routes(w30_merge_fixture_current("fixture-volume-b",2),"one",7);
        let mut stale=legacy.clone();stale.generation.3+=1;
        let mut old_layout=legacy.clone();old_layout.scope["layout_sha256"]="c".repeat(64).into();
        let mut other_vendor=legacy.clone();other_vendor.scope["device"]["vendor"]=9.into();
        for old in [&other_device,&replug,&other_copy,&stale,&old_layout,&other_vendor]{
            assert!(!compatible_native_routes(&v2,old));
            let route=merge_native_sources_exact(&v2,old);
            assert!(!route.entries.contains_key(&S::LeftPadUp));
            assert_eq!(route.entries,v2.entries);
        }
    }

    fn w30_source_receipt(route:&NativeRoute,source:NativeSource,now:Instant)->NativeWriteReceipt{
        NativeWriteReceipt{scope:route.origin(source).unwrap().clone(),target:route.entries[&source],
            generation:route.generation,device_generation:route.device_generation.unwrap(),
            launch:Arc::downgrade(&route.current.launch),proof:Arc::downgrade(&route.current.proof),at:now}
    }

    #[test]
    fn w52_native_command_bank_is_v2_scoped_and_shadows_only_its_own_legacy_source() {
        use NativeSource as S;use NativeTarget as T;
        let (mut v2,legacy)=w30_merge_fixture_routes(w30_merge_fixture_current("fixture-volume-a",1),"one",7);
        let program=NativeCommandProgram{commands:vec![NativeCommand{id:1,target:T::A,
            activator:NativeActivator::LongPress{hold_ms:300},subcommands:vec![T::Y]}]};
        let mut groups=vec![];
        assert!(NativeBindingGroup::set(42,&mut groups,&v2.scope,S::RightPadUp,Some(T::X)));
        let old_json=serde_json::to_value(&groups).unwrap();
        assert!(old_json[0].get("commands").is_none());
        let old:Vec<NativeBindingGroup>=serde_json::from_value(old_json).unwrap();
        assert_eq!(old,groups);
        assert!(NativeBindingGroup::set_commands(42,&mut groups,&v2.scope,S::RightPadUp,
            NativeCommandEdit::Program(program.clone())));
        assert!(groups[0].entries.get(&S::RightPadUp).is_none());
        assert_eq!(groups[0].commands.get(&S::RightPadUp),Some(&program));
        let saved=groups.clone();
        assert!(!NativeBindingGroup::set(42,&mut groups,&v2.scope,S::RightPadUp,Some(T::B)));
        assert!(!NativeBindingGroup::set_commands(42,&mut groups,&legacy.scope,S::LeftPadUp,
            NativeCommandEdit::Program(program.clone())));
        assert_eq!(groups,saved);
        let raw=serde_json::to_value(&groups).unwrap();
        assert_eq!(serde_json::from_value::<Vec<NativeBindingGroup>>(raw).unwrap(),groups);
        v2.entries.remove(&S::RightPadUp);
        v2.commands=groups[0].commands.clone();
        let merged=merge_native_sources_exact(&v2,&legacy);
        assert!(!merged.entries.contains_key(&S::RightPadUp));
        assert!(merged.has_target(S::RightPadUp,T::Y));
        assert!(!merged.has_target(S::RightPadUp,T::X));
        assert_eq!(merged.origin(S::RightPadUp),Some(&v2.scope));
        assert_eq!(merged.entries.get(&S::LeftPadUp),Some(&T::A));
        let now=Instant::now();
        let receipt=|target|NativeWriteReceipt{scope:v2.scope.clone(),target,generation:v2.generation,
            device_generation:v2.device_generation.unwrap(),launch:Arc::downgrade(&v2.current.launch),
            proof:Arc::downgrade(&v2.current.proof),at:now};
        let mut runtime=ActionRuntime::default();
        runtime.native_write.insert(("one".into(),S::RightPadUp),receipt(T::Y));
        merged.retain_receipts(&mut runtime,now);
        assert!(runtime.native_write.contains_key(&("one".into(),S::RightPadUp)));
        runtime.native_write.insert(("one".into(),S::RightPadUp),receipt(T::X));
        merged.retain_receipts(&mut runtime,now);
        assert!(!runtime.native_write.contains_key(&("one".into(),S::RightPadUp)));
        assert!(NativeBindingGroup::set_commands(42,&mut groups,&v2.scope,S::RightPadUp,NativeCommandEdit::Unbound));
        assert_eq!(groups[0].entries.get(&S::RightPadUp),Some(&T::Unbound));
        assert!(groups[0].commands.is_empty());
        assert!(NativeBindingGroup::set_commands(42,&mut groups,&v2.scope,S::RightPadUp,NativeCommandEdit::Inherit));
        assert!(groups.is_empty());
    }

    #[test]
    fn m29r_native_command_bank_cap_allows_21_to_28_sources_and_rejects_29_or_invalid() {
        use NativeSource as S;
        use NativeTarget as T;
        let scope = serde_json::json!({
            "scope_version": 2, "owner": 7, "login_epoch": 2, "account": 7,
            "game": 42, "choice": BindingChoice::Auto,
            "layout_sha256": "b".repeat(64), "copy_sha256": "c".repeat(64),
            "device": {"backend": "SDL3", "id": "fixture", "generation": 3, "epoch": "fixture", "vendor": 1, "product": 2}
        });
        let make_program = |id: u32, activator: NativeActivator, subcommands: Vec<NativeTarget>| NativeCommandProgram {
            commands: vec![NativeCommand { id, target: T::A, activator, subcommands }],
        };

        // Dual-pad configures all 20 ROWS commands, then adds LongPress/HoldRepeat + subcommands
        // on LeftStickRing/RightStickRing (21..=22), then fills SinglePad* up to all 28 sources.
        let mut groups = Vec::new();
        for (idx, source) in S::ROWS.into_iter().enumerate() {
            assert!(NativeBindingGroup::set_commands(
                42, &mut groups, &scope, source,
                NativeCommandEdit::Program(make_program((idx + 1) as u32, NativeActivator::Press, vec![])),
            ));
        }
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].commands.len(), S::ROWS.len());

        let extra_sources = [
            (S::LeftStickRing, NativeActivator::LongPress { hold_ms: 300 }, vec![T::B]),
            (S::RightStickRing, NativeActivator::HoldRepeat { period_ms: 100 }, vec![T::X, T::Lt]),
            (S::SinglePadClick, NativeActivator::DoublePress { window_ms: 250 }, vec![T::Y]),
            (S::SinglePadTouch, NativeActivator::Press, vec![]),
            (S::SinglePadUp, NativeActivator::LongPress { hold_ms: 250 }, vec![T::Up]),
            (S::SinglePadDown, NativeActivator::DoublePress { window_ms: 200 }, vec![T::Down]),
            (S::SinglePadLeft, NativeActivator::HoldRepeat { period_ms: 120 }, vec![T::Left]),
            (S::SinglePadRight, NativeActivator::Press, vec![T::Right]),
        ];
        for (offset, (source, activator, subs)) in extra_sources.into_iter().enumerate() {
            let expected_len = S::ROWS.len() + offset + 1;
            let program = make_program(expected_len as u32, activator, subs);
            assert!(NativeBindingGroup::set_commands(
                42, &mut groups, &scope, source, NativeCommandEdit::Program(program.clone()),
            ));
            assert_eq!(groups[0].commands.len(), expected_len);
            assert_eq!(groups[0].commands.get(&source), Some(&program));
            assert!(NativeBindingGroup::validate(42, &groups));

            let raw = serde_json::to_string(&groups).unwrap();
            let decoded: Vec<NativeBindingGroup> = serde_json::from_str(&raw).unwrap();
            assert_eq!(decoded, groups);
            let entry = serde_json::json!({"native_bindings": serde_json::to_value(&groups).unwrap()});
            assert_eq!(NativeBindingGroup::from_entry(42, &entry), Some(groups.clone()));
        }
        assert_eq!(groups[0].commands.len(), S::COUNT);

        // Invalid program (!program.valid()) must be rejected without mutating saved groups.
        let saved = groups.clone();
        assert!(!NativeBindingGroup::set_commands(
            42, &mut groups, &scope, S::RightStickRing,
            NativeCommandEdit::Program(NativeCommandProgram { commands: vec![] }),
        ));
        assert_eq!(groups, saved);

        // Raw JSON with 29 command entries (28 distinct + 1 duplicate or unknown 29th key) must fail-closed.
        let scope_json = serde_json::to_string(&scope).unwrap();
        let sample_prog = serde_json::to_string(&make_program(99, NativeActivator::Press, vec![])).unwrap();
        let all_entries: Vec<String> = S::all()
            .map(|s| format!("{}:{}", serde_json::to_string(&s).unwrap(), sample_prog))
            .collect();
        let mut entries_29_dup = all_entries.clone();
        entries_29_dup.push(format!("{}:{}", serde_json::to_string(&S::LtFull).unwrap(), sample_prog));
        let raw_29_dup = format!(
            r#"{{"scope":{},"entries":{{}},"commands":{{{}}}}}"#,
            scope_json,
            entries_29_dup.join(","),
        );
        assert!(serde_json::from_str::<NativeBindingGroup>(&raw_29_dup).is_err());

        let mut entries_29_unknown = all_entries;
        entries_29_unknown.push(format!(r#""extra_ring":{sample_prog}"#));
        let raw_29_unknown = format!(
            r#"{{"scope":{},"entries":{{}},"commands":{{{}}}}}"#,
            scope_json,
            entries_29_unknown.join(","),
        );
        assert!(serde_json::from_str::<NativeBindingGroup>(&raw_29_unknown).is_err());

        // Duplicate key below cap must also fail-closed.
        let dup_raw = format!(
            r#"{{"scope":{scope_json},"entries":{{}},"commands":{{"left_stick_ring":{sample_prog},"left_stick_ring":{sample_prog}}}}}"#,
        );
        assert!(serde_json::from_str::<NativeBindingGroup>(&dup_raw).is_err());
    }

    #[test]
    fn w30_native_receipts_keep_exact_origin_and_revoke_only_named_device(){
        use NativeSource as S;
        let current=w30_merge_fixture_current("fixture-volume-a",1);
        let (v2,legacy)=w30_merge_fixture_routes(current.clone(),"one",7);
        let (other,_)=w30_merge_fixture_routes(current.clone(),"two",8);
        let merged=merge_native_sources_exact(&v2,&legacy);
        let now=Instant::now();
        let mut runtime=ActionRuntime::default();
        runtime.native_write.insert(("one".into(),S::LeftPadUp),w30_source_receipt(&legacy,S::LeftPadUp,now));
        runtime.native_write.insert(("one".into(),S::RightPadUp),w30_source_receipt(&legacy,S::RightPadUp,now));
        runtime.native_write.insert(("one".into(),S::RightStickClick),w30_source_receipt(&legacy,S::RightStickClick,now));
        runtime.native_write.insert(("two".into(),S::RightStickClick),w30_source_receipt(&other,S::RightStickClick,now));
        merged.retain_receipts(&mut runtime,now);
        // Old source cannot testify for new scope or the explicit V2 clear.
        assert!(runtime.native_write.contains_key(&("one".into(),S::LeftPadUp)));
        assert!(!runtime.native_write.contains_key(&("one".into(),S::RightPadUp)));
        assert!(!runtime.native_write.contains_key(&("one".into(),S::RightStickClick)));
        let left=runtime.native_write.get(&("one".into(),S::LeftPadUp)).unwrap();
        assert!(left.matches(&current,&legacy.scope,11,7,now));
        assert!(!left.matches(&current,&v2.scope,11,7,now));
        assert!(!left.matches(&current,&legacy.scope,12,7,now));
        assert!(!left.matches(&current,&legacy.scope,11,8,now));
        assert!(!left.matches(&w30_merge_fixture_current("fixture-volume-b",2),&legacy.scope,11,7,now));
        assert!(!left.matches(&current,&legacy.scope,11,7,now+Duration::from_secs(1)));
        let new=w30_source_receipt(&merged,S::RightStickClick,now);
        assert!(new.matches(&current,&v2.scope,11,7,now));
        assert!(!new.matches(&current,&legacy.scope,11,7,now));
        clear_native_source_receipts(&mut runtime,"one");
        assert!(runtime.native_write.contains_key(&("two".into(),S::RightStickClick)));
        assert!(!runtime.native_write.keys().any(|(id,_)|id=="one"));
    }

    #[test]
    fn w14_action_proof_freshness_device_and_weak_retirement_are_fail_closed(){
        let now=Instant::now();
        assert!(fresh(now,now,FOREGROUND_MAX_AGE));
        assert!(!fresh(now+Duration::from_secs(1),now,FOREGROUND_MAX_AGE));
        assert!(!fresh(now,now+Duration::from_secs(1),FOREGROUND_MAX_AGE));
        let device=serde_json::json!({"backend":"SDL3","id":"fixture-connection","vendor":1,"product":2,"slot":0,"transport":"Usb"});
        assert!(valid_sdl_device(&device));
        let mut unplug=device.clone();unplug["id"]=serde_json::Value::Null;
        assert!(!valid_sdl_device(&unplug));
        let mut virtual_pad=device.clone();virtual_pad["backend"]="Virtual".into();
        assert!(!valid_sdl_device(&virtual_pad));
        let document=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_,sets)=parse_vdf_summary(&document.write());
        let proof=Arc::new(ActionProof{gyro_layers:OnceLock::new(),app:42,account:10,revision:1,choice:BindingChoice::Auto,
            digest:layout_sha256(&document),document,sets,steam_root:PathBuf::new(),install_dir:PathBuf::new()});
        let weak=Arc::downgrade(&proof);
        let make_launch=|token:&str,instance:u64|Arc::new(StagedActionLaunch{
            key:ActionLaunchKey::new(76561197960265738,1,42,token,instance).unwrap(),
            proof:weak.clone(),live:AtomicBool::new(true),layout_ack:AtomicBool::new(false),
            observation_floor:Mutex::new(now),
        });
        let mut runtime=ActionRuntime::default();
        let first=make_launch("fixture-one",1);
        runtime.latest.insert(42,Arc::downgrade(&first));
        assert!(latest_launch(&runtime,&first));
        // Parsed/staged and playing AppID are insufficient on their own.
        let selection=(1,BindingChoice::Auto);
        assert!(checked_foreground(&runtime,42,42,9,&selection,now).is_none());
        runtime.foreground=Some(ForegroundPublication{focus:Arc::new(()),launch:Arc::downgrade(&first),
            active_epoch:9,observed_at:now,sdl_ready:HashMap::new()});
        assert!(checked_foreground(&runtime,42,42,9,&selection,now).is_some());
        assert!(checked_foreground(&runtime,42,0,9,&selection,now).is_none());
        assert!(checked_foreground(&runtime,42,42,10,&selection,now).is_none());
        assert!(checked_foreground(&runtime,42,42,9,&(2,BindingChoice::Auto),now).is_none());
        assert!(checked_foreground(&runtime,42,42,9,&selection,now+Duration::from_secs(1)).is_none());
        let next=make_launch("fixture-two",2);
        runtime.latest.insert(42,Arc::downgrade(&next));
        assert!(!latest_launch(&runtime,&first));
        assert!(checked_foreground(&runtime,42,42,9,&selection,now).is_none());
        assert!(latest_launch(&runtime,&next));
        next.live.store(false,Release);
        assert!(!latest_launch(&runtime,&next));
        let original=independently_scoped_identity(&proof,&device,0).unwrap();
        assert!(saved_identity_well_formed(42,&original,0));
        assert!(!saved_identity_well_formed(43,&original,0));
        let mut broken=original.clone();broken["layout_sha256"]="wrong".into();
        assert!(!saved_identity_well_formed(42,&broken,0));
        let mut replug=device.clone();replug["id"]="different-connection".into();
        assert_ne!(independently_scoped_identity(&proof,&replug,0).unwrap(),original);
        drop(proof);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn w52_native_action_set_requires_named_live_game_observation() {
        use crate::ipc::protocol::{InputActionApi, InputActionObservation};
        let current = w30_merge_fixture_current("copy-a", 11);
        let now = Instant::now();
        let focus = Arc::new(());
        let mut receipt = RuntimeActionReceipt {
            layer_epoch: 1, focus: Arc::downgrade(&focus), config_generation: Some(3),
            launch: Arc::downgrade(&current.launch), active_epoch: current.active_epoch,
            at: now, pid: 42, observation: InputActionObservation {
                instance: 11, revision: 5, layout_sha256: current.proof.digest.clone(),
                device: 7, sequence: 1, api: InputActionApi::Native,
                set: Some("InGame".into()), layers: vec!["Aim".into()],
            },
        };
        let matches = |r: &RuntimeActionReceipt| r.native_matches(&current, 7, 3, 0, now);
        assert!(receipt.observation.well_formed());
        assert!(!matches(&receipt));
        current.launch.layout_ack.store(true, Release);
        assert!(matches(&receipt));
        assert!(!receipt.native_matches(&current, 8, 3, 0, now));
        assert!(!receipt.native_matches(&current, 7, 4, 0, now));
        assert!(!receipt.native_matches(&current, 7, 3, 1, now));
        assert!(!receipt.native_matches(&current, 7, 3, 0, now + Duration::from_millis(2001)));
        let other = w30_merge_fixture_current("copy-a", 11);
        other.launch.layout_ack.store(true, Release);
        assert!(!receipt.native_matches(&other, 7, 3, 0, now));
        receipt.observation.revision += 1;
        assert!(!matches(&receipt));
        receipt.observation.revision -= 1;
        receipt.observation.layout_sha256 = "d".repeat(64);
        assert!(!matches(&receipt));
        receipt.observation.layout_sha256 = current.proof.digest.clone();
        receipt.observation.set = None;
        receipt.observation.layers.clear();
        assert!(!matches(&receipt));
        receipt.observation.api = InputActionApi::Legacy { slot: 0, connection: 9 };
        assert!(receipt.observation.well_formed());
        assert!(!matches(&receipt));
        receipt.observation.api = InputActionApi::Native;
        receipt.observation.set = Some("InGame".into());
        assert!(matches(&receipt));
        drop(focus);
        assert!(!matches(&receipt));
        for sdl_r5_ready in [false, true] {
            let status = ActionSetRuntimeStatus::NativeObserved { sdl_r5_ready };
            assert!(status.is_saved() && status.native_action_set_applied());
            assert_eq!(status.is_sdl_r5_ready(), sdl_r5_ready);
            assert!(!status.legacy_action_set_applied() && !status.virtual_action_set_applied());
        }
    }

    #[test]
    fn w14_candidate_digest_and_receiver_status_do_not_claim_activation(){
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let digest=layout_sha256(&doc);
        let mut layout=ResolvedLayout{text:SAMPLE_VDF.into(),..Default::default()};
        assert!(layout.document_digest_matches(&digest));
        layout.text.clear();
        assert!(!layout.document_digest_matches(&digest));
        for status in [ActionSetRuntimeStatus::Unavailable,ActionSetRuntimeStatus::SavedOnly,ActionSetRuntimeStatus::SdlR5Ready]{
            assert!(!status.native_action_set_applied());
            assert!(!status.legacy_action_set_applied());
            assert!(!status.virtual_action_set_applied());
        }
    }

    #[test]
    fn w34_r5_exact_v2_selection_and_receipts_survive_two_pad_order() {
        let now=Instant::now();
        let make=|owner,login,copy:&str,epoch|{
            let document=LayoutDocument::parse(SAMPLE_VDF).unwrap();
            let (_,sets)=parse_vdf_summary(&document.write());
            let proof=Arc::new(ActionProof{gyro_layers:OnceLock::new(),app:42,account:model::account_id(owner),revision:2,
                choice:BindingChoice::Auto,digest:layout_sha256(&document),document,sets,
                steam_root:PathBuf::new(),install_dir:PathBuf::from(copy)});
            let launch=Arc::new(StagedActionLaunch{
                key:ActionLaunchKey::new(owner,login,42,"fixture",1).unwrap(),
                proof:Arc::downgrade(&proof),live:AtomicBool::new(true),layout_ack:AtomicBool::new(false),
                observation_floor:Mutex::new(now),
            });
            CurrentAction{launch,proof,active_epoch:epoch}
        };
        let owner=76561197960265738;
        let current=make(owner,1,"copy-a",4);
        let endpoint=|id:&str,generation|serde_json::json!({
            "id":id,"backend":"SDL3","vendor":1,"product":2,"generation":generation,"epoch":"fixture"
        });
        let a=endpoint("one",7);
        let b=endpoint("two",8);
        let a0=identity_for_current(&current,&a,0).unwrap();
        let b1=identity_for_current(&current,&b,1).unwrap();
        let legacy=serde_json::json!({"id":"one","backend":"SDL3","vendor":1,"product":2,"slot":0,"transport":"Usb"});
        let legacy0=identity_for_current(&current,&legacy,0).unwrap();

        // A second identical model is not a route and neither iteration order
        // borrows a companion's selected set. Explicitly saving both is independent.
        for order in [[(&a,7,Some(0)),(&b,8,None)],[(&b,8,None),(&a,7,Some(0))]] {
            for (pad,generation,expected) in order {
                assert_eq!(selected_r5_identity(&current,&[a0.clone(),legacy0.clone()],
                    generation,None,Some(pad)).map(|(index,_)|index),expected);
            }
        }
        let both=[a0.clone(),b1.clone()];
        assert_eq!(selected_r5_identity(&current,&both,8,None,Some(&b)),Some((1,b1.clone())));
        assert!(selected_r5_identity(&current,&both,7,None,None).is_none());
        assert!(selected_r5_identity(&current,&both,8,None,Some(&a)).is_none());
        let mut reader_restart=a.clone();
        reader_restart["epoch"]="next-reader".into();
        for (generation,pad) in [(9,endpoint("one",9)),(7,reader_restart)] {
            assert!(selected_r5_identity(&current,&both,generation,None,Some(&pad)).is_none());
        }
        for changed in [make(owner+1,1,"copy-a",4),make(owner,2,"copy-a",4),make(owner,1,"copy-b",4)] {
            assert!(selected_r5_identity(&changed,&both,7,None,Some(&a)).is_none());
        }
        let ambiguous=[a0.clone(),identity_for_current(&current,&a,1).unwrap(),legacy0.clone()];
        assert!(selected_r5_identity(&current,&ambiguous,7,Some(&legacy),Some(&a)).is_none());
        assert!(selected_r5_identity(&current,std::slice::from_ref(&legacy0),7,None,Some(&a)).is_none());
        assert_eq!(selected_r5_identity(&current,std::slice::from_ref(&legacy0),7,Some(&legacy),Some(&a)),
            Some((0,legacy0)));

        let scope=|identity|VirtualActionScope{
            launch:Arc::downgrade(&current.launch),active_epoch:4,config_generation:1,identity,lease:1,
        };
        let sa=scope(a0);
        let sb=scope(b1);
        let mut new_generation=sa.clone();
        new_generation.config_generation+=1;
        assert!(new_generation!=sa && sa!=sb);
        let mut reacquired=sa.clone();
        reacquired.lease+=1;
        assert!(reacquired.same_inputs(&sa) && reacquired!=sa);
        let mut runtime=ActionRuntime::default();
        runtime.foreground=Some(ForegroundPublication{focus:Arc::new(()),launch:Arc::downgrade(&current.launch),active_epoch:4,
            observed_at:now,sdl_ready:HashMap::new()});
        let fg=runtime.foreground.as_mut().unwrap();
        for (generation,scope) in [(7,sa),(8,sb)] {
            fg.sdl_ready.insert(generation,SdlReadyReceipt{scope:scope.clone(),at:now,sole:false});
            runtime.virtual_write.insert(generation,VirtualActionWrite{scope,at:now});
        }
        clear_sdl_receipt(&mut runtime,9); // unknown/nonmatching
        assert_eq!(runtime.virtual_write.len(),2);
        clear_sdl_receipt(&mut runtime,8); // unplug only second pad
        let ready=&runtime.foreground.as_ref().unwrap().sdl_ready;
        assert!(ready.contains_key(&7) && !ready.contains_key(&8));
        assert!(runtime.virtual_write.contains_key(&7) && !runtime.virtual_write.contains_key(&8));
    }

    const SAMPLE_VDF: &str = r##""controller_mappings"
{
	"version"		"3"
	"controller_type"		"controller_xboxone"
	"actions" { "InGame" { "title" "In-Game" } "Menu" { "title" "Menu" } }
	"action_layers" { "Aim" { "title" "Aim Layer" } }
	"group" { "id" "0" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame jump, Jump, " } } } } } }
	"group" { "id" "1" "mode" "joystick_move" "gameactions" { "InGame" "Move" } }
	"group" { "id" "2" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action Menu select, , " } } } } } }
	"preset" { "id" "0" "name" "InGame" "group_source_bindings" { "0" "button_diamond active" "1" "left_joystick active" } }
	"preset" { "id" "1" "name" "Menu" "group_source_bindings" { "2" "button_diamond active" } }
	"preset" { "id" "2" "name" "Aim" "group_source_bindings" { "2" "button_diamond active" } }
}"##;

    #[test]
    fn w52_gyro_scope_requires_unique_exact_saved_non_layer_preset(){
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_,sets)=parse_vdf_summary(SAMPLE_VDF);
        let device=serde_json::json!({"id":"a","backend":"SDL3","vendor":1,"product":2,"generation":7,"epoch":"fixture","gyro_source":"sdl3:7"});
        let base=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),Path::new("fixture-copy"),&device).unwrap();
        let choose=|name:&str,index:u64|{let mut s=base.clone();s["device"].as_object_mut().unwrap().remove("gyro_source");s["set"]=name.into();s["index"]=index.into();s};
        let a=choose("InGame",0);let b=choose("Menu",1);let layer=choose("Aim",2);
        let selected=selected_gyro_scope(&base,&doc,&sets,&[a.clone()]).unwrap();
        assert_eq!(selected["set"],"InGame");
        assert_eq!(selected["gyro_set_version"],1);
        assert_eq!(gyro_device_scope(&selected),Some(base.clone()));
        assert_eq!(selected_gyro_scope(&base,&doc,&sets,&[b.clone()]).unwrap()["set"],"Menu");
        assert!(selected_gyro_scope(&base,&doc,&sets,&[a.clone(),b]).is_none());
        assert!(selected_gyro_scope(&base,&doc,&sets,&[layer]).is_none());
        let mut wrong=a.clone();wrong["device"]["generation"]=8.into();
        assert!(selected_gyro_scope(&base,&doc,&sets,&[wrong]).is_none());
        assert!(selected_gyro_scope(&base,&doc,&sets,&[choose("Menu",0)]).is_none());
        assert!(selected_gyro_scope(&base,&doc,&sets,&[]).is_none());
    }

    #[test]
    fn w52_gyro_revalidated_scope_only_recovers_unique_same_connection_after_explicit_mode_review(){
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_,sets)=parse_vdf_summary(SAMPLE_VDF);
        let device=serde_json::json!({"id":"sdl-9-101#ip=odin-uhid-3#hw=3132","backend":"SDL3",
            "vendor":1,"product":2,"generation":101,"epoch":"fixture","gyro_source":"sdl3:3"});
        let base=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),
            Path::new("fixture-copy"),&device).unwrap();
        let choose=|base:&serde_json::Value,name:&str,index:u64|{
            let mut s=base.clone();
            s["device"].as_object_mut().unwrap().remove("gyro_source");
            s["set"]=name.into();s["index"]=index.into();s
        };
        let a=choose(&base,"InGame",0);
        let b=choose(&base,"Menu",1);
        let old=selected_gyro_scope(&base,&doc,&sets,&[a.clone()]).unwrap();
        let mut next=base.clone();
        next["device"]["id"]="sdl-9-101#ip=odin-uhid-4#hw=3132".into();
        next["device"]["gyro_source"]="sdl3:4".into();
        let default=ScopedAxisTuning::default();
        let mut groups=vec![];
        let previous=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,
            gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(180),deadzone_deg_s:Some(3)},..default};
        assert!(NativeAxisGroup::set(42,&mut groups,&old,default,previous));
        assert!(selected_gyro_scope(&next,&doc,&sets,&[a.clone()]).is_none());
        let fresh=selected_gyro_scope_for_review(&next,&doc,&sets,&[a.clone()],&groups).unwrap();
        assert_eq!(gyro_device_scope(&fresh),Some(next.clone()));
        assert_eq!(fresh["set"],"InGame");
        assert_ne!(fresh,old);
        assert!(gyro_source_review_pending(&groups,&fresh));
        let deny=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::Off,..default};
        assert_eq!(gyro_route_tuning(&groups,&next,Some(&fresh)),Some(deny));
        assert_eq!(NativeAxisGroup::desired(42,&groups,&fresh),Some(default));
        assert!(!NativeAxisGroup::set(42,&mut groups,&fresh,default,previous)); // old numeric response can't reconfirm
        assert!(selected_gyro_scope_for_review(&next,&doc,&sets,&[a.clone(),b.clone()],&groups).is_none());
        assert!(selected_gyro_scope_for_review(&next,&doc,&sets,&[choose(&base,"Aim",2)],&groups).is_none());
        let mut foreign=next.clone();foreign["device"]["id"]="sdl-8-101#ip=odin-uhid-4#hw=3132".into();
        assert!(selected_gyro_scope_for_review(&foreign,&doc,&sets,&[a.clone()],&groups).is_none());
        foreign=next.clone();foreign["login_epoch"]=2.into();
        assert!(selected_gyro_scope_for_review(&foreign,&doc,&sets,&[a.clone()],&groups).is_none());
        foreign=next.clone();foreign["device"].as_object_mut().unwrap().remove("gyro_source");
        assert!(selected_gyro_scope_for_review(&foreign,&doc,&sets,&[a.clone()],&groups).is_none());
        let confirmed=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsRightStick,..default};
        assert!(NativeAxisGroup::set(42,&mut groups,&fresh,default,confirmed));
        assert!(!gyro_source_review_pending(&groups,&fresh));
        assert_eq!(gyro_route_tuning(&groups,&next,Some(&fresh)),Some(confirmed));
        let edit=ScopedAxisTuning{gyro_stick_response:ScopedGyroResponse{sensitivity_pct:Some(70),deadzone_deg_s:Some(9)},..confirmed};
        assert!(NativeAxisGroup::set(42,&mut groups,&fresh,confirmed,edit));
        assert_eq!(gyro_route_tuning(&groups,&next,Some(&fresh)),Some(edit));
        assert_eq!(gyro_route_tuning(&groups,&base,Some(&old)),Some(previous));
        // A new exact selected preset takes priority over historical lease A.
        let now_b=choose(&next,"Menu",1);
        let actual_b=selected_gyro_scope_for_review(&next,&doc,&sets,&[a,now_b],&groups).unwrap();
        assert_eq!(actual_b["set"],"Menu");
        assert_eq!(NativeAxisGroup::desired(42,&groups,&actual_b),Some(default));
        assert_eq!(NativeAxisGroup::desired(42,&groups,&fresh),Some(edit));
    }

    #[test]
    fn w52_gyro_sparse_response_is_not_physical_axis_and_isolated_by_set_and_mode(){
        let doc=LayoutDocument::parse(SAMPLE_VDF).unwrap();
        let (_,sets)=parse_vdf_summary(SAMPLE_VDF);
        let device=serde_json::json!({"id":"sdl-9-101#hw=3132","backend":"SDL3","vendor":1,
            "product":2,"generation":101,"epoch":"fixture","gyro_source":"sdl3:3"});
        let base=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),
            Path::new("fixture-copy"),&device).unwrap();
        let chosen=|name:&str,index:u64|{let mut s=base.clone();
            s["device"].as_object_mut().unwrap().remove("gyro_source");s["set"]=name.into();s["index"]=index.into();s};
        let a=selected_gyro_scope(&base,&doc,&sets,&[chosen("InGame",0)]).unwrap();
        let b=selected_gyro_scope(&base,&doc,&sets,&[chosen("Menu",1)]).unwrap();
        let default=ScopedAxisTuning::default();
        let old_json=serde_json::to_value(default).unwrap();
        assert!(old_json.get("gyro_mouse_response").is_none() && old_json.get("gyro_stick_response").is_none());
        assert_eq!(serde_json::from_value::<ScopedAxisTuning>(old_json).unwrap(),default);
        let mut tune=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,..default};
        let mouse=ScopedGyroResponse{sensitivity_pct:Some(125),deadzone_deg_s:Some(0)};
        let stick=ScopedGyroResponse{sensitivity_pct:Some(75),deadzone_deg_s:Some(15)};
        assert!(tune.set_gyro_response(GyroBehaviorMode::AsMouse,mouse));
        assert!(tune.set_gyro_response(GyroBehaviorMode::AsRightStick,stick));
        assert_eq!(tune.gyro_response(GyroBehaviorMode::AsMouse),Some(mouse));
        assert_eq!(tune.gyro_response(GyroBehaviorMode::AsRightStick),Some(stick));
        assert!(!tune.axis_adjusted());
        let mut groups=vec![];
        assert!(!NativeAxisGroup::set(42,&mut groups,&base,default,tune)); // no set
        assert!(!NativeAxisGroup::set(42,&mut groups,&chosen("InGame",0),default,tune)); // physical axis
        assert!(NativeAxisGroup::set(42,&mut groups,&a,default,tune));
        assert_eq!(NativeAxisGroup::desired(42,&groups,&b),Some(default));
        assert_eq!(gyro_route_tuning(&groups,&base,Some(&a)),Some(tune));
        let bad=ScopedAxisTuning{gyro_mouse_response:ScopedGyroResponse{sensitivity_pct:Some(501),..mouse},..tune};
        assert!(!bad.valid());
        assert!(!NativeAxisGroup::set(42,&mut groups,&a,tune,bad));
        let inheriting=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::Inherit,..tune};
        assert!(NativeAxisGroup::set(42,&mut groups,&a,tune,inheriting));
        assert_eq!(NativeAxisGroup::desired(42,&groups,&a),Some(inheriting)); // dormant values preserved
        assert_eq!(gyro_route_tuning(&groups,&base,Some(&a)),Some(default)); // not applied while inherit
        let serialized=serde_json::to_value(&groups).unwrap();
        let restored:Vec<NativeAxisGroup>=serde_json::from_value(serialized).unwrap();
        assert_eq!(restored,groups);
    }

    #[test]
    fn prefers_xbox_mappings() {
        let dir = std::env::temp_dir().join("sir-input-config-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        std::fs::write(dir.join("cfg").join("ps4.vdf"), "\"controller_mappings\" { \"controller_type\" \"controller_ps4\" \"binding\" \"game_action set a\" }").unwrap();
        std::fs::write(dir.join("cfg").join("xbox.vdf"), "\"controller_mappings\" { \"controller_type\" \"controller_xboxone\" \"binding\" \"game_action set a\" }").unwrap();
        std::fs::write(dir.join("other.vdf"), "\"AppState\" {}").unwrap();
        let (_, p) = best_in(&dir, 2).unwrap();
        assert!(p.ends_with("xbox.vdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_action_sets_layers_and_inspects_local_configs() {
        let (ct, sets) = parse_vdf_summary(SAMPLE_VDF);
        assert_eq!(ct, "controller_xboxone");
        assert_eq!(sets.len(), 3);
        assert_eq!(sets[0].name, "InGame");
        assert_eq!(sets[0].title, "In-Game");
        assert!(!sets[0].is_layer);
        assert_eq!(sets[0].bindings.len(), 2);
        assert_eq!(sets[2].name, "Aim");
        assert!(sets[2].is_layer);

        let root = std::env::temp_dir().join(format!("sir-input-inspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let steam = root.join("steam");
        let game = root.join("game");
        let user_dir = player_config_dir(&steam, 42, 620);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let user_vdf = user_dir.join("my_pad.vdf");
        let game_vdf = game.join("default.vdf");
        std::fs::write(&user_vdf, SAMPLE_VDF).unwrap();
        std::fs::write(&game_vdf, SAMPLE_VDF).unwrap();

        set_app_binding(620, BindingChoice::Auto);
        let report = inspect_local(&steam, 42, 620, &game);
        assert_eq!(report.available.len(), 6);
        assert_eq!(report.active_path.as_ref(), Some(&user_vdf));
        assert_eq!(report.action_sets.len(), 3);

        set_app_binding(620, BindingChoice::LocalFile(game_vdf.clone()));
        let picked = inspect_local(&steam, 42, 620, &game);
        assert_eq!(picked.active_path.as_ref(), Some(&game_vdf));

        set_app_binding(620, BindingChoice::Auto);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_localized_template_titles_and_deduplicates_steam_templates() {
        let root = std::env::temp_dir().join(format!("sir-input-templates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tdir = root.join("controller_base").join("templates");
        std::fs::create_dir_all(&tdir).unwrap();
        let make_tpl = |en_title: &str| {
            format!(
                r##""controller_mappings" {{ "version" "3" "title" "#Title" "controller_type" "controller_xboxone" "localization" {{ "english" {{ "title" "{en_title}" }} }} }}"##
            )
        };
        // Duplicate of built-in "Gamepad" should be deduplicated out.
        std::fs::write(tdir.join("controller_xboxone_gamepad_joystick.vdf"), make_tpl("Gamepad")).unwrap();
        // Mobile template should be filtered out.
        std::fs::write(tdir.join("controller_android_gamepad_fps.vdf"), make_tpl("Android Pad")).unwrap();
        // Two vendor copies of Flick Stick should collapse to one clean localized entry.
        std::fs::write(tdir.join("controller_ps4_gamepad_flickstick.vdf"), make_tpl("Gamepad with Flick Stick")).unwrap();
        std::fs::write(tdir.join("controller_ps5_gamepad_flickstick.vdf"), make_tpl("Gamepad with Flick Stick")).unwrap();

        let opts = managed_options(&root, 42, 553850);
        let labels: Vec<&str> = opts.iter().map(|o| o.label.as_str()).collect();
        assert!(!labels.iter().any(|l| l.contains("#Title")), "raw #Title leaked: {labels:?}");
        assert!(!labels.iter().any(|l| *l == "Android Pad"), "mobile template leaked: {labels:?}");
        assert_eq!(labels.iter().filter(|l| **l == "Gamepad").count(), 1, "duplicate Gamepad: {labels:?}");
        assert_eq!(
            labels.iter().filter(|l| **l == "Gamepad with Flick Stick").count(),
            1,
            "duplicate Flick Stick: {labels:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bounds_repeated_group_references_in_summary() {
        // Memory amplification guard: repeating the same group across many presets is capped.
        let mut vdf = String::from("\"controller_mappings\" { \"controller_type\" \"controller_xboxone\" ");
        vdf.push_str("\"group\" { \"id\" \"0\" \"mode\" \"four_buttons\" \"inputs\" { ");
        for i in 0..40 {
            vdf.push_str(&format!("\"btn_{i}\" {{ \"activators\" {{ \"Full\" {{ \"bindings\" {{ \"binding\" \"game_action InGame act_{i}, , \" }} }} }} }} "));
        }
        vdf.push_str("} } ");
        for p in 0..100 {
            vdf.push_str(&format!("\"preset\" {{ \"id\" \"{p}\" \"name\" \"Set{p}\" \"group_source_bindings\" {{ \"0\" \"button_diamond active\" \"0\" \"button_diamond active\" }} }} "));
        }
        vdf.push('}');
        let (_, sets) = parse_vdf_summary(&vdf);
        assert!(sets.len() <= MAX_SUMMARY_SETS);
        let total_bindings: usize = sets.iter().map(|s| s.bindings.len()).sum();
        assert!(total_bindings <= MAX_SUMMARY_TOTAL_BINDINGS);
    }

    #[test]
    fn w183_r5_runtime_reads_primary_and_helper_windows_from_disk() {
        use crate::pads::action_layers::{R5Button, R5Press, R5Program};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game_controller_config.json");
        std::fs::write(&file, r#"{"schema_version":1,"games":{"42":{"r5_program":{
            "main":"A","press":"long","sub":"X","main_delay_ms":50,"main_duration_ms":100,
            "delay_ms":100,"duration_ms":250}},"43":{}}}"#).unwrap();
        let store = load_game_controller_configs_from_path(&file);
        assert_eq!(store.games[&42].r5_program, Some(R5Program { main: R5Button::A,
            press: R5Press::Long, sub: R5Button::X, main_delay_ms: 50, main_duration_ms: 100,
            delay_ms: 100, duration_ms: 250 }));
        assert_eq!(store.games[&43].r5_program, None);
    }

    #[test]
    fn ui_w06_rear14_runtime_config_legacy_and_per_game_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        let doc = r#"{"schema_version":1,"games":{"42":{"extended_buttons_enabled":false,"back_paddles":{"r5":"Y","l4":"B"},"r5_program":{}},"43":{}}}"#;
        // Inspect only the isolated fixture, never the user's real config.
        std::fs::write(&path, doc).unwrap();
        let loaded = load_game_controller_configs_from_path(&path);
        let off = loaded.games.get(&42).unwrap();
        let original = off.clone();
        assert!(!off.extended_buttons_enabled);
        assert_eq!(off.back_paddles.l4, "B");
        assert_eq!(off.legacy_paddle_mask([true; 4]), 0);
        assert!(off.r5_program.is_some());
        assert!(off.active_r5_program().is_none());
        assert!(loaded.games[&43].extended_buttons_enabled);
        assert!(!loaded.games.contains_key(&44));
        assert_eq!(loaded.games[&43].legacy_paddle_mask([true; 4]), 0xf000);
        let serialized = serde_json::to_vec(&loaded).unwrap();
        let round: GameControllerRuntimeStore = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(round, loaded);
        let mut enabled = original.clone();
        enabled.extended_buttons_enabled = true;
        assert_eq!(enabled.back_paddles, original.back_paddles);
        assert_eq!(enabled.r5_program, original.r5_program);
        assert_eq!(enabled.gyro_behavior, original.gyro_behavior);
        assert!(enabled.active_r5_program().is_some());
        assert_eq!(enabled.legacy_paddle_mask([false,false,true,false]), 0);
        enabled.r5_program = None;
        assert_eq!(enabled.legacy_paddle_mask([false,false,true,false]), 0x8000);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), doc);
    }

    #[test]
    fn w23_runtime_gyro_default_inherits_and_saved_off_is_explicit() {
        for source in [r#"{}"#, r#"{"stick_deadzone_pct":20}"#, r#"{"r5_program":{}}"#] {
            let cfg: GameControllerRuntimeConfig = serde_json::from_str(source).unwrap();
            assert_eq!(cfg.gyro_behavior,GyroBehaviorMode::Inherit);
            let raw = serde_json::to_value(cfg).unwrap();
            assert_eq!(raw["gyro_behavior"], "inherit");
        }
        for (wire, expected) in [("off",GyroBehaviorMode::Off),
            ("as_mouse",GyroBehaviorMode::AsMouse),("as_right_stick",GyroBehaviorMode::AsRightStick),
            ("inherit",GyroBehaviorMode::Inherit)] {
            let cfg: GameControllerRuntimeConfig = serde_json::from_value(
                serde_json::json!({"gyro_behavior":wire})).unwrap();
            assert_eq!(cfg.gyro_behavior,expected);
            assert_eq!(serde_json::to_value(cfg).unwrap()["gyro_behavior"],wire);
        }
    }

    #[test]
    fn w183_r5_legacy_fallback_does_not_double_fire_or_mask_another_paddle() {
        let mut cfg: GameControllerRuntimeConfig = serde_json::from_str("{}").unwrap();
        cfg.back_paddles.r4 = "B".into();
        cfg.back_paddles.r5 = "Y".into();
        assert_eq!(cfg.legacy_paddle_mask([true, false, true, false]), 0xA000);
        cfg.r5_program = Some(Default::default());
        assert_eq!(cfg.legacy_paddle_mask([true, false, true, false]), 0x2000);
        assert_eq!(cfg.legacy_paddle_mask([false; 4]), 0);
        cfg.r5_program = None;
        assert_eq!(cfg.legacy_paddle_mask([false, false, true, false]), 0x8000);
    }

    #[test]
    fn w43_rear_bank_scoped_persistence_readback_and_old_r5_priority() {
        use crate::pads::action_layers::{R5Button, R5Press, R5Program, RearPrograms};
        let identity = serde_json::json!({"scope_version":2, "owner":76561197960265735u64,
            "login_epoch":9,"account":7,"game":42,"choice":BindingChoice::Auto,
            "layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"fixture","vendor":1,"product":2,"generation":8,"epoch":"fixture"},
            "set":"Combat","index":1});
        let mut other = identity.clone(); other["set"] = serde_json::json!("Drive"); other["index"] = serde_json::json!(2);
        let main = R5Program { main:R5Button::A, sub:R5Button::X, delay_ms:100, duration_ms:200, ..Default::default() };
        let alt = R5Program { main:R5Button::B, sub:R5Button::Y, press:R5Press::Release, ..Default::default() };
        let old_r5 = R5Program { main:R5Button::B, ..Default::default() };
        let bank = RearPrograms { r4:Some(main), l4:Some(alt), l5:Some(main), r5:Some(alt) };
        let next = RearPrograms { l5:Some(alt), ..Default::default() };
        let mut groups = vec![];
        assert_eq!(RearProgramGroup::desired(42,&groups,&identity),Some(RearPrograms::default()));
        assert!(RearProgramGroup::set(42,&mut groups,&identity,RearPrograms::default(),bank));
        assert!(RearProgramGroup::set(42,&mut groups,&other,RearPrograms::default(),next));
        assert!(!RearProgramGroup::set(42,&mut groups,&identity,RearPrograms::default(),next)); // stale CAS
        assert!(!RearProgramGroup::set(43,&mut groups,&identity,bank,next)); // wrong game
        let mut stale = identity.clone(); stale["device"]["generation"] = serde_json::json!(9);
        assert_eq!(RearProgramGroup::desired(42,&groups,&stale),Some(RearPrograms::default()));
        let mut ambiguous = groups.clone(); ambiguous.push(groups[0].clone());
        assert_eq!(RearProgramGroup::desired(42,&ambiguous,&identity),None);
        let malformed = RearPrograms { r4:Some(R5Program { delay_ms:u16::MAX, ..main }), ..Default::default() };
        assert!(!RearProgramGroup::set(42,&mut groups,&identity,bank,malformed));
        let cfg = GameControllerRuntimeConfig { r5_program:Some(old_r5), rear_programs:next,
            rear_program_groups:groups.clone(), ..Default::default() };
        let mut store = GameControllerRuntimeStore::default(); store.games.insert(42,cfg.clone());
        let raw = serde_json::to_string(&store).unwrap();
        assert!(RearProgramGroup::matches_readback(&raw,42,&groups));
        assert!(!RearProgramGroup::matches_readback(&raw,43,&groups));
        assert!(!RearProgramGroup::matches_readback(&raw,42,&[]));
        let read: GameControllerRuntimeStore = serde_json::from_str(&raw).unwrap();
        let saved = &read.games[&42];
        let live = saved.with_rear_scope(42,Some(&identity));
        assert_eq!(live.active_rear_programs(),bank.with_legacy_r5(Some(old_r5)));
        assert_eq!(paddle_readback_masks(&live,0,0x0100),Some((0,0,true,true)));
        assert_eq!(paddle_readback_masks(&live,1,0x0100),Some((0,0,true,true)));
        assert_eq!(paddle_readback_masks(&live,3,0x0100),Some((0,0,true,true)));
        let other_live = saved.with_rear_scope(42,Some(&other));
        assert_eq!(other_live.active_rear_programs(),next.with_legacy_r5(Some(old_r5)));
        assert_eq!(paddle_readback_masks(&other_live,0,0x0100),Some((0x2000,0x0100,true,false)));
        let mut unscoped = saved.with_rear_scope(42,None); // mirror is not a runtime admission
        assert_eq!(unscoped.active_rear_programs(),RearPrograms::default().with_legacy_r5(Some(old_r5)));
        unscoped.extended_buttons_enabled=false;
        assert_eq!(unscoped.active_rear_programs(),RearPrograms::default());
        let raw_groups = &serde_json::from_str::<serde_json::Value>(&raw).unwrap()["games"]["42"]["rear_program_groups"];
        assert!(raw_groups.as_array().unwrap().iter().all(|bank| bank.get("r5_override").is_none()));
        let mut shadow_only = saved.clone();
        shadow_only.r5_program = None;
        assert_eq!(shadow_only.with_rear_scope(42, Some(&identity)).active_r5_program(), bank.r5);
        let mut bad:serde_json::Value=serde_json::from_str(&raw).unwrap();
        bad["games"]["42"]["rear_program_groups"]=serde_json::json!("corrupt");
        bad["games"]["42"]["rear_programs"]=serde_json::json!("corrupt");
        assert!(!RearProgramGroup::matches_readback(&bad.to_string(),42,&[]));
        let compatible:GameControllerRuntimeStore=serde_json::from_value(bad).unwrap();
        let cfg=compatible.games[&42].with_rear_scope(42,Some(&identity));
        assert_eq!(cfg.active_rear_programs(),RearPrograms::default().with_legacy_r5(Some(old_r5)));
        assert!(RearProgramGroup::set(42,&mut groups,&identity,bank,RearPrograms::default()));
        assert_eq!(RearProgramGroup::desired(42,&groups,&identity),Some(RearPrograms::default()));
        assert_eq!(RearProgramGroup::desired(42,&groups,&other),Some(next));
        let old:GameControllerRuntimeConfig=serde_json::from_str("{}").unwrap();
        assert!(old.rear_program_groups.is_empty());
        assert_eq!(old.rear_programs,RearPrograms::default());
    }

    fn w52_r5_scope(index: usize) -> serde_json::Value {
        serde_json::json!({
            "scope_version": 2, "owner": 76561197960265735u64, "login_epoch": 9,
            "account": 7, "game": 42, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend": "SDL3", "id": "fixture", "vendor": 1, "product": 2,
                "generation": 8, "epoch": "fixture"},
            "set": "Combat", "index": index
        })
    }

    #[test]
    fn w52_r5_exact_bank_roundtrip_preserves_legacy_and_other_controls() {
        use crate::pads::action_layers::{R5Button, R5Program};
        use R5BankOverride::{Inherit, Program, Unbound};

        let set_a = w52_r5_scope(1);
        let set_b = w52_r5_scope(2); // Same name and layout, different set index.
        let set_c = w52_r5_scope(3); // No program bank at all.
        let legacy = R5Program { main: R5Button::B, ..Default::default() };
        let a = R5Program { main: R5Button::A, ..Default::default() };
        let l4_only = RearPrograms { l4: Some(a), ..Default::default() };
        let mut groups = vec![];
        assert!(RearProgramGroup::set(42, &mut groups, &set_b, RearPrograms::default(), l4_only));
        assert_eq!(RearProgramGroup::desired_r5(42, &groups, &set_a), Some(Inherit));
        assert!(RearProgramGroup::set_r5(42, &mut groups, &set_a, Inherit, Program(a)));
        assert!(RearProgramGroup::set(42, &mut groups, &set_a, RearPrograms::default(), l4_only));
        assert_eq!(RearProgramGroup::desired_r5(42, &groups, &set_a), Some(Program(a)));
        assert!(!RearProgramGroup::set_r5(42, &mut groups, &set_a, Inherit, Unbound));
        assert!(!RearProgramGroup::set_r5(43, &mut groups, &set_a, Program(a), Unbound));
        let invalid = R5Program { delay_ms: u16::MAX, ..a };
        assert!(!RearProgramGroup::set_r5(42, &mut groups, &set_a, Program(a), Program(invalid)));
        let mut duplicate = groups.clone();
        duplicate.push(groups[0].clone());
        assert_eq!(RearProgramGroup::desired_r5(42, &duplicate, &set_a), None);

        let mut store = GameControllerRuntimeStore::default();
        store.games.insert(42, GameControllerRuntimeConfig {
            gyro_behavior: GyroBehaviorMode::Off,
            r5_program: Some(legacy),
            rear_program_groups: groups.clone(),
            ..Default::default()
        });
        let encoded = serde_json::to_value(&store).unwrap();
        assert!(RearProgramGroup::matches_readback(&encoded.to_string(), 42, &groups));
        let mut malformed = encoded.clone();
        malformed["games"]["42"]["rear_program_groups"][1]["r5_override"] =
            serde_json::json!({"program": {}});
        assert!(!RearProgramGroup::matches_readback(&malformed.to_string(), 42, &groups));

        let now = Instant::now();
        let mut cache = CachedGameControllerConfigs {
            store: serde_json::from_value(encoded).unwrap(),
            paddle_poll: Some((42, 5, now)),
            ..Default::default()
        };
        cache.scoped_games.insert(42);
        cache.identities.insert(42, vec![set_a.clone(), set_b.clone(), set_c.clone()]);
        for (scope, expected_r5, expected_l4) in [
            (&set_a, a, Some(a)),
            (&set_b, legacy, Some(a)),
            (&set_c, legacy, None),
        ] {
            let live = paddle_config_snapshot(&cache, 42, 5, now, Some(scope)).unwrap().config;
            assert_eq!(live.active_r5_program(), Some(expected_r5));
            assert_eq!(live.active_rear_programs().l4, expected_l4);
            assert_eq!(live.gyro_behavior, GyroBehaviorMode::Off);
        }
        let mut stale = set_a.clone();
        stale["device"]["generation"] = serde_json::json!(9);
        assert!(paddle_config_snapshot(&cache, 42, 5, now, Some(&stale)).is_none());
        assert_eq!(cache.store.games[&42].r5_program, Some(legacy));
        assert_eq!(cache.store.games[&42].with_rear_scope(42, None).active_r5_program(), Some(legacy));

        let mut sink = crate::pads::action_layers::RearRuntime::default();
        let active = paddle_config_snapshot(&cache, 42, 5, now, Some(&set_a)).unwrap().config;
        let bank = active.active_rear_programs();
        assert_eq!(sink.tick(42, 1, bank, [false; 4], 0, 1).exclusive_r5(), 0);
        assert_eq!(sink.tick(42, 1, bank, [false, false, true, false], 0, 2).exclusive_r5(), 0x1000);
    }

    #[test]
    fn w52_r5_unbind_has_no_output_and_inherit_restores_original_bank() {
        use crate::pads::action_layers::{R5Button, R5Program, RearLegacyGate, RearRuntime};
        use R5BankOverride::{Inherit, Unbound};

        let scope = w52_r5_scope(1);
        let old = R5Program { main: R5Button::B, ..Default::default() };
        let original = RearPrograms { r5: Some(old), ..Default::default() };
        let mut cfg = GameControllerRuntimeConfig::default();
        let groups = &mut cfg.rear_program_groups;
        assert!(RearProgramGroup::set(42, groups, &scope, RearPrograms::default(), original));
        assert!(RearProgramGroup::set_r5(42, groups, &scope, Inherit, Unbound));
        assert_eq!(RearProgramGroup::desired(42, groups, &scope), Some(original));
        let mut saved = GameControllerRuntimeStore::default();
        saved.games.insert(42, cfg);
        let raw = serde_json::to_string(&saved).unwrap();
        assert!(RearProgramGroup::matches_readback(&raw, 42, &saved.games[&42].rear_program_groups));
        let mut saved: GameControllerRuntimeStore = serde_json::from_str(&raw).unwrap();
        let cfg = saved.games.get_mut(&42).unwrap();
        assert_eq!(RearProgramGroup::desired_r5(42, &cfg.rear_program_groups, &scope), Some(Unbound));
        let live = cfg.with_rear_scope(42, Some(&scope));
        assert_eq!(paddle_readback_masks(&live, 2, 0x0100), Some((0, 0, true, true)));
        assert_eq!(paddle_readback_masks(&live, 0, 0x0100), Some((0x2000, 0x0100, true, false)));
        let programs = live.active_rear_programs();
        let mut original_output = RearRuntime::default();
        let mut gate = RearLegacyGate::default();
        let neutral = [false; 4];
        let r5_down = [false, false, true, false];
        assert_eq!(original_output.tick(42, 1, original, neutral, 0, 1).exclusive_r5(), 0);
        assert_eq!(original_output.tick(42, 1, original, r5_down, 0, 2).exclusive_r5(), 0x2000);
        for (t, sample) in [(3, r5_down), (4, neutral), (5, r5_down)] {
            assert_eq!(original_output.tick(42, 1, programs, sample, 0, t).exclusive_r5(), 0);
            assert_eq!(gate.sample(programs, sample, sample, true), neutral);
        }
        assert!(RearProgramGroup::set_r5(42, &mut cfg.rear_program_groups, &scope, Unbound, Inherit));
        assert_eq!(cfg.with_rear_scope(42, Some(&scope)).active_rear_programs(), original);

        assert!(RearProgramGroup::set_r5(42, &mut cfg.rear_program_groups, &scope, Inherit, Unbound));
        assert!(RearProgramGroup::set(42, &mut cfg.rear_program_groups, &scope, original, RearPrograms::default()));
        assert_eq!(RearProgramGroup::desired_r5(42, &cfg.rear_program_groups, &scope), Some(Unbound));
        assert!(RearProgramGroup::set_r5(42, &mut cfg.rear_program_groups, &scope, Unbound, Inherit));
        assert!(cfg.rear_program_groups.is_empty());
    }

    #[test]
    fn w23_paddle_readback_both_masks_are_post_gate_in_sdl_order() {
        let mut cfg = GameControllerRuntimeConfig::default();
        let reorder = 0x0100;
        for (slot, legacy) in [0x2000, 0x1000, 0x8000, 0x4000].into_iter().enumerate() {
            assert_eq!(paddle_readback_masks(&cfg, slot, reorder), Some((legacy, reorder, true, false)));
        }
        cfg.r5_program = Some(Default::default());
        assert_eq!(paddle_readback_masks(&cfg, 2, reorder), Some((0, 0, true, true)));
        assert_eq!(paddle_readback_masks(&cfg, 0, reorder), Some((0x2000, reorder, true, false)));
        cfg.extended_buttons_enabled = false;
        for slot in 0..4 {
            assert_eq!(paddle_readback_masks(&cfg, slot, reorder), Some((0, 0, false, slot == 2)));
        }
        assert_eq!(paddle_readback_masks(&cfg, 4, reorder), None);
        assert_eq!(paddle_binding_readback(0, 0), None);
    }

    #[test]
    fn w23_paddle_snapshot_rejects_stale_uncorrelated_or_ambiguous_cache() {
        let now = Instant::now();
        let mut cache = CachedGameControllerConfigs::default();
        cache.store.games.insert(42, GameControllerRuntimeConfig::default());
        assert!(paddle_config_snapshot(&cache, 42, 7, now, None).is_none());
        cache.paddle_poll = Some((42, 7, now));
        let first = paddle_config_snapshot(&cache, 42, 7, now, None).unwrap();
        assert!(paddle_config_snapshot(&cache, 43, 7, now, None).is_none());
        assert!(paddle_config_snapshot(&cache, 42, 8, now, None).is_none());
        assert!(paddle_config_snapshot(&cache, 42, 7, now + SDL_READY_MAX_AGE + Duration::from_millis(1), None).is_none());
        cache.readback_generation += 1;
        assert!(first != paddle_config_snapshot(&cache, 42, 7, now, None).unwrap());
        let exact = serde_json::json!({"game":42,"index":1});
        cache.scoped_games.insert(42);
        cache.identities.insert(42, vec![exact.clone()]);
        assert!(paddle_config_snapshot(&cache, 42, 7, now, None).is_none());
        assert!(paddle_config_snapshot(&cache, 42, 7, now, Some(&serde_json::json!({"game":42,"index":2}))).is_none());
        assert!(paddle_config_snapshot(&cache, 42, 7, now, Some(&exact)).is_some());
        cache.action_only_games.insert(42);
        assert!(paddle_config_snapshot(&cache, 42, 7, now, Some(&exact)).is_none());
    }

    #[test]
    fn w52_runtime_config_equal_mtime_bytes_replace_and_scope_force_retire() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(GAME_CONTROLLER_CONFIG_FILENAME);
        let replacement = root.path().join("fixture-replacement.json");
        let a = r#"{"schema_version":1,"games":{"42":{"stick_deadzone_pct":20,"back_paddles":{"l4":"A"}}}}"#;
        let b = r#"{"schema_version":1,"games":{"42":{"stick_deadzone_pct":21,"back_paddles":{"l4":"B"}}}}"#;
        assert_eq!(a.len(),b.len());
        let stamp: SystemTime = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let write = |p: &Path, text: &str| {
            std::fs::write(p,text).unwrap();
            std::fs::OpenOptions::new().write(true).open(p).unwrap().set_modified(stamp).unwrap();
        };
        write(&path,a);
        let before = std::fs::metadata(&path).unwrap();
        let mut cache = CachedGameControllerConfigs::default();
        let now = Instant::now();
        let poll = Duration::from_millis(GAME_CONFIG_RELOAD_POLL_MS);
        cache.refresh_at(&path,false,1,now);
        let first = cache.readback_generation;
        assert!(cache.verified && cache.scope_current(1));
        assert_eq!(cache.store.games[&42].stick_deadzone_pct,20);
        cache.paddle_poll=Some((42,7,now));

        write(&replacement,b);
        std::fs::rename(&replacement,&path).unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(before.len(),after.len());
        assert_eq!(before.modified().unwrap(),after.modified().unwrap());
        cache.refresh_at(&path,false,1,now + poll/2);
        assert_eq!(cache.readback_generation,first,"poll throttle remains bounded");
        cache.refresh_at(&path,false,1,now + poll);
        assert_ne!(cache.readback_generation,first);
        assert_eq!(cache.store.games[&42].stick_deadzone_pct,21);
        assert_eq!(cache.store.games[&42].back_paddles.l4,"B");
        assert!(cache.paddle_poll.is_none());
        let second=cache.readback_generation;
        cache.refresh_at(&path,false,1,now+poll*2);
        assert_eq!(cache.readback_generation,second,"identical bytes retain the current generation");
        cache.paddle_poll=Some((42,7,now+poll*2));

        // The same config pathname and bytes may be seen under a new
        // preference/account generation. Revalidate without using the old poll.
        cache.refresh_at(&path,false,2,now+poll*2);
        assert!(cache.scope_current(2) && !cache.scope_current(1));
        assert_ne!(cache.readback_generation,second);
        assert!(cache.paddle_poll.is_none());
        let third=cache.readback_generation;
        cache.refresh_at(&path,true,2,now+poll*2);
        assert_ne!(cache.readback_generation,third,"explicit force always refreshes");
        let forced=cache.readback_generation;
        // The existing checked-write readback invalidates path/last_checked.
        // A nonblocking consumer may not claim the previous projection.
        cache.path=None;
        cache.last_checked=None;
        assert!(!cache.scope_current(2));
        cache.refresh_at(&path,false,2,now+poll*2);
        assert_ne!(cache.readback_generation,forced);
        let second_account=root.path().join("another-account.json");
        write(&second_account,r#"{"schema_version":1,"games":{"43":{"stick_deadzone_pct":29}}}"#);
        cache.refresh_at(&second_account,false,3,now+poll*2);
        assert!(cache.scope_current(3) && !cache.scope_current(2));
        assert!(!cache.store.games.contains_key(&42));
        assert_eq!(cache.store.games[&43].stick_deadzone_pct,29);
    }

    #[test]
    fn w52_runtime_config_invalid_document_retires_every_index_and_recovers() {
        let root=tempfile::tempdir().unwrap();
        let path=root.path().join(GAME_CONTROLLER_CONFIG_FILENAME);
        let scope=scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,&"a".repeat(64),
            Path::new("fixture-copy"), &serde_json::json!({"id":"fixture-A","backend":"SDL3",
                "vendor":1,"product":2,"generation":7,"epoch":"fixture"})).unwrap();
        let identity=w52_r5_scope(1);
        let mut bindings=vec![];
        assert!(NativeBindingGroup::set(42,&mut bindings,&scope,NativeSource::RightPadUp,Some(NativeTarget::A)));
        let mut axes=vec![];
        let base=ScopedAxisTuning::default();
        let tuned=ScopedAxisTuning{right_stick_gain_pct:175,right_pad_invert_y:true,..base};
        assert!(NativeAxisGroup::set(42,&mut axes,&scope,base,tuned));
        let valid=serde_json::json!({"schema_version":1,"games":{"42":{
            "stick_deadzone_pct":20,"active_action_set":1,"action_set_only":true,
            "action_set_scope":identity,"native_bindings":bindings,"native_axes":axes},
            "0":{"stick_deadzone_pct":22}}});
        let mut unknown=valid.clone();
        unknown["schema_version"]=2.into();
        let mut bad_typed=valid.clone();
        bad_typed["games"]["42"]["stick_deadzone_pct"]="broken".into();
        let mut bad_schema=valid.clone();
        bad_schema.as_object_mut().unwrap().remove("schema_version");
        let mut alias=valid.clone();
        alias["games"]["042"]=alias["games"]["42"].clone();
        let bad_docs=[b"{".to_vec(),unknown.to_string().into_bytes(),
            bad_typed.to_string().into_bytes(),bad_schema.to_string().into_bytes(),
            alias.to_string().into_bytes(),vec![0xff],vec![b' ';MAX_GAME_CONTROLLER_CONFIG_BYTES+1]];
        let mut cache=CachedGameControllerConfigs::default();
        let mut now=Instant::now();
        let poll=Duration::from_millis(GAME_CONFIG_RELOAD_POLL_MS);
        for bad in bad_docs {
            std::fs::write(&path,valid.to_string()).unwrap();
            cache.refresh_at(&path,false,1,now);
            assert!(cache.verified);
            assert_eq!(cache.store.games[&42].stick_deadzone_pct,20);
            assert!(!cache.store.games.contains_key(&0) && !cache.identities.contains_key(&0));
            assert!(cache.scoped_games.contains(&42) && cache.action_only_games.contains(&42));
            assert_eq!(cache.identities[&42],vec![valid["games"]["42"]["action_set_scope"].clone()]);
            assert_eq!(cache.native_groups[&42].len(),1);
            assert_eq!(cache.native_axes[&42].len(),1);
            assert!(ActionSetSummary::runtime_selection_readback(&path,42,&valid["games"]["42"]["action_set_scope"],1));
            cache.paddle_poll=Some((42,7,now));
            let generation=cache.readback_generation;

            now+=poll;
            std::fs::write(&path,bad).unwrap();
            cache.refresh_at(&path,false,1,now);
            assert!(!cache.verified && !matches!(cache.observed.as_ref(),Some(RuntimeConfigRead::Missing)));
            assert_ne!(cache.readback_generation,generation);
            assert!(cache.store.games.is_empty() && cache.scoped_games.is_empty()
                && cache.action_only_games.is_empty() && cache.identities.is_empty()
                && cache.native_groups.is_empty() && cache.native_axes.is_empty()
                && cache.paddle_poll.is_none());
            assert!(load_game_controller_configs_from_path(&path).games.is_empty());
            assert!(!ActionSetSummary::runtime_selection_readback(&path,42,&valid["games"]["42"]["action_set_scope"],1));
            now+=poll;
        }
        // A failure and later identical healthy content are distinct readback
        // generations. Recovery must not restore the prior runtime poll.
        std::fs::write(&path,valid.to_string()).unwrap();
        cache.refresh_at(&path,false,1,now);
        assert!(cache.verified && cache.native_groups.contains_key(&42) && cache.paddle_poll.is_none());

        // The existing optional-bank contract keeps unrelated valid manual
        // preferences but never resurrects the old invalidated native groups.
        let mut bad_optional=valid.clone();
        bad_optional["games"]["42"]["native_bindings"]=serde_json::json!({"not":"a bank"});
        bad_optional["games"]["42"]["native_axes"]=serde_json::json!({"not":"a bank"});
        std::fs::write(&path,bad_optional.to_string()).unwrap();
        cache.refresh_at(&path,false,1,now+poll);
        assert!(cache.verified && cache.store.games[&42].stick_deadzone_pct==20);
        assert!(cache.scoped_games.contains(&42) && cache.action_only_games.contains(&42));
        assert!(cache.native_groups.is_empty() && cache.native_axes.is_empty()
            && cache.paddle_poll.is_none());
    }

    #[test]
    fn w52_runtime_config_scoped_gyro_denial_survives_retirement_until_verified_replacement() {
        use crate::pads::gyro::GyroActivation;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(GAME_CONTROLLER_CONFIG_FILENAME);
        let mut scope = scoped_native_base(76561197960265729,1,42,&BindingChoice::Auto,
            &"a".repeat(64),Path::new("fixture-copy"),&serde_json::json!({
                "id":"fixture-A","backend":"SDL3","vendor":1,"product":2,
                "generation":7,"epoch":"fixture","gyro_source":"sdl3:7"})).unwrap();
        scope["gyro_set_version"]=1.into(); scope["set"]="A".into(); scope["index"]=0.into();
        let mut axes=vec![];
        let default=ScopedAxisTuning::default();
        let tuned=ScopedAxisTuning{gyro_mode:GyroBehaviorMode::AsMouse,
            gyro_gate:Some(ScopedGyroGate{activation:GyroActivation::ButtonHold,button_mask:0x0200}),
            ..default};
        assert!(NativeAxisGroup::set(42,&mut axes,&scope,default,tuned));
        let valid=serde_json::json!({"schema_version":1,"games":{"42":{
            "stick_deadzone_pct":20,"native_axes":axes}}});
        let mut cache=CachedGameControllerConfigs::default();
        let now=Instant::now();
        let refresh=|cache:&mut CachedGameControllerConfigs,doc:&serde_json::Value,revision|{
            std::fs::write(&path,doc.to_string()).unwrap();
            cache.refresh_at(&path,true,revision,now);
        };
        refresh(&mut cache,&valid,1);
        assert!(cache.verified && cache.invalid_gyro_sets.is_empty());
        assert_eq!(cache.native_axes[&42][0].tuning,tuned);
        let first=cache.readback_generation;
        // Bad typed content cannot authorize any native bank, yet losing a
        // previously witnessed scope must not enable an all-time legacy route.
        let mut invalid=valid.clone();
        invalid["games"]["42"]["stick_deadzone_pct"]="broken".into();
        let mut cold=CachedGameControllerConfigs::default();
        refresh(&mut cold,&invalid,1);
        assert!(!cold.verified && cold.native_axes.is_empty() && cold.invalid_gyro_sets.contains(&42));
        refresh(&mut cache,&invalid,1);
        assert!(!cache.verified && cache.native_axes.is_empty());
        assert!(cache.invalid_gyro_sets.contains(&42));
        assert_ne!(cache.readback_generation,first);
        cache.retire_projection();
        assert!(cache.invalid_gyro_sets.contains(&42));
        // A malformed marked bank (or opaque replacement of that bank)
        // preserves the denial, even with otherwise valid manual values.
        let mut malformed=valid.clone();
        malformed["games"]["42"]["native_axes"][0]["scope"]["gyro_set_version"]=2.into();
        refresh(&mut cache,&malformed,2);
        assert!(cache.verified && cache.native_axes.is_empty() && cache.invalid_gyro_sets.contains(&42));
        malformed["games"]["42"]["native_axes"]=serde_json::json!({"broken":true});
        refresh(&mut cache,&malformed,2);
        assert!(cache.verified && cache.native_axes.is_empty() && cache.invalid_gyro_sets.contains(&42));
        refresh(&mut cache,&valid,2);
        assert!(cache.verified && cache.invalid_gyro_sets.is_empty());
        assert_eq!(cache.native_axes[&42][0].tuning,tuned);
        // A healthy explicitly empty bank is a real removal, not failure.
        let mut removed=valid.clone();
        removed["games"]["42"]["native_axes"]=serde_json::json!([]);
        refresh(&mut cache,&removed,2);
        assert!(cache.verified && cache.native_axes.is_empty() && cache.invalid_gyro_sets.is_empty());
    }

    #[test]
    fn w52_runtime_config_primary_failure_does_not_borrow_legacy() {
        let root=tempfile::tempdir().unwrap();
        let primary=root.path().join(GAME_CONTROLLER_CONFIG_FILENAME);
        let legacy=root.path().join(GAME_CONTROLLER_CONFIGS_LEGACY_FILENAME);
        std::fs::write(&legacy,r#"{"schema_version":1,"games":{"42":{"stick_deadzone_pct":20}}}"#).unwrap();
        assert_eq!(game_controller_config_path_in(root.path()),legacy);
        let now=Instant::now();
        let mut cache=CachedGameControllerConfigs::default();
        cache.refresh_at(&legacy,false,3,now);
        assert!(cache.verified && cache.store.games.contains_key(&42));
        // Existing primary is not a readable regular file. Even though the
        // legacy document is fine, the explicitly preferred input is unknown.
        std::fs::create_dir(&primary).unwrap();
        assert_eq!(game_controller_config_path_in(root.path()),primary);
        cache.refresh_at(&primary,false,3,now);
        assert!(!cache.verified && cache.store.games.is_empty());
        assert!(matches!(cache.observed.as_ref(),Some(RuntimeConfigRead::Unavailable)));
        let absent=root.path().join("isolated-absent-fixture.json");
        cache.refresh_at(&absent,false,3,now);
        assert!(matches!(cache.observed.as_ref(),Some(RuntimeConfigRead::Missing)));
        assert!(cache.store.games.is_empty());
        assert_eq!(load_game_controller_configs_from_path(&legacy).games[&42].stick_deadzone_pct,20);
    }

    #[test]
    fn game_controller_config_loader_parses_schema_remaps_paddles_and_reloads_on_change() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("sir-game-ctrl-cfg-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(GAME_CONTROLLER_CONFIG_FILENAME);

        // Exact JSON shape written by controller_layout.rs (including extra fields ignored via serde default).
        let json_v1 = r#"{
            "schema_version": 1,
            "games": {
                "70300": {
                    "active_action_set": 1,
                    "gyro_behavior": "as_right_stick",
                    "stick_deadzone_pct": 20,
                    "trigger_curve": "hair_trigger",
                    "back_paddles": {
                        "l4": "A",
                        "r4": "B",
                        "l5": "L3",
                        "r5": "Unbound"
                    },
                    "radial_menu": { "enabled": false, "slots": ["Quick Save"] }
                }
            }
        }"#;
        std::fs::write(&path, json_v1).unwrap();

        let mut cache = CachedGameControllerConfigs::default();
        cache.refresh_if_stale(&path, true);
        let cfg = cache.store.games.get(&70300).expect("loaded game 70300");
        assert_eq!(cfg.stick_deadzone_pct, 20);
        assert!((cfg.stick_deadzone_f32() - 0.20).abs() < 1e-6);
        assert_eq!(cfg.trigger_curve, TriggerCurvePreset::HairTrigger);
        assert_eq!(cfg.gyro_behavior, GyroBehaviorMode::AsRightStick);

        // SDL3 paddle order: [R4, L4, R5, L5]
        assert_eq!(cfg.back_paddles.remap_buttons([true, false, false, false]), 0x2000); // R4 -> B
        assert_eq!(cfg.back_paddles.remap_buttons([false, true, false, false]), 0x1000); // L4 -> A
        assert_eq!(cfg.back_paddles.remap_buttons([false, false, true, false]), 0x0000); // R5 -> Unbound
        assert_eq!(cfg.back_paddles.remap_buttons([false, false, false, true]), 0x0040); // L5 -> L3
        assert_eq!(
            cfg.back_paddles.remap_buttons([true, true, false, true]),
            0x2000 | 0x1000 | 0x0040
        );

        // Modify file with different length/content -> guarded content cache reloads cleanly.
        let json_v2 = r#"{
            "schema_version": 1,
            "games": {
                "70300": {
                    "stick_deadzone_pct": 15,
                    "trigger_curve": "aggressive",
                    "back_paddles": { "l4": "X", "r4": "Y", "l5": "R3", "r5": "Screenshot" }
                }
            }
        }"#;
        std::fs::write(&path, json_v2).unwrap();
        cache.refresh_if_stale(&path, true);
        let cfg2 = cache.store.games.get(&70300).expect("reloaded game 70300");
        assert_eq!(cfg2.stick_deadzone_pct, 15);
        assert_eq!(cfg2.trigger_curve, TriggerCurvePreset::Aggressive);
        assert_eq!(cfg2.back_paddles.remap_buttons([false, true, false, false]), 0x4000); // L4 -> X
        assert_eq!(cfg2.back_paddles.remap_buttons([true, false, false, false]), 0x8000); // R4 -> Y
        assert_eq!(cfg2.back_paddles.remap_buttons([false, false, false, true]), 0x0080); // L5 -> R3
        assert_eq!(cfg2.back_paddles.remap_buttons([false, false, true, false]), 0x0000); // R5 -> Screenshot (non-XInput)

        let _ = std::fs::remove_dir_all(&dir);
    }

    const M49M_CAPTION_FIXTURE: &str = r##"
"controller_mappings" {
    "version" "3"
    "controller_type" "controller_xboxone"
    "localization" {
        "english" { "known" " " "#layer_caption" " Zoom " }
        "schinese" { "known" "探索模式" "layer_caption" "放大" "literal_key" "Not a title" }
    }
    "actions" {
        "explore" { "title" "#known" "future" "保留" }
        "missing" { "title" "#unknown_set" }
        "menu" { "title" " 菜单 · 試験 " }
        "#literal_key" { "vendor" "raw" }
    }
    "action_layers" {
        "zoom" { "title" "#layer_caption" }
        "no_translation" { "title" "#unknown_layer" }
    }
    "group" {
        "id" "9"
        "mode" "four_buttons"
        "inputs" {
            "button_a" { "activators" { "full_press" {
                "bindings" { "binding" "key_press Z" "binding" "key_press A" }
            } } }
        }
    }
    "preset" { "id" "0" "name" "explore" "group_source_bindings" { "9" "button_diamond active" } }
    "preset" { "id" "1" "name" "missing" }
    "preset" { "id" "2" "name" "menu" }
    "preset" { "id" "3" "name" "#literal_key" }
    "preset" { "id" "4" "name" "zoom" }
    "preset" { "id" "5" "name" "no_translation" }
    "vendor" { "key" "甲" "key" "乙" }
}
"##;

    #[test]
    fn m49m_captions_resolve_localization_and_fall_back_without_replacing_keys() {
        let (controller, sets) = parse_vdf_summary(M49M_CAPTION_FIXTURE);
        assert_eq!(controller, "controller_xboxone");
        let rows = sets.iter().map(|s| (s.name.as_str(), s.title.as_str(), s.is_layer))
            .collect::<Vec<_>>();
        assert_eq!(rows, [
            ("explore", "探索模式", false),
            ("missing", "missing", false),
            ("menu", " 菜单 · 試験 ", false),
            ("#literal_key", "#literal_key", false),
            ("zoom", "Zoom", true),
            ("no_translation", "no_translation", true),
        ]);
    }

    #[test]
    fn m49m_captions_leave_bytes_ordered_duplicate_bindings_and_startup_key_intact() {
        let document = LayoutDocument::parse(M49M_CAPTION_FIXTURE).unwrap();
        let bytes = document.write();
        let before = document.effective_legacy_startup_key();
        let input = document.mappings().path(&["group", "inputs", "button_a"]).unwrap();
        assert_eq!(vdf::controller::commands(input).collect::<Vec<_>>(), ["key_press Z", "key_press A"]);

        let (_, sets) = summarize_layout_document(&document);
        assert_eq!(sets[0].name, "explore");
        assert_eq!(sets[0].bindings[0].2, ["Key: Z", "Key: A"]);
        assert_eq!(before, Some("explore"));
        assert_eq!(document.effective_legacy_startup_key(), before);
        assert_eq!(document.mappings().path(&["actions", "explore"]).unwrap().str("title"), Some("#known"));
        assert_eq!(document.write(), bytes);
        assert_eq!(LayoutDocument::parse(&bytes).unwrap().write(), bytes);
    }

    #[test]
    fn w53_per_set_summary_collects_legacy_modes_and_preserves_gameactions() {
        let vdf = r##""controller_mappings"
{
	"version"		"3"
	"controller_type"		"controller_neptune"
	"actions" { "InGame" { "title" "In-Game" } "Menu" { "title" "Menu" } }
	"action_layers" { "Aim" { "title" "Aim Layer" } }
	"group" { "id" "0" "mode" "four_buttons" "inputs" {
		"button_a" { "activators" { "Full_Press" { "bindings" { "binding" "key_press KEY_SPACE, , " } } } }
		"button_b" { "activators" { "Full_Press" { "bindings" { "binding" "unassigned, , " } } } }
		"button_x" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame interact, Interact, " } } } }
	} }
	"group" { "id" "1" "mode" "joystick_move" "inputs" {
		"click" { "activators" { "Full_Press" { "bindings" { "binding" "pad L3, , " } } } }
	} }
	"group" { "id" "2" "mode" "joystick_move" "settings" { "output_joystick" "1" } "inputs" {
		"click" { "activators" { "Full_Press" { "bindings" { "binding" "pad R3, , " } } } }
	} }
	"group" { "id" "3" "mode" "relative_mouse" }
	"group" { "id" "4" "mode" "absolute_mouse" "inputs" {
		"click" { "activators" { "Full_Press" { "bindings" { "binding" "mouse_button RIGHT, , " } } } }
	} }
	"group" { "id" "5" "mode" "mouse_joystick" }
	"group" { "id" "6" "mode" "joystick_move" "gameactions" { "InGame" "Move" } }
	"group" { "id" "7" "mode" "absolute_mouse" "gameactions" { "Menu" "Cursor" } }
	"preset" { "id" "0" "name" "InGame" "group_source_bindings" {
		"0" "button_diamond active"
		"1" "left_joystick active"
		"2" "right_joystick active"
		"3" "gyro active"
		"4" "right_trackpad active"
		"5" "left_trackpad active"
	} }
	"preset" { "id" "1" "name" "Menu" "group_source_bindings" {
		"6" "left_joystick active"
		"7" "right_trackpad active"
	} }
	"preset" { "id" "2" "name" "Aim" "group_source_bindings" {
		"3" "right_joystick active"
	} }
}"##;
        let mut doc = LayoutDocument::parse(vdf).unwrap();
        doc.set_authored_ordinary_binding("InGame", None, Control::LB, Some(&Output::Unassigned)).unwrap();
        let (ct, sets) = parse_vdf_summary(&doc.write());
        assert_eq!(ct, "controller_neptune");
        assert_eq!(sets.len(), 3);

        let has = |set: &ActionSetSummary, src: &str, field: &str, expected: &[&str]| {
            set.bindings.iter().any(|(s, f, acts)| {
                s == src && f == field && acts.iter().map(String::as_str).collect::<Vec<_>>() == expected
            })
        };

        assert!(has(&sets[0], "left_joystick", "joystick_move", &["Pad: Left stick"]));
        assert!(has(&sets[0], "left_joystick", "click", &["Pad: L3"]));
        assert!(has(&sets[0], "right_joystick", "joystick_move", &["Pad: Right stick"]));
        assert!(has(&sets[0], "right_joystick", "click", &["Pad: R3"]));
        assert!(has(&sets[0], "gyro", "relative_mouse", &["Relative Mouse"]));
        assert!(has(&sets[0], "right_trackpad", "absolute_mouse", &["Relative Mouse"]));
        assert!(has(&sets[0], "right_trackpad", "click", &["Mouse: Right"]));
        assert!(has(&sets[0], "left_trackpad", "mouse_joystick", &["Relative Mouse"]));
        assert!(has(&sets[0], "button_diamond", "button_a", &["Key: Space"]));
        assert!(has(&sets[0], "button_diamond", "button_b", &["Unassigned"]));
        assert!(has(&sets[0], "button_diamond", "button_x", &["interact"]));
        assert!(has(&sets[0], "switch", "left_bumper", &["Unassigned"]));

        // Native gameactions must remain intact without legacy-mode duplication.
        assert!(has(&sets[1], "left_joystick", "joystick_move", &["Move"]));
        assert!(!has(&sets[1], "left_joystick", "joystick_move", &["Pad: Left stick"]));
        assert!(has(&sets[1], "right_trackpad", "absolute_mouse", &["Cursor"]));
        assert!(!has(&sets[1], "right_trackpad", "absolute_mouse", &["Relative Mouse"]));

        assert!(sets[2].is_layer);
        assert!(has(&sets[2], "right_joystick", "relative_mouse", &["Relative Mouse"]));
    }
}


// PAD-02: the editor writes only the selected managed Custom document;
// no Workshop, Steam user VDF, device or runtime action-set store is a target.
impl ActionSetSummary {
    /// Returns (new selection revision, canonical readback digest, stable preset key).
    pub fn add_custom_set(account: u32, app_id: AppId, expected_revision: u64,
        choice: &BindingChoice, expected_digest: &str, title: &str) -> Result<(u64,String,String),String> {
        Self::edit_custom_set(account,app_id,expected_revision,choice,expected_digest,|doc| doc.add_action_set(title))
    }

    pub fn rename_custom_set(account: u32, app_id: AppId, expected_revision: u64,
        choice: &BindingChoice, expected_digest: &str, set_key: &str, title: &str) -> Result<(u64,String,String),String> {
        Self::edit_custom_set(account,app_id,expected_revision,
            choice,expected_digest,|doc| {doc.rename_action_set(set_key,title)?; Ok(set_key.into())})
    }

    /// Changes the compiled Aurora legacy startup mapping in this layout only.
    /// None restores the original id-zero/first-preset rule. Does not activate a
    /// running Steam Input action set or change the selected binding choice.
    pub fn set_custom_legacy_startup_set(account: u32, app_id: AppId, expected_revision: u64,
        choice: &BindingChoice, expected_digest: &str, set_key: Option<&str>) -> Result<(u64,String),String> {
        Self::edit_custom_set(account,app_id,expected_revision,
            choice,expected_digest,|doc| {doc.set_legacy_startup_set(set_key)?; Ok(String::new())})
            .map(|(revision,digest,_)|(revision,digest))
    }

    /// Worker-only guarded private edit. The captured scope is (owner, login,
    /// app, selection revision, preferences revision). The callback may only
    /// read nonblocking lease/generation evidence; no UI or device side effect.
    fn guarded_private_edit(
        scope: (u64,u64,AppId,u64,u64), choice: &BindingChoice, digest: &str,
        live: impl Fn() -> bool, edit: impl FnOnce(&mut LayoutDocument) -> Result<String,&'static str>,
    ) -> Result<(u64,String,String),String> {
        let (owner, login, app, revision, preferences) = scope;
        let account = model::account_id(owner);
        if owner == 0 || login == 0 || account == 0 || app == 0 {
            return Err("private action edit scope unavailable".into());
        }
        let current = || live() && crate::preferences_revision() == preferences
            && inspection_book().try_lock().is_ok_and(|book| book.display_session_not_retired(owner, login));
        if !current() { return Err("private action edit retired".into()); }
        let (dir,name) = cursor_sets::custom_file(&crate::store::config_dir(), account, app, choice)?;
        let result = Self::edit_custom_set_cas(bindings_lock(), account, app, revision, choice, digest,
            &current, || dir.read(&name).map_err(|e| e.to_string()),
            |before,after| dir.replace_checked_guarded(&name,before,after,&current).map_err(|e| e.to_string()),
            edit)?;
        if result.0 == revision && !current() { return Err("private action edit retired".into()); }
        if result.0 != revision { crate::preferences_changed(); }
        Ok(result)
    }

    /// Match the captured native endpoint against its independently current
    /// producer route using the existing nonblocking native generation read.
    pub fn private_action_native_current(device:&serde_json::Value)->bool{
        crate::pads::native_action_generation(device).is_some()
    }

    /// Fresh nonblocking scoped selection check for an already-confirmed
    /// private edit/readback, never permission to select another document.
    pub fn private_action_selection_current(
        owner:u64, login:u64, app:AppId, revision:u64, choice:&BindingChoice,
    ) -> bool {
        owner != 0 && login != 0 && model::account_id(owner) != 0 && app != 0
            && inspection_book().try_lock().is_ok_and(|book| book.display_session_not_retired(owner,login))
            && bindings_lock().try_lock().is_ok_and(|s|
                s.revisions.get(&app).copied().unwrap_or(0)==revision && s.choices.get(&app)==Some(choice))
    }

    /// Read-only scope for updating a separate personal copy. Unlike private
    /// active-layout editing, an implicit Auto selection is valid here.
    pub fn personal_copy_selection_current(
        owner: u64, login: u64, app: AppId, revision: u64, choice: &BindingChoice,
    ) -> bool {
        owner != 0 && login != 0 && model::account_id(owner) != 0 && app != 0
            && inspection_book().try_lock().is_ok_and(|book| book.display_session_not_retired(owner, login))
            && bindings_lock().try_lock().is_ok_and(|s|
                s.revisions.get(&app).copied().unwrap_or(0) == revision
                    && s.choices.get(&app).unwrap_or(&BindingChoice::Auto) == choice)
    }

    /// The same existing constrained base-add/base-rename operation, with a
    /// final publication guard for a retained launcher confirmation.
    pub fn guarded_private_set_title(
        scope:(u64,u64,AppId,u64,u64), choice:&BindingChoice, digest:&str,
        key:Option<&str>, title:&str, live:impl Fn()->bool,
    ) -> Result<(u64,String,String),String> {
        Self::guarded_private_edit(scope,choice,digest,live,|doc| match key {
            Some(key)=>{doc.rename_action_set(key,title)?;Ok(key.into())},
            None=>doc.add_action_set(title),
        })
    }

    /// Same constrained layer add/rename/delete operations as the old editor.
    pub fn guarded_private_layer(
        scope:(u64,u64,AppId,u64,u64), choice:&BindingChoice, digest:&str,
        parent:&str, key:Option<&str>, title:Option<&str>, live:impl Fn()->bool,
    ) -> Result<(u64,String,String),String> {
        Self::guarded_private_edit(scope,choice,digest,live,|doc| match (key,title) {
            (None,Some(title))=>doc.add_authored_layer(parent,title),
            (Some(key),Some(title))=>{doc.rename_authored_layer(parent,key,title)?;Ok(key.into())},
            (Some(key),None)=>{doc.remove_authored_layer(parent,key)?;Ok(key.into())},
            (None,None)=>Err("invalid layer operation"),
        })
    }

    /// Same validated ordinary binding authoring, with final guard.
    pub fn guarded_private_ordinary(
        scope:(u64,u64,AppId,u64,u64), choice:&BindingChoice, digest:&str,
        parent:&str, layer:Option<&str>, control:Control, output:Option<&Output>,
        live:impl Fn()->bool,
    ) -> Result<(u64,String,String),String> {
        Self::guarded_private_edit(scope,choice,digest,live,|doc| {
            doc.set_authored_ordinary_binding(parent,layer,control,output)?;
            Ok(layer.unwrap_or(parent).into())
        })
    }

    /// Same private legacy startup operation, no live activation.
    pub fn guarded_private_startup(
        scope:(u64,u64,AppId,u64,u64), choice:&BindingChoice,digest:&str,
        key:Option<&str>, live:impl Fn()->bool,
    ) -> Result<(u64,String,String),String> {
        Self::guarded_private_edit(scope,choice,digest,live,|doc|{
            doc.set_legacy_startup_set(key)?;Ok(String::new())
        })
    }

    fn edit_custom_set(account: u32, app_id: AppId, expected_revision: u64,
        choice: &BindingChoice, expected_digest: &str,
        edit: impl FnOnce(&mut LayoutDocument) -> Result<String,&'static str>) -> Result<(u64,String,String),String> {
        let result = Self::edit_custom_set_in(&crate::store::config_dir(),bindings_lock(),account,app_id,
            expected_revision,choice,expected_digest,edit)?;
        if result.0 != expected_revision { crate::preferences_changed(); }
        Ok(result)
    }

    fn edit_custom_set_in(root: &Path, selections: &Mutex<Selections>, account: u32, app_id: AppId, expected_revision: u64,
        choice: &BindingChoice, expected_digest: &str,
        edit: impl FnOnce(&mut LayoutDocument) -> Result<String,&'static str>) -> Result<(u64,String,String),String> {
        let (dir, name) = cursor_sets::custom_file(root, account, app_id, choice)?;
        Self::edit_custom_set_cas(selections, account, app_id, expected_revision, choice, expected_digest,
            || true, || dir.read(&name).map_err(|e| e.to_string()),
            |before, after| dir.replace_checked(&name, before, after).map_err(|e| e.to_string()), edit)
    }

    // Shared raw-byte CAS for private Custom edits. Additional editor guards
    // must not reacquire the selection lock: they run again at publication.
    fn edit_custom_set_cas<T>(selections: &Mutex<Selections>, account: u32, app_id: AppId,
        expected_revision: u64, choice: &BindingChoice, expected_digest: &str,
        scope_current: impl Fn() -> bool, read: impl Fn() -> Result<String,String>,
        replace: impl FnOnce(&str,&[u8]) -> Result<(),String>,
        edit: impl FnOnce(&mut LayoutDocument) -> Result<T,&'static str>) -> Result<(u64,String,T),String> {
        let current = |s: &Selections| s.revisions.get(&app_id).copied().unwrap_or(0)==expected_revision
            && s.choices.get(&app_id)==Some(choice);
        if !matches!(choice, BindingChoice::Custom(_)) || account == 0 || app_id == 0 || expected_digest.len() != 64
            || !scope_current() || !current(&selections.lock().unwrap_or_else(|e|e.into_inner())) {
            return Err("action-set editor selection or scope changed".into());
        }
        let original = read()?;
        let old = LayoutDocument::parse(&original).map_err(|e|e.to_string())?;
        if layout_sha256(&old) != expected_digest { return Err("action-set layout changed; reopen the editor".into()); }
        let mut draft = old.clone();
        let key = edit(&mut draft).map_err(str::to_owned)?;
        let bytes = draft.write();
        let checked = LayoutDocument::parse(&bytes).map_err(|e|e.to_string())?;
        if checked != draft { return Err("action-set layout readback differs".into()); }
        let digest = layout_sha256(&checked);
        // Serialize the final comparison, atomic publish and revision update
        // against other saves and selection changes. Never reselect a stale copy.
        let mut guard = selections.lock().unwrap_or_else(|e|e.into_inner());
        if !current(&guard) || !scope_current() {
            return Err("action-set editor selection or scope changed".into());
        }
        if old == checked {
            if read()? != original { return Err("action-set layout changed".into()); }
            return Ok((expected_revision,digest,key));
        }
        let next = expected_revision.checked_add(1).ok_or("layout revision exhausted")?;
        replace(&original,bytes.as_bytes())?;
        guard.revisions.insert(app_id,next);
        Ok((next,digest,key))
    }
}


#[cfg(test)]
mod w42_private_action_set_tests {
    use super::*;

    #[test]
    fn w52_private_community_version_cas_keeps_newer_bytes_and_selection_isolated() {
        let root = tempfile::tempdir().unwrap();
        let selections = Mutex::new(Selections::default());
        let key = LayoutRequest { account: 654, app_id: 321, request_id: 1 };
        let id = 9;
        let mut a = LayoutDocument::parse(BuiltInTemplate::Gamepad.text()).unwrap();
        a.set_title("Fixture A");
        let mut b = a.clone();
        b.set_title("Fixture B");
        let mut c = b.clone();
        c.set_title("Fixture C");
        let capture = |key| CommunityCacheVersion::capture_in(root.path(), &selections, key, id, 100).unwrap();
        let first = capture(key);
        let late_create = capture(LayoutRequest { request_id: 2, ..key });
        let choice = first.publish_in(&selections, ||100, &a).unwrap();
        assert_eq!(choice, BindingChoice::Community(id));
        assert!(late_create.publish_in(&selections, ||100, &c).is_err());
        let dir = storage::Directory::open(root.path(), &["controller-bindings","654","321","community"], false).unwrap();
        assert_eq!(LayoutDocument::parse(&dir.read("9.vdf").unwrap()).unwrap(), a);

        let old = capture(LayoutRequest { request_id: 3, ..key });
        let newer = capture(LayoutRequest { request_id: 4, ..key });
        newer.publish_in(&selections, ||100, &b).unwrap();
        assert!(old.publish_in(&selections, ||100, &c).is_err());
        assert_eq!(LayoutDocument::parse(&dir.read("9.vdf").unwrap()).unwrap(), b);
        let stale = capture(LayoutRequest { request_id: 5, ..key });
        {
            let mut state = selections.lock().unwrap();
            state.revisions.insert(key.app_id, 2); // selection ABA, same displayed choice
        }
        assert!(stale.publish_in(&selections, ||100, &c).is_err());
        assert!(capture(LayoutRequest {request_id:6,..key}).publish_in(&selections, ||101, &c).is_err());
        {
            let mut state = selections.lock().unwrap();
            state.choices.insert(key.app_id, choice.clone());
            state.revisions.insert(key.app_id, 3);
        }
        assert!(capture(LayoutRequest {request_id:7,..key}).publish_in(&selections, ||100, &c).is_err(),
            "an old request cannot silently replace an already selected version");
        assert_eq!(capture(LayoutRequest {request_id:8,..key}).publish_in(&selections, ||100, &b).unwrap(), choice);
        assert_eq!(LayoutDocument::parse(&dir.read("9.vdf").unwrap()).unwrap(), b);
        assert!(!root.path().join("controller-bindings/655/321/community/9.vdf").exists());
        assert!(!root.path().join("controller-bindings/654/322/community/9.vdf").exists());
        assert_eq!(selections.lock().unwrap().revisions.get(&key.app_id), Some(&3));
    }

    #[test]
    fn w42_private_custom_add_rename_reload_conflict_and_no_side_effects() {
        // No global selections, preferences, devices, Steam or user directories.
        let root = std::env::temp_dir().join(format!("w42-private-{}",crate::ipc::os_random_hex(16)));
        let (account, app) = (654_u32,321_u32);
        let dir = storage::Directory::open(&root,&["controller-bindings","654","321","custom"],true).unwrap();
        let id = LayoutId("12345678901234567890123456789012".into());
        let file = format!("{}.vdf",id.0);
        let choice = BindingChoice::Custom(id);
        let raw = r#""controller_mappings" { "preset" { "id" "0" "name" "Default" } }"#;
        dir.commit(&file,raw.as_bytes()).unwrap();
        let doc = LayoutDocument::parse(raw).unwrap();
        let digest = layout_sha256(&doc);
        let selections = Mutex::new(Selections::default());
        selections.lock().unwrap().choices.insert(app,choice.clone());
        let (rev,d2,key) = ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,0,&choice,&digest,
            |d| d.add_action_set("Vehicle")).unwrap();
        assert_eq!(rev,1);
        let (_,shown) = parse_vdf_summary(&dir.read(&file).unwrap());
        assert_eq!(shown.iter().map(|s|s.title.as_str()).collect::<Vec<_>>(),["Default","Vehicle"]);
        assert_eq!(shown[1].name,key);
        let (rev,d3,_) = ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&d2,
            |d| {d.rename_action_set(&key,"Drive")?; Ok(key.clone())}).unwrap();
        let rebound = LayoutDocument::parse(&dir.read(&file).unwrap()).unwrap();
        assert_eq!(layout_sha256(&rebound),d3);
        assert_eq!(rebound.editable_action_sets().unwrap()[1],(key.clone(),"Drive".to_owned()));
        let (rev,d4,_) = ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&d3,
            |d| {d.set_legacy_startup_set(Some(&key))?; Ok(key.clone())}).unwrap();
        let saved = dir.read(&file).unwrap();
        assert_eq!(LayoutDocument::parse(&saved).unwrap().custom_legacy_startup_set(),Some(key.as_str()));
        let same = ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&d4,
            |d| {d.rename_action_set(&key,"Drive")?; Ok(key.clone())}).unwrap();
        assert_eq!(same.0,rev);
        // Stale digest and a read-only source both fail before any write.
        assert!(ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&digest,
            |d| d.add_action_set("Stale")).is_err());
        assert!(ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&BindingChoice::Auto,&d4,
            |d| d.add_action_set("Not private")).is_err());
        assert_eq!(dir.read(&file).unwrap(),saved);
        // A selection change during editing must not be undone by the writer.
        assert!(ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&d4,|d| {
            selections.lock().unwrap().choices.remove(&app);
            d.add_action_set("Late")
        }).is_err());
        assert!(!selections.lock().unwrap().choices.contains_key(&app));
        assert_eq!(dir.read(&file).unwrap(),saved);
        selections.lock().unwrap().choices.insert(app,choice.clone());
        // Simulated intervening write to this synthetic file: a failed publish
        // must preserve the other author's bytes and leave no staged file.
        assert!(ActionSetSummary::edit_custom_set_in(&root,&selections,account,app,rev,&choice,&d4,|d| {
            dir.commit(&file,raw.as_bytes()).unwrap();
            d.add_action_set("Race")
        }).is_err());
        assert_eq!(dir.read(&file).unwrap(),raw);
        assert_eq!(selections.lock().unwrap().revisions.get(&app),Some(&rev));
        assert_eq!(std::fs::read_dir(&dir.path).unwrap().count(),1);
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn w52_trigger_analog_scoped_sparse_roundtrip_collision_and_gyro_denial() {
    use NativeTriggerOutput::*;
    let old=ScopedAxisTuning::default();
    let legacy=serde_json::to_value(old).unwrap();
    assert!(legacy.get("left_trigger").is_none() && legacy.get("right_trigger").is_none());
    assert_eq!(serde_json::from_value::<ScopedAxisTuning>(legacy).unwrap(),old);
    let scope=serde_json::json!({"scope_version":2,"owner":7,"login_epoch":2,"account":7,
        "game":42,"choice":BindingChoice::Auto,"layout_sha256":"b".repeat(64),"copy_sha256":"c".repeat(64),
        "device":{"backend":"SDL3","id":"fixture","generation":3,"epoch":"fixture","vendor":1,"product":2},
        "set":"Action","index":1});
    let mut next=old; next.left_trigger.output=Rt;
    assert!(!next.valid());
    next.right_trigger.output=Lt;
    next.left_trigger.start_pct=Some(15);next.left_trigger.end_pct=Some(90);
    assert!(next.valid() && next.trigger_adjusted() && !next.axis_adjusted_without_triggers());
    let mut groups=Vec::new();
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,old,next));
    assert_eq!(NativeAxisGroup::desired(42,&groups,&scope),Some(next));
    let restored:Vec<NativeAxisGroup>=serde_json::from_value(serde_json::to_value(&groups).unwrap()).unwrap();
    assert_eq!(restored,groups);
    let mut other=scope.clone();other["set"]="Other".into();other["index"]=2.into();
    assert_eq!(NativeAxisGroup::desired(42,&groups,&other),Some(old));
    assert!(!NativeAxisGroup::set(42,&mut groups,&scope,old,old));
    let mut invalid=next;invalid.left_trigger.end_pct=Some(15);
    assert!(!NativeAxisGroup::set(42,&mut groups,&scope,next,invalid));
    let mut imu=scope.clone();imu["device"]["gyro_source"]="sdl".into();imu["gyro_set_version"]=1.into();
    assert!(!NativeAxisGroup::set(42,&mut groups,&imu,old,next));
    assert!(NativeAxisGroup::set(42,&mut groups,&scope,next,old));
    assert!(groups.is_empty());
}

#[test]
fn w52_touch_sources_sparse_legacy_and_exact_scoped_readback(){
    use NativeTouchMode::*;
    let old=ScopedAxisTuning::default();
    let json=serde_json::to_value(old).unwrap();
    assert!(json.get("touch_modes").is_none());
    assert_eq!(serde_json::from_value::<ScopedAxisTuning>(json).unwrap(),old);
    assert_eq!(NativeSource::ROWS.len(),20);
    assert_eq!(NativeSource::ROWS.into_iter().chain(NativeSource::SINGLE).count(),26);
    assert_eq!(NativeSource::all().count(),28);
    assert_eq!(NativeSource::RightPadRight as u8,19);
    assert_eq!(NativeSource::SinglePadClick as u8,20);
    assert_eq!(NativeSource::SinglePadRight as u8,25);
    let scope=serde_json::json!({"scope_version":2,"owner":7,"login_epoch":2,"account":7,
        "game":42,"choice":BindingChoice::Auto,"layout_sha256":"b".repeat(64),"copy_sha256":"c".repeat(64),
        "device":{"backend":"SDL3","id":"fixture","generation":3,"epoch":"fixture","vendor":1,"product":2}});
    let mut legacy=scope.clone();legacy.as_object_mut().unwrap().remove("scope_version");
    let mut bindings=Vec::new();
    assert!(!NativeBindingGroup::set(42,&mut bindings,&legacy,NativeSource::SinglePadClick,Some(NativeTarget::A)));
    assert!(bindings.is_empty());
    for source in NativeSource::all(){
        assert!(NativeBindingGroup::set(42,&mut bindings,&scope,source,Some(NativeTarget::A)));
    }
    assert_eq!(bindings[0].entries.len(),NativeSource::COUNT);
    assert_eq!(bindings[0].entries.keys().filter(|s|!s.is_stick_ring()).count(),26);
    let raw=serde_json::to_string(&bindings).unwrap();
    assert_eq!(serde_json::from_str::<Vec<NativeBindingGroup>>(&raw).unwrap(),bindings);
    let mut axes=Vec::new();
    let mode=ScopedAxisTuning{touch_modes:[Directions,RightStick,Inherit],..old};
    assert!(NativeAxisGroup::set(42,&mut axes,&scope,old,mode));
    assert_eq!(NativeAxisGroup::desired(42,&axes,&scope),Some(mode));
    let persisted=serde_json::to_value(&axes).unwrap();
    let restored:Vec<NativeAxisGroup>=serde_json::from_value(persisted).unwrap();
    assert_eq!(NativeAxisGroup::desired(42,&restored,&scope),Some(mode));
    let mut changed=scope.clone();changed["device"]["generation"]=4.into();
    assert_eq!(NativeAxisGroup::desired(42,&axes,&changed),Some(old));
    assert!(!NativeAxisGroup::set(42,&mut axes,&scope,old,old));
    let invalid=ScopedAxisTuning{touch_modes:[RightStick,Inherit,Inherit],..old};
    assert!(!NativeAxisGroup::set(42,&mut axes,&scope,mode,invalid));
    assert!(NativeAxisGroup::set(42,&mut axes,&scope,mode,old));
    assert!(axes.is_empty());
}


#[cfg(test)]
#[test]
fn w52_stick_ring_wire_slots_preserve_old_sparse_bindings_and_scoped_commands(){
    use NativeSource as S;
    use NativeTarget as T;
    assert_eq!(S::LeftStickRing as u8,26);
    assert_eq!(S::RightStickRing as u8,27);
    for (i, source) in S::all().enumerate() {
        assert_eq!(source as usize,i);
        assert_eq!(source.bit(),1u32<<i);
    }
    assert_eq!(S::COUNT,28);
    let scope=serde_json::json!({"scope_version":2,"owner":7,"login_epoch":2,"account":7,
        "game":42,"choice":BindingChoice::Auto,"layout_sha256":"b".repeat(64),"copy_sha256":"c".repeat(64),
        "device":{"backend":"SDL3","id":"fixture","generation":3,"epoch":"fixture","vendor":1,"product":2}});
    let mut legacy=scope.clone();legacy.as_object_mut().unwrap().remove("scope_version");
    let mut groups=Vec::new();
    assert!(NativeBindingGroup::set(42,&mut groups,&scope,S::SinglePadRight,Some(T::X)));
    let old=groups.clone();
    let old_wire=serde_json::to_string(&old).unwrap();
    assert_eq!(serde_json::from_str::<Vec<NativeBindingGroup>>(&old_wire).unwrap(),old);
    for source in S::RINGS {
        assert!(!NativeBindingGroup::set(42,&mut groups,&legacy,source,Some(T::A)));
    }
    assert_eq!(groups,old);
    assert!(NativeBindingGroup::set(42,&mut groups,&scope,S::LeftStickRing,Some(T::A)));
    let program=NativeCommandProgram{commands:vec![NativeCommand{id:1,target:T::B,
        activator:NativeActivator::Press,subcommands:vec![]}]};
    assert!(NativeBindingGroup::set_commands(42,&mut groups,&scope,S::RightStickRing,
        NativeCommandEdit::Program(program.clone())));
    assert_eq!(groups[0].entries.get(&S::SinglePadRight),Some(&T::X));
    assert_eq!(groups[0].entries.get(&S::LeftStickRing),Some(&T::A));
    assert_eq!(groups[0].commands.get(&S::RightStickRing),Some(&program));
    let wire=serde_json::to_string(&groups).unwrap();
    assert!(wire.contains("left_stick_ring") && wire.contains("right_stick_ring"));
    assert_eq!(serde_json::from_str::<Vec<NativeBindingGroup>>(&wire).unwrap(),groups);
    assert!(NativeBindingGroup::set(42,&mut groups,&scope,S::LeftStickRing,None));
    assert!(NativeBindingGroup::set_commands(42,&mut groups,&scope,S::RightStickRing,NativeCommandEdit::Inherit));
    assert_eq!(groups,old);
}

#[cfg(test)]
#[test]
fn m29ye_trigger_only_curve_produces_no_unrelated_stick_override(){
    use TriggerCurvePreset::*;
    let cfg:GameControllerRuntimeConfig=serde_json::from_str(r#"{"active_action_set":2,"trigger_curve_override":"linear"}"#).unwrap();
    assert_eq!(cfg.effective_trigger_curve(true),Some(Linear));assert_eq!(cfg.effective_stick_deadzone(true),None);
    let legacy:GameControllerRuntimeConfig=serde_json::from_str(r#"{"stick_deadzone_pct":25,"trigger_curve":"relaxed"}"#).unwrap();
    assert_eq!(legacy.effective_trigger_curve(false),Some(Relaxed));
    let inherited=GameControllerRuntimeConfig{trigger_curve_override:Some(Inherit),..legacy};
    assert_eq!(inherited.effective_trigger_curve(false),None);
    assert_eq!(inherited.effective_stick_deadzone(false),Some(0.25));
}


#[cfg(test)]
mod m48h_native_parse_tests {
    use super::*;
    use serde_json::json;
    fn scoped(app: AppId) -> serde_json::Value {
        json!({"scope_version":2,"owner":model::account_to_steam_id(7),"account":7,
            "login_epoch":1,"game":app,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),
            "copy_sha256":"b".repeat(64),"device":{"id":"offline","backend":"SDL3","vendor":1,
            "product":2,"generation":1,"epoch":"offline"},"future_scope":{"opaque":[1,true,null]}})
    }
    fn group(app: AppId) -> Vec<NativeBindingGroup> {
        let mut groups=vec![];
        assert!(NativeBindingGroup::set(app,&mut groups,&scoped(app),NativeSource::LtFull,Some(NativeTarget::B)));
        let program=NativeCommandProgram {commands:vec![NativeCommand{id:1,target:NativeTarget::A,
            activator:NativeActivator::Press,subcommands:vec![]}]};
        assert!(NativeBindingGroup::set_commands(app,&mut groups,&scoped(app),NativeSource::RtFull,
            NativeCommandEdit::Program(program)));
        groups
    }
    fn doc(a:&str,b:&str)->String {
        format!("{{\"schema_version\":1,\"future_top\":{{\"v\":true}},\"games\":{{\"42\":{{\"active_action_set\":3,\"manual_extension\":{{\"r\":7}},\"native_bindings\":{a}}},\"43\":{{\"native_bindings\":{b}}}}}}}")
    }
    #[test]
    fn m48h_duplicate_native_sources_do_not_confirm_or_retire_manual_sibling() {
        let a=group(42);let b=group(43);
        let aw=serde_json::to_string(&a).unwrap();let bw=serde_json::to_string(&b).unwrap();
        assert!(NativeBindingGroup::matches_readback(&doc(&aw,&bw),42,&a));
        let program=serde_json::to_string(&a[0].commands[&NativeSource::RtFull]).unwrap();
        let command_pair=format!("\"rt_full\":{program}");
        assert!(aw.contains(&command_pair));
        let dup=aw.replacen(&command_pair,&format!("{command_pair},\"rt\\u005ffull\":{program}"),1);
        let entry_wire=serde_json::to_string(&a[0].entries).unwrap();
        let inner=&entry_wire[1..entry_wire.len()-1];
        let dup_entry=aw.replacen(&entry_wire,&format!("{{{inner},{inner}}}"),1);
        let dup_scope=aw.replacen("\"game\":42","\"game\":42,\"gam\\u0065\":42",1);
        for bad in [&dup,&dup_entry,&dup_scope] {
            assert_ne!(bad,&aw);
            assert!(serde_json::from_str::<Vec<NativeBindingGroup>>(bad).is_err());
            let raw=doc(bad,&bw);
            assert!(!NativeBindingGroup::matches_readback(&raw,42,&a));
            assert!(!NativeBindingGroup::matches_readback(&raw,42,&[]));
            assert!(NativeBindingGroup::matches_readback(&raw,43,&b));
            let projected=controller_binding_document(&raw).unwrap();
            assert_eq!(projected["games"]["42"]["native_bindings"],serde_json::Value::Null);
            assert_eq!(projected["games"]["42"]["active_action_set"],3);
            assert_eq!(projected["games"]["42"]["manual_extension"]["r"],7);
            assert_eq!(projected["future_top"]["v"],true);
        }

        let mut menu = a.clone();
        assert!(NativeBindingGroup::set_menu(42,&mut menu,&scoped(42),NativeMenuPage::Radial,
            Some(NativeMenuBinding {source:None,targets:vec![NativeTarget::A,NativeTarget::B,NativeTarget::X,NativeTarget::Y]})));
        let mw=serde_json::to_string(&menu).unwrap();
        let map=serde_json::to_string(&menu[0].menus).unwrap();
        let inner=&map[1..map.len()-1];
        let duplicate_menu=mw.replacen(&map,&format!("{{{inner},{inner}}}"),1);
        assert_ne!(duplicate_menu,mw);
        assert!(serde_json::from_str::<Vec<NativeBindingGroup>>(&duplicate_menu).is_err());
        assert!(!NativeBindingGroup::matches_readback(&doc(&duplicate_menu,&bw),42,&menu));
        assert!(NativeBindingGroup::matches_readback(&doc(&duplicate_menu,&bw),43,&b));
        let raw=doc(&aw,&bw).replacen(&format!("\"native_bindings\":{aw}"),
            &format!("\"native_bindings\":{aw},\"native_bindings\":[]"),1);
        assert!(!NativeBindingGroup::matches_readback(&raw,42,&[]));
        assert!(NativeBindingGroup::matches_readback(&raw,43,&b));
    }

    #[test]
    fn m48h_unknown_group_and_malformed_entry_are_not_empty_readback() {
        let a=group(42);
        let mut wire=serde_json::to_value(&a).unwrap();
        // Open-ended scope metadata remains exactly preserved; an unknown
        // group extension, unlike a scope value, would be lost on typed save.
        assert_eq!(NativeBindingGroup::from_entry(42,&json!({"native_bindings":wire})),Some(a.clone()));
        wire[0]["unknown_native_extension"]=json!({"opaque":17});
        assert!(NativeBindingGroup::from_entry(42,&json!({"native_bindings":wire})).is_none());
        assert!(NativeBindingGroup::from_entry(42,&json!([])).is_none());
        assert!(NativeBindingGroup::from_entry(42,&json!(null)).is_none());
        assert_eq!(NativeBindingGroup::from_entry(42,&json!({"manual_extension":true})),Some(vec![]));
        assert!(!NativeBindingGroup::matches_readback(r#"{"schema_version":1,"games":{"42":null}}"#,42,&[]));
        assert!(!NativeBindingGroup::matches_readback(r#"{"schema_version":1,"games":{"42":{"native_bindings":null}}}"#,42,&[]));
        for bad in [
            r#"{"schema_version":1,"schema_version":1,"games":{"42":{}}}"#,
            r#"{"schema_version":1,"games":{"42":{},"42":{}}}"#,
            r#"{"schema_version":1,"games":{"042":{},"42":{}}}"#,
            r#"{"schema_version":1,"games":{"42":{"active_action_set":0,"active_action_set":1}}}"#,
            r#"{"schema_version":1,"games":{"42":{}}} {}"#,
        ] {
            assert!(controller_binding_document(bad).is_none());
            assert!(!NativeBindingGroup::matches_readback(bad,42,&[]));
        }
    }

    #[test]
    fn m48h_runtime_keeps_manual_config_when_native_bank_is_ambiguous() {
        let a=group(42);let b=group(43);
        let aw=serde_json::to_string(&a).unwrap();let bw=serde_json::to_string(&b).unwrap();
        let duplicate=aw.replacen("\"game\":42","\"game\":42,\"game\":42",1);
        let (projected,store)=parse_runtime_config(&doc(&duplicate,&bw)).unwrap();
        assert_eq!(store.games[&42].active_action_set,3);
        assert!(NativeBindingGroup::from_entry(42,&projected["games"]["42"]).is_none());
        assert_eq!(NativeBindingGroup::from_entry(43,&projected["games"]["43"]),Some(b));
    }
}
