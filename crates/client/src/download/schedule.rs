//! Uncommitted native automatic admission, separate from admitted workers.
use super::{InstallRequest, LocalClockTime, ThrottlePolicy, auto_guard::Release};
use model::SteamId;
use std::{path::{Path, PathBuf}, sync::{Arc, Weak}};
#[path = "deferred_time.rs"]
mod deferred_time;

fn valid(time: LocalClockTime) -> bool { time.hour < 24 && time.minute < 60 }

/// Poll a resident admitted queue only when its actual actor is idle and current.
/// Neither a deferred offer nor a held/manual/sleep-paused worker counts as a row.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn idle_admitted_wake(online_owner: bool, idle: bool, queue_ready: bool, queued: bool) -> bool {
    online_owner && idle && queue_ready && queued
}

/// The settings adapter uses None for an inactive window. Malformed or
/// equal active endpoints and unavailable wall time cannot grant admission.
pub(crate) fn allows(policy: &ThrottlePolicy, now: impl FnOnce() -> Option<LocalClockTime>) -> bool {
    if !policy.auto_updates_enabled { return false; }
    let Some(window) = policy.allowed_window else { return true; };
    valid(window.start) && valid(window.end) && window.start != window.end
        && now().is_some_and(|clock| valid(clock) && window.contains(clock))
}

