//! Read-only controller-layout page. The separate Local layouts editor owns
//! all settings mutations; this page owns one cancellable display-only reader.
#[path = "controller_layout/view_only.rs"]
mod view_only;

use super::{BigPicture, Frame, Page, paint};

use crate::bigpicture::{Dir, Press, handoff};
use crate::odin_resume::{Input, InputStamp};
use client::{BindingChoice, LayoutDocument, pads::templates::GameControllerLayout};
use egui::{Context, Id, Rect, Ui};
use model::{AppId, SteamId};
use client::pads::{NativeActivator, ScopedGyroGate, gyro::{GyroActivation, activation_buttons}};
use i18n::t;
use std::path::PathBuf;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};
use ui::widgets as w;

use view_only::{ReadOnlyVisit, ViewLayoutIntent, ViewLayoutSnapshot, ViewSelection, ViewSurface};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::controller_layout::SavedGyroViewConfig;
// The native editor is not linked on Windows headless test hosts. They
// exercise the same typed display projection with synthetic witnesses.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
struct SavedGyroViewConfig;

/// The layout document is the authenticated result of the single existing
/// read flight; parsing/hashing is not repeated on the UI's render path.
pub(super) struct ResolvedGyroViewDocument {
    pub(super) document:LayoutDocument,
    pub(super) digest:String,
    pub(super) sets:Vec<client::ActionSetSummary>,
}
impl ResolvedGyroViewDocument {
    pub(super) fn new(doc:&LayoutDocument)->Self{
        use sha2::{Digest,Sha256};
        let encoded=doc.write();
        let (_,sets)=client::parse_vdf_summary(&encoded);
        Self{document:doc.clone(),digest:format!("{:x}",Sha256::digest(encoded.as_bytes())),sets}
    }
}

// Shared pure presentation for both the editable native controller layout
// and the read-only sheet compiled on headless hosts. No editor authority
// crosses this module boundary.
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
        Some(g) if g.activation.requires_button()=>{
            let button=activation_buttons().iter().find(|(_,mask)|*mask==g.button_mask).map(|(label,_)|i18n::tr(label)).unwrap_or(t!("Unknown"));
            format!("{}: {}",i18n::tr(activation_caption_key(g.activation)),button)
        }
        Some(g)=>i18n::tr(activation_caption_key(g.activation)).into(),
    }
}
/// Typed projection of the saved record, never of actual applied output.
#[derive(Clone,Debug,PartialEq,Eq)]
pub(super) struct SavedGyroView {
    pub(super) scope:serde_json::Value,
    pub(super) direct:Option<client::pads::ScopedAxisTuning>,
    pub(super) inherited_device:Option<client::pads::ScopedGyroMode>,
}
impl SavedGyroView {
    #[cfg(test)]
    pub(super) fn test_projection(scope:serde_json::Value,direct:Option<client::pads::ScopedAxisTuning>,inherited_device:Option<client::pads::ScopedGyroMode>)->Self{
        Self{scope,direct,inherited_device}
    }

    pub(super) fn matches_preset(&self,owner:SteamId,game:AppId,choice:&BindingChoice,
        digest:&str,index:usize,name:&str)->bool{
        self.scope.get("owner").and_then(|v|v.as_u64())==Some(owner)
            && self.scope.get("game").and_then(|v|v.as_u64())==Some(u64::from(game))
            && self.scope.get("choice").and_then(|v|serde_json::from_value::<BindingChoice>(v.clone()).ok()).as_ref()==Some(choice)
            && self.scope.get("layout_sha256").and_then(|v|v.as_str())==Some(digest)
            && self.scope.get("gyro_set_version").and_then(|v|v.as_u64())==Some(1)
            && self.scope.get("index").and_then(|v|v.as_u64())==Some(index as u64)
            && self.scope.get("set").and_then(|v|v.as_str())==Some(name)
    }
}



/// Display-only receipt from the already-authenticated saved record. Never enters
/// the edit or runtime route; a device/copy may not borrow another group's commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedNativeCommands {
    key: Id,
    owner: SteamId,
    game: AppId,
    choice: BindingChoice,
    digest: String,
    preset: (usize, String),
    programs: std::collections::BTreeMap<client::pads::NativeSource, client::pads::NativeCommandProgram>,
}
impl SavedNativeCommands {
    pub(super) fn from_groups(exact: &serde_json::Value, groups: &[client::pads::NativeBindingGroup]) -> Option<Self> {
        let mut matched = groups.iter().filter(|group| &group.scope == exact);
        let group = matched.next()?;
        let game = AppId::try_from(exact.get("game")?.as_u64()?).ok()?;
        if matched.next().is_some() || group.commands.is_empty()
            || !client::pads::NativeBindingGroup::validate(game, std::slice::from_ref(group)) { return None; }
        Some(Self {
            key: Id::new(("native-view-bank", exact.to_string())),
            owner: exact.get("owner")?.as_u64()?, game,
            choice: serde_json::from_value(exact.get("choice")?.clone()).ok()?,
            digest: exact.get("layout_sha256")?.as_str()?.into(),
            preset: (usize::try_from(exact.get("index")?.as_u64()?).ok()?, exact.get("set")?.as_str()?.into()),
            programs: group.commands.clone(),
        })
    }
}

pub(super) fn native_activator_label(activator: NativeActivator) -> &'static str {
    match activator {
        NativeActivator::Press => t!("Regular press"),
        NativeActivator::LongPress { .. } => t!("Long press"),
        NativeActivator::DoublePress { .. } => t!("Double press"),
        NativeActivator::HoldRepeat { .. } => t!("Hold to repeat"),
    }
}
pub(super) fn native_activator_timing(a: NativeActivator) -> Option<u16> {
    match a {
        NativeActivator::Press => None,
        NativeActivator::LongPress { hold_ms } => Some(hold_ms),
        NativeActivator::DoublePress { window_ms } => Some(window_ms),
        NativeActivator::HoldRepeat { period_ms } => Some(period_ms),
    }
}

/// Typed current effective saved rear bank. A digest + unique preset is a
/// scoped saved overlay; neither is present only for a proven Missing Auto
/// source. Labels follow UI L4/R4/L5/R5 order, never raw SDL ordinals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EffectiveRearView {
    pub(super) digest: Option<String>,
    pub(super) preset: Option<(usize, String)>,
    pub(super) labels: [Option<String>; 4],
    pub(super) unsupported: [bool;4],
    // Internal exact NativeEndpoint representation; never painted/serialized.
    pub(super) device_key: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RearViewReadback {
    #[default]
    Unknown,
    NotSaved,
    ReadUnavailable,
    SavedUnverified,
    ScopeUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewVisit {
    owner: SteamId,
    game: AppId,
    opened: u64,
}

/// Actual selected installation from the existing detail-page accessor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectedInstallation {
    pub(super) path: PathBuf,
    version: String,
}

