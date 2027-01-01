//! Installing and updating games: picks depots, gets keys and manifests
//! through the CM connection, then hands the transfer to the `depot` crate.

use model::{AppId, DownloadPhase, DownloadStatus, OwnedApp};
use net::{Connection, emsg, eresult};
use proto::*;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod odin;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod lepton;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use lepton::repair_lepton_rootfs;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use vdf::parse as parse_lepton_library_catalog;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub mod auto_guard;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod held;

mod failure;
pub(crate) use failure::Failure;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) mod schedule;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub use schedule::{AutomaticUpdateBook, AutomaticUpdateIntent, HeldReopening, HeldReopeningPhase};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallRequest {
    pub app_id: AppId,
    /// Library folder (the one that contains `steamapps`).
    pub library: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(default)]
    pub target: Option<odin::Target>,
    /// Steam install root (for `depotcache`).
    pub steam_root: PathBuf,
    pub branch: String,
    /// Steam language name, e.g. "english", "russian".
    pub language: String,
    pub skip_dlc: Vec<AppId>,
    /// DLC the user turned on after installing: added on this update.
    #[serde(default)]
    pub add_dlc: Vec<AppId>,
    /// Which build to download: "windows" or "linux". Empty: keep what's
    /// installed (updates), else Windows.
    #[serde(default)]
    pub platform: String,
}

/// Ephemeral session-only review stage for an active frozen DLC or language
/// worker. Never serialized to disk and never authorizes resume after exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrozenWorkerStage {
    /// Preparing and verifying the frozen target within the bounded review
    /// window before actor acceptance. Pausing here cannot promise recovery.
    ReviewPending,
    /// Accepted by the actor for this session only; never persisted across exit.
    Accepted,
}

/// Whether pausing an active worker can promise a resumable pause. Unaccepted
/// frozen review jobs expire at their bounded review deadline instead of
/// becoming an ordinary resumable pause.
pub const fn frozen_preparing_pause_allowed(stage: Option<FrozenWorkerStage>) -> bool {
    !matches!(stage, Some(FrozenWorkerStage::ReviewPending))
}

/// Typed UI projection for whether current download work can resume on next
/// launch. Derived strictly from the active worker/receipt and durable save
/// confirmation; never guesses from an AppId or raw active row alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitDownloadContinuity {
    /// Frozen DLC/language job still in its unaccepted preparing/review window.
    /// Exiting stops it and it will not resume on next launch.
    FrozenReviewPending,
    /// Frozen DLC/language job accepted for this session only; excluded from
    /// durable queue persistence, so exiting stops it without auto-resume.
    FrozenAccepted,
    /// Ordinary download/queue with confirmed durable persistence.
    PersistedOrdinary,
    /// Continuity cannot be confirmed (unsaved/unreadable queue, unconfirmed
    /// split snapshot, local verification, or no persistence receipt).
    Unknown,
}

/// Observed session/held inputs used to derive [`ExitDownloadContinuity`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExitContinuityInput {
    pub authenticated: bool,
    pub has_active_or_queued: bool,
    pub has_verifying: bool,
    pub worker: Option<(AppId, u64)>,
    pub worker_frozen: Option<FrozenWorkerStage>,
    pub worker_persisted: bool,
    pub has_unmatched_active_row: bool,
    pub has_queued: bool,
    pub queue_persisted: bool,
    pub persistence_unsaved: bool,
    pub persistence_unreadable: bool,
}

/// Project exit continuity strictly from verified worker/persistence receipts.
pub fn project_exit_continuity(input: ExitContinuityInput) -> ExitDownloadContinuity {
    if !input.authenticated || !input.has_active_or_queued {
        return ExitDownloadContinuity::Unknown;
    }
    if let (Some((app, job)), Some(stage)) = (input.worker, input.worker_frozen) {
        if app != 0 && job != 0 {
            return match stage {
                FrozenWorkerStage::ReviewPending => ExitDownloadContinuity::FrozenReviewPending,
                FrozenWorkerStage::Accepted => ExitDownloadContinuity::FrozenAccepted,
            };
        }
        return ExitDownloadContinuity::Unknown;
    }
    if input.persistence_unsaved
        || input.persistence_unreadable
        || input.has_verifying
        || input.has_unmatched_active_row
    {
        return ExitDownloadContinuity::Unknown;
    }
    let worker_ok = match input.worker {
        Some((app, job)) => app != 0 && job != 0 && input.worker_persisted,
        None => true,
    };
    let queue_ok = !input.has_queued || input.queue_persisted;
    if (input.worker.is_some() || input.has_queued) && worker_ok && queue_ok {
        ExitDownloadContinuity::PersistedOrdinary
    } else {
        ExitDownloadContinuity::Unknown
    }
}

/// Ephemeral, read-only status of an explicit free-runtime license request.
/// Never persisted to disk, never proves ownership, and never authorizes a
/// second free-license request or automatic held-row recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeToolLicenseState {
    /// Free-only request was acknowledged; still waiting for an independent
    /// license-list / membership receipt.
    AwaitingMembership,
    /// Steam refused or did not grant the free-only request.
    Refused,
    /// No independent membership receipt arrived within the bounded wait
    /// (or the free-only request timed out).
    TimedOut,
    /// Outcome could not be confirmed (e.g. transport error or disconnect).
    Unknown,
}

/// Owner/login/row-scoped free-runtime license projection. Ephemeral only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreeToolLicenseProjection {
    pub owner: model::SteamId,
    pub login_epoch: u64,
    pub app_id: AppId,
    /// `Some(row_id)` when bound to a retired held row; `None` while still
    /// queued and awaiting an independent membership receipt.
    pub row_id: Option<u64>,
    pub state: FreeToolLicenseState,
}

impl FreeToolLicenseProjection {
    pub fn matches_scope(
        self,
        owner: model::SteamId,
        login_epoch: u64,
        app_id: AppId,
        row_id: Option<u64>,
    ) -> bool {
        owner != 0
            && login_epoch != 0
            && app_id != 0
            && self.owner == owner
            && self.login_epoch == login_epoch
            && self.app_id == app_id
            && match (self.row_id, row_id) {
                (Some(expected), Some(actual)) => expected != 0 && expected == actual,
                (None, None) => true,
                _ => false,
            }
    }
}

/// Reviewed DLC intent, not a receipt. Source manifests are the currently
/// installed baseline from one ACF snapshot. The request and separately
/// captured target manifests identify the proposed installation.
#[derive(Clone)]
pub struct FrozenDlcPlan {
    pub owner: model::SteamId,
    pub login_epoch: u64,
    pub ticket: u64,
    pub app_id: AppId,
    pub request: InstallRequest,
    pub installed_build: u64,
    pub depot_manifests: Vec<(u32, u64)>,
    /// Exact target set resolved from the authorized catalog for this request.
    pub target_manifests: Vec<(u32, u64)>,
}

impl std::fmt::Debug for FrozenDlcPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrozenDlcPlan").field("app_id", &self.app_id)
            .field("ticket", &self.ticket).finish_non_exhaustive()
    }
}

const MAX_FROZEN_DLC_ENTRIES: usize = 4096;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const MAX_FROZEN_DLC_ACF: u64 = 4 * 1024 * 1024;

fn strict_depot_manifests(values: &[(u32, u64)]) -> Option<BTreeMap<u32, u64>> {
    if values.is_empty() || values.len() > MAX_FROZEN_DLC_ENTRIES { return None; }
    let mut out = BTreeMap::new();
    for &(depot, manifest) in values {
        if depot == 0 || manifest == 0 || out.insert(depot, manifest).is_some() { return None; }
    }
    Some(out)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn frozen_acf_matches(text: &str, app: AppId, build: u64, expected: &[(u32, u64)]) -> bool {
    let Ok(doc) = vdf::parse(text) else { return false };
    let Some(state) = doc.path(&["AppState"]) else { return false };
    if state.u64("appid") != Some(u64::from(app)) || state.u64("buildid") != Some(build) { return false; }
    let Some(depots) = doc.path(&["AppState", "InstalledDepots"]) else { return false };
    let mut found = Vec::new();
    for (id, entry) in depots.iter() {
        if found.len() == MAX_FROZEN_DLC_ENTRIES { return false; }
        let Ok(id) = id.parse::<u32>() else { return false };
        let Some(manifest) = entry.as_obj().and_then(|obj| obj.u64("manifest")) else { return false };
        found.push((id, manifest));
    }
    strict_depot_manifests(expected).is_some_and(|expected|
        strict_depot_manifests(&found).is_some_and(|found| expected == found))
}

impl FrozenDlcPlan {
    /// Shape only. Actor authorization, a one-use ticket, current target
    /// release and real queue admission are separate prerequisites.
    pub fn is_well_formed(&self) -> bool {
        let req = &self.request;
        let selected = |v: &str| !v.is_empty() && v.len() <= 128 && v.trim() == v
            && !v.chars().any(char::is_control);
        let rooted = |p: &Path| p.is_absolute()
            && !p.components().any(|c| matches!(c, std::path::Component::ParentDir));
        if self.owner == 0 || self.login_epoch == 0 || self.ticket == 0 || self.app_id == 0
            || req.app_id != self.app_id || self.installed_build == 0
            || !selected(&req.branch) || !selected(&req.language)
            || !matches!(req.platform.as_str(), "linux" | "windows")
            || !rooted(&req.library) || !rooted(&req.steam_root)
            || req.skip_dlc.len() > MAX_FROZEN_DLC_ENTRIES || req.add_dlc.len() > MAX_FROZEN_DLC_ENTRIES
            || strict_depot_manifests(&self.depot_manifests).is_none()
            || strict_depot_manifests(&self.target_manifests).is_none()
        {
            return false;
        }
        let mut distinct = HashSet::new();
        req.skip_dlc.iter().chain(&req.add_dlc).all(|&id| id != 0 && id != self.app_id && distinct.insert(id))
    }

    pub fn matches_scope(&self, owner: model::SteamId, login_epoch: u64) -> bool {
        (self.owner, self.login_epoch) == (owner, login_epoch) && self.is_well_formed()
    }

    /// Compare only against the worker's fresh, authorized resolution of the
    /// intended request. Installed source manifests are not a substitute.
    /// This does not submit a job, prove entitlement or constitute acceptance.
    pub fn matches_target(&self, resolved: &[(u32, u64)]) -> bool {
        self.is_well_formed() && strict_depot_manifests(&self.target_manifests)
            .is_some_and(|planned| strict_depot_manifests(resolved).is_some_and(|current| current == planned))
    }

    /// Native readback for the actor, not the renderer. Require the pinned
    /// live library/folder and a bounded regular ACF. A second verified open
    /// rejects a changed source; the worker still verifies its own gates.
    pub fn matches_installed(&self, game: &model::InstalledGame) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::io::Read;
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            if !self.is_well_formed() || game.app_id != self.app_id || game.library != self.request.library
                || !matches!(game.state, model::InstallState::Installed | model::InstallState::UpdateRequired) {
                return false;
            }
            let Some(target) = self.request.target.as_ref() else { return false };
            if game.install_dir != game.library.join("steamapps/common").join(target.folder()) { return false; }
            let snapshot = || -> Option<(Vec<u8>, (u64, u64))> {
                let place = odin::open(&self.request).ok()?;
                place.game.as_ref()?; // no fresh destination as a source
                let file = std::fs::OpenOptions::new().read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(place.apps.join(format!("appmanifest_{}.acf", self.app_id))).ok()?;
                let meta = file.metadata().ok()?;
                if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_FROZEN_DLC_ACF { return None; }
                let mut bytes = Vec::new();
                file.take(MAX_FROZEN_DLC_ACF + 1).read_to_end(&mut bytes).ok()?;
                (u64::try_from(bytes.len()).ok()? <= MAX_FROZEN_DLC_ACF)
                    .then_some((bytes, (meta.dev(), meta.ino())))
            };
            let Some(first) = snapshot() else { return false };
            std::str::from_utf8(&first.0).is_ok_and(|text|
                frozen_acf_matches(text, self.app_id, self.installed_build, &self.depot_manifests))
                && snapshot().is_some_and(|second| second == first)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = game; false }
    }
}

#[cfg(test)]
mod ui_w14_frozen_dlc {
    use super::*;

    fn plan() -> FrozenDlcPlan {
        let drive = if cfg!(windows) { "C:/synthetic-library" } else { "/synthetic-library" };
        FrozenDlcPlan { owner: 9, login_epoch: 7, ticket: 4, app_id: 123,
            request: InstallRequest { app_id: 123, library: drive.into(), steam_root: drive.into(),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                target: None,
                branch: "public".into(), language: "english".into(), platform: "linux".into(),
                skip_dlc: vec![124], add_dlc: vec![125] },
            installed_build: (1 << 32) + 79, depot_manifests: vec![(19, (1 << 48) + 41), (20, 11)],
            target_manifests: vec![(19, (1 << 48) + 42), (30, 12)] }
    }

    #[test]
    fn rejects_scope_changes_duplicate_and_conflicting_selection() {
        let mut p = plan();
        assert!(p.matches_scope(9, 7));
        assert!(!p.matches_scope(9, 8));
        assert!(!p.matches_scope(10, 7));
        p.request.add_dlc.push(124);
        assert!(!p.is_well_formed());
        p.request.add_dlc.pop();
        p.depot_manifests.push((19, 41));
        assert!(!p.is_well_formed());
        assert!(!format!("{p:?}").contains("synthetic-library"));
    }

    #[tokio::test]
    async fn worker_requires_actor_grant_after_full_target() {
        let plan = Arc::new(plan());
        let progress = Arc::new(depot::Progress::default());
        let (ready, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let worker = FrozenDlcWorker { language:None, plan:plan.clone(), live:live.clone(),
            expires:std::time::Instant::now()+std::time::Duration::from_secs(5), ready };
        assert!(worker.authorize(&progress, plan.depot_manifests.clone()).await.is_err());
        assert!(receive.try_recv().is_err());
        let test_progress=progress.clone();
        let target=plan.target_manifests.clone();
        let accepted=tokio::spawn(async move { worker.authorize(&test_progress,target).await });
        let actual=receive.recv().await.unwrap();
        assert!(Arc::ptr_eq(&actual.plan,&plan) && Arc::ptr_eq(&actual.progress,&progress));
        assert!(!accepted.is_finished()); // worker cannot write before actor grant
        actual.advance.send(false).unwrap();
        assert!(accepted.await.unwrap().is_err());
        let (ready,mut receive)=tokio::sync::mpsc::unbounded_channel();
        let worker=FrozenDlcWorker {language:None,plan:plan.clone(),live:live.clone(),
            expires:std::time::Instant::now()+std::time::Duration::from_secs(5),ready};
        let target=plan.target_manifests.clone();
        let accepted=tokio::spawn(async move { worker.authorize(&progress,target).await });
        let actual=receive.recv().await.unwrap();
        actual.advance.send(true).unwrap();
        assert!(accepted.await.unwrap().is_ok());
    }

    #[test]
    fn target_requires_full_independent_valid_resolution() {
        let mut p = plan();
        assert!(p.matches_target(&[(30, 12), (19, (1 << 48) + 42)]));
        assert!(!p.matches_target(&p.depot_manifests));
        assert!(!p.matches_target(&[(19, 42), (30, 12)]));
        for invalid in [
            vec![],
            vec![(19, (1 << 48) + 42)],
            vec![(19, (1 << 48) + 42), (30, 12), (30, 12)],
            vec![(19, (1 << 48) + 42), (30, 12), (30, 13)],
            vec![(19, (1 << 48) + 42), (30, 0)],
            vec![(0, (1 << 48) + 42), (30, 12)],
        ] {
            assert!(!p.matches_target(&invalid));
        }
        let genuine = p.target_manifests.clone();
        for invalid in [
            vec![],
            vec![(19, 42), (19, 42)],
            vec![(19, 42), (19, 43)],
            vec![(0, 42)],
            vec![(19, 0)],
        ] {
            p.target_manifests = invalid;
            assert!(!p.is_well_formed());
            assert!(!p.matches_target(&genuine));
        }
    }

    #[test]
    fn exact_build_and_full_manifest_set_use_one_fixture_snapshot() {
        let p = plan();
        let text = r#""AppState" {"appid" "123" "buildid" "4294967375" "InstalledDepots" {
            "20" {"manifest" "11"} "19" {"manifest" "281474976710697"} }}"#;
        assert!(frozen_acf_matches(text, p.app_id, p.installed_build, &p.depot_manifests));
        assert!(!frozen_acf_matches(text, p.app_id, 79, &p.depot_manifests));
        assert!(!frozen_acf_matches(text, p.app_id, p.installed_build, &[(19,41),(20,11)]));
        let bad = text.replace("\"20\" {\"manifest\" \"11\"}", "\"x\" {}");
        assert!(!frozen_acf_matches(&bad, p.app_id, p.installed_build, &p.depot_manifests));
    }
}

/// Number of bytes in one kibibyte (`1 KiB = 1024 bytes`).
pub const BYTES_PER_KIB: u64 = 1024;
const MINUTES_PER_DAY: u16 = 24 * 60;

/// Local wall-clock time of day (`00:00`..=`23:59`) for scheduled download windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct LocalClockTime {
    pub hour: u8,
    pub minute: u8,
}

impl LocalClockTime {
    pub const fn new(hour: u8, minute: u8) -> Self {
        Self {
            hour: hour % 24,
            minute: if minute > 59 { 59 } else { minute },
        }
    }

    pub const fn from_hour(hour: u8) -> Self {
        Self::new(hour, 0)
    }

    pub const fn minutes_since_midnight(self) -> u16 {
        let h = (self.hour % 24) as u16;
        let m = (if self.minute > 59 { 59 } else { self.minute }) as u16;
        h * 60 + m
    }
}

/// Half-open daily download window `[start, end)` in local wall-clock time.
/// Supports midnight-wrapping windows (e.g. `23:00–07:00`) where `start > end`.
/// When `start == end`, the window spans the full 24-hour day and is always open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScheduleWindow {
    pub start: LocalClockTime,
    pub end: LocalClockTime,
}

impl ScheduleWindow {
    pub const fn new(start: LocalClockTime, end: LocalClockTime) -> Self {
        Self { start, end }
    }

    pub const fn from_hours(start_hour: u8, end_hour: u8) -> Self {
        Self {
            start: LocalClockTime::from_hour(start_hour),
            end: LocalClockTime::from_hour(end_hour),
        }
    }

    pub const fn contains(self, now: LocalClockTime) -> bool {
        let s = self.start.minutes_since_midnight();
        let e = self.end.minutes_since_midnight();
        let t = now.minutes_since_midnight();
        if s == e {
            true
        } else if s < e {
            t >= s && t < e
        } else {
            t >= s || t < e
        }
    }

    pub const fn minutes_until_open(self, now: LocalClockTime) -> u16 {
        if self.contains(now) {
            return 0;
        }
        let s = self.start.minutes_since_midnight();
        let t = now.minutes_since_midnight();
        if s >= t {
            s - t
        } else {
            (MINUTES_PER_DAY - t) + s
        }
    }
}

/// Per-game override for allowing background downloads while a game is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum GameplayThrottleOverride {
    #[default]
    UseGlobal,
    AlwaysAllow,
    NeverAllow,
}

impl GameplayThrottleOverride {
    pub const fn allows_while_playing(self, global_allow: bool) -> bool {
        match self {
            Self::UseGlobal => global_allow,
            Self::AlwaysAllow => true,
            Self::NeverAllow => false,
        }
    }
}

/// Whether a download was explicitly started by the user or queued as an auto-update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum DownloadTriggerKind {
    Manual,
    #[default]
    AutoUpdate,
    /// An automatic transfer already admitted by the scheduler. Changing the
    /// admission window must not stop it; gameplay and bandwidth remain live.
    AdmittedBackground,
}

/// Bandwidth cap and scheduled-window policy compatible with `download_schedule.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ThrottlePolicy {
    pub auto_updates_enabled: bool,
    pub allow_while_playing: bool,
    pub allowed_window: Option<ScheduleWindow>,
    pub limit_bandwidth: bool,
    pub limit_kib_per_sec: u32,
}

impl Default for ThrottlePolicy {
    fn default() -> Self {
        Self {
            auto_updates_enabled: true,
            allow_while_playing: false,
            allowed_window: None,
            limit_bandwidth: false,
            limit_kib_per_sec: 10_240,
        }
    }
}

impl ThrottlePolicy {
    /// Exact byte/sec bandwidth cap, or `None` when throttling is disabled or `0`.
    pub const fn cap_bytes_per_sec(&self) -> Option<u64> {
        if !self.limit_bandwidth || self.limit_kib_per_sec == 0 {
            None
        } else {
            Some(self.limit_kib_per_sec as u64 * BYTES_PER_KIB)
        }
    }

    /// Effective KiB/s limit for [`depot::Progress::limit_kbps`] (`0` = unlimited).
    pub const fn effective_limit_kbps(&self) -> u64 {
        if !self.limit_bandwidth || self.limit_kib_per_sec == 0 {
            0
        } else {
            self.limit_kib_per_sec as u64
        }
    }
}

/// Runtime context evaluated against a [`ThrottlePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleContext {
    pub now: LocalClockTime,
    pub trigger: DownloadTriggerKind,
    pub is_playing: bool,
    pub per_game_override: GameplayThrottleOverride,
}

impl Default for ThrottleContext {
    fn default() -> Self {
        Self {
            now: LocalClockTime::from_hour(0),
            trigger: DownloadTriggerKind::AutoUpdate,
            is_playing: false,
            per_game_override: GameplayThrottleOverride::UseGlobal,
        }
    }
}

/// Reason a background auto-update was deferred by the schedule/gameplay policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleDeferReason {
    AutoUpdatesDisabled,
    BlockedWhilePlaying,
    OutsideScheduleWindow {
        opens_at: LocalClockTime,
        minutes_until_open: u16,
    },
}

/// The authority behind a pause. Merely observing a paused worker does not
/// identify the source or authorize a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseOrigin {
    User,
    InGame,
    ScheduleWindow,
    Sleep,
    NetworkLost,
}

// Keep existing callers' names source compatible. The worker stores one of
// the canonical origins above; these are aliases, not additional states.
#[allow(non_upper_case_globals)]
impl PauseOrigin {
    pub const Manual: Self = Self::User;
    pub const GameplayPolicy: Self = Self::InGame;
}

impl ThrottleDeferReason {
    fn pause_origin(self) -> Option<PauseOrigin> {
        match self {
            Self::BlockedWhilePlaying => Some(PauseOrigin::InGame),
            Self::OutsideScheduleWindow { .. } => Some(PauseOrigin::ScheduleWindow),
            Self::AutoUpdatesDisabled => None,
        }
    }
}

/// Outcome of evaluating a [`ThrottlePolicy`] against a [`ThrottleContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleDecision {
    Allow {
        cap_bytes_per_sec: Option<u64>,
        limit_kbps: u64,
    },
    Defer {
        reason: ThrottleDeferReason,
    },
}

impl ThrottleDecision {
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow { .. })
    }

    pub const fn cap_bytes_per_sec(self) -> Option<u64> {
        match self {
            Self::Allow { cap_bytes_per_sec, .. } => cap_bytes_per_sec,
            Self::Defer { .. } => None,
        }
    }

    pub const fn limit_kbps(self) -> u64 {
        match self {
            Self::Allow { limit_kbps, .. } => limit_kbps,
            Self::Defer { .. } => 0,
        }
    }

    pub const fn defer_reason(self) -> Option<ThrottleDeferReason> {
        match self {
            Self::Allow { .. } => None,
            Self::Defer { reason } => Some(reason),
        }
    }
}

/// Deterministic evaluator for bandwidth caps and scheduled download windows.
///
/// Manual downloads always proceed immediately while respecting any active
/// bandwidth cap; background auto-updates honor `auto_updates_enabled`,
/// `allow_while_playing` / `per_game_override`, and `allowed_window`.
pub const fn evaluate_throttle(
    policy: &ThrottlePolicy,
    ctx: &ThrottleContext,
) -> ThrottleDecision {
    let cap_bytes_per_sec = policy.cap_bytes_per_sec();
    let limit_kbps = policy.effective_limit_kbps();

    if matches!(ctx.trigger, DownloadTriggerKind::Manual) {
        return ThrottleDecision::Allow { cap_bytes_per_sec, limit_kbps };
    }

    if matches!(ctx.trigger, DownloadTriggerKind::AutoUpdate) && !policy.auto_updates_enabled {
        return ThrottleDecision::Defer {
            reason: ThrottleDeferReason::AutoUpdatesDisabled,
        };
    }

    if ctx.is_playing && !ctx.per_game_override.allows_while_playing(policy.allow_while_playing) {
        return ThrottleDecision::Defer {
            reason: ThrottleDeferReason::BlockedWhilePlaying,
        };
    }

    if let Some(window) = policy.allowed_window {
        if matches!(ctx.trigger, DownloadTriggerKind::AutoUpdate) && !window.contains(ctx.now) {
            return ThrottleDecision::Defer {
                reason: ThrottleDeferReason::OutsideScheduleWindow {
                    opens_at: window.start,
                    minutes_until_open: window.minutes_until_open(ctx.now),
                },
            };
        }
    }

    ThrottleDecision::Allow { cap_bytes_per_sec, limit_kbps }
}

/// Apply a [`ThrottlePolicy`] decision directly to a live [`depot::Progress`].
///
/// Updates `progress.limit_kbps` immediately. When deferred, sets
/// `progress.paused = true` so active background transfers pause cleanly; when
/// allowed, preserves any existing user-initiated pause state.
pub fn apply_throttle_to_progress(
    progress: &depot::Progress,
    policy: &ThrottlePolicy,
    ctx: &ThrottleContext,
) -> ThrottleDecision {
    let decision = evaluate_throttle(policy, ctx);
    match decision {
        ThrottleDecision::Allow { limit_kbps, .. } => {
            progress.limit_kbps.store(limit_kbps, Ordering::Relaxed);
        }
        ThrottleDecision::Defer { .. } => {
            progress.limit_kbps.store(policy.effective_limit_kbps(), Ordering::Relaxed);
            progress.paused.store(true, Ordering::Relaxed);
        }
    }
    decision
}

/// Register the actual transfer counters, never a detached snapshot. A policy
/// edit and a worker entering the registry serialize under the same write lock.
#[derive(Default)]
struct LiveThrottle {
    policy: ThrottlePolicy,
    schedule_revision: u64,
    workers: Vec<std::sync::Weak<depot::Progress>>,
}

impl LiveThrottle {
    fn attach(&mut self, progress: &Arc<depot::Progress>) {
        let entry = Arc::downgrade(progress);
        self.workers.retain(|w| w.strong_count() > 0 && !w.ptr_eq(&entry));
        self.workers.push(entry);
        progress.limit_kbps.store(self.policy.effective_limit_kbps(), Ordering::Release);
    }

    fn publish(&mut self, policy: ThrottlePolicy) {
        if (self.policy.auto_updates_enabled, self.policy.allowed_window)
            != (policy.auto_updates_enabled, policy.allowed_window) {
            self.schedule_revision = self.schedule_revision.wrapping_add(1);
        }
        self.policy = policy;
        self.workers.retain(|w| {
            let Some(worker) = w.upgrade() else { return false };
            worker.limit_kbps.store(policy.effective_limit_kbps(), Ordering::Release);
            true
        });
    }
}

static ACTIVE_THROTTLE_POLICY: std::sync::LazyLock<std::sync::RwLock<LiveThrottle>> =
    std::sync::LazyLock::new(Default::default);

// A complete snapshot of explicit overrides for the current library. Read once per
// refresh, before entering the global policy lock. Missing entries follow global.
static PER_GAME_GAMEPLAY_THROTTLE: std::sync::LazyLock<
    std::sync::RwLock<BTreeMap<AppId, GameplayThrottleOverride>>,
> = std::sync::LazyLock::new(|| std::sync::RwLock::new(BTreeMap::new()));

/// Decode the persisted per-app radio value; unknown/old values follow global.
pub const fn gameplay_throttle_override_from_mode(mode: u8) -> GameplayThrottleOverride {
    match mode {
        1 => GameplayThrottleOverride::AlwaysAllow,
        2 => GameplayThrottleOverride::NeverAllow,
        _ => GameplayThrottleOverride::UseGlobal,
    }
}

pub fn set_per_game_gameplay_throttle(id: AppId, ov: GameplayThrottleOverride) {
    let mut map = PER_GAME_GAMEPLAY_THROTTLE.write().unwrap_or_else(|e| e.into_inner());
    if ov == GameplayThrottleOverride::UseGlobal {
        map.remove(&id);
    } else {
        map.insert(id, ov);
    }
}

/// Replace rather than merge, so a different/empty library cannot inherit stale entries.
pub fn sync_per_game_gameplay_throttles(mut map: BTreeMap<AppId, GameplayThrottleOverride>) {
    map.retain(|_, ov| *ov != GameplayThrottleOverride::UseGlobal);
    *PER_GAME_GAMEPLAY_THROTTLE.write().unwrap_or_else(|e| e.into_inner()) = map;
}

pub fn per_game_gameplay_throttle(id: AppId) -> GameplayThrottleOverride {
    PER_GAME_GAMEPLAY_THROTTLE.read().unwrap_or_else(|e| e.into_inner())
        .get(&id).copied().unwrap_or_default()
}

