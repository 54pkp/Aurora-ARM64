//! Starting installed games through the user's windowless Steam host by default.
//! The official client remains available for compatibility. When Steam is
//! unavailable, compatible games can still use Aurora's steamclient or start
//! without Steam features.

use model::{AppId, OwnedApp};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    /// Steam features come from Aurora's own steamclient.
    Aurora,
    /// Runs through the official Steam client. `anti_cheat` names the reason.
    OfficialSteam { anti_cheat: String },
    /// Runs on a headless instance of the user's own Steam engine.
    HeadlessHost { steam_drm: bool },
    /// Starts without Steam features; `reason` says why.
    NoSteam { reason: String },
}

impl LaunchMode {
    /// Keep Aurora's Cloud and Workshop sync for ordinary games on the host.
    pub(crate) fn uses_aurora_sync(&self) -> bool {
        !matches!(self, Self::OfficialSteam { .. } | Self::HeadlessHost { steam_drm: true })
    }

    /// Check before preparing a game. The spawn paths repeat this check on
    /// the very options they use, even if a caller bypasses the session.
    pub(crate) fn validate_saved_options(&self, args: &LaunchArgs) -> Result<(), String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(entry) = &args.detail_entry
            && (self != &entry.mode || !matches!(self, Self::Aurora | Self::NoSteam { .. })) {
            return Err(DETAIL_CHOICE_STALE.into());
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if crate::store::qa_play_active() {
            if self != &Self::Aurora { return Err(odin_launch::PRIVATE_PLAY.into()); }
            return odin_launch::private_options(&args.user, &args.prepared_options()?, !args.connect.trim().is_empty());
        }
        if STANDALONE_ARM && matches!(self, Self::NoSteam { .. } | Self::Aurora) {
            args.prepared_options()?;
        }
        Ok(())
    }
}

/// How Play will start this game. Reads the install folder (anti-cheat
/// files, the executable's bitness), so callers should cache it.
pub fn mode(app: &OwnedApp, install_dir: &Path) -> LaunchMode {
    mode_for_launch(app, install_dir, 0)
}

pub(crate) fn mode_for_launch(app: &OwnedApp, install_dir: &Path, controller: u8) -> LaunchMode {
    mode_with_host(app, install_dir, controller, headless_host_available() && !official_steam_open())
}

pub(crate) fn mode_with_host(app: &OwnedApp, install_dir: &Path, controller: u8, host_ready: bool) -> LaunchMode {
    // The card has a descriptive fallback. The actual launch instead keeps
    // errors separate from a valid game which needs no Steam features.
    checked_mode_with_host(app, install_dir, controller, host_ready).unwrap_or_else(|reason| LaunchMode::NoSteam { reason })
}

pub(crate) fn checked_mode_for_launch(
    app: &OwnedApp, install_dir: &Path, controller: u8, online: bool,
) -> Result<LaunchMode, String> {
    // In private QA Play, reject every other AppID before probing the
    // install or external host. Keep the existing post-plan revalidation.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if crate::store::qa_play_active() && odin_launch::private_play_root(app.app_id)?.is_none() {
        return Err(odin_launch::PRIVATE_PLAY.into());
    }
    let mode = checked_mode_with_host(app, install_dir, controller, online && headless_host_available() && !official_steam_open())?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if odin_launch::private_play_root(app.app_id)?.is_some() && mode != LaunchMode::Aurora {
        return Err(odin_launch::PRIVATE_PLAY.into());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(mode, LaunchMode::OfficialSteam { .. } | LaunchMode::HeadlessHost { .. })
        && runtime_config::required_wine_version(app.app_id).map_err(|_| wine_version::DENIED)?.is_some() {
        // Keep anti-cheat protection; never hand the constraint to an unverifiable external host.
        return Err(wine_version::DENIED.into());
    }
    Ok(mode)
}

fn checked_mode_with_host(
    app: &OwnedApp, install_dir: &Path, controller: u8, host_ready: bool,
) -> Result<LaunchMode, String> {
    // The Linux ARM64 package is a standalone client. Do not let an old
    // helper left next to an upgraded executable re-enable the Valve host.
    let host_ready = host_ready && !STANDALONE_ARM;
    #[cfg(not(windows))]
    let force_official = prefer_official();
    #[cfg(windows)]
    let force_official = false;

    // Resolve one plan per check so a disappearing mount or tool cannot
    // change the result into an official-client handoff on the second read.
    #[cfg(not(windows))]
    let plan = linux::plan(app, install_dir);
    #[cfg(not(windows))]
    let executable = plan.as_ref().ok().map(|p| p.exe(install_dir)).filter(|path| path.is_file());
    #[cfg(windows)]
    let executable = executable(app, install_dir).filter(|path| path.is_file());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if executable.is_none() {
        return Err(plan.err().unwrap_or_else(|| odin_launch::GAME_FILE.into()));
    }
    let use_host = host_ready && !force_official && executable.is_some();
    let ac = match inspect_anti_cheat(app, install_dir) {
        Ok(result) => result,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Err(_) => return Err(odin_launch::LIBRARY.into()),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Err(_) => Some(UNKNOWN_ANTI_CHEAT.into()),
    };
    if !use_host {
        if let Some(ac) = ac {
            return Ok(LaunchMode::OfficialSteam { anti_cheat: ac });
        }
    }
    let steam_drm = steam_drm_marked(app.app_id) || executable.is_some_and(|exe| has_steam_drm(&exe));
    if use_host {
        // Demand-driven hybrid routing (without OfficialSteam):
        // Keep HeadlessHost as default when no controller translation/custom
        // layout is needed, or whenever Steam DRM or anti-cheat requires Valve's
        // engine (those launches use our external OS virtual gamepad instead).
        // For non-DRM, non-anti-cheat Windows/Proton games that actively need
        // Steam Input translation or custom bindings, route to Aurora's
        // steamclient so ISteamInput + layouts + XInput SHM run natively.
        if !steam_drm && ac.is_none() && needs_aurora_input_route(app.app_id, controller) {
            #[cfg(windows)]
            if windows_mode(app, install_dir) == LaunchMode::Aurora {
                return Ok(LaunchMode::Aurora);
            }
            #[cfg(not(windows))]
            if let Ok(p) = &plan
                && linux::client_dll(p, install_dir).is_some()
            {
                return Ok(LaunchMode::Aurora);
            }
        }
        return Ok(LaunchMode::HeadlessHost { steam_drm });
    }
    if steam_drm {
        return Ok(LaunchMode::OfficialSteam { anti_cheat: STEAM_DRM.into() });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !force_official && let Ok(p) = &plan && !p.uses_proton() {
        odin_native::check(&p.exe(install_dir))?;
    }
    #[cfg(not(windows))]
    return linux_non_host_mode(
        plan,
        install_dir,
        STANDALONE_ARM,
        force_official,
        std::env::var_os("STEAMINRUST_PROTON_CLIENT").as_deref(),
        |is64| {
            if STANDALONE_ARM && (steam_drm || ac.is_some() || !arm_guest_steamclient_enabled()) {
                return None;
            }
            steamclient_dll(is64).or_else(|| {
                (STANDALONE_ARM && !steam_drm && ac.is_none())
                    .then(|| runtime_config::verified_arm_guest_dll(app.app_id, is64))
                    .flatten()
            })
        },
    );
    #[cfg(windows)]
    return Ok(windows_mode(app, install_dir));
}

#[cfg(not(windows))]
fn linux_non_host_mode(
    plan: Result<linux::Plan, String>,
    install_dir: &Path,
    standalone_arm: bool,
    force_official: bool,
    proton_client_env: Option<&std::ffi::OsStr>,
    resolve_dll: impl FnOnce(bool) -> Option<PathBuf>,
) -> Result<LaunchMode, String> {
    if force_official && !standalone_arm {
        return Ok(LaunchMode::OfficialSteam { anti_cheat: "Steam for Linux".into() });
    }
    match plan {
        Ok(p) if linux::client_dll_with(&p, install_dir, proton_client_env, resolve_dll).is_some() => {
            Ok(LaunchMode::Aurora)
        }
        Ok(p) => Ok(LaunchMode::NoSteam { reason: p.describe() }),
        Err(e) if standalone_arm || proton_preflight::missing_compat_tool_name(&e).is_some()
            || e == odin_launch::MISSING_TOOL || e == odin_launch::MISSING_GLOBAL => Err(e),
        Err(_) => Ok(LaunchMode::OfficialSteam { anti_cheat: "Steam for Linux".into() }),
    }
}

// Both the picked-volume preflight and a later conflict resume must carry the
// same ordinary no-handoff reason when the original installation disappears.
const SELECTED_LIBRARY_CHANGED: &str = "Storage changed. Select the library again.";

/// Classify an ordinary local/environment launch error into a `G02a` diagnostic
/// that never requests an official Steam handoff or starts the official client.
pub fn diagnose_ordinary_launch_error(error: &str) -> runtime_config::LaunchFailureDiagnostic {
    if error == SELECTED_LIBRARY_CHANGED {
        return runtime_config::LaunchFailureDiagnostic::ordinary(
            runtime_config::OrdinaryLaunchFault::UnmountedLibraryOrManifest, error,
            "Reconnect the same SD card or library drive and select the installed copy again.",
        );
    }
    // These are local preflight results, not a reason to repair or recreate a prefix.
    // Give a targeted first check instead of the generic "reconnect the drive" hint.
    let recovery = if error.starts_with("This compatibility tool needs x86 translation on ARM64.") {
        Some("Check the FEX/binfmt registration for the target architecture or select an installed ARM64-native tool.")
    } else if error.starts_with("This ARM64 compatibility tool cannot run on this x86-64 Linux host.") {
        Some("Select an installed x86-64 compatibility tool for this host.")
    } else {
        None
    };
    if let Some(recovery) = recovery {
        return runtime_config::LaunchFailureDiagnostic::ordinary(
            runtime_config::OrdinaryLaunchFault::MissingCompatTool, error, recovery,
        );
    }
    #[cfg(not(windows))]
    {
        odin_launch::diagnose_launch_error(error)
    }
    #[cfg(windows)]
    {
        runtime_config::classify_launch_error_core(error)
    }
}

/// Build an actionable offline-launch diagnostic (`G02a.04`) with clear
/// localized troubleshooting guidance and no official Steam DRM handoff.
pub fn offline_launch_prompt(app_name: &str) -> runtime_config::LaunchFailureDiagnostic {
    let name = app_name.trim();
    let msg = if name.is_empty() {
        "当前处于离线模式，无法连接所需网络服务。普通本地启动不会切到官方 Steam。".to_string()
    } else {
        format!("当前处于离线模式，《{name}》所需的网络服务不可用。普通本地启动不会切到官方 Steam。")
    };
    runtime_config::LaunchFailureDiagnostic::ordinary(
        runtime_config::OrdinaryLaunchFault::OfflineUnavailable,
        msg,
        "请检查网络连接后重试，或在离线模式下启动支持纯本地运行的游戏。",
    )
}

/// Build an actionable stale/missing compatibility-preference diagnostic (`G02a.06`)
/// without falsely requesting an official Steam DRM handoff.
///
/// Uses the pre-contracted English message template so desktop UI layers can
/// translate it cleanly via `i18n` without coupling `client` to `i18n`.
pub fn stale_compat_preference_prompt(saved_tool: Option<&str>) -> runtime_config::LaunchFailureDiagnostic {
    let cleaned = saved_tool
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control));
    match cleaned {
        Some(tool) => runtime_config::LaunchFailureDiagnostic::ordinary(
            runtime_config::OrdinaryLaunchFault::MissingCompatTool,
            format!(
                "Saved compatibility tool {tool} is no longer installed. Reset to automatic selection or choose another tool."
            ),
            "Reset compatibility preference",
        ),
        None => runtime_config::LaunchFailureDiagnostic::ordinary(
            runtime_config::OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            "The saved compatibility preference is invalid or stale. Reset to automatic selection or choose another tool.",
            "Reset compatibility preference",
        ),
    }
}

/// Reset Aurora's local per-game compatibility tool preference back to automatic
/// selection (`None`). Never writes to Steam's `config.vdf` or any Steam VDF.
pub fn reset_compat_preference(app_id: AppId) -> std::io::Result<runtime_config::AppRuntimeConfig> {
    runtime_config::reset_compat_preference(app_id)
}

/// Format an ordinary `G02a` launch diagnostic into clear Chinese troubleshooting
/// guidance for UI surfaces.
pub fn localized_launch_guidance_zh(diag: &runtime_config::LaunchFailureDiagnostic) -> String {
    use runtime_config::OrdinaryLaunchFault;
    match diag.fault {
        OrdinaryLaunchFault::OfflineUnavailable => {
            "当前处于离线状态，所需网络服务不可用。普通本地启动不会切到官方 Steam，请检查网络连接后重试，或选择支持离线运行的游戏。".into()
        }
        OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions if diag.message.contains("引号") => {
            "非 Steam 启动参数的引号或空字符无效。请使用成对的引号分组参数，中文不用转义。".into()
        }
        OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions => {
            "已保存的兼容性或启动偏好已失效。普通启动错误不会切到官方 Steam，请打开「属性 → 兼容性」重新选择有效的已安装平台或 Proton 版本。".into()
        }
        OrdinaryLaunchFault::MissingCompatTool => {
            "所选的 Proton 兼容工具不可用或已被移除。请确认游戏库/SD 卡已挂载，或在「属性 → 兼容性」中选择其他已安装的 Proton 版本。".into()
        }
        OrdinaryLaunchFault::UnmountedLibraryOrManifest => {
            "游戏库目录或清单不可用。请检查存储设备或 SD 卡连接后，在本地库中验证游戏文件完整性。".into()
        }
        OrdinaryLaunchFault::MissingExecutable => {
            "未找到游戏可执行文件或工作目录无效。请检查安装目录权限并验证游戏文件完整性。".into()
        }
        OrdinaryLaunchFault::UnavailablePrefix => {
            "Proton 前缀目录不可用或无写入权限。请检查存储空间与目录权限后重试。".into()
        }
        OrdinaryLaunchFault::ExternalUrlOrNonDrmError => {
            "无法打开该外部链接或非 DRM 启动目标。请检查链接地址与本地应用设置，Aurora 不会静默启动官方 Steam。".into()
        }
    }
}

/// Whether this launch actively needs controller translation / Steam Input
/// (non-Xbox enabled pad connected, custom layout chosen, or per-game Enable).
pub(crate) fn needs_aurora_input_route(app_id: AppId, controller: u8) -> bool {
    let eff = crate::pads::effective_controller_override(app_id, controller);
    let families = crate::pads::settings().families;
    let has_custom = crate::input_config::app_binding(app_id) != crate::input_config::BindingChoice::Auto;
    let summary = crate::pads::connected_summary();
    summary.needs_translation(eff, &families, has_custom)
}

/// Windows: our steamclient DLL when it can serve the game.
#[cfg(windows)]
fn windows_mode(app: &OwnedApp, install_dir: &Path) -> LaunchMode {
    let Some(exe) = executable(app, install_dir) else {
        return LaunchMode::NoSteam { reason: "no launch option for this system".into() };
    };
    if !exe.is_file() {
        return LaunchMode::NoSteam { reason: "game file not found".into() };
    }
    match pe_is_64bit(&exe) {
        Some(is64) => {
            if steamclient_dll(is64).is_none() {
                return LaunchMode::NoSteam {
                    reason: if is64 { "steamclient.dll not found next to Aurora" } else { "steamclient32.dll (for 32-bit games) not found next to Aurora" }.into(),
                };
            }
        }
        // Script launchers (e.g. start-tModLoader.bat) spawn the real PE binary;
        // swap_begin_both registers both 64-bit and 32-bit DLLs in the registry.
        None => {
            if steamclient_dll(true).is_none() && steamclient_dll(false).is_none() {
                return LaunchMode::NoSteam { reason: "steamclient.dll not found next to Aurora".into() };
            }
        }
    }
    LaunchMode::Aurora
}

/// What [`mode_cached`] remembers.
static MODE_CACHE: Mutex<Option<std::collections::HashMap<(AppId, PathBuf), (Instant, LaunchMode)>>> = Mutex::new(None);
/// Games whose mode is being worked out in the background.
static MODE_PENDING: Mutex<Option<std::collections::HashSet<(AppId, PathBuf)>>> = Mutex::new(None);
/// How long a remembered mode counts as current.
const MODE_FRESH: Duration = Duration::from_secs(60);
const MAX_MODE_WORKERS: usize = 4;
static ACTIVE_MODE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct ModeWorkerLease;
impl ModeWorkerLease {
    fn acquire() -> Option<Self> {
        use std::sync::atomic::Ordering;
        let prev=ACTIVE_MODE_WORKERS.fetch_add(1,Ordering::AcqRel);
        if prev>=MAX_MODE_WORKERS {
            ACTIVE_MODE_WORKERS.fetch_sub(1,Ordering::AcqRel);
            None
        } else {Some(Self)}
    }
}
impl Drop for ModeWorkerLease {
    fn drop(&mut self) { ACTIVE_MODE_WORKERS.fetch_sub(1,std::sync::atomic::Ordering::AcqRel); }
}

fn mode_lookup(key: &(AppId, PathBuf)) -> Option<(bool, LaunchMode)> {
    let cache = MODE_CACHE.lock().unwrap();
    cache.as_ref()?.get(key).map(|(at, m)| (at.elapsed() < MODE_FRESH, m.clone()))
}

fn mode_store(key: (AppId, PathBuf), m: LaunchMode) {
    MODE_CACHE.lock().unwrap().get_or_insert_with(Default::default).insert(key, (Instant::now(), m));
}

/// Work the mode out on a background thread (once at a time per game,
/// capped at a small number of concurrent refresh threads).
fn mode_refresh(app: &OwnedApp, install_dir: &Path) {
    let key = (app.app_id, install_dir.to_path_buf());
    let Some(lease)=ModeWorkerLease::acquire() else {return;};
    if !MODE_PENDING.lock().unwrap().get_or_insert_with(Default::default).insert(key.clone()) {
        return;
    }
    let (owned, k) = (app.clone(), key.clone());
    let spawned = std::thread::Builder::new().name("launch-mode".into()).spawn(move || {
        let _lease=lease;
        let m = mode(&owned, &k.1);
        mode_store(k.clone(), m);
        MODE_PENDING.lock().unwrap().get_or_insert_with(Default::default).remove(&k);
    });
    if spawned.is_err() {
        MODE_PENDING.lock().unwrap().get_or_insert_with(Default::default).remove(&key);
    }
}

/// [`mode`], remembered: a stale answer is returned at once and refreshed in
/// the background. Only the very first ask for a game waits for it.
pub fn mode_cached(app: &OwnedApp, install_dir: &Path) -> LaunchMode {
    let key = (app.app_id, install_dir.to_path_buf());
    match mode_lookup(&key) {
        Some((fresh, m)) => {
            if !fresh {
                mode_refresh(app, install_dir);
            }
            m
        }
        None => {
            let m = mode(app, install_dir);
            mode_store(key, m.clone());
            m
        }
    }
}

/// [`mode_cached`] for UI drawn every frame: never waits (reading the install
/// folder can take tens of milliseconds); `None` until the first answer is in.
pub fn mode_peek(app: &OwnedApp, install_dir: &Path) -> Option<LaunchMode> {
    let found = mode_lookup(&(app.app_id, install_dir.to_path_buf()));
    if !found.as_ref().is_some_and(|(fresh, _)| *fresh) {
        mode_refresh(app, install_dir);
    }
    found.map(|(_, m)| m)
}

// Current-copy previews use an isolated, read-only observation. mode_peek
// deliberately still returns stale data for its unrelated legacy callers.
mod detail_preview {
    use super::*;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    use local::odin_storage::{self, LibraryId, StorageError};
    use std::sync::{Arc,Weak};
    use std::sync::atomic::{AtomicBool,Ordering};

    const FRESH:Duration=Duration::from_secs(8);
    #[derive(Clone,Debug,PartialEq,Eq)]
    struct Request {
        app:AppId,
        root:PathBuf,
        path:PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        volume: LibraryId,
        prefs: u64,
        offer_reset: bool,
    }

    #[derive(Clone)]
    pub(super) struct Observation {
        at: Instant,
        pub(super) mode: LaunchMode,
        pub(super) reset_pin: Option<String>,
    }

    impl Observation {
        pub(super) fn valid_until(&self) -> Instant {
            self.at + FRESH
        }
    }

    #[derive(Default)]
    struct Cell {
        pending: AtomicBool,
        result: Mutex<Option<Observation>>,
    }
    impl Cell {
        fn fresh(&self, now: Instant) -> Option<Observation> {
            self.result.lock().ok()?.as_ref()
                .filter(|observation| observation.at <= now && now < observation.valid_until())
                .cloned()
        }
    }
    struct Entry {
        visit:Weak<()>,
        request:Request,
        cell:Arc<Cell>,
    }
    #[derive(Default)]
    struct Entries(Vec<Entry>);
    impl Entries {
        fn cell_for(&mut self,visit:&Arc<()>,request:&Request)->Arc<Cell>{
            let weak=Arc::downgrade(visit);
            self.0.retain(|entry|entry.visit.strong_count()!=0
                && (!entry.visit.ptr_eq(&weak)||entry.request==*request));
            if let Some(entry)=self.0.iter().find(|entry|entry.visit.ptr_eq(&weak)&&entry.request==*request) {
                return entry.cell.clone();
            }
            let cell=Arc::new(Cell::default());
            self.0.push(Entry{visit:weak,request:request.clone(),cell:cell.clone()});
            cell
        }
    }
    static CACHE:Mutex<Entries>=Mutex::new(Entries(Vec::new()));

    struct Pending {
        cell:Arc<Cell>,
        _lease:ModeWorkerLease,
    }
    impl Drop for Pending {
        fn drop(&mut self){self.cell.pending.store(false,Ordering::Release);}
    }

    fn still_current(req:&Request,visit:&Weak<()>)->bool {
        visit.strong_count()!=0 && crate::preferences_revision()==req.prefs
    }

    // No probing or filesystem scan on the UI thread. The paired LocalState
    // identity is additionally checked against the live mount inside the
    // read-only worker both before and after the existing mode inspection.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn copy_matches(req:&Request)->Result<(),StorageError> {
        if odin_storage::scanned_library(&req.root)?!=req.volume {
            return Err(StorageError::LibraryChanged);
        }
        req.volume.check_launch(&req.path)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn unavailable(error:StorageError)->LaunchMode {
        let reason=match error {
            StorageError::LibraryChanged=>"Storage changed. Select the library again.",
            StorageError::Unavailable|StorageError::GameMissing|StorageError::UnsafeDirectory=>
                "The game folder or library manifest is unavailable.",
            _=>"The selected game copy or compatibility tool is unavailable.",
        };
        LaunchMode::NoSteam{reason:reason.into()}
    }

    // A global/default missing-tool diagnostic uses the same message format.
    // It must not make the per-game Reset row actionable.
    fn matching_reset_pin(mode: &LaunchMode, pin: Option<String>) -> Option<String> {
        let LaunchMode::NoSteam { reason } = mode else { return None; };
        let reported = super::proton_preflight::missing_compat_tool_name(reason)?;
        pin.filter(|pin| pin.as_str() == reported)
    }

    pub(super) fn peek(
        app: &OwnedApp,
        root: &Path,
        dir: &Path,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: &LibraryId,
        visit: &Arc<()>,
        offer_reset: bool,
    ) -> Option<Observation> {
        if app.app_id == 0 || root.as_os_str().is_empty() || dir.as_os_str().is_empty() { return None; }
        let req = Request {
            app: app.app_id, root: root.to_owned(), path: dir.to_owned(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            volume: volume.clone(),
            prefs: crate::preferences_revision(), offer_reset,
        };
        let cell = CACHE.lock().ok()?.cell_for(visit, &req);
        if let Some(found) = cell.fresh(Instant::now()) {
            return (crate::preferences_revision() == req.prefs).then_some(found);
        }
        // Share the existing bounded preview worker budget, never wait for a
        // result or retain a queue of closures when the previous view retires.
        if cell.pending.load(Ordering::Acquire){return None;}
        let lease=ModeWorkerLease::acquire()?;
        if cell.pending.swap(true,Ordering::AcqRel){return None;}
        let pending=Pending{cell:cell.clone(),_lease:lease};
        let owner=Arc::downgrade(visit);
        let owned=app.clone();
        let _=std::thread::Builder::new().name("detail-launch-preview".into()).spawn(move||{
            // On spawn failure or panic, Drop returns the slot and allows a
            // fresh observation. A dead visit cannot publish into a new one.
            let guard=pending;
            if !still_current(&req,&owner){return;}
            let pin = req.offer_reset.then(|| app_proton(req.app)).flatten();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let result = match copy_matches(&req) {
                Ok(()) => mode(&owned, &req.path),
                Err(error) => unavailable(error),
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let result = mode(&owned, &req.path);
            if !still_current(&req, &owner) { return; }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let result = match copy_matches(&req) {
                Ok(()) => result,
                Err(error) => unavailable(error),
            };
            let reset_pin = matching_reset_pin(&result, pin)
                .filter(|pin| app_proton(req.app).as_ref() == Some(pin));
            if still_current(&req, &owner) {
                if let Ok(mut record) = guard.cell.result.lock() {
                    *record = Some(Observation { at: Instant::now(), mode: result, reset_pin });
                }
            }
        });
        None
    }

    #[cfg(test)]
    #[test]
    fn m52f_preview_expiry_and_explicit_pin_are_independent() {
        let at = Instant::now();
        let mode = LaunchMode::NoSteam {
            reason: super::proton_preflight::format_missing_compat_tool("Fixture-Pin"),
        };
        assert_eq!(matching_reset_pin(&mode, Some("Fixture-Pin".into())).as_deref(), Some("Fixture-Pin"));
        assert!(matching_reset_pin(&mode, None).is_none()); // same global diagnostic, no app pin
        assert!(matching_reset_pin(&mode, Some("Different".into())).is_none());
        assert!(matching_reset_pin(&LaunchMode::Aurora, Some("Fixture-Pin".into())).is_none());
        let cell = Cell::default();
        *cell.result.lock().unwrap() = Some(Observation { at, mode, reset_pin: Some("Fixture-Pin".into()) });
        assert!(cell.fresh(at - Duration::from_millis(1)).is_none());
        assert!(cell.fresh(at + FRESH - Duration::from_millis(1)).unwrap().reset_pin.is_some());
        assert!(cell.fresh(at + FRESH).is_none());
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_detail_launch_preview_cache_uses_exact_visit_copy_and_freshness() {
        let root=PathBuf::from("/synthetic/root");
        let make_volume=|mount|serde_json::from_value::<LibraryId>(serde_json::json!({
            "root":root,"canonical":root,"boot":"fixture","mount":mount,"unique_mount":mount,
            "mount_point":"/","device":1,"root_inode":2,"apps_inode":3,"apps_device":1
        })).unwrap();
        let mut req=Request{app:7,root:root.clone(),path:root.join("steamapps/common/test"),volume:make_volume(1),prefs:4,offer_reset:false};
        let mut cache=Entries::default();
        let visit=Arc::new(());
        let a=cache.cell_for(&visit,&req);
        let now=Instant::now();
        *a.result.lock().unwrap()=Some(Observation { at: now, mode: LaunchMode::Aurora, reset_pin: None });
        assert_eq!(a.fresh(now).map(|sample| sample.mode),Some(LaunchMode::Aurora));
        assert!(a.fresh(now+FRESH).is_none());
        assert!(Arc::ptr_eq(&a,&cache.cell_for(&visit,&req)));
        req.prefs+=1;
        let b=cache.cell_for(&visit,&req);
        assert!(!Arc::ptr_eq(&a,&b));
        assert!(b.fresh(now).is_none());
        req.volume=make_volume(2);
        let c=cache.cell_for(&visit,&req);
        assert!(!Arc::ptr_eq(&b,&c));
        let next=Arc::new(());
        let d=cache.cell_for(&next,&req);
        *c.result.lock().unwrap()=Some(Observation {
            at: now, mode: LaunchMode::OfficialSteam{anti_cheat:"fixture".into()}, reset_pin: None,
        });
        assert!(d.fresh(now).is_none(),"late old visit is not the current copy");
        drop(visit);
        cache.cell_for(&next,&req);
        assert_eq!(cache.0.len(),1);
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl LaunchMode {
    /// Nonblocking, freshly observed mode for this current authenticated
    /// view/copy. The caller owns and retires the opaque visit Arc; neither a
    /// hit nor a returned failure is permission to start or change a game.
    pub fn peek_detail_copy(app:&OwnedApp,root:&Path,dir:&Path,volume:&local::odin_storage::LibraryId,
        visit:&std::sync::Arc<()>)->Option<Self> {
        detail_preview::peek(app, root, dir, volume, visit, false).map(|sample| sample.mode)
    }
}

impl LaunchMode {
    /// Nonblocking, fresh-only presentation for an exact eligible visit and
    /// copy. A miss schedules a bounded read only. The expiry and optional
    /// exact per-game pin are observations, not launch or write authority.
    pub fn peek_fresh_copy(
        app: &OwnedApp,
        copy: &model::InstalledGame,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        volume: &local::odin_storage::LibraryId,
        visit: &std::sync::Arc<()>,
        offer_reset: bool,
    ) -> Option<(Instant, Self, Option<String>)> {
        if app.app_id != copy.app_id || copy.state != model::InstallState::Installed { return None; }
        let sample = detail_preview::peek(app, &copy.library, &copy.install_dir,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume,
            visit, offer_reset)?;
        Some((sample.valid_until(), sample.mode, sample.reset_pin))
    }
}

// ---------------------------------------------------------- anti-cheat

/// Files and folders that mean an anti-cheat ships with the game
/// (lower-case, matched against names in the install folder).
const ANTI_CHEAT_MARKERS: &[(&str, &str)] = &[
    ("easyanticheat", "Easy Anti-Cheat"),
    ("start_protected_game.exe", "Easy Anti-Cheat"),
    ("eac_launcher", "Easy Anti-Cheat"),
    ("battleye", "BattlEye"),
    ("beservice", "BattlEye"),
    ("beclient", "BattlEye"),
    ("eaanticheat", "EA Anti-Cheat"),
    ("pnkbstr", "PunkBuster"),
    ("punkbuster", "PunkBuster"),
    ("pbsvc", "PunkBuster"),
    ("xigncode", "XIGNCODE3"),
    ("gameguard", "nProtect GameGuard"),
    ("npgamemon", "nProtect GameGuard"),
    ("equ8", "EQU8"),
    ("mhyprot", "miHoYo Protect"),
    ("vgk.sys", "Vanguard"),
    ("anticheatexpert", "Anti-Cheat Expert"),
    ("ace-base", "Anti-Cheat Expert"),
    ("tp3helper", "TenProtect"),
    ("faceit", "FACEIT"),
    ("randgrid", "RICOCHET"),
    ("blackcipher", "BlackCipher"),
    ("nexonguard", "Nexon Guard"),
    ("hackshield", "HackShield"),
    ("anticheat", "anti-cheat"),
    ("anti-cheat", "anti-cheat"),
    ("anti_cheat", "anti-cheat"),
];

/// Steam category for "Valve Anti-Cheat enabled".
const CATEGORY_VAC: u32 = 8;

const UNKNOWN_ANTI_CHEAT: &str = "unknown (install folder unreadable)";

/// The anti-cheat this game uses, if any. An unreadable install folder
/// is treated conservatively as a possible anti-cheat install.
pub fn anti_cheat(app: &OwnedApp, install_dir: &Path) -> Option<String> {
    inspect_anti_cheat(app, install_dir).unwrap_or_else(|_| Some(UNKNOWN_ANTI_CHEAT.into()))
}

fn inspect_anti_cheat(app: &OwnedApp, install_dir: &Path) -> std::io::Result<Option<String>> {
    if app.categories.contains(&CATEGORY_VAC) {
        return Ok(Some("Valve Anti-Cheat".into()));
    }
    for opt in app.launch.iter().filter(|o| o.runs_on_this_os() || (cfg!(target_os = "linux") && o.os_list.split(',').any(|os| os.trim() == "windows"))) {
        let text = format!("{} {}", opt.executable, opt.arguments).to_lowercase();
        if let Some((_, name)) = ANTI_CHEAT_MARKERS.iter().find(|(m, _)| text.contains(m)) {
            return Ok(Some(name.to_string()));
        }
    }
    std::fs::read_dir(install_dir)?;
    Ok(scan_markers(install_dir, 3).map(String::from))
}

fn scan_markers(dir: &Path, depth: u32) -> Option<&'static str> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if let Some((_, ac)) = ANTI_CHEAT_MARKERS.iter().find(|(m, _)| name.contains(m)) {
            return Some(ac);
        }
        if depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) {
            subdirs.push(e.path());
        }
    }
    subdirs.iter().find_map(|d| scan_markers(d, depth - 1))
}

// ---------------------------------------------------------- spawning

fn safe_install_rel(install_dir: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\0') || rel.contains(':') || rel.starts_with('/') || rel.starts_with('\\') {
        return None;
    }
    let mut out = install_dir.to_path_buf();
    let mut pushed = false;
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        out.push(seg);
        pushed = true;
    }
    pushed.then_some(out)
}

/// Fold the winning branch/presence tier without introducing a second OS,
/// privilege, or compatibility policy. The caller already owns the platform
/// candidate set. A strictly better tier discards the whole old accumulator;
/// equal candidates retain their original metadata and declaration order.
/// A single-default caller uses an Option (no allocation). A chooser can
/// retain all installed ties without trusting labels, array indices or paths.
fn preferred_launch_tier<'a, T: Default>(
    candidates: impl IntoIterator<Item = &'a model::LaunchOption>,
    branch: &str,
    mut installed: impl FnMut(&model::LaunchOption) -> bool,
    mut record: impl FnMut(&mut T, &'a model::LaunchOption, bool),
) -> T {
    let mut best = None;
    let mut winners = T::default();
    for option in candidates {
        if option.executable.is_empty() || !option.matches_branch(branch) {
            continue;
        }
        let present = installed(option);
        let rank = (option.is_beta_specific(branch), present);
        if best.is_some_and(|old| rank < old) {
            continue;
        }
        if best != Some(rank) {
            winners = T::default();
            best = Some(rank);
        }
        record(&mut winners, option, present);
    }
    winners
}

fn select_launch_option<'a>(
    candidates: impl IntoIterator<Item = &'a model::LaunchOption>,
    install_dir: &Path,
    branch: &str,
) -> Option<&'a model::LaunchOption> {
    preferred_launch_tier(
        candidates,
        branch,
        |o| safe_install_rel(install_dir, &o.executable).is_some_and(|p| p.is_file()),
        |first: &mut Option<_>, option, _| { first.get_or_insert(option); },
    )
}

fn launch_option<'a>(app: &'a OwnedApp, install_dir: &Path) -> Option<&'a model::LaunchOption> {
    let branch = local::manage::installed_branch_for(app.app_id, install_dir);
    select_launch_option(app.launch.iter().filter(|o| o.runs_on_this_os()), install_dir, &branch)
}

fn executable(app: &OwnedApp, install_dir: &Path) -> Option<PathBuf> {
    let opt = launch_option(app, install_dir)?;
    safe_install_rel(install_dir, &opt.executable)
}

/// What [`LaunchMode::OfficialSteam`] names for DRM-wrapped games.
pub const STEAM_DRM: &str = "Steam DRM";

/// The program Play starts (on Linux, the one the plan picked).
fn launch_exe(app: &OwnedApp, install_dir: &Path) -> Option<PathBuf> {
    #[cfg(not(windows))]
    return linux::plan(app, install_dir).ok().map(|p| p.exe(install_dir));
    #[allow(unreachable_code)]
    executable(app, install_dir)
}

/// Games found to carry Steam's DRM while running on our steamclient (see
/// `Request::SteamDrm`): wrappers without a `.bind` section, such as
/// PRAGMATA's packer. One app id per line.
fn steam_drm_file() -> PathBuf {
    crate::store::config_dir().join("steam-drm-apps.txt")
}

fn steam_drm_marked(app_id: AppId) -> bool {
    std::fs::read_to_string(steam_drm_file()).is_ok_and(|t| t.lines().any(|l| l.trim().parse() == Ok(app_id)))
}

/// Remember that this game carries Steam's DRM, so Play starts it on Valve's
/// engine from now on. False if it was already known.
pub fn mark_steam_drm(app_id: AppId) -> bool {
    if steam_drm_marked(app_id) {
        return false;
    }
    let path = steam_drm_file();
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&format!("{app_id}\n"));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, text);
    if let Some(map) = MODE_CACHE.lock().unwrap().as_mut() {
        map.retain(|(id, _), _| *id != app_id);
    }
    true
}

/// Wrapped with Steam's DRM (SteamStub), which adds a `.bind` section to the
/// executable.
fn has_steam_drm(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> Option<bool> {
        let mut f = std::fs::File::open(path).ok()?;
        let mut mz = [0u8; 64];
        f.read_exact(&mut mz).ok()?;
        if &mz[..2] != b"MZ" {
            return None;
        }
        let pe = u32::from_le_bytes(mz[60..64].try_into().ok()?) as u64;
        f.seek(SeekFrom::Start(pe)).ok()?;
        let mut hdr = [0u8; 24];
        f.read_exact(&mut hdr).ok()?;
        if &hdr[..4] != b"PE\0\0" {
            return None;
        }
        let sections = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
        let optional = u16::from_le_bytes([hdr[20], hdr[21]]) as i64;
        f.seek(SeekFrom::Current(optional)).ok()?;
        let mut table = vec![0u8; sections.min(96) * 40];
        f.read_exact(&mut table).ok()?;
        Some(table.chunks(40).any(|s| &s[..8] == b".bind\0\0\0"))
    };
    read().unwrap_or(false)
}

enum LaunchImage {
    Unix,
    Pe(u16),
}

fn launch_image(path: &Path) -> Option<LaunchImage> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut mz = [0u8; 64];
    f.read_exact(&mut mz[..4]).ok()?;
    if &mz[..4] == b"\x7fELF" || &mz[..2] == b"#!" {
        return Some(LaunchImage::Unix);
    }
    f.read_exact(&mut mz[4..]).ok()?;
    if &mz[..2] != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(mz[60..64].try_into().ok()?) as u64;
    if STANDALONE_ARM && pe < 64 {
        return None;
    }
    f.seek(SeekFrom::Start(pe)).ok()?;
    let mut hdr = [0u8; if STANDALONE_ARM { 24 } else { 6 }];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[..4] != b"PE\0\0" {
        return None;
    }
    Some(LaunchImage::Pe(u16::from_le_bytes([hdr[4], hdr[5]])))
}

/// The Proton client and display driver candidates are x86 and x86-64.
/// An unrecognized PE machine must not select the 32-bit DLL on Odin.
fn pe_is_64bit(path: &Path) -> Option<bool> {
    match launch_image(path)? {
        LaunchImage::Pe(0x8664) => Some(true),
        LaunchImage::Pe(0x014c) => Some(false),
        LaunchImage::Pe(_) if !STANDALONE_ARM => Some(false),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArmGuestSteamclientPair {
    dll64: PathBuf,
    dll32: PathBuf,
}

/// Whether Aurora's locally-staged sibling `steamclient32.dll` +
/// `steamclient64.dll` pair is enabled on `STANDALONE_ARM`.
/// Auto-activates when the verified sibling PE pair is present beside `aurora`,
/// unless explicitly disabled (`0`, `false`, `off`, `no`).
#[cfg(test)]
fn arm_guest_steamclient_enabled_in(value: Option<&std::ffi::OsStr>) -> bool {
    !runtime_config::env_explicitly_disabled(value)
}

fn arm_guest_steamclient_enabled() -> bool {
    !runtime_config::arm_guest_env_opted_out()
}

/// Open and validate a guest steamclient DLL fail-closed: must be a regular
/// single-link file (never a symlink or hardlink) with a complete x86 or
/// x86-64 PE DLL header matching `is64`.
fn open_validated_pe_dll(path: &Path, is64: bool) -> Option<std::fs::File> {
    use std::io::{Read, Seek, SeekFrom};
    const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
    const IMAGE_FILE_DLL: u16 = 0x2000;
    const IMAGE_NT_OPTIONAL_HDR32_MAGIC: u16 = 0x010b;
    const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020b;

    let lmeta = std::fs::symlink_metadata(path).ok()?;
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if lmeta.nlink() != 1 {
            return None;
        }
    }

    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut f = open.open(path).ok()?;
    let fmeta = f.metadata().ok()?;
    if !fmeta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fmeta.nlink() != 1 || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
            return None;
        }
    }
    let file_len = fmeta.len();

    let mut mz = [0u8; 64];
    f.read_exact(&mut mz).ok()?;
    if &mz[..2] != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes([mz[60], mz[61], mz[62], mz[63]]) as u64;
    if pe < 64 {
        return None;
    }
    f.seek(SeekFrom::Start(pe)).ok()?;
    let mut hdr = [0u8; 26];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[..4] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes([hdr[4], hdr[5]]);
    let sections = u16::from_le_bytes([hdr[6], hdr[7]]) as u64;
    let opt_size = u16::from_le_bytes([hdr[20], hdr[21]]) as u64;
    let characteristics = u16::from_le_bytes([hdr[22], hdr[23]]);
    let opt_magic = u16::from_le_bytes([hdr[24], hdr[25]]);

    let (want_machine, want_magic, min_opt) = if is64 {
        (IMAGE_FILE_MACHINE_AMD64, IMAGE_NT_OPTIONAL_HDR64_MAGIC, 112u64)
    } else {
        (IMAGE_FILE_MACHINE_I386, IMAGE_NT_OPTIONAL_HDR32_MAGIC, 96u64)
    };
    if machine != want_machine
        || opt_magic != want_magic
        || sections == 0
        || opt_size < min_opt
        || (characteristics & (IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_DLL))
            != (IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_DLL)
    {
        return None;
    }
    let table_end = pe
        .checked_add(24)?
        .checked_add(opt_size)?
        .checked_add(sections.checked_mul(40)?)?;
    if table_end > file_len {
        return None;
    }
    Some(f)
}

fn valid_pe_dll_file(path: &Path, is64: bool) -> bool {
    open_validated_pe_dll(path, is64).is_some()
}

/// Resolve and validate the sibling `steamclient64.dll` + `steamclient32.dll`
/// pair beside `dir` when explicitly opted in. Fail-closed: both regular
/// single-link PE DLLs must be present and valid.
fn arm_guest_steamclient_pair_in(dir: &Path, enabled: bool) -> Option<ArmGuestSteamclientPair> {
    if !enabled {
        return None;
    }
    let dll64 = dir.join("steamclient64.dll");
    let dll32 = dir.join("steamclient32.dll");
    if !valid_pe_dll_file(&dll64, true) || !valid_pe_dll_file(&dll32, false) {
        return None;
    }
    Some(ArmGuestSteamclientPair { dll64, dll32 })
}

fn arm_guest_steamclient_pair() -> Option<ArmGuestSteamclientPair> {
    if !arm_guest_steamclient_enabled() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    arm_guest_steamclient_pair_in(dir, true)
}

/// Our steamclient DLL for 64-bit or 32-bit games, next to the app:
/// `steamclient64.dll` / `steamclient.dll` (the cargo build name) and
/// `steamclient32.dll`; while developing, also the cargo i686 build output
/// (`target/i686-pc-windows-gnu/<profile>/steamclient.dll`).
pub fn steamclient_dll(is64: bool) -> Option<PathBuf> {
    // On standalone ARM64, automatically activate Aurora's loopback-only
    // (`odin-standalone`) guest steamclient when an offline-verified sibling
    // `steamclient32.dll` + `steamclient64.dll` PE pair is present next to
    // `aurora`, unless explicitly opted out (`AURORA_ARM_GUEST_STEAMCLIENT=0`
    // or `STEAMINRUST_PROTON_CLIENT=0`). Legacy path overrides are ignored.
    if STANDALONE_ARM {
        let pair = arm_guest_steamclient_pair()?;
        return Some(if is64 { pair.dll64 } else { pair.dll32 });
    }
    let var = if is64 { "STEAMINRUST_STEAMCLIENT64" } else { "STEAMINRUST_STEAMCLIENT32" };
    if let Some(p) = std::env::var_os(var).map(PathBuf::from) {
        return (pe_is_64bit(&p) == Some(is64)).then_some(p);
    }
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let mut candidates: Vec<PathBuf> = if is64 {
        vec![dir.join("steamclient64.dll"), dir.join("steamclient.dll")]
    } else {
        vec![dir.join("steamclient32.dll"), dir.join("steamclient.dll")]
    };
    if !is64 {
        if let (Some(profile), Some(target)) = (dir.file_name(), dir.parent()) {
            candidates.push(target.join("i686-pc-windows-gnu").join(profile).join("steamclient.dll"));
        }
    }
    candidates.into_iter().find(|p| pe_is_64bit(p) == Some(is64))
}

/// Per-app steamclient DLL resolution:
/// - Outside standalone ARM64, uses [`steamclient_dll`].
/// - On standalone ARM64, uses the offline-verified sibling 32/64-bit DLL pair
///   beside Aurora unless explicitly opted out via environment.
pub fn steamclient_dll_for_app(app_id: AppId, is64: bool) -> Option<PathBuf> {
    if STANDALONE_ARM {
        if !arm_guest_steamclient_enabled() {
            return None;
        }
        steamclient_dll(is64).or_else(|| runtime_config::verified_arm_guest_dll(app_id, is64))
    } else {
        steamclient_dll(is64)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, PartialEq, Eq)]
struct SelectedCopy<V> {
    app: AppId,
    dir: PathBuf,
    volume: V,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl<V> std::fmt::Debug for SelectedCopy<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectedCopy").field("app", &self.app).finish_non_exhaustive()
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn check_copy<V>(
    selected: Option<&SelectedCopy<V>>, app: AppId, dir: &Path,
    present: impl FnOnce(&V, &Path) -> bool,
) -> Result<(), String> {
    let Some(copy) = selected else { return Ok(()) };
    if copy.app != app || copy.dir != dir || !present(&copy.volume, dir) {
        return Err(SELECTED_LIBRARY_CHANGED.into());
    }
    Ok(())
}

/// One host-approved graphics-wrapper selection. Closed switches only: no
/// executable, arbitrary environment, raw launch text, or remote IPC input.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GamePluginWrappers {
    pub armada_control: bool,
    pub lsfg_vk: bool,
    pub vela: bool,
    pub mangohud: bool,
    pub mangohud_dlsym: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl GamePluginWrappers {
    fn spec(&self) -> Result<odin_wrapper::PluginLaunchSpec, String> {
        use odin_wrapper::{FrameGenPlugin, PluginLaunchSpec, WrapperComposeError, WrapperConflict};
        if self.mangohud_dlsym && !self.mangohud {
            return Err(WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("MANGOHUD")).to_string());
        }
        let framegen = match (self.lsfg_vk, self.vela) {
            (true, true) => return Err(WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen).to_string()),
            (true, false) => FrameGenPlugin::LsfgVk,
            (false, true) => FrameGenPlugin::Vela,
            _ => FrameGenPlugin::None,
        };
        Ok(PluginLaunchSpec {
            armada_control: self.armada_control, framegen, mangohud: self.mangohud,
            mangohud_dlsym: self.mangohud_dlsym, ..Default::default()
        })
    }
}

/// One grant per observed state revision. All copies share a claim state.
#[derive(Clone, Debug)]
pub(crate) struct LaunchGeneration {
    owner: model::SteamId,
    login: u64,
    app: AppId,
    base_revision: u64,
    revision: u64,
    claim: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

const LAUNCH_AVAILABLE: u8 = 0;
const LAUNCH_CLAIMED: u8 = 1;
const LAUNCH_RETIRED: u8 = 2;

impl PartialEq for LaunchGeneration {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.claim, &other.claim)
    }
}
impl Eq for LaunchGeneration {}

#[derive(Default)]
pub(crate) struct LaunchGenerations {
    observed: Option<(model::SteamId, u64, u64)>,
    pending: Option<LaunchGeneration>,
}

impl LaunchGenerations {
    pub(crate) fn observe(&mut self, owner: model::SteamId, revision: u64) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let login = managed_render_launch::observed_login(owner, revision);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let login = 0;
        let scope = (owner != 0).then_some((owner, login, revision));
        if self.observed != scope {
            if let Some(old) = self.pending.take() {
                old.claim.store(LAUNCH_RETIRED, std::sync::atomic::Ordering::Release);
            }
            self.observed = scope;
        }
    }

    pub(crate) fn grant(&mut self, app: AppId) -> Option<LaunchGeneration> {
        use std::sync::atomic::Ordering;
        let (owner, login, base_revision) = self.observed?;
        let revision = base_revision.checked_add(1)?;
        if app == 0 { return None; }
        if self.pending.as_ref().is_some_and(|g| {
            g.claim.load(Ordering::Acquire) == LAUNCH_RETIRED ||
                g.app != app && g.claim.compare_exchange(
                    LAUNCH_AVAILABLE, LAUNCH_RETIRED, Ordering::AcqRel, Ordering::Acquire,
                ).is_ok()
        }) {
            self.pending = None;
        }
        let grant = self.pending.get_or_insert_with(|| LaunchGeneration {
            owner, login, app, base_revision, revision,
            claim: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(LAUNCH_AVAILABLE)),
        });
        let grant = (grant.app == app).then(|| grant.clone())?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        managed_render_launch::note_issued(&grant);
        Some(grant)
    }
}

fn bind_launch_generation<'a>(
    cmd: &mut Command, app: AppId, grant: Option<&'a LaunchGeneration>,
) -> Option<&'a LaunchGeneration> {
    use std::sync::atomic::Ordering;
    const KEY: &str = "AURORA_LAUNCH_REVISION";
    // The marker remains a child hint, never proof of authority.
    cmd.env_remove(KEY);
    let grant = grant.filter(|g| g.app == app && app != 0)?;
    grant.claim.compare_exchange(
        LAUNCH_AVAILABLE, LAUNCH_CLAIMED, Ordering::AcqRel, Ordering::Acquire,
    ).ok()?;
    cmd.env(KEY, grant.revision.to_string());
    Some(grant)
}

fn spawn_tracked_render_child(
    cmd: &mut Command,
    app: AppId,
    grant: Option<&LaunchGeneration>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] require_original: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    origin: &managed_render_launch::CommandOrigin,
) -> std::io::Result<Child> {
    let claimed = bind_launch_generation(cmd, app, grant);
    // A normal launch may omit instrumentation. An explicitly selected entry
    // must instead still acquire its original generation at the final handoff.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if require_original && claimed.is_none() { return Err(std::io::Error::other(DETAIL_CHOICE_STALE)); }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_grant = claimed.filter(|_| odin_display::is_dedicated_wayland_session());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let policy = native_grant.and_then(|_| origin.classified(cmd, |key| std::env::var_os(key)));
    match cmd.spawn() {
        Ok(child) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(grant) = native_grant {
                managed_render_launch::record_spawn(grant, child.id(), policy, origin.resolution(), origin.allow_tearing());
            }
            Ok(child)
        }
        Err(e) => {
            if let Some(grant) = claimed {
                grant.claim.store(LAUNCH_RETIRED, std::sync::atomic::Ordering::Release);
            }
            Err(e)
        }
    }
}

/// Actual compositor receipt, not the configured game value or output mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedResolutionStatus { Pending, Applied { width: u32, height: u32 }, Rejected }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedResolutionLimit {
    pub width: u32, pub height: u32, pub allow_internal: bool,
}

pub fn managed_resolution_status(owner: u64, login: u64, app: AppId, revision: u64) -> Option<ManagedResolutionStatus> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_render_launch::resolution_status(owner, login, app, revision) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (owner, login, app, revision); None }
}

/// Launch-frozen finite request only, not a receipt and never a saved-config read.
pub fn managed_resolution_request(owner: u64, login: u64, app: AppId, revision: u64)
    -> Option<ManagedResolutionLimit>
{
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_render_launch::resolution_request(owner, login, app, revision) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (owner, login, app, revision); None }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use managed_render_launch::{begin_managed_resolution_observation, ManagedResolutionObserver};

/// Runtime eligibility for the compositor-authenticated foreground peer.
/// The result is (no frame generation, no external frame limiter), not an
/// execution receipt. Unknown or out-of-scope is always None.
pub fn managed_render_policy(
    owner: u64, login: u64, app: AppId, playing_revision: u64, peer_pid: u32, peer_start_ticks: u64,
) -> Option<(bool, bool)> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        managed_render_launch::policy(owner, login, app, playing_revision, peer_pid, peer_start_ticks)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (owner, login, app, playing_revision, peer_pid, peer_start_ticks);
        None
    }
}

/// Read-only proof that the exact process belongs to this confirmed managed
/// native launch. This does not grant audio or render permission. Callers
/// must use kernel-attested peer identity and recheck on any actual write.
/// Missing, retired and unsupported targets return false.
pub fn verify_managed_launch_process(
    owner: u64, login_epoch: u64, app_id: AppId, playing_revision: u64,
    peer_pid: u32, peer_start_ticks: u64,
) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        managed_render_launch::verify_process(
            owner, login_epoch, app_id, playing_revision, peer_pid, peer_start_ticks,
        )
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (owner, login_epoch, app_id, playing_revision, peer_pid, peer_start_ticks);
        false
    }
}

impl crate::Client {
    /// See the crate-level read-only managed launch verifier.
    pub fn verify_managed_launch_process(
        owner: u64, login_epoch: u64, app_id: AppId, playing_revision: u64,
        peer_pid: u32, peer_start_ticks: u64,
    ) -> bool {
        self::verify_managed_launch_process(
            owner, login_epoch, app_id, playing_revision, peer_pid, peer_start_ticks,
        )
    }
}

/// Frozen independent scaler ownership from the final command, not current preferences.
pub(crate) fn managed_texture_permission(owner:u64, login:u64, app:AppId, revision:u64, pid:u32, birth:u64) -> Option<bool> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_render_launch::texture_permission(owner, login, app, revision, pid, birth) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (owner, login, app, revision, pid, birth); None }
}

pub(crate) fn managed_launch_frame_limit_source(
    owner: u64, login: u64, app: AppId, revision: u64, pid: u32, birth: u64,
) -> Option<crate::perf_profile::LaunchFrameLimitSource> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_render_launch::frame_limit_source(owner, login, app, revision, pid, birth) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (owner, login, app, revision, pid, birth); None }
}

pub(crate) fn managed_launch_tearing_preference(
    owner: u64, login: u64, app: AppId, revision: u64,
) -> Option<bool> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { managed_render_launch::tearing_preference(owner, login, app, revision) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (owner, login, app, revision); None }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn observe_managed_render_launch(
    before: (u64, u64, Option<AppId>, u64),
    state: &crate::State,
    event: &crate::Event,
    confirmed_start: bool,
    transport_resumed: bool,
) {
    managed_render_launch::observe(before, state, event, confirmed_start, transport_resumed);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use managed_render_launch::TearingLaunch;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod managed_render_launch {
    use super::{AppId, Command, LaunchGeneration, Path, is_env_name, ManagedResolutionLimit, ManagedResolutionStatus};
    use std::time::{Duration, Instant};
    use std::ffi::{OsStr, OsString};
    use crate::perf_profile::{InjectedFrameLimit, LaunchFrameLimitSource};

    type Policy = (bool, bool);

    #[derive(Clone, Copy)]
    pub(super) struct ClassifiedPolicy {
        eligibility: Policy,
        texture_clear: bool,
        frame_limit: Option<LaunchFrameLimitSource>,
    }

    fn known_process_limit(fps: Option<u32>, injected: Option<u32>) -> LaunchFrameLimitSource {
        match (fps, injected) {
            (Some(fps), Some(ours)) if fps == ours => LaunchFrameLimitSource::AuroraStaticRequest { fps },
            _ => LaunchFrameLimitSource::ExternalRequest,
        }
    }

    // Only keep the structural boundary, not a copy of the game's arguments.
    pub(super) struct CommandOrigin {
        uses_proton: bool,
        program: OsString,
        arg_count: usize,
        resolution: Option<ManagedResolutionLimit>,
        injected_frame_limit: InjectedFrameLimit,
    }

    const POLICY_ENV: &[&str] = &[
        "DISABLE_LSFG_SGSR", "DISABLE_LSFG_VK", "ENABLE_LSFG_VK", "ENABLE_LSFG",
        "ENABLE_SGSR", "ENABLE_LSFG_SGSR", "LSFG_PROCESS", "LSFG_MULTIPLIER",
        "DISABLE_VELA", "ENABLE_VELA", "VELA_ENABLED", "VELA_FRAMEGEN", "VELA_MODE",
        "MANGOHUD", "MANGOHUD_CONFIG", "MANGOHUD_CONFIGFILE", "MANGOHUD_PRESETSFILE",
        "DXVK_FRAME_RATE", "DXVK_CONFIG", "DXVK_CONFIG_FILE", "PROTON_USE_WINED3D",
        "LD_PRELOAD", "VK_INSTANCE_LAYERS", "VK_LOADER_LAYERS_ENABLE",
    ];

    impl CommandOrigin {
        pub(super) fn of(cmd: &Command, uses_proton: bool) -> Self {
            Self { uses_proton, program: cmd.get_program().to_owned(), arg_count: cmd.get_args().len(),
                resolution: None, injected_frame_limit: InjectedFrameLimit::default() }
        }

        pub(super) fn freeze_resolution(&mut self, limit: Option<ManagedResolutionLimit>) { self.resolution = limit; }
        pub(super) fn resolution(&self) -> Option<ManagedResolutionLimit> { self.resolution }

        pub(super) fn allow_tearing(&self) -> bool { self.injected_frame_limit.allow_tearing }

        pub(super) fn freeze_frame_limit(&mut self, injected: InjectedFrameLimit) {
            self.injected_frame_limit = injected;
        }

        #[cfg(test)]
        fn classify(&self, cmd: &Command, inherited: impl Fn(&str) -> Option<OsString>) -> Option<Policy> {
            self.classified(cmd, inherited).map(|p| p.eligibility)
        }

        pub(super) fn classified(
            &self, cmd: &Command, inherited: impl Fn(&str) -> Option<OsString>,
        ) -> Option<ClassifiedPolicy> {
            let mut injected = self.injected_frame_limit;
            // An inherited setting is not the command assignment we made.
            if !cmd.get_envs().any(|(key, value)| key == "DXVK_FRAME_RATE" && value.is_some()) {
                injected.dxvk = None;
            }
            if !cmd.get_envs().any(|(key, value)| key == "MANGOHUD_CONFIG" && value.is_some()) {
                injected.mangohud = None;
            }
            let clear_ownership = |limit: &mut InjectedFrameLimit, key: &str| match key {
                "DXVK_FRAME_RATE" => limit.dxvk = None,
                "MANGOHUD_CONFIG" => limit.mangohud = None,
                _ => (),
            };
            // Presence (even an explicit unset/disabled value) reserves the
            // independent Wine scaler family. Never read a game's environ.
            let scaler_keys = crate::perf_profile::WINE_SCALING_KEYS;
            let mut reserved = std::collections::BTreeSet::new();
            for key in scaler_keys {
                if cmd.get_envs().any(|(k, _)| k == OsStr::new(key)) || inherited(key).is_some() {
                    reserved.insert(key);
                }
            }
            let mut env = std::collections::BTreeMap::<&str, OsString>::new();
            for &key in POLICY_ENV {
                let value = match cmd.get_envs().find(|(k, _)| *k == OsStr::new(key)) {
                    Some((_, value)) => value.map(OsStr::to_owned),
                    None => inherited(key),
                };
                if let Some(value) = value { env.insert(key, value); }
            }
            let mut argv = std::iter::once(cmd.get_program()).chain(cmd.get_args());
            let outer = cmd.get_args().len().checked_sub(self.arg_count)?;
            let words: Vec<_> = argv.by_ref().take(outer).map(OsStr::to_str).collect::<Option<_>>()?;
            if argv.next()? != self.program.as_os_str() { return None; }
            let mut words = words.as_slice();
            let (mut lsfg_wrapper, mut vela_wrapper, mut hud_wrapper) = (false, false, false);
            while let Some((&program, rest)) = words.split_first() {
                words = rest;
                match program {
                    "/usr/bin/systemd-run" => {
                        // The generated scope wrapper never mutates child env.
                        let ["--user", "--scope", "--slice=app.slice", "--quiet", "--collect",
                            "--expand-environment=no", unit, desc, "--", next @ ..] = words else { return None };
                        if !unit.starts_with("--unit=app-aurora-game") || !unit.ends_with(".scope")
                            || !desc.starts_with("--description=Aurora game ") { return None; }
                        words = next;
                    }
                    "/usr/bin/bwrap" | "/bin/bwrap" => {
                        // Only the built-in Linux guest steamclient shadow; an
                        // arbitrary namespace wrapper may change the environment.
                        let ["--dev-bind", "/", "/", "--ro-bind", src, dst, "--", next @ ..] = words else {
                            return None;
                        };
                        if !src.ends_with("/steamclient.so") || !dst.ends_with("/sdk64/steamclient.so") {
                            return None;
                        }
                        words = next;
                    }
                    "env" | "/usr/bin/env" | "/bin/env" => {
                        while let Some((&arg, tail)) = words.split_first() {
                            match arg {
                                "--" => { words = tail; break; }
                                "-i" | "--ignore-environment" | "-" => {
                                    env.clear();
                                    reserved.clear();
                                    injected = InjectedFrameLimit::default();
                                },
                                "-u" | "--unset" => {
                                    let (&key, rest) = tail.split_first()?;
                                    if !is_env_name(key) { return None; }
                                    if let Some(&k) = scaler_keys.iter().find(|&&k| k == key) { reserved.insert(k); }
                                    env.remove(key);
                                    clear_ownership(&mut injected, key);
                                    words = rest;
                                    continue;
                                }
                                a if a.starts_with("--unset=") || a.starts_with("-u") => {
                                    let key = a.strip_prefix("--unset=").or_else(|| a.strip_prefix("-u"))?;
                                    if !is_env_name(key) { return None; }
                                    if let Some(&k) = scaler_keys.iter().find(|&&k| k == key) { reserved.insert(k); }
                                    env.remove(key);
                                    clear_ownership(&mut injected, key);
                                }
                                a if a.starts_with('-') => return None,
                                _ => break,
                            }
                            words = tail;
                        }
                        while let Some((&arg, rest)) = words.split_first() {
                            let Some((name, value)) = arg.split_once('=') else { break };
                            if !is_env_name(name) { return None; }
                            if let Some(&k) = scaler_keys.iter().find(|&&k| k == name) { reserved.insert(k); }
                            if let Some(&key) = POLICY_ENV.iter().find(|&&key| key == name) {
                                env.insert(key, OsString::from(value));
                                clear_ownership(&mut injected, key);
                            }
                            words = rest;
                        }
                    }
                    "/usr/bin/armada-run" | "/usr/libexec/armada/armada-game-launch"
                    | "/usr/bin/gamemoderun" | "/usr/bin/odin3-npu-run" | "/usr/bin/npu-run" => (),
                    "/usr/bin/lsfg-vk" | "/bin/lsfg-vk" => lsfg_wrapper = true,
                    "/usr/bin/vela" | "/usr/bin/vela-run" | "/usr/bin/vela-launch"
                    | "/bin/vela" | "/bin/vela-run" | "/bin/vela-launch" => vela_wrapper = true,
                    "/usr/bin/mangohud" | "/bin/mangohud" => {
                        hud_wrapper = true;
                        if let ["--dlsym", tail @ ..] = words { words = tail; }
                    }
                    _ => return None,
                }
            }
            if env.values().any(|v| v.to_str().is_none()) { return None; }
            let get = |key: &str| env.get(key).and_then(|v| v.to_str()).map(str::trim).unwrap_or("");
            let switch = |key: &str| match get(key).to_ascii_lowercase().as_str() {
                "" => Some(None),
                "1" | "true" | "yes" | "on" => Some(Some(true)),
                "0" | "false" | "no" | "off" => Some(Some(false)),
                _ => None,
            };
            let flags = |keys: &[&str]| {
                keys.iter().try_fold(false, |any,key| Some(switch(*key)? == Some(true) || any))
            };
            let layer = |needle: &str| {
                ["LD_PRELOAD", "VK_INSTANCE_LAYERS", "VK_LOADER_LAYERS_ENABLE"].iter().any(|key| {
                    get(key).split([':', ',', ';', ' ']).any(|v| {
                        Path::new(v).file_name().and_then(OsStr::to_str)
                            .is_some_and(|n| n.to_ascii_lowercase().contains(needle))
                    })
                })
            };
            let lsfg_disabled = [switch("DISABLE_LSFG_SGSR")?, switch("DISABLE_LSFG_VK")?];
            let vela_disabled = switch("DISABLE_VELA")?;
            let lsfg = lsfg_wrapper || layer("lsfg") || lsfg_disabled.contains(&Some(false))
                || flags(&["ENABLE_LSFG", "ENABLE_LSFG_VK", "ENABLE_SGSR", "ENABLE_LSFG_SGSR"])?
                || !get("LSFG_PROCESS").is_empty()
                || match get("LSFG_MULTIPLIER") {
                    "" => false,
                    val => val.parse::<u32>().ok()? > 1,
                };
            let mode = get("VELA_MODE").to_ascii_lowercase();
            let vela = vela_wrapper || layer("vela") || vela_disabled == Some(false)
                || flags(&["ENABLE_VELA", "VELA_ENABLED", "VELA_FRAMEGEN"])?
                || !matches!(mode.as_str(), "" | "0" | "false" | "off" | "none" | "disabled");
            if (lsfg && lsfg_disabled.contains(&Some(true))) || (vela && vela_disabled == Some(true)) {
                return None;
            }
            if lsfg || vela {
                return Some(ClassifiedPolicy { eligibility: (false, false), texture_clear: false, frame_limit: None });
            }

            let hud_flag = switch("MANGOHUD")?;
            let hud_forced = hud_wrapper || layer("mangohud");
            if hud_flag == Some(false) && hud_forced { return None; }
            let hud = hud_forced || hud_flag == Some(true);
            let dxvk = self.uses_proton && switch("PROTON_USE_WINED3D")? != Some(true);
            let dxvk_limit = if dxvk {
                // Do not read a private config or infer it has no override,
                // even when another source gives a finite request.
                if !get("DXVK_CONFIG_FILE").is_empty() || !get("DXVK_CONFIG").is_empty() {
                    return None;
                }
                match get("DXVK_FRAME_RATE") {
                    "" => None,
                    raw => {
                        let fps = raw.parse::<u32>().ok()?;
                        (fps != 0).then(|| known_process_limit(Some(fps), injected.dxvk))
                    }
                }
            } else { None };
            let hud_limit = if hud {
                if !get("MANGOHUD_CONFIGFILE").is_empty() || !get("MANGOHUD_PRESETSFILE").is_empty() {
                    return None;
                }
                let inline = get("MANGOHUD_CONFIG");
                // External presets/file inclusion and richer parser syntax
                // are not proven by this advisory inline token reader.
                if inline.contains([':', ';', '\\']) {
                    return None;
                }
                let mut fps_limit = None;
                for token in inline.split(',') {
                    let (key, value) = token.split_once('=').unwrap_or((token, ""));
                    if matches!(key.trim(), "read_cfg" | "preset") { return None; }
                    if key.trim() != "fps_limit" { continue; }
                    if fps_limit.is_some() { return None; }
                    let active = value.split('+').try_fold(false, |active, token| {
                        Some(token.trim().parse::<u32>().ok()? > 0 || active)
                    })?;
                    fps_limit = Some((active, value.trim().parse::<u32>().ok()));
                }
                // An absent or disabled inline limit without a verified
                // provider is not evidence that a live limiter can take over.
                let (active, known_fps) = fps_limit?;
                if !active { return None; }
                Some(known_process_limit(known_fps, injected.mangohud))
            } else { None };

            // Both independent paths can affect even the same Proton launch.
            // Matching numbers are not matching ownership.
            use LaunchFrameLimitSource::{ExternalRequest, NoKnownProcessRequest};
            let source = match (dxvk_limit, hud_limit) {
                (None, None) => NoKnownProcessRequest,
                (Some(source), None) | (None, Some(source)) => source,
                (Some(dxvk), Some(hud)) if dxvk == hud => dxvk,
                (Some(_), Some(_)) => ExternalRequest,
            };
            Some(ClassifiedPolicy {
                eligibility: (true, source == NoKnownProcessRequest),
                texture_clear: reserved.is_empty(),
                frame_limit: Some(source),
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct View { owner: u64, login: u64, playing: Option<AppId>, revision: u64 }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Process { pid: u32, birth: u64, parent: u32, uid: u32 }

    // Read only pid, parent, birth and ownership, never cmdline/environ.
    fn stat_identity(line: &str, pid: u32, uid: u32) -> Option<Process> {
        let (header, tail) = line.rsplit_once(')')?;
        let (stat_pid, _) = header.split_once('(')?;
        if pid <= 1 || stat_pid.trim().parse::<u32>().ok()? != pid { return None; }
        let mut fields = tail.split_whitespace();
        if matches!(fields.next()?, "Z" | "X" | "x") { return None; }
        let parent = fields.next()?.parse().ok()?;
        let birth = fields.nth(17)?.parse().ok()?;
        (birth != 0).then_some(Process { pid, parent, birth, uid })
    }

    fn in_lineage(root: Process, pid: u32, birth: u64, read: impl Fn(u32) -> Option<Process>) -> bool {
        if pid <= 1 || birth == 0 { return false; }
        let Some(mut node) = read(pid).filter(|p| p.birth == birth && p.uid == root.uid) else { return false; };
        let mut visited = [None; 32];
        for depth in 0..visited.len() {
            visited[depth] = Some(node);
            if node.pid == root.pid {
                return node.birth == root.birth
                    && visited[..=depth].iter().flatten().all(|p| read(p.pid) == Some(*p));
            }
            if node.parent <= 1 || node.parent == node.pid { return false; }
            let Some(parent) = read(node.parent).filter(|p| p.uid == root.uid && p.birth <= node.birth) else { return false; };
            node = parent;
        }
        false
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Ticket {
        expected: View, base: u64, root: Process, policy: Option<Policy>, texture_clear: Option<bool>,
        allow_tearing: bool,
        resolution: Option<ManagedResolutionLimit>, frame_limit: Option<LaunchFrameLimitSource>,
        spawned_at: Instant,
    }

    // Only the fresh spawn-to-confirmation handoff has a deadline. A long
    // running game remains eligible only while the exact live lineage and
    // current ticket can be revalidated; elapsed game time is not liveness.
    const LAUNCH_PROCESS_START_TTL: Duration = Duration::from_secs(30);

    fn verify_stable_process(
        ticket: impl Fn() -> Option<Ticket>, pid: u32, birth: u64,
        read: impl Fn(u32) -> Option<Process>,
    ) -> bool {
        if pid <= 1 || birth == 0 { return false; }
        let Some(current) = ticket() else { return false; };
        in_lineage(current.root, pid, birth, &read)
            && read(current.root.pid) == Some(current.root)
            && ticket() == Some(current)
    }

    // A prior live lineage witness identifies one process, not its new parent
    // after reparenting. The two owned handles must still independently attest
    // the original launcher's clean exit and the same live descendant.
    fn witnessed_peer_after_exit(
        root: Process, peer: Process, pid: u32, birth: u64,
        current_peer: Option<Process>, root_present: bool, clean_exit: bool, peer_live: bool,
    ) -> bool {
        pid > 1 && birth != 0 && pid != root.pid && peer.pid == pid && peer.birth == birth
            && peer.uid == root.uid && !root_present && clean_exit && peer_live
            && current_peer.is_some_and(|p| p.pid == pid && p.birth == birth && p.uid == peer.uid)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[derive(Clone)]
    struct PinnedLineage {
        ticket: Ticket,
        peer: Process,
        handles: std::sync::Arc<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)>,
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl PinnedLineage {
        fn capture(ticket: Ticket, pid: u32, birth: u64) -> Option<Self> {
            use std::sync::Arc;
            if pid <= 1 || pid == ticket.root.pid || birth == 0 { return None; }
            let peer = process(pid).filter(|p| p.birth == birth && p.uid == ticket.root.uid)?;
            let root_fd = pin_process(ticket.root.pid)?;
            let peer_fd = pin_process(pid)?;
            // Pin before re-running the strict live proof; neither descriptor
            // may have observed exit before we save this launch/peer pairing.
            if !in_lineage(ticket.root, pid, birth, process)
                || process(ticket.root.pid) != Some(ticket.root) || process(pid) != Some(peer)
                || process_exited(&root_fd) != Some(false) || process_exited(&peer_fd) != Some(false)
            {
                return None;
            }
            Some(Self { ticket, peer, handles: Arc::new((root_fd, peer_fd)) })
        }

        fn matches(&self, ticket: Ticket, pid: u32, birth: u64) -> bool {
            self.ticket == ticket && self.peer.pid == pid && self.peer.birth == birth
        }

        fn still_owns_after_exit(&self, pid: u32, birth: u64) -> bool {
            let (root_fd, peer_fd) = self.handles.as_ref();
            let clean_exit = process_exited(root_fd) == Some(true) && clean_process_exit(root_fd);
            if !clean_exit { return false; }
            witnessed_peer_after_exit(self.ticket.root, self.peer, pid, birth, process(pid),
                process(self.ticket.root.pid).is_some(), clean_exit,
                process_exited(peer_fd) == Some(false))
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn pin_process(pid: u32) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::{FromRawFd, OwnedFd};
        let pid = libc::pid_t::try_from(pid).ok().filter(|p| *p > 1)?;
        // SAFETY: a positive PID and zero flags; success returns an owned fd.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        let fd = libc::c_int::try_from(raw).ok().filter(|fd| *fd >= 0)?;
        // SAFETY: the successful syscall returned this fresh descriptor.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn process_exited(fd: &std::os::fd::OwnedFd) -> Option<bool> {
        use std::os::fd::AsRawFd;
        let mut event = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd; zero timeout never waits for the process.
        let count = unsafe { libc::poll(&mut event, 1, 0) };
        match count {
            0 if event.revents == 0 => Some(false),
            1 if event.revents & (libc::POLLERR | libc::POLLNVAL) == 0
                && event.revents & libc::POLLIN != 0 => Some(true),
            _ => None,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn clean_process_exit(fd: &std::os::fd::OwnedFd) -> bool {
        use std::os::fd::AsRawFd;
        let exit_mask = libc::PIDFD_INFO_EXIT as u64;
        // SAFETY: the UAPI structure is integer fields; request only exit info.
        let mut info: libc::pidfd_info = unsafe { std::mem::zeroed() };
        info.mask = exit_mask;
        info.exit_code = i32::MIN;
        // SAFETY: the typed output buffer matches the ioctl and fd stays owned.
        let rc = unsafe { libc::ioctl(fd.as_raw_fd(), libc::PIDFD_GET_INFO, std::ptr::addr_of_mut!(info)) };
        // Linux wait status zero is a normal exit with code zero. No status,
        // an unavailable ioctl, abnormal exit and a recycled PID cannot qualify.
        rc == 0 && info.mask & exit_mask != 0 && info.exit_code == 0
    }

    // Carries the exact submitted child, login and playing revision. A repeated
    // app/PID, a second config read or the game's environment cannot mint it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct TearingLaunch(Ticket);

    // Only the observer of the original authenticated TEAR1 attempt gets a
    // signal. The book and the edit handle hold weak references: neither can
    // prolong, recreate, or take ownership of the socket.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TearingDestination {
        peer: (u32, u64),
        compositor: (i32, u32),
        scope: (u64, u64),
        view: u64,
        output: u64,
    }

    #[derive(Clone)]
    struct OriginalTearing {
        launch: TearingLaunch,
        destination: TearingDestination,
        signal: std::sync::Weak<tokio::sync::watch::Sender<bool>>,
    }

    impl OriginalTearing {
        fn matches(&self, other: &Self) -> bool {
            self.launch == other.launch && self.destination == other.destination
                && self.signal.ptr_eq(&other.signal)
        }
    }

    impl TearingLaunch {
        fn capture(b: &Book, owner: u64, login: u64, app: AppId, child: Process) -> Option<Self> {
            if owner == 0 || login == 0 || app == 0 { return None; }
            let t = b.pending?;
            (t.allow_tearing && t.root == child && t.expected.owner == owner
                && t.expected.login == login && t.expected.playing == Some(app)).then_some(Self(t))
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn for_child(owner: u64, login: u64, app: AppId, child: &std::process::Child) -> Option<Self> {
            let root = process(child.id())?;
            Self::capture(&book(), owner, login, app, root)
        }

        fn active_in(&self, b: &Book) -> bool {
            b.view == Some(self.0.expected) && b.active == Some(self.0)
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn active(&self) -> bool { self.active_in(&book()) }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn pending(&self) -> bool { book().pending == Some(self.0) }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn owns(&self, pid: u32, birth: u64) -> bool {
            let v = self.0.expected;
            v.playing.and_then(|app| verified_ticket(v.owner, v.login, app, v.revision, pid, birth)) == Some(self.0)
        }

        // Only the existing observer can register: it has independently
        // authenticated Sway and the exact unique native view and output.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn bind_withdrawal(
            self, peer: (u32, u64), compositor: (i32, u32), scope: (u64, u64), view: u64,
            output: u64, signal: &std::sync::Arc<tokio::sync::watch::Sender<bool>>,
        ) -> bool {
            self.owns(peer.0, peer.1) && book().bind_tearing(self,
                TearingDestination { peer, compositor, scope, view, output }, signal)
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl crate::perf_profile::NativePerfContext {
        /// Capture only at the authorized explicit current-game On -> Off
        /// edit, before its write. Call the returned operation only after
        /// the exact save is verified, with the current UI scope. It may
        /// request withdrawal of the captured socket, not assert a KMS flip.
        /// Never capture again when the save completes or after an Off -> On.
        pub fn capture_managed_tearing_off(
            self, login: u64,
        ) -> Option<impl FnOnce(Self, u64) -> bool + Send + 'static> {
            let scope = View { owner: self.owner, login, playing: Some(self.app), revision: self.playing_revision };
            let original = book().capture_tearing_off(scope)?;
            Some(move |current: Self, login: u64| {
                let current = View { owner: current.owner, login, playing: Some(current.app),
                    revision: current.playing_revision };
                if current != scope { return false; }
                let (pid, birth) = original.destination.peer;
                // Re-check the live process before the book atomically
                // checks the same ticket and signals only its original observer.
                original.launch.owns(pid, birth) && book().withdraw_tearing(&original)
            })
        }
    }

    const RESOLUTION_TTL: Duration = Duration::from_millis(250);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ResolutionWatch {
        serial: u64, ticket: Ticket, wire: Option<(u32, u32, u32)>,
        phase: Option<ManagedResolutionStatus>, updated: Instant,
    }

    struct Book {
        view: Option<View>,
        retired_session: Option<(u64, u64)>,
        issued: Option<LaunchGeneration>,
        pending: Option<Ticket>,
        active: Option<Ticket>,
        active_process_confirmed: bool,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        observed_peers: Vec<PinnedLineage>,
        original_tearing: Option<OriginalTearing>,
        resolution_serial: u64,
        resolution_watch: Option<ResolutionWatch>,
    }

    impl Book {
        const fn new() -> Self {
            Self { view: None, retired_session: None, issued: None, pending: None, active: None,
                active_process_confirmed: false,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                observed_peers: Vec::new(),
                original_tearing: None, resolution_serial: 0, resolution_watch: None }
        }
        fn forget_grant(&mut self) {
            if let Some(grant) = self.issued.take() {
                grant.claim.store(super::LAUNCH_RETIRED, std::sync::atomic::Ordering::Release);
            }
        }
        fn issue(&mut self, grant: &LaunchGeneration) {
            let Some(view) = self.view else { return; };
            if grant.login == 0 || view.owner != grant.owner || view.login != grant.login
                || view.revision != grant.base_revision || self.pending.is_some()
                || grant.claim.load(std::sync::atomic::Ordering::Acquire) == super::LAUNCH_RETIRED {
                return;
            }
            if self.issued.as_ref() != Some(grant) {
                self.forget_grant();
                self.issued = Some(grant.clone());
            }
        }
        #[cfg(test)]
        fn register(&mut self, grant: &LaunchGeneration, root: Process, policy: Policy) {
            self.register_with_resolution(grant, root, policy, None, None, false);
        }

        #[cfg(test)]
        fn register_with_resolution(&mut self, grant: &LaunchGeneration, root: Process, policy: Policy,
            resolution: Option<ManagedResolutionLimit>, frame_limit: Option<LaunchFrameLimitSource>, allow_tearing: bool) {
            self.register_ticket(
                grant, root, Some(ClassifiedPolicy { eligibility: policy, texture_clear: false, frame_limit }),
                resolution, allow_tearing, Instant::now(),
            );
        }

        fn register_claimed(&mut self, grant: &LaunchGeneration, root: Process, policy: Option<ClassifiedPolicy>,
            resolution: Option<ManagedResolutionLimit>, allow_tearing: bool, now: Instant) {
            use std::sync::atomic::Ordering;
            if root.pid <= 1 || root.birth == 0 || grant.claim.load(Ordering::Acquire) != super::LAUNCH_CLAIMED {
                return;
            }
            self.register_ticket(grant, root, policy, resolution, allow_tearing, now);
        }

        fn register_ticket(&mut self, grant: &LaunchGeneration, root: Process, policy: Option<ClassifiedPolicy>,
            resolution: Option<ManagedResolutionLimit>, allow_tearing: bool, now: Instant) {
            let Some(view) = self.view else { return; };
            if self.issued.as_ref() != Some(grant) || grant.login == 0
                || view.owner != grant.owner || view.login != grant.login
                || view.revision != grant.base_revision || self.pending.is_some() {
                return;
            }
            let texture_clear = policy.map(|p| p.texture_clear && p.eligibility.0);
            let (policy, resolution, frame_limit, allow_tearing) = match policy {
                Some(p) => (Some(p.eligibility), resolution, p.frame_limit, allow_tearing),
                None => (None, None, None, false),
            };
            self.pending = Some(Ticket {
                expected: View { playing: Some(grant.app), revision: grant.revision, ..view },
                base: grant.base_revision, root, policy, texture_clear, resolution, frame_limit, allow_tearing,
                spawned_at: now,
            });
        }
        fn advance(&mut self, before: View, after: Option<View>, started: Option<AppId>, cancelled: Option<AppId>, reset: bool) {
            self.advance_at(before, after, started, cancelled, reset, Instant::now());
        }
        fn advance_at(&mut self, before: View, after: Option<View>, started: Option<AppId>,
            cancelled: Option<AppId>, reset: bool, now: Instant) {
            if reset && before.owner != 0 && before.login != 0 {
                self.retired_session = Some((before.owner, before.login));
            }
            let after = after.filter(|v| self.retired_session != Some((v.owner, v.login)));
            if reset || self.view != Some(before) {
                self.pending = None;
                self.active = None;
                self.forget_grant();
            }
            if let Some(ticket) = self.pending {
                if started == ticket.expected.playing && after == Some(ticket.expected) && before.revision == ticket.base {
                    self.active_process_confirmed = now.checked_duration_since(ticket.spawned_at)
                        .is_some_and(|age| age < LAUNCH_PROCESS_START_TTL);
                    self.active = self.pending.take();
                } else if after != Some(before) || cancelled == ticket.expected.playing
                    || started.is_some() {
                    self.pending = None;
                }
            }
            if reset || after != Some(before) || started.is_some()
                || self.issued.as_ref().is_some_and(|g| cancelled == Some(g.app)) {
                self.forget_grant();
            }
            self.active = self.active.filter(|ticket| after == Some(ticket.expected));
            self.active_process_confirmed &= self.active.is_some();
            self.clear_stale_tearing();
            self.clear_stale_resolution();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.clear_stale_peers();
            self.view = after;
        }
        fn process_ticket(&self, scope: View) -> Option<Ticket> {
            if !self.active_process_confirmed || self.view != Some(scope) { return None; }
            self.active.filter(|ticket| ticket.expected == scope)
        }
        fn tearing_preference(&self, scope: View) -> Option<bool> {
            if scope.owner == 0 || scope.login == 0 || scope.playing.is_none_or(|app| app == 0) {
                return None;
            }
            let ticket = self.process_ticket(scope)?;
            // An unmanaged child has no classified policy, not a proven Off.
            ticket.policy.map(|_| ticket.allow_tearing)
        }

        fn bind_tearing(
            &mut self, launch: TearingLaunch, destination: TearingDestination,
            signal: &std::sync::Arc<tokio::sync::watch::Sender<bool>>,
        ) -> bool {
            if self.process_ticket(launch.0.expected) != Some(launch.0) || !launch.0.allow_tearing
                || destination.peer.0 <= 1 || destination.peer.1 == 0 || destination.compositor.0 <= 1
                || destination.scope.1 == 0 || destination.view == 0 || destination.output == 0
                || *signal.borrow() || self.original_tearing.is_some()
            {
                return false;
            }
            self.original_tearing = Some(OriginalTearing { launch, destination, signal: std::sync::Arc::downgrade(signal) });
            true
        }

        fn capture_tearing_off(&self, scope: View) -> Option<OriginalTearing> {
            let original = self.original_tearing.as_ref()?;
            if self.process_ticket(scope) != Some(original.launch.0) || *original.signal.upgrade()?.borrow() {
                return None;
            }
            Some(original.clone())
        }

        fn withdraw_tearing(&mut self, original: &OriginalTearing) -> bool {
            if self.process_ticket(original.launch.0.expected) != Some(original.launch.0)
                || !self.original_tearing.as_ref().is_some_and(|active| active.matches(original))
            {
                return false;
            }
            original.signal.upgrade().is_some_and(|signal| signal.send_if_modified(|withdrawn| {
                if *withdrawn { return false; }
                *withdrawn = true;
                true
            }))
        }

        fn clear_stale_tearing(&mut self) {
            if self.original_tearing.as_ref().is_some_and(|original| Some(original.launch.0) != self.active
                || !self.active_process_confirmed)
            {
                self.original_tearing = None;
            }
        }

        fn retire(&mut self, root: Process) {
            let not_same = |t: &Ticket| (t.root.pid, t.root.birth) != (root.pid, root.birth);
            if self.pending.is_some_and(|t| !not_same(&t)) {
                self.pending = None;
                self.forget_grant();
            }
            self.active = self.active.filter(not_same);
            self.active_process_confirmed &= self.active.is_some();
            self.clear_stale_tearing();
            self.clear_stale_resolution();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.clear_stale_peers();
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        fn clear_stale_peers(&mut self) {
            let active = self.active.filter(|_| self.active_process_confirmed);
            self.observed_peers.retain(|w| Some(w.ticket) == active);
        }

        fn clear_stale_resolution(&mut self) {
            if self.resolution_watch.is_some_and(|w| self.active != Some(w.ticket)) {
                self.resolution_watch = None;
            }
        }

        fn claim_resolution(&mut self, ticket: Ticket, now: Instant) -> Option<(u64, ManagedResolutionLimit)> {
            let limit = ticket.resolution?;
            if self.active != Some(ticket) || self.view != Some(ticket.expected) { return None; }
            self.resolution_serial = self.resolution_serial.checked_add(1)?;
            self.resolution_watch = Some(ResolutionWatch { serial: self.resolution_serial, ticket,
                wire: None, phase: None, updated: now });
            Some((self.resolution_serial, limit))
        }

        fn watch_mut(&mut self, serial: u64) -> Option<&mut ResolutionWatch> {
            let w = self.resolution_watch.as_mut()?;
            (serial == w.serial && self.active == Some(w.ticket) && self.view == Some(w.ticket.expected)).then_some(w)
        }

        fn begin_resolution(&mut self, serial: u64, wire: (u32, u32, u32), now: Instant) -> bool {
            let Some(w) = self.watch_mut(serial) else { return false; };
            if w.wire.is_some() || wire.0 == 0 || wire.1 == 0 || wire.2 == 0 { return false; }
            w.wire = Some(wire);
            w.phase = Some(ManagedResolutionStatus::Pending);
            w.updated = now;
            true
        }

        fn confirm_resolution(&mut self, serial: u64, wire: (u32, u32, u32),
            status: u32, width: u32, height: u32, commit: u32, now: Instant) -> bool
        {
            let Some(w) = self.watch_mut(serial) else { return false; };
            if w.wire != Some(wire) || w.phase != Some(ManagedResolutionStatus::Pending) { return false; }
            let Some(limit) = w.ticket.resolution else { return false; };
            let result = match status {
                0 if commit != 0 && width > 0 && height > 0 && width <= limit.width && height <= limit.height =>
                    ManagedResolutionStatus::Applied { width, height },
                1 if width == 0 && height == 0 && commit == 0 => ManagedResolutionStatus::Rejected,
                _ => return false,
            };
            w.phase = Some(result);
            w.updated = now;
            true
        }

        fn read_resolution(&self, view: View, now: Instant) -> Option<ManagedResolutionStatus> {
            let w = self.resolution_watch?;
            (self.active == Some(w.ticket) && self.view == Some(view) && w.ticket.expected == view
                && now.saturating_duration_since(w.updated) < RESOLUTION_TTL).then_some(w.phase).flatten()
        }

        fn release_resolution(&mut self, serial: u64) {
            if self.resolution_watch.is_some_and(|w| w.serial == serial) { self.resolution_watch = None; }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub struct ManagedResolutionObserver { serial: u64, limit: ManagedResolutionLimit }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl ManagedResolutionObserver {
        pub fn limit(&self) -> ManagedResolutionLimit { self.limit }
        pub fn begin(&self, epoch: u32, output: u32, seq: u32) -> bool {
            book().begin_resolution(self.serial, (epoch, output, seq), Instant::now())
        }
        /// Caller validates actual refreshed target and commit ordering, after the dispatch batch.
        pub fn result(&self, epoch: u32, output: u32, seq: u32,
            status: u32, width: u32, height: u32, commit: u32) -> bool
        {
            book().confirm_resolution(self.serial, (epoch, output, seq), status, width, height, commit, Instant::now())
        }
        pub fn touch(&self) -> bool {
            let mut b = book();
            let Some(w) = b.watch_mut(self.serial) else { return false; };
            w.updated = Instant::now();
            true
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl Drop for ManagedResolutionObserver {
        fn drop(&mut self) { book().release_resolution(self.serial); }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn begin_managed_resolution_observation(owner: u64, login: u64, app: AppId, revision: u64,
        pid: u32, birth: u64) -> Option<ManagedResolutionObserver>
    {
        let scope = View { owner, login, playing: Some(app), revision };
        let ticket = book().active.filter(|t| t.expected == scope && t.resolution.is_some())?;
        if !in_lineage(ticket.root, pid, birth, process) { return None; }
        let (serial, limit) = book().claim_resolution(ticket, Instant::now())?;
        Some(ManagedResolutionObserver { serial, limit })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn resolution_request(owner: u64, login: u64, app: AppId, revision: u64)
        -> Option<ManagedResolutionLimit>
    {
        let scope = View { owner, login, playing: Some(app), revision };
        let b = book();
        b.active.filter(|t| t.expected == scope && b.view == Some(scope))?.resolution
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn resolution_status(owner: u64, login: u64, app: AppId, revision: u64)
        -> Option<ManagedResolutionStatus>
    {
        book().read_resolution(View { owner, login, playing: Some(app), revision }, Instant::now())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn result(proton: bool, cmd: &Command, base: &Command) -> Option<Policy> {
            CommandOrigin::of(base, proton).classify(cmd, |_| None)
        }

        #[test]
        fn w19_render_launch_uses_route_and_final_wrapper_boundary() {
            let mut base = Command::new("/fixture/game");
            base.args(["vela", "ENABLE_LSFG=1"]).env("MANGOHUD", "0").env("DXVK_FRAME_RATE", "40");
            assert_eq!(result(false, &base, &base), Some((true, true)));
            assert_eq!(result(true, &base, &base), Some((true, false)));
            base.env("PROTON_USE_WINED3D", "1");
            assert_eq!(result(true, &base, &base), Some((true, true)));
            let fake = |program| {
                let mut cmd = Command::new(program);
                cmd.arg(base.get_program()).args(base.get_args());
                cmd
            };
            assert_eq!(result(false, &fake("/usr/bin/armada-run"), &base), Some((true, true)));
            assert_eq!(result(false, &fake("/tmp/unverified-wrapper"), &base), None);
            assert_eq!(result(false, &fake("/usr/bin/lsfg-vk"), &base), Some((false, false)));
            let mut modal = fake("/usr/bin/mangohud");
            modal.env("MANGOHUD_CONFIG", "fps_limit=45");
            assert_eq!(result(false, &modal, &base), Some((true, false)));
            modal.env("MANGOHUD", "0");
            assert_eq!(result(false, &modal, &base), None);
        }

        #[test]
        fn w52_texture_permission_classifies_the_final_child_without_changing_existing_policy() {
            let base = Command::new("/fixture/game");
            let origin = CommandOrigin::of(&base, true);
            let probe = |cmd: &Command, inherited: bool| {
                origin.classified(cmd, |key| (inherited && key == "WINE_FULLSCREEN_FSR").then(|| OsString::from("1")))
                    .map(|p| (p.eligibility, p.texture_clear))
            };
            assert_eq!(probe(&base, false), Some(((true, true), true)));
            assert_eq!(probe(&base, true), Some(((true, true), false)));
            let mut reserved = Command::new("/fixture/game");
            reserved.env_remove("WINE_FULLSCREEN_INTEGER_SCALING");
            assert_eq!(probe(&reserved, false), Some(((true, true), false)));
            for args in [vec!["WINE_FULLSCREEN_FSR=1", "/fixture/game"],
                         vec!["-u", "WINE_FULLSCREEN_FSR", "/fixture/game"]] {
                let mut env = Command::new("/usr/bin/env"); env.args(args);
                assert_eq!(probe(&env, false), Some(((true, true), false)));
            }
            let mut clean = Command::new("/usr/bin/env"); clean.args(["-i", "/fixture/game"]);
            assert_eq!(probe(&clean, true), Some(((true, true), true)));
            let mut foreign = Command::new("/unclassified/wrapper"); foreign.arg("/fixture/game");
            assert_eq!(probe(&foreign, false), None);
            let mut fg = Command::new("/usr/bin/lsfg-vk"); fg.arg("/fixture/game");
            assert_eq!(probe(&fg, false), Some(((false, false), false)));
        }

        #[test]
        fn w19_render_launch_obeys_explicit_remove_and_inner_env() {
            let mut base = Command::new("/fixture/game");
            base.env_remove("ENABLE_VELA").env("MANGOHUD", "0");
            let origin = CommandOrigin::of(&base, false);
            let parent = |name: &str| (name == "ENABLE_VELA").then(|| OsString::from("1"));
            assert_eq!(origin.classify(&base, parent), Some((true, true)));
            let mut env = Command::new("/usr/bin/env");
            env.args(["-u", "DISABLE_VELA", "--", "ENABLE_VELA=1", "/fixture/game"])
                .env("DISABLE_VELA", "1");
            assert_eq!(origin.classify(&env, |_| None), Some((false, false)));
            let mut conflicting = Command::new("/usr/bin/env");
            conflicting.args(["ENABLE_VELA=1", "DISABLE_VELA=1", "/fixture/game"]);
            assert_eq!(origin.classify(&conflicting, |_| None), None);
            let mut reset = Command::new("/usr/bin/env");
            reset.args(["-i", "MANGOHUD=0", "/fixture/game"]);
            assert_eq!(origin.classify(&reset, parent), Some((true, true)));
        }

        #[test]
        fn w35_process_frame_limit_reports_source_without_claiming_live_pacing() {
            use crate::perf_profile::{apply_profile_to_command_recording_limit, FpsLimit, PerformanceProfile, RefreshTarget};
            let base = Command::new("/fixture/game");
            let mut steam = Command::new(base.get_program());
            let mut origin = CommandOrigin::of(&base, true);
            let mut profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
            let apply = |cmd: &mut Command, profile: &PerformanceProfile| {
                apply_profile_to_command_recording_limit(cmd, profile, &Default::default(), &[], None, |_| false)
            };
            origin.freeze_frame_limit(apply(&mut steam, &profile));
            let source = |origin: &CommandOrigin, cmd: &Command| origin.classified(cmd, |_| None).and_then(|c| c.frame_limit);
            assert_eq!(source(&origin, &steam), Some(LaunchFrameLimitSource::AuroraStaticRequest { fps: 60 }));
            assert_eq!(origin.classify(&steam, |_| None), Some((true, false)));
            for next in [FpsLimit::Fps24, FpsLimit::Fps120, FpsLimit::Off] {
                profile.fps_limit = next;
                assert_eq!(source(&origin, &steam), Some(LaunchFrameLimitSource::AuroraStaticRequest { fps: 60 }));
                let mut next_cmd = Command::new(base.get_program());
                let mut next_origin = CommandOrigin::of(&base, true);
                next_origin.freeze_frame_limit(apply(&mut next_cmd, &profile));
                assert_eq!(source(&next_origin, &next_cmd), Some(next.as_u32().map_or(
                    LaunchFrameLimitSource::NoKnownProcessRequest, |fps| LaunchFrameLimitSource::AuroraStaticRequest { fps },
                )));
            }

            profile.fps_limit = FpsLimit::Fps60;
            let mut external = Command::new(base.get_program());
            external.env("DXVK_FRAME_RATE", "45").env("MANGOHUD", "0");
            let mut external_origin = CommandOrigin::of(&base, true);
            external_origin.freeze_frame_limit(apply(&mut external, &profile));
            assert_eq!(source(&external_origin, &external), Some(LaunchFrameLimitSource::ExternalRequest));
            assert!(external.get_envs().any(|(k, v)| k == "DXVK_FRAME_RATE" && v == Some(OsStr::new("45"))));

            // An explicit wrapper setting with the same numeric value is still user-owned.
            let mut wrapped = Command::new("/usr/bin/env");
            wrapped.args(["DXVK_FRAME_RATE=60", "/fixture/game"]).env("DXVK_FRAME_RATE", "60");
            assert_eq!(source(&origin, &wrapped), Some(LaunchFrameLimitSource::ExternalRequest));
            let mut unknown = Command::new("/fixture/unverified-wrapper");
            unknown.arg(base.get_program()).env("DXVK_FRAME_RATE", "60");
            assert_eq!(source(&origin, &unknown), None);

            let mut native = Command::new(base.get_program());
            let mut native_origin = CommandOrigin::of(&base, false);
            native_origin.freeze_frame_limit(apply(&mut native, &profile));
            assert_eq!(source(&native_origin, &native), Some(LaunchFrameLimitSource::AuroraStaticRequest { fps: 60 }));
            let mut unavailable = Command::new(base.get_program());
            unavailable.env("MANGOHUD", "1").env("MANGOHUD_CONFIGFILE", "/fixture/external");
            assert_eq!(source(&native_origin, &unavailable), None);

            let mut just_hz = Command::new(base.get_program());
            profile.fps_limit = FpsLimit::Off;
            profile.refresh_target = RefreshTarget::Hz120;
            let mut hz_origin = CommandOrigin::of(&base, false);
            hz_origin.freeze_frame_limit(apply(&mut just_hz, &profile));
            assert_eq!(source(&hz_origin, &just_hz), Some(LaunchFrameLimitSource::NoKnownProcessRequest));
            assert!(just_hz.get_envs().any(|(key, value)| key == "AURORA_PERF_REFRESH_HZ" && value == Some(OsStr::new("120"))));
        }

        #[test]
        fn w52_process_limits_respect_the_independent_final_hud_route() {
            use crate::perf_profile::{apply_profile_to_command_recording_limit, FpsLimit, PerformanceProfile};
            let base = Command::new("/fixture/game");
            let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
            let mut origin = CommandOrigin::of(&base, true);
            let init = |cmd: &mut Command| {
                apply_profile_to_command_recording_limit(cmd, &profile, &Default::default(), &[], None, |_| false)
            };
            let mut ordinary = Command::new(base.get_program());
            origin.freeze_frame_limit(init(&mut ordinary));
            let source = |cmd: &Command| origin.classified(cmd, |_| None).and_then(|p| p.frame_limit);
            // Two project-created matching requests are still launch-only.
            assert_eq!(source(&ordinary), Some(LaunchFrameLimitSource::AuroraStaticRequest { fps: 60 }));

            for wrapper_value in ["MANGOHUD_CONFIG=fps_limit=45", "MANGOHUD_CONFIG=fps_limit=60"] {
                let mut wrapped = Command::new("/usr/bin/env");
                init(&mut wrapped);
                wrapped.args([wrapper_value, "/fixture/game"]);
                assert_eq!(source(&wrapped), Some(LaunchFrameLimitSource::ExternalRequest));
            }

            ordinary.env("MANGOHUD_CONFIGFILE", "/fixture/unread-config");
            assert_eq!(source(&ordinary), None);
            ordinary.env_remove("MANGOHUD_CONFIGFILE").env("DXVK_CONFIG", "fixture-unparsed");
            assert_eq!(source(&ordinary), None);
        }

        #[test]
        fn w52_hud_only_off_unverified_provider_is_not_cap_free() {
            use crate::perf_profile::{apply_profile_to_command_recording_limit, OverlayLevel, PerformanceProfile};
            for uses_proton in [false, true] {
                for level in OverlayLevel::ALL.into_iter().filter(|level| *level != OverlayLevel::Off) {
                    let profile = PerformanceProfile { overlay_level: level, ..Default::default() };
                    let mut cmd = Command::new("/fixture/game");
                    let mut origin = CommandOrigin::of(&cmd, uses_proton);
                    origin.freeze_frame_limit(apply_profile_to_command_recording_limit(
                        &mut cmd, &profile, &Default::default(), &[], None, |_| false,
                    ));
                    assert!(origin.classified(&cmd, |_| None).is_none());
                    for unproven in ["fps_limit=0", "read_cfg,fps_limit=60", "fps_limit=60;fps_limit=0"] {
                        cmd.env("MANGOHUD_CONFIG", unproven);
                        assert!(origin.classified(&cmd, |_| None).is_none());
                    }
                }
            }
        }

        fn identity(pid: u32, parent: u32, birth: u64, uid: u32) -> Process {
            Process { pid, parent, birth, uid }
        }
        fn view(owner: u64, login: u64, playing: Option<AppId>, revision: u64) -> View {
            View { owner, login, playing, revision }
        }
        fn grant(v: View, app: AppId) -> LaunchGeneration {
            LaunchGeneration { owner: v.owner, login: v.login, app, base_revision: v.revision,
                revision: v.revision + 1, claim: Default::default() }
        }

        #[test]
        fn w37_tearing_only_original_enabled_child_from_this_login_until_retired() {
            let before = view(17, 30, None, 10);
            let active = view(17, 30, Some(7), 11);
            let child = identity(10, 2, 90, 12);
            let mut b = Book::new();
            b.advance(before, Some(before), None, None, false);
            let issued = grant(before, 7);
            b.issue(&issued);
            b.register_with_resolution(&issued, child, (true, true), None, None, false);
            assert!(TearingLaunch::capture(&b, 17, 30, 7, child).is_none());
            b.pending = None;
            b.register_with_resolution(&issued, child, (true, true), None, None, true);
            for (owner, login, app, peer) in [(18,30,7,child),(17,31,7,child),(17,30,8,child),
                (17,30,7,identity(10,2,91,12))] {
                assert!(TearingLaunch::capture(&b, owner, login, app, peer).is_none());
            }
            let lease = TearingLaunch::capture(&b, 17, 30, 7, child).unwrap();
            assert!(!lease.active_in(&b));
            b.advance(before, Some(active), Some(7), None, false);
            assert!(lease.active_in(&b));
            b.advance(active, Some(view(17,31,Some(7),11)), None, None, true);
            assert!(!lease.active_in(&b));
        }

        #[test]
        fn w52_tearing_off_withdraws_only_the_original_observer_without_rearming() {
            let before = view(17, 30, None, 10);
            let current = view(17, 30, Some(7), 11);
            let child = identity(10, 2, 90, 12);
            let mut b = Book::new();
            b.advance(before, Some(before), None, None, false);
            let issued = grant(before, 7);
            b.issue(&issued);
            b.register_with_resolution(&issued, child, (true, true), None, None, true);
            let lease = TearingLaunch::capture(&b, 17, 30, 7, child).unwrap();
            let destination = TearingDestination {
                peer: (12, 120), compositor: (2, 12), scope: (1, 2), view: 3, output: 4,
            };
            let signal = std::sync::Arc::new(tokio::sync::watch::channel(false).0);
            let other = std::sync::Arc::new(tokio::sync::watch::channel(false).0);
            assert!(!b.bind_tearing(lease, destination, &signal)); // Before proven start.
            b.advance(before, Some(current), Some(7), None, false);
            assert!(b.capture_tearing_off(current).is_none()); // Preference alone.
            assert!(b.bind_tearing(lease, destination, &signal));
            for scope in [view(18,30,Some(7),11), view(17,31,Some(7),11), view(17,30,Some(8),11),
                          view(17,30,Some(7),12)] {
                assert!(b.capture_tearing_off(scope).is_none());
            }
            let original = b.capture_tearing_off(current).unwrap();
            for destination in [TearingDestination { peer: (12, 121), ..destination },
                                TearingDestination { output: 9, ..destination },
                                TearingDestination { view: 4, ..destination },
                                TearingDestination { scope: (1, 9), ..destination },
                                TearingDestination { compositor: (3, 12), ..destination }] {
                assert!(!b.withdraw_tearing(&OriginalTearing { destination, ..original.clone() }));
            }
            assert!(!b.withdraw_tearing(&OriginalTearing {
                signal: std::sync::Arc::downgrade(&other), ..original.clone()
            }));
            assert!(!*signal.borrow() && !*other.borrow()); // Capture/stale edit has not saved Off.
            assert!(b.withdraw_tearing(&original));
            assert!(*signal.borrow() && !*other.borrow());
            assert!(!b.withdraw_tearing(&original));
            assert!(b.capture_tearing_off(current).is_none());
            assert!(!b.bind_tearing(lease, destination, &other)); // Off -> On is not a new ticket.
            assert!(lease.active_in(&b)); // No mutation to the general launch or its options.
            assert_eq!(b.tearing_preference(current), Some(true)); // Original launch setting, not live status.
        }

        #[test]
        fn w52_tearing_off_cannot_adopt_a_later_launch_or_an_expired_observer() {
            let before = view(17, 30, None, 10);
            let current = view(17, 30, Some(7), 11);
            let child = identity(10, 2, 90, 12);
            let mut b = Book::new();
            b.advance(before, Some(before), None, None, false);
            let issued = grant(before, 7);
            b.issue(&issued);
            b.register_with_resolution(&issued, child, (true, true), None, None, true);
            let first = TearingLaunch::capture(&b, 17, 30, 7, child).unwrap();
            b.advance(before, Some(current), Some(7), None, false);
            let destination = TearingDestination {
                peer: (12, 120), compositor: (2, 12), scope: (1, 2), view: 3, output: 4,
            };
            let signal = std::sync::Arc::new(tokio::sync::watch::channel(false).0);
            assert!(b.bind_tearing(first, destination, &signal));
            let stale = b.capture_tearing_off(current).unwrap();
            drop(signal);
            assert!(b.capture_tearing_off(current).is_none());
            assert!(!b.withdraw_tearing(&stale)); // Expiry does not restore authorization.
            let next = grant(current, 7);
            let next_view = view(17, 30, Some(7), 12);
            b.issue(&next);
            b.register_with_resolution(&next, child, (true, true), None, None, true);
            let second = TearingLaunch::capture(&b, 17, 30, 7, child).unwrap();
            b.advance(current, Some(next_view), Some(7), None, false);
            let replacement = std::sync::Arc::new(tokio::sync::watch::channel(false).0);
            assert!(b.bind_tearing(second, destination, &replacement));
            assert!(!b.withdraw_tearing(&stale) && !*replacement.borrow());
        }

        #[test]
        fn w52_tearing_preference_reads_only_the_confirmed_managed_child_scope() {
            let before = view(17, 30, None, 10);
            let active = view(17, 30, Some(7), 11);
            let child = identity(10, 2, 90, 12);
            for allowed in [false, true] {
                let mut b = Book::new();
                let now = Instant::now();
                b.advance_at(before, Some(before), None, None, false, now);
                let issued = grant(before, 7);
                b.issue(&issued);
                b.register_ticket(&issued, child, Some(ClassifiedPolicy {
                    eligibility: (true, true), texture_clear: false, frame_limit: None,
                }), None, allowed, now);
                assert_eq!(b.tearing_preference(active), None, "pending isn't this live launch");
                b.advance_at(before, Some(active), Some(7), None, false, now);
                assert_eq!(b.tearing_preference(active), Some(allowed));
                for wrong in [view(14, 30, Some(7), 11), view(17, 31, Some(7), 11),
                    view(17, 30, Some(8), 11), view(17, 30, Some(7), 12), before] {
                    assert_eq!(b.tearing_preference(wrong), None);
                }
                b.retire(child);
                assert_eq!(b.tearing_preference(active), None);
            }
            let mut b = Book::new();
            let now = Instant::now();
            b.advance_at(before, Some(before), None, None, false, now);
            let issued = grant(before, 7);
            b.issue(&issued);
            b.register_ticket(&issued, child, None, None, false, now);
            b.advance_at(before, Some(active), Some(7), None, false, now);
            assert_eq!(b.tearing_preference(active), None, "unmanaged isn't Off");
        }

        #[test]
        fn w19_render_launch_rejects_wrong_scope_reconnect_and_stale_exit() {
            let before = view(17, 30, None, 10);
            let active = view(17, 30, Some(7), 11);
            let old = identity(10, 2, 40, 12);
            let child = identity(10, 2, 90, 12);
            let mut b = Book::new();
            b.advance(before, Some(before), None, None, false);
            b.register(&grant(view(17, 29, None, 10), 7), old, (true, true));
            assert!(b.pending.is_none());
            let issued = grant(before, 7);
            b.issue(&issued);
            b.register(&grant(before, 7), child, (true, true));
            assert!(b.pending.is_none()); // Same scope, different immutable claim.
            let frame_limit = LaunchFrameLimitSource::AuroraStaticRequest { fps: 60 };
            b.register_with_resolution(&issued, child, (true, false), None, Some(frame_limit), false);
            assert!(b.active.is_none());
            b.retire(old);
            assert!(b.pending.is_some());
            b.advance(before, Some(active), Some(7), None, false);
            let accepted = b.active.unwrap();
            assert_eq!(accepted.root, child);
            assert_eq!(accepted.expected, active);
            assert_eq!(accepted.frame_limit, Some(frame_limit));
            b.advance(active, Some(active), None, None, true);
            assert!(b.active.is_none());
            b.advance(active, Some(active), Some(7), None, false);
            assert!(b.view.is_none() && b.active.is_none());

            let logged_again = view(17, 31, None, 12);
            b.advance(active, Some(logged_again), None, None, false);
            b.register(&grant(before, 7), old, (true, true));
            assert!(b.pending.is_none());
            let retry = grant(logged_again, 7);
            b.issue(&retry);
            b.register(&retry, child, (true, true));
            assert!(b.pending.is_some());
            b.advance(logged_again, Some(logged_again), None, Some(7), false);
            assert!(b.pending.is_none() && b.active.is_none());
            assert_eq!(retry.claim.load(std::sync::atomic::Ordering::Acquire), super::super::LAUNCH_RETIRED);
        }

        #[test]
        fn w23_managed_resolution_freezes_permission_and_retires_old_receipts() {
            use super::super::game_resolution::{managed_limit, select_policy};
            let inherited = select_policy(None, false, || Some(("1280x800".into(), true))).unwrap();
            let limit = managed_limit(Some(&inherited.0), false).unwrap();
            assert_eq!(limit, ManagedResolutionLimit { width: 1280, height: 800, allow_internal: false });
            assert!(managed_limit(Some(&inherited.0), true).unwrap().allow_internal);
            let explicit = select_policy(Some("1920x1080"), true, || panic!("global must not override title")).unwrap();
            assert_eq!(managed_limit(Some(&explicit.0), true).unwrap().width, 1920);
            assert!(managed_limit(Some("Native"), true).is_none());
            assert!(managed_limit(None, true).is_none());
            assert!(managed_limit(Some("bad"), true).is_none());
            let mut origin = CommandOrigin::of(&Command::new("/fixture/game"), false);
            origin.freeze_resolution(Some(limit));
            assert_eq!(origin.resolution(), Some(limit));

            let now = Instant::now();
            let before = view(1, 2, None, 3);
            let running = view(1, 2, Some(7), 4);
            let root = identity(10, 2, 30, 12);
            let mut b = Book::new();
            b.advance(before, Some(before), None, None, false);
            let g = grant(before, 7);
            b.issue(&g);
            b.register_with_resolution(&g, root, (true, true), Some(limit), None, false);
            assert!(b.active.is_none());
            b.advance(before, Some(running), Some(7), None, false);
            let t = b.active.unwrap();
            let (first, frozen) = b.claim_resolution(t, now).unwrap();
            assert_eq!(frozen, limit);
            assert!(b.begin_resolution(first, (4, 8, 1), now));
            assert_eq!(b.read_resolution(running, now), Some(ManagedResolutionStatus::Pending));
            assert!(!b.confirm_resolution(first, (4, 9, 1), 0, 800, 600, 1, now));
            assert!(!b.confirm_resolution(first, (4, 8, 1), 0, 1920, 1080, 1, now));
            assert!(b.confirm_resolution(first, (4, 8, 1), 0, 800, 600, 1, now));
            assert_eq!(b.read_resolution(running, now), Some(ManagedResolutionStatus::Applied { width: 800, height: 600 }));
            assert_eq!(b.read_resolution(running, now + RESOLUTION_TTL), None);
            let (second, _) = b.claim_resolution(t, now).unwrap();
            b.release_resolution(first);
            assert!(b.begin_resolution(second, (4, 8, 1), now));
            assert!(!b.confirm_resolution(first, (4, 8, 1), 0, 800, 600, 2, now));
            assert!(b.confirm_resolution(second, (4, 8, 1), 1, 0, 0, 0, now));
            assert_eq!(b.read_resolution(running, now), Some(ManagedResolutionStatus::Rejected));
            let exit = view(1, 2, None, 5);
            b.advance(running, Some(exit), None, None, false);
            assert!(b.read_resolution(running, now).is_none());
            let same_app_generation = grant(exit, 7);
            b.issue(&same_app_generation);
            b.register_with_resolution(&same_app_generation, identity(10, 2, 41, 12), (true, true), Some(limit), None, false);
            b.advance(exit, Some(view(1, 2, Some(7), 6)), Some(7), None, false);
            assert!(b.watch_mut(second).is_none());
            assert!(b.read_resolution(view(1, 2, Some(7), 6), now).is_none());
        }

        #[test]
        fn w52_unclassified_native_launch_attests_only_the_confirmed_exact_process() {
            let now = Instant::now();
            let open = view(17, 30, None, 10);
            let active = view(17, 30, Some(7), 11);
            let root = identity(10, 3, 7, 100);
            let peer = identity(12, 10, 9, 100);
            let read = |pid| [root, peer].into_iter().find(|p| p.pid == pid);
            let mut b = Book::new();
            b.advance_at(open, Some(open), None, None, false, now);
            let issued = grant(open, 7);
            b.issue(&issued);
            let dormant_limit = Some(ManagedResolutionLimit {
                width: 1280, height: 800, allow_internal: false,
            });
            b.register_claimed(&issued, root, None, dormant_limit, true, now);
            assert!(b.pending.is_none()); // A ticket issued, but not claimed at spawn.
            let mut cmd = Command::new("fixture-never-spawned");
            assert!(super::super::bind_launch_generation(&mut cmd, 7, Some(&issued)).is_some());
            b.register_claimed(&issued, root, None, dormant_limit, true, now);
            assert!(super::super::bind_launch_generation(&mut cmd, 7, Some(&issued)).is_none());
            b.register_claimed(&issued, identity(20, 3, 9, 100), None, None, true, now);
            let pending = b.pending.unwrap();
            assert_eq!(pending.root, root); // Never replace a claimed root.
            assert_eq!((pending.policy, pending.resolution, pending.frame_limit, pending.allow_tearing),
                (None, None, None, false));
            assert!(TearingLaunch::capture(&b, 17, 30, 7, root).is_none());
            assert!(!verify_stable_process(|| b.process_ticket(active), peer.pid, peer.birth, read));
            b.advance_at(open, Some(active), Some(7), None, false, now + Duration::from_secs(1));
            assert!(verify_stable_process(|| b.process_ticket(active), peer.pid, peer.birth, read));
            assert!(!verify_stable_process(|| b.process_ticket(active), peer.pid, 10, read));
            assert!(!verify_stable_process(|| b.process_ticket(view(18, 30, Some(7), 11)), peer.pid, peer.birth, read));
            assert!(!verify_stable_process(|| b.process_ticket(view(17, 31, Some(7), 11)), peer.pid, peer.birth, read));
            assert!(!verify_stable_process(|| b.process_ticket(view(17, 30, Some(8), 11)), peer.pid, peer.birth, read));
            assert!(!verify_stable_process(|| b.process_ticket(view(17, 30, Some(7), 10)), peer.pid, peer.birth, read));
            let other_uid = identity(12, 10, 9, 101);
            assert!(!verify_stable_process(|| b.process_ticket(active), peer.pid, peer.birth, |pid|
                [root, other_uid].into_iter().find(|p| p.pid == pid)));
            let replacement = identity(10, 3, 8, 100);
            assert!(!verify_stable_process(|| b.process_ticket(active), peer.pid, peer.birth, |pid|
                [replacement, peer].into_iter().find(|p| p.pid == pid)));
            let calls = std::cell::Cell::new(0);
            assert!(!verify_stable_process(|| {
                calls.set(calls.get() + 1);
                b.process_ticket(active).filter(|_| calls.get() == 1)
            }, peer.pid, peer.birth, read));
            assert_eq!(calls.get(), 2); // Revocation between the two snapshots.
            b.retire(root);
            assert!(b.process_ticket(active).is_none());
        }

        #[test]
        fn w52_launch_process_proof_expires_before_start_or_on_reconnect_and_relaunch() {
            let now = Instant::now();
            let open = view(17, 30, None, 10);
            let active = view(17, 30, Some(7), 11);
            let root = identity(10, 3, 7, 100);
            let make_pending = || {
                let mut b = Book::new();
                b.advance_at(open, Some(open), None, None, false, now);
                let issued = grant(open, 7);
                b.issue(&issued);
                let mut cmd = Command::new("fixture-never-spawned");
                super::super::bind_launch_generation(&mut cmd, 7, Some(&issued)).unwrap();
                b.register_claimed(&issued, root, None, None, false, now);
                b
            };
            let mut late = make_pending();
            late.advance_at(open, Some(active), Some(7), None, false, now + LAUNCH_PROCESS_START_TTL);
            assert!(late.process_ticket(active).is_none());
            let mut cancelled = make_pending();
            cancelled.advance_at(open, Some(open), None, Some(7), false, now);
            cancelled.advance_at(open, Some(active), Some(7), None, false, now);
            assert!(cancelled.process_ticket(active).is_none());
            let mut disconnect = make_pending();
            disconnect.advance_at(open, Some(active), Some(7), None, false, now);
            assert!(disconnect.process_ticket(active).is_some());
            disconnect.advance_at(active, Some(active), None, None, true, now);
            disconnect.advance_at(active, Some(active), Some(7), None, false, now);
            assert!(disconnect.process_ticket(active).is_none());
            let mut relaunch = make_pending();
            relaunch.advance_at(open, Some(active), Some(7), None, false, now);
            let stopped = view(17, 30, None, 12);
            relaunch.advance_at(active, Some(stopped), None, None, false, now);
            relaunch.advance_at(stopped, Some(view(17, 30, Some(7), 13)), Some(7), None, false, now);
            assert!(relaunch.process_ticket(view(17, 30, Some(7), 13)).is_none());
        }

        #[test]
        fn w52_hud_root_keeps_only_the_previously_proved_live_peer_after_clean_exit() {
            let root = identity(10, 3, 70, 100);
            let peer = identity(12, 10, 90, 100);
            let reparented = identity(12, 1, 90, 100);
            let read = |pid| [root, peer].into_iter().find(|p| p.pid == pid);
            assert!(in_lineage(root, peer.pid, peer.birth, read));
            assert!(!in_lineage(root, reparented.pid, reparented.birth,
                |pid| (pid == reparented.pid).then_some(reparented)));
            assert!(witnessed_peer_after_exit(root, peer, peer.pid, peer.birth,
                Some(reparented), false, true, true));
            for not_current in [None, Some(identity(12, 1, 91, 100)), Some(identity(12, 1, 90, 101))] {
                assert!(!witnessed_peer_after_exit(root, peer, peer.pid, peer.birth,
                    not_current, false, true, true));
            }
            for (root_present, clean, live) in [(true, true, true), (false, false, true), (false, true, false)] {
                assert!(!witnessed_peer_after_exit(root, peer, peer.pid, peer.birth,
                    Some(reparented), root_present, clean, live));
            }
            let unobserved = identity(13, 1, 90, 100);
            assert!(!witnessed_peer_after_exit(root, peer, unobserved.pid, unobserved.birth,
                Some(unobserved), false, true, true));
            assert!(!witnessed_peer_after_exit(root, root, root.pid, root.birth,
                Some(root), false, true, true));
        }

        #[test]
        fn w52_hud_root_retires_the_observation_scope_on_switch_exit_or_reconnect() {
            let now = Instant::now();
            let open = view(17, 30, None, 10);
            let playing = view(17, 30, Some(7), 11);
            let root = identity(10, 3, 70, 100);
            for (next, reset, retire) in [
                (Some(view(17, 30, Some(8), 12)), false, false),
                (Some(view(17, 30, None, 12)), false, false),
                (Some(playing), true, false),
                (Some(playing), false, true),
            ] {
                let mut b = Book::new();
                b.advance_at(open, Some(open), None, None, false, now);
                let issued = grant(open, 7);
                b.issue(&issued);
                let mut cmd = Command::new("fixture-never-spawned");
                super::super::bind_launch_generation(&mut cmd, 7, Some(&issued)).unwrap();
                b.register_claimed(&issued, root, None, None, false, now);
                b.advance_at(open, Some(playing), Some(7), None, false, now);
                let admitted = b.process_ticket(playing).unwrap();
                assert_eq!(admitted.root, root);
                assert_eq!((admitted.policy, admitted.frame_limit), (None, None));
                if retire { b.retire(root); } else {
                    b.advance_at(playing, next, None, None, reset, now);
                }
                assert!(b.process_ticket(playing).is_none());
            }
        }

        #[test]
        fn w19_render_launch_requires_live_same_uid_birth_and_strict_lineage() {
            let root = identity(10, 3, 7, 100);
            let middle = identity(11, 10, 8, 100);
            let peer = identity(12, 11, 9, 100);
            let read = |pid| [root, middle, peer].into_iter().find(|p| p.pid == pid);
            assert!(in_lineage(root, 10, 7, read));
            assert!(in_lineage(root, 12, 9, read));
            assert!(!in_lineage(root, 12, 10, read));
            for other in [identity(12, 11, 9, 101), identity(12, 3, 9, 100), identity(12, 11, 6, 100)] {
                assert!(!in_lineage(root, other.pid, other.birth, |id|
                    [root, middle, other].into_iter().find(|p| p.pid == id)));
            }
            let replaced = identity(10, 3, 8, 100);
            assert!(!in_lineage(root, 12, 9, |id| [replaced, middle, peer].into_iter().find(|p| p.pid == id)));
            let stat = format!("12 (spaces ) and parens) S 11 {}9", "0 ".repeat(17));
            assert_eq!(stat_identity(&stat, 12, 100), Some(peer));
            assert!(stat_identity(&stat.replace(" S ", " Z "), 12, 100).is_none());
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    static BOOK: super::Mutex<Book> = super::Mutex::new(Book::new());

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn book() -> std::sync::MutexGuard<'static, Book> {
        BOOK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn process(pid: u32) -> Option<Process> {
        use std::os::unix::fs::MetadataExt;
        if pid <= 1 { return None; }
        let dir = format!("/proc/{pid}");
        let uid = std::fs::metadata(&dir).ok()?.uid();
        if uid != unsafe { libc::geteuid() } { return None; }
        stat_identity(&std::fs::read_to_string(format!("{dir}/stat")).ok()?, pid, uid)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn observed_login(owner: u64, revision: u64) -> u64 {
        book().view.filter(|v| v.owner == owner && v.revision == revision).map_or(0, |v| v.login)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn note_issued(grant: &LaunchGeneration) { book().issue(grant); }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn record_spawn(grant: &LaunchGeneration, child: u32, policy: Option<ClassifiedPolicy>,
        resolution: Option<ManagedResolutionLimit>, allow_tearing: bool) {
        let Some(root) = process(child).filter(|root| root.parent == std::process::id()) else { return; };
        book().register_claimed(grant, root, policy, resolution, allow_tearing, Instant::now());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn tracked_root(app: AppId, pid: u32) -> Option<Process> {
        let root = process(pid)?;
        let b = book();
        [b.pending, b.active].into_iter().flatten().any(|t| t.expected.playing == Some(app)
            && t.root.pid == root.pid && t.root.birth == root.birth).then_some(root)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn retire_root(root: Process) { book().retire(root); }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn observe(
        (owner, login, playing, revision): (u64, u64, Option<AppId>, u64),
        state: &crate::State, event: &crate::Event, confirmed_start: bool, transport_resumed: bool,
    ) {
        use crate::{Event, LaunchOutcome};
        let before = View { owner, login, playing, revision };
        let after = (state.steam_id != 0 && state.launch_epoch != 0 && state.phase == crate::state::Phase::LoggedIn
            && !matches!(state.link, crate::Link::Reconnecting { .. })).then_some(View {
            owner: state.steam_id, login: state.launch_epoch, playing: state.playing, revision: state.playing_revision,
        });
        let started = match event {
            Event::GameStarted { app_id } if confirmed_start && !transport_resumed => Some(*app_id),
            _ => None,
        };
        let cancelled = match event {
            Event::LaunchCancelled { app_id } => Some(*app_id),
            Event::LaunchScoped { scope, outcome: outcome @ (LaunchOutcome::Failed(_) | LaunchOutcome::Cancelled) }
                if state.matches_applied_launch_outcome(scope, outcome) => Some(scope.app_id),
            _ => None,
        };
        let reset = transport_resumed || matches!(event, Event::LoggedOut { .. } | Event::LoginFailed(_)
            | Event::LoginCancelled | Event::ConnectionError { .. } | Event::Link(crate::Link::Reconnecting { .. }));
        book().advance(before, after, started, cancelled, reset);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn policy(owner: u64, login: u64, app: AppId, revision: u64, pid: u32, birth: u64) -> Option<Policy> {
        verified_ticket(owner, login, app, revision, pid, birth)?.policy
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn texture_permission(owner:u64, login:u64, app:AppId, revision:u64, pid:u32, birth:u64) -> Option<bool> {
        // Same live native launch/lineage verifier as the rendering owner.
        // Audio's cached observations cannot confer sampler authority.
        let scope = View { owner, login, playing: Some(app), revision };
        let ticket = book().process_ticket(scope)?;
        if ticket.texture_clear.is_none() || !verify_stable_process(
            || book().process_ticket(scope).filter(|t| *t == ticket), pid, birth, process,
        ) { return None; }
        ticket.texture_clear
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn frame_limit_source(
        owner: u64, login: u64, app: AppId, revision: u64, pid: u32, birth: u64,
    ) -> Option<LaunchFrameLimitSource> {
        let scope = View { owner, login, playing: Some(app), revision };
        verified_observation(scope, pid, birth)
            .or_else(|| verified_ticket(owner, login, app, revision, pid, birth))?.frame_limit
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn tearing_preference(owner: u64, login: u64, app: AppId, revision: u64) -> Option<bool> {
        // Called on the UI thread. A contended or unknown ticket has no
        // readout; it never authorizes an operation or falls back to env.
        BOOK.try_lock().ok()?.tearing_preference(View { owner, login, playing: Some(app), revision })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn verify_process(owner: u64, login: u64, app: AppId, revision: u64, pid: u32, birth: u64) -> bool {
        let scope = View { owner, login, playing: Some(app), revision };
        verified_observation(scope, pid, birth).is_some()
    }

    // Only audio identity and the advisory HUD source use a retained witness.
    // The render/tearing/resolution authorization path still requires a live root.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn verified_observation(scope: View, pid: u32, birth: u64) -> Option<Ticket> {
        if pid <= 1 || birth == 0 { return None; }
        let (current, saved) = {
            let b = BOOK.lock().ok()?;
            let current = b.process_ticket(scope)?;
            let saved = b.observed_peers.iter().find(|w| w.matches(current, pid, birth)).cloned();
            (current, saved)
        };
        let current_ticket = || BOOK.lock().ok()?.process_ticket(scope).filter(|t| *t == current);
        if verify_stable_process(current_ticket, pid, birth, process) {
            let candidate = if saved.is_none() { PinnedLineage::capture(current, pid, birth) } else { None };
            let mut b = BOOK.lock().ok()?;
            if b.process_ticket(scope) != Some(current) { return None; }
            if let Some(candidate) = candidate {
                if !b.observed_peers.iter().any(|w| w.matches(current, pid, birth)) {
                    // Hard limit on process handles retained for one launch.
                    const MAX_OBSERVED_PEERS: usize = 8;
                    if b.observed_peers.len() >= MAX_OBSERVED_PEERS {
                        b.observed_peers.remove(0);
                    }
                    b.observed_peers.push(candidate);
                }
            }
            return Some(current);
        }
        let saved = saved?;
        if !saved.still_owns_after_exit(pid, birth) { return None; }
        let b = BOOK.lock().ok()?;
        (b.process_ticket(scope) == Some(current)
            && b.observed_peers.iter().any(|w| w.matches(current, pid, birth))).then_some(current)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn verified_ticket(owner: u64, login: u64, app: AppId, revision: u64, pid: u32, birth: u64) -> Option<Ticket> {
        let scope = View { owner, login, playing: Some(app), revision };
        let ticket = book().active.filter(|t| t.expected == scope && t.policy.is_some())?;
        // Do not hold the state lock during proc reads. Verify the exact same
        // ticket is still live before returning the classified policy.
        if !in_lineage(ticket.root, pid, birth, process) { return None; }
        let b = book();
        (b.view == Some(scope) && b.active == Some(ticket)).then_some(ticket)
    }
}

#[cfg(test)]
mod launch_generation_tests {
    use super::*;
    #[test]
    fn only_the_matching_child_gets_one_readonly_generation() {
        let key = std::ffi::OsStr::new("AURORA_LAUNCH_REVISION");
        let projected = |app, grant: Option<&LaunchGeneration>| {
            let mut cmd = Command::new("synthetic-never-spawned");
            cmd.env(key, "untrusted-launch-option");
            bind_launch_generation(&mut cmd, app, grant);
            cmd.get_envs().find(|(k, _)| *k == key).and_then(|(_, v)| v).map(|v| v.to_owned())
        };
        let parent = std::env::var_os(key);
        let mut book = LaunchGenerations::default();
        assert!(book.grant(3).is_none());
        book.observe(19, 41);
        let discarded = book.grant(80).unwrap();
        let old = book.grant(3).unwrap();
        assert!(projected(80, Some(&discarded)).is_none());
        let twin = old.clone();
        assert!(projected(4, Some(&old)).is_none());
        assert_eq!(projected(3, Some(&old)).as_deref(), Some(std::ffi::OsStr::new("42")));
        assert!(projected(3, Some(&twin)).is_none());
        book.observe(19, 42);
        let never_started = book.grant(3).unwrap();
        book.observe(20, 43);
        assert!(projected(3, Some(&never_started)).is_none());
        let fresh = book.grant(3).unwrap();
        assert_eq!(projected(3, Some(&fresh)).as_deref(), Some(std::ffi::OsStr::new("44")));
        assert!(projected(3, None).is_none());
        assert_eq!(std::env::var_os(key), parent);
    }
}

// In-process, non-serialized evidence of a PICS launch definition. Display
// labels and indices are not endpoints and cannot synthesize a command.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, PartialEq, Eq)]
struct DetailEntryDefinition([String; 6]);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DetailEntryDefinition {
    fn of(o: &model::LaunchOption) -> Self {
        Self([o.executable.clone(), o.arguments.clone(), o.working_dir.clone(),
              o.description.clone(), o.os_list.clone(), o.beta_key.clone()])
    }

    fn matches(&self, o: &model::LaunchOption) -> bool {
        let [exe, args, cwd, name, os, beta] = &self.0;
        exe == &o.executable && args == &o.arguments && cwd == &o.working_dir &&
            name == &o.description && os == &o.os_list && beta == &o.beta_key
    }

    fn catalog_matches(snapshot: &[Self], options: &[model::LaunchOption]) -> bool {
        snapshot.len() == options.len() &&
            snapshot.iter().zip(options).all(|(w, option)| w.matches(option))
    }

    fn unique_in(&self, options: &[model::LaunchOption]) -> Option<usize> {
        let mut matches = options.iter().enumerate().filter(|(_, o)| self.matches(o));
        let (i, _) = matches.next()?;
        matches.next().is_none().then_some(i)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, PartialEq, Eq)]
struct DetailEntryRuntime {
    bitness: Option<bool>,
    tool: Option<(String, PathBuf, Option<AppId>, Option<AppId>)>,
    runtime: Option<PathBuf>,
    steam_root: Option<PathBuf>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
struct DetailEntryChoice {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    dir: PathBuf,
    canonical: PathBuf,
    volume: local::odin_storage::LibraryId,
    branch: String,
    runtime: DetailEntryRuntime,
    mode: LaunchMode,
    controller: u8,
    online: bool,
    definition: DetailEntryDefinition,
    catalog: std::sync::Arc<[DetailEntryDefinition]>,
    used: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl PartialEq for DetailEntryChoice {
    fn eq(&self, other: &Self) -> bool { std::sync::Arc::ptr_eq(&self.used, &other.used) }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Eq for DetailEntryChoice {}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl std::fmt::Debug for DetailEntryChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DetailEntryChoice").field("app", &self.app).finish_non_exhaustive()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn claim_detail_entry(used: &std::sync::atomic::AtomicBool) -> bool {
    use std::sync::atomic::Ordering;
    used.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const DETAIL_CHOICE_STALE: &str = "The launch target changed during preparation. Press Play again.";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl DetailEntryChoice {
    // Reorder genuine, still-present metadata *only*. Never synthesize an
    // option, remove its siblings, alter a definition, or choose by index.
    fn project(&self, app: &OwnedApp, dir: &Path) -> Result<OwnedApp, String> {
        if self.app != app.app_id || self.dir != dir || !DetailEntryDefinition::catalog_matches(&self.catalog, &app.launch)
            || dir.canonicalize().ok().as_ref() != Some(&self.canonical)
            || self.volume.check_launch(dir).is_err()
            || local::manage::installed_branch_for(app.app_id, dir) != self.branch
            || odin_launch::private_play_root(app.app_id)?.is_some()
            || self.used.load(std::sync::atomic::Ordering::Acquire) {
            return Err(DETAIL_CHOICE_STALE.into());
        }
        let i = self.definition.unique_in(&app.launch).ok_or(DETAIL_CHOICE_STALE)?;
        let mut candidate = app.clone();
        candidate.launch[..=i].rotate_right(1);
        // Both complete apps go through the original plan and admission. A
        // choice cannot change native/Proton, runtime, route, or authentication.
        let (_, baseline) = linux::detail_entry_plan(app, dir)?;
        let (resolved, runtime) = linux::detail_entry_plan(&candidate, dir)?;
        if resolved != self.definition || runtime != self.runtime || baseline != self.runtime
            || checked_mode_for_launch(app, dir, self.controller, self.online)? != self.mode
            || checked_mode_for_launch(&candidate, dir, self.controller, self.online)? != self.mode {
            return Err(DETAIL_CHOICE_STALE.into());
        }
        Ok(candidate)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LaunchArgs {
    /// Display-only exact-copy choices for local Play. No command or string
    /// from the dropdown is ever interpreted as a path or command line.
    pub fn detail_entry_choices(&self, state: &crate::State, game: &model::InstalledGame)
        -> Result<Vec<(String, Self)>, String> {
        if game.state != model::InstallState::Installed || state.steam_id == 0 || state.launch_epoch == 0
            || state.phase != crate::state::Phase::LoggedIn || state.account == "demo" {
            return Ok(Vec::new());
        }
        let Some(app) = state.apps.as_ref().and_then(|a| a.get(&game.app_id)) else { return Ok(Vec::new()); };
        if app.app_id != game.app_id || app.launch.len() < 2 || odin_launch::private_play_root(app.app_id)?.is_some() {
            return Ok(Vec::new());
        }
        let dir = &game.install_dir;
        let mode = checked_mode_for_launch(app, dir, self.controller, state.online())?;
        if !matches!(mode, LaunchMode::Aurora | LaunchMode::NoSteam { .. }) { return Ok(Vec::new()); }
        let (_, runtime) = linux::detail_entry_plan(app, dir)?;
        let volume = local::odin_storage::scanned_library(&game.library).map_err(|_| DETAIL_CHOICE_STALE)?;
        let canonical = dir.canonicalize().map_err(|_| DETAIL_CHOICE_STALE)?;
        let branch = local::manage::installed_branch_for(app.app_id, dir);
        let catalog: std::sync::Arc<[DetailEntryDefinition]> = app.launch.iter()
            .map(DetailEntryDefinition::of).collect::<Vec<_>>().into();
        let mut rows = Vec::new();
        for o in &app.launch {
            let definition = DetailEntryDefinition::of(o);
            if !o.matches_branch(&branch) || o.executable.is_empty() || definition.unique_in(&app.launch).is_none()
                || odin_launch::validate(o, dir).is_err() { continue; }
            let witness = DetailEntryChoice { owner: state.steam_id, epoch: state.launch_epoch, app: app.app_id,
                dir: dir.to_owned(), canonical: canonical.clone(), volume: volume.clone(), branch: branch.clone(),
                runtime: runtime.clone(), mode: mode.clone(), controller: self.controller, online: state.online(),
                definition, catalog: catalog.clone(), used: Default::default() };
            if witness.project(app, dir).is_err() { continue; }
            let label: String = o.description.chars().filter(|c| !c.is_control()).take(96).collect();
            let mut receipt = Self::default();
            receipt.detail_entry = Some(Box::new(witness));
            rows.push((label.trim().to_owned(), receipt));
        }
        Ok(rows)
    }

    pub fn accept_detail_entry(mut self, state: &crate::State, game: &model::InstalledGame, mut receipt: Self)
        -> Result<Self, String> {
        let entry = receipt.detail_entry.take().ok_or(DETAIL_CHOICE_STALE)?;
        let current_volume = local::odin_storage::scanned_library(&game.library).map_err(|_| DETAIL_CHOICE_STALE)?;
        if state.phase != crate::state::Phase::LoggedIn || state.account == "demo"
            || state.steam_id != entry.owner || state.launch_epoch != entry.epoch
            || state.online() != entry.online || self.controller != entry.controller || game.app_id != entry.app
            || game.state != model::InstallState::Installed || entry.volume != current_volume {
            return Err(DETAIL_CHOICE_STALE.into());
        }
        let app = state.apps.as_ref().and_then(|a| a.get(&game.app_id)).ok_or(DETAIL_CHOICE_STALE)?;
        entry.project(app, &game.install_dir)?;
        // Only the entry is imported; keep current wrapper, input settings,
        // conflict, authorization and args from the original Library owner.
        self.detail_entry = Some(entry);
        Ok(self)
    }

    fn take_detail_projection(&self, app: &OwnedApp, dir: &Path, allows_mode: impl FnOnce(&LaunchMode) -> bool)
        -> Result<Option<OwnedApp>, String> {
        let Some(entry) = &self.detail_entry else { return Ok(None); };
        let generation = self.generation.as_ref().ok_or(DETAIL_CHOICE_STALE)?;
        if generation.owner != entry.owner || generation.login != entry.epoch || generation.app != entry.app
            || generation.claim.load(std::sync::atomic::Ordering::Acquire) != LAUNCH_AVAILABLE
            || !allows_mode(&entry.mode) { return Err(DETAIL_CHOICE_STALE.into()); }
        let chosen = entry.project(app, dir)?;
        if !claim_detail_entry(&entry.used) { return Err(DETAIL_CHOICE_STALE.into()); }
        Ok(Some(chosen))
    }
}

/// Arguments for starting an installed game: `user` comes from the player's
/// local Launch Options (eligible for `VAR=val` and `%command%` wrappers),
/// while `connect` comes from an untrusted remote invite, link, or Rich
/// Presence and is strictly validated by [`safe_connect_args`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LaunchArgs {
    #[serde(skip)]
    pub(crate) generation: Option<LaunchGeneration>,
    pub user: String,
    pub connect: String,
    /// Per-game Steam Input override (`0` = default, `1` = enable, `2` = disable).
    #[serde(default)]
    pub controller: u8,
    /// Explicit conflict-dialog choice for this launch only. Never load this
    /// from disk, links, or saved launch arguments.
    #[serde(skip)]
    pub(crate) skip_cloud_upload: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(skip)]
    plugin_wrappers: GamePluginWrappers,
    // One UI choice, retained across asynchronous preparation, never persisted.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(skip)]
    selected_copy: Option<Box<SelectedCopy<local::odin_storage::LibraryId>>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(skip)]
    detail_entry: Option<Box<DetailEntryChoice>>,
}

impl LaunchArgs {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn with_plugin_wrappers(mut self, approved: GamePluginWrappers) -> Self {
        self.plugin_wrappers = approved;
        self
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn plugin_wrappers(&self) -> &GamePluginWrappers {
        &self.plugin_wrappers
    }

    /// Start a player-selected shortcut with the same checked choices as a library launch.
    /// No remote connect arguments are accepted through the shortcut route.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn start_non_steam_with_wrappers(
        &self, exe: &str, steam_app_id: Option<u32>, start_dir: &str,
    ) -> Result<Option<Child>, String> {
        spawn_non_steam_inner(exe, &self.user, steam_app_id, start_dir, None, &self.plugin_wrappers)
    }

    /// Start the exact user-approved shortcut projection. None is an explicit
    /// automatic selection, not permission to re-read another shortcut's app-ID pin.
    pub fn start_scoped_non_steam(
        &self, exe: &str, steam_app_id: Option<u32>, start_dir: &str, compat_tool: Option<&str>,
    ) -> Result<Option<Child>, String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { spawn_non_steam_inner(exe, &self.user, steam_app_id, start_dir, Some(compat_tool), &self.plugin_wrappers) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { spawn_non_steam_inner(exe, &self.user, steam_app_id, start_dir, Some(compat_tool)) }
    }

    /// Validate local draft text without opening any file or starting a process.
    pub fn validate_shortcut_properties(exe: &str, start_dir: &str, args: &str) -> Result<(), String> {
        Self::validate_shortcut_target(exe)?;
        Self::validate_shortcut_start_dir(start_dir)?;
        Self::validate_shortcut_launch_options(args)
    }

    /// Separate pure validation entry points let Properties identify the input
    /// without parsing diagnostics or disclosing the player's text.
    pub fn validate_shortcut_target(exe: &str) -> Result<(), String> {
        if exe.contains('\0') { return Err("Invalid shortcut path".into()); }
        if shortcut_path_text(exe)?.trim().is_empty() { return Err("Invalid shortcut executable".into()); }
        Ok(())
    }

    pub fn validate_shortcut_start_dir(start_dir: &str) -> Result<(), String> {
        if start_dir.contains('\0') { return Err("Invalid shortcut path".into()); }
        shortcut_path_text(start_dir).map(|_| ())
    }

    pub fn validate_shortcut_launch_options(args: &str) -> Result<(), String> {
        validate_shortcut_args(args)
    }

    /// For the Wine picker only: the per-game Launch Options actually insert an
    /// outer program before the game. Plain assignments and game arguments
    /// are not wrappers. Do not expose the player's commands or values.
    pub fn wine_version_has_custom_wrapper(&self) -> bool {
        if UserOptions::parse(&self.user).wrapper.is_empty() {
            return false;
        }
        // The same composer as Play can remove an ineffective prefix. If it
        // rejects a custom wrapper, it cannot attest the selected Wine either.
        self.prepared_options().map_or(true, |opts| !opts.wrapper.is_empty())
    }

    fn prepared_options(&self) -> Result<UserOptions, String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let opts = odin_wrapper::prepare(&self.user, &self.plugin_wrappers.spec()?, false)?;
            if crate::odin_uri::enabled() {
                crate::odin_uri::check_wrapper(&opts.wrapper)?;
            }
            Ok(opts)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { Ok(UserOptions::parse(&self.user)) }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn with_selected_copy(mut self, game: &model::InstalledGame, volume: local::odin_storage::LibraryId) -> Self {
        self.selected_copy = Some(Box::new(SelectedCopy {
            app: game.app_id, dir: game.install_dir.clone(), volume,
        }));
        self
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn check_selected_copy(&self, app: AppId, dir: &Path) -> Result<(), String> {
        if let Some(entry) = &self.detail_entry
            && (app != entry.app || dir != entry.dir || dir.canonicalize().ok().as_ref() != Some(&entry.canonical)
                || entry.volume.check_launch(dir).is_err()) { return Err(DETAIL_CHOICE_STALE.into()); }
        check_copy(self.selected_copy.as_deref(), app, dir, |volume, path| volume.check_launch(path).is_ok())
    }

    /// Resume exactly the installation that triggered this conflict. Only
    /// launches without an explicit picker choice may use the default row.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn selected_install_dir(
        &self, app: AppId, installations: &[model::InstalledGame],
    ) -> Result<Option<PathBuf>, String> {
        let Some(copy) = &self.selected_copy else { return Ok(None) };
        if !local::odin_verify::manual_targets(app, installations)
            .any(|game| game.install_dir == copy.dir && game.library == copy.volume.root())
        {
            return Err(SELECTED_LIBRARY_CHANGED.into());
        }
        self.check_selected_copy(app, &copy.dir)?;
        Ok(Some(copy.dir.clone()))
    }

    pub fn without_automatic_cloud(mut self) -> Self {
        self.skip_cloud_upload = true;
        self
    }

    pub fn user(user: impl Into<String>) -> Self {
        Self { user: user.into(), ..Self::default() }
    }

    pub fn connect(connect: impl Into<String>) -> Self {
        Self { connect: connect.into(), ..Self::default() }
    }

    pub fn with_controller(mut self, controller: u8) -> Self {
        self.controller = controller;
        self
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod selected_copy_tests {
    use super::*;

    #[test]
    fn card_replaced_between_preflight_and_spawn() {
        let dir = Path::new("/sd/steamapps/common/Demo");
        let picked = SelectedCopy { app: 42, dir: dir.into(), volume: 7u64 };
        let check = |live| check_copy(Some(&picked), 42, dir, |id, _| Some(*id) == live);
        assert!(check(Some(7)).is_ok());
        assert!(check(Some(8)).is_err());
        assert!(check(None).is_err());
        assert!(check_copy(Some(&picked), 9, dir, |_, _| true).is_err());
        assert!(check_copy(Some(&picked), 42, Path::new("/internal"), |_, _| true).is_err());
        assert!(check_copy::<u64>(None, 42, dir, |_, _| panic!("no selection")).is_ok());
    }

    #[test]
    fn saved_launch_options_cannot_supply_a_volume() {
        let mut value = serde_json::to_value(LaunchArgs::user("-nointro")).unwrap();
        assert!(value.get("selected_copy").is_none());
        value["selected_copy"] = serde_json::json!({"app": 7});
        let parsed: LaunchArgs = serde_json::from_value(value).unwrap();
        assert!(parsed.selected_copy.is_none());
    }
}

/// Validate untrusted remote `connect` arguments fail-closed before launching.
pub fn safe_connect_args(connect: &str) -> Result<Vec<String>, String> {
    model::safe_connect_tokens(connect).map_err(|why| format!("refusing launch: {why}"))
}

/// Returns `true` when the user's launch wrapper chain already invokes
/// `armada-game-launch`, which performs its own pre-exec `/run/armada/session.sock`
/// notification.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wrapper_invokes_armada_game_launch(wrapper: &[String]) -> bool {
    wrapper.iter().any(|word| {
        word.rsplit(['/', '\\'])
            .next()
            .is_some_and(|name| name == "armada-game-launch")
    })
}

/// Attach an async-signal-safe `pre_exec` hook so the spawned child notifies
/// `/run/armada/session.sock` from its own PID (`SO_PEERCRED`), allowing
/// Armada's `pidfd_open` to clear `/run/armada/perf-state.json` automatically
/// when the game exits.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn attach_armada_game_launch_pre_exec(cmd: &mut Command, app_id: u32, wrapper: &[String]) {
    use std::os::unix::process::CommandExt;

    if app_id == 0 || wrapper_invokes_armada_game_launch(wrapper) {
        return;
    }
    if let Some(prepared) = armada_session::PreparedGameLaunchNotify::for_default_socket(app_id) {
        // SAFETY: `send_pre_exec` invokes only async-signal-safe libc syscalls
        // (`socket`, `setsockopt`, `connect`, `write`, `read`, `close`) on
        // pre-allocated data built before `fork()`.
        unsafe {
            cmd.pre_exec(move || {
                prepared.send_pre_exec();
                Ok(())
            });
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const VELA_NPUSR: &str = "VELA_NPUSR";

// The scalar spellings emitted by the audited Vela NPU SR integration.
// Empty allowlists recognize path operands for syntax checks only: a filename
// precheck cannot bind a later Vela open, and its default /tmp directory is not
// account-scoped. Never copy either filename from Steam's launch options.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const VELA_NPUSR_KEYS: [(&str, &[&str]); 8] = [
    (VELA_NPUSR, &["1"]),
    ("VELA_NPUSR_MODEL", &["cunny", "cunny_hq"]),
    ("VELA_NPUSR_RES", &["game", "480p", "540p", "600p", "648p", "720p", "800p"]),
    ("VELA_NPUSR_SHARP", &["0", "1", "2", "3"]),
    ("VELA_NPUSR_EDGEAA", &["0", "1", "2"]),
    ("VELA_NPUSR_IN_RES", &["auto", "540p", "600p", "720p", "800p", "960p"]),
    ("VELA_NPUSR_LIVE_FILE", &[]),
    ("VELA_NPUSR_LOG_FILE", &[]),
];

/// A one-launch projection from the freshly read account/AppID localconfig.
/// Only canonical static scalars survive. Do not store them in LaunchArgs,
/// the process environment, or a last-game cache.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) struct VelaNpusr([Option<&'static str>; VELA_NPUSR_KEYS.len()]);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn vela_npusr_namespace(name: &str) -> bool {
    name.eq_ignore_ascii_case(VELA_NPUSR)
        || name.get(..VELA_NPUSR.len() + 1).is_some_and(|p| p.eq_ignore_ascii_case("VELA_NPUSR_"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl VelaNpusr {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 2048 || raw.chars().any(|c| c.is_control() && c != '\t') {
            return None;
        }
        let (words, open_quote) = shell_words_with_quote(raw);
        if open_quote.is_some() {
            return None;
        }
        let mut commands = words.iter().enumerate().filter(|(_, word)| word.eq_ignore_ascii_case("%command%"));
        let (command, _) = commands.next()?;
        if commands.next().is_some() {
            return None;
        }

        // Read only the leading NAME=value words and, if present, the
        // assignment operands of a single env prefix (optionally after --).
        // Nothing from the raw wrapper, unrelated assignments, or argv is run.
        let count_assignments = |tokens: &[String]| tokens.iter().take_while(|word| {
            word.split_once('=').is_some_and(|(name, _)| is_env_name(name))
        }).count();
        let prefix = &words[..command];
        let mut end = count_assignments(prefix);
        if prefix.get(end).is_some_and(|w| matches!(w.as_str(), "env" | "/usr/bin/env" | "/bin/env")) {
            end += 1;
            if prefix.get(end).is_some_and(|w| w == "--") {
                end += 1;
            } else if prefix.get(end).is_some_and(|w| w.starts_with('-')) {
                return None;
            }
            end += count_assignments(&prefix[end..]);
        }

        let mut seen = [false; VELA_NPUSR_KEYS.len()];
        let mut values = [None; VELA_NPUSR_KEYS.len()];
        let mut has_scalar = false;
        for (index, word) in words.iter().enumerate() {
            if word.strip_prefix("--unset=").or_else(|| word.strip_prefix("-u")).is_some_and(vela_npusr_namespace) {
                return None;
            }
            let (name, value) = word.split_once('=').map_or((word.as_str(), None), |(k, v)| (k, Some(v)));
            if !vela_npusr_namespace(name) {
                continue;
            }
            let slot = VELA_NPUSR_KEYS.iter().position(|&(key, _)| key == name)?;
            let value = value?;
            if index >= end || seen[slot] {
                return None;
            }
            seen[slot] = true;
            let allowed = VELA_NPUSR_KEYS[slot].1;
            if !allowed.is_empty() {
                has_scalar = true;
                // An explicit blank clears that scalar; it must not fall
                // back to stale values, nor become a second assignment.
                if !value.is_empty() {
                    values[slot] = Some(allowed.iter().copied().find(|&v| v == value)?);
                }
            }
        }
        has_scalar.then_some(Self(values))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn apply_vela_npusr(cmd: &mut Command, opts: &UserOptions, imported: Option<VelaNpusr>) {
    for (slot, &(key, _)) in VELA_NPUSR_KEYS.iter().enumerate() {
        // An already-recorded set (including empty) or env_remove wins.
        if cmd.get_envs().any(|(name, _)| name == key) {
            continue;
        }
        // Local player options and their env wrapper take precedence.
        // They are applied by finish/wrap; stale inherited values are not.
        let explicit = opts.env.iter().any(|(name, _)| name == key)
            || odin_wrapper::wrapper_declares_env(&opts.wrapper, &[key])
            || odin_binding::wrapper_sets(&opts.wrapper, key)
            || opts.wrapper.windows(2).any(|pair| {
                matches!(pair[0].as_str(), "-u" | "--unset") && pair[1] == key
            })
            || opts.wrapper.iter().any(|word| {
                word.strip_prefix("--unset=").or_else(|| word.strip_prefix("-u")) == Some(key)
            });
        if !explicit && let Some(value) = imported.as_ref().and_then(|profile| profile.0[slot]) {
            cmd.env(key, value);
        } else {
            // Also strip inherited paths and unselected scalars on the two
            // owned-game routes if no eligible per-account config was read.
            cmd.env_remove(key);
        }
    }
}

pub fn spawn(
    app: &OwnedApp, install_dir: &Path, args: &LaunchArgs, overlay: Option<(u16, &str)>,
    _account_id: u32, _steam_root: Option<&Path>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] vela_npusr: Option<VelaNpusr>,
) -> Result<Child, String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if odin_launch::private_play_root(app.app_id)?.is_some() {
        return Err(odin_launch::PRIVATE_PLAY.into()); // NoSteam is not a fallback for private Play.
    }
    let connect = safe_connect_args(&args.connect)?;
    let opts = args.prepared_options()?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wine_pin = wine_version::binding(app.app_id)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wine_version::check_options(wine_pin.as_ref(), &opts)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    args.check_selected_copy(app.app_id, install_dir)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let detail_view = args.take_detail_projection(app,install_dir, |mode| matches!(mode, LaunchMode::NoSteam { .. }))?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let app = detail_view.as_ref().unwrap_or(app);
    #[allow(unused_mut)]
    let (mut cmd, _uses_proton) = command_for_detail(app, install_dir, &opts, &connect, args.controller, &args.user,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] args.detail_entry.as_deref())?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut origin = managed_render_launch::CommandOrigin::of(&cmd, _uses_proton);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        cmd.env_remove("AURORA_ODIN_SESSION");
        cmd.env_remove(runtime_config::ENV_ARM_GUEST_STEAMCLIENT);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    apply_vela_npusr(&mut cmd, &opts, vela_npusr);
    let (mut cmd, emulation) = finish(app, install_dir, &opts, &args.user, cmd,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &mut origin,
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::odin_uri::attach(app.app_id, &mut cmd, &opts.wrapper)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    apply_odin_launch_sdl_controller_env(
        &mut cmd,
        &opts,
        app.app_id,
        args.controller,
        _account_id,
        _steam_root,
        false,
    );
    #[cfg(target_os = "linux")]
    apply_vk_overlay_env(&mut cmd, overlay, app_overlay_enabled(app.app_id));
    #[cfg(not(target_os = "linux"))]
    let _ = overlay;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    args.check_selected_copy(app.app_id, install_dir)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    attach_armada_game_launch_pre_exec(&mut cmd, app.app_id, &opts.wrapper);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wine_version::recheck(app.app_id, wine_pin.as_ref(), &cmd)?;
    spawn_tracked_render_child(
        &mut cmd, app.app_id, args.generation.as_ref(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] args.detail_entry.is_some(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &origin,
    ).map(|child| {
        emulation.spawned(&child);
        child
    }).map_err(|e| format!("could not start {}: {e}", app.name))
}

/// Environment variables controlling Steam Input and controller bridging for
/// a launch with our `steamclient`.
pub(crate) fn steam_input_env_vars(
    app_override: u8,
    settings: &crate::pads::ControllerSettings,
    pads: Option<&str>,
) -> Vec<(&'static str, String)> {
    let decision = crate::pads::resolve_steam_input(app_override, &settings.families);
    let mut env = vec![
        (crate::pads::ENV_STEAM_INPUT, if decision.enabled { "1" } else { "0" }.to_string()),
        (crate::pads::ENV_INPUT_FAMILIES, format!("0x{:x}", decision.families_mask)),
        (crate::pads::ENV_INPUT_CALIBRATION, settings.calibration.encode()),
    ];
    if decision.enabled
        && decision.use_shm_bridge
        && let Some(name) = pads
    {
        env.push((crate::pads::ENV_PADS, name.to_string()));
    }
    env
}

fn map_pad_face_layout(
    layout: crate::pads::emulation::FaceButtonLayout,
) -> device_emulation::FaceButtonLayout {
    match layout {
        crate::pads::emulation::FaceButtonLayout::XboxABXY => {
            device_emulation::FaceButtonLayout::Xbox
        }
        crate::pads::emulation::FaceButtonLayout::NintendoABXY => {
            device_emulation::FaceButtonLayout::Nintendo
        }
    }
}

fn saved_face_layout_from_path(
    path: &Path,
    app_id: AppId,
) -> Option<device_emulation::FaceButtonLayout> {
    crate::pads::virtual_controller_face::load_saved_face_layout_from_path(path, app_id)
        .map(map_pad_face_layout)
}

fn effective_emulation_policy_with_face_layout(
    mut policy: device_emulation::DeviceEmulationPolicy,
    saved_face_layout: Option<device_emulation::FaceButtonLayout>,
) -> device_emulation::DeviceEmulationPolicy {
    let custom_defines_labels = policy.preset == device_emulation::DeviceEmulationPreset::Custom
        && policy
            .custom_env
            .contains_key(device_emulation::ENV_SDL_BUTTON_LABELS);
    if policy.face_layout.is_none() && !custom_defines_labels {
        policy.face_layout = saved_face_layout;
    }
    policy
}

fn apply_device_emulation_and_face_layout(
    app_id: AppId,
    user_launch_options: &str,
    cmd: &mut Command,
) -> device_emulation::EmulationExit {
    let saved_face = saved_face_layout_from_path(
        &crate::store::config_dir().join(crate::pads::virtual_controller_face::FILENAME),
        app_id,
    );
    let policy = effective_emulation_policy_with_face_layout(
        device_emulation::effective_policy(app_id),
        saved_face,
    );
    device_emulation::apply_for_scoped_launch(app_id, &policy, user_launch_options, cmd)
}

/// Extract the little-endian 16-bit vendor ID from a 32-hex-char SDL GUID.
pub(self) fn sdl_guid_vendor_id(guid: &str) -> Option<u16> {
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if &guid[12..16] != "0000" {
        return None;
    }
    let lo = u8::from_str_radix(&guid[8..10], 16).ok()?;
    let hi = u8::from_str_radix(&guid[10..12], 16).ok()?;
    Some(u16::from_le_bytes([lo, hi]))
}

/// True when `line`'s SDL GUID belongs to a standard first-party gamepad vendor
/// (`045e:*` Microsoft/Xbox, `054c:*` Sony, `057e:*` Nintendo, `28de:*` Valve)
/// that SDL2/SDL3 and Proton `winebus.sys` handle natively without host overrides.
pub(self) fn is_standard_sdl_gamepad_line(line: &str) -> bool {
    let Some(guid) = line.split(',').next() else {
        return false;
    };
    matches!(
        sdl_guid_vendor_id(guid),
        Some(0x045e | 0x054c | 0x057e | 0x28de)
    )
}

/// Fail-closed validation for a candidate `SDL_GAMECONTROLLERCONFIG` line after
/// repair (`RE-4 §4.1`). Rejects lines with control characters, invalid GUID,
/// missing all four stick axes (`leftx`/`lefty`/`rightx`/`righty`), out-of-range
/// indices, duplicate logical control keys, or conflicting physical inputs.
pub(self) fn validate_candidate_sdl_mapping(raw: &str) -> Result<(), &'static str> {
    use std::collections::{BTreeMap, BTreeSet};

    if raw.chars().any(char::is_control) {
        return Err("control character in SDL mapping");
    }
    let mut parts = raw.split(',');
    let Some(guid) = parts.next() else {
        return Err("missing SDL GUID");
    };
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid 32-hex SDL GUID");
    }
    if parts.next().is_none() {
        return Err("missing SDL device name");
    }

    let mut fields: Vec<(&str, &str)> = Vec::new();
    for field in parts {
        if field.is_empty() {
            continue;
        }
        let Some((k, v)) = field.split_once(':') else {
            return Err("malformed key:value token");
        };
        if k.is_empty() || v.is_empty() {
            return Err("empty key or value token");
        }
        fields.push((k, v));
    }

    let non_linux = fields
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("platform") && !v.eq_ignore_ascii_case("Linux"));
    let is_linux_xpad360 = !non_linux
        && guid[0..4].eq_ignore_ascii_case("0300")
        && guid[8..16].eq_ignore_ascii_case("5e040000")
        && guid[16..24].eq_ignore_ascii_case("8e020000")
        && &guid[28..32] == "0000";

    let parse_btn = |s: &str| -> Option<u16> {
        let d = s.strip_prefix('b')?;
        if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        d.parse().ok()
    };
    let parse_hat = |s: &str| -> Option<(u16, u8)> {
        let (h, m) = s.strip_prefix('h')?.split_once('.')?;
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mask = match m {
            "1" => 1,
            "2" => 2,
            "4" => 4,
            "8" => 8,
            _ => return None,
        };
        Some((h.parse().ok()?, mask))
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AxisHalf {
        Full,
        Pos,
        Neg,
    }
    let parse_axis = |s: &str| -> Option<(u16, AxisHalf)> {
        let (half, rest) = if let Some(r) = s.strip_prefix('+') {
            (AxisHalf::Pos, r)
        } else if let Some(r) = s.strip_prefix('-') {
            (AxisHalf::Neg, r)
        } else {
            (AxisHalf::Full, s)
        };
        let rest = rest.strip_suffix('~').unwrap_or(rest);
        let d = rest.strip_prefix('a')?;
        if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((d.parse().ok()?, half))
    };

    let has_xpad_dpad_buttons = is_linux_xpad360
        && ["dpup", "dpdown", "dpleft", "dpright"].into_iter().all(|key| {
            fields
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .and_then(|(_, v)| parse_btn(v))
                .is_some_and(|b| (11..=14).contains(&b))
        });

    let (max_buttons, max_axes, max_hats) = if is_linux_xpad360 {
        (if has_xpad_dpad_buttons { 15u16 } else { 11u16 }, 6u16, 1u16)
    } else {
        (128u16, 64u16, 16u16)
    };

    let mut seen_logical: BTreeSet<String> = BTreeSet::new();
    let mut seen_buttons: BTreeSet<u16> = BTreeSet::new();
    let mut seen_hats: BTreeSet<(u16, u8)> = BTreeSet::new();
    let mut seen_axes: BTreeMap<u16, Vec<AxisHalf>> = BTreeMap::new();
    let mut stick_axes: BTreeSet<&'static str> = BTreeSet::new();

    for &(key, val) in &fields {
        let lower = key.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "platform" | "crc" | "hint" | "sdk" | "type" | "face"
        ) {
            continue;
        }
        if !seen_logical.insert(lower.clone()) {
            return Err("duplicate logical control key");
        }
        if let Some(b) = parse_btn(val) {
            if b >= max_buttons {
                return Err("button index out of range");
            }
            if !seen_buttons.insert(b) {
                return Err("conflicting physical button index");
            }
        } else if let Some((h, mask)) = parse_hat(val) {
            if h >= max_hats {
                return Err("hat index out of range");
            }
            if !seen_hats.insert((h, mask)) {
                return Err("conflicting physical hat binding");
            }
        } else if let Some((a, half)) = parse_axis(val) {
            if a >= max_axes {
                return Err("axis index out of range");
            }
            let entry = seen_axes.entry(a).or_default();
            if entry.iter().any(|&e| e == AxisHalf::Full || half == AxisHalf::Full || e == half) {
                return Err("conflicting physical axis index");
            }
            entry.push(half);
        } else {
            return Err("malformed physical binding token");
        }

        let stripped = lower
            .strip_prefix('+')
            .or_else(|| lower.strip_prefix('-'))
            .unwrap_or(&lower);
        match stripped {
            "leftx" => { stick_axes.insert("leftx"); }
            "lefty" => { stick_axes.insert("lefty"); }
            "rightx" => { stick_axes.insert("rightx"); }
            "righty" => { stick_axes.insert("righty"); }
            _ => {}
        }
    }

    if stick_axes.is_empty() {
        return Err("missing all four stick axes (leftx/lefty/rightx/righty)");
    }
    if is_linux_xpad360 {
        for required in ["leftx", "lefty", "rightx", "righty"] {
            if !stick_axes.contains(required) {
                return Err("incomplete stick axes on Linux USB Xbox 360 mapping");
            }
        }
    }

    Ok(())
}

/// Filter un-remapped SDL mappings to on-demand non-standard generic gamepads
/// and apply repair + fail-closed validation (`RE-4 §4.1`).
pub(self) fn filter_and_validate_on_demand_mappings(mappings: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in mappings {
        if is_standard_sdl_gamepad_line(line) {
            continue;
        }
        let repaired = crate::pads::repair_sdl_mapping_line(line);
        if let Err(reason) = validate_candidate_sdl_mapping(&repaired) {
            tracing::warn!(reason, "dropping malformed SDL_GAMECONTROLLERCONFIG candidate line (fail-closed)");
            continue;
        }
        out.push(repaired.into_owned());
    }
    out
}

/// Other launch routes keep on-demand filtering (non-standard generic gamepads
/// only when un-remapped) and fail-closed validation.
fn apply_sdl_controller_env(cmd: &mut Command, ignore_translated_physical: bool) {
    let summary = crate::pads::connected_summary();
    let on_demand = filter_and_validate_on_demand_mappings(&summary.sdl_mappings);
    apply_legacy_sdl_mapping_env(cmd, &on_demand, || std::env::var("SDL_GAMECONTROLLERCONFIG").ok());
    apply_sdl_ignore_translated_devices(cmd, ignore_translated_physical, &summary.non_xbox_vid_pids);
}

fn apply_legacy_sdl_mapping_env(
    cmd: &mut Command, mappings: &[String], inherited: impl FnOnce() -> Option<String>,
) {
    if !mappings.is_empty() {
        let mut lines: Vec<String> = inherited()
            .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        for m in mappings {
            let m = crate::pads::repair_sdl_mapping_line(m);
            if !lines.iter().any(|existing| existing == m.as_ref()) {
                lines.push(m.into_owned());
            }
        }
        cmd.env("SDL_GAMECONTROLLERCONFIG", lines.join("\n"));
    }
}

/// Unified ARM64 launch-time `SDL_GAMECONTROLLERCONFIG` + ignore-list helper
/// shared by both `spawn()` and `spawn_with_steamclient()`.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn apply_odin_launch_sdl_controller_env(
    cmd: &mut Command,
    opts: &UserOptions,
    app_id: AppId,
    controller_override: u8,
    account_id: u32,
    steam_root: Option<&Path>,
    ignore_translated_physical: bool,
) {
    let summary = crate::pads::connected_summary();
    let non_xbox_vid_pids = summary.non_xbox_vid_pids.clone();
    let mode = crate::pads::effective_controller_override(app_id, controller_override);
    let families = crate::pads::settings().families;
    odin_binding::apply_launch_mapping_env(
        cmd,
        opts,
        summary,
        mode,
        &families,
        || {
            let choice = crate::input_config::app_binding(app_id);
            let root = steam_root.unwrap_or_else(|| Path::new(""));
            crate::input_config::binding_document(&choice, root, account_id, app_id)
        },
        |key| std::env::var_os(key),
    );
    apply_sdl_ignore_translated_devices(cmd, ignore_translated_physical, &non_xbox_vid_pids);
}

/// Suppress raw physical non-Xbox VID:PIDs only when the existing launch
/// path has an external virtual Xbox 360 pad translating them.
fn apply_sdl_ignore_translated_devices(
    cmd: &mut Command, ignore_translated_physical: bool, non_xbox_vid_pids: &[(u16, u16)],
) {
    if ignore_translated_physical && !non_xbox_vid_pids.is_empty() {
        let mut entries: Vec<String> = std::env::var("SDL_GAMECONTROLLER_IGNORE_DEVICES")
            .ok()
            .map(|s| s.split(',').map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        for (vid, pid) in non_xbox_vid_pids {
            let item = format!("0x{vid:04X}/0x{pid:04X}");
            if !entries.iter().any(|e| e.eq_ignore_ascii_case(&item)) {
                entries.push(item);
            }
        }
        if !entries.is_empty() {
            cmd.env("SDL_GAMECONTROLLER_IGNORE_DEVICES", entries.join(","));
        }
    }
}

/// Start a game with our steamclient: environment like a Steam launch, plus
/// the pipe and token for the DLL. The registry swap must be in place.
/// `pads` names the shared memory with the controllers XInput can't see.
pub fn spawn_with_steamclient(
    app: &OwnedApp, install_dir: &Path, args: &LaunchArgs, ipc_env: &str, account: &str,
    pads: Option<&str>, overlay: Option<(u16, &str)>, ignore_physical_pads: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] vela_npusr: Option<VelaNpusr>,
) -> Result<Child, String> {
    spawn_with_steamclient_route(app, install_dir, args, ipc_env, account, pads, overlay, ignore_physical_pads,
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        vela_npusr,
    ).map(|(child,_)|child)
}

/// Whether this actual successful launch staged the verified native ELF client.
/// This flag only restricts the optional read-only channel; it cannot grant input.
pub(crate) fn spawn_with_steamclient_route(
    app: &OwnedApp, install_dir: &Path, args: &LaunchArgs, ipc_env: &str, account: &str,
    pads: Option<&str>, overlay: Option<(u16, &str)>, ignore_physical_pads: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] vela_npusr: Option<VelaNpusr>,
) -> Result<(Child,bool), String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let private = odin_launch::private_play_root(app.app_id)?;
    let connect = safe_connect_args(&args.connect)?;
    let opts = args.prepared_options()?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wine_pin = wine_version::binding(app.app_id)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wine_version::check_options(wine_pin.as_ref(), &opts)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    args.check_selected_copy(app.app_id, install_dir)?;
    // session's optional initializer cannot carry a construction error. Refuse
    // an uninitialized private prefix before constructing the game command.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if private.is_some() && !prefix_knows_client(app, install_dir) {
        return Err("Private QA prefix initialization is incomplete; not launching the game.".into());
    }
    #[allow(unused_mut)]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let detail_view = args.take_detail_projection(app,install_dir, |mode| matches!(mode, LaunchMode::Aurora))?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let app = detail_view.as_ref().unwrap_or(app);
    let (mut cmd, uses_proton) = command_for_detail(app, install_dir, &opts, &connect, args.controller, &args.user,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] args.detail_entry.as_deref())?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut origin = managed_render_launch::CommandOrigin::of(&cmd, uses_proton);
    #[cfg(windows)]
    let _ = uses_proton;
    let id = app.app_id.to_string();
    let overlay_on = app_overlay_enabled(app.app_id);
    cmd.env(crate::ipc::protocol::ENV_IPC, ipc_env)
        .env("SteamOverlayGameId", &id)
        .env("SteamClientLaunch", "1")
        .env("SteamEnv", "1")
        .env("SteamAppUser", account)
        .env("SteamUser", account);
    if !overlay_on {
        cmd.env("AURORA_DISABLE_OVERLAY", "1");
    }
    apply_hotkey_env(&mut cmd);
    let ctrl_override = crate::pads::effective_controller_override(app.app_id, args.controller);
    let ctrl_settings = crate::pads::settings();
    for (k, v) in steam_input_env_vars(ctrl_override, &ctrl_settings, pads) {
        cmd.env(k, v);
    }
    if let Some(log) = std::env::var_os("STEAMINRUST_STEAMCLIENT_LOG") {
        cmd.env(crate::ipc::protocol::ENV_LOG, log);
    }
    // Proton: a Steam folder whose legacycompat/ DLLs are ours, which Proton
    // copies into the prefix. Proton's Wine also swaps any "steamclient64"
    // the game loads for its own bridge to the Steam client (lsteamclient)
    // unless PROTON_DISABLE_LSTEAMCLIENT is set. That bridge is also what
    // writes the registry entry naming the DLL, so a prefix without it yet
    // keeps the bridge for this one launch. The DLL draws the Shift+Tab
    // overlay inside D3D11 games and reaches the app over loopback.
    #[cfg(not(windows))]
    let (disable_lsteamclient, linux_guest_so) = {
        let plan = linux::plan(app, install_dir)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if private.is_some() { plan.verify_private_game_command(&cmd, app, install_dir)?; }
        if uses_proton {
            let root = local::find_steam_root().ok_or(if STANDALONE_ARM {
                odin_launch::ROOT
            } else {
                "Steam Play needs a Steam install for Proton"
            })?;
            cmd.env("STEAM_COMPAT_CLIENT_INSTALL_PATH", linux::client_shim(&root, app.app_id)?);
            if STANDALONE_ARM {
                cmd.env(runtime_config::ENV_ARM_GUEST_STEAMCLIENT, "1");
            }
            let knows = prefix_knows_client(app, install_dir);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if private.is_some() && !knows {
                return Err("Private QA prefix initialization is incomplete; not launching the game.".into());
            }
            if knows || STANDALONE_ARM {
                if !knows {
                    tracing::warn!(
                        app_id = app.app_id,
                        "{}: prefix user.reg missing ActiveProcess keys; enforcing PROTON_DISABLE_LSTEAMCLIENT=1 + lsteamclient=d anyway",
                        app.name
                    );
                }
                cmd.env("PROTON_DISABLE_LSTEAMCLIENT", "1");
                (true, None)
            } else {
                // `prefix_setup` normally ran first; if it failed, this launch keeps the bridge.
                tracing::info!("{}: new Proton prefix, Steam features from our steamclient from the next launch", app.name);
                (false, None)
            }
        } else {
            let binary_kind = runtime_config::resolve_linux_binary_kind(&plan.exe(install_dir), install_dir);
            let src_so = runtime_config::verified_linux_guest_so(binary_kind)
                .ok_or_else(|| format!("Aurora Linux guest steamclient.so is unavailable or invalid for {binary_kind:?}"))?;
            let staged_so = linux::stage_linux_guest_so(binary_kind, &src_so)?;
            linux::apply_linux_guest_env(&mut cmd, &staged_so);
            (false, Some(staged_so))
        }
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    apply_vela_npusr(&mut cmd, &opts, vela_npusr);
    let (mut cmd, emulation) = finish(app, install_dir, &opts, &args.user, cmd,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &mut origin,
    );
    #[cfg(not(windows))]
    if disable_lsteamclient {
        let merged = append_winedlloverrides(
            existing_cmd_env(&cmd, "WINEDLLOVERRIDES").as_deref(),
            "lsteamclient=d",
        );
        cmd.env("WINEDLLOVERRIDES", merged);
    }
    #[cfg(not(windows))]
    if let Some(staged_so) = linux_guest_so.as_deref() {
        cmd = linux::maybe_shadow_steam_sdk64(cmd, staged_so);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::odin_uri::attach(app.app_id, &mut cmd, &opts.wrapper)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let account_id = crate::store::find(account)
            .map(|saved| model::account_id(saved.steam_id))
            .unwrap_or(0);
        let steam_root = local::find_steam_root();
        apply_odin_launch_sdl_controller_env(
            &mut cmd,
            &opts,
            app.app_id,
            args.controller,
            account_id,
            steam_root.as_deref(),
            ignore_physical_pads,
        );
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    apply_sdl_controller_env(&mut cmd, ignore_physical_pads);
    #[cfg(target_os = "linux")]
    if apply_vk_overlay_env(&mut cmd, overlay, overlay_on) {
        // Vulkan overlay layer owns `overlay_port`; omit `/<overlay_port>` from
        // `STEAMINRUST_IPC` so Windows `steamclient{32,64}.dll` does not also
        // hook DXGI/D3D11 and contend for the same overlay socket.
        cmd.env(crate::ipc::protocol::ENV_IPC, strip_ipc_overlay_port(ipc_env));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = overlay;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    args.check_selected_copy(app.app_id, install_dir)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    attach_armada_game_launch_pre_exec(&mut cmd, app.app_id, &opts.wrapper);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(root) = private.as_deref() {
        if odin_launch::private_play_root(app.app_id)?.as_deref() != Some(root) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        linux::verify_private_shim_files(root)?;
        // Last command boundary: after all wrapper and generation bindings,
        // compare the complete selected plan, path env and exact argv again.
        // This source check still does not attest a descendant mount namespace.
        let plan = linux::plan(app, install_dir)?;
        plan.verify_private_game_command(&cmd, app, install_dir)?;
        linux::verify_private_child(&cmd, root, app.app_id, &plan.cwd(install_dir))?;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wine_version::recheck(app.app_id, wine_pin.as_ref(), &cmd)?;
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    let native_readable=!uses_proton && linux_guest_so.is_some() && private.is_none();
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    let native_readable=false;
    spawn_tracked_render_child(
        &mut cmd, app.app_id, args.generation.as_ref(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] args.detail_entry.is_some(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &origin,
    ).map(|child| {
        emulation.spawned(&child);
        (child, native_readable)
    }).map_err(|e| format!("could not start {}: {e}", app.name))
}

/// Start a non-Steam game the player added (program path, launch options).
/// A path pasted with quotes ("Copy as path") works too.
///
/// Linux: Windows programs run with Proton (the global choice, else Steam's
/// default), in a prefix of their own like Steam's shortcuts; anything else
/// runs directly (made executable first if it isn't). Windows: shortcuts,
/// batch files and programs that need admin rights start through the shell,
/// which gives no process to wait for (`None`).
pub fn spawn_non_steam(exe: &str, args: &str, steam_app_id: Option<u32>, start_dir: &str) -> Result<Option<Child>, String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { spawn_non_steam_inner(exe, args, steam_app_id, start_dir, None, &GamePluginWrappers::default()) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { spawn_non_steam_inner(exe, args, steam_app_id, start_dir, None) }
}

// A .vdf shortcut may surround a path containing spaces with one pair of
// double quotes. Do not silently repair a damaged field into a different path.
fn shortcut_path_text(raw: &str) -> Result<&str, String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Ok(inner)
    } else if s.starts_with('"') || s.ends_with('"') {
        Err("非 Steam 快捷方式路径的双引号不成对，请检查可执行文件或工作目录（working directory）。".into())
    } else {
        Ok(s)
    }
}

fn shortcut_working_dir(exe: &Path, raw: &str) -> Result<PathBuf, String> {
    let parent = exe.parent().unwrap_or(Path::new("."));
    let start = shortcut_path_text(raw)?;
    let cwd = if start.is_empty() { parent.to_owned() } else { parent.join(start) };
    if !cwd.is_dir() {
        return Err("working directory not found: 非 Steam 工作目录不存在或不可访问，请检查快捷方式。".into());
    }
    Ok(cwd)
}

#[cfg(any(not(windows), test))]
fn windows_shortcut_tool_pin(raw: Option<&str>) -> Result<Option<&str>, &'static str> {
    match raw {
        Some(name) if name.trim().eq_ignore_ascii_case(NATIVE) => {
            Err("Windows 快捷方式不能使用原生 Linux 工具。请在兼容性设置中选择已安装的 Proton（compatibility tool）。")
        }
        Some(name) if name.trim().eq_ignore_ascii_case(DEFAULT_PROTON) => Ok(None),
        // Leave validation (including control characters/invalid names) to
        // the normal strict compatibility-tool resolver.
        value => Ok(value),
    }
}

/// Resolve whether a non-Steam shortcut should launch through a compatibility
/// tool (`Ok(Some(pinned))`) or directly as a native executable (`Ok(None)`).
///
/// - Windows executables always use a compatibility tool (and reject `@native`).
/// - Non-Windows entries (such as `.apk` / Android packages pinned to
///   `lepton_armada`) also use compatibility-tool wrapping whenever an explicit
///   `app_proton(id)` tool other than `@native` is configured.
#[cfg(any(not(windows), test))]
fn non_steam_shortcut_compat_pin(
    is_windows: bool,
    saved: Option<&str>,
) -> Result<Option<Option<&str>>, &'static str> {
    if is_windows {
        return windows_shortcut_tool_pin(saved).map(Some);
    }
    let Some(raw) = saved else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(NATIVE) {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case(DEFAULT_PROTON) {
        return Ok(Some(None));
    }
    Ok(Some(Some(raw)))
}

/// Only an explicitly pinned, resolved Armada Lepton Android package needs
/// Valve liblepton's display alias. Never infer this from a filename alone or
/// from an automatic/default compatibility tool.
#[cfg(any(not(windows), test))]
fn lepton_apk_needs_wayland_alias(
    pinned: Option<&str>, tool: &local::compat::CompatTool, exe: &Path,
) -> bool {
    pinned.is_some_and(|name| name.trim() == "lepton_armada")
        && tool.name == "lepton_armada"
        && tool.is_android_runtime()
        && local::compat::is_android_package(exe)
}

/// Expand `CompatTool::commandline()` template arguments by substituting
/// `%verb%` with `verb` (e.g. `"waitforexitandrun"`). Classic Proton tools
/// with no declared template arguments fall back to `[verb]`.
#[cfg(any(not(windows), test))]
fn expand_compat_tool_template_args(template_args: &[String], verb: &str) -> Vec<String> {
    if template_args.is_empty() {
        vec![verb.to_owned()]
    } else {
        template_args
            .iter()
            .map(|arg| arg.replace("%verb%", verb))
            .collect()
    }
}

/// Build a compatibility-tool command respecting `CompatTool::commandline()`
/// (including custom `compatibilitytool.vdf` / `toolmanifest.vdf` templates
/// such as `lepton_armada`'s `"/lepton --android %verb%"`).
#[cfg(any(not(windows), test))]
fn build_compat_tool_command(
    tool: &local::compat::CompatTool,
    runtime: Option<&Path>,
    verb: &str,
    target: impl AsRef<std::ffi::OsStr>,
    args: &[String],
) -> Command {
    let (script, template_args) = tool
        .commandline()
        .unwrap_or_else(|| (tool.script(), Vec::new()));
    let mut cmd = match runtime {
        Some(entry) => {
            let mut c = Command::new(entry);
            c.arg(format!("--verb={verb}")).arg("--").arg(&script);
            c
        }
        None => Command::new(&script),
    };
    cmd.args(expand_compat_tool_template_args(&template_args, verb))
        .arg(target)
        .args(args);
    cmd
}

// Some(None) means an explicitly approved automatic choice.
fn shortcut_compat_choice(scoped: Option<Option<&str>>, legacy: impl FnOnce() -> Option<String>) -> Option<String> {
    match scoped {
        Some(pin) => pin.map(str::to_owned),
        None => legacy(),
    }
}

#[cfg(test)]
#[test]
fn w28_scoped_shortcut_does_not_read_legacy_numeric_pin() {
    assert_eq!(shortcut_compat_choice(Some(None), || panic!("legacy pin read")), None);
    assert_eq!(shortcut_compat_choice(Some(Some("lepton_armada")), || panic!("legacy pin read")).as_deref(), Some("lepton_armada"));
    assert_eq!(shortcut_compat_choice(None, || Some("legacy".into())).as_deref(), Some("legacy"));
    assert!(LaunchArgs::validate_shortcut_properties("/synthetic/game.exe", "", "--name \"fixture\"").is_ok());
    assert!(LaunchArgs::validate_shortcut_properties("/synthetic/game.exe", "", "\"unclosed").is_err());
}

fn validate_shortcut_args(raw: &str) -> Result<(), String> {
    if raw.contains('\0') || shell_words_with_quote(raw).1.is_some() {
        return Err("非 Steam 启动参数包含空字符或引号未闭合。请用成对引号括住含空格的参数；中文无需转义（launch options）。".into());
    }
    Ok(())
}

// These launch routes cannot prove the selected private game identity or
// contain all writes in its private root. The mode is the verified store
// scope, not an AppID/shortcut argument (even if that argument matches).
fn refuse_private_external_launch(private_play: bool) -> Result<(), String> {
    if private_play {
        Err("Private QA Play only supports the verified Aurora game launch; external launch stopped.".into())
    } else {
        Ok(())
    }
}

fn spawn_non_steam_inner(
    exe: &str, args: &str, steam_app_id: Option<u32>, start_dir: &str,
    scoped_pin: Option<Option<&str>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] wrappers: &GamePluginWrappers,
) -> Result<Option<Child>, String> {
    refuse_private_external_launch(crate::store::qa_play_active())?;
    let trimmed = shortcut_path_text(exe)?;
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("steam://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
    {
        return Err(format!(
            "Could not open external URL '{trimmed}' as a local game executable. Open external URLs in a browser instead."
        ));
    }
    let exe = PathBuf::from(trimmed);
    if !exe.is_file() {
        return Err("program file unavailable: 未找到非 Steam 游戏可执行文件，请检查快捷方式。".into());
    }
    // Resolve the executable before changing cwd; a relative executable must
    // not be looked up in a different folder on Windows vs Linux.
    let exe = std::path::absolute(exe).map_err(|e| format!("无法解析游戏可执行文件（executable）：{e}"))?;
    let cwd = shortcut_working_dir(&exe, start_dir)?;
    validate_shortcut_args(args)?;
    // The existing player-approved launch options carry this shortcut's
    // choices. Plugin metadata does not grant permission to start an exe.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let opts = odin_wrapper::prepare(args, &wrappers.spec()?, true)?;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let opts = UserOptions::parse(args);
    #[cfg(not(windows))]
    {
        let (mut cmd, _lepton_wayland_alias) = linux::non_steam(&exe, &opts.args, args, steam_app_id, scoped_pin)?;
        if STANDALONE_ARM {
            cmd.env_remove("AURORA_ODIN_SESSION");
        }
        cmd.current_dir(cwd);
        if let Some(id) = steam_app_id.filter(|&id| id != 0) {
            // Steamworks CGameID for a shortcut: ModID = shortcuts.vdf appid,
            // type = 2, underlying store AppID = 0. Keep the original profile ID
            // independent of the Proton prefix chosen for legacy Aurora saves.
            let game_id = ((u64::from(id) << 32) | (2 << 24)).to_string();
            cmd.env("STEAM_COMPAT_APP_ID", id.to_string())
                .env("SteamAppId", "0")
                .env("SteamGameId", &game_id)
                .env("SteamOverlayGameId", &game_id);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let cmd = {
            odin_wrapper::check_target(&opts, cmd.get_program())?;
            opts.wrap_for_game(cmd, &format!("shortcut:{}", steam_app_id.unwrap_or(0)))
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cmd = opts.wrap(cmd);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let cmd = odin_scope(cmd, steam_app_id);
        let mut cmd = cmd;
        // The original compositor marker has already been evaluated by
        // odin_scope (and WSI scrubbed). liblepton's alias is not evidence
        // of a Gamescope compositor, and must only reach this child.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        apply_lepton_wayland_alias(&mut cmd, _lepton_wayland_alias, &opts.wrapper, |key| std::env::var_os(key));
        apply_default_sdl_focus_loss_env(&mut cmd, &opts, |key| std::env::var_os(key));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let summary = crate::pads::connected_summary();
            let on_demand = odin_binding::select_on_demand_mappings(&summary.sdl_mappings, &[]);
            odin_binding::apply_guest_mapping_env(&mut cmd, &opts.wrapper, &on_demand, |key| std::env::var_os(key));
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if STANDALONE_ARM {
            apply_sdl_controller_env(&mut cmd, false);
        }
        crate::perf_profile::apply_to_command(&mut cmd, steam_app_id);
        let emulation = steam_app_id.filter(|&id| id != 0)
            .map(|id| apply_device_emulation_and_face_layout(id, args, &mut cmd));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(id) = steam_app_id.filter(|&id| id != 0) {
            attach_armada_game_launch_pre_exec(&mut cmd, id, &opts.wrapper);
        }
        return cmd.spawn().map(|child| {
            if let Some(emulation) = emulation { emulation.spawned(&child); }
            Some(child)
        }).map_err(|e| format!("couldn't start {}: {e}", exe.display()));
    }
    #[cfg(windows)]
    {
        let ext = exe.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if scoped_pin.is_some() && ext != "exe" {
            return Err("This shortcut requires a direct executable; shell launch is not approved.".into());
        }
        if scoped_pin.flatten().is_some_and(|pin| pin != NATIVE) {
            return Err("This compatibility choice is unavailable on Windows.".into());
        }
        if ext == "exe" {
            let mut cmd = Command::new(&exe);
            cmd.args(&opts.args).current_dir(&cwd);
            let mut cmd = opts.wrap(cmd);
            apply_default_sdl_focus_loss_env(&mut cmd, &opts, |key| std::env::var_os(key));
            crate::perf_profile::apply_to_command(&mut cmd, steam_app_id);
            let emulation = steam_app_id.filter(|&id| id != 0)
                .map(|id| apply_device_emulation_and_face_layout(id, args, &mut cmd));
            match cmd.spawn() {
                Ok(child) => {
                    if let Some(emulation) = emulation { emulation.spawned(&child); }
                    return Ok(Some(child));
                }
                // ERROR_ELEVATION_REQUIRED: the shell asks for admin rights.
                // The attempt guard drops before a handle-less shell fallback.
                Err(e) if e.raw_os_error() == Some(740) && scoped_pin.is_none() => {}
                Err(e) => return Err(format!("couldn't start {}: {e}", exe.display())),
            }
        }
        if !opts.args_only() {
            tracing::warn!("launch options: variables and wrappers don't apply to {} (opened through the Windows shell)", exe.display());
        }
        win::shell_open(&exe, &opts.args_line(), &cwd).map(|()| None)
    }
}

/// Linux: the Proton prefix folder for a non-Steam game, if it already exists on disk.
pub fn non_steam_compat_data(exe: &str, steam_app_id: Option<u32>) -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        let exe = PathBuf::from(exe.trim().trim_matches('"'));
        let root = local::find_steam_root()?;
        let data_dir = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")?.data_dir().to_path_buf();
        let (_, path) = linux::resolve_non_steam_compat(&exe, &root, &data_dir, steam_app_id);
        path.is_dir().then_some(path)
    }
    #[cfg(windows)]
    {
        let _ = (exe, steam_app_id);
        None
    }
}

/// Informational only. Do not select or create a prefix on the user's behalf.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn previous_shortcut_prefix(exe: &str, id: u32) -> bool {
    let Some(root) = local::find_steam_root().filter(|p| p.is_absolute()) else { return false };
    let Some(dirs) = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust") else { return false };
    linux::previous_shortcut_prefix(Path::new(exe.trim().trim_matches('"')), &root, dirs.data_dir(), id)
}

/// True for the Odin Sway launch environment, where Aurora must not add a
/// nested Gamescope merely to implement a saved resolution preference.
/// This reads the launcher's environment, not user-controlled game argv/env.
pub fn odin_sway_direct_resolution() -> bool {
    #[cfg(target_os = "linux")]
    {
        return game_resolution::odin_sway_parent(|key| std::env::var_os(key));
    }
    #[cfg(not(target_os = "linux"))]
    false
}

#[cfg(any(test, target_os = "linux"))]
mod game_resolution {
    use std::{
        ffi::OsStr,
        path::{Path, PathBuf},
        process::Command,
    };

    #[derive(Default)]
    pub(super) struct Outputs {
        // For external-only policy, never guess the target when there are mixed or unknown outputs.
        pub(super) external_only: bool,
        // First advertised (preferred) mode only when there is exactly one enabled output.
        pub(super) native: Option<(u16, u16)>,
    }

    /// Current supervisor identity wins over any stale Gamescope socket alias
    /// or child backend. A legacy dedicated native Wayland session may have
    /// consumed its "drm" role before exec; retain that identification only
    /// when there is no explicit contradictory compositor/desktop/probe role.
    pub(super) fn odin_sway_parent(
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> bool {
        let is = |key: &str, value: &str| env(key).as_deref() == Some(OsStr::new(value));
        let nonempty = |key: &str| env(key).is_some_and(|v| !v.is_empty());
        let odin = is("AURORA_ODIN_SESSION", "1");
        let drm = is("AURORA_WAYLAND_SESSION", "drm");
        let compositor = env("AURORA_COMPOSITOR");
        if let Some(kind) = compositor.as_deref().filter(|v| !v.is_empty()) {
            let sway = kind.to_str().is_some_and(|name| {
                let name = name.trim();
                name.eq_ignore_ascii_case("sway") || name.eq_ignore_ascii_case("sway-vk")
            });
            return sway && (odin || drm);
        }

        if is("AURORA_DESKTOP_FALLBACK_ACTIVE", "1")
            || is("AURORA_ISOLATED_PROBE", "1")
            || env("AURORA_WAYLAND_PROBE").is_some()
            || nonempty("AURORA_KWIN_SESSION")
            || !nonempty("WAYLAND_DISPLAY")
        {
            return false;
        }
        // Older dedicated launchers lack AURORA_COMPOSITOR. A Sway socket
        // and an Odin Wayland parent still identify the nested handoff, even
        // with a stale game-only compatibility socket in the parent.
        let nested = is("AURORA_WAYLAND_SESSION", "nested");
        let role_missing = !nonempty("AURORA_WAYLAND_SESSION");
        if odin && nonempty("SWAYSOCK") && (role_missing || drm || nested) {
            return true;
        }
        if (!role_missing && !drm) || nonempty("GAMESCOPE_WAYLAND_DISPLAY") {
            return false;
        }
        // A role marker alone is not a compositor identity. With no current
        // role marker, the old Odin/native-Wayland contract is sufficient.
        let sway_hint = nonempty("SWAYSOCK")
            || is("XDG_CURRENT_DESKTOP", "sway");
        odin || (drm && sway_hint)
    }

    /// Shared with Settings/Display. Default, malformed and unknown values have no effect.
    /// Treat an explicit per-game selection and its internal-display flag as one policy.
    pub(super) fn select_policy(
        game: Option<&str>, internal: bool, global: impl FnOnce() -> Option<(String, bool)>,
    ) -> Option<(String, bool)> {
        match game {
            Some(value) => Some((value.to_owned(), internal)),
            None => global(),
        }
    }

    // Read the same persisted per-title policy at the actual launch boundary.
    // The native direct path treats historical Default as inheritance. The
    // legacy non-direct path keeps its old explicit Default/no-wrapper meaning.
    pub(super) fn policy_for_launch(
        config: &super::runtime_config::AppRuntimeConfig,
        odin_sway_direct: bool,
        global: impl FnOnce() -> Option<(String, bool)>,
    ) -> Option<(String, bool)> {
        let selected = config.resolution_override.as_deref();
        let selected = if odin_sway_direct && selected == Some("Default") { None } else { selected };
        select_policy(selected, config.apply_resolution_to_internal, global)
    }

    // Native/unset means no finite cap. On managed Odin Sway the game's
    // own panel permission accompanies even an inherited mode.
    pub(super) fn managed_limit(selection: Option<&str>, app_internal: bool)
        -> Option<super::ManagedResolutionLimit>
    {
        let (width, height) = dimensions(selection?)?;
        Some(super::ManagedResolutionLimit {
            width: u32::from(width), height: u32::from(height), allow_internal: app_internal,
        })
    }

    pub(super) fn global_policy_at(path: &Path) -> Option<(String, bool)> {
        #[derive(serde::Deserialize)]
        struct DisplayPolicy {
            resolution_override: String,
            apply_resolution_to_internal: bool,
        }
        use std::io::Read;
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > 4096 { return None; }
        let mut bytes = Vec::new();
        std::fs::File::open(path).ok()?.take(4097).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 4096 { return None; }
        let cfg: DisplayPolicy = serde_json::from_slice(&bytes).ok()?;
        match cfg.resolution_override.as_str() {
            // Only the exact finite display presets, never a raw numeric
            // parser. Existing per-title custom policy is a separate path.
            "640x360" | "800x450" | "1024x576" | "1280x720" | "1280x800" |
            "1600x900" | "1920x1080" | "2560x1440" | "3840x2160" =>
                Some((cfg.resolution_override, cfg.apply_resolution_to_internal)),
            _ => None,
        }
    }

    fn dimensions(value: &str) -> Option<(u16, u16)> {
        let (w, h) = value.split_once('x')?;
        let dim = |s: &str| {
            s.parse::<u16>().ok().filter(|n| {
                (1..=16384).contains(n)
                    && s.bytes().all(|b| b.is_ascii_digit())
                    && !s.starts_with('0')
            })
        };
        Some((dim(w)?, dim(h)?))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn active_outputs() -> Outputs {
        let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
            return Outputs::default();
        };
        let mut active = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name();
            let Some((_, port)) = name.to_str().and_then(|s| s.split_once('-')) else {
                continue;
            };
            let read = |key| std::fs::read_to_string(e.path().join(key)).ok();
            if !read("status").is_some_and(|s| s.trim() == "connected")
                || !read("enabled").is_some_and(|s| s.trim() == "enabled")
            {
                continue;
            }
            let external = ["HDMI-", "DP-", "DVI-", "DVI-D-", "DVI-I-", "VGA-"]
                .iter()
                .any(|prefix| port.starts_with(*prefix));
            let preferred = read("modes").and_then(|s| s.lines().next().and_then(dimensions));
            active.push((external, preferred));
        }
        Outputs {
            external_only: !active.is_empty() && active.iter().all(|item| item.0),
            native: if active.len() == 1 { active[0].1 } else { None },
        }
    }

    /// Wrap only this title's argv on supported non-Odin-Sway sessions. Never
    /// transact a global xrandr or compositor mode.
    pub(super) fn prepare(
        cmd: Command,
        selection: Option<&str>,
        internal: bool,
        player_wrapper: &[String],
        odin_sway_direct: bool,
        outputs: impl FnOnce() -> Outputs,
        compositor: impl FnOnce() -> Option<PathBuf>,
    ) -> Command {
        let Some(mode) = selection else { return cmd };
        if mode == "Default"
            || (mode != "Native" && dimensions(mode).is_none())
            || player_wrapper
                .iter()
                .any(|w| Path::new(w).file_name() == Some(OsStr::new("gamescope")))
            || Path::new(cmd.get_program()).file_name() == Some(OsStr::new("gamescope"))
        {
            return cmd;
        }
        if odin_sway_direct {
            // Sway's physical DRM preferred mode is not its logical output
            // size. There is no general per-title virtual render-size cap in
            // this launch path. Preserve the selected policy and start the
            // original game rather than implying the cap was applied.
            if mode == "Native" {
                tracing::info!(resolution = mode, apply_to_internal = internal,
                    "Odin Sway direct launch: use existing application presentation");
            } else {
                tracing::warn!(resolution = mode, apply_to_internal = internal,
                    "per-game limit requested; awaits authenticated scoped compositor receipt, physical mode unchanged");
            }
            return cmd;
        }
        let dims = if !internal || mode == "Native" {
            let displays = outputs();
            if !internal && !displays.external_only {
                return cmd;
            }
            if mode == "Native" {
                displays.native
            } else {
                dimensions(mode)
            }
        } else {
            dimensions(mode)
        };
        let Some((w, h)) = dims else { return cmd };
        let Some(program) = compositor() else {
            return cmd;
        };
        let mut wrapped = Command::new(program);
        wrapped
            .args([
                "-f",
                "--expose-wayland",
                "-w",
                &w.to_string(),
                "-h",
                &h.to_string(),
                "--",
            ])
            .arg(cmd.get_program())
            .args(cmd.get_args());
        if let Some(cwd) = cmd.get_current_dir() {
            wrapped.current_dir(cwd);
        }
        for (k, v) in cmd.get_envs() {
            if let Some(v) = v {
                wrapped.env(k, v);
            } else {
                wrapped.env_remove(k);
            }
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut wrapped, 0);
        wrapped
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn odin_sway_public_gate_is_false_on_other_platforms() {
        assert!(!super::odin_sway_direct_resolution());
    }

    #[test]
    fn odin_sway_legacy_socket_beats_alias_only_for_an_owned_wayland_parent() {
        let identity = |extra: &[(&str, &str)], omit: &str| {
            let parent = [
                ("AURORA_ODIN_SESSION", "1"),
                ("WAYLAND_DISPLAY", "wayland-2"),
                ("SWAYSOCK", "/run/user/1000/sway-ipc.1000.1234.sock"),
                ("GAMESCOPE_WAYLAND_DISPLAY", "wayland-old"),
            ];
            odin_sway_parent(|key| {
                extra.iter().chain(parent.iter())
                    .find(|(name, _)| *name == key && *name != omit)
                    .map(|(_, value)| (*value).into())
            })
        };
        for role in ["", "drm", "nested"] {
            let role = [("AURORA_WAYLAND_SESSION", role)];
            assert!(identity(&role, ""));
            for omit in ["AURORA_ODIN_SESSION", "SWAYSOCK", "WAYLAND_DISPLAY"] {
                assert!(!identity(&role, omit));
            }
        }
        assert!(identity(&[], ""));
        assert!(identity(&[("AURORA_WAYLAND_SESSION", "nested")], "GAMESCOPE_WAYLAND_DISPLAY"));
        for exclusion in [
            ("AURORA_COMPOSITOR", "kwin"),
            ("AURORA_COMPOSITOR", "gamescope"),
            ("AURORA_COMPOSITOR", "unknown"),
            ("AURORA_WAYLAND_SESSION", "probe"),
            ("AURORA_KWIN_SESSION", "drm"),
            ("AURORA_WAYLAND_PROBE", "1"),
            ("AURORA_DESKTOP_FALLBACK_ACTIVE", "1"),
            ("AURORA_ISOLATED_PROBE", "1"),
        ] {
            assert!(!identity(&[exclusion], ""));
        }
    }

    #[test]
    fn odin_sway_parent_identity_is_independent_of_game_backend_and_old_aliases() {
        let classify = |vars: &[(&str, &str)]| {
            odin_sway_parent(|key| {
                vars.iter().find(|(name, _)| *name == key).map(|(_, v)| (*v).into())
            })
        };
        for kind in ["sway", "sway-vk"] {
            // Current supervisor identity remains authoritative on X11/Proton
            // and if a stale/liblepton-compatible Gamescope alias is present.
            assert!(classify(&[
                ("AURORA_ODIN_SESSION", "1"), ("AURORA_COMPOSITOR", kind),
                ("DISPLAY", ":2"), ("GAMESCOPE_WAYLAND_DISPLAY", "wayland-old"),
            ]));
            assert!(classify(&[
                ("AURORA_WAYLAND_SESSION", "drm"), ("AURORA_COMPOSITOR", kind),
                ("WAYLAND_DISPLAY", "wayland-1"),
            ]));
        }
        assert!(classify(&[
            ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
            ("GAMESCOPE_WAYLAND_DISPLAY", ""),
        ]));
        assert!(classify(&[
            ("AURORA_WAYLAND_SESSION", "drm"), ("SWAYSOCK", "/run/sway"),
            ("WAYLAND_DISPLAY", "wayland-1"),
        ]));
        for other in ["gamescope", "kwin", "unknown"] {
            assert!(!classify(&[
                ("AURORA_ODIN_SESSION", "1"), ("AURORA_COMPOSITOR", other),
                ("WAYLAND_DISPLAY", "wayland-1"),
            ]));
        }
        for flag in ["AURORA_DESKTOP_FALLBACK_ACTIVE", "AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE"] {
            assert!(!classify(&[
                ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
                (flag, "1"),
            ]));
        }
        assert!(!classify(&[
            ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
            ("AURORA_WAYLAND_PROBE", ""),
        ]));
        assert!(!classify(&[("AURORA_ODIN_SESSION", "1"), ("DISPLAY", ":2")]));
        assert!(!classify(&[
            ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
            ("GAMESCOPE_WAYLAND_DISPLAY", "wayland-gamescope"),
        ]));
        assert!(!classify(&[
            ("AURORA_COMPOSITOR", "sway"), ("WAYLAND_DISPLAY", "wayland-1"),
        ]));
        assert!(!classify(&[
            ("AURORA_WAYLAND_SESSION", "drm"), ("WAYLAND_DISPLAY", "wayland-1"),
        ]));
        assert!(!classify(&[
            ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
            ("AURORA_WAYLAND_SESSION", "probe"),
        ]));
        assert!(!classify(&[
            ("AURORA_ODIN_SESSION", "1"), ("WAYLAND_DISPLAY", "wayland-1"),
            ("AURORA_KWIN_SESSION", "drm"),
        ]));
        assert!(!classify(&[]));
    }

    #[test]
    fn odin_sway_saved_game_and_global_modes_preserve_exact_native_and_compat_command() {
        let direct = odin_sway_parent(|key| match key {
            "AURORA_ODIN_SESSION" => Some("1".into()),
            "AURORA_COMPOSITOR" => Some("sway-vk".into()),
            _ => None,
        });
        assert!(direct);
        let dir = tempfile::tempdir().unwrap();
        let global_path = dir.path().join("display_max_resolution.json");
        for mode in ["Default", "Native", "1920x1080", "1280x720", "1280x800", "2560x1440", "3840x2160",
            "1600x900", "1024x576", "800x450", "640x360", "bad"] {
            for internal in [false, true] {
                for global in [false, true] {
                    for compat in [false, true] {
                        for installed in [false, true] {
                            if global {
                                std::fs::write(&global_path, serde_json::json!({
                                    "resolution_override": mode,
                                    "apply_resolution_to_internal": internal,
                                }).to_string()).unwrap();
                            }
                            let policy = select_policy(
                                (!global).then_some(mode), internal, || {
                                    assert!(global);
                                    global_policy_at(&global_path)
                                },
                            );
                            let expected_selection = if global
                                && matches!(mode, "Default" | "Native" | "bad") { None } else { Some(mode) };
                            assert_eq!(policy.as_ref().map(|(v, _)| v.as_str()), expected_selection);
                            let mut game = Command::new(if compat { "proton" } else { "game" });
                            game.args(["--user-size", "1280x720"]).current_dir("title dir");
                            // Game-provided overrides are applied later and must
                            // not override the real parent's compositor identity.
                            game.env_remove("AURORA_ODIN_SESSION")
                                .env("AURORA_COMPOSITOR", "gamescope");
                            if compat {
                                game.env("PROTON_ENABLE_WAYLAND", "0")
                                    .env("DISPLAY", ":2").env_remove("WAYLAND_DISPLAY");
                            } else {
                                game.env("WAYLAND_DISPLAY", "wayland-1");
                            }
                            let original_program = game.get_program().to_owned();
                            let original_args: Vec<_> = game.get_args().map(OsStr::to_owned).collect();
                            let original_env: Vec<_> = game.get_envs().map(|(k,v)|
                                (k.to_owned(),v.map(OsStr::to_owned))).collect();
                            let called = std::cell::Cell::new(false);
                            let result = prepare(game, policy.as_ref().map(|(v, _)| v.as_str()),
                                policy.as_ref().is_some_and(|(_, apply)| *apply), &[], direct,
                                || panic!("must never probe a physical mode on Odin Sway"),
                                || { called.set(true); installed.then(|| "gamescope".into()) });
                            assert!(!called.get());
                            assert_eq!(result.get_program(), original_program.as_os_str());
                            assert_eq!(result.get_args().collect::<Vec<_>>(),
                                original_args.iter().map(|a| a.as_os_str()).collect::<Vec<_>>());
                            assert_eq!(result.get_envs().map(|(k,v)|
                                (k.to_owned(),v.map(OsStr::to_owned))).collect::<Vec<_>>(), original_env);
                            assert_eq!(result.get_current_dir(), Some(Path::new("title dir")));
                        }
                    }
                }
            }
        }
        // Absence of a selection and explicitly player-owned wrappers/programs
        // are not converted into new Aurora-owned compositor commands.
        for mode in [None, Some("Native"), Some("1280x720")] {
            let wrapper = vec!["/usr/bin/gamescope".to_owned(), "--custom".to_owned()];
            let cmd = prepare(Command::new("game"), mode, true, &wrapper, direct,
                || panic!("no probe"), || panic!("no nested wrap"));
            assert_eq!(cmd.get_program(), "game");
            let mut explicit = Command::new("/usr/bin/gamescope");
            explicit.args(["--custom", "--", "my-game"]);
            let cmd = prepare(explicit, mode, true, &[], direct,
                || panic!("no probe"), || panic!("no nested wrap"));
            assert_eq!(cmd.get_program(), "/usr/bin/gamescope");
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--custom", "--", "my-game"]);
        }
        // A non-Odin parent is not turned into Sway by the game's own env.
        let other = odin_sway_parent(|_| None);
        let mut game = Command::new("game");
        game.env("AURORA_ODIN_SESSION", "1").env("AURORA_COMPOSITOR", "sway");
        let cmd = prepare(game, Some("1280x720"), true, &[], other,
            || panic!("no probe for explicit internal mode"), || Some("gamescope".into()));
        assert_eq!(cmd.get_program(), "gamescope");
    }

    #[test]
    fn global_fallback_is_typed_and_explicit_game_policy_is_authoritative() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display_max_resolution.json");
        assert_eq!(global_policy_at(&path), None);
        for invalid in ["{}", "[]", r#"{"resolution_override":null,"apply_resolution_to_internal":false}"#,
            r#"{"resolution_override":"1920x1080"}"#, r#"{"resolution_override":"Native","apply_resolution_to_internal":true}"#] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(global_policy_at(&path), None);
        }
        std::fs::write(&path,r#"{"resolution_override":"1280x800","apply_resolution_to_internal":false}"#).unwrap();
        assert_eq!(select_policy(None, true, || global_policy_at(&path)), Some(("1280x800".into(),false)));
        assert_eq!(select_policy(Some("Native"), true, || panic!("must not read global")), Some(("Native".into(),true)));
    }

    #[test]
    fn w40_global_exact_four_caps_reach_the_native_launch_request_without_physical_mode() {
        use super::{ManagedResolutionLimit, managed_render_launch::CommandOrigin, runtime_config::AppRuntimeConfig};
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("display_max_resolution.json");
        let direct=odin_sway_parent(|key| match key {
            "AURORA_ODIN_SESSION"=>Some("1".into()),
            "AURORA_COMPOSITOR"=>Some("sway-vk".into()),
            _=>None,
        });
        assert!(direct);
        for (mode,width,height) in [("1600x900",1600,900),("1024x576",1024,576),
            ("800x450",800,450),("640x360",640,360),
            ("1280x720",1280,720),("1280x800",1280,800),("1920x1080",1920,1080),
            ("2560x1440",2560,1440),("3840x2160",3840,2160)] {
            for global_internal in [false,true] {
                std::fs::write(&path,serde_json::json!({
                    "resolution_override":mode,"apply_resolution_to_internal":global_internal,
                }).to_string()).unwrap();
                assert_eq!(global_policy_at(&path),Some((mode.to_owned(),global_internal)));
                for app_internal in [false,true] {
                    for selection in [None,Some("Default")] {
                        let cfg=AppRuntimeConfig { resolution_override:selection.map(str::to_owned),
                            apply_resolution_to_internal:app_internal,..Default::default() };
                        let policy=policy_for_launch(&cfg,direct,||global_policy_at(&path)).unwrap();
                        assert_eq!(policy,(mode.to_owned(),global_internal));
                        let limit=managed_limit(Some(&policy.0),cfg.apply_resolution_to_internal);
                        let expected=ManagedResolutionLimit {width,height,allow_internal:app_internal};
                        assert_eq!(limit,Some(expected),"global flag never grants internal output");
                        let mut cmd=Command::new("fixture-game");
                        cmd.arg("--arg").env("FIXTURE","1").current_dir("fixture-dir");
                        let mut origin=CommandOrigin::of(&cmd,false);
                        origin.freeze_resolution(limit);
                        let prepared=prepare(cmd,Some(&policy.0),policy.1,&[],direct,
                            ||panic!("managed direct launch must not inspect or change physical mode"),
                            ||panic!("managed direct launch must not start another compositor"));
                        assert_eq!(prepared.get_program(),"fixture-game");
                        assert_eq!(prepared.get_args().collect::<Vec<_>>(),["--arg"]);
                        assert_eq!(prepared.get_current_dir(),Some(Path::new("fixture-dir")));
                        assert_eq!(origin.resolution(),Some(expected));
                    }
                    // Explicit same-title resolution wins independently of global config.
                    let explicit=AppRuntimeConfig {resolution_override:Some(mode.into()),
                        apply_resolution_to_internal:app_internal,..Default::default()};
                    let selection=policy_for_launch(&explicit,direct,||panic!("explicit title must not read global")).unwrap();
                    assert_eq!(managed_limit(Some(&selection.0),explicit.apply_resolution_to_internal),
                        Some(ManagedResolutionLimit{width,height,allow_internal:app_internal}));
                }
            }
        }
        let explicit=AppRuntimeConfig{resolution_override:Some("Native".into()),..Default::default()};
        let policy=policy_for_launch(&explicit,direct,||panic!("native explicitly bypasses global")).unwrap();
        assert!(managed_limit(Some(&policy.0),true).is_none());
        // Keep the existing per-title stored custom value, not a new global preset.
        let legacy=AppRuntimeConfig{resolution_override:Some("1680x1050".into()),..Default::default()};
        let policy=policy_for_launch(&legacy,direct,||panic!("existing explicit custom title wins")).unwrap();
        assert_eq!(managed_limit(Some(&policy.0),false),
            Some(ManagedResolutionLimit{width:1680,height:1050,allow_internal:false}));
        let default=AppRuntimeConfig{resolution_override:Some("Default".into()),..Default::default()};
        assert_eq!(policy_for_launch(&default,false,||panic!("legacy Default is explicit")),Some(("Default".to_owned(),false)));
    }

    #[test]
    fn w40_global_resolution_whitelist_rejects_custom_dimensions_and_invalid_forms() {
        use super::runtime_config::AppRuntimeConfig;
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("display_max_resolution.json");
        let cfg=AppRuntimeConfig::default();
        assert!(policy_for_launch(&cfg,true,||global_policy_at(&path)).is_none());
        for invalid in ["Default","Native","1680x1050","800x600","960x540","1600X900",
            "1600x900 "," 1600x900","01600x900","1600x0900","1600x0","640x360x1",
            "65535x65535","16385x900","0x900","1x1","800x450;bad","８００x４５０"] {
            std::fs::write(&path,serde_json::json!({
                "resolution_override":invalid,"apply_resolution_to_internal":true,
            }).to_string()).unwrap();
            assert!(global_policy_at(&path).is_none(),"{invalid:?} is not a global preset");
            for app_internal in [false,true] {
                let cfg=AppRuntimeConfig{apply_resolution_to_internal:app_internal,
                    resolution_override:Some("Default".into()),..Default::default()};
                assert!(policy_for_launch(&cfg,true,||global_policy_at(&path)).is_none());
            }
        }
        for malformed in ["640X360","640x0360","640x360x1","65535x360","640x0","640x360;bad"] {
            assert!(managed_limit(Some(malformed),true).is_none());
        }
    }

    #[test]
    fn selected_resolution_leaves_explicit_graphics_and_hdr_env_untouched() {
        let mut game = Command::new("game");
        for (key,value) in [("DXVK_HDR","1"),("ENABLE_HDR_WSI","0"),("MESA_LOADER_DRIVER_OVERRIDE","turnip")] {
            game.env(key,value);
        }
        game.env_remove("VK_INSTANCE_LAYERS");
        let expected: Vec<_> = game.get_envs().map(|(k,v)|(k.to_owned(),v.map(OsStr::to_owned))).collect();
        let cmd = prepare(game,Some("1280x800"),true,&[],false,|| panic!("no display probe for explicit internal mode"),
            ||Some("gamescope".into()));
        assert_eq!(cmd.get_program(),"gamescope");
        assert_eq!(cmd.get_envs().map(|(k,v)|(k.to_owned(),v.map(OsStr::to_owned))).collect::<Vec<_>>(),expected);
    }

    #[test]
    fn w181_resolution_prepares_real_game_argv_without_launching() {
        let mut game = Command::new("path to/game");
        game.arg("--arg with space")
            .env("FIXTURE", "1")
            .current_dir("game dir");
        let cmd = prepare(
            game,
            Some("1920x1080"),
            false,
            &[],
            false,
            || Outputs {
                external_only: true,
                native: None,
            },
            || Some("gamescope".into()),
        );
        assert_eq!(cmd.get_program(), "gamescope");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "-f",
                "--expose-wayland",
                "-w",
                "1920",
                "-h",
                "1080",
                "--",
                "path to/game",
                "--arg with space"
            ]
        );
        assert_eq!(cmd.get_current_dir(), Some(Path::new("game dir")));
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "FIXTURE" && v == Some(OsStr::new("1")))
        );
    }

    #[test]
    fn w181_resolution_respects_internal_default_native_and_player_wrapper() {
        let run = |mode, internal, external, w: &[String], present: bool| {
            prepare(
                Command::new("game"),
                mode,
                internal,
                w,
                false,
                || Outputs {
                    external_only: external,
                    native: Some((1600, 900)),
                },
                || present.then(|| PathBuf::from("gamescope")),
            )
        };
        for (mode, internal, external, present) in [
            (None, true, true, true),
            (Some("Default"), true, true, true),
            (Some("1280x720"), false, false, true),
            (Some("1280x720"), true, true, false),
            (Some("99999x1"), true, true, true),
        ] {
            assert_eq!(
                run(mode, internal, external, &[], present).get_program(),
                "game"
            );
        }
        assert_eq!(
            run(Some("1280x720"), true, false, &[], true).get_program(),
            "gamescope"
        );
        assert_eq!(
            run(
                Some("1280x720"),
                true,
                false,
                &["/usr/bin/gamescope".into()],
                true
            )
            .get_program(),
            "game"
        );
        let native = run(Some("Native"), false, true, &[], true);
        assert!(native.get_args().any(|arg| arg == "1600"));
    }
}

const ENV_SDL_MINIMIZE_ON_FOCUS_LOSS: &str = "SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS";

fn wrapper_touches_env_key(wrapper: &[String], key: &str) -> bool {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if odin_wrapper::wrapper_declares_env(wrapper, &[key]) {
        return true;
    }
    wrapper.iter().any(|arg| {
        arg.split_once('=').is_some_and(|(name, _)| name == key)
            || arg.strip_prefix("--unset=").or_else(|| arg.strip_prefix("-u")) == Some(key)
    }) || wrapper
        .windows(2)
        .any(|pair| matches!(pair[0].as_str(), "-u" | "--unset") && pair[1] == key)
}

/// Default-inject `SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS=0` (matching official
/// `gamescope-session-plus:49`) unless explicitly configured or unset by the
/// user via launch options, command env, wrapper argv, or inherited env.
fn apply_default_sdl_focus_loss_env(
    cmd: &mut Command,
    opts: &UserOptions,
    inherited: impl FnOnce(&str) -> Option<std::ffi::OsString>,
) {
    if cmd.get_envs().any(|(name, _)| name == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS)
        || opts.env.iter().any(|(name, _)| name == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS)
        || wrapper_touches_env_key(&opts.wrapper, ENV_SDL_MINIMIZE_ON_FOCUS_LOSS)
        || inherited(ENV_SDL_MINIMIZE_ON_FOCUS_LOSS).is_some()
    {
        return;
    }
    cmd.env(ENV_SDL_MINIMIZE_ON_FOCUS_LOSS, "0");
}

/// The finished game command: the player's variables and wrapper
/// (`UserOptions::wrap`), then, for a native game under a path with a colon,
/// the private mount that lets it start (see `colon`), which must come last:
/// rebuilding the command for a wrapper would drop it.
fn finish(app: &OwnedApp, install_dir: &Path, opts: &UserOptions, user_launch_options: &str, cmd: Command,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    origin: &mut managed_render_launch::CommandOrigin,
) -> (Command, device_emulation::EmulationExit) {
    #[cfg(target_os = "linux")]
    let cmd = {
        let cfg = runtime_config::get(app.app_id);
        let direct = odin_sway_direct_resolution();
        let policy = game_resolution::policy_for_launch(&cfg, direct,
            || game_resolution::global_policy_at(&crate::store::config_dir().join("display_max_resolution.json")),
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        origin.freeze_resolution(direct.then(|| game_resolution::managed_limit(
            policy.as_ref().map(|(v, _)| v.as_str()), cfg.apply_resolution_to_internal)).flatten());
        game_resolution::prepare(cmd, policy.as_ref().map(|(v, _)| v.as_str()),
            policy.as_ref().is_some_and(|(_, internal)| *internal), &opts.wrapper,
            direct, game_resolution::active_outputs, || {
                let exe = Path::new("/usr/bin/gamescope");
                use std::os::unix::fs::PermissionsExt;
                if exe.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) { Some(exe.to_owned()) } else {
                    tracing::warn!(app_id=app.app_id, "per-game resolution not applied: gamescope is unavailable");
                    None
                }
            })
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let cmd = odin_scope(opts.wrap_for_game(cmd, &format!("steam:{}", app.app_id)), Some(app.app_id));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let cmd = opts.wrap(cmd);
    let mut cmd = cmd;
    apply_default_sdl_focus_loss_env(&mut cmd, opts, |key| std::env::var_os(key));
    // At this boundary Vulkan has not offered a same-launch chain yet. An
    // eligible-looking session or installed layer is not native pacing proof.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    origin.freeze_frame_limit(crate::perf_profile::apply_to_command_recording_limit(
        &mut cmd, Some(app.app_id), |key| {
            wrapper_touches_env_key(&opts.wrapper, key)
                || (key == "MANGOHUD" && opts.wrapper.iter().any(|word| {
                    matches!(word.as_str(), "mangohud" | "/usr/bin/mangohud" | "/bin/mangohud")
                }))
        },
    ));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    crate::perf_profile::apply_to_command(&mut cmd, Some(app.app_id));
    let emulation = apply_device_emulation_and_face_layout(app.app_id, user_launch_options, &mut cmd);
    #[cfg(target_os = "linux")]
    if colon::colon_folder(install_dir).is_some() && linux::plan(app, install_dir).is_ok_and(|p| !p.uses_proton()) {
        return (colon::redirect(cmd, install_dir), emulation);
    }
    (cmd, emulation)
}

/// Track all descendants in the Aurora Wayland session, including launchers
/// which create new process groups. This identifies a launch, not focus.
/// Use an independent scope per launch, never a global focus lock. The suffix
/// identifies the launcher owning the scope. The game retains its own PGID.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn odin_scope(mut cmd: Command, app_id: Option<AppId>) -> Command {
    let active = odin_scope_apply_env(
        &mut cmd,
        std::env::var_os("AURORA_ODIN_SESSION").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("DISABLE_GAMESCOPE_WSI").as_deref(),
        std::env::var_os("AURORA_ODIN_GAME_LSFG").as_deref(),
    );
    if active {
        crate::odin_turnip::apply(&mut cmd, app_id);
    }
    if !active || !Path::new("/usr/bin/systemd-run").is_file() {
        return cmd;
    }
    odin_scoped_command(cmd, app_id, std::process::id())
}

/// Resolve the existing same-user Wayland socket name inside the selected
/// XDG_RUNTIME_DIR. Do not create a socket, follow an alias, or connect to it.
#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
fn valid_lepton_wayland_socket(runtime: &std::ffi::OsStr, display: &std::ffi::OsStr, uid: u32) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let root = Path::new(runtime);
    let name = Path::new(display);
    // liblepton expects a single name relative to XDG_RUNTIME_DIR.
    if !root.is_absolute() || name.file_name() != Some(display)
        || display.as_encoded_bytes().iter().any(|b| b.is_ascii_control())
    {
        return false;
    }
    let Ok(dir) = std::fs::symlink_metadata(root) else { return false };
    if !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o777 != 0o700
        || !root.canonicalize().is_ok_and(|p| p == root)
    {
        return false;
    }
    let Ok(socket) = std::fs::symlink_metadata(root.join(name)) else { return false };
    if !socket.file_type().is_socket() || socket.uid() != uid {
        return false;
    }
    // Reject a replaced runtime directory rather than accepting metadata
    // from a different path during validation.
    std::fs::symlink_metadata(root).is_ok_and(|again| {
        again.is_dir() && again.uid() == uid && again.mode() & 0o777 == 0o700
            && (again.dev(), again.ino()) == (dir.dev(), dir.ino())
    }) && root.canonicalize().is_ok_and(|p| p == root)
}

/// Valve liblepton reads GAMESCOPE_WAYLAND_DISPLAY for its Android socket,
/// even in a verified standalone Wayland Odin session. Set the alias only
/// on the final launch command, after WSI selection and scope wrapping. An
/// explicit assignment/removal (including a nested env wrapper) always wins.
#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
fn apply_lepton_wayland_alias(
    cmd: &mut Command,
    selected_lepton_apk: bool,
    wrapper: &[String],
    inherited: impl Fn(&str) -> Option<std::ffi::OsString>,
) {
    use std::ffi::OsStr;
    const DISPLAY_KEYS: &[&str] = &["GAMESCOPE_WAYLAND_DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"];
    if !selected_lepton_apk
        || inherited("AURORA_ODIN_SESSION").as_deref() != Some(OsStr::new("1"))
        || cmd.get_envs().any(|(k, _)| k == "GAMESCOPE_WAYLAND_DISPLAY")
        || inherited("GAMESCOPE_WAYLAND_DISPLAY").is_some()
        || odin_wrapper::wrapper_declares_env(wrapper, DISPLAY_KEYS)
    {
        return;
    }
    // Explicit unset/empty is distinct from no child override: never borrow
    // the parent display when the launch command chose something else.
    let effective = |key: &str| match cmd.get_envs().find(|(k, _)| *k == OsStr::new(key)) {
        Some((_, value)) => value.map(OsStr::to_owned),
        None => inherited(key),
    };
    let (Some(runtime), Some(display)) = (effective("XDG_RUNTIME_DIR"), effective("WAYLAND_DISPLAY")) else {
        return;
    };
    if valid_lepton_wayland_socket(&runtime, &display, unsafe { libc::geteuid() }) {
        cmd.env("GAMESCOPE_WAYLAND_DISPLAY", display);
    }
}

/// Prepare every game's environment. A compositor can isolate its own graphics
/// even outside an Odin-managed scope (for example, standalone Sway/KWin).
/// Return whether the separate Turnip/systemd session policy applies.
#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
fn odin_scope_apply_env(
    cmd: &mut Command,
    odin_session: Option<&std::ffi::OsStr>,
    wayland: Option<&std::ffi::OsStr>,
    gamescope: Option<&std::ffi::OsStr>,
    disable_wsi: Option<&std::ffi::OsStr>,
    game_lsfg: Option<&std::ffi::OsStr>,
) -> bool {
    cmd.env_remove("AURORA_ODIN_SESSION");
    odin_launch::scrub_non_gamescope_wsi(cmd, wayland, gamescope, disable_wsi);
    odin_scope_graphics(cmd, game_lsfg);
    odin_session == Some(std::ffi::OsStr::new("1")) && wayland.is_some_and(|s| !s.is_empty())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn is_truthy_env_flag(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// True when the command explicitly opts into LSFG-VK / SGSR frame generation
/// (via `lsfg-vk` wrapper or explicit LSFG/SGSR enable environment variables).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn command_enables_lsfg_sgsr(cmd: &Command) -> bool {
    let is_lsfg_bin = |s: &std::ffi::OsStr| {
        matches!(s.to_str(), Some("lsfg-vk" | "/usr/bin/lsfg-vk" | "/bin/lsfg-vk"))
    };
    if is_lsfg_bin(cmd.get_program()) || cmd.get_args().any(is_lsfg_bin) {
        return true;
    }
    cmd.get_envs().any(|(name, val)| {
        let Some(k) = name.to_str() else { return false };
        let Some(v) = val.and_then(|v| v.to_str()) else { return false };
        match k {
            "ENABLE_LSFG_VK" | "ENABLE_LSFG" | "ENABLE_SGSR" | "ENABLE_LSFG_SGSR" => {
                is_truthy_env_flag(v)
            }
            "DISABLE_LSFG_VK" => v.trim() == "0",
            "LSFG_PROCESS" => !v.trim().is_empty(),
            "LSFG_MULTIPLIER" => {
                let t = v.trim();
                !t.is_empty() && t != "0" && t != "1"
            }
            _ => false,
        }
    })
}

/// Keep `DISABLE_LSFG_SGSR=1` by default for games (`RE-1 §4.1` Layer C) so
/// the implicit Vulkan layer `VkLayer_LSFG_SGSR.json` (`enable_environment: null`)
/// never silently leaks into games that did not request frame-gen/SGSR.
///
/// Precedence:
/// 1. Explicit per-game `DISABLE_LSFG_SGSR` set/unset on `cmd` always wins.
/// 2. Explicit per-game frame-gen/SGSR opt-in (`lsfg-vk` wrapper, `ENABLE_LSFG_VK=1`,
///    `ENABLE_SGSR=1`, `LSFG_PROCESS`, `LSFG_MULTIPLIER>1`, `DISABLE_LSFG_VK=0`)
///    removes `DISABLE_LSFG_SGSR` so the layer can load for that game.
/// 3. Explicit pre-session login policy `AURORA_ODIN_GAME_LSFG=set:<val>` is
///    restored verbatim.
/// 4. Otherwise (`unset` or absent), keep `DISABLE_LSFG_SGSR=1`.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn odin_scope_graphics(cmd: &mut Command, inherited: Option<&std::ffi::OsStr>) {
    use std::ffi::OsStr;
    let key = OsStr::new("DISABLE_LSFG_SGSR");
    cmd.env_remove("AURORA_ODIN_GAME_LSFG");
    if cmd.get_envs().any(|(name, _)| name == key) {
        return;
    }
    if command_enables_lsfg_sgsr(cmd) {
        cmd.env_remove(key);
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        match inherited.map(OsStr::as_bytes) {
            Some([b's', b'e', b't', b':', value @ ..]) => {
                cmd.env(key, OsStr::from_bytes(value));
            }
            _ => {
                cmd.env(key, "1");
            }
        }
    }
    #[cfg(not(unix))]
    {
        match inherited.and_then(OsStr::to_str).and_then(|s| s.strip_prefix("set:")) {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env(key, "1");
            }
        }
    }
}

#[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
fn odin_scoped_command(cmd: Command, app_id: Option<AppId>, owner: u32) -> Command {
    let Some(id) = app_id.filter(|&id| id != 0) else { return cmd };
    // Use argv directly, not a shell. In particular, neither systemd nor
    // Aurora should expand dollar signs in paths or player-supplied arguments.
    // Do not let a missing executable turn into a successful wrapper spawn.
    if Path::new(cmd.get_program()).is_absolute() && !Path::new(cmd.get_program()).is_file() {
        return cmd;
    }
    UserOptions {
        wrapper: vec![
            "/usr/bin/systemd-run".into(), "--user".into(), "--scope".into(), "--slice=app.slice".into(),
            "--quiet".into(), "--collect".into(), "--expand-environment=no".into(),
            format!("--unit=app-aurora-game{id}-{owner}.scope"),
            format!("--description=Aurora game {id}"), "--".into(),
        ],
        ..Default::default()
    }.wrap(cmd)
}

/// Validate a Proton/Wine compatibility tool with [`proton_preflight`] before
/// creating prefixes or spawning a game process. Strictly read-only: never
/// mutates Steam VDFs or other games' compatibility preferences.
#[cfg(any(test, not(windows)))]
pub(crate) fn preflight_proton_tool_with_probe(
    tool_name: &str,
    tool_display: &str,
    tool_dir: &Path,
    script: &Path,
    runtime_entry: Option<&Path>,
    target_exe: &Path,
    user_launch_options: &str,
    probe: proton_preflight::HostTranslationProbe,
) -> Result<proton_preflight::ToolPreflightReport, proton_preflight::ToolPreflightError> {
    let label = if tool_display.trim().is_empty() {
        tool_name.to_string()
    } else {
        tool_display.to_string()
    };
    if runtime_entry.is_some() && !script.is_file() {
        return Err(proton_preflight::ToolPreflightError::MissingEntryBinary {
            tool_name: label,
            tool_dir: tool_dir.to_path_buf(),
            expected_paths: vec![script.to_path_buf()],
        });
    }
    let name_lower = tool_name.to_ascii_lowercase();
    let display_lower = tool_display.to_ascii_lowercase();
    let tool_arch = if name_lower.contains("arm64")
        || name_lower.contains("aarch64")
        || display_lower.contains("arm64")
        || display_lower.contains("aarch64")
    {
        proton_preflight::CompatToolArch::Arm64Native
    } else {
        proton_preflight::CompatToolArch::Auto
    };
    let mut input = proton_preflight::ToolPreflightInput::new(label, tool_dir.to_path_buf());
    input.entry_binary = Some(
        runtime_entry
            .map(Path::to_path_buf)
            .unwrap_or_else(|| script.to_path_buf()),
    );
    input.tool_arch = tool_arch;
    input.target_binary = Some(target_exe.to_path_buf());
    input.launch_options = user_launch_options.to_string();
    input.host_probe = probe;
    proton_preflight::validate_compat_tool_launch(&input)
}

/// The game's own command plus the player's arguments; their variables and
/// wrapper come last, with `UserOptions::wrap`.
fn command(
    app: &OwnedApp,
    install_dir: &Path,
    opts: &UserOptions,
    connect: &[String],
    _controller: u8,
    user_launch_options: &str,
) -> Result<(Command, bool), String> {
    command_for_detail(app, install_dir, opts, connect, _controller, user_launch_options,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None)
}

fn command_for_detail(
    app: &OwnedApp,
    install_dir: &Path,
    opts: &UserOptions,
    connect: &[String],
    _controller: u8,
    user_launch_options: &str,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] expected: Option<&DetailEntryChoice>,
) -> Result<(Command, bool), String> {
    #[cfg(not(windows))]
    {
        if odin_launch::private_play_root(app.app_id)?.is_some() {
            odin_launch::private_options(user_launch_options, opts, !connect.is_empty())?;
        }
        let plan = linux::plan(app, install_dir)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if expected.is_some_and(|entry| !linux::detail_plan_matches(&plan,install_dir,entry)) { return Err(DETAIL_CHOICE_STALE.into()); }
        plan.preflight(install_dir, user_launch_options)?;
        let mut cmd = plan.command(app, install_dir)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            odin_wrapper::check_target(opts, cmd.get_program())?;
            odin_display::apply(&mut cmd, app, install_dir, &plan, opts, _controller);
        }
        cmd.args(&opts.args).args(connect);
        return Ok((cmd, plan.uses_proton()));
    }
    #[allow(unreachable_code)]
    let _ = user_launch_options;
    #[allow(unreachable_code)]
    let opt = launch_option(app, install_dir)
        .ok_or_else(|| format!("{} has no launch option for this OS", app.name))?;

    let exe = safe_install_rel(install_dir, &opt.executable)
        .ok_or_else(|| format!("{} has an unsafe launch executable path", app.name))?;
    let cwd = if opt.working_dir.is_empty() {
        exe.parent().unwrap_or(install_dir).to_path_buf()
    } else {
        safe_install_rel(install_dir, &opt.working_dir)
            .ok_or_else(|| format!("{} has an unsafe working directory path", app.name))?
    };
    tracing::info!("launching {} ({})", app.name, exe.display());

    let id = app.app_id.to_string();
    let mut cmd = Command::new(&exe);
    cmd.args(split_args(&opt.arguments))
        .args(&opts.args)
        .args(connect)
        .current_dir(cwd)
        .env("SteamAppId", &id)
        .env("SteamGameId", &id)
        .env("SteamOverlayGameId", &id);
    Ok((cmd, false))
}

fn normalize(p: &str) -> String {
    if cfg!(windows) { p.replace('/', "\\") } else { p.replace('\\', "/") }
}

/// Minimal shell-style split that respects double quotes.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut closed_quote = false;
    for c in s.chars() {
        match c {
            '"' => {
                // Keep explicitly empty AppInfo arguments in standalone game plans.
                closed_quote |= quoted && STANDALONE_ARM;
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => {
                if closed_quote || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    closed_quote = false;
                }
            }
            c => cur.push(c),
        }
    }
    if closed_quote || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The launch options the player typed, read like Steam's: with
/// `%command%`, the words before it are `NAME=value` variables and then a
/// wrapper program (`MANGOHUD=1 gamemoderun %command% -novid`), and the
/// words after it are game arguments. Without it, every word is a game
/// argument. Single and double quotes group words, as in a shell.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct UserOptions {
    env: Vec<(String, String)>,
    wrapper: Vec<String>,
    args: Vec<String>,
}

impl UserOptions {
    #[cfg(test)]
    fn for_game(user: &str) -> Result<Self, String> {
        LaunchArgs::user(user).prepared_options()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn wrap_for_game(&self, cmd: Command, game_key: &str) -> Command {
        let plan = odin_wrapper::ComposedLaunch {
            env: self.env.clone(), wrapper: self.wrapper.clone(), args: Vec::new(),
        };
        plan.wrap_child(cmd, game_key, odin_display::is_dedicated_wayland_session())
    }

    pub(crate) fn parse(s: &str) -> UserOptions {
        let words = shell_words(s);
        let Some(at) = words.iter().position(|w| w.eq_ignore_ascii_case("%command%")) else {
            return UserOptions { args: words, ..Default::default() };
        };
        let mut before = words[..at].iter().peekable();
        let mut env = Vec::new();
        while let Some((name, value)) = before.peek().and_then(|w| w.split_once('=')).filter(|(n, _)| is_env_name(n)) {
            env.push((name.to_string(), value.to_string()));
            before.next();
        }
        let wrapper = before.cloned().collect();
        // A second %command% means nothing here; drop it rather than pass it on.
        let args = words[at + 1..].iter().filter(|w| !w.eq_ignore_ascii_case("%command%")).cloned().collect();
        UserOptions { env, wrapper, args }
    }

    /// Only game arguments (no variables or wrapper).
    fn args_only(&self) -> bool {
        self.env.is_empty() && self.wrapper.is_empty()
    }

    /// The game arguments as one command line (for the Windows shell).
    #[cfg(any(windows, test))]
    fn args_line(&self) -> String {
        // ShellExecute receives a single command line, not Vec<OsString>.
        // Escape inner quotes and backslashes before a closing quote so this
        // fallback has the same argument boundaries as Command::args.
        self.args.iter().map(|arg| {
            if !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || c == '"') {
                return arg.clone();
            }
            let mut out = String::from("\"");
            let mut slashes = 0;
            for ch in arg.chars() {
                if ch == '\\' { slashes += 1; continue; }
                let n = if ch == '"' { 2 * slashes + 1 } else { slashes };
                out.extend(std::iter::repeat_n('\\', n));
                out.push(ch);
                slashes = 0;
            }
            out.extend(std::iter::repeat_n('\\', 2 * slashes));
            out.push('"');
            out
        }).collect::<Vec<_>>().join(" ")
    }

    /// The finished game command with the player's variables on top
    /// (they win over ours, as in Steam) and their wrapper in front of it.
    fn wrap(&self, mut cmd: Command) -> Command {
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        let Some((program, rest)) = self.wrapper.split_first() else { return cmd };
        if STANDALONE_ARM {
            // An env wrapper can contain private values. Keep its argv local.
            tracing::info!("launch options: applying a wrapper");
        } else {
            tracing::info!("launch options: running the game through {}", self.wrapper.join(" "));
        }
        let mut w = Command::new(program);
        w.args(rest).arg(cmd.get_program()).args(cmd.get_args());
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => w.env(k, v),
                None => w.env_remove(k),
            };
        }
        if let Some(dir) = cmd.get_current_dir() {
            w.current_dir(dir);
        }
        // Every game command here gets its own process group (see `kill_tree`).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut w, 0);
        w
    }
}

fn is_env_name(n: &str) -> bool {
    n.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Shell-style split for text the player typed: single quotes keep
/// everything literally, double quotes group words (both can sit inside a
/// word: `WINEDLLOVERRIDES="dinput8=n,b"`).
fn shell_words(s: &str) -> Vec<String> {
    shell_words_with_quote(s).0
}

fn shell_words_with_quote(s: &str) -> (Vec<String>, Option<char>) {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut word = false;
    let mut quote = None;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word = true;
            }
            (None, c) if c.is_whitespace() => {
                if word {
                    out.push(std::mem::take(&mut cur));
                    word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                word = true;
            }
        }
    }
    if word {
        out.push(cur);
    }
    (out, quote)
}

/// Kill a process and everything it started.
pub fn kill_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(not(windows))]
    {
        terminate_group(pid, false, Duration::from_millis(1500));
    }
}

/// Terminate every process in a launch-owned process group `pgid_u32`,
/// escalating from `SIGTERM` to `SIGKILL` after `term_grace` so lingering
/// `wineserver` or launch-scoped FEX helpers cannot survive exit or Stop.
/// Never signals PID 1, Aurora's own process group, or unrelated processes.
#[cfg(not(windows))]
fn terminate_group(pgid_u32: u32, require_leader_pgid: bool, term_grace: Duration) {
    let Ok(pgid) = libc::pid_t::try_from(pgid_u32) else { return };
    if pgid <= 1 {
        return;
    }
    // SAFETY: `getpgrp`, `getpgid`, and `kill` take only integer IDs.
    // Checking `pgid != own_pgid` ensures Aurora never signals its own group.
    unsafe {
        if pgid == libc::getpgrp() {
            return;
        }
        if require_leader_pgid && libc::getpgid(pgid) != pgid {
            return;
        }
        let _ = libc::kill(-pgid, libc::SIGTERM);
        if libc::getpgid(pgid) == pgid {
            let _ = libc::kill(pgid, libc::SIGTERM);
        }
    }
    let deadline = Instant::now() + term_grace;
    while group_alive(pgid_u32) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if group_alive(pgid_u32) {
        // SAFETY: `pgid` was validated above (`> 1`, `!= own_pgid`) and still
        // has live members belonging to this process group.
        unsafe {
            if !require_leader_pgid || libc::getpgid(pgid) == pgid {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let kill_deadline = Instant::now() + Duration::from_millis(250);
        while group_alive(pgid_u32) && Instant::now() < kill_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Close every process running from a game's folder (for games the
/// official client started, whose process ids we don't know).
pub fn kill_in_folder(dir: &Path) {
    for pid in win::processes_in(dir) {
        kill_tree(pid);
    }
}

/// Adaptive post-exit grace period for launcher-to-game handoffs.
///
/// - If the user explicitly clicked Stop, return as soon as no process is alive.
/// - If a process lived long enough to be the real game (>= 15s initial process
///   or >= 10s descendant), only wait briefly (250ms) once nothing is alive.
/// - If the initial process exited quickly (< 15s, typical of a bootstrapper
///   like Paradox's `dowser` or a game launcher), wait up to 2s for the child
///   game process to appear.
fn post_exit_grace(initial_lifetime: Duration, descendant_lifetime: Option<Duration>, stop_requested: bool) -> Duration {
    if stop_requested {
        return Duration::ZERO;
    }
    const LONG_RUN: Duration = Duration::from_secs(15);
    const LONG_DESCENDANT: Duration = Duration::from_secs(10);
    if initial_lifetime >= LONG_RUN || descendant_lifetime.is_some_and(|d| d >= LONG_DESCENDANT) {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(2)
    }
}

/// Wait for a game process and any launcher-spawned child processes. On
/// Windows, attaches the child to a Job Object so descendant processes
/// (even outside `install_dir`) keep IPC and shared controller publishing
/// alive through launcher handoff. Also check the install directory when the job
/// is empty, since a launcher can spawn the game before job assignment.
#[cfg(all(test, windows))]
pub fn wait_in_dir(app_id: AppId, install_dir: &Path, child: Child) -> AppId {
    wait_in_dir_cancellable(app_id, install_dir, child, None)
}

pub(crate) fn wait_in_dir_cancellable(
    app_id: AppId,
    install_dir: &Path,
    mut child: Child,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> AppId {
    #[cfg(windows)]
    let job = win::JobGuard::attach(&child);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let render_child = managed_render_launch::tracked_root(app_id, child.id());
    let _emulation = device_emulation::EmulationExit::for_child(app_id, &child);
    let started = Instant::now();
    wait_all_inner(&mut child, started, stop);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(child) = render_child {
        managed_render_launch::retire_root(child);
    }
    #[cfg(windows)]
    {
        let initial_lifetime = started.elapsed();
        let mut logged = false;
        let mut descendant_since: Option<Instant> = None;
        let mut descendant_lifetime: Option<Duration> = None;
        let mut empty_since: Option<Instant> = None;
        loop {
            let alive = job.as_ref().is_some_and(win::JobGuard::has_processes)
                || !win::processes_in(install_dir).is_empty();
            if alive {
                if !logged {
                    tracing::info!("initial game process exited; waiting for launcher-spawned processes");
                    logged = true;
                }
                descendant_since.get_or_insert_with(Instant::now);
                empty_since = None;
            } else {
                if let Some(since) = descendant_since.take() {
                    let dur = since.elapsed();
                    descendant_lifetime = Some(descendant_lifetime.map_or(dur, |prev| prev.max(dur)));
                }
                let stopped = stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire));
                let grace = post_exit_grace(initial_lifetime, descendant_lifetime, stopped);
                if grace.is_zero() || empty_since.get_or_insert_with(Instant::now).elapsed() >= grace {
                    break;
                }
            }
            let stopped = stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire));
            let poll_delay = if !stopped && empty_since.is_none() && descendant_since.is_some_and(|s| s.elapsed() >= Duration::from_secs(2)) {
                Duration::from_secs(1)
            } else {
                Duration::from_millis(100)
            };
            std::thread::sleep(poll_delay);
        }
    }
    #[cfg(not(windows))]
    let _ = install_dir;
    app_id
}

/// Wait for a game: its first process, then (Linux) everything it started
/// that's still in its process group, like Steam's reaper. Launchers
/// (Cities: Skylines' Paradox Launcher, War Thunder's) start the game and
/// exit at once; the game, and the Steam host it needs, must outlive them.
#[cfg(test)]
pub fn wait_all(child: &mut Child) {
    wait_all_inner(child, Instant::now(), None);
}

/// Bounded flush grace given to healthy `wineserver` / runtime helpers still
/// inside a finished launch's own process group (Wine's default persist delay
/// is 3s) before scoped teardown reaps any wedged residual daemons.
#[cfg(not(windows))]
const RESIDUAL_FLUSH_GRACE: Duration = Duration::from_secs(4);

#[cfg(target_os = "linux")]
fn wait_child_exited_nowait(pid: u32) -> std::io::Result<()> {
    if pid == 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    let id = pid as libc::id_t;
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid writable memory; `WNOWAIT` observes child
        // exit without reaping so `pid` cannot be recycled during group cleanup.
        let rc = unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn wait_all_inner(child: &mut Child, started: Instant, stop: Option<&std::sync::atomic::AtomicBool>) {
    #[cfg(not(windows))]
    wait_all_with_grace(child, started, stop, RESIDUAL_FLUSH_GRACE);
    #[cfg(windows)]
    {
        let _ = child.wait();
        let _ = (started, stop);
    }
}

#[cfg(not(windows))]
fn wait_all_with_grace(
    child: &mut Child,
    started: Instant,
    stop: Option<&std::sync::atomic::AtomicBool>,
    residual_grace: Duration,
) {
    let group = child.id();
    #[cfg(target_os = "linux")]
    let reserved = wait_child_exited_nowait(group).is_ok();
    #[cfg(not(target_os = "linux"))]
    let reserved = false;
    if !reserved {
        let _ = child.wait();
        // On Linux waitid normally pins the leader until our cleanup is done.
        // If that contract failed, a reused numeric PGID is not ours to signal.
        #[cfg(target_os = "linux")]
        return;
    }
    struct ReapOnDrop<'a> {
        child: &'a mut Child,
        needed: bool,
    }
    impl Drop for ReapOnDrop<'_> {
        fn drop(&mut self) {
            if self.needed {
                let _ = self.child.wait();
            }
        }
    }
    let _reap = ReapOnDrop { child, needed: reserved };

    // A launcher handing over can leave its group empty for a moment
    // (dowser: none for ~0.1 s, then the Paradox Launcher), so the game
    // only counts as closed once the group stays empty for the adaptive grace.
    let initial_lifetime = started.elapsed();
    let mut logged = false;
    let mut descendant_since: Option<Instant> = None;
    let mut descendant_lifetime: Option<Duration> = None;
    let mut empty_since: Option<Instant> = None;
    let mut residual_since: Option<Instant> = None;
    let mut stop_since: Option<Instant> = None;
    loop {
        let stopped = stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire));
        let members = group_members(group);
        if !members.is_empty() {
            if !logged {
                tracing::info!("process {group} exited; waiting for the processes it started");
                logged = true;
            }
            descendant_since.get_or_insert_with(Instant::now);
            empty_since = None;
            if only_residual_runtime_daemons(&members) {
                if stopped || residual_since.get_or_insert_with(Instant::now).elapsed() >= residual_grace {
                    tracing::info!("cleaning up residual Wine/FEX runtime processes in group {group}");
                    terminate_group(group, reserved, Duration::from_secs(1));
                    residual_since = Some(Instant::now());
                    if !group_alive(group) {
                        continue;
                    }
                    if stopped {
                        break;
                    }
                }
            } else {
                residual_since = None;
                if stopped && stop_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2) {
                    tracing::info!("stopping stubborn game processes in group {group}");
                    terminate_group(group, reserved, Duration::from_millis(500));
                    stop_since = Some(Instant::now());
                    if !group_alive(group) {
                        continue;
                    }
                    break;
                }
            }
        } else {
            residual_since = None;
            stop_since = None;
            if let Some(since) = descendant_since.take() {
                let dur = since.elapsed();
                descendant_lifetime = Some(descendant_lifetime.map_or(dur, |prev| prev.max(dur)));
            }
            let grace = post_exit_grace(initial_lifetime, descendant_lifetime, stopped);
            if grace.is_zero() || empty_since.get_or_insert_with(Instant::now).elapsed() >= grace {
                break;
            }
        }
        let poll_delay = if !stopped
            && empty_since.is_none()
            && residual_since.is_none()
            && descendant_since.is_some_and(|s| s.elapsed() >= Duration::from_secs(2))
        {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(100)
        };
        std::thread::sleep(poll_delay);
    }
}

/// Parse a `/proc/<pid>/stat` line into `(comm, live, pgrp)`. `comm` sits
/// between the first `(` and last `)` so spaces and parentheses are preserved.
#[cfg(any(test, not(windows)))]
fn parse_proc_stat(stat: &str) -> Option<(String, bool, u32)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = &stat[open + 1..close];
    let rest = stat.get(close + 1..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    let pgrp = fields.nth(1)?.parse::<u32>().ok()?;
    let live = !matches!(state, "Z" | "X" | "x");
    Some((comm.to_string(), live, pgrp))
}

/// Known Wine/Proton/FEX/runtime background helper daemons that must never
/// linger in a finished game's own process group after the game exits.
/// Real game binaries (including native x86-64 games under `FEXInterpreter`)
/// intentionally return `false` so launcher handoffs stay intact.
#[cfg(any(test, not(windows)))]
fn is_residual_runtime_comm(comm: &str) -> bool {
    matches!(
        comm.to_ascii_lowercase().as_str(),
        "wineserver"
            | "wineserver64"
            | "wineboot.exe"
            | "services.exe"
            | "winedevice.exe"
            | "plugplay.exe"
            | "svchost.exe"
            | "rpcss.exe"
            | "explorer.exe"
            | "tabtip.exe"
            | "conhost.exe"
            | "fexserver"
            | "pv-adverb"
            | "srt-bwrap"
    )
}

#[cfg(any(test, not(windows)))]
fn only_residual_runtime_daemons(members: &[String]) -> bool {
    !members.is_empty() && members.iter().all(|comm| is_residual_runtime_comm(comm))
}

/// Command names (`comm`) of live (non-zombie) processes in process group `pgid`.
#[cfg(not(windows))]
fn group_members(pgid: u32) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for entry in dir.flatten() {
        if !entry.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        if let Some((comm, live, pgrp)) = parse_proc_stat(&stat)
            && live
            && pgrp == pgid
        {
            out.push(comm);
        }
    }
    out
}

/// Any live (not zombie) process in process group `pgid`?
#[cfg(not(windows))]
fn group_alive(pgid: u32) -> bool {
    !group_members(pgid).is_empty()
}

// ------------------------------------------------- the registry swap

/// `HKCU\Software\Valve\Steam\ActiveProcess`: steam_api reads the steamclient
/// path (`SteamClientDll64`) and Steam's process id (`pid`, must be alive)
/// from here.
const ACTIVE: &str = "Software\\Valve\\Steam\\ActiveProcess";

#[derive(Debug, Clone, Default)]
struct Saved {
    pid: Option<u32>,
    user: Option<u32>,
    dll64: Option<String>,
    /// `SteamClientDll`, the one 32-bit games load.
    dll32: Option<String>,
}

struct Swap {
    saved: Saved,
    /// What we wrote, so we only put back values nobody changed since
    /// (the official client rewrites them when it starts).
    ours: Saved,
    /// Launches whose game hasn't loaded the DLL yet.
    pending: std::collections::HashSet<String>,
    /// Launches still running.
    running: std::collections::HashSet<String>,
}

static SWAP: Mutex<Option<Swap>> = Mutex::new(None);

/// Point steam_api at our 64-bit and/or 32-bit DLLs for one launch so a 32-bit
/// launcher spawning a 64-bit game (or vice versa) still loads Aurora's DLL.
/// Any partial registry writes are rolled back if a subsequent write fails.
pub fn swap_begin_both(token: &str, dll64: Option<&Path>, dll32: Option<&Path>, account_id: u32) -> Result<(), String> {
    // Linux: Proton's own prefix registry already points at the DLL.
    if cfg!(not(windows)) {
        return Ok(());
    }
    if dll64.is_none() && dll32.is_none() {
        return Err("steamclient DLL missing".into());
    }
    let mut swap = SWAP.lock().unwrap();
    let created = swap.is_none();
    let state = swap.get_or_insert_with(|| Swap {
        saved: Saved {
            pid: win::reg_dword(ACTIVE, "pid"),
            user: win::reg_dword(ACTIVE, "ActiveUser"),
            dll64: win::reg_string(ACTIVE, "SteamClientDll64"),
            dll32: win::reg_string(ACTIVE, "SteamClientDll"),
        },
        ours: Saved::default(),
        pending: Default::default(),
        running: Default::default(),
    });
    let pid = std::process::id();
    let apply = (|| -> Result<(), String> {
        if let Some(d64) = dll64 {
            let s = d64.to_string_lossy().into_owned();
            win::set_string(ACTIVE, "SteamClientDll64", &s)?;
            state.ours.dll64 = Some(s);
        }
        if let Some(d32) = dll32 {
            let s = d32.to_string_lossy().into_owned();
            win::set_string(ACTIVE, "SteamClientDll", &s)?;
            state.ours.dll32 = Some(s);
        }
        win::set_dword(ACTIVE, "pid", pid)?;
        state.ours.pid = Some(pid);
        win::set_dword(ACTIVE, "ActiveUser", account_id)?;
        state.ours.user = Some(account_id);
        Ok(())
    })();
    if let Err(e) = apply {
        if created {
            restore_all(state);
            *swap = None;
        }
        return Err(e);
    }
    state.pending.insert(token.to_string());
    state.running.insert(token.to_string());
    Ok(())
}

/// The game loaded our DLL (or never will): put the DLL path back right
/// away so nothing else picks it up. Steam's process id stays ours while
/// our games run, unless the official client is running.
pub fn swap_loaded(token: &str) {
    let mut swap = SWAP.lock().unwrap();
    let Some(s) = swap.as_mut() else { return };
    if !s.pending.remove(token) || !s.pending.is_empty() {
        return;
    }
    restore_dll(s);
}

/// One of our games closed.
pub fn swap_exited(token: &str) {
    let mut swap = SWAP.lock().unwrap();
    let Some(s) = swap.as_mut() else { return };
    s.pending.remove(token);
    s.running.remove(token);
    if s.pending.is_empty() {
        restore_dll(s);
    }
    if s.running.is_empty() {
        restore_all(s);
        *swap = None;
    }
}

/// Undo everything now (before the official client launches a game).
pub fn swap_restore_now() {
    let mut swap = SWAP.lock().unwrap();
    if let Some(s) = swap.as_mut() {
        restore_all(s);
    }
    *swap = None;
}

fn restore_dll(s: &Swap) {
    if s.ours.dll64.is_some() && win::reg_string(ACTIVE, "SteamClientDll64") == s.ours.dll64 {
        put_back_string("SteamClientDll64", &s.saved.dll64);
    }
    if s.ours.dll32.is_some() && win::reg_string(ACTIVE, "SteamClientDll") == s.ours.dll32 {
        put_back_string("SteamClientDll", &s.saved.dll32);
    }
    if win::reg_dword(ACTIVE, "ActiveUser") == s.ours.user {
        put_back_dword("ActiveUser", s.saved.user);
    }
    // The official client is running: its process id goes back too.
    if s.saved.pid.is_some_and(win::is_steam_process) && win::reg_dword(ACTIVE, "pid") == s.ours.pid {
        put_back_dword("pid", s.saved.pid);
    }
}

fn restore_all(s: &Swap) {
    restore_dll(s);
    if win::reg_dword(ACTIVE, "pid") == s.ours.pid {
        put_back_dword("pid", s.saved.pid);
    }
}

fn put_back_string(name: &str, v: &Option<String>) {
    let _ = match v {
        Some(v) => win::set_string(ACTIVE, name, v),
        None => win::delete_value(ACTIVE, name),
    };
}

fn put_back_dword(name: &str, v: Option<u32>) {
    let _ = match v {
        Some(v) => win::set_dword(ACTIVE, name, v),
        None => win::delete_value(ACTIVE, name),
    };
}

/// After a crash, the registry may still point at our DLL: put Valve's
/// back (only values whose process is gone).
pub fn repair_registry() {
    // Sign-in settings left from an earlier official-Steam launch.
    restore_login_later();
    if SWAP.lock().unwrap().is_some() {
        return;
    }
    let Some(root) = win::reg_string("Software\\Valve\\Steam", "SteamPath") else { return };
    let root = PathBuf::from(root.replace('/', "\\"));
    let pid = win::reg_dword(ACTIVE, "pid").unwrap_or(0);
    if win::is_alive(pid) {
        return;
    }
    let mut fixed = false;
    for (value, file) in [("SteamClientDll64", "steamclient64.dll"), ("SteamClientDll", "steamclient.dll")] {
        let Some(dll) = win::reg_string(ACTIVE, value) else { continue };
        let in_steam = dll.to_lowercase().starts_with(&root.to_string_lossy().to_lowercase());
        if !in_steam {
            let _ = win::set_string(ACTIVE, value, &root.join(file).to_string_lossy());
            fixed = true;
        }
    }
    if fixed {
        tracing::info!("putting Valve's steamclient back in the registry");
        let _ = win::set_dword(ACTIVE, "pid", 0);
        let _ = win::set_dword(ACTIVE, "ActiveUser", 0);
    }
}

/// Is the game's executable 64-bit? (`None`: no executable / not a program.)
pub fn exe_is_64bit(app: &OwnedApp, install_dir: &Path) -> Option<bool> {
    #[cfg(not(windows))]
    return pe_is_64bit(&linux::plan(app, install_dir).ok()?.exe(install_dir));
    #[allow(unreachable_code)]
    pe_is_64bit(&executable(app, install_dir)?)
}

pub fn reg_string(sub: &str, value: &str) -> Option<String> {
    win::reg_string(sub, value)
}

// -------------------------------------------- the official Steam client

/// Where the official client is, from its own registry entry.
#[cfg(windows)]
pub fn steam_exe() -> Option<PathBuf> {
    let p = win::reg_string("Software\\Valve\\Steam", "SteamExe")?;
    let p = PathBuf::from(p.replace('/', "\\"));
    p.is_file().then_some(p)
}

/// `steam` on the PATH, else the launcher script in the Steam folder.
#[cfg(not(windows))]
pub fn steam_exe() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join("steam")).find(|p| p.is_file()));
    on_path.or_else(|| local::find_steam_root().map(|r| r.join("steam.sh")).filter(|p| p.is_file()))
}

fn steam_running() -> bool {
    win::reg_dword(ACTIVE, "pid").is_some_and(win::is_steam_process) || win::steam_pid_file().is_some_and(win::is_steam_process)
}

fn signed_in() -> bool {
    // Linux Steam may not publish ActiveUser; a running client then counts
    // (it queues -applaunch until it has signed in).
    steam_running() && win::reg_dword(ACTIVE, "ActiveUser").map_or(!cfg!(windows), |u| u != 0)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn app_running(app_id: AppId) -> bool {
    win::reg_dword(&format!("Software\\Valve\\Steam\\Apps\\{app_id}"), "Running").unwrap_or(0) == 1 || win::steam_launch_running(app_id)
}

fn wait_until_every(limit: Duration, poll: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if f() {
            return true;
        }
        std::thread::sleep(poll);
    }
    f()
}

fn wait_until(limit: Duration, f: impl FnMut() -> bool) -> bool {
    wait_until_every(limit, Duration::from_millis(150), f)
}

// The client may outlive the request. Acknowledge spawn immediately and
// reap only this child, even if the caller times out or returns early.
// Start the waiter first so a thread creation failure leaves no child.
#[cfg(unix)]
fn spawn_steam_waiter(cmd: Command) -> std::io::Result<std::thread::JoinHandle<Option<std::process::ExitStatus>>> {
    spawn_steam_waiter_with(cmd, |_| ()).map(|(waiter, ())| waiter)
}

#[cfg(unix)]
fn spawn_steam_waiter_with<T: Send + 'static>(
    mut cmd: Command,
    witness: impl FnOnce(u32) -> T + Send + 'static,
) -> std::io::Result<(std::thread::JoinHandle<Option<std::process::ExitStatus>>, T)> {
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    let waiter = std::thread::Builder::new().name("steam-reap".into()).spawn(move || {
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = send.send(Err(error));
                return None;
            }
        };
        // Bind the witness to the child returned by this spawn, before this
        // waiter reaps it. Never infer ownership from a later Steam PID file.
        let _ = send.send(Ok(witness(child.id())));
        child.wait().inspect_err(|e| tracing::warn!("could not reap Steam request: {e}")).ok()
    })?;
    let witnessed = recv.recv().map_err(|_| std::io::Error::other("Steam launcher stopped before reporting startup"))??;
    Ok((waiter, witnessed))
}

fn send_steam_request(mut cmd: Command) -> std::io::Result<()> {
    quiet(&mut cmd);
    #[cfg(unix)]
    return spawn_steam_waiter(cmd).map(drop);
    #[cfg(not(unix))]
    cmd.spawn().map(drop)
}

fn shutdown_steam(exe: &Path) -> std::io::Result<()> {
    let mut cmd = Command::new(exe);
    cmd.arg("-shutdown");
    send_steam_request(cmd)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn request_reviewed_exit(app_id: AppId, owner: (u32, u64)) -> bool {
    let Some(exe) = steam_exe() else { return false };
    steam_watch::still_idle(app_id, owner) && shutdown_steam(&exe).is_ok()
}

/// A game that exits within this many seconds of starting via an official Steam
/// handoff is treated as an immediate crash so Aurora surfaces an actionable
/// fallback notice instead of silently returning to the library.
pub const HANDOFF_IMMEDIATE_CRASH_SECS: f64 = 5.0;

/// Classification of an authorized one-shot official Steam handoff failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffFailureKind {
    SteamUnavailable,
    NotSignedIn,
    LaunchFailed,
    ImmediateCrash,
}

/// Classify whether an official Steam handoff failed to launch or crashed immediately.
/// Returns `None` for a normal game session exit.
pub fn classify_handoff_failure(
    started_at: Option<f64>,
    stopped_at: f64,
    error: Option<&str>,
) -> Option<HandoffFailureKind> {
    if let Some(err) = error {
        let lower = err.to_ascii_lowercase();
        if lower.contains("isn't installed")
            || lower.contains("couldn't start steam")
            || lower.contains("steam didn't start.")
        {
            return Some(HandoffFailureKind::SteamUnavailable);
        }
        if lower.contains("not signed in") || lower.contains("offline") {
            return Some(HandoffFailureKind::NotSignedIn);
        }
        return Some(HandoffFailureKind::LaunchFailed);
    }
    match started_at {
        None => Some(HandoffFailureKind::LaunchFailed),
        Some(t0) if (stopped_at - t0).max(0.0) < HANDOFF_IMMEDIATE_CRASH_SECS => {
            Some(HandoffFailureKind::ImmediateCrash)
        }
        Some(_) => None,
    }
}

/// Build an actionable English failure notice for an official Steam handoff failure (`G04.06`).
/// Explicitly states that focus is returning to Aurora, the one-shot grant was cleared,
/// Aurora's default standalone boundary was restored, and retrying will prompt again cleanly.
pub fn handoff_failure_notice(
    game: &str,
    kind: HandoffFailureKind,
    detail: Option<&str>,
) -> (String, String) {
    let clean_game: String = game.trim().chars().filter(|c| !c.is_control()).take(120).collect();
    let title = if clean_game.is_empty() {
        "Official Steam handoff failed".to_string()
    } else {
        format!("Official Steam handoff failed: {clean_game}")
    };
    let cause = match kind {
        HandoffFailureKind::SteamUnavailable => {
            "Official Steam handoff did not start. Returning focus to Aurora. Confirm Steam is installed and try again."
        }
        HandoffFailureKind::NotSignedIn => {
            "Official Steam handoff did not start. Returning focus to Aurora. Sign in to the Steam window and try again."
        }
        HandoffFailureKind::ImmediateCrash => {
            "The game exited immediately after launching through official Steam. Returning focus to Aurora. Check the Steam window or verify the game files."
        }
        HandoffFailureKind::LaunchFailed => {
            "Official Steam handoff did not start. Returning focus to Aurora. Check the Steam window for details."
        }
    };
    let tail = "Single-use authorization was cleared and Aurora's standalone boundary was restored. Pressing Play again will prompt for confirmation.";
    let cleaned_detail = detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().filter(|c| !c.is_control()).take(240).collect::<String>())
        .filter(|s| !s.trim().is_empty());
    let body = match cleaned_detail {
        Some(raw) => format!("{cause} ({raw}) {tail}"),
        None => format!("{cause} {tail}"),
    };
    (title, body)
}

/// Build an actionable Chinese failure notice for an official Steam handoff failure.
/// Explicitly states that the one-shot grant was cleared, Aurora's default standalone
/// boundary was restored, and retrying will prompt again cleanly.
pub fn handoff_failure_notice_zh(
    game: &str,
    kind: HandoffFailureKind,
    detail: Option<&str>,
) -> (String, String) {
    let title = format!("官方 Steam 启动失败：{game}");
    let cause = match kind {
        HandoffFailureKind::SteamUnavailable => {
            "未能启动官方 Steam 客户端，请确认已正确安装 Steam 后重试。"
        }
        HandoffFailureKind::NotSignedIn => {
            "官方 Steam 客户端未登录当前账号，请先在 Steam 窗口完成登录再重试。"
        }
        HandoffFailureKind::ImmediateCrash => {
            "游戏通过官方 Steam 启动后立即闪退，请检查官方 Steam 客户端提示或游戏完整性。"
        }
        HandoffFailureKind::LaunchFailed => {
            "官方 Steam 未能成功拉起游戏，请检查 Steam 客户端窗口中的报错信息。"
        }
    };
    let tail = "已清除本次单次授权并恢复 Aurora 默认独立运行边界，再次点击开始游戏将重新弹出确认。";
    let body = match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => format!("{cause}（{raw}）{tail}"),
        None => format!("{cause}{tail}"),
    };
    (title, body)
}

/// Run a game through the official client (started with `-silent` if it
/// isn't running) and block until the game closes. `started` is called once
/// Steam reports the game running. `steam_id` is the Aurora account:
/// Steam signs in to it by itself when it remembers it. With `offline`,
/// Steam starts in its own offline mode (if it isn't running already).
/// Errors are for the player to read.
pub fn run_through_steam(app_id: AppId, args: &LaunchArgs, steam_id: u64, offline: bool, started: impl FnOnce()) -> Result<Option<(u32, u64)>, String> {
    // Before swapping DLLs, restoring login settings or requesting Steam.
    refuse_private_external_launch(crate::store::qa_play_active())?;
    let connect = safe_connect_args(&args.connect)?;
    swap_restore_now();
    // However this ends, Steam's sign-in settings go back once it closes.
    struct RestoreLogin;
    impl Drop for RestoreLogin {
        fn drop(&mut self) {
            restore_login_later();
        }
    }
    let _restore = RestoreLogin;
    let exe = steam_exe().ok_or_else(|| "This game runs through the official Steam client, which isn't installed. Install Steam from store.steampowered.com, sign in, then press Play again.".to_string())?;
    if offline && !steam_running() && remembered_account(steam_id).is_none() {
        return Err("This game runs through the official Steam client. Steam can only start offline for an account it remembers: sign in to Steam once with \"Remember me\" while online.".into());
    }
    // Never ask to close a Steam instance that predated this launch.
    let ours = !steam_running();
    let _spawned = if ours { start_steam(&exe, steam_id, offline)? } else { None };
    // Keep the original liveness observation separate from spawn ownership.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let initial = steam_watch::client();
    // ARM does not change Steam login settings. Leave any account picker to the player.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if !wait_until(Duration::from_secs(20), signed_in) && win::reg_dword(ACTIVE, "ActiveUser").unwrap_or(0) == 0 {
        // Waiting at the account picker or the sign-in window: nobody is
        // signed in, so restarting it signed in to this account loses nothing.
        if remembered_account(steam_id).is_some() {
            tracing::info!("Steam is waiting for an account; restarting it signed in to this one");
            shutdown_steam(&exe).map_err(|e| format!("Couldn't restart Steam: {e}"))?;
            wait_until(Duration::from_secs(60), || !steam_running());
            let _ = start_steam(&exe, steam_id, offline)?;
        }
    }
    if !wait_until(Duration::from_secs(if STANDALONE_ARM { 80 } else { 60 }), signed_in) {
        return Err("Steam is running but not signed in. Sign in to the Steam window, then press Play again.".into());
    }
    restore_login_user();
    // Steam starts the game itself: it only takes arguments, its own launch
    // options (Properties in Steam) do the rest.
    let opts = UserOptions::parse(&args.user);
    if !opts.args_only() {
        tracing::warn!("launch options: variables and wrappers don't apply when the official Steam client starts the game; set them in Steam's launch options");
    }
    let mut cmd = Command::new(&exe);
    cmd.arg("-applaunch").arg(app_id.to_string()).args(&opts.args).args(&connect);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !steam_running() || initial.is_some() && steam_watch::client() != initial {
        return Err("Steam didn't start the game. Check the Steam window for a message.".into());
    }
    // Only retain review eligibility for this request when the original
    // self-started client is still the exact instance and freshly idle
    // *before* the request. Never adopt a prior same-App launch or a replace.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let review = _spawned
        .filter(|&owner| initial.is_none_or(|seen| seen == owner))
        .and_then(|owner| steam_watch::prepare_review(app_id, owner));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let review = if let Some(attempt) = review {
        quiet(&mut cmd);
        let (_, birth) = spawn_steam_waiter_with(cmd, steam_watch::delegation_birth)
            .map_err(|e| format!("Couldn't ask Steam to start the game: {e}"))?;
        birth.and_then(|birth| attempt.delegated(birth))
    } else {
        send_steam_request(cmd).map_err(|e| format!("Couldn't ask Steam to start the game: {e}"))?;
        None
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    send_steam_request(cmd).map_err(|e| format!("Couldn't ask Steam to start the game: {e}"))?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let observation = steam_watch::follow(app_id, initial, review, started)?;
        // This is an invitation to review, not permission to close Steam.
        let request = review.map(steam_watch::ReviewAttempt::request);
        return Ok(observation.review_owner(request, |owner| steam_watch::still_idle(app_id, owner)));
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let should_close = {
        // Steam may update the game first; give it a while.
        if !wait_until(Duration::from_secs(600), || app_running(app_id)) {
            return Err("Steam didn't start the game. Check the Steam window for a message.".into());
        }
        started();
        while app_running(app_id) {
            std::thread::sleep(Duration::from_millis(250));
        }
        ours
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if should_close {
        tracing::info!("the game closed; shutting down the Steam client started for it");
        let _ = shutdown_steam(&exe);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    Ok(None)
}

fn start_steam(exe: &Path, steam_id: u64, offline: bool) -> Result<Option<(u32, u64)>, String> {
    match auto_login(steam_id, offline) {
        Some(_) => tracing::info!("starting the official Steam client in the background with the remembered account"),
        None => tracing::info!("starting the official Steam client in the background (it doesn't remember this account)"),
    }
    // Only there for the game (anti-cheat, Steam DRM): no windows, and its
    // web layer kept small (about 500 MB in all with Teardown running).
    let lean = ["-silent", "-nofriendsui", "-nochatui", "-cef-single-process", "-cef-disable-gpu", "-cef-disable-gpu-compositing"];
    let mut cmd = Command::new(exe);
    cmd.args(lean);
    // In standalone Wayland sessions (no active Gamescope compositor), strip
    // stale Gamescope-only session variables inherited from gamescope-session-plus
    // so official Steam handoff launches games onto our live XWayland/Wayland display.
    if std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()) {
        for var in [
            "STEAM_MULTIPLE_XWAYLANDS",
            "STEAM_USE_MANGOAPP",
            "STEAM_MANGOAPP_PRESETS_SUPPORTED",
            "STEAM_MANGOAPP_HORIZONTAL_SUPPORTED",
            "STEAM_GAMESCOPE_COLOR_MANAGED",
            "STEAM_GAMESCOPE_HDR_SUPPORTED",
            "STEAM_GAMESCOPE_VRR_SUPPORTED",
            "STEAM_GAMESCOPE_DYNAMIC_FPSLIMITER",
            "STEAM_GAMESCOPE_FANCY_SCALING_SUPPORT",
            "STEAM_GAMESCOPE_NIS_SUPPORTED",
            "STEAM_GAMESCOPE_HAS_TEARING_SUPPORT",
            "STEAM_GAMESCOPE_TEARING_SUPPORTED",
            "STEAM_GAMESCOPE_VIRTUAL_WHITE",
            "GAMESCOPE_LIMITER_FILE",
            "GAMESCOPE_MODE_SAVE_FILE",
            "GAMESCOPE_PATCHED_EDID_FILE",
            "MANGOHUD_CONFIGFILE",
            "RADV_FORCE_VRS_CONFIG_FILE",
        ] {
            cmd.env_remove(var);
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let spawned = {
        quiet(&mut cmd);
        spawn_steam_waiter_with(cmd, steam_watch::spawned_identity)
            .map(|(_, identity)| identity)
            .map_err(|e| format!("Couldn't start Steam: {e}"))?
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let spawned = {
        send_steam_request(cmd).map_err(|e| format!("Couldn't start Steam: {e}"))?;
        None
    };
    if !wait_until(Duration::from_secs(90), steam_running) {
        return Err("Steam didn't start. Open Steam yourself, then press Play again.".into());
    }
    // steam_exe may be a launcher script: only accept a client which is
    // still the spawned process or whose live chain leads to that exact
    // process during initial startup. A detached client remains unowned.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let spawned = spawned.and_then(steam_watch::bind_startup_client);
    Ok(spawned)
}

// ------------------------------------------------------------ headless host

pub const STANDALONE_ARM: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));

/// The `steamhost` helper: shipped next to the app, or (in dev) found in the
/// build output or named by `STEAMHOST_BIN`.
fn steamhost_bin() -> Option<PathBuf> {
    if STANDALONE_ARM {
        return None;
    }
    if let Some(p) = std::env::var_os("STEAMHOST_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    // Beside the app (in dev, both are in target/<profile>/).
    let beside = std::env::current_exe().ok()?.parent()?.join(format!("steamhost{}", std::env::consts::EXE_SUFFIX));
    beside.is_file().then_some(beside)
}

/// The headless host can run games here: we have the helper and a
/// Steam install with the engine it loads.
fn headless_host_available() -> bool {
    steamhost_bin().is_some() && local::find_steam_root().is_some_and(|r| r.join(ENGINE_LIB).is_file())
}

/// Valve's engine library in the Steam folder, which the host loads.
const ENGINE_LIB: &str = if cfg!(windows) {
    "steamclient64.dll"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "linuxarm64/steamclient.so"
} else {
    "linux64/steamclient.so"
};

/// The official client is open, so a second global instance can't start.
fn official_steam_open() -> bool {
    #[cfg(windows)]
    return win::steam_exe_running();
    #[cfg(not(windows))]
    steam_running()
}

pub use local::steam_settings::Setting as SteamSetting;

/// Lifecycle of the single global headless Steam host.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostLifecycle {
    Idle,
    Running,
    Stopping,
}

static HOST_STATE: std::sync::LazyLock<(Mutex<HostLifecycle>, std::sync::Condvar)> =
    std::sync::LazyLock::new(|| (Mutex::new(HostLifecycle::Idle), std::sync::Condvar::new()));

/// Why Steam's own settings can't be changed right now: Steam (the official
/// client or the headless host) is running and would overwrite them.
pub fn steam_settings_locked() -> Option<&'static str> {
    if *HOST_STATE.0.lock().unwrap_or_else(|e| e.into_inner()) != HostLifecycle::Idle {
        Some("Steam is running for a game. Change these after it closes.")
    } else if official_steam_open() {
        Some("Close the official Steam client to change these.")
    } else {
        None
    }
}

/// The existing two-second cache stores one install-only preference snapshot,
/// not a path-discovery result. Require live read access, canonical root and
/// a reliable current file-generation stamp before using cached values.
type SteamPreferences = local::steam_settings::Preferences;
type SteamSettingsCache<Stamp = local::steam_settings::PreferenceStamp> =
    Option<(PathBuf, Instant, Stamp, SteamPreferences)>;
static SETTINGS_CACHE: Mutex<SteamSettingsCache> = Mutex::new(None);

fn cached_steam_settings<Stamp: PartialEq, Source>(
    cache: &mut SteamSettingsCache<Stamp>,
    now: Instant,
    discover: impl FnOnce() -> Option<PathBuf>,
    open: impl FnOnce(&Path) -> Option<(Option<Stamp>, Source)>,
    read: impl FnOnce(Source) -> Option<SteamPreferences>,
) -> SteamPreferences {
    let Some(root) = discover() else {
        *cache = None;
        return SteamPreferences::default();
    };
    // Even a hit opens the current config for read access. Do not infer
    // readability from a prior successful operation or a metadata-only hit.
    let Some((stamp, source)) = open(&root) else {
        *cache = None;
        return SteamPreferences::default();
    };
    if let Some((before, at, before_stamp, values)) = cache.as_ref()
        && before == &root
        && stamp.as_ref() == Some(before_stamp)
        && now.checked_duration_since(*at).is_some_and(|age| age <= Duration::from_secs(2))
    {
        return *values;
    }
    let Some(values) = read(source) else {
        *cache = None;
        return SteamPreferences::default();
    };
    // A one-shot read with no authoritative stamp is useful only in this
    // operation. Never cache it or use it to restore a retired receipt.
    *cache = stamp.map(|stamp| (root, now, stamp, values));
    values
}

/// One logical preference query. A caller rendering several rows should
/// keep this result for that operation, not rediscover Steam for every row.
/// Each subsequent operation resolves the canonical root again.
pub fn steam_settings_snapshot() -> local::steam_settings::Preferences {
    if STANDALONE_ARM {
        return SteamPreferences::default();
    }
    let mut cache = SETTINGS_CACHE.lock().unwrap();
    cached_steam_settings(
        &mut cache, Instant::now(),
        || local::find_steam_root().and_then(|root| std::fs::canonicalize(root).ok()),
        |root| {
            let source = local::steam_settings::open_preferences(root)?;
            Some((source.stamp().cloned(), source))
        },
        local::steam_settings::PreferenceRead::read,
    )
}

/// One of Steam's own settings, `None` without a Steam install.
pub fn steam_setting(s: SteamSetting) -> Option<bool> {
    steam_settings_snapshot().get(s)
}

#[cfg(test)]
#[test]
fn w52_steam_pref_read_cache_never_crosses_resolved_install_root() {
    // Anonymous synthetic roots/stamps and fake open/read; never discover
    // Steam, execute reg.exe, open a path, or access an account.
    use std::cell::Cell;
    let a = PathBuf::from("synthetic-root-a");
    let b = PathBuf::from("synthetic-root-b");
    let now = Instant::now();
    let mut cache: SteamSettingsCache<u64> = None;
    let discovers = Cell::new(0);
    let opens = Cell::new(0);
    let reads = Cell::new(0);
    let values_a = SteamPreferences {
        downloads_during_gameplay: Some(false), shader_pre_caching: Some(true),
        shader_background_processing: Some(false),
    };
    let values_b = SteamPreferences {
        downloads_during_gameplay: Some(true), shader_pre_caching: Some(false),
        shader_background_processing: None,
    };
    let query = |cache: &mut SteamSettingsCache<u64>, root: Option<PathBuf>, stamp: Option<u64>,
        readable: bool, result: Option<SteamPreferences>, elapsed_ms| {
        let expected_root = root.clone();
        cached_steam_settings(cache, now + Duration::from_millis(elapsed_ms),
            || { discovers.set(discovers.get() + 1); root },
            |root| {
                opens.set(opens.get() + 1);
                assert_eq!(Some(root), expected_root.as_deref());
                readable.then_some((stamp, result))
            },
            |result| { reads.set(reads.get() + 1); result })
    };
    let snapshot = query(&mut cache, Some(a.clone()), Some(1), true, Some(values_a), 0);
    assert_eq!(snapshot.get(SteamSetting::DownloadsDuringGameplay), Some(false));
    assert_eq!(snapshot.get(SteamSetting::ShaderPreCaching), Some(true));
    assert_eq!(snapshot.get(SteamSetting::ShaderBackgroundProcessing), Some(false));
    assert_eq!((discovers.get(), opens.get(), reads.get()), (1, 1, 1),
        "three fields from one discovery, source probe and read/parse");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(1), true, Some(values_b), 100), values_a);
    assert_eq!((discovers.get(), opens.get(), reads.get()), (2, 2, 1),
        "one live-source validation per operation, no parse on bounded cache hit");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(2), true, Some(values_b), 200), values_b);
    assert_eq!(reads.get(), 2, "a changed same-root file version must read despite TTL");
    assert_eq!(query(&mut cache, Some(b.clone()), Some(2), true, Some(values_a), 300), values_a);
    assert_eq!(reads.get(), 3, "a different root must read despite identical stamp");
    assert_eq!(query(&mut cache, None, Some(2), true, Some(values_b), 400), SteamPreferences::default());
    assert!(cache.is_none());
    assert_eq!((opens.get(), reads.get()), (4, 3), "no root must not probe or borrow another install");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(2), true, Some(values_b), 500), values_b);
    assert_eq!(reads.get(), 4, "returning to a previous root must not resurrect old cache");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(2), false, Some(values_a), 600), SteamPreferences::default());
    assert!(cache.is_none());
    assert_eq!(reads.get(), 4, "revoked read access invalidates even an unchanged stamp");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(2), true, Some(values_a), 700), values_a);
    assert_eq!(reads.get(), 5);
    assert_eq!(query(&mut cache, Some(a.clone()), None, true, Some(values_b), 800), values_b);
    assert!(cache.is_none());
    assert_eq!(query(&mut cache, Some(a.clone()), None, true, Some(values_a), 900), values_a);
    assert!(cache.is_none());
    assert_eq!(reads.get(), 7, "unknown stamp is one-shot, no reuse");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(3), true, None, 1000), SteamPreferences::default());
    assert!(cache.is_none());
    assert_eq!(query(&mut cache, Some(a.clone()), Some(3), true, Some(values_b), 1100), values_b);
    assert_eq!(reads.get(), 9, "a changed-during-read failure cannot restore a cached value");
    assert_eq!(query(&mut cache, Some(a.clone()), Some(3), true, Some(values_a), 3201), values_a);
    assert_eq!(reads.get(), 10, "expired snapshot must re-read unchanged version");
    assert_eq!((discovers.get(), opens.get()), (13, 12));
}

/// Change one of Steam's own settings (only while Steam isn't running).
pub fn set_steam_setting(s: SteamSetting, on: bool) -> Result<(), String> {
    if STANDALONE_ARM {
        return Err("The standalone client does not change Steam preferences.".to_owned());
    }
    if let Some(why) = steam_settings_locked() {
        return Err(why.into());
    }
    let root = local::find_steam_root().ok_or("no Steam install found")?;
    local::steam_settings::set(&root, s, on)?;
    *SETTINGS_CACHE.lock().unwrap() = None;
    Ok(())
}

/// The player's choice for Steam's "Allow downloads during gameplay", which
/// Aurora applies before each game (off by default: with it on, Valve's
/// engine keeps starting and suspending updates and shader downloads while
/// the game runs, a few hundred MB on the headless host).
static GAMEPLAY_DOWNLOADS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_gameplay_downloads(on: bool) {
    GAMEPLAY_DOWNLOADS.store(on, std::sync::atomic::Ordering::Relaxed);
    crate::preferences_changed();
}

pub fn gameplay_downloads() -> bool {
    GAMEPLAY_DOWNLOADS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Before each game starts: put Steam's download and shader settings the way
/// the player chose them in Aurora. Downloads during gameplay as chosen;
/// Steam's background shader processing off while Aurora compiles
/// shaders before launch (so the engine doesn't do the same work again while
/// the game runs). Shader pre-caching (the downloads) is left as it is.
/// Skipped while Steam is running, since it would overwrite the file.
pub fn apply_steam_prefs() {
    // Launching through Aurora must not copy download, shader or library
    // preferences into the user's separate official client installation.
    if STANDALONE_ARM || steam_settings_locked().is_some() {
        return;
    }
    let Some(root) = local::find_steam_root() else { return };
    let mut wanted = vec![(SteamSetting::DownloadsDuringGameplay, gameplay_downloads())];
    #[cfg(not(windows))]
    if crate::shaders::precompile() {
        wanted.push((SteamSetting::ShaderBackgroundProcessing, false));
    }
    for (s, on) in wanted {
        match local::steam_settings::set(&root, s, on) {
            Ok(true) => tracing::info!("Steam setting {s:?} set to {on}"),
            Ok(false) => {}
            Err(e) => tracing::warn!("couldn't set Steam's {s:?}: {e}"),
        }
    }
    let extra = local::extra_libraries();
    if !extra.is_empty() {
        match local::sync_steam_library_folders(&root, &extra) {
            Ok(true) => tracing::info!("synced Aurora library folders into Steam's libraryfolders.vdf"),
            Ok(false) => {}
            Err(e) => tracing::warn!("couldn't sync Steam's libraryfolders.vdf: {e}"),
        }
    }
    *SETTINGS_CACHE.lock().unwrap() = None;
}

/// Tracks the active headless host lifecycle in [`HOST_STATE`] while alive.
struct HostCount;

impl HostCount {
    fn acquire() -> Result<Self, &'static str> {
        let (lock, cv) = &*HOST_STATE;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            match *state {
                HostLifecycle::Idle => {
                    *state = HostLifecycle::Running;
                    return Ok(Self);
                }
                HostLifecycle::Running => {
                    return Err("Close the game using the windowless Steam host before starting another.");
                }
                HostLifecycle::Stopping => {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        return Err("Previous headless Steam host is still shutting down; try again in a moment.");
                    };
                    let (next, _) = cv.wait_timeout(state, rem).unwrap_or_else(|e| e.into_inner());
                    state = next;
                }
            }
        }
    }

    fn begin_stopping(&self) {
        let (lock, _) = &*HOST_STATE;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *state == HostLifecycle::Running {
            *state = HostLifecycle::Stopping;
        }
    }
}

impl Drop for HostCount {
    fn drop(&mut self) {
        let (lock, cv) = &*HOST_STATE;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = HostLifecycle::Idle;
        cv.notify_all();
    }
}

/// Printed by `steamhost serve` once it is signed in and serving.
const STEAMHOST_READY: &str = "STEAMHOST-READY";

fn read_steamhost_messages(mut reader: impl std::io::BufRead, ready: impl FnOnce(), mut profile: impl FnMut(u64)) {
    let mut ready = Some(ready);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|len| len > 0) {
        let parsed = std::str::from_utf8(&line).unwrap_or_default();
        let parsed = parsed.trim_end_matches(['\r', '\n']);
        if parsed.trim() == STEAMHOST_READY {
            if let Some(ready) = ready.take() {
                ready();
            }
        } else if ready.is_none()
            && let Some(target) = parsed.strip_prefix("STEAMHOST-PROFILE ").and_then(|id| id.parse::<u64>().ok())
            && target >> 52 == 0x11
            && target as u32 != 0
        {
            profile(target);
        }
        line.clear();
    }
}

/// Run a game on a headless instance of the user's own Steam engine.
///
/// Starts `steamhost serve` (signed in with the user's refresh token, fed on
/// stdin — never argv/env), waits until it is ready, launches the game through
/// Proton with lsteamclient left on (Linux) or natively with Steam's registry
/// entry naming the host (Windows) so Valve's library inside the game reaches
/// the host, waits for the game to close, then drops the pipe so the host
/// shuts down. The installed Valve engine performs its own ownership check.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn run_through_host(
    app: &OwnedApp,
    install_dir: &Path,
    args: &LaunchArgs,
    account: &str,
    token: &str,
    steam_id: u64,
    overlay: Option<(u16, &str)>,
    ignore_physical_pads: bool,
    started: impl FnOnce(),
) -> Result<(), String> {
    run_through_host_cancellable(app, install_dir, args, account, token, steam_id, model::PersonaState::Online, overlay, ignore_physical_pads, None, started, |_| {})
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_through_host_cancellable(
    app: &OwnedApp,
    install_dir: &Path,
    args: &LaunchArgs,
    account: &str,
    token: &str,
    steam_id: u64,
    persona: model::PersonaState,
    overlay: Option<(u16, &str)>,
    ignore_physical_pads: bool,
    stop: Option<&std::sync::atomic::AtomicBool>,
    started: impl FnOnce(),
    profile: impl FnMut(u64) + Send + 'static,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;

    // Before looking up the real Steam root or synchronizing library VDFs.
    refuse_private_external_launch(crate::store::qa_play_active())?;
    let connect = safe_connect_args(&args.connect)?;
    let bin = steamhost_bin().ok_or("the steamhost helper is missing")?;
    let root = local::find_steam_root().ok_or("no Steam install found for the headless host")?;

    let mut cmd = Command::new(&bin);
    // glibc reads this path at process startup, before steamhost calls dlopen.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    cmd.env("LD_LIBRARY_PATH", format!("{0}/steamrtarm64:{0}/lib/aarch64-linux-gnu:{0}", root.display()));
    // Valve's switches for no assert minidumps, crash dialog or monitor, and
    // -nofriendsui: otherwise the engine leaves sending our persona to the
    // web Friends UI (steamwebhelper), which the host doesn't run, so Steam
    // never sees this session's status or the game it plays and friends
    // don't see us in-game (CUserFriends::SetPersonaState, friendsuihelpers).
    cmd.arg("serve").arg(&root).args(["-noassert", "-nocrashdialog", "-nocrashmonitor", "-nofriendsui"]);
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let disable_profile_forwarding = std::env::var_os("AURORA_STEAMHOST_PROFILE_FORWARDING").is_some_and(|value| value == "0");
    let forward_profiles = cfg!(all(windows, target_arch = "x86_64")) && app_overlay_enabled(app.app_id) && !disable_profile_forwarding;
    if disable_profile_forwarding {
        tracing::info!("steamhost profile forwarding disabled for this launch");
    }
    cmd.env("AURORA_STEAMHOST_PROFILE_FORWARDING", if forward_profiles { "1" } else { "0" });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let counted = HostCount::acquire()?;
    // Make sure Steam's libraryfolders.vdf points to the active mount point for
    // Aurora's libraries and this game's library before steamhost starts, so
    // Valve's engine loads app manifests and Workshop content (appworkshop_*.acf).
    if !official_steam_open() {
        let mut libs = local::extra_libraries();
        if let Some(lib) = local::library_of_install_dir(install_dir) {
            libs.push(lib);
        }
        if !libs.is_empty() {
            match local::sync_steam_library_folders(&root, &libs) {
                Ok(true) => tracing::info!("synced library folders into Steam's libraryfolders.vdf before steamhost start"),
                Ok(false) => {}
                Err(e) => tracing::warn!("couldn't sync Steam's libraryfolders.vdf: {e}"),
            }
        }
    }
    let mut host = cmd.spawn().map_err(|e| format!("couldn't start the headless Steam host: {e}"))?;

    // Its diagnostics go to our log; the last line explains a failure.
    let last_err = std::sync::Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = host.stderr.take() {
        let last = last_err.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(reason) = line.strip_prefix("profile forwarding unavailable: ") {
                    tracing::warn!("steamhost profile forwarding unavailable: {reason}");
                } else if line == "profile forwarding enabled" {
                    tracing::info!("steamhost profile forwarding enabled");
                } else if line.starts_with("couldn't set persona state") || line.starts_with("couldn't set ui mode") || line.starts_with("still logged on after") {
                    tracing::warn!("steamhost: {line}");
                } else {
                    tracing::debug!("steamhost: {line}");
                }
                *last.lock().unwrap() = line;
            }
        });
    }

    // Credentials over the pipe, which we hold open to keep the host alive.
    // Then our status: the host's session is the one friends see playing, so
    // it shows the status picked in Aurora (Invisible stays invisible).
    let mut stdin = host.stdin.take().ok_or("host stdin unavailable")?;
    stdin.write_all(format!("{account}\n{token}\n{steam_id}\n{}\n", persona.as_u32()).as_bytes()).map_err(|e| format!("couldn't send credentials to the host: {e}"))?;
    stdin.flush().ok();

    // Keep reading after the ready marker so the running host can send profile requests.
    let stdout = host.stdout.take().ok_or("host stdout unavailable")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        read_steamhost_messages(BufReader::new(stdout), || {
            let _ = tx.send(true);
        }, profile);
    });

    let wait_start = Instant::now();
    let mut ready = false;
    let mut cancelled = false;
    while wait_start.elapsed() < Duration::from_secs(90) {
        if stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire)) {
            cancelled = true;
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) => {
                ready = v;
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if cancelled {
        drop(stdin);
        let _ = host.kill();
        let _ = host.wait();
        return Ok(());
    }
    if !ready {
        let _ = host.kill();
        let _ = host.wait();
        let why = last_err.lock().unwrap().trim_start_matches("steamhost: ").to_string();
        tracing::warn!("headless Steam host failed: {why}");
        return Err(if why.starts_with("Steam is running") {
            "Close the official Steam first: only one Steam can run at a time.".into()
        } else {
            format!("the headless Steam host didn't sign in ({why}). Check that this account is signed in to Aurora, then press Play again.")
        });
    }
    // Windows: steam_api finds Steam through this registry entry; point it at
    // the host (and Valve's own DLLs) while the game runs.
    #[cfg(windows)]
    let active = HostRegistry::point_at(host.id(), &root, model::account_id(steam_id));
    // Linux: newer steam_api checks that ~/.steam/steam.pid names a live
    // process before it connects ("did not locate a running instance of
    // Steam": the Paradox Launcher of Cities: Skylines); name the host.
    #[cfg(not(windows))]
    let pid_file = HostPidFile::point_at(host.id());
    tracing::info!("headless Steam host ready; launching {}", app.name);

    // Launch the game through Proton with lsteamclient ON (the default), so the
    // game's steamclient reaches the host. `command` already points
    // STEAM_COMPAT_CLIENT_INSTALL_PATH at the real Steam root.
    #[cfg(windows)]
    match crate::pads::native_xinput_slots() {
        Some(mask) => tracing::info!("controllers: headless launch, native XInput slot mask {mask:#06b} (bit 0 = player 1)"),
        None => tracing::warn!("controllers: headless launch, XInputGetState unavailable"),
    }
    let game = spawn_for_host(app, install_dir, &args.user, &connect, account, overlay, ignore_physical_pads, args.generation.as_ref());
    let child = match game {
        Ok(c) => c,
        Err(e) => {
            drop(stdin);
            let _ = host.wait();
            return Err(e);
        }
    };
    started();
    wait_in_dir_cancellable(app.app_id, install_dir, child, stop);

    // Game closed: drop the pipe so the host signs out and exits, and reap it
    // asynchronously so the launcher's Play/Stop state updates right away.
    tracing::info!("{} closed; shutting down the headless Steam host", app.name);
    counted.begin_stopping();
    drop(stdin);
    let reap = move || {
        let _counted = counted;
        #[cfg(windows)]
        let _active = active;
        #[cfg(not(windows))]
        let _pid_file = pid_file;
        if !wait_until_every(Duration::from_secs(5), Duration::from_millis(50), || host.try_wait().ok().flatten().is_some()) {
            let _ = host.kill();
        }
        let _ = host.wait();
    };
    if std::thread::Builder::new().name("steamhost-reap".into()).spawn(reap).is_err() {
        // Fallback if thread creation fails: clean up synchronously (rare).
        tracing::warn!("couldn't spawn steamhost-reap thread");
    }
    Ok(())
}

/// The game launch for the headless-host path: the normal command (Proton on
/// Linux, with lsteamclient left enabled) plus the `Steam*` environment a
/// game expects.
fn spawn_for_host(
    app: &OwnedApp,
    install_dir: &Path,
    user_args: &str,
    connect: &[String],
    account: &str,
    overlay: Option<(u16, &str)>,
    ignore_physical_pads: bool,
    generation: Option<&LaunchGeneration>,
) -> Result<Child, String> {
    // Guard the internal host-game entry too; it is not a private launcher.
    refuse_private_external_launch(crate::store::qa_play_active())?;
    let opts = UserOptions::parse(user_args);
    let (mut cmd, _uses_proton) = command(app, install_dir, &opts, connect, 0, user_args)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut origin = managed_render_launch::CommandOrigin::of(&cmd, _uses_proton);
    let id = app.app_id.to_string();
    cmd.env("SteamOverlayGameId", &id)
        .env("SteamClientLaunch", "1")
        .env("SteamEnv", "1")
        .env("SteamAppUser", account)
        .env("SteamUser", account);
    let (mut cmd, emulation) = finish(app, install_dir, &opts, user_args, cmd,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &mut origin,
    );
    apply_sdl_controller_env(&mut cmd, ignore_physical_pads);
    #[cfg(target_os = "linux")]
    {
        apply_vk_overlay_env(&mut cmd, overlay, app_overlay_enabled(app.app_id));
        apply_html_shim_env(&mut cmd, app, install_dir);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = overlay;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    attach_armada_game_launch_pre_exec(&mut cmd, app.app_id, &opts.wrapper);
    spawn_tracked_render_child(
        &mut cmd, app.app_id, generation,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] false,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        &origin,
    ).map(|child| {
        emulation.spawned(&child);
        child
    }).map_err(|e| format!("could not start {}: {e}", app.name))
}

static OVERLAY_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static OVERLAY_DISABLED_APPS: Mutex<std::collections::BTreeSet<AppId>> = Mutex::new(std::collections::BTreeSet::new());
static OVERLAY_HOTKEY_ENV: Mutex<Option<String>> = Mutex::new(None);
static SCREENSHOT_HOTKEY_ENV: Mutex<Option<String>> = Mutex::new(None);

pub fn set_overlay_enabled(on: bool) {
    OVERLAY_ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn overlay_enabled() -> bool {
    OVERLAY_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_overlay_disabled_apps(apps: std::collections::BTreeSet<AppId>) {
    *OVERLAY_DISABLED_APPS.lock().unwrap() = apps;
}

pub fn set_app_overlay(app: AppId, on: bool) {
    let mut disabled = OVERLAY_DISABLED_APPS.lock().unwrap();
    if on {
        disabled.remove(&app);
    } else {
        disabled.insert(app);
    }
}

pub fn app_overlay_enabled(app: AppId) -> bool {
    overlay_enabled() && !OVERLAY_DISABLED_APPS.lock().unwrap().contains(&app)
}

pub fn set_overlay_hotkeys(overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32) {
    *OVERLAY_HOTKEY_ENV.lock().unwrap() = Some(format!("{overlay_mods}:{overlay_vk}"));
    *SCREENSHOT_HOTKEY_ENV.lock().unwrap() = Some(format!("{shot_mods}:{shot_vk}"));
}

fn apply_hotkey_env(cmd: &mut Command) {
    if let Some(v) = OVERLAY_HOTKEY_ENV.lock().unwrap().as_deref() {
        cmd.env("AURORA_OVERLAY_HOTKEY", v);
    }
    if let Some(v) = SCREENSHOT_HOTKEY_ENV.lock().unwrap().as_deref() {
        cmd.env("AURORA_SCREENSHOT_KEY", v);
    }
}

#[cfg(target_os = "linux")]
fn vk_overlay_lib() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("STEAMINRUST_VK_OVERLAY_LIB").filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(std::fs::canonicalize(&p).unwrap_or(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate_dir in [Some(dir), dir.parent()] {
        let Some(d) = candidate_dir else { continue };
        let lib = d.join("libVkLayer_aurora_overlay.so");
        if lib.is_file() {
            return Some(std::fs::canonicalize(&lib).unwrap_or(lib));
        }
    }
    None
}

/// Does the game executable request Steam's `ISteamHTMLSurface` interface?
/// Under `steamhost` (no `steamwebhelper`), `ISteamHTMLSurface::CreateBrowser`
/// never delivers `HTML_BrowserReady_t`, causing games like Microsoft Flight
/// Simulator (2020) to hang on their splash screen.
#[cfg(target_os = "linux")]
fn uses_steam_html_surface(path: &Path) -> bool {
    use std::io::Read;
    const NEEDLE: &[u8] = b"STEAMHTMLSURFACE_INTERFACE_VERSION";
    const CHUNK: usize = 64 * 1024;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let overlap = NEEDLE.len() - 1;
    let mut buf = vec![0u8; overlap + CHUNK];
    let mut carry = 0usize;
    loop {
        let Ok(n) = f.read(&mut buf[carry..]) else { return false };
        if n == 0 {
            return false;
        }
        let end = carry + n;
        if contains_subslice(&buf[..end], NEEDLE) {
            return true;
        }
        if end >= overlap {
            buf.copy_within(end - overlap..end, 0);
            carry = overlap;
        } else {
            carry = end;
        }
    }
}

#[cfg(target_os = "linux")]
fn contains_subslice(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let limit = hay.len() - needle.len() + 1;
    let mut i = 0;
    while i < limit {
        let Some(pos) = hay[i..limit].iter().position(|&b| b == first) else {
            return false;
        };
        let at = i + pos;
        if &hay[at..at + needle.len()] == needle {
            return true;
        }
        i = at + 1;
    }
    false
}

#[cfg(target_os = "linux")]
fn html_shim_lib() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AURORA_HTML_SHIM_LIB").filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(std::fs::canonicalize(&p).unwrap_or(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate_dir in [Some(dir), dir.parent()] {
        let Some(d) = candidate_dir else { continue };
        let lib = d.join("libaurora_htmlsurface.so");
        if lib.is_file() {
            return Some(std::fs::canonicalize(&lib).unwrap_or(lib));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn apply_html_shim_env_with(cmd: &mut Command, lib: &Path) {
    let canon_lib = std::fs::canonicalize(lib).unwrap_or_else(|_| lib.to_path_buf());
    let preload = append_colon_paths(existing_cmd_env(cmd, "LD_PRELOAD").as_deref(), &[&canon_lib]);
    cmd.env("LD_PRELOAD", preload);
    if let Some(lib_dir) = canon_lib.parent().filter(|p| !p.as_os_str().is_empty() && *p != Path::new("/") && *p != Path::new("/usr")) {
        let pv_ro = append_colon_paths(existing_cmd_env(cmd, "PRESSURE_VESSEL_FILESYSTEMS_RO").as_deref(), &[lib_dir]);
        if !pv_ro.is_empty() {
            cmd.env("PRESSURE_VESSEL_FILESYSTEMS_RO", pv_ro);
        }
    }
    tracing::info!("enabling headless ISteamHTMLSurface shim ({})", canon_lib.display());
}

#[cfg(target_os = "linux")]
fn apply_html_shim_env(cmd: &mut Command, app: &OwnedApp, install_dir: &Path) {
    match std::env::var("AURORA_HTML_SHIM").as_deref() {
        Ok("0") => return,
        Ok("1") => {}
        _ => {
            if !launch_exe(app, install_dir).is_some_and(|exe| uses_steam_html_surface(&exe)) {
                return;
            }
        }
    }
    let Some(lib) = html_shim_lib() else {
        tracing::warn!("headless ISteamHTMLSurface shim unavailable: libaurora_htmlsurface.so not found beside aurora executable");
        return;
    };
    apply_html_shim_env_with(cmd, &lib);
}

#[cfg(target_os = "linux")]
fn vk_layer_manifest_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("vulkan").join("implicit_layer.d");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join(".local").join("share").join("vulkan").join("implicit_layer.d");
    }
    directories::ProjectDirs::from("", "", "aurora")
        .map(|p| p.cache_dir().join("vk_layer"))
        .unwrap_or_else(|| std::env::temp_dir().join("aurora-vk-layer"))
}

#[cfg(target_os = "linux")]
fn write_vk_layer_manifest_in(dir: &Path, lib_path: &Path) -> Option<PathBuf> {
    let canon_lib = std::fs::canonicalize(lib_path).unwrap_or_else(|_| lib_path.to_path_buf());
    std::fs::create_dir_all(dir).ok()?;
    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let manifest_path = canon_dir.join("VkLayer_aurora_overlay.json");
    let lib_str = serde_json::to_string(&canon_lib.to_string_lossy()).ok()?;
    let json = format!(
        r#"{{
  "file_format_version": "1.1.2",
  "layer": {{
    "name": "VK_LAYER_AURORA_overlay",
    "type": "GLOBAL",
    "library_path": {lib_str},
    "api_version": "1.3.0",
    "implementation_version": "1",
    "description": "Aurora in-game Vulkan overlay",
    "enable_environment": {{
      "AURORA_VK_OVERLAY": "1"
    }},
    "disable_environment": {{
      "DISABLE_AURORA_OVERLAY": "1"
    }}
  }}
}}
"#
    );
    if std::fs::read_to_string(&manifest_path).ok().as_deref() != Some(&json) {
        std::fs::write(&manifest_path, json).ok()?;
    }
    Some(canon_dir)
}

#[cfg(target_os = "linux")]
fn write_vk_layer_manifest(lib_path: &Path) -> Option<PathBuf> {
    let primary = vk_layer_manifest_dir();
    if let Some(dir) = write_vk_layer_manifest_in(&primary, lib_path) {
        return Some(dir);
    }
    let fallback = directories::ProjectDirs::from("", "", "aurora")
        .map(|p| p.cache_dir().join("vk_layer"))
        .unwrap_or_else(|| std::env::temp_dir().join("aurora-vk-layer"));
    write_vk_layer_manifest_in(&fallback, lib_path)
}

#[cfg(not(windows))]
fn existing_cmd_env(cmd: &Command, key: &str) -> Option<String> {
    if let Some((_, val)) = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(key)) {
        return val.map(|v| v.to_string_lossy().into_owned());
    }
    std::env::var(key).ok()
}

/// Append a Wine DLL override (e.g. `lsteamclient=d`) to `WINEDLLOVERRIDES`,
/// preserving existing user entries and replacing any earlier entry for the
/// same DLL name so `lsteamclient=d` is cleanly enforced without duplication.
#[cfg(any(not(windows), test))]
fn append_winedlloverrides(existing: Option<&str>, entry: &str) -> String {
    let key = entry.split_once('=').map(|(k, _)| k).unwrap_or(entry);
    let mut parts: Vec<&str> = existing
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|item| {
            !item.is_empty()
                && item
                    .split_once('=')
                    .map(|(k, _)| !k.trim().eq_ignore_ascii_case(key))
                    .unwrap_or(true)
        })
        .collect();
    parts.push(entry);
    parts.join(";")
}

/// Strip `/<overlay_port>` from a loopback `STEAMINRUST_IPC` value
/// (`tcp:127.0.0.1:<ipc>/<overlay>|<token>` -> `tcp:127.0.0.1:<ipc>|<token>`)
/// when `AURORA_VK_OVERLAY=1` is active so only `libVkLayer_aurora_overlay.so`
/// connects to the overlay port.
#[cfg(any(target_os = "linux", test))]
fn strip_ipc_overlay_port(ipc_env: &str) -> String {
    let Some((target, token)) = ipc_env.split_once('|') else {
        return ipc_env.to_string();
    };
    if let Some(rest) = target.strip_prefix("tcp:") {
        if let Some((ipc_addr, _overlay_port)) = rest.split_once('/') {
            return format!("tcp:{ipc_addr}|{token}");
        }
    }
    ipc_env.to_string()
}

#[cfg(target_os = "linux")]
fn append_colon_paths(existing: Option<&str>, add: &[&Path]) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut push_unique = |s: &str| {
        if !s.is_empty() && !entries.iter().any(|e| e == s) {
            entries.push(s.to_string());
        }
    };
    if let Some(ex) = existing {
        for part in ex.split(':') {
            push_unique(part);
        }
    }
    for path in add {
        push_unique(&path.to_string_lossy());
    }
    entries.join(":")
}

#[cfg(target_os = "linux")]
fn apply_vk_overlay_env_with(cmd: &mut Command, port: u16, token: &str, lib: &Path, manifest_dir: &Path) {
    let canon_lib = std::fs::canonicalize(lib).unwrap_or_else(|_| lib.to_path_buf());
    let canon_manifest = std::fs::canonicalize(manifest_dir).unwrap_or_else(|_| manifest_dir.to_path_buf());
    let vk_layers = append_colon_paths(existing_cmd_env(cmd, "VK_ADD_IMPLICIT_LAYER_PATH").as_deref(), &[&canon_manifest]);

    let mut pv_add: Vec<&Path> = Vec::new();
    if let Some(lib_dir) = canon_lib.parent().filter(|p| !p.as_os_str().is_empty() && *p != Path::new("/") && *p != Path::new("/usr")) {
        pv_add.push(lib_dir);
    }
    if canon_manifest != Path::new("/") && canon_manifest != Path::new("/usr") {
        pv_add.push(&canon_manifest);
    }
    let pv_ro = append_colon_paths(existing_cmd_env(cmd, "PRESSURE_VESSEL_FILESYSTEMS_RO").as_deref(), &pv_add);

    tracing::info!("enabling Linux Vulkan overlay layer ({})", canon_lib.display());
    cmd.env("VK_ADD_IMPLICIT_LAYER_PATH", vk_layers)
        .env("AURORA_VK_OVERLAY", "1")
        .env("AURORA_OVERLAY_PORT", port.to_string())
        .env("AURORA_OVERLAY_TOKEN", token);
    if !pv_ro.is_empty() {
        cmd.env("PRESSURE_VESSEL_FILESYSTEMS_RO", pv_ro);
    }
    apply_hotkey_env(cmd);
}

#[cfg(target_os = "linux")]
fn apply_vk_overlay_env(cmd: &mut Command, overlay: Option<(u16, &str)>, enabled: bool) -> bool {
    if !enabled {
        cmd.env("DISABLE_AURORA_OVERLAY", "1")
            .env("AURORA_DISABLE_OVERLAY", "1")
            .env_remove("AURORA_VK_OVERLAY");
        return false;
    }
    let Some((port, token)) = overlay else { return false };
    let Some(lib) = vk_overlay_lib() else {
        tracing::warn!("Linux Vulkan overlay unavailable: libVkLayer_aurora_overlay.so not found beside aurora executable");
        return false;
    };
    let Some(manifest_dir) = write_vk_layer_manifest(&lib) else {
        tracing::warn!("Linux Vulkan overlay unavailable: could not write VkLayer_aurora_overlay.json");
        return false;
    };
    apply_vk_overlay_env_with(cmd, port, token, &lib, &manifest_dir);
    true
}

/// `~/.steam/steam.pid` naming the headless host while it runs; what was
/// there goes back when this drops (unless Steam itself wrote it since).
#[cfg(not(windows))]
struct HostPidFile {
    path: PathBuf,
    saved: Option<String>,
    ours: String,
}

#[cfg(not(windows))]
impl HostPidFile {
    fn point_at(pid: u32) -> Option<HostPidFile> {
        // A running official client keeps its own (the host doesn't start then anyway).
        if win::steam_pid_file().is_some_and(win::is_steam_process) {
            return None;
        }
        HostPidFile::write(win::dot_steam()?.join("steam.pid"), pid)
    }

    fn write(path: PathBuf, pid: u32) -> Option<HostPidFile> {
        let saved = std::fs::read_to_string(&path).ok();
        let _ = std::fs::create_dir_all(path.parent()?);
        let ours = format!("{pid}\n");
        if let Err(e) = std::fs::write(&path, &ours) {
            tracing::warn!("couldn't write {}: {e}", path.display());
            return None;
        }
        Some(HostPidFile { path, saved, ours })
    }
}

#[cfg(not(windows))]
impl Drop for HostPidFile {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).ok().as_deref() != Some(self.ours.as_str()) {
            return;
        }
        let _ = match &self.saved {
            Some(text) => std::fs::write(&self.path, text),
            None => std::fs::remove_file(&self.path),
        };
    }
}

/// Steam's `ActiveProcess` registry entry pointed at the headless host for
/// one game; the values that were there go back when this drops (unless
/// something else changed them since).
#[cfg(windows)]
struct HostRegistry {
    saved: Saved,
    ours: Saved,
}

#[cfg(windows)]
impl HostRegistry {
    fn point_at(pid: u32, root: &Path, account_id: u32) -> HostRegistry {
        let saved = Saved {
            pid: win::reg_dword(ACTIVE, "pid"),
            user: win::reg_dword(ACTIVE, "ActiveUser"),
            dll64: win::reg_string(ACTIVE, "SteamClientDll64"),
            dll32: win::reg_string(ACTIVE, "SteamClientDll"),
        };
        let ours = Saved {
            pid: Some(pid),
            user: Some(account_id),
            dll64: Some(root.join("steamclient64.dll").to_string_lossy().into_owned()),
            dll32: Some(root.join("steamclient.dll").to_string_lossy().into_owned()),
        };
        let _ = win::set_dword(ACTIVE, "pid", pid);
        let _ = win::set_dword(ACTIVE, "ActiveUser", account_id);
        let _ = win::set_string(ACTIVE, "SteamClientDll64", ours.dll64.as_deref().unwrap_or_default());
        let _ = win::set_string(ACTIVE, "SteamClientDll", ours.dll32.as_deref().unwrap_or_default());
        HostRegistry { saved, ours }
    }
}

#[cfg(windows)]
impl Drop for HostRegistry {
    fn drop(&mut self) {
        if win::reg_dword(ACTIVE, "pid") == self.ours.pid {
            put_back_dword("pid", self.saved.pid);
        }
        if win::reg_dword(ACTIVE, "ActiveUser") == self.ours.user {
            put_back_dword("ActiveUser", self.saved.user);
        }
        // Valve's DLLs stay named if nothing was there before.
        if self.saved.dll64.is_some() && win::reg_string(ACTIVE, "SteamClientDll64") == self.ours.dll64 {
            put_back_string("SteamClientDll64", &self.saved.dll64);
        }
        if self.saved.dll32.is_some() && win::reg_string(ACTIVE, "SteamClientDll") == self.ours.dll32 {
            put_back_string("SteamClientDll", &self.saved.dll32);
        }
    }
}

/// Steam's output isn't ours to show.
fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
}

fn steam_config(file: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let root = PathBuf::from(win::reg_string("Software\\Valve\\Steam", "SteamPath")?.replace('/', "\\"));
    #[cfg(not(windows))]
    let root = local::find_steam_root()?;
    Some(root.join("config").join(file))
}

/// The account's login name, if the official client remembers its login
/// ("Remember me" in `config/loginusers.vdf`).
fn remembered_account(steam_id: u64) -> Option<String> {
    let text = std::fs::read_to_string(steam_config("loginusers.vdf")?).ok()?;
    let kv = vdf::parse(&text).ok()?;
    let user = kv.obj("users")?.obj(&steam_id.to_string())?;
    (user.str("RememberPassword") == Some("1")).then(|| user.str("AccountName").map(String::from)).flatten()
}

/// Make the official client sign in to this account when it starts, the
/// way it does after you pick it in its account list. Steam must not be
/// running. Only accounts Steam already remembers; no password or token is
/// ever handed over. Returns the account name when set up.
///
/// The changes are temporary: what they replaced is saved to disk first,
/// `AutoLoginUser` goes back once Steam has signed in
/// ([`restore_login_user`]), the two files once Steam has closed
/// ([`restore_login_later`]); Steam rewrites them on exit, so earlier would
/// be undone.
fn auto_login(steam_id: u64, offline: bool) -> Option<String> {
    // Linux keeps AutoLoginUser in ~/.steam/registry.vdf, which we only
    // read: Steam signs in to whichever account it remembers.
    if !cfg!(windows) {
        return None;
    }
    let account = remembered_account(steam_id)?;
    let users_path = steam_config("loginusers.vdf")?;
    let config_path = steam_config("config.vdf");
    let users = std::fs::read_to_string(&users_path).ok()?;
    let config = config_path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let (new_users, new_config, mut changes) = plan_auto_login(&users, &config, steam_id, offline);
    if offline {
        tracing::info!("asking Steam to start in its offline mode");
    }
    let before_user = win::reg_string("Software\\Valve\\Steam", "AutoLoginUser");
    if before_user.as_deref() != Some(account.as_str()) {
        changes.auto_login_user = Some((before_user, account.clone()));
    }
    // Remember first, change second: a crash in between can only leave
    // nothing to undo. Refuse to mutate Steam's files if journaling fails.
    if let Err(e) = save_pending(&merge_changes(load_pending(), changes)) {
        tracing::warn!("could not save Steam sign-in restore journal; skipping auto-login override: {e}");
        return None;
    }
    win::set_string("Software\\Valve\\Steam", "AutoLoginUser", &account).ok()?;
    if new_users != users {
        let _ = std::fs::write(&users_path, new_users);
    }
    if let (Some(p), true) = (config_path, new_config != config) {
        tracing::info!("turning off Steam's account picker until Steam closes");
        let _ = std::fs::write(p, new_config);
    }
    Some(account)
}

/// What auto sign-in changed, to put back later. Each entry is
/// (value before, value we wrote); a value is only put back while it still
/// is ours, so anything the player changes in between stays.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct LoginChanges {
    /// Registry `AutoLoginUser` (`None` before = it didn't exist).
    auto_login_user: Option<(Option<String>, String)>,
    /// `loginusers.vdf` `AutoLogin` per account: (steam id, before, ours).
    auto_login: Vec<(String, String, String)>,
    /// `config.vdf` `AlwaysShowUserChooser`.
    chooser: Option<(String, String)>,
    /// `loginusers.vdf` `WantsOfflineMode` / `SkipOfflineModeWarning` for a
    /// game started while Aurora is offline: (key, steam id, before, ours).
    #[serde(default)]
    offline: Vec<(String, String, String, String)>,
}

impl LoginChanges {
    fn is_empty(&self) -> bool {
        self.auto_login_user.is_none() && self.auto_login.is_empty() && self.chooser.is_none() && self.offline.is_empty()
    }
}

/// Steam's own switches for starting in offline mode without asking.
const OFFLINE_KEYS: [&str; 2] = ["WantsOfflineMode", "SkipOfflineModeWarning"];

/// The two files with auto sign-in for `steam_id`, and what changed.
fn plan_auto_login(users: &str, config: &str, steam_id: u64, offline: bool) -> (String, String, LoginChanges) {
    let id = steam_id.to_string();
    let mut new_users = edit_key(users, "AutoLogin", |block, _| Some(if block == id { "1" } else { "0" }.to_string()));
    let mut offline_changes = Vec::new();
    if offline {
        for key in OFFLINE_KEYS {
            let before = key_values(&new_users, key).into_iter().find(|(b, _)| *b == id).map(|(_, v)| v);
            if let Some(before) = before.filter(|v| v != "1") {
                new_users = edit_key(&new_users, key, |block, _| (block == id).then(|| "1".to_string()));
                offline_changes.push((key.to_string(), id.clone(), before, "1".to_string()));
            }
        }
    }
    let new_config = edit_key(config, "AlwaysShowUserChooser", |_, _| Some("0".to_string()));
    let auto_login = key_values(users, "AutoLogin")
        .into_iter()
        .zip(key_values(&new_users, "AutoLogin"))
        .filter(|((_, before), (_, ours))| before != ours)
        .map(|((block, before), (_, ours))| (block, before, ours))
        .collect();
    let chooser = key_values(config, "AlwaysShowUserChooser").into_iter().next().map(|(_, v)| v).filter(|v| v != "0").map(|before| (before, "0".to_string()));
    (new_users, new_config, LoginChanges { auto_login_user: None, auto_login, chooser, offline: offline_changes })
}

/// Put back what [`plan_auto_login`] changed, where it's still ours.
fn undo_auto_login(users: &str, config: &str, c: &LoginChanges) -> (String, String) {
    let mut users = edit_key(users, "AutoLogin", |block, cur| {
        c.auto_login.iter().find(|(b, _, ours)| b == block && ours == cur).map(|(_, before, _)| before.clone())
    });
    for key in OFFLINE_KEYS {
        users = edit_key(&users, key, |block, cur| {
            c.offline.iter().find(|(k, b, _, ours)| k == key && b == block && ours == cur).map(|(_, _, before, _)| before.clone())
        });
    }
    let config = edit_key(config, "AlwaysShowUserChooser", |_, cur| c.chooser.as_ref().filter(|(_, ours)| ours == cur).map(|(before, _)| before.clone()));
    (users, config)
}

/// A second sign-in before the first was undone keeps the first "before".
fn merge_changes(old: Option<LoginChanges>, new: LoginChanges) -> LoginChanges {
    let Some(mut m) = old else { return new };
    match (&mut m.auto_login_user, new.auto_login_user) {
        (Some(o), Some(n)) => o.1 = n.1,
        (o @ None, n) => *o = n,
        _ => {}
    }
    for (block, before, ours) in new.auto_login {
        match m.auto_login.iter_mut().find(|(b, _, _)| *b == block) {
            Some(e) => e.2 = ours,
            None => m.auto_login.push((block, before, ours)),
        }
    }
    match (&mut m.chooser, new.chooser) {
        (Some(o), Some(n)) => o.1 = n.1,
        (o @ None, n) => *o = n,
        _ => {}
    }
    for (key, block, before, ours) in new.offline {
        match m.offline.iter_mut().find(|(k, b, _, _)| *k == key && *b == block) {
            Some(e) => e.3 = ours,
            None => m.offline.push((key, block, before, ours)),
        }
    }
    m
}

/// `"key" "value"` pairs in a KeyValues file, with the Steam id of the
/// account block they're in ("" outside one).
fn key_values(text: &str, key: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut block = String::new();
    for line in text.lines() {
        if let Some(id) = account_block(line) {
            block = id;
        }
        if let Some(v) = value_of(line, key) {
            out.push((block.clone(), v));
        }
    }
    out
}

/// Rewrite the value of `key` on every line where `f(block, current)` says
/// so; everything else stays byte for byte.
fn edit_key(text: &str, key: &str, mut f: impl FnMut(&str, &str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut block = String::new();
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if let Some(id) = account_block(body) {
            block = id;
        }
        match value_of(body, key).and_then(|cur| f(&block, &cur).filter(|new| *new != cur).map(|new| (cur, new))) {
            Some((cur, new)) => {
                let at = body.rfind(&format!("\"{cur}\"")).unwrap_or(body.len());
                out.push_str(&body[..at]);
                out.push_str(&format!("\"{new}\""));
                out.push_str(&line[at + cur.len() + 2..]);
            }
            None => out.push_str(line),
        }
    }
    out
}

/// `"7656…"` on its own line opens an account block in loginusers.vdf.
fn account_block(line: &str) -> Option<String> {
    let t = line.trim();
    let inner = t.strip_prefix('"')?.strip_suffix('"')?;
    (inner.len() == 17 && inner.starts_with("7656") && inner.bytes().all(|b| b.is_ascii_digit())).then(|| inner.to_string())
}

fn value_of(line: &str, key: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix(&format!("\"{key}\""))?;
    let v = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
    Some(v.to_string())
}

fn pending_path() -> PathBuf {
    crate::store::config_dir().join("steam-sign-in-restore.json")
}

fn load_pending() -> Option<LoginChanges> {
    serde_json::from_str(&std::fs::read_to_string(pending_path()).ok()?).ok()
}

fn save_pending(c: &LoginChanges) -> std::io::Result<()> {
    let path = pending_path();
    if c.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    let json = serde_json::to_string_pretty(c)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::store::write_private(&path, json.as_bytes())
}

static PENDING_LOCK: Mutex<()> = Mutex::new(());

/// Steam has signed in: `AutoLoginUser` goes back (Steam only reads it at start).
fn restore_login_user() {
    let _l = PENDING_LOCK.lock().unwrap();
    let Some(mut c) = load_pending() else { return };
    if let Some((before, ours)) = c.auto_login_user.clone() {
        let ok = if win::reg_string("Software\\Valve\\Steam", "AutoLoginUser").as_deref() == Some(ours.as_str()) {
            match before {
                Some(v) => win::set_string("Software\\Valve\\Steam", "AutoLoginUser", &v).is_ok(),
                None => win::delete_value("Software\\Valve\\Steam", "AutoLoginUser").is_ok(),
            }
        } else {
            true
        };
        if ok {
            c.auto_login_user = None;
            let _ = save_pending(&c);
        }
    }
}

/// Put everything back if Steam is closed. True when nothing is left to do.
fn restore_login_files() -> bool {
    let _l = PENDING_LOCK.lock().unwrap();
    let Some(mut c) = load_pending() else { return true };
    if steam_running() {
        return false;
    }
    if let Some((before, ours)) = c.auto_login_user.clone() {
        let ok = if win::reg_string("Software\\Valve\\Steam", "AutoLoginUser").as_deref() == Some(ours.as_str()) {
            match before {
                Some(v) => win::set_string("Software\\Valve\\Steam", "AutoLoginUser", &v).is_ok(),
                None => win::delete_value("Software\\Valve\\Steam", "AutoLoginUser").is_ok(),
            }
        } else {
            true
        };
        if ok {
            c.auto_login_user = None;
        }
    }
    let read = |f: &str| steam_config(f).and_then(|p| Some((std::fs::read_to_string(&p).ok()?, p)));
    let (users, config) = (read("loginusers.vdf"), read("config.vdf"));
    let (u_text, c_text) = (users.as_ref().map(|u| u.0.as_str()).unwrap_or(""), config.as_ref().map(|c| c.0.as_str()).unwrap_or(""));
    let (new_users, new_config) = undo_auto_login(u_text, c_text, &c);
    if let Some((old, p)) = &users {
        if *old == new_users || std::fs::write(p, &new_users).is_ok() {
            c.auto_login.clear();
            c.offline.clear();
        }
    }
    if let Some((old, p)) = &config {
        if *old == new_config || std::fs::write(p, &new_config).is_ok() {
            c.chooser = None;
        }
    }
    if save_pending(&c).is_err() {
        return false;
    }
    if c.is_empty() {
        tracing::info!("put Steam's sign-in settings back as they were");
        true
    } else {
        tracing::warn!("some Steam sign-in settings could not be restored yet; keeping restore journal");
        false
    }
}

/// Restore the sign-in settings as soon as Steam is closed: now, or from a
/// background thread that waits for Steam to exit (one at a time).
pub fn restore_login_later() {
    static WATCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if restore_login_files() || WATCHING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        while !restore_login_files() {
            std::thread::sleep(Duration::from_secs(5));
        }
        WATCHING.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

// ------------------------------------------------- Linux: native or Proton

static PREFER_OFFICIAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Linux: start every game through the official Steam client (for games
/// that refuse to run without it). Off by default.
pub fn set_prefer_official(on: bool) {
    // Also guard non-UI callers which restore a legacy preference.
    let on = on && !STANDALONE_ARM;
    if PREFER_OFFICIAL.swap(on, std::sync::atomic::Ordering::Relaxed) != on {
        *MODE_CACHE.lock().unwrap() = None;
    }
}

pub(crate) fn prefer_official() -> bool {
    PREFER_OFFICIAL.load(std::sync::atomic::Ordering::Relaxed)
}

static ANTI_CHEAT_ACKNOWLEDGED: Mutex<std::collections::BTreeSet<AppId>> = Mutex::new(std::collections::BTreeSet::new());

pub fn set_anti_cheat_acknowledged(apps: std::collections::BTreeSet<AppId>) {
    *ANTI_CHEAT_ACKNOWLEDGED.lock().unwrap() = apps;
}

pub fn acknowledge_anti_cheat(app_id: AppId) {
    ANTI_CHEAT_ACKNOWLEDGED.lock().unwrap().insert(app_id);
}

pub(crate) fn needs_anti_cheat_warning(app: &OwnedApp, install_dir: &Path, mode: &LaunchMode) -> bool {
    if !matches!(mode, LaunchMode::HeadlessHost { .. }) {
        return false;
    }
    let acknowledged = ANTI_CHEAT_ACKNOWLEDGED.lock().unwrap().contains(&app.app_id);
    !acknowledged && anti_cheat(app, install_dir).is_some()
}

/// Linux: a Proton/compat tool (its internal name) the player chose in
/// Aurora to run Windows games with, instead of Steam's pick.
static PROTON_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);
static DEFAULT_PROTON_CACHE: Mutex<Option<(Instant, AppId, Option<String>)>> = Mutex::new(None);

/// Force a specific Proton for every Proton launch; `None`/empty = automatic.
pub fn set_proton_override(name: Option<String>) {
    *PROTON_OVERRIDE.lock().unwrap() = name.filter(|s| !s.is_empty());
    *DEFAULT_PROTON_CACHE.lock().unwrap() = None;
    *MODE_CACHE.lock().unwrap() = None;
    crate::preferences_changed();
}

/// The forced Proton's internal name, if the player chose one.
pub fn proton_override() -> Option<String> {
    PROTON_OVERRIDE.lock().unwrap().clone()
}

/// Linux: a Proton/compat tool chosen for one game (its Manage menu), like
/// Steam's "Force the use of a specific Steam Play compatibility tool". It
/// beats the global choice and Steam's mapping, and runs the Windows build
/// even when the game has a Linux one.
static PROTON_PER_APP: Mutex<std::collections::BTreeMap<AppId, String>> = Mutex::new(std::collections::BTreeMap::new());

/// Per-game choice: run the Linux build, even if Steam maps a tool to it.
pub const NATIVE: &str = "@native";
/// Per-game choice: run the Windows build with the default Proton, for a
/// game that has a Linux build too.
pub const DEFAULT_PROTON: &str = "@proton";

/// Linux: see [`linux::native_build`]; `None` elsewhere.
pub fn native_build(app: &OwnedApp, install_dir: &Path) -> Option<(bool, bool)> {
    #[cfg(not(windows))]
    return linux::native_build(app, install_dir);
    #[allow(unreachable_code)]
    None
}

pub(crate) fn app_proton_in_memory(app: AppId) -> Option<String> {
    PROTON_PER_APP.lock().unwrap().get(&app).cloned()
}

/// Force a Proton for one game ([`NATIVE`], [`DEFAULT_PROTON`] or a tool's
/// internal name); `None`/empty = the default.
pub fn set_app_proton(app: AppId, name: Option<String>) {
    if let Err(error) = try_set_app_proton(app, name) {
        tracing::warn!(app, %error, "rejected private compatibility preference");
    }
}

/// Checked variant for request/reply callers. In private Play the scope
/// must accept the edit; a rejected or retired scope never falls through to
/// the ordinary preference map. Ordinary callers retain the in-memory pin.
pub fn try_set_app_proton(app: AppId, name: Option<String>) -> std::io::Result<()> {
    if crate::store::qa_play_active() {
        return runtime_config::set_compat_tool(app, name).map(|_| ());
    }
    let normalized = name.filter(|s| !s.is_empty());
    let mut map = PROTON_PER_APP.lock().unwrap();
    let changed = match &normalized {
        Some(n) => map.insert(app, n.clone()).as_ref() != Some(n),
        None => map.remove(&app).is_some(),
    };
    drop(map);
    runtime_config::sync_cached_compat_tool(app, normalized);
    if changed {
        // A forced Proton can turn a native game into a Proton one.
        *MODE_CACHE.lock().unwrap() = None;
    }
    crate::preferences_changed();
    Ok(())
}

/// The Proton forced for this game, if any.
pub fn app_proton(app: AppId) -> Option<String> {
    if crate::store::qa_play_active() {
        return runtime_config::saved_compat_tool(app);
    }
    if let Some(in_mem) = app_proton_in_memory(app) {
        return Some(in_mem);
    }
    runtime_config::saved_compat_tool(app)
}

/// Every per-game choice (saved with the preferences).
pub fn app_protons() -> std::collections::BTreeMap<AppId, String> {
    PROTON_PER_APP.lock().unwrap().clone()
}

pub fn set_app_protons(map: std::collections::BTreeMap<AppId, String>) {
    *PROTON_PER_APP.lock().unwrap() = map;
    *MODE_CACHE.lock().unwrap() = None;
    crate::preferences_changed();
}

/// What a game runs with when nothing is forced for it here: the global
/// choice, else Steam's (its mapping or default), else the best installed
/// Proton. Display name, for "Default (…)".
pub fn default_proton(app: AppId) -> Option<String> {
    let mut cache = DEFAULT_PROTON_CACHE.lock().unwrap();
    if let Some((at, a, d)) = cache.as_ref() {
        if *a == app && at.elapsed() < Duration::from_secs(5) {
            return d.clone();
        }
    }
    let d = default_proton_uncached(app);
    *cache = Some((Instant::now(), app, d.clone()));
    d
}

fn default_proton_uncached(app: AppId) -> Option<String> {
    if STANDALONE_ARM && odin_sway_direct_resolution() {
        return runtime_config::inspect_default_compat_tool(app).map(|tool| tool.display);
    }
    let root = local::find_steam_root()?;
    // Keep the legacy session's existing runtime selection.
    if STANDALONE_ARM && let Some(name) = proton_override() {
        return local::compat::named_tool(&root, &name).map(|t| t.display);
    }
    proton_override()
        .and_then(|n| local::compat::named_tool(&root, &n))
        .or_else(|| local::compat::tool_for(&root, app))
        .map(|t| t.display)
}

/// The installed Proton/compat tools as (internal name, display name), for a
/// chooser. Empty off Linux or without a Steam install.
pub fn proton_builds() -> Vec<(String, String)> {
    // Menus and Settings ask every frame; this reads every app manifest.
    static CACHE: Mutex<Option<(Instant, Vec<(String, String)>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if cache.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(5)) {
        let builds = match local::find_steam_root() {
            Some(root) => local::compat::compat_tools(&root).into_iter().map(|t| (t.name, t.display)).collect(),
            None => Vec::new(),
        };
        *cache = Some((Instant::now(), builds));
    }
    cache.as_ref().map(|(_, b)| b.clone()).unwrap_or_default()
}

/// Linux: the Windows user folder in the Proton prefix of a game that runs
/// with Proton (for Steam Cloud), once the prefix exists.
pub fn proton_user_dir(app: &OwnedApp, install_dir: &Path) -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        let p = linux::plan(app, install_dir).ok()?;
        return p.uses_proton().then(|| local::compat::prefix_user_dir(install_dir, app.app_id)).flatten();
    }
    #[cfg(windows)]
    {
        let _ = (app, install_dir);
        None
    }
}

/// Component-boundary diagnosis for why `SteamAPI_Init()` succeeds or fails
/// when Aurora launches a game directly without the official Steam client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteamApiInitBoundary {
    /// Aurora's steamclient DLL + IPC endpoint are active and ready.
    AuroraSteamclientReady,
    /// Aurora's steamclient is selected, but the Proton prefix has not yet
    /// recorded `ActiveProcess\SteamClientDll*` so `PROTON_DISABLE_LSTEAMCLIENT`
    /// cannot be enabled until prefix initialization completes.
    PrefixPendingInit,
    /// Standalone ARM64 Proton game without per-game `AURORA_ARM_GUEST_STEAMCLIENT`
    /// opt-in: Proton's `lsteamclient` loads Valve's `steamclient.so` without a
    /// running official Steam client, so `SteamAPI_Init()` fails. Never auto-switches
    /// to official Steam.
    GuestOptInRequired,
    /// Aurora's guest steamclient DLL matching the game's bitness is missing or
    /// failed offline PE verification.
    GuestDllMissing,
    /// Explicitly disabled via `STEAMINRUST_PROTON_CLIENT=0`.
    DisabledByEnv,
    /// Native Linux build (does not use Windows `steamclient{,64}.dll`).
    NativeLinux,
}

impl SteamApiInitBoundary {
    pub fn summary(&self) -> &'static str {
        match self {
            Self::AuroraSteamclientReady => "Aurora steamclient shim active",
            Self::PrefixPendingInit => "Proton prefix pending ActiveProcess registry initialization; run prefix setup before disabling lsteamclient",
            Self::GuestOptInRequired => "Direct Proton launch without official Steam: SteamAPI_Init() requires opting into Aurora's verified guest steamclient or explicitly approving official Steam",
            Self::GuestDllMissing => "Aurora guest steamclient DLL pair is missing or unverified for this game's architecture",
            Self::DisabledByEnv => "Aurora Proton steamclient shim disabled by STEAMINRUST_PROTON_CLIENT=0",
            Self::NativeLinux => "Native Linux build (no Windows steamclient DLL boundary)",
        }
    }
}

/// Diagnose the `SteamAPI_Init()` component boundary for a direct Aurora launch.
pub fn diagnose_steam_api_init(
    uses_proton: bool,
    standalone_arm: bool,
    guest_opted_in: bool,
    guest_dll_ready: bool,
    proton_client_disabled: bool,
    prefix_knows_dll: bool,
) -> SteamApiInitBoundary {
    if !uses_proton {
        return SteamApiInitBoundary::NativeLinux;
    }
    if proton_client_disabled {
        return SteamApiInitBoundary::DisabledByEnv;
    }
    if standalone_arm && !guest_opted_in {
        return SteamApiInitBoundary::GuestOptInRequired;
    }
    if !guest_dll_ready {
        return SteamApiInitBoundary::GuestDllMissing;
    }
    if !prefix_knows_dll {
        return SteamApiInitBoundary::PrefixPendingInit;
    }
    SteamApiInitBoundary::AuroraSteamclientReady
}

/// Diagnose the `SteamAPI_Init()` component boundary for a concrete launch.
#[cfg(not(windows))]
pub(crate) fn diagnose_launch_steam_api_init(app: &OwnedApp, install_dir: &Path) -> SteamApiInitBoundary {
    let uses_proton = linux::plan(app, install_dir).ok().is_some_and(|p| p.uses_proton());
    let proton_client_disabled = if STANDALONE_ARM {
        runtime_config::arm_guest_env_opted_out()
    } else {
        std::env::var_os("STEAMINRUST_PROTON_CLIENT").as_deref() == Some(std::ffi::OsStr::new("0"))
    };
    let guest_opted_in = !STANDALONE_ARM || !proton_client_disabled;
    let guest_dll_ready = if !uses_proton || proton_client_disabled {
        false
    } else {
        match exe_is_64bit(app, install_dir) {
            Some(is64) => steamclient_dll_for_app(app.app_id, is64).is_some(),
            None => {
                steamclient_dll_for_app(app.app_id, true).is_some()
                    || steamclient_dll_for_app(app.app_id, false).is_some()
            }
        }
    };
    let prefix_knows_dll = uses_proton && prefix_knows_client(app, install_dir);
    diagnose_steam_api_init(
        uses_proton,
        STANDALONE_ARM,
        guest_opted_in,
        guest_dll_ready,
        proton_client_disabled,
        prefix_knows_dll,
    )
}

/// Check whether a Wine `user.reg` text already records a non-empty
/// `SteamClientDll64` (for 64-bit / unknown) or `SteamClientDll` (for 32-bit)
/// AND a nonzero `ActiveUser` dword strictly inside
/// `[Software\\Valve\\Steam\\ActiveProcess]` so `PROTON_DISABLE_LSTEAMCLIENT=1`
/// can safely hand off to Aurora's staged DLL.
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub(crate) fn user_reg_knows_client(reg_text: &str, is64: Option<bool>) -> bool {
    const ACTIVE_PROCESS_SECTION: &str = "Software\\\\Valve\\\\Steam\\\\ActiveProcess";
    let mut has_dll64 = false;
    let mut has_dll32 = false;
    let mut has_nonzero_active_user = false;
    let mut in_active_process = false;
    for line in reg_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('[') {
            in_active_process = rest
                .split_once(']')
                .is_some_and(|(section, _)| section.eq_ignore_ascii_case(ACTIVE_PROCESS_SECTION));
            continue;
        }
        if !in_active_process {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else { continue };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key.eq_ignore_ascii_case("\"SteamClientDll64\"") {
            if !val.trim_matches('"').is_empty() {
                has_dll64 = true;
            }
        } else if key.eq_ignore_ascii_case("\"SteamClientDll\"") {
            if !val.trim_matches('"').is_empty() {
                has_dll32 = true;
            }
        } else if key.eq_ignore_ascii_case("\"ActiveUser\"") {
            let parsed = val
                .strip_prefix("dword:")
                .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok());
            if parsed.is_some_and(|v| v != 0) {
                has_nonzero_active_user = true;
            }
        }
    }
    let has_dll = match is64 {
        Some(true) => has_dll64,
        Some(false) => has_dll32,
        None => has_dll64 || has_dll32,
    };
    has_dll && has_nonzero_active_user
}

/// Resolve the Proton `compatdata/<appid>` directory using the exact same
/// resolver as `Plan::prepare_prefix` (`odin_launch::prefix` on `STANDALONE_ARM`).
#[cfg(not(windows))]
fn prefix_compat_data_dir(install_dir: &Path, app_id: AppId) -> Option<PathBuf> {
    if STANDALONE_ARM {
        odin_launch::prefix(install_dir, app_id).ok()
    } else {
        local::compat::compat_data(install_dir, app_id)
    }
}

/// Has Proton's Steam bridge (lsteamclient) initialized the game's prefix yet?
/// It writes `ActiveProcess\SteamClientDll64` and `ActiveUser` into the
/// prefix's registry, which the game's steam_api reads to find our steamclient
/// once the bridge is turned off.
#[cfg(not(windows))]
fn prefix_knows_client(app: &OwnedApp, install_dir: &Path) -> bool {
    let is64 = exe_is_64bit(app, install_dir);
    let user_reg = prefix_compat_data_dir(install_dir, app.app_id).map(|d| d.join("pfx").join("user.reg"));
    user_reg.and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|r| user_reg_knows_client(&r, is64))
}


#[cfg(not(windows))]
pub(crate) use proton_preflight::PrepareFailure;

#[cfg(not(windows))]
pub(crate) enum PrefixPreparation {
    NotApplicable,
    Ready(PrefixReadback),
    SetupRequired(PrefixInitializer),
}

#[cfg(not(windows))]
struct PrefixCopy {
    app_id: AppId,
    install: odin_launch::PrefixNode,
    exe: odin_launch::PrefixNode,
    tool_key: String,
    tool_template: Vec<String>,
    tool_dir: odin_launch::PrefixNode,
    tool_entry: odin_launch::PrefixNode,
    steam_root: odin_launch::PrefixNode,
    runtime: Option<odin_launch::PrefixNode>,
    private: Option<PathBuf>,
    data_path: PathBuf,
    parent: odin_launch::PrefixNode,
    manifest_path: Option<PathBuf>,
    manifest: Option<odin_launch::PrefixNode>,
    bitness: Option<bool>,
}

#[cfg(not(windows))]
impl PrefixCopy {
    fn check_sources(&self) -> Result<(), PrepareFailure> {
        for pin in [&self.install, &self.exe, &self.tool_dir, &self.tool_entry, &self.steam_root, &self.parent]
            .into_iter().chain(self.runtime.iter()).chain(self.manifest.iter()) {
            pin.recheck()?;
        }
        if self.manifest.is_none()
            && let Some(path) = &self.manifest_path
            && odin_launch::PrefixNode::optional(path, false)?.is_some()
        {
            return Err(PrepareFailure::ScopeChanged);
        }
        Ok(())
    }

    fn check_plan(&self, app: &OwnedApp, install: &Path) -> Result<(), PrepareFailure> {
        if app.app_id != self.app_id {
            return Err(PrepareFailure::ScopeChanged);
        }
        self.install.check(install)?;
        let private = odin_launch::private_play_root(app.app_id).map_err(|_| PrepareFailure::ScopeChanged)?;
        if private != self.private
            || prefix_setup_data(install, app.app_id, private.as_deref())? != self.data_path {
            return Err(PrepareFailure::ScopeChanged);
        }
        let plan = linux::plan(app, install).map_err(|_| PrepareFailure::ScopeChanged)?;
        let (key, dir, (entry, template), runtime) = plan.prefix_tool().ok_or(PrepareFailure::ScopeChanged)?;
        self.steam_root.check(plan.prefix_steam_root().ok_or(PrepareFailure::ScopeChanged)?)?;
        if key != self.tool_key || template != self.tool_template || pe_is_64bit(&plan.exe(install)) != self.bitness {
            return Err(PrepareFailure::ScopeChanged);
        }
        self.exe.check(&plan.exe(install))?;
        self.tool_dir.check(dir)?;
        self.tool_entry.check(&entry)?;
        match (&self.runtime, runtime) {
            (Some(pin), Some(path)) => pin.check(path)?,
            (None, None) => (),
            _ => return Err(PrepareFailure::ScopeChanged),
        }
        self.check_sources()
    }

    fn pfx_path(&self) -> PathBuf {
        self.data_path.join("pfx")
    }
}

#[cfg(not(windows))]
pub(crate) struct PrefixReadback {
    copy: PrefixCopy,
    data: odin_launch::PrefixNode,
    pfx: odin_launch::PrefixNode,
    registered: odin_launch::ActiveRegistration,
}

#[cfg(not(windows))]
impl PrefixReadback {
    /// Blocking filesystem recheck of the original copy. The actor must still
    /// bind this result to its current owner/login/App/turn before continuing.
    pub(crate) fn recheck(&self, app: &OwnedApp, install: &Path) -> Result<(), PrepareFailure> {
        self.copy.check_plan(app, install)?;
        self.data.check(&self.copy.data_path)?;
        let pfx_path = self.copy.pfx_path();
        self.pfx.check(&pfx_path)?;
        let current = odin_launch::registration(&self.pfx, &pfx_path, self.copy.bitness)?;
        if current.as_ref() != Some(&self.registered) {
            return Err(PrepareFailure::RegistrationUnverified);
        }
        self.data.recheck()?;
        self.copy.check_sources()
    }
}

#[cfg(not(windows))]
pub(crate) struct PrefixInitializer {
    command: Command,
    copy: PrefixCopy,
    data: odin_launch::PrefixNode,
    existing_pfx: Option<odin_launch::PrefixNode>,
}

#[cfg(not(windows))]
impl PrefixInitializer {
    pub(crate) fn run(mut self, limit: Duration) -> Result<PrefixReadback, PrepareFailure> {
        use odin_launch::PrefixNode;
        self.copy.check_sources()?;
        self.data.check(&self.copy.data_path)?;
        let pfx_path = self.copy.pfx_path();
        match &self.existing_pfx {
            Some(pfx) => pfx.check(&pfx_path)?,
            None if PrefixNode::optional(&pfx_path, true)?.is_some() => return Err(PrepareFailure::ScopeChanged),
            None => (),
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_uri::attach(self.copy.app_id, &mut self.command, &[]).map_err(|_| PrepareFailure::ScopeChanged)?;
        run_quietly(&mut self.command, limit).map_err(classify_prefix_exit)?;
        // A successful helper is only evidence that a process exited with
        // code 0. No continuation until real registration is read afterwards.
        self.copy.check_sources()?;
        self.data.check(&self.copy.data_path)?;
        let fresh_pfx = self.existing_pfx.is_none();
        let pfx = match self.existing_pfx {
            Some(pfx) => { pfx.check(&pfx_path)?; pfx }
            None => PrefixNode::optional(&pfx_path, true)?.ok_or(PrepareFailure::RegistrationUnverified)?,
        };
        if fresh_pfx && !pfx.below(&self.data) {
            return Err(PrepareFailure::ScopeChanged);
        }
        let registered = odin_launch::registration(&pfx, &pfx_path, self.copy.bitness)?
            .ok_or(PrepareFailure::RegistrationUnverified)?;
        self.data.recheck()?;
        self.copy.check_sources()?;
        Ok(PrefixReadback { copy: self.copy, data: self.data, pfx, registered })
    }
}

#[cfg(not(windows))]
fn classify_prefix_exit(failure: odin_helper::Failure) -> PrepareFailure {
    use std::os::unix::process::ExitStatusExt;
    match failure {
        odin_helper::Failure::Start(e) => PrepareFailure::from_io(&e),
        odin_helper::Failure::Timeout(_) => PrepareFailure::TimedOut,
        odin_helper::Failure::Cleanup(_) => PrepareFailure::CleanupUnverified,
        odin_helper::Failure::Exited(s) => match (s.code(), s.signal()) {
            (Some(code), _) => PrepareFailure::HelperExit(code),
            (None, Some(signal)) => PrepareFailure::HelperSignal(signal),
            _ => PrepareFailure::Unknown,
        },
        odin_helper::Failure::Command(_) => PrepareFailure::Unknown,
    }
}

#[cfg(not(windows))]
fn prefix_setup_data(install_dir: &Path, app_id: AppId, private: Option<&Path>) -> Result<PathBuf, PrepareFailure> {
    if STANDALONE_ARM {
        odin_launch::prefix_for_root(install_dir, app_id, private).map_err(|_| PrepareFailure::Unavailable)
    } else {
        local::compat::compat_data(install_dir, app_id).ok_or(PrepareFailure::Unavailable)
    }
}

#[cfg(not(windows))]
fn prefix_setup_args() -> Vec<String> {
    // Propagate the registry command's real status instead of forcing exit 0.
    vec!["/c".into(), "reg add HKCU\\Software\\Valve\\Steam\\ActiveProcess /v ActiveUser /t REG_DWORD /d 1 /f >nul 2>&1".into()]
}

/// Read the current compatibility selection before deciding whether setup
/// applies. Never turn a failed plan or unreadable prefix into NotApplicable.
#[cfg(not(windows))]
pub(crate) fn prefix_setup(app: &OwnedApp, install_dir: &Path) -> Result<PrefixPreparation, PrepareFailure> {
    use odin_launch::PrefixNode;
    if app.app_id == 0 {
        return Err(PrepareFailure::Unavailable);
    }
    let private = odin_launch::private_play_root(app.app_id).map_err(|_| PrepareFailure::ScopeChanged)?;
    let plan = linux::plan(app, install_dir).map_err(|_| PrepareFailure::Unavailable)?;
    let Some((tool_key, tool_dir, (tool_entry, tool_template), runtime)) = plan.prefix_tool() else {
        return Ok(PrefixPreparation::NotApplicable);
    };
    let steam_root = plan.prefix_steam_root().ok_or(PrepareFailure::Unavailable)?;
    let data_path = prefix_setup_data(install_dir, app.app_id, private.as_deref())?;
    let pfx_path = data_path.join("pfx");
    let outer_parent = data_path.parent().and_then(Path::parent).ok_or(PrepareFailure::Unavailable)?;
    let manifest_path = (private.is_none() && STANDALONE_ARM)
        .then(|| outer_parent.join(format!("appmanifest_{}.acf", app.app_id)));
    let manifest = manifest_path.as_deref().map(|path| PrefixNode::optional(path, false)).transpose()?.flatten();
    let exe = plan.exe(install_dir);
    let copy = PrefixCopy {
        app_id: app.app_id,
        install: PrefixNode::read(install_dir, true)?,
        exe: PrefixNode::read(&exe, false)?,
        tool_key: tool_key.to_owned(),
        tool_template,
        tool_dir: PrefixNode::read(tool_dir, true)?,
        tool_entry: PrefixNode::read(&tool_entry, false)?,
        steam_root: PrefixNode::read(steam_root, true)?,
        runtime: runtime.map(|p| PrefixNode::read(p, false)).transpose()?,
        parent: PrefixNode::read(outer_parent, true)?,
        private,
        data_path,
        manifest_path,
        manifest,
        bitness: pe_is_64bit(&exe),
    };
    let before = PrefixNode::optional(&copy.data_path, true)?;
    let pfx = PrefixNode::optional(&pfx_path, true)?;
    let registered = match &pfx {
        Some(pin) => odin_launch::registration(pin, &pfx_path, copy.bitness)?,
        None => None,
    };
    if let Some(registered) = registered {
        let data = before.ok_or(PrepareFailure::ScopeChanged)?;
        let pfx = pfx.ok_or(PrepareFailure::ScopeChanged)?;
        data.recheck()?;
        copy.check_sources()?;
        return Ok(PrefixPreparation::Ready(PrefixReadback { copy, data, pfx, registered }));
    }
    // Validate first, then use precisely that plan to stage its helper.
    #[cfg(target_os = "linux")]
    if copy.private.is_some() {
        plan.preflight(install_dir, "").map_err(|_| PrepareFailure::Unavailable)?;
        plan.bind_private_arm64().map_err(|_| PrepareFailure::ScopeChanged)?;
    }
    copy.check_plan(app, install_dir)?;
    let shim = linux::client_shim(steam_root, app.app_id).map_err(|_| PrepareFailure::Unknown)?;
    let args = prefix_setup_args();
    let expected = plan.prefix_command_shape(&args).ok_or(PrepareFailure::ScopeChanged)?;
    let mut command = plan.checked_prefix_command(app, install_dir, "cmd", &args)
        .map_err(linux::PrefixCommandError::typed)?;
    if command.get_program() != expected.get_program() || !command.get_args().eq(expected.get_args()) {
        return Err(PrepareFailure::ScopeChanged);
    }
    copy.check_plan(app, install_dir)?;
    let bound = command.get_envs().find(|(key, _)| *key == "STEAM_COMPAT_DATA_PATH")
        .and_then(|(_, value)| value).map(Path::new);
    if bound != Some(copy.data_path.as_path()) {
        return Err(PrepareFailure::ScopeChanged);
    }
    command.env("STEAM_COMPAT_CLIENT_INSTALL_PATH", shim);
    if let Some(private) = &copy.private {
        linux::verify_private_shim_files(private).map_err(|_| PrepareFailure::ScopeChanged)?;
        linux::verify_private_child(&command, private, app.app_id, &private.join("tmp"))
            .map_err(|_| PrepareFailure::ScopeChanged)?;
    }
    let data = match before {
        Some(pin) => { pin.recheck()?; pin }
        None => PrefixNode::read(&copy.data_path, true)?,
    };
    copy.check_sources()?;
    Ok(PrefixPreparation::SetupRequired(PrefixInitializer { command, copy, data, existing_pfx: pfx }))
}

pub(crate) mod odin_helper;

/// Run only the short-lived prefix initializer. On Odin the whole private
/// process group belongs to the setup, including workers it starts.
pub(crate) fn run_quietly(cmd: &mut Command, limit: Duration) -> Result<(), odin_helper::Failure> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if crate::store::qa_play_active() {
            linux::verify_queued_private_setup(cmd).map_err(odin_helper::Failure::Command)?;
        }
        return odin_helper::run(cmd, limit);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    run_quietly_legacy(cmd, limit)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn run_quietly_legacy(cmd: &mut Command, limit: Duration) -> Result<(), odin_helper::Failure> {
    use odin_helper::Failure;
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(Failure::Start)?;
    let start = Instant::now();
    let failure = loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(Failure::Exited(s)),
            Err(e) if e.kind() != std::io::ErrorKind::Interrupted => {
                #[cfg(unix)]
                if e.raw_os_error() == Some(libc::ECHILD) {
                    return Err(Failure::Cleanup("initializer is no longer waitable".into()));
                }
                break Failure::Cleanup("could not poll initializer".into());
            }
            Ok(None) | Err(_) => {}
        }
        let remaining = limit.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break Failure::Timeout(limit.as_secs());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
    };
    if child.kill().is_err() {
        return match child.try_wait() {
            Ok(Some(_)) => Err(failure),
            _ => Err(Failure::Cleanup("could not stop or verify initializer exit".into())),
        };
    }
    child.wait().map_err(|_| Failure::Cleanup("could not reap initializer".into()))?;
    Err(failure)
}

/// Linux: a command running `program` in the game's Proton prefix, or
/// `None` when the game runs natively (or can't start at all).
#[cfg(not(windows))]
pub(crate) fn in_prefix(app: &OwnedApp, install_dir: &Path, program: &str, args: &[String]) -> Option<Command> {
    linux::plan(app, install_dir).ok()?.in_prefix(app, install_dir, program, args)
}

pub mod device_emulation;
pub mod proton_preflight;
#[cfg(target_os = "linux")]
mod private_arm64;
pub use proton_preflight::{format_missing_compat_tool, missing_compat_tool_name};
pub mod runtime_config;
mod wine_version;
pub mod armada_session;

#[cfg(target_os = "linux")]
#[path = "launch_colon.rs"]
mod colon;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod odin_display;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use linux::compatibility_build;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_wrapper;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_binding;
#[cfg(not(windows))]
mod odin_launch;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod steam_terminal;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod steam_watch;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod steam_window;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_native;

#[cfg(any(not(windows), test))]
pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut compress = |block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    };
    let mut chunks = data.chunks_exact(64);
    for chunk in &mut chunks {
        let block: &[u8; 64] = chunk.try_into().unwrap();
        compress(block);
    }
    let rem = chunks.remainder();
    let mut tail = [0u8; 64];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    if rem.len() >= 56 {
        compress(&tail);
        tail = [0u8; 64];
    }
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&tail);
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(not(windows))]
mod linux {
    use super::{normalize, odin_launch, split_args};
    use local::compat::{self, CompatTool};
    use model::{LaunchOption, OwnedApp};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(super) enum PrefixCommandError {
        Gate(String),
        Io(std::io::Error, &'static str),
    }

    impl From<String> for PrefixCommandError {
        fn from(message: String) -> Self { Self::Gate(message) }
    }

    impl From<&'static str> for PrefixCommandError {
        fn from(message: &'static str) -> Self { Self::Gate(message.into()) }
    }

    impl PrefixCommandError {
        pub(super) fn typed(self) -> super::PrepareFailure {
            // Only the I/O source carries OS errno, not the message text.
            match self {
                Self::Io(error, _) => super::PrepareFailure::from_io(&error),
                Self::Gate(_) => super::PrepareFailure::Unavailable,
            }
        }

        fn original_message(self) -> String {
            match self {
                Self::Gate(message) => message,
                Self::Io(_, message) => message.into(),
            }
        }
    }

    /// How a game starts here: its executable, and the Proton to run it
    /// with when it's a Windows program.
    pub struct Plan {
        option: LaunchOption,
        tool: Option<CompatTool>,
        steam_root: Option<PathBuf>,
        runtime: Option<PathBuf>,
        #[cfg(target_os = "linux")]
        private_arm64: Option<super::private_arm64::Binding>,
    }

    /// Run a game's Linux build? Yes, unless the player forced a compatibility
    /// tool in Steam and the Windows build is what's installed. A forced
    /// Proton with only the Linux files on disk (downloaded as a native game,
    /// or before the choice) runs the Linux build: the Windows one isn't there.
    /// Likewise, nothing forced but only the Windows files on disk (Crab
    /// Game, downloaded for Windows) runs those with Proton.
    pub(super) fn use_native(forced: bool, native_installed: bool, windows_installed: bool) -> bool {
        if !native_installed && windows_installed {
            return false;
        }
        !forced || (native_installed && !windows_installed)
    }

    fn is_windows_exe(o: &LaunchOption) -> bool {
        o.executable.to_lowercase().ends_with(".exe") || o.executable.to_lowercase().ends_with(".bat")
    }

    /// The Linux and the Windows launch options, if the game has them.
    fn builds<'a>(app: &'a OwnedApp, install_dir: &Path) -> (Option<&'a LaunchOption>, Option<&'a LaunchOption>) {
        let branch = local::manage::installed_branch_for(app.app_id, install_dir);
        // An untagged Linux launcher must not double as a Windows build.
        // Probe only eligible files, once per plan. Keep explicit OS lists
        // and the original extension fallback for unknown formats.
        if super::STANDALONE_ARM && app.launch.iter().any(|o| o.os_list.is_empty()) {
            let mut native = Vec::new();
            let mut windows = Vec::new();
            let mut fallback = Vec::new();
            for o in app.launch.iter().filter(|o| o.matches_branch(&branch)) {
                if !o.os_list.is_empty() {
                    if o.os_list.split(',').any(|s| s.trim() == "linux") {
                        native.push(o);
                    }
                    if o.os_list.split(',').any(|s| s.trim() == "windows") {
                        windows.push(o);
                    }
                    continue;
                }
                let image = super::safe_install_rel(install_dir, &o.executable)
                    .filter(|p| p.is_file())
                    .and_then(|p| super::launch_image(&p));
                match image {
                    Some(super::LaunchImage::Unix) => native.push(o),
                    Some(super::LaunchImage::Pe(_)) => windows.push(o),
                    None if is_windows_exe(o) => windows.push(o),
                    None => {
                        native.push(o);
                        fallback.push(o);
                    }
                }
            }
            let select = |opts| super::select_launch_option(opts, install_dir, &branch);
            return (select(native), select(windows).or_else(|| select(fallback)));
        }
        let native = super::select_launch_option(
            app.launch.iter().filter(|o| o.os_list.split(',').any(|x| x.trim() == "linux") || (o.os_list.is_empty() && !is_windows_exe(o))),
            install_dir,
            &branch,
        );
        let windows = super::select_launch_option(
            app.launch.iter().filter(|o| o.os_list.split(',').any(|x| x.trim() == "windows") || (o.os_list.is_empty() && is_windows_exe(o))),
            install_dir,
            &branch,
        )
        .or_else(|| super::select_launch_option(app.launch.iter().filter(|o| o.os_list.is_empty()), install_dir, &branch));
        (native, windows)
    }

    /// For the Compatibility menu: `None` if no Linux build is installed,
    /// else (the Linux build is what runs without a choice here, the Windows
    /// build is installed too).
    pub fn native_build(app: &OwnedApp, install_dir: &Path) -> Option<(bool, bool)> {
        compatibility_build(app, install_dir).ok().flatten()
    }

    /// Keep the legacy native-build tuple. Ok(None) now uniquely identifies a
    /// Windows-only installation for the ARM picker. Never create a prefix.
    pub fn compatibility_build(app: &OwnedApp, install_dir: &Path) -> Result<Option<(bool, bool)>, &'static str> {
        let installed = |o: &LaunchOption| installed(install_dir, o);
        let (native, windows) = builds(app, install_dir);
        let native = native.is_some_and(installed);
        let windows = windows.is_some_and(installed);
        if !native {
            return windows.then_some(None).ok_or(odin_launch::GAME_FILE);
        }
        let steam_forced = local::find_steam_root().is_some_and(|r| compat::forced_tool(&r, app.app_id));
        Ok(Some((use_native(steam_forced, native, windows), windows)))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn detail_runtime(plan: &Plan, install_dir: &Path) -> super::DetailEntryRuntime {
        super::DetailEntryRuntime {
            bitness: super::pe_is_64bit(&plan.exe(install_dir)),
            tool: plan.tool.as_ref().map(|t| (t.name.clone(), t.dir.clone(), t.app_id, t.runtime_app)),
            runtime: plan.runtime.clone(), steam_root: plan.steam_root.clone(),
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn detail_entry_plan(app: &OwnedApp, dir: &Path)
        -> Result<(super::DetailEntryDefinition, super::DetailEntryRuntime),String> {
        let plan = self::plan(app,dir)?;
        Ok((super::DetailEntryDefinition::of(&plan.option), detail_runtime(&plan,dir)))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn detail_plan_matches(plan: &Plan, dir: &Path, entry: &super::DetailEntryChoice) -> bool {
        entry.definition.matches(&plan.option) && entry.runtime == detail_runtime(plan,dir)
    }

    pub fn plan(app: &OwnedApp, install_dir: &Path) -> Result<Plan, String> {
        let plan = plan_at(app, install_dir, local::find_steam_root(), super::app_proton(app.app_id), super::proton_override())?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        super::wine_version::validate_plan(app.app_id, plan.tool.as_ref(), plan.runtime.as_deref())?;
        Ok(plan)
    }

    fn installed(install_dir: &Path, opt: &LaunchOption) -> bool {
        if super::STANDALONE_ARM {
            return odin_launch::installed(install_dir, opt);
        }
        install_dir.join(normalize(&opt.executable)).is_file()
    }

    pub(super) fn plan_at(
        app: &OwnedApp, install_dir: &Path, root: Option<PathBuf>, choice: Option<String>, global: Option<String>,
    ) -> Result<Plan, String> {
        if super::STANDALONE_ARM {
            odin_launch::library(app.app_id, install_dir)?;
        }
        let raw_choice = choice.as_deref().filter(|name| !name.is_empty());
        let (native, windows) = builds(app, install_dir);
        let native_installed = native.is_some_and(|o| installed(install_dir, o));
        let windows_installed = windows.is_some_and(|o| installed(install_dir, o));
        if super::STANDALONE_ARM {
            odin_launch::validate_choice(raw_choice, native_installed, windows_installed)?;
        }
        let choice = raw_choice.map(str::trim).filter(|name| !name.is_empty());
        let is_native = choice.is_some_and(|name| name.eq_ignore_ascii_case(super::NATIVE));
        let is_default_proton = choice.is_some_and(|name| name.eq_ignore_ascii_case(super::DEFAULT_PROTON));
        let explicit = choice.filter(|_| !is_native && !is_default_proton);
        // A user pin is not permission to launch a different runtime. Odin
        // additionally validates the selected tool/script below.
        let own = explicit.filter(|_| !super::STANDALONE_ARM).map(|name| {
            root.as_deref().and_then(|r| compat::named_tool(r, name))
                .ok_or_else(|| super::proton_preflight::format_missing_compat_tool(name))
        }).transpose()?;
        let forced = !is_native && (
            is_default_proton || own.is_some() || (super::STANDALONE_ARM && explicit.is_some())
                || root.as_deref().is_some_and(|r| compat::forced_tool(r, app.app_id))
        );
        if let Some(o) = native
            && use_native(forced, native_installed, windows_installed)
        {
            if super::STANDALONE_ARM {
                odin_launch::validate(o, install_dir)?;
                if odin_launch::private_play_root(app.app_id)?.is_some() {
                    return Err(odin_launch::PRIVATE_PLAY.into()); // no native/private-shim fallback
                }
            }
            return Ok(Plan { option: o.clone(), tool: None, steam_root: root, runtime: None,
                #[cfg(target_os = "linux")]
                private_arm64: None,
            });
        }
        if super::STANDALONE_ARM {
            odin_launch::validate(windows.ok_or(odin_launch::NO_OPTION)?, install_dir)?;
        }
        let windows = windows.ok_or_else(|| format!("{} has no launch option for this system", app.name))?;
        let root = root.ok_or(if super::STANDALONE_ARM { odin_launch::ROOT } else { "Steam Play needs a Steam install for Proton" })?;
        let direct_odin = super::STANDALONE_ARM && super::odin_sway_direct_resolution();
        let tool = if direct_odin && explicit.is_none() {
            let selected = super::runtime_config::default_compat_tool_at(&root, app.app_id, global.as_deref(), true)?;
            odin_launch::tool(Some(&selected.name), None, |name| {
                compat::named_tool(&root, name).filter(|tool| tool.is_arm64())
            }, || None)?
        } else if super::STANDALONE_ARM {
            odin_launch::tool(explicit, global.as_deref(), |name| {
                // Only an explicit pin reaches this branch in the native Sway session.
                if direct_odin {
                    super::runtime_config::current_arm64_game_pin(name, compat::compat_tools(&root))
                } else {
                    compat::named_tool(&root, name)
                }
            }, || compat::tool_for(&root, app.app_id))?
        } else {
            match own {
                Some(tool) => tool,
                None => odin_launch::tool(None, global.as_deref(), |name| compat::named_tool(&root, name), || compat::tool_for(&root, app.app_id))?,
            }
        };
        if !install_dir.join(normalize(&windows.executable)).exists() {
            return Err(format!("{} isn't installed completely", app.name));
        }
        let runtime = runtime_for(&tool, &root)?;
        #[cfg(target_os = "linux")]
        let mut private_arm64 = None;
        if super::STANDALONE_ARM {
            let private = odin_launch::private_play_root(app.app_id)?;
            if let Some(private_root) = private.as_deref() {
                if !tool.is_arm64() || tool.runtime_app != Some(4185400) { return Err(odin_launch::RUNTIME.into()); }
                private_inputs(install_dir, windows, &tool, runtime.as_deref())?;
                #[cfg(target_os = "linux")]
                {
                    let key = explicit.ok_or("Private QA Play requires an explicit registered ARM64 tool selection.")?;
                    let binding = super::private_arm64::Binding::inspect(private_root, app.app_id, &root, key,
                        &tool, runtime.as_deref().ok_or(odin_launch::RUNTIME)?, install_dir,
                        &install_dir.join(normalize(&windows.executable)), &launch_cwd(install_dir, windows),
                        &split_args(&windows.arguments))?;
                    binding.recheck()?;
                    private_arm64 = Some(binding);
                }
            }
            odin_launch::prefix_for_root(install_dir, app.app_id, private.as_deref())?;
        }
        Ok(Plan { option: windows.clone(), tool: Some(tool), steam_root: Some(root), runtime,
            #[cfg(target_os = "linux")]
            private_arm64,
        })
    }

    /// A Windows program (by extension, or a PE file's "MZ")?
    fn is_windows_program(exe: &Path) -> bool {
        let ext = exe.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if matches!(ext.as_str(), "exe" | "bat" | "cmd" | "msi" | "com") {
            return true;
        }
        let mut head = [0u8; 2];
        std::fs::File::open(exe).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).is_ok() && &head == b"MZ"
    }

    /// Standalone ARM keeps imported Windows shortcuts in Aurora's own folder.
    /// On other hosts prefer Steam's prefix unless only the legacy Aurora
    /// prefix exists. Manual entries without an ID keep their path-based prefix.
    pub fn resolve_non_steam_compat(exe: &Path, steam_root: &Path, aurora_data_dir: &Path, steam_app_id: Option<u32>) -> (u32, PathBuf) {
        let fnv_id = exe.to_string_lossy().bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)) | 0x8000_0000;
        let aurora_dir = aurora_data_dir.join("compatdata").join(fnv_id.to_string());
        // Keep the ARM shortcut's game ID, but do not create or update a
        // Steam-owned prefix. Keep manual entries on their existing FNV path.
        if super::STANDALONE_ARM {
            if let Some(id) = steam_app_id.filter(|&id| id != 0) {
                return (id, aurora_data_dir.join("compatdata").join("shortcuts").join(id.to_string()));
            }
            return (fnv_id, aurora_dir);
        }
        if let Some(sid) = steam_app_id.filter(|&id| id != 0) {
            let steam_dir = steam_root.join("steamapps").join("compatdata").join(sid.to_string());
            if steam_dir.is_dir() || !aurora_dir.is_dir() {
                return (sid, steam_dir);
            }
        }
        (fnv_id, aurora_dir)
    }

    // Only inspect Wine layout metadata. An empty compatdata directory can be
    // left behind by a failed launch. Never enumerate user profiles or saves.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn previous_shortcut_prefix(exe: &Path, steam: &Path, data: &Path, id: u32) -> bool {
        fn populated(dir: &Path) -> bool {
            let pfx = dir.join("pfx");
            pfx.join("drive_c").is_dir() && ["system.reg", "user.reg"].iter().any(|file| {
                std::fs::symlink_metadata(pfx.join(file)).is_ok_and(|m| m.is_file() && m.len() > 0)
            })
        }
        if id == 0 || !exe.is_absolute() || !exe.is_file() || !is_windows_program(exe) {
            return false;
        }
        let (_, target) = resolve_non_steam_compat(exe, steam, data, Some(id));
        if populated(&target) {
            return false;
        }
        let (_, legacy) = resolve_non_steam_compat(exe, steam, data, None);
        let old = steam.join("steamapps/compatdata").join(id.to_string());
        [legacy, old].iter().any(|dir| {
            dir != &target
                && [dir.clone(), dir.join("pfx"), dir.join("pfx/drive_c")].iter()
                    .all(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()))
                && populated(dir)
        })
    }

    /// The command for a non-Steam game and whether its verified explicit
    /// Android tool selection needs the post-WSI Lepton display alias.
    pub fn non_steam(exe: &Path, args: &[String], raw_args: &str, steam_app_id: Option<u32>,
        scoped_pin: Option<Option<&str>>) -> Result<(Command, bool), String> {
        if crate::store::qa_play_active() { return Err(odin_launch::PRIVATE_PLAY.into()); }
        use std::os::unix::process::CommandExt;
        let is_windows = is_windows_program(exe);
        // Use a shortcut's saved pin only when the caller supplied that
        // shortcut's id, never one guessed from an executable or a path hash.
        let saved = super::shortcut_compat_choice(scoped_pin, || steam_app_id.filter(|id| *id != 0).and_then(super::app_proton));
        let compat_pin = super::non_steam_shortcut_compat_pin(is_windows, saved.as_deref())?;
        let mut lepton_wayland_alias = false;
        let mut cmd = if let Some(pinned) = compat_pin {
            let root = local::find_steam_root().ok_or(if super::STANDALONE_ARM {
                odin_launch::ROOT
            } else {
                "Windows games need a Steam install for Proton"
            })?;
            let aurora_data = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").ok_or("no data folder")?.data_dir().to_path_buf();
            // A path can belong to several games or accounts. On the handheld
            // only an explicit import can associate it with a Steam shortcut ID.
            let resolved_id = steam_app_id.filter(|&id| id != 0).or_else(|| {
                if super::STANDALONE_ARM { None } else { local::shortcuts::app_id_for_exe(&root, None, exe) }
            });
            let (id, data) = resolve_non_steam_compat(exe, &root, &aurora_data, resolved_id);
            let global = scoped_pin.is_none().then(super::proton_override).flatten();
            // A scoped automatic choice must not inherit a numeric shortcut
            // mapping; ordinary compatibility defaults remain available.
            let lookup_id = if scoped_pin.is_some() { 0 } else { id };
            let tool = odin_launch::tool(pinned, global.as_deref(), |name| compat::named_tool(&root, name), || compat::tool_for(&root, lookup_id))?;
            lepton_wayland_alias = super::lepton_apk_needs_wayland_alias(pinned, &tool, exe);
            let runtime = runtime_for(&tool, &root)?;
            if is_windows {
                super::preflight_proton_tool_with_probe(
                    &tool.name,
                    &tool.display,
                    &tool.dir,
                    &tool.script(),
                    runtime.as_deref(),
                    exe,
                    raw_args,
                    super::proton_preflight::HostTranslationProbe::system(),
                )
                .map_err(|err| {
                    tracing::warn!(code = err.code(), tool = %tool.name, "non-steam proton preflight failed");
                    err.ui_message()
                })?;
            } else {
                let (script, _) = tool
                    .commandline()
                    .ok_or_else(|| super::proton_preflight::format_missing_compat_tool(&tool.name))?;
                odin_launch::check_tool_script(&script, runtime.is_none())?;
            }
            std::fs::create_dir_all(&data).map_err(|e| format!("couldn't create the Proton prefix: {e}"))?;
            tracing::info!("launching non-Steam game {} with {}", exe.display(), tool.display);
            let mut c = super::build_compat_tool_command(
                &tool,
                runtime.as_deref(),
                "waitforexitandrun",
                exe,
                args,
            );
            odin_launch::configure_proton_env(
                &mut c,
                &tool,
                runtime.as_deref(),
                &root,
                &data,
                exe.parent().unwrap_or(exe),
                None,
                id,
            );
            c
        } else {
            // A game unpacked from an archive or an AppImage often isn't executable yet.
            make_executable(exe);
            tracing::info!("launching non-Steam game {}", exe.display());
            let mut c = Command::new(exe);
            c.args(args);
            c
        };
        cmd.process_group(0);
        Ok((cmd, lepton_wayland_alias))
    }

    /// Give a program its x bits (where it has r bits) if it has none.
    fn make_executable(exe: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(exe) {
            let mode = meta.permissions().mode();
            if mode & 0o100 == 0 {
                tracing::info!("{} wasn't executable; fixing that", exe.display());
                let _ = std::fs::set_permissions(exe, std::fs::Permissions::from_mode(mode | ((mode & 0o444) >> 2)));
            }
        }
    }

    fn launch_cwd(dir: &Path, option: &LaunchOption) -> PathBuf {
        if option.working_dir.is_empty() {
            dir.join(normalize(&option.executable)).parent().unwrap_or(dir).to_path_buf()
        } else {
            dir.join(normalize(&option.working_dir))
        }
    }

    // Check the kernel mount flag, not file mode bits (chmod is not isolation).
    // This is a source-path preflight, NOT a sandbox for descendants or aliases.
    #[cfg(target_os = "linux")]
    fn private_read_only(path: &Path) -> bool {
        use std::os::fd::AsRawFd;
        use rustix::fs::{open, Mode, OFlags};
        let Ok(fd) = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) else { return false };
        let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: fd is live; fstatvfs initializes the output only on success.
        unsafe { libc::fstatvfs(fd.as_raw_fd(), info.as_mut_ptr()) == 0
            && info.assume_init().f_flag & libc::ST_RDONLY != 0 }
    }

    #[cfg(not(target_os = "linux"))]
    fn private_read_only(_: &Path) -> bool { false }

    fn private_inputs(dir: &Path, option: &LaunchOption, tool: &CompatTool, runtime: Option<&Path>) -> Result<(), String> {
        // The optional URI probe creates an app profile in XDG_RUNTIME_DIR,
        // outside the sealed generation. Never invoke its writer for this mode.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if crate::odin_uri::enabled() { return Err(odin_launch::PRIVATE_PLAY.into()); }
        let entry = runtime.ok_or(odin_launch::RUNTIME)?;
        let exe = dir.join(normalize(&option.executable));
        let cwd = launch_cwd(dir, option);
        let script = tool.script();
        // Preserve the game's declared resource cwd, but never launch it in a
        // writable real library. Neither a different game nor a remount is a fallback.
        for path in [dir, &exe, &cwd, &tool.dir, &script, entry, entry.parent().ok_or(odin_launch::RUNTIME)?] {
            if !path.is_absolute() || !private_read_only(path) {
                return Err("Private QA Play requires verified read-only game, tool, runtime and working-directory mounts.".into());
            }
        }
        Ok(())
    }

    fn pin_private_child(cmd: &mut Command, root: &Path, app_id: u32, data: &Path, install: &Path, cwd: &Path) -> Result<(), String> {
        if odin_launch::private_play_root(app_id)?.as_deref() != Some(root) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        #[cfg(target_os = "linux")]
        super::private_arm64::Binding::prepared(root, app_id)?.verify_path_env(cmd)?;
        cmd.current_dir(cwd);
        // Same fallible shader preparation for setup and game, before private
        // env verification. No shader-directory work for ordinary helpers.
        crate::shaders::apply_env(cmd, install, app_id).map_err(|e| format!("private shader cache: {e}"))?;
        odin_launch::pin_private_env(cmd, root, app_id, data)?;
        verify_private_child(cmd, root, app_id, cwd)
    }

    pub(super) fn verify_private_child(cmd: &Command, root: &Path, app_id: u32, cwd: &Path) -> Result<(), String> {
        odin_launch::verify_private_env(cmd, root, app_id)?;
        // Wrappers and queued helpers must retain the exact selected tool,
        // runtime and library environment. Recheck all source stamps (including
        // install, target and cwd) before accepting these bindings.
        #[cfg(target_os = "linux")]
        super::private_arm64::Binding::prepared(root, app_id)?.verify_path_env(cmd)?;
        let cache = root.join("shadercache").join(app_id.to_string());
        if cmd.get_current_dir() != Some(cwd) || !private_shader_bindings(cmd, &cache) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        Ok(())
    }

    // session may queue the initializer and attach other command settings.
    // Revalidate at the last launch.rs boundary before the helper's spawn.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn verify_queued_private_setup(cmd: &Command) -> Result<(), String> {
        use std::ffi::OsStr;
        let val = |key: &str| cmd.get_envs().find(|(k, _)| *k == OsStr::new(key)).and_then(|(_, v)| v);
        let id = val("SteamAppId").and_then(OsStr::to_str).and_then(|s| s.parse::<u32>().ok()).ok_or(odin_launch::PRIVATE_PLAY)?;
        let root = odin_launch::private_play_root(id)?.ok_or(odin_launch::PRIVATE_PLAY)?;
        let mut args = cmd.get_args();
        if crate::odin_uri::enabled() || args.next() != Some(OsStr::new("--verb=waitforexitandrun"))
            || args.next() != Some(OsStr::new("--")) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        let script = Path::new(args.next().ok_or(odin_launch::PRIVATE_PLAY)?);
        let runtime = Path::new(cmd.get_program());
        let install = Path::new(val("STEAM_COMPAT_INSTALL_PATH").ok_or(odin_launch::PRIVATE_PLAY)?);
        for path in [install, script, runtime, runtime.parent().ok_or(odin_launch::RUNTIME)?] {
            if !path.is_absolute() || !private_read_only(path) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        }
        // prepared() now compares the live O_PATH source stamps for the bound
        // install, game file and declared cwd too, even though this helper's
        // actual cwd is the private tmp directory and argv targets only cmd.
        let bound = super::private_arm64::Binding::prepared(&root, id)?;
        if !bound.matches_install(install) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        let expected = bound.command(OsStr::new("cmd"), &super::prefix_setup_args());
        if !super::private_arm64::same_command(cmd, &expected) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        verify_private_shim_files(&root)?;
        verify_private_child(cmd, &root, id, &root.join("tmp"))
    }

    fn private_shader_bindings(cmd: &Command, cache: &Path) -> bool {
        use std::ffi::OsStr;
        let bound = |key: &str, value: Option<&OsStr>| cmd.get_envs().any(|(k, v)| k == OsStr::new(key) && v == value);
        for (key, suffix) in [("STEAM_COMPAT_SHADER_PATH", ""), ("MESA_SHADER_CACHE_DIR", ""), ("MESA_GLSL_CACHE_DIR", ""),
            ("VKD3D_SHADER_CACHE_PATH", ""), ("__GL_SHADER_DISK_CACHE_PATH", "nvidiav1"),
            ("DXVK_STATE_CACHE_PATH", "DXVK_state_cache"), ("DXVK_SHADER_CACHE_PATH", "DXVK_state_cache"),
            ("FOSSILIZE_DUMP_PATH", "fossilize")] {
            let value = if suffix.is_empty() { cache.to_owned() } else { cache.join(suffix) };
            if !bound(key, Some(value.as_os_str())) { return false; }
        }
        ["FOSSILIZE_DUMP_PATH_OVERRIDE", "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS",
            "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS_DYNAMIC_LIST", "VKD3D_SHADER_CACHE_PATH_READ_ONLY"]
            .iter().all(|k| bound(k, None))
    }

    #[cfg(test)]
    mod private_child_tests {
        use super::*;

        // Command inspection only; no game, driver or native tool is invoked.
        #[test]
        fn private_cache_must_be_explicit_after_wrapping() {
            let cache = Path::new("/private/shadercache/1299360");
            let mut c = Command::new("/fixture/proton");
            assert!(!private_shader_bindings(&c, cache));
            for key in ["STEAM_COMPAT_SHADER_PATH", "MESA_SHADER_CACHE_DIR", "MESA_GLSL_CACHE_DIR", "VKD3D_SHADER_CACHE_PATH"] {
                c.env(key, cache);
            }
            c.env("__GL_SHADER_DISK_CACHE_PATH", cache.join("nvidiav1"))
                .env("DXVK_STATE_CACHE_PATH", cache.join("DXVK_state_cache"))
                .env("DXVK_SHADER_CACHE_PATH", cache.join("DXVK_state_cache"))
                .env("FOSSILIZE_DUMP_PATH", cache.join("fossilize"));
            for key in ["FOSSILIZE_DUMP_PATH_OVERRIDE", "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS",
                "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS_DYNAMIC_LIST", "VKD3D_SHADER_CACHE_PATH_READ_ONLY"] {
                c.env_remove(key);
            }
            assert!(private_shader_bindings(&c, cache));
            c.env("DXVK_SHADER_CACHE_PATH", "/library");
            assert!(!private_shader_bindings(&c, cache));
            c.env("DXVK_SHADER_CACHE_PATH", cache.join("DXVK_state_cache"))
                .env("FOSSILIZE_DUMP_PATH_OVERRIDE", "/library");
            assert!(!private_shader_bindings(&c, cache));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn a_writable_real_cwd_or_missing_mount_is_not_read_only() {
            let t = tempfile::tempdir().unwrap();
            assert!(!private_read_only(t.path()));
            assert!(!private_read_only(&t.path().join("missing")));
        }
    }

    // The runtime itself is exec'd. Inspect it again before creating a prefix
    // because it can change between preview, plan selection and preparation.
    fn check_runtime_entry(entry: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(odin_launch::RUNTIME_PERMISSION.into());
            }
            Err(_) => return Err(odin_launch::RUNTIME.into()),
        };
        if !meta.is_file() {
            return Err(odin_launch::RUNTIME.into());
        }
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(odin_launch::RUNTIME_PERMISSION.into());
        }
        Ok(())
    }

    fn runtime_for(tool: &CompatTool, root: &Path) -> Result<Option<PathBuf>, String> {
        let Some(id) = tool.runtime_app.filter(|&id| id != 0) else { return Ok(None) };
        let entry = compat::app_dir(root, id).map(|d| d.join("_v2-entry-point"));
        if !super::STANDALONE_ARM {
            return Ok(entry.filter(|p| p.is_file()));
        }
        check_runtime_entry(entry.as_deref().ok_or(odin_launch::RUNTIME)?)?;
        Ok(entry)
    }

    /// A tool with no runtime declaration runs directly. Keep the runtime
    /// chosen by the plan even when the library detaches before spawn.
    #[cfg(test)]
    fn proton_base(tool: &CompatTool, runtime: Option<&Path>) -> Command {
        match runtime {
            Some(entry) => {
                let mut c = Command::new(entry);
                c.arg("--verb=waitforexitandrun").arg("--").arg(tool.script());
                c
            }
            None => Command::new(tool.script()),
        }
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn compatibility_build_requires_the_windows_entry_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("steamapps/common/Fixture");
        std::fs::create_dir_all(&dir).unwrap();
        let app = OwnedApp {
            app_id: 4_000_000_023,
            launch: vec![LaunchOption {
                executable: "Fixture.exe".into(), os_list: "windows".into(), ..Default::default()
            }], ..Default::default()
        };
        assert!(compatibility_build(&app, &dir).is_err());
        std::fs::write(dir.join("Fixture.exe"), b"MZ").unwrap();
        assert_eq!(compatibility_build(&app, &dir), Ok(None));
        assert!(compatibility_build(&app, &dir.join("Gone")).is_err());
        assert!(!root.path().join("steamapps/compatdata").exists());
    }

    #[test]
    fn proton_architecture_runtime_command() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-proton-command-{}-{nonce}", std::process::id()));
        let apps = root.join("steamapps");
        for (runtime, name) in [(4183110, "SteamLinuxRuntime_4"), (4185400, "SteamLinuxRuntime_4-arm64")] {
            let dir = apps.join("common").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            use std::os::unix::fs::PermissionsExt;
            let entry = dir.join("_v2-entry-point");
            std::fs::write(&entry, b"").unwrap();
            std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(
                apps.join(format!("appmanifest_{runtime}.acf")),
                format!(r#""AppState" {{ "appid" "{runtime}" "installdir" "{name}" }}"#),
            ).unwrap();
        }
        let tool = CompatTool {
            app_id: Some(4628740),
            name: "proton_11-arm64".into(),
            display: "Proton 11.0 (ARM64)".into(),
            dir: apps.join("common/Proton 11.0 (ARM64)"),
            runtime_app: Some(4185400),
        };
        // Inspect the command only. No executable or real prefix is needed.
        let runtime = runtime_for(&tool, &root).unwrap();
        let cmd = proton_base(&tool, runtime.as_deref());
        assert_eq!(cmd.get_program(), apps.join("common/SteamLinuxRuntime_4-arm64/_v2-entry-point").as_os_str());
        assert_eq!(cmd.get_args().last(), Some(tool.script().as_os_str()));
        assert!(!apps.join("compatdata").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Our steamclient DLL for a Proton game (matching its bitness), unless
    /// it's a native game, the DLL isn't there, or
    /// `STEAMINRUST_PROTON_CLIENT=0` turns this off.
    pub fn client_dll(plan: &Plan, install_dir: &Path) -> Option<PathBuf> {
        client_dll_with(
            plan,
            install_dir,
            std::env::var_os("STEAMINRUST_PROTON_CLIENT").as_deref(),
            super::steamclient_dll,
        )
    }

    pub(super) fn client_dll_with(
        plan: &Plan,
        install_dir: &Path,
        proton_client_env: Option<&std::ffi::OsStr>,
        resolve_dll: impl FnOnce(bool) -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        client_dll_with_linux(
            plan,
            install_dir,
            proton_client_env,
            resolve_dll,
            super::runtime_config::verified_linux_guest_so,
        )
    }

    pub(super) fn client_dll_with_linux(
        plan: &Plan,
        install_dir: &Path,
        proton_client_env: Option<&std::ffi::OsStr>,
        resolve_dll: impl FnOnce(bool) -> Option<PathBuf>,
        resolve_linux_so: impl FnOnce(super::runtime_config::BinaryKind) -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        if proton_client_env == Some(std::ffi::OsStr::new("0")) {
            return None;
        }
        if !plan.uses_proton() {
            let kind = super::runtime_config::resolve_linux_binary_kind(&plan.exe(install_dir), install_dir);
            return resolve_linux_so(kind);
        }
        resolve_dll(super::pe_is_64bit(&plan.exe(install_dir))?)
    }

    fn open_validated_linux_guest_so(path: &Path, expected_machine: u16) -> Option<std::fs::File> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        let lmeta = std::fs::symlink_metadata(path).ok()?;
        if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() || lmeta.nlink() != 1 {
            return None;
        }
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let fmeta = f.metadata().ok()?;
        if !fmeta.file_type().is_file()
            || fmeta.nlink() != 1
            || fmeta.dev() != lmeta.dev()
            || fmeta.ino() != lmeta.ino()
        {
            return None;
        }
        let mut head = [0u8; 64];
        f.read_exact(&mut head).ok()?;
        if !super::runtime_config::validate_linux_guest_elf_header(&head, fmeta.len(), expected_machine) {
            return None;
        }
        f.seek(SeekFrom::Start(0)).ok()?;
        Some(f)
    }

    /// Stage a validated Linux guest `steamclient.so` into Aurora's private
    /// `data_dir/linux-steamclient/{aarch64,x86_64}/steamclient.so` with mode `0o755`.
    pub(super) fn stage_linux_guest_so_in(
        data_dir: &Path,
        binary: super::runtime_config::BinaryKind,
        src: &Path,
    ) -> Result<PathBuf, String> {
        use std::io::{Seek, SeekFrom};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        let (arch_dir, expected_machine) = super::runtime_config::linux_guest_elf_machine(binary)
            .ok_or_else(|| format!("unsupported Linux guest binary kind: {binary:?}"))?;
        let base = data_dir.join("linux-steamclient");
        if std::fs::symlink_metadata(&base).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{}: unexpected symlink", base.display()));
        }
        let stage_dir = base.join(arch_dir);
        if std::fs::symlink_metadata(&stage_dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{}: unexpected symlink", stage_dir.display()));
        }
        std::fs::create_dir_all(&stage_dir).map_err(|e| format!("{}: {e}", stage_dir.display()))?;

        let mut file = open_validated_linux_guest_so(src, expected_machine)
            .ok_or_else(|| format!("invalid Linux guest steamclient.so: {}", src.display()))?;
        let src_meta = file.metadata().map_err(|e| format!("{}: {e}", src.display()))?;
        let src_sha = sha256_file(&mut file).map_err(|e| format!("{}: {e}", src.display()))?;
        let dst = stage_dir.join("steamclient.so");
        if let Some(mut existing) = open_validated_linux_guest_so(&dst, expected_machine) {
            if let Ok(dst_meta) = existing.metadata() {
                let mtime_ok = matches!(
                    (src_meta.modified(), dst_meta.modified()),
                    (Ok(sm), Ok(dm)) if dm >= sm
                );
                let mode_ok = (dst_meta.permissions().mode() & 0o777) == 0o755;
                if src_meta.len() == dst_meta.len()
                    && mtime_ok
                    && mode_ok
                    && sha256_file(&mut existing).is_ok_and(|dst_sha| dst_sha == src_sha)
                {
                    return Ok(dst);
                }
            }
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", src.display()))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = stage_dir.join(format!(".steamclient.so.{}.{seq}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", dst.display()))?;
        let copy = std::io::copy(&mut file, &mut out);
        drop(out);
        if let Err(e) = copy {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dst.display()));
        }
        if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dst.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dst.display()));
        }
        let mut staged = open_validated_linux_guest_so(&dst, expected_machine)
            .ok_or_else(|| format!("staged Linux guest steamclient.so failed ELF validation: {}", dst.display()))?;
        let staged_sha = sha256_file(&mut staged).map_err(|e| format!("{}: {e}", dst.display()))?;
        if staged_sha != src_sha {
            return Err(format!("staged Linux guest steamclient.so SHA-256 mismatch: {}", dst.display()));
        }
        Ok(dst)
    }

    pub(super) fn stage_linux_guest_so(
        binary: super::runtime_config::BinaryKind,
        src: &Path,
    ) -> Result<PathBuf, String> {
        let data_dir = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .ok_or("no data folder")?
            .data_dir()
            .to_path_buf();
        stage_linux_guest_so_in(&data_dir, binary, src)
    }

    /// Configure non-Proton Linux guest `steamclient.so` discovery via
    /// `LD_LIBRARY_PATH` and `STEAM_CLIENT_PATH` without setting any Proton/Wine
    /// environment variables.
    pub(super) fn apply_linux_guest_env(cmd: &mut Command, staged_so: &Path) {
        cmd.env("STEAM_CLIENT_PATH", staged_so);
        if let Some(dir) = staged_so.parent() {
            let dir_str = dir.to_string_lossy();
            let merged = match super::existing_cmd_env(cmd, "LD_LIBRARY_PATH") {
                Some(existing) if !existing.is_empty() => {
                    if existing.split(':').next() == Some(dir_str.as_ref()) {
                        existing
                    } else {
                        format!("{dir_str}:{existing}")
                    }
                }
                _ => dir_str.into_owned(),
            };
            cmd.env("LD_LIBRARY_PATH", merged);
        }
    }

    /// If `~/.steam/sdk64/steamclient.so` exists on the host, shadow it read-only
    /// inside a private `bwrap` mount namespace so `libsteam_api.so` loads
    /// Aurora's staged `steamclient.so` without ever mutating `~/.steam/sdk64/`.
    pub(super) fn maybe_shadow_steam_sdk64_with(
        cmd: Command,
        staged_so: &Path,
        sdk64_so: &Path,
        bwrap: Option<&Path>,
    ) -> Command {
        if std::fs::symlink_metadata(sdk64_so).is_err() {
            return cmd;
        }
        match std::fs::metadata(sdk64_so) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                tracing::warn!(
                    sdk64 = %sdk64_so.display(),
                    "host ~/.steam/sdk64/steamclient.so is not a regular file; skipping bwrap --ro-bind and falling back to LD_LIBRARY_PATH + STEAM_CLIENT_PATH without mutating ~/.steam/sdk64"
                );
                return cmd;
            }
            Err(err) => {
                tracing::warn!(
                    sdk64 = %sdk64_so.display(),
                    error = %err,
                    "host ~/.steam/sdk64/steamclient.so is a dangling symlink or inaccessible; skipping bwrap --ro-bind and falling back to LD_LIBRARY_PATH + STEAM_CLIENT_PATH without mutating ~/.steam/sdk64"
                );
                return cmd;
            }
        }
        let Some(bwrap_bin) = bwrap.filter(|p| p.is_file()) else {
            tracing::warn!(
                sdk64 = %sdk64_so.display(),
                "host ~/.steam/sdk64/steamclient.so exists and bwrap is unavailable; falling back to LD_LIBRARY_PATH + STEAM_CLIENT_PATH without mutating ~/.steam/sdk64"
            );
            return cmd;
        };
        let mut w = Command::new(bwrap_bin);
        w.arg("--dev-bind")
            .arg("/")
            .arg("/")
            .arg("--ro-bind")
            .arg(staged_so)
            .arg(sdk64_so)
            .arg("--")
            .arg(cmd.get_program())
            .args(cmd.get_args());
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => w.env(k, v),
                None => w.env_remove(k),
            };
        }
        if let Some(dir) = cmd.get_current_dir() {
            w.current_dir(dir);
        }
        std::os::unix::process::CommandExt::process_group(&mut w, 0);
        w
    }

    pub(super) fn maybe_shadow_steam_sdk64(cmd: Command, staged_so: &Path) -> Command {
        let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
            return cmd;
        };
        let sdk64_so = PathBuf::from(home).join(".steam/sdk64/steamclient.so");
        let bwrap = Path::new("/usr/bin/bwrap");
        maybe_shadow_steam_sdk64_with(cmd, staged_so, &sdk64_so, bwrap.is_file().then_some(bwrap))
    }

    /// A stand-in for the Steam folder, given to Proton as
    /// `STEAM_COMPAT_CLIENT_INSTALL_PATH`: every entry links to the real
    /// one, except `legacycompat/steamclient{,64}.dll`, which are ours.
    /// Proton copies those two into the prefix's Steam folder on every
    /// launch, and the game's steam_api loads them from there. A later
    /// launch through Steam itself copies Valve's back.
    pub fn client_shim(root: &Path, app_id: model::AppId) -> Result<PathBuf, String> {
        // A private Play never even resolves the normal shared proton-steam directory.
        if let Some(private) = odin_launch::private_play_root(app_id)? {
            #[cfg(target_os = "linux")]
            super::private_arm64::Binding::prepared(&private, app_id)?;
            return private_client_shim(&private);
        }
        let dir = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").ok_or("no data folder")?.data_dir().join("proton-steam");
        if super::STANDALONE_ARM {
            let pair = arm_shim_pair()?;
            return client_shim_arm_in(root, &dir, &pair);
        }
        let compat = dir.join("legacycompat");
        std::fs::create_dir_all(&compat).map_err(|e| format!("{}: {e}", compat.display()))?;
        link_entries(root, &dir, &["legacycompat"])?;
        let _ = link_entries(&root.join("legacycompat"), &compat, &["steamclient.dll", "steamclient64.dll"]);
        for (is64, name) in [(true, "steamclient64.dll"), (false, "steamclient.dll")] {
            let dst = compat.join(name);
            match super::steamclient_dll_for_app(app_id, is64) {
                Some(src) if !up_to_date(&src, &dst) => {
                    let tmp = compat.join(format!(".{name}.tmp"));
                    std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)).map_err(|e| format!("{}: {e}", dst.display()))?;
                }
                Some(_) => {}
                // No DLL of that bitness: Proton copies nothing, the prefix keeps what it has.
                None => {
                    let _ = std::fs::remove_file(&dst);
                }
            }
        }
        Ok(dir)
    }

    fn arm_shim_pair() -> Result<super::ArmGuestSteamclientPair, String> {
        super::arm_guest_steamclient_pair()
            .or_else(|| {
                (!super::runtime_config::arm_guest_env_opted_out())
                    .then(super::runtime_config::verified_guest_pair)
                    .flatten()
                    .map(|(dll32, dll64)| super::ArmGuestSteamclientPair { dll32, dll64 })
            })
            .ok_or_else(|| "Aurora ARM64 guest steamclient DLL pair is unavailable or invalid".into())
    }

    // Do not link even entries of the empty private source. A concurrent
    // addition must not be imported; output allows only the two regular DLLs.
    fn private_shim_dirs(private: &Path) -> Result<(PathBuf, PathBuf), String> {
        let source = private.join("client-source");
        let shim = private.join("client-shim");
        let legacy = shim.join("legacycompat");
        for d in [&source, &shim] { odin_launch::private_entry(private, d, true, false)?; }
        let entries = |dir: &Path| std::fs::read_dir(dir).map_err(|_| odin_launch::PRIVATE_PLAY);
        if entries(&source)?.next().is_some() { return Err(odin_launch::PRIVATE_PLAY.into()); }
        for entry in entries(&shim)? {
            if entry.map_err(|_| odin_launch::PRIVATE_PLAY)?.file_name() != "legacycompat" {
                return Err(odin_launch::PRIVATE_PLAY.into());
            }
            odin_launch::private_entry(private, &legacy, true, false)?;
            for dll in entries(&legacy)? {
                let dll = dll.map_err(|_| odin_launch::PRIVATE_PLAY)?;
                if !matches!(dll.file_name().to_str(), Some("steamclient.dll" | "steamclient64.dll")) {
                    return Err(odin_launch::PRIVATE_PLAY.into());
                }
                odin_launch::private_entry(private, &dll.path(), false, false)?;
            }
        }
        Ok((shim, legacy))
    }

    pub(super) fn verify_private_shim_files(private: &Path) -> Result<(), String> {
        let (_, legacy) = private_shim_dirs(private)?;
        for (name, is64) in [("steamclient.dll", false), ("steamclient64.dll", true)] {
            let path = legacy.join(name);
            odin_launch::private_entry(private, &path, false, false)?;
            if !super::valid_pe_dll_file(&path, is64) { return Err(odin_launch::PRIVATE_PLAY.into()); }
        }
        Ok(())
    }

    fn private_client_shim(private: &Path) -> Result<PathBuf, String> {
        // Use the ordinary approved guest provider and validated staging, not
        // a real Steam root, a per-user shared shim, or the host legacy DLLs.
        let pair = arm_shim_pair()?;
        let (shim, legacy) = private_shim_dirs(private)?;
        if !super::valid_pe_dll_file(&pair.dll64, true) || !super::valid_pe_dll_file(&pair.dll32, false) {
            return Err("Aurora ARM64 guest steamclient DLL pair is unavailable or invalid".into());
        }
        make_private_dir(&legacy)?;
        odin_launch::private_entry(private, &legacy, true, false)?;
        stage_validated_dll(&pair.dll64, &legacy, "steamclient64.dll", true)?;
        stage_validated_dll(&pair.dll32, &legacy, "steamclient.dll", false)?;
        verify_private_shim_files(private)?;
        Ok(shim)
    }

    #[cfg(test)]
    mod private_shim_tests {
        use super::*;
        use std::fs;

        #[test]
        fn empty_source_and_only_expected_regular_shim_files_are_required() {
            let tmp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            let source = root.join("client-source");
            let shim = root.join("client-shim");
            fs::create_dir(&source).unwrap();
            fs::create_dir(&shim).unwrap();
            assert_eq!(private_shim_dirs(&root).unwrap(), (shim.clone(), shim.join("legacycompat")));
            fs::create_dir(source.join("steamapps")).unwrap();
            assert!(private_shim_dirs(&root).is_err());
            assert!(!shim.join("steamapps").exists());
        }

        #[test]
        fn private_shim_never_accepts_a_shared_legacy_directory_or_extra_entry() {
            let tmp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            fs::create_dir(root.join("client-source")).unwrap();
            let shim = root.join("client-shim");
            fs::create_dir(&shim).unwrap();
            let other = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(other.path(), shim.join("legacycompat")).unwrap();
            assert!(private_shim_dirs(&root).is_err());
            assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
        }
    }

    // Only a fixed child under a prevalidated, store-owned directory. No
    // recursive mkdir, permissions change, cleanup or fallback on failure.
    fn make_private_dir(path: &Path) -> Result<(), String> {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(_) => Err(odin_launch::PRIVATE_PLAY.into()),
        }
    }

    /// Fail-closed ARM64 client shim staging: requires a complete, validated
    /// sibling 32/64-bit PE DLL pair and stages both into `dir/legacycompat/`
    /// directly from validated non-symlink file descriptors.
    pub(super) fn client_shim_arm_in(
        root: &Path,
        dir: &Path,
        pair: &super::ArmGuestSteamclientPair,
    ) -> Result<PathBuf, String> {
        if std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{}: unexpected symlink", dir.display()));
        }
        let compat = dir.join("legacycompat");
        if std::fs::symlink_metadata(&compat).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{}: unexpected symlink", compat.display()));
        }
        if !super::valid_pe_dll_file(&pair.dll64, true) || !super::valid_pe_dll_file(&pair.dll32, false) {
            return Err("Aurora ARM64 guest steamclient DLL pair is unavailable or invalid".into());
        }
        std::fs::create_dir_all(&compat).map_err(|e| format!("{}: {e}", compat.display()))?;
        link_entries(root, dir, &["legacycompat"])?;
        let _ = link_entries(&root.join("legacycompat"), &compat, &["steamclient.dll", "steamclient64.dll"]);
        stage_validated_dll(&pair.dll64, &compat, "steamclient64.dll", true)?;
        stage_validated_dll(&pair.dll32, &compat, "steamclient.dll", false)?;
        Ok(dir.to_path_buf())
    }

    fn sha256_file(file: &mut std::fs::File) -> std::io::Result<[u8; 32]> {
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(super::sha256_bytes(&buf))
    }

    fn is_up_to_date_regular(src_meta: &std::fs::Metadata, src_sha: &[u8; 32], dst: &Path, is64: bool) -> bool {
        let Some(mut dst_file) = super::open_validated_pe_dll(dst, is64) else {
            return false;
        };
        let Ok(dst_meta) = dst_file.metadata() else {
            return false;
        };
        if src_meta.len() != dst_meta.len() {
            return false;
        }
        let mtime_ok = matches!((src_meta.modified(), dst_meta.modified()), (Ok(sm), Ok(dm)) if dm >= sm);
        mtime_ok && sha256_file(&mut dst_file).is_ok_and(|dst_sha| dst_sha == *src_sha)
    }

    fn stage_validated_dll(src: &Path, compat: &Path, name: &str, is64: bool) -> Result<(), String> {
        use std::io::{Seek, SeekFrom};
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        let dst = compat.join(name);
        let mut file = super::open_validated_pe_dll(src, is64)
            .ok_or_else(|| format!("invalid guest steamclient DLL: {}", src.display()))?;
        let src_meta = file.metadata().map_err(|e| format!("{}: {e}", src.display()))?;
        let src_sha = sha256_file(&mut file).map_err(|e| format!("{}: {e}", src.display()))?;
        if is_up_to_date_regular(&src_meta, &src_sha, &dst, is64) {
            return Ok(());
        }
        file.seek(SeekFrom::Start(0)).map_err(|e| format!("{}: {e}", src.display()))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = compat.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", dst.display()))?;
        let copy = std::io::copy(&mut file, &mut out);
        drop(out);
        if let Err(e) = copy {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dst.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dst.display()));
        }
        let mut staged = super::open_validated_pe_dll(&dst, is64)
            .ok_or_else(|| format!("staged guest DLL failed PE validation: {}", dst.display()))?;
        let staged_sha = sha256_file(&mut staged).map_err(|e| format!("{}: {e}", dst.display()))?;
        if staged_sha != src_sha {
            return Err(format!("staged guest DLL SHA-256 mismatch: {}", dst.display()));
        }
        Ok(())
    }

    /// Symlink each entry of `from` into `to` (except `skip`), fixing links
    /// that point elsewhere (Steam moved).
    fn link_entries(from: &Path, to: &Path, skip: &[&str]) -> Result<(), String> {
        let entries = std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
        for e in entries.flatten() {
            let name = e.file_name();
            if skip.iter().any(|s| name == *s) {
                continue;
            }
            let link = to.join(&name);
            if std::fs::read_link(&link).is_ok_and(|t| t == e.path()) {
                continue;
            }
            if std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
                let _ = std::fs::remove_file(&link);
            }
            let _ = std::os::unix::fs::symlink(e.path(), &link);
        }
        Ok(())
    }

    /// `dst` is a copy of `src` made after `src` last changed.
    fn up_to_date(src: &Path, dst: &Path) -> bool {
        let (Ok(s), Ok(d)) = (std::fs::metadata(src), std::fs::metadata(dst)) else { return false };
        s.len() == d.len() && matches!((s.modified(), d.modified()), (Ok(sm), Ok(dm)) if dm >= sm)
    }

    impl Plan {
        #[cfg(target_os = "linux")]
        pub(super) fn bind_private_arm64(&self) -> Result<(), String> {
            self.private_arm64.as_ref().ok_or(odin_launch::PRIVATE_PLAY)?.bind()
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(super) fn verify_private_game_command(&self, cmd: &Command, app: &OwnedApp, install_dir: &Path) -> Result<(), String> {
            let private = odin_launch::private_play_root(app.app_id)?.ok_or(odin_launch::PRIVATE_PLAY)?;
            let bound = super::private_arm64::Binding::prepared(&private, app.app_id)?;
            if self.private_arm64.as_ref() != Some(bound) { return Err(odin_launch::PRIVATE_PLAY.into()); }
            if !bound.matches_install(install_dir) { return Err(odin_launch::PRIVATE_PLAY.into()); }
            let expected = bound.game_command();
            if super::private_arm64::same_command(cmd, &expected) { return Ok(()); }
            // The one built-in Odin scope is permitted only with its full exact
            // prefix and child argv; never search arbitrary wrapper arguments.
            let scoped = super::odin_scoped_command(expected, Some(app.app_id), std::process::id());
            if super::private_arm64::same_command(cmd, &scoped) { return Ok(()); }
            Err("Private QA Play launch command differs from its selected ARM64 plan.".into())
        }

        pub fn uses_proton(&self) -> bool {
            self.tool.is_some()
        }

        pub(super) fn prefix_steam_root(&self) -> Option<&Path> {
            self.steam_root.as_deref()
        }

        pub(super) fn prefix_tool(&self) -> Option<(&str, &Path, (PathBuf, Vec<String>), Option<&Path>)> {
            let tool = self.tool.as_ref()?;
            let recipe = tool.commandline().unwrap_or_else(|| (tool.script(), Vec::new()));
            Some((&tool.name, &tool.dir, recipe, self.runtime.as_deref()))
        }

        pub(super) fn prefix_command_shape(&self, args: &[String]) -> Option<Command> {
            Some(super::build_compat_tool_command(self.tool.as_ref()?, self.runtime.as_deref(), "waitforexitandrun", "cmd", args))
        }

        /// Run read-only Proton/Wine preflight validation before prefix creation
        /// or process spawn so corrupt/missing tools surface an actionable error.
        pub fn preflight(
            &self,
            install_dir: &Path,
            user_launch_options: &str,
        ) -> Result<Option<super::proton_preflight::ToolPreflightReport>, String> {
            let Some(tool) = &self.tool else {
                return Ok(None);
            };
            #[cfg(target_os = "linux")]
            if let Some(binding) = &self.private_arm64 { binding.recheck()?; }
            let exe = self.exe(install_dir);
            let report = super::preflight_proton_tool_with_probe(
                &tool.name,
                &tool.display,
                &tool.dir,
                &tool.script(),
                self.runtime.as_deref(),
                &exe,
                user_launch_options,
                super::proton_preflight::HostTranslationProbe::system(),
            )
            .map_err(|err| {
                tracing::warn!(code = err.code(), tool = %tool.name, "proton preflight validation failed");
                err.ui_message()
            })?;
            for warning in &report.warnings {
                tracing::warn!(tool = %tool.name, "{warning}");
            }
            Ok(Some(report))
        }

        /// A pending installer can outlive a removable library or runtime.
        /// Re-check before the first write and never change the selected tool.
        fn prepare_prefix(&self, tool: &CompatTool, app: &OwnedApp, install_dir: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
            self.prepare_prefix_checked(tool, app, install_dir).map_err(PrefixCommandError::original_message)
        }

        fn prepare_prefix_checked(&self, tool: &CompatTool, app: &OwnedApp, install_dir: &Path) -> Result<(PathBuf, Option<PathBuf>), PrefixCommandError> {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            super::wine_version::validate_plan(app.app_id, Some(tool), self.runtime.as_deref())?;
            if super::STANDALONE_ARM {
                odin_launch::validate(&self.option, install_dir)?;
                odin_launch::check_tool_script(&tool.script(), self.runtime.is_none())?;
                if let Some(entry) = self.runtime.as_deref() {
                    check_runtime_entry(entry)?;
                }
                let private = odin_launch::private_play_root(app.app_id)?;
                let data = odin_launch::prefix_for_root(install_dir, app.app_id, private.as_deref())?;
                if let Some(root) = &private {
                    if !tool.is_arm64() || tool.runtime_app != Some(4185400) || self.runtime.is_none() {
                        return Err(odin_launch::RUNTIME.into());
                    }
                    private_inputs(install_dir, &self.option, tool, self.runtime.as_deref())?;
                    #[cfg(target_os = "linux")]
                    self.bind_private_arm64()?;
                    private_client_shim(root)?;
                    #[cfg(target_os = "linux")]
                    self.bind_private_arm64()?;
                    use std::os::unix::fs::DirBuilderExt;
                    match std::fs::DirBuilder::new().mode(0o700).create(&data) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                        Err(e) => return Err(PrefixCommandError::Io(e, odin_launch::PREFIX)),
                    }
                    odin_launch::private_entry(root, &data, true, false)?;
                } else {
                    std::fs::create_dir_all(&data).map_err(|e| PrefixCommandError::Io(e, odin_launch::PREFIX))?;
                }
                return Ok((data, private));
            }
            let data = compat::compat_data(install_dir, app.app_id).ok_or(odin_launch::PREFIX)?;
            std::fs::create_dir_all(&data).map_err(|e| PrefixCommandError::Io(e, odin_launch::PREFIX))?;
            Ok((data, None))
        }

        /// `program args…` inside the game's Proton prefix (install scripts:
        /// redistributables, anti-cheat setup, `reg import`). `None` for a
        /// native game.
        pub fn in_prefix(&self, app: &OwnedApp, install_dir: &Path, program: &str, args: &[String]) -> Option<Command> {
            // Install scripts are not supported in private Play. Only the
            // fixed, internally generated prefix initializer enters this path.
            if crate::store::qa_play_active() { return None; }
            self.checked_in_prefix(app, install_dir, program, args).ok()
        }

        pub(super) fn checked_in_prefix(&self, app: &OwnedApp, install_dir: &Path, program: &str, args: &[String]) -> Result<Command, String> {
            self.checked_prefix_command(app, install_dir, program, args).map_err(PrefixCommandError::original_message)
        }

        pub(super) fn checked_prefix_command(&self, app: &OwnedApp, install_dir: &Path, program: &str, args: &[String]) -> Result<Command, PrefixCommandError> {
            let tool = self.tool.as_ref().ok_or("not a Proton game")?;
            let root = self.steam_root.clone().unwrap_or_default();
            let (data, private) = self.prepare_prefix_checked(tool, app, install_dir)?;
            let mut cmd = super::build_compat_tool_command(
                tool,
                self.runtime.as_deref(),
                "waitforexitandrun",
                program,
                args,
            );
            #[cfg(target_os = "linux")]
            if let Some(binding) = &self.private_arm64 {
                binding.recheck()?;
                let expected = binding.command(std::ffi::OsStr::new(program), args);
                if !super::private_arm64::same_command(&cmd, &expected) { return Err(odin_launch::PRIVATE_PLAY.into()); }
            }
            let library = install_dir.parent().and_then(Path::parent);
            odin_launch::configure_proton_env(
                &mut cmd,
                tool,
                self.runtime.as_deref(),
                &root,
                &data,
                install_dir,
                library,
                app.app_id,
            );
            if let Some(private) = private {
                let cwd = private.join("tmp");
                pin_private_child(&mut cmd, &private, app.app_id, &data, install_dir, &cwd)?;
            } else {
                cmd.current_dir(install_dir);
            }
            cmd.env("SteamAppId", app.app_id.to_string());
            Ok(cmd)
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(super) fn proton_dir(&self) -> Option<&Path> {
            self.tool.as_ref().map(|tool| tool.dir.as_path())
        }

        pub fn exe(&self, install_dir: &Path) -> PathBuf {
            install_dir.join(normalize(&self.option.executable))
        }

        pub fn describe(&self) -> String {
            match &self.tool {
                Some(t) => format!("Runs with {}", t.display),
                None => "Native Linux version".to_string(),
            }
        }

        pub(super) fn cwd(&self, install_dir: &Path) -> PathBuf {
            launch_cwd(install_dir, &self.option)
        }

        pub fn command(&self, app: &OwnedApp, install_dir: &Path) -> Result<Command, String> {
            use std::os::unix::process::CommandExt;
            let o = &self.option;
            let exe = install_dir.join(normalize(&o.executable));
            let private = odin_launch::private_play_root(app.app_id)?;
            if private.is_some() && self.tool.is_none() {
                // No private native guest staging exists. Even a cached plan
                // must not chmod the real executable or use the shared shim.
                return Err(odin_launch::PRIVATE_PLAY.into());
            }
            let id = app.app_id.to_string();
            let mut cmd = match &self.tool {
                None => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    super::odin_native::check(&exe)?;
                    // Installed before Aurora kept the files' executable flag
                    // ("Permission denied"): fix it, like Steam would have set it.
                    make_executable(&exe);
                    let mut c = Command::new(&exe);
                    c.args(split_args(&o.arguments));
                    c
                }
                Some(tool) => self.proton(tool, app, install_dir, &exe)?,
            };
            tracing::info!("launching {} ({}) {}", app.name, exe.display(), self.describe());
            cmd.env("SteamAppId", &id).env("SteamGameId", &id).env("SteamOverlayGameId", &id);
            if private.is_none() {
                cmd.current_dir(self.cwd(install_dir));
                crate::shaders::apply_env(&mut cmd, install_dir, app.app_id).map_err(|e| format!("shader cache: {e}"))?;
            }
            // Its own process group, so stopping the game stops everything it started.
            cmd.process_group(0);
            Ok(cmd)
        }

        /// `proton waitforexitandrun <exe>`, inside the Steam Linux Runtime
        /// container when the tool asks for one (how Steam runs it).
        fn proton(&self, tool: &CompatTool, app: &OwnedApp, install_dir: &Path, exe: &Path) -> Result<Command, String> {
            let root = self.steam_root.clone().unwrap_or_default();
            let (data, private) = self.prepare_prefix(tool, app, install_dir)?;
            let launch_args = split_args(&self.option.arguments);
            let mut cmd = super::build_compat_tool_command(
                tool,
                self.runtime.as_deref(),
                "waitforexitandrun",
                exe,
                &launch_args,
            );
            #[cfg(target_os = "linux")]
            if let Some(binding) = &self.private_arm64 {
                binding.recheck()?;
                let expected = binding.command(exe.as_os_str(), &launch_args);
                if !super::private_arm64::same_command(&cmd, &expected) { return Err(odin_launch::PRIVATE_PLAY.into()); }
            }
            let library = install_dir.parent().and_then(Path::parent);
            odin_launch::configure_proton_env(
                &mut cmd,
                tool,
                self.runtime.as_deref(),
                &root,
                &data,
                install_dir,
                library,
                app.app_id,
            );
            if let Some(private) = private {
                pin_private_child(&mut cmd, &private, app.app_id, &data, install_dir, &self.cwd(install_dir))?;
            }
            Ok(cmd)
        }
    }
}

// ------------------------------------------------------------ Win32

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    const REG_SZ: u32 = 1;
    const REG_DWORD: u32 = 4;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const TH32CS_SNAPPROCESS: u32 = 0x2;

    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut c_void, len: *mut u32) -> i32;
        fn RegSetKeyValueW(key: isize, sub: *const u16, value: *const u16, kind: u32, data: *const c_void, len: u32) -> i32;
        fn RegDeleteKeyValueW(key: isize, sub: *const u16, value: *const u16) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, name: *mut u16, len: *mut u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snap: *mut c_void, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(snap: *mut c_void, entry: *mut ProcessEntry) -> i32;
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> *mut c_void;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn QueryInformationJobObject(job: *mut c_void, class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
    }

    /// Windows Job Object handle that tracks the spawned game process and all
    /// of its descendants across launcher handoffs.
    pub struct JobGuard(*mut c_void);

    unsafe impl Send for JobGuard {}

    impl JobGuard {
        pub fn attach(child: &std::process::Child) -> Option<Self> {
            use std::os::windows::io::AsRawHandle;
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return None;
            }
            let ok = unsafe { AssignProcessToJobObject(job, child.as_raw_handle().cast()) };
            if ok == 0 {
                unsafe { CloseHandle(job) };
                return None;
            }
            Some(Self(job))
        }

        pub fn has_processes(&self) -> bool {
            // JobObjectBasicAccountingInformation (class 1): ActiveProcesses is a u32
            // at byte offset 36 (after four 8-byte LARGE_INTEGERs and one u32 TotalProcesses).
            const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: u32 = 1;
            #[repr(C)]
            struct BasicAccounting {
                total_user_time: i64,
                total_kernel_time: i64,
                this_period_user_time: i64,
                this_period_kernel_time: i64,
                total_page_fault_count: u32,
                total_processes: u32,
                active_processes: u32,
                total_terminated_processes: u32,
            }
            let mut info: BasicAccounting = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    (&mut info as *mut BasicAccounting).cast(),
                    std::mem::size_of::<BasicAccounting>() as u32,
                    std::ptr::null_mut(),
                )
            };
            ok != 0 && info.active_processes > 0
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
    }

    /// Open a program or shortcut the way Explorer does (UAC prompt included).
    pub fn shell_open(file: &Path, args: &str, dir: &Path) -> Result<(), String> {
        const SW_SHOWNORMAL: i32 = 1;
        let (op, f, a, d) = (wide("open"), wide(&file.to_string_lossy()), wide(args), wide(&dir.to_string_lossy()));
        // SAFETY: all strings are NUL-terminated UTF-16 that outlive the call.
        let r = unsafe { ShellExecuteW(0, op.as_ptr(), f.as_ptr(), a.as_ptr(), d.as_ptr(), SW_SHOWNORMAL) };
        // Values above 32 mean success; 1223 is the player cancelling the UAC prompt.
        if r > 32 { Ok(()) } else { Err(format!("couldn't start {} (error {r})", file.display())) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn reg_string(sub: &str, value: &str) -> Option<String> {
        let (sub, value) = (wide(sub), wide(value));
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKCU, sub.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
        (r == 0).then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1).min(buf.len())]))
    }

    pub fn reg_dword(sub: &str, value: &str) -> Option<u32> {
        let (sub, value) = (wide(sub), wide(value));
        let mut v = 0u32;
        let mut len = 4u32;
        let r = unsafe { RegGetValueW(HKCU, sub.as_ptr(), value.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut len) };
        (r == 0).then_some(v)
    }

    pub fn set_string(sub: &str, value: &str, data: &str) -> Result<(), String> {
        let (s, v, d) = (wide(sub), wide(value), wide(data));
        let r = unsafe { RegSetKeyValueW(HKCU, s.as_ptr(), v.as_ptr(), REG_SZ, d.as_ptr().cast(), (d.len() * 2) as u32) };
        if r == 0 { Ok(()) } else { Err(format!("registry {sub}\\{value}: error {r}")) }
    }

    pub fn set_dword(sub: &str, value: &str, data: u32) -> Result<(), String> {
        let (s, v) = (wide(sub), wide(value));
        let r = unsafe { RegSetKeyValueW(HKCU, s.as_ptr(), v.as_ptr(), REG_DWORD, (&data as *const u32).cast(), 4) };
        if r == 0 { Ok(()) } else { Err(format!("registry {sub}\\{value}: error {r}")) }
    }

    pub fn delete_value(sub: &str, value: &str) -> Result<(), String> {
        let (s, v) = (wide(sub), wide(value));
        unsafe { RegDeleteKeyValueW(HKCU, s.as_ptr(), v.as_ptr()) };
        Ok(())
    }

    fn image(pid: u32) -> Option<(bool, String)> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut code = 0u32;
            let alive = GetExitCodeProcess(h, &mut code) != 0 && code == STILL_ACTIVE;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let name = if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() };
            CloseHandle(h);
            Some((alive, name))
        }
    }

    pub fn is_alive(pid: u32) -> bool {
        image(pid).is_some_and(|(alive, _)| alive)
    }

    pub fn is_steam_process(pid: u32) -> bool {
        image(pid).is_some_and(|(alive, name)| alive && name.to_lowercase().ends_with("\\steam.exe"))
    }

    pub fn processes_in(dir: &Path) -> Vec<u32> {
        let want_trimmed = dir.to_string_lossy().to_lowercase();
        let want_trimmed = want_trimmed.trim_end_matches(['\\', '/']);
        let want_prefix = format!("{want_trimmed}\\");
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return out;
            }
            let mut e: ProcessEntry = std::mem::zeroed();
            e.size = std::mem::size_of::<ProcessEntry>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                if let Some((true, name)) = image(e.pid) {
                    let lower = name.to_lowercase();
                    if PathBuf::from(&name).starts_with(dir) || lower.starts_with(&want_prefix) {
                        out.push(e.pid);
                    }
                }
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    /// steam.exe is running, whatever the registry says.
    pub fn steam_exe_running() -> bool {
        let mut found = false;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return false;
            }
            let mut e: ProcessEntry = std::mem::zeroed();
            e.size = std::mem::size_of::<ProcessEntry>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok && !found {
                let len = e.exe.iter().position(|&c| c == 0).unwrap_or(e.exe.len());
                found = String::from_utf16_lossy(&e.exe[..len]).eq_ignore_ascii_case("steam.exe");
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        found
    }

    // Linux only (see the other `win`).
    pub fn steam_pid_file() -> Option<u32> {
        None
    }
    pub fn steam_launch_running(_: model::AppId) -> bool {
        false
    }
}

/// Linux: Steam mirrors its registry in `~/.steam/registry.vdf` (read only
/// here) and the running client in `~/.steam/steam.pid`.
#[cfg(not(windows))]
mod win {
    use std::path::{Path, PathBuf};

    pub fn dot_steam() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".steam"))
    }

    fn registry_value(sub: &str, value: &str) -> Option<String> {
        let text = std::fs::read_to_string(dot_steam()?.join("registry.vdf")).ok()?;
        let kv = vdf::parse(&text).ok()?;
        let mut keys = vec!["Registry", "HKCU"];
        keys.extend(sub.split('\\').filter(|k| !k.is_empty()));
        // Key case differs between Steam versions (Apps / apps).
        let mut obj = kv.obj(keys[0])?;
        for k in &keys[1..] {
            obj = obj.iter().find(|(name, _)| name.eq_ignore_ascii_case(k))?.1.as_obj()?;
        }
        obj.iter().find(|(name, _)| name.eq_ignore_ascii_case(value))?.1.as_str().map(String::from)
    }

    pub fn reg_string(sub: &str, value: &str) -> Option<String> {
        registry_value(sub, value)
    }
    pub fn reg_dword(sub: &str, value: &str) -> Option<u32> {
        registry_value(sub, value)?.trim().parse().ok()
    }
    pub fn set_string(_: &str, _: &str, _: &str) -> Result<(), String> {
        Err("no registry".into())
    }
    pub fn set_dword(_: &str, _: &str, _: u32) -> Result<(), String> {
        Err("no registry".into())
    }
    pub fn delete_value(_: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    pub fn is_alive(pid: u32) -> bool {
        pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
    }
    pub fn is_steam_process(pid: u32) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if super::steam_watch::live_start(pid).is_none() {
            return false;
        }
        is_alive(pid) && std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "steam")
    }
    /// The pid the running client wrote to `~/.steam/steam.pid`.
    pub fn steam_pid_file() -> Option<u32> {
        std::fs::read_to_string(dot_steam()?.join("steam.pid")).ok()?.trim().parse().ok()
    }

    fn pids() -> impl Iterator<Item = u32> {
        std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok())
    }

    /// Steam starts every game as `reaper SteamLaunch AppId=<id> -- ...`.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    pub fn steam_launch_running(app_id: model::AppId) -> bool {
        let want = format!("AppId={app_id}");
        pids().any(|pid| {
            let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else { return false };
            let mut args = raw.split(|b| *b == 0).take_while(|a| *a != b"--");
            let (mut launch, mut id) = (false, false);
            for a in &mut args {
                launch |= a == b"SteamLaunch";
                id |= a == want.as_bytes();
            }
            launch && id
        })
    }

    /// Processes whose program or working folder is inside `dir`.
    pub fn processes_in(dir: &Path) -> Vec<u32> {
        let me = std::process::id();
        pids()
            .filter(|&pid| pid != me)
            .filter(|pid| ["exe", "cwd"].iter().any(|l| std::fs::read_link(format!("/proc/{pid}/{l}")).is_ok_and(|p| p.starts_with(dir))))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn w114_private_qa_external_gate_is_fail_closed() {
        // Same first gate shared by shortcut, official Steam and host entry
        // points. No command construction, environment mutation, real path
        // reads or child process needed. A shortcut-derived AppID is not
        // evidence of the selected owned private game.
        let result = super::refuse_private_external_launch(true);
        assert_eq!(result.unwrap_err(),
            "Private QA Play only supports the verified Aurora game launch; external launch stopped.");
    }

    #[test]
    fn w114_external_gate_does_not_restrict_ordinary_launch() {
        // The existing normal admission/validation continues after this gate.
        assert!(super::refuse_private_external_launch(false).is_ok());
    }

    #[test]
    fn ordinary_diagnoses_keep_six_fault_classes_separate_on_any_host() {
        use super::runtime_config::OrdinaryLaunchFault::*;
        let fex = super::proton_preflight::ToolPreflightError::MissingArm64TranslationLayer {
            tool_name: "fixture".into(),
            target_arch: super::proton_preflight::BinaryArch::X86,
            binfmt_status: "unavailable".into(),
            detail: String::new(),
        }.ui_message();
        for (message, expected) in [
            (fex.as_str(), MissingCompatTool),
            ("library manifest missing", UnmountedLibraryOrManifest),
            ("game executable missing", MissingExecutable),
            ("Proton prefix unavailable", UnavailablePrefix),
            ("network offline", OfflineUnavailable),
            ("invalid launch options", InvalidLaunchPreferenceOrOptions),
        ] {
            let d = super::diagnose_ordinary_launch_error(message);
            assert_eq!(d.fault, expected, "{message}");
            assert!(!d.should_request_steam_handoff && !d.may_start_steam_or_host && !d.mutates_steam_vdf);
        }
        assert!(super::diagnose_ordinary_launch_error(&fex).recovery.contains("FEX/binfmt"));
    }

    #[test]
    fn host_profile_messages_preserve_the_target_after_ready() {
        let ready = std::cell::Cell::new(false);
        let mut profiles = Vec::new();
        let mut messages = b"STEAMHOST-PROFILE 76561197960265769\nstartup info\nSTEAMHOST-READY\r\n".to_vec();
        messages.extend_from_slice(b"STEAMHOST-PROFILE 76561197960265770\n\xff\nSTEAMHOST-PROFILE 42\nSTEAMHOST-PROFILE 76561197960265771\r\n");
        super::read_steamhost_messages(std::io::Cursor::new(messages), || ready.set(true), |target| {
            assert!(ready.get());
            profiles.push(target);
        });
        assert!(ready.get());
        assert_eq!(profiles, [76561197960265770, 76561197960265771]);
    }

    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn forced_proton_with_only_the_linux_build_runs_native() {
        use super::linux::use_native;
        // Nothing forced: the Linux build.
        assert!(use_native(false, true, false));
        assert!(use_native(false, true, true));
        // Proton forced and the Windows build installed: Proton.
        assert!(!use_native(true, false, true));
        assert!(!use_native(true, true, true));
        // Proton forced, only the Linux build on disk (Dead Island Riptide DE).
        assert!(use_native(true, true, false));
        // Proton forced, nothing installed: Proton's error, as before.
        assert!(!use_native(true, false, false));
        // Nothing forced, only the Windows build on disk (Crab Game): Proton.
        assert!(!use_native(false, false, true));
        // Nothing forced, nothing installed: the Linux build's error, as before.
        assert!(use_native(false, false, false));
    }

    /// Crab Game's case end to end: Linux and Windows launch options, only
    /// the Windows files downloaded, no choice made. Needs a Steam install
    /// with a Proton (skipped otherwise).
    #[cfg(not(windows))]
    #[test]
    fn windows_files_only_run_with_proton() {
        if local::find_steam_root().is_none_or(|r| local::compat::tool_for(&r, 0).is_none()) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("sir-crab-{}", std::process::id())).join("steamapps").join("common").join("Crab Game");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Crab Game.exe"), b"MZ").unwrap();
        let opt = |exe: &str, os: &str| model::LaunchOption { executable: exe.into(), os_list: os.into(), ..Default::default() };
        let app = OwnedApp { app_id: 4_000_000_001, name: "Crab".into(), launch: vec![opt("Crab Game.exe", "windows"), opt("Crab Game.x86_64", "linux")], ..Default::default() };
        let plan = super::linux::plan(&app, &dir).expect("a plan");
        assert!(plan.uses_proton(), "{}", plan.describe());
        let _ = std::fs::remove_dir_all(dir.ancestors().nth(3).unwrap());
    }

    /// A game with both builds on disk (like BeamNG.drive): native unless
    /// the Compatibility menu picks Proton.
    #[cfg(not(windows))]
    #[test]
    fn native_is_the_default_choice_for_games_with_a_linux_build() {
        let dir = std::env::temp_dir().join(format!("sir-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("BinLinux")).unwrap();
        std::fs::write(dir.join("Game.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("BinLinux/Game.x64"), b"").unwrap();
        let opt = |exe: &str, os: &str| model::LaunchOption { executable: exe.into(), os_list: os.into(), ..Default::default() };
        // An app id no real Steam config maps a tool to.
        let app = OwnedApp { app_id: 4_000_000_123, name: "Both".into(), launch: vec![opt("Game.exe", "windows"), opt("BinLinux/Game.x64", "linux")], ..Default::default() };
        let runs_native = || linux::plan(&app, &dir).is_ok_and(|p| !p.uses_proton());
        assert_eq!(native_build(&app, &dir), Some((true, true)));
        assert!(runs_native());
        set_app_proton(app.app_id, Some(NATIVE.into()));
        assert!(runs_native());
        // Proton (fails without a Proton installed, but never runs native).
        set_app_proton(app.app_id, Some(DEFAULT_PROTON.into()));
        assert!(!runs_native());
        set_app_proton(app.app_id, None);
        // Only the Windows build: no Native choice.
        let win = OwnedApp { launch: vec![opt("Game.exe", "windows")], ..app.clone() };
        assert_eq!(native_build(&win, &dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detail_entry_identity_is_metadata_not_a_name_index_or_fallback() {
        let mk = |arg: &str| model::LaunchOption { executable: "fixture".into(),
            arguments: arg.into(), description: "Play".into(), working_dir: ".".into(),
            os_list: "linux".into(), ..Default::default() };
        let a = mk("alpha");
        let b = mk("beta");
        let receipt = DetailEntryDefinition::of(&b);
        assert_eq!(receipt.unique_in(&[a.clone(),b.clone()]), Some(1));
        assert_eq!(receipt.unique_in(&[b.clone(),a.clone()]), Some(0));
        assert_eq!(receipt.unique_in(&[a.clone()]), None);
        assert_eq!(receipt.unique_in(&[b.clone(),a,b.clone()]), None);
        for field in 0..6 {
            let mut changed = b.clone();
            match field { 0 => changed.executable.push('x'), 1 => changed.arguments.push('x'),
                2 => changed.working_dir.push('x'), 3 => changed.description.push('x'),
                4 => changed.os_list.push('x'), _ => changed.beta_key.push('x') }
            assert_eq!(receipt.unique_in(&[changed]), None);
        }
    }

    #[test]
    fn detail_entry_catalog_is_exact_and_cloned_choice_consumes_once() {
        let a = model::LaunchOption { executable: "fixture".into(), ..Default::default() };
        let b = model::LaunchOption { arguments: "variant".into(), ..a.clone() };
        let snapshot = [DetailEntryDefinition::of(&a), DetailEntryDefinition::of(&b)];
        assert!(DetailEntryDefinition::catalog_matches(&snapshot,&[a.clone(),b.clone()]));
        assert!(!DetailEntryDefinition::catalog_matches(&snapshot,&[b.clone(),a.clone()]));
        assert!(!DetailEntryDefinition::catalog_matches(&snapshot,&[a.clone()]));
        assert!(!DetailEntryDefinition::catalog_matches(&snapshot,&[a,b.clone(),b]));
        let claim = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        let stale = claim.clone();
        assert!(claim_detail_entry(&claim));
        assert!(!claim_detail_entry(&stale));
    }

    #[test]
    fn launch_choice_tier_keeps_distinct_installed_ties_not_display_labels() {
        let opt = |arg: &str, branch: &str, exe: &str| model::LaunchOption {
            executable: exe.into(), arguments: arg.into(), description: "Play".into(),
            beta_key: branch.into(), ..Default::default()
        };
        let options = [
            opt("ignored", "other", "exists"),
            opt("a", "", "exists"), opt("not a choice", "", "absent"),
            opt("b", "", "exists"), opt("invalid", "", ""),
            opt("beta", "preview", "exists"), opt("beta2", "preview", "exists"),
        ];
        for (branch, expected) in [("public", vec!["a", "b"]), ("PREVIEW", vec!["beta", "beta2"])] {
            let ranked = |input: Vec<&model::LaunchOption>| -> Vec<String> {
                preferred_launch_tier(
                    input, branch, |o| o.executable == "exists",
                    |out: &mut Vec<String>, opt, present| {
                        if present { out.push(opt.arguments.clone()); }
                    },
                )
            };
            assert_eq!(ranked(options.iter().collect()), expected);
            assert_eq!(ranked(options.iter().rev().collect()), expected.into_iter().rev().collect::<Vec<_>>());
        }
    }

    #[test]
    fn launch_choice_tier_does_not_promote_a_lower_branch_when_the_winner_is_missing() {
        let opt = |branch: &str, exe: &str| model::LaunchOption {
            executable: exe.into(), beta_key: branch.into(), ..Default::default()
        };
        let options = [opt("", "good"), opt("preview", "missing"), opt("other", "other")];
        let present = |o: &model::LaunchOption| o.executable == "good";
        let defaults: Option<&model::LaunchOption> = preferred_launch_tier(
            &options, "preview", present,
            |out: &mut Option<_>, opt, _| { out.get_or_insert(opt); },
        );
        assert_eq!(defaults.unwrap().executable, "missing"); // preserve the old default and its error
        let choices: Vec<&model::LaunchOption> = preferred_launch_tier(
            &options, "preview", present,
            |out: &mut Vec<_>, opt, installed| { if installed { out.push(opt); } },
        );
        assert!(choices.is_empty());
    }

    #[test]
    fn select_launch_option_respects_betakey_and_existing_files() {
        let dir = std::env::temp_dir().join(format!("sir-betakey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("start-tModLoader.bat"), b"@echo off\r\n").unwrap();

        let opts = vec![
            model::LaunchOption {
                executable: "tModLoader.exe".into(),
                os_list: "windows".into(),
                beta_key: "1.3-legacy".into(),
                ..Default::default()
            },
            model::LaunchOption {
                executable: "start-tModLoader.bat".into(),
                os_list: "windows".into(),
                ..Default::default()
            },
        ];

        assert_eq!(select_launch_option(&opts, &dir, "public").map(|o| o.executable.as_str()), Some("start-tModLoader.bat"));
        assert_eq!(select_launch_option(&opts, &dir, "1.4-preview").map(|o| o.executable.as_str()), Some("start-tModLoader.bat"));
        assert_eq!(select_launch_option(&opts, &dir, "1.3-legacy").map(|o| o.executable.as_str()), Some("tModLoader.exe"));
        assert_eq!(select_launch_option(&opts, &dir, "1.3-LEGACY").map(|o| o.executable.as_str()), Some("tModLoader.exe"));

        // Among equal-priority unkeyed options, prefer the one present on disk.
        let unkeyed = vec![
            model::LaunchOption { executable: "missing.exe".into(), os_list: "windows".into(), ..Default::default() },
            model::LaunchOption { executable: "start-tModLoader.bat".into(), os_list: "windows".into(), ..Default::default() },
        ];
        assert_eq!(select_launch_option(&unkeyed, &dir, "public").map(|o| o.executable.as_str()), Some("start-tModLoader.bat"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn executable_follows_installed_manifest_branch() {
        let root = std::env::temp_dir().join(format!("sir-manifest-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let steamapps = root.join("steamapps");
        let install_dir = steamapps.join("common").join("tModLoader");
        std::fs::create_dir_all(&install_dir).unwrap();

        let (legacy_exe, default_exe, os) = if cfg!(windows) {
            ("tModLoader.exe", "start-tModLoader.bat", "windows")
        } else if cfg!(target_os = "macos") {
            ("tModLoader.app/Contents/MacOS/tModLoader", "start-tModLoader.sh", "macos")
        } else {
            ("tModLoader", "start-tModLoader.sh", "linux")
        };
        std::fs::write(install_dir.join(default_exe), b"").unwrap();

        let app = OwnedApp {
            app_id: 1281930,
            name: "tModLoader".into(),
            launch: vec![
                model::LaunchOption { executable: legacy_exe.into(), os_list: os.into(), beta_key: "1.3-legacy".into(), ..Default::default() },
                model::LaunchOption { executable: default_exe.into(), os_list: os.into(), ..Default::default() },
            ],
            ..Default::default()
        };

        // No manifest -> defaults to public -> picks default_exe.
        assert_eq!(executable(&app, &install_dir), Some(install_dir.join(default_exe)));

        // Manifest with BetaKey = 1.3-legacy -> picks legacy_exe.
        std::fs::write(
            steamapps.join("appmanifest_1281930.acf"),
            "\"AppState\" { \"appid\" \"1281930\" \"UserConfig\" { \"BetaKey\" \"1.3-legacy\" } }",
        )
        .unwrap();
        assert_eq!(executable(&app, &install_dir), Some(install_dir.join(legacy_exe)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn standalone_game_restores_lsfg_and_scrubs_wsi_without_enabling_scope() {
        use std::ffi::OsStr;
        for session in [None, Some(OsStr::new("0"))] {
            for (saved, disabled) in [
                ("unset", Some("1")),
                ("set:0", Some("0")),
                ("set:1", Some("1")),
                ("set:", Some("")),
            ] {
                let mut game = Command::new("game");
                assert!(!odin_scope_apply_env(&mut game, session, Some(OsStr::new("wayland-0")),
                    None, None, Some(OsStr::new(saved))));
                let env: std::collections::BTreeMap<_, _> = game.get_envs().collect();
                assert_eq!(env[OsStr::new("DISABLE_LSFG_SGSR")], disabled.map(OsStr::new));
                assert_eq!(env[OsStr::new("AURORA_ODIN_GAME_LSFG")], None);
                assert_eq!(env[OsStr::new("ENABLE_GAMESCOPE_WSI")], None);
                assert_eq!(env[OsStr::new("DISABLE_GAMESCOPE_WSI")], Some(OsStr::new("1")));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn standalone_game_preserves_command_overrides_and_scope_gate() {
        use std::ffi::OsStr;
        for explicit in [None, Some(""), Some("custom")] {
            let mut game = Command::new("game");
            if let Some(value) = explicit {
                game.env("DISABLE_LSFG_SGSR", value);
            } else {
                game.env_remove("DISABLE_LSFG_SGSR");
            }
            assert!(!odin_scope_apply_env(&mut game, None, None, None, None, Some(OsStr::new("set:1"))));
            let env: std::collections::BTreeMap<_, _> = game.get_envs().collect();
            assert_eq!(env[OsStr::new("DISABLE_LSFG_SGSR")], explicit.map(OsStr::new));
            assert_eq!(env[OsStr::new("AURORA_ODIN_GAME_LSFG")], None);
        }
        for (display, active) in [(None, false), (Some(""), false), (Some("wayland-0"), true)] {
            let mut game = Command::new("game");
            assert_eq!(odin_scope_apply_env(&mut game, Some(OsStr::new("1")),
                display.map(OsStr::new), None, None, None), active);
            assert!(game.get_envs().any(|(key, val)| key == "DISABLE_LSFG_SGSR" && val == Some(OsStr::new("1"))));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn odin_scope_graphics_restores_game_policy_even_with_a_wrapper() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        for (inherited, explicit, expected) in [
            ("unset", None, Some("1")),
            ("set:1", None, Some("1")),
            ("set:", None, Some("")),
            ("unset", Some("1"), Some("1")),
            ("set:0", Some("custom"), Some("custom")),
        ] {
            let mut game = Command::new("/bin/true");
            if let Some(value) = explicit {
                game.env("DISABLE_LSFG_SGSR", value);
            }
            odin_scope_graphics(&mut game, Some(OsStr::new(inherited)));
            let launch = odin_scoped_command(game, Some(42), 7);
            let env: std::collections::HashMap<_, _> = launch.get_envs().collect();
            assert_eq!(env[OsStr::new("DISABLE_LSFG_SGSR")], expected.map(OsStr::new));
            assert_eq!(env[OsStr::new("AURORA_ODIN_GAME_LSFG")], None);
        }
        let mut game = Command::new("/bin/true");
        odin_scope_graphics(&mut game, None);
        assert!(game.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v == Some(OsStr::new("1"))));
        let mut game = Command::new("/bin/true");
        odin_scope_graphics(&mut game, Some(OsStr::from_bytes(b"set:\xff")));
        assert!(game.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v == Some(OsStr::from_bytes(b"\xff"))));
        let mut game = Command::new("/bin/true");
        game.env_remove("DISABLE_LSFG_SGSR");
        odin_scope_graphics(&mut game, Some(OsStr::new("set:1")));
        assert!(game.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v.is_none()));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn odin_scope_preserves_arguments_environment_and_shortcut_identity() {
        use std::ffi::OsStr;
        let mut game = Command::new("/bin/true");
        game.args(["--", "$HOME", "中文 名称"]).current_dir("/tmp")
            .env("SteamAppId", "0").env("SteamGameId", "example").env_remove("AURORA_ODIN_SESSION");
        let launch = odin_scoped_command(game, Some(3_000_000_123), 42);
        assert_eq!(launch.get_program(), "/usr/bin/systemd-run");
        assert_eq!(launch.get_current_dir(), Some(Path::new("/tmp")));
        let args: Vec<_> = launch.get_args().collect();
        assert!(args.contains(&OsStr::new("--unit=app-aurora-game3000000123-42.scope")));
        assert!(args.contains(&OsStr::new("--slice=app.slice")));
        assert!(args.contains(&OsStr::new("--expand-environment=no")));
        assert!(args.contains(&OsStr::new("--collect")));
        assert_eq!(args[args.len() - 5..], ["--", "/bin/true", "--", "$HOME", "中文 名称"]);
        let env: std::collections::HashMap<_, _> = launch.get_envs().collect();
        assert_eq!(env[OsStr::new("SteamAppId")], Some(OsStr::new("0")));
        assert_eq!(env[OsStr::new("SteamGameId")], Some(OsStr::new("example")));
        assert_eq!(env[OsStr::new("AURORA_ODIN_SESSION")], None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn w126_lepton_alias_validates_same_user_unlinked_socket_and_path() {
        use std::ffi::OsStr;
        use std::os::unix::{fs::{PermissionsExt, symlink}, net::UnixListener};
        let tmp = tempfile::Builder::new().prefix("w126-lepton-").tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Synthetic listener only, never a real compositor or a test probe
        // running in a user session.
        let _listener = UnixListener::bind(root.join("wayland-1")).unwrap();
        let uid = unsafe { libc::geteuid() };
        let valid = |name: &str| valid_lepton_wayland_socket(root.as_os_str(), OsStr::new(name), uid);
        assert!(valid("wayland-1"));
        std::fs::write(root.join("wayland-regular"), b"fixture").unwrap();
        symlink("wayland-1", root.join("wayland-link")).unwrap();
        for name in ["", ".", "..", "../wayland-1", "./wayland-1", "wayland-1/", "missing", "wayland-regular", "wayland-link", "wayland-
1"] {
            assert!(!valid(name), "{name:?}");
        }
        assert!(!valid_lepton_wayland_socket(root.as_os_str(), root.join("wayland-1").as_os_str(), uid));
        assert!(!valid_lepton_wayland_socket(root.as_os_str(), OsStr::new("wayland-1"), uid.wrapping_add(1)));
        let alias = root.join("runtime-link");
        symlink(&root, &alias).unwrap();
        assert!(!valid_lepton_wayland_socket(alias.as_os_str(), OsStr::new("wayland-1"), uid));
        assert!(!valid_lepton_wayland_socket(OsStr::new("relative-runtime"), OsStr::new("wayland-1"), uid));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!valid("wayland-1"));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn w126_lepton_alias_after_scope_preserves_wsi_explicit_env_and_other_launches() {
        use std::ffi::{OsStr, OsString};
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let tmp = tempfile::Builder::new().prefix("w126-lepton-").tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _listener = UnixListener::bind(root.join("wayland-1")).unwrap();
        let inherited = |key: &str| match key {
            "AURORA_ODIN_SESSION" => Some(OsString::from("1")),
            "WAYLAND_DISPLAY" => Some(OsString::from("wayland-1")),
            "XDG_RUNTIME_DIR" => Some(root.as_os_str().to_owned()),
            _ => None,
        };
        let mut child = Command::new("/bin/true");
        child.args(["--android", "waitforexitandrun", "game.apk"]);
        assert!(odin_scope_apply_env(&mut child, Some(OsStr::new("1")), Some(OsStr::new("wayland-1")), None, None, None));
        let mut scoped = odin_scoped_command(child, Some(42), 7);
        let before: Vec<_> = scoped.get_args().map(OsStr::to_owned).collect();
        assert_eq!(scoped.get_program(), "/usr/bin/systemd-run");
        apply_lepton_wayland_alias(&mut scoped, true, &[], &inherited);
        let env: std::collections::BTreeMap<_, _> = scoped.get_envs().collect();
        assert_eq!(env[OsStr::new("GAMESCOPE_WAYLAND_DISPLAY")], Some(OsStr::new("wayland-1")));
        assert_eq!(env[OsStr::new("ENABLE_GAMESCOPE_WSI")], None);
        assert_eq!(env[OsStr::new("DISABLE_GAMESCOPE_WSI")], Some(OsStr::new("1")));
        assert_eq!(env[OsStr::new("AURORA_ODIN_SESSION")], None);
        assert_eq!(scoped.get_args().map(OsStr::to_owned).collect::<Vec<_>>(), before);

        let marker = |cmd: &Command| cmd.get_envs().find(|(k, _)| *k == "GAMESCOPE_WAYLAND_DISPLAY")
            .map(|(_, v)| v.map(OsStr::to_owned));
        let mut other = Command::new("game");
        apply_lepton_wayland_alias(&mut other, false, &[], &inherited);
        assert!(marker(&other).is_none());
        apply_lepton_wayland_alias(&mut other, true, &[], |key| {
            if key == "AURORA_ODIN_SESSION" { None } else { inherited(key) }
        });
        assert!(marker(&other).is_none());
        // A real or explicit inherited Gamescope marker (including empty)
        // must not be overwritten by the compatibility alias.
        for value in ["gamescope-0", ""] {
            let mut game = Command::new("game");
            apply_lepton_wayland_alias(&mut game, true, &[], |key| {
                if key == "GAMESCOPE_WAYLAND_DISPLAY" { Some(value.into()) } else { inherited(key) }
            });
            assert!(marker(&game).is_none());
        }
        for value in [Some("explicit"), Some(""), None] {
            let mut game = Command::new("game");
            match value {
                Some(value) => { game.env("GAMESCOPE_WAYLAND_DISPLAY", value); }
                None => { game.env_remove("GAMESCOPE_WAYLAND_DISPLAY"); }
            }
            apply_lepton_wayland_alias(&mut game, true, &[], &inherited);
            assert_eq!(marker(&game), Some(value.map(OsString::from)));
        }
        for wrapper in [
            vec!["env".into(), "GAMESCOPE_WAYLAND_DISPLAY=explicit".into()],
            vec!["env".into(), "-u".into(), "WAYLAND_DISPLAY".into()],
            vec!["env".into(), "-i".into()],
        ] {
            let mut game = Command::new("game");
            apply_lepton_wayland_alias(&mut game, true, &wrapper, &inherited);
            assert!(marker(&game).is_none());
        }
        let mut game = Command::new("game");
        game.env("WAYLAND_DISPLAY", "missing");
        apply_lepton_wayland_alias(&mut game, true, &[], &inherited);
        assert!(marker(&game).is_none());
        game.env_remove("WAYLAND_DISPLAY");
        apply_lepton_wayland_alias(&mut game, true, &[], &inherited);
        assert!(marker(&game).is_none());
        let mut game = Command::new("game");
        game.env("WAYLAND_DISPLAY", "wayland-1").env("XDG_RUNTIME_DIR", &root);
        apply_lepton_wayland_alias(&mut game, true, &[], |key| {
            if key == "AURORA_ODIN_SESSION" { Some("1".into()) } else { None }
        });
        assert_eq!(marker(&game), Some(Some("wayland-1".into())));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn odin_scope_never_invents_an_id_or_hides_a_missing_binary() {
        for id in [Some(0), None] {
            assert_eq!(odin_scoped_command(Command::new("/bin/true"), id, 1).get_program(), "/bin/true");
        }
        let p = "/missing-aurora-odin-scope-test/program";
        assert_eq!(odin_scoped_command(Command::new(p), Some(123), 1).get_program(), p);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn launch_host_policy_missing_launch_plan_is_a_local_error() {
        let dir = tempfile::tempdir().unwrap();
        let app = OwnedApp { app_id: 4_000_000_224, name: "Missing".into(), ..Default::default() };
        let mode = mode_with_host(&app, dir.path(), 2, false);
        assert!(matches!(mode, LaunchMode::NoSteam { reason } if reason.contains("no launch option")));
    }

    #[test]
    fn launch_host_policy_matches_the_target_architecture() {
        let dir = std::env::temp_dir().join(format!("aurora-headless-default-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (executable, os) = if cfg!(windows) { ("game.exe", "windows") } else { ("game", "linux") };
        std::fs::write(dir.join(executable), b"").unwrap();
        let mut app = OwnedApp {
            app_id: 4_000_000_221,
            launch: vec![model::LaunchOption {
                executable: executable.into(),
                os_list: os.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let regular = mode_with_host(&app, &dir, 2, true);
        app.categories.push(CATEGORY_VAC);
        let protected = mode_with_host(&app, &dir, 2, true);
        let fallback = mode_with_host(&app, &dir, 2, false);
        std::fs::remove_dir_all(dir).unwrap();
        if STANDALONE_ARM {
            assert!(steamclient_dll(false).is_none());
            assert!(steamclient_dll(true).is_none());
            assert!(steamhost_bin().is_none());
            assert!(!headless_host_available());
            assert!(matches!(regular, LaunchMode::NoSteam { .. }));
            assert_eq!(protected, fallback);
        } else {
            assert_eq!(regular, LaunchMode::HeadlessHost { steam_drm: false });
            assert_eq!(protected, LaunchMode::HeadlessHost { steam_drm: false });
        }
        assert_eq!(fallback, LaunchMode::OfficialSteam { anti_cheat: "Valve Anti-Cheat".into() });
    }

    #[test]
    fn anti_cheat_acknowledgement_is_per_game() {
        let dir = std::env::temp_dir().join(format!("aurora-anti-cheat-warning-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = OwnedApp { app_id: 4_000_000_222, ..Default::default() };
        let host = LaunchMode::HeadlessHost { steam_drm: false };
        assert!(!needs_anti_cheat_warning(&app, &dir, &host));

        app.categories.push(CATEGORY_VAC);
        let steam = LaunchMode::OfficialSteam { anti_cheat: "Valve Anti-Cheat".into() };
        assert!(!needs_anti_cheat_warning(&app, &dir, &steam));
        assert!(needs_anti_cheat_warning(&app, &dir, &host));
        assert!(needs_anti_cheat_warning(&app, &dir, &host));
        acknowledge_anti_cheat(app.app_id);
        assert!(!needs_anti_cheat_warning(&app, &dir, &host));

        app.app_id += 1;
        assert!(needs_anti_cheat_warning(&app, &dir, &host));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A minimal PE file with the given section names.
    fn pe_with_sections(names: &[&str]) -> Vec<u8> {
        let mut f = vec![0u8; 64];
        f[..2].copy_from_slice(b"MZ");
        f[60..64].copy_from_slice(&64u32.to_le_bytes());
        f.extend_from_slice(b"PE\0\0");
        let mut coff = [0u8; 20];
        coff[..2].copy_from_slice(&0x8664u16.to_le_bytes());
        coff[2..4].copy_from_slice(&(names.len() as u16).to_le_bytes());
        coff[16..18].copy_from_slice(&240u16.to_le_bytes());
        f.extend_from_slice(&coff);
        f.extend(std::iter::repeat_n(0u8, 240));
        for n in names {
            let mut s = [0u8; 40];
            s[..n.len()].copy_from_slice(n.as_bytes());
            f.extend_from_slice(&s);
        }
        f
    }

    #[test]
    fn finds_steam_drm_section() {
        let dir = std::env::temp_dir().join(format!("sir-drm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (wrapped, plain) = (dir.join("wrapped.exe"), dir.join("plain.exe"));
        std::fs::write(&wrapped, pe_with_sections(&[".text", ".rdata", ".bind"])).unwrap();
        std::fs::write(&plain, pe_with_sections(&[".text", ".rdata", ".binder"])).unwrap();
        assert!(has_steam_drm(&wrapped));
        assert!(!has_steam_drm(&plain));
        assert!(!has_steam_drm(&dir.join("missing.exe")));
        assert_eq!(pe_is_64bit(&wrapped), Some(true));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_steam_html_surface_across_chunk_boundary_and_sets_ld_preload() {
        let dir = std::env::temp_dir().join(format!("aurora-html-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let needle = b"STEAMHTMLSURFACE_INTERFACE_VERSION_005";

        let boundary = dir.join("boundary.exe");
        let mut data = vec![b'x'; 64 * 1024 - 10];
        data.extend_from_slice(needle);
        data.extend_from_slice(b"\0trailing");
        std::fs::write(&boundary, &data).unwrap();

        let plain = dir.join("plain.exe");
        std::fs::write(&plain, b"ordinary game binary").unwrap();

        assert!(uses_steam_html_surface(&boundary));
        assert!(!uses_steam_html_surface(&plain));
        assert!(!uses_steam_html_surface(&dir.join("missing.exe")));

        let lib = dir.join("libaurora_htmlsurface.so");
        std::fs::write(&lib, b"").unwrap();
        let mut cmd = Command::new("/bin/true");
        cmd.env("LD_PRELOAD", "/existing/lib.so");
        apply_html_shim_env_with(&mut cmd, &lib);
        let envs: std::collections::HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        let canon = std::fs::canonicalize(&lib).unwrap();
        assert_eq!(envs.get("LD_PRELOAD").map(String::as_str), Some(format!("/existing/lib.so:{}", canon.display()).as_str()));
        assert!(envs.get("PRESSURE_VESSEL_FILESYSTEMS_RO").is_some_and(|v| v.contains(&canon.parent().unwrap().to_string_lossy().to_string())));

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Exercise Play's route with a real or virtual pad, Steam closed, and
    /// steam.exe, the engine and steamhost available in the test environment.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires Windows controller and Steam install fixtures"]
    fn windows_drm_controller_launch() {
        let connected: bool = std::env::var("AURORA_TEST_CONNECTED_PAD").unwrap().parse().unwrap();
        let dir = std::env::temp_dir().join(format!("aurora-controller-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("game.exe"), pe_with_sections(&[".text", ".bind"])).unwrap();
        let app = OwnedApp {
            app_id: 1234567,
            launch: vec![model::LaunchOption { executable: "game.exe".into(), os_list: "windows".into(), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(mode(&app, &dir), LaunchMode::HeadlessHost { steam_drm: true });
        assert_eq!(mode_for_launch(&app, &dir, 1), LaunchMode::HeadlessHost { steam_drm: true });
        assert_eq!(mode_for_launch(&app, &dir, 2), LaunchMode::HeadlessHost { steam_drm: true });
        crate::pads::set_app_controller(app.app_id, 1);
        assert_eq!(mode(&app, &dir), LaunchMode::HeadlessHost { steam_drm: true });
        assert_eq!(mode_for_launch(&app, &dir, 2), LaunchMode::HeadlessHost { steam_drm: true });
        crate::pads::set_app_controller(app.app_id, 0);
        let _ = connected;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn waits_for_game_outside_launcher_job() {
        // Simulate a game started before the launcher was assigned to its job.
        let dir = std::env::temp_dir().join(format!("aurora-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let game_exe = dir.join("game.exe");
        let shell = std::env::var_os("ComSpec").unwrap();
        std::fs::copy(&shell, &game_exe).unwrap();
        let mut game = Command::new(game_exe)
            .args(["/d", "/q"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn().unwrap();
        let launcher = Command::new(shell).args(["/d", "/c", "exit"]).spawn().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let install_dir = dir.clone();
        std::thread::spawn(move || tx.send(wait_in_dir(1, &install_dir, launcher)).ok());
        let while_running = rx.recv_timeout(Duration::from_secs(7));
        drop(game.stdin.take());
        game.wait().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(while_running, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        assert_eq!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn steam_request_waiters_collect_only_their_own_children() {
        // No client, account, or system-wide wait. A nonzero exit is
        // distinct from failure to spawn. The unrelated child's status
        // must remain available to its original owner.
        let mut other = Command::new("/bin/false").spawn().unwrap();
        let requests = ["/bin/true", "/bin/false", "/bin/true"]
            .map(|path| spawn_steam_waiter(Command::new(path)).unwrap());
        assert_eq!(requests.map(|worker| worker.join().unwrap().unwrap().success()), [true, false, true]);
        assert!(!other.wait().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn steam_request_acknowledges_spawn_before_the_client_exits() {
        // The child cannot finish until we close its input. Always release
        // it, even if a regression made acknowledgment wait for exit.
        let (input, gate) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut cmd = Command::new("/bin/cat");
        cmd.stdin(std::os::fd::OwnedFd::from(input)).stdout(std::process::Stdio::null());
        let (send, recv) = std::sync::mpsc::channel();
        let caller = std::thread::spawn(move || {
            let _ = send.send(spawn_steam_waiter(cmd));
        });
        let request = recv.recv_timeout(Duration::from_secs(5));
        drop(gate);
        caller.join().unwrap();
        let worker = request.unwrap().unwrap();
        assert!(worker.join().unwrap().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn steam_request_reports_spawn_failure_to_the_caller() {
        let err = send_steam_request(Command::new("/dev/null")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    /// A launcher that starts the game in the background and exits.
    #[cfg(not(windows))]
    #[test]
    fn waits_for_what_a_launcher_started() {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 2 & exit 0"]).process_group(0);
        let mut child = c.spawn().unwrap();
        let t = Instant::now();
        super::wait_all(&mut child);
        assert!(t.elapsed() >= Duration::from_millis(1500), "returned after {:?}", t.elapsed());
        assert!(!super::group_alive(child.id()));
    }

    /// The real hand-off: Cities: Skylines' dowser leaves its group empty for
    /// a moment before the Paradox Launcher shows up in it. Needs the game
    /// (`AURORA_TEST_DOWSER=<game folder>`) and a display; kills the launcher.
    #[cfg(not(windows))]
    #[test]
    #[ignore]
    fn waits_through_a_launcher_hand_off() {
        use std::os::unix::process::CommandExt;
        let Ok(game) = std::env::var("AURORA_TEST_DOWSER") else { return };
        let mut c = Command::new(std::path::Path::new(&game).join("dowser"));
        c.current_dir(&game).process_group(0);
        let mut child = c.spawn().unwrap();
        let group = child.id();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            super::wait_all(&mut child);
            let _ = tx.send(());
        });
        // Still "running" well after dowser exits: the launcher is up.
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_err(), "treated the game as closed during the hand-off");
        assert!(super::group_alive(group));
        let _ = Command::new("kill").args(["-KILL", &format!("-{group}")]).status();
        assert!(rx.recv_timeout(Duration::from_secs(15)).is_ok(), "didn't notice the launcher closing");
    }

    #[cfg(not(windows))]
    #[test]
    fn host_pid_file_is_put_back() {
        let dir = std::env::temp_dir().join(format!("sir-pid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(".steam").join("steam.pid");
        // No file before: written, then removed.
        let f = super::HostPidFile::write(path.clone(), 4242).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "4242\n");
        drop(f);
        assert!(!path.exists());
        // A stale pid before: it comes back.
        std::fs::write(&path, "629628").unwrap();
        drop(super::HostPidFile::write(path.clone(), 4242).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "629628");
        // Steam wrote its own meanwhile: left alone.
        let f = super::HostPidFile::write(path.clone(), 4242).unwrap();
        std::fs::write(&path, "777\n").unwrap();
        drop(f);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "777\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn w33_shortcut_validates_cwd_quotes_and_chinese_before_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("中文 工作");
        std::fs::create_dir(&dir).unwrap();
        let exe = tmp.path().join("游戏.exe");
        assert_eq!(shortcut_working_dir(&exe, r#""中文 工作""#).unwrap(), dir);
        assert_eq!(shortcut_working_dir(&exe, "").unwrap(), tmp.path());
        assert!(windows_shortcut_tool_pin(Some(NATIVE)).unwrap_err().contains("选择"));
        assert_eq!(windows_shortcut_tool_pin(Some(DEFAULT_PROTON)), Ok(None));
        assert_eq!(windows_shortcut_tool_pin(Some("已移除的工具")), Ok(Some("已移除的工具")));
        let missing = shortcut_working_dir(&exe, "已移动").unwrap_err();
        assert!(missing.contains("工作目录"));
        let bad_path = shortcut_working_dir(&exe, "\"不完整").unwrap_err();
        assert!(bad_path.contains("引号"));
        let args = r#"--名字 "红 伞" '' '他说"好"' "C:\中文 目录\""#;
        assert!(validate_shortcut_args(args).is_ok());
        assert_eq!(UserOptions::parse(args).args, ["--名字", "红 伞", "", "他说\"好\"", "C:\\中文 目录\\"]);
        assert_eq!(UserOptions::parse(args).args_line(), r#"--名字 "红 伞" "" "他说\"好\"" "C:\中文 目录\\""#);
        assert!(validate_shortcut_args("--名字 \"红 伞").unwrap_err().contains("引号未闭合"));
        assert!(validate_shortcut_args("甲\0乙").is_err());
    }

    #[test]
    fn w33_shortcut_errors_at_public_entry_before_starting_a_process() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("测试程序.exe");
        std::fs::write(&exe, []).unwrap();
        let exe = exe.to_str().unwrap();
        let bad_cwd = spawn_non_steam(exe, "", None, "已删除").unwrap_err();
        assert!(bad_cwd.contains("工作目录"));
        let bad_args = spawn_non_steam(exe, "--名字 \"未闭合", None, "").unwrap_err();
        assert!(bad_args.contains("引号未闭合"));
    }

    #[test]
    fn splits_quoted_args() {
        assert_eq!(split_args(r#"-a "b c" d"#), vec!["-a", "b c", "d"]);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_appinfo_keeps_empty_positions_before_user_args() {
        for (os, executable) in [("linux", "Game"), ("windows", "Game.exe")] {
            let option = model::LaunchOption {
                executable: executable.into(),
                os_list: os.into(),
                arguments: r#"  ""  "two words" "" a""b "C:\A B" ""  "#.into(),
                ..Default::default()
            };
            let mut argv = split_args(&option.arguments);
            argv.extend(UserOptions::parse(r#"%command% -lang "zh CN""#).args);
            assert_eq!(argv, ["", "two words", "", "ab", r"C:\A B", "", "-lang", "zh CN"]);
        }
        assert_eq!(split_args("\"\""), [""]);
        assert!(split_args("   ").is_empty());
        assert!(split_args("\"").is_empty());
    }

    fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn launch_options_like_steam() {
        // No %command%: all game arguments, as before.
        assert_eq!(UserOptions::parse("-novid -fullscreen"), UserOptions { args: words(&["-novid", "-fullscreen"]), ..Default::default() });
        assert_eq!(UserOptions::parse(""), UserOptions::default());
        let o = UserOptions::parse(r#"MANGOHUD=1 WINEDLLOVERRIDES="dinput8=n,b" gamemoderun mangohud %command% -dx11 'a b'"#);
        assert_eq!(o.env, vec![("MANGOHUD".into(), "1".into()), ("WINEDLLOVERRIDES".into(), "dinput8=n,b".into())]);
        assert_eq!(o.wrapper, words(&["gamemoderun", "mangohud"]));
        assert_eq!(o.args, words(&["-dx11", "a b"]));
        // Variables only after a wrapper belong to the wrapper (`env A=1`).
        let o = UserOptions::parse("env A=1 %command%");
        assert!(o.env.is_empty());
        assert_eq!(o.wrapper, words(&["env", "A=1"]));
        let o = UserOptions::parse("PROTON_LOG=1 %command%");
        assert_eq!((o.env.len(), o.wrapper.len(), o.args.len()), (1, 0, 0));
        assert_eq!(shell_words(r#"a "" b"#), words(&["a", "", "b"]));
        assert_eq!(UserOptions::parse(r#"%command% "x y" -z"#).args_line(), r#""x y" -z"#);
        // Uppercase %COMMAND% (common in Proton/modding guides) works identically.
        let upper = UserOptions::parse(r#"WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" %COMMAND% -novid"#);
        assert_eq!(upper.env, vec![("WINEDLLOVERRIDES".into(), "dinput8=n,b;dbghelp=n,b".into())]);
        assert!(upper.wrapper.is_empty());
        assert_eq!(upper.args, words(&["-novid"]));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn shortcut_prefix_choice_only_for_populated_old_windows_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let steam = tmp.path().join("steam");
        let data = tmp.path().join("data");
        let exe = tmp.path().join("游戏 A/game.exe");
        let other = tmp.path().join("游戏 B/game.exe");
        let native = tmp.path().join("花生");
        for path in [&exe, &other, &native] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"placeholder").unwrap();
        }
        let ask = |path: &Path, id| linux::previous_shortcut_prefix(path, &steam, &data, id);
        let old = steam.join("steamapps/compatdata/42/pfx");
        let legacy = linux::resolve_non_steam_compat(&exe, &steam, &data, None).1.join("pfx");
        let new = data.join("compatdata/shortcuts/42/pfx");
        assert!(!ask(&exe, 42));
        assert!(!new.exists());
        std::fs::create_dir_all(old.join("drive_c")).unwrap();
        std::fs::write(old.join("system.reg"), b"").unwrap();
        assert!(!ask(&exe, 42));
        std::fs::write(old.join("system.reg"), b"x").unwrap();
        assert!(ask(&exe, 42));
        assert!(!ask(&exe, 43));
        assert!(!ask(&native, 42));
        std::fs::create_dir_all(legacy.join("drive_c")).unwrap();
        std::fs::write(legacy.join("user.reg"), b"x").unwrap();
        assert!(ask(&exe, 43));
        assert!(!ask(&other, 43));
        assert!(!ask(&exe, 0));
        std::fs::create_dir_all(new.join("drive_c")).unwrap();
        assert!(ask(&exe, 42));
        std::fs::write(new.join("system.reg"), b"x").unwrap();
        assert!(!ask(&exe, 42));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn arm_shortcut_prefixes_are_local_and_separate() {
        let exe = Path::new("/sd/花生 2/game.exe");
        let steam = Path::new("/fixture/steam");
        let aurora = Path::new("/fixture/aurora");
        let choose = |id| linux::resolve_non_steam_compat(exe, steam, aurora, id);
        assert_eq!(choose(None), choose(Some(0)));
        assert!(choose(None).1.starts_with(aurora));
        assert_eq!(choose(Some(42)), (42, aurora.join("compatdata/shortcuts/42")));
        assert_ne!(choose(Some(42)).1, choose(Some(43)).1);
    }

    #[cfg(all(not(windows), not(all(target_os = "linux", target_arch = "aarch64"))))]
    #[test]
    fn non_steam_compat_prefers_steam_prefix() {
        let base = std::env::temp_dir().join(format!("sir-nonsteam-compat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let steam = base.join("steam");
        let aurora = base.join("aurora");
        let exe = Path::new("/games/KH2FM.exe");
        let sid = 3_000_000_123u32;

        // Freshly imported from Steam (neither prefix exists yet): uses Steam's prefix.
        let (id, path) = linux::resolve_non_steam_compat(exe, &steam, &aurora, Some(sid));
        assert_eq!(id, sid);
        assert_eq!(path, steam.join("steamapps/compatdata").join(sid.to_string()));

        // Existing Aurora prefix with no Steam prefix: preserves Aurora's prefix.
        let (fnv_id, fnv_path) = linux::resolve_non_steam_compat(exe, &steam, &aurora, None);
        std::fs::create_dir_all(&fnv_path).unwrap();
        let (id2, path2) = linux::resolve_non_steam_compat(exe, &steam, &aurora, Some(sid));
        assert_eq!(id2, fnv_id);
        assert_eq!(path2, fnv_path);

        // Once Steam's prefix exists on disk, Steam's prefix wins.
        let steam_pfx = steam.join("steamapps/compatdata").join(sid.to_string());
        std::fs::create_dir_all(&steam_pfx).unwrap();
        let (id3, path3) = linux::resolve_non_steam_compat(exe, &steam, &aurora, Some(sid));
        assert_eq!(id3, sid);
        assert_eq!(path3, steam_pfx);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wrapper_goes_in_front() {
        let mut game = Command::new("/games/proton");
        game.args(["waitforexitandrun", "game.exe"]).current_dir("/games").env("SteamAppId", "1").env("MANGOHUD", "0");
        let w = UserOptions::parse("MANGOHUD=1 mangohud --dlsym %command% -x").wrap({
            let mut c = game;
            c.arg("-x");
            c
        });
        assert_eq!(w.get_program(), "mangohud");
        assert_eq!(w.get_args().collect::<Vec<_>>(), ["--dlsym", "/games/proton", "waitforexitandrun", "game.exe", "-x"]);
        assert_eq!(w.get_current_dir(), Some(Path::new("/games")));
        let envs: Vec<_> = w.get_envs().collect();
        assert!(envs.contains(&("MANGOHUD".as_ref(), Some("1".as_ref()))));
        assert!(envs.contains(&("SteamAppId".as_ref(), Some("1".as_ref()))));
    }

    /// A real launch: variables and wrapper reach the game, arguments follow it.
    #[cfg(unix)]
    #[test]
    fn non_steam_game_runs_through_the_wrapper() {
        let dir = std::env::temp_dir().join(format!("sir-wrap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let game = dir.join("game.sh");
        let out = dir.join("out");
        std::fs::write(&game, format!("#!/bin/sh\necho \"$AURORA_T $WRAPPED $*\" > '{}'\n", out.display())).unwrap();
        let wrapper = dir.join("wrap.sh");
        std::fs::write(&wrapper, "#!/bin/sh\nWRAPPED=yes exec \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opts = format!("AURORA_T=on '{}' %command% -a \"b c\"", wrapper.display());
        let mut child = spawn_non_steam(&game.to_string_lossy(), &opts, None, "").unwrap().unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "on yes -a b c");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_steam_shortcut_preserves_working_directory_and_ids_through_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("game data");
        std::fs::create_dir(&cwd).unwrap();
        let game = dir.path().join("shared launcher.sh");
        std::fs::write(&game, r#"#!/bin/sh
printf '%s\n' "$STEAM_COMPAT_APP_ID" "$SteamAppId" "$SteamGameId" "$SteamOverlayGameId" "$1" > ./observed
"#).unwrap();
        let app_id = 0xf123_4567;
        for (overrides, expected) in [("", "0"), ("SteamAppId=42 ", "42")] {
            let opts = format!("{overrides}/bin/sh %command% 'slot two'");
            let start = format!("\"{}\"", cwd.display());
            let mut child = spawn_non_steam(&game.to_string_lossy(), &opts, Some(app_id), &start).unwrap().unwrap();
            assert!(child.wait().unwrap().success());
            let game_id = 0xf123_4567_0200_0000u64;
            let output = std::fs::read_to_string(cwd.join("observed")).unwrap();
            assert_eq!(output, format!("{app_id}\n{expected}\n{game_id}\n{game_id}\nslot two\n"));
        }
    }

    fn app(categories: Vec<u32>, exe: &str) -> OwnedApp {
        OwnedApp {
            app_id: 1,
            name: "Test".into(),
            categories,
            launch: vec![model::LaunchOption { executable: exe.into(), os_list: "windows".into(), ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn detects_anti_cheat() {
        let dir = std::env::temp_dir().join(format!("sir-ac-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        // VAC comes from the store category.
        assert_eq!(anti_cheat(&app(vec![8], "game.exe"), &dir).as_deref(), Some("Valve Anti-Cheat"));
        // Clean folder: none.
        assert_eq!(anti_cheat(&app(vec![2, 22], "game.exe"), &dir), None);
        // Launch option through EAC's bootstrapper.
        assert_eq!(anti_cheat(&app(vec![], "start_protected_game.exe"), &dir).as_deref(), Some("Easy Anti-Cheat"));
        // A BattlEye folder a level down.
        std::fs::create_dir_all(dir.join("bin").join("BattlEye")).unwrap();
        assert_eq!(anti_cheat(&app(vec![], "game.exe"), &dir).as_deref(), Some("BattlEye"));
        // Unreadable folder: treated as anti-cheat.
        assert!(anti_cheat(&app(vec![], "game.exe"), &dir.join("missing")).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const USERS: &str = "\"users\"\r\n{\r\n\t\"76561198000000001\"\r\n\t{\r\n\t\t\"AccountName\"\t\t\"a\"\r\n\t\t\"AutoLogin\"\t\t\"1\"\r\n\t}\r\n\t\"76561198000000002\"\r\n\t{\r\n\t\t\"AccountName\"\t\t\"b\"\r\n\t\t\"AutoLogin\"\t\t\"0\"\r\n\t}\r\n}\r\n";
    const CONFIG: &str = "\"InstallConfigStore\"\n{\n\t\"AlwaysShowUserChooser\"\t\t\"1\"\n\t\"Other\"\t\t\"1\"\n}\n";

    #[test]
    fn auto_login_edits() {
        let (users, config, changes) = plan_auto_login(USERS, CONFIG, 76561198000000002, false);
        let kv = vdf::parse(&users).unwrap();
        let u = kv.obj("users").unwrap();
        assert_eq!(u.obj("76561198000000001").unwrap().str("AutoLogin"), Some("0"));
        assert_eq!(u.obj("76561198000000002").unwrap().str("AutoLogin"), Some("1"));
        assert!(users.contains("\r\n"), "line endings kept");
        assert!(config.contains("\"AlwaysShowUserChooser\"\t\t\"0\""));
        assert!(config.contains("\"Other\"\t\t\"1\""));
        assert_eq!(changes.auto_login.len(), 2);
        assert_eq!(changes.chooser, Some(("1".into(), "0".into())));
    }

    #[test]
    fn auto_login_restores_exactly() {
        let (users, config, changes) = plan_auto_login(USERS, CONFIG, 76561198000000002, false);
        // The changes survive a trip through the file on disk.
        let changes: LoginChanges = serde_json::from_str(&serde_json::to_string(&changes).unwrap()).unwrap();
        let (u, c) = undo_auto_login(&users, &config, &changes);
        assert_eq!(u, USERS);
        assert_eq!(c, CONFIG);
        // Values the player changed meanwhile stay as they are.
        let mine = config.replace("\"AlwaysShowUserChooser\"\t\t\"0\"", "\"AlwaysShowUserChooser\"\t\t\"2\"");
        let (_, c) = undo_auto_login(&users, &mine, &changes);
        assert!(c.contains("\"AlwaysShowUserChooser\"\t\t\"2\""));
        // A second sign-in before the undo keeps the very first values.
        let (users2, config2, again) = plan_auto_login(&users, &config, 76561198000000001, false);
        let merged = merge_changes(Some(changes), again);
        let (u, c) = undo_auto_login(&users2, &config2, &merged);
        assert_eq!(u, USERS);
        assert_eq!(c, CONFIG);
        // Nothing to do when everything already matches.
        let (_, _, none) = plan_auto_login(&users, &config, 76561198000000002, false);
        assert!(none.is_empty());
    }

    #[test]
    fn offline_mode_edits_and_restores() {
        let users = USERS.replace("\"AutoLogin\"\t\t\"0\"", "\"AutoLogin\"\t\t\"0\"\r\n\t\t\"WantsOfflineMode\"\t\t\"0\"\r\n\t\t\"SkipOfflineModeWarning\"\t\t\"0\"");
        let (new_users, config, changes) = plan_auto_login(&users, CONFIG, 76561198000000002, true);
        let kv = vdf::parse(&new_users).unwrap();
        let b = kv.obj("users").unwrap().obj("76561198000000002").unwrap();
        assert_eq!(b.str("WantsOfflineMode"), Some("1"));
        assert_eq!(b.str("SkipOfflineModeWarning"), Some("1"));
        assert_eq!(changes.offline.len(), 2);
        let (u, _) = undo_auto_login(&new_users, &config, &changes);
        assert_eq!(u, users);
        // Online launches leave Steam's offline switches alone.
        let (_, _, online) = plan_auto_login(&users, CONFIG, 76561198000000002, false);
        assert!(online.offline.is_empty());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_untagged_images_and_x86_clients() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("steamapps/common/Test");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("game");
        let app = OwnedApp {
            app_id: 4_000_000_227,
            launch: vec![model::LaunchOption { executable: "game".into(), ..Default::default() }],
            ..Default::default()
        };
        let plan = |choice| linux::plan_at(&app, &dir, None, choice, None);
        for machine in [183u16, 62, 3] {
            let mut elf = [0u8; 64];
            elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            elf[4] = if machine == 3 { 1 } else { 2 };
            elf[18..20].copy_from_slice(&machine.to_le_bytes());
            std::fs::write(&exe, elf).unwrap();
            assert!(!plan(None).unwrap().uses_proton());
            assert_eq!(plan(Some(DEFAULT_PROTON.into())).err().unwrap(), odin_launch::CHOICE);
        }
        std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
        assert_eq!(plan(Some(DEFAULT_PROTON.into())).err().unwrap(), odin_launch::CHOICE);
        let mut pe = [0u8; 90];
        pe[..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&64u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        for (machine, bits) in [(0x014cu16, Some(false)), (0x8664, Some(true)), (0xaa64, None), (0, None)] {
            pe[68..70].copy_from_slice(&machine.to_le_bytes());
            std::fs::write(&exe, pe).unwrap();
            assert_eq!(pe_is_64bit(&exe), bits);
            assert_eq!(plan(None).err().unwrap(), odin_launch::ROOT);
            assert_eq!(plan(Some(NATIVE.into())).err().unwrap(), odin_launch::CHOICE);
        }
        std::fs::write(&exe, &pe[..70]).unwrap();
        assert_eq!(pe_is_64bit(&exe), None);
        assert!(!temp.path().join("steamapps/compatdata").exists());
    }

    #[test]
    fn reads_pe_bitness() {
        let dir = std::env::temp_dir().join(format!("sir-pe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let make_pe = |machine: u16, magic: u16| {
            let mut buf = vec![0u8; 0x100];
            buf[0..2].copy_from_slice(b"MZ");
            buf[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            buf[0x80..0x84].copy_from_slice(b"PE\0\0");
            buf[0x80 + 4..0x80 + 6].copy_from_slice(&machine.to_le_bytes());
            buf[0x80 + 24..0x80 + 26].copy_from_slice(&magic.to_le_bytes());
            buf
        };
        let pe64 = dir.join("game64.exe");
        let pe32 = dir.join("game32.exe");
        std::fs::write(&pe64, make_pe(0x8664, 0x20b)).unwrap();
        std::fs::write(&pe32, make_pe(0x014c, 0x10b)).unwrap();
        assert_eq!(pe_is_64bit(&pe64), Some(true));
        assert_eq!(pe_is_64bit(&pe32), Some(false));
        #[cfg(windows)]
        {
            let exe = std::env::current_exe().unwrap();
            assert_eq!(pe_is_64bit(&exe), Some(cfg!(target_pointer_width = "64")));
        }
        assert_eq!(pe_is_64bit(Path::new("Cargo.toml")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_connect_args_allowlist() {
        assert_eq!(safe_connect_args("").unwrap(), Vec::<String>::new());
        assert_eq!(safe_connect_args("   ").unwrap(), Vec::<String>::new());
        assert_eq!(safe_connect_args("+connect_lobby 109775241000000001").unwrap(), words(&["+connect_lobby", "109775241000000001"]));
        assert_eq!(safe_connect_args("+invite 30095787509687845").unwrap(), words(&["+invite", "30095787509687845"]));
        assert_eq!(safe_connect_args("+connect 192.168.1.10:27015").unwrap(), words(&["+connect", "192.168.1.10:27015"]));
        assert_eq!(safe_connect_args("+connect [2001:db8::1]:27015 +password s3cr3t_pw").unwrap(), words(&["+connect", "[2001:db8::1]:27015", "+password", "s3cr3t_pw"]));
        assert_eq!(safe_connect_args("+connect play.example-srv_1.com:27015").unwrap(), words(&["+connect", "play.example-srv_1.com:27015"]));

        for bad in [
            "LD_PRELOAD=/tmp/evil.so /bin/sh %command%",
            "%command%",
            "MANGOHUD=1",
            "--gpu-launcher=/bin/sh",
            "-mono-assembly-path=/tmp/evil",
            "+exec autoexec.cfg",
            "+connect -evil:27015",
            "+connect +evil:27015",
            "+connect 1.2.3.4:27015 --gpu-launcher=calc",
            "+connect 1.2.3.4:27015 +exec evil",
            "+connect 1.2.3.4:27015 %command%",
            "+connect 1.2.3.4:27015 +password",
            "+connect 1.2.3.4:27015 +password -flag",
            "+connect 1.2.3.4:27015 +password +exec",
            "+connect 1.2.3.4:27015 +password %command%",
            "+connect 1.2.3.4:27015 +password a\nb",
            "+connect 1.2.3.4:27015 +password a\"+exec",
            "+connect 1.2.3.4:27015 +password a;quit",
            "+connect 1.2.3.4:27015 +password pw extra",
            "+password secret",
            "+connect_lobby +123",
            "+connect_lobby -1",
            "+connect_lobby abc",
            "+connect_lobby 99999999999999999999999",
            "+invite +123",
            "+invite 30095787509687845 -launchsource2",
            "+connect\t1.2.3.4:27015",
        ] {
            assert!(safe_connect_args(bad).is_err(), "expected rejection for {bad:?}");
        }
    }

    const VELA_QA_SCALARS: &str = "VELA_NPUSR=1 VELA_NPUSR_MODEL=cunny VELA_NPUSR_RES=game VELA_NPUSR_SHARP=0 VELA_NPUSR_EDGEAA=2 VELA_NPUSR_IN_RES=720p";

    fn vela_cmd_env<'a>(cmd: &'a Command, name: &str) -> Option<Option<&'a std::ffi::OsStr>> {
        cmd.get_envs().find(|(key, _)| *key == name).map(|(_, value)| value)
    }

    #[test]
    fn vela_launch_imports_only_fixed_qadsh29_scalars_in_either_prefix_form() {
        for raw in [
            format!("ENABLE_GAMESCOPE_WSI=1 {VELA_QA_SCALARS} /usr/libexec/armada/armada-game-launch %command%"),
            format!("/usr/bin/env {VELA_QA_SCALARS} VELA_NPUSR_LIVE_FILE=/tmp/vela-live/npusr-553420.ini VELA_NPUSR_LOG_FILE=/tmp/vela-live/npusr-553420.log /usr/libexec/armada/armada-game-launch %command%"),
            r#"MANGOHUD=1 /bin/env -- VELA_NPUSR="1" VELA_NPUSR_MODEL='cunny' VELA_NPUSR_RES=game VELA_NPUSR_SHARP=0 VELA_NPUSR_EDGEAA=2 VELA_NPUSR_IN_RES=720p %COMMAND% -windowed"#.to_owned(),
        ] {
            assert_eq!(VelaNpusr::parse(&raw).unwrap().0, [
                Some("1"), Some("cunny"), Some("game"), Some("0"), Some("2"), Some("720p"), None, None,
            ]);
        }
        for &(key, allowed) in &VELA_NPUSR_KEYS[..6] {
            for value in allowed {
                assert!(VelaNpusr::parse(&format!("{key}={value} %command%")).is_some());
            }
        }
    }

    #[test]
    fn vela_launch_rejects_ambiguous_and_out_of_domain_imports() {
        for bad in [
            "", "VELA_NPUSR=1", "%command% VELA_NPUSR=1", "not-env VELA_NPUSR=1 %command%",
            "env -i VELA_NPUSR=1 %command%", "VELA_NPUSR=1 env -i %command%",
            "VELA_NPUSR=1 %command% %COMMAND%", "VELA_NPUSR=1 env VELA_NPUSR=1 %command%",
            "VELA_NPUSR=1 VELA_NPUSR_SHARP= VELA_NPUSR_SHARP=0 %command%",
            "VELA_NPUSR=1 VELA_NPUSR_LIVE_FILE=/tmp/a VELA_NPUSR_LIVE_FILE=/tmp/b %command%",
            "VELA_NPUSR=1 VELA_NPUSR_SHARP %command%", "vela_npusr=1 %command%",
            "VELA_NPUSR=1 Vela_NPUSR_MODEL=cunny %command%",
            "VELA_NPUSR=1 %command% VELA_NPUSR_RES=game",
            "VELA_NPUSR=1 gamemoderun VELA_NPUSR_MODEL=cunny %command%",
            "VELA_NPUSR=1 gamemoderun env --unset=VELA_NPUSR %command%",
            "VELA_NPUSR_SOCK=/tmp/not-imported VELA_NPUSR=1 %command%",
            "VELA_NPUSR_FORCE_ENABLE=1 VELA_NPUSR=1 %command%",
            "VELA_NPUSR_ALLOW_LAUNCHERS=1 VELA_NPUSR=1 %command%",
            "VELA_NPUSR=0 %command%", "VELA_NPUSR=enabled %command%",
            "VELA_NPUSR=/tmp/model %command%", "VELA_NPUSR_MODEL=../model %command%",
            "VELA_NPUSR_MODEL=off %command%", "VELA_NPUSR_MODEL=qsr %command%",
            "VELA_NPUSR_MODEL=Cunny %command%", "VELA_NPUSR_RES=960p %command%",
            "VELA_NPUSR_IN_RES=480p %command%", "VELA_NPUSR_SHARP=4 %command%",
            "VELA_NPUSR_SHARP=+1 %command%", "VELA_NPUSR_EDGEAA=03 %command%",
            "VELA_NPUSR_MODEL=\"quoted space\" %command%", "VELA_NPUSR='1 %command%",
            "VELA_NPUSR_MODEL='$(other)' %command%", "VELA_NPUSR=1\0 %command%",
        ] {
            assert!(VelaNpusr::parse(bad).is_none(), "{bad}");
        }
        let start = "VELA_NPUSR=1 %command% ";
        assert!(VelaNpusr::parse(&format!("{start}{}", "x".repeat(2048 - start.len()))).is_some());
        assert!(VelaNpusr::parse(&format!("{start}{}", "x".repeat(2049 - start.len()))).is_none());
    }

    #[test]
    fn vela_child_only_merge_respects_explicit_options_and_does_not_rewrite_argv() {
        use std::ffi::OsStr;
        let token = || VelaNpusr::parse(&format!(
            r#"LD_PRELOAD=/not-imported {VELA_QA_SCALARS} VELA_NPUSR_LIVE_FILE=../../elsewhere.ini VELA_NPUSR_LOG_FILE="/tmp/elsewhere.log" /not-imported-wrapper %command% not-imported-arg"#
        ));
        let before: Vec<_> = VELA_NPUSR_KEYS.iter().map(|&(key, _)| std::env::var_os(key)).collect();
        let opts = UserOptions::parse("MANGOHUD=1 gamemoderun %command% --player-opt");
        let mut cmd = Command::new("fixture-game");
        cmd.args(&opts.args).env("SDL_GAMECONTROLLERCONFIG", "fixture-pad");
        apply_vela_npusr(&mut cmd, &opts, token());
        let cmd = opts.wrap(cmd);
        assert_eq!(cmd.get_program(), OsStr::new("gamemoderun"));
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), [OsStr::new("fixture-game"), OsStr::new("--player-opt")]);
        assert_eq!(vela_cmd_env(&cmd, VELA_NPUSR), Some(Some(OsStr::new("1"))));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_MODEL"), Some(Some(OsStr::new("cunny"))));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_LIVE_FILE"), Some(None));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_LOG_FILE"), Some(None));
        assert_eq!(vela_cmd_env(&cmd, "SDL_GAMECONTROLLERCONFIG"), Some(Some(OsStr::new("fixture-pad"))));
        assert_eq!(vela_cmd_env(&cmd, "LD_PRELOAD"), None);

        for raw in [
            "VELA_NPUSR_MODEL=cunny_hq %command%", "VELA_NPUSR_MODEL= %command%",
            "env -- VELA_NPUSR_MODEL=cunny_hq %command%", "env -- VELA_NPUSR_MODEL= %command%",
            "env -u VELA_NPUSR_MODEL %command%", "env --unset VELA_NPUSR_MODEL %command%",
            "env -uVELA_NPUSR_MODEL %command%", "env --unset=VELA_NPUSR_MODEL %command%",
            "fixture-wrapper VELA_NPUSR_MODEL=cunny_hq %command%",
            "fixture-wrapper --unset=VELA_NPUSR_MODEL %command%",
        ] {
            let opts = UserOptions::parse(raw);
            let mut cmd = Command::new("fixture-game");
            apply_vela_npusr(&mut cmd, &opts, token());
            assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_MODEL"), Some(None), "{raw}");
            assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_IN_RES"), Some(Some(OsStr::new("720p"))));
        }
        let opts = UserOptions::parse("VELA_NPUSR_MODEL= VELA_NPUSR_SHARP=3 %command%");
        let mut cmd = Command::new("fixture-game");
        cmd.env_remove("VELA_NPUSR_EDGEAA");
        cmd.env("VELA_NPUSR_IN_RES", "800p");
        apply_vela_npusr(&mut cmd, &opts, token());
        let cmd = opts.wrap(cmd);
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_MODEL"), Some(Some(OsStr::new(""))));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_SHARP"), Some(Some(OsStr::new("3"))));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_EDGEAA"), Some(None));
        assert_eq!(vela_cmd_env(&cmd, "VELA_NPUSR_IN_RES"), Some(Some(OsStr::new("800p"))));

        let mut next = Command::new("fixture-other-game");
        apply_vela_npusr(&mut next, &UserOptions::default(), None);
        for &(key, _) in &VELA_NPUSR_KEYS {
            assert_eq!(vela_cmd_env(&next, key), Some(None), "{key}");
        }
        let mut cleared = Command::new("fixture-game");
        apply_vela_npusr(&mut cleared, &UserOptions::default(),
            VelaNpusr::parse("VELA_NPUSR=1 VELA_NPUSR_MODEL= VELA_NPUSR_IN_RES=540p %command%"));
        assert_eq!(vela_cmd_env(&cleared, "VELA_NPUSR_MODEL"), Some(None));
        assert_eq!(vela_cmd_env(&cleared, "VELA_NPUSR_IN_RES"), Some(Some(OsStr::new("540p"))));
        assert_eq!(before, VELA_NPUSR_KEYS.iter().map(|&(key, _)| std::env::var_os(key)).collect::<Vec<_>>());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn vela_exact_account_and_app_reload_reaches_only_the_intended_child() {
        use std::{fs, os::unix::fs::{PermissionsExt, symlink}};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let account = root.join("userdata/11/config");
        fs::create_dir_all(&account).unwrap();
        let other = root.join("userdata/13/config");
        fs::create_dir_all(&other).unwrap();
        for dir in [root.join("userdata"), root.join("userdata/11"), account.clone(), root.join("userdata/13"), other.clone()] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = account.join("localconfig.vdf");
        let other = other.join("localconfig.vdf");
        let config = |value| format!(
            "\"UserLocalConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \
               \"apps\" {{ \"553420\" {{ \"LaunchOptions\" \"{value} %command%\" }} }} \
               }} }} }} }}"
        );
        let capture = |account, app| {
            let value = local::read_steam_app_launch_options(&root, account, app)
                .and_then(|raw| VelaNpusr::parse(&raw));
            let mut cmd = Command::new("/usr/bin/printenv");
            cmd.env_clear().args([VELA_NPUSR, "VELA_NPUSR_MODEL", "VELA_NPUSR_IN_RES"]);
            apply_vela_npusr(&mut cmd, &UserOptions::default(), value);
            cmd.output().unwrap()
        };
        let first = config(VELA_QA_SCALARS);
        fs::write(&path, &first).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let child = capture(11, 553420);
        assert!(child.status.success());
        assert_eq!(child.stdout, b"1\ncunny\n720p\n");
        assert!(capture(12, 553420).stdout.is_empty());
        assert!(capture(11, 42).stdout.is_empty());

        let other_value = config("VELA_NPUSR=1 VELA_NPUSR_MODEL=cunny_hq VELA_NPUSR_IN_RES=960p");
        fs::write(&other, &other_value).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(capture(13, 553420).stdout, b"1\ncunny_hq\n960p\n");
        assert_eq!(capture(11, 553420).stdout, b"1\ncunny\n720p\n");

        let second = config("VELA_NPUSR=1 VELA_NPUSR_MODEL=cunny_hq VELA_NPUSR_IN_RES=540p");
        fs::write(&path, &second).unwrap();
        assert_eq!(capture(11, 553420).stdout, b"1\ncunny_hq\n540p\n");
        assert_eq!(fs::read(&path).unwrap(), second.as_bytes());
        let relinked_account = root.join("userdata/12");
        symlink(account.parent().unwrap(), &relinked_account).unwrap();
        assert!(capture(12, 553420).stdout.is_empty());

        let alternate = root.join("outside.vdf");
        fs::rename(&path, &alternate).unwrap();
        symlink(&alternate, &path).unwrap();
        assert!(capture(11, 553420).stdout.is_empty());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&alternate, &path).unwrap();
        assert!(capture(11, 553420).stdout.is_empty());
        fs::remove_file(&path).unwrap();
        fs::rename(&alternate, &path).unwrap();
        fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(4 * 1024 * 1024 + 1).unwrap();
        assert!(capture(11, 553420).stdout.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn invite_connect_args_cannot_inject_wrapper_or_flags() {
        use std::os::unix::fs::PermissionsExt;
        let library = tempfile::tempdir_in(crate::store::test_profile_root()).unwrap();
        let dir = library.path().join("steamapps/common/Invite Fixture");
        std::fs::create_dir_all(&dir).unwrap();
        let game = dir.join("game.sh");
        let out = dir.join("out");
        let pwned = dir.join("pwned");
        let evil = dir.join("evil.sh");
        let good_wrap = dir.join("good_wrap.sh");
        std::fs::write(&game, "#!/bin/sh\nprintf '%s\\n' \"$SAFE_VAR|$WRAPPED|$*\" > \"${0%/*}/out\"\n").unwrap();
        std::fs::write(&evil, "#!/bin/sh\necho pwned > \"${0%/*}/pwned\"\n").unwrap();
        std::fs::write(&good_wrap, "#!/bin/sh\nWRAPPED=1 exec \"$@\"\n").unwrap();
        std::fs::set_permissions(&game, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&evil, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&good_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

        let test_app = OwnedApp {
            app_id: 480,
            name: "TestNative".into(),
            launch: vec![model::LaunchOption {
                executable: "game.sh".into(),
                os_list: "linux".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        for payload in [
            format!("LD_PRELOAD=/tmp/x.so '{}' %command%", evil.display()),
            "--gpu-launcher=/bin/sh".into(),
            "-mono-assembly-path=/tmp/evil".into(),
            "+exec autoexec.cfg".into(),
        ] {
            let args = LaunchArgs { user: "-novid".into(), connect: payload.clone(), ..LaunchArgs::default() };
            assert!(spawn(
                &test_app, &dir, &args, None, 0, None,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                None,
            ).is_err(), "spawn must fail closed for {payload}");
            assert!(spawn_with_steamclient(
                &test_app, &dir, &args, "127.0.0.1:1:tok", "acct", None, None, false,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                None,
            ).is_err());
            assert!(run_through_steam(480, &args, 1, false, || {}).unwrap_err().contains("refusing launch"));
            assert!(run_through_host(&test_app, &dir, &args, "acct", "tok", 1, None, false, || {}).unwrap_err().contains("refusing launch"));
            assert!(!pwned.exists(), "evil wrapper executed!");
            assert!(!out.exists(), "game started despite unsafe connect!");
        }

        // The user's local wrapper policy is independent of untrusted invite arguments.
        // Test both policies explicitly; do not change HOME or process-global consent.
        let user = odin_wrapper::ComposedLaunch {
            env: vec![("SAFE_VAR".into(), "ok".into())],
            wrapper: vec![good_wrap.to_str().unwrap().into()],
            args: vec!["-novid".into()],
        }.to_launch_options();
        assert!(runtime_config::validate_per_game_launch_options_with_strict(&user, true).is_err());
        assert!(runtime_config::validate_per_game_launch_options_with_strict(&user, false).is_ok());
        let user = if STANDALONE_ARM && runtime_config::strict_consent() {
            assert!(UserOptions::for_game(&user).is_err());
            "SAFE_VAR=ok WRAPPED=1 %command% -novid".into()
        } else {
            assert!(UserOptions::for_game(&user).is_ok());
            user
        };
        let ok_args = LaunchArgs {
            user,
            connect: "+connect 127.0.0.1:27015 +password pass123".into(),
            ..LaunchArgs::default()
        };
        let mut child = spawn(
            &test_app, &dir, &ok_args, None, 0, None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            None,
        ).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "ok|1|-novid +connect 127.0.0.1:27015 +password pass123");
    }

    #[test]
    fn steam_input_env_wires_per_game_override_and_global_toggles() {
        let mut cfg = crate::pads::ControllerSettings::default();
        // Disabled per game (2): STEAMINRUST_STEAM_INPUT=0 and STEAMINRUST_PADS omitted even if passed.
        let disabled = steam_input_env_vars(2, &cfg, Some("Local\\sir-pads-1"));
        assert!(disabled.contains(&(crate::pads::ENV_STEAM_INPUT, "0".into())));
        assert!(disabled.contains(&(crate::pads::ENV_INPUT_FAMILIES, "0x0".into())));
        assert!(!disabled.iter().any(|(k, _)| *k == crate::pads::ENV_PADS));

        // Default (0) or Enable (1) with non-Xbox enabled passes STEAMINRUST_PADS and STEAMINRUST_STEAM_INPUT=1.
        let enabled = steam_input_env_vars(1, &cfg, Some("Local\\sir-pads-1"));
        assert!(enabled.contains(&(crate::pads::ENV_STEAM_INPUT, "1".into())));
        assert!(enabled.contains(&(crate::pads::ENV_INPUT_FAMILIES, "0xf".into())));
        assert!(enabled.contains(&(crate::pads::ENV_PADS, "Local\\sir-pads-1".into())));

        // Xbox-only globally: Steam Input and SHM bridge remain enabled so
        // Xbox-classified third-party pads that native XInput misses still work;
        // disabling all families omits STEAMINRUST_PADS.
        cfg.families.playstation = false;
        cfg.families.switch_pro = false;
        cfg.families.generic = false;
        let xbox_only = steam_input_env_vars(0, &cfg, Some("Local\\sir-pads-1"));
        assert!(xbox_only.contains(&(crate::pads::ENV_STEAM_INPUT, "1".into())));
        assert!(xbox_only.contains(&(crate::pads::ENV_INPUT_FAMILIES, "0x1".into())));
        assert!(xbox_only.contains(&(crate::pads::ENV_PADS, "Local\\sir-pads-1".into())));

        cfg.families.xbox = false;
        let none_enabled = steam_input_env_vars(0, &cfg, Some("Local\\sir-pads-1"));
        assert!(none_enabled.contains(&(crate::pads::ENV_STEAM_INPUT, "0".into())));
        assert!(!none_enabled.iter().any(|(k, _)| *k == crate::pads::ENV_PADS));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vk_overlay_manifest_and_pressure_vessel_env_preserve_existing() {
        let root = std::env::temp_dir().join(format!("aurora-vk-env-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib_dir = root.join("opt/aurora");
        let manifest_dir = root.join("xdg/vulkan/implicit_layer.d");
        std::fs::create_dir_all(&lib_dir).unwrap();
        let lib = lib_dir.join("libVkLayer_aurora_overlay.so");
        std::fs::write(&lib, b"elf").unwrap();

        let written_dir = write_vk_layer_manifest_in(&manifest_dir, &lib).unwrap();
        let manifest_text = std::fs::read_to_string(written_dir.join("VkLayer_aurora_overlay.json")).unwrap();
        assert!(manifest_text.contains("VK_LAYER_AURORA_overlay"));
        assert!(manifest_text.contains("AURORA_VK_OVERLAY"));
        assert!(manifest_text.contains(&std::fs::canonicalize(&lib).unwrap().to_string_lossy().as_ref()));

        let mut cmd = Command::new("/bin/true");
        cmd.env("VK_ADD_IMPLICIT_LAYER_PATH", "/user/layers:/other/layers");
        cmd.env("PRESSURE_VESSEL_FILESYSTEMS_RO", "/existing/ro");
        apply_vk_overlay_env_with(&mut cmd, 41234, "tok-xyz", &lib, &written_dir);
        // Applying twice must deduplicate rather than duplicate paths.
        apply_vk_overlay_env_with(&mut cmd, 41234, "tok-xyz", &lib, &written_dir);

        let envs: std::collections::HashMap<_, _> = cmd.get_envs().filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))).collect();
        assert_eq!(envs.get("AURORA_VK_OVERLAY").map(String::as_str), Some("1"));
        assert_eq!(envs.get("AURORA_OVERLAY_PORT").map(String::as_str), Some("41234"));
        assert_eq!(envs.get("AURORA_OVERLAY_TOKEN").map(String::as_str), Some("tok-xyz"));

        let layers = envs.get("VK_ADD_IMPLICIT_LAYER_PATH").unwrap();
        assert!(layers.starts_with("/user/layers:/other/layers:"));
        let canon_manifest = std::fs::canonicalize(&written_dir).unwrap();
        let canon_lib_dir = std::fs::canonicalize(&lib_dir).unwrap();
        assert_eq!(layers.split(':').filter(|p| *p == canon_manifest.to_string_lossy()).count(), 1);

        let ro = envs.get("PRESSURE_VESSEL_FILESYSTEMS_RO").unwrap();
        assert!(ro.starts_with("/existing/ro:"));
        assert_eq!(ro.split(':').filter(|p| *p == canon_lib_dir.to_string_lossy()).count(), 1);
        assert_eq!(ro.split(':').filter(|p| *p == canon_manifest.to_string_lossy()).count(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn overlay_toggle_respects_global_and_per_app() {
        set_overlay_enabled(true);
        set_overlay_disabled_apps(Default::default());
        assert!(app_overlay_enabled(553850));

        set_app_overlay(553850, false);
        assert!(!app_overlay_enabled(553850));
        assert!(app_overlay_enabled(730));

        set_app_overlay(553850, true);
        assert!(app_overlay_enabled(553850));

        set_overlay_enabled(false);
        assert!(!app_overlay_enabled(553850));
        set_overlay_enabled(true);
    }

    #[test]
    fn post_exit_grace_is_short_for_normal_games_and_stop_requests() {
        // Explicit Stop returns immediately once no processes remain.
        assert_eq!(post_exit_grace(Duration::from_secs(1), None, true), Duration::ZERO);
        // Short-lived launcher/bootstrapper keeps a 2s handoff window.
        assert_eq!(post_exit_grace(Duration::from_secs(2), None, false), Duration::from_secs(2));
        // Long-running initial game process drops to a 250ms confirmation window.
        assert_eq!(post_exit_grace(Duration::from_secs(30), None, false), Duration::from_millis(250));
        // Short launcher followed by a long-running child game also drops to 250ms.
        assert_eq!(post_exit_grace(Duration::from_secs(1), Some(Duration::from_secs(20)), false), Duration::from_millis(250));
    }

    #[test]
    fn host_count_waits_for_stopping_host_and_rejects_running_host() {
        let first = HostCount::acquire().expect("idle host acquires");
        assert!(HostCount::acquire().is_err(), "running host must reject concurrent acquire");
        first.begin_stopping();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(first);
        });
        let second = HostCount::acquire().expect("stopping host should hand off once dropped");
        releaser.join().unwrap();
        drop(second);
    }

    #[test]
    fn residual_runtime_comm_classifier_keeps_real_games_and_catches_wine_fex_daemons() {
        assert_eq!(
            parse_proc_stat("4242 (wineserver) S 1 4000 4000 0 -1"),
            Some(("wineserver".into(), true, 4000))
        );
        assert_eq!(
            parse_proc_stat("4243 (Game (x64).exe) R 4242 4000 4000 0 -1"),
            Some(("Game (x64).exe".into(), true, 4000))
        );
        assert_eq!(
            parse_proc_stat("4244 (wineserver) Z 1 4000 4000 0 -1"),
            Some(("wineserver".into(), false, 4000))
        );
        assert_eq!(parse_proc_stat("broken"), None);

        assert!(only_residual_runtime_daemons(&[
            "wineserver".into(),
            "services.exe".into(),
            "FEXServer".into(),
            "pv-adverb".into(),
        ]));
        assert!(!only_residual_runtime_daemons(&[]));
        // Real Windows/native/FEX guest games and launcher children must never be
        // misclassified as residual infrastructure daemons.
        assert!(!only_residual_runtime_daemons(&["wineserver".into(), "TUNIC.exe".into()]));
        assert!(!only_residual_runtime_daemons(&["FEXInterpreter".into()]));
        assert!(!only_residual_runtime_daemons(&["sleep".into()]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_tree_escalates_to_sigkill_for_stubborn_group_member() {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        let mut unrelated = Command::new("/bin/sleep")
            .arg("8")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "trap '' TERM; exec /bin/sleep 8"])
            .stdin(Stdio::null())
            .process_group(0);
        let mut stubborn = c.spawn().unwrap();
        let pid = stubborn.id();
        std::thread::sleep(Duration::from_millis(100));

        super::kill_tree(pid);
        let _ = stubborn.wait();

        let preserved = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        assert!(preserved, "kill_tree must not signal unrelated processes");
        assert!(!super::group_alive(pid), "stubborn process group must be terminated");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wait_all_reaps_stubborn_residual_wineserver_in_group_only() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;

        let dir = tempfile::tempdir().unwrap();
        let fake_wineserver = dir.path().join("wineserver");
        std::fs::write(&fake_wineserver, "#!/bin/sh\ntrap '' TERM\nread _\n").unwrap();
        std::fs::set_permissions(&fake_wineserver, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut unrelated = Command::new("/bin/sleep")
            .arg("8")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();

        let mut c = Command::new("/bin/sh");
        c.args(["-c", r#""$1" & exit 0"#, "_", fake_wineserver.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = c.spawn().unwrap();
        let group = child.id();
        // Keep stdin pipe open so the simulated wineserver blocks forever unless reaped.
        let _keep_stdin = child.stdin.take();

        let t = Instant::now();
        super::wait_all_with_grace(&mut child, t, None, Duration::from_millis(150));

        let preserved = unrelated.try_wait().unwrap().is_none();
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        assert!(preserved, "wait_all must not signal unrelated processes");
        assert!(!super::group_alive(group), "residual wineserver in group must be cleaned up");
        assert!(t.elapsed() < Duration::from_secs(6), "cleanup hung for {:?}", t.elapsed());
    }

    fn make_pe_image(machine: u16, magic: u16, characteristics: u16, sections: u16, opt_size: u16) -> Vec<u8> {
        let pe = 0x80usize;
        let total = pe + 24 + usize::from(opt_size) + usize::from(sections) * 40;
        let mut buf = vec![0u8; total];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        buf[pe + 4..pe + 6].copy_from_slice(&machine.to_le_bytes());
        buf[pe + 6..pe + 8].copy_from_slice(&sections.to_le_bytes());
        buf[pe + 20..pe + 22].copy_from_slice(&opt_size.to_le_bytes());
        buf[pe + 22..pe + 24].copy_from_slice(&characteristics.to_le_bytes());
        if opt_size >= 2 {
            buf[pe + 24..pe + 26].copy_from_slice(&magic.to_le_bytes());
        }
        buf
    }

    fn valid_pe_dll_bytes(is64: bool) -> Vec<u8> {
        if is64 {
            make_pe_image(0x8664, 0x020b, 0x2022, 1, 240)
        } else {
            make_pe_image(0x014c, 0x010b, 0x2102, 1, 224)
        }
    }

    #[test]
    fn arm_guest_steamclient_auto_activates_with_verified_pair_and_respects_opt_out() {
        use std::ffi::OsStr;
        // Default (unset) and explicit "1" auto-activate when the verified sibling PE pair exists.
        assert!(arm_guest_steamclient_enabled_in(None));
        assert!(arm_guest_steamclient_enabled_in(Some(OsStr::new("1"))));
        assert!(arm_guest_steamclient_enabled_in(Some(OsStr::new(""))));
        // Explicit opt-out values disable activation.
        for off in ["0", " 0 ", "false", "FALSE", "off", "Off", "no", "NO"] {
            assert!(
                !arm_guest_steamclient_enabled_in(Some(OsStr::new(off))),
                "expected {off:?} to disable ARM guest steamclient"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let dll64 = dir.path().join("steamclient64.dll");
        let dll32 = dir.path().join("steamclient32.dll");
        std::fs::write(&dll64, valid_pe_dll_bytes(true)).unwrap();
        std::fs::write(&dll32, valid_pe_dll_bytes(false)).unwrap();

        // Explicit opt-out ignores even a valid sibling pair.
        assert_eq!(arm_guest_steamclient_pair_in(dir.path(), false), None);
        // Enabled resolves the validated sibling pair.
        assert_eq!(
            arm_guest_steamclient_pair_in(dir.path(), true),
            Some(ArmGuestSteamclientPair { dll64, dll32 })
        );
    }

    #[test]
    fn arm_guest_steamclient_rejects_partial_corrupt_and_linked_pairs() {
        // Missing / partial pairs fail closed.
        let empty = tempfile::tempdir().unwrap();
        assert!(arm_guest_steamclient_pair_in(empty.path(), true).is_none());

        std::fs::write(empty.path().join("steamclient64.dll"), valid_pe_dll_bytes(true)).unwrap();
        assert!(arm_guest_steamclient_pair_in(empty.path(), true).is_none());

        // Legacy `steamclient.dll` does not substitute for `steamclient32.dll`.
        std::fs::write(empty.path().join("steamclient.dll"), valid_pe_dll_bytes(false)).unwrap();
        assert!(arm_guest_steamclient_pair_in(empty.path(), true).is_none());

        std::fs::remove_file(empty.path().join("steamclient64.dll")).unwrap();
        std::fs::write(empty.path().join("steamclient32.dll"), valid_pe_dll_bytes(false)).unwrap();
        assert!(arm_guest_steamclient_pair_in(empty.path(), true).is_none());

        // Corrupt, non-DLL, wrong-arch, zero-section, and truncated headers fail closed.
        let mut truncated64 = valid_pe_dll_bytes(true);
        truncated64.pop();
        let bad_64_cases: &[Vec<u8>] = &[
            valid_pe_dll_bytes(false),                     // swapped 32-bit in 64-bit slot
            make_pe_image(0x8664, 0x020b, 0x0022, 1, 240), // EXE, missing IMAGE_FILE_DLL
            make_pe_image(0xaa64, 0x020b, 0x2022, 1, 240), // ARM64 PE, not x86-64
            make_pe_image(0x8664, 0x010b, 0x2022, 1, 240), // PE32 magic in AMD64 header
            make_pe_image(0x8664, 0x020b, 0x2022, 0, 240), // zero sections
            truncated64,                                   // truncated section table
            b"not a PE DLL".to_vec(),                      // corrupt payload
        ];
        for bad in bad_64_cases {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("steamclient64.dll"), bad).unwrap();
            std::fs::write(dir.path().join("steamclient32.dll"), valid_pe_dll_bytes(false)).unwrap();
            assert!(arm_guest_steamclient_pair_in(dir.path(), true).is_none());
        }

        // Directory in place of DLL fails closed.
        let dir_slot = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir_slot.path().join("steamclient64.dll")).unwrap();
        std::fs::write(dir_slot.path().join("steamclient32.dll"), valid_pe_dll_bytes(false)).unwrap();
        assert!(arm_guest_steamclient_pair_in(dir_slot.path(), true).is_none());

        #[cfg(unix)]
        {
            // Symlinks fail closed.
            let outside = tempfile::tempdir().unwrap();
            let real64 = outside.path().join("real64.dll");
            let real32 = outside.path().join("real32.dll");
            std::fs::write(&real64, valid_pe_dll_bytes(true)).unwrap();
            std::fs::write(&real32, valid_pe_dll_bytes(false)).unwrap();

            let sym_dir = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(&real64, sym_dir.path().join("steamclient64.dll")).unwrap();
            std::fs::write(sym_dir.path().join("steamclient32.dll"), valid_pe_dll_bytes(false)).unwrap();
            assert!(arm_guest_steamclient_pair_in(sym_dir.path(), true).is_none());

            let sym32_dir = tempfile::tempdir().unwrap();
            std::fs::write(sym32_dir.path().join("steamclient64.dll"), valid_pe_dll_bytes(true)).unwrap();
            std::os::unix::fs::symlink(&real32, sym32_dir.path().join("steamclient32.dll")).unwrap();
            assert!(arm_guest_steamclient_pair_in(sym32_dir.path(), true).is_none());

            // Hardlinks (nlink > 1) fail closed.
            let hl_dir = tempfile::tempdir().unwrap();
            let dll64 = hl_dir.path().join("steamclient64.dll");
            let dll32 = hl_dir.path().join("steamclient32.dll");
            std::fs::write(&dll64, valid_pe_dll_bytes(true)).unwrap();
            std::fs::write(&dll32, valid_pe_dll_bytes(false)).unwrap();
            std::fs::hard_link(&dll64, hl_dir.path().join("alias64.dll")).unwrap();
            assert!(arm_guest_steamclient_pair_in(hl_dir.path(), true).is_none());
            std::fs::remove_file(hl_dir.path().join("alias64.dll")).unwrap();
            assert!(arm_guest_steamclient_pair_in(hl_dir.path(), true).is_some());
            std::fs::hard_link(&dll32, hl_dir.path().join("alias32.dll")).unwrap();
            assert!(arm_guest_steamclient_pair_in(hl_dir.path(), true).is_none());
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn arm_guest_steamclient_wires_proton_mode_and_client_shim() {
        use std::ffi::OsStr;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let apps = root.join("steamapps");
        let game = apps.join("common/TunicFixture");
        let custom = root.join("compatibilitytools.d/Aurora-Test-ARM64");
        let tool = "Aurora-Test-ARM64";
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::create_dir_all(root.join("legacycompat")).unwrap();
        std::fs::write(root.join("legacycompat/steamclient64.dll"), b"valve64").unwrap();
        std::fs::write(root.join("legacycompat/steamclient.dll"), b"valve32").unwrap();
        std::fs::write(root.join("legacycompat/helper.txt"), b"keep").unwrap();

        let proton_script = custom.join("proton");
        std::fs::write(&proton_script, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&proton_script, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            custom.join("compatibilitytool.vdf"),
            format!(r#""compatibilitytools" {{ "compat_tools" {{ "{tool}" {{ "install_path" "." }} }} }}"#),
        )
        .unwrap();

        let exe64 = make_pe_image(0x8664, 0x020b, 0x0022, 1, 240);
        let exe32 = make_pe_image(0x014c, 0x010b, 0x0102, 1, 224);
        std::fs::write(game.join("Tunic.exe"), &exe64).unwrap();
        std::fs::write(game.join("Tunic32.exe"), &exe32).unwrap();
        std::fs::write(game.join("TunicNative"), b"\x7fELF\x02\x01\x01").unwrap();

        let bin_dir = tmp.path().join("aurora-bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mut dll64_bytes = valid_pe_dll_bytes(true);
        dll64_bytes.extend_from_slice(b"AURORA64");
        let mut dll32_bytes = valid_pe_dll_bytes(false);
        dll32_bytes.extend_from_slice(b"AURORA32");
        std::fs::write(bin_dir.join("steamclient64.dll"), &dll64_bytes).unwrap();
        std::fs::write(bin_dir.join("steamclient32.dll"), &dll32_bytes).unwrap();

        let win_app = OwnedApp {
            app_id: 4_000_000_301,
            name: "TunicFixture".into(),
            launch: vec![model::LaunchOption {
                executable: "Tunic.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let resolve = |enabled: bool| {
            let dir = bin_dir.clone();
            move |is64: bool| {
                let pair = arm_guest_steamclient_pair_in(&dir, enabled)?;
                Some(if is64 { pair.dll64 } else { pair.dll32 })
            }
        };

        // Default-off keeps Proton Windows launches in NoSteam on STANDALONE_ARM.
        let plan_off = linux::plan_at(&win_app, &game, Some(root.clone()), Some(tool.into()), None).unwrap();
        assert!(matches!(
            linux_non_host_mode(Ok(plan_off), &game, true, false, None, resolve(false)),
            Ok(LaunchMode::NoSteam { .. })
        ));

        // Opt-in with a valid sibling pair selects LaunchMode::Aurora for 64-bit and 32-bit Proton launches.
        let plan_on = linux::plan_at(&win_app, &game, Some(root.clone()), Some(tool.into()), None).unwrap();
        assert_eq!(
            linux::client_dll_with(&plan_on, &game, None, resolve(true)),
            Some(bin_dir.join("steamclient64.dll"))
        );
        assert_eq!(linux::client_dll_with(&plan_on, &game, Some(OsStr::new("0")), resolve(true)), None);
        assert_eq!(
            linux_non_host_mode(Ok(plan_on), &game, true, false, None, resolve(true)),
            Ok(LaunchMode::Aurora)
        );

        let win32_app = OwnedApp {
            launch: vec![model::LaunchOption {
                executable: "Tunic32.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..win_app.clone()
        };
        let plan32 = linux::plan_at(&win32_app, &game, Some(root.clone()), Some(tool.into()), None).unwrap();
        assert_eq!(
            linux::client_dll_with(&plan32, &game, None, resolve(true)),
            Some(bin_dir.join("steamclient32.dll"))
        );
        assert_eq!(
            linux_non_host_mode(Ok(plan32), &game, true, false, None, resolve(true)),
            Ok(LaunchMode::Aurora)
        );

        // Native Linux builds never route to the Windows guest DLL pair.
        let native_app = OwnedApp {
            launch: vec![model::LaunchOption {
                executable: "TunicNative".into(),
                os_list: "linux".into(),
                ..Default::default()
            }],
            ..win_app.clone()
        };
        let native_plan = linux::plan_at(&native_app, &game, Some(root.clone()), None, None).unwrap();
        assert!(matches!(
            linux_non_host_mode(Ok(native_plan), &game, true, false, None, resolve(true)),
            Ok(LaunchMode::NoSteam { .. })
        ));

        // Plan errors on STANDALONE_ARM never silently fall back to OfficialSteam.
        assert_eq!(
            linux_non_host_mode(Err("local failure".into()), &game, true, false, None, resolve(true)),
            Err("local failure".into())
        );

        // Client shim stages both validated DLLs (never Valve's), heals symlinked
        // targets on re-stage, and fails closed on corruption or symlinked shim dirs.
        let pair = arm_guest_steamclient_pair_in(&bin_dir, true).unwrap();
        let shim_dir = tmp.path().join("proton-steam");
        let staged = linux::client_shim_arm_in(&root, &shim_dir, &pair).unwrap();
        assert_eq!(staged, shim_dir);
        assert_eq!(std::fs::read(shim_dir.join("legacycompat/steamclient64.dll")).unwrap(), dll64_bytes);
        assert_eq!(std::fs::read(shim_dir.join("legacycompat/steamclient.dll")).unwrap(), dll32_bytes);
        assert!(valid_pe_dll_file(&shim_dir.join("legacycompat/steamclient64.dll"), true));
        assert!(valid_pe_dll_file(&shim_dir.join("legacycompat/steamclient.dll"), false));
        assert_eq!(std::fs::read(shim_dir.join("legacycompat/helper.txt")).unwrap(), b"keep");

        // Re-staging when already up-to-date succeeds, and replacing a staged file with a symlink is healed.
        assert_eq!(linux::client_shim_arm_in(&root, &shim_dir, &pair).unwrap(), shim_dir);
        let staged64 = shim_dir.join("legacycompat/steamclient64.dll");
        std::fs::remove_file(&staged64).unwrap();
        std::os::unix::fs::symlink(root.join("legacycompat/steamclient64.dll"), &staged64).unwrap();
        assert_eq!(linux::client_shim_arm_in(&root, &shim_dir, &pair).unwrap(), shim_dir);
        assert!(valid_pe_dll_file(&staged64, true));
        assert_eq!(std::fs::read(&staged64).unwrap(), dll64_bytes);

        let sym_shim = tmp.path().join("proton-steam-link");
        std::os::unix::fs::symlink(&shim_dir, &sym_shim).unwrap();
        assert!(linux::client_shim_arm_in(&root, &sym_shim, &pair).is_err());

        // Corrupting either sibling DLL fails both mode selection and shim staging closed.
        std::fs::write(bin_dir.join("steamclient32.dll"), b"corrupt").unwrap();
        let plan_bad = linux::plan_at(&win_app, &game, Some(root.clone()), Some(tool.into()), None).unwrap();
        assert!(matches!(
            linux_non_host_mode(Ok(plan_bad), &game, true, false, None, resolve(true)),
            Ok(LaunchMode::NoSteam { .. })
        ));
        assert!(linux::client_shim_arm_in(&root, &shim_dir, &pair).is_err());
    }

    #[test]
    fn g02a_spawn_non_steam_rejects_external_urls_with_actionable_local_error() {
        for url in [
            "https://example.invalid/launch",
            "http://example.invalid/game",
            "steam://rungameid/553420",
            "mailto:support@example.invalid",
            "file:///tmp/game.exe",
        ] {
            let err = spawn_non_steam(url, "", None, "").unwrap_err();
            assert!(err.contains(url), "error must name target URL: {err}");
            let diag = runtime_config::classify_launch_error_message(&err);
            assert_eq!(diag.fault, runtime_config::OrdinaryLaunchFault::ExternalUrlOrNonDrmError);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
            assert!(!runtime_config::should_request_steam_handoff_for_mode(&Err(err)));
        }
    }

    #[test]
    fn g05_user_options_isolate_per_game_args_and_env_without_bleed() {
        let opts_a = UserOptions::parse(r#"DXVK_HUD=fps PROTON_LOG=1 %command% -windowed --lang "en-US""#);
        let opts_b = UserOptions::parse(r#"MANGOHUD=1 %command% -novid"#);

        let mut base_a = Command::new("game_a");
        base_a.args(&opts_a.args);
        let cmd_a = opts_a.wrap(base_a);

        let mut base_b = Command::new("game_b");
        base_b.args(&opts_b.args);
        let cmd_b = opts_b.wrap(base_b);

        let args_a: Vec<&std::ffi::OsStr> = cmd_a.get_args().collect();
        let args_b: Vec<&std::ffi::OsStr> = cmd_b.get_args().collect();
        assert_eq!(args_a, vec!["-windowed", "--lang", "en-US"]);
        assert_eq!(args_b, vec!["-novid"]);

        let env_a: std::collections::BTreeMap<_, _> = cmd_a
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        let env_b: std::collections::BTreeMap<_, _> = cmd_b
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();

        assert_eq!(env_a.get("DXVK_HUD").map(String::as_str), Some("fps"));
        assert_eq!(env_a.get("PROTON_LOG").map(String::as_str), Some("1"));
        assert!(!env_a.contains_key("MANGOHUD"));

        assert_eq!(env_b.get("MANGOHUD").map(String::as_str), Some("1"));
        assert!(!env_b.contains_key("DXVK_HUD"));
        assert!(!env_b.contains_key("PROTON_LOG"));
    }

    #[cfg(not(windows))]
    #[test]
    fn g02a_standalone_arm_linux_non_host_mode_never_escalates_on_force_official_or_plan_error() {
        let tmp = tempfile::tempdir().unwrap();
        let res = linux_non_host_mode(
            Err("The selected Proton version 'GE-Proton9-Deleted' is unavailable.".into()),
            tmp.path(),
            true,
            true,
            None,
            |_| None,
        );
        assert!(matches!(res, Err(ref e) if e.contains("GE-Proton9-Deleted")));
        assert!(!runtime_config::should_request_steam_handoff_for_mode(&res));
    }

    #[test]
    fn g02a_04_offline_launch_prompt_guides_user_without_steam_handoff() {
        let diag = offline_launch_prompt("Hades");
        assert_eq!(diag.fault, runtime_config::OrdinaryLaunchFault::OfflineUnavailable);
        assert!(!diag.should_request_steam_handoff);
        assert!(!diag.may_start_steam_or_host);
        assert!(!diag.mutates_steam_vdf);
        let full = diag.full_message();
        assert!(full.contains("离线") && full.contains("Hades") && full.contains("不会切到官方 Steam"));

        let diagnosed = diagnose_ordinary_launch_error(
            "Network services are unavailable while offline. Ordinary local launches do not switch to official Steam.",
        );
        assert_eq!(diagnosed.fault, runtime_config::OrdinaryLaunchFault::OfflineUnavailable);
        assert!(!diagnosed.should_request_steam_handoff);
        let zh = localized_launch_guidance_zh(&diagnosed);
        assert!(zh.contains("离线") && zh.contains("不会切到官方 Steam"));
    }

    #[test]
    fn g02a_06_stale_compat_preference_prompt_guides_user_without_steam_handoff() {
        let named = stale_compat_preference_prompt(Some("GE-Proton9-Removed"));
        assert_eq!(named.fault, runtime_config::OrdinaryLaunchFault::MissingCompatTool);
        assert!(!named.should_request_steam_handoff);
        assert!(!named.may_start_steam_or_host);
        assert!(!named.mutates_steam_vdf);
        assert_eq!(
            named.message,
            "Saved compatibility tool GE-Proton9-Removed is no longer installed. Reset to automatic selection or choose another tool."
        );
        assert_eq!(named.recovery, "Reset compatibility preference");
        let full_named = named.full_message();
        assert!(full_named.contains("GE-Proton9-Removed") && full_named.contains("Reset compatibility preference"));
        let rediagnosed = diagnose_ordinary_launch_error(&named.message);
        assert_eq!(rediagnosed.fault, runtime_config::OrdinaryLaunchFault::MissingCompatTool);
        assert!(!rediagnosed.should_request_steam_handoff);

        let generic = stale_compat_preference_prompt(Some("   \n\0  "));
        assert_eq!(generic.fault, runtime_config::OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
        assert!(!generic.should_request_steam_handoff);
        assert!(!generic.may_start_steam_or_host);
        assert!(!generic.mutates_steam_vdf);
        assert!(generic.full_message().contains("Reset compatibility preference"));

        let diagnosed = diagnose_ordinary_launch_error(
            "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.",
        );
        assert_eq!(diagnosed.fault, runtime_config::OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
        assert!(!diagnosed.should_request_steam_handoff);
        let zh = localized_launch_guidance_zh(&diagnosed);
        assert!(zh.contains("兼容性") && zh.contains("不会切到官方 Steam"));
    }

    #[test]
    fn g01_05_user_reg_knows_client_checks_non_empty_bitness_keys() {
        let reg64 = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"ActiveUser\"=dword:00000001\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n";
        assert!(user_reg_knows_client(reg64, Some(true)));
        assert!(!user_reg_knows_client(reg64, Some(false)));
        assert!(user_reg_knows_client(reg64, None));

        let reg32 = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"ActiveUser\"=dword:0000002a\n\"SteamClientDll\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient.dll\"\n";
        assert!(user_reg_knows_client(reg32, Some(false)));
        assert!(!user_reg_knows_client(reg32, Some(true)));
        assert!(user_reg_knows_client(reg32, None));

        // Missing or zero ActiveUser must fail so prefix_setup seeds it.
        let missing_active_user = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n";
        assert!(!user_reg_knows_client(missing_active_user, Some(true)));
        assert!(!user_reg_knows_client(missing_active_user, None));

        let zero_active_user = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"ActiveUser\"=dword:00000000\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n";
        assert!(!user_reg_knows_client(zero_active_user, Some(true)));
        assert!(!user_reg_knows_client(zero_active_user, None));

        let empty_val = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"ActiveUser\"=dword:00000001\n\"SteamClientDll64\"=\"\"\n\"SteamClientDll\"=\"\"\n";
        assert!(!user_reg_knows_client(empty_val, Some(true)));
        assert!(!user_reg_knows_client(empty_val, Some(false)));
        assert!(!user_reg_knows_client(empty_val, None));

        // Keys outside `[Software\\Valve\\Steam\\ActiveProcess]` must be ignored.
        let orphan = "\"ActiveUser\"=dword:00000001\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n";
        assert!(!user_reg_knows_client(orphan, Some(true)));
        assert!(!user_reg_knows_client(orphan, None));

        let wrong_section = "[Software\\\\Valve\\\\Steam] 1700000000\n\"ActiveUser\"=dword:00000001\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n[Software\\\\Valve\\\\Steam\\\\ActiveProcess\\\\SubKey] 1700000000\n\"SteamClientDll\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient.dll\"\n";
        assert!(!user_reg_knows_client(wrong_section, Some(true)));
        assert!(!user_reg_knows_client(wrong_section, Some(false)));
        assert!(!user_reg_knows_client(wrong_section, None));

        let after_section = "[Software\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n\"ActiveUser\"=dword:00000001\n\"SteamClientDll64\"=\"\"\n[Software\\\\Other\\\\App] 1700000001\n\"SteamClientDll64\"=\"C:\\\\fake\\\\steamclient64.dll\"\n";
        assert!(!user_reg_knows_client(after_section, Some(true)));
        assert!(!user_reg_knows_client(after_section, None));

        let case_insensitive = "[SOFTWARE\\\\Valve\\\\Steam\\\\ActiveProcess] 1700000000\n#time=1da000000000000\n\"activeuser\"=dword:00000001\n\"SteamClientDll64\"=\"C:\\\\Program Files (x86)\\\\Steam\\\\steamclient64.dll\"\n";
        assert!(user_reg_knows_client(case_insensitive, Some(true)));
        assert!(user_reg_knows_client(case_insensitive, None));
    }

    #[test]
    fn g01_05_overlay_exclusivity_and_winedlloverrides_helpers() {
        assert_eq!(
            strip_ipc_overlay_port("tcp:127.0.0.1:41234/41235|deadbeef"),
            "tcp:127.0.0.1:41234|deadbeef"
        );
        assert_eq!(
            strip_ipc_overlay_port("tcp:127.0.0.1:41234|deadbeef"),
            "tcp:127.0.0.1:41234|deadbeef"
        );
        assert_eq!(
            strip_ipc_overlay_port(r"\\.\pipe\steaminrust-1-abc|deadbeef"),
            r"\\.\pipe\steaminrust-1-abc|deadbeef"
        );
        assert_eq!(append_winedlloverrides(None, "lsteamclient=d"), "lsteamclient=d");
        assert_eq!(
            append_winedlloverrides(Some("dinput8=n,b"), "lsteamclient=d"),
            "dinput8=n,b;lsteamclient=d"
        );
        assert_eq!(
            append_winedlloverrides(Some("dinput8=n,b;lsteamclient=b,n;dbghelp=n"), "lsteamclient=d"),
            "dinput8=n,b;dbghelp=n;lsteamclient=d"
        );
        // FIPS 180-4 SHA-256 test vector for "abc".
        let digest = sha256_bytes(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn g01_05_diagnose_steam_api_init_boundaries() {
        assert_eq!(
            diagnose_steam_api_init(false, true, false, false, false, false),
            SteamApiInitBoundary::NativeLinux
        );
        assert_eq!(
            diagnose_steam_api_init(true, true, true, true, true, true),
            SteamApiInitBoundary::DisabledByEnv
        );
        // Standalone ARM64 default (TUNIC without AURORA_ARM_GUEST_STEAMCLIENT opt-in):
        // clearly reports GuestOptInRequired instead of silently switching to official Steam.
        let tunic_default = diagnose_steam_api_init(true, true, false, true, false, true);
        assert_eq!(tunic_default, SteamApiInitBoundary::GuestOptInRequired);
        assert!(tunic_default.summary().contains("SteamAPI_Init()"));

        assert_eq!(
            diagnose_steam_api_init(true, true, true, false, false, true),
            SteamApiInitBoundary::GuestDllMissing
        );
        assert_eq!(
            diagnose_steam_api_init(true, true, true, true, false, false),
            SteamApiInitBoundary::PrefixPendingInit
        );
        assert_eq!(
            diagnose_steam_api_init(true, true, true, true, false, true),
            SteamApiInitBoundary::AuroraSteamclientReady
        );
    }

    #[test]
    fn official_steam_handoff_failure_classification_and_chinese_fallback_notice() {
        assert_eq!(
            classify_handoff_failure(None, 10.0, Some("Steam didn't start. Open Steam yourself, then press Play again.")),
            Some(HandoffFailureKind::SteamUnavailable)
        );
        assert_eq!(
            classify_handoff_failure(None, 10.0, Some("Steam is running but not signed in. Sign in to the Steam window, then press Play again.")),
            Some(HandoffFailureKind::NotSignedIn)
        );
        assert_eq!(
            classify_handoff_failure(None, 10.0, Some("Steam didn't start the game. Check the Steam window for a message.")),
            Some(HandoffFailureKind::LaunchFailed)
        );
        assert_eq!(
            classify_handoff_failure(None, 10.0, None),
            Some(HandoffFailureKind::LaunchFailed)
        );
        assert_eq!(
            classify_handoff_failure(Some(10.0), 12.5, None),
            Some(HandoffFailureKind::ImmediateCrash)
        );
        assert_eq!(classify_handoff_failure(Some(10.0), 25.0, None), None);

        let (title, body) = handoff_failure_notice_zh("TestGame", HandoffFailureKind::ImmediateCrash, None);
        assert!(title.contains("官方 Steam 启动失败"));
        assert!(title.contains("TestGame"));
        assert!(body.contains("立即闪退"));
        assert!(body.contains("已清除本次单次授权"));
        assert!(body.contains("恢复 Aurora 默认独立运行边界"));
        assert!(body.contains("重新弹出确认"));
    }

    #[test]
    fn g04_06_handoff_failure_notice_localized_output_and_sanitization() {
        for kind in [
            HandoffFailureKind::SteamUnavailable,
            HandoffFailureKind::NotSignedIn,
            HandoffFailureKind::ImmediateCrash,
            HandoffFailureKind::LaunchFailed,
        ] {
            let (title, body) = handoff_failure_notice("Hades\n\x07", kind, Some("  err\x00detail  "));
            assert!(title.contains("Hades"));
            assert!(!title.chars().any(char::is_control));
            assert!(!body.chars().any(char::is_control));
            assert!(body.contains("Returning focus to Aurora."));
            assert!(body.contains("Single-use authorization was cleared"));
            assert!(body.contains("(errdetail)"));
        }

        let (empty_title, empty_body) = handoff_failure_notice("   ", HandoffFailureKind::SteamUnavailable, Some("  \n "));
        assert_eq!(empty_title, "Official Steam handoff failed");
        assert!(empty_body.contains("Official Steam handoff did not start. Returning focus to Aurora."));
        assert!(!empty_body.contains("()"));
    }

    #[test]
    fn m33c_emulation_guard_retires_failed_pre_spawn_only_for_its_generation() {
        use device_emulation::{apply_for_scoped_launch, active_state_snapshot, DeviceEmulationPolicy, EMULATION_TEST_LOCK};
        let _serial = EMULATION_TEST_LOCK.lock().unwrap();
        const APP: AppId = 4_000_000_124;
        let policy = DeviceEmulationPolicy::native_odin3();
        let mut command = Command::new("m33c_fixture_never_spawned");
        let preflight = || -> Result<(), &'static str> {
            let _attempt = apply_for_scoped_launch(APP, &policy, "", &mut Command::new("unused"));
            assert_eq!(active_state_snapshot().active_game(), Some("app:4000000124"));
            let checked: Result<(), &'static str> = Err("synthetic selected installation changed");
            checked?;
            Ok(())
        };
        assert!(preflight().is_err());
        assert!(!active_state_snapshot().is_active());
        let older = apply_for_scoped_launch(APP, &policy, "", &mut command);
        let newer = apply_for_scoped_launch(APP, &policy, "", &mut command);
        drop(older);
        assert_eq!(active_state_snapshot().active_game(), Some("app:4000000124"));
        drop(newer);
        assert!(!active_state_snapshot().is_active());
    }

    #[test]
    fn device_emulation_env_injection_preserves_auto_hdr_and_graphics_vars() {
        use std::collections::BTreeMap;
        use std::ffi::OsStr;

        let mut cmd = Command::new("/not-run");
        cmd.env("DXVK_HDR", "1")
            .env("PROTON_ENABLE_HDR", "1")
            .env("ENABLE_HDR_WSI", "1")
            .env("WINE_ENABLE_HDR", "1")
            .env("VK_HDR_ENABLE", "1")
            .env("PROTON_USE_WINED3D", "1")
            .env("ENABLE_LSFG_VK", "1")
            .env("ENABLE_VELA", "1")
            .env("ODIN_NPU_ENABLE", "1")
            .env("SteamAppId", "553420")
            .env("SteamClientLaunch", "1");

        let mut state = device_emulation::DeviceEmulationState::new();
        let oled = device_emulation::DeviceEmulationPolicy::from_preset(
            device_emulation::DeviceEmulationPreset::SteamDeckOled,
        );
        let injected = state.apply_to_command("app:553420", &oled, "", &mut cmd);
        assert_eq!(injected.get(device_emulation::ENV_STEAM_DECK).map(String::as_str), Some("1"));
        assert_eq!(injected.get(device_emulation::ENV_STEAM_OS).map(String::as_str), Some("1"));
        assert_eq!(injected.get(device_emulation::ENV_STEAM_DECK_UPPER).map(String::as_str), Some("1"));
        assert_eq!(injected.get(device_emulation::ENV_SDL_BUTTON_LABELS).map(String::as_str), Some("0"));

        let envs: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        for (k, expected) in [
            ("DXVK_HDR", "1"),
            ("PROTON_ENABLE_HDR", "1"),
            ("ENABLE_HDR_WSI", "1"),
            ("WINE_ENABLE_HDR", "1"),
            ("VK_HDR_ENABLE", "1"),
            ("PROTON_USE_WINED3D", "1"),
            ("ENABLE_LSFG_VK", "1"),
            ("ENABLE_VELA", "1"),
            ("ODIN_NPU_ENABLE", "1"),
            ("SteamAppId", "553420"),
            ("SteamClientLaunch", "1"),
            ("SteamDeck", "1"),
            ("SteamOS", "1"),
            ("STEAM_DECK", "1"),
        ] {
            assert_eq!(
                envs.get(OsStr::new(k)).and_then(|v| v.as_deref()),
                Some(OsStr::new(expected)),
                "env var {k} mismatch"
            );
        }

        // User Launch Options override (`SteamDeck=0`) must never be clobbered.
        let mut user_cmd = Command::new("/not-run");
        user_cmd.env("DXVK_HDR", "1");
        let mut user_state = device_emulation::DeviceEmulationState::new();
        let user_injected = user_state.apply_to_command("app:553420", &oled, "SteamDeck=0 %command%", &mut user_cmd);
        assert!(!user_injected.contains_key(device_emulation::ENV_STEAM_DECK));
        assert_eq!(user_injected.get(device_emulation::ENV_STEAM_OS).map(String::as_str), Some("1"));

        // Post-exit cleanup removes injected emulation keys while preserving Auto-HDR & graphics vars.
        state.clear_from_command(&mut cmd);
        let after: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(after.get(OsStr::new("DXVK_HDR")).and_then(|v| v.as_deref()), Some(OsStr::new("1")));
        assert_eq!(after.get(OsStr::new("PROTON_ENABLE_HDR")).and_then(|v| v.as_deref()), Some(OsStr::new("1")));
        assert_eq!(after.get(OsStr::new("ENABLE_HDR_WSI")).and_then(|v| v.as_deref()), Some(OsStr::new("1")));
        assert_eq!(after.get(OsStr::new("SteamAppId")).and_then(|v| v.as_deref()), Some(OsStr::new("553420")));
        assert_eq!(after.get(OsStr::new("SteamDeck")).and_then(|v| v.as_deref()), None);
        assert_eq!(after.get(OsStr::new("SteamOS")).and_then(|v| v.as_deref()), None);
        assert_eq!(after.get(OsStr::new("STEAM_DECK")).and_then(|v| v.as_deref()), None);
    }

    #[test]
    fn proton_preflight_surfaces_actionable_errors_for_missing_or_corrupt_tools() {
        let dir = tempfile::tempdir().unwrap();
        let probe = proton_preflight::HostTranslationProbe::for_arm64_linux(
            vec![],
            dir.path().join("no-binfmt"),
        );
        let target_exe = dir.path().join("Game.exe");
        std::fs::write(&target_exe, b"MZ").unwrap();

        // Missing tool directory surfaces MissingToolDir without mutating Steam VDF.
        let missing_dir = dir.path().join("missing-proton");
        let err = preflight_proton_tool_with_probe(
            "proton_11-arm64",
            "Proton 11 ARM64",
            &missing_dir,
            &missing_dir.join("proton"),
            None,
            &target_exe,
            "",
            probe.clone(),
        )
        .unwrap_err();
        assert!(matches!(err, proton_preflight::ToolPreflightError::MissingToolDir { .. }));
        assert!(err.diagnostic_zh().contains("config.vdf"));

        // Existing tool directory with missing proton script surfaces MissingEntryBinary.
        let tool_dir = dir.path().join("proton-arm64");
        std::fs::create_dir_all(&tool_dir).unwrap();
        let script = tool_dir.join("proton");
        let err = preflight_proton_tool_with_probe(
            "proton_11-arm64",
            "Proton 11 ARM64",
            &tool_dir,
            &script,
            None,
            &target_exe,
            "",
            probe.clone(),
        )
        .unwrap_err();
        assert!(matches!(err, proton_preflight::ToolPreflightError::MissingEntryBinary { .. }));

        // Valid executable ARM64-native Proton passes preflight cleanly.
        std::fs::write(&script, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let report = preflight_proton_tool_with_probe(
            "proton_11-arm64",
            "Proton 11",
            &tool_dir,
            &script,
            None,
            &target_exe,
            "MANGOHUD=1 %command% -novid",
            probe,
        )
        .expect("valid ARM64 Proton tool must pass preflight");
        assert_eq!(report.tool_arch, proton_preflight::CompatToolArch::Arm64Native);
        assert_eq!(report.translation, proton_preflight::TranslationStatus::Arm64NativeTool);
    }

    #[test]
    fn device_emulation_per_game_persistence_is_isolated_in_aurora_json() {
        let dir = tempfile::tempdir().unwrap();
        let json_path = dir.path().join(device_emulation::STORE_FILE_NAME);
        let oled = device_emulation::DeviceEmulationPolicy::from_preset(
            device_emulation::DeviceEmulationPreset::SteamDeckOled,
        );
        let generic = device_emulation::DeviceEmulationPolicy::from_preset(
            device_emulation::DeviceEmulationPreset::GenericLinuxHandheld,
        );

        assert!(device_emulation::persist_policy_at(&json_path, 553420, oled.clone()).unwrap());
        assert!(device_emulation::persist_policy_at(&json_path, 1245620, generic.clone()).unwrap());
        assert_eq!(device_emulation::persisted_policy_at(&json_path, 553420), oled);
        assert_eq!(device_emulation::persisted_policy_at(&json_path, 1245620), generic);
        assert_eq!(
            device_emulation::persisted_policy_at(&json_path, 400),
            device_emulation::DeviceEmulationPolicy::native_odin3()
        );
    }

    #[test]
    fn saved_virtual_controller_face_layout_applies_sdl_labels_and_respects_user_launch_options() {
        let dir = tempfile::tempdir().unwrap();
        let vc_path = dir.path().join(crate::pads::virtual_controller_face::FILENAME);

        // Missing file yields None (strictly opt-in, no unexpected env mutation).
        assert_eq!(saved_face_layout_from_path(&vc_path, 553420), None);

        std::fs::write(
            &vc_path,
            r#"{
                "schema_version": 1,
                "global_face_layout": "NintendoABXY",
                "games": {
                    "400": { "target": "deck_uhid", "face_layout": "XboxABXY" },
                    "553420": { "target": "xbox_series", "face_layout": "NintendoABXY" }
                }
            }"#,
        )
        .unwrap();

        // Per-game override wins over global_face_layout; unconfigured game falls back to global.
        assert_eq!(
            saved_face_layout_from_path(&vc_path, 400),
            Some(device_emulation::FaceButtonLayout::Xbox)
        );
        assert_eq!(
            saved_face_layout_from_path(&vc_path, 553420),
            Some(device_emulation::FaceButtonLayout::Nintendo)
        );
        assert_eq!(
            saved_face_layout_from_path(&vc_path, 1091500),
            Some(device_emulation::FaceButtonLayout::Nintendo)
        );
        assert_eq!(saved_face_layout_from_path(&vc_path, 0), None);

        // NativeOdin3 + saved NintendoABXY emits SDL_GAMECONTROLLER_USE_BUTTON_LABELS=1 without Deck spoofing.
        let policy_nintendo = effective_emulation_policy_with_face_layout(
            device_emulation::DeviceEmulationPolicy::native_odin3(),
            saved_face_layout_from_path(&vc_path, 553420),
        );
        let env_n = policy_nintendo.resolve_env_for_launch_options("");
        assert_eq!(
            env_n.get(device_emulation::ENV_SDL_BUTTON_LABELS).map(String::as_str),
            Some("1")
        );
        assert!(!env_n.contains_key(device_emulation::ENV_STEAM_DECK));

        // Explicit user launch options override MUST win over saved face_layout.
        let env_user_override = policy_nintendo
            .resolve_env_for_launch_options("SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0 %command%");
        assert!(!env_user_override.contains_key(device_emulation::ENV_SDL_BUTTON_LABELS));

        let env_user_unset = policy_nintendo
            .resolve_env_for_launch_options("env -u SDL_GAMECONTROLLER_USE_BUTTON_LABELS %command%");
        assert!(!env_user_unset.contains_key(device_emulation::ENV_SDL_BUTTON_LABELS));

        // Explicit device-emulation.json face_layout is preserved over game_virtual_controllers.json.
        let explicit_xbox = device_emulation::DeviceEmulationPolicy::from_preset(
            device_emulation::DeviceEmulationPreset::SteamDeckOled,
        )
        .with_face_layout(device_emulation::FaceButtonLayout::Xbox);
        let merged = effective_emulation_policy_with_face_layout(
            explicit_xbox,
            saved_face_layout_from_path(&vc_path, 553420),
        );
        assert_eq!(merged.face_layout, Some(device_emulation::FaceButtonLayout::Xbox));
    }

    #[test]
    fn wrapper_invokes_armada_game_launch_detects_basename_and_paths() {
        assert!(wrapper_invokes_armada_game_launch(&["armada-game-launch".into()]));
        assert!(wrapper_invokes_armada_game_launch(&[
            "/usr/bin/env".into(),
            "DXVK_HDR=1".into(),
            "/usr/libexec/armada/armada-game-launch".into(),
        ]));
        assert!(!wrapper_invokes_armada_game_launch(&[]));
        assert!(!wrapper_invokes_armada_game_launch(&[
            "/usr/bin/armada-run".into(),
            "/usr/bin/vela-launch".into(),
        ]));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_non_proton_guest_resolution_staging_env_and_sdk64_shadowing() {
        use std::os::unix::fs::PermissionsExt;

        fn fake_elf64(machine: u16, e_type: u16, tag: &[u8]) -> Vec<u8> {
            let mut buf = vec![0u8; 64 + 56];
            buf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            buf[16..18].copy_from_slice(&e_type.to_le_bytes());
            buf[18..20].copy_from_slice(&machine.to_le_bytes());
            buf[20..24].copy_from_slice(&1u32.to_le_bytes());
            buf[32..40].copy_from_slice(&64u64.to_le_bytes());
            buf[52..54].copy_from_slice(&64u16.to_le_bytes());
            buf[54..56].copy_from_slice(&56u16.to_le_bytes());
            buf[56..58].copy_from_slice(&1u16.to_le_bytes());
            buf.extend_from_slice(tag);
            buf
        }

        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let game_dir = tmp.path().join("game");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(bin_dir.join("libexec/steamclient/aarch64")).unwrap();
        std::fs::create_dir_all(bin_dir.join("libexec/steamclient/x86_64")).unwrap();

        let arm_game = game_dir.join("game_arm64");
        let x64_game = game_dir.join("VVVVVV");
        std::fs::write(&arm_game, fake_elf64(183, 2, b"arm-exe")).unwrap();
        std::fs::write(&x64_game, fake_elf64(62, 2, b"x64-exe")).unwrap();

        let arm_so_src = bin_dir.join(runtime_config::LINUX_GUEST_SO_AARCH64);
        let x64_so_src = bin_dir.join(runtime_config::LINUX_GUEST_SO_X86_64);
        let arm_so_bytes = fake_elf64(183, 3, b"arm-so");
        let x64_so_bytes = fake_elf64(62, 3, b"x64-so");
        std::fs::write(&arm_so_src, &arm_so_bytes).unwrap();
        std::fs::write(&x64_so_src, &x64_so_bytes).unwrap();

        let mk_app = |exe: &str| OwnedApp {
            app_id: 70300,
            name: "VVVVVV".into(),
            launch: vec![model::LaunchOption {
                executable: exe.into(),
                os_list: "linux".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let arm_plan = linux::plan_at(&mk_app("game_arm64"), &game_dir, None, None, None).unwrap();
        let x64_plan = linux::plan_at(&mk_app("VVVVVV"), &game_dir, None, None, None).unwrap();
        assert!(!arm_plan.uses_proton());
        assert!(!x64_plan.uses_proton());

        let resolve_linux = |kind| runtime_config::verified_linux_guest_so_in(&bin_dir, kind);
        let never_windows = |_: bool| -> Option<PathBuf> {
            panic!("non-Proton Linux plan must never resolve Windows PE guest DLLs")
        };

        // Matching NativeArm64 and LinuxX86_64ViaFex resolve to their validated ELF64 .so.
        assert_eq!(
            linux::client_dll_with_linux(&arm_plan, &game_dir, None, never_windows, resolve_linux),
            Some(arm_so_src.clone())
        );
        assert_eq!(
            linux::client_dll_with_linux(&x64_plan, &game_dir, None, never_windows, resolve_linux),
            Some(x64_so_src.clone())
        );
        // Opt-out via STEAMINRUST_PROTON_CLIENT=0 returns None.
        assert_eq!(
            linux::client_dll_with_linux(
                &x64_plan,
                &game_dir,
                Some(std::ffi::OsStr::new("0")),
                never_windows,
                resolve_linux,
            ),
            None
        );

        // Wrong-arch or missing Linux guest .so returns None (fallback to NoSteam).
        std::fs::write(&x64_so_src, &arm_so_bytes).unwrap();
        assert_eq!(
            linux::client_dll_with_linux(&x64_plan, &game_dir, None, never_windows, resolve_linux),
            None
        );
        std::fs::write(&x64_so_src, &x64_so_bytes).unwrap();

        // Staging writes 0o755 regular ELF under data_dir/linux-steamclient/{aarch64,x86_64}/steamclient.so.
        let staged_x64 = linux::stage_linux_guest_so_in(
            &data_dir,
            runtime_config::BinaryKind::LinuxX86_64ViaFex,
            &x64_so_src,
        )
        .unwrap();
        assert_eq!(staged_x64, data_dir.join("linux-steamclient/x86_64/steamclient.so"));
        assert_eq!(std::fs::read(&staged_x64).unwrap(), x64_so_bytes);
        assert_eq!(std::fs::metadata(&staged_x64).unwrap().permissions().mode() & 0o777, 0o755);
        // Re-staging when already up-to-date succeeds.
        assert_eq!(
            linux::stage_linux_guest_so_in(
                &data_dir,
                runtime_config::BinaryKind::LinuxX86_64ViaFex,
                &x64_so_src,
            )
            .unwrap(),
            staged_x64
        );

        // Non-Proton Linux env sets LD_LIBRARY_PATH + STEAM_CLIENT_PATH + valid STEAMINRUST_IPC,
        // and never sets WINEDLLOVERRIDES or PROTON_DISABLE_LSTEAMCLIENT.
        let mut cmd = Command::new(&x64_game);
        let ipc = "tcp:127.0.0.1:41234/41235|tok";
        cmd.env(crate::ipc::protocol::ENV_IPC, strip_ipc_overlay_port(ipc));
        linux::apply_linux_guest_env(&mut cmd, &staged_x64);
        let envs: std::collections::BTreeMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("STEAM_CLIENT_PATH").map(String::as_str), Some(staged_x64.to_str().unwrap()));
        assert!(envs.get("LD_LIBRARY_PATH").unwrap().starts_with(staged_x64.parent().unwrap().to_str().unwrap()));
        assert_eq!(envs.get(crate::ipc::protocol::ENV_IPC).map(String::as_str), Some("tcp:127.0.0.1:41234|tok"));
        assert!(!envs.contains_key("WINEDLLOVERRIDES"));
        assert!(!envs.contains_key("PROTON_DISABLE_LSTEAMCLIENT"));

        // When host ~/.steam/sdk64/steamclient.so does not exist, command is not wrapped.
        let missing_sdk64 = tmp.path().join("home/.steam/sdk64/steamclient.so");
        let fake_bwrap = tmp.path().join("bwrap");
        std::fs::write(&fake_bwrap, b"#!/bin/sh\n").unwrap();
        let unwrapped = linux::maybe_shadow_steam_sdk64_with(
            Command::new(&x64_game),
            &staged_x64,
            &missing_sdk64,
            Some(&fake_bwrap),
        );
        assert_eq!(unwrapped.get_program(), x64_game.as_os_str());

        // When host ~/.steam/sdk64/steamclient.so exists, bwrap --ro-bind shadows it without mutating disk.
        std::fs::create_dir_all(missing_sdk64.parent().unwrap()).unwrap();
        std::fs::write(&missing_sdk64, b"official-valve-steamclient").unwrap();
        let wrapped = linux::maybe_shadow_steam_sdk64_with(
            Command::new(&x64_game),
            &staged_x64,
            &missing_sdk64,
            Some(&fake_bwrap),
        );
        assert_eq!(wrapped.get_program(), fake_bwrap.as_os_str());
        let args: Vec<String> = wrapped.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            vec![
                "--dev-bind",
                "/",
                "/",
                "--ro-bind",
                staged_x64.to_str().unwrap(),
                missing_sdk64.to_str().unwrap(),
                "--",
                x64_game.to_str().unwrap(),
            ]
        );
        assert_eq!(std::fs::read(&missing_sdk64).unwrap(), b"official-valve-steamclient");

        // When host ~/.steam/sdk64/steamclient.so is a dangling symlink, skip bwrap without mutating disk.
        let dangling_sdk64 = tmp.path().join("home/.steam/sdk64/dangling_steamclient.so");
        let missing_target = tmp.path().join("home/.steam/sdk64/does-not-exist.so");
        std::os::unix::fs::symlink(&missing_target, &dangling_sdk64).unwrap();
        assert!(std::fs::symlink_metadata(&dangling_sdk64).is_ok());
        assert!(std::fs::metadata(&dangling_sdk64).is_err());
        let dangling_cmd = linux::maybe_shadow_steam_sdk64_with(
            Command::new(&x64_game),
            &staged_x64,
            &dangling_sdk64,
            Some(&fake_bwrap),
        );
        assert_eq!(dangling_cmd.get_program(), x64_game.as_os_str());
        assert!(std::fs::symlink_metadata(&dangling_sdk64).unwrap().file_type().is_symlink());

        // When host ~/.steam/sdk64/steamclient.so is a valid symlink to a regular file, bwrap shadows it safely.
        let valid_link_sdk64 = tmp.path().join("home/.steam/sdk64/valid_link_steamclient.so");
        std::os::unix::fs::symlink(&missing_sdk64, &valid_link_sdk64).unwrap();
        let valid_link_cmd = linux::maybe_shadow_steam_sdk64_with(
            Command::new(&x64_game),
            &staged_x64,
            &valid_link_sdk64,
            Some(&fake_bwrap),
        );
        assert_eq!(valid_link_cmd.get_program(), fake_bwrap.as_os_str());

        // .sh wrapper plans resolve their underlying ELF64 arch and stage the matching steamclient.so.
        let sh_dir = tmp.path().join("sh-game");
        std::fs::create_dir_all(sh_dir.join("x86_64")).unwrap();
        std::fs::write(sh_dir.join("x86_64/VVVVVV"), fake_elf64(62, 3, b"sh-x64")).unwrap();
        std::fs::write(sh_dir.join("VVVVVV.sh"), b"#!/bin/sh\nexec ./x86_64/VVVVVV \"$@\"\n").unwrap();
        let sh_plan = linux::plan_at(&mk_app("VVVVVV.sh"), &sh_dir, None, None, None).unwrap();
        assert!(!sh_plan.uses_proton());
        assert_eq!(
            linux::client_dll_with_linux(&sh_plan, &sh_dir, None, never_windows, resolve_linux),
            Some(x64_so_src.clone())
        );

        let sh_arm_dir = tmp.path().join("sh-arm-game");
        std::fs::create_dir_all(sh_arm_dir.join("aarch64")).unwrap();
        std::fs::write(sh_arm_dir.join("aarch64/runner"), fake_elf64(183, 3, b"sh-arm")).unwrap();
        std::fs::write(sh_arm_dir.join("run.sh"), b"#!/bin/sh\nexec ./aarch64/runner \"$@\"\n").unwrap();
        let sh_arm_plan = linux::plan_at(&mk_app("run.sh"), &sh_arm_dir, None, None, None).unwrap();
        assert!(!sh_arm_plan.uses_proton());
        assert_eq!(
            linux::client_dll_with_linux(&sh_arm_plan, &sh_arm_dir, None, never_windows, resolve_linux),
            Some(arm_so_src.clone())
        );
    }

    #[test]
    fn verified_launch_projection_is_child_local_and_keeps_argument_boundaries() {
        use odin_wrapper::{ComposedLaunch, checked_composition};
        let selected = GamePluginWrappers {
            armada_control: true, lsfg_vk: true, mangohud: true, ..Default::default()
        };
        let spec = selected.spec().unwrap();
        let options = r#"DXVK_HDR=1 mangohud lsfg-vk armada-run mangohud %command% --save "one two""#;
        let allowed = |p: &str| matches!(p, "/usr/bin/armada-run" | "/usr/bin/lsfg-vk" | "/usr/bin/mangohud");
        for shortcut in [false, true] {
            let plan = ComposedLaunch::from(checked_composition(options, &spec, shortcut, true, allowed, || false).unwrap());
            assert_eq!(plan.wrapper, ["/usr/bin/armada-run", "/usr/bin/lsfg-vk", "/usr/bin/mangohud"]);
            let again = checked_composition(&plan.to_launch_options(), &spec, shortcut, true, allowed, || false).unwrap();
            assert_eq!(ComposedLaunch::from(again), plan);
            let mut child = Command::new("/fixture/my game");
            child.args(&plan.args);
            let first = plan.wrap_child(child, "one", true);
            assert_eq!(first.get_program(), "/usr/bin/armada-run");
            assert_eq!(first.get_args().collect::<Vec<_>>(), ["/usr/bin/lsfg-vk", "/usr/bin/mangohud", "/fixture/my game", "--save", "one two"]);
            assert!(first.get_envs().any(|(k, v)| k == "DXVK_HDR" && v == Some(std::ffi::OsStr::new("1"))));
            drop(first);
            let next = ComposedLaunch::default().wrap_child(Command::new("/fixture/other game"), "two", true);
            assert_eq!(next.get_program(), "/fixture/other game");
            // Removing the login marker is an explicit child-local entry, not
            // a leaked game override. Presence of any assigned value is a leak.
            assert!(next.get_envs().all(|(_, value)| value.is_none()));
            assert!(checked_composition(options, &spec, shortcut, true, |_| false, || false).is_err());
            let conflict = checked_composition("ENABLE_VELA=1 %command%", &spec, shortcut, true, allowed, || false).unwrap_err();
            assert!(conflict.contains("LSFG-VK/SGSR") && conflict.contains("Vela"));
        }
        assert!(GamePluginWrappers { lsfg_vk: true, vela: true, ..Default::default() }.spec().is_err());
        assert!(GamePluginWrappers { mangohud_dlsym: true, ..Default::default() }.spec().is_err());
    }

    #[test]
    fn w35_vela_options_roundtrip_with_empty_and_quoted_operands_for_both_routes() {
        use odin_wrapper::{ComposedLaunch, checked_composition};
        let options = r#"DXVK_HDR=1 mangohud vela armada-run vela %command% "" 'save "slot 1"' "a b""#;
        let spec = GamePluginWrappers {
            vela: true, armada_control: true, mangohud: true, ..Default::default()
        }.spec().unwrap();
        let allowed = |p: &str| matches!(p, "/usr/bin/armada-run" | "/usr/bin/vela" | "/usr/bin/mangohud");
        for shortcut in [false, true] {
            let first = ComposedLaunch::from(checked_composition(options, &spec, shortcut, true, allowed, || false).unwrap());
            assert_eq!(first.wrapper, ["/usr/bin/armada-run", "/usr/bin/vela", "/usr/bin/mangohud"]);
            assert_eq!(first.args, ["", r#"save "slot 1""#, "a b"]);
            let second = checked_composition(&first.to_launch_options(), &spec, shortcut, true, allowed, || false).unwrap();
            assert_eq!(ComposedLaunch::from(second), first);
            assert!(checked_composition("ENABLE_VELA=0 %command%", &spec, shortcut, true, allowed, || false).is_err());
        }
    }

    #[test]
    fn w35_replaced_volume_is_an_actionable_local_error() {
        let d = diagnose_ordinary_launch_error(SELECTED_LIBRARY_CHANGED);
        assert_eq!(d.fault, runtime_config::OrdinaryLaunchFault::UnmountedLibraryOrManifest);
        assert!(d.recovery.contains("same SD card"));
        assert!(!d.should_request_steam_handoff && !d.may_start_steam_or_host && !d.mutates_steam_vdf);
    }

    #[cfg(not(windows))]
    #[test]
    fn w35_missing_tool_folder_or_media_does_not_select_official_for_an_arm_launch() {
        for reason in [odin_launch::MISSING_TOOL, "The game working folder is unavailable. Verify the game files.", odin_launch::LIBRARY] {
            for official_preference in [false, true] {
                let result = linux_non_host_mode(Err(reason.into()), Path::new("."), true, official_preference, None,
                    |_| panic!("a failed plan must not resolve a client"));
                assert_eq!(result.as_ref().err().map(String::as_str), Some(reason));
                assert!(!runtime_config::should_request_steam_handoff_for_mode(&result));
                let d = diagnose_ordinary_launch_error(reason);
                assert!(!d.recovery.is_empty() && !d.should_request_steam_handoff && !d.may_start_steam_or_host);
            }
        }
    }

    #[test]
    fn shortcut_opaque_operands_are_not_requests_and_explicit_conflicts_stop_launch() {
        use odin_wrapper::{PluginLaunchSpec, checked_composition};
        let spec = PluginLaunchSpec::default();
        let original = r#""/fixture/My Wrapper" lsfg-vk vela %command% "save 1""#;
        let parsed = checked_composition(original, &spec, true, false, |_| false, || false).unwrap();
        assert_eq!(parsed, UserOptions::parse(original));
        assert!(checked_composition(original, &spec, false, false, |_| true, || false).is_err());
        let disabled = "MANGOHUD=0 mangohud %command%";
        assert!(checked_composition(disabled, &spec, true, false, |_| true, || false).unwrap_err().contains("MANGOHUD"));
    }

    #[test]
    fn re1_odin_scope_graphics_keeps_disable_lsfg_sgsr_unless_explicitly_enabled() {
        use std::ffi::OsStr;

        // Default launch without frame-gen/SGSR MUST keep DISABLE_LSFG_SGSR=1
        // even when AURORA_ODIN_GAME_LSFG=unset or absent (blocking enable_environment:null leak).
        for inherited in [None, Some(OsStr::new("unset")), Some(OsStr::new("set:1"))] {
            let mut cmd = Command::new("/inert/game");
            odin_scope_graphics(&mut cmd, inherited);
            let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
            assert_eq!(env.get(OsStr::new("DISABLE_LSFG_SGSR")), Some(&Some(OsStr::new("1"))));
            assert_eq!(env.get(OsStr::new("AURORA_ODIN_GAME_LSFG")), Some(&None));
        }

        // Explicit pre-session login override (set:0 / set:custom) is respected.
        let mut cmd = Command::new("/inert/game");
        odin_scope_graphics(&mut cmd, Some(OsStr::new("set:0")));
        assert!(cmd.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v == Some(OsStr::new("0"))));

        // Explicit per-game frame-gen/SGSR opt-in removes DISABLE_LSFG_SGSR.
        let mut via_wrapper = Command::new("/usr/bin/lsfg-vk");
        via_wrapper.arg("/inert/game");
        odin_scope_graphics(&mut via_wrapper, Some(OsStr::new("unset")));
        assert!(via_wrapper.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v.is_none()));

        let mut via_nested_wrapper = Command::new("/usr/bin/armada-run");
        via_nested_wrapper.args(["/usr/bin/lsfg-vk", "/inert/game"]);
        odin_scope_graphics(&mut via_nested_wrapper, Some(OsStr::new("unset")));
        assert!(via_nested_wrapper.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v.is_none()));

        for (key, val) in [
            ("ENABLE_LSFG_VK", "1"),
            ("ENABLE_LSFG", "true"),
            ("ENABLE_SGSR", "1"),
            ("LSFG_PROCESS", "mygame"),
            ("LSFG_MULTIPLIER", "2"),
            ("DISABLE_LSFG_VK", "0"),
        ] {
            let mut cmd = Command::new("/inert/game");
            cmd.env(key, val);
            odin_scope_graphics(&mut cmd, Some(OsStr::new("unset")));
            assert!(
                cmd.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v.is_none()),
                "{key}={val} should unblock DISABLE_LSFG_SGSR"
            );
        }

        // Explicit per-game DISABLE_LSFG_SGSR=0 or DISABLE_LSFG_SGSR=1 always wins.
        for explicit in ["0", "1", ""] {
            let mut cmd = Command::new("/inert/game");
            cmd.env("DISABLE_LSFG_SGSR", explicit);
            odin_scope_graphics(&mut cmd, Some(OsStr::new("unset")));
            assert!(cmd.get_envs().any(|(k, v)| k == "DISABLE_LSFG_SGSR" && v == Some(OsStr::new(explicit))));
        }
    }

    #[test]
    fn re1_default_sdl_minimize_on_focus_loss_zero_respects_user_overrides() {
        use std::ffi::{OsStr, OsString};

        // Default launch injects SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS=0.
        let opts = UserOptions::default();
        let mut cmd = Command::new("/inert/game");
        apply_default_sdl_focus_loss_env(&mut cmd, &opts, |_| None);
        assert!(
            cmd.get_envs().any(|(k, v)| k == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS && v == Some(OsStr::new("0")))
        );

        // User explicit Launch Options value is preserved.
        let opts = UserOptions::parse("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS=1 %command%");
        let mut cmd = opts.wrap(Command::new("/inert/game"));
        apply_default_sdl_focus_loss_env(&mut cmd, &opts, |_| None);
        assert!(
            cmd.get_envs().any(|(k, v)| k == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS && v == Some(OsStr::new("1")))
        );

        // User explicit wrapper assignment or unset is preserved.
        for raw in [
            "/usr/bin/env -- SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS=1 %command%",
            "/usr/bin/env -u SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS %command%",
        ] {
            let opts = UserOptions::parse(raw);
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            apply_default_sdl_focus_loss_env(&mut cmd, &opts, |_| None);
            assert!(
                !cmd.get_envs().any(|(k, _)| k == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS),
                "{raw} should not be overwritten"
            );
        }

        // Inherited user env is preserved untouched.
        let mut cmd = Command::new("/inert/game");
        apply_default_sdl_focus_loss_env(&mut cmd, &UserOptions::default(), |k| {
            (k == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS).then(|| OsString::from("1"))
        });
        assert!(!cmd.get_envs().any(|(k, _)| k == ENV_SDL_MINIMIZE_ON_FOCUS_LOSS));
    }

    #[test]
    fn p04b_lepton_armada_commandline_and_non_windows_compat_pin() {
        use std::ffi::OsStr;

        // 1. Non-Windows shortcut (e.g. .apk) with explicit compat tool does NOT skip wrapping.
        assert_eq!(non_steam_shortcut_compat_pin(false, Some("lepton_armada")), Ok(Some(Some("lepton_armada"))));
        assert_eq!(non_steam_shortcut_compat_pin(false, Some(DEFAULT_PROTON)), Ok(Some(None)));
        assert_eq!(non_steam_shortcut_compat_pin(false, Some(NATIVE)), Ok(None));
        assert_eq!(non_steam_shortcut_compat_pin(false, None), Ok(None));
        assert_eq!(non_steam_shortcut_compat_pin(false, Some("   ")), Ok(None));

        // Windows shortcut behavior stays unchanged.
        assert_eq!(non_steam_shortcut_compat_pin(true, None), Ok(Some(None)));
        assert_eq!(non_steam_shortcut_compat_pin(true, Some(DEFAULT_PROTON)), Ok(Some(None)));
        assert_eq!(non_steam_shortcut_compat_pin(true, Some("GE-Proton11")), Ok(Some(Some("GE-Proton11"))));
        assert!(non_steam_shortcut_compat_pin(true, Some(NATIVE)).is_err());

        // 2. Real CompatTool with `compatibilitytool.vdf` `"commandline" "/lepton --android %verb%"`
        //    expands `%verb%` -> `waitforexitandrun` in exact template position.
        let dir = tempfile::tempdir().unwrap();
        let lepton_dir = dir.path().join("lepton_armada");
        std::fs::create_dir_all(&lepton_dir).unwrap();
        let lepton_bin = lepton_dir.join("lepton");
        std::fs::write(&lepton_bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            lepton_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools"
{
  "compat_tools"
  {
    "lepton_armada"
    {
      "install_path" "."
      "display_name" "Lepton (Armada)"
      "from_oslist" "android"
      "to_oslist" "linux"
      "commandline" "/lepton --android %verb%"
    }
  }
}
"#,
        )
        .unwrap();

        let lepton = local::compat::CompatTool {
            app_id: None,
            name: "lepton_armada".into(),
            display: "Lepton (Armada)".into(),
            dir: lepton_dir.clone(),
            runtime_app: None,
        };
        let apk = dir.path().join("game.apk");
        assert!(lepton_apk_needs_wayland_alias(Some("lepton_armada"), &lepton, &apk));
        assert!(!lepton_apk_needs_wayland_alias(None, &lepton, &apk));
        assert!(!lepton_apk_needs_wayland_alias(Some(DEFAULT_PROTON), &lepton, &apk));
        assert!(!lepton_apk_needs_wayland_alias(Some("Lepton (Armada)"), &lepton, &apk));
        assert!(!lepton_apk_needs_wayland_alias(Some("lepton_armada"), &lepton, Path::new("game.exe")));
        let other = local::compat::CompatTool {
            app_id: None, name: "other_android".into(), display: "other Android".into(),
            dir: lepton_dir.clone(), runtime_app: None,
        };
        assert!(!lepton_apk_needs_wayland_alias(Some("other_android"), &other, &apk));
        assert!(!lepton_apk_needs_wayland_alias(Some("lepton_armada"), &other, &apk));
        let cmd = build_compat_tool_command(
            &lepton,
            None,
            "waitforexitandrun",
            &apk,
            &["--fullscreen".into()],
        );
        assert_eq!(cmd.get_program(), lepton_bin.as_os_str());
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            vec![
                OsStr::new("--android"),
                OsStr::new("waitforexitandrun"),
                apk.as_os_str(),
                OsStr::new("--fullscreen"),
            ]
        );

        // 3. `toolmanifest.vdf` template with runtime entry point wraps cleanly too.
        let manifest_dir = dir.path().join("custom_manifest_tool");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        let runner = manifest_dir.join("runner");
        std::fs::write(&runner, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            manifest_dir.join("toolmanifest.vdf"),
            r#""manifest"
{
  "version" "2"
  "commandline" "/runner --mode=android %verb% --after"
}
"#,
        )
        .unwrap();
        let manifest_tool = local::compat::CompatTool {
            app_id: None,
            name: "custom_manifest_tool".into(),
            display: "Custom Manifest Tool".into(),
            dir: manifest_dir,
            runtime_app: Some(4_185_400),
        };
        let runtime_entry = dir.path().join("_v2-entry-point");
        let wrapped = build_compat_tool_command(
            &manifest_tool,
            Some(&runtime_entry),
            "waitforexitandrun",
            &apk,
            &[],
        );
        assert_eq!(wrapped.get_program(), runtime_entry.as_os_str());
        assert_eq!(
            wrapped.get_args().collect::<Vec<_>>(),
            vec![
                OsStr::new("--verb=waitforexitandrun"),
                OsStr::new("--"),
                runner.as_os_str(),
                OsStr::new("--mode=android"),
                OsStr::new("waitforexitandrun"),
                OsStr::new("--after"),
                apk.as_os_str(),
            ]
        );

        // 4. Classic Proton without explicit `commandline` still falls back to `["waitforexitandrun", exe, ...]`.
        let proton_dir = dir.path().join("classic_proton");
        std::fs::create_dir_all(&proton_dir).unwrap();
        let proton_bin = proton_dir.join("proton");
        std::fs::write(&proton_bin, b"#!/usr/bin/env python3\n").unwrap();
        let proton = local::compat::CompatTool {
            app_id: None,
            name: "classic_proton".into(),
            display: "Classic Proton".into(),
            dir: proton_dir,
            runtime_app: None,
        };
        let exe = dir.path().join("game.exe");
        let pcmd = build_compat_tool_command(
            &proton,
            None,
            "waitforexitandrun",
            &exe,
            &["-novid".into()],
        );
        assert_eq!(pcmd.get_program(), proton_bin.as_os_str());
        assert_eq!(
            pcmd.get_args().collect::<Vec<_>>(),
            vec![
                OsStr::new("waitforexitandrun"),
                exe.as_os_str(),
                OsStr::new("-novid"),
            ]
        );
    }
}

/// Prints how a game would start on this machine, without starting it:
/// `cargo test -p client --release launch::dry_run -- --ignored --nocapture`
/// (STEAMINRUST_DRY_APP / _EXE / _DIR pick the game; defaults to Microsoft
/// Flight Simulator 2020, a Windows-only game).
#[cfg(all(test, not(windows)))]
mod dry_run {
    #[test]
    #[ignore]
    fn dry_run() {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let app_id: model::AppId = env("STEAMINRUST_DRY_APP", "1250410").parse().unwrap();
        let exe = env("STEAMINRUST_DRY_EXE", "FlightSimulator.exe");
        let dir = std::path::PathBuf::from(env("STEAMINRUST_DRY_DIR", &format!("{}/.local/share/Steam/steamapps/common/MicrosoftFlightSimulator", std::env::var("HOME").unwrap())));
        let app = model::OwnedApp {
            app_id,
            name: "dry run".into(),
            launch: vec![model::LaunchOption { executable: exe, os_list: "windows".into(), ..Default::default() }],
            ..Default::default()
        };
        println!("mode: {:?}", super::mode(&app, &dir));
        let (cmd, _) = super::command(&app, &dir, &super::UserOptions::default(), &[], 0, "").expect("a command");
        println!("program: {}", cmd.get_program().to_string_lossy());
        println!("args: {:?}", cmd.get_args().collect::<Vec<_>>());
        println!("cwd: {:?}", cmd.get_current_dir());
        for (k, v) in cmd.get_envs() {
            println!("env {}={}", k.to_string_lossy(), v.map(|v| v.to_string_lossy().into_owned()).unwrap_or_default());
        }
    }
}