pub(crate) fn admit<T>(
    policy: &ThrottlePolicy, now: impl FnOnce() -> Option<LocalClockTime>,
    write: impl FnOnce() -> T,
) -> Option<T> {
    allows(policy, now).then(write)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn local_now() -> Option<LocalClockTime> {
    refresh_local_zone()?;
    let local = local_parts(unix_now()?)?;
    if !(0..24).contains(&local.tm_hour) || !(0..60).contains(&local.tm_min) { return None; }
    Some(LocalClockTime { hour: local.tm_hour as u8, minute: local.tm_min as u8 })
}

// Refresh only the process's read cache, just as the native civil-time
// readback does. No setenv, timedate1, device time writes, or scheduling I/O.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn refresh_local_zone() -> Option<()> {
    unsafe extern "C" { fn tzset(); }
    if std::env::var_os("TZ").is_none() && std::fs::metadata("/etc/localtime").is_err() {
        return None;
    }
    // SAFETY: tzset has no arguments and refreshes libc's own local rules.
    // We neither mutate the environment nor write the timezone configuration.
    unsafe { tzset(); }
    Some(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn unix_now() -> Option<i64> {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs().try_into().ok()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn local_parts(unix: i64) -> Option<libc::tm> {
    let unix = libc::time_t::try_from(unix).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // POSIX writes a local tm into this stack buffer, or returns null.
    let local = unsafe {
        if libc::localtime_r(&unix, tm.as_mut_ptr()).is_null() { return None; }
        tm.assume_init()
    };
    Some(local)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn offset_at(unix: i64) -> Option<i32> { local_parts(unix)?.tm_gmtoff.try_into().ok() }

// Preserve the exact offset (and seconds when supplied), since a repeated
// local hour can have two separate real deadlines. Never parse this label
// back to a UTC timestamp or use it as an admission input.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn planned_local_label(date: (i32, i32, i32), clock: (i32, i32, i32), offset: i32) -> Option<String> {
    let (year, month, day) = date;
    let (hour, minute, second) = clock;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day)
        || !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second)
        || !(-86_400..86_400).contains(&offset) {
        return None;
    }
    let time = if second == 0 { format!("{hour:02}:{minute:02}") }
        else { format!("{hour:02}:{minute:02}:{second:02}") };
    let sign = if offset < 0 { '-' } else { '+' };
    let magnitude = offset.unsigned_abs();
    let hours = magnitude / 3600;
    let minutes = magnitude % 3600 / 60;
    let seconds = magnitude % 60;
    let zone = if seconds == 0 { format!("UTC{sign}{hours:02}:{minutes:02}") }
        else { format!("UTC{sign}{hours:02}:{minutes:02}:{seconds:02}") };
    Some(format!("{year:04}-{month:02}-{day:02} {time} ({zone})"))
}

fn plan_window(policy: &ThrottlePolicy) -> Option<(u16, u16)> {
    let w = policy.allowed_window?;
    (policy.auto_updates_enabled && valid(w.start) && valid(w.end) && w.start != w.end)
        .then(|| (w.start.minutes_since_midnight(), w.end.minutes_since_midnight()))
}

/// A precommit refusal may reserve just the next actual window. Neither a
/// restored clock, preference edit, later day nor a second refusal can mint
/// a new reservation for an already-spent reconnect attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldReopening {
    revision: u64,
    refused_at: i64,
    opening: deferred_time::Opening,
    closing: deferred_time::Opening,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldReopeningPhase { Waiting, Open, Expired }

impl HeldReopening {
    pub(crate) fn next(policy: &ThrottlePolicy, revision: u64, now: i64,
        offset_at: impl Fn(i64) -> Option<i32>) -> Option<Self> {
        let window = plan_window(policy)?;
        let opening = deferred_time::Opening::next(now, window, &offset_at)?;
        let closing = deferred_time::Opening::next(opening.unix, (window.1, window.0), &offset_at)?;
        Some(Self { revision, refused_at: now, opening, closing })
    }

    pub(crate) fn phase(self, policy: &ThrottlePolicy, revision: u64, now: i64,
        offset_at: impl Fn(i64) -> Option<i32>) -> HeldReopeningPhase {
        use HeldReopeningPhase::*;
        let Some(window) = plan_window(policy).filter(|_| revision == self.revision) else { return Expired };
        if now < self.refused_at || now >= self.closing.unix { return Expired; }
        if now < self.opening.unix && self.opening.current(now, window, &offset_at) { return Waiting; }
        // Re-derive as a comparison only, never extend the original interval.
        // This also covers an offset transition during the original closed or
        // open interval, where Opening::current alone intentionally expires
        // a deferred discovery booking at the changed offset.
        if deferred_time::Opening::next(self.refused_at, window, &offset_at) != Some(self.opening)
            || deferred_time::Opening::next(self.opening.unix, (window.1, window.0), &offset_at) != Some(self.closing) {
            return Expired;
        }
        let Some(offset) = offset_at(now).filter(|o| (-86_400..86_400).contains(o)) else { return Expired };
        let Some(seconds) = now.checked_add(i64::from(offset)).map(|s| s.rem_euclid(86_400)) else { return Expired };
        let clock = LocalClockTime::new((seconds / 3600) as u8, ((seconds / 60) % 60) as u8);
        match (now < self.opening.unix, allows(policy, || Some(clock))) {
            (true, false) => Waiting,
            (false, true) => Open,
            _ => Expired,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn current_phase(self) -> HeldReopeningPhase {
        let (policy, revision) = super::automatic_plan_policy();
        refresh_local_zone().and_then(|()| unix_now())
            .map_or(HeldReopeningPhase::Expired, |now| self.phase(&policy, revision, now, offset_at))
    }
}

// A single civil-time witness is used for both the admission decision and
// the reservation. Callers keep the existing policy read lock through write.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn reconnect_admission_at<T>(
    policy: &ThrottlePolicy, revision: u64, reopening: Option<HeldReopening>,
    now: Option<i64>, offset_at: impl Fn(i64) -> Option<i32>, write: impl FnOnce() -> T,
) -> Result<T, crate::HeldReconnectOutcome> {
    use crate::HeldReconnectOutcome as Outcome;
    if !policy.auto_updates_enabled { return Err(Outcome::Settled); }
    if let Some(reopening) = reopening {
        return if now.is_some_and(|now| reopening.phase(policy, revision, now, &offset_at) == HeldReopeningPhase::Open) {
            Ok(write())
        } else { Err(Outcome::Settled) };
    }
    if policy.allowed_window.is_none() { return Ok(write()); }
    let clock = now.and_then(|unix| {
        let offset = offset_at(unix)?;
        if !(-86_400..86_400).contains(&offset) { return None; }
        let seconds = unix.checked_add(i64::from(offset))?.rem_euclid(86_400);
        Some(LocalClockTime::new((seconds / 3600) as u8, ((seconds / 60) % 60) as u8))
    });
    if allows(policy, || clock) { return Ok(write()); }
    // An unreadable/invalid clock is not proof of an actual closed interval.
    if clock.is_none() { return Err(Outcome::Settled); }
    let reopening = now.and_then(|now| HeldReopening::next(policy, revision, now, &offset_at));
    Err(reopening.map_or(Outcome::Settled, Outcome::WindowNotCommitted))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn reconnect_admission<T>(policy: &ThrottlePolicy, revision: u64,
    reopening: Option<HeldReopening>, write: impl FnOnce() -> T,
) -> Result<T, crate::HeldReconnectOutcome> {
    let now = if policy.allowed_window.is_some() { refresh_local_zone().and_then(|()| unix_now()) } else { None };
    reconnect_admission_at(policy, revision, reopening, now, offset_at, write)
}

struct Booking {
    opening: deferred_time::Opening,
    revision: u64,
    library: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    target: Option<super::odin::Target>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AdmissionScope {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub generation: u64,
}

// Only the Library owns this publisher. The actor receives one revocable
// offer, not the authority to manufacture or renew a preference grant.
// Nothing in this ledger is persisted, and no admitted worker is reachable.
#[derive(Default)]
pub struct AutomaticUpdateBook(std::sync::Arc<std::sync::Mutex<OfferRows>>);

#[derive(Default)]
struct OfferRows {
    pending: std::collections::BTreeMap<model::AppId, PublishedOffer>,
    // Preserve the existing producer's same-release duplicate suppression.
    admitted: std::collections::BTreeMap<model::AppId, Option<Release>>,
    // Linearization witness: a confirmed priority edit invalidates a
    // previously sorted, but not yet admitted, pass.
    rank_epoch: u64,
}

struct PublishedOffer {
    owner: SteamId,
    epoch: u64,
    release: Option<Release>,
    // This is a sort witness for the current, not-yet-admitted publication.
    high_priority: bool,
    publication: std::sync::Arc<()>,
    // Only the actor's retained candidate owns the timer. The UI cannot keep it alive.
    booking: Weak<Booking>,
}

struct OfferHandle {
    rows: std::sync::Weak<std::sync::Mutex<OfferRows>>,
    app: model::AppId,
    publication: std::sync::Arc<()>,
}

impl OfferHandle {
    fn matches(&self, rows: &OfferRows) -> bool {
        rows.pending.get(&self.app).is_some_and(|r|
            std::sync::Arc::ptr_eq(&r.publication, &self.publication))
    }
}

impl Drop for OfferHandle {
    fn drop(&mut self) {
        // Dispatch rejected, actor retired, or an uncommitted selection lost.
        // A delayed destructor must never erase a replacement's publication.
        if let Some(rows) = self.rows.upgrade()
            && let Ok(mut rows) = rows.lock()
            && self.matches(&rows)
        {
            rows.pending.remove(&self.app);
        }
    }
}

#[derive(Clone)]
pub struct AutomaticUpdateIntent(std::sync::Arc<OfferHandle>, Option<super::ScheduleWindow>);

impl AutomaticUpdateBook {
    pub fn seen(&self, app: model::AppId, release: &Option<Release>) -> bool {
        self.0.lock().ok().is_some_and(|rows|
            rows.pending.get(&app).is_some_and(|r| &r.release == release)
                || rows.admitted.get(&app) == Some(release))
    }

    /// Called before dispatch, after reading the effective rule at the real
    /// UI owner. Same release/ticket keeps the original installation selection.
    pub fn publish(&mut self, owner: SteamId, epoch: u64, app: model::AppId,
        release: Option<Release>) -> Option<AutomaticUpdateIntent> {
        self.publish_prioritized(owner, epoch, app, release, false)
    }

    pub fn publish_prioritized(&mut self, owner: SteamId, epoch: u64, app: model::AppId,
        release: Option<Release>, high_priority: bool) -> Option<AutomaticUpdateIntent> {
        if owner == 0 || epoch == 0 || app == 0 { return None; }
        let mut rows = self.0.lock().ok()?;
        if rows.admitted.get(&app) == Some(&release) || rows.pending.get(&app)
            .is_some_and(|r| r.owner == owner && r.epoch == epoch && r.release == release) { return None; }
        let publication = std::sync::Arc::new(());
        rows.admitted.remove(&app);
        rows.pending.insert(app, PublishedOffer { owner, epoch, release, high_priority,
            publication: publication.clone(), booking: Weak::new() });
        Some(AutomaticUpdateIntent(std::sync::Arc::new(OfferHandle {
            rows: std::sync::Arc::downgrade(&self.0), app, publication,
        }), None))
    }

    /// A verified edit updates the existing publication in place. The caller
    /// must witness this exact current release, not just an AppId or a build
    /// number. No new token, timer, write or admitted queue authority is made.
    pub fn refresh_priority(&mut self, owner: SteamId, epoch: u64, app: model::AppId,
        high: bool, current_release: impl FnOnce(&Release) -> bool) -> bool {
        if owner == 0 || epoch == 0 || app == 0 { return false; }
        let Ok(mut rows) = self.0.lock() else { return false; };
        let Some(row) = rows.pending.get(&app) else { return false; };
        if (row.owner, row.epoch) != (owner, epoch)
            || !row.release.as_ref().is_some_and(current_release) { return false; }
        if row.high_priority == high { return true; }
        let Some(next) = rows.rank_epoch.checked_add(1) else { return false; };
        rows.pending.get_mut(&app).unwrap().high_priority = high;
        rows.rank_epoch = next;
        true
    }

    fn booked(&self, owner: SteamId, epoch: u64, app: model::AppId, library: &Path, release: &Release,
        rule: (&ThrottlePolicy, u64), now: i64, offset: impl Fn(i64) -> Option<i32>) -> Option<Arc<Booking>> {
        let window = plan_window(rule.0)?;
        let rows = self.0.lock().ok()?;
        let row = rows.pending.get(&app)?;
        if (row.owner, row.epoch) != (owner, epoch) || row.release.as_ref() != Some(release) { return None; }
        let plan = row.booking.upgrade()?;
        (plan.library == library && plan.revision == rule.1 && plan.opening.current(now, window, offset))
            .then_some(plan)
    }

    /// Display-only. No offer, worker, scan, queue write, or scheduler timer is created here.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn planned_local_time(&self, owner: SteamId, epoch: u64, app: model::AppId, library: &Path,
        release: &Release, expected: super::ScheduleWindow, volume: &local::odin_storage::LibraryId) -> Option<String> {
        let (policy, rev) = super::automatic_plan_policy();
        if policy.allowed_window != Some(expected) { return None; }
        let now = unix_now()?;
        // Do not touch the system clock on repaint, do not refresh for an
        // unrelated row with no live booking, and do not choose an alternate
        // booking. Refresh zone rules once at the actual read boundary.
        let refreshed = std::cell::OnceCell::new();
        let offset = |unix| {
            (*refreshed.get_or_init(refresh_local_zone))?;
            offset_at(unix)
        };
        let plan = self.booked(owner, epoch, app, library, release, (&policy, rev), now, offset)?;
        if !plan.target.as_ref()?.matches_update_volume(volume) { return None; }
        let t = local_parts(plan.opening.unix)?;
        let local_offset: i32 = t.tm_gmtoff.try_into().ok()?;
        if local_offset != plan.opening.expected_offset() { return None; }
        planned_local_label(
            (t.tm_year.checked_add(1900)?, t.tm_mon.checked_add(1)?, t.tm_mday),
            (t.tm_hour, t.tm_min, t.tm_sec),
            local_offset,
        )
    }

    pub fn revoke(&mut self, app: model::AppId) {
        if let Ok(mut rows) = self.0.lock() { rows.pending.remove(&app); }
    }

    /// A default/settings edit visits only outstanding, uncommitted offers,
    /// never the library, catalog, active jobs, or previously admitted marks.
    pub fn retain_pending(&mut self, mut eligible: impl FnMut(SteamId, u64, model::AppId) -> bool) {
        if let Ok(mut rows) = self.0.lock() {
            rows.pending.retain(|id, row| eligible(row.owner, row.epoch, *id));
        }
    }

    pub fn clear(&mut self) {
        // Serialize retirement with an actor that already upgraded its handle.
        if let Ok(mut rows) = self.0.lock() { *rows = OfferRows::default(); }
    }

    pub fn forget_blocked(&mut self, app: model::AppId, blocked: impl Fn(Option<&Release>) -> bool) {
        if let Ok(mut rows) = self.0.lock() {
            if rows.pending.get(&app).is_some_and(|r| blocked(r.release.as_ref())) { rows.pending.remove(&app); }
            if rows.admitted.get(&app).is_some_and(|r| blocked(r.as_ref())) { rows.admitted.remove(&app); }
        }
    }
}

impl Drop for AutomaticUpdateBook {
    fn drop(&mut self) { self.clear(); }
}

impl AutomaticUpdateIntent {
    /// A closed-window discovery is only a proposal for the actor's timer.
    /// It cannot spend the first-pinning path on receipt of the command.
    pub fn for_window(mut self, window: super::ScheduleWindow) -> Self { self.1 = Some(window); self }
    pub(crate) fn prepare_window(&self) -> Option<super::ScheduleWindow> { self.1 }

    fn valid(&self, rows: &OfferRows, scope: AdmissionScope, app: model::AppId, release: Option<&Release>) -> bool {
        self.0.app == app && self.0.matches(rows) && rows.pending.get(&app).is_some_and(|row|
            row.owner == scope.owner && row.epoch == scope.login_epoch && row.release.as_ref() == release)
    }

    pub(crate) fn current(&self, scope: AdmissionScope, app: model::AppId, release: Option<&Release>) -> bool {
        self.0.rows.upgrade().and_then(|rows| rows.lock().ok().map(|r| self.valid(&r, scope, app, release))).unwrap_or(false)
    }

    pub(crate) fn same(&self, other: &Self) -> bool { std::sync::Arc::ptr_eq(&self.0, &other.0) }

    /// A confirmed UI edit and the actor's last pin/queue write have one order.
    /// If a schedule/QA/storage gate fails, the *same* offer remains pending.
    pub(crate) fn admit(&self, scope: AdmissionScope, app: model::AppId, release: Option<&Release>,
        write: impl FnOnce() -> bool) -> bool {
        self.admit_ranked(scope, app, release, None, write)
    }

    pub(crate) fn admit_ranked(&self, scope: AdmissionScope, app: model::AppId, release: Option<&Release>,
        rank_epoch: Option<u64>, write: impl FnOnce() -> bool) -> bool {
        let Some(rows) = self.0.rows.upgrade() else { return false; };
        let Ok(mut rows) = rows.lock() else { return false; };
        if rank_epoch.is_some_and(|epoch| epoch != rows.rank_epoch)
            || !self.valid(&rows, scope, app, release) || !write() { return false; }
        if let Some(row) = rows.pending.remove(&app) { rows.admitted.insert(app, row.release); }
        true
    }
}

/// Memory-only uncommitted candidate. Do not pin, publish, encode as a
/// queue row, or promote to a different release while waiting for a window.
pub(crate) struct DeferredAutomatic {
    pub scope: AdmissionScope,
    pub intent: AutomaticUpdateIntent,
    pub request: InstallRequest,
    pub release: Release,
    pub(crate) rank_epoch: Option<u64>,
    booking: Option<Arc<Booking>>,
}

/// Stable admission order of *only* the uncommitted candidates. Remember
/// their discovery positions so a blocked retry can restore original order
/// even after priority is demoted; an already admitted queue is never sorted.
pub(crate) fn deferred_admission_order(pending: std::collections::VecDeque<DeferredAutomatic>)
    -> Vec<(usize, DeferredAutomatic)> {
    let mut rows: Vec<_> = pending.into_iter().enumerate().map(|(order, row)| (order, false, row)).collect();
    // Snapshot each live producer's entire cohort under one lock. Do not
    // mix rankings read on opposite sides of a concurrent confirmed edit.
    let mut books: Vec<(Arc<std::sync::Mutex<OfferRows>>, Vec<usize>)> = Vec::new();
    for (index, (_, _, row)) in rows.iter_mut().enumerate() {
        row.rank_epoch = None;
        let Some(book) = row.intent.0.rows.upgrade() else { continue; };
        if let Some((_, indices)) = books.iter_mut().find(|(known, _)| Arc::ptr_eq(known, &book)) {
            indices.push(index);
        } else {
            books.push((book, vec![index]));
        }
    }
    for (book, indices) in books {
        let Ok(book) = book.lock() else { continue; };
        for index in indices {
            let (_, high, row) = &mut rows[index];
            if row.intent.valid(&book, row.scope, row.request.app_id, Some(&row.release)) {
                row.rank_epoch = Some(book.rank_epoch);
                *high = book.pending[&row.request.app_id].high_priority;
            }
        }
    }
    rows.sort_by_key(|(order, high, _)| (!*high, *order));
    rows.into_iter().map(|(order, _, row)| (order, row)).collect()
}

pub(crate) fn restore_deferred_order(mut remaining: Vec<(usize, DeferredAutomatic)>)
    -> std::collections::VecDeque<DeferredAutomatic> {
    remaining.sort_by_key(|(order, _)| *order);
    remaining.into_iter().map(|(_, row)| row).collect()
}

impl DeferredAutomatic {
    pub(crate) fn new(scope: AdmissionScope, intent: AutomaticUpdateIntent, request: InstallRequest, release: Release) -> Self {
        Self { scope, intent, request, release, rank_epoch: None, booking: None }
    }

    pub(crate) fn deadline(&self) -> Option<std::time::SystemTime> {
        let unix = self.booking.as_ref()?.opening.unix.try_into().ok()?;
        // A retained actor row is not the clock's owner after its Library
        // publication has been retired or replaced. Do not wake on its timer.
        if !self.intent.current(self.scope, self.request.app_id, Some(&self.release)) { return None; }
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(unix))
    }

    pub(crate) fn unplan(&mut self) { self.booking = None; }

    fn arm(&mut self, rule: (&ThrottlePolicy, u64), now: i64, offset: impl Fn(i64) -> Option<i32>) -> bool {
        let window = plan_window(rule.0);
        if let (Some(plan), Some(window)) = (&self.booking, window)
            && plan.revision == rule.1 && plan.opening.current(now, window, &offset) {
            if self.intent.current(self.scope, self.request.app_id, Some(&self.release)) { return true; }
            self.unplan();
            return false;
        }
        self.unplan();
        let Some(opening) = window.and_then(|w| deferred_time::Opening::next(now, w, &offset)) else { return false; };
        let Some(book) = self.intent.0.rows.upgrade() else { return false; };
        let Ok(mut rows) = book.lock() else { return false; };
        let app = self.request.app_id;
        if !self.intent.valid(&rows, self.scope, app, Some(&self.release)) { return false; }
        let Some(row) = rows.pending.get_mut(&app) else { return false; };
        let plan = Arc::new(Booking { opening, revision: rule.1, library: self.request.library.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: self.request.target.clone(),
        });
        row.booking = Arc::downgrade(&plan);
        self.booking = Some(plan);
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn arm_current(&mut self) -> bool {
        let (policy, rev) = super::automatic_plan_policy();
        if plan_window(&policy).is_none() { self.unplan(); return false; }
        let Some(now) = refresh_local_zone().and_then(|()| unix_now()) else { self.unplan(); return false; };
        self.arm((&policy, rev), now, offset_at)
    }

    pub(crate) fn release_current(&self, scope: AdmissionScope, current: Option<&Release>) -> bool {
        self.scope.owner != 0 && self.scope == scope && current == Some(&self.release)
            && self.release.valid_for(&self.request.branch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{ScheduleWindow, DownloadTriggerKind, ThrottleContext, evaluate_throttle};
    use std::cell::Cell;

    fn clock(hour: u8, minute: u8) -> Option<LocalClockTime> { Some(LocalClockTime { hour, minute }) }

    fn native_request() -> InstallRequest {
        InstallRequest {
            app_id: 42, library: "fixture-library".into(), steam_root: "fixture-root".into(),
            branch: "public".into(), language: "english".into(), skip_dlc: vec![], add_dlc: vec![],
            platform: "linux".into(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
        }
    }

    #[test]
    fn m31t_reconnect_reopening_is_half_open_revision_bound_and_dst_aware() {
        use crate::HeldReconnectOutcome::{Settled, WindowNotCommitted};
        use HeldReopeningPhase::*;
        const H: i64 = 3600;
        let policy = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let writes = Cell::new(0);
        let write = || writes.set(writes.get() + 1);
        assert!(reconnect_admission_at(&policy, 11, None, Some(30 * H - 1), |_| Some(0), write).is_ok());
        let Err(WindowNotCommitted(next)) = reconnect_admission_at(&policy, 11, None, Some(30 * H), |_| Some(0), write) else { panic!() };
        assert_eq!(writes.get(), 1);
        assert_eq!(next.phase(&policy, 11, 46 * H - 1, |_| Some(0)), Waiting);
        assert_eq!(next.phase(&policy, 11, 46 * H, |_| Some(0)), Open);
        assert_eq!(next.phase(&policy, 11, 48 * H, |_| Some(0)), Open);
        assert_eq!(next.phase(&policy, 11, 54 * H, |_| Some(0)), Expired);
        assert!(matches!(reconnect_admission_at(&policy, 11, Some(next), Some(70 * H), |_| Some(0), write), Err(Settled)));
        assert!(matches!(reconnect_admission_at(&policy, 12, Some(next), Some(46 * H), |_| Some(0), write), Err(Settled)));
        assert!(matches!(reconnect_admission_at(&policy, 11, None, None, |_| Some(0), write), Err(Settled)));
        let disabled = ThrottlePolicy { auto_updates_enabled: false, ..policy };
        assert!(matches!(reconnect_admission_at(&disabled, 11, None, Some(30 * H), |_| Some(0), write), Err(Settled)));
        assert_eq!(writes.get(), 1);
        assert!(reconnect_admission_at(&policy, 11, Some(next), Some(46 * H), |_| Some(0), write).is_ok());
        assert_eq!(writes.get(), 2);
        // Fall back at the local opening: use the first real eligible instant.
        let fold = |unix| Some(if unix < 46 * H - 1800 { 3600 } else { 0 });
        let next = HeldReopening::next(&policy, 11, 30 * H, fold).unwrap();
        assert_eq!(next.phase(&policy, 11, 45 * H, fold), Open);
        assert_eq!(next.phase(&policy, 11, 45 * H + 1800, fold), Expired);
        // A known forward jump in the CLOSED period does not abandon the
        // original real opening, nor a known jump during the admitted period.
        let spring = |unix| Some(if unix < 36 * H { 0 } else { 3600 });
        let shifted = HeldReopening::next(&policy, 11, 30 * H, spring).unwrap();
        assert_eq!(shifted.phase(&policy, 11, 40 * H, spring), Waiting);
        assert_eq!(shifted.phase(&policy, 11, 45 * H, spring), Open);
        assert_eq!(shifted.phase(&policy, 11, 53 * H, spring), Expired);
        assert_eq!(shifted.phase(&policy, 11, 45 * H, |_| Some(0)), Expired);
    }

    #[test]
    fn m53w_midnight_fold_keeps_live_reservation_but_rejects_a_revised_fold() {
        use crate::HeldReconnectOutcome::{Settled, WindowNotCommitted};
        use HeldReopeningPhase::{Expired, Open, Waiting};

        const HOUR: i64 = 3600;
        const DAY: i64 = 24 * HOUR;
        let opening = 21 * HOUR; // UTC+01:00; local 22:00 on the first day
        let fold_at = 23 * HOUR + 15 * 60; // local 00:15 falls back to 23:15
        let closing = DAY + 2 * HOUR; // UTC+00:00; local 02:00 on the second day
        let refused = opening - 2;
        let fold = |unix| Some(if unix < fold_at { 3600 } else { 0 });
        let revised = |unix| Some(if unix < fold_at + 15 * 60 { 3600 } else { 0 });
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 2)),
            ..Default::default()
        };
        let revision = 11;
        let writes = Cell::new(0);
        let write = || writes.set(writes.get() + 1);

        let Err(WindowNotCommitted(held)) =
            reconnect_admission_at(&policy, revision, None, Some(refused), fold, write)
        else { panic!("a closed request must reserve its actual next opening without writing") };
        assert_eq!(writes.get(), 0);
        assert_eq!(held.opening.unix, opening);
        assert_eq!(held.closing.unix, closing);
        assert_eq!(held.phase(&policy, revision, opening - 1, fold), Waiting);
        assert_eq!(reconnect_admission_at(&policy, revision, Some(held), Some(opening - 1), fold, write), Err(Settled));
        assert_eq!(held.phase(&policy, revision, opening, fold), Open);
        assert_eq!(held.phase(&policy, revision, fold_at - 1, fold), Open);
        assert_eq!(held.phase(&policy, revision, fold_at, fold), Open,
            "crossing backward into yesterday does not end this continuous overnight window");
        assert!(HeldReopening::next(&policy, revision, fold_at, fold).is_none());
        assert_eq!(held.phase(&policy, revision, closing - 1, fold), Open);
        assert_eq!(reconnect_admission_at(&policy, revision, Some(held), Some(closing), fold, write), Err(Settled));

        // Both zone rules give the SAME UTC opening, SAME UTC closing, and SAME
        // offset at each end. The changed in-window discontinuity still retires
        // the held grant: it cannot be recalculated into new authority.
        let rederived = HeldReopening::next(&policy, revision, refused, revised).unwrap();
        assert_eq!((rederived.opening.unix, rederived.closing.unix), (opening, closing));
        assert_eq!((fold(opening), fold(closing)), (revised(opening), revised(closing)));
        assert_eq!(held.phase(&policy, revision, opening, revised), Expired);
        assert_eq!(reconnect_admission_at(&policy, revision, Some(held), Some(opening), revised, write), Err(Settled));
        assert_eq!(writes.get(), 0);

        // An unchanged held grant and a fresh request already inside the
        // revised window both pass live admission, rather than waiting a day.
        assert_eq!(reconnect_admission_at(&policy, revision, Some(held), Some(fold_at), fold, write), Ok(()));
        assert_eq!(reconnect_admission_at(&policy, revision, None, Some(fold_at), revised, write), Ok(()));
        assert_eq!(writes.get(), 2);
    }

    #[test]
    fn w52_automatic_admission_rechecks_half_open_window_before_any_write() {
        let mut p = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let writes = Cell::new(0);
        let write = || writes.set(writes.get() + 1);
        // Producer observation is not the authority to spend a later writer.
        assert!(allows(&p, || clock(5,59)));
        assert!(admit(&p, || clock(6,0), write).is_none());
        assert_eq!(writes.get(), 0);
        assert!(allows(&p, || clock(23,59)));
        assert!(admit(&p, || clock(0,0), write).is_some());
        assert_eq!(writes.get(), 1);
        assert!(admit(&p, || None, write).is_none());
        assert!(admit(&p, || clock(24,0), write).is_none());
        p.allowed_window = Some(ScheduleWindow::from_hours(0,0));
        assert!(admit(&p, || clock(0,0), write).is_none());
        p.allowed_window = Some(ScheduleWindow::from_hours(1,6));
        assert!(admit(&p, || clock(0,1), write).is_none()); // new tightened policy
        p.allowed_window = None;
        assert!(admit(&p, || panic!("no active window needs no clock"), write).is_some());
        p.auto_updates_enabled = false;
        assert!(admit(&p, || clock(0,0), write).is_none());
        assert_eq!(writes.get(), 2);
        // Admitted/manual paths deliberately do not spend this gate.
        for trigger in [DownloadTriggerKind::Manual, DownloadTriggerKind::AdmittedBackground] {
            assert!(evaluate_throttle(&p, &ThrottleContext { trigger, ..Default::default() }).is_allowed());
        }
    }

    #[test]
    fn m28y_repeated_local_hour_readout_distinguishes_exact_booked_instants() {
        let date = (2026, 11, 1);
        assert_eq!(planned_local_label(date, (1, 30, 0), -4*3600).as_deref(),
            Some("2026-11-01 01:30 (UTC-04:00)"));
        assert_eq!(planned_local_label(date, (1, 30, 0), -5*3600).as_deref(),
            Some("2026-11-01 01:30 (UTC-05:00)"));
        assert_eq!(planned_local_label(date, (2, 30, 17), 1800).as_deref(),
            Some("2026-11-01 02:30:17 (UTC+00:30)"));
        assert_eq!(planned_local_label(date, (4, 10, 5), -12617).as_deref(),
            Some("2026-11-01 04:10:05 (UTC-03:30:17)"));
        assert_eq!(planned_local_label(date, (1, 30, 0), i32::MIN), None);
    }

    #[test]
    fn m28y_actor_and_readback_retire_discontinuity_even_with_same_endpoint_offsets() {
        let scope = sample_scope(); let release = release(77);
        let mut book = AutomaticUpdateBook::default();
        let offer = book.publish(scope.owner, scope.login_epoch, 42, Some(release.clone())).unwrap();
        let mut candidate = DeferredAutomatic::new(scope, offer.clone(), native_request(), release.clone());
        let policy = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(3, 4)), ..Default::default() };
        let rule = (&policy, 1);
        let old = |u| Some(if u < 2*3600 + 1700 { 0 } else { 3600 });
        let new = |u| Some(if u < 2*3600 { 0 } else { 3600 });
        assert!(candidate.arm(rule, 3600, old));
        let read = |now, offset: fn(i64) -> Option<i32>| {
            book.booked(scope.owner, scope.login_epoch, 42, Path::new("fixture-library"), &release, rule, now, offset)
                .map(|plan| plan.opening.unix)
        };
        assert_eq!(read(3600, old), Some(2*3600+1700));
        assert_eq!(read(3660, new), None);
        assert!(candidate.arm(rule, 3660, new));
        let confirmed = 2*3600;
        assert_eq!(read(3660, new), Some(confirmed));
        assert_eq!(candidate.deadline(), std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(confirmed as u64)));
        assert_eq!(read(confirmed, new), None);
        assert!(!candidate.arm(rule, confirmed, new));
        assert!(offer.current(scope, 42, Some(&release)));
        assert!(candidate.deadline().is_none());
    }

    #[test]
    fn m26a_overnight_sleep_reconnect_and_explicit_queue_priority_stay_separate() {
        use std::collections::VecDeque;
        let scope = sample_scope();
        let next = release(77);
        let mut book = AutomaticUpdateBook::default();
        let policy = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let old = book.publish(scope.owner, scope.login_epoch, 42, Some(next.clone())).unwrap();
        let mut plan = DeferredAutomatic::new(scope, old.clone(), native_request(), next.clone());
        let utc = |_| Some(0);
        assert!(plan.arm((&policy, 1), 21 * 3600 + 59 * 60, utc));
        assert_eq!(plan.deadline().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 22 * 3600);
        assert!(!idle_admitted_wake(true, true, true, false)); // an offer is not a resident row
        assert!(!plan.arm((&policy, 1), 25 * 3600, utc)); // wake after midnight; don't replay the old deadline
        assert!(plan.deadline().is_none());

        book.retain_pending(|_, _, _| false); // original transport retired
        let fresh_scope = AdmissionScope { login_epoch: scope.login_epoch + 1, generation: scope.generation + 1, ..scope };
        let fresh = book.publish(fresh_scope.owner, fresh_scope.login_epoch, 42, Some(next.clone())).unwrap();
        let queue = std::cell::RefCell::new(VecDeque::from([7]));
        assert!(!old.admit(fresh_scope, 42, Some(&next), || panic!("retired offer cannot write")));
        assert!(fresh.admit(fresh_scope, 42, Some(&next), || {
            admit(&policy, || clock(1, 0), || queue.borrow_mut().push_back(42)).is_some()
        }));
        queue.borrow_mut().swap(0, 1); // checked Download now acts on a resident row only
        assert!(!idle_admitted_wake(false, true, true, true)); // offline
        assert!(!idle_admitted_wake(true, false, true, true)); // manually paused worker is still active
        assert!(!idle_admitted_wake(true, true, false, true)); // waiting for catalog or valid queue
        assert!(idle_admitted_wake(true, true, true, true));
        assert_eq!(queue.borrow().front(), Some(&42)); // transient busy check doesn't consume it
        assert_eq!(queue.borrow_mut().pop_front(), Some(42)); // same resident row when the copy becomes available
        assert!(!fresh.admit(fresh_scope, 42, Some(&next), || panic!("admitted once")));
        assert_eq!(queue.borrow_mut().pop_front(), Some(7));
        assert!(!idle_admitted_wake(true, true, true, !queue.borrow().is_empty()));
    }

    fn sample_scope() -> AdmissionScope { AdmissionScope { owner: 12, login_epoch: 4, generation: 9 } }
    fn release(build_id: u64) -> Release { Release { branch: "public".into(), build_id } }

    #[test]
    fn m26o_sunday_booking_rebases_on_timezone_rollback_without_spending_the_offer() {
        const HOUR: i64 = 3600;
        const SUNDAY: i64 = 3 * 24 * HOUR; // 1970-01-04 UTC
        let now = SUNDAY + 23 * HOUR + 30 * 60;
        let monday_open = SUNDAY + 25 * HOUR;
        let scope = sample_scope();
        let next = release(77);
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(1, 6)),
            ..Default::default()
        };
        let rule = (&policy, 1);
        let utc = |_| Some(0);
        let west = |_| Some(-2 * 3600);
        let east = |_| Some(3 * 3600);
        let mut book = AutomaticUpdateBook::default();
        let offer = book
            .publish(scope.owner, scope.login_epoch, 42, Some(next.clone()))
            .unwrap();
        let mut pending = DeferredAutomatic::new(scope, offer.clone(), native_request(), next.clone());
        let booked = |at, offset: fn(i64) -> Option<i32>| {
            book.booked(scope.owner, scope.login_epoch, 42, Path::new("fixture-library"),
                &next, rule, at, offset).map(|p| p.opening.unix)
        };

        assert!(pending.arm(rule, now, utc));
        assert_eq!(booked(now, utc), Some(monday_open));
        assert_eq!(booked(now, west), None);
        assert!(pending.arm(rule, now, west));
        let rebased = monday_open + 2 * HOUR;
        assert_eq!(booked(now, west), Some(rebased));

        // UTC has not yet crossed midnight, but the new local day is already
        // open. Retire the displayed appointment, not the retained offer.
        assert_eq!(booked(now, east), None);
        assert!(!pending.arm(rule, now, east));
        assert!(pending.deadline().is_none());
        assert!(offer.current(scope, 42, Some(&next)));

        // Rolling back into the prior civil day must plan from current time.
        assert!(pending.arm(rule, now, west));
        assert_eq!(booked(rebased - 1, west), Some(rebased));
        assert!(!pending.arm(rule, rebased, west));
        assert_eq!(booked(rebased, west), None);
        let writes = Cell::new(0);
        let commit = |hour, minute| offer.admit(scope, 42, Some(&next), || {
            admit(&policy, || clock(hour, minute), || writes.set(writes.get() + 1)).is_some()
        });
        assert!(!commit(0, 59));
        assert_eq!(writes.get(), 0);
        assert!(commit(1, 0));
        assert!(!commit(1, 1));
        assert_eq!(writes.get(), 1);
    }

    #[test]
    fn w52_m28o_sleep_through_rezoned_cutoff_rebooks_without_admitting() {
        const HOUR: i64 = 3600;
        let scope = sample_scope();
        let release = release(77);
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let mut book = AutomaticUpdateBook::default();
        let offer = book.publish(scope.owner, scope.login_epoch, 42, Some(release.clone())).unwrap();
        let mut candidate = DeferredAutomatic::new(scope, offer.clone(), native_request(), release.clone());
        let old_zone = |_| Some(0);
        let east = |_| Some(7 * 3600);
        let rule = (&policy, 1);
        let library = Path::new("fixture-library");
        let booked = |at, zone: fn(i64) -> Option<i32>| {
            book.booked(scope.owner, scope.login_epoch, 42, library, &release, rule, at, zone)
                .map(|p| p.opening.unix)
        };

        // The queued resident item is unrelated to this in-memory offer.
        let queue = std::cell::RefCell::new(std::collections::VecDeque::from([7]));
        let at_local = |at, zone: fn(i64) -> Option<i32>| {
            let minute = (at + i64::from(zone(at)?)).rem_euclid(24 * HOUR) / 60;
            clock((minute / 60) as u8, (minute % 60) as u8)
        };
        let spend = |at, zone| offer.admit(scope, 42, Some(&release), || {
            admit(&policy, || at_local(at, zone), || queue.borrow_mut().push_back(42)).is_some()
        });
        let before_sleep = 22 * HOUR - 60;
        assert!(candidate.arm(rule, before_sleep, old_zone));
        assert_eq!(booked(before_sleep, old_zone), Some(22 * HOUR));
        // Same UTC instant, new timezone: the old visible appointment is stale.
        assert_eq!(booked(before_sleep, east), None);

        // Wake at 23:00 UTC, already 06:00 the next civil day in the
        // new zone. Reaching yesterday's timer is not permission to write.
        let woke = 23 * HOUR;
        assert!(allows(&policy, || at_local(woke, old_zone)));
        assert!(!spend(woke, east));
        assert_eq!(queue.borrow().len(), 1);
        assert!(candidate.arm(rule, woke, east));
        let next_open = 39 * HOUR;
        assert_eq!(booked(woke, east), Some(next_open));
        assert!(!spend(next_open - 60, east));

        // A manual priority change is separate from an offer; neither
        // scheduling nor rereading the timer has consumed its one admission.
        queue.borrow_mut().push_front(19);
        assert!(!candidate.arm(rule, next_open, east));
        assert_eq!(booked(next_open, east), None);
        assert!(spend(next_open, east));
        assert!(!spend(next_open + 60, east));
        assert_eq!(*queue.borrow(), std::collections::VecDeque::from([19, 7, 42]));
    }

    #[test]
    fn w52_window_wait_revocation_precedes_the_first_pin_and_a_fresh_offer_is_required() {
        let scope = sample_scope();
        let next = release(77);
        let window = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let mut book = AutomaticUpdateBook::default();
        let old = book.publish(scope.owner, scope.login_epoch, 42, Some(next.clone())).unwrap();
        assert!(allows(&window, || clock(5, 59))); // discovery; no commit
        let writes = Cell::new(0);
        let commit = |ticket: &AutomaticUpdateIntent, hour| ticket.admit(scope, 42, Some(&next), ||
            admit(&window, || clock(hour, 0), || writes.set(writes.get() + 1)).is_some());
        assert!(!commit(&old, 6));
        assert!(old.current(scope, 42, Some(&next)));
        book.revoke(42);
        assert!(!commit(&old, 22));
        let fresh = book.publish(scope.owner, scope.login_epoch, 42, Some(next.clone())).unwrap();
        assert!(!commit(&old, 22)); // same release after allow -> deny -> allow
        drop(old); // cannot erase the newer selection
        assert!(commit(&fresh, 22));
        assert_eq!(writes.get(), 1);
        book.revoke(42);
        book.retain_pending(|_, _, _| false);
        assert!(book.seen(42, &Some(next.clone()))); // commit before edit: no cancellation
        assert!(!commit(&fresh, 22)); // one first pin only
    }

    #[test]
    fn w52_window_offer_binds_publisher_app_login_and_release_and_delayed_replacements() {
        let mut book = AutomaticUpdateBook::default();
        let s = sample_scope();
        let r = release(21);
        let replacement = release(22);
        let a = book.publish(s.owner, s.login_epoch, 42, Some(r.clone())).unwrap();
        assert!(book.publish(s.owner, s.login_epoch, 42, Some(r.clone())).is_none());
        let another = book.publish(s.owner, s.login_epoch, 43, Some(r.clone())).unwrap();
        let b = book.publish(s.owner, s.login_epoch, 42, Some(replacement.clone())).unwrap();
        assert!(!a.current(s, 42, Some(&r)));
        assert!(!b.current(s, 43, Some(&replacement)));
        assert!(!b.current(s, 42, Some(&r)));
        assert!(!b.current(s, 42, None));
        assert!(!b.current(AdmissionScope { owner: 13, ..s }, 42, Some(&replacement)));
        assert!(!b.current(AdmissionScope { login_epoch: 5, ..s }, 42, Some(&replacement)));
        drop(a);
        assert!(another.current(s, 43, Some(&r)));
        let waiting = DeferredAutomatic::new(s, b.clone(), native_request(), replacement.clone());
        assert!(!waiting.release_current(AdmissionScope { generation: 10, ..s }, Some(&replacement)));
        assert!(b.current(s, 42, Some(&replacement)));
        book.clear(); // logout, then switch back to the same numeric owner
        let back = book.publish(s.owner, 6, 42, Some(replacement.clone())).unwrap();
        assert!(!b.current(s, 42, Some(&replacement)));
        drop(waiting);
        drop(b);
        assert!(back.current(AdmissionScope { login_epoch: 6, ..s }, 42, Some(&replacement)));
        drop(book); // a dropped publisher may not leave an independent live grant
        assert!(!back.current(AdmissionScope { login_epoch: 6, ..s }, 42, Some(&replacement)));
    }

    #[test]
    fn m23_deferred_actor_deadline_binding_revoke_and_same_game_replacement() {
        let scope = sample_scope();
        let mut book = AutomaticUpdateBook::default();
        let app = 42;
        let old = release(77);
        let new = release((1_u64 << 32) + 77);
        let clock = |_| Some(0);
        let now = 12 * 3600 + 31;
        let utc_at = 22 * 3600;
        let window = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let path = Path::new("fixture-library");
        let intent = book.publish(scope.owner, scope.login_epoch, app, Some(old.clone())).unwrap()
            .for_window(window.allowed_window.unwrap());
        let read = |b: &AutomaticUpdateBook, app, library: &Path, rel: &Release, rev| {
            b.booked(scope.owner, scope.login_epoch, app, library, rel, (&window, rev), now, clock)
                .map(|p| p.opening.unix)
        };
        // A preference and published offer do not produce a per-game appointment.
        assert_eq!(read(&book, app, path, &old, 8), None);
        let mut pending = DeferredAutomatic::new(scope, intent.clone(), native_request(), old.clone());
        assert!(pending.arm((&window, 8), now, clock));
        assert_eq!(pending.deadline(), std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(utc_at as u64)));
        assert_eq!(read(&book, app, path, &old, 8), Some(utc_at));
        assert_eq!(read(&book, app + 1, path, &old, 8), None);
        assert_eq!(read(&book, app, Path::new("other-volume"), &old, 8), None);
        assert_eq!(read(&book, app, path, &new, 8), None);
        assert_eq!(read(&book, app, path, &old, 9), None); // changed away and back
        assert!(book.booked(scope.owner + 1, scope.login_epoch, app, path, &old, (&window, 8), now, clock).is_none());
        assert!(book.booked(scope.owner, scope.login_epoch + 1, app, path, &old, (&window, 8), now, clock).is_none());
        // Polling while closed preserves the original attempt rather than sliding the deadline.
        assert!(pending.arm((&window, 8), now + 5, clock));
        assert_eq!(read(&book, app, path, &old, 8), Some(utc_at));
        let changed = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(23, 7)), ..window };
        assert!(pending.arm((&changed, 9), now + 10, clock));
        assert_eq!(read(&book, app, path, &old, 8), None);
        let next = book.publish(scope.owner, scope.login_epoch, app, Some(new.clone())).unwrap();
        assert_eq!(read(&book, app, path, &new, 8), None);
        drop(pending);
        let mut replacement = DeferredAutomatic::new(scope, next.clone(), native_request(), new.clone());
        assert!(replacement.arm((&window, 8), now, clock));
        assert_eq!(read(&book, app, path, &new, 8), Some(utc_at));
        // Manual preemption drops the actor timer, even if the offer still has a clone.
        drop(replacement);
        assert!(next.current(scope, app, Some(&new)));
        assert_eq!(read(&book, app, path, &new, 8), None);
        let mut resumed = DeferredAutomatic::new(scope, next, native_request(), new.clone());
        assert!(resumed.arm((&window, 8), now, clock));
        book.retain_pending(|_, _, _| false); // offline/revoked, actor need not have polled
        assert_eq!(read(&book, app, path, &new, 8), None);
    }

    #[test]
    fn w53_deferred_auto_same_offer_priority_refresh_before_window_admission() {
        let scope = AdmissionScope { owner: 12, login_epoch: 4, generation: 9 };
        let release = Release { branch: "public".into(), build_id: 77 };
        let policy = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let mut book = AutomaticUpdateBook::default();
        let mut pending = std::collections::VecDeque::new();
        // 21:50 discovery: A, B, C share priority, each with its own copy.
        for (app, library) in [(41, "A"), (42, "B"), (43, "C")] {
            let intent = book.publish_prioritized(scope.owner, scope.login_epoch, app,
                Some(release.clone()), false).unwrap();
            let mut req = native_request();
            req.app_id = app;
            req.library = library.into();
            pending.push_back(DeferredAutomatic::new(scope, intent, req, release.clone()));
        }
        let original_b = pending[1].intent.clone();
        let ids = |rows: &[(usize, DeferredAutomatic)]| rows.iter().map(|(_, row)| row.request.app_id).collect::<Vec<_>>();
        let initial = deferred_admission_order(pending);
        assert_eq!(ids(&initial), vec![41, 42, 43]);
        let pending = restore_deferred_order(initial);
        // 21:59: wrong owner/epoch/release cannot edit B. Same publication does.
        assert!(!book.refresh_priority(13, 4, 42, true, |_| true));
        assert!(!book.refresh_priority(12, 5, 42, true, |_| true));
        assert!(!book.refresh_priority(12, 4, 42, true, |r| r.build_id == 78));
        assert!(book.refresh_priority(12, 4, 42, true, |r| r == &release));
        assert!(book.publish_prioritized(12, 4, 42, Some(release.clone()), true).is_none());
        let ordered = deferred_admission_order(pending);
        assert_eq!(ids(&ordered), vec![42, 41, 43]);
        assert!(ordered[0].1.intent.same(&original_b));
        assert_eq!(ordered[0].1.request.library, PathBuf::from("B"));

        let mut admitted = vec![99]; // a worker/admitted queue is already ahead
        for (_, row) in &ordered {
            assert!(admit(&policy, || clock(21,59), || row.intent.admit_ranked(scope, row.request.app_id,
                Some(&row.release), row.rank_epoch, || { admitted.push(row.request.app_id); true })).is_none());
        }
        assert_eq!(admitted, vec![99]); // closed window never admits
        let stale_rank = ordered[0].1.rank_epoch;
        assert!(stale_rank.is_some());
        let pending = restore_deferred_order(ordered);
        assert!(book.refresh_priority(12, 4, 42, false, |r| r == &release));
        // A save after sorting cannot silently admit the old highest candidate.
        assert!(!original_b.admit_ranked(scope, 42, Some(&release), stale_rank, || panic!("obsolete rank")));
        let tied = deferred_admission_order(pending);
        assert_eq!(ids(&tied), vec![41, 42, 43]); // original discovery order returns
        assert!(book.refresh_priority(12, 4, 42, true, |r| r == &release));
        let opening = deferred_admission_order(restore_deferred_order(tied));
        assert_eq!(ids(&opening), vec![42, 41, 43]);
        // 22:00: same helper consumed by the actor, under the original
        // window and offer-admission gates. Existing work remains ahead.
        for (_, row) in opening {
            assert!(row.rank_epoch.is_some());
            assert_eq!(admit(&policy, || clock(22,0), || row.intent.admit_ranked(scope, row.request.app_id,
                Some(&row.release), row.rank_epoch, || { admitted.push(row.request.app_id); true })), Some(true));
        }
        assert_eq!(admitted, vec![99, 42, 41, 43]);
        assert!(!book.refresh_priority(12, 4, 42, false, |_| true));
        assert!(!original_b.current(scope, 42, Some(&release)));

        let next_release = Release { build_id: 78, ..release.clone() };
        let old = book.publish(12, 4, 42, Some(next_release.clone())).unwrap();
        book.revoke(42);
        assert!(!book.refresh_priority(12, 4, 42, true, |_| true));
        let new = book.publish(12, 4, 42, Some(next_release.clone())).unwrap();
        assert!(!old.same(&new) && !old.current(scope, 42, Some(&next_release)));
        assert!(new.current(scope, 42, Some(&next_release)));
        assert!(!old.admit(scope, 42, Some(&next_release), || panic!("revoked offer")));
    }

    #[test]
    fn w52_deferred_automatic_candidate_same_owner_epoch_generation_release_only() {
        let scope = AdmissionScope { owner: 12, login_epoch: 4, generation: 9 };
        let release = Release { branch: "public".into(), build_id: 77 };
        let mut book = AutomaticUpdateBook::default();
        let intent = book.publish(scope.owner, scope.login_epoch, 42, Some(release.clone())).unwrap();
        let candidate = DeferredAutomatic::new(scope, intent, native_request(), release.clone());
        assert!(candidate.release_current(scope, Some(&release)));
        assert!(!candidate.release_current(AdmissionScope { owner: 13, ..scope }, Some(&release)));
        assert!(!candidate.release_current(AdmissionScope { login_epoch: 5, ..scope }, Some(&release)));
        assert!(!candidate.release_current(AdmissionScope { generation: 10, ..scope }, Some(&release)));
        assert!(!candidate.release_current(scope, None));
        assert!(!candidate.release_current(scope, Some(&Release { build_id: 78, ..release.clone() })));
        assert!(!candidate.release_current(scope, Some(&Release { branch: "beta".into(), ..release.clone() })));
        assert_eq!(candidate.request.app_id, 42);
        assert_eq!(candidate.request.library, std::path::PathBuf::from("fixture-library"));
    }

    #[test]
    fn w53_m43j_wall_clock_steps_rebook_exact_opening_without_replaying_offer() {
        const HOUR: i64 = 3600;
        let scope = sample_scope();
        let release = release(77);
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let rule = (&policy, 1);
        let utc = |_| Some(0);
        let east = |_| Some(7 * 3600);
        let mut book = AutomaticUpdateBook::default();
        let offer = book.publish(scope.owner, scope.login_epoch, 42, Some(release.clone())).unwrap();
        let mut candidate = DeferredAutomatic::new(scope, offer.clone(), native_request(), release.clone());
        let booked = |at, offset: fn(i64) -> Option<i32>| {
            book.booked(scope.owner, scope.login_epoch, 42, Path::new("fixture-library"),
                &release, rule, at, offset).map(|booking| booking.opening.unix)
        };
        let writes = Cell::new(0);
        let spend = |at: i64, offset: fn(i64) -> Option<i32>| {
            let minute = (at + i64::from(offset(at).unwrap())).rem_euclid(24 * HOUR) / 60;
            offer.admit(scope, 42, Some(&release), || {
                admit(&policy, || clock((minute / 60) as u8, (minute % 60) as u8),
                    || writes.set(writes.get() + 1)).is_some()
            })
        };

        let observed = 22 * HOUR - 60;
        assert!(candidate.arm(rule, observed, utc));
        let old_deadline = candidate.deadline().unwrap();
        assert_eq!(booked(observed, utc), Some(22 * HOUR));

        // Step the UTC clock back without touching the zone or policy.
        // Readback retires the receipt until the original offer has replanned.
        let rewind = observed - 600;
        assert_eq!(booked(rewind, utc), None);
        assert!(candidate.arm(rule, rewind, utc));
        assert_eq!(candidate.deadline(), Some(old_deadline));
        assert_eq!(booked(rewind, utc), Some(22 * HOUR));
        assert!(!spend(rewind, utc));

        // Step past the opening straight to the next day's exact close.
        // An overdue timer is not a grant; the next booking is in the future.
        let cutoff = 30 * HOUR;
        assert!(!spend(cutoff, utc));
        assert!(candidate.arm(rule, cutoff, utc));
        assert_eq!(booked(cutoff, utc), Some(46 * HOUR));
        assert!(candidate.deadline().unwrap() > old_deadline);
        let explicit = ThrottleContext {
            now: LocalClockTime::from_hour(6),
            trigger: DownloadTriggerKind::Manual,
            ..Default::default()
        };
        assert!(evaluate_throttle(&policy, &explicit).is_allowed());
        assert_eq!(writes.get(), 0);

        // The timezone edit moves tonight's opening, not the original offer.
        assert_eq!(booked(cutoff, east), None);
        assert!(candidate.arm(rule, cutoff, east));
        let opening = 39 * HOUR;
        assert_eq!(booked(opening - 1, east), Some(opening));
        assert!(!spend(opening - 1, east));
        assert!(!candidate.arm(rule, opening, east));
        assert!(candidate.deadline().is_none());
        assert!(spend(opening, east));
        // A rollback and then a second opening cannot rearm or spend the offer.
        assert!(!candidate.arm(rule, opening - 1, east));
        assert!(candidate.deadline().is_none());
        assert!(!spend(opening, east));
        assert_eq!(writes.get(), 1);
    }

    #[test]
    fn m46f_edit_at_old_opening_replans_only_live_offers_after_clock_steps() {
        const H: i64 = 3600;
        let scope = sample_scope();
        let release = release(77);
        let utc = |_| Some(0);
        let old = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let edited = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(23, 22)),
            ..old
        };
        let mut book = AutomaticUpdateBook::default();
        let mut make_candidate = |app| {
            let offer = book.publish(scope.owner, scope.login_epoch, app, Some(release.clone())).unwrap();
            let mut request = native_request();
            request.app_id = app;
            DeferredAutomatic::new(scope, offer, request, release.clone())
        };
        let mut live = make_candidate(42);
        let mut cancelled = make_candidate(43);
        let booked = |book: &AutomaticUpdateBook, app, at, rule| {
            book.booked(scope.owner, scope.login_epoch, app, Path::new("fixture-library"),
                &release, rule, at, utc).map(|b| b.opening.unix)
        };
        let old_open = 22 * H;
        for row in [&mut live, &mut cancelled] {
            assert!(row.arm((&old, 8), old_open - 1, utc));
            assert_eq!(booked(&book, row.request.app_id, old_open - 1, (&old, 8)), Some(old_open));
            assert!(allows(&old, || clock(22, 0)));
            // The edit makes that exact instant the new closing edge.
            assert!(!allows(&edited, || clock(22, 0)));
            assert_eq!(booked(&book, row.request.app_id, old_open - 1, (&edited, 9)), None);
            assert!(row.arm((&edited, 9), old_open, utc));
            assert_eq!(booked(&book, row.request.app_id, old_open, (&edited, 9)), Some(23 * H));
        }

        book.revoke(43);
        assert_eq!(booked(&book, 43, old_open, (&edited, 9)), None);
        // Skip past the whole overnight window to the next exact close.
        let next_close = 46 * H;
        assert!(live.arm((&edited, 9), next_close, utc));
        assert_eq!(booked(&book, 42, next_close, (&edited, 9)), Some(47 * H));
        assert!(!cancelled.arm((&edited, 9), next_close, utc));
        assert!(cancelled.deadline().is_none());

        // Back across midnight: retire the future observation and rebook the
        // same live capability, not the revoked sibling or a replacement.
        let rewind = 23 * H - 1;
        assert_eq!(booked(&book, 42, rewind, (&edited, 9)), None);
        assert!(live.arm((&edited, 9), rewind, utc));
        assert_eq!(booked(&book, 42, rewind, (&edited, 9)), Some(23 * H));
        let mut writes = vec![];
        let mut poll = |row: &mut DeferredAutomatic, now| {
            if row.arm((&edited, 9), now, utc) { return false; }
            let minute = now.rem_euclid(24 * H) / 60;
            let app = row.request.app_id;
            row.intent.admit(scope, app, Some(&row.release), || {
                admit(&edited, || clock((minute / 60) as u8, (minute % 60) as u8),
                    || writes.push(app)).is_some()
            })
        };
        assert!(!poll(&mut live, rewind));
        assert!(poll(&mut live, 23 * H)); // inclusive start
        assert!(!poll(&mut cancelled, 23 * H));
        assert!(!poll(&mut live, 24 * H)); // repeated wake, still in window
        assert!(!poll(&mut cancelled, 24 * H));
        assert_eq!(writes, vec![42]);
    }

    #[test]
    fn m46f_held_window_edit_and_wait_cancel_cannot_restore_stale_tickets() {
        use crate::{HeldReconnectOutcome as Outcome, Link, ReconnectSweep};
        const H: i64 = 3600;
        const CLOSE: i64 = 30 * H;
        const OPEN: i64 = 46 * H;
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let (owner, login, generation, visit) = (12, 4, 9, 2);
        let mut sweep = ReconnectSweep::default();
        sweep.link(owner, Link::Online, None, None, []);
        sweep.link(owner, Link::Reconnecting { attempt: 1, retry_in: 2 }, None, None, []);
        sweep.link(owner, Link::Online, None, Some(generation), [41, 42, 43]);
        sweep.logged_in(owner, Some(generation));
        // The caller supplies current held-ticket eligibility; 43 has no
        // reconnect authority (e.g. a manually paused transfer).
        let cancelled = Cell::new(false);
        let valid = |key| key == 41 || (key == 42 && !cancelled.get());
        let utc = |_| Some(0);
        let phase = |at| move |w: HeldReopening| w.phase(&policy, 8, at, utc);
        for key in [41, 42] {
            let issue = sweep.issue(owner, login, visit, valid, phase(CLOSE)).unwrap();
            assert_eq!(issue.ticket, key);
            let refusal = reconnect_admission_at(&policy, 8, issue.reopening, Some(CLOSE), utc,
                || panic!("exact close cannot write")).unwrap_err();
            assert!(matches!(refusal, Outcome::WindowNotCommitted(_)));
            sweep.receive(issue, refusal);
        }

        assert!(sweep.issue(owner, login, visit, valid, phase(OPEN - 1)).is_none());
        cancelled.set(true);
        assert!(sweep.issue(owner, login, visit, valid, phase(OPEN - 1)).is_none());
        cancelled.set(false); // an identical-looking later row is not the cancelled issue
        let retry = sweep.issue(owner, login, visit, valid, phase(OPEN)).unwrap();
        assert_eq!(retry.ticket, 41);

        // Now edit exactly at 22:00. It is also the new inclusive start,
        // but this issued held capability belongs to the earlier revision.
        let changed = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 7)),
            ..policy
        };
        assert!(allows(&changed, || clock(22, 0)));
        assert!(matches!(reconnect_admission_at(&changed, 9, retry.reopening, Some(OPEN), utc,
            || panic!("obsolete revision cannot write")), Err(Outcome::Settled)));
        // Editing back to the very same endpoints cannot restore the revision either.
        assert!(matches!(reconnect_admission_at(&policy, 10, retry.reopening, Some(OPEN), utc,
            || panic!("recreated endpoints cannot renew the old revision")), Err(Outcome::Settled)));
        sweep.receive(retry, Outcome::Settled);
        // Clock rewind and a later policy edit back to the same endpoints
        // must not resurrect either original issue.
        assert!(sweep.issue(owner, login, visit, valid, phase(OPEN - 1)).is_none());
        assert!(sweep.issue(owner, login, visit, valid, |w| w.phase(&policy, 10, OPEN, utc)).is_none());
    }

    #[test]
    fn m57c_overnight_clock_loss_retires_readout_and_held_wake_before_rebook() {
        use crate::{HeldReconnectOutcome::{Settled, WindowNotCommitted}, Link, ReconnectSweep};
        const DAY: i64 = 86_400;
        const OLD_OPEN: i64 = DAY - 30 * 60;
        const OLD_CLOSE: i64 = DAY + 15 * 60;
        const NEW_OPEN: i64 = DAY + 30 * 60;
        let utc = |_| Some(0);
        let west = |_| Some(-3600);
        let no_clock = |_| None;
        let missing_future = |unix| if unix == NEW_OPEN { None } else { Some(-3600) };
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::new(
                LocalClockTime::new(23, 30), LocalClockTime::new(0, 15),
            )),
            ..Default::default()
        };
        let rule = (&policy, 7);
        let scope = sample_scope();
        let release = release(77);
        let mut book = AutomaticUpdateBook::default();
        let intent = book.publish(scope.owner, scope.login_epoch, 42, Some(release.clone())).unwrap();
        let mut candidate = DeferredAutomatic::new(scope, intent.clone(), native_request(), release.clone());
        let readout = |now, offset: fn(i64) -> Option<i32>| {
            book.booked(scope.owner, scope.login_epoch, 42, Path::new("fixture-library"), &release, rule, now, offset)
                .map(|plan| plan.opening.unix)
        };
        let deadline = |unix| std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix as u64);
        let observed = OLD_OPEN - 120;
        assert!(candidate.arm(rule, observed, utc));
        assert_eq!(readout(observed, utc), Some(OLD_OPEN));
        assert_eq!(candidate.deadline(), Some(deadline(OLD_OPEN)));

        // A held transfer has a separate, single-window reconnect capability.
        const TICKET: u64 = 17;
        let mut sweep = ReconnectSweep::default();
        sweep.link(scope.owner, Link::Online, None, None, []);
        sweep.link(scope.owner, Link::Reconnecting { attempt: 1, retry_in: 1 }, None, None, []);
        sweep.link(scope.owner, Link::Online, None, Some(scope.generation), [TICKET]);
        sweep.logged_in(scope.owner, Some(scope.generation));
        let poll_held = |sweep: &mut ReconnectSweep, now, offset: fn(i64) -> Option<i32>| {
            sweep.issue(scope.owner, scope.login_epoch, 2, |ticket| ticket == TICKET,
                |held| held.phase(&policy, rule.1, now, offset))
        };
        let initial = poll_held(&mut sweep, observed, utc).unwrap();
        let receipt = reconnect_admission_at(&policy, rule.1, initial.reopening, Some(observed), utc,
            || -> () { panic!("closed reconnect is not a write") });
        assert!(matches!(&receipt, Err(WindowNotCommitted(_))));
        sweep.receive(initial, receipt.unwrap_err());

        // While the old timer would otherwise be valid, hide it and remove
        // the actor's wake on clock loss without consuming the live offer.
        let lost = OLD_OPEN - 1;
        assert_eq!(readout(lost, no_clock), None);
        assert!(!candidate.arm(rule, lost, no_clock));
        assert_eq!(candidate.deadline(), None, "unreadable clock must retire the old actor timer");
        assert!(intent.current(scope, 42, Some(&release)));
        assert!(poll_held(&mut sweep, lost, no_clock).is_none());
        assert!(poll_held(&mut sweep, OLD_OPEN, utc).is_none(),
            "a recovered clock within the retired interval cannot revive its held ticket");
        let spent = Cell::new(0);
        let attempt = |clock| intent.admit(scope, 42, Some(&release), || {
            super::admit(&policy, || clock, || spent.set(spent.get() + 1)).is_some()
        });
        assert!(!attempt(None));

        // Recovery missed the original window. A revised, known current
        // offset is not enough when sampling the next opening still fails.
        assert!(!candidate.arm(rule, OLD_CLOSE, missing_future));
        assert_eq!(candidate.deadline(), None);
        assert_eq!(readout(OLD_CLOSE, missing_future), None);
        assert!(!attempt(clock(23, 15)));
        assert_eq!(spent.get(), 0);
        assert!(candidate.arm(rule, OLD_CLOSE, west));
        assert_eq!(readout(OLD_CLOSE, west), Some(NEW_OPEN));
        assert_eq!(candidate.deadline(), Some(deadline(NEW_OPEN)));
        assert!(!candidate.arm(rule, NEW_OPEN, west));
        assert_eq!(readout(NEW_OPEN, west), None);
        assert!(attempt(clock(23, 30)));
        assert!(!attempt(clock(0, 0)));
        assert!(poll_held(&mut sweep, NEW_OPEN, west).is_none());
        // A later clock correction back into the original UTC window may not
        // resurrect the retired held attempt or the consumed automatic offer.
        assert!(poll_held(&mut sweep, OLD_OPEN, utc).is_none());
        assert!(!candidate.arm(rule, lost, utc));
        assert_eq!(candidate.deadline(), None);
        assert_eq!(spent.get(), 1);
        assert_eq!(reconnect_admission_at(&policy, rule.1, None, None, no_clock,
            || -> () { panic!("unreadable civil time grants no reconnect") }), Err(Settled));
    }

    #[test]
    fn m48j_revoked_publication_does_not_supply_actor_deadline_across_week() {
        // Sunday 2027-01-03 UTC, followed by Monday; the policy is daily.
        const H: i64 = 3600;
        const SUN: i64 = 1_798_934_400;
        let scope = sample_scope();
        let release = release(77);
        let utc = |_| Some(0);
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let mut book = AutomaticUpdateBook::default();
        let rule = (&policy, 1);
        let make = |book: &mut AutomaticUpdateBook, app| {
            let intent = book.publish(scope.owner, scope.login_epoch, app, Some(release.clone())).unwrap();
            let mut request = native_request();
            request.app_id = app;
            DeferredAutomatic::new(scope, intent, request, release.clone())
        };
        let deadline = |unix| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(unix));
        let mut cancelled = make(&mut book, 42);
        let mut survivor = make(&mut book, 43);
        assert!(cancelled.arm(rule, SUN + 22*H - 1, utc));
        assert!(survivor.arm(rule, SUN + 22*H - 1, utc));
        assert_eq!(cancelled.deadline(), deadline((SUN + 22*H) as u64));
        book.revoke(42); // current manual pause/cancel retires just this publication

        // Still holding the old candidate in actor memory cannot wake its clock.
        assert_eq!(cancelled.deadline(), None);
        let mon_close = SUN + 30*H; // missed the entire opening while offline
        assert!(survivor.arm(rule, mon_close, utc));
        assert_eq!(survivor.deadline(), deadline((SUN + 46*H) as u64));
        assert!(!cancelled.arm(rule, mon_close, utc));
        let writes = Cell::new(0);
        let admit = |c: &DeferredAutomatic| {
            c.intent.admit(scope, c.request.app_id, Some(&c.release), || {
                super::admit(&policy, || clock(22, 0), || writes.set(writes.get() + 1)).is_some()
            })
        };
        assert!(!admit(&cancelled));
        assert!(!survivor.arm(rule, SUN + 46*H, utc));
        assert!(admit(&survivor));
        assert!(!admit(&survivor));
        assert_eq!(writes.get(), 1);
    }

    #[test]
    fn m48j_matching_window_cannot_rearm_superseded_clock() {
        let scope = sample_scope();
        let old_release = release(77);
        let new_release = release(78);
        let now = 12*3600;
        let utc = |_| Some(0);
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let mut book = AutomaticUpdateBook::default();
        let rule = (&policy, 1);
        let old = book.publish(scope.owner, scope.login_epoch, 42, Some(old_release.clone())).unwrap();
        let mut old = DeferredAutomatic::new(scope, old, native_request(), old_release);
        assert!(old.arm(rule, now, utc));
        assert!(old.arm(rule, now + 30, utc)); // same live publication still coalesces
        let next = book.publish(scope.owner, scope.login_epoch, 42, Some(new_release.clone())).unwrap();
        let mut replacement = DeferredAutomatic::new(scope, next, native_request(), new_release);
        assert!(replacement.arm(rule, now + 31, utc));
        assert!(!old.arm(rule, now + 32, utc)); // old clock/revision are unchanged
        assert_eq!(old.deadline(), None);
        assert!(replacement.deadline().is_some()); // old retirement leaves replacement intact
        book.clear();
        assert_eq!(replacement.deadline(), None); // session end; candidate may not have polled
    }

    #[test]
    fn m49r_equal_midnight_window_retires_old_label_and_held_receipt() {
        use crate::HeldReconnectOutcome::{Settled, WindowNotCommitted};
        const DAY: i64 = 86_400;
        const START: i64 = DAY - 3600; // 23:00
        const END: i64 = DAY + 3600; // 01:00 following day
        let utc = |_| Some(0);
        let scope = sample_scope();
        let release = release(77);
        let night = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(23, 1)),
            ..Default::default()
        };
        let equal = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(0, 0)),
            ..night
        };
        // The real settings adapter maps an enabled but equal-hours window
        // to an automatic stop, rather than unrestricted time.
        let equal_from_settings = ThrottlePolicy {
            auto_updates_enabled: false,
            allowed_window: None,
            ..night
        };
        let mut book = AutomaticUpdateBook::default();
        let intent = book
            .publish(scope.owner, scope.login_epoch, 42, Some(release.clone()))
            .unwrap();
        let mut candidate =
            DeferredAutomatic::new(scope, intent.clone(), native_request(), release.clone());
        let readback = |rule, now| {
            book.booked(
                scope.owner,
                scope.login_epoch,
                42,
                Path::new("fixture-library"),
                &release,
                rule,
                now,
                utc,
            )
            .map(|booking| booking.opening.unix)
        };
        let deadline = |unix: i64| {
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(unix as u64))
        };
        let writes = Cell::new(0);
        let write = || writes.set(writes.get() + 1);
        let observed = START - 1;
        let Err(WindowNotCommitted(held)) =
            reconnect_admission_at(&night, 20, None, Some(observed), utc, write)
        else {
            panic!("closed original window must reserve the first real reopening");
        };
        assert!(candidate.arm((&night, 20), observed, utc));
        assert_eq!(readback((&night, 20), observed), Some(START));
        assert_eq!(candidate.deadline(), deadline(START));
        // Before the actor sees any edit, the same endpoints are restored
        // under a newer revision. The old timer must not supply the label.
        assert_eq!(readback((&night, 22), observed), None);
        // Clock leaps over the old opening to midnight while the edited
        // window has equal endpoints. Neither form grants a new write.
        for closed in [&equal, &equal_from_settings] {
            assert_eq!(readback((closed, 21), DAY), None);
            assert!(admit(closed, || clock(0, 0), write).is_none());
            assert!(matches!(
                reconnect_admission_at(closed, 21, Some(held), Some(DAY), utc, write),
                Err(Settled)
            ));
            assert!(matches!(
                reconnect_admission_at(closed, 21, None, Some(DAY), utc, write),
                Err(Settled)
            ));
            assert!(!candidate.arm((closed, 21), DAY, utc));
            assert!(candidate.deadline().is_none());
        }
        assert_eq!(writes.get(), 0);
        // Restore after the exact close, then rewind into the old interval.
        // Recompute the live offer; the old held capability cannot follow.
        assert!(candidate.arm((&night, 22), END, utc));
        assert_eq!(readback((&night, 22), END), Some(DAY + START));
        assert_eq!(candidate.deadline(), deadline(DAY + START));
        assert_eq!(readback((&night, 22), DAY), None);
        assert!(matches!(
            reconnect_admission_at(&night, 22, Some(held), Some(DAY), utc, write),
            Err(Settled)
        ));
        assert!(!candidate.arm((&night, 22), DAY, utc));
        assert!(candidate.deadline().is_none());
        assert_eq!(writes.get(), 0, "an open time or display read is not a queue write");
        assert!(intent.admit(scope, 42, Some(&release), || {
            admit(&night, || clock(0, 0), write).is_some()
        }));
        assert!(!intent.admit(scope, 42, Some(&release), || {
            admit(&night, || clock(0, 0), write).is_some()
        }));
        assert_eq!(writes.get(), 1);
    }
}