// Read the actual running-game rules from one library snapshot. The download
// target AppId is intentionally not an input to this selection.
pub(crate) fn playing_gameplay_throttle(
    foreground: Option<AppId>, others: &HashSet<AppId>,
) -> (bool, GameplayThrottleOverride) {
    let rules = PER_GAME_GAMEPLAY_THROTTLE.read().unwrap_or_else(|e| e.into_inner());
    resolve_playing_gameplay_throttle(foreground, others, |id| {
        rules.get(&id).copied().unwrap_or_default()
    })
}

fn resolve_playing_gameplay_throttle(
    foreground: Option<AppId>, others: &HashSet<AppId>,
    rule: impl Fn(AppId) -> GameplayThrottleOverride,
) -> (bool, GameplayThrottleOverride) {
    use GameplayThrottleOverride::{AlwaysAllow, NeverAllow, UseGlobal};
    let mut unique = foreground.into_iter().chain(others.iter().copied().filter(|id| Some(*id) != foreground));
    let Some(first) = unique.next() else { return (false, UseGlobal); };
    let first_rule = if first == 0 { UseGlobal } else { rule(first) };
    let mut many = false;
    let mut denied = first_rule == NeverAllow;
    for id in unique {
        many = true;
        denied |= id != 0 && rule(id) == NeverAllow;
    }
    let selected = if denied { NeverAllow }
        else if many { UseGlobal } // Never infer a multi-game AlwaysAllow override.
        else if first_rule == AlwaysAllow { AlwaysAllow }
        else { UseGlobal };
    (true, selected)
}

#[cfg(test)]
#[test]
fn w52_gameplay_throttle_selects_running_game_not_download_target() {
    use GameplayThrottleOverride::*;
    let rule = |id| match id { 10 => AlwaysAllow, 20 => NeverAllow, 30 => AlwaysAllow, _ => UseGlobal };
    let set = |ids: &[AppId]| ids.iter().copied().collect::<HashSet<_>>();
    assert_eq!(resolve_playing_gameplay_throttle(Some(10), &set(&[10]), rule), (true, AlwaysAllow));
    assert_eq!(resolve_playing_gameplay_throttle(Some(20), &set(&[20]), rule), (true, NeverAllow));
    assert_eq!(resolve_playing_gameplay_throttle(None, &set(&[10]), rule), (true, AlwaysAllow));
    assert_eq!(resolve_playing_gameplay_throttle(Some(10), &set(&[20]), rule), (true, NeverAllow));
    assert_eq!(resolve_playing_gameplay_throttle(Some(10), &set(&[30]), rule), (true, UseGlobal));
    assert_eq!(resolve_playing_gameplay_throttle(None, &set(&[0, 10]), rule), (true, UseGlobal));
    assert_eq!(resolve_playing_gameplay_throttle(Some(40), &set(&[]), rule), (true, UseGlobal));
    assert_eq!(resolve_playing_gameplay_throttle(None, &set(&[]), rule), (false, UseGlobal));
    // B's rule does not govern an A-present worker; it is not in the input.
    let mut policy = ThrottlePolicy { allow_while_playing: false, ..Default::default() };
    let (is_playing, per_game_override) = resolve_playing_gameplay_throttle(Some(10), &set(&[]), rule);
    let mut ctx = ThrottleContext { is_playing, per_game_override,
        trigger: DownloadTriggerKind::AdmittedBackground, ..Default::default() };
    assert!(evaluate_throttle(&policy, &ctx).is_allowed());
    policy.allow_while_playing = true;
    ctx.per_game_override = resolve_playing_gameplay_throttle(Some(20), &set(&[]), rule).1;
    assert!(!evaluate_throttle(&policy, &ctx).is_allowed());
    ctx.trigger = DownloadTriggerKind::Manual;
    assert!(evaluate_throttle(&policy, &ctx).is_allowed());
    ctx.trigger = DownloadTriggerKind::AdmittedBackground;
    ctx.is_playing = false;
    assert!(evaluate_throttle(&policy, &ctx).is_allowed());
}

/// Store the active bandwidth/schedule throttle policy used by new downloads.
pub fn set_active_throttle_policy(policy: ThrottlePolicy) {
    ACTIVE_THROTTLE_POLICY.write().unwrap_or_else(|e| e.into_inner()).publish(policy);
}

/// Publish the complete settings snapshot, including admission and live policy.
pub fn set_throttle_policy(policy: ThrottlePolicy) {
    set_active_throttle_policy(policy);
}

/// Syntax gate only: authorization still requires the live server catalog.
pub fn valid_region_host(host: &str) -> bool { depot::cdn::valid_host(host) }

fn authorized_preferred_host(servers: &mut [depot::Server], preferred: Option<String>) -> Option<String> {
    let host = preferred.filter(|h| valid_region_host(h))?;
    let pos = servers.iter().position(|s| !s.use_as_proxy && valid_region_host(&s.host)
        && (s.vhost.is_empty() || valid_region_host(&s.vhost))
        && (s.host == host || s.effective_vhost() == host.as_str()))?;
    servers[..=pos].rotate_right(1);
    Some(host)
}

#[cfg(test)]
#[test]
fn preference_host_requires_current_catalog() {
    let mut servers = vec![
        depot::Server::simple("one.example.com", true, 0.0),
        depot::Server::simple("two.example.com", true, 0.0),
    ];
    assert_eq!(authorized_preferred_host(&mut servers, Some("outside.example.com".into())), None);
    assert_eq!(servers.len(), 2);
    assert_eq!(servers[0].host, "one.example.com");
    assert_eq!(authorized_preferred_host(&mut servers, Some("two.example.com".into())).as_deref(), Some("two.example.com"));
    assert_eq!(servers[0].host, "two.example.com");
}

/// Exact active games and the already-observed launch worker identities.
/// Weak ownership retains the allocation identity without prolonging the game.
/// Duplicate START for the same worker is not a new launch.
#[derive(Default)]
pub(crate) struct GameplayResumeScope(Vec<(AppId, Option<std::sync::Weak<std::sync::atomic::AtomicBool>>)>);

impl GameplayResumeScope {
    pub(crate) fn capture(playing: Option<AppId>, games: &std::collections::HashSet<AppId>,
        workers: &std::collections::HashMap<AppId, std::sync::Arc<std::sync::atomic::AtomicBool>>) -> Self {
        let mut ids: Vec<_> = playing.into_iter().chain(games.iter().copied()).collect();
        ids.sort_unstable();
        ids.dedup();
        Self(ids.into_iter().map(|id| (id, workers.get(&id).map(std::sync::Arc::downgrade))).collect())
    }

    fn same(&self, other: &Self) -> bool {
        self.0.len() == other.0.len() && self.0.iter().zip(&other.0).all(|((id, a), (next, b))|
            id == next && match (a, b) {
                (Some(a), Some(b)) => a.ptr_eq(b),
                (None, None) => true,
                _ => false,
            })
    }
}

/// One session worker owns this record. Manual, connectivity and storage
/// pauses must never be released merely because another game stopped.
#[derive(Default)]
pub(crate) struct WorkerThrottle {
    pub(crate) owns_pause: bool,
    pub(crate) priority: bool,
    resume_override: bool,
    resume_scope: GameplayResumeScope,
    pause_origin: Option<PauseOrigin>,
    // The actual worker, not just an AppId or observed paused bit, owns this grant.
    // Its action changes to wake only after the matching one-shot request is accepted.
    sleep: Option<crate::SleepGrant>,
    last_sleep_cycle: u64,
}

impl WorkerThrottle {
    pub(crate) fn pause_origin(&self) -> Option<PauseOrigin> {
        self.pause_origin
    }

    pub(crate) fn owns_sleep(&self) -> bool {
        self.pause_origin == Some(PauseOrigin::Sleep) && self.sleep.is_some()
    }

    pub(crate) fn pending_sleep_wake(&self) -> bool {
        self.owns_sleep() && self.sleep.as_ref().is_some_and(|g| g.request.resume)
    }

    pub(crate) fn pending_wake_is_current(&self, owner: model::SteamId, worker: Option<(AppId, u64)>) -> bool {
        self.pending_sleep_wake() && self.sleep.as_ref().is_some_and(|g|
            g.request.matches(owner, worker) && g.while_live(|| true))
    }

    pub(crate) fn forget_sleep(&mut self) {
        self.sleep = None;
        if self.pause_origin == Some(PauseOrigin::Sleep) { self.pause_origin = None; }
    }

    pub(crate) fn accept_sleep(
        &mut self, grant: &crate::SleepGrant, owner: model::SteamId, worker: Option<(AppId, u64)>,
        blocked: bool, paused: &std::sync::atomic::AtomicBool,
    ) -> bool {
        let req = grant.request;
        if blocked || !req.matches(owner, worker) { return false; }
        grant.while_live(|| {
            if req.resume {
                let Some(old) = &self.sleep else { return false };
                if self.pause_origin != Some(PauseOrigin::Sleep) || old.request.resume
                    || old.cycle != grant.cycle || !old.request.matches(owner, worker) || !std::sync::Arc::ptr_eq(&old.live, &grant.live)
                    || !paused.load(Ordering::Acquire) { return false; }
            } else {
                if grant.cycle <= self.last_sleep_cycle { return false; }
                let rearm = self.pending_sleep_wake() && self.sleep.as_ref().is_some_and(|old|
                    old.request.matches(owner, worker) && std::sync::Arc::ptr_eq(&old.live, &grant.live));
                if rearm {
                    // A second suspend while the previous wake awaits the network: stay paused.
                    if !paused.load(Ordering::Acquire) { return false; }
                } else if self.pause_origin.is_some() || self.sleep.is_some() || self.owns_pause
                    || paused.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() { return false; }
                self.last_sleep_cycle = grant.cycle;
                self.pause_origin = Some(PauseOrigin::Sleep);
            }
            self.sleep = Some(grant.clone());
            true
        })
    }

    /// Consume once, including after an offline wake. Recheck the grant under the
    /// same gate as manual supersession before touching this exact worker's flag.
    pub(crate) fn release_sleep(
        &mut self, owner: model::SteamId, worker: Option<(AppId, u64)>,
        eligible: bool, paused: &std::sync::atomic::AtomicBool,
    ) -> bool {
        if !eligible || !self.pending_sleep_wake() { return false; }
        let Some(grant) = self.sleep.as_ref() else { return false };
        if !grant.request.matches(owner, worker) { self.forget_sleep(); return false; }
        let changed = grant.while_live(|| paused.compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire).is_ok());
        self.forget_sleep();
        changed
    }

    pub(crate) fn sleep_policy_allows(&mut self, playing: bool, per_game: GameplayThrottleOverride) -> bool {
        let ctx = self.context(playing, per_game);
        evaluate_active_throttle(&ctx).defer_reason().is_none()
    }

    /// Reconcile before an authenticated manual action and before any
    /// policy refresh. This worker's explicit continue cannot follow a new
    /// game or launch generation. Do not clear User, NetworkLost or Sleep.
    pub(crate) fn observe_gameplay(&mut self, scope: GameplayResumeScope) {
        if !self.resume_scope.same(&scope) {
            self.resume_override = false;
            self.resume_scope = scope;
        }
    }

    /// Only call after the original worker accepts cancellation at the
    /// publication-phase guard. Drop the one-shot sleep and manual bypass.
    pub(crate) fn retire_cancelled(&mut self) {
        self.forget_sleep();
        *self = Self::default();
    }

    pub(crate) fn manual(&mut self, resume: bool, playing: bool) {
        self.forget_sleep();
        self.owns_pause = false;
        self.pause_origin = (!resume).then_some(PauseOrigin::User);
        self.resume_override = resume && playing;
    }

    fn context(&mut self, playing: bool, per_game_override: GameplayThrottleOverride) -> ThrottleContext {
        if !playing { self.resume_override = false; }
        ThrottleContext {
            trigger: if self.priority || self.resume_override {
                DownloadTriggerKind::Manual
            } else {
                DownloadTriggerKind::AdmittedBackground
            },
            is_playing: playing,
            per_game_override,
            // Admitted transfers do not consult the scheduler's wall clock.
            ..Default::default()
        }
    }

    pub(crate) fn apply(
        &mut self, p: &depot::Progress, playing: bool,
        per_game_override: GameplayThrottleOverride, connection_pause: bool, online: bool,
    ) -> bool {
        let reconcile = |worker: &mut Self| {
            let ctx = worker.context(playing, per_game_override);
            let paused = p.paused.load(Ordering::Acquire);
            let decision = apply_active_throttle(p, &ctx);
            worker.transition(decision, paused, connection_pause, online)
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { odin::with_pause_window(p, || reconcile(self)) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { reconcile(self) }
    }

    /// Only signal a resume. The session revalidates the target before
    /// clearing Progress.paused, never from a detached progress ticker.
    fn transition(&mut self, decision: ThrottleDecision, paused: bool, connection_pause: bool, online: bool) -> bool {
        use PauseOrigin::{InGame, NetworkLost, ScheduleWindow, Sleep, User};
        if matches!(self.pause_origin, Some(User | Sleep | ScheduleWindow)) {
            return false;
        }

        // The session sets connection_pause only when it actually stopped this
        // worker (or when its explicit resume was requested while offline).
        // An offline link and an already-paused bit alone confer no authority.
        if self.pause_origin.is_none() && paused && connection_pause {
            self.pause_origin = Some(NetworkLost);
        }
        if let Some(reason) = decision.defer_reason() {
            if (!paused && self.pause_origin.is_none())
                || (online && self.pause_origin == Some(NetworkLost))
            {
                // Reconnect into a still-blocked game: transfer the hold
                // without opening the worker between the two controllers.
                if let Some(origin) = reason.pause_origin() {
                    self.pause_origin = Some(origin);
                    self.owns_pause = origin == InGame;
                }
            }
            return false;
        }
        if self.pause_origin == Some(InGame) && self.owns_pause && !online {
            // Game exited during an outage. Connectivity, not a second
            // game exit, now owns the final gate.
            self.pause_origin = Some(NetworkLost);
            self.owns_pause = false;
            return false;
        }
        if online && paused && (self.pause_origin == Some(NetworkLost)
            || (self.pause_origin == Some(InGame) && self.owns_pause))
        {
            self.owns_pause = false;
            self.pause_origin = None;
            return true;
        }
        false
    }
}

/// Update only the active bandwidth cap in KiB/s (`0` = unlimited) while preserving
/// the configured schedule window and gameplay policy.
pub fn set_speed_limit(limit_kbps: u32) {
    let mut live = ACTIVE_THROTTLE_POLICY.write().unwrap_or_else(|e| e.into_inner());
    let policy = ThrottlePolicy { limit_bandwidth: limit_kbps > 0, limit_kib_per_sec: limit_kbps, ..live.policy };
    live.publish(policy);
}

/// Read the active bandwidth cap in KiB/s (`0` = unlimited).
pub fn speed_limit_kbps() -> u64 {
    active_throttle_policy().effective_limit_kbps()
}

// An actor settings message owns concurrency, not a new bandwidth policy. Keep
// the snapshot and its atomic store together relative to publish() and attach().
fn with_worker_cap(live: &std::sync::RwLock<LiveThrottle>, write: impl FnOnce(u64)) {
    let policy = live.read().unwrap_or_else(|e| e.into_inner());
    write(policy.policy.effective_limit_kbps());
}

pub(crate) fn refresh_worker_cap(progress: &depot::Progress) {
    with_worker_cap(&ACTIVE_THROTTLE_POLICY, |cap| progress.limit_kbps.store(cap, Ordering::Release));
}

/// Read the currently configured bandwidth/schedule throttle policy.
pub fn active_throttle_policy() -> ThrottlePolicy {
    ACTIVE_THROTTLE_POLICY.read().unwrap_or_else(|e| e.into_inner()).policy
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn automatic_plan_policy() -> (ThrottlePolicy, u64) {
    let live = ACTIVE_THROTTLE_POLICY.read().unwrap_or_else(|e| e.into_inner());
    (live.policy, live.schedule_revision)
}

// Only new native automatic queue writes spend this gate. The committed
// transfer path and explicit human commands retain their own authority.
// A settings change cannot interleave between the policy read and the
// commit point supplied by the actor.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn with_automatic_admission<T>(write: impl FnOnce() -> T) -> Option<T> {
    let live = ACTIVE_THROTTLE_POLICY.read().unwrap_or_else(|e| e.into_inner());
    schedule::admit(&live.policy, schedule::local_now, write)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn with_reconnect_admission<T>(reopening: Option<HeldReopening>,
    write: impl FnOnce() -> T) -> Result<T, crate::HeldReconnectOutcome> {
    let live = ACTIVE_THROTTLE_POLICY.read().unwrap_or_else(|e| e.into_inner());
    schedule::reconnect_admission(&live.policy, live.schedule_revision, reopening, write)
}

/// Evaluate the globally configured [`ThrottlePolicy`] against `ctx`.
pub fn evaluate_active_throttle(ctx: &ThrottleContext) -> ThrottleDecision {
    let policy = active_throttle_policy();
    evaluate_throttle(&policy, ctx)
}

/// Evaluate the globally configured [`ThrottlePolicy`] against `ctx` and apply
/// the resulting bandwidth cap and deferral state to `progress`.
pub fn apply_active_throttle(progress: &depot::Progress, ctx: &ThrottleContext) -> ThrottleDecision {
    // Keep the policy read lock through the atomic cap store: a lagging
    // refresh must not overwrite a settings edit with its previous snapshot.
    let live = ACTIVE_THROTTLE_POLICY.read().unwrap_or_else(|e| e.into_inner());
    apply_throttle_to_progress(progress, &live.policy, ctx)
}

/// Pre-contracted user-facing notice key when a download is paused after an error.
pub const PAUSED_FAILURE_NOTICE: &str =
    "Download paused after an error. Resume or review in Downloads.";

/// Pre-contracted user-facing notice key when persisted queue entries are restored on startup.
pub const QUEUE_RESTORED_NOTICE_KEY: &str = "Download queue restored ({n})";

/// Persisted entry for an unfinished download (active or queued) across restarts.
/// Backward-compatible with legacy JSON arrays of plain `InstallRequest` objects.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PersistedDownload {
    #[serde(flatten)]
    pub request: InstallRequest,
    /// Whether the user paused this download before Aurora exited.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// Whether this paused download also recorded an error before restart (`L08.06`/`L08.13`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused_failure: bool,
    /// Optional storage/failure detail preserved alongside a paused-failure entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_error: Option<String>,
}

/// Encode active and queued downloads into JSON bytes for local persistence.
/// Deduplicates by `app_id`, preserving the active download first followed by queue order.
pub fn encode_queue<'a>(
    active: Option<(&'a InstallRequest, bool)>,
    queue: impl IntoIterator<Item = &'a InstallRequest>,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut list = Vec::new();
    if let Some((req, paused)) = active {
        list.push(PersistedDownload {
            request: req.clone(),
            paused,
            paused_failure: false,
            pause_error: None,
        });
    }
    for req in queue {
        if list.iter().any(|item| item.request.app_id == req.app_id) {
            continue;
        }
        list.push(PersistedDownload {
            request: req.clone(),
            paused: false,
            paused_failure: false,
            pause_error: None,
        });
    }
    serde_json::to_vec_pretty(&list)
}

/// Encode explicit [`PersistedDownload`] entries (including `PausedFailure` state and
/// dual-library targets) into JSON bytes, deduplicated by `app_id`.
pub fn encode_persisted_queue(entries: &[PersistedDownload]) -> Result<Vec<u8>, serde_json::Error> {
    let mut list: Vec<PersistedDownload> = Vec::new();
    for entry in entries {
        if list.iter().any(|existing| existing.request.app_id == entry.request.app_id) {
            continue;
        }
        let mut normalized = entry.clone();
        if normalized.paused_failure {
            normalized.paused = true;
        }
        list.push(normalized);
    }
    serde_json::to_vec_pretty(&list)
}

/// Decode persisted downloads from JSON bytes.
/// Accepts `PersistedDownload` entries (including `"paused": true`, `"paused_failure": true`,
/// `"held": "paused"`, and `"held": "paused_failed"`) as well as legacy plain `InstallRequest`
/// entries, ignoring malformed items safely.
pub fn decode_queue(bytes: &[u8]) -> Option<Vec<PersistedDownload>> {
    let items: Vec<serde_json::Value> = serde_json::from_slice(bytes).ok()?;
    let mut out = Vec::new();
    for item in items {
        if item.get("skip_auto").is_some() {
            continue;
        }
        let held = item.get("held").and_then(|v| v.as_str()).map(str::to_owned);
        let pause_storage = item
            .get("pause_storage")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        if let Ok(mut entry) = serde_json::from_value::<PersistedDownload>(item) {
            match held.as_deref() {
                Some("paused") => entry.paused = true,
                Some("paused_failed") => {
                    entry.paused = true;
                    entry.paused_failure = true;
                    if entry.pause_error.is_none() {
                        entry.pause_error = pause_storage;
                    }
                }
                _ => {}
            }
            if entry.paused_failure {
                entry.paused = true;
            }
            if !out.iter().any(|existing: &PersistedDownload| existing.request.app_id == entry.request.app_id) {
                out.push(entry);
            }
        }
    }
    Some(out)
}

/// Default build platform for a fresh install: prefer `"linux"` when the app
/// ships Linux depots and no Windows depots (e.g. Linux tools/runtimes/native-only
/// titles); otherwise keep `"windows"` (Proton).
pub fn default_platform(app: &OwnedApp) -> &'static str {
    if has_build(app, "linux") && !has_build(app, "windows") {
        "linux"
    } else {
        "windows"
    }
}

/// The build an install or update downloads: the one asked for (falling back a
/// stale persisted `"windows"` request to `"linux"` for Linux-only apps with no
/// Windows build), else the one on disk (a Linux install stays Linux), else
/// `default_platform`.
pub fn platform_for<'a>(app: &OwnedApp, req: &'a InstallRequest, installed: &HashSet<u32>) -> &'a str {
    if !req.platform.is_empty() {
        if req.platform == "windows" && has_build(app, "linux") && !has_build(app, "windows") {
            return "linux";
        }
        return &req.platform;
    }
    let on = |os: &str| app.depots.iter().any(|d| installed.contains(&d.id) && d.os.split(',').any(|o| o.trim() == os));
    if on("linux") && !on("windows") {
        "linux"
    } else if on("windows") {
        "windows"
    } else {
        default_platform(app)
    }
}

/// Does the game have its own depots for `os` (a build for that system)?
pub fn has_build(app: &OwnedApp, os: &str) -> bool {
    app.depots.iter().any(|d| d.dlc_app.is_none() && !d.shared_install && !d.low_violence && d.is_global_realm() && !d.manifests.is_empty() && d.os.split(',').any(|o| o.trim() == os))
}

/// Choose the depots a 64-bit install of the chosen build needs (see `platform_for`). `installed` = the
/// depots on disk now (empty for a new install). Like Steam, a new install
/// gets the owned DLC, and an update only keeps the DLC already installed
/// (plus any the user turned on), so owned-but-uninstalled DLC never turns
/// an update into a multi-gigabyte download.
pub fn pick_depots<'a>(app: &'a OwnedApp, owned: &HashSet<AppId>, req: &InstallRequest, installed: &HashSet<u32>) -> Vec<&'a model::DepotInfo> {
    pick_depots_inner(app, owned, req, installed, false)
}

fn pick_depots_inner<'a>(app: &'a OwnedApp, owned: &HashSet<AppId>, req: &InstallRequest,
    installed: &HashSet<u32>, include_unavailable: bool) -> Vec<&'a model::DepotInfo> {
    let platform = platform_for(app, req, installed);
    let os_ok = |d: &&model::DepotInfo| d.os.is_empty() || d.os.split(',').any(|o| o.trim() == platform);
    let lang_ok = |d: &&model::DepotInfo| d.language.is_empty() || d.language == req.language;
    // An update keeps every depot already installed (its language, 32 or
    // 64-bit), like Steam; the OS/language/arch choice is for new content.
    let was = |d: &&model::DepotInfo| installed.contains(&d.id);
    let base_ok = |d: &&model::DepotInfo| !d.low_violence && !d.shared_install && d.is_global_realm()
        && (include_unavailable || d.manifest(&req.branch).is_some_and(|(gid, _)| gid != 0));
    let dlc_ok = |d: &&model::DepotInfo| match d.dlc_app {
        Some(dlc) => owned.contains(&dlc) && !req.skip_dlc.contains(&dlc) && (installed.is_empty() || was(d) || req.add_dlc.contains(&dlc)),
        None => true,
    };
    let mut out: Vec<&model::DepotInfo> = app
        .depots
        .iter()
        .filter(|d| was(d) || (os_ok(d) && lang_ok(d)))
        .filter(base_ok)
        .filter(dlc_ok)
        .collect();
    // Prefer 64-bit content available to this branch, preserving installed depots.
    let has64: HashSet<_> = out.iter().filter(|d| d.arch == "64").map(|d| d.dlc_app).collect();
    out.retain(|d| d.arch != "32" || was(d) || !has64.contains(&d.dlc_app));
    // Decide fallback per product. A localized DLC cannot supply the base
    // game's language files, and a DLC binary cannot replace the base exe.
    if req.language != "english" {
        let localized: HashSet<_> = out.iter().filter(|d| !d.language.is_empty()).map(|d| d.dlc_app).collect();
        out.extend(app.depots.iter().filter(os_ok).filter(base_ok).filter(dlc_ok)
            .filter(|d| d.language == "english" && !localized.contains(&d.dlc_app)));
    }
    out
}

/// Read-only estimate for the exact new-install request. Same picker and
/// manifest resolution as the worker; not an admission or a disk reservation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NewInstallEstimate {
    pub requested_platform: String,
    pub platform: String,
    pub branch: String,
    pub language: String,
    pub skip_dlc: Vec<AppId>,
    pub add_dlc: Vec<AppId>,
    pub authorized_dlc: Vec<AppId>,
    pub manifests: Vec<(u32, u64, u64, Option<AppId>)>,
    pub lower_bound: u64,
    pub total: Option<u64>,
}

pub fn new_install_estimate(app: &OwnedApp, owned: &HashSet<AppId>,
    req: &InstallRequest) -> NewInstallEstimate {
    let mut result = NewInstallEstimate::default();
    if req.app_id == 0 || app.app_id != req.app_id || !owned.contains(&req.app_id)
        || req.branch.is_empty() || req.language.is_empty() {
        return result;
    }
    let installed = HashSet::new();
    result.requested_platform = req.platform.clone();
    result.platform = platform_for(app, req, &installed).to_owned();
    result.branch = req.branch.clone();
    result.language = req.language.clone();
    result.skip_dlc = req.skip_dlc.clone();
    result.add_dlc = req.add_dlc.clone();
    result.authorized_dlc = app.depots.iter().filter_map(|d| d.dlc_app)
        .filter(|id| owned.contains(id)).collect();
    for ids in [&mut result.skip_dlc, &mut result.add_dlc, &mut result.authorized_dlc] {
        ids.sort_unstable();
        ids.dedup();
    }
    let picked = pick_depots(app, owned, req, &installed);
    // Look for a missing eligible manifest using exactly the same structural
    // filters, including per-product arch/language fallback. Do not add
    // hypothetical depots to the worker's actual known subtotal.
    let possible = pick_depots_inner(app, owned, req, &installed, true);
    let mut complete = !picked.is_empty()
        && possible.iter().all(|d| d.manifest(&req.branch).is_some_and(|(gid, bytes)| gid != 0 && bytes != 0));
    let mut seen = HashSet::new();
    for d in picked {
        let Some((gid, bytes)) = d.manifest(&req.branch) else { complete = false; continue };
        // Invalid or duplicate catalog rows do not prove a complete size.
        if d.id == 0 || !seen.insert(d.id) || gid == 0 {
            complete = false;
            continue;
        }
        let effective_branch = if d.manifests.iter().any(|m| m.0==req.branch) { req.branch.as_str() } else { "public" };
        complete &= bytes != 0 && d.manifests.iter().filter(|m| m.0==effective_branch).count()==1;
        result.manifests.push((d.id, gid, bytes, d.dlc_app));
        result.lower_bound = match result.lower_bound.checked_add(bytes) {
            Some(size) => size,
            None => { complete = false; u64::MAX }
        };
    }
    result.manifests.sort_unstable();
    result.total = (complete && !result.manifests.is_empty()).then_some(result.lower_bound);
    result
}

