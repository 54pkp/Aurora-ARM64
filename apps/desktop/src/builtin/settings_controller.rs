//! Settings → Controller: detected controllers, live input tester,
//! calibration & deadzones, global Steam Input family toggles, and per-game
//! Steam Input bindings inspector/selector.

use super::settings::switch;
use client::{
    BindingChoice, BindingOrigin, BuiltInTemplate, Command, CommunityCursor, CommunityLayout, ConnectionKind, Control,
    ControllerFamily, ControllerSettings, DetectedController, FamilyToggles, InputConfigReport, LayoutDocument,
    LayoutRequest, Output, PadCalibration, SteamInputDecision, TemplateChoice,
};
use egui::{Align, Align2, CornerRadius, Layout, Margin, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use extensions::{Action, Ctx};
use i18n::t;
use model::AppId;
use std::path::PathBuf;
use std::time::Duration;
use ui::{Theme, icons, widgets as w};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum BindingsTab {
    #[default]
    Configuration,
    Community,
    Editor,
}

#[derive(Default)]
struct ControllerSelection {
    id: Option<String>,
    explicit: bool,
    disconnected: bool,
}

impl ControllerSelection {
    fn unique<'a>(id: &str, ids: impl Iterator<Item = &'a str>) -> bool {
        let trimmed = id.trim();
        !trimmed.is_empty() && ids.filter(|entry| entry.trim() == trimmed).take(2).count() == 1
    }

    fn pick(&mut self, id: &str) {
        self.id = Some(id.to_owned());
        self.explicit = true;
        self.disconnected = false;
    }

    fn refresh<'a>(&mut self, ids: impl Iterator<Item = &'a str> + Clone) {
        if let Some(current) = self.id.as_deref()
            && Self::unique(current, ids.clone())
        {
            self.disconnected = false;
            return;
        }
        // Initially show the first pad. After a deliberate selection, losing
        // the connection must not turn another controller into the test target.
        if self.explicit {
            if self.id.take().is_some() {
                self.disconnected = true;
            }
        } else {
            self.disconnected = false;
            self.id = ids.clone().next().filter(|id| Self::unique(id, ids)).map(str::to_owned);
        }
    }
}

/// Per-game Steam Input override matching `client::app_controller` (`0` default,
/// `1` force enable, `2` force disable to hand raw controller input to the game).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SteamInputOverride {
    #[default]
    Default,
    Enable,
    Disable,
}

impl SteamInputOverride {
    const ALL: [Self; 3] = [Self::Default, Self::Enable, Self::Disable];

    const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Enable,
            2 => Self::Disable,
            _ => Self::Default,
        }
    }

    const fn to_raw(self) -> u8 {
        match self {
            Self::Default => 0,
            Self::Enable => 1,
            Self::Disable => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Default => t!("Use the default settings"),
            Self::Enable => t!("Enable Steam Input"),
            Self::Disable => t!("Disable Steam Input"),
        }
    }
}

fn resolve_game_steam_input(
    override_mode: SteamInputOverride,
    families: &FamilyToggles,
) -> SteamInputDecision {
    client::resolve_steam_input(override_mode.to_raw(), families)
}

fn game_steam_input_status(
    override_mode: SteamInputOverride,
    families: &FamilyToggles,
) -> String {
    let decision = resolve_game_steam_input(override_mode, families);
    if !decision.enabled && override_mode == SteamInputOverride::Disable {
        t!("Aurora Steam Input and non-Xbox controller bridging are disabled for this game.").to_string()
    } else if !decision.enabled {
        t!("All controller families are currently turned off in global Controller settings.").to_string()
    } else {
        let mut active = Vec::new();
        if families.xbox {
            active.push(t!("Xbox"));
        }
        if families.playstation {
            active.push(t!("PlayStation"));
        }
        if families.switch_pro {
            active.push(t!("Switch Pro"));
        }
        if families.generic {
            active.push(t!("Generic"));
        }
        t!("Enabled for: {list}", list = active.join(", "))
    }
}

const BTN_A: u16 = 0x1000;
const BTN_B: u16 = 0x2000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaceAction { Confirm, Cancel, WestAction, NorthAction }

impl FaceAction {
    const fn glyph(self) -> &'static str {
        match self { Self::Confirm => "A", Self::Cancel => "B", Self::WestAction => "X", Self::NorthAction => "Y" }
    }

    const fn calibrated_bit(self) -> u16 {
        match self { Self::Confirm => BTN_A, Self::Cancel => BTN_B, Self::WestAction => BTN_X, Self::NorthAction => BTN_Y }
    }
}

/// The same four actions drive calibrated input, physical glyphs and their hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FaceLayout { nintendo: bool }

impl FaceLayout {
    const fn for_nintendo(nintendo: bool) -> Self { Self { nintendo } }

    const fn action_at(self, bit: u16) -> Option<FaceAction> {
        use FaceAction::*;
        match (self.nintendo, bit) {
            (false, BTN_A) | (true, BTN_B) => Some(Confirm),
            (false, BTN_B) | (true, BTN_A) => Some(Cancel),
            (false, BTN_X) | (true, BTN_Y) => Some(WestAction),
            (false, BTN_Y) | (true, BTN_X) => Some(NorthAction),
            _ => None,
        }
    }

    fn resolve_raw_button(self, raw_bit: u16) -> Option<(FaceAction, &'static str)> {
        self.action_at(raw_bit).map(|action| (action, action.glyph()))
    }

    fn diamond_state(
        self, calibrated_buttons: u16,
    ) -> ((&'static str, bool), (&'static str, bool), (&'static str, bool), (&'static str, bool)) {
        let cell = |bit| {
            let (action, glyph) = self.resolve_raw_button(bit).expect("known physical face bit");
            (glyph, calibrated_buttons & action.calibrated_bit() != 0)
        };
        (cell(BTN_A), cell(BTN_B), cell(BTN_X), cell(BTN_Y))
    }

    const fn confirm_hint(self) -> (&'static str, &'static str) {
        (FaceAction::Confirm.glyph(), if self.nintendo { "east" } else { "south" })
    }

    const fn cancel_hint(self) -> (&'static str, &'static str) {
        (FaceAction::Cancel.glyph(), if self.nintendo { "south" } else { "east" })
    }
}

fn is_sysfs_backend(backend: &str) -> bool {
    backend.trim().eq_ignore_ascii_case("sysfs")
}

fn is_xbox360_virtual_pad(c: &DetectedController) -> bool {
    if c.vendor_id == 0x045e && c.product_id == 0x028e {
        return true;
    }
    if c.vendor_id == 0 && c.product_id == 0 {
        let lower = c.name.to_ascii_lowercase();
        return lower.contains("xbox 360") || lower.contains("x-box 360") || lower.contains("xb360");
    }
    false
}

/// Honest read-only motion sensor capability of the currently active controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GyroAvailability {
    Available,
    UnavailableXbox360Virtual,
    UnavailableHardware,
    NoActiveController,
}

impl GyroAvailability {
    fn from_controller(active: Option<&DetectedController>) -> Self {
        let Some(pad) = active else {
            return Self::NoActiveController;
        };
        if is_sysfs_backend(pad.backend) {
            return Self::UnavailableHardware;
        }
        if pad.has_gyro {
            Self::Available
        } else if is_xbox360_virtual_pad(pad) {
            Self::UnavailableXbox360Virtual
        } else {
            Self::UnavailableHardware
        }
    }

    const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    fn unavailable_note(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::UnavailableXbox360Virtual => Some(t!("Virtual target (Xbox 360) has no motion sensor")),
            Self::UnavailableHardware => Some(t!("Hardware motion sensor unavailable")),
            Self::NoActiveController => Some(t!("Motion sensors (gyro / accelerometer): not available on this controller.")),
        }
    }
}

fn is_addressable_controller(controllers: &[DetectedController], target: &DetectedController) -> bool {
    let id = target.id.trim();
    !is_sysfs_backend(target.backend)
        && !target.backend.trim().is_empty()
        && !id.is_empty()
        && controllers
            .iter()
            .filter(|other| !is_sysfs_backend(other.backend) && other.id.trim() == id)
            .take(2)
            .count()
            == 1
}

fn selected_controller<'a>(
    selection: &ControllerSelection,
    controllers: &'a [DetectedController],
) -> Option<(usize, &'a DetectedController)> {
    let id = selection.id.as_deref()?.trim();
    if id.is_empty() {
        return None;
    }
    let mut matches = controllers.iter().enumerate().filter(|(_, c)| c.id.trim() == id);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn resolve_rumble_target<'a>(
    selection: &ControllerSelection,
    controllers: &'a [DetectedController],
    rumble_enabled: bool,
) -> Option<&'a str> {
    if !rumble_enabled {
        return None;
    }
    let (_, pad) = selected_controller(selection, controllers)?;
    (pad.has_rumble && is_addressable_controller(controllers, pad)).then_some(pad.id.as_str())
}

