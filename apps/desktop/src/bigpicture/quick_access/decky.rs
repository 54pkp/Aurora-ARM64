//! Decky plugin picker, native consent and original plugin web views.
//! Local installation and Loader state are separate facts.

mod bundle;
mod collection_preview;
mod context;
mod grants;
pub(crate) mod health_guard;
mod host;
mod inventory;
mod loader;
mod local_bridge;
mod management;
pub(in crate::bigpicture) use management::{
    ManagementTelemetry, QA_DECKY_MANAGEMENT_TELEMETRY_CTX_KEY,
};
mod redaction;
mod renderer;
mod services;
mod wine_versions;
pub(crate) mod theme_bridge;
pub(crate) mod web_input_guard;

use super::{Dir, DrawerRows, Frame, Press, SectionState, paint, qa_id};
use crate::bigpicture::osk;
use egui::{Align2, Id, vec2};
use health_guard::{DisconnectRecovery, RecoveryDecision};
use i18n::t;
use inventory::{Inventory, Plugin, Status};
use loader::Failure;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use ui::{icons, widgets as w};

fn active_plugin_names_cache() -> &'static Mutex<Vec<String>> {
    static CACHE: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn collect_active_plugin_names(local: &Inventory, runtime_ok: bool) -> Vec<String> {
    if local.unavailable {
        return Vec::new();
    }
    if runtime_ok {
        local
            .plugins
            .iter()
            .filter(|p| p.status == Status::Loaded)
            .map(|p| p.name.clone())
            .collect()
    } else {
        local.plugins.iter().map(|p| p.name.clone()).collect()
    }
}

fn update_cached_plugin_names(local: &Inventory, runtime_ok: bool) {
    let names = collect_active_plugin_names(local, runtime_ok);
    if let Ok(mut guard) = active_plugin_names_cache().lock() {
        *guard = names;
    }
}

/// Strictly read-only snapshot of cached active Decky plugin names for
/// `quick_access/perf_profile.rs` (`P10.08` / `A5`).
pub(super) fn cached_active_plugin_names() -> Vec<String> {
    active_plugin_names_cache()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Strictly read-only local plugin directory scan used on a blocking worker
/// thread when `QAM -> Performance` opens before `QAM -> Decky`.
pub(super) fn scan_local_plugin_names() -> Vec<String> {
    let inv = Inventory::scan();
    if inv.unavailable {
        return Vec::new();
    }
    let names: Vec<String> = inv.plugins.into_iter().map(|p| p.name).collect();
    if !names.is_empty()
        && let Ok(mut guard) = active_plugin_names_cache().lock()
        && guard.is_empty()
    {
        *guard = names.clone();
    }
    names
}

pub(super) fn scan_local_plugin_count() -> super::perf_status::DeckyPluginsStatus {
    let inv = Inventory::scan();
    if inv.unavailable {
        super::perf_status::DeckyPluginsStatus::Unavailable
    } else {
        super::perf_status::DeckyPluginsStatus::InstalledLocal {
            installed: inv.plugins.len(),
        }
    }
}

pub(super) fn dedicated_session() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| cfg!(target_arch = "aarch64") && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1"))
}

/// The performance page uses the same owner-bound in-memory book and
/// sanitizer. Do not expose Library or a disk-backed fallback to the drawer.
pub(super) fn performance_launch_options(f: &mut Frame<'_>, app: model::AppId) -> Option<String> {
    context::read_launch_options(f, Some(app))
}

// Management only consumes the app ID. Preserve its tuple type without
// retaining any launch command in the UI context.
fn publish_management_app(ctx: &egui::Context, app: Option<model::AppId>) {
    ctx.data_mut(|d| d.insert_temp(
        Id::unique(super::perf_profile::ACTIVE_LAUNCH_OPTIONS_CTX_KEY), (app, None::<String>),
    ));
}

#[test]
fn w52_management_fallback_retains_only_the_app() {
    let ctx = egui::Context::default();
    let key = Id::unique(super::perf_profile::ACTIVE_LAUNCH_OPTIONS_CTX_KEY);
    ctx.data_mut(|d| d.insert_temp(key, (Some(42_u32), Some(String::from("old")))));
    for app in [Some(42), Some(43), None] {
        publish_management_app(&ctx, app);
        let cached = ctx.data(|d| d.get_temp::<(Option<model::AppId>, Option<String>)>(key));
        assert_eq!(cached, Some((app, None)));
    }
}

fn isolated_probe() -> bool {
    static ISOLATED: OnceLock<bool> = OnceLock::new();
    *ISOLATED.get_or_init(|| std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CollectionDisclosure {
    Allow {
        owner: u64,
        name: String,
        version: String,
    },
    Deny,
}

#[derive(Default)]
struct PanelAux {
    perf_store: client::perf_profile::ProfileStore,
    armada_tweaks_active: bool,
    rollback_versions: BTreeMap<String, String>,
    picker_install: Option<PickerInstallScope>,
    // Keep a scan-only inventory count distinct from the verified projection.
    // Some(None) means a check is in flight or no count was readable.
    picker_local_count: Option<Option<usize>>,
}

// Native-only scoped scalar projection; none of these identifiers is serialized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LiveState {
    pub(super) muted: Option<bool>,
    pub(super) hud_level: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LiveScope {
    pub(super) owner: model::SteamId,
    pub(super) transport: u64,
    pub(super) login: u64,
    pub(super) playback: crate::bigpicture::Playback,
    pub(super) revision: u64,
    pub(super) game_instance: u64,
    pub(super) wake: u64,
    pub(super) visit: u64,
    pub(super) drawer: u64,
    pub(super) viewport: egui::ViewportId,
}

#[derive(Default)]
struct LiveVisit {
    scope: Option<LiveScope>,
    observed: bool,
    floor: Option<Instant>,
}

impl LiveVisit {
    fn observe(&mut self, scope: Option<LiveScope>, now: Instant) -> bool {
        // A newly constructed drawer also has no evidence of when the
        // preceding account's sample was taken. Require a read in this visit.
        if !self.observed || self.scope != scope {
            self.floor = Some(now);
        }
        self.observed = true;
        self.scope = scope;
        scope.is_some()
    }

    fn retire(&mut self) {
        if self.scope.is_some() {
            self.observe(None, Instant::now());
        }
    }
}

#[cfg(test)]
#[test]
fn w52_decky_live_scope_retires_pre_switch_and_pre_wake_audio() {
    use crate::bigpicture::Playback;
    let t = Instant::now();
    let a = LiveScope { owner: 7, transport: 2, login: 3, playback: Playback::Steam(10),
        revision: 4, game_instance: 5, wake: 6, visit: 7, drawer: 8, viewport: egui::ViewportId::ROOT };
    let mut visit = LiveVisit::default();
    assert!(visit.observe(Some(a), t));
    assert_eq!(visit.floor, Some(t));
    let b = LiveScope { playback: Playback::Steam(11), revision: 5, game_instance: 6, ..a };
    let switched = t + Duration::from_millis(10);
    assert!(visit.observe(Some(b), switched));
    assert_eq!(visit.floor, Some(switched));
    assert!(visit.observe(Some(b), switched + Duration::from_millis(1)));
    assert_eq!(visit.floor, Some(switched));
    let woke = switched + Duration::from_secs(1);
    assert!(visit.observe(Some(LiveScope { wake: 7, ..b }), woke));
    assert_eq!(visit.floor, Some(woke));
    assert!(!visit.observe(None, woke + Duration::from_millis(1)));
    let relogin = woke + Duration::from_millis(2);
    assert!(visit.observe(Some(LiveScope { owner: 9, login: 9, ..b }), relogin));
    assert_eq!(visit.floor, Some(relogin));
}

#[derive(Default)]
pub(super) struct Panel {
    snapshot: Option<Snapshot>,
    picker_principal: Option<PickerPrincipal>,
    picker_install: Option<PickerInstallScope>,
    picker_probe: Option<Receiver<Option<PickerInstallScope>>>,
    picker_checking_same_root: bool,
    picker_refresh_focus: Option<PickerFocusAnchor>,
    picker_wait_feedback: Option<Id>,
    aux: PanelAux,
    snapshot_rev: u64,
    overlap_key: Option<(Option<u32>, u64, client::perf_profile::PerformanceProfile, model::SteamId, bool)>,
    overlap_notices: Vec<client::perf_profile::PluginConflictNotice>,
    row_cache: std::collections::HashMap<Id, RowMetrics>,
    management: management::Management,
    recovery: DisconnectRecovery,
    pending: Option<(Receiver<(Snapshot, PanelAux)>, JoinHandle<()>)>,
    detail: Option<(Option<PickerPluginIdentity>, SectionState)>,
    picker_input_fence: bool,
    picker_blocked_frame: Option<u64>,
    picker_return_focus: Option<PickerPluginIdentity>,
    picker_wait_release: bool,
    collection_disclosure: Option<CollectionDisclosure>,
    tech_review: Option<TechPanel>,
    wine_versions: wine_versions::Picker,
    host: Option<host::Host>,
    native_modals: native_modal::NativeModalHub,
    status_toast: Option<(&'static str, Instant)>,
    lock_screen_active: bool,
    fixture: bool,
    #[cfg(target_arch = "aarch64")]
    revoked: bool,
    bound: Option<(crate::bigpicture::Playback, Option<u32>, model::SteamId, bool)>,
    bound_login_epoch: Option<(u64, u64)>,
    live_visit: LiveVisit,
}

struct Snapshot {
    local: Inventory,
    runtime: Result<(), Failure>,
}

// A previous Loader projection is presentation data, never an open receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PickerPrincipal {
    owner: model::SteamId,
    logged_in: bool,
    login_epoch: (u64, u64),
    isolated: bool,
}

impl PickerPrincipal {
    fn can_retain(self) -> bool {
        self.owner != 0 && self.logged_in && !self.isolated
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PickerInstallScope {
    home: std::path::PathBuf,
    objects: [super::decky_picker_contract::ObjectProof; 3],
}

impl PickerInstallScope {
    // Only on the existing refresh worker. Match opened directory identity,
    // including mount, rather than trusting a path string or Loader reply.
    fn observe(home: &std::path::Path) -> Option<Self> {
        // An OS-managed home alias (for example /home -> /var/home)
        // need not rewrite the named provider. Never resolve links in the
        // two provider directories themselves.
        let home_dir = std::fs::canonicalize(home).ok()?;
        let root = home_dir.join("homebrew");
        let plugins = root.join("plugins");
        let objects = [
            native_modal::object_proof(&home_dir)?,
            native_modal::object_proof(&root)?,
            native_modal::object_proof(&plugins)?,
        ];
        objects.iter().all(|proof| proof.directory).then(|| Self {
            home: home.to_path_buf(),
            objects,
        })
    }
}

fn picker_install_retired(
    previous: Option<&PickerInstallScope>, current: Option<&PickerInstallScope>, refreshed: bool,
) -> bool {
    refreshed && previous.is_some_and(|old| current != Some(old))
}

fn picker_retired_install_focus(retired: bool, old_anchor: bool) -> Option<Id> {
    (retired && old_anchor).then(|| qa_id("decky-refresh"))
}

fn is_probe_fixture(inventory: &Inventory) -> bool {
    !inventory.unavailable
        && matches!(inventory.plugins.as_slice(), [item] if item.name == "Aurora Probe"
            && item.status == Status::Unknown && item.version.as_deref() == Some("1.0.0")
            && !item.root && item.api_version == Some(1))
}

fn retain_picker_on_failure(
    principal: Option<PickerPrincipal>,
    previous: Option<&PickerInstallScope>,
    observed: Option<&PickerInstallScope>,
    failure: Failure,
) -> bool {
    principal.is_some_and(PickerPrincipal::can_retain)
        && previous.is_some() && previous == observed
        && matches!(failure, Failure::Interrupted | Failure::NoLoader | Failure::Unreachable
            | Failure::Timeout | Failure::Busy | Failure::Invalid | Failure::Rejected)
}

pub(super) enum Navigation {
    #[cfg(any(test, target_arch = "aarch64"))]
    Open(usize),
    OpenPlugin(PickerPluginIdentity, u64),
    Manage,
    Store,
    Focus(&'static str),
    Back,
    Reconnect,
}

// A picker action names the actual record it was drawn from, never its
// rank. A new manifest with the same display name still needs a new selection.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PickerPluginIdentity {
    name: String,
    version: Option<String>,
    api_version: Option<u32>,
    root: bool,
}

impl From<&Plugin> for PickerPluginIdentity {
    fn from(p: &Plugin) -> Self {
        Self {
            name: p.name.clone(),
            version: p.version.clone(),
            api_version: p.api_version,
            root: p.root,
        }
    }
}

impl PickerPluginIdentity {
    fn resolve<'a>(&self, inventory: &'a Inventory) -> Option<&'a Plugin> {
        named_plugin(inventory, &self.name).filter(|p| {
            p.version == self.version && p.api_version == self.api_version && p.root == self.root
        })
    }
}

fn named_plugin<'a>(inventory: &'a Inventory, name: &str) -> Option<&'a Plugin> {
    if inventory.unavailable {
        return None;
    }
    let mut matches = inventory.plugins.iter().filter(|p| p.name == name);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

// A focus ID is a UI name hash, not manifest identity. Keep the exact
// original visible row across refresh, or land on a non-plugin control.
#[derive(Debug)]
enum PickerFocusAnchor {
    Manifest(PickerPluginIdentity),
    Unverified,
}

impl PickerFocusAnchor {
    fn capture(inventory: &Inventory, focus: Id, steam_picker: bool) -> Option<Self> {
        let plugin = inventory.plugins.iter().find(|p| {
            plugin_id(p) == focus && (!steam_picker || p.status != Status::Disabled)
        })?;
        Some(match named_plugin(inventory, &plugin.name) {
            Some(unique) => Self::Manifest(unique.into()),
            None => Self::Unverified,
        })
    }

    fn target(&self, inventory: Option<&Inventory>, steam_picker: bool) -> Id {
        match self {
            Self::Manifest(identity) => inventory.and_then(|i| identity.resolve(i))
                .filter(|p| !steam_picker || p.status != Status::Disabled)
                .map(plugin_id),
            Self::Unverified => None,
        }.unwrap_or_else(|| qa_id("decky-refresh"))
    }
}

fn picker_projection_key(p: &Plugin) -> (&str, Option<&str>, Option<u32>, bool, bool) {
    (&p.name, p.version.as_deref(), p.api_version, p.root, p.status == Status::Disabled)
}

fn same_picker_projection(old: &Inventory, new: &Inventory) -> bool {
    old.unavailable == new.unavailable
        && old.hidden_count == new.hidden_count
        && old.plugins.iter().map(picker_projection_key)
            .eq(new.plugins.iter().map(picker_projection_key))
}

fn picker_inventory_empty(inventory: &Inventory) -> bool {
    !inventory.unavailable && !inventory.truncated && inventory.unreadable == 0
        && inventory.hidden_count == 0 && inventory.plugins.is_empty()
}

// A saved Management/Store opener is not proof its control is still present.
// Reconcile only on Back, against the same snapshot/skin as the picker paint.
fn picker_shell_return_target(id: Id, installed: &Inventory, steam: bool, can_manage: bool) -> Id {
    let refresh = qa_id("decky-refresh");
    if id == refresh || !can_manage {
        return refresh;
    }
    let empty = picker_inventory_empty(installed);
    let empty_store = qa_id("decky-empty-store");
    let empty_manage = qa_id("decky-empty-manage");
    if id == empty_store && empty {
        return id;
    }
    if id == empty_manage && empty && steam {
        return id;
    }
    if id == qa_id("decky-store") || id == empty_store {
        return if steam { qa_id("decky-store") } else if empty { empty_store } else { refresh };
    }
    let manage = qa_id("decky-manage");
    if steam && let Some(footer) = picker_footer_target(id, installed) {
        return footer;
    }
    manage
}

fn picker_footer_target(id: Id, inventory: &Inventory) -> Option<Id> {
    let present = if id == qa_id("decky-disabled-footer") {
        inventory.plugins.iter().any(|p| p.status == Status::Disabled)
    } else if id == qa_id("decky-hidden-footer") {
        inventory.hidden_count > 0
    } else {
        return None;
    };
    Some(if present && !inventory.unavailable { id } else { qa_id("decky-manage") })
}

fn withdraw_loaded_state(inventory: &mut Inventory) {
    for p in &mut inventory.plugins {
        // A known disabled row must not reappear during an in-flight check.
        if p.status != Status::Disabled {
            p.status = Status::Unknown;
        }
        p.loaded_version = None;
    }
}

fn ready(p: &Plugin) -> bool {
    ready_for(p, grants::ConsentMode::native())
}

fn ready_for(p: &Plugin, mode: grants::ConsentMode) -> bool {
    p.status == Status::Loaded
        && p.version.is_some()
        && p.loaded_version == p.version
        && (matches!(p.api_version, Some(0 | 1 | 2)) || (p.api_version == Some(3) && !mode.strict_consent()))
        && (!loader::standard::HostSafetyPolicy::is_npu_plugin(&p.name)
            || !mode.strict_consent()
            || (p.api_version == Some(1)
                && p.version.as_deref() == Some(loader::standard::HostSafetyPolicy::NPU_AUDITED_VERSION)))
}

type BoundScope = (crate::bigpicture::Playback, Option<u32>, model::SteamId, bool);

fn modal_owner_current(bound: Option<BoundScope>, bound_epoch: Option<(u64, u64)>,
    current: BoundScope, login_epoch: (u64, u64)) -> bool
{
    bound.is_none_or(|scope| scope.2 == current.2 && scope.3 == current.3)
        && bound_epoch.is_none_or(|epoch| epoch == login_epoch)
}

/// Reconcile `bound` against `current = (target, detail_game, steam_id, logged_in)`.
/// Returns `true` when the signed-in account or login phase changed (forcing Host teardown).
/// When the same account remains signed in (`scope.2 == current.2 && scope.3 == current.3`),
/// updates `bound` in place so live target-game / detail changes do not tear down `Host`.
fn reconcile_bound_scope(bound: &mut Option<BoundScope>, current: BoundScope) -> bool {
    if let Some(scope) = *bound
        && scope != current
    {
        if scope.2 == current.2 && scope.3 == current.3 {
            *bound = Some(current);
            return false;
        }
        return true;
    }
    false
}

fn needs_collection_disclosure(plugin: &Plugin, owner: u64, logged_in: bool, isolated: bool) -> bool {
    !isolated
        && logged_in
        && owner != 0
        && !plugin.root
        && plugin.version.as_deref().is_some_and(|v| !v.is_empty())
        && !context::is_strictly_read_only_plugin(&plugin.name)
        && !management::is_npu_protected(&plugin.name)
        && !local_bridge::is_declared_plugin(plugin)
}

#[derive(Debug, PartialEq, Eq)]
enum CollectionStart {
    Ask,
    // Only an explicit one-view decision may carry a private Shelf scope.
    Open(Option<(u64, String, String)>),
}

fn collection_start(
    plugin: &Plugin,
    owner: u64,
    logged_in: bool,
    isolated: bool,
    mode: grants::ConsentMode,
    pending: &mut Option<CollectionDisclosure>,
) -> CollectionStart {
    // Consume decisions on every path, including a switch of mode or identity.
    let decision = pending.take();
    if !needs_collection_disclosure(plugin, owner, logged_in, isolated) {
        return CollectionStart::Open(None);
    }
    if !mode.strict_consent() {
        // Default product policy: every eligible local non-root plugin opens
        // with its own native inventory identity; there is no disclosure sheet.
        return CollectionStart::Open(Some((
            owner,
            plugin.name.clone(),
            plugin.version.clone().unwrap_or_default(),
        )));
    }
    match decision {
        Some(CollectionDisclosure::Deny) => CollectionStart::Open(None),
        Some(CollectionDisclosure::Allow { owner: approved, name, version })
            if approved == owner && name == plugin.name && plugin.version.as_deref() == Some(version.as_str()) =>
        {
            CollectionStart::Open(Some((approved, name, version)))
        }
        _ => CollectionStart::Ask,
    }
}

enum HostPrelude {
    Return(Option<Navigation>),
    PaintFailed,
    PaintLive,
}

struct HostFrameParts<'a> {
    host: &'a mut host::Host,
    native_modals: &'a native_modal::NativeModalHub,
    status_toast: &'a mut Option<(&'static str, Instant)>,
    wine_versions: &'a mut wine_versions::Picker,
    tech_review: &'a mut Option<TechPanel>,
    lock_screen_active: bool,
}

struct HostFrameOwner {
    owner: model::SteamId,
    logged_in: bool,
    isolated: bool,
    steam_picker: bool,
    live_lock_screen: bool,
}

fn prepare_host_frame<S: host::UiActionSink>(
    parts: HostFrameParts<'_>,
    rows: &mut DrawerRows<'_>,
    plugin: &Plugin,
    owner: HostFrameOwner,
    sink: &mut S,
    drain_host_ui_actions: impl FnOnce(&mut host::Host, &mut S),
) -> HostPrelude {
    let HostFrameParts {
        host,
        native_modals,
        status_toast,
        wine_versions,
        tech_review,
        lock_screen_active,
    } = parts;
    // Consume any terminal or identity-mismatched lifecycle transition before
    // native modals can return early and before queued UI actions can fire.
    if let Some(terminal_nav) = host.take_terminal_navigation(plugin) {
        wine_versions.reset();
        native_modals.retire();
        *status_toast = None;
        if let Some(t) = tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
        return match terminal_nav {
            Some(nav) => HostPrelude::Return(Some(nav)),
            None => HostPrelude::PaintFailed,
        };
    }
    if rows.active && !owner.live_lock_screen && !lock_screen_active {
        native_modals.resume();
    }
    if let Some(msg) = native_modals.take_status_toast()
        && should_surface_status_toast(msg)
    {
        if owner.steam_picker {
            sink.push_action(extensions::Action::Toast(msg.into()));
        } else {
            *status_toast = Some((msg, Instant::now() + Duration::from_secs(4)));
        }
    }
    if tech_review.as_ref().is_some_and(|t| {
        owner.live_lock_screen || !context::p08_local_surface()
            || !needs_collection_disclosure(plugin, owner.owner, owner.logged_in, owner.isolated)
            || !services::tech::is_plugin(&plugin.name) || t.source.owner != owner.owner
            || plugin.version.as_deref() != Some(t.source.version.as_str())
            || !t.live()
    }) {
        *tech_review = None;
    }
    if native_modals.has_active() {
        wine_versions.reset();
        if let Some(t) = tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
        let nav = native_modals.show(rows, || host.cancel_touch());
        if host.is_terminated() {
            native_modals.retire();
            *status_toast = None;
            if let Some(terminal_nav) = host.take_terminal_navigation(plugin).flatten() {
                return HostPrelude::Return(Some(terminal_nav));
            }
        }
        return HostPrelude::Return(nav);
    }
    if rows.active {
        host.resume();
    }
    // Drain notices even if the native collection review is
    // already open. A newly arrived consent/editor owns input.
    if let Some(nav) = host.prepare_show(rows.ui.ctx(), plugin) {
        wine_versions.reset();
        if host.is_terminated() {
            native_modals.retire();
            *status_toast = None;
        }
        if let Some(t) = tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
        return HostPrelude::Return(Some(nav));
    }
    if host.is_terminated() {
        wine_versions.reset();
        native_modals.retire();
        *status_toast = None;
        if let Some(t) = tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
        return HostPrelude::PaintFailed;
    }
    drain_host_ui_actions(&mut *host, sink);
    if let Some(terminal_nav) = host.take_terminal_navigation(plugin) {
        wine_versions.reset();
        native_modals.retire();
        *status_toast = None;
        if let Some(t) = tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
        return match terminal_nav {
            Some(nav) => HostPrelude::Return(Some(nav)),
            None => HostPrelude::PaintFailed,
        };
    }
    HostPrelude::PaintLive
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel();
        self.native_modals.retire();
    }
}

impl Panel {
    fn sync_picker_principal(&mut self, next: PickerPrincipal) -> bool {
        let changed = self.picker_principal.replace(next).is_some_and(|old| old != next);
        if changed {
            self.cancel();
            self.snapshot = None;
            self.picker_install = None;
            self.aux = PanelAux::default();
            self.recovery = DisconnectRecovery::default();
            self.picker_input_fence = true;
            update_cached_plugin_names(&Inventory::default(), false);
        }
        changed
    }

    fn picker_changed(&mut self) {
        self.snapshot_rev = self.snapshot_rev.wrapping_add(1);
        self.overlap_key = None;
        self.row_cache.clear();
    }

    fn picker_open_navigation(&self, identity: PickerPluginIdentity) -> Navigation {
        // The identity remains useful for focus, but only this exact painted
        // catalog revision may supply a deferred Open action.
        Navigation::OpenPlugin(identity, self.snapshot_rev)
    }

    fn picker_activation_blocked(&mut self, frame: u64, active_pass: bool) -> bool {
        if active_pass && std::mem::take(&mut self.picker_input_fence) {
            self.picker_blocked_frame = Some(frame);
        }
        self.picker_input_fence || self.picker_blocked_frame == Some(frame)
    }

    fn picker_return_target(&self, identity: &PickerPluginIdentity) -> Id {
        self.snapshot.as_ref()
            .and_then(|s| identity.resolve(&s.local))
            .filter(|p| p.status != Status::Disabled)
            .map(plugin_id).unwrap_or_else(|| qa_id("decky-refresh"))
    }

    fn take_picker_return_target(&mut self, active_pass: bool) -> Option<Id> {
        // A retained snapshot during checking is not the list we are
        // returning to: its rows can be wholly absent until the new probe
        // settles. Do not let a temporary Refresh focus consume this anchor.
        if !active_pass || self.pending.is_some() || self.snapshot.is_none() {
            return None;
        }
        let identity = self.picker_return_focus.take()?;
        self.picker_input_fence = true;
        Some(self.picker_return_target(&identity))
    }

    fn steam_reserved(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| matches!(s.runtime, Err(Failure::Steam)))
    }

    fn loader_condition(&self) -> Option<loader::standard::LoaderCondition> {
        let snapshot = self.snapshot.as_ref()?;
        let err = snapshot.runtime.err()?;
        let presence = loader::standard::LocalPresence::from_inventory(&snapshot.local);
        Some(loader::standard::classify_failure(err, presence))
    }

    fn status_notice(&self) -> Option<&'static str> {
        self.loader_condition().map(condition_error_text)
    }

    fn picker_status_notice(&self, installed: &Inventory) -> Option<&'static str> {
        match self.loader_condition() {
            Some(loader::standard::LoaderCondition::NotInstalled) => Some(if installed.unavailable {
                t!("Decky Loader is not installed.")
            } else {
                condition_error_text(loader::standard::LoaderCondition::NotInstalled)
            }),
            Some(loader::standard::LoaderCondition::Stopped) => Some(t!("Decky Loader is not running.")),
            Some(loader::standard::LoaderCondition::Unreachable) => Some(t!("Could not connect to Decky Loader.")),
            Some(loader::standard::LoaderCondition::Other(Failure::Version)) => Some(
                if self.aux.picker_install.is_none() {
                    t!("The local Decky plugin folder could not be verified.")
                } else {
                    t!("Loader did not report a usable version.")
                },
            ),
            _ => self.status_notice(),
        }
    }

    pub(super) fn update_dot(&self,f:&Frame<'_>,ctx:&egui::Context)->bool{
        if self.fixture||self.lock_screen_active||isolated_probe()||!dedicated_session()
            ||self.pending.is_some()||f.app.exiting{return false;}
        let principal=PickerPrincipal{owner:f.app.state.steam_id,
            logged_in:f.app.state.phase==client::state::Phase::LoggedIn,
            login_epoch:(f.app.state.launch_epoch,f.app.qam_identity_epochs().0),
            isolated:f.app.demo};
        if !principal.can_retain()||self.picker_principal!=Some(principal){return false;}
        let Some(remaining)=self.management.update_dot_remaining(f,Instant::now()) else{return false;};
        // Only one bounded expiry wake, never a periodic poll or request.
        ctx.request_repaint_after(remaining);
        true
    }

    pub(super) fn plugin_counts(&self) -> super::perf_status::DeckyPluginsStatus {
        let Some(snapshot) = &self.snapshot else {
            return super::perf_status::DeckyPluginsStatus::Unavailable;
        };
        use super::perf_status::DeckyPluginsStatus;
        if snapshot.runtime.is_err() {
            return self.aux.picker_local_count
                .unwrap_or_else(|| (!snapshot.local.unavailable).then_some(snapshot.local.plugins.len()))
                .map_or(DeckyPluginsStatus::Unavailable, |installed| DeckyPluginsStatus::InstalledLocal { installed });
        }
        if snapshot.local.unavailable {
            return DeckyPluginsStatus::Unavailable;
        }
        let total = snapshot.local.plugins.len();
        let active = snapshot.local.plugins.iter().filter(|p| p.status == Status::Loaded).count();
        super::perf_status::DeckyPluginsStatus::Verified { active, total }
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn detail_changed(&self, detail: Option<u32>) -> bool {
        self.bound.is_some_and(|(_, previous, _, _)| previous != detail)
    }

    // Drop the entire renderer generation, including outstanding reviews.
    // Returning to the picker requires a fresh, explicit user selection.
    #[cfg(target_arch = "aarch64")]
    pub(super) fn revoke_view(&mut self, section: &mut SectionState) -> bool {
        if self.management.is_open() {
            self.cancel();
            *section = SectionState::default();
        } else if self.detail.is_none() || !self.back(section) {
            return false;
        }
        // The next guard still owns cleanup of pending input in each layer.
        self.revoked = true;
        true
    }

    pub(super) fn cancel(&mut self) {
        self.live_visit.retire();
        self.picker_changed();
        self.management.close();
        self.native_modals.retire();
        self.status_toast = None;
        self.wine_versions.reset();
        self.detail = None;
        self.picker_input_fence = false;
        self.picker_blocked_frame = None;
        self.picker_return_focus = None;
        self.picker_wait_release = false;
        self.picker_refresh_focus = None;
        self.picker_probe = None;
        self.picker_checking_same_root = false;
        self.picker_wait_feedback = None;
        self.collection_disclosure = None;
        self.tech_review = None;
        self.host = None;
        self.bound = None;
        self.bound_login_epoch = None;
        self.fixture = false;
        if let Some((_, handle)) = self.pending.take() {
            handle.abort();
            // An interrupted probe never licenses retaining the prior scope.
            self.snapshot = None;
            self.picker_install = None;
        }
    }

    pub(super) fn set_lock_screen_active(&mut self, active: bool) {
        if self.lock_screen_active != active {
            // Revocation and restoration both retire a previously painted
            // action, even if the plugin list itself did not change.
            self.picker_changed();
            self.picker_input_fence = true;
        }
        self.lock_screen_active = active;
        if active {
            self.native_modals.suspend();
            self.wine_versions.reset();
            self.tech_review = None;
        }
    }

    pub(super) fn has_always_render_host(&self) -> bool {
        self.detail.is_some()
            && !self.management.is_open()
            && self.host.as_ref().is_some_and(host::Host::always_render)
    }

    pub(super) fn pause_or_cancel(&mut self) {
        self.live_visit.retire();
        self.native_modals.suspend();
        self.wine_versions.reset();
        if self.has_always_render_host() {
            self.reset_collection_entry();
            if let Some(host) = self.host.as_mut() {
                host.pause();
            }
            if let Some((_, handle)) = self.pending.take() {
                handle.abort();
                self.snapshot = None;
                self.picker_install = None;
                self.picker_probe = None;
                self.picker_checking_same_root = false;
                self.picker_wait_feedback = None;
                self.picker_refresh_focus = None;
            }
        } else {
            self.cancel();
        }
    }

    /// Revoke nested state even without a drawable frame. Returning to the
    /// picker is deliberate: simply dropping the host reopens the same detail.
    #[cfg(target_arch = "aarch64")]
    pub(super) fn detach_if_stale(
        &mut self,
        focused: bool,
        target: crate::bigpicture::Playback,
        detail: Option<u32>,
        state: &client::State,
    ) -> bool {
        let current = (target, detail, state.steam_id, state.phase == client::state::Phase::LoggedIn);
        let revoked = std::mem::take(&mut self.revoked);
        if focused && self.bound.is_none_or(|previous| previous == current)
            && self.bound_login_epoch.is_none_or(|(epoch, _)| epoch == state.launch_epoch)
        {
            return revoked;
        }
        if self.detail.is_none() && self.host.is_none() && !self.management.is_open() {
            return revoked;
        }
        self.cancel();
        true
    }

    fn start(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.pending.is_some() || !dedicated_session() {
            return;
        }
        // A cancelled refresh must not leave a previous successful runtime
        // snapshot active, while keeping local plugin inventory visible.
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.runtime = Err(Failure::Interrupted);
            withdraw_loaded_state(&mut snapshot.local);
        }
        self.aux.picker_local_count = Some(None);
        let saved_order = f.app.prefs.decky_plugin_order.clone();
        let (tx, rx) = mpsc::channel();
        let (probe_tx, probe_rx) = mpsc::channel();
        self.picker_probe = Some(probe_rx);
        self.picker_checking_same_root = false;
        self.picker_wait_feedback = None;
        let isolated = isolated_probe();
        let task = f.app._rt.spawn(async move {
            let (mut local, mut aux) = tokio::task::spawn_blocking(|| {
                let home = directories::BaseDirs::new();
                let before = home.as_ref().and_then(|d| PickerInstallScope::observe(d.home_dir()));
                let inv = home.as_ref().map(|d| Inventory::scan_at(d.home_dir()))
                    .unwrap_or_else(|| Inventory { unavailable: true, ..Default::default() });
                let picker_install = before.filter(|scope| {
                    PickerInstallScope::observe(&scope.home).as_ref() == Some(scope)
                });
                let (perf_store, _) =
                    client::perf_profile::load_from_path(&client::perf_profile::default_profiles_path());
                let armada_tweaks_active = client::perf_profile::read_armada_tweaks_active(None);
                let rollback_versions = management::scan_rollback_versions();
                let picker_local_count = Some((!inv.unavailable).then_some(inv.plugins.len()));
                (
                    inv,
                    PanelAux {
                        perf_store,
                        armada_tweaks_active,
                        rollback_versions,
                        picker_install,
                        picker_local_count,
                    },
                )
            })
            .await
            .unwrap_or_else(|_| {
                (
                    Inventory {
                        unavailable: true,
                        ..Default::default()
                    },
                    PanelAux::default(),
                )
            });
            if probe_tx.send(aux.picker_install.clone()).is_ok() {
                ctx.request_repaint();
            }
            let mut runtime = if isolated {
                Err(Failure::NoLoader)
            } else {
                loader::manage::inspect()
                    .await
                    .map(|state| management::apply_to_picker(&mut local, &state, &saved_order))
            };
            // Do not let a replacement during the asynchronous inspection
            // acquire the previous root's list or the new root's permissions.
            if let Some(scope) = aux.picker_install.take() {
                aux.picker_install = tokio::task::spawn_blocking(move || {
                    let after = PickerInstallScope::observe(&scope.home)?;
                    (after == scope).then_some(after)
                }).await.ok().flatten();
            }
            if aux.picker_install.is_none() {
                aux.picker_local_count = Some(None);
                if runtime.is_ok() && !local.unavailable {
                    runtime = Err(Failure::Version);
                }
            }
            if tx.send((Snapshot { local, runtime }, aux)).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
    }

    fn reset_reconnect_backoffs(&mut self) {
        if self.steam_reserved() {
            return;
        }
        self.recovery.on_manual_reconnect();
        loader::reset_connect_backoff();
        host::reset_recoverable_plugin_backoff();
    }

    fn reset_manual_refresh_backoffs(&mut self) {
        // Explicit user Refresh starts a fresh probe across NotInstalled,
        // Stopped, Auth/NotDeckyService circuit trips, and post-Steam exits.
        // Automatic DisconnectRecovery::poll keeps its backoff & Steam hard
        // yield, and connect_once() still runs check_session() before touching
        // Decky so a live official Steam session remains blocked.
        self.recovery.on_manual_reconnect();
        loader::reset_connect_backoff();
    }

    fn manual_reconnect(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.steam_reserved() {
            return;
        }
        self.reset_reconnect_backoffs();
        self.start(f, ctx.clone());
        ctx.request_repaint();
    }

    fn collect(&mut self) -> bool {
        let Some((rx, _)) = &self.pending else {
            return false;
        };
        if let Some(observed) = self.picker_probe.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.picker_probe = None;
            self.picker_checking_same_root = self.picker_install.is_some()
                && self.picker_install == observed
                && self.picker_principal.is_some_and(PickerPrincipal::can_retain);
        }
        let (mut snapshot, mut aux) = match rx.try_recv() {
            Ok(pair) => pair,
            Err(TryRecvError::Empty) => return false,
            // No final directory witness: a disconnected worker cannot
            // endorse the in-flight or a previous list.
            Err(TryRecvError::Disconnected) => (
                Snapshot {
                    local: Inventory { unavailable: true, ..Default::default() },
                    runtime: Err(Failure::Interrupted),
                },
                PanelAux::default(),
            ),
        };
        let changed = match snapshot.runtime {
            Ok(()) => {
                self.recovery.on_connected();
                self.picker_install = if !snapshot.local.unavailable
                    && self.picker_principal.is_some_and(PickerPrincipal::can_retain) {
                    aux.picker_install.take()
                } else { None };
                self.snapshot.as_ref().is_none_or(|old| !same_picker_projection(&old.local, &snapshot.local))
            }
            Err(failure) => {
                let _ = self.recovery.record_failure(failure, Instant::now());
                if retain_picker_on_failure(
                    self.picker_principal, self.picker_install.as_ref(), aux.picker_install.as_ref(), failure,
                ) && let Some(old) = &mut self.snapshot {
                    // Keep original order and hidden/disabled decisions for
                    // surviving rows. Fresh disk evidence can retire a stale
                    // row, but never admit a new or replacement row.
                    let mut local = std::mem::take(&mut old.local);
                    let changed = local.prune_stale_picker_rows(&snapshot.local);
                    local.loader_installed = snapshot.local.loader_installed;
                    local.unreadable = snapshot.local.unreadable;
                    local.truncated |= snapshot.local.truncated;
                    withdraw_loaded_state(&mut local);
                    snapshot.local = local;
                    changed
                } else {
                    self.picker_install = None;
                    // The explicitly isolated synthetic probe keeps its
                    // original separate preview entry, never a picker grant.
                    if !(isolated_probe() && is_probe_fixture(&snapshot.local)) {
                        snapshot.local.plugins.clear();
                        snapshot.local.authors.clear();
                        snapshot.local.hidden_count = 0;
                    }
                    self.snapshot.as_ref().is_none_or(|old| !same_picker_projection(&old.local, &snapshot.local))
                }
            }
        };
        if snapshot.runtime.is_ok() {
            update_cached_plugin_names(&snapshot.local, true);
        } else {
            update_cached_plugin_names(&Inventory::default(), false);
        }
        self.picker_changed();
        self.aux = aux;
        self.picker_probe = None;
        self.picker_checking_same_root = false;
        self.picker_wait_feedback = None;
        // Even an unchanged order replaces the checking header and makes
        // rows actionable again. Input aimed at the loading pass must expire.
        self.picker_input_fence = true;
        self.snapshot = Some(snapshot);
        self.pending = None;
        changed
    }

    pub(super) fn project_live(
        &mut self, scope: Option<LiveScope>, now: Instant, hud_level: Option<u8>,
        observed_mute: impl FnOnce(Option<Instant>) -> Option<bool>,
    ) -> LiveState {
        let scope = scope.filter(|_| !self.fixture && !self.lock_screen_active && !isolated_probe());
        if !self.live_visit.observe(scope, now) { return LiveState::default(); }
        LiveState {
            muted: observed_mute(self.live_visit.floor),
            hud_level: hud_level.filter(|level| *level <= 4),
        }
    }

    fn publish_live_visual_state(
        &mut self,
        ctx: &egui::Context,
        visual_prefs: theme_bridge::DeckyVisualPrefs,
        live_lock_screen: bool,
    ) {
        let changed = ctx.data_mut(|d| {
            let key = Id::unique(theme_bridge::VISUAL_PREF_CACHE_KEY);
            let css_key = Id::unique(native_modal::LIVE_THEME_CTX_KEY);
            let lock_key = Id::unique(native_modal::LIVE_LOCK_CTX_KEY);
            let css_changed = d.get_temp::<theme_bridge::DeckyVisualPrefs>(key) != Some(visual_prefs)
                || d.get_temp_raw(egui::util::id_type_map::RawKey::new::<String>(css_key)).is_none();
            if css_changed {
                d.insert_temp(css_key, visual_prefs.render_css_variables());
                d.insert_temp(key, visual_prefs);
                d.insert_temp(Id::unique("aurora_decky_live_reduced_motion"), visual_prefs.reduced_motion);
                d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), visual_prefs.high_contrast);
                d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), visual_prefs.clamped_ui_scale_pct());
            }
            let lock_changed = d.get_temp::<bool>(lock_key).unwrap_or(false) != live_lock_screen;
            d.insert_temp(lock_key, live_lock_screen);
            css_changed || lock_changed
        });
        if changed
            && let Some(host) = self.host.as_mut()
        {
            host.sync_live_theme();
        }
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &mut Frame<'_>,
        target: crate::bigpicture::Playback,
        detail_game: Option<u32>,
        context_ready: bool,
        accessibility: (bool, bool, u8),
        mut live: LiveState,
    ) -> Option<Navigation> {
        let current = (
            target,
            detail_game,
            f.app.state.steam_id,
            f.app.state.phase == client::state::Phase::LoggedIn,
        );
        // A same-ID relogin is also a new receipt scope. Retire before any
        // pending popup, status toast or picker path can paint for the next user.
        let login_epoch = (f.app.state.launch_epoch, f.app.qam_identity_epochs().0);
        if self.sync_picker_principal(PickerPrincipal {
            owner: current.2, logged_in: current.3, login_epoch,
            isolated: f.app.demo || isolated_probe(),
        }) {
            rows.ui.ctx().request_repaint();
            return Some(Navigation::Focus("decky-refresh"));
        }
        if !modal_owner_current(self.bound, self.bound_login_epoch, current, login_epoch) {
            self.cancel();
            rows.ui.ctx().request_repaint();
            return Some(Navigation::Focus("decky-refresh"));
        }
        if self.host.is_none() || !context_ready || self.lock_screen_active {
            self.native_modals.suspend();
        }
        // Same merged interface policy as the current launcher frame,
        // never the unrelated FPS counter high-contrast setting.
        let (reduced_motion, high_contrast, scale_pct) = accessibility;
        let skin = if crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(rows.ui.ctx()) {
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode
        } else {
            crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault
        };
        let visual_prefs = theme_bridge::DeckyVisualPrefs::from_active_skin(
            skin, reduced_motion, high_contrast, scale_pct,
        );
        let steam_picker = visual_prefs.skin == theme_bridge::DeckySkinTheme::SteamGameMode;
        let live_lock_screen = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<bool>(Id::unique(native_modal::LOCK_SCREEN_CTX_KEY)))
            .unwrap_or(self.lock_screen_active);
        self.publish_live_visual_state(rows.ui.ctx(), visual_prefs, live_lock_screen);
        if live_lock_screen { self.native_modals.suspend(); self.live_visit.retire(); live = LiveState::default(); }
        if self.status_toast.is_some_and(|(_, until)| Instant::now() >= until) {
            self.status_toast = None;
        }
        if self.management.is_open() {
            if self.bound.is_some_and(|scope| scope != current) {
                self.cancel();
                rows.ui.ctx().request_repaint();
                return Some(Navigation::Focus("decky-refresh"));
            }
            self.bound = Some(current);
            self.bound_login_epoch = Some(login_epoch);
            return self.management.show(rows, f);
        }
        let prior_plugin_focus = self.snapshot.as_ref().and_then(|s| {
            PickerFocusAnchor::capture(&s.local, rows.focus.current?, steam_picker)
        });
        let returning = self.management.sync_picker(&mut self.snapshot, &f.app.prefs.decky_plugin_order);
        if returning {
            // Management returns its own fresh catalog, not a directory
            // witness for this refresh worker's previous scope.
            self.picker_install = None;
            self.aux.picker_local_count = Some(None);
            self.picker_changed();
            if let Some(snapshot) = &self.snapshot
                && snapshot.runtime.is_ok()
            {
                update_cached_plugin_names(&snapshot.local, true);
            } else {
                update_cached_plugin_names(&Inventory::default(), false);
            }
            rows.ui.ctx().request_repaint();
        }
        let was_checking = self.pending.is_some();
        let previous_install = was_checking.then(|| self.picker_install.clone()).flatten();
        let projection_changed = self.collect();
        let refreshed = was_checking && self.pending.is_none();
        let retired_install = picker_install_retired(
            previous_install.as_ref(), self.picker_install.as_ref(), refreshed,
        );
        let retired_return = retired_install && self.picker_return_focus.take().is_some();
        if retired_install && let Some((identity, list)) = self.detail.as_mut() {
            // Even identical metadata cannot retain an old host/focus across
            // a proven replacement/loss of its installation root.
            *identity = None;
            list.focus = Default::default();
            list.focus.current = Some(qa_id("decky-refresh"));
            list.steam_manual_row = None;
            list.scroll.target = list.scroll.pos;
            let _ = list.scroll.cancel_drawer_gesture();
            self.native_modals.retire();
            return Some(Navigation::Back);
        }
        if returning || projection_changed || refreshed {
            self.picker_input_fence = true;
            let remembered = self.picker_refresh_focus.take();
            let prior_plugin_focus = prior_plugin_focus.as_ref().or(remembered.as_ref());
            if self.detail.is_none() && let Some(target) = picker_retired_install_focus(
                retired_install, prior_plugin_focus.is_some() || retired_return,
            ) {
                rows.focus.current = Some(target);
                rows.focus.by_pointer = false;
                rows.focus.moved = true;
            } else if steam_picker && self.detail.is_none()
                && let Some(id) = rows.focus.current
                && let Some(snapshot) = &self.snapshot
                && let Some(target) = picker_footer_target(id, &snapshot.local)
            {
                rows.focus.current = Some(target);
                rows.focus.by_pointer = false;
                rows.focus.moved = true;
            } else if self.detail.is_none() && let Some(anchor) = prior_plugin_focus {
                rows.focus.current = Some(anchor.target(self.snapshot.as_ref().map(|s| &s.local), steam_picker));
                rows.focus.by_pointer = false;
                // Restore against the new row geometry, including a sticky header.
                rows.focus.moved = true;
            }
        }
        if self.snapshot.is_none() && self.pending.is_none() && rows.active {
            self.start(f, rows.ui.ctx().clone());
        }
        if !context_ready && self.detail.is_some() {
            self.native_modals.suspend();
            self.wine_versions.reset();
            return Some(Navigation::Back);
        }
        if let Some((identity, _)) = &self.detail {
            let Some(snapshot) = self.snapshot.as_ref() else {
                return Some(Navigation::Back);
            };
            let Some(plugin) = identity.as_ref().and_then(|id| id.resolve(&snapshot.local))
                .filter(|p| !steam_picker || p.status != Status::Disabled)
            else {
                return Some(Navigation::Back);
            };
            if self.fixture || (snapshot.runtime.is_ok() && ready(plugin)) {
                if self.bound != Some(current) {
                    self.native_modals.cancel_all();
                    self.status_toast = None;
                    self.wine_versions.reset();
                    if let Some(t) = self.tech_review.as_mut() { t.entry = P08Entry::default(); }
                }
                if reconcile_bound_scope(&mut self.bound, current) {
                    return Some(Navigation::Back);
                }
                if !self.fixture && !management::plugin_can_load(&plugin.name) {
                    if self.host.is_some() {
                        self.native_modals.retire();
                        self.status_toast = None;
                        self.host = None;
                        self.wine_versions.reset();
                        self.tech_review = None;
                        return Some(Navigation::Focus("decky-back"));
                    }
                    let health = management::plugin_health(&plugin.name);
                    let rollback_ver = self.aux.rollback_versions.get(&plugin.name).map(String::as_str);
                    return quarantine_view(
                        rows,
                        plugin,
                        health,
                        rollback_ver,
                        dedicated_session()
                            && !self.steam_reserved()
                            && !isolated_probe(),
                    );
                }
                if self.host.is_none() && rows.active {
                    let logged_in = f.app.state.phase == client::state::Phase::LoggedIn;
                    let isolated = self.fixture || f.app.demo;
                    let owner = f.app.state.steam_id;
                    self.bound = Some(current);
                    self.bound_login_epoch = Some(login_epoch);
                    let approved = match collection_start(
                        plugin, owner, logged_in, isolated, grants::ConsentMode::native(), &mut self.collection_disclosure,
                    ) {
                        CollectionStart::Ask => {
                            return collection_disclosure_sheet(rows, plugin, owner, &mut self.collection_disclosure);
                        }
                        CollectionStart::Open(scope) => scope,
                    };
                    let mut info = if self.fixture {
                        serde_json::json!({"language":"schinese","apps":[],"game":null})
                    } else {
                        context::snapshot(f, target, detail_game, live)
                    };
                    if let Some(obj) = info.as_object_mut() {
                        let css = rows.ui.ctx().data(|d| d.get_temp::<String>(Id::unique(native_modal::LIVE_THEME_CTX_KEY)))
                            .unwrap_or_else(|| visual_prefs.render_css_variables());
                        obj.insert("themeCss".to_owned(), serde_json::Value::String(css));
                        obj.insert("lockScreenActive".to_owned(), serde_json::Value::Bool(live_lock_screen));
                    }
                    let disclosure = approved.as_ref().map(|(id, name, ver)| (*id, name.as_str(), ver.as_str()));
                    self.tech_review = disclosure.and_then(|(approved, name, version)| {
                        if live_lock_screen || !context::p08_local_surface()
                            || !needs_collection_disclosure(plugin, owner, logged_in, isolated)
                            || name != plugin.name || plugin.version.as_deref() != Some(version)
                        { return None; }
                        let source = services::tech::Source::disclosed(owner, approved, name, version, &mut info)?;
                        // Source::disclosed just minted this marker in native-owned
                        // info. No web message or candidate supplies the view identity.
                        let token = info.get("auroraNativeReview")?.as_str()?.parse().ok()?;
                        Some(TechPanel::new(source, token))
                    });
                    // Synchronous native ownership: every concrete Host gets
                    // a new hub, not whatever a late runtime finds in Context.
                    self.native_modals.retire();
                    self.status_toast = None;
                    self.native_modals = Default::default();
                    if live_lock_screen || self.lock_screen_active { self.native_modals.suspend(); }
                    self.host = Some(host::Host::start(f, rows, plugin, info, self.fixture,
                        disclosure, self.native_modals.clone()));
                }
                if let Some(h) = self.host.as_mut() {
                    let paint_live = match prepare_host_frame(
                        HostFrameParts {
                            host: &mut *h,
                            native_modals: &self.native_modals,
                            status_toast: &mut self.status_toast,
                            wine_versions: &mut self.wine_versions,
                            tech_review: &mut self.tech_review,
                            lock_screen_active: self.lock_screen_active,
                        },
                        rows,
                        plugin,
                        HostFrameOwner {
                            owner: current.2,
                            logged_in: current.3,
                            isolated: self.fixture || f.app.demo,
                            steam_picker,
                            live_lock_screen,
                        },
                        &mut *f,
                        |h, f| h.drain_ui_actions(f, live),
                    ) {
                        HostPrelude::Return(nav) => return nav,
                        HostPrelude::PaintFailed => false,
                        HostPrelude::PaintLive => true,
                    };
                    if paint_live {
                        if let Some(t) = self.tech_review.as_mut() {
                            // An active local OSK disables the background rows but
                            // still mirrors its draft in the authorized editor.
                            if (rows.active || t.text_edit.is_some()) && h.allows_collection_entry() {
                                if t.show(rows, f, plugin) {
                                    h.cancel_touch();
                                    return None;
                                }
                            } else {
                                t.entry = P08Entry::default();
                                t.text_edit = None;
                            }
                        }
                        // Native subpage only in the verified Wine Cellar view. The plugin
                        // websocket never receives this API or selects a Wine version.
                        if rows.active && !live_lock_screen && !self.fixture && !f.app.demo
                            && wine_versions::is_dashboard(plugin) && context::p08_local_surface()
                            && !grants::ConsentMode::native().strict_consent() && h.allows_wine_version_entry()
                        {
                            if self.wine_versions.show(rows, f, target, detail_game) {
                                h.cancel_touch();
                                return None;
                            }
                        } else {
                            self.wine_versions.reset();
                        }
                        if !steam_picker
                            && let Some((toast, _)) = self.status_toast
                            && should_surface_status_toast(toast)
                        {
                            rows.note(toast);
                        }
                    }
                    // The scope is native inventory identity, never plugin-supplied UI
                    // text. It changes only the guide shown in the native review.
                    let nav = with_vela_review_scope(vela_0251_review_identity(plugin), || h.show_prepared(rows, plugin));
                    if matches!(nav, Some(Navigation::Reconnect)) {
                        self.wine_versions.reset();
                        self.native_modals.retire();
                        self.status_toast = None;
                        self.tech_review = None;
                        self.host = None;
                        self.manual_reconnect(f, rows.ui.ctx().clone());
                        return Some(Navigation::Back);
                    }
                    return nav;
                }
                return None;
            }
            if self.host.is_some() {
                self.native_modals.retire();
                self.status_toast = None;
                self.host = None;
                self.wine_versions.reset();
                self.tech_review = None;
                let detail_error = self.pending.is_none().then(|| snapshot.runtime.err()).flatten();
                let target = plugin_subpage_focus(false, None, detail_error);
                return Some(Navigation::Focus(target));
            }
            let nav = details(rows, plugin, snapshot.runtime, self.pending.is_some());
            if matches!(nav, Some(Navigation::Reconnect)) {
                self.manual_reconnect(f, rows.ui.ctx().clone());
                return Some(Navigation::Back);
            }
            return nav;
        }
        if self.pending.is_none() && self.snapshot.is_some() && rows.active {
            match self.recovery.poll(Instant::now()) {
                RecoveryDecision::RetryNow { .. } => {
                    self.recovery.on_attempt_started();
                    self.start(f, rows.ui.ctx().clone());
                }
                RecoveryDecision::Wait { remaining, .. } => {
                    rows.ui
                        .ctx()
                        .request_repaint_after(remaining.max(Duration::from_millis(50)));
                }
                RecoveryDecision::Ready
                | RecoveryDecision::ManualRequired
                | RecoveryDecision::YieldedToSteam => {}
            }
        }
        // Keep navigation and the row registered, but never open on the
        // first painted frame that replaces the input's source list/detail.
        let authoritative_picker_pass = rows.active && !rows.ui.ctx().will_discard()
            && !rows.ui.is_sizing_pass() && !live_lock_screen && !self.lock_screen_active;
        let active_picker_pass = authoritative_picker_pass && context_ready;
        if let Some(target) = self.take_picker_return_target(active_picker_pass) {
            rows.focus.current = Some(target);
            rows.focus.by_pointer = false;
            // Resolve the current row geometry (including reordering) through
            // the parent's existing sticky header/scroll focus-follow path.
            rows.focus.moved = true;
        }
        let block_picker_action = self.picker_activation_blocked(
            rows.ui.ctx().cumulative_frame_nr(), active_picker_pass,
        ) || !authoritative_picker_pass;
        if block_picker_action || self.picker_wait_release {
            self.picker_wait_release = rows.ui.input(|i| i.pointer.primary_down());
            rows.focus.retire_drawer_pointer_for_repaint();
        }
        if self.pending.is_some() || self.snapshot.is_none() {
            if self.picker_refresh_focus.is_none() {
                self.picker_refresh_focus = prior_plugin_focus;
            }
            if steam_picker {
                let actions = [SteamHeaderAction {
                    id: qa_id("decky-refresh"),
                    glyph: icons::REFRESH,
                    tooltip: t!("Refresh"),
                    dimmed: true,
                    warning_dot: false,
                }];
                let spec = SteamDeckyHeaderSpec {
                    back_id: None,
                    title: t!("Decky"),
                    pill: "",
                    actions: &actions,
                };
                return with_steam_decky_header(rows, "decky-root-loading", spec, |body, _| {
                    // Cached rows remain navigable, but cannot queue a host open.
                    body.note(t!("Checking installed plugins and Decky Loader…"));
                    if let Some(snapshot) = self.snapshot.as_ref()
                        && self.picker_checking_same_root && context_ready
                        && !snapshot.local.unavailable
                    {
                        pending_picker_rows(body, &snapshot.local, true, &mut self.row_cache,
                            block_picker_action, &mut self.picker_wait_feedback);
                    }
                    None
                });
            }
            rows.heading(t!("Decky"));
            rows.note(t!("Checking installed plugins and Decky Loader…"));
            if let Some(snapshot) = self.snapshot.as_ref()
                && self.picker_checking_same_root && context_ready
                && !snapshot.local.unavailable
            {
                pending_picker_rows(rows, &snapshot.local, false, &mut self.row_cache,
                    block_picker_action, &mut self.picker_wait_feedback);
            }
            return None;
        }
        let active_app = match target {
            crate::bigpicture::Playback::Steam(id) if id != 0 => Some(id),
            crate::bigpicture::Playback::Shortcut { profile: Some(id), .. } if id != 0 => Some(id),
            _ => detail_game.filter(|&id| id != 0),
        };
        let active_profile = rows.ui.ctx().data(|d| d.get_temp::<client::perf_profile::PerformanceProfile>(
            Id::unique(super::perf_profile::ACTIVE_PERF_PROFILE_CTX_KEY),
        )).unwrap_or_else(|| self.aux.perf_store.active_profile(active_app));
        // Profile equality is its content revision: unrelated repaint ticks are not.
        let key = (active_app, self.snapshot_rev, active_profile, current.2, current.3);
        use super::framegen_status::{PipelinePreferenceScope, current_pipeline_preference,
            game_pipeline_intent, publish_pipeline_preference};
        let preference_now = Instant::now();
        let preference_scope = if rows.active && context_ready && !self.fixture && !f.app.demo
            && !f.app.exiting && !isolated_probe() && current.3 && !rows.ui.ctx().will_discard() {
            match target {
                crate::bigpicture::Playback::Steam(app) if f.app.state.playing == Some(app)
                    && f.app.state.launching.is_none() =>
                    super::super::qam_visible_configure_generation(rows.ui.ctx(), true).and_then(|configure|
                        PipelinePreferenceScope::new(f.app.state.steam_id,f.app.state.launch_epoch,
                            app,f.app.state.playing_revision,rows.ui.ctx().viewport_id(),configure)),
                _ => None,
            }
        } else { None };
        let preference_refresh = preference_scope.is_some_and(|scope|
            current_pipeline_preference(rows.ui.ctx(),scope,preference_now).is_none());
        if preference_scope.is_none() {
            publish_pipeline_preference(rows.ui.ctx(),None,None,preference_now);
        }
        if self.overlap_key != Some(key) || preference_refresh {
            let options = context::read_launch_options(f, active_app);
            publish_pipeline_preference(rows.ui.ctx(),preference_scope,
                options.as_deref().map(game_pipeline_intent),preference_now);
            let snap = self.snapshot.as_ref()?;
            self.overlap_notices = if !snap.local.unavailable && snap.runtime.is_ok() && !self.fixture {
                let plugins = collect_active_plugin_names(&snap.local, true);
                client::perf_profile::evaluate_plugin_overlaps(&client::perf_profile::PluginOverlapInput {
                    active_plugins: &plugins, launch_options: options.as_deref(), env: None, profile: active_profile,
                    armada_tweaks_active: self.aux.armada_tweaks_active,
                })
            } else { Vec::new() };
            publish_management_app(rows.ui.ctx(), active_app);
            self.overlap_key = Some(key);
        }
        let snapshot = self.snapshot.as_ref()?;
        let installed = &snapshot.local;
        let recoverable_failure = snapshot.runtime.err().filter(|&err| is_recoverable_failure(err));
        let can_manage = dedicated_session() && snapshot.runtime.is_ok()
            && !self.fixture
            && !self.steam_reserved()
            && !isolated_probe();
        let condition = self.loader_condition();
        let not_installed = matches!(condition, Some(loader::standard::LoaderCondition::NotInstalled));
        if returning && let Some(current) = rows.focus.current {
            let landing = picker_shell_return_target(
                current, installed, steam_picker, can_manage && context_ready && !not_installed,
            );
            if landing != current {
                rows.focus.redirect_direction(landing);
            }
        }
        let status_notice = self.picker_status_notice(installed);
        match render_picker_body(not_installed,
            rows,
            installed,
            snapshot.runtime.is_ok(),
            recoverable_failure.is_some() && !self.steam_reserved(),
            status_notice,
            &self.overlap_notices,
            &mut self.row_cache,
            steam_picker,
            can_manage,
            self.fixture,
            context_ready,
            block_picker_action,
            self.aux.picker_local_count == Some(Some(0)),
        ) {
            PickerAction::None => None,
            PickerAction::Refresh => {
                self.reset_manual_refresh_backoffs();
                self.start(f, rows.ui.ctx().clone());
                rows.ui.ctx().request_repaint();
                None
            }
            PickerAction::Reconnect => {
                self.manual_reconnect(f, rows.ui.ctx().clone());
                None
            }
            PickerAction::Manage => {
                self.bound = Some(current);
                self.bound_login_epoch = Some(login_epoch);
                Some(Navigation::Manage)
            }
            PickerAction::Store => {
                self.bound = Some(current);
                self.bound_login_epoch = Some(login_epoch);
                Some(Navigation::Store)
            }
            PickerAction::Open(identity) => {
                self.bound = Some(current);
                self.bound_login_epoch = Some(login_epoch);
                Some(self.picker_open_navigation(identity))
            }
        }
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn open_demo_plugin(&mut self, section: &mut SectionState) -> bool {
        if self.detail.is_some() || self.management.is_open() || self.host.is_some()
            || !self.snapshot.as_ref().is_some_and(|s| is_probe_fixture(&s.local))
        {
            return false;
        }
        self.fixture = true;
        self.navigate(Navigation::Open(0), section);
        true
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn sample_label(&self) -> Option<&'static str> {
        self.detail.as_ref()?;
        Some(self.host.as_ref().map_or("plugin-pending", host::Host::label))
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn preview(&mut self) -> bool {
        self.fixture && self.host.as_mut().is_some_and(host::Host::preview)
    }
    fn reset_collection_entry(&mut self) {
        if let Some(t) = self.tech_review.as_mut() {
            t.entry = P08Entry::default();
            t.text_edit = None;
        }
    }

    pub(super) fn has_receipt_text(&self) -> bool {
        self.tech_review.as_ref().is_some_and(|t| t.text_edit.is_some())
    }

    fn owns_receipt_text(&self, owner: Option<u64>) -> bool {
        let Some(owner) = owner else { return false; };
        !self.lock_screen_active && !self.native_modals.has_active() && context::p08_local_surface()
            && self.host.as_ref().is_some_and(|h| !h.editing())
            && self.tech_review.as_ref().is_some_and(|t| t.owns_text(owner) && t.live())
    }

    pub(super) fn cancel_receipt_text(&mut self) {
        if let Some(t) = self.tech_review.as_mut() {
            t.text_edit = None;
        }
    }

    pub(super) fn capture_receipt_text(&mut self, ctx: &egui::Context, owner: Option<u64>, retired: bool) -> bool {
        if !retired && !self.has_receipt_text() {
            return false;
        }
        if !self.owns_receipt_text(owner) {
            self.cancel_receipt_text();
        }
        // Host messages have not been drained yet. Save only this frame's
        // draft-owned events; do not apply them before prepare_show resolves
        // a possibly queued consent or keyboard owner.
        capture_receipt_text_keys(ctx, self.tech_review.as_mut().and_then(|t| t.text_edit.as_mut()));
        true
    }

    pub(super) fn receipt_text_press(&mut self, p: Press) {
        if let Some(edit) = self.tech_review.as_mut().and_then(|t| t.text_edit.as_mut()) {
            edit.press(p);
        }
    }

    fn active_collection_input(&self) -> Option<&TechPanel> {
        self.tech_review.as_ref().filter(|t| {
            !self.lock_screen_active && !self.native_modals.has_active() && t.live()
                && self.host.as_ref().is_some_and(host::Host::allows_collection_entry)
        })
    }

    pub(super) fn collection_entry_focused(&self) -> bool {
        self.active_collection_input().is_some_and(|t| !t.open && t.entry.rendered)
    }

    pub(super) fn collection_review_open(&self) -> bool {
        self.active_collection_input().is_some_and(|t| t.open)
    }

    pub(super) fn input(&mut self, p: Press, focused: Option<Id>) -> bool {
        self.input_with_collection_surface(p, focused, context::p08_local_surface)
    }

    fn input_with_collection_surface(&mut self, p: Press, focused: Option<Id>, local_surface: impl FnOnce() -> bool) -> bool {
        let wine_press = self.wine_versions.owns_input(focused) && matches!(p, Press::A | Press::Move(_));
        if let Some(receipt) = self.native_modals.active_receipt() {
            self.wine_versions.reset();
            self.reset_collection_entry();
            if wine_press { return true; }
            if p == Press::B {
                // A closed receiver/new request between input admission and
                // cancel must not redirect this B to the replacement modal.
                self.native_modals.cancel_receipt(receipt);
                return true;
            }
            return false;
        }
        if self.tech_review.as_ref().is_some_and(|t| {
            self.lock_screen_active || !local_surface() || !t.live()
        }) {
            self.tech_review = None;
        }
        if self.host.as_ref().is_some_and(host::Host::preempts_collection_input) {
            self.wine_versions.reset();
            self.reset_collection_entry();
            if wine_press { return true; }
            return self.host.as_mut().is_some_and(|h| h.input(p));
        }
        if !self.lock_screen_active && self.host.as_ref().is_some_and(host::Host::allows_wine_version_entry) {
            if let Some(consumed) = self.wine_versions.input(p, focused) { return consumed; }
        } else {
            self.wine_versions.reset();
            if wine_press { return true; }
        }
        let on_entry = focused == Some(qa_id("p08-open"));
        if self.host.as_ref().is_some_and(host::Host::allows_collection_entry) {
            if let Some(t) = self.tech_review.as_mut() {
                if t.open {
                    if p == Press::B { t.close(); return true; }
                    return false;
                }
                if t.entry.input(p, on_entry) {
                    return true;
                }
            }
        } else {
            self.reset_collection_entry();
        }
        // A press aimed at a clipped or disappeared row is not a web
        // click, nor an activation of whichever native row replaces it.
        if on_entry && matches!(p, Press::Move(_) | Press::A) {
            return true;
        }
        self.host.as_mut().is_some_and(|h| h.input(p))
    }

    pub(super) fn editing(&self) -> bool {
        self.host.as_ref().is_some_and(host::Host::editing)
    }

    pub(super) fn has_pending_keyboard_notice(&mut self) -> bool {
        self.host.as_mut().is_some_and(host::Host::has_pending_keyboard_notice)
    }

    pub(super) fn take_web_close_reason(&mut self) -> Option<web_input_guard::CloseReason> {
        self.host.as_mut().and_then(host::Host::take_web_close_reason)
    }
    pub(super) fn keyboard(
        &mut self, ui: &egui::Ui, screen: egui::Rect, s: f32, t: &ui::Theme, now: f64,
        owner: Option<u64>, text_frame: bool, web_physical: bool,
    ) -> Option<Id> {
        if self.has_receipt_text() {
            let drawn = self.tech_review.as_ref().and_then(|p| p.text_edit.as_ref()).is_some_and(|edit| {
                edit.painted == Some(ui.ctx().cumulative_frame_nr())
                    || edit.opened_frame == ui.ctx().cumulative_frame_nr()
            });
            if drawn && self.owns_receipt_text(owner) {
                let panel = self.tech_review.as_mut()?;
                let edit = panel.text_edit.as_mut()?;
                if !self.host.as_ref().is_some_and(host::Host::allows_collection_entry) {
                    // A message arrived after painting the draft. Let the
                    // next normal Host drain classify it before any edit.
                    edit.physical_events.clear();
                    edit.input = Default::default();
                    ui.ctx().request_repaint();
                    return None;
                }
                if let Some(done) = edit.frame(ui, screen, s, t, now) {
                    ui.ctx().request_repaint();
                    return panel.finish_text(owner?, done);
                }
            } else {
                self.cancel_receipt_text();
                ui.ctx().request_repaint();
            }
            return None;
        }
        if text_frame {
            // A new Host/editor can take over only with fresh input, never
            // with this frame's pointer/key edges from a retired native draft.
            ui.ctx().request_repaint();
            return None;
        }
        if let Some(h) = self.host.as_mut().filter(|h| h.editing()) {
            h.keyboard(ui, screen, s, t, now, web_physical);
        }
        None
    }

    pub(super) fn in_subpage(&self) -> bool {
        self.management.is_open() || self.detail.is_some()
    }

    pub(super) fn subpage_default_focus(&self) -> Option<Id> {
        if self.management.is_open() {
            Some(self.management.default_focus())
        } else if self.detail.is_some() {
            let detail_error = self.snapshot.as_ref()
                .filter(|_| !self.fixture && self.pending.is_none()).and_then(|s| s.runtime.err());
            let key = plugin_subpage_focus(self.host.is_some(), self.host.as_ref().and_then(host::Host::recoverable_focus), detail_error);
            Some(qa_id(key))
        } else {
            None
        }
    }

    #[cfg(test)]
    fn prepare_host_frame_for_test<S: host::UiActionSink>(
        &mut self,
        rows: &mut DrawerRows<'_>,
        plugin: &Plugin,
        steam_picker: bool,
        live_lock_screen: bool,
        sink: &mut S,
        drain_host_ui_actions: impl FnOnce(&mut host::Host, &mut S),
    ) -> HostPrelude {
        let Some(h) = self.host.as_mut() else {
            return HostPrelude::Return(None);
        };
        prepare_host_frame(
            HostFrameParts {
                host: h,
                native_modals: &self.native_modals,
                status_toast: &mut self.status_toast,
                wine_versions: &mut self.wine_versions,
                tech_review: &mut self.tech_review,
                lock_screen_active: self.lock_screen_active,
            },
            rows,
            plugin,
            HostFrameOwner {
                owner: 0,
                logged_in: false,
                isolated: self.fixture,
                steam_picker,
                live_lock_screen,
            },
            sink,
            drain_host_ui_actions,
        )
    }

    #[cfg(test)]
    pub(super) fn enter_manage_for_test(&mut self, section: &mut SectionState) {
        self.management.open(section);
    }

    #[cfg(test)]
    pub(super) fn enter_grants_for_test(&mut self, owner: u64, section: &mut SectionState) {
        self.management.enter_grants_for_test(owner, section);
    }

    fn enter_plugin(&mut self, identity: Option<PickerPluginIdentity>, section: &mut SectionState) {
        if self.management.is_open() || self.detail.is_some() || self.host.is_some() {
            return;
        }
        self.detail = Some((identity, std::mem::take(section)));
        section.focus.current = Some(qa_id("decky-back"));
        section.focus.by_pointer = false;
    }

    pub(super) fn navigate(&mut self, action: Navigation, section: &mut SectionState) {
        match action {
            Navigation::Manage | Navigation::Store => {
                if self.host.is_none()
                    && self.pending.is_none()
                    && self.snapshot.as_ref().is_some_and(|s| s.runtime.is_ok())
                    && !self.fixture
                    && !self.steam_reserved()
                    && dedicated_session()
                    && !isolated_probe()
                {
                    if let Some((_, list)) = self.detail.take() {
                        *section = list;
                        self.collection_disclosure = None;
                        self.tech_review = None;
                        self.native_modals.suspend();
                        self.bound = None;
                        self.bound_login_epoch = None;
                    }
                    if matches!(action, Navigation::Store) {
                        self.management.open_store(section);
                    } else {
                        self.management.open(section);
                    }
                }
            }
            #[cfg(any(test, target_arch = "aarch64"))]
            Navigation::Open(i) => {
                // The pre-existing demo and focus fixtures use a synthetic index.
                let expected = self.snapshot.as_ref().and_then(|s| s.local.plugins.get(i)).map(PickerPluginIdentity::from);
                self.enter_plugin(expected, section);
            }
            Navigation::OpenPlugin(identity, revision) => {
                if revision == self.snapshot_rev && !self.lock_screen_active
                    && self.pending.is_none() && self.snapshot.as_ref().is_some_and(|s| {
                        s.runtime.is_ok() && identity.resolve(&s.local).is_some_and(|p| p.status != Status::Disabled)
                    }) {
                    self.enter_plugin(Some(identity), section);
                }
            }
            Navigation::Focus(key) => {
                self.management.remember_list(section);
                *section = SectionState::default();
                section.focus.current = Some(qa_id(key));
                section.focus.by_pointer = false;
            }
            Navigation::Back | Navigation::Reconnect => {
                self.back(section);
            }
        }
    }

    pub(super) fn back(&mut self, section: &mut SectionState) -> bool {
        // A plugin may have changed launch options or quarantine state while open.
        self.picker_changed();
        if self.management.back(section) {
            if !self.management.is_open() {
                self.bound = None;
                self.bound_login_epoch = None;
            }
            return true;
        }
        if let Some((expected, list)) = self.detail.take() {
            self.wine_versions.reset();
            self.native_modals.retire();
            self.status_toast = None;
            self.collection_disclosure = None;
            self.tech_review = None;
            self.host = None;
            self.bound = None;
            self.bound_login_epoch = None;
            self.fixture = false;
            *section = list;
            self.picker_input_fence = true;
            if let Some(expected) = expected {
                let target = self.picker_return_target(&expected);
                self.picker_return_focus = Some(expected);
                // Retire stored positions and manual suppression from the old
                // list, then follow this identity's current rect at first draw.
                section.focus = Default::default();
                section.focus.current = Some(target);
                section.steam_manual_row = None;
                section.scroll.target = section.scroll.pos;
                let _ = section.scroll.cancel_drawer_gesture();
            }
            true
        } else {
            false
        }
    }
}

fn condition_error_text(condition: loader::standard::LoaderCondition) -> &'static str {
    use loader::standard::LoaderCondition;
    match condition {
        LoaderCondition::NotInstalled => {
            t!("Decky Loader is not installed. Showing local plugin folders only.")
        }
        LoaderCondition::Stopped => error_text(Failure::NoLoader),
        LoaderCondition::Unreachable => error_text(Failure::Unreachable),
        LoaderCondition::Busy => error_text(Failure::Busy),
        LoaderCondition::AuthFailed => error_text(Failure::Auth),
        LoaderCondition::Timeout => error_text(Failure::Timeout),
        LoaderCondition::Disconnected => error_text(Failure::Interrupted),
        LoaderCondition::OfficialSteamRunning => error_text(Failure::Steam),
        LoaderCondition::Other(failure) => error_text(failure),
    }
}

pub(super) const MIN_RECONNECT_BUTTON_HEIGHT: f32 = 44.0;

const HOST_RECONNECT_FOCUS: &str = "decky-host-reconnect";
const DETAIL_RECONNECT_FOCUS: &str = "decky-detail-reconnect";

fn plugin_subpage_focus(has_host: bool, host_recovery: Option<&'static str>, detail_error: Option<Failure>) -> &'static str {
    if has_host { return host_recovery.unwrap_or("decky-back"); }
    if detail_error.is_some_and(is_recoverable_failure) { DETAIL_RECONNECT_FOCUS } else { "decky-back" }
}

const fn is_recoverable_failure(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Busy
            | Failure::Auth
            | Failure::NotDeckyService
            | Failure::Timeout
            | Failure::Interrupted
            | Failure::Unreachable
            | Failure::NoLoader
    )
}

pub(super) fn reconnect_button_logical_height(scale: f32) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (56.0 * s).max(MIN_RECONNECT_BUTTON_HEIGHT) / s
}

pub(super) fn reconnect_button(rows: &mut DrawerRows<'_>, id: Id) -> bool {
    let r = rows.next_rect(reconnect_button_logical_height(rows.s));
    let hit = rows.tile(id, r);
    rows.button_text(r, icons::REFRESH, t!("Reconnect Decky"), "", rows.theme.accent);
    hit.activated
}

fn error_text(error: Failure) -> &'static str {
    match error {
        Failure::Session => t!("Could not verify the Aurora handheld session. Decky was not contacted."),
        Failure::Steam => t!("Steam is running. Its Decky connection is reserved."),
        Failure::NoLoader => t!("Decky Loader is not running. Showing local installations."),
        Failure::Busy => t!("Decky Loader port is occupied by another frontend. Close it and retry."),
        Failure::Unreachable => t!("Could not connect to Decky Loader. Showing local installations."),
        Failure::Auth => t!("Decky Loader rejected authentication. Restart Decky Loader or retry."),
        Failure::NotDeckyService => {
            t!("Port 1337 is occupied by a non-Decky service or returned an unexpected response.")
        }
        Failure::Timeout => t!("Decky Loader did not respond in time."),
        Failure::Invalid => t!("Decky returned an invalid plugin list."),
        Failure::Rejected => t!("Decky Loader rejected the plugin list request."),
        Failure::Interrupted => t!("Connection to Decky Loader was lost. Select Retry to reconnect."),
        Failure::Version => t!("The plugin version changed. Refresh the plugin list."),
        Failure::Unavailable => t!("The plugin is disabled or no longer loaded."),
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Unknown => t!("Not verified"),
        Status::Loaded => t!("Loaded"),
        Status::Disabled => t!("Disabled by Decky"),
        Status::Missing => t!("Not loaded"),
    }
}

pub(super) const STEAM_DECKY_HEADER_HEIGHT: f32 = 44.0;
pub(super) const STEAM_DECKY_HEADER_PAD: f32 = 4.0;
pub(super) const STEAM_DECKY_HEADER_TOTAL: f32 = STEAM_DECKY_HEADER_HEIGHT + STEAM_DECKY_HEADER_PAD;
const STEAM_HEADER_BTN_WIDTH: f32 = 40.0;
const STEAM_HEADER_BTN_HEIGHT: f32 = 28.0;
const STEAM_HEADER_BTN_GAP: f32 = 10.0;
const STEAM_HEADER_WARN_DOT_DIAMETER: f32 = 6.0;
const STEAM_PLUGIN_ROW_HEIGHT: f32 = 46.0;
const STEAM_PLUGIN_ROW_GAP: f32 = 4.0;
const STEAM_MUTED_FOOTER_COLOR: egui::Color32 = egui::Color32::from_rgb(0x8b, 0x92, 0x9a);

#[derive(Clone, Copy)]
pub(super) struct SteamHeaderAction<'a> {
    pub id: Id,
    pub glyph: &'a str,
    pub tooltip: &'a str,
    pub dimmed: bool,
    pub warning_dot: bool,
}

#[derive(Clone, Copy)]
pub(super) struct SteamDeckyHeaderSpec<'a> {
    pub back_id: Option<Id>,
    pub title: &'a str,
    pub pill: &'a str,
    pub actions: &'a [SteamHeaderAction<'a>],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SteamHeaderOutcome {
    pub back_activated: bool,
    pub action_activated: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
enum PickerAction {
    None,
    Refresh,
    Reconnect,
    Store,
    Manage,
    Open(PickerPluginIdentity),
}

fn should_surface_status_toast(msg: &str) -> bool {
    !msg.is_empty() && msg != t!("Cancelled") && msg != "Cancelled" && msg != "已取消"
}

fn filter_root_conflict_notices(
    notices: &[client::perf_profile::PluginConflictNotice],
) -> Vec<client::perf_profile::PluginConflictNotice> {
    notices
        .iter()
        .filter(|n| n.kind != client::perf_profile::PluginConflictKind::NpuReadOnlyInvariant)
        .cloned()
        .collect()
}

fn count_root_warning_notices(
    notices: &[client::perf_profile::PluginConflictNotice],
) -> usize {
    notices
        .iter()
        .filter(|n| {
            n.severity == client::perf_profile::PluginConflictSeverity::Warning
                && n.kind != client::perf_profile::PluginConflictKind::NpuReadOnlyInvariant
        })
        .count()
}

fn hidden_plugins_footer_label(count: usize) -> String {
    match i18n::language() {
        i18n::Lang::SimplifiedChinese => format!("{count} 个插件已隐藏"),
        i18n::Lang::Russian => format!("Скрыто плагинов: {count}"),
        i18n::Lang::French => {
            if count == 1 {
                "1 plugin masqué".to_owned()
            } else {
                format!("{count} plugins masqués")
            }
        }
        i18n::Lang::Spanish => {
            if count == 1 {
                "1 complemento oculto".to_owned()
            } else {
                format!("{count} complementos ocultos")
            }
        }
        i18n::Lang::English => {
            if count == 1 {
                "1 plugin hidden".to_owned()
            } else {
                format!("{count} plugins hidden")
            }
        }
    }
}

fn disabled_plugins_footer_label(count: usize) -> String {
    match i18n::language() {
        i18n::Lang::SimplifiedChinese => format!("{count} 个插件已禁用"),
        i18n::Lang::Russian => format!("Отключено плагинов: {count}"),
        i18n::Lang::French => {
            if count == 1 {
                "1 plugin désactivé".to_owned()
            } else {
                format!("{count} plugins désactivés")
            }
        }
        i18n::Lang::Spanish => {
            if count == 1 {
                "1 complemento desactivado".to_owned()
            } else {
                format!("{count} complementos desactivados")
            }
        }
        i18n::Lang::English => {
            if count == 1 {
                "1 plugin disabled".to_owned()
            } else {
                format!("{count} plugins disabled")
            }
        }
    }
}

// Reserve a title slot and one gap per button (including Back). A fixed
// minimum width per action used to push the last action past the right edge.
fn header_button_metrics(width: f32, s: f32, count: usize) -> (f32, f32) {
    let gap = (STEAM_HEADER_BTN_GAP * s).min(width * 0.04);
    let n = count.max(1) as f32;
    let preferred = (STEAM_HEADER_BTN_WIDTH * s).min((width / (n + 1.5)).max(24.0 * s));
    let title = (30.0 * s).min(width * 0.22);
    (preferred.min((width - title) / n - gap), gap)
}

/// Paint the unified sticky 48px SteamOS Decky header (`44px` content + `4px`
/// pad, `#0e141b` bg, zero 1px hard bottom hairline) pinned at `viewport.top()`,
/// then run `body` inside an independently clipped child `DrawerRows` below the
/// header while preserving unpinned content height for the outer QAM scroller.
pub(super) fn with_steam_decky_header<T>(
    rows: &mut DrawerRows<'_>,
    ui_id_salt: &str,
    spec: SteamDeckyHeaderSpec<'_>,
    body: impl FnOnce(&mut DrawerRows<'_>, SteamHeaderOutcome) -> T,
) -> T {
    let s = rows.s;
    let viewport = rows.clip.intersect(rows.ui.clip_rect());
    let unpinned_header_y = rows.y;
    let header_y = if viewport.is_positive() {
        unpinned_header_y.max(viewport.top())
    } else {
        unpinned_header_y
    };
    let header_h = (STEAM_DECKY_HEADER_HEIGHT * s).max(paint::MIN_HIT_TARGET_PX);
    let pad_h = STEAM_DECKY_HEADER_PAD * s;
    let total_h = header_h + pad_h;
    let header_bottom = header_y + total_h;

    let full_x = if viewport.is_positive() && viewport.width() >= rows.span.span() {
        viewport.x_range()
    } else {
        rows.span
    };
    let bar = egui::Rect::from_min_size(
        egui::pos2(rows.span.min, header_y),
        vec2(rows.span.span().max(1.0), header_h),
    );
    let backdrop = egui::Rect::from_min_max(
        egui::pos2(full_x.min, header_y),
        egui::pos2(full_x.max, header_bottom),
    );

    let header_visible = !viewport.is_positive() || backdrop.intersects(viewport);
    if header_visible {
        rows.ui.painter().rect_filled(
            backdrop,
            egui::CornerRadius::ZERO,
            renderer::presentation::STEAM_CANVAS_BG,
        );
    }

    let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
    let palette = crate::bigpicture::steam_skin_panels::SteamSkinPalette::steam_deck_dark();
    let btn_count = spec.actions.len() + usize::from(spec.back_id.is_some());
    let (btn_w, gap) = header_button_metrics(bar.width(), s, btn_count);
    let icon_scale = s.min(btn_w / 20.0);
    let btn_h = (STEAM_HEADER_BTN_HEIGHT * s).min((header_h - 4.0 * s).max(20.0 * s));

    let paint_icon_btn = |p: &egui::Painter, hit_rect: egui::Rect, glow: f32, glyph: &str, dimmed: bool, warn_dot: bool| {
        let vis = egui::Rect::from_center_size(hit_rect.center(), vec2(btn_w, btn_h));
        let idle_bg = renderer::presentation::STEAM_SURFACE_BG;
        let idle_fg = if dimmed { palette.text_secondary } else { palette.text_primary };
        p.rect_filled(vis, paint::radius(3.0 * s), w::mix(idle_bg, palette.focus_fill, glow));
        p.text(
            vis.center(),
            Align2::CENTER_CENTER,
            glyph,
            w::font(16.0 * icon_scale),
            w::mix(idle_fg, palette.focus_text, glow),
        );
        if warn_dot {
            let radius = STEAM_HEADER_WARN_DOT_DIAMETER * 0.5 * icon_scale;
            let dot_center = egui::pos2(vis.right() - radius - 1.0 * icon_scale, vis.top() + radius + 1.0 * icon_scale);
            p.circle_filled(dot_center, radius, crate::bigpicture::steam_skin::SpPalette::AMBER);
        }
    };

    let mut title_left = bar.left();
    let mut back_activated = false;
    if let Some(back_id) = spec.back_id {
        let back_rect = egui::Rect::from_min_size(bar.min, vec2(btn_w, header_h));
        let hit = rows.focus.item(rows.ui, back_id, back_rect, clip, rows.place);
        if hit.focused {
            rows.focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_text(t!("Back"));
        }
        if header_visible && bar.intersects(rows.clip) {
            let qa_rect = if rows.clip.is_positive() { back_rect.intersect(rows.clip) } else { back_rect };
            let back_qa_label = if i18n::language() == i18n::Lang::SimplifiedChinese {
                "返回"
            } else {
                t!("Back")
            };
            paint::qa_record_control(rows.ui.painter(), qa_rect, t!("Back"));
            crate::bigpicture::qa_state::record_focus_label(back_id, qa_rect, back_qa_label);
            paint_icon_btn(rows.ui.painter(), back_rect, hit.glow, icons::ARROW_LEFT, false, false);
        }
        back_activated = hit.activated;
        title_left = back_rect.right() + gap;
    }

    let mut action_activated = None;
    let total_actions_w = if spec.actions.is_empty() {
        0.0
    } else {
        spec.actions.len() as f32 * btn_w + (spec.actions.len().saturating_sub(1) as f32) * gap
    };
    let actions_start_x = (bar.right() - total_actions_w).max(title_left);
    for (idx, act) in spec.actions.iter().enumerate() {
        let x = actions_start_x + idx as f32 * (btn_w + gap);
        let rect = egui::Rect::from_min_max(
            egui::pos2(x, bar.top()),
            egui::pos2((x + btn_w).min(bar.right()), bar.bottom()),
        );
        let hit = rows.focus.item(rows.ui, act.id, rect, clip, rows.place);
        if hit.focused {
            rows.focus.hide_ring();
        }
        if let Some(resp) = hit.response
            && !act.tooltip.is_empty()
        {
            resp.on_hover_text(act.tooltip);
        }
        if header_visible && bar.intersects(rows.clip) {
            let qa_rect = if rows.clip.is_positive() { rect.intersect(rows.clip) } else { rect };
            let qa_label = if act.tooltip == t!("Decky Store") {
                t!("Store")
            } else {
                act.tooltip
            };
            if !qa_label.is_empty() {
                paint::qa_record_control(rows.ui.painter(), qa_rect, qa_label);
                crate::bigpicture::qa_state::record_focus_label(act.id, qa_rect, qa_label);
            }
            paint_icon_btn(rows.ui.painter(), rect, hit.glow, act.glyph, act.dimmed, act.warning_dot);
        }
        if hit.activated && action_activated.is_none() {
            action_activated = Some(idx);
        }
    }

    let mut title_right = if spec.actions.is_empty() {
        bar.right()
    } else {
        (actions_start_x - gap).max(title_left)
    };
    if header_visible && bar.intersects(rows.clip) {
        let p = rows.ui.painter();
        if !spec.pill.is_empty() && title_right > title_left + 48.0 * s {
            let pill_font = w::font_medium(12.0 * s);
            let max_pill_text = ((title_right - title_left) * 0.36).max(24.0 * s);
            let text_w = paint::text_width(p, spec.pill, pill_font.clone()).min(max_pill_text);
            let pill_pad_x = 8.0 * s;
            let pill_w = text_w + pill_pad_x * 2.0;
            let pill_h = (22.0 * s).min(header_h - 8.0 * s);
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(title_right - pill_w, bar.center().y - pill_h * 0.5),
                vec2(pill_w, pill_h),
            );
            p.rect_filled(pill_rect, paint::radius(3.0 * s), renderer::presentation::STEAM_SURFACE_BG);
            paint::line(
                p,
                pill_rect.center(),
                Align2::CENTER_CENTER,
                spec.pill,
                pill_font,
                STEAM_MUTED_FOOTER_COLOR,
                text_w,
            );
            title_right = (pill_rect.left() - 8.0 * s).max(title_left);
        }
        let title_max_w = (title_right - title_left).max(1.0);
        let title_scale = s.min(title_max_w / 22.0);
        let title_font = if spec.back_id.is_none() {
            w::font_bold(21.0 * title_scale)
        } else {
            w::font_bold(20.0 * title_scale)
        };
        paint::line(
            p,
            egui::pos2(title_left, bar.center().y),
            Align2::LEFT_CENTER,
            spec.title,
            title_font,
            palette.text_primary,
            title_max_w,
        );
    }

    let mut header_ids = Vec::with_capacity(spec.actions.len() + usize::from(spec.back_id.is_some()));
    if let Some(back_id) = spec.back_id {
        header_ids.push(back_id);
    }
    header_ids.extend(spec.actions.iter().map(|act| act.id));
    super::record_steam_sticky_header(rows.ui.ctx(), header_bottom, unpinned_header_y, header_ids);

    let body_y = rows.y + total_h;
    let mut body_clip = if viewport.is_positive() {
        viewport
    } else {
        rows.clip
    };
    if body_clip.is_positive() {
        body_clip.min.y = header_bottom.min(body_clip.bottom());
    }
    let mut body_ui = egui::Ui::new(
        rows.ui.ctx().clone(),
        rows.ui.scope_id().with(ui_id_salt),
        egui::UiBuilder::new()
            .max_rect(rows.ui.max_rect())
            .layer_id(rows.ui.layer_id()),
    );
    body_ui.set_clip_rect(body_clip);
    let mut body_rows = DrawerRows {
        ui: &body_ui,
        theme: rows.theme,
        focus: &mut *rows.focus,
        clip: body_clip,
        span: rows.span,
        y: body_y,
        s: rows.s,
        active: rows.active,
        place: rows.place,
        open_style: rows.open_style,
    };
    let outcome = SteamHeaderOutcome {
        back_activated,
        action_activated,
    };
    let result = body(&mut body_rows, outcome);
    rows.y = body_rows.y;
    result
}

fn steam_muted_footer_row(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    label: &str,
    clickable: bool,
) -> bool {
    let s = rows.s;
    let row_h = if clickable {
        (36.0 * s).max(paint::MIN_HIT_TARGET_PX)
    } else {
        28.0 * s
    };
    let rect = egui::Rect::from_min_size(
        egui::pos2(rows.span.min, rows.y),
        vec2(rows.span.span().max(1.0), row_h),
    );
    rows.y = rect.bottom() + 2.0 * s;

    let (focused, activated) = if clickable {
        let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        if hit.focused {
            rows.focus.hide_ring();
        }
        (hit.focused, hit.activated && rect.intersect(clip).is_positive() && !rows.ui.ctx().will_discard())
    } else {
        (false, false)
    };

    if rect.intersects(rows.clip) {
        if clickable {
            let qa_rect = if rows.clip.is_positive() { rect.intersect(rows.clip) } else { rect };
            crate::bigpicture::qa_state::record_focus_label(id, qa_rect, label);
        }
        let p = rows.ui.painter();
        let ink = if focused {
            crate::bigpicture::steam_ui::modals::zoo::paint_zoo_focus_ring(
                p,
                rect,
                crate::bigpicture::steam_ui::modals::zoo::ZooFocusStyle::WhiteInversionMenuRow,
                s,
            );
            crate::bigpicture::steam_ui::modals::zoo::CONTEXT_MENU_FOCUSED_INK
        } else {
            STEAM_MUTED_FOOTER_COLOR
        };
        let pad_x = 12.0 * s;
        p.text(
            egui::pos2(rect.left() + pad_x + 7.0 * s, rect.center().y),
            Align2::CENTER_CENTER,
            icon,
            w::font(14.0 * s),
            ink,
        );
        let text_x = rect.left() + pad_x + 22.0 * s;
        paint::line(
            p,
            egui::pos2(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font(13.0 * s),
            ink,
            (rect.right() - pad_x - text_x).max(1.0),
        );
    }
    activated
}

// Passive readback, laid out in the same clipped scroll body as the plugin cards.
fn steam_inventory_note(rows: &mut DrawerRows<'_>, text: &str) {
    let s = rows.s;
    let rect = paint::wrapped(
        rows.ui.painter(),
        egui::pos2(rows.span.min + 12.0 * s, rows.y + 4.0 * s),
        text,
        w::font(13.0 * s),
        STEAM_MUTED_FOOTER_COLOR,
        (rows.span.span() - 24.0 * s).max(1.0),
        usize::MAX,
    );
    rows.y = rect.bottom() + 8.0 * s;
}

/// Cached rows keep the same manifest identity while a verified-root refresh
/// is pending, but accepting A/pointer only produces a local waiting receipt.
/// No pending activation is stored as a navigation intent or replayed.
fn pending_picker_rows(
    rows: &mut DrawerRows<'_>, installed: &Inventory, steam_picker: bool,
    row_cache: &mut std::collections::HashMap<Id, RowMetrics>, blocked: bool,
    feedback: &mut Option<Id>,
) {
    for plugin in &installed.plugins {
        if steam_picker && plugin.status == Status::Disabled { continue; }
        let id = plugin_id(plugin);
        if plugin_row_state(rows, plugin, steam_picker, row_cache.entry(id).or_default(), true)
            && rows.active && !blocked && !rows.ui.ctx().will_discard()
        {
            if *feedback != Some(id) {
                *feedback = Some(id);
                rows.ui.ctx().request_repaint();
            }
        }
        if *feedback == Some(id) {
            // Same existing localized status, near the attempted row rather
            // than only a header that can be scrolled offscreen.
            rows.note(&pending_picker_feedback_text());
        }
    }
}

fn pending_picker_feedback_text() -> String {
    format!("{} — {}", t!("Unavailable"), t!("Checking installed plugins and Decky Loader…"))
}

fn loader_setup_steps() -> String {
    // Read-only guidance using existing localized action labels. Decky Loader
    // setup is external; the only native action offered here is Refresh.
    format!("{} Decky Loader → {}", t!("Install"), t!("Refresh"))
}

#[allow(clippy::too_many_arguments)]
fn render_picker_body(
    not_installed: bool,
    rows: &mut DrawerRows<'_>,
    installed: &Inventory,
    runtime_ok: bool,
    offer_reconnect: bool,
    status_notice: Option<&str>,
    overlap_notices: &[client::perf_profile::PluginConflictNotice],
    row_cache: &mut std::collections::HashMap<Id, RowMetrics>,
    steam_picker: bool,
    can_manage: bool,
    fixture: bool,
    context_ready: bool,
    returning: bool,
    local_scan_empty: bool,
) -> PickerAction {
    // A positive absence classification is not an unknown visibility failure.
    // A complete local folder scan can still provide its own separate facts.
    let runtime_ok = runtime_ok && !not_installed;
    let can_manage = can_manage && runtime_ok && context_ready && !fixture;
    let offer_reconnect = offer_reconnect && !not_installed;
    let complete_empty = picker_inventory_empty(installed);
    let empty_actions = can_manage && complete_empty && !fixture;
    let projection_notice = (!runtime_ok && !not_installed).then(|| {
        if !installed.plugins.is_empty() || installed.hidden_count != 0 {
            t!("Last verified plugin list. Refresh to use plugins.")
        } else {
            t!("Plugin visibility could not be verified. Refresh to retry.")
        }
    });
    if steam_picker {
        let warning_count = if !installed.unavailable && !fixture {
            count_root_warning_notices(overlap_notices)
        } else {
            0
        };
        let has_warning = warning_count > 0 || status_notice.is_some();
        let refresh_action = SteamHeaderAction {
            id: qa_id("decky-refresh"),
            glyph: icons::REFRESH,
            tooltip: t!("Refresh"),
            dimmed: false,
            warning_dot: false,
        };
        let manage_actions = [
            refresh_action,
            SteamHeaderAction {
                id: qa_id("decky-store"),
                glyph: icons::STORE,
                tooltip: t!("Decky Store"),
                dimmed: false,
                warning_dot: false,
            },
            SteamHeaderAction {
                id: qa_id("decky-manage"),
                glyph: icons::GEAR,
                tooltip: t!("Manage plugins"),
                dimmed: false,
                warning_dot: has_warning,
            },
        ];
        let refresh_only = [refresh_action];
        let spec = SteamDeckyHeaderSpec {
            back_id: None,
            title: t!("Decky"),
            pill: "",
            actions: if can_manage { &manage_actions } else { &refresh_only },
        };
        return with_steam_decky_header(rows, "decky-root-body", spec, |body, header| {
            let mut action = match header.action_activated {
                Some(0) if !returning => PickerAction::Refresh,
                Some(1) if can_manage && !returning => PickerAction::Store,
                Some(2) if can_manage && !returning => PickerAction::Manage,
                _ => PickerAction::None,
            };
            if let Some(notice) = projection_notice { body.note(notice); }

            let mut disabled_count = 0usize;
            if context_ready && !installed.unavailable {
                for plugin in &installed.plugins {
                    if plugin.status == Status::Disabled {
                        disabled_count += 1;
                        continue;
                    }

                    if plugin_row(body, plugin, true, row_cache.entry(plugin_id(plugin)).or_default())
                        && runtime_ok && !returning
                        && named_plugin(installed, &plugin.name).is_some()
                        && action == PickerAction::None
                    {
                        action = PickerAction::Open(plugin.into());
                    }
                }
            }
            if !context_ready {
                body.note(t!("Loading…"));
                return action;
            }
            if (runtime_ok || local_scan_empty) && complete_empty {
                body.note(if runtime_ok {
                    t!("No plugins are visible.")
                } else {
                    t!("No Decky plugins are installed.")
                });
            }
            if empty_actions {
                if steam_muted_footer_row(body, qa_id("decky-empty-store"), icons::STORE, t!("Decky Store"), true)
                    && !returning && action == PickerAction::None
                { action = PickerAction::Store; }
                if steam_muted_footer_row(body, qa_id("decky-empty-manage"), icons::GEAR, t!("Manage plugins"), true)
                    && !returning && action == PickerAction::None
                { action = PickerAction::Manage; }
            }
            if installed.hidden_count > 0 || disabled_count > 0 {
                body.y += 6.0 * body.s;
            }
            if installed.hidden_count > 0 {
                let label = hidden_plugins_footer_label(installed.hidden_count);
                if steam_muted_footer_row(body, qa_id("decky-hidden-footer"), icons::EYE_SLASH, &label, can_manage)
                    && !returning
                    && action == PickerAction::None
                {
                    action = PickerAction::Manage;
                }
            }
            if disabled_count > 0 {
                let label = disabled_plugins_footer_label(disabled_count);
                if steam_muted_footer_row(body, qa_id("decky-disabled-footer"), icons::STOP, &label, can_manage)
                    && !returning
                    && action == PickerAction::None
                {
                    action = PickerAction::Manage;
                }
            }
            if offer_reconnect
                && reconnect_button(body, qa_id("decky-reconnect"))
                && !returning
                && action == PickerAction::None
            {
                action = PickerAction::Reconnect;
            }
            if let Some(notice) = status_notice {
                let s = body.s;
                let rect = paint::wrapped(
                    body.ui.painter(),
                    egui::pos2(body.span.min + 12.0 * s, body.y + 4.0 * s),
                    notice,
                    w::font(13.0 * s),
                    STEAM_MUTED_FOOTER_COLOR,
                    (body.span.span() - 24.0 * s).max(40.0),
                    4,
                );
                body.y = rect.bottom() + 8.0 * s;
            }
            if not_installed {
                steam_inventory_note(body, &loader_setup_steps());
                if steam_muted_footer_row(body, qa_id("decky-not-installed-refresh"), icons::REFRESH, t!("Refresh"), true)
                    && !returning && action == PickerAction::None
                {
                    action = PickerAction::Refresh;
                }
            }
            // Only a complete directory read can be empty. In particular,
            // a discovery-limit abort is unavailable *and* truncated and
            // has no prefix of plugins to claim as displayed.
            if installed.unavailable {
                steam_inventory_note(body, t!("Cannot read the local Decky plugins folder."));
            } else if installed.unreadable > 0 {
                steam_inventory_note(body, &t!(
                    "Skipped unavailable or duplicate plugin entries: {n}",
                    n = installed.unreadable
                ));
            }
            if installed.truncated {
                steam_inventory_note(body, t!("Scan incomplete"));
            }
            action
        });
    }

    let loader_label = installed
        .version
        .as_deref()
        .map(|version| t!("Decky Loader {version}", version = version));
    picker_loader_label(rows, false, loader_label.as_deref().unwrap_or("Decky Loader"));
    if let Some(notice) = projection_notice { rows.note(notice); }
    if let Some(notice) = status_notice {
        rows.note(notice);
    }
    if not_installed {
        rows.note(&loader_setup_steps());
    }
    if !installed.unavailable && !fixture {
        let filtered = filter_root_conflict_notices(overlap_notices);
        super::perf_profile::render_conflict_banners(rows, &filtered);
    }
    if offer_reconnect && reconnect_button(rows, qa_id("decky-reconnect")) && !returning {
        return PickerAction::Reconnect;
    }
    if installed.unavailable {
        if runtime_ok {
            rows.note(t!("Cannot read the local Decky plugins folder."));
        }
    } else if context_ready && complete_empty && (runtime_ok || local_scan_empty) {
        rows.note(if runtime_ok {
            t!("No plugins are visible.")
        } else {
            t!("No Decky plugins are installed.")
        });
    }
    if installed.unreadable > 0 {
        rows.note(&t!(
            "Skipped unavailable or duplicate plugin entries: {n}",
            n = installed.unreadable
        ));
    }
    if installed.truncated {
        rows.note(t!("Showing the first 256 plugins."));
    }
    let count = installed.plugins.len();
    let value = if installed.unavailable || !runtime_ok {
        t!("Unknown").to_owned()
    } else {
        let loaded = installed.plugins.iter().filter(|p| p.status == Status::Loaded).count();
        t!("{n} visible · {loaded} loaded", n = count, loaded = loaded)
    };
    if picker_refresh(rows, false, &value) && !returning {
        return PickerAction::Refresh;
    }
    if can_manage && installed.hidden_count > 0 {
        rows.note(t!("Show hidden plugins in Manage plugins"));
    }
    let manage_badge = if installed.hidden_count > 0 {
        t!("Hidden: {count}", count = installed.hidden_count)
    } else {
        String::new()
    };
    if empty_actions
        && rows.button(qa_id("decky-empty-store"), icons::STORE, t!("Decky Store"), "", false)
        && !returning
    {
        return PickerAction::Store;
    }
    // Aurora already has a visible Manage button. Keep its existing identity
    // (including across a transition from empty to non-empty inventory).
    if can_manage
        && rows.button(qa_id("decky-manage"), icons::GEAR, t!("Manage plugins"), &manage_badge, false)
        && !returning
    {
        return PickerAction::Manage;
    }
    if !context_ready {
        rows.note(t!("Loading…"));
        return PickerAction::None;
    }
    for plugin in &installed.plugins {
        if plugin_row(rows, plugin, false, row_cache.entry(plugin_id(plugin)).or_default())
            && runtime_ok && !returning && named_plugin(installed, &plugin.name).is_some() {
            return PickerAction::Open(plugin.into());
        }
    }
    PickerAction::None
}

fn picker_loader_label(rows: &mut DrawerRows<'_>, steam_picker: bool, label: &str) {
    // Quick Access already paints the Decky title in SteamSkin. The loader
    // identity/version is a secondary readout, not a second page heading.
    if steam_picker {
        rows.note(label);
    } else {
        rows.heading(label);
    }
}

fn picker_refresh(rows: &mut DrawerRows<'_>, steam_picker: bool, count: &str) -> bool {
    // The old inline value is limited to 36% of the row. Let the complete
    // inventory state wrap on its own line without adding a focus target.
    let inline = if steam_picker {
        rows.note(count);
        ""
    } else {
        count
    };
    rows.button(qa_id("decky-refresh"), icons::REFRESH, t!("Refresh"), inline, false)
}

fn plugin_id(plugin: &Plugin) -> Id {
    Id::unique(("bp-qa-decky", &plugin.name))
}

fn view_access_badge(enforced_read_only: bool) -> &'static str {
    if enforced_read_only { t!("Read only") } else { "" }
}

// The reserved view still forbids generic writes even when its native power
// adapter accepts individual, audited requests. Badge text is not authority.
fn power_view_badge(reserved: bool, view_read_only: bool) -> &'static str {
    if reserved && !view_read_only { t!("Power changes require confirmation") }
    else { view_access_badge(view_read_only) }
}

// The typed request queue belongs to host. Do not derive authorization from
// rendered text, or suggest that an unknown request matches a captured call.
fn vela_0251_review_identity(p: &Plugin) -> bool {
    ready(p) && p.name == "Vela" && p.version.as_deref() == Some("0.25.1")
        && p.api_version == Some(1) && !p.root
}

thread_local! {
    // Synchronous, UI-thread-only scope. Never carries grants or request data.
    static VELA_0251_REVIEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn with_vela_review_scope<T>(audited: bool, draw: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { VELA_0251_REVIEW.set(self.0); }
    }
    let _restore = Restore(VELA_0251_REVIEW.replace(audited));
    draw()
}

fn vela_review_guide(is_plugin_request: bool) -> Option<&'static str> {
    (is_plugin_request && VELA_0251_REVIEW.get()).then(|| t!(
        "npu_update_status [false] and check_npu_update [3600]: external update probes. Deny by default; approve only this call. This does not allow hardware writes."
    ))
}

/// Map the outer scroller's content y to a pinned title and the independent body clip.
fn review_flow(
    flow_y: f32, viewport_top: f32, scale: f32, paint_title: impl FnOnce(f32) -> f32,
) -> (f32, f32) {
    let title_y = flow_y.max(viewport_top + 4.0 * scale);
    let title_end = paint_title(title_y);
    (title_end.max(viewport_top), flow_y + (title_end - title_y))
}

/// Keep the native review title below the drawer chrome while its body scrolls.
/// Preserve the unpinned content height for the outer scroller; paint, hit-test and
/// focus rings inside the same body clip. AuroraDefault retains its original layout.
fn with_review_heading<T>(
    rows: &mut DrawerRows<'_>,
    heading: &str,
    content: impl FnOnce(&mut DrawerRows<'_>) -> T,
) -> T {
    let guide = vela_review_guide(heading == t!("Plugin request"));
    let content = |rows: &mut DrawerRows<'_>| {
        // An explicit legend: host paints its actual method and arguments below.
        // Neither skin interprets the legend as classification of another call.
        if let Some(note) = guide { rows.note(note); }
        content(rows)
    };
    let steam = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(rows.ui.ctx());
    if !steam {
        rows.heading(heading);
        return content(rows);
    }
    let viewport = rows.clip.intersect(rows.ui.clip_rect());
    let (clip_top, body_y) = review_flow(rows.y, viewport.top(), rows.s, |title_y| {
        rows.y = title_y;
        rows.heading(heading);
        rows.y // Includes the gap following the actual painted heading.
    });
    let mut body_clip = viewport;
    body_clip.min.y = clip_top;
    let mut body_ui = egui::Ui::new(
        rows.ui.ctx().clone(), rows.ui.id().with("decky-review-body"),
        egui::UiBuilder::new().max_rect(rows.ui.max_rect()).layer_id(rows.ui.layer_id()),
    );
    body_ui.set_clip_rect(body_clip);
    let mut body = DrawerRows {
        ui: &body_ui, theme: rows.theme, focus: &mut *rows.focus, clip: body_clip,
        span: rows.span, y: body_y, s: rows.s, active: rows.active,
        place: rows.place, open_style: rows.open_style,
    };
    let output = content(&mut body);
    rows.y = body.y;
    output
}

#[derive(Default)]
struct RowMetrics {
    // Picker-only badge. Never substitute this for the fresh plugin_can_load
    // check that protects host creation, recovery and permission decisions.
    quarantined: Option<bool>,
}

// The puzzle, caret and optional quarantine dot occupy 48 + 34 (+16)
// logical pixels. Preserve at least two glyphs when chrome would eat the label.
fn plugin_row_scales(width: f32, s: f32, quarantined: bool) -> (f32, f32) {
    let chrome = if quarantined { 98.0 } else { 82.0 };
    let label_scale = s.min(width / 76.0);
    (s.min((width - 36.0 * label_scale) / chrome), label_scale)
}

fn steam_plugin_row(rows: &mut DrawerRows<'_>, plugin: &Plugin, item: &mut RowMetrics) -> bool {
    steam_plugin_row_state(rows, plugin, item, false)
}

fn steam_plugin_row_state(rows: &mut DrawerRows<'_>, plugin: &Plugin, item: &mut RowMetrics, pending: bool) -> bool {
    use crate::bigpicture::steam_skin::SpPalette;
    use crate::bigpicture::steam_ui::modals::zoo;

    let s = rows.s;
    let width = rows.span.span().max(1.0);
    let quarantined = *item.quarantined.get_or_insert_with(|| management::plugin_is_quarantined(&plugin.name));
    let (chrome_scale, label_scale) = plugin_row_scales(width, s, quarantined);
    let pad_x = 16.0 * chrome_scale;
    let text_x_offset = pad_x + 32.0 * chrome_scale;
    let right_offset = pad_x + 18.0 * chrome_scale + if quarantined { 16.0 * chrome_scale } else { 0.0 };
    let text_width = (width - right_offset - text_x_offset).max(1.0);
    // Measure both focus styles so a focus move cannot change row geometry.
    // Ordinary names keep the compact official row; wrapping is used only
    // when the actual name cannot fit at the current drawer width/scale.
    let normal = rows.ui.painter().layout(plugin.name.clone(), w::font_medium(16.5 * label_scale), egui::Color32::PLACEHOLDER, text_width);
    let focused = rows.ui.painter().layout(plugin.name.clone(), w::font_semibold(16.5 * label_scale), egui::Color32::PLACEHOLDER, text_width);
    let row_h = (STEAM_PLUGIN_ROW_HEIGHT * s).max(paint::MIN_HIT_TARGET_PX)
        .max(normal.size().y.max(focused.size().y) + 12.0 * s);
    let r = egui::Rect::from_min_size(
        egui::pos2(rows.span.min, rows.y),
        vec2(width, row_h),
    );
    rows.y = r.bottom() + STEAM_PLUGIN_ROW_GAP * s;

    let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
    let id = plugin_id(plugin);
    let hit = rows.focus.item(rows.ui, id, r, clip, rows.place);
    if hit.focused {
        rows.focus.hide_ring();
    }
    if r.intersects(rows.clip) {
        let qa_rect = if rows.clip.is_positive() { r.intersect(rows.clip) } else { r };
        crate::bigpicture::qa_state::record_focus_label(id, qa_rect, &plugin.name);
        let p = rows.ui.painter();
        if hit.focused {
            zoo::paint_zoo_focus_ring(p, r, zoo::ZooFocusStyle::WhiteInversionMenuRow, s);
        } else {
            p.rect_filled(r, egui::CornerRadius::ZERO, renderer::presentation::STEAM_SURFACE_BG);
        }
        let (ink, icon_ink, caret_ink) = if hit.focused {
            (zoo::CONTEXT_MENU_FOCUSED_INK, zoo::CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6)
        } else {
            (SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_11)
        };
        let cy = r.center().y;
        p.text(
            egui::pos2(r.left() + pad_x + 10.0 * chrome_scale, cy),
            Align2::CENTER_CENTER,
            icons::PUZZLE,
            w::font(18.0 * chrome_scale),
            icon_ink,
        );
        let chevron_x = r.right() - pad_x;
        p.text(
            egui::pos2(chevron_x - 5.0 * chrome_scale, cy),
            Align2::CENTER_CENTER,
            if pending { icons::REFRESH } else { icons::CARET_RIGHT },
            w::font(14.0 * chrome_scale),
            caret_ink,
        );
        if quarantined {
            let dot_r = 4.0 * chrome_scale;
            let dot_x = chevron_x - 18.0 * chrome_scale - dot_r;
            p.circle_filled(egui::pos2(dot_x, cy), dot_r, SpPalette::DESTRUCTIVE_RED);
        }
        let galley = if hit.focused { focused } else { normal };
        let text_x = r.left() + text_x_offset;
        let text_y = cy - galley.size().y * 0.5;
        p.galley(egui::pos2(text_x, text_y), galley, ink);
    }
    // D-pad can register an offscreen row so the real drawer reveals it,
    // but a carried A may not open a body row hidden by the sticky header.
    hit.activated && r.intersect(clip).is_positive() && !rows.ui.ctx().will_discard()
}

fn plugin_row(rows: &mut DrawerRows<'_>, plugin: &Plugin, steam_picker: bool, item: &mut RowMetrics) -> bool {
    plugin_row_state(rows, plugin, steam_picker, item, false)
}

fn plugin_row_state(rows: &mut DrawerRows<'_>, plugin: &Plugin, steam_picker: bool, item: &mut RowMetrics, pending: bool) -> bool {
    if steam_picker {
        return if pending { steam_plugin_row_state(rows, plugin, item, true) }
            else { steam_plugin_row(rows, plugin, item) };
    }
    let r = rows.next_rect(70.0);
    let id = plugin_id(plugin);
    let hit = rows.tile(id, r);
    if r.intersects(rows.clip) {
        let qa_rect = if rows.clip.is_positive() { r.intersect(rows.clip) } else { r };
        crate::bigpicture::qa_state::record_focus_label(id, qa_rect, &plugin.name);
        let s = rows.s;
        let p = rows.ui.painter();
        let quarantined = *item.quarantined.get_or_insert_with(|| management::plugin_is_quarantined(&plugin.name));
        let label = if quarantined {
            t!("Quarantined")
        } else if pending {
            t!("Loading…")
        } else {
            status_label(plugin.status)
        };
        let color = if quarantined {
            rows.theme.danger
        } else if plugin.status == Status::Loaded {
            rows.theme.accent
        } else {
            rows.theme.text_dim
        };
        p.text(
            r.left_center() + vec2(28.0 * s, 0.0),
            Align2::CENTER_CENTER,
            icons::PUZZLE,
            w::font(24.0 * s),
            rows.theme.text,
        );
        p.text(
            r.right_center() - vec2(20.0 * s, 0.0),
            Align2::CENTER_CENTER,
            if pending { icons::REFRESH } else { icons::CARET_RIGHT },
            w::font(17.0 * s),
            rows.theme.text_dim,
        );
        let status = paint::line(
            p,
            r.right_center() - vec2(39.0 * s, 0.0),
            Align2::RIGHT_CENTER,
            label,
            w::font_medium(16.0 * s),
            color,
            r.width() * 0.32,
        );
        let width = status.left() - r.left() - 68.0 * s;
        paint::line(
            p,
            r.left_top() + vec2(55.0 * s, 11.0 * s),
            Align2::LEFT_TOP,
            &plugin.name,
            w::font_semibold(20.0 * s),
            rows.theme.text,
            width,
        );
        let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
        paint::line(
            p,
            r.left_bottom() + vec2(55.0 * s, -10.0 * s),
            Align2::LEFT_BOTTOM,
            version,
            w::font_medium(16.0 * s),
            rows.theme.text_dim,
            width,
        );
    }
    hit.activated
}


#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum P08Owner {
    #[default]
    First,
    Native,
    ToWeb,
    WebEdge,
    Web,
    ToNative,
}

#[derive(Default)]
struct P08Entry {
    owner: P08Owner,
    rendered: bool,
    open_next: bool,
}

impl P08Entry {
    // Up is reserved only at the landing edge, before a second press goes
    // into the plugin. Once inside, even Up retains its original Web meaning.
    fn input(&mut self, p: Press, focused: bool) -> bool {
        if p == Press::QuickAccess { return false; }
        if self.open_next || matches!(self.owner, P08Owner::ToWeb | P08Owner::ToNative) {
            return true;
        }
        if !self.rendered { return false; }
        match self.owner {
            P08Owner::Native if focused => match p {
                Press::A => { self.open_next = true; true }
                Press::Move(Dir::Down) => { self.owner = P08Owner::ToWeb; true }
                Press::Move(_) => true,
                _ => false,
            },
            P08Owner::WebEdge if p == Press::Move(Dir::Up) => {
                self.owner = P08Owner::ToNative;
                true
            }
            P08Owner::WebEdge => {
                self.owner = P08Owner::Web;
                false
            }
            _ => false,
        }
    }

    fn paint(&mut self, rows: &mut DrawerRows<'_>, count: &str) -> bool {
        self.paint_named(rows, qa_id("p08-open"), t!("Review local collections"), count, true)
    }

    fn paint_named(&mut self, rows: &mut DrawerRows<'_>, id: Id, label: &str, detail: &str, collection: bool) -> bool {
        let rect = rows.next_rect(if rows.open_style { 56.0 } else { 50.0 });
        let visible = rows.active && rect.intersect(rows.clip).is_positive();
        if !rows.active {
            *self = Self::default();
            return false;
        }
        match self.owner {
            P08Owner::First | P08Owner::ToNative => {
                rows.focus.redirect_direction(id);
                self.owner = P08Owner::Native;
            }
            P08Owner::ToWeb => {
                if rows.focus.current == Some(id) { rows.focus.current = None; }
                self.owner = P08Owner::WebEdge;
            }
            _ => {}
        }
        if rows.focus.current == Some(id) {
            // The only pad activation accepted here is the typed open:
            // A/Enter used on Allow or a previous owner cannot open it.
            rows.focus.take_press();
        }
        let hit = rows.tile(id, rect);
        let clicked = hit.response.is_some_and(|r| r.clicked());
        if hit.focused {
            self.owner = P08Owner::Native;
            // Existing explicit, allowlisted QA action; never a plugin title,
            // candidate name, or a word supplied by the embedded page.
            if collection {
                paint::qa_record_control(rows.ui.painter(), rect.intersect(rows.clip), t!("Review"));
            }
        }
        rows.button_text(rect, if collection { icons::FOLDER } else { icons::GEAR }, label, detail, rows.theme.text);
        self.rendered = visible;
        let requested = std::mem::take(&mut self.open_next);
        visible && (clicked || (requested && hit.focused))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiptField {
    Name,
    AppId,
}

impl ReceiptField {
    fn id(self) -> Id {
        qa_id(match self {
            Self::Name => "p08-edit-name",
            Self::AppId => "p08-edit-app",
        })
    }

    fn row(self, rows: &mut DrawerRows<'_>, value: &str, draft: Option<&mut ReceiptTextEdit>) -> bool {
        let label = match self {
            Self::Name => t!("Collection name"),
            Self::AppId => t!("Visible game App ID"),
        };
        let rect = rows.next_rect(56.0);
        let hit = rows.tile(self.id(), rect);
        if let Some(draft) = draft {
            rows.button_text(rect, icons::GEAR, label, "", rows.theme.text);
            let preview = egui::Rect::from_min_max(
                egui::pos2(rect.right() - rect.width() * 0.40, rect.top() + 4.0),
                egui::pos2(rect.right() - 15.0 * rows.s, rect.bottom() - 4.0),
            ).intersect(rows.clip);
            if preview.is_positive() {
                draft.keyboard.field_rect = Some(preview);
                rows.ui.painter().rect_filled(preview, 3.0, rows.theme.surface);
                osk::paint_single_line_selection(
                    rows.ui.painter(), preview, &draft.value, "", w::font(18.0 * rows.s), rows.theme,
                    rows.ui.input(|i| i.time), true, draft.keyboard.caret,
                    draft.keyboard.selected_all.then(|| 0..draft.value.chars().count()),
                );
            }
            draft.painted = Some(rows.ui.ctx().cumulative_frame_nr());
        } else {
            rows.button_text(rect, icons::GEAR, label, value, rows.theme.text);
        }
        rows.active && hit.activated
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReceiptTextTarget {
    owner: u64,
    view: u64,
    receipt: u64,
    field: ReceiptField,
}

const RECEIPT_TEXT_LIMIT: usize = 128;

struct ReceiptTextEdit {
    target: ReceiptTextTarget,
    value: String,
    keyboard: osk::OskState,
    input: osk::OskInput,
    physical_events: Vec<egui::Event>,
    physical_preedit: bool,
    opened_frame: u64,
    painted: Option<u64>,
    cancel: bool,
}

impl ReceiptTextEdit {
    fn new(target: ReceiptTextTarget, value: String, frame: u64) -> Self {
        let mut keyboard = osk::OskState::game_draft();
        keyboard.configure_private_field_pinyin(target.field == ReceiptField::Name,
            i18n::language() == i18n::Lang::SimplifiedChinese);
        keyboard.sync_target(target.field.id().with((target.owner, target.view, target.receipt)), &value);
        Self {
            target, value, keyboard, input: Default::default(), physical_events: Vec::new(), physical_preedit: false,
            opened_frame: frame, painted: None, cancel: false,
        }
    }

    fn physical(&mut self, ctx: &egui::Context) {
        let ordinary = self.target.field == ReceiptField::Name;
        let events = std::mem::take(&mut self.physical_events);
        if events.iter().any(|e| matches!(e, egui::Event::Ime(_))) {
            self.keyboard.retire_for_physical_text();
        }
        let (events, preedit, claim) = receipt_physical_frame(events, ordinary, self.physical_preedit);
        self.physical_preedit = preedit;
        if claim {
            // Prevent this IME/edit frame from also issuing R2 or a touch
            // confirmation. A later isolated press may submit.
            self.keyboard.reserve_physical_draft_frame(ctx);
        }
        if events.is_empty() {
            return;
        }
        let outside = ctx.input_mut(|i| std::mem::replace(&mut i.events, events));
        let before = self.value.clone();
        let caret = self.keyboard.caret;
        let selected = self.keyboard.selected_all;
        // Cut and Copy were removed by the caller. Use the existing local editor
        // for scalar caret motion, select-all, literal paste and Pinyin.
        let (changed, _) = osk::edit_physical_segment(
            &mut self.keyboard, &mut self.value, ctx, false, false, ordinary, false,
        );
        ctx.input_mut(|i| i.events = outside);
        if self.value.chars().count() > RECEIPT_TEXT_LIMIT
            || self.value.chars().any(|c| matches!(c, '\u{2028}' | '\u{2029}'))
        {
            self.value = before;
            self.keyboard.caret = caret;
            self.keyboard.selected_all = selected;
        }
        if self.keyboard.caret != caret || self.keyboard.selected_all != selected || changed {
            ctx.request_repaint();
        }
    }

    fn press(&mut self, press: Press) {
        if matches!(press, Press::B | Press::ToggleOsk) {
            self.cancel = true;
            self.input = Default::default();
        } else if !self.cancel {
            self.input.handle_press(press, false);
        }
    }

    fn frame(&mut self, ui: &egui::Ui, screen: egui::Rect, s: f32, theme: &ui::Theme, now: f64) -> Option<bool> {
        if self.cancel {
            return Some(false);
        }
        if self.opened_frame == ui.ctx().cumulative_frame_nr() {
            // The field's pointer release/A also opened us. Do not even
            // create keyboard hit targets until a later frame.
            ui.ctx().request_repaint();
            return None;
        }
        self.keyboard.sync_prefs(ui.ctx());
        self.physical(ui.ctx());
        let input = std::mem::take(&mut self.input);
        for action in osk::draw_overlay(&mut self.keyboard, ui, theme, s, screen, now, t!("Done"), input) {
            let result = osk::apply_overlay_action(
                &mut self.keyboard, &mut self.value, action, Some(RECEIPT_TEXT_LIMIT), false,
            );
            if result.hide {
                return Some(false);
            }
            if result.changed {
                ui.ctx().request_repaint();
            }
            if result.submitted {
                return Some(true);
            }
        }
        None
    }
}

fn receipt_physical_frame(
    events: Vec<egui::Event>, ordinary: bool, pending: bool,
) -> (Vec<egui::Event>, bool, bool) {
    use egui::{Event, ImeEvent, Key};
    let ime = events.iter().any(|e| matches!(e, Event::Ime(_)));
    let mut active = ordinary && pending;
    let mut claim = pending || ime;
    let mut edits = Vec::new();
    for event in events {
        match event {
            Event::Ime(ImeEvent::Enabled) => {}
            Event::Ime(ImeEvent::Preedit { text, .. }) if ordinary => { active = !text.is_empty(); }
            Event::Ime(ImeEvent::Commit(s)) if ordinary => {
                active = false;
                if !s.is_empty() { edits.push(Event::Paste(s)); }
            }
            Event::Ime(ImeEvent::Disabled) => { active = false; }
            Event::Ime(_) => {}
            // A native backend can emit Text beside the same platform IME
            // commit. The owned platform transaction wins, and protected
            // fields (here numeric App ID) exclude it altogether.
            Event::Text(_) | Event::Paste(_) if ime || active || pending => {}
            Event::Text(_) | Event::Paste(_) => { claim = true; edits.push(event); }
            Event::Key { key: Key::Enter, .. } => {}
            Event::Key { pressed: true, .. } if ime || active || pending => {}
            Event::Key { pressed: true, .. } => { claim = true; edits.push(event); }
            _ => {}
        }
    }
    (edits, active, claim)
}

// Suppress the non-typing QAM map, not real global Guide/Menu/QAM keys.
// This also consumes text from a draft invalidated before the mapping stage.
fn capture_receipt_text_keys(ctx: &egui::Context, draft: Option<&mut ReceiptTextEdit>) {
    use egui::{Event, Key};
    let events = ctx.input_mut(|i| {
        let mut events = Vec::new();
        i.events.retain(|event| {
            match event {
                Event::Key { key: Key::F1 | Key::F2 | Key::Home, modifiers, .. } if modifiers.is_none() => return true,
                Event::Ime(_) | Event::Key { .. } | Event::Text(_) | Event::Paste(_) => events.push(event.clone()),
                Event::Copy | Event::Cut => {}
                _ => return true,
            }
            false
        });
        events
    });
    if let Some(draft) = draft {
        draft.cancel |= events.iter().any(osk::draft_escape_edge);
        draft.physical_events = events;
    }
}

struct TechPanel {
    source: std::sync::Arc<services::tech::Source>,
    view_token: u64,
    entry: P08Entry,
    open: bool,
    preview: Option<collection_preview::ManualPreview>,
    review_input: collection_preview::ReviewInput,
    receipts: services::tech::Receipts,
    editing: Option<u64>,
    text_edit: Option<ReceiptTextEdit>,
    rename: String,
    member: String,
    delete_confirm: Option<u64>,
    notice: Option<&'static str>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native: Option<services::tech::NativeReview>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native_page: usize,
}

impl Drop for TechPanel {
    fn drop(&mut self) { self.source.revoke(); }
}

fn next_p08_min_games(current: usize, candidate_counts: impl IntoIterator<Item = usize>) -> usize {
    let mut steps = vec![0, 1, 2, 5, 10, 25, 50];
    // A group drops out at count + 1, within the pointer control's range.
    steps.extend(candidate_counts.into_iter()
        .filter_map(|count| count.checked_add(1))
        .filter(|step| (1..=4096).contains(step)));
    steps.sort_unstable();
    steps.dedup();
    steps.into_iter().find(|&step| step > current).unwrap_or(0)
}

impl TechPanel {
    fn new(source: std::sync::Arc<services::tech::Source>, view_token: u64) -> Self {
        Self { source, view_token, entry: P08Entry::default(), open: false, preview: None,
            review_input: Default::default(), receipts: Default::default(),
            editing: None, text_edit: None, rename: String::new(), member: String::new(), delete_confirm: None, notice: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            native: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            native_page: 0,
        }
    }
    fn live(&self) -> bool {
        services::tech::review_source(self.source.owner, "Tech Collections", self.view_token)
            .is_some_and(|live| std::sync::Arc::ptr_eq(&live, &self.source))
    }

    fn close(&mut self) {
        self.entry = P08Entry { owner: P08Owner::ToNative, ..Default::default() };
        self.source.cancel_native(None);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.native = None; self.native_page = 0; }
        if let Some(mut preview) = self.preview.take() { preview.cancel(); }
        self.review_input.retire();
        self.open = false;
        self.editing = None;
        self.text_edit = None;
        self.delete_confirm = None;
        self.member.clear();
        self.rename.clear();
        self.notice = None;
    }
    fn pointer_state(rows: &DrawerRows<'_>) -> (bool, bool) {
        rows.ui.input(|i| {
            let edge = i.pointer.any_pressed() || i.pointer.any_released()
                || i.raw.events.iter().any(|event| matches!(event,
                    egui::Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::End
                        | egui::TouchPhase::Cancel, .. }
                    | egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }));
            (i.pointer.any_down(), edge)
        })
    }

    fn retire_review_rows(rows: &mut DrawerRows<'_>) {
        rows.focus.take_press();
        rows.focus.retire_drawer_pointer_for_repaint();
    }

    fn replace_review_input(input: &mut collection_preview::ReviewInput, rows: &mut DrawerRows<'_>) {
        let (down, _) = Self::pointer_state(rows);
        input.replace(rows.ui.ctx().cumulative_frame_nr(), down);
        Self::retire_review_rows(rows);
        rows.ui.ctx().request_repaint();
    }

    fn candidate_row_id(view: u64, generation: u64, id: &str) -> Id {
        // The stable model id can be identical after a name/member refresh.
        // A hit target belongs to a concrete native view AND presentation.
        qa_id("p08-candidate").with((view, generation, id))
    }

    fn paint_candidate_choices(
        rows: &mut DrawerRows<'_>, preview: &mut collection_preview::ManualPreview,
        input: &mut collection_preview::ReviewInput, view: u64,
    ) -> (bool, Option<Id>) {
        let ctx = rows.ui.ctx().clone();
        let (down, edge) = Self::pointer_state(rows);
        let live_pass = rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
            && super::super::handoff::focused(&ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard();
        if live_pass && let Some(anchor) = input.take_return_focus() {
            let target = anchor.map_or_else(|| qa_id("p08-refresh"),
                |id| Self::candidate_row_id(view, input.generation(), &id));
            Self::retire_review_rows(rows);
            rows.focus.redirect_direction(target);
        }
        let armed = input.presented(ctx.cumulative_frame_nr(), live_pass, down, edge);
        if !armed {
            Self::retire_review_rows(rows);
            if live_pass && !down { ctx.request_repaint(); }
        }
        let mut last = None;
        let mut toggle = None;
        for c in preview.filtered_candidates() {
            let caption = format!("{} / {}{}", c.category.as_deref().unwrap_or(""), c.appids.len(),
                if c.selected { " [x]" } else { "" });
            if c.duplicate == collection_preview::DuplicateStatus::Unique {
                let id = Self::candidate_row_id(view, input.generation(), &c.id);
                last = Some(id);
                let activated = rows.button(id, icons::FOLDER, &c.name, &caption, false);
                if armed && activated { toggle = Some(c.id.clone()); }
            } else { rows.note(&format!("{} ({})", c.name, t!("Already exists"))); }
            if let Some(same) = c.same_members_as.as_deref() {
                rows.note(&t!("Same games as {name}",name=same));
            }
        }
        if let Some(id) = toggle { preview.toggle(&id); }
        (armed, last)
    }

    fn refresh(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>, plugin: &Plugin) {
        let anchor = self.preview.as_ref().and_then(|preview| {
            preview.focused_candidate(|row| rows.focus.current == Some(Self::candidate_row_id(
                self.view_token, self.review_input.generation(), &row.id,
            )))
        }).cloned();
        // The old review is retired before any new candidate can register.
        Self::replace_review_input(&mut self.review_input, rows);
        let prev_filter = self.preview.take().map(|mut p| {
            let filter = p.filter().clone();
            p.cancel();
            filter
        });
        let owner = self.source.owner;
        let result = context::p08_catalog(f, owner).and_then(|(apps, mut inputs)| {
            inputs.extend(self.source.proposals());
            let visible: std::collections::BTreeSet<_> = apps.into_keys().collect();
            let existing = services::tech::local(owner, |s| Ok(s.rows())).ok()?
                .into_iter().map(|(_,row)|row)
                .filter(|r| r.appids.is_subset(&visible) && context::title(&r.name) == Some(r.name.as_str()))
                .collect::<Vec<_>>();
            let mut preview = collection_preview::ManualPreview::new(
                owner, Some(owner), &plugin.name, &visible, &existing, &inputs,
            )?;
            if let Some(filter) = prev_filter {
                preview.set_filter(filter);
            }
            Some(preview)
        });
        if let Some(anchor) = anchor.as_ref() {
            if let Some(next) = result.as_ref() {
                self.review_input.queue_return_focus(next.return_candidate(anchor));
            }
            // The refresh frame has no new candidate geometry. Reconcile it
            // to a stable control, then rebind the confirmed row on live paint.
            rows.focus.redirect_direction(qa_id("p08-refresh"));
        }
        self.notice = result.is_none().then(|| t!("Collection preview unavailable"));
        self.preview = result;
    }
    fn apply(&mut self, f: &mut Frame<'_>, key: u64, edit: services::tech::Change<'_>) {
        let owner = self.source.owner;
        let ok = context::p08_catalog(f, owner).and_then(|(apps, _)| {
            let visible = apps.into_keys().collect();
            services::tech::local(owner, |store| self.receipts.change(owner, &visible, key, edit, store)).ok()
        }).is_some();
        self.delete_confirm = None;
        self.notice = Some(if ok { t!("Updated Aurora local shelf") } else { t!("Collection changed or unavailable") });
    }
    fn field(rows: &mut DrawerRows<'_>, key: &str, label: &str, value: &mut String) {
        rows.caption(label);
        let rect = rows.next_rect(36.);
        let mut ui = egui::Ui::new(
            rows.ui.ctx().clone(),
            rows.ui.id().with(key),
            egui::UiBuilder::new().max_rect(rect).layer_id(rows.ui.layer_id()),
        );
        ui.set_clip_rect(rows.clip);
        ui.add_enabled(rows.active, egui::TextEdit::singleline(value).char_limit(128));
    }
    fn owns_text(&self, owner: u64) -> bool {
        self.text_edit.as_ref().is_some_and(|edit| {
            let target = edit.target;
            self.open && self.delete_confirm.is_none() && owner != 0
                && owner == self.source.owner && target.owner == owner && target.view == self.view_token
                && self.editing == Some(target.receipt) && self.receipts.issued.contains_key(&target.receipt)
        })
    }

    fn finish_text(&mut self, owner: u64, done: bool) -> Option<Id> {
        let valid = self.owns_text(owner) && self.live();
        let edit = self.text_edit.take()?;
        if !valid {
            return None;
        }
        if done {
            // No Shelf/service call here. Only a new, explicit row activation
            // can apply this candidate draft using the original receipt.
            match edit.target.field {
                ReceiptField::Name => self.rename = edit.value,
                ReceiptField::AppId => self.member = edit.value,
            }
        }
        Some(edit.target.field.id())
    }

    fn receipt_fields(&mut self, rows: &mut DrawerRows<'_>, key: u64) -> bool {
        for (field, value) in [(ReceiptField::Name, &self.rename), (ReceiptField::AppId, &self.member)] {
            let active = rows.active;
            rows.active &= self.delete_confirm.is_none() && self.text_edit.is_none();
            let draft = self.text_edit.as_mut().filter(|edit| edit.target.field == field);
            let begin = field.row(rows, value, draft);
            rows.active = active;
            if begin {
                let target = ReceiptTextTarget { owner: self.source.owner, view: self.view_token, receipt: key, field };
                self.text_edit = Some(ReceiptTextEdit::new(target, value.clone(), rows.ui.ctx().cumulative_frame_nr()));
                rows.focus.take_press();
                rows.ui.ctx().request_repaint();
                return true;
            }
        }
        self.text_edit.is_some()
    }

    fn editor(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>, key: u64) {
        let Some(old) = self.receipts.issued.get(&key) else {
            self.editing = None;
            self.text_edit = None;
            return;
        };
        rows.heading(&old.name);
        rows.note(&old.appids.iter().take(32).map(u32::to_string).collect::<Vec<_>>().join(", "));
        if rows.button(qa_id("p08-edit-back"), icons::BACK, t!("Back"), "", false) {
            self.editing = None;
            self.delete_confirm = None;
            return;
        }
        if self.receipt_fields(rows, key) {
            return; // an editor opening edge is never a mutation edge
        }
        if rows.button(qa_id("p08-rename"), icons::CHECK, t!("Rename local shelf"), "", false) {
            let name = self.rename.trim().to_owned();
            self.apply(f,key,services::tech::Change::Rename(&name));
        }
        if let Ok(id) = self.member.trim().parse::<u32>() {
            for (key_s,label,add) in [
                ("p08-add", t!("Add game to local shelf"), true),
                ("p08-remove", t!("Remove from local shelf"), false),
            ] {
                if rows.button(qa_id(key_s), icons::CHECK, label, &id.to_string(), false) {
                    self.apply(f,key,services::tech::Change::Member(id,add));
                }
            }
        }
        if self.delete_confirm == Some(key) {
            if rows.button(qa_id("p08-stop-delete"), icons::BACK, t!("Cancel"), "", false) { self.delete_confirm = None; }
            if rows.button(qa_id("p08-do-delete"), icons::CHECK, t!("Confirm deletion of this test shelf"), "", true) {
                self.apply(f,key,services::tech::Change::Delete);
                if !self.receipts.issued.contains_key(&key) { self.editing = None; }
            }
        } else if rows.button(qa_id("p08-delete"),icons::X,t!("Delete local test shelf"),"",true) {
            self.delete_confirm = Some(key);
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn show_native(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>, plugin: &Plugin) -> bool {
        use collection_preview::NativePageDirection::{Next, Previous};
        use services::tech::{NativeOperation, NativeReview};

        let Some(draft) = self.source.native_draft_for_review() else {
            self.native = None;
            return false;
        };
        let is_new = self.native.as_ref().is_none_or(|review| !review.is_for(&draft));
        if is_new {
            self.native_page = 0;
            Self::replace_review_input(&mut self.review_input, rows);
            let request = draft.request();
            self.native = context::p08_catalog(f, self.source.owner).and_then(|(apps, _)| {
                NativeReview::capture(draft, &apps.into_keys().collect()).ok()
            });
            if self.native.is_none() {
                self.source.cancel_native(Some(request));
                self.notice = Some(t!("Collection changed or unavailable"));
                return true;
            }
        }
        let Some(review) = self.native.as_ref() else { return false; };
        let request = review.request();
        let action = match (review.operation(), review.id()) {
            (NativeOperation::Sync, None) => t!("Create local collection"),
            (NativeOperation::Sync, Some(_)) => t!("Edit local test shelf"),
            (NativeOperation::Remove, _) => t!("Remove from local shelf"),
            (NativeOperation::Delete, _) => t!("Delete local test shelf"),
        };
        rows.heading(action);
        if let Some(id) = review.id() {
            rows.note(&format!("{} · #{id}", review.title()));
        } else {
            rows.note(review.title());
        }
        rows.note(t!("Syncs to Aurora local shelves only (never modifies Steam VDF)."));
        let page = collection_preview::native_members_page(review.before(), review.after(), self.native_page);
        rows.note(&format!("{} ({}): {}", t!("Before"), review.before().map_or(0, |ids| ids.len()), page.before));
        rows.note(&format!("{} ({}): {}", t!("After"), review.after().map_or(0, |ids| ids.len()), page.after));
        let prev_id = qa_id("p08-native-prev").with(request);
        let next_id = qa_id("p08-native-next").with(request);
        let cancel_id = qa_id("p08-native-cancel").with(request);
        let previous = page.step(Previous);
        let next = page.step(Next);
        let ctx = rows.ui.ctx().clone();
        let (down, edge) = Self::pointer_state(rows);
        let live = rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
            && super::super::handoff::focused(&ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard();
        let armed = self.review_input.presented(ctx.cumulative_frame_nr(), live, down, edge);
        if !armed {
            Self::retire_review_rows(rows);
            if live && !down { ctx.request_repaint(); }
        }
        if live {
            let vanished = match rows.focus.current {
                Some(id) if id == prev_id && previous.is_none() => Some(Previous),
                Some(id) if id == next_id && next.is_none() => Some(Next),
                _ => None,
            };
            if let Some(arrow) = vanished {
                Self::retire_review_rows(rows);
                rows.focus.redirect_direction(match page.focus_arrow(arrow) {
                    Some(Previous) => prev_id,
                    Some(Next) => next_id,
                    None => cancel_id,
                });
            }
        }
        if page.pages > 1 { rows.note(&format!("{}/{}", page.index + 1, page.pages)); }
        let go_previous = previous.is_some()
            && rows.button(prev_id, icons::BACK, t!("Previous"), "", false);
        let go_next = next.is_some()
            && rows.button(next_id, icons::LIST, t!("Next"), "", false);
        let turn = match (go_previous, go_next) {
            (true, false) if armed => previous,
            (false, true) if armed => next,
            _ => None,
        };

        let cancel = rows.button(cancel_id, icons::BACK, t!("Cancel"), "", false);
        // Keep buttons positioned from the same painted page, then commit at
        // most one move and retire the input before a new member page exists.
        let confirm = !is_new && rows.button(qa_id("p08-native-confirm").with(request), icons::CHECK,
            t!("Confirm"), "", review.operation() == NativeOperation::Delete);
        if let Some(index) = turn {
            self.native_page = index;
            Self::replace_review_input(&mut self.review_input, rows);
            return true;
        }
        if cancel {
            self.source.cancel_native(Some(request));
            self.native = None;
            return true;
        }
        if armed && confirm {
            let confirmed = self.native.take().and_then(|review| {
                let owner = self.source.owner;
                let version = plugin.version.as_deref()?;
                let (apps, _) = context::p08_catalog(f, owner)?;
                review.confirm(&self.source, &mut self.receipts, owner, version, &apps.into_keys().collect()).ok()
            }).is_some();
            if confirmed { self.refresh(rows, f, plugin); } else { self.source.cancel_native(Some(request)); }
            self.notice = Some(if confirmed { t!("Updated Aurora local shelf") } else { t!("Collection changed or unavailable") });
        }
        true
    }

    fn paint_entry(&mut self, rows: &mut DrawerRows<'_>) -> bool {
        if self.open || !self.live() {
            return false;
        }
        let count = self.source.count();
        let count = if count == 0 { String::new() } else { count.to_string() };
        if !self.entry.paint(rows, &count) { return false; }
        self.entry = P08Entry::default();
        self.open = true;
        rows.ui.ctx().request_repaint();
        true
    }

    fn show(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>, plugin: &Plugin) -> bool {
        if !self.open {
            if !self.paint_entry(rows) { return false; }
            self.refresh(rows, f, plugin);
            // Do not draw any mutation/confirmation widgets on the opening
            // frame: the same touch or controller key stops at the entry.
            return true;
        }
        // A multipass repaint can revisit show() with the input that opened
        // or refreshed this review. That batch never reaches its replacement.
        if self.review_input.replaced_this_frame(rows.ui.ctx().cumulative_frame_nr()) {
            Self::retire_review_rows(rows);
            return true;
        }
        if rows.button(qa_id("decky-back"), icons::BACK, t!("Close collection review"), "", false) {
            self.close();
            rows.ui.ctx().request_repaint();
            return true;
        }
        if let Some(msg) = self.notice { rows.note(msg); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.show_native(rows, f, plugin) {
            self.text_edit = None;
            return true;
        }
        if let Some(key) = self.editing { self.editor(rows,f,key); return true; }
        if rows.button(qa_id("p08-refresh"), icons::LIST, t!("Refresh collection candidates"), "", false) {
            self.refresh(rows,f,plugin);
            return true; // no newly built candidate or receipt registers on the refresh frame
        }
        let steam = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(rows.ui.ctx());
        let mut footer_anchor = qa_id("p08-refresh");
        let mut saved = false;
        if let Some(preview) = self.preview.as_mut() {
            let mut filter = preview.filter().clone();
            Self::field(rows,"p08-query",t!("Filter by keyword"), &mut filter.query);
            let mut cat = filter.category.take().unwrap_or_default();
            Self::field(rows,"p08-category",t!("Filter by category"), &mut cat);
            filter.category = (!cat.trim().is_empty()).then_some(cat);
            if rows.button(qa_id("p08-next-category"), icons::LIST, t!("Next category"),
                filter.category.as_deref().unwrap_or(t!("All")), false)
            {
                filter.category = preview.next_category(filter.category.as_deref());
            }
            rows.caption(t!("Minimum games"));
            let rect = rows.next_rect(36.);
            let mut ui = egui::Ui::new(
                rows.ui.ctx().clone(),
                rows.ui.id().with("p08-min"),
                egui::UiBuilder::new().max_rect(rect).layer_id(rows.ui.layer_id()),
            );
            ui.set_clip_rect(rows.clip);
            ui.add_enabled(rows.active, egui::DragValue::new(&mut filter.min_games).range(0..=4096));
            if rows.button(qa_id("p08-next-min"), icons::LIST, t!("Next minimum game count"),
                &filter.min_games.to_string(), false)
            {
                filter.min_games = next_p08_min_games(
                    filter.min_games,
                    preview.min_games_candidate_counts_for(&filter),
                );
            }
            if rows.button(qa_id("p08-hide"),icons::LIST,t!("Hide existing collections"),
                if filter.hide_duplicates { t!("On") } else { t!("Off") }, false)
            { filter.hide_duplicates = !filter.hide_duplicates; }
            if preview.filter() != &filter {
                let anchor = preview.focused_candidate(|row| rows.focus.current == Some(
                    Self::candidate_row_id(self.view_token, self.review_input.generation(), &row.id),
                )).cloned();
                preview.set_filter(filter);
                Self::replace_review_input(&mut self.review_input, rows);
                if let Some(anchor) = anchor.as_ref() {
                    self.review_input.queue_return_focus(preview.return_candidate(anchor));
                }
            }
            if !steam { Self::preview_summary(rows, preview); }
            footer_anchor = qa_id("p08-hide");
            let (armed, last) = Self::paint_candidate_choices(
                rows, preview, &mut self.review_input, self.view_token,
            );
            if let Some(last) = last { footer_anchor = last; }
            if !preview.candidates().is_empty() && preview.selected_count() > 0
                && {
                    footer_anchor = qa_id("p08-import").with((self.view_token, self.review_input.generation()));
                    let activated = rows.button(footer_anchor,icons::CHECK,t!("Create selected local test shelves"),"",false);
                    armed && activated
                }
            {
                let owner = self.source.owner;
                let created = context::p08_catalog(f, owner).and_then(|(apps,_)| {
                    let visible = apps.into_keys().collect();
                    services::tech::local(owner, |store| self.receipts.import(owner,&visible,preview,store)).ok()
                });
                saved = created.is_some();
                if !saved { self.notice = Some(t!("Could not finish the import; refresh to review local shelves")); }
            }
        }
        if saved {
            self.refresh(rows,f,plugin);
            if self.preview.is_some() { self.notice = Some(t!("Local collection selection saved")); }
            return true; // the accepted import cannot open an issued receipt on this batch
        }
        for (&key,row) in &self.receipts.issued {
            footer_anchor = qa_id("p08-owned").with(key);
            if rows.button(footer_anchor,icons::GEAR,&row.name,t!("Edit local test shelf"),false) {
                self.editing = Some(key);
                self.rename = row.name.clone();
                self.member.clear();
                self.delete_confirm = None;
            }
        }
        if steam && let Some(preview) = self.preview.as_ref() {
            Self::preview_summary(rows, preview);
            super::steam_footer_extent(rows, footer_anchor);
        }
        true
    }
    fn preview_summary_lines(preview: &collection_preview::ManualPreview) -> [String; 2] {
        let summary = preview.summary();
        [
            t!("Showing {visible}/{total}; selected {selected} ({games} games)",
                visible=summary.visible_candidates, total=summary.total_candidates,
                selected=summary.selected_candidates, games=summary.selected_unique_apps),
            t!("Ignoring current filters: eligible {eligible}; existing {duplicates}; skipped {skipped}",
                eligible=summary.eligible_candidates, duplicates=summary.duplicate_candidates,
                skipped=summary.skipped_empty+summary.skipped_invalid+summary.skipped_duplicate_candidates),
        ]
    }
    fn preview_summary(rows: &mut DrawerRows<'_>, preview: &collection_preview::ManualPreview) {
        for line in Self::preview_summary_lines(preview) {
            rows.note(&line);
        }
    }
}

fn collection_disclosure_sheet(
    rows: &mut DrawerRows<'_>,
    plugin: &Plugin,
    owner: u64,
    decision: &mut Option<CollectionDisclosure>,
) -> Option<Navigation> {
    if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
        return Some(Navigation::Back);
    }
    rows.heading(t!("Collection access"));
    let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
    rows.note(&t!("{name} · {version}", name = &plugin.name, version = version));
    if rows.button(qa_id("decky-collection-deny"), icons::BACK, t!("Deny"), "", false) {
        *decision = Some(CollectionDisclosure::Deny);
        rows.ui.ctx().request_repaint();
        return None;
    }
    if rows.button(
        qa_id("decky-collection-allow"),
        icons::CHECK,
        t!("Allow this view"),
        t!("This view"),
        false,
    ) {
        if let Some(ver) = plugin.version.as_deref().filter(|v| !v.is_empty()) {
            *decision = Some(CollectionDisclosure::Allow {
                owner,
                name: plugin.name.clone(),
                version: ver.to_owned(),
            });
            rows.ui.ctx().request_repaint();
        }
        return None;
    }
    None
}

fn quarantine_view(
    rows: &mut DrawerRows<'_>,
    plugin: &Plugin,
    health: health_guard::PluginHealth,
    rollback_version: Option<&str>,
    can_manage: bool,
) -> Option<Navigation> {
    if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
        return Some(Navigation::Back);
    }
    rows.heading(&plugin.name);
    // Use the same health snapshot for current state and historical counts;
    // a second independently sampled notice can disagree during a reset.
    if health.quarantined {
        rows.note(t!("Quarantined"));
        if let Some(notice) = health.current_quarantine_notice() {
            rows.note(i18n::tr(notice));
        }
    }
    rows.note(&t!(
        "Recent health faults: {crashes} crashes · {timeouts} RPC timeouts",
        crashes = health.crashes_in_window,
        timeouts = health.rpc_timeouts_in_window
    ));
    if rows.button(
        qa_id("decky-quarantine-retry"),
        icons::REFRESH,
        t!("Retry (un-quarantine)"),
        "",
        false,
    ) {
        let _ = management::clear_plugin_quarantine(&plugin.name);
        rows.ui.ctx().request_repaint();
        return None;
    }
    if let Some(ver) = rollback_version {
        rows.note(&t!(
            "Verified rollback backup {version} is available in Manage plugins.",
            version = ver
        ));
        if can_manage
            && rows.button(
                qa_id("decky-quarantine-rollback"),
                icons::RESTORE,
                t!("Roll back plugin"),
                ver,
                false,
            )
        {
            return Some(Navigation::Manage);
        }
    }
    None
}

fn detail_unready_notice(plugin: &Plugin, mode: grants::ConsentMode) -> Option<String> {
    if plugin.status != Status::Loaded || ready_for(plugin, mode) {
        return None;
    }
    let api_supported = matches!(plugin.api_version, Some(0 | 1 | 2))
        || (plugin.api_version == Some(3) && !mode.strict_consent());
    if !api_supported {
        return Some(match plugin.api_version {
            Some(api) => format!("{} (API {api}) · {}", t!("Decky plugin"), t!("Unsupported")),
            None => format!(
                "{} (API {}) · {}",
                t!("Decky plugin"),
                t!("Unknown"),
                t!("Unsupported")
            ),
        });
    }
    if plugin.version.is_none() {
        return Some(format!(
            "{} · {}",
            t!("Installed version unknown."),
            t!("Local metadata could not be verified.")
        ));
    }
    if loader::standard::HostSafetyPolicy::is_npu_plugin(&plugin.name)
        && mode.strict_consent()
        && (plugin.api_version != Some(1)
            || plugin.version.as_deref()
                != Some(loader::standard::HostSafetyPolicy::NPU_AUDITED_VERSION))
    {
        let installed = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
        return Some(t!(
            "Requires Odin3 NPU Power {version} with API 1. Installed version {installed}.",
            version = loader::standard::HostSafetyPolicy::NPU_AUDITED_VERSION,
            installed = installed
        ));
    }
    if plugin.loaded_version.is_none() {
        return Some(t!("Loader did not report a usable version.").to_owned());
    }
    Some(error_text(Failure::Version).to_owned())
}

fn details(rows: &mut DrawerRows<'_>, plugin: &Plugin, runtime: Result<(), Failure>, checking: bool) -> Option<Navigation> {
    details_for(rows, plugin, runtime, checking, grants::ConsentMode::native())
}

fn details_for(
    rows: &mut DrawerRows<'_>,
    plugin: &Plugin,
    runtime: Result<(), Failure>,
    checking: bool,
    mode: grants::ConsentMode,
) -> Option<Navigation> {
    if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
        return Some(Navigation::Back);
    }
    rows.heading(&plugin.name);
    let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
    rows.note(&t!("Installed version {version}", version = version));
    if checking {
        if plugin.root {
            rows.note(t!("This plugin requests root access."));
        }
        rows.note(t!("Checking installed plugins and Decky Loader…"));
        return None;
    }
    rows.note(&t!("Decky status: {status}", status = status_label(plugin.status)));
    if let Some(v) = &plugin.loaded_version
        && plugin.version.as_ref() != Some(v)
    {
        rows.note(&t!("Loader reports version {version}", version = v));
    }
    if plugin.root {
        rows.note(t!("This plugin requests root access."));
    }
    if let Err(reason) = runtime {
        rows.note(error_text(reason));
        if is_recoverable_failure(reason) && reconnect_button(rows, qa_id(DETAIL_RECONNECT_FOCUS)) {
            return Some(Navigation::Reconnect);
        }
    }
    if let Some(notice) = detail_unready_notice(plugin, mode) {
        rows.note(&notice);
    }
    None
}

pub(super) mod native_modal {
    use super::{DrawerRows, Navigation, qa_id, reconnect_button_logical_height, services};
    use super::super::decky_picker_contract::{self, FileRules};
    use super::loader::standard::HostSafetyPolicy;
    use egui::Id;
    use i18n::t;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock, mpsc, atomic::{AtomicBool, Ordering}};
    use std::time::{Duration, Instant};
    use tokio::sync::oneshot;
    use ui::icons;

    #[cfg(test)]
    pub(super) const HUB_CTX_KEY: &str = "aurora_decky_modal_hub";
    pub(super) const LIVE_THEME_CTX_KEY: &str = "aurora_decky_live_theme_css";
    pub(super) const LIVE_LOCK_CTX_KEY: &str = "aurora_decky_live_lock_screen";
    pub(super) const LOCK_SCREEN_CTX_KEY: &str = "aurora_lock_screen_active";
    pub(super) const CANCEL_BUTTON_KEY: &str = "decky-modal-cancel";
    const PICKER_PAGE_SIZE: usize = 64;
    const MAX_PICKER_SCAN_ENTRIES: usize = 4096;
    const MAX_REGEX_PATTERN_LEN: usize = 256;
    const MAX_REGEX_STEPS: usize = 4096;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct PickerEntry {
        pub name: String,
        pub path: PathBuf,
        pub is_dir: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct PickerDirectory {
        path: PathBuf,
        proof: decky_picker_contract::ObjectProof,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct PickerScope {
        home: PickerDirectory,
        root: PickerDirectory,
        dir: PickerDirectory,
    }

    #[cfg(target_os = "linux")]
    pub(super) fn object_proof(path: &Path) -> Option<decky_picker_contract::ObjectProof> {
        use std::os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}};
        let before = std::fs::symlink_metadata(path).ok()?;
        if !(before.is_dir() || before.is_file()) || before.file_type().is_symlink() { return None; }
        let file = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        let meta = file.metadata().ok()?;
        if (meta.dev(), meta.ino(), meta.is_dir(), meta.is_file())
            != (before.dev(), before.ino(), before.is_dir(), before.is_file()) { return None; }
        let fd = file.as_raw_fd();
        if std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?.as_path() != path { return None; }
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
        let mount = info.lines().find_map(|line| line.strip_prefix("mnt_id:")
            .and_then(|value| value.trim().parse::<u64>().ok()))?;
        if mount == 0 || meta.ino() == 0 { return None; }
        let file_stamp = meta.is_file().then_some((meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()));
        Some(decky_picker_contract::ObjectProof { mount, device: meta.dev(), inode: meta.ino(),
            directory: meta.is_dir(), file_stamp })
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn object_proof(_path: &Path) -> Option<decky_picker_contract::ObjectProof> {
        // Native Decky is Linux-only. Unknown identity must never authorize.
        None
    }

    fn observe_picker_dir(home: &Path, path: &Path) -> Option<PickerDirectory> {
        let canonical = validate_scoped_dir(home, path)?;
        let proof = object_proof(&canonical)?;
        proof.directory.then_some(PickerDirectory { path: canonical, proof })
    }

    fn observe_picker_root(home: &Path, path: &Path) -> Option<PickerDirectory> {
        let root = observe_picker_dir(home, path)?;
        if root.path != path { return None; }
        if root.path != home {
            // A remaining directory on the parent filesystem is not a
            // removable provider. Compare the opened object's actual mount.
            let table = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
            if decky_picker_contract::mount_point_for(&table, root.proof.mount).as_deref() != Some(path) {
                return None;
            }
        }
        Some(root)
    }

    fn observe_picker_scope(home: &Path, dir: &Path) -> Option<PickerScope> {
        let home = observe_picker_root(home, home)?;
        let dir = observe_picker_dir(&home.path, dir)?;
        let root_path = allowed_root_for(&home.path, &dir.path)?;
        let root = observe_picker_root(&home.path, &root_path)?;
        Some(PickerScope { home, root, dir })
    }
    impl PickerScope {
        fn live(&self) -> bool {
            observe_picker_scope(&self.home.path, &self.dir.path).as_ref() == Some(self)
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ObservedPickerEntry {
        entry: PickerEntry,
        proof: decky_picker_contract::ObjectProof,
    }

    struct PickerSnapshot {
        scope: PickerScope,
        parent: Option<PickerDirectory>,
        roots: Vec<PickerDirectory>,
        entries: Vec<ObservedPickerEntry>,
    }

    #[derive(Clone)]
    enum PickerSelection {
        Folder,
        File(ObservedPickerEntry),
    }

    #[derive(Clone)]
    enum PickerWork {
        Initial,
        Navigate { from: PickerScope, destination: PickerDirectory },
        Check(PickerScope),
        Select { scope: PickerScope, selection: PickerSelection },
    }

    impl PickerWork {
        fn check_only(&self) -> bool { matches!(self, Self::Check(_)) }
    }

    enum PickerReadback {
        Loaded(Box<PickerSnapshot>, bool),
        Roots(Vec<PickerDirectory>),
        Selected { scope: PickerScope, path: PathBuf, at: Instant },
        SelectionRejected(PickerScope),
        Invalid,
    }

    struct PickerJob {
        ticket: u64,
        work: PickerWork,
        req: services::FilePickerRequest,
        cancelled: Arc<AtomicBool>,
        reply: mpsc::SyncSender<(u64, PickerReadback)>,
        ctx: egui::Context,
    }

    fn observed_picker_roots(home: &Path, cancelled: &AtomicBool) -> Vec<PickerDirectory> {
        discover_removable_roots().into_iter()
            .take_while(|_| !cancelled.load(Ordering::Relaxed))
            .filter_map(|root| observe_picker_root(home, &root)).collect()
    }

    fn live_picker_selection(scope: &PickerScope, req: &services::FilePickerRequest,
        selection: &PickerSelection) -> Option<PathBuf>
    {
        if !scope.live() { return None; }
        let (path, expected) = match selection {
            PickerSelection::Folder => {
                let path = validate_picker_folder_selection(&scope.home.path, &scope.dir.path, req)?;
                if path != scope.dir.path { return None; }
                (path, scope.dir.proof)
            }
            PickerSelection::File(observed) => {
                let path = validate_picker_file_selection(&scope.home.path, &scope.dir.path, req, &observed.entry)?;
                (path, observed.proof)
            }
        };
        if object_proof(&path) != Some(expected) || !scope.live() || object_proof(&path) != Some(expected) {
            return None;
        }
        Some(path)
    }

    fn run_picker_job(job: &PickerJob) -> Option<PickerReadback> {
        let cancelled = &job.cancelled;
        if cancelled.load(Ordering::Relaxed) { return None; }
        let mut stale_target = false;
        let scope = match &job.work {
            PickerWork::Initial => {
                let Some(home) = resolve_home_root() else { return Some(PickerReadback::Invalid); };
                let dir = if job.req.start_path.trim().is_empty() { home.as_path() }
                    else { Path::new(&job.req.start_path) };
                observe_picker_scope(&home, dir)
            }
            PickerWork::Navigate { from, destination } => {
                if !from.live() { return Some(PickerReadback::Invalid); }
                let next = observe_picker_scope(&from.home.path, &destination.path)
                    .filter(|scope| scope.home == from.home && scope.dir == *destination);
                if next.is_none() {
                    // Never follow a stale target into its replacement. A
                    // still-current old directory may be refreshed in place.
                    stale_target = true;
                }
                next.or_else(|| from.live().then(|| from.clone()))
            }
            PickerWork::Check(scope) => {
                if !scope.live() { return Some(PickerReadback::Invalid); }
                let roots = observed_picker_roots(&scope.home.path, cancelled);
                return Some(if scope.live() { PickerReadback::Roots(roots) } else { PickerReadback::Invalid });
            }
            PickerWork::Select { scope, selection } => {
                let verified = live_picker_selection(scope, &job.req, selection);
                if cancelled.load(Ordering::Relaxed) { return None; }
                return Some(if let Some(path) = verified {
                    PickerReadback::Selected { scope: scope.clone(), path, at: Instant::now() }
                } else if scope.live() {
                    PickerReadback::SelectionRejected(scope.clone())
                } else { PickerReadback::Invalid });
            }
        };
        let Some(scope) = scope else { return Some(PickerReadback::Invalid); };
        let roots = observed_picker_roots(&scope.home.path, cancelled);
        let parent = scope.dir.path.parent().filter(|p| scope.dir.path != scope.root.path && p.starts_with(&scope.root.path))
            .and_then(|p| observe_picker_dir(&scope.home.path, p));
        let Some(listed) = list_scoped_entries_cancellable(&scope.home.path, &scope.dir.path, &job.req, None,
            || cancelled.load(Ordering::Relaxed)) else { return Some(PickerReadback::Invalid); };
        let entries = listed.into_iter()
            .take_while(|_| !cancelled.load(Ordering::Relaxed))
            .filter_map(|entry| {
                let proof = object_proof(&entry.path)?;
                (proof.directory == entry.is_dir).then_some(ObservedPickerEntry { entry, proof })
            }).collect();
        if cancelled.load(Ordering::Relaxed) { return None; }
        Some(if scope.live() {
            PickerReadback::Loaded(Box::new(PickerSnapshot { scope, parent, roots, entries }), stale_target)
        } else { PickerReadback::Invalid })
    }

    // A process-wide worker and one buffered job bound pending IO even if a
    // filesystem call stalls. No new threads are created per frame or visit.
    fn picker_worker() -> Option<&'static mpsc::SyncSender<PickerJob>> {
        static WORKER: OnceLock<Option<mpsc::SyncSender<PickerJob>>> = OnceLock::new();
        WORKER.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<PickerJob>(1);
            std::thread::Builder::new().name("decky-picker".into()).spawn(move || {
                while let Ok(job) = rx.recv() {
                    if let Some(result) = run_picker_job(&job)
                        && !job.cancelled.load(Ordering::Relaxed)
                    {
                        let _ = job.reply.try_send((job.ticket, result));
                        job.ctx.request_repaint();
                    }
                }
            }).ok()?;
            Some(tx)
        }).as_ref()
    }

    struct PendingPickerLoad {
        check_only: bool,
        cancelled: Arc<AtomicBool>,
        receiver: mpsc::Receiver<(u64, PickerReadback)>,
    }
    impl Drop for PendingPickerLoad {
        fn drop(&mut self) { self.cancelled.store(true, Ordering::Relaxed); }
    }

    pub(super) struct PickerLoad {
        epoch: decky_picker_contract::PickerEpoch,
        wanted: Option<PickerWork>,
        pending: Option<PendingPickerLoad>,
        snapshot: Option<Box<PickerSnapshot>>,
        retry_at: Option<Instant>,
        deadline: Option<Instant>,
        failed: bool,
        stale_target: bool,
        selected: Option<(PathBuf, Instant)>,
    }
    impl Default for PickerLoad {
        fn default() -> Self {
            Self { epoch: Default::default(), wanted: Some(PickerWork::Initial), pending: None,
                snapshot: None, retry_at: None, deadline: Some(Instant::now()+Duration::from_secs(15)),
                failed: false, stale_target: false, selected: None }
        }
    }
    impl PickerLoad {
        fn request(&mut self, work: PickerWork) {
            self.pending = None; // drop retires running/queued work
            self.wanted = Some(work);
            self.failed = false;
            self.stale_target = false;
            self.selected = None;
            self.retry_at = None;
            self.deadline = Some(Instant::now()+Duration::from_secs(15));
        }
        fn invalidate(&mut self) {
            self.pending = None;
            self.wanted = None;
            self.snapshot = None;
            self.retry_at = None;
            self.deadline = None;
            self.failed = true;
            self.stale_target = false;
            self.selected = None;
        }
        fn loading(&self) -> bool {
            self.wanted.as_ref().is_some_and(|w| !w.check_only())
                || self.pending.as_ref().is_some_and(|p| !p.check_only)
        }
        fn take_selected(&mut self, now: Instant) -> Option<PathBuf> {
            let (path, at) = self.selected.take()?;
            // A suspended, obscured or delayed view must not publish an old
            // validation. A fresh explicit selection is required after expiry.
            if now.checked_duration_since(at).is_some_and(|age| age <= Duration::from_millis(500)) {
                Some(path)
            } else {
                self.stale_target = true;
                None
            }
        }
        // Returns actual changed geometry and whether this is a different
        // directory identity (only the latter retires the page index).
        fn poll(&mut self, req: &services::FilePickerRequest, ctx: &egui::Context) -> (bool, bool) {
            let mut changed = false;
            let mut new_dir = false;
            // Logical deadline only: if a kernel read cannot be interrupted,
            // retire its ticket and keep the worker bound; never spawn a replacement.
            if self.deadline.is_some_and(|at| Instant::now() >= at) {
                self.invalidate();
                return (true, false);
            }
            if let Some(pending) = &self.pending {
                match pending.receiver.try_recv() {
                    Ok((ticket, result)) => {
                        self.pending = None;
                        self.deadline = None;
                        if self.epoch.accepts(ticket) {
                            match result {
                                PickerReadback::Loaded(snapshot, stale_target) => {
                                    new_dir = self.snapshot.as_ref().is_none_or(|old| old.scope != snapshot.scope);
                                    changed = self.snapshot.as_ref().is_none_or(|old|
                                        old.scope != snapshot.scope || old.parent != snapshot.parent
                                        || old.roots != snapshot.roots || old.entries != snapshot.entries);
                                    changed |= stale_target || self.stale_target;
                                    self.snapshot = Some(snapshot);
                                    self.failed = false;
                                    self.stale_target = stale_target;
                                    self.retry_at = Some(Instant::now() + Duration::from_secs(2));
                                }
                                PickerReadback::Roots(roots) => {
                                    if let Some(snapshot) = self.snapshot.as_mut() {
                                        changed = snapshot.roots != roots;
                                        snapshot.roots = roots;
                                        self.retry_at = Some(Instant::now() + Duration::from_secs(2));
                                    }
                                }
                                PickerReadback::Selected { scope, path, at } => {
                                    if self.snapshot.as_ref().is_some_and(|snapshot| snapshot.scope == scope) {
                                        self.selected = Some((path, at));
                                        self.retry_at = Some(Instant::now() + Duration::from_secs(2));
                                    } else { self.invalidate(); }
                                    changed = true;
                                }
                                PickerReadback::SelectionRejected(scope) => {
                                    if self.snapshot.as_ref().is_some_and(|snapshot| snapshot.scope == scope) {
                                        let destination = scope.dir.clone();
                                        self.wanted = Some(PickerWork::Navigate { from: scope, destination });
                                        self.deadline = Some(Instant::now()+Duration::from_secs(15));
                                        self.stale_target = true;
                                    } else { self.invalidate(); }
                                    changed = true;
                                }
                                PickerReadback::Invalid => { self.invalidate(); changed = true; }
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => { self.invalidate(); changed = true; }
                    Err(mpsc::TryRecvError::Empty) => (),
                }
            }
            if self.pending.is_none() && self.wanted.is_none()
                && self.retry_at.is_some_and(|at| Instant::now() >= at)
                && let Some(snapshot) = self.snapshot.as_ref()
            {
                self.wanted = Some(PickerWork::Check(snapshot.scope.clone()));
                self.deadline = Some(Instant::now()+Duration::from_secs(15));
            }
            if self.pending.is_none() && let Some(work) = self.wanted.take() {
                let Some(ticket) = self.epoch.next() else { self.invalidate(); return (true, new_dir); };
                let Some(worker) = picker_worker() else { self.invalidate(); return (true, new_dir); };
                let check_only = work.check_only();
                let cancelled = Arc::new(AtomicBool::new(false));
                let (reply, receiver) = mpsc::sync_channel(1);
                let job = PickerJob { ticket, work, req: req.clone(), cancelled: cancelled.clone(), reply, ctx: ctx.clone() };
                match worker.try_send(job) {
                    Ok(()) => self.pending = Some(PendingPickerLoad { check_only, cancelled, receiver }),
                    Err(mpsc::TrySendError::Full(job)) => self.wanted = Some(job.work),
                    Err(mpsc::TrySendError::Disconnected(_)) => { self.invalidate(); changed = true; }
                }
            }
            if self.wanted.is_some() || self.pending.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
            } else if let Some(at) = self.retry_at {
                ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
            }
            (changed, new_dir)
        }
    }

    #[cfg(test)]
    mod picker_visit_tests {
        use super::*;

        fn directory(path: &str, mount: u64, inode: u64) -> PickerDirectory {
            PickerDirectory { path: PathBuf::from(path), proof: decky_picker_contract::ObjectProof {
                mount, device: 8, inode, directory: true, file_stamp: None,
            } }
        }
        fn fixture(mount: u64, inode: u64) -> Box<PickerSnapshot> {
            let home=directory("/fixture/home",1,1);
            let root=directory("/mnt/same",mount,inode);
            let dir=directory("/mnt/same/folder",mount,inode+1);
            Box::new(PickerSnapshot {scope:PickerScope {home,root:root.clone(),dir},
                parent:Some(root.clone()), roots:vec![root], entries:vec![]})
        }
        fn req() -> services::FilePickerRequest {
            services::FilePickerRequest { selection_type:0,start_path:String::new(),
                include_files:true,include_folders:true,valid_file_extensions:vec![],
                file_regex:None,default_hidden:false,allow_all_files:true,max_depth:None }
        }
        fn injected(load:&mut PickerLoad, check:bool)
            -> (u64, Arc<AtomicBool>, mpsc::SyncSender<(u64, PickerReadback)>)
        {
            let ticket=load.epoch.next().unwrap();
            let cancelled=Arc::new(AtomicBool::new(false));
            let (tx,receiver)=mpsc::sync_channel(1);
            load.wanted=None;
            load.deadline=Some(Instant::now()+Duration::from_secs(15));
            load.pending=Some(PendingPickerLoad {check_only:check,cancelled:cancelled.clone(),receiver});
            (ticket,cancelled,tx)
        }
        #[test]
        fn w52_picker_slow_cancelled_visit_and_same_named_provider_readback() {
            let ctx=egui::Context::default();
            let req=req();
            let mut load=PickerLoad::default();
            let (old,old_cancel,old_reply)=injected(&mut load,false);
            assert_eq!(load.poll(&req,&ctx),(false,false));
            assert!(load.loading() && load.snapshot.is_none());
            load.request(PickerWork::Initial);
            assert!(old_cancel.load(Ordering::Relaxed));
            assert!(old_reply.try_send((old,PickerReadback::Loaded(fixture(10,20),false))).is_err());
            let (fresh,_,reply)=injected(&mut load,false);
            assert!(!load.epoch.accepts(old));
            reply.try_send((fresh,PickerReadback::Loaded(fixture(11,20),false))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,true));
            let current=load.snapshot.as_ref().unwrap().scope.clone();
            assert_eq!(current.root.path,PathBuf::from("/mnt/same"));
            assert_eq!(current.root.proof.mount,11);
            let (check,_,reply)=injected(&mut load,true);
            assert!(!load.loading());
            reply.try_send((check,PickerReadback::Roots(vec![directory("/mnt/same",11,20)]))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(false,false));
            assert_eq!(load.snapshot.as_ref().unwrap().scope,current);
            let (check,_,reply)=injected(&mut load,true);
            reply.try_send((check,PickerReadback::Invalid)).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,false));
            assert!(load.failed && load.snapshot.is_none());
            let (late,flag,reply)=injected(&mut load,false);
            load.deadline=Some(Instant::now());
            assert_eq!(load.poll(&req,&ctx),(true,false));
            assert!(flag.load(Ordering::Relaxed));
            assert!(reply.try_send((late,PickerReadback::Loaded(fixture(11,20),false))).is_err());
        }

        #[test]
        fn w52_picker_final_receipt_is_current_scoped_one_shot_and_expires() {
            let ctx=egui::Context::default();
            let mut load=PickerLoad::default();
            let req=req();
            let (ticket,_,reply)=injected(&mut load,false);
            reply.try_send((ticket,PickerReadback::Loaded(fixture(10,20),false))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,true));
            let scope=load.snapshot.as_ref().unwrap().scope.clone();
            let selected=scope.dir.path.join("synthetic");
            let at=Instant::now();
            let (ticket,_,reply)=injected(&mut load,false);
            reply.try_send((ticket,PickerReadback::Selected {scope:scope.clone(),path:selected.clone(),at})).ok().unwrap();
            assert!(load.poll(&req,&ctx).0);
            assert_eq!(load.take_selected(at),Some(selected.clone()));
            assert_eq!(load.take_selected(at),None);
            let (ticket,_,reply)=injected(&mut load,false);
            reply.try_send((ticket,PickerReadback::Selected {scope,path:selected,at})).ok().unwrap();
            assert!(load.poll(&req,&ctx).0);
            assert!(load.take_selected(at+Duration::from_millis(501)).is_none());
            assert!(load.stale_target);
        }

        #[test]
        fn w52_picker_return_parent_or_refresh_does_not_restore_old_directory_generation() {
            let ctx=egui::Context::default();
            let req=req();
            let mut load=PickerLoad::default();
            let (ticket,_,reply)=injected(&mut load,false);
            reply.try_send((ticket,PickerReadback::Loaded(fixture(10,20),false))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,true));
            let old=load.snapshot.as_ref().unwrap().scope.clone();
            let (ticket,_,reply)=injected(&mut load,false);
            let mut parent=fixture(10,20);
            parent.scope.dir=parent.scope.root.clone();
            parent.parent=None;
            reply.try_send((ticket,PickerReadback::Loaded(parent,false))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,true));
            let now=load.snapshot.as_ref().unwrap().scope.clone();
            assert_eq!(now.dir,now.root);
            assert_ne!(old.dir,now.dir);
            let (ticket,_,reply)=injected(&mut load,false);
            let mut refresh=fixture(10,20);
            refresh.scope.dir=refresh.scope.root.clone();
            refresh.parent=None;
            reply.try_send((ticket,PickerReadback::Loaded(refresh,true))).ok().unwrap();
            assert_eq!(load.poll(&req,&ctx),(true,false));
            assert!(load.stale_target);
            assert_eq!(load.snapshot.as_ref().unwrap().scope,now);
        }
    }

    pub(super) enum NativeModalKind {
        FilePicker {
            plugin_name: String,
            req: services::FilePickerRequest,
            picker: PickerLoad,
        },
        CollectionSync {
            plugin_name: String,
            name: String,
            appid_count: usize,
        },
        CollectionRemove {
            plugin_name: String,
            name: String,
            appid_count: usize,
            delete_collection: bool,
        },
        CustomArtwork {
            plugin_name: String,
            appid: u32,
            slot: String,
            clear: bool,
        },
        DeckyBackendCall {
            plugin_name: String,
            route: String,
            args_preview: String,
        },
        PluginInstallPrompt {
            plugin_name: String,
            artifact: String,
            version: String,
            hash: String,
            install_type: super::loader::standard::InstallType,
            origin_matched: bool,
            during_rpc: bool,
            deadline: tokio::time::Instant,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum NativeModalOutcome {
        FilePicked { path: String, realpath: String },
        Confirmed,
        Cancelled,
    }

    struct PendingModal {
        receipt: decky_picker_contract::ModalReceipt,
        kind: NativeModalKind,
        reply: oneshot::Sender<NativeModalOutcome>,
    }

    #[derive(Default)]
    struct HubState {
        pending: Option<PendingModal>,
        receipts: decky_picker_contract::ModalReceiptScope,
        focused_receipt: Option<decky_picker_contract::ModalReceipt>,
        first_frame: Option<u64>,
        status_toast: Option<&'static str>,
        picker_page: usize,
        receipt_pointer: decky_picker_contract::PickerPointer,
        picker_pointer: decky_picker_contract::PickerPointer,
    }
    impl HubState {
        fn reset_presentation(&mut self) {
            self.focused_receipt = None;
            self.first_frame = None;
            self.picker_page = 0;
            self.receipt_pointer = Default::default();
            self.picker_pointer = Default::default();
        }
        fn cancel_pending(&mut self) {
            self.receipts.cancel();
            if let Some(p) = self.pending.take() {
                let _ = p.reply.send(NativeModalOutcome::Cancelled);
            }
            self.reset_presentation();
        }
        fn discard_closed(&mut self) {
            if self.pending.as_ref().is_some_and(|p| p.reply.is_closed()) {
                self.cancel_pending();
            }
        }
        fn settle(&mut self, receipt: decky_picker_contract::ModalReceipt, outcome: NativeModalOutcome) -> bool {
            if !self.pending.as_ref().is_some_and(|p| p.receipt == receipt)
                || !self.receipts.finish(receipt) { return false; }
            let finished = self.pending.take().expect("same modal receipt");
            let _ = finished.reply.send(outcome);
            self.reset_presentation();
            true
        }
    }

    #[derive(Clone, Default)]
    pub(super) struct NativeModalHub {
        inner: Arc<Mutex<HubState>>,
    }

    impl NativeModalHub {
        pub(super) fn request(
            &self,
            view_token: u64,
            kind: NativeModalKind,
        ) -> Option<oneshot::Receiver<NativeModalOutcome>> {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.discard_closed();
            if state.pending.is_some() { return None; }
            let receipt = state.receipts.begin(view_token)?;
            let (tx, rx) = oneshot::channel();
            state.pending = Some(PendingModal { receipt, kind, reply: tx });
            state.reset_presentation();
            Some(rx)
        }

        pub(in crate::bigpicture::quick_access::decky) fn bind_view(&self, view_token: u64) -> bool {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).receipts.bind(view_token)
        }
        /// Only the caller's already-authorized default local allow path uses
        /// this. Claim and settle the same active native view under one lock.
        pub(in crate::bigpicture::quick_access::decky) fn confirm_current_view(
            &self, view_token: u64,
        ) -> Option<oneshot::Receiver<NativeModalOutcome>> {
            let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !state.receipts.permits_view(view_token) { return None; }
            let (tx, rx) = oneshot::channel();
            tx.send(NativeModalOutcome::Confirmed).ok()?;
            Some(rx)
        }
        pub(in crate::bigpicture::quick_access::decky) fn retire_for_view(&self, view_token: u64) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.receipts.retire_view(view_token) {
                state.cancel_pending();
                state.status_toast = None;
            }
        }

        pub(super) fn cancel_for_view(&self, view_token: u64) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.pending.as_ref().is_some_and(|p| p.receipt.view == view_token) {
                state.cancel_pending();
            }
        }

        pub(super) fn cancel_all(&self) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.cancel_pending();
        }

        pub(super) fn cancel_active(&self) { self.cancel_all(); }

        pub(super) fn suspend(&self) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.receipts.suspend();
            state.cancel_pending();
            state.status_toast = None;
        }
        pub(super) fn resume(&self) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.receipts.resume();
        }
        pub(super) fn retire(&self) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.receipts.retire();
            state.cancel_pending();
            state.status_toast = None;
        }

        pub(super) fn active_receipt(&self) -> Option<decky_picker_contract::ModalReceipt> {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.discard_closed();
            state.pending.as_ref().map(|p| p.receipt).filter(|receipt| state.receipts.accepts(*receipt))
        }
        pub(super) fn cancel_receipt(&self, receipt: decky_picker_contract::ModalReceipt) -> bool {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.discard_closed();
            state.settle(receipt, NativeModalOutcome::Cancelled)
        }
        pub(super) fn has_active(&self) -> bool {
            self.active_receipt().is_some()
        }

        pub(super) fn set_status_toast(&self, msg: &'static str) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.receipts.is_live() { state.status_toast = Some(msg); }
        }

        pub(super) fn take_status_toast(&self) -> Option<&'static str> {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.receipts.is_live() { state.status_toast.take() } else { None }
        }

        #[cfg(test)]
        pub(super) fn default_focus_key(&self) -> &'static str {
            CANCEL_BUTTON_KEY
        }

        pub(super) fn show(
            &self,
            rows: &mut DrawerRows<'_>,
            cancel_picker_host_touch: impl FnOnce(),
        ) -> Option<Navigation> {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut *guard;
            state.discard_closed();
            let receipt = state.pending.as_ref()?.receipt;
            if !state.receipts.accepts(receipt) {
                state.cancel_pending();
                return None;
            }
            let is_picker = state.pending.as_ref().is_some_and(|p| matches!(&p.kind, NativeModalKind::FilePicker { .. }));
            if is_picker {
                // Retire WebKit contact before native picker takes over.
                cancel_picker_host_touch();
            }
            let frame = rows.ui.ctx().cumulative_frame_nr();
            let first = state.focused_receipt != Some(receipt);
            let clip = rows.clip.intersect(rows.ui.clip_rect());
            let geometry = [clip.left(), clip.top(), clip.right(), clip.bottom(),
                rows.span.min, rows.span.max, rows.y, rows.s];
            let pointer_ok = rows.ui.input(|i| {
                let primary_event = i.events.iter().any(|event| matches!(event,
                    egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }));
                state.receipt_pointer.allows(frame, geometry, first || !rows.active || i.is_scrolling(),
                    i.pointer.primary_down(), primary_event)
            });
            if !pointer_ok { rows.focus.suppress_drawer_pointer(); }
            if first {
                state.focused_receipt = Some(receipt);
                state.first_frame = Some(frame);
                rows.focus.take_press();
                rows.focus.suppress_drawer_pointer();
                rows.ui.ctx().request_repaint();
                return Some(Navigation::Focus(CANCEL_BUTTON_KEY));
            }
            if state.first_frame == Some(frame) {
                // Same-frame multipass cannot deliver the previous modal's A.
                rows.focus.take_press();
                rows.focus.suppress_drawer_pointer();
                rows.ui.ctx().request_repaint();
                return None;
            }
            let pending = state.pending.as_mut()?;
            let mut resolved: Option<NativeModalOutcome> = None;
            let mut navigate_dir: Option<PickerDirectory> = None;
            let picker_page = &mut state.picker_page;
            let picker_visit = (receipt.view, receipt.serial);
            let picker_pointer = &mut state.picker_pointer;

            match &mut pending.kind {
                NativeModalKind::FilePicker { plugin_name, req, picker } => {
                    rows.heading(t!("Select file or folder"));
                    rows.note(plugin_name);
                    let (changed, new_dir) = picker.poll(req, rows.ui.ctx());
                    if new_dir { *picker_page = 0; }
                    // Publish path and rows from the same readback. Cancel
                    // remains available even during an unresolved worker.
                    if let Some(snapshot) = &picker.snapshot {
                        rows.note(&snapshot.scope.dir.path.display().to_string());
                    }
                    if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                        resolved = Some(NativeModalOutcome::Cancelled);
                    }
                    if changed {
                        // Cancel has priority even on delivery; every other
                        // old confirm or contact is retired before new rows.
                        rows.focus.take_press();
                        rows.focus.suppress_drawer_pointer();
                    }
                    if !rows.active && picker.selected.take().is_some() {
                        picker.stale_target = true;
                    }
                    if resolved.is_none() && rows.active
                        && let Some(canonical) = picker.take_selected(Instant::now())
                    {
                        if let Some(path) = canonical.to_str() {
                            let path = path.to_owned();
                            resolved = Some(NativeModalOutcome::FilePicked { path: path.clone(), realpath: path });
                        } else { picker.invalidate(); }
                    }
                    let clip = rows.clip.intersect(rows.ui.clip_rect());
                    let geometry = [
                        clip.left(), clip.top(), clip.right(), clip.bottom(),
                        rows.span.min, rows.span.max, rows.y, rows.s,
                    ];
                    let frame = rows.ui.ctx().cumulative_frame_nr();
                    let loading = picker.loading();
                    let stable_pointer = rows.ui.input(|i| {
                        let scrolling = changed || loading || !rows.active
                            || i.is_scrolling()
                            || i.smooth_scroll_delta.y != 0.0
                            || i.events.iter().any(|event| matches!(event,
                                egui::Event::MouseWheel { phase: egui::TouchPhase::Move, delta, .. }
                                    if delta.y.is_finite() && delta.y != 0.0
                            ));
                        let primary_event = i.events.iter().any(|event| matches!(event,
                            egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }
                        ));
                        picker_pointer.allows(frame, geometry, scrolling, i.pointer.primary_down(), primary_event)
                    });
                    if !stable_pointer { rows.focus.suppress_drawer_pointer(); }
                    let may_act = resolved.is_none() && !changed && !loading && rows.active;
                    let mut selection = None;

                    if loading { rows.note(t!("Loading…")); }
                    if picker.stale_target { rows.note(t!("Unavailable")); }
                    if picker.failed {
                        rows.note(t!("Unavailable"));
                        if modal_row_button(rows, qa_id("decky-picker-retry").with(picker_visit),
                            icons::REFRESH, t!("Retry"), "", false) && may_act
                        {
                            // Explicit fresh visit; never silently adopt the
                            // replacement at the same pathname.
                            picker.request(PickerWork::Initial);
                            *picker_page = 0;
                            rows.ui.ctx().request_repaint();
                        }
                    }
                    if let Some(snapshot) = &picker.snapshot {
                        let scope = &snapshot.scope;
                        let home_root = &scope.home.path;
                        let current_dir = &scope.dir.path;
                        if let Some(parent) = &snapshot.parent
                            && modal_row_button(rows, qa_id("decky-picker-up").with((picker_visit,
                                current_dir.as_path(), parent.path.as_path(), parent.proof)),
                                icons::ARROW_LEFT, "..", "", false)
                            && may_act
                        {
                            navigate_dir = Some(parent.clone());
                        }
                        if decky_picker_contract::accepts_folder(req.selection_type)
                            && modal_row_button(rows,
                                qa_id("decky-picker-select-dir").with((picker_visit, current_dir.as_path(), scope.dir.proof)),
                                icons::CHECK, t!("Select this folder"),
                                current_dir.file_name().and_then(|n| n.to_str()).unwrap_or("~"), false)
                            && may_act && navigate_dir.is_none()
                        {
                            // A separate current-ticket worker action repeats
                            // all existing path/permission/object validation.
                            selection = Some(PickerSelection::Folder);
                        }
                        let can_move = may_act && resolved.is_none() && selection.is_none();
                        if !snapshot.roots.is_empty() || current_dir != home_root {
                            if current_dir != home_root
                                && modal_row_button(rows,
                                    qa_id("decky-picker-root-home").with((picker_visit, home_root.as_path(), scope.home.proof)),
                                    icons::FOLDER, t!("Home folder"), "~", false)
                                && can_move && navigate_dir.is_none()
                            {
                                navigate_dir = Some(scope.home.clone());
                            }
                            for root in &snapshot.roots {
                                if current_dir != &root.path
                                    && modal_row_button(rows,
                                        qa_id("decky-picker-root-media").with((picker_visit, root.path.as_path(), root.proof)),
                                        icons::FOLDER, root.path.file_name().and_then(|n| n.to_str()).unwrap_or("media"),
                                        &root.path.display().to_string(), false)
                                    && can_move && navigate_dir.is_none()
                                {
                                    navigate_dir = Some(root.clone());
                                }
                            }
                        }
                        let total_entries = snapshot.entries.len();
                        let total_pages = total_entries.div_ceil(PICKER_PAGE_SIZE).max(1);
                        *picker_page = (*picker_page).min(total_pages.saturating_sub(1));
                        let start_idx = *picker_page * PICKER_PAGE_SIZE;
                        let end_idx = (start_idx + PICKER_PAGE_SIZE).min(total_entries);
                        let page_id = (picker_visit, current_dir.as_path(), scope.dir.proof, *picker_page);
                        let mut next_page = None;
                        if total_pages > 1 {
                            rows.note(&format!("{} / {} ({total_entries})", *picker_page + 1, total_pages));
                            if *picker_page > 0 && modal_row_button(rows,
                                qa_id("decky-picker-prev").with(page_id), icons::ARROW_LEFT,
                                t!("Previous page"), "", false)
                                && can_move && navigate_dir.is_none()
                            { next_page = Some(picker_page.saturating_sub(1)); }
                            if *picker_page + 1 < total_pages && modal_row_button(rows,
                                qa_id("decky-picker-next").with(page_id), icons::ARROW_RIGHT,
                                t!("Next page"), "", false)
                                && can_move && navigate_dir.is_none() && next_page.is_none()
                            { next_page = Some(*picker_page + 1); }
                        }
                        for observed in &snapshot.entries[start_idx..end_idx] {
                            let entry = &observed.entry;
                            let icon = if entry.is_dir { icons::FOLDER } else { icons::NOTE };
                            let id = qa_id("decky-picker-entry").with((picker_visit, current_dir.as_path(),
                                scope.dir.proof, entry.path.as_path(), observed.proof));
                            if modal_row_button(rows, id, icon, &entry.name, "", false)
                                && can_move && resolved.is_none() && navigate_dir.is_none()
                                && next_page.is_none() && selection.is_none()
                            {
                                if entry.is_dir {
                                    navigate_dir = Some(PickerDirectory { path: entry.path.clone(), proof: observed.proof });
                                } else {
                                    selection = Some(PickerSelection::File(observed.clone()));
                                }
                            }
                        }
                        if let Some(page) = next_page {
                            *picker_page = page;
                            rows.ui.ctx().request_repaint();
                        }
                        let from = scope.clone();
                        if let Some(selection) = selection {
                            picker.request(PickerWork::Select { scope: from, selection });
                            rows.ui.ctx().request_repaint();
                        } else if let Some(destination) = navigate_dir.take() {
                            // Revalidate in the same bounded worker; old
                            // directory rows stay display-only during load.
                            picker.request(PickerWork::Navigate { from, destination });
                            rows.ui.ctx().request_repaint();
                        }
                    }
                }
                // These legacy requests do not carry a stable shelf ID or enough
                // account/member evidence. Never confirm them on the basis of
                // a display name/count, even if there is no active native view.
                NativeModalKind::CollectionSync { plugin_name, .. }
                    | NativeModalKind::CollectionRemove { plugin_name, .. }
                    if super::services::tech::is_plugin(plugin_name) =>
                {
                    rows.note(t!("Use the native collection review for local test shelves"));
                    resolved = Some(NativeModalOutcome::Cancelled);
                }
                NativeModalKind::CollectionSync {
                    plugin_name,
                    name,
                    appid_count,
                } => {
                    super::with_review_heading(rows, t!("Allow plugin to sync collections to Aurora local shelves?"), |rows| {
                        rows.note(plugin_name);
                        rows.note(t!(
                            "Syncs to Aurora local shelves only (never modifies Steam VDF)."
                        ));
                        rows.note(&format!("{name} ({appid_count})"));
                        if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                            resolved = Some(NativeModalOutcome::Cancelled);
                        }
                        if modal_row_button(
                            rows,
                            qa_id("decky-modal-confirm-sync").with(receipt),
                            icons::CHECK,
                            t!("Allow local sync"),
                            "",
                            false,
                        ) {
                            resolved = Some(NativeModalOutcome::Confirmed);
                        }
                    });
                }
                NativeModalKind::CollectionRemove {
                    plugin_name,
                    name,
                    appid_count,
                    delete_collection,
                } => {
                    super::with_review_heading(rows, if *delete_collection {
                        t!("Allow plugin to delete Aurora local collection?")
                    } else {
                        t!("Allow plugin to remove games from Aurora local collection?")
                    }, |rows| {
                        rows.note(plugin_name);
                        rows.note(t!(
                            "Updates Aurora local shelves only (never modifies Steam VDF)."
                        ));
                        if *delete_collection {
                            rows.note(name);
                        } else {
                            rows.note(&format!("{name} (-{appid_count})"));
                        }
                        if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                            resolved = Some(NativeModalOutcome::Cancelled);
                        }
                        if modal_row_button(
                            rows,
                            qa_id("decky-modal-confirm-collection-remove").with(receipt),
                            icons::CHECK,
                            if *delete_collection {
                                t!("Delete local collection")
                            } else {
                                t!("Remove from local shelf")
                            },
                            "",
                            false,
                        ) {
                            resolved = Some(NativeModalOutcome::Confirmed);
                        }
                    });
                }
                NativeModalKind::CustomArtwork {
                    plugin_name,
                    appid,
                    slot,
                    clear,
                } => {
                    super::with_review_heading(rows, if *clear {
                        t!("Allow plugin to clear Aurora custom artwork?")
                    } else {
                        t!("Allow plugin to save Aurora custom artwork?")
                    }, |rows| {
                        rows.note(plugin_name);
                        rows.note(t!(
                            "Saves strictly to Aurora local custom artwork (never modifies Steam VDF or Steam grid)."
                        ));
                        rows.note(&format!("App {appid} · {slot}"));
                        if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                            resolved = Some(NativeModalOutcome::Cancelled);
                        }
                        if modal_row_button(
                            rows,
                            qa_id("decky-modal-confirm-artwork").with(receipt),
                            icons::CHECK,
                            if *clear {
                                t!("Clear custom artwork")
                            } else {
                                t!("Save custom artwork")
                            },
                            "",
                            false,
                        ) {
                            resolved = Some(NativeModalOutcome::Confirmed);
                        }
                    });
                }
                NativeModalKind::DeckyBackendCall {
                    plugin_name,
                    route,
                    args_preview,
                } => {
                    super::with_review_heading(rows, t!("Allow plugin to invoke Decky Loader management action?"), |rows| {
                        rows.note(plugin_name);
                        rows.note(route);
                        if !args_preview.is_empty() {
                            rows.note(args_preview);
                        }
                        if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                            resolved = Some(NativeModalOutcome::Cancelled);
                        }
                        if modal_row_button(
                            rows,
                            qa_id("decky-modal-confirm-backend").with(receipt),
                            icons::CHECK,
                            t!("Allow once"),
                            "",
                            false,
                        ) {
                            resolved = Some(NativeModalOutcome::Confirmed);
                        }
                    });
                }
                NativeModalKind::PluginInstallPrompt {
                    plugin_name,
                    artifact,
                    version,
                    hash,
                    install_type,
                    origin_matched,
                    during_rpc,
                    deadline,
                } => {
                    if tokio::time::Instant::now() >= *deadline {
                        resolved = Some(NativeModalOutcome::Cancelled);
                    } else {
                        use super::loader::standard::InstallType;
                        let (heading, confirm_label) = match install_type {
                            InstallType::Install => (t!("Confirm Decky plugin install?"), t!("Install")),
                            InstallType::Reinstall => (t!("Confirm Decky plugin reinstall?"), t!("Reinstall")),
                            InstallType::Update => (t!("Confirm Decky plugin update?"), t!("Update")),
                        };
                        super::with_review_heading(rows, heading, |rows| {
                            if !plugin_name.is_empty() && plugin_name != artifact {
                                rows.note(plugin_name);
                            }
                            rows.note(&format!("{artifact} · {version}"));
                            if !hash.is_empty() {
                                let short: String = hash.chars().take(16).collect();
                                rows.note(&format!("SHA {short}"));
                            }
                            if !*origin_matched && !*during_rpc {
                                rows.note(t!("Unmatched origin: confirm only if you just started this install."));
                            }
                            if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                                resolved = Some(NativeModalOutcome::Cancelled);
                            }
                            if modal_row_button(
                                rows,
                                qa_id("decky-modal-confirm-install").with(receipt),
                                icons::CHECK,
                                confirm_label,
                                "",
                                false,
                            ) {
                                resolved = Some(NativeModalOutcome::Confirmed);
                            }
                        });
                    }
                }
            }

            if let Some(outcome) = resolved
                && (rows.active || outcome == NativeModalOutcome::Cancelled)
                && state.settle(receipt, outcome)
            {
                rows.ui.ctx().request_repaint();
            }
            None
        }
    }

    #[cfg(test)]
    #[test]
    fn w52_cancelled_picker_receipt_cannot_deliver_into_a_new_request() {
        let hub = NativeModalHub::default();
        let kind = || NativeModalKind::DeckyBackendCall {
            plugin_name: "fixture".into(), route: "fixture".into(), args_preview: String::new(),
        };
        assert!(hub.bind_view(17));
        let mut old = hub.request(17, kind()).unwrap();
        let old_receipt = hub.active_receipt().unwrap();
        assert!(hub.cancel_receipt(old_receipt));
        assert_eq!(old.try_recv().ok(), Some(NativeModalOutcome::Cancelled));
        let mut fresh = hub.request(17, kind()).unwrap();
        assert!(!hub.cancel_receipt(old_receipt)); // stale B between admission and cancel
        assert!(fresh.try_recv().is_err());
        let mut state = hub.inner.lock().unwrap();
        let current = state.pending.as_ref().unwrap().receipt;
        assert_ne!(old_receipt, current);
        let stale = NativeModalOutcome::FilePicked { path: "synthetic".into(), realpath: "synthetic".into() };
        assert!(!state.settle(old_receipt, stale));
        assert!(fresh.try_recv().is_err());
        assert!(state.settle(current, NativeModalOutcome::Confirmed));
        assert!(!state.settle(current, NativeModalOutcome::Confirmed));
        assert_eq!(fresh.try_recv().ok(), Some(NativeModalOutcome::Confirmed));
        drop(state);
        let mut local = hub.confirm_current_view(17).unwrap();
        assert_eq!(local.try_recv().ok(), Some(NativeModalOutcome::Confirmed));
        hub.retire_for_view(17);
        assert!(hub.confirm_current_view(17).is_none());
    }

    fn modal_row_button(
        rows: &mut DrawerRows<'_>,
        id: Id,
        icon: &str,
        label: &str,
        value: &str,
        danger: bool,
    ) -> bool {
        let r = rows.next_rect(reconnect_button_logical_height(rows.s));
        let hit = rows.tile(id, r);
        let color = if danger { rows.theme.danger } else { rows.theme.text };
        rows.button_text(r, icon, label, value, color);
        hit.activated
    }

    pub(super) fn resolve_home_root() -> Option<PathBuf> {
        let raw = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))?;
        std::fs::canonicalize(PathBuf::from(raw)).ok()
    }

    fn path_has_prefix_segment(normalized_lower: &str, prefix: &str) -> bool {
        normalized_lower == prefix
            || normalized_lower
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    pub(super) fn is_blocked_picker_path(path: &Path) -> bool {
        let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if HostSafetyPolicy::is_forbidden_write_path(&normalized) {
            return true;
        }
        path_has_prefix_segment(&normalized, "/run/vela-npu/power")
            || path_has_prefix_segment(&normalized, "/proc")
            || path_has_prefix_segment(&normalized, "/sys")
            || path_has_prefix_segment(&normalized, "/dev")
            || path_has_prefix_segment(&normalized, "/etc")
            || normalized.contains("/run/vela-npu/power")
            || normalized.contains("/.local/share/steam/config")
            || normalized.ends_with("/.local/share/steam/config")
            || normalized.contains("/.steam/steam/config")
            || normalized.ends_with("/.steam/steam/config")
            || normalized.ends_with(".vdf")
    }

    /// Returns the verified removable mount root (`/run/media/<user>/<mount>` or `/mnt/<mount>`)
    /// containing `canonical`, if any.
    pub(super) fn removable_mount_root(canonical: &Path) -> Option<PathBuf> {
        let normalized = canonical.to_string_lossy().replace('\\', "/");
        if let Some(rest) = normalized.strip_prefix("/run/media/") {
            let mut parts = rest.split('/').filter(|p| !p.is_empty());
            let user = parts.next()?;
            let mount = parts.next()?;
            let root = PathBuf::from(format!("/run/media/{user}/{mount}"));
            return Some(root);
        }
        if let Some(rest) = normalized.strip_prefix("/mnt/") {
            let mount = rest.split('/').find(|p| !p.is_empty())?;
            let root = PathBuf::from(format!("/mnt/{mount}"));
            return Some(root);
        }
        None
    }

    pub(super) const QA_P09B_ZIP_ROOT_PATH: &str = "/tmp/agy-qa-p09b";

    /// Validates an isolated QA-only local ZIP staging directory (strictly a
    /// real non-symlink directory owned by the current effective UID with no
    /// world-write bit).
    pub(super) fn validate_qa_p09b_zip_root(candidate: &Path) -> Option<PathBuf> {
        let raw = candidate.to_string_lossy();
        if raw.is_empty() || raw.chars().any(char::is_control) || raw.contains("..") {
            return None;
        }
        if is_blocked_picker_path(candidate) {
            return None;
        }
        let meta = std::fs::symlink_metadata(candidate).ok()?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let euid = unsafe { libc::geteuid() };
            if meta.uid() != euid || (meta.mode() & 0o002) != 0 {
                return None;
            }
        }
        let canonical = std::fs::canonicalize(candidate).ok()?;
        if is_blocked_picker_path(&canonical) {
            return None;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let Ok(dir) = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&canonical)
            else {
                return None;
            };
            let euid = unsafe { libc::geteuid() };
            if !dir
                .metadata()
                .is_ok_and(|m| m.is_dir() && m.uid() == euid && (m.mode() & 0o002) == 0)
            {
                return None;
            }
        }
        Some(canonical)
    }

    /// Returns the strictly-gated QA-only local ZIP staging root
    /// (`/tmp/agy-qa-p09b`) when `AURORA_QA_STATE_FILE` is active and the
    /// directory passes non-symlink + current-user ownership + non-world-writable
    /// checks. Always `None` in normal user sessions.
    pub(super) fn qa_p09b_zip_root() -> Option<PathBuf> {
        if crate::bigpicture::qa_state::qa_state_target().is_none() {
            return None;
        }
        validate_qa_p09b_zip_root(Path::new(QA_P09B_ZIP_ROOT_PATH))
    }

    fn allowed_root_for_with(
        home_root: &Path,
        canonical: &Path,
        extra_root: Option<&Path>,
    ) -> Option<PathBuf> {
        if canonical.starts_with(home_root) {
            return Some(home_root.to_path_buf());
        }
        if let Some(qa_root) = extra_root
            && !is_blocked_picker_path(qa_root)
            && canonical.starts_with(qa_root)
        {
            return Some(qa_root.to_path_buf());
        }
        removable_mount_root(canonical).filter(|root| !is_blocked_picker_path(root))
    }

    fn allowed_root_for(home_root: &Path, canonical: &Path) -> Option<PathBuf> {
        allowed_root_for_with(home_root, canonical, None)
    }

    pub(super) fn discover_removable_roots() -> Vec<PathBuf> {
        let mut roots = Vec::new();
        let mut push_if_valid = |p: PathBuf| {
            if is_blocked_picker_path(&p) {
                return;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&p)
                && !meta.file_type().is_symlink()
                && meta.is_dir()
                && let Ok(canon) = std::fs::canonicalize(&p)
                && !is_blocked_picker_path(&canon)
                && removable_mount_root(&canon).is_some()
                && !roots.contains(&canon)
            {
                roots.push(canon);
            }
        };

        if let Ok(user) = std::env::var("USER") {
            let user_trimmed = user.trim();
            if !user_trimmed.is_empty() && !user_trimmed.contains(['/', '\\', '\0']) {
                let media_user = PathBuf::from("/run/media").join(user_trimmed);
                if let Ok(entries) = std::fs::read_dir(&media_user) {
                    for entry in entries.flatten().take(32) {
                        push_if_valid(entry.path());
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir("/mnt") {
            for entry in entries.flatten().take(32) {
                push_if_valid(entry.path());
            }
        }
        roots.sort();
        roots
    }

    fn verify_nofollow_components(root: &Path, candidate: &Path) -> bool {
        let Ok(rel) = candidate.strip_prefix(root) else {
            return false;
        };
        let mut cursor = root.to_path_buf();
        for comp in rel.components() {
            cursor.push(comp);
            let Ok(meta) = std::fs::symlink_metadata(&cursor) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return false;
            }
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Never wait on a FIFO if an entry changes after its metadata
            // was observed. Keep the existing read permission/nofollow gate.
            let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(candidate)
            else {
                return false;
            };
            if !file.metadata().is_ok_and(|meta| meta.is_file() || meta.is_dir()) {
                return false;
            }
        }
        true
    }

    pub(super) fn validate_scoped_path_with_extra_root(
        home_root: &Path,
        candidate: &Path,
        extra_root: Option<&Path>,
    ) -> Option<PathBuf> {
        let raw = candidate.to_string_lossy();
        if raw.is_empty() || raw.chars().any(char::is_control) || raw.contains("..") {
            return None;
        }
        if is_blocked_picker_path(candidate) {
            return None;
        }
        let meta = std::fs::symlink_metadata(candidate).ok()?;
        if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
            return None;
        }
        let canonical = std::fs::canonicalize(candidate).ok()?;
        if is_blocked_picker_path(&canonical) {
            return None;
        }
        let root = allowed_root_for_with(home_root, &canonical, extra_root)?;
        if !verify_nofollow_components(&root, &canonical) {
            return None;
        }
        Some(canonical)
    }

    pub(super) fn validate_scoped_path(home_root: &Path, candidate: &Path) -> Option<PathBuf> {
        validate_scoped_path_with_extra_root(home_root, candidate, None)
    }

    pub(super) fn validate_scoped_dir_with_extra_root(
        home_root: &Path,
        candidate: &Path,
        extra_root: Option<&Path>,
    ) -> Option<PathBuf> {
        let canonical = validate_scoped_path_with_extra_root(home_root, candidate, extra_root)?;
        canonical.is_dir().then_some(canonical)
    }

    pub(super) fn validate_scoped_dir(home_root: &Path, candidate: &Path) -> Option<PathBuf> {
        validate_scoped_dir_with_extra_root(home_root, candidate, None)
    }

    #[derive(Clone, Debug)]
    enum RxNode {
        Seq(Vec<RxNode>),
        Alt(Vec<RxNode>),
        Lit(char),
        Any,
        Class { negated: bool, ranges: Vec<(char, char)> },
        Repeat { inner: Box<RxNode>, min: usize, max: Option<usize> },
    }

    fn is_glob_pattern(pat: &str) -> bool {
        let has_glob_meta = pat.contains('*') || pat.contains('?');
        let has_regex_meta = pat.contains("\\.")
            || pat.starts_with('^')
            || pat.ends_with('$')
            || pat.contains('(')
            || pat.contains('|')
            || pat.contains(".*")
            || pat.contains(".+");
        has_glob_meta && !has_regex_meta
    }

    fn glob_to_regex(pat: &str) -> String {
        let mut out = String::with_capacity(pat.len() + 8);
        out.push('^');
        let mut chars = pat.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' => out.push_str(".*"),
                '?' => out.push('.'),
                '{' => {
                    let mut group = String::new();
                    let mut closed = false;
                    for gc in chars.by_ref() {
                        if gc == '}' {
                            closed = true;
                            break;
                        }
                        group.push(gc);
                    }
                    if closed && !group.is_empty() {
                        out.push('(');
                        for (i, part) in group.split(',').enumerate() {
                            if i > 0 {
                                out.push('|');
                            }
                            for pc in part.chars() {
                                if matches!(pc, '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '|' | '\\') {
                                    out.push('\\');
                                }
                                out.push(pc);
                            }
                        }
                        out.push(')');
                    } else {
                        out.push_str("\\{");
                        out.push_str(&group);
                    }
                }
                '.' | '+' | '^' | '$' | '(' | ')' | '[' | ']' | '|' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        out.push('$');
        out
    }

    struct RxParser<'a> {
        chars: Vec<char>,
        pos: usize,
        _marker: std::marker::PhantomData<&'a ()>,
    }

    impl<'a> RxParser<'a> {
        fn new(s: &'a str) -> Self {
            Self {
                chars: s.chars().collect(),
                pos: 0,
                _marker: std::marker::PhantomData,
            }
        }
        fn peek(&self) -> Option<char> {
            self.chars.get(self.pos).copied()
        }
        fn next(&mut self) -> Option<char> {
            let c = self.peek()?;
            self.pos += 1;
            Some(c)
        }
        fn parse_alt(&mut self, depth: usize) -> Option<RxNode> {
            if depth > 8 {
                return None;
            }
            let mut branches = vec![self.parse_seq(depth)?];
            while self.peek() == Some('|') {
                self.next();
                if branches.len() >= 32 {
                    return None;
                }
                branches.push(self.parse_seq(depth)?);
            }
            if branches.len() == 1 {
                Some(branches.pop().unwrap())
            } else {
                Some(RxNode::Alt(branches))
            }
        }
        fn parse_seq(&mut self, depth: usize) -> Option<RxNode> {
            let mut items = Vec::new();
            while let Some(c) = self.peek() {
                if c == ')' || c == '|' {
                    break;
                }
                let atom = self.parse_atom(depth)?;
                let node = match self.peek() {
                    Some('?') => {
                        self.next();
                        RxNode::Repeat { inner: Box::new(atom), min: 0, max: Some(1) }
                    }
                    Some('*') => {
                        self.next();
                        RxNode::Repeat { inner: Box::new(atom), min: 0, max: None }
                    }
                    Some('+') => {
                        self.next();
                        RxNode::Repeat { inner: Box::new(atom), min: 1, max: None }
                    }
                    _ => atom,
                };
                items.push(node);
            }
            Some(RxNode::Seq(items))
        }
        fn parse_atom(&mut self, depth: usize) -> Option<RxNode> {
            match self.next()? {
                '(' => {
                    // Support optional non-capturing `(?:...)` or `(?i)` inline prefix.
                    if self.peek() == Some('?') {
                        self.next();
                        if matches!(self.peek(), Some(':') | Some('i')) {
                            self.next();
                            if self.peek() == Some(')') {
                                self.next();
                                return Some(RxNode::Seq(Vec::new()));
                            }
                            if self.peek() == Some(':') {
                                self.next();
                            }
                        }
                    }
                    let inner = self.parse_alt(depth + 1)?;
                    if self.next() != Some(')') {
                        return None;
                    }
                    Some(inner)
                }
                '[' => {
                    let negated = if self.peek() == Some('^') {
                        self.next();
                        true
                    } else {
                        false
                    };
                    let mut ranges = Vec::new();
                    while let Some(c) = self.next() {
                        if c == ']' && !ranges.is_empty() {
                            return Some(RxNode::Class { negated, ranges });
                        }
                        let start = if c == '\\' { self.next()? } else { c };
                        if self.peek() == Some('-') {
                            self.next();
                            if self.peek() == Some(']') {
                                ranges.push((start, start));
                                ranges.push(('-', '-'));
                            } else {
                                let end = match self.next()? {
                                    '\\' => self.next()?,
                                    other => other,
                                };
                                ranges.push((start, end));
                            }
                        } else {
                            ranges.push((start, start));
                        }
                    }
                    None
                }
                '\\' => {
                    let esc = self.next()?;
                    match esc {
                        'd' => Some(RxNode::Class { negated: false, ranges: vec![('0', '9')] }),
                        'w' => Some(RxNode::Class {
                            negated: false,
                            ranges: vec![('a', 'z'), ('0', '9'), ('_', '_')],
                        }),
                        's' => Some(RxNode::Class {
                            negated: false,
                            ranges: vec![(' ', ' '), ('\t', '\t')],
                        }),
                        other => Some(RxNode::Lit(other)),
                    }
                }
                '.' => Some(RxNode::Any),
                other => Some(RxNode::Lit(other)),
            }
        }
    }

    fn rx_match_at(
        node: &RxNode,
        text: &[char],
        pos: usize,
        steps: &mut usize,
        out: &mut Vec<usize>,
    ) {
        if *steps >= MAX_REGEX_STEPS {
            return;
        }
        *steps += 1;
        match node {
            RxNode::Lit(expected) => {
                if text.get(pos) == Some(expected) {
                    out.push(pos + 1);
                }
            }
            RxNode::Any => {
                if pos < text.len() {
                    out.push(pos + 1);
                }
            }
            RxNode::Class { negated, ranges } => {
                if let Some(&ch) = text.get(pos) {
                    let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                    if hit != *negated {
                        out.push(pos + 1);
                    }
                }
            }
            RxNode::Seq(items) => {
                let mut current = vec![pos];
                for item in items {
                    let mut next = Vec::new();
                    for p in current {
                        rx_match_at(item, text, p, steps, &mut next);
                        if *steps >= MAX_REGEX_STEPS {
                            return;
                        }
                    }
                    next.sort_unstable();
                    next.dedup();
                    if next.is_empty() {
                        return;
                    }
                    current = next;
                }
                out.extend(current);
            }
            RxNode::Alt(branches) => {
                for branch in branches {
                    rx_match_at(branch, text, pos, steps, out);
                    if *steps >= MAX_REGEX_STEPS {
                        return;
                    }
                }
            }
            RxNode::Repeat { inner, min, max } => {
                let mut frontier = vec![pos];
                let mut count = 0usize;
                let mut collected = Vec::new();
                if *min == 0 {
                    collected.push(pos);
                }
                while max.is_none_or(|m| count < m) && !frontier.is_empty() && *steps < MAX_REGEX_STEPS {
                    let mut next = Vec::new();
                    for p in frontier {
                        rx_match_at(inner, text, p, steps, &mut next);
                    }
                    next.sort_unstable();
                    next.dedup();
                    // Guard against zero-width infinite loop.
                    next.retain(|&p| p > pos || count == 0);
                    count += 1;
                    if count >= *min {
                        collected.extend(&next);
                    }
                    if next.is_empty() {
                        break;
                    }
                    frontier = next;
                }
                collected.sort_unstable();
                collected.dedup();
                out.extend(collected);
            }
        }
    }

    pub(super) fn matches_simple_pattern(name: &str, pattern: &str) -> bool {
        let trimmed = pattern.trim();
        if trimmed.is_empty() || trimmed == ".*" || trimmed == "*" {
            return true;
        }
        if trimmed.len() > MAX_REGEX_PATTERN_LEN {
            return false;
        }
        let lower_name = name.to_ascii_lowercase();
        let lower_pat = trimmed.to_ascii_lowercase();
        let normalized_pat = if is_glob_pattern(&lower_pat) {
            glob_to_regex(&lower_pat)
        } else {
            lower_pat
        };
        let pat_no_ci = normalized_pat.strip_prefix("(?i)").unwrap_or(&normalized_pat);
        let anchor_start = pat_no_ci.starts_with('^');
        let pat_body = pat_no_ci.strip_prefix('^').unwrap_or(pat_no_ci);
        let anchor_end = pat_body.ends_with('$') && !pat_body.ends_with("\\$");
        let pat_body = if anchor_end {
            pat_body.strip_suffix('$').unwrap_or(pat_body)
        } else {
            pat_body
        };

        let mut parser = RxParser::new(pat_body);
        if let Some(ast) = parser.parse_alt(0)
            && parser.pos == parser.chars.len()
        {
            let chars: Vec<char> = lower_name.chars().collect();
            let mut steps = 0usize;
            let start_positions: Vec<usize> = if anchor_start {
                vec![0]
            } else {
                (0..=chars.len()).collect()
            };
            for start in start_positions {
                let mut ends = Vec::new();
                rx_match_at(&ast, &chars, start, &mut steps, &mut ends);
                if anchor_end {
                    if ends.contains(&chars.len()) {
                        return true;
                    }
                } else if !ends.is_empty() {
                    return true;
                }
                if steps >= MAX_REGEX_STEPS {
                    break;
                }
            }
            return false;
        }

        // Fallback: literal substring match for malformed patterns.
        let clean = pat_body.replace("\\.", ".");
        lower_name.contains(&clean)
    }

    // Both the initial listing and the final selection use the same constraints.
    // Never return a directory from a file request, or a special filesystem node.
    fn picker_file_rules(req: &services::FilePickerRequest) -> FileRules<'_> {
        FileRules {
            selection_type: req.selection_type,
            include_files: req.include_files,
            default_hidden: req.default_hidden,
            allow_all_files: req.allow_all_files,
            extensions: &req.valid_file_extensions,
        }
    }

    fn picker_regex_matches(req: &services::FilePickerRequest, name: &str) -> bool {
        req.file_regex.as_deref().is_none_or(|pat| matches_simple_pattern(name, pat))
    }

    fn picker_file_matches(req: &services::FilePickerRequest, name: &str, path: &Path) -> bool {
        picker_file_rules(req).matches(name, path, || picker_regex_matches(req, name))
    }

    pub(super) fn validate_picker_folder_selection(
        home_root: &Path,
        current_dir: &Path,
        req: &services::FilePickerRequest,
    ) -> Option<PathBuf> {
        let canonical = validate_scoped_dir(home_root, current_dir)?;
        decky_picker_contract::folder_matches(req.selection_type, &canonical).then_some(canonical)
    }

    pub(super) fn validate_picker_file_selection(
        home_root: &Path,
        current_dir: &Path,
        req: &services::FilePickerRequest,
        entry: &PickerEntry,
    ) -> Option<PathBuf> {
        if entry.is_dir {
            return None;
        }
        let dir = validate_scoped_dir(home_root, current_dir)?;
        let canonical = validate_scoped_path(home_root, &entry.path)?;
        picker_file_rules(req).selected(
            &dir, &entry.name, &entry.path, entry.is_dir, &canonical,
            || picker_regex_matches(req, &entry.name),
        ).then_some(canonical)
    }

    pub(super) fn list_scoped_entries_with_extra_root(
        home_root: &Path, dir: &Path, req: &services::FilePickerRequest, extra_root: Option<&Path>,
    ) -> Vec<PickerEntry> {
        list_scoped_entries_cancellable(home_root, dir, req, extra_root, || false).unwrap_or_default()
    }

    fn list_scoped_entries_cancellable(
        home_root: &Path, dir: &Path, req: &services::FilePickerRequest, extra_root: Option<&Path>,
        cancelled: impl Fn() -> bool,
    ) -> Option<Vec<PickerEntry>> {
        if cancelled() { return None; }
        let read_dir = std::fs::read_dir(dir).ok()?;
        let mut entries = Vec::new();
        for item in read_dir.take(MAX_PICKER_SCAN_ENTRIES) {
            if cancelled() { break; }
            let Ok(item) = item else { continue; };
            let Ok(ft) = item.file_type() else {
                continue;
            };
            // A FIFO/socket/device is not a source file, even if named *.apk.
            if ft.is_symlink() || !(ft.is_file() || ft.is_dir()) {
                continue;
            }
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if name.is_empty() || name.chars().any(char::is_control) {
                continue;
            }
            if !req.default_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            if is_blocked_picker_path(&path) {
                continue;
            }
            let Some(canonical) = validate_scoped_path_with_extra_root(home_root, &path, extra_root) else {
                continue;
            };
            if canonical.to_str().is_none() {
                continue;
            }
            if ft.is_dir() {
                if (req.include_folders || req.include_files || req.selection_type == 1)
                    && std::fs::symlink_metadata(&canonical).is_ok_and(|meta| meta.is_dir())
                {
                    entries.push(PickerEntry {
                        name,
                        path: canonical,
                        is_dir: true,
                    });
                }
            } else if picker_file_matches(req, &name, &canonical) {
                entries.push(PickerEntry {
                    name,
                    path: canonical,
                    is_dir: false,
                });
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        (!cancelled()).then_some(entries)
    }

    pub(super) fn list_scoped_entries(
        home_root: &Path,
        dir: &Path,
        req: &services::FilePickerRequest,
    ) -> Vec<PickerEntry> {
        list_scoped_entries_with_extra_root(home_root, dir, req, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p08_min_games_cycles_fixed_and_candidate_breakpoints() {
        let mut current = 0;
        for expected in [1, 2, 5, 10, 25, 50, 2771, 3901, 0] {
            current = next_p08_min_games(current, [3900, 2770, 2770, 0]);
            assert_eq!(current, expected);
        }
    }

    #[test]
    fn p08_min_games_respects_manual_values_and_range_bounds() {
        assert_eq!(next_p08_min_games(3000, [3900, 2770]), 3901);
        assert_eq!(next_p08_min_games(4095, [4095]), 4096);
        assert_eq!(next_p08_min_games(4095, [4096]), 0);
        assert_eq!(next_p08_min_games(4096, [4095]), 0);
        assert_eq!(next_p08_min_games(50, [usize::MAX, 4096]), 0);
        let mut current = 0;
        for expected in [1, 2, 5, 10, 25, 50, 0] {
            current = next_p08_min_games(current, []);
            assert_eq!(current, expected);
        }
    }

    #[test]
    fn p08_min_games_filters_preview_without_selection_or_import() {
        use collection_preview::{CandidateInput, ManualPreview, PreviewError, PreviewFilter};

        let inputs = [
            CandidateInput { name: "Small".into(), category: None, appids: (1..=51).collect() },
            CandidateInput { name: "Large".into(), category: None, appids: (1..=53).collect() },
        ];
        let visible = (1..=53).collect();
        let mut preview = ManualPreview::new(41, Some(41), "Tech Collections", &visible, &[], &inputs)
            .expect("authorized in-memory preview");
        preview.set_filter(PreviewFilter { min_games: 50, ..Default::default() });

        for (expected_min, expected_visible) in [(50, 2), (52, 1), (54, 0), (0, 2)] {
            assert_eq!(preview.filter().min_games, expected_min);
            assert_eq!(preview.filtered_candidates().len(), expected_visible);
            let summary = preview.summary();
            assert_eq!(summary.visible_candidates, expected_visible);
            assert_eq!(summary.eligible_candidates, 2);
            assert_eq!(preview.candidates().len(), 2);
            assert_eq!(preview.selected_count(), 0);
            assert_eq!(preview.clone().commit_plan(41, &[]), Err(PreviewError::NothingSelected));

            let mut filter = preview.filter().clone();
            filter.min_games = next_p08_min_games(
                filter.min_games,
                preview.candidates().iter().map(|candidate| candidate.appids.len()),
            );
            preview.set_filter(filter);
        }
    }

    #[test]
    fn p08_multi_category_and_hidden_duplicates_threshold_sweep_preserves_footer() {
        use collection_preview::{
            CandidateInput, ExistingCollection, ManualPreview, PreviewError, PreviewFilter,
        };

        let visible = (1..=150).collect();
        let existing = [ExistingCollection {
            name: "Deck Verified".into(),
            appids: (1..=60).collect(),
        }];
        let inputs = [
            CandidateInput {
                name: "Deck Verified".into(),
                category: Some("Steam Deck".into()),
                appids: (1..=60).collect(),
            },
            CandidateInput {
                name: "Deck Playable".into(),
                category: Some("Steam Deck".into()),
                appids: (1..=120).collect(),
            },
            CandidateInput {
                name: "DX12".into(),
                category: Some("Graphics API".into()),
                appids: (1..=70).collect(),
            },
            CandidateInput {
                name: "Hidden Empty".into(),
                category: Some("Graphics API".into()),
                appids: vec![9999],
            },
        ];
        let mut preview = ManualPreview::new(
            41,
            Some(41),
            "Tech Collections",
            &visible,
            &existing,
            &inputs,
        )
        .expect("authorized multi-category preview");

        // Category filter "Graphics API" sweeps only DX12 (70 -> 71 -> 0), skipping Steam Deck's 61/121.
        preview.set_filter(PreviewFilter {
            category: Some("graphics  api".into()),
            min_games: 50,
            ..Default::default()
        });
        crate::builtin::with_language(i18n::Lang::English, || {
            for (expected_min, expected_visible) in [(50, 1), (71, 0), (0, 1)] {
                assert_eq!(preview.filter().min_games, expected_min);
                assert_eq!(preview.filtered_candidates().len(), expected_visible);
                let summary = preview.summary();
                assert_eq!(summary.visible_candidates, expected_visible);
                assert_eq!(summary.eligible_candidates, 2);
                assert_eq!(summary.duplicate_candidates, 1);
                assert_eq!(
                    summary.skipped_empty + summary.skipped_invalid + summary.skipped_duplicate_candidates,
                    1
                );
                assert_eq!(
                    TechPanel::preview_summary_lines(&preview),
                    [
                        format!("Showing {expected_visible}/3; selected 0 (0 games)"),
                        "Ignoring current filters: eligible 2; existing 1; skipped 1".to_owned(),
                    ]
                );
                assert_eq!(preview.clone().commit_plan(41, &[]), Err(PreviewError::NothingSelected));

                let mut filter = preview.filter().clone();
                filter.min_games = next_p08_min_games(
                    filter.min_games,
                    preview.min_games_candidate_counts_for(&filter),
                );
                preview.set_filter(filter);
            }

            // Select DX12 (70 games) and verify the footer preserves selection while Steam Deck + hide_duplicates sweeps.
            let dx12_id = preview
                .candidates()
                .iter()
                .find(|c| c.name == "DX12")
                .expect("DX12 candidate")
                .id
                .clone();
            assert!(preview.set_selected(&dx12_id, true));

            // Steam Deck + hide_duplicates skips the hidden duplicate Deck Verified's 61 breakpoint.
            preview.set_filter(PreviewFilter {
                category: Some("Steam Deck".into()),
                min_games: 50,
                hide_duplicates: true,
                query: String::new(),
            });
            for (expected_min, expected_visible, expected_hidden_dups) in
                [(50, 1, 1), (121, 0, 0), (0, 1, 1)]
            {
                assert_eq!(preview.filter().min_games, expected_min);
                assert_eq!(preview.filtered_candidates().len(), expected_visible);
                assert_eq!(preview.hidden_duplicate_count(), expected_hidden_dups);
                let summary = preview.summary();
                assert_eq!(summary.visible_candidates, expected_visible);
                assert_eq!(summary.eligible_candidates, 2);
                assert_eq!(summary.duplicate_candidates, 1);
                assert_eq!(summary.selected_candidates, 1);
                assert_eq!(summary.selected_unique_apps, 70);
                assert_eq!(
                    TechPanel::preview_summary_lines(&preview),
                    [
                        format!("Showing {expected_visible}/3; selected 1 (70 games)"),
                        "Ignoring current filters: eligible 2; existing 1; skipped 1".to_owned(),
                    ]
                );

                let mut filter = preview.filter().clone();
                filter.min_games = next_p08_min_games(
                    filter.min_games,
                    preview.min_games_candidate_counts_for(&filter),
                );
                preview.set_filter(filter);
            }
        });
    }

    #[test]
    fn m26h_p08_same_name_refresh_retires_real_drawer_a_and_old_pointer_release() {
        use collection_preview::{CandidateInput, ManualPreview, PreviewFilter, ReviewInput};
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0,420.0));
        let theme = ui::Theme::default();
        let visible = [101,202].into_iter().collect();
        let make = |appid| ManualPreview::new(7,Some(7),"Tech Collections",&visible,&[],
            &[CandidateInput { name:"Synthetic candidate".into(), category:Some("Demo".into()), appids:vec![appid] }]).unwrap();
        let mut preview = make(101);
        let stable = preview.candidates()[0].id.clone();
        let mut input = ReviewInput::default();
        let mut focus = Focus::default();
        let mut clock = 0.0;
        let mut draw = |preview:&mut ManualPreview, input:&mut ReviewInput, focus:&mut Focus,
                        replace:bool, press:bool, events:Vec<Event>| {
            clock += 0.1;
            let mut once = true;
            let mut output = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(clock),events,
                ..Default::default()}, |ui| {
                if !std::mem::take(&mut once) { return; }
                focus.begin_drawer(ui,None,press, |_| false,false);
                let mut rows = DrawerRows {ui,theme:&theme,focus,clip:screen,span:screen.x_range(),
                    y:8.0,s:1.0,active:true,place:Place::Page,open_style:true};
                if replace { TechPanel::replace_review_input(input,&mut rows); }
                // Worst case: the focus controller already redirected the old
                // logical opener to the replacement with the same stable name.
                rows.focus.current = Some(TechPanel::candidate_row_id(42,input.generation(),&stable));
                TechPanel::paint_candidate_choices(&mut rows,preview,input,42);
            });
            textures.finish(&mut output);
        };
        draw(&mut preview,&mut input,&mut focus,true,false,vec![]);
        draw(&mut preview,&mut input,&mut focus,false,false,vec![]);
        draw(&mut preview,&mut input,&mut focus,false,false,vec![]);
        let old = TechPanel::candidate_row_id(42,input.generation(),&stable);
        let pos = ctx.read_response(old).expect("old live candidate").interact_rect.center();
        let button = |pressed| Event::PointerButton {pos,pressed,button:PointerButton::Primary,modifiers:Modifiers::NONE};
        draw(&mut preview,&mut input,&mut focus,false,false,vec![Event::PointerMoved(pos),button(true)]);
        assert_eq!(preview.selected_count(),0);

        let filter = PreviewFilter { category:Some("Demo".into()), ..Default::default() };
        preview.cancel();
        let mut replacement = make(202);
        replacement.set_filter(filter.clone());
        assert_eq!(replacement.candidates()[0].id,stable);
        draw(&mut replacement,&mut input,&mut focus,true,true,vec![]); // stale A + held touch
        let new = TechPanel::candidate_row_id(42,input.generation(),&stable);
        assert_ne!(new,old);
        assert_eq!(replacement.selected_count(),0);
        draw(&mut replacement,&mut input,&mut focus,false,true,vec![button(false)]); // retired release
        assert_eq!(replacement.selected_count(),0);
        draw(&mut replacement,&mut input,&mut focus,false,false,vec![]);
        draw(&mut replacement,&mut input,&mut focus,false,false,vec![Event::PointerMoved(pos),button(true)]);
        draw(&mut replacement,&mut input,&mut focus,false,false,vec![button(false)]);
        assert_eq!(replacement.selected_count(),1);
        assert_eq!(replacement.candidates()[0].appids,std::collections::BTreeSet::from([202]));
        assert_eq!(replacement.filter(),&filter);
        draw(&mut replacement,&mut input,&mut focus,false,true,vec![]); // fresh A still toggles
        assert_eq!(replacement.selected_count(),0);
        assert!(preview.is_cancelled()); // no old-preview restoration
    }

    #[test]
    fn w26b_default_focus_distinguishes_host_detail_and_nonrecoverable() {
        assert_eq!(plugin_subpage_focus(true, Some(HOST_RECONNECT_FOCUS), None), "decky-host-reconnect");
        assert_eq!(plugin_subpage_focus(false, None, Some(Failure::Interrupted)), "decky-detail-reconnect");
        assert_eq!(plugin_subpage_focus(false, None, Some(Failure::Session)), "decky-back");
        // A healthy host never steals focus for a stale detail error.
        assert_eq!(plugin_subpage_focus(true, None, Some(Failure::Busy)), "decky-back");
    }

    fn receipt_editor_fixture() -> TechPanel {
        let mut info = serde_json::json!({});
        let source = services::tech::Source::disclosed(42, 42, "Tech Collections", "test", &mut info).unwrap();
        let view = info["auroraNativeReview"].as_str().unwrap().parse::<u64>().unwrap();
        let mut panel = TechPanel::new(source, view);
        panel.open = true;
        panel.editing = Some(69);
        panel.rename = "Initial".to_owned();
        panel.receipts.issued.insert(69, collection_preview::ExistingCollection {
            name: panel.rename.clone(),
            appids: [570].into_iter().collect(),
        });
        panel
    }

    fn receipt_key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn p08_receipt_fields_share_real_pad_enter_and_pointer_activation() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, Key, Modifiers, PointerButton};
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 420.0));
        for wanted in [ReceiptField::Name, ReceiptField::AppId] {
            for input in 0..3 {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut panel = receipt_editor_fixture();
                let mut focus = Focus::default();
                let theme = ui::Theme::default();
                let mut time = 1.0;
                let mut draw = |panel: &mut TechPanel, focus: &mut Focus, dir, press, events| {
                    time += 0.1;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() }, |ui| {
                        let keyboard = crate::bigpicture::input::keyboard(ui.ctx(), false);
                        focus.begin_drawer(ui, dir, press || keyboard.contains(&Press::A), |_| false, false);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus, clip: screen, span: screen.x_range(), y: 8.0,
                            s: 1.0, active: true, place: Place::Page, open_style: true,
                        };
                        panel.receipt_fields(&mut rows, 69);
                    });
                    textures.finish(&mut out);
                };
                draw(&mut panel, &mut focus, None, false, vec![]);
                if input == 2 {
                    let click = ctx.read_response(wanted.id()).unwrap().interact_rect.center();
                    let button = |pressed| Event::PointerButton {
                        pos: click, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                    };
                    draw(&mut panel, &mut focus, None, false, vec![Event::PointerMoved(click)]);
                    draw(&mut panel, &mut focus, None, false, vec![button(true)]);
                    assert!(panel.text_edit.is_none());
                    draw(&mut panel, &mut focus, None, false, vec![button(false)]);
                } else {
                    focus.current = Some(ReceiptField::Name.id());
                    if wanted == ReceiptField::AppId {
                        draw(&mut panel, &mut focus, Some(Dir::Down), false, vec![]);
                    }
                    assert_eq!(focus.current, Some(wanted.id()));
                    if input == 0 {
                        draw(&mut panel, &mut focus, None, true, vec![]);
                    } else {
                        draw(&mut panel, &mut focus, None, false, vec![receipt_key(Key::Enter, Modifiers::NONE)]);
                    }
                }
                let edit = panel.text_edit.as_ref().unwrap();
                assert_eq!(edit.target.field, wanted);
                assert_eq!(edit.target.receipt, 69);
                assert_eq!(edit.target.view, panel.view_token);
                assert_eq!(panel.receipts.issued[&69].name, "Initial");
                assert_eq!(panel.receipts.issued[&69].appids, std::collections::BTreeSet::from([570]));
            }
        }
    }

    #[test]
    fn w15_receipt_platform_commit_owns_physical_frame_once_and_excludes_numeric_fields() {
        use egui::{Event, ImeEvent};
        let same = || vec![
            Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: Some(0..2) }), Event::Text("你".into()),
            Event::Ime(ImeEvent::Commit("你".into())),
        ];
        let (edits, pending, claim) = receipt_physical_frame(same(), true, true);
        assert!(!pending && claim);
        assert!(matches!(edits.as_slice(), [Event::Paste(units)] if units == "你"));
        let (edits, pending, claim) = receipt_physical_frame(same(), false, false);
        assert!(edits.is_empty() && !pending && claim);
        assert!(receipt_physical_frame(Vec::new(), true, true).2,
            "wait across a platform preedit frame instead of treating RT as Done");
    }

    #[test]
    fn m4_receipt_struct_preedit_tracks_empty_and_protected_owner_without_committing() {
        use egui::{Event, ImeEvent};
        let pre = |text: &str, active_range_chars| Event::Ime(ImeEvent::Preedit {
            text: text.into(), active_range_chars,
        });
        let (edits, active, claim) = receipt_physical_frame(
            vec![pre("ni", Some(0..2)), Event::Text("noise".into())], true, false);
        assert!(edits.is_empty() && active && claim);
        let (edits, active, claim) = receipt_physical_frame(
            vec![pre("", None), Event::Ime(ImeEvent::Disabled)], true, active);
        assert!(edits.is_empty() && !active && claim);
        let (edits, active, claim) = receipt_physical_frame(
            vec![pre("123", Some(0..3)), Event::Text("123".into()), Event::Ime(ImeEvent::Commit("123".into()))],
            false, false);
        assert!(edits.is_empty() && !active && claim);
    }

    #[test]
    fn p08_receipt_physical_events_do_not_reach_qam_or_a_new_text_owner() {
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut panel = receipt_editor_fixture();
        let target = ReceiptTextTarget { owner: 42, view: panel.view_token, receipt: 69, field: ReceiptField::Name };
        let mut edit = ReceiptTextEdit::new(target, panel.rename.clone(), 0);
        let ctrl_a = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let key = |k| receipt_key(k, Modifiers::NONE);
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![
                receipt_key(Key::A, ctrl_a),
                key(Key::Q), Event::Text("q".into()), key(Key::E), Event::Text("e".into()),
                key(Key::ArrowLeft), key(Key::Enter), key(Key::Tab), key(Key::F2),
            ],
            ..Default::default()
        }, |ui| {
            capture_receipt_text_keys(ui.ctx(), Some(&mut edit));
            assert_eq!(crate::bigpicture::input::keyboard(ui.ctx(), false), [Press::QuickAccess]);
            // The higher-priority Host arbitration happens between capture and this draft edit.
            assert_eq!(edit.value, "Initial");
            edit.physical(ui.ctx());
            assert_eq!(edit.value, "qe");
            assert_eq!(edit.keyboard.caret, 1);
            assert!(edit.physical_events.is_empty());
        });
        textures.finish(&mut out);
        assert_eq!(panel.rename, "Initial");
        panel.text_edit = Some(edit);
        assert_eq!(panel.finish_text(42, true), Some(ReceiptField::Name.id()));
        assert_eq!(panel.rename, "qe");
        assert_eq!(panel.receipts.issued[&69].name, "Initial");

        let mut edit = ReceiptTextEdit::new(target, "No write".into(), 0);
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![key(Key::Escape), Event::Text("stale".into())], ..Default::default()
        }, |ui| {
            capture_receipt_text_keys(ui.ctx(), Some(&mut edit));
            edit.press(Press::A); // a separately dispatched suffix edge
            assert_eq!(edit.frame(ui, ui.max_rect(), 1.0, &ui::Theme::default(), 2.0), Some(false));
            assert!(crate::bigpicture::input::keyboard(ui.ctx(), false).is_empty());
        });
        textures.finish(&mut out);
        panel.text_edit = Some(edit);
        assert_eq!(panel.finish_text(42, false), Some(ReceiptField::Name.id()));
        assert_eq!(panel.rename, "qe");
        assert_eq!(panel.receipts.issued[&69].name, "Initial");
    }

    #[test]
    fn p08_receipt_text_scope_loses_draft_on_view_account_lock_or_grant_change() {
        for case in 0..5 {
            let mut tech = receipt_editor_fixture();
            let target = ReceiptTextTarget { owner: 42, view: tech.view_token, receipt: 69, field: ReceiptField::AppId };
            tech.text_edit = Some(ReceiptTextEdit::new(target, "440".into(), 0));
            let mut owner = 42;
            match case {
                0 => tech.view_token += 1,
                1 => owner += 1,
                2 => tech.source.revoke(),
                3 => tech.editing = Some(70),
                _ => tech.delete_confirm = Some(69),
            }
            assert_eq!(tech.finish_text(owner, true), None);
            assert_eq!(tech.member, "");
            assert_eq!(tech.receipts.issued[&69].appids, std::collections::BTreeSet::from([570]));
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut panel = Panel::default();
        let mut tech = receipt_editor_fixture();
        let target = ReceiptTextTarget { owner: 42, view: tech.view_token, receipt: 69, field: ReceiptField::Name };
        tech.text_edit = Some(ReceiptTextEdit::new(target, "Reject".into(), 0));
        panel.tech_review = Some(tech);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            // The shared call sites pass no owner on seat/window blur or a
            // higher-priority sheet. Still consume the old frame.
            assert!(panel.capture_receipt_text(ui.ctx(), None, false));
            assert!(!panel.has_receipt_text());
            assert_eq!(panel.tech_review.as_ref().unwrap().rename, "Initial");
            assert!(!panel.capture_receipt_text(ui.ctx(), None, false));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn p08_non_receipt_input_is_left_for_existing_host_and_qam_mapping() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut panel = Panel::default();
        let mut out = ctx.run_ui(egui::RawInput {
            events: [egui::Key::Q, egui::Key::E].into_iter()
                .map(|k| receipt_key(k, egui::Modifiers::NONE)).collect(),
            ..Default::default()
        }, |ui| {
            assert!(!panel.capture_receipt_text(ui.ctx(), Some(42), false));
            assert_eq!(crate::bigpicture::input::keyboard(ui.ctx(), false), [Press::Lb, Press::Rb]);
        });
        textures.finish(&mut out);
    }

    const W21_LOADER_LABEL: &str = "Decky Loader v3.3.1";
    const W21_COUNT_LABEL: &str = "255 visible · 128 loaded";

    fn w21_picker_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        focus: &mut super::super::super::focus::Focus,
        steam_picker: bool,
        events: Vec<egui::Event>,
    ) -> (egui::Rect, bool, Vec<egui::epaint::TextShape>) {
        use super::super::super::focus::Place;
        let size = vec2(212.0, 420.0);
        let clip = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let theme = ui::Theme::default();
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |_| false, true);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus, clip, span: clip.x_range(), y: 4.0,
                s: 1.25, active: true, place: Place::Page, open_style: true,
            };
            picker_loader_label(&mut rows, steam_picker, W21_LOADER_LABEL);
            let activated = picker_refresh(&mut rows, steam_picker, W21_COUNT_LABEL);
            let hit = ctx.read_response(qa_id("decky-refresh")).expect("existing Refresh response");
            result = Some((hit.interact_rect, activated));
        });
        textures.finish(&mut out);
        let (hit, activated) = result.expect("picker was painted");
        let labels = out.shapes.into_iter().filter_map(|clip| match clip.shape {
            egui::Shape::Text(text) => Some(text),
            _ => None,
        }).collect();
        (hit, activated, labels)
    }

    #[test]
    fn vela_probe_guide_is_scoped_to_matching_native_review_without_a_grant() {
        let mut p = loaded_plugin("Vela");
        p.version = Some("0.25.1".into());
        p.loaded_version = p.version.clone();
        p.api_version = Some(1);
        p.root = false;
        assert!(vela_0251_review_identity(&p));
        assert!(vela_review_guide(true).is_none());
        with_vela_review_scope(vela_0251_review_identity(&p), || {
            let guide = vela_review_guide(true).unwrap();
            assert!(guide.contains("npu_update_status [false]") && guide.contains("check_npu_update [3600]"));
            assert!(vela_review_guide(false).is_none());
            with_vela_review_scope(false, || assert!(vela_review_guide(true).is_none()));
            assert!(vela_review_guide(true).is_some());
        });
        assert!(vela_review_guide(true).is_none());
        p.root = true;
        assert!(!vela_0251_review_identity(&p));
        p.root = false;
        p.loaded_version = Some("0.25.2".into());
        assert!(!vela_0251_review_identity(&p));

        use loader::standard::{Access, HostSafetyPolicy as Safety};
        for (method, args) in [("npu_update_status", vec![serde_json::json!(false)]),
            ("check_npu_update", vec![serde_json::json!(3600)])] {
            assert!(!Safety::reserved_npu_method(method));
            assert!(!Safety::has_forbidden_npu_path_arg(&args));
            assert_eq!(Safety::base_access("Vela", method, &args), Access::Confirm);
            assert_eq!(Safety::session_access("Vela", method, &args, true), Access::Confirm);
        }
        // Native hardware classification is authoritative. This guide cannot
        // change generic routing or mint any one-time/session/persistent grant.
        assert!(Safety::reserved_npu_method("set_npu_power_mode"));
        assert_eq!(Safety::base_access("Vela", "set_npu_power_mode", &[]), Access::Denied);
        // A benign probe name carrying the protected power path is denied too.
        assert_eq!(
            Safety::base_access("Vela", "npu_update_status", &[serde_json::json!("/run/vela-npu/power/mode")]),
            Access::Denied
        );
    }

    #[test]
    fn wave10_review_geometry_preserves_scroll_extent_and_header_clearance() {
        for scale in [0.85, 1.0, 1.25, 1.5] {
            for scroll in [0.0, 14.0, 160.0, 1200.0] {
                let chrome_bottom = 52.0 * scale;
                let origin = chrome_bottom + 16.0 * scale - scroll;
                let mut header_bottom = 0.0;
                let (clip_top, body_y) = review_flow(origin, chrome_bottom, scale, |top| {
                    assert!(top > chrome_bottom);
                    header_bottom = top + 34.0 * scale;
                    header_bottom + 10.0 * scale
                });
                assert!(clip_top > header_bottom);
                assert!((body_y - origin - 44.0 * scale).abs() < 0.001);
            }
        }
    }

    fn wave10_test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(16.0), w::font_semibold(20.0), w::font_bold(24.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn wave10_steam_review_clip_stays_below_pinned_heading_during_scroll() {
        use super::super::super::focus::{Focus, Place};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        for (width, scale, scroll) in [(380.0, 1.0, 0.0), (320.0, 1.25, 96.0), (480.0, 1.5, 245.0)] {
            let ctx = wave10_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 46.0 * scale), vec2(width, 410.0));
            let mut focus = Focus::default();
            let theme = ui::Theme::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let origin = viewport.top() + 6.0 * scale - scroll;
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: viewport,
                    span: viewport.x_range(), y: origin, s: scale, active: true, place: Place::Page, open_style: true };
                with_review_heading(&mut rows, "Fixture heading", |body| {
                    let title_top = origin.max(viewport.top() + 4.0 * scale);
                    assert!(body.ui.clip_rect().top() > title_top + 34.0 * scale);
                    assert_eq!(body.ui.clip_rect(), body.clip);
                    body.note("Fixture body");
                });
            });
            textures.finish(&mut out);
            let mut pinned = None;
            let mut body_top = None;
            for shape in out.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    if text.galley.text() == "Fixture heading" {
                        pinned = Some((text.pos.y, text.pos.y + text.galley.size().y));
                    } else if text.galley.text() == "Fixture body" {
                        body_top = Some(shape.clip_rect.top());
                    }
                }
            }
            let (top, bottom) = pinned.expect("heading painted");
            assert!(top > viewport.top(), "heading overlaps drawer chrome");
            assert!(body_top.expect("body painted") > bottom);
        }
    }

    #[test]
    fn w52_m27a_steam_picker_measures_complete_long_cjk_name_and_hit() {
        use super::super::super::focus::{Focus, Place};
        let name = "合成插件名称长中文文字示例第二段安全测试可达性";
        let plugin = loaded_plugin(name);
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(230.0, 600.0));
            let theme = ui::Theme::default();
            let mut heights = Vec::new();
            for selected in [false, true] {
                let mut focus = Focus::default();
                if selected { focus.current = Some(plugin_id(&plugin)); }
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, true);
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus,
                        clip: screen, span: screen.x_range(), y: 0.0, s: scale,
                        active: true, place: Place::Page, open_style: true };
                    assert!(!plugin_row(&mut rows, &plugin, true, &mut RowMetrics::default()));
                });
                textures.finish(&mut out);
                let hit = ctx.read_response(plugin_id(&plugin)).unwrap().interact_rect;
                heights.push(hit.height());
                let label = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == name => Some(t),
                    _ => None,
                }).expect("full real manifest text");
                assert!(!label.galley.elided && label.galley.rows.len() > 1);
                assert!(hit.expand(0.01).contains_rect(label.galley.rect.translate(label.pos.to_vec2())));
                assert!(screen.contains_rect(hit));
            }
            assert!((heights[0] - heights[1]).abs() < 0.01);
        }
    }

    #[test]
    fn wave10_steam_picker_preserves_full_clash_name_and_version_at_normal_widths() {
        use super::super::super::focus::{Focus, Place};
        let name = "Decky Clash ARM64";
        let version = "1.0.4-motion862.research";
        let mut plugin = loaded_plugin(name);
        plugin.version = Some(version.into());
        for (width, scale) in [(360.0, 1.0), (420.0, 1.25), (300.0, 1.2)] {
            let ctx = wave10_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let size = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 360.0));
            let mut focus = Focus::default();
            let theme = ui::Theme::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(size), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: size,
                    span: size.x_range(), y: 0.0, s: scale, active: true, place: Place::Page, open_style: true };
                assert!(!plugin_row(&mut rows, &plugin, true, &mut RowMetrics::default()));
            });
            textures.finish(&mut out);
            // G2 (RE-2): Steam root picker renders compact single-row 46px flat rows
            // with full unelided plugin name and no version/status clutter.
            let hit = ctx.read_response(plugin_id(&plugin)).expect("steam plugin row").interact_rect;
            assert!(
                (hit.height() - (STEAM_PLUGIN_ROW_HEIGHT * scale).max(paint::MIN_HIT_TARGET_PX)).abs() < 0.5,
                "expected 46px compact Steam plugin row at scale={scale}, got {}",
                hit.height()
            );
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == name && !t.galley.elided)));
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == version || t.galley.text() == t!("Loaded"))));

            // AuroraDefault retains full 70px two-line row with both name and version.
            let mut out_aurora = ctx.run_ui(egui::RawInput { screen_rect: Some(size), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: size,
                    span: size.x_range(), y: 0.0, s: scale, active: true, place: Place::Page, open_style: true };
                assert!(!plugin_row(&mut rows, &plugin, false, &mut RowMetrics::default()));
            });
            textures.finish(&mut out_aurora);
            assert!(out_aurora.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == name)));
            assert!(out_aurora.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == version)));
        }
    }

    #[test]
    fn w21_steam_picker_has_full_wrapping_count_and_secondary_loader_identity() {
        use super::super::super::focus::Focus;
        for steam_picker in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let (hit, activated, labels) = w21_picker_frame(&ctx, &mut textures, &mut Focus::default(), steam_picker, vec![]);
            assert!(!activated);
            let loader = labels.iter().find(|text| text.galley.text() == W21_LOADER_LABEL)
                .expect("loader version remains visible");
            let count = labels.iter().find(|text| text.galley.text() == W21_COUNT_LABEL)
                .expect("actual count string is painted");
            let size = loader.galley.job.sections[0].format.font_id.size;
            if steam_picker {
                assert_eq!(size, 17.5 * 1.25);
                assert!(!loader.galley.elided && !count.galley.elided);
                assert!(count.pos.y + count.galley.size().y <= hit.top());
            } else {
                assert_eq!(size, 24.0 * 1.25);
                assert!(count.pos.y >= hit.top() && count.pos.y < hit.bottom());
            }
        }
    }

    #[test]
    fn w21_decky_readouts_preserve_the_actual_refresh_click_and_minimum_target() {
        use super::super::super::focus::Focus;
        for steam_picker in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let (hit, activated, _) = w21_picker_frame(&ctx, &mut textures, &mut focus, steam_picker, vec![]);
            assert!(!activated && hit.height() >= 44.0);
            let pos = hit.center();
            let click = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            w21_picker_frame(&ctx, &mut textures, &mut focus, steam_picker, vec![egui::Event::PointerMoved(pos)]);
            assert!(!w21_picker_frame(&ctx, &mut textures, &mut focus, steam_picker, vec![click(true)]).1);
            assert!(w21_picker_frame(&ctx, &mut textures, &mut focus, steam_picker, vec![click(false)]).1);
        }
    }

    #[test]
    fn only_matching_enabled_modules_can_open() {
        let strict = grants::ConsentMode::from_setting(Some(std::ffi::OsStr::new("1")));
        let mut p = Plugin {
            name: "Any new name".into(),
            version: Some("1".into()),
            loaded_version: Some("1".into()),
            status: Status::Loaded,
            root: false,
            api_version: Some(1),
        };
        assert!(ready_for(&p, strict));
        for state in [Status::Unknown, Status::Disabled, Status::Missing] {
            p.status = state;
            assert!(!ready_for(&p, strict));
        }
        p.status = Status::Loaded;
        p.api_version = None;
        assert!(!ready_for(&p, strict));
        p.api_version = Some(0);
        assert!(ready_for(&p, strict));
        p.api_version = Some(2);
        assert!(ready_for(&p, strict));
        p.api_version = Some(3);
        assert!(!ready_for(&p, strict));
        p.api_version = Some(1);
        p.loaded_version = Some("2".into());
        assert!(!ready_for(&p, strict));
        p.loaded_version = None;
        p.version = None;
        assert!(!ready_for(&p, strict));

        // Odin3 NPU Power stays strictly pinned to audited API 1 / version 0.1.1.
        let mut npu = Plugin {
            name: "Odin3 NPU Power".into(),
            version: Some("0.1.1".into()),
            loaded_version: Some("0.1.1".into()),
            status: Status::Loaded,
            root: true,
            api_version: Some(1),
        };
        assert!(ready_for(&npu, strict));
        npu.api_version = Some(2);
        assert!(!ready_for(&npu, strict));
        npu.api_version = Some(1);
        npu.version = Some("0.1.2".into());
        npu.loaded_version = Some("0.1.2".into());
        assert!(!ready_for(&npu, strict));
    }

    #[test]
    fn wave52_default_unknown_npu_version_is_ready_but_strict_keeps_pin() {
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(std::ffi::OsStr::new("1")));
        for (version, api) in [("0.1.2", 1), ("9.9.9", 2)] {
            let npu = Plugin {
                name: "Odin3 NPU Power".into(),
                version: Some(version.into()),
                loaded_version: Some(version.into()),
                status: Status::Loaded,
                root: true,
                api_version: Some(api),
            };
            assert!(ready_for(&npu, default), "default accepts {version} API {api}");
            assert!(!ready_for(&npu, strict), "strict keeps the API 1 / 0.1.1 pin");
        }
        // Shape and loaded-inventory checks still fail closed even in default mode.
        let mut unavailable = Plugin {
            name: "Odin3 NPU Power".into(),
            version: Some("9.9.9".into()),
            loaded_version: Some("9.9.9".into()),
            status: Status::Disabled,
            root: true,
            api_version: Some(1),
        };
        assert!(!ready_for(&unavailable, default));
        unavailable.status = Status::Loaded;
        unavailable.loaded_version = Some("9.9.8".into());
        assert!(!ready_for(&unavailable, default));
    }

    #[test]
    fn native_file_picker_enforces_home_scope_and_blocks_vdf_and_npu() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let sub = home.join("downloads");
        std::fs::create_dir_all(&sub).unwrap();
        let safe_file = sub.join("config.yaml");
        std::fs::write(&safe_file, b"ok").unwrap();
        let steam_cfg = home.join(".local/share/Steam/config");
        std::fs::create_dir_all(&steam_cfg).unwrap();
        std::fs::write(steam_cfg.join("localconfig.vdf"), b"vdf").unwrap();

        assert!(native_modal::validate_scoped_dir(&home, &sub).is_some());
        assert!(native_modal::validate_scoped_path(&home, &safe_file).is_some());
        assert!(native_modal::validate_scoped_dir(&home, &steam_cfg).is_none());
        assert!(native_modal::is_blocked_picker_path(std::path::Path::new("/run/vela-npu/power/mode")));
        assert!(native_modal::is_blocked_picker_path(&steam_cfg.join("localconfig.vdf")));

        let outside = tempfile::tempdir().unwrap();
        let outside_canon = std::fs::canonicalize(outside.path()).unwrap();
        assert!(native_modal::validate_scoped_dir(&home, &outside_canon).is_none());

        // System/hardware paths are unconditionally denied.
        for blocked in [
            "/run/vela-npu/power",
            "/run/vela-npu/power/mode",
            "/proc/self/cmdline",
            "/sys/class/power_supply",
            "/dev/null",
            "/etc/passwd",
        ] {
            assert!(
                native_modal::is_blocked_picker_path(std::path::Path::new(blocked)),
                "expected {blocked} to be blocked"
            );
        }

        // Removable media root parser admits /run/media/<user>/<mount> and /mnt/<mount>.
        assert_eq!(
            native_modal::removable_mount_root(std::path::Path::new("/run/media/odin/sdcard/roms")),
            Some(std::path::PathBuf::from("/run/media/odin/sdcard"))
        );
        assert_eq!(
            native_modal::removable_mount_root(std::path::Path::new("/mnt/usb0/themes")),
            Some(std::path::PathBuf::from("/mnt/usb0"))
        );
        assert_eq!(
            native_modal::removable_mount_root(std::path::Path::new("/run/media/odin")),
            None
        );
    }

    #[test]
    fn native_file_picker_regex_glob_and_sorted_pagination_work_past_128_entries() {
        // Regex alternation & optional quantifiers.
        for ok in ["cover.png", "ART.JPG", "hero.jpeg", "banner.webp"] {
            assert!(native_modal::matches_simple_pattern(ok, r"\.(png|jpe?g|webp)$"));
        }
        for bad in ["cover.png.bak", "notes.txt", "archive.zip"] {
            assert!(!native_modal::matches_simple_pattern(bad, r"\.(png|jpe?g|webp)$"));
        }
        for ok in ["bgm.mp3", "click.wav", "theme.OGG"] {
            assert!(native_modal::matches_simple_pattern(ok, r"\.(mp3|wav|ogg)$"));
        }
        assert!(native_modal::matches_simple_pattern("config.yaml", r"\.ya?ml$"));
        assert!(native_modal::matches_simple_pattern("config.yml", r"\.ya?ml$"));
        assert!(native_modal::matches_simple_pattern("plugin.ext", "*.ext"));
        assert!(!native_modal::matches_simple_pattern("plugin.ext2", "*.ext"));

        // >128 files are ALL sorted deterministically without early 128-entry unsorted truncation.
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        for i in 0..160 {
            let name = format!("item_{:03}.png", 159 - i);
            std::fs::write(home.join(name), b"img").unwrap();
        }
        let req = services::FilePickerRequest {
            start_path: home.to_string_lossy().into_owned(),
            include_files: true,
            include_folders: true,
            selection_type: 0,
            valid_file_extensions: Vec::new(),
            file_regex: Some(r"\.(png|jpe?g|webp)$".into()),
            default_hidden: false,
            allow_all_files: false,
            max_depth: None,
        };
        let entries = native_modal::list_scoped_entries(&home, &home, &req);
        assert_eq!(entries.len(), 160);
        assert_eq!(entries[0].name, "item_000.png");
        assert_eq!(entries[159].name, "item_159.png");
    }

    fn p04a03_apk_picker_request(home: &std::path::Path) -> services::FilePickerRequest {
        services::FilePickerRequest {
            start_path: home.to_string_lossy().into_owned(),
            include_files: true,
            include_folders: true, // navigation, never a folder result in file mode
            selection_type: 0,
            valid_file_extensions: vec!["apk".into()],
            file_regex: Some(r"\.apk$".into()),
            default_hidden: false,
            allow_all_files: false,
            max_depth: None,
        }
    }

    #[test]
    fn p04a03_file_picker_type_and_stale_file_row() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let folder = home.join("agy-test-folder");
        let sample = home.join("agy-test-local.apk");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&sample, b"inert test fixture, not an APK").unwrap();
        let request = p04a03_apk_picker_request(&home);
        let entries = native_modal::list_scoped_entries(&home, &home, &request);
        let file = entries.iter().find(|row| row.name == "agy-test-local.apk").unwrap();
        let dir = entries.iter().find(|row| row.name == "agy-test-folder").unwrap();
        assert_eq!(native_modal::validate_picker_file_selection(&home, &home, &request, file), Some(sample.clone()));
        assert!(native_modal::validate_picker_file_selection(&home, &home, &request, dir).is_none());
        assert!(native_modal::validate_picker_folder_selection(&home, &folder, &request).is_none());

        let mut folder_request = request.clone();
        folder_request.selection_type = 1;
        assert_eq!(native_modal::validate_picker_folder_selection(&home, &folder, &folder_request), Some(folder));
        assert!(native_modal::validate_picker_file_selection(&home, &home, &folder_request, file).is_none());
        assert!(native_modal::validate_picker_folder_selection(&home, &sample, &folder_request).is_none());

        // A regular file displayed by the native modal is replaced by a folder.
        std::fs::remove_file(&sample).unwrap();
        std::fs::create_dir(&sample).unwrap();
        assert!(native_modal::validate_picker_file_selection(&home, &home, &request, file).is_none());
        let new_rows = native_modal::list_scoped_entries(&home, &home, &request);
        assert!(new_rows.iter().find(|row| row.name == file.name).unwrap().is_dir);
    }

    #[test]
    fn p04a03_file_picker_rechecks_visible_scope_and_filters() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let other = home.join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(home.join("agy-test-local.APK"), b"inert").unwrap();
        std::fs::write(home.join(".agy-test-hidden.apk"), b"inert").unwrap();
        std::fs::write(home.join("agy-test-other.zip"), b"inert").unwrap();
        let req = p04a03_apk_picker_request(&home);
        let entries = native_modal::list_scoped_entries(&home, &home, &req);
        let file = entries.iter().find(|row| row.name == "agy-test-local.APK").unwrap();
        assert!(entries.iter().all(|row| row.name != ".agy-test-hidden.apk" && row.name != "agy-test-other.zip"));
        assert!(native_modal::validate_picker_file_selection(&home, &other, &req, file).is_none());
        let mut changed = req.clone();
        changed.valid_file_extensions = vec!["zip".into()];
        assert!(native_modal::validate_picker_file_selection(&home, &home, &changed, file).is_none());
        changed = req.clone();
        changed.file_regex = Some(r"\.zip$".into());
        assert!(native_modal::validate_picker_file_selection(&home, &home, &changed, file).is_none());
        changed = req.clone();
        changed.default_hidden = true;
        let hidden_rows = native_modal::list_scoped_entries(&home, &home, &changed);
        let hidden = hidden_rows.iter().find(|row| row.name == ".agy-test-hidden.apk").unwrap();
        assert!(native_modal::validate_picker_file_selection(&home, &home, &req, hidden).is_none());
        std::fs::remove_file(&file.path).unwrap();
        assert!(native_modal::validate_picker_file_selection(&home, &home, &req, file).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn p04a03_file_picker_never_lists_special_socket_as_apk() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let socket = home.join("agy-test-socket.apk");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let req = p04a03_apk_picker_request(&home);
        assert!(native_modal::list_scoped_entries(&home, &home, &req).is_empty());
        assert!(native_modal::validate_scoped_path(&home, &socket).is_none());
    }

    // The verified Stock Store 0.2.0 frontend calls openFilePicker(0, home,
    // true, true). The host supplies the generic defaults; it does not supply
    // an APK extension filter. Keep this distinct from the P04a03 filtered
    // fixture and from a reviewed, isolated real-device lease.
    fn w122_stock_store_picker_request() -> services::FilePickerRequest {
        let args = serde_json::json!({
            "selectionType": 0,
            "startPath": "/home/w122-private-fixture",
            "includeFiles": true,
            "includeFolders": true,
            "defaultHidden": false,
            "allowAllFiles": true,
        });
        match services::parse_host_action("open_file_picker", &args).unwrap() {
            services::HostServiceAction::OpenFilePicker(req) => req,
            _ => panic!("Stock request must use the native file picker"),
        }
    }

    #[test]
    fn w122_stock_store_picker_private_home_boundary() {
        let req = w122_stock_store_picker_request();
        assert_eq!(req.selection_type, 0);
        assert_eq!(req.start_path, "/home/w122-private-fixture");
        assert!(req.include_files && req.include_folders && req.allow_all_files);
        // This is a documented limitation, not an APK validation claim.
        // Stock passes the generic picker request; its backend checks APKs.
        assert!(req.valid_file_extensions.is_empty() && req.file_regex.is_none());

        // Exercise production listing/navigation/selection with an already
        // scoped, canonical fixture HOME. Never read/change the process HOME
        // or mount a real user directory. All fixture bytes are inert.
        let lease = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(lease.path()).unwrap();
        let home = root.join("private-home");
        let peer = root.join("private-home-peer");
        let other = root.join("owner-home-sentinel");
        for dir in [&home, &peer, &other] {
            std::fs::create_dir(dir).unwrap();
        }
        let input = home.join("inputs");
        std::fs::create_dir(&input).unwrap();
        let fixture = input.join("agy-test-testapp1.apk");
        std::fs::write(&fixture, b"inert picker fixture; not an APK").unwrap();
        for dir in [&peer, &other] {
            std::fs::write(dir.join("agy-test-testapp1.apk"), b"protected synthetic sentinel").unwrap();
        }
        std::fs::write(input.join(".hidden.apk"), b"inert").unwrap();
        std::fs::write(input.join("protected.vdf"), b"synthetic VDF sentinel").unwrap();

        assert_eq!(native_modal::validate_scoped_dir(&home, &input), Some(input.clone()));
        let rows = native_modal::list_scoped_entries(&home, &input, &req);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.name, "agy-test-testapp1.apk");
        assert_eq!(native_modal::validate_picker_file_selection(&home, &input, &req, row),
            Some(fixture.clone()));
        assert!(native_modal::validate_picker_folder_selection(&home, &input, &req).is_none());
        for dir in [&peer, &other] {
            // Including a sibling with an identical lexical prefix and
            // filename, neither of which is a HOME descendant.
            let wrong = dir.join(&row.name);
            assert!(native_modal::validate_scoped_dir(&home, dir).is_none());
            assert!(native_modal::validate_scoped_path(&home, &wrong).is_none());
            let foreign = native_modal::PickerEntry { name: row.name.clone(), path: wrong, is_dir: false };
            assert!(native_modal::validate_picker_file_selection(&home, &input, &req, &foreign).is_none());
            assert!(native_modal::validate_picker_file_selection(&home, dir, &req, row).is_none());
        }
        assert!(native_modal::validate_scoped_path(&home, &input.join("protected.vdf")).is_none());
        assert!(native_modal::validate_scoped_dir(&home, &input.join("../inputs")).is_none());
        // No extra P09b staging root is used on this path. These assertions
        // cover non-mount sibling/row boundaries, not an OS mount namespace
        // or a trusted private-HOME admission signal.
        assert_eq!(std::fs::read(&fixture).unwrap(), b"inert picker fixture; not an APK");
        for dir in [&peer, &other] {
            assert_eq!(std::fs::read(dir.join(&row.name)).unwrap(), b"protected synthetic sentinel");
        }
    }

    #[cfg(unix)]
    #[test]
    fn w122_stock_store_picker_rejects_linked_and_stale_rows() {
        use std::os::unix::fs::symlink;
        let req = w122_stock_store_picker_request();
        let lease = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(lease.path()).unwrap();
        let home = root.join("private-home");
        let outside = root.join("other-private");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let real_dir = home.join("inputs");
        std::fs::create_dir(&real_dir).unwrap();
        let selected = real_dir.join("agy-test-testapp1.apk");
        let sibling = real_dir.join("another.apk");
        let foreign = outside.join("foreign.apk");
        std::fs::write(&selected, b"inert picker fixture").unwrap();
        std::fs::write(&sibling, b"inert sibling").unwrap();
        std::fs::write(&foreign, b"protected synthetic sentinel").unwrap();

        let leaf_alias = real_dir.join("alias.apk");
        symlink(&sibling, &leaf_alias).unwrap();
        let outside_alias = home.join("outside-alias");
        symlink(&outside, &outside_alias).unwrap();
        let inside_alias = home.join("inside-alias");
        symlink(&real_dir, &inside_alias).unwrap();

        assert!(native_modal::validate_scoped_path(&home, &leaf_alias).is_none());
        assert!(native_modal::validate_scoped_dir(&home, &outside_alias).is_none());
        assert!(native_modal::validate_scoped_dir(&home, &inside_alias).is_none());
        assert!(native_modal::validate_scoped_path(&home, &outside_alias.join("foreign.apk")).is_none());
        let root_rows = native_modal::list_scoped_entries(&home, &home, &req);
        assert!(root_rows.iter().all(|r| !r.name.ends_with("-alias")));
        let rows = native_modal::list_scoped_entries(&home, &real_dir, &req);
        assert!(rows.iter().all(|r| r.name != "alias.apk"));
        let row = rows.iter().find(|r| r.name == "agy-test-testapp1.apk").unwrap();
        let aliased_row = native_modal::PickerEntry {
            name: row.name.clone(), path: inside_alias.join(&row.name), is_dir: false,
        };
        // The final selection checks the displayed path against the scoped
        // canonical path rather than returning an attacker-supplied alias.
        assert!(native_modal::validate_picker_file_selection(&home, &real_dir, &req, &aliased_row).is_none());

        // Replace only the known synthetic input leaf with a link after the
        // native modal displayed it; confirming the stale row must fail.
        std::fs::remove_file(&selected).unwrap();
        symlink(&foreign, &selected).unwrap();
        assert!(native_modal::validate_picker_file_selection(&home, &real_dir, &req, row).is_none());
        assert_eq!(std::fs::read(&foreign).unwrap(), b"protected synthetic sentinel");
        assert_eq!(std::fs::read(&sibling).unwrap(), b"inert sibling");
    }

    #[test]
    fn native_modal_hub_defaults_to_cancel_and_cancels_on_view_teardown() {
        let hub = native_modal::NativeModalHub::default();
        assert_eq!(hub.default_focus_key(), native_modal::CANCEL_BUTTON_KEY);
        let mut rx = hub
            .request(
                7,
                native_modal::NativeModalKind::CollectionSync {
                    plugin_name: "Tech Collections".into(),
                    name: "My Shelf".into(),
                    appid_count: 3,
                },
            )
            .expect("first modal accepted");
        assert!(hub.has_active());
        // Second overlapping modal is rejected.
        assert!(
            hub.request(
                7,
                native_modal::NativeModalKind::DeckyBackendCall {
                    plugin_name: "Other".into(),
                    route: "loader/get_plugins".into(),
                    args_preview: String::new(),
                },
            )
            .is_none()
        );
        // Unrelated view token cannot cancel view 7's modal.
        hub.cancel_for_view(8);
        assert!(hub.has_active());
        // View 7 teardown cancels cleanly with Cancelled outcome.
        hub.cancel_for_view(7);
        assert!(!hub.has_active());
        assert_eq!(rx.try_recv().ok(), Some(native_modal::NativeModalOutcome::Cancelled));
    }

    #[test]
    fn w52_modal_owner_rejects_same_account_relogin_before_paint() {
        use crate::bigpicture::Playback;
        let owner = (Playback::Steam(31), None, 42, true);
        let same_account_other_game = (Playback::Steam(32), Some(32), 42, true);
        assert!(modal_owner_current(Some(owner), Some((7, 9)), owner, (7, 9)));
        assert!(modal_owner_current(Some(owner), Some((7, 9)), same_account_other_game, (7, 9)));
        assert!(!modal_owner_current(Some(owner), Some((7, 9)), owner, (7, 10)));
        assert!(!modal_owner_current(Some(owner), Some((7, 9)), owner, (8, 9)));
        assert!(!modal_owner_current(Some(owner), Some((7, 9)), (Playback::Steam(31), None, 43, true), (7, 9)));
        assert!(!modal_owner_current(Some(owner), Some((7, 9)), (Playback::Steam(31), None, 42, false), (7, 9)));
    }

    #[test]
    fn w52_native_hub_cancelled_receipt_cannot_settle_replacement() {
        use native_modal::{NativeModalKind, NativeModalOutcome};
        let kind = || NativeModalKind::DeckyBackendCall {
            plugin_name: "synthetic".into(), route: "fixture".into(), args_preview: String::new(),
        };
        let mut panel = Panel::default();
        let old_hub = panel.native_modals.clone();
        let mut first = old_hub.request(11, kind()).unwrap();
        let mut section = SectionState::default();
        panel.enter_plugin(None, &mut section);
        assert!(panel.back(&mut section));
        assert_eq!(first.try_recv().ok(), Some(NativeModalOutcome::Cancelled));
        assert!(old_hub.request(11, kind()).is_none()); // hidden/list view
        assert!(!old_hub.has_active());
        old_hub.resume();
        assert!(old_hub.request(11, kind()).is_none()); // closed native host is irreversible
        panel.native_modals = Default::default(); // synthetic replacement host
        let new_hub = panel.native_modals.clone();
        assert!(new_hub.bind_view(12));
        let mut second = new_hub.request(12, kind()).unwrap();
        old_hub.cancel_for_view(11);
        assert!(new_hub.has_active() && second.try_recv().is_err());
        assert!(panel.input_with_collection_surface(Press::B, None, || false));
        assert_eq!(second.try_recv().ok(), Some(NativeModalOutcome::Cancelled));
        assert!(!new_hub.has_active());
        let mut third = new_hub.request(12, kind()).unwrap();
        panel.cancel();
        assert_eq!(third.try_recv().ok(), Some(NativeModalOutcome::Cancelled));
        assert!(new_hub.request(12, kind()).is_none());
        drop(panel);
        new_hub.resume();
        assert!(new_hub.request(12, kind()).is_none()); // dropped hub cannot revive
    }

    // Test-only cancel peer. No Loader socket, install/confirm API, files,
    // real plugin identity, or permission setting exists in this fixture.
    #[test]
    fn p09b07_fixture_one_native_b_has_one_matching_cancel_receipt() {
        use serde_json::{Value, json};
        use native_modal::{NativeModalKind, NativeModalOutcome};
        const VIEW: u64 = 7001;
        const GENERATION: u64 = 3;
        const ID: &str = "fixture-p09b07-prompt";
        const RPC: u64 = 19;
        struct Peer {
            pending: bool,
            cancellations: u8,
            request: Option<Value>,
        }
        impl Peer {
            fn cancel(&mut self, view: u64, generation: u64, id: &str, rpc: u64,
                      modal_was_active: bool, b_consumed: bool, outcome: Option<NativeModalOutcome>)
                      -> Option<Value> {
                if !self.pending || view != VIEW || generation != GENERATION || id != ID
                    || rpc != RPC || !modal_was_active || !b_consumed
                    || outcome != Some(NativeModalOutcome::Cancelled) {
                    return None;
                }
                // This is a memory-only protocol fixture, not a dispatch via
                // Session, generic Loader routes or the real packet sender.
                let request = json!({"type":0,"id":rpc,
                    "route":"utilities/cancel_plugin_install","args":[id]});
                self.pending = false;
                self.cancellations += 1;
                let response = json!({"type":1,"id":request["id"],"result":null});
                self.request = Some(request);
                Some(response)
            }
        }
        let kind = || NativeModalKind::DeckyBackendCall {
            plugin_name: "P09b07 synthetic only".into(),
            route: "fixture/cancel-only".into(),
            args_preview: String::new(),
        };
        let mut panel = Panel::default();
        let mut peer = Peer { pending: true, cancellations: 0, request: None };
        // B with no pending modal is navigation, not a cancellation receipt.
        let no_modal_b = panel.input_with_collection_surface(Press::B, None, || false);
        assert!(!no_modal_b);
        assert!(peer.cancel(VIEW, GENERATION, ID, RPC, false, no_modal_b, None).is_none());

        // A teardown also produces Cancelled, but must not count as a B.
        let mut retired = panel.native_modals.request(VIEW, kind()).unwrap();
        panel.native_modals.cancel_for_view(VIEW);
        assert!(peer.cancel(VIEW, GENERATION, ID, RPC, true, false, retired.try_recv().ok()).is_none());

        let mut outcome = panel.native_modals.request(VIEW, kind()).unwrap();
        assert!(panel.native_modals.has_active());
        assert_eq!(panel.native_modals.default_focus_key(), native_modal::CANCEL_BUTTON_KEY);
        assert!(!panel.input_with_collection_surface(Press::A, None, || panic!("modal owns input")));
        assert!(outcome.try_recv().is_err());
        let was_active = panel.native_modals.has_active();
        let consumed = panel.input_with_collection_surface(Press::B, None, || panic!("B must stay in native modal"));
        assert!(consumed && !panel.native_modals.has_active());
        let settled = outcome.try_recv().ok();
        assert_eq!(settled, Some(NativeModalOutcome::Cancelled));

        // Wrong owner/view generation/id/rpc cannot settle a fixture challenge.
        for (view, generation, id, rpc) in [(VIEW+1, GENERATION, ID, RPC), (VIEW, GENERATION+1, ID, RPC),
                                    (VIEW, GENERATION, "wrong", RPC), (VIEW, GENERATION, ID, RPC+1)] {
            assert!(peer.cancel(view, generation, id, rpc, was_active, consumed, settled.clone()).is_none());
        }
        let receipt = peer.cancel(VIEW, GENERATION, ID, RPC, was_active, consumed, settled.clone()).unwrap();
        assert_eq!(receipt, json!({"type":1,"id":RPC,"result":null}));
        assert!(!panel.input_with_collection_surface(Press::B, None, || false));
        assert!(peer.cancel(VIEW, GENERATION, ID, RPC, was_active, consumed, settled).is_none());
        assert_eq!(peer.cancellations, 1);
        println!("\nP09B07_FIXTURE {}", json!({
            "synthetic_only":true,"gate_open":false,"view":VIEW,"generation":GENERATION,
            "request_id":ID,"rpc_id":RPC,"input":"B","modal_was_active":was_active,
            "b_consumed":consumed,"modal_retired":!panel.native_modals.has_active(),
            "outcome":"Cancelled","cancel_calls":peer.cancellations,
            "request":peer.request.unwrap(),"receipt":receipt,
            "negative_no_modal":true,"negative_teardown":true,"negative_wrong_binding":true,
            "negative_repeat":true,"confirm_calls":0,"install_calls":0,"filesystem_writes":0,
            "product":"NO-GO"
        }));
    }

    #[test]
    fn collection_disclosure_gates_only_non_root_non_npu_plugins() {
        let wine = Plugin {
            version: Some("0.1.7".into()),
            loaded_version: Some("0.1.7".into()),
            ..loaded_plugin("Wine Cellar")
        };
        assert!(!wine.root);
        assert!(!needs_collection_disclosure(&wine, 76561198000000001, true, false));

        let mut tech = loaded_plugin("Tech Collections");
        assert!(needs_collection_disclosure(&tech, 76561198000000001, true, false));
        assert!(!needs_collection_disclosure(&tech, 0, true, false));
        assert!(!needs_collection_disclosure(&tech, 76561198000000001, false, false));
        assert!(!needs_collection_disclosure(&tech, 76561198000000001, true, true));
        tech.root = true;
        assert!(!needs_collection_disclosure(&tech, 76561198000000001, true, false));
        let clash = loaded_plugin("Decky Clash ARM64");
        assert!(needs_collection_disclosure(&clash, 76561198000000001, true, false));
        let npu = loaded_plugin("Odin3 NPU Power");
        assert!(!needs_collection_disclosure(&npu, 76561198000000001, true, false));
        let npu_variant = loaded_plugin("Odin3 NPU Helper");
        assert!(!needs_collection_disclosure(&npu_variant, 76561198000000001, true, false));
    }

    #[test]
    fn wave52_default_auto_disclosure_covers_vela_clash_and_tech_without_ask() {
        use std::ffi::OsStr;
        let owner = 42;
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(OsStr::new("1")));
        for name in ["Vela", "Decky Clash ARM64", "Tech Collections"] {
            let plugin = loaded_plugin(name);
            let version = plugin.version.clone().expect("fixture version");
            let expected = Some((owner, name.to_owned(), version.clone()));
            let mut pending = None;
            assert_eq!(
                collection_start(&plugin, owner, true, false, default, &mut pending),
                CollectionStart::Open(expected.clone()),
                "{name}: default auto-discloses without asking"
            );
            assert!(pending.is_none());
            // A pending strict-mode answer is consumed and cannot suppress or
            // replace the default native-identity disclosure.
            pending = Some(CollectionDisclosure::Deny);
            assert_eq!(
                collection_start(&plugin, owner, true, false, default, &mut pending),
                CollectionStart::Open(expected.clone()),
                "{name}: a stale Deny is not a default blocker"
            );
            assert!(pending.is_none());
            pending = Some(CollectionDisclosure::Allow { owner, name: name.into(), version: version.clone() });
            assert_eq!(
                collection_start(&plugin, owner, true, false, default, &mut pending),
                CollectionStart::Open(expected.clone()),
                "{name}"
            );
            assert!(pending.is_none());

            // Strict consent keeps the original one-view sheet contract.
            pending = None;
            assert_eq!(collection_start(&plugin, owner, true, false, strict, &mut pending), CollectionStart::Ask, "{name}");
            pending = Some(CollectionDisclosure::Deny);
            assert_eq!(collection_start(&plugin, owner, true, false, strict, &mut pending), CollectionStart::Open(None), "{name}");
            pending = Some(CollectionDisclosure::Allow { owner, name: name.into(), version: version.clone() });
            assert_eq!(
                collection_start(&plugin, owner, true, false, strict, &mut pending),
                CollectionStart::Open(expected.clone()),
                "{name}"
            );
            assert!(pending.is_none());
            assert_eq!(collection_start(&plugin, owner, true, false, strict, &mut pending), CollectionStart::Ask, "{name}");
        }
    }

    #[test]
    fn tech_and_strict_disclosures_require_an_exact_one_view_allow() {
        let owner = 42;
        let strict = grants::ConsentMode::from_setting(Some(std::ffi::OsStr::new("1")));
        for name in ["Tech Collections", "Vela", "Decky Clash ARM64"] {
            let plugin = loaded_plugin(name);
            let mode = strict;
            let mut pending = None;
            assert_eq!(collection_start(&plugin, owner, true, false, mode, &mut pending), CollectionStart::Ask);
            pending = Some(CollectionDisclosure::Deny);
            assert_eq!(collection_start(&plugin, owner, true, false, mode, &mut pending), CollectionStart::Open(None));
            for (id, approved_name, version) in [(43, name, "1.0.0"), (owner, "wrong", "1.0.0"), (owner, name, "1.0.1")] {
                pending = Some(CollectionDisclosure::Allow { owner: id, name: approved_name.into(), version: version.into() });
                assert_eq!(collection_start(&plugin, owner, true, false, mode, &mut pending), CollectionStart::Ask);
                assert!(pending.is_none());
            }
            pending = Some(CollectionDisclosure::Allow { owner, name: name.into(), version: "1.0.0".into() });
            assert_eq!(collection_start(&plugin, owner, true, false, mode, &mut pending),
                       CollectionStart::Open(Some((owner, name.into(), "1.0.0".into()))));
            assert!(pending.is_none());
            assert_eq!(collection_start(&plugin, owner, true, false, mode, &mut pending), CollectionStart::Ask);
        }
    }

    #[test]
    fn collection_start_drops_pending_allow_if_the_scope_is_ineligible() {
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(std::ffi::OsStr::new("1")));
        for (name, owner, logged_in, isolated, root, version) in [
            ("Tech Collections", 0, true, false, false, Some("1.0.0")),
            ("Tech Collections", 42, false, false, false, Some("1.0.0")),
            ("Tech Collections", 42, true, true, false, Some("1.0.0")),
            ("Tech Collections", 42, true, false, true, Some("1.0.0")),
            ("Tech Collections", 42, true, false, false, None),
            ("Tech Collections", 42, true, false, false, Some("")),
            ("Odin3 NPU Power", 42, true, false, false, Some("1.0.0")),
            ("Wine Cellar", 42, true, false, false, Some("0.1.7")),
        ] {
            let mut plugin = loaded_plugin(name);
            plugin.root = root;
            plugin.version = version.map(str::to_owned);
            plugin.loaded_version = plugin.version.clone();
            for mode in [default, strict] {
                let mut pending = Some(CollectionDisclosure::Allow {
                    owner, name: name.into(), version: version.unwrap_or("").into(),
                });
                assert_eq!(collection_start(&plugin, owner, logged_in, isolated, mode, &mut pending), CollectionStart::Open(None));
                assert!(pending.is_none());
            }
        }
    }

    #[test]
    fn bound_scope_updates_in_place_for_same_account_and_tears_down_on_account_change() {
        let user_a: model::SteamId = 76561198000000001;
        let user_b: model::SteamId = 76561198000000002;
        let mut bound = Some((crate::bigpicture::Playback::Idle, Some(70300), user_a, true));

        // Same signed-in account, target game & detail_game change: update in place, no teardown.
        let next_game = (crate::bigpicture::Playback::Steam(553420), Some(553420), user_a, true);
        assert!(!reconcile_bound_scope(&mut bound, next_game));
        assert_eq!(bound, Some(next_game));

        // Account switch (steam_id changes): MUST force teardown (return true).
        let switched_user = (crate::bigpicture::Playback::Steam(553420), Some(553420), user_b, true);
        assert!(reconcile_bound_scope(&mut bound, switched_user));
        assert_eq!(bound, Some(next_game));

        // Logout (logged_in flips to false): MUST force teardown (return true).
        let logged_out = (crate::bigpicture::Playback::Steam(553420), Some(553420), user_a, false);
        assert!(reconcile_bound_scope(&mut bound, logged_out));
        assert_eq!(bound, Some(next_game));
    }

    fn loaded_plugin(name: &str) -> Plugin {
        Plugin {
            name: name.into(),
            version: Some("1.0.0".into()),
            loaded_version: Some("1.0.0".into()),
            status: Status::Loaded,
            root: false,
            api_version: Some(1),
        }
    }

    fn scoped_picker_principal() -> PickerPrincipal {
        PickerPrincipal { owner: 7, logged_in: true, login_epoch: (3, 5), isolated: false }
    }

    fn scoped_picker_root(mount: u64, inode: u64) -> PickerInstallScope {
        let object = |inode| super::super::decky_picker_contract::ObjectProof {
            mount, device: 4, inode, directory: true, file_stamp: None,
        };
        PickerInstallScope { home: "/fake-home".into(), objects: [object(1), object(2), object(inode)] }
    }

    fn send_picker_fixture(
        panel: &mut Panel, snapshot: Snapshot, root: Option<PickerInstallScope>,
    ) -> bool {
        let (tx, rx) = mpsc::channel();
        let picker_local_count = Some((!snapshot.local.unavailable).then_some(snapshot.local.plugins.len()));
        tx.send((snapshot, PanelAux {
            picker_install: root, picker_local_count, ..Default::default()
        })).ok().expect("fake picker receiver");
        panel.pending = Some((rx, tokio::spawn(async {})));
        panel.collect()
    }

    #[tokio::test]
    async fn w52_picker_failure_preserves_verified_order_but_never_admits_a_row() {
        let principal = scoped_picker_principal();
        let root = scoped_picker_root(11, 22);
        let mut panel = Panel::default();
        assert!(!panel.sync_picker_principal(principal));
        let z = loaded_plugin("Zulu");
        let mut disabled = loaded_plugin("Disabled");
        disabled.status = Status::Disabled;
        let alpha = loaded_plugin("Alpha");
        let key = PickerPluginIdentity::from(&z);
        let first = Snapshot {
            local: Inventory { plugins: vec![z.clone(), disabled, alpha.clone()], hidden_count: 1, ..Default::default() },
            runtime: Ok(()),
        };
        assert!(send_picker_fixture(&mut panel, first, Some(root.clone())));
        let fresh_disk_only = Snapshot {
            local: Inventory {
                plugins: vec![alpha.clone(), loaded_plugin("Hidden"), z.clone(), loaded_plugin("New")],
                unreadable: 2, ..Default::default()
            },
            runtime: Err(Failure::Timeout),
        };
        assert!(!send_picker_fixture(&mut panel, fresh_disk_only, Some(root.clone())));
        let retained = &panel.snapshot.as_ref().unwrap().local;
        assert_eq!(retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Zulu", "Disabled", "Alpha"]);
        assert_eq!(retained.hidden_count, 1);
        assert_eq!(retained.unreadable, 2);
        assert_eq!(retained.plugins[1].status, Status::Disabled);
        assert!(retained.plugins.iter().all(|p| p.loaded_version.is_none() && !ready(p)));
        assert!(matches!(panel.plugin_counts(), super::super::perf_status::DeckyPluginsStatus::InstalledLocal { installed: 4 }));
        assert_eq!(panel.picker_return_target(&key), plugin_id(&z));
        let mut section = SectionState::default();
        panel.navigate(panel.picker_open_navigation(key), &mut section);
        assert!(panel.detail.is_none());
        panel.navigate(Navigation::Manage, &mut section);
        assert!(!panel.management.is_open());
        let back = Snapshot {
            local: Inventory { plugins: vec![alpha, z.clone()], ..Default::default() },
            runtime: Ok(()),
        };
        assert!(send_picker_fixture(&mut panel, back, Some(root)));
        panel.navigate(panel.picker_open_navigation((&z).into()), &mut section);
        assert!(panel.detail.is_some());
    }

    #[tokio::test]
    async fn m43f_picker_failed_refresh_retires_removed_replaced_and_ambiguous_rows() {
        let root = scoped_picker_root(11, 22);
        let mut panel = Panel::default();
        panel.sync_picker_principal(scoped_picker_principal());
        let keep = loaded_plugin("Zulu");
        let gone = loaded_plugin("Gone");
        let old_twin = loaded_plugin("Twin");
        let ambiguous = loaded_plugin("Duplicate");
        let mut disabled = loaded_plugin("Alpha");
        disabled.status = Status::Disabled;
        let original = Inventory {
            plugins: vec![keep.clone(), gone.clone(), old_twin.clone(), ambiguous.clone(), disabled.clone()],
            hidden_count: 1,
            ..Default::default()
        };
        let anchor = PickerFocusAnchor::Manifest((&gone).into());
        assert!(send_picker_fixture(&mut panel, Snapshot { local: original, runtime: Ok(()) }, Some(root.clone())));

        let readback = Inventory {
            plugins: vec![disabled.clone(), Plugin { version: Some("2.0".into()), ..old_twin },
                          loaded_plugin("New"), keep.clone()],
            ambiguous_names: [ambiguous.name].into_iter().collect(),
            unreadable: 2,
            ..Default::default()
        };
        assert!(send_picker_fixture(&mut panel, Snapshot {
            local: readback,
            runtime: Err(Failure::Timeout),
        }, Some(root.clone())));
        let retained = &panel.snapshot.as_ref().unwrap().local;
        assert_eq!(retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Zulu", "Gone", "Alpha"]);
        assert_eq!(retained.hidden_count, 1);
        assert_eq!(retained.plugins[2].status, Status::Disabled);
        assert!(retained.plugins.iter().all(|p| p.loaded_version.is_none() && !ready(p)));

        // Only a complete successful disk enumeration proves absence.
        assert!(send_picker_fixture(&mut panel, Snapshot {
            local: Inventory { plugins: vec![disabled, keep], ..Default::default() },
            runtime: Err(Failure::Timeout),
        }, Some(root)));
        let retained = &panel.snapshot.as_ref().unwrap().local;
        assert_eq!(retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Zulu", "Alpha"]);
        assert_eq!(anchor.target(Some(retained), false), qa_id("decky-refresh"));
        assert!(panel.picker_activation_blocked(22, true));
        let mut section = SectionState::default();
        panel.navigate(panel.picker_open_navigation((&gone).into()), &mut section);
        assert!(panel.detail.is_none());
    }

    #[tokio::test]
    async fn w52_picker_unproved_cold_replacement_and_disconnect_do_not_relabel_disk() {
        let root = scoped_picker_root(11, 22);
        let proofless = || Snapshot {
            local: Inventory { plugins: vec![loaded_plugin("Unknown")], ..Default::default() },
            runtime: Err(Failure::Timeout),
        };
        let mut panel = Panel::default();
        panel.sync_picker_principal(scoped_picker_principal());
        send_picker_fixture(&mut panel, proofless(), Some(root.clone()));
        assert!(panel.snapshot.as_ref().unwrap().local.plugins.is_empty());
        assert!(panel.picker_install.is_none());

        let good = || Snapshot {
            local: Inventory { plugins: vec![loaded_plugin("Verified")], hidden_count: 2, ..Default::default() },
            runtime: Ok(()),
        };
        for replacement in [None, Some(scoped_picker_root(12, 22)), Some(scoped_picker_root(11, 23))] {
            send_picker_fixture(&mut panel, good(), Some(root.clone()));
            send_picker_fixture(&mut panel, proofless(), replacement);
            let local = &panel.snapshot.as_ref().unwrap().local;
            assert!(local.plugins.is_empty());
            assert_eq!(local.hidden_count, 0);
        }
        send_picker_fixture(&mut panel, good(), Some(root));
        let (tx, rx) = mpsc::channel();
        drop(tx);
        panel.pending = Some((rx, tokio::spawn(async {})));
        assert!(panel.collect());
        let after = panel.snapshot.as_ref().unwrap();
        assert_eq!(after.runtime, Err(Failure::Interrupted));
        assert!(after.local.unavailable && after.local.plugins.is_empty());
        assert!(panel.picker_install.is_none());
    }

    #[tokio::test]
    async fn w52_picker_scope_is_retired_before_the_next_owner_or_login_pass() {
        let root = scoped_picker_root(11, 22);
        let current = scoped_picker_principal();
        for next in [
            PickerPrincipal { owner: 8, ..current },
            PickerPrincipal { logged_in: false, ..current },
            PickerPrincipal { login_epoch: (3, 6), ..current },
            PickerPrincipal { isolated: true, ..current },
        ] {
            let mut panel = Panel::default();
            panel.sync_picker_principal(current);
            send_picker_fixture(&mut panel, Snapshot {
                local: Inventory { plugins: vec![loaded_plugin("Old")], ..Default::default() },
                runtime: Ok(()),
            }, Some(root.clone()));
            let (tx, rx) = mpsc::channel();
            panel.pending = Some((rx, tokio::spawn(async {})));
            panel.picker_refresh_focus = Some(PickerFocusAnchor::Unverified);
            assert!(panel.sync_picker_principal(next));
            assert!(panel.snapshot.is_none() && panel.picker_install.is_none());
            assert!(panel.pending.is_none() && panel.picker_refresh_focus.is_none());
            assert!(panel.picker_activation_blocked(5, true));
            assert!(tx.send((Snapshot { local: Inventory::default(), runtime: Ok(()) }, PanelAux::default())).is_err());
        }
        for f in [Failure::Auth, Failure::Steam, Failure::Session, Failure::NotDeckyService] {
            assert!(!retain_picker_on_failure(Some(current), Some(&root), Some(&root), f));
        }
        assert!(!retain_picker_on_failure(None, Some(&root), Some(&root), Failure::Timeout));
    }

    #[test]
    fn plugin_return_tracks_the_touched_row_or_refresh_after_removal() {
        let first = loaded_plugin("First");
        let second = loaded_plugin("Second");
        let second_id = plugin_id(&second);
        let second_key = PickerPluginIdentity::from(&second);
        let mut section = SectionState::default();
        section.focus.current = Some(plugin_id(&first));
        section.focus.by_pointer = true;
        section.steam_manual_row = Some(second_id);
        section.scroll.pos = 50.0;
        section.scroll.target = 100.0;
        let mut panel = Panel::default();
        panel.snapshot = Some(Snapshot {
            local: Inventory { plugins: vec![first, second], ..Default::default() },
            runtime: Ok(()),
        });
        panel.navigate(panel.picker_open_navigation(second_key), &mut section);
        panel.navigate(Navigation::Open(0), &mut section);
        assert_eq!(section.focus.current, Some(qa_id("decky-back")));
        let local = &mut panel.snapshot.as_mut().unwrap().local;
        local.plugins.swap(0, 1);
        let (identity, _) = panel.detail.as_ref().unwrap();
        assert_eq!(identity.as_ref().unwrap().resolve(local).unwrap().name, "Second");
        assert!(panel.back(&mut section));
        assert_eq!(section.focus.current, Some(second_id));
        assert_eq!(panel.picker_return_focus.as_ref().map(|id| id.name.as_str()), Some("Second"));
        assert_eq!(section.steam_manual_row, None);
        assert!(!section.focus.by_pointer);
        assert_eq!(section.scroll.pos, 50.0);
        assert_eq!(section.scroll.target, 50.0);
        panel.navigate(Navigation::Open(0), &mut section);
        panel.snapshot.as_mut().unwrap().local.plugins.remove(0);
        assert!(panel.back(&mut section));
        assert_eq!(section.focus.current, Some(qa_id("decky-refresh")));
        panel.navigate(Navigation::Open(0), &mut section);
        panel.cancel();
        assert!(panel.detail.is_none());
    }

    #[tokio::test]
    async fn m43a_decky_back_consumes_anchor_only_on_settled_picker() {
        use super::super::super::focus::Place;

        let wanted = loaded_plugin("Synthetic Decky return");
        let other = loaded_plugin("Synthetic Decky peer");
        let replaced = Plugin { api_version: Some(999), ..wanted.clone() };
        let refresh = qa_id("decky-refresh");

        for (plugins, target, fresh) in [
            (vec![other.clone(), wanted.clone()], plugin_id(&wanted), wanted.clone()),
            (vec![other.clone(), replaced.clone()], refresh, replaced.clone()),
            (vec![other.clone()], refresh, other.clone()),
            (vec![wanted.clone(), other.clone(), replaced.clone()], refresh, other.clone()),
        ] {
            let mut panel = Panel::default();
            let mut section = SectionState::default();
            section.scroll.pos = 51.0;
            section.scroll.target = 110.0;
            section.focus.current = Some(plugin_id(&wanted));
            panel.snapshot = Some(Snapshot {
                local: Inventory { plugins: vec![wanted.clone(), other.clone()], ..Default::default() },
                runtime: Ok(()),
            });
            let original = PickerPluginIdentity::from(&wanted);
            panel.navigate(panel.picker_open_navigation((&wanted).into()), &mut section);
            assert!(panel.detail.is_some());
            // Model the current managed probe; it has withdrawn the old
            // actionable snapshot before B backs out of the detail.
            let (tx, rx) = mpsc::channel();
            panel.pending = Some((rx, tokio::spawn(async {})));
            let cached = panel.snapshot.as_mut().unwrap();
            cached.runtime = Err(Failure::Interrupted);
            withdraw_loaded_state(&mut cached.local);
            assert!(panel.back(&mut section));
            assert_eq!((section.scroll.pos, section.scroll.target), (51.0, 51.0));
            assert!(panel.take_picker_return_target(true).is_none());
            assert_eq!(panel.picker_return_focus.as_ref(), Some(&original));
            assert!(panel.picker_activation_blocked(11, true));
            // Until the probe proves the list, only the header may register.
            section.focus.current = Some(refresh);

            assert!(tx.send((Snapshot {
                local: Inventory { plugins, ..Default::default() },
                runtime: Ok(()),
            }, PanelAux::default())).is_ok());
            panel.collect();
            assert!(panel.take_picker_return_target(false).is_none()); // inactive/discarded
            assert_eq!(panel.picker_return_focus.as_ref(), Some(&original));
            assert_eq!(panel.take_picker_return_target(true), Some(target));
            assert!(panel.take_picker_return_target(true).is_none()); // consumed once
            section.focus.current = Some(target);
            section.focus.moved = true;
            assert!(panel.picker_activation_blocked(12, true));
            assert!(panel.picker_activation_blocked(12, true)); // same frame rerender

            let ctx = wave10_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let theme = ui::Theme::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 640.0));
            let mut cache = std::collections::HashMap::new();
            let mut draw = |section: &mut SectionState, local: &Inventory, press: bool, blocked: bool| {
                let mut action = PickerAction::None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    section.focus.begin_drawer(ui, None, press, |_| false, false);
                    if blocked {
                        section.focus.retire_drawer_pointer_for_repaint();
                    }
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut section.focus, clip: screen,
                        span: screen.x_range(), y: 0.0, s: 1.0, active: true,
                        place: Place::Page, open_style: true,
                    };
                    action = render_picker_body(false, &mut rows, local, true, false,
                        None, &[], &mut cache, true, true, false, true, blocked, false);
                });
                textures.finish(&mut out);
                action
            };
            assert_eq!(draw(&mut section, &panel.snapshot.as_ref().unwrap().local, true, true), PickerAction::None);
            assert!(!panel.picker_activation_blocked(13, true));
            section.focus.current = Some(plugin_id(&fresh));
            assert_eq!(draw(&mut section, &panel.snapshot.as_ref().unwrap().local, false, false), PickerAction::None);
            assert_eq!(draw(&mut section, &panel.snapshot.as_ref().unwrap().local, true, false), PickerAction::Open((&fresh).into()));
        }
    }

    #[test]
    fn w52_m27a_picker_refresh_focus_rejects_same_name_replacement() {
        let wanted = loaded_plugin("Synthetic package");
        let other = loaded_plugin("Neighbor");
        let focus = plugin_id(&wanted);
        let original = Inventory { plugins: vec![wanted.clone(), other.clone()], ..Default::default() };
        let saved = PickerFocusAnchor::capture(&original, focus, true).unwrap();
        let mut fresh = Inventory { plugins: vec![other, wanted.clone()], ..Default::default() };
        assert_eq!(saved.target(Some(&fresh), true), focus);
        fresh.plugins[1].status = Status::Unknown; // retained refresh failure, no action authority
        assert_eq!(saved.target(Some(&fresh), true), focus);
        fresh.plugins[1].status = Status::Disabled;
        assert_eq!(saved.target(Some(&fresh), true), qa_id("decky-refresh"));
        assert_eq!(saved.target(Some(&fresh), false), focus);
        fresh.plugins[1] = wanted.clone();
        for replacement in [
            Plugin { version: Some("other".into()), ..wanted.clone() },
            Plugin { api_version: Some(99), ..wanted.clone() },
            Plugin { root: !wanted.root, ..wanted.clone() },
        ] {
            assert_eq!(plugin_id(&replacement), focus); // old name-only ID aliases it
            fresh.plugins[1] = replacement;
            assert_eq!(saved.target(Some(&fresh), true), qa_id("decky-refresh"));
        }
        fresh.plugins[1] = wanted.clone();
        fresh.plugins.push(wanted);
        let ambiguous = PickerFocusAnchor::capture(&fresh, focus, true).unwrap();
        assert_eq!(ambiguous.target(Some(&original), true), qa_id("decky-refresh"));
        assert_eq!(saved.target(Some(&fresh), true), qa_id("decky-refresh"));
        assert_eq!(saved.target(None, true), qa_id("decky-refresh"));
        assert_eq!(saved.target(Some(&Inventory::default()), true), qa_id("decky-refresh"));
    }

    #[test]
    fn w52_m27a_picker_replacement_retires_carried_confirm_in_actual_body() {
        use super::super::super::focus::{Focus, Place};
        let old = loaded_plugin("Synthetic Same Name");
        let original = Inventory { plugins: vec![old.clone()], ..Default::default() };
        let anchor = PickerFocusAnchor::capture(&original, plugin_id(&old), true).unwrap();
        let current = Inventory {
            plugins: vec![Plugin { api_version: Some(99), ..old }], ..Default::default()
        };
        let ctx = wave10_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 640.0));
        let mut focus = Focus::default();
        let mut cache = std::collections::HashMap::new();
        let mut draw = |focus: &mut Focus, press: bool, returning: bool| {
            let mut action = PickerAction::None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, press, |_| false, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus, clip: screen,
                    span: screen.x_range(), y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                action = render_picker_body(false, &mut rows, &current, true, false, None,
                    &[], &mut cache, true, true, false, true, returning, false);
            });
            textures.finish(&mut out);
            action
        };
        focus.current = Some(anchor.target(Some(&current), true));
        assert_eq!(focus.current, Some(qa_id("decky-refresh")));
        assert_eq!(draw(&mut focus, true, true), PickerAction::None);
        assert_eq!(draw(&mut focus, false, false), PickerAction::None);
        assert_eq!(draw(&mut focus, true, false), PickerAction::Refresh);
        focus.current = Some(qa_id("decky-manage"));
        assert_eq!(draw(&mut focus, false, false), PickerAction::None);
        assert_eq!(draw(&mut focus, true, false), PickerAction::Manage);
        // Only a new deliberate selection of the new manifest may open it.
        focus.current = Some(plugin_id(&current.plugins[0]));
        assert_eq!(draw(&mut focus, false, false), PickerAction::None);
        assert_eq!(draw(&mut focus, true, false), PickerAction::Open((&current.plugins[0]).into()));
    }

    #[test]
    fn w38_picker_projection_retires_stale_activation_without_rebinding_identity() {
        let wanted = loaded_plugin("Desired");
        let mut disabled = loaded_plugin("Disabled");
        disabled.status = Status::Disabled;
        let identity = PickerPluginIdentity::from(&wanted);
        let old = Inventory { plugins: vec![wanted.clone(), disabled.clone()], ..Default::default() };
        let mut latest = Inventory { plugins: vec![disabled, wanted], ..Default::default() };

        assert!(!same_picker_projection(&old, &latest));
        assert_eq!(identity.resolve(&latest).unwrap().name, "Desired");
        withdraw_loaded_state(&mut latest);
        assert_eq!(latest.plugins[0].status, Status::Disabled);
        assert_eq!(latest.plugins[1].status, Status::Unknown);
        assert!(latest.plugins.iter().all(|p| p.loaded_version.is_none()));
        assert_eq!(identity.resolve(&latest).unwrap().name, "Desired");

        let mut panel = Panel::default();
        panel.picker_input_fence = true;
        assert!(panel.picker_activation_blocked(20, false)); // inactive/folded paint
        assert!(panel.picker_activation_blocked(21, true));
        assert!(panel.picker_activation_blocked(21, true)); // discarded-pass retry
        assert!(!panel.picker_activation_blocked(22, true));

        latest.plugins[1].version = Some("1.0.1".into());
        panel.snapshot = Some(Snapshot { local: latest, runtime: Ok(()) });
        panel.navigate(panel.picker_open_navigation(identity), &mut SectionState::default());
        assert!(panel.detail.is_none());
        let latest = &mut panel.snapshot.as_mut().unwrap().local;
        let key = PickerPluginIdentity::from(&latest.plugins[1]);
        latest.plugins.push(latest.plugins[1].clone());
        assert!(key.resolve(latest).is_none());
        assert!(key.resolve(&Inventory::default()).is_none());
    }


    #[test]
    fn w53_m52h_picker_open_callback_cannot_cross_revision_or_lock_roundtrip() {
        let plugin = loaded_plugin("Synthetic package");
        let mut panel = Panel::default();
        let mut section = SectionState::default();
        let snapshot = || Snapshot {
            local: Inventory { plugins: vec![plugin.clone()], ..Default::default() },
            runtime: Ok(()),
        };
        panel.snapshot = Some(snapshot());
        let stale = panel.picker_open_navigation((&plugin).into());
        // The worker and Back both retire the old projection even when the
        // current manifest is byte-for-byte the same.
        panel.picker_changed();
        panel.snapshot = Some(snapshot());
        panel.navigate(stale, &mut section);
        assert!(panel.detail.is_none());
        let stale = panel.picker_open_navigation((&plugin).into());
        panel.set_lock_screen_active(true);
        let locked = panel.picker_open_navigation((&plugin).into());
        panel.navigate(locked, &mut section);
        assert!(panel.detail.is_none());
        panel.set_lock_screen_active(false);
        panel.navigate(stale, &mut section);
        assert!(panel.detail.is_none());
        let before_back = panel.picker_open_navigation((&plugin).into());
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_some());
        assert!(panel.back(&mut section));
        panel.navigate(before_back, &mut section);
        assert!(panel.detail.is_none());
        assert_eq!(section.focus.current, Some(plugin_id(&plugin)));
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_some());
    }


    #[test]
    fn w53_m52h_replaced_picker_root_never_restores_old_manifest_focus() {
        let a = scoped_picker_root(11, 22);
        let b = scoped_picker_root(11, 23);
        let c = scoped_picker_root(12, 22);
        for observed in [None, Some(&b), Some(&c)] {
            assert!(picker_install_retired(Some(&a), observed, true));
            assert_eq!(picker_retired_install_focus(true, true), Some(qa_id("decky-refresh")));
            assert_eq!(picker_retired_install_focus(true, false), None);
            assert!(!picker_install_retired(Some(&a), observed, false));
        }
        assert!(!picker_install_retired(Some(&a), Some(&a), true));
        assert!(!picker_install_retired(None, Some(&a), true));
        assert_eq!(picker_retired_install_focus(false, true), None);
    }

    #[tokio::test]
    async fn w53_m52h_identical_manifest_after_refresh_requires_fresh_open_receipt() {
        let plugin = loaded_plugin("Synthetic package");
        let mut panel = Panel::default();
        let mut section = SectionState::default();
        panel.sync_picker_principal(scoped_picker_principal());
        let snapshot = || Snapshot {
            local: Inventory { plugins: vec![plugin.clone()], ..Default::default() },
            runtime: Ok(()),
        };
        assert!(send_picker_fixture(&mut panel, snapshot(), Some(scoped_picker_root(11, 22))));
        let old = panel.picker_open_navigation((&plugin).into());
        // Identical name/api/version/root flag, but replaced proven install.
        assert!(!send_picker_fixture(&mut panel, snapshot(), Some(scoped_picker_root(11, 23))));
        panel.navigate(old, &mut section);
        assert!(panel.detail.is_none());
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_some());
    }

    #[tokio::test]
    async fn w51_loading_and_disabled_rows_cannot_queue_an_open() {
        let mut panel = Panel::default();
        let mut section = SectionState::default();
        let plugin = loaded_plugin("Updating");
        let snapshot = || Snapshot {
            local: Inventory { plugins: vec![plugin.clone()], ..Default::default() },
            runtime: Ok(()),
        };
        panel.snapshot = Some(snapshot());
        withdraw_loaded_state(&mut panel.snapshot.as_mut().unwrap().local);
        let (tx, rx) = mpsc::channel();
        panel.pending = Some((rx, tokio::spawn(async {})));
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_none());

        assert!(tx.send((snapshot(), PanelAux::default())).is_ok());
        assert!(!panel.collect()); // Same visible order, newly actionable.
        assert!(panel.picker_activation_blocked(4, true));
        assert!(!panel.picker_activation_blocked(5, true));
        panel.snapshot.as_mut().unwrap().local.plugins[0].status = Status::Disabled;
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_none());
        // Keep disconnected details available after checking finishes.
        panel.snapshot.as_mut().unwrap().local.plugins[0].status = Status::Missing;
        panel.navigate(panel.picker_open_navigation((&plugin).into()), &mut section);
        assert!(panel.detail.is_some());
        panel.snapshot.as_mut().unwrap().local.plugins[0].version = Some("2.0".into());
        assert!(panel.back(&mut section));
        assert_eq!(section.focus.current, Some(qa_id("decky-refresh")));
    }

    #[test]
    fn w51_last_enabled_or_unhidden_plugin_returns_to_management_button() {
        let disabled = qa_id("decky-disabled-footer");
        let hidden = qa_id("decky-hidden-footer");
        let manage = qa_id("decky-manage");
        let mut inv = Inventory { plugins: vec![loaded_plugin("A")], hidden_count: 1, ..Default::default() };
        inv.plugins[0].status = Status::Disabled;
        for id in [disabled, hidden] {
            assert_eq!(picker_footer_target(id, &inv), Some(id));
        }
        inv.plugins[0].status = Status::Loaded;
        assert_eq!(picker_footer_target(disabled, &inv), Some(manage));
        assert_eq!(picker_footer_target(hidden, &inv), Some(hidden));
        inv.hidden_count = 0;
        assert_eq!(picker_footer_target(hidden, &inv), Some(manage));
        assert_eq!(picker_footer_target(plugin_id(&inv.plugins[0]), &inv), None);
    }

    #[test]
    fn w51_header_and_card_reserve_action_and_label_space_at_high_zoom() {
        assert_eq!(header_button_metrics(320.0, 1.0, 3), (40.0, 10.0));
        for width in [112.0, 144.0, 192.0, 320.0] {
            for scale in [1.0, 1.42, 1.5, 2.0] {
                for quarantined in [false, true] {
                    let (chrome, label) = plugin_row_scales(width, scale, quarantined);
                    let available = width - chrome * if quarantined { 98.0 } else { 82.0 };
                    assert!(available >= 36.0 * label - 0.001);
                }
                for count in 1..=4 {
                    let (button, gap) = header_button_metrics(width, scale, count);
                    assert!(button > 0.0 && gap > 0.0);
                    let title = width - (button + gap) * count as f32;
                    assert!(title >= (30.0 * scale).min(width * 0.22) - 0.001);
                }
            }
        }
    }

    #[test]
    fn w38_steam_plugin_scrolls_out_from_under_sticky_header_before_opening() {
        use super::super::super::focus::Place;

        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = wave10_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(440.0, 320.0));
            let theme = ui::Theme::default();
            let plugin = loaded_plugin("Restored");
            let id = plugin_id(&plugin);
            let mut section = SectionState::default();
            section.scroll.pos = 140.0 * scale;
            section.scroll.target = section.scroll.pos;
            section.focus.current = Some(id);

            for expected_hit in [false, true] {
                let mut activated = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    section.focus.begin_drawer(ui, None, true, |_| false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut section.focus, clip: viewport,
                        span: viewport.x_range(), y: -section.scroll.pos, s: scale,
                        active: true, place: Place::Page, open_style: true,
                    };
                    let spec = SteamDeckyHeaderSpec { back_id: None, title: "Decky", pill: "", actions: &[] };
                    activated = with_steam_decky_header(&mut rows, "w38-fixture", spec, |body, _| {
                        // Avoid any health-state lookup, even in the visible frame.
                        steam_plugin_row(body, &plugin, &mut RowMetrics { quarantined: Some(false) })
                    });
                });
                textures.finish(&mut out);
                assert_eq!(activated, expected_hit, "scale {scale}");
                assert_eq!(section.focus.current, Some(id));
                let sticky = super::super::take_steam_sticky_header(&ctx).unwrap();
                section.reveal_steam_row_with_sticky_header(
                    viewport, 520.0 * scale, scale, false, None, Some(&sticky),
                );
                assert!(section.scroll.target.abs() < 0.01);
                section.scroll.pos = section.scroll.target;
            }
        }
    }

    #[test]
    fn steam_running_keeps_panel_in_safe_read_only_deferred_state() {
        let mut section = SectionState::default();
        let mut panel = Panel::default();
        panel.snapshot = Some(Snapshot {
            local: Inventory {
                loader_installed: true,
                plugins: vec![loaded_plugin("Vela")],
                ..Default::default()
            },
            runtime: Err(Failure::Steam),
        });
        assert!(panel.steam_reserved());
        assert_eq!(
            panel.loader_condition(),
            Some(loader::standard::LoaderCondition::OfficialSteamRunning)
        );
        assert!(matches!(
            panel.plugin_counts(),
            super::super::perf_status::DeckyPluginsStatus::InstalledLocal { installed: 1 }
        ));
        panel.navigate(Navigation::Manage, &mut section);
        assert!(!panel.management.is_open());
        assert!(panel.host.is_none());
        assert!(error_text(Failure::Steam).contains("Steam"));
    }

    #[test]
    fn panel_classifies_all_d02_fault_states_from_passive_snapshot() {
        use loader::standard::LoaderCondition;

        let check = |loader_installed: bool, runtime: Result<(), Failure>| {
            let mut panel = Panel::default();
            panel.snapshot = Some(Snapshot {
                local: Inventory {
                    loader_installed,
                    ..Default::default()
                },
                runtime,
            });
            panel.loader_condition()
        };

        assert_eq!(check(false, Err(Failure::NoLoader)), Some(LoaderCondition::NotInstalled));
        assert_eq!(check(true, Err(Failure::NoLoader)), Some(LoaderCondition::Stopped));
        assert_eq!(check(false, Err(Failure::Unreachable)), Some(LoaderCondition::NotInstalled));
        assert_eq!(check(true, Err(Failure::Unreachable)), Some(LoaderCondition::Unreachable));
        assert_eq!(check(true, Err(Failure::Busy)), Some(LoaderCondition::Busy));
        assert_eq!(check(true, Err(Failure::Auth)), Some(LoaderCondition::AuthFailed));
        assert_eq!(check(true, Err(Failure::Timeout)), Some(LoaderCondition::Timeout));
        assert_eq!(check(true, Err(Failure::Interrupted)), Some(LoaderCondition::Disconnected));
        assert_eq!(
            check(true, Err(Failure::Steam)),
            Some(LoaderCondition::OfficialSteamRunning)
        );
        assert_eq!(check(true, Ok(())), None);
    }

    #[test]
    fn all_six_d02_fault_banners_are_distinct_and_actionable_in_zh_cn() {
        use std::collections::HashSet;

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let faults = [
                Failure::NoLoader,
                Failure::Busy,
                Failure::Auth,
                Failure::Timeout,
                Failure::Interrupted,
                Failure::Steam,
            ];
            let texts: Vec<&'static str> = faults.into_iter().map(error_text).collect();
            let unique: HashSet<&'static str> = texts.iter().copied().collect();
            assert_eq!(unique.len(), faults.len());

            let no_loader = error_text(Failure::NoLoader);
            let busy = error_text(Failure::Busy);
            let auth = error_text(Failure::Auth);
            let timeout = error_text(Failure::Timeout);
            let interrupted = error_text(Failure::Interrupted);
            let steam = error_text(Failure::Steam);

            assert!(no_loader.contains("Decky Loader") && no_loader.contains("刷新"));
            assert!(busy.contains("占用") && busy.contains("重试"));
            assert!(auth.contains("认证") && auth.contains("重试"));
            assert!(timeout.contains("超时") && timeout.contains("手动"));
            assert!(interrupted.contains("断开") && interrupted.contains("重试"));
            assert!(steam.contains("Steam") && steam.contains("抢占") && steam.contains("刷新"));

            // Every Failure variant maps to a non-empty, localized non-English string in zh-CN.
            let all_failures = [
                Failure::Session,
                Failure::Steam,
                Failure::NoLoader,
                Failure::Busy,
                Failure::Unreachable,
                Failure::Auth,
                Failure::Timeout,
                Failure::Invalid,
                Failure::Rejected,
                Failure::Interrupted,
                Failure::Version,
                Failure::Unavailable,
            ];
            for failure in all_failures {
                let localized = error_text(failure);
                assert!(!localized.is_empty(), "{failure:?} must have non-empty message");
                assert!(
                    localized.chars().any(|c| !c.is_ascii()),
                    "{failure:?} must be localized in zh-CN, got: {localized}"
                );
            }
            let cta = t!("Reconnect Decky");
            assert!(cta.chars().any(|c| !c.is_ascii()), "Reconnect Decky CTA must be localized in zh-CN");

            // Passive panel snapshot distinguishes uninstalled vs stopped Loader and
            // retains the fault snapshot without spawning background retries.
            let mut not_installed = Panel::default();
            not_installed.snapshot = Some(Snapshot {
                local: Inventory { loader_installed: false, ..Default::default() },
                runtime: Err(Failure::NoLoader),
            });
            let mut stopped = Panel::default();
            stopped.snapshot = Some(Snapshot {
                local: Inventory { loader_installed: true, ..Default::default() },
                runtime: Err(Failure::NoLoader),
            });
            let not_installed_notice = not_installed.status_notice().unwrap();
            let stopped_notice = stopped.status_notice().unwrap();
            assert_ne!(not_installed_notice, stopped_notice);
            assert!(not_installed_notice.contains("Decky Loader") && not_installed_notice.contains("安装"));
            assert!(not_installed.pending.is_none() && stopped.pending.is_none());
        });
    }

    #[test]
    fn reconnect_cta_enforces_44px_floor_and_excludes_official_steam() {
        for scale in [0.67_f32, 0.85, 1.0, 1.25, 1.5] {
            let logical_h = reconnect_button_logical_height(scale);
            assert!(logical_h.is_finite());
            let px_h = logical_h * scale;
            assert!(
                px_h + 1e-3 >= MIN_RECONNECT_BUTTON_HEIGHT,
                "scale={scale} produced {px_h}px < 44px"
            );
        }
        for bad in [0.0_f32, -1.0, f32::NAN, f32::INFINITY] {
            let logical_h = reconnect_button_logical_height(bad);
            assert!(logical_h.is_finite() && logical_h >= MIN_RECONNECT_BUTTON_HEIGHT);
        }

        for recoverable in [
            Failure::Busy,
            Failure::Auth,
            Failure::Timeout,
            Failure::Interrupted,
            Failure::Unreachable,
            Failure::NoLoader,
        ] {
            assert!(is_recoverable_failure(recoverable), "{recoverable:?} should offer Reconnect Decky");
        }
        // Official Steam hard-yields and never offers a fighting reconnect CTA.
        assert!(!is_recoverable_failure(Failure::Steam));
        assert!(!is_recoverable_failure(Failure::Session));
        assert!(!is_recoverable_failure(Failure::Version));
    }

    #[test]
    fn local_plugin_inventory_stays_visible_while_disconnected() {
        for failure in [Failure::Busy, Failure::Auth, Failure::Interrupted, Failure::Timeout] {
            let mut panel = Panel::default();
            panel.snapshot = Some(Snapshot {
                local: Inventory {
                    loader_installed: true,
                    plugins: vec![loaded_plugin("Vela"), loaded_plugin("LSFG-VK + SGSR")],
                    ..Default::default()
                },
                runtime: Err(failure),
            });
            assert!(matches!(
                panel.plugin_counts(),
                super::super::perf_status::DeckyPluginsStatus::InstalledLocal { installed: 2 }
            ));
            assert!(panel.status_notice().is_some());
            assert_eq!(panel.snapshot.as_ref().unwrap().local.plugins.len(), 2);
        }
    }

    #[test]
    fn quarantine_view_shows_manual_retry_and_fault_counts_in_all_five_languages() {
        use super::super::super::focus::{Focus, Place};

        let plugin = loaded_plugin("W18QuarantineViewFixture");
        for _ in 0..health_guard::MAX_CRASHES {
            management::record_runtime_crash(&plugin.name);
        }
        let health = management::plugin_health(&plugin.name);
        assert!(health.quarantined);
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let size = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 640.0));
                let mut focus = Focus::default();
                let theme = ui::Theme::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(size), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, true);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: size, span: size.x_range(),
                        y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                    };
                    assert!(quarantine_view(&mut rows, &plugin, health, None, false).is_none());
                });
                textures.finish(&mut out);
                let notice = i18n::tr(health_guard::QUARANTINE_NOTICE_KEY);
                let retry = t!("Retry (un-quarantine)");
                let counts = t!(
                    "Recent health faults: {crashes} crashes · {timeouts} RPC timeouts",
                    crashes = health.crashes_in_window, timeouts = health.rpc_timeouts_in_window
                );
                if lang != i18n::Lang::English {
                    assert_ne!(notice, health_guard::QUARANTINE_NOTICE_KEY);
                    assert_ne!(retry, "Retry (un-quarantine)");
                }
                for label in [t!("Quarantined"), notice, counts.as_str(), retry] {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.text() == label && !text.galley.elided)),
                        "{lang:?}: missing or clipped {label}");
                }
                assert!(!management::plugin_can_load(&plugin.name), "rendering must not clear quarantine");
            });
        }
        assert!(management::clear_plugin_quarantine(&plugin.name));
    }

    #[test]
    fn b1_health_guard_quarantine_gate_and_clear_roundtrip() {
        let plugin_name = "B1QuarantineTestPlugin";
        let _ = management::clear_plugin_quarantine(plugin_name);
        assert!(management::plugin_can_load(plugin_name));
        assert!(!management::plugin_is_quarantined(plugin_name));
        assert_eq!(management::plugin_quarantine_notice(plugin_name), None);

        for _ in 0..health_guard::MAX_CRASHES {
            let _ = management::record_runtime_crash(plugin_name);
        }
        assert!(!management::plugin_can_load(plugin_name));
        assert!(management::plugin_is_quarantined(plugin_name));
        assert!(management::plugin_quarantine_notice(plugin_name).is_some());
        let health = management::plugin_health(plugin_name);
        assert!(!health.can_load());
        assert_eq!(health.crashes_in_window, health_guard::MAX_CRASHES);

        // Manual retry clears quarantine and restores load eligibility.
        assert!(management::clear_plugin_quarantine(plugin_name));
        assert!(management::plugin_can_load(plugin_name));
        assert!(!management::plugin_is_quarantined(plugin_name));
        assert_eq!(management::plugin_quarantine_notice(plugin_name), None);
    }

    #[test]
    fn w92_steam_decky_root_is_compact_header_with_first_row_plugins_and_no_npu_banner() {
        use super::super::super::focus::{Focus, Place};
        use client::perf_profile::{PluginConflictKind, PluginConflictNotice, PluginConflictSeverity};

        let installed = Inventory {
            version: Some("v3.3.1".into()),
            loader_installed: true,
            hidden_count: 1,
            plugins: vec![loaded_plugin("Vela"), loaded_plugin("Armada Control")],
            ..Default::default()
        };
        let notices = vec![
            PluginConflictNotice {
                kind: PluginConflictKind::DualFrameGen,
                severity: PluginConflictSeverity::Warning,
                plugins: vec!["LSFG-VK + SGSR".into(), "Vela".into()],
                armada_tweaks_active: false,
            },
            PluginConflictNotice {
                kind: PluginConflictKind::FrameGenVsAuroraPerf,
                severity: PluginConflictSeverity::Warning,
                plugins: vec!["Vela".into()],
                armada_tweaks_active: false,
            },
            PluginConflictNotice {
                kind: PluginConflictKind::PowerProfileOverlap,
                severity: PluginConflictSeverity::Warning,
                plugins: vec!["Armada Control".into()],
                armada_tweaks_active: false,
            },
            PluginConflictNotice {
                kind: PluginConflictKind::NpuReadOnlyInvariant,
                severity: PluginConflictSeverity::Info,
                plugins: vec!["Odin3 NPU Power".into()],
                armada_tweaks_active: false,
            },
        ];

        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 720.0));
        let theme = ui::Theme::default();
        let ctx = wave10_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut row_cache = std::collections::HashMap::new();
        let mut draw = |focus: &mut Focus, steam_picker: bool, dir: Option<Dir>, press: bool| {
            let mut action = PickerAction::None;
            let mut header_end = 0.0_f32;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, dir, press, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(12.0),
                    y: 4.0,
                    s: 1.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let y0 = rows.y;
                action = render_picker_body(false,
                    &mut rows,
                    &installed,
                    true,
                    false,
                    None,
                    &notices,
                    &mut row_cache,
                    steam_picker,
                    true,
                    false,
                    true,
                    false,
                    false,
                );
                if let Some(first_plugin) = ctx.read_response(plugin_id(&installed.plugins[0])) {
                    header_end = first_plugin.interact_rect.top() - y0;
                }
            });
            textures.finish(&mut out);
            let texts: Vec<String> = out
                .shapes
                .into_iter()
                .filter_map(|clip| match clip.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            (action, header_end, texts)
        };

        // SteamGameMode: single compact header (<= 52px), first row directly lists plugins,
        // zero DECKY giant title, zero Decky Loader v3.3.1 subtitle, zero yellow overlap cards,
        // zero outdated blue Odin3 NPU Power /run/vela-npu/power/ card.
        let (action, header_height, texts) = draw(&mut focus, true, None, false);
        assert_eq!(action, PickerAction::None);
        assert!(
            header_height > 0.0 && header_height <= 52.0,
            "Steam Decky root header advance must be <= 52px, got {header_height}"
        );
        let refresh_rect = ctx.read_response(qa_id("decky-refresh")).expect("refresh icon button").interact_rect;
        let store_rect = ctx.read_response(qa_id("decky-store")).expect("store icon button").interact_rect;
        let manage_rect = ctx.read_response(qa_id("decky-manage")).expect("manage gear icon button").interact_rect;
        let vela_rect = ctx.read_response(plugin_id(&installed.plugins[0])).expect("first plugin row").interact_rect;
        assert!(refresh_rect.height() >= 44.0 && refresh_rect.height() <= 52.0);
        assert!(store_rect.height() >= 44.0 && store_rect.height() <= 52.0);
        assert!(manage_rect.height() >= 44.0 && manage_rect.height() <= 52.0);
        assert!(!refresh_rect.intersects(store_rect));
        assert!(!store_rect.intersects(manage_rect));
        assert!(vela_rect.top() <= 56.0, "first plugin must appear directly below compact bar");
        assert!((vela_rect.height() - STEAM_PLUGIN_ROW_HEIGHT).abs() < 0.5);

        assert!(texts.iter().any(|t| t == t!("Decky")));
        assert!(texts.iter().any(|t| t == "Vela"));
        assert!(texts.iter().any(|t| t == "Armada Control"));
        for forbidden in [
            "DECKY",
            "Decky Loader",
            "Odin3 NPU Power",
            "/run/vela-npu/power/",
            "Dual frame generation",
            "双帧生成",
            "Manage plugins",
            "管理插件",
            "1.0.0",
            "Loaded",
            "Not verified",
            "4",
        ] {
            assert!(
                !texts.iter().any(|t| t == forbidden || (forbidden.len() > 2 && t.contains(forbidden))),
                "Steam Decky root must not render forbidden clutter '{forbidden}', got: {texts:?}"
            );
        }

        // Controller focus traversal: decky-refresh -> decky-store -> decky-manage -> Vela -> Armada Control -> hidden footer.
        focus.current = Some(qa_id("decky-refresh"));
        let (_, _, _) = draw(&mut focus, true, None, false);
        let (_, _, _) = draw(&mut focus, true, Some(Dir::Down), false);
        assert_eq!(focus.current, Some(qa_id("decky-store")));
        let (_, _, _) = draw(&mut focus, true, Some(Dir::Down), false);
        assert_eq!(focus.current, Some(qa_id("decky-manage")));
        let (_, _, _) = draw(&mut focus, true, Some(Dir::Down), false);
        assert_eq!(focus.current, Some(plugin_id(&installed.plugins[0])));
        let (_, _, _) = draw(&mut focus, true, Some(Dir::Down), false);
        assert_eq!(focus.current, Some(plugin_id(&installed.plugins[1])));
        let (_, _, _) = draw(&mut focus, true, Some(Dir::Down), false);
        assert_eq!(focus.current, Some(qa_id("decky-hidden-footer")));

        // Activation semantics preserved for refresh, store, manage gear, plugin row, and hidden footer.
        focus.current = Some(qa_id("decky-refresh"));
        assert_eq!(draw(&mut focus, true, None, true).0, PickerAction::Refresh);
        focus.current = Some(qa_id("decky-store"));
        assert_eq!(draw(&mut focus, true, None, true).0, PickerAction::Store);
        focus.current = Some(qa_id("decky-manage"));
        assert_eq!(draw(&mut focus, true, None, true).0, PickerAction::Manage);
        focus.current = Some(plugin_id(&installed.plugins[0]));
        assert_eq!(
            draw(&mut focus, true, None, true).0,
            PickerAction::Open((&installed.plugins[0]).into()),
        );
        focus.current = Some(qa_id("decky-hidden-footer"));
        assert_eq!(draw(&mut focus, true, None, true).0, PickerAction::Manage);

        // AuroraDefault retains full controls & loader version, while still suppressing the retired NPU blue card.
        let expected_loader = t!("Decky Loader {version}", version = "v3.3.1");
        let (_, _, aurora_texts) = draw(&mut focus, false, None, false);
        assert!(aurora_texts.iter().any(|t| t == &expected_loader));
        assert!(aurora_texts.iter().any(|t| t == t!("Manage plugins")));
        assert!(
            !aurora_texts.iter().any(|t| t.contains("Odin3 NPU Power") || t.contains("/run/vela-npu/power/")),
            "retired Odin3 NPU Power blue card must not render in AuroraDefault root either"
        );
    }

    #[test]
    fn w94_re2_decky_root_sticky_header_8_plugins_first_screen_and_muted_footer() {
        use super::super::super::focus::{Focus, Place};
        use client::perf_profile::{PluginConflictKind, PluginConflictNotice, PluginConflictSeverity};

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let mut plugins: Vec<Plugin> = (1..=8)
                .map(|i| loaded_plugin(&format!("Odin Plugin {i}")))
                .collect();
            let mut disabled = loaded_plugin("Disabled Plugin");
            disabled.status = Status::Disabled;
            plugins.push(disabled);

            let installed = Inventory {
                version: Some("v3.3.1".into()),
                loader_installed: true,
                hidden_count: 1,
                unreadable: 2,
                plugins,
                ..Default::default()
            };
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 640.0));
            let theme = ui::Theme::default();
            let ctx = wave10_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut row_cache = std::collections::HashMap::new();

            let mut run = |y_start: f32,
                       warnings: &[PluginConflictNotice],
                       status_notice: Option<&str>,
                       focus: &mut Focus,
                       row_cache: &mut std::collections::HashMap<Id, RowMetrics>| {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, false);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus,
                        clip: viewport,
                        span: viewport.x_range().shrink(16.0),
                        y: y_start,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    let _ = render_picker_body(false,
                        &mut rows,
                        &installed,
                        true,
                        false,
                        status_notice,
                        warnings,
                        row_cache,
                        true,
                        true,
                        false,
                        true,
                        false,
                        false,
                    );
                });
                textures.finish(&mut out);
                out.shapes
            };

            // 1. No warnings + 1 hidden + 1 disabled + status_notice + unreadable:
            //    - All 8 visible plugins fit cleanly in first screen (bottom <= 520px).
            //    - status_notice / unreadable NEVER push first plugin row down.
            //    - Disabled plugin is excluded from main rows and shown in bottom muted footer.
            //    - Gear has NO amber dot when no warnings exist (status_notice == None).
            let shapes = run(0.0, &[], None, &mut focus, &mut row_cache);
            let first = ctx.read_response(plugin_id(&installed.plugins[0])).expect("plugin 1").interact_rect;
            let eighth = ctx.read_response(plugin_id(&installed.plugins[7])).expect("plugin 8").interact_rect;
            assert!((first.top() - STEAM_DECKY_HEADER_TOTAL).abs() < 0.5, "first plugin must start at y=48, got {}", first.top());
            assert!(eighth.bottom() <= 520.0, "all 8 visible plugins must fit first screen, got bottom={}", eighth.bottom());
            assert!(ctx.read_response(plugin_id(&installed.plugins[8])).is_none(), "disabled plugin must not render as main row");

            let texts: Vec<String> = shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect();
            assert!(texts.iter().any(|t| t == "1 个插件已隐藏"), "missing zh-CN hidden footer: {texts:?}");
            assert!(texts.iter().any(|t| t == "1 个插件已禁用"), "missing zh-CN disabled footer: {texts:?}");
            assert!(
                texts.iter().any(|text| text == &t!("Skipped unavailable or duplicate plugin entries: {n}", n = 2)),
                "skipped entries must have a separate passive tail note: {texts:?}"
            );
            let hidden_rect = ctx.read_response(qa_id("decky-hidden-footer")).expect("hidden footer").interact_rect;
            let disabled_rect = ctx.read_response(qa_id("decky-disabled-footer")).expect("disabled footer").interact_rect;
            assert!(hidden_rect.top() >= eighth.bottom(), "hidden footer must sit below all visible plugins");
            assert!(disabled_rect.top() >= hidden_rect.bottom(), "disabled footer must sit below hidden footer");

            // No hard 1px FIELD_SEPARATOR bottom line under header.
            assert!(
                !shapes.iter().any(|s| matches!(
                    &s.shape,
                    egui::Shape::LineSegment { stroke, .. }
                        if stroke.color == crate::bigpicture::steam_skin::SpPalette::FIELD_SEPARATOR
                )),
                "Steam Decky sticky header must not paint a hard 1px FIELD_SEPARATOR bottom line"
            );
            // No amber dot when there are zero warnings (hidden_count alone never adds a dot).
            assert!(
                !shapes.iter().any(|s| matches!(
                    &s.shape,
                    egui::Shape::Circle(c) if c.fill == crate::bigpicture::steam_skin::SpPalette::AMBER
                )),
                "Gear must not paint an amber dot when only hidden_count > 0 and warnings == 0"
            );

            // 2. With real warning + status_notice:
            //    - Gear paints a 6px (radius=3.0) amber dot.
            //    - status_notice NEVER pushes plugin 1 down below y=48!
            let warning = [PluginConflictNotice {
                kind: PluginConflictKind::DualFrameGen,
                severity: PluginConflictSeverity::Warning,
                plugins: vec!["Odin Plugin 1".into()],
                armada_tweaks_active: false,
            }];
            let warn_shapes = run(0.0, &warning, Some(error_text(Failure::NoLoader)), &mut focus, &mut row_cache);
            let first_with_notice = ctx.read_response(plugin_id(&installed.plugins[0])).expect("plugin 1").interact_rect;
            assert!(
                (first_with_notice.top() - STEAM_DECKY_HEADER_TOTAL).abs() < 0.5,
                "status_notice must never push first plugin row down, got {}",
                first_with_notice.top()
            );
            assert!(
                warn_shapes.iter().any(|s| matches!(
                    &s.shape,
                    egui::Shape::Circle(c)
                        if c.fill == crate::bigpicture::steam_skin::SpPalette::AMBER
                            && (c.radius - 3.0).abs() < 0.25
                )),
                "Gear must paint a clean 6px (r=3px) amber dot when real warnings exist"
            );

            // 3. Sticky header remains pinned at viewport.top() == 0.0 when scrolled (-120px).
            let _ = run(-120.0, &[], None, &mut focus, &mut row_cache);
            let sticky_gear = ctx.read_response(qa_id("decky-manage")).expect("sticky gear").interact_rect;
            let sticky_store = ctx.read_response(qa_id("decky-store")).expect("sticky store").interact_rect;
            assert!((sticky_gear.top() - viewport.top()).abs() < 0.5, "header must stay sticky at viewport.top()");
            assert!((sticky_store.top() - viewport.top()).abs() < 0.5, "store button must stay sticky at viewport.top()");
        });
    }

    #[test]
    fn m29c_first_open_body_ctas_require_complete_empty_current_authority() {
        use super::super::super::focus::{Focus, Place};
        let theme = ui::Theme::default();
        for steam in [false, true] {
            let store_id = qa_id("decky-empty-store");
            let manage_id = qa_id(if steam { "decky-empty-manage" } else { "decky-manage" });
            for (inventory, runtime_ok, can_manage, context_ready, fixture, expected) in [
                (Inventory::default(), true, true, true, false, true),
                (Inventory::default(), true, false, true, false, false),
                (Inventory::default(), false, true, true, false, false),
                (Inventory::default(), true, true, false, false, false),
                (Inventory::default(), true, true, true, true, false),
                (Inventory { hidden_count: 1, ..Default::default() }, true, true, true, false, false),
                (Inventory { truncated: true, ..Default::default() }, true, true, true, false, false),
                (Inventory { unreadable: 1, ..Default::default() }, true, true, true, false, false),
                (Inventory { unavailable: true, ..Default::default() }, true, true, true, false, false),
                (Inventory { plugins: vec![Plugin { status: Status::Disabled, ..loaded_plugin("Synthetic disabled") }],
                    ..Default::default() }, true, true, true, false, false),
            ] {
                let ctx = wave10_test_context();
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 760.0));
                let mut focus = Focus::default();
                let mut cache = std::collections::HashMap::new();
                for p in &inventory.plugins { cache.insert(plugin_id(p), RowMetrics { quarantined: Some(false) }); }
                let mut draw = |focus: &mut Focus, press, returning| {
                    let mut action = PickerAction::None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin_drawer(ui, None, press, |_| false, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus, clip: screen,
                            span: screen.x_range().shrink(12.0), y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                        action = render_picker_body(false, &mut rows, &inventory, runtime_ok, false, None, &[],
                            &mut cache, steam, can_manage, fixture, context_ready, returning, false);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    action
                };
                assert_eq!(draw(&mut focus, false, false), PickerAction::None);
                assert_eq!(ctx.read_response(store_id).is_some(), expected);
                if steam { assert_eq!(ctx.read_response(manage_id).is_some(), expected); }
                if expected {
                    assert!(ctx.read_response(manage_id).unwrap().interact_rect.is_positive());
                    focus.current = Some(store_id);
                    assert_eq!(draw(&mut focus, true, true), PickerAction::None);
                    assert_eq!(draw(&mut focus, false, false), PickerAction::None);
                    assert_eq!(draw(&mut focus, true, false), PickerAction::Store);
                    focus.current = Some(manage_id);
                    assert_eq!(draw(&mut focus, false, false), PickerAction::None);
                    assert_eq!(draw(&mut focus, true, false), PickerAction::Manage);
                }
            }
        }
    }

    #[test]
    fn m29c_not_installed_uses_one_clear_readback_and_only_refresh_route() {
        use super::super::super::focus::{Focus, Place};
        let notice = t!("Decky Loader is not installed.");
        let ambiguous = t!("Plugin visibility could not be verified. Refresh to retry.");
        let inventory = Inventory { unavailable: true, ..Default::default() };
        for steam in [false, true] {
            let ctx = wave10_test_context();
            let theme = ui::Theme::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 760.0));
            let mut focus = Focus::default();
            let mut cache = std::collections::HashMap::new();
            let mut draw = |focus: &mut Focus, press| {
                let mut action = PickerAction::None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus, clip: screen,
                        span: screen.x_range().shrink(12.0), y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                    action = render_picker_body(true, &mut rows, &inventory, false, true, Some(notice),
                        &[], &mut cache, steam, true, false, true, false, false);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect();
                assert_eq!(texts.iter().filter(|&&text| text == notice).count(), 1);
                assert!(!texts.contains(&ambiguous));
                let steps = loader_setup_steps();
                assert_eq!(texts.iter().filter(|&&text| text == steps.as_str()).count(), 1);
                action
            };
            assert_eq!(draw(&mut focus, false), PickerAction::None);
            for key in ["decky-empty-store", "decky-empty-manage", "decky-store", "decky-manage", "decky-reconnect"] {
                assert!(ctx.read_response(qa_id(key)).is_none());
            }
            let refresh = qa_id(if steam { "decky-not-installed-refresh" } else { "decky-refresh" });
            assert!(ctx.read_response(refresh).is_some());
            focus.current = Some(refresh);
            assert_eq!(draw(&mut focus, false), PickerAction::None);
            assert_eq!(draw(&mut focus, true), PickerAction::Refresh);
        }
    }

    #[test]
    fn m29c_pending_row_feedback_does_not_replay_confirm_after_refresh() {
        use super::super::super::focus::{Focus, Place};
        let plugin = loaded_plugin("Synthetic cached plugin");
        let id = plugin_id(&plugin);
        let inventory = Inventory { plugins: vec![plugin.clone()], ..Default::default() };
        let mut checking = Inventory { plugins: vec![plugin.clone()], ..Default::default() };
        withdraw_loaded_state(&mut checking);
        for steam in [false, true] {
            let ctx = wave10_test_context();
            let theme = ui::Theme::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 760.0));
            let mut focus = Focus::default();
            let mut cache = std::collections::HashMap::from([(id, RowMetrics { quarantined: Some(false) })]);
            let mut feedback = None;
            let waiting = pending_picker_feedback_text();
            let mut draw = |focus: &mut Focus, feedback: &mut Option<Id>, pending, blocked, press| {
                let mut action = PickerAction::None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus, clip: screen,
                        span: screen.x_range().shrink(12.0), y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                    if pending {
                        pending_picker_rows(&mut rows, &checking, steam, &mut cache, blocked, feedback);
                    } else {
                        action = render_picker_body(false, &mut rows, &inventory, true, false, None,
                            &[], &mut cache, steam, true, false, true, blocked, false);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let shown = output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == waiting.as_str()));
                (action, shown)
            };
            assert_eq!(draw(&mut focus, &mut feedback, true, false, false), (PickerAction::None, false));
            focus.current = Some(id);
            assert_eq!(draw(&mut focus, &mut feedback, true, true, true), (PickerAction::None, false));
            assert_eq!(feedback, None);
            assert_eq!(draw(&mut focus, &mut feedback, true, false, false), (PickerAction::None, false));
            assert_eq!(draw(&mut focus, &mut feedback, true, false, true), (PickerAction::None, true));
            assert_eq!(feedback, Some(id));
            assert_eq!(draw(&mut focus, &mut feedback, true, false, false), (PickerAction::None, true));
            // Actual collect() clears the feedback and sets the fresh frame fence.
            feedback = None;
            assert_eq!(draw(&mut focus, &mut feedback, false, true, true), (PickerAction::None, false));
            focus.current = Some(id);
            assert_eq!(draw(&mut focus, &mut feedback, false, false, false), (PickerAction::None, false));
            assert_eq!(draw(&mut focus, &mut feedback, false, false, true).0, PickerAction::Open((&plugin).into()));
        }
    }

    #[test]
    fn w52_decky_root_scan_readout_distinguishes_empty_stopped_and_partial() {
        use super::super::super::focus::{Focus, Place};

        crate::builtin::with_language(i18n::Lang::English, || {
            let empty = t!("No plugins are visible.");
            let not_installed = t!("No Decky plugins are installed.");
            let cannot_read = t!("Cannot read the local Decky plugins folder.");
            let incomplete = t!("Scan incomplete");
            let skipped = t!("Skipped unavailable or duplicate plugin entries: {n}", n = 2);
            let loading = t!("Loading…");
            let loader = error_text(Failure::NoLoader);
            let denied = || Inventory { unavailable: true, ..Default::default() };
            let aborted = || Inventory {
                unavailable: true,
                truncated: true,
                unreadable: 2,
                ..Default::default()
            };
            let skipped_all = || Inventory { unreadable: 2, ..Default::default() };
            let cases = [
                (Inventory::default(), true, true, None, vec![empty]),
                (Inventory::default(), false, true, None, vec![not_installed]),
                (denied(), true, true, None, vec![cannot_read]),
                (denied(), false, true, Some(loader), vec![loader, cannot_read]),
                (aborted(), true, true, None, vec![cannot_read, incomplete]),
                (skipped_all(), true, true, None, vec![skipped.as_str()]),
                (
                    Inventory { plugins: vec![loaded_plugin("Retained plugin")], unreadable: 2, ..Default::default() },
                    true, true, None, vec![skipped.as_str()]
                ),
                (
                    Inventory { plugins: vec![loaded_plugin("Retained plugin")], truncated: true, ..Default::default() },
                    true, true, None, vec![incomplete]
                ),
                (aborted(), true, false, None, vec![loading]),
            ];
            let messages = [empty, not_installed, cannot_read, incomplete, skipped.as_str(), loading, loader];
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 640.0));
            let theme = ui::Theme::default();
            for (inventory, runtime_ok, context_ready, notice, expected) in cases {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut cache = std::collections::HashMap::new();
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus,
                        clip: viewport, span: viewport.x_range().shrink(16.0),
                        y: 0.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                    };
                    assert_eq!(render_picker_body(false,
                        &mut rows, &inventory, runtime_ok, false, notice, &[],
                        &mut cache, true, true, false, context_ready, false,
                        inventory.plugins.is_empty() && !inventory.unavailable && !inventory.truncated && inventory.unreadable == 0,
                    ), PickerAction::None);
                });
                textures.finish(&mut output);
                let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect();
                for text in messages {
                    assert_eq!(texts.iter().filter(|&&actual| actual == text).count(), usize::from(expected.contains(&text)),
                        "unexpected root text {text:?} for expected {expected:?}, got {texts:?}");
                }
                assert!(!texts.contains(&t!("Showing the first 256 plugins.")));
                if let Some(plugin) = inventory.plugins.first() {
                    assert!(ctx.read_response(plugin_id(plugin)).is_some());
                }
            }
        });
    }

    #[test]
    fn w52_decky_root_scan_readout_scrolls_after_hidden_and_disabled_rows() {
        use super::super::super::focus::{Dir, Focus, Place};

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let skipped = t!("Skipped unavailable or duplicate plugin entries: {n}", n = 2);
            let incomplete = t!("Scan incomplete");
            let mut inventory = Inventory {
                plugins: (1..=18).map(|n| loaded_plugin(&format!("Fixture {n}"))).collect(),
                hidden_count: 1, unreadable: 2, truncated: true, ..Default::default()
            };
            let mut disabled = loaded_plugin("Disabled fixture");
            disabled.status = Status::Disabled;
            inventory.plugins.push(disabled);
            let theme = ui::Theme::default();
            for (width, scale) in [(420.0, 1.0), (360.0, 1.42), (320.0, 1.5)] {
                let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 640.0));
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut cache = std::collections::HashMap::new();
                let mut draw = |y: f32, focus: &mut Focus, direction: Option<Dir>, confirm: bool| {
                    let mut end_y = 0.0;
                    let mut action = PickerAction::None;
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                        focus.begin_drawer(ui, direction, confirm, |_| false, false);
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus,
                            clip: viewport, span: viewport.x_range().shrink(16.0),
                            y, s: scale, active: true, place: Place::Page, open_style: true,
                        };
                        action = render_picker_body(false,
                            &mut rows, &inventory, true, false, None, &[],
                            &mut cache, true, true, false, true, false, false,
                        );
                        end_y = rows.y;
                    });
                    textures.finish(&mut output);
                    (end_y, action, output.shapes)
                };
                let (end, _, _) = draw(0.0, &mut focus, None, false);
                assert!(end > viewport.bottom(), "long fixture must scroll at {scale}");
                let scroll_y = viewport.bottom() - end - 4.0 * scale;
                let (_, _, shapes) = draw(scroll_y, &mut focus, None, false);
                let hidden = ctx.read_response(qa_id("decky-hidden-footer")).expect("hidden footer").interact_rect;
                let disabled = ctx.read_response(qa_id("decky-disabled-footer")).expect("disabled footer").interact_rect;
                let text_rect = |label: &str| {
                    shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        (text.galley.text() == label)
                            .then(|| (egui::Rect::from_min_size(text.pos, text.galley.size()), shape.clip_rect))
                    }).expect("visible scan label")
                };
                let (skip, skip_clip) = text_rect(&skipped);
                let (tail, tail_clip) = text_rect(incomplete);
                assert!(hidden.bottom() <= disabled.top());
                assert!(disabled.bottom() <= skip.top() && skip.bottom() <= tail.top());
                assert!(skip_clip.contains_rect(skip) && tail_clip.contains_rect(tail));
                let refresh = qa_id("decky-refresh");
                let gear = qa_id("decky-manage");
                assert!((ctx.read_response(refresh).expect("sticky Refresh").interact_rect.top() - viewport.top()).abs() < 0.5);

                // The extra text adds body height, not actionable targets.
                focus.current = Some(refresh);
                assert_eq!(draw(scroll_y, &mut focus, None, true).1, PickerAction::Refresh);
                focus.current = Some(gear);
                assert_eq!(draw(scroll_y, &mut focus, None, true).1, PickerAction::Manage);
                focus.current = Some(qa_id("decky-hidden-footer"));
                let _ = draw(scroll_y, &mut focus, None, false);
                assert_eq!(draw(scroll_y, &mut focus, Some(Dir::Down), false).1, PickerAction::None);
                assert_eq!(focus.current, Some(qa_id("decky-disabled-footer")));
            }
        });
    }

    #[test]
    fn w92_cancelled_status_toast_is_suppressed_in_all_locales() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                assert!(!should_surface_status_toast(""));
                assert!(!should_surface_status_toast(t!("Cancelled")));
                assert!(!should_surface_status_toast("Cancelled"));
                assert!(!should_surface_status_toast("已取消"));
                assert!(should_surface_status_toast(t!("Synced to Aurora local shelf")));
                assert!(should_surface_status_toast(t!("Install decision sent to Decky Loader")));
            });
        }
    }

    #[test]
    fn w96_steam_decky_root_header_icons_and_plugin_rows_emit_exact_qa_focused_labels() {
        use super::super::super::focus::{Focus, Place};

        let plugin_names = [
            "Odin3 NPU Power",
            "Vela",
            "LSFG-VK + SGSR",
            "Armada Emulation",
            "Armada Control",
            "Armada Store",
            "Decky Clash ARM64",
            "Wine Cellar",
        ];
        let installed = Inventory {
            plugins: plugin_names.iter().map(|name| loaded_plugin(name)).collect(),
            ..Default::default()
        };

        for (lang, exp_refresh, exp_store, exp_manage) in [
            (i18n::Lang::SimplifiedChinese, "刷新", "商店", "管理插件"),
            (i18n::Lang::English, "Refresh", "Store", "Manage plugins"),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::default();
                let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(420.0, 720.0));
                let mut focus = Focus::default();
                let mut row_cache = std::collections::HashMap::new();

                crate::bigpicture::qa_state::begin_explicit_labels(true);
                paint::qa_begin_frame(true);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        ui.set_clip_rect(viewport);
                        focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut rows = DrawerRows {
                            ui,
                            theme: &theme,
                            focus: &mut focus,
                            clip: viewport,
                            span: egui::Rangef::new(0.0, 420.0),
                            y: 0.0,
                            s: 1.0,
                            active: true,
                            place: Place::Page,
                            open_style: false,
                        };
                        let _ = render_picker_body(false,
                            &mut rows,
                            &installed,
                            true,
                            false,
                            None,
                            &[],
                            &mut row_cache,
                            true,
                            true,
                            false,
                            true,
                            false,
                            false,
                        );
                    },
                );
                textures.finish(&mut out);

                // Every Decky root header icon button resolves to its exact localized QA label.
                for (key, expected) in [
                    ("decky-refresh", exp_refresh),
                    ("decky-store", exp_store),
                    ("decky-manage", exp_manage),
                ] {
                    let id = qa_id(key);
                    let rect = ctx.read_response(id).expect(key).interact_rect;
                    let label = crate::bigpicture::qa_state::lookup_explicit_label(Some(id), rect);
                    assert_eq!(label.as_deref(), Some(expected), "header icon {key} ({lang:?})");
                    assert_eq!(paint::qa_lookup_label(rect).as_deref(), Some(expected));
                }

                // Every Steam Decky plugin row resolves to its exact plugin.name.
                for plugin in &installed.plugins {
                    let id = plugin_id(plugin);
                    let rect = ctx.read_response(id).expect(&plugin.name).interact_rect;
                    let label = crate::bigpicture::qa_state::lookup_explicit_label(Some(id), rect);
                    assert_eq!(label.as_deref(), Some(plugin.name.as_str()), "plugin row {}", plugin.name);
                }

                paint::qa_begin_frame(false);
                crate::bigpicture::qa_state::begin_explicit_labels(false);
            });
        }
    }

    #[test]
    fn w97_steam_decky_header_backdrop_does_not_overpaint_preceding_p08_entry() {
        use super::super::super::focus::{Focus, Place};

        let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(420.0, 640.0));
        let theme = ui::Theme::default();
        let ctx = wave10_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();

        // 1. Unscrolled frame with preceding `p08-open` row (56px) above Steam Decky header:
        //    the `#0e141b` header backdrop MUST start at `header_y >= p08_rect.bottom()` and
        //    NEVER overpaint `p08-open`.
        let mut p08_rect = egui::Rect::NOTHING;
        let mut header_start_y = 0.0_f32;
        let mut body_clip_top = 0.0_f32;
        let mut back_rect = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            ui.set_clip_rect(viewport);
            focus.begin_drawer(ui, None, false, |_| false, false);
            let mut rows = DrawerRows {
                ui,
                theme: &theme,
                focus: &mut focus,
                clip: viewport,
                span: viewport.x_range().shrink(16.0),
                y: 0.0,
                s: 1.0,
                active: true,
                place: Place::Page,
                open_style: true,
            };
            p08_rect = rows.next_rect(56.0);
            let _ = rows.tile(qa_id("p08-open"), p08_rect);
            header_start_y = rows.y;
            let spec = SteamDeckyHeaderSpec {
                back_id: Some(qa_id("decky-back")),
                title: "Tech Collections",
                pill: "",
                actions: &[],
            };
            with_steam_decky_header(&mut rows, "w97-p08-header", spec, |body, _| {
                body_clip_top = body.clip.top();
            });
            // Read inside the pass before `end_pass()` swaps `this_pass` and `prev_pass`.
            back_rect = ui.ctx().read_response(qa_id("decky-back")).map(|r| r.interact_rect);
        });
        textures.finish(&mut out);

        assert!(header_start_y >= p08_rect.bottom());
        assert!((body_clip_top - (header_start_y + STEAM_DECKY_HEADER_TOTAL)).abs() < 0.5);
        let back_rect = back_rect.expect("decky-back");
        assert!(
            (back_rect.top() - header_start_y).abs() < 0.5,
            "unscrolled decky-back top {} must match header_y {}",
            back_rect.top(),
            header_start_y
        );
        for clipped in &out.shapes {
            if let egui::Shape::Rect(rect_shape) = &clipped.shape
                && rect_shape.fill == renderer::presentation::STEAM_CANVAS_BG
            {
                assert!(
                    !rect_shape.rect.intersects(p08_rect),
                    "header backdrop {:?} must not overpaint p08-open {:?}",
                    rect_shape.rect,
                    p08_rect
                );
                assert!(
                    (rect_shape.rect.top() - header_start_y).abs() < 0.5,
                    "header backdrop top {} must match header_y {}",
                    rect_shape.rect.top(),
                    header_start_y
                );
            }
        }

        // 2. Scrolled frame (`rows.y = -120.0`): sticky header still pins at `viewport.top()`.
        let mut sticky_back = None;
        let mut out_scrolled = ctx.run_ui(
            egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
            |ui| {
                ui.set_clip_rect(viewport);
                focus.begin_drawer(ui, None, false, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.0),
                    y: -120.0,
                    s: 1.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let spec = SteamDeckyHeaderSpec {
                    back_id: Some(qa_id("decky-back")),
                    title: "Tech Collections",
                    pill: "",
                    actions: &[],
                };
                with_steam_decky_header(&mut rows, "w97-p08-header-scrolled", spec, |_, _| {});
                sticky_back = ui.ctx().read_response(qa_id("decky-back")).map(|r| r.interact_rect);
            },
        );
        textures.finish(&mut out_scrolled);
        let sticky_back = sticky_back.expect("sticky decky-back");
        assert!(
            (sticky_back.top() - viewport.top()).abs() < 0.5,
            "sticky decky-back top {} must pin at viewport.top() {}",
            sticky_back.top(),
            viewport.top()
        );
        assert!(out_scrolled.shapes.iter().any(|s| matches!(
            &s.shape,
            egui::Shape::Rect(r)
                if r.fill == renderer::presentation::STEAM_CANVAS_BG
                    && (r.rect.top() - viewport.top()).abs() < 0.5
                    && (r.rect.bottom() - STEAM_DECKY_HEADER_TOTAL).abs() < 0.5
        )));
    }

    #[test]
    fn w97_p09b_qa_zip_staging_root_enforces_strict_isolation_and_nofollow() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let qa_dir = base.path().join("agy-qa-p09b");
        let evil_dir = base.path().join("agy-qa-p09b-evil");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&qa_dir).unwrap();
        std::fs::create_dir_all(&evil_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&qa_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let good_zip = qa_dir.join("agy-test-vela-iso-v1.zip");
        let vdf_inside_qa = qa_dir.join("localconfig.vdf");
        let evil_zip = evil_dir.join("evil.zip");
        std::fs::write(&good_zip, b"PK\x03\x04ok").unwrap();
        std::fs::write(&vdf_inside_qa, b"vdf").unwrap();
        std::fs::write(&evil_zip, b"PK\x03\x04evil").unwrap();

        let home_canon = std::fs::canonicalize(&home).unwrap();
        let qa_canon = native_modal::validate_qa_p09b_zip_root(&qa_dir).expect("valid qa dir");

        // Normal non-QA sessions never expose /tmp/agy-qa-p09b.
        if crate::bigpicture::qa_state::qa_state_target().is_none() {
            assert!(native_modal::qa_p09b_zip_root().is_none());
        }
        // Standard FilePicker scope (no extra_root) never permits qa_dir.
        assert!(native_modal::validate_scoped_path(&home_canon, &good_zip).is_none());

        // Scoped ZIP validation with verified extra_root accepts good_zip, blocks vdf/sibling/traversal.
        assert_eq!(
            native_modal::validate_scoped_path_with_extra_root(&home_canon, &good_zip, Some(&qa_canon)),
            Some(std::fs::canonicalize(&good_zip).unwrap())
        );
        assert!(native_modal::validate_scoped_path_with_extra_root(&home_canon, &vdf_inside_qa, Some(&qa_canon)).is_none());
        assert!(native_modal::validate_scoped_path_with_extra_root(&home_canon, &evil_zip, Some(&qa_canon)).is_none());
        assert!(native_modal::validate_scoped_path_with_extra_root(&home_canon, &qa_dir.join("../agy-qa-p09b-evil/evil.zip"), Some(&qa_canon)).is_none());

        // Blocked system paths and regular files are rejected as QA roots.
        assert!(native_modal::validate_qa_p09b_zip_root(&good_zip).is_none());
        assert!(native_modal::validate_qa_p09b_zip_root(std::path::Path::new("/etc")).is_none());
        assert!(native_modal::validate_qa_p09b_zip_root(std::path::Path::new("/run/vela-npu/power")).is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let qa_symlink = base.path().join("agy-qa-symlink");
            std::os::unix::fs::symlink(&qa_dir, &qa_symlink).unwrap();
            assert!(native_modal::validate_qa_p09b_zip_root(&qa_symlink).is_none());

            let inner_link = qa_dir.join("escape.zip");
            std::os::unix::fs::symlink(&evil_zip, &inner_link).unwrap();
            assert!(native_modal::validate_scoped_path_with_extra_root(&home_canon, &inner_link, Some(&qa_canon)).is_none());

            let sock = qa_dir.join("fake.zip");
            let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            assert!(native_modal::validate_scoped_path_with_extra_root(&home_canon, &sock, Some(&qa_canon)).is_none());

            // World-writable directory in /tmp is rejected.
            std::fs::set_permissions(&qa_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(native_modal::validate_qa_p09b_zip_root(&qa_dir).is_none());
            std::fs::set_permissions(&qa_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn manual_reconnect_resets_recoverable_plugin_backoff_preserving_source_health_guard_and_steam_yield() {
        use super::super::super::focus::{Focus, Place};

        let loader_target = "M30zuDeckyLoaderTarget";
        let renderer_target = "M30zuDeckyRendererTarget";
        let sibling = "M30zuDeckySibling";
        let source_target = "M30zuDeckySourceTarget";
        let quarantined = "M30zuDeckyQuarantined";

        // Ensure clean starting state for synthetic plugin names.
        for name in [loader_target, renderer_target, sibling, source_target, quarantined] {
            host::reset_verified_plugin_backoff(name);
            let _ = management::clear_plugin_quarantine(name);
        }

        // Quarantine one plugin through the real HealthGuard path.
        for _ in 0..health_guard::MAX_CRASHES {
            let _ = management::record_runtime_crash(quarantined);
        }
        assert!(!management::plugin_can_load(quarantined));
        assert!(management::plugin_is_quarantined(quarantined));

        // Inject recoverable faults + non-recoverable Fault::Source into PLUGIN_RECOVERY.
        host::record_plugin_fault_for_test(
            loader_target,
            host::RuntimeFault::Loader(Failure::Interrupted),
        );
        host::record_plugin_fault_for_test(renderer_target, host::RuntimeFault::Renderer);
        host::record_plugin_fault_for_test(source_target, host::RuntimeFault::Source);

        assert_eq!(
            host::check_plugin_attach_for_test(loader_target),
            Err(host::RuntimeFault::Loader(Failure::Busy))
        );
        assert_eq!(
            host::check_plugin_attach_for_test(renderer_target),
            Err(host::RuntimeFault::Loader(Failure::Busy))
        );
        assert_eq!(host::check_plugin_attach_for_test(sibling), Ok(()));
        assert_eq!(
            host::check_plugin_attach_for_test(source_target),
            Err(host::RuntimeFault::Source)
        );

        // Steam-reserved panel must never bypass YieldedToSteam or clear plugin backoffs.
        let mut steam_panel = Panel::default();
        steam_panel.snapshot = Some(Snapshot {
            local: Inventory {
                loader_installed: true,
                plugins: vec![loaded_plugin(loader_target), loaded_plugin(sibling)],
                ..Default::default()
            },
            runtime: Err(Failure::Steam),
        });
        let _ = steam_panel.recovery.record_failure(Failure::Steam, Instant::now());
        assert!(steam_panel.steam_reserved());
        assert_eq!(
            steam_panel.recovery.poll(Instant::now()),
            RecoveryDecision::YieldedToSteam
        );
        steam_panel.reset_reconnect_backoffs();
        assert_eq!(
            steam_panel.recovery.poll(Instant::now()),
            RecoveryDecision::YieldedToSteam
        );
        assert_eq!(
            host::check_plugin_attach_for_test(loader_target),
            Err(host::RuntimeFault::Loader(Failure::Busy))
        );
        assert_eq!(
            host::check_plugin_attach_for_test(renderer_target),
            Err(host::RuntimeFault::Loader(Failure::Busy))
        );

        // Verify headless detail view across zh-CN / English and 100% / 142% scales
        // with a single FrameTextures cache per Context.
        let detail_plugin = loaded_plugin(loader_target);
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::default();
                for scale in [1.0_f32, 1.42_f32] {
                    let viewport = egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(380.0 * scale, 640.0 * scale),
                    );
                    let mut focus = Focus::default();

                    // Under Failure::Steam, detail view must not offer Reconnect Decky.
                    let mut out_steam = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, true);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(12.0 * scale),
                                y: 0.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            assert!(details(&mut rows, &detail_plugin, Err(Failure::Steam), false).is_none());
                        },
                    );
                    textures.finish(&mut out_steam);
                    assert!(
                        !out_steam.shapes.iter().any(|shape| matches!(
                            &shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Reconnect Decky")
                        )),
                        "{lang:?} scale={scale}: Steam yield must not render Reconnect Decky"
                    );

                    // Under Failure::Interrupted, detail view renders Reconnect Decky without clipping.
                    let mut out_interrupted = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, true);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(12.0 * scale),
                                y: 0.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            assert!(
                                details(&mut rows, &detail_plugin, Err(Failure::Interrupted), false)
                                    .is_none()
                            );
                        },
                    );
                    textures.finish(&mut out_interrupted);
                    assert!(
                        out_interrupted.shapes.iter().any(|shape| matches!(
                            &shape.shape,
                            egui::Shape::Text(text)
                                if text.galley.text() == t!("Reconnect Decky") && !text.galley.elided
                        )),
                        "{lang:?} scale={scale}: missing or elided Reconnect Decky CTA"
                    );
                }
            });
        }

        // Trigger the manual reconnect backoff reset path (used by Host/Detail/Picker Reconnect Decky).
        let mut panel = Panel::default();
        panel.snapshot = Some(Snapshot {
            local: Inventory {
                loader_installed: true,
                plugins: vec![
                    loaded_plugin(loader_target),
                    loaded_plugin(renderer_target),
                    loaded_plugin(sibling),
                    loaded_plugin(source_target),
                    loaded_plugin(quarantined),
                ],
                ..Default::default()
            },
            runtime: Err(Failure::Interrupted),
        });
        let _ = panel.recovery.record_failure(Failure::Interrupted, Instant::now());
        panel.reset_reconnect_backoffs();

        assert_eq!(panel.recovery.poll(Instant::now()), RecoveryDecision::Ready);
        assert_eq!(host::check_plugin_attach_for_test(loader_target), Ok(()));
        assert_eq!(host::check_plugin_attach_for_test(renderer_target), Ok(()));
        assert_eq!(host::check_plugin_attach_for_test(sibling), Ok(()));
        assert_eq!(
            host::check_plugin_attach_for_test(source_target),
            Err(host::RuntimeFault::Source)
        );
        assert!(!management::plugin_can_load(quarantined));
        assert!(management::plugin_is_quarantined(quarantined));

        // Clean up global synthetic state.
        for name in [loader_target, renderer_target, sibling, source_target, quarantined] {
            host::reset_verified_plugin_backoff(name);
            let _ = management::clear_plugin_quarantine(name);
        }
    }

    #[test]
    fn m31m_manual_refresh_resets_backoff_and_auth_guard_while_auto_poll_keeps_backoff_and_steam_yield() {
        use super::super::super::focus::{Focus, Place};

        loader::reset_connect_backoff();
        let t0 = Instant::now();

        // 1. NotInstalled / Stopped: cooldown blocks auto/repeated probe as Busy;
        //    explicit Refresh clears CONNECT_BACKOFF and DisconnectRecovery.
        for (loader_installed, failure) in [(false, Failure::NoLoader), (true, Failure::NoLoader)] {
            let mut panel = Panel::default();
            panel.snapshot = Some(Snapshot {
                local: Inventory {
                    loader_installed,
                    ..Default::default()
                },
                runtime: Err(failure),
            });
            let _ = panel.recovery.record_failure(failure, t0);
            loader::standard::record_guarded_connect_outcome::<()>(&Err(failure), false, t0);
            assert_eq!(panel.recovery.poll(t0), RecoveryDecision::ManualRequired);
            assert_eq!(
                loader::standard::check_guarded_connect_backoff(t0 + Duration::from_millis(50)),
                Err(Failure::Busy)
            );

            panel.reset_manual_refresh_backoffs();
            assert_eq!(panel.recovery.poll(t0), RecoveryDecision::Ready);
            assert_eq!(
                loader::standard::check_guarded_connect_backoff(t0 + Duration::from_millis(50)),
                Ok(())
            );
        }

        // 2. Steam hard yield: automatic poll stays YieldedToSteam (even after late Interrupted),
        //    while explicit Refresh clears cooldown + yield so user can re-probe after exiting Steam
        //    and subsequent transient Interrupted can schedule bounded auto-retry.
        let mut steam_panel = Panel::default();
        steam_panel.snapshot = Some(Snapshot {
            local: Inventory {
                loader_installed: true,
                ..Default::default()
            },
            runtime: Err(Failure::Steam),
        });
        assert_eq!(steam_panel.recovery.record_failure(Failure::Steam, t0), None);
        assert_eq!(steam_panel.recovery.record_failure(Failure::Interrupted, t0 + Duration::from_millis(10)), None);
        assert_eq!(steam_panel.recovery.poll(t0 + Duration::from_secs(10)), RecoveryDecision::YieldedToSteam);
        loader::standard::record_guarded_connect_outcome::<()>(&Err(Failure::Steam), false, t0);
        assert_eq!(
            loader::standard::check_guarded_connect_backoff(t0 + Duration::from_millis(50)),
            Err(Failure::Steam)
        );

        steam_panel.reset_manual_refresh_backoffs();
        assert_eq!(steam_panel.recovery.poll(t0 + Duration::from_millis(50)), RecoveryDecision::Ready);
        assert_eq!(
            loader::standard::check_guarded_connect_backoff(t0 + Duration::from_millis(50)),
            Ok(())
        );
        // Transient disconnect after Steam exited now schedules bounded auto-recovery (Wait -> RetryNow).
        let auto_delay = steam_panel
            .recovery
            .record_failure(Failure::Interrupted, t0 + Duration::from_millis(50))
            .expect("post-Steam transient disconnect must schedule bounded auto-retry");
        assert!(matches!(
            steam_panel.recovery.poll(t0 + Duration::from_millis(60)),
            RecoveryDecision::Wait { .. }
        ));
        assert!(matches!(
            steam_panel.recovery.poll(t0 + Duration::from_millis(50) + auto_delay),
            RecoveryDecision::RetryNow { .. }
        ));

        // 3. Auth / NotDeckyService 30s circuit trips on 2 failures; explicit Refresh resets both.
        for auth_err in [Failure::Auth, Failure::NotDeckyService] {
            let mut auth_panel = Panel::default();
            auth_panel.snapshot = Some(Snapshot {
                local: Inventory {
                    loader_installed: true,
                    ..Default::default()
                },
                runtime: Err(auth_err),
            });
            let _ = auth_panel.recovery.record_failure(auth_err, t0);
            loader::standard::record_guarded_connect_outcome::<()>(&Err(auth_err), false, t0);
            let t1 = t0 + loader::BACKOFF_BASE;
            assert_eq!(loader::standard::check_guarded_connect_backoff(t1), Ok(()));
            loader::standard::record_guarded_connect_outcome::<()>(&Err(auth_err), false, t1);
            assert_eq!(
                loader::standard::check_guarded_connect_backoff(t1 + Duration::from_secs(15)),
                Err(auth_err)
            );
            assert_eq!(auth_panel.recovery.poll(t1), RecoveryDecision::ManualRequired);

            auth_panel.reset_manual_refresh_backoffs();
            assert_eq!(auth_panel.recovery.poll(t1), RecoveryDecision::Ready);
            assert_eq!(
                loader::standard::check_guarded_connect_backoff(t1 + Duration::from_secs(1)),
                Ok(())
            );
        }

        // 4. Headless picker verification across zh-CN / English and 100% / 142%:
        //    NotInstalled offers Refresh (no Reconnect); Steam offers Refresh (no Reconnect).
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::default();
                for scale in [1.0_f32, 1.42_f32] {
                    let viewport = egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(380.0 * scale, 640.0 * scale),
                    );
                    let mut focus = Focus::default();
                    let mut cache = std::collections::HashMap::new();
                    let inv_not_installed = Inventory {
                        loader_installed: false,
                        ..Default::default()
                    };
                    let mut panel = Panel::default();
                    panel.snapshot = Some(Snapshot {
                        local: Inventory {
                            loader_installed: false,
                            ..Default::default()
                        },
                        runtime: Err(Failure::NoLoader),
                    });
                    let notice = panel.picker_status_notice(&inv_not_installed);
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(12.0 * scale),
                                y: 0.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let _ = render_picker_body(
                                true,
                                &mut rows,
                                &inv_not_installed,
                                false,
                                false,
                                notice,
                                &[],
                                &mut cache,
                                true,
                                false,
                                false,
                                true,
                                false,
                                false,
                            );
                        },
                    );
                    textures.finish(&mut out);
                    assert!(
                        out.shapes.iter().any(|shape| matches!(
                            &shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Refresh")
                        )),
                        "{lang:?} scale={scale}: NotInstalled must render Refresh CTA"
                    );
                    assert!(
                        !out.shapes.iter().any(|shape| matches!(
                            &shape.shape,
                            egui::Shape::Text(text) if text.galley.text() == t!("Reconnect Decky")
                        )),
                        "{lang:?} scale={scale}: NotInstalled must not render Reconnect Decky"
                    );
                }
            });
        }

        loader::reset_connect_backoff();
    }

    #[test]
    fn m31m_details_compat_display_and_loader_version_notice_distinguish_format_from_folder() {
        use super::super::super::focus::{Focus, Place};
        use std::ffi::OsStr;

        let default_mode = grants::ConsentMode::from_setting(None);
        let strict_mode = grants::ConsentMode::from_setting(Some(OsStr::new("1")));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = wave10_test_context();
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::default();
                let version_changed_text = error_text(Failure::Version);
                let folder_unverified_text = t!("The local Decky plugin folder could not be verified.");
                let loader_version_bad_text = t!("Loader did not report a usable version.");

                // 1. Details view: api_version None / 4 / strict-3 / missing package.json version
                //    must report incompatibility/metadata error instead of "version changed".
                let api_none = Plugin {
                    name: "CompatNone".into(),
                    version: Some("1.0.0".into()),
                    api_version: None,
                    root: false,
                    status: Status::Loaded,
                    loaded_version: Some("1.0.0".into()),
                };
                let api_4 = Plugin {
                    name: "CompatV4".into(),
                    api_version: Some(4),
                    ..api_none.clone()
                };
                let api_3 = Plugin {
                    name: "CompatV3".into(),
                    api_version: Some(3),
                    ..api_none.clone()
                };
                let missing_pkg = Plugin {
                    name: "MissingPkg".into(),
                    version: None,
                    api_version: Some(1),
                    loaded_version: Some("1.0.0".into()),
                    ..api_none.clone()
                };
                let genuine_mismatch = Plugin {
                    name: "VersionChanged".into(),
                    version: Some("1.0.0".into()),
                    api_version: Some(1),
                    loaded_version: Some("1.1.0".into()),
                    ..api_none.clone()
                };

                assert_eq!(detail_unready_notice(&api_3, default_mode), None);
                assert_ne!(
                    detail_unready_notice(&api_3, strict_mode).as_deref(),
                    Some(version_changed_text)
                );
                assert!(detail_unready_notice(&api_3, strict_mode).is_some());

                for scale in [1.0_f32, 1.42_f32] {
                    let viewport = egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(380.0 * scale, 640.0 * scale),
                    );
                    let mut focus = Focus::default();

                    for (plugin, mode, expect_text, forbid_version_changed) in [
                        (&api_none, default_mode, t!("Unsupported"), true),
                        (&api_4, default_mode, t!("Unsupported"), true),
                        (&api_3, strict_mode, t!("Unsupported"), true),
                        (&missing_pkg, default_mode, t!("Installed version unknown."), true),
                        (&genuine_mismatch, default_mode, version_changed_text, false),
                    ] {
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(viewport),
                                ..Default::default()
                            },
                            |ui| {
                                focus.begin_drawer(ui, None, false, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui,
                                    theme: &theme,
                                    focus: &mut focus,
                                    clip: viewport,
                                    span: viewport.x_range().shrink(12.0 * scale),
                                    y: 0.0,
                                    s: scale,
                                    active: true,
                                    place: Place::Page,
                                    open_style: true,
                                };
                                assert!(details_for(&mut rows, plugin, Ok(()), false, mode).is_none());
                            },
                        );
                        textures.finish(&mut out);
                        let rendered: Vec<String> = out
                            .shapes
                            .iter()
                            .filter_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                                _ => None,
                            })
                            .collect();
                        assert!(
                            rendered.iter().any(|text| text.contains(expect_text)),
                            "{lang:?} scale={scale} plugin={}: expected {expect_text:?} in {rendered:?}",
                            plugin.name
                        );
                        if forbid_version_changed {
                            assert!(
                                !rendered.iter().any(|text| text == version_changed_text),
                                "{lang:?} scale={scale} plugin={}: incompatible plugin must not claim version changed: {rendered:?}",
                                plugin.name
                            );
                        }
                    }

                    // 2. Picker Failure::Version notice:
                    //    aux.picker_install.is_some() => Loader version incompatible (NOT local folder error);
                    //    aux.picker_install.is_none() => local folder verification error.
                    let inv = Inventory {
                        loader_installed: true,
                        ..Default::default()
                    };
                    let mut verified_folder_panel = Panel::default();
                    verified_folder_panel.snapshot = Some(Snapshot {
                        local: Inventory {
                            loader_installed: true,
                            ..Default::default()
                        },
                        runtime: Err(Failure::Version),
                    });
                    verified_folder_panel.aux.picker_install = Some(scoped_picker_root(11, 22));
                    let loader_notice = verified_folder_panel.picker_status_notice(&inv);
                    assert_eq!(loader_notice, Some(loader_version_bad_text));
                    assert_ne!(loader_notice, Some(folder_unverified_text));

                    let mut unverified_folder_panel = Panel::default();
                    unverified_folder_panel.snapshot = Some(Snapshot {
                        local: Inventory {
                            loader_installed: true,
                            ..Default::default()
                        },
                        runtime: Err(Failure::Version),
                    });
                    unverified_folder_panel.aux.picker_install = None;
                    let folder_notice = unverified_folder_panel.picker_status_notice(&inv);
                    assert_eq!(folder_notice, Some(folder_unverified_text));

                    let mut cache = std::collections::HashMap::new();
                    let mut out_picker = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(12.0 * scale),
                                y: 0.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let _ = render_picker_body(
                                false,
                                &mut rows,
                                &inv,
                                false,
                                false,
                                loader_notice,
                                &[],
                                &mut cache,
                                true,
                                false,
                                false,
                                true,
                                false,
                                false,
                            );
                        },
                    );
                    textures.finish(&mut out_picker);
                    let picker_texts: Vec<String> = out_picker
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                    assert!(
                        picker_texts.iter().any(|text| text == loader_version_bad_text),
                        "{lang:?} scale={scale}: expected Loader version notice in {picker_texts:?}"
                    );
                    assert!(
                        !picker_texts.iter().any(|text| text == folder_unverified_text),
                        "{lang:?} scale={scale}: verified local folder must not show folder error: {picker_texts:?}"
                    );
                }
            });
        }
    }
}