#[cfg(test)]
#[test]
fn w52_new_install_estimate_uses_exact_worker_manifest_and_entitlement_selection() {
    fn depot(id:u32, os:&str, lang:&str, dlc:Option<AppId>, gid:u64, bytes:u64)->model::DepotInfo {
        model::DepotInfo { id, os:os.into(), language:lang.into(), dlc_app:dlc,
            manifests: vec![("public".into(), gid+100, 10),("beta".into(),gid,bytes)],
            ..Default::default() }
    }
    let mut app=OwnedApp { app_id:42, depots:vec![
        depot(1,"linux","",None,11,1024),
        depot(2,"windows","",None,12,9000),
        depot(3,"linux","french",None,13,50),
        depot(4,"linux","english",None,14,70),
        depot(5,"linux","",Some(43),15,256),
        depot(6,"linux","",Some(44),16,4096),
        model::DepotInfo { shared_install:true,..depot(7,"linux","",None,17,9000) },
        model::DepotInfo { low_violence:true,..depot(8,"linux","",None,18,9000) },
        model::DepotInfo { realm:"steamchina".into(),..depot(9,"linux","",None,19,9000) },
    ],..Default::default() };
    let owned=HashSet::from([42,43]);
    let mut req=InstallRequest {app_id:42, library:Default::default(),
        #[cfg(all(target_os="linux",target_arch="aarch64"))] target:None,
        steam_root:Default::default(), branch:"beta".into(),language:"french".into(),
        skip_dlc:vec![],add_dlc:vec![],platform:"linux".into()};
    let exact=new_install_estimate(&app,&owned,&req);
    assert_eq!(exact.total,Some(1330));
    assert_eq!(exact.manifests.iter().map(|r|r.0).collect::<Vec<_>>(),
        pick_depots(&app,&owned,&req,&HashSet::new()).iter().map(|d|d.id).collect::<Vec<_>>());
    req.skip_dlc.push(43);
    assert_eq!(new_install_estimate(&app,&owned,&req).total,Some(1074));
    req.branch="public".into();
    assert_eq!(new_install_estimate(&app,&owned,&req).total,Some(20));
    req.branch="beta".into();
    app.depots.push(model::DepotInfo { id:10,os:"linux".into(),..Default::default() });
    let partial=new_install_estimate(&app,&owned,&req);
    assert_eq!(partial.lower_bound,1074);
    assert_eq!(partial.total,None);
    assert_eq!(new_install_estimate(&app,&HashSet::new(),&req).total,None);
}

/// Depots installed before that should be removed on this update: DLC the user
/// turned off / no longer owns, or depots restricted to another Steam realm
/// (such as Steam China depots installed by an older version). Anything else
/// not picked (e.g. unknown to Steam's current app info) is left alone.
fn dropped_depots(app: &OwnedApp, owned: &HashSet<AppId>, req: &InstallRequest, old: &[(u32, u64)], picked: &HashSet<u32>) -> Vec<(u32, u64)> {
    old.iter()
        .filter(|(d, _)| !picked.contains(d))
        .filter(|(d, _)| {
            app.depots.iter().find(|x| x.id == *d).is_some_and(|x| {
                !x.is_global_realm() || x.dlc_app.is_some_and(|dlc| req.skip_dlc.contains(&dlc) || !owned.contains(&dlc))
            })
        })
        .copied()
        .collect()
}

pub(crate) fn cdn_proxy_config() -> depot::ProxyConfig {
    match net::connection::resolve_steam_proxy() {
        net::connection::ProxyResolution::Direct => depot::ProxyConfig::Direct,
        net::connection::ProxyResolution::Url(url) => depot::ProxyConfig::Url(url),
    }
}