fn sanitize_calibration(cal: PadCalibration) -> PadCalibration {
    cal.clamped()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ClassicCalibrationTarget {
    Global,
    Device { id: String, key: String, generation: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ClassicCalibrationScope {
    owner: model::SteamId,
    epoch: u64,
    wake: u64,
    target: ClassicCalibrationTarget,
}

fn classic_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    { crate::odin_resume::recovery::global_wake_epoch() }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    { 0 }
}

fn classic_device_target(
    pad: &DetectedController, pads: &[DetectedController],
    generation: impl FnOnce(&str) -> Option<u32>,
) -> Option<ClassicCalibrationTarget> {
    let key = client::pads::device_calibration_key(pad.vendor_id, pad.product_id, &pad.name);
    if key.is_empty() || pad.id.is_empty()
        || !matches!(pad.backend, "SDL3" | "XInput" | "evdev" | "js")
        || pads.iter().filter(|p| p.id.trim() == pad.id.trim()).count() != 1
        || pads.iter().filter(|p|
            client::pads::device_calibration_key(p.vendor_id, p.product_id, &p.name) == key).count() != 1
    { return None; }
    Some(ClassicCalibrationTarget::Device {
        id: pad.id.clone(), key, generation: generation(&pad.id).filter(|&g| g != 0)?,
    })
}

fn classic_scope(state: &client::State, target: ClassicCalibrationTarget) -> Option<ClassicCalibrationScope> {
    let owner = crate::offline_ui::session_owner(state)?;
    (state.launch_epoch != 0).then_some(ClassicCalibrationScope {
        owner, epoch: state.launch_epoch, wake: classic_wake_epoch(), target,
    })
}

fn classic_scope_current(state: &client::State, selection: &ControllerSelection, scope: &ClassicCalibrationScope) -> bool {
    let live_target = match &scope.target {
        ClassicCalibrationTarget::Global => ClassicCalibrationTarget::Global,
        ClassicCalibrationTarget::Device { id, .. } => {
            if selection.id.as_deref() != Some(id.as_str()) { return false; }
            let live = client::poll_controllers();
            let Some((_, pad)) = selected_controller(selection, &live.controllers) else { return false; };
            let Some(target) = classic_device_target(pad, &live.controllers,
                client::ActionSetSummary::input_action_device_generation) else { return false; };
            target
        }
    };
    classic_scope(state, live_target).as_ref() == Some(scope)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ClassicCalibrationValues {
    global: PadCalibration,
    device: Option<PadCalibration>,
}
impl ClassicCalibrationValues {
    fn read(cfg: &ControllerSettings, target: &ClassicCalibrationTarget) -> Self {
        Self { global: cfg.calibration, device: match target {
            ClassicCalibrationTarget::Global => None,
            ClassicCalibrationTarget::Device { key, .. } => cfg.device_calibrations.get(key).copied(),
        } }
    }
    fn effective(self, target: &ClassicCalibrationTarget) -> PadCalibration {
        match target {
            ClassicCalibrationTarget::Global => self.global,
            ClassicCalibrationTarget::Device { .. } => self.device.unwrap_or(self.global),
        }.clamped()
    }
    fn set(&mut self, target: &ClassicCalibrationTarget, value: PadCalibration) {
        match target {
            ClassicCalibrationTarget::Global => self.global = sanitize_calibration(value),
            ClassicCalibrationTarget::Device { .. } => self.device = Some(sanitize_calibration(value)),
        }
    }
    fn apply(self, target: &ClassicCalibrationTarget, cfg: &mut ControllerSettings) {
        match target {
            ClassicCalibrationTarget::Global => cfg.calibration = self.global,
            ClassicCalibrationTarget::Device { key, .. } => {
                if let Some(value) = self.device { cfg.set_device_calibration(key.clone(), value); }
                else { cfg.clear_device_calibration(key); }
            }
        }
    }
}

struct ClassicCalibrationDraft {
    scope: ClassicCalibrationScope,
    before: ClassicCalibrationValues,
    staged: ClassicCalibrationValues,
    held_slider: Option<egui::Id>,
    failed: bool,
    armed: bool,
    frame: u64,
}
impl ClassicCalibrationDraft {
    fn new(scope: ClassicCalibrationScope, values: ClassicCalibrationValues, frame: u64) -> Self {
        Self { scope, before: values, staged: values, held_slider: None, failed: false, armed: false, frame }
    }
    fn dirty(&self) -> bool { self.staged != self.before }
    fn observe(&mut self, frame: u64, focused: bool) {
        if !focused || frame.checked_sub(self.frame) != Some(1) {
            if self.held_slider.take().is_some() && self.dirty() { self.failed = true; }
            self.armed = false;
        }
        self.frame = frame;
    }
    fn should_commit(&mut self, change: &ClassicCalibrationEdit) -> bool {
        let previous = self.held_slider.take();
        self.held_slider = change.held;
        if let Some(id) = previous {
            if change.held == Some(id) { return false; }
            if change.held.is_some() || change.released != Some(id) {
                if self.dirty() { self.failed = true; }
                return false;
            }
            return self.dirty();
        }
        self.held_slider.is_none() && self.dirty() && (change.changed || change.retry)
    }
}

#[derive(Default)]
struct ClassicCalibrationEdit {
    changed: bool,
    held: Option<egui::Id>,
    released: Option<egui::Id>,
    retry: bool,
    discard: bool,
}
impl ClassicCalibrationEdit {
    fn slider(&mut self, response: egui::Response) {
        self.changed |= response.changed();
        if response.drag_stopped() || response.clicked() {
            self.released = Some(response.id);
        } else if response.dragged() || response.is_pointer_button_down_on() {
            self.held = Some(response.id);
        }
    }
}

fn classic_calibration_visible(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard()
        && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true))
}

fn classic_calibration_neutral(ui: &Ui) -> bool {
    ui.input(|i| !i.pointer.any_down() && !i.pointer.primary_pressed() && !i.pointer.any_released()
        && !i.events.iter().any(|event| matches!(event, egui::Event::Key { pressed: true, .. } | egui::Event::Touch { .. })))
}

fn sanitize_unit(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() { v.clamp(min, max) } else { 0.0 }
}

#[test]
fn ambiguous_ids_never_arm_a_row_but_duplicate_names_are_harmless() {
    let mut selected = ControllerSelection::default();
    selected.refresh(["", "usb"].into_iter());
    assert!(selected.id.is_none());
    selected.refresh(["pad", "pad"].into_iter());
    assert!(selected.id.is_none());
    assert!(!ControllerSelection::unique("pad", ["pad", "pad"].into_iter()));
    let pads = [("同名", "usb"), ("同名", "bt")];
    selected.pick("bt");
    selected.refresh(pads.iter().rev().map(|pad| pad.1));
    assert_eq!(selected.id.as_deref(), Some("bt"));
}

#[test]
fn explicit_controller_never_follows_a_reused_slot() {
    let mut selection = ControllerSelection::default();
    selection.refresh(["a", "b"].into_iter());
    assert_eq!(selection.id.as_deref(), Some("a"));
    selection.pick("b");
    selection.refresh(["b", "a"].into_iter());
    assert_eq!(selection.id.as_deref(), Some("b"));
    for ids in [vec!["a", "c"], vec![], vec!["b", "a"]] {
        selection.refresh(ids.into_iter());
        assert!(selection.id.is_none());
    }
    selection.pick("a");
    selection.refresh(["b", "a"].into_iter());
    assert_eq!(selection.id.as_deref(), Some("a"));
    selection.refresh(["a", "a"].into_iter());
    assert!(selection.id.is_none());
    assert!(selection.disconnected);
}

#[test]
fn switching_games_clears_stale_feedback_and_tracks_disconnected_pad() {
    let mut selection = ControllerSelection::default();
    selection.refresh(["pad-a", "pad-b"].into_iter());
    assert!(!selection.disconnected);
    selection.pick("pad-b");
    selection.refresh(["pad-a"].into_iter());
    assert!(selection.id.is_none() && selection.disconnected);
    selection.pick("pad-a");
    assert_eq!(selection.id.as_deref(), Some("pad-a"));
    assert!(!selection.disconnected);

    let mut page = ControllerPage::default();
    let key = page.next_request(1, 7);
    page.selected_app = Some(7);
    page.inspected_app = Some(7);
    page.inspect_req = Some(key);
    page.inspector_loading = true;
    page.report = Some(std::sync::Arc::new(InputConfigReport { app_id: 7, active_source: "local".into(), ..Default::default() }));
    page.community_app = Some(7);
    page.community_req = Some(key);
    page.community_loading = true;
    page.community_error = Some("old error".into());
    page.downloading_req = Some((key, 99));

    // Invalid app id 0 is ignored; switching to game 8 retires game 7's stale state only.
    page.open_arg("controller:0");
    assert_eq!(page.selected_app, Some(7));
    page.open_arg("controller:8");
    assert_eq!(page.selected_app, Some(8));
    assert!(page.report.is_none() && page.inspect_req.is_none() && !page.inspector_loading);
    assert!(page.community_req.is_none() && !page.community_loading && page.community_error.is_none());
    assert_eq!(page.downloading_req, Some((key, 99)));
}

/// An immutable native chooser visit, not a download or application ticket.
/// The actor publishes launch_epoch for authentication/reconnect; the local
/// weak visit additionally retires a request when its chooser disappears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeCommunityScope {
    pub(crate) owner: model::SteamId,
    pub(crate) app: AppId,
    pub(crate) login: u64,
    pub(crate) ui_login: u64,
    pub(crate) visit: u64,
}
impl NativeCommunityScope {
    fn current(self, state: &client::State) -> bool {
        self.owner != 0 && model::account_id(self.owner) != 0 && self.app != 0
            && self.login != 0 && self.ui_login != 0 && self.visit != 0
            && state.phase == client::state::Phase::LoggedIn && state.account != "demo"
            && state.link == client::Link::Online && state.steam_id == self.owner
            && state.launch_epoch == self.login
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NativeCommunityStatus { Idle, Loading, Ready, Failed, Partial }

#[derive(Clone)]
pub(crate) struct NativeCommunityPage {
    pub(crate) rows: std::sync::Arc<Vec<CommunityLayout>>,
    pub(crate) status: NativeCommunityStatus,
    pub(crate) more: bool,
    pub(crate) retry_first: bool,
}
struct NativeCommunityRead<C = CommunityCursor> {
    scope: NativeCommunityScope,
    visit: std::sync::Weak<()>,
    query: Option<client::CommunityQuery>,
    // This read belongs to one query and chooser visit. Once two pages disagree,
    // neither projection can vouch for preview/Back until a new head succeeds.
    retired_ids: std::collections::BTreeSet<u64>,
    rows: std::sync::Arc<Vec<CommunityLayout>>,
    cursor: Option<C>,
    request: Option<(LayoutRequest, bool)>,
    status: NativeCommunityStatus,
    retry_first: bool,
    started: Option<std::time::Instant>,
}
impl<C: Clone> NativeCommunityRead<C> {
    fn new(scope: NativeCommunityScope, visit: &std::sync::Arc<()>) -> Self {
        Self { scope, visit: std::sync::Arc::downgrade(visit), query: None, rows: Default::default(),
            retired_ids: Default::default(), cursor: None, request: None, status: NativeCommunityStatus::Idle,
            retry_first: true, started: None }
    }
    fn matches(&self, scope: NativeCommunityScope, visit: &std::sync::Arc<()>) -> bool {
        self.scope == scope && self.visit.ptr_eq(&std::sync::Arc::downgrade(visit))
    }
    fn snapshot(&self) -> NativeCommunityPage {
        NativeCommunityPage { rows: self.rows.clone(), status: self.status,
            more: self.cursor.is_some(), retry_first: self.retry_first }
    }
    fn timeout(&mut self, now: std::time::Instant) {
        if self.started.is_some_and(|start| now.saturating_duration_since(start) >= Duration::from_secs(30))
            && let Some((_, first)) = self.request.take() {
            self.started = None;
            self.retry_first = first;
            self.status = NativeCommunityStatus::Failed;
        }
    }
    fn begin(&mut self, key: LayoutRequest, first: bool, now: std::time::Instant) -> Option<Option<C>> {
        self.timeout(now);
        if self.request.is_some() { return None; }
        let cursor = if first { None } else { Some(self.cursor.clone()?) };
        self.request = Some((key, first));
        self.started = Some(now);
        self.retry_first = first;
        self.status = NativeCommunityStatus::Loading;
        Some(cursor)
    }
    fn accept_page(&mut self, key: LayoutRequest, result: Result<(&[CommunityLayout], Option<C>), ()>) {
        let Some((_, first)) = self.request.filter(|(expected, _)| *expected == key) else { return };
        self.request = None;
        self.started = None;
        self.retry_first = first;
        match result {
            Ok((items, next)) => {
                // The server cursor owns the paging mode; do not construct
                // or guess a next page and do not call an empty filter a full catalog.
                let mut rows = if first {
                    self.retired_ids.clear();
                    Vec::new()
                } else {
                    // The client has already normalized each individual page. Compare
                    // against the established prefix, not items on the incoming page.
                    for new in items {
                        if let Some(old) = self.rows.iter().find(|old| old.id == new.id)
                            && (old.author != new.author || old.content_handle != new.content_handle
                                || old.updated_at != new.updated_at || old.controller_type != new.controller_type
                                || old.title != new.title || old.description != new.description) {
                            self.retired_ids.insert(new.id);
                        }
                    }
                    self.rows.iter().filter(|row| !self.retired_ids.contains(&row.id)).cloned().collect()
                };
                for item in items {
                    // Votes and usage counters can change without changing the preview.
                    // Keep the original projection and order for a compatible repeat.
                    if item.id != 0 && !self.retired_ids.contains(&item.id)
                        && !rows.iter().any(|old| old.id == item.id) {
                        rows.push(item.clone());
                    }
                }
                // Cap unique rows, retaining a truthful prefix and preventing
                // an endless retry of the same overflow page.
                // A stream of conflicts must not keep an unbounded set of retired IDs.
                let partial = rows.len() > 2048
                    || (next.is_some() && (rows.len() == 2048 || self.retired_ids.len() >= 2048));
                rows.truncate(2048);
                self.rows = std::sync::Arc::new(rows);
                self.cursor = if partial { None } else { next };
                self.status = if partial { NativeCommunityStatus::Partial } else { NativeCommunityStatus::Ready };
                if partial { self.retry_first = true; }
            }
            Err(_) => self.status = NativeCommunityStatus::Failed,
        }
    }
}
#[derive(Default)]
struct NativeCommunityBroker {
    active: Option<NativeCommunityRead>,
    // Track retired authentication generations independent of desktop
    // selection and preserve across ControllerPage rebinds.
    retired: Option<(model::SteamId, u64)>,
}
impl NativeCommunityBroker {
    fn admitted(&self, scope: NativeCommunityScope, state: &client::State) -> bool {
        scope.current(state) && self.retired.is_none_or(|(owner, epoch)|
            owner != scope.owner || scope.login > epoch)
    }
    fn retire(&mut self, state: &client::State) {
        let prior = self.active.take().map(|read| (read.scope.owner, read.scope.login));
        let observed = (state.steam_id != 0 && state.launch_epoch != 0)
            .then_some((state.steam_id, state.launch_epoch));
        for witness in prior.into_iter().chain(observed) {
            if self.retired.is_none_or(|(owner, epoch)| owner != witness.0 || witness.1 > epoch) {
                self.retired = Some(witness);
            }
        }
    }
    fn observe(&mut self, event: &client::Event, state: &client::State) {
        use client::Event;
        if matches!(event, Event::Connecting | Event::ConnectingScoped { .. }
            | Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginCancelled
            | Event::LoginFailed(_) | Event::ConnectionError { .. } | Event::ConnectionErrorScoped { .. })
            || matches!(event, Event::Link(link) if *link != client::Link::Online) {
            self.retire(state);
            return;
        }
        if self.active.as_ref().is_some_and(|read|
            !self.admitted(read.scope, state) || read.visit.strong_count() == 0) {
            self.active = None;
        }
        if let Event::ControllerLayouts { key, result } = event
            && let Some(read) = self.active.as_mut() {
            read.timeout(std::time::Instant::now());
            read.accept_page(*key, result.as_ref().map(|page| (page.items.as_slice(), page.next.clone())).map_err(|_| ()));
        }
    }
}

#[cfg(test)]
fn native_community_fixture(id: u64) -> CommunityLayout {
    CommunityLayout { id, author: 7, title: "Same title".into(), description: "fixture".into(),
        controller_type: "controller_xboxone".into(), votes_up: 0, votes_down: 0, sessions: 0,
        content_handle: Some(700), updated_at: Some(4) }
}
#[test]
#[cfg(test)]
fn m29p_community_page_budget_reports_partial_without_retry_loop() {
    let (scope, _) = native_community_scope_fixture();
    let visit = std::sync::Arc::new(());
    let mut read = NativeCommunityRead::<u32>::new(scope, &visit);
    let key = |request_id| LayoutRequest { account: model::account_id(scope.owner), app_id: scope.app, request_id };
    let now = std::time::Instant::now();
    let first: Vec<_> = (1..=2040).map(native_community_fixture).collect();
    let more: Vec<_> = (2041..=2070).map(native_community_fixture).collect();
    assert_eq!(read.begin(key(1), true, now), Some(None));
    read.accept_page(key(1), Ok((&first, Some(2))));
    assert_eq!(read.begin(key(2), false, now), Some(Some(2)));
    read.accept_page(key(2), Ok((&more, Some(3))));
    let page = read.snapshot();
    assert_eq!(page.rows.len(), 2048);
    assert_eq!(page.rows[2047].id, 2048);
    assert_eq!(page.status, NativeCommunityStatus::Partial);
    assert!(!page.more);
    assert_eq!(read.begin(key(3), false, now), None);
    assert_eq!(read.begin(key(4), true, now), Some(None));
    read.accept_page(key(4), Ok((&more, None)));
    assert_eq!(read.snapshot().rows.len(), 30);
    assert_eq!(read.snapshot().status, NativeCommunityStatus::Ready);
}

#[cfg(test)]
fn native_community_scope_fixture() -> (NativeCommunityScope, client::State) {
    let owner = model::account_to_steam_id(1);
    let scope = NativeCommunityScope { owner, app: 42, login: 10, ui_login: 5, visit: 8 };
    let mut state = client::State::default();
    state.steam_id = owner;
    state.launch_epoch = scope.login;
    state.phase = client::state::Phase::LoggedIn;
    state.link = client::Link::Online;
    state.account = "fixture".into();
    (scope, state)
}

#[test]
fn w52_native_community_browse_cursor_dedup_retry_and_timeout() {
    use NativeCommunityStatus::*;
    let (scope,_) = native_community_scope_fixture();
    let token = std::sync::Arc::new(());
    let mut read = NativeCommunityRead::<u32>::new(scope,&token);
    let now = std::time::Instant::now();
    let key = |request_id| LayoutRequest { account: 1, app_id: 42, request_id };
    assert_eq!(read.begin(key(1),true,now),Some(None));
    assert_eq!(read.begin(key(2),true,now),None);
    read.accept_page(key(9),Ok((&[native_community_fixture(9)],None)));
    assert_eq!(read.status,Loading);
    // Empty filtered page still has a real next cursor.
    read.accept_page(key(1),Ok((&[],Some(77))));
    assert_eq!(read.status,Ready);
    assert!(read.snapshot().more && read.rows.is_empty());
    assert_eq!(read.begin(key(2),false,now),Some(Some(77)));
    read.accept_page(key(2),Err(()));
    assert_eq!(read.status,Failed);
    assert!(!read.retry_first && read.snapshot().more);
    assert_eq!(read.begin(key(3),false,now),Some(Some(77)));
    read.accept_page(key(3),Ok((&[native_community_fixture(3),native_community_fixture(3),native_community_fixture(4)],Some(88))));
    assert_eq!(read.rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![3,4]);
    assert_eq!(read.begin(key(4),false,now),Some(Some(88)));
    read.timeout(now + Duration::from_secs(30));
    assert_eq!(read.status,Failed);
    read.accept_page(key(4),Ok((&[native_community_fixture(5)],None)));
    assert_eq!(read.rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![3,4]);
    assert_eq!(read.begin(key(5),false,now+Duration::from_secs(30)),Some(Some(88)));
    read.accept_page(key(5),Ok((&[native_community_fixture(4),native_community_fixture(5)],None)));
    assert_eq!(read.rows.iter().map(|r| r.id).collect::<Vec<_>>(),vec![3,4,5]);
    assert!(!read.snapshot().more && read.begin(key(6),false,now).is_none());
}

#[test]
fn m46d_continuation_retires_only_conflicting_review_evidence() {
    let (scope, _) = native_community_scope_fixture();
    let visit = std::sync::Arc::new(());
    let key = |request_id| LayoutRequest { account: 1, app_id: scope.app, request_id };
    let now = std::time::Instant::now();
    let row = native_community_fixture(8);
    let peer = native_community_fixture(9);
    let mut metrics = peer.clone();
    metrics.votes_up += 1;
    metrics.votes_down += 1;
    metrics.sessions += 1;
    let mut no_version = native_community_fixture(10);
    no_version.content_handle = None; // displayable, not downloadable

    let changes: [fn(&mut CommunityLayout); 6] = [
        |r| r.author += 1, |r| r.content_handle = None, |r| r.updated_at = Some(9),
        |r| r.controller_type = "controller_ps5".into(),
        |r| r.title = "Replacement".into(), |r| r.description = "Changed bindings".into(),
    ];
    for change in changes {
        let mut changed = row.clone();
        change(&mut changed);
        for (first, later) in [(&row, &changed), (&changed, &row)] {
            let mut read = NativeCommunityRead::<u32>::new(scope, &visit);
            assert_eq!(read.begin(key(1), true, now), Some(None));
            read.accept_page(key(1), Ok((&[first.clone(), peer.clone()], Some(2))));
            assert_eq!(read.begin(key(2), false, now), Some(Some(2)));
            read.accept_page(key(2), Ok((&[metrics.clone(), later.clone(), no_version.clone()], Some(3))));
            let page = read.snapshot();
            assert_eq!(&*page.rows, &[peer.clone(), no_version.clone()]);
            assert!(page.rows[0].download_version().is_some());
            assert!(page.rows[1].download_version().is_none());

            assert_eq!(read.begin(key(3), false, now), Some(Some(3)));
            read.accept_page(key(3), Ok((&[first.clone(), native_community_fixture(11)], None)));
            assert_eq!(read.snapshot().rows.iter().map(|r| r.id).collect::<Vec<_>>(), [9, 10, 11]);
        }
    }
}

#[test]
fn m46d_continuation_retirement_survives_stale_and_failed_heads() {
    let (scope, _) = native_community_scope_fixture();
    let visit = std::sync::Arc::new(());
    let key = |request_id| LayoutRequest { account: 1, app_id: scope.app, request_id };
    let now = std::time::Instant::now();
    let row = native_community_fixture(8);
    let mut changed = row.clone();
    changed.content_handle = Some(900);
    let mut read = NativeCommunityRead::<u32>::new(scope, &visit);
    assert_eq!(read.begin(key(1), true, now), Some(None));
    read.accept_page(key(1), Ok((&[row.clone()], Some(2))));
    assert_eq!(read.begin(key(2), false, now), Some(Some(2)));
    read.accept_page(key(2), Ok((&[changed.clone()], Some(3))));
    assert_eq!(read.begin(key(3), true, now), Some(None));
    read.accept_page(key(3), Err(()));
    assert_eq!(read.snapshot().status, NativeCommunityStatus::Failed);
    assert!(read.snapshot().retry_first && read.snapshot().rows.is_empty());
    assert_eq!(read.begin(key(4), false, now), Some(Some(3)));
    read.accept_page(key(3), Ok((&[row.clone()], None))); // late head cannot re-arm
    read.timeout(now + Duration::from_secs(30));
    read.accept_page(key(4), Ok((&[changed.clone()], None))); // timed out page
    assert_eq!(read.begin(key(5), false, now), Some(Some(3)));
    read.accept_page(key(5), Ok((&[row], None)));
    assert!(read.snapshot().rows.is_empty());
    assert_eq!(read.begin(key(6), true, now), Some(None));
    read.accept_page(key(6), Ok((&[changed.clone()], None)));
    assert_eq!(&*read.snapshot().rows, &[changed]);
}

#[test]
fn w52_native_community_browse_exact_actor_visit_and_separate_key_space() {
    let (scope,mut state) = native_community_scope_fixture();
    let mut page = ControllerPage::default();
    // Request construction only. No client, network, download or application.
    let desktop = page.next_request(1,42);
    let visit = std::sync::Arc::new(());
    let Some(Command::QueryControllerLayouts { key: first, cursor: None }) =
        page.native_community_request(&state,scope,&visit,true) else { panic!("query"); };
    assert_ne!(first,desktop);
    let reply = |key,id| client::Event::ControllerLayouts { key,
        result: Ok(client::CommunityPage { items: vec![native_community_fixture(id)], next: None }) };
    page.native_community_event(&reply(desktop,99),&state);
    assert_eq!(page.native_community_snapshot(&state,scope,&visit).unwrap().status,NativeCommunityStatus::Loading);
    let replacement = std::sync::Arc::new(());
    let second_scope = NativeCommunityScope { app: 43, visit: 9, ..scope };
    let Some(Command::QueryControllerLayouts { key: second, cursor: None }) =
        page.native_community_request(&state,second_scope,&replacement,true) else { panic!("replacement query"); };
    page.native_community_event(&reply(first,100),&state);
    assert!(page.native_community_snapshot(&state,scope,&visit).is_none());
    assert!(page.native_community_snapshot(&state,second_scope,&replacement).unwrap().rows.is_empty());
    page.native_community_event(&reply(second,101),&state);
    assert_eq!(page.native_community_snapshot(&state,second_scope,&replacement).unwrap().rows[0].id,101);
    state.link = client::Link::Offline;
    page.native_community_event(&client::Event::Link(client::Link::Offline),&state);
    state.link = client::Link::Online;
    assert!(page.native_community_request(&state,second_scope,&replacement,true).is_none());
    state.launch_epoch += 1;
    let fresh = NativeCommunityScope { login: state.launch_epoch, ..second_scope };
    let third = page.native_community_request(&state,fresh,&replacement,true).unwrap();
    let Command::QueryControllerLayouts { key: third, .. } = third else { panic!("metadata only"); };
    drop(replacement);
    page.native_community_event(&reply(third,102),&state);
    assert!(page.native_community.active.is_none());
}

#[derive(Default)]
pub struct ControllerPage {
    owner: Option<model::SteamId>,
    selected_controller: ControllerSelection,
    calibration_device: bool,
    calibration_draft: Option<ClassicCalibrationDraft>,
    selected_app: Option<AppId>,
    inspected_app: Option<AppId>,
    inspected_choice: Option<BindingChoice>,
    inspector_loading: bool,
    // The configuration and editor tabs snapshot this each frame. Share
    // the immutable report, including the parsed layout and local options.
    report: Option<std::sync::Arc<InputConfigReport>>,
    tab: BindingsTab,
    next_req_id: u64,
    inspect_req: Option<LayoutRequest>,
    community_app: Option<AppId>,
    community_req: Option<LayoutRequest>,
    community_loading: bool,
    community_error: Option<String>,
    community_items: Vec<CommunityLayout>,
    community_next: Option<CommunityCursor>,
    native_community: NativeCommunityBroker,
    downloading_req: Option<(LayoutRequest, u64)>,
    download_ticket: Option<client::CommunityDownload>,
    editor_app: Option<AppId>,
    editor_doc: Option<LayoutDocument>,
    editor_title: String,
    editor_selected: Option<Control>,
    editor_dirty: bool,
    editor_review: Option<(model::SteamId,AppId,u64,BindingChoice)>,
}

#[test]
fn a_mismatched_layout_receipt_cannot_clear_the_visible_report() {
    let key = LayoutRequest { account: 1, app_id: 7, request_id: 5 };
    let mut page = ControllerPage {
        owner: Some(1), selected_app: Some(7), inspected_app: Some(7),
        downloading_req: Some((key, 9)), ..Default::default()
    };
    let stale = LayoutRequest { app_id: 8, ..key };
    page.on_event(&client::Event::ControllerLayoutDownloaded { key: stale, result: Ok(BindingChoice::Community(9)) });
    assert_eq!(page.downloading_req, Some((key, 9)));
    page.on_event(&client::Event::ControllerLayoutDownloaded { key, result: Ok(BindingChoice::Community(10)) });
    assert!(page.downloading_req.is_none());
    assert_eq!(page.inspected_app, Some(7));
}

#[test]
fn w52_public_layout_ids_do_not_prove_a_successful_download() {
    let key = LayoutRequest { account: 1, app_id: 7, request_id: 5 };
    let mut page = ControllerPage {
        owner: Some(1), selected_app: Some(7), inspected_app: Some(7),
        downloading_req: Some((key, 9)),
        download_ticket: client::CommunityDownload::capture(key, &native_community_fixture(9), 1, 12),
        ..Default::default()
    };
    page.on_event(&client::Event::ControllerLayoutDownloaded { key, result: Ok(BindingChoice::Community(9)) });
    assert_eq!(page.inspected_app, Some(7));
    assert!(page.community_error.is_some());
    assert!(page.downloading_req.is_none() && page.download_ticket.is_none());
}

#[test]
fn m26w_paged_replacement_retires_review_but_preserves_same_title_twin() {
    let key = LayoutRequest { account: 1, app_id: 7, request_id: 5 };
    let paging = LayoutRequest { request_id: 6, ..key };
    let first = native_community_fixture(9);
    let replacement = CommunityLayout { content_handle: Some(701), ..first.clone() };
    let twin = native_community_fixture(10);
    let mut page = ControllerPage {
        owner: Some(1), selected_app: Some(7), inspected_app: Some(7),
        community_app: Some(7), community_req: Some(paging), community_loading: true,
        community_items: vec![first.clone()], downloading_req: Some((key, 9)),
        download_ticket: client::CommunityDownload::capture(key, &first, 1, 12),
        ..Default::default()
    };
    page.on_event(&client::Event::ControllerLayouts { key: paging,
        result: Ok(client::CommunityPage { items: vec![replacement, twin], next: None }) });
    assert!(page.downloading_req.is_none() && page.download_ticket.is_none());
    assert_eq!(page.community_items.iter().map(|c| c.id).collect::<Vec<_>>(), [9, 10]);
    assert!(page.community_items[0].download_version().is_none());
    assert!(page.community_items[1].download_version().is_some());
    page.on_event(&client::Event::ControllerLayoutDownloaded { key, result: Ok(BindingChoice::Community(9)) });
    assert_eq!(page.inspected_app, Some(7));
}

#[test]
fn local_reset_only_invalidates_the_matching_pending_apply() {
    let key = LayoutRequest { account: 1, app_id: 7, request_id: 5 };
    let mut page = ControllerPage { downloading_req: Some((key, 9)), ..Default::default() };
    page.supersede_download(8);
    assert_eq!(page.downloading_req, Some((key, 9)));
    page.supersede_download(7);
    assert!(page.downloading_req.is_none());
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn keeping_the_current_layout_only_retires_the_displayed_request() {
    let key = LayoutRequest { account: 1, app_id: 7, request_id: 8 };
    let mut page = ControllerPage { owner: Some(1), downloading_req: Some((key, 99)), ..Default::default() };
    assert!(page.pending_auto_apply(1, 8).is_none());
    assert!(!page.keep_game_layout(1 + (1 << 32), key));
    assert!(!page.keep_game_layout(1, LayoutRequest { request_id: 7, ..key }));
    assert!(page.keep_game_layout(1, key));
    assert!(!page.keep_game_layout(1, key));
}

// The actor accepts only increasing inspection requests across *both*
// surfaces. Query/download IDs are independent and stay page-local.
pub(crate) fn next_inspection_request(account: u32, app_id: model::AppId) -> Option<LayoutRequest> {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    allocate_inspection_request(&LAST, account, app_id)
}

fn allocate_inspection_request(last: &std::sync::atomic::AtomicU64, account: u32, app_id: model::AppId)
    -> Option<LayoutRequest>
{
    use std::sync::atomic::Ordering::Relaxed;
    if account == 0 || app_id == 0 { return None; }
    let previous = last.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()?;
    Some(LayoutRequest { account, app_id, request_id: previous + 1 })
}

#[test]
fn w52_interleaved_native_and_desktop_inspections_never_share_a_reply() {
    let older = next_inspection_request(1, 7).unwrap();
    let native = next_inspection_request(1, 7).unwrap();
    let desktop = next_inspection_request(1, 7).unwrap();
    assert!(older.request_id < native.request_id && native.request_id < desktop.request_id);
    let mut page = ControllerPage { inspect_req: Some(desktop), inspector_loading: true, ..Default::default() };
    for key in [older, native] {
        page.on_event(&client::Event::InputConfigInspected { key, report: Default::default() });
        assert_eq!(page.inspect_req, Some(desktop));
        assert!(page.inspector_loading);
    }
    let last = std::sync::atomic::AtomicU64::new(u64::MAX - 1);
    assert!(allocate_inspection_request(&last, 0, 7).is_none());
    assert_eq!(allocate_inspection_request(&last, 1, 7).unwrap().request_id, u64::MAX);
    assert!(allocate_inspection_request(&last, 1, 7).is_none());
}

#[test]
fn inspection_is_single_use_and_matches_the_previewed_choice() {
    let mut page = ControllerPage::default();
    let key = page.next_request(1, 7);
    page.selected_app = Some(7);
    page.inspected_app = Some(7);
    page.inspected_choice = Some(BindingChoice::Auto);
    page.report = Some(std::sync::Arc::new(InputConfigReport { app_id: 7, active_source: "local".into(), ..Default::default() }));
    for (app_id, active_choice) in [(8, BindingChoice::Auto), (7, BindingChoice::Community(3))] {
        page.inspect_req = Some(key);
        page.inspector_loading = true;
        let report = InputConfigReport { app_id, active_choice, ..Default::default() };
        page.on_event(&client::Event::InputConfigInspected { key, report });
        assert_eq!(page.report.as_ref().unwrap().active_source, "local");
        assert!(!page.inspector_loading && page.inspect_req.is_none());
    }
    page.inspect_req = Some(key);
    for name in ["first", "duplicate"] {
        let report = InputConfigReport { app_id: 7, active_source: name.into(), ..Default::default() };
        page.on_event(&client::Event::InputConfigInspected { key, report });
    }
    assert_eq!(page.report.as_ref().unwrap().active_source, "first");
}

#[test]
fn leaving_a_game_or_cancelling_login_retires_pending_layout_results() {
    let mut page = ControllerPage::default();
    let key = page.next_request(1, 7);
    page.selected_app = Some(8);
    page.community_app = Some(7);
    page.community_req = Some(key);
    page.community_loading = true;
    let late = client::Event::ControllerLayouts { key, result: Err("stale".into()) };
    page.on_event(&late);
    assert!(!page.community_loading && page.community_app.is_none() && page.community_req.is_none());
    page.selected_app = Some(7);
    page.community_app = Some(7);
    page.on_event(&late);
    assert!(page.community_error.is_none());
    page.downloading_req = Some((key, 1));
    page.on_event(&client::Event::LoginCancelled);
    assert!(page.downloading_req.is_none() && page.selected_app.is_none());
}

#[test]
fn reconnect_drops_queued_layout_application_without_discarding_the_draft() {
    let mut page = ControllerPage {
        owner: Some(1), selected_app: Some(7), editor_app: Some(7),
        editor_doc: Some(LayoutDocument::automatic()), editor_dirty: true, ..Default::default()
    };
    let key = page.next_request(1, 7);
    page.inspect_req = Some(key);
    page.inspector_loading = true;
    page.community_app = Some(7);
    page.community_req = Some(key);
    page.community_loading = true;
    page.downloading_req = Some((key, 9));
    page.on_event(&client::Event::Link(client::Link::Offline));
    page.on_event(&client::Event::Link(client::Link::Online));
    assert!(page.has_layout_draft(7) && page.selected_app == Some(7));
    assert!(page.inspect_req.is_none() && !page.inspector_loading);
    assert!(page.community_req.is_none() && !page.community_loading);
    assert!(page.downloading_req.is_none());
    let retry = page.next_request(1, 7);
    page.downloading_req = Some((retry, 9));
    page.on_event(&client::Event::ControllerLayoutDownloaded { key, result: Err("stale".into()) });
    assert_eq!(page.downloading_req, Some((retry, 9)));
    assert!(page.community_error.is_none());
}

#[test]
fn changing_layout_only_invalidates_the_matching_clean_editor() {
    let mut page = ControllerPage {
        editor_app: Some(7), editor_doc: Some(LayoutDocument::automatic()),
        editor_title: "draft".into(), editor_dirty: true, ..Default::default()
    };
    page.layout_changed(7);
    assert!(page.has_layout_draft(7) && page.editor_title == "draft");
    page.editor_dirty = false;
    page.layout_changed(8);
    assert!(page.editor_doc.is_some());
    page.layout_changed(7);
    assert!(page.editor_app.is_none() && page.editor_doc.is_none() && page.editor_title.is_empty());
}

#[test]
fn layout_requests_and_editor_do_not_cross_login_boundaries() {
    let mut page = ControllerPage::default();
    page.on_event(&client::Event::LoggedIn { steam_id: 1, account: String::new() });
    let key = page.next_request(1, 7);
    page.selected_controller.pick("pad");
    page.selected_app = Some(7);
    page.downloading_req = Some((key, 9));
    page.inspect_req = Some(key);
    page.editor_title = "draft".into();
    page.on_event(&client::Event::LoggedIn { steam_id: 1, account: String::new() });
    assert_eq!(page.downloading_req, Some((key, 9)));
    assert_eq!(page.editor_title, "draft");
    page.on_event(&client::Event::LoggedIn { steam_id: 2, account: String::new() });
    assert!(page.downloading_req.is_none() && page.inspect_req.is_none() && page.editor_title.is_empty());
    assert_eq!(page.selected_controller.id.as_deref(), Some("pad"));
    page.downloading_req = Some((page.next_request(2, 7), 9));
    page.on_event(&client::Event::LoggedOut { reason: String::new() });
    assert!(page.downloading_req.is_none());
    assert_ne!(page.next_request(1, 7), key);
}

impl ControllerPage {
    // Retire this login's results and drafts, keeping physical selection
    // and the request sequence independent of the account.
    fn rebind(&mut self, owner: Option<model::SteamId>) {
        *self = Self {
            owner,
            selected_controller: std::mem::take(&mut self.selected_controller),
            next_req_id: self.next_req_id,
            native_community: std::mem::take(&mut self.native_community),
            ..Self::default()
        };
    }

    fn has_layout_draft(&self, game: AppId) -> bool {
        self.editor_app == Some(game) && self.editor_doc.is_some() && self.editor_dirty
    }

    // A changed preference invalidates a clean editor preview, never an
    // unsaved document. Reload from the next inspection on first use.
    fn layout_changed(&mut self, game: AppId) {
        if self.editor_app == Some(game) && !self.has_layout_draft(game) {
            self.editor_app = None;
            self.editor_doc = None;
            self.editor_title.clear();
        }
    }

    fn clear_download(&mut self) {
        self.downloading_req = None;
        self.download_ticket = None;
    }

    // A newer local selection or reset supersedes this game's pending apply.
    // Other games may still finish a previously requested download.
    fn supersede_download(&mut self, app_id: AppId) {
        if self.downloading_req.is_some_and(|(req, _)| req.app_id == app_id) {
            self.clear_download();
        }
    }


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn pending_auto_apply(&self, owner: model::SteamId, game: AppId) -> Option<LayoutRequest> {
        let (key, _) = self.downloading_req?;
        (self.owner == Some(owner) && key.app_id == game && key.account == model::account_id(owner)).then_some(key)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn keep_game_layout(&mut self, owner: model::SteamId, key: LayoutRequest) -> bool {
        if self.pending_auto_apply(owner, key.app_id) != Some(key) {
            return false;
        }
        // Only retire the local callback. The requested download may finish.
        self.clear_download();
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn save_game_layout(
        &mut self, owner: model::SteamId, game: AppId, expected: &BindingChoice, choice: &BindingChoice,
    ) -> bool {
        if self.owner != Some(owner) || owner == 0 || game == 0 || &client::app_binding(game) != expected
            || matches!(choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_))
        {
            return false;
        }
        self.supersede_download(game);
        if self.inspect_req.is_some_and(|key| key.app_id == game) {
            self.inspect_req = None;
            self.inspector_loading = false;
        }
        if self.inspected_app == Some(game) {
            self.inspected_app = None;
            self.inspected_choice = None;
            self.report = None;
        }
        client::set_app_binding(game, choice.clone());
        if &client::app_binding(game) != choice {
            return false;
        }
        self.layout_changed(game);
        true
    }

    pub(super) fn native_community_event(&mut self, event: &client::Event, state: &client::State) {
        self.native_community.observe(event, state);
    }

    pub(super) fn native_community_snapshot(&mut self, state: &client::State,
        scope: NativeCommunityScope, visit: &std::sync::Arc<()>) -> Option<NativeCommunityPage> {
        if !self.native_community.admitted(scope, state) {
            if self.native_community.active.as_ref().is_some_and(|read| read.matches(scope,visit)) {
                self.native_community.active = None;
            }
            return None;
        }
        let read = self.native_community.active.as_mut().filter(|read| read.matches(scope, visit))?;
        read.timeout(std::time::Instant::now());
        Some(read.snapshot())
    }

    /// The only command this adapter emits is an explicitly requested
    /// read-only QueryControllerLayouts. Never share desktop auto-apply.
    pub(super) fn native_community_request(&mut self, state: &client::State,
        scope: NativeCommunityScope, visit: &std::sync::Arc<()>, first: bool) -> Option<Command> {
        if !self.native_community.admitted(scope, state) { return None; }
        if self.native_community.active.as_ref().is_none_or(|read| !read.matches(scope, visit)) {
            if !first { return None; }
            self.native_community.active = Some(NativeCommunityRead::new(scope, visit));
        }
        let read = self.native_community.active.as_mut()?;
        // Do not recycle a key in the native bridge. Same allocator as
        // desktop queries/inspection/downloads prevents namespace collision.
        let request_id = self.next_req_id.checked_add(1)?;
        let key = LayoutRequest { account: model::account_id(scope.owner), app_id: scope.app, request_id };
        let cursor = read.begin(key, first, std::time::Instant::now())?;
        self.next_req_id = request_id;
        Some(Command::QueryControllerLayouts { key, cursor })
    }

    pub(super) fn native_community_request_scoped(&mut self, state: &client::State,
        scope: NativeCommunityScope, visit: &std::sync::Arc<()>, first: bool,
        query: client::CommunityQuery) -> Option<Command> {
        if self.native_community.active.as_ref().is_some_and(|read|
            read.matches(scope,visit) && read.query.as_ref().is_some_and(|old| old != &query)) { return None; }
        let Command::QueryControllerLayouts { key, cursor } =
            self.native_community_request(state, scope, visit, first)? else { return None; };
        self.native_community.active.as_mut()?.query = Some(query.clone());
        Some(Command::QueryControllerLayoutsScoped { key, cursor, owner: scope.owner,
            epoch: scope.login, visit: std::sync::Arc::downgrade(visit), query })
    }

    fn next_request(&mut self, account: u32, app_id: AppId) -> LayoutRequest {
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        LayoutRequest { account, app_id, request_id: self.next_req_id }
    }

    fn select_game(&mut self, app_id: Option<AppId>) {
        if self.selected_app == app_id {
            return;
        }
        self.selected_app = app_id;
        self.inspected_app = None;
        self.inspected_choice = None;
        self.inspect_req = None;
        self.inspector_loading = false;
        self.report = None;
        self.community_app = None;
        self.community_req = None;
        self.community_loading = false;
        self.community_error = None;
        self.community_items.clear();
        self.community_next = None;
    }

    /// Open with an optional navigation argument (`"controller"` or `"controller:<app_id>"`).
    pub fn open_arg(&mut self, arg: &str) {
        if let Some(id) = arg
            .strip_prefix("controller:")
            .and_then(|s| s.parse::<AppId>().ok())
            .filter(|&id| id != 0)
        {
            if self.selected_app == Some(id) {
                self.inspected_app = None;
                self.community_app = None;
            } else {
                self.select_game(Some(id));
            }
        }
    }

    /// Receive async inspection, community layout, and download results from the Steam engine.
    pub fn on_event(&mut self, event: &client::Event) {
        match event {
            client::Event::LoggedIn { steam_id, .. } if self.owner != Some(*steam_id) => self.rebind(Some(*steam_id)),
            client::Event::LoggedOut { .. } | client::Event::LoginCancelled
            | client::Event::LoginFailed(_) | client::Event::ConnectionError { .. } => {
                self.rebind(None);
            }
            client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => {
                // The account may stay the same on reconnect, but callbacks
                // from this connection cannot apply a downloaded layout.
                self.inspect_req = None;
                self.inspector_loading = false;
                self.community_req = None;
                self.community_loading = false;
                self.clear_download();
                self.community_items.clear();
                self.community_next = None;
                self.community_app = None;
                self.community_error = None;
            }
            client::Event::InputConfigInspected { key, report }
                if self.inspect_req == Some(*key) =>
            {
                self.inspect_req = None;
                self.inspector_loading = false;
                // A request is single-use. On mismatch keep the existing
                // local preview instead of displaying another game's file.
                if self.selected_app == Some(key.app_id)
                    && self.inspected_app == Some(key.app_id)
                    && report.app_id == key.app_id
                    && self.inspected_choice.as_ref() == Some(&report.active_choice)
                {
                    self.report = Some(std::sync::Arc::new(report.clone()));
                }
            }
            client::Event::ControllerLayouts { key, result }
                if self.community_req == Some(*key) =>
            {
                self.community_req = None;
                self.community_loading = false;
                if self.community_app != Some(key.app_id) || self.selected_app != Some(key.app_id) {
                    // An abandoned page must not leave a permanent spinner
                    // when the player comes back via another tab.
                    if self.community_app == Some(key.app_id) {
                        self.community_app = None;
                    }
                    return;
                }
                match result {
                    Ok(page) => {
                        self.community_error = None;
                        for item in &page.items {
                            if let Some(old) = self.community_items.iter_mut().find(|row| row.id == item.id) {
                                if old.download_version().is_some() && old.download_version() != item.download_version() {
                                    // Pagination order does not establish which revision
                                    // won. Keep the card read-only until explicit Refresh.
                                    old.content_handle = None;
                                    if self.downloading_req.is_some_and(|(_, id)| id == item.id) {
                                        self.retire_community_preview(key.app_id);
                                    }
                                }
                            } else {
                                self.community_items.push(item.clone());
                            }
                        }
                        self.community_next = page.next.clone();
                    }
                    Err(err) => {
                        self.community_error = Some(err.clone());
                    }
                }
            }
            client::Event::ControllerLayoutDownloaded { key, result }
                if self.downloading_req.is_some_and(|(req, _)| req == *key) =>
            {
                let Some((_, requested)) = self.downloading_req.take() else { return };
                let ticket = self.download_ticket.take();
                match result {
                    Ok(choice) => {
                        if choice != &BindingChoice::Community(requested) || key.account == 0
                            || self.owner.map(model::account_id) != Some(key.account)
                        {
                            return;
                        }
                        if !ticket.is_some_and(|ticket| ticket.apply(self.owner.unwrap_or_default(), *key, choice)) {
                            if self.selected_app == Some(key.app_id) {
                                self.community_error = Some(t!("Settings changed or could not be saved. Go back and reopen.").to_string());
                            }
                            return;
                        }
                        self.layout_changed(key.app_id);
                        if self.selected_app == Some(key.app_id) {
                            self.community_error = None;
                            self.inspected_app = None;
                        }
                    }
                    Err(err) => {
                        if self.selected_app == Some(key.app_id) {
                            self.community_error = Some(err.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn show(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        w::page_title(
            ui,
            t,
            t!("Controller"),
            Some(t!("Detected controllers, live input testing, deadzones, Steam Input toggles and per-game bindings.")),
        );

        let cfg = client::controller_settings();

        let snapshot = client::poll_controllers();
        let visible = ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true));
        let active_input = has_active_controller_input(&snapshot.controllers);
        if let Some(cadence) = controller_poll_cadence(visible, !snapshot.controllers.is_empty(), active_input) {
            ui.ctx().request_repaint_after(cadence);
        }

        self.detected_controllers_ui(ui, t, &snapshot, &cfg);
        ui.add_space(12.0);
        let active_pad = selected_controller(&self.selected_controller, &snapshot.controllers).map(|(_, c)| c);
        let active_device = active_pad.and_then(|pad| {
            let key = client::pads::device_calibration_key(pad.vendor_id, pad.product_id, &pad.name);
            (!key.is_empty()).then_some((key, pad.name.as_str()))
        });
        let effective_cal = active_device
            .as_ref()
            .map_or_else(|| cfg.calibration.clamped(), |(key, _)| cfg.calibration_for(key));
        let gyro_availability = GyroAvailability::from_controller(active_pad);
        self.test_inputs_ui(ui, t, &snapshot, &effective_cal, gyro_availability);
        ui.add_space(12.0);
        // Family switches are independent of an in-flight calibration draft.
        // The common transaction handles non-calibration changes without
        // creating or replacing the calibration authority record.
        let mut family_next = cfg.clone();
        steam_input_families_ui(ui, t, &mut family_next);
        if family_next != cfg
            && crate::app::commit_controller_preferences(&cfg, family_next, || classic_calibration_visible(ui)).is_err()
        {
            ctx.toast(t!("Could not save the controller setting. The previous mapping is still active."));
        }
        ui.add_space(12.0);
        self.classic_calibration(ui, t, ctx, &snapshot, gyro_availability);

        ui.add_space(12.0);
        self.bindings_inspector_ui(ui, t, ctx, &client::controller_settings().families);
    }

    fn classic_calibration(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx,
        snapshot: &client::DetectionSnapshot, gyro: GyroAvailability)
    {
        let pad = selected_controller(&self.selected_controller, &snapshot.controllers).map(|(_, p)| p);
        let device = pad.and_then(|p| classic_device_target(p, &snapshot.controllers,
            client::ActionSetSummary::input_action_device_generation));
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.calibration_device, false, t!("Use global calibration"));
            ui.selectable_value(&mut self.calibration_device, true, t!("Per-controller calibration"));
        });
        let target = if self.calibration_device { device } else { Some(ClassicCalibrationTarget::Global) };
        let scope = target.and_then(|target| classic_scope(ctx.state, target));
        let frame = ui.ctx().cumulative_frame_nr();
        let visible = classic_calibration_visible(ui);
        let cfg = client::controller_settings();
        let Some(scope) = scope else {
            ui.label(w::text(t!("Select an available controller with a unique calibration profile."), 12.5, t.away));
            // Keep a failed draft for its original authenticated user while a
            // device is unavailable; never show or transfer it to another login.
            let same_login = self.calibration_draft.as_ref().is_some_and(|draft|
                self.calibration_device && draft.dirty()
                    && matches!(&draft.scope.target, ClassicCalibrationTarget::Device { .. })
                    && crate::offline_ui::session_owner(ctx.state) == Some(draft.scope.owner)
                    && ctx.state.launch_epoch == draft.scope.epoch);
            if same_login {
                let draft = self.calibration_draft.as_mut().unwrap();
                draft.failed = true;
                draft.held_slider = None;
                draft.armed = false;
                let mut preview = draft.staged;
                ui.add_enabled_ui(false, |ui| { calibration_ui(ui, t, &draft.scope.target, &mut preview, None, gyro, true); });
                if w::button(ui,t,Some(icons::RESTORE),t!("Discard"),w::Kind::Ghost,w::Size::Sm).clicked() {
                    self.calibration_draft = None;
                }
            } else {
                self.calibration_draft = None;
                // Show an explicitly global read-only preview, never a guessed
                // device setting, when no unique physical target can be proven.
                let target = ClassicCalibrationTarget::Global;
                let mut preview = ClassicCalibrationValues::read(&cfg, &target);
                ui.add_enabled_ui(false, |ui| { calibration_ui(ui, t, &target, &mut preview, None, gyro, false); });
            }
            return;
        };
        let current = ClassicCalibrationValues::read(&cfg, &scope.target);
        if self.calibration_draft.as_ref().is_none_or(|draft| draft.scope != scope || (!draft.dirty() && draft.before != current)) {
            self.calibration_draft = Some(ClassicCalibrationDraft::new(scope.clone(), current, frame));
        }
        let draft = self.calibration_draft.as_mut().unwrap();
        draft.observe(frame, visible);
        let conflicted = draft.before != current;
        if conflicted && draft.dirty() {
            draft.failed = true;
            draft.held_slider = None;
            draft.armed = false;
        }
        let ready = visible && draft.armed && !conflicted;
        if visible && !draft.armed && classic_calibration_neutral(ui) { draft.armed = true; }
        let name = pad.map(|p| p.name.as_str());
        let edit = ui.push_id(&scope, |ui| {
            let mut edit = ui.add_enabled_ui(ready, |ui| calibration_ui(ui, t, &scope.target,
                &mut draft.staged, name, gyro, draft.failed)).inner;
            if conflicted {
                ui.label(w::text(t!("Settings changed or could not be saved. Go back and reopen."),12.5,t.away));
            }
            if draft.failed || conflicted {
                edit.discard |= w::button(ui,t,Some(icons::RESTORE),t!("Discard"),w::Kind::Ghost,w::Size::Sm).clicked();
            }
            edit
        }).inner;
        if edit.discard {
            self.calibration_draft = None;
            ui.ctx().request_repaint();
            return;
        }
        if !ready || !draft.should_commit(&edit) { return; }
        let before = client::controller_settings();
        let valid = ClassicCalibrationValues::read(&before, &scope.target) == draft.before
            && classic_scope_current(ctx.state, &self.selected_controller, &scope)
            && classic_calibration_visible(ui);
        let mut next = before.clone();
        draft.staged.apply(&scope.target, &mut next);
        let result = if valid {
            crate::app::commit_controller_preferences(&before, next, ||
                classic_calibration_visible(ui) && classic_scope_current(ctx.state,&self.selected_controller,&scope))
        } else {
            Err(std::io::Error::other("calibration scope changed"))
        };
        if result.is_ok() && ClassicCalibrationValues::read(&client::controller_settings(),&scope.target) == draft.staged {
            self.calibration_draft = None;
        } else {
            draft.failed = true;
            draft.held_slider = None;
            ctx.toast(t!("Could not confirm saved calibration. Check the controller and try again."));
        }
        ui.ctx().request_repaint();
    }

    fn detected_controllers_ui(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        snapshot: &client::DetectionSnapshot,
        cfg: &ControllerSettings,
    ) {
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(w::text_semibold(t!("Detected controllers"), 16.0, t.text));
                if !snapshot.backend.is_empty() {
                    w::pill(ui, snapshot.backend, t.text_dim, t.raised);
                }
                let vpad_name = client::virtual_pad_backend();
                if client::virtual_pad_available() {
                    w::pill(ui, &format!("{vpad_name} virtual pad"), t.play, t.play.gamma_multiply(0.14));
                } else if vpad_name != "unsupported" {
                    w::pill(ui, &format!("{vpad_name} unavailable"), t.away, t.away.gamma_multiply(0.14));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        client::refresh_controllers();
                    }
                });
            });
            ui.add_space(6.0);

            self.selected_controller.refresh(snapshot.controllers.iter().map(|c| c.id.as_str()));
            if snapshot.controllers.is_empty() {
                w::panel(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(w::text(icons::CONTROLLER, 26.0, t.text_faint));
                        ui.vertical(|ui| {
                            ui.label(w::text_medium(t!("No controllers detected"), 14.0, t.text));
                            ui.add(
                                egui::Label::new(w::text(
                                    t!("Connect an Xbox, PlayStation, Switch Pro or generic gamepad via USB or Bluetooth."),
                                    12.5,
                                    t.text_dim,
                                ))
                                .wrap(),
                            );
                        });
                    });
                });
                if let Some(note) = &snapshot.note {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(w::text(i18n::tr_dyn(note), 12.0, t.away)).wrap());
                }
                return;
            }

            for (index, c) in snapshot.controllers.iter().enumerate() {
                let unique = ControllerSelection::unique(&c.id, snapshot.controllers.iter().map(|pad| pad.id.as_str()));
                let selected = unique && self.selected_controller.id.as_deref() == Some(c.id.as_str());
                let fill = if selected { w::active_fill(t) } else { t.raised };
                let stroke = if selected {
                    Stroke::new(1.5, t.accent)
                } else {
                    Stroke::new(1.0, t.border)
                };
                let frame = egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(t.corner_small())
                    .inner_margin(Margin::symmetric(12, 10));
                let mut picked = false;
                let mut action_left = f32::INFINITY;
                let resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(w::text(icons::CONTROLLER, 22.0, if selected { t.accent } else { t.text_dim }));
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(w::text_semibold(format!("#{} · {}", index + 1, c.name), 14.0, t.text));
                                let fam_label = family_label(c.family);
                                w::pill(ui, fam_label, t.accent, t.accent.gamma_multiply(0.14));
                                if cfg.families.is_enabled(c.family) {
                                    w::pill(ui, t!("Steam Input"), t.play, t.play.gamma_multiply(0.14));
                                } else {
                                    w::pill(ui, t!("Off globally"), t.text_faint, t.surface);
                                }
                            });
                            let status = controller_status_line(c);
                            ui.label(w::text(status, 12.0, t.text_dim));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !unique {
                                w::pill(ui, t!("Controller identity unavailable"), t.away, t.away.gamma_multiply(0.14));
                            } else {
                                if client::pads::haptics::diagnostic_pulse_allowed(c)
                                    && is_addressable_controller(&snapshot.controllers, c)
                                {
                                    let btn = ui.push_id(("controller-rumble", &c.id), |ui| {
                                        w::button(ui, t, None, t!("Vibrate"), w::Kind::Secondary, w::Size::Sm)
                                    }).inner;
                                    action_left = action_left.min(btn.rect.left());
                                    if btn.clicked() {
                                        client::trigger_test_rumble(&c.id);
                                    }
                                }
                                if selected {
                                    w::pill(ui, t!("Selected"), t.accent, t.accent.gamma_multiply(0.14));
                                } else {
                                    let btn = ui.push_id(("controller-select", &c.id), |ui| {
                                        w::button(ui, t, None, t!("Select"), w::Kind::Secondary, w::Size::Sm)
                                    }).inner;
                                    action_left = action_left.min(btn.rect.left());
                                    if btn.clicked() {
                                        picked = true;
                                    }
                                }
                            }
                        });
                    });
                });
                let row_id = ui.make_persistent_id(("controller-row", &c.id));
                let mut click_rect = resp.response.rect;
                if action_left.is_finite() {
                    click_rect.max.x = click_rect.max.x.min(action_left - 4.0);
                }
                if unique
                    && (picked
                        || (click_rect.width() > 0.0
                            && ui.interact(click_rect, row_id, Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()))
                {
                    self.selected_controller.pick(&c.id);
                }
                ui.add_space(6.0);
            }

            if let Some(note) = &snapshot.note {
                ui.add(egui::Label::new(w::text(i18n::tr_dyn(note), 12.0, t.away)).wrap());
            }
        });
    }

    fn test_inputs_ui(
        &self,
        ui: &mut Ui,
        t: &Theme,
        snapshot: &client::DetectionSnapshot,
        cal: &PadCalibration,
        gyro_availability: GyroAvailability,
    ) {
        let selected = selected_controller(&self.selected_controller, &snapshot.controllers);
        let rumble_target = resolve_rumble_target(
            &self.selected_controller,
            &snapshot.controllers,
            selected.is_some_and(|(_, pad)| client::pads::haptics::diagnostic_pulse_allowed(pad)),
        );

        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(w::text_semibold(t!("Test Device Inputs"), 16.0, t.text));
                if let Some((index, c)) = selected {
                    ui.label(w::text(format!("·  #{} · {}", index + 1, c.name), 13.0, t.text_dim));
                }
                if let Some(target_id) = rumble_target {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, None, t!("Vibrate"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            client::trigger_test_rumble(target_id);
                        }
                    });
                }
            });
            ui.add_space(6.0);

            let Some((_, c)) = selected else {
                let lost = self.selected_controller.disconnected && !snapshot.controllers.is_empty();
                let msg = if lost {
                    t!("The selected controller disconnected. Select a connected controller above to continue testing.")
                } else {
                    t!("Select a connected controller above to inspect live sticks, triggers, buttons and motion sensors.")
                };
                ui.add(egui::Label::new(w::text(msg, 13.0, if lost { t.away } else { t.text_dim })).wrap());
                return;
            };

            let live = &c.live;
            let b = |mask: u16| live.buttons & mask != 0;
            let nintendo = cal.nintendo_layout;

            ui.columns(3, |cols| {
                // Left stick + LB + LT
                cols[0].vertical_centered(|ui| {
                    trigger_bar(ui, t, "LT", live.raw_lt, live.lt, cal.trigger_threshold);
                    ui.add_space(6.0);
                    bumper_pill(ui, t, "LB", b(0x0100));
                    ui.add_space(10.0);
                    stick_pad(
                        ui,
                        t,
                        t!("Left stick"),
                        live.raw_lx,
                        live.raw_ly,
                        live.lx,
                        live.ly,
                        cal.left_deadzone,
                        b(0x0040),
                    );
                });

                // Center: D-pad, center buttons, face buttons diamond, extra buttons
                cols[1].vertical_centered(|ui| {
                    ui.label(w::caption_text(t, t!("BUTTONS & D-PAD")));
                    ui.add_space(6.0);
                    dpad_cross(ui, t, b(0x0001), b(0x0002), b(0x0004), b(0x0008));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let total_w = 172.0;
                        let pad = ((ui.available_width() - total_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        button_pill(ui, t, "View", b(0x0020));
                        button_pill(ui, t, "Guide", b(0x0400));
                        button_pill(ui, t, "Menu", b(0x0010));
                    });
                    ui.add_space(10.0);
                    let layout = FaceLayout::for_nintendo(nintendo);
                    let (south, east, west, north) = layout.diamond_state(live.buttons);
                    let (confirm, confirm_pos) = layout.confirm_hint();
                    let (cancel, cancel_pos) = layout.cancel_hint();
                    let arrow = |position| if position == "south" { "\u{2193}" } else { "\u{2192}" };
                    face_diamond(ui, t, south, east, west, north).on_hover_text(format!(
                        "{} {}: {}\n{} {}: {}", arrow(confirm_pos), confirm, t!("Confirm"),
                        arrow(cancel_pos), cancel, t!("Cancel"),
                    ));
                    if live.misc || live.touchpad || live.paddles.iter().any(|p| *p) {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if live.misc {
                                button_pill(ui, t, "Misc", true);
                            }
                            if live.touchpad {
                                button_pill(ui, t, "Touchpad", true);
                            }
                            for (i, on) in live.paddles.iter().enumerate() {
                                if *on {
                                    button_pill(ui, t, &format!("P{}", i + 1), true);
                                }
                            }
                        });
                    }
                });

                // Right stick + RB + RT
                cols[2].vertical_centered(|ui| {
                    trigger_bar(ui, t, "RT", live.raw_rt, live.rt, cal.trigger_threshold);
                    ui.add_space(6.0);
                    bumper_pill(ui, t, "RB", b(0x0200));
                    ui.add_space(10.0);
                    stick_pad(
                        ui,
                        t,
                        t!("Right stick"),
                        live.raw_rx,
                        live.raw_ry,
                        live.rx,
                        live.ry,
                        cal.right_deadzone,
                        b(0x0080),
                    );
                });
            });

            ui.add_space(10.0);
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !gyro_availability.is_available() {
                    let msg = gyro_availability
                        .unavailable_note()
                        .unwrap_or_else(|| t!("Motion sensors (gyro / accelerometer): not available on this controller."));
                    ui.add(egui::Label::new(w::text(msg, 12.5, t.text_dim)).wrap());
                } else if !cal.gyro_enabled {
                    ui.label(w::text(t!("Motion sensors are disabled in Calibration & Deadzones below."), 12.5, t.away));
                } else if !live.has_motion {
                    ui.label(w::text(t!("Waiting for motion data…"), 12.5, t.text_dim));
                } else {
                    ui.label(w::text_medium(t!("Motion sensors"), 13.0, t.text));
                    ui.add_space(4.0);
                    ui.columns(2, |cols| {
                        motion_axis_group(
                            &mut cols[0],
                            t,
                            t!("Gyroscope (rad/s)"),
                            live.gyro,
                            8.0,
                        );
                        motion_axis_group(
                            &mut cols[1],
                            t,
                            t!("Accelerometer (m/s²)"),
                            live.accel,
                            20.0,
                        );
                    });
                }
            });
        });
    }

    fn bindings_inspector_ui(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, families: &FamilyToggles) {
        let games = available_games(ctx);
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_semibold(t!("Per-game bindings"), 16.0, t.text));
            ui.add(
                egui::Label::new(w::text(
                    t!("Inspect Steam Input action sets or choose a controller configuration file for a game."),
                    12.5,
                    t.text_dim,
                ))
                .wrap(),
            );
            ui.add_space(8.0);

            if games.is_empty() {
                ui.label(w::text(t!("No games found in your library yet."), 13.0, t.text_dim));
                return;
            }

            let chooser = |ui: &mut Ui, selected: &mut Option<AppId>, label: &str| {
                egui::ComboBox::from_id_salt("ctrl-bindings-game")
                    .selected_text(label)
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for (id, name, _) in &games {
                            ui.selectable_value(selected, Some(*id), name);
                        }
                    });
            };
            let Some((app_id, app_name, install_dir)) = layout_target(&games, self.selected_app).cloned() else {
                let mut picked_app = self.selected_app;
                chooser(ui, &mut picked_app, t!("Game unavailable. Choose another game."));
                if picked_app != self.selected_app {
                    self.select_game(picked_app);
                }
                return;
            };
            self.selected_app = Some(app_id);

            let current_choice = client::app_binding(app_id);
            let need_refresh = self.inspected_app != Some(app_id)
                || self.inspected_choice.as_ref() != Some(&current_choice);

            if need_refresh {
                self.inspect_now(ctx, app_id, &install_dir, &current_choice);
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let mut picked_app = self.selected_app;
                chooser(ui, &mut picked_app, &app_name);
                if picked_app != self.selected_app {
                    self.select_game(picked_app);
                    return;
                }
                if editor_action_button(ui, t, Some(icons::REFRESH), t!("Refresh"), false).clicked() {
                    self.inspect_now(ctx, app_id, &install_dir, &current_choice);
                    if self.tab == BindingsTab::Community {
                        self.query_community(ctx, app_id, true);
                    }
                }
                if editor_action_button(ui, t, Some(icons::SLIDERS), t!("Game Properties…"), false).clicked() {
                    ctx.act(Action::Navigate { page: "library".into(), arg: Some(format!("props:{app_id}")) });
                }
                if editor_action_button(ui, t, Some(icons::FOLDER), t!("Aurora bindings folder"), false).clicked() {
                    let account = (ctx.state.steam_id & 0xFFFF_FFFF) as u32;
                    let dir = client::managed_bindings_dir(account, app_id);
                    let _ = std::fs::create_dir_all(&dir);
                    local::open_folder(&dir);
                }
            });

            if self.selected_app != Some(app_id) {
                return;
            }
            ui.add_space(8.0);
            let current_override = SteamInputOverride::from_raw(client::app_controller(app_id));
            let override_decision = resolve_game_steam_input(current_override, families);
            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    ui.label(w::text_semibold(t!("Steam Input"), 13.0, t.text));
                    for mode in SteamInputOverride::ALL {
                        if w::chip(ui, t, mode.label(), current_override == mode).clicked() && current_override != mode {
                            client::set_app_controller(app_id, mode.to_raw());
                        }
                    }
                });
                ui.add_space(4.0);
                let status = game_steam_input_status(current_override, families);
                let color = if override_decision.enabled { t.text_dim } else { t.away };
                ui.add(egui::Label::new(w::text(status, 12.0, color)).wrap());
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                let tabs = [
                    (BindingsTab::Configuration, icons::CONTROLLER, t!("Configuration")),
                    (BindingsTab::Community, icons::USERS, t!("Community Layouts")),
                    (BindingsTab::Editor, icons::SLIDERS, t!("Edit Layout")),
                ];
                for (tab, icon, label) in tabs {
                    let kind = if self.tab == tab { w::Kind::Primary } else { w::Kind::Secondary };
                    if w::button(ui, t, Some(icon), label, kind, w::Size::Sm).clicked() {
                        self.tab = tab;
                    }
                }
            });

            ui.add_space(8.0);
            match self.tab {
                BindingsTab::Configuration => {
                    self.bindings_config_tab(ui, t, ctx, app_id, &install_dir, &current_choice);
                }
                BindingsTab::Community => {
                    self.bindings_community_tab(ui, t, ctx, app_id, &current_choice);
                }
                BindingsTab::Editor => {
                    self.bindings_editor_tab(ui, t, ctx, app_id, &install_dir);
                }
            }
        });
    }

    fn bindings_config_tab(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        app_id: AppId,
        install_dir: &PathBuf,
        current_choice: &BindingChoice,
    ) {
        let Some(report) = self.report.clone() else { return };

        let mut picked = current_choice.clone();
        let mut confirmed = false;
        let chosen_label = choice_label(&picked, &report);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            ui.label(w::text_medium(t!("Configuration:"), 13.0, t.text));
            egui::ComboBox::from_id_salt(("ctrl-bindings-cfg", app_id))
                .selected_text(chosen_label)
                .width(290.0)
                .show_ui(ui, |ui| {
                    confirmed |= ui.selectable_value(&mut picked, BindingChoice::Auto, t!("Automatic (default)")).clicked();
                    let has_templates = report.available.iter().any(|o| o.origin == BindingOrigin::Template);
                    if has_templates {
                        ui.separator();
                        ui.label(w::caption_text(t, t!("TEMPLATES")));
                        for opt in report.available.iter().filter(|o| o.origin == BindingOrigin::Template) {
                            confirmed |= ui.selectable_value(&mut picked, opt.choice.clone(), option_label(opt)).clicked();
                        }
                    }
                    let has_others = report.available.iter().any(|o| o.origin != BindingOrigin::Template);
                    if has_others {
                        ui.separator();
                        ui.label(w::caption_text(t, t!("GAME & SAVED LAYOUTS")));
                        for opt in report.available.iter().filter(|o| o.origin != BindingOrigin::Template) {
                            confirmed |= ui.selectable_value(&mut picked, opt.choice.clone(), option_label(opt)).clicked();
                        }
                    }
                });
            if w::button(ui, t, Some(icons::FOLDER), t!("Browse .vdf…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                if let Some(path) = rfd::FileDialog::new().add_filter("Steam Input VDF", &["vdf"]).pick_file() {
                    if client::read_layout(&path).is_ok() {
                        picked = BindingChoice::LocalFile(path);
                        confirmed = true;
                    } else {
                        ctx.toast(t!("That file does not look like a Steam Input controller configuration."));
                    }
                }
            }
            if w::button(ui, t, Some(icons::SLIDERS), t!("Edit Layout"), w::Kind::Secondary, w::Size::Sm).clicked() {
                if !self.has_layout_draft(app_id) {
                    self.load_editor_from_active(app_id, &report);
                }
                self.tab = BindingsTab::Editor;
            }
            if let Some(path) = report.active_path.as_ref() {
                if w::button(ui, t, Some(icons::EXTERNAL), t!("Open"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    let _ = open::that(path);
                }
            } else if let Some(dir) = report.config_dir.as_ref() {
                if w::button(ui, t, Some(icons::FOLDER), t!("Open folder"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    let _ = std::fs::create_dir_all(dir);
                    local::open_folder(dir);
                }
            }
            if *current_choice != BindingChoice::Auto
                && w::button(ui, t, Some(icons::RESTORE), t!("Reset"), w::Kind::Ghost, w::Size::Sm).clicked()
            {
                picked = BindingChoice::Auto;
            }
        });

        let binding_changed = picked != *current_choice;

        ui.add_space(8.0);
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if self.inspector_loading {
                    ui.spinner();
                }
                if report.active_source.is_empty() {
                    ui.label(w::text(
                        t!("No native Steam Input manifest found — choose a Template, Community Layout, or create a custom binding."),
                        13.0,
                        t.text_dim,
                    ));
                } else {
                    let source = template_display_title(&report.active_choice, &report.active_source);
                    ui.label(w::text_medium(t!("Active source: {source}", source = source), 13.0, t.text));
                }
                if !report.active_controller_type.is_empty() {
                    w::pill(ui, &report.active_controller_type, t.accent, t.accent.gamma_multiply(0.14));
                }
            });

            if let Some(doc) = &report.document {
                let legacy = doc.legacy_map();
                if !legacy.0.is_empty() {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(t.surface)
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(w::text_semibold(t!("Controller remappings"), 13.5, t.text));
                                w::pill(ui, t!("Legacy / Template"), t.text_dim, t.raised);
                            });
                            ui.add_space(4.0);
                            for (ctrl, outs) in legacy.0.iter().take(20) {
                                let labels: Vec<String> = outs.iter().map(Output::display_label).collect();
                                ui.horizontal(|ui| {
                                    ui.label(w::text(ctrl.name(), 12.0, t.text_dim).monospace());
                                    ui.label(w::text("→", 12.0, t.text_faint));
                                    ui.label(w::text(labels.join(", "), 12.0, t.text));
                                });
                            }
                            if legacy.0.len() > 20 {
                                ui.label(w::text(t!("and {n} more bindings", n = legacy.0.len() - 20), 11.5, t.text_faint));
                            }
                        });
                }
            }

            if !report.action_sets.is_empty() {
                ui.add_space(8.0);
                for set in &report.action_sets {
                    egui::Frame::new()
                        .fill(t.surface)
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let heading = if set.title.is_empty() || set.title.starts_with('#') {
                                    &set.name
                                } else {
                                    &set.title
                                };
                                ui.label(w::text_semibold(heading, 13.5, t.text));
                                let badge = if set.is_layer { t!("Action layer") } else { t!("Action set") };
                                w::pill(ui, badge, t.text_dim, t.raised);
                            });
                            if set.bindings.is_empty() {
                                ui.label(w::text(t!("No mapped game actions in this set."), 12.0, t.text_faint));
                            } else {
                                ui.add_space(4.0);
                                for (source, input, acts) in set.bindings.iter().take(16) {
                                    ui.horizontal(|ui| {
                                        ui.label(w::text(format!("{source} · {input}"), 12.0, t.text_dim).monospace());
                                        ui.label(w::text("→", 12.0, t.text_faint));
                                        ui.label(w::text(acts.join(", "), 12.0, t.text));
                                    });
                                }
                                if set.bindings.len() > 16 {
                                    ui.label(w::text(t!("and {n} more bindings", n = set.bindings.len() - 16), 11.5, t.text_faint));
                                }
                            }
                        });
                    ui.add_space(6.0);
                }
            }
        });

        // Re-selecting the current option is an explicit preference too.
        // Cancel the stale apply without writing an unchanged layout.
        if confirmed || binding_changed {
            self.supersede_download(app_id);
        }
        if binding_changed {
            client::set_app_binding(app_id, picked.clone());
            self.layout_changed(app_id);
            self.inspect_now(ctx, app_id, install_dir, &picked);
        }
    }

    fn retire_community_preview(&mut self, app_id: AppId) {
        if self.downloading_req.is_some_and(|(req, _)| req.app_id == app_id) {
            if let Some(ticket) = self.download_ticket.as_ref() {
                ticket.retire_preview();
            }
            self.clear_download();
        }
    }

    fn query_community(&mut self, ctx: &Ctx, app_id: AppId, reset: bool) {
        if reset {
            self.retire_community_preview(app_id);
            self.community_items.clear();
            self.community_next = None;
            self.community_error = None;
        }
        self.community_app = Some(app_id);
        // Refresh can fail locally while a previous page is still in flight.
        self.community_req = None;
        if ctx.state.phase != client::state::Phase::LoggedIn || ctx.state.link != client::Link::Online {
            self.community_loading = false;
            self.community_error = Some(t!("Sign in and go online to browse Community Layouts.").to_string());
            return;
        }
        let account = (ctx.state.steam_id & 0xFFFF_FFFF) as u32;
        let key = self.next_request(account, app_id);
        let cursor = if reset { None } else { self.community_next.clone() };
        self.community_req = Some(key);
        self.community_loading = true;
        ctx.send(Command::QueryControllerLayouts { key, cursor });
    }

    fn bindings_community_tab(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        app_id: AppId,
        current_choice: &BindingChoice,
    ) {
        if self.community_app != Some(app_id) {
            self.query_community(ctx, app_id, true);
        }

        editor_workspace_frame(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(w::text_semibold(t!("Community Layouts"), 14.0, t.text));
                if self.community_loading {
                    ui.spinner();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if editor_action_button(ui, t, Some(icons::REFRESH), t!("Refresh"), false).clicked() {
                        self.query_community(ctx, app_id, true);
                    }
                });
            });
            ui.add_space(8.0);

            if let Some(err) = &self.community_error {
                ui.add(egui::Label::new(w::text(err, 12.5, t.away)).wrap());
                ui.add_space(6.0);
            }

            if self.community_items.is_empty() {
                if !self.community_loading && self.community_error.is_none() {
                    ui.label(w::text(t!("No community controller layouts found for this game yet."), 13.0, t.text_dim));
                }
                return;
            }

            let mut reviewed = None;
            for item in &self.community_items {
                let active = *current_choice == BindingChoice::Community(item.id);
                let busy = self.downloading_req.is_some_and(|(req, id)| req.app_id == app_id && id == item.id);
                let version = item.download_version();
                ui.push_id((app_id, item.id, version), |ui| {
                egui::Frame::new()
                    .fill(if active { w::active_fill(t) } else { t.surface })
                    .stroke(Stroke::new(1.0, if active { t.accent } else { editor_button_border(t) }))
                    .corner_radius(t.corner_small())
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let title = if item.title.is_empty() {
                                        t!("Workshop #{id}", id = item.id)
                                    } else {
                                        item.title.clone()
                                    };
                                    ui.label(w::text_semibold(title, 13.5, t.text));
                                    if !item.controller_type.is_empty() {
                                        w::pill(ui, &item.controller_type, t.accent, t.accent.gamma_multiply(0.14));
                                    }
                                });
                                let persona = ctx.state.persona(item.author);
                                let author = if persona.name.is_empty() {
                                    format!("#{}", item.author)
                                } else {
                                    persona.name
                                };
                                let stats = format!(
                                    "{author}  ·  ▲ {}  ▼ {}  ·  {}",
                                    item.votes_up,
                                    item.votes_down,
                                    t!("{n} uses", n = item.sessions),
                                );
                                ui.label(w::text(stats, 11.5, t.text_dim));
                                if !item.description.is_empty() {
                                    ui.add(egui::Label::new(w::text(&item.description, 12.0, t.text_dim)).wrap());
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if active {
                                    w::pill(ui, t!("Active"), t.play, t.play.gamma_multiply(0.14));
                                } else if busy {
                                    ui.spinner();
                                } else if let Some(version) = version {
                                    if w::button(ui, t, None, t!("Download & Apply"), w::Kind::Primary, w::Size::Sm).clicked() {
                                        reviewed = Some((item.id, version));
                                    }
                                } else {
                                    w::pill(ui, t!("Unavailable"), t.text_dim, t.surface);
                                }
                            });
                        });
                    });
                });
                ui.add_space(6.0);
            }

            if self.community_next.is_some()
                && !self.community_loading
                && editor_action_button(ui, t, None, t!("Load more"), false).clicked()
            {
                self.query_community(ctx, app_id, false);
                return; // a paging edge cannot also arm the previous card
            }

            if let Some((id, version)) = reviewed {
                if ctx.state.phase != client::state::Phase::LoggedIn
                    || ctx.state.link != client::Link::Online
                    || ctx.state.steam_id == 0
                {
                    self.community_error = Some(t!("Sign in and go online to browse Community Layouts.").to_string());
                } else {
                    let account = model::account_id(ctx.state.steam_id);
                    let key = self.next_request(account, app_id);
                    let ticket = self.community_items.iter().find(|row| row.id == id && row.download_version() == Some(version))
                        .and_then(|row| client::CommunityDownload::capture(key, row, ctx.state.steam_id, ctx.state.launch_epoch));
                    if let Some(ticket) = ticket {
                        if let Some(old) = self.download_ticket.as_ref() {
                            old.retire_preview();
                        }
                        self.downloading_req = Some((key, id));
                        self.download_ticket = Some(ticket.clone());
                        ctx.send(Command::DownloadControllerLayout { ticket });
                    }
                }
            }
        });
    }

    fn load_editor_from_active(&mut self, app_id: AppId, report: &InputConfigReport) {
        let doc = report.document.clone().unwrap_or_else(LayoutDocument::automatic);
        self.editor_title = doc.title().unwrap_or("Custom Layout").to_string();
        self.editor_doc = Some(doc);
        self.editor_app = Some(app_id);
        self.editor_selected.get_or_insert(Control::A);
        self.editor_dirty = false;
        self.editor_review=None;
    }

    fn bindings_editor_tab(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        ctx: &mut Ctx,
        app_id: AppId,
        install_dir: &PathBuf,
    ) {
        if self.editor_app != Some(app_id) || self.editor_doc.is_none() {
            if let Some(report) = self.report.clone().filter(|r| r.app_id == app_id) {
                self.load_editor_from_active(app_id, &report);
            } else {
                self.editor_doc = Some(LayoutDocument::automatic());
                self.editor_title = "Custom Layout".into();
                self.editor_app = Some(app_id);
                self.editor_selected = Some(Control::A);
                self.editor_dirty = false;
            }
        }

        let account = (ctx.state.steam_id & 0xFFFF_FFFF) as u32;
        if !self.editor_dirty {
            self.editor_review=Some((ctx.state.steam_id,app_id,client::ActionSetSummary::selection_revision(app_id),client::app_binding(app_id)));
        }
        editor_workspace_frame(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Start-from template strip
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                ui.label(w::text_semibold(t!("Start from:"), 12.5, t.text_dim));
                if editor_action_button(ui, t, None, t!("Automatic"), false).clicked() {
                    self.editor_doc = Some(LayoutDocument::automatic());
                    self.editor_title = "Custom Layout".into();
                    self.editor_dirty = true;
                }
                for tmpl in BuiltInTemplate::ALL {
                    let choice = BindingChoice::Template(TemplateChoice::BuiltIn(tmpl));
                    let label = builtin_template_short_label(tmpl);
                    if editor_action_button(ui, t, None, label, false).clicked() {
                        if let Some(doc) = client::binding_document(&choice, &ctx.local.steam_root, account, app_id) {
                            self.editor_title = format!("{} (Custom)", doc.title().unwrap_or(label));
                            self.editor_doc = Some(doc);
                            self.editor_dirty = true;
                        }
                    }
                }
                if let Some(report) = self.report.clone()
                    && report.document.is_some()
                    && editor_action_button(ui, t, Some(icons::RESTORE), t!("Active layout"), false).clicked()
                {
                    self.load_editor_from_active(app_id, &report);
                }
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(w::text_medium(t!("Layout name:"), 13.0, t.text));
                if ui.add(egui::TextEdit::singleline(&mut self.editor_title).desired_width(280.0)).changed() {
                    self.editor_dirty = true;
                }
            });
            ui.add_space(12.0);

            let Some(mut doc) = self.editor_doc.clone() else { return };
            let legacy = doc.legacy_map();
            let native_actions = doc.native_actions();
            let selected = self.editor_selected.unwrap_or(Control::A);

            ui.columns(2, |cols| {
                // Left pane: all physical controller inputs at full height (no nested scroll)
                editor_section_card(t).show(&mut cols[0], |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(w::caption_text(t, t!("SELECT A CONTROL TO REMAP")));
                    ui.add_space(8.0);
                    let groups: &[(&str, &[Control])] = &[
                        (t!("Face buttons"), &[Control::A, Control::B, Control::X, Control::Y]),
                        (t!("Bumpers & Triggers"), &[Control::LB, Control::RB, Control::LT, Control::RT]),
                        (
                            t!("D-pad & Menu"),
                            &[Control::Up, Control::Down, Control::Left, Control::Right, Control::Start, Control::Back],
                        ),
                        (
                            t!("Left stick"),
                            &[
                                Control::LeftStick,
                                Control::L3,
                                Control::LeftStickUp,
                                Control::LeftStickDown,
                                Control::LeftStickLeft,
                                Control::LeftStickRight,
                            ],
                        ),
                        (
                            t!("Right stick"),
                            &[
                                Control::RightStick,
                                Control::R3,
                                Control::RightStickUp,
                                Control::RightStickDown,
                                Control::RightStickLeft,
                                Control::RightStickRight,
                            ],
                        ),
                        (t!("Back paddles & Gyro"), &[Control::L4, Control::R4, Control::L5, Control::R5, Control::Gyro]),
                    ];
                    for (idx, (heading, ctrls)) in groups.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(8.0);
                        }
                        ui.label(w::text_semibold(*heading, 12.0, t.text_dim));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for &c in *ctrls {
                                let is_sel = selected == c;
                                let mapped = legacy.0.get(&c).and_then(|v| v.first()).map(Output::display_label);
                                if editor_control_tile(ui, t, c.name(), mapped.as_deref(), is_sel).clicked() {
                                    self.editor_selected = Some(c);
                                }
                            }
                        });
                    }
                });

                // Right pane: output target picker for the selected control (full height, no nested scroll)
                editor_section_card(t).show(&mut cols[1], |ui| {
                    ui.set_width(ui.available_width());
                    let current_out = legacy
                        .0
                        .get(&selected)
                        .and_then(|v| v.first())
                        .cloned()
                        .unwrap_or_else(|| default_output_for(selected));
                    let has_override = legacy.0.contains_key(&selected);

                    ui.label(w::caption_text(t, t!("REMAP TARGET")));
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(w::active_fill(t))
                        .stroke(Stroke::new(1.0, t.accent.gamma_multiply(0.55)))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(w::text_bold(
                                t!("{control} → {target}", control = selected.name(), target = current_out.display_label()),
                                14.5,
                                t.text,
                            ));
                        });
                    ui.add_space(8.0);

                    let mut chosen_out: Option<Output> = None;
                    let mut clear_override = false;

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        if editor_action_button(
                            ui,
                            t,
                            None,
                            t!("Unassigned"),
                            current_out == Output::Unassigned && has_override,
                        )
                        .clicked()
                        {
                            chosen_out = Some(Output::Unassigned);
                        }
                        if editor_action_button(ui, t, Some(icons::RESTORE), t!("Default"), !has_override).clicked() {
                            clear_override = true;
                        }
                    });
                    ui.add_space(10.0);

                    if selected.vector() {
                        ui.label(w::text_semibold(t!("Analog / Pointer output"), 12.0, t.text_dim));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for out in [Output::Pad(Control::LeftStick), Output::Pad(Control::RightStick), Output::MouseMove] {
                                if editor_keycap(ui, t, &out.display_label(), current_out == out, 88.0).clicked() {
                                    chosen_out = Some(out);
                                }
                            }
                        });
                    } else {
                        ui.label(w::text_semibold(t!("Gamepad button / trigger"), 12.0, t.text_dim));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for &c in Control::ALL.iter().filter(|c| c.pad_output() && !c.vector()) {
                                let out = Output::Pad(c);
                                if editor_keycap(ui, t, c.name(), current_out == out, 42.0).clicked() {
                                    chosen_out = Some(out);
                                }
                            }
                        });
                        ui.add_space(10.0);

                        ui.label(w::text_semibold(t!("Mouse"), 12.0, t.text_dim));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for out in [
                                Output::MouseButton(1),
                                Output::MouseButton(2),
                                Output::MouseButton(3),
                                Output::MouseButton(4),
                                Output::MouseButton(5),
                                Output::Wheel(1),
                                Output::Wheel(-1),
                            ] {
                                if editor_keycap(ui, t, &out.display_label(), current_out == out, 64.0).clicked() {
                                    chosen_out = Some(out);
                                }
                            }
                        });
                        ui.add_space(10.0);

                        ui.label(w::text_semibold(t!("Keyboard"), 12.0, t.text_dim));
                        ui.add_space(4.0);
                        for (sub, keys) in [
                            (t!("Letters"), EDITOR_KEYS_LETTERS),
                            (t!("Modifiers & Navigation"), EDITOR_KEYS_MODIFIERS),
                            (t!("Numbers"), EDITOR_KEYS_NUMBERS),
                            (t!("Function keys"), EDITOR_KEYS_FUNCTION),
                        ] {
                            ui.label(w::text(sub, 11.0, t.text_faint));
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                                for &vk in keys {
                                    let out = Output::Key(vk);
                                    if editor_keycap(ui, t, &client::controller_key_name(vk), current_out == out, 36.0)
                                        .clicked()
                                    {
                                        chosen_out = Some(out);
                                    }
                                }
                            });
                            ui.add_space(6.0);
                        }

                        if !native_actions.is_empty() {
                            ui.add_space(4.0);
                            ui.label(w::text_semibold(t!("Game actions"), 12.0, t.text_dim));
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                for (set, act) in native_actions.iter().take(32) {
                                    let out = Output::Native(set.clone(), act.clone());
                                    if editor_keycap(ui, t, &format!("{set} · {act}"), current_out == out, 64.0).clicked() {
                                        chosen_out = Some(out);
                                    }
                                }
                            });
                        }
                    }

                    if clear_override {
                        doc.clear_binding(selected);
                        self.editor_dirty = true;
                    } else if let Some(out) = chosen_out {
                        doc.set_binding(selected, &out);
                        self.editor_dirty = true;
                    }
                });
            });

            doc.set_title(&self.editor_title);
            self.editor_doc = Some(doc.clone());

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if w::button(ui,t,Some(icons::CONTROLLER),t!("Save layout"),w::Kind::Primary,w::Size::Sm).clicked() {
                    let review=self.editor_review.clone();
                    if let Some((owner,game,revision,old))=review.filter(|r|r.0==ctx.state.steam_id && r.1==app_id
                        && r.0!=0 && r.2==client::ActionSetSummary::selection_revision(app_id)
                        && r.3==client::app_binding(app_id) && ctx.state.phase==client::state::Phase::LoggedIn
                        && ctx.state.playing!=Some(app_id) && ctx.state.launching!=Some(app_id)) {
                        let _=(owner,game);
                        match client::save_custom_layout(account,app_id,&doc) {
                            Ok(choice) if client::select_saved_custom_checked(account,app_id,revision,&old,&choice,&ctx.local.steam_root,&doc)=>{
                                self.editor_dirty=false;self.supersede_download(app_id);
                                self.inspect_now(ctx,app_id,install_dir,&choice);
                                ctx.toast(t!("Layout saved locally. Preference selected for next launch."));
                            }
                            Ok(_)=>ctx.toast(t!("Layout saved locally, but selection changed. Draft kept.")),
                            Err(err)=>ctx.toast(t!("Could not save layout: {err}",err=err)),
                        }
                    } else {ctx.toast(t!("Settings changed or could not be saved. Go back and reopen."));}
                }
                if editor_action_button(ui, t, Some(icons::FOLDER), t!("Export .vdf…"), false).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name(format!("aurora_{app_id}.vdf"))
                        .add_filter("Steam Input VDF", &["vdf"])
                        .save_file()
                    {
                        match std::fs::write(&path, doc.write()) {
                            Ok(()) => ctx.toast(t!("Exported controller layout.")),
                            Err(err) => ctx.toast(t!("Could not export layout: {err}", err = err)),
                        }
                    }
                }
                if self.editor_dirty {
                    w::pill(ui, t!("Unsaved changes"), t.away, t.away.gamma_multiply(0.14));
                }
            });
        });
    }

    fn inspect_now(&mut self, ctx: &Ctx, app_id: AppId, install_dir: &PathBuf, choice: &BindingChoice) {
        let account = (ctx.state.steam_id & 0xFFFF_FFFF) as u32;
        self.report = Some(std::sync::Arc::new(client::inspect_input_config_local(
            &ctx.local.steam_root, account, app_id, install_dir,
        )));
        self.inspected_app = Some(app_id);
        self.inspected_choice = Some(choice.clone());
        if ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.link == client::Link::Online
            && let Some(key) = next_inspection_request(account, app_id)
        {
            self.inspect_req = Some(key);
            self.inspector_loading = true;
            ctx.send(Command::InspectInputConfig { key, install_dir: install_dir.clone() });
        } else {
            self.inspect_req = None;
            self.inspector_loading = false;
        }
    }
}

