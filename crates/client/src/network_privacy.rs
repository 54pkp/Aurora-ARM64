//! Owner-scoped in-memory intent for new managed Steamclient launches only.
//! This grants no network operation; the game-side policy may always deny it.
use std::sync::{Arc, Mutex, Weak};

const NEVER: u8 = 1;
const FRIENDS: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoginKey {
    owner: u64,
    epoch: u64,
}

#[derive(Default)]
struct Preference {
    login: Option<LoginKey>,
    mode: u8,
    roster_revision: u64,
}

impl Preference {
    fn bind(&mut self, key: LoginKey) {
        self.login = (key.owner != 0 && key.epoch != 0).then_some(key);
        self.mode = 0;
        self.roster_revision = 0;
    }

    fn retire(&mut self, key: LoginKey) {
        if self.login == Some(key) {
            *self = Self::default();
        }
    }

    fn publish(&mut self, owner: u64, mode: u8) -> bool {
        if mode > 3 {
            return false;
        }
        if owner == 0 {
            *self = Self::default();
            return true;
        }
        if self.login.is_none_or(|key| key.owner != owner) {
            return false;
        }
        self.mode = mode;
        true
    }

    fn mode_for(&self, key: LoginKey) -> Option<u8> {
        (self.login == Some(key)).then_some(self.mode)
    }

    fn observe_roster(&mut self, key: LoginKey) {
        if self.login == Some(key) {
            self.roster_revision = self.roster_revision.saturating_add(1);
        }
    }

    fn roster_for(&self, key: LoginKey, ready: bool) -> Option<u64> {
        (ready && self.login == Some(key) && (1..u64::MAX).contains(&self.roster_revision))
            .then_some(self.roster_revision)
    }
}

static PREFERENCE: Mutex<Preference> = Mutex::new(Preference {
    login: None,
    mode: 0,
    roster_revision: 0,
});

/// Publish a validated intent for the current login owner. The caller must
/// discard any UI edit from a previous login generation before calling; the
/// actor independently binds and retires its actual generation. Owner 0 clears.
pub fn publish_steam_networking_share_ip(owner: u64, mode: u8) -> bool {
    PREFERENCE.lock().is_ok_and(|mut current| current.publish(owner, mode))
}

/// Exactly the authenticated actor's lifetime, not a cached UI/account name.
#[derive(Default)]
pub(crate) struct LoginLease(Option<LoginKey>);

impl LoginLease {
    pub(crate) fn bind(&mut self, owner: u64, epoch: u64, live: bool) {
        self.retire();
        if live && owner != 0 && epoch != 0 {
            let key = LoginKey { owner, epoch };
            if let Ok(mut current) = PREFERENCE.lock() {
                current.bind(key);
                self.0 = Some(key);
            }
        }
    }

    pub(crate) fn retire(&mut self) {
        if let Some(key) = self.0.take() {
            if let Ok(mut current) = PREFERENCE.lock() {
                current.retire(key);
            }
        }
    }

    pub(crate) fn observe_roster(&self) {
        if let Some(key) = self.0 {
            if let Ok(mut current) = PREFERENCE.lock() {
                current.observe_roster(key);
            }
        }
    }

    pub(crate) fn freeze_launch(&self, live: bool) -> Option<LaunchPolicy> {
        let key = self.0.filter(|_| live)?;
        let current = PREFERENCE.lock().ok()?;
        Some(LaunchPolicy::new(key, current.mode_for(key)?))
    }
}

impl Drop for LoginLease {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Retained only for the actual managed launch. A later UI publication changes
/// future launches, not this immutable mode.
pub(crate) struct LaunchPolicy {
    key: LoginKey,
    mode: u8,
    lifetime: Arc<()>,
}

impl LaunchPolicy {
    fn new(key: LoginKey, mode: u8) -> Self {
        Self { key, mode, lifetime: Arc::new(()) }
    }

    fn receipt_with(&self, current: &Preference, friends_ready: bool) -> LaunchReceipt {
        LaunchReceipt {
            key: self.key,
            mode: self.mode,
            lifetime: Arc::downgrade(&self.lifetime),
            roster: current.roster_for(self.key, friends_ready),
        }
    }