fn filter_content_servers(
    servers: Vec<CContentServerDirectoryServerInfo>,
    app_ids: &[AppId],
) -> Vec<depot::Server> {
    servers
        .into_iter()
        .filter_map(|s| {
            let server_type = depot::ServerType::parse(s.r#type())?;
            if s.steam_china_only() || s.use_as_proxy() {
                return None;
            }
            if !s.allowed_app_ids.is_empty() && !app_ids.iter().any(|id| s.allowed_app_ids.contains(id)) {
                return None;
            }
            let host = s.host().trim().to_string();
            let raw_vhost = s.vhost().trim();
            let vhost = if raw_vhost.is_empty() { host.clone() } else { raw_vhost.to_string() };
            if !depot::cdn::valid_host(&host) || !depot::cdn::valid_host(&vhost) {
                return None;
            }
            let https_support = depot::HttpsSupport::parse(s.https_support());
            let weighted_load = s.weighted_load();
            let priority_class = s.priority_class();
            let cell_id = s.cell_id().max(0) as u32;
            Some(depot::Server {
                host,
                vhost,
                https: https_support.supports_https(),
                https_support,
                server_type,
                priority_class,
                load: weighted_load,
                weighted_load,
                allowed_app_ids: s.allowed_app_ids,
                cell_id,
                use_as_proxy: false,
            })
        })
        .collect()
}

pub async fn content_servers(conn: &Connection, cell_id: u32) -> Result<Vec<depot::Server>, String> {
    content_servers_for_apps(conn, cell_id, &[]).await.map_err(|e| e.to_string())
}

pub async fn content_servers_for_app(
    conn: &Connection,
    cell_id: u32,
    app_id: Option<AppId>,
) -> Result<Vec<depot::Server>, String> {
    let ids: Vec<AppId> = app_id.into_iter().collect();
    content_servers_for_apps(conn, cell_id, &ids).await.map_err(|e| e.to_string())
}

pub(crate) async fn content_servers_for_apps(
    conn: &Connection,
    cell_id: u32,
    app_ids: &[AppId],
) -> Result<Vec<depot::Server>, depot::Error> {
    let fetch = |cid: u32| async move {
        let r: CContentServerDirectoryGetServersForSteamPipeResponse = conn
            .call(
                "ContentServerDirectory.GetServersForSteamPipe#1",
                &CContentServerDirectoryGetServersForSteamPipeRequest {
                    cell_id: Some(cid),
                    max_servers: Some(40),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| cm_transport_error(&e).unwrap_or_else(|| depot::Error::Format(e.to_string())))?;
        let total = r.servers.len();
        let filtered = filter_content_servers(r.servers, app_ids);
        Ok::<(Vec<depot::Server>, usize), depot::Error>((filtered, total))
    };

    let (servers, mut total_returned) = fetch(cell_id).await?;
    if !servers.is_empty() {
        return Ok(servers);
    }
    if cell_id != 0 {
        tracing::info!(cell_id, total_returned, "no eligible servers in cell; falling back to global cell_id=0");
        let (global_servers, global_total) = fetch(0).await?;
        total_returned = total_returned.saturating_add(global_total);
        if !global_servers.is_empty() {
            return Ok(global_servers);
        }
    }
    Err(depot::Error::NoEligibleServers {
        cell_id,
        total_returned,
        https_only_filtered: 0,
    })
}

struct SteamCdnAuth {
    conn_rx: tokio::sync::watch::Receiver<Connection>,
    app_id: AppId,
}

impl SteamCdnAuth {
    async fn live_connection(conn_rx: &mut tokio::sync::watch::Receiver<Connection>) -> Option<Connection> {
        let current = conn_rx.borrow().clone();
        if !current.is_closed() {
            return Some(current);
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            match tokio::time::timeout(deadline - now, conn_rx.changed()).await {
                Ok(Ok(())) => {
                    let next = conn_rx.borrow().clone();
                    if !next.is_closed() {
                        return Some(next);
                    }
                }
                _ => return None,
            }
        }
    }
}

impl depot::cdn::AuthTokenProvider for SteamCdnAuth {
    fn token(&self, depot: u32, host: &str) -> depot::cdn::TokenFuture {
        let mut conn_rx = self.conn_rx.clone();
        let app_id = self.app_id;
        let host = host.to_string();
        Box::pin(async move {
            let req = CContentServerDirectoryGetCdnAuthTokenRequest {
                depot_id: Some(depot),
                host_name: Some(host),
                app_id: Some(app_id),
            };
            let mut conn = Self::live_connection(&mut conn_rx)
                .await
                .ok_or_else(|| "CM connection unavailable for CDN auth token".to_string())?;
            let reply: CContentServerDirectoryGetCdnAuthTokenResponse = match conn
                .call("ContentServerDirectory.GetCDNAuthToken#1", &req)
                .await
            {
                Ok(r) => r,
                Err(e) if e.is_retryable() || conn.is_closed() => {
                    // Retry once if the session reconnected or hit a transient CM hiccup while in flight.
                    if !conn.is_closed() {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                    if let Some(fresh) = Self::live_connection(&mut conn_rx).await {
                        conn = fresh;
                        conn.call("ContentServerDirectory.GetCDNAuthToken#1", &req)
                            .await
                            .map_err(|e| e.to_string())?
                    } else {
                        return Err(e.to_string());
                    }
                }
                Err(e) => return Err(e.to_string()),
            };
            let token = reply.token().trim().to_string();
            if token.is_empty() {
                Ok(None)
            } else {
                Ok(Some(depot::cdn::AuthToken {
                    token,
                    expiration_time: reply.expiration_time,
                }))
            }
        })
    }
}

pub(crate) fn cdn_auth_provider(conn: Connection, app_id: AppId) -> Arc<dyn depot::cdn::AuthTokenProvider> {
    let (_tx, rx) = tokio::sync::watch::channel(conn);
    cdn_auth_provider_live(rx, app_id)
}

pub(crate) fn cdn_auth_provider_live(
    conn_rx: tokio::sync::watch::Receiver<Connection>,
    app_id: AppId,
) -> Arc<dyn depot::cdn::AuthTokenProvider> {
    Arc::new(SteamCdnAuth { conn_rx, app_id })
}

struct SteamServerRefresher {
    conn_rx: tokio::sync::watch::Receiver<Connection>,
    cell_id: u32,
    app_ids: Vec<AppId>,
}

impl depot::cdn::ServerPoolRefresher for SteamServerRefresher {
    fn refresh(&self) -> depot::cdn::ServerRefreshFuture {
        let mut conn_rx = self.conn_rx.clone();
        let cell_id = self.cell_id;
        let app_ids = self.app_ids.clone();
        Box::pin(async move {
            let conn = SteamCdnAuth::live_connection(&mut conn_rx)
                .await
                .ok_or_else(|| "CM connection unavailable for server pool refresh".to_string())?;
            match content_servers_for_apps(&conn, cell_id, &app_ids).await {
                Ok(servers) => Ok(servers),
                Err(err) if err.is_retryable() || conn.is_closed() => {
                    if !conn.is_closed() {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                    if let Some(fresh) = SteamCdnAuth::live_connection(&mut conn_rx).await {
                        content_servers_for_apps(&fresh, cell_id, &app_ids)
                            .await
                            .map_err(|e| e.to_string())
                    } else {
                        Err(err.to_string())
                    }
                }
                Err(err) => Err(err.to_string()),
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareControl {
    Cancelled,
    Paused,
}

async fn wait_prepare_control(progress: &depot::Progress) -> PrepareControl {
    loop {
        if progress.cancel.load(Ordering::Acquire) {
            return PrepareControl::Cancelled;
        }
        if progress.paused.load(Ordering::Acquire) {
            return PrepareControl::Paused;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn wait_frozen_expired(frozen: Option<&FrozenDlcWorker>) {
    if let Some(review) = frozen {
        loop {
            if review.review_expired_at(std::time::Instant::now()) {
                return;
            }
            let remaining = review
                .expires
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_millis(50));
            tokio::time::sleep(remaining).await;
        }
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg_attr(not(test), allow(dead_code))]
async fn wait_if_paused(progress: &depot::Progress) -> Result<(), depot::Error> {
    wait_if_paused_for(progress, None).await
}

async fn wait_if_paused_for(
    progress: &depot::Progress,
    frozen: Option<&FrozenDlcWorker>,
) -> Result<(), depot::Error> {
    loop {
        if progress.cancel.load(Ordering::Acquire)
            || frozen.is_some_and(|review| review.review_expired_at(std::time::Instant::now()))
        {
            return Err(depot::Error::Cancelled);
        }
        if !progress.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Run an async `Preparing` step while honoring `progress.paused` and
/// `progress.cancel` immediately. If paused mid-RPC, drops the in-flight call,
/// suspends cleanly in `Paused` state (never returning `PausedFailure`), and
/// re-runs the step once resumed.
#[cfg_attr(not(test), allow(dead_code))]
async fn run_pausable<T, F, Fut>(progress: &depot::Progress, op: F) -> Result<T, depot::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, depot::Error>>,
{
    run_pausable_for(progress, None, op).await
}

async fn run_pausable_for<T, F, Fut>(
    progress: &depot::Progress,
    frozen: Option<&FrozenDlcWorker>,
    mut op: F,
) -> Result<T, depot::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, depot::Error>>,
{
    loop {
        wait_if_paused_for(progress, frozen).await?;
        tokio::select! {
            biased;
            _ = wait_frozen_expired(frozen) => return Err(depot::Error::Cancelled),
            sig = wait_prepare_control(progress) => match sig {
                PrepareControl::Cancelled => return Err(depot::Error::Cancelled),
                PrepareControl::Paused => continue,
            },
            res = op() => {
                // The RPC may complete between the 50 ms control ticks.
                // Retain only interrupted transport work while a pause
                // is actually held. Never turn an auth/storage error into
                // a successful wake, and never clear the pause here.
                if progress.cancel.load(Ordering::Acquire)
                    || frozen.is_some_and(|review| review.review_expired_at(std::time::Instant::now()))
                {
                    return Err(depot::Error::Cancelled);
                }
                if progress.paused.load(Ordering::Acquire)
                    && res.as_ref().is_err_and(pause_interrupted_read) {
                    continue;
                }
                return res;
            },
        }
    }
}

async fn call_cm_with_reconnect<T, F, Fut>(
    conn_rx: &mut tokio::sync::watch::Receiver<Connection>,
    mut op: F,
) -> Result<T, depot::Error>
where
    F: FnMut(Connection) -> Fut,
    Fut: std::future::Future<Output = Result<T, depot::Error>>,
{
    let conn = SteamCdnAuth::live_connection(conn_rx)
        .await
        .ok_or_else(|| depot::Error::Io(std::io::ErrorKind::NotConnected.into()))?;
    match op(conn.clone()).await {
        Ok(val) => Ok(val),
        Err(err) if err.is_retryable() || conn.is_closed() => {
            if !conn.is_closed() {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            let Some(fresh) = SteamCdnAuth::live_connection(conn_rx).await else {
                return Err(err);
            };
            op(fresh).await
        }
        Err(err) => Err(err),
    }
}

fn cm_transport_error(error: &net::Error) -> Option<depot::Error> {
    use std::io::ErrorKind::*;
    match error {
        net::Error::Disconnected | net::Error::Timeout => {
            Some(depot::Error::Io(NotConnected.into()))
        }
        net::Error::NoServers => Some(depot::Error::NoServers),
        net::Error::WebSocket(_) => error
            .classify()
            .is_retryable()
            .then(|| depot::Error::Io(ConnectionReset.into())),
        net::Error::Http(err) => (failure::is_http_transport(err) || error.classify().is_retryable())
            .then(|| depot::Error::Io(ConnectionReset.into())),
        net::Error::EResult(_, _) => (error.classify() == net::ErrorClass::ServiceTransient)
            .then(|| depot::Error::Io(ConnectionReset.into())),
        net::Error::Io(io_err) => {
            if io_err
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<net::ProxyTunnelError>())
                .is_some()
            {
                return error
                    .classify()
                    .is_retryable()
                    .then(|| depot::Error::Io(ConnectionReset.into()));
            }
            let kind = io_err.kind();
            // This EOF is from a CM RPC, not from a local manifest/file.
            // Carry typed transport authority without leaking endpoint details.
            if kind == UnexpectedEof {
                return Some(depot::Error::Io(ConnectionReset.into()));
            }
            if matches!(
                kind,
                ConnectionAborted
                    | ConnectionRefused
                    | ConnectionReset
                    | BrokenPipe
                    | NotConnected
                    | NetworkUnreachable
                    | HostUnreachable
                    | TimedOut
                    | Interrupted
            ) {
                Some(depot::Error::Io(kind.into()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn pause_interrupted_read(err: &depot::Error) -> bool {
    use std::io::ErrorKind::*;
    match err {
        depot::Error::Io(e) => matches!(
            e.kind(),
            Interrupted
                | TimedOut
                | ConnectionReset
                | ConnectionAborted
                | ConnectionRefused
                | BrokenPipe
                | NotConnected
                | NetworkUnreachable
                | HostUnreachable
        ),
        depot::Error::Http(e) => {
            failure::is_http_transport(e)
                || matches!(
                    err.classify(),
                    depot::ErrorClass::ProxyOrGateway | depot::ErrorClass::RateLimited
                )
        }
        depot::Error::NoServers => true,
        _ => false,
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DepotKeyError {
    #[error("your license doesn't include depot {0}")]
    Excluded(u32),
    #[error("{0}")]
    Transport(#[from] depot::Error),
    #[error("{0}")]
    Failed(String),
}

pub(crate) async fn depot_key(conn: &Connection, app: AppId, depot: u32) -> Result<Vec<u8>, DepotKeyError> {
    let reply = conn
        .request(emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY, &CMsgClientGetDepotDecryptionKey { depot_id: Some(depot), app_id: Some(app) })
        .await
        .map_err(|e| match cm_transport_error(&e) {
            Some(transport) => DepotKeyError::Transport(transport),
            None => DepotKeyError::Failed(e.to_string()),
        })?;
    let r: CMsgClientGetDepotDecryptionKeyResponse = reply.body().map_err(|e| DepotKeyError::Failed(e.to_string()))?;
    classify_depot_key(r, depot)
}

fn classify_depot_key(r: CMsgClientGetDepotDecryptionKeyResponse, depot: u32) -> Result<Vec<u8>, DepotKeyError> {
    if r.depot_id.is_some_and(|id| id != depot) {
        return Err(DepotKeyError::Failed(format!("depot {depot}: mismatched response")));
    }
    if r.eresult() == eresult::ACCESS_DENIED {
        // For content this means the license doesn't include this depot
        // (optional content, another region's files, a DLC you don't own).
        return Err(DepotKeyError::Excluded(depot));
    }
    if r.eresult() != eresult::OK {
        return Err(DepotKeyError::Failed(eresult::describe(r.eresult(), &format!("depot {depot}"))));
    }
    if r.depot_encryption_key().len() != 32 {
        return Err(DepotKeyError::Failed(format!("depot {depot}: invalid key length")));
    }
    Ok(r.depot_encryption_key().to_vec())
}

// Reject zero or failed manifest request codes as a hard error. Never forward
// transport details or server-provided text to reports or logs (numeric EResult only).
fn manifest_code(
    reply: net::Result<CContentServerDirectoryGetManifestRequestCodeResponse>,
    depot: u32,
    gid: u64,
) -> Result<u64, depot::Error> {
    match reply {
        Ok(r) => {
            let code = r.manifest_request_code();
            if code == 0 {
                tracing::warn!(depot, gid, "GetManifestRequestCode returned 0 (denied)");
                Err(depot::Error::ManifestRequestCodeDenied { depot, gid, eresult: 0 })
            } else {
                Ok(code)
            }
        }
        Err(e) => {
            let eresult = match e {
                net::Error::EResult(code, _) => code,
                _ => 0,
            };
            tracing::warn!(depot, gid, eresult, "GetManifestRequestCode failed");
            Err(depot::Error::ManifestRequestCodeDenied { depot, gid, eresult })
        }
    }
}

fn manifest_code_for_download(
    reply: net::Result<CContentServerDirectoryGetManifestRequestCodeResponse>,
    depot: u32,
    gid: u64,
) -> Result<u64, depot::Error> {
    if let Err(ref err) = reply
        && let Some(transport) = cm_transport_error(err)
    {
        tracing::warn!(depot, gid, "GetManifestRequestCode interrupted by CM transport error");
        return Err(transport);
    }
    manifest_code(reply, depot, gid)
}

async fn request_code_tracked(
    conn: &Connection,
    app: AppId,
    depot: u32,
    gid: u64,
    branch: &str,
) -> Result<u64, depot::Error> {
    let reply = conn
        .call(
            "ContentServerDirectory.GetManifestRequestCode#1",
            &CContentServerDirectoryGetManifestRequestCodeRequest {
                app_id: Some(app),
                depot_id: Some(depot),
                manifest_id: Some(gid),
                app_branch: Some(branch.to_string()),
                branch_password_hash: None,
            },
        )
        .await;
    manifest_code_for_download(reply, depot, gid)
}

// A successful refresh that returns the same code does not supersede the
// actual CDN refusal. A failed refresh is a newer, independent receipt:
// preserve its cancellation, denial, or interruption without inventing retry
// authority from the preceding HTTP response.
fn refreshed_manifest_code(
    attempted: u64, previous: Failure, refreshed: Result<u64, depot::Error>,
) -> Result<u64, Failure> {
    match refreshed {
        Ok(code) if code != attempted => Ok(code),
        Ok(_) => Err(previous),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn request_code(
    conn: &Connection,
    app: AppId,
    depot: u32,
    gid: u64,
    branch: &str,
) -> Result<u64, depot::Error> {
    request_code_with_password(conn, app, depot, gid, branch, None).await
}

pub(crate) async fn request_code_with_password(
    conn: &Connection,
    app: AppId,
    depot: u32,
    gid: u64,
    branch: &str,
    branch_password_hash: Option<&str>,
) -> Result<u64, depot::Error> {
    let reply = conn
        .call(
            "ContentServerDirectory.GetManifestRequestCode#1",
            &CContentServerDirectoryGetManifestRequestCodeRequest {
                app_id: Some(app),
                depot_id: Some(depot),
                manifest_id: Some(gid),
                app_branch: Some(branch.to_string()),
                branch_password_hash: branch_password_hash.map(str::to_string),
            },
        )
        .await;
    manifest_code(reply, depot, gid)
}

fn matches_manifest(manifest: &depot::Manifest, depot: u32, gid: u64) -> bool {
    depot != 0 && gid != 0 && manifest.depot == depot && manifest.gid == gid
}

/// Read what's installed now: depot -> manifest id (from the app manifest).
fn installed_manifests(apps: &Path, app_id: AppId) -> Vec<(u32, u64)> {
    let path = apps.join(format!("appmanifest_{app_id}.acf"));
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(doc) = vdf::parse(&text) else { return Vec::new() };
    doc.path(&["AppState", "InstalledDepots"])
        .map(|d| d.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_obj()?.u64("manifest")?))).collect())
        .unwrap_or_default()
}

pub fn status(app_id: AppId, p: &depot::Progress, speed: u64) -> DownloadStatus {
    let paused = p.paused.load(Ordering::Relaxed);
    let phase = p.phase();
    DownloadStatus {
        app_id,
        phase: match phase {
            depot::Phase::Preparing => DownloadPhase::Preparing,
            depot::Phase::Checking => DownloadPhase::Checking,
            depot::Phase::Downloading => DownloadPhase::Downloading,
            depot::Phase::Finishing => DownloadPhase::Finishing,
            depot::Phase::Done => DownloadPhase::Done,
        },
        downloaded: p.downloaded.load(Ordering::Relaxed),
        download_total: p.download_total.load(Ordering::Relaxed),
        disk_done: p.disk_done.load(Ordering::Relaxed),
        disk_total: p.disk_total.load(Ordering::Relaxed),
        // The moving-average window can outlive the transfer; checking
        // locally reused blocks or publishing must never look like network I/O.
        speed: if !paused && phase == depot::Phase::Downloading { speed } else { 0 },
        paused,
        error: None,
        reused: p.bytes_reused.load(Ordering::Relaxed),
        notes: p.notes.lock().map(|n| n.clone()).unwrap_or_default(),
        install_dir: None,
        disk_speed: 0,
    }
}

/// Read-only worker projection. No amount in this value can accept a command
/// or prove that a frozen installation plan was dispatched or committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferAmount {
    pub done: u64,
    pub total: Option<u64>,
}

impl TransferAmount {
    fn measured(done: u64, total: u64, final_denominator: bool) -> Self {
        Self { done, total: (final_denominator && total > 0 && done <= total).then_some(total) }
    }

    pub fn remaining(self) -> Option<u64> {
        self.total.and_then(|total| total.checked_sub(self.done))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferPause {
    Gameplay,
    Storage,
    Unspecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferActivity {
    Preparing,
    Checking,
    Downloading,
    DiskWrite,
    DiskReuse,
    Waiting,
    Paused(TransferPause),
    Offline,
    Finishing,
    LocalVerify,
    Failed,
    Queued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferReadback {
    pub phase: TransferActivity,
    pub network: TransferAmount,
    pub disk: TransferAmount,
    pub network_bps: u64,
    pub disk_bps: u64,
    pub reused_bytes: u64,
    pub eta_seconds: Option<u64>,
}

/// Consumes an already-admitted, exact worker sample (or an independent local
/// verification) only. A producer's Done tick is not a successful receipt:
/// publication is a separate actor event. Never mix the byte denominators.
pub fn transfer_readback(
    d: &DownloadStatus,
    online: bool,
    native_pause: Option<TransferPause>,
) -> TransferReadback {
    use DownloadPhase::*;
    let transfer = d.phase == Downloading;
    let verification = d.phase == Verifying;
    let network = TransferAmount::measured(
        if verification { 0 } else { d.downloaded }, d.download_total, transfer,
    );
    let disk = TransferAmount::measured(d.disk_done, d.disk_total, transfer || verification);
    // Local verification is independent of the download queue's pause state.
    let paused = if verification {
        None
    } else {
        native_pause.or_else(|| d.paused.then_some(TransferPause::Unspecified))
    };
    // Historical speed windows can outlive pause or equality on either axis.
    let live = paused.is_none() && d.error.is_none();
    // Depot planning reserves wire bytes before entering Downloading and
    // adds a reservation before falling back from failed local reuse.
    // Confirmed reuse with neither reserved nor received wire bytes is
    // therefore disk work; a historical network window is not new traffic.
    let disk_reuse = transfer && d.downloaded == 0 && d.download_total == 0 && d.reused > 0;
    let network_bps = if live && online && transfer && !disk_reuse && network.remaining() != Some(0) {
        d.speed
    } else { 0 };
    let disk_bps = if live && matches!(d.phase, Checking | Downloading | Verifying | Finishing)
        && disk.remaining() != Some(0) { d.disk_speed } else { 0 };
    let phase = if d.phase == Failed || d.error.is_some() {
        TransferActivity::Failed
    } else if matches!(d.phase, Finishing | Done) {
        TransferActivity::Finishing
    } else if d.phase == Queued {
        TransferActivity::Queued
    } else if let Some(reason) = paused {
        TransferActivity::Paused(reason)
    } else {
        match d.phase {
            Preparing => TransferActivity::Preparing,
            Checking => TransferActivity::Checking,
            Verifying => TransferActivity::LocalVerify,
            Downloading if !online => TransferActivity::Offline,
            Downloading if network_bps > 0 => TransferActivity::Downloading,
            Downloading if disk_reuse => TransferActivity::DiskReuse,
            Downloading if disk_bps > 0 => TransferActivity::DiskWrite,
            Downloading => TransferActivity::Waiting,
            Queued | Finishing | Done | Failed => unreachable!("handled above"),
        }
    };
    let eta_seconds = if phase == TransferActivity::Downloading && network_bps > 0 {
        network.remaining().filter(|&n| n > 0).map(|n| n.div_ceil(network_bps))
    } else { None };
    TransferReadback { phase, network, disk, network_bps, disk_bps,
        reused_bytes: if verification { 0 } else { d.reused }, eta_seconds }
}

#[cfg(test)]
mod ui_w14_transfer_readback {
    use super::*;

    #[test]
    fn wire_and_disk_denominators_are_independent_and_eta_is_wire_only() {
        let mut d = DownloadStatus { phase: DownloadPhase::Downloading, downloaded: 10,
            download_total: 70, speed: 20, disk_done: 64, disk_total: 800, disk_speed: 5,
            ..Default::default() };
        let active = transfer_readback(&d, true, None);
        assert_eq!(active.phase, TransferActivity::Downloading);
        assert_eq!(active.network.total, Some(70));
        assert_eq!(active.disk.total, Some(800));
        assert_eq!(active.eta_seconds, Some(3));
        d.downloaded = 70;
        let writing = transfer_readback(&d, true, None);
        assert_eq!(writing.phase, TransferActivity::DiskWrite);
        assert_eq!((writing.network_bps, writing.disk_bps, writing.eta_seconds), (0, 5, None));
        d.download_total = 0;
        d.downloaded = 0;
        d.reused = 56;
        let reused = transfer_readback(&d, true, None);
        assert_eq!(reused.phase, TransferActivity::DiskReuse);
        assert_eq!((reused.network.total, reused.reused_bytes), (None, 56));
        assert_eq!((reused.network_bps, reused.disk_bps, reused.eta_seconds), (0, 5, None));

        // A real wire sample with unknown denominator must not be demoted
        // to local reuse or given an invented ETA.
        d.downloaded = 9;
        let unknown_wire = transfer_readback(&d, true, None);
        assert_eq!(unknown_wire.phase, TransferActivity::Downloading);
        assert_eq!((unknown_wire.network.done, unknown_wire.network.total), (9, None));
        assert_eq!((unknown_wire.network_bps, unknown_wire.eta_seconds, unknown_wire.reused_bytes), (20, None, 56));

        // A failed reuse can reserve real wire work before the first byte.
        d.downloaded = 0;
        d.download_total = 40;
        let reserved_wire = transfer_readback(&d, true, None);
        assert_eq!(reserved_wire.phase, TransferActivity::Downloading);
        assert_eq!((reserved_wire.network_bps, reserved_wire.eta_seconds), (20, Some(2)));
    }

    #[test]
    fn local_verify_offline_pause_and_install_publication_never_look_like_download() {
        let mut d = DownloadStatus { phase: DownloadPhase::Verifying, downloaded: 10,
            download_total: 15, speed: 200, disk_done: 4, disk_total: 12, disk_speed: 5,
            reused: 2, ..Default::default() };
        for online in [true, false] {
            for paused in [false, true] {
                d.paused = paused;
                for native_pause in [None, Some(TransferPause::Gameplay), Some(TransferPause::Storage)] {
                    let verify = transfer_readback(&d, online, native_pause);
                    assert_eq!(verify.phase, TransferActivity::LocalVerify,
                        "online={online}, paused={paused}, native_pause={native_pause:?}");
                    assert_eq!((verify.network.done, verify.network.total, verify.network_bps), (0, None, 0));
                    assert_eq!((verify.disk.done, verify.disk.total, verify.disk_bps), (4, Some(12), 5));
                    assert_eq!((verify.reused_bytes, verify.eta_seconds), (0, None));
                }
            }
        }
        d.paused = false;
        d.phase = DownloadPhase::Downloading;
        assert_eq!(transfer_readback(&d, false, None).phase, TransferActivity::Offline);
        let paused = transfer_readback(&d, true, Some(TransferPause::Gameplay));
        assert_eq!(paused.phase, TransferActivity::Paused(TransferPause::Gameplay));
        assert_eq!((paused.network_bps, paused.disk_bps, paused.eta_seconds), (0, 0, None));
        d.phase = DownloadPhase::Done;
        assert_eq!(transfer_readback(&d, true, None).phase, TransferActivity::Finishing);
    }

    #[test]
    fn absent_inconsistent_and_unfinalized_totals_are_not_exact_zero_or_complete() {
        let mut d = DownloadStatus { phase: DownloadPhase::Downloading, downloaded: 20,
            download_total: 10, disk_done: 5, disk_speed: 4, ..Default::default() };
        let unproven = transfer_readback(&d, true, None);
        assert_eq!((unproven.network.total, unproven.disk.total, unproven.eta_seconds), (None, None, None));
        d.phase = DownloadPhase::Checking;
        d.disk_total = 10;
        let checking = transfer_readback(&d, true, None);
        assert_eq!((checking.phase, checking.disk.total, checking.network_bps), (TransferActivity::Checking, None, 0));
    }
}

/// A checking or publishing phase can do real writes without any network I/O.
pub(crate) fn sampled_status(app_id: AppId, p: &depot::Progress, net: u64, disk: u64) -> DownloadStatus {
    let mut value = status(app_id, p, net);
    if !value.paused && value.phase != DownloadPhase::Done {
        value.disk_speed = disk;
    }
    value
}

pub(crate) fn install_folder_name(app: &OwnedApp) -> Result<String, String> {
    if !app.install_dir.is_empty() {
        return depot::install::validate_folder_name(&app.install_dir).map_err(|e| e.to_string());
    }
    if app.name.is_empty() || app.name == "." || app.name == ".." || app.name.contains(['/', '\\', '\0']) {
        return Err(format!("unsafe app folder name: {:?}", app.name));
    }
    let sanitized: String = app
        .name
        .chars()
        .map(|c| if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    let trimmed = sanitized.trim_end_matches([' ', '.']);
    depot::install::validate_folder_name(trimmed).map_err(|e| e.to_string())
}

/// Run one install/update to completion.
pub async fn run(
    conn: Connection,
    app: OwnedApp,
    owned: HashSet<AppId>,
    req: InstallRequest,
    cell_id: u32,
    preferred_host: Option<String>,
    owner: u64,
    progress: Arc<depot::Progress>,
) -> Result<depot::Report, String> {
    let (_tx, conn_rx) = tokio::sync::watch::channel(conn);
    run_tracked(conn_rx, app, owned, req, cell_id, preferred_host, owner, progress)
        .await
        .map_err(|e| e.message)
}

/// Validate the explicitly requested install library without ever falling back
/// to `req.steam_root` (internal storage) when an external / SD card target is
/// unmounted, missing, read-only, or redirected.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
pub(crate) fn validate_install_library(req: &InstallRequest) -> Result<PathBuf, Failure> {
    use std::path::Component;
    if req.library.as_os_str().is_empty()
        || !req.library.is_absolute()
        || req.library.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(Failure::storage_message(format!(
            "Invalid install library path: {}",
            req.library.display()
        )));
    }
    let meta = std::fs::metadata(&req.library).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Failure::storage_message(format!(
                "Selected install library is unavailable or unmounted: {} (will not fall back to internal storage)",
                req.library.display()
            ))
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            Failure::storage_message(format!(
                "Permission denied for selected install library: {} (will not fall back to internal storage)",
                req.library.display()
            ))
        } else {
            Failure::storage_message(format!(
                "Selected install library is unavailable: {} ({e})",
                req.library.display()
            ))
        }
    })?;
    if !meta.is_dir() {
        return Err(Failure::storage_message(format!(
            "Selected install library is not a directory: {} (will not fall back to internal storage)",
            req.library.display()
        )));
    }
    if meta.permissions().readonly() {
        return Err(Failure::storage_message(format!(
            "Selected install library is read-only: {} (will not fall back to internal storage)",
            req.library.display()
        )));
    }
    if req.library != req.steam_root {
        if let (Ok(canon_lib), Ok(canon_root)) = (std::fs::canonicalize(&req.library), std::fs::canonicalize(&req.steam_root)) {
            if canon_lib == canon_root || canon_lib.starts_with(&canon_root) {
                return Err(Failure::storage_message(format!(
                    "Selected install library {} resolves inside internal storage {}; refusing silent redirect",
                    req.library.display(),
                    req.steam_root.display()
                )));
            }
        }
    }
    let steamapps = req.library.join("steamapps");
    if let Ok(apps_meta) = std::fs::metadata(&steamapps) {
        if !apps_meta.is_dir() {
            return Err(Failure::storage_message(format!(
                "Selected install library steamapps is not a directory: {}",
                steamapps.display()
            )));
        }
        if apps_meta.permissions().readonly() {
            return Err(Failure::storage_message(format!(
                "Selected install library is read-only: {} (will not fall back to internal storage)",
                steamapps.display()
            )));
        }
    }
    Ok(steamapps.join("common"))
}

// Only a validated Cloud-only QA session can intentionally resume a saved
// transfer in the real library. Transfer QA uses its isolated library and
// private play is excluded from this policy; all other installs are unchanged.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn requires_existing_qa_resume(cloud: bool, transfer: bool, private_play: bool) -> bool {
    cloud && !transfer && !private_play
}

/// Session-local frozen DLC worker. The Arc identities are private to the
/// active actor reservation and cannot be constructed from a restored queue.
pub(crate) struct FrozenDlcWorker {
    pub language: Option<crate::game_language::ContentRequest>,
    pub plan: Arc<FrozenDlcPlan>,
    pub live: Arc<std::sync::atomic::AtomicBool>,
    pub expires: std::time::Instant,
    pub ready: tokio::sync::mpsc::UnboundedSender<FrozenDlcReady>,
}

pub(crate) struct FrozenDlcReady {
    pub plan: Arc<FrozenDlcPlan>,
    pub progress: Arc<depot::Progress>,
    /// All manifest identities have been verified by the actual CDN decoder.
    pub resolved: Vec<(u32, u64)>,
    pub advance: tokio::sync::oneshot::Sender<bool>,
}

impl FrozenDlcWorker {
    fn current(&self) -> bool {
        self.live.load(Ordering::Acquire) && self.language.as_ref().is_none_or(|r| r.live())
    }
    pub(crate) fn review_expired_at(&self, now: std::time::Instant) -> bool {
        !self.current() || now >= self.expires
    }
    async fn authorize(&self, progress: &Arc<depot::Progress>, resolved: Vec<(u32,u64)>) -> Result<(), Failure> {
        if progress.cancel.load(Ordering::Acquire) { return Err(depot::Error::Cancelled.into()); }
        if self.review_expired_at(std::time::Instant::now()) || !self.plan.matches_target(&resolved) {
            return Err("Frozen DLC review expired or the target changed".into());
        }
        let (advance, reply) = tokio::sync::oneshot::channel();
        self.ready.send(FrozenDlcReady { plan: self.plan.clone(), progress: progress.clone(), resolved, advance })
            .map_err(|_| Failure::from("DLC actor no longer available".to_string()))?;
        let remaining = self.expires.saturating_duration_since(std::time::Instant::now());
        let granted = matches!(tokio::time::timeout(remaining, reply).await, Ok(Ok(true)));
        if progress.cancel.load(Ordering::Acquire) { return Err(depot::Error::Cancelled.into()); }
        if !granted || !self.current() {
            return Err("Frozen DLC admission was not granted".into());
        }
        Ok(())
    }
}

/// The cancel bit is owned by the original worker and publication lock.
/// Check it before any source or authorization read (and again afterwards).
/// The actor independently distinguishes a user's cancel from a revoked grant.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn frozen_before_write_gate(progress: &depot::Progress, current: impl FnOnce() -> bool) -> Result<(), depot::Error> {
    if progress.cancel.load(Ordering::Acquire) { return Err(depot::Error::Cancelled); }
    let current = current();
    if progress.cancel.load(Ordering::Acquire) { return Err(depot::Error::Cancelled); }
    if !current { return Err(depot::Error::Io(std::io::Error::other("Frozen DLC source or authorization changed"))); }
    Ok(())
}

/// The original source is compared under the exact opened writer directory,
/// never by resolving another drive or using a synthetic InstalledGame row.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn frozen_acf_bytes(app_id: AppId, apps: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let snapshot = || -> Option<(Vec<u8>, (u64,u64))> {
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(apps.join(format!("appmanifest_{}.acf", app_id))).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_FROZEN_DLC_ACF { return None; }
        let mut bytes = Vec::new();
        file.take(MAX_FROZEN_DLC_ACF + 1).read_to_end(&mut bytes).ok()?;
        (u64::try_from(bytes.len()).ok()? <= MAX_FROZEN_DLC_ACF)
            .then_some((bytes, (meta.dev(),meta.ino())))
    };
    let a=snapshot()?;
    (snapshot()?==a).then_some(a.0)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn frozen_source_pinned(plan: &FrozenDlcPlan, apps: &Path) -> bool {
    frozen_acf_bytes(plan.app_id,apps).is_some_and(|bytes| std::str::from_utf8(&bytes).is_ok_and(|text|
        frozen_acf_matches(text, plan.app_id, plan.installed_build, &plan.depot_manifests)))
}

/// Directory held from explicit review through the final readback. Keeping the
/// original FD alive rules out remove/recreate and inode reuse at the same path.
#[derive(Clone,Debug)]
pub struct LanguageCopy {
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    _dir: Arc<std::fs::File>,
    identity: (u64,u64),
}
impl PartialEq for LanguageCopy {fn eq(&self,other:&Self)->bool {self.identity==other.identity}}
impl Eq for LanguageCopy {}
#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub fn capture_language_copy(req:&InstallRequest) -> Option<LanguageCopy> {
    use std::os::unix::fs::MetadataExt;
    let file=odin::open(req).ok()?.game?;
    let meta=file.metadata().ok()?;
    meta.is_dir().then_some(LanguageCopy {_dir:Arc::new(file),identity:(meta.dev(),meta.ino())})
}

pub(crate) fn content_failure(e:&Failure) -> crate::game_language::ContentPhase {
    if e.kind==failure::FailureKind::Cancelled {crate::game_language::ContentPhase::Cancelled}
    else {crate::game_language::ContentPhase::Failed}
}

/// Reopen the original pinned volume, never a path from a completion notification.
pub(crate) fn language_mount_current(job:&crate::game_language::ContentBinding, completed:bool) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let p=&job.plan; let req=&p.request;
        let Ok(place)=odin::open(req) else {return false};
        use std::os::unix::fs::MetadataExt;
        let identity=place.game.as_ref().and_then(|dir|dir.metadata().ok()).map(|m|(m.dev(),m.ino()));
        if job.copy.as_ref().is_none_or(|p|Some(p.identity)!=identity) || job.from.install_dir != req.library.join("steamapps/common").join(&place.folder) {return false;}
        let Some(bytes)=frozen_acf_bytes(p.app_id,&place.apps) else{return false};
        let Ok(text)=std::str::from_utf8(&bytes) else{return false};
        // A pending different UserConfig beta cannot be applied by this language action.
        if vdf::parse(text).ok().and_then(|v|v.path(&["AppState","UserConfig"])
            .and_then(|o|o.str("BetaKey")).map(str::to_owned)).filter(|s|!s.is_empty())
            .as_deref().unwrap_or("public") != req.branch {return false;}
        let (build,manifests)=if completed {(job.target_build,&p.target_manifests)} else {(p.installed_build,&p.depot_manifests)};
        frozen_acf_matches(text,p.app_id,build,manifests)
            && crate::ipc::parse_language_content(p.app_id,&job.from.install_dir,text).is_some_and(|read|job.matches_mount(&read,completed))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {let _=(job,completed);false}
}

impl FrozenDlcPlan {
    /// Pin all caller-controlled request fields. The actor may attach a
    /// current release receipt to the already verified native Target, but
    /// cannot substitute its volume, folder, path or policy.
    pub(crate) fn same_worker_request(&self, req: &InstallRequest) -> bool {
        let orig = &self.request;
        let exact = orig.app_id == req.app_id && orig.library == req.library
            && orig.steam_root == req.steam_root && orig.branch == req.branch
            && orig.language == req.language && orig.platform == req.platform
            && orig.skip_dlc == req.skip_dlc && orig.add_dlc == req.add_dlc;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { exact && orig.target.as_ref().zip(req.target.as_ref()).is_some_and(|(a,b)| {
            let (mut a, mut b) = ((*a).clone(), (*b).clone());
            // The only fields the actor's ordinary pin receipt may add.
            a.release = None; b.release = None;
            a.retry = None; b.retry = None;
            a.pending_retry = None; b.pending_retry = None;
            a == b // includes actual LibraryId, folder and update-vs-fresh
        }) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { exact }
    }
}

/// Session-only entry point. Preserve typed storage failures until the job
/// has been either removed or placed on hold.
pub(crate) async fn run_tracked(
    conn_rx: tokio::sync::watch::Receiver<Connection>,
    app: OwnedApp,
    owned: HashSet<AppId>,
    req: InstallRequest,
    cell_id: u32,
    preferred_host: Option<String>,
    owner: u64,
    progress: Arc<depot::Progress>,
) -> Result<depot::Report, Failure> {
    run_tracked_frozen(conn_rx, app, owned, req, cell_id, preferred_host, owner, progress, None).await
}

pub(crate) async fn run_tracked_frozen(
    conn_rx: tokio::sync::watch::Receiver<Connection>,
    app: OwnedApp,
    owned: HashSet<AppId>,
    req: InstallRequest,
    cell_id: u32,
    preferred_host: Option<String>,
    owner: u64,
    progress: Arc<depot::Progress>,
    frozen: Option<FrozenDlcWorker>,
) -> Result<depot::Report, Failure> {
    if let Some(review) = &frozen {
        if progress.cancel.load(Ordering::Acquire) { return Err(depot::Error::Cancelled.into()); }
        if !review.current() || !review.plan.same_worker_request(&req) || review.plan.owner != owner
            || review.language.as_ref().is_some_and(|job|!job.catalog_matches(&app) || !language_mount_current(job,false))
            || !review.plan.is_well_formed() || !owned.contains(&req.app_id) {
            return Err("Frozen DLC review is no longer current".into());
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        return Err("Frozen DLC admission requires the native pinned library".into());
    }
    ACTIVE_THROTTLE_POLICY.write().unwrap_or_else(|e| e.into_inner()).attach(&progress);
    progress.set_phase(depot::Phase::Preparing);
    wait_if_paused_for(&progress, frozen.as_ref()).await?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (placement, writer) = odin::open_writer(&req)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(review) = &frozen {
        if placement.game.is_none() || !frozen_source_pinned(&review.plan, &placement.apps) {
            return Err("Frozen DLC source changed".into());
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (folder, common) = (placement.folder.clone(), placement.apps.join("common"));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let folder = install_folder_name(&app)?;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let common = validate_install_library(&req)?;
    let dir = depot::install::resolve_inside(&common, &folder)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let old = installed_manifests(&placement.apps, req.app_id);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let old = installed_manifests(&req.library.join("steamapps"), req.app_id);
    let on_disk: HashSet<u32> = old.iter().map(|(d, _)| *d).collect();
    let depots = pick_depots(&app, &owned, &req, &on_disk);
    if let Some(review) = &frozen {
        let resolved = depots.iter().map(|d| d.manifest(&req.branch).map(|(gid,_)|(d.id,gid)))
            .collect::<Option<Vec<_>>>().ok_or("Frozen DLC target manifest is unavailable")?;
        if !review.current() || !review.plan.matches_target(&resolved) {
            return Err("Frozen DLC target release changed".into());
        }
    }
    if depots.is_empty() {
        let system = if platform_for(&app, &req, &on_disk) == "linux" { "Linux" } else { "Windows" };
        return Err(format!("{} has no downloadable content for {system}", app.name).into());
    }
    let mut filter_app_ids = vec![app.app_id];
    for d in &depots {
        if let Some(dlc) = d.dlc_app {
            if !filter_app_ids.contains(&dlc) {
                filter_app_ids.push(dlc);
            }
        }
    }
    let mut servers = run_pausable_for(&progress, frozen.as_ref(), || {
        let mut rx = conn_rx.clone();
        let ids = filter_app_ids.clone();
        async move {
            call_cm_with_reconnect(&mut rx, |conn| {
                let ids = ids.clone();
                async move { content_servers_for_apps(&conn, cell_id, &ids).await }
            })
            .await
        }
    })
    .await?;
    // Prefer only a host in the current authenticated server catalog. A
    // persisted string is not an authorization to add a new content server.
    let valid_preferred = authorized_preferred_host(&mut servers, preferred_host);
    let mut cdn_builder = depot::Cdn::new(servers)
        .with_proxy(cdn_proxy_config())
        .with_progress(progress.clone())
        .with_auth_provider(cdn_auth_provider_live(conn_rx.clone(), app.app_id))
        .with_server_refresher(Arc::new(SteamServerRefresher {
            conn_rx: conn_rx.clone(),
            cell_id,
            app_ids: filter_app_ids.clone(),
        }));
    if let Some(host) = valid_preferred {
        cdn_builder = cdn_builder.with_preferred_host(host);
    }
    let cdn = Arc::new(cdn_builder);
    if cdn.server_count() == 0 {
        return Err(depot::Error::NoEligibleServers {
            cell_id,
            total_returned: 0,
            https_only_filtered: 0,
        }
        .into());
    }
    wait_if_paused_for(&progress, frozen.as_ref()).await?;
    cdn.rank().await;
    wait_if_paused_for(&progress, frozen.as_ref()).await?;

    let mut jobs = Vec::new();
    let mut installed = Vec::new();
    // Installed depots left untouched this time (couldn't get their key).
    let mut kept: Vec<(u32, u64, u64, Option<AppId>)> = Vec::new();
    let picked: HashSet<u32> = depots.iter().map(|d| d.id).collect();
    for d in depots {
        let Some((gid, size)) = d.manifest(&req.branch) else { continue };
        if frozen.as_ref().is_some_and(|review| review.review_expired_at(std::time::Instant::now())) {
            return Err("Frozen DLC session changed".into());
        }
        wait_if_paused_for(&progress, frozen.as_ref()).await?;
        let key_res: Result<Result<Vec<u8>, DepotKeyError>, depot::Error> = run_pausable_for(&progress, frozen.as_ref(), || {
            let mut rx = conn_rx.clone();
            let app_id = app.app_id;
            let depot_id = d.id;
            async move {
                call_cm_with_reconnect(&mut rx, |live_conn| async move {
                    match depot_key(&live_conn, app_id, depot_id).await {
                        Err(DepotKeyError::Transport(err)) => Err(err),
                        other => Ok(other),
                    }
                })
                .await
            }
        })
        .await;
        let key = match key_res? {
            Ok(k) => k,
            Err(DepotKeyError::Transport(err)) => return Err(err.into()),
            Err(DepotKeyError::Failed(e)) => return Err(e.into()),
            Err(e @ DepotKeyError::Excluded(_)) => {
                if frozen.is_some() { return Err("Frozen DLC target is not fully authorized".into()); }
                // Usually a depot this account doesn't own (optional content);
                // Steam's client skips these too. Shown on the Downloads page.
                tracing::info!("skipping depot {}: {e}", d.id);
                if let Ok(mut n) = progress.notes.lock() {
                    n.push(e.to_string());
                }
                // Already installed: keep it (and its record) as it is.
                if let Some((_, m)) = old.iter().find(|(dep, _)| *dep == d.id) {
                    kept.push((d.id, *m, 0, d.dlc_app));
                }
                continue;
            }
        };
        let code = run_pausable_for(&progress, frozen.as_ref(), || {
            let mut rx = conn_rx.clone();
            let app_id = app.app_id;
            let depot_id = d.id;
            let branch = req.branch.clone();
            async move {
                call_cm_with_reconnect(&mut rx, |live_conn| {
                    let branch = branch.clone();
                    async move { request_code_tracked(&live_conn, app_id, depot_id, gid, &branch).await }
                })
                .await
            }
        })
        .await?;
        wait_if_paused_for(&progress, frozen.as_ref()).await?;
        let manifest_attempt = std::sync::atomic::AtomicU32::new(0);
        let raw = match run_pausable_for(&progress, frozen.as_ref(), || {
            if manifest_attempt.fetch_add(1, Ordering::Relaxed) > 0 {
                cdn.reset_http_pool();
            }
            cdn.manifest(d.id, gid, code)
        })
        .await
        {
            Ok(raw) => raw,
            Err(err) if err.is_auth_forbidden() => {
                // MRCs rotate on 5-minute buckets; refresh MRC once on 401/403 before failing.
                wait_if_paused_for(&progress, frozen.as_ref()).await?;
                let fresh_code = run_pausable_for(&progress, frozen.as_ref(), || {
                    let mut rx = conn_rx.clone();
                    let app_id = app.app_id;
                    let depot_id = d.id;
                    let branch = req.branch.clone();
                    async move {
                        call_cm_with_reconnect(&mut rx, |fresh_conn| {
                            let branch = branch.clone();
                            async move {
                                request_code_tracked(&fresh_conn, app_id, depot_id, gid, &branch).await
                            }
                        })
                        .await
                    }
                })
                .await;
                let fresh_code = refreshed_manifest_code(code, err.into(), fresh_code)?;
                let retry_attempt = std::sync::atomic::AtomicU32::new(0);
                run_pausable_for(&progress, frozen.as_ref(), || {
                    if retry_attempt.fetch_add(1, Ordering::Relaxed) > 0 {
                        cdn.reset_http_pool();
                    }
                    cdn.manifest(d.id, gid, fresh_code)
                })
                .await?
            }
            Err(err) => return Err(err.into()),
        };
        let mut manifest = depot::Manifest::from_cdn(&raw)?;
        if !matches_manifest(&manifest, d.id, gid) {
            return Err("Depot manifest identity mismatch".into());
        }
        manifest.decrypt_names(&key)?;
        let old_manifest = old
            .iter()
            .find(|(dep, _)| *dep == d.id)
            .and_then(|&(dep, m)| {
                let bytes = std::fs::read(req.steam_root.join("depotcache").join(format!("{dep}_{m}.manifest"))).ok()?;
                depot::Manifest::parse(&bytes).ok().filter(|old| matches_manifest(old, dep, m) && !old.encrypted_names)
            });
        installed.push((d.id, gid, size.max(manifest.original_size), d.dlc_app));
        jobs.push(depot::DepotJob { depot: d.id, manifest, key, old: old_manifest });
    }
    if jobs.is_empty() {
        return Err("This account can't download any of this game's content".into());
    }

    // Make sure it fits (a rough upper bound: the full new size).
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let need = jobs.iter().try_fold(0u64, |sum, j| sum.checked_add(j.manifest.original_size)).ok_or("Invalid manifest size")?;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let need: u64 = jobs.iter().map(|j| j.manifest.original_size).sum();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if let Ok(free) = fs4::available_space(&req.library) {
        let have: u64 = dir_size(&dir);
        if need > free + have {
            return Err(format!("Not enough disk space: needs {} MB more", (need - free - have) / 1_048_576).into());
        }
    }

    let manifests: Vec<depot::Manifest> = jobs.iter().map(|j| j.manifest.clone()).collect();
    let dropped = dropped_depots(&app, &owned, &req, &old, &picked);
    // Installed depots neither updated nor removed keep their record.
    for (d, m) in &old {
        if !picked.contains(d) && !dropped.iter().any(|(x, _)| x == d) {
            kept.push((*d, *m, 0, app.depots.iter().find(|x| x.id == *d).and_then(|x| x.dlc_app)));
        }
    }
    installed.extend(kept.iter().copied());
    if let Some(review) = &frozen {
        // Verify the exact output set, including any unexpectedly retained
        // source depots. Metadata alone cannot authorize this gate.
        let actual = installed.iter().map(|(id, gid, _, _)| (*id, *gid)).collect::<Vec<_>>();
        let decoded = manifests.iter().map(|m| (m.depot, m.gid)).collect::<Vec<_>>();
        if !review.plan.matches_target(&actual) || !review.plan.matches_target(&decoded) {
            return Err("Frozen DLC actual target set changed".into());
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !frozen_source_pinned(&review.plan, &placement.apps) {
            return Err("Frozen DLC source changed during target verification".into());
        }
    }
    // A recorded depot may not have a new job (missing metadata or key).
    // Its old files still count as owned in BOTH cleanup paths.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let retained = {
        let cache = req.steam_root.join("depotcache");
        let names = retained_names(&kept, |depot, gid| {
            let bytes = std::fs::read(cache.join(format!("{depot}_{gid}.manifest"))).ok()?;
            depot::Manifest::parse(&bytes).ok()
        });
        protect_retained(&mut jobs, names.as_ref());
        if names.is_none() {
            tracing::warn!("retained depot ownership is unclear, skipping obsolete file removal");
        }
        names
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let retained = Some(HashSet::new());
    // A new install creates its folder; an update writes into the game's.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let fresh = !dir.exists();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let result = {
        let check = req.clone();
        let active = req.clone();
        let depot_gids: Vec<(u32, u64)> = jobs.iter().map(|j| (j.depot, j.manifest.gid)).collect();
        let manifest_hash = depot::install::manifest_hash_for_jobs(&jobs);
        let parts = depot::install::owned_parts::Parts::resumable(
            req.app_id,
            depot_gids,
            manifest_hash,
            move || {
                odin::open(&active)
                    .and_then(|p| p.game.ok_or(local::odin_storage::StorageError::GameMissing))
                    .map_err(|e| depot::Error::Io(std::io::Error::other(e)))
            },
        );
        // Use the already-validated, process-pinned Scope, never raw env flags.
        // This opts into read-only stage/version checks before install preflight
        // may create directories, and revalidation before resuming writes.
        let parts = if requires_existing_qa_resume(
            crate::store::qa_cloud_dir().is_some(),
            crate::store::qa_transfer_dir().is_some(),
            crate::store::qa_play_active(),
        ) {
            parts.require_existing_resume()
        } else {
            parts
        };
        let finish = lepton::install_plan(&req, &folder, &writer, &mut jobs, retained.as_ref())?;
        let reviewed = frozen.as_ref().map(|review| (review.plan.clone(), review.live.clone(),review.language.clone()));
        let pinned_apps = placement.apps.clone();
        if let Some(review) = &frozen {
            let final_jobs = jobs.iter().map(|j| (j.depot, j.manifest.gid)).collect::<Vec<_>>();
            if !review.plan.matches_target(&final_jobs) || !frozen_source_pinned(&review.plan, &pinned_apps) {
                return Err("Frozen DLC plan changed before queue admission".into());
            }
            review.authorize(&progress, final_jobs).await?;
        }
        let reviewed_progress = progress.clone();
        depot::install::install_recorded_finishing(
            cdn, &dir, jobs, progress, writer.clone(), Arc::new(parts),
            move |parts| {
                if let Some((plan, live, language)) = &reviewed {
                    frozen_before_write_gate(&reviewed_progress, ||
                        live.load(Ordering::Acquire)
                        && language.as_ref().is_none_or(|job| language_mount_current(job,false))
                        && frozen_source_pinned(plan, &pinned_apps)
                        && odin::open(&check).ok().is_some_and(|p| p.game.is_some()))?;
                }
                odin::before_write(&check, parts)
            }, finish,
        ).await
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let result = depot::install(cdn, &dir, jobs, progress).await;
    let report = match result {
        Ok(r) => r,
        Err(depot::Error::Cancelled) => {
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                remove_unfinished_from(&common, &dir, fresh);
                let added: Vec<&depot::Manifest> = manifests.iter().filter(|m| !on_disk.contains(&m.depot)).collect();
                if !fresh && !added.is_empty() {
                    remove_added(&req, &dir, &added, &old);
                }
            }
            return Err(depot::Error::Cancelled.into());
        }
        Err(e) => return Err(e.into()),
    };

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let completed = odin::open(&req)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if completed.game.is_none() {
        return Err(local::odin_storage::StorageError::GameMissing.into());
    }
    // A previous partial file does not belong to this invocation.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    remove_unfinished_from(&common, &dir, false);
    if frozen.as_ref().is_some_and(|w|w.language.as_ref().is_some_and(|j|!w.current() || !language_mount_current(j,false))) {
        return Err("Language content source or authorization changed before publication".into());
    }
    if !dropped.is_empty() {
        remove_dropped(&req, &dir, &dropped, &manifests, retained.as_ref());
    }
    // Leave the same records Steam does, so both clients agree.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let cache = req.steam_root.join("depotcache");
        let _ = std::fs::create_dir_all(&cache);
        for m in &manifests {
            let _ = std::fs::write(cache.join(format!("{}_{}.manifest", m.depot, m.gid)), m.to_bytes());
        }
    }
    // platform_for must see the pre-operation on-disk set, not the resulting
    // retained depots (which may include other platforms).
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let required = lepton::publish_after_evidence(
        || lepton::prepare_install_evidence(&req, &manifests).map_err(Failure::from),
        || write_app_manifest(&req, &app, &folder, &installed, need, owner,
            platform_for(&app, &req, &on_disk)).map_err(Failure::from),
    )?;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    write_app_manifest(&req, &app, &folder, &installed, need, owner, platform_for(&app, &req, &on_disk))?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    odin::cache_manifests(&req, &manifests, required);
    Ok(report)
}

fn depot_path(name: &str) -> String {
    name.replace('\\', "/").to_lowercase()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn retained_names(
    kept: &[(u32, u64, u64, Option<AppId>)],
    mut cached: impl FnMut(u32, u64) -> Option<depot::Manifest>,
) -> Option<HashSet<String>> {
    let mut names = HashSet::new();
    for &(depot, gid, _, _) in kept {
        let manifest = cached(depot, gid)?;
        if !matches_manifest(&manifest, depot, gid) || manifest.encrypted_names || manifest.files.is_empty() {
            return None;
        }
        names.extend(manifest.files.iter().map(|f| depot_path(&f.name)));
    }
    Some(names)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn protect_retained(jobs: &mut [depot::DepotJob], retained: Option<&HashSet<String>>) {
    if retained.is_some_and(|files| files.is_empty()) { return; }
    for job in jobs {
        let Some(old) = &mut job.old else { continue };
        let current: HashSet<_> = job.manifest.files.iter().map(|f| depot_path(&f.name)).collect();
        old.files.retain(|f| {
            let key = depot_path(&f.name);
            current.contains(&key) || retained.is_some_and(|owners| !owners.contains(&key))
        });
    }
}

/// Delete the files of depots that are no longer installed (a DLC turned
/// off), except files another installed depot still has.
fn remove_dropped(req: &InstallRequest, dir: &Path, dropped: &[(u32, u64)], kept: &[depot::Manifest], retained: Option<&HashSet<String>>) {
    let Some(retained) = retained else { return };
    let keep: HashSet<String> = kept.iter().flat_map(|m| m.files.iter().map(|f| depot_path(&f.name))).collect();
    let cache = req.steam_root.join("depotcache");
    for (depot, gid) in dropped {
        let Some(m) = std::fs::read(cache.join(format!("{depot}_{gid}.manifest"))).ok()
            .and_then(|b| depot::Manifest::parse(&b).ok())
            .filter(|m| !m.encrypted_names && matches_manifest(m, *depot, *gid)) else {
            tracing::warn!("depot {depot} dropped but its manifest isn't cached; its files stay");
            continue;
        };
        let mut removed = 0;
        for f in m.files.iter().filter(|f| !f.directory) {
            let key = depot_path(&f.name);
            if keep.contains(&key) || retained.contains(&key) {
                continue;
            }
            if let Ok(path) = depot::install::resolve_inside(dir, &f.name)
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
        tracing::info!("depot {depot} no longer installed: removed {removed} files");
    }
}

/// After a cancelled update: delete the files of depots it was adding,
/// except files the depots installed before also have.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn remove_added(req: &InstallRequest, dir: &Path, added: &[&depot::Manifest], before: &[(u32, u64)]) {
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let cache = req.steam_root.join("depotcache");
    let keep: HashSet<String> = before
        .iter()
        .filter_map(|(d, g)| std::fs::read(cache.join(format!("{d}_{g}.manifest"))).ok().and_then(|b| depot::Manifest::parse(&b).ok()))
        .flat_map(|m| m.files.into_iter().map(|f| norm(&f.name)))
        .collect();
    let mut removed = 0;
    for m in added {
        for f in m.files.iter().filter(|f| !f.directory && !keep.contains(&norm(&f.name))) {
            if let Ok(path) = depot::install::resolve_inside(dir, &f.name)
                && std::fs::remove_file(path).is_ok()
            {
                removed += 1;
            }
        }
    }
    tracing::info!("cancelled: removed {removed} files of depots this update was adding");
}

/// After a cancelled download: delete the folder of a new install, or just
/// the unfinished `*.sirpart` files of an update (the game stays playable).
#[cfg(test)]
fn remove_unfinished(req: &InstallRequest, dir: &Path, fresh: bool) {
    remove_unfinished_from(&req.library.join("steamapps/common"), dir, fresh);
}

#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn remove_unfinished_from(common: &Path, dir: &Path, fresh: bool) {
    // Only ever inside <library>/steamapps/common/<game>.
    if let Err(e) = local::validate_common_child(common, dir) {
        tracing::warn!("cancelled: {e}");
        return;
    }
    let Ok(common_meta) = std::fs::symlink_metadata(common) else {
        return;
    };
    if local::is_symlink_or_reparse(&common_meta) || !common_meta.is_dir() {
        tracing::warn!("cancelled: refusing symlink or non-directory {}", common.display());
        return;
    }
    let dir_meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!("cancelled: couldn't inspect {}: {e}", dir.display());
            return;
        }
    };
    if local::is_symlink_or_reparse(&dir_meta) {
        if fresh {
            match local::unlink_symlink_or_junction(dir, &dir_meta) {
                Ok(()) => tracing::info!("cancelled: unlinked symlink {}", dir.display()),
                Err(e) => tracing::warn!("cancelled: couldn't unlink {}: {e}", dir.display()),
            }
        } else {
            tracing::warn!("cancelled: refusing to walk symlink {}", dir.display());
        }
        return;
    }
    if !dir_meta.is_dir() {
        return;
    }
    let (Ok(canon_common), Ok(canon_dir)) = (common.canonicalize(), dir.canonicalize()) else {
        tracing::warn!("cancelled: couldn't canonicalize {}", dir.display());
        return;
    };
    if canon_dir == canon_common || canon_dir.parent() != Some(canon_common.as_path()) {
        tracing::warn!("cancelled: refusing {} outside {}", dir.display(), common.display());
        return;
    }
    if fresh {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => tracing::info!("cancelled: removed {}", dir.display()),
            Err(e) => tracing::warn!("cancelled: couldn't remove {}: {e}", dir.display()),
        }
        return;
    }
    let mut stack = vec![dir.to_path_buf()];
    let mut freed = 0u64;
    while let Some(d) = stack.pop() {
        let Ok(dm) = std::fs::symlink_metadata(&d) else { continue };
        if local::is_symlink_or_reparse(&dm) || !dm.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(em) = std::fs::symlink_metadata(&path) else { continue };
            if local::is_symlink_or_reparse(&em) {
                continue;
            }
            if em.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "sirpart") {
                freed += em.len();
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    tracing::info!("cancelled: removed {} MB of unfinished files in {}", freed / 1_048_576, dir.display());
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => stack.push(e.path()),
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
    }
    total
}

fn write_app_manifest(req: &InstallRequest, app: &OwnedApp, install_dir: &str, depots: &[(u32, u64, u64, Option<AppId>)], size: u64, owner: u64, platform: &str) -> std::io::Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let build = app.branches.iter().find(|b| b.name == req.branch).map(|b| b.build_id).unwrap_or(0);
    let mut installed = vdf::Obj::default();
    for (depot, gid, size, dlc) in depots {
        let mut d = vdf::Obj::default().with("manifest", gid.to_string()).with("size", size.to_string());
        if let Some(dlc) = dlc {
            d = d.with("dlcappid", dlc.to_string());
        }
        installed = installed.with_obj(&depot.to_string(), d);
    }
    let mut user = vdf::Obj::default().with("language", &req.language);
    if req.branch != "public" {
        user = user.with("BetaKey", &req.branch);
    }
    // The actual published main-game depot set, after successful content
    // installation, is the only authority for a mounted language. A retained
    // DLC or unrelated OS/manifest cannot acknowledge this request.
    let actual: Vec<_> = depots.iter().filter(|(_,_,_,dlc)| dlc.is_none())
        .map(|(id,gid,_,_)| (*id,*gid)).collect();
    let proves = |language: &str| crate::game_language::content_target(app,platform,&req.branch,language)
        .is_some_and(|target| crate::game_language::content_proven(&target,&actual));
    let prior = req.library.join("steamapps/common").join(install_dir);
    let old = crate::ipc::manifest_language_content(app.app_id,&prior)
        .filter(|s| s.owner == Some(owner) && s.branch == req.branch);
    let mounted_language = crate::game_language::canonical_token(&req.language)
        .filter(|l| proves(l))
        .or_else(|| {
            // Keep a recorded mount only when the newly published main-game
            // depots still prove it. This path cannot authorize a new selection.
            old.filter(|s| crate::game_language::content_platform(app, &s.depots, s.platform.as_deref()) == Some(platform))
                .and_then(|s| s.mounted)
                .filter(|l| crate::game_language::mounted_content_proven(
                    app, platform, &req.branch, l, &actual,
                ))
        });
    let mut mounted = vdf::Obj::default().with("AuroraPlatform", platform);
    if req.branch != "public" { mounted = mounted.with("BetaKey", &req.branch); }
    if let Some(lang) = mounted_language { mounted = mounted.with("language", lang); }
    let state = vdf::Obj::default()
        .with("appid", app.app_id.to_string())
        .with("universe", "1")
        .with("name", &app.name)
        .with("StateFlags", "4")
        .with("installdir", install_dir)
        .with("LastUpdated", now.to_string())
        .with("SizeOnDisk", size.to_string())
        .with("buildid", build.to_string())
        .with("LastOwner", owner.to_string())
        .with("AutoUpdateBehavior", "0")
        .with_obj("InstalledDepots", installed)
        .with_obj("UserConfig", user)
        .with_obj("MountedConfig", mounted);
    let doc = vdf::Obj::default().with_obj("AppState", state);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return odin::publish(req, &vdf::write(&doc));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        use std::io::Write;
        let steamapps = req.library.join("steamapps");
        std::fs::create_dir_all(&steamapps)?;
        let acf = steamapps.join(format!("appmanifest_{}.acf", app.app_id));
        let mut tmp = tempfile::Builder::new()
            .prefix(&format!(".appmanifest_{}.", app.app_id))
            .suffix(".tmp")
            .tempfile_in(&steamapps)?;
        tmp.write_all(vdf::write(&doc).as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&acf).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_recorded_mount_survives_new_denial_only_for_same_receipt_and_content() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("steamapps/common/Demo");
        std::fs::create_dir_all(&folder).unwrap();
        let req = InstallRequest {
            app_id: 42, library: root.path().to_owned(), steam_root: root.path().to_owned(),
            branch: "public".into(), language: "japanese".into(), platform: "linux".into(),
            skip_dlc: vec![], add_dlc: vec![],
        };
        let allowed = OwnedApp {
            app_id: 42, name: "Demo".into(), install_dir: "Demo".into(),
            supported_languages: vec!["japanese".into()],
            branches: vec![model::Branch { name: "public".into(), build_id: 4, ..Default::default() }],
            depots: vec![model::DepotInfo {
                id: 43, language: "japanese".into(), manifests: vec![("public".into(), 77, 4096)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut denied = allowed.clone();
        denied.denied_languages.push("japanese".into());
        let publish = |app: &OwnedApp, owner: u64, gid: u64, platform: &str| {
            write_app_manifest(&req, app, "Demo", &[(43, gid, 4096, None)], 4096, owner, platform).unwrap();
            crate::ipc::manifest_language_content(42, &folder).unwrap().mounted
        };
        assert_eq!(publish(&denied, 11, 77, "linux"), None);
        for (owner, gid, os, retained) in [
            (11, 77, "linux", true), (12, 77, "linux", false),
            (11, 78, "linux", false), (11, 77, "windows", false),
        ] {
            assert_eq!(publish(&allowed, 11, 77, "linux").as_deref(), Some("japanese"));
            assert_eq!(publish(&denied, owner, gid, os).as_deref(), retained.then_some("japanese"));
        }
    }

    #[test]
    fn w115_existing_stage_resume_only_for_cloud_without_transfer_or_play() {
        // Exhaust all scope combinations (including invalid combinations
        // defensively) with no environment changes or real library access.
        for (cloud, transfer, private_play, expected) in [
            (false, false, false, false), // Ordinary production.
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (true, false, false, true), // Validated Cloud-only Saved resume.
            (true, false, true, false), // Private play in cloud mode.
            (true, true, false, false), // Transfer mode also has a cloud root.
            (true, true, true, false),  // Transfer mode with private play.
        ] {
            assert_eq!(
                requires_existing_qa_resume(cloud, transfer, private_play),
                expected,
                "cloud={cloud}, transfer={transfer}, private_play={private_play}"
            );
        }
    }

    #[test]
    fn wave9_local_reuse_and_publication_never_inflate_network_rate() {
        let p = depot::Progress::default();
        p.bytes_reused.store(8192, Ordering::Relaxed);
        for phase in [depot::Phase::Preparing, depot::Phase::Checking, depot::Phase::Finishing, depot::Phase::Done] {
            p.set_phase(phase);
            let d = status(7, &p, 99);
            assert_eq!((d.reused, d.speed, d.downloaded), (8192, 0, 0));
        }
        p.set_phase(depot::Phase::Downloading);
        assert_eq!(status(7, &p, 99).speed, 99);
        p.paused.store(true, Ordering::Relaxed);
        assert_eq!(status(7, &p, 99).speed, 0);
    }

    #[test]
    fn manifest_code_preserves_successful_zero_and_nonzero_replies() {
        for zero in [None, Some(0)] {
            let reply = CContentServerDirectoryGetManifestRequestCodeResponse { manifest_request_code: zero };
            let err = manifest_code(Ok(reply), 42, 99).unwrap_err();
            assert!(matches!(err, depot::Error::ManifestRequestCodeDenied { depot: 42, gid: 99, eresult: 0 }));
        }
        let ok_reply = CContentServerDirectoryGetManifestRequestCodeResponse { manifest_request_code: Some(u64::MAX) };
        assert_eq!(manifest_code(Ok(ok_reply), 42, 99).unwrap(), u64::MAX);
    }

    #[test]
    fn w52_refresh_receipt_supersedes_old_cdn_failure_without_inventing_retry_authority() {
        use failure::FailureKind;
        use std::io::ErrorKind;
        let previous = || Failure {
            message: depot::cdn::CDN_AUTH_TERMINAL_NOTICE.to_owned(),
            kind: FailureKind::CdnAuth,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: None,
        };
        assert_eq!(refreshed_manifest_code(17, previous(), Ok(18)).unwrap(), 18);
        let same = refreshed_manifest_code(17, previous(), Ok(17)).unwrap_err();
        assert_eq!(same.kind, FailureKind::CdnAuth);
        assert!(!same.is_transient_network());

        for (receipt, kind, may_reconnect) in [
            (depot::Error::Cancelled, FailureKind::Cancelled, false),
            (depot::Error::ManifestRequestCodeDenied { depot: 1, gid: 2, eresult: 15 },
                FailureKind::ManifestRequestCodeDenied, false),
            (depot::Error::Io(ErrorKind::Interrupted.into()), FailureKind::InterruptedTransfer, false),
            (depot::Error::Io(ErrorKind::ConnectionReset.into()), FailureKind::Network, true),
        ] {
            let current = refreshed_manifest_code(17, previous(), Err(receipt)).unwrap_err();
            assert_eq!(current.kind, kind);
            assert_eq!(current.is_transient_network(), may_reconnect);
            if kind == FailureKind::Cancelled {
                assert_eq!(crate::DownloadFinishError::from(current), crate::DownloadFinishError::Cancelled);
            } else {
                assert!(current.is_resumable_hold());
            }
        }
    }

    #[test]
    fn manifest_code_failure_never_becomes_a_request_or_exposes_service_text() {
        for (error, expected_eresult) in [
            (net::Error::Timeout, 0),
            (net::Error::Disconnected, 0),
            (net::Error::Truncated, 0),
            (net::Error::EResult(2, "private server detail".into()), 2),
        ] {
            let err = manifest_code(Err(error), 7, 88).unwrap_err();
            assert!(matches!(
                err,
                depot::Error::ManifestRequestCodeDenied { depot: 7, gid: 88, eresult } if eresult == expected_eresult
            ));
            let text = format!("{err} | {err:?}");
            assert!(!text.contains("private server detail"), "{text}");
        }
    }

    #[tokio::test]
    async fn manifest_code_s4_3_l08_11_cm_transport_errors_stay_transient_and_pausable() {
        for err in [
            net::Error::Disconnected,
            net::Error::Timeout,
            net::Error::NoServers,
            net::Error::Io(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "private-cm-ip")),
            net::Error::Io(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "private-cm-ip")),
        ] {
            let depot_err = manifest_code_for_download(Err(err), 7, 88).unwrap_err();
            assert!(pause_interrupted_read(&depot_err));
            let failure = Failure::from(depot_err);
            assert!(failure.is_transient_network());
            assert!(!failure.message.contains("private-cm-ip"));
        }

        // A file EOF is not proof of disconnection; only the CM boundary can promote it.
        assert!(!Failure::from(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)).is_transient_network());

        // Server EResult denials and protocol truncation remain non-transport denials.
        for (err, expected_eresult) in [
            (net::Error::EResult(15, "secret server detail".into()), 15),
            (net::Error::Truncated, 0),
        ] {
            let depot_err = manifest_code_for_download(Err(err), 7, 88).unwrap_err();
            assert!(matches!(
                depot_err,
                depot::Error::ManifestRequestCodeDenied { depot: 7, gid: 88, eresult }
                    if eresult == expected_eresult
            ));
            let failure = Failure::from(depot_err);
            assert!(!failure.is_transient_network());
            assert!(!failure.message.contains("secret server detail"));
        }

        // Live closed CM connection maps content_servers_for_apps, depot_key, and request_code_tracked
        // to transient network failures rather than unrecoverable Format/Other errors.
        let closed = Connection::closed();
        let cs_err = content_servers_for_apps(&closed, 47, &[1281930]).await.unwrap_err();
        assert!(pause_interrupted_read(&cs_err));
        assert!(Failure::from(cs_err).is_transient_network());

        let dk_err = depot_key(&closed, 1281930, 1281931).await.unwrap_err();
        let DepotKeyError::Transport(dk_depot) = dk_err else {
            panic!("expected DepotKeyError::Transport on closed CM, got {dk_err:?}");
        };
        assert!(pause_interrupted_read(&dk_depot));
        assert!(Failure::from(dk_depot).is_transient_network());

        let rc_err = request_code_tracked(&closed, 1281930, 1281931, 999, "public").await.unwrap_err();
        assert!(pause_interrupted_read(&rc_err));
        assert!(Failure::from(rc_err).is_transient_network());

        // When pause races a CM disconnect during depot_key/request_code inside run_pausable,
        // the step suspends cleanly instead of failing, and succeeds once unpaused.
        let progress = depot::Progress::default();
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let fut = run_pausable(&progress, || async {
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                progress.paused.store(true, Ordering::Release);
                match depot_key(&Connection::closed(), 1281930, 1281931).await {
                    Err(DepotKeyError::Transport(e)) => Err(e),
                    other => Ok(other),
                }
            } else {
                Ok(Ok(vec![0xAB; 32]))
            }
        });
        tokio::pin!(fut);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(75), &mut fut).await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        progress.paused.store(false, Ordering::Release);
        assert_eq!(fut.await.unwrap().unwrap(), vec![0xAB; 32]);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn selection_uses_available_branch_s4_3_l11_08_update_publishes_new_build_and_depots() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("steamapps");
        std::fs::create_dir_all(&apps).unwrap();

        let mk_depot = |id, gid: u64, size: u64, dlc: Option<u32>| model::DepotInfo {
            id,
            os: "linux".into(),
            arch: "64".into(),
            dlc_app: dlc,
            manifests: vec![("public".into(), gid, size)],
            ..Default::default()
        };
        let app_v1 = OwnedApp {
            app_id: 1281930,
            name: "tModLoader".into(),
            install_dir: "tModLoader".into(),
            branches: vec![model::Branch { name: "public".into(), build_id: 27_054_496, ..Default::default() }],
            depots: vec![mk_depot(1281931, 1001, 4096, None)],
            ..Default::default()
        };
        let req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 1281930,
            library: root.path().to_path_buf(),
            steam_root: root.path().to_path_buf(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };

        // Initial install writes appmanifest with v1 buildid and depot manifest 1001.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        write_app_manifest(&req, &app_v1, "tModLoader", &[(1281931, 1001, 4096, None)], 4096, 76561197960265729, "linux").unwrap();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        std::fs::write(
            apps.join("appmanifest_1281930.acf"),
            "\"AppState\" { \"appid\" \"1281930\" \"buildid\" \"27054496\" \"InstalledDepots\" { \"1281931\" { \"manifest\" \"1001\" \"size\" \"4096\" } } }",
        ).unwrap();

        let on_disk_v1 = installed_manifests(&apps, 1281930);
        assert_eq!(on_disk_v1, vec![(1281931, 1001)]);
        let installed_ids: HashSet<u32> = on_disk_v1.iter().map(|(d, _)| *d).collect();

        // Update candidate v2 advances build_id and manifest gid; owned-but-uninstalled DLC is not forced in.
        let app_v2 = OwnedApp {
            branches: vec![model::Branch { name: "public".into(), build_id: 27_054_497, ..Default::default() }],
            depots: vec![mk_depot(1281931, 1002, 8192, None), mk_depot(1281932, 2001, 1024, Some(9999))],
            ..app_v1
        };
        let owned = HashSet::from([1281930, 9999]);
        let picked = pick_depots(&app_v2, &owned, &req, &installed_ids);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].id, 1281931);
        assert_eq!(picked[0].manifest("public"), Some((1002, 8192)));
        assert_eq!(platform_for(&app_v2, &req, &installed_ids), "linux");

        // After update publishes v2 manifest, installed_manifests reflects the updated gid.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            write_app_manifest(&req, &app_v2, "tModLoader", &[(1281931, 1002, 8192, None)], 8192, 76561197960265729, "linux").unwrap();
            assert_eq!(installed_manifests(&apps, 1281930), vec![(1281931, 1002)]);
            let acf = std::fs::read_to_string(apps.join("appmanifest_1281930.acf")).unwrap();
            let doc = vdf::parse(&acf).unwrap();
            assert_eq!(doc.path(&["AppState"]).and_then(|s| s.u64("buildid")), Some(27_054_497));
            assert_eq!(doc.path(&["AppState"]).and_then(|s| s.u64("StateFlags")), Some(4));
        }
    }

    #[test]
    fn filter_content_servers_supports_opencache_http_fallback_vhost_and_dlc_ids() {
        let mk = |ty: &str, host: &str, vhost: &str, https: &str, allowed: Vec<u32>, cn: bool, proxy: bool| {
            CContentServerDirectoryServerInfo {
                r#type: Some(ty.into()),
                host: Some(host.into()),
                vhost: Some(vhost.into()),
                https_support: Some(https.into()),
                allowed_app_ids: allowed,
                steam_china_only: Some(cn),
                use_as_proxy: Some(proxy),
                weighted_load: Some(12.5),
                priority_class: Some(1),
                cell_id: Some(47),
                ..Default::default()
            }
        };
        let filtered = filter_content_servers(
            vec![
                mk("OpenCache", "isp-cache.example.net", "cdn.vhost.example.net", "unavailable", vec![], false, false),
                mk("SteamCache", "dlc-edge.example.net", "", "mandatory", vec![999], false, false),
                mk("CDN", "cn-only.example.net", "", "optional", vec![], true, false),
                mk("CDN", "proxy-only.example.net", "", "optional", vec![], false, true),
                mk("CDN", "other-app.example.net", "", "optional", vec![777], false, false),
            ],
            &[100, 999],
        );
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].host, "isp-cache.example.net");
        assert_eq!(filtered[0].vhost, "cdn.vhost.example.net");
        assert_eq!(filtered[0].https_support, depot::HttpsSupport::Unavailable);
        assert_eq!(filtered[0].server_type, depot::ServerType::OpenCache);
        assert_eq!(filtered[0].scheme(), "http");

        assert_eq!(filtered[1].host, "dlc-edge.example.net");
        assert_eq!(filtered[1].vhost, "dlc-edge.example.net");
        assert_eq!(filtered[1].https_support, depot::HttpsSupport::Mandatory);
        assert_eq!(filtered[1].scheme(), "https");
    }

    #[test]
    fn retained_depots_protect_shared_files_and_unknown_owners() {
        let manifest = |depot, gid, names: &[&str]| depot::Manifest {
            depot, gid,
            files: names.iter().map(|name| depot::manifest::FileEntry {
                name: name.to_string(), size: 1, sha: vec![0; 20], chunks: vec![],
                directory: false, executable: false, link: None,
            }).collect(),
            ..Default::default()
        };
        let old = || depot::DepotJob {
            depot: 1, key: vec![], manifest: manifest(1, 2, &["keep"]),
            old: Some(manifest(1, 1, &["keep", "A/shared", "obsolete"])),
        };
        let kept = [(2, 7, 0, None)];
        let owners = retained_names(&kept, |d, g| Some(manifest(d, g, &["a\\SHARED"]))).unwrap();
        let mut jobs = [old()];
        protect_retained(&mut jobs, Some(&owners));
        let names = |job: &depot::DepotJob| job.old.as_ref().unwrap().files.iter()
            .map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&jobs[0]), ["keep", "obsolete"]);
        assert!(retained_names(&kept, |_, _| None).is_none());
        assert!(retained_names(&kept, |d, g| Some(manifest(d + 1, g, &["a"]))).is_none());
        let mut jobs = [old()];
        protect_retained(&mut jobs, None);
        assert_eq!(names(&jobs[0]), ["keep"]);
        let mut jobs = [old()];
        protect_retained(&mut jobs, Some(&HashSet::new()));
        assert_eq!(names(&jobs[0]), ["keep", "A/shared", "obsolete"]);
    }

    #[test]
    fn manifest_reference_matches_both_ids_before_use() {
        let m = depot::Manifest { depot: 42, gid: u64::MAX, ..Default::default() };
        assert!(matches_manifest(&m, 42, u64::MAX));
        assert!(!matches_manifest(&m, 43, u64::MAX));
        assert!(!matches_manifest(&m, 42, u32::MAX as u64));
        assert!(!matches_manifest(&depot::Manifest::default(), 0, 0));
    }

    #[test]
    fn only_confirmed_key_denials_exclude_depots() {
        let reply = |result, len| CMsgClientGetDepotDecryptionKeyResponse {
            eresult: result, depot_id: Some(42), depot_encryption_key: Some(vec![0; len]),
        };
        assert!(matches!(classify_depot_key(reply(Some(eresult::ACCESS_DENIED), 0), 42), Err(DepotKeyError::Excluded(42))));
        for response in [reply(None, 0), reply(Some(2), 0), reply(Some(eresult::OK), 12)] {
            assert!(matches!(classify_depot_key(response, 42), Err(DepotKeyError::Failed(_))));
        }
        assert!(matches!(classify_depot_key(reply(Some(eresult::ACCESS_DENIED), 0), 1), Err(DepotKeyError::Failed(_))));
        assert!(classify_depot_key(reply(Some(eresult::OK), 32), 42).is_ok());
    }

    #[test]
    fn selection_uses_available_branch_before_architecture_and_language() {
        let depot = |id, branch: &str, arch: &str, language: &str, dlc_app| model::DepotInfo {
            id, arch: arch.into(), language: language.into(), dlc_app,
            manifests: vec![(branch.into(), id as u64, 1)], ..Default::default()
        };
        let app = OwnedApp {
            app_id: 10,
            depots: vec![
                depot(11, "private", "64", "schinese", None),
                depot(12, "public", "32", "", None),
                depot(13, "public", "64", "english", None),
                depot(14, "public", "64", "schinese", Some(99)),
                model::DepotInfo { shared_install: true, os: "linux".into(), ..depot(15, "public", "64", "", None) },
            ],
            ..Default::default()
        };
        let req = InstallRequest { #[cfg(all(target_os = "linux", target_arch = "aarch64"))] target: None, app_id: 10, library: ".".into(), steam_root: ".".into(), branch: "public".into(), language: "english".into(), skip_dlc: vec![], add_dlc: vec![], platform: String::new() };
        let req = InstallRequest { language: "schinese".into(), ..req };
        let ids = |owned: &HashSet<u32>, disk: &HashSet<u32>| {
            pick_depots(&app, owned, &req, disk).into_iter().map(|d| d.id).collect::<Vec<_>>()
        };
        assert!(!has_build(&app, "linux"));
        assert_eq!(ids(&HashSet::new(), &HashSet::new()), [12, 13]);
        assert_eq!(ids(&HashSet::from([99]), &HashSet::new()), [12, 14, 13]);
        assert_eq!(ids(&HashSet::from([99]), &HashSet::from([11, 12])), [12, 13]);
    }

    #[test]
    fn picks_windows_64bit_language_depots() {
        let d = |id, os: &str, arch: &str, lang: &str, dlc: Option<u32>| model::DepotInfo {
            id,
            os: os.into(),
            arch: arch.into(),
            language: lang.into(),
            dlc_app: dlc,
            manifests: vec![("public".into(), 1, 1)],
            ..Default::default()
        };
        let app = OwnedApp {
            app_id: 10,
            depots: vec![d(11, "windows", "64", "", None), d(12, "windows", "32", "", None), d(13, "linux", "", "", None), d(14, "", "", "german", None), d(15, "windows", "", "", Some(99))],
            ..Default::default()
        };
        let req = InstallRequest { #[cfg(all(target_os = "linux", target_arch = "aarch64"))] target: None, app_id: 10, library: ".".into(), steam_root: ".".into(), branch: "public".into(), language: "english".into(), skip_dlc: vec![], add_dlc: vec![], platform: String::new() };
        let fresh = HashSet::new();
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &req, &fresh).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![11]);
        let owned: HashSet<u32> = [99].into_iter().collect();
        // A new install gets the owned DLC.
        let ids: Vec<u32> = pick_depots(&app, &owned, &req, &fresh).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![11, 15]);
        // An update of an install without it doesn't add it...
        let installed: HashSet<u32> = [11].into_iter().collect();
        let ids: Vec<u32> = pick_depots(&app, &owned, &req, &installed).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![11]);
        // ...unless the user turned it on.
        let on = InstallRequest { add_dlc: vec![99], ..req.clone() };
        let ids: Vec<u32> = pick_depots(&app, &owned, &on, &installed).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![11, 15]);
        // Installed DLC stays, and goes when turned off.
        let both: HashSet<u32> = [11, 15].into_iter().collect();
        assert_eq!(pick_depots(&app, &owned, &req, &both).len(), 2);
        let off = InstallRequest { skip_dlc: vec![99], ..req.clone() };
        assert_eq!(pick_depots(&app, &owned, &off, &both).iter().map(|d| d.id).collect::<Vec<_>>(), vec![11]);
        // An update keeps an installed depot in another language, or 32-bit.
        let ru = InstallRequest { language: "russian".into(), ..req.clone() };
        let with_lang: HashSet<u32> = [11, 14].into_iter().collect();
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &ru, &with_lang).iter().map(|d| d.id).collect();
        assert!(ids.contains(&14), "kept the installed german depot: {ids:?}");
        let with32: HashSet<u32> = [11, 12].into_iter().collect();
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &req, &with32).iter().map(|d| d.id).collect();
        assert!(ids.contains(&12), "kept the installed 32-bit depot: {ids:?}");
        // The Linux build when asked for, and its updates stay Linux.
        let linux = InstallRequest { platform: "linux".into(), ..req.clone() };
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &linux, &fresh).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![13]);
        let on_disk: HashSet<u32> = [13].into_iter().collect();
        assert_eq!(platform_for(&app, &req, &on_disk), "linux");
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &req, &on_disk).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![13]);
        assert_eq!(platform_for(&app, &req, &installed), "windows");
        assert!(has_build(&app, "linux") && has_build(&app, "windows") && !has_build(&app, "macos"));
    }

    #[test]
    fn w110_default_platform_and_platform_for_resolve_linux_only_tools_and_preserve_windows_defaults() {
        let depot = |id, os: &str| model::DepotInfo {
            id,
            os: os.into(),
            manifests: vec![("public".into(), 1000 + id as u64, 4096)],
            ..Default::default()
        };
        let mk_req = |app_id, platform: &str| InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id,
            library: ".".into(),
            steam_root: ".".into(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: platform.into(),
        };
        let empty = HashSet::new();

        // Linux-only tool (e.g. Lepton 11 shape: only os="linux" depots, zero Windows depots).
        let linux_only = OwnedApp {
            app_id: 3029110,
            kind: "tool".into(),
            depots: vec![depot(3029111, "linux"), depot(3029112, "linux")],
            ..Default::default()
        };
        assert_eq!(default_platform(&linux_only), "linux");
        let fresh_req = mk_req(3029110, "");
        assert_eq!(platform_for(&linux_only, &fresh_req, &empty), "linux");
        assert_eq!(
            pick_depots(&linux_only, &empty, &fresh_req, &empty).iter().map(|d| d.id).collect::<Vec<_>>(),
            vec![3029111, 3029112]
        );
        // Stale persisted "windows" request falls back to "linux" instead of picking 0 depots.
        let stale_win_req = mk_req(3029110, "windows");
        assert_eq!(platform_for(&linux_only, &stale_win_req, &empty), "linux");
        assert_eq!(
            pick_depots(&linux_only, &empty, &stale_win_req, &empty).iter().map(|d| d.id).collect::<Vec<_>>(),
            vec![3029111, 3029112]
        );

        // Linux + OS-agnostic tool (e.g. Proton Experimental shape: os="linux" + os="").
        let linux_and_common = OwnedApp {
            app_id: 1493710,
            kind: "tool".into(),
            depots: vec![depot(1493711, "linux"), depot(1493712, "")],
            ..Default::default()
        };
        assert_eq!(default_platform(&linux_and_common), "linux");
        assert_eq!(
            pick_depots(&linux_and_common, &empty, &mk_req(1493710, "windows"), &empty)
                .iter().map(|d| d.id).collect::<Vec<_>>(),
            vec![1493711, 1493712]
        );

        // Windows-only app stays "windows".
        let windows_only = OwnedApp {
            app_id: 48000,
            depots: vec![depot(48001, "windows")],
            ..Default::default()
        };
        assert_eq!(default_platform(&windows_only), "windows");
        assert_eq!(platform_for(&windows_only, &mk_req(48000, ""), &empty), "windows");
        assert_eq!(platform_for(&windows_only, &mk_req(48000, "windows"), &empty), "windows");

        // Dual-OS app still defaults to "windows" (Proton) and honors explicit "linux".
        let dual_os = OwnedApp {
            app_id: 212680,
            depots: vec![depot(212681, "windows"), depot(212682, "linux")],
            ..Default::default()
        };
        assert_eq!(default_platform(&dual_os), "windows");
        assert_eq!(platform_for(&dual_os, &mk_req(212680, ""), &empty), "windows");
        assert_eq!(platform_for(&dual_os, &mk_req(212680, "windows"), &empty), "windows");
        assert_eq!(platform_for(&dual_os, &mk_req(212680, "linux"), &empty), "linux");
        assert_eq!(platform_for(&dual_os, &mk_req(212680, ""), &HashSet::from([212682])), "linux");
    }

    #[test]
    fn excludes_and_drops_steam_china_depots() {
        let d = |id, os: &str, lang: &str, realm: &str| model::DepotInfo {
            id,
            os: os.into(),
            language: lang.into(),
            realm: realm.into(),
            manifests: vec![("public".into(), 100 + id as u64, 1)],
            ..Default::default()
        };
        let app = OwnedApp {
            app_id: 431960,
            depots: vec![
                d(431961, "windows", "", ""),
                d(431966, "", "", "steamchina"),
                d(431967, "windows", "english", "steamchina"),
                d(431968, "windows", "", "steamglobal"),
                d(431969, "linux", "", "steamchina"),
            ],
            ..Default::default()
        };
        let req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 431960,
            library: ".".into(),
            steam_root: ".".into(),
            branch: "public".into(),
            language: "spanish".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };
        // Fresh install picks only global/unrestricted depots, never Steam China
        // (even through the English language fallback).
        let fresh = HashSet::new();
        let ids: Vec<u32> = pick_depots(&app, &HashSet::new(), &req, &fresh).iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![431961, 431968]);
        assert!(!has_build(&app, "linux"));
        assert!(has_build(&app, "windows"));

        // Updating an install that previously downloaded 431966 drops it so its files (e.g. sc.flag) are cleaned up.
        let old = vec![(431961, 100), (431966, 200)];
        let on_disk: HashSet<u32> = old.iter().map(|(id, _)| *id).collect();
        let picked: HashSet<u32> = pick_depots(&app, &HashSet::new(), &req, &on_disk).iter().map(|d| d.id).collect();
        assert!(!picked.contains(&431966));
        assert_eq!(dropped_depots(&app, &HashSet::new(), &req, &old, &picked), vec![(431966, 200)]);
    }
}

