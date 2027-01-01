//! Source-bound projection for the two independently managed update channels.
//! Provisioned, signed metadata is read separately from manual build labels
//! and the unverified local comparison. No channel or installer write port.
use super::*;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hardware_info::UpdateChannel as Channel;
mod managed;
mod native_os_status;
mod providers;
use managed::{Lookup, Readbacks};
use providers::{InstalledOs, NativePort, SteamClientChannel};

const TIMEOUT: Duration = Duration::from_secs(5);
const CACHE_MAX_AGE: Duration = Duration::from_secs(300);
const PREVIEW_MAX_AGE: Duration = Duration::from_secs(30);
const NOTICE_MAX_AGE: Duration = Duration::from_secs(8);
// A manual visit may wait for a retired read, discover the configured source,
// and then acquire a new ticket. Bound the whole interaction as well.
const OS_CHECK_MAX_AGE: Duration = Duration::from_secs(15);
const STATE_KEY: &str = "sys-managed-update-channels";
const OS_ROW: &str = "sys-os-update-channel";
const CLIENT_ROW: &str = "sys-client-update-channel";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Os,
    Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    ManagedOsService,
    VerifiedAuroraRelease,
}

impl Target {
    fn origin(self) -> Origin {
        match self {
            Self::Os => Origin::ManagedOsService,
            Self::Client => Origin::VerifiedAuroraRelease,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Os => 0,
            Self::Client => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Os => steam_system_text(
                "Armada system update channel", "Canal de mise à jour du système Armada",
                "Canal de actualización del sistema Armada", "Канал обновлений системы Armada",
                "Armada 系统更新通道",
            ),
            Self::Client => t!("Aurora client update channel"),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Os => OS_ROW,
            Self::Client => CLIENT_ROW,
        }
    }
}

fn fresh(now: Instant, seen: Instant, limit: Duration) -> bool {
    now.checked_duration_since(seen).is_some_and(|age| age < limit)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Observation<T> {
    seen: Instant,
    value: T,
}

impl<T> Observation<T> {
    fn read(&self, now: Instant) -> Option<&T> {
        fresh(now, self.seen, CACHE_MAX_AGE).then_some(&self.value)
    }
}

// This is an already-authenticated provider readback, not a wire format. Do
// not deserialize it from the candidate cache or instantiate it from env!().
#[derive(Clone, Debug, PartialEq, Eq)]
struct ManagedStatus {
    origin: Origin,
    peer: managed::Peer,
    revision: u64,
    expires: Instant,
    current: Observation<Option<Channel>>,
    allowed: Observation<Vec<Channel>>,
    candidate: Observation<Option<String>>,
    deployment: Option<String>,
    source: Option<String>,
}

impl ManagedStatus {
    fn belongs_to(&self, target: Target) -> bool {
        self.origin == target.origin() && self.peer.valid_for(target) && self.revision != 0
    }

    fn live(&self, now: Instant) -> bool { now < self.expires }

    fn same_catalog(&self, previous: &Self) -> bool {
        self.peer == previous.peer && self.revision == previous.revision && self.same_facts(previous)
    }

    fn valid_receipt(&self, target: Target, peer: &managed::Peer, issued: Instant, now: Instant) -> bool {
        self.belongs_to(target) && &self.peer == peer && now >= issued
            && self.live(now) && issued.checked_add(CACHE_MAX_AGE).is_some_and(|limit| self.expires <= limit)
            && [self.current.seen, self.allowed.seen, self.candidate.seen]
                .into_iter().all(|at| issued <= at && at <= now)
            && self.allowed.value.len() <= 16
            && self.candidate.value.as_deref().is_none_or(valid_version)
    }

    fn same_facts(&self, previous: &Self) -> bool {
        self.current.value == previous.current.value && self.allowed.value == previous.allowed.value
            && self.candidate.value == previous.candidate.value
            && self.deployment == previous.deployment && self.source == previous.source
    }

    /// A refreshed read can replace only the observation clock, not what
    /// the user reviewed. Both the original and live capabilities still
    /// have to permit this exact operation; a refresh cannot extend a review.
    fn can_revalidate_review(
        &self, reviewed: &Self, target: Target, operation: &Operation, now: Instant,
    ) -> bool {
        self.belongs_to(target) && reviewed.belongs_to(target)
            && self.peer == reviewed.peer && self.revision == reviewed.revision
            && self.same_facts(reviewed)
            && self.current.seen >= reviewed.current.seen
            && self.allowed.seen >= reviewed.allowed.seen
            && self.candidate.seen >= reviewed.candidate.seen
            && reviewed.permits(operation, now) && self.permits(operation, now)
    }

    fn current(&self, now: Instant) -> Option<Channel> {
        if !self.live(now) { return None; }
        self.current.read(now).copied().flatten().filter(|value| *value != Channel::Unknown)
    }

    fn candidate(&self, now: Instant) -> Option<&str> {
        self.current(now)?; // a candidate must still have a current channel
        self.candidate.read(now).and_then(Option::as_deref).filter(|value| valid_version(value))
    }

    /// Sole input for the indicator is an authenticated, still-observed
    /// managed candidate on a current channel; never an unverified file check.
    fn badge_deadline(&self, target: Target, now: Instant, observed_after: Option<Instant>) -> Option<Instant> {
        if !self.belongs_to(target)
            || observed_after.is_some_and(|at| self.current.seen <= at || self.candidate.seen <= at)
        {
            return None;
        }
        self.current(now)?;
        self.candidate(now)?;
        Some(self.expires.min(self.current.seen.checked_add(CACHE_MAX_AGE)?)
            .min(self.candidate.seen.checked_add(CACHE_MAX_AGE)?))
    }

    fn next_expiry(&self, now: Instant) -> Option<Duration> {
        [self.current.seen, self.allowed.seen, self.candidate.seen].into_iter()
            .filter_map(|seen| CACHE_MAX_AGE.checked_sub(now.checked_duration_since(seen)?))
            .chain(self.expires.checked_duration_since(now))
            .filter(|left| !left.is_zero()).min()
    }

    fn allowed_choices(&self, now: Instant) -> Vec<Channel> {
        let mut choices = Vec::new();
        if !self.live(now) { return choices; }
        let Some(allowed) = self.allowed.read(now) else { return choices };
        for value in allowed {
            if *value != Channel::Unknown && !choices.contains(value) {
                choices.push(*value);
            }
        }
        choices
    }

    fn permits(&self, operation: &Operation, now: Instant) -> bool {
        let Some(current) = self.current(now) else { return false };
        match operation {
            Operation::Switch(channel) => current != *channel && self.allowed_choices(now).contains(channel),
            Operation::Apply(version) => self.candidate(now) == Some(version.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Switch(Channel),
    Apply(String),
}

#[derive(Clone)]
struct Preview {
    request: u64,
    target: Target,
    snapshot: ManagedStatus,
    proposed: Operation,
    opened: Instant,
}

impl Preview {
    fn still_valid(&self, current: Option<&ManagedStatus>, now: Instant) -> bool {
        fresh(now, self.opened, PREVIEW_MAX_AGE)
            && current.is_some_and(|value| {
                value.can_revalidate_review(&self.snapshot, self.target, &self.proposed, now)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CachedComparison {
    NoNewer,
    Candidate(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckFailure {
    Missing,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resolution {
    Refused,
    Invalidated,
    #[cfg(test)]
    ReadBack,
}

#[derive(Clone)]
struct ResolutionNotice {
    target: Target,
    channel: Channel,
    switching_channel: bool,
    kind: Resolution,
    at: Instant,
}

impl ResolutionNotice {
    fn from_preview(preview: &Preview, kind: Resolution, at: Instant) -> Self {
        Self {
            target: preview.target,
            channel: preview.snapshot.current.value.unwrap_or_default(),
            switching_channel: matches!(&preview.proposed, Operation::Switch(_)),
            kind,
            at,
        }
    }
}

#[derive(Default)]
struct PresentedCatalog {
    epoch: u64,
    snapshot: Option<ManagedStatus>,
}

impl PresentedCatalog {
    fn observe(&mut self, status: Option<&ManagedStatus>) {
        let unchanged = match (self.snapshot.as_ref(), status) {
            (Some(before), Some(after)) => after.same_catalog(before),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.epoch = self.epoch.wrapping_add(1);
            self.snapshot = status.cloned();
        }
    }
}

type CacheResult = Result<CachedComparison, CheckFailure>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheVisit {
    page: u64,
    wake: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheFailure { Timeout, Refused }

struct CacheRequest {
    visit: CacheVisit,
    id: u64,
    started: Instant,
    visible: bool,
    reader: std::thread::JoinHandle<CacheResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheControl {
    Unavailable,
    Check { visit: CacheVisit, seen: u64 },
    Cancel { visit: CacheVisit, id: u64 },
    Draining,
}

#[derive(Default)]
struct UpdateState {
    // Consume actual native read-port observations. No cache or build label
    // can populate this independently source-bound managed state.
    managed: Readbacks,
    native: NativePort,
    preview: Option<Preview>,
    next_request: u64,
    resolution: Option<ResolutionNotice>,
    catalogs: [PresentedCatalog; 2],
    cache: Option<(Instant, CacheResult)>,
    // A completed read error owns the current verdict without renewing the last success.
    cache_previous: Option<(Instant, CachedComparison)>,
    pending: Option<CacheRequest>,
    cache_visit: Option<CacheVisit>,
    cache_failure: Option<(CacheVisit, u64, CacheFailure)>,
    last_cache_request: u64,
    last_frame: Option<u64>,
    // A previously accepted readback must not get a new visual lease just
    // because the Settings page repaints after a wake or logind reconnect.
    badge_wake: Option<(u64, Option<Instant>)>,
    os_check: OsCheckFeedback,
    // The dismissal pass still owns input, even if egui rebuilds this frame.
    os_check_exit: Option<(CacheVisit, u64)>,
}

impl UpdateState {
    fn status(&self, target: Target) -> Option<&ManagedStatus> {
        self.managed.status(target)
    }

    fn lookup(&self, target: Target) -> Lookup {
        self.native.pending_phase(target).unwrap_or_else(|| self.managed.lookup(target))
    }

    fn catalog_epoch(&self, target: Target) -> u64 { self.catalogs[target.index()].epoch }

    fn sync_catalogs(&mut self) {
        for target in [Target::Os, Target::Client] {
            let status = if self.lookup(target) == Lookup::Ready {
                self.managed.status(target)
            } else {
                None
            };
            self.catalogs[target.index()].observe(status);
        }
    }

    fn refresh_managed(&mut self, now: Instant) {
        let epoch = current_wake_epoch();
        match self.badge_wake {
            None => self.badge_wake = Some((epoch, None)),
            Some((previous, _)) if previous != epoch => {
                self.badge_wake = Some((epoch, Some(now)));
                self.os_check = OsCheckFeedback::Idle;
                self.native.retire_steam_channel(now);
                self.native.retire_installed_os(now);
            }
            _ => {}
        }
        self.managed.drive_native(&mut self.native, now);
        self.sync_catalogs();
        self.poll(now); // revoke superseded reviews before drawing or accepting actions
        self.observe_os_check(now);
    }

    fn observe_os_check(&mut self, now: Instant) {
        let status = self.status(Target::Os);
        let readout = os_update_readout(status, self.lookup(Target::Os), now);
        self.os_check = self.os_check.observe(readout, status, now);
    }

    fn next_managed_wake(&self, now: Instant) -> Option<Duration> {
        self.managed.next_wake(now).into_iter().chain(self.native.next_wake(now))
            .chain(if let OsCheckFeedback::Checking(attempt) = self.os_check {
                attempt.issued.checked_add(OS_CHECK_MAX_AGE).map(|end| end.saturating_duration_since(now))
            } else { None }).min()
    }

    fn cached_badge_deadline(&self, now: Instant, wake_epoch: u64) -> Option<Instant> {
        let (epoch, observed_after) = self.badge_wake?;
        if epoch != wake_epoch {
            return None;
        }
        [Target::Os, Target::Client].into_iter().filter_map(|target| {
            let status = self.status(target)?;
            if !self.native.still_observed(target, status) {
                return None;
            }
            status.badge_deadline(target, now, observed_after)
        }).max()
    }

    fn suspend_managed(&mut self) {
        self.preview = None;
        self.resolution = None;
        self.os_check = OsCheckFeedback::Idle;
        self.os_check_exit = None;
        self.observe_cache_visit(None);
        self.managed.suspend_native(&mut self.native);
        self.sync_catalogs();
    }

    fn recheck_managed(&mut self, target: Target, now: Instant) {
        if !self.managed.can_recheck(&self.native, target) { return; }
        if self.resolution.as_ref().is_some_and(|notice| notice.target == target) {
            self.resolution = None;
        }
        self.managed.recheck_native(&mut self.native, target, now);
        self.sync_catalogs();
        self.poll(now);
    }

    fn preview(&mut self, target: Target, reviewed: &ManagedStatus, proposed: Operation, now: Instant) {
        if self.preview.is_some() || !self.status(target).is_some_and(|latest| {
            latest.can_revalidate_review(reviewed, target, &proposed, now)
        }) {
            return;
        }
        let Some(request) = self.next_request.checked_add(1) else { return };
        self.next_request = request;
        self.resolution = None;
        self.preview = Some(Preview { request, target, snapshot: reviewed.clone(), proposed, opened: now });
    }

    fn poll(&mut self, now: Instant) {
        if self.resolution.as_ref().is_some_and(|note| !fresh(now, note.at, NOTICE_MAX_AGE)) {
            self.resolution = None;
        }
        if self.preview.as_ref().is_some_and(|p| !p.still_valid(self.status(p.target), now))
            && let Some(preview) = self.preview.take()
        {
            self.resolution = Some(ResolutionNotice::from_preview(&preview, Resolution::Invalidated, now));
        }
    }

    fn observe_rows_visit(&mut self, visit: Option<CacheVisit>, frame: u64) {
        let changed_page = self.cache_visit.zip(visit)
            .is_some_and(|(previous, next)| previous.page != next.page);
        if changed_page || visit.is_none()
            || self.last_frame.is_some_and(|previous| frame.saturating_sub(previous) > 1)
        {
            // A different Settings visit can reach rows without a missing
            // frame. Retire managed tickets and dialog state before polling.
            self.suspend_managed();
        }
        self.last_frame = Some(frame);
        self.observe_cache_visit(visit);
    }

    fn observe_cache_visit(&mut self, visit: Option<CacheVisit>) {
        if self.cache_visit == visit { return; }
        self.cache_visit = visit;
        self.cache = None;
        self.cache_previous = None;
        self.cache_failure = None;
        if let Some(request) = &mut self.pending {
            request.visible = false;
        }
    }

    fn poll_cache(&mut self, now: Instant) {
        let Some(request) = &mut self.pending else { return };
        if request.visible && !fresh(now, request.started, TIMEOUT) {
            request.visible = false;
            self.cache_failure = Some((request.visit, request.id, CacheFailure::Timeout));
        }
        // A retired result still owns the physical reader. Only join after
        // exit; cancellation and page changes never block the UI.
        if request.reader.is_finished() {
            let request = self.pending.take().expect("finished cache reader");
            let result = request.reader.join().unwrap_or(Err(CheckFailure::Missing));
            if request.visible {
                let succeeded = result.is_ok();
                let previous = self.cache.replace((now, result));
                if succeeded {
                    self.cache_previous = None;
                } else if let Some((at, Ok(previous))) = previous {
                    self.cache_previous = Some((at, previous));
                }
                self.cache_failure = None;
            }
        }
    }

    fn cache_control(&self) -> CacheControl {
        let Some(visit) = self.cache_visit else { return CacheControl::Unavailable };
        match &self.pending {
            Some(request) if request.visible => CacheControl::Cancel { visit, id: request.id },
            Some(_) => CacheControl::Draining,
            None => CacheControl::Check { visit, seen: self.last_cache_request },
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn use_cache_control(
        &mut self, action: CacheControl, visit: CacheVisit, now: Instant,
        spawn: impl FnOnce() -> std::io::Result<std::thread::JoinHandle<CacheResult>>,
    ) {
        if self.cache_visit != Some(visit) || action != self.cache_control() { return; }
        match action {
            CacheControl::Cancel { visit: painted, .. } if painted == visit => {
                if let Some(request) = &mut self.pending {
                    request.visible = false;
                }
            }
            CacheControl::Check { visit: painted, seen } if painted == visit => {
                let Some(id) = seen.checked_add(1) else { return };
                self.last_cache_request = id;
                self.cache_failure = None;
                match spawn() {
                    Ok(reader) => self.pending = Some(CacheRequest { visit, id, started: now, visible: true, reader }),
                    Err(_) => self.cache_failure = Some((visit, id, CacheFailure::Refused)),
                }
            }
            _ => {}
        }
    }

    fn confirm(
        &mut self,
        request: u64,
        now: Instant,
        submit: impl FnOnce(&Preview) -> Resolution,
    ) {
        if self.preview.as_ref().is_none_or(|p| p.request != request) { return; }
        let Some(preview) = self.preview.take() else { return };
        // Consume first; only the review's same owner, revision and facts can
        // proceed. Only the provider's real readback could mark success.
        let kind = if preview.still_valid(self.status(preview.target), now) {
            submit(&preview)
        } else {
            Resolution::Invalidated
        };
        self.resolution = Some(ResolutionNotice::from_preview(&preview, kind, now));
    }

    fn cancel(&mut self, request: u64) -> bool {
        if self.preview.as_ref().is_some_and(|p| p.request == request) {
            self.preview = None;
            true
        } else {
            false
        }
    }
}

fn valid_version(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn read_cached_comparison() -> CacheResult {
    use crate::updater::UpdateCheckStatus;
    let path = steam_system_config_path("release_manifest.json").ok_or(CheckFailure::Missing)?;
    let contents = steam_read_small_regular(&path, 65_536).map_err(|error| {
        if matches!(error.kind(), std::io::ErrorKind::InvalidData | std::io::ErrorKind::InvalidInput) {
            CheckFailure::Invalid
        } else {
            CheckFailure::Missing
        }
    })?;
    match crate::updater::parse_and_compare_release_manifest(
        env!("CARGO_PKG_VERSION"), option_env!("GITHUB_SHA"), &contents,
    ) {
        UpdateCheckStatus::InvalidManifest => Err(CheckFailure::Invalid),
        UpdateCheckStatus::UpToDate => Ok(CachedComparison::NoNewer),
        UpdateCheckStatus::UpdateAvailable { latest_version, commit_short } if valid_version(&latest_version) => {
            // The comparator also flags different same-version commits. Neither
            // that nor a cached hash proves age ordering or release authenticity.
            let display = match commit_short {
                Some(sha) => format!("{latest_version} ({sha})"),
                None => latest_version,
            };
            Ok(CachedComparison::Candidate(display))
        }
        UpdateCheckStatus::UpdateAvailable { .. } => Err(CheckFailure::Invalid),
    }
}

type Shared = Arc<Mutex<UpdateState>>;

fn lock(state: &Shared) -> std::sync::MutexGuard<'_, UpdateState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn can_act(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    !f.app.demo && !f.app.exiting && !bp.in_game() && bp.settings.section == SYSTEM
        && ctx.viewport_id() == egui::ViewportId::ROOT
        && listed_dropdown_root(bp) && crate::bigpicture::handoff::focused(ctx)
}

fn can_own_os_check(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    can_act(bp, f, ctx) && !settings_dropdown_open(bp) && !bp.is_lock_screen_active()
        && !f.app.overlay.is_visible()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OsCheckAttempt {
    page_epoch: u64,
    wake_epoch: u64,
    issued: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OsCheckFeedback {
    #[default]
    Idle,
    Checking(OsCheckAttempt),
    Failed { attempt: OsCheckAttempt, reason: Lookup, failed_at: Instant, shown_at: Option<u64> },
}

impl OsCheckFeedback {
    fn attempt(self) -> Option<OsCheckAttempt> {
        match self {
            Self::Idle => None,
            Self::Checking(attempt) | Self::Failed { attempt, .. } => Some(attempt),
        }
    }

    fn observe(self, readout: UpdateReadout<'_>, status: Option<&ManagedStatus>, now: Instant) -> Self {
        let success = matches!(readout, UpdateReadout::Available(..) | UpdateReadout::NoUpdateReported);
        if let Self::Failed { failed_at, .. } = self {
            // A passive projection or a receipt from before/at the failure
            // cannot unmask the modal. The real readback reducer already
            // verifies the live peer, ticket, and revision independently.
            let newer = status.is_some_and(|status| status.belongs_to(Target::Os)
                && [status.current.seen, status.allowed.seen, status.candidate.seen]
                    .into_iter().all(|seen| failed_at < seen && seen <= now));
            return if success && newer { Self::Idle } else { self };
        }
        let Self::Checking(attempt) = self else { return self };
        let fresh_result = status.is_some_and(|status| {
            status.current.seen >= attempt.issued && status.candidate.seen >= attempt.issued
        });
        let reason = match readout {
            UpdateReadout::Available(..) | UpdateReadout::NoUpdateReported if fresh_result => {
                return Self::Idle;
            }
            UpdateReadout::Unavailable(reason)
                if !matches!(reason, Lookup::Paused | Lookup::Platform) => reason,
            _ if !fresh(now, attempt.issued, OS_CHECK_MAX_AGE) => Lookup::TimedOut,
            _ => return self,
        };
        Self::Failed { attempt, reason, failed_at: now, shown_at: None }
    }
}

fn info(label: &str, value: impl Into<String>) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

fn channel_label(channel: Channel) -> &'static str {
    channel.label(hardware_info::DisplayLocale::current())
}

fn lookup_note(lookup: Lookup) -> &'static str {
    client_lookup_note_for(i18n::language(), lookup)
}

fn client_lookup_note_for(lang: i18n::Lang, lookup: Lookup) -> &'static str {
    match lookup {
        Lookup::NoOsAdapter => os_lookup_note_for(lang, lookup),
        Lookup::ManualArchive => steam_system_text_for(lang,
            "Manual updates only", "Mises à jour manuelles uniquement",
            "Solo actualizaciones manuales", "Только ручные обновления",
            "仅支持手动更新",
        ),
        Lookup::MissingTrust => steam_system_text_for(lang,
            "Update source not verified", "Source de mise à jour non vérifiée",
            "Fuente de actualización no verificada", "Источник обновлений не подтверждён",
            "更新来源未核实",
        ),
        Lookup::ProviderGone => steam_system_text_for(lang,
            "Update service unavailable", "Service de mise à jour indisponible",
            "Servicio de actualización no disponible", "Служба обновлений недоступна",
            "更新服务不可用",
        ),
        Lookup::Platform | Lookup::Paused => i18n::tr_for_language(lang, "Unavailable"),
        Lookup::Checking => steam_system_text_for(lang,
            "Checking for updates…", "Recherche de mises à jour…",
            "Buscando actualizaciones…", "Проверка обновлений…",
            "正在检查更新…",
        ),
        Lookup::WaitingForReader => steam_system_text_for(lang,
            "Finishing previous check…", "Fin de la vérification précédente…",
            "Terminando comprobación anterior…", "Завершение предыдущей проверки…",
            "正在完成上次检查…",
        ),
        Lookup::Refused => steam_system_text_for(lang,
            "Update check unavailable", "Vérification indisponible",
            "Comprobación no disponible", "Проверка недоступна",
            "无法检查更新",
        ),
        Lookup::TimedOut => steam_system_text_for(lang,
            "Update check timed out", "Délai de vérification dépassé",
            "Tiempo de comprobación agotado", "Время проверки истекло",
            "检查更新超时",
        ),
        Lookup::Invalid => steam_system_text_for(lang,
            "Update status unverified", "État des mises à jour non vérifié",
            "Estado de actualización sin verificar", "Статус обновлений не подтверждён",
            "更新状态未核实",
        ),
        Lookup::Expired => steam_system_text_for(lang,
            "Update status expired", "État des mises à jour expiré",
            "Estado de actualización caducado", "Сведения об обновлениях устарели",
            "更新状态已过期",
        ),
        Lookup::Ready => "",
    }
}

// The official System primary face should describe what the person can
// actually learn, not the transport, key, provider implementation or IPC.
fn os_lookup_note(lookup: Lookup) -> &'static str {
    os_lookup_note_for(i18n::language(), lookup)
}
fn os_lookup_note_for(lang: i18n::Lang, lookup: Lookup) -> &'static str {
    match lookup {
        Lookup::NoOsAdapter | Lookup::ManualArchive => steam_system_text_for(lang,
            "System update checks are temporarily unavailable",
            "Vérification des mises à jour système temporairement indisponible",
            "No se pueden comprobar las actualizaciones del sistema ahora",
            "Проверка обновлений ОС временно недоступна",
            "暂时无法检查系统更新",
        ),
        Lookup::MissingTrust | Lookup::Invalid => steam_system_text_for(lang,
            "Could not verify system update status",
            "Impossible de vérifier l’état des mises à jour système",
            "No se pudo verificar el estado de las actualizaciones del sistema",
            "Не удалось подтвердить состояние обновлений ОС",
            "无法验证系统更新状态",
        ),
        Lookup::ProviderGone => steam_system_text_for(lang,
            "System update service unavailable",
            "Service de mise à jour du système indisponible",
            "Servicio de actualización del sistema no disponible",
            "Служба обновлений ОС недоступна",
            "系统更新服务不可用",
        ),
        Lookup::Checking => steam_system_text_for(lang,
            "Checking system update status…", "Vérification de l’état des mises à jour…",
            "Consultando el estado de las actualizaciones…", "Проверка состояния обновлений ОС…",
            "正在检查系统更新状态…",
        ),
        Lookup::Refused => steam_system_text_for(lang,
            "Could not check for system updates",
            "Impossible de rechercher les mises à jour système",
            "No se pudieron comprobar las actualizaciones del sistema",
            "Не удалось проверить обновления ОС", "无法检查系统更新",
        ),
        Lookup::TimedOut => steam_system_text_for(lang,
            "System update check timed out", "Délai de vérification des mises à jour dépassé",
            "Se agotó el tiempo para comprobar las actualizaciones", "Истекло время проверки обновлений",
            "系统更新检查超时",
        ),
        Lookup::Expired => steam_system_text_for(lang,
            "Update status expired. Check again.", "État des mises à jour expiré. Revérifiez.",
            "El estado de actualización caducó. Comprueba de nuevo.",
            "Сведения об обновлениях устарели. Проверьте снова.", "更新状态已过期，请重新检查。",
        ),
        Lookup::Platform | Lookup::Paused => i18n::tr_for_language(lang, "Unavailable"),
        Lookup::WaitingForReader => steam_system_text_for(lang,
            "Waiting for the previous status check to finish",
            "En attente de la fin de la vérification précédente",
            "Esperando a que termine la comprobación anterior",
            "Ожидание завершения предыдущей проверки",
            "正在等待上一次状态检查结束",
        ),
        Lookup::Ready => "",
    }
}

type UpdateWriter = fn(&Preview) -> Resolution;

fn updates_read_only() -> &'static str {
    updates_read_only_for(i18n::language())
}

fn updates_read_only_for(lang: i18n::Lang) -> &'static str {
    steam_system_text_for(lang,
        "Read-only here · changes are unavailable", "Lecture seule ici · modifications indisponibles",
        "Solo lectura aquí · no se pueden hacer cambios", "Только чтение · изменения недоступны",
        "此处仅供查看，无法修改",
    )
}

fn channel_row(
    shared: &Shared, target: Target, epoch: u64, status: Option<ManagedStatus>, lookup: Lookup, now: Instant,
    writer: Option<UpdateWriter>,
) -> Row {
    // The lane can retain a verified receipt during its periodic recheck.
    // It is not the current result of that check and supplies no menu entries.
    let status = status.filter(|s| lookup == Lookup::Ready && s.belongs_to(target));
    let current = status.as_ref().and_then(|s| s.current(now)).unwrap_or_default();
    let choices = status.as_ref().map(|s| s.allowed_choices(now)).unwrap_or_default();
    let selected = choices.iter().position(|value| *value == current);
    let locked = selected.is_none() || writer.is_none();
    let lookup = if lookup == Lookup::Ready && status.is_none() { Lookup::Invalid } else { lookup };
    let lookup_summary = if target == Target::Os { os_lookup_note(lookup) } else { lookup_note(lookup) };
    let note = match &status {
        _ if matches!(lookup, Lookup::Checking | Lookup::WaitingForReader) => lookup_summary,
        None => lookup_summary,
        Some(_) if writer.is_none() && current != Channel::Unknown => updates_read_only(),
        Some(_) if locked => steam_system_text(
            "Channel status or choices unavailable", "État ou choix du canal indisponibles",
            "Estado u opciones del canal no disponibles", "Канал или список недоступен",
            "当前通道或选项不可用",
        ),
        Some(_) => "",
    };
    let value = channel_label(current).to_owned();
    let step = if locked {
        // No empty modal and no synthetic options. The settings renderer's
        // shared disabled combobox presentation is a separate owner boundary.
        step_act(|_, _, _, _| {})
    } else {
        // The generic dropdown reuses a menu only for identical option keys.
        // Unchanged names/order are not proof of the same catalog or peer.
        let entries = choices.iter().map(|channel| (format!("{epoch}:{channel:?}"), channel_label(*channel).to_owned())).collect::<Vec<_>>();
        let state = shared.clone();
        keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
            if !can_act(bp, f, ctx) { return; }
            if let (ChoiceChange::Pick(i), Some(reviewed)) = (change, status)
                && let Some(channel) = choices.get(i).copied()
            {
                let mut model = lock(&state);
                let now = Instant::now();
                model.refresh_managed(now);
                if model.catalog_epoch(target) == epoch && model.lookup(target) == Lookup::Ready {
                    model.preview(target, &reviewed, Operation::Switch(channel), now);
                }
                ctx.request_repaint();
            }
        })
    };
    choice(target.key(), target.label(), note, value, locked, locked, step)
}

fn booted_os_image_channel_note() -> &'static str {
    booted_os_image_channel_note_for(i18n::language())
}

fn booted_os_image_channel_note_for(lang: i18n::Lang) -> &'static str {
    steam_system_text_for(lang,
        "Booted image · unverified",
        "Image en cours · non vérifié",
        "Imagen en uso · sin verificar",
        "Загруженный образ · не подтверждён",
        "当前启动镜像 · 未核实",
    )
}

fn os_channel_row(
    state: &Shared, epoch: u64, managed: Option<ManagedStatus>, lookup: Lookup,
    installed: Option<&InstalledOs>, now: Instant, writer: Option<UpdateWriter>,
) -> Row {
    if !matches!(lookup, Lookup::Checking | Lookup::WaitingForReader)
        && managed.as_ref().filter(|status| lookup == Lookup::Ready && status.belongs_to(Target::Os))
            .and_then(|status| status.current(now)).is_none()
        && let Some(image) = installed.and_then(|os| os.image.as_ref())
    {
        return choice(OS_ROW, Target::Os.label(), booted_os_image_channel_note(),
            image.tag.clone(), true, true, step_act(|_, _, _, _| {}));
    }
    channel_row(state, Target::Os, epoch, managed, lookup, now, writer)
}

fn native_cached_os_label() -> &'static str {
    steam_system_text(
        "Previously cached OS version", "Version du système précédemment mise en cache",
        "Versión del sistema previamente almacenada", "Ранее кэшированная версия ОС",
        "此前缓存的操作系统版本",
    )
}

fn native_cached_os_note() -> &'static str {
    steam_system_text(
        "Check time unknown", "Heure de vérification inconnue",
        "Hora de comprobación desconocida", "Время проверки неизвестно", "检查时间未知",
    )
}

fn booted_os_image_label() -> &'static str {
    steam_system_text(
        "Booted OS image", "Image système en cours", "Imagen del sistema en uso",
        "Загруженный образ ОС", "当前启动的系统镜像",
    )
}

fn steam_client_channel_row(chosen: Option<SteamClientChannel>) -> Row {
    // Selection only: no running version, eligible choices, update
    // availability, current build or authority to change the channel.
    let label = steam_system_text(
        "Steam client update channel", "Canal de mise à jour du client Steam",
        "Canal de actualización del cliente de Steam", "Канал обновлений клиента Steam",
        "Steam 客户端更新通道",
    );
    let (value, reason) = match chosen {
        Some(SteamClientChannel::Stable) => ("Steam Stable", steam_system_text(
            "Selected channel · read only", "Canal sélectionné · lecture seule",
            "Canal seleccionado · solo lectura", "Выбранный канал · только чтение",
            "已选择通道 · 只读",
        )),
        None => (t!("Unknown"), steam_system_text(
            "Steam channel not verified", "Canal Steam non vérifié",
            "Canal de Steam no verificado", "Канал Steam не подтверждён",
            "Steam 通道未核实",
        )),
    };
    choice("sys-steam-update-channel", label, reason, value.into(), true, true, step_act(|_, _, _, _| {}))
}

fn cache_value(state: &UpdateState, now: Instant) -> String {
    if matches!(state.cache_control(), CacheControl::Cancel { .. }) {
        return steam_system_text(
            "Checking the local cache…", "Vérification du cache local…", "Comprobando caché local…",
            "Проверка локального кэша…", "正在检查本地缓存…",
        ).into();
    }
    if let Some((visit, attempt, failure)) = state.cache_failure
        && Some(visit) == state.cache_visit && attempt == state.last_cache_request
    {
        let latest = match failure {
            CacheFailure::Timeout => cache_timeout_note(),
            CacheFailure::Refused => steam_system_text(
                "Could not start the cache check", "Impossible de lancer la vérification du cache",
                "No se pudo iniciar la comprobación de la caché", "Не удалось начать проверку кэша", "无法启动缓存检查",
            ),
        };
        let prior = match &state.cache {
            Some((at, Ok(previous))) => Some((*at, previous)),
            _ => state.cache_previous.as_ref().map(|(at, previous)| (*at, previous)),
        };
        return cache_value_with_previous(latest, prior, now);
    }
    let Some((at, result)) = &state.cache else {
        if state.pending.is_some() { return cache_draining_note().into(); }
        return t!("Unknown").into();
    };
    if !fresh(now, *at, CACHE_MAX_AGE) {
        return steam_system_text(
            "Cached check expired", "Vérification du cache expirée", "La consulta de caché ha caducado",
            "Результат проверки кэша устарел", "缓存检查结果已过期",
        ).into();
    }
    match result {
        Ok(comparison) => cache_comparison(comparison),
        Err(error) => cache_value_with_previous(
            cache_read_failure(*error),
            state.cache_previous.as_ref().map(|(at, previous)| (*at, previous)),
            now,
        ),
    }
}

fn cache_read_failure(error: CheckFailure) -> &'static str {
    match error {
        CheckFailure::Invalid => steam_system_text(
            "Invalid cached manifest", "Manifeste en cache non valide", "Manifiesto en caché no válido",
            "Некорректный манифест в кэше", "缓存清单无效",
        ),
        CheckFailure::Missing => t!("Unavailable"),
    }
}

fn cache_value_with_previous(latest: &str, prior: Option<(Instant, &CachedComparison)>, now: Instant) -> String {
    let Some((_, previous)) = prior.filter(|(at, _)| fresh(now, *at, CACHE_MAX_AGE)) else {
        return latest.into();
    };
    let old = steam_system_text(
        "Previous result (unverified)", "Résultat précédent (non vérifié)",
        "Resultado anterior (sin verificar)", "Предыдущий результат (не проверен)", "此前结果（未验证）",
    );
    format!("{latest}\n{old}: {}", cache_comparison(previous))
}

fn cache_expiry(state: &UpdateState, now: Instant) -> Option<Duration> {
    state.cache.iter().map(|(at, _)| *at)
        .chain(state.cache_previous.iter().map(|(at, _)| *at))
        .filter_map(|at| CACHE_MAX_AGE.checked_sub(now.checked_duration_since(at)?))
        .filter(|left| !left.is_zero())
        .min()
}

fn cache_comparison(result: &CachedComparison) -> String {
    match result {
        CachedComparison::NoNewer => steam_system_text(
            "No newer candidate found in cache; online status unknown",
            "Aucun candidat plus récent en cache ; état en ligne inconnu",
            "Sin candidato más reciente en caché; estado en línea desconocido",
            "Новый кандидат в кэше не найден; сетевой статус неизвестен",
            "缓存未发现较新候选；在线状态未知",
        ).into(),
        CachedComparison::Candidate(version) => format!("{}: {version}", steam_system_text(
            "Unverified cached candidate", "Candidat en cache non vérifié", "Candidato en caché no verificado",
            "Непроверенный кандидат из кэша", "未经验证的缓存候选",
        )),
    }
}

pub(in crate::bigpicture::settings) fn cache_status_label() -> &'static str {
    steam_system_text(
        "Aurora release metadata", "Métadonnées de version Aurora", "Metadatos de la versión de Aurora",
        "Метаданные выпуска Aurora", "Aurora 发布元数据",
    )
}

fn cache_status_row(value: String) -> Row { info(cache_status_label(), value) }

fn cache_timeout_note() -> &'static str {
    steam_system_text(
        "Cache check timed out", "Délai de vérification du cache dépassé", "La consulta de caché agotó el tiempo",
        "Истекло время проверки кэша", "缓存检查超时",
    )
}