fn steam_input_families_ui(ui: &mut Ui, t: &Theme, cfg: &mut ControllerSettings) {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(w::text_semibold(t!("Steam Input"), 16.0, t.text));
        ui.add(
            egui::Label::new(w::text(
                t!("Choose which controller families Aurora handles through Steam Input and translates for games that expect Xbox controllers."),
                12.5,
                t.text_dim,
            ))
            .wrap(),
        );
        ui.add_space(8.0);
        switch(
            ui,
            t,
            t!("Enable Steam Input for Xbox controllers"),
            t!("Use Aurora's Steam Input action mapping for Xbox controllers when a game uses Steam Input."),
            &mut cfg.families.xbox,
        );
        switch(
            ui,
            t,
            t!("Enable Steam Input for PlayStation controllers"),
            t!("Read DualShock and DualSense controllers (including gyro) and expose them to games."),
            &mut cfg.families.playstation,
        );
        switch(
            ui,
            t,
            t!("Enable Steam Input for Switch Pro controllers"),
            t!("Read Nintendo Switch Pro and Joy-Con controllers and expose them to games."),
            &mut cfg.families.switch_pro,
        );
        switch(
            ui,
            t,
            t!("Enable Steam Input for generic controllers"),
            t!("Read DirectInput and third-party gamepads as Xbox-style controllers."),
            &mut cfg.families.generic,
        );
    });
}

