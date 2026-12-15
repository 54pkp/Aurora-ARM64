//! Automatic synchronization follows both the global setting and persistent
//! per-game exclusions. An explicit one-off sync uses a separate path.
use model::AppId;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

#[derive(Default)]
pub(super) struct Policy {
    // A new session has no authority until the UI provides this account's settings.
    enabled: bool,
    disabled: HashSet<AppId>,
    // Old permits are invalid even if the same option is later switched back on.
    grants: Mutex<HashMap<AppId, Arc<()>>>,
    // Do not upload saves at the end of a session the player chose not to sync.
    skipped: HashSet<AppId>,
    exits: HashMap<AppId, Permit>,
}

pub(super) struct Permit(Weak<()>);

impl Permit {
    pub(super) fn valid(&self) -> bool {
        self.0.upgrade().is_some()
    }
}

impl Policy {
    pub(super) fn configure(&mut self, enabled: bool, disabled: Vec<AppId>) {
        self.enabled = enabled;
        self.disabled = disabled.into_iter().collect();
        let grants = self.grants.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner());
        grants.retain(|id, grant| enabled && !self.disabled.contains(id) && Arc::weak_count(grant) != 0);
    }

    pub(super) fn enabled(&self, app: AppId) -> bool {
        self.enabled && !self.disabled.contains(&app)
    }

    pub(super) fn can_retry(&self, app: AppId) -> bool {
        self.enabled(app) && !self.skipped.contains(&app)
    }

    pub(super) fn permit(&self, app: AppId) -> Option<Permit> {
        if !self.enabled(app) {
            return None;
        }
        let mut grants = self.grants.lock().ok()?;
        let grant = grants.entry(app).or_default();
        Some(Permit(Arc::downgrade(grant)))
    }

    pub(super) fn started(&mut self, app: AppId, automatic: bool) {
        self.exits.remove(&app);
        if let Some(permit) = automatic.then(|| self.permit(app)).flatten() {
            self.skipped.remove(&app);
            self.exits.insert(app, permit);
        } else {
            self.skipped.insert(app);
        }
    }

    /// A confirmed exit is necessary but does not itself authorize an upload.
    pub(super) fn finished(&mut self, app: AppId) -> bool {
        let authorized = self.exits.remove(&app).is_some_and(|p| p.valid());
        if !authorized {
            self.skipped.insert(app);
        }
        authorized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_global_does_not_depend_on_the_current_library_snapshot() {
        let mut policy = Policy::default();
        assert!(!policy.enabled(42));
        policy.configure(false, vec![7]);
        assert!(!policy.enabled(99));
        assert!(policy.permit(99).is_none());
        policy.configure(true, vec![7]);
        assert!(!policy.enabled(7));
        assert!(policy.enabled(99));
    }

    #[test]
    fn settings_refresh_preserves_current_work_but_revocation_is_final() {
        let mut policy = Policy::default();
        policy.configure(true, vec![]);
        let first = policy.permit(42).unwrap();
        let second = policy.permit(3).unwrap();
        policy.configure(true, vec![51]);
        assert!(first.valid() && second.valid());
        policy.configure(true, vec![42]);
        policy.configure(true, vec![]);
        assert!(!first.valid() && second.valid());
        assert!(policy.permit(42).unwrap().valid());
        policy.configure(false, vec![]);
        policy.configure(true, vec![]);
        assert!(!second.valid());
        let after = policy.permit(3).unwrap();
        drop(policy);
        assert!(!after.valid());
    }

    #[test]
    fn a_skipped_launch_cannot_upload_on_exit_or_reconnect() {
        let mut policy = Policy::default();
        policy.configure(true, vec![]);
        policy.started(12, false);
        assert!(!policy.finished(12));
        assert!(!policy.can_retry(12));
        assert!(policy.can_retry(13));
        policy.started(12, true);
        assert!(policy.finished(12));
        assert!(policy.can_retry(12));
        assert!(!policy.finished(12));
    }

    #[test]
    fn global_or_game_switch_during_play_never_reauthorizes_the_same_run() {
        for (enabled, disabled) in [(false, vec![]), (true, vec![4])] {
            let mut policy = Policy::default();
            policy.configure(true, vec![]);
            policy.started(4, true);
            policy.started(5, true);
            policy.configure(enabled, disabled);
            policy.configure(true, vec![]);
            assert!(!policy.finished(4));
            assert!(!policy.can_retry(4));
            assert_eq!(policy.finished(5), enabled);
        }
    }

    #[test]
    fn unsupported_or_unconfirmed_game_does_not_acquire_permission_later() {
        let mut policy = Policy::default();
        policy.started(77, true);
        policy.configure(true, vec![]);
        assert!(!policy.finished(77));
        policy.started(78, false);
        assert!(!policy.finished(78));
        assert!(!policy.finished(66));
    }
}