fn cache_draining_note() -> &'static str {
    steam_system_text(
        "Waiting for the previous cache check to finish", "En attente de la vérification du cache précédente",
        "Esperando a que termine la comprobación de caché anterior",
        "Ожидание завершения предыдущей проверки кэша", "正在等待上一次缓存检查结束",
    )
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn cache_action(state: Shared, control: CacheControl, read: fn() -> CacheResult) -> Row {
    const CACHE_CHECK: &str = "sys-update-cache-check";
    let check = steam_system_text(
        "Check cached Aurora client release", "Vérifier la version Aurora en cache",
        "Comprobar versión de Aurora en caché", "Проверить кэш выпуска Aurora",
        "检查 Aurora 客户端缓存版本",
    );
    match control {
        CacheControl::Check { .. } | CacheControl::Cancel { .. } => {
            let label = if matches!(control, CacheControl::Cancel { .. }) { t!("Cancel") } else { check };
            action_row(CACHE_CHECK, icons::REFRESH, label, act(move |bp, f, ctx| {
                if !can_act(bp, f, ctx) { return; }
                let visit = CacheVisit { page: bp.page_focus_epoch, wake: current_wake_epoch() };
                lock(&state).use_cache_control(control, visit, Instant::now(), || {
                    let repaint = ctx.clone();
                    std::thread::Builder::new().name("aurora-release-cache-read".into()).spawn(move || {
                        let result = read();
                        repaint.request_repaint();
                        result
                    })
                });
                ctx.request_repaint();
            }))
        }
        CacheControl::Draining | CacheControl::Unavailable => {
            let reason = if control == CacheControl::Draining { cache_draining_note() } else { t!("Unavailable") };
            choice(CACHE_CHECK, check, reason, String::new(), true, true, step_act(|_, _, _, _| {}))
        }
    }
}