fn calibration_ui(
    ui: &mut Ui, t: &Theme, target: &ClassicCalibrationTarget,
    values: &mut ClassicCalibrationValues, device_name: Option<&str>, gyro: GyroAvailability,
    failed: bool,
) -> ClassicCalibrationEdit {
    let gyro_available = gyro.is_available();
    let mut edit = ClassicCalibrationEdit::default();
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(w::text_semibold(t!("Calibration & Deadzones"), 16.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::RESTORE), t!("Reset to defaults"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    let before = *values;
                    values.set(target, PadCalibration::default());
                    edit.changed |= *values != before;
                }
            });
        });
        if matches!(target, ClassicCalibrationTarget::Device { .. }) {
            let mut use_custom = values.device.is_some();
            let before = use_custom;
            let name = device_name.unwrap_or(t!("Controller"));
            let desc = t!("Override deadzones and trigger thresholds only for {name}.", name = name);
            ui.add_space(6.0);
            switch(ui, t, t!("Per-controller calibration"), &desc, &mut use_custom);
            if use_custom != before {
                values.device = if use_custom { Some(values.global.clamped()) } else { None };
                edit.changed = true;
            }
        } else {
            ui.label(w::text(t!("Use global calibration"), 12.5, t.text_dim));
        }
        // A direct edit in the controller scope creates an explicit override.
        // Switching the override off alone does not copy or reset global values.
        let mut cal = values.effective(target);
        let original = cal;
        ui.add_space(8.0);
        egui::Grid::new("controller-calibration-grid")
            .num_columns(2).spacing(vec2(24.0, 10.0))
            .show(ui, |ui| {
                ui.label(w::text_medium(t!("Left stick deadzone"), 13.5, t.text));
                edit.slider(ui.add(egui::Slider::new(&mut cal.left_deadzone, 0.0..=0.50)
                    .step_by(0.01).custom_formatter(|v, _| format!("{:.0}%", v * 100.0))));
                ui.end_row();
                ui.label(w::text_medium(t!("Right stick deadzone"), 13.5, t.text));
                edit.slider(ui.add(egui::Slider::new(&mut cal.right_deadzone, 0.0..=0.50)
                    .step_by(0.01).custom_formatter(|v, _| format!("{:.0}%", v * 100.0))));
                ui.end_row();
                ui.label(w::text_medium(t!("Trigger threshold"), 13.5, t.text));
                edit.slider(ui.add(egui::Slider::new(&mut cal.trigger_threshold, 0.0..=0.50)
                    .step_by(0.01).custom_formatter(|v, _| format!("{:.0}%", v * 100.0))));
                ui.end_row();
                ui.label(w::text_medium(t!("Gyro sensitivity"), 13.5, t.text));
                edit.slider(ui.add_enabled(gyro_available && cal.gyro_enabled,
                    egui::Slider::new(&mut cal.gyro_sensitivity, 0.1..=4.0)
                        .step_by(0.05).custom_formatter(|v, _| format!("{v:.2}\u{00d7}"))));
                ui.end_row();
            });
        ui.add_space(10.0);
        if gyro_available {
            switch(ui, t, t!("Enable gyroscope & motion sensors"),
                t!("Forward controller gyro and accelerometer data to games that request motion."), &mut cal.gyro_enabled);
        } else {
            let note = gyro.unavailable_note()
                .unwrap_or_else(|| t!("Motion sensors (gyro / accelerometer): not available on this controller."));
            ui.add_enabled_ui(false, |ui| {
                let mut shown = false;
                switch(ui, t, t!("Enable gyroscope & motion sensors"), note, &mut shown);
            });
        }
        // This toggles the edited calibration scope, not diagnostic admission
        // or the separate globally configured UI haptic strength.
        let rumble_scope = if matches!(target, ClassicCalibrationTarget::Device { .. }) {
            if values.device.is_some() { t!("Per-controller calibration") } else { t!("Use global calibration") }
        } else { t!("Global settings") };
        switch(ui,t,t!("Game rumble"), rumble_scope, &mut cal.rumble_enabled);
        switch(ui,t,t!("Use Nintendo button layout"),
            t!("Swap A/B and X/Y face buttons to match Nintendo Switch controller labels."),&mut cal.nintendo_layout);
        if cal != original {
            values.set(target, cal);
            edit.changed = true;
        }
        if failed {
            ui.label(w::text(t!("Could not confirm saved calibration. Check the controller and try again."), 12.5,t.away));
            edit.retry = w::button(ui,t,None,t!("Retry"),w::Kind::Secondary,w::Size::Sm).clicked();
        }
    });
    edit
}

