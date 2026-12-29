//! Uncommitted native automatic admission, separate from admitted workers.
use super::{InstallRequest, LocalClockTime, ThrottlePolicy, auto_guard::Release};
use model::SteamId;

fn valid(time: LocalClockTime) -> bool { time.hour < 24 && time.minute < 60 }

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
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().and_then(|dt| libc::time_t::try_from(dt.as_secs()).ok())?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // POSIX writes a local tm into this stack buffer, or returns null.
    let local = unsafe {
        if libc::localtime_r(&unix, tm.as_mut_ptr()).is_null() { return None; }
        tm.assume_init()
    };
    if !(0..24).contains(&local.tm_hour) || !(0..60).contains(&local.tm_min) { return None; }
    Some(LocalClockTime { hour: local.tm_hour as u8, minute: local.tm_min as u8 })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AdmissionScope {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub generation: u64,
}

/// Memory-only uncommitted candidate. Do not pin, publish, encode as a
/// queue row, or promote to a different release while waiting for a window.
pub(crate) struct DeferredAutomatic {
    pub scope: AdmissionScope,
    pub request: InstallRequest,
    pub release: Release,
}

impl DeferredAutomatic {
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
    fn w52_deferred_automatic_candidate_same_owner_epoch_generation_release_only() {
        let scope = AdmissionScope { owner: 12, login_epoch: 4, generation: 9 };
        let release = Release { branch: "public".into(), build_id: 77 };
        let candidate = DeferredAutomatic { scope, request: native_request(), release: release.clone() };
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
}