    pub(crate) fn receipt(&self, friends_ready: bool) -> Option<LaunchReceipt> {
        let current = PREFERENCE.lock().ok()?;
        Some(self.receipt_with(&current, friends_ready))
    }
}

/// The asynchronous Hello worker carries no authority beyond the original
/// launch and login, and cannot deliver an old full-roster permission.
pub(crate) struct LaunchReceipt {
    key: LoginKey,
    mode: u8,
    lifetime: Weak<()>,
    roster: Option<u64>,
}

impl LaunchReceipt {
    fn mode_with(&self, current: &Preference) -> u8 {
        if self.lifetime.strong_count() == 0 || current.mode_for(self.key).is_none()
            || self.mode > 3
        {
            return NEVER;
        }
        if self.mode == FRIENDS
            && (self.roster.is_none() || self.roster != current.roster_for(self.key, true))
        {
            return NEVER;
        }
        self.mode
    }

    pub(crate) fn mode(&self) -> u8 {
        PREFERENCE.lock().map_or(NEVER, |current| self.mode_with(&current))
    }
}

pub(crate) fn receipt_mode(receipt: Option<&LaunchReceipt>) -> u8 {
    receipt.map_or(NEVER, LaunchReceipt::mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(owner: u64, epoch: u64) -> LoginKey {
        LoginKey { owner, epoch }
    }

    #[test]
    fn w50_network_privacy_is_owner_generation_scoped_and_invalid_does_not_commit() {
        let mut p = Preference::default();
        let a = key(7, 1);
        assert!(!p.publish(7, 3));
        p.bind(a);
        assert_eq!(p.mode_for(a), Some(0));
        for mode in 0..=3 {
            assert!(p.publish(7, mode));
            assert_eq!(p.mode_for(a), Some(mode));
        }
        assert!(!p.publish(7, 4));
        assert!(!p.publish(8, 3));
        assert_eq!(p.mode_for(a), Some(3));
        let b = key(8, 2);
        p.bind(b);
        p.retire(a);
        assert_eq!(p.mode_for(b), Some(0));
        assert_eq!(p.mode_for(a), None);
        assert!(!p.publish(7, 0));
        assert!(p.publish(8, 2));
        let same_owner_new_login = key(8, 3);
        p.bind(same_owner_new_login);
        assert_eq!(p.mode_for(b), None);
        assert_eq!(p.mode_for(same_owner_new_login), Some(0));
        assert!(p.publish(0, 0));
        assert_eq!(p.mode_for(same_owner_new_login), None);
        assert!(!p.publish(8, 3));
    }

    #[test]
    fn w50_network_privacy_freezes_launch_mode_and_rejects_stale_delivery() {
        let mut p = Preference::default();
        let a = key(7, 1);
        p.bind(a);
        let default = LaunchPolicy::new(a, p.mode_for(a).unwrap());
        assert_eq!(default.receipt_with(&p, false).mode_with(&p), 0);
        assert!(p.publish(7, 3));
        let frozen = LaunchPolicy::new(a, p.mode_for(a).unwrap());
        let r = frozen.receipt_with(&p, false);
        assert!(p.publish(7, 1));
        assert_eq!(r.mode_with(&p), 3);
        let next = LaunchPolicy::new(a, p.mode_for(a).unwrap());
        assert_eq!(next.receipt_with(&p, false).mode_with(&p), 1);
        drop(frozen);
        assert_eq!(r.mode_with(&p), NEVER);
        let old = default.receipt_with(&p, false);
        p.bind(key(7, 2));
        assert_eq!(old.mode_with(&p), NEVER);
        assert_eq!(LaunchPolicy::new(key(7, 2), 9).receipt_with(&p, true).mode_with(&p), NEVER);
    }

    #[test]
    fn w50_network_privacy_friends_needs_current_complete_roster_at_hello_and_delivery() {
        let mut p = Preference::default();
        let a = key(7, 1);
        p.bind(a);
        assert!(p.publish(7, FRIENDS));
        let launch = LaunchPolicy::new(a, p.mode_for(a).unwrap());
        assert_eq!(launch.receipt_with(&p, true).mode_with(&p), NEVER);
        p.observe_roster(a);
        assert_eq!(launch.receipt_with(&p, false).mode_with(&p), NEVER);
        let ready = launch.receipt_with(&p, true);
        assert_eq!(ready.mode_with(&p), FRIENDS);
        p.observe_roster(a);
        assert_eq!(ready.mode_with(&p), NEVER);
        assert_eq!(p.mode_for(a), Some(FRIENDS));
        let fresh = launch.receipt_with(&p, true);
        assert_eq!(fresh.mode_with(&p), FRIENDS);
        p.retire(a);
        assert_eq!(fresh.mode_with(&p), NEVER);
    }
}