fn family_label(f: ControllerFamily) -> &'static str {
    match f {
        ControllerFamily::Xbox => t!("Xbox"),
        ControllerFamily::PlayStation => t!("PlayStation"),
        ControllerFamily::SwitchPro => t!("Switch Pro"),
        ControllerFamily::Generic => t!("Generic"),
    }
}

fn controller_status_line(c: &DetectedController) -> String {
    let slot = match c.slot {
        Some(s) => t!("Slot {n}", n = s + 1),
        None => t!("Standby").to_string(),
    };
    let conn = match c.connection {
        ConnectionKind::Wired => t!("Wired"),
        ConnectionKind::Wireless => t!("Wireless"),
        ConnectionKind::Unknown => t!("Connected"),
    };
    let mut parts = vec![slot, conn.to_string()];
    if let Some(pct) = c.battery_percent {
        parts.push(t!("Battery {pct}%", pct = pct));
    }
    if c.vendor_id != 0 || c.product_id != 0 {
        parts.push(format!("{:04X}:{:04X}", c.vendor_id, c.product_id));
    }
    parts.join("  ·  ")
}

const EDITOR_KEYS_LETTERS: &[u16] = &[
    b'W' as u16, b'A' as u16, b'S' as u16, b'D' as u16,
    b'E' as u16, b'R' as u16, b'F' as u16, b'Q' as u16,
    b'C' as u16, b'V' as u16, b'G' as u16, b'X' as u16,
    b'Z' as u16, b'T' as u16, b'I' as u16, b'M' as u16,
];