fn preview_rows(rows: &mut Vec<Row>, state: &Shared, preview: Preview, lookup: Lookup, writer: Option<UpdateWriter>) {
    let request = preview.request;
    let target = preview.target;
    let opener = match (target, &preview.proposed) {
        (Target::Os, Operation::Apply(_)) => OS_CHECK_ROW,
        (Target::Client, Operation::Apply(_)) => "sys-client-review-release",
        (target, Operation::Switch(_)) => target.key(),
    };
    if lookup == Lookup::Ready {
        let proposed = match preview.proposed {
            Operation::Switch(channel) => format!("{} → {}", channel_label(preview.snapshot.current.value.unwrap_or_default()), channel_label(channel)),
            Operation::Apply(version) => version,
        };
        rows.push(info(target.label(), proposed));
        if let Some(submit) = writer {
            let confirm = state.clone();
            rows.push(action_row("sys-update-preview-confirm", icons::REFRESH, t!("Confirm"),
                act(move |bp, f, ctx| {
                    if !can_act(bp, f, ctx) { return; }
                    let mut model = lock(&confirm);
                    let now = Instant::now();
                    model.refresh_managed(now);
                    if model.lookup(target) == Lookup::Ready {
                        model.confirm(request, now, submit);
                    }
                    ctx.request_repaint();
                })));
        }
    } else {
        // Keep an unchanged review internally across a recheck, but don't
        // display its old proposal or allow confirmation until it is current.
        rows.push(info(target.label(), if target == Target::Os {
            os_lookup_note(lookup)
        } else {
            lookup_note(lookup)
        }));
    }
    if writer.is_none() {
        let label = steam_system_text(
            "Read-only preview", "Aperçu en lecture seule", "Vista previa de solo lectura",
            "Предпросмотр · только чтение", "只读预览",
        );
        rows.push(info(label, updates_read_only()));
    }
    let cancel = state.clone();
    let label = if writer.is_some() { t!("Cancel") } else { t!("Close") };
    rows.push(action_row("sys-update-preview-cancel", icons::REFRESH, label,
        act(move |bp, f, ctx| {
            if !can_act(bp, f, ctx) { return; }
            if lock(&cancel).cancel(request) {
                // Close consumes the input edge; restoring an anchor (or the normal
                // nearest-row fallback) must not activate any action at that position.
                bp.focus.take_press();
                let id = Id::unique(("bp-set-row", SYSTEM, opener));
                bp.focus.redirect_direction(id);
                bp.preferred = Some(id);
                bp.settings.last_focus = Some(id);
                bp.settings.pending_step = None;
                ctx.request_repaint();
            }
        })));
}

/// Preserve the actual source-bound rows, but present the official System
/// groups separately from Aurora maintenance. No row action is executed here.
#[derive(Default)]
pub(super) struct UpdateRows {
    pub(super) updates: Vec<Row>,
    pub(super) beta: Vec<Row>,
    pub(super) maintenance: Vec<Row>,
    pub(super) installed_os_version: Option<String>,
}

struct RowProjection {
    installed_os: Option<InstalledOs>,
    steam_channel: Option<SteamClientChannel>,
    os: Option<ManagedStatus>,
    client: Option<ManagedStatus>,
    os_epoch: u64,
    client_epoch: u64,
    os_lookup: Lookup,
    client_lookup: Lookup,
    retry_os: bool,
    retry_client: bool,
    cache: String,
    cache_control: CacheControl,
    preview: Option<Preview>,
    resolution: Option<ResolutionNotice>,
}

pub(super) fn rows(ctx: &egui::Context, page_epoch: u64) -> UpdateRows {
    let state = ctx.data_mut(|data| {
        let key = Id::new(STATE_KEY);
        data.get_temp::<Shared>(key).unwrap_or_else(|| {
            let state = Shared::default();
            data.insert_temp(key, state.clone());
            state
        })
    });
    let readback = Arc::downgrade(&state);
    crate::bigpicture::menu::install_settings_update_readback(ctx, move |now| {
        let shared = readback.upgrade()?;
        let state = shared.try_lock().ok()?;
        state.cached_badge_deadline(now, current_wake_epoch())
    });
    let now = Instant::now();
    let (installed_os, steam_channel, os, client, os_epoch, client_epoch, mut os_lookup, client_lookup,
        retry_os, retry_client, managed_wake, cache, cache_control, cache_reader_busy, preview, resolution) = {
        let mut value = lock(&state);
        let frame = ctx.cumulative_frame_nr();
        let focused = ctx.viewport_id() == egui::ViewportId::ROOT
            && crate::bigpicture::handoff::focused(ctx);
        let visit = focused.then(|| CacheVisit { page: page_epoch, wake: current_wake_epoch() });
        value.observe_rows_visit(visit, frame);
        value.poll_cache(now);
        if focused { value.refresh_managed(now); }
        (
            value.native.installed_os(now).cloned(),
            value.native.steam_client_channel(now),
            value.status(Target::Os).cloned(),
            value.status(Target::Client).cloned(),
            value.catalog_epoch(Target::Os),
            value.catalog_epoch(Target::Client),
            value.lookup(Target::Os),
            value.lookup(Target::Client),
            value.managed.can_recheck(&value.native, Target::Os),
            value.managed.can_recheck(&value.native, Target::Client),
            if focused { value.next_managed_wake(now) } else { None },
            cache_value(&value, now),
            value.cache_control(),
            value.pending.is_some(),
            value.preview.clone(),
            value.resolution.clone(),
        )
    };
    if let Some(wake) = managed_wake { ctx.request_repaint_after(wake); }
    // Keep the initiating field inert even if the only visible receipt is
    // still from before this manual check.
    match lock(&state).os_check {
        OsCheckFeedback::Checking(_) if !matches!(os_lookup, Lookup::Checking | Lookup::WaitingForReader) => {
            os_lookup = Lookup::Checking;
        }
        OsCheckFeedback::Failed { shown_at: None, .. } => ctx.request_repaint(),
        _ => {}
    }
    if let Some(note) = &resolution
        && let Some(left) = NOTICE_MAX_AGE.checked_sub(now.saturating_duration_since(note.at))
    {
        ctx.request_repaint_after(left);
    }
    if cache_reader_busy || preview.is_some() {
        ctx.request_repaint_after(Duration::from_millis(200));
    }
    {
        let expiry = cache_expiry(&lock(&state), now);
        if let Some(left) = expiry.into_iter()
            .chain([os.as_ref(), client.as_ref()].into_iter().flatten().filter_map(|s| s.next_expiry(now)))
            .min()
        {
            ctx.request_repaint_after(left);
        }
    }
    project_rows(&state, now, RowProjection {
        installed_os, steam_channel, os, client, os_epoch, client_epoch, os_lookup, client_lookup, retry_os, retry_client,
        cache, cache_control, preview, resolution,
    })
}

// This is the primary Software Updates field in the official Updates group.
// Button labels are its right-side action text; an Info variant is genuinely
// noninteractive while the read is pending or temporarily unavailable.
pub(in crate::bigpicture::settings) const OS_CHECK_ROW: &str = "sys-os-update-read-retry";
pub(in crate::bigpicture::settings) const OS_REVIEW_ROW: &str = "sys-os-review-release";

// The production System renderer deliberately uses this single physical
// focus ID for the changing Software Updates face (Check, disabled, Review).
fn os_check_row_id() -> Id { Id::unique(("bp-set-row", SYSTEM, OS_CHECK_ROW)) }
fn os_check_dismiss_id() -> Id { Id::unique("sys-os-check-failure-dismiss") }
fn os_check_back_id() -> Id { Id::unique("sys-os-check-failure-back") }
fn os_check_failure_dialog_id(viewport: egui::ViewportId) -> Id {
    Id::unique(("sys-os-check-failure", viewport))
}

pub(in crate::bigpicture::settings) fn consume_os_check_back(bp: &mut BigPicture) -> bool {
    if bp.settings.section != SYSTEM || !listed_dropdown_root(bp)
        || !matches!(bp.settings.last_focus, Some(id) if id == os_check_dismiss_id() || id == os_check_back_id())
    {
        return false;
    }
    bp.settings.last_focus = Some(os_check_back_id());
    true
}

pub(in crate::bigpicture::settings) fn show_os_check_failure(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
) -> bool {
    show_os_check_failure_with(bp, ui, f, Instant::now(), UpdateState::refresh_managed)
}

fn finish_os_check_failure(
    bp: &mut BigPicture, ctx: &egui::Context, state: &mut UpdateState,
    visit: CacheVisit, frame: u64,
) {
    state.os_check = OsCheckFeedback::Idle;
    state.os_check_exit = Some((visit, frame));
    // Do not hand the dismiss/recovery frame's A or Enter to the newly
    // visible Review action. B has already been offered to the modal owner.
    bp.focus.take_press();
    let opener = os_check_row_id();
    bp.focus.redirect_direction(opener);
    bp.preferred = Some(opener);
    bp.settings.last_focus = Some(opener);
    bp.settings.pending_step = None;
    ctx.request_repaint();
}

fn show_os_check_failure_with(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, now: Instant,
    refresh: impl FnOnce(&mut UpdateState, Instant),
) -> bool {
    let ctx = ui.ctx();
    let Some(shared) = ctx.data(|d| d.get_temp::<Shared>(Id::new(STATE_KEY))) else {
        return false;
    };
    let frame = ctx.cumulative_frame_nr();
    let visit = CacheVisit { page: bp.page_focus_epoch, wake: current_wake_epoch() };
    let owns = can_own_os_check(bp, f, ctx);
    let mut state = lock(&shared);
    if owns && state.os_check_exit == Some((visit, frame)) {
        bp.focus.take_press();
        return true;
    }
    state.os_check_exit = None;
    let Some(attempt) = state.os_check.attempt() else { return false };
    if !owns || attempt.page_epoch != visit.page || attempt.wake_epoch != visit.wake
        || state.last_frame.is_none_or(|last| frame.saturating_sub(last) > 2)
    {
        let shown = matches!(state.os_check, OsCheckFeedback::Failed { shown_at: Some(_), .. });
        state.os_check = OsCheckFeedback::Idle;
        if matches!(bp.settings.last_focus, Some(id) if id == os_check_dismiss_id() || id == os_check_back_id()) {
            bp.settings.last_focus = None;
        }
        if matches!(bp.preferred, Some(id) if id == os_check_dismiss_id() || id == os_check_back_id()) {
            bp.preferred = None;
        }
        if owns && shown {
            // Scope retirement is not a recovery. Suppress this frame without
            // restoring the retired visit's opener or scheduling another read.
            state.os_check_exit = Some((visit, frame));
            bp.focus.take_press();
            bp.settings.pending_step = None;
            ctx.request_repaint();
            return true;
        }
        return false;
    }
    let OsCheckFeedback::Failed { reason, failed_at, shown_at, .. } = state.os_check else { return false };
    if !ctx.will_discard() {
        state.last_frame = Some(frame);
        // The parent skips System rows while the modal owns input. Drive the
        // same bounded, read-only provider/reducer here; never activate or
        // run a row action to resolve a failure.
        refresh(&mut state, now);
        if let Some(wake) = state.next_managed_wake(now) {
            ctx.request_repaint_after(wake);
        }
        if state.os_check == OsCheckFeedback::Idle {
            if current_wake_epoch() == visit.wake {
                finish_os_check_failure(bp, ctx, &mut state, visit, frame);
            } else {
                // A concurrent wake can invalidate the old modal, but
                // doesn't prove a recovery or carry its opener forward.
                state.os_check_exit = Some((CacheVisit { wake: current_wake_epoch(), ..visit }, frame));
                bp.focus.take_press();
                bp.preferred = None;
                bp.settings.last_focus = None;
                bp.settings.pending_step = None;
                ctx.request_repaint();
            }
            return true;
        }
    }
    drop(state);

    let close = os_check_dismiss_id();
    let armed = shown_at.is_some_and(|first| frame > first) && !ctx.will_discard();
    let back = bp.settings.last_focus == Some(os_check_back_id());
    bp.focus.current = Some(close);
    bp.preferred = Some(close);
    let scale = f.s.max(0.5);
    let text_scale = bt_pair_text_scale(bp, ctx);
    let width = (480.0 * scale).min(ctx.content_rect().width() * 0.8).max(1.0);
    let title = steam_system_text(
        "System update check failed", "Échec de la recherche de mises à jour", "Falló la búsqueda de actualizaciones",
        "Не удалось проверить обновления ОС", "检查系统更新失败",
    );
    let dialog = egui::Modal::new(os_check_failure_dialog_id(ctx.viewport_id()))
        .backdrop_color(Color32::from_black_alpha(180))
        .frame(egui::Frame::new().fill(steam_skin_settings::COLOR_CONTENT_BG)
            .corner_radius(CornerRadius::same(2)).inner_margin(egui::Margin::same(18)))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(egui::RichText::new(title).size(22.0 * scale * text_scale).strong()).wrap());
            ui.add(egui::Label::new(egui::RichText::new(os_lookup_note(reason)).size(16.0 * scale * text_scale)).wrap());
            ui.add_space(8.0 * scale);
            let (rect, _) = ui.allocate_exact_size(vec2(width, (40.0 * scale * text_scale).max(40.0)), egui::Sense::hover());
            let hit = bp.focus.item(ui, close, rect, ui.clip_rect(), Place::Bar);
            let label = ui.painter().layout_no_wrap(t!("OK").to_owned(), w::font(17.0 * scale * text_scale), f.t.on_accent);
            bt_pair_paint_button(ui.painter(), f, rect, label, hit.focused, f.t.text);
            if let Some(response) = &hit.response {
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("OK")));
            }
            hit.activated
        });
    let mut state = lock(&shared);
    if !ctx.will_discard() {
        if armed && (back || bt_pair_escape(ui) || dialog.inner) {
            finish_os_check_failure(bp, ctx, &mut state, visit, frame);
        } else {
            if shown_at.is_none() {
                state.os_check = OsCheckFeedback::Failed { attempt, reason, failed_at, shown_at: Some(frame) };
                ctx.request_repaint();
            }
            if !back { bp.settings.last_focus = Some(close); }
        }
    }
    true // The read-only dialog owns this pass; never dispatch a body row under it.
}

fn verified_candidate_label() -> &'static str {
    steam_system_text(
        "Verified candidate", "Candidat vérifié", "Candidato verificado",
        "Проверенный кандидат", "已验证候选版本",
    )
}

fn os_available_update_label() -> &'static str {
    os_available_update_label_for(i18n::language())
}
fn os_available_update_label_for(lang: i18n::Lang) -> &'static str {
    steam_system_text_for(lang,
        "Update available:", "Mise à jour disponible :", "Actualización disponible:",
        "Доступно обновление:", "有可用更新：",
    )
}

fn no_verified_candidate() -> &'static str {
    no_verified_candidate_for(i18n::language())
}
fn no_verified_candidate_for(lang: i18n::Lang) -> &'static str {
    // A live, verified source reported no candidate. This is NOT evidence
    // that an online check just happened or that the installed version is
    // the latest public release.
    steam_system_text_for(lang,
        "No update reported", "Aucune mise à jour signalée",
        "No se notificaron actualizaciones", "Доступные обновления не указаны",
        "当前未报告可用更新",
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateReadout<'a> {
    Checking(Lookup),
    Available(&'a ManagedStatus, &'a str),
    NoUpdateReported,
    Unavailable(Lookup),
}

fn os_update_readout(status: Option<&ManagedStatus>, lookup: Lookup, now: Instant) -> UpdateReadout<'_> {
    managed_update_readout(Target::Os, status, lookup, now)
}

fn managed_update_readout(
    target: Target, status: Option<&ManagedStatus>, lookup: Lookup, now: Instant,
) -> UpdateReadout<'_> {
    use UpdateReadout::*;
    if matches!(lookup, Lookup::Checking | Lookup::WaitingForReader) {
        return Checking(lookup);
    }
    if lookup != Lookup::Ready { return Unavailable(lookup); }
    let Some(status) = status.filter(|status| status.belongs_to(target)) else {
        return Unavailable(Lookup::Invalid);
    };
    if status.current.seen > now || status.candidate.seen > now {
        return Unavailable(Lookup::Invalid);
    }
    if !status.live(now) || status.current.read(now).is_none() || status.candidate.read(now).is_none() {
        return Unavailable(Lookup::Expired);
    }
    if status.current(now).is_none() { return Unavailable(Lookup::Invalid); }
    match status.candidate.read(now) {
        Some(Some(version)) if valid_version(version) => Available(status, version),
        Some(None) => NoUpdateReported,
        _ => Unavailable(Lookup::Invalid),
    }
}

fn software_update_status_label() -> &'static str {
    steam_system_text(
        "Software update status", "État des mises à jour", "Estado de actualización",
        "Состояние обновления", "软件更新状态",
    )
}

fn managed_recheck_row(state: &Shared, target: Target, epoch: u64, lookup: Lookup,
    key: &str, label: &str) -> Row
{
    let state = state.clone();
    action_row(key, icons::REFRESH, label, act(move |bp, f, ctx| {
        if !can_act(bp, f, ctx) { return; }
        let mut model = lock(&state);
        let now = Instant::now();
        model.refresh_managed(now);
        if model.catalog_epoch(target) == epoch && model.lookup(target) == lookup
            && model.managed.can_recheck(&model.native, target)
        {
            if target == Target::Os {
                if !can_own_os_check(bp, f, ctx) || model.os_check != OsCheckFeedback::Idle {
                    return;
                }
                model.os_check = OsCheckFeedback::Checking(OsCheckAttempt {
                    page_epoch: bp.page_focus_epoch, wake_epoch: current_wake_epoch(), issued: now,
                });
                bp.focus.redirect_direction(os_check_row_id());
            }
            model.recheck_managed(target, now);
        }
        ctx.request_repaint();
    }))
}

fn os_update_rows(state: &Shared, now: Instant, status: Option<&ManagedStatus>,
    epoch: u64, lookup: Lookup, retry: bool) -> Vec<Row>
{
    let readout = os_update_readout(status, lookup, now);
    if let UpdateReadout::Available(reviewed, version) = readout {
        let preview = state.clone();
        let snapshot = (*reviewed).clone();
        let proposed = version.to_owned();
        return vec![
            action_row(OS_REVIEW_ROW, icons::REFRESH, t!("Preview|update channel"),
                act(move |bp, f, ctx| {
                    if !can_act(bp, f, ctx) { return; }
                    let mut model = lock(&preview);
                    let now = Instant::now();
                    model.refresh_managed(now);
                    if model.catalog_epoch(Target::Os) == epoch && model.lookup(Target::Os) == Lookup::Ready {
                        model.preview(Target::Os, &snapshot, Operation::Apply(proposed), now);
                    }
                    ctx.request_repaint();
                })),
            info(os_available_update_label(), version),
        ];
    }
    let primary = if matches!(readout, UpdateReadout::Checking(_)) {
        info(t!("Software Updates"), t!("Checking"))
    } else if retry {
        // Preserve the official check control where a matching read is
        // possible, including discovery after the OS source was absent.
        // It re-reads only the configured source; it never starts a service,
        // claims an online check or falls through to the Aurora cache.
        let action = if matches!(readout, UpdateReadout::NoUpdateReported
            | UpdateReadout::Unavailable(Lookup::NoOsAdapter)) {
            t!("Check for updates")
        } else { t!("Retry") };
        managed_recheck_row(state, Target::Os, epoch, lookup, OS_CHECK_ROW, action)
    } else {
        // Existing renderer recognizes this as the disabled native face.
        // The reason row explicitly explains why no action can be used.
        info(t!("Software Updates"), t!("Check for updates"))
    };
    let reason = match readout {
        UpdateReadout::Checking(phase) | UpdateReadout::Unavailable(phase) => os_lookup_note(phase),
        UpdateReadout::NoUpdateReported => no_verified_candidate(),
        UpdateReadout::Available(..) => unreachable!("candidate covered above"),
    };
    vec![primary, info(software_update_status_label(), reason)]
}

fn project_rows(state: &Shared, now: Instant, projection: RowProjection) -> UpdateRows {
    // There is no native writer. Keep genuine source facts and previews
    // without offering a switch or apply action that cannot be submitted.
    project_rows_with_writer(state, now, projection, None)
}

