//! Per-game layout chooser and controller overview. The optional handheld
//! motion preview consumes UI observations only and never drives game input.
mod gap10_press;
mod gyro_scope;
mod community_browse;
mod action_set_editor;
mod personal_save;
mod axis_controls;
use axis_controls::{DeadzoneReadback,StickField,TriggerField};
use client::pads::NativeStickSide;
#[path = "gap11_r5.rs"]
mod gap11;
use super::{BigPicture, Frame, Page, heading, paint, summary_caption, template_mode_label};
use crate::odin_resume::{Input, InputStamp};
use std::path::{Path, PathBuf};
use crate::bigpicture::{
    focus::{Hit, Place},
    handoff,
    settings::game_input::{self, InputModeState, Item, SavedStatus, Selection, Visit},
    steam_skin_controller::{
        self, BindingRowSpec, ControllerBindingSection, ControllerHeaderAction,
        ControllerLayoutSummarySpec,
    },
    steam_ui::{
        controller::{controller_calibration_paint as cal_paint, controller_scale_for_preference,
            ControllerAxisField as AxisField, ControllerQuickAxes},
        controller_overview_paint::configurator as cfg_paint,
        glyphs::SteamGlyph,
    },
};
use client::pads::action_layers::{
    ActionBinding, ActionLayer, ActionLayerEngine, ActionSet, ActivatorKind, R5BankOverride, R5Button, R5Press, R5Program, RearPrograms,
};
use client::pads::emulation::FaceButtonLayout;
use client::pads::{NativeBindingGroup,NativeMenuPage,NativeMenuBinding,NativeSource,NativeTarget,NativeEndpoint,NativeAxisGroup,ScopedAxisTuning,NativeDpadMode,ScopedGyroMode,NativeTouchMode};
use client::pads::{NativeCommandEdit, NativeCommandProgram};
mod command_editor;
use client::pads::templates::{self, ControllerTemplateId, GameControllerLayout, PersonalScope,
    PersonalDevice, PersonalOrigin, PersonalContent, PersonalTemplate};
use client::{BindingChoice, LayoutDocument};
use egui::{CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use super::controller_view::{EffectiveRearView,ResolvedGyroViewDocument,SavedGyroView};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Mutex, OnceLock};
use ui::{icons, widgets as w};

#[path = "controller_gap9.rs"]
mod gap9;

pub(super) fn locale_code() -> &'static str {
    i18n::language().code()
}

const CONTROLLER_CONFIG_FILENAME: &str = "game_controller_config.json";
const CONTROLLER_CONFIG_SCHEMA_VERSION: u32 = 1;
const MAX_CONTROLLER_CONFIG_BYTES: usize = 256 * 1024;
const STICK_DEADZONES: [u8; 5] = [5, 10, 15, 20, 25];
const PADDLE_ACTIONS: [&str; 9] = [
    "Unbound",
    "A",
    "B",
    "X",
    "Y",
    "L3",
    "R3",
    "Screenshot",
    "Quick Access",
];
const VIRTUAL_MENU_ACTIONS: [&str; 8] = [
    "Quick Save",
    "Quick Load",
    "Inventory",
    "Map",
    "Weapon 1",
    "Weapon 2",
    "Heal",
    "Interact",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum GyroBehaviorMode {
    #[default]
    Inherit,
    Off,
    AsRightStick,
    AsMouse,
}

impl GyroBehaviorMode {
    // Only modes that the per-game controller model really supports.
    const CHOICES: [Self; 4] = [Self::Inherit, Self::Off, Self::AsMouse, Self::AsRightStick];
    const fn next(self) -> Self {
        match self {
            Self::Inherit => Self::Off,
            Self::Off => Self::AsRightStick,
            Self::AsRightStick => Self::AsMouse,
            Self::AsMouse => Self::Inherit,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Inherit => t!("Inherit"),
            Self::Off => t!("Off"),
            Self::AsRightStick => t!("As Right Stick"),
            Self::AsMouse => t!("As Mouse"),
        }
    }
    fn scoped(self)->ScopedGyroMode {
        match self {Self::Inherit=>ScopedGyroMode::Inherit,Self::Off=>ScopedGyroMode::Off,
            Self::AsRightStick=>ScopedGyroMode::AsRightStick,Self::AsMouse=>ScopedGyroMode::AsMouse}
    }
    fn from_scoped(value:ScopedGyroMode)->Self {
        match value {ScopedGyroMode::Inherit=>Self::Inherit,ScopedGyroMode::Off=>Self::Off,
            ScopedGyroMode::AsRightStick=>Self::AsRightStick,ScopedGyroMode::AsMouse=>Self::AsMouse}
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum TriggerCurvePreset {
    Inherit,
    #[default]
    Linear,
    Relaxed,
    Aggressive,
    HairTrigger,
}

impl TriggerCurvePreset {
    const CHOICES:[Self;5]=[Self::Inherit,Self::Linear,Self::Relaxed,Self::Aggressive,Self::HairTrigger];
    const fn next(self) -> Self {
        match self {
            Self::Inherit => Self::Linear,
            Self::Linear => Self::Relaxed,
            Self::Relaxed => Self::Aggressive,
            Self::Aggressive => Self::HairTrigger,
            Self::HairTrigger => Self::Linear,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Inherit => t!("Inherit"),
            Self::Linear => t!("Linear"),
            Self::Relaxed => t!("Relaxed"),
            Self::Aggressive => t!("Aggressive"),
            Self::HairTrigger => t!("Hair Trigger"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct BackPaddleBindings {
    l4: String,
    r4: String,
    l5: String,
    r5: String,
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

impl BackPaddleBindings {
    fn cycle_action(current: &str) -> String {
        let idx = PADDLE_ACTIONS
            .iter()
            .position(|a| *a == current)
            .map(|i| (i + 1) % PADDLE_ACTIONS.len())
            .unwrap_or(0);
        PADDLE_ACTIONS[idx].to_owned()
    }

    fn cycle(&mut self, index: usize) {
        match index {
            0 => self.l4 = Self::cycle_action(&self.l4),
            1 => self.r4 = Self::cycle_action(&self.r4),
            2 => self.l5 = Self::cycle_action(&self.l5),
            _ => self.r5 = Self::cycle_action(&self.r5),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct VirtualMenuConfig {
    enabled: bool,
    slots: Vec<String>,
}

impl Default for VirtualMenuConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            slots: VIRTUAL_MENU_ACTIONS[..4]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

impl VirtualMenuConfig {
    const MIN_SLOTS: usize = 4;
    const MAX_SLOTS: usize = 8;

    fn normalized(&mut self) {
        if self.slots.len() < Self::MIN_SLOTS {
            while self.slots.len() < Self::MIN_SLOTS {
                let idx = self.slots.len() % VIRTUAL_MENU_ACTIONS.len();
                self.slots.push(VIRTUAL_MENU_ACTIONS[idx].to_owned());
            }
        } else if self.slots.len() > Self::MAX_SLOTS {
            self.slots.truncate(Self::MAX_SLOTS);
        }
    }

    fn cycle_slot_count(&mut self) {
        self.normalized();
        if !self.enabled {
            self.enabled = true;
            return;
        }
        if self.slots.len() < Self::MAX_SLOTS {
            let idx = self.slots.len() % VIRTUAL_MENU_ACTIONS.len();
            self.slots.push(VIRTUAL_MENU_ACTIONS[idx].to_owned());
        } else {
            self.enabled = false;
            self.slots.truncate(Self::MIN_SLOTS);
        }
    }

    fn cycle_slot_action(&mut self, slot_idx: usize) {
        self.normalized();
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            return;
        };
        let next = VIRTUAL_MENU_ACTIONS
            .iter()
            .position(|a| *a == slot.as_str())
            .map(|i| (i + 1) % VIRTUAL_MENU_ACTIONS.len())
            .unwrap_or(0);
        *slot = VIRTUAL_MENU_ACTIONS[next].to_owned();
    }

    fn summary(&self) -> String {
        if !self.enabled {
            t!("Off (4-8 slots)").to_owned()
        } else {
            t!("On · {count} slots", count = self.slots.len().clamp(Self::MIN_SLOTS, Self::MAX_SLOTS))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct GameControllerConfig {
    active_action_set: usize,
    action_set_scope: Option<serde_json::Value>,
    action_set_history: Vec<serde_json::Value>,
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    native_bindings:Vec<NativeBindingGroup>,
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    native_axes:Vec<NativeAxisGroup>,
    action_set_only: bool,
    extended_buttons_enabled: bool,
    gyro_behavior: GyroBehaviorMode,
    stick_deadzone_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stick_deadzone_override_pct: Option<u8>,
    trigger_curve: TriggerCurvePreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger_curve_override: Option<TriggerCurvePreset>,
    back_paddles: BackPaddleBindings,
    r5_program: Option<R5Program>,
    #[serde(default, skip_serializing_if="rear_programs_empty")]
    rear_programs: RearPrograms,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rear_program_groups: Vec<client::pads::RearProgramGroup>,
    radial_menu: VirtualMenuConfig,
    touch_menu: VirtualMenuConfig,
}

fn rear_programs_empty(p: &RearPrograms) -> bool { *p == RearPrograms::default() }

impl Default for GameControllerConfig {
    fn default() -> Self {
        Self {
            active_action_set: 0,
            action_set_scope: None,
            action_set_history: Vec::new(),
            native_bindings:Vec::new(),
            native_axes:Vec::new(),
            action_set_only: false,
            extended_buttons_enabled: true,
            gyro_behavior: GyroBehaviorMode::Inherit,
            stick_deadzone_pct: 10,
            stick_deadzone_override_pct: None,
            trigger_curve: TriggerCurvePreset::Linear,
            trigger_curve_override: None,
            back_paddles: BackPaddleBindings::default(),
            r5_program: None,
            rear_programs: RearPrograms::default(),
            rear_program_groups: Vec::new(),
            radial_menu: VirtualMenuConfig::default(),
            touch_menu: VirtualMenuConfig::default(),
        }
    }
}

impl GameControllerConfig {
    fn active_rear_programs(&self) -> RearPrograms {
        if self.extended_buttons_enabled {
            self.rear_programs.with_legacy_r5(self.r5_program)
        } else {
            RearPrograms::default()
        }
    }

    // A signed C27 bank is authoritative only for the independently observed
    // action set. Never promote the previous unscoped editor mirror.
    fn rear_display(&self, app: AppId, scope: Option<&serde_json::Value>) -> Self {
        let mut cfg = self.clone();
        cfg.rear_programs = scope
            .and_then(|scope| client::pads::RearProgramGroup::desired(app, &self.rear_program_groups, scope))
            .unwrap_or_default();
        // Match the signed foreground runtime projection without changing
        // the persisted legacy entry or the old bank data. Explicit Unbound
        // owns R5 (including its old fallback), rather than exposing legacy.
        match self.scoped_r5(app, scope) {
            Some(R5BankOverride::Program(program)) => {
                cfg.r5_program = None;
                cfg.rear_programs.r5 = Some(program);
            }
            Some(R5BankOverride::Unbound) => {
                cfg.r5_program = None;
                cfg.rear_programs.r5 = Some(R5Program {
                    main: R5Button::Unbound, sub: R5Button::Unbound, ..Default::default()
                });
            }
            _ => {}
        }
        cfg
    }

    fn scoped_r5(&self, app: AppId, scope: Option<&serde_json::Value>) -> Option<R5BankOverride> {
        client::pads::RearProgramGroup::desired_r5(app, &self.rear_program_groups, scope?)
    }

    fn cycle_deadzone(&mut self) {
        let idx = STICK_DEADZONES
            .iter()
            .position(|&v| v == self.stick_deadzone_pct)
            .map(|i| (i + 1) % STICK_DEADZONES.len())
            .unwrap_or(0);
        self.stick_deadzone_pct = STICK_DEADZONES[idx];
    }


}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct GameControllerConfigStore {
    schema_version: u32,
    games: BTreeMap<AppId, GameControllerConfig>,
    // A fallback after a failed strict read is not verified absence.
    #[serde(skip)]
    readback_failed: bool,
}

// Readback availability is transient and does not change the persisted
// document equality used by the existing unrelated CAS writers.
impl PartialEq for GameControllerConfigStore {
    fn eq(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version && self.games == other.games
    }
}
impl Eq for GameControllerConfigStore {}

impl Default for GameControllerConfigStore {
    fn default() -> Self {
        Self {
            schema_version: CONTROLLER_CONFIG_SCHEMA_VERSION,
            games: BTreeMap::new(),
            readback_failed: false,
        }
    }
}

impl GameControllerConfigStore {
    fn get(&self, app_id: AppId) -> GameControllerConfig {
        if app_id == 0 {
            return GameControllerConfig::default();
        }
        let mut cfg = self.games.get(&app_id).cloned().unwrap_or_default();
        cfg.radial_menu.normalized();
        cfg.touch_menu.normalized();
        cfg
    }

    fn set(&mut self, app_id: AppId, mut cfg: GameControllerConfig) -> bool {
        if app_id == 0 {
            return false;
        }
        cfg.radial_menu.normalized();
        cfg.touch_menu.normalized();
        self.games.insert(app_id, cfg);
        true
    }
}


/// A persisted choice is a projection of one exact real document and one
/// currently detected device, never a guessed "Default/Combat/Menu" index.
#[derive(Clone)]
struct ActionSetContext {
    document: LayoutDocument,
    digest: String,
    device: Option<CalDevice>,
    endpoint: Option<NativeEndpoint>,
    sets: Vec<client::ActionSetSummary>,
    choice: BindingChoice,
    revision: u64,
    scope: serde_json::Value,
    install: Option<super::controller_view::SelectedInstallation>,
    root: PathBuf,
    preferences: u64,
    actor_login: u64,
    ui_login: u64,
}
#[derive(Clone, PartialEq)]
struct PersonalProof {
    visit: Visit,
    scope: PersonalScope,
    choice: BindingChoice,
    revision: u64,
    document: LayoutDocument,
    endpoint: Option<NativeEndpoint>,
    live_scope: serde_json::Value,
    actor_login: u64,
    ui_login: u64,
    preferences: u64,
    root: PathBuf,
}
impl PersonalProof {
    fn read(bp: &BigPicture, f: &Frame, visit: Visit, saved: &BindingChoice,
        endpoint: Option<&NativeEndpoint>) -> Option<Self> {
        let source = ActionSetContext::read_for(bp, f, visit, saved, endpoint)?;
        Self::from_context(visit, saved, source)
    }
    // Same scope qualification as the strict action-side read. A projection
    // of the worker result is only a display witness, not write authority.
    fn from_context(visit: Visit, saved: &BindingChoice, source: ActionSetContext) -> Option<Self> {
        let device = source.device.as_ref()?;
        if source.scope.get("device").is_none() || (client::STANDALONE_ARM && source.endpoint.is_none())
            || !editable_key_source(saved) { return None; }
        let scope = PersonalScope { owner: visit.owner, app: visit.game, device: PersonalDevice {
            id: device.id.clone(), backend: device.backend.into(), vendor: device.vendor, product: device.product,
        }};
        Some(Self { visit, scope, choice: source.choice, revision: source.revision,
            document: source.document, endpoint: source.endpoint, live_scope: source.scope,
            actor_login: source.actor_login, ui_login: source.ui_login, preferences: source.preferences, root: source.root })
    }
    fn origin(&self) -> PersonalOrigin {
        PersonalOrigin { choice: self.choice.clone(), revision: self.revision, document: self.document.write() }
    }
    fn current(&self, bp: &BigPicture, f: &Frame, endpoint: Option<&NativeEndpoint>) -> bool {
        self.current_with(||Self::read(bp, f, self.visit, &self.choice, endpoint))
    }
    fn current_with(&self, reread:impl FnOnce()->Option<Self>)->bool {
        reread().as_ref()==Some(self)
    }
}
// A descriptor can be saved as a personal snapshot, never as proof of an
// installed mapping. The native-game default is a policy placeholder.
fn snapshot_template_supported(template: ControllerTemplateId) -> bool {
    template != ControllerTemplateId::OfficialGameDefault
}

fn scoped_template_badges(scope: &PersonalScope, origin: &PersonalOrigin,
    records: &[PersonalTemplate]) -> BTreeSet<ControllerTemplateId>
{
    records.iter().filter_map(|record| {
        if record.scope != *scope || record.origin != *origin || record.id == 0 || record.revision == 0 {
            return None;
        }
        let PersonalContent::Preview(layout) = &record.content else { return None; };
        // A modified snapshot or a different document/selection generation
        // does not certify this exact unmodified catalog descriptor.
        let mut expected = GameControllerLayout::for_personal_template(scope, layout.template_id);
        // Pre-grip snapshots remain valid unmodified descriptors; do not rewrite
        // them or treat a changed explicit mapping as the catalog preset.
        if layout.back_paddles.is_none() {
            expected.back_paddles = None;
        }
        (snapshot_template_supported(layout.template_id) && *layout == expected)
            .then_some(layout.template_id)
    }).collect()
}

#[derive(Clone, Default)]
struct ChooserEvidence {
    snapshots: BTreeSet<ControllerTemplateId>,
    selected: Option<BindingChoice>,
    title: Option<String>,
    kind: Option<String>,
}
impl ChooserEvidence {
    fn selected_item(&self, item: &Item) -> bool {
        self.selected.as_ref() == Some(&item.choice)
            && (!is_file_layout(&item.choice)
                || item.matches_header(self.title.as_deref(), self.kind.as_deref()))
    }
}
struct TemplateReadback {
    key: DisplayKey,
    epoch: u64,
    at: std::time::Instant,
    evidence: ChooserEvidence,
}
struct TemplateReadbackJob {
    key: DisplayKey,
    epoch: u64,
    proof: PersonalProof,
    retired: bool,
    output: std::sync::Arc<Mutex<Option<BTreeSet<ControllerTemplateId>>>>,
}
const TEMPLATE_READBACK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

fn personal_template_surface(bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit) -> bool {
    use super::super::system::family_pin::RestrictedSurface;
    overview_interactive(bp, ui, f, scope.game)
        && visit(bp, f, scope.game) == Some(scope)
        && !bp.is_surface_pin_restricted(RestrictedSurface::Settings)
        && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
}

fn same_template_turn(key: &DisplayKey, epoch: u64, observed: &DisplayKey, observed_epoch: u64) -> bool {
    key == observed && epoch == observed_epoch
}

// Only the actual save-capable chooser requests a scoped local readback.
// The C49 read-only template preview route never calls this. One bounded
// pending read contains no writer, and revalidates the full device/document
// proof before publishing in the same picker generation.
fn chooser_evidence(bp: &BigPicture, ui: &Ui, f: &Frame, picker: &mut Picker,
    scope: Visit, saved: &BindingChoice) -> ChooserEvidence
{
    let key = (picker.view == View::Templates && !picker.catalog_search.editing()
        && personal_template_surface(bp, ui, f, scope))
        .then(|| display_key(bp, f, scope, saved, picker.native_endpoint.as_ref())).flatten();
    if let Some(job) = picker.template_readback_job.as_mut() {
        if !key.as_ref().is_some_and(|key| same_template_turn(key, picker.epoch, &job.key, job.epoch)) {
            job.retired = true;
        }
    }
    let completed = picker.template_readback_job.as_ref()
        .and_then(|job| job.output.lock().unwrap_or_else(|e| e.into_inner()).take());
    if let Some(snapshots) = completed {
        let job = picker.template_readback_job.take().expect("observed readback job");
        if !job.retired && key.as_ref().is_some_and(|key| same_template_turn(key, picker.epoch, &job.key, job.epoch))
            && job.proof.current(bp, f, picker.native_endpoint.as_ref())
            && display_key(bp, f, scope, saved, picker.native_endpoint.as_ref()).as_ref() == Some(&job.key)
        {
            let evidence = ChooserEvidence { snapshots, selected: Some(job.proof.choice.clone()),
                title: job.proof.document.title().map(str::to_owned),
                kind: job.proof.document.mappings().str("controller_type").map(str::to_owned) };
            picker.template_readback = Some(TemplateReadback { key: job.key, epoch: job.epoch,
                at: std::time::Instant::now(), evidence });
        }
    }
    let Some(key) = key else {
        picker.template_readback = None;
        return ChooserEvidence::default();
    };
    if let Some(cached) = picker.template_readback.as_ref()
        && same_template_turn(&key, picker.epoch, &cached.key, cached.epoch)
        && cached.at.elapsed() < TEMPLATE_READBACK_INTERVAL
    {
        ui.ctx().request_repaint_after(TEMPLATE_READBACK_INTERVAL.saturating_sub(cached.at.elapsed()));
        return cached.evidence.clone();
    }
    picker.template_readback = None;
    if picker.template_readback_job.is_none() {
        let proof = PersonalProof::read(bp, f, scope, saved, picker.native_endpoint.as_ref())
            .filter(|_| display_key(bp, f, scope, saved, picker.native_endpoint.as_ref()).as_ref() == Some(&key));
        if let Some(proof) = proof {
            let owner_scope = proof.scope.clone();
            let origin = proof.origin();
            let output = std::sync::Arc::new(Mutex::new(None));
            let dst = output.clone();
            let wake = ui.ctx().clone();
            if std::thread::Builder::new().name("controller-template-readback".into()).spawn(move || {
                let snapshots = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    templates::personal_templates(&owner_scope).ok()
                        .map(|records| scoped_template_badges(&owner_scope, &origin, &records))
                        .unwrap_or_default()
                })).unwrap_or_default();
                *dst.lock().unwrap_or_else(|e| e.into_inner()) = Some(snapshots);
                wake.request_repaint();
            }).is_ok() {
                picker.template_readback_job = Some(TemplateReadbackJob { key, epoch: picker.epoch, proof, retired: false, output });
                return ChooserEvidence::default();
            }
        }
        // Failed/missing authority must not repeatedly read the same layout
        // on each paint. A new generation bypasses this negative cache.
        picker.template_readback = Some(TemplateReadback { key, epoch: picker.epoch,
            at: std::time::Instant::now(), evidence: ChooserEvidence::default() });
        ui.ctx().request_repaint_after(TEMPLATE_READBACK_INTERVAL);
    }
    ChooserEvidence::default()
}

struct PersonalEdit {
    proof: PersonalProof,
    record: PersonalTemplate,
    retry: bool,
}
fn personal_title(record: &PersonalTemplate) -> String {
    match &record.content {
        PersonalContent::Preview(layout) => i18n::tr(layout.template_id.name_en()).into(),
        PersonalContent::Document(_) => record.document().and_then(|doc| doc.title().map(summary_caption))
            .filter(|name| !name.is_empty()).unwrap_or_else(|| t!("Local Layouts").to_owned()),
    }
}
/// Exact stored identity, not a title, row index or merely the same active
/// controller document. Only explicit selection/review actions reread the
/// bounded scoped personal catalog; no passive repaint performs this read.
fn personal_record_current_with(scope: &PersonalScope, record: &PersonalTemplate,
    read: impl FnOnce() -> Result<Vec<PersonalTemplate>, templates::PersonalFailure>) -> bool
{
    if &record.scope != scope { return false; }
    let Ok(rows) = read() else { return false; };
    let mut matches = rows.iter().filter(|row| row.scope == *scope && row.id == record.id);
    matches.next() == Some(record) && matches.next().is_none()
}

fn personal_action_ready(ui: &Ui, f: &Frame, ready: bool, hit: &Hit, rect: Rect) -> bool {
    ready && hit.activated && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard() && ui.clip_rect().contains_rect(rect) && f.view.contains_rect(rect)
        && hit.response.as_ref().is_some_and(|response| response.enabled()
            && ui.clip_rect().contains_rect(response.rect) && f.view.contains_rect(response.rect))
}
fn personal_guard<T>(input: Option<&Input>, wake: Option<InputStamp>, op: impl FnOnce() -> Option<T>) -> Option<T> {
    match (input, wake) {
        (Some(source), Some(stamp)) => source.if_current(stamp, op).flatten(),
        (None, None) => op(), _ => None,
    }
}

fn selected_action_document(bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice) -> Option<LayoutDocument> {
    let selected = super::controller_view::selected_installation(bp, f, scope.game);
    if selected.is_none() && *saved == BindingChoice::Auto
        && f.app.local.games.iter().filter(|g|g.app_id==scope.game).take(2).count() > 1 { return None; }
    let install = selected.as_ref().map(|game|game.path.as_path()).unwrap_or(Path::new(""));
    if f.app.state.steam_id != scope.owner || f.app.state.phase != client::state::Phase::LoggedIn { return None; }
    let actor_login = if f.app.state.online() { f.app.state.launch_epoch } else { 0 };
    client::ActionSetSummary::selected_document_scoped(saved, &f.app.local.steam_root,
        scope.owner, actor_login, scope.game, install)
}

impl ActionSetContext {
    fn read(bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice) -> Option<Self> {
        Self::read_for(bp,f,scope,saved,bp.settings.layout.native_endpoint.as_ref())
    }
    fn read_for(bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>)->Option<Self>{
        let prior=(client::ActionSetSummary::selection_revision(scope.game),client::preferences_revision(),
            if f.app.state.online(){f.app.state.launch_epoch}else{0},f.app.qam_identity_epochs().0,super::controller_view::selected_installation(bp,f,scope.game),f.app.local.steam_root.clone());
        let document = selected_action_document(bp, f, scope, saved)?;
        let encoded=document.write();
        let (_,sets)=client::parse_vdf_summary(&encoded);
        use sha2::{Digest,Sha256};
        let digest=format!("{:x}",Sha256::digest(encoded.as_bytes()));
        let out=Self::from_display(bp,f,scope,saved,selected,document,sets,digest,false)?;
        (prior==(out.revision,out.preferences,out.actor_login,out.ui_login,out.install.clone(),out.root.clone())).then_some(out)
    }
    fn from_display(bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>,
        document:LayoutDocument,sets:Vec<client::ActionSetSummary>,digest:String,browse_default:bool)->Option<Self>{
        let account=model::account_id(scope.owner);
        if account==0 || scope.game==0 || client::app_binding(scope.game)!=*saved{return None;}
        let revision=client::ActionSetSummary::selection_revision(scope.game);
        let install=super::controller_view::selected_installation(bp,f,scope.game);
        let root=f.app.local.steam_root.clone();
        let preferences=client::preferences_revision();
        let actor_login=if f.app.state.online(){f.app.state.launch_epoch}else{0};
        let ui_login=f.app.qam_identity_epochs().0;
        let snapshot=client::poll_controllers();
        // A generic official default is a real document for passive browsing
        // only. It never borrows the current controller's identity.
        let endpoint=if browse_default {None} else {selected_endpoint(&snapshot,selected)};
        let device=if browse_default {None} else {cal_device_for_endpoint(&snapshot,endpoint.as_ref(),selected.is_none())};
        let mut binding_scope = serde_json::json!({
            "account": account, "game": scope.game, "choice": saved, "layout_sha256": &digest,
        });
        if let Some(endpoint)=endpoint.as_ref(){
            if let Some(install)=install.as_ref()
                && let Some(exact)=client::pads::scoped_native_editor_scope(scope.owner,actor_login,scope.game,saved,&digest,&install.path,endpoint){
                binding_scope=exact;
            }
        }else if let Some(d)=&device {
            binding_scope["device"]=serde_json::json!({"id":d.id,"backend":d.backend,"vendor":d.vendor,
                 "product":d.product,"slot":d.slot,"transport":format!("{:?}", d.transport)});
        }
        if client::app_binding(scope.game) != *saved
            || client::ActionSetSummary::selection_revision(scope.game) != revision
            || client::preferences_revision() != preferences
            || (if f.app.state.online() { f.app.state.launch_epoch } else { 0 }) != actor_login
            || f.app.qam_identity_epochs().0 != ui_login || f.app.state.steam_id != scope.owner
            || super::controller_view::selected_installation(bp, f, scope.game) != install { return None; }
        Some(Self { document, digest, device, endpoint, sets, choice: saved.clone(), revision, scope: binding_scope, install, root,
             preferences, actor_login, ui_login })
    }
    // A verified document can describe a base set even if no current native
    // editing endpoint can be qualified. Presentation never confers selection.
    fn presentable(&self, index: usize) -> bool {
        self.sets.get(index).is_some_and(|set| !set.is_layer && !set.name.is_empty()
            && self.sets.iter().filter(|s| s.name == set.name).count() == 1)
    }
    fn selectable(&self, index: usize) -> bool {
        self.scope.get("device").is_some() && self.presentable(index)
    }
    fn has_selectable(&self) -> bool {
        (0..self.sets.len()).any(|i| self.selectable(i))
    }
    fn unavailable_reason(&self, cfg: &GameControllerConfig) -> &'static str {
        if self.scope.get("device").is_none() { t!("Controller unavailable") }
        else if cfg.action_set_scope.is_some() { t!("Saved selection unavailable") }
        else { t!("No action sets") }
    }
    fn identity(&self, index: usize) -> Option<serde_json::Value> {
        if !self.selectable(index) { return None; }
        let mut id = self.scope.clone();
        id["set"] = serde_json::Value::String(self.sets[index].name.clone());
        id["index"] = serde_json::json!(index);
        Some(id)
    }
    fn overview_set_proof(&self, visit: Visit, index: usize) -> Option<Id> {
        let mut identity = self.identity(index)?;
        // Reordering indexes never retargets a pill; the real name, source
        // document, scope and generation, not an ordinal or title, identify it.
        identity.as_object_mut()?.remove("index");
        Some(Id::unique((
            "bp-overview-action-set",
            (visit.owner, visit.game, visit.opened),
            (self.actor_login, self.ui_login, self.revision, self.preferences),
            &self.root,
            self.install.as_ref().map(|entry| &entry.path),
            identity.to_string(),
        )))
    }

    // Focus-only return key: preserve exact source/copy/device/login and
    // unique set identity, but not the write proof's mutable preference and
    // selection revisions. It is never accepted by apply/review admission.
    fn action_set_focus_key(&self, visit: Visit, index: usize) -> Option<Id> {
        let identity = self.identity(index)?;
        let install = self.install.as_ref()?;
        let endpoint = self.endpoint.as_ref()?;
        action_set_return_key(visit, self.actor_login, self.ui_login, &self.root,
            &format!("{install:?}"), &format!("{endpoint:?}"), identity)
    }

    fn action_set_focus_proof(&self, visit: Visit, anchor: Id) -> Option<Id> {
        let mut matches = (0..self.sets.len()).filter(|&i| self.action_set_focus_key(visit, i) == Some(anchor));
        let index = matches.next()?;
        if matches.next().is_some() { return None; }
        self.overview_set_proof(visit, index)
    }

    fn overview_set_label(&self, index: usize) -> Option<String> {
        let set = self.sets.get(index)?;
        let name = summary_caption(&set.name);
        let title = summary_caption(&set.title);
        let label = if title.is_empty() {
            name
        } else if title != name && !name.is_empty() &&
            self.sets.iter().enumerate().any(|(i, other)|
                i != index && self.presentable(i) && summary_caption(&other.title) == title) {
            format!("{title} · {name}")
        } else {
            title
        };
        (!label.is_empty()).then_some(label)
    }

    fn editor_set_label(&self, cfg: &GameControllerConfig, index: usize) -> String {
        // Keep the same source-backed disambiguation as the overview pills.
        let label = self.overview_set_label(index).unwrap_or_else(|| t!("Unknown").into());
        if self.selected(cfg) == Some(index) {
            let active = self.endpoint.is_some() && self.actor_login != 0
                && self.scope.get("game").and_then(|v| v.as_u64()).and_then(|app| AppId::try_from(app).ok())
                    .zip(self.identity(index)).is_some_and(|(app, identity)|
                        client::ActionSetSummary::cached_action_status(app, &identity, index, self.revision)
                            .native_action_set_applied());
            let status = if active { t!("Active") } else { t!("Saved") };
            format!("{status}: {label}")
        } else {
            label
        }
    }

    fn selected(&self, cfg: &GameControllerConfig) -> Option<usize> {
        cfg.action_set_history.iter().rev().chain(cfg.action_set_scope.iter()).find_map(|saved| {
            let index = usize::try_from(saved.get("index")?.as_u64()?).ok()?;
            (self.identity(index).as_ref() == Some(saved)).then_some(index)
        })
    }
    fn rear_identity(&self, app: AppId, cfg: &GameControllerConfig) -> Option<serde_json::Value> {
        let identity = self.identity(self.selected(cfg)?)?;
        client::pads::RearProgramGroup::desired(app, &cfg.rear_program_groups, &identity)?;
        Some(identity)
    }
    fn label(&self, cfg: &GameControllerConfig) -> String {
        self.selected(cfg).and_then(|i| self.sets.get(i)).map(|s| summary_caption(&s.title))
            .unwrap_or_else(|| t!("Unknown").into())
    }
    fn cycle(&self, cfg: &GameControllerConfig, delta: isize) -> Option<usize> {
        let eligible: Vec<_> = (0..self.sets.len()).filter(|&i| self.selectable(i)).collect();
        if eligible.is_empty() { return None; }
        let Some(current) = self.selected(cfg).and_then(|i| eligible.iter().position(|&x| x == i)) else {
            return if delta < 0 { eligible.last().copied() } else { eligible.first().copied() };
        };
        Some(eligible[(current as isize + delta).rem_euclid(eligible.len() as isize) as usize])
    }
}

// An action-set edit is tied to one exact private document, not an index,
// R5 command, imported layout or merely displayed action-set name.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PrivateSetOperation { Add, Rename(String), LegacyStartup, Author(action_set_editor::Operation) }

fn private_set_rows(ctx: &ActionSetContext) -> Option<Vec<(String, String)>> {
    matches!(ctx.choice, BindingChoice::Custom(_))
        .then(|| ctx.document.editable_action_sets().ok()).flatten()
}

fn private_set_title_ok(rows: &[(String, String)], op: &PrivateSetOperation, title: &str) -> bool {
    !title.is_empty() && title.trim() == title && !title.starts_with('#')
        && !title.chars().any(char::is_control) && title.chars().count() <= 128
        && match op {
            PrivateSetOperation::Add => true,
            PrivateSetOperation::Rename(key) => rows.iter().filter(|(id, _)| id == key).count() == 1,
            PrivateSetOperation::LegacyStartup | PrivateSetOperation::Author(_) => false,
        }
        && !rows.iter().any(|(key, existing)| {
            !matches!(op, PrivateSetOperation::Rename(target) if target == key)
                && existing.eq_ignore_ascii_case(title)
        })
}

fn private_set_draft_valid(ctx:&ActionSetContext,op:&PrivateSetOperation,draft:&str)->bool{
    if let PrivateSetOperation::Author(author)=op{
        matches!(ctx.choice,BindingChoice::Custom(_)) && author.edit(&mut ctx.document.clone(),draft).is_ok()
    }else{private_set_rows(ctx).is_some_and(|rows|private_set_title_ok(&rows,op,draft))}
}

fn private_set_surface(bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit) -> bool {
    interactive(bp, ui) && visit(bp, f, scope.game) == Some(scope)
        && !bp.in_game() && bp.playback == crate::bigpicture::Playback::Idle
        && f.app.state.online() && f.app.state.launch_epoch != 0
        && f.app.qam_identity_epochs().0 != 0 && !overview_busy(f, scope.game)
        && !bp.is_surface_pin_restricted(super::super::system::family_pin::RestrictedSurface::Settings)
        && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
}

fn private_set_same_source(a: &ActionSetContext, b: &ActionSetContext) -> bool {
    a.choice == b.choice && a.document == b.document && a.digest == b.digest
        && a.revision == b.revision && a.scope == b.scope && a.install == b.install
        && a.root == b.root && a.preferences == b.preferences
        && a.actor_login == b.actor_login && a.ui_login == b.ui_login
        && a.endpoint == b.endpoint
}

fn private_set_same_domain(a: &DisplayKey, b: &DisplayKey) -> bool {
    a.visit == b.visit && a.actor_login == b.actor_login && a.ui_login == b.ui_login
        && a.root == b.root && a.copy == b.copy && a.choice == b.choice
        && a.selected == b.selected && a.endpoint == b.endpoint && a.roster == b.roster
}

fn private_set_receipt_index(ctx: &ActionSetContext, revision: u64, digest: &str,
    key: &str, title: &str) -> Option<usize> {
    if ctx.revision != revision || ctx.digest != digest { return None; }
    let rows = private_set_rows(ctx)?;
    if rows.iter().filter(|(id, value)| id == key && value == title).count() != 1 { return None; }
    let mut sets = ctx.sets.iter().enumerate().filter(|(_, set)| !set.is_layer && set.name == key);
    let (index, _) = sets.next()?;
    sets.next().is_none().then_some(index)
}

struct PrivateSetEdit {
    save_owner: std::sync::Arc<()>,
    op: PrivateSetOperation,
    source: ActionSetContext,
    proof: DisplayKey,
    draft: String,
    startup_choice: Option<String>,
    field: Id,
    keyboard: Option<crate::bigpicture::osk::OskState>,
    confirm_after: u64,
    failure: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
enum PrivateSetResult {
    Rejected,
    Unconfirmed,
    Saved { key: String, selected: bool },
    AuthorSaved,
    StartupSaved,
}

// A per-document legacy startup mapping is not the selected runtime action set,
// and is not Steam's global cursor-visible/hidden action-set policy.
fn private_startup_options(ctx: &ActionSetContext) -> Option<Vec<(Option<String>, String)>> {
    let rows = private_set_rows(ctx)?;
    let mut options = vec![(None, t!("Automatic (default)").to_owned())];
    for (key, title) in &rows {
        let caption = summary_caption(title);
        let label = if caption.is_empty() { key.clone() }
            else if rows.iter().filter(|(_, value)| summary_caption(value) == caption).count() > 1
                || caption == t!("Automatic (default)") {
                format!("{caption} ({key})")
            } else { caption };
        options.push((Some(key.clone()), label));
    }
    Some(options)
}

fn private_startup_valid(ctx: &ActionSetContext, desired: Option<&str>) -> bool {
    private_set_rows(ctx).is_some_and(|rows| desired.is_none_or(|key|
        rows.iter().filter(|(id, _)| id == key).count() == 1))
}

fn private_startup_label(ctx: &ActionSetContext, key: Option<&str>) -> String {
    private_startup_options(ctx).and_then(|options| options.into_iter()
        .find(|(id, _)| id.as_deref() == key).map(|(_, label)| label))
        .unwrap_or_else(|| t!("Unavailable").to_owned())
}

fn private_startup_commit(current: &ActionSetContext, desired: Option<&str>,
    write: impl FnOnce(u64, &str, Option<&str>) -> Result<(u64, String), String>)
    -> Result<(u64, String), String>
{
    if !private_startup_valid(current, desired) { return Err("unknown base action set".into()); }
    if current.document.custom_legacy_startup_set() == desired {
        return Ok((current.revision, current.digest.clone()));
    }
    write(current.revision, &current.digest, desired)
}

fn private_startup_receipt(ctx: &ActionSetContext, revision: u64, digest: &str,
    desired: Option<&str>) -> bool {
    ctx.revision == revision && ctx.digest == digest
        && private_startup_valid(ctx, desired)
        && ctx.document.custom_legacy_startup_set() == desired
}

// One context-owned single flight. The key is built from observed identities, not the
// completed job's inputs. An old worker never overwrites a new owner's display.
#[derive(Clone, PartialEq)]
struct DisplayKey {
    visit:Visit, actor_login:u64, ui_login:u64, preferences:u64, revision:u64,
    root:PathBuf, copy:Option<super::controller_view::SelectedInstallation>,
    choice:BindingChoice, selected:Option<NativeEndpoint>, endpoint:Option<NativeEndpoint>,
    roster:Vec<CalDevice>,
    auto_source:Option<(u8,u64,u64,String)>,
    // None is the ordinary display/Inspect domain. A personal turn is never
    // allowed to consume its fallback or a publication from an earlier visit.
    personal_turn:Option<u64>,
}
impl DisplayKey {
    // A same-page record/review transition gets a new worker turn, but it
    // must not silently accept a different source/domain across that turn.
    fn same_personal_domain(&self,next:&Self)->bool{
        if self.personal_turn==next.personal_turn{return self==next;}
        if self.personal_turn.is_none()||next.personal_turn.is_none(){return false;}
        let mut next=next.clone();
        next.personal_turn=self.personal_turn;
        self==&next
    }
}
fn display_key(bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>)->Option<DisplayKey>{
    display_key_for(bp,f,scope,saved,selected,None)
}
fn display_key_for(bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>,
    personal_turn:Option<u64>)->Option<DisplayKey>{
    let online=f.app.state.online();
    if visit(bp,f,scope.game)!=Some(scope) || (!online && personal_turn.is_none())
        || client::app_binding(scope.game)!=*saved {return None;}
    let actor_login=if online{f.app.state.launch_epoch}else{0}; let ui_login=f.app.qam_identity_epochs().0;
    let revision=client::ActionSetSummary::selection_revision(scope.game);
    if (online && actor_login==0) || ui_login==0{return None;}
    // Old personal local reads also worked in a verified LoggedIn offline
    // visit. Login zero never admits an authenticated actor publication.
    if personal_turn.is_some() && !editable_key_source(saved){return None;}
    let copy=super::controller_view::selected_installation(bp,f,scope.game);
    if copy.is_none() && *saved==BindingChoice::Auto
        && f.app.local.games.iter().filter(|g|g.app_id==scope.game).take(2).count()>1{return None;}
    let snap=client::poll_controllers();
    let roster=snap.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>()?;
    let auto_source = (*saved == BindingChoice::Auto).then(|| {
        let install = copy.as_ref().map(|entry| entry.path.as_path()).unwrap_or(Path::new(""));
        client::ActionSetSummary::auto_display_stamp(&f.app.local.steam_root,scope.owner,actor_login,scope.game,install)
    }).flatten();
    Some(DisplayKey{visit:scope,actor_login,ui_login,preferences:client::preferences_revision(),revision,
        root:f.app.local.steam_root.clone(),copy,choice:saved.clone(),selected:selected.cloned(),
        endpoint:selected_endpoint(&snap,selected),roster,auto_source,personal_turn})
}
struct DisplaySnapshot {
    context:ActionSetContext, shared_document:std::sync::Arc<LayoutDocument>, browse_default:bool,
    personal:Option<std::sync::Arc<PersonalProof>>,
}
impl std::ops::Deref for DisplaySnapshot {
    type Target=ActionSetContext;
    fn deref(&self)->&Self::Target{&self.context}
}
type DisplayRead=Result<Option<(LayoutDocument,Vec<client::ActionSetSummary>,String,bool)>,String>;
type DisplayResult=std::sync::Arc<Mutex<Option<(DisplayRead,std::time::Instant)>>>;
#[derive(Clone)]
enum DisplayState { Checking, Missing, Failed, Ready(std::sync::Arc<DisplaySnapshot>) }
impl DisplayState {
    // Only an unqualified Auto read can truthfully mean no source. A saved
    // explicit choice (or a current Auto publication) without readable bytes
    // remains unavailable, not proof that no layout exists.
    fn absent(choice: &BindingChoice, published_auto: bool) -> Self {
        if *choice == BindingChoice::Auto && !published_auto { Self::Missing } else { Self::Failed }
    }
    fn ready(&self)->Option<&DisplaySnapshot>{match self{Self::Ready(v)=>Some(v),_=>None}}
    fn caption(&self)->&'static str{match self{Self::Checking=>t!("Checking layout"),Self::Missing=>t!("No source layout"),Self::Failed=>t!("Source layout unavailable"),Self::Ready(ctx) if ctx.browse_default=>t!("Read only"),Self::Ready(_)=>t!("Saved")}}
    // Auto's real source can arrive later (e.g. installed mapping or actor
    // publication), even with an unchanged selection/visit. Recheck negative
    // observations at the existing bounded cadence, never hammer each paint.
    fn retry_after(&self)->Option<std::time::Duration>{
        (matches!(self,Self::Missing|Self::Failed) || matches!(self,Self::Ready(ctx) if ctx.browse_default)).then(||std::time::Duration::from_secs(10))
    }
    fn action_set_reason(&self, cfg:&GameControllerConfig)->Option<&'static str>{
        match self.ready() {
            Some(ctx) if ctx.browse_default => Some(t!("Read only")),
            Some(ctx) if ctx.has_selectable() => None,
            Some(ctx) => Some(ctx.unavailable_reason(cfg)),
            None => Some(self.caption()),
        }
    }
}
#[derive(Clone)]
struct DisplayEntry{key:DisplayKey,state:DisplayState,at:std::time::Instant}
impl DisplayEntry {
    fn retry_after(&self)->Option<std::time::Duration>{
        if self.key.personal_turn.is_some(){Some(TEMPLATE_READBACK_INTERVAL)}
        else{self.state.retry_after()}
    }
    // A same-key positive may remain visible during its early refresh, but
    // never past this hard deadline or after a failed completion. This keeps
    // the real rows/scroll steady during normal worker latency.
    fn personal_fresh_for(&self,now:std::time::Instant)->Option<std::time::Duration>{
        (self.key.personal_turn.is_some() && matches!(&self.state,DisplayState::Ready(_)))
            .then(||TEMPLATE_READBACK_INTERVAL.saturating_mul(2).saturating_sub(now.saturating_duration_since(self.at)))
    }
}
#[derive(Clone,Default)]
struct DisplayLane { running:Option<(DisplayKey,DisplayResult)>, cached:Option<DisplayEntry> }
impl DisplayLane {
    fn needs_read(&self,key:&DisplayKey,now:std::time::Instant)->bool{
        self.running.is_none() && self.cached.as_ref().is_none_or(|entry|
            &entry.key!=key || entry.retry_after().is_some_and(|age|now.saturating_duration_since(entry.at)>=age))
    }
    fn accepts(&self,key:&DisplayKey,job:&DisplayKey)->bool{
        key==job && self.running.as_ref().is_some_and(|(running,_)|running==job)
    }
    fn observation_current(job:&DisplayKey,observed:std::time::Instant,now:std::time::Instant)->bool{
        job.personal_turn.is_none() || now.saturating_duration_since(observed)<TEMPLATE_READBACK_INTERVAL.saturating_mul(2)
    }
}
fn next_personal_display_turn(ctx:&egui::Context)->u64 {
    ctx.data_mut(|data|{
        let serial=data.get_temp_mut_or_default::<u64>(Id::unique("controller-personal-display-turn"));
        *serial=serial.wrapping_add(1).max(1);
        *serial
    })
}

// Rechecking an empty disk result, repainting, editing a preference, or
// returning to the first pad after a device change must not poll the actor.
#[derive(Clone, Default)]
struct AutoInspections(Vec<DisplayKey>);
impl AutoInspections {
    fn claim(&mut self, key: &DisplayKey) -> bool {
        if key.choice != BindingChoice::Auto || key.auto_source.is_some()
            || key.actor_login == 0 || key.ui_login == 0 { return false; }
        self.0.retain(|old| old.visit == key.visit && old.actor_login == key.actor_login
            && old.ui_login == key.ui_login);
        if self.0.len() >= 16 || self.0.iter().any(|old| old.root == key.root && old.copy == key.copy
            && old.selected == key.selected && old.endpoint == key.endpoint && old.roster == key.roster)
        { return false; }
        self.0.push(key.clone());
        true
    }
}

fn inspect_missing_auto(bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit,
    saved: &BindingChoice, snapshot: &client::DetectionSnapshot) {
    if *saved != BindingChoice::Auto || snapshot.controllers.is_empty()
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
        || !overview_interactive(bp, ui, f, scope.game) || overview_busy(f, scope.game)
    { return; }
    let Some(key) = display_key(bp, f, scope, saved, bp.settings.layout.native_endpoint.as_ref())
        else { return; };
    let Some(copy) = &key.copy else { return; };
    if key.root.as_os_str().is_empty() || (key.selected.is_some() && key.selected != key.endpoint)
        || !bp.installation(f.app, scope.game).is_some_and(|g|
            g.state == model::InstallState::Installed && g.install_dir == copy.path)
        || snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>().as_ref()
            != Some(&key.roster)
    { return; }
    let claimed = ui.ctx().data_mut(|d| {
        d.get_temp::<DisplayLane>(Id::unique("w33-controller-display-lane"))
            .and_then(|lane| lane.cached)
            .is_some_and(|entry| entry.key == key && matches!(entry.state, DisplayState::Missing))
            && d.get_temp_mut_or_default::<AutoInspections>(Id::unique("native-auto-inspections")).claim(&key)
    });
    if claimed && let Some(request) = crate::builtin::settings_controller::next_inspection_request(
        model::account_id(scope.owner), scope.game)
    {
        // Only the actor's scoped publication can warm the normal display read.
        f.app.client.send(client::Command::InspectInputConfig { key: request, install_dir: copy.path.clone() });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
    }
}

#[test]
fn w52_missing_auto_inspection_is_once_per_visit_login_and_installation_domain() {
    let mut seen = AutoInspections::default();
    let mut key = DisplayKey { visit: Visit { owner: 1, game: 2, opened: 3 }, actor_login: 4,
        ui_login: 5, preferences: 6, revision: 7, root: PathBuf::from("root-a"), copy: None,
        choice: BindingChoice::Auto, selected: None, endpoint: None, roster: vec![], auto_source: None, personal_turn:None };
    assert!(seen.claim(&key));
    key.preferences += 1;
    assert!(!seen.claim(&key));
    let pad = CalDevice { id: "fixture-pad".into(), name: "Fixture".into(), backend: "SDL3",
        vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
    assert!(seen.claim(&DisplayKey { roster: vec![pad], ..key.clone() }));
    assert!(!seen.claim(&DisplayKey { choice: BindingChoice::Workshop(7), ..key.clone() }));
    assert!(seen.claim(&DisplayKey { root: PathBuf::from("root-b"), ..key.clone() }));
    assert!(!seen.claim(&key));
    key.visit.opened += 1;
    assert!(seen.claim(&key));
    key.actor_login += 1;
    assert!(seen.claim(&key));
    key.ui_login += 1;
    assert!(seen.claim(&key));
    key.visit.opened += 1;
    key.auto_source = Some((2, 1, 4, "verified".into()));
    assert!(!seen.claim(&key));
}
fn displayed_rear_identity(
    bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit, saved: &BindingChoice,
    selected: Option<&NativeEndpoint>, cfg: &GameControllerConfig,
) -> Option<serde_json::Value> {
    display_context(bp, ui, f, scope, saved, selected).ready()?.rear_identity(scope.game, cfg)
}
fn display_context(bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>)->DisplayState{
    display_context_for(bp,ui,f,scope,saved,selected,None,None)
}
fn display_context_for(bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>,
    personal_turn:Option<u64>,observed_key:Option<DisplayKey>)->DisplayState{
    let id=Id::unique("w33-controller-display-lane");
    let mut lane=ui.ctx().data(|d|d.get_temp::<DisplayLane>(id)).unwrap_or_default();
    let exposed=if personal_turn.is_some(){personal_template_surface(bp,ui,f,scope)}
       else{interactive(bp,ui) && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()};
    let key=if personal_turn.is_some(){
        observed_key.filter(|key|exposed && key.personal_turn==personal_turn)
    }else{exposed.then(||display_key(bp,f,scope,saved,selected)).flatten()};
    if let Some((job,result))=lane.running.as_ref() {
        let complete=result.lock().unwrap_or_else(|e|e.into_inner()).take();
        if let Some((result,observed))=complete {
            if key.as_ref().is_some_and(|key|lane.accepts(key,job)) {
                let now=std::time::Instant::now();
                let timely=DisplayLane::observation_current(job,observed,now);
                let state=if !timely{DisplayState::Failed}else{match result {
                    Ok(Some((doc,sets,digest,browse_default)))=>{
                        let shared_document=std::sync::Arc::new(doc.clone());
                        ActionSetContext::from_display(bp,f,scope,saved,selected,doc,sets,digest,browse_default)
                            .filter(|_|display_key_for(bp,f,scope,saved,selected,personal_turn).as_ref()==Some(job))
                            .and_then(|context|{
                                let personal=if personal_turn.is_some(){
                                    if browse_default{return None;}
                                    Some(std::sync::Arc::new(PersonalProof::from_context(scope,saved,context.clone())?))
                                }else{None};
                                Some(DisplayState::Ready(std::sync::Arc::new(DisplaySnapshot{context,shared_document,browse_default,personal})))
                            })
                            .unwrap_or(DisplayState::Failed)
                    },
                    Ok(None)=>DisplayState::absent(&job.choice, job.auto_source.is_some()),
                    Err(_)=>DisplayState::Failed,
                }};
                // A personal result cannot gain new freshness merely by
                // waiting in the worker mailbox. A rejected/expired read is
                // negatively cached from now, not immediately requeued.
                let at=if job.personal_turn.is_some() && matches!(&state,DisplayState::Ready(_)){observed}else{now};
                lane.cached=Some(DisplayEntry{key:job.clone(),state,at});
            }
            lane.running=None;
        }
    }
    let Some(key)=key else{
        lane.cached=None; ui.ctx().data_mut(|d|d.insert_temp(id,lane));return DisplayState::Failed;
    };
    lane.cached=lane.cached.take().filter(|c|c.key==key);
    let now=std::time::Instant::now();
    if lane.needs_read(&key,now){
        let task=key.clone();let result:DisplayResult=Default::default();let output=result.clone();let wake=ui.ctx().clone();
        if std::thread::Builder::new().name("controller-display".into()).spawn(move||{
            let observed=std::time::Instant::now();
            let install=task.copy.as_ref().map(|copy|copy.path.as_path()).unwrap_or(Path::new(""));
            let read=std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> DisplayRead {
                if task.personal_turn.is_none() {
                    // The overview observes only the in-memory store. Cold
                    // initialization belongs to this already bounded reader,
                    // with the same strict read-only path (no mkdir, no save).
                    CONTROLLER_CONFIG_STORE.get_or_init(|| Mutex::new(load_controller_config_from_path(
                        &client::store::config_dir_for_read().join(CONTROLLER_CONFIG_FILENAME))));
                }
                if task.personal_turn.is_some(){
                    // Keep the exact old PersonalProof selected source (incl.
                    // scoped offline local choices); no generic Auto default,
                    // no summary reparse and no Inspect request. Only digest
                    // needed for the identical live_scope qualification.
                    use sha2::{Digest,Sha256};
                    return client::ActionSetSummary::selected_document_scoped(
                        &task.choice,&task.root,task.visit.owner,task.actor_login,task.visit.game,install)
                        .map(|doc|{
                            let digest=format!("{:x}",Sha256::digest(doc.write().as_bytes()));
                            Some((doc,Vec::new(),digest,false))
                        }).ok_or_else(||"Layout read failed".to_owned());
                }
                let display=client::ActionSetSummary::selected_display_scoped(
                    &task.choice,&task.root,task.visit.owner,task.actor_login,task.visit.game,install)?;
                if let Some((doc,sets,digest))=display { return Ok(Some((doc,sets,digest,false))); }
                if task.choice != BindingChoice::Auto { return Ok(None); }
                client::ActionSetSummary::selected_auto_default_display_scoped(
                    &task.root,task.visit.owner,task.actor_login,task.visit.game,install)
                    .map(|v|v.map(|(doc,sets,digest)|(doc,sets,digest,true)))
            })).unwrap_or_else(|_|Err("Layout read failed".into()));
            *output.lock().unwrap_or_else(|e|e.into_inner())=Some((read,observed));
            wake.request_repaint();
        }).is_ok(){
            lane.running=Some((key.clone(),result));
            // Keep only a still-fresh same-key positive during early refresh.
            lane.cached=lane.cached.take().filter(|c|c.personal_fresh_for(now).is_some_and(|age|!age.is_zero()));
        }else{lane.cached=Some(DisplayEntry{key:key.clone(),state:DisplayState::Failed,at:std::time::Instant::now()});}
    }
    let now=std::time::Instant::now();
    let state=lane.cached.as_ref().filter(|c|c.personal_fresh_for(now).is_none_or(|age|!age.is_zero()))
        .map(|c|c.state.clone()).unwrap_or(DisplayState::Checking);
    if lane.running.is_none() && let Some(delay)=lane.cached.as_ref()
        .and_then(|c|c.retry_after().map(|age|age.saturating_sub(now.saturating_duration_since(c.at)))) {
        ui.ctx().request_repaint_after(delay);
    }else if lane.running.is_some() && let Some(delay)=lane.cached.as_ref()
        .and_then(|c|c.personal_fresh_for(now)).filter(|age|!age.is_zero()){
        ui.ctx().request_repaint_after(delay);
    }
    ui.ctx().data_mut(|d|d.insert_temp(id,lane));
    state
}

#[test]
fn w50_scoped_saved_template_badge_is_not_current_or_applied() {
    let scope = PersonalScope { owner: 76561197960265735, app: 42,
        device: PersonalDevice { id: "fixture-pad".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
    let doc = LayoutDocument::parse(r#""controller_mappings" {
        "title" "Fixture" "controller_type" "controller_xboxone"
    }"#).unwrap();
    let origin = PersonalOrigin { choice: BindingChoice::Auto, revision: 7, document: doc.write() };
    let tpl = ControllerTemplateId::NintendoFaceLayout;
    let good = PersonalTemplate { id: 1, revision: 2, scope: scope.clone(), origin: origin.clone(),
        content: PersonalContent::Preview(GameControllerLayout::for_app(scope.app, tpl)) };
    let mut foreign_owner = good.clone(); foreign_owner.scope.owner += 1;
    let mut foreign_app = good.clone(); foreign_app.scope.app += 1;
    let mut foreign_device = good.clone(); foreign_device.scope.device.id = "fixture-other-pad".into();
    let mut foreign_model = good.clone(); foreign_model.scope.device.product += 1;
    let mut old_generation = good.clone(); old_generation.origin.revision += 1;
    let mut old_source = good.clone(); old_source.origin.choice = BindingChoice::Community(2);
    let mut old_document = good.clone(); old_document.origin.document = "another layout".into();
    let mut invalid_record = good.clone(); invalid_record.revision = 0;
    let mut modified = good.clone();
    if let PersonalContent::Preview(layout) = &mut modified.content { layout.gyro_enabled = Some(true); }
    let mut wrong_app_layout = good.clone();
    if let PersonalContent::Preview(layout) = &mut wrong_app_layout.content { layout.app_id += 1; }
    let mut placeholder = good.clone();
    placeholder.content = PersonalContent::Preview(GameControllerLayout::for_app(scope.app,
        ControllerTemplateId::OfficialGameDefault));
    let mut raw = good.clone(); raw.content = PersonalContent::Document(origin.document.clone());
    let mut rows = vec![foreign_owner, foreign_app, foreign_device, foreign_model, old_generation,
        old_source, old_document, invalid_record, modified, wrong_app_layout, placeholder, raw];
    assert!(scoped_template_badges(&scope, &origin, &rows).is_empty());
    rows.push(good.clone());
    let mut second_save = good.clone(); second_save.id += 1;
    rows.push(second_save);
    let marks = scoped_template_badges(&scope, &origin, &rows);
    assert_eq!(marks, BTreeSet::from([tpl]));
    assert!(!snapshot_template_supported(ControllerTemplateId::OfficialGameDefault));

    // A matching saved preview does not select any actual mapping.
    let mut evidence = ChooserEvidence { snapshots: marks, ..Default::default() };
    let current = Item { choice: BindingChoice::Community(9), title: "Fixture".into(), kind: "controller_xboxone".into() };
    assert!(!evidence.selected_item(&current));
    evidence.selected = Some(current.choice.clone());
    evidence.title = Some(current.title.clone());
    evidence.kind = Some(current.kind.clone());
    assert!(evidence.selected_item(&current));
    assert!(!evidence.selected_item(&Item { choice: BindingChoice::Community(10), ..current.clone() }));
    assert!(!evidence.selected_item(&Item { kind: "controller_other".into(), ..current.clone() }));
    assert_eq!(evidence.snapshots, BTreeSet::from([tpl]));
}

#[test]
fn w50_template_readback_retires_on_epoch_owner_device_origin_and_back() {
    let visit = Visit { owner: 76561197960265735, game: 42, opened: 3 };
    let key = DisplayKey { visit, actor_login: 4, ui_login: 5, preferences: 6, revision: 7,
        root: PathBuf::from("synthetic-root"), copy: None, choice: BindingChoice::Auto,
        selected: None, endpoint: None, roster: vec![], auto_source:None, personal_turn:None };
    assert!(same_template_turn(&key, 10, &key, 10));
    assert!(!same_template_turn(&key, 10, &key, 11));
    // Mutate independent observed inputs and require identity equality,
    // never just the same app or row index.
    let mut changed = key.clone(); changed.visit.owner += 1;
    assert!(!same_template_turn(&key, 10, &changed, 10));
    changed = key.clone(); changed.ui_login += 1;
    assert!(!same_template_turn(&key, 10, &changed, 10));
    changed = key.clone(); changed.actor_login += 1;
    assert!(!same_template_turn(&key, 10, &changed, 10));
    changed = key.clone(); changed.revision += 1;
    assert!(!same_template_turn(&key, 10, &changed, 10));
    changed = key.clone(); changed.choice = BindingChoice::Community(9);
    assert!(!same_template_turn(&key, 10, &changed, 10));
    let device = CalDevice { id: "fixture-pad".into(), name: "Fixture".into(), backend: "SDL3",
        vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown, key: "fixture".into() };
    changed = key.clone(); changed.roster.push(device.clone());
    assert!(!same_template_turn(&key, 10, &changed, 10));
    let doc = LayoutDocument::parse(r#""controller_mappings" {
        "title" "Fixture" "controller_type" "controller_xboxone"
    }"#).unwrap();
    let scope = PersonalScope { owner: visit.owner, app: visit.game,
        device: PersonalDevice { id: "fixture-pad".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
    let proof = PersonalProof { visit, scope: scope.clone(), choice: key.choice.clone(), revision: key.revision,
        document: doc, endpoint: None, live_scope: serde_json::json!({"fixture":true}),
        actor_login: key.actor_login, ui_login: key.ui_login, preferences: key.preferences, root: key.root.clone() };
    let saved_record = PersonalTemplate { id: 1, revision: 1, scope, origin: proof.origin(),
        content: PersonalContent::Preview(GameControllerLayout::for_app(visit.game, ControllerTemplateId::WebBrowser)) };
    let mut picker = Picker { view: View::Templates, epoch: 10, ..Default::default() };
    picker.template_readback = Some(TemplateReadback { key: key.clone(), epoch: 10,
        at: std::time::Instant::now(), evidence: ChooserEvidence { snapshots: BTreeSet::from([ControllerTemplateId::WebBrowser]),
            ..Default::default() } });
    picker.template_readback_job = Some(TemplateReadbackJob { key, epoch: 10, proof: proof.clone(), retired: false,
        output: Default::default() });
    picker.switch(View::TemplatePreview(ControllerTemplateId::WebBrowser));
    assert!(picker.template_readback.is_none());
    assert!(picker.template_readback_job.as_ref().unwrap().retired);
    assert!(picker.back());
    assert!(picker.view == View::Templates);
    assert_eq!(picker.return_template, Some(ControllerTemplateId::WebBrowser));
    // A real controller roster transition must revoke a selected record
    // and confirmation, even when the number of connected pads is unchanged.
    picker.switch(View::PersonalTemplates);
    picker.personal_proof = Some(std::sync::Arc::new(proof));
    picker.personal_rows = Some(vec![saved_record.clone()]);
    picker.personal_record = Some(saved_record);
    picker.personal_confirm = true;
    picker.personal_delete = true;
    picker.pads = Some(1);
    picker.input_roster = Some(Some(vec![(device.clone(), Some(5))]));
    assert!(picker.sync_device_roster(1, Some(vec![(device, Some(6))])));
    assert!(picker.view == View::Templates);
    assert!(picker.personal_proof.is_none() && picker.personal_rows.is_none() && picker.personal_record.is_none());
    assert!(!picker.personal_confirm && !picker.personal_delete);
    assert!(picker.return_template.is_none() && picker.return_template_opener.is_none());
    assert!(picker.template_readback_job.as_ref().unwrap().retired);
}

#[test]
fn w33_display_scope_changes_never_share_warm_result(){
    let key=DisplayKey{visit:Visit{owner:1,game:2,opened:3},actor_login:4,ui_login:5,preferences:6,revision:7,
        root:PathBuf::from("synthetic-root"),copy:None,choice:BindingChoice::Auto,selected:None,endpoint:None,roster:vec![],auto_source:None, personal_turn:None};
    let entry=DisplayEntry{key:key.clone(),state:DisplayState::Missing,at:std::time::Instant::now()};
    assert!(Some(entry.clone()).filter(|e|e.key==key).is_some());
    for changed in [
        DisplayKey{actor_login:8,..key.clone()},DisplayKey{ui_login:9,..key.clone()},
        DisplayKey{revision:0,..key.clone()},DisplayKey{preferences:10,..key.clone()},
        DisplayKey{visit:Visit{owner:2,..key.visit},..key.clone()},
        DisplayKey{visit:Visit{opened:4,..key.visit},..key.clone()},
        DisplayKey{root:PathBuf::from("synthetic-other"),..key.clone()},
        DisplayKey{auto_source:Some((2,1,4,"new-verified-default".into())),..key.clone()},
    ]{assert!(Some(entry.clone()).filter(|e|e.key==changed).is_none());}
    assert!(DisplayState::Checking.ready().is_none());assert!(DisplayState::Failed.ready().is_none());
    assert_eq!(DisplayState::Missing.retry_after(),Some(std::time::Duration::from_secs(10)));
    assert_eq!(DisplayState::Failed.retry_after(),DisplayState::Missing.retry_after());
    assert!(DisplayState::Checking.retry_after().is_none());
}

#[test]
fn w52_personal_display_single_flight_warm_frames_expiry_and_turn_retirement() {
    use std::{sync::Arc,time::{Duration,Instant}};
    let visit=Visit{owner:76561197960265735,game:42,opened:3};
    let key=DisplayKey{visit,actor_login:4,ui_login:5,preferences:6,revision:7,
        root:PathBuf::from("synthetic-root"),copy:None,choice:BindingChoice::Auto,
        selected:None,endpoint:None,roster:vec![],auto_source:None,personal_turn:Some(9)};
    let document=LayoutDocument::parse(r#""controller_mappings" {
        "title" "Fixture" "controller_type" "controller_xboxone"
    }"#).unwrap();
    let proof=Arc::new(PersonalProof{visit,scope:PersonalScope{owner:visit.owner,app:visit.game,
        device:PersonalDevice{id:"synthetic".into(),backend:"SDL3".into(),vendor:1,product:2}},
        choice:key.choice.clone(),revision:key.revision,document:document.clone(),endpoint:None,
        live_scope:serde_json::json!({"device":"fixture"}),actor_login:key.actor_login,
        ui_login:key.ui_login,preferences:key.preferences,root:key.root.clone()});
    let context=ActionSetContext{document:document.clone(),digest:"fixture".into(),device:None,endpoint:None,
        sets:vec![],choice:key.choice.clone(),revision:key.revision,scope:proof.live_scope.clone(),
        install:None,root:key.root.clone(),preferences:key.preferences,actor_login:key.actor_login,ui_login:key.ui_login};
    let state=DisplayState::Ready(Arc::new(DisplaySnapshot{context,shared_document:Arc::new(document),
        browse_default:false,personal:Some(proof.clone())}));
    let mut lane=DisplayLane::default();
    let now=Instant::now();
    let mut reads=0;
    if lane.needs_read(&key,now){reads+=1;lane.running=Some((key.clone(),Default::default()));}
    for _ in 0..120 {
        assert!(!lane.needs_read(&key,now)); // no duplicate flight
    }
    assert!(lane.accepts(&key,&key));
    let next_turn=DisplayKey{personal_turn:Some(10),..key.clone()};
    assert!(key.same_personal_domain(&next_turn));
    assert!(!key.same_personal_domain(&DisplayKey{root:PathBuf::from("replacement-root"),..next_turn.clone()}));
    assert!(!key.same_personal_domain(&DisplayKey{revision:8,..next_turn.clone()}));
    assert!(!key.same_personal_domain(&DisplayKey{personal_turn:None,..key.clone()}));
    for changed in [
        DisplayKey{personal_turn:Some(10),..key.clone()},DisplayKey{actor_login:0,..key.clone()},
        DisplayKey{ui_login:6,..key.clone()},DisplayKey{revision:8,..key.clone()},
        DisplayKey{preferences:8,..key.clone()},DisplayKey{visit:Visit{owner:visit.owner+1,..visit},..key.clone()},
        DisplayKey{visit:Visit{game:43,..visit},..key.clone()},DisplayKey{personal_turn:None,..key.clone()},
        DisplayKey{choice:BindingChoice::Community(9),..key.clone()},
        DisplayKey{root:PathBuf::from("replacement-root"),..key.clone()},
        DisplayKey{roster:vec![CalDevice{id:"different-pad".into(),name:"Fixture".into(),backend:"SDL3",
            vendor:1,product:2,slot:Some(0),transport:client::ConnectionKind::Unknown,key:"fixture".into()}],..key.clone()},
    ]{
        assert!(!lane.accepts(&changed,&key));
        assert!(!lane.needs_read(&changed,now)); // obsolete job must finish, no second worker
    }
    lane.running=None;
    lane.cached=Some(DisplayEntry{key:key.clone(),state:state.clone(),at:now});
    let mut picker=Picker::default();
    for _ in 0..120{
        assert!(!lane.needs_read(&key,now));
        let observation=lane.cached.as_ref().unwrap().state.ready().unwrap().personal.as_ref().unwrap();
        assert!(picker.accept_personal_projection(observation));
        assert!(Arc::ptr_eq(picker.personal_proof.as_ref().unwrap(),&proof));
    }
    assert_eq!(reads,1);
    let refresh=now+Duration::from_millis(2100);
    let expired=now+Duration::from_secs(5);
    assert!(lane.cached.as_ref().unwrap().personal_fresh_for(refresh).is_some_and(|age|!age.is_zero()));
    assert!(lane.needs_read(&key,refresh));
    reads+=1;lane.running=Some((key.clone(),Default::default()));
    assert!(!lane.needs_read(&key,refresh));
    assert_eq!(lane.cached.as_ref().unwrap().personal_fresh_for(expired),Some(Duration::ZERO));
    assert!(DisplayLane::observation_current(&key,now,refresh));
    assert!(!DisplayLane::observation_current(&key,now,expired));
    assert_eq!(reads,2);
    // A corrupt/failed completion replaces the previous positive.
    lane.running=None;
    lane.cached=Some(DisplayEntry{key:key.clone(),state:DisplayState::Failed,at:now});
    assert!(lane.cached.as_ref().unwrap().state.ready().is_none());
    assert!(!lane.needs_read(&key,now));
    let mut changed=proof.as_ref().clone();
    changed.document=LayoutDocument::parse(r#""controller_mappings" {
        "title" "Replacement" "controller_type" "controller_xboxone"
    }"#).unwrap();
    // Same path/choice/revision, independently changed contents.
    assert!(!picker.accept_personal_projection(&Arc::new(changed.clone())));
    assert!(Arc::ptr_eq(picker.personal_proof.as_ref().unwrap(),&proof));
    let mut fresh_reads=0;
    assert!(!proof.current_with(||{fresh_reads+=1;Some(changed)}));
    assert!(!proof.current_with(||{fresh_reads+=1;None}));
    assert!(proof.current_with(||{fresh_reads+=1;Some(proof.as_ref().clone())}));
    assert_eq!(fresh_reads,3); // cache never replaces actual click-side reread
    picker.personal_display_turn=Some(9);
    picker.personal_display_key=Some(key.clone());
    picker.personal_projection_visible=true;
    picker.view=View::PersonalTemplates;
    picker.switch(View::PersonalTemplates);
    assert!(picker.personal_display_turn.is_none() && !picker.personal_projection_visible);
    assert!(picker.personal_display_key.as_ref().unwrap().same_personal_domain(&next_turn));
    assert!(picker.personal_proof.is_some());
    picker.switch(View::Templates);
    assert!(picker.personal_display_turn.is_none() && picker.personal_display_key.is_none()
        && !picker.personal_projection_visible && picker.personal_proof.is_none());
}

fn action_set_return_key(visit: Visit, actor_login: u64, ui_login: u64, root: &Path,
    install: &str, endpoint: &str, mut identity: serde_json::Value) -> Option<Id> {
    if visit.owner == 0 || visit.game == 0 || actor_login == 0 || ui_login == 0
        || install.is_empty() || endpoint.is_empty() || identity.get("device").is_none()
        || identity.get("set").and_then(|v| v.as_str()).is_none_or(str::is_empty)
        || identity.get("layout_sha256").and_then(|v| v.as_str()).is_none_or(str::is_empty) {
        return None;
    }
    identity.as_object_mut()?.remove("index");
    Some(Id::unique(("bp-action-set-focus-return", (visit.owner, visit.game, visit.opened),
        actor_login, ui_login, root, install, endpoint, identity.to_string())))
}

fn action_index_for_overview(ctx: &ActionSetContext, visit: Visit, proof: Id) -> Option<usize> {
    let mut matches = (0..ctx.sets.len()).filter(|&i|
        ctx.overview_set_proof(visit, i) == Some(proof) && ctx.overview_set_label(i).is_some());
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn save_real_action_set(
    bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice, observed: &ActionSetContext, index: usize,
) -> bool {
    if f.app.state.steam_id != scope.owner || f.app.state.phase != client::state::Phase::LoggedIn
        || overview_busy(f, scope.game) { return false; }
    let Some(identity) = observed.identity(index) else { return false; };
    let Some(current) = ActionSetContext::read_for(bp, f, scope, saved,observed.endpoint.as_ref()) else { return false; };
    if current.document != observed.document || current.choice != observed.choice
        || current.revision != observed.revision || current.install != observed.install
        || current.root != observed.root || current.preferences != observed.preferences
        || current.actor_login != observed.actor_login || current.ui_login != observed.ui_login
        || current.identity(index).as_ref() != Some(&identity) {
        return false;
    }
    let path = controller_config_path();
    let mut store = controller_config_store().lock().unwrap_or_else(|e| e.into_inner());
    let mut next = store.clone();
    let mut cfg = next.get(scope.game);
    if !next.games.contains_key(&scope.game) { cfg.action_set_only = true; }
    cfg.active_action_set = index;
    // Keep other accounts/devices/layout revisions distinct. Only this exact
    // identity is replaced; do not discard another scope's saved selection.
    cfg.action_set_history.retain(|old| {
        let mut base = old.clone();
        if let Some(fields) = base.as_object_mut() {
            fields.remove("set");
            fields.remove("index");
        }
        base != observed.scope
    });
    if cfg.action_set_history.len() >= 128 { return false; }
    cfg.action_set_history.push(identity.clone());
    cfg.action_set_scope = Some(identity.clone());
    if !next.set(scope.game, cfg) { return false; }
    if commit_controller_config_at(&path,&store,&next).is_err() {return false;}
    // Confirm both editor and the actual client runtime representation from
    // disk. The desired index is *not* a physical/native consumer ACK.
    if load_controller_config_from_path(&path) != next
        || !client::ActionSetSummary::runtime_selection_readback(&path, scope.game, &identity, index) {
        return false;
    }
    *store = next;
    true
}

fn step_real_action_set(
    bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice, observed: Option<&ActionSetContext>, delta: isize,
) -> bool {
    let cfg = controller_config(scope.game);
    observed.and_then(|ctx| ctx.cycle(&cfg, delta).map(|index| (ctx, index)))
        .is_some_and(|(ctx,index)| save_real_action_set(bp, f, scope, saved, ctx, index))
}

fn controller_config_path() -> PathBuf {
    client::store::config_dir().join(CONTROLLER_CONFIG_FILENAME)
}

fn read_controller_config_strict(path:&Path)->std::io::Result<GameControllerConfigStore> {
    let bad=||std::io::Error::new(std::io::ErrorKind::InvalidData,"controller config unavailable or changed");
    let meta=match std::fs::symlink_metadata(path) {
        Ok(meta)=>meta,
        Err(err) if err.kind()==std::io::ErrorKind::NotFound=>return Ok(GameControllerConfigStore::default()),
        Err(err)=>return Err(err),
    };
    if !meta.file_type().is_file() || meta.len()>MAX_CONTROLLER_CONFIG_BYTES as u64 {return Err(bad());}
    let raw=std::fs::read_to_string(path)?;
    let mut store:GameControllerConfigStore=serde_json::from_str(&raw).map_err(|_|bad())?;
    if store.schema_version!=CONTROLLER_CONFIG_SCHEMA_VERSION || store.games.contains_key(&0) {return Err(bad());}
    if store.games.iter().any(|(app,cfg)|!NativeBindingGroup::validate(*app,&cfg.native_bindings)
        || !NativeAxisGroup::validate(*app,&cfg.native_axes)
        || !client::pads::RearProgramGroup::validate(*app, &cfg.rear_program_groups)
        || cfg.stick_deadzone_override_pct.is_some_and(|pct| pct > 50)) { return Err(bad()); }
    for cfg in store.games.values_mut() { cfg.radial_menu.normalized(); cfg.touch_menu.normalized(); }
    Ok(store)
}
fn load_controller_config_from_path(path:&Path)->GameControllerConfigStore {
    read_controller_config_strict(path).unwrap_or_else(|_| GameControllerConfigStore {
        readback_failed: true, ..Default::default()
    })
}
fn save_controller_config_to_path(
    path: &Path,
    store: &GameControllerConfigStore,
) -> std::io::Result<()> {
    save_controller_config_staged(path,store,||Ok(()))
}

fn save_controller_config_staged(path:&Path,store:&GameControllerConfigStore,
    publish:impl FnOnce()->std::io::Result<()>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::Write;
    // A first action-set-only record is sparse. The default values used by
    // the editor to draw controls must not become live calibration overrides.
    let invalid = |err| std::io::Error::new(std::io::ErrorKind::InvalidData, err);
    let mut document = serde_json::to_value(store).map_err(invalid)?;
    if let Some(games) = document.get_mut("games").and_then(serde_json::Value::as_object_mut) {
        for (id, cfg) in &store.games {
            if cfg.action_set_only
                && let Some(entry) = games.get_mut(&id.to_string()).and_then(serde_json::Value::as_object_mut) {
                for key in ["extended_buttons_enabled", "gyro_behavior", "stick_deadzone_pct",
                    "trigger_curve", "back_paddles", "r5_program", "rear_programs", "radial_menu", "touch_menu"] {
                    entry.remove(key);
                }
            }
        }
    }
    let json = serde_json::to_vec_pretty(&document).map_err(invalid)?;
    if json.len() > MAX_CONTROLLER_CONFIG_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "controller config exceeds read limit",
        ));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(&json)?;
    tmp.as_file().sync_all()?;
    publish()?;
    tmp.persist(path).map_err(|err| err.error)?;
    #[cfg(unix)]
    std::fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

fn commit_controller_config_at(path:&Path,expected:&GameControllerConfigStore,next:&GameControllerConfigStore)->std::io::Result<()> {
    if read_controller_config_strict(path)?!=*expected {
        return Err(std::io::Error::other("Controller settings changed"));
    }
    save_controller_config_to_path(path,next)?;
    if read_controller_config_strict(path)?!=*next {
        return Err(std::io::Error::other("Controller settings readback differs"));
    }
    Ok(())
}

// Worker-only variant: recheck the original again after staging, then the
// retained lease immediately before persist. No Input/UI lock around I/O.
fn commit_controller_config_guarded_at(path:&Path,expected:&GameControllerConfigStore,
    next:&GameControllerConfigStore,current:impl Fn()->bool)->std::io::Result<()>{
    let changed=||std::io::Error::other("Controller settings changed");
    if !current() || read_controller_config_strict(path)?!=*expected{return Err(changed());}
    save_controller_config_staged(path,next,||{
        if read_controller_config_strict(path)?!=*expected || !current(){Err(changed())}else{Ok(())}
    })?;
    if read_controller_config_strict(path)?!=*next{
        return Err(std::io::Error::other("Controller settings readback differs"));
    }
    Ok(())
}

static CONTROLLER_CONFIG_STORE: OnceLock<Mutex<GameControllerConfigStore>> = OnceLock::new();
fn controller_config_store() -> &'static Mutex<GameControllerConfigStore> {
    CONTROLLER_CONFIG_STORE.get_or_init(|| Mutex::new(load_controller_config_from_path(&controller_config_path())))
}

// A failed read or CAS is not a verified absent entry. Snapshot this
// distinction while holding the same store lock as the actual record.
fn saved_record_from(store:&GameControllerConfigStore,id:AppId)->Result<Option<GameControllerConfig>,()>{
    if id==0 || store.readback_failed { return Err(()); }
    Ok(store.games.get(&id).cloned())
}

fn saved_view_config_from(store:&GameControllerConfigStore,app_id:AppId)->Option<super::controller_view::ViewConfig>{
    use super::controller_view::{ViewConfig,ViewMenu};
    if app_id==0 || store.readback_failed{return None;}
    let cfg=store.games.get(&app_id)?;
    // An action-set-only record's absent virtual menus were not saved data.
    if cfg.action_set_only{return None;}
    if [&cfg.radial_menu,&cfg.touch_menu].iter().any(|cfg|
        !(VirtualMenuConfig::MIN_SLOTS..=VirtualMenuConfig::MAX_SLOTS).contains(&cfg.slots.len())){return None;}
    let menu=|cfg:&VirtualMenuConfig|ViewMenu{enabled:cfg.enabled,slots:cfg.slots.clone()};
    Some(ViewConfig{radial_menu:menu(&cfg.radial_menu),touch_menu:menu(&cfg.touch_menu)})
}

pub(super) fn saved_view_config(app_id:AppId)->Option<super::controller_view::ViewConfig>{
    if app_id==0{return None;}
    // Never initialize the mutable store or call directory-creating config_dir
    // from this read-only worker. A live store is authoritative; a cold read
    // uses the exact same existing path and strict reader without creation.
    if let Some(store)=CONTROLLER_CONFIG_STORE.get(){
        let guard=store.try_lock().ok()?;
        return saved_view_config_from(&guard,app_id);
    }
    let revision=client::preferences_revision();
    let cold=read_controller_config_strict(&client::store::config_dir_for_read().join(CONTROLLER_CONFIG_FILENAME)).ok()?;
    let saved=saved_view_config_from(&cold,app_id)?;
    if revision!=client::preferences_revision(){return None;}
    if let Some(store)=CONTROLLER_CONFIG_STORE.get(){
        let guard=store.try_lock().ok()?;
        let current=saved_view_config_from(&guard,app_id)?;
        if current!=saved{return None;}
    }
    (revision==client::preferences_revision()).then_some(saved)
}

// Paint only the existing in-memory readback, never stat or parse on a frame.
fn saved_stick_deadzone(app: AppId) -> DeadzoneReadback {
    CONTROLLER_CONFIG_STORE.get().and_then(|store| store.try_lock().ok())
        .map_or(DeadzoneReadback::Unavailable, |store| axis_controls::deadzone_readback(&store, app))
}

fn saved_trigger_curve_label(app: AppId) -> String {
    let Some(store) = CONTROLLER_CONFIG_STORE.get().and_then(|s| s.try_lock().ok()) else {
        return t!("Unavailable").into();
    };
    if store.readback_failed { return t!("Unavailable").into(); }
    shown_curve(store.games.get(&app)).label().into()
}

fn shown_curve(cfg: Option<&GameControllerConfig>) -> TriggerCurvePreset {
    cfg.and_then(|c| c.trigger_curve_override.or_else(|| (!c.action_set_only).then_some(c.trigger_curve)))
        .unwrap_or(TriggerCurvePreset::Inherit)
}

fn curve_edit(store:&GameControllerConfigStore,app:AppId,expected:&GameControllerConfig,
    shown:TriggerCurvePreset,pick:TriggerCurvePreset)->Option<GameControllerConfigStore> {
    if app==0 || store.readback_failed || &store.get(app)!=expected || shown_curve(store.games.get(&app))!=shown {return None;}
    let mut next=store.clone();
    if shown==pick {return Some(next);}
    let mut cfg=expected.clone();
    if !store.games.contains_key(&app) {cfg.action_set_only=true;}
    // An explicit Inherit shadows, but does not reinterpret or erase, an old full record.
    cfg.trigger_curve_override=if cfg.action_set_only && pick==TriggerCurvePreset::Inherit {None}else{Some(pick)};
    next.set(app,cfg).then_some(next)
}

fn save_curve(app:AppId,expected:&GameControllerConfig,shown:TriggerCurvePreset,pick:TriggerCurvePreset)->bool {
    let Ok(mut store)=controller_config_store().try_lock() else{return false;};
    let Some(next)=curve_edit(&store,app,expected,shown,pick) else{return false;};
    let path=controller_config_path();
    if next==*store{return read_controller_config_strict(&path).is_ok_and(|observed|observed==*store);}
    if commit_controller_config_at(&path,&store,&next).is_err(){store.readback_failed=true;return false;}
    *store=next;
    shown_curve(store.games.get(&app))==pick
}

fn save_stick_deadzone(app: AppId, expected: &GameControllerConfig,
    shown: DeadzoneReadback, pct: u8) -> bool {
    let Ok(mut store) = controller_config_store().try_lock() else { return false; };
    let Some(next) = axis_controls::stick_deadzone_edit(&store, app, expected, shown, pct) else {
        return false;
    };
    let path = controller_config_path();
    if commit_controller_config_at(&path, &store, &next).is_err() {
        // Do not present the older value as a fresh readback after corruption
        // or a different writer. All other fields and their gates stay intact.
        store.readback_failed = true;
        return false;
    }
    *store = next;
    axis_controls::deadzone_readback(&store, app) == DeadzoneReadback::Explicit(pct)
}

fn controller_config(app_id: AppId) -> GameControllerConfig {
    controller_config_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(app_id)
}

fn update_controller_config(app_id:AppId,expected:&GameControllerConfig,
    update:impl FnOnce(&mut GameControllerConfig))->bool {
    let mut guard=controller_config_store().lock().unwrap_or_else(|e|e.into_inner());
    if app_id==0 || &guard.get(app_id)!=expected {return false;}
    let mut next=guard.clone();
    let mut cfg=expected.clone(); update(&mut cfg);
    if cfg != *expected { cfg.action_set_only = false; }
    if !next.set(app_id,cfg) || commit_controller_config_at(&controller_config_path(),&guard,&next).is_err() {
        return false;
    }
    *guard=next;
    true
}

// Each operation always advances for a valid game. The settings API returns
// the PREVIOUS value on persistence failure (None can be a valid next target).
fn cycle_target_saved(app_id: AppId) -> bool {
    let before = game_input::per_game_virtual_target_override(app_id);
    game_input::cycle_virtual_target_with_global(app_id, 1) != before
}

fn toggle_face_saved(app_id: AppId) -> bool {
    let before = game_input::virtual_face_layout(app_id);
    toggle_face_layout(app_id) != before
}

// Keep serialized gamepad mappings, external/user labels and glyphs intact.
fn preset_action_label(raw: &str) -> &str {
    match raw {
        "Default" => t!("Default"),
        "Combat" => t!("Combat"),
        "Menu" => t!("Menu"),
        "Unbound" => t!("Unbound"),
        "Screenshot" => t!("Screenshot"),
        "Quick Access" => t!("Quick Access"),
        "Quick Save" => t!("Quick Save"),
        "Quick Load" => t!("Quick Load"),
        "Inventory" => t!("Inventory"),
        "Map" => t!("Map"),
        "Weapon 1" => t!("Weapon 1"),
        "Weapon 2" => t!("Weapon 2"),
        "Heal" => t!("Heal"),
        "Interact" => t!("Interact"),
        _ => raw,
    }
}

fn face_layout_label(layout: FaceButtonLayout) -> &'static str {
    match layout {
        FaceButtonLayout::XboxABXY => "Xbox (ABXY)",
        FaceButtonLayout::NintendoABXY => "Nintendo (BAYX)",
    }
}

pub(super) fn toggle_face_layout(app_id: AppId) -> FaceButtonLayout {
    let previous = game_input::virtual_face_layout(app_id);
    let next = match previous {
        FaceButtonLayout::XboxABXY => FaceButtonLayout::NintendoABXY,
        FaceButtonLayout::NintendoABXY => FaceButtonLayout::XboxABXY,
    };
    if game_input::set_virtual_face_layout(app_id, next) { next } else { previous }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VirtualMenuPreviewKind {
    #[default]
    Radial,
    Touch,
}

fn clamp_preview_slot(slot: usize, len: usize) -> Option<usize> {
    if len == 0 {
        None
    } else {
        Some(slot.min(len - 1))
    }
}

fn step_preview_slot(current: usize, delta: isize, len: usize) -> Option<usize> {
    if len == 0 {
        None
    } else {
        let cur = current.min(len - 1) as isize;
        Some((cur + delta).rem_euclid(len as isize) as usize)
    }
}

fn touch_preview_cols(slot_count: usize) -> usize {
    // Native touch menu selection uses two rows, including seven/eight slots.
    slot_count.clamp(4, 8).div_ceil(2)
}

impl VirtualMenuPreviewKind {
    fn page(self) -> NativeMenuPage {
        match self {
            Self::Radial => NativeMenuPage::Radial,
            Self::Touch => NativeMenuPage::Touch,
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Radial => Self::Touch,
            Self::Touch => Self::Radial,
        }
    }
}

/// Paint only the exact typed V2 menu. A known unbound trigger is fine for a
/// saved-layout preview; a missing source witness or legacy string is not.
fn verified_menu_preview<'a>(
    cfg: &'a GameControllerConfig,
    identity: Option<&serde_json::Value>,
    kind: VirtualMenuPreviewKind,
) -> Option<&'a NativeMenuBinding> {
    let identity = identity?;
    if identity.get("scope_version")?.as_u64()? != 2 || !identity.get("device")?.is_object() {
        return None;
    }
    let page = kind.page();
    let menu = native_menu(cfg, Some(identity), page)?;
    ((4..=8).contains(&menu.targets.len())
        && menu.source.is_none_or(|source| menu_sources(page, Some(identity)).contains(&source)))
        .then_some(menu)
}

struct VirtualMenuPreviewPaint {
    identity: serde_json::Value,
    menu: NativeMenuBinding,
    kind: VirtualMenuPreviewKind,
    widget: Id,
    rect: Rect,
    clip: Rect,
    changed_frame: u64,
    last_frame: u64,
}

fn virtual_menu_preview_is_continuous(frame: u64, changed: u64, previous: u64) -> bool {
    frame > changed && frame == previous.saturating_add(1)
}

#[allow(clippy::too_many_arguments)]
fn draw_verified_menu_preview(
    bp: &mut BigPicture, picker: &mut Picker, ui: &Ui, f: &Frame, painter: &egui::Painter,
    rect: Rect, clip: Rect, key: Id, identity: &serde_json::Value,
    kind: VirtualMenuPreviewKind, menu: &NativeMenuBinding, focused_slot: Option<usize>,
    ready: bool, scale: f32,
) {
    let frame = ui.ctx().cumulative_frame_nr();
    let same_menu = picker.virtual_menu_paint.as_ref().is_some_and(|paint|
        &paint.identity == identity && &paint.menu == menu && paint.kind == kind);
    let same_paint = same_menu && picker.virtual_menu_paint.as_ref().is_some_and(|paint|
        paint.widget == key && paint.rect == rect && paint.clip == clip
        && frame.saturating_sub(paint.last_frame) <= 1);
    if !same_paint {
        picker.virtual_menu_paint = Some(VirtualMenuPreviewPaint {
            identity: identity.clone(), menu: menu.clone(), kind, widget: key, rect, clip,
            changed_frame: frame, last_frame: frame,
        });
    }
    if !same_menu {
        picker.preview_slot = 0;
    }
    let paint = picker.virtual_menu_paint.as_mut().expect("preview just observed");
    let current = virtual_menu_preview_is_continuous(frame, paint.changed_frame, paint.last_frame);
    paint.last_frame = frame;
    // Rekey both pointer response and focus on a replaced/relocated preview.
    let press_key = key.with(paint.changed_frame);
    let hit = bp.focus.item(ui, press_key, rect, clip, Place::Page);
    picker.preview_kind = kind;
    picker.preview_slot = focused_slot.unwrap_or(picker.preview_slot).min(menu.targets.len() - 1);
    let stable = ready && current && !bp.focus.moved && ui.is_enabled()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && f.view.contains_rect(rect)
        && hit.response.as_ref().is_some_and(|response| response.enabled()
            && editor_control_fully_visible(rect, clip, response.rect));
    let delta = if stable && hit.focused && (f.x || f.y) {
        match (f.x, f.y, hit.activated) {
            (true, false, false) => -1,
            (false, true, false) => 1,
            _ => 0,
        }
    } else if editor_hit_ready(ui, f, stable, &hit, rect, clip) {
        1
    } else {
        0
    };
    if delta != 0 {
        if let Some(next) = step_preview_slot(picker.preview_slot, delta, menu.targets.len()) {
            picker.preview_slot = next;
            ui.ctx().request_repaint();
        }
    }
    let tags = match kind {
        VirtualMenuPreviewKind::Radial => ["R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8"],
        VirtualMenuPreviewKind::Touch => ["T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8"],
    };
    let mut slots = [("", ""); 8];
    for (i, target) in menu.targets.iter().enumerate() {
        slots[i] = (tags[i], preset_action_label(target.label()));
    }
    let slots = &slots[..menu.targets.len()];
    let selected = Some(picker.preview_slot);
    match kind {
        VirtualMenuPreviewKind::Radial => steam_skin_controller::paint_radial_menu_preview(
            painter, rect, t!("Radial menu preview"), slots, selected, scale),
        VirtualMenuPreviewKind::Touch => steam_skin_controller::paint_touch_menu_preview(
            painter, rect, t!("Touch menu preview"), touch_preview_cols(slots.len()), slots, selected, scale),
    }
    if hit.focused {
        bp.focus.hide_ring();
        painter.rect_stroke(rect, paint::radius(8.0 * scale),
            egui::Stroke::new((2.0 * scale).max(1.5), egui::Color32::WHITE),
            egui::StrokeKind::Inside);
    }
}

fn resolve_preview_target(
    focused_action: Option<SteamRowAction>,
    current_kind: VirtualMenuPreviewKind,
    current_slot: usize,
    cfg: &GameControllerConfig,
) -> (VirtualMenuPreviewKind, Option<usize>) {
    match focused_action {
        Some(SteamRowAction::CycleRadialMenuSlot(idx)) => (
            VirtualMenuPreviewKind::Radial,
            clamp_preview_slot(idx, cfg.radial_menu.slots.len()),
        ),
        Some(SteamRowAction::CycleRadialMenuCount) => (
            VirtualMenuPreviewKind::Radial,
            clamp_preview_slot(current_slot, cfg.radial_menu.slots.len()),
        ),
        Some(SteamRowAction::CycleTouchMenuSlot(idx)) => (
            VirtualMenuPreviewKind::Touch,
            clamp_preview_slot(idx, cfg.touch_menu.slots.len()),
        ),
        Some(SteamRowAction::CycleTouchMenuCount) => (
            VirtualMenuPreviewKind::Touch,
            clamp_preview_slot(current_slot, cfg.touch_menu.slots.len()),
        ),
        _ => {
            let kind = match (cfg.radial_menu.enabled, cfg.touch_menu.enabled) {
                (true, false) => VirtualMenuPreviewKind::Radial,
                (false, true) => VirtualMenuPreviewKind::Touch,
                _ => current_kind,
            };
            let len = match kind {
                VirtualMenuPreviewKind::Radial => cfg.radial_menu.slots.len(),
                VirtualMenuPreviewKind::Touch => cfg.touch_menu.slots.len(),
            };
            (kind, clamp_preview_slot(current_slot, len))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamRowAction {
    CycleVirtualTarget,
    ToggleFaceLayout,
    CycleTriggerCurve,
    CycleStickDeadzone,
    CycleBackPaddle(usize),
    CycleGyroBehavior,
    InspectDpad(usize),
    CycleActionSet,
    CycleRadialMenuCount,
    CycleRadialMenuSlot(usize),
    CycleTouchMenuCount,
    CycleTouchMenuSlot(usize),
}

fn build_steam_controller_spec(
    game_title: String,
    active_template_name: String,
    active_target: client::pads::emulation::EmulatedDevice,
    target_row_value: String,
    face_layout: FaceButtonLayout,
    steam_input_enabled: bool,
    cfg: &GameControllerConfig,
    action_sets: Option<&ActionSetContext>,
    deadzone: DeadzoneReadback,
) -> (ControllerLayoutSummarySpec, Vec<(ControllerBindingSection, SteamRowAction)>) {
    let mut rows = Vec::new();
    let mut actions = Vec::new();

    // Buttons
    rows.push(BindingRowSpec::new(
        ControllerBindingSection::Buttons,
        "ABXY",
        t!("Face button labels"),
        face_layout_label(face_layout),
        Some(t!("Toggle").to_owned()),
    ));
    actions.push((ControllerBindingSection::Buttons, SteamRowAction::ToggleFaceLayout));

    rows.push(BindingRowSpec::new(
        ControllerBindingSection::Buttons,
        "PAD",
        t!("Virtual controller target"),
        target_row_value,
        Some(t!("Cycle").to_owned()),
    ));
    actions.push((ControllerBindingSection::Buttons, SteamRowAction::CycleVirtualTarget));

    // D-Pad: the document supplies the displayed binding, never a hard-coded
    // default direction or a claim that the game has already applied it.
    let dpad = DpadRows::from_context(action_sets, cfg);
    for (i, glyph) in ["↑", "↓", "←", "→"].into_iter().enumerate() {
        rows.push(BindingRowSpec::new(
            ControllerBindingSection::Dpad,
            glyph,
            [t!("D-Pad Up"), t!("D-Pad Down"), t!("D-Pad Left"), t!("D-Pad Right")][i],
            dpad.bindings[i].clone(),
            Some(dpad.behavior.clone()),
        ));
        actions.push((ControllerBindingSection::Dpad, SteamRowAction::InspectDpad(i)));
    }

    // Triggers
    rows.push(BindingRowSpec::new(
        ControllerBindingSection::Triggers,
        "LT/RT",
        t!("Trigger response curve"),
        shown_curve(Some(&cfg)).label(),
        Some(t!("Cycle").to_owned()),
    ));
    actions.push((ControllerBindingSection::Triggers, SteamRowAction::CycleTriggerCurve));

    // Joysticks
    rows.push(BindingRowSpec::new(
        ControllerBindingSection::Joysticks,
        "LS/RS",
        t!("Stick deadzone"),
        deadzone.label(),
        Some(t!("Cycle").to_owned()),
    ));
    actions.push((ControllerBindingSection::Joysticks, SteamRowAction::CycleStickDeadzone));

    // Back Paddles (L4 / R4 / L5 / R5)
    for (idx, (glyph, label, mapped)) in [
        ("L4", t!("Left Rear Upper"), RearKey::L4.mapping(cfg)),
        ("R4", t!("Right Rear Upper"), RearKey::R4.mapping(cfg)),
        ("L5", t!("Left Rear Lower"), RearKey::L5.mapping(cfg)),
        ("R5", t!("Right Rear Lower"), RearKey::R5.mapping(cfg)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = BindingRowSpec::new(
            ControllerBindingSection::BackPaddles,
            glyph,
            label,
            preset_action_label(mapped),
            Some(t!("Edit commands").to_owned()),
        );
        row.is_modified = mapped != "Unbound";
        rows.push(row);
        actions.push((
            ControllerBindingSection::BackPaddles,
            SteamRowAction::CycleBackPaddle(idx),
        ));
    }

    // Gyro
    let mut gyro_row = BindingRowSpec::new(
        ControllerBindingSection::Gyro,
        "GYRO",
        t!("Gyro behavior"),
        cfg.gyro_behavior.label(),
        Some(t!("Cycle").to_owned()),
    );
    gyro_row.is_modified = cfg.gyro_behavior != GyroBehaviorMode::Inherit;
    rows.push(gyro_row);
    actions.push((ControllerBindingSection::Gyro, SteamRowAction::CycleGyroBehavior));

    // Action Sets + Radial Menu + Touch Menu
    rows.push(BindingRowSpec::new(
        ControllerBindingSection::ActionSets,
        "SET",
        t!("Active Action Set"),
        action_sets.map(|ctx| ctx.label(cfg)).unwrap_or_else(|| t!("Unknown").into()),
        Some("LB / RB".to_owned()),
    ));
    actions.push((ControllerBindingSection::ActionSets, SteamRowAction::CycleActionSet));

    let mut radial_row = BindingRowSpec::new(
        ControllerBindingSection::ActionSets,
        "RAD",
        t!("Radial menu"),
        cfg.radial_menu.summary(),
        Some(t!("4-8 slots").to_owned()),
    );
    radial_row.is_modified = cfg.radial_menu.enabled;
    rows.push(radial_row);
    actions.push((
        ControllerBindingSection::ActionSets,
        SteamRowAction::CycleRadialMenuCount,
    ));

    if cfg.radial_menu.enabled {
        for (idx, slot) in cfg.radial_menu.slots.iter().enumerate() {
            rows.push(BindingRowSpec::new(
                ControllerBindingSection::ActionSets,
                format!("R{}", idx + 1),
                format!("{} #{}", t!("Radial menu"), idx + 1),
                preset_action_label(slot),
                Some(t!("Cycle").to_owned()),
            ));
            actions.push((
                ControllerBindingSection::ActionSets,
                SteamRowAction::CycleRadialMenuSlot(idx),
            ));
        }
    }

    let mut touch_row = BindingRowSpec::new(
        ControllerBindingSection::ActionSets,
        "TCH",
        t!("Touch menu"),
        cfg.touch_menu.summary(),
        Some(t!("4-8 slots").to_owned()),
    );
    touch_row.is_modified = cfg.touch_menu.enabled;
    rows.push(touch_row);
    actions.push((
        ControllerBindingSection::ActionSets,
        SteamRowAction::CycleTouchMenuCount,
    ));

    if cfg.touch_menu.enabled {
        for (idx, slot) in cfg.touch_menu.slots.iter().enumerate() {
            rows.push(BindingRowSpec::new(
                ControllerBindingSection::ActionSets,
                format!("T{}", idx + 1),
                format!("{} #{}", t!("Touch menu"), idx + 1),
                preset_action_label(slot),
                Some(t!("Cycle").to_owned()),
            ));
            actions.push((
                ControllerBindingSection::ActionSets,
                SteamRowAction::CycleTouchMenuSlot(idx),
            ));
        }
    }

    let spec = ControllerLayoutSummarySpec {
        game_title,
        active_template_name,
        target_device_label: active_target.label().to_owned(),
        steam_input_enabled,
        gyro_supported: active_target.is_motion_capable(),
        action_set_names: action_sets.filter(|ctx|ctx.selected(cfg).is_some()).map(|ctx| ctx.sets.iter().map(|set| summary_caption(&set.title)).collect()).unwrap_or_default(),
        active_action_set: action_sets.and_then(|ctx|ctx.selected(cfg)).unwrap_or(0),
        binding_rows: rows,
    };
    (spec, actions)
}

fn build_action_layer_engine(layout: &GameControllerLayout) -> ActionLayerEngine {
    let mut base = ActionSet::new("Default");
    for binding in layout.effective_bindings() {
        let input_id = format!("{:?}", binding.source).to_ascii_lowercase();
        let action_id = format!("{:?}", binding.mode);
        base.bind(input_id, ActionBinding::regular(action_id));
    }
    if layout.effective_gyro_enabled() {
        let gyro_layer = ActionLayer::new("GyroAim").with_binding(
            "gyro",
            ActionBinding::new("GyroAim", ActivatorKind::LongPress { hold_ms: 150 }),
        );
        base.add_layer(gyro_layer);
    }
    if layout.effective_nintendo_face_swap() {
        let nintendo_layer = ActionLayer::new("NintendoABXY").with_binding(
            "facebuttons",
            ActionBinding::regular("NintendoSwappedFaceButtons"),
        );
        base.add_layer(nintendo_layer);
    }
    let mut engine = ActionLayerEngine::new();
    engine.register_action_set(base);
    if layout.effective_gyro_enabled() {
        let _ = engine.push_layer("GyroAim");
    }
    if layout.effective_nintendo_face_swap() {
        let _ = engine.push_layer("NintendoABXY");
    }
    engine
}

fn template_back_paddles_summary(paddles: templates::BackPaddleSnapshot) -> String {
    let [l4, r4, l5, r5] = [paddles.l4, paddles.r4, paddles.l5, paddles.r5]
        .map(|action| preset_action_label(action.label()));
    format!("L4: {l4}   R4: {r4}   L5: {l5}   R5: {r5}")
}

fn action_layers_summary(layout: &GameControllerLayout) -> String {
    let engine = build_action_layer_engine(layout);
    let binding_count = engine
        .active_action_set()
        .map(|s| s.bindings.len())
        .unwrap_or(0);
    let layers = engine.layer_stack().as_slice();
    let layer_list = if layers.is_empty() {
        t!("None").to_owned()
    } else {
        layers.join(" → ")
    };
    t!("Action Set Default · {binding_count} bindings · Active Layers: {layer_list} · Overrides: {overrides}",
        binding_count = binding_count, layer_list = layer_list, overrides = layout.binding_overrides.len())
}

// Legacy app-only evidence is retained solely for its existing storage
// unit tests. Production chooser evidence must come from scoped records.
#[cfg(test)]
fn template_snapshot_badge(
    store: &templates::GameControllerLayoutStore,
    app_id: AppId,
    template: ControllerTemplateId,
) -> (&'static str, &'static str) {
    // layout_for() materializes a default for the editor. The template list
    // only marks a snapshot actually present in the store for this game.
    if store
        .get(app_id)
        .is_some_and(|layout| layout.app_id == app_id && layout.template_id == template)
    {
        (icons::CHECK, t!("Saved"))
    } else {
        (icons::CONTROLLER, "")
    }
}

fn apply_template_snapshot(
    store: &mut templates::GameControllerLayoutStore,
    app_id: AppId,
    template_id: ControllerTemplateId,
) -> Result<Option<GameControllerLayout>, templates::LayoutIoError> {
    let previous = store.get(app_id).cloned();
    store.select_template(app_id, template_id)?;
    Ok(previous)
}

fn revert_template_snapshot(
    store: &mut templates::GameControllerLayoutStore,
    app_id: AppId,
    previous: Option<GameControllerLayout>,
) -> Result<(), templates::LayoutIoError> {
    match previous {
        Some(layout) => store.set_layout(layout),
        None => {
            store.remove_layout(app_id);
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TemplateSnapshotFailure {
    Read,
    Invalid,
    Write,
}

impl TemplateSnapshotFailure {
    fn message(self) -> &'static str {
        match self {
            Self::Read => t!("Could not read layout snapshots or their format is unsupported. The file was not overwritten."),
            Self::Invalid => t!("This layout snapshot could not be applied. Nothing was saved."),
            Self::Write => t!("Could not save layout snapshots. You can retry."),
        }
    }
}

fn load_template_snapshot_for_write(
    load: impl FnOnce() -> (templates::GameControllerLayoutStore, templates::LayoutLoadStatus),
) -> Result<templates::GameControllerLayoutStore, TemplateSnapshotFailure> {
    let (store, status) = load();
    match status {
        templates::LayoutLoadStatus::Loaded | templates::LayoutLoadStatus::Missing => Ok(store),
        // The loader's default is useful for display, never as a replacement
        // for an unreadable, rejected or unsupported existing document.
        templates::LayoutLoadStatus::CorruptFallback => Err(TemplateSnapshotFailure::Read),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum R5Page {
    Menu,
    Main,
    Trigger,
    Sub,
    Timing,
}

impl R5Page {
    fn parent(self) -> Option<Self> {
        if self == Self::Menu {
            None
        } else {
            Some(Self::Menu)
        }
    }

    fn gap9_row(self) -> Option<usize> {
        match self {
            Self::Trigger => Some(0),
            Self::Main => Some(1),
            Self::Sub => Some(5),
            Self::Timing => Some(6),
            Self::Menu => None,
        }
    }
}

#[derive(Clone, Copy)]
enum R5Edit {
    Open(R5Page),
    Main(R5Button),
    Press(R5Press),
    Sub(R5Button),
    MainDelay(i32),
    MainDuration(i32),
    Delay(i32),
    Duration(i32),
    Restore,
}

impl R5Edit {
    fn apply(self, p: &mut R5Program) {
        fn step(v: u16, delta: i32, min: i32) -> u16 {
            (i32::from(v) + delta).clamp(min, i32::from(R5Program::MAX_MS)) as u16
        }
        match self {
            Self::Main(v) => p.main = v,
            Self::Press(v) => p.press = v,
            Self::Sub(v) => p.sub = v,
            Self::MainDelay(d) => p.main_delay_ms = step(p.main_delay_ms, d, 0),
            Self::MainDuration(d) => p.main_duration_ms = step(p.main_duration_ms, d, 0),
            Self::Delay(d) => p.delay_ms = step(p.delay_ms, d, 0),
            Self::Duration(d) => p.duration_ms = step(p.duration_ms, d, 50),
            Self::Open(_) | Self::Restore => {}
        }
    }
}

/// Semantic gamepad clusters; unsupported analog triggers are not binding targets.
/// Every cell represents one existing Aurora R5 command and returns its original edit.
fn gap4_r5_cell(button: R5Button) -> (usize, usize) {
    use R5Button::*;
    match button {
        LB => (0,0), L3 => (0,1), Up => (0,2), Left => (0,3), Right => (0,4),
        Down => (0,5), Back => (0,6), Unbound => (1,6),
        RB => (2,0), R3 => (2,1), Y => (2,2), X => (2,3), B => (2,4),
        A => (2,5), Start => (2,6),
    }
}

fn gap4_r5_rect(board: Rect, unit: f32, button: R5Button) -> Rect {
    let (col, row) = gap4_r5_cell(button);
    let col_width = board.width()*0.255;
    let x = board.left() + (board.width()-col_width)*0.5*col as f32;
    Rect::from_min_size(pos2(x, board.top()+row as f32*68.0*unit), vec2(col_width, 60.0*unit))
}

/// Draw our own abstract controller diagram from primitives. No vendor art,
/// sampled pixels or clickable placeholders; actual actions live in the side columns.
fn gap4_r5_legend(ui: &Ui, board: Rect, unit: f32) {
    use egui::{Align2, Color32, Stroke, StrokeKind};
    let p = ui.painter().with_clip_rect(board.intersect(ui.clip_rect()));
    let center = pos2(board.center().x, board.top()+197.0*unit);
    let body = Rect::from_center_size(center, vec2(board.width()*0.37,208.0*unit));
    let outline = Color32::from_rgb(103,113,127);
    p.rect_stroke(body, paint::radius(52.0*unit), Stroke::new(2.0*unit,outline), StrokeKind::Inside);
    let ink = Color32::from_rgb(207,214,223);
    let left = pos2(body.left()+body.width()*0.24,center.y);
    let right = pos2(body.right()-body.width()*0.24,center.y);
    for (offset,mark) in [(vec2(0.0,-24.0),"Y"),(vec2(-24.0,0.0),"X"),(vec2(24.0,0.0),"B"),(vec2(0.0,24.0),"A")] {
        let c = right+offset*unit;
        p.circle_stroke(c,12.0*unit,Stroke::new(1.5*unit,outline));
        p.text(c,Align2::CENTER_CENTER,mark,w::font(16.0*unit),ink);
    }
    p.line_segment([left-vec2(26.0*unit,0.0),left+vec2(26.0*unit,0.0)],Stroke::new(8.0*unit,outline));
    p.line_segment([left-vec2(0.0,26.0*unit),left+vec2(0.0,26.0*unit)],Stroke::new(8.0*unit,outline));
    let label = t!("LT / RT: not bindable");
    paint::line(&p,pos2(center.x,body.bottom()+32.0*unit),Align2::CENTER_CENTER,label,
        w::font(21.0*unit),ink,body.width());
}

#[cfg(test)]
mod w195_gap4_r5 {
    use super::*;
    #[test]
    fn w195_gap4_board_maps_all_real_commands_once_and_separates_hits() {
        let board=Rect::from_min_size(pos2(85.0,47.0),vec2(1390.0,468.0));
        let mut rects=Vec::new();
        for button in R5Button::ALL {
            let rect=gap4_r5_rect(board,1.0,button);
            assert!(board.contains_rect(rect) && rect.is_positive());
            assert!(rects.iter().all(|other| !rect.intersects(*other)));
            rects.push(rect);
        }
        assert_eq!(rects.len(),15);
        assert_eq!(gap4_r5_cell(R5Button::LB),(0,0));
        assert_eq!(gap4_r5_cell(R5Button::RB),(2,0));
        assert_eq!(gap4_r5_cell(R5Button::Unbound),(1,6));
    }
    #[test]
    fn w195_gap4_board_preserves_primary_and_secondary_binding_actions() {
        let program=r5_effective(&GameControllerConfig::default());
        for page in [R5Page::Main,R5Page::Sub] {
            let rows=r5_rows(page,program);
            assert_eq!(rows.len(),R5Button::ALL.len());
            for (b,(_,selected,edit)) in R5Button::ALL.iter().zip(rows) {
                let mut p=program;
                edit.apply(&mut p);
                if page==R5Page::Main {
                    assert_eq!((p.main,p.sub),(*b,program.sub));
                    assert_eq!(!selected.is_empty(),*b==program.main);
                } else {
                    assert_eq!((p.main,p.sub),(program.main,*b));
                    assert_eq!(!selected.is_empty(),*b==program.sub);
                }
            }
        }
    }
}

fn r5_press_label(v: R5Press) -> &'static str {
    match v {
        R5Press::Regular => t!("Regular press"),
        R5Press::Double => t!("Double press (300 ms)"),
        R5Press::Long => t!("Long press (500 ms)"),
        R5Press::Start => t!("Start press"),
        R5Press::Release => t!("Release press"),
        R5Press::ChordLb => t!("Chord: LB + R5"),
    }
}

// UI/overview order differs from SDL's [R4,L4,R5,L5]. Never index the runtime array by UI slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RearKey { L4, R4, L5, R5 }
impl RearKey {
    const UI: [Self; 4] = [Self::L4, Self::R4, Self::L5, Self::R5];
    fn at(slot: usize) -> Option<Self> { Self::UI.get(slot).copied() }
    fn card(self) -> usize { match self { Self::L4 => 10, Self::R4 => 11, Self::L5 => 12, Self::R5 => 13 } }
    fn label(self) -> &'static str { match self { Self::L4 => "L4", Self::R4 => "R4", Self::L5 => "L5", Self::R5 => "R5" } }
    fn legacy(self, cfg: &GameControllerConfig) -> &str { match self {
        Self::L4 => &cfg.back_paddles.l4, Self::R4 => &cfg.back_paddles.r4,
        Self::L5 => &cfg.back_paddles.l5, Self::R5 => &cfg.back_paddles.r5,
    } }
    fn program(self, cfg: &GameControllerConfig) -> Option<R5Program> {
        let programs = cfg.active_rear_programs();
        match self { Self::L4 => programs.l4, Self::R4 => programs.r4, Self::L5 => programs.l5, Self::R5 => programs.r5 }
    }
    fn program_supported(self, cfg: &GameControllerConfig) -> bool {
        match self.program(cfg) {
            Some(p) => p.bounded() == p,
            None => self.legacy(cfg).trim().eq_ignore_ascii_case("Unbound")
                || R5Button::from_legacy(self.legacy(cfg)) != R5Button::Unbound,
        }
    }
    fn mapping(self, cfg: &GameControllerConfig) -> &str {
        self.program(cfg).map(|p| p.main.label()).unwrap_or_else(|| self.legacy(cfg))
    }
    fn effective(self, cfg: &GameControllerConfig) -> R5Program {
        self.program(cfg).unwrap_or_else(|| R5Program {
            main: R5Button::from_legacy(self.legacy(cfg)), ..Default::default()
        }).bounded()
    }
    fn set(self, cfg: &mut GameControllerConfig, v: Option<R5Program>) {
        match self {
            Self::L4 => cfg.rear_programs.l4 = v, Self::R4 => cfg.rear_programs.r4 = v,
            Self::L5 => cfg.rear_programs.l5 = v,
            Self::R5 => { cfg.r5_program = v; cfg.rear_programs.r5 = None; }
        }
    }
    // Reuse the catalog's wording and replace only the physical source-key token.
    fn localized(self, label: &'static str) -> std::borrow::Cow<'static,str> {
        if self == Self::R5 || !label.contains("R5") { std::borrow::Cow::Borrowed(label) }
        else { std::borrow::Cow::Owned(label.replace("R5", self.label())) }
    }
}
fn r5_effective(cfg: &GameControllerConfig) -> R5Program { RearKey::R5.effective(cfg) }

#[cfg(test)]
fn r5_rows(page: R5Page, p: R5Program) -> Vec<(&'static str, String, R5Edit)> {
    rear_rows(RearKey::R5, page, p)
}
fn rear_menu_return_row(rows: &[(&str, String, R5Edit)], child: R5Page) -> Option<usize> {
    rows.iter().position(|(_, _, edit)| matches!(edit, R5Edit::Open(page) if *page == child))
}

fn rear_rows(rear: RearKey, page: R5Page, p: R5Program) -> Vec<(&'static str, String, R5Edit)> {
    let empty = String::new;
    match page {
        R5Page::Menu => vec![
            (
                t!("Select R5 command"),
                preset_action_label(p.main.label()).into(),
                R5Edit::Open(R5Page::Main),
            ),
            (
                t!("Press type"),
                rear.localized(r5_press_label(p.press)).into_owned(),
                R5Edit::Open(R5Page::Trigger),
            ),
            (
                t!("Add/edit subcommand"),
                preset_action_label(p.sub.label()).into(),
                R5Edit::Open(R5Page::Sub),
            ),
            (
                t!("Edit multi-binding timing"),
                format!(
                    "{}: {} ms · {}: {} ms",
                    preset_action_label(p.main.label()),
                    p.main_delay_ms,
                    preset_action_label(p.sub.label()),
                    p.delay_ms
                ),
                R5Edit::Open(R5Page::Timing),
            ),
            (
                t!("Restore previous simple R5 mapping"),
                empty(),
                R5Edit::Restore,
            ),
        ],
        R5Page::Main | R5Page::Sub => R5Button::ALL
            .into_iter()
            .map(|b| {
                let main = page == R5Page::Main;
                let selected = if main { p.main == b } else { p.sub == b };
                (
                    if b == R5Button::Unbound {
                        t!("Unbound")
                    } else {
                        b.label()
                    },
                    if selected {
                        t!("Selected").into()
                    } else {
                        empty()
                    },
                    if main {
                        R5Edit::Main(b)
                    } else {
                        R5Edit::Sub(b)
                    },
                )
            })
            .collect(),
        R5Page::Trigger => gap10_press::MODES
        .into_iter()
        .map(|v| {
            (
                r5_press_label(v),
                if p.press == v {
                    t!("Selected").into()
                } else {
                    empty()
                },
                R5Edit::Press(v),
            )
        })
        .collect(),
        R5Page::Timing => vec![
            (
                t!("Primary start: earlier"),
                format!("{} ms (−50)", p.main_delay_ms),
                R5Edit::MainDelay(-50),
            ),
            (
                t!("Primary start: later"),
                format!("{} ms (+50)", p.main_delay_ms),
                R5Edit::MainDelay(50),
            ),
            (
                t!("Primary duration: shorter"),
                format!("{} ms (−50)", p.main_duration_ms),
                R5Edit::MainDuration(-50),
            ),
            (
                t!("Primary duration: longer"),
                format!("{} ms (+50)", p.main_duration_ms),
                R5Edit::MainDuration(50),
            ),
            (
                t!("Subcommand start: earlier"),
                format!("{} ms (−50)", p.delay_ms),
                R5Edit::Delay(-50),
            ),
            (
                t!("Subcommand start: later"),
                format!("{} ms (+50)", p.delay_ms),
                R5Edit::Delay(50),
            ),
            (
                t!("Subcommand duration: shorter"),
                format!("{} ms (−50)", p.duration_ms),
                R5Edit::Duration(-50),
            ),
            (
                t!("Subcommand duration: longer"),
                format!("{} ms (+50)", p.duration_ms),
                R5Edit::Duration(50),
            ),
        ],
    }
}

// Publish a new R5 program to memory only after a successful disk write.
// All edits are scoped to a real game and do not alter legacy paddle labels.
fn save_r5_to(
    store: &mut GameControllerConfigStore,
    app_id: AppId,
    program: Option<R5Program>,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    save_rear_to(store, app_id, RearKey::R5, program, write)
}

fn save_rear_to(
    store: &mut GameControllerConfigStore, app_id: AppId, key: RearKey, program: Option<R5Program>,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    let mut next = store.clone();
    let mut cfg = next.get(app_id);
    if app_id == 0 || !cfg.extended_buttons_enabled { return false; }
    let program = program.map(R5Program::bounded);
    // A shell-only simple mapping cannot be converted into an empty virtual main by
    // a subcommand/press/timing edit. An explicit new gamepad primary is still allowed.
    if !key.program_supported(&cfg) && program.is_some_and(|p| p.main == R5Button::Unbound) {
        return false;
    }
    if key.program(&cfg) != program { cfg.action_set_only = false; }
    key.set(&mut cfg, program);
    if !next.set(app_id, cfg) || write(&next).is_err() {
        return false;
    }
    *store = next;
    true
}

/// Clone before publishing. A cancelled menu never calls this; a failed write keeps the old mode.
fn save_gyro_to(store: &mut GameControllerConfigStore, app_id: AppId, mode: GyroBehaviorMode,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>) -> bool {
    if app_id == 0 { return false; }
    let mut next = store.clone();
    let mut cfg = next.get(app_id);
    if cfg.gyro_behavior == mode { return true; }
    cfg.gyro_behavior = mode;
    cfg.action_set_only = false;
    if !next.set(app_id, cfg) || write(&next).is_err() { return false; }
    *store = next;
    true
}

/// Pure legacy-timeline regression seam; production uses the physical-key ticket below.
#[cfg(test)]
fn gap11_edit_to(
    store: &mut GameControllerConfigStore, app_id: AppId, reviewed: R5Program, edit: R5Edit,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    if app_id == 0 || reviewed != r5_effective(&store.get(app_id)) { return false; }
    let mut next = reviewed;
    match edit {
        R5Edit::MainDelay(_) | R5Edit::MainDuration(_) | R5Edit::Delay(_) | R5Edit::Duration(_) => edit.apply(&mut next),
        _ => return false,
    }
    let next = next.bounded();
    next == reviewed || save_r5_to(store, app_id, Some(next), write)
}

#[derive(Clone,Copy)]
enum RearSave { Program(Option<R5Program>), R5Unbound, Simple(&'static str) }

// An explicit Unbound selection in a scoped bank is not mere navigation,
// even when the inherited effective command already happens to be empty.
// Keep other same-value picks and original editor return behavior intact.
fn apply_rear_edit(
    picker: &mut Picker, page: R5Page, program: R5Program, edit: R5Edit,
    scoped_r5: Option<R5BankOverride>, write: impl FnOnce(RearSave) -> bool,
) {
    if let Some(choice) = scoped_r5
        && matches!(edit, R5Edit::Main(R5Button::Unbound) | R5Edit::Sub(R5Button::Unbound))
    {
        let mut next = program;
        edit.apply(&mut next);
        let next = next.bounded();
        if next.main == R5Button::Unbound && next.sub == R5Button::Unbound {
            if choice != R5BankOverride::Unbound && !write(RearSave::R5Unbound) {
                picker.r5_save_failed = true;
                return;
            }
            // The explicit write is confirmed (or already present); let the
            // original same-value route perform exactly its normal return.
            gap9::apply(picker, page, next, edit, |_| false);
            return;
        }
    }
    gap9::apply(picker, page, program, edit, |value| write(RearSave::Program(value)));
}

fn rear_restore_available(key: RearKey, cfg: &GameControllerConfig, app: AppId,
    scope: Option<&serde_json::Value>, displayed: &GameControllerConfig) -> bool {
    if key == RearKey::R5 && scope.is_some() {
        cfg.scoped_r5(app, scope).is_some_and(|choice| choice != R5BankOverride::Inherit)
    } else {
        key.program(displayed).is_some()
    }
}

// The old non-R5 simple picker also offered two shell choices. Keep them available
// only while the key has no program; a simple choice must never discard a subcommand.
const REAR_SHELL_CHOICES: [&str;2] = ["Screenshot", "Quick Access"];
fn save_rear_simple_to(store: &mut GameControllerConfigStore, app_id: AppId, key: RearKey, raw: &str,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>) -> bool {
    let mut cfg = store.get(app_id);
    if app_id==0 || key==RearKey::R5 || !cfg.extended_buttons_enabled || key.program(&cfg).is_some()
        || !REAR_SHELL_CHOICES.contains(&raw) { return false; }
    if key.legacy(&cfg)==raw { return true; }
    let field=match key { RearKey::L4=>&mut cfg.back_paddles.l4, RearKey::R4=>&mut cfg.back_paddles.r4,
        RearKey::L5=>&mut cfg.back_paddles.l5, RearKey::R5=>return false };
    *field=raw.to_owned(); cfg.action_set_only=false;
    let mut next=store.clone();
    if !next.set(app_id,cfg) || write(&next).is_err() { return false; }
    *store=next; true
}

fn save_scoped_rear_to(
    store: &mut GameControllerConfigStore, app: AppId, key: RearKey, program: Option<R5Program>,
    identity: &serde_json::Value, write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    use client::pads::RearProgramGroup;
    if key == RearKey::R5 {
        return save_scoped_r5_to(store, app, identity,
            program.map_or(R5BankOverride::Inherit, |p| R5BankOverride::Program(p.bounded())), write);
    }
    let mut cfg = store.get(app);
    if app == 0 || !cfg.extended_buttons_enabled { return false; }
    let Some(old) = RearProgramGroup::desired(app, &cfg.rear_program_groups, identity) else { return false; };
    let mut bank = old;
    let program = program.map(R5Program::bounded);
    if !key.program_supported(&cfg.rear_display(app, Some(identity)))
        && program.is_some_and(|p| p.main == R5Button::Unbound) { return false; }
    match key {
        RearKey::L4 => bank.l4 = program,
        RearKey::R4 => bank.r4 = program,
        RearKey::L5 => bank.l5 = program,
        RearKey::R5 => return false, // handled independently above
    }
    if !RearProgramGroup::set(app, &mut cfg.rear_program_groups, identity, old, bank) { return false; }
    cfg.action_set_only = false;
    let mut next = store.clone();
    if !next.set(app, cfg) || write(&next).is_err() { return false; }
    *store = next;
    true
}

fn save_scoped_r5_to(
    store: &mut GameControllerConfigStore, app: AppId, identity: &serde_json::Value,
    choice: R5BankOverride, write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    use client::pads::RearProgramGroup;
    let mut cfg = store.get(app);
    if app == 0 || !cfg.extended_buttons_enabled { return false; }
    let Some(old) = RearProgramGroup::desired_r5(app, &cfg.rear_program_groups, identity) else { return false; };
    if old == choice { return true; }
    if matches!(choice, R5BankOverride::Program(p) if p.main == R5Button::Unbound)
        && !RearKey::R5.program_supported(&cfg.rear_display(app, Some(identity))) {
        return false;
    }
    if !RearProgramGroup::set_r5(app, &mut cfg.rear_program_groups, identity, old, choice) {
        return false;
    }
    cfg.action_set_only = false;
    let mut next = store.clone();
    if !next.set(app, cfg) || write(&next).is_err() { return false; }
    *store = next;
    true
}

fn save_rear_expected(app_id: AppId, key: RearKey, update: RearSave,
    reviewed: &GameControllerConfig, identity: Option<&serde_json::Value>) -> bool {
    let mut guard = controller_config_store().lock().unwrap_or_else(|e| e.into_inner());
    if reviewed != &guard.get(app_id) { return false; }
    let expected = guard.clone();
    let path = controller_config_path();
    let write = |next: &GameControllerConfigStore| {
        commit_controller_config_at(&path, &expected, next)?;
        if identity.is_some() && !client::pads::RearProgramGroup::readback(
            &path, app_id, &next.get(app_id).rear_program_groups,
        ) {
            return Err(std::io::Error::other("Rear action-set bank readback differs"));
        }
        Ok(())
    };
    match (update, identity) {
        (RearSave::Program(p), Some(scope)) => save_scoped_rear_to(&mut guard, app_id, key, p, scope, write),
        (RearSave::R5Unbound, Some(scope)) if key == RearKey::R5 =>
            save_scoped_r5_to(&mut guard, app_id, scope, R5BankOverride::Unbound, write),
        (RearSave::Program(p), None) if key == RearKey::R5
            && (p.is_some() || !reviewed.rear_program_groups.iter().any(|group| group.programs.r5.is_some())) =>
            save_rear_to(&mut guard, app_id, key, p, write),
        (RearSave::Simple(raw), Some(scope)) if key.program(&reviewed.rear_display(app_id, Some(scope))).is_none() =>
            save_rear_simple_to(&mut guard, app_id, key, raw, write),
        (RearSave::Simple(raw), None) if reviewed.rear_program_groups.is_empty() =>
            save_rear_simple_to(&mut guard, app_id, key, raw, write),
        _ => false,
    }
}

fn save_rear_selection(
    app_id: AppId, key: RearKey, update: RearSave, reviewed: &GameControllerConfig,
    editor: Option<&R5EditorScope>, input: Option<&Input>, wake: Option<InputStamp>,
    displayed: Option<(&BigPicture, &Frame, &serde_json::Value)>,
) -> bool {
    if !reviewed.extended_buttons_enabled { return false; }
    let Some(editor) = editor else { return false };
    if editor.visit.game != app_id || editor.wake != wake
        || !editor.same_config_scope(&client::app_binding(app_id), reviewed)
        || !editor.owns_bank(reviewed, displayed.as_ref().map(|(_, _, bank)| *bank))
        || r5_editor_devices(&client::poll_controllers()).as_ref() != Some(&editor.devices)
    {
        return false;
    }
    let identity = if let Some((bp, f, displayed)) = displayed {
        if f.app.state.steam_id != editor.visit.owner || catalog_login(f) != editor.login { return false; }
        let Some(now) = ActionSetContext::read_for(bp, f, editor.visit, &editor.choice, editor.endpoint.as_ref()) else {
            return false;
        };
        if now.rear_identity(app_id, reviewed).as_ref() != Some(displayed) { return false; }
        Some(displayed)
    } else { None };
    let save = || save_rear_expected(app_id, key, update, reviewed, identity);
    match (input, wake) {
        (Some(source), Some(stamp)) => source.if_current(stamp, save).unwrap_or(false),
        (None, None) => save(),
        _ => false,
    }
}

/// Schematic only: an open-ended streak follows the physical hold, a dot is an edge,
/// and a closed bar is a timed window. The numeric controls below are keyboard/pad accessible.
fn r5_timeline_ui(ui: &Ui, area: Rect, s: f32, p: R5Program) {
    let p = p.bounded();
    let end = (p.main_delay_ms + p.main_duration_ms).max(p.delay_ms + p.duration_ms).max(200);
    let paint = ui.painter_at(area);
    let fg = ui.visuals().text_color();
    let frame = ui.visuals().weak_text_color();
    let accent = ui.visuals().selection.stroke.color;
    let left = area.left() + (area.width() * 0.3).min(170.0 * s);
    let right = (area.right() - 12.0 * s).max(left + s);
    let x = |ms: u16| left + (right - left) * f32::from(ms) / f32::from(end);
    let font = egui::FontId::proportional(15.0 * s);
    paint.text(pos2(left, area.top()), egui::Align2::LEFT_TOP, "0 ms", font.clone(), frame);
    paint.text(pos2(right, area.top()), egui::Align2::RIGHT_TOP, format!("{end} ms"), font.clone(), frame);
    for (index, name, button, start, duration) in [
        (0, t!("Primary"), p.main, p.main_delay_ms, p.main_duration_ms),
        (1, t!("Sub"), p.sub, p.delay_ms, p.duration_ms),
    ] {
        let y = area.top() + (36.0 + index as f32 * 28.0) * s;
        paint.text(pos2(area.left(), y), egui::Align2::LEFT_CENTER,
            format!("{name}: {}", preset_action_label(button.label())), font.clone(), fg);
        paint.line_segment([pos2(left, y), pos2(right, y)], egui::Stroke::new(s, frame));
        if button == R5Button::Unbound { continue; }
        if duration > 0 {
            paint.rect_filled(Rect::from_min_max(pos2(x(start), y - 4.0 * s),
                pos2(x(start + duration), y + 4.0 * s)), CornerRadius::same(2), accent);
        } else if matches!(p.press, R5Press::Start | R5Press::Release) {
            paint.circle_filled(pos2(x(start), y), 4.0 * s, accent);
        } else {
            let stroke = egui::Stroke::new(2.0 * s, accent);
            paint.line_segment([pos2(x(start), y), pos2(right, y)], stroke);
            for sign in [-1.0, 1.0] {
                paint.line_segment([pos2(right - 5.0 * s, y + sign * 4.0 * s), pos2(right, y)], stroke);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gap4Touch { Mode, Sensitivity }

const GAP4_TOUCH_PERCENT: [u16; 8] = [25,50,75,100,125,150,175,200];

fn gap4_touch_binding(layout: &GameControllerLayout) -> Option<templates::InputBinding> {
    layout.effective_bindings().into_iter().find(|b| b.source == templates::InputSource::RightTrackpad)
}

fn gap4_touch_selected(layout: &GameControllerLayout, page: Gap4Touch) -> Option<usize> {
    use templates::{BindingMode as M, InputSource as Source};
    let b = gap4_touch_binding(layout)?;
    match page {
        Gap4Touch::Sensitivity => GAP4_TOUCH_PERCENT.iter().position(|p|
            Some(*p)==b.sensitivity_percent.or(layout.trackpad_sensitivity_percent).or(Some(100))),
        Gap4Touch::Mode => match b.mode {
            M::Disabled => Some(0), M::AsMouse => Some(1), other =>
                layout.template_id.template().binding_for(Source::RightTrackpad)
                    .filter(|base| base.mode==other).map(|_|2),
        },
    }
}

/// Apply only the reviewed field of this game's right pad. Preserve clicks, other bindings,
/// layout name, sensitivity/mode and other games. Corrupt files never enter this transaction.
fn gap4_touch_change(store: &mut templates::GameControllerLayoutStore, id: AppId,
    expected: &GameControllerLayout, page: Gap4Touch, i: usize) -> Result<bool,()> {
    use templates::{BindingMode as M, InputSource as Source};
    let mut layout=store.layout_for(id);
    if id==0 || &layout!=expected { return Err(()); }
    let mut binding=gap4_touch_binding(&layout).ok_or(())?;
    let old=binding.clone();
    match page {
        Gap4Touch::Mode => binding.mode=match i {
            0=>M::Disabled,1=>M::AsMouse,2=>layout.template_id.template().binding_for(Source::RightTrackpad)
                .ok_or(())?.mode,_=>return Err(()),
        },
        Gap4Touch::Sensitivity => binding.sensitivity_percent=Some(*GAP4_TOUCH_PERCENT.get(i).ok_or(())?),
    }
    if old==binding || gap4_touch_selected(expected,page)==Some(i) { return Ok(false); }
    layout.set_binding_override(binding);
    store.set_layout(layout).map_err(|_|())?;
    Ok(true)
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum ReviewKind { Native(NativeSource,bool),Axis(AxisField),Stick(StickField),TriggerAnalog(TriggerField,client::pads::NativeTriggerProof),TouchMode(usize),DpadMode,Target,Face,Trigger,Deadzone,Gyro,Paddle(usize),RadialCount,TouchCount,RadialSlot(usize),TouchSlot(usize),MenuSource(NativeMenuPage),ActionSet }

impl ReviewKind {
    fn menu(self)->Option<NativeMenuPage>{
        match self {
            Self::RadialCount|Self::RadialSlot(_)=>Some(NativeMenuPage::Radial),
            Self::TouchCount|Self::TouchSlot(_)=>Some(NativeMenuPage::Touch),
            Self::MenuSource(page)=>Some(page),_=>None
        }
    }
}
fn menu_source_label(s:NativeSource)->&'static str {
    match s {NativeSource::LeftStickClick=>t!("Left Stick Click"),NativeSource::RightStickClick=>t!("Right Stick Click"),
        NativeSource::LeftPadTouch=>t!("Left Trackpad Touch"),NativeSource::RightPadTouch=>t!("Right Trackpad Touch"),_=>t!("Unavailable")}
}
fn native_menu<'a>(cfg:&'a GameControllerConfig,scope:Option<&serde_json::Value>,page:NativeMenuPage)->Option<&'a NativeMenuBinding>{
    let scope=scope?;
    cfg.native_bindings.iter().find(|g|g.scope==*scope)?.menus.get(&page)
}
/// This is a render-only projection. Legacy action-name strings stay on disk
/// for round trips but are not permission to produce a native button.
fn project_native_menu_rows(cfg:&mut GameControllerConfig,scope:Option<&serde_json::Value>){
    for page in [NativeMenuPage::Radial,NativeMenuPage::Touch]{
        let menu=native_menu(cfg,scope,page);
        let value=VirtualMenuConfig{enabled:menu.is_some(),slots:menu.map(|m|
            m.targets.iter().map(|t|t.label().to_owned()).collect()).unwrap_or_else(||vec!["Unbound".into();4])};
        match page{NativeMenuPage::Radial=>cfg.radial_menu=value,NativeMenuPage::Touch=>cfg.touch_menu=value}
    }
}
fn menu_sources(page:NativeMenuPage,scope:Option<&serde_json::Value>)->Vec<NativeSource>{
    let device=scope.and_then(|s|s.get("device"));
    let paired=device.is_some_and(|d|d.get("vendor").and_then(|n|n.as_u64())==Some(0x28de) &&
        matches!(d.get("product").and_then(|n|n.as_u64()),Some(0x1205|0x12f0)));
    page.sources().iter().copied().filter(|s|paired || matches!(s,NativeSource::LeftStickClick|NativeSource::RightStickClick)).collect()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VirtualMenuLoss {
    RemoveMenu,
    Trim { first: usize, last: usize, bound: usize },
}

fn virtual_menu_loss(
    old: Option<&NativeMenuBinding>, next: Option<&NativeMenuBinding>,
) -> Option<VirtualMenuLoss> {
    let old = old?;
    let Some(next) = next else { return Some(VirtualMenuLoss::RemoveMenu); };
    let removed = old.targets.get(next.targets.len()..)?;
    let bound = removed.iter().filter(|&&target| target != NativeTarget::Unbound).count();
    (bound > 0).then_some(VirtualMenuLoss::Trim {
        first: next.targets.len() + 1, last: old.targets.len(), bound,
    })
}

#[derive(Clone, Copy, Debug)]
struct VirtualMenuConfirm {
    choice: usize,
    loss: VirtualMenuLoss,
    opened_frame: u64,
}

fn confirm_virtual_menu_edit(
    review: VirtualMenuConfirm, selected_row: usize, frame: u64, choice: usize,
    proposal: Option<VirtualMenuLoss>,
) -> bool {
    selected_row == 1 && frame > review.opened_frame
        && choice == review.choice && proposal == Some(review.loss)
}

/// None = invalid choice; Some(None) is a proposal to remove this typed menu.
fn next_menu(kind:ReviewKind,old:Option<&NativeMenuBinding>,sources:&[NativeSource],index:usize)->Option<Option<NativeMenuBinding>>{
    match kind{
        ReviewKind::RadialCount|ReviewKind::TouchCount=>{
            if index==0{return Some(None);}
            if index>5{return None;}
            let mut next=old.cloned().unwrap_or(NativeMenuBinding{source:None,targets:vec![]});
            next.targets.resize(index+3,NativeTarget::Unbound);Some(Some(next))
        }
        ReviewKind::MenuSource(_)=>{
            let mut next=old?.clone();
            next.source=if index==0{None}else{Some(*sources.get(index-1)?)};Some(Some(next))
        }
        ReviewKind::RadialSlot(i)|ReviewKind::TouchSlot(i)=>{
            let mut next=old?.clone();*next.targets.get_mut(i)?=*NativeTarget::CHOICES.get(index)?;Some(Some(next))
        }
        _=>None
    }
}

impl AxisField {
    fn options(self,t:ScopedAxisTuning)->(Vec<String>,usize){
        if self.is_gain(){
            ((25..=200).map(|v|format!("{v}%")).collect(), self.gain(t).checked_sub(25)
                .filter(|&i|i<=175).map_or(usize::MAX,usize::from))
        }else{(vec![t!("Off").into(),t!("On").into()],usize::from(self.inverted(t)))}
    }
    fn index_for(self,value:u16)->Option<usize>{
        if self.is_gain(){(25..=200).contains(&value).then(||usize::from(value-25))}
        else{(value<=1).then_some(usize::from(value))}
    }
    fn current(self,t:ScopedAxisTuning)->String{
        if self.is_gain(){format!("{}%",self.gain(t))}else if self.inverted(t){t!("On").into()}else{t!("Off").into()}
    }
    fn next(self,t:ScopedAxisTuning,index:usize)->Option<ScopedAxisTuning>{
        let mut next=t;
        if self.is_gain(){
            let value=u16::try_from(index).ok()?.checked_add(25)?;
            if value>200{return None;}
            if self==Self::StickGain{next.right_stick_gain_pct=value;}else{next.right_pad_gain_pct=value;}
        }else{
            let value=match index{0=>false,1=>true,_=>return None};
            if self==Self::StickInvert{next.right_stick_invert_y=value;}else{next.right_pad_invert_y=value;}
        }
        next.valid().then_some(next)
    }
}

const NATIVE_DPAD_CHOICES:[NativeDpadMode;3]=[NativeDpadMode::Unchanged,NativeDpadMode::FourWay,NativeDpadMode::Combined];
fn native_dpad_mode_label(mode:NativeDpadMode)->&'static str{
    match mode{
        NativeDpadMode::Unchanged=>t!("Use layout default"),
        NativeDpadMode::FourWay=>t!("Four-way priority"),
        NativeDpadMode::Combined=>t!("Combined directions"),
    }
}
fn scoped_dpad_saved(cfg:&GameControllerConfig,id:AppId,identity:Option<&serde_json::Value>)->Option<NativeDpadMode>{
    NativeAxisGroup::desired(id,&cfg.native_axes,identity?).map(|v|v.dpad_mode)
}
#[derive(Clone,Copy)]
enum ReviewOrigin {
    Card(usize, &'static str, usize),
    Row(usize, usize, bool),
    Stage(&'static str),
    OverviewAxis(AxisField),
    OverviewActionSet(Id),
    EditorActionSetGear(Id),
}
impl ReviewOrigin {
    fn id(self,scope:Visit,epoch:u64)->Id {
        match self {
            Self::Card(tab,tag,idx)=>Id::unique(("bp-steam-cfg-card",scope.owner,scope.game,scope.opened,epoch,tab,tag,idx)),
            Self::Stage(tag)=>Id::unique(("bp-stage2-ctrl",scope.owner,scope.game,scope.opened,epoch,tag)),
            Self::OverviewAxis(field)=>crate::bigpicture::steam_ui::controller::overview_axis_id(scope.game,field),
            Self::OverviewActionSet(proof) =>
                crate::bigpicture::steam_ui::controller::overview_action_set_id(scope.game, Some(proof)),
            Self::EditorActionSetGear(proof) =>
                Id::unique(("bp-editor-action-set-gear", scope.owner, scope.game, scope.opened, epoch, proof)),
            Self::Row(sec,idx,gear)=>{
                let id=Id::unique(("bp-steam-ctrl-row",scope.owner,scope.game,scope.opened,epoch,sec,idx));
                if gear {id.with("gap4-gear")}else{id}
            }
        }
    }
}
/// Capture a layout/roster snapshot once on opening, and verify it again on apply.
fn native_ui_scope(bp:&BigPicture,f:&Frame,visit:Visit,saved:&BindingChoice,cfg:&GameControllerConfig,
    roster:&[CalDevice],endpoint:Option<&NativeEndpoint>)->Option<serde_json::Value>{
    if !editable_key_source(saved) || visit.game==0 || model::account_id(visit.owner)==0 ||
        f.app.state.steam_id!=visit.owner || f.app.state.phase!=client::state::Phase::LoggedIn ||
        client::app_binding(visit.game)!=*saved {return None;}
    let ctx=ActionSetContext::read_for(bp,f,visit,saved,endpoint)?;
    let device=ctx.device.as_ref()?;
    if roster.iter().filter(|d|*d==device).count()!=1 || ctx.scope.get("device").is_none(){return None;}
    if client::STANDALONE_ARM && ctx.endpoint.is_none(){return None;}
    if let Some(i)=ctx.selected(cfg){return ctx.identity(i);}
    Some(ctx.scope)
}
/// Exact IMU endpoint preference, extended only by a proven unique selected base set.
fn gyro_ui_scope(bp:&BigPicture,f:&Frame,visit:Visit,saved:&BindingChoice,endpoint:&NativeEndpoint)->Option<serde_json::Value>{
    gyro_ui_scopes(bp,f,visit,saved,endpoint).map(|(scope,_)|scope)
}
fn gyro_ui_scopes(bp:&BigPicture,f:&Frame,visit:Visit,saved:&BindingChoice,endpoint:&NativeEndpoint)
    ->Option<(serde_json::Value,Vec<serde_json::Value>)>{
    use sha2::{Digest,Sha256};
    if !client::STANDALONE_ARM || visit.game==0 || !editable_key_source(saved)
        || f.app.state.steam_id!=visit.owner || f.app.state.phase!=client::state::Phase::LoggedIn
        || client::app_binding(visit.game)!=*saved{return None;}
    let install=super::controller_view::selected_installation(bp,f,visit.game)?;
    let actor_login=if f.app.state.online(){f.app.state.launch_epoch}else{0};
    let stamp=(f.app.qam_identity_epochs().0,client::preferences_revision(),client::ActionSetSummary::selection_revision(visit.game));
    let doc=selected_action_document(bp,f,visit,saved)?;
    let digest=format!("{:x}",Sha256::digest(doc.write().as_bytes()));
    let identity=client::pads::scoped_gyro_editor_scope(visit.owner,actor_login,visit.game,saved,&digest,&install.path,endpoint)?;
    if stamp!=(f.app.qam_identity_epochs().0,client::preferences_revision(),client::ActionSetSummary::selection_revision(visit.game))
        || (if f.app.state.online(){f.app.state.launch_epoch}else{0})!=actor_login
        || super::controller_view::selected_installation(bp,f,visit.game).as_ref()!=Some(&install)
        || client::app_binding(visit.game)!=*saved{return None;}
    let cfg=controller_config(visit.game);
    let parent=gyro_scope::scope_for_document(identity,&doc,&cfg)?;
    let targets=gyro_scope::edit_targets(&parent,&doc,&cfg);
    Some((parent,targets))
}
/// Read-only config snapshot for the existing bounded View Layout reader.
/// Cold read never initializes the mutable editor store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedGyroViewConfig(GameControllerConfig);

pub(super) fn saved_gyro_view_config(id:AppId)->Result<Option<SavedGyroViewConfig>,()>{
    if id==0{return Err(());}
    if let Some(store)=CONTROLLER_CONFIG_STORE.get(){
        let guard=store.try_lock().map_err(|_| ())?;
        return Ok(saved_record_from(&guard,id)?.map(SavedGyroViewConfig));
    }
    let revision=client::preferences_revision();
    let cold=read_controller_config_strict(&client::store::config_dir_for_read().join(CONTROLLER_CONFIG_FILENAME)).map_err(|_| ())?;
    let cfg=saved_record_from(&cold,id)?;
    if revision!=client::preferences_revision(){return Err(());}
    if let Some(store)=CONTROLLER_CONFIG_STORE.get(){
        let guard=store.try_lock().map_err(|_| ())?;
        if saved_record_from(&guard,id)?!=cfg{return Err(());}
    }
    Ok(cfg.map(SavedGyroViewConfig))
}

// Nonblocking check for an existing cold absence or saved record. A failed
// authoritative read retires the worker result even if its old bytes match.
pub(super) fn saved_view_record_current(id:AppId,record:Option<&SavedGyroViewConfig>)->bool{
    id!=0 && CONTROLLER_CONFIG_STORE.get().is_none_or(|store|
        store.try_lock().ok().is_some_and(|guard|
            saved_record_from(&guard,id).is_ok_and(|current|
                current.as_ref()==record.map(|cfg| &cfg.0))))
}


impl SavedGyroViewConfig {
    pub(super) fn rear_not_saved(&self)->bool { self.0.action_set_only }

    fn still_current(&self,id:AppId)->bool{
        // The read worker captured the cold existing file. If a live store
        // was initialized since, it must still agree, never render its old
        // snapshot over a changed or busy authoritative editor entry.
        saved_view_record_current(id,Some(self))
    }
}

fn saved_gyro_projection(id:AppId,cfg:&GameControllerConfig,scope:serde_json::Value)->Option<SavedGyroView>{
    // Device-only legacy rows are inherited below, never mistaken for a
    // selected base-set identity, and a missing row is not a saved Inherit.
    if scope.get("gyro_set_version").and_then(|v|v.as_u64())!=Some(1){return None;}
    NativeAxisGroup::desired(id,&cfg.native_axes,&scope)?;
    let direct=cfg.native_axes.iter().find(|g|g.scope==scope).map(|g|g.tuning);
    let base=client::pads::gyro_device_scope(&scope)?;
    let inherited_device=cfg.native_axes.iter().find(|g|g.scope==base)
        .map(|g|g.tuning.gyro_mode).filter(|mode|*mode!=ScopedGyroMode::Inherit);
    Some(SavedGyroView{scope,direct,inherited_device})
}

/// Read only the same chosen endpoint, authenticated document and current
/// real selected base set used by the edit path. A sole endpoint is accepted
/// only by gyro_overview's existing unique proof; no first-device fallback.
pub(super) fn gyro_saved_view_scope(bp:&BigPicture,f:&Frame,id:AppId,
    source:&ResolvedGyroViewDocument,config:&SavedGyroViewConfig)->Option<SavedGyroView>{
    if !client::STANDALONE_ARM || !f.app.state.online(){return None;}
    let visit=visit(bp,f,id)?;
    let saved=client::app_binding(id);
    if !editable_key_source(&saved){return None;}
    let install=super::controller_view::selected_installation(bp,f,id)?;
    let stamp=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id));
    let selected=bp.settings.layout.gyro_native_endpoint.as_ref();
    let endpoint=selected_gyro_endpoint(&client::poll_controllers(),selected)?;
    let base=client::pads::scoped_gyro_editor_scope(visit.owner,stamp.0,id,&saved,&source.digest,&install.path,&endpoint)?;
    let cfg=&config.0;
    let mut identities=cfg.action_set_history.clone();
    if let Some(scope)=cfg.action_set_scope.as_ref().filter(|scope|!identities.contains(scope)){
        identities.push(scope.clone());
    }
    let exact=client::pads::selected_gyro_scope_for_review(&base,&source.document,&source.sets,&identities,&cfg.native_axes)?;
    // A reconstructed selection before the explicit current-source review
    // is useful only for opening that review, never a saved positive readout.
    if client::pads::gyro_source_review_pending(&cfg.native_axes,&exact){return None;}
    let result=saved_gyro_projection(id,cfg,exact)?;
    if !config.still_current(id) || stamp!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,
        client::preferences_revision(),client::ActionSetSummary::selection_revision(id))
        || f.app.state.steam_id!=visit.owner || !f.app.state.online()
        || client::app_binding(id)!=saved
        || super::controller_view::selected_installation(bp,f,id).as_ref()!=Some(&install)
        || selected_gyro_endpoint(&client::poll_controllers(),selected).as_ref()!=Some(&endpoint)
        || client::pads::scoped_gyro_editor_scope(visit.owner,stamp.0,id,&saved,&source.digest,&install.path,&endpoint).as_ref()!=Some(&base){
        return None;
    }
    Some(result)
}

// This is the same effective saved bank used by the overview, not a
// template's suggested bindings or a claim that the pad emitted input.
fn saved_rear_view_projection(id: AppId, saved: &BindingChoice, cfg: &GameControllerConfig,
    identity: Option<&serde_json::Value>, digest: Option<&str>, device_key: Option<String>) -> Option<EffectiveRearView> {
    if id == 0 || device_key.as_ref().is_some_and(|key| key.is_empty())
        || (identity.is_some() && device_key.is_none())
        || !rear_bank_reviewable(id, saved, cfg, identity) { return None; }
    let preset = match (identity, digest) {
        (Some(identity), Some(digest)) if !digest.is_empty()
            && identity.get("game").and_then(|v|v.as_u64()) == Some(u64::from(id))
            && identity.get("layout_sha256").and_then(|v|v.as_str()) == Some(digest)
            && identity.get("choice").and_then(|v|serde_json::from_value::<BindingChoice>(v.clone()).ok()).as_ref() == Some(saved) => {
            let index = usize::try_from(identity.get("index")?.as_u64()?).ok()?;
            let name = identity.get("set")?.as_str()?;
            if name.is_empty() { return None; }
            Some((index, name.to_owned()))
        }
        (None, None) if *saved == BindingChoice::Auto => None,
        _ => return None,
    };
    let rear = cfg.rear_display(id, identity);
    let labels = RearKey::UI.map(|key| {
        if !rear.extended_buttons_enabled { return Some(t!("Off").to_owned()); }
        if !key.program_supported(&rear) { return None; }
        let main = preset_action_label(key.mapping(&rear)).to_owned();
        Some(if let Some(program) = key.program(&rear) {
            let mut label = format!("{} · {}", main, key.localized(r5_press_label(program.press)));
            if program.sub != R5Button::Unbound {
                label.push_str(&format!(" · {}: {}", t!("Add/edit subcommand"), preset_action_label(program.sub.label())));
            }
            label
        } else { main })
    });
    let unsupported=RearKey::UI.map(|key|rear.extended_buttons_enabled && !key.program_supported(&rear));
    (labels.iter().any(Option::is_some) || unsupported.iter().any(|v|*v)).then(|| EffectiveRearView {
        digest: digest.map(str::to_owned), preset, labels, unsupported, device_key,
    })
}

#[test]
fn w52_view_effective_rear_uses_known_auto_bank_and_never_guesses_invalid_or_scoped() {
    let mut cfg = GameControllerConfig::default();
    cfg.back_paddles.l4 = "X".into();
    cfg.back_paddles.r4 = "Y".into();
    cfg.back_paddles.l5 = "Unbound".into();
    cfg.back_paddles.r5 = "A".into();
    let read = |cfg: &GameControllerConfig| saved_rear_view_projection(42, &BindingChoice::Auto,
        cfg, None, None, Some("fixture-device".into()));
    let before = cfg.clone();
    let view = read(&cfg).unwrap();
    assert_eq!(view.labels, [Some("X".into()), Some("Y".into()), Some(t!("Unbound").into()), Some("A".into())]);
    assert!(view.digest.is_none() && view.preset.is_none());
    assert_eq!(cfg, before);
    cfg.back_paddles.r4 = "unrecognized-fixture-command".into();
    assert!(read(&cfg).unwrap().labels[1].is_none());
    cfg.extended_buttons_enabled = false;
    assert!(read(&cfg).unwrap().labels.iter().all(|label| label.as_deref()==Some(t!("Off"))));
    cfg.extended_buttons_enabled = true;
    cfg.action_set_scope = Some(serde_json::json!({"index":0}));
    assert!(read(&cfg).is_none(), "no inherited legacy map over missing scoped bank");
    cfg.action_set_scope = None;
    cfg.action_set_only = true;
    assert!(read(&cfg).is_none());
    assert!(saved_rear_view_projection(0, &BindingChoice::Auto, &before, None, None, Some("fixture".into())).is_none());
    assert!(saved_rear_view_projection(42, &BindingChoice::Workshop(123), &before, None, None, Some("fixture".into())).is_none());
}

/// Exact current saved per-game rear projection for the already-authenticated
/// read-only view. The absent-source case is admitted by the host only after
/// an actual Missing result for Auto. No config initialization or extra reader.
pub(super) fn rear_saved_view_scope(bp: &BigPicture, f: &Frame, id: AppId,
    source: Option<&ResolvedGyroViewDocument>, config: &SavedGyroViewConfig) -> Option<EffectiveRearView> {
    if !client::STANDALONE_ARM || !f.app.state.online() { return None; }
    let visit = visit(bp, f, id)?;
    let saved = client::app_binding(id);
    let install = super::controller_view::selected_installation(bp, f, id)?;
    let stamp = (catalog_login(f), client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id));
    if stamp.0.0 == 0 || stamp.0.1 == 0 { return None; }
    let selected = bp.settings.layout.native_endpoint.as_ref();
    let endpoint = selected_endpoint(&client::poll_controllers(), selected);
    let cfg = &config.0;
    let base = if let Some(source) = source {
        Some(client::pads::scoped_native_editor_scope(visit.owner, stamp.0.0, id,
            &saved, &source.digest, &install.path, endpoint.as_ref()?)?)
    } else { None };
    let identity = if let (Some(source), Some(base)) = (source, base.as_ref()) {
        // Same real unique selected base as ActionSetContext::selected, not an
        // ordinal guessed from whichever diagram is currently visible.
        let exact = cfg.action_set_history.iter().rev().chain(cfg.action_set_scope.iter()).find_map(|old| {
            let index = usize::try_from(old.get("index")?.as_u64()?).ok()?;
            let set = source.sets.get(index)?;
            if set.is_layer || set.name.is_empty()
                || source.sets.iter().filter(|s| s.name == set.name).count() != 1 { return None; }
            let mut current = base.clone();
            current["set"] = serde_json::Value::String(set.name.clone());
            current["index"] = serde_json::json!(index);
            (current == *old).then_some(current)
        })?;
        client::pads::RearProgramGroup::desired(id, &cfg.rear_program_groups, &exact)?;
        Some(exact)
    } else { None };
    let result = saved_rear_view_projection(id, &saved, cfg, identity.as_ref(),
        source.map(|source| source.digest.as_str()), endpoint.as_ref().map(|endpoint| format!("{endpoint:?}")))?;
    if !config.still_current(id) || visit != self::visit(bp, f, id)?
        || stamp != (catalog_login(f), client::preferences_revision(), client::ActionSetSummary::selection_revision(id))
        || !f.app.state.online() || client::app_binding(id) != saved
        || super::controller_view::selected_installation(bp, f, id).as_ref() != Some(&install)
        || selected_endpoint(&client::poll_controllers(), selected) != endpoint {
        return None;
    }
    if let (Some(source), Some(base)) = (source, base.as_ref()) {
        if client::pads::scoped_native_editor_scope(visit.owner, stamp.0.0, id,
            &saved, &source.digest, &install.path, endpoint.as_ref()?).as_ref() != Some(base) { return None; }
    }
    Some(result)
}

fn scoped_gyro_saved(cfg:&GameControllerConfig,id:AppId,identity:Option<&serde_json::Value>)->Option<GyroBehaviorMode>{
    let identity=identity?;
    identity.get("device")?.get("gyro_source")?.as_str()?;
    NativeAxisGroup::desired(id,&cfg.native_axes,identity).map(|v|GyroBehaviorMode::from_scoped(v.gyro_mode))
}

fn native_card(tab:cfg_paint::ConfiguratorNavTab,idx:usize,gear:bool)->Option<(NativeSource,ReviewOrigin)> {
    use cfg_paint::ConfiguratorNavTab as Tab;
    if tab==Tab::Trackpads && (60..=65).contains(&idx){
        let nav=Tab::ALL.iter().position(|&t|t==tab)?;
        return Some((NativeSource::SINGLE[idx-60],ReviewOrigin::Card(nav,if gear{"igear"}else{"iprim"},idx)));
    }
    if tab==Tab::Joysticks && (4..=5).contains(&idx){
        let nav=Tab::ALL.iter().position(|&t|t==tab)?;
        return Some((NativeSource::RINGS[idx-4],ReviewOrigin::Card(nav,if gear{"igear"}else{"iprim"},idx)));
    }
    let source=match (tab,idx) {
        (Tab::Triggers,0..=3)=>idx,(Tab::Joysticks,0..=3)=>4+idx,
        (Tab::Trackpads,0..=5)=>8+idx,(Tab::Trackpads,30..=35)=>14+(idx-30),_=>return None,
    };
    let nav=Tab::ALL.iter().position(|&t|t==tab)?;
    Some((NativeSource::ROWS[source],ReviewOrigin::Card(nav,if gear {"igear"}else{"iprim"},idx)))
}
fn native_saved_target(cfg:&GameControllerConfig,identity:Option<&serde_json::Value>,source:NativeSource)->Option<NativeTarget>{
    let scope=identity?;
    cfg.native_bindings.iter().find(|g|&g.scope==scope)?.entries.get(&source).copied()
}
fn native_saved_program<'a>(cfg:&'a GameControllerConfig,identity:Option<&serde_json::Value>,
    source:NativeSource)->Option<&'a NativeCommandProgram>{
    let scope=identity?;
    cfg.native_bindings.iter().find(|g|&g.scope==scope)?.commands.get(&source)
}
fn save_native_target(app:AppId,expected:&GameControllerConfig,identity:&serde_json::Value,source:NativeSource,
    target:Option<NativeTarget>,current:impl Fn()->bool)->bool{
    save_native_edit_guarded(app,expected,|groups|NativeBindingGroup::set(app,groups,identity,source,target),current)
}
fn save_native_edit(app:AppId,expected:&GameControllerConfig,edit:impl FnOnce(&mut Vec<NativeBindingGroup>)->bool)->bool{
    save_native_edit_guarded(app,expected,edit,||true)
}
fn save_native_edit_guarded(app:AppId,expected:&GameControllerConfig,edit:impl FnOnce(&mut Vec<NativeBindingGroup>)->bool,current:impl Fn()->bool)->bool{
    if !current(){return false;}
    let mut store=controller_config_store().lock().unwrap_or_else(|e|e.into_inner());
    if store.get(app)!=*expected {return false;}
    let mut cfg=expected.clone();
    if !edit(&mut cfg.native_bindings){return false;}
    if !store.games.contains_key(&app) {
        // The first row records no calibration, R5, gyro or action-set override.
        if cfg.native_bindings.is_empty(){return true;}
        cfg.action_set_only=true;
    }
    let mut next=store.clone();
    if !next.set(app,cfg){return false;}
    let path=controller_config_path();
    if commit_controller_config_guarded_at(&path,&store,&next,current).is_err(){return false;}
    if !NativeBindingGroup::readback(&path,app,&next.games[&app].native_bindings) {
        // Restore only our exact write; never clobber another editor's change.
        let _rollback=commit_controller_config_at(&path,&next,&store);
        return false;
    }
    *store=next;true
}

/// Bounded display cache only: do not stat/parse the game's layout at render
/// frequency. The chooser and its write always take a fresh independent snapshot.
struct NativeViewCache {
    visit:Visit,choice:BindingChoice,roster:Vec<CalDevice>,endpoint:Option<NativeEndpoint>,stamp:(u64,u64,u64,u64),
    at:std::time::Instant,identity:Option<serde_json::Value>,
}
struct GyroEditorPaint {
    frame:u64,visit:Visit,saved:BindingChoice,endpoint:NativeEndpoint,identity:serde_json::Value,
    stamp:(u64,u64,u64,u64),expected:GameControllerConfig,caps:client::pads::GyroEditorCapabilities,
}
struct ConfigReview {
    native_scope:Option<serde_json::Value>,
    endpoint:Option<NativeEndpoint>,
    axis_ticket:Option<ScopedAxisEdit>,
    native_epochs:(u64,u64,u64),
    kind:ReviewKind,origin:ReviewOrigin,scope:Visit,saved:BindingChoice,
    revision:u64, expected:GameControllerConfig, devices:Vec<CalDevice>,
    document:Option<LayoutDocument>, sets:Option<ActionSetContext>,
    virtual_pref:Option<game_input::VirtualReviewSnapshot>,
    deadzone:DeadzoneReadback,
    trigger_committed:bool,
}
// A native popup's write proof and its later focus proof are different.
// Save may legitimately change the command program, but returning to a
// same-number row in a different action set or endpoint must never borrow it.
struct NativeCommandReturn {
    origin:ReviewOrigin,
    visit:Visit,
    saved:BindingChoice,
    source:NativeSource,
    gear:bool,
    identity:serde_json::Value,
    endpoint:NativeEndpoint,
    session:(u64,u64),
}
impl NativeCommandReturn {
    fn capture(r:&ConfigReview)->Option<Self> {
        let ReviewKind::Native(source,gear)=r.kind else{return None;};
        if !matches!(r.origin,ReviewOrigin::Card(..)){return None;}
        let identity=r.native_scope.as_ref()?;
        if identity.get("scope_version").and_then(|v|v.as_u64())!=Some(2){return None;}
        Some(Self{origin:r.origin,visit:r.scope,saved:r.saved.clone(),source,gear,identity:identity.clone(),
            endpoint:r.endpoint.clone()?,session:(r.native_epochs.0,r.native_epochs.1)})
    }
    fn target(&self,visit:Visit,saved:&BindingChoice,session:(u64,u64),tab:cfg_paint::ConfiguratorNavTab,
        identity:Option<&serde_json::Value>,endpoint:Option<&NativeEndpoint>,epoch:u64)->Option<Id>{
        if self.visit!=visit || &self.saved!=saved || self.session!=session
            || !command_editor::exact_return_scope((&self.identity,&self.endpoint),(identity,endpoint)) {return None;}
        let ReviewOrigin::Card(_,_,index)=self.origin else{return None;};
        let (source,origin)=native_card(tab,index,self.gear)?;
        (source==self.source && origin.id(visit,epoch)==self.origin.id(visit,epoch))
            .then(||origin.id(visit,epoch))
    }
}
fn device_roster()->Option<Vec<CalDevice>> {
    let snap=client::poll_controllers();
    snap.controllers.iter().map(CalDevice::from_pad).collect()
}
fn selectable_endpoints(snap:&client::DetectionSnapshot)->Vec<(NativeEndpoint,usize)>{
    let mut out:Vec<_>=snap.controllers.iter().enumerate().filter_map(|(index,p)|{
        let endpoint=client::pads::native_edit_endpoint(p)?;
        Some((endpoint,index))
    }).collect();
    // No ambiguous duplicate identity. Order is presentation, not authority.
    let all=out.clone();out.retain(|(e,_)|all.iter().filter(|(other,_)|other.id()==e.id() || other.generation()==e.generation()).count()==1);
    out
}
fn selected_endpoint(snap:&client::DetectionSnapshot,selected:Option<&NativeEndpoint>)->Option<NativeEndpoint>{
    let endpoints=selectable_endpoints(snap);
    if let Some(wanted)=selected{
        return endpoints.into_iter().find(|(e,_)|e==wanted).map(|(e,_)|e);
    }
    // Only a genuine sole detected device can be selected implicitly. A
    // removed explicit endpoint is never replaced by a same-model neighbour.
    let [(only,_)]=endpoints.as_slice() else{return None;};
    (snap.controllers.len()==1).then(||only.clone())
}
// Resolve against the same detected device and the fresh producer generation.
// A stale explicit endpoint must never borrow a different pad's capabilities.
// The existing non-ARM lone legacy route is only metadata, not native proof.
fn exact_cal_device<T:PartialEq>(snap:&client::DetectionSnapshot, expected:&T,
    observed:impl Fn(&client::DetectedController)->Option<T>)->Option<CalDevice>{
    let mut pads=snap.controllers.iter().filter(|p|observed(p).as_ref()==Some(expected));
    let pad=pads.next()?;
    if pads.next().is_some(){return None;}
    CalDevice::from_pad(pad)
}
/// An explicit user selection only. Do not turn a missing selection into the first pad.
pub(super) fn overview_requested_endpoint(bp: &BigPicture) -> Option<&NativeEndpoint> {
    bp.settings.layout.native_endpoint.as_ref()
}
/// Same exact selected source as the native editor; no poll, implicit
/// fallback to a different endpoint, configuration write or new capability.
pub(super) fn overview_selected_endpoint(bp:&BigPicture, observed:&client::DetectionSnapshot)->Option<NativeEndpoint>{
    selected_endpoint(observed,bp.settings.layout.native_endpoint.as_ref())
}
fn cal_device_for_endpoint(snap:&client::DetectionSnapshot, endpoint:Option<&NativeEndpoint>, allow_legacy:bool)->Option<CalDevice>{
    if let Some(e)=endpoint {
        exact_cal_device(snap,e,client::pads::native_edit_endpoint)
    } else {
        if client::STANDALONE_ARM || !allow_legacy{return None;}
        let [pad]=snap.controllers.as_slice() else{return None;};
        CalDevice::from_pad(pad)
    }
}

fn selectable_gyro_endpoints(snap:&client::DetectionSnapshot)->Vec<(NativeEndpoint,usize)>{
    let mut out:Vec<_>=snap.controllers.iter().enumerate().filter_map(|(index,p)|{
        let endpoint=client::pads::native_gyro_edit_endpoint(p)?;
        if selected_gyro_endpoint(snap,Some(&endpoint)).as_ref()!=Some(&endpoint){return None;}
        Some((endpoint,index))
    }).collect();
    let all=out.clone();out.retain(|(e,_)|all.iter().filter(|(other,_)|other.id()==e.id() || other.generation()==e.generation()).count()==1);
    out
}
fn device_selection_rows(snap: &client::DetectionSnapshot, gyro: bool) -> Vec<(NativeEndpoint, String)> {
    let rows = if gyro { selectable_gyro_endpoints(snap) } else { selectable_endpoints(snap) };
    let labels = crate::bigpicture::steam_ui::controller::roster_device_labels(snap);
    rows.into_iter().map(|(endpoint, index)| (endpoint, labels[index].clone())).collect()
}

fn axis_pad_capable(endpoint:&NativeEndpoint)->bool{
    client::pads::native_touch_capabilities(endpoint).is_some_and(|caps|caps.paired&&caps.contact[1])
}
fn digital_trigger_side(source: NativeSource) -> Option<usize> {
    match source {
        NativeSource::LtFull | NativeSource::LtSoft => Some(0),
        NativeSource::RtFull | NativeSource::RtSoft => Some(1),
        _ => None,
    }
}
fn digital_source_current(source: NativeSource, caps: Option<[bool; 2]>) -> bool {
    digital_trigger_side(source).is_none_or(|i| caps.is_some_and(|v| v[i]))
}
fn native_touch_source_current(endpoint:Option<&NativeEndpoint>,source:NativeSource)->bool{
    if client::STANDALONE_ARM && digital_trigger_side(source).is_some() {
        return digital_source_current(source, endpoint.and_then(client::pads::native_trigger_capabilities));
    }
    if source.is_stick_ring(){return endpoint.is_some();}
    if (source as u8)<8{return true;}
    if !client::STANDALONE_ARM{return !source.is_single_pad();}
    endpoint.and_then(client::pads::native_touch_capabilities).is_some_and(|caps|caps.supports(source))
}
fn touch_mode_choices(side:usize)->&'static [NativeTouchMode]{
    use NativeTouchMode::*;
    if side==1{&[Inherit,Directions,RightStick]}else{&[Inherit,Directions]}
}
fn touch_mode_label(mode:NativeTouchMode)->&'static str{
    match mode{
        NativeTouchMode::Inherit=>t!("Use layout default"),
        NativeTouchMode::Directions=>t!("D-Pad"),
        NativeTouchMode::RightStick=>t!("As Joystick"),
    }
}
fn touch_mode_title(side:usize)->&'static str{
    match side{0=>t!("Left trackpad behavior"),1=>t!("Right trackpad behavior"),_=>t!("Trackpad behavior")}
}
fn selected_gyro_endpoint(snap:&client::DetectionSnapshot,selected:Option<&NativeEndpoint>)->Option<NativeEndpoint>{
    match client::pads::gyro_overview(snap,selected){
        client::pads::GyroOverview::Ready(endpoint)=>Some(endpoint),
        _=>None,
    }
}

/// Retire a painted native gyro chooser when its exact endpoint, roster or scope
/// epoch changes. The comparison is cheap; the commit still independently
/// re-reads the source document and saved configuration.
fn native_gyro_review_current<E: PartialEq, R: PartialEq>(
    expected: (&E, &R, (u64, u64, u64, u64)),
    observed: (Option<&E>, Option<&R>, (u64, u64, u64, u64)),
    scope_current: bool,
) -> bool {
    scope_current && observed.0 == Some(expected.0) && observed.1 == Some(expected.1)
        && observed.2 == expected.2
}

impl ConfigReview {
    fn capture(kind:ReviewKind,origin:ReviewOrigin,scope:Visit,saved:&BindingChoice,bp:&BigPicture,f:&Frame,endpoint:Option<&NativeEndpoint>)->Option<Self> {
        if visit(bp,f,scope.game)!=Some(scope) || overview_busy(f,scope.game){return None;}
        let revision=client::ActionSetSummary::selection_revision(scope.game);
        let native_epochs=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision());
        let snapshot=client::poll_controllers();
        let devices=snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>()?;
        let route_review=kind.menu().is_some() || matches!(kind,ReviewKind::Native(..)|ReviewKind::Target|ReviewKind::Face);
        let resolved=if route_review {selected_endpoint(&snapshot,endpoint)}else{endpoint.cloned()};
        if route_review && endpoint.is_some() && resolved.as_ref()!=endpoint{return None;}
        let endpoint=resolved.as_ref();
        if let ReviewKind::Native(source,_)=kind && !native_touch_source_current(endpoint,source){return None;}
        let document=if matches!(kind,ReviewKind::ActionSet|ReviewKind::DpadMode|ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_)) || (kind==ReviewKind::Gyro && client::STANDALONE_ARM) { selected_action_document(bp, f, scope,saved) } else { client::binding_document(saved,&f.app.local.steam_root,model::account_id(scope.owner),scope.game) };
        let sets=matches!(kind,ReviewKind::ActionSet).then(||ActionSetContext::read_for(bp, f, scope,saved,endpoint)).flatten();
        if client::app_binding(scope.game)!=*saved || client::ActionSetSummary::selection_revision(scope.game)!=revision {return None;}
        let (expected, deadzone, trigger_committed) = if matches!(kind, ReviewKind::Deadzone | ReviewKind::Trigger) {
            let mut store = controller_config_store().try_lock().ok()?;
            // Only an explicit reopen can retry an unavailable read; no
            // render-tick file I/O or optimistic recovery.
            if store.readback_failed {
                *store = read_controller_config_strict(&controller_config_path()).ok()?;
            }
            let shown = axis_controls::deadzone_readback(&store, scope.game);
            if shown == DeadzoneReadback::Unavailable { return None; }
            let trigger_committed = shown_curve(store.games.get(&scope.game)) != TriggerCurvePreset::Inherit;
            (store.get(scope.game), shown, trigger_committed)
        } else {
            (controller_config(scope.game), DeadzoneReadback::Unavailable, false)
        };
        let native_scope=if kind.menu().is_some() || matches!(kind,ReviewKind::Native(..)|ReviewKind::DpadMode|ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_)) {Some(native_ui_scope(bp,f,scope,saved,&expected,&devices,endpoint)?)}else{None};
        if matches!(kind, ReviewKind::Stick(_) | ReviewKind::TriggerAnalog(..))
            && expected.action_set_scope.is_some()
            && native_scope.as_ref().is_none_or(|scope| scope.get("set").is_none()) {
            return None;
        }
        if (kind.menu().is_some() || matches!(kind,ReviewKind::Native(source,_) if source.is_stick_ring()))
            && (endpoint.is_none() || native_scope.as_ref()?.get("scope_version")?.as_u64()!=Some(2)){return None;}
        let virtual_pref=if matches!(kind,ReviewKind::Target|ReviewKind::Face) {
            Some(game_input::virtual_review_snapshot(scope.game)?)
        }else{None};
        if route_review && native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return None;}
        Some(Self{kind,origin,scope,saved:saved.clone(),revision,expected,devices,document,sets,native_scope,endpoint:endpoint.cloned(),axis_ticket:None,
            native_epochs,virtual_pref,deadzone,trigger_committed})
    }
    fn options(&self)->(&'static str,Vec<String>,usize) {
        let c=&self.expected;
        let labels_owned=|labels:&[&str]|labels.iter().map(|v|(*v).to_owned()).collect::<Vec<_>>();
        match self.kind {
            ReviewKind::Native(source,gear)=>{
                let picked=native_saved_target(c,self.native_scope.as_ref(),source);
                let mut labels=vec![format!("{}: {}",t!("Use layout default"),axis_controls::command_inherited_label(source))];
                labels.extend(NativeTarget::CHOICES.iter().map(|t|if *t==NativeTarget::Unbound {
                    t!("Clear this source binding").into()
                }else{t.label().to_owned()}));
                (if gear{t!("Edit or clear binding")}else{t!("Select binding")},labels,
                    picked.and_then(|v|NativeTarget::CHOICES.iter().position(|t|*t==v)).map_or(0,|i|i+1))
            }
            ReviewKind::Axis(field)=>{
                let Some(ticket)=self.axis_ticket.as_ref()else{return (field.title(),vec![],usize::MAX);};
                let (labels,index)=field.options(ticket.tuning);
                (field.title(),labels,index)
            }
            ReviewKind::Stick(field)=>{
                let Some(ticket)=self.axis_ticket.as_ref()else{return (field.title(),vec![],usize::MAX);};
                let (labels,index)=field.options(ticket.tuning);(field.title(),labels,index)
            }
            ReviewKind::TriggerAnalog(field,caps)=>{
                let Some(ticket)=self.axis_ticket.as_ref()else{return (field.title(),vec![],usize::MAX);};
                let rows=field.checked_choices(ticket.tuning,caps);
                let index=rows.iter().position(|(_,t)|*t==ticket.tuning).unwrap_or(usize::MAX);
                (field.title(),rows.into_iter().map(|(label,_)|label).collect(),index)
            }
            ReviewKind::TouchMode(side)=>{
                let modes=touch_mode_choices(side);
                let picked=self.axis_ticket.as_ref().and_then(|ticket|ticket.tuning.touch_modes.get(side));
                (touch_mode_title(side),modes.iter().map(|&mode|touch_mode_label(mode).to_owned()).collect(),
                    picked.and_then(|v|modes.iter().position(|m|m==v)).unwrap_or(usize::MAX))
            }
            ReviewKind::DpadMode=>{
                let picked=self.axis_ticket.as_ref().map(|ticket|ticket.tuning.dpad_mode);
                (t!("Native D-Pad mode (saved)"),NATIVE_DPAD_CHOICES.iter().map(|&mode|native_dpad_mode_label(mode).to_owned()).collect(),
                    picked.and_then(|mode|NATIVE_DPAD_CHOICES.iter().position(|&v|v==mode)).unwrap_or(usize::MAX))
            }
            ReviewKind::Trigger=>{
                let vals=TriggerCurvePreset::CHOICES;
                let current=if self.trigger_committed{shown_curve(Some(c))}else{TriggerCurvePreset::Inherit};
                (t!("Trigger response curve"),vals.iter().map(|v|v.label().into()).collect(),
                    vals.iter().position(|v|*v==current).unwrap_or(usize::MAX))
            }
            ReviewKind::Deadzone=>(t!("Stick deadzone"),STICK_DEADZONES.iter().map(|v|format!("{v}%")).collect(),self.deadzone.selected()),
            ReviewKind::Gyro=>{
                if let Some(ticket)=self.axis_ticket.as_ref(){
                    let mut labels=gyro_scope::target_labels(ticket);
                    let start=labels.len();
                    labels.extend(gyro_scope::choices(ticket).into_iter().map(|(label,_)|label));
                    let selected=GyroBehaviorMode::from_scoped(ticket.tuning.gyro_mode);
                    return (t!("Per-controller gyro mode (saved)"),labels,
                        GyroBehaviorMode::CHOICES.iter().position(|v|*v==selected).map_or(usize::MAX,|i|start+i));
                }
                (t!("Gyro behavior"),GyroBehaviorMode::CHOICES.iter().map(|v|v.label().into()).collect(),
                    GyroBehaviorMode::CHOICES.iter().position(|v|*v==c.gyro_behavior).unwrap_or(usize::MAX))
            }
            ReviewKind::Paddle(slot)=>{
                let saved=match slot{0=>c.back_paddles.l4.as_str(),1=>c.back_paddles.r4.as_str(),2=>c.back_paddles.l5.as_str(),3=>c.back_paddles.r5.as_str(),_=>""};
                (t!("Select binding"),PADDLE_ACTIONS.iter().map(|a|preset_action_label(a).into()).collect(),PADDLE_ACTIONS.iter().position(|a|*a==saved).unwrap_or(usize::MAX))
            }
            ReviewKind::RadialCount|ReviewKind::TouchCount=>{
                let page=self.kind.menu().expect("menu page");
                let stored = native_menu(c, self.native_scope.as_ref(), page);
                let off = if stored.is_some() { t!("Remove") } else { t!("Off") };
                let vals=std::iter::once(off.to_owned()).chain((4..=8).map(|v|v.to_string())).collect();
                let count=stored.map_or(0,|m|m.targets.len().saturating_sub(3));
                (if page==NativeMenuPage::Radial{t!("Radial menu")}else{t!("Touch menu")},vals,count)
            }
            ReviewKind::MenuSource(page)=>{
                let sources=menu_sources(page,self.native_scope.as_ref());
                let labels=std::iter::once(t!("Unbound").to_owned()).chain(sources.iter().map(|&s|menu_source_label(s).to_owned())).collect();
                let chosen=native_menu(c,self.native_scope.as_ref(),page).and_then(|m|m.source).and_then(|s|sources.iter().position(|v|*v==s));
                (t!("Menu trigger"),labels,chosen.map_or(0,|i|i+1))
            }
            ReviewKind::RadialSlot(i)|ReviewKind::TouchSlot(i)=>{
                let chosen=native_menu(c,self.native_scope.as_ref(),self.kind.menu().expect("menu page")).and_then(|m|m.targets.get(i));
                (t!("Select binding"),NativeTarget::CHOICES.iter().map(|t|preset_action_label(t.label()).to_owned()).collect(),
                    chosen.and_then(|t|NativeTarget::CHOICES.iter().position(|v|v==t)).unwrap_or(usize::MAX))
            }
            ReviewKind::ActionSet=>{
                let eligible = self.action_indices();
                let values = eligible.iter().filter_map(|&i| {
                    let ctx = self.sets.as_ref()?;
                    if matches!(self.origin, ReviewOrigin::OverviewActionSet(_)) {
                        return Some(format!("{}: {}", t!("Confirm"), ctx.overview_set_label(i)?));
                    }
                    ctx.sets.get(i).map(|set| summary_caption(&set.title))
                }).collect();
                let selected = if matches!(self.origin, ReviewOrigin::OverviewActionSet(_)) {
                    0
                } else {
                    self.sets.as_ref().and_then(|ctx| ctx.selected(c))
                        .and_then(|j| eligible.iter().position(|&i| i == j)).unwrap_or(usize::MAX)
                };
                let title = if matches!(self.origin, ReviewOrigin::OverviewActionSet(_)) {
                    t!("Select Action Set")
                } else {
                    t!("Active Action Set")
                };
                (title, values, selected)
            }
            ReviewKind::Target=>{
                let mut vals=vec![t!("Follow global").into()];vals.extend(client::pads::emulation::EmulatedDevice::ALL.iter().map(|v|v.label().into()));
                let selected=self.virtual_pref.and_then(|pref|pref.pref.target)
                    .and_then(|v|client::pads::emulation::EmulatedDevice::ALL.iter().position(|d|*d==v)).map_or(0,|i|i+1);
                (t!("Virtual controller target"),vals,selected)
            }
            ReviewKind::Face=>(t!("Face button labels"),labels_owned(&["Xbox (ABXY)","Nintendo (BAYX)"]),
                usize::from(self.virtual_pref.is_some_and(|pref|pref.face_layout()==FaceButtonLayout::NintendoABXY))),
        }
    }
    fn action_indices(&self) -> Vec<usize> {
        let Some(ctx) = self.sets.as_ref() else { return Vec::new() };
        match self.origin {
            ReviewOrigin::OverviewActionSet(proof) => action_index_for_overview(ctx, self.scope, proof)
                .into_iter().collect(),
            _ => (0..ctx.sets.len()).filter(|&i| ctx.selectable(i)).collect(),
        }
    }
    fn menu_loss(&self, index: usize) -> Option<VirtualMenuLoss> {
        let page = self.kind.menu()?;
        let identity = self.native_scope.as_ref()?;
        let old = native_menu(&self.expected, Some(identity), page);
        let next = next_menu(self.kind, old, &menu_sources(page, Some(identity)), index)?;
        virtual_menu_loss(old, next.as_ref())
    }

    fn native_command_draft(&self)->Option<command_editor::Draft> {
        let ReviewKind::Native(source,gear)=self.kind else{return None;};
        let identity=self.native_scope.as_ref()?;
        if identity.get("scope_version")?.as_u64()!=Some(2) || self.endpoint.is_none(){return None;}
        let group=self.expected.native_bindings.iter().find(|g|&g.scope==identity);
        let program=group.and_then(|g|g.commands.get(&source));
        if !gear && program.is_none(){return None;}
        if group.is_some_and(|g|g.menus.values().any(|menu|menu.source==Some(source))){return None;}
        command_editor::Draft::new(group.and_then(|g|g.entries.get(&source).copied()),program)
    }

    fn native_command_current(&self,bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,
        selected:Option<&NativeEndpoint>)->bool {
        if !matches!(self.kind,ReviewKind::Native(..)) || self.scope!=scope || visit(bp,f,scope.game)!=Some(scope)
            || self.saved!=*saved || f.app.state.steam_id!=scope.owner || overview_busy(f,scope.game)
            || client::app_binding(scope.game)!=*saved || client::ActionSetSummary::selection_revision(scope.game)!=self.revision
            || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision())
            || controller_config(scope.game)!=self.expected {return false;}
        let snapshot=client::poll_controllers();
        let endpoint=selected_endpoint(&snapshot,selected);
        endpoint.is_some() && endpoint==self.endpoint
            && matches!(self.kind,ReviewKind::Native(source,_) if native_touch_source_current(endpoint.as_ref(),source))
            && snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>().as_ref()==Some(&self.devices)
            && self.native_scope.as_ref().is_some_and(|s|s.get("scope_version").and_then(|v|v.as_u64())==Some(2))
    }

    fn apply_native_commands(&self,bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice,
        selected:Option<&NativeEndpoint>,edit:NativeCommandEdit)->bool {
        let ReviewKind::Native(source,_)=self.kind else{return false;};
        let Some(identity)=self.native_scope.as_ref() else{return false;};
        if !self.native_command_current(bp,f,scope,saved,selected)
            || client::binding_document(saved,&f.app.local.steam_root,model::account_id(scope.owner),scope.game)!=self.document
            || native_ui_scope(bp,f,scope,saved,&self.expected,&self.devices,self.endpoint.as_ref()).as_ref()!=Some(identity)
        {return false;}
        save_native_edit_guarded(scope.game,&self.expected,|groups|NativeBindingGroup::set_commands(scope.game,groups,identity,source,edit),
            ||native_touch_source_current(self.endpoint.as_ref(),source))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(&self,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,selected:Option<&NativeEndpoint>,index:usize,confirmed_loss:Option<VirtualMenuLoss>)->bool {
        if self.scope!=scope || visit(bp,f,scope.game)!=Some(scope) || self.saved!=*saved || f.app.state.steam_id!=scope.owner || overview_busy(f,scope.game)
            || client::app_binding(scope.game)!=*saved || client::ActionSetSummary::selection_revision(scope.game)!=self.revision
            || device_roster().as_ref()!=Some(&self.devices)
            || (if matches!(self.kind,ReviewKind::ActionSet|ReviewKind::DpadMode|ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_)) || (self.kind==ReviewKind::Gyro && client::STANDALONE_ARM) { selected_action_document(bp, f, scope,saved) } else { client::binding_document(saved,&f.app.local.steam_root,model::account_id(scope.owner),scope.game) })!=self.document
            || controller_config(scope.game)!=self.expected { return false; }
        let (_,options,_)=self.options(); if index>=options.len(){return false;}
        if let Some(page)=self.kind.menu() {
            let Some(identity)=self.native_scope.as_ref()else{return false;};
            let actual=selected_endpoint(&client::poll_controllers(),selected);
            if actual!=self.endpoint || actual.is_none() ||
                self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()) ||
                native_ui_scope(bp,f,scope,saved,&self.expected,&self.devices,actual.as_ref()).as_ref()!=Some(identity){return false;}
            let old=native_menu(&self.expected,Some(identity),page);
            let Some(next)=next_menu(self.kind,old,&menu_sources(page,Some(identity)),index)else{return false;};
            // The exact compare/write path does not accept a destructive proposal
            // unless a second review of the same loss was confirmed.
            if virtual_menu_loss(old, next.as_ref()) != confirmed_loss { return false; }
            if old == next.as_ref() { return true; }
            return save_native_edit(scope.game,&self.expected,|groups|NativeBindingGroup::set_menu(scope.game,groups,identity,page,next));
        }
        if let ReviewKind::Native(source,_) = self.kind {
            let Some(identity)=self.native_scope.as_ref() else{return false;};
            if !native_touch_source_current(self.endpoint.as_ref(),source){return false;}
            if self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()) ||
                native_ui_scope(bp,f,scope,saved,&self.expected,&self.devices,self.endpoint.as_ref()).as_ref()!=Some(identity){return false;}
            return save_native_target(scope.game,&self.expected,identity,source,index.checked_sub(1).and_then(|i|NativeTarget::CHOICES.get(i)).copied(),||native_touch_source_current(self.endpoint.as_ref(),source));
        }
        if let ReviewKind::Axis(field)=self.kind{
            if !client::STANDALONE_ARM || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref().filter(|t|!t.gyro)else{return false;};
            if field.is_pad() && !axis_pad_capable(&ticket.endpoint){return false;}
            let Some(next)=field.next(ticket.tuning,index)else{return false;};
            return scoped_axis_tuning_compare_write(bp,ui,f,scope.game,selected,ticket,next);
        }
        if let ReviewKind::Stick(field)=self.kind{
            if !client::STANDALONE_ARM || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref().filter(|t|!t.gyro)else{return false;};
            let Some(next)=field.next(ticket.tuning,index)else{return false;};
            return scoped_axis_tuning_compare_write(bp,ui,f,scope.game,selected,ticket,next);
        }
        if let ReviewKind::TriggerAnalog(field,caps)=self.kind{
            if !client::STANDALONE_ARM || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref().filter(|t|!t.gyro)else{return false;};
            if client::pads::native_trigger_proof(&ticket.endpoint)!=Some(caps){return false;}
            let Some((_,next))=field.checked_choices(ticket.tuning,caps).get(index).cloned()else{return false;};
            return scoped_axis_tuning_guarded_write(bp,ui,f,scope.game,selected,ticket,next,||
                client::pads::native_trigger_proof(&ticket.endpoint)==Some(caps));
        }
        if let ReviewKind::TouchMode(side)=self.kind{
            if !client::STANDALONE_ARM || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref().filter(|t|!t.gyro)else{return false;};
            if !client::pads::native_touch_capabilities(&ticket.endpoint).is_some_and(|caps|caps.supports_mode(side)){return false;}
            let Some(&mode)=touch_mode_choices(side).get(index)else{return false;};
            let mut next=ticket.tuning;
            let Some(slot)=next.touch_modes.get_mut(side)else{return false;};
            *slot=mode;
            return scoped_axis_tuning_compare_write(bp,ui,f,scope.game,selected,ticket,next);
        }
        if self.kind==ReviewKind::DpadMode {
            if !client::STANDALONE_ARM || self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref()else{return false;};
            let Some(&dpad_mode)=NATIVE_DPAD_CHOICES.get(index)else{return false;};
            return scoped_axis_tuning_compare_write(bp,ui,f,scope.game,selected,ticket,
                ScopedAxisTuning{dpad_mode,..ticket.tuning});
        }
        if self.kind==ReviewKind::Gyro && client::STANDALONE_ARM{
            if self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let Some(ticket)=self.axis_ticket.as_ref().filter(|t|t.gyro)else{return false;};
            let Some(index)=index.checked_sub(ticket.gyro_targets.len())else{return false;};
            let Some(next)=gyro_scope::choices(ticket).get(index).and_then(|(_,next)|*next)else{return false;};
            return scoped_axis_tuning_compare_write(bp,ui,f,scope.game,selected,ticket,next);
        }
        if self.kind==ReviewKind::ActionSet {
            return self.action_indices().get(index).is_some_and(|&i|self.sets.as_ref().is_some_and(|ctx|save_real_action_set(bp, f, scope,saved,ctx,i)));
        }
        if matches!(self.kind,ReviewKind::Target|ReviewKind::Face){
            let snapshot=client::poll_controllers();
            let endpoint=selected_endpoint(&snapshot,selected);
            let roster=snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>();
            if self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision())
                || endpoint!=self.endpoint || roster.as_ref()!=Some(&self.devices)
                || (selected.is_some() && endpoint.is_none()){return false;}
            let Some(expected)=self.virtual_pref else{return false;};
            let Some(choice)=virtual_review_choice(self.kind,index) else{return false;};
            return game_input::commit_virtual_review(scope.game,expected,choice);
        }
        if self.kind == ReviewKind::Deadzone {
            if self.native_epochs != (f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()) { return false; }
            return save_stick_deadzone(scope.game,&self.expected,self.deadzone,STICK_DEADZONES[index]);
        }
        if self.kind==ReviewKind::Trigger {
            if self.native_epochs!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision()){return false;}
            let shown=if self.trigger_committed{shown_curve(Some(&self.expected))}else{TriggerCurvePreset::Inherit};
            return TriggerCurvePreset::CHOICES.get(index).is_some_and(|&pick|save_curve(scope.game,&self.expected,shown,pick));
        }
        update_controller_config(scope.game,&self.expected,|cfg|match self.kind {
            ReviewKind::Gyro=>cfg.gyro_behavior=GyroBehaviorMode::CHOICES[index],
            ReviewKind::Paddle(slot)=>{if let Some(v)=[&mut cfg.back_paddles.l4,&mut cfg.back_paddles.r4,&mut cfg.back_paddles.l5,&mut cfg.back_paddles.r5].get_mut(slot){**v=PADDLE_ACTIONS[index].into();}},
            _=>{},
        })
    }
}

// Indices are the exact rows shown by ConfigReview::options, not cycle counts.
fn virtual_review_choice(kind:ReviewKind,index:usize)->Option<game_input::VirtualReviewChoice>{
    use game_input::VirtualReviewChoice::{Face,Target};
    match kind{
        ReviewKind::Target if index==0=>Some(Target(None)),
        ReviewKind::Target=>client::pads::emulation::EmulatedDevice::ALL.get(index-1).copied().map(|v|Target(Some(v))),
        ReviewKind::Face=>[FaceButtonLayout::XboxABXY,FaceButtonLayout::NintendoABXY].get(index).copied().map(Face),
        _=>None,
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Closed,
    Loading,
    Browse,
    Calibration,
    GyroCalibration,
    Templates,
    PersonalTemplates,
    TemplatePreview(ControllerTemplateId),
    R5(R5Page),
    Gap4RightPad(Gap4Touch),
    KeyBinding(client::Control, bool),
    ActionSetHelp,
    PrivateActionSetEdit,
    CachedCommunity,
    GyroIntro,
    GyroChoices,
    OverviewHelp,
    OverviewPaddle(usize, bool),
    OverviewGyro,
    OdinMotion,
    ConfigChoice,
    Preview,
    Confirm,
    Verified,
    Keep(client::LayoutRequest),
    Failed,
}

enum Notice {
    SelectionPendingPersistence,
    Kept,
    ControllerSaveFailed,
    TemplateApplied,
    PersonalRenamed(u64, u64),
    TemplateReverted,
    TemplateSnapshotFailed(TemplateSnapshotFailure),
}

enum Reply {
    Items(Vec<Item>, game_input::CommunityCache),
    Document(Option<Preview>),
    Checked(bool),
}

// Compile once on the existing reader thread. The UI still translates
// native-action placeholders using the active language at render time.
struct Preview {
    document: LayoutDocument,
    native: usize,
    rows: Vec<(&'static str, Vec<Option<String>>)>,
    legacy: BTreeMap<client::Control, Vec<client::Output>>,
    controller_type: String,
    action_sets: Vec<client::ActionSetSummary>,
}

fn scoped_items(root: &Path, scope: Visit) -> Reply {
    let items = game_input::catalog(client::managed_options(root, model::account_id(scope.owner), scope.game));
    let state = game_input::community_cache(scope, &items);
    Reply::Items(items, state)
}

impl Preview {
    fn new(document: LayoutDocument) -> Self {
        let native = document.native_actions().len();
        let mut rows = Vec::new();
        let legacy = document.legacy_map().0;
        let (controller_type,action_sets) = client::parse_vdf_summary(&document.write());
        for (&control, outputs) in &legacy {
            for part in outputs.chunks(4) {
                let values = part.iter().map(|output| match output {
                    client::Output::Native(..) => None,
                    _ => Some(output.display_label()),
                }).collect();
                rows.push((control.name(), values));
            }
        }
        Self { document, native, rows, legacy, controller_type, action_sets }
    }
}

const LONG_PREVIEW_ROWS: usize = 8;

/// Retain the exact visit, owner, source and observed device roster associated
/// with a real overview opening. No layout edits are performed by this anchor.
#[derive(Clone)]
struct RearOverviewAnchor {
    editor: R5EditorScope,
    visit: Visit,
    wake: Option<InputStamp>,
    devices: Vec<CalDevice>,
    slot: usize,
    source: crate::bigpicture::steam_ui::controller::PaddleSource,
}

impl RearOverviewAnchor {
    fn current(&self, visit: Visit, wake: Option<InputStamp>, roster: Option<&[CalDevice]>) -> bool {
        self.visit == visit && self.wake == wake && roster == Some(self.devices.as_slice())
    }

    fn return_id(&self, extended: bool) -> Option<Id> {
        use crate::bigpicture::steam_ui::controller;
        if !extended { return Some(controller::overview_extended_buttons_id(self.visit.game)); }
        self.source.opener(self.visit.game, self.slot)
    }
}


// This opener belongs only to the Buttons editor, not overview or legacy sheets.
#[cfg(test)]
const R5_BUTTONS_ROW: usize = 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum R5EditorControl {
    Binding,
    Gear,
}

impl R5EditorControl {
    fn from_activation(binding: bool, gear: bool) -> Option<Self> {
        match (binding, gear) {
            (true, false) => Some(Self::Binding),
            (false, true) => Some(Self::Gear),
            _ => None,
        }
    }

    fn root(self) -> R5Page {
        match self {
            Self::Binding => R5Page::Main,
            Self::Gear => R5Page::Menu,
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Binding => "iprim",
            Self::Gear => "igear",
        }
    }
}

fn editor_card_id(visit: Visit, epoch: u64, tab: usize, tag: &'static str, row: usize) -> Id {
    Id::unique(("bp-steam-cfg-card", visit.owner, visit.game, visit.opened, epoch, tab, tag, row))
}

type R5EditorDevices = Vec<(CalDevice, Option<u32>, Option<client::pads::GyroActivationCapability>)>;

fn r5_editor_devices(snapshot: &client::DetectionSnapshot) -> Option<R5EditorDevices> {
    snapshot.controllers.iter().map(|pad| {
        let device = CalDevice::from_pad(pad)?;
        let generation = client::ActionSetSummary::input_action_device_generation(&device.id);
        let rear_cap = client::pads::native_gyro_activation_receipt(pad).map(|r| r.capabilities().back_paddle);
        Some((device, generation, rear_cap))
    }).collect()
}

type EditorDeviceRoster = Vec<(CalDevice, Option<u32>)>;

fn editor_input_roster(snapshot: &client::DetectionSnapshot) -> Option<EditorDeviceRoster> {
    snapshot.controllers.iter().map(|pad| {
        let device = CalDevice::from_pad(pad)?;
        let generation = client::ActionSetSummary::input_action_device_generation(&device.id);
        Some((device, generation))
    }).collect()
}

#[derive(Clone, PartialEq, Eq)]
struct R5EditorScope {
    choice: BindingChoice,
    action: (usize, Option<serde_json::Value>),
    rear_bank: Option<serde_json::Value>,
    visit: Visit,
    login: (u64, u64),
    wake: Option<InputStamp>,
    devices: R5EditorDevices,
    endpoint: Option<NativeEndpoint>,
}

impl R5EditorScope {
    fn capture(
        visit: Visit, login: (u64, u64), wake: Option<InputStamp>,
        snapshot: &client::DetectionSnapshot, endpoint: Option<&NativeEndpoint>,
    ) -> Option<Self> {
        let cfg = controller_config(visit.game);
        if !cfg.extended_buttons_enabled { return None; }
        Some(Self {
            choice: client::app_binding(visit.game), action: (cfg.active_action_set, cfg.action_set_scope),
            rear_bank: None,
            visit, login, wake, devices: r5_editor_devices(snapshot)?, endpoint: endpoint.cloned(),
        })
    }

    fn with_bank(mut self, bank: Option<&serde_json::Value>) -> Self {
        self.rear_bank = bank.cloned();
        self
    }

    fn same_config_scope(&self, choice: &BindingChoice, cfg: &GameControllerConfig) -> bool {
        &self.choice == choice && self.action.0 == cfg.active_action_set
            && self.action.1 == cfg.action_set_scope
    }

    fn owns_bank(&self, cfg: &GameControllerConfig, visible: Option<&serde_json::Value>) -> bool {
        // A newly observed bank is not the bank the user opened. No proof is
        // legal only for the truly unscoped legacy editor, not a lost receipt.
        self.rear_bank.as_ref() == visible && (visible.is_some()
            || rear_bank_reviewable(self.visit.game, &self.choice, cfg, None))
    }
}

fn rear_bank_reviewable(app: AppId, choice: &BindingChoice, cfg: &GameControllerConfig,
    visible: Option<&serde_json::Value>) -> bool {
    if visible.is_some() {
        cfg.scoped_r5(app, visible).is_some()
    } else {
        *choice == BindingChoice::Auto && cfg.active_action_set == 0 && cfg.action_set_scope.is_none()
            && cfg.action_set_history.is_empty() && cfg.rear_program_groups.is_empty()
            && !cfg.action_set_only
    }
}

struct R5EditorAnchor {
    origin: Option<ReviewOrigin>,
    key: RearKey,
    scope: R5EditorScope,
    control: R5EditorControl,
    scroll: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorCatalogButton {
    ActionSets,
    SavedLayouts,
}

struct EditorCatalogOrigin {
    visit: Visit,
    login: (u64, u64),
    tab: usize,
    button: EditorCatalogButton,
}
impl EditorCatalogOrigin {
    fn current(&self, visit: Visit, login: (u64, u64)) -> bool {
        self.visit == visit && self.login == login
    }
}

/// Direct overview recovery is a navigation bookmark only. It can restore the
/// Browse Action Sets pill (or the View Layout opener), never authorize source writes or selection.
struct OverviewCatalogOrigin {
    visit: Visit,
    login: (u64, u64),
    saved: BindingChoice,
    scroll: f32,
    from_view: bool,
}
impl OverviewCatalogOrigin {
    fn current(&self, visit: Visit, login: (u64, u64)) -> bool {
        self.visit == visit && self.login == login && login.0 != 0 && login.1 != 0
    }
}

/// A focus/scroll return only; never authorizes a layout save.
struct CatalogOpener {
    item: Item,
    visit: Visit,
    login: (u64, u64),
    tab: usize,
    scroll: f32,
}

impl CatalogOpener {
    fn current(&self, visit: Visit, login: (u64, u64)) -> bool {
        self.visit == visit && self.login == login
    }
}

/// A built-in preview has no BindingChoice or apply authorization. Keep its
/// exact card and scroll separately from cached/local catalog rows.
struct TemplateOpener {
    template: ControllerTemplateId,
    visit: Visit,
    login: (u64, u64),
    scroll: f32,
}

impl TemplateOpener {
    fn current(&self, visit: Visit, login: (u64, u64)) -> bool {
        self.visit == visit && self.login == login
    }
}

/// Bind the actual locally parsed item to the worker that supplied the
/// preview; same title/AppID does not identify another installed/community row.
#[derive(Clone,PartialEq,Eq)]
enum PersonalReturnTarget { Personal, Template(ControllerTemplateId), Catalog(Item) }
struct PersonalCatalogOpener {
    target: PersonalReturnTarget,
    visit: Visit,
    login: (u64, u64),
    tab: usize,
    search_revision: u64,
    scroll: f32,
}
impl PersonalCatalogOpener {
    fn current(&self, visit: Visit, login: (u64, u64), revision: u64) -> bool {
        self.visit == visit && self.login == login && self.search_revision == revision
    }
}
struct PersonalRecordOpener {
    // The record identity and source are exact, never the title/list slot.
    scope: PersonalScope,
    id: u64,
    revision: u64,
    scroll: f32,
}
impl PersonalRecordOpener {
    fn matches(&self, row: &PersonalTemplate) -> bool {
        self.scope == row.scope && self.id == row.id && self.revision == row.revision
    }
}
struct PersonalReview {
    proof: PersonalProof,
    record: PersonalTemplate,
    document: LayoutDocument,
    first_painted: Option<u64>,
    origin_scroll: f32,
}
impl PersonalReview {
    fn matches(&self, proof: &PersonalProof, record: &PersonalTemplate, doc: &LayoutDocument) -> bool {
        self.proof == *proof && self.record == *record && self.document == *doc
    }
    fn deliberate(&self, frame: u64) -> bool {
        self.first_painted.is_some_and(|painted| frame > painted)
    }
}

struct CatalogPreviewOrigin {
    visit: Visit,
    login: (u64, u64),
    item: Item,
}

impl CatalogPreviewOrigin {
    fn current(&self, visit: Visit, login: (u64, u64), item: Option<&Item>) -> bool {
        self.visit == visit && self.login == login && item == Some(&self.item)
    }
}

fn catalog_login(f: &Frame) -> (u64, u64) {
    (f.app.state.launch_epoch, f.app.qam_identity_epochs().0)
}

// A workshop selection is identified by its actual ID, exact visit and
// observed device instance, never an ordinal or a same-named header.
// The full parsed local document is the version witness for the local route.
type CommunityDevice = (String, &'static str, u16, u16, Option<usize>, Option<u32>);

struct CommunityReview {
    visit: Visit,
    id: u64,
    login: (u64, u64),
    device: CommunityDevice,
    verified_document: Option<LayoutDocument>,
}

impl CommunityReview {
    fn matches(&self, visit: Visit, login: (u64, u64), choice: &BindingChoice, device: Option<&CommunityDevice>) -> bool {
        self.visit == visit && self.login == login && self.id != 0 && *choice == BindingChoice::Community(self.id)
            && self.device.5.is_some_and(|generation| generation != 0) && device == Some(&self.device)
    }
    fn version_matches(&self, actual: Option<&LayoutDocument>) -> bool {
        self.verified_document.as_ref().is_some_and(|expected| actual == Some(expected))
    }
}

fn exact_catalog_index(items: &[Item], selected: &Item) -> Option<usize> {
    let mut matching = items.iter().enumerate().filter(|(_, row)| row.choice == selected.choice);
    let exact = matching.next().filter(|(_, row)| *row == selected).map(|(index, _)| index)?;
    matching.next().is_none().then_some(exact)
}

fn browse_item_id(base: Id, fallback: Id, item: &Item) -> Id {
    match &item.choice {
        BindingChoice::Community(id) => base.with(("workshop", *id)),
        _ => fallback,
    }
}

fn community_row_id(base: Id, item: &Item, ordinal: usize) -> Id {
    match &item.choice {
        BindingChoice::Community(id) => base.with(("workshop", *id)),
        _ => base.with(("local", ordinal)),
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct Picker {
    selection: Selection,
    view: View,
    epoch: u64,
    displayed: Option<u64>,
    pending: Option<Receiver<Reply>>,
    verifying: bool,
    pads: Option<usize>,
    // Outer None means no observation yet; Some(None) is an unproven roster.
    input_roster: Option<Option<EditorDeviceRoster>>,
    device_transition_frame: Option<u64>,
    document: Option<Preview>,
    notice: Option<Notice>,
    return_choice: Option<BindingChoice>,
    return_template: Option<ControllerTemplateId>,
    template_opener: Option<TemplateOpener>,
    return_template_opener: Option<TemplateOpener>,
    preview_origin: Option<CatalogPreviewOrigin>,
    verified_preview_document: Option<LayoutDocument>,
    cached_source_checked: Option<std::time::Instant>,
    return_from_undo: bool,
    return_keep: Option<client::LayoutRequest>,
    return_to_entry: bool,
    overview_opener: Option<Id>,
    overview_catalog_origin: Option<OverviewCatalogOrigin>,
    rear_anchor: Option<RearOverviewAnchor>,
    start_in_catalog: bool,
    displayed_request: Option<client::LayoutRequest>,
    root: PathBuf,
    seen: u64,
    wake: Option<InputStamp>,
    template_undo: Option<(AppId, Option<GameControllerLayout>)>,
    template_readback: Option<TemplateReadback>,
    template_readback_job: Option<TemplateReadbackJob>,
    personal_proof: Option<std::sync::Arc<PersonalProof>>,
    personal_display_turn: Option<u64>,
    personal_display_key: Option<DisplayKey>,
    personal_projection_visible: bool,
    personal_rows_checked: bool,
    personal_rows: Option<Vec<PersonalTemplate>>,
    personal_record: Option<PersonalTemplate>,
    personal_delete: bool,
    personal_confirm: bool,
    personal_edit: Option<PersonalEdit>,
    template_copy: Option<personal_save::TemplateCopy>,
    template_copy_return: Option<personal_save::TemplateCopyReturn>,
    personal_rename: Option<personal_save::PersonalRename>,
    personal_rename_return: bool,
    personal_catalog_opener: Option<PersonalCatalogOpener>,
    return_personal_catalog: Option<PersonalCatalogOpener>,
    personal_record_opener: Option<PersonalRecordOpener>,
    return_personal_record: Option<PersonalRecordOpener>,
    personal_review: Option<PersonalReview>,
    return_personal_detail: Option<PersonalRecordOpener>,
    steam_section: ControllerBindingSection,
    steam_nav_tab: Option<cfg_paint::ConfiguratorNavTab>,
    editor_tab_frame: Option<u64>,
    editor_catalog_origin: Option<EditorCatalogOrigin>,
    choose_tab: usize,
    catalog_search: CatalogSearch,
    community_state: game_input::CommunityCache,
    live_community: Option<community_browse::LiveBrowse>,
    return_catalog: Option<CatalogOpener>,
    catalog_opener: Option<CatalogOpener>,
    community_review: Option<CommunityReview>,
    catalog_refresh_pending: bool,
    after_catalog_tab: Option<usize>,
    key_base: Option<LayoutDocument>,
    key_draft: Option<LayoutDocument>,
    key_failed: bool,
    key_device: Option<(String, &'static str, u16, u16, Option<usize>, Option<u32>)>,
    key_action_set: Option<(usize, Option<serde_json::Value>)>,
    key_endpoint: Option<Option<NativeEndpoint>>,
    key_return: Option<(client::Control, bool)>,
    help_return: bool,
    preview_kind: VirtualMenuPreviewKind,
    preview_slot: usize,
    virtual_menu_paint: Option<VirtualMenuPreviewPaint>,
    r5_save_failed: bool,
    r5_editor_opener: Option<R5EditorAnchor>,
    r5_editor_return: Option<R5EditorAnchor>,
    r5_editor_transition: bool,
    r5_editor_blocked_frame: Option<u64>,
    gap9_menu_row: usize,
    rear_menu_return: Option<R5Page>,
    rear_bank_unavailable: bool,
    gap10_input: gap10_press::SheetInput,
    gap11: gap11::Demo,
    gyro_from_overview: bool,
    odin_motion: Option<OdinMotion>,
    overview_r5: bool,
    restore_gyro_focus: bool,
    // Restore the exact R5 field/gear on return from this epoch-scoped editor.
    gap4_touch_source: Option<GameControllerLayout>,
    gap4_touch_return: Option<Gap4Touch>,
    gap4_touch_failed: bool,
    calibration_visit: Option<CalibrationVisit>,
    gyro_calibration: Option<crate::bigpicture::settings::LayoutGyroCalibration>,
    gyro_calibration_origin: Option<GyroEditorPaint>,
    gyro_calibration_pose_floor: Option<std::time::Instant>,
    gyro_calibration_error: Option<String>,
    calibration_opener: Option<(cfg_paint::ConfiguratorNavTab, usize)>,
    calibration_restore: Option<(cfg_paint::ConfiguratorNavTab, usize)>,
    summary_set: usize,
    review_contact_retired: bool,
    config_review:Option<ConfigReview>,
    command_draft:Option<command_editor::Draft>,
    virtual_menu_confirm: Option<VirtualMenuConfirm>,
    overview_axis_proposal:Option<usize>,
    trigger_draft:Option<usize>,
    trigger_neutral:bool,
    stick_gear:Option<(Visit,NativeEndpoint,NativeStickSide)>,
    native_view_cache:Option<NativeViewCache>,
    native_endpoint:Option<NativeEndpoint>,
    gyro_view_cache:Option<NativeViewCache>,
    gyro_editor_paint:Option<GyroEditorPaint>,
    gyro_native_endpoint:Option<NativeEndpoint>,
    config_return:Option<ReviewOrigin>,
    native_command_return:Option<NativeCommandReturn>,
    // (overview origin, optional exact non-authorizing source anchor).
    // None anchor deliberately resolves to the safe rail/chooser.
    action_set_focus_return: Option<(bool, Option<Id>)>,
    private_set_edit: Option<PrivateSetEdit>,
    private_save: Option<personal_save::Pending>,
    private_set_return: Option<PrivateSetOperation>,
    private_return_drain: bool,
    private_set_status: Option<&'static str>,
}

const BUMPER_KEYS: [client::Control; 2] = [client::Control::LB, client::Control::RB];
const BUTTON_KEYS: [client::Control; 6] = [client::Control::A, client::Control::B, client::Control::X,
    client::Control::Y, client::Control::LB, client::Control::RB];
const DPAD_KEYS: [client::Control; 4] = [client::Control::Up, client::Control::Down, client::Control::Left, client::Control::Right];

fn dpad_device_scope(selected:Option<&NativeEndpoint>) -> Option<(String, &'static str, u16, u16, Option<usize>, Option<u32>)> {
    let snapshot=client::poll_controllers();
    if let Some(endpoint)=selected_endpoint(&snapshot,selected){
        let mut devices=snapshot.controllers.iter().filter(|p|p.id==endpoint.id() && client::pads::native_edit_endpoint(p).as_ref()==Some(&endpoint));
        let d=CalDevice::from_pad(devices.next()?)?;if devices.next().is_some(){return None;}
        // Slot reorder invalidates open review but never changes the target.
        return Some((d.id,d.backend,d.vendor,d.product,d.slot,Some(endpoint.generation())));
    }
    if selected.is_some() || client::STANDALONE_ARM{return None;}
    let [detected]=snapshot.controllers.as_slice()else{return None;};
    let d=CalDevice::from_pad(detected)?;
    let generation=client::ActionSetSummary::input_action_device_generation(&d.id);
    Some((d.id,d.backend,d.vendor,d.product,d.slot,generation))
}

struct DpadRows {
    behavior: String,
    bindings: [String; 4],
    native: [bool; 4],
    // The existing key editor edits the default legacy preset only.
    base_editable: bool,
}

impl DpadRows {
    fn from_context(ctx: Option<&ActionSetContext>, cfg: &GameControllerConfig) -> Self {
        let Some(ctx) = ctx else { return Self::read(None); };
        let selected = ctx.selected(cfg).and_then(|i| ctx.sets.get(i));
        Self::read_named(Some(&ctx.document), selected.map(|set| set.name.as_str()))
    }

    fn read(doc: Option<&LayoutDocument>) -> Self {
        Self::read_named(doc, None)
    }

    fn read_named(doc: Option<&LayoutDocument>, selected: Option<&str>) -> Self {
        let mut out = Self {
            behavior: t!("Source layout unavailable").into(),
            bindings: std::array::from_fn(|_| t!("Unknown").into()),
            native: [false; 4],
            base_editable: false,
        };
        let Some(doc) = doc else { return out; };
        let mappings = doc.mappings();
        let presets = || mappings.iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset"))
            .filter_map(|(_, v)| v.as_obj());
        let base = presets().find(|p| p.str("id") == Some("0")).or_else(|| presets().next());
        let preset = if let Some(name) = selected {
            let mut matching = presets().filter(|p| p.str("name") == Some(name));
            matching.next().filter(|_| matching.next().is_none())
        } else {
            base
        };
        let Some(preset) = preset else { return out; };
        out.base_editable = base.is_some_and(|b| std::ptr::eq(b, preset));
        let links = preset.obj("group_source_bindings");
        let mut groups = links.into_iter().flat_map(|l| l.iter()).filter_map(|(id, value)| {
            let mut tokens = value.as_str()?.split_whitespace();
            (tokens.next()? == "dpad" && tokens.next()? == "active").then_some(id)
        });
        let group = groups.next().filter(|_| groups.next().is_none()).and_then(|id| {
            let mut matching = mappings.iter().filter_map(|(k, v)| {
                let group = v.as_obj()?;
                (k.eq_ignore_ascii_case("group") && group.str("id") == Some(id)).then_some(group)
            });
            let selected = matching.next()?;
            matching.next().is_none().then_some(selected)
        });
        out.behavior = group.and_then(|g| g.str("mode")).filter(|s| !s.trim().is_empty())
            .map(|mode| mode.trim().chars().filter(|c| !c.is_control()).take(48).collect::<String>())
            .filter(|mode| !mode.is_empty()).unwrap_or_else(|| t!("D-Pad behavior not declared").into());
        let (_, sets) = client::parse_vdf_summary(&doc.write());
        let set = preset.str("name").and_then(|name| {
            let mut selectable = sets.iter().filter(|s| !s.is_layer && s.name == name);
            let selected = selectable.next()?;
            selectable.next().is_none().then_some(selected)
        });
        let legacy = doc.legacy_map();
        for (i, key) in DPAD_KEYS.into_iter().enumerate() {
            let (source, input) = key.steam();
            let direct: Vec<_> = set.into_iter().flat_map(|s| &s.bindings).filter(|(src, input_name, _)|
                src == source && input_name == input).flat_map(|(_, _, names)| names).cloned().collect();
            let group_action = group.is_some_and(|g| g.obj("gameactions").is_some());
            out.native[i] = !direct.is_empty() || group_action;
            // A legacy map is the base preset, never evidence for another set.
            let mapped: Vec<_> = if out.base_editable {
                legacy.0.get(&key).into_iter().flatten().map(|v| v.display_label()).collect()
            } else {
                Vec::new()
            };
            let mut labels = direct;
            labels.extend(mapped);
            if !labels.is_empty() {
                out.bindings[i] = labels.join(", ");
            } else if group_action {
                out.bindings[i] = t!("Game action (native Steam Input)").into();
            } else if group.is_some_and(|g| g.obj("inputs").is_some_and(|inputs| inputs.obj(input).is_none())) {
                out.bindings[i] = t!("Unbound").into();
            }
        }
        out
    }
}

fn selected_set_is_base(doc: &LayoutDocument, name: &str) -> bool {
    let presets = || doc.mappings().iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset"))
        .filter_map(|(_, value)| value.as_obj());
    let base = presets().find(|p| p.str("id") == Some("0")).or_else(|| presets().next());
    base.and_then(|preset| preset.str("name")) == Some(name)
}

fn selected_button_caption(set: &client::ActionSetSummary, control: client::Control) -> Option<String> {
    let (source, input) = control.steam();
    let labels = set.bindings.iter().filter(|(src, key, _)| src == source && key == input)
        .flat_map(|(_, _, names)| names.iter()).map(|name| summary_caption(name))
        .filter(|label| !label.is_empty()).collect::<Vec<_>>();
    (!labels.is_empty()).then(|| summary_commands(labels))
}

fn key_card(key: client::Control) -> Option<(cfg_paint::ConfiguratorNavTab, usize)> {
    BUTTON_KEYS.iter().position(|&k| k == key).map(|i| (cfg_paint::ConfiguratorNavTab::Buttons, i))
        .or_else(|| DPAD_KEYS.iter().position(|&k| k == key).map(|i| (cfg_paint::ConfiguratorNavTab::Dpad, i)))
}

fn editable_key_source(choice: &BindingChoice) -> bool {
    matches!(choice, BindingChoice::Auto | BindingChoice::Custom(_) | BindingChoice::Template(_) | BindingChoice::Community(_))
}

fn key_source(root: &Path, scope: Visit, saved: &BindingChoice) -> Option<LayoutDocument> {
    if scope.owner == 0 || scope.game == 0 || !editable_key_source(saved) { return None; }
    if *saved == BindingChoice::Auto { return Some(LayoutDocument::automatic()); }
    client::binding_document(saved, root, model::account_id(scope.owner), scope.game)
}

fn shoulder_key_source(bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice) -> Option<LayoutDocument> {
    if !editable_key_source(saved) || f.app.state.steam_id != scope.owner
        || f.app.state.phase != client::state::Phase::LoggedIn { return None; }
    if super::controller_view::selected_installation(bp, f, scope.game).is_none()
        && f.app.local.games.iter().filter(|g| g.app_id == scope.game).take(2).count() > 1 {
        return None;
    }
    selected_action_document(bp, f, scope, saved).or_else(|| {
        // This is explicitly a fresh local copy, not an inferred live source.
        (*saved == BindingChoice::Auto).then(LayoutDocument::automatic)
    })
}

fn axis_paint_proof(visit:Visit,identity:&serde_json::Value,endpoint:&NativeEndpoint,
    stamp:(u64,u64,u64,u64),tuning:ScopedAxisTuning)->Option<Id>{
    Some(Id::new(("w34-axis-presentation",visit.owner,visit.game,visit.opened,
        identity.to_string(),endpoint.id(),endpoint.generation(),stamp,serde_json::to_string(&tuning).ok()?)))
}

fn axis_review_surface_ready(bp:&BigPicture,ui:&Ui)->bool{
    use crate::bigpicture::steam_ui::controller::axis_review_input_live;
    interactive(bp,ui) && axis_review_input_live(ui)
        && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
}

fn axis_quick_presentation(display:&DisplayState,visit:Visit,saved:&BindingChoice,cfg:&GameControllerConfig,
    endpoint:Option<&NativeEndpoint>,busy:bool)->ControllerQuickAxes{
    axis_presentation(display,visit,saved,cfg,endpoint,busy,false)
}

fn axis_presentation(display:&DisplayState,visit:Visit,saved:&BindingChoice,cfg:&GameControllerConfig,
    endpoint:Option<&NativeEndpoint>,busy:bool,stick_or_trigger_editor:bool)->ControllerQuickAxes{
    if !client::STANDALONE_ARM || !editable_key_source(saved){return ControllerQuickAxes::blocked(t!("Read only"));}
    let Some(endpoint)=endpoint else{return ControllerQuickAxes::blocked(t!("Controller unavailable"));};
    if busy{return ControllerQuickAxes::blocked(t!("Game is busy"));}
    let Some(ctx)=display.ready()else{return ControllerQuickAxes::blocked(display.caption());};
    if ctx.endpoint.as_ref()!=Some(endpoint) || ctx.device.is_none() || ctx.scope.get("device").is_none(){
        return ControllerQuickAxes::blocked(t!("Controller unavailable"));
    }
    if ctx.install.is_none(){return ControllerQuickAxes::blocked(t!("No source layout"));}
    let exact_set=ctx.selected(cfg).and_then(|i|ctx.identity(i));
    let Some(identity)=axis_controls::editor_axis_scope(&ctx.scope,exact_set,
        stick_or_trigger_editor && cfg.action_set_scope.is_some()) else {
        return ControllerQuickAxes::blocked(t!("Saved selection unavailable"));
    };
    let Some(tuning)=NativeAxisGroup::desired(visit.game,&cfg.native_axes,&identity).filter(|t|t.valid())else{
        return ControllerQuickAxes::blocked(t!("Source layout unavailable"));
    };
    let Some(proof)=axis_paint_proof(visit,&identity,endpoint,(ctx.actor_login,ctx.ui_login,ctx.preferences,ctx.revision),tuning)
        else{return ControllerQuickAxes::blocked(t!("Source layout unavailable"));};
    ControllerQuickAxes{tuning:Some(tuning),proof:Some(proof),reason:t!("Saved"),pad_supported:axis_pad_capable(endpoint)}
}

impl Picker {
    fn open_private_set(&mut self, bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit,
        saved: &BindingChoice, observed: &ActionSetContext, op: PrivateSetOperation) {
        if self.view != View::Browse || !private_set_surface(bp, ui, f, scope)
            || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return; }
        let Some(proof) = display_key(bp, f, scope, saved, self.native_endpoint.as_ref()) else { return; };
        // The displayed worker's immutable snapshot is the original CAS
        // witness. Do not reopen a disk file in the confirmation UI; the
        // write worker independently reads and compares this exact document.
        let source=observed.clone();
        if source.choice!=proof.choice || source.revision!=proof.revision || source.root!=proof.root
            || source.install!=proof.copy || source.preferences!=proof.preferences
            || source.actor_login!=proof.actor_login || source.ui_login!=proof.ui_login
            || source.endpoint!=proof.endpoint
            || display_key(bp, f, scope, saved, self.native_endpoint.as_ref()).as_ref() != Some(&proof)
        { self.private_set_status = Some(t!("Settings changed or could not be saved. Go back and reopen.")); return; }
        let Some(rows) = private_set_rows(&source) else { return; };
        let draft = match &op {
            PrivateSetOperation::Add => String::new(),
            PrivateSetOperation::Rename(key) => {
                let Some((_, title)) = rows.iter().find(|(id, _)| id == key) else { return; };
                title.clone()
            }
            PrivateSetOperation::LegacyStartup => String::new(),
            PrivateSetOperation::Author(author)=>{let Some(draft)=author.draft(&source.document)else{return;};draft},
        };
        let startup_choice = source.document.custom_legacy_startup_set().map(str::to_owned);
        self.switch(View::PrivateActionSetEdit);
        self.private_set_status = None;
        self.private_set_return = None;
        let field = Id::unique(("bp-private-action-set-name", scope.owner, scope.game, scope.opened, self.epoch));
        let keyboard = (op != PrivateSetOperation::LegacyStartup && !matches!(&op,PrivateSetOperation::Author(author) if !author.starts_keyboard())).then(|| {
            let mut keyboard = crate::bigpicture::osk::OskState::game_draft();
            keyboard.sync_target(field, &draft);
            keyboard.reset_focus();
            keyboard
        });
        self.private_set_edit = Some(PrivateSetEdit {
            save_owner: std::sync::Arc::new(()),
            op, source, proof, draft, startup_choice, field, keyboard,
            confirm_after: ui.ctx().cumulative_frame_nr(), failure: None,
        });
        ui.ctx().request_repaint();
    }

    fn native_paint_scope(&mut self,bp:&BigPicture,ui:&Ui,f:&Frame,visit:Visit,saved:&BindingChoice,cfg:&GameControllerConfig)->Option<serde_json::Value>{
        let display=display_context(bp,ui,f,visit,saved,self.native_endpoint.as_ref());
        let ctx=display.ready()?;
        if !editable_key_source(saved) || ctx.scope.get("device").is_none() || (client::STANDALONE_ARM && ctx.endpoint.is_none()){return None;}
        ctx.selected(cfg).and_then(|i|ctx.identity(i)).or_else(||Some(ctx.scope.clone()))
    }
    fn gyro_paint_mode(&mut self,bp:&BigPicture,ui:&Ui,f:&Frame,visit:Visit,saved:&BindingChoice,cfg:&GameControllerConfig)->Option<GyroBehaviorMode>{
        self.gyro_editor_paint=None;
        if !client::STANDALONE_ARM{return Some(cfg.gyro_behavior);}
        let stamp=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
            client::ActionSetSummary::selection_revision(visit.game));
        let endpoint=selected_gyro_endpoint(&client::poll_controllers(),self.gyro_native_endpoint.as_ref())?;
        let display=display_context(bp,ui,f,visit,saved,self.native_endpoint.as_ref());
        let ctx=display.ready()?;
        if ctx.browse_default { return None; }
        let identity=client::pads::scoped_gyro_editor_scope(visit.owner,ctx.actor_login,visit.game,saved,&ctx.digest,&ctx.install.as_ref()?.path,&endpoint)?;
        let caps=client::pads::gyro_editor_capabilities(&endpoint)?;
        let identity=gyro_scope::scope_for_document(identity,&ctx.document,cfg)?;
        let mode=scoped_gyro_saved(cfg,visit.game,Some(&identity))?;
        if stamp!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
            client::ActionSetSummary::selection_revision(visit.game)){return None;}
        self.gyro_editor_paint=Some(GyroEditorPaint{frame:ui.ctx().cumulative_frame_nr(),visit,saved:saved.clone(),
            endpoint,identity,stamp,expected:cfg.clone(),caps});
        Some(mode)
    }
    fn open_gyro_review(&mut self,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice){
        if !client::STANDALONE_ARM{self.open_config_review(ReviewKind::Gyro,origin,bp,f,scope,saved);return;}
        if self.view!=View::Browse || !axis_review_surface_ready(bp,ui){return;}
        let Some(painted)=self.gyro_editor_paint.take()else{self.record_controller_save(false);return;};
        if painted.frame!=ui.ctx().cumulative_frame_nr()||painted.visit!=scope||painted.saved!=*saved
            ||ui.ctx().current_pass_index()!=0||ui.ctx().will_discard(){self.record_controller_save(false);return;}
        let Some(ticket)=scoped_axis_tuning_read_domain(bp,ui,f,scope.game,self.gyro_native_endpoint.as_ref(),true)else{
            self.record_controller_save(false);return;
        };
        if ticket.endpoint!=painted.endpoint||ticket.scope!=painted.identity||ticket.stamp!=painted.stamp
            ||ticket.expected!=painted.expected||ticket.visit!=painted.visit||ticket.gyro_caps!=Some(painted.caps){
            self.record_controller_save(false);return;
        }
        let Some(mut review)=ConfigReview::capture(ReviewKind::Gyro,origin,scope,saved,bp,f,Some(&ticket.endpoint))else{
            self.record_controller_save(false);return;
        };
        if review.expected!=ticket.expected || gyro_ui_scope(bp,f,scope,saved,&ticket.endpoint).as_ref()!=Some(&ticket.scope){
            self.record_controller_save(false);return;
        }
        review.axis_ticket=Some(ticket);self.switch(View::ConfigChoice);self.config_review=Some(review);
    }
    fn open_config_review(&mut self,kind:ReviewKind,origin:ReviewOrigin,bp:&BigPicture,f:&Frame,scope:Visit,saved:&BindingChoice) {
        if self.view!=View::Browse{return;}
        let Some(review)=ConfigReview::capture(kind,origin,scope,saved,bp,f,self.native_endpoint.as_ref()) else {self.record_controller_save(false);return;};
        // An observation can expire between painting and activation. Never
        // present an action-set menu consisting solely of Cancel.
        if kind==ReviewKind::ActionSet && review.action_indices().is_empty(){return;}
        let native_draft=review.native_command_draft();
        if let ReviewKind::Native(source,gear)=kind
            && review.native_scope.as_ref().and_then(|s|s.get("scope_version")).and_then(|v|v.as_u64())==Some(2)
            && (gear || native_saved_program(&review.expected,review.native_scope.as_ref(),source).is_some())
            && native_draft.is_none()
        { self.record_controller_save(false);return; }
        self.switch(View::ConfigChoice);
        self.command_draft=native_draft;
        self.config_review=Some(review);
    }
    fn open_painted_action_set_review(
        &mut self, origin: ReviewOrigin, shown: &ActionSetContext,
        bp: &BigPicture, f: &Frame, scope: Visit, saved: &BindingChoice,
    ) -> bool {
        if self.view != View::Browse { return false; }
        let Some(review) = ConfigReview::capture(
            ReviewKind::ActionSet, origin, scope, saved, bp, f, self.native_endpoint.as_ref(),
        ) else { return false; };
        if !review.sets.as_ref().is_some_and(|actual| private_set_same_source(shown, actual))
            || review.action_indices().is_empty()
        {
            return false;
        }
        self.switch(View::ConfigChoice);
        self.config_review = Some(review);
        true
    }

    fn open_overview_catalog(&mut self, visit: Visit, login: (u64, u64), saved: BindingChoice, scroll: f32, from_view: bool) {
        self.overview_catalog_origin = Some(OverviewCatalogOrigin { visit, login, saved, scroll, from_view });
        // Templates tab is a descriptive snapshot browser. Local Layouts is
        // the existing genuine managed catalog (built-in + installed + local).
        // Community remains independently accessible and retains read-only policy.
        self.after_catalog_tab = Some(1);
        self.start_in_catalog = false;
        self.editor_catalog_origin = None;
        self.selection.preview = None;
        self.document = None;
        self.preview_origin = None;
        self.verified_preview_document = None;
        self.catalog_opener = None;
        self.return_catalog = None;
        self.return_choice = None;
        self.community_review = None;
        self.return_to_entry = false;
    }

    fn open_editor_catalog(
        &mut self, visit: Visit, login: (u64, u64), tab: usize, button: EditorCatalogButton,
    ) {
        self.editor_catalog_origin = Some(EditorCatalogOrigin { visit, login, tab, button });
        if button == EditorCatalogButton::SavedLayouts {
            // This is the personal saved source, never the previously
            // selected Community/Templates tab or a stale catalog search.
            self.retire_personal_navigation();
            self.choose_tab = 1;
            self.after_catalog_tab = None;
            self.switch(View::PersonalTemplates);
        } else {
            self.switch(View::Templates);
        }
    }

    fn take_editor_catalog_return(
        &mut self, visit: Visit, login: (u64, u64), tab: usize,
    ) -> Option<EditorCatalogButton> {
        let origin = self.editor_catalog_origin.take()?;
        self.return_choice = None; // A catalog index is not an editor focus target.
        (origin.current(visit, login) && origin.tab == tab).then_some(origin.button)
    }

    fn open_axis_review(&mut self,field:AxisField,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,paint_proof:Id){
        if self.view!=View::Browse || !client::STANDALONE_ARM || !axis_review_surface_ready(bp,ui){return;}
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,scope.game,self.native_endpoint.as_ref())else{self.record_controller_save(false);return;};
        if (field.is_pad() && !axis_pad_capable(&ticket.endpoint))
            || axis_paint_proof(ticket.visit,&ticket.scope,&ticket.endpoint,ticket.stamp,ticket.tuning)!=Some(paint_proof){
            self.record_controller_save(false);return;
        }
        let Some(mut review)=ConfigReview::capture(ReviewKind::Axis(field),origin,scope,saved,bp,f,Some(&ticket.endpoint))else{self.record_controller_save(false);return;};
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){self.record_controller_save(false);return;}
        review.axis_ticket=Some(ticket);self.switch(View::ConfigChoice);self.config_review=Some(review);
    }
    fn open_stick_review(&mut self,field:StickField,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,paint_proof:Id){
        if self.view!=View::Browse || !client::STANDALONE_ARM || !axis_review_surface_ready(bp,ui){return;}
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,scope.game,self.native_endpoint.as_ref())else{self.record_controller_save(false);return;};
        if axis_paint_proof(ticket.visit,&ticket.scope,&ticket.endpoint,ticket.stamp,ticket.tuning)!=Some(paint_proof){self.record_controller_save(false);return;}
        let Some(mut review)=ConfigReview::capture(ReviewKind::Stick(field),origin,scope,saved,bp,f,Some(&ticket.endpoint))else{self.record_controller_save(false);return;};
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){self.record_controller_save(false);return;}
        review.axis_ticket=Some(ticket);self.switch(View::ConfigChoice);self.config_review=Some(review);
    }
    fn open_trigger_review(&mut self,field:TriggerField,caps:client::pads::NativeTriggerProof,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,paint_proof:Id){
        if self.view!=View::Browse || !client::STANDALONE_ARM || !axis_review_surface_ready(bp,ui){return;}
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,scope.game,self.native_endpoint.as_ref())else{self.record_controller_save(false);return;};
        if axis_paint_proof(ticket.visit,&ticket.scope,&ticket.endpoint,ticket.stamp,ticket.tuning)!=Some(paint_proof){self.record_controller_save(false);return;}
        if !field.supported(caps.caps) || client::pads::native_trigger_proof(&ticket.endpoint)!=Some(caps){self.record_controller_save(false);return;}
        let Some(mut review)=ConfigReview::capture(ReviewKind::TriggerAnalog(field,caps),origin,scope,saved,bp,f,Some(&ticket.endpoint))else{self.record_controller_save(false);return;};
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){self.record_controller_save(false);return;}
        review.axis_ticket=Some(ticket);self.switch(View::ConfigChoice);self.config_review=Some(review);
    }
    fn open_touch_mode_review(&mut self,side:usize,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice,paint_proof:Id){
        if self.view!=View::Browse || !client::STANDALONE_ARM || !axis_review_surface_ready(bp,ui){return;}
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,scope.game,self.native_endpoint.as_ref())else{self.record_controller_save(false);return;};
        if !client::pads::native_touch_capabilities(&ticket.endpoint).is_some_and(|caps|caps.supports_mode(side))
            || axis_paint_proof(ticket.visit,&ticket.scope,&ticket.endpoint,ticket.stamp,ticket.tuning)!=Some(paint_proof){
            self.record_controller_save(false);return;
        }
        let Some(mut review)=ConfigReview::capture(ReviewKind::TouchMode(side),origin,scope,saved,bp,f,Some(&ticket.endpoint))else{self.record_controller_save(false);return;};
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){self.record_controller_save(false);return;}
        review.axis_ticket=Some(ticket);self.switch(View::ConfigChoice);self.config_review=Some(review);
    }
    /// Native mode is separate from the four direction binding editors. Capture
    /// a fresh entire saved-config CAS ticket only when this row is activated.
    fn open_dpad_review(&mut self,origin:ReviewOrigin,bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,saved:&BindingChoice){
        if self.view!=View::Browse || !client::STANDALONE_ARM{return;}
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,scope.game,self.native_endpoint.as_ref())else{
            self.record_controller_save(false);return;
        };
        let Some(mut review)=ConfigReview::capture(ReviewKind::DpadMode,origin,scope,saved,bp,f,Some(&ticket.endpoint))else{
            self.record_controller_save(false);return;
        };
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){
            self.record_controller_save(false);return;
        }
        review.axis_ticket=Some(ticket);
        self.switch(View::ConfigChoice);
        self.config_review=Some(review);
    }
    fn key_scope_snapshot(cfg: &GameControllerConfig) -> (usize, Option<serde_json::Value>) {
        (cfg.active_action_set, cfg.action_set_scope.clone())
    }

    fn clear_key_draft(&mut self) {
        self.key_base = None;
        self.key_draft = None;
        self.key_device = None;
        self.key_action_set = None;
        self.key_endpoint = None;
        self.key_failed = false;
    }

    fn key_scope_matches(&self, cfg: &GameControllerConfig, endpoint: Option<&NativeEndpoint>) -> bool {
        self.key_action_set.as_ref().is_none_or(|expected| *expected == Self::key_scope_snapshot(cfg))
            && self.key_endpoint.as_ref().is_none_or(|expected| expected.as_ref() == endpoint)
    }

    fn cancel_stale_key_draft(&mut self) {
        let personal = self.personal_edit.take();
        self.clear_key_draft();
        self.key_return = None;
        if let Some(personal) = personal {
            self.switch(View::PersonalTemplates);
            self.personal_record = Some(personal.record);
        } else {
            self.switch(View::Browse);
        }
    }

    fn open_key(&mut self, key: client::Control, gear: bool, saved: &BindingChoice, root: &Path, scope: Visit) {
        let cfg = controller_config(scope.game);
        self.key_device = if DPAD_KEYS.contains(&key) { dpad_device_scope(self.native_endpoint.as_ref()) } else { None };
        self.key_action_set = Some(Self::key_scope_snapshot(&cfg));
        self.key_endpoint = Some(self.native_endpoint.clone());
        self.key_base = key_source(root, scope, saved);
        self.key_draft = self.key_base.clone();
        self.key_failed = false;
        self.switch(View::KeyBinding(key, gear));
    }
    // The default key editor may only open the document its row just showed.
    // Keep the established write/review policy; reject a newly mismatched source.
    fn open_key_checked(&mut self, key: client::Control, gear: bool, saved: &BindingChoice,
        root: &Path, scope: Visit, shown: Option<&LayoutDocument>) {
        let base = key_source(root, scope, saved);
        if shown.is_some_and(|doc| base.as_ref() != Some(doc)) {
            self.record_controller_save(false);
            return;
        }
        let cfg = controller_config(scope.game);
        self.key_device = if DPAD_KEYS.contains(&key) { dpad_device_scope(self.native_endpoint.as_ref()) } else { None };
        self.key_action_set = Some(Self::key_scope_snapshot(&cfg));
        self.key_endpoint = Some(self.native_endpoint.clone());
        self.key_base = base;
        self.key_draft = self.key_base.clone();
        self.key_failed = false;
        self.switch(View::KeyBinding(key, gear));
    }

    fn reject_key_save(&mut self) {
        // A rejected/stale copy must not leave a misleading edited draft.
        // No change to the currently selected binding or its document.
        self.key_draft = self.key_base.clone();
        self.key_failed = true;
    }

    fn finish_layout_commit(&mut self, accepted: Option<BindingChoice>) {
        self.document = None;
        self.selection.preview = None;
        self.preview_origin = None;
        if let Some(saved) = accepted {
            self.notice = Some(Notice::SelectionPendingPersistence);
            self.catalog_opener = None;
            self.return_from_undo = false;
            self.return_choice = Some(saved);
            self.switch(View::Browse);
        } else {
            // No automatic retry or stale confirm: only the navigation origin survives.
            self.notice = Some(Notice::ControllerSaveFailed);
            self.switch(View::Failed);
        }
    }

    fn record_controller_save(&mut self, saved: bool) {
        if !saved {
            self.notice = Some(Notice::ControllerSaveFailed);
        } else if matches!(self.notice, Some(Notice::ControllerSaveFailed)) {
            self.notice = None;
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view != View::Closed
    }

    fn save_template_snapshot(
        &mut self,
        app_id: AppId,
        template: ControllerTemplateId,
        load: impl FnOnce() -> (templates::GameControllerLayoutStore, templates::LayoutLoadStatus),
        save: impl FnOnce(&templates::GameControllerLayoutStore) -> std::io::Result<()>,
    ) {
        let result = (|| {
            let mut store = load_template_snapshot_for_write(load)?;
            let previous = apply_template_snapshot(&mut store, app_id, template)
                .map_err(|_| TemplateSnapshotFailure::Invalid)?;
            save(&store).map_err(|_| TemplateSnapshotFailure::Write)?;
            self.template_undo = Some((app_id, previous));
            Ok(Notice::TemplateApplied)
        })();
        self.finish_template_snapshot(result);
    }

    fn undo_template_snapshot(
        &mut self,
        app_id: AppId,
        load: impl FnOnce() -> (templates::GameControllerLayoutStore, templates::LayoutLoadStatus),
        save: impl FnOnce(&templates::GameControllerLayoutStore) -> std::io::Result<()>,
    ) {
        let Some((owner, previous)) = self.template_undo.as_ref() else { return };
        if *owner != app_id {
            return;
        }
        // Keep the original receipt until the existing writer confirms success.
        let previous = previous.clone();
        let result = (|| {
            let mut store = load_template_snapshot_for_write(load)?;
            revert_template_snapshot(&mut store, app_id, previous)
                .map_err(|_| TemplateSnapshotFailure::Invalid)?;
            save(&store).map_err(|_| TemplateSnapshotFailure::Write)?;
            self.template_undo = None;
            Ok(Notice::TemplateReverted)
        })();
        self.finish_template_snapshot(result);
    }

    fn finish_template_snapshot(&mut self, result: Result<Notice, TemplateSnapshotFailure>) {
        match result {
            Ok(notice) => {
                self.notice = Some(notice);
                self.switch(View::Browse);
            }
            Err(error) => {
                // Stay at the same button with the reason and all retry state.
                self.notice = Some(Notice::TemplateSnapshotFailed(error));
            }
        }
    }

    fn continuous(&mut self, root: &Path, frame: u64, wake: Option<InputStamp>) -> bool {
        if self.root.as_path() != root || wake != self.wake || frame < self.seen || frame > self.seen.saturating_add(1) {
            return false;
        }
        self.seen = frame;
        true
    }

    fn editing_rear(&self) -> RearKey {
        self.r5_editor_opener.as_ref().map(|a| a.key)
            .or_else(|| self.rear_anchor.as_ref().and_then(|a| RearKey::at(a.slot)))
            .unwrap_or(RearKey::R5)
    }
    fn rear_scope(&self) -> Option<&R5EditorScope> {
        self.r5_editor_opener.as_ref().map(|a| &a.scope)
            .or_else(|| self.rear_anchor.as_ref().map(|a| &a.editor))
    }
    fn overview_rear_root(&self) -> R5Page {
        self.rear_anchor.as_ref().map_or(R5Page::Menu, |a| overview_root_for(a.source))
    }
    fn open_rear_fallback(&mut self, slot: usize, gear: bool, origin: ReviewOrigin,
        scope: Visit, f: &Frame, rear_bank: Option<&serde_json::Value>) {
        if self.view != View::Browse { return; }
        let Some(key) = RearKey::at(slot) else { return };
        let Some(scope) = R5EditorScope::capture(scope, catalog_login(f), self.wake, &client::poll_controllers(), self.native_endpoint.as_ref())
            .map(|editor| editor.with_bank(rear_bank))
            else { self.record_controller_save(false); return };
        self.open_r5_editor(R5EditorAnchor { origin: Some(origin), key, scope, scroll: 0.0,
            control: if gear { R5EditorControl::Gear } else { R5EditorControl::Binding } });
    }
    fn open_r5_editor(&mut self, opener: R5EditorAnchor) {
        let root = opener.control.root();
        self.r5_save_failed = false;
        self.r5_editor_opener = Some(opener);
        self.switch(View::R5(root));
    }

    fn finish_r5_editor_root(&mut self, page: R5Page) -> bool {
        if !self.r5_editor_opener.as_ref().is_some_and(|anchor| anchor.control.root() == page) {
            return false;
        }
        let opener = self.r5_editor_opener.take();
        if let Some(origin) = opener.as_ref().and_then(|a| a.origin) {
            self.r5_save_failed = false;
            self.switch(View::Browse);
            self.config_return = Some(origin);
            self.r5_editor_transition = true;
            return true;
        }
        self.steam_nav_tab = Some(cfg_paint::ConfiguratorNavTab::Buttons);
        self.steam_section = section_for_nav_tab(cfg_paint::ConfiguratorNavTab::Buttons);
        self.r5_save_failed = false;
        self.switch(View::Browse);
        self.r5_editor_return = opener;
        self.r5_editor_transition = true;
        true
    }

    fn r5_editor_navigation_ready(&mut self, frame: u64) -> bool {
        if std::mem::take(&mut self.r5_editor_transition) {
            self.r5_editor_blocked_frame = Some(frame);
        }
        self.r5_editor_blocked_frame != Some(frame)
    }

    fn claim_r5_editor_edit(&mut self, frame: u64) -> bool {
        if self.rear_scope().is_none() {
            return true; // Legacy R5 paths retain their own input gates.
        }
        if !self.r5_editor_navigation_ready(frame) {
            return false;
        }
        self.r5_editor_blocked_frame = Some(frame);
        true
    }

    // The retained Arc is immutable: warm repaint is pointer equality. Only
    // a worker refresh compares document and exact scope; a changed document
    // (even same path) retires the visit rather than replacing the review.
    fn accept_personal_projection(&mut self, proof:&std::sync::Arc<PersonalProof>)->bool {
        if let Some(previous)=self.personal_proof.as_ref(){
            if std::sync::Arc::ptr_eq(previous,proof){return true;}
            if previous.as_ref()!=proof.as_ref(){return false;}
        }
        self.personal_proof=Some(proof.clone());true
    }

    fn retire_personal_navigation(&mut self) {
        self.personal_catalog_opener = None;
        self.return_personal_catalog = None;
        self.personal_record_opener = None;
        self.return_personal_record = None;
        self.return_personal_detail = None;
        self.personal_review = None;
        self.personal_rename = None;
        self.personal_rename_return = false;
    }

    fn reject_personal_record(&mut self) {
        // Never select the replacement record (even a reused title/id). Keep
        // the original list/catalog back route and require a fresh read/tap.
        self.personal_record = None;
        self.personal_rows = None;
        self.personal_rows_checked = false;
        self.personal_confirm = false;
        self.personal_delete = false;
        self.personal_review = None;
        self.personal_record_opener = None;
        self.return_personal_record = None;
        self.return_personal_detail = None;
        self.notice = Some(Notice::ControllerSaveFailed);
        self.switch(View::PersonalTemplates);
    }

    fn cancel_personal_review(&mut self) {
        self.return_personal_detail = self.personal_review.take().map(|review| PersonalRecordOpener {
            scope: review.record.scope, id: review.record.id, revision: review.record.revision,
            scroll: review.origin_scroll,
        });
        self.personal_confirm = false;
        self.personal_delete = false;
        self.switch(View::PersonalTemplates);
    }

    fn switch(&mut self, view: View) {
        if !matches!(view, View::Templates | View::CachedCommunity) { self.live_community = None; }
        self.virtual_menu_confirm = None;
        self.virtual_menu_paint = None;
        if view != View::OdinMotion { self.odin_motion = None; }
        self.action_set_focus_return = None;
        self.native_command_return = None;
        self.private_return_drain = false;
        if matches!(view, View::R5(_)) {
            if self.rear_scope().is_some() {
                self.r5_editor_transition = true;
            }
        } else {
            self.r5_editor_opener = None;
            self.r5_editor_return = None;
            self.r5_editor_transition = false;
            self.r5_editor_blocked_frame = None;
        }
        if !matches!(view, View::Loading | View::Preview | View::Confirm | View::Verified | View::CachedCommunity) {
            self.community_review = None;
        }
        // Retire the display evidence on every transition including Back to
        // the chooser after saving/deleting. A pending worker is accepted
        // only if its observed key AND epoch match, never by an old result.
        self.template_readback = None;
        if let Some(job) = self.template_readback_job.as_mut() { job.retired = true; }
        self.personal_display_turn = None;
        self.personal_projection_visible = false;
        if view != self.view {
            self.personal_display_key = None;
            self.personal_review = None;
            self.personal_proof = None;
            self.personal_rows_checked = false;
            self.personal_rows = None;
            self.personal_record = None;
            self.personal_delete = false;
            self.personal_confirm = false;
        }
        if !matches!(view, View::KeyBinding(..)) {
            self.personal_edit = None;
            self.clear_key_draft();
        }
        if view != View::Browse {
            self.key_return = None;
        }
        self.template_copy = None;
        self.template_copy_return = None;
        self.personal_rename = None;
        self.personal_rename_return = false;
        if matches!(view, View::Closed | View::Browse) { self.retire_personal_navigation(); }
        if view != View::Templates {
            self.catalog_search.finish(false);
        }
        if view != View::PrivateActionSetEdit { self.private_set_edit = None; self.private_save = None; }
        if view == View::Closed {
            self.editor_catalog_origin = None;
            self.private_set_return = None;
            self.private_set_status = None;
        }
        if view != View::ConfigChoice { self.trigger_draft=None;self.trigger_neutral=false;self.overview_axis_proposal=None; self.command_draft=None; }
        if matches!(view, View::Browse | View::Closed) {
            self.catalog_search = CatalogSearch::default();
        }
        self.native_view_cache=None;
        self.gyro_view_cache=None;
        self.gyro_editor_paint=None;
        if view != View::Calibration { self.calibration_visit = None; }
        if view != View::GyroCalibration {
            self.gyro_calibration_origin = None;
            self.gyro_calibration_pose_floor = None;
            self.gyro_calibration = None;
            self.gyro_calibration_error = None;
        }
        self.rear_bank_unavailable = false;
        self.rear_menu_return = match (self.view, view) {
            (View::R5(child), View::R5(R5Page::Menu)) if child.parent() == Some(R5Page::Menu) => Some(child),
            _ => None,
        };
        if let Some(row) = self.rear_menu_return.and_then(R5Page::gap9_row) {
            self.gap9_menu_row = row;
        }
        if view == View::R5(R5Page::Menu) && !matches!(self.view, View::R5(_)) {
            self.gap9_menu_row = 0;
        }
        self.gap11 = gap11::Demo::default();
        self.pending = None;
        self.verifying = false;
        self.displayed_request = None;
        self.return_template = None;
        self.return_template_opener = None;
        if !matches!(view, View::TemplatePreview(_)) { self.template_opener = None; }
        if !matches!(view, View::Loading | View::Preview | View::Confirm | View::Verified | View::Failed | View::CachedCommunity) {
            self.preview_origin = None;
        }
        if !matches!(view, View::Loading | View::Verified) { self.verified_preview_document = None; }
        if !matches!(view, View::CachedCommunity | View::Preview | View::Confirm)
            || (matches!(view, View::Preview | View::Confirm) && view != self.view) {
            self.cached_source_checked = None;
        }
        if view == View::Failed {
            self.document = None;
            self.summary_set = 0;
        }
        if view == View::PersonalTemplates && self.view != View::PersonalTemplates {
            self.summary_set = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.view = view;
    }

    // Invalidate approvals before poll(), including a verification that has
    // already replied. A steady zero count must still allow touch controls.
    fn sync_devices(&mut self, pads: usize) -> bool {
        let Some(previous) = self.pads.replace(pads) else { return false };
        if previous == pads {
            return false;
        }
        self.retire_device_inputs();
        true
    }

    fn sync_device_roster(&mut self, pads: usize, roster: Option<EditorDeviceRoster>) -> bool {
        let changed = self.input_roster.replace(roster)
            .is_some_and(|previous| Some(previous) != self.input_roster);
        if self.sync_devices(pads) { return true; }
        if changed { self.retire_device_inputs(); }
        changed
    }

    fn apply_roster_current(&self, now: Option<&EditorDeviceRoster>) -> bool {
        self.input_roster.as_ref().and_then(Option::as_ref).zip(now)
            .is_some_and(|(expected, actual)| expected == actual)
    }

    fn retire_device_inputs(&mut self) {
        self.retire_catalog_device_preview();
        self.displayed = None;
        self.displayed_request = None;
        self.catalog_search.finish(false);
        self.editor_catalog_origin = None;
        self.template_readback = None;
        if let Some(job) = self.template_readback_job.as_mut() { job.retired = true; }
        if matches!(self.view, View::TemplatePreview(_) | View::PersonalTemplates) {
            // Same-count reconnects and explicit endpoint changes must
            // retire the old selected/saved record and any confirmation.
            self.retire_personal_navigation();
            self.choose_tab = 0;
            self.switch(View::Templates);
        }
        if let Some(c) = self.calibration_visit.as_mut() { c.invalidate(); }
        let epoch = self.epoch;
        // Retire any open command draft before stepping out of ConfigChoice so
        // device/roster changes never drop into a subpage or Discard prompt.
        self.command_draft = None;
        if matches!(self.view, View::Confirm | View::Keep(_) | View::Verified | View::ConfigChoice
            | View::PrivateActionSetEdit | View::KeyBinding(..))
            || (self.view == View::Loading && self.verifying)
        {
            self.back();
        }
        if self.epoch == epoch {
            // Rekey the actual touch targets even where the screen remains open.
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.config_return = None;
        self.native_command_return = None;
        self.action_set_focus_return = None;
        self.key_return = None;
    }

    fn review_keep(&mut self, pending: Option<client::LayoutRequest>) {
        if let View::Keep(request) = self.view && pending != Some(request) {
            self.back();
        }
    }

    // Preserve the visit's undo only. A drawer or loss of focus cancels
    // the prompt and its worker before any result can be collected.
    fn interrupt(&mut self) {
        self.config_review=None;self.config_return=None;
        self.switch(View::Closed);
        self.displayed = None;
        self.selection.items.clear();
        self.selection.preview = None;
        self.document = None;
        self.notice = None;
        self.return_choice = None;
        self.return_from_undo = false;
        self.return_keep = None;
        self.return_to_entry = true;
        self.clear_key_draft();
        self.key_return = None;
        self.help_return = false;
        self.overview_r5 = false;
        self.catalog_opener = None;
        self.return_catalog = None;
        self.catalog_refresh_pending = false;
        self.after_catalog_tab = None;
    }

    fn take_catalog_return_for_render(&mut self, scope: Visit, login: (u64, u64)) -> Option<CatalogOpener> {
        self.return_catalog.take().filter(|opener| opener.current(scope, login))
    }

    pub(in crate::bigpicture) fn back(&mut self) -> bool {
        if let Some(edit) = self.template_copy.take() {
            self.template_copy_return = Some(edit.cancel());
            self.displayed = None;
            return true;
        }
        if self.template_copy_return.is_some() && self.displayed != Some(self.epoch) { return true; }
        if self.r5_editor_transition || self.r5_editor_return.is_some() || self.return_template_opener.is_some()
            || (self.return_catalog.is_some() && self.view == View::Templates)
            || self.return_personal_catalog.is_some() || self.return_personal_record.is_some()
            || self.return_personal_detail.is_some()
            || (self.action_set_focus_return.is_some() && (self.return_to_entry || self.displayed != Some(self.epoch)))
            || (self.private_set_return.is_some() && self.displayed != Some(self.epoch))
            || (self.native_command_return.is_some() && self.displayed != Some(self.epoch)) {
            // A retired view has not painted its return yet. Consume duplicate Back.
            return true;
        }
        if self.view == View::Closed {
            return false;
        }
        if self.view == View::Browse && self.private_set_return.is_some() {
            self.private_set_return = None;
            self.private_return_drain = false;
        }
        if self.view == View::Templates && self.catalog_search.editing() {
            self.catalog_search.finish(false);
            self.catalog_search.restore = true;
            self.displayed = None;
            return true;
        }
        if self.view == View::PrivateActionSetEdit {
            let opener = self.private_set_edit.take().map(|edit| edit.op);
            self.switch(View::Browse);
            self.private_set_return = opener;
            return true;
        }
        if self.view==View::ConfigChoice {
            if let Some(draft)=self.command_draft.as_mut() {
                // Consume duplicate hardware Back before a replacement command
                // subpage or Discard confirmation has painted once.
                if draft.awaiting_paint() || draft.back() { return true; }
            }
            self.command_draft=None;
            let review=self.config_review.take();
            let origin=review.as_ref().map(|r|r.origin);
            let native_return=review.as_ref().and_then(NativeCommandReturn::capture);
            let action_return=review.as_ref().and_then(|r| {
                let (overview, proof)=match r.origin {
                    ReviewOrigin::OverviewActionSet(proof)=>(true,proof),
                    ReviewOrigin::EditorActionSetGear(proof)=>(false,proof),
                    _=>return None,
                };
                let anchor=r.sets.as_ref().and_then(|ctx| action_index_for_overview(ctx,r.scope,proof)
                    .and_then(|index| ctx.action_set_focus_key(r.scope,index)));
                Some((overview,anchor))
            });
            if matches!(origin, Some(ReviewOrigin::OverviewAxis(_) | ReviewOrigin::OverviewActionSet(_))) {
                self.return_to_entry=true;
                self.switch(View::Closed);
            }else{
                self.config_return=origin;
                self.switch(View::Browse);
                self.native_command_return=native_return;
            }
            self.action_set_focus_return=action_return;
            return true;
        }
        if let View::KeyBinding(key, gear) = self.view {
            let personal = self.personal_edit.take();
            self.clear_key_draft();
            if let Some(personal) = personal {
                self.switch(View::PersonalTemplates);
                self.personal_record = Some(personal.record);
            } else {
                self.key_return = Some((key, gear));
                self.switch(View::Browse);
            }
            return true;
        }
        if self.view == View::PersonalTemplates {
            if matches!(self.notice, Some(Notice::PersonalRenamed(..))) { self.notice = None; }
            if self.personal_rename.take().is_some() {
                self.personal_rename_return = true;
                self.displayed = None;
            } else if self.personal_delete || self.personal_confirm {
                self.cancel_personal_review();
            } else if self.personal_record.take().is_some() {
                self.summary_set=0;
                let opener = self.personal_record_opener.take();
                self.switch(View::PersonalTemplates);
                self.return_personal_record = opener;
            } else if self.personal_catalog_opener.is_none()
                && self.editor_catalog_origin.as_ref().is_some_and(|origin|
                    origin.button == EditorCatalogButton::SavedLayouts)
            {
                // Direct editor Saved Layouts returns to that exact scoped
                // opener, without a detour to a previously browsed catalog.
                self.switch(View::Browse);
            } else {
                let opener = self.personal_catalog_opener.take();
                self.choose_tab = opener.as_ref().map_or(1, |origin| origin.tab);
                self.catalog_refresh_pending = opener.as_ref().is_some_and(|origin|
                    matches!(&origin.target,PersonalReturnTarget::Catalog(_)));
                self.switch(View::Templates);
                self.return_personal_catalog = opener;
                self.personal_record_opener = None;
            }
            return true;
        }
        if self.view == View::ActionSetHelp {
            self.switch(View::Browse);
            self.help_return = true;
            return true;
        }
        if self.view == View::CachedCommunity ||
            (self.catalog_opener.is_some() && matches!(self.view, View::Preview | View::Failed | View::Loading | View::Verified)) {
            self.return_catalog = self.catalog_opener.take();
            self.catalog_refresh_pending = true;
            self.document = None;
            self.selection.preview = None;
            self.switch(View::Templates);
            return true;
        }
        if let View::Gap4RightPad(page) = self.view {
            self.gap4_touch_source=None;
            self.gap4_touch_return=Some(page);
            self.gap4_touch_failed=false;
            self.switch(View::Browse);
            return true;
        }
        if matches!(self.view, View::GyroIntro | View::GyroChoices) {
            self.return_to_entry = self.gyro_from_overview;
            self.restore_gyro_focus = !self.gyro_from_overview;
            self.switch(if self.gyro_from_overview { View::Closed } else { View::Browse });
            return true;
        }
        if matches!(self.view, View::OverviewHelp | View::OverviewPaddle(..) | View::OverviewGyro | View::OdinMotion) {
            self.return_to_entry = true;
            self.switch(View::Closed);
            return true;
        }
        if let View::R5(page) = self.view {
            if self.gap11.keys {
                // Cancel the transient key-family preview, not the real pad editor.
                self.switch(View::R5(page));
                return true;
            }
            if self.finish_r5_editor_root(page) {
                return true;
            }
            let root_page = self.overview_rear_root();
            if page == root_page && std::mem::take(&mut self.overview_r5) {
                self.return_to_entry = true;
                self.switch(View::Closed);
            } else {
                self.switch(page.parent().map_or(View::Browse, View::R5));
            }
            self.r5_save_failed = false;
            return true;
        }
        if self.view == View::Confirm {
            self.switch(View::Preview);
            return true;
        }
        if let View::TemplatePreview(template) = self.view {
            let opener = self.template_opener.take().filter(|opener| opener.template == template);
            self.switch(View::Templates);
            self.return_template = Some(template);
            self.return_template_opener = opener;
            return true;
        }
        if matches!(self.view, View::Calibration | View::GyroCalibration) {
            self.calibration_restore = self.calibration_opener.take();
            if let Some((tab, _)) = self.calibration_restore {
                self.steam_nav_tab = Some(tab);
                self.steam_section = section_for_nav_tab(tab);
            }
            self.switch(View::Browse);
            return true;
        }
        if self.view == View::Templates && self.overview_catalog_origin.is_none() {
            self.switch(View::Browse);
            return true;
        }
        let keep_request = match self.view {
            View::Keep(request) => Some(request),
            _ => None,
        };
        let next = if self.view == View::Browse || self.view == View::Templates || self.selection.items.is_empty() {
            View::Closed
        } else {
            View::Browse
        };
        self.return_to_entry = next == View::Closed;
        self.return_choice = self.selection.preview.take().map(|entry| entry.choice);
        self.return_keep = if self.return_to_entry { None } else { keep_request };
        self.document = None;
        if self.return_to_entry {
            self.return_from_undo = false;
            self.selection.items.clear();
            self.notice = None;
        }
        self.switch(next);
        true
    }

    fn retire_to_entry() -> Self {
        Self { return_to_entry: true, ..Self::default() }
    }

    fn reload_catalog(&mut self, ctx: &egui::Context, root: &Path, scope: Visit) {
        self.selection.preview = None;
        self.document = None;
        self.preview_origin = None;
        self.verified_preview_document = None;
        self.notice = None;
        self.return_choice = None;
        self.return_from_undo = false;
        self.return_keep = None;
        let root = root.to_path_buf();
        self.community_state = game_input::CommunityCache::NotLoaded;
        self.reload_return_catalog(|picker| picker.load(ctx, move || scoped_items(&root, scope)));
    }

    // Each request has a private receiver. Closing or replacing the picker
    // drops that receiver, even for the same app and a same-named layout.
    fn load(&mut self, ctx: &egui::Context, read: impl FnOnce() -> Reply + Send + 'static) {
        self.switch(View::Loading);
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        if std::thread::Builder::new().name("bp-local-layout".into()).spawn(move || {
            if tx.send(read()).is_ok() {
                ctx.request_repaint();
            }
        }).is_err() {
            self.switch(View::Failed);
        }
    }

    fn poll(&mut self) {
        let Some(receiver) = self.pending.as_ref() else { return };
        match receiver.try_recv() {
            Ok(Reply::Items(items, cache_state)) if !self.verifying => {
                self.selection.items = items;
                self.community_state = cache_state;
                if let Some(tab) = self.after_catalog_tab.take() {
                    self.choose_tab = tab;
                    self.switch(View::Templates);
                } else {
                    self.switch(View::Browse);
                }
            }
            Ok(Reply::Document(Some(doc))) if !self.verifying => {
                self.document = Some(doc);
                self.switch(View::Preview);
            }
            Ok(Reply::Checked(matched)) => self.switch(if self.verifying && matched { View::Verified } else { View::Failed }),
            Ok(Reply::Document(None)) => {
                if self.return_from_undo {
                    self.selection.undo = None;
                    self.return_from_undo = false;
                }
                self.switch(View::Failed);
            }
            Ok(_) | Err(TryRecvError::Disconnected) => self.switch(View::Failed),
            Err(TryRecvError::Empty) => {}
        }
    }

    fn capture_community_review(&mut self, visit: Visit, f: &Frame) {
        self.community_review = self.selection.preview.as_ref().and_then(|item| {
            let BindingChoice::Community(id) = &item.choice else { return None };
            let device = dpad_device_scope(self.native_endpoint.as_ref())?;
            (device.5.is_some_and(|generation| generation != 0) && *id != 0).then_some(CommunityReview {
                visit, id: *id, login: (f.app.state.launch_epoch, f.app.qam_identity_epochs().0), device, verified_document: None,
            })
        });
    }

    fn community_action_current(&self, visit: Visit, f: &Frame) -> bool {
        let Some(item) = self.selection.preview.as_ref() else { return false };
        if !matches!(&item.choice, BindingChoice::Community(_)) { return true; }
        let device = dpad_device_scope(self.native_endpoint.as_ref());
        self.community_review.as_ref().is_some_and(|review| review.matches(visit, (f.app.state.launch_epoch, f.app.qam_identity_epochs().0), &item.choice, device.as_ref()))
    }

    fn cached_preview_matches(&self, actual: Option<&LayoutDocument>) -> bool {
        self.selection.preview.as_ref().zip(self.document.as_ref()).is_some_and(|(item, preview)|
            matches!(&item.choice, BindingChoice::Community(_))
                && actual == Some(&preview.document)
                && item.matches_header(preview.document.title(), preview.document.mappings().str("controller_type")))
    }

    fn cached_community_preview(&self, visit: Visit, login: (u64, u64)) -> Option<(&Item, &Preview)> {
        let item = self.selection.preview.as_ref()?;
        let preview = self.document.as_ref()?;
        (self.view == View::CachedCommunity
            && matches!(item.choice, BindingChoice::Community(id) if id != 0)
            && self.preview_origin.as_ref().is_some_and(|origin| origin.current(visit, login, Some(item)))
            && exact_catalog_index(&self.selection.items, item).is_some()
            && item.matches_header(preview.document.title(), preview.document.mappings().str("controller_type")))
            .then_some((item, preview))
    }

    /// Only a still-open, identity-bound cached snapshot can be rechecked.
    /// This uses the existing managed local read, never Workshop networking.
    fn refresh_cached_preview(&mut self, ui: &Ui, f: &Frame, visit: Visit) -> bool {
        if self.view != View::CachedCommunity || self.document.is_none() { return false; }
        let interval = std::time::Duration::from_secs(1);
        let now = std::time::Instant::now();
        let current = self.cached_community_preview(visit, catalog_login(f)).map(|(item, _)| item.choice.clone());
        if current.is_none() || self.cached_source_checked.is_none_or(|checked| now.saturating_duration_since(checked) >= interval) {
            self.cached_source_checked = Some(now);
            let actual = current.and_then(|choice| client::binding_document(&choice, &f.app.local.steam_root,
                model::account_id(visit.owner), visit.game));
            if self.retire_changed_cached_preview(actual.as_ref()) {
                ui.ctx().request_repaint();
                return true;
            }
        }
        ui.ctx().request_repaint_after(interval);
        false
    }

    fn prune_browse_undo(&mut self, saved: &BindingChoice) -> bool {
        if self.selection.prune_stale_undo(saved) {
            self.return_from_undo = false;
            true
        } else {
            false
        }
    }

    fn managed_preview_allowed(&self, visit: Visit, login: (u64, u64), item: &Item) -> bool {
        self.preview_origin
            .as_ref()
            .is_some_and(|origin| origin.current(visit, login, Some(item)))
            && (exact_catalog_index(&self.selection.items, item).is_some()
                || self.selection.restoring_uncataloged_preview(item))
    }

    fn preview_header_matches(&self, item: &Item, doc: &LayoutDocument) -> bool {
        let uncataloged_undo = self.selection.restoring_uncataloged_preview(item)
            && item.title.is_empty()
            && item.kind.is_empty();
        uncataloged_undo || item.matches_header(doc.title(), doc.mappings().str("controller_type"))
    }

    fn refresh_managed_preview_with(
        &mut self,
        visit: Visit,
        login: (u64, u64),
        now: std::time::Instant,
        read_doc: impl FnOnce(&BindingChoice) -> Option<LayoutDocument>,
    ) -> (bool, bool) {
        if !matches!(self.view, View::Preview | View::Confirm) {
            return (false, false);
        }
        let item = self.selection.preview.as_ref();
        let valid = item.is_some_and(|item| self.managed_preview_allowed(visit, login, item));
        let automatic = item.is_some_and(|item| item.choice == BindingChoice::Auto);
        if valid && automatic && self.document.is_none() {
            return (false, false);
        }
        let interval = std::time::Duration::from_secs(1);
        let due = self.cached_source_checked.is_none_or(|checked| now.saturating_duration_since(checked) >= interval);
        let current = valid && !automatic && self.document.is_some() && (!due || {
            self.cached_source_checked = Some(now);
            let actual = item.and_then(|item| read_doc(&item.choice));
            community_browse::reviewed_document_current(self.document.as_ref().map(|p| &p.document), actual.as_ref())
        });
        if current {
            return (false, true);
        }
        self.document = None;
        self.preview_origin = None;
        self.selection.preview = None;
        self.verified_preview_document = None;
        self.community_review = None;
        self.displayed = None;
        self.switch(View::Failed);
        (true, false)
    }

    /// A failed/replaced managed document must stop painting immediately,
    /// not merely reject the later Apply. Keep the original card ticket for
    /// Back/Refresh and never import a new, unseen body in its place.
    fn refresh_managed_preview(&mut self, ui: &Ui, f: &Frame, visit: Visit) -> bool {
        let (retired, recheck) = self.refresh_managed_preview_with(
            visit,
            catalog_login(f),
            std::time::Instant::now(),
            |choice| {
                client::binding_document(
                    choice,
                    &f.app.local.steam_root,
                    model::account_id(visit.owner),
                    visit.game,
                )
            },
        );
        if retired {
            ui.ctx().request_repaint();
            true
        } else {
            if recheck {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
            false
        }
    }

    fn retire_changed_cached_preview(&mut self, actual: Option<&LayoutDocument>) -> bool {
        if self.cached_preview_matches(actual) {
            return false;
        }
        // Never replace the reviewed snapshot with unseen contents. Preserve
        // only the opener: Refresh/Back returns to its tab for a new review.
        self.document = None;
        self.preview_origin = None;
        self.selection.preview = None;
        self.community_review = None;
        self.displayed = None;
        self.summary_set = 0;
        true
    }

    fn verified_target_matches(&self, actual: Option<&LayoutDocument>) -> bool {
        let Some(item) = self.selection.preview.as_ref() else { return false };
        if item.choice == BindingChoice::Auto { return actual.is_none(); }
        let same_document = self.verified_preview_document.as_ref().is_some_and(|expected|
            actual == Some(expected) && self.preview_header_matches(item, expected));
        same_document && (!matches!(&item.choice, BindingChoice::Community(_))
            || self.community_review.as_ref().is_some_and(|review| review.version_matches(actual)))
    }

    fn preview_version_current(&self, visit: Visit, f: &Frame) -> bool {
        let Some(item) = self.selection.preview.as_ref() else { return false };
        if !self.community_action_current(visit, f) { return false; }
        if item.choice == BindingChoice::Auto { return self.verified_target_matches(None); }
        // Verification ran on a worker. The source can change between that
        // result and this final existing save boundary, including local templates.
        let actual = client::binding_document(&item.choice, &f.app.local.steam_root, model::account_id(visit.owner), visit.game);
        self.verified_target_matches(actual.as_ref())
    }

    fn preview(&mut self, ui: &Ui, f: &Frame, visit: Visit) {
        let verifying = self.view == View::Confirm;
        if !verifying {
            self.document = None;
            self.verified_preview_document = None;
            self.notice = None;
            self.summary_set = 0;
            self.capture_community_review(visit, f);
            self.preview_origin = self.selection.preview.as_ref().map(|item| CatalogPreviewOrigin {
                visit, login: catalog_login(f), item: item.clone(),
            });
        } else if !self.community_action_current(visit, f)
            || self.preview_origin.as_ref().is_none_or(|origin|
                !origin.current(visit, catalog_login(f), self.selection.preview.as_ref()))
        {
            self.switch(View::Failed);
            return;
        }
        let Some(entry) = self.selection.preview.as_ref() else { return };
        let choice = entry.choice.clone();
        if matches!(choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)) {
            self.switch(View::Failed);
        } else if choice == BindingChoice::Auto {
            self.switch(if verifying { View::Verified } else { View::Preview });
        } else {
            let root = f.app.local.steam_root.clone();
            let selected = entry.clone();
            let uncataloged_undo = self.selection.restoring_uncataloged_preview(entry)
                && entry.title.is_empty()
                && entry.kind.is_empty();
            let previous = self.document.take();
            if verifying {
                self.verified_preview_document = previous.as_ref().map(|preview| preview.document.clone());
                if let Some(review) = self.community_review.as_mut() {
                    review.verified_document = self.verified_preview_document.clone();
                }
            }
            self.load(ui.ctx(), move || {
                let read = client::binding_document(&choice, &root, model::account_id(visit.owner), visit.game);
                if verifying {
                    Reply::Checked(previous.zip(read).is_some_and(|(preview, doc)| preview.document == doc))
                } else {
                    Reply::Document(read.filter(|doc| {
                        uncataloged_undo || selected.matches_header(doc.title(), doc.mappings().str("controller_type"))
                    }).map(Preview::new))
                }
            });
            self.verifying = verifying && self.view == View::Loading;
        }
    }
}

fn visit(bp: &BigPicture, f: &Frame, game: AppId) -> Option<Visit> {
    let owner = f.app.state.steam_id;
    (bp.page() == Page::Controller(game) && !f.app.exiting && !f.app.demo && f.app.state.account != "demo" && owner != 0 && model::account_id(owner) != 0 && game != 0
        && f.app.state.phase == client::state::Phase::LoggedIn)
        .then_some(Visit { owner, game, opened: bp.page_since.to_bits() })
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, label: &str) {
    let r = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), label,
        w::font(18.0 * f.s), f.t.text_dim, f.view.width() - 2.0 * f.pad, 4);
    *y = r.bottom() + 10.0 * f.s;
}

fn is_file_layout(choice: &BindingChoice) -> bool {
    matches!(
        choice,
        BindingChoice::Custom(_)
            | BindingChoice::Community(_)
            | BindingChoice::Template(client::TemplateChoice::Installed(_))
    )
}

fn item_display_label(item: &Item) -> String {
    let base = item.label();
    if item.title.is_empty() && is_file_layout(&item.choice) {
        format!("{base} · {}", t!("Untitled"))
    } else {
        base
    }
}

fn item_kind_text(item: &Item) -> Option<&str> {
    if !item.kind.is_empty() {
        Some(item.kind.as_str())
    } else if is_file_layout(&item.choice) {
        Some(t!("Unspecified controller"))
    } else {
        None
    }
}

fn browse_entry_text(index: usize, item: &Item, is_saved: bool) -> (String, String) {
    let label = format!("{}. {}", index + 1, item_display_label(item));
    let value = match (item_kind_text(item), is_saved) {
        (Some(kind), true) => format!("{kind} · {}", t!("Current")),
        (Some(kind), false) => kind.to_owned(),
        (None, true) => t!("Current").to_owned(),
        (None, false) => String::new(),
    };
    (label, value)
}

fn describe_entry(selection: &Selection, choice: &BindingChoice) -> String {
    if let Some((index, entry)) = selection.items.iter().enumerate().find(|(_, item)| &item.choice == choice) {
        let mut label = format!("{}. {}", index + 1, item_display_label(entry));
        if let Some(kind) = item_kind_text(entry) {
            label.push_str(" · ");
            label.push_str(kind);
        }
        label
    } else {
        selection.describe_choice(choice)
    }
}

fn describe_saved(selection: &Selection, saved: &BindingChoice) -> String {
    let base = describe_entry(selection, saved);
    if selection.saved_status(saved) == SavedStatus::Missing {
        format!("{base} · {}", t!("Unavailable"))
    } else {
        base
    }
}

fn browse_return_slot(
    items: &[Item],
    undo: Option<&BindingChoice>,
    choice: &BindingChoice,
    from_undo: bool,
) -> Option<usize> {
    if from_undo && undo.is_some() {
        return Some(1);
    }
    if let Some(i) = items.iter().position(|item| &item.choice == choice) {
        return Some(i + 2);
    }
    (undo == Some(choice)).then_some(1)
}

fn mapping_row_label(rows: &[(&'static str, Vec<Option<String>>)], index: usize) -> String {
    let (name, outputs) = &rows[index];
    let mut start = index;
    while start > 0 && rows[start - 1].0 == *name {
        start -= 1;
    }
    let mut end = index + 1;
    while end < rows.len() && rows[end].0 == *name {
        end += 1;
    }
    let group_len = end - start;
    let values = outputs
        .iter()
        .map(|value| value.as_deref().unwrap_or_else(|| t!("Game actions")))
        .collect::<Vec<_>>()
        .join(" + ");
    let control = if group_len > 1 {
        format!("{name} ({}/{group_len})", index - start + 1)
    } else {
        (*name).to_owned()
    };
    if rows.len() > LONG_PREVIEW_ROWS {
        format!("{}/{} · {control}  →  {values}", index + 1, rows.len())
    } else {
        format!("{control}  →  {values}")
    }
}

/// Steam-calibrated / Aurora-compatible controller layout action row.
/// Replaces legacy `compact_row(` across `controller_layout.rs` so Steam Game Mode
/// renders 1:1 `controller_configurator_paint` cards (zero cyan focus rings) while
/// `AuroraDefault` keeps its original appearance untouched.
#[allow(clippy::too_many_arguments)]
fn layout_action_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    value: &str,
) -> Hit {
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let rect = if steam_skin && rect.height() < paint::MIN_HIT_TARGET_PX {
        Rect::from_min_size(rect.min, vec2(rect.width(), paint::MIN_HIT_TARGET_PX))
    } else {
        rect
    };
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    if steam_skin {
        if hit.focused {
            bp.focus.hide_ring();
        }
        let state = if hit.focused {
            cfg_paint::ControlVisualState::Focused
        } else {
            cfg_paint::ControlVisualState::Normal
        };
        let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        if !value.is_empty() {
            cfg_paint::paint_inline_action_row(&p, rect, s, hit.focused, label, value, state);
        } else {
            let bg = if hit.focused { cfg_paint::CARD_FOCUSED_BG } else { cfg_paint::CARD_IDLE_BG };
            p.rect_filled(rect, paint::radius(cfg_paint::EDITOR_CARD_RADIUS_CSS * s), bg);
            let plate = Rect::from_min_max(
                pos2(rect.left() + 8.0 * s, rect.top() + 6.0 * s),
                pos2(rect.right() - 8.0 * s, rect.bottom() - 6.0 * s),
            );
            let ink = cfg_paint::paint_control_plate(&p, plate, state, s);
            let pad = 12.0 * s;
            p.text(
                pos2(plate.left() + pad + 8.0 * s, plate.center().y),
                egui::Align2::CENTER_CENTER,
                icon,
                w::font(18.0 * s),
                ink,
            );
            paint::line(
                &p,
                pos2(plate.left() + pad + 26.0 * s, plate.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                w::font_medium(16.0 * s),
                ink,
                (plate.width() - pad * 2.0 - 30.0 * s).max(1.0),
            );
        }
        return hit;
    }

    let p = ui.painter();
    let fill = if hit.focused { f.t.raised } else { f.t.surface };
    p.rect_filled(rect, paint::radius(6.0 * s), fill);
    p.text(
        pos2(rect.left() + 23.0 * s, rect.center().y),
        egui::Align2::CENTER_CENTER,
        icon,
        w::font(20.0 * s),
        if hit.focused { f.t.accent } else { f.t.text_dim },
    );
    let text_x = rect.left() + 49.0 * s;
    let value_w = if value.is_empty() { 0.0 } else { rect.width() * 0.30 };
    let label_w = (rect.right() - text_x - value_w - 16.0 * s).max(1.0);
    paint::line(
        p,
        pos2(text_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        w::font_medium(18.0 * s),
        f.t.text,
        label_w,
    );
    if !value.is_empty() {
        paint::line(
            p,
            pos2(rect.right() - 14.0 * s, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            value,
            w::font(16.0 * s),
            f.t.text_dim,
            value_w.max(1.0),
        );
    }
    if hit.focused && !steam_skin {
        bp.focus.ring_around(rect, 6.0 * s);
    }
    hit
}

fn nav_tab_for_section(sec: ControllerBindingSection) -> cfg_paint::ConfiguratorNavTab {
    use cfg_paint::ConfiguratorNavTab as T;
    match sec {
        ControllerBindingSection::Buttons => T::Buttons,
        ControllerBindingSection::Dpad => T::Dpad,
        ControllerBindingSection::Triggers => T::Triggers,
        ControllerBindingSection::Joysticks => T::Joysticks,
        ControllerBindingSection::BackPaddles => T::Buttons,
        ControllerBindingSection::Gyro => T::Gyro,
        ControllerBindingSection::ActionSets => T::ActionSets,
    }
}

fn section_for_nav_tab(tab: cfg_paint::ConfiguratorNavTab) -> ControllerBindingSection {
    use cfg_paint::ConfiguratorNavTab as T;
    match tab {
        T::Buttons => ControllerBindingSection::Buttons,
        T::Dpad => ControllerBindingSection::Dpad,
        T::Triggers => ControllerBindingSection::Triggers,
        T::Joysticks => ControllerBindingSection::Joysticks,
        T::Trackpads => ControllerBindingSection::Joysticks,
        T::Gyro => ControllerBindingSection::Gyro,
        T::VirtualMenus => ControllerBindingSection::ActionSets,
        T::ActionSets => ControllerBindingSection::ActionSets,
    }
}

fn calibrated_controller_scale(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> f32 {
    let in_game = bp.in_game();
    let access = bp.settings.ensure_accessibility_loaded();
    let live_hc = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let standard = !in_game && !access.high_contrast && access.ui_text_scale_pct == 100 && !live_hc;
    // BigPicture already loaded this preference before constructing Frame.s.
    // Pass its mode, not another multiplier or a value guessed from geometry.
    let preference = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
    controller_scale_for_preference(
        ui.ctx().content_rect(),
        f.view,
        f.s,
        ui.ctx().pixels_per_point(),
        standard,
        preference,
    )
}

// Passive controller samples are visit-local. A model calibration key is not
// an instance ID; never apply across an unplug, duplicate key or owner change.
const CAL_BACKEND_MAX: u16 = 16_384;
const CAL_SAMPLE_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
struct CalDevice {
    id: String, name: String, backend: &'static str, vendor: u16, product: u16,
    slot: Option<usize>, transport: client::ConnectionKind, key: String,
}

impl CalDevice {
    fn from_pad(p: &client::DetectedController) -> Option<Self> {
        if !matches!(p.backend, "SDL3" | "XInput" | "evdev" | "js") || p.id.is_empty() {
            return None;
        }
        let key = client::pads::device_calibration_key(p.vendor_id, p.product_id, &p.name);
        if key.is_empty() { return None; }
        Some(Self { id: p.id.clone(), name: p.name.clone(), backend: p.backend, vendor: p.vendor_id,
            product: p.product_id, slot: p.slot, transport: p.connection, key })
    }
}

#[derive(Clone)]
struct CalPad {
    device: CalDevice,
    axes: [f32; 4],
}

impl CalPad {
    fn stick(&self, side: cal_paint::StickCalibrationSide) -> Option<(f32, f32)> {
        let i = (side == cal_paint::StickCalibrationSide::Right) as usize * 2;
        let (x,y) = (self.axes[i], self.axes[i+1]);
        // Client axes use Y-up; the painter uses screen coordinates (Y-down).
        (x.is_finite() && y.is_finite() && x.abs() <= 1.0 && y.abs() <= 1.0).then_some((x,-y))
    }
}


/// One source-beat, four raw axes. A UI frame may renew permission to observe,
/// but only the passive client callback assigns a new observation number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReadOnlyStickSample {
    pub instance: u32,
    pub observation: u64,
    pub left: Option<(f32, f32)>,
    pub right: Option<(f32, f32)>,
}

struct ReadOnlyStickFeed {
    permitted_at: std::time::Instant,
    bound: Option<(String, u32)>,
    retired: bool,
    next_observation: u64,
    sample: Option<(std::time::Instant, ReadOnlyStickSample)>,
}

impl ReadOnlyStickFeed {
    fn new(now: std::time::Instant) -> Self {
        Self { permitted_at: now, bound: None, retired: false, next_observation: 0, sample: None }
    }

    fn fresh(now: std::time::Instant, then: std::time::Instant) -> bool {
        now.checked_duration_since(then).is_some_and(|age| age <= CAL_SAMPLE_MAX_AGE)
    }

    fn revoke(&mut self) {
        self.sample = None;
        self.retired = true;
    }

    fn ingest(
        &mut self, snapshot: &client::DetectionSnapshot, now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
    ) {
        self.sample = None;
        if self.retired || !Self::fresh(now, self.permitted_at) {
            return;
        }
        let [pad] = snapshot.controllers.as_slice() else {
            if self.bound.is_some() { self.revoke(); }
            return;
        };
        let Some(device) = CalDevice::from_pad(pad) else {
            if self.bound.is_some() { self.revoke(); }
            return;
        };
        let Some(instance) = generation(&device.id).filter(|&g| g != 0) else { return };
        if self.bound.as_ref().is_some_and(|(id, g)| id != &device.id || *g != instance) {
            self.revoke();
            return;
        }
        self.bound.get_or_insert((device.id.clone(), instance));
        let pad = CalPad { device, axes: [pad.live.raw_lx, pad.live.raw_ly, pad.live.raw_rx, pad.live.raw_ry] };
        let left = pad.stick(cal_paint::StickCalibrationSide::Left);
        let right = pad.stick(cal_paint::StickCalibrationSide::Right);
        if left.is_none() && right.is_none() { return; }
        let Some(observation) = self.next_observation.checked_add(1) else {
            self.revoke();
            return;
        };
        self.next_observation = observation;
        self.sample = Some((now, ReadOnlyStickSample { instance, observation, left, right }));
    }

    fn read(
        &self, now: std::time::Instant, generation: impl FnOnce(&str) -> Option<u32>,
    ) -> Option<ReadOnlyStickSample> {
        if self.retired || !Self::fresh(now, self.permitted_at) { return None; }
        let (at, sample) = self.sample?;
        let (id, expected) = self.bound.as_ref()?;
        (Self::fresh(now, at) && generation(id) == Some(*expected)).then_some(sample)
    }
}

type PassiveStickSubscription = Box<dyn Send + Sync>;
const READ_ONLY_STICKS_ID: &str = "controller-calibration-readonly-sticks";

struct ReadOnlyStickSession {
    feed: std::sync::Arc<Mutex<ReadOnlyStickFeed>>,
    _subscription: std::sync::Arc<Mutex<Option<PassiveStickSubscription>>>,
}

impl ReadOnlyStickSession {
    fn new() -> Self {
        use std::sync::Arc;
        use std::time::Instant;
        let feed = Arc::new(Mutex::new(ReadOnlyStickFeed::new(Instant::now())));
        let subscription = Arc::new(Mutex::new(None::<PassiveStickSubscription>));
        let stop = Arc::downgrade(&subscription);
        let samples = feed.clone();
        let guard = client::DetectionSnapshot::observe_inputs(move |snapshot| {
            let mut feed = samples.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if !ReadOnlyStickFeed::fresh(now, feed.permitted_at) {
                feed.revoke();
                drop(feed);
                if let Some(stop) = stop.upgrade() {
                    stop.lock().unwrap_or_else(|e| e.into_inner()).take();
                }
                return;
            }
            feed.ingest(snapshot, now, client::ActionSetSummary::input_action_device_generation);
        });
        *subscription.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(guard));
        Self { feed, _subscription: subscription }
    }
}

pub(super) fn clear_read_only_sticks(ui: &egui::Context) {
    ui.data_mut(|data| data.remove::<std::sync::Arc<ReadOnlyStickSession>>(Id::unique(READ_ONLY_STICKS_ID)));
}

pub(super) fn read_only_sticks(ui: &egui::Context) -> Option<ReadOnlyStickSample> {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let id = Id::unique(READ_ONLY_STICKS_ID);
    let previous = ui.data(|data| data.get_temp::<Arc<ReadOnlyStickSession>>(id));
    let state = previous.unwrap_or_else(|| {
        let state = Arc::new(ReadOnlyStickSession::new());
        ui.data_mut(|data| data.insert_temp(id, state.clone()));
        state
    });
    let mut feed = state.feed.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if !ReadOnlyStickFeed::fresh(now, feed.permitted_at) {
        feed.revoke();
        drop(feed);
        state._subscription.lock().unwrap_or_else(|e| e.into_inner()).take();
        return None;
    }
    feed.permitted_at = now;
    // Let a quiet-source sample expire on screen even if there is no callback.
    let reading = feed.read(now, client::ActionSetSummary::input_action_device_generation);
    drop(feed);
    ui.request_repaint_after(Duration::from_millis(50));
    reading
}

// A presented picker identifies one inventory revision and native reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CalPick {
    inventory: u64,
    generation: u32,
}

// Even an explicit reselection of the same reader has a new control owner.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CalBinding {
    serial: u64,
    generation: u32,
}

impl CalBinding {
    fn control_id(self, stem: Id) -> Id { stem.with(self) }
}

#[derive(Default)]
struct CalFeed {
    at: Option<std::time::Instant>,
    pads: Vec<CalPad>,
    all_keys: Vec<String>,
    generations: BTreeMap<String, u32>,
    inventory: u64,
    bound: Option<CalDevice>,
    bound_generation: Option<u32>,
    binding_serial: u64,
    lost: bool,
}

impl CalFeed {
    fn ingest(
        &mut self, next: &client::DetectionSnapshot, now: std::time::Instant,
        mut generation: impl FnMut(&str) -> Option<u32>,
    ) {
        let gap = !self.fresh(now);
        let mut all_keys: Vec<_> = next.controllers.iter().map(|p|
            client::pads::device_calibration_key(p.vendor_id,p.product_id,&p.name)).collect();
        all_keys.sort_unstable();
        let mut pads: Vec<_> = next.controllers.iter().filter_map(|p| Some(CalPad {
            device: CalDevice::from_pad(p)?,
            axes: [p.live.raw_lx,p.live.raw_ly,p.live.raw_rx,p.live.raw_ry],
        })).collect();
        pads.sort_by(|a,b| a.device.id.cmp(&b.device.id));
        let generations: BTreeMap<_, _> = pads.iter().filter_map(|p| generation(&p.device.id)
            .filter(|&g| g != 0).map(|g| (p.device.id.clone(), g))).collect();
        if gap || all_keys != self.all_keys || generations != self.generations
            || !pads.iter().map(|p| &p.device).eq(self.pads.iter().map(|p| &p.device))
        {
            self.inventory = self.inventory.saturating_add(1);
        }
        self.at = Some(now);
        self.all_keys = all_keys;
        self.pads = pads;
        self.generations = generations;
        if self.bound.as_ref().is_some_and(|bound| gap
            || self.unique_pad(bound).is_none() || !self.unique_key(bound)
            || self.generations.get(&bound.id).copied() != self.bound_generation)
        {
            self.lost = true;
        }
    }

    fn remaining(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let remaining = CAL_SAMPLE_MAX_AGE.checked_sub(now.checked_duration_since(self.at?)?)?;
        (!remaining.is_zero()).then_some(remaining)
    }

    fn fresh(&self, now: std::time::Instant) -> bool { self.remaining(now).is_some() }

    fn unique_pad(&self, d: &CalDevice) -> Option<&CalPad> {
        // Ambiguity is about the backend ID, not just equal display metadata.
        let mut same_id = self.pads.iter().filter(|p| p.device.id == d.id);
        let pad = same_id.next()?;
        (same_id.next().is_none() && &pad.device == d).then_some(pad)
    }

    fn resolve(&self, d: &CalDevice, now: std::time::Instant) -> Option<&CalPad> {
        if !self.fresh(now) || self.lost || self.bound.as_ref() != Some(d) { return None; }
        self.unique_pad(d)
    }

    fn unique_key(&self, d: &CalDevice) -> bool {
        self.all_keys.iter().filter(|k| *k == &d.key).count() == 1
    }

    fn candidate(&self, d: &CalDevice, now: std::time::Instant) -> Option<CalPick> {
        if !self.fresh(now) || self.inventory == u64::MAX || !self.unique_key(d) {
            return None;
        }
        self.unique_pad(d)?;
        Some(CalPick { inventory: self.inventory, generation: *self.generations.get(&d.id)? })
    }

    fn accepts_candidate(&self, d: &CalDevice, shown: CalPick, now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
    ) -> bool {
        self.candidate(d, now) == Some(shown) && generation(&d.id) == Some(shown.generation)
    }

    fn bind(&mut self, d: &CalDevice) -> bool {
        let Some(next) = self.binding_serial.checked_add(1) else {
            self.retire();
            return false;
        };
        self.binding_serial = next;
        self.bound = Some(d.clone());
        self.bound_generation = self.generations.get(&d.id).copied();
        self.lost = false;
        true
    }

    fn binding(&self, d: &CalDevice, now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
    ) -> Option<CalBinding> {
        let expected = self.bound_generation?;
        self.resolve(d, now)?;
        (self.unique_key(d) && generation(&d.id) == Some(expected))
            .then_some(CalBinding { serial: self.binding_serial, generation: expected })
    }

    fn authorizes(&self, d: &CalDevice, shown: CalBinding, side: cal_paint::StickCalibrationSide,
        now: std::time::Instant, generation: impl FnOnce(&str) -> Option<u32>,
    ) -> bool {
        self.binding(d, now, generation) == Some(shown)
            && self.resolve(d, now).and_then(|p| p.stick(side)).is_some()
    }

    #[cfg(test)]
    fn writeable(&self, d: &CalDevice, side: cal_paint::StickCalibrationSide,
        now: std::time::Instant, generation: impl FnOnce(&str) -> Option<u32>,
    ) -> bool {
        self.binding(d, now, generation).is_some()
            && self.resolve(d, now).and_then(|p| p.stick(side)).is_some()
    }

    fn retire(&mut self) {
        self.bound = None;
        self.bound_generation = None;
        self.lost = true;
    }
}

#[derive(Clone)]
struct CalDraft {
    device: CalDevice,
    base: client::PadCalibration,
    base_override: Option<client::PadCalibration>,
    raw: [u16; 2],
}

impl CalDraft {
    fn new(device: CalDevice, base: client::PadCalibration, base_override: Option<client::PadCalibration>) -> Self {
        Self { device, base, base_override, raw: [cal_paint::calibration_deadzone_raw_from_fraction(base.left_deadzone),
            cal_paint::calibration_deadzone_raw_from_fraction(base.right_deadzone)] }
    }
    fn baseline(&self) -> [u16;2] {
        [cal_paint::calibration_deadzone_raw_from_fraction(self.base.left_deadzone),
         cal_paint::calibration_deadzone_raw_from_fraction(self.base.right_deadzone)]
    }
    fn dirty(&self) -> bool { self.raw != self.baseline() }
    fn current_base(&self, current: &client::ControllerSettings) -> bool {
        current.calibration_for(&self.device.key) == self.base
            && current.device_calibrations.get(&self.device.key).copied() == self.base_override
    }
    fn next_settings(&self, current: &client::ControllerSettings) -> Option<client::ControllerSettings> {
        if !self.current_base(current) || !self.dirty()
            || self.raw.iter().any(|&x| x > CAL_BACKEND_MAX)
        { return None; }
        let mut next = current.clone();
        let mut cal = self.base;
        let old = self.baseline();
        if self.raw[0] != old[0] { cal.left_deadzone = f32::from(self.raw[0]) / 32768.0; }
        if self.raw[1] != old[1] { cal.right_deadzone = f32::from(self.raw[1]) / 32768.0; }
        next.set_device_calibration(self.device.key.clone(), cal);
        Some(next)
    }
}

struct CalibrationVisit {
    scope: Visit,
    epoch: u64,
    side: cal_paint::StickCalibrationSide,
    feed: std::sync::Arc<Mutex<CalFeed>>,
    _subscription: Box<dyn Send + Sync>,
    binding: Option<CalBinding>,
    retired_binding: Option<CalBinding>,
    presented_inventory: Option<u64>,
    draft: Option<CalDraft>,
    failed: bool,
    saved: bool,
}

#[derive(Default)]
struct CalFrame {
    candidates: Vec<(CalPad, CalPick)>,
    live: Option<(f32, f32)>,
    editable: Option<CalBinding>,
    expiry: Option<std::time::Duration>,
}

impl CalibrationVisit {
    fn new(scope: Visit, epoch: u64, ctx: &egui::Context) -> Self {
        let feed = std::sync::Arc::new(Mutex::new(CalFeed::default()));
        let data = feed.clone();
        let ctx = ctx.clone();
        let guard = Box::new(client::DetectionSnapshot::observe_inputs(move |next| {
            data.lock().unwrap_or_else(|e| e.into_inner()).ingest(next, std::time::Instant::now(),
                client::ActionSetSummary::input_action_device_generation);
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }));
        Self { scope, epoch, side: cal_paint::StickCalibrationSide::Left, feed,
            // A host hotplug can recreate this visit at a new editor epoch.
            // Never turn that re-entry into permission to pick the new device.
            _subscription: guard, binding: None, retired_binding: None, presented_inventory: None,
            draft: None, failed: false, saved: false }
    }
    fn invalidate(&mut self) {
        self.feed.lock().unwrap_or_else(|e| e.into_inner()).retire();
        self.draft = None;
        self.retired_binding = self.binding.take().or(self.retired_binding);
        self.failed = false;
        self.saved = false;
    }

    fn select(&mut self, d: &CalDevice, shown: CalPick) -> bool {
        let mut feed = self.feed.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let generation = client::ActionSetSummary::input_action_device_generation;
        if !feed.accepts_candidate(d, shown, now, generation) { return false; }
        if self.binding.is_some() && self.binding == feed.binding(d, now, generation)
            && self.draft.as_ref().is_some_and(|old| old.device == *d)
        {
            return true;
        }
        // Re-selection seeds from the current authoritative preference, never
        // an old draft, even if the reusable ID and model string look the same.
        if !feed.bind(d) { return false; }
        let Some(binding) = feed.binding(d, now, generation) else {
            feed.retire();
            return false;
        };
        drop(feed);
        let current = client::controller_settings();
        self.draft = Some(CalDraft::new(d.clone(), current.calibration_for(&d.key),
            current.device_calibrations.get(&d.key).copied()));
        self.binding = Some(binding);
        self.failed = false;
        self.saved = false;
        true
    }

    fn sync(&mut self) -> CalFrame {
        let (frame, invalidate) = {
            let feed = self.feed.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            let generation = client::ActionSetSummary::input_action_device_generation;
            let candidates = feed.pads.iter().filter_map(|p| {
                let shown = feed.candidate(&p.device, now)?;
                (generation(&p.device.id) == Some(shown.generation)).then(|| (p.clone(), shown))
            }).collect();
            let d = self.draft.as_ref();
            let current = d.and_then(|d| feed.binding(&d.device, now, generation));
            let selected = current.filter(|binding| Some(*binding) == self.binding);
            let live = selected.and_then(|_| feed.resolve(&d?.device, now)?.stick(self.side));
            let editable = selected.filter(|_| live.is_some()
                && d.is_some_and(|d| d.current_base(&client::controller_settings())));
            (CalFrame { candidates, live, editable, expiry: feed.remaining(now) },
                d.is_some() && selected.is_none())
        };
        if invalidate { self.invalidate(); }
        frame
    }

    fn edit(&mut self, shown: CalBinding, side: cal_paint::StickCalibrationSide,
        change: impl FnOnce(u16) -> u16,
    ) -> bool {
        if self.binding != Some(shown) || self.side != side { return false; }
        let Some(draft) = self.draft.as_mut() else { return false; };
        let feed = self.feed.lock().unwrap_or_else(|e| e.into_inner());
        if !feed.authorizes(&draft.device, shown, side, std::time::Instant::now(),
            client::ActionSetSummary::input_action_device_generation)
        {
            return false;
        }
        let index = (side == cal_paint::StickCalibrationSide::Right) as usize;
        draft.raw[index] = change(draft.raw[index]).min(CAL_BACKEND_MAX);
        true
    }

    fn commit(&mut self, shown: CalBinding, scope: Visit, epoch: u64,
        input: Option<&Input>, wake: Option<InputStamp>,
    ) -> bool {
        if self.scope != scope || self.epoch != epoch || self.binding != Some(shown) { return false; }
        let Some(d) = self.draft.clone() else { return false; };
        let side = self.side;
        let feed = &self.feed;
        let wake_current = || match (input,wake) {
            (Some(source),Some(stamp)) => source.accepts(stamp),
            (None,None) => true,
            _ => false,
        };
        let valid = |feed: &CalFeed| {
            feed.authorizes(&d.device, shown, side, std::time::Instant::now(),
                client::ActionSetSummary::input_action_device_generation)
        };
        let gate = || {
            if !wake_current() { return false; }
            let observed = feed.lock().unwrap_or_else(|e| e.into_inner());
            valid(&observed)
        };
        if !gate() { return false; }
        let before = client::controller_settings();
        let Some(next) = d.next_settings(&before) else { return false; };
        let expected = next.calibration_for(&d.device.key);
        // Gate checks are short. Neither the observer Mutex nor the wake
        // watch guard spans file read/stage/fsync/replace/readback/rollback.
        // Only the final memory publication is serialized with both leases.
        let result = crate::app::commit_controller_preferences_guarded(&before, next, gate, |apply| {
            let mut publish = || {
                let observed = feed.lock().unwrap_or_else(|e| e.into_inner());
                valid(&observed) && apply()
            };
            match (input,wake) {
                (Some(source),Some(stamp)) => source.if_current(stamp,publish).unwrap_or(false),
                (None,None) => publish(),
                _ => false,
            }
        });
        if result.is_err() || self.scope != scope || self.epoch != epoch
            || client::controller_settings().calibration_for(&d.device.key) != expected
        { return false; }
        self.draft = Some(CalDraft::new(d.device, expected, Some(expected)));
        true
    }
}

fn cal_status(ui: &Ui, rect: Rect, text: &str, scale: f32) {
    paint::line(ui.painter(), rect.center(), egui::Align2::CENTER_CENTER, text,
        w::font_medium(14.0 * scale), egui::Color32::from_rgb(184,188,191), (rect.width()-12.0*scale).max(1.0));
}

/// These targets extend the original viewport at enlarged view scales. Keep
/// the footer after the measured status text, not on top of Save.
fn calibration_action_tail(
    view: Rect,
    slider: Rect,
    scale: f32,
    status_text_height: f32,
) -> (Rect, Rect, Rect, f32) {
    let row = |y, h| Rect::from_min_size(pos2(slider.left(), y), vec2(slider.width(), h));
    let select = row(slider.bottom() + 12.0 * scale, 48.0 * scale);
    let save = row(select.bottom() + 6.0 * scale, 48.0 * scale);
    let status = row(
        save.bottom() + 4.0 * scale,
        (48.0 * scale).max(status_text_height + 8.0 * scale),
    );
    let page_h = view.height().max(
        status.bottom() - view.top() + (8.0 + cal_paint::CALIBRATION_FOOTER_H_CSS) * scale,
    );
    (select, save, status, page_h)
}

// Keep the official left/right rail and deadzone card; only a fresh bound
// hardware instance gets a live marker and a staged editable slider.
#[allow(clippy::too_many_arguments)]
fn draw_steam_calibration_page(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Visit, epoch: u64,
    session: Option<&mut CalibrationVisit>, ready: bool, navigation_ready: bool, input: Option<&Input>, wake: Option<InputStamp>,
) -> (f32, bool) {
    use cal_paint::StickCalibrationSide as Side;
    use crate::bigpicture::focus::Dir;
    let cs = calibrated_controller_scale(bp, ui, f);
    let viewport = Rect::from_min_size(pos2(f.view.left(), top), f.view.size());
    let slider = cal_paint::CalibrationPageLayout::compute(viewport, cs).slider_card;
    let status_ink = egui::Color32::from_rgb(184, 188, 191);
    let statuses = [
        t!("Could not confirm saved calibration. Check the controller and try again."),
        t!("Calibration saved and read back."),
        t!("Supported deadzone: 0–16384. Back discards unsaved changes."),
    ].map(|text| ui.painter().layout(
        text.to_owned(), w::font_medium(14.0 * cs), status_ink, (slider.width() - 12.0 * cs).max(1.0),
    ));
    let status_height = statuses.iter().map(|g| g.size().y).fold(0.0_f32, f32::max);
    let (select_rect, save_rect, status_rect, page_h) =
        calibration_action_tail(viewport, slider, cs, status_height);
    // Rail/backdrop and footer share the same scrolled content extent as the
    // controls. The outer page still provides the fixed viewport clip.
    let view = Rect::from_min_size(viewport.min, vec2(viewport.width(), page_h));
    let family = bp.active_glyph_family(bp.pads > 0);
    let mut session = session;
    let mut side = session.as_ref().map_or(Side::Left, |s| s.side);
    let CalFrame { candidates: pads, mut live, mut editable, expiry } =
        session.as_mut().map_or_else(CalFrame::default, |s| s.sync());
    if let Some(expiry) = expiry { ui.ctx().request_repaint_after(expiry); }
    let tab_id = |i| Id::unique(("bp-cal-tab",scope.owner,scope.game,scope.opened,epoch,i));
    let slider_id = |s, b: CalBinding| b.control_id(Id::unique(("bp-cal-slider",scope.owner,scope.game,scope.opened,epoch,s)));
    let save_id = |b: CalBinding| b.control_id(Id::unique(("bp-cal-save",scope.owner,scope.game,scope.opened,epoch)));
    let selector_id = |inventory| Id::unique(("bp-cal-device",scope.owner,scope.game,scope.opened,epoch,inventory));
    let inventory = pads.first().map(|(_, pick)| pick.inventory);
    let select_id = selector_id(inventory);
    let (retired, previous_inventory) = session.as_mut().map_or((None,None), |s|
        (s.retired_binding.take(), std::mem::replace(&mut s.presented_inventory, inventory)));
    let selector_changed = previous_inventory.is_some() && previous_inventory != inventory;
    let scope_changed = retired.is_some() || selector_changed;
    if scope_changed {
        let focus = bp.focus.current;
        let retired_focus = retired.is_some_and(|b|
            [slider_id(Side::Left,b), slider_id(Side::Right,b), save_id(b)].into_iter().any(|id| Some(id) == focus));
        if retired_focus || (selector_changed && focus == Some(selector_id(previous_inventory))) {
            bp.focus.current = Some(if inventory.is_some() { select_id } else { tab_id((side == Side::Right) as usize) });
            bp.focus.by_pointer = false;
            bp.focus.moved = true;
        }
        // A queued confirm from the old slider/save/picker must not select
        // the successor, including when event and hotplug share a frame.
        bp.focus.take_press();
    }
    let esc_back = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let ready = ready && !scope_changed && !esc_back;
    let source_slider = editable.map(|binding| slider_id(side, binding));
    let dir = bp.focus.last_dir;
    let horizontal_step = if navigation_ready && !scope_changed && !esc_back
        && source_slider.is_some() && bp.focus.direction_source_id() == source_slider
    {
        match dir { Some(Dir::Left) => -500i32, Some(Dir::Right) => 500, _ => 0 }
    } else { 0 };
    if horizontal_step != 0 && let Some(id) = source_slider { bp.focus.redirect_direction(id); }
    let probe = cal_paint::CalibrationPageLayout::compute_for_side(view,side,cs);
    bp.preferred = bp.preferred.or(Some(tab_id(0)));
    let left = bp.focus.item(ui,tab_id(0),probe.tab_rect(0),ui.clip_rect(),Place::Page);
    let right = bp.focus.item(ui,tab_id(1),probe.tab_rect(1),ui.clip_rect(),Place::Page);
    if left.focused || left.activated { side = Side::Left; }
    else if right.focused || right.activated { side = Side::Right; }
    if let Some(s) = session.as_mut() && s.side != side {
        s.side = side;
        let frame = s.sync();
        live = frame.live;
        editable = frame.editable;
        if let Some(expiry) = frame.expiry { ui.ctx().request_repaint_after(expiry); }
    }
    let probe = cal_paint::CalibrationPageLayout::compute_for_side(view,side,cs);
    let index = (side == Side::Right) as usize;
    let mut slider_focused = false;
    let can_write = editable.is_some();
    if let Some(binding) = editable {
        let slider = slider_id(side, binding);
        // Keep one actual drag target. The old device's pointer capture and
        // direction-source ID cannot be handed to a new binding.
        bp.focus.mark_steppable(slider);
        let hit = bp.focus.item(ui,slider,probe.slider_card,Rect::NOTHING,Place::Page);
        slider_focused = hit.focused;
        if let Some(s) = session.as_mut() {
            if horizontal_step != 0 && source_slider == Some(slider) {
                s.edit(binding, side, |raw|
                    (i32::from(raw)+horizontal_step).clamp(0,i32::from(CAL_BACKEND_MAX)) as u16);
            }
            let drag = ui.interact(probe.slider_card.intersect(ui.clip_rect()),slider.with("drag"),egui::Sense::click_and_drag());
            if ready && (drag.clicked() || drag.dragged()) && let Some(pos) = drag.interact_pointer_pos() {
                let inset = 12.0 * cs;
                let start = probe.slider_card.left()+inset;
                let track = (probe.slider_card.width()-2.0*inset).max(1.0);
                let raw = (((pos.x-start)/track).clamp(0.0,1.0)*f32::from(cal_paint::CALIBRATION_SLIDER_MAX_RAW)).round() as u16;
                if s.edit(binding, side, |_| raw) {
                    bp.focus.current = Some(slider);
                    slider_focused = true;
                    ui.ctx().request_repaint();
                }
            }
        }
    }
    if left.focused || right.focused || slider_focused { bp.focus.hide_ring(); }
    let raw = session.as_ref().and_then(|s| s.draft.as_ref()).map_or(0,|d| d.raw[index]);
    let title = if side==Side::Left { t!("Left Joystick Deadzone") } else { t!("Right Joystick Deadzone") };
    let instruction = if can_write { t!("Adjust the deadzone, then save. Back discards unsaved changes.") }
        else { t!("Select an available controller with a unique calibration profile.") };
    let (layout,_) = cal_paint::paint_calibration_page(ui.painter(),view,cs,t!("Calibration & Advanced Settings"),
        side,left.focused||right.focused,slider_focused,&[t!("Left Stick"),t!("Right Stick")],
        // The painter already represents an unavailable sample, with rings
        // preserved and no fabricated center dot.
        raw,live.unwrap_or((f32::NAN,f32::NAN)),title,instruction);
    if !can_write {
        ui.painter().rect_filled(layout.slider_card,CornerRadius::same(4),
            egui::Color32::from_rgba_unmultiplied(14,20,27,118));
        let unavailable = session.as_ref().and_then(|s| s.draft.as_ref()).is_none();
        if unavailable {
            let r = Rect::from_min_max(pos2(layout.slider_card.right()-132.0*cs,layout.slider_card.top()+8.0*cs),
                pos2(layout.slider_card.right()-10.0*cs,layout.slider_card.top()+36.0*cs));
            ui.painter().rect_filled(r,CornerRadius::ZERO,egui::Color32::from_rgb(28,31,37));
            cal_status(ui,r,t!("Unavailable"),cs);
        }
    }
    // One explicit selector and one save control outside the original slider.
    // The selector changes only the inspected instance, never its configuration.
    let current = session.as_ref().and_then(|s| s.draft.as_ref()).and_then(|d|
        pads.iter().position(|(p,_)| p.device == d.device));
    let current_label = current.map_or_else(||t!("Select controller").to_owned(),|i|
        format!("{} ({}/{})",pads[i].0.device.name,i+1,pads.len()));
    let can_select = session.is_some() && !pads.is_empty();
    let pick = can_select.then(|| bp.focus.item(ui,select_id,select_rect,ui.clip_rect(),Place::Page));
    let state = if !can_select { cfg_paint::ControlVisualState::Disabled }
        else if pick.as_ref().is_some_and(|h| h.focused) { bp.focus.hide_ring();cfg_paint::ControlVisualState::Focused }
        else { cfg_paint::ControlVisualState::Normal };
    let ink = cfg_paint::paint_control_plate(ui.painter(),select_rect,state,cs);
    paint::line(ui.painter(),select_rect.center(),egui::Align2::CENTER_CENTER,&current_label,
        w::font_semibold(16.0*cs),ink,(select_rect.width()-20.0*cs).max(1.0));
    if ready && pick.is_some_and(|h| h.activated) && let Some(s) = session.as_mut() {
        let next = current.map_or(0,|i|(i+1)%pads.len());
        let (pad, shown) = &pads[next];
        s.select(&pad.device, *shown);
        ui.ctx().request_repaint();
        return (page_h, false);
    }
    let dirty = can_write && session.as_ref().and_then(|s| s.draft.as_ref()).is_some_and(CalDraft::dirty);
    let save_hit = editable.filter(|_| dirty)
        .map(|binding| bp.focus.item(ui,save_id(binding),save_rect,ui.clip_rect(),Place::Page));
    let save_state = if !dirty { cfg_paint::ControlVisualState::Disabled }
        else if save_hit.as_ref().is_some_and(|h| h.focused) { bp.focus.hide_ring();cfg_paint::ControlVisualState::Focused }
        else {cfg_paint::ControlVisualState::Normal};
    let ink = cfg_paint::paint_control_plate(ui.painter(),save_rect,save_state,cs);
    paint::line(ui.painter(),save_rect.center(),egui::Align2::CENTER_CENTER,t!("Save"),
        w::font_semibold(16.0*cs),ink,(save_rect.width()-20.0*cs).max(1.0));
    if ready && save_hit.is_some_and(|h|h.activated)
        && let (Some(s), Some(binding)) = (session.as_mut(), editable)
    {
        let ok = s.commit(binding,scope,epoch,input,wake);
        s.failed = !ok;
        s.saved = ok;
        ui.ctx().request_repaint();
    }
    let [failed, saved, default] = statuses;
    let status = if session.as_ref().is_some_and(|s| s.failed) {
        failed
    } else if can_write && !dirty && session.as_ref().is_some_and(|s| s.saved) {
        saved
    } else {
        default
    };
    let origin = status_rect.center() - status.size() * 0.5;
    let p = ui.painter().with_clip_rect(status_rect.intersect(ui.clip_rect()));
    p.galley(origin, status, status_ink);
    cal_paint::paint_calibration_footer_prompts(ui.painter(),layout.view,cs,family,t!("Menu"),t!("Select"),t!("Back"));
    (page_h, esc_back)
}

#[allow(clippy::too_many_arguments)]
/// Back keys keep their typed IDs when their cards wrap or the controller changes.
fn rear_editor_cards(
    layout: &cfg_paint::EditorShellLayout, y: f32, scale: f32,
) -> ([Rect; 4], f32) {
    let gap = (cfg_paint::EDITOR_CARD_GAP_CSS * scale).max(6.0 * scale);
    let full = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
    let half = (full.width() - gap) * 0.5;
    let probe = Rect::from_min_size(full.min, vec2(half.max(1.0), full.height()));
    let controls = cfg_paint::BindingRowControlLayout::compute(probe, scale);
    // Two columns need space for both button targets and the rear-key glyph.
    let two = half > 0.0 && controls.primary_btn.width() >= paint::MIN_HIT_TARGET_PX
        && controls.gear_btn.width() + 0.01 >= (cfg_paint::GEAR_BTN_SIZE_CSS * scale).min(paint::MIN_HIT_TARGET_PX)
        && controls.label_max_right - probe.left() >= 72.0 * scale;
    let cols = if two { 2 } else { 1 };
    let width = if two { half } else { full.width() };
    let cards = std::array::from_fn(|i| Rect::from_min_size(
        pos2(full.left() + (i % cols) as f32 * (width + gap),
            y + (i / cols) as f32 * (full.height() + gap)),
        vec2(width, full.height()),
    ));
    (cards, y + (4 / cols) as f32 * (full.height() + gap))
}

fn editor_shell_and_body(
    viewport: Rect, top: f32, scale: f32, clip: Rect,
) -> (cfg_paint::EditorShellLayout, cfg_paint::EditorShellLayout, Rect) {
    let shell = cfg_paint::EditorShellLayout::compute(viewport, scale);
    let body = cfg_paint::EditorShellLayout::compute(
        Rect::from_min_size(pos2(viewport.left(), top), viewport.size()), scale,
    );
    let bottom = (viewport.bottom() - cfg_paint::FOOTER_HEIGHT_CSS * scale).max(shell.header.bottom());
    let content_clip = clip.intersect(Rect::from_min_max(
        pos2(shell.pane.left(), shell.header.bottom()),
        pos2(shell.pane.right(), bottom),
    ));
    (shell, body, content_clip)
}

fn editor_control_fully_visible(rect: Rect, clip: Rect, response: Rect) -> bool {
    rect.is_positive() && clip.contains_rect(rect) && clip.contains_rect(response)
}

fn editor_hit_ready(ui: &Ui, f: &Frame, ready: bool, hit: &Hit, rect: Rect, clip: Rect) -> bool {
    hit.response.as_ref().is_some_and(|response|
        editor_control_fully_visible(rect, clip, response.rect))
        && personal_action_ready(ui, f, ready, hit, rect)
}

fn exclusive_card_activation(primary: bool, gear: bool) -> (bool, bool) {
    if primary == gear { (false, false) } else { (primary, gear) }
}

fn device_selection_id(
    scope: Visit, epoch: u64, full: bool, gyro: bool, id: &str, generation: u32,
) -> Id {
    Id::unique(("bp-controller-device-select", scope.owner, scope.game, scope.opened,
        epoch, full, gyro, id, generation))
}

fn rekey_same_device_row<T: Eq>(
    focused: Option<Id>, prior: Id, replacement: Id, selected: &T, current: Option<&T>,
) -> Option<Id> {
    (focused == Some(prior) && current == Some(selected)).then_some(replacement)
}

fn select_device_from_fresh<T: Eq>(selection: &mut Option<T>, requested: T, current: Option<T>) -> bool {
    if current.as_ref() != Some(&requested) { return false; }
    *selection = Some(requested);
    true
}


#[cfg(test)]
#[test]
fn w52_reorder_restores_only_exact_focused_selector_at_new_epoch() {
    let visit = Visit { owner: 17, game: 42, opened: 51 };
    for full in [false, true] {
        for gyro in [false, true] {
            let old = device_selection_id(visit, 10, full, gyro, "second", 9);
            let next = device_selection_id(visit, 11, full, gyro, "second", 9);
            let other = device_selection_id(visit, 10, full, gyro, "first", 3);
            assert_ne!(old, next);
            let selected = ("second", 9);
            assert_eq!(rekey_same_device_row(Some(old), old, next, &selected, Some(&selected)), Some(next));
            assert_eq!(rekey_same_device_row(Some(other), old, next, &selected, Some(&selected)), None);
            assert_eq!(rekey_same_device_row(Some(old), old, next, &selected, Some(&("second", 10))), None);
            assert_eq!(rekey_same_device_row(Some(old), old, next, &selected, None), None);
            assert_ne!(next, device_selection_id(visit, 11, !full, gyro, "second", 9));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_select_same_named_second_device_against_fresh_generation() {
    let original = ("first", 3);
    let requested = ("second", 9);
    let mut selected = Some(original);
    assert!(!select_device_from_fresh(&mut selected, requested, Some(("second", 10))));
    assert!(!select_device_from_fresh(&mut selected, requested, Some(original)));
    assert!(!select_device_from_fresh(&mut selected, requested, None));
    assert_eq!(selected, Some(original));
    assert!(select_device_from_fresh(&mut selected, requested, Some(requested)));
    assert_eq!(selected, Some(requested));
    assert!(!select_device_from_fresh(&mut selected, original, Some(requested)));
    assert_eq!(selected, Some(requested));
}

#[cfg(test)]
#[test]
fn w52_m23_selector_focus_and_fixed_key_capture_do_not_cross_owners() {
    use crate::bigpicture::input::menu_chords::{self as chords, Draft, DraftEdge, EditScope, FixedAction, MenuChords, Which};
    use egui::{Context, Event, Key, Modifiers, RawInput, ViewportId};

    let ctx = Context::default();
    let visit = Visit { owner: 17, game: 42, opened: 51 };
    let target = ("controller-37", 9);
    let old = device_selection_id(visit, 10, true, false, target.0, target.1);
    let new = device_selection_id(visit, 11, true, false, target.0, target.1);
    let long_inventory: Vec<_> = (0..48).map(|i|
        device_selection_id(visit, 11, true, false, &format!("controller-{i}"), 9)).collect();
    assert_eq!(long_inventory[37], new);
    assert_eq!(long_inventory.iter().filter(|&&id| id == new).count(), 1);
    let scope = EditScope {
        owner: crate::app::ScreenshotUiScope::synthetic(17, 12, Some(13)),
        visit: 40, opened: 1, viewport: ViewportId::ROOT,
    };
    let key = |pressed, repeat| Event::Key {
        key: Key::B, physical_key: None, pressed, repeat,
        modifiers: Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE },
    };
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        let ctx = ui.ctx();
        chords::store_draft(ctx, Some(Draft::new(scope, Which::Guide,
            MenuChords::default(), ctx.cumulative_frame_nr())));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);

    let mut selection = Some(target);
    let mut out = ctx.run_ui(RawInput { events: vec![key(true, false)], ..Default::default() }, |ui| {
        let ctx = ui.ctx();
        assert!(!crate::bigpicture::exit_shortcut(ctx));
        let mut draft = chords::draft(ctx).unwrap();
        assert_eq!(chords::take_draft_edge(ctx, &mut draft), DraftEdge::None);
        assert_eq!(draft.reserved, Some(FixedAction::ExitBigPicture));
        assert!(draft.replacement().is_none());
        assert_eq!(rekey_same_device_row(Some(old), old, new, &target, Some(&target)), Some(new));
        let replacement = (target.0, target.1 + 1);
        assert_eq!(rekey_same_device_row(Some(old), old, new, &target, Some(&replacement)), None);
        assert!(!select_device_from_fresh(&mut selection, target, Some(replacement)));
        assert_eq!(selection, Some(target));
        chords::store_draft(ctx, None);
        ctx.input_mut(|i| i.events.push(key(true, false)));
        assert!(!crate::bigpicture::exit_shortcut(ctx));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    for event in [key(true, true), key(false, false)] {
        let mut out = ctx.run_ui(RawInput { events: vec![event], ..Default::default() }, |ui| {
            assert!(!crate::bigpicture::exit_shortcut(ui.ctx()));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
    let mut out = ctx.run_ui(RawInput { events: vec![key(true, false)], ..Default::default() }, |ui| {
        assert!(crate::bigpicture::exit_shortcut(ui.ctx()));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
}

fn commit_device_row(picker: &mut Picker, endpoint: NativeEndpoint, gyro: bool) -> bool {
    let readback = client::poll_controllers();
    if gyro {
        let current = selected_gyro_endpoint(&readback, Some(&endpoint));
        if !select_device_from_fresh(&mut picker.gyro_native_endpoint, endpoint, current) { return false; }
        picker.gyro_view_cache = None;
    } else {
        let current = selected_endpoint(&readback, Some(&endpoint));
        if !select_device_from_fresh(&mut picker.native_endpoint, endpoint, current) { return false; }
        picker.native_view_cache = None;
    }
    // Switching editing controller target retires any stale draft/return anchor.
    picker.command_draft = None;
    picker.clear_key_draft();
    picker.key_return = None;
    picker.config_return = None;
    picker.native_command_return = None;
    picker.action_set_focus_return = None;
    true
}

// Both real selector surfaces measure and paint the same wrapped label, and
// register that exact row for mouse/touch and controller input.
fn device_selector_row(
    bp: &mut BigPicture, ui: &Ui, clip: Rect, mut row: Rect, scale: f32,
    target: Id, title: &str, selected: bool,
) -> (Rect, Hit) {
    let p = ui.painter().with_clip_rect(clip);
    let pad = (12.0 * scale).min(row.width().max(0.0) * 0.1);
    let title = if selected { format!("{title} ({})", t!("Selected")) } else { title.to_owned() };
    let ink = crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS;
    let galley = crate::bigpicture::steam_ui::controller::device_title_galley(
        &p, &title, w::font(16.0 * scale), ink, row.width() - 2.0 * pad);
    row.max.y = row.min.y + row.height().max(galley.size().y + 14.0 * scale)
        .max(paint::MIN_HIT_TARGET_PX);
    let hit = bp.focus.item(ui, target, row, clip, Place::Page);
    if hit.focused { bp.focus.hide_ring(); }
    p.rect_filled(row, CornerRadius::same(4), if hit.focused {
        cfg_paint::CARD_FOCUSED_BG
    } else {
        cfg_paint::CARD_IDLE_BG
    });
    p.with_clip_rect(row.intersect(clip))
        .galley(pos2(row.left() + pad, row.center().y - galley.size().y * 0.5), galley, ink);
    (row, hit)
}

fn draw_steam_configurator_editor(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    picker: &mut Picker,
    scope: Visit,
    id: AppId,
    top: f32,
    ready: bool,
    saved: &BindingChoice,
    active_tpl_layout: &GameControllerLayout,
    cfg: &GameControllerConfig,
    rear_cfg: &GameControllerConfig,
    rear_bank: Option<&serde_json::Value>,
    spec: &ControllerLayoutSummarySpec,
    row_actions: &[(ControllerBindingSection, SteamRowAction)],
) -> f32 {
    use cfg_paint::{
        ConfiguratorIcon as Icon, ConfiguratorNavTab as Tab, ControlVisualState as State,
    };
    let returned = picker.r5_editor_return.take();
    let mut top = if let Some(anchor) = &returned {
        let scroll = bp.scroller("page");
        let restored_top = top + scroll.pos - anchor.scroll;
        *scroll = Default::default();
        scroll.pos = anchor.scroll;
        scroll.target = anchor.scroll;
        ui.ctx().request_repaint();
        restored_top
    } else {
        top
    };
    let cs = calibrated_controller_scale(bp, ui, f);
    // The rail/header/footer are tied to the live viewport, not scroll offset.
    let (shell, _, _) = editor_shell_and_body(f.view, top, cs, ui.clip_rect());
    let family = bp.active_glyph_family(bp.pads > 0);
    let active_tab = picker
        .steam_nav_tab
        .unwrap_or_else(|| nav_tab_for_section(picker.steam_section));
    let epoch = picker.epoch;
    let frame = ui.ctx().cumulative_frame_nr();
    let ready = ready && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard() && picker.editor_tab_frame != Some(frame);
    let tab_labels: [&str; 8] = [
        t!("Buttons"),
        t!("D-Pad"),
        t!("Triggers"),
        t!("Joysticks"),
        t!("Trackpads"),
        t!("Gyro"),
        t!("Virtual Menus"),
        t!("Action Sets"),
    ];

    // Register all 8 rail tabs first so D-pad focus & pointer clicks work on the rail.
    let mut focused_rail_tab = None;
    let mut tab_change = gap9::FrameChoice::Empty;
    for (idx, tab) in Tab::ALL.into_iter().enumerate() {
        let tab_rect = shell.rail_tab_rect(tab);
        let tab_id = Id::unique(("bp-steam-cfg-rail", scope.owner, id, scope.opened, epoch, idx));
        let hit = bp.focus.item(ui, tab_id, tab_rect, ui.clip_rect(), Place::Page);
        if hit.focused {
            focused_rail_tab = Some(tab);
            bp.focus.hide_ring();
        }
        if ready && !bp.focus.moved && hit.activated && tab != active_tab
            && f.view.intersect(ui.clip_rect()).contains_rect(tab_rect)
        {
            tab_change.offer(tab);
        }
    }
    if let Some(tab) = tab_change.unique() {
        if picker.private_set_return.is_some() {
            picker.private_set_return = None;
            picker.private_return_drain = false;
        }
        picker.key_return = None;
        picker.config_return = None;
        picker.native_command_return = None;
        picker.action_set_focus_return = None;
        picker.steam_nav_tab = Some(tab);
        picker.steam_section = section_for_nav_tab(tab);
        picker.editor_tab_frame = Some(frame);
        bp.focus.take_press();
        bp.focus.moved = true;
        *bp.scroller("page") = Default::default();
        top = f.view.top();
        ui.ctx().request_repaint();
    }
    // The rail gets the first gesture, never the newly exposed content.
    let ready = ready && picker.editor_tab_frame != Some(frame);
    let (shell, layout, body_clip) = editor_shell_and_body(f.view, top, cs, ui.clip_rect());
    let view = layout.view;
    let body_painter = ui.painter().with_clip_rect(body_clip);

    let header_title = format!("{} · {}", spec.game_title, spec.active_template_name);
    let active_tab = picker.steam_nav_tab.unwrap_or(active_tab);
    cfg_paint::paint_editor_shell_focused(
        ui.painter(),
        &shell,
        &header_title,
        active_tab,
        focused_rail_tab,
        tab_labels,
        family,
    );

    // Paint before body so opening a sheet also keeps this frame's chrome.
    cfg_paint::paint_editor_footer_bar(
        ui.painter(), shell.view, cs, family, t!("Menu"),
        &[(SteamGlyph::FaceConfirm, t!("Select")), (SteamGlyph::FaceBack, t!("Back"))],
    );
    let show_help = active_tab == Tab::ActionSets;
    let mut help_focused = false;
    if show_help {
        let help_id = Id::unique(("bp-steam-cfg-help", scope.owner, id, epoch));
        if std::mem::take(&mut picker.help_return) { restore_template_focus(bp, help_id); }
        let hit = bp.focus.item(ui, help_id, layout.help_btn_rect, body_clip, Place::Page);
        if !bp.focus.moved && editor_hit_ready(ui, f, ready, &hit, layout.help_btn_rect, body_clip) {
            picker.switch(View::ActionSetHelp);
            ui.ctx().request_repaint();
            return view.height();
        }
        if hit.focused {
            help_focused = true;
            bp.focus.hide_ring();
        }
    }
    let tab_idx = Tab::ALL.iter().position(|&t| t == active_tab).unwrap_or(0);
    cfg_paint::paint_editor_page_title(&body_painter, &layout, tab_labels[tab_idx], show_help, help_focused);

    let mut y = layout.first_content_y();
    let card_h = cfg_paint::EDITOR_CARD_H_CSS * cs;
    let card_gap = cfg_paint::EDITOR_CARD_GAP_CSS * cs;
    let section_gap = cfg_paint::EDITOR_SECTION_TOP_GAP_CSS * cs;
    let row_key = |tag: &'static str, idx: usize| editor_card_id(scope, epoch, tab_idx, tag, idx);
    if let Some(button) = picker.take_editor_catalog_return(scope, catalog_login(f), tab_idx) {
        let target = match button {
            EditorCatalogButton::ActionSets if active_tab == Tab::ActionSets => row_key("dual", 1),
            EditorCatalogButton::SavedLayouts if !picker.selection.items.is_empty() => row_key("act", 90),
            _ => Id::unique(("bp-steam-cfg-rail", scope.owner, id, scope.opened, epoch, tab_idx)),
        };
        bp.focus.take_press();
        restore_template_focus(bp, target);
    }
    if let Some(anchor) = returned.filter(|_| active_tab == Tab::Buttons) {
        restore_template_focus(bp, row_key(anchor.control.tag(), anchor.key.card()));
    }
    // Actual explicit connection choices only when needed, preserving the
    // existing single-device official editor layout and all twenty source rows.
    let snapshot=client::poll_controllers();
    let gyro_tab=client::STANDALONE_ARM && active_tab==Tab::Gyro;
    let endpoints=device_selection_rows(&snapshot,gyro_tab);
    let selected=if gyro_tab{picker.gyro_native_endpoint.clone()}else{picker.native_endpoint.clone()};
    if snapshot.controllers.len()>1 || selected.as_ref().is_some_and(|e|!endpoints.iter().any(|(v,_)|v==e)){
        y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,t!("Select controller"));
        for (endpoint,label) in endpoints {
            let target=device_selection_id(scope,epoch,true,gyro_tab,endpoint.id(),endpoint.generation());
            let (card,hit)=device_selector_row(bp,ui,body_clip,layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS),
                cs,target,&label,selected.as_ref()==Some(&endpoint));
            y=card.bottom()+card_gap;
            if ready && !bp.focus.moved && hit.activated && body_clip.contains_rect(card)
                && f.view.contains_rect(card) && ui.is_enabled() && commit_device_row(picker,endpoint,gyro_tab) {
                bp.focus.take_press();
                picker.editor_tab_frame = Some(frame);
                bp.focus.moved=true;ui.ctx().request_repaint();return (y-top).max(view.height());
            }
        }
    }

    if let Some((key, gear)) = picker.key_return.take() {
        if let Some((tab, idx)) = key_card(key) {
            if tab == active_tab {
                let tag = match (tab == Tab::Dpad, gear) {
                    (true, true) => "igear", (true, false) => "iprim",
                    (false, true) => "gear", (false, false) => "prim",
                };
                restore_template_focus(bp, row_key(tag, idx));
            }
        }
    }
    if let Some((tab,idx)) = picker.calibration_restore.take() && tab == active_tab {
        restore_template_focus(bp,row_key("act",idx));
    }
    let paint_binding_glyph = |bp: &mut BigPicture,
                                   y: &mut f32,
                                   idx: usize,
                                   glyph: Option<SteamGlyph>,
                                   label: &str,
                                   val: &str,
                                   is_dropdown: bool|
     -> (bool, bool) {
        let card = layout.card_rect(*y, cfg_paint::EDITOR_CARD_H_CSS);
        let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
        let p_id = row_key("prim", idx);
        let g_id = row_key("gear", idx);
        if bp.preferred == Some(p_id) || bp.preferred == Some(g_id) {
            let scroll = bp.scroller("page");
            if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, card, body_clip) {
                scroll.reveal(start, end, body_clip.height(), 4.0 * cs);
                ui.ctx().request_repaint();
            }
        }
        let p_hit = bp.focus.item(ui, p_id, controls.primary_btn, body_clip, Place::Page);
        let g_hit = bp.focus.item(ui, g_id, controls.gear_btn, body_clip, Place::Page);
        let row_focused = p_hit.focused || g_hit.focused;
        if row_focused {
            bp.focus.hide_ring();
        }
        let p_state = if p_hit.focused {
            State::Focused
        } else if val == "Unbound" || val.is_empty() {
            State::Unbound
        } else {
            State::Normal
        };
        let g_state = if g_hit.focused {
            State::Focused
        } else {
            State::Normal
        };
        cfg_paint::paint_binding_row_card(
            &body_painter, card, cs, row_focused, glyph, family, label, val, is_dropdown, p_state, g_state,
        );
        *y += card_h + card_gap;
        let enabled = ready && !bp.focus.moved;
        exclusive_card_activation(
            editor_hit_ready(ui, f, enabled, &p_hit, controls.primary_btn, body_clip),
            editor_hit_ready(ui, f, enabled, &g_hit, controls.gear_btn, body_clip),
        )
    };

    let paint_binding_icon_card = |bp: &mut BigPicture,
                                  card: Rect,
                                  idx: usize,
                                  icon: Option<Icon>,
                                  label: &str,
                                  val: &str,
                                  is_dropdown: bool|
     -> (bool, bool) {
        let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
        let p_id = row_key("iprim", idx);
        let g_id = row_key("igear", idx);
        if bp.preferred == Some(p_id) || bp.preferred == Some(g_id) {
            let scroll = bp.scroller("page");
            if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, card, body_clip) {
                scroll.reveal(start, end, body_clip.height(), 4.0 * cs);
                ui.ctx().request_repaint();
            }
        }
        let p_hit = bp.focus.item(ui, p_id, controls.primary_btn, body_clip, Place::Page);
        let g_hit = bp.focus.item(ui, g_id, controls.gear_btn, body_clip, Place::Page);
        let row_focused = p_hit.focused || g_hit.focused;
        if row_focused {
            bp.focus.hide_ring();
        }
        let ring_unbound=active_tab==Tab::Joysticks && (4..=5).contains(&idx) && val==t!("Add command");
        let p_state = if p_hit.focused {
            State::Focused
        } else if val == "Unbound" || val.is_empty() || ring_unbound {
            State::Unbound
        } else {
            State::Normal
        };
        let g_state = if g_hit.focused {
            State::Focused
        } else if ring_unbound {
            State::Unbound
        } else {
            State::Normal
        };
        cfg_paint::paint_binding_row_card_icon(
            &body_painter, card, cs, row_focused, icon, family, label, val, is_dropdown, p_state, g_state,
        );
        let enabled = ready && !bp.focus.moved;
        exclusive_card_activation(
            editor_hit_ready(ui, f, enabled, &p_hit, controls.primary_btn, body_clip),
            editor_hit_ready(ui, f, enabled, &g_hit, controls.gear_btn, body_clip),
        )
    };

    let paint_binding_icon = |bp: &mut BigPicture, y: &mut f32, idx, icon, label: &str, val: &str, is_dropdown| {
        let card = layout.card_rect(*y, cfg_paint::EDITOR_CARD_H_CSS);
        let activation = paint_binding_icon_card(bp, card, idx, icon, label, val, is_dropdown);
        *y += card_h + card_gap;
        activation
    };

    let paint_dropdown = |bp: &mut BigPicture, y: &mut f32, idx: usize, label: &str, val: &str| -> bool {
        let card = layout.card_rect(*y, cfg_paint::EDITOR_CARD_H_CSS);
        let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
        let hit = bp.focus.item(ui, row_key("drop", idx), controls.standalone_dropdown, body_clip, Place::Page);
        if hit.focused {
            bp.focus.hide_ring();
        }
        let state = if hit.focused { State::Focused } else { State::Normal };
        cfg_paint::paint_standalone_dropdown_row(&body_painter, card, cs, hit.focused, label, val, state);
        *y += card_h + card_gap;
        !bp.focus.moved && editor_hit_ready(ui, f, ready, &hit, controls.standalone_dropdown, body_clip)
    };

    let paint_inline_btn = |bp: &mut BigPicture, y: &mut f32, idx: usize, label: &str, btn: &str| -> bool {
        let card = layout.card_rect(*y, cfg_paint::EDITOR_CARD_H_CSS);
        let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
        let hit = bp.focus.item(ui, row_key("act", idx), controls.inline_action_btn, body_clip, Place::Page);
        if hit.focused {
            bp.focus.hide_ring();
        }
        let state = if hit.focused { State::Focused } else { State::Normal };
        cfg_paint::paint_inline_action_row(&body_painter, card, cs, hit.focused, label, btn, state);
        *y += card_h + card_gap;
        !bp.focus.moved && editor_hit_ready(ui, f, ready, &hit, controls.inline_action_btn, body_clip)
    };

    let native_identity=if matches!(active_tab,Tab::Triggers|Tab::Joysticks|Tab::Trackpads|Tab::VirtualMenus) {
        picker.native_paint_scope(bp,ui,f,scope,saved,cfg)
    }else{None};
    let native_selected=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
    let endpoint_available=native_selected.is_some();
    let native_touch_caps=native_selected.as_ref().and_then(client::pads::native_touch_capabilities);
    let digital_caps=(active_tab==Tab::Triggers).then(||native_selected.as_ref().and_then(client::pads::native_trigger_capabilities)).flatten();
    let native_row=|bp:&mut BigPicture,picker:&mut Picker,y:&mut f32,index:usize,ic:Icon,label:&str| {
        let Some((source,_))=native_card(active_tab,index,false) else{return false;};
        // Generic single-surface rows intentionally have no side glyph:
        // the painter exposes only left/right pad icons.
        let icon=(!source.is_single_pad() && !source.is_stick_ring()).then_some(ic);
        let unsupported=client::STANDALONE_ARM && ((active_tab==Tab::Trackpads
            && !native_touch_caps.is_some_and(|caps|caps.supports(source)))
            || (active_tab==Tab::Triggers && !digital_source_current(source,digital_caps)));
        let ring_unavailable=source.is_stick_ring() && (!endpoint_available
            || native_identity.as_ref().and_then(|s|s.get("scope_version")).and_then(|v|v.as_u64())!=Some(2));
        if unsupported || ring_unavailable || native_identity.is_none() && (client::STANDALONE_ARM || active_tab == Tab::Triggers){
            let card=layout.card_rect(*y,cfg_paint::EDITOR_CARD_H_CSS);
            let reason=if !endpoint_available{
                t!("Select controller")
            }else if unsupported{t!("Unavailable")}else{t!("Source layout unavailable")};
            for key in [row_key("igear",index),row_key("iprim",index)]{
                if bp.focus.current==Some(key){bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;}
            }
            let old=if unsupported && digital_trigger_side(source).is_some() && native_identity.is_some() {
                let p=native_saved_program(cfg,native_identity.as_ref(),source);
                let t=native_saved_target(cfg,native_identity.as_ref(),source);
                (p.is_some() || t.is_some()).then(||format!("{} · {} ({})",
                    axis_controls::command_label(source,t,p),t!("Read-only"),reason))
            }else{None};
            cfg_paint::paint_binding_row_card_icon(&body_painter,card,cs,false,icon,family,label,old.as_deref().unwrap_or(reason),false,State::Disabled,State::Disabled);
            *y+=card_h+card_gap;return false;
        }
        let program=native_saved_program(cfg,native_identity.as_ref(),source);
        let target=native_saved_target(cfg,native_identity.as_ref(),source);
        let value=if source.is_stick_ring() && target.is_none() && program.is_none(){
            t!("Add command").into()
        }else{axis_controls::command_label(source,target,program)};
        let (primary,gear)=paint_binding_icon(bp,y,index,icon,label,&value,false);
        if (primary || gear) && !bp.focus.moved {
            let Some((_,origin))=native_card(active_tab,index,gear) else{return false;};
            picker.open_config_review(ReviewKind::Native(source,gear),origin,bp,f,scope,saved);
            ui.ctx().request_repaint();
            return true;
        }
        false
    };
    let axis_state=if client::STANDALONE_ARM && matches!(active_tab,Tab::Joysticks|Tab::Trackpads|Tab::Triggers){
        let endpoint=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
        axis_presentation(&display_context(bp,ui,f,scope,saved,picker.native_endpoint.as_ref()),
            scope,saved,cfg,endpoint.as_ref(),overview_busy(f,id),matches!(active_tab,Tab::Joysticks|Tab::Triggers))
    }else{ControllerQuickAxes::blocked(t!("Unavailable"))};
    let axis_row=|bp:&mut BigPicture,picker:&mut Picker,y:&mut f32,index:usize,field:AxisField|{
        let card=layout.card_rect(*y,cfg_paint::EDITOR_CARD_H_CSS);
        let control=cfg_paint::BindingRowControlLayout::compute(card,cs).standalone_dropdown;
        let enabled=axis_state.value(field).is_some();
        let value=axis_state.value(field).map_or_else(||axis_state.reason(field).into(),|t|field.current(t));
        let row_id=row_key("drop",index);
        if !enabled&&bp.focus.current==Some(row_id){
            bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
        }
        let hit=enabled.then(||bp.focus.item(ui,row_id,control,body_clip,Place::Page));
        let focused=hit.as_ref().is_some_and(|h|h.focused);
        if focused{bp.focus.hide_ring();}
        cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,focused,field.title(),&value,
            if !enabled{State::Disabled}else if focused{State::Focused}else{State::Normal});
        *y+=card_h+card_gap;
        if let Some(hit)=hit.as_ref() && let Some(proof)=axis_state.proof
            && !bp.focus.moved && personal_action_ready(ui,f,ready,hit,control){
            picker.open_axis_review(field,ReviewOrigin::Card(tab_idx,"drop",index),bp,ui,f,scope,saved,proof);
            ui.ctx().request_repaint();return true;
        }
        false
    };
    match active_tab {
        Tab::Buttons => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Face Buttons"));
            if paint_dropdown(bp, &mut y, 0, t!("Virtual controller target"), &spec.target_device_label) {
                picker.open_config_review(ReviewKind::Target,ReviewOrigin::Card(tab_idx,"drop",0),bp,f,scope,saved);
                ui.ctx().request_repaint();
            }
            if paint_dropdown(
                bp,
                &mut y,
                1,
                t!("Face button labels"),
                face_layout_label(game_input::virtual_face_layout(id)),
            ) {
                picker.open_config_review(ReviewKind::Face,ReviewOrigin::Card(tab_idx,"drop",1),bp,f,scope,saved);
                ui.ctx().request_repaint();
            }
            let shoulder_source = shoulder_key_source(bp, f, scope, saved);
            let shown = display_context(bp, ui, f, scope, saved, picker.native_endpoint.as_ref());
            let source_agrees = shown.ready().is_none_or(|ctx| shoulder_source.as_ref() == Some(&ctx.document));
            let shown_set = shown.ready().filter(|_| source_agrees).and_then(|ctx| ctx.selected(cfg)
                .and_then(|index| ctx.sets.get(index).map(|set| (ctx, set))));
            let non_base = shown_set.is_some_and(|(ctx, set)| !selected_set_is_base(&ctx.document, &set.name));
            if matches!(&picker.private_set_return,Some(PrivateSetOperation::Author(action_set_editor::Operation::Ordinary{layer:None,..})))
                && let Some(message)=picker.private_set_status{
                y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,message);
            }
            for (idx, (glyph, label)) in [
                (SteamGlyph::FaceConfirm, t!("A Button")), (SteamGlyph::FaceBack, t!("B Button")),
                (SteamGlyph::FaceX, t!("X Button")), (SteamGlyph::FaceY, t!("Y Button")),
                (SteamGlyph::Lb, t!("Left Bumper")), (SteamGlyph::Rb, t!("Right Bumper")),
            ]
            .into_iter()
            .enumerate()
            {
                if !editable_key_source(saved) {
                    let card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
                    cfg_paint::paint_binding_row_card(&body_painter, card, cs, false, Some(glyph), family,
                        label, t!("External layout (read-only)"), false, State::Disabled, State::Disabled);
                    y += card_h + card_gap;
                    continue;
                }
                let control = BUTTON_KEYS[idx];
                let value = shown_set.and_then(|(_, set)| selected_button_caption(set, control))
                    .unwrap_or_else(|| if !source_agrees {
                        t!("Source layout unavailable").to_owned()
                    } else if non_base {
                        t!("Unknown").to_owned()
                    } else {
                        shoulder_source.as_ref().map_or_else(
                            || t!("Source layout unavailable").to_owned(),
                            |doc| {
                                if doc.has_native_control(control) {
                                    return t!("Game action (native Steam Input)").to_owned();
                                }
                                doc.legacy_map().0.get(&control).map(|outputs| outputs.iter()
                                    .map(|out| out.display_label()).collect::<Vec<_>>().join(", "))
                                    .filter(|v| !v.is_empty()).unwrap_or_else(|| t!("Default").to_owned())
                            })
                    });
                if non_base && source_agrees && matches!(saved,BindingChoice::Custom(_))
                    && let Some((ctx,set))=shown_set
                    && ctx.document.authored_ordinary_binding(&set.name,None,control).is_ok()
                    && private_set_surface(bp,ui,f,scope)
                {
                    let op=PrivateSetOperation::Author(action_set_editor::Operation::Ordinary{
                        parent:set.name.clone(),layer:None,control});
                    if picker.private_set_return.as_ref()==Some(&op){
                        picker.private_set_return=None;
                        picker.private_return_drain=true;
                        bp.focus.take_press();
                        bp.focus.suppress_drawer_pointer();
                        restore_template_focus(bp,row_key("prim",idx));
                        let actual=cfg_paint::BindingRowControlLayout::compute(
                            layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS),cs).primary_btn;
                        summary_reveal(bp,actual,top,body_clip,cs);
                        ui.ctx().request_repaint();
                    }
                    let (primary,gear)=paint_binding_glyph(bp,&mut y,idx,Some(glyph),label,&value,false);
                    if (primary||gear)&&!bp.focus.moved{
                        picker.open_private_set(bp,ui,f,scope,saved,ctx,op);
                        if picker.view==View::PrivateActionSetEdit{
                            ui.ctx().request_repaint();return view.height();
                        }
                    }
                    continue;
                }
                if !source_agrees || non_base || shoulder_source.is_none()
                    || (BUMPER_KEYS.contains(&control) && shoulder_source.as_ref().is_some_and(|doc| doc.has_native_control(control))) {
                    let card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
                    cfg_paint::paint_binding_row_card(&body_painter, card, cs, false, Some(glyph), family,
                        label, &value, false, State::Disabled, State::Disabled);
                    y += card_h + card_gap;
                    continue;
                }
                let (primary, gear) = paint_binding_glyph(bp, &mut y, idx, Some(glyph), label, &value, false);
                if (primary || gear) && !bp.focus.moved {
                    if BUMPER_KEYS.contains(&control) {
                        picker.key_device = None;
                        picker.key_action_set = Some(Picker::key_scope_snapshot(cfg));
                        picker.key_endpoint = Some(picker.native_endpoint.clone());
                        picker.key_base = shoulder_source.clone();
                        picker.key_draft = picker.key_base.clone();
                        picker.key_failed = false;
                        picker.switch(View::KeyBinding(control, gear));
                    } else {
                        picker.open_key_checked(control, gear, saved, &f.app.local.steam_root, scope, shoulder_source.as_ref());
                    }
                    ui.ctx().request_repaint();
                    return view.height();
                }
            }
            if matches!(&picker.private_set_return,Some(PrivateSetOperation::Author(action_set_editor::Operation::Ordinary{layer:None,..})))
                && !matches!(&shown,DisplayState::Checking)
            {
                // Same set/control cannot be proved by the current source.
                // Never redirect to a different binding with the same label.
                picker.private_set_return=None;
                picker.private_return_drain=true;
                bp.focus.take_press();
                bp.focus.suppress_drawer_pointer();
                restore_template_focus(bp,Id::unique(("bp-steam-cfg-rail",scope.owner,id,scope.opened,epoch,tab_idx)));
                ui.ctx().request_repaint();
            }
            y += section_gap;
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Back Grip Buttons"));
            let (rear_cards, next_y) = rear_editor_cards(&layout, y, cs);
            let bank_reviewable = rear_bank_reviewable(id, saved, cfg, rear_bank);
            for (key, card) in RearKey::UI.into_iter().zip(rear_cards) {
                let lbl = key.label();
                let val = key.mapping(rear_cfg);
                if !cfg.extended_buttons_enabled || !bank_reviewable {
                    cfg_paint::paint_binding_row_card_icon(&body_painter, card, cs, false, Some(Icon::BackPaddle(lbl)), family,
                        lbl, t!("Unavailable"), false, State::Disabled, State::Disabled);
                    continue;
                }
                let (prim_act, gear_act) = paint_binding_icon_card(
                    bp,
                    card,
                    key.card(),
                    Some(Icon::BackPaddle(lbl)),
                    lbl,
                    preset_action_label(val),
                    false,
                );
                if ready && !bp.focus.moved && let Some(control) = R5EditorControl::from_activation(prim_act, gear_act)
                        && let Some(opener_scope) = R5EditorScope::capture(
                            scope, catalog_login(f), picker.wake, &snapshot, picker.native_endpoint.as_ref(),
                        ).map(|editor| editor.with_bank(rear_bank))
                    {
                        let scroll = bp.scroller("page").pos.max(0.0);
                        picker.open_r5_editor(R5EditorAnchor { origin: None, key, scope: opener_scope, control, scroll });
                        bp.focus.take_press();
                        bp.focus.current = None;
                        bp.focus.moved = true;
                        ui.ctx().request_repaint();
                        return view.height();
                    }
            }
            y = next_y;
        }
        Tab::Dpad => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Directional Pad"));
            let display=display_context(bp,ui,f,scope,saved,picker.native_endpoint.as_ref());
            let dpad=DpadRows::from_context(display.ready().map(|d|&d.context), cfg);
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, &dpad.behavior);
            // Source document behavior stays above the separate native setting.
            // Cached saved scope is display-only; opening must recapture live proof.
            let mode=if client::STANDALONE_ARM && selected_endpoint(&snapshot,picker.native_endpoint.as_ref()).is_some(){
                let identity=picker.native_paint_scope(bp,ui,f,scope,saved,cfg);
                scoped_dpad_saved(cfg,id,identity.as_ref())
            }else{None};
            let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
            let control=cfg_paint::BindingRowControlLayout::compute(card,cs).standalone_dropdown;
            let full=body_clip.contains_rect(control) && f.view.contains_rect(control);
            let hit=mode.is_some().then(||bp.focus.item(ui,row_key("drop",0),control,body_clip,Place::Page));
            let focused=hit.as_ref().is_some_and(|h|h.focused);
            if focused{bp.focus.hide_ring();}
            cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,focused,t!("Native D-Pad mode (saved)"),
                mode.map(native_dpad_mode_label).unwrap_or(t!("Unavailable")),
                if mode.is_none(){State::Disabled}else if focused{State::Focused}else{State::Normal});
            y+=card_h+card_gap;
            if full && !bp.focus.moved && hit.as_ref().is_some_and(|h|editor_hit_ready(ui,f,ready,h,control,body_clip)){
                picker.open_dpad_review(ReviewOrigin::Card(tab_idx,"drop",0),bp,ui,f,scope,saved);
                ui.ctx().request_repaint();return view.height();
            }
            for (idx, (ic, lbl)) in [
                (Icon::DpadUp, t!("D-Pad Up")), (Icon::DpadDown, t!("D-Pad Down")),
                (Icon::DpadLeft, t!("D-Pad Left")), (Icon::DpadRight, t!("D-Pad Right")),
            ].into_iter().enumerate() {
                if !editable_key_source(saved) || (display.ready().is_some() && !dpad.base_editable) {
                    let card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
                    cfg_paint::paint_binding_row_card_icon(&body_painter, card, cs, false, Some(ic), family,
                        lbl, &dpad.bindings[idx], false, State::Disabled, State::Disabled);
                    y += card_h + card_gap;
                    continue;
                }
                let (primary, gear) = paint_binding_icon(bp, &mut y, idx, Some(ic), lbl, &dpad.bindings[idx], false);
                if (primary || gear) && !bp.focus.moved {
                    picker.open_key_checked(DPAD_KEYS[idx], gear, saved, &f.app.local.steam_root, scope,
                        display.ready().map(|ctx| &ctx.document));
                    ui.ctx().request_repaint();
                    return view.height();
                }
            }
        }
        Tab::Triggers => {
            let curve_label = saved_trigger_curve_label(id);
            let shared_curve = format!("{} (LT/RT)", t!("Trigger response curve"));
            for (side, group) in axis_controls::TRIGGER_GROUPS.into_iter().enumerate() {
                if side != 0 { y += section_gap; }
                y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, group.axis);
                // One existing shared response curve, not two independent mode
                // settings. Both entries edit the same saved preference.
                if paint_dropdown(bp, &mut y, side, &shared_curve, &curve_label) {
                    picker.open_config_review(ReviewKind::Trigger,ReviewOrigin::Card(tab_idx,"drop",side),bp,f,scope,saved);
                    ui.ctx().request_repaint();return view.height();
                }
                let (full_icon, soft_icon, full, soft) = if group.right {
                    (Icon::Glyph(SteamGlyph::Rt), Icon::TriggerSoftRight, t!("Right Trigger Full Pull"), t!("Right Trigger Soft Pull"))
                } else {
                    (Icon::Glyph(SteamGlyph::Lt), Icon::TriggerSoftLeft, t!("Left Trigger Full Pull"), t!("Left Trigger Soft Pull"))
                };
                for (idx, icon, name) in [(group.full,full_icon,full),(group.soft,soft_icon,soft)] {
                    if native_row(bp,picker,&mut y,idx,icon,name) { return view.height(); }
                }
                // These are the actual independent analog source and range
                // for this exact scoped controller, not digital command edits.
                let tuning=axis_state.tuning.filter(|_|native_identity.is_some() && endpoint_available);
                let trigger_proof=native_selected.as_ref().and_then(client::pads::native_trigger_proof);
                let caps=trigger_proof.map_or([false;2],|p|p.caps);
                for (n,field) in TriggerField::fields(group.right).into_iter().enumerate() {
                    let index=20+side*3+n;
                    let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                    let control=cfg_paint::BindingRowControlLayout::compute(card,cs).standalone_dropdown;
                    let enabled=tuning.is_some() && axis_state.proof.is_some() && field.supported(caps)
                        && (!field.range_field() || trigger_proof.is_some_and(|p|p.ranges[usize::from(field.right())].is_some()));
                    let row_id=row_key("drop",index);
                    if !enabled && bp.focus.current==Some(row_id){
                        bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
                    }
                    let hit=enabled.then(||bp.focus.item(ui,row_id,control,body_clip,Place::Page));
                    let focused=hit.as_ref().is_some_and(|h|h.focused);
                    if focused {bp.focus.hide_ring();}
                    let value=if !field.supported(caps){t!("Unavailable").into()}
                        else{tuning.zip(trigger_proof).map_or_else(||axis_state.reason(AxisField::StickGain).into(),|(t,p)|field.saved_effective(t,p))};
                    if !enabled && matches!(field,TriggerField::Output(_)) {
                        axis_controls::paint_trigger_axis(&body_painter,card,cs,group.axis,false,f.t.text_dim);
                    }else{
                        cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,focused,field.title(),&value,
                            if !enabled{State::Disabled}else if focused{State::Focused}else{State::Normal});
                    }
                    y+=card_h+card_gap;
                    if let Some(hit)=hit.as_ref() && let Some(proof)=axis_state.proof
                        && !bp.focus.moved && personal_action_ready(ui,f,ready,hit,control){
                        let Some(trigger_proof)=trigger_proof else{continue;};
                        picker.open_trigger_review(field,trigger_proof,ReviewOrigin::Card(tab_idx,"drop",index),bp,ui,f,scope,saved,proof);
                        ui.ctx().request_repaint();return view.height();
                    }
                }
            }
        }
        Tab::Joysticks => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Thumbsticks"));
            let endpoint=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
            let tuning=axis_state.value(AxisField::StickGain);
            // The gear is local disclosure only, keyed to the exact editor
            // visit and physical endpoint, not the last list position.
            if picker.stick_gear.as_ref().is_some_and(|(visit,selected,_)| *visit!=scope || endpoint.as_ref()!=Some(selected))
                || tuning.is_none(){picker.stick_gear=None;}
            for (side,heading,idx,click,touch) in [
                (NativeStickSide::Right,t!("Right Stick"),2,Icon::Glyph(SteamGlyph::R3),Icon::StickTouchRight),
                (NativeStickSide::Left,t!("Left Stick"),0,Icon::Glyph(SteamGlyph::L3),Icon::StickTouchLeft),
            ]{
                y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,heading);
                let field=StickField::Mode(side);
                let row=90+side.index();
                if let (Some(t),Some(proof),Some(endpoint))=(tuning,axis_state.proof,endpoint.as_ref()){
                    let value=field.current(t);
                    let (primary,gear)=paint_binding_glyph(bp,&mut y,row,None,field.title(),&value,true);
                    if primary && !bp.focus.moved {
                        picker.open_stick_review(field,ReviewOrigin::Card(tab_idx,"prim",row),bp,ui,f,scope,saved,proof);
                        ui.ctx().request_repaint();return view.height();
                    }
                    if gear && !bp.focus.moved {
                        let key=(scope,endpoint.clone(),side);
                        picker.stick_gear=if picker.stick_gear.as_ref()==Some(&key){None}else{Some(key)};
                        bp.focus.take_press();bp.focus.moved=true;ui.ctx().request_repaint();
                    }
                    if picker.stick_gear.as_ref().is_some_and(|(_,_,s)|*s==side){
                        for (n,field) in StickField::parameters(side).into_iter().enumerate(){
                            let parameter=100+side.index()*10+n;
                            let value=field.current(t);
                            if paint_dropdown(bp,&mut y,parameter,field.title(),&value){
                                picker.open_stick_review(field,ReviewOrigin::Card(tab_idx,"drop",parameter),bp,ui,f,scope,saved,proof);
                                ui.ctx().request_repaint();return view.height();
                            }
                        }
                    }
                }else{
                    let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                    let reason=axis_state.reason(AxisField::StickGain);
                    if [row_key("prim",row),row_key("gear",row)].contains(&bp.focus.current.unwrap_or(Id::NULL)){
                        bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
                    }
                    cfg_paint::paint_binding_row_card(&body_painter,card,cs,false,None,family,
                        field.title(),reason,true,State::Disabled,State::Disabled);
                    y+=card_h+card_gap;
                }
                let (click_label,touch_label)=if side==NativeStickSide::Right{
                    (t!("Right Stick Click"),t!("Right Stick Touch"))
                }else{(t!("Left Stick Click"),t!("Left Stick Touch"))};
                if native_row(bp,picker,&mut y,idx,click,click_label)
                    || native_row(bp,picker,&mut y,idx+1,touch,touch_label)
                    || native_row(bp,picker,&mut y,4+side.index(),touch,t!("Outer Ring Command")){return view.height();}
            }
            let dz_label = saved_stick_deadzone(id).label();
            if paint_dropdown(bp, &mut y, 0, t!("Stick deadzone"), &dz_label) {
                picker.open_config_review(ReviewKind::Deadzone,ReviewOrigin::Card(tab_idx,"drop",0),bp,f,scope,saved);
                ui.ctx().request_repaint();
            }
            if paint_inline_btn(bp, &mut y, 10, t!("Calibration & Advanced Settings"), t!("Calibrate")) {
                picker.calibration_opener = Some((Tab::Joysticks,10));
                picker.switch(View::Calibration);
                ui.ctx().request_repaint();
            }
        }
        Tab::Trackpads => {
            if client::STANDALONE_ARM {
                let caps=native_touch_caps.unwrap_or_default();
                let sides: &[usize]=if caps.single{&[2]}else if caps.paired{&[1,0]}else{&[]};
                if sides.is_empty(){
                    y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,t!("Trackpads"));
                    let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                    cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,false,t!("Trackpad behavior"),
                        if endpoint_available{t!("Unavailable")}else{t!("Select controller")},State::Disabled);
                    y+=card_h+card_gap;
                }
                for &side in sides{
                    let heading=match side{0=>t!("Left Trackpad"),1=>t!("Right Trackpad"),_=>t!("Trackpad")};
                    y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,heading);
                    let index=80+side;
                    let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                    let control=cfg_paint::BindingRowControlLayout::compute(card,cs).standalone_dropdown;
                    let row_id=row_key("drop",index);
                    let available=axis_state.tuning.filter(|_|caps.supports_mode(side));
                    if available.is_none() && bp.focus.current==Some(row_id){
                        bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
                    }
                    let hit=available.map(|_|bp.focus.item(ui,row_id,control,body_clip,Place::Page));
                    let focused=hit.as_ref().is_some_and(|h|h.focused);
                    if focused{bp.focus.hide_ring();}
                    cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,focused,touch_mode_title(side),
                        available.map_or(t!("Unavailable"),|t|touch_mode_label(t.touch_modes[side])),
                        if available.is_none(){State::Disabled}else if focused{State::Focused}else{State::Normal});
                    y+=card_h+card_gap;
                    if let (Some(hit),Some(proof))=(hit.as_ref(),axis_state.proof)
                        && !bp.focus.moved && personal_action_ready(ui,f,ready,hit,control){
                        picker.open_touch_mode_review(side,ReviewOrigin::Card(tab_idx,"drop",index),bp,ui,f,scope,saved,proof);
                        ui.ctx().request_repaint();return view.height();
                    }
                    if side==1 && (axis_row(bp,picker,&mut y,72,AxisField::PadGain)||axis_row(bp,picker,&mut y,73,AxisField::PadInvert)){
                        return view.height();
                    }
                    let (offset,labels,icons)=match side{
                        0=>(0,[t!("Left Trackpad Click"),t!("Left Trackpad Touch"),t!("Left Trackpad Up"),t!("Left Trackpad Down"),t!("Left Trackpad Left"),t!("Left Trackpad Right")],
                            [Icon::TrackpadClickLeft,Icon::TrackpadTouchLeft,Icon::TrackpadUp(true),Icon::TrackpadDown(true),Icon::TrackpadLeft(true),Icon::TrackpadRight(true)]),
                        1=>(30,[t!("Right Trackpad Click"),t!("Right Trackpad Touch"),t!("Right Trackpad Up"),t!("Right Trackpad Down"),t!("Right Trackpad Left"),t!("Right Trackpad Right")],
                            [Icon::TrackpadClickRight,Icon::TrackpadTouchRight,Icon::TrackpadUp(false),Icon::TrackpadDown(false),Icon::TrackpadLeft(false),Icon::TrackpadRight(false)]),
                        _=>(60,[t!("Trackpad Click"),t!("Trackpad Touch"),t!("Trackpad Up"),t!("Trackpad Down"),t!("Trackpad Left"),t!("Trackpad Right")],
                            [Icon::TrackpadClickLeft,Icon::TrackpadTouchLeft,Icon::TrackpadUp(true),Icon::TrackpadDown(true),Icon::TrackpadLeft(true),Icon::TrackpadRight(true)]),
                    };
                    for (i,(label,icon)) in labels.into_iter().zip(icons).enumerate(){
                        if native_row(bp,picker,&mut y,offset+i,icon,label){return view.height();}
                    }
                    y+=section_gap;
                }
            }else{
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Left Trackpad"));
            for (idx, (ic, lbl)) in [
                (Icon::TrackpadClickLeft, t!("Left Trackpad Click")),
                (Icon::TrackpadTouchLeft, t!("Left Trackpad Touch")),
                (Icon::TrackpadUp(true), t!("Left Trackpad Up")),
                (Icon::TrackpadDown(true), t!("Left Trackpad Down")),
                (Icon::TrackpadLeft(true), t!("Left Trackpad Left")),
                (Icon::TrackpadRight(true), t!("Left Trackpad Right")),
            ]
            .into_iter()
            .enumerate()
            {
                if native_row(bp,picker,&mut y,idx,ic,lbl) {return view.height();}
            }
            y += section_gap;
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Right Trackpad"));
            if let Some(pad) = gap4_touch_binding(active_tpl_layout) {
                let sens = pad
                    .sensitivity_percent
                    .or(active_tpl_layout.trackpad_sensitivity_percent)
                    .unwrap_or(100);
                let mode_lbl = template_mode_label(pad.mode);
                if paint_dropdown(bp, &mut y, 20, t!("Right trackpad behavior"), mode_lbl) {
                    picker.gap4_touch_source = Some(active_tpl_layout.clone());
                    picker.gap4_touch_failed = false;
                    picker.switch(View::Gap4RightPad(Gap4Touch::Mode));
                    ui.ctx().request_repaint();
                }
                if paint_dropdown(bp, &mut y, 21, t!("Right trackpad sensitivity"), &format!("{sens}%")) {
                    picker.gap4_touch_source = Some(active_tpl_layout.clone());
                    picker.gap4_touch_failed = false;
                    picker.switch(View::Gap4RightPad(Gap4Touch::Sensitivity));
                    ui.ctx().request_repaint();
                }
            }
            for (idx, (ic, lbl)) in [
                (Icon::TrackpadClickRight, t!("Right Trackpad Click")),
                (Icon::TrackpadTouchRight, t!("Right Trackpad Touch")),
                (Icon::TrackpadUp(false), t!("Right Trackpad Up")),
                (Icon::TrackpadDown(false), t!("Right Trackpad Down")),
                (Icon::TrackpadLeft(false), t!("Right Trackpad Left")),
                (Icon::TrackpadRight(false), t!("Right Trackpad Right")),
            ]
            .into_iter()
            .enumerate()
            {
                if native_row(bp,picker,&mut y,idx + 30,ic,lbl) {return view.height();}
            }
            }
        }
        Tab::Gyro => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Gyro Behavior"));
            if client::STANDALONE_ARM {
                let mode=picker.gyro_paint_mode(bp,ui,f,scope,saved,cfg);
                let card=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                let control=cfg_paint::BindingRowControlLayout::compute(card,cs).standalone_dropdown;
                let full=body_clip.contains_rect(control) && f.view.contains_rect(control);
                let hit=mode.is_some().then(||bp.focus.item(ui,row_key("drop",0),control,body_clip,Place::Page));
                let focused=hit.as_ref().is_some_and(|h|h.focused);
                if focused{bp.focus.hide_ring();}
                let readout=mode.zip(picker.gyro_editor_paint.as_ref()).map(|(mode,p)|gyro_scope::saved_label(mode,&p.identity,cfg,scope.game))
                    .unwrap_or_else(||t!("Unavailable").into());
                cfg_paint::paint_standalone_dropdown_row(&body_painter,card,cs,focused,t!("Per-controller gyro mode (saved)"),
                    &readout,
                    if mode.is_none(){State::Disabled}else if focused{State::Focused}else{State::Normal});
                y+=card_h+card_gap;
                if full && !bp.focus.moved && hit.as_ref().is_some_and(|h|editor_hit_ready(ui,f,ready,h,control,body_clip)){
                    picker.open_gyro_review(ReviewOrigin::Card(tab_idx,"drop",0),bp,ui,f,scope,saved);
                    ui.ctx().request_repaint();return view.height();
                }
            }else if paint_dropdown(bp, &mut y, 0, t!("Gyro behavior"), cfg.gyro_behavior.label()) {
                picker.open_gyro_review(ReviewOrigin::Card(tab_idx,"drop",0),bp,ui,f,scope,saved);
                ui.ctx().request_repaint();
            }
            if paint_inline_btn(bp, &mut y, 1, t!("Calibration & Advanced Settings"), t!("Calibrate")) {
                let origin = picker.gyro_editor_paint.take()
                    .filter(|p| p.frame == ui.ctx().cumulative_frame_nr());
                picker.calibration_opener = Some((Tab::Gyro,1));
                picker.switch(View::GyroCalibration);
                picker.gyro_calibration_origin = origin;
                bp.focus.current = None;
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        }
        Tab::VirtualMenus => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Virtual Menus"));
            if !native_identity.as_ref().is_some_and(|s|s.get("scope_version").and_then(|v|v.as_u64())==Some(2)){
                cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,if endpoint_available{t!("Source layout unavailable")}else{t!("Select controller")});
                return view.height();
            }
            let radial_summary = cfg.radial_menu.summary();
            if paint_inline_btn(bp, &mut y, 0, t!("Radial menu"), &radial_summary) {
                picker.preview_kind = VirtualMenuPreviewKind::Radial;
                picker.open_config_review(ReviewKind::RadialCount,ReviewOrigin::Card(tab_idx,"act",0),bp,f,scope,saved);
                ui.ctx().request_repaint();
            }
            let touch_summary = cfg.touch_menu.summary();
            if paint_inline_btn(bp, &mut y, 1, t!("Touch menu"), &touch_summary) {
                picker.preview_kind = VirtualMenuPreviewKind::Touch;
                picker.open_config_review(ReviewKind::TouchCount,ReviewOrigin::Card(tab_idx,"act",1),bp,f,scope,saved);
                ui.ctx().request_repaint();
            }
            for (page,idx,caption) in [(NativeMenuPage::Radial,2,t!("Radial menu")),(NativeMenuPage::Touch,3,t!("Touch menu"))]{
                if let Some(m)=native_menu(cfg,native_identity.as_ref(),page){
                    let caption=format!("{} · {}",caption,t!("Menu trigger"));
                    if paint_inline_btn(bp,&mut y,idx,&caption,m.source.map_or(t!("Unbound"),menu_source_label)) && !bp.focus.moved {
                        picker.open_config_review(ReviewKind::MenuSource(page),ReviewOrigin::Card(tab_idx,"act",idx),bp,f,scope,saved);
                        ui.ctx().request_repaint();return view.height();
                    }
                }
            }
            // The ordinary full Steam editor has its own early return, so it
            // must paint the same typed menu, not depend on the compact branch.
            let focus = bp.focus.current;
            let (requested, focused_slot) = row_actions.iter()
                .filter(|(section, _)| *section == ControllerBindingSection::ActionSets)
                .enumerate()
                .find_map(|(idx, (_, action))| {
                    let (kind, slot, row) = match *action {
                        SteamRowAction::CycleRadialMenuSlot(slot) =>
                            (VirtualMenuPreviewKind::Radial, slot, idx + 4),
                        SteamRowAction::CycleTouchMenuSlot(slot) =>
                            (VirtualMenuPreviewKind::Touch, slot, idx + 20),
                        _ => return None,
                    };
                    (focus == Some(row_key("prim", row)) || focus == Some(row_key("gear", row)))
                        .then_some((kind, Some(slot)))
                })
                .unwrap_or_else(|| {
                    let kind = if [0, 2].into_iter().any(|row| focus == Some(row_key("act", row))) {
                        VirtualMenuPreviewKind::Radial
                    } else if [1, 3].into_iter().any(|row| focus == Some(row_key("act", row))) {
                        VirtualMenuPreviewKind::Touch
                    } else {
                        picker.preview_kind
                    };
                    (kind, None)
                });
            if let Some(identity) = native_identity.as_ref()
                && let Some((kind, menu)) = [requested, requested.other()].into_iter()
                    .find_map(|kind| verified_menu_preview(cfg, Some(identity), kind).map(|menu| (kind, menu)))
                && body_clip.is_positive()
            {
                let height = match kind {
                    VirtualMenuPreviewKind::Radial => 185.0_f32,
                    VirtualMenuPreviewKind::Touch => 140.0_f32,
                };
                let rect = layout.card_rect(y, height.min(body_clip.height() / cs));
                if rect.is_positive() {
                    draw_verified_menu_preview(bp, picker, ui, f, &body_painter, rect, body_clip,
                        row_key("virtual-preview", 0), identity, kind, menu,
                        focused_slot.filter(|_| kind == requested), ready, cs);
                    y += rect.height() + card_gap;
                }
            } else {
                picker.virtual_menu_paint = None;
            }
            for (idx, (_, act)) in row_actions
                .iter()
                .filter(|(s, _)| *s == ControllerBindingSection::ActionSets)
                .enumerate()
            {
                match *act {
                    SteamRowAction::CycleRadialMenuSlot(slot_idx) => {
                        let lbl = format!("R{}", slot_idx + 1);
                        let val = cfg.radial_menu.slots.get(slot_idx).map_or("Unbound", |v| preset_action_label(v));
                        let (prim, gear) = paint_binding_glyph(bp, &mut y, idx + 4, None, &lbl, val, false);
                        if prim || gear {
                            picker.preview_kind = VirtualMenuPreviewKind::Radial;
                            picker.preview_slot = slot_idx;
                            picker.open_config_review(ReviewKind::RadialSlot(slot_idx),ReviewOrigin::Card(tab_idx,if gear{"gear"}else{"prim"},idx+4),bp,f,scope,saved);
                            ui.ctx().request_repaint();
                        }
                    }
                    SteamRowAction::CycleTouchMenuSlot(slot_idx) => {
                        let lbl = format!("T{}", slot_idx + 1);
                        let val = cfg.touch_menu.slots.get(slot_idx).map_or("Unbound", |v| preset_action_label(v));
                        let (prim, gear) = paint_binding_glyph(bp, &mut y, idx + 20, None, &lbl, val, false);
                        if prim || gear {
                            picker.preview_kind = VirtualMenuPreviewKind::Touch;
                            picker.preview_slot = slot_idx;
                            picker.open_config_review(ReviewKind::TouchSlot(slot_idx),ReviewOrigin::Card(tab_idx,if gear{"gear"}else{"prim"},idx+20),bp,f,scope,saved);
                            ui.ctx().request_repaint();
                        }
                    }
                    _ => {}
                }
            }
        }
        Tab::ActionSets => {
            y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Action Sets"));
            let display=display_context(bp,ui,f,scope,saved,picker.native_endpoint.as_ref());
            let action_sets=display.ready();
            if let Some((false,anchor))=picker.action_set_focus_return.take() {
                let proof=anchor.and_then(|anchor| action_sets.and_then(|ctx| ctx.action_set_focus_proof(scope,anchor)));
                let target=proof.map(|proof| ReviewOrigin::EditorActionSetGear(proof).id(scope,epoch))
                    .unwrap_or_else(|| Id::unique(("bp-steam-cfg-rail",scope.owner,id,scope.opened,epoch,tab_idx)));
                picker.config_return=None;
                bp.focus.take_press();
                restore_template_focus(bp,target);
            }
            let action_reason=display.action_set_reason(cfg);
            if f.app.state.playing == Some(scope.game) && action_sets.as_ref()
                .is_some_and(|ctx| ctx.endpoint.is_some() && ctx.selected(cfg).is_some()) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
            if let Some(reason)=action_reason {
                y=cfg_paint::paint_editor_section_heading(&body_painter,&layout,y,reason);
            }
            for (idx, _) in action_sets.as_ref().into_iter().flat_map(|ctx|ctx.sets.iter().enumerate()) {
                let ctx = action_sets.as_ref().expect("iterating real action sets");
                let name = ctx.editor_set_label(cfg, idx);
                let gear = ctx.overview_set_proof(scope, idx).map(ReviewOrigin::EditorActionSetGear);
                let base=layout.card_rect(y,cfg_paint::EDITOR_CARD_H_CSS);
                let plain=ctx.overview_set_label(idx).unwrap_or_else(|| t!("Unknown").into());
                let active=format!("{}: {plain}",t!("Active"));
                let saved_label=format!("{}: {plain}",t!("Saved"));
                let row_h=cfg_paint::actionset_card_height_variants(
                    &body_painter,base,cs,&[&name,&plain,&active,&saved_label]);
                let card=Rect::from_min_size(base.min,vec2(base.width(),row_h));
                let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
                let hit = gear.map(|origin| bp.focus.item(
                    ui, origin.id(scope, epoch), controls.gear_btn, body_clip, Place::Page,
                ));
                let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                if focused { bp.focus.hide_ring(); }
                let state = if focused { State::Focused } else if gear.is_some() {
                    State::Normal
                } else { State::Disabled };
                cfg_paint::paint_actionset_row_card(&body_painter, card, cs, focused, &name, state);
                // Target and captured review both name the exact visible source.
                y += row_h + card_gap;
                if let Some((origin, hit)) = gear.zip(hit)
                    && !bp.focus.moved && editor_hit_ready(ui, f, ready, &hit, controls.gear_btn, body_clip)
                    && picker.open_painted_action_set_review(origin, ctx, bp, f, scope, saved)
                {
                    ui.ctx().request_repaint();
                    return (y - top).max(view.height());
                }
            }
            if let Some(ctx) = action_sets.as_ref()
                && let Some(set) = ctx.selected(cfg).and_then(|i|ctx.sets.get(i)) {
                for (source, input, names) in &set.bindings {
                    let caption = format!("{} / {}: {}", summary_caption(source), summary_caption(input),
                        summary_commands(names.iter().map(|name| summary_caption(name)).collect()));
                    y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, &caption);
                }
            }
            // Management uses the exact private base-set keys from the signed
            // document API. Keep the established Select/Browse controls separate.
            let private_rows = action_sets.and_then(|ctx| private_set_rows(ctx));
            if let Some(message) = picker.private_set_status {
                y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, message);
            }
            let can_manage = private_rows.is_some() && private_set_surface(bp, ui, f, scope);
            let manage_rows = private_rows.as_ref().map(|rows| rows.iter().map(|(key, title)|{
                let label=action_set_editor::base_set_caption(rows,key,title);
                (PrivateSetOperation::Rename(key.clone()),label,true)
            }).collect::<Vec<_>>()).unwrap_or_default();
            let mut author_rows=action_sets.map(|ctx| action_set_editor::rows(ctx)).unwrap_or_default();
            if let Some(row)=action_sets.and_then(|ctx|action_set_editor::copy_row(ctx,cfg)){
                author_rows.insert(0,row);
            }
            if !matches!(&display,DisplayState::Checking) {
                let return_op=picker.private_set_return.clone();
                let resolved=match return_op.as_ref(){
                    Some(PrivateSetOperation::Author(op)) if can_manage=>
                        op.return_target(&author_rows).map(PrivateSetOperation::Author),
                    Some(PrivateSetOperation::Rename(key)) if can_manage=>
                        if manage_rows.iter().filter(|(op,_,enabled)|*enabled&&matches!(op,PrivateSetOperation::Rename(actual) if actual==key)).count()==1{
                            return_op.clone()
                        }else{Some(PrivateSetOperation::Add)},
                    Some(PrivateSetOperation::Add) if can_manage=>return_op.clone(),
                    _=>None,
                };
                if matches!(return_op,Some(PrivateSetOperation::Author(_)|PrivateSetOperation::Rename(_)|PrivateSetOperation::Add)){
                    picker.private_set_return=resolved;
                    if picker.private_set_return.is_none(){
                        picker.private_return_drain=true;
                        bp.focus.take_press();
                        bp.focus.suppress_drawer_pointer();
                        restore_template_focus(bp,Id::unique(("bp-steam-cfg-rail",scope.owner,id,scope.opened,epoch,tab_idx)));
                        ui.ctx().request_repaint();
                    }
                }
            }
            let author_rows=author_rows.into_iter().map(|(op,label,enabled)|(PrivateSetOperation::Author(op),label,enabled));
            let operations = std::iter::once((PrivateSetOperation::Add, t!("Add Action Set").to_owned(),true))
                .chain(manage_rows).chain(author_rows);
            for (i, (op, label, enabled)) in operations.enumerate() {
                if i > 0 && !can_manage { break; }
                let base_card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
                let author_layout = matches!(&op, PrivateSetOperation::Author(_)|PrivateSetOperation::Rename(_))
                    .then(|| action_set_editor::AuthorRow::measure(&body_painter, base_card, cs, &label));
                let card = author_layout.as_ref().map_or(base_card, |row| row.card);
                let controls = cfg_paint::BindingRowControlLayout::compute(card, cs);
                let action_id = match &op{
                    PrivateSetOperation::Author(author)=>
                        Id::unique(("bp-private-author", scope.owner,id,scope.opened,epoch,author.stable_id())),
                    PrivateSetOperation::Rename(key)=>
                        Id::unique(("bp-private-rename-set",scope.owner,id,scope.opened,epoch,key)),
                    _=>row_key("private-set",i),
                };
                if can_manage && enabled && picker.private_set_return.as_ref() == Some(&op) {
                    picker.private_set_return = None;
                    picker.private_return_drain=true;
                    bp.focus.take_press();
                    bp.focus.suppress_drawer_pointer();
                    restore_template_focus(bp, action_id);
                    summary_reveal(bp,controls.inline_action_btn,top,body_clip,cs);
                    ui.ctx().request_repaint();
                }
                let hit = (can_manage&&enabled).then(|| bp.focus.item(ui, action_id, controls.inline_action_btn, body_clip, Place::Page));
                let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                if focused { bp.focus.hide_ring(); }
                let caption = match &op{
                    PrivateSetOperation::Add=>t!("Add Action Set"),
                    PrivateSetOperation::Rename(_)=>t!("Rename Action Set"),
                    PrivateSetOperation::Author(author) if enabled=>author.label(),
                    _=>t!("Unavailable"),
                };
                let state = if !can_manage||!enabled { State::Disabled } else if focused { State::Focused } else { State::Normal };
                if let Some(row) = author_layout {
                    row.paint(&body_painter, cs, focused, caption, state, if focused { f.t.text } else { f.t.text_dim });
                } else {
                    cfg_paint::paint_inline_action_row(&body_painter, card, cs, focused, &label, caption, state);
                }
                y += card.height() + card_gap;
                if let Some(hit) = hit
                    && !bp.focus.moved
                    && editor_hit_ready(ui, f, ready, &hit, controls.inline_action_btn, body_clip)
                    && let Some(ctx) = action_sets
                {
                    picker.open_private_set(bp, ui, f, scope, saved, ctx, op);
                    if picker.view == View::PrivateActionSetEdit { return (y-top).max(view.height()); }
                }
            }
            let returning_startup = picker.private_set_return == Some(PrivateSetOperation::LegacyStartup);
            // The asynchronous display may still be loading the new revision.
            // Preserve the origin until its real row can be registered; a fresh
            // Back after the first return paint may always leave this view.
            if returning_startup && (!matches!(&display, DisplayState::Checking)
                || !private_set_surface(bp, ui, f, scope)) {
                picker.private_set_return = None;
                if !can_manage {
                    restore_template_focus(bp, Id::unique(("bp-steam-cfg-rail", scope.owner, id, scope.opened, epoch, tab_idx)));
                }
            }
            if private_rows.is_some() && let Some(ctx) = action_sets {
                let action_id = row_key("private-startup", 0);
                let title = t!("Legacy startup action set");
                let current = private_startup_label(ctx, ctx.document.custom_legacy_startup_set());
                let caption = format!("{title}: {current}");
                let card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
                // Paint the actual saved value with measured wrapping, not a
                // clipped string or a stand-in for the running set.
                let text_width = (card.width() - 16.0 * cs).max(1.0);
                let text = cfg_paint::summary_text(&body_painter, &caption, text_width, 16.0 * cs, f.t.text);
                let row = Rect::from_min_size(card.min, vec2(card.width(),
                    card.height().max(text.size().y + 16.0 * cs).max(paint::MIN_HIT_TARGET_PX)));
                if returning_startup && can_manage {
                    restore_template_focus(bp, action_id);
                    summary_reveal(bp, row, top, body_clip, cs);
                    ui.ctx().request_repaint();
                }
                let hit = can_manage.then(|| bp.focus.item(ui, action_id, row, body_clip, Place::Page));
                let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                if focused { bp.focus.hide_ring(); }
                let state = if !can_manage { State::Disabled } else if focused { State::Focused } else { State::Normal };
                let ink = cfg_paint::paint_control_plate(&body_painter, row, state, cs);
                let text = cfg_paint::summary_text(&body_painter, &caption, text_width, 16.0 * cs, ink);
                paint::line_galley(&body_painter, row.center(), egui::Align2::CENTER_CENTER, &caption, text, ink);
                y += row.height() + card_gap;
                if let Some(hit) = hit && !bp.focus.moved
                    && editor_hit_ready(ui, f, ready, &hit, row, body_clip)
                {
                    picker.open_private_set(bp, ui, f, scope, saved, ctx, PrivateSetOperation::LegacyStartup);
                    if picker.view == View::PrivateActionSetEdit {
                        *bp.scroller("page") = Default::default();
                        bp.focus.take_press();
                        bp.focus.current = None;
                        bp.focus.moved = true;
                        return (y-top).max(view.height());
                    }
                }
            }
            if !can_manage {
                let reason = if !matches!(saved, BindingChoice::Custom(_)) { t!("Read only") }
                    else if overview_busy(f, id) { t!("Game is busy") }
                    else if private_rows.is_none() { if display.ready().is_some() { t!("Source layout unavailable") } else { display.caption() } }
                    else { t!("Unavailable") };
                y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, reason);
            }
            let (left_btn, right_btn) = layout.actionset_dual_button_rects(y + card_gap);
            let l_hit=action_reason.is_none().then(||bp.focus.item(ui,row_key("dual",0),left_btn,body_clip,Place::Page));
            let r_hit = bp.focus.item(ui, row_key("dual", 1), right_btn, body_clip, Place::Page);
            if l_hit.as_ref().is_some_and(|h|h.focused) || r_hit.focused {
                bp.focus.hide_ring();
            }
            cfg_paint::paint_actionset_dual_buttons(
                &body_painter,
                &layout,
                y + card_gap,
                t!("Select Action Set"),
                if action_reason.is_some(){State::Disabled}else if l_hit.as_ref().is_some_and(|h|h.focused){State::Focused}else{State::Normal},
                t!("Browse Layouts"),
                if r_hit.focused { State::Focused } else { State::Normal },
            );
            y += cfg_paint::CONTROL_H_CSS * cs + card_gap * 2.0;
            if let Some(shown) = display.ready()
                && let Some(hit) = l_hit
                && !bp.focus.moved && editor_hit_ready(ui, f, ready, &hit, left_btn, body_clip)
                && picker.open_painted_action_set_review(
                    ReviewOrigin::Card(tab_idx, "dual", 0), shown, bp, f, scope, saved,
                )
            {
                ui.ctx().request_repaint();
                return (y - top).max(view.height());
            }
            if !bp.focus.moved && editor_hit_ready(ui, f, ready, &r_hit, right_btn, body_clip) {
                picker.open_editor_catalog(scope, catalog_login(f), tab_idx, EditorCatalogButton::ActionSets);
                ui.ctx().request_repaint();
                return (y - top).max(view.height());
            }
        }
    }

    // Local catalog quick-switch row when layouts exist, preserving existing catalog access.
    if !picker.selection.items.is_empty() {
        y += section_gap;
        y = cfg_paint::paint_editor_section_heading(&body_painter, &layout, y, t!("Saved Layouts"));
        let current_lbl = describe_saved(&picker.selection, saved);
        let card = layout.card_rect(y, cfg_paint::EDITOR_CARD_H_CSS);
        let button = cfg_paint::BindingRowControlLayout::compute(card, cs).inline_action_btn;
        if paint_inline_btn(bp, &mut y, 90, &current_lbl, t!("Browse Layouts")) && !bp.focus.moved
            && f.view.intersect(body_clip).contains_rect(button)
        {
            picker.open_editor_catalog(scope, catalog_login(f), tab_idx, EditorCatalogButton::SavedLayouts);
            ui.ctx().request_repaint();
        }
    }

    // Do not consult title/device labels or a guessed active section. Only
    // the real completed editor render and fully visible current focus.
    if crate::bigpicture::qa_state::native_visit_enabled() && ready
        && picker.view == View::Browse && picker.epoch == epoch
        && let Some(focus) = bp.focus.reader_visible_focus(ui.ctx())
        && let Some((rect, Place::Page)) = bp.focus.focused()
        && let Some(section) = crate::bigpicture::qa_state::EditorSection::from_index(tab_idx)
        && shell.view.intersect(ui.clip_rect()).contains_rect(shell.rail_tab_rect(active_tab))
    {
        let focus_tab = focused_rail_tab.filter(|&tab| {
            let Some(idx) = Tab::ALL.iter().position(|&v| v == tab) else { return false };
            focus == Id::unique(("bp-steam-cfg-rail", scope.owner, id, scope.opened, epoch, idx))
                && shell.rail_tab_rect(tab) == rect
                && shell.view.intersect(ui.clip_rect()).contains_rect(rect)
        });
        let focused_section = focus_tab.and_then(|tab| Tab::ALL.iter().position(|&v| v == tab))
            .and_then(crate::bigpicture::qa_state::EditorSection::from_index);
        if focused_section.is_some() || (focus_tab.is_none() && body_clip.contains_rect(rect)) {
            crate::bigpicture::qa_state::record_native_visit(bp, f.app, ui, focus, Some(epoch),
                crate::bigpicture::qa_state::NativeVisit::ControllerEditor {
                    section, section_index: tab_idx, section_count: Tab::ALL.len(), focused_section,
                });
        }
    }
    let trailing = layout.content_bottom_pad().max(cfg_paint::FOOTER_HEIGHT_CSS * cs);
    (y - top + trailing).max(view.height())
}

/// Search is view-local and only narrows already admitted, displayed layouts.
/// Neither editing nor committing a term loads a new catalog or writes a layout.
#[derive(Default)]
struct CatalogSearch {
    query: String,
    draft: String,
    keyboard: Option<crate::bigpicture::osk::OskState>,
    restore: bool,
    revision: u64,
}

fn clean_catalog_query(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(96).collect::<String>().trim().to_owned()
}

fn catalog_matches(query: &str, labels: &[&str]) -> bool {
    // An empty (or all-whitespace) query already matches every row. Avoid
    // allocating/lowercasing the entire catalog just to accept all entries.
    if query.split_whitespace().next().is_none() { return true; }
    let fields: Vec<String> = labels.iter().map(|label| label.to_lowercase()).collect();
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        fields.iter().any(|field| field.contains(&word))
    })
}

fn personal_catalog_matches(query: &str) -> bool {
    catalog_matches(query, &[t!("Saved Layouts"), t!("Local Layouts"), t!("Saved")])
}

impl CatalogSearch {
    fn editing(&self) -> bool { self.keyboard.is_some() }

    fn begin(&mut self, target: Id) {
        self.draft = self.query.clone();
        let mut keyboard = crate::bigpicture::osk::OskState::game_draft();
        keyboard.sync_target(target, &self.draft);
        keyboard.reset_focus();
        self.keyboard = Some(keyboard);
    }

    fn finish(&mut self, commit: bool) {
        if self.keyboard.take().is_some() && commit {
            self.set_query(clean_catalog_query(&self.draft));
        }
        self.draft.clear();
    }

    fn set_query(&mut self, query: String) {
        if self.query != query {
            self.query = query;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_steam_choose_config(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    picker: &mut Picker,
    scope: Visit,
    id: AppId,
    top: f32,
    ready: bool,
    saved: &BindingChoice,
    evidence: &ChooserEvidence,
) -> f32 {
    let restored = picker.take_catalog_return_for_render(scope, catalog_login(f));
    let template_restored = picker.return_template_opener.take().filter(|opener|
        opener.current(scope, catalog_login(f)) && picker.return_template == Some(opener.template));
    let personal_restored = picker.return_personal_catalog.take().filter(|opener|
        opener.current(scope, catalog_login(f), picker.catalog_search.revision));
    let (restored_row, catalog_scroll) = restored.as_ref()
        .map_or((None, 0.0), |opener| opener.return_position_filtered(&picker.selection.items,&picker.catalog_search.query,evidence));
    // A removed, ambiguous or replaced record returns to the tab header,
    // not to the scroll position and focus of a different row.
    let restore_scroll = restored.as_ref().map(|opener| (opener.tab, catalog_scroll))
        .or_else(|| template_restored.as_ref().map(|opener| (0, if community_browse::template_matches(&picker.catalog_search.query,opener.template) {opener.scroll} else {0.0})))
        .or_else(|| personal_restored.as_ref().map(|opener| {
            let available = match &opener.target {
                PersonalReturnTarget::Catalog(item) => community_browse::catalog_visible_row(
                    &picker.selection.items,item,opener.tab,&picker.catalog_search.query,evidence).is_some(),
                PersonalReturnTarget::Template(tpl) => community_browse::template_matches(&picker.catalog_search.query,*tpl),
                PersonalReturnTarget::Personal => community_browse::personal_entry_matches(&picker.catalog_search.query),
            };
            (opener.tab,if available {opener.scroll} else {0.0})
        }));
    let top = if let Some((tab, position)) = restore_scroll {
        picker.choose_tab = tab;
        let scroll = bp.scroller("page");
        let restored_top = top + scroll.pos - position;
        // Cancel any preview inertia; this is the position of the captured chooser.
        *scroll = Default::default();
        scroll.pos = position;
        scroll.target = position;
        ui.ctx().request_repaint();
        restored_top
    } else {
        top
    };
    let cs = calibrated_controller_scale(bp, ui, f);
    let view = Rect::from_min_size(pos2(f.view.left(), top), f.view.size());
    // Content geometry moves with the page scroll. Actual viewport and
    // fixed footer do not; no card can paint or activate underneath it.
    let body_view = Rect::from_min_max(f.view.min,pos2(f.view.right(),
        (f.view.bottom()-cfg_paint::FOOTER_HEIGHT_CSS*cs).max(f.view.top())));
    let hit_clip = body_view.intersect(ui.clip_rect());
    let family = bp.active_glyph_family(bp.pads > 0);
    let tabs = [t!("Templates"), t!("Local Layouts"), t!("Current"), t!("Community")];
    let editing = picker.catalog_search.editing();
    let ready = ready && !editing && restored.is_none() && template_restored.is_none()
        && personal_restored.is_none();
    let return_template = picker.return_template.take();
    // Ignore bumper or release edges belonging to the retired preview.
    if restored.is_none() && personal_restored.is_none() {
        if return_template.is_some() {
            picker.choose_tab = 0;
        } else if ready && f.lb {
            picker.choose_tab = picker.choose_tab.saturating_sub(1);
            ui.ctx().request_repaint();
        } else if ready && f.rb {
            picker.choose_tab = (picker.choose_tab + 1).min(tabs.len() - 1);
            ui.ctx().request_repaint();
        }
    }
    let active_tab = picker.choose_tab.min(tabs.len() - 1);
    if active_tab != 3 || picker.live_community.as_ref().is_some_and(|live| !live.current(f, scope)) {
        picker.live_community = None;
    }
    let remote_page = picker.live_community.as_ref().and_then(|live| live.snapshot(f, scope));

    // Probe layout for interactive focus hit rects.
    let probe = cfg_paint::paint_choose_config_pill_bar(
        &ui.painter().with_clip_rect(Rect::NOTHING),
        view,
        cs,
        &tabs,
        active_tab,
        None,
        family,
    );
    let mut focused_tab = None;
    if restored.is_some() || template_restored.is_some() || personal_restored.is_some() {
        // If the exact card is absent or no longer matches the filter, return
        // to its tab, never to a similarly titled layout.
        restore_template_focus(bp, Id::unique(("bp-steam-choose-tab", scope.owner, id, picker.epoch, active_tab)));
    }
    for (idx, &rect) in probe.pill_rects.iter().enumerate() {
        let tab_id = Id::unique(("bp-steam-choose-tab", scope.owner, id, picker.epoch, idx));
        if editing { continue; }
        let hit = bp.focus.item(ui, tab_id, rect, hit_clip, Place::Page);
        if hit.focused {
            focused_tab = Some(idx);
            bp.focus.hide_ring();
        }
        if ready && !bp.focus.moved && hit.activated && hit_clip.contains_rect(rect) {
            picker.choose_tab = idx;
            ui.ctx().request_repaint();
        }
    }

    // The field and Clear occupy the right half of the existing title bar;
    // the chooser's row positions and scrolling geometry stay unchanged.
    let field_id = Id::unique(("bp-steam-choose-search", scope.owner, id, scope.opened, picker.epoch));
    let clear_id = field_id.with("clear");
    if std::mem::take(&mut picker.catalog_search.restore) {
        restore_template_focus(bp, field_id);
    }
    let right = probe.header.right() - 12.0 * cs;
    let field_left = (right - 320.0 * cs).max(probe.header.center().x);
    let clear_w = (72.0 * cs).min((right - field_left) * 0.3);
    let field = Rect::from_min_max(pos2(field_left, probe.header.top() + 2.0 * cs),
        pos2(right - clear_w - 6.0 * cs, probe.header.bottom() - 2.0 * cs));
    let clear = Rect::from_min_max(pos2(field.right() + 6.0 * cs, field.top()),
        pos2(right, field.bottom()));
    let mut field_focused = editing;
    let mut clear_focused = false;
    let mut search_transition = false;
    if !editing {
        let hit = bp.focus.item(ui, field_id, field, hit_clip, Place::Page);
        field_focused = hit.focused;
        if ready && !bp.focus.moved && hit.activated && hit_clip.contains_rect(field) {
            picker.catalog_search.begin(field_id);
            search_transition = true;
        }
        if !picker.catalog_search.query.is_empty() {
            let hit = bp.focus.item(ui, clear_id, clear, hit_clip, Place::Page);
            clear_focused = hit.focused;
            if ready && !search_transition && !bp.focus.moved && hit.activated && hit_clip.contains_rect(clear) {
                picker.catalog_search.set_query(String::new());
                restore_template_focus(bp, field_id);
                search_transition = true;
            }
        }
        if field_focused || clear_focused { bp.focus.hide_ring(); }
    }
    if search_transition { ui.ctx().request_repaint(); }
    let can_activate = ready && !bp.focus.moved && !search_transition && picker.choose_tab == active_tab;
    let query = picker.catalog_search.query.as_str();
    let revision = picker.catalog_search.revision;
    let card_gap = cfg_paint::EDITOR_CARD_GAP_CSS * cs;
    let mut y = probe.body_y;
    let mut cards: Vec<(String, String, Option<String>, bool, bool)> = Vec::new();
    let mut activated_tpl: Option<ControllerTemplateId> = None;
    let mut activated_catalog: Option<Item> = None;
    let mut activated_personal = false;
    let mut query_remote = None;
    let mut selectable_card_focus = false;
    let mut matching_layout_rows = 0usize;

    if active_tab == 0 {
        for (idx, tpl_id) in ControllerTemplateId::ALL.into_iter().enumerate() {
            let name = i18n::tr(tpl_id.name_en());
            let description = i18n::tr(tpl_id.template().description_en);
            let badge = if evidence.snapshots.contains(&tpl_id) { format!("{} · {}", t!("Saved"), t!("Read-only")) }
                else if !snapshot_template_supported(tpl_id) { t!("Unavailable").to_owned() } else { t!("Read-only").to_owned() };
            if !community_browse::template_matches(query,tpl_id) { continue; }
            let author = Some(badge.as_str());
            let rect = cfg_paint::choose_config_card_rect(ui.painter(),&probe,y,name,description,author);
            let cid = Id::unique(("bp-steam-choose-tpl", scope.owner, id, picker.epoch, revision, idx));
            if return_template == Some(tpl_id) || personal_restored.as_ref().is_some_and(|opener|
                opener.target == PersonalReturnTarget::Template(tpl_id)) {
                restore_template_focus(bp, cid);
                let scroll = bp.scroller("page");
                if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, rect, hit_clip) {
                    scroll.reveal(start, end, hit_clip.height(), 4.0 * cs);
                    ui.ctx().request_repaint();
                }
            }
            let focused = if editing || search_transition { false } else {
                let hit = bp.focus.item(ui, cid, rect, hit_clip, Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                    selectable_card_focus |= hit_clip.contains_rect(rect);
                }
                if can_activate && !bp.focus.moved && hit.activated && hit_clip.contains_rect(rect) {
                    activated_tpl = Some(tpl_id);
                }
                hit.focused
            };
            // A saved descriptive snapshot is not the selected mapping.
            // The existing author/meta line displays the truthful local badge.
            cards.push((name.to_owned(), description.to_owned(),
                author.map(str::to_owned), false, focused));
            y = rect.bottom()+card_gap;
        }
    }
    if matches!(active_tab, 0 | 1 | 3) {
        if active_tab == 3 {
            use crate::builtin::settings::NativeCommunityStatus as Status;
            let online = f.app.state.online() && f.app.state.launch_epoch != 0;
            let (status, first) = community_browse::live_query_state(
                remote_page.as_ref(),
                picker.live_community.as_ref().and_then(|live| live.failed_request),
            );
            let can_query = online && status != Status::Loading;
            let first_label = if status == Status::Failed { t!("Retry") } else { t!("Refresh") };
            let status_note = if !online {
                if f.app.state.online() { t!("Unavailable") } else { t!("Sign in and go online to browse Community Layouts.") }
            }
                else { match status {
                    Status::Idle => t!("Community Layouts"),
                    Status::Loading => t!("Loading…"),
                    Status::Failed => t!("Failed"),
                    Status::Ready => if remote_page.as_ref().is_some_and(|p| p.rows.is_empty() && !p.more) {
                        t!("No community controller layouts found for this game yet.")
                    } else { t!("Community Layouts") },
                }};
            // First/refresh/retry and next are real explicit actions, not
            // an automatic request on every tab paint or an import operation.
            let info = if can_query { first_label } else { status_note };
            let rr = cfg_paint::choose_config_card_rect(ui.painter(), &probe, y, info, status_note, None);
            let qid = Id::unique(("bp-community-query", scope.owner, id, picker.epoch));
            let focused = if can_query && !editing && !search_transition {
                let hit = bp.focus.item(ui, qid, rr, hit_clip, Place::Page);
                if hit.focused { bp.focus.hide_ring(); selectable_card_focus |= hit_clip.contains_rect(rr); }
                if can_activate && hit.activated && hit_clip.contains_rect(rr) { query_remote = Some(first); }
                hit.focused
            } else { false };
            cards.push((info.to_owned(), status_note.to_owned(), None, false, focused));
            y = rr.bottom() + card_gap;
            if let Some(page) = &remote_page {
                for row in page.rows.iter() {
                    // Service metadata is not a verified VDF or a cache entry.
                    // Render its stated title/type/description only, no Apply.
                    let title = if row.title.is_empty() { format!("{} #{}", t!("Community"), row.id) }
                        else { summary_caption(&row.title) };
                    let label = format!("{} · {} · {}", t!("Read-only"), t!("Source layout unavailable"), summary_caption(&row.controller_type));
                    let note = if row.description.is_empty() { label }
                        else { format!("{} · {}", label, summary_caption(&row.description)) };
                    if !catalog_matches(query, &[&title, &note]) { continue; }
                    matching_layout_rows += 1;
                    let rr = cfg_paint::choose_config_card_rect(ui.painter(), &probe, y, &title, &note, None);
                    // Focus to reveal long metadata, but never treat A here as
                    // a valid preview or a download when no body is proven.
                    let rid = Id::unique(("bp-community-metadata", scope.owner, id, picker.epoch, row.id));
                    let focused = if !editing && !search_transition {
                        let hit = bp.focus.item(ui, rid, rr, hit_clip, Place::Page);
                        if hit.focused { bp.focus.hide_ring(); }
                        hit.focused
                    } else { false };
                    cards.push((title,note,None,false,focused));
                    y = rr.bottom() + card_gap;
                }
                if page.more && status != Status::Loading && status != Status::Failed {
                    let label = t!("Load more");
                    let rr = cfg_paint::choose_config_card_rect(ui.painter(), &probe, y, label, "", None);
                    let rid = Id::unique(("bp-community-next", scope.owner, id, picker.epoch));
                    let focused = if can_query && !editing && !search_transition {
                        let hit = bp.focus.item(ui, rid, rr, hit_clip, Place::Page);
                        if hit.focused { bp.focus.hide_ring(); selectable_card_focus |= hit_clip.contains_rect(rr); }
                        if can_activate && hit.activated && hit_clip.contains_rect(rr) { query_remote = Some(false); }
                        hit.focused
                    } else { false };
                    cards.push((label.to_owned(),String::new(),None,false,focused));
                    y = rr.bottom() + card_gap;
                }
            }
            let cache_note = match picker.community_state {
                game_input::CommunityCache::NotLoaded => Some(t!("Community cache not loaded.")),
                game_input::CommunityCache::Denied => Some(t!("No permission to read the community cache.")),
                game_input::CommunityCache::Unavailable => Some(t!("Community cache unreadable or invalid.")),
                game_input::CommunityCache::Empty => Some(t!("No cached community layouts for this game.")),
                game_input::CommunityCache::Present => None,
            };
            if let Some(note) = cache_note {
                let label = t!("Cached community layout (read-only)");
                let rr = cfg_paint::choose_config_card_rect(ui.painter(), &probe, y, label, note, None);
                cards.push((label.to_owned(),note.to_owned(),None,false,false));
                y = rr.bottom()+card_gap;
            }
        }
        // Keep the newer visible Saved Layouts card and use the same
        // predicate on paint and preview Back; the old Templates label is
        // no longer evidence that this Personal entry matches.
        if active_tab == 1 && community_browse::personal_entry_matches(query) {
            let label = t!("Saved Layouts").to_owned();
            let value = t!("Local Layouts");
            let rect = cfg_paint::choose_config_card_rect(ui.painter(),&probe,y,&label,value,None);
            let cid = Id::unique(("bp-personal-layouts", scope.owner, id, picker.epoch, revision));
            if personal_restored.as_ref().is_some_and(|opener| opener.target == PersonalReturnTarget::Personal) {
                restore_template_focus(bp, cid);
                let scroll = bp.scroller("page");
                if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, rect, hit_clip) {
                    scroll.reveal(start, end, hit_clip.height(), 4.0 * cs);
                    ui.ctx().request_repaint();
                }
            }
            let focused = if editing || search_transition { false } else {
                let hit = bp.focus.item(ui, cid, rect, hit_clip, Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                    selectable_card_focus |= hit_clip.contains_rect(rect);
                }
                activated_personal = personal_action_ready(ui,f,
                    can_activate && !bp.focus.moved && hit_clip.contains_rect(rect),&hit,rect);
                hit.focused
            };
            cards.push((label,value.to_owned(),None,false,focused));
            y = rect.bottom()+card_gap;
        }
        for (idx, item) in picker.selection.items.iter().enumerate().filter(|(_, item)|
            community_browse::catalog_tab(&item.choice) == active_tab) {
            let (label,value,is_saved,selectable) = community_browse::catalog_row_presentation(
                &picker.selection.items,idx,active_tab,evidence);
            if !catalog_matches(query, &[&label, &value]) { continue; }
            matching_layout_rows += 1;
            let rect = cfg_paint::choose_config_card_rect(ui.painter(),&probe,y,&label,&value,None);
            let cid = Id::unique(("bp-steam-choose-cat", scope.owner, id, picker.epoch, revision,
                active_tab, community_browse::choice_key(&item.choice)));
            if (restored_row == Some(idx)
                || personal_restored.as_ref().is_some_and(|opener|
                    opener.target == PersonalReturnTarget::Catalog(item.clone())))
                && selectable
            {
                restore_template_focus(bp, cid);
                let scroll = bp.scroller("page");
                if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, rect, hit_clip) {
                    scroll.reveal(start, end, hit_clip.height(), 4.0 * cs);
                    ui.ctx().request_repaint();
                }
            }
            let focused = if !selectable || editing || search_transition { false } else {
                let hit = bp.focus.item(ui, cid, rect, hit_clip, Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                    selectable_card_focus |= hit_clip.contains_rect(rect);
                }
                if can_activate && !bp.focus.moved && hit.activated && hit_clip.contains_rect(rect) {
                    activated_catalog = Some(item.clone());
                }
                hit.focused
            };
            cards.push((label,value,None,is_saved,focused));
            y = rect.bottom()+card_gap;
        }
        // Refresh/status/cache rows are not matching layouts.
        if active_tab == 3 && community_browse::catalog_empty_query_notice(query,matching_layout_rows) {
            let label = t!("No matching layouts.");
            let rect = cfg_paint::choose_config_card_rect(ui.painter(),&probe,y,label,"",None);
            cards.push((label.to_owned(),String::new(),None,false,false));
            y = rect.bottom()+card_gap;
        }
    } else {
        // Current is a description, not a selectable layout.
        let selected = community_browse::current_catalog_index(
            &picker.selection.items, saved, evidence).is_some();
        let current_lbl = if selected { describe_saved(&picker.selection, saved) }
            else { t!("Current selection unavailable").to_owned() };
        if catalog_matches(query, &[&current_lbl, t!("Current")]) {
            let status = if selected { t!("Saved layout. Runtime bindings not verified.") }
                else { t!("Source layout unavailable") };
            let rect = cfg_paint::choose_config_card_rect(ui.painter(),&probe,y,&current_lbl,status,None);
            cards.push((current_lbl,status.to_owned(),None,selected,false));
            y = rect.bottom()+card_gap;
        }
    }

    let card_refs: Vec<cfg_paint::ChooseConfigCard<'_>> = cards
        .iter()
        .map(|(title, sub, author, selected, focused)| cfg_paint::ChooseConfigCard {
            title: title.as_str(),
            subtitle: sub.as_str(),
            author: author.as_deref(),
            selected: *selected,
            focused: *focused,
        })
        .collect();
    let empty_message = if active_tab == 3 {
        match picker.community_state {
            game_input::CommunityCache::NotLoaded => t!("Community cache not loaded."),
            game_input::CommunityCache::Denied => t!("No permission to read the community cache."),
            game_input::CommunityCache::Unavailable => t!("Community cache unreadable or invalid."),
            _ if !query.is_empty() => t!("No matching layouts."),
            _ => t!("No cached community layouts for this game."),
        }
    } else if !query.is_empty() { t!("No matching layouts.") }
    else { t!("No saved layouts available.") };
    if cards.is_empty() {
        y += cfg_paint::choose_config_empty_height(ui.painter(),&probe,empty_message);
    }
    cfg_paint::paint_choose_config_page_in_view(
        ui.painter(),
        view,
        body_view,
        cs,
        t!("Choose Layout"),
        &tabs,
        active_tab,
        focused_tab,
        family,
        tabs[active_tab],
        &card_refs,
        empty_message,
    );
    // Overlay the local search control after the chooser backdrop/rows.
    let p = ui.painter().with_clip_rect(hit_clip);
    use crate::bigpicture::steam_skin::SpPalette;
    p.rect_filled(field, paint::radius(4.0 * cs), if field_focused {
        SpPalette::FOCUS_BG
    } else { cfg_paint::CARD_IDLE_BG });
    let shown = if picker.catalog_search.editing() {
        picker.catalog_search.draft.as_str()
    } else { picker.catalog_search.query.as_str() };
    let text = if shown.is_empty() { t!("Search layouts").to_owned() }
        else { format!("{}: {}", t!("Search"), shown) };
    paint::line(&p, pos2(field.left() + 8.0 * cs, field.center().y), egui::Align2::LEFT_CENTER,
        &text, w::font(13.0 * cs), if field_focused { SpPalette::FOCUS_INK }
        else { SpPalette::HIGH_EMPHASIS }, (field.width() - 16.0 * cs).max(1.0));
    if !picker.catalog_search.query.is_empty() && !picker.catalog_search.editing() {
        p.rect_filled(clear, paint::radius(4.0 * cs), if clear_focused {
            SpPalette::FOCUS_BG
        } else { cfg_paint::CARD_IDLE_BG });
        paint::line(&p, clear.center(), egui::Align2::CENTER_CENTER, t!("Clear"), w::font(13.0 * cs),
            if clear_focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS }, clear.width().max(1.0));
    }
    let hints = [(SteamGlyph::FaceConfirm, t!("Select")), (SteamGlyph::FaceBack, t!("Back"))];
    let can_select = ready && !editing && !search_transition && picker.choose_tab == active_tab && ((field_focused && hit_clip.contains_rect(field))
        || (clear_focused && hit_clip.contains_rect(clear))
        || focused_tab.is_some_and(|idx| hit_clip.contains_rect(probe.pill_rects[idx]))
        || selectable_card_focus);
    cfg_paint::paint_controller_footer_bar(
        ui.painter(),
        f.view,
        cs,
        family,
        t!("Menu"),
        if can_select { &hints[..] } else { &hints[1..] },
    );

    if editing {
        // Existing global B route calls Picker::back before rendering. Own the
        // remaining pad presses locally, with zero underlying card activation.
        use crate::bigpicture::osk;
        if let Some(mut keyboard) = picker.catalog_search.keyboard.take() {
            keyboard.field_rect = Some(field);
            osk::edit_template_search_physical(&mut keyboard, &mut picker.catalog_search.draft,
                ui.ctx(), i18n::language() == i18n::Lang::SimplifiedChinese);
            if picker.catalog_search.draft.chars().count() > 96 {
                picker.catalog_search.draft = picker.catalog_search.draft.chars().take(96).collect();
                keyboard.sync_target(field_id, &picker.catalog_search.draft);
            }
            let input = osk::OskInput { dir: bp.focus.last_dir, confirm: bp.focus.take_press(),
                x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default() };
            let actions = osk::draw_overlay(&mut keyboard, ui, &f.t, cs,
                ui.ctx().content_rect(), f.now, t!("Search"), input);
            let mut finish = None;
            for action in actions {
                let out = osk::apply_overlay_action(&mut keyboard, &mut picker.catalog_search.draft,
                    action, Some(96), false);
                if out.hide { finish = Some(false); break; }
                if out.submitted { finish = Some(true); break; }
            }
            picker.catalog_search.keyboard = Some(keyboard);
            if let Some(commit) = finish {
                picker.catalog_search.finish(commit);
                restore_template_focus(bp, field_id);
                picker.displayed = None;
                ui.ctx().request_repaint();
            }
        }
    } else if let Some(first) = query_remote {
        if picker.choose_tab == 3 && active_tab == 3 && !bp.focus.moved && ready {
            if picker.live_community.is_none() { picker.live_community = Some(community_browse::LiveBrowse::new(f, scope)); }
            if let Some(live) = &mut picker.live_community {
                let _ = live.request(f, scope, first);
            }
            picker.displayed = None;
            ui.ctx().request_repaint();
        }
    } else if activated_personal {
        picker.personal_catalog_opener = Some(PersonalCatalogOpener { target: PersonalReturnTarget::Personal, visit: scope,
            login: catalog_login(f), tab: active_tab, search_revision: revision,
            scroll: bp.scroller("page").pos.max(0.0) });
        picker.switch(View::PersonalTemplates);
        ui.ctx().request_repaint();
    } else if let Some(tpl_id) = activated_tpl {
        let scroll = bp.scroller("page").pos.max(0.0);
        picker.switch(View::TemplatePreview(tpl_id));
        picker.template_opener = Some(TemplateOpener { template: tpl_id, visit: scope, login: catalog_login(f), scroll });
        ui.ctx().request_repaint();
    } else if let Some(selected) = activated_catalog {
        picker.return_from_undo = false;
        if community_browse::catalog_visible_row(&picker.selection.items,&selected,active_tab,
            &picker.catalog_search.query,evidence).is_some_and(|index| picker.selection.select(index)) {
            picker.catalog_opener = picker.selection.preview.as_ref().map(|item| CatalogOpener {
                item: item.clone(),
                visit: scope,
                login: catalog_login(f),
                tab: active_tab,
                scroll: bp.scroller("page").pos.max(0.0),
            });
            if active_tab == 3 {
                // This tab has no save/apply/import/download controls; resolve the selected
                // managed record for this exact account and game, never the Workshop network.
                // Retire the previous layout/action-set selection before assigning
                // the exact chosen cached source. Metadata-only rows stay inert.
                picker.summary_set = 0;
                picker.document = picker.selection.preview.as_ref().and_then(|it|
                    client::binding_document(&it.choice, &f.app.local.steam_root, model::account_id(scope.owner), id)
                        .filter(|d| it.matches_header(d.title(), d.mappings().str("controller_type"))))
                    .map(Preview::new);
                picker.capture_community_review(scope, f);
                picker.preview_origin = picker.selection.preview.as_ref().map(|item| CatalogPreviewOrigin {
                    visit: scope, login: catalog_login(f), item: item.clone(),
                });
                picker.cached_source_checked = Some(std::time::Instant::now());
                picker.switch(View::CachedCommunity);
            } else {
                picker.preview(ui, f, scope);
            }
        }
    }
    if remote_page.as_ref().is_some_and(|p| p.status == crate::builtin::settings::NativeCommunityStatus::Loading) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    (y - top + cfg_paint::FOOTER_HEIGHT_CSS * cs + 16.0 * cs).max(view.height())
}

fn summary_commands(labels: Vec<String>) -> String {
    if labels.is_empty() { return t!("Unknown").to_owned(); }
    // Keep the source order and the complete action text in the wrapped callout.
    if labels.len()>1 { format!("{} · {}",labels.len(),labels.join(" / ")) } else { labels[0].clone() }
}
type SummaryRowData = (String, cfg_paint::ConfiguratorIcon, Option<cfg_paint::ConfiguratorIcon>, bool);

fn summary_action_label(action: &str) -> String {
    if action.eq_ignore_ascii_case("Unassigned") {
        t!("Unbound").to_owned()
    } else {
        summary_caption(action)
    }
}

fn summary_legacy_outputs(outputs: &[client::Output]) -> String {
    summary_commands(outputs.iter().map(|out| match out {
        client::Output::Unassigned => t!("Unbound").to_owned(),
        client::Output::Pad(c) => c.name().to_owned(),
        client::Output::Native(_, a) => summary_caption(a),
        other => summary_caption(&other.display_label()),
    }).collect())
}

fn summary_parent_set<'a>(
    doc: &'a Preview,
    set: &client::ActionSetSummary,
) -> Option<&'a client::ActionSetSummary> {
    if !set.is_layer || !doc.action_sets.iter().any(|s| s.is_layer && s.name == set.name) {
        return None;
    }
    let parent_name = doc.document.editable_action_layers().ok()
        .and_then(|rows| rows.into_iter().find(|(key, _, _)| key == &set.name).map(|(_, _, p)| p));
    if let Some(name) = parent_name {
        return doc.action_sets.iter().find(|s| !s.is_layer && s.name == name);
    }
    doc.action_sets.iter().find(|s| !s.is_layer)
}

fn summary_legacy_for_set(
    doc: &Preview,
    set: &client::ActionSetSummary,
) -> Option<BTreeMap<client::Control, Vec<client::Output>>> {
    if !set.is_layer {
        return doc.document.legacy_map_for_set(Some(&set.name), &[]).map(|m| m.0);
    }
    if !doc.action_sets.iter().any(|s| s.is_layer && s.name == set.name) {
        return None;
    }
    let parent = doc.document.editable_action_layers().ok()
        .and_then(|rows| rows.into_iter().find(|(key, _, _)| key == &set.name).map(|(_, _, p)| p));
    doc.document.legacy_map_for_set(parent.as_deref(), &[set.name.as_str()]).map(|m| m.0)
}

fn effective_trackpad_set<'a>(
    doc: Option<&'a Preview>,
    set: Option<&'a client::ActionSetSummary>,
    left: bool,
) -> Option<&'a client::ActionSetSummary> {
    let source = if left { "left_trackpad" } else { "right_trackpad" };
    let has_source = |s: &client::ActionSetSummary| {
        s.bindings.iter().any(|(group, _, _)| group.eq_ignore_ascii_case(source))
    };
    match set {
        Some(s) if has_source(s) => Some(s),
        Some(s) if s.is_layer => doc
            .and_then(|d| summary_parent_set(d, s))
            .filter(|p| has_source(p))
            .or(Some(s)),
        Some(s) => Some(s),
        None => doc.and_then(|d| d.action_sets.iter().find(|s| !s.is_layer && has_source(s))),
    }
}

fn summary_trackpad(set: Option<&client::ActionSetSummary>, left: bool) -> (String, Vec<SummaryRowData>) {
    use cfg_paint::ConfiguratorIcon as I;
    let source = if left { "left_trackpad" } else { "right_trackpad" };
    let mut notes = Vec::new();
    let mut rows = Vec::new();
    for (_, input, actions) in set.into_iter().flat_map(|set| &set.bindings)
        .filter(|(group, _, _)| group.eq_ignore_ascii_case(source))
    {
        let label = summary_commands(actions.iter().map(|action| summary_action_label(action)).collect());
        let icon = match input.to_ascii_lowercase().as_str() {
            "click" => if left { I::TrackpadClickLeft } else { I::TrackpadClickRight },
            "touch" => if left { I::TrackpadTouchLeft } else { I::TrackpadTouchRight },
            "dpad_north" => I::TrackpadUp(left),
            "dpad_south" => I::TrackpadDown(left),
            "dpad_west" => I::TrackpadLeft(left),
            "dpad_east" => I::TrackpadRight(left),
            _ => {
                notes.push(if input.is_empty() { label } else { format!("{}: {label}", summary_caption(input)) });
                continue;
            }
        };
        rows.push((label, icon, None, false));
    }
    if notes.is_empty() && rows.is_empty() {
        notes.push(t!("Unknown").to_owned());
    }
    (notes.join(" / "), rows)
}

fn summary_control_in_bindings(set: &client::ActionSetSummary, c: client::Control) -> Vec<String> {
    let (source, input) = c.steam();
    set.bindings.iter().filter(|(group, field, _)|
        group.eq_ignore_ascii_case(source) && (field.eq_ignore_ascii_case(input)
            || (input.is_empty() && c.vector() && matches!(field.as_str(), "joystick_move" | "mouse_joystick" | "absolute_mouse" | "relative_mouse"))))
        .flat_map(|(_, _, actions)| actions.iter().map(|a| summary_action_label(a))).collect()
}

fn summary_control_with_legacy(
    doc: Option<&Preview>,
    set: Option<&client::ActionSetSummary>,
    set_legacy: Option<&BTreeMap<client::Control, Vec<client::Output>>>,
    c: client::Control,
) -> String {
    if let Some(set) = set {
        let actions = summary_control_in_bindings(set, c);
        if !actions.is_empty() {
            return summary_commands(actions);
        }
        if let Some(outputs) = set_legacy.and_then(|m| m.get(&c)) {
            return summary_legacy_outputs(outputs);
        }
        let (source, _) = c.steam();
        if set.is_layer
            && !set.bindings.iter().any(|(group, _, _)| group.eq_ignore_ascii_case(source))
            && let Some(parent) = doc.and_then(|d| summary_parent_set(d, set))
        {
            let inherited = summary_control_in_bindings(parent, c);
            if !inherited.is_empty() {
                return summary_commands(inherited);
            }
        }
        return t!("Unknown").to_owned();
    }
    let Some(outputs) = doc.and_then(|d| d.legacy.get(&c)) else { return t!("Unknown").to_owned(); };
    summary_legacy_outputs(outputs)
}

fn summary_control(doc: Option<&Preview>, set: Option<&client::ActionSetSummary>, c: client::Control) -> String {
    let set_legacy = doc.zip(set).and_then(|(d, s)| summary_legacy_for_set(d, s));
    summary_control_with_legacy(doc, set, set_legacy.as_ref(), c)
}
fn summary_device(kind: Option<&str>, observed: paint::GlyphFamily) -> (cfg_paint::SummaryDeviceKind,paint::GlyphFamily,bool) {
    use cfg_paint::SummaryDeviceKind as D;
    use paint::GlyphFamily as F;
    match kind {
        Some("controller_steamdeck"|"controller_neptune") => (D::SteamDeck,F::SteamDeck,false),
        Some("controller_xbox360"|"controller_xboxone") => (D::Xbox,F::Xbox,false),
        Some("controller_ps4"|"controller_ps5") => (D::Xbox,F::PlayStation,true),
        Some("controller_switch_pro") => (D::Xbox,F::Nintendo,true),
        _ => (if observed == F::SteamDeck {D::SteamDeck} else {D::Xbox},observed,true),
    }
}
fn summary_rows(data: &[SummaryRowData])
    -> Vec<cfg_paint::SummaryCalloutRow<'_>> {
    data.iter().map(|(label,glyph,secondary,tall)|cfg_paint::SummaryCalloutRow {
        label,glyph:*glyph,secondary_glyph:*secondary,focused:false,tall:*tall
    }).collect()
}

fn summary_preview_extent(top: f32, end: f32, visible_h: f32, footer_h: f32, pad: f32) -> f32 {
    (end - top + footer_h + pad).max(visible_h)
}

fn summary_reveal(bp: &mut BigPicture, rect: Rect, top: f32, body: Rect, scale: f32) {
    bp.scroller("page").reveal(rect.top() - top, rect.bottom() - top, body.height(), 4.0 * scale);
}

#[allow(clippy::too_many_arguments)]
fn draw_steam_summary_preview(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    picker: &mut Picker,
    scope: Visit,
    id: AppId,
    top: f32,
    ready: bool,
    saved: &BindingChoice,
) -> f32 {
    use cfg_paint::{
        ConfiguratorIcon as Icon, SummaryCalloutGroup as Group, SummaryDeviceKind as Device,
        SummaryFlow,
    };
    let cs = calibrated_controller_scale(bp, ui, f);
    let view = Rect::from_min_size(pos2(f.view.left(), top), f.view.size());
    let viewport = f.view.intersect(ui.clip_rect());
    if !viewport.is_positive() { return f.view.height(); }
    let footer_scale = cs.min(viewport.height() / (cfg_paint::FOOTER_HEIGHT_CSS * 3.0));
    let footer_h = cfg_paint::FOOTER_HEIGHT_CSS * footer_scale;
    let body = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.bottom() - footer_h));
    let p = ui.painter().with_clip_rect(body);
    let observed_family = bp.active_glyph_family(bp.pads > 0);
    let (device,family,approximate) = summary_device(picker.document.as_ref().map(|d|d.controller_type.as_str()),observed_family);
    let confirm = picker.view == View::Confirm;
    let count = 1 + picker.document.as_ref().map_or(0,|d| d.action_sets.len());
    picker.summary_set = picker.summary_set.min(count.saturating_sub(1));
    let armed = ready && ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let shoulder = count > 1 && (f.lb || f.rb);
    let mut change = if armed && count > 1 && f.lb != f.rb {
        Some(if f.rb { (picker.summary_set + 1) % count } else { (picker.summary_set + count - 1) % count })
    } else { None };
    // Keep this frame on the original group. Its stale A/touch cannot
    // confirm a different layout while focus and geometry are moving.
    let drag = cfg_paint::summary_scroll_drag(ui,
        Id::unique(("bp-summary-drag", scope.owner, id, picker.epoch, picker.summary_set)), body,
        armed && !shoulder);
    if drag != 0.0 {
        let scroll = bp.scroller("page");
        scroll.target = (scroll.pos - drag).max(0.0);
        ui.ctx().request_repaint();
    }
    if armed && !shoulder {
        let page = ui.input_mut(|i| {
            let up = i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp);
            let down = i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown);
            down as i32 - up as i32
        });
        if page != 0 {
            bp.scroller("page").target += page as f32 * body.height() * 0.85;
            ui.ctx().request_repaint();
        }
    }
    let set = picker.document.as_ref().and_then(|d|picker.summary_set.checked_sub(1).and_then(|i|d.action_sets.get(i)));
    let title_str = picker.selection.preview.as_ref().map(|item|describe_entry(&picker.selection,&item.choice))
        .unwrap_or_else(|| t!("Controller Layout").to_owned());
    let mode = if let Some(set) = set {
        let title = summary_caption(if set.title.is_empty() { &set.name } else { &set.title });
        format!("{}: {}",if set.is_layer {t!("Action layer")} else {t!("Action set")},title)
    } else if picker.document.is_some() { t!("Default preset").to_owned() }
    else { t!("Automatic mapping not resolved").to_owned() };
    let title_str = summary_caption(&format!("{title_str} · {mode}{}",if approximate {format!(" · {}",t!("Generic controller outline"))} else {String::new()}));
    let map = picker.document.as_ref();
    let set_legacy = map.zip(set).and_then(|(d, s)| summary_legacy_for_set(d, s));
    let label = |control| summary_control_with_legacy(map, set, set_legacy.as_ref(), control);
    use client::Control as C;
    let mk = |spec: &[(C,Icon,Option<Icon>,bool)]| -> Vec<(String,Icon,Option<Icon>,bool)> {
        spec.iter().map(|&(c,icon,secondary,tall)| (label(c),icon,secondary,tall)).collect()
    };
    let deck = device == Device::SteamDeck;
    let glyph = |g| Icon::Glyph(g);
    let mut ls = vec![(C::LB,glyph(SteamGlyph::Lb),None,false),
        (C::LT,glyph(SteamGlyph::Lt),Some(Icon::TriggerSoftLeft),true)];
    let mut rs = vec![(C::RB,glyph(SteamGlyph::Rb),None,false),
        (C::RT,glyph(SteamGlyph::Rt),Some(Icon::TriggerSoftRight),true)];
    if deck {
        ls.extend([(C::L4,Icon::BackPaddle("L4"),None,false),(C::L5,Icon::BackPaddle("L5"),None,false)]);
        rs.extend([(C::R4,Icon::BackPaddle("R4"),None,false),(C::R5,Icon::BackPaddle("R5"),None,false)]);
    }
    ls.push((C::Back,glyph(SteamGlyph::View),None,false));
    rs.push((C::Start,glyph(SteamGlyph::Menu),None,false));
    let left = mk(&ls); let right = mk(&rs);
    let dpad = mk(&[(C::Up,Icon::DpadUp,None,false),(C::Down,Icon::DpadDown,None,false),
        (C::Left,Icon::DpadLeft,None,false),(C::Right,Icon::DpadRight,None,false)]);
    let face = mk(&[(C::A,glyph(SteamGlyph::FaceConfirm),None,false),(C::B,glyph(SteamGlyph::FaceBack),None,false),
        (C::X,glyph(SteamGlyph::FaceX),None,false),(C::Y,glyph(SteamGlyph::FaceY),None,false)]);
    let lclick = mk(&[(C::L3,glyph(SteamGlyph::L3),None,false)]);
    let rclick = mk(&[(C::R3,glyph(SteamGlyph::R3),None,false)]);
    let lmode = label(C::LeftStick); let rmode = label(C::RightStick); let gmode = label(C::Gyro);
    let left_rows = summary_rows(&left); let right_rows = summary_rows(&right);
    let dpad_rows = summary_rows(&dpad); let face_rows = summary_rows(&face);
    let lclick_rows = summary_rows(&lclick); let rclick_rows = summary_rows(&rclick);
    let left_group = Group {heading:t!("Left Stick"),mode_label:Some(&lmode),rows:&lclick_rows};
    let right_group = Group {heading:t!("Right Stick"),mode_label:Some(&rmode),rows:&rclick_rows};
    let dpad_group = Group {heading:t!("D-Pad"),mode_label:None,rows:&dpad_rows};
    let face_group = Group {heading:t!("Buttons"),mode_label:None,rows:&face_rows};
    let bottom_cols = if deck {
        vec![dpad_group,left_group,Group {heading:t!("Gyro"),mode_label:Some(&gmode),rows:&[]},right_group,face_group]
    } else { vec![left_group,dpad_group,right_group,face_group] };
    let (lp, lp_labels) = summary_trackpad(effective_trackpad_set(map, set, true), true);
    let (rp, rp_labels) = summary_trackpad(effective_trackpad_set(map, set, false), false);
    let lpad_rows = summary_rows(&lp_labels);
    let rpad_rows = summary_rows(&rp_labels);
    let trackpads = deck.then_some([
        Group { heading: t!("Left Trackpad"), mode_label: (!lp.is_empty()).then_some(lp.as_str()), rows: &lpad_rows },
        Group { heading: t!("Right Trackpad"), mode_label: (!rp.is_empty()).then_some(rp.as_str()), rows: &rpad_rows },
    ]);
    let content_pad = (22.0 * cs).min(view.width() * 0.10);
    let selector_w = (238.0 * cs).min(view.width() - 2.0 * content_pad).max(1.0);
    let group_id = Id::unique(("bp-summary-set", scope.owner, id, picker.epoch));
    let selector = format!("{} {}/{}", t!("Action Sets"), picker.summary_set + 1, count);
    let group_ink = egui::Color32::WHITE;
    let group_font = 14.0 * cs;
    let group_text_w = (selector_w - 12.0 * cs).max(1.0);
    let group_height = if count > 1 {
        (34.0 * cs).max(cfg_paint::summary_text(&p, &selector, group_text_w, group_font, group_ink).size().y + 8.0 * cs)
    } else { 0.0 };
    let layout = cfg_paint::paint_summary_flow(
        &p, view, cs, device, Some(&title_str), family, &left_rows, &right_rows, &bottom_cols,
        Some(SummaryFlow { clip: body, right_header_space: if count > 1 { group_height + 6.0 * cs } else { 0.0 }, trackpads }),
    );
    let mut tail = layout.content_bottom;
    if count > 1 {
        let area = Rect::from_min_size(pos2(view.right() - content_pad - selector_w, layout.header.bottom() + 2.0 * cs),
            vec2(selector_w, group_height));
        tail = tail.max(area.bottom());
        let hit = bp.focus.item(ui, group_id, area, body, Place::Page);
        let state = if hit.focused { bp.focus.hide_ring(); cfg_paint::ControlVisualState::Focused }
            else { cfg_paint::ControlVisualState::Normal };
        let ink = cfg_paint::paint_control_plate(&p, area, state, cs);
        let galley = cfg_paint::summary_text(&p, &selector, group_text_w, group_font, ink);
        paint::line_galley(&p, area.center(), egui::Align2::CENTER_CENTER, &selector, galley, ink);
        if armed && !shoulder && drag == 0.0 && hit.activated {
            if body.contains_rect(area) {
                change = Some((picker.summary_set + 1) % count);
            } else {
                summary_reveal(bp, area, top, body, cs);
            }
        }
        if hit.focused && bp.focus.moved && !body.contains_rect(area) {
            summary_reveal(bp, area, top, body, cs);
        }
    }

    let selection_changed = picker.selection.preview.as_ref().is_some_and(|item| item.choice != *saved);
    let action_current = picker.community_action_current(scope, f)
        && picker.input_roster.as_ref().is_some_and(Option::is_some);
    let can_apply = selection_changed && action_current;
    if selection_changed && !action_current {
        let center = pos2(view.center().x, view.bottom() - (cfg_paint::FOOTER_HEIGHT_CSS + 34.0) * cs);
        paint::line(ui.painter(), center, egui::Align2::CENTER_CENTER, t!("Controller unavailable"),
            w::font(16.0 * cs), f.t.text_dim, (view.width() - 64.0 * cs).max(1.0));
    }
    let mut apply_visible = false;
    if can_apply {
        let btn_w = (220.0 * cs).min(view.width() - 2.0 * content_pad).max(1.0);
        let label = if confirm { t!("Confirm layout change") } else { t!("Apply") };
        let label_w = (btn_w - 16.0 * cs).max(1.0);
        let label_font = 16.0 * cs;
        let label_h = cfg_paint::summary_text(&p, label, label_w, label_font, egui::Color32::WHITE).size().y;
        let btn_h = (cfg_paint::CONTROL_H_CSS * cs).max(paint::MIN_HIT_TARGET_PX).max(label_h + 8.0 * cs);
        let old_anchor = view.bottom() - footer_h - 34.0 * cs - btn_h * 0.5;
        let action_top = old_anchor.max(tail + 8.0 * cs);
        let btn_rect = Rect::from_min_size(pos2(view.center().x - 0.5 * btn_w, action_top), vec2(btn_w, btn_h));
        tail = btn_rect.bottom();
        let apply_id = Id::unique(("bp-steam-summary-apply", scope.owner, id, picker.epoch, picker.summary_set));
        let hit = bp.focus.item(ui, apply_id, btn_rect, body, Place::Page);
        apply_visible = body.contains_rect(btn_rect);
        if hit.focused {
            bp.focus.hide_ring();
        }
        let state = if hit.focused {
            cfg_paint::ControlVisualState::Focused
        } else {
            cfg_paint::ControlVisualState::Normal
        };
        let ink = cfg_paint::paint_control_plate(&p, btn_rect, state, cs);
        let galley = cfg_paint::summary_text(&p, label, label_w, label_font, ink);
        paint::line_galley(&p, btn_rect.center(), egui::Align2::CENTER_CENTER, label, galley, ink);
        if !apply_visible && hit.focused && (bp.focus.moved || hit.activated) {
            summary_reveal(bp, btn_rect, top, body, cs);
        }
        if armed && !shoulder && change.is_none() && drag == 0.0 && apply_visible && hit.activated {
            if confirm {
                picker.preview(ui, f, scope);
            } else {
                picker.switch(View::Confirm);
            }
            ui.ctx().request_repaint();
        }
    }

    if let Some(next) = change {
        picker.summary_set = next;
        picker.displayed = None;
        *bp.scroller("page") = Default::default();
        restore_template_focus(bp, group_id);
        ui.ctx().request_repaint();
    }
    let action_prompt = if confirm { t!("Confirm") } else { t!("Apply") };
    let hints = [(SteamGlyph::FaceConfirm, action_prompt), (SteamGlyph::FaceBack, t!("Back"))];
    cfg_paint::paint_controller_footer_bar(
        ui.painter(), viewport, footer_scale, family, t!("Menu"),
        if apply_visible { &hints[..] } else { &hints[1..] },
    );
    // The scroller needs the actual content end plus the fixed footer occlusion.
    summary_preview_extent(top, tail, f.view.height(), footer_h, 4.0 * cs)
}

fn paint_cached_community_provenance(
    ui: &Ui, focus: &mut crate::bigpicture::focus::Focus, preview: &Preview, column: Rect,
    scale: f32, color: egui::Color32, key: impl Fn(usize) -> Id,
) -> f32 {
    let title = preview.document.title().map(summary_caption)
        .filter(|title| !title.trim().is_empty()).unwrap_or_else(|| t!("Untitled").to_owned());
    let labels = [
        format!("{} · {}", t!("Community"), title.trim()),
        t!("Preview only. Apply a layout in the game's controller settings.").to_owned(),
    ];
    let sets = preview.action_sets.iter().filter_map(|set| {
        let title = summary_caption(&set.title);
        let name = summary_caption(&set.name);
        let title = if title.trim().is_empty() { name.trim() } else { title.trim() };
        if title.is_empty() { return None; }
        let kind = if set.is_layer { t!("Action layer") } else { t!("Action set") };
        Some(format!("{kind}: {title}"))
    });
    let mut y = column.top();
    let p = ui.painter();
    let pad = 6.0 * scale;
    for (index, label) in labels.into_iter().chain(sets).enumerate() {
        let size = (if index == 0 { 24.0 } else { 18.0 }) * scale;
        let galley = cfg_paint::summary_text(p, &label, (column.width() - 2.0 * pad).max(1.0), size, color);
        let height = (galley.size().y + 2.0 * pad).max(paint::MIN_HIT_TARGET_PX);
        let row = Rect::from_min_size(pos2(column.left(), y), vec2(column.width(), height));
        if index >= 2 && focus.item(ui, key(index), row, ui.clip_rect(), Place::Page).focused {
            // These rows can be focused to scroll, but have no activation path.
            focus.ring_around(row, 4.0 * scale);
        }
        paint::line_galley(p, pos2(row.left() + pad, row.top() + pad), egui::Align2::LEFT_TOP, &label, galley, color);
        y = row.bottom();
    }
    y + pad
}

fn personal_set_review_lines(doc: &Preview) -> Vec<String> {
    let mut rows = Vec::new();
    for set in &doc.action_sets {
        rows.push(format!("{} · {}", if set.is_layer { t!("Layer") } else { t!("Action Set") },
            summary_caption(if set.title.is_empty() { &set.name } else { &set.title })));
        for (group, input, actions) in &set.bindings {
            rows.push(format!("{} · {} → {}", summary_caption(group), summary_caption(input),
                summary_commands(actions.iter().map(|action| summary_action_label(action)).collect())));
        }
    }
    rows
}

fn show_personal_full_review(doc: &Preview, bp: &mut BigPicture, ui: &Ui, f: &Frame,
    y: &mut f32, key: impl Fn(usize) -> Id + Copy, ready: bool, top_target: Id) {
    show_document(doc, bp, ui, f, y, |index| key(usize::MAX - 5).with(("mapping",index)), ready, top_target);
    // Every real set/layer and actual action name is visible; legacy-only
    // summaries are not a substitute for parsed native actions.
    let mut index = 0;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - f.pad * 2.0).max(1.0);
    let mut row = |text: &str, bp: &mut BigPicture, y: &mut f32| {
        let top = *y;
        let ink = paint::wrapped(ui.painter(), pos2(left + 8.0 * f.s, top + 4.0 * f.s),
            text, w::font(18.0 * f.s), f.t.text_dim, (width - 16.0 * f.s).max(1.0), usize::MAX);
        let rect = Rect::from_min_size(pos2(left, top), vec2(width, ink.bottom()-top+6.0*f.s));
        let hit = bp.focus.item(ui, key(usize::MAX - 5).with(("action-set",index)), rect, ui.clip_rect(), Place::Page);
        if hit.focused { bp.focus.hide_ring(); ui.painter().rect_stroke(rect,
            paint::radius(cfg_paint::EDITOR_CARD_RADIUS_CSS * f.s),
            egui::Stroke::new((2.0 * f.s).max(1.5), egui::Color32::WHITE), egui::StrokeKind::Inside); }
        *y = rect.bottom() + 6.0 * f.s;
        index += 1;
    };
    for line in personal_set_review_lines(doc) { row(&line, bp, y); }
}

fn show_document(
    doc: &Preview,
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    y: &mut f32,
    key: impl Fn(usize) -> Id,
    ready: bool,
    top_target: Id,
) {
    if doc.native > 0 && !doc.rows.is_empty() {
        note(ui, f, y, &format!("{} · {}  ·  {} · {}",
            t!("Game actions"), doc.native, t!("Mappings"), doc.rows.len()));
    } else if doc.native > 0 {
        note(ui, f, y, &format!("{} · {}", t!("Game actions"), doc.native));
        note(ui, f, y, t!("Uses native in-game actions without legacy key mappings."));
    } else if !doc.rows.is_empty() {
        note(ui, f, y, &format!("{} · {}", t!("Mappings"), doc.rows.len()));
    }
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let pad_x = 10.0 * f.s;
    let pad_y = 6.0 * f.s;
    let gap = 6.0 * f.s;
    for index in 0..doc.rows.len() {
        let label = mapping_row_label(&doc.rows, index);
        // Register every mapping, including those outside the clip. D-pad
        // navigation can then reveal them without a wheel or a right stick.
        let top = *y;
        let text_rect = paint::wrapped(
            ui.painter(),
            pos2(left + pad_x, top + pad_y),
            &label,
            w::font(18.0 * f.s),
            f.t.text_dim,
            (width - 2.0 * pad_x).max(1.0),
            usize::MAX,
        );
        let row = Rect::from_min_size(
            pos2(left, top),
            vec2(width, (text_rect.bottom() - top) + pad_y),
        );
        let hit = bp.focus.item(ui, key(index + 2), row, ui.clip_rect(), Place::Page);
        if hit.focused {
            if f.is_steam_skin() {
                bp.focus.hide_ring();
                ui.painter().rect_stroke(
                    row,
                    paint::radius(cfg_paint::EDITOR_CARD_RADIUS_CSS * f.s),
                    egui::Stroke::new((2.0 * f.s).max(1.5), egui::Color32::WHITE),
                    egui::StrokeKind::Inside,
                );
            } else {
                bp.focus.ring_around(row, 6.0 * f.s);
            }
        }
        *y = row.bottom() + gap;
    }
    if doc.rows.len() > LONG_PREVIEW_ROWS {
        let step = 58.0 * f.s;
        let rect = Rect::from_min_size(pos2(left, *y + 4.0 * f.s), vec2(width, step - 6.0 * f.s));
        let back_top = layout_action_row(
            bp,
            ui,
            f,
            key(doc.rows.len() + 2),
            rect,
            icons::CARET_LEFT,
            t!("Back to top"),
            "",
        );
        *y = rect.bottom() + 10.0 * f.s;
        if ready && back_top.activated {
            bp.focus.current = None;
            bp.focus.moved = true;
            bp.preferred = Some(top_target);
            ui.ctx().request_repaint();
        }
    }
    if doc.rows.is_empty() && doc.native == 0 {
        note(ui, f, y, t!("No mappings to preview."));
    }
}

pub(in crate::bigpicture) fn qa_editor_current(
    bp: &BigPicture, epoch: u64, section: crate::bigpicture::qa_state::EditorSection,
) -> bool {
    let p = &bp.settings.layout;
    if !matches!(bp.page(), Page::Controller(_)) || p.view != View::Browse || p.epoch != epoch {
        return false;
    }
    let active = p.steam_nav_tab.unwrap_or_else(|| nav_tab_for_section(p.steam_section));
    cfg_paint::ConfiguratorNavTab::ALL.iter().position(|&tab| tab == active)
        .and_then(crate::bigpicture::qa_state::EditorSection::from_index) == Some(section)
}

fn uses_full_steam_editor(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> bool {
    if !f.is_steam_skin() {
        return false;
    }
    let access = bp.settings.ensure_accessibility_loaded();
    !access.high_contrast && access.ui_text_scale_pct == 100 && !ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    })
}

fn interactive(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && handoff::focused(ui.ctx()) && bp.menu.is_none()
        && bp.quick_access.is_none() && !bp.launch_dialog
}

pub(super) fn overview_available(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId) -> bool {
    visit(bp, f, id).is_some() && ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL))
        .is_none_or(|source| source.accepts(source.stamp()))
}

pub(super) fn overview_interactive(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId) -> bool {
    interactive(bp, ui) && overview_available(bp, ui, f, id)
}

/// A viewer's Browse button owns navigation only. Reuse the existing
/// catalog's source/owner gates and do not create a layout or write ticket.
pub(super) fn view_browse_available(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId)->bool {
    let login=catalog_login(f);
    bp.is_steam_skin()&&!bp.in_game()&&overview_interactive(bp,ui,f,id)
        && f.app.state.online() && login.0!=0&&login.1!=0&&!overview_busy(f,id)&&!bp.settings.layout.is_open()
        && !bp.pin_modal_open()&&!bp.is_lock_screen_active()&&!bp.osk_open()
        && !bp.cloud_conflict.is_open()&&!bp.activate_product.is_open()
}

/// Express the picker geometry in logical UI points. Sheet content describes
/// its own minimum width/height; there is no target device or pixel-density gate.
fn fitted_sheet_unit(view: Rect, scale: f32) -> Option<f32> {
    if !view.is_finite() || !view.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    // Two neighbouring 532-unit columns and eight 91-unit rows plus gutters.
    // Use the normal editor instead of shrinking targets below touch size.
    let u = (scale * 0.6).min(view.width() / 1100.0).min(view.height() / 780.0);
    (u * 91.0 >= paint::MIN_HIT_TARGET_PX).then_some(u)
}

fn controller_sheet_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    if !bp.is_steam_skin() || bp.in_game() { return None; }
    let access = bp.settings.ensure_accessibility_loaded();
    if access.high_contrast || access.ui_text_scale_pct > 100 || ui.ctx().data(|d|
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)) {
        return None;
    }
    fitted_sheet_unit(view.intersect(ui.clip_rect()), scale)
}

fn overview_root_for(source: crate::bigpicture::steam_ui::controller::PaddleSource) -> R5Page {
    use crate::bigpicture::steam_ui::controller::PaddleSource;
    match source {
        PaddleSource::Binding => R5Page::Main,
        PaddleSource::Subcommand => R5Page::Sub,
        PaddleSource::Gear | PaddleSource::Commands => R5Page::Menu,
    }
}

// Opaque paint identity: current visit, actual device generation, saved choice,
// selected action set, mapping and wake; never a reusable editor ticket.
fn overview_rear_proof(editor: &R5EditorScope, program: R5Program) -> Option<Id> {
    Some(Id::unique((
        "w50-r5-sub-scope",
        (editor.visit.owner, editor.visit.game, editor.visit.opened),
        editor.login,
        format!("{:?}", editor.wake),
        serde_json::to_string(&editor.choice).ok()?,
        serde_json::to_string(&editor.action).ok()?,
        serde_json::to_string(&editor.rear_bank).ok()?,
        format!("{:?}", editor.devices),
        format!("{:?}", editor.endpoint),
        serde_json::to_string(&program).ok()?,
        client::preferences_revision(),
    )))
}

fn overview_config_readback(id: AppId) -> Result<Option<GameControllerConfig>, ()> {
    let guard=CONTROLLER_CONFIG_STORE.get().ok_or(())?.try_lock().map_err(|_| ())?;
    saved_record_from(&guard,id)
}

fn rear_overview_origin(record: &Result<Option<GameControllerConfig>, ()>,
    bank_reviewable: bool, endpoint_proven: bool)
    -> super::super::steam_ui::controller::RearBindingOrigin {
    use super::super::steam_ui::controller::RearBindingOrigin as O;
    match record {
        Err(()) => O::ReadUnavailable,
        Ok(None) => O::Initial,
        Ok(Some(cfg)) if cfg.action_set_only => O::Initial,
        Ok(Some(_)) if !bank_reviewable => O::ScopeUnavailable,
        Ok(Some(_)) if endpoint_proven => O::EndpointProven,
        Ok(Some(_)) => O::SavedUnverified,
    }
}

// Keep the exact saved primary, trigger, and bounded timing semantics in
// the quick card. R5 owns a separate subcommand row; the other three keys
// carry their own subcommand, rather than silently hiding it in the editor.
fn rear_overview_command(button: R5Button, delay: u16, duration: u16) -> String {
    if button == R5Button::Unbound { return t!("Not set").to_owned(); }
    let mut label = preset_action_label(button.label()).to_owned();
    // Zero main duration is the natural press/hold, not a zero-length
    // pulse. Show a known nonzero start offset and only a timed duration.
    if delay != 0 { label.push_str(&format!(" (+{delay} ms)")); }
    if duration != 0 { label.push_str(&format!(" ({duration} ms)")); }
    label
}

fn rear_overview_saved_label(key: RearKey, cfg: &GameControllerConfig) -> String {
    if !key.program_supported(cfg) { return t!("Unsupported").to_owned(); }
    if let Some(program) = key.program(cfg) {
        let mut label = rear_overview_command(program.main, program.main_delay_ms, program.main_duration_ms);
        if program.press != R5Press::Regular && (program.main != R5Button::Unbound || program.sub != R5Button::Unbound) {
            label.push_str(&format!(" \u{00b7} {}", key.localized(r5_press_label(program.press))));
        }
        if key != RearKey::R5 && program.sub != R5Button::Unbound {
            label.push_str(&format!(" \u{00b7} {}: {}", t!("Sub"),
                rear_overview_command(program.sub, program.delay_ms, program.duration_ms)));
        }
        return label;
    }
    let value = key.mapping(cfg).trim();
    (if value.eq_ignore_ascii_case("Unbound") { t!("Not set") } else { preset_action_label(value) }).to_owned()
}

fn rear_overview_sub_label(program: R5Program) -> String {
    rear_overview_command(program.sub, program.delay_ms, program.duration_ms)
}

// Only an exact current selected producer can establish absence. This
// aggregate receipt means no rear input; Supported means at least one, not
// that all four keys exist. Idle button samples and model names are not proof.
fn rear_overview_missing(observed: Option<&client::DetectionSnapshot>, endpoint: Option<&NativeEndpoint>) -> bool {
    let (Some(observed), Some(endpoint)) = (observed, endpoint) else { return false; };
    let mut matching = observed.controllers.iter().filter(|pad|
        client::pads::native_edit_endpoint(pad).as_ref() == Some(endpoint));
    let Some(pad) = matching.next() else { return false; };
    matching.next().is_none()
        && client::pads::native_gyro_activation_receipt(pad).is_some_and(|receipt|
            receipt.capabilities().back_paddle == client::pads::GyroActivationCapability::Missing)
}

fn rear_overview_labels(record: &Result<Option<GameControllerConfig>, ()>, id:AppId,
    origin:super::super::steam_ui::controller::RearBindingOrigin,
    identity:Option<&serde_json::Value>)->[String;4]{
    use super::super::steam_ui::controller::RearBindingOrigin as O;
    match (origin,record) {
        (O::SavedUnverified | O::EndpointProven,Ok(Some(cfg)))=>{
            let rear=cfg.rear_display(id,identity);
            RearKey::UI.map(|key| rear_overview_saved_label(key, &rear))
        },
        (O::Initial,_)=>RearKey::UI.map(|_|t!("Not set").to_owned()),
        (O::ReadUnavailable,_)=>RearKey::UI.map(|_|t!("Readback unavailable").to_owned()),
        _=>RearKey::UI.map(|_|t!("Unavailable").to_owned()),
    }
}

// Read the parser's own action names, for an exact selection or one
// unambiguous base. A source preview never confers a local edit or claims
// that these actions are installed, active, or currently being emitted.
fn rear_overview_preview(sets: &[client::ActionSetSummary], selected: Option<usize>) -> Option<[String; 4]> {
    let set = if let Some(index) = selected {
        sets.get(index)?
    } else {
        let mut bases = sets.iter().filter(|set| !set.is_layer);
        let only = bases.next()?;
        if bases.next().is_some() { return None; }
        only
    };
    if set.is_layer || set.name.trim().is_empty() || sets.iter().filter(|row| row.name == set.name).count() != 1 {
        return None;
    }
    Some([client::Control::L4, client::Control::R4, client::Control::L5, client::Control::R5]
        .map(|control| {
            let (source, input) = control.steam();
            let mut bindings = set.bindings.iter().filter(|(group, key, _)|
                group.eq_ignore_ascii_case(source) && key.eq_ignore_ascii_case(input)).peekable();
            if bindings.peek().is_none() { return t!("Not set").to_owned(); }
            let labels = bindings.flat_map(|(_, _, actions)| actions.iter().map(|name| summary_caption(name)))
                .filter(|name| !name.trim().is_empty()).collect();
            summary_commands(labels)
        }))
}

fn overview_summary(record: &Result<Option<GameControllerConfig>, ()>)
    -> super::super::steam_ui::controller::ControllerQuickSummary {
    use super::super::steam_ui::controller::ControllerQuickSummary;
    let cfg=record.as_ref().ok().and_then(Option::as_ref).cloned().unwrap_or_default();
    let rear_origin=rear_overview_origin(record,false,false);
    let rear_bindings=rear_overview_labels(record,0,rear_origin,None);
    ControllerQuickSummary {
        extended_buttons_enabled: cfg.extended_buttons_enabled, rear_origin, rear_scope_proof:None, rear_input_missing:false,
        rear_bindings, gyro_mode: (if client::STANDALONE_ARM{t!("Input unavailable")}else{cfg.gyro_behavior.label()}).to_owned(),
        gyro_note:None, gyro_proof:None, odin_test:None, odin_overview:None,
        action_sets: Vec::new(), active_action_set: None, saved_layout: None,
        r5_subcommand: None, r5_sub_proof: None, action_set_reason: Some(t!("Unavailable")),
        axes:client::STANDALONE_ARM.then(||ControllerQuickAxes::blocked(t!("Unavailable"))),
    }
}

// The per-game R5 timeline predates scoped action sets. Its editor does
// not need a document, but a missing scoped bank must never fall through.
fn local_r5_source(display: &DisplayState, saved: &BindingChoice, cfg: &GameControllerConfig) -> bool {
    *saved == BindingChoice::Auto && (matches!(display, DisplayState::Missing)
        || display.ready().is_some_and(|ctx| ctx.browse_default))
        && cfg.extended_buttons_enabled && cfg.rear_program_groups.is_empty()
        && cfg.rear_programs.r5.is_none() && cfg.action_set_scope.is_none()
        && cfg.active_action_set == 0 && cfg.action_set_history.is_empty() && !cfg.action_set_only
        && RearKey::R5.program_supported(cfg)
}

#[test]
fn w52_rear_binding_origin_distinguishes_missing_equal_saved_action_only_and_failed() {
    use super::super::steam_ui::controller::RearBindingOrigin as O;
    let mut store=GameControllerConfigStore::default();
    let classify=|store:&GameControllerConfigStore,id,bank,endpoint|{
        let record=saved_record_from(store,id);
        let origin=rear_overview_origin(&record,bank,endpoint);
        (origin,rear_overview_labels(&record,id,origin,None))
    };
    let seed=GameControllerConfig::default();
    assert_eq!(classify(&store,42,true,true),(O::Initial,RearKey::UI.map(|_|t!("Not set").to_owned())));
    assert!(store.games.is_empty());
    assert!(local_r5_source(&DisplayState::Missing,&BindingChoice::Auto,&seed));
    store.games.insert(42,GameControllerConfig{action_set_only:true,..seed.clone()});
    assert_eq!(classify(&store,42,true,true).0,O::Initial);
    store.games.insert(42,seed.clone());
    assert_eq!(classify(&store,42,true,false).0,O::SavedUnverified);
    assert_eq!(classify(&store,42,true,true).0,O::EndpointProven);
    assert_eq!(classify(&store,42,true,true).1,RearKey::UI.map(|key| {
        let raw=key.mapping(&seed);
        (if raw.eq_ignore_ascii_case("Unbound"){t!("Not set")}else{preset_action_label(raw)}).to_owned()
    }));
    assert_eq!(classify(&store,42,false,true).0,O::ScopeUnavailable);
    assert_eq!(classify(&store,43,true,true).0,O::Initial);
    let cfg=store.games.get_mut(&42).unwrap();
    cfg.back_paddles.r4="unsupported-fixture".into();
    cfg.back_paddles.l5="Unbound".into();
    let (_, labels) = classify(&store,42,true,false);
    assert_eq!(labels[1],t!("Unsupported"));
    assert_eq!(labels[2],t!("Not set"));
    // The actual CAS failure sets this flag while retaining games. Never
    // resurrect the old same-value record merely because it still exists.
    store.readback_failed=true;
    assert!(store.games.contains_key(&42));
    assert_eq!(classify(&store,42,true,true),(O::ReadUnavailable,RearKey::UI.map(|_|t!("Readback unavailable").to_owned())));
    assert!(saved_view_config_from(&store,42).is_none());
    assert!(saved_record_from(&store,42).is_err());
    let lock=Mutex::new(store);
    let held=lock.lock().unwrap();
    assert!(lock.try_lock().is_err());
    drop(held);
    assert!(saved_record_from(&lock.try_lock().unwrap(),42).is_err());
}

#[test]
fn m28u_saved_compound_rear_overview_retains_trigger_sub_and_timing_without_false_mapping() {
    use super::super::steam_ui::controller::RearBindingOrigin as O;
    let mut cfg = GameControllerConfig::default();
    let program = R5Program { main: R5Button::X, press: R5Press::ChordLb, sub: R5Button::B,
        main_delay_ms: 100, main_duration_ms: 0, delay_ms: 150, duration_ms: 300 };
    let exact = serde_json::json!({"scope_version": 2, "owner": 76561197960265735u64,
        "login_epoch": 9, "account": 7, "game": 42, "choice": BindingChoice::Auto,
        "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
        "device": {"backend":"SDL3", "id":"fixture", "vendor":1, "product":2, "generation":8, "epoch":"fixture"},
        "set": "Combat", "index": 1});
    let bank = RearPrograms { l4: Some(program),
        r4: Some(R5Program { main: R5Button::Unbound, ..program }),
        l5: Some(R5Program { main: R5Button::Unbound, sub: R5Button::Unbound, ..program }),
        ..Default::default() };
    cfg.r5_program = Some(program); // existing explicit legacy R5 inheritance
    cfg.rear_programs.l4 = Some(R5Program { main: R5Button::A, ..Default::default() }); // old non-authoritative mirror
    assert!(client::pads::RearProgramGroup::set(42, &mut cfg.rear_program_groups,
        &exact, RearPrograms::default(), bank));
    let labels = rear_overview_labels(&Ok(Some(cfg.clone())), 42, O::EndpointProven, Some(&exact));
    assert!(labels[0].contains("X") && labels[0].contains("B") && labels[0].contains("+100 ms"));
    assert!(labels[0].contains("+150 ms") && labels[0].contains("300 ms"));
    assert!(labels[0].contains(RearKey::L4.localized(r5_press_label(program.press)).as_ref()));
    assert!(!labels[0].contains("(0 ms)"), "natural main hold must not be portrayed as zero-duration");
    assert!(labels[1].starts_with(t!("Not set")) && labels[1].contains(t!("Sub")));
    assert_eq!(labels[2], t!("Not set"));
    assert!(!labels[3].contains(t!("Sub")), "R5 owns its separate subcommand row");
    assert_eq!(rear_overview_sub_label(program), format!("{} (+150 ms) (300 ms)", preset_action_label(R5Button::B.label())));
    assert_eq!(rear_overview_labels(&Ok(Some(cfg.clone())), 42, O::ScopeUnavailable, None),
        RearKey::UI.map(|_| t!("Unavailable").to_owned()));
    assert_eq!(rear_overview_labels(&Err(()), 42, O::ReadUnavailable, None),
        RearKey::UI.map(|_| t!("Readback unavailable").to_owned()));
    let mut other = exact.clone();
    other["index"] = serde_json::json!(2);
    let unrelated = rear_overview_labels(&Ok(Some(cfg.clone())), 42, O::SavedUnverified, Some(&other));
    assert_ne!(unrelated[0], labels[0], "do not borrow another action-set program or old mirror");
    // Malformed direct program remains unrepresentable (the real bank writer
    // itself refuses it); never silently normalize to a plausible preview.
    cfg.rear_programs.l4 = Some(R5Program { main_delay_ms: R5Program::MAX_MS + 1, ..program });
    assert_eq!(rear_overview_saved_label(RearKey::L4, &cfg), t!("Unsupported"));
    // No current selected producer cannot prove an absent key.
    let empty = client::DetectionSnapshot::default();
    assert!(!rear_overview_missing(Some(&empty), None));
    assert!(!rear_overview_missing(None, None));
}

#[test]
fn m27i_rear_overview_preview_requires_unambiguous_real_base_and_reads_exact_inputs() {
    let row = |control: client::Control, values: &[&str]| {
        let (group, input) = control.steam();
        (group.to_owned(), input.to_owned(), values.iter().map(|value| (*value).to_owned()).collect())
    };
    let walking = client::ActionSetSummary {
        name:"walking".to_owned(), title:"Walking".to_owned(),
        bindings: vec![
            row(client::Control::L4, &["Key F12"]),
            row(client::Control::R4, &["Key Q", "Key E"]),
            row(client::Control::R5, &[]),
            row(client::Control::A, &["Not a rear button"]),
        ], ..Default::default()
    };
    let vehicle = client::ActionSetSummary {
        name:"vehicle".to_owned(), title:"Vehicle".to_owned(),
        bindings: vec![row(client::Control::L5, &["Turn"])], ..Default::default()
    };
    let layer = client::ActionSetSummary { name:"layer".to_owned(), is_layer:true,
        bindings:vec![row(client::Control::L5, &["Never promote a layer"])], ..Default::default() };
    let single = rear_overview_preview(&[walking.clone(), layer.clone()], None).unwrap();
    assert_eq!(single, ["Key F12".to_owned(), summary_commands(vec!["Key Q".into(),"Key E".into()]),
        t!("Not set").to_owned(), t!("Unknown").to_owned()]);
    let multiple = [walking.clone(), vehicle, layer];
    assert!(rear_overview_preview(&multiple,None).is_none());
    assert!(rear_overview_preview(&multiple,Some(2)).is_none());
    assert_eq!(rear_overview_preview(&multiple,Some(1)).unwrap()[2],"Turn");
    assert!(rear_overview_preview(&[walking.clone(),walking],Some(0)).is_none());
}

#[test]
fn w52_rear_saved_projection_no_endpoint_is_unverified_and_unsupported_is_explicit() {
    let mut cfg=GameControllerConfig::default();
    cfg.back_paddles.r4="unsupported-fixture".into();
    let view=saved_rear_view_projection(42,&BindingChoice::Auto,&cfg,None,None,None).unwrap();
    assert!(view.device_key.is_none());
    assert_eq!(view.labels[0].as_deref(),Some(preset_action_label(RearKey::L4.mapping(&cfg))));
    assert!(view.labels[1].is_none()&&view.unsupported[1]);
    assert!(!view.unsupported[0]);
    // A document-bound bank still requires a real endpoint and unique set.
    let scope=serde_json::json!({"game":42,"index":0,"set":"Fixture","choice":BindingChoice::Auto,"layout_sha256":"fixture"});
    assert!(saved_rear_view_projection(42,&BindingChoice::Auto,&cfg,Some(&scope),Some("fixture"),None).is_none());
    cfg.action_set_only=true;
    assert!(saved_rear_view_projection(42,&BindingChoice::Auto,&cfg,None,None,None).is_none());
}

#[test]
fn w52_local_r5_requires_unscoped_auto_without_failed_or_pending_source() {
    let mut cfg = GameControllerConfig::default();
    let allowed = |cfg: &GameControllerConfig| local_r5_source(&DisplayState::Missing, &BindingChoice::Auto, cfg);
    assert!(allowed(&cfg));
    assert!(!local_r5_source(&DisplayState::Checking, &BindingChoice::Auto, &cfg));
    assert!(!local_r5_source(&DisplayState::Failed, &BindingChoice::Auto, &cfg));
    assert!(!local_r5_source(&DisplayState::Missing, &BindingChoice::Workshop(1), &cfg));
    cfg.r5_program = Some(R5Program { main: R5Button::Y, sub: R5Button::A, ..Default::default() });
    assert!(allowed(&cfg));
    assert_eq!(RearKey::R5.effective(&cfg.rear_display(42, None)).sub, R5Button::A);
    cfg.action_set_scope = Some(serde_json::json!({"index":0}));
    assert!(!allowed(&cfg));
    cfg.action_set_history.push(cfg.action_set_scope.take().unwrap());
    assert!(!allowed(&cfg));
    cfg.action_set_history.clear();
    cfg.extended_buttons_enabled = false;
    assert!(!allowed(&cfg));
}

/// Explicit owner/document/device-bound overview. The old unscoped caller
/// truthfully renders Browse Action Sets without fabricated names. The page
/// owner should call this overload where its authenticated Frame is available.
pub(super) fn overview_summary_scoped(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, observed:Option<&client::DetectionSnapshot>,
) -> super::super::steam_ui::controller::ControllerQuickSummary {
    let returning=if !bp.settings.layout.return_to_entry
        && bp.settings.layout.view==View::Closed
        && matches!(bp.settings.layout.action_set_focus_return,Some((true,_))) {
        let pending=bp.settings.layout.action_set_focus_return.take();
        // Another actual return owner wins; never resurrect this anchor on
        // a later, unrelated visit.
        if bp.preferred==Some(super::super::steam_ui::controller::choose_layout_id(id)) {pending}
        else {None}
    } else { None };
    let record=overview_config_readback(id);
    let mut out = overview_summary(&record);
    if let Some(scope) = visit(bp, f, id) {
        let saved = client::app_binding(id);
        let cfg=record.as_ref().ok().and_then(Option::as_ref).cloned().unwrap_or_default();
        let display=display_context(bp,ui,f,scope,&saved,bp.settings.layout.native_endpoint.as_ref());
        if matches!(&display, DisplayState::Missing) && let Some(snapshot) = observed {
            inspect_missing_auto(bp, ui, f, scope, &saved, snapshot);
        }
        out.action_set_reason = display.action_set_reason(&cfg);
        if client::STANDALONE_ARM{
            let endpoint=selected_endpoint(&client::poll_controllers(),bp.settings.layout.native_endpoint.as_ref());
            out.axes=Some(if overview_interactive(bp,ui,f,id){
                axis_quick_presentation(&display,scope,&saved,&cfg,endpoint.as_ref(),overview_busy(f,id))
            }else{ControllerQuickAxes::blocked(t!("Read only"))});
        }
        let local_r5 = local_r5_source(&display, &saved, &cfg);
        let rear_identity = display.ready().and_then(|ctx| ctx.rear_identity(id, &cfg));
        // A legacy shell-only mapping may be honestly displayed without
        // opening an unsupported advanced R5 editor.
        let known_legacy = rear_bank_reviewable(id, &saved, &cfg, None)
            && (matches!(display, DisplayState::Missing)
                || display.ready().is_some_and(|ctx| ctx.browse_default));
        let bank_reviewable = rear_identity.is_some() || known_legacy;
        let endpoint=observed.and_then(|snap| selected_endpoint(snap,bp.settings.layout.native_endpoint.as_ref()));
        out.rear_input_missing = rear_overview_missing(observed, endpoint.as_ref());
        out.rear_origin=rear_overview_origin(&record,bank_reviewable,endpoint.is_some());
        // A default-equivalent explicitly saved row is still real. A missing
        // row is never promoted by equality with the seed or a ready endpoint.
        out.rear_bindings=rear_overview_labels(&record,id,out.rear_origin,rear_identity.as_ref());
        use super::super::steam_ui::controller::RearBindingOrigin as Rear;
        if matches!(out.rear_origin, Rear::Initial | Rear::ScopeUnavailable)
            && let Some(ctx) = display.ready()
        {
            let selected = ctx.selected(&cfg);
            // A lost saved selection does not become another automatic base.
            if (selected.is_some() || (cfg.action_set_scope.is_none() && cfg.action_set_history.is_empty()))
                && let Some(labels) = rear_overview_preview(&ctx.sets, selected)
            {
                out.rear_origin = Rear::SourcePreview;
                out.rear_bindings = labels;
            }
        }
        // Initial unscoped Auto is still editable after the positive Missing
        // read admits the local bank. Checking, another bank, and previews
        // do not mint an edit witness simply because the user can edit layouts.
        if bank_reviewable && record.is_ok() && out.rear_origin != Rear::SourcePreview {
            out.rear_scope_proof=Some(Id::unique(("rear-overview-origin",scope.owner,scope.game,scope.opened,
                catalog_login(f),client::preferences_revision(),client::ActionSetSummary::selection_revision(id),
                format!("{saved:?}"),format!("{endpoint:?}"),out.rear_origin,
                format!("{rear_identity:?}"), serde_json::to_string(&cfg).ok())));
            let rear_cfg = cfg.rear_display(id, rear_identity.as_ref());
            if matches!(out.rear_origin, Rear::SavedUnverified | Rear::EndpointProven)
                && RearKey::R5.program_supported(&rear_cfg)
            {
                out.r5_subcommand = Some(rear_overview_sub_label(RearKey::R5.effective(&rear_cfg)));
            }
            if !out.rear_input_missing && (local_r5 || display.ready().is_some_and(|ctx| !ctx.browse_default))
                && overview_interactive(bp,ui,f,id)
                && RearKey::R5.program_supported(&rear_cfg) {
                let wake = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL)).as_ref().map(Input::stamp);
                if let Some(editor) = R5EditorScope::capture(scope, catalog_login(f), wake,
                    &client::poll_controllers(), bp.settings.layout.native_endpoint.as_ref())
                    .filter(|editor| !local_r5 || (!editor.devices.is_empty() && !overview_busy(f, id)))
                    .map(|editor| editor.with_bank(rear_identity.as_ref()))
                    .filter(|editor| editor.same_config_scope(&saved, &cfg) && editor.owns_bank(&cfg, rear_identity.as_ref())) {
                    let program = RearKey::R5.effective(&rear_cfg);
                    out.r5_sub_proof = overview_rear_proof(&editor, program);
                    if out.r5_sub_proof.is_some() {
                        out.r5_subcommand = Some(rear_overview_sub_label(program));
                    }
                }
            }
        }
        if let Some(ctx) = display.ready() {
            if let Some((true,Some(anchor)))=returning {
                if let Some(proof)=ctx.action_set_focus_proof(scope,anchor) {
                    restore_template_focus(bp,
                        super::super::steam_ui::controller::overview_action_set_id(id,Some(proof)));
                }
            }
            let selected = ctx.selected(&cfg);
            for i in 0..ctx.sets.len() {
                if !ctx.presentable(i) { continue; }
                if let Some(label) = ctx.overview_set_label(i) {
                    let label = if ctx.browse_default {
                        format!("{} · {label}", t!("Official Game Default"))
                    } else { label };
                    let proof = ctx.overview_set_proof(scope, i);
                    if proof.is_some() && selected == Some(i) {
                        out.active_action_set = Some(out.action_sets.len());
                    }
                    out.action_sets.push(crate::bigpicture::steam_ui::controller::ActionSetPill { proof, label });
                }
            }
            if !ctx.has_selectable() && !out.action_sets.is_empty()
                && observed.is_some_and(|snapshot|!snapshot.controllers.is_empty()) {
                // Detected hardware and an actual layout are not the same
                // thing as a current scoped endpoint for selecting a set.
                out.action_set_reason=Some(t!("Read only"));
            } else if out.action_sets.is_empty() && out.action_set_reason.is_none() {
                out.action_set_reason = Some(t!("Unavailable"));
            }
            out.saved_layout = saved_layout_readback(bp, ui, f, scope, &ctx);
            // Gyro readiness is projected once below from the host observer,
            // never an independent capability guess/paint-time repoll.
        }
    }
    if client::STANDALONE_ARM {
        out.odin_overview=managed_motion_overview(bp,ui,f,id,observed);
        (out.gyro_mode,out.gyro_proof,out.gyro_note)=gyro_overview_presentation(
            bp,ui,f,id,observed,out.odin_overview.map(|motion| motion.status));
        if out.gyro_proof.is_none() && let Some(snapshot) = observed {
            out.odin_test = odin_motion_ticket(bp, ui, f, id, snapshot).map(|(proof, _)| proof);
        }
        if (out.odin_test.is_none() && bp.preferred == Some(crate::bigpicture::steam_ui::controller::odin_test_id(id)))
            || (out.odin_overview.and_then(|motion|motion.settings).is_none()
                && bp.preferred == Some(crate::bigpicture::steam_ui::controller::odin_game_settings_id(id))) {
            bp.preferred = Some(crate::bigpicture::steam_ui::controller::choose_layout_id(id));
        }
    }
    // A worker/CAS can retire the read during the pass. Do not present
    // the earlier labels as fresh or mint a click receipt on the old bank.
    if overview_config_readback(id)!=record {
        let unavailable=overview_summary(&Err(()));
        out.rear_bindings=unavailable.rear_bindings;
        out.rear_origin=unavailable.rear_origin;
        out.rear_scope_proof=None;
        out.extended_buttons_enabled=unavailable.extended_buttons_enabled;
        out.r5_subcommand=None;
        out.r5_sub_proof=None;
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    out
}

fn odin_motion_surface(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId) -> bool {
    client::STANDALONE_ARM && !bp.in_game() && overview_interactive(bp, ui, f, id)
        && ui.is_visible() && ui.opacity() >= 0.99 && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && f.app.state.playing.is_none() && f.app.state.launching.is_none() && !overview_busy(f, id)
}

fn odin_motion_ticket(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId,
    snapshot: &client::DetectionSnapshot) -> Option<(Id, u64)> {
    use client::pads::GyroOverview as G;
    let scope = visit(bp, f, id)?;
    let login = catalog_login(f);
    if !odin_motion_surface(bp, ui, f, id) || login.0 == 0 || login.1 == 0
        || !matches!(client::pads::gyro_overview(snapshot, bp.settings.layout.gyro_native_endpoint.as_ref()),
            G::Missing | G::SensorOnly | G::NoSensor) { return None; }
    let generation = client::pads::odin_gyro_generation().filter(|g| *g != 0)?;
    let wake = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL)).as_ref().map(Input::stamp);
    Some((Id::unique(("odin-local-motion", scope.owner, id, scope.opened, login,
        format!("{wake:?}"), generation)), generation))
}

use client::pads::{OdinGyroCalibration as OdinBias, OdinGyroCalibrationAction as BiasAction};

// Calibration belongs to the client reader, never a layout or device setting.
// Distinct IDs keep a held touch on Cancel from becoming Recalibrate on completion.
fn bias_control(state: OdinBias) -> (BiasAction, &'static str, &'static str) {
    match state {
        OdinBias::Idle => (BiasAction::Start, "start", t!("Calibrate")),
        OdinBias::Applied { .. } => (BiasAction::Start, "again", t!("Recalibrate")),
        _ => (BiasAction::Cancel, "cancel", t!("Cancel")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MotionChoice {
    Stay,
    Close,
    Bias(BiasAction),
}

// Preview angular velocity directly. A host receipt cannot measure angle or
// supply a device clock. Only the reader can qualify a test-local offset.
struct OdinMotion {
    generation: u64,
    login: (u64, u64),
    opened: std::time::Instant,
    last_event: u64,
    bias: Option<OdinBias>,
    frame: Option<u64>,
    rates: Option<[f32; 3]>,
    release: fn(u64),
}

impl Drop for OdinMotion {
    fn drop(&mut self) { (self.release)(self.generation); }
}

impl OdinMotion {
    fn new(generation: u64, login: (u64, u64), release: fn(u64)) -> Self {
        Self { generation, login, opened: std::time::Instant::now(), last_event: 0,
            bias: None, frame: None, rates: None, release }
    }

    fn inspect_bias(&mut self, state: Option<OdinBias>) -> bool {
        // Never pair a pre-transition rate with a newly applied/cleared offset.
        let previous = self.bias;
        self.bias = state;
        if previous.map(|v| bias_control(v).1) != state.map(|v| bias_control(v).1) {
            self.rates = None;
            return false;
        }
        true
    }

    fn refresh(&mut self, frame: u64, login: (u64, u64), generation: impl Fn() -> Option<u64>,
        sample: impl FnOnce() -> Option<client::pads::OdinGyroSample>) -> bool {
        if login != self.login || self.generation == 0 || generation() != Some(self.generation) {
            self.rates = None;
            return false;
        }
        if self.frame == Some(frame) { return true; }
        self.frame = Some(frame);
        self.rates = None;
        let Some(sample) = sample() else { return true; };
        if sample.generation != self.generation || generation() != Some(self.generation) { return false; }
        if sample.host_event_ns > self.last_event && sample.received_at >= self.opened
            && std::time::Instant::now().checked_duration_since(sample.received_at)
                .is_some_and(|age| age < client::pads::GYRO_REPORT_MAX_AGE)
            && sample.degrees_per_second.iter().all(|v| v.is_finite())
        {
            self.last_event = sample.host_event_ns;
            self.rates = Some(sample.degrees_per_second);
        }
        true
    }
}

fn motion_target([x, y, z]: [f32; 3]) -> (egui::Vec2, egui::Vec2) {
    let offset = vec2((y / 90.0).tanh(), -(x / 90.0).tanh());
    let (sin, cos) = (z / 90.0).atan().sin_cos();
    (offset / offset.length().max(1.0), vec2(cos, sin))
}

fn draw_odin_motion(ui: &Ui, focus: &mut crate::bigpicture::focus::Focus, screen: Rect,
    scale: f32, close_id: Id, ready: bool, rates: Option<[f32; 3]>,
    bias: Option<OdinBias>) -> MotionChoice {
    use crate::bigpicture::{steam_skin::SpPalette as P, steam_ui::primitives::{self, SpButtonKind}};
    let s = scale.min(screen.width() / 640.0).min(screen.height() / 500.0);
    if !s.is_finite() || s <= 0.0 { return MotionChoice::Close; }
    let card = Rect::from_center_size(screen.center(), vec2(604.0, 468.0) * s);
    let chrome = primitives::sp_modal_shell(ui, screen, card, 1.0, Some(t!("Test Odin gyro")), s);
    let inner = chrome.content_rect.shrink(16.0 * s);
    let close = Rect::from_min_max(pos2(inner.left(), inner.bottom() - (46.0 * s).max(paint::MIN_HIT_TARGET_PX)), inner.max);
    let p = ui.painter().with_clip_rect(inner);
    let still = t!("Lay the handheld flat and still. Calibration only lasts for this test.");
    let moving = t!("Turn the handheld to move the target. This local test uses host timing and does not change game controls.");
    let primary = bias.map(bias_control);
    let sampling = matches!(primary, Some((BiasAction::Cancel, ..)));
    let hint = paint::wrapped(&p, inner.min, if sampling { still } else { moving },
        w::font(16.0 * s), P::HIGH_EMPHASIS, inner.width(), 4);
    let status = match bias {
        None => None,
        Some(OdinBias::Idle) => Some(still.to_owned()),
        Some(OdinBias::Waiting) => Some(t!("Waiting for steady samples…").to_owned()),
        Some(OdinBias::Moving) => Some(t!("Motion detected. Keep the handheld still.").to_owned()),
        Some(OdinBias::Sampling { collected, target }) =>
            Some(t!("Calibrating {collected}/{target}", collected = collected, target = target)),
        Some(OdinBias::Applied { offset_deg_s: [x, y, z] }) =>
            Some(format!("{}   X {x:+.2}   Y {y:+.2}   Z {z:+.2}   °/s", t!("Test offset"))),
    };
    let status_top = close.top() - if status.is_some() { 58.0 * s } else { 0.0 };
    let field = Rect::from_min_max(pos2(inner.left(), hint.bottom() + 12.0 * s),
        pos2(inner.right(), status_top - 44.0 * s));
    if field.height() < 48.0 * s || inner.width() < paint::MIN_HIT_TARGET_PX * 3.0 + 20.0 * s {
        return MotionChoice::Close;
    }
    if let Some(status) = status {
        paint::wrapped(&p, pos2(inner.left(), status_top), &status,
            w::font(16.0 * s), P::HIGH_EMPHASIS, inner.width(), 2);
    }
    p.rect_filled(field, paint::radius(4.0 * s), P::GREYNEUTRAL_6);
    let center = field.center();
    let radius = field.height().min(field.width()) * 0.46;
    let grid = egui::Stroke::new(s, P::GREYNEUTRAL_11);
    for r in [0.5, 1.0] { p.circle_stroke(center, radius * r, grid); }
    for axis in [vec2(radius, 0.0), vec2(0.0, radius)] {
        p.line_segment([center - axis, center + axis], grid);
    }
    let label = if let Some(rates) = rates {
        let (offset, tilt) = motion_target(rates);
        let dot = center + offset * (radius - 20.0 * s).max(0.0);
        let wing = tilt * (16.0 * s);
        p.line_segment([dot - wing, dot + wing], egui::Stroke::new(3.0 * s, P::FOCUS_BG));
        p.circle_filled(dot, 7.0 * s, egui::Color32::from_rgb(26, 159, 255));
        p.circle_stroke(dot, 7.0 * s, egui::Stroke::new(2.0 * s, P::HIGH_EMPHASIS));
        let [x, y, z] = rates;
        format!("X {x:+.1}     Y {y:+.1}     Z {z:+.1}   °/s")
    } else { t!("No live gyro sample").to_owned() };
    paint::line(&p, pos2(center.x, field.bottom() + 21.0 * s), egui::Align2::CENTER_CENTER,
        &label, w::font(17.0 * s), P::HIGH_EMPHASIS, inner.width());
    let primary_id = primary.map(|(_, key, _)| close_id.with(key));
    let reset = matches!(bias, Some(OdinBias::Applied { .. })).then(|| close_id.with("reset"));
    if focus.current.is_none() || (focus.current != primary_id && focus.current != reset
        && focus.current != Some(close_id)) {
        // Keep the primary action under the D-pad across Start/Cancel/Apply.
        // An entry from the overview always lands on the safe Close button.
        let primary_was_focused = ["start", "again", "cancel"].into_iter()
            .any(|key| focus.current == Some(close_id.with(key)));
        focus.current = Some(if primary_was_focused { primary_id.unwrap_or(close_id) } else { close_id });
    }
    let mut action = MotionChoice::Stay;
    let mut end = close;
    if let Some((command, key, caption)) = primary {
        let gap = 10.0 * s;
        let third = (close.width() - gap * 2.0) / 3.0;
        end.min.x = close.right() - third;
        let mut start = close;
        start.max.x = if reset.is_some() { close.left() + third } else { end.left() - gap };
        if primitives::sp_button(ui, focus, close_id.with(key), start, screen, None, caption,
            SpButtonKind::Neutral, None, s).activated && ready {
            action = MotionChoice::Bias(command);
        }
        if let Some(id) = reset {
            let middle = start.translate(vec2(third + gap, 0.0));
            if primitives::sp_button(ui, focus, id, middle, screen, None, t!("Reset"),
                SpButtonKind::Neutral, None, s).activated && ready {
                action = MotionChoice::Bias(BiasAction::Clear);
            }
        }
    }
    let hit = primitives::sp_button(ui, focus, close_id, end, screen,
        None, t!("Close"), SpButtonKind::Neutral, None, s);
    if chrome.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) || (ready && hit.activated) {
        MotionChoice::Close
    } else { action }
}

fn gyro_overview_state_label(status:&client::pads::GyroOverview,empty:bool)->&'static str{
    use client::pads::GyroOverview as G;
    match status{
        G::Missing if empty=>t!("No controllers detected"),
        G::Missing=>t!("Input unavailable"),
        G::NoSensor=>t!("No gyro sensor"),
        G::SensorOnly=>t!("Gyroscope inspection only"),
        G::SelectDevice=>t!("Select controller"),
        G::Stale=>t!("Controller selection expired"),
        G::Ready(_)=>t!("Source layout unavailable"),
    }
}

// The managed target can report changing axes without a sensor timestamp.
// It is independent of the connected pad list and never supplies an editor ID.
fn managed_gyro_hint(status: &client::pads::GyroOverview,
    read: impl FnOnce() -> Option<client::pads::OdinGyroStatus>) -> Option<&'static str> {
    use client::pads::{GyroOverview as G, OdinGyroStatus as O};
    match status {
        G::Ready(_) | G::SelectDevice | G::Stale => None,
        G::Missing | G::NoSensor | G::SensorOnly => match read()? {
            O::Waiting => Some(t!("Odin · Waiting for motion")),
            O::Reporting => Some(t!("Odin motion detected · No sensor timestamp")),
            O::Unavailable => Some(t!("Odin · Read unavailable")),
        },
    }
}

// The read-only summary is separate from the ordinary SDL edit chooser.
// Keep the producer's recent evidence in the active overview even while
// the game is busy; no sample, calibration, or output is requested here.
fn managed_motion_overview(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    observed:Option<&client::DetectionSnapshot>) -> Option<super::super::steam_ui::controller::OdinMotionOverview> {
    use super::super::steam_ui::controller::OdinMotionOverview;
    let snapshot=observed?;
    let scope=visit(bp,f,id)?;
    if !overview_interactive(bp,ui,f,id) || !ui.is_visible() || ui.opacity() < 0.99
        || bp.pin_modal_open() || bp.osk_open() || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open() || bp.is_lock_screen_active() || bp.guide_chord_sheet { return None; }
    let status=client::pads::gyro_overview(snapshot,bp.settings.layout.gyro_native_endpoint.as_ref());
    let mut managed=None;
    let label=managed_gyro_hint(&status,|| {
        managed=client::pads::odin_gyro_status();
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if managed.is_some(){100}else{300}));
        managed
    })?;
    let same_game=f.app.state.playing==Some(id) && bp.playback==super::super::Playback::Steam(id);
    let settings=odin_game_settings_proof(bp,ui,f,scope,managed?,same_game);
    let reason=if !same_game { t!("Start this game to configure Odin gyro as mouse.") }
        else if settings.is_some() { t!("Odin gyro as mouse") }
        else { t!("Input unavailable") };
    Some(OdinMotionOverview{status:label,reason,settings})
}

fn odin_motion_navigation_identity(scope:Visit,login:(u64,u64),game_instance:u64,
    playing_revision:u64,wake:u64,reader:Option<u64>,admitted:bool,
    status:client::pads::OdinGyroStatus)->Option<Id>{
    let generation=reader.filter(|g|*g!=0)?;
    if !admitted || status==client::pads::OdinGyroStatus::Unavailable
        || scope.owner==0 || scope.game==0 || login.0==0 || login.1==0
        || game_instance==0 || playing_revision==0 {return None;}
    Some(Id::unique(("odin-game-motion-settings",scope.owner,scope.game,scope.opened,login,
        game_instance,playing_revision,wake,generation)))
}

fn odin_game_settings_proof(bp:&BigPicture,ui:&Ui,f:&Frame,scope:Visit,
    status:client::pads::OdinGyroStatus,same_game:bool)->Option<Id> {
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    {
        // Mirror the existing Settings game-motion surface admission, plus
        // the actual current managed reader's source availability. The
        // Settings page owns enabling, calibration and all write rechecks.
        if !same_game || !bp.active || !bp.is_steam_skin() || f.app.state.launching.is_some()
            || !overview_interactive(bp,ui,f,scope.game)
            || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
            || f.app.resume.as_ref().is_some_and(|monitor|monitor.has_pending()) {return None;}
        let live=crate::bigpicture::quick_access::ManagedHudSession::current(f.app,bp.playback)?;
        if !super::super::menu::odin_motion_settings_origin_current(bp,&f.app.state,
            f.app.qam_identity_epochs(),ui.ctx().viewport_id(),scope.game){return None;}
        let login=catalog_login(f);
        let epochs=f.app.qam_identity_epochs();
        let wake=crate::odin_resume::recovery::global_wake_epoch();
        let revision=f.app.state.playing_revision;
        let reader=client::pads::odin_gyro_generation()?;
        let cfg=client::controller_settings();
        let admitted=cfg.families.generic && cfg.calibration.gyro_enabled
            && client::pads::odin_gyro_game_available(reader,(scope.owner,login.0,scope.game,revision));
        if crate::bigpicture::quick_access::ManagedHudSession::current(f.app,bp.playback)!=Some(live)
            || client::pads::odin_gyro_generation()!=Some(reader)
            || visit(bp,f,scope.game)!=Some(scope) {return None;}
        return odin_motion_navigation_identity(scope,login,epochs.1,revision,wake,Some(reader),admitted,status);
    }
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    { let _=(bp,ui,f,scope,status,same_game); None }
}

/// Consume the exact current painted navigation ticket, independently
/// reread the same active managed game and return its reader generation.
#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(super) fn odin_game_settings_activation(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    proof:Id,observed:Option<&client::DetectionSnapshot>)->Option<u64>{
    use super::super::steam_ui::controller;
    let opener=controller::odin_game_settings_id(id);
    let (row,Place::Page)=bp.focus.focused()? else {return None;};
    if bp.focus.current!=Some(opener) || bp.focus.moved || !f.view.contains_rect(row)
        || !controller::take_odin_game_settings_witness(ui,id,row,proof){return None;}
    let generation=client::pads::odin_gyro_generation().filter(|g|*g!=0)?;
    let observed=managed_motion_overview(bp,ui,f,id,observed)?;
    if observed.settings!=Some(proof) || client::pads::odin_gyro_generation()!=Some(generation){return None;}
    Some(generation)
}

// This is solely an explicit chooser-navigation identity, not an edit proof.
fn gyro_chooser_identity(status:&client::pads::GyroOverview,mut candidates:Vec<String>)->Option<String>{
    use client::pads::GyroOverview as G;
    if !matches!(status,G::SelectDevice|G::Stale)||candidates.is_empty(){return None;}
    candidates.sort_unstable();
    Some(format!("explicit-select:{candidates:?}"))
}

// The state and its qualification are produced together. A Ready endpoint
// denotes edit authorization only, never live motion/calibration evidence.
fn gyro_overview_presentation(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    observed:Option<&client::DetectionSnapshot>,managed:Option<&'static str>)
    ->(String,Option<Id>,Option<&'static str>){
    use client::pads::GyroOverview as G;
    let passive=|label:&str,note:Option<&'static str>| (label.to_owned(),None,note);
    // This caller is the authenticated non-demo overview. The host supplies
    // None while its bounded detection burst has not settled, not a read error.
    let Some(snapshot)=observed else{return passive(t!("Checking…"),None);};
    let selected=bp.settings.layout.gyro_native_endpoint.as_ref();
    let status=client::pads::gyro_overview(snapshot,selected);
    let label=gyro_overview_state_label(&status,snapshot.controllers.is_empty());
    if let Some(current)=managed {return passive(current,Some(t!("Gyroscope inspection only")));}
    let Some(scope)=visit(bp,f,id)else{return passive(label,None);};
    if !overview_interactive(bp,ui,f,id)||overview_busy(f,id){
        let value=if matches!(status,G::Ready(_)){t!("Controller connected")}else{label};
        return passive(value,Some(t!("Read only")));
    }
    let login=catalog_login(f);
    let wake=ui.ctx().data(|d|d.get_temp::<Input>(Id::NULL)).as_ref().map(Input::stamp);
    let saved=client::app_binding(id);
    let stamp=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id));
    // Device labels/slots cannot grant authority. They only stabilize the
    // explicit-selection route against a different detected inventory.
    let mut roster:Vec<_>=snapshot.controllers.iter().map(|p|
        (p.id.as_str(),p.backend,p.vendor_id,p.product_id,p.slot,p.has_gyro)).collect();
    roster.sort_unstable();
    let (label,identity)=match &status{
        G::Ready(endpoint)=>{
            let display=display_context(bp,ui,f,scope,&saved,bp.settings.layout.native_endpoint.as_ref());
            let Some(ctx)=display.ready()else{return passive(display.caption(),None);};
            if ctx.browse_default {return passive(t!("Controller connected"),Some(t!("Read only")));}
            let Some(install)=ctx.install.as_ref()else{return passive(label,None);};
            let Some(identity)=client::pads::scoped_gyro_editor_scope(scope.owner,ctx.actor_login,id,&saved,&ctx.digest,&install.path,endpoint)
                else{return passive(label,None);};
            let Ok(record)=overview_config_readback(id)else{return passive(t!("Readback unavailable"),None);};
            let cfg=record.unwrap_or_default();
            let Some(identity)=gyro_scope::scope_for_document(identity,&ctx.document,&cfg)else{return passive(label,None);};
            let Some(mode)=scoped_gyro_saved(&cfg,id,Some(&identity))else{return passive(label,None);};
            (gyro_scope::overview_saved_label(mode,&identity,&cfg,id),serde_json::to_string(&identity).ok())
        }
        G::SelectDevice | G::Stale=>{
            // Qualify only navigation to the real chooser. A stale selection
            // remains stale until a new explicit choice; no write or fallback.
            let candidates=selectable_gyro_endpoints(snapshot).into_iter()
                .map(|(endpoint,_)|format!("{endpoint:?}")).collect::<Vec<_>>();
            (label.to_owned(),gyro_chooser_identity(&status,candidates))
        },
        _=>return passive(label,None),
    };
    let Some(identity)=identity else{return (label,None,None);};
    if stamp!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id)) || login!=catalog_login(f)
        || visit(bp,f,id)!=Some(scope)||client::app_binding(id)!=saved{return passive(t!("Input unavailable"),None);}
    let proof=Id::unique(("w50-gyro-overview",(scope.owner,scope.game,scope.opened),login,format!("{wake:?}"),stamp,
        format!("{status:?}"),format!("{selected:?}"),roster,identity,label.as_str()));
    (label,Some(proof),None)
}

/// The selection preference / inspected view / runtime publication can all
/// exist without the current saved file. Reread the actual explicit document
/// here; never retain the editor's draft, its ACK, or a guessed built-in.
fn saved_layout_readback(
    bp: &BigPicture, ui: &Ui, f: &Frame, scope: Visit, ctx: &DisplaySnapshot,
) -> Option<super::super::steam_ui::controller::ControllerSavedLayout> {
    use super::super::steam_ui::controller::{
        ControllerSavedLayout, RuntimeActionFacts, RuntimeLayoutFacts, SavedLayoutOrigin,
    };
    use super::super::system::family_pin::RestrictedSurface;
    let allowed = || overview_interactive(bp, ui, f, scope.game)
        && !bp.is_surface_pin_restricted(RestrictedSurface::Settings)
        && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && visit(bp, f, scope.game) == Some(scope);
    let make_origin = |install: Option<&super::controller_view::SelectedInstallation>,
        actor_login, login, preferences, revision, root, choice, digest| SavedLayoutOrigin {
        owner: scope.owner, app: scope.game, visit: scope.opened, actor_login, login,
        preferences, revision, root, selected_copy: install.map(|entry| entry.path.clone()),
        choice, digest,
    };
    if !allowed() || ctx.ui_login == 0 || ctx.revision == 0 || ctx.root.as_os_str().is_empty()
        || !(is_file_layout(&ctx.choice) || matches!(&ctx.choice, BindingChoice::LocalFile(_)))
    {
        return None;
    }
    let account = model::account_id(scope.owner);
    let document=ctx.shared_document.clone();
    let digest=ctx.digest.clone();
    let source = make_origin(ctx.install.as_ref(), ctx.actor_login, ctx.ui_login, ctx.preferences,
        ctx.revision, ctx.root.clone(), ctx.choice.clone(), digest);
    let runtime = (ctx.actor_login != 0
        && bp.playback == super::super::Playback::Steam(scope.game)
        && f.app.state.playing == Some(scope.game)
        && f.app.state.playing_revision != 0
        && f.app.state.launching.is_none()
        // The signed runtime getter does not expose the launch's install path.
        // Do not attribute its receipt to a different selectable copy.
        && ctx.install.is_some()
        && f.app.local.games.iter().filter(|g| g.app_id == scope.game).take(2).count() == 1)
        .then(|| {
            let device = ctx.device.as_ref()?;
            let generation = client::ActionSetSummary::input_action_device_generation(&device.id)?;
            let receipt = client::ActionSetSummary::input_action_readout(
                scope.game, account, ctx.revision, &ctx.digest, generation,
            )?;
            let observed = client::poll_controllers();
            if observed.controllers.iter().filter(|pad|CalDevice::from_pad(pad).as_ref()==Some(device)).count()!=1
                || client::ActionSetSummary::input_action_device_generation(&device.id) != Some(generation)
            {
                return None;
            }
            Some(RuntimeLayoutFacts {
                native: receipt.native.map(|r| RuntimeActionFacts { set: r.set, layers: r.layers }),
                legacy: receipt.legacy.map(|r| RuntimeActionFacts { set: r.set, layers: r.layers }),
                virtual_kernel_write: receipt.virtual_output_verified,
            })
        }).flatten();
    let install = super::controller_view::selected_installation(bp, f, scope.game);
    let current = make_origin(install.as_ref(),
        if f.app.state.online() { f.app.state.launch_epoch } else { 0 },
        f.app.qam_identity_epochs().0, client::preferences_revision(),
        client::ActionSetSummary::selection_revision(scope.game), f.app.local.steam_root.clone(),
        client::app_binding(scope.game), ctx.digest.clone());
    if !allowed() || install != ctx.install || source != current {
        return None;
    }
    Some(ControllerSavedLayout { current, source, document, runtime })
}

#[test]
fn w33_axis_choices_preserve_other_axes_and_native_modes(){
    let original=ScopedAxisTuning{right_stick_gain_pct:83,right_pad_gain_pct:133,right_stick_invert_y:true,..Default::default()};
    let (labels,current)=AxisField::StickGain.options(original);
    assert_eq!(&labels[current],"83%");
    let next=AxisField::StickGain.next(original,0).unwrap();
    assert_eq!(next.right_stick_gain_pct,25);
    assert_eq!(next,ScopedAxisTuning{right_stick_gain_pct:25,..original});
    let next=AxisField::PadInvert.next(original,1).unwrap();
    assert_eq!(next,ScopedAxisTuning{right_pad_invert_y:true,..original});
    assert!(AxisField::StickInvert.next(original,2).is_none());
    for field in [AxisField::StickGain,AxisField::PadGain]{
        let (values,_)=field.options(original);assert_eq!(values.len(),176);
        for value in [25,100,137,200]{
            let index=field.index_for(value).unwrap();
            assert_eq!(values[index],format!("{value}%"));
            let next=field.next(original,index).unwrap();
            assert_eq!(field.gain(next),value);
            assert_eq!(next,if field==AxisField::StickGain{
                ScopedAxisTuning{right_stick_gain_pct:value,..original}
            }else{ScopedAxisTuning{right_pad_gain_pct:value,..original}});
        }
        assert!(field.index_for(24).is_none()&&field.index_for(201).is_none());
    }
    let next=AxisField::StickInvert.next(original,0).unwrap();
    assert_eq!(next,ScopedAxisTuning{right_stick_invert_y:false,..original});
    for state in [DisplayState::Checking,DisplayState::Missing,DisplayState::Failed]{
        let blocked=ControllerQuickAxes::blocked(state.caption());
        assert!(blocked.value(AxisField::StickGain).is_none());
        assert_eq!(blocked.reason(AxisField::StickGain),state.caption());
    }
}

/// For the next scoped quick settings UI: capture only at explicit review,
/// never as implicit write/readback on every paint. Keep the actual copy,
/// login/visit, document, endpoint and whole expected saved record private.
pub(super) struct ScopedAxisEdit {
    visit:Visit,scope:serde_json::Value,endpoint:NativeEndpoint,
    stamp:(u64,u64,u64,u64),gyro:bool,
    gyro_caps:Option<client::pads::GyroEditorCapabilities>,
    gyro_targets:Vec<serde_json::Value>,
    expected:GameControllerConfig,pub tuning:ScopedAxisTuning,
}
pub(super) fn scoped_axis_tuning_read(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    device:Option<&NativeEndpoint>)->Option<ScopedAxisEdit>{
    scoped_axis_tuning_read_domain(bp,ui,f,id,device,false)
}
fn scoped_axis_tuning_read_domain(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    device:Option<&NativeEndpoint>,gyro:bool)->Option<ScopedAxisEdit>{
    if !overview_interactive(bp,ui,f,id) || overview_busy(f,id){return None;}
    let visit=visit(bp,f,id)?;
    let stamp=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id));
    let snap=client::poll_controllers();
    let endpoint=if gyro{
        selected_gyro_endpoint(&snap,device.or(bp.settings.layout.gyro_native_endpoint.as_ref()))?
    }else{selected_endpoint(&snap,device.or(bp.settings.layout.native_endpoint.as_ref()))?};
    let saved=client::app_binding(id);
    let expected=controller_config(id);
    if read_controller_config_strict(&controller_config_path()).ok()?.get(id)!=expected{return None;}
    let roster=device_roster()?;
    let (scope,gyro_targets)=if gyro{gyro_ui_scopes(bp,f,visit,&saved,&endpoint)?}
        else{(native_ui_scope(bp,f,visit,&saved,&expected,&roster,Some(&endpoint))?,vec![])};
    let tuning=NativeAxisGroup::desired(id,&expected.native_axes,&scope)?;
    if stamp!=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
        client::ActionSetSummary::selection_revision(id)){return None;}
    let gyro_caps=if gyro{Some(client::pads::gyro_editor_capabilities(&endpoint)?)}else{None};
    Some(ScopedAxisEdit{visit,scope,endpoint,stamp,gyro,gyro_caps,gyro_targets,expected,tuning})
}
pub(super) fn scoped_axis_tuning_compare_write(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    selected:Option<&NativeEndpoint>,ticket:&ScopedAxisEdit,next:ScopedAxisTuning)->bool{
    scoped_axis_tuning_guarded_write(bp,ui,f,id,selected,ticket,next,||true)
}
#[allow(clippy::too_many_arguments)]
fn scoped_axis_tuning_guarded_write(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,
    selected:Option<&NativeEndpoint>,ticket:&ScopedAxisEdit,next:ScopedAxisTuning,proof:impl Fn()->bool)->bool{
    if !proof(){return false;}
    // Re-read the caller's CURRENT endpoint selection, not the old ticket's
    // selected device; a user selecting B while A's review is open revokes A.
    let Some(mut current)=scoped_axis_tuning_read_domain(bp,ui,f,id,selected,ticket.gyro)else{return false;};
    // Reconstruct the target from the *fresh* base, document and endpoint.
    if current.scope!=ticket.scope && !gyro_scope::pick(&mut current,&ticket.scope){return false;}
    if current.visit!=ticket.visit || current.scope!=ticket.scope || current.expected!=ticket.expected
        || current.endpoint!=ticket.endpoint || current.stamp!=ticket.stamp || current.tuning!=ticket.tuning
        || current.gyro_caps!=ticket.gyro_caps || !next.valid() || (ticket.gyro && !gyro_scope::can_write(&current,next)){return false;}
    let mut store=controller_config_store().lock().unwrap_or_else(|e|e.into_inner());
    if store.get(id)!=ticket.expected{return false;}
    let mut cfg=ticket.expected.clone();
    if !NativeAxisGroup::set(id,&mut cfg.native_axes,&ticket.scope,ticket.tuning,next){return false;}
    if cfg==ticket.expected{return true;}
    if !store.games.contains_key(&id){cfg.action_set_only=true;}
    let mut candidate=store.clone();
    if !candidate.set(id,cfg){return false;}
    let path=controller_config_path();
    if commit_controller_config_guarded_at(&path,&store,&candidate,proof).is_err(){return false;}
    if !NativeAxisGroup::readback(&path,id,&candidate.games[&id].native_axes){
        let _=commit_controller_config_at(&path,&candidate,&store);return false;
    }
    *store=candidate;true
}

/// Target only the values this runtime accepts. Legacy stored values remain untouched
/// until that particular binding is actually edited.
const OVERVIEW_PADDLE_ACTIONS: [&str; 7] = ["Unbound", "A", "B", "X", "Y", "L3", "R3"];

#[derive(Clone, Copy)]
enum OverviewEdit { Paddle(usize, usize), ToggleExtendedButtons(bool) }

fn save_overview_choice(
    store: &mut GameControllerConfigStore, id: AppId, edit: OverviewEdit,
    write: impl FnOnce(&GameControllerConfigStore) -> std::io::Result<()>,
) -> bool {
    if id == 0 { return false; }
    let old = store.get(id);
    let mut cfg = old.clone();
    match edit {
        OverviewEdit::ToggleExtendedButtons(expected) if cfg.extended_buttons_enabled == expected =>
            cfg.extended_buttons_enabled = !expected,
        OverviewEdit::Paddle(slot, index) if cfg.extended_buttons_enabled && slot < 3 && index < OVERVIEW_PADDLE_ACTIONS.len() => {
            let binding = match slot {
                0 => &mut cfg.back_paddles.l4,
                1 => &mut cfg.back_paddles.r4,
                _ => &mut cfg.back_paddles.l5,
            };
            *binding = OVERVIEW_PADDLE_ACTIONS[index].to_owned();
        }
        _ => return false,
    }
    if cfg == old { return true; }
    cfg.action_set_only = false;
    let mut next = store.clone();
    if !next.set(id, cfg) || write(&next).is_err() { return false; }
    *store = next;
    true
}

fn update_overview_choice(id: AppId, edit: OverviewEdit, reviewed: &Option<GameControllerConfig>) -> bool {
    let mut store = controller_config_store().lock().unwrap_or_else(|e| e.into_inner());
    if saved_record_from(&store, id).ok().as_ref() != Some(reviewed) { return false; }
    let expected=store.clone();
    save_overview_choice(&mut store,id,edit,|next|commit_controller_config_at(&controller_config_path(),&expected,next))
}

fn overview_busy(f: &Frame, id: AppId) -> bool {
    f.app.state.playing == Some(id) || f.app.state.launching == Some(id) || f.app.state.download_held(id)
}

pub(super) fn overview_control(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId,
    action: super::super::steam_ui::controller::ControllerOverviewAction,
) {
    use super::super::steam_ui::controller::{self, ControllerOverviewAction as Action};
    let Some(scope) = visit(bp, f, id) else { return; };
    if !interactive(bp, ui) || bp.focus.moved { return; }
    if matches!(action, Action::ToggleExtendedButtons(_) | Action::OpenPaddle(..))
        && overview_config_readback(id).is_err() { return; }
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    if input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp)) { return; }
    if !matches!(action, Action::OpenOverviewHelp) && overview_busy(f, id) {
        f.actions.push(extensions::Action::Toast(t!("Game is busy").into()));
        return;
    }
    if let Action::ReviewAxis{field,proof,proposed}=action{
        let opener=controller::overview_axis_id(id,field);
        let Some((card,Place::Page))=bp.focus.focused()else{return;};
        if !client::STANDALONE_ARM || bp.focus.current!=Some(opener) || !f.view.contains_rect(card)
            || !axis_review_surface_ready(bp,ui)
            || !controller::take_overview_axis_witness(ui,id,field,proof,proposed,card){
            return;
        }
        let saved=client::app_binding(id);
        let selected=bp.settings.layout.native_endpoint.clone();
        let Some(ticket)=scoped_axis_tuning_read(bp,ui,f,id,selected.as_ref())else{
            f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));return;
        };
        if (field.is_pad()&&!axis_pad_capable(&ticket.endpoint))
            || axis_paint_proof(ticket.visit,&ticket.scope,&ticket.endpoint,ticket.stamp,ticket.tuning)!=Some(proof){
            f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));return;
        }
        let proposal=if let Some(value)=proposed{
            let Some(index)=field.index_for(value)else{return;};
            if field.next(ticket.tuning,index).is_none(){return;}Some(index)
        }else{None};
        let Some(mut review)=ConfigReview::capture(ReviewKind::Axis(field),ReviewOrigin::OverviewAxis(field),
            scope,&saved,bp,f,Some(&ticket.endpoint))else{return;};
        if review.expected!=ticket.expected || review.native_scope.as_ref()!=Some(&ticket.scope){return;}
        review.axis_ticket=Some(ticket);
        let root=f.app.local.steam_root.clone();
        let picker=&mut bp.settings.layout;
        if picker.root!=root||picker.wake!=wake{*picker=Picker::default();}
        picker.root=root;picker.seen=ui.ctx().cumulative_frame_nr();picker.wake=wake;picker.pads=Some(bp.pads);
        picker.input_roster = Some(editor_input_roster(&client::poll_controllers()));
        picker.native_endpoint=selected;
        picker.selection.bind(scope,&saved);
        picker.overview_opener=Some(opener);picker.rear_anchor=None;picker.overview_r5=false;
        picker.switch(View::ConfigChoice);picker.config_review=Some(review);picker.overview_axis_proposal=proposal;
        bp.focus.current=None;bp.focus.moved=true;ui.ctx().request_repaint();return;
    }
    let edit = match action {
        Action::SelectActionSet(proof) => {
            let opener = controller::overview_action_set_id(id, proof);
            let Some(proof) = proof else {
                if ui.ctx().will_discard() || bp.pin_modal_open() || bp.osk_open()
                    || bp.cloud_conflict.is_open() || bp.activate_product.is_open() { return; }
                let saved = client::app_binding(id);
                let display = display_context(bp, ui, f, scope, &saved, bp.settings.layout.native_endpoint.as_ref());
                // A newly verified selectable set supersedes the recovery pill.
                if display.ready().is_some_and(|ctx| ctx.has_selectable()) { return; }
                let login = catalog_login(f);
                if login.0 == 0 || login.1 == 0 { return; }
                open_from_overview(bp, ui, f, id, opener, None, true);
                return;
            };
            let saved = client::app_binding(id);
            let selected = bp.settings.layout.native_endpoint.clone();
            let origin = ReviewOrigin::OverviewActionSet(proof);
            let Some(review) = ConfigReview::capture(ReviewKind::ActionSet, origin, scope, &saved,
                bp, f, selected.as_ref()).filter(|review| review.action_indices().len() == 1) else {
                f.actions.push(extensions::Action::Toast(t!("Saved selection unavailable").into()));
                return;
            };
            let root = f.app.local.steam_root.clone();
            let picker = &mut bp.settings.layout;
            if picker.root != root || picker.wake != wake { *picker = Picker::default(); }
            picker.root = root;
            picker.seen = ui.ctx().cumulative_frame_nr();
            picker.wake = wake;
            picker.pads = Some(bp.pads);
            picker.input_roster = Some(editor_input_roster(&client::poll_controllers()));
            picker.native_endpoint = selected;
            picker.selection.bind(scope, &saved);
            picker.overview_opener = Some(opener);
            picker.rear_anchor = None;
            picker.overview_r5 = false;
            picker.switch(View::ConfigChoice);
            picker.config_review = Some(review);
            bp.focus.current = None;
            bp.focus.moved = true;
            ui.ctx().request_repaint();
            return;
        },
        Action::ToggleExtendedButtons(expected) => {
            let opener = controller::overview_extended_buttons_id(id);
            let Some((rect, Place::Page)) = bp.focus.focused() else { return; };
            if bp.focus.current != Some(opener) || !f.view.contains_rect(rect) { return; }
            let Ok(record) = overview_config_readback(id) else { return; };
            let snapshot = client::poll_controllers();
            let quick = overview_summary_scoped(bp, ui, f, id, Some(&snapshot));
            if !controller::take_overview_toggle_witness(ui, id, rect, expected, &snapshot, &quick)
                || overview_config_readback(id).ok().as_ref() != Some(&record) { return; }
            Some((OverviewEdit::ToggleExtendedButtons(expected), record))
        },
        _ => None,
    };
    if let Some((edit, reviewed)) = edit {
        let save = || update_overview_choice(id, edit, &reviewed);
        let ok = match (input.as_ref(), wake) {
            (Some(source), Some(stamp)) => source.if_current(stamp, save).unwrap_or(false),
            (None, None) => save(),
            _ => false,
        };
        if !ok {
            f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
        } else if matches!(edit, OverviewEdit::ToggleExtendedButtons(_)) {
            f.actions.push(extensions::Action::Toast(t!("Saved. Applies the next time this game starts.").into()));
        }
        if matches!(edit, OverviewEdit::ToggleExtendedButtons(_)) {
            bp.focus.current = Some(controller::overview_extended_buttons_id(id));
            bp.preferred = bp.focus.current;
            bp.focus.moved = true;
        }
        ui.ctx().request_repaint();
        return;
    }
    if matches!(action, Action::OpenPaddle(..)) && !controller_config(id).extended_buttons_enabled { return; }
    if let Action::OpenOverviewGyro(proof)=action && client::STANDALONE_ARM {
        let opener=controller::overview_gyro_id(id);
        let Some((choice,Place::Page))=bp.focus.focused()else{return;};
        if bp.focus.current!=Some(opener)||!f.view.contains_rect(choice)
            ||!controller::take_overview_gyro_witness(ui,id,choice,proof){return;}
        // Commit/open independently revalidates the exact live endpoint,
        // generation, account, visit, saved binding and explicit-selection
        // route the renderer qualified. Contention or change is not success.
        let fresh=client::poll_controllers();
        if gyro_overview_presentation(bp,ui,f,id,Some(&fresh),None).1!=Some(proof){
            f.actions.push(extensions::Action::Toast(t!("Input unavailable").into()));return;
        }
        // The existing picker preserves same-scope explicit selections and
        // asks for a new choice when stale. Its root/wake reset must still
        // retire the entire previous picker rather than restore an old ticket.
        open_from_overview(bp,ui,f,id,opener,Some(ControllerBindingSection::Gyro),false);
        return;
    }
    let mut motion = None;
    let (view, opener, r5, rear_anchor) = match action {
        Action::OpenOdinMotionTest(proof) => {
            let opener = controller::odin_test_id(id);
            let Some((card, Place::Page)) = bp.focus.focused() else { return; };
            if bp.focus.current != Some(opener) || !f.view.contains_rect(card)
                || !controller::take_odin_test_witness(ui, id, card, proof) { return; }
            let Some((now, generation)) = odin_motion_ticket(bp, ui, f, id, &client::poll_controllers())
                else { return; };
            if proof != now { return; }
            motion = Some(OdinMotion::new(generation, catalog_login(f), client::pads::odin_gyro_end_test));
            (View::OdinMotion, opener, false, None)
        }
        Action::OpenOverviewHelp => (View::OverviewHelp, controller::overview_help_id(id), false, None),
        Action::OpenOverviewGyro(_) => (View::OverviewGyro, controller::overview_gyro_id(id), false, None),
        Action::OpenPaddle(slot, source) => {
            use controller::PaddleSource;
            let Some(opener) = source.opener(id, slot) else { return; };
            // A real visible opener's registered focus rectangle must match
            // the reported source. Mouse/touch and A use the same owner.
            let Some((rect, Place::Page)) = bp.focus.focused() else { return; };
            if bp.focus.current != Some(opener) || !f.view.contains_rect(rect)
                || RearKey::at(slot).is_none() { return; }
            let snapshot = client::poll_controllers();
            let Ok(record) = overview_config_readback(id) else { return; };
            let selection_revision = client::ActionSetSummary::selection_revision(id);
            let preferences_revision = client::preferences_revision();
            let saved = client::app_binding(id);
            let fresh = overview_summary_scoped(bp, ui, f, id, Some(&snapshot));
            if !controller::take_overview_paddle_witness(ui, id, opener, rect, &snapshot, &fresh)
                || (matches!(source, PaddleSource::Subcommand | PaddleSource::Commands)
                    && fresh.r5_sub_proof.is_none()) { return; }
            let endpoint = bp.settings.layout.native_endpoint.as_ref();
            let cfg = record.clone().unwrap_or_default();
            let bank = displayed_rear_identity(bp, ui, f, scope, &saved, endpoint, &cfg);
            let Some(editor) = R5EditorScope::capture(scope, catalog_login(f), wake, &snapshot, endpoint)
                .map(|editor| editor.with_bank(bank.as_ref()))
                .filter(|editor| editor.same_config_scope(&saved, &cfg) && editor.owns_bank(&cfg, bank.as_ref()))
                else { return; };
            let devices = editor.devices.iter().map(|(d,_,_)| d.clone()).collect();
            // The independent read/selection must have survived the editor
            // capture too. Later editor writes still revalidate their own gate.
            if overview_config_readback(id).ok().as_ref() != Some(&record)
                || client::ActionSetSummary::selection_revision(id) != selection_revision
                || client::preferences_revision() != preferences_revision
                || client::app_binding(id) != saved { return; }
            let view = View::R5(overview_root_for(source));
            (view, opener, true, Some(RearOverviewAnchor { editor, visit: scope, wake, devices, slot, source }))
        },
        _ => return,
    };
    let root = f.app.local.steam_root.clone();
    let picker = &mut bp.settings.layout;
    if picker.root != root || picker.wake != wake { *picker = Picker::default(); }
    picker.root = root;
    picker.seen = ui.ctx().cumulative_frame_nr();
    picker.wake = wake;
    picker.pads = Some(bp.pads);
    picker.input_roster = Some(editor_input_roster(&client::poll_controllers()));
    picker.selection.bind(scope, &client::app_binding(id));
    picker.overview_opener = Some(opener);
    picker.rear_anchor = rear_anchor;
    picker.overview_r5 = r5;
    picker.odin_motion = motion;
    picker.r5_save_failed = false;
    picker.switch(view);
    // Avoid delivering the activation that opened the sheet to a choice row.
    bp.focus.current = None;
    bp.focus.moved = true;
    ui.ctx().request_repaint();
}

fn restore_template_focus(bp: &mut BigPicture, card: Id) {
    // The new view's epoch gives this card a new ID. Resolve it after registration
    // and let normal page focus reveal it without activating it on the Back frame.
    bp.focus.current = None;
    bp.focus.moved = true;
    bp.preferred = Some(card);
}

pub(super) fn prepare_overview_return(bp: &mut BigPicture, ui: &Ui, id: AppId) {
    use super::super::steam_ui::controller::choose_layout_id;
    if interactive(bp, ui) && std::mem::take(&mut bp.settings.layout.return_to_entry) {
        let mut opener = bp.settings.layout.overview_opener.take().unwrap_or_else(|| choose_layout_id(id));
        if matches!(bp.settings.layout.action_set_focus_return,Some((true,_))) {
            // The current overview summary can replace this safe choice with
            // a freshly proven same-source pill, never the captured write ID.
            opener=choose_layout_id(id);
        }
        if let Some(anchor) = bp.settings.layout.rear_anchor.take() {
            let wake = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL)).as_ref().map(Input::stamp);
            let roster = device_roster();
            opener = if anchor.visit.game == id && anchor.visit.opened == bp.page_since.to_bits()
                && anchor.current(anchor.visit, wake, roster.as_deref())
                && anchor.editor.same_config_scope(&client::app_binding(id), &controller_config(id))
                && r5_editor_devices(&client::poll_controllers()).as_ref() == Some(&anchor.editor.devices)
            {
                anchor.return_id(controller_config(id).extended_buttons_enabled).unwrap_or_else(|| choose_layout_id(id))
            } else { choose_layout_id(id) };
        }
        // Do not deliver the Back frame's pending press to the overview.
        bp.focus.current = None;
        bp.focus.moved = true;
        bp.preferred = Some(opener);
    }
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, rect: Rect) {
    if visit(bp, f, id).is_none() {
        return;
    }
    let entry_id = Id::unique(("layout-open", id));
    prepare_overview_return(bp, ui, id);
    let hit = layout_action_row(bp, ui, f, entry_id, rect,
        icons::CONTROLLER, t!("Local layouts"), "");
    if hit.activated {
        open_from_overview(bp, ui, f, id, entry_id, None, false);
    }
}

pub(super) fn open_from_overview(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, opener: Id,
    section: Option<ControllerBindingSection>, start_in_catalog: bool,
) {
    open_from_overview_bound(bp, ui, f, id, opener, section, start_in_catalog, None);
}

/// A selection made implicitly for a sole native pad must not follow a
/// replacement into the mapping editor. This handoff is not a write grant.
pub(super) fn open_mapping_from_device_gear(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, endpoint: &NativeEndpoint,
) {
    let snapshot = client::poll_controllers();
    if overview_selected_endpoint(bp, &snapshot).as_ref() != Some(endpoint) {
        f.actions.push(extensions::Action::Toast(t!("Controller-specific settings are unavailable.").into()));
        return;
    }
    let opener = super::super::steam_ui::controller::settings_id(id);
    open_from_overview_bound(bp, ui, f, id, opener, Some(ControllerBindingSection::Buttons), false,
        Some((endpoint, snapshot)));
}

fn open_from_overview_bound(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, opener: Id,
    section: Option<ControllerBindingSection>, start_in_catalog: bool,
    gear_device: Option<(&NativeEndpoint, client::DetectionSnapshot)>,
) {
    let Some(scope) = visit(bp, f, id) else { return };
    if bp.focus.moved || !interactive(bp, ui) {
        return;
    }
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    if input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp)) {
        return;
    }
    let root = f.app.local.steam_root.clone();
    let steam_skin = bp.is_steam_skin();
    let direct_view_catalog=steam_skin&&start_in_catalog&&section.is_none()
        && opener==super::super::steam_ui::controller::view_layout_id(id);
    let direct_overview_catalog=steam_skin&&start_in_catalog&&section.is_none()
        && (direct_view_catalog||opener==super::super::steam_ui::controller::overview_action_set_id(id,None));
    let login=catalog_login(f);
    if direct_overview_catalog&&(login.0==0||login.1==0){return;}
    if direct_view_catalog&&!view_browse_available(bp,ui,f,id){return;}
    let opener_scroll = if direct_overview_catalog { bp.scroller("page").pos.max(0.0) } else { 0.0 };
    if direct_overview_catalog {
        *bp.scroller("page") = Default::default();
        bp.focus.current = None;
        bp.focus.moved = true;
        bp.preferred = None;
    }
    let open_gyro = !client::STANDALONE_ARM && section == Some(ControllerBindingSection::Gyro)
        && bp.is_steam_skin() && !bp.in_game() && f.view.intersect(ui.clip_rect()).is_positive();
    let gyro_intro = open_gyro && controller_sheet_unit(bp, ui, f.view, f.s).is_some();
    let picker = &mut bp.settings.layout;
    if picker.root != root || picker.wake != wake {
        *picker = Picker::default();
    }
    if steam_skin {
        picker.overview_opener = Some(opener);
        picker.rear_anchor = None;
        picker.overview_r5 = false;
        picker.start_in_catalog = start_in_catalog;
        picker.overview_catalog_origin = None;
        picker.after_catalog_tab = None;
        if let Some(section) = section {
            picker.steam_section = section;
            picker.steam_nav_tab = Some(nav_tab_for_section(section));
        }
    }
    picker.root = root.clone();
    picker.seen = ui.ctx().cumulative_frame_nr();
    picker.wake = wake;
    picker.pads = Some(bp.pads);
    let snapshot = match gear_device {
        Some((endpoint, snapshot)) => {
            // Bind after any root/wake reset, against the very same readback.
            picker.native_endpoint = Some(endpoint.clone());
            snapshot
        }
        None => client::poll_controllers(),
    };
    picker.input_roster = Some(editor_input_roster(&snapshot));
    let saved = client::app_binding(id);
    picker.selection.bind(scope, &saved);
    picker.selection.items.clear();
    if direct_overview_catalog {
        picker.open_overview_catalog(scope, login, saved, opener_scroll, direct_view_catalog);
    }
    if open_gyro {
        picker.gyro_from_overview = true;
        picker.switch(if gyro_intro { View::GyroIntro } else { View::GyroChoices });
        ui.ctx().request_repaint();
        return;
    }
    picker.community_state = game_input::CommunityCache::NotLoaded;
    picker.load(ui.ctx(), move || scoped_items(&root, scope));
    ui.ctx().request_repaint();
}
fn with_settings<R>(
    f: &mut Frame, scope: Visit, op: impl FnOnce(&mut crate::builtin::settings::Settings) -> R,
) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: f.actions,
    };
    app.registry.with_ext::<crate::builtin::settings::Settings, _>("settings", env, |settings, ctx| {
        (ctx.state.steam_id == scope.owner && ctx.state.phase == client::state::Phase::LoggedIn)
            .then(|| op(settings))
    }).flatten()
}

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, id: AppId) -> Option<f32> {
    let mut picker = std::mem::take(&mut bp.settings.layout);
    // A worker may own the original bindings/config CAS lock during slow
    // disk staging. Resolve/paint this one private pending view before any
    // app_binding, config, display or native selection read on the UI.
    // Drop an old reply before touching the new editor, even if it has the
    // same action, field, controller and visible draft.
    if let Some(pending) = picker.private_save.take().filter(|pending| pending.owns_editor(&picker)) {
        let input=ui.ctx().data(|d|d.get_temp::<Input>(Id::NULL));
        let wake=input.as_ref().map(Input::stamp);
        let active=visit(bp,f,id).is_some_and(|scope|pending.current(bp,ui,f,scope,&picker))
            && picker.continuous(&f.app.local.steam_root,ui.ctx().cumulative_frame_nr(),wake)
            && !ui.input(|i|i.key_pressed(egui::Key::Escape));
        let mut saving=false;
        if !active {
            drop(pending);
            picker=Picker::retire_to_entry();
        }else if let Some(receipt)=pending.poll(ui.ctx()){
            let result=if matches!(receipt.result,PrivateSetResult::Rejected|PrivateSetResult::Unconfirmed)
                || pending.receipt_current(&receipt){receipt.result}else{PrivateSetResult::Unconfirmed};
            drop(pending);
            if let Some(mut edit)=picker.private_set_edit.take(){
                let mut finish=true;
                match result{
                    PrivateSetResult::Rejected=>{
                        edit.failure=Some(t!("Action set change not confirmed."));
                        edit.confirm_after=ui.ctx().cumulative_frame_nr();finish=false;
                    }
                    PrivateSetResult::Unconfirmed=>picker.private_set_status=Some(t!("Action set change not confirmed.")),
                    PrivateSetResult::AuthorSaved=>picker.private_set_status=Some(t!("Saved")),
                    PrivateSetResult::StartupSaved=>picker.private_set_status=Some(t!("Saved")),
                    PrivateSetResult::Saved{key,selected}=>{
                        picker.private_set_status=Some(if selected{t!("Action set saved.")}else{t!("Action set saved; selection unavailable.")});
                        edit.op=PrivateSetOperation::Rename(key);
                    }
                }
                if finish{
                    let opener=match edit.op{
                        PrivateSetOperation::Author(author)=>
                            PrivateSetOperation::Author(author.after_saved(&edit.source.document)),
                        op=>op,
                    };
                    picker.switch(View::Browse);picker.private_set_return=Some(opener);
                }else{picker.private_set_edit=Some(edit);}
            }else{picker.switch(View::Browse);}
        }else{
            picker.private_save=Some(pending);saving=true;
        }
        bp.focus.take_press();bp.focus.moved=true;
        let mut y=top+12.0*f.s;
        if saving{
            heading(ui,f,&mut y,t!("Saving…"));
        }else{ui.ctx().request_repaint();}
        bp.bg_want=Some(id);bp.settings.layout=picker;
        return Some(f.view.height());
    }
    // A retired job may still be inside an already-entered system call.
    // Do not re-enter the same controller read while it holds the old CAS,
    // and do not claim that it saved or can be repeated.
    if personal_save::busy() && !picker.personal_rename.as_ref().is_some_and(personal_save::PersonalRename::pending)
        && !picker.template_copy.as_ref().is_some_and(personal_save::TemplateCopy::pending) {
        let mut y=top+12.0*f.s;heading(ui,f,&mut y,t!("Checking layout"));
        bp.focus.take_press();bp.focus.moved=true;
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        bp.bg_want=Some(id);bp.settings.layout=picker;return Some(f.view.height());
    }
    if picker.view == View::Closed {
        if let Some(origin) = picker.overview_catalog_origin.take() {
            let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
            let wake = input.as_ref().map(Input::stamp);
            let current_scope = visit(bp, f, id).is_some_and(|scope| origin.current(scope, catalog_login(f)))
                && picker.root == f.app.local.steam_root && picker.wake == wake && interactive(bp, ui)
                && input.as_ref().zip(wake).is_none_or(|(source, stamp)| source.accepts(stamp));
            let same_choice = current_scope && client::app_binding(id) == origin.saved;
            let browse_still_needed = same_choice && (origin.from_view || !display_context(bp,ui,f,origin.visit,&origin.saved,
                picker.native_endpoint.as_ref()).ready().is_some_and(|ctx|ctx.has_selectable()));
            if picker.return_to_entry && browse_still_needed {
                let scroll = bp.scroller("page");
                *scroll = Default::default();
                scroll.pos = origin.scroll;
                scroll.target = origin.scroll;
                ui.ctx().request_repaint();
            } else {
                // The old recovery pill may no longer exist after applying a
                // source, or another visit/login owns the page. No old bookmark.
                picker.overview_opener = None;
            }
        }
        bp.settings.layout = picker;
        return None;
    }
    // Never let a stale activation land on a controller-mode row underneath.
    let Some(scope) = visit(bp, f, id) else { return Some(0.0) };
    let saved = client::app_binding(id);
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    let login = catalog_login(f);
    if picker.selection.bind(scope, &saved)
        || picker.overview_catalog_origin.as_ref().is_some_and(|origin| !origin.current(scope, login))
        || picker.editor_catalog_origin.as_ref().is_some_and(|origin| !origin.current(scope, login))
        || picker.catalog_opener.as_ref().is_some_and(|opener| !opener.current(scope, login))
        || picker.return_catalog.as_ref().is_some_and(|opener| !opener.current(scope, login))
        || picker.template_opener.as_ref().is_some_and(|opener| !opener.current(scope, login))
        || picker.return_template_opener.as_ref().is_some_and(|opener| !opener.current(scope, login))
        || picker.preview_origin.as_ref().is_some_and(|origin| !origin.current(scope, login, picker.selection.preview.as_ref()))
        || !picker.continuous(&f.app.local.steam_root, ui.ctx().cumulative_frame_nr(), wake)
        || input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp))
    {
        bp.settings.layout = Picker::retire_to_entry();
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    if !interactive(bp, ui) {
        picker.interrupt();
        bp.settings.layout = picker;
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    if picker.view == View::Templates && std::mem::take(&mut picker.catalog_refresh_pending) {
        // Re-read the local catalog before a new gesture can act on the
        // returned item; retain its identity, not its old row number.
        picker.after_catalog_tab = Some(picker.choose_tab);
        picker.reload_catalog(ui.ctx(), &f.app.local.steam_root, scope);
        bp.settings.layout = picker;
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    let before = picker.epoch;
    let read_only_scope = super::controller_view::live_origin(bp, ui, f, id);
    let sampled_snapshot=client::poll_controllers();
    let pad_neutral=(bp.pads==0||!sampled_snapshot.controllers.is_empty())
        && command_editor::face_neutral(sampled_snapshot.controllers.iter().map(|pad|(pad.live.raw_buttons,pad.live.buttons)));
    let sampled_roster = editor_input_roster(&sampled_snapshot);
    let old_view = picker.view;
    let devices_changed = picker.sync_device_roster(bp.pads, sampled_roster);
    let input_frame = ui.ctx().cumulative_frame_nr();
    if devices_changed {
        picker.device_transition_frame = Some(input_frame);
        // A new epoch still retires old presses and pending writes. Restore
        // only a formerly focused selector row for the same live connection.
        let restored = (old_view == View::Browse && picker.view == View::Browse
            && f.is_steam_skin() && sampled_snapshot.controllers.len() > 1).then(|| {
            let full = uses_full_steam_editor(bp,ui,f);
            let gyro = client::STANDALONE_ARM && if full {
                picker.steam_nav_tab.unwrap_or_else(||nav_tab_for_section(picker.steam_section))
                    == cfg_paint::ConfiguratorNavTab::Gyro
            } else {
                picker.steam_section == ControllerBindingSection::Gyro
            };
            let endpoint = if gyro {picker.gyro_native_endpoint.as_ref()} else {picker.native_endpoint.as_ref()}?;
            let current = if gyro {selected_gyro_endpoint(&sampled_snapshot,Some(endpoint))}
                else {selected_endpoint(&sampled_snapshot,Some(endpoint))};
            let row = |epoch| device_selection_id(scope,epoch,full,gyro,endpoint.id(),endpoint.generation());
            rekey_same_device_row(bp.focus.current,row(before),row(picker.epoch),endpoint,current.as_ref())
        }).flatten();
        bp.focus.take_press();
        bp.focus.current = None;
        bp.focus.moved = true;
        bp.preferred = restored;
        ui.ctx().request_repaint();
    }
    if let Some(anchor) = picker.r5_editor_opener.as_ref().or(picker.r5_editor_return.as_ref()) {
        let current = R5EditorScope::capture(
            scope, login, wake, &client::poll_controllers(), picker.native_endpoint.as_ref(),
        ).map(|editor| editor.with_bank(anchor.scope.rear_bank.as_ref()));
        let full = uses_full_steam_editor(bp, ui, f);
        let surface_ok = match anchor.origin {
            None => full,
            Some(ReviewOrigin::Row(..)) => f.is_steam_skin() && !full,
            Some(ReviewOrigin::Stage(_)) => !f.is_steam_skin(),
            _ => false,
        };
        if devices_changed || current.as_ref() != Some(&anchor.scope) || !surface_ok {
            picker.interrupt();
            bp.focus.take_press();
            bp.focus.current = None;
            bp.focus.moved = true;
            bp.settings.layout = picker;
            ui.ctx().request_repaint();
            return Some(0.0);
        }
    }
    if let Some(anchor) = &picker.rear_anchor {
        let current = R5EditorScope::capture(scope, login, wake, &client::poll_controllers(), picker.native_endpoint.as_ref())
            .map(|editor| editor.with_bank(anchor.editor.rear_bank.as_ref()));
        if current.as_ref() != Some(&anchor.editor) {
            picker.rear_anchor = None;
            picker.overview_opener = None;
            picker.interrupt();
            bp.focus.current = None;
            bp.focus.moved = true;
            bp.settings.layout = picker;
            ui.ctx().request_repaint();
            return Some(0.0);
        }
        // A disabled extended mapping is rejected by R5EditorScope::capture above.
    }
    if picker.overview_r5 && overview_busy(f, id) {
        picker.interrupt();
        bp.settings.layout = picker;
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    if matches!(picker.view, View::Keep(_)) {
        let pending = with_settings(f, scope, |settings| settings.pending_auto_apply(scope.owner, id)).flatten();
        picker.review_keep(pending);
    }
    let s = f.s;
    let mut y = top + 12.0 * s;
    let step = 58.0 * s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let rect = |y| Rect::from_min_size(pos2(left, y), vec2(width, step - 6.0 * s));
    let epoch = picker.epoch;
    let first_view_frame = picker.displayed.replace(epoch) != Some(epoch);
    let r5_ready = picker.r5_editor_navigation_ready(input_frame);
    if !r5_ready {
        bp.focus.take_press();
        bp.focus.moved = true;
        ui.ctx().request_repaint();
    }
    let mut ready = r5_ready && !first_view_frame && !bp.focus.moved
        && picker.device_transition_frame != Some(input_frame);
    // A pointer held across a reviewed set/record transition must drain
    // through its release, including frames beyond the first-view fence.
    if picker.review_contact_retired {
        let (blocked,retired)=ui.input(|i|community_browse::review_contact_fence(
            picker.review_contact_retired,i.pointer.primary_down(),i.pointer.primary_pressed(),i.pointer.primary_released()));
        picker.review_contact_retired=retired;
        if blocked {
            ready=false;
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    // An author return is focus-only until the real current row has been
    // resolved and the old face/keyboard/contact input has drained. A fresh
    // B still follows Picker::back, independently of this confirm gate.
    let author_return=matches!(&picker.private_set_return,
        Some(PrivateSetOperation::Author(_)|PrivateSetOperation::Rename(_)|PrivateSetOperation::Add));
    if picker.view==View::Browse && (author_return||picker.private_return_drain){
        if author_return && !uses_full_steam_editor(bp,ui,f) {
            picker.private_set_return=None;
            picker.private_return_drain=true;
        }
        let (neutral,_)=command_editor::raw_neutral(ui,pad_neutral);
        ready=false;
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        if !author_return && neutral && ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard(){
            picker.private_return_drain=false;
            ui.ctx().request_repaint();
        }else{
            // Bounded repaint while the real pending/held return drains;
            // no synthetic press or scroll target can grant activation.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(35));
        }
    }
    let personal_view = matches!(picker.view, View::TemplatePreview(_) | View::PersonalTemplates);
    let wants_personal_display = matches!(picker.view, View::PersonalTemplates)
        || matches!(picker.view, View::TemplatePreview(template) if snapshot_template_supported(template));
    let mut personal_ready = false;
    let mut personal_first_ready = false;
    let mut personal_checking = false;
    let mut retire_personal = personal_view && !personal_template_surface(bp,ui,f,scope);
    if wants_personal_display && !retire_personal {
        let turn=*picker.personal_display_turn.get_or_insert_with(||next_personal_display_turn(ui.ctx()));
        let key=display_key_for(bp,f,scope,&saved,picker.native_endpoint.as_ref(),Some(turn));
        // A changed key (even before the first job completed) never transfers
        // the pending selection/gesture to the replacement controller/source.
        retire_personal=picker.personal_display_key.as_ref().is_some_and(|old|
            key.as_ref().is_none_or(|next|!old.same_personal_domain(next)));
        if !retire_personal {
            picker.personal_display_key=key.clone();
            let state=display_context_for(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref(),Some(turn),key);
            personal_checking=matches!(&state,DisplayState::Checking);
            if let Some(proof)=state.ready().and_then(|snapshot|snapshot.personal.as_ref()){
                personal_ready=picker.accept_personal_projection(proof);
                retire_personal=!personal_ready;
            }else if !personal_checking && picker.personal_proof.is_some(){
                retire_personal=true;
            }
        }
        personal_first_ready=personal_ready && !picker.personal_projection_visible;
        picker.personal_projection_visible=personal_ready;
        if personal_first_ready{
            // A press from the waiting/retired geometry must not activate the
            // first newly available row. The next actual gesture still goes
            // through the strict current proof and existing hit guard.
            ready=false;
            bp.focus.take_press();
            bp.focus.moved=true;
            ui.ctx().request_repaint();
        }
    }
    if retire_personal {
        // A source change is not an implicit selection on the new controller.
        // Re-enter the chooser; require a fresh card/record activation.
        picker.retire_personal_navigation();
        picker.switch(View::Templates);
        picker.choose_tab = 0;
        bp.focus.take_press();
        bp.focus.current = None;
        bp.focus.moved = true;
        bp.settings.layout = picker;
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    let wants_personal_proof = matches!(picker.view, View::KeyBinding(..) | View::CachedCommunity);
    if first_view_frame && wants_personal_proof && picker.personal_proof.is_none() {
        picker.personal_proof = PersonalProof::read(bp, f, scope, &saved, picker.native_endpoint.as_ref()).map(std::sync::Arc::new);
        if matches!(picker.view, View::KeyBinding(..)) && picker.personal_edit.is_none() {
            // The automatic choice may resolve a real installed document, not
            // the synthetic default returned by the older editor initializer.
            if let Some(proof) = picker.personal_proof.as_ref() {
                picker.key_base = Some(proof.document.clone());
                picker.key_draft = picker.key_base.clone();
            }
        }
    }
    let chooser_evidence = if picker.view == View::Templates {
        chooser_evidence(bp, ui, f, &mut picker, scope, &saved)
    } else { ChooserEvidence::default() };
    let key = |slot: usize| Id::unique(("bp-local-layout", scope.owner, id, scope.opened, epoch, slot));
    if picker.view == View::OdinMotion {
        // The roster refresh above already keeps the UI reader active.
        // No sample demand survives a closed, interrupted or replaced picker.
        let screen = f.view.intersect(ui.clip_rect());
        let live = !devices_changed && screen.is_positive() && odin_motion_surface(bp, ui, f, id)
            && picker.odin_motion.as_mut().is_some_and(|test| test.refresh(input_frame, login,
                client::pads::odin_gyro_generation, client::pads::odin_gyro_sample));
        let mut close = !live;
        if live && let Some(test) = picker.odin_motion.as_mut() {
            let state = client::pads::odin_gyro_calibration(test.generation, BiasAction::Inspect);
            let stable = test.inspect_bias(state);
            match draw_odin_motion(ui, &mut bp.focus, screen, s, key(0), ready && stable, test.rates, state) {
                MotionChoice::Stay => {}
                MotionChoice::Close => close = true,
                MotionChoice::Bias(command) => {
                    // No optimistic state. Re-read the generation-bound result on the next frame.
                    close = client::pads::odin_gyro_calibration(test.generation, command).is_none();
                    ui.ctx().request_repaint();
                }
            }
        }
        if close {
            if !live { picker.overview_opener = None; }
            picker.back();
            bp.focus.take_press();
            bp.focus.moved = true;
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        bp.settings.layout = picker;
        return Some(f.view.height());
    }
    // The Action Sets renderer will resolve its return against the already
    // admitted current display snapshot; do not spend the obsolete write ID.
    let action_tab=picker.steam_nav_tab.unwrap_or_else(|| nav_tab_for_section(picker.steam_section))
        == cfg_paint::ConfiguratorNavTab::ActionSets;
    let pending_action_return=matches!(picker.action_set_focus_return,Some((false,_)));
    let native_return=picker.native_command_return.take();
    let config_return = if let Some(witness)=native_return {
        picker.config_return=None;
        // This is a focus return, not a new activation or selection. Wait for
        // the same asynchronous checked display used by native card paint.
        let tab=picker.steam_nav_tab.unwrap_or_else(|| nav_tab_for_section(picker.steam_section));
        let endpoint=selected_endpoint(&sampled_snapshot,picker.native_endpoint.as_ref());
        let session=(f.app.state.launch_epoch,f.app.qam_identity_epochs().0);
        let full=uses_full_steam_editor(bp,ui,f);
        let same_domain=full && witness.visit==scope && witness.saved==saved && witness.session==session
            && endpoint.as_ref()==Some(&witness.endpoint)
            && native_touch_source_current(endpoint.as_ref(),witness.source);
        let display=same_domain.then(||display_context(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref()));
        picker.private_return_drain=true;
        ready=false;
        bp.focus.take_press();bp.focus.suppress_drawer_pointer();bp.focus.moved=true;
        if matches!(display,Some(DisplayState::Checking)) {
            picker.native_command_return=Some(witness);
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(35));
            None
        }else{
            let identity=display.as_ref().and_then(|d|d.ready()).and_then(|ctx|{
                if !editable_key_source(&saved) || ctx.scope.get("device").is_none()
                    || (client::STANDALONE_ARM && ctx.endpoint.is_none()){return None;}
                ctx.selected(&controller_config(id)).and_then(|i|ctx.identity(i)).or_else(||Some(ctx.scope.clone()))
            });
            let target=witness.target(scope,&saved,session,tab,identity.as_ref(),endpoint.as_ref(),epoch);
            let rail=full.then(||cfg_paint::ConfiguratorNavTab::ALL.iter().position(|&t|t==tab)
                .map(|tab_idx|Id::unique(("bp-steam-cfg-rail",scope.owner,id,scope.opened,epoch,tab_idx)))).flatten();
            ui.ctx().request_repaint();
            target.or(rail)
        }
    } else if pending_action_return && action_tab { None }
        else if pending_action_return {
            picker.action_set_focus_return=None;
            picker.config_return=None;
            None
        } else { picker.config_return.take().map(|origin| origin.id(scope, epoch)) };
    if let Some(target) = config_return { restore_template_focus(bp, target); }
    if picker.view == View::PrivateActionSetEdit {
        use crate::bigpicture::osk;
        let Some(mut edit) = picker.private_set_edit.take() else {
            picker.switch(View::Browse);
            bp.settings.layout = picker;
            return Some(0.0);
        };
        if !private_set_surface(bp, ui, f, scope)
            || display_key(bp, f, scope, &saved, picker.native_endpoint.as_ref()).as_ref() != Some(&edit.proof)
        {
            picker.switch(View::Browse);
            picker.private_set_return = Some(edit.op);
            picker.private_set_status = Some(t!("Settings changed or could not be saved. Go back and reopen."));
            bp.focus.moved = true;
            bp.focus.take_press();
            ui.ctx().request_repaint();
            bp.settings.layout = picker;
            return Some(f.view.height());
        }
        if edit.op == PrivateSetOperation::LegacyStartup {
            use cfg_paint::ControlVisualState as State;
            enum Intent { Choose(Option<String>), Save, Cancel }
            heading(ui, f, &mut y, t!("Legacy startup action set"));
            note(ui, f, &mut y, t!("Changes only the saved legacy startup mapping, not the running action set."));
            let original = private_startup_label(&edit.source, edit.source.document.custom_legacy_startup_set());
            note(ui, f, &mut y, &format!("{}: {}", t!("Saved"), original));
            if let Some(error) = edit.failure { note(ui, f, &mut y, error); }
            let can_confirm = action_set_editor::edit_can_confirm(ui, ready, edit.confirm_after);
            let mut intent = gap9::FrameChoice::Empty;
            for (choice, caption) in private_startup_options(&edit.source).unwrap_or_default() {
                let selected = choice == edit.startup_choice;
                let label = if selected { format!("{}: {caption}", t!("Selected")) } else { caption };
                let natural = rect(y);
                let text_width = (natural.width() - 20.0 * s).max(1.0);
                let text = cfg_paint::summary_text(ui.painter(), &label, text_width, 16.0 * s, f.t.text);
                let row = Rect::from_min_size(natural.min, vec2(natural.width(),
                    natural.height().max(text.size().y + 16.0 * s).max(paint::MIN_HIT_TARGET_PX)));
                let row_id = Id::unique(("bp-legacy-startup-option", scope.owner, scope.game, scope.opened, epoch, choice.as_deref()));
                let hit = bp.focus.item(ui, row_id, row, ui.clip_rect(), Place::Page);
                if hit.focused { bp.focus.hide_ring(); }
                let p = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()).intersect(f.view));
                let ink = cfg_paint::paint_control_plate(&p, row, if hit.focused { State::Focused } else { State::Normal }, s);
                let text = cfg_paint::summary_text(&p, &label, text_width, 16.0 * s, ink);
                paint::line_galley(&p, row.center(), egui::Align2::CENTER_CENTER, &label, text, ink);
                y += row.height() + 6.0 * s;
                if !bp.focus.moved && personal_action_ready(ui, f, can_confirm, &hit, row) {
                    intent.offer(Intent::Choose(choice));
                }
            }
            let cancel_rect = rect(y);
            let cancel = layout_action_row(bp, ui, f, key(703), cancel_rect, icons::CARET_LEFT, t!("Cancel"), "");
            y += step;
            let save_rect = rect(y);
            let save_valid = private_startup_valid(&edit.source, edit.startup_choice.as_deref());
            if save_valid {
                let save = layout_action_row(bp, ui, f, key(704), save_rect, icons::CHECK, t!("Save"), "");
                if !bp.focus.moved && personal_action_ready(ui, f, can_confirm, &save, save_rect) {
                    intent.offer(Intent::Save);
                }
            } else { note(ui, f, &mut y, t!("Unavailable")); }
            if !bp.focus.moved && personal_action_ready(ui, f, can_confirm, &cancel, cancel_rect) {
                intent.offer(Intent::Cancel);
            }
            y += step;
            let action = if action_set_editor::escape_cancel_pressed(ui, can_confirm) {
                Some(Intent::Cancel)
            } else { intent.unique() };
            let acted = action.is_some();
            let mut finish = false;
            match action {
                Some(Intent::Cancel) => finish = true,
                Some(Intent::Choose(choice)) => {
                    edit.startup_choice = choice;
                    edit.failure = None;
                }
                Some(Intent::Save) => {
                    picker.private_save=personal_save::Pending::begin(&edit,bp,ui,f,scope,&saved,
                        picker.native_endpoint.as_ref(),picker.epoch,picker.input_roster.as_ref().and_then(Option::as_ref),input.as_ref(),wake);
                    if picker.private_save.is_none(){
                        edit.failure=Some(t!("Settings changed or could not be saved. Go back and reopen."));
                    }
                }
                None => {}
            }
            if acted {
                edit.confirm_after = ui.ctx().cumulative_frame_nr();
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
            if finish {
                picker.switch(View::Browse);
                picker.private_set_return = Some(edit.op);
            } else { picker.private_set_edit = Some(edit); }
            bp.bg_want = Some(id);
            bp.settings.layout = picker;
            return Some((y-top+24.0*s).max(f.view.height()));
        }
        if let PrivateSetOperation::Author(author)=&edit.op && !author.starts_keyboard(){
            enum Intent { Choose(String), Save, Cancel }
            heading(ui,f,&mut y,author.label());
            action_set_editor::paint_target(ui, f, &mut y, author, &edit.source.document);
            note(ui,f,&mut y,t!("Changes only the saved layout, not the running action set."));
            if let Some(error)=edit.failure{note(ui,f,&mut y,error);}
            let can_confirm=action_set_editor::edit_can_confirm(ui, ready, edit.confirm_after);
            let mut intent=gap9::FrameChoice::Empty;
            if matches!(author,action_set_editor::Operation::Ordinary{..}){
                for (i,(choice,caption)) in action_set_editor::choices().into_iter().enumerate(){
                    let caption=if choice==edit.draft{format!("{}: {caption}",t!("Selected"))}else{caption};
                    let target=rect(y);
                    let hit=layout_action_row(bp,ui,f,key(720+i),target,icons::CONTROLLER,&caption,"");
                    if !bp.focus.moved && personal_action_ready(ui,f,can_confirm,&hit,target){intent.offer(Intent::Choose(choice));}
                    y+=step;
                }
            }else{note(ui,f,&mut y,t!("This deletes only this local action layer."));}
            let cancel_rect=rect(y);
            let cancel=layout_action_row(bp,ui,f,key(703),cancel_rect,icons::CARET_LEFT,t!("Cancel"),"");
            if !bp.focus.moved && personal_action_ready(ui,f,can_confirm,&cancel,cancel_rect){intent.offer(Intent::Cancel);}
            y+=step;
            if private_set_draft_valid(&edit.source,&edit.op,&edit.draft){
                let save_rect=rect(y);
                let save=layout_action_row(bp,ui,f,key(704),save_rect,icons::CHECK,
                    if matches!(author,action_set_editor::Operation::DeleteLayer{..}){t!("Delete")}else{t!("Save")},"");
                if !bp.focus.moved && personal_action_ready(ui,f,can_confirm,&save,save_rect){intent.offer(Intent::Save);}
                y+=step;
            }else{note(ui,f,&mut y,if matches!(author,action_set_editor::Operation::DeleteLayer{..}){
                t!("Layer is referenced or contains unsupported data.")
            }else{t!("Unavailable")});}
            let action=if action_set_editor::escape_cancel_pressed(ui, can_confirm){Some(Intent::Cancel)}else{intent.unique()};
            let acted=action.is_some();
            let mut finish=false;
            match action{
                Some(Intent::Choose(choice))=>{edit.draft=choice;edit.failure=None;}
                Some(Intent::Cancel)=>finish=true,
                Some(Intent::Save)=>{
                    picker.private_save=personal_save::Pending::begin(&edit,bp,ui,f,scope,&saved,
                        picker.native_endpoint.as_ref(),picker.epoch,picker.input_roster.as_ref().and_then(Option::as_ref),input.as_ref(),wake);
                    if picker.private_save.is_none(){edit.failure=Some(t!("Settings changed or could not be saved. Go back and reopen."));}
                }
                None=>{}
            }
            if acted{edit.confirm_after=ui.ctx().cumulative_frame_nr();bp.focus.take_press();bp.focus.moved=true;ui.ctx().request_repaint();}
            if finish{
                picker.switch(View::Browse);
                picker.private_set_return=Some(edit.op);
            }else{picker.private_set_edit=Some(edit);}
            bp.bg_want=Some(id);bp.settings.layout=picker;
            return Some((y-top+24.0*s).max(f.view.height()));
        }
        let title = match &edit.op {
            PrivateSetOperation::Add => t!("Add Action Set"),
            PrivateSetOperation::Rename(_) => t!("Rename Action Set"),
            PrivateSetOperation::LegacyStartup => unreachable!("dedicated startup editor"),
            PrivateSetOperation::Author(author)=>author.label(),
        };
        heading(ui, f, &mut y, title);
        if let PrivateSetOperation::Author(author)=&edit.op{
            action_set_editor::paint_target(ui, f, &mut y, author, &edit.source.document);
        }
        let field_label=match &edit.op {
            PrivateSetOperation::Author(action_set_editor::Operation::CopyBase{..})=>t!("Action set name"),
            PrivateSetOperation::Author(_)=>t!("Action layer name"), _=>t!("Action set name"),
        };
        if let Some(error) = edit.failure { note(ui, f, &mut y, error); }
        note(ui, f, &mut y, &edit.draft);
        let field = rect(y);
        y += step;
        let can_confirm = action_set_editor::edit_can_confirm(ui, ready, edit.confirm_after);
        let cancelled = action_set_editor::escape_cancel_pressed(ui, can_confirm);
        let mut finish = None;
        if cancelled {
            finish = Some(false);
        } else if let Some(mut keyboard) = edit.keyboard.take() {
            // Only this volatile name draft receives raw keyboard and OSK
            // actions. Submit reaches a separate confirmation frame.
            cfg_paint::paint_inline_action_row(ui.painter(), field, s, false, field_label, &edit.draft,
                cfg_paint::ControlVisualState::Normal);
            keyboard.field_rect = Some(field);
            if can_confirm {
                osk::edit_template_search_physical(&mut keyboard, &mut edit.draft,
                    ui.ctx(), i18n::language() == i18n::Lang::SimplifiedChinese);
            }
            if edit.draft.chars().count() > 128 {
                edit.draft = edit.draft.chars().take(128).collect();
                keyboard.sync_target(edit.field, &edit.draft);
            }
            let pressed = bp.focus.take_press();
            let osk_input = osk::OskInput { dir: bp.focus.last_dir, confirm: can_confirm && pressed,
                x: can_confirm && f.x, y: can_confirm && f.y, lt: can_confirm && f.lt,
                rt: can_confirm && f.rt, lb: can_confirm && f.lb, rb: can_confirm && f.rb, ..Default::default() };
            let actions = osk::draw_overlay(&mut keyboard, ui, &f.t, s, ui.ctx().content_rect(), f.now, title, osk_input);
            let mut submitted = false;
            if can_confirm {
                for action in actions {
                    let out = osk::apply_overlay_action(&mut keyboard, &mut edit.draft, action, Some(128), false);
                    if out.hide { finish = Some(false); break; }
                    if out.submitted { submitted = true; break; }
                }
            }
            if submitted {
                edit.confirm_after = ui.ctx().cumulative_frame_nr();
                bp.focus.take_press();
                bp.focus.moved = true;
                restore_template_focus(bp, key(702));
                ui.ctx().request_repaint();
            } else { edit.keyboard = Some(keyboard); }
        } else {
            let again = layout_action_row(bp, ui, f, key(702), field, icons::CONTROLLER, field_label, &edit.draft);
            let cancel_rect = rect(y);
            let cancel = layout_action_row(bp, ui, f, key(703), cancel_rect, icons::CARET_LEFT, t!("Cancel"), "");
            y += step;
            let save_rect = rect(y);
            let save = layout_action_row(bp, ui, f, key(704), save_rect, icons::CHECK, t!("Save"), "");
            y += step;
            if personal_action_ready(ui, f, can_confirm, &cancel, cancel_rect) {
                finish = Some(false);
            } else if personal_action_ready(ui, f, can_confirm, &again, field) {
                let mut keyboard = osk::OskState::game_draft();
                keyboard.sync_target(edit.field, &edit.draft);
                keyboard.reset_focus();
                edit.keyboard = Some(keyboard);
                edit.confirm_after = ui.ctx().cumulative_frame_nr();
                edit.failure = None;
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            } else if personal_action_ready(ui, f, can_confirm, &save, save_rect) {
                let error=match &edit.op {
                    PrivateSetOperation::Author(author @ action_set_editor::Operation::CopyBase{..})=>
                        if !matches!(edit.source.choice,BindingChoice::Custom(_)){Some(t!("Read only"))}
                        else{author.edit(&mut edit.source.document.clone(),&edit.draft).err()},
                    _=>(!private_set_draft_valid(&edit.source,&edit.op,&edit.draft))
                        .then(||t!("Invalid or duplicate action-set title")),
                };
                if let Some(error)=error {
                    edit.failure=Some(error);
                } else {
                    picker.private_save=personal_save::Pending::begin(&edit,bp,ui,f,scope,&saved,
                        picker.native_endpoint.as_ref(),picker.epoch,picker.input_roster.as_ref().and_then(Option::as_ref),input.as_ref(),wake);
                    if picker.private_save.is_none(){
                        edit.failure=Some(t!("Settings changed or could not be saved. Go back and reopen."));
                    }
                }
                edit.confirm_after = ui.ctx().cumulative_frame_nr();
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        }
        if finish.is_some() {
            picker.switch(View::Browse);
            picker.private_set_return = Some(edit.op);
            bp.focus.take_press();
            bp.focus.moved = true;
            ui.ctx().request_repaint();
        } else { picker.private_set_edit = Some(edit); }
        bp.bg_want = Some(id);
        bp.settings.layout = picker;
        return Some((y-top+24.0*s).max(f.view.height()));
    }
    if picker.view==View::ConfigChoice {
        use crate::bigpicture::steam_ui::primitives::{self,SpDropdownOutcome};
        if let Some(mut draft)=picker.command_draft.take(){
            let mut close=false;
            if let Some(review)=picker.config_review.as_ref()
                && review.native_command_current(bp,f,scope,&saved,picker.native_endpoint.as_ref())
            {
                let source=match review.kind{ReviewKind::Native(source,_)=>source,_=>unreachable!()};
                let live=!draft.changed() && review.native_scope.as_ref()
                    .is_some_and(|id_scope|client::pads::native_binding_written(id,id_scope,source));
                let label=draft.status_label(live);
                let banner=command_editor::layout_status_banner(ui.painter(),f.view,f.pad,s,&label,f.t.text);
                let (title,rows,selected_row)=draft.options();
                let refs:Vec<_>=rows.iter().map(|(_,name)|name.as_str()).collect();
                let actual_pass=ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
                let (neutral,pass)=command_editor::raw_neutral(ui,pad_neutral);
                let live_input=command_editor::raw_input_live(ui);
                if actual_pass && !live_input{draft.retire_input();}
                // Keep M24Q's unfocused-pass disarm even on a non-action
                // pass; M24S additionally retires the old overlay revision.
                let action_allowed=draft.allow_pass(actual_pass,neutral,pass) && live_input;
                let owner=Id::unique(("bp-native-command-draft",scope.owner,id,scope.opened,epoch,draft.revision()));
                if !action_allowed { bp.focus.take_press(); }
                match primitives::sp_dropdown_overlay_owned(ui,&mut bp.focus,banner.overlay_screen,title,&refs,
                    selected_row,s,owner,review.origin.id(scope,epoch),false){
                    SpDropdownOutcome::Cancelled if action_allowed=>{close=!draft.back();}
                    SpDropdownOutcome::Selected(i) if action_allowed && ready
                        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard() && i<rows.len()=>{
                        match draft.choose(rows[i].0){
                            command_editor::Decision::Continue=>{}
                            command_editor::Decision::Cancel|command_editor::Decision::Unchanged=>{close=true;}
                            command_editor::Decision::Save(edit)=>{
                                // Exactly the existing actual input owner,
                                // freshly sampled roster, scope and CAS writer.
                                let current=editor_input_roster(&client::poll_controllers());
                                let apply=||picker.apply_roster_current(current.as_ref())
                                    && review.apply_native_commands(bp,f,scope,&saved,picker.native_endpoint.as_ref(),edit);
                                let ok=match (input.as_ref(),wake){
                                    (Some(src),Some(stamp))=>src.if_current(stamp,apply).unwrap_or(false),
                                    (None,None)=>apply(),_=>false,
                                };
                                if !ok{f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));}
                                picker.record_controller_save(ok);
                                close=true;
                            }
                        }
                    }
                    _=>{}
                }
                command_editor::paint_status_banner(ui,&banner,f.t.text);
            }else{close=true;bp.focus.take_press();bp.focus.moved=true;}
            if close{picker.back();}else{picker.command_draft=Some(draft);}
            ui.ctx().request_repaint();
            bp.settings.layout=picker;
            return Some(f.view.height());
        }
        if let Some(review)=picker.config_review.as_ref() {
            if client::STANDALONE_ARM && matches!(review.kind,ReviewKind::Native(source,_) if ((source as u8)>=8 || digital_trigger_side(source).is_some())
                && !native_touch_source_current(review.endpoint.as_ref(),source)){
                picker.back();bp.focus.take_press();bp.focus.moved=true;ui.ctx().request_repaint();bp.settings.layout=picker;return Some(f.view.height());
            }
            if matches!(review.kind,ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_)){
                let pad_required=matches!(review.kind,ReviewKind::Axis(field) if field.is_pad());
                let snapshot=client::poll_controllers();
                let observed=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
                let roster=snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>();
                let current=review.axis_ticket.as_ref().is_some_and(|ticket|
                    observed.as_ref()==Some(&ticket.endpoint) && (!pad_required||axis_pad_capable(&ticket.endpoint))
                    && (!matches!(review.kind,ReviewKind::TouchMode(side) if !client::pads::native_touch_capabilities(&ticket.endpoint).is_some_and(|caps|caps.supports_mode(side))))
                    && (!matches!(review.kind,ReviewKind::TriggerAnalog(_,caps) if client::pads::native_trigger_proof(&ticket.endpoint)!=Some(caps)))
                    && roster.as_ref()==Some(&review.devices) && !overview_busy(f,id)
                    && (!matches!(review.kind,ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..))
                        || controller_config(id)==ticket.expected)
                    && ticket.stamp==(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision(),
                        client::ActionSetSummary::selection_revision(id)));
                if !current{picker.back();bp.focus.take_press();bp.focus.moved=true;ui.ctx().request_repaint();bp.settings.layout=picker;return Some(f.view.height());}
            }
            let is_native_gyro = client::STANDALONE_ARM && review.kind == ReviewKind::Gyro;
            if is_native_gyro {
                let snapshot = client::poll_controllers();
                let observed = selected_gyro_endpoint(&snapshot, picker.gyro_native_endpoint.as_ref());
                let roster = snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>();
                let stamp = (f.app.state.launch_epoch, f.app.qam_identity_epochs().0,
                    client::preferences_revision(), client::ActionSetSummary::selection_revision(id));
                let current = review.axis_ticket.as_ref().is_some_and(|ticket|
                    native_gyro_review_current(
                        (&ticket.endpoint, &review.devices, ticket.stamp),
                        (observed.as_ref(), roster.as_ref(), stamp),
                        ticket.gyro && ticket.visit == scope && review.scope == scope
                        && review.saved == saved && ticket.expected == review.expected
                        && controller_config(id) == review.expected && !overview_busy(f, id)
                        && client::pads::gyro_editor_capabilities(&ticket.endpoint)==ticket.gyro_caps));
                if !current {
                    picker.back();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                    bp.settings.layout = picker;
                    return Some(f.view.height());
                }
            }
            if matches!(review.origin, ReviewOrigin::OverviewActionSet(_))
                && (review.native_epochs != (f.app.state.launch_epoch, f.app.qam_identity_epochs().0,
                        client::preferences_revision())
                    || client::ActionSetSummary::selection_revision(id) != review.revision
                    || device_roster().as_ref() != Some(&review.devices)
                    || overview_busy(f, id)) {
                picker.back();
                picker.overview_opener = None;
                bp.focus.moved = true;
                ui.ctx().request_repaint();
                bp.settings.layout = picker;
                return Some(f.view.height());
            }
            if let ReviewKind::TriggerAnalog(field,proof)=review.kind && field.range_field() {
                let Some(ticket)=review.axis_ticket.as_ref() else {
                    picker.back();bp.settings.layout=picker;return Some(f.view.height());
                };
                if !axis_review_surface_ready(bp,ui) || !command_editor::raw_input_live(ui) {
                    picker.back();bp.focus.take_press();bp.focus.moved=true;
                    bp.settings.layout=picker;ui.ctx().request_repaint();return Some(f.view.height());
                }
                let rows=field.checked_choices(ticket.tuning,proof);
                let shown=rows.iter().position(|(_,tuning)|*tuning==ticket.tuning);
                let idx=picker.trigger_draft.or(shown);
                let proposed=idx.and_then(|i|rows.get(i)).map(|(_,t)|*t);
                let owner=Id::unique(("trigger-range-draft",scope.owner,id,scope.opened,epoch));
                use crate::bigpicture::focus::Dir;
                let slider=owner.with("track");
                let actual=ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
                let armed=picker.trigger_neutral && actual && !first_view_frame;
                if !armed {
                    bp.focus.take_press();
                    if actual && command_editor::raw_neutral(ui,pad_neutral).0 {picker.trigger_neutral=true;}
                }
                let scale=s.min(f.view.width()/600.0).min(f.view.height()/350.0);
                if !scale.is_finite() || scale<=0.0 {picker.back();bp.settings.layout=picker;return Some(f.view.height());}
                let card=Rect::from_center_size(f.view.center(),vec2(570.0,310.0)*scale);
                let shell=primitives::sp_modal_shell(ui,f.view,card,1.0,Some(&field.choice_title()),scale);
                let inner=shell.content_rect.shrink(12.0*scale);
                let p=ui.painter().with_clip_rect(inner);
                let caption=format!("{}: {}  →  {}",t!("Saved"),field.saved_effective(ticket.tuning,proof),
                    proposed.map_or_else(||t!("Unavailable").into(),|v|field.saved_effective(v,proof)));
                paint::wrapped(&p,inner.min,&caption,w::font(17.0*scale),f.t.text,inner.width(),3);
                let track=Rect::from_min_size(pos2(inner.left(),inner.center().y-23.0*scale),vec2(inner.width(),46.0*scale));
                let line=track.shrink2(vec2(12.0*scale,0.0));
                let options:Vec<_>=rows.iter().filter_map(|(_,t)|field.pct(*t)).collect();
                let domain=options.first().copied().zip(options.last().copied());
                let inherited=rows.iter().position(|(_,v)|field.pct(*v).is_none());
                let current=proposed.and_then(|v|field.pct(v)).or_else(||{
                    let o=ticket.tuning.triggers()[usize::from(field.right())];
                    let (a,b)=proof.ranges[usize::from(field.right())]?.effective(o)?;
                    Some(((if matches!(field,TriggerField::Start(_)){a}else{b})*100.0).round() as u8)
                });
                if let Some((lo,hi))=domain {
                    if bp.focus.current.is_none() || first_view_frame {bp.focus.current=Some(slider);}
                    bp.focus.mark_steppable(slider);
                    let hit=bp.focus.item(ui,slider,track,Rect::NOTHING,Place::Page);
                    let value=current.unwrap_or(lo).clamp(lo,hi);
                    let frac=f32::from(value-lo)/f32::from((hi-lo).max(1));
                    p.line_segment([line.left_center(),line.right_center()],egui::Stroke::new(4.0*scale,f.t.text_dim));
                    p.circle_filled(pos2(line.left()+frac*line.width(),line.center().y),
                        (if hit.focused{8.0}else{6.0})*scale,f.t.text);
                    if armed && bp.focus.direction_source_id()==Some(slider) {
                        let step=match bp.focus.last_dir{Some(Dir::Left)=>-1,Some(Dir::Right)=>1,_=>0};
                        if step!=0 {bp.focus.redirect_direction(slider);
                            picker.trigger_draft=field.nearest(&rows,(i32::from(value)+step).clamp(i32::from(lo),i32::from(hi)) as u8);}
                    }
                    let drag=ui.interact(track,slider.with("drag"),egui::Sense::click_and_drag());
                    if armed && ui.clip_rect().contains_rect(track) && (drag.dragged()||drag.clicked())
                        && let Some(pos)=drag.interact_pointer_pos(){
                        picker.trigger_draft=field.at_x(&rows,lo,hi,line.left(),line.right(),pos.x);
                        bp.focus.current=Some(slider);
                    }
                }
                let gap=8.0*scale;
                let width=(inner.width()-2.0*gap)/3.0;
                let bottom=Rect::from_min_size(pos2(inner.left(),inner.bottom()-46.0*scale),vec2(width,46.0*scale));
                let mut button=|key:&str,n:f32,label:&str|{
                    let rect=bottom.translate(vec2(n*(width+gap),0.0));
                    let hit=primitives::sp_button(ui,&mut bp.focus,owner.with(key),rect,f.view,None,label,
                        primitives::SpButtonKind::Neutral,None,scale);
                    ready && armed && hit.activated && ui.clip_rect().contains_rect(rect)
                };
                if button("inherit",0.0,t!("Inherit")){picker.trigger_draft=inherited;}
                let confirm=button("confirm",1.0,t!("Confirm"));
                let cancel=button("cancel",2.0,t!("Cancel")) || shell.dismissed_outside
                    || ui.input(|i|i.key_pressed(egui::Key::Escape));
                if cancel {picker.back();bp.focus.take_press();}
                else if confirm && let Some(index)=picker.trigger_draft.or(shown){
                    let current=editor_input_roster(&client::poll_controllers());
                    let apply=||picker.apply_roster_current(current.as_ref())
                        && review.apply(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref(),index,None);
                    let ok=match (input.as_ref(),wake){(Some(src),Some(stamp))=>src.if_current(stamp,apply).unwrap_or(false),(None,None)=>apply(),_=>false};
                    picker.record_controller_save(ok);picker.back();
                }
                ui.ctx().request_repaint();bp.settings.layout=picker;return Some(f.view.height());
            }
            let (title,mut labels,mut selected)=review.options();
            let side_title=match review.kind {
                ReviewKind::Stick(field)=>Some(field.choice_title()),
                ReviewKind::TriggerAnalog(field,_)=>Some(field.choice_title()),
                _=>None,
            };
            let title=side_title.as_deref().unwrap_or(title);
            let is_axis=matches!(review.kind,ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_));
            let proposed=picker.overview_axis_proposal;
            if let (ReviewKind::Axis(field),Some(index),Some(ticket))=(review.kind,proposed,review.axis_ticket.as_ref()){
                let Some(next)=field.next(ticket.tuning,index)else{
                    picker.back();bp.settings.layout=picker;return Some(f.view.height());
                };
                labels=vec![format!("{}: {} → {}",t!("Confirm"),field.current(ticket.tuning),field.current(next))];
                selected=0;
            }
            if let ReviewKind::Native(source,_) = review.kind {
                let snapshot=client::poll_controllers();
                let observed=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
                let roster=snapshot.controllers.iter().map(CalDevice::from_pad).collect::<Option<Vec<_>>>();
                let current=observed==review.endpoint && roster.as_ref()==Some(&review.devices)
                    && native_touch_source_current(observed.as_ref(),source)
                    && (picker.native_endpoint.is_none() || observed.is_some())
                    && review.native_epochs==(f.app.state.launch_epoch,f.app.qam_identity_epochs().0,client::preferences_revision());
                let device=if current{cal_device_for_endpoint(&snapshot,observed.as_ref(),picker.native_endpoint.is_none())}else{None};
                let live=device.is_some() && review.native_scope.as_ref().is_some_and(|scope|client::pads::native_binding_written(id,scope,source));
                let reason=if live { t!("Virtual pad write observed; game consumption unverified.") }
                    else if snapshot.controllers.is_empty() { t!("Layout only: no controller connected.") }
                    else if device.is_none(){t!("Controller unavailable")}
                    else if matches!(source,NativeSource::LeftStickTouch|NativeSource::RightStickTouch) {
                        t!("Layout only: this input backend has no independent stick-touch signal.")
                    } else if !native_touch_source_current(observed.as_ref(),source) {
                        t!("Unavailable")
                    } else if device.as_ref().is_some_and(|p|p.backend!="SDL3") {t!("Layout only: this device has no SDL output route.")}
                    else {t!("Saved layout does not confirm output. No current virtual pad write observed.")};
                paint::wrapped(ui.painter(),f.view.left_top()+vec2(f.pad,12.0*s),reason,
                    w::font(16.0*s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),3);
            }
            if review.kind.menu().is_some() || (review.kind==ReviewKind::Gyro && review.axis_ticket.is_some()){
                paint::wrapped(ui.painter(),f.view.left_top()+vec2(f.pad,12.0*s),
                    t!("Saved for this controller and game copy; output is not confirmed."),
                    w::font(16.0*s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),3);
            }
            if matches!(review.kind,ReviewKind::Axis(_)|ReviewKind::Stick(_)|ReviewKind::TriggerAnalog(..)|ReviewKind::TouchMode(_)){
                paint::wrapped(ui.painter(),f.view.left_top()+vec2(f.pad,12.0*s),
                    t!("Saved for this controller and game copy; output is not confirmed."),
                    w::font(16.0*s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),3);
            }
            if review.kind==ReviewKind::DpadMode {
                paint::wrapped(ui.painter(),f.view.left_top()+vec2(f.pad,12.0*s),
                    t!("Native virtual pad only; saved mode does not confirm game output."),
                    w::font(16.0*s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),3);
            }
            if review.kind==ReviewKind::ActionSet && labels.is_empty(){
                picker.back();
                ui.ctx().request_repaint();
                bp.settings.layout=picker;
                return Some(f.view.height());
            }
            let confirmation = picker.virtual_menu_confirm;
            if confirmation.is_some_and(|confirm| review.menu_loss(confirm.choice) != Some(confirm.loss)
                || review.scope != scope || review.saved != saved || overview_busy(f, id)
                || review.native_epochs != (f.app.state.launch_epoch, f.app.qam_identity_epochs().0, client::preferences_revision())
                || client::ActionSetSummary::selection_revision(id) != review.revision
                || controller_config(id) != review.expected)
            {
                picker.back();
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
                bp.settings.layout = picker;
                return Some(f.view.height());
            }
            let mut owner=Id::unique(("bp-scoped-controller-choice",scope.owner,id,scope.opened,epoch));
            if let Some(t)=review.axis_ticket.as_ref().filter(|t|t.gyro && !t.gyro_targets.is_empty()) {
                owner=owner.with(("gyro-edit-target",t.scope["gyro_layer"].as_str()));
            }
            let cancel = if let Some(confirm) = confirmation {
                let remove = match confirm.loss {
                    VirtualMenuLoss::RemoveMenu => format!("{}: {title}", t!("Remove")),
                    VirtualMenuLoss::Trim { first, last, bound } => {
                        let prefix = if review.kind == ReviewKind::RadialCount { 'R' } else { 'T' };
                        format!("{}: {prefix}{first}-{prefix}{last} ({bound})", t!("Remove"))
                    }
                };
                // Old touch releases/row focus cannot select this new owner.
                // The first focus is Cancel, never the destructive row.
                owner = owner.with(("virtual-menu-confirm", confirm.opened_frame, confirm.choice));
                labels = vec![t!("Cancel").into(), remove];
                selected = 0;
                0
            } else {
                let cancel = labels.len();
                labels.push(t!("Cancel").into());
                cancel
            };
            let refs:Vec<_>=labels.iter().map(String::as_str).collect();
            match primitives::sp_dropdown_overlay_owned(ui,&mut bp.focus,f.view,title,&refs,selected,s,owner,review.origin.id(scope,epoch),false) {
                SpDropdownOutcome::Cancelled=>{picker.back();}
                SpDropdownOutcome::Selected(i) if ready && !ui.ctx().will_discard() && ui.ctx().current_pass_index() == 0
                    && (!(is_axis || is_native_gyro) || axis_review_surface_ready(bp,ui))=>{
                    let frame = ui.ctx().cumulative_frame_nr();
                    let index = confirmation.map_or_else(|| proposed.unwrap_or(i), |confirm| confirm.choice);
                    let loss = review.menu_loss(index);
                    let requested = i != cancel;
                    if requested && is_native_gyro && confirmation.is_none() &&
                        let Some(target)=review.axis_ticket.as_ref().and_then(|ticket|ticket.gyro_targets.get(i)).cloned() {
                        // Change only this open review. Selection is not a config
                        // write, layer activation, or game-output authorization.
                        if let Some(ticket)=picker.config_review.as_mut().and_then(|r|r.axis_ticket.as_mut()) {
                            gyro_scope::pick(ticket,&target);
                        }
                        bp.focus.current=None; bp.focus.take_press(); bp.focus.moved=true;
                    } else if requested && confirmation.is_none() && let Some(loss) = loss {
                        // The count picker makes a proposal only; do not touch the writer.
                        picker.virtual_menu_confirm = Some(VirtualMenuConfirm { choice: index, loss, opened_frame: frame });
                        bp.focus.current = None;
                        bp.focus.take_press();
                        bp.focus.moved = true;
                    } else {
                        if requested && confirmation.is_none_or(|confirm|
                            confirm_virtual_menu_edit(confirm, i, frame, index, loss))
                        {
                            let selected=if review.kind==ReviewKind::Gyro{picker.gyro_native_endpoint.as_ref()}else{picker.native_endpoint.as_ref()};
                            let current = editor_input_roster(&client::poll_controllers());
                            let apply = || picker.apply_roster_current(current.as_ref())
                                && review.apply(bp,ui,f,scope,&saved,selected,index,confirmation.map(|confirm|confirm.loss));
                            let ok=match (input.as_ref(),wake){(Some(src),Some(stamp))=>src.if_current(stamp,apply).unwrap_or(false),(None,None)=>apply(),_=>false};
                            if !ok {f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));}
                            picker.record_controller_save(ok);
                        }
                        picker.back();
                    }
                }
                _=>{},
            }
        } else {picker.back();}
        ui.ctx().request_repaint();
        bp.settings.layout=picker;
        return Some(f.view.height());
    }
    if picker.view == View::OverviewHelp {
        use crate::bigpicture::steam_ui::primitives::{self, SpButtonKind};
        let screen = f.view.intersect(ui.clip_rect());
        let r = Rect::from_center_size(screen.center(),
            vec2((570.0 * s).min(screen.width() * 0.92), (246.0 * s).min(screen.height() * 0.92)));
        let chrome = primitives::sp_modal_shell(ui, screen, r, 1.0, Some(t!("Controller help")), s);
        let inner = chrome.content_rect.shrink(14.0 * s);
        paint::wrapped(ui.painter(), inner.min, t!("Edit Layout opens this game's layout editor. Device options depend on the selected controller."),
            w::font(17.0 * s), f.t.text_dim, inner.width(), 5);
        let close_rect = Rect::from_min_max(pos2(inner.left(), inner.bottom()-44.0*s), inner.max);
        bp.focus.current = Some(key(0));
        let close = primitives::sp_button(ui, &mut bp.focus, key(0), close_rect, screen,
            None, t!("OK"), SpButtonKind::Neutral, None, s);
        if chrome.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape))
            || (ready && close.activated) { picker.back(); }
        if before != picker.epoch { ui.ctx().request_repaint(); }
        bp.settings.layout = picker;
        return Some(f.view.height());
    }
    // A historical app-wide chooser may still be in memory. On the native
    // target it must never dispatch the old app-wide write.
    if client::STANDALONE_ARM && matches!(picker.view,View::OverviewGyro|View::GyroIntro|View::GyroChoices){
        picker.steam_section=ControllerBindingSection::Gyro;
        picker.steam_nav_tab=Some(cfg_paint::ConfiguratorNavTab::Gyro);
        picker.switch(View::Browse);bp.focus.current=None;bp.focus.moved=true;
        bp.settings.layout=picker;ui.ctx().request_repaint();return Some(f.view.height());
    }
    if matches!(picker.view, View::OverviewPaddle(..) | View::OverviewGyro) {
        use crate::bigpicture::steam_ui::{controller, primitives::{self, SpDropdownOutcome}};
        let cfg = controller_config(id);
        let mode = picker.view;
        let (title, mut labels, selected) = match mode {
            View::OverviewPaddle(slot, gear) => {
                let text = if gear { t!("Configure rear button") } else { t!("Select binding") };
                let bindings = [&cfg.back_paddles.l4, &cfg.back_paddles.r4, &cfg.back_paddles.l5];
                let index = bindings.get(slot).and_then(|r| OVERVIEW_PADDLE_ACTIONS.iter().position(|v| *v == r.as_str()))
                    .unwrap_or(OVERVIEW_PADDLE_ACTIONS.len());
                (format!("{}: {text}", controller::OVERVIEW_PADDLES[slot]),
                    OVERVIEW_PADDLE_ACTIONS.map(preset_action_label).to_vec(), index)
            }
            _ => (t!("Gyro behavior").to_owned(), GyroBehaviorMode::CHOICES.map(|m| m.label()).to_vec(),
                GyroBehaviorMode::CHOICES.iter().position(|m| *m == cfg.gyro_behavior).unwrap_or(0)),
        };
        labels.push(t!("Cancel"));
        if overview_busy(f, id) {
            picker.back();
        } else if let Some(opener) = picker.overview_opener {
            let owner = Id::unique(("bp-overview-controller-choice", scope.owner, id, scope.opened, epoch));
            match primitives::sp_dropdown_overlay_owned(
                ui, &mut bp.focus, f.view, &title, &labels, selected, s, owner, opener, false,
            ) {
                SpDropdownOutcome::Selected(index) if ready => {
                    if index < labels.len() - 1 {
                        let save = || {
                            let mut store = controller_config_store().lock().unwrap_or_else(|e| e.into_inner());
                            if store.get(id) != cfg { return false; }
                            let expected = store.clone();
                            let write = |next: &GameControllerConfigStore|
                                commit_controller_config_at(&controller_config_path(), &expected, next);
                            match mode {
                                View::OverviewPaddle(slot, _) if slot < 3 && cfg.extended_buttons_enabled =>
                                    save_overview_choice(&mut store, id, OverviewEdit::Paddle(slot, index), write),
                                View::OverviewGyro => GyroBehaviorMode::CHOICES.get(index).copied()
                                    .is_some_and(|gyro| save_gyro_to(&mut store, id, gyro, write)),
                                _ => false,
                            }
                        };
                        let ok = match (input.as_ref(), wake) {
                            (Some(source), Some(stamp)) => source.if_current(stamp, save).unwrap_or(false),
                            (None, None) => save(),
                            _ => false,
                        };
                        if !ok { f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into())); }
                    }
                    picker.back();
                }
                SpDropdownOutcome::Cancelled => { picker.back(); }
                _ => {}
            }
        } else {
            picker.back();
        }
        if before != picker.epoch { ui.ctx().request_repaint(); }
        bp.settings.layout = picker;
        return Some(f.view.height());
    }
    // Both compact and accessible sheets are driven by the same live bank.
    // Do not render another action set's actions while this opener is retired.
    let live_rear_bank = if matches!(picker.view, View::R5(_)) {
        let reviewed = controller_config(id);
        let bank = displayed_rear_identity(bp, ui, f, scope, &saved, picker.native_endpoint.as_ref(), &reviewed);
        if picker.rear_scope().is_some_and(|editor|
            !editor.same_config_scope(&saved, &reviewed) || !editor.owns_bank(&reviewed, bank.as_ref()))
        {
            picker.rear_bank_unavailable = true;
            heading(ui, f, &mut y, t!("Controller unavailable"));
            let back = layout_action_row(bp, ui, f, key(795), rect(y), icons::CONTROLLER, t!("Back"), "");
            if ready && (back.activated || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                picker.back();
                bp.focus.take_press();
                bp.focus.current = None;
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
            bp.settings.layout = picker;
            return Some(f.view.height());
        }
        if std::mem::take(&mut picker.rear_bank_unavailable) {
            // Drain the recovery frame; it was not painted with this live bank.
            picker.r5_editor_blocked_frame = Some(input_frame);
            bp.focus.take_press();
            bp.focus.current = None;
            bp.focus.moved = true;
            ui.ctx().request_repaint();
        }
        bank
    } else { None };
    let ready = ready && picker.r5_editor_blocked_frame != Some(input_frame);
    if picker.view == View::R5(R5Page::Trigger) && picker.editing_rear() == RearKey::R5
        && let Some(u) = controller_sheet_unit(bp, ui, f.view, s)
        && let Some(sheet) = gap10_press::Sheet::fit(ui.ctx().content_rect(), f.view.intersect(ui.clip_rect()), u)
    {
        let shown = controller_config(id);
        let rear_identity = &live_rear_bank;
        let rear_cfg = shown.rear_display(id, rear_identity.as_ref());
        if RearKey::R5.program_supported(&rear_cfg) {
            // Resizing or an accessibility/skin change may replace the sheet without
            // changing the editor epoch. Never accept an input inherited from that frame.
            let frame = ui.ctx().cumulative_frame_nr();
            let (generation, stable) = picker.gap10_input.observe(frame, sheet);
            let entering = first_view_frame || !stable;
            let intent = gap10_press::draw(ui, &mut bp.focus, sheet, f.view, key(1).with(generation),
                r5_effective(&rear_cfg), entering, ready && !entering, picker.r5_save_failed);
            match intent {
                Some(gap10_press::Intent::Back) => { picker.back(); }
                Some(gap10_press::Intent::Pick(press)) => {
                    let mut next = RearKey::R5.effective(&rear_cfg);
                    let unchanged = next.press == press;
                    next.press = press;
                    let ok = picker.claim_r5_editor_edit(input_frame) && (unchanged
                        || save_rear_selection(id, RearKey::R5, RearSave::Program(Some(next)), &shown, picker.rear_scope(), input.as_ref(), wake,
                            rear_identity.as_ref().map(|scope| (&*bp, &*f, scope))));
                    picker.r5_save_failed = !ok;
                    if ok { picker.back(); } // Trigger -> the existing R5 menu; no new exit route.
                }
                None => {}
            }
            if entering || !ready || intent.is_some() { ui.ctx().request_repaint(); }
            bp.settings.layout = picker;
            return Some(f.view.height());
        }
    }
    if let View::Gap4RightPad(page) = picker.view {
        use crate::bigpicture::steam_ui::{gap5_geometry::Menu, gap5_picker, primitives::SpDropdownOutcome};
        let screen=f.view;
        let was_failed=picker.gap4_touch_failed;
        if let Some(unit)=controller_sheet_unit(bp,ui,screen,s)
            && let Some(source)=picker.gap4_touch_source.as_ref() {
            let mut names:Vec<String>=match page {
                Gap4Touch::Mode=>[t!("None"),t!("As mouse"),t!("Use template mode")]
                    .into_iter().map(str::to_owned).collect(),
                Gap4Touch::Sensitivity=>GAP4_TOUCH_PERCENT.iter().map(|p|format!("{p}%")).collect(),
            };
            let cancel=names.len(); names.push(t!("Cancel").into());
            let labels:Vec<_>=names.iter().map(String::as_str).collect();
            let response=gap5_picker::show(ui,&mut bp.focus,screen,key(1),Menu::Resolution,&labels,
                gap4_touch_selected(source,page),unit,s);
            if picker.gap4_touch_failed {
                paint::line(ui.painter(),screen.left_top()+vec2(14.0*unit,6.0*unit),egui::Align2::LEFT_TOP,
                    t!("Settings changed or could not be saved. Go back and reopen."),w::font(22.0*unit),egui::Color32::WHITE,
                    (screen.width()-28.0*unit).max(1.0));
            }
            match response {
                SpDropdownOutcome::Cancelled=>{ picker.back(); }
                SpDropdownOutcome::Selected(i) if ready && i==cancel=>{picker.back();}
                SpDropdownOutcome::Selected(i) if ready && !picker.gap4_touch_failed=>{
                    let result=(|| {
                        let mut store=load_template_snapshot_for_write(templates::load_store).map_err(|_|())?;
                        if gap4_touch_change(&mut store,id,source,page,i)? { templates::save_store(&store).map_err(|_|())?; }
                        Ok::<(),()>(())
                    })();
                    if result.is_ok() { picker.back(); } else { picker.gap4_touch_failed=true; }
                }
                _=>{}
            }
        } else { picker.back(); }
        if !ready || before!=picker.epoch || was_failed!=picker.gap4_touch_failed { ui.ctx().request_repaint(); }
        bp.settings.layout=picker;
        return Some(screen.height());
    }
    // The W93 gear menu shares the exact per-game, per-physical-key editor and save path.
    // Trigger, binding grids, timing, and all non-reference layouts retain their own owners.
    if picker.view == View::R5(R5Page::Menu)
        && let Some(unit) = controller_sheet_unit(bp, ui, f.view, s)
        && let Some(sheet) = gap9::sheet(f.view.width(), f.view.height(), unit)
    {
        let cfg = controller_config(id);
        let rear = picker.editing_rear();
        let rear_identity = &live_rear_bank;
        let rear_cfg = cfg.rear_display(id, rear_identity.as_ref());
        let program = rear.effective(&rear_cfg);
        let failed = picker.r5_save_failed;
        // This surface already remembers its own menu row; do not let a
        // subsequent unrelated resize replay the accessible list's anchor.
        picker.rear_menu_return = None;
        let scoped_r5 = (rear == RearKey::R5).then(|| cfg.scoped_r5(id, rear_identity.as_ref())).flatten();
        let outcome = gap9::show(ui, &mut bp.focus, f.view, sheet, unit, key(0), rear, program,
            preset_action_label(rear.mapping(&rear_cfg)),
            rear_restore_available(rear, &cfg, id, rear_identity.as_ref(), &rear_cfg), picker.gap9_menu_row, ready, failed);
        match outcome {
            gap9::Outcome::Edit(slot, edit) if picker.claim_r5_editor_edit(input_frame) => {
                picker.gap9_menu_row = slot;
                let editor = picker.rear_scope().cloned();
                apply_rear_edit(&mut picker, R5Page::Menu, program, edit, scoped_r5, |update| {
                    save_rear_selection(id, rear, update, &cfg, editor.as_ref(), input.as_ref(), wake,
                        rear_identity.as_ref().map(|scope| (&*bp, &*f, scope)))
                });
            }
            gap9::Outcome::Back => { picker.back(); }
            _ => {}
        }
        if before != picker.epoch || failed != picker.r5_save_failed { ui.ctx().request_repaint(); }
        bp.settings.layout = picker;
        return Some(f.view.height());
    }
    if matches!(picker.view, View::GyroIntro | View::GyroChoices) {
        use crate::bigpicture::steam_ui::{gap5_geometry::Menu, gap5_picker, primitives::{self, SpButtonKind, SpDropdownOutcome}};
        let screen = f.view;
        if let Some(unit) = if picker.view == View::GyroChoices && bp.is_steam_skin()
            && !bp.in_game() && screen.intersect(ui.clip_rect()).is_positive() {
            Some(gap5_picker::adaptive_unit(screen, s))
        } else { controller_sheet_unit(bp, ui, screen, s) } {
            if picker.view == View::GyroIntro {
                let card = Rect::from_center_size(screen.center(), vec2(780.0 * unit, 290.0 * unit));
                let chrome = primitives::sp_modal_shell(ui, screen, card, 1.0, Some(t!("Gyro behavior")), s);
                let inside = chrome.content_rect.shrink(16.0*s);
                let description = t!("Choose how this game uses motion input.");
                ui.painter().text(inside.left_top(),egui::Align2::LEFT_TOP,icons::CONTROLLER,
                    w::font(28.0*s),egui::Color32::from_rgb(184,188,191));
                paint::line(ui.painter(), inside.left_top()+vec2(40.0*s,0.0), egui::Align2::LEFT_TOP, description,
                    w::font_medium(17.0*s), egui::Color32::WHITE, (inside.width()-40.0*s).max(1.0));
                let button = Rect::from_min_max(pos2(inside.left(), inside.bottom()-46.0*s), inside.max);
                bp.focus.current = Some(key(0));
                let ok = primitives::sp_button(ui,&mut bp.focus,key(0),button,screen,None,
                    t!("OK"),SpButtonKind::Neutral,None,s);
                if chrome.dismissed_outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) { picker.back(); }
                else if ready && ok.activated { picker.switch(View::GyroChoices); }
            } else {
                let modes = &GyroBehaviorMode::CHOICES;
                let current = controller_config(id).gyro_behavior;
                let mut labels: Vec<_> = modes.iter().map(|mode| mode.label()).collect();
                labels.push(t!("Cancel"));
                if !ready { bp.focus.take_press(); }
                match gap5_picker::show_with_title(ui,&mut bp.focus,screen,key(1),Menu::Gyro,&labels,
                    modes.iter().position(|&mode| mode == current),unit,s,t!("Gyro behavior")) {
                    SpDropdownOutcome::Selected(i) if ready => {
                        if let Some(&mode) = modes.get(i) {
                            let apply = || {
                                let mut store = controller_config_store().lock().unwrap_or_else(|e| e.into_inner());
                                { let expected=store.clone(); save_gyro_to(&mut store,id,mode,|cfg| commit_controller_config_at(&controller_config_path(),&expected,cfg)) }
                            };
                            let ok = match (input.as_ref(), wake) {
                                (Some(source),Some(stamp)) => source.if_current(stamp,apply).unwrap_or(false),
                                (None,None) => apply(),
                                _ => false,
                            };
                            if !ok { f.actions.push(extensions::Action::Toast(t!("Gyro setting was not saved.").into())); }
                        }
                        picker.back();
                    }
                    SpDropdownOutcome::Cancelled => { picker.back(); }
                    _ => {}
                }
            }
        } else if picker.view == View::GyroIntro && bp.is_steam_skin() && !bp.in_game()
            && screen.intersect(ui.clip_rect()).is_positive() {
            // The introductory text is not an authorization step; on a smaller
            // or accessibility-scaled screen go directly to the real choices.
            bp.focus.take_press();
            picker.switch(View::GyroChoices);
        } else { picker.back(); }
        if before != picker.epoch { ui.ctx().request_repaint(); }
        bp.settings.layout = picker;
        return Some(screen.height());
    }
    if let View::R5(page) = picker.view
        && picker.editing_rear() == RearKey::R5 && (page == R5Page::Timing || picker.gap11.keys)
    {
        if let Some(u) = controller_sheet_unit(bp, ui, f.view, s) {
            let area = Rect::from_min_max(pos2(f.view.left()+54.0*u,top+44.0*u),
                pos2(f.view.right()-54.0*u, (top + f.view.height() - 16.0*u).max(top + 44.0*u)));
            let reviewed = controller_config(id);
            let rear_identity = &live_rear_bank;
            let program = RearKey::R5.effective(&reviewed.rear_display(id, rear_identity.as_ref()));
            let sheet_id = key(730);
            let sheet = if picker.gap11.keys {
                gap11::keyboard(ui,&mut bp.focus,sheet_id,area,u,picker.gap11,first_view_frame)
            } else {
                gap11::timeline(ui,&mut bp.focus,sheet_id,area,u,picker.gap11,program,
                    picker.r5_save_failed,first_view_frame)
            };
            if ready && let Some(action) = sheet.action {
                match action {
                    gap11::Action::Back => { picker.back(); },
                    gap11::Action::Key(row,col) => picker.gap11.selected = Some((row,col)),
                    gap11::Action::Hold(ms) => picker.gap11.hold = ms,
                    gap11::Action::Open(next) => picker.switch(View::R5(next)),
                    gap11::Action::Edit(edit) => {
                        let mut next = program;
                        edit.apply(&mut next);
                        next = next.bounded();
                        let ok = picker.claim_r5_editor_edit(input_frame) && (next == program
                            || save_rear_selection(id, RearKey::R5, RearSave::Program(Some(next)), &reviewed, picker.rear_scope(), input.as_ref(), wake,
                                 rear_identity.as_ref().map(|scope| (&*bp, &*f, scope))));
                        picker.r5_save_failed = !ok;
                    }
                }
                ui.ctx().request_repaint();
            }
            if first_view_frame { ui.ctx().request_repaint(); }
            bp.bg_want=Some(id);
            bp.settings.layout=picker;
            return Some(sheet.bottom-top+38.0*u);
        } else if picker.gap11.keys {
            // A profile or accessibility change exits preview, with no binding write.
            picker.switch(View::R5(page));
            ui.ctx().request_repaint();
            bp.settings.layout=picker;
            return Some(0.0);
        }
    }
    if picker.view == View::GyroCalibration {
        use crate::bigpicture::settings::{LayoutGyroCalibration, layout_gyro_choices};
        use crate::bigpicture::system::family_pin::RestrictedSurface;

        // The visit, wake and foreground checks above run before sensor use.
        let admitted = !bp.in_game() && bp.playback == crate::bigpicture::Playback::Idle
            && f.app.state.playing.is_none() && f.app.state.launching.is_none()
            && !bp.is_surface_pin_restricted(RestrictedSurface::Settings)
            && !bp.osk_open() && !bp.pin_modal_open() && !bp.cloud_conflict.is_open()
            && !bp.activate_product.is_open();
        if !admitted {
            picker.gyro_calibration = None;
            picker.gyro_calibration_error = None;
        }

        heading(ui, f, &mut y, t!("Gyro calibration"));
        let back_key = key(700);
        bp.preferred = Some(back_key);
        let back = layout_action_row(bp, ui, f, back_key, rect(y), icons::CARET_LEFT, t!("Back"), "");
        y += step;
        if (ready && back.activated) || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            // Cancel before consuming any observation from this frame.
            picker.back();
            ui.ctx().request_repaint();
        } else if !admitted {
            note(ui, f, &mut y, t!("Available when no game is running and controller settings are unlocked."));
        } else {
            note(ui, f, &mut y, t!("Put the controller on a stable surface, then calibrate it. This applies only to the current connection."));
            if let Some(session) = picker.gyro_calibration.as_mut() {
                // Only authorize the backend's short write/readback with the
                // wake stamp; never request repaint or subscribe under it.
                session.tick(ui.ctx(), |commit| match (input.as_ref(), wake) {
                    (Some(source), Some(stamp)) => source.if_current(stamp, commit).unwrap_or(false),
                    (None, None) => commit(),
                    _ => false,
                });
                note(ui, f, &mut y, &session.message());
            }
            if picker.gyro_calibration.as_ref().is_none_or(|session| !session.sampling()) {
                if let Some(error) = picker.gyro_calibration_error.as_deref() {
                    note(ui, f, &mut y, error);
                }
                // The chooser's exact endpoint and saved action-set evidence
                // belong to this visit, not to a later selection or reconnect.
                // Use the current input frame, not the Settings roster cache,
                // to decide whether the measured offset can still be painted.
                let current_pad = if client::STANDALONE_ARM {
                    let stamp = (f.app.state.launch_epoch, f.app.qam_identity_epochs().0,
                        client::preferences_revision(), client::ActionSetSummary::selection_revision(id));
                    let endpoint = selected_gyro_endpoint(&sampled_snapshot, picker.gyro_native_endpoint.as_ref());
                    picker.gyro_calibration_origin.as_ref().filter(|origin| {
                        native_gyro_review_current(
                            (&origin.endpoint, &origin.saved, origin.stamp),
                            (endpoint.as_ref(), Some(&saved), stamp),
                            origin.visit == scope && origin.identity["gyro_set_version"].as_u64() == Some(1)
                                && !client::pads::gyro_source_review_pending(&origin.expected.native_axes, &origin.identity),
                        )
                    }).and_then(|origin| {
                        let mut pads = sampled_snapshot.controllers.iter()
                            .filter(|pad| pad.id == origin.endpoint.id());
                        let pad = pads.next()?;
                        (pads.next().is_none() && client::pads::native_gyro_edit_endpoint(pad).as_ref()
                            == Some(&origin.endpoint)).then_some(pad)
                    })
                } else if let [pad] = sampled_snapshot.controllers.as_slice() {
                    Some(pad)
                } else {
                    None
                };
                let pose_at = std::time::Instant::now();
                let report = current_pad.and_then(|pad| {
                    pad.live.raw_gyro_report.filter(|r| pad.live.has_motion && r.is_fresh_at(pose_at))
                }).map(|report| (report.received_at, report.received_at + client::pads::GYRO_REPORT_MAX_AGE));
                let expires = cal_paint::gyro_calibration_pose_expiry(
                    &mut picker.gyro_calibration_pose_floor, report, pose_at,
                );
                let live_readback = current_pad.zip(expires).map(|(pad, expires)| {
                    let exact = client::DetectionSnapshot {
                        backend: sampled_snapshot.backend, controllers: vec![pad.clone()], note: None,
                    };
                    // Schedule one expiry repaint even if no further input
                    // arrives; the unavailable frame must not retain the old offset.
                    ui.ctx().request_repaint_after(expires.saturating_duration_since(pose_at));
                    (exact, expires)
                });
                let snapshot = bp.settings.observe_controllers(bp.pads, ui.ctx()).0;
                let choices: Vec<_> = layout_gyro_choices(snapshot).into_iter().map(|choice| {
                    let bias = choice.bias_readback(snapshot);
                    (choice, bias)
                }).collect();
                if choices.is_empty() {
                    note(ui, f, &mut y, t!("No accessible motion controller"));
                }
                for (choice, bias) in choices {
                    if let Some(reason) = choice.unavailable.as_deref() {
                        note(ui, f, &mut y, &format!("{} · {reason}", choice.label));
                        continue;
                    }
                    let visible_bias = live_readback.as_ref().and_then(|(exact, expires)| {
                        cal_paint::gyro_calibration_readback_for_frame(Some(*expires), std::time::Instant::now(), || {
                            // The same public resolver proves this row is the
                            // exact presenting device; only the full observed
                            // roster supplies the scoped readback rendered below.
                            choice.bias_readback(exact)?;
                            choice.bias_readback(&sampled_snapshot)
                        })
                    });
                    if let Some(readback) = visible_bias {
                        note(ui, f, &mut y, &format!("{} · {}", choice.label, readback.label()));
                    } else {
                        note(ui, f, &mut y, &format!("{} · {}", choice.label, t!("Gyro calibration is unavailable.")));
                    }
                    // Keep the old Start/Clear rows and their own connection
                    // evidence. Missing display pose cannot change permission.
                    let target = layout_action_row(bp, ui, f, choice.focus_id(key(701)), rect(y),
                        icons::CONTROLLER, &choice.label, t!("Calibrate"));
                    y += step;
                    if ready && !bp.focus.moved && target.activated {
                        let current = match (input.as_ref(), wake) {
                            (Some(source), Some(stamp)) => source.accepts(stamp),
                            (None, None) => true,
                            _ => false,
                        };
                        // Opening the passive reader never mutates a device.
                        let selected = current.then(|| LayoutGyroCalibration::start(&choice, ui.ctx()));
                        match selected {
                            Some(Ok(session)) => {
                                picker.gyro_calibration = Some(session);
                                picker.gyro_calibration_error = None;
                                bp.focus.current = None;
                                bp.focus.moved = true;
                            }
                            Some(Err(reason)) => picker.gyro_calibration_error = Some(reason),
                            None => {}
                        }
                        ui.ctx().request_repaint();
                        break;
                    }
                    if let Some(readback) = bias.as_ref().filter(|r| r.can_clear()) {
                        let mut clear_rect = rect(y);
                        if f.is_steam_skin() && clear_rect.height() < paint::MIN_HIT_TARGET_PX {
                            clear_rect.max.y = clear_rect.top() + paint::MIN_HIT_TARGET_PX;
                        }
                        let clear_key = readback.clear_focus_id(choice.focus_id(key(702)));
                        let clear = layout_action_row(bp, ui, f, clear_key, clear_rect, icons::CONTROLLER,
                            &choice.label, t!("Clear current connection gyro bias"));
                        y += step;
                        if ready && !bp.focus.moved && clear.activated && admitted
                            && ui.is_visible() && ui.is_enabled() && ui.clip_rect().contains_rect(clear_rect)
                            && ui.is_rect_visible(clear_rect) && !ui.ctx().will_discard()
                            && super::super::handoff::focused(ui.ctx())
                        {
                            let result = choice.clear_bias(readback, |commit| match (input.as_ref(), wake) {
                                (Some(source), Some(stamp)) => source.if_current(stamp, commit).unwrap_or(false),
                                (None, None) => commit(),
                                _ => false,
                            });
                            match result {
                                Ok(()) => {
                                    // Retire any old completed page session;
                                    // the next frame reads the same live scope
                                    // as uncalibrated, not calibrated zero.
                                    picker.gyro_calibration = None;
                                    picker.gyro_calibration_error = None;
                                    bp.focus.current = Some(choice.focus_id(key(701)));
                                    bp.focus.moved = true;
                                }
                                Err(reason) => picker.gyro_calibration_error = Some(reason),
                            }
                            ui.ctx().request_repaint();
                            break;
                        }
                    }
                }
            }
        }
        bp.bg_want = Some(id);
        bp.settings.layout = picker;
        return Some(y - top + 24.0 * s);
    }
    if picker.view == View::Calibration {
        use crate::bigpicture::system::family_pin::RestrictedSurface;
        // This per-game entry edits the observed device preference, never a
        // running game's configuration or a PIN-restricted settings surface.
        let admitted = !bp.in_game() && bp.playback == crate::bigpicture::Playback::Idle
            && f.app.state.playing.is_none() && f.app.state.launching.is_none()
            && !bp.is_surface_pin_restricted(RestrictedSurface::Settings);
        if !admitted { picker.calibration_visit = None; }
        else if picker.calibration_visit.as_ref().is_none_or(|s| s.scope != scope || s.epoch != epoch) {
            picker.calibration_visit = Some(CalibrationVisit::new(scope,epoch,ui.ctx()));
        }
        let (height, back_req) = draw_steam_calibration_page(bp,ui,f,top,scope,epoch,
            picker.calibration_visit.as_mut(),ready,!first_view_frame,input.as_ref(),wake);
        if back_req {
            picker.back();
            ui.ctx().request_repaint();
        }
        bp.bg_want = Some(id);
        bp.settings.layout = picker;
        return Some(height);
    }
    if f.is_steam_skin() && picker.view == View::Templates {
        let height = draw_steam_choose_config(bp, ui, f, &mut picker, scope, id, top, ready, &saved, &chooser_evidence);
        picker.poll();
        bp.bg_want = Some(id);
        bp.settings.layout = picker;
        return Some(height);
    }
    if picker.refresh_managed_preview(ui,f,scope) {
        picker.review_contact_retired |= ui.input(|i|i.pointer.primary_down());
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.moved=true;
        bp.settings.layout=picker;
        return Some(0.0);
    }
    if f.is_steam_skin() && matches!(picker.view, View::Preview | View::Confirm) {
        let height = draw_steam_summary_preview(bp, ui, f, &mut picker, scope, id, top, ready, &saved);
        picker.poll();
        bp.bg_want = Some(id);
        bp.settings.layout = picker;
        return Some(height);
    }
    if picker.template_copy.is_some() {
        if picker.view == View::CachedCommunity
            && !picker.template_copy.as_ref().is_some_and(personal_save::TemplateCopy::pending)
        {
            picker.refresh_cached_preview(ui, f, scope);
        }
        if picker.template_copy.is_some() {
            personal_save::draw_template_copy(&mut picker, bp, ui, f, scope, &mut y, step, &rect, &key,
                ready, input.as_ref(), wake);
            bp.bg_want = Some(id);
            bp.settings.layout = picker;
            return Some((y - top + 24.0 * s).max(f.view.height()));
        }
    }
    heading(ui, f, &mut y, t!("Local layouts"));
    bp.bg_want = Some(id);
    // Default Back must not overwrite the verified return from a gear or command.
    bp.preferred = config_return.or_else(|| Some(key(0)));
    let mode_note = InputModeState::resolve(
        client::app_controller(id),
        &client::controller_settings().families,
    )
    .layout_inactive_note();
    let cancel = layout_action_row(bp, ui, f, key(0), rect(y), icons::CARET_LEFT, t!("Back"), "");
    y += step;
    let new_detail = matches!(picker.view, View::KeyBinding(..) | View::ActionSetHelp | View::CachedCommunity);
    if cancel.activated && (!new_detail || ready) {
        picker.back();
    } else {
        match picker.view {
            View::PrivateActionSetEdit => {}
            View::Loading => note(ui, f, &mut y, t!("Loading…")),
            View::ActionSetHelp => {
                heading(ui, f, &mut y, t!("Action Sets"));
                note(ui, f, &mut y, t!("An action set groups bindings for a game context. Layers override a subset of those bindings."));
                let display=display_context(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref());
                if let Some(ctx)=display.ready(){
                    for set in &ctx.sets {
                        note(ui, f, &mut y, &format!("{} ({})", summary_caption(&set.title), if set.is_layer { t!("Layer") } else { t!("Action Set") }));
                    }
                } else { note(ui, f, &mut y, display.caption()); }
            }
            View::CachedCommunity => {
                let retired = picker.refresh_cached_preview(ui, f, scope);
                if retired {
                    picker.review_contact_retired |= ui.input(|i|i.pointer.primary_down());
                    bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                }
                heading(ui, f, &mut y, t!("Cached community layout (read-only)"));
                personal_save::restore_copy_preview(&mut picker, bp, ui, f, scope, key(40), !retired);
                if let Some((_, preview)) = picker.cached_community_preview(scope, catalog_login(f)) {
                    let column = Rect::from_min_size(pos2(left, y), vec2(width, 0.0));
                    y = paint_cached_community_provenance(ui, &mut bp.focus, preview, column, f.s,
                        f.t.text_dim, |index| key(19_700 + index));
                    let selector=key(19_699);
                    let (selected_set,change)=community_browse::review_set_control(
                        bp,ui,f,preview,&mut y,selector,picker.summary_set,ready && !retired);
                    let changing=change.is_some() || (!preview.action_sets.is_empty() && (f.lb || f.rb));
                    if selected_set==0 {
                        show_document(preview,bp,ui,f,&mut y,|index|key(20_000+index),ready&&!changing,key(0));
                        if preview.rows.is_empty() {note(ui,f,&mut y,t!("No legacy button mappings in this layout."));}
                    } else {
                        personal_save::paint_selected_review(preview,selected_set,bp,ui,f,&mut y,key(20_001));
                    }
                    let action_current = picker.community_action_current(scope, f);
                    if !action_current { note(ui, f, &mut y, t!("Controller unavailable")); }
                    let compatible = action_current && picker.personal_proof.as_ref().is_some_and(|source|
                        source.document.mappings().str("controller_type").is_some()
                            && source.document.mappings().str("controller_type") == preview.document.mappings().str("controller_type"));
                    if compatible {
                        let title = t!("Save a local copy");
                        let note = t!("Current layout stays active");
                        let body = f.view.intersect(ui.clip_rect());
                        let (row, hit) = if f.is_steam_skin() {
                            super::controller_templates_preview::preview_action(
                                bp, ui, key(40), left, y, width, body, icons::CHECK,
                                title, Some(note), f.s,
                            )
                        } else {
                            let row = rect(y);
                            (row, layout_action_row(bp, ui, f, key(40), row, icons::CHECK, title, note))
                        };
                        y = row.bottom() + 6.0 * s;
                        if hit.focused && (bp.focus.moved || hit.activated) && !body.contains_rect(row) {
                            summary_reveal(bp, row, top + (body.top() - f.view.top()), body, s);
                        }
                        if personal_action_ready(ui, f, ready && !changing, &hit, row) {
                            personal_save::open_template_copy(&mut picker, bp, ui, f, scope);
                        }
                    }
                    if let Some(next)=change {
                        community_browse::settle_review_set(bp,ui,&mut picker,selector,next);
                    }
                } else {
                    note(ui, f, &mut y, t!("Cached layout unavailable or changed."));
                    let row = rect(y);
                    let refresh = layout_action_row(bp, ui, f, key(41), row, icons::REFRESH, t!("Refresh"), "");
                    y += step;
                    if personal_action_ready(ui, f, ready && !retired, &refresh, row) {
                        picker.back();
                        ui.ctx().request_repaint();
                    }
                }
                if matches!(picker.notice, Some(Notice::ControllerSaveFailed)) {
                    note(ui, f, &mut y, t!("Could not verify the saved copy. Reopen the layout."));
                }
            }
            View::KeyBinding(control, gear) => {
                heading(ui, f, &mut y, &format!("{} · {}", control.name(),
                    if gear { t!("Binding settings") } else { t!("Edit binding") }));
                let dpad_index = DPAD_KEYS.iter().position(|&key| key == control);
                let live_cfg = controller_config(id);
                let stale_dpad = dpad_index.is_some()
                    && (picker.key_device != dpad_device_scope(picker.native_endpoint.as_ref())
                        || (client::STANDALONE_ARM && picker.key_device.is_none()));
                let stale_scope = !picker.key_scope_matches(&live_cfg, picker.native_endpoint.as_ref());
                if stale_dpad || stale_scope {
                    picker.cancel_stale_key_draft();
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                } else {
                let dpad = dpad_index.map(|_| DpadRows::read(picker.key_base.as_ref()));
                let native_dpad = dpad_index.zip(dpad.as_ref()).is_some_and(|(i, d)| d.native[i]);
                let native_shoulder = BUMPER_KEYS.contains(&control)
                    && picker.key_base.as_ref().is_some_and(|doc| doc.has_native_control(control));
                if let Some((i, d)) = dpad_index.zip(dpad.as_ref()) {
                    note(ui, f, &mut y, &format!("{} · {}", d.behavior, d.bindings[i]));
                }
                let mut save = false;
                if native_dpad || native_shoulder {
                    note(ui, f, &mut y, t!("This native game action cannot be edited as a legacy button binding."));
                } else if let Some(doc) = picker.key_draft.as_mut() {
                    if saved == BindingChoice::Auto && picker.key_base.as_ref() == Some(&LayoutDocument::automatic()) {
                        note(ui, f, &mut y, t!("Starting from a new automatic gamepad layout."));
                    }
                    let value = doc.legacy_map().0.get(&control).map(|outputs| outputs.iter()
                        .map(|v| v.display_label()).collect::<Vec<_>>().join(", "))
                        .filter(|v| !v.is_empty()).unwrap_or_else(|| t!("Default").to_owned());
                    note(ui, f, &mut y, &format!("{}: {}", t!("Current binding"), value));
                    if gear {
                        let has_override = doc.overrides().any(|(k, _)| k == control);
                        if has_override {
                            let clear = layout_action_row(bp, ui, f, key(1), rect(y), icons::RESTORE, t!("Remove this override"), "");
                            y += step;
                            if ready && clear.activated { doc.clear_binding(control); }
                        } else { note(ui, f, &mut y, t!("No custom override to remove.")); }
                    } else {
                        for (i, &out) in BUTTON_KEYS.iter().chain(DPAD_KEYS.iter()).enumerate() {
                            let row = layout_action_row(bp, ui, f, key(i + 1), rect(y), icons::CONTROLLER, out.name(), "");
                            y += step;
                            if ready && row.activated { doc.set_binding(control, &client::Output::Pad(out)); }
                        }
                    }
                    if picker.key_base.as_ref() != Some(doc) {
                        let hit = layout_action_row(bp, ui, f, key(20), rect(y), icons::CHECK,
                            t!("Save a local copy"), t!("Current layout stays active"));
                        y += step;
                        save = personal_action_ready(ui, f, ready, &hit, rect(y - step));
                    }
                } else { note(ui, f, &mut y, t!("Source layout unavailable. No changes can be saved.")); }
                if picker.key_failed {
                    note(ui, f, &mut y, t!("Could not verify the saved copy. Reopen the layout."));
                } else if picker.personal_edit.as_ref().is_some_and(|edit| edit.retry) {
                    note(ui, f, &mut y, t!("Could not save layout snapshots. You can retry."));
                }
                if save && !picker.key_failed {
                    use personal_save::CopySave;
                    let result = personal_guard(input.as_ref(), wake, || {
                        if !picker.key_scope_matches(&controller_config(id), picker.native_endpoint.as_ref()) {
                            return None;
                        }
                        let proof = picker.personal_proof.as_ref()?;
                        if let Some(edit) = picker.personal_edit.as_ref() {
                            if &edit.proof != proof.as_ref()
                                || !personal_template_surface(bp, ui, f, scope)
                                || !proof.current(bp, f, picker.native_endpoint.as_ref())
                                || !BUTTON_KEYS[..4].contains(&control) || gear
                                || edit.record.document().as_ref() != picker.key_base.as_ref() {
                                return None;
                            }
                            let draft = picker.key_draft.as_ref()?;
                            let raw = draft.write();
                            if !draft.native_actions().is_empty() || LayoutDocument::parse(&raw).ok().as_ref() != Some(draft) {
                                return None;
                            }
                            return Some(personal_save::save_copy(
                                || templates::save_personal_template(&proof.scope, Some(&edit.record),
                                    edit.record.origin.clone(), PersonalContent::Document(raw)),
                                || templates::personal_templates(&proof.scope).is_ok_and(|rows|
                                    rows.iter().any(|record| record == &edit.record)),
                            ));
                        }
                        if !proof.current(bp, f, picker.native_endpoint.as_ref())
                            || picker.key_base.as_ref() != Some(&proof.document)
                            || (dpad_index.is_some() && (picker.key_device != dpad_device_scope(picker.native_endpoint.as_ref()) || (client::STANDALONE_ARM && picker.key_device.is_none()))) {
                            return None;
                        }
                        let draft = picker.key_draft.as_ref()?;
                        let raw = draft.write();
                        if LayoutDocument::parse(&raw).ok().as_ref() != Some(draft) { return None; }
                        templates::save_personal_template(&proof.scope, None, proof.origin(), PersonalContent::Document(raw))
                            .ok().map(CopySave::Saved)
                    });
                    match result {
                        Some(CopySave::Saved(record)) => {
                            picker.clear_key_draft();
                            picker.catalog_opener = None;
                            picker.switch(View::PersonalTemplates);
                            picker.notice = Some(Notice::TemplateApplied);
                            picker.personal_record = Some(record);
                        }
                        Some(CopySave::Retry) => {
                            if let Some(edit) = picker.personal_edit.as_mut() { edit.retry = true; }
                        }
                        Some(CopySave::Retire) | None => picker.reject_key_save(),
                    }
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    ui.ctx().request_repaint();
                }
                }
            }
            View::Failed => {
                let rejected = matches!(picker.notice, Some(Notice::ControllerSaveFailed));
                note(ui, f, &mut y, if rejected {
                    t!("Could not save controller settings.")
                } else {
                    t!("Layout unavailable. Reopen the list to refresh.")
                });
                // A post-Verify refusal offers only Back. A fresh activation
                // from the returned card must load and verify again.
                if !rejected || picker.catalog_opener.is_none() {
                    let refresh = layout_action_row(bp, ui, f, key(1), rect(y), icons::REFRESH, t!("Refresh"), "");
                    y += step;
                    let can_reset = picker.catalog_opener.is_none() && saved != BindingChoice::Auto
                        && picker.selection.items.iter().any(|item| item.choice == BindingChoice::Auto);
                    let reset = can_reset && {
                        let hit = layout_action_row(bp, ui, f, key(2), rect(y), icons::RESTORE, t!("Reset to defaults"), "");
                        y += step;
                        hit.activated
                    };
                    if ready && refresh.activated {
                        if picker.catalog_opener.is_some() {
                            // A failed selected row returns through the same tab,
                            // scroll and exact card before taking any new action.
                            picker.back();
                        } else {
                            picker.reload_catalog(ui.ctx(), &f.app.local.steam_root, scope);
                        }
                    } else if ready && reset && picker.selection.select_default() {
                        picker.return_from_undo = false;
                        picker.preview(ui, f, scope);
                    }
                }
            }
            View::Keep(request) => {
                note(ui, f, &mut y, &describe_saved(&picker.selection, &saved));
                note(ui, f, &mut y, t!("The download can finish without changing this game's layout."));
                let confirm = layout_action_row(bp, ui, f, key(1), rect(y), icons::CHECK, t!("Keep current layout"), "");
                y += step;
                if ready && confirm.activated {
                    let mut keep = || with_settings(f, scope, |settings| {
                        settings.keep_game_layout(scope.owner, request)
                    }).unwrap_or(false);
                    let kept = request.app_id == id && match (input.as_ref(), wake) {
                        (Some(input), Some(stamp)) => input.if_current(stamp, keep).unwrap_or(false),
                        (None, None) => keep(),
                        _ => false,
                    };
                    picker.return_keep = None;
                    picker.notice = kept.then_some(Notice::Kept);
                    picker.switch(if kept { View::Browse } else { View::Failed });
                }
            }
            View::R5(page) => {
                if ready && picker.rear_scope().is_some()
                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    picker.back();
                    bp.focus.take_press();
                    bp.settings.layout = picker;
                    ui.ctx().request_repaint();
                    return Some(f.view.height());
                }
                let cfg = controller_config(id);
                let rear = picker.editing_rear();
                let rear_identity = &live_rear_bank;
                let rear_cfg = cfg.rear_display(id, rear_identity.as_ref());
                let program = rear.effective(&rear_cfg);
                let title = match page {
                    R5Page::Menu if rear != RearKey::R5 => t!("Back Grip Buttons"),
                    R5Page::Main if rear != RearKey::R5 => t!("Change command"),
                    R5Page::Menu => t!("R5 commands"),
                    R5Page::Main => t!("Select R5 command"),
                    R5Page::Trigger => t!("Press type"),
                    R5Page::Sub => t!("Select a gamepad subcommand"),
                    R5Page::Timing => t!("Multi-binding timing"),
                };
                let scoped_title = if rear == RearKey::R5 { title.to_owned() } else { format!("{} · {}", rear.label(), title) };
                heading(ui, f, &mut y, &scoped_title);
                note(ui, f, &mut y, t!("Per-game virtual gamepad mapping; no keyboard output."));
                if page == R5Page::Timing {
                    note(ui, f, &mut y, t!("Times are relative to activation. Held commands stop on release."));
                    let preview = Rect::from_min_size(pos2(left, y), vec2(width, 82.0 * s));
                    r5_timeline_ui(ui, preview, s, program);
                    y = preview.bottom();
                    note(ui, f, &mut y, t!("Primary duration 0 = original hold or pulse."));
                }
                if picker.r5_save_failed {
                    note(ui, f, &mut y, t!("Could not save; the previous binding is unchanged."));
                }
                if rear == RearKey::R5 && matches!(page,R5Page::Main | R5Page::Sub)
                    && controller_sheet_unit(bp,ui,f.view,s).is_some() {
                    let preview = layout_action_row(bp,ui,f,key(729),rect(y),icons::KEYBOARD,
                        t!("Keyboard preview"),t!("Not an output binding"));
                    y += step;
                    if ready && preview.activated {
                        picker.switch(View::R5(page));
                        picker.gap11.keys=true;
                        bp.settings.layout=picker;
                        ui.ctx().request_repaint();
                        return Some(y-top+64.0*s);
                    }
                }
                let grid = if matches!(page, R5Page::Main | R5Page::Sub) {
                    controller_sheet_unit(bp, ui, f.view, s).map(|u| {
                        let w = width.min(1390.0*u);
                        let board = Rect::from_min_size(pos2(f.view.center().x-w*0.5,y),vec2(w,468.0*u));
                        gap4_r5_legend(ui, board, u);
                        y = board.bottom()+8.0*u;
                        (board,u)
                    })
                } else { None };
                if grid.is_some() {
                    let selected = if page == R5Page::Main { program.main } else { program.sub };
                    if let Some(index) = R5Button::ALL.iter().position(|b| *b == selected) {
                        bp.preferred=Some(key(index+1));
                        if first_view_frame { bp.focus.current=bp.preferred; }
                    }
                }
                let scoped_r5 = (rear == RearKey::R5).then(|| cfg.scoped_r5(id, rear_identity.as_ref())).flatten();
                let mut rows = rear_rows(rear, page, program);
                if page == R5Page::Menu && scoped_r5.is_some() {
                    if !rear_restore_available(rear, &cfg, id, rear_identity.as_ref(), &rear_cfg) {
                        rows.retain(|(_, _, edit)| !matches!(edit, R5Edit::Restore));
                    } else if let Some(row) = rows.iter_mut().find(|(_, _, edit)| matches!(edit, R5Edit::Restore)) {
                        row.1 = t!("Inherit").into();
                    }
                }
                if page == R5Page::Menu
                    && let Some(row) = picker.rear_menu_return.take().and_then(|child| rear_menu_return_row(&rows, child))
                {
                    bp.focus.take_press();
                    restore_template_focus(bp, key(row + 1));
                }
                for (i, (label, value, edit)) in rows.into_iter().enumerate() {
                    let value = if matches!(edit,R5Edit::Open(R5Page::Main)) { preset_action_label(rear.mapping(&rear_cfg)).to_owned() } else { value };
                    let label = rear.localized(label);
                    let label = label.as_ref();
                    let hit = if let Some((board, u)) = grid
                        && let (R5Edit::Main(button) | R5Edit::Sub(button)) = edit {
                        let control = gap4_r5_rect(board, u, button);
                        let hit = bp.focus.item(ui, key(i+1), control, ui.clip_rect(), Place::Page);
                        let selected = !value.is_empty();
                        let ink = if hit.focused { egui::Color32::from_rgb(14,20,27) } else { egui::Color32::WHITE };
                        let bg = if hit.focused { egui::Color32::WHITE } else if selected { egui::Color32::from_rgb(53,72,92) }
                            else { egui::Color32::from_rgb(48,55,66) };
                        let qp = ui.painter().with_clip_rect(control.intersect(ui.clip_rect()));
                        qp.rect_filled(control, paint::radius(3.0*u), bg);
                        if hit.focused { bp.focus.hide_ring(); }
                        paint::line(&qp, control.center(), egui::Align2::CENTER_CENTER, label,
                            w::font_medium(26.0*u),ink,(control.width()-74.0*u).max(1.0));
                        if selected { qp.text(pos2(control.right()-14.0*u,control.center().y),egui::Align2::RIGHT_CENTER,
                            icons::CHECK,w::font(22.0*u),ink); }
                        hit
                    } else {
                        let hit = layout_action_row(bp, ui, f, key(i + 1), rect(y), icons::CONTROLLER, label, &value);
                        y += step;
                        hit
                    };
                    if ready && !bp.focus.moved && hit.activated && picker.claim_r5_editor_edit(input_frame) {
                        let editor = picker.rear_scope().cloned();
                        let direct_sub = picker.overview_r5 && picker.overview_rear_root() == R5Page::Sub
                            && page == R5Page::Sub && matches!(edit, R5Edit::Sub(_));
                        apply_rear_edit(&mut picker, page, program, edit, scoped_r5, |update| {
                            save_rear_selection(id, rear, update, &cfg, editor.as_ref(), input.as_ref(), wake,
                                rear_identity.as_ref().map(|scope| (&*bp, &*f, scope)))
                        });
                        if direct_sub && !picker.r5_save_failed && picker.view == View::R5(R5Page::Menu) {
                            picker.return_to_entry = true;
                            picker.overview_r5 = false;
                            picker.switch(View::Closed);
                        }
                        ui.ctx().request_repaint();
                        break;
                    }
                }
                if page==R5Page::Main && rear!=RearKey::R5 && rear.program(&rear_cfg).is_none() && picker.epoch==epoch {
                    for (i,raw) in REAR_SHELL_CHOICES.into_iter().enumerate() {
                        let selected=if rear.legacy(&cfg)==raw { t!("Selected") } else { "" };
                        let hit=layout_action_row(bp,ui,f,key(740+i),rect(y),icons::CONTROLLER,preset_action_label(raw),selected);
                        y+=step;
                        if ready && hit.activated && picker.claim_r5_editor_edit(input_frame) {
                            let ok=save_rear_selection(id,rear,RearSave::Simple(raw),&cfg,picker.rear_scope(),input.as_ref(),wake,
                                rear_identity.as_ref().map(|scope| (&*bp, &*f, scope)));
                            picker.r5_save_failed=!ok;
                            if ok { picker.back(); }
                            ui.ctx().request_repaint(); break;
                        }
                    }
                }
            }

            View::Browse => {
                if let Some(notice) = &picker.notice {
                    note(ui, f, &mut y, match notice {
                        Notice::SelectionPendingPersistence => t!("Layout selected. Preference persistence has not been confirmed."),
                        Notice::Kept => t!("Current layout kept."),
                        Notice::ControllerSaveFailed => t!("Could not save controller settings."),
                        Notice::TemplateApplied => t!("Layout snapshot saved. The game's current controller bindings were not changed."),
                        Notice::PersonalRenamed(..) => t!("Saved"),
                        Notice::TemplateReverted => t!("Reverted to previous controller template snapshot."),
                        Notice::TemplateSnapshotFailed(error) => error.message(),
                    });
                }
                let stage2_key = |tag: &'static str| {
                    Id::unique(("bp-stage2-ctrl", scope.owner, id, scope.opened, epoch, tag))
                };
                // Per-game virtual controller target selector (Aurora JSON only, never Steam VDF).
                let active_target = game_input::virtual_target(id);
                let target_row_value = game_input::virtual_target_row_value(id);
                let active_face = game_input::virtual_face_layout(id);
                let (tpl_store, tpl_status) = templates::load_store();
                let active_tpl_layout = tpl_store.layout_for(id);
                let mut cfg = controller_config(id);
                let menu_identity=picker.native_paint_scope(bp,ui,f,scope,&saved,&cfg);
                project_native_menu_rows(&mut cfg,menu_identity.as_ref());
                if matches!(tpl_status,templates::LayoutLoadStatus::Loaded | templates::LayoutLoadStatus::Missing)
                    && let Some(u)=controller_sheet_unit(bp,ui,f.view,s)
                    && let Some(pad)=gap4_touch_binding(&active_tpl_layout) {
                    note(ui,f,&mut y,t!("Right trackpad – local layout preference, not device settings."));
                    let sensitivity=pad.sensitivity_percent.or(active_tpl_layout.trackpad_sensitivity_percent).unwrap_or(100);
                    let mode=match pad.mode {
                        templates::BindingMode::Disabled=>t!("None").to_owned(),
                        templates::BindingMode::AsMouse=>t!("As mouse").to_owned(),
                        templates::BindingMode::JoystickCamera=>t!("Joystick camera").to_owned(),
                        templates::BindingMode::DirectionalPad=>t!("Directional pad").to_owned(),
                        templates::BindingMode::ScrollWheel=>t!("Scroll wheel").to_owned(),
                        templates::BindingMode::GameNativeDefault=>t!("Game default").to_owned(),
                        _=>t!("Custom layout behavior").to_owned(),
                    };
                    for (page,tag,title,value) in [
                        (Gap4Touch::Mode,"gap4-right-pad",t!("Right trackpad behavior"),mode),
                        (Gap4Touch::Sensitivity,"gap4-pad-sens",t!("Right trackpad sensitivity"),format!("{sensitivity}%")),
                    ] {
                        let id=stage2_key(tag); let row=rect(y);
                        if picker.gap4_touch_return==Some(page) { bp.focus.current=Some(id); picker.gap4_touch_return=None; }
                        let hit=layout_action_row(bp,ui,f,id,row,icons::CONTROLLER,title,&value);
                        if page==Gap4Touch::Sensitivity {
                            let track=Rect::from_min_size(pos2(row.left()+30.0*u,row.bottom()-10.0*u),vec2(row.width()-60.0*u,4.0*u));
                            let fraction=(f32::from(sensitivity)/200.0).clamp(0.0,1.0);
                            let p=ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
                            p.rect_filled(track,1,egui::Color32::from_rgb(77,84,95));
                            p.rect_filled(Rect::from_min_size(track.min,vec2(track.width()*fraction,track.height())),
                                1,egui::Color32::from_rgb(48,153,215));
                        }
                        y+=step;
                        if ready && hit.activated {
                            picker.gap4_touch_source=Some(active_tpl_layout.clone());
                            picker.gap4_touch_failed=false;
                            picker.switch(View::Gap4RightPad(page));
                            ui.ctx().request_repaint();
                            bp.settings.layout=picker;
                            return Some(y-top+64.0*s); // don't pass the opening input to another control
                        }
                    }
                }
                if let Some(origin) = read_only_scope.as_ref() {
                    // The preceding editor read already initialized its store.
                    // get(id) on the loaded records never manufactures defaults.
                    let cfg = controller_config_store().lock().unwrap_or_else(|e| e.into_inner())
                        .games.contains_key(&id).then(|| super::controller_view::ViewConfig {
                            radial_menu: super::controller_view::ViewMenu {
                                enabled: cfg.radial_menu.enabled, slots: cfg.radial_menu.slots.clone(),
                            },
                            touch_menu: super::controller_view::ViewMenu {
                                enabled: cfg.touch_menu.enabled, slots: cfg.touch_menu.slots.clone(),
                            },
                        });
                    super::controller_view::remember_saved_configuration(
                        bp, origin, &saved, tpl_store.get(id).cloned(), cfg,
                    );
                }

                let display=display_context(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref());
                let action_sets=display.ready();
                let rear_identity = action_sets.and_then(|sets| sets.rear_identity(id, &cfg));
                let rear_cfg = cfg.rear_display(id, rear_identity.as_ref());
                let action_reason=display.action_set_reason(&cfg);
                if f.is_steam_skin() {
                    if ready && action_reason.is_none() && f.lt {
                        picker.open_config_review(ReviewKind::ActionSet,ReviewOrigin::Stage("steam-action-set-bar"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    } else if ready && action_reason.is_none() && f.rt {
                        picker.open_config_review(ReviewKind::ActionSet,ReviewOrigin::Stage("steam-action-set-bar"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }
                    let game_title = f
                        .app
                        .state
                        .app_name(id)
                        .map(String::from)
                        .unwrap_or_else(|| format!("App {id}"));
                    let steam_input_enabled = InputModeState::resolve(
                        client::app_controller(id),
                        &client::controller_settings().families,
                    ) == InputModeState::SteamInputActive;
                    let (mut spec, row_actions) = build_steam_controller_spec(
                        game_title,
                        i18n::tr(active_tpl_layout.template_id.name_en()).to_owned(),
                        active_target,
                        target_row_value,
                        active_face,
                        steam_input_enabled,
                        &rear_cfg, action_sets.map(|d|&d.context), saved_stick_deadzone(id),
                    );
                    if let Some(reason)=action_reason{
                        if let Some((index,_))=row_actions.iter().enumerate().find(|(_,(_,action))|matches!(action,SteamRowAction::CycleActionSet)){
                            if let Some(row)=spec.binding_rows.get_mut(index){
                                row.input_label=t!("Browse Layouts").into();
                                row.mapped_action=reason.into();
                                row.activator=None;
                            }
                        }
                    }
                    if uses_full_steam_editor(bp, ui, f) {
                        let height = draw_steam_configurator_editor(
                            bp, ui, f, &mut picker, scope, id, top, ready, &saved,
                            &active_tpl_layout, &cfg, &rear_cfg, rear_identity.as_ref(), &spec, &row_actions,
                        );
                        picker.poll();
                        bp.settings.layout = picker;
                        return Some(height);
                    }
                    picker.editor_catalog_origin = None; // A full editor target cannot focus a compact row.
                    // Accessible fallback uses an independent explicit IMU endpoint
                    // on Gyro; other tabs retain the original native vpad roster.
                    let snapshot=client::poll_controllers();
                    let gyro_tab=client::STANDALONE_ARM && picker.steam_section==ControllerBindingSection::Gyro;
                    let endpoints=device_selection_rows(&snapshot,gyro_tab);
                    let selected=if gyro_tab{picker.gyro_native_endpoint.clone()}else{picker.native_endpoint.clone()};
                    if snapshot.controllers.len()>1 || selected.as_ref().is_some_and(|e|!endpoints.iter().any(|(v,_)|v==e)){
                        note(ui,f,&mut y,t!("Select controller"));
                        let clip=ui.clip_rect().intersect(f.view);
                        for (endpoint,label) in endpoints {
                            let target=device_selection_id(scope,epoch,false,gyro_tab,endpoint.id(),endpoint.generation());
                            let (row,hit)=device_selector_row(bp,ui,clip,rect(y),s,target,&label,selected.as_ref()==Some(&endpoint));
                            y=row.bottom()+6.0*s;
                            if ready && !bp.focus.moved && hit.activated && ui.is_enabled()
                                && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
                                && clip.contains_rect(row) && commit_device_row(&mut picker,endpoint,gyro_tab) {
                                bp.focus.take_press();
                                bp.focus.moved=true;ui.ctx().request_repaint();
                                bp.settings.layout=picker;return Some(y-top);
                            }
                        }
                    }
                    if client::STANDALONE_ARM && picker.steam_section==ControllerBindingSection::Joysticks {
                        let endpoint=selected_endpoint(&snapshot,picker.native_endpoint.as_ref());
                        let axis_state=axis_quick_presentation(&display_context(bp,ui,f,scope,&saved,picker.native_endpoint.as_ref()),
                            scope,&saved,&cfg,endpoint.as_ref(),overview_busy(f,id));
                        for (tag,field) in [("axis-stick-gain",AxisField::StickGain),("axis-stick-invert",AxisField::StickInvert),
                            ("axis-pad-gain",AxisField::PadGain),("axis-pad-invert",AxisField::PadInvert)] {
                            let row=rect(y);
                            let enabled=axis_state.value(field).is_some();
                            let row_id=stage2_key(tag);
                            if !enabled&&bp.focus.current==Some(row_id){
                                bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
                            }
                            let hit=enabled.then(||bp.focus.item(ui,row_id,row,ui.clip_rect(),Place::Page));
                            let focused=hit.as_ref().is_some_and(|h|h.focused);if focused{bp.focus.hide_ring();}
                            let value=axis_state.value(field).map_or_else(||axis_state.reason(field).into(),|t|field.current(t));
                            use cfg_paint::ControlVisualState as State;
                            cfg_paint::paint_inline_action_row(ui.painter(),row,s,focused,field.title(),&value,
                                if !enabled{State::Disabled}else if focused{State::Focused}else{State::Normal});
                            y+=step;
                            if let Some(hit)=hit.as_ref() && let Some(proof)=axis_state.proof
                                && !bp.focus.moved && personal_action_ready(ui,f,ready,hit,row){
                                picker.open_axis_review(field,ReviewOrigin::Stage(tag),bp,ui,f,scope,&saved,proof);
                                ui.ctx().request_repaint();bp.settings.layout=picker;return Some(y-top);
                            }
                        }
                    }
                    if picker.steam_section==ControllerBindingSection::Dpad {
                        let mode=if client::STANDALONE_ARM && selected_endpoint(&snapshot,picker.native_endpoint.as_ref()).is_some(){
                            let identity=picker.native_paint_scope(bp,ui,f,scope,&saved,&cfg);
                            scoped_dpad_saved(&cfg,id,identity.as_ref())
                        }else{None};
                        let row=rect(y);
                        let full=ui.clip_rect().contains_rect(row) && f.view.contains_rect(row);
                        let key=stage2_key("native-dpad-mode");
                        let hit=mode.is_some().then(||bp.focus.item(ui,key,row,ui.clip_rect(),Place::Page));
                        let focused=hit.as_ref().is_some_and(|h|h.focused);
                        if focused{bp.focus.hide_ring();}
                        use cfg_paint::ControlVisualState as State;
                        cfg_paint::paint_inline_action_row(ui.painter(),row,s,focused,t!("Native D-Pad mode (saved)"),
                            mode.map(native_dpad_mode_label).unwrap_or(t!("Unavailable")),
                            if mode.is_none(){State::Disabled}else if focused{State::Focused}else{State::Normal});
                        y+=step;
                        if ready && full && !bp.focus.moved && hit.is_some_and(|h|h.activated){
                            picker.open_dpad_review(ReviewOrigin::Stage("native-dpad-mode"),bp,ui,f,scope,&saved);
                            ui.ctx().request_repaint();bp.settings.layout=picker;return Some(y-top);
                        }
                    }
                    let gyro_mode=if gyro_tab{picker.gyro_paint_mode(bp,ui,f,scope,&saved,&cfg)}else{None};
                    if gyro_tab {
                        for (row,(_,act)) in spec.binding_rows.iter_mut().zip(row_actions.iter()){
                            if *act==SteamRowAction::CycleGyroBehavior{
                                row.input_label=t!("Per-controller gyro mode (saved)").into();
                                row.mapped_action=gyro_mode.zip(picker.gyro_editor_paint.as_ref())
                                    .map(|(mode,p)|gyro_scope::saved_label(mode,&p.identity,&cfg,scope.game))
                                    .unwrap_or_else(||t!("Unavailable").into());
                                row.is_modified=gyro_mode.is_some_and(|mode|mode!=GyroBehaviorMode::Inherit);
                            }
                        }
                    }
                    let section_rows: Vec<(&BindingRowSpec, SteamRowAction)> = spec
                        .binding_rows
                        .iter()
                        .zip(row_actions.into_iter())
                        .filter(|(_, (sec, _))| *sec == picker.steam_section)
                        .map(|(row, (_, act))| (row, act))
                        .collect();
                    let min_list_h = (section_rows.len().max(4) as f32)
                        * (steam_skin_controller::BINDING_ROW_HEIGHT + 8.0)
                        + 32.0
                        + if spec.gyro_supported {
                            0.0
                        } else {
                            steam_skin_controller::GYRO_BANNER_HEIGHT
                        };
                    let panel_h = ((steam_skin_controller::HEADER_HEIGHT
                        + steam_skin_controller::ACTION_SET_BAR_HEIGHT)
                        * s
                        + min_list_h.max(360.0 * s))
                    .max(480.0 * s);
                    let panel_rect = Rect::from_min_size(pos2(left, y), vec2(width, panel_h));
                    let layout = steam_skin_controller::compute_controller_layout(panel_rect, s);

                    // Paint pane backdrop (#141a21)
                    ui.painter().rect_filled(
                        layout.binding_pane,
                        CornerRadius::ZERO,
                        steam_skin_controller::SP_BG_PANE,
                    );

                    // Header interactive buttons
                    let edit_hit = bp.focus.item(
                        ui,
                        stage2_key("steam-hdr-edit"),
                        layout.header_edit_button,
                        ui.clip_rect(),
                        Place::Page,
                    );
                    let browse_hit = bp.focus.item(
                        ui,
                        stage2_key("steam-hdr-browse"),
                        layout.header_browse_button,
                        ui.clip_rect(),
                        Place::Page,
                    );
                    let focused_hdr = if edit_hit.focused {
                        Some(ControllerHeaderAction::EditLayout)
                    } else if browse_hit.focused {
                        Some(ControllerHeaderAction::BrowseTemplates)
                    } else {
                        None
                    };
                    if focused_hdr.is_some() {
                        bp.focus.hide_ring();
                    }
                    steam_skin_controller::paint_controller_header(
                        ui.painter(),
                        &layout,
                        &spec,
                        focused_hdr,
                        i18n::language(),
                        s,
                    );
                    if ready && browse_hit.activated {
                        picker.switch(View::Templates);
                    } else if ready && edit_hit.activated {
                        picker.steam_section = picker.steam_section.next();
                        ui.ctx().request_repaint();
                    }

                    // Action set tab strip (LB/RB or activate)
                    let action_tab_hit = bp.focus.item(
                        ui,
                        stage2_key("steam-action-set-bar"),
                        layout.action_set_bar,
                        ui.clip_rect(),
                        Place::Page,
                    );
                    if action_tab_hit.focused {
                        bp.focus.hide_ring();
                    }
                    steam_skin_controller::paint_action_set_tabs(
                        ui.painter(),
                        &layout,
                        &spec,
                        action_tab_hit.focused,
                        s,
                    );
                    if ready && action_reason.is_none() && action_tab_hit.activated {
                        picker.open_config_review(ReviewKind::ActionSet,ReviewOrigin::Stage("steam-action-set-bar"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    // Left section rail (7 ControllerBindingSections, >= 44px touch floor)
                    let rail_rect = layout.section_rail;
                    let rail_items = steam_skin_controller::compute_section_rail_rects(
                        rail_rect,
                        picker.steam_section,
                        None,
                        s,
                    );
                    let mut focused_section = None;
                    for (idx, (sec, item_rect)) in rail_items.into_iter().enumerate() {
                        let hit = bp.focus.item(
                            ui,
                            Id::unique(("bp-steam-ctrl-sec", scope.owner, id, scope.opened, epoch, idx)),
                            item_rect,
                            ui.clip_rect(),
                            Place::Page,
                        );
                        if hit.focused {
                            focused_section = Some(sec);
                            bp.focus.hide_ring();
                        }
                        if ready && hit.activated {
                            picker.steam_section = sec;
                            ui.ctx().request_repaint();
                        }
                    }
                    steam_skin_controller::paint_controller_section_rail(
                        ui.painter(),
                        rail_rect,
                        picker.steam_section,
                        focused_section,
                        i18n::language(),
                        s,
                    );

                    // Gyro unsupported warning banner (when target has no native gyro)
                    if let Some(banner_rect) = layout.gyro_banner_rect(spec.gyro_supported) {
                        steam_skin_controller::paint_gyro_unsupported_banner(
                            ui.painter(),
                            banner_rect,
                            &spec.target_device_label,
                            i18n::language(),
                            s,
                        );
                    }

                    // Right pane binding rows (with live Radial / Touch overlay preview in ActionSets)
                    let list_rect = layout.binding_list_rect(spec.gyro_supported);
                    let show_virtual_preview =
                        picker.steam_section == ControllerBindingSection::ActionSets;
                    let (rows_rect, preview_rect) = if show_virtual_preview && list_rect.width() >= 560.0 {
                        let split_gap = 10.0 * s;
                        let rows_w = (list_rect.width() * 0.57).max(260.0);
                        let rows_r = Rect::from_min_size(list_rect.min, vec2(rows_w, list_rect.height()));
                        let prev_pad = 12.0 * s;
                        let prev_left = (rows_r.right() + split_gap).min(list_rect.right());
                        let prev_right = (list_rect.right() - prev_pad).max(prev_left);
                        let prev_top = list_rect.top() + 10.0 * s;
                        let prev_max_h = (list_rect.height() - 20.0 * s).max(120.0);
                        let prev_min_h = (240.0 * s).min(prev_max_h);
                        let prev_h = (prev_right - prev_left + 36.0 * s).clamp(prev_min_h, prev_max_h);
                        let prev_r = Rect::from_min_size(
                            pos2(prev_left, prev_top),
                            vec2((prev_right - prev_left).max(0.0), prev_h),
                        );
                        (rows_r, Some(prev_r))
                    } else {
                        (list_rect, None)
                    };

                    let paddle_unit = if picker.steam_section == ControllerBindingSection::BackPaddles {
                        controller_sheet_unit(bp, ui, f.view, s)
                    } else { None };
                    let dpad_source_editable = picker.steam_section != ControllerBindingSection::Dpad || action_sets.is_none_or(|ctx|
                        DpadRows::from_context(Some(&ctx.context), &cfg).base_editable);
                    let mut focused_row_action = None;
                    for (idx, (row_spec, action)) in section_rows.into_iter().enumerate() {
                        let row_rect = layout.binding_row_rect(rows_rect, idx);
                        let row_id = Id::unique((
                                "bp-steam-ctrl-row",
                                scope.owner,
                                id,
                                scope.opened,
                                epoch,
                                picker.steam_section.index(),
                                idx,
                            ));
                        let gear_id = row_id.with("gap4-gear");
                        if matches!(action, SteamRowAction::InspectDpad(_))
                            && (!editable_key_source(&saved) || !dpad_source_editable)
                        {
                            steam_skin_controller::paint_binding_row(ui.painter(),row_rect,row_spec,false,s);
                            continue;
                        }
                        if gyro_tab && action==SteamRowAction::CycleGyroBehavior && gyro_mode.is_none(){
                            steam_skin_controller::paint_binding_row(ui.painter(),row_rect,row_spec,false,s);
                            continue;
                        }
                        let pair = if let (SteamRowAction::CycleBackPaddle(slot), Some(u)) = (action, paddle_unit) {
                            let band = layout.binding_row_rect(rows_rect, slot/2);
                            crate::bigpicture::steam_ui::gap5_geometry::gap4_paddle_span(band.width(),u,slot)
                                .map(|(x,w,gear)| (slot,band,u,x,w,gear))
                        } else { None };
                        if matches!(action,SteamRowAction::CycleBackPaddle(_)) && !cfg.extended_buttons_enabled {
                            steam_skin_controller::paint_binding_row(ui.painter(),row_rect,row_spec,false,s);
                            continue;
                        }
                        if let Some((slot,band,u,x,w,gear)) = pair {
                            let cell = Rect::from_min_size(pos2(band.left()+x,band.top()),vec2(w,band.height()));
                            let field = Rect::from_min_max(cell.min,pos2(gear.map_or(cell.right(),|g|band.left()+g-5.0*u),cell.bottom()));
                            let clip = rows_rect.intersect(ui.clip_rect());
                            let hit = bp.focus.item(ui,row_id,field,clip,Place::Page);
                            let text = format!("{}   {}",row_spec.input_glyph,row_spec.mapped_action);
                            let paint_control = |r:Rect,focused:bool,text:&str| {
                                let p = ui.painter().with_clip_rect(clip.intersect(r));
                                let (fill,ink) = if focused { (egui::Color32::WHITE,egui::Color32::from_rgb(14,20,27)) }
                                    else { (egui::Color32::from_rgb(52,57,67),egui::Color32::WHITE) };
                                p.rect_filled(r,paint::radius(3.0*u),fill);
                                paint::line(&p,r.center(),egui::Align2::CENTER_CENTER,text,w::font_medium(25.0*u),
                                    ink,(r.width()-18.0*u).max(1.0));
                            };
                            paint_control(field,hit.focused,&text);
                            if let Some(response)=hit.response { response.on_hover_text(&row_spec.input_label); }
                            let gear_hit = gear.map(|g| {
                                let r=Rect::from_min_max(pos2(band.left()+g,cell.top()),cell.max);
                                let h=bp.focus.item(ui,gear_id,r,clip,Place::Page);
                                paint_control(r,h.focused,icons::GEAR);
                                if let Some(res)=h.response { res.on_hover_text(t!("Edit commands")); }
                                (h.focused,h.activated)
                            }).unwrap_or((false,false));
                            if hit.focused || gear_hit.0 { bp.focus.hide_ring(); focused_row_action=Some(action); }
                            if ready && !bp.focus.moved
                                && R5EditorControl::from_activation(hit.activated, gear_hit.1).is_some() {
                                picker.open_rear_fallback(slot,gear_hit.1,ReviewOrigin::Row(picker.steam_section.index(),idx,gear_hit.1),scope,f,rear_identity.as_ref());
                                ui.ctx().request_repaint();
                            }
                            continue;
                        }
                        if let SteamRowAction::InspectDpad(i) = action
                            && let Some((key, gear)) = picker.key_return
                            && DPAD_KEYS[i] == key {
                            picker.key_return = None;
                            restore_template_focus(bp, if gear && row_rect.width() > 2.0 * paint::MIN_HIT_TARGET_PX {
                                gear_id
                            } else { row_id });
                        }
                        if matches!(action, SteamRowAction::CycleGyroBehavior) && picker.restore_gyro_focus {
                            bp.focus.current = Some(row_id);
                            picker.restore_gyro_focus = false;
                        }
                        let has_gear = matches!(action, SteamRowAction::CycleBackPaddle(_) | SteamRowAction::InspectDpad(_));
                        let (field,gear_rect)=if has_gear && row_rect.width()>2.0*paint::MIN_HIT_TARGET_PX {
                            let w=paint::MIN_HIT_TARGET_PX.max(40.0*s);
                            let g=Rect::from_min_max(pos2(row_rect.right()-w,row_rect.top()),row_rect.max);
                            (Rect::from_min_max(row_rect.min,pos2(g.left()-3.0*s,row_rect.bottom())),Some(g))
                        }else{(row_rect,None)};
                        let hit = bp.focus.item(ui,row_id,field,ui.clip_rect(),Place::Page);
                        if let Some(g)=gear_rect {
                            let gear=bp.focus.item(ui,gear_id,g,ui.clip_rect(),Place::Page);
                            paint::line(ui.painter(),g.center(),egui::Align2::CENTER_CENTER,icons::GEAR,w::font(20.0*s),ui.visuals().text_color(),g.width());
                            if ready && gear.activated && !bp.focus.moved {
                                if let SteamRowAction::InspectDpad(i) = action {
                                    picker.open_key_checked(DPAD_KEYS[i], true, &saved, &f.app.local.steam_root, scope,
                                        action_sets.map(|ctx| &ctx.document));
                                } else if let SteamRowAction::CycleBackPaddle(slot) = action {
                                    picker.open_rear_fallback(slot,true,ReviewOrigin::Row(picker.steam_section.index(),idx,true),scope,f,rear_identity.as_ref());
                                }
                                ui.ctx().request_repaint();
                            }
                        }
                        if hit.focused {
                            focused_row_action = Some(action);
                            bp.focus.hide_ring();
                        }
                        steam_skin_controller::paint_binding_row(
                            ui.painter(),
                            field,
                            row_spec,
                            hit.focused,
                            s,
                        );
                        if ready && hit.activated && picker.view==View::Browse {
                            let origin=ReviewOrigin::Row(picker.steam_section.index(),idx,false);
                            match action {
                                SteamRowAction::CycleVirtualTarget => {
                                    picker.open_config_review(ReviewKind::Target,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::ToggleFaceLayout => {
                                    picker.open_config_review(ReviewKind::Face,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleTriggerCurve => {
                                    picker.open_config_review(ReviewKind::Trigger,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleStickDeadzone => {
                                    picker.open_config_review(ReviewKind::Deadzone,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleBackPaddle(p) => {
                                    picker.open_rear_fallback(p,false,origin,scope,f,rear_identity.as_ref());
                                }
                                SteamRowAction::CycleGyroBehavior => {
                                    if ui.clip_rect().contains_rect(field) && f.view.contains_rect(field) && !bp.focus.moved{
                                        picker.open_gyro_review(origin,bp,ui,f,scope,&saved);
                                    }
                                }
                                SteamRowAction::InspectDpad(i) => {
                                    if !bp.focus.moved {
                                        picker.open_key_checked(DPAD_KEYS[i], false, &saved, &f.app.local.steam_root, scope,
                                            action_sets.map(|ctx| &ctx.document));
                                    }
                                }
                                SteamRowAction::CycleActionSet => {
                                    if action_reason.is_none(){
                                        picker.open_config_review(ReviewKind::ActionSet,origin,bp,f,scope,&saved);
                                    }else{
                                        picker.switch(View::Templates);
                                    }
                                }
                                SteamRowAction::CycleRadialMenuCount => {
                                    picker.preview_kind = VirtualMenuPreviewKind::Radial;
                                    picker.open_config_review(ReviewKind::RadialCount,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleRadialMenuSlot(slot_idx) => {
                                    picker.preview_kind = VirtualMenuPreviewKind::Radial;
                                    picker.preview_slot = slot_idx;
                                    picker.open_config_review(ReviewKind::RadialSlot(slot_idx),origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleTouchMenuCount => {
                                    picker.preview_kind = VirtualMenuPreviewKind::Touch;
                                    picker.open_config_review(ReviewKind::TouchCount,origin,bp,f,scope,&saved);
                                }
                                SteamRowAction::CycleTouchMenuSlot(slot_idx) => {
                                    picker.preview_kind = VirtualMenuPreviewKind::Touch;
                                    picker.preview_slot = slot_idx;
                                    picker.open_config_review(ReviewKind::TouchSlot(slot_idx),origin,bp,f,scope,&saved);
                                }
                            }
                            ui.ctx().request_repaint();
                        }
                    }

                    if let Some(prev_rect) = preview_rect.filter(|r| r.is_positive())
                        && let Some(identity) = menu_identity.as_ref()
                    {
                        let (requested, _) = resolve_preview_target(
                            focused_row_action, picker.preview_kind, picker.preview_slot, &cfg);
                        let focused_slot = match focused_row_action {
                            Some(SteamRowAction::CycleRadialMenuSlot(slot)
                                | SteamRowAction::CycleTouchMenuSlot(slot)) => Some(slot),
                            _ => None,
                        };
                        if let Some((kind, menu)) = [requested, requested.other()].into_iter()
                            .find_map(|kind| verified_menu_preview(&cfg, Some(identity), kind).map(|menu| (kind, menu)))
                        {
                            let clip = ui.clip_rect().intersect(list_rect).intersect(f.view);
                            let painter = ui.painter().with_clip_rect(clip);
                            draw_verified_menu_preview(bp, &mut picker, ui, f, &painter, prev_rect, clip,
                                stage2_key("steam-virtual-preview"), identity, kind, menu,
                                focused_slot.filter(|_| kind == requested), ready, s);
                        } else {
                            picker.virtual_menu_paint = None;
                        }
                    }

                    y = panel_rect.bottom() + 16.0 * s;
                } else {
                    let target_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("virtual-target"),
                        rect(y),
                        icons::CONTROLLER,
                        t!("Virtual controller target"),
                        &target_row_value,
                    );
                    y += step;
                    if ready && target_hit.activated {
                        picker.open_config_review(ReviewKind::Target,ReviewOrigin::Stage("virtual-target"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    // Per-game Face button labels (Xbox ABXY vs Nintendo BAYX).
                    let face_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("face-layout"),
                        rect(y),
                        icons::CONTROLLER,
                        t!("Face button labels"),
                        face_layout_label(active_face),
                    );
                    y += step;
                    if ready && face_hit.activated {
                        picker.open_config_review(ReviewKind::Face,ReviewOrigin::Stage("face-layout"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    // Action Set switcher, Gyro behavior, Stick deadzone, Trigger curve.
                    let action_set_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("action-set"),
                        rect(y),
                        icons::SLIDERS,
                        if action_reason.is_some(){t!("Browse Layouts")}else{t!("Active Action Set")},
                        &action_reason.map(str::to_owned).or_else(||action_sets.map(|ctx|ctx.label(&cfg))).unwrap_or_else(||t!("Unknown").into()),
                    );
                    y += step;
                    if ready && action_set_hit.activated {
                        if action_reason.is_none(){
                            picker.open_config_review(ReviewKind::ActionSet,ReviewOrigin::Stage("action-set"),bp,f,scope,&saved);
                        }else{picker.switch(View::Templates);}
                        ui.ctx().request_repaint();
                    }

                    let gyro_mode=picker.gyro_paint_mode(bp,ui,f,scope,&saved,&cfg);
                    if let Some(mode)=gyro_mode{
                        let gyro_hit=layout_action_row(bp,ui,f,stage2_key("gyro-behavior"),rect(y),
                            icons::SLIDERS,t!("Gyro behavior"),mode.label());
                        if ready && gyro_hit.activated {
                            picker.open_gyro_review(ReviewOrigin::Stage("gyro-behavior"),bp,ui,f,scope,&saved);
                            ui.ctx().request_repaint();
                        }
                    }else{
                        let r=rect(y);
                        let p=ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
                        paint::line(&p,r.left_center(),egui::Align2::LEFT_CENTER,t!("Gyro behavior"),w::font(16.0*f.s),
                            f.t.text_dim,r.width()*0.5);
                        paint::line(&p,r.right_center(),egui::Align2::RIGHT_CENTER,t!("Unavailable"),w::font(16.0*f.s),
                            f.t.text_dim,r.width()*0.5);
                    }
                    y += step;

                    let deadzone_val = saved_stick_deadzone(id).label();
                    let deadzone_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("stick-deadzone"),
                        rect(y),
                        icons::SLIDERS,
                        t!("Stick deadzone"),
                        &deadzone_val,
                    );
                    y += step;
                    if ready && deadzone_hit.activated {
                        picker.open_config_review(ReviewKind::Deadzone,ReviewOrigin::Stage("stick-deadzone"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    let trigger_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("trigger-curve"),
                        rect(y),
                        icons::SLIDERS,
                        t!("Trigger response curve"),
                        shown_curve(Some(&cfg)).label(),
                    );
                    y += step;
                    if ready && trigger_hit.activated {
                        picker.open_config_review(ReviewKind::Trigger,ReviewOrigin::Stage("trigger-curve"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    // Rear paddles L4 / R4 / L5 / R5
                    let bank_reviewable = rear_bank_reviewable(id, &saved, &cfg, rear_identity.as_ref());
                    for (idx, (tag, label, val)) in [
                        ("paddle-l4", "L4", RearKey::L4.mapping(&rear_cfg)),
                        ("paddle-r4", "R4", RearKey::R4.mapping(&rear_cfg)),
                        ("paddle-l5", "L5", RearKey::L5.mapping(&rear_cfg)),
                        ("paddle-r5", "R5", RearKey::R5.mapping(&rear_cfg)),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let p_hit = layout_action_row(
                            bp,
                            ui,
                            f,
                            stage2_key(tag),
                            rect(y),
                            icons::CONTROLLER,
                            label,
                            if bank_reviewable && cfg.extended_buttons_enabled { preset_action_label(val) } else { t!("Unavailable") },
                        );
                        y += step;
                        if ready && p_hit.activated && cfg.extended_buttons_enabled && bank_reviewable {
                            picker.open_rear_fallback(idx,false,ReviewOrigin::Stage(tag),scope,f,rear_identity.as_ref());
                            ui.ctx().request_repaint();
                        }
                    }

                    let r5_gear=layout_action_row(bp,ui,f,stage2_key("paddle-r5-gear"),rect(y),icons::GEAR,t!("Edit R5 commands"),
                        if bank_reviewable && cfg.extended_buttons_enabled { "" } else { t!("Unavailable") });
                    y+=step;
                    if ready && r5_gear.activated && picker.view==View::Browse && cfg.extended_buttons_enabled && bank_reviewable {
                        picker.open_rear_fallback(3,true,ReviewOrigin::Stage("paddle-r5-gear"),scope,f,rear_identity.as_ref());
                    }

                    // Radial menu & Touch menu (4-8 configurable slots)
                    let radial_summary = cfg.radial_menu.summary();
                    let radial_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("radial-menu"),
                        rect(y),
                        icons::SLIDERS,
                        t!("Radial menu"),
                        &radial_summary,
                    );
                    y += step;
                    if ready && radial_hit.activated {
                        picker.open_config_review(ReviewKind::RadialCount,ReviewOrigin::Stage("radial-menu"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    let touch_summary = cfg.touch_menu.summary();
                    let touch_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("touch-menu"),
                        rect(y),
                        icons::SLIDERS,
                        t!("Touch menu"),
                        &touch_summary,
                    );
                    y += step;
                    if ready && touch_hit.activated {
                        picker.open_config_review(ReviewKind::TouchCount,ReviewOrigin::Stage("touch-menu"),bp,f,scope,&saved);
                        ui.ctx().request_repaint();
                    }

                    // Built-in Steam Deck 7 templates browser + Action Layers summary.
                    let tpl_hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        stage2_key("builtin-templates"),
                        rect(y),
                        icons::SLIDERS,
                        t!("Steam Deck templates (7)"),
                        i18n::tr(active_tpl_layout.template_id.name_en()),
                    );
                    y += step;
                    note(ui, f, &mut y, &action_layers_summary(&active_tpl_layout));
                    if ready && tpl_hit.activated {
                        picker.switch(View::Templates);
                    }
                }
                if let Some(text) = mode_note {
                    note(ui, f, &mut y, text);
                }
                match picker.selection.saved_status(&saved) {
                    SavedStatus::Missing => note(
                        ui,
                        f,
                        &mut y,
                        t!("The saved layout is unavailable. Choose Automatic (default) or another layout to replace it."),
                    ),
                    SavedStatus::External => note(
                        ui,
                        f,
                        &mut y,
                        &t!("Layout preference · {layout}", layout = describe_entry(&picker.selection, &saved)),
                    ),
                    SavedStatus::Listed => {}
                }
                let request = with_settings(f, scope, |settings| settings.pending_auto_apply(scope.owner, id)).flatten();
                let keep_row_id = request.map(|req| Id::unique((key(usize::MAX), req.request_id)));
                let keep = request.filter(|request| {
                    let row = Id::unique((key(usize::MAX), request.request_id));
                    let hit = layout_action_row(bp, ui, f, row, rect(y), icons::CONTROLLER,
                        t!("Cancel automatic layout change"), "");
                    y += step;
                    hit.activated && ready && picker.displayed_request == Some(*request)
                });
                picker.displayed_request = request;
                picker.prune_browse_undo(&saved);
                let undo = picker.selection.undo.is_some() && {
                    let hit = layout_action_row(bp, ui, f, key(1), rect(y), icons::REFRESH, t!("Undo layout change"), "");
                    y += step;
                    hit.activated
                };
                let from_undo = std::mem::take(&mut picker.return_from_undo);
                let returned_keep = picker.return_keep.take();
                if let Some(choice) = picker.return_choice.take()
                    && let Some(slot) = browse_return_slot(
                        &picker.selection.items,
                        picker.selection.undo.as_ref(),
                        &choice,
                        from_undo,
                    )
                {
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(slot.checked_sub(2).and_then(|i| picker.selection.items.get(i))
                        .map_or_else(|| key(slot), |item| browse_item_id(key(usize::MAX - 1), key(slot), item)));
                } else if returned_keep.is_some()
                    && returned_keep == request
                    && let Some(row_id) = keep_row_id
                {
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(row_id);
                }
                if std::mem::take(&mut picker.start_in_catalog)
                    && !picker.selection.items.is_empty()
                {
                    let index = picker.selection.items.iter().position(|item| item.choice == saved).unwrap_or(0);
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(browse_item_id(key(usize::MAX - 1), key(index + 2), &picker.selection.items[index]));
                }
                let mut pick = None;
                for (i, item) in picker.selection.items.iter().enumerate() {
                    let is_saved = item.choice == saved;
                    let icon = if is_saved { icons::CHECK } else { icons::CONTROLLER };
                    let (label, value) = browse_entry_text(i, item, is_saved);
                    let row = browse_item_id(key(usize::MAX - 1), key(i + 2), item);
                    if layout_action_row(bp, ui, f, row, rect(y), icon, &label, &value).activated {
                        pick = Some(item.clone());
                    }
                    y += step;
                }
                if let Some(request) = keep {
                    picker.return_from_undo = false;
                    picker.return_keep = Some(request);
                    picker.switch(View::Keep(request));
                } else if ready && (if undo {
                    picker.return_from_undo = true;
                    picker.selection.select_previous()
                } else {
                    picker.return_from_undo = false;
                    pick.as_ref().and_then(|item| exact_catalog_index(&picker.selection.items, item))
                        .is_some_and(|index| picker.selection.select(index))
                }) {
                    picker.preview(ui, f, scope);
                }
            }
            View::Preview | View::Confirm => {
                if let Some(item) = &picker.selection.preview {
                    let selection = &picker.selection;
                    let target = describe_entry(selection, &item.choice);
                    if item.choice == saved {
                        note(ui, f, &mut y, &format!("{target} · {}", t!("Current")));
                    } else {
                        let current = describe_saved(selection, &saved);
                        note(ui, f, &mut y, &format!("{current}  →  {target}"));
                    }
                    if let Some(text) = mode_note {
                        note(ui, f, &mut y, text);
                    }
                    note(ui, f, &mut y, t!("Shared by local accounts and controllers for this game."));
                    note(ui, f, &mut y, t!("In-game layout support depends on the game and launch method."));
                    let confirm = picker.view == View::Confirm;
                    let label = if confirm { t!("Confirm layout change") } else { t!("Apply") };
                    let action_current = picker.community_action_current(scope, f);
                    let can_apply = item.choice != saved && action_current;
                    if item.choice != saved && !action_current { note(ui, f, &mut y, t!("Controller unavailable")); }
                    let change = can_apply && {
                        let hit = layout_action_row(bp, ui, f, key(1), rect(y), icons::CHECK, label, "");
                        y += step;
                        hit.activated && ready
                    };
                    let top_target = if can_apply && !confirm { key(1) } else { key(0) };
                    if let Some(doc) = &picker.document {
                        show_document(doc, bp, ui, f, &mut y, key, ready, top_target);
                    } else if item.choice == BindingChoice::Auto {
                        note(ui, f, &mut y, t!("Use the default settings"));
                    }
                    if change {
                        if confirm {
                            picker.preview(ui, f, scope);
                        } else {
                            picker.switch(View::Confirm);
                        }
                    }
                }
            }
            View::Templates => {
                note(ui, f, &mut y,
                    t!("Built-in Steam Deck controller templates. Snapshots are for preview only and do not change the game's current controller bindings."));
                let personal_row = rect(y);
                let personal = layout_action_row(bp, ui, f, key(1), personal_row, icons::CONTROLLER,
                    t!("Saved Layouts"), t!("Local Layouts"));
                y += step;
                if personal_action_ready(ui, f, ready, &personal, personal_row) {
                    picker.switch(View::PersonalTemplates);
                    ui.ctx().request_repaint();
                }
                // A full-skin template may return through this fallback after a
                // geometry change. Its old scroll is no longer valid here.
                picker.return_template_opener = None;
                let return_template = picker.return_template.take();
                for (idx, tpl_id) in ControllerTemplateId::ALL.into_iter().enumerate() {
                    let card = key(idx + 2);
                    if return_template == Some(tpl_id) {
                        restore_template_focus(bp, card);
                    }
                    let value = if chooser_evidence.snapshots.contains(&tpl_id) { t!("Saved") }
                        else if !snapshot_template_supported(tpl_id) { t!("Unavailable") } else { "" };
                    // No selection check/icon for a descriptive saved copy.
                    let icon = icons::CONTROLLER;
                    let hit = layout_action_row(
                        bp,
                        ui,
                        f,
                        card,
                        rect(y),
                        icon,
                        i18n::tr(tpl_id.name_en()),
                        value,
                    );
                    y += step;
                    if ready && hit.activated {
                        picker.switch(View::TemplatePreview(tpl_id));
                    }
                }
            }
            View::PersonalTemplates => {
                note(ui, f, &mut y, t!("Saving this snapshot does not change the game's current controller bindings."));
                if matches!(picker.notice, Some(Notice::PersonalRenamed(id, revision))
                    if picker.personal_record.as_ref().is_some_and(|r| r.id == id && r.revision == revision))
                {
                    note(ui, f, &mut y, t!("Saved"));
                } else if matches!(picker.notice, Some(Notice::TemplateApplied)) {
                    note(ui, f, &mut y, t!("Layout snapshot saved. The game's current controller bindings were not changed."));
                } else if matches!(picker.notice, Some(Notice::ControllerSaveFailed)) {
                    note(ui, f, &mut y, t!("Could not verify the saved copy. Reopen the layout."));
                }
                // The cached proof is a shallow Arc for passive drawing only.
                // Waiting for a bounded refresh never consumes return anchors.
                let proof = personal_ready.then(||picker.personal_proof.clone()).flatten();
                if personal_checking {
                    note(ui,f,&mut y,t!("Checking layout"));
                }else if let Some(proof) = proof {
                    if !picker.personal_rows_checked {
                        picker.personal_rows_checked=true;
                        if picker.personal_rows.is_none(){
                            picker.personal_rows = templates::personal_templates(&proof.scope).ok();
                        }
                    }
                    if picker.personal_rename.is_some() {
                        personal_save::draw_rename(&mut picker, &proof, bp, ui, f, &mut y, step, &rect, &key,
                            ready, input.as_ref(), wake);
                    } else if let Some(rows) = picker.personal_rows.as_ref() {
                        enum Action { New, Select(PersonalTemplate), Edit(PersonalTemplate, client::Control),
                            Rename(PersonalTemplate), AskUse, Use(PersonalTemplate), AskDelete,
                            Delete(PersonalTemplate), CancelConfirm, Refresh }
                        let mut action = None;
                        if let Some(record) = picker.personal_record.clone() {
                            if !rows.contains(&record) {
                                picker.personal_record = None;
                                picker.personal_delete = false;
                                picker.personal_confirm = false;
                                picker.personal_review = None;
                                picker.return_personal_detail = None;
                                picker.personal_record_opener = None;
                                picker.notice = Some(Notice::ControllerSaveFailed);
                                picker.switch(View::PersonalTemplates);
                            } else {
                                note(ui, f, &mut y, &format!("{} · {} {}", personal_title(&record), t!("Version"), record.revision));
                                if picker.personal_delete {
                                    note(ui, f, &mut y, t!("Delete"));
                                    let row = rect(y);
                                    let hit = layout_action_row(bp, ui, f, key(1), row, icons::RESTORE, t!("Cancel"), "");
                                    y += step;
                                    if personal_action_ready(ui, f, ready, &hit, row) { action = Some(Action::CancelConfirm); }
                                    let row = rect(y);
                                    let hit = layout_action_row(bp, ui, f, key(2), row, icons::CHECK, t!("Delete"), "");
                                    y += step;
                                    if action.is_none() && personal_action_ready(ui, f, ready, &hit, row) {
                                        action = Some(Action::Delete(record.clone()));
                                    }
                                } else if picker.personal_confirm {
                                    // Review the exact same record/proof/document captured on Apply.
                                    // Unknown/changed source is never silently replaced.
                                    let document = game_input::personal_template_document(&proof.scope, &record, &proof.document);
                                    let matches = document.as_ref().is_some_and(|doc|
                                        picker.personal_review.as_ref().is_some_and(|review| review.matches(&proof, &record, doc)));
                                    note(ui, f, &mut y, t!("Confirm layout change"));
                                    if first_view_frame || personal_first_ready { restore_template_focus(bp, key(1)); }
                                    let cancel_row = rect(y);
                                    let hit = layout_action_row(bp, ui, f, key(1), cancel_row, icons::RESTORE, t!("Cancel"), "");
                                    y += step;
                                    if personal_action_ready(ui, f, ready, &hit, cancel_row) { action = Some(Action::CancelConfirm); }
                                    if matches {
                                        let preview = Preview::new(document.unwrap());
                                        let frame = ui.ctx().cumulative_frame_nr();
                                        show_personal_full_review(&preview, bp, ui, f, &mut y, key, ready, key(1));
                                        let deliberate = picker.personal_review.as_ref().is_some_and(|review| review.deliberate(frame));
                                        let confirm_row = rect(y);
                                        let hit = layout_action_row(bp, ui, f, key(2), confirm_row, icons::CHECK, t!("Confirm layout change"), "");
                                        y += step;
                                        if action.is_none() && deliberate && personal_action_ready(ui, f, ready, &hit, confirm_row) {
                                            action = Some(Action::Use(record.clone()));
                                        }
                                        if ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
                                            && let Some(review) = picker.personal_review.as_mut() {
                                            review.first_painted.get_or_insert(frame);
                                        }
                                    } else {
                                        picker.personal_review = None;
                                        note(ui, f, &mut y, t!("Source layout unavailable"));
                                    }
                                } else {
                                    if let Some(anchor) = picker.return_personal_detail.take().filter(|anchor| anchor.matches(&record)) {
                                        let scroll = bp.scroller("page");
                                        y += scroll.pos - anchor.scroll;
                                        *scroll = Default::default();
                                        scroll.pos = anchor.scroll;
                                        scroll.target = anchor.scroll;
                                        restore_template_focus(bp, key(1));
                                        ui.ctx().request_repaint();
                                    }
                                    let mut review_transition=false;
                                    if let Some(doc) = game_input::personal_template_document(&proof.scope, &record, &proof.document) {
                                        let preview=Preview::new(doc);
                                        let selector=key(89);
                                        let (selected_set,change)=community_browse::review_set_control(
                                            bp,ui,f,&preview,&mut y,selector,picker.summary_set,ready);
                                        review_transition=change.is_some() || (!preview.action_sets.is_empty() && (f.lb || f.rb));
                                        let ready=ready && !review_transition;
                                        let row = rect(y);
                                        let hit = layout_action_row(bp, ui, f, key(1), row, icons::CHECK, t!("Apply"), "");
                                        y += step;
                                        if personal_action_ready(ui, f, ready, &hit, row) { action = Some(Action::AskUse); }
                                        if record.document().is_some() {
                                            let row = rect(y);
                                            let hit = layout_action_row(bp, ui, f, key(90), row, icons::CONTROLLER, t!("Rename"), "");
                                            y += step;
                                            if std::mem::take(&mut picker.personal_rename_return) {
                                                restore_template_focus(bp, key(90));
                                            }
                                            if action.is_none() && personal_action_ready(ui, f, ready, &hit, row) {
                                                action = Some(Action::Rename(record.clone()));
                                            }
                                        }
                                        // A real edit of this saved copy, never replacement by the
                                        // active layout. Legacy overrides preserve all other VDF keys.
                                        // Native actions are kept opaque and can only be copied whole.
                                        if preview.native==0 {
                                            for (i, &control) in BUTTON_KEYS[..4].iter().enumerate() {
                                                let row = rect(y);
                                                let hit = layout_action_row(bp, ui, f, key(i+10), row, icons::CONTROLLER,
                                                    &format!("{} · {}", t!("Edit binding"), control.name()), "");
                                                y += step;
                                                if action.is_none() && personal_action_ready(ui, f, ready, &hit, row) {
                                                    action = Some(Action::Edit(record.clone(), control));
                                                }
                                            }
                                        }
                                        // Actual parsed record, independent of Apply or editor permission.
                                        // No active-layout fallback when this saved source is unavailable.
                                        if selected_set==0 {
                                            show_document(&preview,bp,ui,f,&mut y,|index|key(usize::MAX-6).with(index),ready,key(0));
                                        } else {
                                            personal_save::paint_selected_review(&preview,selected_set,bp,ui,f,&mut y,key(usize::MAX-6));
                                        }
                                        if let Some(next)=change {
                                            community_browse::settle_review_set(bp,ui,&mut picker,selector,next);
                                        }
                                    } else {
                                        picker.summary_set=0;
                                        note(ui, f, &mut y, t!("Source layout unavailable"));
                                        if let PersonalContent::Preview(layout) = &record.content {
                                            note(ui, f, &mut y, &action_layers_summary(layout));
                                            if let Some(paddles) = layout.back_paddles {
                                                note(ui, f, &mut y, &template_back_paddles_summary(paddles));
                                            }
                                        }
                                    }
                                    let row = rect(y);
                                    let hit = layout_action_row(bp, ui, f, key(3), row, icons::RESTORE, t!("Delete"), "");
                                    y += step;
                                    if action.is_none() && personal_action_ready(ui, f, ready && !review_transition, &hit, row) {
                                        action = Some(Action::AskDelete);
                                    }
                                }
                            }
                        } else {
                            let returned = picker.return_personal_record.take().filter(|anchor|
                                anchor.scope == proof.scope && rows.iter().filter(|record| anchor.matches(record)).count() == 1);
                            if let Some(anchor) = &returned {
                                let scroller = bp.scroller("page");
                                y += scroller.pos - anchor.scroll;
                                *scroller = Default::default();
                                scroller.pos = anchor.scroll;
                                scroller.target = anchor.scroll;
                                ui.ctx().request_repaint();
                            }
                            let row = rect(y);
                            let hit = layout_action_row(bp, ui, f, key(1), row, icons::CHECK, t!("Save layout snapshot"),
                                t!("Current layout stays active"));
                            y += step;
                            if personal_action_ready(ui, f, ready, &hit, row) { action = Some(Action::New); }
                            let row = rect(y);
                            let hit = layout_action_row(bp, ui, f, key(2), row, icons::REFRESH, t!("Refresh"), "");
                            y += step;
                            if action.is_none() && personal_action_ready(ui, f, ready, &hit, row) { action = Some(Action::Refresh); }
                            if rows.is_empty() {
                                note(ui, f, &mut y, t!("No saved layouts available."));
                            }
                            for (i, record) in rows.iter().enumerate() {
                                let row = rect(y);
                                let record_key = key(usize::MAX - 4).with((record.id, record.revision));
                                if returned.as_ref().is_some_and(|anchor| anchor.matches(record)) {
                                    restore_template_focus(bp, record_key);
                                    let clip = f.view.intersect(ui.clip_rect());
                                    let scroll = bp.scroller("page");
                                    if let Some((start, end)) = community_browse::restored_card_reveal_span(scroll.pos, row, clip) {
                                        scroll.reveal(start, end, clip.height(), 4.0 * s);
                                        ui.ctx().request_repaint();
                                    }
                                }
                                let hit = layout_action_row(bp, ui, f, record_key, row, icons::CONTROLLER,
                                    &format!("{}. {}", i + 1, personal_title(record)), t!("Saved"));
                                y += step;
                                if action.is_none() && personal_action_ready(ui, f, ready, &hit, row) {
                                    action = Some(Action::Select(record.clone()));
                                }
                            }
                        }
                        if let Some(action) = action {
                            // Previously the strict per-paint proof preceded
                            // every intent, including entering a review/edit.
                            // Re-run that exact proof at the actual input;
                            // the display projection is never authorization.
                            if personal_guard(input.as_ref(),wake,||
                                (personal_template_surface(bp,ui,f,scope)
                                    && proof.current(bp,f,picker.native_endpoint.as_ref())).then_some(())).is_none(){
                                picker.retire_personal_navigation();
                                picker.switch(View::Templates);
                                picker.choose_tab=0;
                                bp.focus.take_press();bp.focus.current=None;bp.focus.moved=true;
                            }else{match action {
                                Action::Select(record) => {
                                    let exact = personal_record_current_with(&proof.scope, &record,
                                        || templates::personal_templates(&proof.scope));
                                    if personal_guard(input.as_ref(), wake, || (exact
                                        && personal_template_surface(bp,ui,f,scope)
                                        && proof.current(bp,f,picker.native_endpoint.as_ref())).then_some(())).is_none() {
                                        picker.reject_personal_record();
                                    } else {
                                        picker.summary_set=0;
                                        picker.personal_record_opener = Some(PersonalRecordOpener {
                                            scope: record.scope.clone(), id: record.id, revision: record.revision,
                                            scroll: bp.scroller("page").pos.max(0.0),
                                        });
                                        picker.personal_record = Some(record);
                                        picker.switch(View::PersonalTemplates);
                                    }
                                }
                                Action::AskUse => {
                                    let review = picker.personal_record.as_ref().and_then(|record| {
                                        let exact = personal_record_current_with(&proof.scope, record,
                                            || templates::personal_templates(&proof.scope));
                                        personal_guard(input.as_ref(), wake, || (exact
                                            && personal_template_surface(bp,ui,f,scope)
                                            && proof.current(bp,f,picker.native_endpoint.as_ref())).then_some(()))?;
                                        game_input::personal_template_document(&proof.scope, record, &proof.document)
                                            .map(|document| PersonalReview { proof: proof.as_ref().clone(), record: record.clone(),
                                                document, first_painted: None, origin_scroll: bp.scroller("page").pos.max(0.0) })
                                    });
                                    if let Some(review) = review {
                                        picker.personal_confirm = true;
                                        picker.switch(View::PersonalTemplates);
                                        picker.personal_review = Some(review);
                                    } else {
                                        picker.reject_personal_record();
                                    }
                                }
                                Action::AskDelete => { picker.personal_delete = true; picker.switch(View::PersonalTemplates); }
                                Action::CancelConfirm => { picker.cancel_personal_review(); }
                                Action::Edit(record, control) => {
                                    if let Some(doc) = game_input::personal_template_document(&proof.scope, &record, &proof.document)
                                        .filter(|doc| doc.native_actions().is_empty()) {
                                        picker.switch(View::KeyBinding(control, false));
                                        picker.key_device = None;
                                        picker.key_action_set = None;
                                        picker.key_endpoint = Some(picker.native_endpoint.clone());
                                        picker.key_base = Some(doc.clone());
                                        picker.key_draft = Some(doc);
                                        picker.key_failed = false;
                                        picker.personal_edit = Some(PersonalEdit { proof: proof.as_ref().clone(), record, retry: false });
                                    }
                                }
                                Action::Rename(record) => {
                                    picker.notice = None;
                                    picker.personal_rename = personal_save::PersonalRename::new(proof.clone(), record,
                                        key(91), ui.ctx().cumulative_frame_nr());
                                    bp.focus.take_press();
                                    bp.focus.moved = true;
                                }
                                Action::Refresh => {
                                    picker.personal_rows = templates::personal_templates(&proof.scope).ok();
                                    picker.switch(View::PersonalTemplates);
                                }
                                Action::Use(record) => {
                                    let result = personal_guard(input.as_ref(), wake, || {
                                        if !picker.personal_confirm || !proof.current(bp, f, picker.native_endpoint.as_ref()) { return None; }
                                        let document = game_input::personal_template_document(&proof.scope, &record, &proof.document)?;
                                        if !picker.personal_review.as_ref().is_some_and(|review| review.matches(&proof,&record,&document)
                                            && review.deliberate(ui.ctx().cumulative_frame_nr())) { return None; }
                                        // Only this explicit second action may choose the managed
                                        // document. Recheck the source, current record and exact
                                        // managed document, whether reused or freshly materialized.
                                        let item = game_input::materialize_personal_choice(&proof.scope, &record, &proof.document,
                                            &proof.choice, proof.revision, &proof.root)?;
                                        if !proof.current(bp, f, picker.native_endpoint.as_ref())
                                            || !game_input::personal_choice_still_verified(&proof.scope, &record,
                                                &proof.document, &proof.root, &item.choice) { return None; }
                                        // A saved snapshot can be the already selected exact Custom
                                        // layout. This verified no-op neither writes a selection
                                        // nor throws away its scoped overrides under a new id.
                                        if item.choice == saved {
                                            if !client::ActionSetSummary::personal_copy_selection_current(
                                                proof.visit.owner, proof.actor_login, proof.visit.game,
                                                proof.revision, &saved,
                                            ) { return None; }
                                            picker.selection.preview = None;
                                            return Some(true);
                                        }
                                        if !picker.selection.items.contains(&item) { picker.selection.items.push(item.clone()); }
                                        picker.selection.preview = Some(item);
                                        picker.selection.commit(scope, &saved, |choice| {
                                            with_settings(f, scope, |settings| settings.save_controller_layout(scope.owner, id, &saved, choice))
                                                .unwrap_or(false) && client::app_binding(id) == *choice
                                        }).then_some(false)
                                    });
                                    if let Some(kept) = result {
                                        // Real selected preference read back; not live device apply.
                                        picker.notice = Some(if kept { Notice::Kept } else { Notice::SelectionPendingPersistence });
                                        picker.return_choice = Some(client::app_binding(id));
                                        picker.switch(View::Browse);
                                    } else {
                                        picker.selection.preview = None;
                                        picker.notice = Some(Notice::ControllerSaveFailed);
                                        picker.personal_confirm = false;
                                        picker.personal_review = None;
                                        picker.switch(View::PersonalTemplates);
                                    }
                                }
                                Action::New => {
                                    picker.summary_set=0;
                                    let result = personal_guard(input.as_ref(), wake, || {
                                        if !proof.current(bp, f, picker.native_endpoint.as_ref()) { return None; }
                                        templates::save_personal_template(&proof.scope, None, proof.origin(),
                                            PersonalContent::Document(proof.document.write())).ok()
                                    });
                                    if let Some(record) = result {
                                        picker.personal_record_opener = Some(PersonalRecordOpener {
                                            scope: record.scope.clone(), id: record.id, revision: record.revision, scroll: 0.0,
                                        });
                                        picker.personal_record = Some(record);
                                        picker.personal_rows = templates::personal_templates(&proof.scope).ok();
                                        picker.notice = Some(Notice::TemplateApplied);
                                        picker.switch(View::PersonalTemplates);
                                    } else { picker.notice = Some(Notice::ControllerSaveFailed); }
                                }
                                Action::Delete(record) => {
                                    let result = personal_guard(input.as_ref(), wake, || {
                                        if !proof.current(bp, f, picker.native_endpoint.as_ref()) { return None; }
                                        templates::delete_personal_template(&proof.scope, &record).ok()
                                    });
                                    if result.is_some() {
                                        picker.personal_record = None;
                                        picker.personal_delete = false;
                                        picker.personal_rows = templates::personal_templates(&proof.scope).ok();
                                        picker.notice = None;
                                        picker.switch(View::PersonalTemplates);
                                    } else { picker.notice = Some(Notice::ControllerSaveFailed); }
                                }
                            }}
                            ui.ctx().request_repaint();
                        }
                    } else {
                        // Missing readback cannot permanently consume Back.
                        picker.return_personal_record = None;
                        picker.return_personal_detail = None;
                        picker.personal_review = None;
                        note(ui, f, &mut y, t!("Layout unavailable. Reopen the list to refresh."));
                    }
                } else {
                    picker.return_personal_record = None;
                    picker.return_personal_detail = None;
                    picker.personal_review = None;
                    note(ui, f, &mut y, t!("Source layout unavailable. No changes can be saved."));
                }
            }
            View::TemplatePreview(tpl_id) => {
                let tpl = tpl_id.template();
                let preview_layout = picker.personal_proof.as_ref()
                    .filter(|proof| personal_ready && proof.visit == scope)
                    .map(|proof| GameControllerLayout::for_personal_template(&proof.scope, tpl_id))
                    .unwrap_or_else(|| GameControllerLayout::for_app(id, tpl_id));
                note(ui, f, &mut y, i18n::tr(tpl.name_en));
                note(ui, f, &mut y, i18n::tr(tpl.description_en));
                if snapshot_template_supported(tpl_id) {
                    note(ui, f, &mut y, &action_layers_summary(&preview_layout));
                } else {
                    note(ui, f, &mut y, t!("Unavailable"));
                }
                if let Some(Notice::TemplateSnapshotFailed(error)) = &picker.notice {
                    note(ui, f, &mut y, error.message());
                }
                if snapshot_template_supported(tpl_id) {
                    let flags_text = t!("Gyro: {gyro} · Nintendo ABXY Swap: {swap}",
                        gyro = if tpl.gyro_enabled { t!("On") } else { t!("Off") },
                        swap = if tpl.nintendo_face_swap { t!("On") } else { t!("Off") });
                    note(ui, f, &mut y, &flags_text);
                    note(
                        ui,
                        f,
                        &mut y,
                        t!("Saving this snapshot does not change the game's current controller bindings."),
                    );
                    // The worker projection only controls presentation.
                    // Actual save still independently verifies fresh source.
                    let can_save = personal_template_surface(bp, ui, f, scope)
                        && personal_ready && picker.personal_proof.is_some();
                    if personal_checking {
                        note(ui,f,&mut y,t!("Checking layout"));
                    }else if !can_save {
                        note(ui, f, &mut y, t!("Source layout unavailable. No changes can be saved."));
                    }
                    personal_save::restore_copy_preview(&mut picker, bp, ui, f, scope, key(1), can_save);
                    let apply_hit = can_save.then(|| layout_action_row(
                        bp,
                        ui,
                        f,
                        key(1),
                        rect(y),
                        icons::CHECK,
                        t!("Save layout snapshot"),
                        "",
                    ));
                    if apply_hit.is_some() { y += step; }
                    if let Some(apply_hit) = apply_hit
                        && personal_action_ready(ui, f, ready, &apply_hit, rect(y - step)) {
                        personal_save::open_template_copy(&mut picker, bp, ui, f, scope);
                    }
                    for binding in &tpl.bindings {
                        if binding.source == templates::InputSource::BackGrip
                            && let Some(paddles) = preview_layout.back_paddles
                        {
                            note(ui, f, &mut y, &template_back_paddles_summary(paddles));
                            continue;
                        }
                        let line = format!(
                            "{}  →  {}",
                            i18n::tr(binding.source.label_en()),
                            template_mode_label(binding.mode)
                        );
                        note(ui, f, &mut y, &line);
                    }
                } // Placeholder has no verified bindings, flags or save action.
            }
            View::Closed | View::Calibration | View::GyroCalibration | View::Verified | View::GyroIntro | View::GyroChoices
            | View::OverviewHelp | View::OverviewPaddle(..) | View::OverviewGyro | View::OdinMotion | View::Gap4RightPad(_) | View::ConfigChoice => {}
        }
    }
    // The visible Back row, like B, must retire a queued verification before
    // polling it. Only the explicit second action can arm View::Verified.
    picker.poll();
    if picker.view == View::Preview && is_file_layout(&saved)
        && picker.selection.preview.as_ref().is_some_and(|entry| entry.choice == saved)
        && let (Some(origin), Some(doc)) = (read_only_scope.as_ref(), picker.document.as_ref())
    {
        super::controller_view::remember_parsed_document(bp, origin, &saved, &doc.document);
    }
    if picker.view == View::Verified {
        let current_roster = editor_input_roster(&client::poll_controllers());
        let mut commit = || {
            if !picker.apply_roster_current(current_roster.as_ref()) { return false; }
            if picker.preview_origin.as_ref().is_none_or(|origin|
                !origin.current(scope, catalog_login(f), picker.selection.preview.as_ref()))
                || !picker.preview_version_current(scope, f) { return false; }
            picker.selection.commit(scope, &saved, |choice| {
                with_settings(f, scope, |settings| settings.save_controller_layout(scope.owner, id, &saved, choice))
                    .unwrap_or(false)
            })
        };
        let ok = match (input, wake) {
            (Some(input), Some(stamp)) => input.if_current(stamp, commit).unwrap_or(false),
            (None, None) => commit(),
            _ => false,
        };
        picker.finish_layout_commit(ok.then(|| client::app_binding(id)));
    }
    if before != picker.epoch || devices_changed {
        ui.ctx().request_repaint();
    }
    bp.settings.layout = picker;
    Some(y - top + 64.0 * s)
}

#[cfg(test)]
mod tests {

    #[test]
    fn w40_summary_caption_keeps_all_unicode_and_trackpad_bindings() {
        use super::*;
        let long = format!("{}e\u{301}\nlast 👩‍💻", "界".repeat(100));
        assert_eq!(summary_caption(&format!("\u{202e}{long}\u{2069}\u{0000}")), long);
        let fixture = client::ActionSetSummary {
            bindings: vec![
                ("left_trackpad".into(), "click".into(), (0..6).map(|i| format!("{i}:{long}")).collect()),
                ("right_trackpad".into(), "click".into(), vec!["other side".into()]),
                ("left_trackpad".into(), "touch".into(), vec!["touch only".into()]),
                ("left_trackpad".into(), "absolute_mouse".into(), vec!["position".into()]),
            ],
            ..Default::default()
        };
        let (mode, rows) = summary_trackpad(Some(&fixture), true);
        assert_eq!(mode, "absolute_mouse: position");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, cfg_paint::ConfiguratorIcon::TrackpadClickLeft);
        assert_eq!(rows[1].1, cfg_paint::ConfiguratorIcon::TrackpadTouchLeft);
        assert_eq!(rows[1].0, "touch only");
        for i in 0..6 { assert!(rows[0].0.contains(&format!("{i}:{long}"))); }
        assert!(!rows[0].0.contains("other side"));
    }

    #[test]
    fn w40_summary_scroll_extent_keeps_final_content_above_stationary_footer() {
        use super::*;
        for height in [180.0_f32, 540.0, 820.0] {
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let footer = cfg_paint::FOOTER_HEIGHT_CSS * scale;
                let padding = 4.0 * scale;
                for start in [0.0_f32, -800.0] {
                    let tail = start + 1600.0 * scale;
                    let last_scroll = summary_preview_extent(start, tail, height, footer, padding) - height;
                    assert!(last_scroll > 0.0);
                    assert!((tail - start - last_scroll - (height - footer - padding)).abs() < 0.001);
                }
            }
        }
    }

    #[test]
    fn w52_personal_full_review_sets_and_long_tail() {
        use super::*;
        let doc = LayoutDocument::parse(r#""controller_mappings" { "title" "Synthetic" "controller_type" "controller_xboxone" }"#).unwrap();
        let mut preview = Preview::new(doc);
        preview.rows = (0..11).map(|n| ("Button", vec![Some(format!("mapping {n}"))])).collect();
        let long = "很长的多语言动作名稱 Extremely long mixed mapping".repeat(4);
        preview.action_sets = vec![
            client::ActionSetSummary { name: "first".into(), title: "Shared".into(), is_layer: false,
                bindings: (0..10).map(|n| ("source".into(), format!("button {n}"), vec![format!("command {n}")])).collect() },
            client::ActionSetSummary { name: "second".into(), title: String::new(), is_layer: false,
                bindings: vec![("other".into(), "stick".into(), vec![long.clone()])] },
            client::ActionSetSummary { name: "layer".into(), title: "Overlay".into(), is_layer: true,
                bindings: vec![("layer-source".into(), "layer-input".into(), vec!["layer-command".into()])] },
        ];
        assert!(mapping_row_label(&preview.rows, 10).contains("mapping 10"));
        let lines = personal_set_review_lines(&preview);
        assert_eq!(lines.len(), 15);
        assert!(lines.iter().any(|s| s.contains("command 9")));
        assert!(lines.iter().any(|s| s.contains("second")));
        assert!(lines.iter().any(|s| s.contains(&long)));
        assert!(lines.iter().any(|s| s.contains("layer-command")));
    }

    #[test]
    fn w52_personal_review_and_back_require_exact_scope() {
        use super::*;
        let doc = LayoutDocument::parse(r#""controller_mappings" { "title" "Synthetic" "controller_type" "controller_xboxone" }"#).unwrap();
        let visit = Visit { owner: model::account_to_steam_id(9), game: 2, opened: 3 };
        let proof = PersonalProof {
            visit, scope: PersonalScope { owner: visit.owner, app: visit.game, device: PersonalDevice {
                id: "synthetic-only".into(), backend: "SDL3".into(), vendor: 1, product: 2 } },
            choice: BindingChoice::Auto, revision: 1, document: doc.clone(), endpoint: None,
            live_scope: serde_json::json!({"device":{"id":"synthetic-only"}}),
            actor_login: 7, ui_login: 8, preferences: 2, root: PathBuf::new(),
        };
        let record = PersonalTemplate { id: 42, revision: 6, scope: proof.scope.clone(),
            origin: proof.origin(), content: PersonalContent::Document(doc.write()) };
        let mut review = PersonalReview { proof: proof.clone(), record: record.clone(),
            document: doc.clone(), first_painted: None, origin_scroll: 170.0 };
        assert!(review.matches(&proof, &record, &doc));
        assert!(!review.deliberate(100));
        review.first_painted = Some(100);
        assert!(!review.deliberate(100));
        assert!(review.deliberate(101));
        let mut stale = proof.clone();
        stale.ui_login += 1;
        assert!(!review.matches(&stale, &record, &doc));
        stale = proof.clone();
        stale.scope.device.id = "replacement".into();
        assert!(!review.matches(&stale, &record, &doc));
        let mut changed = record.clone();
        changed.revision += 1;
        assert!(!review.matches(&proof, &changed, &doc));
        // The currently selected source can remain identical while a
        // particular saved record changes. Selection and AskUse must prove
        // that exact stored revision, not just the live document.
        assert!(personal_record_current_with(&proof.scope, &record, || Ok(vec![record.clone()])));
        assert!(!personal_record_current_with(&proof.scope, &record, || Ok(vec![changed.clone()])));
        assert!(!personal_record_current_with(&proof.scope, &record, || Ok(vec![record.clone(), changed.clone()])));
        assert!(!personal_record_current_with(&proof.scope, &record, || Ok(vec![])));
        assert!(!personal_record_current_with(&proof.scope, &record, || Err(templates::PersonalFailure::Unavailable)));
        let mut foreign = proof.scope.clone();
        foreign.owner = model::account_to_steam_id(10);
        assert!(!personal_record_current_with(&foreign, &record, || panic!("foreign scope cannot read")));
        foreign = proof.scope.clone();
        foreign.app += 1;
        assert!(!personal_record_current_with(&foreign, &record, || panic!("wrong game cannot read")));
        foreign = proof.scope.clone();
        foreign.device.id = "different".into();
        assert!(!personal_record_current_with(&foreign, &record, || panic!("replacement device cannot read")));
        let mut picker = Picker { view: View::PersonalTemplates, personal_record: Some(record.clone()),
            personal_confirm: true, personal_review: Some(review),
            personal_catalog_opener: Some(PersonalCatalogOpener { target: PersonalReturnTarget::Personal,
                visit, login: (7,8), tab: 1, search_revision: 9, scroll: 240.0 }),
            personal_record_opener: Some(PersonalRecordOpener { scope: record.scope.clone(), id: record.id,
                revision: record.revision, scroll: 320.0 }), ..Picker::default() };
        assert!(picker.back());
        let detail = picker.return_personal_detail.take().unwrap();
        assert!(detail.matches(&record));
        assert!(!detail.matches(&changed));
        assert_eq!(detail.scroll, 170.0);
        assert!(!picker.personal_confirm);
        assert!(picker.back());
        let list = picker.return_personal_record.take().unwrap();
        assert!(list.matches(&record));
        assert_eq!(list.scroll, 320.0);
        assert!(picker.back());
        let catalog = picker.return_personal_catalog.take().unwrap();
        assert!(catalog.current(visit,(7,8),9));
        assert!(!catalog.current(Visit { opened: 4, ..visit },(7,8),9));
        assert!(!catalog.current(visit,(7,9),9));
        assert!(!catalog.current(visit,(7,8),10));
        assert_eq!(catalog.scroll,240.0);
        assert_eq!(picker.choose_tab,1);
        assert!(picker.selection.preview.is_none());
    }

    #[test]
    fn w31_personal_cancel_retires_confirm_and_delete_without_materializing() {
        use super::*;
        let mut picker = Picker { view: View::PersonalTemplates, personal_confirm: true, ..Picker::default() };
        assert!(picker.back());
        assert!(picker.view == View::PersonalTemplates);
        assert!(!picker.personal_confirm);
        assert!(picker.selection.preview.is_none());
        picker.personal_delete = true;
        assert!(picker.back());
        assert!(!picker.personal_delete);
        assert!(picker.selection.preview.is_none());
    }
    #[test]
    fn w22_passive_sticks_use_source_time_and_reject_reconnect_or_ambiguity() {
        use super::*;
        use std::time::{Duration, Instant};
        fn fixture() -> client::DetectedController {
            client::DetectedController {
                id: "offline-instance".into(), name: "Offline Pad".into(),
                family: client::ControllerFamily::Xbox, vendor_id: 1, product_id: 2,
                connection: client::ConnectionKind::Unknown, slot: Some(0), battery_percent: None,
                backend: "SDL3", has_rumble: false, has_gyro: false,
                live: client::LiveInput { raw_lx: 0.25, raw_ly: -0.5, raw_rx: -0.2, raw_ry: 0.9,
                    ..Default::default() },
            }
        }
        let begin = Instant::now();
        let stamp = |ms| begin + Duration::from_millis(ms);
        let mut feed = ReadOnlyStickFeed::new(begin);
        let mut snapshot = client::DetectionSnapshot {
            backend: "SDL3", controllers: vec![fixture()], note: None,
        };
        let make: fn(&str) -> Option<u32> = |_| Some(31);
        assert_eq!(feed.read(begin, make), None);
        feed.ingest(&snapshot, begin, make);
        let reading = feed.read(begin, make).unwrap();
        assert_eq!(reading.observation, 1);
        assert_eq!(reading.left, Some((0.25, 0.5)));
        assert_eq!(reading.right, Some((-0.2, -0.9)));
        assert_eq!(feed.read(stamp(500), make), Some(reading));
        feed.permitted_at = stamp(500); // Repaint did not increment the source generation.
        assert_eq!(feed.read(stamp(501), make), None);
        assert_eq!(feed.read(stamp(501), |_| Some(32)), None);
        snapshot.controllers[0].live.raw_lx = f32::NAN;
        feed.ingest(&snapshot, stamp(510), make);
        let partial = feed.read(stamp(510), make).unwrap();
        assert_eq!(partial.observation, 2);
        assert_eq!(partial.left, None);
        assert_eq!(partial.right, reading.right);
        feed.ingest(&snapshot, stamp(520), |_| Some(32)); // Same printed ID, new physical generation.
        assert_eq!(feed.read(stamp(520), |_| Some(32)), None);
        assert!(feed.retired);
        let mut another = ReadOnlyStickFeed::new(stamp(520));
        another.ingest(&snapshot, stamp(520), |_| Some(32));
        snapshot.controllers.push(fixture());
        another.ingest(&snapshot, stamp(521), |_| panic!("ambiguous device must not resolve"));
        assert_eq!(another.read(stamp(521), |_| Some(32)), None);
        assert!(another.retired);
    }

    #[test]
    fn rear15_legacy_default_true_reopen_and_rollback_keep_all_game_bindings() {
        let mut store: GameControllerConfigStore = serde_json::from_str(
            r#"{"games":{"42":{"back_paddles":{"l4":"X","r4":"Y","l5":"B","r5":"A"}}}}"#).unwrap();
        let mut cfg = store.get(42);
        assert!(cfg.extended_buttons_enabled);
        let mut program = r5_effective(&cfg);
        R5Edit::Sub(R5Button::X).apply(&mut program);
        cfg.r5_program = Some(program);
        cfg.gyro_behavior = GyroBehaviorMode::AsMouse;
        assert!(store.set(42, cfg.clone()));
        assert!(store.set(43, GameControllerConfig::default()));
        let other = store.get(43);
        assert!(!save_overview_choice(&mut store,42,OverviewEdit::ToggleExtendedButtons(true), |_| Err(std::io::Error::other("fixture"))));
        assert_eq!(store.get(42),cfg);
        assert!(!save_overview_choice(&mut store,0,OverviewEdit::ToggleExtendedButtons(true), |_| panic!("invalid game")));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        assert!(save_overview_choice(&mut store,42,OverviewEdit::ToggleExtendedButtons(true), |s| save_controller_config_to_path(&path,s)));
        let mut reopened = load_controller_config_from_path(&path);
        let mut disabled = cfg.clone();
        disabled.extended_buttons_enabled = false;
        assert_eq!(reopened.get(42),disabled);
        assert_eq!(reopened.get(43), other);
        assert!(!save_overview_choice(&mut reopened,42,OverviewEdit::Paddle(0,0), |_| panic!("disabled")));
        assert!(!save_overview_choice(&mut reopened,42,OverviewEdit::ToggleExtendedButtons(true), |_| panic!("stale intent")));
        assert!(save_overview_choice(&mut reopened,42,OverviewEdit::ToggleExtendedButtons(false), |s| save_controller_config_to_path(&path,s)));
        let again = load_controller_config_from_path(&path);
        assert_eq!(again.get(42),cfg);
        assert_eq!(again.get(43),other);
    }


    #[test]
    fn w32_controller_calibration_tail_keeps_save_and_wrapped_status_scrollable() {
        for ppp in [1.0_f32, 2.0] {
            let s = 2.07 / ppp;
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 938.0) / ppp);
            let slider = cal_paint::CalibrationPageLayout::compute(view, s).slider_card;
            let wrapped_status_h = 64.0 * s;
            let (select, save, status, h) = calibration_action_tail(view, slider, s, wrapped_status_h);
            assert_eq!(select.left(), slider.left());
            assert!((save.width() - slider.width()).abs() < 0.001);
            assert!(slider.bottom() < select.top() && select.bottom() < save.top());
            assert!(save.bottom() < status.top() && status.height() > wrapped_status_h);
            assert!(status.bottom() > view.bottom());
            let footer_top = h - cal_paint::CALIBRATION_FOOTER_H_CSS * s;
            assert!(footer_top > status.bottom());
            let end_scroll = vec2(0.0, view.height() - h);
            assert!(view.contains_rect(save.translate(end_scroll)));
            assert!(view.contains_rect(status.translate(end_scroll)));
        }
    }

    #[test]
    fn w12_first_action_set_does_not_materialize_default_calibration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        let mut store = GameControllerConfigStore::default();
        let mut cfg = GameControllerConfig::default();
        cfg.action_set_only = true;
        cfg.active_action_set = 2;
        cfg.action_set_scope = Some(serde_json::json!({"account":1,"game":42,"index":2}));
        assert!(store.set(42, cfg));
        save_controller_config_to_path(&path, &store).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entry = &raw["games"]["42"];
        for key in ["stick_deadzone_pct","gyro_behavior","trigger_curve","back_paddles"] {
            assert!(entry.get(key).is_none(), "{key} must stay absent");
        }
        assert_eq!(entry["active_action_set"], 2);
        assert_eq!(read_controller_config_strict(&path).unwrap(), store);
    }

    #[test]
    fn w50_scrolled_editor_keeps_shell_and_rear_control_identity() {
        use cfg_paint::ConfiguratorNavTab as Tab;
        let view = Rect::from_min_size(pos2(0.0, 56.0), vec2(1920.0, 964.0));
        for scale in [1.0, 1.42, 1.50] {
            let (shell, home, clip) = editor_shell_and_body(view, view.top(), scale, view);
            let (scrolled_shell, scrolled, scrolled_clip) =
                editor_shell_and_body(view, view.top() - 640.0, scale, view);
            assert_eq!(shell.header, scrolled_shell.header);
            assert_eq!(clip, scrolled_clip);
            for tab in Tab::ALL {
                assert_eq!(shell.rail_tab_rect(tab), scrolled_shell.rail_tab_rect(tab));
                assert!(view.contains_rect(shell.rail_tab_rect(tab)));
            }
            assert!((home.title_rect.top() - scrolled.title_rect.top() - 640.0).abs() < 0.01);
            assert_eq!(clip.top(), shell.header.bottom());
            assert!(clip.bottom() <= view.bottom() - cfg_paint::FOOTER_HEIGHT_CSS * scale + 0.01);
            let (cards, tail) = rear_editor_cards(&home, home.first_content_y(), scale);
            assert_eq!(cards[0].top(), cards[1].top());
            assert_eq!(cards[2].top(), cards[3].top());
            assert!(cards[1].left() > cards[0].right());
            assert!(cards[2].top() > cards[0].bottom());
            assert!(tail > cards[3].bottom());
            let visit = Visit { owner: 7, game: 42, opened: 3 };
            let mut targets = std::collections::HashSet::new();
            for (key, card) in RearKey::UI.into_iter().zip(cards) {
                let ctl = cfg_paint::BindingRowControlLayout::compute(card, scale);
                assert!(card.contains_rect(ctl.primary_btn));
                assert!(card.contains_rect(ctl.gear_btn));
                assert!(ctl.primary_btn.right() < ctl.gear_btn.left());
                for tag in ["iprim", "igear"] {
                    assert!(targets.insert(editor_card_id(visit, 9, 0, tag, key.card())));
                }
            }
            assert_eq!(targets.len(), 8);
        }
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let (_, layout, _) = editor_shell_and_body(narrow, 0.0, 1.5, narrow);
        let (cards, _) = rear_editor_cards(&layout, 0.0, 1.5);
        assert!(cards[1].top() > cards[0].bottom());
        assert_eq!(exclusive_card_activation(true,true), (false,false));
        assert_eq!(exclusive_card_activation(false,true), (false,true));
        assert_eq!(exclusive_card_activation(true,false), (true,false));
        assert_eq!(exclusive_card_activation(false,false), (false,false));
    }

    #[test]
    fn w50_dpad_mode_and_face_commands_follow_exact_selected_set() {
        let raw = r#""controller_mappings" {
            "actions" { "Walk" {"title" "Walk"} "Drive" {"title" "Drive"} }
            "group" { "id" "1" "mode" "dpad" "inputs" {} }
            "group" { "id" "2" "mode" "four_buttons" "inputs" {} }
            "group" { "id" "3" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "Full_Press" { "bindings" {
                    "binding" "game_action Drive horn"
                } } } }
            } }
            "preset" { "id" "0" "name" "Walk" "group_source_bindings" {"1" "dpad active"} }
            "preset" { "id" "1" "name" "Drive" "group_source_bindings" {"2" "dpad active" "3" "button_diamond active"} }
        }"#;
        let doc = LayoutDocument::parse(raw).unwrap();
        let encoded = doc.write();
        let (_, sets) = client::parse_vdf_summary(&encoded);
        let mut ctx = ActionSetContext { document: doc, digest: "synthetic".into(), device: None, endpoint: None,
            sets, choice: BindingChoice::Auto, revision: 1,
            scope: serde_json::json!({"account":1,"game":42,"device":{"id":"one"}}),
            install: None, root: PathBuf::new(), preferences: 0, actor_login: 1, ui_login: 1 };
        let drive = ctx.sets.iter().position(|s| s.name == "Drive").unwrap();
        let mut cfg = GameControllerConfig::default();
        cfg.action_set_scope = ctx.identity(drive);
        assert!(cfg.action_set_scope.is_some());
        let rows = DpadRows::from_context(Some(&ctx), &cfg);
        assert_eq!(rows.behavior, "four_buttons");
        assert!(!rows.base_editable);
        assert!(!selected_set_is_base(&ctx.document, "Drive"));
        assert!(selected_button_caption(&ctx.sets[drive], BUTTON_KEYS[0]).unwrap()
            .to_ascii_lowercase().contains("horn"));
        assert!(!DpadRows::read_named(Some(&ctx.document), Some("missing")).base_editable);
        // A different device cannot retain the previous device's selected set.
        ctx.scope["device"]["id"] = serde_json::json!("two");
        assert!(ctx.selected(&cfg).is_none());
        let base = DpadRows::from_context(Some(&ctx), &cfg);
        assert_eq!(base.behavior, "dpad");
        assert!(base.base_editable);
        assert!(selected_set_is_base(&ctx.document, "Walk"));
    }

    #[test]
    fn m24z_copy_base_current_private_row_cancel_discards_draft_and_stale_source(){
        use action_set_editor::{Operation,copy_allowed,copy_row};
        let document=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Walk"} "preset" {"id" "1" "name" "Drive"}
        }"#).unwrap();
        let original=document.write();
        let (_,sets)=client::parse_vdf_summary(&original);
        let choice=BindingChoice::Custom(client::LayoutId::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap());
        let ctx=ActionSetContext {document,digest:"fixture".into(),device:None,endpoint:None,
            sets,choice:choice.clone(),revision:8,scope:serde_json::json!({"game":42,"device":{"generation":2},"layout_sha256":"fixture"}),
            install:None,root:PathBuf::from("synthetic-only"),preferences:3,actor_login:4,ui_login:5};
        let mut cfg=GameControllerConfig::default();
        assert!(copy_row(&ctx,&cfg).is_none());
        cfg.action_set_scope=ctx.identity(1);
        assert!(copy_allowed(&ctx,&cfg,"Drive")); assert!(!copy_allowed(&ctx,&cfg,"Walk"));
        let (op,caption,enabled)=copy_row(&ctx,&cfg).unwrap();
        assert!(enabled&&caption.contains("Drive")&&op.starts_keyboard());
        assert_eq!(op,Operation::CopyBase{parent:"Drive".into()});
        assert!(op.draft(&ctx.document).unwrap().is_empty());
        let mut read_only=ctx.clone();read_only.choice=BindingChoice::Auto;
        assert!(copy_row(&read_only,&cfg).is_none());assert!(!copy_allowed(&read_only,&cfg,"Drive"));
        let mut ambiguous=cfg.clone();ambiguous.action_set_history.push(ctx.identity(0).unwrap());
        assert!(!copy_allowed(&ctx,&ambiguous,"Drive"));
        let visit=Visit{owner:76561197960265729,game:42,opened:1};
        let proof=DisplayKey{visit,actor_login:4,ui_login:5,preferences:3,revision:8,root:ctx.root.clone(),
            copy:None,choice,selected:None,endpoint:None,roster:vec![],auto_source:None,personal_turn:None};
        let action=PrivateSetOperation::Author(op.clone());
        let mut picker=Picker{view:View::PrivateActionSetEdit,..Default::default()};
        picker.private_set_edit=Some(PrivateSetEdit{save_owner:std::sync::Arc::new(()),op:action.clone(),
            source:ctx.clone(),proof,draft:"Never written".into(),startup_choice:None,field:Id::new("synthetic-copy"),
            keyboard:None,confirm_after:1,failure:None});
        assert!(picker.back());assert!(picker.private_save.is_none()&&picker.private_set_edit.is_none());
        assert!(picker.view==View::Browse);assert_eq!(picker.private_set_return,Some(action));
        assert_eq!(ctx.document.write(),original);
        cfg.action_set_scope=ctx.identity(0);
        let different=[copy_row(&ctx,&cfg).unwrap()];
        assert!(op.return_target(&different).is_none());assert!(!copy_allowed(&ctx,&cfg,"Drive"));
    }

    #[test]
    fn w43_private_action_set_editor_uses_stable_readback_and_retires_cancelled_proof() {
        use sha2::{Digest, Sha256};
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "preset" { "id" "0" "name" "Default" }
        }"#).unwrap();
        let key = doc.add_action_set("Vehicle").unwrap();
        doc.rename_action_set(&key, "Drive").unwrap();
        let encoded = doc.write();
        let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
        let (_, sets) = client::parse_vdf_summary(&encoded);
        let choice = BindingChoice::Custom(client::LayoutId::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap());
        let ctx = ActionSetContext { document: doc, digest: digest.clone(), device: None, endpoint: None,
            sets, choice: choice.clone(), revision: 2, scope: serde_json::json!({"account":1,"game":42}),
            install: None, root: PathBuf::from("synthetic-only"), preferences: 3, actor_login: 4, ui_login: 5 };
        let rows = private_set_rows(&ctx).unwrap();
        assert!(private_set_title_ok(&rows, &PrivateSetOperation::Add, "Flight"));
        assert!(!private_set_title_ok(&rows, &PrivateSetOperation::Add, "drive"));
        assert!(!private_set_title_ok(&rows, &PrivateSetOperation::Add, " "));
        assert!(!private_set_title_ok(&rows, &PrivateSetOperation::Add, "#Token"));
        assert!(!private_set_title_ok(&rows, &PrivateSetOperation::Rename("missing".into()), "Valid"));
        let rename = PrivateSetOperation::Rename(key.clone());
        assert!(private_set_title_ok(&rows, &rename, "Drive"));
        assert!(!private_set_title_ok(&rows, &rename, "default"));
        assert!(private_set_title_ok(&rows, &rename, &"界".repeat(128)));
        assert!(!private_set_title_ok(&rows, &rename, &"界".repeat(129)));
        let index = private_set_receipt_index(&ctx, 2, &digest, &key, "Drive").unwrap();
        assert_eq!(ctx.sets[index].name, key);
        assert_eq!(private_set_receipt_index(&ctx, 1, &digest, &key, "Drive"), None);
        assert_eq!(private_set_receipt_index(&ctx, 2, "stale", &key, "Drive"), None);
        assert_eq!(private_set_receipt_index(&ctx, 2, &digest, &key, "Vehicle"), None);
        let mut other = ctx.clone();
        other.choice = BindingChoice::Auto;
        assert!(private_set_rows(&other).is_none());
        assert!(!private_set_same_source(&ctx, &other));
        other = ctx.clone(); other.revision += 1;
        assert!(!private_set_same_source(&ctx, &other));

        let visit = Visit { owner: 76561197960265729, game: 42, opened: 1 };
        let proof = DisplayKey { visit, actor_login: 4, ui_login: 5, preferences: 3, revision: 2,
            root: ctx.root.clone(), copy: None, choice, selected: None, endpoint: None, roster: vec![], auto_source:None, personal_turn:None };
        let mut next = proof.clone();
        next.revision += 1; next.preferences += 1;
        assert!(private_set_same_domain(&proof, &next)); // only the receipt may admit this revision
        next.ui_login += 1;
        assert!(!private_set_same_domain(&proof, &next));
        let mut picker = Picker { view: View::PrivateActionSetEdit, ..Default::default() };
        picker.private_set_edit = Some(PrivateSetEdit {
            save_owner: std::sync::Arc::new(()), op: PrivateSetOperation::Rename(key.clone()),
            source: ctx, proof, draft: "Never sent".into(), startup_choice: None, field: Id::new("fixture"), keyboard: None,
            confirm_after: 1, failure: None });
        let edit = picker.private_set_edit.as_mut().unwrap();
        let receipt_owner = personal_save::ReceiptOwner::capture(edit);
        assert!(receipt_owner.matches(edit));
        edit.draft.push('!');
        assert!(!receipt_owner.matches(edit));
        edit.draft.pop();
        assert!(receipt_owner.matches(edit));
        edit.save_owner = std::sync::Arc::new(());
        assert!(!receipt_owner.matches(edit)); // identical reopened dialog
        assert!(picker.back());
        assert!(picker.view == View::Browse && picker.private_set_edit.is_none());
        assert_eq!(picker.private_set_return, Some(PrivateSetOperation::Rename(key)));
        picker.switch(View::Closed);
        assert!(picker.private_set_return.is_none());
    }

    #[test]
    fn w52_legacy_startup_editor_is_private_base_key_cas_and_cancel_only() {
        use sha2::{Digest, Sha256};
        const SOURCE: &str = r#""controller_mappings" {
            "actions" { "Default" { "title" "Default" } }
            "action_layers" { "Layer" { "title" "Aux" } }
            "preset" { "id" "0" "name" "Default" }
            "preset" { "id" "2" "name" "Layer" }
        }"#;
        let mut doc = LayoutDocument::parse(SOURCE).unwrap();
        let vehicle = doc.add_action_set("Vehicle").unwrap();
        let flight = doc.add_action_set("Flight").unwrap();
        let encoded = doc.write();
        let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
        let (_, sets) = client::parse_vdf_summary(&encoded);
        let choice = BindingChoice::Custom(client::LayoutId::try_from("0123456789abcdef0123456789abcdef".to_owned()).unwrap());
        let ctx = ActionSetContext { document: doc, digest: digest.clone(), device: None, endpoint: None,
            sets, choice: choice.clone(), revision: 7, scope: serde_json::json!({"account":1,"game":42}),
            install: None, root: PathBuf::from("synthetic-only"), preferences: 3, actor_login: 4, ui_login: 5 };
        let options = private_startup_options(&ctx).unwrap();
        assert_eq!(options.first().unwrap().0, None);
        assert!(options.iter().any(|(key, _)| key.as_deref() == Some(vehicle.as_str())));
        assert!(options.iter().any(|(key, _)| key.as_deref() == Some(flight.as_str())));
        assert!(!options.iter().any(|(key, _)| key.as_deref() == Some("Layer")));
        assert!(!private_startup_valid(&ctx, Some("Layer")));
        assert!(private_startup_commit(&ctx, Some("removed"), |_, _, _| panic!("missing key must not write")).is_err());
        let mut nonprivate = ctx.clone(); nonprivate.choice = BindingChoice::Auto;
        assert!(private_startup_options(&nonprivate).is_none());
        assert!(private_startup_commit(&nonprivate, None, |_, _, _| panic!("nonprivate must not write")).is_err());
        assert_eq!(private_startup_commit(&ctx, None, |_, _, _| panic!("no-op must not write")).unwrap(), (7, digest.clone()));
        let rejected = private_startup_commit(&ctx, Some(&vehicle), |revision, expected, desired| {
            assert_eq!((revision, expected, desired), (7, digest.as_str(), Some(vehicle.as_str())));
            Err("stale CAS".into())
        });
        assert!(rejected.is_err());
        assert_eq!(ctx.document.custom_legacy_startup_set(), None);
        let mut changed = ctx.clone();
        changed.document.set_legacy_startup_set(Some(&vehicle)).unwrap();
        changed.revision += 1;
        changed.digest = format!("{:x}", Sha256::digest(changed.document.write().as_bytes()));
        let result = private_startup_commit(&ctx, Some(&vehicle), |revision, expected, desired| {
            assert_eq!((revision, expected, desired), (7, digest.as_str(), Some(vehicle.as_str())));
            Ok((changed.revision, changed.digest.clone()))
        }).unwrap();
        assert!(private_startup_receipt(&changed, result.0, &result.1, Some(&vehicle)));
        assert!(!private_startup_receipt(&ctx, result.0, &result.1, Some(&vehicle)));
        assert!(!private_startup_receipt(&changed, result.0, "old", Some(&vehicle)));
        assert!(!private_startup_receipt(&changed, result.0, &result.1, Some(&flight)));
        changed.document.set_legacy_startup_set(None).unwrap();
        assert_eq!(changed.document.custom_legacy_startup_set(), None);
        assert!(!private_startup_receipt(&changed, result.0, &result.1, Some(&vehicle)));

        let visit = Visit { owner: 76561197960265729, game: 42, opened: 1 };
        let proof = DisplayKey { visit, actor_login: 4, ui_login: 5, preferences: 3, revision: 7,
            root: ctx.root.clone(), copy: None, choice, selected: None, endpoint: None, roster: vec![], auto_source:None, personal_turn:None };
        let mut replacement = proof.clone();
        replacement.choice = BindingChoice::Auto;
        assert!(!private_set_same_domain(&proof, &replacement));
        replacement = proof.clone();
        replacement.ui_login += 1;
        assert!(!private_set_same_domain(&proof, &replacement));

        let mut picker = Picker { view: View::PrivateActionSetEdit, ..Default::default() };
        picker.private_set_edit = Some(PrivateSetEdit {
            save_owner: std::sync::Arc::new(()), op: PrivateSetOperation::LegacyStartup,
            source: ctx, proof, draft: String::new(), startup_choice: Some(vehicle),
            field: Id::new("fixture"), keyboard: None, confirm_after: 1, failure: None });
        assert!(picker.back());
        assert!(picker.view == View::Browse && picker.private_set_edit.is_none());
        assert_eq!(picker.private_set_return, Some(PrivateSetOperation::LegacyStartup));
        assert!(picker.back()); // consume duplicate Back before the return is painted
        assert!(picker.view == View::Browse);
        picker.switch(View::Closed);
        assert!(picker.private_set_return.is_none());
    }

    #[test]
    fn w10_action_sets_use_document_identity_not_three_demo_slots() {
        use sha2::{Digest, Sha256};

        let fixture = r#""controller_mappings" {
            "controller_type" "fixture"
            "actions" { "Walk" { "title" "Walk" } "Pilot" { "title" "Pilot" } }
            "action_layers" { "Layer" { "title" "Layer" } }
            "group" { "id" "1" "mode" "four_buttons" "inputs" {
                "button_a" { "activators" { "Full_Press" { "bindings" {
                    "binding" "game_action Walk jump" "binding" "game_action Walk roll"
                } } } }
            } }
            "preset" { "name" "Walk" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "name" "Pilot" }
            "preset" { "name" "Layer" }
            "unknown_fixture" { "opaque" "keep" }
        }"#;
        let doc = LayoutDocument::parse(fixture).unwrap();
        let encoded = doc.write();
        let (_, sets) = client::parse_vdf_summary(&encoded);
        let digest = format!("{:x}", Sha256::digest(encoded.as_bytes()));
        let ctx = ActionSetContext { document: doc.clone(), digest: digest.clone(), device: None, endpoint: None, sets, choice: BindingChoice::Auto, revision: 1,
            scope: serde_json::json!({"account":1,"game":2,"device":{"id":"one"},"layout_sha256":digest}),
            install: None, root: PathBuf::new(), preferences: 0, actor_login: 1, ui_login: 1 };
        assert_eq!(ctx.sets[0].bindings[0].2, vec!["jump","roll"]);
        assert!(!ctx.selectable(2)); // a layer cannot masquerade as a base set
        assert!(ctx.has_selectable());
        let mut empty=ctx.clone();
        empty.sets.clear();
        assert!(!empty.has_selectable());
        assert_eq!(empty.unavailable_reason(&GameControllerConfig::default()),t!("No action sets"));
        let mut no_device=ctx.clone();
        no_device.scope.as_object_mut().unwrap().remove("device");
        assert!(!no_device.has_selectable());
        assert_eq!(no_device.unavailable_reason(&GameControllerConfig::default()),t!("Controller unavailable"));
        // Real source names remain displayable without granting selection or
        // inferring a physical controller or an active set.
        assert!(no_device.presentable(0));
        assert!(no_device.overview_set_label(0).is_some());
        assert!(no_device.overview_set_proof(Visit{owner:1,game:2,opened:3},0).is_none());
        assert!(no_device.selected(&GameControllerConfig::default()).is_none());
        assert!(!no_device.presentable(2));
        assert!(!empty.presentable(0));

        let visit = Visit { owner: 1, game: 2, opened: 3 };
        let mut menu = ctx.clone();
        menu.sets[0].title = "Shared title".into();
        menu.sets[1].title = "Shared title".into();
        let walk = menu.overview_set_proof(visit, 0).unwrap();
        let pilot = menu.overview_set_proof(visit, 1).unwrap();
        assert_ne!(walk, pilot);
        assert_ne!(menu.overview_set_label(0), menu.overview_set_label(1));
        let mut saved = GameControllerConfig::default();
        saved.action_set_scope = menu.identity(0);
        assert_eq!(menu.editor_set_label(&saved, 0), format!("{}: Shared title · Walk", t!("Saved")));
        assert_eq!(menu.editor_set_label(&saved, 1), "Shared title · Pilot");
        let mut untitled = menu.clone();
        untitled.sets[1].title.clear();
        assert_eq!(untitled.editor_set_label(&saved, 1), "Pilot");
        assert_eq!(action_index_for_overview(&menu, visit, walk), Some(0));
        assert_eq!(action_index_for_overview(&menu, visit, pilot), Some(1));
        assert_eq!(menu.overview_set_proof(visit, 2), None); // Layer has no pill.
        menu.sets.swap(0, 1);
        assert_eq!(action_index_for_overview(&menu, visit, walk), Some(1));
        assert_eq!(action_index_for_overview(&menu, Visit { opened: 4, ..visit }, walk), None);
        assert_eq!(action_index_for_overview(&no_device, visit, pilot), None);
        let mut expired = menu.clone();
        expired.ui_login += 1;
        assert_eq!(action_index_for_overview(&expired, visit, walk), None);
        expired = menu;
        expired.scope["device"] = serde_json::json!({"id":"different"});
        assert_eq!(action_index_for_overview(&expired, visit, walk), None);

        let mut cfg = GameControllerConfig::default();
        assert_eq!(ctx.selected(&cfg), None);
        assert_eq!(ctx.cycle(&cfg,1), Some(0));
        let id = ctx.identity(1).unwrap();
        assert_eq!(id["layout_sha256"].as_str(), Some(ctx.digest.as_str()));
        cfg.active_action_set = 1;
        cfg.action_set_scope = Some(id.clone());
        cfg.action_set_history.push(id);
        assert_eq!(ctx.selected(&cfg), Some(1));
        assert_eq!(ctx.cycle(&cfg,1), Some(0));
        let mut foreign = ctx.clone();
        foreign.scope["account"] = serde_json::json!(7);
        assert_eq!(foreign.selected(&cfg), None);
        foreign.scope = ctx.scope.clone();
        foreign.scope["device"]["id"] = serde_json::json!("other");
        assert_eq!(foreign.selected(&cfg), None);
        foreign.scope = ctx.scope.clone();
        foreign.document = LayoutDocument::parse(&fixture.replace("\"keep\"", "\"changed\"")).unwrap();
        foreign.digest = format!("{:x}", Sha256::digest(foreign.document.write().as_bytes()));
        assert_ne!(foreign.digest, ctx.digest);
        foreign.scope["layout_sha256"] = serde_json::json!(&foreign.digest);
        assert!(foreign.identity(1).is_some()); // same selectable set, but not the same document
        assert_eq!(foreign.selected(&cfg), None);
        assert_eq!(ctx.document, doc); // preview/selection never rewrites unknown VDF
    }

    #[test]
    fn ui_w06_quick_binding_and_action_set_persist_only_the_exact_app_and_slot() {
        let mut store = GameControllerConfigStore::default();
        let old = store.get(42);
        let control = store.get(11);
        assert!(!save_overview_choice(&mut store, 0, OverviewEdit::Paddle(1, 0), |_| panic!("invalid game")));
        assert!(!save_overview_choice(&mut store, 42, OverviewEdit::Paddle(3, 1), |_| panic!("R5 owns a separate editor")));
        assert!(!save_overview_choice(&mut store, 42, OverviewEdit::Paddle(1, 0),
            |_| Err(std::io::Error::other("write failed"))));
        assert_eq!(store.get(42), old);
        assert!(save_overview_choice(&mut store, 42, OverviewEdit::Paddle(1, 0), |_| Ok(())));
        let now = store.get(42);
        assert_eq!(now.active_action_set, old.active_action_set);
        assert_eq!(now.back_paddles.r4, "Unbound");
        assert_eq!(now.back_paddles.l4, old.back_paddles.l4);
        assert_eq!(now.back_paddles.l5, old.back_paddles.l5);
        assert_eq!(now.r5_program, old.r5_program);
        assert_eq!(store.get(11), control);
    }

    #[test]
    fn w43_rear_four_named_commands_roundtrip_without_aliasing_or_legacy_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-rear.json");
        let mut store = GameControllerConfigStore::default();
        let buttons = [R5Button::B, R5Button::X, R5Button::Y, R5Button::A];
        for (i, key) in RearKey::UI.into_iter().enumerate() {
            let before = store.clone();
            let previous = before.get(42);
            let mut program = key.effective(&previous);
            for edit in [R5Edit::Main(buttons[i]), R5Edit::Sub(buttons[(i+1)%4]),
                R5Edit::Press(R5Press::Long), R5Edit::MainDelay(50), R5Edit::Delay(100),
                R5Edit::MainDuration(150), R5Edit::Duration(50)] { edit.apply(&mut program); }
            assert!(save_rear_to(&mut store, 42, key, Some(program), |next| commit_controller_config_at(&path, &before, next)));
            let disk = read_controller_config_strict(&path).unwrap();
            assert_eq!(disk, store);
            assert_eq!(key.program(&disk.get(42)), Some(program));
            assert_eq!(key.mapping(&disk.get(42)), buttons[i].label());
            for other in RearKey::UI.into_iter().filter(|k| *k!=key) {
                assert_eq!(other.program(&disk.get(42)), other.program(&previous));
            }
            assert_eq!(disk.get(42).back_paddles, previous.back_paddles);
            assert!(!disk.games.contains_key(&43));
        }
        let cfg = store.get(42);
        let ordered = cfg.active_rear_programs().in_sdl_order();
        assert_eq!(ordered, [cfg.rear_programs.r4,cfg.rear_programs.l4,cfg.r5_program,cfg.rear_programs.l5]);
        let expected = store.clone();
        let mut foreign = expected.clone();
        assert!(foreign.set(51, GameControllerConfig::default()));
        save_controller_config_to_path(&path, &foreign).unwrap();
        assert!(!save_rear_to(&mut store, 42, RearKey::L4, None, |next| commit_controller_config_at(&path, &expected, next)));
        assert_eq!(store, expected); assert_eq!(read_controller_config_strict(&path).unwrap(), foreign);
    }

    #[test]
    fn w43_rear_legacy_r5_wins_restore_is_key_local_and_disabled_never_writes() {
        let mut cfg: GameControllerConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.rear_programs, RearPrograms::default());
        let old = R5Program { main:R5Button::X, ..Default::default() };
        let shadow = R5Program { main:R5Button::B, ..Default::default() };
        cfg.r5_program = Some(old); cfg.rear_programs.r5 = Some(shadow); cfg.rear_programs.l4=Some(shadow);
        assert_eq!(RearKey::R5.effective(&cfg),old);
        let mut store = GameControllerConfigStore::default(); assert!(store.set(42,cfg.clone()));
        assert!(save_rear_to(&mut store,42,RearKey::R5,None,|_|Ok(())));
        let restored=store.get(42);
        assert_eq!(restored.r5_program,None); assert_eq!(restored.rear_programs.r5,None);
        assert_eq!(RearKey::R5.mapping(&restored),cfg.back_paddles.r5.as_str());
        assert_eq!(restored.rear_programs.l4, Some(shadow));
        cfg.extended_buttons_enabled=false; assert!(store.set(42,cfg));
        assert_eq!(store.get(42).active_rear_programs(),RearPrograms::default());
        assert!(!save_rear_to(&mut store,42,RearKey::L4,None,|_|panic!("retired capability wrote")));
        assert_eq!(store.get(42).rear_programs.l4,Some(shadow));
    }

    #[test]
    fn w43_rear_unrepresentable_shell_action_survives_timing_only_and_capability_changes_revoke() {
        let mut cfg=GameControllerConfig::default();
        cfg.back_paddles.l4="Screenshot".into();
        let mut store=GameControllerConfigStore::default(); assert!(store.set(42,cfg.clone()));
        let mut candidate=RearKey::L4.effective(&cfg); R5Edit::Delay(50).apply(&mut candidate);
        assert!(!RearKey::L4.program_supported(&cfg));
        assert!(!save_rear_to(&mut store,42,RearKey::L4,Some(candidate),|_|panic!("lost shell owner")));
        assert_eq!(store.get(42),cfg);
        assert!(save_rear_simple_to(&mut store,42,RearKey::L4,"Quick Access",|_|Ok(())));
        assert_eq!(store.get(42).back_paddles.l4,"Quick Access");
        assert_eq!(store.get(42).rear_programs.l4,None);
        assert!(!save_rear_simple_to(&mut store,42,RearKey::R5,"Screenshot",|_|panic!("old R5 changed")));
        let mut prior=w42_r5_buttons_opener(R5EditorControl::Gear).scope;
        let dev=CalDevice::from_pad(&ui_w07_cal_fixture("mock",42,"SDL3")).unwrap();
        prior.devices.push((dev,Some(7),Some(client::pads::GyroActivationCapability::Supported)));
        let mut revoked=prior.clone(); revoked.devices[0].2=Some(client::pads::GyroActivationCapability::Missing);
        assert!(prior!=revoked);
        let mut changed=prior.clone(); changed.action.0+=1; assert!(prior!=changed);
    }

    #[test]
    fn w43_four_gears_restore_their_exact_row_not_r5_or_binding() {
        for (i,key) in RearKey::UI.into_iter().enumerate() {
            let mut picker=Picker::default();
            let mut origin=w42_r5_buttons_opener(R5EditorControl::Gear);
            origin.key=key;
            let visit=origin.scope.visit;
            picker.open_r5_editor(origin); assert!(!picker.r5_editor_navigation_ready(1));
            assert_eq!(picker.editing_rear(),key);
            picker.switch(View::R5(R5Page::Sub)); assert!(!picker.r5_editor_navigation_ready(2));
            assert!(picker.back() && picker.view==View::R5(R5Page::Menu));
            assert!(!picker.r5_editor_navigation_ready(3));
            assert!(picker.back() && picker.view==View::Browse);
            let anchor=picker.r5_editor_return.as_ref().unwrap();
            assert_eq!(editor_card_id(visit,picker.epoch,0,anchor.control.tag(),anchor.key.card()),
                editor_card_id(visit,picker.epoch,0,"igear",10+i));
            assert_ne!(anchor.control.tag(),"iprim");
        }
        assert!(RearKey::at(4).is_none());
    }

    #[test]
    fn w44_rear_editor_only_writes_and_reads_the_exact_c27_bank() {
        use client::pads::RearProgramGroup;
        let identity = serde_json::json!({"scope_version": 2, "owner": 76561197960265735u64,
            "login_epoch": 9, "account": 7, "game": 42, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3", "id":"fixture", "vendor":1, "product":2, "generation":8, "epoch":"fixture"},
            "set": "Combat", "index": 1});
        let mut other = identity.clone();
        other["set"] = serde_json::json!("Drive");
        other["index"] = serde_json::json!(2);
        let a = R5Program { main: R5Button::A, ..Default::default() };
        let b = R5Program { main: R5Button::B, ..Default::default() };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        let mut store = GameControllerConfigStore::default();
        let mut start = store.get(42);
        start.r5_program = Some(b);
        start.rear_programs.r4 = Some(b); // a legacy preview, not runtime eligibility
        assert!(store.set(42, start));
        save_controller_config_to_path(&path, &store).unwrap();
        let prev = store.clone();
        assert!(save_scoped_rear_to(&mut store, 42, RearKey::L4, Some(a), &identity, |next| {
            commit_controller_config_at(&path, &prev, next)?;
            assert!(RearProgramGroup::readback(&path, 42, &next.get(42).rear_program_groups));
            Ok(())
        }));
        let cfg = read_controller_config_strict(&path).unwrap().get(42);
        assert_eq!(RearKey::L4.program(&cfg.rear_display(42, Some(&identity))), Some(a));
        assert_eq!(RearKey::L4.program(&cfg.rear_display(42, Some(&other))), None);
        assert_eq!(RearKey::R4.program(&cfg.rear_display(42, None)), None);
        assert_eq!(RearKey::R5.program(&cfg.rear_display(42, Some(&identity))), Some(b));
        assert_eq!(cfg.rear_programs.r4, Some(b));
        let prev = store.clone();
        assert!(!save_scoped_rear_to(&mut store, 43, RearKey::L4, Some(a), &identity,
            |_| panic!("wrong app must not write")));
        assert!(!save_scoped_rear_to(&mut store, 42, RearKey::L4, None, &identity,
            |_| Err(std::io::Error::other("fixture write failure"))));
        assert_eq!(store, prev);
    }

    #[test]
    fn w52_r5_scoped_editor_preserves_legacy_and_distinguishes_inherit_unbound() {
        use client::pads::RearProgramGroup;
        let a = serde_json::json!({"scope_version": 2, "owner": 76561197960265735u64,
            "login_epoch": 9, "account": 7, "game": 42, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"backend":"SDL3", "id":"fixture", "vendor":1, "product":2, "generation":8, "epoch":"fixture"},
            "set": "Combat", "index": 1});
        let mut b = a.clone();
        b["index"] = serde_json::json!(2); // same name, distinct action-set occurrence
        let mut c = a.clone();
        c["index"] = serde_json::json!(3);
        let legacy = R5Program { main: R5Button::B, sub: R5Button::Unbound, ..Default::default() };
        let child = R5Program { main: R5Button::A, sub: R5Button::X, ..Default::default() };
        let old_bank = RearPrograms { r5: Some(child), l4: Some(child), ..Default::default() };
        let mut store = GameControllerConfigStore::default();
        let mut cfg = store.get(42);
        cfg.r5_program = Some(legacy);
        cfg.rear_programs.r4 = Some(child); // persisted old editor mirror
        assert!(RearProgramGroup::set(42,&mut cfg.rear_program_groups,&a,RearPrograms::default(),old_bank));
        assert!(store.set(42,cfg.clone()));
        let desired = |store:&GameControllerConfigStore,scope:&serde_json::Value|
            store.get(42).scoped_r5(42,Some(scope)).unwrap();
        let display = |store:&GameControllerConfigStore,scope:&serde_json::Value| store.get(42).rear_display(42,Some(scope));
        assert_eq!(desired(&store,&a), R5BankOverride::Inherit);
        assert!(rear_bank_reviewable(42,&BindingChoice::Auto,&cfg,Some(&a)));
        assert!(!rear_bank_reviewable(42,&BindingChoice::Auto,&cfg,None));
        assert!(!rear_bank_reviewable(43,&BindingChoice::Auto,&cfg,Some(&a)));
        assert!(rear_bank_reviewable(42,&BindingChoice::Auto,&GameControllerConfig::default(),None));
        assert_eq!(RearKey::R5.program(&display(&store,&a)),Some(legacy));
        assert!(!rear_restore_available(RearKey::R5,&cfg,42,Some(&a),&display(&store,&a)));
        assert!(save_scoped_rear_to(&mut store,42,RearKey::R5,Some(child),&a,|candidate|{
            assert_eq!(candidate.get(42).r5_program,Some(legacy));
            assert_eq!(desired(candidate,&a),R5BankOverride::Program(child));
            Ok(())
        }));
        assert_eq!(RearKey::R5.program(&display(&store,&a)),Some(child));
        assert_eq!(RearKey::R5.mapping(&display(&store,&a)),child.main.label());
        assert_eq!(RearKey::R5.effective(&display(&store,&a)).sub,child.sub);
        assert_eq!(RearKey::R5.program(&display(&store,&b)),Some(legacy));
        assert!(rear_restore_available(RearKey::R5,&store.get(42),42,Some(&a),&display(&store,&a)));
        let before = store.clone();
        assert!(!save_scoped_r5_to(&mut store,42,&a,R5BankOverride::Unbound,|_| Err(std::io::Error::other("synthetic"))));
        assert!(!save_scoped_r5_to(&mut store,43,&a,R5BankOverride::Unbound,|_|panic!("wrong app")));
        assert_eq!(store,before);
        assert!(save_scoped_r5_to(&mut store,42,&a,R5BankOverride::Unbound,|_|Ok(())));
        let projected = display(&store,&a);
        assert_eq!(desired(&store,&a),R5BankOverride::Unbound);
        assert_eq!(RearKey::R5.mapping(&projected),"Unbound");
        assert_eq!(RearKey::R5.effective(&projected).sub,R5Button::Unbound);
        assert!(RearKey::R5.program(&projected).is_some()); // explicit ownership, zero output
        assert_eq!(RearKey::L4.program(&projected),Some(child));
        assert_eq!(RearKey::R5.program(&display(&store,&b)),Some(legacy));
        assert_eq!(desired(&store,&c),R5BankOverride::Inherit);
        assert!(save_scoped_rear_to(&mut store,42,RearKey::R5,None,&a,|_| Ok(())));
        assert_eq!(desired(&store,&a),R5BankOverride::Inherit);
        assert_eq!(RearKey::R5.program(&display(&store,&a)),Some(legacy));
        assert_eq!(RearProgramGroup::desired(42,&store.get(42).rear_program_groups,&a),Some(old_bank));
        assert_eq!(store.get(42).r5_program,Some(legacy));
        assert_eq!(store.get(42).rear_programs.r4,Some(child));
        assert_eq!(desired(&store,&b),R5BankOverride::Inherit);

        // An inherited already-empty effective value is not proof that this
        // action-set owns its physical R5. Explicit confirmation is a write.
        let empty = R5Program { main:R5Button::Unbound, sub:R5Button::Unbound, ..Default::default() };
        let mut picker = Picker::default();
        picker.open_r5_editor(w42_r5_buttons_opener(R5EditorControl::Binding));
        let mut writes = 0;
        apply_rear_edit(&mut picker,R5Page::Main,empty,R5Edit::Main(R5Button::Unbound),
            Some(R5BankOverride::Inherit),|update| {
                writes += 1;
                assert!(matches!(update,RearSave::R5Unbound));
                false
            });
        assert_eq!(writes,1);
        assert!(picker.r5_save_failed && picker.view == View::R5(R5Page::Main));
        apply_rear_edit(&mut picker,R5Page::Main,empty,R5Edit::Main(R5Button::Unbound),
            Some(R5BankOverride::Inherit),|update| {
                assert!(matches!(update,RearSave::R5Unbound));
                save_scoped_r5_to(&mut store,42,&b,R5BankOverride::Unbound,|_|Ok(()))
            });
        assert_eq!(desired(&store,&b),R5BankOverride::Unbound);
        assert!(picker.view == View::Browse && !picker.r5_save_failed);
        assert_eq!(picker.r5_editor_return.unwrap().control,R5EditorControl::Binding);
        assert_eq!(RearKey::R5.program(&display(&store,&c)),Some(legacy));
    }

    fn w42_r5_buttons_opener(control: R5EditorControl) -> R5EditorAnchor {
        R5EditorAnchor {
            origin: None, key: RearKey::R5,
            scope: R5EditorScope {
                choice: BindingChoice::Auto, action: (0,None), rear_bank: None, visit: Visit { owner: 7, game: 42, opened: 11 }, login: (9, 2), wake: None,
                devices: Vec::new(), endpoint: None,
            },
            control, scroll: 240.0,
        }
    }

    #[test]
    fn w52_rear_gear_rejects_a_lost_or_replaced_action_set_bank() {
        let mut cfg = GameControllerConfig::default();
        let a = serde_json::json!({"set":"Combat","index":1,"device":{"generation":7}});
        let b = serde_json::json!({"set":"Combat","index":2,"device":{"generation":7}});
        cfg.active_action_set = 1;
        cfg.action_set_scope = Some(a.clone());
        for key in RearKey::UI {
            let mut picker = Picker::default();
            let mut origin = w42_r5_buttons_opener(R5EditorControl::Gear);
            origin.key = key;
            origin.scope.action = (1, Some(a.clone()));
            origin.scope = origin.scope.with_bank(Some(&a));
            picker.open_r5_editor(origin);
            let scoped = picker.rear_scope().unwrap();
            assert!(scoped.owns_bank(&cfg, Some(&a)));
            assert!(!scoped.owns_bank(&cfg, Some(&b)));
            assert!(!scoped.owns_bank(&cfg, None));
            let mut other = cfg.clone();
            other.active_action_set = 2;
            other.action_set_scope = Some(b.clone());
            assert!(!scoped.same_config_scope(&BindingChoice::Auto, &other));
            picker.switch(View::R5(R5Page::Sub));
            assert_eq!(picker.editing_rear(), key);
            assert!(!picker.r5_editor_navigation_ready(8));
            assert!(picker.r5_editor_navigation_ready(9));
            assert!(picker.back());
            let rows = rear_rows(key, R5Page::Menu, R5Program::default());
            let child = picker.rear_menu_return.take().unwrap();
            let sub = rear_menu_return_row(&rows, child).unwrap();
            assert!(matches!(rows[sub].2, R5Edit::Open(R5Page::Sub)));
            assert!(picker.back()); // block a second Back before the menu paint
            assert!(!picker.r5_editor_navigation_ready(9));
            assert!(picker.r5_editor_navigation_ready(10));
            assert!(picker.back());
            let returned = picker.r5_editor_return.as_ref().unwrap();
            assert_eq!(returned.key, key);
            assert_eq!(returned.control, R5EditorControl::Gear);
            assert_eq!(returned.scope.rear_bank.as_ref(), Some(&a));
        }
        let local = w42_r5_buttons_opener(R5EditorControl::Gear).scope;
        assert!(local.owns_bank(&GameControllerConfig::default(), None));
        assert!(!local.owns_bank(&GameControllerConfig::default(), Some(&a)));
        assert!(!local.owns_bank(&cfg, None));
        let mut imported = local;
        imported.choice = BindingChoice::Workshop(1);
        assert!(!imported.owns_bank(&GameControllerConfig::default(), None));
    }

    #[test]
    fn w42_pad01_direct_cancel_restores_exact_buttons_id_without_a_second_back() {
        let mut picker = Picker::default();
        let origin = w42_r5_buttons_opener(R5EditorControl::Binding);
        let visit = origin.scope.visit;
        let old_id = editor_card_id(visit, picker.epoch, 0, origin.control.tag(), R5_BUTTONS_ROW);
        picker.open_r5_editor(origin);
        assert!(picker.view == View::R5(R5Page::Main));
        assert!(!picker.r5_editor_navigation_ready(10));
        assert!(picker.r5_editor_navigation_ready(11));
        assert!(picker.back() && picker.view == View::Browse);
        assert!(picker.back() && picker.view == View::Browse); // before the return paint
        assert!(!picker.r5_editor_navigation_ready(11));
        let returned = picker.r5_editor_return.take().unwrap();
        assert_eq!(returned.control, R5EditorControl::Binding);
        assert_eq!(returned.scroll, 240.0);
        assert!(picker.steam_nav_tab == Some(cfg_paint::ConfiguratorNavTab::Buttons));
        let new_id = editor_card_id(visit, picker.epoch, 0, returned.control.tag(), R5_BUTTONS_ROW);
        assert_ne!(new_id, old_id);
        assert_ne!(new_id, editor_card_id(visit, picker.epoch, 0, "igear", R5_BUTTONS_ROW));
        assert!(!picker.r5_editor_navigation_ready(11)); // another pass of the same frame
        assert!(picker.r5_editor_navigation_ready(12));
        assert_eq!(R5EditorControl::from_activation(true, true), None);
    }

    #[test]
    fn w42_pad01_noop_success_and_failure_preserve_the_correct_return_owner() {
        let program = R5Program { main: R5Button::A, ..R5Program::default() };
        for (index, (button, persisted, expected_writes)) in [
            (R5Button::A, false, 0), (R5Button::B, true, 1), (R5Button::B, false, 1),
        ].into_iter().enumerate() {
            let mut picker = Picker::default();
            picker.open_r5_editor(w42_r5_buttons_opener(R5EditorControl::Binding));
            assert!(!picker.r5_editor_navigation_ready(1));
            assert!(picker.claim_r5_editor_edit(2));
            assert!(!picker.claim_r5_editor_edit(2)); // a repeated UI pass cannot write again
            let mut writes = 0;
            gap9::apply(&mut picker, R5Page::Main, program, R5Edit::Main(button), |next| {
                writes += 1;
                assert_eq!(next.unwrap().main, R5Button::B);
                persisted
            });
            assert_eq!(writes, expected_writes, "fixture {index}");
            if expected_writes == 0 || persisted {
                assert!(picker.view == View::Browse && !picker.r5_save_failed);
            } else {
                assert!(picker.view == View::R5(R5Page::Main) && picker.r5_save_failed);
                assert!(picker.r5_editor_return.is_none());
                assert!(picker.back() && picker.view == View::Browse);
            }
            assert_eq!(picker.r5_editor_return.unwrap().control, R5EditorControl::Binding);
        }
    }

    #[test]
    fn w42_pad01_clear_main_from_gear_keeps_the_gear_menu() {
        let program = R5Program { main: R5Button::A, ..R5Program::default() };
        let mut picker = Picker::default();
        picker.open_r5_editor(w42_r5_buttons_opener(R5EditorControl::Gear));
        assert!(!picker.r5_editor_navigation_ready(1));
        assert!(picker.claim_r5_editor_edit(2));
        let mut writes = 0;
        gap9::apply(&mut picker, R5Page::Menu, program, R5Edit::Main(R5Button::Unbound), |next| {
            writes += 1;
            assert_eq!(next.unwrap().main, R5Button::Unbound);
            true
        });
        assert_eq!(writes, 1);
        assert!(picker.view == View::R5(R5Page::Menu));
        assert!(picker.r5_editor_return.is_none());
    }

    #[test]
    fn w42_pad01_nested_gear_and_retired_visit_do_not_share_an_opener() {
        let program = R5Program::default();
        for child in [R5Page::Main, R5Page::Sub, R5Page::Trigger, R5Page::Timing] {
            let mut picker = Picker::default();
            picker.open_r5_editor(w42_r5_buttons_opener(R5EditorControl::Gear));
            assert!(!picker.r5_editor_navigation_ready(1));
            assert!(picker.claim_r5_editor_edit(2));
            gap9::apply(&mut picker, R5Page::Menu, program, R5Edit::Open(child), |_| panic!("navigation wrote"));
            assert!(!picker.r5_editor_navigation_ready(2));
            assert!(picker.r5_editor_navigation_ready(3));
            assert!(picker.back() && picker.view == View::R5(R5Page::Menu));
            assert!(picker.back() && picker.view == View::R5(R5Page::Menu));
            assert!(picker.r5_editor_return.is_none());
            assert!(!picker.r5_editor_navigation_ready(3));
            assert!(picker.r5_editor_navigation_ready(4));
            assert!(picker.back() && picker.view == View::Browse);
            assert_eq!(picker.r5_editor_return.as_ref().unwrap().control, R5EditorControl::Gear);
            picker.interrupt();
            assert!(picker.view == View::Closed && picker.r5_editor_return.is_none());
        }
        let origin = w42_r5_buttons_opener(R5EditorControl::Gear);
        let mut replacement = origin.scope.clone();
        replacement.visit.opened += 1;
        assert!(origin.scope != replacement);
        let mut replacement = origin.scope.clone();
        replacement.visit.owner += 1;
        assert!(origin.scope != replacement);
        let mut replacement = origin.scope.clone();
        replacement.visit.game += 1;
        assert!(origin.scope != replacement);
        let mut replacement = origin.scope.clone();
        replacement.login.1 += 1;
        assert!(origin.scope != replacement);
        let device = CalDevice::from_pad(&ui_w07_cal_fixture("other", 50, "SDL3")).unwrap();
        let mut prior = origin.scope.clone();
        prior.devices.push((device.clone(), Some(3), None));
        let mut replacement = prior.clone();
        replacement.devices[0] = (device, Some(4), None);
        assert!(prior != replacement); // even the same controller ID reconnected
        let mut interrupted = Picker::default();
        interrupted.open_r5_editor(origin);
        interrupted.interrupt();
        assert!(interrupted.view == View::Closed && interrupted.r5_editor_opener.is_none());
    }

    #[test]
    fn w17_r5_distinct_roots_and_nested_back_keep_original_source() {
        use crate::bigpicture::steam_ui::controller::{self, PaddleSource};
        let visit = Visit { owner: 7, game: 42, opened: 11 };
        for (source, root) in [(PaddleSource::Binding,R5Page::Main),
            (PaddleSource::Gear,R5Page::Menu),(PaddleSource::Commands,R5Page::Menu),
            (PaddleSource::Subcommand,R5Page::Sub)] {
            let opener = source.opener(42,3).unwrap();
            let anchor = RearOverviewAnchor { editor: w42_r5_buttons_opener(R5EditorControl::Gear).scope, visit, wake: None, devices: vec![], slot: 3, source };
            assert_eq!(anchor.return_id(true),Some(opener));
            assert_eq!(anchor.return_id(false),Some(controller::overview_extended_buttons_id(42)));
            assert!(anchor.current(visit,None,Some(&[])));
            assert!(!anchor.current(Visit{owner:8,..visit},None,Some(&[])));
            assert!(!anchor.current(Visit{opened:12,..visit},None,Some(&[])));
            assert!(!anchor.current(visit,None,None));
            let device = CalDevice::from_pad(&ui_w07_cal_fixture("other",50,"SDL3")).unwrap();
            assert!(!anchor.current(visit,None,Some(&[device])));
            let mut picker=Picker{view:View::R5(root),overview_opener:Some(opener),rear_anchor:Some(anchor),
                overview_r5:true,..Default::default()};
            if root==R5Page::Menu {
                picker.switch(View::R5(R5Page::Timing));
                assert!(!picker.r5_editor_navigation_ready(1));
                assert!(picker.back() && picker.view==View::R5(R5Page::Menu));
                assert!(!picker.r5_editor_navigation_ready(2));
                assert!(!picker.return_to_entry);
            }
            assert!(picker.back() && picker.return_to_entry && picker.view==View::Closed);
            assert_eq!(picker.overview_opener,Some(opener));
        }
    }

    #[test]
    fn ui_w06_quick_sheets_return_to_the_original_overview_opener() {
        let opener = Id::unique("exact-opener");
        for view in [View::OverviewHelp, View::OverviewPaddle(1,true), View::OverviewGyro, View::R5(R5Page::Menu)] {
            let mut picker = Picker { view, overview_opener: Some(opener),
                overview_r5: matches!(view,View::R5(_)), ..Default::default() };
            assert!(picker.back());
            assert!(picker.view == View::Closed);
            assert!(picker.return_to_entry);
            assert_eq!(picker.overview_opener, Some(opener));
        }
    }

    #[test]
    fn w36b_translates_controller_display_without_changing_saved_ids() {
        let ids = ["Default", super::PADDLE_ACTIONS[0],
            super::PADDLE_ACTIONS[7], super::PADDLE_ACTIONS[8]];
        for (lang, expected) in [
            (i18n::Lang::French, ["Par défaut", "Non attribué", "Capture d'écran", "Accès rapide"]),
            (i18n::Lang::Spanish, ["Predeterminado", "Sin asignar", "Captura", "Acceso rápido"]),
            (i18n::Lang::Russian, ["По умолчанию", "Не назначено", "Скриншот", "Быстрый доступ"]),
            (i18n::Lang::SimplifiedChinese, ["默认", "未绑定", "截图", "快速访问"]),
        ] {
            crate::builtin::with_language(lang, || {
                assert_eq!(ids.map(super::preset_action_label), expected);
                assert_eq!(ids, ["Default", "Unbound", "Screenshot", "Quick Access"]);
                assert_eq!(super::preset_action_label("User-defined"), "User-defined");
            });
        }
    }

    #[test]
    fn controller_save_notice_survives_failure_and_clears_only_on_success() {
        let mut picker = super::Picker::default();
        picker.record_controller_save(false);
        assert!(matches!(picker.notice, Some(super::Notice::ControllerSaveFailed)));
        picker.record_controller_save(true);
        assert!(picker.notice.is_none());
        picker.notice = Some(super::Notice::Kept);
        picker.record_controller_save(true);
        assert!(matches!(picker.notice, Some(super::Notice::Kept)));
    }

    use super::*;

    #[test]
    fn w195_gap4_touch_edits_only_reviewed_game_and_preserves_click_and_other_fields() {
        use templates::{BindingMode,GameControllerLayoutStore,InputBinding,InputSource};
        let mut store=GameControllerLayoutStore::default();
        let mut layout=store.layout_for(42);
        layout.custom_name=Some("Local fixture".to_owned());
        layout.set_binding_override(InputBinding::new(InputSource::RightTrackpad,BindingMode::AsMouse,Some("click"),Some(125)));
        store.set_layout(layout.clone()).unwrap();
        let other=store.layout_for(77);
        store.set_layout(other.clone()).unwrap();
        assert_eq!(gap4_touch_change(&mut store,42,&layout,Gap4Touch::Mode,0),Ok(true));
        let next=store.layout_for(42);
        let b=gap4_touch_binding(&next).unwrap();
        assert_eq!(b.mode,BindingMode::Disabled);
        assert_eq!((b.click_action.as_deref(),b.sensitivity_percent),(Some("click"),Some(125)));
        assert_eq!(next.custom_name,layout.custom_name);
        assert_eq!(gap4_touch_change(&mut store,42,&layout,Gap4Touch::Sensitivity,7),Err(()));
        assert_eq!(gap4_touch_change(&mut store,42,&next,Gap4Touch::Sensitivity,7),Ok(true));
        assert_eq!(gap4_touch_binding(&store.layout_for(42)).unwrap().sensitivity_percent,Some(200));
        assert_eq!(store.layout_for(77),other);
    }
    #[test]
    fn w195_gap4_touch_cancel_invalid_index_and_same_value_never_create_layout() {
        let mut store=templates::GameControllerLayoutStore::default();
        let layout=store.layout_for(42);
        assert!(gap4_touch_change(&mut store,0,&layout,Gap4Touch::Mode,0).is_err());
        assert!(gap4_touch_change(&mut store,42,&layout,Gap4Touch::Mode,3).is_err());
        assert!(gap4_touch_change(&mut store,42,&layout,Gap4Touch::Sensitivity,8).is_err());
        let i=gap4_touch_selected(&layout,Gap4Touch::Mode).unwrap();
        assert_eq!(gap4_touch_change(&mut store,42,&layout,Gap4Touch::Mode,i),Ok(false));
        assert!(store.get(42).is_none());
        let mut picker=Picker::default(); picker.gap4_touch_source=Some(layout);
        picker.switch(View::Gap4RightPad(Gap4Touch::Mode));
        assert!(picker.back() && picker.view==View::Browse && picker.gap4_touch_source.is_none());
    }
    #[test]
    fn w194_gyro_cancel_and_failed_write_preserve_per_game_state() {
        let mut store = GameControllerConfigStore::default();
        assert!(!save_gyro_to(&mut store,0,GyroBehaviorMode::AsMouse,|_| panic!("zero id")));
        assert!(!save_gyro_to(&mut store,42,GyroBehaviorMode::AsMouse,|_| Err(std::io::Error::other("stub"))));
        assert_eq!(store.get(42).gyro_behavior,GyroBehaviorMode::Inherit);
        assert!(save_gyro_to(&mut store,42,GyroBehaviorMode::AsMouse,|_| Ok(())));
        assert_eq!(store.get(42).gyro_behavior,GyroBehaviorMode::AsMouse);
        assert_eq!(store.get(43).gyro_behavior,GyroBehaviorMode::Inherit);
        let mut picker = Picker { view: View::GyroChoices, gyro_from_overview: true,..Default::default() };
        assert!(picker.back() && picker.return_to_entry && picker.view == View::Closed);
        picker.gyro_from_overview = false;
        picker.switch(View::GyroIntro);
        assert!(picker.back() && picker.restore_gyro_focus && picker.view == View::Browse);
    }

    #[test]
    fn w23_gyro_inherit_is_distinct_from_legacy_explicit_off_and_other_modes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        let mut store: GameControllerConfigStore = serde_json::from_str(
            r#"{"games":{"41":{},"42":{"gyro_behavior":"off"},"43":{"gyro_behavior":"as_mouse"},"44":{"gyro_behavior":"as_right_stick"},"45":{"stick_deadzone_pct":20}}}"#
        ).unwrap();
        assert_eq!(store.get(41).gyro_behavior, GyroBehaviorMode::Inherit);
        assert_eq!(store.get(45).gyro_behavior, GyroBehaviorMode::Inherit);
        assert_eq!(store.get(42).gyro_behavior, GyroBehaviorMode::Off);
        assert_eq!(store.get(43).gyro_behavior, GyroBehaviorMode::AsMouse);
        assert_eq!(store.get(44).gyro_behavior, GyroBehaviorMode::AsRightStick);
        let program = r5_effective(&store.get(46));
        assert!(save_r5_to(&mut store,46,Some(program),|cfg| save_controller_config_to_path(&path,cfg)));
        let reopened = read_controller_config_strict(&path).unwrap();
        assert!(reopened.get(46).r5_program.is_some());
        assert_eq!(reopened.get(46).gyro_behavior, GyroBehaviorMode::Inherit);
        let mut deadzone = store.get(47);
        deadzone.stick_deadzone_pct = 20;
        assert!(store.set(47, deadzone));
        save_controller_config_to_path(&path,&store).unwrap();
        assert_eq!(read_controller_config_strict(&path).unwrap().get(47).gyro_behavior,GyroBehaviorMode::Inherit);
        assert!(save_gyro_to(&mut store,48,GyroBehaviorMode::Off,|cfg| {
            assert_eq!(cfg.get(48).gyro_behavior,GyroBehaviorMode::Off);
            save_controller_config_to_path(&path,cfg)
        }));
        let reopened = read_controller_config_strict(&path).unwrap();
        assert_eq!(reopened.get(48).gyro_behavior,GyroBehaviorMode::Off);
        assert_eq!(reopened.get(42).gyro_behavior,GyroBehaviorMode::Off);
        assert!(save_gyro_to(&mut store,48,GyroBehaviorMode::Inherit,|cfg| save_controller_config_to_path(&path,cfg)));
        assert_eq!(read_controller_config_strict(&path).unwrap().get(48).gyro_behavior,GyroBehaviorMode::Inherit);
    }

    #[test]
    fn w196_gap11_timing_transaction_rejects_stale_and_failed_writes() {
        let mut store=GameControllerConfigStore::default();
        let original=r5_effective(&store.get(51));
        assert!(!gap11_edit_to(&mut store,0,original,R5Edit::Delay(50),|_|panic!("global")));
        assert!(!gap11_edit_to(&mut store,51,original,R5Edit::Main(R5Button::X),|_|panic!("unsupported")));
        assert!(!gap11_edit_to(&mut store,51,original,R5Edit::Delay(50),|_|Err(std::io::Error::other("fixture"))));
        assert_eq!(store.get(51).r5_program,None);
        assert!(gap11_edit_to(&mut store,51,original,R5Edit::Delay(50),|_|Ok(())));
        assert!(!gap11_edit_to(&mut store,51,original,R5Edit::Duration(50),|_|panic!("stale")));
        let actual=store.get(51).r5_program.unwrap();
        assert_eq!(actual.delay_ms,original.delay_ms+50);
        assert_eq!((actual.main,actual.sub),(original.main,original.sub));
        assert_eq!(store.get(52).r5_program,None);
    }

    #[test]
    fn w196_gap11_key_preview_back_never_changes_the_saved_command() {
        let mut picker=Picker { view:View::R5(R5Page::Sub),..Default::default() };
        picker.gap11.keys=true;
        picker.gap11.selected=Some((5,1));
        assert!(picker.back() && picker.view==View::R5(R5Page::Sub));
        assert!(!picker.gap11.keys && picker.gap11.selected.is_none());
        assert!(picker.back() && picker.view==View::R5(R5Page::Menu));
    }

    #[test]
    fn w183_r5_editor_persists_a_real_per_game_timeline() {
        assert!(R5Page::Timing.parent() == Some(R5Page::Menu) && R5Page::Menu.parent().is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_controller_config.json");
        let mut cfg = GameControllerConfig::default();
        cfg.back_paddles.r5 = "B".into();
        let mut p = r5_effective(&cfg);
        assert_eq!(p.main, R5Button::B);
        R5Edit::Sub(R5Button::X).apply(&mut p);
        R5Edit::Press(R5Press::Long).apply(&mut p);
        R5Edit::Delay(100).apply(&mut p);
        R5Edit::Duration(50).apply(&mut p);
        R5Edit::MainDelay(50).apply(&mut p);
        R5Edit::MainDuration(100).apply(&mut p);
        let mut store = GameControllerConfigStore::default();
        assert!(store.set(42, cfg));
        assert!(save_r5_to(&mut store, 42, Some(p), |s| {
            save_controller_config_to_path(&path, s)
        }));
        let loaded = load_controller_config_from_path(&path);
        assert_eq!(loaded.games[&42].r5_program, Some(p));
        assert!(!loaded.games.contains_key(&43));
        assert!(!save_r5_to(&mut store, 42, None, |_| Err(
            std::io::Error::other("test write failure")
        )));
        assert_eq!(store.get(42).r5_program, Some(p));
        assert!(!save_r5_to(&mut store, 0, Some(p), |_| panic!(
            "global write"
        )));
        assert!(save_r5_to(&mut store, 42, None, |s| {
            save_controller_config_to_path(&path, s)
        }));
        assert_eq!(store.get(42).back_paddles.r5, "B");
        assert_eq!(
            load_controller_config_from_path(&path).games[&42]
                .r5_program,
            None
        );
    }

    #[test]
    fn w183_r5_back_keeps_the_editor_in_the_existing_game_entry() {
        let mut picker = Picker {
            view: View::R5(R5Page::Timing),
            ..Default::default()
        };
        assert!(picker.back() && picker.view == View::R5(R5Page::Menu));
        assert!(picker.back() && picker.view == View::Browse);
    }

    #[test]
    fn preview_keeps_all_outputs_from_the_active_preset() {
        let doc = LayoutDocument::parse(r#"
            "controller_mappings" {
                "group" {
                    "id" "1"
                    "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" {
                        "binding" "mouse_button LEFT"
                        "binding" "mouse_button RIGHT"
                        "binding" "mouse_button MIDDLE"
                        "binding" "mouse_button 4"
                        "binding" "mouse_button 5"
                    } } } } }
                }
                "preset" { "id" "0" "group_source_bindings" { "1" "button_diamond active" } }
            }
        "#).unwrap();
        let preview = Preview::new(doc);
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0].0, "A");
        assert_eq!(preview.rows[0].1.len(), 4);
        assert_eq!(preview.rows[1].1, vec![Some(client::Output::MouseButton(5).display_label())]);
    }

    #[test]
    fn closing_an_overlay_preserves_undo_but_not_pending_approval() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker { view: View::Loading, pending: Some(rx), ..Default::default() };
        picker.selection.undo = Some(BindingChoice::Auto);
        tx.send(Reply::Checked(true)).unwrap();
        picker.interrupt();
        picker.poll();
        assert!(picker.view == View::Closed && picker.return_to_entry);
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert!(tx.send(Reply::Checked(true)).is_err());
    }

    #[test]
    fn returning_to_the_catalog_tracks_the_choice_then_the_entry() {
        let mut picker = Picker { view: View::Confirm, ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        assert!(picker.selection.select(0));
        assert!(picker.back() && picker.view == View::Preview);
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.return_choice, Some(BindingChoice::Auto));
        assert!(!picker.return_to_entry);
        assert!(picker.back() && picker.view == View::Closed);
        assert!(picker.return_to_entry && picker.return_choice.is_none());
    }

    #[test]
    fn a_pending_layout_read_cannot_cross_a_root_change_or_frame_gap() {
        let mut picker = Picker { root: PathBuf::from("first"), seen: 10, ..Default::default() };
        assert!(picker.continuous(Path::new("first"), 11, None));
        assert!(!picker.continuous(Path::new("next"), 11, None));
        assert!(!picker.continuous(Path::new("first"), 13, None));
        assert!(!picker.continuous(Path::new("first"), 11, Some(InputStamp::default())));
    }

    #[test]
    fn cancelling_a_queued_verification_drops_the_document_before_poll() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker { view: View::Loading, pending: Some(rx), ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.document = Some(Preview::new(LayoutDocument::automatic()));
        tx.send(Reply::Checked(true)).unwrap();
        assert!(picker.back());
        picker.poll();
        assert!(picker.view == View::Browse && picker.document.is_none() && picker.pending.is_none());
    }

    #[test]
    fn cancelled_load_cannot_replace_the_next_preview() {
        let mut picker = Picker::default();
        let (late, first) = mpsc::channel();
        picker.pending = Some(first);
        picker.view = View::Loading;
        assert!(picker.back());
        let (current, next) = mpsc::channel();
        picker.pending = Some(next);
        picker.view = View::Loading;
        assert!(late.send(Reply::Document(None)).is_err());
        current.send(Reply::Items(vec![Item {
            choice: BindingChoice::Auto, title: String::new(), kind: String::new(),
        }], game_input::CommunityCache::Empty)).unwrap();
        picker.poll();
        assert!(picker.view == View::Browse);
        assert!(picker.selection.select(0));
        assert_eq!(picker.selection.preview.as_ref().unwrap().choice, BindingChoice::Auto);
        assert!(picker.back() && picker.selection.preview.is_none());
    }

    #[test]
    fn steady_zero_gamepads_keeps_fallback_confirmation_available() {
        let mut picker = Picker {
            view: View::Confirm,
            displayed: Some(0),
            pads: Some(0),
            ..Default::default()
        };
        assert!(!picker.sync_devices(0));
        assert!(picker.view == View::Confirm);
        assert_eq!(picker.displayed, Some(0));
        assert_eq!(picker.pads, Some(0));
    }

    #[test]
    fn disconnecting_last_gamepad_disarms_confirm_but_keeps_preview_fallback() {
        let mut picker = Picker {
            view: View::Confirm,
            displayed: Some(0),
            document: Some(Preview::new(LayoutDocument::automatic())),
            pads: Some(1),
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        assert!(picker.selection.select(0));
        assert!(picker.sync_devices(0));
        assert!(picker.view == View::Preview);
        assert!(picker.displayed.is_none());
        assert!(picker.document.is_some());
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert_eq!(picker.pads, Some(0));
    }

    #[test]
    fn connecting_a_gamepad_cancels_in_flight_verification_before_poll() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            verifying: true,
            pads: Some(0),
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        assert!(picker.selection.select(0));
        tx.send(Reply::Checked(true)).unwrap();
        assert!(picker.sync_devices(1));
        picker.poll();
        assert!(picker.view == View::Browse);
        assert!(picker.pending.is_none() && !picker.verifying);
        assert_eq!(picker.return_choice, Some(BindingChoice::Auto));
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert!(tx.send(Reply::Checked(true)).is_err());
    }

    #[test]
    fn disconnecting_gamepad_during_catalog_load_preserves_browse_and_blocks_unchecked_verify() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            displayed: Some(0),
            pads: Some(1),
            ..Default::default()
        };
        assert!(picker.sync_devices(0));
        assert!(picker.view == View::Loading && picker.displayed.is_none());
        tx.send(Reply::Items(vec![Item {
            choice: BindingChoice::Auto, title: String::new(), kind: String::new(),
        }], game_input::CommunityCache::Empty)).unwrap();
        picker.poll();
        assert!(picker.view == View::Browse && picker.selection.items.len() == 1);

        let (tx2, rx2) = mpsc::channel();
        picker.view = View::Loading;
        picker.pending = Some(rx2);
        tx2.send(Reply::Checked(true)).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed);
    }

    #[test]
    fn w48_same_count_connection_rekeys_before_verified_reply_can_apply() {
        let device = CalDevice {
            id: "fixture".into(), name: "Fixture".into(), backend: "SDL3",
            vendor: 1, product: 2, slot: Some(0), transport: client::ConnectionKind::Unknown,
            key: "fixture".into(),
        };
        let old = vec![(device.clone(), Some(5))];
        let replacement = vec![(device, Some(6))];
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading, verifying: true, pending: Some(rx),
            pads: Some(1), input_roster: Some(Some(old.clone())),
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        assert!(picker.selection.select(0));
        let epoch = picker.epoch;
        assert!(picker.apply_roster_current(Some(&old)));
        assert!(!picker.apply_roster_current(Some(&replacement)));
        assert!(!picker.apply_roster_current(None));
        tx.send(Reply::Checked(true)).unwrap();
        assert!(picker.sync_device_roster(1, Some(replacement.clone())));
        picker.poll();
        assert!(picker.view == View::Browse && picker.pending.is_none());
        assert_ne!(picker.epoch, epoch);
        assert!(!picker.sync_device_roster(1, Some(replacement)));
        assert!(picker.sync_device_roster(1, None));
        let mut touch = Picker::default();
        let empty = Vec::new();
        assert!(!touch.sync_device_roster(0, Some(empty.clone())));
        assert!(touch.apply_roster_current(Some(&empty)));
    }

    #[test]
    fn w48_editor_catalog_restores_only_the_still_scoped_navigation_opener() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let login = (5, 6);
        let mut picker = Picker { view: View::Browse, ..Default::default() };
        picker.open_editor_catalog(visit, login, 7, EditorCatalogButton::ActionSets);
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.take_editor_catalog_return(visit, login, 7), Some(EditorCatalogButton::ActionSets));
        assert_eq!(picker.take_editor_catalog_return(visit, login, 7), None);
        picker.open_editor_catalog(visit, login, 0, EditorCatalogButton::SavedLayouts);
        picker.finish_layout_commit(Some(BindingChoice::Auto));
        assert!(picker.view == View::Browse);
        assert_eq!(picker.take_editor_catalog_return(visit, (5, 9), 0), None);
        assert!(picker.return_choice.is_none());
        picker.open_editor_catalog(visit, login, 0, EditorCatalogButton::SavedLayouts);
        picker.finish_layout_commit(Some(BindingChoice::Auto));
        assert_eq!(picker.take_editor_catalog_return(visit, login, 0), Some(EditorCatalogButton::SavedLayouts));
    }

    #[test]
    fn w52_saved_layout_editor_uses_the_personal_source_and_returns_without_apply() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let login = (5, 6);
        let mut picker = Picker { view: View::Browse, choose_tab: 3, ..Default::default() };
        picker.selection.bind(visit, &BindingChoice::Auto);
        picker.open_editor_catalog(visit, login, 2, EditorCatalogButton::SavedLayouts);
        assert!(picker.view == View::PersonalTemplates);
        assert_eq!(picker.choose_tab, 1);
        assert!(picker.personal_record.is_none() && picker.personal_review.is_none());
        assert!(!picker.personal_confirm && picker.selection.preview.is_none());
        let origin = picker.editor_catalog_origin.as_ref().unwrap();
        assert!(origin.current(visit, login));
        assert!(!origin.current(Visit { owner: 8, ..visit }, login));
        assert!(!origin.current(Visit { game: 43, ..visit }, login));
        assert!(!origin.current(visit, (5, 7)));
        assert!(personal_catalog_matches(t!("Saved Layouts")));
        assert!(personal_catalog_matches(t!("Local Layouts")));
        assert!(!personal_catalog_matches(t!("Community")));
        for query in ["", t!("Saved Layouts"), t!("Local Layouts"), t!("Saved"), t!("Templates"), t!("Community")] {
            assert_eq!(community_browse::personal_entry_matches(query), personal_catalog_matches(query));
        }
        assert!(!community_browse::personal_entry_matches(t!("Templates")),
            "Back must not restore a Personal card hidden by the current filter");
        // A read failure or changed record refreshes the list without
        // choosing a replacement and preserves the original editor opener.
        picker.reject_personal_record();
        assert!(picker.personal_record.is_none() && picker.personal_rows.is_none());
        assert!(picker.selection.preview.is_none() && !picker.personal_confirm);
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.take_editor_catalog_return(visit, login, 2), Some(EditorCatalogButton::SavedLayouts));
        assert_eq!(picker.take_editor_catalog_return(visit, login, 2), None);
        picker.open_editor_catalog(visit, login, 2, EditorCatalogButton::SavedLayouts);
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.take_editor_catalog_return(visit, (5, 7), 2), None);
        assert!(picker.selection.preview.is_none());
    }

    #[test]
    fn w51_overview_recovery_loads_real_catalog_and_back_returns_to_overview() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let login = (5, 6);
        let mut picker = Picker::default();
        picker.selection.bind(visit, &BindingChoice::Auto);
        picker.overview_opener = Some(crate::bigpicture::steam_ui::controller::overview_action_set_id(42, None));
        picker.open_overview_catalog(visit, login, BindingChoice::Auto, 240.0, false);
        // Synthetic result from the real local catalog ABI, not a fabricated
        // action-set document, and no selected item or write ticket.
        let (tx, rx) = mpsc::channel();
        picker.switch(View::Loading);
        picker.pending = Some(rx);
        tx.send(Reply::Items(game_input::catalog(Vec::new()), game_input::CommunityCache::Empty)).unwrap();
        picker.poll();
        assert!(picker.view == View::Templates);
        assert_eq!(picker.choose_tab, 1);
        assert!(picker.selection.preview.is_none() && picker.document.is_none());
        assert!(!picker.verifying && picker.preview_origin.is_none());
        let origin = picker.overview_catalog_origin.as_ref().unwrap();
        assert!(origin.current(visit, login));
        assert!(!origin.current(visit, (5, 7)));
        assert!(!origin.current(Visit { opened: 4, ..visit }, login));
        assert!(!origin.current(Visit { owner: 8, ..visit }, login));
        assert_eq!(origin.scroll, 240.0);
        assert!(!origin.from_view);
        assert!(picker.back() && picker.view == View::Closed && picker.return_to_entry);
        assert!(picker.pending.is_none() && picker.selection.preview.is_none() && picker.selection.items.is_empty());
        assert_eq!(picker.overview_opener,Some(crate::bigpicture::steam_ui::controller::overview_action_set_id(42,None)));
        assert!(picker.overview_catalog_origin.as_ref().unwrap().current(visit,login));
        // Existing editor→catalog return remains in the editor, not overview.
        let mut editor = Picker { view: View::Browse, ..Default::default() };
        editor.open_editor_catalog(visit, login, 7, EditorCatalogButton::ActionSets);
        assert!(editor.back() && editor.view == View::Browse && !editor.return_to_entry);
    }

    #[test]
    fn w52_view_browse_catalog_back_retains_only_its_original_view_entry() {
        let visit=Visit{owner:7,game:42,opened:3};
        let login=(5,6);
        let opener=crate::bigpicture::steam_ui::controller::view_layout_id(42);
        let mut picker=Picker::default();
        picker.selection.bind(visit,&BindingChoice::Auto);
        picker.overview_opener=Some(opener);
        picker.open_overview_catalog(visit,login,BindingChoice::Auto,73.0,true);
        let(tx,rx)=mpsc::channel();
        picker.switch(View::Loading);
        picker.pending=Some(rx);
        tx.send(Reply::Items(game_input::catalog(Vec::new()),game_input::CommunityCache::Empty)).unwrap();
        picker.poll();
        assert!(picker.view==View::Templates);
        assert!(picker.selection.preview.is_none()&&picker.document.is_none()&&!picker.verifying);
        let origin=picker.overview_catalog_origin.as_ref().unwrap();
        assert!(origin.from_view&&origin.current(visit,login));
        assert_eq!(origin.scroll,73.0);
        assert!(!origin.current(visit,(5,7)));
        assert!(!origin.current(Visit{opened:4,..visit},login));
        assert!(picker.back()&&picker.view==View::Closed&&picker.return_to_entry);
        assert_eq!(picker.overview_opener,Some(opener));
        assert!(picker.pending.is_none()&&picker.selection.preview.is_none());
    }

    #[test]
    fn w51_absent_auto_and_unreadable_known_source_are_not_the_same() {
        assert!(matches!(DisplayState::absent(&BindingChoice::Auto, false),DisplayState::Missing));
        assert!(matches!(DisplayState::absent(&BindingChoice::Auto, true),DisplayState::Failed));
        let explicit = BindingChoice::Template(client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad));
        assert!(matches!(DisplayState::absent(&explicit, false),DisplayState::Failed));
        assert_eq!(DisplayState::absent(&explicit,false).caption(),t!("Source layout unavailable"));
        assert_eq!(DisplayState::absent(&BindingChoice::Auto,false).caption(),t!("No source layout"));
    }

    #[test]
    fn w52_action_set_controls_only_activate_inside_the_scrolling_body() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [480.0, 960.0] {
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0));
                let (_, body, clip) = editor_shell_and_body(view, view.top(), scale, view);
                let card = body.card_rect(0.0, cfg_paint::EDITOR_CARD_H_CSS);
                let controls = cfg_paint::BindingRowControlLayout::compute(card, scale);
                let (left, right) = body.actionset_dual_button_rects(0.0);
                for control in [controls.gear_btn, controls.inline_action_btn, left, right] {
                    assert!(control.is_positive());
                    let half = control.translate(vec2(0.0, clip.bottom() - control.center().y));
                    let visible_response = half.intersect(clip);
                    // The page-wide gate used to accept the clipped response.
                    assert!(view.contains_rect(half) && view.contains_rect(visible_response));
                    assert!(visible_response.is_positive() && !clip.contains_rect(half));
                    assert!(!editor_control_fully_visible(half, clip, visible_response));
                    let full = half.translate(vec2(0.0, clip.bottom() - half.bottom() - 1.0));
                    assert!(editor_control_fully_visible(full, clip, full));
                }
            }
        }
    }

    #[test]
    fn w52_private_author_back_consumes_unpainted_return_but_fresh_back_can_leave(){
        let op=PrivateSetOperation::Author(action_set_editor::Operation::RenameLayer{
            parent:"fixture-parent".into(),key:"fixture-layer".into()});
        let mut picker=Picker{view:View::Browse,epoch:5,displayed:None,
            private_set_return:Some(op.clone()),private_return_drain:true,..Default::default()};
        picker.selection.undo=Some(BindingChoice::Auto);
        assert!(picker.back());
        assert!(picker.view==View::Browse);
        assert_eq!(picker.private_set_return,Some(op));
        picker.displayed=Some(picker.epoch);
        assert!(picker.back());
        assert!(picker.view==View::Closed);
        assert!(picker.private_set_return.is_none()&&!picker.private_return_drain);
        assert_eq!(picker.selection.undo,Some(BindingChoice::Auto));
    }

    #[test]
    fn w52_action_set_return_key_is_focus_only_and_rejects_changed_source() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let root = Path::new("synthetic-root");
        let identity = serde_json::json!({"device":{"id":"synthetic","generation":9},"layout_sha256":"synthetic-digest",
            "set":"ExactKey","index":2});
        let key = |visit,login,install,endpoint,id| action_set_return_key(visit,login,11,root,install,endpoint,id);
        let anchor=key(visit,10,"copy-one","device-generation-nine",identity.clone()).unwrap();
        let mut reordered=identity.clone();
        reordered["index"]=serde_json::json!(0);
        assert_eq!(key(visit,10,"copy-one","device-generation-nine",reordered),Some(anchor));
        assert_ne!(key(visit,10,"copy-two","device-generation-nine",identity.clone()),Some(anchor));
        assert_ne!(key(visit,10,"copy-one","device-generation-ten",identity.clone()),Some(anchor));
        assert_ne!(key(visit,12,"copy-one","device-generation-nine",identity.clone()),Some(anchor));
        assert_ne!(key(Visit{owner:8,..visit},10,"copy-one","device-generation-nine",identity.clone()),Some(anchor));
        let mut changed=identity.clone();
        changed["set"]=serde_json::json!("other");
        assert_ne!(key(visit,10,"copy-one","device-generation-nine",changed),Some(anchor));
        let mut changed=identity.clone();
        changed["layout_sha256"]=serde_json::json!("other-digest");
        assert_ne!(key(visit,10,"copy-one","device-generation-nine",changed),Some(anchor));
        let mut missing=identity;
        missing.as_object_mut().unwrap().remove("device");
        assert_eq!(key(visit,10,"copy-one","device-generation-nine",missing),None);
    }

    #[test]
    fn w48_changed_action_set_source_never_reuses_old_gear_id() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let before = ReviewOrigin::EditorActionSetGear(Id::unique("old source"));
        let replacement = ReviewOrigin::EditorActionSetGear(Id::unique("new source"));
        assert_ne!(before.id(visit, 1), replacement.id(visit, 1));
        assert_ne!(before.id(visit, 1), before.id(visit, 2));
    }

    #[test]
    fn same_pad_count_accepts_only_a_requested_verification() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading, pending: Some(rx), verifying: true, pads: Some(1), ..Default::default()
        };
        tx.send(Reply::Checked(true)).unwrap();
        assert!(!picker.sync_devices(1));
        picker.poll();
        assert!(picker.view == View::Verified && !picker.verifying);
    }

    #[test]
    fn a_replaced_layout_request_retires_the_old_keep_prompt() {
        let request = client::LayoutRequest { account: 7, app_id: 42, request_id: 1 };
        let mut picker = Picker { view: View::Keep(request), displayed: Some(0), ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        picker.review_keep(Some(request));
        assert!(picker.view == View::Keep(request));
        picker.review_keep(Some(client::LayoutRequest { request_id: 2, ..request }));
        assert!(picker.view == View::Browse && picker.displayed != Some(picker.epoch));
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
    }

    #[test]
    fn long_and_split_preview_rows_show_chunk_and_position_cues() {
        let split = vec![
            ("A", vec![Some("L1".into()), Some("R1".into())]),
            ("A", vec![Some("Mouse 5".into())]),
        ];
        assert_eq!(mapping_row_label(&split, 0), "A (1/2)  →  L1 + R1");
        assert_eq!(mapping_row_label(&split, 1), "A (2/2)  →  Mouse 5");

        let mut long = vec![
            ("Start", vec![Some("Esc".into())]),
            ("A", vec![Some("Space".into())]),
            ("A", vec![None]),
        ];
        for _ in 0..7 {
            long.push(("B", vec![Some("Enter".into())]));
        }
        assert!(long.len() > LONG_PREVIEW_ROWS);
        assert_eq!(mapping_row_label(&long, 0), "1/10 · Start  →  Esc");
        assert_eq!(mapping_row_label(&long, 1), "2/10 · A (1/2)  →  Space");
        assert_eq!(mapping_row_label(&long, 2), format!("3/10 · A (2/2)  →  {}", t!("Game actions")));
        assert_eq!(mapping_row_label(&long, 9), "10/10 · B (7/7)  →  Enter");

        // The last row can be the final member of a multi-row group or a
        // single-row group; only the former gets a chunk suffix.
        let mut split_tail = long.clone();
        split_tail.push(("C", vec![Some("F1".into())]));
        assert_eq!(split_tail.len(), 11);
        assert_eq!(mapping_row_label(&split_tail, 3), "4/11 · B (1/7)  →  Enter");
        assert_eq!(mapping_row_label(&split_tail, 9), "10/11 · B (7/7)  →  Enter");
        assert_eq!(mapping_row_label(&split_tail, 10), "11/11 · C  →  F1");
    }

    #[test]
    fn untitled_and_unknown_controller_entries_are_distinguished_without_leaking_ids() {
        let auto = Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() };
        let (auto_label, auto_val) = browse_entry_text(0, &auto, true);
        assert!(auto_label.starts_with("1. ") && !auto_label.contains(t!("Untitled")));
        assert_eq!(auto_val, t!("Current"));
        assert_eq!(browse_entry_text(0, &auto, false).1, "");

        let builtin = Item {
            choice: BindingChoice::Template(client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad)),
            title: String::new(),
            kind: String::new(),
        };
        let (bi_label, bi_val) = browse_entry_text(1, &builtin, false);
        assert!(!bi_label.contains(t!("Untitled")) && bi_val.is_empty());

        let unnamed = Item { choice: BindingChoice::Community(987654), title: String::new(), kind: String::new() };
        let (label, val) = browse_entry_text(2, &unnamed, false);
        assert!(label.contains(t!("Untitled")) && !label.contains("987654"));
        assert_eq!(val, t!("Unspecified controller"));
        let (_, active_val) = browse_entry_text(2, &unnamed, true);
        assert_eq!(active_val, format!("{} · {}", t!("Unspecified controller"), t!("Current")));
    }

    #[test]
    fn w40_community_selection_identity_and_device_generation_are_not_ordinals() {
        let first = Item { choice: BindingChoice::Community(11), title: "same".into(), kind: "Xbox".into() };
        let second = Item { choice: BindingChoice::Community(12), ..first.clone() };
        let base = Id::new("catalog");
        assert_eq!(community_row_id(base, &first, 0), community_row_id(base, &first, 9));
        assert_ne!(community_row_id(base, &first, 0), community_row_id(base, &second, 0));
        let visit = Visit { owner: 7, game: 42, opened: 9 };
        let device = ("pad".into(), "evdev", 1, 2, Some(0), Some(3));
        let login = (4, 5);
        let mut review = CommunityReview { visit, id: 11, login, device, verified_document: None };
        let original = LayoutDocument::automatic();
        assert!(!review.version_matches(Some(&original)));
        review.verified_document = Some(original.clone());
        assert!(review.version_matches(Some(&original)));
        let mut changed_version = original.clone();
        changed_version.set_binding(client::Control::A, &client::Output::Unassigned);
        assert!(original != changed_version);
        assert!(!review.version_matches(Some(&changed_version)) && !review.version_matches(None));
        assert!(review.matches(visit, login, &first.choice, Some(&review.device)));
        assert!(!review.matches(visit, login, &second.choice, Some(&review.device)));
        assert!(!review.matches(visit, (4, 6), &first.choice, Some(&review.device)));
        assert_eq!(exact_catalog_index(&[second.clone(), first.clone()], &first), Some(1));
        assert_eq!(exact_catalog_index(&[first.clone(), first.clone()], &first), None);
        let mut changed = first.clone(); changed.title = "changed".into();
        assert_eq!(exact_catalog_index(&[changed], &first), None);
        let mut replaced = review.device.clone();
        replaced.5 = Some(4);
        assert!(!review.matches(visit, login, &first.choice, Some(&replaced)));
        assert!(!review.matches(Visit { opened: 10, ..visit }, login, &first.choice, Some(&review.device)));
        let mut picker = Picker { view: View::CachedCommunity, catalog_opener: Some(CatalogOpener { item:first.clone(), visit, login, tab:3, scroll:240.0 }),
            community_review: Some(review), ..Default::default() };
        assert!(picker.back() && picker.catalog_refresh_pending);
        assert!(picker.community_review.is_none());
        let opener = picker.return_catalog.take().unwrap();
        assert_eq!(opener.item.choice, first.choice);
        assert!(opener.current(visit, login));
        assert_eq!((opener.tab, opener.scroll), (3, 240.0));
    }

    #[test]
    fn returning_from_undo_or_keep_restores_the_originating_row() {
        let items = vec![
            Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() },
            Item { choice: BindingChoice::Community(11), title: "动作".into(), kind: "Xbox".into() },
        ];
        assert_eq!(browse_return_slot(&items, None, &BindingChoice::Community(11), false), Some(3));
        assert_eq!(
            browse_return_slot(&items, Some(&BindingChoice::Community(11)), &BindingChoice::Community(11), true),
            Some(1),
        );
        assert_eq!(
            browse_return_slot(&items, Some(&BindingChoice::Community(99)), &BindingChoice::Community(99), false),
            Some(1),
        );

        let request = client::LayoutRequest { account: 7, app_id: 42, request_id: 3 };
        let mut picker = Picker {
            view: View::Keep(request),
            return_from_undo: true,
            ..Default::default()
        };
        picker.selection.items = items;
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.return_keep, Some(request));
        assert!(picker.back() && picker.view == View::Closed);
        assert!(picker.return_to_entry && picker.return_keep.is_none() && !picker.return_from_undo);
    }

    #[test]
    fn failed_undo_clears_stale_undo_and_unexpected_verify_reply_fails() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            return_from_undo: true,
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Community(55));
        tx.send(Reply::Document(None)).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed);
        assert!(picker.selection.undo.is_none());
        assert!(!picker.return_from_undo);

        // An unexpected Items reply while verifying must never bypass confirmation.
        let (tx2, rx2) = mpsc::channel();
        picker.view = View::Loading;
        picker.verifying = true;
        picker.pending = Some(rx2);
        tx2.send(Reply::Items(game_input::catalog(Vec::new()), game_input::CommunityCache::Empty)).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed && !picker.verifying);
    }

    #[test]
    fn failed_view_back_and_retire_to_entry_avoid_focus_dead_ends() {
        let mut empty_failed = Picker { view: View::Failed, ..Default::default() };
        assert!(empty_failed.back());
        assert!(empty_failed.view == View::Closed && empty_failed.return_to_entry);

        let missing = BindingChoice::Template(client::TemplateChoice::Installed(
            String::from("missing.vdf").try_into().unwrap(),
        ));
        let mut selection = Selection::default();
        selection.items = game_input::catalog(Vec::new());
        let saved_text = describe_saved(&selection, &missing);
        assert!(saved_text.contains(t!("Unavailable")) && !saved_text.contains("missing.vdf"));
        assert!(!describe_saved(&selection, &BindingChoice::Auto).contains(t!("Unavailable")));

        let retired = Picker::retire_to_entry();
        assert!(retired.view == View::Closed && retired.return_to_entry);
    }

    #[test]
    fn m5_template_badge_only_marks_a_saved_snapshot_for_that_game() {
        let mut store = templates::GameControllerLayoutStore::default();
        let game: AppId = u32::MAX - 210;
        let other: AppId = u32::MAX - 211;
        let default = ControllerTemplateId::GamepadWithJoystickTrackpad;
        let other_template = ControllerTemplateId::WebBrowser;
        let no_badge = (icons::CONTROLLER, "");
        let saved_badge = (icons::CHECK, t!("Saved"));

        // This was the old false positive: layout_for supplies the default
        // before any template is saved for this game.
        assert_eq!(store.layout_for(game).template_id, default);
        assert!(store.get(game).is_none());
        assert!(
            ControllerTemplateId::ALL
                .into_iter()
                .all(|template| { template_snapshot_badge(&store, game, template) == no_badge })
        );

        assert!(
            apply_template_snapshot(&mut store, other, other_template)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            template_snapshot_badge(&store, other, other_template),
            saved_badge
        );
        assert_eq!(
            template_snapshot_badge(&store, game, other_template),
            no_badge
        );

        // Even the default template may be deliberately saved; then and only
        // then should the default list entry have a saved badge.
        let previous = apply_template_snapshot(&mut store, game, default).unwrap();
        assert!(previous.is_none());
        assert_eq!(template_snapshot_badge(&store, game, default), saved_badge);
        assert_eq!(template_snapshot_badge(&store, other, default), no_badge);
        assert_eq!(
            ControllerTemplateId::ALL
                .into_iter()
                .filter(|&template| { template_snapshot_badge(&store, game, template) == saved_badge })
                .count(),
            1
        );

        revert_template_snapshot(&mut store, game, previous).unwrap();
        assert_eq!(template_snapshot_badge(&store, game, default), no_badge);
        assert_eq!(
            template_snapshot_badge(&store, other, other_template),
            saved_badge
        );
    }

    #[test]
    fn m5_template_snapshot_corrupt_load_blocks_both_real_actions_without_consuming_undo() {
        use templates::{LayoutLoadStatus, load_store_from_path};

        let dir = tempfile::tempdir().expect("private synthetic layouts directory");
        let app = 42;
        let prior = GameControllerLayout::for_app(app, ControllerTemplateId::WebBrowser);
        let template = ControllerTemplateId::GamepadWithJoystickTrackpad;
        let undo = Some((app, Some(prior)));
        let mut picker = Picker { template_undo: undo.clone(), ..Picker::default() };
        let unreadable = dir.path().join("non-file.json");
        std::fs::create_dir(&unreadable).unwrap();
        let marker = unreadable.join("untouched");
        std::fs::write(&marker, b"sentinel").unwrap();

        let malformed = dir.path().join("malformed.json");
        let newer = dir.path().join("unsupported.json");
        let encoding = dir.path().join("bad-encoding.json");
        let inputs: [(&Path, &[u8]); 3] = [
            (&malformed, b"{ truncated"),
            (&newer, br#"{"schema_version":4294967295,"games":{}}"#),
            (&encoding, b"\xff\x00\xfe"),
        ];
        for (path, bytes) in inputs {
            std::fs::write(path, bytes).unwrap();
        }
        for path in [&malformed, &newer, &encoding, &unreadable] {
            assert_eq!(load_store_from_path(path).1, LayoutLoadStatus::CorruptFallback);
            picker.view = View::TemplatePreview(template);
            picker.save_template_snapshot(
                app, template, || load_store_from_path(path),
                |_| panic!("fallback store must never be passed to the writer"),
            );
            assert!(picker.view == View::TemplatePreview(template));
            assert!(matches!(picker.notice, Some(Notice::TemplateSnapshotFailed(TemplateSnapshotFailure::Read))));
            assert_eq!(picker.template_undo, undo);

            picker.view = View::Templates;
            picker.undo_template_snapshot(
                app, || load_store_from_path(path),
                |_| panic!("undo must never write a fallback store"),
            );
            assert!(picker.view == View::Templates);
            assert!(matches!(picker.notice, Some(Notice::TemplateSnapshotFailed(TemplateSnapshotFailure::Read))));
            assert_eq!(picker.template_undo, undo);
        }
        for (path, bytes) in inputs {
            assert_eq!(std::fs::read(path).unwrap().as_slice(), bytes);
        }
        assert_eq!(std::fs::read(&marker).unwrap().as_slice(), b"sentinel");
        assert!(unreadable.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn m5_template_snapshot_write_refusal_keeps_receipt_then_actual_save_consumes_it_once() {
        use templates::{LayoutLoadStatus, load_store_from_path, save_store_to_path};

        let dir = tempfile::tempdir().expect("private synthetic layouts directory");
        let path = dir.path().join("controller_layouts.json");
        let app = 42;
        let other = 77;
        let first = ControllerTemplateId::WebBrowser;
        let next = ControllerTemplateId::GamepadWithJoystickTrackpad;
        let load = || load_store_from_path(&path);
        let save = |store: &templates::GameControllerLayoutStore| save_store_to_path(&path, store);
        let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let mut picker = Picker { view: View::TemplatePreview(first), ..Picker::default() };

        assert_eq!(load().1, LayoutLoadStatus::Missing);
        picker.save_template_snapshot(app, first, load, save);
        assert!(matches!(picker.notice, Some(Notice::TemplateApplied)));
        assert!(picker.view == View::Browse);
        assert_eq!(picker.template_undo, Some((app, None)));
        let (mut store, status) = load();
        assert_eq!(status, LayoutLoadStatus::Loaded);
        let mut prior = store.get(app).unwrap().clone();
        prior.custom_name = Some("Synthetic original".into());
        prior.gyro_enabled = Some(true);
        store.set_layout(prior.clone()).unwrap();
        store.select_template(other, first).unwrap();
        save(&store).unwrap();
        let bytes = std::fs::read(&path).unwrap();

        picker.view = View::TemplatePreview(next);
        picker.save_template_snapshot(app, next, load, |candidate| {
            assert_eq!(candidate.get(app).unwrap().template_id, next);
            assert_eq!(candidate.get(other), store.get(other));
            Err(denied())
        });
        assert!(matches!(picker.notice, Some(Notice::TemplateSnapshotFailed(TemplateSnapshotFailure::Write))));
        assert!(picker.view == View::TemplatePreview(next));
        assert_eq!(picker.template_undo, Some((app, None)), "failed save cannot replace an older receipt");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        picker.save_template_snapshot(app, next, load, save);
        assert!(picker.view == View::Browse);
        assert_eq!(picker.template_undo, Some((app, Some(prior.clone()))));
        let current = std::fs::read(&path).unwrap();
        assert_ne!(current, bytes);
        assert_eq!(load().0.get(app).unwrap().template_id, next);
        picker.view = View::Templates;
        picker.undo_template_snapshot(
            other, || panic!("a different AppId must not read or retry this receipt"),
            |_| panic!("a different AppId must not write this receipt"),
        );
        picker.undo_template_snapshot(app, load, |candidate| {
            assert_eq!(candidate.get(app), Some(&prior));
            assert_eq!(candidate.get(other), store.get(other));
            Err(denied())
        });
        assert!(matches!(picker.notice, Some(Notice::TemplateSnapshotFailed(TemplateSnapshotFailure::Write))));
        assert!(picker.view == View::Templates);
        assert_eq!(picker.template_undo, Some((app, Some(prior.clone()))));
        assert_eq!(std::fs::read(&path).unwrap(), current);

        picker.undo_template_snapshot(app, load, save);
        assert!(matches!(picker.notice, Some(Notice::TemplateReverted)));
        assert!(picker.view == View::Browse);
        assert!(picker.template_undo.is_none());
        assert_eq!(load().0, store, "restore the complete old record and preserve the other app");
        picker.undo_template_snapshot(
            app, || panic!("consumed undo must never get to the loader"),
            |_| panic!("consumed undo must never get to the writer"),
        );
    }

    #[test]
    fn builtin_templates_snapshot_apply_revert_and_action_layers_summary() {
        assert_eq!(ControllerTemplateId::ALL.len(), 7);
        let mut store = templates::GameControllerLayoutStore::default();
        let app_id: AppId = 1091500;

        // Apply Mouse Trackpad (gyro enabled) -> verify action layers summary includes GyroAim.
        let prev = apply_template_snapshot(
            &mut store,
            app_id,
            ControllerTemplateId::GamepadWithMouseTrackpad,
        )
        .expect("apply mouse trackpad template");
        assert!(prev.is_none());
        let active = store.layout_for(app_id);
        assert_eq!(active.template_id, ControllerTemplateId::GamepadWithMouseTrackpad);
        let summary = action_layers_summary(&active);
        assert!(summary.contains("Default"));
        assert!(summary.contains("GyroAim"));

        // Apply Nintendo Face Layout -> verify NintendoABXY layer appears and previous snapshot is captured.
        let prev2 = apply_template_snapshot(
            &mut store,
            app_id,
            ControllerTemplateId::NintendoFaceLayout,
        )
        .expect("apply nintendo template");
        assert_eq!(
            prev2.as_ref().map(|l| l.template_id),
            Some(ControllerTemplateId::GamepadWithMouseTrackpad)
        );
        let nintendo_summary = action_layers_summary(&store.layout_for(app_id));
        assert!(nintendo_summary.contains("NintendoABXY"));

        // Revert back to previous snapshot.
        revert_template_snapshot(&mut store, app_id, prev2).expect("revert snapshot");
        assert_eq!(
            store.layout_for(app_id).template_id,
            ControllerTemplateId::GamepadWithMouseTrackpad
        );

        // Picker::back() navigates TemplatePreview -> Templates -> Browse -> Closed.
        let mut picker = Picker {
            view: View::TemplatePreview(ControllerTemplateId::WebBrowser),
            ..Default::default()
        };
        assert!(picker.back() && picker.view == View::Templates);
        assert_eq!(picker.return_template, Some(ControllerTemplateId::WebBrowser));
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.return_template, None);
        assert!(picker.back() && picker.view == View::Closed);
    }

    #[test]
    fn ui_w05_c06_key_controls_restore_exact_opener_and_back_discards_draft() {
        for (tab, keys) in [(cfg_paint::ConfiguratorNavTab::Buttons, BUTTON_KEYS.as_slice()), (cfg_paint::ConfiguratorNavTab::Dpad, DPAD_KEYS.as_slice())] {
            for (idx, &key) in keys.iter().enumerate() {
                assert!(key_card(key) == Some((tab, idx)));
                for gear in [false, true] {
                    let base = LayoutDocument::automatic();
                    let mut draft = base.clone();
                    draft.set_binding(key, &client::Output::Pad(client::Control::Y));
                    assert!(draft != base);
                    let mut picker = Picker { view: View::KeyBinding(key, gear), key_base: Some(base), key_draft: Some(draft), ..Default::default() };
                    assert!(picker.back() && picker.view == View::Browse);
                    assert_eq!(picker.key_return, Some((key, gear)));
                    assert!(picker.key_base.is_none() && picker.key_draft.is_none());
                }
            }
        }
    }

    #[test]
    fn ui_w27_shoulder_rejected_copy_rolls_draft_back_without_touching_other_controls() {
        let mut base = LayoutDocument::automatic();
        base.set_binding(client::Control::RB, &client::Output::Pad(client::Control::Y));
        base.set_binding(client::Control::Up, &client::Output::Pad(client::Control::Down));
        let mut draft = base.clone();
        draft.set_binding(client::Control::LB, &client::Output::Pad(client::Control::X));
        let mut picker = Picker { view: View::KeyBinding(client::Control::LB, false),
            key_base: Some(base.clone()), key_draft: Some(draft), ..Default::default() };
        picker.reject_key_save();
        assert!(picker.key_failed);
        assert_eq!(picker.key_draft.as_ref(), Some(&base));
        assert_eq!(picker.key_base.as_ref(), Some(&base));
        assert!(picker.back());
        assert_eq!(picker.key_return, Some((client::Control::LB, false)));
        assert!(picker.key_base.is_none() && picker.key_draft.is_none());
    }

    #[test]
    fn ui_w27_catalog_search_only_filters_local_display_fields_and_cancels_draft() {
        assert!(catalog_matches("  GAME  PAD ", &["Game Layout", "Gamepad"]));
        assert!(catalog_matches("手柄", &["标准手柄配置", "Local"]));
        assert!(!catalog_matches("unknown", &["Gamepad"]));
        assert!(catalog_matches("", &[]));
        // Empty queries retain the original stable row ids and order, including
        // entries with empty text. Whitespace had the same vacuous-match rule.
        let rows=[["Local Layouts","Saved"],["Gamepad","Template"],["",""],["Community","手柄"]];
        let visible=|query:&str|rows.iter().enumerate().filter(|(_,labels)|catalog_matches(query,*labels)).map(|(i,_)|i).collect::<Vec<_>>();
        assert_eq!(visible(""),vec![0,1,2,3]);
        assert_eq!(visible(" 	 "),vec![0,1,2,3]);
        assert_eq!(visible("GAME"),vec![1]);
        assert_eq!(visible("手柄 community"),vec![3]);
        let mut picker = Picker { view: View::Templates, choose_tab: 3, ..Default::default() };
        picker.catalog_search.set_query("pad".into());
        let rev = picker.catalog_search.revision;
        picker.catalog_search.begin(Id::unique("search-test"));
        picker.catalog_search.draft = "cancelled".into();
        assert!(picker.back() && picker.view == View::Templates);
        assert_eq!(picker.catalog_search.query, "pad");
        assert_eq!(picker.catalog_search.revision, rev);
        assert!(!picker.catalog_search.editing());
        picker.catalog_search.begin(Id::unique("search-test"));
        picker.catalog_search.draft = "  肩键  ".into();
        picker.catalog_search.finish(true);
        assert_eq!(picker.catalog_search.query, "肩键");
        assert_ne!(picker.catalog_search.revision, rev);
        picker.catalog_search.begin(Id::unique("search-test"));
        let committed = picker.catalog_search.query.clone();
        picker.catalog_search.draft = "leaving page".into();
        picker.switch(View::CachedCommunity);
        assert!(!picker.catalog_search.editing());
        assert!(picker.catalog_search.draft.is_empty());
        assert_eq!(picker.catalog_search.query, committed);
        let opener = test_catalog_opener(BindingChoice::Community(17));
        let (visit, login) = (opener.visit, opener.login);
        picker.catalog_opener = Some(opener);
        assert!(picker.back() && picker.view == View::Templates);
        assert_eq!(picker.catalog_search.query, "肩键");
        // Back from the preview queued a chooser return; a duplicate edge
        // cannot leave before the chooser consumes it on its next render.
        assert!(picker.back() && picker.view == View::Templates);
        assert_eq!(picker.catalog_search.query, committed);
        let restored = picker.take_catalog_return_for_render(visit, login).unwrap();
        assert_eq!(restored.item.choice, BindingChoice::Community(17));
        assert!(picker.take_catalog_return_for_render(visit, login).is_none());
        assert!(picker.back() && picker.view == View::Browse);
        assert!(picker.catalog_search.query.is_empty());
        assert!(Picker::retire_to_entry().catalog_search.query.is_empty());
    }

    fn test_catalog_opener(choice: BindingChoice) -> CatalogOpener {
        CatalogOpener { item: Item { choice, title: "Same title".into(), kind: "fixture".into() },
            visit: Visit { owner: 7, game: 42, opened: 3 },
            login: (8, 9), tab: 1, scroll: 240.0 }
    }

    #[test]
    fn w38_layout_writer_refusal_retires_verification_but_retains_exact_catalog_return() {
        let installed = |name: &str| BindingChoice::Template(client::TemplateChoice::Installed(
            name.to_owned().try_into().unwrap(),
        ));
        let chosen = installed("fixture-second.vdf");
        let saved = BindingChoice::Auto;
        let anchor = test_catalog_opener(chosen.clone());
        let visit = anchor.visit;
        let mut p = Picker { view: View::Verified, catalog_opener: Some(anchor), ..Default::default() };
        p.selection.bind(visit, &saved);
        let item = |choice| Item { choice, title: "Same title".into(), kind: "fixture".into() };
        p.selection.items = vec![item(installed("fixture-first.vdf")), item(chosen.clone())];
        p.catalog_search.query = "same".into();
        p.choose_tab = 1;
        assert!(p.selection.select(1));
        let mut calls = 0;
        assert!(!p.selection.commit(visit, &saved, |choice| {
            calls += 1;
            assert_eq!(choice, &chosen);
            false
        }));
        p.finish_layout_commit(None);
        assert_eq!(calls, 1);
        assert!(p.view == View::Failed && matches!(p.notice, Some(Notice::ControllerSaveFailed)));
        assert!(p.selection.preview.is_none() && p.selection.undo.is_none());
        assert!(p.back() && p.view == View::Templates);
        let opener = p.return_catalog.take().unwrap();
        assert_eq!(opener.item.choice, chosen);
        assert_eq!((opener.tab, opener.scroll), (1, 240.0));
        assert_eq!(p.catalog_search.query, "same");
        assert!(opener.current(visit, (8, 9)));
        assert!(!opener.current(Visit { owner: 9, ..visit }, (8, 9)));
        assert!(!opener.current(Visit { game: 43, ..visit }, (8, 9)));
        assert!(!opener.current(Visit { opened: 4, ..visit }, (8, 9)));
        assert!(!opener.current(visit, (8, 10)));
        assert!(!p.selection.commit(visit, &saved, |_| panic!("retired confirm must not reissue")));
    }

    #[test]
    fn w45_template_catalog_back_keeps_exact_card_scroll_and_actor() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let template = ControllerTemplateId::WebBrowser;
        let mut p = Picker { view: View::TemplatePreview(template),
            template_opener: Some(TemplateOpener { template, visit, login: (8, 9), scroll: 240.0 }),
            ..Default::default() };
        assert!(p.back() && p.back());
        assert!(p.view == View::Templates);
        assert_eq!(p.return_template, Some(template));
        let opener = p.return_template_opener.take().unwrap();
        assert_eq!((opener.template, opener.scroll), (template, 240.0));
        assert!(opener.current(visit, (8, 9)));
        assert!(!opener.current(visit, (10, 9)));
        assert!(!opener.current(Visit { opened: 4, ..visit }, (8, 9)));
        assert!(p.back() && p.view == View::Browse);
    }

    #[test]
    fn w52_template_failure_retires_old_mapping_and_same_name_typed_return_is_exact() {
        let visit=Visit {owner:7,game:42,opened:3};
        let old=Item {choice:BindingChoice::Community(21),title:"Twin".into(),kind:"controller_neptune".into()};
        let changed=Item {kind:"controller_xbox".into(),..old.clone()};
        let other=Item {choice:BindingChoice::Community(22),..old.clone()};
        let local=Item {choice:BindingChoice::Template(client::TemplateChoice::Installed(
            "twin.vdf".to_owned().try_into().unwrap())),..old.clone()};
        let mut p=Picker {view:View::Preview,document:Some(Preview::new(LayoutDocument::automatic())),summary_set:2,
            catalog_opener:Some(CatalogOpener {item:old.clone(),visit,login:(8,9),tab:3,scroll:73.0}),
            ..Default::default()};
        p.switch(View::Failed);
        assert!(p.document.is_none() && p.summary_set==0);
        assert!(p.back() && p.view==View::Templates);
        let ret=p.return_catalog.as_ref().unwrap();
        assert_eq!(ret.return_position(&[other.clone(),local.clone(),old.clone()]),(Some(2),73.0));
        assert_eq!(ret.return_position(&[other,local,changed]),(None,0.0));
        let target=PersonalReturnTarget::Catalog(old.clone());
        assert!(target==PersonalReturnTarget::Catalog(old.clone()));
        assert!(target!=PersonalReturnTarget::Catalog(Item {title:"New title".into(),..old.clone()}));
        let mut personal=Picker {view:View::PersonalTemplates,
            personal_catalog_opener:Some(PersonalCatalogOpener {target,visit,login:(8,9),tab:3,
                search_revision:0,scroll:73.0}),..Default::default()};
        assert!(personal.back() && personal.view==View::Templates && personal.catalog_refresh_pending);
        let saved=personal.return_personal_catalog.as_ref().unwrap();
        assert!(saved.current(visit,(8,9),0) && !saved.current(visit,(8,10),0));
        assert!(saved.target==PersonalReturnTarget::Catalog(old));
        assert_eq!((saved.tab,saved.scroll),(3,73.0));
    }

    #[test]
    fn w45_catalog_preview_rejects_same_title_other_item_or_replaced_document() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let choice = BindingChoice::Community(17);
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Synthetic same title");
        let item = Item { choice: choice.clone(), title: doc.title().unwrap_or("").to_owned(),
            kind: doc.mappings().str("controller_type").unwrap_or("").to_owned() };
        let origin = CatalogPreviewOrigin { visit, login: (8, 9), item: item.clone() };
        assert!(origin.current(visit, (8, 9), Some(&item)));
        let other = Item { choice: BindingChoice::Community(18), ..item.clone() };
        assert!(!origin.current(visit, (8, 9), Some(&other)));
        assert!(!origin.current(visit, (10, 9), Some(&item)));
        assert!(!origin.current(visit, (8, 9), None));
        let saved = BindingChoice::Auto;
        let mut p = Picker { view: View::CachedCommunity, preview_origin: Some(origin),
            catalog_opener: Some(test_catalog_opener(choice.clone())), ..Default::default() };
        p.selection.bind(visit, &saved);
        p.selection.items = vec![item];
        assert!(p.selection.select(0));
        p.document = Some(Preview::new(doc.clone()));
        assert!(p.cached_preview_matches(Some(&doc)));
        assert!(!p.cached_preview_matches(None));
        let mut changed = doc.clone();
        changed.set_binding(client::Control::A, &client::Output::Key(0x20));
        assert!(!p.cached_preview_matches(Some(&changed)));
        assert!(p.back() && p.view == View::Templates && p.catalog_refresh_pending);
        assert!(p.document.is_none() && p.preview_origin.is_none());
        assert_eq!(p.return_catalog.map(|opener| opener.item.choice), Some(choice));
    }

    #[test]
    fn w52_cached_community_preview_paints_real_sets_and_retires_to_same_tab() {
        use crate::bigpicture::focus::Focus;

        let choice = BindingChoice::Community(17);
        let saved = BindingChoice::Auto;
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let login = (8, 9);
        let full_title = format!("Community layout {} FINAL", "continued ".repeat(8));
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "actions" {
                "rescue" { "title" "Rescue operations" }
                "orphan" { "title" "Not a preset" }
            }
            "action_layers" { "inspection" { "title" "Inspection layer" } }
            "preset" { "name" "rescue" "group_source_bindings" {} }
            "preset" { "name" "inspection" "group_source_bindings" {} }
        }"#).unwrap();
        doc.set_title(&full_title);
        let original = doc.write();
        let item = Item {
            choice: choice.clone(), title: full_title.chars().take(80).collect::<String>().trim_end().to_owned(),
            kind: "controller_neptune".into(),
        };
        assert!(item.matches_header(doc.title(), doc.mappings().str("controller_type")));
        assert!(!item.title.ends_with(" FINAL"));
        let mut p = Picker { view: View::CachedCommunity, choose_tab: 3,
            catalog_opener: Some(CatalogOpener { tab: 3, ..test_catalog_opener(choice.clone()) }),
            preview_origin: Some(CatalogPreviewOrigin { visit, login, item: item.clone() }),
            document: Some(Preview::new(doc.clone())), ..Default::default() };
        p.selection.bind(visit, &saved);
        p.selection.items = vec![item.clone()];
        assert!(p.selection.select(0));
        assert!(p.cached_community_preview(Visit { game: 43, ..visit }, login).is_none());
        assert!(p.cached_community_preview(Visit { opened: 4, ..visit }, login).is_none());
        assert!(p.cached_community_preview(visit, (8, 10)).is_none());
        p.selection.items.push(Item { choice: BindingChoice::Community(18), ..item.clone() });
        assert!(p.cached_community_preview(visit, login).is_some());
        p.selection.items.push(item);
        assert!(p.cached_community_preview(visit, login).is_none());
        p.selection.items.pop();

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 760.0));
        let key = |index| Id::unique(("cached-community-fixture", index));
        let mut focus = Focus::default();
        focus.current = Some(key(2));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, preview) = p.cached_community_preview(visit, login).unwrap();
            let column = Rect::from_min_size(pos2(12.0, 10.0), vec2(408.0, 0.0));
            let bottom = paint_cached_community_provenance(ui, &mut focus, preview, column, 1.5, egui::Color32::WHITE, key);
            assert!(bottom > column.top() && bottom < screen.bottom());
            assert!(focus.exists(key(2)));
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        let painted = |label: &str| output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.text().contains(label)));
        assert!(painted(&format!("{} · {full_title}", t!("Community"))));
        assert!(painted(t!("Preview only. Apply a layout in the game's controller settings.")));
        assert!(painted(&format!("{}: Rescue operations", t!("Action set"))));
        assert!(painted(&format!("{}: Inspection layer", t!("Action layer"))));
        assert!(!painted("Not a preset") && !painted(t!("Apply Layout")));
        assert_eq!(doc.write(), original);

        assert!(!p.retire_changed_cached_preview(Some(&doc)));
        let mut changed = doc.clone();
        changed.set_binding(client::Control::A, &client::Output::Key(0x20));
        assert!(p.retire_changed_cached_preview(Some(&changed)));
        assert!(p.cached_community_preview(visit, login).is_none() && p.selection.preview.is_none());
        assert!(p.back() && p.view == View::Templates && p.catalog_refresh_pending);
        let opener = p.return_catalog.as_ref().unwrap();
        assert_eq!((&opener.item.choice, opener.tab, opener.scroll), (&choice, 3, 240.0));
        assert!(opener.current(visit, login) && !opener.current(Visit { game: 43, ..visit }, login));
    }

    #[test]
    fn w45_verified_local_template_does_not_apply_a_replaced_same_header_document() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let choice = BindingChoice::Template(client::TemplateChoice::Installed(
            "fixture-layout.vdf".to_owned().try_into().unwrap(),
        ));
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Synthetic template");
        let item = Item { choice, title: doc.title().unwrap_or("").to_owned(),
            kind: doc.mappings().str("controller_type").unwrap_or("").to_owned() };
        let mut p = Picker { view: View::Verified, ..Default::default() };
        p.selection.bind(visit, &BindingChoice::Auto);
        p.selection.items = vec![item];
        assert!(p.selection.select(0));
        p.verified_preview_document = Some(doc.clone());
        assert!(p.verified_target_matches(Some(&doc)));
        assert!(!p.verified_target_matches(None));
        let mut changed = doc.clone();
        changed.set_binding(client::Control::A, &client::Output::Key(0x20));
        assert!(!p.verified_target_matches(Some(&changed)));
        p.switch(View::Failed);
        assert!(!p.verified_target_matches(Some(&doc)));
    }

    #[test]
    fn ui_w05_c06_community_detail_and_help_back_have_no_apply_route() {
        let mut p = Picker { view: View::ActionSetHelp, ..Default::default() };
        assert!(p.back() && p.view == View::Browse && p.help_return);
        p.choose_tab = 3;
        p.view = View::CachedCommunity;
        p.catalog_opener = Some(test_catalog_opener(BindingChoice::Community(41)));
        let (tx, rx) = mpsc::channel();
        p.pending = Some(rx);
        assert!(p.back() && p.view == View::Templates);
        assert_eq!(p.choose_tab, 3);
        assert_eq!(p.return_catalog.map(|opener| opener.item.choice), Some(BindingChoice::Community(41)));
        assert!(tx.send(Reply::Checked(true)).is_err());
    }

    #[test]
    fn w35_menu_editor_explicit_trigger_target_save_and_legacy_labels_never_activate(){
        use NativeMenuPage as P; use NativeSource as S; use NativeTarget as T;
        let scope=serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":9,"account":1,"game":42,"choice":BindingChoice::Auto,
            "layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),"device":{"backend":"SDL3","id":"fixture","vendor":0x28de,"product":0x1205,"generation":8,"epoch":"fixture"}});
        let mut store=GameControllerConfigStore::default();let mut cfg=store.get(42);
        cfg.radial_menu.enabled=true;cfg.radial_menu.slots[0]="Quick Save".into();
        let legacy=cfg.clone();let mut preview=cfg.clone();project_native_menu_rows(&mut preview,Some(&scope));
        assert!(!preview.radial_menu.enabled);assert!(preview.radial_menu.slots.iter().all(|s|s=="Unbound"));
        let sources=menu_sources(P::Radial,Some(&scope));let count=next_menu(ReviewKind::RadialCount,None,&sources,1).unwrap().unwrap();
        let armed=next_menu(ReviewKind::MenuSource(P::Radial),Some(&count),&sources,1).unwrap().unwrap();
        assert_eq!(armed.source,Some(S::LeftStickClick));
        let index=T::CHOICES.iter().position(|v|*v==T::B).unwrap();
        let page=next_menu(ReviewKind::RadialSlot(2),Some(&armed),&sources,index).unwrap().unwrap();
        assert!(next_menu(ReviewKind::RadialSlot(4),Some(&page),&sources,index).is_none());
        assert!(next_menu(ReviewKind::RadialSlot(2),Some(&page),&sources,usize::MAX).is_none());
        assert!(NativeBindingGroup::set_menu(42,&mut cfg.native_bindings,&scope,P::Radial,Some(page.clone())));
        assert!(store.set(42,cfg.clone()));
        let tmp=tempfile::tempdir().unwrap();let path=tmp.path().join("menu.json");
        save_controller_config_to_path(&path,&store).unwrap();
        assert!(NativeBindingGroup::readback(&path,42,&cfg.native_bindings));
        let reread=read_controller_config_strict(&path).unwrap().get(42);
        assert_eq!(reread.radial_menu,legacy.radial_menu);
        assert_eq!(native_menu(&reread,Some(&scope),P::Radial),Some(&page));
        let mut view=reread.clone();project_native_menu_rows(&mut view,Some(&scope));assert_eq!(view.radial_menu.slots[2],"B");
        let mut other=scope.clone();other["device"]["generation"]=9.into();
        project_native_menu_rows(&mut view,Some(&other));assert!(!view.radial_menu.enabled);
        // Strict save refuses a damaged typed target rather than rewriting the entire file.
        let mut json:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["games"]["42"]["native_bindings"][0]["menus"]["radial"]["targets"][0]="Quick Save".into();
        let damaged=serde_json::to_vec(&json).unwrap();std::fs::write(&path,&damaged).unwrap();
        assert!(commit_controller_config_at(&path,&store,&store).is_err());assert_eq!(std::fs::read(path).unwrap(),damaged);
    }

    #[test]
    fn w52_virtual_menu_preview_requires_exact_typed_scope_and_valid_geometry() {
        let scope = serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":9,"account":1,"game":42,
            "choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"fixture","vendor":0x28de,"product":0x1205,"generation":8,"epoch":"fixture"}});
        let mut cfg = GameControllerConfig::default();
        cfg.touch_menu.enabled = true;
        cfg.touch_menu.slots[0] = "Legacy".into();
        assert!(verified_menu_preview(&cfg, Some(&scope), VirtualMenuPreviewKind::Touch).is_none());
        for count in 4_usize..=8 {
            let mut menu = NativeMenuBinding {
                source: Some(NativeSource::LeftPadTouch), targets: vec![NativeTarget::Unbound; count],
            };
            menu.targets[count - 1] = NativeTarget::B;
            assert!(NativeBindingGroup::set_menu(42, &mut cfg.native_bindings, &scope, NativeMenuPage::Touch, Some(menu.clone())));
            assert_eq!(verified_menu_preview(&cfg, Some(&scope), VirtualMenuPreviewKind::Touch), Some(&menu));
            assert!(verified_menu_preview(&cfg, Some(&scope), VirtualMenuPreviewKind::Radial).is_none());
            assert!(verified_menu_preview(&cfg, None, VirtualMenuPreviewKind::Touch).is_none());
            let mut stale = scope.clone();
            stale["device"]["generation"] = 9.into();
            assert!(verified_menu_preview(&cfg, Some(&stale), VirtualMenuPreviewKind::Touch).is_none());
            let cols = touch_preview_cols(count);
            assert_eq!(cols, count.div_ceil(2));
            for slot in 0..count {
                assert_eq!((slot / cols, slot % cols), (slot / count.div_ceil(2), slot % count.div_ceil(2)));
                assert!(slot / cols < 2);
            }
        }
    }

    #[test]
    fn w52_virtual_menu_removal_and_bound_tail_require_same_fresh_review() {
        use NativeTarget as T;
        let old = NativeMenuBinding {
            source: Some(NativeSource::LeftStickClick),
            targets: vec![T::A, T::Unbound, T::Unbound, T::Unbound, T::B, T::Unbound, T::X, T::Unbound],
        };
        let proposed = |index| next_menu(ReviewKind::RadialCount, Some(&old), &[], index).unwrap();
        assert_eq!(virtual_menu_loss(Some(&old), proposed(0).as_ref()), Some(VirtualMenuLoss::RemoveMenu));
        let trim = proposed(2).unwrap();
        let loss = VirtualMenuLoss::Trim { first: 6, last: 8, bound: 1 };
        assert_eq!(virtual_menu_loss(Some(&old), Some(&trim)), Some(loss));
        assert_eq!(trim.source, old.source);
        assert_eq!(trim.targets, old.targets[..5]);
        assert_eq!(virtual_menu_loss(Some(&old), proposed(4).as_ref()), None);
        assert_eq!(virtual_menu_loss(None, None), None);
        let review = VirtualMenuConfirm { choice: 2, loss, opened_frame: 100 };
        assert!(!confirm_virtual_menu_edit(review, 0, 101, 2, Some(loss)));
        assert!(!confirm_virtual_menu_edit(review, 2, 101, 2, Some(loss)));
        assert!(!confirm_virtual_menu_edit(review, 1, 100, 2, Some(loss)));
        assert!(!confirm_virtual_menu_edit(review, 1, 101, 1, Some(loss)));
        assert!(!confirm_virtual_menu_edit(review, 1, 101, 2, Some(VirtualMenuLoss::RemoveMenu)));
        assert!(!confirm_virtual_menu_edit(review, 1, 101, 2, None));
        assert!(confirm_virtual_menu_edit(review, 1, 101, 2, Some(loss)));
        assert!(!virtual_menu_preview_is_continuous(100, 100, 100));
        assert!(virtual_menu_preview_is_continuous(101, 100, 100));
        assert!(!virtual_menu_preview_is_continuous(101, 100, 101));
        assert!(!virtual_menu_preview_is_continuous(103, 100, 101));
    }

    #[test]
    fn radial_and_touch_menu_config_persists_per_game_in_tempdir() {
        let dir = std::env::temp_dir().join(format!(
            "aurora-w7-ctrl-cfg-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("game_controller_config.json");

        let mut store = GameControllerConfigStore::default();
        let mut cfg = store.get(570);
        cfg.gyro_behavior = GyroBehaviorMode::AsMouse;
        cfg.stick_deadzone_pct = 15;
        cfg.trigger_curve = TriggerCurvePreset::HairTrigger;
        cfg.back_paddles.cycle(0);
        cfg.radial_menu.cycle_slot_count(); // enable with 4 slots
        cfg.radial_menu.cycle_slot_count(); // 5 slots
        cfg.radial_menu.cycle_slot_action(0);
        cfg.touch_menu.cycle_slot_count(); // enable with 4 slots
        cfg.touch_menu.cycle_slot_count(); // 5 slots
        cfg.touch_menu.cycle_slot_count(); // 6 slots
        assert!(store.set(570, cfg.clone()));

        let untouched = path.with_extension("json.tmp");
        std::fs::write(&untouched, b"another writer").unwrap();
        save_controller_config_to_path(&path, &store).expect("save config");
        assert_eq!(std::fs::read(&untouched).unwrap().as_slice(), b"another writer");
        let reloaded = load_controller_config_from_path(&path);
        let loaded_570 = reloaded.get(570);
        assert_eq!(loaded_570, cfg);
        assert!(loaded_570.radial_menu.enabled);
        assert_eq!(loaded_570.radial_menu.slots.len(), 5);
        assert!(loaded_570.touch_menu.enabled);
        assert_eq!(loaded_570.touch_menu.slots.len(), 6);
        // Unconfigured game remains default.
        assert_eq!(reloaded.get(730), GameControllerConfig::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn face_button_layout_toggles_cleanly_and_action_set_bar_meets_touch_floor() {
        assert!(steam_skin_controller::ACTION_SET_BAR_HEIGHT >= 44.0);
        assert_eq!(face_layout_label(FaceButtonLayout::XboxABXY), "Xbox (ABXY)");
        assert_eq!(face_layout_label(FaceButtonLayout::NintendoABXY), "Nintendo (BAYX)");

        let mut cfg = GameControllerConfig::default();
        cfg.radial_menu.cycle_slot_count();
        let (spec, actions) = build_steam_controller_spec(
            "Hades II".to_owned(),
            "Gamepad".to_owned(),
            client::pads::emulation::EmulatedDevice::XboxSeries,
            client::pads::emulation::EmulatedDevice::XboxSeries
                .label_localized(false)
                .to_owned(),
            FaceButtonLayout::NintendoABXY,
            true,
            &cfg, None, DeadzoneReadback::Explicit(15),
        );
        assert!(!spec.gyro_supported);
        assert_eq!(spec.binding_rows.len(), actions.len());
        assert!(spec.binding_rows.iter().any(|r| {
            r.input_glyph == "PAD" && r.mapped_action == "Xbox Series"
        }));
        assert!(spec.rows_for_section(ControllerBindingSection::BackPaddles).len() == 4);
        assert!(spec.rows_for_section(ControllerBindingSection::ActionSets).len() >= 7);
    }

    #[test]
    fn preview_slot_clamping_and_stepping_match_focused_virtual_menu_rows() {
        assert_eq!(clamp_preview_slot(0, 0), None);
        assert_eq!(clamp_preview_slot(2, 4), Some(2));
        assert_eq!(clamp_preview_slot(99, 4), Some(3));

        assert_eq!(step_preview_slot(0, 1, 0), None);
        assert_eq!(step_preview_slot(0, -1, 4), Some(3));
        assert_eq!(step_preview_slot(3, 1, 4), Some(0));
        assert_eq!(step_preview_slot(10, 1, 6), Some(0));

        assert_eq!((4..=8).map(touch_preview_cols).collect::<Vec<_>>(), [2, 3, 3, 4, 4]);

        let mut cfg = GameControllerConfig::default();
        cfg.radial_menu.cycle_slot_count(); // enabled, 4 slots
        cfg.touch_menu.cycle_slot_count(); // enabled, 4 slots
        cfg.touch_menu.cycle_slot_count(); // 5 slots

        assert_eq!(
            resolve_preview_target(
                Some(SteamRowAction::CycleRadialMenuSlot(2)),
                VirtualMenuPreviewKind::Touch,
                0,
                &cfg,
            ),
            (VirtualMenuPreviewKind::Radial, Some(2))
        );
        assert_eq!(
            resolve_preview_target(
                Some(SteamRowAction::CycleTouchMenuSlot(4)),
                VirtualMenuPreviewKind::Radial,
                0,
                &cfg,
            ),
            (VirtualMenuPreviewKind::Touch, Some(4))
        );
        // Out-of-range slot index clamps cleanly to last valid slot.
        assert_eq!(
            resolve_preview_target(
                Some(SteamRowAction::CycleRadialMenuSlot(99)),
                VirtualMenuPreviewKind::Radial,
                0,
                &cfg,
            ),
            (VirtualMenuPreviewKind::Radial, Some(3))
        );
    }

    fn ui_w07_cal_fixture(id:&str, vendor:u16, backend:&'static str) -> client::DetectedController {
        client::DetectedController { id:id.into(), name:"Synthetic fixture".into(), family:client::pads::ControllerFamily::Xbox,
            vendor_id:vendor,product_id:1,connection:client::ConnectionKind::Wired,slot:Some(1),battery_percent:None,
            backend,has_rumble:false,has_gyro:false,live:client::LiveInput {raw_lx:0.3,raw_ly:0.4,raw_rx:-0.6,raw_ry:-0.7,..Default::default()} }
    }

    #[test]
    fn ui_w07_c05_live_axis_identity_freshness_and_unplug() {
        use cal_paint::StickCalibrationSide as Side;
        let mut feed=CalFeed::default();
        let now=std::time::Instant::now();
        let a=ui_w07_cal_fixture("a",50,"SDL3");
        let d=CalDevice::from_pad(&a).unwrap();
        let snapshot=client::DetectionSnapshot {backend:"SDL3",controllers:vec![a.clone()],note:None};
        feed.ingest(&snapshot,now, |_| Some(1));
        feed.bind(&d);
        let p=feed.resolve(&d,now).unwrap();
        assert_eq!(p.stick(Side::Left),Some((0.3,-0.4)));
        assert_eq!(p.stick(Side::Right),Some((-0.6,0.7)));
        assert!(feed.resolve(&d,now+CAL_SAMPLE_MAX_AGE+std::time::Duration::from_millis(1)).is_none());
        feed.ingest(&client::DetectionSnapshot {backend:"SDL3",controllers:vec![ui_w07_cal_fixture("b",50,"SDL3")],note:None},now, |_| Some(2));
        assert!(feed.lost && feed.resolve(&d,now).is_none());
        feed.ingest(&snapshot,now, |_| Some(1));
        assert!(feed.resolve(&d,now).is_none()); // no silent rebind
        assert!(CalDevice::from_pad(&ui_w07_cal_fixture("metadata",51,"sysfs")).is_none());
        feed.bind(&d);
        feed.ingest(&client::DetectionSnapshot {backend:"SDL3",controllers:vec![a,ui_w07_cal_fixture("other",50,"SDL3")],note:None},now,
            |_| Some(1));
        assert!(!feed.unique_key(&d));
        assert!(!feed.writeable(&d, Side::Left, now, |_| Some(1)));
    }

    #[test]
    fn w30_calibration_same_name_same_id_new_generation_is_not_the_old_visit() {
        use cal_paint::StickCalibrationSide as Side;
        let pad=ui_w07_cal_fixture("same",50,"SDL3");
        let d=CalDevice::from_pad(&pad).unwrap();
        let snapshot=client::DetectionSnapshot {backend:"SDL3",controllers:vec![pad],note:None};
        let mut feed=CalFeed::default();
        let now=std::time::Instant::now();
        feed.ingest(&snapshot,now, |_| Some(1));
        feed.bind(&d);
        assert!(feed.writeable(&d, Side::Left, now, |_| Some(1)));
        assert!(!feed.writeable(&d, Side::Left, now, |_| Some(2))); // producer already changed
        feed.ingest(&snapshot,now, |_| Some(2)); // same printed endpoint, actual replacement
        assert!(feed.lost);
        assert!(!feed.writeable(&d, Side::Left, now, |_| Some(2)));
        feed.bind(&d); // only explicit reselection
        assert!(feed.writeable(&d, Side::Left, now, |_| Some(2)));
        feed.ingest(&snapshot,now, |_| None);
        assert!(!feed.writeable(&d, Side::Left, now, |_| None));
    }

    #[test]
    fn w52_uinput_calibration_picker_requires_current_unique_native_identity() {
        let pad = ui_w07_cal_fixture("recycled", 50, "SDL3");
        let device = CalDevice::from_pad(&pad).unwrap();
        let mut snapshot = client::DetectionSnapshot {
            backend: "SDL3", controllers: vec![pad.clone()], note: None,
        };
        let at = std::time::Instant::now();
        let mut feed = CalFeed::default();
        feed.ingest(&snapshot, at, |_| Some(7));
        let shown = feed.candidate(&device, at).unwrap();
        assert!(feed.accepts_candidate(&device, shown, at, |_| Some(7)));
        assert!(!feed.accepts_candidate(&device, shown, at, |_| Some(8)));
        // Same ID with different metadata is also ambiguous.
        snapshot.controllers.push(ui_w07_cal_fixture("recycled", 51, "SDL3"));
        feed.ingest(&snapshot, at, |_| Some(7));
        assert!(feed.candidate(&device, at).is_none());
        snapshot.controllers.pop();
        feed.ingest(&snapshot, at, |_| Some(7));
        let explicit = feed.candidate(&device, at).unwrap();
        assert_ne!(shown.inventory, explicit.inventory);
        assert!(!feed.accepts_candidate(&device, shown, at, |_| Some(7)));
        assert!(feed.accepts_candidate(&device, explicit, at, |_| Some(7)));
        feed.ingest(&snapshot, at, |_| None);
        assert!(feed.candidate(&device, at).is_none());
    }

    #[test]
    fn w52_uinput_calibration_owned_input_never_crosses_a_reselect_or_gap() {
        use cal_paint::StickCalibrationSide as Side;
        let pad = ui_w07_cal_fixture("same-device", 53, "SDL3");
        let device = CalDevice::from_pad(&pad).unwrap();
        let snapshot = client::DetectionSnapshot { backend: "SDL3", controllers: vec![pad], note: None };
        let at = std::time::Instant::now();
        let mut feed = CalFeed::default();
        feed.ingest(&snapshot, at, |_| Some(7));
        assert!(feed.bind(&device));
        let old = feed.binding(&device, at, |_| Some(7)).unwrap();
        assert!(feed.authorizes(&device, old, Side::Left, at, |_| Some(7)));
        assert!(!feed.authorizes(&device, old, Side::Left, at, |_| Some(8)));
        let after_gap = at + CAL_SAMPLE_MAX_AGE;
        feed.ingest(&snapshot, after_gap, |_| Some(7));
        assert!(feed.lost && feed.resolve(&device, after_gap).is_none());
        assert!(!feed.authorizes(&device, old, Side::Left, after_gap, |_| Some(7)));
        let pick = feed.candidate(&device, after_gap).unwrap();
        assert!(feed.accepts_candidate(&device, pick, after_gap, |_| Some(7)));
        assert!(feed.bind(&device));
        let new = feed.binding(&device, after_gap, |_| Some(7)).unwrap();
        assert_ne!(old, new);
        for stem in ["slider", "save"] {
            let id = Id::unique(stem);
            assert_ne!(old.control_id(id), new.control_id(id));
            assert_ne!(old.control_id(id).with("drag"), new.control_id(id).with("drag"));
        }
        assert!(!feed.authorizes(&device, old, Side::Right, after_gap, |_| Some(7)));
        assert!(feed.authorizes(&device, new, Side::Right, after_gap, |_| Some(7)));
        feed.ingest(&snapshot, after_gap, |_| Some(8));
        assert!(!feed.authorizes(&device, new, Side::Right, after_gap, |_| Some(8)));
    }

    #[test]
    fn ui_w07_c05_draft_updates_only_selected_device_and_axis() {
        let d=CalDevice::from_pad(&ui_w07_cal_fixture("a",50,"SDL3")).unwrap();
        let other=CalDevice::from_pad(&ui_w07_cal_fixture("b",51,"SDL3")).unwrap();
        let mut cfg=client::ControllerSettings::default();
        let base=cfg.calibration_for(&d.key);
        cfg.set_device_calibration(other.key.clone(),client::PadCalibration{left_deadzone:0.25,..base});
        let mut draft=CalDraft::new(d.clone(),base,None);
        assert!(draft.next_settings(&cfg).is_none()); // no edit, no persistence
        draft.raw[0]=9000;
        let next=draft.next_settings(&cfg).unwrap();
        assert_eq!(next.calibration,cfg.calibration);
        assert_eq!(next.calibration_for(&other.key),cfg.calibration_for(&other.key));
        assert_eq!(next.calibration_for(&d.key).left_deadzone,9000.0/32768.0);
        assert_eq!(next.calibration_for(&d.key).right_deadzone,base.right_deadzone);
        assert!(draft.next_settings(&next).is_none()); // stale edit cannot overwrite
        let mut same_effective_new_override=cfg.clone();
        same_effective_new_override.set_device_calibration(d.key.clone(),base);
        assert!(draft.next_settings(&same_effective_new_override).is_none()); // inherited vs explicit base changed
        draft.raw[1]=CAL_BACKEND_MAX+1;
        assert!(draft.next_settings(&cfg).is_none());
        assert_eq!(cfg.calibration_for(&d.key),base); // cancel discards local draft
    }

    #[test]
    fn ui_w07_c05_summary_distinguishes_unknown_unbound_and_multi_action_sets() {
        use client::{Control as C,Output};
        let mut doc=LayoutDocument::automatic();
        doc.set_binding(C::A,&Output::Unassigned);
        doc.set_binding(C::B,&Output::Pad(C::Y));
        let p=Preview::new(doc);
        assert_eq!(summary_control(Some(&p),None,C::A),t!("Unbound"));
        assert_eq!(summary_control(Some(&p),None,C::B),"Y");
        assert_eq!(summary_control(Some(&p),None,C::X),t!("Unknown"));
        assert_eq!(summary_control(None,None,C::A),t!("Unknown"));
        let set=client::ActionSetSummary {name:"fixture".into(),title:"Fixture".into(),is_layer:true,
            bindings:vec![("button_diamond".into(),"button_a".into(),vec!["First".into(),"Second".into()])]};
        assert_eq!(summary_control(Some(&p),Some(&set),C::A),"2 · First / Second");
        assert_eq!(summary_control(Some(&p),Some(&set),C::B),t!("Unknown"));
        let (device,family,approx)=summary_device(Some("controller_neptune"),paint::GlyphFamily::Xbox);
        assert!(device==cfg_paint::SummaryDeviceKind::SteamDeck && family==paint::GlyphFamily::SteamDeck && !approx);
    }

    #[test]
    fn controller_sheet_uses_view_and_scale_not_a_device_fingerprint() {
        for (width, height, scale) in [(960.0, 540.0, 1.0), (1280.0, 800.0, 1.25),
                                        (1920.0, 920.0, 1.8), (1024.0, 1024.0, 1.5)] {
            let view = Rect::from_min_size(pos2(12.0, 10.0), vec2(width, height));
            let u = fitted_sheet_unit(view, scale).unwrap();
            assert!(u * 91.0 >= paint::MIN_HIT_TARGET_PX);
            assert!(gap9::sheet(width, height, u).is_some());
        }
        assert!(fitted_sheet_unit(Rect::NOTHING, 1.0).is_none());
    }

    #[test]
    fn emulated_controller_targets_match_four_valid_odin3_ids_only() {
        let expected_ids = ["deck-uhid", "xbox-series", "xb360", "ds5"];
        let actual_ids: Vec<&str> = client::pads::emulation::EmulatedDevice::ALL
            .iter()
            .map(|dev| dev.inputplumber_target_id())
            .collect();
        assert_eq!(actual_ids, expected_ids);
        assert!(actual_ids.iter().all(|id| !id.contains("switch")));

        // Verify unsupported legacy Nintendo Pro target ID is strictly rejected.
        let forbidden = ["switch", "pro"].join("-");
        assert_eq!(
            client::pads::emulation::EmulatedDevice::from_target_id(&forbidden),
            None
        );
    }

    #[test]
    fn m29r_stale_browse_undo_matching_saved_is_hidden_and_cleared() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let saved = BindingChoice::Template(client::TemplateChoice::Installed(
            "current.vdf".to_owned().try_into().unwrap(),
        ));
        let other = BindingChoice::Template(client::TemplateChoice::Installed(
            "previous.vdf".to_owned().try_into().unwrap(),
        ));
        let mut picker = Picker {
            view: View::Browse,
            return_from_undo: true,
            ..Default::default()
        };
        picker.selection.bind(visit, &saved);
        picker.selection.items = vec![
            Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() },
            Item { choice: saved.clone(), title: "Current".into(), kind: "Xbox".into() },
        ];
        // External switch left undo == Some(saved): Browse hides and clears it.
        picker.selection.undo = Some(saved.clone());
        assert!(picker.prune_browse_undo(&saved));
        assert!(picker.selection.undo.is_none());
        assert!(!picker.return_from_undo);
        assert!(!picker.selection.select_previous());
        assert_eq!(
            browse_return_slot(&picker.selection.items, picker.selection.undo.as_ref(), &saved, false),
            Some(3),
        );

        // External LocalFile/Workshop undo is also cleared.
        picker.selection.undo = Some(BindingChoice::LocalFile("external.vdf".into()));
        picker.return_from_undo = true;
        assert!(picker.prune_browse_undo(&saved));
        assert!(picker.selection.undo.is_none() && !picker.return_from_undo);

        // Legitimate distinct undo target remains available.
        picker.selection.undo = Some(other.clone());
        assert!(!picker.prune_browse_undo(&saved));
        assert_eq!(picker.selection.undo, Some(other));
    }

    #[test]
    fn m29r_uncataloged_undo_preview_survives_refresh_and_commits_with_exact_doc_check() {
        let visit = Visit { owner: 7, game: 42, opened: 3 };
        let login = (8, 9);
        let old = BindingChoice::Template(client::TemplateChoice::Installed(
            "uncataloged-old.vdf".to_owned().try_into().unwrap(),
        ));
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_neptune"
            "preset" { "id" "0" "name" "Default" }
        }"#).unwrap();
        doc.set_title("Custom Shooter");

        let mut picker = Picker { view: View::Browse, ..Default::default() };
        picker.selection.bind(visit, &old);
        // Current catalog lists only Auto; `old` is absent from items.
        picker.selection.items = game_input::catalog(Vec::new());
        assert!(picker.selection.select(0));
        assert!(picker.selection.commit(visit, &old, |c| *c == BindingChoice::Auto));
        assert_eq!(picker.selection.undo, Some(old.clone()));

        assert!(picker.selection.select_previous());
        let item = picker.selection.preview.as_ref().unwrap().clone();
        assert_eq!(item.choice, old);
        assert!(item.title.is_empty() && item.kind.is_empty());
        assert!(exact_catalog_index(&picker.selection.items, &item).is_none());
        assert!(picker.preview_header_matches(&item, &doc));

        picker.preview_origin = Some(CatalogPreviewOrigin { visit, login, item: item.clone() });
        picker.document = Some(Preview::new(doc.clone()));
        picker.view = View::Preview;

        let t0 = std::time::Instant::now();
        assert_eq!(picker.refresh_managed_preview_with(visit, login, t0, |c| {
            assert_eq!(c, &old);
            Some(doc.clone())
        }), (false, true));
        assert!(picker.view == View::Preview && picker.document.is_some());

        picker.view = View::Confirm;
        let t1 = t0 + std::time::Duration::from_secs(1);
        assert_eq!(picker.refresh_managed_preview_with(visit, login, t1, |_| Some(doc.clone())), (false, true));
        assert!(picker.view == View::Confirm);

        // Negative controls: changed document, missing document, wrong login,
        // cleared undo, or conflicting catalog entry must still retire to Failed.
        let mut mutated = doc.clone();
        mutated.set_binding(client::Control::A, &client::Output::Key(0x20));
        let make_confirm = || {
            let mut p = Picker {
                view: View::Confirm,
                preview_origin: Some(CatalogPreviewOrigin { visit, login, item: item.clone() }),
                document: Some(Preview::new(doc.clone())),
                ..Default::default()
            };
            p.selection.bind(visit, &BindingChoice::Auto);
            p.selection.items = game_input::catalog(Vec::new());
            p.selection.undo = Some(old.clone());
            assert!(p.selection.select_previous());
            p
        };
        let mut changed_doc = make_confirm();
        assert_eq!(changed_doc.refresh_managed_preview_with(visit, login, t0, |_| Some(mutated.clone())), (true, false));
        assert!(changed_doc.view == View::Failed && changed_doc.selection.preview.is_none());

        let mut missing_doc = make_confirm();
        assert_eq!(missing_doc.refresh_managed_preview_with(visit, login, t0, |_| None), (true, false));
        assert!(missing_doc.view == View::Failed);

        let mut wrong_login = make_confirm();
        assert_eq!(wrong_login.refresh_managed_preview_with(visit, (8, 10), t0, |_| Some(doc.clone())), (true, false));
        assert!(wrong_login.view == View::Failed);

        let mut cleared_undo = make_confirm();
        cleared_undo.selection.undo = None;
        assert_eq!(cleared_undo.refresh_managed_preview_with(visit, login, t0, |_| Some(doc.clone())), (true, false));
        assert!(cleared_undo.view == View::Failed);

        let mut conflicting_catalog = make_confirm();
        conflicting_catalog.selection.items.push(Item {
            choice: old.clone(),
            title: "Tampered".into(),
            kind: "controller_neptune".into(),
        });
        assert_eq!(conflicting_catalog.refresh_managed_preview_with(visit, login, t0, |_| Some(doc.clone())), (true, false));
        assert!(conflicting_catalog.view == View::Failed);

        // Final verification boundary matches exact document and rejects mutation, then commits.
        picker.view = View::Verified;
        picker.verified_preview_document = Some(doc.clone());
        assert!(picker.verified_target_matches(Some(&doc)));
        assert!(!picker.verified_target_matches(Some(&mutated)));
        assert!(!picker.verified_target_matches(None));
        let mut written = None;
        assert!(picker.selection.commit(visit, &BindingChoice::Auto, |choice| {
            written = Some(choice.clone());
            true
        }));
        assert_eq!(written, Some(old.clone()));
        assert!(picker.selection.undo.is_none() && picker.selection.preview.is_none());

        // Uncataloged Automatic undo (empty items, no document) also survives refresh and commits.
        let mut auto_picker = Picker { view: View::Preview, ..Default::default() };
        auto_picker.selection.bind(visit, &old);
        auto_picker.selection.undo = Some(BindingChoice::Auto);
        assert!(auto_picker.selection.select_previous());
        let auto_item = auto_picker.selection.preview.as_ref().unwrap().clone();
        auto_picker.preview_origin = Some(CatalogPreviewOrigin { visit, login, item: auto_item });
        assert_eq!(auto_picker.refresh_managed_preview_with(visit, login, t0, |_| panic!("Auto reads no file")), (false, false));
        assert!(auto_picker.view == View::Preview);
        assert!(auto_picker.verified_target_matches(None));
        assert!(auto_picker.selection.commit(visit, &old, |c| *c == BindingChoice::Auto));
        assert!(auto_picker.selection.undo.is_none());
    }
}

#[cfg(test)]
mod w11_checked_controller_tests {
    use super::*;
    #[test]
    fn config_checked_commit_rejects_stale_and_corrupt_disk() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("fixture.json");
        let old=GameControllerConfigStore::default();let mut next=old.clone();
        let mut cfg=next.get(42);cfg.stick_deadzone_pct=20;assert!(next.set(42,cfg));
        assert!(commit_controller_config_at(&path,&old,&next).is_ok());
        assert_eq!(read_controller_config_strict(&path).unwrap(),next);
        assert!(commit_controller_config_at(&path,&old,&old).is_err());
        assert_eq!(read_controller_config_strict(&path).unwrap(),next);
        std::fs::write(&path,b"not-json").unwrap();
        assert!(commit_controller_config_at(&path,&next,&old).is_err());
        assert_eq!(std::fs::read(&path).unwrap(),b"not-json");
    }
    #[test]
    fn w34_native_review_metadata_matches_exact_route_and_generation_not_first_pad(){
        use client::pads::{ConnectionKind, ControllerFamily};
        let pad=|id:&str,backend,vendor,product|client::DetectedController{
            id:id.into(),name:id.into(),family:ControllerFamily::Generic,vendor_id:vendor,product_id:product,
            connection:ConnectionKind::Wired,slot:None,battery_percent:None,backend,has_rumble:false,has_gyro:false,
            live:Default::default(),
        };
        let mut snapshot=client::DetectionSnapshot{controllers:vec![
            pad("first","XInput",1,2),pad("selected","SDL3",0x28de,0x1205)],..Default::default()};
        let generation=|p:&client::DetectedController|Some((p.id.clone(),if p.id=="selected"{7u32}else{4}));
        let exact=("selected".to_owned(),7);
        let device=exact_cal_device(&snapshot,&exact,generation).unwrap();
        assert_eq!((device.backend,device.vendor,device.product),("SDL3",0x28de,0x1205));
        assert!(exact_cal_device(&snapshot,&("selected".to_owned(),6),generation).is_none());
        snapshot.controllers.reverse();
        assert_eq!(exact_cal_device(&snapshot,&exact,generation).unwrap(),device);
        snapshot.controllers.push(snapshot.controllers[0].clone());
        assert!(exact_cal_device(&snapshot,&exact,generation).is_none());
    }
    #[test]
    fn w34_virtual_dropdown_indices_are_exact_and_cancel_retires_review(){
        use client::pads::emulation::EmulatedDevice;
        use game_input::VirtualReviewChoice::{Target,Face};
        assert_eq!(virtual_review_choice(ReviewKind::Target,0),Some(Target(None)));
        for (i,d) in EmulatedDevice::ALL.iter().copied().enumerate(){
            assert_eq!(virtual_review_choice(ReviewKind::Target,i+1),Some(Target(Some(d))));
        }
        assert_eq!(virtual_review_choice(ReviewKind::Target,EmulatedDevice::ALL.len()+1),None);
        assert_eq!(virtual_review_choice(ReviewKind::Face,0),Some(Face(FaceButtonLayout::XboxABXY)));
        assert_eq!(virtual_review_choice(ReviewKind::Face,1),Some(Face(FaceButtonLayout::NintendoABXY)));
        assert_eq!(virtual_review_choice(ReviewKind::Face,2),None);
        let scope=Visit{owner:7,game:42,opened:1};
        let origin=ReviewOrigin::Card(0,"drop",0);
        let mut picker=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
            kind:ReviewKind::Target,origin,scope,saved:BindingChoice::Auto,revision:0,expected:Default::default(),
            devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,axis_ticket:None,
            native_epochs:(0,0,0),virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,
        }),..Default::default()};
        assert!(picker.back());
        assert!(picker.config_review.is_none() && picker.view==View::Browse);
    }
    #[test]
    fn compact_review_origins_restore_distinct_new_epochs(){
        let scope=Visit{owner:7,game:42,opened:1};
        let origin=ReviewOrigin::Card(2,"drop",0);
        assert_ne!(origin.id(scope,1),origin.id(scope,2));
        assert_ne!(ReviewOrigin::Row(1,3,false).id(scope,2),ReviewOrigin::Row(1,3,true).id(scope,2));
    }
}


#[cfg(test)]
mod w25_native_card_tests {
    use super::*;
    use cfg_paint::ConfiguratorNavTab as Tab;
    #[test]
    fn both_openers_return_to_the_same_twenty_cards_without_aliases() {
        let visit=Visit{owner:7,game:42,opened:1};
        let mut focus=std::collections::HashSet::new();
        let mut sources=std::collections::BTreeSet::new();
        for (tab,lo,hi) in [(Tab::Triggers,0,4),(Tab::Joysticks,0,4),(Tab::Trackpads,0,6),(Tab::Trackpads,30,36)] {
            for idx in lo..hi {
                for gear in [false,true] {
                    let (s,origin)=native_card(tab,idx,gear).unwrap();
                    if !gear {assert!(sources.insert(s));}
                    assert!(focus.insert(origin.id(visit,4)));
                    let mut p=Picker{view:View::ConfigChoice, config_review:Some(ConfigReview{
                        kind:ReviewKind::Native(s,gear),origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                        expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,axis_ticket:None,native_epochs:(0,0,0),
                        virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false}),..Default::default()};
                    assert!(p.back() && p.view==View::Browse);
                    assert!(p.config_review.is_none()); // Back retires the review, not just its view.
                    assert_eq!(p.config_return.unwrap().id(visit,9),origin.id(visit,9));
                }
            }
        }
        assert_eq!((sources.len(),focus.len()),(20,40));
        assert!(native_card(Tab::Trackpads,20,false).is_none());
    }
    #[test]
    fn w28_native_dpad_mode_options_independent_from_four_direction_cards(){
        let visit=Visit{owner:7,game:42,opened:1};
        let origin=ReviewOrigin::Card(1,"drop",0);
        for idx in 0..4 {
            let (tab,n)=key_card(DPAD_KEYS[idx]).unwrap();
            assert_eq!((tab,n),(Tab::Dpad,idx));
            for tag in ["iprim","igear"] {
                assert_ne!(origin.id(visit,9),ReviewOrigin::Card(1,tag,idx).id(visit,9));
            }
        }
        assert_eq!(NATIVE_DPAD_CHOICES.len(),3);
        assert_eq!(NATIVE_DPAD_CHOICES[0],NativeDpadMode::Unchanged);
        assert_ne!(native_dpad_mode_label(NativeDpadMode::FourWay),native_dpad_mode_label(NativeDpadMode::Combined));
        assert_eq!(scoped_dpad_saved(&GameControllerConfig::default(),42,None),None);
        let legacy=serde_json::json!({"game":42,"account":7,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64)});
        assert_eq!(scoped_dpad_saved(&GameControllerConfig::default(),42,Some(&legacy)),None);
        let owner=76561197960265729u64;
        let exact=serde_json::json!({"scope_version":2,"game":42,"owner":owner,"login_epoch":1,
            "account":model::account_id(owner),"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":"fixture","generation":7,"epoch":"test","vendor":1,"product":2}});
        let mut cfg=GameControllerConfig::default();
        assert_eq!(scoped_dpad_saved(&cfg,42,Some(&exact)),Some(NativeDpadMode::Unchanged));
        assert!(NativeAxisGroup::set(42,&mut cfg.native_axes,&exact,ScopedAxisTuning::default(),
            ScopedAxisTuning{dpad_mode:NativeDpadMode::FourWay,..Default::default()}));
        assert_eq!(scoped_dpad_saved(&cfg,42,Some(&exact)),Some(NativeDpadMode::FourWay));
        let mut changed=exact;changed["device"]["generation"]=8.into();
        assert_eq!(scoped_dpad_saved(&cfg,42,Some(&changed)),Some(NativeDpadMode::Unchanged));
        let mut picker=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
            kind:ReviewKind::DpadMode,origin,scope:visit,saved:BindingChoice::Auto,revision:0,
            expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,
            axis_ticket:None,native_epochs:(0,0,0),virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false
        }),..Default::default()};
        assert!(picker.back());
        assert_eq!(picker.config_return.unwrap().id(visit,10),origin.id(visit,10));
    }

    #[test]
    fn w52_motion_test_orders_host_receipts_and_releases_only_its_generation() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static RELEASED: AtomicU64 = AtomicU64::new(0);
        let login = (3, 5);
        let mut test = OdinMotion::new(7, login, |g| RELEASED.store(g, Relaxed));
        let sample = client::pads::OdinGyroSample { generation: 7, host_event_ns: 123,
            received_at: std::time::Instant::now(), degrees_per_second: [40.0, -60.0, 20.0] };
        assert!(test.refresh(1, login, || Some(7), || Some(sample)));
        assert_eq!(test.rates, Some(sample.degrees_per_second));
        assert!(test.refresh(1, login, || Some(7), || panic!("same frame must not consume twice")));
        for (frame, value) in [
            (2, Some(sample)), (3, None),
            (4, Some(client::pads::OdinGyroSample { host_event_ns: 122, ..sample })),
            (5, Some(client::pads::OdinGyroSample { host_event_ns: 124, degrees_per_second: [f32::NAN;3], ..sample })),
            (6, Some(client::pads::OdinGyroSample { host_event_ns: 125,
                received_at: sample.received_at + std::time::Duration::from_secs(60), ..sample })),
        ] {
            assert!(test.refresh(frame, login, || Some(7), || value));
            assert!(test.rates.is_none());
        }
        assert_eq!(test.last_event, 123);
        assert!(!test.refresh(7, login, || Some(7), || Some(client::pads::OdinGyroSample { generation: 8, ..sample })));
        assert!(!test.refresh(8, (3,6), || Some(7), || panic!("new login")));
        assert!(!test.refresh(9, login, || None, || panic!("disconnected")));
        assert!(!test.refresh(10, login, || Some(8), || panic!("reconnected")));
        let opener = crate::bigpicture::steam_ui::controller::odin_test_id(42);
        let mut picker = Picker { view: View::OdinMotion, odin_motion: Some(test),
            overview_opener: Some(opener), ..Default::default() };
        assert!(picker.back() && picker.view == View::Closed && picker.return_to_entry);
        assert!(picker.odin_motion.is_none());
        assert_eq!(picker.overview_opener, Some(opener));
        assert_eq!(RELEASED.load(Relaxed), 7);
        let (position, tilt) = motion_target(sample.degrees_per_second);
        assert!(position.x < 0.0 && position.y < 0.0 && tilt.y > 0.0);
        assert!(motion_target([5000.0;3]).0.length() <= 1.001);
    }

    #[test]
    fn w52_motion_preview_consumes_entry_press_and_closes_by_pad_or_pointer() {
        use crate::bigpicture::focus::Focus;
        let close = Id::new("motion-test-close");
        for s in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let mut focus = Focus::default();
            let mut target = None;
            for frame in 0..4 {
                let mut events = Vec::new();
                if frame >= 2 {
                    let pos = target.unwrap();
                    events.push(egui::Event::PointerMoved(pos));
                    events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                        pressed: frame == 2, modifiers: egui::Modifiers::NONE });
                }
                let mut dismissed = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), events,
                    focused: true, ..Default::default() }, |ui| {
                    focus.begin(ui, None, frame < 2);
                    dismissed |= draw_odin_motion(ui, &mut focus, view, s, close, frame != 0,
                        (frame < 2).then_some([40.0, -60.0, 20.0]), None) == MotionChoice::Close;
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(dismissed, frame == 1 || frame == 3);
                let rect = ctx.read_response(close).unwrap().rect;
                assert!(view.contains_rect(rect));
                target = Some(rect.center());
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if !t.galley.elided && t.galley.text() == if frame < 2 {
                        "X +40.0     Y -60.0     Z +20.0   °/s"
                    } else { t!("No live gyro sample") })));
            }
        }
    }

    #[test]
    fn w52_odin_test_calibration_requires_a_fresh_action_at_each_boundary() {
        use crate::bigpicture::focus::{Dir, Focus};
        let close = Id::new("motion-bias-close");
        let applied = OdinBias::Applied { offset_deg_s: [0.12, -0.24, 0.33] };
        let progress = OdinBias::Sampling { collected: 7, target: 12 };
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for s in [0.85, 1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let mut motion = OdinMotion::new(4, (1, 1), |_| {});
            let mut frame = |state: OdinBias, dir: Option<Dir>, press: bool,
                             touch: Option<(Id, bool)>| {
                let mut events = Vec::new();
                if let Some((id, pressed)) = touch {
                    let pos = ctx.read_response(id).unwrap().rect.center();
                    events.push(egui::Event::PointerMoved(pos));
                    events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                        pressed, modifiers: egui::Modifiers::NONE });
                }
                motion.rates = Some([1.0; 3]);
                let stable = motion.inspect_bias(Some(state));
                assert_eq!(motion.rates.is_some(), stable);
                let mut result = MotionChoice::Stay;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), events,
                    focused: true, ..Default::default() }, |ui| {
                    focus.begin(ui, dir, press);
                    let ready = stable && !focus.moved;
                    let choice = draw_odin_motion(ui, &mut focus, view, s, close, ready,
                        motion.rates, Some(state));
                    if choice != MotionChoice::Stay { result = choice; }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let primary = ctx.read_response(close.with(bias_control(state).1)).unwrap().rect;
                let end = ctx.read_response(close).unwrap().rect;
                assert!(view.contains_rect(primary) && view.contains_rect(end) && primary.right() < end.left());
                assert!(primary.height() >= paint::MIN_HIT_TARGET_PX - 0.01);
                if matches!(state, OdinBias::Waiting | OdinBias::Moving | OdinBias::Sampling { .. }) {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if !t.galley.elided && t.galley.text() == t!("Lay the handheld flat and still. Calibration only lasts for this test."))));
                }
                if state == applied {
                    let reset = ctx.read_response(close.with("reset")).unwrap().rect;
                    assert!(primary.right() < reset.left() && reset.right() < end.left());
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if !t.galley.elided && t.galley.text().contains("X +0.12   Y -0.24   Z +0.33"))));
                }
                result
            };
            use MotionChoice::{Stay, Bias};
            assert_eq!(frame(OdinBias::Idle, None, true, None), Stay);
            assert_eq!(frame(OdinBias::Idle, Some(Dir::Left), false, None), Stay);
            assert_eq!(frame(OdinBias::Idle, None, true, None), Bias(BiasAction::Start));
            assert_eq!(frame(OdinBias::Waiting, None, true, None), Stay);
            assert_eq!(frame(OdinBias::Moving, None, true, None), Bias(BiasAction::Cancel));
            assert_eq!(frame(OdinBias::Idle, None, false, None), Stay);
            let tap = |key: &'static str, down| Some((close.with(key), down));
            assert_eq!(frame(OdinBias::Idle, None, false, tap("start", true)), Stay);
            assert_eq!(frame(OdinBias::Idle, None, false, tap("start", false)), Bias(BiasAction::Start));
            assert_eq!(frame(progress, None, false, None), Stay);
            assert_eq!(frame(progress, None, false, tap("cancel", true)), Stay);
            assert_eq!(frame(applied, None, false, tap("cancel", false)), Stay);
            assert_eq!(frame(applied, None, false, tap("again", true)), Stay);
            assert_eq!(frame(applied, None, false, tap("again", false)), Bias(BiasAction::Start));
            assert_eq!(frame(progress, None, false, None), Stay);
            assert_eq!(frame(progress, None, false, tap("cancel", true)), Stay);
            assert_eq!(frame(progress, None, false, tap("cancel", false)), Bias(BiasAction::Cancel));
            assert_eq!(frame(applied, None, true, None), Stay);
            assert_eq!(frame(applied, Some(Dir::Right), false, None), Stay);
            assert_eq!(frame(applied, None, true, None), Bias(BiasAction::Clear));
        }
    }

    #[test]
    fn w52_managed_gyro_status_never_replaces_chooser_or_creates_edit_identity() {
        use client::pads::{GyroOverview as G, OdinGyroStatus as O};
        for status in [G::SelectDevice, G::Stale] {
            assert_eq!(managed_gyro_hint(&status, || panic!("chooser owns this row")), None);
        }
        for status in [G::Missing, G::NoSensor, G::SensorOnly] {
            assert_eq!(managed_gyro_hint(&status, || None), None);
            for (state, text) in [
                (O::Waiting, t!("Odin · Waiting for motion")),
                (O::Reporting, t!("Odin motion detected · No sensor timestamp")),
                (O::Unavailable, t!("Odin · Read unavailable")),
            ] {
                assert_eq!(managed_gyro_hint(&status, || Some(state)), Some(text));
                assert_eq!(gyro_chooser_identity(&status, vec!["fixture".into()]), None);
            }
        }
    }

    #[test]
    fn w52_odin_game_motion_navigation_is_only_exact_current_managed_identity() {
        use client::pads::OdinGyroStatus as O;
        let v=Visit{owner:42,game:23,opened:7};
        let make=|v,login,instance,revision,wake,reader,admitted,status|
            odin_motion_navigation_identity(v,login,instance,revision,wake,reader,admitted,status);
        let good=make(v,(3,4),5,6,7,Some(8),true,O::Reporting).unwrap();
        assert_eq!(make(v,(3,4),5,6,7,Some(8),true,O::Waiting),Some(good));
        assert_eq!(make(v,(3,4),5,6,7,None,true,O::Reporting),None);
        assert_eq!(make(v,(3,4),5,6,7,Some(0),true,O::Reporting),None);
        assert_eq!(make(v,(3,4),5,6,7,Some(8),false,O::Reporting),None);
        assert_eq!(make(v,(3,4),5,6,7,Some(8),true,O::Unavailable),None);
        assert_eq!(make(v,(0,4),5,6,7,Some(8),true,O::Reporting),None);
        assert_eq!(make(v,(3,4),0,6,7,Some(8),true,O::Reporting),None);
        assert_eq!(make(v,(3,4),5,0,7,Some(8),true,O::Reporting),None);
        for replacement in [
            make(Visit{owner:43,..v},(3,4),5,6,7,Some(8),true,O::Reporting),
            make(Visit{game:24,..v},(3,4),5,6,7,Some(8),true,O::Reporting),
            make(Visit{opened:8,..v},(3,4),5,6,7,Some(8),true,O::Reporting),
            make(v,(4,4),5,6,7,Some(8),true,O::Reporting),
            make(v,(3,5),5,6,7,Some(8),true,O::Reporting),
            make(v,(3,4),6,6,7,Some(8),true,O::Reporting),
            make(v,(3,4),5,7,7,Some(8),true,O::Reporting),
            make(v,(3,4),5,6,8,Some(8),true,O::Reporting),
            make(v,(3,4),5,6,7,Some(9),true,O::Reporting),
        ] {
            assert!(replacement.is_some());
            assert_ne!(replacement,Some(good));
        }
    }

    #[test]
    fn w52_managed_gyro_dropdown_is_readable_and_inert_at_four_scales() {
        use crate::bigpicture::{focus::Focus, steam_ui::controller as c};
        use client::pads::{GyroOverview as G, OdinGyroStatus as O};
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1800.0));
        let opener = c::overview_gyro_id(42);
        for state in [O::Waiting, O::Reporting, O::Unavailable] {
            let label = managed_gyro_hint(&G::NoSensor, || Some(state)).unwrap();
            let mut model = c::ControllerOverviewModel {
                app_id: 42, game_title: "Fixture", steam_input_preference: c::ControllerInputPreference::Enabled,
                virtual_target_label: None, virtual_face_label: None, virtual_target_hint: None,
                device_preset_label: None, observed: None, layout_name: "Auto", can_edit: true,
                can_view: true, can_open_input: false, can_open_calibration: false, rumble_enabled: false,
                quick: Some(c::ControllerQuickSummary {
                    extended_buttons_enabled: false, rear_origin:c::RearBindingOrigin::EndpointProven,
                    rear_scope_proof:None, rear_input_missing:false, rear_bindings: ["A","B","X","Y"].map(str::to_owned),
                    r5_subcommand: None, r5_sub_proof: None, action_set_reason: None,
                    gyro_mode: t!("Gyroscope inspection only").to_owned(), gyro_note: None, gyro_proof: None, odin_test: None,
                    odin_overview:Some(c::OdinMotionOverview{status:label,reason:t!("Start this game to configure Odin gyro as mouse."),settings:None}),
                    action_sets: vec![], active_action_set: None,
                    saved_layout: None, axes: None,
                }),
            };
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let mut focus = Focus::default();
                let mut action = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                    ..Default::default() }, |ui| {
                    focus.current = Some(opener);
                    focus.begin(ui, None, true);
                    action = c::draw_controller_overview_mode(ui, &mut focus, view, 0.0, scale, &model, None).1;
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(action.is_none() && ctx.read_response(opener).is_none());
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text() == label && !t.galley.elided)), "{label} at {scale}");
            }
            if state == O::Unavailable {
                assert!(ctx.read_response(c::odin_test_id(42)).is_none());
                continue;
            }
            let old = Id::new("motion-generation-1");
            let new = Id::new("motion-generation-2");
            let mut focus = Focus::default();
            for (proof, press, expected) in [
                (old, false, None), (new, true, None), (new, false, None),
                (new, true, Some(c::ControllerOverviewAction::OpenOdinMotionTest(new))),
            ] {
                model.quick.as_mut().unwrap().odin_test = Some(proof);
                let mut action = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                    ..Default::default() }, |ui| {
                    focus.current = Some(c::odin_test_id(42));
                    focus.begin(ui, None, press);
                    let intent = c::draw_controller_overview_mode(ui, &mut focus, view, 0.0, 1.0, &model, None).1;
                    if ui.ctx().current_pass_index() == 0 { action = intent; }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(action, expected);
                assert!(ctx.read_response(opener).is_none());
            }
        }
    }

    #[test]
    fn w52_saved_gyro_view_exact_scope_explicit_inherited_and_absent(){
        let doc=LayoutDocument::parse(r#""controller_mappings" {
            "controller_type" "controller_steamdeck"
            "actions" { "A" { "title" "First" } "B" { "title" "Second" } }
            "preset" { "name" "A" "id" "0" }
            "preset" { "name" "B" "id" "1" }
        }"#).unwrap();
        let source=ResolvedGyroViewDocument::new(&doc);
        let owner=76561197960265729u64;
        let base=serde_json::json!({"scope_version":2,"owner":owner,"login_epoch":9,"account":model::account_id(owner),
            "game":42,"choice":BindingChoice::Auto,"layout_sha256":source.digest,"copy_sha256":"a".repeat(64),
            "device":{"id":"fixture","backend":"SDL3","vendor":1,"product":2,"generation":7,"epoch":"fixture","gyro_source":"sdl3:7"}});
        let mut physical=base.clone();
        physical["device"].as_object_mut().unwrap().remove("gyro_source");
        physical["set"]="A".into();physical["index"]=0.into();
        let exact=client::pads::selected_gyro_scope(&base,&source.document,&source.sets,&[physical.clone()]).unwrap();
        let default=ScopedAxisTuning::default();
        let mut cfg=GameControllerConfig::default();
        let absent=saved_gyro_projection(42,&cfg,exact.clone()).unwrap();
        assert_eq!(absent.direct,None);
        assert_eq!(absent.inherited_device,None);
        let legacy=ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,..default};
        assert!(NativeAxisGroup::set(42,&mut cfg.native_axes,&base,default,legacy));
        let inherited=saved_gyro_projection(42,&cfg,exact.clone()).unwrap();
        assert_eq!(inherited.direct,None);
        assert_eq!(inherited.inherited_device,Some(ScopedGyroMode::AsMouse));
        let local=ScopedAxisTuning{gyro_mode:ScopedGyroMode::Off,..default};
        assert!(NativeAxisGroup::set(42,&mut cfg.native_axes,&exact,default,local));
        let current=saved_gyro_projection(42,&cfg,exact.clone()).unwrap();
        assert_eq!(current.direct,Some(local));
        assert!(current.matches_preset(owner,42,&BindingChoice::Auto,&source.digest,0,"A"));
        assert!(!current.matches_preset(owner+1,42,&BindingChoice::Auto,&source.digest,0,"A"));
        assert!(!current.matches_preset(owner,43,&BindingChoice::Auto,&source.digest,0,"A"));
        assert!(!current.matches_preset(owner,42,&BindingChoice::Auto,&"f".repeat(64),0,"A"));
        assert!(!current.matches_preset(owner,42,&BindingChoice::Auto,&source.digest,1,"B"));
        for field in ["login_epoch","copy_sha256"] {
            let mut changed=base.clone();
            changed[field]=if field=="login_epoch"{10.into()}else{"b".repeat(64).into()};
            assert!(client::pads::selected_gyro_scope(&changed,&source.document,&source.sets,&[physical.clone()]).is_none());
        }
        let mut changed=base.clone();changed["device"]["generation"]=8.into();
        assert!(client::pads::selected_gyro_scope(&changed,&source.document,&source.sets,&[physical]).is_none());
        assert!(saved_gyro_projection(42,&cfg,base).is_none());
    }

    #[test]
    fn w50_gyro_overview_statuses_and_saved_view_config_are_not_guessed(){
        use client::pads::GyroOverview as G;
        assert_eq!(gyro_overview_state_label(&G::Missing,true),t!("No controllers detected"));
        assert_eq!(gyro_overview_state_label(&G::Missing,false),t!("Input unavailable"));
        assert_eq!(gyro_overview_state_label(&G::NoSensor,false),t!("No gyro sensor"));
        assert_eq!(gyro_overview_state_label(&G::SensorOnly,false),t!("Gyroscope inspection only"));
        assert_eq!(gyro_overview_state_label(&G::SelectDevice,false),t!("Select controller"));
        assert_eq!(gyro_overview_state_label(&G::Stale,false),t!("Controller selection expired"));
        let candidates=vec!["fixture-a/gen7".to_owned(),"fixture-b/gen9".to_owned()];
        let old=gyro_chooser_identity(&G::Stale,candidates.clone());
        assert!(old.is_some());
        assert_eq!(old,gyro_chooser_identity(&G::Stale,candidates.iter().rev().cloned().collect()));
        assert_ne!(old,gyro_chooser_identity(&G::Stale,vec!["fixture-a/gen8".into(),"fixture-b/gen9".into()]));
        assert!(gyro_chooser_identity(&G::Stale,vec![]).is_none());
        assert!(gyro_chooser_identity(&G::SelectDevice,candidates.clone()).is_some());
        for status in [G::Missing,G::NoSensor,G::SensorOnly] {
            assert!(gyro_chooser_identity(&status,candidates.clone()).is_none());
        }
        // Native provider owns Ready endpoint construction, duplicate/source
        // and hotplug fixtures; renderer accepts only its scoped proof.
        let mut store=GameControllerConfigStore::default();
        assert!(saved_view_config_from(&store,0).is_none());
        assert!(saved_view_config_from(&store,42).is_none());
        let mut cfg=GameControllerConfig::default();
        cfg.radial_menu.enabled=true;
        cfg.radial_menu.slots=vec!["A".into(),"B".into(),"X".into(),"Y".into()];
        cfg.touch_menu.enabled=false;
        cfg.touch_menu.slots=vec!["Y".into(),"X".into(),"B".into(),"A".into()];
        store.games.insert(42,cfg.clone());
        let observed=saved_view_config_from(&store,42).unwrap();
        assert_eq!(observed.radial_menu.enabled,cfg.radial_menu.enabled);
        assert_eq!(observed.radial_menu.slots,cfg.radial_menu.slots);
        assert_eq!(observed.touch_menu.enabled,cfg.touch_menu.enabled);
        assert_eq!(observed.touch_menu.slots,cfg.touch_menu.slots);
        assert!(saved_view_config_from(&store,43).is_none());
        assert_eq!(store.games.get(&42),Some(&cfg));
        cfg.action_set_only=true;store.games.insert(42,cfg.clone());
        assert!(saved_view_config_from(&store,42).is_none());
        cfg.action_set_only=false;cfg.radial_menu.slots.clear();store.games.insert(42,cfg);
        assert!(saved_view_config_from(&store,42).is_none());
    }

    #[test]
    fn w50_native_gyro_review_retires_stale_connection_scope_and_action_set() {
        let endpoint = ("imu-test-a", 7);
        let replacement = ("imu-test-a", 8);
        let other = ("imu-test-b", 7);
        let roster = ["pad-a", "pad-b"];
        let changed_roster = ["pad-a", "pad-c"];
        let stamp = (1, 2, 3, 4);
        let expected = (&endpoint, &roster, stamp);
        assert!(native_gyro_review_current(expected, (Some(&endpoint), Some(&roster), stamp), true));
        for observed in [None, Some(&replacement), Some(&other)] {
            assert!(!native_gyro_review_current(expected, (observed, Some(&roster), stamp), true));
        }
        assert!(!native_gyro_review_current(expected, (Some(&endpoint), None, stamp), true));
        assert!(!native_gyro_review_current(expected, (Some(&endpoint), Some(&changed_roster), stamp), true));
        for epoch in [(2, 2, 3, 4), (1, 3, 3, 4), (1, 2, 4, 4), (1, 2, 3, 5)] {
            assert!(!native_gyro_review_current(expected, (Some(&endpoint), Some(&roster), epoch), true));
        }
        assert!(!native_gyro_review_current(expected, (Some(&endpoint), Some(&roster), stamp), false));
    }

    #[test]
    fn w29_gyro_display_uses_exact_imu_scope_and_keeps_legacy_fallback(){
        let owner=76561197960265729u64;
        let make=|id:&str,generation|serde_json::json!({"scope_version":2,"game":42,"owner":owner,"login_epoch":1,
            "account":model::account_id(owner),"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),"copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3","id":id,"generation":generation,"epoch":"test","vendor":1,"product":2,"gyro_source":format!("sdl3:{generation}")}});
        let a=make("A",7);let b=make("B",8);
        let mut cfg=GameControllerConfig{gyro_behavior:GyroBehaviorMode::Off,..Default::default()};
        assert_eq!(scoped_gyro_saved(&cfg,42,None),None);
        let mut no_imu=a.clone();no_imu["device"].as_object_mut().unwrap().remove("gyro_source");
        assert_eq!(scoped_gyro_saved(&cfg,42,Some(&no_imu)),None);
        let base=ScopedAxisTuning::default();
        assert!(NativeAxisGroup::set(42,&mut cfg.native_axes,&a,base,ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsMouse,..base}));
        assert!(NativeAxisGroup::set(42,&mut cfg.native_axes,&b,base,ScopedAxisTuning{gyro_mode:ScopedGyroMode::AsRightStick,..base}));
        assert_eq!(scoped_gyro_saved(&cfg,42,Some(&a)),Some(GyroBehaviorMode::AsMouse));
        assert_eq!(scoped_gyro_saved(&cfg,42,Some(&b)),Some(GyroBehaviorMode::AsRightStick));
        assert_eq!(scoped_gyro_saved(&cfg,42,Some(&make("A",9))),Some(GyroBehaviorMode::Inherit));
        assert_eq!(cfg.gyro_behavior,GyroBehaviorMode::Off);
    }

    #[test]
    fn sparse_native_entry_preserves_inherit_and_rejects_stale_disk() {
        let tmp=tempfile::tempdir().unwrap();
        let path=tmp.path().join("bindings.json");
        let scope=serde_json::json!({"game":42,"account":7,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64)});
        let before=GameControllerConfigStore::default();let mut next=before.clone();
        let mut cfg=next.get(42);cfg.action_set_only=true;
        assert!(NativeBindingGroup::set(42,&mut cfg.native_bindings,&scope,NativeSource::LeftStickTouch,Some(NativeTarget::B)));
        assert!(next.set(42,cfg));commit_controller_config_at(&path,&before,&next).unwrap();
        let actual=read_controller_config_strict(&path).unwrap();
        assert_eq!(native_saved_target(&actual.get(42),Some(&scope),NativeSource::LeftStickTouch),Some(NativeTarget::B));
        assert!(NativeBindingGroup::readback(&path,42,&next.get(42).native_bindings));
        let doc:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(doc["games"]["42"].get("gyro_behavior").is_none());
        assert!(doc["games"]["42"].get("back_paddles").is_none());
        assert!(commit_controller_config_at(&path,&before,&before).is_err());
    }
}

#[cfg(test)]
mod ui_w14_calibration_route_tests {
    use super::*;
    use cfg_paint::ConfiguratorNavTab as Tab;

    #[test]
    fn ui_w14_gyro_calibration_back_returns_to_its_exact_editor_row() {
        let mut picker = Picker { view: View::GyroCalibration, calibration_opener: Some((Tab::Gyro, 1)),
            steam_nav_tab: Some(Tab::Joysticks), gyro_calibration_error: Some("retired".into()), ..Picker::default() };
        assert!(picker.back());
        assert!(picker.view == View::Browse);
        assert_eq!(picker.steam_nav_tab, Some(Tab::Gyro));
        assert_eq!(picker.calibration_restore, Some((Tab::Gyro, 1)));
        assert!(picker.gyro_calibration_error.is_none());
        assert!(!picker.return_to_entry);
    }
}

#[test]
fn w52_touch_sources_side_free_card_and_saved_mode_choices(){
    use cfg_paint::ConfiguratorNavTab as Tab;
    assert_eq!(native_card(Tab::Trackpads,60,false).unwrap().0,NativeSource::SinglePadClick);
    assert_eq!(native_card(Tab::Trackpads,65,true).unwrap().0,NativeSource::SinglePadRight);
    assert_eq!(native_card(Tab::Trackpads,0,false).unwrap().0,NativeSource::LeftPadClick);
    assert_eq!(native_card(Tab::Trackpads,30,false).unwrap().0,NativeSource::RightPadClick);
    assert!(native_card(Tab::Trackpads,66,false).is_none());
    assert!(!touch_mode_choices(0).contains(&NativeTouchMode::RightStick));
    assert!(touch_mode_choices(1).contains(&NativeTouchMode::RightStick));
    assert!(!touch_mode_choices(2).contains(&NativeTouchMode::RightStick));
    assert_eq!(ScopedAxisTuning::default().touch_modes,[NativeTouchMode::Inherit;3]);
}


#[cfg(test)]
#[test]
fn w52_stick_ring_dual_card_focus_return_and_scaled_long_text(){
    use cfg_paint::ConfiguratorNavTab as Tab;
    use cfg_paint::ControlVisualState as State;
    let visit=Visit{owner:7,game:42,opened:1};
    let mut ids=std::collections::HashSet::new();
    for idx in 0..6 {
        for gear in [false,true] {
            let (source,origin)=native_card(Tab::Joysticks,idx,gear).unwrap();
            assert!(ids.insert(origin.id(visit,4)));
            if idx>=4 {
                assert_eq!(source,NativeSource::RINGS[idx-4]);
                assert!(!native_touch_source_current(None,source));
                let mut p=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
                    kind:ReviewKind::Native(source,gear),origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                    expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,axis_ticket:None,native_epochs:(0,0,0),
                    virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false}),..Default::default()};
                assert!(p.back() && p.view==View::Browse);
                assert!(p.config_review.is_none());
                assert_eq!(p.config_return.unwrap().id(visit,9),origin.id(visit,9));
                assert_ne!(origin.id(visit,4),origin.id(visit,9));
            }
        }
    }
    assert_eq!(ids.len(),12);
    // The genuine card painter bounds a long translated label and command
    // separately; the clipped portion never constitutes a full hit target.
    for scale in [1.0,1.25,1.42,1.5] {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,680.0));
        let card=Rect::from_min_size(pos2(20.0,100.0),vec2(440.0*scale,64.0*scale));
        let expected=cfg_paint::BindingRowControlLayout::compute(card,scale);
        let caption="Outer ring command";
        let command="MMMMMMMMMMMMMMMMMMMM";
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let actual=cfg_paint::paint_binding_row_card_icon(ui.painter(),card,scale,true,None,
                paint::GlyphFamily::Xbox,caption,command,false,State::Focused,State::Normal);
            assert_eq!(actual,expected);
            assert!(card.contains_rect(actual.primary_btn) && card.contains_rect(actual.gear_btn));
            assert!(!actual.primary_btn.intersect(actual.gear_btn).is_positive());
            let clip=Rect::from_min_max(card.min,pos2(card.right(),actual.primary_btn.center().y));
            assert!(!editor_control_fully_visible(actual.primary_btn,clip,actual.primary_btn.intersect(clip)));
            assert!(editor_control_fully_visible(actual.primary_btn,card,actual.primary_btn));
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
        let text_clip=|label:&str|out.shapes.iter().find_map(|shape|match &shape.shape{
            egui::Shape::Text(t) if t.galley.job.text==label=>Some(shape.clip_rect),
            _=>None,
        }).expect("ring row text paint");
        assert!(text_clip(caption).right()<=expected.primary_btn.left());
        assert!(expected.primary_btn.contains_rect(text_clip(command)));
    }
}

#[cfg(test)]
mod m29e_command_recall_tests {
    use super::*;
    use cfg_paint::ConfiguratorNavTab as Tab;
    use client::pads::{NativeActivator, NativeCommand};

    #[test]
    fn m29e_command_draft_prepaint_back_guard_and_device_retire_close_cleanly() {
        let visit = Visit { owner: 7, game: 42, opened: 1 };
        let (source, origin) = native_card(Tab::Triggers, 2, true).unwrap();
        let mut draft = command_editor::Draft::new(Some(NativeTarget::X), None).unwrap();
        // Edit draft so Page::List becomes dirty (triggers Discard guard on Back).
        assert_eq!(draft.choose(command_editor::Row::AddMain), command_editor::Decision::Continue);
        assert_eq!(draft.choose(command_editor::Row::ChooseTarget(NativeTarget::Y)), command_editor::Decision::Continue);
        assert!(draft.back()); // Page::Main(2) -> Page::List
        assert!(draft.changed());
        assert!(draft.awaiting_paint());

        let make_review = || ConfigReview {
            kind: ReviewKind::Native(source, true), origin, scope: visit, saved: BindingChoice::Auto,
            revision: 0, expected: Default::default(), devices: vec![], document: None, sets: None,
            native_scope: None, endpoint: None, axis_ticket: None, native_epochs: (0, 0, 0),
            virtual_pref: None, deadzone: DeadzoneReadback::Unavailable, trigger_committed: false,
        };
        let mut picker = Picker {
            view: View::ConfigChoice,
            config_review: Some(make_review()),
            command_draft: Some(draft),
            ..Default::default()
        };
        // Pre-paint hardware Back cannot skip directly into Discard before Page::List paints once.
        let before_rev = picker.command_draft.as_ref().unwrap().revision();
        assert!(picker.back());
        assert!(picker.view == View::ConfigChoice);
        assert_eq!(picker.command_draft.as_ref().unwrap().revision(), before_rev);

        // Once painted, Back opens Page::Discard instead of silently dropping edits.
        let d = picker.command_draft.as_mut().unwrap();
        assert!(!d.allow_pass(true, true, command_editor::InputPass::Live));
        assert!(!d.awaiting_paint());
        assert!(picker.back());
        assert!(picker.view == View::ConfigChoice);
        assert_eq!(picker.command_draft.as_ref().unwrap().options().0, t!("Discard unsaved changes?"));
        // Duplicate Back before Page::Discard paints is consumed.
        let discard_rev = picker.command_draft.as_ref().unwrap().revision();
        assert!(picker.back());
        assert_eq!(picker.command_draft.as_ref().unwrap().revision(), discard_rev);

        // Device/roster retirement must immediately close ConfigChoice and drop the draft,
        // never opening or stepping back inside Discard and never retaining stale return targets.
        picker.retire_device_inputs();
        assert!(picker.view == View::Browse);
        assert!(picker.command_draft.is_none());
        assert!(picker.config_review.is_none());
        assert!(picker.config_return.is_none());
        assert!(picker.native_command_return.is_none());

        // Same forced retirement when nested deep inside a subcommand editor page.
        let saved = NativeCommandProgram {
            commands: vec![NativeCommand {
                id: 5, target: NativeTarget::A, activator: NativeActivator::Press,
                subcommands: vec![NativeTarget::B],
            }],
        };
        let mut nested = command_editor::Draft::new(None, Some(&saved)).unwrap();
        assert_eq!(nested.choose(command_editor::Row::Main(5)), command_editor::Decision::Continue);
        assert_eq!(nested.choose(command_editor::Row::OpenSub(5, 0)), command_editor::Decision::Continue);
        let mut picker = Picker {
            view: View::ConfigChoice,
            config_review: Some(make_review()),
            command_draft: Some(nested),
            ..Default::default()
        };
        picker.retire_device_inputs();
        assert!(picker.view == View::Browse);
        assert!(picker.command_draft.is_none());
        assert!(picker.config_review.is_none());
        assert!(picker.native_command_return.is_none());
    }

    #[test]
    fn m29e_key_draft_cancels_on_action_set_or_target_switch_and_view_leave() {
        let mut cfg_walk = GameControllerConfig::default();
        cfg_walk.active_action_set = 0;
        cfg_walk.action_set_scope = Some(serde_json::json!({"set": "Walk", "index": 0}));
        let mut cfg_drive = cfg_walk.clone();
        cfg_drive.active_action_set = 1;
        cfg_drive.action_set_scope = Some(serde_json::json!({"set": "Drive", "index": 1}));

        let base = LayoutDocument::automatic();
        let mut edited = base.clone();
        edited.set_binding(client::Control::A, &client::Output::Pad(client::Control::X));
        let mut picker = Picker {
            view: View::KeyBinding(client::Control::A, false),
            key_base: Some(base.clone()),
            key_draft: Some(edited.clone()),
            key_action_set: Some(Picker::key_scope_snapshot(&cfg_walk)),
            key_endpoint: Some(None),
            ..Default::default()
        };
        assert!(picker.key_scope_matches(&cfg_walk, None));
        assert!(!picker.key_scope_matches(&cfg_drive, None));
        // Switching action set cancels the stale key draft without leaving key_return.
        picker.cancel_stale_key_draft();
        assert!(picker.view == View::Browse);
        assert!(picker.key_base.is_none() && picker.key_draft.is_none());
        assert!(picker.key_action_set.is_none() && picker.key_endpoint.is_none());
        assert!(picker.key_return.is_none());

        // Switching away from View::KeyBinding clears draft state automatically.
        let mut picker = Picker {
            view: View::KeyBinding(client::Control::LB, true),
            key_base: Some(base.clone()),
            key_draft: Some(edited.clone()),
            key_action_set: Some(Picker::key_scope_snapshot(&cfg_walk)),
            key_endpoint: Some(None),
            key_failed: true,
            ..Default::default()
        };
        picker.switch(View::Browse);
        assert!(picker.key_base.is_none() && picker.key_draft.is_none());
        assert!(picker.key_action_set.is_none() && picker.key_endpoint.is_none());
        assert!(!picker.key_failed);

        // Device/target retirement closes View::KeyBinding and drops draft and return anchor.
        let mut picker = Picker {
            view: View::KeyBinding(client::Control::Up, false),
            key_base: Some(base),
            key_draft: Some(edited),
            key_action_set: Some(Picker::key_scope_snapshot(&cfg_walk)),
            key_endpoint: Some(None),
            key_return: Some((client::Control::Up, false)),
            ..Default::default()
        };
        picker.retire_device_inputs();
        assert!(picker.view == View::Browse);
        assert!(picker.key_base.is_none() && picker.key_draft.is_none());
        assert!(picker.key_action_set.is_none() && picker.key_endpoint.is_none());
        assert!(picker.key_return.is_none());

        // Entering ConfigChoice (e.g. ActionSet switch) drops stale key_return.
        picker.key_return = Some((client::Control::A, false));
        picker.switch(View::ConfigChoice);
        assert!(picker.key_return.is_none());
    }

    #[test]
    fn m29e_r5_subcommand_editor_restores_exact_gap9_and_list_row_even_from_timeline() {
        let mut picker = Picker::default();
        picker.switch(View::R5(R5Page::Menu));
        assert_eq!(picker.gap9_menu_row, 0);
        // Simulate opening Timing (row 6), jumping directly to Sub via gap11::Action::Open(Sub),
        // then pressing Back: both gap9_menu_row and rear_menu_return must land on Sub (row 5).
        picker.gap9_menu_row = 6;
        picker.switch(View::R5(R5Page::Timing));
        picker.switch(View::R5(R5Page::Sub));
        assert!(picker.back() && picker.view == View::R5(R5Page::Menu));
        assert!(picker.rear_menu_return == Some(R5Page::Sub));
        assert_eq!(picker.gap9_menu_row, 5);
        let rows = rear_rows(RearKey::R5, R5Page::Menu, R5Program::default());
        let list_idx = rear_menu_return_row(&rows, picker.rear_menu_return.unwrap()).unwrap();
        assert!(matches!(rows[list_idx].2, R5Edit::Open(R5Page::Sub)));

        // Every R5 child page maps back to its exact gap9 slot.
        for (child, expected_slot) in [
            (R5Page::Trigger, 0usize),
            (R5Page::Main, 1),
            (R5Page::Sub, 5),
            (R5Page::Timing, 6),
        ] {
            picker.switch(View::R5(child));
            assert!(picker.back() && picker.view == View::R5(R5Page::Menu));
            assert!(picker.rear_menu_return == Some(child));
            assert_eq!(picker.gap9_menu_row, expected_slot);
        }
    }
}

#[cfg(test)]
#[test]
fn m29ye_trigger_digital_cards_and_open_draft_require_current_physical_side() {
    for src in [NativeSource::RtFull,NativeSource::RtSoft] {
        assert!(digital_source_current(src,Some([false,true])));
        assert!(!digital_source_current(src,Some([true,false])));
        assert!(!digital_source_current(src,None));
    }
    for src in [NativeSource::LtFull,NativeSource::LtSoft] {
        assert!(digital_source_current(src,Some([true,false])));
        assert!(!digital_source_current(src,Some([false,true])));
    }
    // Keep the same endpoint/document and lose only RT between activation and publish.
    // This exercises the same staged write guard used by direct bindings and commands.
    let temp=tempfile::tempdir().unwrap();
    let path=temp.path().join("synthetic-trigger-command.json");
    let identity=serde_json::json!({"game":42,"account":7,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64)});
    let empty=GameControllerConfigStore::default();
    let propose=|base:&GameControllerConfigStore,source,target|{
        let mut cfg=base.get(42);cfg.action_set_only=true;
        assert!(NativeBindingGroup::set(42,&mut cfg.native_bindings,&identity,source,target));
        let mut next=base.clone();assert!(next.set(42,cfg));next
    };
    let before=propose(&empty,NativeSource::RtFull,Some(NativeTarget::B));
    commit_controller_config_at(&path,&empty,&before).unwrap();
    let bytes=std::fs::read(&path).unwrap();
    let clear_rt=propose(&before,NativeSource::RtFull,None);
    let before_stage=std::cell::Cell::new(true);
    assert!(commit_controller_config_guarded_at(&path,&before,&clear_rt,||
        digital_source_current(NativeSource::RtFull,Some([true,before_stage.replace(false)]))).is_err());
    assert_eq!(std::fs::read(&path).unwrap(),bytes);
    let left=propose(&before,NativeSource::LtSoft,Some(NativeTarget::B));
    commit_controller_config_guarded_at(&path,&before,&left,||
        digital_source_current(NativeSource::LtSoft,Some([true,false]))).unwrap();
    let cfg=read_controller_config_strict(&path).unwrap().get(42);
    assert_eq!(native_saved_target(&cfg,Some(&identity),NativeSource::RtFull),Some(NativeTarget::B));
    assert_eq!(native_saved_target(&cfg,Some(&identity),NativeSource::LtSoft),Some(NativeTarget::B));
}

#[cfg(test)]
#[test]
fn m29ye_trigger_curve_override_roundtrip_preserves_unrelated_inheritance(){
    use TriggerCurvePreset::*;
    for mode in 0..3{
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("synthetic-trigger-curve.json");
        let app=42;
        let mut original=GameControllerConfigStore::default();
        if mode!=0 {
            let mut c=GameControllerConfig::default();
            c.action_set_only=mode==1;
            c.active_action_set=2;
            if mode==2{c.trigger_curve=Relaxed;c.stick_deadzone_pct=25;}
            original.set(app,c);
        }
        save_controller_config_to_path(&path,&original).unwrap();
        let before=std::fs::read(&path).unwrap();
        let shown=shown_curve(original.games.get(&app));
        assert_eq!(shown,if mode==2{Relaxed}else{Inherit});
        let proposed=curve_edit(&original,app,&original.get(app),shown,Linear).unwrap();
        // Creating or cancelling a proposal performs no persistence.
        assert_eq!(std::fs::read(&path).unwrap(),before);
        commit_controller_config_at(&path,&original,&proposed).unwrap();
        let explicit=read_controller_config_strict(&path).unwrap();
        assert_eq!(shown_curve(explicit.games.get(&app)),Linear);
        assert!(curve_edit(&explicit,app,&original.get(app),shown,Aggressive).is_none());
        let aggressive=curve_edit(&explicit,app,&explicit.get(app),Linear,Aggressive).unwrap();
        commit_controller_config_at(&path,&explicit,&aggressive).unwrap();
        let bytes:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let e=&bytes["games"]["42"];
        assert_eq!(e["trigger_curve_override"],"aggressive");
        if mode!=2 {
            assert_eq!(e["action_set_only"],true);
            assert!(e.get("stick_deadzone_pct").is_none()&&e.get("trigger_curve").is_none());
        }else{
            assert_eq!(e["stick_deadzone_pct"],25);assert_eq!(e["trigger_curve"],"relaxed");
        }
        let inherited=curve_edit(&aggressive,app,&aggressive.get(app),Aggressive,Inherit).unwrap();
        commit_controller_config_at(&path,&aggressive,&inherited).unwrap();
        let final_store=read_controller_config_strict(&path).unwrap();
        assert_eq!(shown_curve(final_store.games.get(&app)),Inherit);
        assert_eq!(final_store.get(app).active_action_set,original.get(app).active_action_set);
        assert_eq!(final_store.get(app).stick_deadzone_pct,original.get(app).stick_deadzone_pct);
    }
}

#[cfg(test)]
#[test]
fn w53_per_set_preview_legacy_modes_layer_inheritance_locales_and_scales() {
    use cfg_paint::{
        ConfiguratorIcon as Icon, SummaryCalloutGroup as Group, SummaryDeviceKind as Device,
        SummaryFlow,
    };
    use client::{Control as C, Output};

    let vdf = r##""controller_mappings"
{
	"version"		"3"
	"controller_type"		"controller_neptune"
	"actions" { "InGame" { "title" "In-Game" } "Menu" { "title" "Menu" } }
	"group" { "id" "0" "mode" "four_buttons" "inputs" {
		"button_a" { "activators" { "Full_Press" { "bindings" { "binding" "pad A, , " } } } }
		"button_b" { "activators" { "Full_Press" { "bindings" { "binding" "unassigned, , " } } } }
		"button_x" { "activators" { "Full_Press" { "bindings" { "binding" "key_press KEY_SPACE, , " } } } }
	} }
	"group" { "id" "1" "mode" "joystick_move" }
	"group" { "id" "2" "mode" "relative_mouse" }
	"group" { "id" "3" "mode" "mouse_joystick" }
	"group" { "id" "4" "mode" "joystick_move" "settings" { "output_joystick" "1" } }
	"group" { "id" "5" "mode" "absolute_mouse" "inputs" {
		"click" { "activators" { "Full_Press" { "bindings" { "binding" "mouse_button LEFT, , " } } } }
	} }
	"group" { "id" "6" "mode" "joystick_move" "gameactions" { "Menu" "Move" } }
	"group" { "id" "7" "mode" "absolute_mouse" "gameactions" { "Menu" "Cursor" } }
	"preset" { "id" "0" "name" "InGame" "group_source_bindings" {
		"0" "button_diamond active"
		"1" "left_joystick active"
		"2" "right_joystick active"
		"3" "gyro active"
		"4" "left_trackpad active"
		"5" "right_trackpad active"
	} }
	"preset" { "id" "1" "name" "Menu" "group_source_bindings" {
		"6" "left_joystick active"
		"4" "right_joystick active"
		"7" "right_trackpad active"
	} }
}"##;
    let mut doc = LayoutDocument::parse(vdf).unwrap();
    let layer_key = doc.add_authored_layer("InGame", "Aim Layer").unwrap();
    doc.set_authored_ordinary_binding("InGame", Some(&layer_key), C::A, Some(&Output::Unassigned)).unwrap();
    doc.set_authored_ordinary_binding("InGame", Some(&layer_key), C::LB, Some(&Output::Pad(C::RB))).unwrap();
    let preview = Preview::new(doc);
    assert_eq!(preview.action_sets.len(), 3);

    let locales = [
        (i18n::Lang::English, "Unbound"),
        (i18n::Lang::SimplifiedChinese, "未绑定"),
        (i18n::Lang::French, "Non attribué"),
        (i18n::Lang::Russian, "Не назначено"),
        (i18n::Lang::Spanish, "Sin asignar"),
    ];

    for (lang, expected_unbound) in locales {
        crate::builtin::with_language(lang, || {
            assert_eq!(t!("Unbound"), expected_unbound);

            // summary_set = 0 (Default preset)
            assert_eq!(summary_control(Some(&preview), None, C::LeftStick), "Left stick");
            assert_eq!(summary_control(Some(&preview), None, C::RightStick), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), None, C::Gyro), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), None, C::A), "A");
            assert_eq!(summary_control(Some(&preview), None, C::B), expected_unbound);
            assert_eq!(summary_control(Some(&preview), None, C::X), "Key: Space");

            // summary_set = 1 (InGame legacy set)
            let s1 = &preview.action_sets[0];
            assert_eq!(summary_control(Some(&preview), Some(s1), C::LeftStick), "Pad: Left stick");
            assert_eq!(summary_control(Some(&preview), Some(s1), C::RightStick), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), Some(s1), C::Gyro), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), Some(s1), C::A), "Pad: A");
            assert_eq!(summary_control(Some(&preview), Some(s1), C::B), expected_unbound);
            assert_eq!(summary_control(Some(&preview), Some(s1), C::X), "Key: Space");
            let (lp1, _) = summary_trackpad(effective_trackpad_set(Some(&preview), Some(s1), true), true);
            let (rp1, rp1_rows) = summary_trackpad(effective_trackpad_set(Some(&preview), Some(s1), false), false);
            assert!(lp1.contains("Pad: Right stick"));
            assert!(rp1.contains("Relative Mouse"));
            assert_eq!(rp1_rows.len(), 1);
            assert_eq!(rp1_rows[0].0, "Mouse: Left");

            // summary_set = 2 (Menu set with native gameactions + legacy right stick)
            let s2 = &preview.action_sets[1];
            assert_eq!(summary_control(Some(&preview), Some(s2), C::LeftStick), "Move");
            assert_eq!(summary_control(Some(&preview), Some(s2), C::RightStick), "Pad: Right stick");
            let (rp2, _) = summary_trackpad(effective_trackpad_set(Some(&preview), Some(s2), false), false);
            assert!(rp2.contains("Cursor"));

            // summary_set = 3 (Aim Layer inheriting parent InGame + local overrides)
            let s3 = &preview.action_sets[2];
            assert!(s3.is_layer);
            assert_eq!(summary_control(Some(&preview), Some(s3), C::A), expected_unbound);
            assert_eq!(summary_control(Some(&preview), Some(s3), C::LB), "Pad: RB");
            assert_eq!(summary_control(Some(&preview), Some(s3), C::LeftStick), "Left stick");
            assert_eq!(summary_control(Some(&preview), Some(s3), C::RightStick), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), Some(s3), C::Gyro), "Relative Mouse");
            assert_eq!(summary_control(Some(&preview), Some(s3), C::B), expected_unbound);
            assert_eq!(summary_control(Some(&preview), Some(s3), C::X), "Key: Space");
            let (lp3, _) = summary_trackpad(effective_trackpad_set(Some(&preview), Some(s3), true), true);
            let (rp3, rp3_rows) = summary_trackpad(effective_trackpad_set(Some(&preview), Some(s3), false), false);
            assert!(lp3.contains("Pad: Right stick"));
            assert!(rp3.contains("Relative Mouse"));
            assert_eq!(rp3_rows.len(), 1);
            assert_eq!(rp3_rows[0].0, "Mouse: Left");

            // Synthetic headless summary render across 100% / 125% / 150% and summary_set = 0/1/2/3.
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
            for scale in [1.0_f32, 1.25, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                for summary_set in [0usize, 1, 2, 3] {
                    let set = summary_set.checked_sub(1).and_then(|i| preview.action_sets.get(i));
                    let set_legacy = set.and_then(|s| summary_legacy_for_set(&preview, s));
                    let label = |c| summary_control_with_legacy(Some(&preview), set, set_legacy.as_ref(), c);
                    let left = vec![(label(C::LB), Icon::Glyph(SteamGlyph::Lb), None, false)];
                    let right = vec![(label(C::RB), Icon::Glyph(SteamGlyph::Rb), None, false)];
                    let face = vec![
                        (label(C::A), Icon::Glyph(SteamGlyph::FaceConfirm), None, false),
                        (label(C::B), Icon::Glyph(SteamGlyph::FaceBack), None, false),
                        (label(C::X), Icon::Glyph(SteamGlyph::FaceX), None, false),
                        (label(C::Y), Icon::Glyph(SteamGlyph::FaceY), None, false),
                    ];
                    let lmode = label(C::LeftStick);
                    let rmode = label(C::RightStick);
                    let gmode = label(C::Gyro);
                    let left_rows = summary_rows(&left);
                    let right_rows = summary_rows(&right);
                    let face_rows = summary_rows(&face);
                    let bottom_cols = vec![
                        Group { heading: t!("Left Stick"), mode_label: Some(&lmode), rows: &[] },
                        Group { heading: t!("Gyro"), mode_label: Some(&gmode), rows: &[] },
                        Group { heading: t!("Right Stick"), mode_label: Some(&rmode), rows: &[] },
                        Group { heading: t!("Buttons"), mode_label: None, rows: &face_rows },
                    ];
                    let (lp, lp_data) = summary_trackpad(effective_trackpad_set(Some(&preview), set, true), true);
                    let (rp, rp_data) = summary_trackpad(effective_trackpad_set(Some(&preview), set, false), false);
                    let lpad_rows = summary_rows(&lp_data);
                    let rpad_rows = summary_rows(&rp_data);
                    let trackpads = Some([
                        Group { heading: t!("Left Trackpad"), mode_label: (!lp.is_empty()).then_some(lp.as_str()), rows: &lpad_rows },
                        Group { heading: t!("Right Trackpad"), mode_label: (!rp.is_empty()).then_some(rp.as_str()), rows: &rpad_rows },
                    ]);

                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            let layout = cfg_paint::paint_summary_flow(
                                ui.painter(),
                                screen,
                                scale,
                                Device::SteamDeck,
                                Some("Per-Set Preview"),
                                paint::GlyphFamily::SteamDeck,
                                &left_rows,
                                &right_rows,
                                &bottom_cols,
                                Some(SummaryFlow { clip: screen, right_header_space: 40.0 * scale, trackpads }),
                            );
                            assert!(layout.content_bottom > screen.top());
                        },
                    );
                    textures.finish(&mut out);

                    let texts: Vec<&str> = out.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                        _ => None,
                    }).collect();
                    assert!(!texts.iter().any(|txt| txt.contains("Unassigned")), "raw Unassigned leaked: {texts:?}");
                    match summary_set {
                        0 => {
                            assert!(texts.iter().any(|txt| txt.contains(expected_unbound)));
                            assert!(texts.iter().any(|txt| txt.contains("Key: Space")));
                            assert!(texts.iter().any(|txt| txt.contains("Relative Mouse")));
                        }
                        1 => {
                            assert!(texts.iter().any(|txt| txt.contains(expected_unbound)));
                            assert!(texts.iter().any(|txt| txt.contains("Pad: Left stick")));
                            assert!(texts.iter().any(|txt| txt.contains("Relative Mouse")));
                            assert!(texts.iter().any(|txt| txt.contains("Mouse: Left")));
                        }
                        2 => {
                            assert!(texts.iter().any(|txt| txt.contains("Move")));
                            assert!(texts.iter().any(|txt| txt.contains("Cursor")));
                            assert!(texts.iter().any(|txt| txt.contains("Pad: Right stick")));
                        }
                        3 => {
                            assert!(texts.iter().any(|txt| txt.contains(expected_unbound)));
                            assert!(texts.iter().any(|txt| txt.contains("Pad: RB")));
                            assert!(texts.iter().any(|txt| txt.contains("Key: Space")));
                            assert!(texts.iter().any(|txt| txt.contains("Left stick")));
                            assert!(texts.iter().any(|txt| txt.contains("Relative Mouse")));
                            assert!(texts.iter().any(|txt| txt.contains("Mouse: Left")));
                        }
                        _ => unreachable!(),
                    }
                }
            }
        });
    }
}