const EDITOR_KEYS_MODIFIERS: &[u16] = &[
    0x20, 0x10, 0x11, 0x12, 0x09, 0x0D, 0x1B, 0x08,
    0x26, 0x28, 0x25, 0x27,
];

const EDITOR_KEYS_NUMBERS: &[u16] = &[
    b'1' as u16, b'2' as u16, b'3' as u16, b'4' as u16, b'5' as u16,
    b'6' as u16, b'7' as u16, b'8' as u16, b'9' as u16, b'0' as u16,
];

const EDITOR_KEYS_FUNCTION: &[u16] = &[
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B,
];

fn editor_button_border(t: &Theme) -> egui::Color32 {
    w::mix(t.border, t.text_faint, 0.45)
}

fn editor_workspace_frame(t: &Theme) -> egui::Frame {
    egui::Frame::new()
        .fill(t.chrome)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner_small())
        .inner_margin(Margin::same(14))
}

fn editor_section_card(t: &Theme) -> egui::Frame {
    egui::Frame::new()
        .fill(t.surface)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner_small())
        .inner_margin(Margin::same(12))
}

fn editor_action_button(ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str, selected: bool) -> egui::Response {
    let text = match icon {
        Some(i) => format!("{i}  {label}"),
        None => label.to_string(),
    };
    editor_keycap(ui, t, &text, selected, 0.0)
}

fn editor_keycap(ui: &mut Ui, t: &Theme, label: &str, selected: bool, min_width: f32) -> egui::Response {
    let font = if selected { w::font_semibold(12.5) } else { w::font_medium(12.5) };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, egui::Color32::PLACEHOLDER);
    let width = (galley.size().x + 20.0).max(min_width);
    let height = 30.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.10);
        let pressed = resp.is_pointer_button_down_on();
        let base_fill = w::mix(t.raised, t.surface_hover, 0.28);
        let mut fill = if selected {
            w::mix(t.accent, egui::Color32::WHITE, hover * 0.08)
        } else {
            w::mix(base_fill, t.surface_hover, hover)
        };
        if pressed {
            fill = w::mix(fill, egui::Color32::BLACK, 0.12);
        }
        let border = if selected {
            t.accent
        } else {
            w::mix(editor_button_border(t), t.accent, hover * 0.7)
        };
        let fg = if selected { t.on_accent } else { t.text };
        let radius = CornerRadius::same(6);
        let p = ui.painter();
        p.rect_filled(rect, radius, fill);
        p.rect_stroke(rect, radius, Stroke::new(if selected { 1.4 } else { 1.0 }, border), StrokeKind::Inside);
        p.galley(rect.center() - galley.size() / 2.0, galley, fg);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn editor_control_tile(
    ui: &mut Ui,
    t: &Theme,
    control_name: &str,
    mapped: Option<&str>,
    selected: bool,
) -> egui::Response {
    let name_galley = ui.painter().layout_no_wrap(
        control_name.to_string(),
        w::font_semibold(12.5),
        egui::Color32::PLACEHOLDER,
    );
    let map_galley = mapped.map(|m| {
        ui.painter().layout_no_wrap(format!("→ {m}"), w::font_medium(11.5), egui::Color32::PLACEHOLDER)
    });
    let gap = if map_galley.is_some() { 8.0 } else { 0.0 };
    let content_w = name_galley.size().x + gap + map_galley.as_ref().map_or(0.0, |g| g.size().x + 12.0);
    let width = (content_w + 22.0).max(56.0);
    let height = 32.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.10);
        let pressed = resp.is_pointer_button_down_on();
        let has_map = map_galley.is_some();
        let base_fill = if has_map {
            w::mix(t.raised, t.accent, 0.10)
        } else {
            w::mix(t.raised, t.surface_hover, 0.28)
        };
        let mut fill = if selected {
            w::mix(t.accent, egui::Color32::WHITE, hover * 0.08)
        } else {
            w::mix(base_fill, t.surface_hover, hover)
        };
        if pressed {
            fill = w::mix(fill, egui::Color32::BLACK, 0.12);
        }
        let border = if selected {
            t.accent
        } else if has_map {
            w::mix(t.accent.gamma_multiply(0.55), t.accent, hover * 0.6)
        } else {
            w::mix(editor_button_border(t), t.accent, hover * 0.7)
        };
        let radius = CornerRadius::same(7);
        let p = ui.painter();
        p.rect_filled(rect, radius, fill);
        p.rect_stroke(rect, radius, Stroke::new(if selected { 1.5 } else { 1.0 }, border), StrokeKind::Inside);

        let name_fg = if selected { t.on_accent } else { t.text };
        if let Some(mg) = map_galley {
            let x = rect.left() + 11.0;
            p.galley(pos2(x, rect.center().y - name_galley.size().y / 2.0), name_galley, name_fg);
            let badge_left = x + content_w - (mg.size().x + 12.0);
            let badge_rect = Rect::from_min_size(
                pos2(badge_left, rect.center().y - 10.0),
                vec2(mg.size().x + 12.0, 20.0),
            );
            let badge_bg = if selected {
                egui::Color32::from_black_alpha(55)
            } else {
                t.accent.gamma_multiply(0.16)
            };
            let badge_fg = if selected { t.on_accent } else { t.accent };
            p.rect_filled(badge_rect, CornerRadius::same(5), badge_bg);
            p.galley(badge_rect.center() - mg.size() / 2.0, mg, badge_fg);
        } else {
            p.galley(rect.center() - name_galley.size() / 2.0, name_galley, name_fg);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn builtin_template_short_label(tmpl: BuiltInTemplate) -> &'static str {
    match tmpl {
        BuiltInTemplate::Gamepad => t!("Gamepad"),
        BuiltInTemplate::Camera => t!("Gamepad + Gyro"),
        BuiltInTemplate::Keyboard => t!("WASD & Mouse"),
        BuiltInTemplate::Precision => t!("Precision Mouse"),
    }
}

fn default_output_for(c: Control) -> Output {
    if c.pad_output() {
        Output::Pad(c)
    } else {
        Output::Unassigned
    }
}

fn choice_label(choice: &BindingChoice, report: &InputConfigReport) -> String {
    if let Some(opt) = report.available.iter().find(|o| &o.choice == choice) {
        return option_label(opt);
    }
    match choice {
        BindingChoice::Auto => t!("Automatic (default)").to_string(),
        BindingChoice::LocalFile(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        BindingChoice::Workshop(id) => t!("Workshop #{id}", id = id),
        BindingChoice::Template(TemplateChoice::BuiltIn(tmpl)) => builtin_template_short_label(*tmpl).to_string(),
        BindingChoice::Template(TemplateChoice::Installed(_)) => t!("Template").to_string(),
        BindingChoice::Community(id) => t!("Community #{id}", id = id),
        BindingChoice::Custom(_) => t!("Custom layout").to_string(),
    }
}

fn normalize_template_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for ch in word.chars() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Translate known bundled standard controller template titles for display.
/// Unrecognized or user-authored titles return `None` so callers keep the raw
/// caption untouched.
pub(crate) fn localized_template_title(raw: &str) -> Option<&'static str> {
    match normalize_template_title(raw).as_str() {
        "gamepad" => Some(t!("Gamepad")),
        "generic gamepad" => Some(t!("Generic Gamepad")),
        "standard gamepad" => Some(t!("Standard Gamepad")),
        "gamepad + gyro" => Some(t!("Gamepad + Gyro")),
        "gamepad with camera controls" => Some(t!("Gamepad With Camera Controls")),
        "gamepad with high precision camera/aim"
        | "gamepad with high-precision camera/aim"
        | "gamepad with high precision camera / aim"
        | "gamepad with high-precision camera / aim" => Some(t!("Gamepad with High Precision Camera/Aim")),
        "gamepad with camera controls / gyro" | "gamepad with camera controls/gyro" => {
            Some(t!("Gamepad with Camera Controls / Gyro"))
        }
        "gamepad with joystick trackpad" => Some(t!("Gamepad with Joystick Trackpad")),
        "gamepad with mouse trackpad" => Some(t!("Gamepad with Mouse Trackpad")),
        "gamepad with mouse-like joystick" | "gamepad with mouse like joystick" => {
            Some(t!("Gamepad with Mouse-Like Joystick"))
        }
        "gamepad with trackpad camera" => Some(t!("Gamepad with Trackpad Camera")),
        "gamepad with flick stick" | "gamepad with flickstick" => Some(t!("Gamepad with Flick Stick")),
        "gamepad with gyro" | "gamepad with gyro controls" => Some(t!("Gamepad with Gyro")),
        "gamepad with gyro camera" => Some(t!("Gamepad with Gyro Camera")),
        "gamepad with gyro aim" => Some(t!("Gamepad with Gyro Aim")),
        "gamepad with mouse" => Some(t!("Gamepad with Mouse")),
        "keyboard (wasd) and mouse" => Some(t!("Keyboard (WASD) and Mouse")),
        "keyboard (wasd) & mouse" => Some(t!("Keyboard (WASD) & Mouse")),
        "keyboard (wasd) and mouse with gyro" | "keyboard (wasd) & mouse with gyro" => {
            Some(t!("Keyboard (WASD) and Mouse with Gyro"))
        }
        "keyboard (wasd) and mouse with flick stick"
        | "keyboard (wasd) & mouse with flick stick"
        | "keyboard (wasd) and mouse with flickstick" => Some(t!("Keyboard (WASD) and Mouse with Flick Stick")),
        "wasd & mouse" => Some(t!("WASD & Mouse")),
        "wasd and mouse" => Some(t!("WASD and Mouse")),
        "keyboard and mouse" | "keyboard & mouse" => Some(t!("Keyboard and Mouse")),
        "mouse and keyboard" | "mouse & keyboard" => Some(t!("Mouse and Keyboard")),
        "high-precision mouse/camera"
        | "high precision mouse/camera"
        | "high-precision mouse / camera"
        | "high precision mouse / camera" => Some(t!("High-Precision Mouse/Camera")),
        "precision mouse" => Some(t!("Precision Mouse")),
        "mouse only" | "mouse-only" => Some(t!("Mouse Only")),
        "web browser" => Some(t!("Web Browser")),
        "desktop configuration" => Some(t!("Desktop Configuration")),
        "big picture configuration" => Some(t!("Big Picture Configuration")),
        "guide button chord configuration" => Some(t!("Guide Button Chord Configuration")),
        "disabled" => Some(t!("Disabled")),
        "twin stick" | "twin-stick" => Some(t!("Twin Stick")),
        "twin stick gamepad" | "twin-stick gamepad" => Some(t!("Twin Stick Gamepad")),
        "side scroller" | "side-scroller" => Some(t!("Side Scroller")),
        "2d platformer" => Some(t!("2D Platformer")),
        _ => None,
    }
}

/// Display title for a binding option or active source. Only bundled/installed
/// template entries are localized; custom, community, and local file names are
/// always preserved verbatim.
pub(crate) fn template_display_title<'a>(choice: &BindingChoice, raw: &'a str) -> &'a str {
    match choice {
        BindingChoice::Template(_) => localized_template_title(raw).unwrap_or(raw),
        _ => raw,
    }
}

fn option_label(opt: &client::BindingOption) -> String {
    match opt.origin {
        BindingOrigin::UserFile => t!("User: {name}", name = opt.label.strip_prefix("User: ").unwrap_or(&opt.label)),
        BindingOrigin::UserWorkshop(id) => t!("Your Workshop #{id}", id = id),
        BindingOrigin::GameFile => t!("Game: {name}", name = opt.label.strip_prefix("Game: ").unwrap_or(&opt.label)),
        BindingOrigin::Official(id) if opt.controller_type.is_empty() => t!("Official Workshop #{id}", id = id),
        BindingOrigin::Official(id) => format!("{} ({})", t!("Official Workshop #{id}", id = id), opt.controller_type),
        BindingOrigin::CustomFile => t!("Custom: {name}", name = opt.label.strip_prefix("Custom: ").unwrap_or(&opt.label)),
        BindingOrigin::Template => t!("Template: {name}", name = template_display_title(&opt.choice, &opt.label)),
        BindingOrigin::Community(id) if opt.label.is_empty() => t!("Community #{id}", id = id),
        BindingOrigin::Community(_) => t!("Community: {name}", name = &opt.label),
        BindingOrigin::Custom => t!("Custom: {name}", name = &opt.label),
    }
}

// A deep link or a removed game must never redirect layout changes to
// the first entry. The initial default only applies without a target.
fn layout_target(
    games: &[(AppId, String, PathBuf)], selected: Option<AppId>,
) -> Option<&(AppId, String, PathBuf)> {
    match selected {
        Some(id) => games.iter().find(|entry| entry.0 == id),
        None => games.first(),
    }
}

