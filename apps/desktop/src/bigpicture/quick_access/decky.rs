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
mod redaction;
mod renderer;
mod services;
pub(crate) mod theme_bridge;

use super::{DrawerRows, Frame, SectionState, paint, qa_id};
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
    cfg!(target_arch = "aarch64") && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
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
}

#[derive(Default)]
pub(super) struct Panel {
    snapshot: Option<Snapshot>,
    aux: PanelAux,
    management: management::Management,
    recovery: DisconnectRecovery,
    pending: Option<(Receiver<(Snapshot, PanelAux)>, JoinHandle<()>)>,
    detail: Option<(usize, Option<Id>, SectionState)>,
    collection_disclosure: Option<CollectionDisclosure>,
    host: Option<host::Host>,
    native_modals: native_modal::NativeModalHub,
    status_toast: Option<(&'static str, Instant)>,
    lock_screen_active: bool,
    fixture: bool,
    #[cfg(target_arch = "aarch64")]
    revoked: bool,
    bound: Option<(crate::bigpicture::Playback, Option<u32>, model::SteamId, bool)>,
}

struct Snapshot {
    local: Inventory,
    runtime: Result<(), Failure>,
}

pub(super) enum Navigation {
    Open(usize),
    Manage,
    Focus(&'static str),
    Back,
    Reconnect,
}

fn ready(p: &Plugin) -> bool {
    p.status == Status::Loaded
        && p.version.is_some()
        && p.loaded_version == p.version
        && matches!(p.api_version, Some(0 | 1 | 2))
        && (!loader::standard::HostSafetyPolicy::is_npu_plugin(&p.name)
            || (p.api_version == Some(1)
                && p.version.as_deref() == Some(loader::standard::HostSafetyPolicy::NPU_AUDITED_VERSION)))
}

type BoundScope = (crate::bigpicture::Playback, Option<u32>, model::SteamId, bool);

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
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Panel {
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

    pub(super) fn plugin_counts(&self) -> super::perf_status::DeckyPluginsStatus {
        let Some(snapshot) = &self.snapshot else {
            return super::perf_status::DeckyPluginsStatus::Unavailable;
        };
        if snapshot.local.unavailable {
            return super::perf_status::DeckyPluginsStatus::Unavailable;
        }
        let total = snapshot.local.plugins.len();
        if snapshot.runtime.is_ok() {
            let active = snapshot.local.plugins.iter().filter(|p| p.status == Status::Loaded).count();
            super::perf_status::DeckyPluginsStatus::Verified { active, total }
        } else {
            super::perf_status::DeckyPluginsStatus::InstalledLocal { installed: total }
        }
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
        self.management.close();
        self.native_modals.cancel_all();
        self.status_toast = None;
        self.detail = None;
        self.collection_disclosure = None;
        self.host = None;
        self.bound = None;
        self.fixture = false;
        if let Some((_, handle)) = self.pending.take() {
            handle.abort();
        }
    }

    pub(super) fn set_lock_screen_active(&mut self, active: bool) {
        self.lock_screen_active = active;
    }

    pub(super) fn has_always_render_host(&self) -> bool {
        self.detail.is_some()
            && !self.management.is_open()
            && self.host.as_ref().is_some_and(host::Host::always_render)
    }

    pub(super) fn pause_or_cancel(&mut self) {
        if self.has_always_render_host() {
            if let Some(host) = self.host.as_mut() {
                host.pause();
            }
            if let Some((_, handle)) = self.pending.take() {
                handle.abort();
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
        if focused && self.bound.is_none_or(|previous| previous == current) {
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
            for plugin in &mut snapshot.local.plugins {
                plugin.status = Status::Unknown;
                plugin.loaded_version = None;
            }
        }
        let saved_order = f.app.prefs.decky_plugin_order.clone();
        let (tx, rx) = mpsc::channel();
        let isolated = std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");
        let task = f.app._rt.spawn(async move {
            let (mut local, aux) = tokio::task::spawn_blocking(|| {
                let inv = Inventory::scan();
                let (perf_store, _) =
                    client::perf_profile::load_from_path(&client::perf_profile::default_profiles_path());
                let armada_tweaks_active = client::perf_profile::read_armada_tweaks_active(None);
                let rollback_versions = management::scan_rollback_versions();
                (
                    inv,
                    PanelAux {
                        perf_store,
                        armada_tweaks_active,
                        rollback_versions,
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
            let runtime = if isolated {
                Err(Failure::NoLoader)
            } else {
                loader::manage::inspect()
                    .await
                    .map(|state| management::apply_to_picker(&mut local, &state, &saved_order))
            };
            if runtime.is_err() && !saved_order.is_empty() {
                local.apply_order(&saved_order);
            }
            if tx.send((Snapshot { local, runtime }, aux)).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((rx, task));
    }

    fn manual_reconnect(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        self.recovery.on_manual_reconnect();
        loader::reset_connect_backoff();
        self.start(f, ctx.clone());
        ctx.request_repaint();
    }

    fn collect(&mut self) {
        let Some((rx, _)) = &self.pending else {
            return;
        };
        let (snapshot, aux) = match rx.try_recv() {
            Ok(pair) => pair,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                let local = match self.snapshot.take() {
                    Some(mut prev) => {
                        for p in &mut prev.local.plugins {
                            p.status = Status::Unknown;
                            p.loaded_version = None;
                        }
                        prev.local
                    }
                    None => Inventory {
                        unavailable: true,
                        ..Default::default()
                    },
                };
                (
                    Snapshot {
                        local,
                        runtime: Err(Failure::Interrupted),
                    },
                    PanelAux::default(),
                )
            }
        };
        match snapshot.runtime {
            Ok(()) => self.recovery.on_connected(),
            Err(failure) => {
                let _ = self.recovery.record_failure(failure, Instant::now());
            }
        }
        update_cached_plugin_names(&snapshot.local, snapshot.runtime.is_ok());
        self.aux = aux;
        self.snapshot = Some(snapshot);
        self.pending = None;
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &mut Frame<'_>,
        target: crate::bigpicture::Playback,
        detail_game: Option<u32>,
        context_ready: bool,
    ) -> Option<Navigation> {
        let current = (
            target,
            detail_game,
            f.app.state.steam_id,
            f.app.state.phase == client::state::Phase::LoggedIn,
        );
        let active_skin = rows
            .ui
            .ctx()
            .data(|d| {
                d.get_temp::<crate::bigpicture::steam_skin_switch::ActiveSkin>(Id::unique("aurora_active_skin"))
            })
            .unwrap_or_default();
        let ui_scale_pct = if f.app.prefs.bigpicture_scale.is_finite() && f.app.prefs.bigpicture_scale > 0.0 {
            (f.app.prefs.bigpicture_scale * 100.0).round().clamp(100.0, 150.0) as u8
        } else {
            100
        };
        let live_theme_css = theme_bridge::DeckyVisualPrefs::from_active_skin(
            active_skin,
            f.app.prefs.bigpicture_instant_menus,
            f.app.prefs.fps_high_contrast,
            ui_scale_pct,
        )
        .render_css_variables();
        let live_lock_screen = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<bool>(Id::unique(native_modal::LOCK_SCREEN_CTX_KEY)))
            .unwrap_or(self.lock_screen_active);
        rows.ui.ctx().data_mut(|d| {
            d.insert_temp(Id::unique(native_modal::HUB_CTX_KEY), self.native_modals.clone());
            d.insert_temp(Id::unique(native_modal::LIVE_THEME_CTX_KEY), live_theme_css.clone());
            d.insert_temp(Id::unique(native_modal::LIVE_LOCK_CTX_KEY), live_lock_screen);
        });
        if let Some(msg) = self.native_modals.take_status_toast() {
            self.status_toast = Some((msg, Instant::now() + Duration::from_secs(4)));
        }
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
            return self.management.show(rows, f);
        }
        let returning = self.management.sync_picker(&mut self.snapshot, &f.app.prefs.decky_plugin_order);
        if returning {
            if let Some(snapshot) = &self.snapshot {
                update_cached_plugin_names(&snapshot.local, snapshot.runtime.is_ok());
            }
            rows.ui.ctx().request_repaint();
        }
        self.collect();
        if self.snapshot.is_none() && self.pending.is_none() && rows.active {
            self.start(f, rows.ui.ctx().clone());
        }
        if !context_ready && self.detail.is_some() {
            return Some(Navigation::Back);
        }
        if let Some((index, expected, _)) = &self.detail {
            let Some(snapshot) = self.snapshot.as_ref() else {
                return Some(Navigation::Back);
            };
            let Some(plugin) = snapshot.local.plugins.get(*index).filter(|p| Some(plugin_id(p)) == *expected) else {
                return Some(Navigation::Back);
            };
            if self.fixture || (snapshot.runtime.is_ok() && ready(plugin)) {
                if reconcile_bound_scope(&mut self.bound, current) {
                    return Some(Navigation::Back);
                }
                if !self.fixture && !management::plugin_can_load(&plugin.name) {
                    if self.host.take().is_some() {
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
                            && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1"),
                    );
                }
                if self.host.is_none() && rows.active {
                    let logged_in = f.app.state.phase == client::state::Phase::LoggedIn;
                    let isolated = self.fixture || f.app.demo;
                    let owner = f.app.state.steam_id;
                    if needs_collection_disclosure(plugin, owner, logged_in, isolated)
                        && self.collection_disclosure.is_none()
                    {
                        self.bound = Some(current);
                        return collection_disclosure_sheet(rows, plugin, owner, &mut self.collection_disclosure);
                    }
                    self.bound = Some(current);
                    let mut info = if self.fixture {
                        serde_json::json!({"language":"schinese","apps":[],"game":null})
                    } else {
                        context::snapshot(f, target, detail_game)
                    };
                    if let Some(obj) = info.as_object_mut() {
                        obj.insert("themeCss".to_owned(), serde_json::Value::String(live_theme_css.clone()));
                        obj.insert("lockScreenActive".to_owned(), serde_json::Value::Bool(live_lock_screen));
                    }
                    // Consume the one-view native collection disclosure decision
                    // (strictly read-only on Aurora's local Shelf; zero Steam VDF writes).
                    let decision = self.collection_disclosure.take();
                    let disclosure = match &decision {
                        Some(CollectionDisclosure::Allow { owner, name, version }) => {
                            Some((*owner, name.as_str(), version.as_str()))
                        }
                        _ => None,
                    };
                    self.host = Some(host::Host::start(f, rows, plugin, info, self.fixture, disclosure));
                }
                if let Some(h) = self.host.as_mut() {
                    if rows.active {
                        h.resume();
                    }
                    h.drain_ui_actions(f);
                    if self.native_modals.has_active() {
                        return self.native_modals.show(rows);
                    }
                    if let Some((toast, _)) = self.status_toast {
                        rows.note(toast);
                    }
                    let nav = h.show(rows, plugin);
                    if matches!(nav, Some(Navigation::Reconnect)) {
                        self.native_modals.cancel_all();
                        self.host = None;
                        self.manual_reconnect(f, rows.ui.ctx().clone());
                        return Some(Navigation::Back);
                    }
                    return nav;
                }
                return None;
            }
            if self.host.take().is_some() {
                return Some(Navigation::Focus("decky-back"));
            }
            let nav = details(rows, plugin, snapshot.runtime);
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
        if self.pending.is_some() || self.snapshot.is_none() {
            rows.heading(t!("Decky"));
            rows.note(t!("Checking installed plugins and Decky Loader…"));
            if let Some(snapshot) = self.snapshot.as_ref()
                && context_ready
                && !snapshot.local.unavailable
            {
                for (i, plugin) in snapshot.local.plugins.iter().enumerate() {
                    if plugin_row(rows, plugin) && !returning {
                        self.bound = Some(current);
                        return Some(Navigation::Open(i));
                    }
                }
            }
            return None;
        }
        let active_app = match target {
            crate::bigpicture::Playback::Steam(id) if id != 0 => Some(id),
            crate::bigpicture::Playback::Shortcut { profile: Some(id), .. } if id != 0 => Some(id),
            _ => detail_game.filter(|&id| id != 0),
        };
        let launch_options = context::read_launch_options(f, active_app);
        rows.ui.ctx().data_mut(|d| {
            d.insert_temp(
                Id::unique(super::perf_profile::ACTIVE_LAUNCH_OPTIONS_CTX_KEY),
                (active_app, launch_options.clone()),
            );
        });
        let snapshot = self.snapshot.as_ref()?;
        let installed = &snapshot.local;
        let recoverable_failure = snapshot.runtime.err().filter(|&err| is_recoverable_failure(err));
        if let Some(version) = installed.version.as_deref() {
            rows.heading(&t!("Decky Loader {version}", version = version));
        } else {
            rows.heading("Decky Loader");
        }
        if let Some(notice) = self.status_notice() {
            rows.note(notice);
        }
        if !installed.unavailable && !self.fixture {
            let active_plugins = collect_active_plugin_names(installed, snapshot.runtime.is_ok());
            let active_profile = rows
                .ui
                .ctx()
                .data(|d| {
                    d.get_temp::<client::perf_profile::PerformanceProfile>(Id::unique(
                        super::perf_profile::ACTIVE_PERF_PROFILE_CTX_KEY,
                    ))
                })
                .unwrap_or_else(|| self.aux.perf_store.active_profile(active_app));
            let notices = client::perf_profile::evaluate_plugin_overlaps(&client::perf_profile::PluginOverlapInput {
                active_plugins: &active_plugins,
                launch_options: launch_options.as_deref(),
                env: None,
                profile: active_profile,
                armada_tweaks_active: self.aux.armada_tweaks_active,
            });
            super::perf_profile::render_conflict_banners(rows, &notices);
        }
        if recoverable_failure.is_some()
            && !self.steam_reserved()
            && reconnect_button(rows, qa_id("decky-reconnect"))
            && !returning
        {
            self.manual_reconnect(f, rows.ui.ctx().clone());
            return None;
        }
        if installed.unavailable {
            if snapshot.runtime.is_ok() {
                rows.note(t!("Cannot read the local Decky plugins folder."));
            }
        } else if installed.plugins.is_empty() && installed.unreadable == 0 {
            rows.note(if snapshot.runtime.is_ok() {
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
        let value = if installed.unavailable {
            t!("Unknown").to_owned()
        } else if snapshot.runtime.is_ok() {
            let loaded = installed.plugins.iter().filter(|p| p.status == Status::Loaded).count();
            t!("{n} visible · {loaded} loaded", n = count, loaded = loaded)
        } else {
            t!("{n} installed", n = count)
        };
        if rows.button(qa_id("decky-refresh"), icons::REFRESH, t!("Refresh"), &value, false) && !returning {
            self.start(f, rows.ui.ctx().clone());
            rows.ui.ctx().request_repaint();
            return None;
        }
        if installed.hidden_count > 0 {
            rows.note(t!("Show hidden plugins in Manage plugins"));
        }
        let manage_badge = if installed.hidden_count > 0 {
            t!("Hidden: {count}", count = installed.hidden_count)
        } else {
            String::new()
        };
        if dedicated_session()
            && !self.fixture
            && !self.steam_reserved()
            && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
            && rows.button(qa_id("decky-manage"), icons::GEAR, t!("Manage plugins"), &manage_badge, false)
            && !returning
        {
            self.bound = Some(current);
            return Some(Navigation::Manage);
        }
        if !context_ready {
            rows.note(t!("Loading…"));
            return None;
        }
        for (i, plugin) in installed.plugins.iter().enumerate() {
            if plugin_row(rows, plugin) && !returning {
                self.bound = Some(current);
                return Some(Navigation::Open(i));
            }
        }
        None
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn open_demo_plugin(&mut self, section: &mut SectionState) -> bool {
        if self.detail.is_some() || self.management.is_open() || self.host.is_some()
            || !self.snapshot.as_ref().is_some_and(|s| {
                matches!(s.local.plugins.as_slice(), [item] if item.name == "Aurora Probe" && item.status == Status::Unknown
                && item.version.as_deref()==Some("1.0.0") && !item.root && item.api_version==Some(1))
            })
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
    pub(super) fn input(&mut self, p: super::Press) -> bool {
        if self.native_modals.has_active() {
            if p == super::Press::B {
                self.native_modals.cancel_active();
                return true;
            }
            return false;
        }
        self.host.as_mut().is_some_and(|h| h.input(p))
    }
    pub(super) fn editing(&self) -> bool {
        self.host.as_ref().is_some_and(host::Host::editing)
    }
    pub(super) fn keyboard(&mut self, ui: &egui::Ui, screen: egui::Rect, s: f32, t: &ui::Theme, now: f64) {
        if let Some(h) = self.host.as_mut().filter(|h| h.editing()) {
            h.keyboard(ui, screen, s, t, now);
        }
    }

    pub(super) fn in_subpage(&self) -> bool {
        self.management.is_open() || self.detail.is_some()
    }

    pub(super) fn subpage_default_focus(&self) -> Option<Id> {
        if self.management.is_open() {
            Some(self.management.default_focus())
        } else if self.detail.is_some() {
            Some(qa_id("decky-back"))
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(super) fn enter_manage_for_test(&mut self, section: &mut SectionState) {
        self.management.open(section);
    }

    #[cfg(test)]
    pub(super) fn enter_grants_for_test(&mut self, owner: u64, section: &mut SectionState) {
        self.management.enter_grants_for_test(owner, section);
    }

    pub(super) fn navigate(&mut self, action: Navigation, section: &mut SectionState) {
        match action {
            Navigation::Manage => {
                if self.host.is_none()
                    && self.pending.is_none()
                    && !self.fixture
                    && !self.steam_reserved()
                    && dedicated_session()
                    && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
                {
                    if let Some((_, _, list)) = self.detail.take() {
                        *section = list;
                        self.collection_disclosure = None;
                        self.bound = None;
                    }
                    self.management.open(section);
                }
            }
            Navigation::Open(i) => {
                if self.management.is_open() || self.detail.is_some() || self.host.is_some() {
                    return;
                }
                // Capture the touch target even if controller focus was on another row.
                let expected = self.snapshot.as_ref().and_then(|s| s.local.plugins.get(i)).map(plugin_id);
                self.detail = Some((i, expected, std::mem::take(section)));
                section.focus.current = Some(qa_id("decky-back"));
                section.focus.by_pointer = false;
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
        if self.management.back(section) {
            if !self.management.is_open() {
                self.bound = None;
            }
            return true;
        }
        if let Some((_, expected, list)) = self.detail.take() {
            self.native_modals.cancel_all();
            self.collection_disclosure = None;
            self.host = None;
            self.bound = None;
            self.fixture = false;
            *section = list;
            if let Some(id) = expected {
                let exists = self.snapshot.as_ref().is_some_and(|s| s.local.plugins.iter().any(|p| plugin_id(p) == id));
                section.focus.current = Some(if exists { id } else { qa_id("decky-refresh") });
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

fn plugin_id(plugin: &Plugin) -> Id {
    Id::unique(("bp-qa-decky", &plugin.name))
}

fn plugin_row(rows: &mut DrawerRows<'_>, plugin: &Plugin) -> bool {
    let r = rows.next_rect(70.0);
    let hit = rows.tile(plugin_id(plugin), r);
    if r.intersects(rows.clip) {
        let s = rows.s;
        let p = rows.ui.painter();
        let quarantined = management::plugin_is_quarantined(&plugin.name);
        let label = if quarantined {
            t!("Quarantined")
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
            icons::CARET_RIGHT,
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
    if let Some(notice) = management::plugin_quarantine_notice(&plugin.name)
        && i18n::language() == i18n::Lang::SimplifiedChinese
    {
        rows.note(notice);
    }
    rows.note(&t!(
        "This plugin exited abnormally {crashes} times recently ({timeouts} RPC timeouts) and was quarantined to protect the handheld UI.",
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

fn details(rows: &mut DrawerRows<'_>, plugin: &Plugin, runtime: Result<(), Failure>) -> Option<Navigation> {
    if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
        return Some(Navigation::Back);
    }
    rows.heading(&plugin.name);
    let version = plugin.version.as_deref().unwrap_or_else(|| t!("Unknown"));
    rows.note(&t!("Installed version {version}", version = version));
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
        if is_recoverable_failure(reason) && reconnect_button(rows, qa_id("decky-detail-reconnect")) {
            return Some(Navigation::Reconnect);
        }
    }
    if plugin.status == Status::Loaded && !ready(plugin) {
        rows.note(error_text(Failure::Version));
    }
    None
}

pub(super) mod native_modal {
    use super::{DrawerRows, Navigation, qa_id, reconnect_button_logical_height, services};
    use super::loader::standard::HostSafetyPolicy;
    use egui::Id;
    use i18n::t;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;
    use ui::icons;

    pub(super) const HUB_CTX_KEY: &str = "aurora_decky_modal_hub";
    pub(super) const LIVE_THEME_CTX_KEY: &str = "aurora_decky_live_theme_css";
    pub(super) const LIVE_LOCK_CTX_KEY: &str = "aurora_decky_live_lock_screen";
    pub(super) const LOCK_SCREEN_CTX_KEY: &str = "aurora_lock_screen_active";
    pub(super) const CANCEL_BUTTON_KEY: &str = "decky-modal-cancel";
    const MAX_PICKER_ENTRIES: usize = 128;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct PickerEntry {
        pub name: String,
        pub path: PathBuf,
        pub is_dir: bool,
    }

    pub(super) enum NativeModalKind {
        FilePicker {
            plugin_name: String,
            req: services::FilePickerRequest,
            current_dir: PathBuf,
            home_root: PathBuf,
            entries: Vec<PickerEntry>,
        },
        CollectionSync {
            plugin_name: String,
            name: String,
            appid_count: usize,
        },
        DeckyBackendCall {
            plugin_name: String,
            route: String,
            args_preview: String,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum NativeModalOutcome {
        FilePicked { path: String, realpath: String },
        Confirmed,
        Cancelled,
    }

    struct PendingModal {
        view_token: u64,
        kind: NativeModalKind,
        reply: oneshot::Sender<NativeModalOutcome>,
    }

    #[derive(Default)]
    struct HubState {
        pending: Option<PendingModal>,
        focused_view: Option<u64>,
        status_toast: Option<&'static str>,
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
            if state.pending.is_some() {
                return None;
            }
            let (tx, rx) = oneshot::channel();
            state.pending = Some(PendingModal {
                view_token,
                kind,
                reply: tx,
            });
            state.focused_view = None;
            Some(rx)
        }

        pub(super) fn cancel_for_view(&self, view_token: u64) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.pending.as_ref().is_some_and(|p| p.view_token == view_token)
                && let Some(pending) = state.pending.take()
            {
                let _ = pending.reply.send(NativeModalOutcome::Cancelled);
                state.focused_view = None;
            }
        }

        pub(super) fn cancel_all(&self) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pending) = state.pending.take() {
                let _ = pending.reply.send(NativeModalOutcome::Cancelled);
            }
            state.focused_view = None;
        }

        pub(super) fn cancel_active(&self) {
            self.cancel_all();
        }

        pub(super) fn has_active(&self) -> bool {
            let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.is_some()
        }

        pub(super) fn set_status_toast(&self, msg: &'static str) {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.status_toast = Some(msg);
        }

        pub(super) fn take_status_toast(&self) -> Option<&'static str> {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.status_toast.take()
        }

        #[cfg(test)]
        pub(super) fn default_focus_key(&self) -> &'static str {
            CANCEL_BUTTON_KEY
        }

        pub(super) fn show(&self, rows: &mut DrawerRows<'_>) -> Option<Navigation> {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut *guard;
            let pending = state.pending.as_mut()?;
            if state.focused_view != Some(pending.view_token) {
                state.focused_view = Some(pending.view_token);
                return Some(Navigation::Focus(CANCEL_BUTTON_KEY));
            }

            let mut resolved: Option<NativeModalOutcome> = None;
            let mut navigate_dir: Option<PathBuf> = None;

            match &mut pending.kind {
                NativeModalKind::FilePicker {
                    plugin_name,
                    req,
                    current_dir,
                    home_root,
                    entries,
                } => {
                    rows.heading(t!("Select file or folder"));
                    rows.note(plugin_name);
                    rows.note(&current_dir.display().to_string());

                    // Cancel-default button is ALWAYS rendered first and receives default focus.
                    if modal_row_button(rows, qa_id(CANCEL_BUTTON_KEY), icons::BACK, t!("Cancel"), "", false) {
                        resolved = Some(NativeModalOutcome::Cancelled);
                    }

                    let folder_flag = if req.include_folders || req.selection_type == 1 {
                        t!("Include folders")
                    } else {
                        ""
                    };
                    if !folder_flag.is_empty() {
                        rows.note(folder_flag);
                    }

                    if current_dir != home_root
                        && let Some(parent) = current_dir.parent()
                        && parent.starts_with(home_root.as_path())
                        && modal_row_button(rows, qa_id("decky-picker-up"), icons::ARROW_LEFT, "..", "", false)
                    {
                        navigate_dir = Some(parent.to_path_buf());
                    }

                    if (req.include_folders || req.selection_type == 1)
                        && modal_row_button(
                            rows,
                            qa_id("decky-picker-select-dir"),
                            icons::CHECK,
                            t!("Include folders"),
                            &current_dir
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("~"),
                            false,
                        )
                        && let Some(canonical) = validate_scoped_path(home_root, current_dir)
                    {
                        let path_str = canonical.to_string_lossy().into_owned();
                        resolved = Some(NativeModalOutcome::FilePicked {
                            path: path_str.clone(),
                            realpath: path_str,
                        });
                    }

                    for (idx, entry) in entries.iter().enumerate() {
                        let icon = if entry.is_dir { icons::FOLDER } else { icons::NOTE };
                        let id = qa_id("decky-picker-entry").with(idx);
                        if modal_row_button(rows, id, icon, &entry.name, "", false) {
                            if entry.is_dir {
                                if req.selection_type == 1 {
                                    if let Some(canonical) = validate_scoped_path(home_root, &entry.path) {
                                        let path_str = canonical.to_string_lossy().into_owned();
                                        resolved = Some(NativeModalOutcome::FilePicked {
                                            path: path_str.clone(),
                                            realpath: path_str,
                                        });
                                    }
                                } else {
                                    navigate_dir = Some(entry.path.clone());
                                }
                            } else if let Some(canonical) = validate_scoped_path(home_root, &entry.path) {
                                let path_str = canonical.to_string_lossy().into_owned();
                                resolved = Some(NativeModalOutcome::FilePicked {
                                    path: path_str.clone(),
                                    realpath: path_str,
                                });
                            }
                        }
                    }

                    if let Some(next_dir) = navigate_dir
                        && let Some(valid_dir) = validate_scoped_dir(home_root, &next_dir)
                    {
                        *entries = list_scoped_entries(home_root, &valid_dir, req);
                        *current_dir = valid_dir;
                        rows.ui.ctx().request_repaint();
                    }
                }
                NativeModalKind::CollectionSync {
                    plugin_name,
                    name,
                    appid_count,
                } => {
                    rows.heading(t!("Allow plugin to sync collections to Aurora local shelves?"));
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
                        qa_id("decky-modal-confirm-sync"),
                        icons::CHECK,
                        t!("Allow local sync"),
                        "",
                        false,
                    ) {
                        resolved = Some(NativeModalOutcome::Confirmed);
                    }
                }
                NativeModalKind::DeckyBackendCall {
                    plugin_name,
                    route,
                    args_preview,
                } => {
                    rows.heading(t!("Allow plugin to invoke Decky Loader management action?"));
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
                        qa_id("decky-modal-confirm-backend"),
                        icons::CHECK,
                        t!("Allow once"),
                        "",
                        false,
                    ) {
                        resolved = Some(NativeModalOutcome::Confirmed);
                    }
                }
            }

            if let Some(outcome) = resolved
                && let Some(finished) = state.pending.take()
            {
                let _ = finished.reply.send(outcome);
                state.focused_view = None;
                rows.ui.ctx().request_repaint();
            }
            None
        }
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

    pub(super) fn is_blocked_picker_path(path: &Path) -> bool {
        let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if HostSafetyPolicy::is_forbidden_write_path(&normalized) {
            return true;
        }
        normalized.contains("/.local/share/steam/config")
            || normalized.ends_with("/.local/share/steam/config")
            || normalized.contains("/.steam/steam/config")
            || normalized.ends_with("/.steam/steam/config")
            || normalized.contains("/run/vela-npu/power")
            || normalized.ends_with("/libraryfolders.vdf")
            || normalized.ends_with("/loginusers.vdf")
    }

    pub(super) fn validate_scoped_path(home_root: &Path, candidate: &Path) -> Option<PathBuf> {
        let raw = candidate.to_string_lossy();
        if raw.is_empty() || raw.chars().any(char::is_control) || raw.contains("..") {
            return None;
        }
        if is_blocked_picker_path(candidate) {
            return None;
        }
        let meta = std::fs::symlink_metadata(candidate).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        let canonical = std::fs::canonicalize(candidate).ok()?;
        if !canonical.starts_with(home_root) || is_blocked_picker_path(&canonical) {
            return None;
        }
        Some(canonical)
    }

    pub(super) fn validate_scoped_dir(home_root: &Path, candidate: &Path) -> Option<PathBuf> {
        let canonical = validate_scoped_path(home_root, candidate)?;
        canonical.is_dir().then_some(canonical)
    }

    fn matches_simple_pattern(name: &str, pattern: &str) -> bool {
        let trimmed = pattern.trim();
        if trimmed.is_empty() || trimmed == ".*" || trimmed == "*" {
            return true;
        }
        let lower_name = name.to_ascii_lowercase();
        let lower_pat = trimmed.to_ascii_lowercase();
        // Support common Decky fileRegex patterns like `\.ya?ml$`, `\.zip$`, `\.json$`, or plain substrings.
        if let Some(ext_pat) = lower_pat.strip_prefix("\\.").and_then(|s| s.strip_suffix('$')) {
            if ext_pat == "ya?ml" {
                return lower_name.ends_with(".yaml") || lower_name.ends_with(".yml");
            }
            if ext_pat.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                return lower_name.ends_with(&format!(".{ext_pat}"));
            }
        }
        let clean = lower_pat.trim_start_matches('^').trim_end_matches('$').replace("\\.", ".");
        lower_name.contains(&clean)
    }

    pub(super) fn list_scoped_entries(
        home_root: &Path,
        dir: &Path,
        req: &services::FilePickerRequest,
    ) -> Vec<PickerEntry> {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for item in read_dir.flatten() {
            if entries.len() >= MAX_PICKER_ENTRIES {
                break;
            }
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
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
            let Some(canonical) = validate_scoped_path(home_root, &path) else {
                continue;
            };
            let is_dir = ft.is_dir();
            if is_dir {
                if req.include_folders || req.include_files || req.selection_type == 1 {
                    entries.push(PickerEntry {
                        name,
                        path: canonical,
                        is_dir: true,
                    });
                }
            } else if req.include_files && req.selection_type == 0 {
                let ext_ok = req.valid_file_extensions.is_empty()
                    || req.allow_all_files
                    || req.valid_file_extensions.iter().any(|ext| {
                        let clean = ext.trim_start_matches('.');
                        !clean.is_empty()
                            && canonical
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case(clean))
                    });
                let regex_ok = req
                    .file_regex
                    .as_deref()
                    .is_none_or(|pat| matches_simple_pattern(&name, pat));
                if ext_ok && regex_ok {
                    entries.push(PickerEntry {
                        name,
                        path: canonical,
                        is_dir: false,
                    });
                }
            }
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_matching_enabled_modules_can_open() {
        let mut p = Plugin {
            name: "Any new name".into(),
            version: Some("1".into()),
            loaded_version: Some("1".into()),
            status: Status::Loaded,
            root: false,
            api_version: Some(1),
        };
        assert!(ready(&p));
        for state in [Status::Unknown, Status::Disabled, Status::Missing] {
            p.status = state;
            assert!(!ready(&p));
        }
        p.status = Status::Loaded;
        p.api_version = None;
        assert!(!ready(&p));
        p.api_version = Some(0);
        assert!(ready(&p));
        p.api_version = Some(2);
        assert!(ready(&p));
        p.api_version = Some(3);
        assert!(!ready(&p));
        p.api_version = Some(1);
        p.loaded_version = Some("2".into());
        assert!(!ready(&p));
        p.loaded_version = None;
        p.version = None;
        assert!(!ready(&p));

        // Odin3 NPU Power stays strictly pinned to audited API 1 / version 0.1.1.
        let mut npu = Plugin {
            name: "Odin3 NPU Power".into(),
            version: Some("0.1.1".into()),
            loaded_version: Some("0.1.1".into()),
            status: Status::Loaded,
            root: true,
            api_version: Some(1),
        };
        assert!(ready(&npu));
        npu.api_version = Some(2);
        assert!(!ready(&npu));
        npu.api_version = Some(1);
        npu.version = Some("0.1.2".into());
        npu.loaded_version = Some("0.1.2".into());
        assert!(!ready(&npu));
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
    fn collection_disclosure_gates_only_non_root_non_npu_plugins() {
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

    #[test]
    fn plugin_return_tracks_the_touched_row_or_refresh_after_removal() {
        let first = loaded_plugin("First");
        let second = loaded_plugin("Second");
        let second_id = plugin_id(&second);
        let mut section = SectionState::default();
        section.focus.current = Some(plugin_id(&first));
        section.scroll.pos = 50.0;
        let mut panel = Panel::default();
        panel.snapshot = Some(Snapshot {
            local: Inventory { plugins: vec![first, second], ..Default::default() },
            runtime: Ok(()),
        });
        panel.navigate(Navigation::Open(1), &mut section);
        panel.navigate(Navigation::Open(0), &mut section);
        assert_eq!(section.focus.current, Some(qa_id("decky-back")));
        assert!(panel.back(&mut section));
        assert_eq!(section.focus.current, Some(second_id));
        assert_eq!(section.scroll.pos, 50.0);
        panel.navigate(Navigation::Open(1), &mut section);
        panel.snapshot.as_mut().unwrap().local.plugins.pop();
        assert!(panel.back(&mut section));
        assert_eq!(section.focus.current, Some(qa_id("decky-refresh")));
        panel.navigate(Navigation::Open(0), &mut section);
        panel.cancel();
        assert!(panel.detail.is_none());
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
}