#[cfg(test)]
mod uninstall_tests {
    use super::*;

    #[test]
    fn remove_unfinished_rejects_dotdot_and_unlinks_only_symlink() {
        let lib = std::env::temp_dir().join(format!("sir-cancel-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        let apps = lib.join("steamapps");
        let common = apps.join("common");
        let compat = apps.join("compatdata");
        std::fs::create_dir_all(&common).unwrap();
        std::fs::create_dir_all(&compat).unwrap();
        let keep = compat.join("keep.sirpart");
        std::fs::write(&keep, b"keep").unwrap();

        let req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 1,
            library: lib.clone(),
            steam_root: lib.clone(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };

        for bad_dir in [common.join(".."), common.join("."), common.join("sub").join("..")] {
            remove_unfinished(&req, &bad_dir, true);
            remove_unfinished(&req, &bad_dir, false);
            assert!(keep.exists(), "remove_unfinished deleted outside common via {bad_dir:?}!");
            assert!(common.exists(), "remove_unfinished deleted common via {bad_dir:?}!");
        }

        #[cfg(unix)]
        {
            let outside = std::env::temp_dir().join(format!("sir-cancel-ext-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&outside);
            std::fs::create_dir_all(&outside).unwrap();
            let ext_part = outside.join("ext.sirpart");
            let ext_file = outside.join("ext.exe");
            std::fs::write(&ext_part, b"part").unwrap();
            std::fs::write(&ext_file, b"exe").unwrap();
            let sym = common.join("SymGame");
            std::os::unix::fs::symlink(&outside, &sym).unwrap();

            remove_unfinished(&req, &sym, false);
            assert!(ext_part.exists(), "remove_unfinished(fresh=false) walked into symlink!");
            assert!(ext_file.exists());

            remove_unfinished(&req, &sym, true);
            assert!(ext_part.exists(), "remove_unfinished(fresh=true) recursed into symlink target!");
            assert!(ext_file.exists(), "remove_unfinished(fresh=true) deleted symlink target!");
            assert!(std::fs::symlink_metadata(&sym).is_err(), "symlink itself was not unlinked!");
            let _ = std::fs::remove_dir_all(&outside);
        }

        let _ = std::fs::remove_dir_all(&lib);
    }
}

#[cfg(test)]
mod cancel_tests {
    use super::*;

    #[test]
    fn cancel_removes_only_unfinished_files() {
        let lib = std::env::temp_dir().join(format!("sir-cancel-{}", std::process::id()));
        let game = lib.join("steamapps").join("common").join("Game");
        std::fs::create_dir_all(game.join("data")).unwrap();
        std::fs::write(game.join("game.exe"), b"done").unwrap();
        std::fs::write(game.join("data").join("big.pak.sirpart"), b"half").unwrap();
        let req = InstallRequest { #[cfg(all(target_os = "linux", target_arch = "aarch64"))] target: None, app_id: 1, library: lib.clone(), steam_root: lib.clone(), branch: "public".into(), language: "english".into(), skip_dlc: vec![], add_dlc: vec![], platform: String::new() };
        // An update: the finished file stays, the unfinished one goes.
        remove_unfinished(&req, &game, false);
        assert!(game.join("game.exe").exists());
        assert!(!game.join("data").join("big.pak.sirpart").exists());
        // A new install: the whole folder goes.
        remove_unfinished(&req, &game, true);
        assert!(!game.exists());
        // Never outside steamapps/common.
        let other = lib.join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        remove_unfinished(&req, &other, true);
        assert!(other.exists());
        let _ = std::fs::remove_dir_all(lib);
    }

    #[test]
    fn cancel_preserves_user_saves_and_non_game_directories() {
        let lib = std::env::temp_dir().join(format!("sir-cancel-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        let common = lib.join("steamapps").join("common");
        let game = common.join("Game");
        let saves = game.join("saves");
        let compatdata = lib.join("steamapps").join("compatdata").join("1");
        let userdata = lib.join("userdata").join("12345");
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::create_dir_all(&compatdata).unwrap();
        std::fs::create_dir_all(&userdata).unwrap();
        std::fs::write(saves.join("slot1.sav"), b"save-data").unwrap();
        std::fs::write(game.join("content.pak.sirpart"), b"partial").unwrap();
        std::fs::write(compatdata.join("user.reg"), b"prefix").unwrap();
        std::fs::write(userdata.join("profile.sav"), b"cloud-save").unwrap();

        let req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 1,
            library: lib.clone(),
            steam_root: lib.clone(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };

        // Cancelling an update removes only .sirpart files and never deletes user saves.
        remove_unfinished(&req, &game, false);
        assert!(!game.join("content.pak.sirpart").exists());
        assert_eq!(std::fs::read(saves.join("slot1.sav")).unwrap(), b"save-data");

        // Even a fresh-install cancel must never delete compatdata, userdata, or common itself.
        for protected in [&compatdata, &userdata, &common] {
            remove_unfinished(&req, protected, true);
            assert!(protected.exists(), "protected dir was removed: {}", protected.display());
        }
        assert_eq!(std::fs::read(compatdata.join("user.reg")).unwrap(), b"prefix");
        assert_eq!(std::fs::read(userdata.join("profile.sav")).unwrap(), b"cloud-save");

        let _ = std::fs::remove_dir_all(lib);
    }

    #[test]
    fn dropped_and_added_cleanup_rejects_traversal() {
        let root = std::env::temp_dir().join(format!("sir-dl-aur02-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("steamapps").join("common").join("Game");
        let cache = root.join("depotcache");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let victim = root.join("steamapps").join("common").join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        std::fs::write(game.join("dlc.pak"), b"dlc").unwrap();

        let bad_manifest = depot::Manifest {
            depot: 77,
            gid: 1,
            files: vec![
                depot::manifest::FileEntry {
                    name: "../victim.txt".into(),
                    size: 8,
                    sha: vec![0; 20],
                    chunks: vec![],
                    directory: false,
                    executable: false,
                    link: None,
                },
                depot::manifest::FileEntry {
                    name: "dlc.pak".into(),
                    size: 3,
                    sha: vec![0; 20],
                    chunks: vec![],
                    directory: false,
                    executable: false,
                    link: None,
                },
            ],
            ..Default::default()
        };
        std::fs::write(cache.join("77_1.manifest"), bad_manifest.to_bytes()).unwrap();
        let req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 1,
            library: root.clone(),
            steam_root: root.clone(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };
        remove_dropped(&req, &game, &[(77, 1)], &[], None);
        assert_eq!(std::fs::read(game.join("dlc.pak")).unwrap(), b"dlc");
        let owners = HashSet::from([depot_path("DLC.PAK")]);
        remove_dropped(&req, &game, &[(77, 1)], &[], Some(&owners));
        assert_eq!(std::fs::read(game.join("dlc.pak")).unwrap(), b"dlc");
        remove_dropped(&req, &game, &[(77, 1)], &[], Some(&HashSet::new()));
        assert!(victim.exists(), "remove_dropped deleted outside install dir!");
        assert!(!game.join("dlc.pak").exists());

        std::fs::write(game.join("dlc.pak"), b"dlc").unwrap();
        remove_added(&req, &game, &[&bad_manifest], &[]);
        assert!(victim.exists(), "remove_added deleted outside install dir!");
        assert!(!game.join("dlc.pak").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validates_install_folder_name() {
        let mk = |install_dir: &str, name: &str| OwnedApp {
            app_id: 1,
            install_dir: install_dir.into(),
            name: name.into(),
            ..Default::default()
        };
        for bad in ["..", ".", "../outside", "a/b", r"a\b", "/etc", r"C:\Windows", "CON", "game.sirpart"] {
            assert!(install_folder_name(&mk(bad, "Good")).is_err(), "accepted {bad:?}");
        }
        assert!(install_folder_name(&mk("", "..")).is_err());
        assert!(install_folder_name(&mk("", "../outside")).is_err());
        assert!(install_folder_name(&mk("", "NUL")).is_err());
        assert_eq!(install_folder_name(&mk("Half-Life 2", "HL2")).unwrap(), "Half-Life 2");
        assert_eq!(install_folder_name(&mk("", "Half-Life: Source")).unwrap(), "Half-Life_ Source");
    }

    #[test]
    fn filters_content_servers_against_china_proxy_app_and_https_restrictions() {
        let mk = |host: &str| CContentServerDirectoryServerInfo {
            r#type: Some("SteamCache".into()),
            host: Some(host.into()),
            https_support: Some("optional".into()),
            weighted_load: Some(10.0),
            ..Default::default()
        };
        let mut china = mk("china.example.com");
        china.steam_china_only = Some(true);
        let mut proxy = mk("proxy.example.com");
        proxy.use_as_proxy = Some(true);
        let mut unavailable = mk("plain.example.com");
        unavailable.https_support = Some("unavailable".into());
        let mut other_app = mk("other-app.example.com");
        other_app.allowed_app_ids = vec![999];
        let mut matching_app = mk("match-app.example.com");
        matching_app.allowed_app_ids = vec![360740];
        let mut global_cdn = mk("global.example.com");
        global_cdn.r#type = Some("CDN".into());
        global_cdn.https_support = Some("mandatory".into());

        let filtered = filter_content_servers(
            vec![china, proxy, unavailable, other_app, matching_app, global_cdn],
            &[360740],
        );
        let hosts: Vec<(&str, bool)> = filtered.iter().map(|s| (s.host.as_str(), s.https)).collect();
        assert_eq!(
            hosts,
            [
                ("plain.example.com", false),
                ("match-app.example.com", true),
                ("global.example.com", true),
            ]
        );
    }

    #[test]
    fn sd_card_target_fails_cleanly_without_falling_back_to_internal_storage() {
        let base = std::env::temp_dir().join(format!("sir-sd-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let internal = base.join("internal-btrfs");
        let missing_sd = base.join("unmounted-sdcard").join("SteamLibrary");
        let mounted_sd = base.join("mounted-sdcard").join("SteamLibrary");
        std::fs::create_dir_all(internal.join("steamapps")).unwrap();
        std::fs::create_dir_all(mounted_sd.join("steamapps")).unwrap();

        let mk_req = |library: PathBuf| InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 620,
            library,
            steam_root: internal.clone(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: String::new(),
        };

        // 1. Unmounted / missing SD card fails cleanly and never redirects to internal storage.
        let err = validate_install_library(&mk_req(missing_sd.clone())).unwrap_err();
        assert!(err.is_storage());
        assert!(err.message.contains("unmounted") || err.message.contains("unavailable"));
        assert!(!missing_sd.exists(), "must not create missing SD card directory");

        // 2. Non-directory file at SD card path fails cleanly.
        let bad_sd = base.join("sd-file");
        std::fs::write(&bad_sd, b"not-a-dir").unwrap();
        assert!(validate_install_library(&mk_req(bad_sd)).is_err());

        // 3. Valid mounted SD card resolves strictly to the SD card's steamapps/common.
        let resolved = validate_install_library(&mk_req(mounted_sd.clone())).unwrap();
        assert_eq!(resolved, mounted_sd.join("steamapps").join("common"));
        assert!(!resolved.starts_with(&internal));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn persisted_download_queue_round_trips_paused_and_queued_entries() {
        let mk_req = |app_id: AppId, branch: &str| InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id,
            library: PathBuf::from("/games/steam"),
            steam_root: PathBuf::from("/games/root"),
            branch: branch.into(),
            language: "schinese".into(),
            skip_dlc: vec![99],
            add_dlc: vec![101],
            platform: "windows".into(),
        };
        let active = mk_req(420, "public");
        let queued_a = mk_req(620, "beta");
        let queued_dup = mk_req(420, "public");
        let queued_b = mk_req(730, "public");

        let bytes = encode_queue(Some((&active, true)), [&queued_a, &queued_dup, &queued_b]).unwrap();
        let decoded = decode_queue(&bytes).unwrap();
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0].request.app_id, 420);
        assert!(decoded[0].paused);
        assert_eq!(decoded[0].request.language, "schinese");
        assert_eq!(decoded[0].request.skip_dlc, vec![99]);
        assert_eq!(decoded[0].request.add_dlc, vec![101]);
        assert_eq!(decoded[1].request.app_id, 620);
        assert!(!decoded[1].paused);
        assert_eq!(decoded[1].request.branch, "beta");
        assert_eq!(decoded[2].request.app_id, 730);
        assert!(!decoded[2].paused);
    }

    #[test]
    fn decode_queue_supports_legacy_plain_requests_held_paused_and_rejects_corrupt_json() {
        let legacy = serde_json::json!([
            {
                "app_id": 10,
                "library": "/lib",
                "steam_root": "/root",
                "branch": "public",
                "language": "english",
                "skip_dlc": []
            },
            {
                "app_id": 20,
                "library": "/lib",
                "steam_root": "/root",
                "branch": "public",
                "language": "english",
                "skip_dlc": [],
                "held": "paused"
            },
            {
                "skip_auto": 30
            }
        ]);
        let decoded = decode_queue(legacy.to_string().as_bytes()).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].request.app_id, 10);
        assert!(!decoded[0].paused);
        assert_eq!(decoded[1].request.app_id, 20);
        assert!(decoded[1].paused);

        assert!(decode_queue(b"{not-an-array").is_none());
    }

    #[test]
    fn persisted_queue_preserves_dual_library_targets_and_paused_failure_across_restart() {
        let internal_root = PathBuf::from("/home/odin/.local/share/Steam");
        let sd_lib = PathBuf::from("/run/media/odin/SDCARD/SteamLibrary");
        let mk_req = |app_id: AppId, library: PathBuf| InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id,
            library,
            steam_root: internal_root.clone(),
            branch: "public".into(),
            language: "english".into(),
            skip_dlc: vec![],
            add_dlc: vec![],
            platform: "windows".into(),
        };

        let internal_entry = PersistedDownload {
            request: mk_req(100, internal_root.clone()),
            paused: false,
            paused_failure: true,
            pause_error: None,
        };
        let sd_entry = PersistedDownload {
            request: mk_req(200, sd_lib.clone()),
            paused: true,
            paused_failure: true,
            pause_error: Some("The selected library is unavailable".into()),
        };
        let queued_sd = PersistedDownload {
            request: mk_req(300, sd_lib.clone()),
            paused: false,
            paused_failure: false,
            pause_error: None,
        };

        let bytes = encode_persisted_queue(&[internal_entry, sd_entry.clone(), queued_sd]).unwrap();
        let decoded = decode_queue(&bytes).unwrap();
        assert_eq!(decoded.len(), 3);

        assert_eq!(decoded[0].request.app_id, 100);
        assert_eq!(decoded[0].request.library, internal_root);
        assert!(decoded[0].paused, "paused_failure implies paused");
        assert!(decoded[0].paused_failure);
        assert_eq!(decoded[0].pause_error, None);

        assert_eq!(decoded[1].request.app_id, 200);
        assert_eq!(decoded[1].request.library, sd_lib);
        assert_ne!(decoded[1].request.library, decoded[1].request.steam_root);
        assert!(decoded[1].paused);
        assert!(decoded[1].paused_failure);
        assert_eq!(decoded[1].pause_error.as_deref(), Some("The selected library is unavailable"));

        assert_eq!(decoded[2].request.app_id, 300);
        assert_eq!(decoded[2].request.library, sd_lib);
        assert!(!decoded[2].paused);
        assert!(!decoded[2].paused_failure);

        // Also verify Odin held-queue `"held": "paused_failed"` + `"pause_storage"` format decodes identically.
        let held_json = serde_json::json!([
            {
                "app_id": 400,
                "library": "/run/media/odin/SDCARD/SteamLibrary",
                "steam_root": "/home/odin/.local/share/Steam",
                "branch": "public",
                "language": "english",
                "skip_dlc": [],
                "held": "paused_failed",
                "pause_storage": "The selected library is full"
            }
        ]);
        let decoded_held = decode_queue(held_json.to_string().as_bytes()).unwrap();
        assert_eq!(decoded_held.len(), 1);
        assert_eq!(decoded_held[0].request.app_id, 400);
        assert_eq!(decoded_held[0].request.library, sd_lib);
        assert!(decoded_held[0].paused);
        assert!(decoded_held[0].paused_failure);
        assert_eq!(decoded_held[0].pause_error.as_deref(), Some("The selected library is full"));
    }
}

#[cfg(test)]
mod throttle_tests {
    use super::*;

    #[test]
    fn w3_progress_does_not_advertise_stale_network_speed_after_pause_or_finish() {
        let p = depot::Progress::default();
        p.set_phase(depot::Phase::Downloading);
        assert_eq!(status(42, &p, 123).speed, 123);
        p.paused.store(true, Ordering::Relaxed);
        assert_eq!(status(42, &p, 123).speed, 0);
        p.paused.store(false, Ordering::Relaxed);
        p.set_phase(depot::Phase::Done);
        assert_eq!(status(42, &p, 123).speed, 0);
    }

    #[test]
    fn disk_writes_during_checking_and_finishing_are_not_network_traffic() {
        let p = depot::Progress::default();
        for phase in [depot::Phase::Checking, depot::Phase::Finishing] {
            p.set_phase(phase);
            let sample = sampled_status(42, &p, 50_000, 8_192);
            assert_eq!((sample.speed, sample.disk_speed), (0, 8_192));
        }
        p.set_phase(depot::Phase::Done);
        let done = sampled_status(42, &p, 50_000, 8_192);
        assert_eq!((done.speed, done.disk_speed), (0, 0));
    }

    #[test]
    fn per_game_mode_decodes_known_values_and_defaults_unknown() {
        use GameplayThrottleOverride::*;
        for (mode, expected) in [(0, UseGlobal), (1, AlwaysAllow), (2, NeverAllow), (3, UseGlobal), (255, UseGlobal)] {
            assert_eq!(gameplay_throttle_override_from_mode(mode), expected);
        }
    }

    #[test]
    fn per_game_snapshot_replaces_stale_games_and_live_edits_apply() {
        use GameplayThrottleOverride::*;
        let (a, b) = (4_000_000_071, 4_000_000_072);
        set_per_game_gameplay_throttle(a, NeverAllow);
        sync_per_game_gameplay_throttles(BTreeMap::from([(b, AlwaysAllow)]));
        assert_eq!(per_game_gameplay_throttle(a), UseGlobal);
        assert_eq!(per_game_gameplay_throttle(b), AlwaysAllow);
        set_per_game_gameplay_throttle(b, NeverAllow);
        assert_eq!(per_game_gameplay_throttle(b), NeverAllow);
        set_per_game_gameplay_throttle(b, UseGlobal);
        assert_eq!(per_game_gameplay_throttle(b), UseGlobal);
    }

    #[test]
    fn per_game_gameplay_policy_wins_both_ways_for_admitted_transfer() {
        use GameplayThrottleOverride::*;
        let mut worker = WorkerThrottle::default();
        for (global, ov, allowed) in [
            (false, AlwaysAllow, true), (true, NeverAllow, false),
            (false, UseGlobal, false), (true, UseGlobal, true),
        ] {
            let policy = ThrottlePolicy { allow_while_playing: global, ..Default::default() };
            assert_eq!(evaluate_throttle(&policy, &worker.context(true, ov)).is_allowed(), allowed);
        }
    }

    #[test]
    fn switching_to_always_allow_does_not_resume_user_paused_download() {
        use GameplayThrottleOverride::*;
        let policy = ThrottlePolicy { allow_while_playing: false, ..Default::default() };
        let mut worker = WorkerThrottle::default();
        let p = depot::Progress::default();
        let blocked = apply_throttle_to_progress(&p, &policy, &worker.context(true, NeverAllow));
        assert!(!worker.transition(blocked, false, false, true));
        assert!(worker.owns_pause);
        worker.manual(false, true);
        let allowed = apply_throttle_to_progress(&p, &policy, &worker.context(true, AlwaysAllow));
        assert!(allowed.is_allowed());
        assert!(!worker.transition(allowed, true, false, true));
        assert!(p.paused.load(Ordering::Acquire));
    }

    #[test]
    fn active_gameplay_pause_is_owned_by_one_job_and_never_steals_manual_pause() {
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(2, 4)),
            limit_bandwidth: true, limit_kib_per_sec: 512, ..Default::default()
        };
        for already_paused in [false, true] {
            let mut worker = WorkerThrottle::default();
            let p = depot::Progress::default();
            p.paused.store(already_paused, Ordering::Release);
            let enter = apply_throttle_to_progress(&p, &policy, &worker.context(true, GameplayThrottleOverride::UseGlobal));
            assert!(!worker.transition(enter, already_paused, false, true));
            assert!(p.paused.load(Ordering::Acquire));
            assert_eq!(p.limit_kbps.load(Ordering::Acquire), 512);
            let exit = apply_throttle_to_progress(&p, &policy, &worker.context(false, GameplayThrottleOverride::UseGlobal));
            assert!(exit.is_allowed(), "an admitted transfer does not re-enter the window");
            assert_eq!(worker.transition(exit, true, false, true), !already_paused);
        }
        let mut worker = WorkerThrottle::default();
        let blocked = evaluate_throttle(&policy, &worker.context(true, GameplayThrottleOverride::NeverAllow));
        assert!(!worker.transition(blocked, false, false, true));
        worker.manual(false, true);
        let allowed = evaluate_throttle(&policy, &worker.context(false, GameplayThrottleOverride::UseGlobal));
        assert!(!worker.transition(allowed, true, false, true));
        worker.manual(true, true);
        assert!(evaluate_throttle(&policy, &worker.context(true, GameplayThrottleOverride::NeverAllow)).is_allowed());
        let _ = worker.context(false, GameplayThrottleOverride::UseGlobal);
        assert!(!evaluate_throttle(&policy, &worker.context(true, GameplayThrottleOverride::NeverAllow)).is_allowed());
        assert!(evaluate_throttle(&policy, &worker.context(true, GameplayThrottleOverride::AlwaysAllow)).is_allowed());
    }

    #[test]
    fn w53_gameplay_resume_override_retires_on_overlapping_game_rotation() {
        use std::collections::{HashMap, HashSet};
        use std::sync::atomic::AtomicBool;
        use GameplayThrottleOverride::{NeverAllow, UseGlobal};
        let a = 101u32;
        let b = 102u32;
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            limit_bandwidth: true, limit_kib_per_sec: 512, ..Default::default()
        };
        let mut games = HashSet::from([a]);
        let mut launches = HashMap::from([(a, Arc::new(AtomicBool::new(false)))]);
        let p = depot::Progress::default();
        let mut worker = WorkerThrottle::default();
        let tick = |worker: &mut WorkerThrottle, playing: Option<AppId>,
            games: &HashSet<AppId>, launches: &HashMap<AppId, Arc<AtomicBool>>, online, network| {
            worker.observe_gameplay(GameplayResumeScope::capture(playing, games, launches));
            let active = playing.is_some() || !games.is_empty();
            let paused = p.paused.load(Ordering::Acquire);
            let ctx = worker.context(active, if active { NeverAllow } else { UseGlobal });
            let decision = apply_throttle_to_progress(&p, &policy, &ctx);
            worker.transition(decision, paused, network, online)
        };

        assert!(!tick(&mut worker, Some(a), &games, &launches, true, false));
        assert!(worker.owns_pause && p.paused.load(Ordering::Acquire));
        // Validated continuation of this worker, with a successful storage check.
        worker.manual(true, true);
        p.paused.store(false, Ordering::Release);
        for _ in 0..2 {
            assert!(!tick(&mut worker, Some(a), &games, &launches, true, false));
            assert!(!p.paused.load(Ordering::Acquire)); // duplicate START does not revoke
        }
        assert_eq!(p.limit_kbps.load(Ordering::Acquire), 512);
        games.insert(b);
        launches.insert(b, Arc::new(AtomicBool::new(false)));
        assert!(!tick(&mut worker, Some(b), &games, &launches, true, false));
        assert!(worker.owns_pause && p.paused.load(Ordering::Acquire));
        assert_eq!(worker.pause_origin(), Some(PauseOrigin::InGame));
        games.remove(&a);
        launches.remove(&a);
        assert!(!tick(&mut worker, Some(b), &games, &launches, true, false));
        assert!(p.paused.load(Ordering::Acquire));

        // Same AppId, newly observed launch worker. No moment of empty game set.
        worker.manual(true, true);
        p.paused.store(false, Ordering::Release);
        assert!(!tick(&mut worker, Some(b), &games, &launches, true, false));
        assert!(!p.paused.load(Ordering::Acquire));
        launches.insert(b, Arc::new(AtomicBool::new(false)));
        assert!(!tick(&mut worker, Some(b), &games, &launches, true, false));
        assert!(worker.owns_pause && p.paused.load(Ordering::Acquire));

        games.clear();
        launches.clear();
        assert!(!tick(&mut worker, None, &games, &launches, false, false));
        assert_eq!(worker.pause_origin(), Some(PauseOrigin::NetworkLost));
        assert!(p.paused.load(Ordering::Acquire));
        // Returning online only proposes resume; the existing actor gate must
        // revalidate the target and still owns the paused bit.
        assert!(tick(&mut worker, None, &games, &launches, true, true));
        assert!(p.paused.load(Ordering::Acquire));

        // Unqualified resume (e.g. failed target/storage check) cannot grant
        // the new session an override or release an already paused worker.
        games.insert(b);
        launches.insert(b, Arc::new(AtomicBool::new(false)));
        worker.observe_gameplay(GameplayResumeScope::capture(Some(b), &games, &launches));
        worker.manual(true, false);
        assert!(!tick(&mut worker, Some(b), &games, &launches, true, false));
        assert!(p.paused.load(Ordering::Acquire));
        worker.manual(false, true);
        games.clear();
        assert!(!tick(&mut worker, None, &games, &launches, true, false));
        assert_eq!(worker.pause_origin(), Some(PauseOrigin::User));

        // A separate job cannot inherit that worker's manual override.
        let mut replacement = WorkerThrottle::default();
        assert!(!evaluate_throttle(&policy, &replacement.context(true, NeverAllow)).is_allowed());
        // Explicit foreground/manual-priority jobs keep their ordinary policy.
        replacement.priority = true;
        replacement.observe_gameplay(GameplayResumeScope::capture(Some(b), &HashSet::from([b]), &launches));
        assert!(evaluate_throttle(&policy, &replacement.context(true, NeverAllow)).is_allowed());
    }

    #[test]
    fn wave22_live_worker_observes_cap_edits_without_restarting_or_unpausing() {
        let mut live = LiveThrottle::default();
        let p = Arc::new(depot::Progress::default());
        p.paused.store(true, Ordering::Release);
        live.attach(&p);
        for (enabled, limit, expected) in [(true, 900, 900), (true, 350, 350), (false, 350, 0)] {
            live.publish(ThrottlePolicy { limit_bandwidth: enabled, limit_kib_per_sec: limit, ..Default::default() });
            assert_eq!(p.limit_kbps.load(Ordering::Acquire), expected);
            assert!(p.paused.load(Ordering::Acquire));
            assert!(!p.cancel.load(Ordering::Acquire));
        }
        drop(p);
        live.publish(ThrottlePolicy::default());
        assert!(live.workers.is_empty());
    }

    #[test]
    fn wave22_game_exit_cannot_release_manual_sleep_or_schedule_pause() {
        let allow = ThrottleDecision::Allow { cap_bytes_per_sec: None, limit_kbps: 0 };
        for origin in [PauseOrigin::Manual, PauseOrigin::Sleep, PauseOrigin::ScheduleWindow] {
            let mut worker = WorkerThrottle { pause_origin: Some(origin), ..Default::default() };
            assert!(!worker.transition(allow, true, false, true));
        }
        let policy = ThrottlePolicy::default();
        let mut worker = WorkerThrottle::default();
        let p = depot::Progress::default();
        let enter = apply_throttle_to_progress(&p, &policy, &worker.context(true, GameplayThrottleOverride::NeverAllow));
        assert!(!worker.transition(enter, false, false, true));
        assert_eq!(worker.pause_origin, Some(PauseOrigin::GameplayPolicy));
        assert!(p.paused.load(Ordering::Acquire));
        assert!(!p.cancel.load(Ordering::Acquire));
        assert!(worker.transition(allow, true, false, true));
        assert!(!worker.transition(allow, true, false, true));
    }

    #[test]
    fn l09_09_ingame_pause_resumes_on_exit_without_overriding_user_pause() {
        let allow = ThrottleDecision::Allow { cap_bytes_per_sec: None, limit_kbps: 0 };
        let block = ThrottleDecision::Defer { reason: ThrottleDeferReason::BlockedWhilePlaying };
        for manual in [false, true] {
            let mut worker = WorkerThrottle::default();
            assert!(!worker.transition(block, false, false, true));
            assert_eq!(worker.pause_origin, Some(PauseOrigin::InGame));
            if manual { worker.manual(false, true); }
            assert_eq!(worker.transition(allow, true, false, true), !manual);
            assert_eq!(worker.pause_origin, manual.then_some(PauseOrigin::User));
            assert!(!worker.transition(allow, true, false, true));
        }
    }

    #[test]
    fn l08_11_network_drop_and_recovery_resumes_held_download_cleanly() {
        let allow = ThrottleDecision::Allow { cap_bytes_per_sec: None, limit_kbps: 0 };
        let game = ThrottleDecision::Defer { reason: ThrottleDeferReason::BlockedWhilePlaying };
        let mut worker = WorkerThrottle::default();
        assert!(!worker.transition(allow, true, false, false)); // anonymous paused worker
        assert!(!worker.transition(allow, true, false, true));
        assert!(!worker.transition(allow, true, true, false));
        assert_eq!(worker.pause_origin, Some(PauseOrigin::NetworkLost));
        assert!(!worker.transition(game, true, true, false));
        assert_eq!(worker.pause_origin, Some(PauseOrigin::NetworkLost));
        assert!(!worker.transition(game, true, true, true)); // reconnect while playing
        assert_eq!(worker.pause_origin, Some(PauseOrigin::InGame));
        assert!(!worker.transition(allow, true, false, false)); // game exits while offline
        assert_eq!(worker.pause_origin, Some(PauseOrigin::NetworkLost));
        assert!(worker.transition(allow, true, false, true));
        assert!(!worker.transition(allow, true, false, true));
        for origin in [PauseOrigin::User, PauseOrigin::Sleep, PauseOrigin::ScheduleWindow] {
            worker.pause_origin = Some(origin);
            assert!(!worker.transition(allow, true, true, true));
            assert_eq!(worker.pause_origin, Some(origin));
        }
    }

    #[test]
    fn scheduled_window_handles_daytime_midnight_wrap_and_full_day() {
        let daytime = ScheduleWindow::from_hours(1, 7);
        assert!(!daytime.contains(LocalClockTime::new(0, 59)));
        assert_eq!(daytime.minutes_until_open(LocalClockTime::new(0, 59)), 1);
        assert!(daytime.contains(LocalClockTime::new(1, 0)));
        assert!(daytime.contains(LocalClockTime::new(6, 59)));
        assert!(!daytime.contains(LocalClockTime::new(7, 0)));
        assert_eq!(daytime.minutes_until_open(LocalClockTime::new(7, 0)), 18 * 60);

        let overnight = ScheduleWindow::from_hours(23, 7);
        assert!(overnight.contains(LocalClockTime::new(23, 0)));
        assert!(overnight.contains(LocalClockTime::new(0, 0)));
        assert!(overnight.contains(LocalClockTime::new(6, 59)));
        assert!(!overnight.contains(LocalClockTime::new(7, 0)));
        assert!(!overnight.contains(LocalClockTime::new(22, 59)));
        assert_eq!(overnight.minutes_until_open(LocalClockTime::new(22, 59)), 1);

        let all_day = ScheduleWindow::from_hours(3, 3);
        assert!(all_day.contains(LocalClockTime::new(15, 30)));
        assert_eq!(all_day.minutes_until_open(LocalClockTime::new(15, 30)), 0);
    }

    #[test]
    fn w53_actor_cap_store_and_later_publish_are_ordered_for_the_same_worker() {
        use std::sync::{Barrier, RwLock, TryLockError};
        let policy = |cap| ThrottlePolicy {
            limit_bandwidth: cap != 0, limit_kib_per_sec: cap, ..Default::default()
        };
        for (old, new, paused) in [(0, 512, false), (512, 0, true), (640, 640, false)] {
            let live = RwLock::new(LiveThrottle::default());
            let worker = Arc::new(depot::Progress::default());
            worker.paused.store(paused, Ordering::Release);
            live.write().unwrap().publish(policy(old));
            live.write().unwrap().attach(&worker);
            let gap = Barrier::new(2);
            let serialized = std::thread::scope(|scope| {
                let actor = scope.spawn(|| with_worker_cap(&live, |cap| {
                    gap.wait(); // Actor sampled, but has not yet stored into the worker.
                    gap.wait();
                    worker.limit_kbps.store(cap, Ordering::Release);
                }));
                gap.wait();
                let pending = match live.try_write() {
                    Ok(mut guard) => { guard.publish(policy(new)); false }
                    Err(TryLockError::WouldBlock) => true,
                    Err(TryLockError::Poisoned(_)) => unreachable!(),
                };
                gap.wait();
                if pending { live.write().unwrap().publish(policy(new)); }
                actor.join().unwrap();
                pending
            });
            assert_eq!(worker.limit_kbps.load(Ordering::Acquire), u64::from(new));
            assert_eq!(worker.paused.load(Ordering::Acquire), paused);
            assert!(serialized);
        }
    }

    #[test]
    fn w36_download_midnight_admission_and_live_kib_caps_are_independent() {
        let window = ScheduleWindow::from_hours(23, 7);
        let mut live = LiveThrottle::default();
        let active = Arc::new(depot::Progress::default());
        let paused = Arc::new(depot::Progress::default());
        paused.paused.store(true, Ordering::Release);
        live.attach(&active);
        live.attach(&paused);
        for kib in [256, 712, 100_000] {
            let policy = ThrottlePolicy { auto_updates_enabled: true, allowed_window: Some(window),
                limit_bandwidth: true, limit_kib_per_sec: kib, ..Default::default() };
            // Both independently admitted live workers receive the same exact KiB/s cap.
            live.publish(policy);
            assert_eq!(active.limit_kbps.load(Ordering::Acquire), u64::from(kib));
            assert_eq!(paused.limit_kbps.load(Ordering::Acquire), u64::from(kib));
            assert_eq!(policy.cap_bytes_per_sec(), Some(u64::from(kib) * 1024));
            assert!(!active.paused.load(Ordering::Acquire));
            assert!(paused.paused.load(Ordering::Acquire));
            for (hour, minute, allowed) in [(22,59,false), (23,0,true), (0,0,true), (6,59,true), (7,0,false)] {
                let ctx = ThrottleContext { now: LocalClockTime::new(hour, minute),
                    trigger: DownloadTriggerKind::AutoUpdate, ..Default::default() };
                assert_eq!(evaluate_throttle(&policy, &ctx).is_allowed(), allowed);
                for trigger in [DownloadTriggerKind::AdmittedBackground, DownloadTriggerKind::Manual] {
                    let admitted = ThrottleContext { trigger, ..ctx };
                    assert_eq!(evaluate_throttle(&policy, &admitted), ThrottleDecision::Allow {
                        cap_bytes_per_sec: Some(u64::from(kib) * 1024), limit_kbps: u64::from(kib),
                    });
                }
            }
            // Native settings intentionally represent equal hours as closed for NEW updates
            // (auto_updates_enabled=false and no window), rather than a full-day ScheduleWindow.
            let closed = ThrottlePolicy { auto_updates_enabled: false, allowed_window: None, ..policy };
            live.publish(closed);
            let new = ThrottleContext { trigger: DownloadTriggerKind::AutoUpdate, ..Default::default() };
            assert!(!evaluate_throttle(&closed, &new).is_allowed());
            let admitted = ThrottleContext { trigger: DownloadTriggerKind::AdmittedBackground, ..new };
            assert!(evaluate_throttle(&closed, &admitted).is_allowed());
            assert_eq!(active.limit_kbps.load(Ordering::Acquire), u64::from(kib));
            assert!(!active.paused.load(Ordering::Acquire) && paused.paused.load(Ordering::Acquire));
        }
        live.publish(ThrottlePolicy { limit_bandwidth: false, limit_kib_per_sec: 100_000, ..Default::default() });
        assert_eq!(active.limit_kbps.load(Ordering::Acquire), 0);
        assert_eq!(paused.limit_kbps.load(Ordering::Acquire), 0);
        assert!(paused.paused.load(Ordering::Acquire));
    }

    #[test]
    fn manual_downloads_bypass_schedule_and_gameplay_but_enforce_bandwidth_cap() {
        let policy = ThrottlePolicy {
            auto_updates_enabled: false,
            allow_while_playing: false,
            allowed_window: Some(ScheduleWindow::from_hours(2, 6)),
            limit_bandwidth: true,
            limit_kib_per_sec: 4_096,
        };
        let ctx = ThrottleContext {
            now: LocalClockTime::new(14, 0),
            trigger: DownloadTriggerKind::Manual,
            is_playing: true,
            per_game_override: GameplayThrottleOverride::NeverAllow,
        };
        let decision = evaluate_throttle(&policy, &ctx);
        assert_eq!(
            decision,
            ThrottleDecision::Allow {
                cap_bytes_per_sec: Some(4_096 * BYTES_PER_KIB),
                limit_kbps: 4_096,
            }
        );
        assert!(decision.is_allowed());
        assert_eq!(decision.cap_bytes_per_sec(), Some(4_194_304));
        assert_eq!(decision.limit_kbps(), 4_096);
        assert_eq!(decision.defer_reason(), None);
    }

    #[test]
    fn apply_throttle_updates_progress_cap_and_pauses_when_deferred() {
        let progress = depot::Progress::default();
        let policy = ThrottlePolicy {
            auto_updates_enabled: true,
            allow_while_playing: false,
            allowed_window: Some(ScheduleWindow::from_hours(23, 7)),
            limit_bandwidth: true,
            limit_kib_per_sec: 2_048,
        };

        // Inside window & not playing -> allowed, sets limit_kbps without forcing pause.
        let allowed = apply_throttle_to_progress(
            &progress,
            &policy,
            &ThrottleContext {
                now: LocalClockTime::new(23, 30),
                trigger: DownloadTriggerKind::AutoUpdate,
                is_playing: false,
                per_game_override: GameplayThrottleOverride::UseGlobal,
            },
        );
        assert!(allowed.is_allowed());
        assert_eq!(progress.limit_kbps.load(Ordering::Relaxed), 2_048);
        assert!(!progress.paused.load(Ordering::Relaxed));

        // Launching a game with default policy defers auto-update and pauses progress.
        let blocked = apply_throttle_to_progress(
            &progress,
            &policy,
            &ThrottleContext {
                now: LocalClockTime::new(23, 35),
                trigger: DownloadTriggerKind::AutoUpdate,
                is_playing: true,
                per_game_override: GameplayThrottleOverride::UseGlobal,
            },
        );
        assert_eq!(blocked.defer_reason(), Some(ThrottleDeferReason::BlockedWhilePlaying));
        assert!(progress.paused.load(Ordering::Relaxed));

        // Per-game AlwaysAllow permits download while playing, but preserves user pause state.
        let override_allow = apply_throttle_to_progress(
            &progress,
            &policy,
            &ThrottleContext {
                now: LocalClockTime::new(23, 40),
                trigger: DownloadTriggerKind::AutoUpdate,
                is_playing: true,
                per_game_override: GameplayThrottleOverride::AlwaysAllow,
            },
        );
        assert!(override_allow.is_allowed());
        assert!(progress.paused.load(Ordering::Relaxed), "must not clobber existing pause");

        // Disabled or zero bandwidth cap resolves to unlimited (0 KiB/s).
        let unlimited_policy = ThrottlePolicy { limit_bandwidth: false, limit_kib_per_sec: 5_000, ..policy };
        assert_eq!(unlimited_policy.cap_bytes_per_sec(), None);
        assert_eq!(unlimited_policy.effective_limit_kbps(), 0);
        let zero_policy = ThrottlePolicy { limit_bandwidth: true, limit_kib_per_sec: 0, ..policy };
        assert_eq!(zero_policy.cap_bytes_per_sec(), None);
        assert_eq!(zero_policy.effective_limit_kbps(), 0);
    }

    #[test]
    fn set_speed_limit_and_active_schedule_evaluation_enforce_caps_and_windows() {
        let base_policy = ThrottlePolicy {
            auto_updates_enabled: true,
            allow_while_playing: false,
            allowed_window: Some(ScheduleWindow::from_hours(23, 7)),
            limit_bandwidth: false,
            limit_kib_per_sec: 0,
        };
        set_active_throttle_policy(base_policy);
        assert_eq!(speed_limit_kbps(), 0);

        // Configure custom cap (5 MiB/s) while keeping the 23:00-07:00 schedule window.
        set_speed_limit(5_120);
        assert_eq!(speed_limit_kbps(), 5_120);

        let progress = depot::Progress::default();
        // Inside wrap-around midnight window (02:15) -> permitted at 5120 KiB/s.
        let inside = apply_active_throttle(
            &progress,
            &ThrottleContext {
                now: LocalClockTime::new(2, 15),
                trigger: DownloadTriggerKind::AutoUpdate,
                is_playing: false,
                per_game_override: GameplayThrottleOverride::UseGlobal,
            },
        );
        assert_eq!(
            inside,
            ThrottleDecision::Allow {
                cap_bytes_per_sec: Some(5_120 * BYTES_PER_KIB),
                limit_kbps: 5_120,
            }
        );
        assert_eq!(progress.limit_kbps.load(Ordering::Relaxed), 5_120);
        assert!(!progress.paused.load(Ordering::Relaxed));

        // Outside window (12:00) -> auto-update deferred and progress paused.
        let outside = apply_active_throttle(
            &progress,
            &ThrottleContext {
                now: LocalClockTime::new(12, 0),
                trigger: DownloadTriggerKind::AutoUpdate,
                is_playing: false,
                per_game_override: GameplayThrottleOverride::UseGlobal,
            },
        );
        assert_eq!(
            outside.defer_reason(),
            Some(ThrottleDeferReason::OutsideScheduleWindow {
                opens_at: LocalClockTime::from_hour(23),
                minutes_until_open: 11 * 60,
            })
        );
        assert!(progress.paused.load(Ordering::Relaxed));

        // Reset speed limit to 0 (unlimited) and verify active evaluation.
        set_speed_limit(0);
        assert_eq!(speed_limit_kbps(), 0);
        let unlimited = evaluate_active_throttle(&ThrottleContext {
            now: LocalClockTime::new(23, 30),
            trigger: DownloadTriggerKind::AutoUpdate,
            is_playing: false,
            per_game_override: GameplayThrottleOverride::UseGlobal,
        });
        assert_eq!(
            unlimited,
            ThrottleDecision::Allow {
                cap_bytes_per_sec: None,
                limit_kbps: 0,
            }
        );

        // Restore default global policy so other tests see a clean state.
        set_active_throttle_policy(ThrottlePolicy::default());
    }

    #[test]
    fn only_interrupted_reads_are_held_across_pause() {
        use std::io::ErrorKind;
        for kind in [ErrorKind::Interrupted, ErrorKind::TimedOut, ErrorKind::ConnectionReset] {
            assert!(pause_interrupted_read(&depot::Error::Io(kind.into())));
        }
        for err in [depot::Error::Cancelled, depot::Error::Format("bad manifest".into()),
            depot::Error::Io(ErrorKind::PermissionDenied.into())] {
            assert!(!pause_interrupted_read(&err));
        }
    }

    #[tokio::test]
    async fn read_interrupted_between_control_ticks_waits_for_explicit_resume() {
        use std::sync::atomic::AtomicUsize;
        let progress = depot::Progress::default();
        let calls = AtomicUsize::new(0);
        let result = run_pausable(&progress, || async {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                progress.paused.store(true, Ordering::Release);
                Err(depot::Error::Io(std::io::ErrorKind::Interrupted.into()))
            } else { Ok(7u32) }
        });
        tokio::pin!(result);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(75), &mut result).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(progress.paused.load(Ordering::Acquire));
        progress.paused.store(false, Ordering::Release);
        assert_eq!(result.await.unwrap(), 7);
    }

    #[tokio::test]
    async fn pause_during_preparing_suspends_cleanly_without_network_calls_or_failure() {
        use std::sync::atomic::AtomicUsize;

        let progress = Arc::new(depot::Progress::default());
        progress.set_phase(depot::Phase::Preparing);
        progress.paused.store(true, Ordering::Release);

        let rpc_calls = Arc::new(AtomicUsize::new(0));
        let rpc_calls_inner = rpc_calls.clone();
        let prog_task = progress.clone();
        let handle = tokio::spawn(async move {
            run_pausable(&prog_task, || {
                let calls = rpc_calls_inner.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<u32, depot::Error>(42)
                }
            })
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(
            rpc_calls.load(Ordering::SeqCst),
            0,
            "pause during Preparing must emit 0 RPC/CDN calls"
        );
        let snap = status(553420, &progress, 0);
        assert!(snap.paused);
        assert_eq!(snap.phase, DownloadPhase::Preparing);
        assert!(snap.error.is_none());

        progress.paused.store(false, Ordering::Release);
        assert_eq!(handle.await.unwrap().unwrap(), 42);
        assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);

        // Explicit cancel while paused aborts cleanly as Cancelled.
        progress.paused.store(true, Ordering::Release);
        progress.cancel.store(true, Ordering::Release);
        let err = run_pausable(&progress, || async { Ok::<u32, depot::Error>(99) })
            .await
            .unwrap_err();
        assert!(matches!(err, depot::Error::Cancelled));
    }

    #[tokio::test]
    async fn run_pausable_awaits_live_connection_across_pause_and_channel_close() {
        use std::sync::atomic::AtomicUsize;

        let (tx, conn_rx) = tokio::sync::watch::channel(Connection::closed());
        let progress = Arc::new(depot::Progress::default());
        progress.set_phase(depot::Phase::Preparing);

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_inner = attempts.clone();
        let prog_task = progress.clone();
        let rx_task = conn_rx.clone();

        let handle = tokio::spawn(async move {
            run_pausable(&prog_task, || {
                let mut rx = rx_task.clone();
                let attempts = attempts_inner.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let _conn = SteamCdnAuth::live_connection(&mut rx)
                        .await
                        .ok_or_else(|| {
                            depot::Error::Format("CM connection unavailable".to_string())
                        })?;
                    Ok::<u32, depot::Error>(1)
                }
            })
            .await
        });

        // While CM is disconnected (reconnect window), run_pausable waits rather
        // than immediately using the stale closed Connection.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!handle.is_finished());

        // Pausing drops the in-flight live_connection wait cleanly; resuming
        // re-enters live_connection on a fresh watch receiver.
        progress.paused.store(true, Ordering::Release);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!handle.is_finished());
        progress.paused.store(false, Ordering::Release);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(!handle.is_finished());

        // Closing the watch channel surfaces a clean Format error instead of hanging.
        drop(tx);
        let err = handle.await.unwrap().unwrap_err();
        assert!(matches!(err, depot::Error::Format(_)));

        // Cancelling while awaiting a live CM reconnect aborts immediately as Cancelled.
        let (_tx2, rx2) = tokio::sync::watch::channel(Connection::closed());
        let prog2 = Arc::new(depot::Progress::default());
        let prog2_task = prog2.clone();
        let cancel_handle = tokio::spawn(async move {
            run_pausable(&prog2_task, || {
                let mut rx = rx2.clone();
                async move {
                    let Some(_conn) = SteamCdnAuth::live_connection(&mut rx).await else {
                        return Ok(Err(DepotKeyError::Failed(
                            "CM connection unavailable for depot key".to_string(),
                        )));
                    };
                    Ok::<Result<Vec<u8>, DepotKeyError>, depot::Error>(Ok(Vec::new()))
                }
            })
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        prog2.cancel.store(true, Ordering::Release);
        let cancelled = cancel_handle.await.unwrap().unwrap_err();
        assert!(matches!(cancelled, depot::Error::Cancelled));
    }
}

#[cfg(test)]
mod loopback_resilience_tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::Mutex;

    #[rustfmt::skip]
    const AES_SBOX: [u8; 256] = [
        0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
        0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
        0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
        0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
        0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
        0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
        0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
        0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
        0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
        0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
        0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
        0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
        0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
        0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
        0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
        0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
    ];

    fn aes256_expand_key(key: &[u8; 32]) -> [[u8; 16]; 15] {
        const RCON: [u8; 7] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];
        let mut w = [[0u8; 4]; 60];
        for i in 0..8 {
            w[i].copy_from_slice(&key[i * 4..i * 4 + 4]);
        }
        for i in 8..60 {
            let mut t = w[i - 1];
            if i % 8 == 0 {
                t = [
                    AES_SBOX[t[1] as usize] ^ RCON[i / 8 - 1],
                    AES_SBOX[t[2] as usize],
                    AES_SBOX[t[3] as usize],
                    AES_SBOX[t[0] as usize],
                ];
            } else if i % 8 == 4 {
                t = [
                    AES_SBOX[t[0] as usize],
                    AES_SBOX[t[1] as usize],
                    AES_SBOX[t[2] as usize],
                    AES_SBOX[t[3] as usize],
                ];
            }
            for b in 0..4 {
                w[i][b] = w[i - 8][b] ^ t[b];
            }
        }
        let mut rk = [[0u8; 16]; 15];
        for r in 0..15 {
            for c in 0..4 {
                rk[r][c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
            }
        }
        rk
    }

    fn aes256_encrypt_block(rk: &[[u8; 16]; 15], input: [u8; 16]) -> [u8; 16] {
        let xtime = |x: u8| (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 };
        let mut s = input;
        for i in 0..16 {
            s[i] ^= rk[0][i];
        }
        for round in 1..=14 {
            for b in &mut s {
                *b = AES_SBOX[*b as usize];
            }
            let (s1, s5, s9, s13) = (s[1], s[5], s[9], s[13]);
            s[1] = s5; s[5] = s9; s[9] = s13; s[13] = s1;
            let (s2, s6, s10, s14) = (s[2], s[6], s[10], s[14]);
            s[2] = s10; s[6] = s14; s[10] = s2; s[14] = s6;
            let (s3, s7, s11, s15) = (s[3], s[7], s[11], s[15]);
            s[3] = s15; s[7] = s3; s[11] = s7; s[15] = s11;
            if round < 14 {
                for col in 0..4 {
                    let i = col * 4;
                    let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                    let t = a0 ^ a1 ^ a2 ^ a3;
                    s[i] ^= t ^ xtime(a0 ^ a1);
                    s[i + 1] ^= t ^ xtime(a1 ^ a2);
                    s[i + 2] ^= t ^ xtime(a2 ^ a3);
                    s[i + 3] ^= t ^ xtime(a3 ^ a0);
                }
            }
            for i in 0..16 {
                s[i] ^= rk[round][i];
            }
        }
        s
    }

    fn encrypt_depot_chunk(raw: &[u8], key: &[u8; 32], iv: [u8; 16]) -> (Vec<u8>, Vec<u8>) {
        let sha = Sha1::digest(raw).to_vec();
        let mut zip_buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("chunk", opts).unwrap();
            zw.write_all(raw).unwrap();
            zw.finish().unwrap();
        }
        let rk = aes256_expand_key(key);
        let pad_len = 16 - (zip_buf.len() % 16);
        zip_buf.extend(std::iter::repeat_n(pad_len as u8, pad_len));
        let mut out = Vec::with_capacity(16 + zip_buf.len());
        out.extend_from_slice(&aes256_encrypt_block(&rk, iv));
        let mut prev = iv;
        for blk in zip_buf.chunks_exact(16) {
            let mut xored = [0u8; 16];
            for i in 0..16 {
                xored[i] = blk[i] ^ prev[i];
            }
            let ct = aes256_encrypt_block(&rk, xored);
            out.extend_from_slice(&ct);
            prev = ct;
        }
        assert_eq!(
            depot::chunk::decode_verified(&out, key, raw.len() as u32, &sha).unwrap(),
            raw
        );
        (sha, out)
    }

    fn hex_sha(sha: &[u8]) -> String {
        sha.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[tokio::test]
    async fn w94_l08_11_cm_error_classification_and_pause_interrupted_align_with_net_and_depot() {
        use net::ProxyTunnelError;
        use std::io;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. ProxyTunnelError & ServiceTransient EResult alignment from f342d672.
        for transient_tunnel in [
            ProxyTunnelError::TruncatedResponse,
            ProxyTunnelError::TimedOut,
            ProxyTunnelError::GatewayStatus(502),
            ProxyTunnelError::GatewayStatus(503),
            ProxyTunnelError::GatewayStatus(504),
        ] {
            let err = cm_transport_error(&net::Error::Io(transient_tunnel.into_io_error()))
                .expect("transient proxy tunnel fault must map to depot transport error");
            assert!(pause_interrupted_read(&err));
            assert!(Failure::from(err).is_transient_network());
        }
        for fatal_tunnel in [
            ProxyTunnelError::AuthRequired,
            ProxyTunnelError::RefusedStatus(403),
            ProxyTunnelError::MalformedStatusLine,
        ] {
            assert!(
                cm_transport_error(&net::Error::Io(fatal_tunnel.into_io_error())).is_none(),
                "{fatal_tunnel:?} must not auto-retry as transient transport"
            );
        }

        for transient_er in [
            10,
            16,
            eresult::SERVICE_UNAVAILABLE,
            eresult::TRY_ANOTHER_CM,
            eresult::RATE_LIMIT_EXCEEDED,
            eresult::LOGIN_THROTTLED,
        ] {
            let err = cm_transport_error(&net::Error::EResult(transient_er, "busy".into()))
                .expect("ServiceTransient EResult must map to transient transport");
            assert!(Failure::from(err).is_transient_network());
        }
        assert!(cm_transport_error(&net::Error::EResult(eresult::ACCESS_DENIED, "denied".into())).is_none());

        let bp = cm_transport_error(&net::Error::Io(io::Error::from(io::ErrorKind::BrokenPipe)))
            .expect("BrokenPipe must map to transient transport");
        assert!(pause_interrupted_read(&bp));
        assert!(Failure::from(bp).is_transient_network());

        // 2. pause_interrupted_read accepts proxy/gateway 502/503/429 while rejecting 403/407/404.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (status_line, expected_pausable) in [
            ("502 Bad Gateway", true),
            ("503 Service Unavailable", true),
            ("429 Too Many Requests", true),
            ("407 Proxy Authentication Required", false),
            ("403 Forbidden", false),
            ("404 Not Found", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let line = status_line.to_string();
            let srv = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(format!("HTTP/1.1 {line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
                    .await;
            });
            let err = client
                .get(format!("http://{addr}/manifest"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap_err()
                .without_url();
            srv.await.unwrap();
            assert_eq!(
                pause_interrupted_read(&depot::Error::Http(err)),
                expected_pausable,
                "status_line={status_line}"
            );
        }
    }

    #[tokio::test]
    async fn w94_l08_11_loopback_proxy_drop_resumes_with_sha1_chunk_verification_without_restarting_from_zero() {
        use depot::manifest::{Chunk, FileEntry};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let key = [0x42u8; 32];
        let c0 = vec![0xA1u8; 4096];
        let c1 = vec![0xB2u8; 4096];
        let mut full = Vec::with_capacity(8192);
        full.extend_from_slice(&c0);
        full.extend_from_slice(&c1);
        let (sha0, enc0) = encrypt_depot_chunk(&c0, &key, [0x10; 16]);
        let (sha1, enc1) = encrypt_depot_chunk(&c1, &key, [0x20; 16]);
        let hex0 = hex_sha(&sha0);
        let hex1 = hex_sha(&sha1);

        let chunks_map = Arc::new(HashMap::from([
            (hex0.clone(), enc0.clone()),
            (hex1.clone(), enc1.clone()),
        ]));
        let hit_counts: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let proxy_healthy = Arc::new(AtomicBool::new(false));
        let truncated_once = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));

        // Loopback forward proxy: chunk 0 always succeeds; chunk 1 drops mid-body once then
        // returns 502 Bad Gateway (Retry-After: 0) while `proxy_healthy == false`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let chunks_srv = chunks_map.clone();
        let hits_srv = hit_counts.clone();
        let healthy_srv = proxy_healthy.clone();
        let trunc_srv = truncated_once.clone();
        let stop_srv = shutdown.clone();
        let hex1_srv = hex1.clone();
        let srv = tokio::spawn(async move {
            loop {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(Ok((mut sock, _))) = tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    listener.accept(),
                )
                .await
                else {
                    continue;
                };
                let mut buf = [0u8; 2048];
                let Ok(Ok(n)) = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    sock.read(&mut buf),
                )
                .await
                else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or_default();
                let target = first.split_whitespace().nth(1).unwrap_or_default();
                let chunk_id = target.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
                *hits_srv.lock().unwrap().entry(chunk_id.clone()).or_insert(0) += 1;

                if chunk_id == hex1_srv && !healthy_srv.load(Ordering::SeqCst) {
                    if !trunc_srv.swap(true, Ordering::SeqCst) {
                        let body = chunks_srv.get(&chunk_id).unwrap();
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&body[..8]).await;
                        drop(sock);
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = sock.shutdown().await;
                    }
                    continue;
                }

                if let Some(body) = chunks_srv.get(&chunk_id) {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(body).await;
                    let _ = sock.shutdown().await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("steamapps").join("common").join("ResumeGame");
        std::fs::create_dir_all(&game).unwrap();

        let make_job = || depot::DepotJob {
            depot: 5,
            key: key.to_vec(),
            old: None,
            manifest: depot::Manifest {
                depot: 5,
                gid: 901,
                original_size: full.len() as u64,
                files: vec![FileEntry {
                    name: "data.bin".into(),
                    size: full.len() as u64,
                    sha: Sha1::digest(&full).to_vec(),
                    chunks: vec![
                        Chunk { sha: sha0.clone(), offset: 0, size: c0.len() as u32, compressed: enc0.len() as u32 },
                        Chunk { sha: sha1.clone(), offset: c0.len() as u64, size: c1.len() as u32, compressed: enc1.len() as u32 },
                    ],
                    directory: false,
                    executable: false,
                    link: None,
                }],
                ..Default::default()
            },
        };

        let cdn = Arc::new(
            depot::Cdn::new(vec![depot::Server::simple("cdn.loopback.test", false, 0.0)])
                .with_proxy(depot::ProxyConfig::Url(format!("http://{proxy_addr}"))),
        );

        // Phase 1: Chunk 0 downloads & writes to .sirpart; chunk 1 hits proxy drop + 502 outage.
        let p1 = Arc::new(depot::Progress::default());
        p1.concurrency.store(1, Ordering::Relaxed);
        let err = depot::install(cdn.clone(), &game, vec![make_job()], p1.clone())
            .await
            .unwrap_err();
        assert!(err.is_retryable(), "proxy outage must be retryable: {err:?}");
        assert!(matches!(
            err.classify(),
            depot::ErrorClass::ProxyOrGateway | depot::ErrorClass::TransportDrop
        ));
        let failure = Failure::from(err);
        assert!(failure.is_transient_network());
        assert!(failure.is_resumable_hold());
        assert!(failure.preserves_verified_files());
        assert!(!game.join("data.bin").exists(), "incomplete file must not publish early");

        let sirpart = game.join("data.bin.sirpart");
        assert!(sirpart.exists(), "verified partial .sirpart must be preserved on network drop");
        assert_eq!(&std::fs::read(&sirpart).unwrap()[..4096], c0.as_slice());

        // Inject torn/corrupt bytes into chunk 1's range to prove SHA-1 rejects damaged partial chunks.
        {
            use std::io::Seek;
            let mut f = std::fs::OpenOptions::new().write(true).open(&sirpart).unwrap();
            f.seek(std::io::SeekFrom::Start(4096)).unwrap();
            f.write_all(b"TORN").unwrap();
        }
        assert_eq!(hit_counts.lock().unwrap().get(&hex0).copied().unwrap_or(0), 1);

        // Phase 2: Upstream proxy comes back online -> reset pool -> resume without restarting from 0%.
        proxy_healthy.store(true, Ordering::SeqCst);
        cdn.reset_http_pool();
        let p2 = Arc::new(depot::Progress::default());
        p2.concurrency.store(1, Ordering::Relaxed);
        let report = depot::install(cdn.clone(), &game, vec![make_job()], p2.clone())
            .await
            .expect("resumed download must complete cleanly after proxy recovery");

        // Chunk 0 MUST NOT be re-downloaded (hit count stays 1); only torn chunk 1 fetched.
        assert_eq!(
            hit_counts.lock().unwrap().get(&hex0).copied().unwrap_or(0),
            1,
            "SHA-1 verified chunk 0 must be reused from .sirpart without re-downloading"
        );
        assert_eq!(p2.bytes_reused.load(Ordering::Relaxed), c0.len() as u64);
        assert_eq!(report.reused_bytes, c0.len() as u64);
        assert!(report.downloaded_bytes > 0);
        assert_eq!(std::fs::read(game.join("data.bin")).unwrap(), full);
        assert!(!sirpart.exists(), ".sirpart must be promoted/cleaned on completion");

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let app = OwnedApp {
                app_id: 1281930,
                name: "ResumeGame".into(),
                install_dir: "ResumeGame".into(),
                branches: vec![model::Branch { name: "public".into(), build_id: 27_054_496, ..Default::default() }],
                ..Default::default()
            };
            let req = InstallRequest {
                app_id: 1281930,
                library: root.path().to_path_buf(),
                steam_root: root.path().to_path_buf(),
                branch: "public".into(),
                language: "english".into(),
                skip_dlc: vec![],
                add_dlc: vec![],
                platform: String::new(),
            };
            write_app_manifest(&req, &app, "ResumeGame", &[(5, 901, full.len() as u64, None)], full.len() as u64, 76561197960265729, "windows").unwrap();
            let apps = root.path().join("steamapps");
            assert_eq!(installed_manifests(&apps, 1281930), vec![(5, 901)]);
            let leftover_tmps = std::fs::read_dir(&apps)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .count();
            assert_eq!(leftover_tmps, 0, "atomic manifest publish must leave zero .tmp files");
        }

        shutdown.store(true, Ordering::SeqCst);
        let _ = srv.await;
    }

    #[tokio::test]
    async fn w94_l11_08_loopback_incremental_update_survives_proxy_drop_and_publishes_atomically() {
        use depot::manifest::{Chunk, FileEntry};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let key = [0x77u8; 32];
        let unchanged = vec![0x11u8; 4096];
        let shared = vec![0x22u8; 4096];
        let v1_tail = vec![0x33u8; 4096];
        let v2_tail = vec![0x44u8; 4096];

        let mut patched_v1 = Vec::with_capacity(8192);
        patched_v1.extend_from_slice(&shared);
        patched_v1.extend_from_slice(&v1_tail);

        let mut patched_v2 = Vec::with_capacity(8192);
        patched_v2.extend_from_slice(&shared);
        patched_v2.extend_from_slice(&v2_tail);

        let (sha_unch, enc_unch) = encrypt_depot_chunk(&unchanged, &key, [0x01; 16]);
        let (sha_shared, enc_shared) = encrypt_depot_chunk(&shared, &key, [0x02; 16]);
        let (sha_v1_tail, enc_v1_tail) = encrypt_depot_chunk(&v1_tail, &key, [0x03; 16]);
        let (sha_v2_tail, enc_v2_tail) = encrypt_depot_chunk(&v2_tail, &key, [0x04; 16]);
        let hex_unch = hex_sha(&sha_unch);
        let hex_shared = hex_sha(&sha_shared);
        let hex_v2_tail = hex_sha(&sha_v2_tail);

        let proxy_healthy = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let unch_hits = Arc::new(AtomicUsize::new(0));
        let shared_hits = Arc::new(AtomicUsize::new(0));
        let v2_hits = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let healthy_srv = proxy_healthy.clone();
        let stop_srv = shutdown.clone();
        let unch_hits_srv = unch_hits.clone();
        let shared_hits_srv = shared_hits.clone();
        let v2_hits_srv = v2_hits.clone();
        let hex_unch_srv = hex_unch.clone();
        let hex_shared_srv = hex_shared.clone();
        let hex_v2_srv = hex_v2_tail.clone();
        let enc_v2_srv = enc_v2_tail.clone();
        let srv = tokio::spawn(async move {
            loop {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(Ok((mut sock, _))) = tokio::time::timeout(
                    std::time::Duration::from_millis(50),
                    listener.accept(),
                )
                .await
                else {
                    continue;
                };
                let mut buf = [0u8; 2048];
                let Ok(Ok(n)) = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    sock.read(&mut buf),
                )
                .await
                else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let target = head.lines().next().unwrap_or_default().split_whitespace().nth(1).unwrap_or_default();
                let chunk_id = target.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
                if chunk_id == hex_unch_srv {
                    unch_hits_srv.fetch_add(1, Ordering::SeqCst);
                } else if chunk_id == hex_shared_srv {
                    shared_hits_srv.fetch_add(1, Ordering::SeqCst);
                } else if chunk_id == hex_v2_srv {
                    v2_hits_srv.fetch_add(1, Ordering::SeqCst);
                    if !healthy_srv.load(Ordering::SeqCst) {
                        let _ = sock
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = sock.shutdown().await;
                        continue;
                    }
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        enc_v2_srv.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&enc_v2_srv).await;
                    let _ = sock.shutdown().await;
                    continue;
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = sock.shutdown().await;
            }
        });

        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("steamapps");
        let game = apps.join("common").join("PatchGame");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("unchanged.bin"), &unchanged).unwrap();
        std::fs::write(game.join("patched.bin"), &patched_v1).unwrap();

        let v1_manifest = depot::Manifest {
            depot: 5,
            gid: 1001,
            original_size: (unchanged.len() + patched_v1.len()) as u64,
            files: vec![
                FileEntry {
                    name: "unchanged.bin".into(),
                    size: unchanged.len() as u64,
                    sha: Sha1::digest(&unchanged).to_vec(),
                    chunks: vec![Chunk { sha: sha_unch.clone(), offset: 0, size: unchanged.len() as u32, compressed: enc_unch.len() as u32 }],
                    directory: false,
                    executable: false,
                    link: None,
                },
                FileEntry {
                    name: "patched.bin".into(),
                    size: patched_v1.len() as u64,
                    sha: Sha1::digest(&patched_v1).to_vec(),
                    chunks: vec![
                        Chunk { sha: sha_shared.clone(), offset: 0, size: shared.len() as u32, compressed: enc_shared.len() as u32 },
                        Chunk { sha: sha_v1_tail, offset: shared.len() as u64, size: v1_tail.len() as u32, compressed: enc_v1_tail.len() as u32 },
                    ],
                    directory: false,
                    executable: false,
                    link: None,
                },
            ],
            ..Default::default()
        };

        let v2_manifest = depot::Manifest {
            depot: 5,
            gid: 1002,
            original_size: (unchanged.len() + patched_v2.len()) as u64,
            files: vec![
                FileEntry {
                    name: "unchanged.bin".into(),
                    size: unchanged.len() as u64,
                    sha: Sha1::digest(&unchanged).to_vec(),
                    chunks: vec![Chunk { sha: sha_unch, offset: 0, size: unchanged.len() as u32, compressed: enc_unch.len() as u32 }],
                    directory: false,
                    executable: false,
                    link: None,
                },
                FileEntry {
                    name: "patched.bin".into(),
                    size: patched_v2.len() as u64,
                    sha: Sha1::digest(&patched_v2).to_vec(),
                    chunks: vec![
                        Chunk { sha: sha_shared, offset: 0, size: shared.len() as u32, compressed: enc_shared.len() as u32 },
                        Chunk { sha: sha_v2_tail, offset: shared.len() as u64, size: v2_tail.len() as u32, compressed: enc_v2_tail.len() as u32 },
                    ],
                    directory: false,
                    executable: false,
                    link: None,
                },
            ],
            ..Default::default()
        };

        let cdn = Arc::new(
            depot::Cdn::new(vec![depot::Server::simple("cdn.loopback.test", false, 0.0)])
                .with_proxy(depot::ProxyConfig::Url(format!("http://{proxy_addr}"))),
        );

        let make_update_job = || depot::DepotJob {
            depot: 5,
            key: key.to_vec(),
            old: Some(v1_manifest.clone()),
            manifest: v2_manifest.clone(),
        };

        // Phase 1: Incremental update drops mid-transfer on the new delta chunk.
        let p1 = Arc::new(depot::Progress::default());
        p1.concurrency.store(1, Ordering::Relaxed);
        let err = depot::install(cdn.clone(), &game, vec![make_update_job()], p1.clone())
            .await
            .unwrap_err();
        assert_eq!(err.classify(), depot::ErrorClass::ProxyOrGateway);
        let failure = Failure::from(err);
        assert!(failure.is_transient_network());
        assert!(failure.is_resumable_hold());

        // Existing v1 install remains completely intact & playable while update is held.
        assert_eq!(std::fs::read(game.join("unchanged.bin")).unwrap(), unchanged);
        assert_eq!(std::fs::read(game.join("patched.bin")).unwrap(), patched_v1);
        assert!(game.join("patched.bin.sirpart").exists());

        // Phase 2: Proxy recovers -> resume incremental update -> only new delta chunk fetched.
        proxy_healthy.store(true, Ordering::SeqCst);
        cdn.reset_http_pool();
        let p2 = Arc::new(depot::Progress::default());
        p2.concurrency.store(1, Ordering::Relaxed);
        let report = depot::install(cdn.clone(), &game, vec![make_update_job()], p2.clone())
            .await
            .expect("incremental update must resume and complete cleanly");

        assert_eq!(unch_hits.load(Ordering::SeqCst), 0, "unchanged file must never be fetched over network");
        assert_eq!(shared_hits.load(Ordering::SeqCst), 0, "shared v1 chunk must be reused locally without network fetch");
        assert!(v2_hits.load(Ordering::SeqCst) >= 2);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.reused_bytes, shared.len() as u64);
        assert_eq!(std::fs::read(game.join("unchanged.bin")).unwrap(), unchanged);
        assert_eq!(std::fs::read(game.join("patched.bin")).unwrap(), patched_v2);
        assert!(!game.join("patched.bin.sirpart").exists());

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let app_v2 = OwnedApp {
                app_id: 1281930,
                name: "PatchGame".into(),
                install_dir: "PatchGame".into(),
                branches: vec![model::Branch { name: "public".into(), build_id: 27_054_497, ..Default::default() }],
                ..Default::default()
            };
            let req = InstallRequest {
                app_id: 1281930,
                library: root.path().to_path_buf(),
                steam_root: root.path().to_path_buf(),
                branch: "public".into(),
                language: "english".into(),
                skip_dlc: vec![],
                add_dlc: vec![],
                platform: String::new(),
            };
            write_app_manifest(
                &req,
                &app_v2,
                "PatchGame",
                &[(5, 1002, v2_manifest.original_size, None)],
                v2_manifest.original_size,
                76561197960265729,
                "windows",
            )
            .unwrap();
            assert_eq!(installed_manifests(&apps, 1281930), vec![(5, 1002)]);
            let acf = std::fs::read_to_string(apps.join("appmanifest_1281930.acf")).unwrap();
            let doc = vdf::parse(&acf).unwrap();
            assert_eq!(doc.path(&["AppState"]).and_then(|s| s.u64("buildid")), Some(27_054_497));
            assert_eq!(doc.path(&["AppState"]).and_then(|s| s.u64("StateFlags")), Some(4));
        }

        shutdown.store(true, Ordering::SeqCst);
        let _ = srv.await;
    }

    #[test]
    fn m29d_exit_continuity_projection_distinguishes_ordinary_frozen_and_unknown() {
        let base = ExitContinuityInput {
            authenticated: true,
            has_active_or_queued: true,
            worker: Some((42, 7)),
            worker_persisted: true,
            ..Default::default()
        };
        assert_eq!(project_exit_continuity(base), ExitDownloadContinuity::PersistedOrdinary);
        assert_eq!(
            project_exit_continuity(ExitContinuityInput {
                worker_frozen: Some(FrozenWorkerStage::ReviewPending),
                worker_persisted: false,
                ..base
            }),
            ExitDownloadContinuity::FrozenReviewPending,
        );
        assert_eq!(
            project_exit_continuity(ExitContinuityInput {
                worker_frozen: Some(FrozenWorkerStage::Accepted),
                worker_persisted: false,
                ..base
            }),
            ExitDownloadContinuity::FrozenAccepted,
        );
        for unknown in [
            ExitContinuityInput { authenticated: false, ..base },
            ExitContinuityInput { persistence_unsaved: true, ..base },
            ExitContinuityInput { persistence_unreadable: true, ..base },
            ExitContinuityInput { worker_persisted: false, ..base },
            ExitContinuityInput { has_verifying: true, ..base },
            ExitContinuityInput { has_unmatched_active_row: true, ..base },
            ExitContinuityInput { worker: Some((42, 0)), ..base },
            ExitContinuityInput { worker: None, has_queued: true, queue_persisted: false, ..base },
        ] {
            assert_eq!(project_exit_continuity(unknown), ExitDownloadContinuity::Unknown);
        }
        assert_eq!(
            project_exit_continuity(ExitContinuityInput {
                worker: None,
                worker_persisted: false,
                has_queued: true,
                queue_persisted: true,
                ..base
            }),
            ExitDownloadContinuity::PersistedOrdinary,
        );
        assert!(frozen_preparing_pause_allowed(None));
        assert!(!frozen_preparing_pause_allowed(Some(FrozenWorkerStage::ReviewPending)));
        assert!(frozen_preparing_pause_allowed(Some(FrozenWorkerStage::Accepted)));
    }

    #[tokio::test]
    async fn m29d_frozen_preparing_180s_pause_expires_instead_of_resumable_pause() {
        let drive = if cfg!(windows) { "C:/synthetic-library" } else { "/synthetic-library" };
        let plan = Arc::new(FrozenDlcPlan {
            owner: 9, login_epoch: 7, ticket: 4, app_id: 123,
            request: InstallRequest {
                app_id: 123, library: drive.into(), steam_root: drive.into(),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                target: None,
                branch: "public".into(), language: "english".into(), platform: "linux".into(),
                skip_dlc: vec![], add_dlc: vec![125],
            },
            installed_build: 79,
            depot_manifests: vec![(19, 41)],
            target_manifests: vec![(19, 42)],
        });
        let started = std::time::Instant::now();
        let review_budget = std::time::Duration::from_secs(120);
        let pause_180s = std::time::Duration::from_secs(180);
        let (ready, _rx) = tokio::sync::mpsc::unbounded_channel();
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let worker = FrozenDlcWorker {
            language: None,
            plan: plan.clone(),
            live: live.clone(),
            expires: started + review_budget,
            ready,
        };
        assert!(!worker.review_expired_at(started + std::time::Duration::from_secs(119)));
        assert!(worker.review_expired_at(started + review_budget));
        assert!(worker.review_expired_at(started + pause_180s));

        // Even if Progress::paused is set during Preparing, an expired frozen
        // review terminates instead of remaining suspended as a resumable pause.
        let (ready2, _rx2) = tokio::sync::mpsc::unbounded_channel();
        let expired_worker = FrozenDlcWorker {
            language: None,
            plan,
            live,
            expires: started,
            ready: ready2,
        };
        let progress = Arc::new(depot::Progress::default());
        progress.paused.store(true, Ordering::Release);
        assert!(matches!(
            wait_if_paused_for(&progress, Some(&expired_worker)).await,
            Err(depot::Error::Cancelled)
        ));
        assert!(matches!(
            run_pausable_for(&progress, Some(&expired_worker), || async { Ok::<(), depot::Error>(()) }).await,
            Err(depot::Error::Cancelled)
        ));
    }

    #[test]
    fn m30b_frozen_write_cancel_precedes_the_actual_grant_probe() {
        let p = depot::Progress::default();
        assert!(frozen_before_write_gate(&p, || true).is_ok());
        let denied = frozen_before_write_gate(&p, || false).unwrap_err();
        assert_ne!(content_failure(&Failure::from(denied)), crate::game_language::ContentPhase::Cancelled);
        let interrupted = frozen_before_write_gate(&p, || {
            p.cancel.store(true, Ordering::Release);
            false
        });
        assert!(matches!(interrupted, Err(depot::Error::Cancelled)));
        assert!(matches!(frozen_before_write_gate(&p, || panic!("cancelled worker must not probe source")),
            Err(depot::Error::Cancelled)));
    }

    #[tokio::test]
    async fn m30b_frozen_worker_cancellation_preserves_typed_admission_result() {
        use crate::game_language::ContentPhase::Cancelled;
        let (job, _view) = crate::game_language::synthetic_language_job_for("french");
        assert!(job.claim());
        let plan = Arc::new(job.plan.clone());
        let (ready, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let worker = FrozenDlcWorker {
            language: Some(job), plan: plan.clone(), live: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            expires: std::time::Instant::now() + std::time::Duration::from_secs(120), ready,
        };
        let progress = Arc::new(depot::Progress::default());
        progress.cancel.store(true, Ordering::Release);
        let error = worker.authorize(&progress, plan.target_manifests.clone()).await.unwrap_err();
        assert_eq!(content_failure(&error), Cancelled);
        assert!(rx.try_recv().is_err(), "cancel before admission sends no proof");

        let progress = Arc::new(depot::Progress::default());
        let cancel = async {
            let proof = rx.recv().await.expect("original real worker proof");
            assert!(Arc::ptr_eq(&proof.progress, &progress));
            progress.cancel.store(true, Ordering::Release);
            worker.live.store(false, Ordering::Release);
            proof.advance.send(false).unwrap();
        };
        let (result, ()) = tokio::join!(worker.authorize(&progress, plan.target_manifests.clone()), cancel);
        assert_eq!(content_failure(&result.unwrap_err()), Cancelled);

        let mut throttle = WorkerThrottle::default();
        throttle.priority = true;
        throttle.manual(true, true);
        assert!(throttle.resume_override);
        throttle.retire_cancelled();
        assert!(!throttle.resume_override && !throttle.priority && !throttle.owns_pause);
        assert_eq!(throttle.pause_origin(), None);
    }

    #[test]
    fn m29d_free_tool_license_projection_requires_exact_owner_epoch_and_row() {
        let queued = FreeToolLicenseProjection {
            owner: 7,
            login_epoch: 3,
            app_id: 3029110,
            row_id: None,
            state: FreeToolLicenseState::AwaitingMembership,
        };
        assert!(queued.matches_scope(7, 3, 3029110, None));
        assert!(!queued.matches_scope(8, 3, 3029110, None));
        assert!(!queued.matches_scope(7, 4, 3029110, None));
        assert!(!queued.matches_scope(7, 3, 3029111, None));
        assert!(!queued.matches_scope(7, 3, 3029110, Some(99)));
        let held = FreeToolLicenseProjection {
            row_id: Some(99),
            state: FreeToolLicenseState::TimedOut,
            ..queued
        };
        assert!(held.matches_scope(7, 3, 3029110, Some(99)));
        assert!(!held.matches_scope(7, 3, 3029110, Some(100)));
        assert!(!held.matches_scope(7, 3, 3029110, None));
        assert!(!held.matches_scope(0, 3, 3029110, Some(99)));
        assert!(!held.matches_scope(7, 0, 3029110, Some(99)));
    }
}