#[test]
fn a_missing_explicit_game_is_not_replaced_by_a_same_named_entry() {
    let games = vec![(8, "同名".into(), PathBuf::new()), (7, "同名".into(), PathBuf::new())];
    assert_eq!(layout_target(&games, None).unwrap().0, 8);
    assert_eq!(layout_target(&games, Some(7)).unwrap().0, 7);
    assert!(layout_target(&games[..1], Some(7)).is_none());
    assert!(layout_target(&[], None).is_none());
    let mut games = games;
    games.insert(1, (9, "唯一".into(), PathBuf::new()));
    distinguish_games(&mut games);
    assert_ne!(games[0].1, games[2].1);
    assert_eq!(games[1].1, "唯一");
}

#[cfg(test)]
mod template_title_tests {
    use super::*;

    fn installed(name: &str) -> BindingChoice {
        BindingChoice::Template(TemplateChoice::Installed(name.to_owned().try_into().unwrap()))
    }

    fn custom_id() -> BindingChoice {
        BindingChoice::Custom("0123456789abcdef0123456789abcdef".to_owned().try_into().unwrap())
    }

    #[test]
    fn every_builtin_template_vdf_title_has_a_localized_entry() {
        for tmpl in BuiltInTemplate::ALL {
            let choice = BindingChoice::Template(TemplateChoice::BuiltIn(tmpl));
            let doc = client::binding_document(&choice, std::path::Path::new(""), 0, 0).unwrap();
            let raw = doc.title().expect("built-in template should define a title");
            let localized = localized_template_title(raw);
            assert!(localized.is_some(), "missing template title localization for {raw:?}");
            assert_eq!(template_display_title(&choice, raw), localized.unwrap());
        }
    }

    #[test]
    fn bundled_standard_and_camera_preset_titles_normalize_and_translate() {
        let cases: &[(&str, &str)] = &[
            ("Gamepad", t!("Gamepad")),
            ("  gamepad  ", t!("Gamepad")),
            ("Generic Gamepad", t!("Generic Gamepad")),
            ("Standard Gamepad", t!("Standard Gamepad")),
            ("Gamepad + Gyro", t!("Gamepad + Gyro")),
            ("Gamepad With Camera Controls", t!("Gamepad With Camera Controls")),
            ("Gamepad with Camera Controls", t!("Gamepad With Camera Controls")),
            ("Gamepad   with   Camera   Controls", t!("Gamepad With Camera Controls")),
            ("Gamepad with High Precision Camera/Aim", t!("Gamepad with High Precision Camera/Aim")),
            ("Gamepad With High-Precision Camera / Aim", t!("Gamepad with High Precision Camera/Aim")),
            ("Gamepad with Camera Controls / Gyro", t!("Gamepad with Camera Controls / Gyro")),
            ("Gamepad with Camera Controls/Gyro", t!("Gamepad with Camera Controls / Gyro")),
            ("Gamepad with Joystick Trackpad", t!("Gamepad with Joystick Trackpad")),
            ("Gamepad with Mouse Trackpad", t!("Gamepad with Mouse Trackpad")),
            ("Gamepad with Mouse-Like Joystick", t!("Gamepad with Mouse-Like Joystick")),
            ("Gamepad with Mouse Like Joystick", t!("Gamepad with Mouse-Like Joystick")),
            ("Gamepad with Trackpad Camera", t!("Gamepad with Trackpad Camera")),
            ("Gamepad with Flick Stick", t!("Gamepad with Flick Stick")),
            ("Gamepad with Gyro", t!("Gamepad with Gyro")),
            ("Gamepad with Gyro Camera", t!("Gamepad with Gyro Camera")),
            ("Gamepad with Gyro Aim", t!("Gamepad with Gyro Aim")),
            ("Gamepad with Mouse", t!("Gamepad with Mouse")),
            ("Keyboard (WASD) and Mouse", t!("Keyboard (WASD) and Mouse")),
            ("Keyboard (WASD) & Mouse", t!("Keyboard (WASD) & Mouse")),
            ("Keyboard (WASD) and Mouse with Gyro", t!("Keyboard (WASD) and Mouse with Gyro")),
            ("Keyboard (WASD) and Mouse with Flick Stick", t!("Keyboard (WASD) and Mouse with Flick Stick")),
            ("WASD & Mouse", t!("WASD & Mouse")),
            ("WASD and Mouse", t!("WASD and Mouse")),
            ("Keyboard and Mouse", t!("Keyboard and Mouse")),
            ("Mouse and Keyboard", t!("Mouse and Keyboard")),
            ("High-Precision Mouse/Camera", t!("High-Precision Mouse/Camera")),
            ("High Precision Mouse / Camera", t!("High-Precision Mouse/Camera")),
            ("Precision Mouse", t!("Precision Mouse")),
            ("Mouse Only", t!("Mouse Only")),
            ("Mouse-Only", t!("Mouse Only")),
            ("Web Browser", t!("Web Browser")),
            ("Desktop Configuration", t!("Desktop Configuration")),
            ("Big Picture Configuration", t!("Big Picture Configuration")),
            ("Guide Button Chord Configuration", t!("Guide Button Chord Configuration")),
            ("Disabled", t!("Disabled")),
            ("Twin Stick", t!("Twin Stick")),
            ("Twin Stick Gamepad", t!("Twin Stick Gamepad")),
            ("Side Scroller", t!("Side Scroller")),
            ("Side-Scroller", t!("Side Scroller")),
            ("2D Platformer", t!("2D Platformer")),
        ];
        let choice = installed("standard.vdf");
        for &(raw, expected) in cases {
            assert_eq!(localized_template_title(raw), Some(expected), "failed for {raw:?}");
            assert_eq!(template_display_title(&choice, raw), expected, "failed display for {raw:?}");
        }
    }

    #[test]
    fn custom_community_local_and_unknown_titles_are_preserved_verbatim() {
        let same_as_template = "Gamepad With Camera Controls";
        for choice in [
            custom_id(),
            BindingChoice::Community(42),
            BindingChoice::LocalFile(PathBuf::from("my_gamepad.vdf")),
            BindingChoice::Workshop(99),
            BindingChoice::Auto,
        ] {
            assert_eq!(template_display_title(&choice, same_as_template), same_as_template);
            assert_eq!(template_display_title(&choice, "My Boss Fight Layout"), "My Boss Fight Layout");
            assert_eq!(template_display_title(&choice, "我的自定义手柄方案"), "我的自定义手柄方案");
        }

        // Unknown installed template captions pass through without mangling.
        let unknown_template = installed("vendor_arcade_stick.vdf");
        assert_eq!(localized_template_title("Arcade Fightstick Pro"), None);
        assert_eq!(template_display_title(&unknown_template, "Arcade Fightstick Pro"), "Arcade Fightstick Pro");
        assert_eq!(localized_template_title(""), None);
        assert_eq!(localized_template_title("   "), None);
    }

    #[test]
    fn option_label_localizes_templates_without_mutating_raw_identifiers() {
        let template_opt = client::BindingOption {
            choice: installed("gamepad_fps.vdf"),
            origin: BindingOrigin::Template,
            controller_type: "controller_xboxone".into(),
            label: "Gamepad with High Precision Camera/Aim".into(),
            path: Some(PathBuf::from("gamepad_fps.vdf")),
            workshop_id: None,
        };
        assert_eq!(
            option_label(&template_opt),
            t!("Template: {name}", name = t!("Gamepad with High Precision Camera/Aim")),
        );
        assert_eq!(template_opt.label, "Gamepad with High Precision Camera/Aim");

        let custom_opt = client::BindingOption {
            choice: custom_id(),
            origin: BindingOrigin::Custom,
            controller_type: "controller_xboxone".into(),
            label: "Gamepad With Camera Controls".into(),
            path: None,
            workshop_id: None,
        };
        assert_eq!(
            option_label(&custom_opt),
            t!("Custom: {name}", name = "Gamepad With Camera Controls"),
        );

        let community_opt = client::BindingOption {
            choice: BindingChoice::Community(77),
            origin: BindingOrigin::Community(77),
            controller_type: "controller_ps5".into(),
            label: "Gamepad with Flick Stick".into(),
            path: None,
            workshop_id: Some(77),
        };
        assert_eq!(
            option_label(&community_opt),
            t!("Community: {name}", name = "Gamepad with Flick Stick"),
        );
    }
}

fn available_games(ctx: &Ctx) -> Vec<(AppId, String, PathBuf)> {
    let mut list: Vec<(AppId, String, PathBuf, bool)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for g in &ctx.local.games {
        seen.insert(g.app_id);
        list.push((g.app_id, g.name.clone(), g.install_dir.clone(), true));
    }
    if let Some(apps) = &ctx.state.apps {
        for a in apps.values().filter(|a| !a.is_dlc() && !a.name.is_empty()) {
            if seen.insert(a.app_id) {
                list.push((a.app_id, a.name.clone(), PathBuf::new(), false));
            }
        }
    }
    list.sort_by_cached_key(|(_, name, _, installed)| (!*installed, name.to_lowercase()));
    let mut games: Vec<_> = list.into_iter().map(|(id, name, dir, _)| (id, name, dir)).collect();
    distinguish_games(&mut games);
    games
}

fn distinguish_games(games: &mut [(AppId, String, PathBuf)]) {
    // Installed and library-only games are separate groups, so two equal
    // titles need not be adjacent. Number only genuinely ambiguous titles.
    let mut first = std::collections::HashMap::new();
    let mut duplicate = std::collections::HashSet::new();
    for (id, name, _) in games.iter() {
        if let Some(other) = first.insert(name.as_str(), *id)
            && other != *id
        {
            duplicate.extend([other, *id]);
        }
    }
    for (id, name, _) in games {
        if duplicate.contains(id) {
            *name = format!("#{id} · {name}");
        }
    }
}

// ------------------------------------------------------------ Live visualizer widgets

fn stick_pad(ui: &mut Ui, t: &Theme, label: &str, raw_x: f32, raw_y: f32, cal_x: f32, cal_y: f32, deadzone: f32, clicked: bool) {
    ui.label(w::text_medium(label, 12.5, t.text_dim));
    let radius = 44.0;
    let (rect, _) = ui.allocate_exact_size(vec2(radius * 2.0 + 10.0, radius * 2.0 + 10.0), Sense::hover());
    let c = rect.center();
    let p = ui.painter();

    p.circle_filled(c, radius, t.raised);
    p.circle_stroke(c, radius, Stroke::new(1.5, if clicked { t.accent } else { t.border }));
    // Axes crosshair
    p.line_segment([pos2(c.x - radius, c.y), pos2(c.x + radius, c.y)], Stroke::new(1.0, t.border));
    p.line_segment([pos2(c.x, c.y - radius), pos2(c.x, c.y + radius)], Stroke::new(1.0, t.border));
    // Deadzone ring
    let dz_r = radius * sanitize_unit(deadzone, 0.0, 0.50);
    if dz_r > 1.0 {
        p.circle_filled(c, dz_r, t.accent.gamma_multiply(0.10));
        p.circle_stroke(c, dz_r, Stroke::new(1.0, t.accent.gamma_multiply(0.55)));
    }
    // Raw stick dot (subtle)
    let raw_x = sanitize_unit(raw_x, -1.0, 1.0);
    let raw_y = sanitize_unit(raw_y, -1.0, 1.0);
    let cal_x = sanitize_unit(cal_x, -1.0, 1.0);
    let cal_y = sanitize_unit(cal_y, -1.0, 1.0);
    let raw_pos = pos2(c.x + raw_x * radius, c.y - raw_y * radius);
    p.circle_filled(raw_pos, 3.5, t.text_faint);
    // Calibrated stick dot
    let cal_pos = pos2(c.x + cal_x * radius, c.y - cal_y * radius);
    p.circle_filled(cal_pos, 6.0, if clicked { t.play } else { t.accent });

    ui.label(w::text(format!("{cal_x:+.2}, {cal_y:+.2}"), 11.5, t.text_dim).monospace());
    button_pill(ui, t, if label == t!("Left stick") { "LS" } else { "RS" }, clicked);
}

fn trigger_bar(ui: &mut Ui, t: &Theme, label: &str, raw: f32, cal: f32, threshold: f32) {
    let raw = sanitize_unit(raw, 0.0, 1.0);
    let cal = sanitize_unit(cal, 0.0, 1.0);
    let threshold = sanitize_unit(threshold, 0.0, 0.50);
    ui.horizontal(|ui| {
        ui.label(w::text_medium(label, 12.0, t.text_dim));
        let (rect, _) = ui.allocate_exact_size(vec2(110.0, 14.0), Sense::hover());
        let p = ui.painter();
        let r = CornerRadius::same(4);
        p.rect_filled(rect, r, t.raised);
        if raw > 0.0 {
            let w_raw = rect.width() * raw;
            p.rect_filled(Rect::from_min_size(rect.min, vec2(w_raw, rect.height())), r, t.text_faint.gamma_multiply(0.35));
        }
        if cal > 0.0 {
            let w_cal = rect.width() * cal;
            p.rect_filled(Rect::from_min_size(rect.min, vec2(w_cal, rect.height())), r, t.accent);
        }
        let th_x = rect.left() + rect.width() * threshold;
        p.line_segment([pos2(th_x, rect.top()), pos2(th_x, rect.bottom())], Stroke::new(1.5, t.away));
        p.rect_stroke(rect, r, Stroke::new(1.0, t.border), StrokeKind::Inside);
        ui.label(w::text(format!("{:.0}%", cal * 100.0), 11.5, t.text_dim).monospace());
    });
}

fn bumper_pill(ui: &mut Ui, t: &Theme, label: &str, active: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(88.0, 22.0), Sense::hover());
    paint_key_box(ui.painter(), t, rect, label, active, CornerRadius::same(6));
}

fn button_pill(ui: &mut Ui, t: &Theme, label: &str, active: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(52.0, 22.0), Sense::hover());
    paint_key_box(ui.painter(), t, rect, label, active, CornerRadius::same(5));
}

fn dpad_cross(ui: &mut Ui, t: &Theme, up: bool, down: bool, left: bool, right: bool) {
    let sz = 22.0;
    let (rect, _) = ui.allocate_exact_size(vec2(sz * 3.0, sz * 3.0), Sense::hover());
    let p = ui.painter();
    let cell = |gx: f32, gy: f32| Rect::from_min_size(pos2(rect.left() + gx * sz, rect.top() + gy * sz), vec2(sz - 2.0, sz - 2.0));
    paint_key_box(p, t, cell(1.0, 0.0), "▲", up, CornerRadius::same(4));
    paint_key_box(p, t, cell(1.0, 2.0), "▼", down, CornerRadius::same(4));
    paint_key_box(p, t, cell(0.0, 1.0), "◀", left, CornerRadius::same(4));
    paint_key_box(p, t, cell(2.0, 1.0), "▶", right, CornerRadius::same(4));
    p.rect_filled(cell(1.0, 1.0), CornerRadius::same(3), t.raised);
}

fn face_diamond(
    ui: &mut Ui,
    t: &Theme,
    south: (&str, bool),
    east: (&str, bool),
    west: (&str, bool),
    north: (&str, bool),
) -> egui::Response {
    let sz = 26.0;
    let (rect, response) = ui.allocate_exact_size(vec2(sz * 3.0, sz * 3.0), Sense::hover());
    let p = ui.painter();
    let dot = |gx: f32, gy: f32, (lbl, on): (&str, bool)| {
        let c = pos2(rect.left() + (gx + 0.5) * sz, rect.top() + (gy + 0.5) * sz);
        let r = sz * 0.44;
        p.circle_filled(c, r, if on { t.accent } else { t.raised });
        p.circle_stroke(c, r, Stroke::new(1.2, if on { t.accent } else { t.border }));
        p.text(c, Align2::CENTER_CENTER, lbl, w::font_bold(11.5), if on { t.on_accent } else { t.text });
    };
    dot(1.0, 0.0, north);
    dot(2.0, 1.0, east);
    dot(0.0, 1.0, west);
    dot(1.0, 2.0, south);
    response
}

fn paint_key_box(p: &egui::Painter, t: &Theme, rect: Rect, label: &str, active: bool, radius: CornerRadius) {
    p.rect_filled(rect, radius, if active { t.accent } else { t.raised });
    p.rect_stroke(rect, radius, Stroke::new(1.0, if active { t.accent } else { t.border }), StrokeKind::Inside);
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        w::font_semibold(11.0),
        if active { t.on_accent } else { t.text_dim },
    );
}

fn motion_axis_group(ui: &mut Ui, t: &Theme, title: &str, vals: [f32; 3], scale: f32) {
    ui.label(w::text_medium(title, 12.0, t.text_dim));
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    for (name, val) in [("X", vals[0]), ("Y", vals[1]), ("Z", vals[2])] {
        let val = if val.is_finite() { val } else { 0.0 };
        ui.horizontal(|ui| {
            ui.label(w::text(name, 11.5, t.text_faint).monospace());
            let (rect, _) = ui.allocate_exact_size(vec2(140.0, 10.0), Sense::hover());
            let p = ui.painter();
            let r = CornerRadius::same(3);
            p.rect_filled(rect, r, t.surface);
            let norm = sanitize_unit(val / safe_scale, -1.0, 1.0);
            let mid = rect.center().x;
            let bar = if norm >= 0.0 {
                Rect::from_min_max(pos2(mid, rect.top()), pos2(mid + rect.width() * 0.5 * norm, rect.bottom()))
            } else {
                Rect::from_min_max(pos2(mid + rect.width() * 0.5 * norm, rect.top()), pos2(mid, rect.bottom()))
            };
            p.rect_filled(bar, r, t.accent);
            p.line_segment([pos2(mid, rect.top()), pos2(mid, rect.bottom())], Stroke::new(1.0, t.border));
            ui.label(w::text(format!("{val:+.2}"), 11.5, t.text_dim).monospace());
        });
    }
}

fn has_active_controller_input(controllers: &[DetectedController]) -> bool {
    controllers.iter().any(|c| {
        let l = &c.live;
        l.buttons != 0
            || l.raw_lx.abs() > 0.15_f32
            || l.raw_ly.abs() > 0.15_f32
            || l.raw_rx.abs() > 0.15_f32
            || l.raw_ry.abs() > 0.15_f32
            || l.raw_lt > 0.10_f32
            || l.raw_rt > 0.10_f32
    })
}

fn controller_poll_cadence(visible: bool, has_controllers: bool, active_input: bool) -> Option<Duration> {
    if !visible {
        return None;
    }
    Some(if !has_controllers {
        Duration::from_millis(1000)
    } else if active_input {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(500)
    })
}

#[cfg(test)]
mod controller_hardening_tests {
    use super::*;

    fn make_pad(id: &str, name: &str, vid: u16, pid: u16, backend: &'static str, has_rumble: bool, has_gyro: bool) -> DetectedController {
        DetectedController {
            id: id.into(),
            name: name.into(),
            family: ControllerFamily::classify(0, vid, name),
            vendor_id: vid,
            product_id: pid,
            connection: ConnectionKind::Wired,
            slot: Some(0),
            battery_percent: None,
            backend,
            has_rumble,
            has_gyro,
            live: Default::default(),
        }
    }

    struct AppControllerGuard(Vec<AppId>);
    impl Drop for AppControllerGuard {
        fn drop(&mut self) {
            for id in &self.0 {
                client::set_app_controller(*id, 0);
            }
        }
    }