fn project_rows_with_writer(
    state: &Shared, now: Instant, projection: RowProjection, writer: Option<UpdateWriter>,
) -> UpdateRows {
    let RowProjection {
        installed_os, steam_channel, os, client, os_epoch, client_epoch, os_lookup, client_lookup, retry_os, retry_client,
        cache, cache_control, preview, resolution,
    } = projection;
    let mut out = UpdateRows {
        updates: os_update_rows(state, now, os.as_ref(), os_epoch, os_lookup, retry_os),
        beta: vec![
            os_channel_row(state, os_epoch, os.clone(), os_lookup, installed_os.as_ref(), now, writer),
            steam_client_channel_row(steam_channel),
        ],
        maintenance: vec![channel_row(state, Target::Client, client_epoch, client.clone(), client_lookup, now, writer)],
        // A passive booted version is a device detail, never channel or update
        // proof. Do not reserve a primary row when it is absent or expired.
        installed_os_version: installed_os.as_ref().map(|installed| installed.version.clone()),
    };
    if writer.is_none() {
        for (target, lookup, snapshot, group) in [
            (Target::Os, os_lookup, os.as_ref(), &mut out.beta),
            (Target::Client, client_lookup, client.as_ref(), &mut out.maintenance),
        ] {
            if let Some(status) = snapshot.filter(|status| lookup == Lookup::Ready && status.belongs_to(target))
                && let Some(current) = status.current(now)
            {
                let choices = status.allowed_choices(now);
                if choices.len() > 1 && choices.contains(&current) {
                    let label = steam_system_text(
                        "Reported channels", "Canaux signalés", "Canales notificados",
                        "Каналы по данным службы", "来源报告的通道",
                    );
                    group.push(info(label, choices.into_iter().map(channel_label).collect::<Vec<_>>().join(" · ")));
                }
            }
        }
    }
    if let Some(hint) = installed_os.as_ref().and_then(|installed| installed.cached_hint.as_ref()) {
        out.updates.push(info(native_cached_os_label(),
            format!("{} · {}", hint.version, native_cached_os_note())));
    }
    if let Some(image) = installed_os.and_then(|installed| installed.image) {
        out.maintenance.push(info(booted_os_image_label(), image.reference));
    }
    // Aurora's own read/update controls belong only to its separate
    // maintenance group. The OS control is already in the primary row above.
    if retry_client {
        let action = if client_lookup == Lookup::Ready {
            steam_system_text(
                "Recheck status", "Revérifier l’état", "Volver a comprobar el estado",
                "Проверить состояние снова", "重新检查状态",
            )
        } else { t!("Retry") };
        let label = format!("{} · {action}", Target::Client.label());
        out.maintenance.push(managed_recheck_row(state, Target::Client, client_epoch,
            client_lookup, "sys-client-update-read-retry", &label));
    }
    for (target, lookup, snapshot) in [
        (Target::Os, os_lookup, os.as_ref()), (Target::Client, client_lookup, client.as_ref()),
    ] {
        if let Some(status) = snapshot.filter(|value|
            lookup == Lookup::Ready && value.belongs_to(target) && value.current(now).is_some())
        {
            if let Some(deployment) = &status.deployment {
                let label = steam_system_text(
                    "Reported deployment", "Déploiement signalé", "Implementación notificada",
                    "Развёртывание по данным службы", "受管来源报告的部署",
                );
                out.maintenance.push(info(&format!("{} · {label}", target.label()), deployment));
            }
            if let Some(source) = &status.source {
                out.maintenance.push(info(&format!("{} · {}", target.label(), t!("Build source")), source));
            }
        }
    }
    // The OS candidate has its own primary group. The client has the same
    // evidence partition, but never borrows an OS or unverified cache result.
    let target = Target::Client;
    let client_status_label = format!("{} · {}", target.label(), software_update_status_label());
    match managed_update_readout(target, client.as_ref(), client_lookup, now) {
        UpdateReadout::Available(reviewed, version) => {
            let reviewed = (*reviewed).clone();
            let version = version.to_owned();
            out.maintenance.push(info(&format!("{} · {}", target.label(), verified_candidate_label()), version.clone()));
            let preview = state.clone();
            let label = format!("{} · {}", target.label(), t!("Preview|update channel"));
            out.maintenance.push(action_row("sys-client-review-release", icons::REFRESH, &label,
                act(move |bp, f, ctx| {
                    if !can_act(bp, f, ctx) { return; }
                    let mut model = lock(&preview);
                    let now = Instant::now();
                    model.refresh_managed(now);
                    if model.catalog_epoch(target) == client_epoch && model.lookup(target) == Lookup::Ready {
                        model.preview(target, &reviewed, Operation::Apply(version), now);
                    }
                    ctx.request_repaint();
                })));
        }
        UpdateReadout::NoUpdateReported => out.maintenance.push(info(&client_status_label, no_verified_candidate())),
        UpdateReadout::Checking(phase) | UpdateReadout::Unavailable(phase) => {
            out.maintenance.push(info(&client_status_label, lookup_note(phase)));
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    out.maintenance.push(cache_action(state.clone(), cache_control, read_cached_comparison));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = cache_control;
    out.maintenance.push(cache_status_row(cache));
    if let Some(preview) = preview {
        let group = match (preview.target, &preview.proposed) {
            (Target::Os, Operation::Apply(_)) => &mut out.updates,
            (Target::Os, Operation::Switch(_)) => &mut out.beta,
            (Target::Client, _) => &mut out.maintenance,
        };
        let lookup = match preview.target {
            Target::Os => os_lookup,
            Target::Client => client_lookup,
        };
        preview_rows(group, state, preview, lookup, writer);
    }
    if let Some(note) = resolution.filter(|note| matches!(note.kind, Resolution::Invalidated | Resolution::Refused)) {
        let status = if note.switching_channel {
            steam_system_text(
                "Channel not changed", "Canal inchangé", "No se cambió el canal",
                "Канал не изменён", "未切换通道",
            )
        } else {
            steam_system_text(
                "Update not applied", "Mise à jour non appliquée", "Actualización no aplicada",
                "Обновление не применено", "未应用更新",
            )
        };
        let group = match (note.target, note.switching_channel) {
            (Target::Os, false) => &mut out.updates,
            (Target::Os, true) => &mut out.beta,
            (Target::Client, _) => &mut out.maintenance,
        };
        group.push(info(&format!("{} · {}", note.target.label(), channel_label(note.channel)), status));
    }
    out
}

/// Pure unavailable fixture shared with the System order regression. No
/// provider refresh, config read, cache check, or action invocation.
#[cfg(test)]
pub(super) fn unavailable_fixture_rows() -> UpdateRows {
    project_rows(&Shared::default(), Instant::now(), RowProjection {
        installed_os: None, steam_channel: None, os: None, client: None, os_epoch: 1, client_epoch: 2,
        os_lookup: Lookup::NoOsAdapter, client_lookup: Lookup::ManualArchive,
        retry_os: true, retry_client: true, cache: t!("Unknown").into(),
        cache_control: CacheControl::Unavailable, preview: None, resolution: None,
    })
}

#[cfg(test)]
pub(in crate::bigpicture::settings) use tests::os_review_render_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_writer(_: &Preview) -> Resolution { Resolution::ReadBack }

    #[test]
    fn w47_badge_requires_matching_live_managed_candidate_and_fresh_post_wake_receipt() {
        let earlier = Instant::now();
        let now = earlier + Duration::from_secs(12);
        let mut observed = status(Target::Os, now);
        assert_eq!(observed.badge_deadline(Target::Os, now, None), Some(observed.expires));
        assert_eq!(observed.badge_deadline(Target::Client, now, None), None);
        assert_eq!(observed.badge_deadline(Target::Os, now, Some(now)), None);
        assert_eq!(observed.badge_deadline(Target::Os, observed.expires, None), None);

        observed.candidate.seen = earlier;
        assert_eq!(observed.badge_deadline(Target::Os, now, None), Some(earlier + CACHE_MAX_AGE));
        assert_eq!(observed.badge_deadline(Target::Os, now, Some(earlier)), None);
        observed.candidate.value = None;
        assert_eq!(observed.badge_deadline(Target::Os, now, None), None);
        observed.candidate.value = Some("0.8.1-rc1".into());
        observed.current.value = Some(Channel::Unknown);
        assert_eq!(observed.badge_deadline(Target::Os, now, None), None);
    }

    // Produces production primary/preview rows on synthetic, in-memory readbacks.
    // The render test may dispatch Close only; it never invokes a provider.
    pub(in crate::bigpicture::settings) fn os_review_render_fixture() -> impl Fn(bool, bool, Option<bool>) -> Vec<Row> {
        let shared = Shared::default();
        let now = Instant::now();
        let receipt = status(Target::Os, now);
        move |seed_preview, checking, cache_refused: Option<bool>| {
            let lookup = if checking { Lookup::Checking } else { Lookup::Ready };
            if seed_preview {
                lock(&shared).preview = Some(Preview { request: 18, target: Target::Os, snapshot: receipt.clone(),
                    proposed: Operation::Apply("0.8.1-rc1".into()), opened: now });
            }
            let mut rows = os_update_rows(&shared, now, Some(&receipt), 1, lookup, true);
            // Preserve the real action key, type and face, but trap any unexpected
            // primary activation before it could even attempt provider discovery.
            for row in &mut rows {
                if let Row::Button { act: action, .. } = row {
                    *action = act(|_, _, _| panic!("closing a preview must not dispatch an OS check or review"));
                }
            }
            let preview = lock(&shared).preview.clone();
            if let Some(preview) = preview { preview_rows(&mut rows, &shared, preview, lookup, None); }
            if let Some(refused) = cache_refused {
                let visit = CacheVisit { page: 1, wake: 1 };
                let mut model = UpdateState::default();
                model.observe_cache_visit(Some(visit));
                model.cache = Some((now, Ok(CachedComparison::Candidate("fixture-prior-1".into()))));
                model.last_cache_request = 2;
                model.cache_failure = Some((visit, 2, if refused { CacheFailure::Refused } else { CacheFailure::Timeout }));
                rows.push(cache_status_row(cache_value(&model, now)));
            }
            rows
        }
    }

    fn status(target: Target, now: Instant) -> ManagedStatus {
        ManagedStatus {
            origin: target.origin(), peer: managed::fake_peer(target, 1), revision: 1,
            expires: now + CACHE_MAX_AGE,
            current: Observation { seen: now, value: Some(Channel::Beta) },
            allowed: Observation { seen: now, value: vec![Channel::Beta, Channel::Preview, Channel::Preview, Channel::Unknown] },
            candidate: Observation { seen: now, value: Some("0.8.1-rc1".into()) },
            deployment: None,
            source: None,
        }
    }

    #[test]
    fn w50_system_verified_row_groups_keep_target_scope_and_preview_keys() {
        fn keys(rows: &[Row]) -> Vec<&str> {
            rows.iter().filter_map(|row| match row {
                Row::Choice { key, .. } | Row::Button { key, .. } => Some(key.as_str()),
                _ => None,
            }).collect()
        }

        let now = Instant::now();
        let state = Shared::default();
        let os = status(Target::Os, now);
        let client = status(Target::Client, now);
        for (target, operation, expected_group) in [
            (Target::Os, Operation::Apply("0.8.1-rc1".into()), 0),
            (Target::Os, Operation::Switch(Channel::Preview), 1),
            (Target::Client, Operation::Apply("0.8.1-rc1".into()), 2),
        ] {
            let reviewed = if target == Target::Os { os.clone() } else { client.clone() };
            let groups = project_rows_with_writer(&state, now, RowProjection {
                installed_os: None, steam_channel: None,
                os: Some(os.clone()), client: Some(client.clone()), os_epoch: 7, client_epoch: 9,
                os_lookup: Lookup::Ready, client_lookup: Lookup::Ready,
                retry_os: true, retry_client: true, cache: t!("Unknown").into(),
                cache_control: CacheControl::Unavailable,
                preview: Some(Preview { request: 12, target, snapshot: reviewed, proposed: operation, opened: now }),
                resolution: None,
            }, Some(fixture_writer));
            let grouped = [&groups.updates, &groups.beta, &groups.maintenance].map(|rows| keys(rows));
            assert!(grouped[0].contains(&"sys-os-review-release"));
            assert!(!grouped[2].contains(&"sys-os-review-release"));
            assert!(grouped[2].contains(&"sys-client-review-release"));
            assert_eq!(&grouped[1][..2], &[OS_ROW, "sys-steam-update-channel"]);
            for key in ["sys-update-preview-confirm", "sys-update-preview-cancel"] {
                assert_eq!(grouped.iter().flatten().filter(|seen| **seen == key).count(), 1);
                assert!(grouped[expected_group].contains(&key));
            }
            assert_eq!(grouped[0][0], OS_REVIEW_ROW);
            assert!(!grouped.iter().flatten().any(|key| *key == OS_CHECK_ROW));
            assert!(grouped[2].contains(&"sys-client-update-read-retry"));
            let all: Vec<_> = grouped.iter().flatten().copied().collect();
            assert_eq!(all.iter().collect::<std::collections::BTreeSet<_>>().len(), all.len());
            let Row::Choice { key, step, .. } = &groups.beta[0] else { panic!("OS selector") };
            assert_eq!(key, OS_ROW);
            let menu = step.menu.as_ref().expect("verified OS options");
            assert!(menu.entries.iter().all(|(id,_)| id.starts_with("7:")));
            let Row::Choice { key, step, .. } = &groups.maintenance[0] else { panic!("Aurora selector") };
            assert_eq!(key, CLIENT_ROW);
            let menu = step.menu.as_ref().expect("verified Aurora options");
            assert!(menu.entries.iter().all(|(id,_)| id.starts_with("9:")));
        }

        let unavailable = unavailable_fixture_rows();
        assert!(!keys(&unavailable.updates).contains(&OS_REVIEW_ROW));
        assert_eq!(keys(&unavailable.updates), [OS_CHECK_ROW]);
        assert!(!keys(&unavailable.maintenance).contains(&OS_CHECK_ROW));
        assert!(!keys(&unavailable.maintenance).contains(&"sys-client-review-release"));
    }

    #[test]
    fn w50_os_primary_rechecks_or_reviews_only_the_current_readback() {
        let now = Instant::now();
        let shared = Shared::default();
        let candidate = status(Target::Os, now);
        let button = |row: &Row, wanted_key: &str, wanted_label: &str| {
            assert!(matches!(row, Row::Button { key, label, act: Act::Effect(_), .. }
                if key == wanted_key && label == wanted_label));
        };
        let rows = os_update_rows(&shared, now, Some(&candidate), 7, Lookup::Ready, true);
        button(&rows[0], OS_REVIEW_ROW, t!("Preview|update channel"));
        assert!(matches!(&rows[1], Row::Info { label, value }
            if label == os_available_update_label() && value == "0.8.1-rc1"));
        assert_eq!(rows.len(), 2);

        let mut no_candidate = candidate.clone();
        no_candidate.candidate.value = None;
        let rows = os_update_rows(&shared, now, Some(&no_candidate), 7, Lookup::Ready, true);
        button(&rows[0], OS_CHECK_ROW, t!("Check for updates"));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == no_verified_candidate()));
        let rows = os_update_rows(&shared, now, Some(&candidate), 7, Lookup::Checking, false);
        assert!(matches!(&rows[0], Row::Info { label, value }
            if label == t!("Software Updates") && value == t!("Checking")));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == os_lookup_note(Lookup::Checking)));
        assert!(!rows.iter().any(|row| matches!(row, Row::Button { .. })));

        let rows = os_update_rows(&shared, now, None, 8, Lookup::TimedOut, true);
        button(&rows[0], OS_CHECK_ROW, t!("Retry"));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == os_lookup_note(Lookup::TimedOut)));
        let rows = os_update_rows(&shared, now, None, 8, Lookup::NoOsAdapter, true);
        button(&rows[0], OS_CHECK_ROW, t!("Check for updates"));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == os_lookup_note(Lookup::NoOsAdapter)));
        let rows = os_update_rows(&shared, now, None, 8, Lookup::Platform, false);
        assert!(matches!(&rows[0], Row::Info { label, value }
            if label == t!("Software Updates") && value == t!("Check for updates")));
        assert!(!rows.iter().any(|row| matches!(row, Row::Button { .. })));

        let foreign = status(Target::Client, now);
        let rows = os_update_rows(&shared, now, Some(&foreign), 9, Lookup::Ready, true);
        button(&rows[0], OS_CHECK_ROW, t!("Retry"));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == os_lookup_note(Lookup::Invalid)));
        let rows = os_update_rows(&shared, candidate.expires, Some(&candidate), 9, Lookup::Expired, true);
        button(&rows[0], OS_CHECK_ROW, t!("Retry"));
        assert!(rows.iter().all(|row| !matches!(row, Row::Button { key, .. } if key == OS_REVIEW_ROW)));
        assert!(shared.lock().unwrap().preview.is_none(), "projection never executes any action");
    }

    #[test]
    fn w52_system_update_readout_partitions_live_candidate_no_report_and_missing_proof() {
        use UpdateReadout::*;
        let now=Instant::now();
        let os=status(Target::Os,now);
        let client=status(Target::Client,now);
        assert_eq!(os_update_readout(Some(&os),Lookup::Ready,now),Available(&os,"0.8.1-rc1"));
        let mut none=os.clone();
        none.candidate.value=None;
        assert_eq!(os_update_readout(Some(&none),Lookup::Ready,now),NoUpdateReported);
        for phase in [Lookup::Checking,Lookup::WaitingForReader] {
            assert_eq!(os_update_readout(Some(&os),phase,now),Checking(phase));
        }
        for phase in [Lookup::NoOsAdapter,Lookup::ProviderGone,Lookup::Refused,
                      Lookup::MissingTrust,Lookup::Invalid,Lookup::TimedOut,Lookup::Expired] {
            assert_eq!(os_update_readout(Some(&os),phase,now),Unavailable(phase));
        }
        assert_eq!(os_update_readout(None,Lookup::Ready,now),Unavailable(Lookup::Invalid));
        assert_eq!(os_update_readout(Some(&client),Lookup::Ready,now),Unavailable(Lookup::Invalid));
        assert_eq!(os_update_readout(Some(&os),Lookup::Ready,os.expires),Unavailable(Lookup::Expired));
        assert_eq!(os_update_readout(Some(&none),Lookup::Ready,none.expires),Unavailable(Lookup::Expired));
        let mut stale=os.clone();
        stale.expires += Duration::from_secs(1);
        stale.current.seen += Duration::from_secs(1);
        let later=now+CACHE_MAX_AGE;
        assert_eq!(os_update_readout(Some(&stale),Lookup::Ready,later),Unavailable(Lookup::Expired));
        assert_eq!(os_update_readout(Some(&stale),Lookup::Ready,now),Unavailable(Lookup::Invalid));
        let mut malformed=os.clone();
        malformed.candidate.value=Some("bad version".into());
        assert_eq!(os_update_readout(Some(&malformed),Lookup::Ready,now),Unavailable(Lookup::Invalid));
        let mut unknown=os.clone();
        unknown.current.value=Some(Channel::Unknown);
        assert_eq!(os_update_readout(Some(&unknown),Lookup::Ready,now),Unavailable(Lookup::Invalid));
        let fresh=status(Target::Os,later);
        assert_eq!(os_update_readout(Some(&fresh),Lookup::Ready,later),Available(&fresh,"0.8.1-rc1"));
    }

    #[test]
    fn m25d_os_check_feedback_is_manual_fresh_and_bounded() {
        use OsCheckFeedback::*;
        let earlier = Instant::now();
        let issued = earlier + Duration::from_secs(1);
        let deadline = issued + OS_CHECK_MAX_AGE;
        let attempt = OsCheckAttempt { page_epoch: 7, wake_epoch: 11, issued };
        let pending = Checking(attempt);
        let failure = Failed { attempt, reason: Lookup::ProviderGone, failed_at: issued, shown_at: None };
        let unavailable = UpdateReadout::Unavailable(Lookup::ProviderGone);
        // Passive source loss does not seize focus or show a dialog.
        assert_eq!(Idle.observe(unavailable, None, issued), Idle);
        assert_eq!(pending.observe(unavailable, None, issued), failure);
        assert_eq!(failure.observe(UpdateReadout::NoUpdateReported, None, issued), failure);
        assert_eq!(Idle.observe(unavailable, None, issued), Idle); // closed; no repeat

        let old = status(Target::Os, earlier);
        let old_readout = os_update_readout(Some(&old), Lookup::Ready, issued);
        assert!(matches!(old_readout, UpdateReadout::Available(..)));
        assert_eq!(pending.observe(old_readout, Some(&old), issued), pending);

        let mut new = status(Target::Os, issued);
        let found = os_update_readout(Some(&new), Lookup::Ready, issued);
        assert_eq!(pending.observe(found, Some(&new), issued), Idle);
        new.candidate.value = None;
        let none = os_update_readout(Some(&new), Lookup::Ready, issued);
        assert_eq!(none, UpdateReadout::NoUpdateReported);
        assert_eq!(pending.observe(none, Some(&new), issued), Idle);

        let draining = UpdateReadout::Checking(Lookup::WaitingForReader);
        assert_eq!(pending.observe(draining, None, deadline - Duration::from_millis(1)), pending);
        assert_eq!(pending.observe(draining, None, deadline),
            Failed { attempt, reason: Lookup::TimedOut, failed_at: deadline, shown_at: None });

        // Same clock is not new and neither a client lane nor a retired
        // failure can substitute for a fresh, complete managed OS receipt.
        assert_eq!(failure.observe(none, Some(&new), issued), failure);
        let recovered_at = issued + Duration::from_secs(2);
        let mut recovered = status(Target::Os, recovered_at);
        recovered.current.value = Some(Channel::Preview);
        recovered.peer = managed::fake_peer(Target::Os, 2);
        let view = os_update_readout(Some(&recovered), Lookup::Ready, recovered_at);
        assert_eq!(failure.observe(view, Some(&recovered), recovered_at), Idle);
        let wrong = status(Target::Client, recovered_at);
        assert_eq!(failure.observe(view, Some(&wrong), recovered_at), failure);
        let mut stale = recovered.clone();
        stale.allowed.seen = issued;
        assert_eq!(failure.observe(view, Some(&stale), recovered_at), failure);
        assert_eq!(Idle.observe(unavailable, None, recovered_at), Idle);
        recovered.candidate.value = None;
        assert_eq!(failure.observe(UpdateReadout::NoUpdateReported, Some(&recovered), recovered_at), Idle);
    }

    #[test]
    fn w53_system_os_check_failure_modal_releases_after_fresh_recovery() {
        use crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale;
        use managed::{Contact, ReadPort, Readback, Ticket};

        struct Port {
            peers: [Contact; 2],
            reads: [Option<Ticket>; 2],
            replies: [Option<Readback>; 2],
        }

        impl ReadPort for Port {
            fn contact(&self, target: Target) -> Contact { self.peers[target.index()].clone() }
            fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
                let lane = ticket.target.index();
                self.reads[lane] = Some(ticket);
                Ok(())
            }
            fn take_readback(&mut self, target: Target) -> Option<Readback> {
                self.replies[target.index()].take()
            }
        }

        impl Port {
            fn snapshot(ticket: Ticket, now: Instant, revision: u64, channel: Channel,
                candidate: Option<&str>) -> Readback
            {
                let mut receipt = status(ticket.target, now);
                receipt.expires = ticket.issued + CACHE_MAX_AGE;
                receipt.peer = ticket.peer.clone();
                receipt.revision = revision;
                receipt.current.value = Some(channel);
                receipt.candidate.value = candidate.map(str::to_owned);
                Readback::Snapshot { ticket, status: receipt }
            }
        }

        const CHILD: &str = "AURORA_W53_OS_FAILURE_RECOVERY_FIXTURE";
        const DONE: &str = "w53-os-check-recovery-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().unwrap(), "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            let stdout = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&child.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated profile");
        store::disable_for_preview().unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0, 900.0));
        let area = Rect::from_min_max(pos2(200.0, 40.0), pos2(1320.0, 860.0));
        let opener = os_check_row_id();
        for ((lang, text_pct, candidate, simultaneous_input, updates_heading), has_writer) in [
            (i18n::Lang::English, 100, Some("2.1.0-fixture"), false, true),
            (i18n::Lang::SimplifiedChinese, 150, Some("2.1.0-fixture"), true, true),
            (i18n::Lang::SimplifiedChinese, 150, None, false, true),
            // Same recovery and rows; omit only the Updates heading for the negative control.
            (i18n::Lang::SimplifiedChinese, 150, Some("2.1.0-fixture"), true, false),
            (i18n::Lang::SimplifiedChinese, 150, None, false, false),
        ].into_iter().flat_map(|case| [false, true].map(|has_writer| (case, has_writer))) {
            i18n::set_language(lang);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = crate::app::SteamApp::new(&cc, None);
            assert!(app.demo);
            app.demo = false; // Enable the real launcher modal gate, but do not dispatch any row.
            app.prefs.bigpicture_instant_menus = true;
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open_settings_at(SYSTEM, 1.0);
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            let shared = Shared::default();
            ctx.data_mut(|data| data.insert_temp(Id::new(STATE_KEY), shared.clone()));
            let initial = Instant::now();
            let base = initial + Duration::from_secs(1);
            let mut port = Port {
                peers: [Contact::Bound(managed::fake_peer(Target::Os, 1)),
                    Contact::Bound(managed::fake_peer(Target::Client, 1))],
                reads: Default::default(),
                replies: Default::default(),
            };
            lock(&shared).managed.drive_fixture(&mut port, initial);
            let old_os = port.reads[0].clone().expect("initial OS read");
            let client = port.reads[1].clone().expect("independent client read");
            let mut pump_ticks = 0;

            // 0 fails, 1 sees no OS proof (including unrelated client), 2
            // sees old OS proof, 3 accepts a genuinely newer OS observation.
            // 4 paints the newly available Check or Review face; 5/6 prove
            // the independently still-failing dialog also supports real B.
            // 7/8 retire a shown failure across a visit change without
            // giving the retired visit's confirm or recovery to the new one.
            // A new egui Area measures its geometry in an invisible pass.
            // Drive the same failed attempt on that frame and its first paint,
            // without advancing the provider's clock or issuing a second check.
            let dialog_id = os_check_failure_dialog_id(egui::ViewportId::ROOT);
            assert!(egui::AreaState::load(&ctx, dialog_id).is_none());
            for (frame_index, phase) in [0, 0, 1, 2, 3, 4, 5, 6, 7, 8].into_iter().enumerate() {
                let sizing_frame = frame_index == 0;
                let when = base + Duration::from_secs(phase);
                let now = 1.0 + frame_index as f64 / 30.0;
                let mut seen = (false, false, None, false, false, None);
                let mut channel_in_focus_roster = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    focused: true, time: Some(now), ..Default::default() }, |ui| {
                    publish_native_text_scale(ui.ctx(), text_pct);
                    let mut actions = Vec::new();
                    let mut f = Frame { app: &mut app, actions: &mut actions,
                        t: ui::Theme::default(), s: 1.0, view: screen, pad: 24.0, now,
                        x: false, y: false, lt: false, rt: false, lb: false, rb: false,
                        start: false, stick_scroll: 0.0 };
                    if phase == 8 {
                        bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
                    }
                    bp.focus.begin(ui, None, phase == 3 && simultaneous_input || phase == 8);
                    if phase == 3 && simultaneous_input || phase == 6 {
                        // Real Settings Back owner, before rendering, as on the host.
                        seen.1 = consume_active_settings_back(&mut bp);
                    }
                    if sizing_frame || [5, 7].contains(&phase) {
                        let mut model = lock(&shared);
                        model.last_frame = Some(ui.ctx().cumulative_frame_nr());
                        model.os_check = OsCheckFeedback::Checking(OsCheckAttempt {
                            page_epoch: bp.page_focus_epoch, wake_epoch: current_wake_epoch(), issued: when,
                        });
                        port.peers[0] = Contact::Unavailable(if phase == 0 {
                            Lookup::ProviderGone
                        } else { Lookup::TimedOut });
                        model.managed.drive_fixture(&mut port, when);
                        model.observe_os_check(when);
                    }
                    seen.0 = show_os_check_failure_with(&mut bp, ui, &mut f, when, |model, at| {
                        // Use the real bounded ticket/peer/revision reducer;
                        // all transport observations are isolated and synthetic.
                        pump_ticks += 1;
                        match phase {
                            1 => port.replies[1] = Some(Port::snapshot(client.clone(), at, 1,
                                Channel::Beta, Some("9.0-client"))),
                            2 => {
                                port.peers[0] = Contact::Bound(managed::fake_peer(Target::Os, 2));
                                port.replies[0] = Some(Port::snapshot(old_os.clone(), at, 99,
                                    Channel::Beta, Some("9.0-retired")));
                            }
                            3 => {
                                if let Some(ticket) = port.reads[0].clone() {
                                    port.replies[0] = Some(Port::snapshot(ticket, at, 9,
                                        Channel::Preview, candidate));
                                }
                            }
                            8 => panic!("retired visit called the read pump"),
                            _ => {}
                        }
                        model.managed.drive_fixture(&mut port, at);
                        model.sync_catalogs();
                        model.observe_os_check(at);
                    });
                    if phase == 3 || phase == 8 {
                        seen.3 = bp.focus.take_press();
                        seen.4 = show_os_check_failure_with(&mut bp, ui, &mut f, when,
                            |_, _| panic!("same dismissal frame reran provider"));
                    }
                    if !seen.0 {
                        let mut model = lock(&shared);
                        // Delivery of a previously retired failure cannot
                        // recreate the dialog without a new manual check.
                        port.replies[0] = Some(Readback::Denied { ticket: old_os.clone() });
                        model.managed.drive_fixture(&mut port, when);
                        model.sync_catalogs();
                        model.observe_os_check(when);
                        let os = model.status(Target::Os).cloned();
                        let epoch = model.catalog_epoch(Target::Os);
                        let body_lookup = model.lookup(Target::Os);
                        drop(model);
                        let projection = RowProjection {
                            installed_os: None, steam_channel: None, os, client: None,
                            os_epoch: epoch, client_epoch: 0, os_lookup: body_lookup,
                            client_lookup: Lookup::Platform, retry_os: true, retry_client: false,
                            cache: t!("Unknown").into(), cache_control: CacheControl::Unavailable,
                            preview: None, resolution: None,
                        };
                        // A fresh read does not grant writes. Exercise both the native read-only
                        // projection and the actionable selector with an isolated test writer.
                        let groups = if has_writer {
                            project_rows_with_writer(&shared, when, projection, Some(fixture_writer))
                        } else {
                            project_rows(&shared, when, projection)
                        };
                        seen.2 = groups.updates.iter().find_map(|row| match row {
                            Row::Button { key, .. } => Some(key.clone()),
                            _ => None,
                        });
                        seen.5 = groups.beta.iter().find_map(|row| match row {
                            Row::Choice { key, value, .. } if key == OS_ROW => Some(value.clone()),
                            _ => None,
                        });
                        // Preserve the native_settings_system_rows group boundaries: the Updates
                        // heading selects the separately measured and painted status value.
                        let mut rows = Vec::new();
                        if updates_heading {
                            rows.push(Row::SystemGroupHeading { group: SystemGroup::Updates });
                        }
                        rows.extend(groups.updates);
                        rows.push(Row::SystemGroupHeading { group: SystemGroup::BetaParticipation });
                        rows.extend(groups.beta);
                        let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(),
                            width: area.width(), header_scrolls: false, reduced_motion: true,
                            steam_skin: true, steam_launcher: true, launcher_page_scale: Some(1.0),
                            reference: None, gap_style: None, gap_group: None, gap2: false,
                            gap2_system: false, gap7_screen: false, gap8_downloads: false,
                            gap19_security: false, download_unit: None, gap1b_cards: false,
                            controller_inventory: false, visible_controller_cards: 0,
                            gap18_inventory: false, gap18_advanced: false, security_grouped: false,
                            security_more_open: false, security_more_id: Id::NULL, skin_overlay: false,
                            dir: None };
                        let body = dropdowns::W21BodyInput { native: true, active: true,
                            scrolling: false, direction: None, clip: area.intersect(ui.clip_rect()),
                            reveal: std::cell::Cell::new(None) };
                        let rendered = pass.render(&mut bp, ui, &mut f, rows, &body);
                        channel_in_focus_roster = rendered.rendered_rows.iter()
                            .any(|row| row.0 == Id::unique(("bp-set-row", SYSTEM, OS_ROW)));
                        seen.4 = rendered.rendered_rows.iter().any(|row| row.0 == opener)
                            && rendered.picked.is_none() && rendered.picked_step.is_none();
                    }
                    bp.focus.end(&[], nav_id(SYSTEM));
                });
                textures.finish(&mut out);
                assert_eq!(seen.0, phase != 4, "incorrect body ownership in phase {phase}");
                assert_eq!(seen.1, phase == 3 && simultaneous_input || phase == 6, "modal Back routing");
                assert!(!seen.3, "dismissal leaked the confirm edge");
                assert_eq!(seen.4, [3, 4, 8].contains(&phase), "same-frame fence or real opener missing");
                let model = lock(&shared);
                if [0, 1, 2, 5, 7].contains(&phase) {
                    let reason = if phase >= 5 { Lookup::TimedOut } else { Lookup::ProviderGone };
                    assert!(matches!(model.os_check, OsCheckFeedback::Failed { reason: r, .. } if r == reason));
                    let expected = os_lookup_note(reason);
                    let rendered_reason = out.shapes.iter().any(|entry| matches!(&entry.shape,
                        egui::Shape::Text(t) if t.galley.text() == expected && !t.galley.elided
                            && entry.clip_rect.is_positive()));
                    if phase == 0 {
                        let measured = egui::AreaState::load(&ctx, dialog_id)
                            .expect("the real failure modal must measure on its first frame");
                        assert!(measured.rect().is_positive());
                        assert_eq!(measured.interactable, !sizing_frame,
                            "the sizing pass must not offer an interactive modal");
                    }
                    assert_eq!(rendered_reason, !sizing_frame,
                        "failure text visibility in phase {phase} (sizing: {sizing_frame})");
                } else {
                    assert_eq!(model.os_check, OsCheckFeedback::Idle);
                    assert_eq!(bp.settings.last_focus, (phase != 8).then_some(opener));
                }
                assert!(model.preview.is_none(), "old confirm opened a review");
                if phase == 4 {
                    let key = if candidate.is_some() { OS_REVIEW_ROW } else { OS_CHECK_ROW };
                    assert_eq!(seen.2.as_deref(), Some(key));
                    assert_eq!(seen.5.as_deref(), Some(channel_label(Channel::Preview)));
                    if has_writer {
                        assert!(channel_in_focus_roster, "recovered OS channel missing from the focus roster");
                    } else {
                        assert!(!channel_in_focus_roster, "read-only OS channel must not capture focus");
                        // The native selector is passive, not missing. Bind the visible value
                        // to the actual OS row; a matching label elsewhere cannot satisfy this.
                        let os_clip = out.shapes.iter().find_map(|entry| match &entry.shape {
                            egui::Shape::Text(t) if t.galley.text() == Target::Os.label() && !t.galley.elided
                                && entry.clip_rect.contains_rect(t.visual_bounding_rect())
                                => Some(entry.clip_rect),
                            _ => None,
                        }).expect("read-only OS channel label missing or clipped");
                        assert!(out.shapes.iter().any(|entry| matches!(&entry.shape, egui::Shape::Text(t)
                            if entry.clip_rect == os_clip && t.galley.text() == channel_label(Channel::Preview)
                                && !t.galley.elided && os_clip.contains_rect(t.visual_bounding_rect()))),
                            "fresh Preview value not fully visible in the read-only OS selector");
                    }
                    let expected = candidate.unwrap_or_else(no_verified_candidate);
                    let visible_exact = |value: &str| out.shapes.iter().any(|entry| matches!(&entry.shape,
                        egui::Shape::Text(t) if t.galley.text() == value && !t.galley.elided
                            && entry.clip_rect.is_positive()));
                    if updates_heading {
                        assert!(visible_exact(expected), "missing standalone recovered value: {expected}");
                    } else {
                        // At 150%, an ungrouped info row still paints, but as a single label/value galley.
                        let label = if candidate.is_some() { os_available_update_label() }
                            else { software_update_status_label() };
                        assert!(visible_exact(&format!("{label} · {expected}")), "missing ungrouped control");
                        assert!(!visible_exact(expected), "ungrouped row unexpectedly painted a standalone value");
                    }
                }
            }
            assert!(pump_ticks >= 7, "bounded read pump stopped under modal ownership");
        }
        println!("{DONE}");
    }

    #[test]
    fn m43n_adjacent_system_visits_retire_old_os_channel_receipts_and_reviews() {
        use managed::{Contact, ReadPort, Readback, Ticket};

        #[derive(Default)]
        struct Port {
            read: Option<Ticket>,
            reply: Option<Readback>,
        }
        impl ReadPort for Port {
            fn contact(&self, target: Target) -> Contact {
                match target {
                    Target::Os => Contact::Bound(managed::fake_peer(target, 1)),
                    Target::Client => Contact::Unavailable(Lookup::ManualArchive),
                }
            }
            fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
                self.read = Some(ticket);
                Ok(())
            }
            fn take_readback(&mut self, target: Target) -> Option<Readback> {
                if target == Target::Os { self.reply.take() } else { None }
            }
        }
        fn snapshot(ticket: Ticket, observed: Instant, revision: u64, channel: Channel) -> Readback {
            let mut receipt = status(Target::Os, observed);
            receipt.expires = ticket.issued + CACHE_MAX_AGE;
            receipt.revision = revision;
            receipt.current.value = Some(channel);
            receipt.source = Some(if channel == Channel::Beta { "old-source" } else { "new-source" }.into());
            Readback::Snapshot { ticket, status: receipt }
        }

        for frame_delta in [0, 1] {
            let mut state = UpdateState::default();
            let mut port = Port::default();
            let before = CacheVisit { page: 10, wake: 2 };
            let after = CacheVisit { page: 11, wake: 2 };
            let start = Instant::now();
            state.observe_rows_visit(Some(before), 40);
            state.managed.drive_fixture(&mut port, start);
            port.reply = Some(snapshot(port.read.take().unwrap(), start, 1, Channel::Beta));
            state.managed.drive_fixture(&mut port, start);
            state.sync_catalogs();
            let old_catalog = state.catalog_epoch(Target::Os);

            let next = start + Duration::from_secs(20);
            let reviewed = state.status(Target::Os).unwrap().clone();
            state.preview(Target::Os, &reviewed, Operation::Switch(Channel::Preview), next);
            let old_review = state.preview.as_ref().unwrap().request;
            state.observe_rows_visit(Some(before), 41);
            assert_eq!(state.preview.as_ref().unwrap().request, old_review, "same visit keeps review");
            state.managed.drive_fixture(&mut port, next);
            let old_read = port.read.take().expect("old visit refresh");
            state.os_check = OsCheckFeedback::Checking(OsCheckAttempt {
                page_epoch: before.page, wake_epoch: before.wake, issued: next,
            });

            state.observe_rows_visit(Some(after), 41 + frame_delta);
            assert!(state.preview.is_none() && state.resolution.is_none(), "retired review must not publish a notice into the new visit");
            assert_eq!(state.os_check, OsCheckFeedback::Idle);
            assert_ne!(state.catalog_epoch(Target::Os), old_catalog);
            let now = next + Duration::from_millis(100);
            state.managed.drive_fixture(&mut port, now);
            let fresh_read = port.read.take().expect("new visit gets a new read");
            assert_ne!(fresh_read, old_read);

            port.reply = Some(Readback::Denied { ticket: old_read.clone() });
            state.managed.drive_fixture(&mut port, now);
            assert_eq!(state.managed.lookup(Target::Os), Lookup::Checking, "old failure does not become the new visit verdict");
            port.reply = Some(snapshot(old_read.clone(), now, 99, Channel::Beta));
            state.managed.drive_fixture(&mut port, now);
            assert!(state.status(Target::Os).is_none(), "old success cannot replace the new visit's pending read");

            port.reply = Some(snapshot(fresh_read, now, 2, Channel::Preview));
            state.managed.drive_fixture(&mut port, now);
            let selected = state.status(Target::Os).unwrap().clone();
            assert_eq!(selected.current(now), Some(Channel::Preview));
            assert_eq!(selected.source.as_deref(), Some("new-source"));
            state.preview(Target::Os, &selected, Operation::Switch(Channel::Beta), now);
            let cancelled = state.preview.as_ref().unwrap().request;
            assert!(state.cancel(cancelled));
            state.preview(Target::Os, &selected, Operation::Apply("0.8.1-rc1".into()), now);
            let reopened = state.preview.as_ref().unwrap().request;
            assert!(reopened > cancelled && cancelled > old_review);
            port.reply = Some(Readback::Denied { ticket: old_read });
            state.managed.drive_fixture(&mut port, now);
            state.poll(now);
            state.confirm(old_review, now, |_| panic!("retired review executed"));
            assert!(!state.cancel(cancelled));
            assert_eq!(state.preview.as_ref().unwrap().request, reopened);
            assert!(state.resolution.is_none());
            assert_eq!(state.status(Target::Os).unwrap().current(now), Some(Channel::Preview));
        }
    }

    #[test]
    fn w52_system_update_installed_cache_steam_and_aurora_never_make_os_candidate() {
        let now=Instant::now();
        let state=Shared::default();
        let installed=InstalledOs { version:"44.fixture".into(), image:None, cached_hint:None };
        let aurora=status(Target::Client,now);
        for phase in [Lookup::NoOsAdapter,Lookup::Checking,Lookup::TimedOut,Lookup::Expired] {
            let groups=project_rows(&state,now,RowProjection {
                installed_os:Some(installed.clone()), steam_channel:Some(SteamClientChannel::Stable),
                os:None, client:Some(aurora.clone()), os_epoch:4, client_epoch:9,
                os_lookup:phase, client_lookup:Lookup::Ready, retry_os:phase!=Lookup::Checking,
                retry_client:true, cache:"9.9.9 fixture (unverified)".into(),
                cache_control:CacheControl::Unavailable, preview:None, resolution:None,
            });
            assert!(matches!(&groups.updates[1],Row::Info{value,..} if value==os_lookup_note(phase)));
            assert_eq!(groups.updates.len(), 2);
            assert_eq!(groups.installed_os_version.as_deref(), Some(installed.version.as_str()));
            assert!(!groups.updates.iter().any(|row|matches!(row,Row::Button{key,..} if key==OS_REVIEW_ROW)));
            assert!(!groups.updates.iter().any(|row|matches!(row,Row::Info{label,value}
                if label==os_available_update_label() || value.contains("9.9.9") || value=="0.8.1-rc1")));
            assert!(matches!(&groups.beta[1],Row::Choice{value,step,..}
                if value=="Steam Stable" && step.menu.is_none()));
            assert!(groups.maintenance.iter().any(|row|matches!(row,Row::Button{key,..} if key=="sys-client-review-release")));
        }
        assert!(state.lock().unwrap().preview.is_none());
    }

    #[test]
    fn m28e_system_channel_read_loss_and_recovery_keep_update_panel_compact() {
        let state = Shared::default();
        let start = Instant::now();
        let os = status(Target::Os, start);
        let client = status(Target::Client, start);
        let installed = InstalledOs { version: "44.fixture".into(), image: None, cached_hint: None };
        let project = |now, os, os_lookup, os_epoch, installed_os| {
            project_rows_with_writer(&state, now, RowProjection {
                installed_os, steam_channel: Some(SteamClientChannel::Stable),
                os: Some(os), client: Some(client.clone()), os_epoch, client_epoch: 7,
                os_lookup, client_lookup: Lookup::Ready, retry_os: true, retry_client: false,
                cache: t!("Unknown").into(), cache_control: CacheControl::Unavailable, preview: None, resolution: None,
            }, Some(fixture_writer))
        };

        let available = project(start, os.clone(), Lookup::Ready, 1, Some(installed.clone()));
        assert_eq!(available.updates.len(), 2);
        assert!(matches!(&available.updates[0], Row::Button { key, .. } if key == OS_REVIEW_ROW));
        assert!(matches!(&available.updates[1], Row::Info { label, value }
            if label == os_available_update_label() && value == "0.8.1-rc1"));
        let Row::Choice { step, .. } = &available.beta[0] else { panic!("OS channel row") };
        let options = step.menu.as_ref().expect("live OS catalog");
        assert!(options.entries.iter().all(|(key, _)| key.starts_with("1:")));

        let timed_out = start + Duration::from_secs(6);
        for phase in [Lookup::Checking, Lookup::TimedOut, Lookup::ProviderGone] {
            let rows = project(timed_out, os.clone(), phase, 2, Some(installed.clone()));
            assert_eq!(rows.updates.len(), 2);
            assert_eq!(rows.installed_os_version.as_deref(), Some("44.fixture"));
            assert!(matches!(&rows.updates[1], Row::Info { label, value }
                if label == software_update_status_label() && value == os_lookup_note(phase)));
            assert!(matches!(&rows.beta[0], Row::Choice { value, step, .. }
                if value == channel_label(Channel::Unknown) && step.menu.is_none()));
            assert!(matches!(&rows.beta[1], Row::Choice { value, step, .. }
                if value == "Steam Stable" && step.menu.is_none()));
            assert!(matches!(&rows.maintenance[0], Row::Choice { key, step, .. }
                if key == CLIENT_ROW && step.menu.is_some()));
        }

        let recovered_at = timed_out + Duration::from_secs(15);
        let mut recovered = status(Target::Os, recovered_at);
        recovered.candidate.value = None;
        let rows = project(recovered_at, recovered, Lookup::Ready, 3, None);
        assert_eq!(rows.updates.len(), 2);
        assert_eq!(rows.installed_os_version, None);
        assert!(matches!(&rows.updates[0], Row::Button { key, .. } if key == OS_CHECK_ROW));
        assert!(matches!(&rows.updates[1], Row::Info { value, .. } if value == no_verified_candidate()));
        assert!(matches!(&rows.beta[0], Row::Choice { step, .. }
            if step.menu.as_ref().is_some_and(|menu| menu.entries.iter().all(|(key, _)| key.starts_with("3:")))));
        assert!(state.lock().unwrap().preview.is_none());
    }

    #[test]
    fn w52_system_update_reasons_are_distinct_and_translated_without_global_language_change() {
        let phases=[Lookup::NoOsAdapter,Lookup::Invalid,Lookup::ProviderGone,Lookup::Checking,
                    Lookup::Refused,Lookup::TimedOut,Lookup::Expired,Lookup::WaitingForReader];
        for lang in i18n::Lang::ALL {
            let notes=phases.map(|phase| os_lookup_note_for(lang,phase));
            assert!(notes.iter().all(|note| !note.is_empty()));
            assert_eq!(notes.iter().collect::<std::collections::BTreeSet<_>>().len(),notes.len());
            assert_ne!(no_verified_candidate_for(lang),os_available_update_label_for(lang));
            if lang!=i18n::Lang::English {
                assert!(notes.iter().zip(phases).all(|(note,phase)| *note!=os_lookup_note_for(i18n::Lang::English,phase)));
                assert_ne!(no_verified_candidate_for(lang),no_verified_candidate_for(i18n::Lang::English));
                assert_ne!(os_available_update_label_for(lang),os_available_update_label_for(i18n::Lang::English));
            }
        }
    }

    #[test]
    fn w52_update_channel_choices_require_the_lane_and_reported_current_option() {
        let now = Instant::now();
        let shared = Shared::default();
        let mut client = status(Target::Client, now);
        let mismatched = channel_row(&shared, Target::Os, 7, Some(client.clone()), Lookup::Ready, now, Some(fixture_writer));
        assert!(matches!(mismatched, Row::Choice { at_start: true, at_end: true, step, .. }
            if step.menu.is_none()));

        client.allowed.value = vec![Channel::Stable];
        let missing_current = channel_row(&shared, Target::Client, 8, Some(client.clone()), Lookup::Ready, now, Some(fixture_writer));
        assert!(matches!(missing_current, Row::Choice { at_start: true, at_end: true, step, .. }
            if step.menu.is_none()));

        client.allowed.value.push(Channel::Beta);
        let ready = channel_row(&shared, Target::Client, 8, Some(client.clone()), Lookup::Ready, now, Some(fixture_writer));
        assert!(matches!(ready, Row::Choice { step, .. } if step.menu.is_some()));

        let groups = project_rows(&shared, now, RowProjection {
            installed_os: None, steam_channel: None, os: None, client: Some(client), os_epoch: 0, client_epoch: 8,
            os_lookup: Lookup::WaitingForReader, client_lookup: Lookup::Checking,
            retry_os: false, retry_client: false, cache: t!("Unknown").into(),
            cache_control: CacheControl::Unavailable, preview: None, resolution: None,
        });
        assert!(matches!(&groups.updates[0], Row::Info { value, .. } if value == t!("Checking")));
        assert!(matches!(&groups.updates[1], Row::Info { value, .. }
            if value == os_lookup_note(Lookup::WaitingForReader)));
        assert!(!groups.maintenance.iter().any(|row|
            matches!(row, Row::Button { key, .. } if key == "sys-client-review-release")));
    }

    #[test]
    fn m26l_pending_readback_retires_client_choices_and_visible_review_without_touching_os() {
        let now = Instant::now();
        let state = Shared::default();
        let os = status(Target::Os, now);
        let mut client = status(Target::Client, now);
        client.deployment = Some("0.8.0 · running-client".into());
        client.source = Some("client-feed".into());
        let review = Preview {
            request: 3, target: Target::Client, snapshot: client.clone(),
            proposed: Operation::Apply("0.8.1-rc1".into()), opened: now,
        };
        let groups = |lookup, client: &ManagedStatus, preview| project_rows_with_writer(&state, now, RowProjection {
            installed_os: None, steam_channel: None,
            os: Some(os.clone()), client: Some(client.clone()), os_epoch: 4, client_epoch: 9,
            os_lookup: Lookup::Ready, client_lookup: lookup, retry_os: false, retry_client: false,
            cache: "manual archive comparison".into(), cache_control: CacheControl::Unavailable,
            preview, resolution: None,
        }, Some(fixture_writer));
        for phase in [Lookup::Checking, Lookup::WaitingForReader, Lookup::ProviderGone, Lookup::TimedOut] {
            let rows = groups(phase, &client, Some(review.clone()));
            assert!(matches!(&rows.maintenance[0], Row::Choice { value, step, at_start: true, at_end: true, .. }
                if value == channel_label(Channel::Unknown) && step.menu.is_none()));
            assert!(rows.maintenance.iter().any(|row| matches!(row, Row::Info { value, .. }
                if value == lookup_note(phase))));
            assert!(rows.maintenance.iter().all(|row| match row {
                Row::Info { value, .. } => !matches!(value.as_str(), "0.8.1-rc1" | "0.8.0 · running-client" | "client-feed"),
                Row::Button { key, .. } => !matches!(key.as_str(), "sys-client-review-release" | "sys-update-preview-confirm"),
                _ => true,
            }));
            assert!(rows.maintenance.iter().any(|row| matches!(row, Row::Button { key, .. }
                if key == "sys-update-preview-cancel")));
            assert!(matches!(&rows.updates[0], Row::Button { key, .. } if key == OS_REVIEW_ROW));
        }
        let ready = groups(Lookup::Ready, &client, Some(review));
        assert!(matches!(&ready.maintenance[0], Row::Choice { value, step, .. }
            if value == channel_label(Channel::Beta) && step.menu.is_some()));
        assert!(ready.maintenance.iter().any(|row| matches!(row, Row::Info { value, .. }
            if value == "0.8.0 · running-client")));
        assert!(ready.maintenance.iter().any(|row| matches!(row, Row::Button { key, .. }
            if key == "sys-update-preview-confirm")));

        client.candidate.value = None;
        let no_candidate = groups(Lookup::Ready, &client, None);
        assert!(no_candidate.maintenance.iter().any(|row| matches!(row, Row::Info { value, .. }
            if value == no_verified_candidate())));
        assert!(!no_candidate.maintenance.iter().any(|row| matches!(row, Row::Button { key, .. }
            if key == "sys-client-review-release")));
    }

    #[test]
    fn m26l_booted_image_is_labelled_passive_and_cannot_fill_pending_selected_channel() {
        let now = Instant::now();
        let state = Shared::default();
        let installed = InstalledOs {
            version: "44.fixture".into(),
            cached_hint: None,
            image: Some(providers::InstalledImage {
                tag: "testing".into(), reference: "ghcr.io/armada-os/armada:testing".into(),
            }),
        };
        for observed in [None, Some(status(Target::Os, now))] {
            for phase in [Lookup::Checking, Lookup::WaitingForReader] {
                let row = os_channel_row(&state, 0, observed.clone(), phase, Some(&installed), now, None);
                assert!(matches!(row, Row::Choice { value, step, at_start: true, at_end: true, .. }
                    if value == channel_label(Channel::Unknown) && step.menu.is_none()));
            }
        }
        let fallback = os_channel_row(&state, 0, None, Lookup::ProviderGone, Some(&installed), now, None);
        assert!(matches!(fallback, Row::Choice { value, note, at_start: true, at_end: true, step, .. }
            if value == "testing" && note == booted_os_image_channel_note() && step.menu.is_none()));
    }

    #[test]
    fn w52_native_cached_hint_is_an_info_row_even_without_signed_update_authority() {
        let now = Instant::now();
        let state = Shared::default();
        let mut observed = InstalledOs {
            version: "44.fixture".into(), image: None, cached_hint: None,
        };
        let project = |installed_os| project_rows(&state, now, RowProjection {
            installed_os, steam_channel: None,
            os: None, client: None, os_epoch: 0, client_epoch: 0,
            os_lookup: Lookup::NoOsAdapter, client_lookup: Lookup::ManualArchive,
            retry_os: true, retry_client: true, cache: t!("Unknown").into(),
            cache_control: CacheControl::Unavailable, preview: None, resolution: None,
        });
        let missing = project(Some(observed.clone()));
        observed.cached_hint = Some(native_os_status::NativeCachedHint { version: "45.cached".into() });
        let present = project(Some(observed.clone()));
        assert_eq!(present.updates.len(), missing.updates.len() + 1);
        assert_eq!(present.beta.len(), missing.beta.len());
        assert_eq!(present.maintenance.len(), missing.maintenance.len());
        assert!(matches!(present.updates.last().unwrap(), Row::Info { label, value }
            if label == native_cached_os_label()
                && value == &format!("45.cached · {}", native_cached_os_note())));
        assert_eq!(missing.updates.len(), 2);
        assert_eq!(present.installed_os_version.as_deref(), Some(observed.version.as_str()));
        assert!(!missing.updates.iter().any(|row| matches!(row, Row::Info { label, .. }
            if label == native_cached_os_label())));
        assert!(matches!(&present.beta[0], Row::Choice { at_start: true, at_end: true, step, .. }
            if step.menu.is_none()));
    }

    #[test]
    fn installed_os_projects_read_only_when_the_signed_feed_is_missing() {
        let now = Instant::now();
        let state = Shared::default();
        let observed = InstalledOs {
            version: "44 · 20261211.61f7c3c".into(),
            cached_hint: None,
            image: Some(providers::InstalledImage {
                tag: "testing".into(), reference: "ghcr.io/armada-os/armada:testing".into(),
            }),
        };
        let groups = project_rows(&state, now, RowProjection {
            installed_os: Some(observed.clone()), steam_channel: None,
            os: None, client: None, os_epoch: 0, client_epoch: 0,
            os_lookup: Lookup::NoOsAdapter, client_lookup: Lookup::ManualArchive,
            retry_os: true, retry_client: true, cache: t!("Unknown").into(),
            cache_control: CacheControl::Unavailable, preview: None, resolution: None,
        });
        assert!(matches!(&groups.beta[0], Row::Choice { key, value, note, at_start: true, at_end: true, step, .. }
            if key == OS_ROW && value == "testing" && note == booted_os_image_channel_note() && step.menu.is_none()));
        assert!(matches!(&groups.beta[1], Row::Choice { key, step, .. }
            if key == "sys-steam-update-channel" && step.menu.is_none()));
        assert_eq!(groups.updates.len(), 2);
        assert_eq!(groups.installed_os_version.as_deref(), Some(observed.version.as_str()));
        assert!(groups.maintenance.iter().any(|row| matches!(row, Row::Info { label, value }
            if label == booted_os_image_label() && value == "ghcr.io/armada-os/armada:testing")));
        assert!(!groups.updates.iter().any(|row| matches!(row, Row::Button { key, .. } if key == OS_REVIEW_ROW)));
        assert!(matches!(&groups.updates[1], Row::Info { value, .. } if value == os_lookup_note(Lookup::NoOsAdapter)));
        assert!(state.lock().unwrap().preview.is_none());
    }

    #[test]
    fn w52_steam_selected_channel_never_becomes_os_or_aurora_update_authority() {
        let now = Instant::now();
        let state = Shared::default();
        let os = status(Target::Os, now);
        for steam_channel in [None, Some(SteamClientChannel::Stable)] {
            let out = project_rows_with_writer(&state, now, RowProjection {
                installed_os: None, steam_channel, os: Some(os.clone()), client: None,
                os_epoch: 1, client_epoch: 2, os_lookup: Lookup::Ready, client_lookup: Lookup::ManualArchive,
                retry_os: true, retry_client: false, cache: t!("Unknown").into(),
                cache_control: CacheControl::Unavailable, preview: None, resolution: None,
            }, Some(fixture_writer));
            assert!(matches!(&out.beta[0], Row::Choice { key, value, step, .. } if key == OS_ROW
                && value == channel_label(Channel::Beta) && step.menu.is_some()));
            let expected = if steam_channel.is_some() { "Steam Stable" } else { t!("Unknown") };
            assert!(matches!(&out.beta[1], Row::Choice { key, value, step, at_start: true, at_end: true, .. }
                if key == "sys-steam-update-channel" && value == expected && step.menu.is_none()));
            assert!(matches!(&out.maintenance[0], Row::Choice { key, step, .. }
                if key == CLIENT_ROW && step.menu.is_none()));
            assert!(state.lock().unwrap().preview.is_none());
        }
    }

    #[test]
    fn w13_update_channels_absent_or_wrong_source_is_not_stable_or_an_option() {
        assert_eq!(Channel::default(), Channel::Unknown);
        let now = Instant::now();
        let mut model = UpdateState::default();
        model.managed.seed_fixture(Target::Os, status(Target::Client, now));
        assert!(model.status(Target::Os).is_none());
        assert!(model.status(Target::Client).is_none());
        let candidates = status(Target::Os, now);
        assert_eq!(candidates.allowed_choices(now), vec![Channel::Beta, Channel::Preview]);
        assert!(!candidates.permits(&Operation::Switch(Channel::Stable), now));
        assert!(!candidates.permits(&Operation::Switch(Channel::Beta), now));
    }

    #[test]
    fn w13_update_channels_expired_list_or_changed_revision_never_submit() {
        let now = Instant::now();
        let mut model = UpdateState::default();
        let reviewed = status(Target::Os, now);
        let later = now + CACHE_MAX_AGE;
        let mut changed = status(Target::Os, later);
        changed.allowed.seen = now;
        assert_eq!(changed.current(later), Some(Channel::Beta));
        assert_eq!(changed.candidate(later), Some("0.8.1-rc1"));
        assert!(changed.allowed_choices(later).is_empty());
        let mut no_channel = changed.clone();
        no_channel.current.seen = now;
        assert_eq!(no_channel.candidate(later), None);
        model.managed.seed_fixture(Target::Os, changed.clone());
        model.preview(Target::Os, &changed, Operation::Switch(Channel::Preview), later);
        assert!(model.preview.is_none());
        model.managed.seed_fixture(Target::Os, reviewed.clone());
        model.preview(Target::Os, &reviewed, Operation::Switch(Channel::Preview), now);
        let request = model.preview.as_ref().unwrap().request;
        model.managed.fixture_mut(Target::Os).unwrap().revision += 1;
        model.confirm(request, now, |_| panic!("stale request dispatched"));
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::Invalidated));
        assert!(model.preview.is_none());
    }

    #[test]
    fn w42_update_channel_same_revision_reread_keeps_existing_review_without_retargeting() {
        let now = Instant::now();
        let reviewed = status(Target::Os, now);
        let issued = now + Duration::from_secs(20);
        let reread = |seen| {
            let mut latest = reviewed.clone();
            latest.current.seen = seen;
            latest.allowed.seen = seen;
            latest.candidate.seen = seen;
            latest
        };
        let mut model = UpdateState::default();
        model.managed.seed_fixture(Target::Os, reread(issued));
        model.preview(Target::Os, &reviewed, Operation::Switch(Channel::Preview), issued);
        let request = model.preview.as_ref().expect("unchanged visible choice").request;
        let refreshed_again = issued + Duration::from_secs(20);
        model.managed.seed_fixture(Target::Os, reread(refreshed_again));
        model.poll(refreshed_again);
        model.confirm(request, refreshed_again, |review| {
            assert_eq!(review.target, Target::Os);
            assert_eq!(review.proposed, Operation::Switch(Channel::Preview));
            Resolution::ReadBack
        });
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::ReadBack));
        model.confirm(request, refreshed_again, |_| panic!("consumed review replayed"));
    }

    #[test]
    fn w42_update_channel_reread_never_renews_or_substitutes_the_review() {
        let now = Instant::now();
        let later = now + Duration::from_secs(2);
        let mut reviewed = status(Target::Os, now);
        reviewed.expires = now + Duration::from_secs(1);
        let fresh = status(Target::Os, later);
        let operation = Operation::Switch(Channel::Preview);
        assert!(fresh.permits(&operation, later));
        assert!(!fresh.can_revalidate_review(&reviewed, Target::Os, &operation, later));

        let before = status(Target::Os, now);
        let mut different = fresh.clone();
        different.revision += 1;
        assert!(!different.can_revalidate_review(&before, Target::Os, &operation, later));
        different = fresh.clone();
        different.peer = managed::fake_peer(Target::Os, 2);
        assert!(!different.can_revalidate_review(&before, Target::Os, &operation, later));
        different = fresh;
        different.candidate.value = Some("0.8.2".into());
        assert!(!different.can_revalidate_review(&before, Target::Os, &operation, later));

        let mut model = UpdateState::default();
        model.managed.seed_fixture(Target::Os, before.clone());
        model.preview(Target::Os, &before, operation, now);
        let request = model.preview.as_ref().unwrap().request;
        model.managed.seed_fixture(Target::Os, different);
        model.confirm(request, later, |_| panic!("superseded facts dispatched"));
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::Invalidated));
    }

    #[test]
    fn w13_update_channels_fake_service_switch_and_apply_are_explicit_and_single_use() {
        let now = Instant::now();
        let mut model = UpdateState::default();
        let os = status(Target::Os, now);
        let client = status(Target::Client, now);
        model.managed.seed_fixture(Target::Os, os.clone());
        model.managed.seed_fixture(Target::Client, client.clone());
        let mut observed = Channel::Beta;
        let mut attempts = 0;
        model.preview(Target::Os, &os, Operation::Switch(Channel::Preview), now);
        let request = model.preview.as_ref().unwrap().request;
        assert_eq!(observed, Channel::Beta);
        model.confirm(request, now, |preview| {
            assert_eq!(preview.target, Target::Os);
            let Operation::Switch(channel) = &preview.proposed else { panic!("wrong operation") };
            attempts += 1;
            observed = *channel;
            Resolution::ReadBack
        });
        model.confirm(request, now, |_| panic!("replayed"));
        assert_eq!((observed, attempts), (Channel::Preview, 1));
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::ReadBack));
        assert_eq!(model.status(Target::Client).unwrap().current.value, Some(Channel::Beta));

        model.preview(Target::Client, &client, Operation::Apply("0.8.1-rc1".into()), now);
        let request = model.preview.as_ref().unwrap().request;
        model.confirm(request, now, |preview| {
            assert_eq!(preview.target, Target::Client);
            assert_eq!(preview.proposed, Operation::Apply("0.8.1-rc1".into()));
            Resolution::Refused
        });
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::Refused));
        assert!(model.preview.is_none());
        assert_eq!(model.status(Target::Client).unwrap(), &client);
    }

    #[test]
    fn w13_update_channels_replaced_or_cancelled_preview_cannot_submit() {
        let now = Instant::now();
        let mut model = UpdateState::default();
        let review = status(Target::Os, now);
        model.managed.seed_fixture(Target::Os, review.clone());
        model.preview(Target::Os, &review, Operation::Switch(Channel::Preview), now);
        let first = model.preview.as_ref().unwrap().request;
        model.cancel(first);
        assert!(model.preview.is_none());
        model.preview(Target::Os, &review, Operation::Switch(Channel::Preview), now);
        let second = model.preview.as_ref().unwrap().request;
        assert_ne!(first, second);
        model.confirm(first, now, |_| panic!("superseded confirmation dispatched"));
        assert_eq!(model.preview.as_ref().unwrap().request, second);
        model.confirm(second, now + PREVIEW_MAX_AGE, |_| panic!("expired review dispatched"));
        assert_eq!(model.resolution.as_ref().map(|notice| notice.kind), Some(Resolution::Invalidated));
    }

    #[test]
    fn w53_update_readonly_sources_do_not_offer_submit() {
        let now = Instant::now();
        let state = Shared::default();
        let os = status(Target::Os, now);
        let mut client = status(Target::Client, now);
        client.candidate.value = Some("0.9.2".into());
        lock(&state).managed.seed_fixture(Target::Os, os.clone());
        lock(&state).managed.seed_fixture(Target::Client, client.clone());
        let project = || project_rows(&state, now, RowProjection {
            installed_os: None, steam_channel: Some(SteamClientChannel::Stable),
            os: Some(os.clone()), client: Some(client.clone()), os_epoch: 7, client_epoch: 9,
            os_lookup: Lookup::Ready, client_lookup: Lookup::Ready, retry_os: true, retry_client: true,
            cache: t!("Unknown").into(), cache_control: CacheControl::Unavailable,
            preview: lock(&state).preview.clone(), resolution: None,
        });
        let rows = project();
        for (expected, row) in [(OS_ROW, &rows.beta[0]), (CLIENT_ROW, &rows.maintenance[0])] {
            assert!(matches!(row, Row::Choice { key, value, note, at_start: true, at_end: true, step, .. }
                if key == expected && value == channel_label(Channel::Beta) &&
                    note == updates_read_only() && step.menu.is_none()));
        }
        let compare = format!("{} · {}", channel_label(Channel::Beta), channel_label(Channel::Preview));
        assert!(rows.beta.iter().any(|row| matches!(row, Row::Info { value, .. } if value == &compare)));
        assert!(rows.maintenance.iter().any(|row| matches!(row, Row::Info { value, .. } if value == &compare)));
        assert!(matches!(&rows.updates[0], Row::Button { key, .. } if key == OS_REVIEW_ROW));
        assert!(rows.maintenance.iter().any(|row| matches!(row, Row::Button { key, .. }
            if key == "sys-client-review-release" || key == "sys-client-update-read-retry")));
        for (target, status, version) in [(Target::Os, &os, "0.8.1-rc1"), (Target::Client, &client, "0.9.2")] {
            lock(&state).preview(target, status, Operation::Apply(version.into()), now);
            let request = lock(&state).preview.as_ref().expect("valid preview").request;
            let opened = project();
            let (reviewed, other) = if target == Target::Os {
                (&opened.updates, &opened.maintenance)
            } else {
                (&opened.maintenance, &opened.updates)
            };
            assert!(reviewed.iter().any(|row| matches!(row, Row::Info { value, .. } if value == version)));
            assert!(reviewed.iter().any(|row| matches!(row, Row::Info { value, .. } if value == updates_read_only())));
            assert!(reviewed.iter().any(|row| matches!(row, Row::Button { key, label, .. }
                if key == "sys-update-preview-cancel" && label == t!("Close"))));
            assert!(opened.updates.iter().chain(&opened.beta).chain(&opened.maintenance).all(|row|
                !matches!(row, Row::Button { key, .. } if key == "sys-update-preview-confirm")));
            assert!(!other.iter().any(|row|
                matches!(row, Row::Button { key, .. } if key == "sys-update-preview-cancel")));
            let mut model = lock(&state);
            assert!(!model.cancel(request + 1), "a stale close must not move focus or retire the review");
            assert!(model.cancel(request));
            assert!(model.preview.is_none() && model.resolution.is_none());
            assert_eq!(model.status(Target::Os), Some(&os));
            assert_eq!(model.status(Target::Client), Some(&client));
        }
        assert!(matches!(&project().updates[0], Row::Button { key, .. } if key == OS_REVIEW_ROW));
        assert!(!updates_read_only_for(i18n::Lang::English).is_empty());
        assert!(i18n::Lang::ALL.iter().filter(|lang| **lang != i18n::Lang::English)
            .all(|lang| updates_read_only_for(*lang) != updates_read_only_for(i18n::Lang::English)));
    }

    fn drain_cache_fixture(model: &mut UpdateState, simulated_now: Instant) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while model.pending.is_some() {
            assert!(Instant::now() < deadline, "offline reader never drained");
            model.poll_cache(simulated_now);
            std::thread::yield_now();
        }
    }

    #[test]
    fn w53_aurora_cache_latest_failure_keeps_prior_unverified_result() {
        let t = Instant::now();
        let visit = CacheVisit { page: 3, wake: 7 };
        for prior in [None, Some(CachedComparison::NoNewer), Some(CachedComparison::Candidate("prior".into()))] {
            for age in [Duration::from_secs(1), CACHE_MAX_AGE] {
                let mut model = UpdateState::default();
                model.observe_cache_visit(Some(visit));
                let at = t - age;
                if let Some(prior) = prior.clone() {
                    model.use_cache_control(model.cache_control(), visit, at, || std::thread::Builder::new()
                        .spawn(move || Ok(prior)));
                    drain_cache_fixture(&mut model, at);
                }
                // Consecutive completed errors share only the original successful timestamp.
                for error in [CheckFailure::Missing, CheckFailure::Invalid] {
                    model.use_cache_control(model.cache_control(), visit, t, || std::thread::Builder::new()
                        .spawn(move || Err(error)));
                    drain_cache_fixture(&mut model, t);
                    assert_eq!(model.cache, Some((t, Err(error))));
                    assert!(model.cache_failure.is_none());
                    assert_eq!(model.cache_previous, prior.clone().map(|prior| (at, prior)));
                    let history = prior.is_some() && fresh(t, at, CACHE_MAX_AGE);
                    let value = cache_value(&model, t);
                    assert_eq!(value.lines().next(), Some(cache_read_failure(error)));
                    assert_eq!(value.lines().count(), if history { 2 } else { 1 });
                    if let Some(prior) = &prior {
                        assert_eq!(value.contains(&cache_comparison(prior)), history);
                    }
                    assert_eq!(cache_expiry(&model, t), Some(if history { CACHE_MAX_AGE - age } else { CACHE_MAX_AGE }));
                    if history {
                        assert_eq!(cache_value(&model, at + CACHE_MAX_AGE), cache_read_failure(error));
                    }
                    assert!(!cache_value(&model, t + CACHE_MAX_AGE).contains("prior"));
                    assert!(model.status(Target::Os).is_none() && model.status(Target::Client).is_none());
                }
                model.use_cache_control(model.cache_control(), visit, t, || std::thread::Builder::new()
                    .spawn(|| Ok(CachedComparison::Candidate("replacement".into()))));
                drain_cache_fixture(&mut model, t);
                assert!(model.cache_previous.is_none());
                assert_eq!(cache_value(&model, t), cache_comparison(&CachedComparison::Candidate("replacement".into())));
            }
        }
        for previous in [None, Some(CachedComparison::NoNewer), Some(CachedComparison::Candidate("prior".into()))] {
            for age in [Duration::from_secs(1), CACHE_MAX_AGE] {
                for failure in [CacheFailure::Timeout, CacheFailure::Refused] {
                    let mut model = UpdateState::default();
                    model.observe_cache_visit(Some(visit));
                    let stamp = t - age;
                    model.cache = previous.clone().map(|old| (stamp, Ok(old)));
                    let old_cache = model.cache.clone();
                    let (release, blocked) = mpsc::channel::<CacheResult>();
                    let action = model.cache_control();
                    model.use_cache_control(action, visit, t, || match failure {
                        CacheFailure::Timeout => std::thread::Builder::new().spawn(move || blocked.recv().unwrap()),
                        CacheFailure::Refused => Err(std::io::Error::other("fixture refused thread")),
                    });
                    let when = t + TIMEOUT;
                    model.poll_cache(when);
                    let value = cache_value(&model, when);
                    assert_eq!(model.cache_failure, Some((visit, 1, failure)));
                    assert_eq!(model.cache, old_cache, "failure never renews or replaces prior data");
                    if failure == CacheFailure::Timeout {
                        assert!(value.starts_with(cache_timeout_note()));
                        assert_eq!(model.cache_control(), CacheControl::Draining);
                        release.send(Ok(CachedComparison::Candidate("late".into()))).unwrap();
                        drain_cache_fixture(&mut model, when);
                        assert_eq!(value, cache_value(&model, when));
                    } else {
                        assert!(!value.is_empty() && value != t!("Unknown") && !value.starts_with(cache_timeout_note()));
                    }
                    let has_prior = previous.is_some() && fresh(when, stamp, CACHE_MAX_AGE);
                    assert_eq!(value.lines().count(), if has_prior { 2 } else { 1 });
                    if let Some(prior) = &previous {
                        assert_eq!(value.contains(&cache_comparison(prior)), has_prior);
                    }
                    assert_eq!(cache_value(&model, stamp + CACHE_MAX_AGE).lines().count(), 1);
                    assert!(!value.contains("late") && model.status(Target::Os).is_none()
                        && model.status(Target::Client).is_none());

                    let (release, blocked) = mpsc::channel::<CacheResult>();
                    model.use_cache_control(model.cache_control(), visit, when, || std::thread::Builder::new()
                        .spawn(move || blocked.recv().unwrap()));
                    assert!(model.cache_failure.is_none(), "next explicit attempt retires failure");
                    model.use_cache_control(model.cache_control(), visit, when, || panic!("cancel cannot spawn"));
                    release.send(Ok(CachedComparison::Candidate("cancelled".into()))).unwrap();
                    drain_cache_fixture(&mut model, when);
                    assert!(model.cache_failure.is_none() && model.cache == old_cache);
                    model.use_cache_control(model.cache_control(), visit, when, || std::thread::Builder::new()
                        .spawn(|| Ok(CachedComparison::Candidate("recovered".into()))));
                    drain_cache_fixture(&mut model, when);
                    assert_eq!(cache_value(&model, when), cache_comparison(&CachedComparison::Candidate("recovered".into())));
                    for next in [Some(CacheVisit { wake: 8, ..visit }), None] {
                        model.observe_cache_visit(Some(visit));
                        model.use_cache_control(model.cache_control(), visit, when, || Err(std::io::Error::other("fixture")));
                        assert!(model.cache_failure.is_some());
                        model.observe_cache_visit(next);
                        assert!(model.cache_failure.is_none() && model.cache.is_none() && model.cache_previous.is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn w53_aurora_cache_cancel_timeout_and_route_return_keep_one_reader() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let start = Instant::now();
        let visit = CacheVisit { page: 41, wake: 8 };
        for (mode, completed_error) in ["cancel", "timeout", "leave", "wake"]
            .into_iter().flat_map(|mode| [false, true].map(|error| (mode, error)))
        {
            let mut model = UpdateState::default();
            let starts = Arc::new(AtomicUsize::new(0));
            let (began, begun) = mpsc::sync_channel(0);
            let (release, gate) = mpsc::channel();
            let old = start - Duration::from_secs(1);
            model.observe_cache_visit(Some(visit));
            model.cache = Some((old, Ok(CachedComparison::Candidate("previous-version".into()))));
            if completed_error {
                model.use_cache_control(model.cache_control(), visit, old, || std::thread::Builder::new()
                    .spawn(|| Err(CheckFailure::Invalid)));
                drain_cache_fixture(&mut model, old);
            }
            let first = model.cache_control();
            let seen_starts = starts.clone();
            model.use_cache_control(first, visit, start, || std::thread::Builder::new().spawn(move || {
                seen_starts.fetch_add(1, Ordering::SeqCst);
                began.send(()).unwrap();
                gate.recv().unwrap_or(Err(CheckFailure::Missing))
            }));
            begun.recv_timeout(Duration::from_secs(2)).expect("reader actually entered its gate");
            let cancel = model.cache_control();
            let now = if mode == "timeout" { start + TIMEOUT } else { start + Duration::from_millis(1) };
            let current = match mode {
                "cancel" => {
                    model.use_cache_control(cancel, visit, now, || panic!("Cancel must never start a job"));
                    visit
                }
                "timeout" => {
                    model.poll_cache(now);
                    visit
                }
                "leave" => {
                    model.suspend_managed();
                    let returned = CacheVisit { page: visit.page + 2, ..visit };
                    model.observe_cache_visit(Some(returned));
                    returned
                }
                "wake" => {
                    let woke = CacheVisit { wake: visit.wake + 1, ..visit };
                    model.observe_cache_visit(Some(woke));
                    woke
                }
                _ => unreachable!(),
            };
            assert_eq!(model.cache_control(), CacheControl::Draining);
            assert_eq!(cache_value(&model, now).contains("previous-version"), current == visit);
            assert!(!cache_value(&model, old + CACHE_MAX_AGE).contains("previous-version"));
            let no_read = || panic!("draining, or an obsolete action, must not start a second job");
            for _ in 0..4 {
                model.use_cache_control(first, current, now, no_read);
                model.use_cache_control(cancel, current, now, no_read);
                model.use_cache_control(CacheControl::Draining, current, now, no_read);
                model.poll_cache(now);
            }
            let read_never = || panic!("constructing the row is not a read");
            let row = cache_action(Shared::default(), model.cache_control(), read_never);
            assert!(matches!(&row, Row::Choice { key, note, at_start: true, at_end: true, step, .. }
                if key == "sys-update-cache-check" && note == cache_draining_note() && step.menu.is_none()));
            assert_eq!(starts.load(Ordering::SeqCst), 1);
            release.send(Ok(CachedComparison::Candidate("stale-job".into()))).unwrap();
            drain_cache_fixture(&mut model, now);
            assert!(!cache_value(&model, now).contains("stale-job"));
            assert_eq!(starts.load(Ordering::SeqCst), 1, "drain must not silently retry");
            assert_eq!(model.cache.as_ref().map(|(seen, _)| *seen), (current == visit).then_some(old));
            assert_eq!(model.cache_previous.as_ref().map(|(seen, _)| *seen),
                (completed_error && current == visit).then_some(old));
            if completed_error && mode == "cancel" {
                assert_eq!(cache_value(&model, now).lines().next(), Some(cache_read_failure(CheckFailure::Invalid)));
            }
            let check = model.cache_control();
            let expected_seen = if completed_error { 2 } else { 1 };
            assert!(matches!(check, CacheControl::Check { visit, seen } if visit == current && seen == expected_seen));
            assert!(matches!(cache_action(Shared::default(), check, read_never), Row::Button { key, .. }
                if key == "sys-update-cache-check"));
            model.use_cache_control(check, current, now, || std::thread::Builder::new().spawn(move || {
                starts.fetch_add(1, Ordering::SeqCst);
                Ok(CachedComparison::Candidate("current-job".into()))
            }));
            drain_cache_fixture(&mut model, now);
            assert!(cache_value(&model, now).contains("current-job"));
            assert!(model.status(Target::Client).is_none(), "cache is never release authority");
            assert!(model.cache_previous.is_none());
        }
    }

    #[test]
    fn w13_update_channels_cache_is_never_a_release_provider_and_late_response_is_discarded() {
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        let mut model = UpdateState::default();
        let visit = CacheVisit { page: 1, wake: 1 };
        model.observe_cache_visit(Some(visit));
        model.use_cache_control(model.cache_control(), visit, now, ||
            std::thread::Builder::new().spawn(move || rx.recv().expect("fixture reply")));
        model.poll_cache(now + TIMEOUT);
        assert_eq!(model.cache_control(), CacheControl::Draining);
        tx.send(Ok(CachedComparison::Candidate("0.9.1".into()))).expect("retired reader still owns the slot");
        drain_cache_fixture(&mut model, now + TIMEOUT);
        assert!(model.cache.is_none());
        assert_eq!(cache_value(&model, now + TIMEOUT), cache_timeout_note());
        model.cache = Some((now, Ok(CachedComparison::Candidate("0.9.1".into()))));
        assert!(model.status(Target::Client).is_none());
        assert!(!cache_value(&model, now + CACHE_MAX_AGE).contains("0.9.1"));
    }

    #[test]
    fn w13_update_channels_unavailable_control_keeps_shape_row_without_fake_entries() {
        let shared = Shared::default();
        let row = channel_row(&shared, Target::Os, 0, None, Lookup::NoOsAdapter, Instant::now(), None);
        assert!(matches!(row, Row::Choice { key, at_start: true, at_end: true, step, .. }
            if key == OS_ROW && step.menu.is_none()));
        let row = channel_row(&shared, Target::Client, 0, None, Lookup::ManualArchive, Instant::now(), None);
        assert!(matches!(row, Row::Choice { key, at_start: true, at_end: true, step, .. }
            if key == CLIENT_ROW && step.menu.is_none()));
        assert!(matches!(steam_client_channel_row(None), Row::Choice { key, at_start: true, at_end: true, step, .. }
            if key == "sys-steam-update-channel" && step.menu.is_none()));
    }

    #[test]
    fn w48_update_channel_menu_keeps_equivalent_reread_but_retires_replaced_catalog() {
        let now = Instant::now();
        let original = status(Target::Os, now);
        let mut presented = PresentedCatalog::default();
        presented.observe(Some(&original));
        let epoch = presented.epoch;
        let mut changed = original.clone();
        changed.current.seen += Duration::from_secs(1);
        presented.observe(Some(&changed));
        assert_eq!(presented.epoch, epoch);
        changed.revision += 1;
        presented.observe(Some(&changed)); // same menu labels and selected option
        assert_ne!(presented.epoch, epoch);
        let replacement = presented.epoch;
        presented.observe(None);
        presented.observe(Some(&changed)); // recovery cannot revive the old menu
        assert_ne!(presented.epoch, replacement);
    }

    #[test]
    fn m46a_os_channel_reorder_disconnect_and_recovery_never_retargets_open_review() {
        use managed::{Contact, ReadPort, Readback, Ticket};

        struct Port {
            online: bool,
            read: Option<Ticket>,
            reply: Option<Readback>,
        }
        impl ReadPort for Port {
            fn contact(&self, target: Target) -> Contact {
                match target {
                    Target::Os if self.online => Contact::Bound(managed::fake_peer(target, 1)),
                    Target::Os => Contact::Unavailable(Lookup::ProviderGone),
                    Target::Client => Contact::Unavailable(Lookup::ManualArchive),
                }
            }
            fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
                assert_eq!(ticket.target, Target::Os);
                assert!(self.read.replace(ticket).is_none(), "one outstanding read");
                Ok(())
            }
            fn take_readback(&mut self, target: Target) -> Option<Readback> {
                if target == Target::Os { self.reply.take() } else { None }
            }
        }

        let shared = Shared::default();
        let installed = InstalledOs { version: "installed-fixture".into(), image: None, cached_hint: None };
        let project = |now, writer: Option<UpdateWriter>, installed_os| {
            let model = lock(&shared);
            let rows = RowProjection {
                installed_os, steam_channel: None,
                os: model.status(Target::Os).cloned(), client: None,
                os_epoch: model.catalog_epoch(Target::Os), client_epoch: 0,
                os_lookup: model.lookup(Target::Os), client_lookup: Lookup::ManualArchive,
                retry_os: false, retry_client: false,
                cache: "unverified-fixture".into(), cache_control: CacheControl::Unavailable,
                preview: model.preview.clone(), resolution: model.resolution.clone(),
            };
            match writer {
                Some(writer) => project_rows_with_writer(&shared, now, rows, Some(writer)),
                None => project_rows(&shared, now, rows),
            }
        };
        let frame = |port: &mut Port, now| {
            let mut model = lock(&shared);
            model.managed.drive_fixture(port, now);
            model.sync_catalogs();
            model.poll(now);
        };
        let reply = |ticket: Ticket, now, revision, reordered, candidate: Option<&str>| {
            let mut receipt = status(Target::Os, now);
            receipt.peer = ticket.peer.clone();
            receipt.revision = revision;
            receipt.expires = ticket.issued + CACHE_MAX_AGE;
            receipt.allowed.value = if reordered {
                vec![Channel::Stable, Channel::Beta, Channel::Preview]
            } else {
                vec![Channel::Beta, Channel::Preview, Channel::Stable]
            };
            receipt.candidate.value = candidate.map(str::to_owned);
            Readback::Snapshot { ticket, status: receipt }
        };
        let menu = |rows: &UpdateRows| {
            let Row::Choice { value, step, .. } = &rows.beta[0] else { panic!("OS channel row") };
            let options = step.menu.as_ref().expect("fixture writer with fresh catalog");
            (value.clone(), options.entries.clone(), options.selected)
        };
        let no_submit = |_: &Preview| -> Resolution { panic!("unconfirmed operation submitted") };
        let mut port = Port { online: true, read: None, reply: None };
        let start = Instant::now();
        frame(&mut port, start);
        let first_read = port.read.take().expect("initial read");
        port.reply = Some(reply(first_read, start, 1, false, Some("0.8.1-rc1")));
        frame(&mut port, start);
        let first = project(start, Some(no_submit), Some(installed.clone()));
        let (value, old_entries, selected) = menu(&first);
        assert_eq!((value.as_str(), selected), (channel_label(Channel::Beta), Some(0)));
        assert!(old_entries[1].0.ends_with(":Preview"));
        assert_eq!(first.installed_os_version.as_deref(), Some("installed-fixture"));
        assert!(matches!(&first.updates[1], Row::Info { label, value }
            if label == os_available_update_label() && value == "0.8.1-rc1"));

        let old_reviewed = lock(&shared).status(Target::Os).unwrap().clone();
        lock(&shared).preview(Target::Os, &old_reviewed, Operation::Switch(Channel::Preview), start);
        let old_review = lock(&shared).preview.as_ref().unwrap().request;
        let refresh = start + Duration::from_secs(20);
        frame(&mut port, refresh);
        let pending = project(refresh, Some(no_submit), Some(installed.clone()));
        assert!(matches!(&pending.beta[0], Row::Choice { step, .. } if step.menu.is_none()));
        assert!(!pending.beta.iter().any(|row| matches!(row, Row::Button { key, .. } if key == "sys-update-preview-confirm")));
        let reordered_read = port.read.take().expect("refresh read");
        port.reply = Some(reply(reordered_read.clone(), refresh, 2, true, None));
        frame(&mut port, refresh);
        let replaced = project(refresh, Some(no_submit), None);
        let (value, new_entries, selected) = menu(&replaced);
        assert_eq!((value.as_str(), selected), (channel_label(Channel::Beta), Some(1)));
        assert!(new_entries[2].0.ends_with(":Preview"));
        assert!(new_entries.iter().all(|(key, _)| !old_entries.iter().any(|(old, _)| old == key)));
        assert!(replaced.installed_os_version.is_none());
        assert!(matches!(&replaced.updates[1], Row::Info { value, .. } if value == no_verified_candidate()));
        {
            let mut model = lock(&shared);
            model.confirm(old_review, refresh, no_submit);
            model.preview(Target::Os, &old_reviewed, Operation::Switch(Channel::Preview), refresh);
            assert!(model.preview.is_none(), "old menu/review cannot retarget its index");
        }

        let offline = refresh + Duration::from_secs(1);
        port.online = false;
        frame(&mut port, offline);
        let missing = project(offline, Some(no_submit), Some(installed.clone()));
        assert!(matches!(&missing.beta[0], Row::Choice { value, step, .. }
            if value == channel_label(Channel::Unknown) && step.menu.is_none()));
        assert_eq!(missing.installed_os_version.as_deref(), Some("installed-fixture"));
        assert!(matches!(&missing.updates[1], Row::Info { value, .. }
            if value == os_lookup_note(Lookup::ProviderGone)));

        let recover = offline + Duration::from_secs(1);
        port.online = true;
        frame(&mut port, recover);
        let recover_read = port.read.take().expect("fresh post-offline read");
        port.reply = Some(Readback::Denied { ticket: reordered_read });
        frame(&mut port, recover);
        assert!(matches!(&project(recover, Some(no_submit), None).beta[0],
            Row::Choice { step, .. } if step.menu.is_none()));
        assert_eq!(lock(&shared).lookup(Target::Os), Lookup::Checking);

        port.reply = Some(reply(recover_read, recover, 3, true, Some("0.8.2")));
        frame(&mut port, recover);
        let recovered = project(recover, Some(no_submit), None);
        let (_, newest_entries, selected) = menu(&recovered);
        assert_eq!(selected, Some(1));
        assert!(newest_entries.iter().all(|(key, _)| !new_entries.iter().any(|(old, _)| old == key)));
        assert!(matches!(&recovered.updates[1], Row::Info { value, .. } if value == "0.8.2"));
        let native = project(recover, None, None);
        assert!(matches!(&native.beta[0], Row::Choice { value, step, .. }
            if value == channel_label(Channel::Beta) && step.menu.is_none()));

        let current = lock(&shared).status(Target::Os).unwrap().clone();
        let mut model = lock(&shared);
        model.preview(Target::Os, &current, Operation::Switch(Channel::Preview), recover);
        let request = model.preview.as_ref().unwrap().request;
        assert!(request > old_review);
        assert!(model.cancel(request), "exit without confirmation");
        model.confirm(request, recover, no_submit);
        assert!(model.preview.is_none() && model.resolution.is_none());
        assert_eq!(model.status(Target::Os).unwrap().current(recover), Some(Channel::Beta));
    }

    #[test]
    fn m49l_channel_pick_projects_only_current_version_through_cancel_and_return() {
        use managed::{Contact, ReadPort, Readback, Ticket};

        #[derive(Default)]
        struct Port {
            issued: Option<Ticket>,
            reply: Option<Readback>,
        }
        impl ReadPort for Port {
            fn contact(&self, target: Target) -> Contact {
                match target {
                    Target::Os => Contact::Bound(managed::fake_peer(target, 1)),
                    Target::Client => Contact::Unavailable(Lookup::ManualArchive),
                }
            }
            fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
                assert!(self.issued.replace(ticket).is_none());
                Ok(())
            }
            fn take_readback(&mut self, target: Target) -> Option<Readback> {
                if target == Target::Os { self.reply.take() } else { None }
            }
        }
        let reply = |ticket: Ticket, now, revision, channel, version: &str| {
            let mut receipt = status(Target::Os, now);
            receipt.peer = ticket.peer.clone();
            receipt.expires = ticket.issued + CACHE_MAX_AGE;
            receipt.revision = revision;
            receipt.current.value = Some(channel);
            receipt.allowed.value = vec![Channel::Stable, Channel::Beta, Channel::Preview];
            receipt.candidate.value = Some(version.to_owned());
            Readback::Snapshot { ticket, status: receipt }
        };
        let value_present = |rows: &UpdateRows, expected: &str| {
            rows.updates.iter().chain(&rows.beta).chain(&rows.maintenance).any(|row|
                matches!(row, Row::Info { value, .. } if value == expected))
        };
        let no_confirm = |rows: &UpdateRows| {
            assert!(!rows.updates.iter().chain(&rows.beta).chain(&rows.maintenance).any(|row|
                matches!(row, Row::Button { key, .. } if key == "sys-update-preview-confirm")));
        };
        let no_submit = |_: &Preview| -> Resolution { panic!("an old review must never submit") };

        for leave in [false, true] {
            let shared = Shared::default();
            let mut port = Port::default();
            let now = Instant::now();
            let visit = CacheVisit { page: 70, wake: 1 };
            let frame = |port: &mut Port, now| {
                let mut model = lock(&shared);
                model.managed.drive_fixture(port, now);
                model.sync_catalogs();
                model.poll(now);
            };
            let rows = |now| {
                let model = lock(&shared);
                project_rows_with_writer(&shared, now, RowProjection {
                    installed_os: None, steam_channel: None,
                    os: model.status(Target::Os).cloned(), client: None,
                    os_epoch: model.catalog_epoch(Target::Os), client_epoch: 0,
                    os_lookup: model.lookup(Target::Os), client_lookup: Lookup::ManualArchive,
                    retry_os: false, retry_client: false,
                    cache: "unverified-other-version".into(), cache_control: CacheControl::Unavailable,
                    preview: model.preview.clone(), resolution: model.resolution.clone(),
                }, Some(no_submit))
            };

            lock(&shared).observe_rows_visit(Some(visit), 100);
            frame(&mut port, now);
            port.reply = Some(reply(port.issued.take().unwrap(), now, 1, Channel::Stable, "44.1-old"));
            frame(&mut port, now);
            let (first, first_epoch, old_request) = {
                let mut model = lock(&shared);
                let first = model.status(Target::Os).unwrap().clone();
                model.preview(Target::Os, &first, Operation::Apply("44.1-old".into()), now);
                (first, model.catalog_epoch(Target::Os), model.preview.as_ref().unwrap().request)
            };
            assert!(value_present(&rows(now), "44.1-old"));

            let mid = now + Duration::from_secs(20);
            frame(&mut port, mid);
            let old_read = port.issued.take().unwrap();
            let checking = rows(mid);
            assert!(!value_present(&checking, "44.1-old"),
                "periodic recheck may retain facts internally but must hide its old summary and proposal");
            no_confirm(&checking);
            if leave {
                lock(&shared).observe_rows_visit(Some(CacheVisit { page: visit.page + 1, ..visit }), 101);
            } else {
                assert!(lock(&shared).cancel(old_request));
                port.reply = Some(reply(old_read.clone(), mid, 2, Channel::Preview, "44.2-middle"));
                frame(&mut port, mid);
                assert!(value_present(&rows(mid), "44.2-middle"));
            }

            let current_time = if leave { mid + Duration::from_millis(1) } else { mid + Duration::from_secs(20) };
            frame(&mut port, current_time);
            let current_read = port.issued.take().unwrap();
            assert_ne!(current_read, old_read);
            port.reply = Some(reply(old_read.clone(), current_time, 99, Channel::Preview, "44.9-retired"));
            frame(&mut port, current_time);
            let awaiting = rows(current_time);
            for retired in ["44.1-old", "44.2-middle", "44.9-retired"] {
                assert!(!value_present(&awaiting, retired));
            }
            no_confirm(&awaiting);

            // Same displayed channel as the original, but new catalog, version and visit/read.
            port.reply = Some(reply(current_read, current_time, 3, Channel::Stable, "45.0-current"));
            frame(&mut port, current_time);
            let new_request = {
                let mut model = lock(&shared);
                let current = model.status(Target::Os).unwrap().clone();
                assert_ne!(model.catalog_epoch(Target::Os), first_epoch);
                model.preview(Target::Os, &first, Operation::Switch(Channel::Beta), current_time);
                assert!(model.preview.is_none(), "same displayed channel does not restore retired review");
                model.preview(Target::Os, &current, Operation::Switch(Channel::Beta), current_time);
                let req = model.preview.as_ref().unwrap().request;
                assert!(req > old_request);
                assert!(!model.cancel(old_request));
                model.confirm(old_request, current_time, no_submit);
                req
            };
            port.reply = Some(Readback::Denied { ticket: old_read });
            frame(&mut port, current_time);
            let current = rows(current_time);
            assert!(matches!(&current.beta[0], Row::Choice { key, value, step, .. }
                if key == OS_ROW && value == channel_label(Channel::Stable)
                    && step.menu.as_ref().and_then(|menu| menu.selected) == Some(0)));
            assert_eq!(lock(&shared).preview.as_ref().unwrap().request, new_request);
            assert!(matches!(&current.updates[1], Row::Info { value, .. } if value == "45.0-current"));
            for retired in ["44.1-old", "44.2-middle", "44.9-retired"] {
                assert!(!value_present(&current, retired));
            }
        }
    }

    #[test]
    fn w48_update_notice_is_target_channel_scoped_and_retires_on_leave() {
        let now = Instant::now();
        let status = status(Target::Os, now);
        let mut model = UpdateState::default();
        model.managed.seed_fixture(Target::Os, status.clone());
        model.preview(Target::Os, &status, Operation::Switch(Channel::Preview), now);
        let request = model.preview.as_ref().unwrap().request;
        model.confirm(request, now, |_| Resolution::Refused);
        let note = model.resolution.as_ref().unwrap();
        assert_eq!((note.target, note.channel), (Target::Os, Channel::Beta));
        assert!(note.switching_channel);
        model.poll(now + NOTICE_MAX_AGE);
        assert!(model.resolution.is_none());
        model.preview(Target::Os, &status, Operation::Switch(Channel::Preview), now);
        let request = model.preview.as_ref().unwrap().request;
        model.confirm(request, now, |_| Resolution::Refused);
        model.suspend_managed();
        assert!(model.resolution.is_none() && model.preview.is_none() && model.cache.is_none());
    }

    #[test]
    fn m29d_channel_dropdown_is_concise_and_distinguishes_booted_image_from_verified_choices() {
        let now = Instant::now();
        let state = Shared::default();
        let installed = InstalledOs {
            version: "44 · 20261211.61f7c3c".into(),
            cached_hint: None,
            image: Some(providers::InstalledImage {
                tag: "testing".into(),
                reference: "ghcr.io/armada-os/armada:testing".into(),
            }),
        };

        // 1. Unverified booted image: right dropdown carries only the short tag,
        // left subtitle marks booted-image provenance, and refresh/retry controls stay concise.
        let unverified = project_rows_with_writer(&state, now, RowProjection {
            installed_os: Some(installed.clone()), steam_channel: None,
            os: None, client: None, os_epoch: 1, client_epoch: 1,
            os_lookup: Lookup::NoOsAdapter, client_lookup: Lookup::ManualArchive,
            retry_os: true, retry_client: true, cache: t!("Unknown").into(),
            cache_control: CacheControl::Unavailable, preview: None, resolution: None,
        }, Some(fixture_writer));
        assert!(matches!(&unverified.updates[0], Row::Button { key, label, .. }
            if key == OS_CHECK_ROW && label == t!("Check for updates")));
        assert!(matches!(&unverified.beta[0], Row::Choice { key, value, note, at_start: true, at_end: true, step, .. }
            if key == OS_ROW && value == "testing" && !value.contains(':')
                && note == booted_os_image_channel_note() && step.menu.is_none()));
        assert!(matches!(&unverified.maintenance[0], Row::Choice { key, value, note, at_start: true, at_end: true, step, .. }
            if key == CLIENT_ROW && value == channel_label(Channel::Unknown)
                && note == lookup_note(Lookup::ManualArchive) && step.menu.is_none()));
        assert!(unverified.maintenance.iter().any(|row| matches!(row, Row::Button { key, label, .. }
            if key == "sys-client-update-read-retry" && label.ends_with(t!("Retry")))));

        // 2. Verified managed catalog: selectable dropdown with empty note, clearly distinct from booted image.
        let os = status(Target::Os, now);
        let client = status(Target::Client, now);
        let verified = project_rows_with_writer(&state, now, RowProjection {
            installed_os: Some(installed), steam_channel: Some(SteamClientChannel::Stable),
            os: Some(os), client: Some(client), os_epoch: 2, client_epoch: 2,
            os_lookup: Lookup::Ready, client_lookup: Lookup::Ready,
            retry_os: true, retry_client: true, cache: t!("Unknown").into(),
            cache_control: CacheControl::Unavailable, preview: None, resolution: None,
        }, Some(fixture_writer));
        assert!(matches!(&verified.beta[0], Row::Choice { key, value, note, at_start: false, at_end: false, step, .. }
            if key == OS_ROW && value == channel_label(Channel::Beta) && note.is_empty() && step.menu.is_some()));
        assert!(matches!(&verified.maintenance[0], Row::Choice { key, value, note, at_start: false, at_end: false, step, .. }
            if key == CLIENT_ROW && value == channel_label(Channel::Beta) && note.is_empty() && step.menu.is_some()));

        // 3. All 5 languages keep concise, non-technical, distinct client status notes and booted-image note.
        let phases = [
            Lookup::ManualArchive, Lookup::MissingTrust, Lookup::ProviderGone,
            Lookup::Checking, Lookup::WaitingForReader, Lookup::Refused,
            Lookup::TimedOut, Lookup::Invalid, Lookup::Expired,
        ];
        let forbidden = [
            "Managed read", "Manual archive", "verification key", "deployment provider",
            "受管", "回执", "公钥", "部署提供者", "手动归档",
        ];
        for lang in i18n::Lang::ALL {
            let notes = phases.map(|phase| client_lookup_note_for(lang, phase));
            assert!(notes.iter().all(|note| !note.is_empty()));
            assert_eq!(notes.iter().collect::<std::collections::BTreeSet<_>>().len(), notes.len());
            for note in notes {
                assert!(forbidden.iter().all(|term| !note.contains(term)), "technical jargon leaked: {note}");
            }
            let booted = booted_os_image_channel_note_for(lang);
            assert!(!booted.is_empty());
            if lang != i18n::Lang::English {
                assert!(notes.iter().zip(phases).all(|(note, phase)| *note != client_lookup_note_for(i18n::Lang::English, phase)));
                assert_ne!(booted, booted_os_image_channel_note_for(i18n::Lang::English));
            }
        }
    }
}