pub(super) fn selected_installation(bp: &BigPicture, f: &Frame, game: AppId) -> Option<SelectedInstallation> {
    let selected = bp.installation(f.app, game)?;
    if selected.install_dir.as_os_str().is_empty() { return None; }
    // Exactly one observed record must agree with the selected copy. Do not
    // substitute the first AppID match on another Steam library volume.
    let mut exact = f.app.local.games.iter().filter(|entry| entry.app_id == game
        && entry.install_dir == selected.install_dir
        && entry.library == selected.library && entry.last_updated == selected.last_updated
        && entry.state == selected.state);
    exact.next()?;
    if exact.next().is_some() { return None; }
    Some(SelectedInstallation { path: selected.install_dir.clone(),
        version: format!("{:?}/{:?}/{:?}", selected.library, selected.last_updated, selected.state) })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ViewOrigin {
    visit: ViewVisit,
    wake: Option<InputStamp>,
    preference_revision: u64,
    binding_revision: u64,
    actor_login: u64,
    ui_login: u64,
    online: bool,
    root: PathBuf,
    install: Option<SelectedInstallation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ViewMenu {
    pub(super) enabled: bool,
    pub(super) slots: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ViewConfig {
    pub(super) radial_menu: ViewMenu,
    pub(super) touch_menu: ViewMenu,
}

struct Assets {
    origin: ViewOrigin,
    choice: BindingChoice,
    document: Option<LayoutDocument>,
    template: Option<GameControllerLayout>,
    cfg: Option<ViewConfig>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadKey {
    origin: ViewOrigin,
    choice: BindingChoice,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadState {
    Checking,
    Missing,
    Failed,
    Preview,
    Ready,
}

impl ReadState {
    fn caption(self) -> Option<&'static str> {
        match self {
            Self::Checking => Some(i18n::t!("Checking layout")),
            Self::Missing => Some(i18n::t!("No source layout")),
            Self::Failed => Some(i18n::t!("Source layout unavailable")),
            Self::Preview => None, // body explicitly labels the local parsed preview
            Self::Ready => None,
        }
    }
}

struct ReadPayload {
    document: Result<Option<LayoutDocument>, ()>,
    local_preview: Option<LayoutDocument>,
    template: Option<GameControllerLayout>,
    cfg: Option<ViewConfig>,
    gyro_cfg: Result<Option<SavedGyroViewConfig>, ()>,
}

const VIEW_READ_DEADLINE: Duration = Duration::from_secs(10);

struct ReadFlight {
    key: ReadKey,
    started: Instant,
    retired: Arc<AtomicBool>,
    result: mpsc::Receiver<ReadPayload>,
}

// This fingerprint is only a retirement witness for an already-open view.
// The IDs/epochs are local producer identities, NOT Steam controller serials.
#[derive(Clone,Debug,PartialEq,Eq)]
struct ViewDevices(Vec<(String, &'static str, u16, u16, Option<u32>, client::pads::ConnectionKind)>);
impl ViewDevices {
    fn from_snapshot(snapshot:&client::DetectionSnapshot)->Self {
        let mut devices:Vec<_>=snapshot.controllers.iter().map(|pad|
            (pad.id.clone(),pad.backend,pad.vendor_id,pad.product_id,
             client::ActionSetSummary::input_action_device_generation(&pad.id).filter(|g| *g != 0),
             pad.connection)).collect();
        devices.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Self(devices)
    }

    fn generation(&self, id: &str) -> Option<u32> {
        let mut matches = self.0.iter().filter(|pad| pad.0 == id);
        let generation = matches.next()?.4?;
        (generation != 0 && matches.next().is_none()).then_some(generation)
    }

    /// Unique entry for an explicitly selected pad with a fresh nonzero
    /// generation that is not duplicated by any other entry in this roster.
    fn selected_entry(
        &self, id: &str, generation: u32,
    ) -> Option<&(String, &'static str, u16, u16, Option<u32>, client::pads::ConnectionKind)> {
        if generation == 0 { return None; }
        let mut matches = self.0.iter().filter(|pad| pad.0 == id);
        let pad = matches.next()?;
        if matches.next().is_some() || pad.4 != Some(generation) { return None; }
        (self.0.iter().filter(|other| other.4 == Some(generation)).count() == 1).then_some(pad)
    }

    /// Visual continuity for an explicitly selected pad ignores unrelated
    /// bystanders only when the selected pad itself is unique, fresh and
    /// unchanged across both observations. Never grants write or browse authority.
    fn same_selected(&self, observed: &Self, id: &str, generation: u32) -> bool {
        self.selected_entry(id, generation)
            .zip(observed.selected_entry(id, generation))
            .is_some_and(|(old, new)| old == new)
    }

    // Exact continuity is for preserving the old scroll, not authorization for
    // any device operation. Even two identical unknown generations prove nothing.
    fn can_restore(&self, observed: &Self) -> bool {
        self == observed && self.0.iter().all(|pad| self.generation(&pad.0).is_some())
    }

    fn can_restore_for(
        &self, observed: &Self, selected: Option<(&str, u32)>, endpoint_current: bool,
    ) -> bool {
        if let Some((id, generation)) = selected {
            endpoint_current && self.same_selected(observed, id, generation)
        } else {
            self.can_restore(observed)
        }
    }
}
// Distinguish the passive inventory from a generation receipt which can age
// out after 250 ms. The remembered generation here is only a rejection fence:
// it never authenticates a saved mapping, a Browse request or a later read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceWitness { Current, EmptyOnly, Replaced }

impl ViewDevices {
    fn refresh_empty(&mut self, observed: &Self) -> bool {
        if self.0.len() != observed.0.len()
            || self.0.windows(2).any(|p| p[0].0 == p[1].0)
            || !self.0.iter().zip(&observed.0).all(|(old, new)|
                old.0 == new.0 && old.1 == new.1 && old.2 == new.2 && old.3 == new.3
                    && old.5 == new.5 && old.4.zip(new.4).is_none_or(|(a, b)| a == b))
        { return false; }
        for (old, new) in self.0.iter_mut().zip(&observed.0) {
            old.4 = old.4.or(new.4);
        }
        true
    }
}

/// Without an explicit device only a genuinely sole controller is eligible.
/// A same-model replacement, duplicate ID or missing choice must not borrow its mapping.
fn choose_local_pad<'a, T>(pads: &'a [T], wanted: Option<&str>, id: impl Fn(&T) -> &str) -> Option<&'a T> {
    if let Some(wanted) = wanted {
        let mut matches = pads.iter().filter(|p| id(p) == wanted);
        let one = matches.next()?;
        matches.next().is_none().then_some(one)
    } else {
        let [one] = pads else { return None; };
        Some(one)
    }
}

fn current_view_pad<'a>(
    snap: &'a client::DetectionSnapshot, devices: &ViewDevices, selected: Option<&client::pads::NativeEndpoint>,
) -> Option<&'a client::pads::DetectedController> {
    let pad = choose_local_pad(&snap.controllers, selected.map(|e| e.id()), |p| p.id.as_str())?;
    let generation = devices.generation(&pad.id)?;
    if let Some(e) = selected && (e.generation() != generation
        || client::pads::native_edit_endpoint(pad).as_ref() != Some(e)) { return None; }
    Some(pad)
}

fn native_local_layout(
    snap: &client::DetectionSnapshot, devices: &ViewDevices, selected: Option<&client::pads::NativeEndpoint>,
) -> Option<view_only::LocalView> {
    let pad = current_view_pad(snap, devices, selected)?;
    let buttons = pad.live.local_buttons.as_ref()?;
    let generation = devices.generation(&pad.id)?;
    if pad.backend != "SDL3" || !buttons.matches(&pad.id, generation) { return None; }
    Some(view_only::LocalView { buttons: buttons.clone(), handheld: pad.live.sdl_odin_source.clone(),
        transport: pad.live.transport_origin })
}

struct ActiveView {
    origin: ViewOrigin,
    devices: Option<ViewDevices>,
    requested_endpoint: Option<client::pads::NativeEndpoint>,
    browse_available: bool,
    scope: ReadOnlyVisit,
    choice: BindingChoice,
    title: String,
    snapshot: ViewLayoutSnapshot,
    // Only the current authenticated read flight can supply these.
    gyro_document: Option<ResolvedGyroViewDocument>,
    gyro_cfg: Result<Option<SavedGyroViewConfig>, ()>,
    selection: ViewSelection,
    // Navigation memory for this read-only visit, never a saved/runtime set.
    gamepad_group: usize,
    // None is the existing already-resolved/test-only entry.
    read: Option<ReadState>,
    opened_at: Instant,
    phase_frame: u64,
    context: Context,
    old_scroll: (f32, f32),
}

impl ActiveView {
    fn surface_selection(&self, surface: ViewSurface) -> ViewSelection {
        let mut selection = ViewSelection { surface, group: 0 };
        if surface == ViewSurface::Gamepad && self.gamepad_group < self.snapshot.group_count(selection) {
            selection.group = self.gamepad_group;
        }
        selection
    }

    fn retain_gamepad_group(&mut self, snapshot: &ViewLayoutSnapshot) {
        let stored = ViewSelection { surface: ViewSurface::Gamepad, group: self.gamepad_group };
        if self.gamepad_group >= snapshot.group_count(stored)
            || !self.snapshot.same_selected_group(snapshot, stored)
        {
            self.gamepad_group = 0;
        }
    }

    fn check_devices(&mut self, observed: &ViewDevices) -> DeviceWitness {
        self.check_devices_for(observed, None, false)
    }

    fn check_devices_for(
        &mut self, observed: &ViewDevices, selected: Option<(&str, u32)>, endpoint_current: bool,
    ) -> DeviceWitness {
        let empty = self.read == Some(ReadState::Missing) && self.choice == BindingChoice::Auto
            && self.gyro_document.is_none() && !matches!(&self.gyro_cfg, Ok(Some(_)))
            && self.snapshot.device_neutral_empty();
        let Some(previous) = self.devices.as_mut() else { return DeviceWitness::Current; };
        if let Some((id, generation)) = selected {
            return if endpoint_current && previous.same_selected(observed, id, generation) {
                DeviceWitness::Current
            } else if empty && previous.refresh_empty(observed) && observed.generation(id).is_none() {
                DeviceWitness::EmptyOnly
            } else {
                DeviceWitness::Replaced
            };
        }
        if previous == observed { return DeviceWitness::Current; }
        if !empty || !previous.refresh_empty(observed) { return DeviceWitness::Replaced; }
        if observed.0.iter().all(|pad| pad.4.is_some()) { DeviceWitness::Current }
        else { DeviceWitness::EmptyOnly }
    }

    fn read_key(&self) -> ReadKey {
        ReadKey { origin: self.origin.clone(), choice: self.choice.clone(), generation: self.scope.generation }
    }
}

struct DeviceViewReturn {
    devices: ViewDevices,
    requested: Option<client::pads::NativeEndpoint>,
    scroll: (f32, f32),
}

#[derive(Default)]
pub(in crate::bigpicture) struct ViewState {
    generation: u64,
    // Retain ownership even after B/reset until the old bounded read exits.
    // A new visit cannot spawn another reader while it is still running.
    flight: Option<ReadFlight>,
    active: Option<ActiveView>,
    assets: Option<Assets>,
    closed_in_frame: Option<u64>,
    closed_context: Option<Context>,
    // Only the exact parent visit can consume a deferred focus return.
    return_to: Option<ViewOrigin>,
    return_device: Option<DeviceViewReturn>,
    // A single real Browse hit can only be consumed by this exact parent pass.
    browse_pending: Option<(ReadKey,ViewSelection,u64)>,
}

impl ViewState {
    pub(in crate::bigpicture) fn reset(&mut self) {
        let generation = self.generation.wrapping_add(1);
        self.retire_read();
        let flight = self.flight.take();
        *self = Self { generation, flight, ..Self::default() };
    }

    fn retire_read(&mut self) {
        if let Some(flight) = self.flight.as_ref() {
            flight.retired.store(true, Ordering::Release);
            // Drop a completed payload immediately. An outstanding read is
            // still counted until it returns or disconnects.
            if !matches!(flight.result.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                self.flight = None;
            }
        }
    }

    fn take_read(&mut self) -> Option<(ReadKey, ReadPayload)> {
        let flight = self.flight.as_ref()?;
        let payload = match flight.result.try_recv() {
            Ok(payload) => payload,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => ReadPayload { document: Err(()), local_preview: None, template: None, cfg: None, gyro_cfg: Err(()) },
        };
        let flight = self.flight.take().expect("one outstanding view read");
        (!flight.retired.load(Ordering::Acquire)).then_some((flight.key, payload))
    }

    fn expire_read(&mut self, now: Instant) -> bool {
        let Some(flight) = self.flight.as_ref() else { return false; };
        let Some(view) = self.active.as_mut().filter(|view| view.read == Some(ReadState::Checking))
        else { return false; };
        // A new visit can be waiting for a previously retired read. Bound
        // that wait too; starting another I/O would violate single flight.
        let started = if view.read_key() == flight.key { flight.started.min(view.opened_at) } else { view.opened_at };
        if now.saturating_duration_since(started) < VIEW_READ_DEADLINE {
            return false;
        }
        view.read = Some(ReadState::Failed);
        // A slow local filesystem cannot freeze the Checking UI forever.
        // Retire its result, but retain that flight until actual completion.
        self.retire_read();
        true
    }

    fn evidence(&mut self, origin: &ViewOrigin, choice: &BindingChoice) -> &mut Assets {
        if self.assets.as_ref().is_none_or(|prior| &prior.origin != origin || &prior.choice != choice) {
            self.assets = Some(Assets {
                origin: origin.clone(), choice: choice.clone(), document: None, template: None, cfg: None,
            });
        }
        self.assets.as_mut().expect("initialized view evidence")
    }
}

pub(super) fn live_origin(bp: &BigPicture, ui: &Ui, f: &Frame, game: AppId) -> Option<ViewOrigin> {
    let owner = f.app.state.steam_id;
    if !bp.is_steam_skin() || bp.page() != Page::Controller(game)
        || f.app.demo || f.app.exiting || f.app.state.account == "demo"
        || owner == 0 || model::account_id(owner) == 0 || game == 0
        || f.app.state.phase != client::state::Phase::LoggedIn
    {
        return None;
    }
    let source = ui.ctx().data(|data| data.get_temp::<Input>(Id::NULL));
    let wake = source.as_ref().map(Input::stamp);
    if source.as_ref().zip(wake).is_some_and(|(source, wake)| !source.accepts(wake)) {
        return None;
    }
    Some(ViewOrigin {
        visit: ViewVisit { owner, game, opened: bp.page_since.to_bits() },
        wake, preference_revision: client::preferences_revision(),
        binding_revision: client::ActionSetSummary::selection_revision(game),
        actor_login: if f.app.state.online() { f.app.state.launch_epoch } else { 0 },
        ui_login: f.app.qam_identity_epochs().0,
        online: f.app.state.online(), root: f.app.local.steam_root.clone(),
        install: selected_installation(bp, f, game),
    })
}

pub(super) fn remember_saved_configuration(
    bp: &mut BigPicture, origin: &ViewOrigin, choice: &BindingChoice,
    template: Option<GameControllerLayout>, cfg: Option<ViewConfig>,
) {
    let cache = bp.settings.layout_view.evidence(origin, choice);
    cache.template = template;
    cache.cfg = cfg;
}

pub(super) fn remember_parsed_document(
    bp: &mut BigPicture, origin: &ViewOrigin, choice: &BindingChoice, doc: &LayoutDocument,
) {
    if view_only::explicit_preview_choice(choice) {
        bp.settings.layout_view.evidence(origin, choice).document = Some(doc.clone());
    }
}

fn layout_unresolved() -> &'static str {
    i18n::t!("Layout not resolved from the available cache.")
}

fn opener_id(game: AppId) -> Id {
    super::super::steam_ui::controller::view_layout_id(game)
}

pub(in crate::bigpicture) fn is_open(bp: &BigPicture) -> bool {
    bp.settings.layout_view.active.is_some()
}

// Construct the same automatic read-only snapshot used by the existing
// virtual-host tests. This test-only seed performs no device or layout I/O.
#[cfg(test)]
pub(in crate::bigpicture) fn seed_clock_readonly_view_for_test(bp: &mut BigPicture, ctx: &Context, game: AppId) -> bool {
    let origin = tests::virtual_origin(bp, game);
    begin(bp, ctx, origin, &BindingChoice::Auto, "Virtual game", None)
}

pub(in crate::bigpicture) fn transition_frame(bp: &BigPicture, ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    bp.settings.layout_view.closed_in_frame == Some(frame)
        || bp.settings.layout_view.active.as_ref().is_some_and(|view| view.phase_frame == frame)
}

fn owner_is_foreground(bp: &BigPicture) -> bool {
    bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog && !bp.osk_open()
        && !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
        && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet
        && !bp.chat_input_blocked && !bp.is_lock_screen_active()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn begin(
    bp: &mut BigPicture, ctx: &Context, origin: ViewOrigin, choice: &BindingChoice, title: &str,
    resolved_document: Option<&LayoutDocument>,
) -> bool {
    let game = origin.visit.game;
    if !bp.is_steam_skin() || bp.page() != Page::Controller(game) || !owner_is_foreground(bp)
        || is_open(bp) || bp.settings.layout_view.closed_in_frame == Some(ctx.cumulative_frame_nr())
    {
        return false;
    }
    // The authenticated opener may supply independently resolved read-only
    // evidence. Saving or previewing another layout is never an apply receipt.
    let scroll = bp.scroller("page");
    let old_scroll = (scroll.pos, scroll.target);
    let state = &mut bp.settings.layout_view;
    let generation = state.generation.wrapping_add(1);
    let scope = ReadOnlyVisit { visit: origin.visit, wake: origin.wake, generation };
    let evidence = state.assets.as_ref().filter(|asset| asset.origin == origin && &asset.choice == choice);
    let Some(snapshot) = ViewLayoutSnapshot::from_resolved_snapshot(
        scope, title, choice, resolved_document,
        evidence.and_then(|asset| asset.document.as_ref()),
        evidence.and_then(|asset| asset.template.as_ref()),
        evidence.and_then(|asset| asset.cfg.as_ref()),
        i18n::language().code(),
    ) else { return false };
    state.active = Some(ActiveView {
        origin, devices:None, requested_endpoint:None, browse_available:false, scope, choice: choice.clone(), title: title.to_owned(), snapshot,
        gyro_document: None, gyro_cfg: Err(()),
        selection: ViewSelection::default(), gamepad_group: 0, read: None, opened_at: Instant::now(),
        phase_frame: ctx.cumulative_frame_nr(), context: ctx.clone(), old_scroll,
    });
    state.generation = generation;
    state.return_to = None;
    state.return_device = None;
    let scroll = bp.scroller("page");
    scroll.pos = 0.0;
    scroll.target = 0.0;
    // The selected surface is the first native control, not a large Back button.
    bp.focus.current = Some(scope.surface_id(ViewSurface::Gamepad));
    bp.focus.by_pointer = false;
    bp.preferred = bp.focus.current;
    ctx.request_repaint();
    true
}

fn close(bp: &mut BigPicture) -> bool {
    finish_view(bp, true)
}

// The overview is also painted behind an overlay. A matching game/visit is
// not authority to take focus from an OSK, drawer, or its retiring frame.
fn may_restore_view_parent(bp: &BigPicture, ctx: &Context) -> bool {
    owner_is_foreground(bp)
        && bp.root_return_frame != Some(ctx.cumulative_frame_nr())
}

fn finish_view(bp: &mut BigPicture, restore_parent: bool) -> bool {
    let state = &mut bp.settings.layout_view;
    let Some(view) = state.active.take() else { return false };
    state.retire_read();
    state.generation = state.generation.wrapping_add(1);
    state.closed_in_frame = Some(view.context.cumulative_frame_nr());
    state.closed_context = Some(view.context.clone());
    state.return_to = None;
    state.return_device = None;
    state.browse_pending = None;
    if restore_parent && bp.page() == Page::Controller(view.origin.visit.game)
        && may_restore_view_parent(bp, &view.context)
    {
        let game = view.origin.visit.game;
        bp.settings.layout_view.return_to = Some(view.origin.clone());
        if let Some(devices) = view.devices {
            // B is routed before the overview can read this frame's device
            // state. Do not eagerly install the old geometry (or replay A).
            bp.settings.layout_view.return_device = Some(DeviceViewReturn {
                devices, requested: view.requested_endpoint, scroll: view.old_scroll,
            });
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        } else {
            restore_view_parent(bp, game, view.old_scroll);
        }
    }
    view.context.request_repaint();
    true
}

pub(in crate::bigpicture) fn invalidate(bp: &mut BigPicture) {
    // Global Link/login revocation has no evidence of the original parent
    // being current. Retire without installing its focus or scroll.
    finish_view(bp, false);
    bp.settings.layout_view.return_to = None;
    bp.settings.layout_view.return_device = None;
    bp.settings.layout_view.retire_read();
    bp.settings.layout_view.assets = None;
}

// A layout/preference revision can change without leaving the same parent
// visit (the overview opener still belongs to this user and selected copy).
// Login, wake, game, root or installation changes cannot restore old geometry.
fn same_parent_visit(previous: &ViewOrigin, current: &ViewOrigin) -> bool {
    previous.visit == current.visit && previous.wake == current.wake
        && previous.actor_login == current.actor_login && previous.ui_login == current.ui_login
        && previous.online == current.online && previous.root == current.root
        && previous.install == current.install
}

fn invalidate_for_origin(bp: &mut BigPicture, origin: Option<&ViewOrigin>) {
    let parent = origin.filter(|current| bp.is_steam_skin()
        && bp.settings.layout_view.active.as_ref()
            .is_some_and(|view| same_parent_visit(&view.origin, current)));
    finish_view(bp, parent.is_some());
    // This read was revoked, but the checked overview still owns the same
    // visit. Only its current revision may consume the neutral return ticket.
    if let (Some(ticket), Some(current)) = (bp.settings.layout_view.return_to.as_mut(), parent) {
        *ticket = current.clone();
    }
    bp.settings.layout_view.retire_read();
    bp.settings.layout_view.assets = None;
}

pub(in crate::bigpicture) fn handle_direct_back(bp: &mut BigPicture) -> bool {
    let Page::Controller(game) = bp.page() else {
        return false;
    };
    if !owner_is_foreground(bp) {
        return false;
    }
    if bp.settings.layout_view.active.as_ref()
        .is_some_and(|view| view.origin.visit.game != game)
    {
        invalidate(bp);
        return false;
    }
    let state = &bp.settings.layout_view;
    // A captured B and the direct host Back may both reach this route.
    // Consume that duplicate just as on the adjacent template preview.
    if state.active.as_ref().is_some_and(|view| view.phase_frame == view.context.cumulative_frame_nr())
        || state.closed_context.as_ref().is_some_and(|ctx| state.closed_in_frame == Some(ctx.cumulative_frame_nr()))
    {
        return true;
    }
    close(bp)
}

fn select_view(bp: &mut BigPicture, selection: ViewSelection, focus: Id) -> bool {
    let Some(view) = &mut bp.settings.layout_view.active else { return false; };
    if view.selection == selection
        || (selection.group != 0 && selection.group >= view.snapshot.group_count(selection))
    {
        return false;
    }
    view.selection = selection;
    if selection.surface == ViewSurface::Gamepad {
        view.gamepad_group = selection.group;
    }
    // A group/surface change can happen in capture() before rendering. A
    // pointer release over the old page must not activate its new controls.
    view.phase_frame = view.context.cumulative_frame_nr();
    view.context.request_repaint();
    let scroll = bp.scroller("page");
    scroll.pos = 0.0;
    scroll.target = 0.0;
    bp.settings.layout_view.browse_pending = None;
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.current = Some(focus);
    bp.focus.by_pointer = false;
    true
}

fn view_navigation(view: &ActiveView, f6: bool, f7: bool, lb: bool, rb: bool) -> Option<(ViewSelection, Id)> {
    // Both physical channels share the same left/right order. Simultaneous
    // opposites do not pick an arbitrary winner or cross action-set groups.
    let left = f6 || lb;
    let right = f7 || rb;
    if left == right { return None; }
    if !f6 && !f7 && view.snapshot.group_count(view.selection) > 1 {
        return Some((view.snapshot.shoulder_target(view.selection, if right { 1 } else { -1 }),
            view.scope.group_button(right)));
    }
    let surface = if right { ViewSurface::Gamepad } else { ViewSurface::Desktop };
    if view.selection.surface == surface { return None; }
    Some((view.surface_selection(surface), view.scope.surface_id(surface)))
}

/// Isolate the entire normalized input batch before ordinary Controller page
/// routing or any editor activity. Only direction / scroll and a single A for
/// the focused read-only item remain; B/Escape always wins that frame.
pub(in crate::bigpicture) fn capture(
    bp: &mut BigPicture, ctx: &Context, presses: &mut Vec<(Press, bool)>, foreground: bool,
) -> bool {
    let Page::Controller(game) = bp.page() else {
        return false;
    };
    if !foreground || !owner_is_foreground(bp) {
        return false;
    }
    if bp.settings.layout_view.active.as_ref()
        .is_some_and(|view| view.origin.visit.game != game)
    {
        invalidate(bp);
        return false;
    }
    if bp.settings.layout_view.closed_in_frame == Some(ctx.cumulative_frame_nr()) {
        super::super::input::take_footer_key(ctx, egui::Key::F6);
        super::super::input::take_footer_key(ctx, egui::Key::F7);
        presses.clear();
        return true;
    }
    if !is_open(bp) {
        return false;
    }
    // Consume raw down edges even on a retiring frame. They must never
    // escape to the parent editor or replay on the new surface.
    let f6 = super::super::input::take_footer_key(ctx, egui::Key::F6);
    let f7 = super::super::input::take_footer_key(ctx, egui::Key::F7);
    if bp.settings.layout_view.active.as_ref()
        .is_some_and(|view| view.phase_frame == ctx.cumulative_frame_nr())
    {
        // No settled registration exists yet. Even a late B in a second
        // normalized batch belongs to the retired surface/group.
        presses.clear();
    } else if ctx.input(|input| input.key_pressed(egui::Key::Escape))
        || presses.iter().any(|&(press, _)| press == Press::B)
    {
        close(bp);
        presses.clear();
    } else {
        let lb = presses.iter().any(|(press, _)| *press == Press::Lb);
        let rb = presses.iter().any(|(press, _)| *press == Press::Rb);
        let selected = bp.settings.layout_view.active.as_ref().and_then(|view| {
            if ctx.cumulative_frame_nr() <= view.phase_frame
                || ctx.current_pass_index() != 0 || !handoff::focused(ctx)
            { return None; }
            view_navigation(view, f6, f7, lb, rb)
        });
        if selected.is_some_and(|(selection, focus)| select_view(bp, selection, focus)) {
            // A in the same normalized batch must not activate a newly
            // selected mapping or the parent editor.
            presses.clear();
        } else if f6 || f7 || lb != rb {
            // Even a no-op single shoulder at a selected surface boundary is
            // a navigation edge, not permission to activate Back or another
            // focused row. Existing opposite-pair handling stays unchanged.
            presses.clear();
        } else {
            let left = presses.iter().any(|(press, _)| *press == Press::Move(Dir::Left));
            let right = presses.iter().any(|(press, _)| *press == Press::Move(Dir::Right));
            let lateral_ready = left != right && ctx.current_pass_index() == 0
                && !ctx.will_discard() && handoff::focused(ctx);
            let lateral = bp.settings.layout_view.active.as_ref().and_then(|view| {
                if !lateral_ready || ctx.cumulative_frame_nr() <= view.phase_frame { return None; }
                let focused = bp.focus.current?;
                if focused == view.scope.surface_id(ViewSurface::Desktop) && right {
                    Some(view.scope.surface_id(ViewSurface::Gamepad))
                } else if focused == view.scope.surface_id(ViewSurface::Gamepad) && left {
                    Some(view.scope.surface_id(ViewSurface::Desktop))
                } else if view.snapshot.group_count(view.selection) > 1
                    && focused == view.scope.group_button(!right)
                {
                    Some(view.scope.group_button(right))
                } else { None }
            });
            if let Some(id) = lateral {
                bp.focus.current = Some(id);
                bp.focus.by_pointer = false;
                presses.clear();
                ctx.request_repaint();
            } else {
                // Keep the shared geometry navigation for the read-only diagram:
                // adjacent lower callout lanes are different columns, not tabs.
                // Never let a simultaneous A activate Back or select another view.
                presses.retain(|(press, _)| match press {
                    Press::Move(Dir::Left | Dir::Right) => lateral_ready,
                    Press::A => !left && !right,
                    Press::Move(Dir::Up | Dir::Down) | Press::Scroll(_) => true,
                    _ => false,
                });
            }
        }
    }
    true
}

fn restore_view_parent(bp: &mut BigPicture, game: AppId, position: (f32, f32)) {
    let scroll = bp.scroller("page");
    (scroll.pos, scroll.target) = position;
    bp.focus.current = Some(opener_id(game));
    bp.focus.by_pointer = false;
    bp.preferred = Some(opener_id(game));
}

// Always consume the ticket, even when this visit cannot open the preview.
fn apply_return_with(
    bp: &mut BigPicture, origin: Option<&ViewOrigin>,
    continuity: impl FnOnce(&BigPicture, &DeviceViewReturn) -> bool,
) {
    let returned = bp.settings.layout_view.return_to.take();
    let device = bp.settings.layout_view.return_device.take();
    if let Some(current) = origin.filter(|current| returned.as_ref() == Some(*current)) {
        let game = current.visit.game;
        // Consume before checking the foreground: a covered or retired
        // ticket cannot replay when its competing overlay later closes.
        if bp.page() == Page::Controller(game)
            && bp.settings.layout_view.closed_context.as_ref()
                .is_some_and(|ctx| may_restore_view_parent(bp, ctx))
        {
            let position = if let Some(device) = device {
                if continuity(bp, &device) { device.scroll } else { (0.0, 0.0) }
            } else {
                let scroll = bp.scroller("page");
                (scroll.pos, scroll.target)
            };
            // Always return to the game's neutral View Layout opener, never
            // to an editable row belonging to a replaced device.
            restore_view_parent(bp, game, position);
        }
    }
}

pub(super) fn apply_return_for_origin(bp: &mut BigPicture, origin: Option<&ViewOrigin>) {
    apply_return_with(bp, origin, |bp, ticket| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let selected = super::controller_layout::overview_requested_endpoint(bp);
            if selected != ticket.requested.as_ref() { return false; }
            let observed = client::poll_controllers();
            let current = ViewDevices::from_snapshot(&observed);
            let endpoint_current = selected.is_some_and(|endpoint| {
                current_view_pad(&observed, &current, Some(endpoint)).is_some()
                    && super::controller_layout::overview_selected_endpoint(bp, &observed).as_ref() == Some(endpoint)
            });
            ticket.devices.can_restore_for(
                &current,
                selected.map(|endpoint| (endpoint.id(), endpoint.generation())),
                endpoint_current,
            )
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = (bp, ticket); false }
    });
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn open_overview_view(bp: &mut BigPicture, ui: &Ui, f: &Frame, game: AppId, rect: Rect) {
    let Some(origin) = live_origin(bp, ui, f, game) else { return };
    let read_origin = origin.clone();
    // Only already-observed scope/choice metadata is read on the opening
    // frame. The potentially cold selected layout is a separate worker.
    if open_from_hit(bp, ui, origin, rect, true, || {
        let choice = client::app_binding(game);
        if read_origin.install.is_none() && choice == BindingChoice::Auto
            && f.app.local.games.iter().filter(|g|g.app_id==game).take(2).count() > 1 { return None; }
        if !read_revision_current(&read_origin, &choice) || read_origin.ui_login == 0 {
            return None;
        }
        Some((choice, f.app.state.app_name(game).unwrap_or("").to_owned(), None))
    }) {
        let requested = super::controller_layout::overview_requested_endpoint(bp).cloned();
        if let Some(view) = bp.settings.layout_view.active.as_mut() {
            view.requested_endpoint = requested;
            // Existing passive UI reader's published inventory only; never
            // send its local connection ID as a Steam configuration serial.
            view.devices=Some(ViewDevices::from_snapshot(&client::poll_controllers()));
            view.read = Some(ReadState::Checking);
        }
        update_read(bp, ui.ctx());
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn read_revision_current(origin: &ViewOrigin, choice: &BindingChoice) -> bool {
    client::app_binding(origin.visit.game) == *choice
        && client::ActionSetSummary::selection_revision(origin.visit.game) == origin.binding_revision
        && client::preferences_revision() == origin.preference_revision
}

fn may_read_local_preview(origin: &ViewOrigin, choice: &BindingChoice) -> bool {
    // Never turn an online scoped reader failure into a fallback. Only a
    // still-identified offline current UI visit may inspect its explicitly
    // saved local/file-backed choice, with no authenticated cache or network.
    !origin.online && origin.actor_login == 0 && origin.ui_login != 0
        && origin.visit.owner != 0 && model::account_id(origin.visit.owner) != 0
        && origin.visit.game != 0 && (view_only::explicit_preview_choice(choice)
            || matches!(choice, BindingChoice::Template(client::TemplateChoice::BuiltIn(_))))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn spawn_read(key: ReadKey, wake: Context) -> Option<ReadFlight> {
    let task = key.clone();
    let retired = Arc::new(AtomicBool::new(false));
    let cancel = retired.clone();
    let (send, result) = mpsc::sync_channel(1);
    let started = Instant::now();
    std::thread::Builder::new().name("controller-view-read".into()).spawn(move || {
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let origin = &task.origin;
            if cancel.load(Ordering::Acquire) || !read_revision_current(origin, &task.choice) {
                return None;
            }
            // This reader distinguishes absence from failure and is read-only.
            // Offline/unknown actor login cannot consume authenticated
            // inspection evidence; do not fall back to the lossy old reader.
            let (document, local_preview) = if origin.actor_login != 0 && origin.online {
                let install = origin.install.as_ref().map_or(std::path::Path::new(""), |selected| selected.path.as_path());
                (client::ActionSetSummary::selected_display_scoped(
                    &task.choice, &origin.root, origin.visit.owner, origin.actor_login, origin.visit.game, install,
                ).map(|display| display.map(|(doc, _, _)| doc)).map_err(|_| ()), None)
            } else if may_read_local_preview(origin, &task.choice) {
                // Existing direct explicit-local reader never uses a
                // Workshop/Auto selection or authenticated inspection cache.
                // Its Option cannot distinguish unreadable from absent, so
                // None remains Failed, never an invented Missing receipt.
                (Err(()), client::binding_document(&task.choice, &origin.root,
                    model::account_id(origin.visit.owner), origin.visit.game))
            } else { (Err(()), None) };
            if cancel.load(Ordering::Acquire) || !read_revision_current(origin, &task.choice) {
                return None;
            }
            // Reuse the editor's actual local template format and the scoped
            // existing game entry, without config_dir() creating/changing
            // directories and without layout_for() fabricating a default.
            use client::pads::templates::{self, LayoutLoadStatus};
            let path = client::store::config_dir_for_read().join(templates::LAYOUTS_FILENAME);
            let (store, status) = templates::load_store_from_path(&path);
            let template = (status == LayoutLoadStatus::Loaded).then(|| store.get(origin.visit.game).cloned()).flatten();
            if cancel.load(Ordering::Acquire) || !read_revision_current(origin, &task.choice) {
                return None;
            }
            // Same authoritative already-stored game record as the editor.
            // No get-or-default, write, network or native edit; the caller
            // must still check the complete live view scope before publishing.
            let cfg = super::controller_layout::saved_view_config(origin.visit.game);
            if cancel.load(Ordering::Acquire) || !read_revision_current(origin, &task.choice) {
                return None;
            }
            // Capture saved controller data on this existing one-flight
            // reader, never perform a cold file read during paint.
            // The exact existing saved config may also prove an unscoped
            // local rear bank for an authenticated absent Auto document.
            // A failed/offline/preview read never enters that path.
            let gyro_cfg = if document.is_ok() {
                super::controller_layout::saved_gyro_view_config(origin.visit.game)
            } else { Err(()) };
            if cancel.load(Ordering::Acquire) || !read_revision_current(origin, &task.choice) { return None; }
            Some(ReadPayload { document, local_preview, template, cfg, gyro_cfg })
        })).unwrap_or(Some(ReadPayload { document: Err(()), local_preview: None, template: None, cfg: None, gyro_cfg: Err(()) }));
        if !cancel.load(Ordering::Acquire) {
            if let Some(payload) = payload {
                let _ = send.try_send(payload);
            }
        }
        // Drop the channel before wake so a retired/disconnected worker can
        // be reaped immediately. No thread ever owns or mutates the UI.
        drop(send);
        wake.request_repaint();
    }).ok()?;
    Some(ReadFlight { key, started, retired, result })
}

// The actual caller has just rechecked the live origin/choice. Do not consume
// a result for a different visit or a previous same-account generation.
fn publish_read(state: &mut ViewState, key: &ReadKey, payload: ReadPayload, ctx: &Context) -> bool {
    let Some(view) = state.active.as_mut()
        .filter(|view| view.read == Some(ReadState::Checking) && view.read_key() == *key)
    else { return false; };
    let local_result = payload.document.is_err();
    let authenticated = key.origin.online && key.origin.actor_login != 0;
    let (mut status, document) = match payload.document {
        Ok(Some(doc)) if authenticated => (ReadState::Ready, Some(doc)),
        Ok(None) if authenticated => (ReadState::Missing, None),
        _ => (ReadState::Failed, None),
    };
    let evidence = state.assets.as_ref().filter(|asset| asset.origin == key.origin && asset.choice == key.choice);
    let local_preview = payload.local_preview.as_ref().filter(|document| local_result
        && may_read_local_preview(&key.origin, &key.choice)
        && view_only::exact_preview_document(&key.choice, document, key.origin.visit.game));
    if local_preview.is_some() { status = ReadState::Preview; }
    let Some(snapshot) = ViewLayoutSnapshot::from_resolved_snapshot(
        view.scope, &view.title, &view.choice, document.as_ref(),
        local_preview.or_else(|| evidence.and_then(|asset| asset.document.as_ref())),
        payload.template.as_ref(), payload.cfg.as_ref(),
        i18n::language().code(),
    ) else { view.read = Some(ReadState::Failed); return false; };
    let same_group = view.snapshot.same_selected_group(&snapshot,view.selection);
    view.retain_gamepad_group(&snapshot);
    view.snapshot = snapshot;
    view.gyro_document = (status==ReadState::Ready).then(||document.as_ref().map(ResolvedGyroViewDocument::new)).flatten();
    view.gyro_cfg = if matches!(status, ReadState::Ready | ReadState::Missing) { payload.gyro_cfg } else { Err(()) };
    view.read = Some(status);
    if !same_group || view.selection.group >= view.snapshot.group_count(view.selection) {
        view.selection.group = 0;
    }
    // A newly laid out page cannot consume a pointer/A release registered
    // against the old (unresolved) diagram. B remains independently scoped.
    view.phase_frame = ctx.cumulative_frame_nr();
    true
}

// A mapped Back lives after the real diagram, whereas empty Back/Browse
// live directly beneath the source status. Never keep an old contact or
// confirm armed across that real presentation change.
fn view_read_relayout(previous:Option<(&ViewLayoutSnapshot,ViewSelection)>,view:&ActiveView,
    focus:Option<Id>)->(bool,bool,bool) {
    let changed=previous.is_some_and(|(old,selection)|
        selection!=view.selection||!old.same_selected_group(&view.snapshot,selection));
    let footer_moved=previous.is_some_and(|(old,selection)|
        old.has_source_mapping(selection)!=view.snapshot.has_source_mapping(view.selection));
    let stable=focus==Some(view.scope.surface_id(ViewSurface::Gamepad))
        ||focus==Some(view.scope.surface_id(ViewSurface::Desktop))
        ||(!footer_moved&&focus==Some(view.scope.back_id()));
    let retired_group_button=focus.is_some_and(|id|id==view.scope.group_button(false)
        ||id==view.scope.group_button(true))&&view.snapshot.group_count(view.selection)<=1;
    let retired_footer=footer_moved&&focus.is_some_and(|id|id==view.scope.back_id()||id==view.scope.browse_id());
    (changed||footer_moved,(changed&&!stable)||retired_group_button||retired_footer,footer_moved)
}

fn apply_read_relayout(focus: &mut crate::bigpicture::focus::Focus,
    previous: Option<(&ViewLayoutSnapshot,ViewSelection)>, view: &ActiveView) -> bool {
    let (relayout, redirect, footer_moved)=view_read_relayout(previous,view,focus.current);
    if footer_moved {
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
    }
    if redirect {
        focus.take_press();
        focus.current=Some(view.scope.surface_id(view.selection.surface));
        focus.by_pointer=false;
    }
    relayout
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn update_read(bp: &mut BigPicture, ctx: &Context) {
    if !owner_is_foreground(bp) || !handoff::focused(ctx) { return; }
    let state = &mut bp.settings.layout_view;
    let mut reveal_new_group = false;
    // Consume a ready result before declaring timeout (e.g. a backgrounded
    // page may not have painted at the instant the worker finished).
    if let Some((key, payload)) = state.take_read() {
        let previous=state.active.as_ref().map(|view|(view.snapshot.clone(),view.selection));
        if read_revision_current(&key.origin, &key.choice) && publish_read(state, &key, payload, ctx) {
            if let Some(view) = state.active.as_ref() {
                reveal_new_group=apply_read_relayout(&mut bp.focus, previous.as_ref()
                    .map(|(snapshot,selection)|(snapshot,*selection)),view);
            }
            ctx.request_repaint();
        }
    }
    if state.expire_read(Instant::now()) {
        if let Some(view) = state.active.as_mut() {
            view.phase_frame = ctx.cumulative_frame_nr();
        }
        ctx.request_repaint();
    }
    if state.flight.is_none() {
        if let Some(view) = state.active.as_mut().filter(|view| view.read == Some(ReadState::Checking)) {
            if read_revision_current(&view.origin, &view.choice) {
                state.flight = spawn_read(view.read_key(), ctx.clone());
                if state.flight.is_none() { view.read = Some(ReadState::Failed); }
            }
        }
    }
    if state.flight.is_some() && state.active.as_ref().is_some_and(|view| view.read == Some(ReadState::Checking)) {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    // Only a replaced selected group's geometry retires its internal scroll;
    // identical readback and metadata-only changes retain it. B still
    // restores the original parent scroll saved at begin().
    if reveal_new_group {
        let scroll=bp.scroller("page");
        scroll.pos=0.0;
        scroll.target=0.0;
    }
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn open_from_hit(
    bp: &mut BigPicture, ui: &Ui, origin: ViewOrigin, rect: Rect, activated: bool,
    saved: impl FnOnce() -> Option<(BindingChoice, String, Option<LayoutDocument>)>,
) -> bool {
    if !activated || bp.focus.moved || !ui.is_enabled()
        || !handoff::focused(ui.ctx()) || !rect.is_finite() || !rect.is_positive()
        || !ui.clip_rect().contains_rect(rect)
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
        || !bp.is_steam_skin() || bp.page() != Page::Controller(origin.visit.game)
        || !owner_is_foreground(bp) || is_open(bp)
        || bp.settings.layout_view.closed_in_frame == Some(ui.ctx().cumulative_frame_nr())
        || super::controller_templates_preview::is_open(bp)
        || super::controller_templates_preview::transition_frame(bp, ui.ctx())
    { return false; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.settings.layout.is_open() { return false; }
    let Some((choice, name, document)) = saved() else { return false; };
    begin(bp, ui.ctx(), origin, &choice, &name, document.as_ref())
}

// Native reads have their own authority and single-flight lifecycle. Keep
// the renderer testable with a synthetic completed read, never a test login
// or a live action-set lookup on an ARM test runner.
fn refresh_active_read(bp: &mut BigPicture, ctx: &Context) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let current = |bp: &BigPicture| bp.settings.layout_view.active.as_ref()
            .is_none_or(|view| view.read.is_none() || read_revision_current(&view.origin, &view.choice));
        if !current(bp) { return false; }
        update_read(bp, ctx);
        current(bp)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (bp, ctx); true }
}

// Project the current frame's device sample only after the read can replace
// the snapshot. A failed/retired read must not paint any device information.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn refresh_then_project_device(
    bp: &mut BigPicture,
    ctx: &Context,
    refresh: impl FnOnce(&mut BigPicture, &Context) -> bool,
    project: impl FnOnce(&mut BigPicture),
) -> bool {
    if !refresh(bp, ctx) { return false; }
    project(bp);
    true
}

#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn draw_active(
    bp: &mut BigPicture, ui: &Ui, origin: Option<&ViewOrigin>, choice: &BindingChoice,
    left: f32, top: f32, width: f32, scale: f32,
) -> Option<f32> {
    draw_active_with(bp, ui, origin, choice, left, top, width, scale, refresh_active_read)
}

fn draw_active_with(
    bp: &mut BigPicture, ui: &Ui, origin: Option<&ViewOrigin>, choice: &BindingChoice,
    left: f32, top: f32, width: f32, scale: f32,
    refresh: impl FnOnce(&mut BigPicture, &Context) -> bool,
) -> Option<f32> {
    if bp.settings.layout_view.closed_in_frame == Some(ui.ctx().cumulative_frame_nr()) {
        return Some(0.0);
    }
    let view = bp.settings.layout_view.active.as_ref()?;
    if origin != Some(&view.origin) || choice != &view.choice || !bp.is_steam_skin()
        || bp.page() != Page::Controller(view.origin.visit.game)
    {
        invalidate_for_origin(bp, origin);
        return Some(0.0); // Never expose or activate the editor on a retiring frame.
    }
    let previous_empty=view.snapshot.empty_presentation(view.selection);
    if !refresh(bp, ui.ctx()) {
        invalidate_for_origin(bp, origin);
        return Some(0.0);
    }
    // update_read may replace the snapshot in this very pass. Always paint
    // keyboard/pad hints from the actual host mode after that replacement.
    let pad_input = bp.device == super::super::input::Device::Pad;
    let active=bp.settings.layout_view.active.as_mut()?;
    active.snapshot.set_pad_input(pad_input);
    active.snapshot.set_source_read(active.read);
    active.snapshot.set_browse_available(active.browse_available);
    let current_empty=active.snapshot.empty_presentation(active.selection);
    if previous_empty.zip(current_empty).is_some_and(|(before,after)|before!=after) {
        // Checking may become Missing without changing the selected group.
        // The text can wrap differently and Back can acquire a Browse
        // neighbor; do not activate the new geometry with the old contact.
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        if matches!(bp.focus.current,Some(id) if id==active.scope.back_id()||id==active.scope.browse_id()) {
            bp.focus.current=Some(active.scope.surface_id(active.selection.surface));
            bp.focus.by_pointer=false;
        }
        active.phase_frame=ui.ctx().cumulative_frame_nr();
    }
    let view = bp.settings.layout_view.active.as_ref()?;
    let scope = view.scope;
    let id=scope.surface_id(view.selection.surface);
    if bp.focus.current==Some(opener_id(view.origin.visit.game))
        || (bp.focus.current==Some(scope.browse_id())&&!view.snapshot.can_browse(view.selection)) {
        bp.focus.take_press();
        bp.focus.current=Some(id);
    }
    bp.preferred=Some(id);
    let armed = ui.ctx().cumulative_frame_nr() > view.phase_frame
        && ui.ctx().current_pass_index() == 0 && ui.is_enabled()
        && owner_is_foreground(bp) && handoff::focused(ui.ctx());
    let Some((left, width)) = super::controller_templates_preview::preview_column(left, width, ui.clip_rect()) else {
        return Some(0.0);
    };
    let visit = view.origin.visit;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let notice_height = if crate::bigpicture::settings::game_input::layout_save_failed_for(
        crate::bigpicture::settings::game_input::Visit { owner: visit.owner, game: visit.game, opened: visit.opened },
    ) {
        let s = crate::bigpicture::steam_ui::primitives::sanitize_scale(scale);
        let notice = paint::wrapped(ui.painter(), egui::pos2(left, top),
            i18n::t!("Could not save; the previous binding is unchanged."),
            w::font(18.0 * s), ui.visuals().text_color(), width, usize::MAX);
        notice.height() + 8.0 * s
    } else { 0.0 };
    // `settings::game_input` only exists on the Odin 3 target. Other hosts have
    // no game-input layout editor, so there is no save-failure notice to draw.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let notice_height = {
        let _ = visit;
        0.0_f32
    };
    // The actual renderer owns the one source caption; never paint a
    // second identical "No source layout" above the same sheet.
    let selection=view.selection;
    let read_key=view.read_key();
    let natural_top=top+notice_height;
    let s=crate::bigpicture::steam_ui::primitives::sanitize_scale(scale);
    let clip_top=ui.clip_rect().top();
    // In an unscrolled host whose header already reaches the content
    // origin, reserve only the actual four-point correction so the taller
    // tab remains entirely clickable. Scrolled content is not pinned.
    let renderer_top=if natural_top>=clip_top{natural_top.max(clip_top+4.0*s)}else{natural_top};
    let (height,intent)=view_only::draw_selected(
        ui,&mut bp.focus,left,renderer_top,width,scale,scope,&view.snapshot,choice,
        selection,false,armed);
    match intent {
        Some(ViewLayoutIntent::Back)=>{close(bp);}
        Some(ViewLayoutIntent::Browse)=>{
            bp.settings.layout_view.browse_pending=Some((read_key,selection,ui.ctx().cumulative_frame_nr()));
        }
        Some(ViewLayoutIntent::SelectSurface(surface)) => {
            select_view(bp, view.surface_selection(surface), scope.surface_id(surface));
        }
        Some(ViewLayoutIntent::SelectGroup(group, next)) => {
            select_view(bp, ViewSelection { group, ..selection }, scope.group_button(next));
        }
        None => {}
    }
    Some(notice_height + (renderer_top-natural_top) + height + 24.0 * scale)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn rear_read_current(view: &ActiveView, origin: Option<&ViewOrigin>, choice: &BindingChoice) -> bool {
    origin.is_some_and(|origin| origin == &view.origin && origin.online
        && origin.actor_login != 0 && origin.ui_login != 0)
        && &view.choice == choice
        && match view.read {
            Some(ReadState::Ready) => true,
            Some(ReadState::Missing) => *choice == BindingChoice::Auto,
            _ => false,
        }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn reconcile_device_witness(
    bp: &mut BigPicture,
    origin: Option<&ViewOrigin>,
    current: &ViewDevices,
    selected: Option<(&str, u32)>,
    requested_matches: bool,
    endpoint_current: bool,
) -> Option<DeviceWitness> {
    if !requested_matches {
        invalidate_for_origin(bp, origin);
        return None;
    }
    let witness = bp.settings.layout_view.active.as_mut()?
        .check_devices_for(current, selected, endpoint_current);
    if witness == DeviceWitness::Replaced {
        invalidate_for_origin(bp, origin);
        return None;
    }
    Some(witness)
}

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, game: AppId) -> Option<f32> {
    if !is_open(bp) && bp.settings.layout_view.closed_in_frame != Some(ui.ctx().cumulative_frame_nr()) {
        return None;
    }
    let origin = live_origin(bp, ui, f, game);
    let saved = client::app_binding(game);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (device_witness, device_sample) = if bp.settings.layout_view.active.as_ref().is_some_and(|view| view.devices.is_some()) {
        // Use one passive sample for both the visit witness and local button projection.
        let observed = client::poll_controllers();
        let current = ViewDevices::from_snapshot(&observed);
        let selected = super::controller_layout::overview_requested_endpoint(bp).cloned();
        let requested_matches = selected.as_ref()
            == bp.settings.layout_view.active.as_ref()?.requested_endpoint.as_ref();
        let endpoint_current = requested_matches && selected.as_ref().is_some_and(|endpoint| {
            current_view_pad(&observed, &current, Some(endpoint)).is_some()
                && super::controller_layout::overview_selected_endpoint(bp, &observed).as_ref() == Some(endpoint)
        });
        let Some(witness) = reconcile_device_witness(
            bp,
            origin.as_ref(),
            &current,
            selected.as_ref().map(|endpoint| (endpoint.id(), endpoint.generation())),
            requested_matches,
            endpoint_current,
        ) else {
            return Some(0.0);
        };
        (witness, Some((observed, current, selected)))
    } else { (DeviceWitness::Current, None) };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let browse_available = device_witness == DeviceWitness::Current
        && super::controller_layout::view_browse_available(bp,ui,f,game);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let browse_available=false;
    // Refresh only from same READY origin. Dropping a proof always revokes
    // the projection, including a stale endpoint, change of set or login.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let gyro = bp.settings.layout_view.active.as_ref().filter(|view|
        view.read==Some(ReadState::Ready) && origin.as_ref()==Some(&view.origin) && saved==view.choice
            && owner_is_foreground(bp) && handoff::focused(ui.ctx()))
        .and_then(|view|super::controller_layout::gyro_saved_view_scope(bp,f,game,
            view.gyro_document.as_ref()?,view.gyro_cfg.as_ref().ok()?.as_ref()?));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let gyro=None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (rear, commands) = bp.settings.layout_view.active.as_ref().filter(|view|
        rear_read_current(view, origin.as_ref(), &saved)
            && owner_is_foreground(bp) && handoff::focused(ui.ctx())
            && ui.is_enabled() && read_revision_current(&view.origin, &view.choice))
        .and_then(|view| {
            let source = match view.read {
                Some(ReadState::Ready) => Some(view.gyro_document.as_ref()?),
                Some(ReadState::Missing) if view.choice == BindingChoice::Auto => None,
                _ => return None,
            };
            super::controller_layout::saved_view_banks(bp, f, game, source, view.gyro_cfg.as_ref().ok()?.as_ref()?)
        }).unwrap_or_default();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (rear, commands) = (None, None);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let rear_status = bp.settings.layout_view.active.as_ref().filter(|view|
        rear_read_current(view, origin.as_ref(), &saved) && owner_is_foreground(bp)
            && handoff::focused(ui.ctx()) && ui.is_enabled() && read_revision_current(&view.origin, &view.choice))
        .map_or(RearViewReadback::Unknown, |view| match &view.gyro_cfg {
            Err(()) => RearViewReadback::ReadUnavailable,
            Ok(record) if !super::controller_layout::saved_view_record_current(game,record.as_ref())
                => RearViewReadback::ReadUnavailable,
            Ok(None) => RearViewReadback::NotSaved,
            Ok(Some(record)) if record.rear_not_saved() => RearViewReadback::NotSaved,
            Ok(Some(_)) if rear.is_some() => RearViewReadback::SavedUnverified,
            Ok(Some(_)) => RearViewReadback::ScopeUnavailable,
        });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let rear_status=RearViewReadback::Unknown;
    if let Some(view)=bp.settings.layout_view.active.as_mut(){
        if view.browse_available != browse_available {
            // Back and Browse share a changing footer: a contact on the old
            // geometry must not be accepted by the new one.
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.settings.layout_view.browse_pending = None;
        }
        view.browse_available=browse_available;
        if cfg!(all(target_os = "linux", target_arch = "aarch64"))
            && matches!(view.read,Some(ReadState::Ready | ReadState::Missing)) {
            // Fresh producer witnesses expire within 250 ms, even when
            // nothing else animates on the read-only page.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        view.snapshot.set_gyro_readback(gyro);
        // A second lock check must not leave an older successful projection
        // painted alongside an unavailable receipt.
        view.snapshot.set_rear_readback(if rear_status==RearViewReadback::SavedUnverified {rear}else{None});
        view.snapshot.set_rear_status(view.read,rear_status);
        view.snapshot.set_saved_commands(commands);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let height=draw_active_with(
        bp, ui, origin.as_ref(), &saved, f.view.left()+f.pad, top, f.view.width()-2.0*f.pad, f.s,
        |bp, ctx| refresh_then_project_device(bp, ctx, refresh_active_read, |bp| {
            let Some((observed, current, selected)) = device_sample.as_ref() else { return; };
            let Some(view) = bp.settings.layout_view.active.as_ref() else { return; };
            // An empty-only witness never lends a name or a mapping.
            let same_scope = device_witness == DeviceWitness::Current && origin.as_ref() == Some(&view.origin)
                && saved == view.choice && owner_is_foreground(bp) && handoff::focused(ctx) && ui.is_enabled()
                && read_revision_current(&view.origin, &view.choice);
            let local = (same_scope && view.read == Some(ReadState::Missing) && view.choice == BindingChoice::Auto)
                .then(|| native_local_layout(observed, current, selected.as_ref())).flatten();
            let name = same_scope.then(|| current_view_pad(observed, current, selected.as_ref()))
                .flatten().map(|pad| pad.name.as_str());
            if let Some(view) = bp.settings.layout_view.active.as_mut() {
                view.snapshot.set_local_buttons(local);
                view.snapshot.set_observed_device(name);
            }
        }),
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let height=draw_active(bp,ui,origin.as_ref(),&saved,f.view.left()+f.pad,top,f.view.width()-2.0*f.pad,f.s);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some((key,selection,frame))=bp.settings.layout_view.browse_pending.take() {
        let current=live_origin(bp,ui,f,game);
        let eligible=frame==ui.ctx().cumulative_frame_nr()
            && ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard()
            && owner_is_foreground(bp)&&handoff::focused(ui.ctx())&&!bp.focus.moved
            && current.as_ref()==Some(&key.origin)&&read_revision_current(&key.origin,&key.choice)
            && bp.settings.layout_view.active.as_ref().is_some_and(|view|view.read_key()==key
                && view.selection==selection&&view.snapshot.can_browse(selection))
            && super::controller_layout::view_browse_available(bp,ui,f,game);
        if eligible {
            // Discard this read flight and old pointer scope before entering
            // the real catalog. Ordinary B returns to the exact parent opener;
            // do not automatically reopen stale view data.
            finish_view(bp,true);
            // Resolve the one-shot geometry before handing that parent
            // position to the catalog's own return contract.
            apply_return_for_origin(bp, current.as_ref());
            super::controller_layout::open_from_overview(bp,ui,f,game,opener_id(game),None,true);
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {bp.settings.layout_view.browse_pending=None;}
    height
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::focus::Place;
    use crate::bigpicture::steam_skin_switch::ActiveSkin;
    use crate::test_textures::finish_frame;
    use egui::{Event, Modifiers, Pos2, RawInput, Shape, pos2, vec2};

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
            GyroActivation::ButtonNotHeld,
        ] {
            assert_eq!(activation_caption_key(activation), activation.label());
        }
    }

    // Keep the full debug fixture out of each caller, including repeated visits in one test.
    #[inline(never)]
    fn virtual_host(ctx: &Context, skin: ActiveSkin) -> (Box<BigPicture>, ViewOrigin) {
        let mut bp = Box::<BigPicture>::default();
        let origin = prepare_virtual_host(&mut bp, ctx, skin);
        (bp, origin)
    }

    fn prepare_virtual_host(bp: &mut BigPicture, ctx: &Context, skin: ActiveSkin) -> ViewOrigin {
        bp.stack.push(Page::Game(42));
        bp.open(Page::Controller(42), 1.0);
        bp.skin.set_skin(skin);
        bp.sync_skin_with_ctx(ctx);
        let scroll = bp.scroller("page");
        scroll.pos = 28.0;
        scroll.target = 40.0;
        virtual_origin(bp, 42)
    }

    pub(super) fn virtual_origin(bp: &BigPicture, game: AppId) -> ViewOrigin {
        ViewOrigin { visit: ViewVisit { owner: 5, game, opened: bp.page_since.to_bits() },
            wake: None, preference_revision: 11, binding_revision: 2, actor_login: 9, ui_login: 3,
            online: true, root: PathBuf::from("synthetic-no-files"), install: None }
    }

    #[test]
    fn w52_view_device_generation_retirement_clears_pending_browse_and_restores_parent() {
        let ctx=Context::default();
        let (mut bp,origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
        let choice=BindingChoice::Auto;
        virtual_open(&ctx,&mut bp,&origin,&choice);
        let view=bp.settings.layout_view.active.as_mut().unwrap();
        let scope=view.scope;
        assert_eq!(bp.focus.current,Some(scope.surface_id(ViewSurface::Gamepad)));
        let first=ViewDevices(vec![("fixture".into(),"synthetic",1,2,Some(3),client::pads::ConnectionKind::Wired)]);
        let replacement=ViewDevices(vec![("fixture".into(),"synthetic",1,2,Some(4),client::pads::ConnectionKind::Wired)]);
        let unknown=ViewDevices(vec![("fixture".into(),"synthetic",1,2,None,client::pads::ConnectionKind::Wired)]);
        assert_ne!(first,replacement);
        assert_ne!(first,unknown);
        assert_ne!(first,ViewDevices(Vec::new()));
        view.devices=Some(first);
        let key=view.read_key();
        bp.settings.layout_view.browse_pending=Some((key,ViewSelection::default(),ctx.cumulative_frame_nr()));
        invalidate_for_origin(&mut bp,Some(&origin));
        assert!(!is_open(&bp));
        assert!(bp.settings.layout_view.browse_pending.is_none());
        // The retiring frame cannot reinstall the old device's position.
        assert_eq!(bp.focus.current,Some(scope.surface_id(ViewSurface::Gamepad)));
        assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(0.0,0.0));
        apply_return_with(&mut bp,Some(&origin),|_, ticket|ticket.devices.can_restore(&replacement));
        assert_eq!(bp.focus.current,Some(opener_id(42)));
        assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(0.0,0.0));
    }

    #[test]
    fn w52_view_b_waits_for_current_controller_before_restoring_scroll() {
        use client::pads::ConnectionKind::{Wired, Wireless};
        let ctx = Context::default();
        let first = ViewDevices(vec![("same-reader".into(),"SDL3",1,2,Some(7),Wired)]);
        let replacement = |generation, transport| {
            ViewDevices(vec![("same-reader".into(),"SDL3",1,2,generation,transport)])
        };
        let duplicate = ViewDevices([first.0[0].clone(), first.0[0].clone()].into());
        let absent = ViewDevices(vec![]);
        let unknown = replacement(None, Wired);
        assert_eq!(first.generation("same-reader"), Some(7));
        assert_eq!(duplicate.generation("same-reader"), None);
        assert_eq!(unknown.generation("same-reader"), None);
        assert_eq!(first.generation("same friendly name"), None);
        for (observed, expected) in [
            (first.clone(), (28.0,40.0)),
            (absent,(0.0,0.0)),
            (unknown,(0.0,0.0)),
            (duplicate,(0.0,0.0)),
            (replacement(Some(8),Wired),(0.0,0.0)),
            (replacement(Some(7),Wireless),(0.0,0.0)),
        ] {
            let (mut bp, origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
            virtual_open(&ctx,&mut bp,&origin,&BindingChoice::Auto);
            bp.settings.layout_view.active.as_mut().unwrap().devices=Some(first.clone());
            let old_focus=bp.focus.current;
            let mut back=ctx.run_ui(fixture_input(vec![]),|ui|{
                let mut presses=vec![(Press::B,false),(Press::A,false)];
                assert!(capture(&mut bp,ui.ctx(),&mut presses,true));
                assert!(presses.is_empty());
                assert!(handle_direct_back(&mut bp)); // duplicate host dispatch
            });
            finish_frame(&ctx, &mut back);
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current,old_focus);
            assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(0.0,0.0));
            apply_return_with(&mut bp,Some(&origin),|_,ticket|ticket.devices.can_restore(&observed));
            assert_eq!(bp.focus.current,Some(opener_id(42)));
            assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),expected);
            // A later reconnect never replays the consumed bookmark.
            apply_return_with(&mut bp,Some(&origin),|_,_|panic!("old ticket replay"));
            assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),expected);
        }
    }

    #[test]
    fn w52_local_layout_never_substitutes_a_neighbour_for_the_chosen_controller() {
        let pads=[("A",7),("B",9)];
        assert_eq!(choose_local_pad(&pads,Some("B"),|p|p.0),Some(&("B",9)));
        assert!(choose_local_pad(&pads,None,|p|p.0).is_none());
        assert!(choose_local_pad(&pads,Some("C"),|p|p.0).is_none());
        assert!(choose_local_pad(&[("A",7),("A",9)],Some("A"),|p|p.0).is_none());
        assert_eq!(choose_local_pad(&pads[..1],None,|p|p.0),Some(&("A",7)));
    }

    #[test]
    fn w52_rear_read_only_host_never_admits_preview_or_replaced_origin() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", None));
        });
        finish_frame(&ctx, &mut output);
        let view = bp.settings.layout_view.active.as_mut().unwrap();
        for state in [None, Some(ReadState::Checking), Some(ReadState::Failed), Some(ReadState::Preview)] {
            view.read = state;
            assert!(!rear_read_current(view, Some(&origin), &choice));
        }
        view.read = Some(ReadState::Missing);
        assert!(rear_read_current(view, Some(&origin), &choice));
        assert!(!rear_read_current(view, Some(&origin), &BindingChoice::Workshop(1)));
        view.read = Some(ReadState::Ready);
        assert!(rear_read_current(view, Some(&origin), &choice));
        let mut changed = origin.clone();
        changed.actor_login += 1;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone(); changed.ui_login += 1;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone(); changed.visit.opened += 1;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone(); changed.visit.owner += 1;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone();
        changed.install = Some(SelectedInstallation {path:"fixture-copy".into(), version:"fixture".into()});
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone(); changed.preference_revision += 1;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        changed = origin.clone(); changed.online = false;
        assert!(!rear_read_current(view, Some(&changed), &choice));
        assert!(!rear_read_current(view, None, &choice));
    }

    fn screen() -> Rect { Rect::from_min_size(Pos2::ZERO, vec2(900.0, 640.0)) }

    fn enter_edge(pressed: bool) -> Event {
        Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn fixture_input(events: Vec<Event>) -> RawInput {
        RawInput { screen_rect: Some(screen()), events, ..Default::default() }
    }

    fn fixture_confirm(ui: &Ui, expected: bool) -> bool {
        let press = crate::bigpicture::input::keyboard(ui.ctx(), false).contains(&Press::A);
        assert_eq!(press, expected);
        press
    }

    // Consume this pass's real texture delta and drop its output before the next pass.
    #[inline(never)]
    fn run_fixture_frame(ctx: &Context, input: RawInput, paint: impl FnMut(&mut Ui)) {
        let mut output = ctx.run_ui(input, paint);
        finish_frame(ctx, &mut output);
    }

    fn virtual_open(ctx: &Context, bp: &mut BigPicture, origin: &ViewOrigin, choice: &BindingChoice) {
        let row = Rect::from_min_size(pos2(120.0, 140.0), vec2(350.0, 48.0));
        let opener = opener_id(origin.visit.game);
        bp.focus.current = Some(opener);
        bp.focus.by_pointer = false;
        // Close any prior fixture's held key in a reused context before a
        // fresh down edge. The page-restoration frame must reject that A.
        run_fixture_frame(ctx, fixture_input(vec![enter_edge(false), enter_edge(true)]), |ui| {
            bp.focus.begin(ui, None, fixture_confirm(ui, true));
            let clip = screen().intersect(ui.clip_rect());
            assert!(row.intersect(clip).is_positive());
            let hit = bp.focus.item(ui, opener, row, clip, Place::Page);
            assert!(!hit.activated);
            assert!(!open_from_hit(bp, ui, origin.clone(), row, hit.activated, || {
                panic!("a restoration-frame press must not read the selected layout")
            }));
        });
        assert!(!is_open(bp));
        run_fixture_frame(ctx, fixture_input(vec![enter_edge(false)]), |ui| {
            bp.focus.begin(ui, None, fixture_confirm(ui, false));
            assert!(!bp.focus.item(ui, opener, row, screen().intersect(ui.clip_rect()), Place::Page).activated);
        });
        // A separate down edge must act on the preceding frame's real row.
        run_fixture_frame(ctx, fixture_input(vec![enter_edge(true)]), |ui| {
            bp.focus.begin(ui, None, fixture_confirm(ui, true));
            let hit = bp.focus.item(ui, opener, row, screen().intersect(ui.clip_rect()), Place::Page);
            assert!(hit.activated, "the visible opener must accept a new controller press");
            assert!(open_from_hit(bp, ui, origin.clone(), row, hit.activated, || Some((choice.clone(), "Virtual game".into(), None))));
        });
        assert!(is_open(bp));
    }

    fn contains(shape: &Shape, value: &str) -> bool {
        match shape {
            Shape::Text(text) => text.galley.job.text.contains(value),
            Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, value)),
            _ => false,
        }
    }

    #[test]
    fn m5_view_layout_host_only_keeps_real_scoped_memory_and_no_editor_intents() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::LocalFile(PathBuf::from("synthetic-never-opened.vdf"));
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Decoded fixture mapping");
        doc.set_binding(client::Control::A, &client::Output::Key(0x20));
        let original_doc = doc.write();
        let live_config = ViewConfig {
            radial_menu: ViewMenu { enabled: true, slots: vec!["Known radial fixture".into()] },
            touch_menu: ViewMenu { enabled: false, slots: vec!["Must not display disabled slot".into()] },
        };
        remember_saved_configuration(&mut bp, &origin, &choice, None, Some(live_config.clone()));
        remember_parsed_document(&mut bp, &origin, &choice, &doc);
        virtual_open(&ctx, &mut bp, &origin, &choice);

        let read = bp.settings.layout_view.active.as_ref().unwrap().snapshot.clone();
        let visit = bp.settings.layout_view.active.as_ref().unwrap().scope.visit;
        let generation = bp.settings.layout_view.active.as_ref().unwrap().scope.generation;
        let descriptor = Id::unique(("bp-view-layout-only", visit.owner, visit.game, visit.opened, generation, 2usize));
        // Release the opening Enter before publishing the normalized
        // read-only controller batch on the next frame.
        let mut out = ctx.run_ui(fixture_input(vec![enter_edge(false)]), |ui| {
            assert!(!fixture_confirm(ui, false));
            let mut batch = vec![(Press::A, false), (Press::Lb, false), (Press::Rb, false),
                (Press::Lt, false), (Press::Rt, false), (Press::Start, false), (Press::X, false)];
            assert!(capture(&mut bp, &ctx, &mut batch, true));
            assert_eq!(batch, [(Press::A, false)]);
            bp.focus.current = Some(descriptor);
            bp.focus.begin(ui, None, true);
            assert!(draw_active(&mut bp, ui, Some(&origin), &choice, 20.0, 14.0, 860.0, 1.0).is_some());
        });
        finish_frame(&ctx, &mut out);
        assert!(out.shapes.iter().any(|shape| contains(&shape.shape, "Decoded fixture mapping")));
        assert!(out.shapes.iter().any(|shape| contains(&shape.shape, "Known radial fixture")));
        assert!(!out.shapes.iter().any(|shape| contains(&shape.shape, "Must not display disabled slot")));
        let state = &bp.settings.layout_view;
        assert_eq!(state.active.as_ref().unwrap().snapshot, read);
        assert_eq!(state.assets.as_ref().unwrap().document.as_ref().unwrap().write(), original_doc);
        assert_eq!(state.assets.as_ref().unwrap().cfg.as_ref(), Some(&live_config));
        assert_eq!(bp.page(), Page::Controller(42));
    }

    #[test]
    fn m25l_surface_round_trip_preserves_only_the_same_gamepad_action_set() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "First" }
            "preset" { "id" "1" "name" "Long non-default action-set alias" }
        }"#).unwrap();
        let replacement = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "First" }
            "preset" { "id" "1" "name" "Different preset at the same index" }
        }"#).unwrap();
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
            let navigate = |bp: &BigPicture, keys: [bool; 4]| {
                let view = bp.settings.layout_view.active.as_ref().unwrap();
                view_navigation(view, keys[0], keys[1], keys[2], keys[3]).unwrap()
            };
            let (group, focus) = navigate(&bp, [false, false, false, true]);
            assert_eq!(group.group, 1);
            assert!(select_view(&mut bp, group, focus));
            let (desktop, focus) = navigate(&bp, [true, false, false, false]);
            assert_eq!((desktop.surface, desktop.group), (ViewSurface::Desktop, 0));
            assert!(select_view(&mut bp, desktop, focus));
            let (restored, focus) = navigate(&bp, [false, true, false, false]);
            assert_eq!(restored, group);
            assert!(select_view(&mut bp, restored, focus));
            let (desktop, focus) = navigate(&bp, [true, false, false, false]);
            assert!(select_view(&mut bp, desktop, focus));
            let view = bp.settings.layout_view.active.as_mut().unwrap();
            let changed = ViewLayoutSnapshot::from_resolved_snapshot(
                view.scope, "Fixture", &choice, Some(&replacement), None, None, None,
                i18n::language().code(),
            ).unwrap();
            view.retain_gamepad_group(&changed);
            view.snapshot = changed;
            assert_eq!(view.surface_selection(ViewSurface::Gamepad).group, 0);
        });
        finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w39_view_layout_selection_arms_only_after_a_new_frame() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "第一动作组 First" }
            "preset" { "id" "1" "name" "第二动作组 Second" }
        }"#).unwrap();
        let frame = RawInput { screen_rect: Some(screen()), ..Default::default() };
        let mut opened = ctx.run_ui(frame.clone(), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
        });
        finish_frame(&ctx, &mut opened);
        let mut selected = ctx.run_ui(frame.clone(), |ui| {
            let mut next = vec![(Press::Rb, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut next, true) && next.is_empty());
            assert!(transition_frame(&bp, ui.ctx()));
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection.group, 1);
            assert_eq!(bp.focus.current, Some(view.scope.group_button(true)));
            let mut stale = vec![(Press::Lb, false), (Press::A, false), (Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut stale, true) && stale.is_empty());
            assert!(handle_direct_back(&mut bp));
            assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().selection.group, 1);
        });
        finish_frame(&ctx, &mut selected);
        let mut back = ctx.run_ui(frame, |ui| {
            assert!(!transition_frame(&bp, ui.ctx()));
            let mut presses = vec![(Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut presses, true));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
            assert_eq!(bp.scroller("page").target, 40.0);
        });
        finish_frame(&ctx, &mut back);
    }

    #[test]
    fn w26_view_layout_group_batch_is_read_only_and_revocation_restores_opener() {
        let ctx = Context::default();
        let (mut bp, mut origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "One" }
            "preset" { "id" "1" "name" "Two" }
        }"#).unwrap();
        let saved = doc.write();
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
        });
        finish_frame(&ctx, &mut out);
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
            let mut batch = vec![(Press::Rb, false), (Press::A, false), (Press::X, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
            assert!(batch.is_empty());
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection.group, 1);
            assert_eq!(bp.page(), Page::Controller(42));
            origin.binding_revision += 1;
            assert_eq!(draw_active(&mut bp, ui, Some(&origin), &choice, 20.0, 14.0, 860.0, 1.0), Some(0.0));
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
        });
        finish_frame(&ctx, &mut out);
        assert_eq!(doc.write(), saved);
    }

    #[test]
    fn m5_view_layout_host_b_discards_same_frame_inputs_and_next_back_restores_game() {
        let ctx = Context::default();
        for reverse in [false, true] {
            let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
            virtual_open(&ctx, &mut bp, &origin, &BindingChoice::Auto);
            run_fixture_frame(
                &ctx, RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
                    let mut batch = if reverse {
                        vec![(Press::B, false), (Press::A, false), (Press::B, false)]
                    } else { vec![(Press::A, false), (Press::B, false), (Press::Rb, false)] };
                    assert!(capture(&mut bp, &ctx, &mut batch, true));
                    assert!(batch.is_empty());
                    assert!(!is_open(&bp));
                    assert!(transition_frame(&bp, &ctx));
                    assert!(handle_direct_back(&mut bp));
                    assert_eq!(bp.page(), Page::Controller(42));
                    assert_eq!(draw_active(&mut bp, ui, Some(&origin), &BindingChoice::Auto, 20.0, 14.0, 860.0, 1.0), Some(0.0));
                },
            );
            assert_eq!(bp.focus.current, Some(opener_id(42)));
            bp.focus.current = None;
            bp.preferred = None;
            apply_return_for_origin(&mut bp, Some(&origin));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
            assert_eq!(bp.preferred, Some(opener_id(42)));
            assert!(bp.settings.layout_view.return_to.is_none());
            assert_eq!(bp.scroller("page").pos, 28.0);
            assert_eq!(bp.scroller("page").target, 40.0);
            bp.back(3.0);
            assert_eq!(bp.page(), Page::Game(42));
        }

        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        virtual_open(&ctx, &mut bp, &origin, &BindingChoice::Auto);
        run_fixture_frame(&ctx, RawInput { screen_rect: Some(screen()), ..Default::default() }, |_| {
            bp.back(3.0); // Existing launcher Back route, independent new frame.
            bp.back(3.0); // Duplicate direct edge cannot escape the returned page.
        });
        assert!(!is_open(&bp));
        assert_eq!(bp.page(), Page::Controller(42));
    }

    #[test]
    fn w52_view_opener_needs_a_full_visible_retained_pass_before_resolving_choice() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let mut rejected = ctx.run_ui(fixture_input(vec![]), |ui| {
            bp.focus.begin(ui, None, false);
            let clip = ui.clip_rect();
            let partial = Rect::from_min_size(
                pos2(clip.left() + 20.0, clip.bottom() - 10.0), vec2(280.0, 48.0));
            assert!(partial.intersect(clip).is_positive() && !clip.contains_rect(partial));
            assert!(!open_from_hit(&mut bp, ui, origin.clone(), partial, true, || {
                panic!("partial hit must not resolve any layout")
            }));
            let full = Rect::from_min_size(clip.min + vec2(20.0, 20.0), vec2(280.0, 48.0));
            if ui.ctx().current_pass_index() == 0 { ui.ctx().request_discard("synthetic preview relayout"); }
            assert!(!open_from_hit(&mut bp, ui, origin.clone(), full, true, || {
                panic!("discarded or later pass must not resolve any layout")
            }));
        });
        finish_frame(&ctx, &mut rejected);
        assert_eq!(rejected.platform_output.num_completed_passes, 2);
        assert!(!is_open(&bp));
        let mut accepted = ctx.run_ui(fixture_input(vec![]), |ui| {
            bp.focus.begin(ui, None, false);
            let full = Rect::from_min_size(ui.clip_rect().min + vec2(20.0, 20.0), vec2(280.0, 48.0));
            assert!(open_from_hit(&mut bp, ui, origin.clone(), full, true,
                || Some((BindingChoice::Auto, "Synthetic fixture".to_owned(), None))));
        });
        finish_frame(&ctx, &mut accepted);
        assert!(is_open(&bp));
    }

    #[test]
    fn m25g_return_ticket_does_not_take_drawer_or_osk_focus_or_replay_after_close() {
        let ctx = Context::default();
        let frame = ctx.cumulative_frame_nr();
        let fresh = Id::unique("m25g-foreground-owner");
        for mask in 0u8..8 {
            let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
            bp.settings.layout_view.closed_context = Some(ctx.clone());
            bp.settings.layout_view.return_to = Some(origin.clone());
            bp.settings.layout_view.return_device = Some(DeviceViewReturn {
                devices: ViewDevices(Vec::new()), requested: None, scroll: (28.0, 40.0),
            });
            bp.focus.current = Some(fresh);
            bp.preferred = Some(fresh);
            let scroll = bp.scroller("page");
            (scroll.pos, scroll.target) = (5.0, 7.0);
            if mask & 1 != 0 {
                bp.menu = Some(crate::bigpicture::menu::Menu::new(0.0));
            }
            if mask & 2 != 0 {
                bp.activate_product.open(origin.visit.owner, frame);
                bp.activate_product.open_osk();
                assert!(bp.osk_open());
            }
            if mask & 4 != 0 {
                bp.root_return_frame = Some(frame);
            }
            let mut checked_device = false;
            apply_return_with(&mut bp, Some(&origin), |_, _| {
                checked_device = true;
                true
            });
            assert_eq!(checked_device, mask == 0);
            let expected = if mask == 0 { opener_id(origin.visit.game) } else { fresh };
            let expected_scroll = if mask == 0 { (28.0, 40.0) } else { (5.0, 7.0) };
            assert_eq!((bp.focus.current, bp.preferred), (Some(expected), Some(expected)));
            let scroll = bp.scroller("page");
            assert_eq!((scroll.pos, scroll.target), expected_scroll);
            assert!(bp.settings.layout_view.return_to.is_none());
            assert!(bp.settings.layout_view.return_device.is_none());
            bp.menu = None;
            bp.activate_product.close();
            bp.root_return_frame = None;
            bp.focus.current = Some(fresh);
            apply_return_with(&mut bp, Some(&origin), |_, _| panic!("retired device ticket"));
            assert_eq!(bp.focus.current, Some(fresh));
        }
    }

    #[test]
    fn m25g_covered_view_retirement_does_not_install_its_eager_opener() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        assert!(begin(&mut bp, &ctx, origin, &BindingChoice::Auto, "Fixture", None));
        bp.menu = Some(crate::bigpicture::menu::Menu::new(0.0));
        let fresh = Id::unique("m25g-other-owner");
        bp.focus.current = Some(fresh);
        bp.preferred = Some(fresh);
        assert!(close(&mut bp));
        assert!(!is_open(&bp));
        assert!(bp.settings.layout_view.return_to.is_none());
        assert_eq!((bp.focus.current, bp.preferred), (Some(fresh), Some(fresh)));
    }

    #[test]
    fn w52_view_return_is_once_bound_to_the_complete_parent_origin() {
        let ctx = Context::default();
        let new_focus = Id::unique("w52-new-parent-focus");
        let mutate: [fn(&mut ViewOrigin); 10] = [
            |o| o.visit.owner += 1,
            |o| o.visit.opened += 1,
            |o| o.online = !o.online,
            |o| o.actor_login += 1,
            |o| o.ui_login += 1,
            |o| o.wake = Some(InputStamp::default()),
            |o| o.root = PathBuf::from("different-synthetic-root"),
            |o| o.install = Some(SelectedInstallation { path: PathBuf::from("different-copy"), version: "new".into() }),
            |o| o.preference_revision += 1,
            |o| o.binding_revision += 1,
        ];
        for change in mutate {
            let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
            let mut opened = ctx.run_ui(fixture_input(vec![]), |ui| {
                assert!(begin(&mut bp, ui.ctx(), origin.clone(), &BindingChoice::Auto, "Fixture", None));
            });
            finish_frame(&ctx, &mut opened);
            let mut back = ctx.run_ui(fixture_input(vec![]), |ui| {
                let mut batch = vec![(Press::B, false)];
                assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
                assert_eq!(bp.focus.current, Some(opener_id(42)));
            });
            finish_frame(&ctx, &mut back);
            assert_eq!(bp.settings.layout_view.return_to.as_ref(), Some(&origin));
            let mut next = origin.clone();
            change(&mut next);
            bp.focus.current = Some(new_focus);
            bp.preferred = Some(new_focus);
            apply_return_for_origin(&mut bp, Some(&next));
            assert_eq!(bp.focus.current, Some(new_focus));
            assert_eq!(bp.preferred, Some(new_focus));
            assert!(bp.settings.layout_view.return_to.is_none());
            // No later visit may replay a rejected ticket.
            apply_return_for_origin(&mut bp, Some(&origin));
            assert_eq!(bp.focus.current, Some(new_focus));
        }

        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let mut opened = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &BindingChoice::Auto, "Fixture", None));
        });
        finish_frame(&ctx, &mut opened);
        let mut back = ctx.run_ui(fixture_input(vec![]), |_| assert!(close(&mut bp)));
        finish_frame(&ctx, &mut back);
        bp.focus.current = Some(new_focus);
        apply_return_for_origin(&mut bp, Some(&origin));
        assert_eq!(bp.focus.current, Some(opener_id(42)));
        bp.focus.current = Some(new_focus);
        apply_return_for_origin(&mut bp, Some(&origin));
        assert_eq!(bp.focus.current, Some(new_focus));

        // A transiently missing live origin must consume the ticket too.
        bp.settings.layout_view.return_to = Some(origin.clone());
        apply_return_for_origin(&mut bp, None);
        assert!(bp.settings.layout_view.return_to.is_none());
        assert_eq!(bp.focus.current, Some(new_focus));
        apply_return_for_origin(&mut bp, Some(&origin));
        assert!(bp.settings.layout_view.return_to.is_none());
        assert_eq!(bp.focus.current, Some(new_focus));
    }

    #[test]
    fn w53_view_revision_retirement_returns_only_to_rechecked_parent_and_device() {
        let ctx = Context::default();
        let opener = opener_id(42);
        for (revision, swapped, covered, newer_revision, new_visit) in [
            (false, false, false, false, false),
            (true, true, false, false, false),
            (true, false, true, false, false),
            (true, false, false, true, false),
            (true, false, false, false, true),
            (true, false, false, false, false),
        ] {
            let mut bp = Box::<BigPicture>::default();
            let origin = prepare_virtual_host(&mut bp, &ctx, ActiveSkin::SteamGameMode);
            let choice = BindingChoice::Auto;
            virtual_open(&ctx, &mut bp, &origin, &choice);
            let pad = ("fixture".into(), "SDL3", 1, 2, Some(7), client::pads::ConnectionKind::Wired);
            let original = ViewDevices(vec![pad]);
            let mut observed = original.clone();
            if swapped {
                observed.0[0].4 = Some(8);
            }
            let view = bp.settings.layout_view.active.as_mut().unwrap();
            view.devices = Some(original);
            let old_scope = view.scope.surface_id(ViewSurface::Gamepad);
            let mut at_retirement = origin.clone();
            if revision {
                at_retirement.binding_revision += 1;
                at_retirement.preference_revision += 1;
            }
            if new_visit {
                at_retirement.visit.opened += 1;
            }
            let mut retired = ctx.run_ui(fixture_input(vec![]), |_| {
                invalidate_for_origin(&mut bp, Some(&at_retirement));
                assert!(!is_open(&bp));
                assert!(transition_frame(&bp, &ctx));
                assert_eq!(bp.focus.current, Some(old_scope));
                let scroll = bp.scroller("page");
                assert_eq!((scroll.pos, scroll.target), (0.0, 0.0));
            });
            finish_frame(&ctx, &mut retired);

            let fresh = Id::unique("w53-new-parent-or-overlay-focus");
            if covered {
                bp.root_return_frame = Some(ctx.cumulative_frame_nr());
                bp.focus.current = Some(fresh);
            }
            let mut current = at_retirement;
            if newer_revision {
                current.binding_revision += 1;
            }
            let mut checked = false;
            apply_return_with(&mut bp, Some(&current), |_, ticket| {
                checked = true;
                ticket.devices.can_restore(&observed)
            });
            let may_restore = !covered && !newer_revision && !new_visit;
            assert_eq!(checked, may_restore);
            assert_eq!(bp.focus.current, Some(if may_restore { opener } else if covered { fresh } else { old_scope }));
            let scroll = bp.scroller("page");
            assert_eq!((scroll.pos, scroll.target),
                if may_restore && !swapped { (28.0, 40.0) } else { (0.0, 0.0) });
            assert!(bp.settings.layout_view.return_to.is_none());
            assert!(bp.settings.layout_view.return_device.is_none());
            bp.focus.current = Some(fresh);
            apply_return_with(&mut bp, Some(&current), |_, _| panic!("return replayed"));
            assert_eq!(bp.focus.current, Some(fresh));
        }
    }

    #[test]
    fn w52_view_global_revocation_never_restores_retired_parent_scroll_or_focus() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let mut opened = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &BindingChoice::Auto, "Fixture", None));
        });
        finish_frame(&ctx, &mut opened);
        let new_focus = Id::unique("w52-current-visit-focus");
        bp.focus.current = Some(new_focus);
        bp.preferred = Some(new_focus);
        {
            let scroll = bp.scroller("page");
            scroll.pos = 4.0;
            scroll.target = 9.0;
        }
        let mut revoked = ctx.run_ui(fixture_input(vec![]), |_| invalidate(&mut bp));
        finish_frame(&ctx, &mut revoked);
        assert!(!is_open(&bp));
        assert!(bp.settings.layout_view.return_to.is_none());
        assert_eq!(bp.focus.current, Some(new_focus));
        assert_eq!(bp.preferred, Some(new_focus));
        let scroll = bp.scroller("page");
        assert_eq!((scroll.pos, scroll.target), (4.0, 9.0));

        // Also retire a pending deferred return if the link changes after B.
        bp.settings.layout_view.return_to = Some(origin);
        invalidate(&mut bp);
        assert!(bp.settings.layout_view.return_to.is_none());
    }

    #[test]
    fn w18_view_layout_retires_same_owner_login() {
        for change_actor in [false,true] {
            let ctx=Context::default();
            let (mut bp,origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
            let saved=BindingChoice::LocalFile(PathBuf::from("not-read.vdf"));
            virtual_open(&ctx,&mut bp,&origin,&saved);
            let mut next=origin.clone();
            if change_actor { next.actor_login += 1; } else { next.ui_login += 1; }
            let mut out=ctx.run_ui(RawInput { screen_rect:Some(screen()),..Default::default() },|ui| {
                assert_eq!(draw_active(&mut bp,ui,Some(&next),&saved,20.0,14.0,860.0,1.0),Some(0.0));
            });
            finish_frame(&ctx, &mut out);
            assert!(!is_open(&bp) && bp.settings.layout_view.assets.is_none());
        }
    }

    #[test]
    fn m5_view_layout_host_rejects_changed_origin_and_auto_does_not_invent_a_mapping() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let mut old = origin.clone();
        old.preference_revision -= 1;
        let saved = BindingChoice::LocalFile(PathBuf::from("not-read.vdf"));
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Private stale synthetic VDF");
        remember_parsed_document(&mut bp, &old, &saved, &doc);
        virtual_open(&ctx, &mut bp, &origin, &saved);
        let mut first = ctx.run_ui(fixture_input(vec![enter_edge(false)]), |ui| {
            assert!(!fixture_confirm(ui, false));
            assert!(draw_active(&mut bp, ui, Some(&origin), &saved, 20.0, 14.0, 860.0, 1.0).is_some());
        });
        finish_frame(&ctx, &mut first);
        assert!(!first.shapes.iter().any(|shape| contains(&shape.shape, "Private stale synthetic VDF")));
        assert!(first.shapes.iter().any(|shape| contains(&shape.shape, layout_unresolved())));

        let mut replaced = origin.clone();
        replaced.visit.owner += 1;
        let mut retired = ctx.run_ui(
            RawInput { screen_rect: Some(screen()), events: vec![Event::Key { key: egui::Key::Enter,
                physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }], ..Default::default() },
            |ui| assert_eq!(draw_active(&mut bp, ui, Some(&replaced), &saved, 20.0, 14.0, 860.0, 1.0), Some(0.0)),
        );
        finish_frame(&ctx, &mut retired);
        assert!(!is_open(&bp));
        assert!(bp.settings.layout_view.assets.is_none());

        let (mut default_bp, default_origin) = virtual_host(&ctx, ActiveSkin::AuroraDefault);
        assert!(!begin(&mut default_bp, &ctx, default_origin, &BindingChoice::Auto, "Default fixture", None));
    }

    fn synthetic_payload(document: Result<Option<LayoutDocument>, ()>) -> ReadPayload {
        ReadPayload { document, local_preview: None, template: None, cfg: None, gyro_cfg: Err(()) }
    }

    #[test]
    fn m27i_offline_builtin_preview_rejects_other_document_and_retired_scope() {
        let ctx=Context::default();
        let (mut bp,mut origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
        origin.online=false; origin.actor_login=0;
        let choice=BindingChoice::Template(client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Keyboard));
        let exact=client::binding_document(&choice,std::path::Path::new(""),0,origin.visit.game).unwrap();
        assert!(may_read_local_preview(&origin,&choice));
        let mut online=origin.clone(); online.online=true; online.actor_login=9;
        assert!(!may_read_local_preview(&online,&choice));
        let mut frame=ctx.run_ui(fixture_input(vec![]),|ui|{
            assert!(begin(&mut bp,ui.ctx(),origin.clone(),&choice,"Fixture",None));
            bp.settings.layout_view.active.as_mut().unwrap().read=Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut frame);
        let key=bp.settings.layout_view.active.as_ref().unwrap().read_key();
        let mut other=exact.clone();other.set_title("synthetic unrelated body");
        let payload=|doc|ReadPayload{document:Err(()),local_preview:Some(doc),
            template:None,cfg:None,gyro_cfg:Err(())};
        let mut frame=ctx.run_ui(fixture_input(vec![]),|ui|{
            assert!(publish_read(&mut bp.settings.layout_view,&key,payload(other.clone()),ui.ctx()));
            let view=bp.settings.layout_view.active.as_mut().unwrap();
            assert_eq!(view.read,Some(ReadState::Failed));
            assert_eq!(view.snapshot.group_count(ViewSelection::default()),0);
            view.read=Some(ReadState::Checking);
            let mut retired=key.clone();retired.origin.preference_revision+=1;
            assert!(!publish_read(&mut bp.settings.layout_view,&retired,payload(exact.clone()),ui.ctx()));
            assert!(publish_read(&mut bp.settings.layout_view,&key,payload(exact.clone()),ui.ctx()));
            let view=bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.read,Some(ReadState::Preview));
            assert_eq!(view.snapshot.group_count(ViewSelection::default()),1);
            assert_eq!(view.snapshot.group_count(ViewSelection{surface:ViewSurface::Desktop,group:0}),0);
            assert!(view.gyro_document.is_none() && view.gyro_cfg.is_err());
        });
        finish_frame(&ctx, &mut frame);
    }

    #[test]
    fn w50_view_offline_explicit_local_preview_is_scoped_and_never_resolved() {
        let ctx=Context::default();
        let (mut bp,mut origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
        origin.online=false;
        origin.actor_login=0;
        let choice=BindingChoice::LocalFile(PathBuf::from("synthetic-no-read.vdf"));
        assert!(may_read_local_preview(&origin,&choice));
        assert!(!may_read_local_preview(&origin,&BindingChoice::Auto));
        assert!(!may_read_local_preview(&origin,&BindingChoice::Workshop(77)));
        let mut online=origin.clone();online.online=true;online.actor_login=9;
        assert!(!may_read_local_preview(&online,&choice));
        let mut no_login=origin.clone();no_login.ui_login=0;
        assert!(!may_read_local_preview(&no_login,&choice));

        let raw=r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "game_action second second_command" } } } }
            } }
            "preset" { "name" "first" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "name" "second" "group_source_bindings" { "2" "button_diamond active" } }
        }"#;
        let doc=LayoutDocument::parse(raw).unwrap();
        let original=doc.write();
        let mut start=ctx.run_ui(fixture_input(vec![]),|ui|{
            assert!(begin(&mut bp,ui.ctx(),origin.clone(),&choice,"Fixture",None));
            bp.settings.layout_view.active.as_mut().unwrap().read=Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut start);
        let key=bp.settings.layout_view.active.as_ref().unwrap().read_key();
        let mut stale=key.clone();stale.origin.preference_revision+=1;
        let payload=||ReadPayload{document:Err(()),local_preview:Some(doc.clone()),template:None,cfg:None,gyro_cfg:Err(())};
        let mut ready=ctx.run_ui(fixture_input(vec![]),|ui|{
            assert!(!publish_read(&mut bp.settings.layout_view,&stale,payload(),ui.ctx()));
            assert!(publish_read(&mut bp.settings.layout_view,&key,payload(),ui.ctx()));
            let view=bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.read,Some(ReadState::Preview));
            assert_eq!(view.snapshot.group_count(view.selection),2);
            assert_eq!(view.snapshot.group_count(ViewSelection{surface:ViewSurface::Desktop,group:0}),0);
        });
        finish_frame(&ctx, &mut ready);
        let mut group=ctx.run_ui(fixture_input(vec![]),|ui|{
            let mut batch=vec![(Press::Rb,false),(Press::A,false)];
            assert!(capture(&mut bp,ui.ctx(),&mut batch,true) && batch.is_empty());
            let view=bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection.group,1);
            assert_eq!(bp.focus.current,Some(view.scope.group_button(true)));
        });
        finish_frame(&ctx, &mut group);
        // Explicit group/source replacement with a different real command
        // at that reused index must retire the selected group to the first.
        let changed=LayoutDocument::parse(&raw.replace("second_command","different_current")).unwrap();
        let mut replaced=ctx.run_ui(fixture_input(vec![]),|ui|{
            bp.settings.layout_view.active.as_mut().unwrap().read=Some(ReadState::Checking);
            assert!(publish_read(&mut bp.settings.layout_view,&key,ReadPayload{
                document:Err(()),local_preview:Some(changed.clone()),template:None,cfg:None,gyro_cfg:Err(()),
            },ui.ctx()));
            assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().selection.group,0);
            bp.settings.layout_view.active.as_mut().unwrap().read=Some(ReadState::Checking);
            assert!(publish_read(&mut bp.settings.layout_view,&key,synthetic_payload(Ok(Some(doc.clone()))),ui.ctx()));
            assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().read,Some(ReadState::Failed));
            assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().snapshot.group_count(ViewSelection::default()),0);
        });
        finish_frame(&ctx, &mut replaced);
        // A no-op RB on current Gamepad is still owned here and cannot
        // activate the focused Back button with the simultaneous A.
        let mut boundary=ctx.run_ui(fixture_input(vec![]),|ui|{
            let scope=bp.settings.layout_view.active.as_ref().unwrap().scope;
            bp.focus.current=Some(scope.back_id());
            let mut batch=vec![(Press::Rb,false),(Press::A,false)];
            assert!(capture(&mut bp,ui.ctx(),&mut batch,true) && batch.is_empty());
            assert!(is_open(&bp));
        });
        finish_frame(&ctx, &mut boundary);
        let mut back=ctx.run_ui(fixture_input(vec![]),|ui|{
            let mut batch=vec![(Press::A,false),(Press::Rb,false),(Press::B,false)];
            assert!(capture(&mut bp,ui.ctx(),&mut batch,true) && batch.is_empty());
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current,Some(opener_id(42)));
            let scroll=bp.scroller("page");
            assert_eq!((scroll.pos,scroll.target),(28.0,40.0));
        });
        finish_frame(&ctx, &mut back);
        assert_eq!(doc.write(),original);
    }

    #[test]
    fn w50_view_read_cold_single_flight_survives_back_and_reset() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let mut opened = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Cold", None));
            let state = &mut bp.settings.layout_view;
            state.active.as_mut().unwrap().read = Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut opened);
        let state = &mut bp.settings.layout_view;
        let old = state.active.as_ref().unwrap().read_key();
        let retired = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::sync_channel(1);
        state.flight = Some(ReadFlight { key: old.clone(), started: Instant::now(), retired: retired.clone(), result });
        assert!(state.take_read().is_none());
        assert!(state.flight.is_some(), "still one real outstanding read");

        let mut back = ctx.run_ui(fixture_input(vec![]), |ui| {
            let mut batch = vec![(Press::A, false), (Press::B, false), (Press::Rb, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
            assert_eq!(bp.scroller("page").pos, 28.0);
            assert_eq!(bp.scroller("page").target, 40.0);
        });
        finish_frame(&ctx, &mut back);
        assert!(retired.load(Ordering::Acquire));
        assert!(bp.settings.layout_view.flight.is_some(), "B is revocation, not permission to start another read");
        bp.settings.layout_view.reset();
        assert!(bp.settings.layout_view.flight.is_some(), "relogin reset also retains the outstanding flight");

        let mut fresh = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "New", None));
            bp.settings.layout_view.active.as_mut().unwrap().read = Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut fresh);
        let state = &mut bp.settings.layout_view;
        let current = state.active.as_ref().unwrap().read_key();
        assert_ne!(old.generation, current.generation);
        assert!(state.take_read().is_none() && state.flight.is_some());
        let mut late = LayoutDocument::automatic();
        late.set_title("Late revoked fixture");
        assert!(send.try_send(synthetic_payload(Ok(Some(late)))).is_ok());
        assert!(state.take_read().is_none() && state.flight.is_none());
        assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Checking));

        let fresh = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "Current action" }
        }"#).unwrap();
        let template = GameControllerLayout::for_app(42,
            client::pads::templates::ControllerTemplateId::NintendoFaceLayout);
        let cfg = ViewConfig {
            radial_menu: ViewMenu { enabled: true, slots: vec!["Synthetic direct saved radial".into()] },
            touch_menu: ViewMenu { enabled: false, slots: vec!["Not visible".into()] },
        };
        let before = state.active.as_ref().unwrap();
        let expected = ViewLayoutSnapshot::from_resolved_snapshot(before.scope, &before.title, &choice,
            Some(&fresh), None, Some(&template), Some(&cfg), i18n::language().code()).unwrap();
        assert!(publish_read(state, &current, ReadPayload {
            document: Ok(Some(fresh)), local_preview: None, template: Some(template), cfg: Some(cfg), gyro_cfg: Err(()),
        }, &ctx));
        let view = state.active.as_ref().unwrap();
        assert_eq!(view.snapshot, expected);
        assert_eq!(view.read, Some(ReadState::Ready));
        assert_eq!(view.snapshot.group_count(view.selection), 1);
    }

    #[test]
    fn w50_view_read_requires_every_scope_field_and_distinguishes_absent_failed() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let mut out = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Cold", None));
            bp.settings.layout_view.active.as_mut().unwrap().read = Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut out);
        let state = &mut bp.settings.layout_view;
        let current = state.active.as_ref().unwrap().read_key();
        let mut foreign = Vec::new();
        for edit in [
            (|key: &mut ReadKey| key.origin.visit.owner += 1) as fn(&mut ReadKey),
            |key| key.origin.visit.game += 1,
            |key| key.origin.visit.opened += 1,
            |key| key.origin.actor_login += 1,
            |key| key.origin.ui_login += 1,
            |key| key.origin.wake = Some(InputStamp::default()),
            |key| key.origin.binding_revision += 1,
            |key| key.origin.preference_revision += 1,
            |key| key.origin.online = false,
            |key| key.origin.root = PathBuf::from("other-synthetic-root"),
            |key| key.origin.install = Some(SelectedInstallation { path: PathBuf::from("other-copy"), version: "v2".into() }),
            |key| key.choice = BindingChoice::Community(7),
            |key| key.generation += 1,
        ] {
            let mut key = current.clone();
            edit(&mut key);
            foreign.push(key);
        }
        for key in foreign {
            assert!(!publish_read(state, &key, synthetic_payload(Ok(None)), &ctx));
            assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Checking));
        }
        assert!(publish_read(state, &current, synthetic_payload(Ok(None)), &ctx));
        assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Missing));
        assert_eq!(ReadState::Missing.caption(), Some(i18n::t!("No source layout")));
        // A second result for a concluded read cannot override it.
        assert!(!publish_read(state, &current, synthetic_payload(Err(())), &ctx));
        state.active.as_mut().unwrap().read = Some(ReadState::Checking);
        assert!(publish_read(state, &current, synthetic_payload(Err(())), &ctx));
        assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Failed));
        assert_eq!(ReadState::Failed.caption(), Some(i18n::t!("Source layout unavailable")));
    }

    fn footer_edge(key: egui::Key, pressed: bool, repeat: bool) -> Event {
        Event::Key { key, physical_key: Some(key), pressed, repeat, modifiers: Modifiers::NONE }
    }

    #[test]
    fn w52_view_mapped_empty_footer_relayout_retires_old_back_focus_and_press() {
        let ctx=Context::default();
        ui::install_fonts(&ctx);
        let (mut bp,origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
        let choice=BindingChoice::Auto;
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "preset" { "id" "0" "name" "Gamepad" "group_source_bindings" { "1" "button_diamond active" } }
        }"#).unwrap();
        let original=doc.write();
        let mut opened=ctx.run_ui(fixture_input(vec![]),|ui|{
            assert!(begin(&mut bp,ui.ctx(),origin.clone(),&choice,"Fixture",None));
            bp.settings.layout_view.active.as_mut().unwrap().read=Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut opened);
        let key=bp.settings.layout_view.active.as_ref().unwrap().read_key();
        for mapped in [true,false,true] {
            let mut result=ctx.run_ui(fixture_input(vec![]),|ui|{
                let view=bp.settings.layout_view.active.as_mut().unwrap();
                let previous=view.snapshot.clone();
                let selection=view.selection;
                let scope=view.scope;
                view.read=Some(ReadState::Checking);
                bp.focus.current=Some(scope.back_id());
                bp.focus.begin(ui,None,true);
                assert!(publish_read(&mut bp.settings.layout_view,&key,
                    synthetic_payload(Ok(mapped.then(||doc.clone()))),ui.ctx()));
                let current=bp.settings.layout_view.active.as_ref().unwrap();
                assert_eq!(current.snapshot.has_source_mapping(current.selection),mapped);
                assert_eq!(view_read_relayout(Some((&previous,selection)),current,Some(scope.back_id())),
                    (true,true,true));
                assert_eq!(view_read_relayout(Some((&previous,selection)),current,Some(scope.surface_id(ViewSurface::Gamepad))),
                    (true,false,true));
                assert!(apply_read_relayout(&mut bp.focus,Some((&previous,selection)),current));
                assert_eq!(bp.focus.current,Some(scope.surface_id(current.selection.surface)));
                assert!(!bp.focus.take_press(),"the old Back confirm must already be retired");
                assert!(transition_frame(&bp,ui.ctx()));
                // Same-frame old confirmation is not a Back or a new map action.
                assert!(draw_active_with(&mut bp,ui,Some(&origin),&choice,20.0,20.0,860.0,1.5,
                    |bp,_| bp.settings.layout_view.active.as_ref().is_some_and(|v|
                        v.read_key()==key && v.read==Some(if mapped {ReadState::Ready}else{ReadState::Missing}))).is_some());
                assert!(is_open(&bp));
            });
            finish_frame(&ctx, &mut result);
        }
        let mut back=ctx.run_ui(fixture_input(vec![]),|ui|{
            let mut presses=vec![(Press::B,false),(Press::A,false)];
            assert!(capture(&mut bp,ui.ctx(),&mut presses,true)&&presses.is_empty());
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current,Some(opener_id(42)));
            assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(28.0,40.0));
        });
        finish_frame(&ctx, &mut back);
        assert_eq!(doc.write(),original);
    }

    #[test]
    fn m19l_a_lb_rb_missing_view_keeps_real_tabs_and_only_b_returns_to_parent() {
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        virtual_open(&ctx, &mut bp, &origin, &choice);
        let devices = |generation| ViewDevices(vec![("fixture".into(),"fixture",1,2,generation,client::pads::ConnectionKind::Wired)]);
        let view = bp.settings.layout_view.active.as_mut().unwrap();
        let scope = view.scope;
        let key = view.read_key();
        view.read = Some(ReadState::Checking);
        view.devices = Some(devices(Some(7)));
        assert!(publish_read(&mut bp.settings.layout_view, &key, synthetic_payload(Ok(None)), &ctx));
        let refresh = |bp: &mut BigPicture, _: &Context| bp.settings.layout_view.active.as_ref()
            .is_some_and(|v| v.read_key()==key && v.read==Some(ReadState::Missing));
        for (press, proof, witness, expected) in [
            (None, Some(7), DeviceWitness::Current, ViewSurface::Gamepad),
            (Some(Press::Lb), Some(7), DeviceWitness::Current, ViewSurface::Desktop),
            (Some(Press::Rb), None, DeviceWitness::EmptyOnly, ViewSurface::Gamepad),
            (None, Some(7), DeviceWitness::Current, ViewSurface::Gamepad),
        ] {
            let mut output = ctx.run_ui(fixture_input(vec![]), |ui| {
                let mut edges: Vec<_> = press.iter().copied().map(|p| (p,false)).collect();
                assert!(capture(&mut bp,ui.ctx(),&mut edges,true) && edges.is_empty());
                let view = bp.settings.layout_view.active.as_mut().unwrap();
                assert_eq!(view.check_devices(&devices(proof)), witness);
                assert_eq!(view.selection, ViewSelection { surface: expected, group: 0 });
                assert!(!view.snapshot.has_source_mapping(view.selection));
                assert_eq!(bp.focus.current, Some(scope.surface_id(expected)));
                bp.focus.begin(ui,None,false);
                assert!(draw_active_with(&mut bp,ui,Some(&origin),&choice,20.0,20.0,860.0,1.5,refresh).is_some());
                assert!(bp.focus.exists(scope.surface_id(expected)));
                assert_eq!(bp.focus.current, Some(scope.surface_id(expected)));
                assert!(is_open(&bp));
            });
            finish_frame(&ctx, &mut output);
        }
        let mut output = ctx.run_ui(fixture_input(vec![]), |ui| {
            let mut back = vec![(Press::B,false)];
            assert!(capture(&mut bp,ui.ctx(),&mut back,true) && back.is_empty());
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current, Some(scope.surface_id(ViewSurface::Gamepad)));
            let observed=devices(Some(7));
            apply_return_with(&mut bp,Some(&origin),|_,ticket|ticket.devices.can_restore(&observed));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
        });
        finish_frame(&ctx, &mut output);
    }

    #[test]
    fn m19l_unattested_empty_display_cannot_hide_hotplug_or_authorize_saved_content() {
        let ctx=Context::default();
        let (mut bp,origin)=virtual_host(&ctx,ActiveSkin::SteamGameMode);
        virtual_open(&ctx,&mut bp,&origin,&BindingChoice::Auto);
        let pad=|name:&str,generation| ViewDevices(vec![(name.to_owned(),"fixture",1,2,generation,client::pads::ConnectionKind::Wired)]);
        let view=bp.settings.layout_view.active.as_mut().unwrap();
        view.devices=Some(pad("one",Some(7)));
        for read in [ReadState::Checking,ReadState::Failed,ReadState::Preview,ReadState::Ready] {
            view.read=Some(read);
            assert_eq!(view.check_devices(&pad("one",None)), DeviceWitness::Replaced);
        }
        view.read=Some(ReadState::Missing);
        assert_eq!(view.check_devices(&pad("one",None)),DeviceWitness::EmptyOnly);
        assert_eq!(view.check_devices(&pad("one",Some(8))),DeviceWitness::Replaced);
        assert_eq!(view.check_devices(&pad("other",Some(7))),DeviceWitness::Replaced);
        assert_eq!(view.check_devices(&ViewDevices(vec![])),DeviceWitness::Replaced);
        view.devices=Some(pad("one",None));
        assert_eq!(view.check_devices(&pad("one",Some(7))),DeviceWitness::Current);
        assert_eq!(view.check_devices(&pad("one",Some(8))),DeviceWitness::Replaced);
    }

    #[test]
    fn w50_view_surface_order_uses_physical_keys_and_group_local_shoulders() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "preset" { "id" "0" "name" "One" }
            "preset" { "id" "1" "name" "Two" }
        }"#).unwrap();
        let mut opened = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
        });
        finish_frame(&ctx, &mut opened);
        let mut first = ctx.run_ui(fixture_input(vec![footer_edge(egui::Key::F6, true, false)]), |ui| {
            let mut batch = vec![(Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Desktop, group: 0 });
            assert_eq!(bp.focus.current, Some(view.scope.surface_id(ViewSurface::Desktop)));
            assert!(transition_frame(&bp, ui.ctx()));
        });
        finish_frame(&ctx, &mut first);
        let mut next = ctx.run_ui(fixture_input(vec![footer_edge(egui::Key::F6, false, false)]), |ui| {
            let mut batch = vec![(Press::Rb, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Gamepad, group: 0 });
            assert_eq!(bp.focus.current, Some(view.scope.surface_id(ViewSurface::Gamepad)));
        });
        finish_frame(&ctx, &mut next);
        let mut group = ctx.run_ui(fixture_input(vec![]), |ui| {
            let mut batch = vec![(Press::Rb, false), (Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Gamepad, group: 1 });
            assert_eq!(bp.focus.current, Some(view.scope.group_button(true)));
        });
        finish_frame(&ctx, &mut group);
        let mut opposite = ctx.run_ui(fixture_input(vec![
            footer_edge(egui::Key::F6, true, false), footer_edge(egui::Key::F7, true, false),
        ]), |ui| {
            let mut batch = vec![(Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().selection.group, 1);
        });
        finish_frame(&ctx, &mut opposite);
        // Fresh A is not suppressed by a retired transition on the next frame.
        let mut lateral = ctx.run_ui(fixture_input(vec![
            footer_edge(egui::Key::F6, false, false), footer_edge(egui::Key::F7, false, false),
        ]), |ui| {
            let scope = bp.settings.layout_view.active.as_ref().unwrap().scope;
            bp.focus.current = Some(scope.surface_id(ViewSurface::Gamepad));
            let mut batch = vec![(Press::Move(Dir::Left), false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            assert_eq!(bp.focus.current, Some(scope.surface_id(ViewSurface::Desktop)));
            let mut batch = vec![(Press::Move(Dir::Right), false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            assert_eq!(bp.focus.current, Some(scope.surface_id(ViewSurface::Gamepad)));
            let mut batch = vec![(Press::A, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
            assert_eq!(batch, [(Press::A, false)]);
        });
        finish_frame(&ctx, &mut lateral);
        let mut desktop = ctx.run_ui(fixture_input(vec![footer_edge(egui::Key::F6, true, false)]), |ui| {
            let mut batch = Vec::new();
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Desktop, group: 0 });
            assert_eq!(view.gamepad_group, 1);
            assert_eq!(bp.focus.current, Some(view.scope.surface_id(ViewSurface::Desktop)));
        });
        finish_frame(&ctx, &mut desktop);
        let mut gamepad = ctx.run_ui(fixture_input(vec![
            footer_edge(egui::Key::F6, false, false), footer_edge(egui::Key::F7, true, false),
        ]), |ui| {
            let mut batch = Vec::new();
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
            // A surface change keeps the same Gamepad action-set group.
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Gamepad, group: 1 });
            assert_eq!(view.gamepad_group, 1);
            assert_eq!(bp.focus.current, Some(view.scope.surface_id(ViewSurface::Gamepad)));
        });
        finish_frame(&ctx, &mut gamepad);
        let mut back = ctx.run_ui(fixture_input(vec![footer_edge(egui::Key::F6, true, false)]), |ui| {
            let mut batch = vec![(Press::A, false), (Press::B, false)];
            assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
            assert!(!is_open(&bp));
            assert_eq!(bp.focus.current, Some(opener_id(42)));
        });
        finish_frame(&ctx, &mut back);
    }


    #[test]
    fn w52_view_lower_callout_lateral_navigation_stays_read_only() {
        for scale in [1.42, 1.5] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
            let choice = BindingChoice::Auto;
            let doc = LayoutDocument::parse(r#""controller_mappings" {
                "controller_type" "controller_neptune"
                "group" { "id" "1" "mode" "gyroscope" }
                "preset" { "id" "0" "name" "Gamepad" "group_source_bindings" { "1" "gyro active" } }
            }"#).unwrap();
            let original = doc.write();
            let selection = ViewSelection::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let input = || RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut opened = ctx.run_ui(input(), |ui| {
                assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Synthetic deck", Some(&doc)));
            });
            finish_frame(&ctx, &mut opened);
            let view = bp.settings.layout_view.active.as_ref().unwrap();
            let scope = view.scope;
            let snapshot = view.snapshot.clone();
            let (left, gyro) = view_only::lower_navigation_fixture_ids(scope, selection);
            bp.focus.current = Some(left);
            let mut first = ctx.run_ui(input(), |ui| {
                bp.focus.begin(ui, None, false);
                assert!(draw_active(&mut bp, ui, Some(&origin), &choice, 64.0, 50.0, 1792.0, scale).is_some());
                assert!(bp.focus.exists(left) && bp.focus.exists(gyro));
            });
            finish_frame(&ctx, &mut first);
            for (dir, expected) in [(Dir::Right, gyro), (Dir::Left, left)] {
                let mut moved = ctx.run_ui(input(), |ui| {
                    let mut batch = vec![(Press::Move(dir), false), (Press::A, false), (Press::X, false)];
                    assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
                    assert_eq!(batch, [(Press::Move(dir), false)]);
                    bp.focus.begin(ui, Some(dir), false);
                    assert!(draw_active(&mut bp, ui, Some(&origin), &choice, 64.0, 50.0, 1792.0, scale).is_some());
                    assert_eq!(bp.focus.current, Some(expected));
                    let view = bp.settings.layout_view.active.as_ref().unwrap();
                    assert_eq!(view.selection, selection);
                    assert_eq!(view.snapshot, snapshot);
                });
                finish_frame(&ctx, &mut moved);
            }
            let mut back = ctx.run_ui(input(), |ui| {
                let mut batch = vec![(Press::Move(Dir::Right), false), (Press::B, false), (Press::A, false)];
                assert!(capture(&mut bp, ui.ctx(), &mut batch, true) && batch.is_empty());
                assert!(!is_open(&bp));
                assert_eq!(bp.focus.current, Some(opener_id(42)));
                let scroll = bp.scroller("page");
                assert_eq!((scroll.pos, scroll.target), (28.0, 40.0));
            });
            finish_frame(&ctx, &mut back);
            assert_eq!(doc.write(), original);
        }
    }

    #[test]
    fn w50_view_read_deadline_retires_without_freeing_the_outstanding_lane() {
        let ctx = Context::default();
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let mut out = ctx.run_ui(fixture_input(vec![]), |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Slow", None));
            bp.settings.layout_view.active.as_mut().unwrap().read = Some(ReadState::Checking);
        });
        finish_frame(&ctx, &mut out);
        let state = &mut bp.settings.layout_view;
        let key = state.active.as_ref().unwrap().read_key();
        let retired = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::sync_channel(1);
        let started = Instant::now();
        state.active.as_mut().unwrap().opened_at = started;
        state.flight = Some(ReadFlight { key, started, retired: retired.clone(), result });
        assert!(!state.expire_read(started + VIEW_READ_DEADLINE - Duration::from_millis(1)));
        assert!(state.expire_read(started + VIEW_READ_DEADLINE));
        assert!(retired.load(Ordering::Acquire));
        assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Failed));
        assert!(state.flight.is_some() && state.take_read().is_none());
        assert!(send.try_send(synthetic_payload(Ok(None))).is_ok());
        assert!(state.take_read().is_none() && state.flight.is_none());
        assert_eq!(state.active.as_ref().unwrap().read, Some(ReadState::Failed));
    }

    #[test]
    fn m28j_stale_game_overlay_and_group_bounds_fence_view_back_and_switching() {
        // Keep large debug temporaries for host initialization and each egui
        // pass out of the libtest frame (especially on ARM64).
        #[inline(never)]
        fn boxed_host(ctx: &Context) -> (Box<BigPicture>, ViewOrigin) {
            let mut bp = Box::<BigPicture>::default();
            let origin = prepare_virtual_host(&mut bp, ctx, ActiveSkin::SteamGameMode);
            (bp, origin)
        }

        #[inline(never)]
        fn run_frame(ctx: &Context, paint: impl FnMut(&mut Ui)) {
            let mut output = ctx.run_ui(fixture_input(vec![]), paint);
            crate::test_textures::finish_frame(ctx, &mut output);
        }

        let vdf = r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" {
                "one" { "title" "First Set" }
                "two" { "title" "Second Set" }
                "Desktop" { "title" "Desktop" }
            }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {
                "button_b" { "activators" { "press" { "bindings" { "binding" "key_press VK_1B" } } } }
            } }
            "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
            "preset" { "id" "2" "name" "Desktop" "group_source_bindings" { "1" "button_diamond active" } }
        }"#;
        let doc = LayoutDocument::parse(vdf).unwrap();
        let original = doc.write();
        let ctx = Context::default();
        let (mut bp, origin) = boxed_host(&ctx);
        let choice = BindingChoice::Auto;
        run_frame(&ctx, |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
        });
        let scope = bp.settings.layout_view.active.as_ref().unwrap().scope;

        // Out-of-bounds Desktop group is rejected; valid Gamepad action-set switch succeeds.
        assert!(!select_view(&mut bp, ViewSelection { surface: ViewSurface::Desktop, group: 1 },
            scope.surface_id(ViewSurface::Desktop)));
        assert!(select_view(&mut bp, ViewSelection { surface: ViewSurface::Gamepad, group: 1 },
            scope.group_button(true)));
        assert_eq!(bp.settings.layout_view.active.as_ref().unwrap().selection,
            ViewSelection { surface: ViewSurface::Gamepad, group: 1 });

        // Foreground modal overlay owns Back instead of the underlying read-only view.
        bp.guide_chord_sheet = true;
        run_frame(&ctx, |ui| {
            let mut batch = vec![(Press::B, false)];
            assert!(!capture(&mut bp, ui.ctx(), &mut batch, true));
            assert_eq!(batch, [(Press::B, false)]);
            assert!(!handle_direct_back(&mut bp));
        });
        assert!(is_open(&bp));
        bp.guide_chord_sheet = false;

        // Switching to another game retires the stale view without consuming B.
        bp.open(Page::Controller(99), 2.0);
        run_frame(&ctx, |ui| {
            let mut batch = vec![(Press::B, false)];
            assert!(!capture(&mut bp, ui.ctx(), &mut batch, true));
            assert_eq!(batch, [(Press::B, false)]);
        });
        assert!(!is_open(&bp));
        assert!(bp.settings.layout_view.return_to.is_none());

        // Direct Back also retires a stale-game view without swallowing Back.
        let (mut bp, origin) = boxed_host(&ctx);
        run_frame(&ctx, |ui| {
            assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
        });
        bp.open(Page::Controller(99), 2.0);
        run_frame(&ctx, |_| {
            assert!(!handle_direct_back(&mut bp));
        });
        assert!(!is_open(&bp));
        assert_eq!(doc.write(), original);
    }

    #[test]
    fn w53_view_layout_explicit_pad_survives_unrelated_roster_churn() {
        // Four independent scenarios share this debug libtest frame. Only
        // retain their handles here so each egui pass has stack space on ARM64.
        #[inline(never)]
        fn roster_host(ctx: &Context) -> (Box<BigPicture>, ViewOrigin) {
            let mut bp = Box::<BigPicture>::default();
            let origin = prepare_virtual_host(&mut bp, ctx, ActiveSkin::SteamGameMode);
            (bp, origin)
        }

        // This fixture supplies a completed read, not a live client profile.
        // Keep the production retirement path and authenticate the exact visit.
        fn fixture_current(bp: &BigPicture, key: &ReadKey, state: ReadState) -> bool {
            bp.settings.layout_view.active.as_ref()
                .is_some_and(|view| view.read_key() == *key && view.read == Some(state))
        }

        use client::pads::ConnectionKind::{Wired, Wireless};
        struct LangGuard(i18n::Lang);
        impl Drop for LangGuard {
            fn drop(&mut self) { i18n::set_language(self.0); }
        }
        let _lang_guard = LangGuard(i18n::language());

        let vdf = r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" {
                "Gamepad" { "title" "Gamepad" }
                "Desktop" { "title" "Desktop" }
            }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
            } }
            "preset" { "id" "0" "name" "Gamepad" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "Desktop" "group_source_bindings" { "1" "button_diamond active" } }
        }"#;
        let doc = LayoutDocument::parse(vdf).unwrap();
        let original = doc.write();

        let pad_a = ("sdl-a".to_owned(), "SDL3", 0x28de, 0x1205, Some(7), Wired);
        let pad_b1 = ("sdl-b".to_owned(), "SDL3", 0x045e, 0x02ea, Some(9), Wireless);
        let pad_b2 = ("sdl-b".to_owned(), "SDL3", 0x045e, 0x02ea, Some(10), Wireless);
        let pad_a_replug = ("sdl-a".to_owned(), "SDL3", 0x28de, 0x1205, Some(8), Wired);
        let pad_a_wireless = ("sdl-a".to_owned(), "SDL3", 0x28de, 0x1205, Some(7), Wireless);
        let pad_a_unknown = ("sdl-a".to_owned(), "SDL3", 0x28de, 0x1205, None, Wired);
        let pad_b_dup_gen = ("sdl-b".to_owned(), "SDL3", 0x045e, 0x02ea, Some(7), Wireless);

        let only_a = ViewDevices(vec![pad_a.clone()]);
        let a_and_b1 = ViewDevices(vec![pad_a.clone(), pad_b1.clone()]);
        let a_and_b2 = ViewDevices(vec![pad_a.clone(), pad_b2.clone()]);
        let only_b1 = ViewDevices(vec![pad_b1.clone()]);
        let a_replug_b1 = ViewDevices(vec![pad_a_replug.clone(), pad_b1.clone()]);
        let a_wireless = ViewDevices(vec![pad_a_wireless.clone()]);
        let a_unknown = ViewDevices(vec![pad_a_unknown.clone()]);
        let a_unknown_b1 = ViewDevices(vec![pad_a_unknown.clone(), pad_b1.clone()]);
        let dup_id = ViewDevices(vec![pad_a.clone(), pad_a.clone()]);
        let dup_gen = ViewDevices(vec![pad_a.clone(), pad_b_dup_gen.clone()]);

        // Unselected A+B never borrows a neighbour's mapping or survives B churn.
        assert!(choose_local_pad(&["sdl-a", "sdl-b"], None, |id| *id).is_none());
        assert_eq!(choose_local_pad(&["sdl-a", "sdl-b"], Some("sdl-a"), |id| *id), Some(&"sdl-a"));
        assert!(!only_a.can_restore_for(&a_and_b1, None, false));
        // Explicit A ignores unrelated B churn only when A itself is unique, fresh and verified.
        assert!(only_a.can_restore_for(&a_and_b1, Some(("sdl-a", 7)), true));
        assert!(only_a.can_restore_for(&a_and_b2, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&a_and_b1, Some(("sdl-a", 7)), false));
        assert!(!only_a.can_restore_for(&only_b1, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&a_replug_b1, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&a_wireless, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&a_unknown, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&dup_id, Some(("sdl-a", 7)), true));
        assert!(!only_a.can_restore_for(&dup_gen, Some(("sdl-a", 7)), true));

        // Single Context and single texture consumer (finish_frame) across all locales and scales.
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let choice = BindingChoice::Auto;
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.0, 761.0));
        let frame_input = || RawInput { screen_rect: Some(viewport), ..Default::default() };

        for (lang, scale) in [
            (i18n::Lang::SimplifiedChinese, 1.0_f32),
            (i18n::Lang::French, 1.5_f32),
            (i18n::Lang::SimplifiedChinese, 1.42_f32),
        ] {
            i18n::set_language(lang);
            let (mut bp, origin) = roster_host(&ctx);
            let mut opened = ctx.run_ui(frame_input(), |ui| {
                assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
                let view = bp.settings.layout_view.active.as_mut().unwrap();
                view.devices = Some(only_a.clone());
                view.read = Some(ReadState::Ready);
                let scope = view.scope;
                assert!(select_view(
                    &mut bp,
                    ViewSelection { surface: ViewSurface::Desktop, group: 0 },
                    scope.surface_id(ViewSurface::Desktop),
                ));
                let scroll = bp.scroller("page");
                scroll.pos = 18.0;
                scroll.target = 18.0;
            });
            finish_frame(&ctx, &mut opened);

            let scope = bp.settings.layout_view.active.as_ref().unwrap().scope;
            let desktop_tab = scope.surface_id(ViewSurface::Desktop);
            let ready_key = ReadKey { origin: origin.clone(), choice: choice.clone(), generation: scope.generation };

            // Adding, re-generating, and removing bystander B preserves Desktop tab, focus, and scroll.
            for roster in [&only_a, &a_and_b1, &a_and_b2, &only_a, &a_and_b2] {
                let mut frame = ctx.run_ui(frame_input(), |ui| {
                    assert_eq!(
                        reconcile_device_witness(&mut bp, Some(&origin), roster, Some(("sdl-a", 7)), true, true),
                        Some(DeviceWitness::Current),
                    );
                    bp.focus.begin(ui, None, false);
                    assert!(draw_active_with(
                        &mut bp, ui, Some(&origin), &choice, 32.0, 48.0, 1289.0, scale,
                        |bp, _| fixture_current(bp, &ready_key, ReadState::Ready),
                    ).is_some());
                    assert!(is_open(&bp));
                    assert!(bp.focus.exists(desktop_tab));
                    assert_eq!(bp.focus.current, Some(desktop_tab));
                    assert_eq!(
                        bp.settings.layout_view.active.as_ref().unwrap().selection,
                        ViewSelection { surface: ViewSurface::Desktop, group: 0 },
                    );
                    let scroll = bp.scroller("page");
                    assert_eq!((scroll.pos, scroll.target), (18.0, 18.0));
                });
                finish_frame(&ctx, &mut frame);
            }

            // B/Back returns to the real View Layout opener once and restores parent scroll despite B churn.
            let mut back = ctx.run_ui(frame_input(), |ui| {
                let mut presses = vec![(Press::B, false), (Press::A, false)];
                assert!(capture(&mut bp, ui.ctx(), &mut presses, true) && presses.is_empty());
                assert!(handle_direct_back(&mut bp));
                assert!(!is_open(&bp));
                apply_return_with(&mut bp, Some(&origin), |_, ticket| {
                    ticket.devices.can_restore_for(&a_and_b2, Some(("sdl-a", 7)), true)
                });
                assert_eq!(bp.focus.current, Some(opener_id(42)));
                assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (28.0, 40.0));
                // Ticket is consumed; a second return pass cannot replay.
                apply_return_with(&mut bp, Some(&origin), |_, _| panic!("return ticket replayed"));
            });
            finish_frame(&ctx, &mut back);

            // Same game, choice, device and payload, but the previous visit's
            // authenticated read cannot keep a reopened view alive.
            let mut reopened = ctx.run_ui(frame_input(), |ui| {
                assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
                let view = bp.settings.layout_view.active.as_mut().unwrap();
                view.devices = Some(only_a.clone());
                view.read = Some(ReadState::Ready);
                assert_eq!(view.origin, ready_key.origin);
                assert_eq!(view.choice, ready_key.choice);
                assert_ne!(view.scope.generation, ready_key.generation);
            });
            finish_frame(&ctx, &mut reopened);
            let mut stale = ctx.run_ui(frame_input(), |ui| {
                bp.focus.begin(ui, None, false);
                let mut refreshed = false;
                let height = draw_active_with(
                    &mut bp, ui, Some(&origin), &choice, 32.0, 48.0, 1289.0, scale,
                    |bp, _| {
                        refreshed = true;
                        fixture_current(bp, &ready_key, ReadState::Ready)
                    },
                );
                assert!(refreshed);
                assert_eq!(height, Some(0.0));
                assert!(!is_open(&bp));
                assert!(transition_frame(&bp, ui.ctx()));
            });
            finish_frame(&ctx, &mut stale);

            // Empty-source (ReadState::Missing) with explicit A survives B churn, while A's own loss retires.
            let (mut bp_empty, origin_empty) = roster_host(&ctx);
            let mut open_empty = ctx.run_ui(frame_input(), |ui| {
                assert!(begin(&mut bp_empty, ui.ctx(), origin_empty.clone(), &choice, "Fixture", None));
                let view = bp_empty.settings.layout_view.active.as_mut().unwrap();
                view.devices = Some(only_a.clone());
                view.read = Some(ReadState::Missing);
            });
            finish_frame(&ctx, &mut open_empty);
            let empty_scope = bp_empty.settings.layout_view.active.as_ref().unwrap().scope;
            let gamepad_tab = empty_scope.surface_id(ViewSurface::Gamepad);
            let missing_key = ReadKey {
                origin: origin_empty.clone(), choice: choice.clone(), generation: empty_scope.generation,
            };
            assert!(!fixture_current(&bp_empty, &missing_key, ReadState::Ready));
            let mut empty_churn = ctx.run_ui(frame_input(), |ui| {
                assert_eq!(
                    reconcile_device_witness(&mut bp_empty, Some(&origin_empty), &a_and_b1, Some(("sdl-a", 7)), true, true),
                    Some(DeviceWitness::Current),
                );
                bp_empty.focus.begin(ui, None, false);
                assert!(draw_active_with(
                    &mut bp_empty, ui, Some(&origin_empty), &choice, 32.0, 48.0, 1289.0, scale,
                    |bp, _| fixture_current(bp, &missing_key, ReadState::Missing),
                ).is_some());
                assert!(is_open(&bp_empty));
                assert!(bp_empty.focus.exists(gamepad_tab));
                assert_eq!(bp_empty.focus.current, Some(gamepad_tab));
                assert_eq!(
                    reconcile_device_witness(&mut bp_empty, Some(&origin_empty), &a_unknown, Some(("sdl-a", 7)), true, false),
                    Some(DeviceWitness::EmptyOnly),
                );
                assert_eq!(
                    reconcile_device_witness(&mut bp_empty, Some(&origin_empty), &a_unknown_b1, Some(("sdl-a", 7)), true, false),
                    None,
                );
                assert!(!is_open(&bp_empty));
            });
            finish_frame(&ctx, &mut empty_churn);

            // Real A disconnect or generation replacement closes the view, clears pending Browse,
            // prevents input bleed, and resets parent scroll on return.
            for failing in [&only_b1, &a_replug_b1] {
                let (mut bp_fail, origin_fail) = roster_host(&ctx);
                let mut open_fail = ctx.run_ui(frame_input(), |ui| {
                    assert!(begin(&mut bp_fail, ui.ctx(), origin_fail.clone(), &choice, "Fixture", Some(&doc)));
                    let view = bp_fail.settings.layout_view.active.as_mut().unwrap();
                    view.devices = Some(a_and_b1.clone());
                    view.read = Some(ReadState::Ready);
                    let key = view.read_key();
                    bp_fail.settings.layout_view.browse_pending = Some((key, view.selection, ui.ctx().cumulative_frame_nr()));
                });
                finish_frame(&ctx, &mut open_fail);
                let mut retired = ctx.run_ui(frame_input(), |ui| {
                    assert_eq!(
                        reconcile_device_witness(&mut bp_fail, Some(&origin_fail), failing, Some(("sdl-a", 7)), true, false),
                        None,
                    );
                    assert!(!is_open(&bp_fail));
                    assert!(bp_fail.settings.layout_view.browse_pending.is_none());
                    // Retiring frame swallows stale A so it cannot cross-talk into the parent overview.
                    let mut presses = vec![(Press::A, false)];
                    assert!(capture(&mut bp_fail, ui.ctx(), &mut presses, true) && presses.is_empty());
                    apply_return_with(&mut bp_fail, Some(&origin_fail), |_, ticket| {
                        ticket.devices.can_restore_for(failing, Some(("sdl-a", 7)), false)
                    });
                    assert_eq!(bp_fail.focus.current, Some(opener_id(42)));
                    assert_eq!((bp_fail.scroller("page").pos, bp_fail.scroller("page").target), (0.0, 0.0));
                });
                finish_frame(&ctx, &mut retired);
                let mut settled = ctx.run_ui(frame_input(), |ui| {
                    let mut presses = vec![(Press::A, false)];
                    assert!(!capture(&mut bp_fail, ui.ctx(), &mut presses, true));
                    assert_eq!(presses, [(Press::A, false)]);
                });
                finish_frame(&ctx, &mut settled);
            }

            // Unselected view still retires on A+B roster churn.
            let (mut bp_auto, origin_auto) = roster_host(&ctx);
            let mut open_auto = ctx.run_ui(frame_input(), |ui| {
                assert!(begin(&mut bp_auto, ui.ctx(), origin_auto.clone(), &choice, "Fixture", Some(&doc)));
                let view = bp_auto.settings.layout_view.active.as_mut().unwrap();
                view.devices = Some(only_a.clone());
                view.read = Some(ReadState::Ready);
            });
            finish_frame(&ctx, &mut open_auto);
            let mut auto_retired = ctx.run_ui(frame_input(), |_| {
                assert_eq!(
                    reconcile_device_witness(&mut bp_auto, Some(&origin_auto), &a_and_b1, None, true, false),
                    None,
                );
                assert!(!is_open(&bp_auto));
            });
            finish_frame(&ctx, &mut auto_retired);
        }

        assert_eq!(doc.write(), original);
    }


    #[test]
    fn m54l_current_device_caption_survives_first_missing_read_paint() {
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
        let choice = BindingChoice::Auto;
        let mut textures = crate::test_textures::FrameTextures::default();
        let paint_input = || RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(372.0, 780.0))),
            ..RawInput::default()
        };
        let mut started = false;
        let mut opening = ctx.run_ui(paint_input(), |ui| {
            started = begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", None);
            if let Some(view) = bp.settings.layout_view.active.as_mut() {
                view.read = Some(ReadState::Checking);
            }
        });
        textures.finish(&mut opening);
        assert!(started);
        let key = bp.settings.layout_view.active.as_ref().unwrap().read_key();
        let back = bp.settings.layout_view.active.as_ref().unwrap().scope.back_id();
        let mut result = None;
        let mut out = ctx.run_ui(paint_input(), |ui| {
            bp.focus.begin(ui, None, false);
            let height = draw_active_with(
                &mut bp, ui, Some(&origin), &choice, 10.0, 12.0, 352.0, 1.5,
                |bp, ctx| refresh_then_project_device(
                    bp, ctx,
                    |bp, ctx| publish_read(&mut bp.settings.layout_view, &key, synthetic_payload(Ok(None)), ctx),
                    |bp| if let Some(view) = bp.settings.layout_view.active.as_mut() {
                        view.snapshot.set_observed_device(Some("Current test controller"));
                    },
                ),
            );
            result = Some((height, bp.focus.exists(back), bp.settings.layout_view.active.as_ref().and_then(|v| v.read)));
        });
        textures.finish(&mut out);
        let (height, registered, state) = result.expect("painted frame");
        assert!(height.unwrap_or(0.0) > 0.0 && registered);
        assert_eq!(state, Some(ReadState::Missing));
        assert!(out.shapes.iter().any(|shape| contains(&shape.shape, "Current test controller")));

        let mut back_visible = false;
        let mut out = ctx.run_ui(paint_input(), |ui| {
            bp.focus.begin(ui, None, false);
            draw_active_with(
                &mut bp, ui, Some(&origin), &choice, 10.0, 12.0, 352.0, 1.5,
                |bp, ctx| refresh_then_project_device(bp, ctx, |_, _| true, |bp| {
                    if let Some(view) = bp.settings.layout_view.active.as_mut() {
                        view.snapshot.set_observed_device(None);
                    }
                }),
            );
            back_visible = bp.focus.exists(back);
        });
        textures.finish(&mut out);
        assert!(back_visible);
        assert!(!out.shapes.iter().any(|shape| contains(&shape.shape, "Current test controller")));
    }


    #[test]
    fn m56t_view_layout_activators_follow_selected_set_before_and_after_switch() {
        // Same button and same visible set title are deliberate: neither can
        // identify the selected authored preset. All bindings are synthetic.
        let vdf = r#""controller_mappings" {
            "controller_type" "controller_xboxone"
            "actions" { "one" { "title" "Same title" } "two" { "title" "Same title" } }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" {
                    "Full_Press" { "bindings" {
                        "binding" "game_action one FIRST_CHORD"
                        "binding" "key_press VK_11"
                        "binding" "key_press VK_4B"
                    } }
                    "Long_Press" { "bindings" { "binding" "game_action one FIRST_HOLD" } }
                    "Double_Press" { "bindings" { "binding" "game_action one FIRST_DOUBLE" } }
                    "Release_Press" { "bindings" { "binding" "game_action one FIRST_RELEASE" } }
                } }
            } }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" {
                    "Full_Press" { "bindings" { "binding" "game_action two SECOND_ONLY" } }
                } }
            } }
            "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
            "preset" { "id" "2" "name" "empty" "group_source_bindings" {} }
        }"#;
        let doc = LayoutDocument::parse(vdf).unwrap();
        let original = doc.write();
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let ctx = Context::default();
                ui::install_fonts(&ctx);
                let (mut bp, origin) = virtual_host(&ctx, ActiveSkin::SteamGameMode);
                let choice = BindingChoice::Auto;
                let input = || RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 2400.0))),
                    ..RawInput::default()
                };
                run_fixture_frame(&ctx, input(), |ui| {
                    assert!(begin(&mut bp, ui.ctx(), origin.clone(), &choice, "Fixture", Some(&doc)));
                    bp.settings.layout_view.active.as_mut().unwrap().read = Some(ReadState::Ready);
                });
                let first = [
                    format!("{} · one · FIRST_CHORD + Key: Ctrl + Key: K", t!("Regular press")),
                    format!("{} · one · FIRST_HOLD", t!("Button Hold")),
                    format!("{} · one · FIRST_DOUBLE", t!("Double press")),
                    format!("{} · one · FIRST_RELEASE", t!("Release press")),
                ];
                // Use the real host's capture and draw, not just a list of captions.
                for (group, step) in [(0, None), (1, Some(Press::Rb)), (2, Some(Press::Rb)),
                    (1, Some(Press::Lb)), (0, Some(Press::Lb))] {
                    if let Some(press) = step {
                        run_fixture_frame(&ctx, input(), |ui| {
                            let mut batch = vec![(press, false)];
                            assert!(capture(&mut bp, ui.ctx(), &mut batch, true));
                            assert!(batch.is_empty());
                        });
                    }
                    let view = bp.settings.layout_view.active.as_ref().unwrap();
                    assert_eq!(view.selection, ViewSelection { surface: ViewSurface::Gamepad, group });
                    let mut output = ctx.run_ui(input(), |ui| {
                        bp.focus.begin(ui, None, false);
                        assert!(draw_active_with(&mut bp, ui, Some(&origin), &choice,
                            10.0, 12.0, 1130.0, 1.0, |_, _| true).unwrap_or(0.0) > 0.0);
                    });
                    finish_frame(&ctx, &mut output);
                    let painted = |label: &str| output.shapes.iter().any(|s| contains(&s.shape, label));
                    for label in &first {
                        assert_eq!(painted(label), group == 0, "{lang:?}, group {group}: {label}");
                    }
                    // Check raw markers as well, so a stale or folded row cannot
                    // evade the negative controls by losing its activator prefix.
                    for marker in ["FIRST_CHORD", "FIRST_HOLD", "FIRST_DOUBLE", "FIRST_RELEASE"] {
                        assert_eq!(painted(marker), group == 0, "{lang:?}, group {group}: {marker}");
                    }
                    assert_eq!(painted("SECOND_ONLY"), group == 1);
                    if group == 2 {
                        assert!(painted(t!("Unassigned")) || painted(t!("No binding")));
                    }
                }
                assert!(is_open(&bp));
            });
        }
        assert_eq!(doc.write(), original, "inspection must not mutate the authored layout");
    }
}