    #[test]
    fn global_vs_per_game_steam_input_isolation_and_raw_handback() {
        let all_on = FamilyToggles::default();
        let xbox_only = FamilyToggles {
            xbox: true,
            playstation: false,
            switch_pro: false,
            generic: false,
        };
        let all_off = FamilyToggles {
            xbox: false,
            playstation: false,
            switch_pro: false,
            generic: false,
        };

        // Turning off Steam Input for a game hands raw controller input back unconditionally.
        let disabled = resolve_game_steam_input(SteamInputOverride::Disable, &all_on);
        assert_eq!(
            disabled,
            SteamInputDecision {
                enabled: false,
                families_mask: 0,
                use_shm_bridge: false,
            }
        );
        assert_eq!(
            game_steam_input_status(SteamInputOverride::Disable, &all_on),
            t!("Aurora Steam Input and non-Xbox controller bridging are disabled for this game.")
        );

        // Default & Enable honor global family toggles.
        assert!(resolve_game_steam_input(SteamInputOverride::Default, &xbox_only).enabled);
        assert!(resolve_game_steam_input(SteamInputOverride::Enable, &xbox_only).enabled);
        assert!(!resolve_game_steam_input(SteamInputOverride::Default, &all_off).enabled);
        assert!(!resolve_game_steam_input(SteamInputOverride::Enable, &all_off).enabled);
        assert_eq!(
            game_steam_input_status(SteamInputOverride::Default, &all_off),
            t!("All controller families are currently turned off in global Controller settings.")
        );

        // Out-of-range raw values normalize safely to Default.
        assert_eq!(SteamInputOverride::from_raw(0), SteamInputOverride::Default);
        assert_eq!(SteamInputOverride::from_raw(1), SteamInputOverride::Enable);
        assert_eq!(SteamInputOverride::from_raw(2), SteamInputOverride::Disable);
        assert_eq!(SteamInputOverride::from_raw(99), SteamInputOverride::Default);

        // Per-game persistence across re-entering settings never mutates unrelated games.
        const GAME_A: AppId = 990_701;
        const GAME_B: AppId = 990_702;
        const GAME_C: AppId = 990_703;
        let _cleanup = AppControllerGuard(vec![GAME_A, GAME_B, GAME_C]);

        client::set_app_controller(GAME_A, SteamInputOverride::Disable.to_raw());
        client::set_app_controller(GAME_B, SteamInputOverride::Enable.to_raw());
        client::set_app_controller(GAME_C, SteamInputOverride::Default.to_raw());

        let mut page = ControllerPage::default();
        page.open_arg(&format!("controller:{GAME_A}"));
        assert_eq!(page.selected_app, Some(GAME_A));
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_A)), SteamInputOverride::Disable);
        assert_eq!(client::effective_controller_override(GAME_A, 0), 2);

        // Re-enter settings on GAME_B and back to GAME_A: saved overrides stay isolated.
        page.open_arg(&format!("controller:{GAME_B}"));
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_B)), SteamInputOverride::Enable);
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_A)), SteamInputOverride::Disable);
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_C)), SteamInputOverride::Default);

        page.open_arg(&format!("controller:{GAME_A}"));
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_A)), SteamInputOverride::Disable);
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(GAME_B)), SteamInputOverride::Enable);
    }

    #[test]
    fn nintendo_and_xbox_ab_swap_synchronizes_glyph_hints_and_action_semantics() {
        let xbox = FaceLayout::for_nintendo(false);
        assert_eq!(xbox.confirm_hint(), ("A", "south"));
        assert_eq!(xbox.cancel_hint(), ("B", "east"));
        assert_eq!(xbox.resolve_raw_button(BTN_A), Some((FaceAction::Confirm, "A")));
        assert_eq!(xbox.resolve_raw_button(BTN_B), Some((FaceAction::Cancel, "B")));
        assert_eq!(xbox.resolve_raw_button(BTN_X), Some((FaceAction::WestAction, "X")));
        assert_eq!(xbox.resolve_raw_button(BTN_Y), Some((FaceAction::NorthAction, "Y")));

        // Xbox: pressing physical South (calibrated BTN_A) lights up bottom "A".
        let (south, east, west, north) = xbox.diamond_state(BTN_A);
        assert_eq!(south, ("A", true));
        assert_eq!(east, ("B", false));
        assert_eq!(west, ("X", false));
        assert_eq!(north, ("Y", false));

        let nintendo = FaceLayout::for_nintendo(true);
        assert_eq!(nintendo.confirm_hint(), ("A", "east"));
        assert_eq!(nintendo.cancel_hint(), ("B", "south"));
        // Physical East (0x2000) is Nintendo "A" (Confirm); physical South (0x1000) is Nintendo "B" (Cancel).
        assert_eq!(nintendo.resolve_raw_button(BTN_B), Some((FaceAction::Confirm, "A")));
        assert_eq!(nintendo.resolve_raw_button(BTN_A), Some((FaceAction::Cancel, "B")));
        assert_eq!(nintendo.resolve_raw_button(BTN_Y), Some((FaceAction::WestAction, "X")));
        assert_eq!(nintendo.resolve_raw_button(BTN_X), Some((FaceAction::NorthAction, "Y")));

        // On Nintendo layout, client::pads already swapped physical East -> calibrated BTN_A (Confirm).
        // The visual diamond must light up the RIGHT ("A") dot, NEVER double-swapping to bottom ("B").
        let (south, east, west, north) = nintendo.diamond_state(BTN_A);
        assert_eq!(south, ("B", false));
        assert_eq!(east, ("A", true));
        assert_eq!(west, ("Y", false));
        assert_eq!(north, ("X", false));

        // Pressing physical South -> calibrated BTN_B (Cancel) lights up bottom ("B").
        let (south, east, _, _) = nintendo.diamond_state(BTN_B);
        assert_eq!(south, ("B", true));
        assert_eq!(east, ("A", false));
    }

    #[test]
    fn deadzone_and_calibration_clamping_rejects_out_of_range_and_non_finite_values() {
        let clamped = sanitize_calibration(PadCalibration {
            left_deadzone: -0.25,
            right_deadzone: 0.99,
            trigger_threshold: f32::NAN,
            gyro_enabled: true,
            gyro_sensitivity: f32::INFINITY,
            rumble_enabled: true,
            nintendo_layout: false,
        });
        assert_eq!(clamped.left_deadzone, 0.0);
        assert_eq!(clamped.right_deadzone, 0.50);
        assert_eq!(clamped.trigger_threshold, PadCalibration::default().trigger_threshold);
        assert_eq!(clamped.gyro_sensitivity, PadCalibration::default().gyro_sensitivity);

        let clamped_low = sanitize_calibration(PadCalibration {
            left_deadzone: f32::NEG_INFINITY,
            right_deadzone: 0.25,
            trigger_threshold: 1.5,
            gyro_enabled: false,
            gyro_sensitivity: 0.01,
            rumble_enabled: false,
            nintendo_layout: true,
        });
        assert_eq!(clamped_low.left_deadzone, PadCalibration::default().left_deadzone);
        assert_eq!(clamped_low.right_deadzone, 0.25);
        assert_eq!(clamped_low.trigger_threshold, 0.50);
        assert_eq!(clamped_low.gyro_sensitivity, 0.1);

        assert_eq!(sanitize_unit(f32::NAN, 0.0, 0.50), 0.0);
        assert_eq!(sanitize_unit(f32::INFINITY, -1.0, 1.0), 0.0);
        assert_eq!(sanitize_unit(0.85, 0.0, 0.50), 0.50);
        assert_eq!(sanitize_unit(-2.0, -1.0, 1.0), -1.0);
    }

    #[test]
    fn rumble_target_routes_strictly_to_selected_addressable_device() {
        let odin_xb = make_pad("odin-xb360", "Microsoft X-Box 360 pad", 0x045e, 0x028e, "SDL3", true, false);
        let usb_ds5 = make_pad("usb-ds5", "DualSense Wireless Controller", 0x054c, 0x0ce6, "SDL3", true, true);
        let no_rumble = make_pad("bt-lite", "Lite Pad", 0x1234, 0x5678, "SDL3", false, false);
        let sysfs_only = make_pad("sysfs-pad", "Readonly Pad", 0x045e, 0x028e, "sysfs", true, false);
        let pads = vec![odin_xb.clone(), usb_ds5.clone(), no_rumble.clone(), sysfs_only.clone()];

        let mut selection = ControllerSelection::default();
        selection.refresh(pads.iter().map(|p| p.id.as_str()));
        assert_eq!(resolve_rumble_target(&selection, &pads, true), Some("odin-xb360"));
        assert_eq!(resolve_rumble_target(&selection, &pads, false), None);

        // Explicit pick routes rumble to USB DualSense, never to Odin pad.
        selection.pick("usb-ds5");
        assert_eq!(resolve_rumble_target(&selection, &pads, true), Some("usb-ds5"));

        // Selecting a device without rumble returns None.
        selection.pick("bt-lite");
        assert_eq!(resolve_rumble_target(&selection, &pads, true), None);

        // Selecting a read-only sysfs row never attempts rumble.
        selection.pick("sysfs-pad");
        assert_eq!(resolve_rumble_target(&selection, &pads, true), None);

        // Disconnecting the explicitly selected pad never redirects rumble to another controller.
        selection.pick("usb-ds5");
        let after_unplug = vec![odin_xb.clone()];
        selection.refresh(after_unplug.iter().map(|p| p.id.as_str()));
        assert!(selection.disconnected);
        assert_eq!(resolve_rumble_target(&selection, &after_unplug, true), None);

        // Whitespace-colliding duplicate IDs are rejected as non-addressable.
        let dup_a = make_pad("pad-1", "Pad A", 0x045e, 0x028e, "SDL3", true, false);
        let dup_b = make_pad(" pad-1 ", "Pad B", 0x045e, 0x028e, "SDL3", true, false);
        let dup_pads = vec![dup_a, dup_b];
        selection.pick("pad-1");
        assert_eq!(resolve_rumble_target(&selection, &dup_pads, true), None);
    }

    #[test]
    fn gyro_availability_honestly_reports_unavailability_on_odin_xbox360_virtual_target() {
        let odin_xb360 = make_pad("odin-xb", "Microsoft X-Box 360 pad", 0x045e, 0x028e, "SDL3", true, false);
        let xb360_name_only = make_pad("xb-name", "InputPlumber Xbox 360 Controller", 0, 0, "SDL3", true, false);
        let dualsense = make_pad("ds5", "DualSense Wireless Controller", 0x054c, 0x0ce6, "SDL3", true, true);
        let generic_no_gyro = make_pad("gen", "Generic USB Gamepad", 0x1234, 0x0001, "SDL3", false, false);
        let sysfs_ds5 = make_pad("sysfs-ds5", "DualSense Wireless Controller", 0x054c, 0x0ce6, "sysfs", true, true);

        let odin_avail = GyroAvailability::from_controller(Some(&odin_xb360));
        assert_eq!(odin_avail, GyroAvailability::UnavailableXbox360Virtual);
        assert!(!odin_avail.is_available());
        assert_eq!(
            odin_avail.unavailable_note(),
            Some(t!("Virtual target (Xbox 360) has no motion sensor"))
        );

        assert_eq!(
            GyroAvailability::from_controller(Some(&xb360_name_only)),
            GyroAvailability::UnavailableXbox360Virtual
        );

        let ds5_avail = GyroAvailability::from_controller(Some(&dualsense));
        assert_eq!(ds5_avail, GyroAvailability::Available);
        assert!(ds5_avail.is_available());
        assert_eq!(ds5_avail.unavailable_note(), None);

        assert_eq!(
            GyroAvailability::from_controller(Some(&generic_no_gyro)),
            GyroAvailability::UnavailableHardware
        );
        assert_eq!(
            GyroAvailability::from_controller(Some(&sysfs_ds5)),
            GyroAvailability::UnavailableHardware
        );
        assert_eq!(
            GyroAvailability::from_controller(None),
            GyroAvailability::NoActiveController
        );
    }

    #[test]
    fn w31_classic_calibration_device_requires_unique_model_and_generation() {
        let a = make_pad("first", "Same model", 0x054c, 0x0ce6, "SDL3", true, true);
        let b = make_pad("second", "Same model", 0x054c, 0x0ce6, "SDL3", true, true);
        let c = make_pad("third", "Other model", 0x045e, 0x028e, "SDL3", true, false);
        let target = classic_device_target(&a, &[a.clone(), c.clone()], |_| Some(7)).unwrap();
        assert_ne!(classic_device_target(&a, &[a.clone()], |_| Some(8)).unwrap(), target);
        assert!(classic_device_target(&a, &[a.clone(), b], |_| Some(7)).is_none());
        assert!(classic_device_target(&a, &[a.clone(), a.clone()], |_| Some(7)).is_none());
        assert!(classic_device_target(&a, &[c], |_| Some(7)).is_none());
        assert!(classic_device_target(&a, &[a.clone()], |_| None).is_none());
        assert!(classic_device_target(&a, &[a.clone()], |_| Some(0)).is_none());
    }

    #[test]
    fn m26l_classic_rumble_override_does_not_mutate_global_or_peer() {
        let mut cfg = ControllerSettings::default();
        cfg.calibration.rumble_enabled = true;
        let target = ClassicCalibrationTarget::Device { id: "a".into(), key: "model-a".into(), generation: 1 };
        let peer = ClassicCalibrationTarget::Device { id: "b".into(), key: "model-b".into(), generation: 2 };
        let mut draft = ClassicCalibrationValues::read(&cfg, &target);
        let mut value = draft.effective(&target);
        value.rumble_enabled = false;
        draft.set(&target, value);
        draft.apply(&target, &mut cfg);
        assert!(cfg.calibration.rumble_enabled);
        assert!(ClassicCalibrationValues::read(&cfg, &peer).effective(&peer).rumble_enabled);
        assert!(!ClassicCalibrationValues::read(&cfg, &target).effective(&target).rumble_enabled);
        draft.device = None;
        draft.apply(&target, &mut cfg);
        assert!(ClassicCalibrationValues::read(&cfg, &target).effective(&target).rumble_enabled);
    }

    #[test]
    fn w31_classic_calibration_global_and_device_edits_share_storage_without_replacing_each_other() {
        let mut cfg = ControllerSettings::default();
        cfg.calibration.left_deadzone = 0.14;
        let target = ClassicCalibrationTarget::Device { id: "a".into(), key: "test-model".into(), generation: 1 };
        let mut device = ClassicCalibrationValues::read(&cfg, &target);
        assert!(device.device.is_none());
        let mut direct = device.effective(&target);
        direct.left_deadzone = 0.32;
        device.set(&target, direct);
        device.apply(&target, &mut cfg);
        assert_eq!(cfg.calibration.left_deadzone, 0.14);
        assert_eq!(cfg.calibration_for("test-model").left_deadzone, 0.32);

        let global = ClassicCalibrationTarget::Global;
        let mut values = ClassicCalibrationValues::read(&cfg, &global);
        let mut new_global = values.global;
        new_global.left_deadzone = 0.24;
        values.set(&global, new_global);
        values.apply(&global, &mut cfg);
        assert_eq!(cfg.calibration_for("test-model").left_deadzone, 0.32);
        assert_eq!(cfg.calibration.left_deadzone, 0.24);

        let mut device = ClassicCalibrationValues::read(&cfg, &target);
        device.device = None;
        device.apply(&target, &mut cfg);
        assert_eq!(cfg.calibration_for("test-model").left_deadzone, 0.24);
        device.device = Some(device.global.clamped());
        device.apply(&target, &mut cfg);
        assert!(cfg.device_calibrations.contains_key("test-model"));
        device.set(&target, PadCalibration::default());
        device.apply(&target, &mut cfg);
        assert_eq!(cfg.calibration_for("test-model"), PadCalibration::default());
        assert_eq!(cfg.calibration.left_deadzone, 0.24);

        // Canonical settings serialization only, no second local file or
        // mutation of the global controller singleton.
        let restored: ControllerSettings = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(ClassicCalibrationValues::read(&restored, &target), ClassicCalibrationValues::read(&cfg, &target));
    }

    #[test]
    fn w31_classic_calibration_drag_release_failure_and_scope_changes_do_not_replay() {
        let scope = ClassicCalibrationScope {
            owner: 1, epoch: 3, wake: 5,
            target: ClassicCalibrationTarget::Device { id: "a".into(), key: "same".into(), generation: 7 },
        };
        let cfg = ControllerSettings::default();
        let initial = ClassicCalibrationValues::read(&cfg, &scope.target);
        let mut draft = ClassicCalibrationDraft::new(scope.clone(), initial, 10);
        let mut moved = initial.effective(&scope.target);
        moved.left_deadzone = 0.31;
        draft.staged.set(&scope.target, moved);
        let slider = egui::Id::new("left");
        assert!(!draft.should_commit(&ClassicCalibrationEdit { changed: true, held: Some(slider), ..Default::default() }));
        assert!(!draft.should_commit(&ClassicCalibrationEdit { changed: true, held: Some(slider), ..Default::default() }));
        assert!(draft.should_commit(&ClassicCalibrationEdit { released: Some(slider), ..Default::default() }));
        // Simulate a failed save: the draft remains visible and cannot auto retry.
        draft.failed = true;
        assert_ne!(draft.staged, draft.before);
        assert!(!draft.should_commit(&ClassicCalibrationEdit::default()));
        assert!(draft.should_commit(&ClassicCalibrationEdit { retry: true, ..Default::default() }));
        assert!(!draft.should_commit(&ClassicCalibrationEdit { held: Some(slider), ..Default::default() }));
        draft.observe(13, false);
        assert!(draft.failed);
        assert!(!draft.armed);
        assert!(!draft.should_commit(&ClassicCalibrationEdit { released: Some(slider), ..Default::default() }));
        assert_ne!(ClassicCalibrationScope { owner: 2, ..scope.clone() }, scope);
        assert_ne!(ClassicCalibrationScope { epoch: 4, ..scope.clone() }, scope);
        assert_ne!(ClassicCalibrationScope { wake: 6, ..scope.clone() }, scope);
        assert_ne!(ClassicCalibrationScope {
            target: ClassicCalibrationTarget::Device { id: "a".into(), key: "same".into(), generation: 8 },
            ..scope.clone()
        }, scope);
    }

    #[test]
    fn per_device_deadzone_override_and_game_steam_input_persist_in_controller_settings() {
        const APP_ID: AppId = 990_404;
        let pad_a = make_pad("ds5", "DualSense", 0x054c, 0x0ce6, "SDL3", true, true);
        let pad_b = make_pad("xb", "Xbox 360", 0x045e, 0x028e, "SDL3", true, false);
        let key_a = client::pads::device_calibration_key(pad_a.vendor_id, pad_a.product_id, &pad_a.name);
        let key_b = client::pads::device_calibration_key(pad_b.vendor_id, pad_b.product_id, &pad_b.name);

        let mut cfg = ControllerSettings::default();
        cfg.calibration.left_deadzone = 0.14;
        cfg.set_device_calibration(
            &key_a,
            PadCalibration { left_deadzone: 0.32, trigger_threshold: 0.24, ..Default::default() },
        );
        client::set_controller_settings(cfg);
        client::set_app_controller(APP_ID, SteamInputOverride::Disable.to_raw());

        // Persist and simulate a full client restart.
        let snapshot = client::controller_settings();
        assert_eq!(snapshot.calibration_for(&key_a).left_deadzone, 0.32);
        assert_eq!(snapshot.calibration_for(&key_a).trigger_threshold, 0.24);
        assert_eq!(snapshot.calibration_for(&key_b).left_deadzone, 0.14);
        assert_eq!(snapshot.app_overrides.get(&APP_ID), Some(&SteamInputOverride::Disable.to_raw()));

        let json = serde_json::to_string(&snapshot).unwrap();
        client::set_controller_settings(ControllerSettings::default());
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(APP_ID)), SteamInputOverride::Default);

        let restored: ControllerSettings = serde_json::from_str(&json).unwrap();
        client::set_controller_settings(restored);
        assert_eq!(SteamInputOverride::from_raw(client::app_controller(APP_ID)), SteamInputOverride::Disable);
        assert_eq!(client::controller_settings().calibration_for(&key_a).left_deadzone, 0.32);

        client::set_controller_settings(ControllerSettings::default());
    }

    #[test]
    fn controller_poll_cadence_suppresses_unfocused_and_idle_drift() {
        assert_eq!(controller_poll_cadence(false, false, false), None);
        assert_eq!(controller_poll_cadence(false, true, true), None);
        assert_eq!(controller_poll_cadence(true, false, false), Some(Duration::from_millis(1000)));
        assert_eq!(controller_poll_cadence(true, true, false), Some(Duration::from_millis(500)));
        assert_eq!(controller_poll_cadence(true, true, true), Some(Duration::from_millis(50)));

        let mut pad = make_pad("ds5", "DualSense", 0x054c, 0x0ce6, "SDL3", true, true);
        pad.live.raw_lx = 0.08;
        pad.live.raw_lt = 0.05;
        assert!(!has_active_controller_input(std::slice::from_ref(&pad)));

        pad.live.raw_lx = 0.25;
        assert!(has_active_controller_input(std::slice::from_ref(&pad)));

        pad.live.raw_lx = 0.0;
        pad.live.buttons = 1;
        assert!(has_active_controller_input(std::slice::from_ref(&pad)));
    }
}
