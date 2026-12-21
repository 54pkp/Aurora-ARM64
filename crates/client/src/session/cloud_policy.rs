//! Automatic synchronization follows both the global setting and persistent
//! per-game exclusions. An explicit one-off sync uses a separate path.
use model::AppId;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

/// Producer and consumer share this gate. Enqueue can revoke, only dequeue
/// can authorize. Each engine has a separate counter and grant table.
#[derive(Default)]
struct Gate {
    account: Option<model::SteamId>,
    modern: bool,
    revision: u64,
    login_floor: u64,
    root: Option<std::path::PathBuf>,
    root_floor: u64,
    root_lifetime: Arc<()>,
    grants: HashMap<AppId, Arc<()>>,
    runtime: Weak<Mutex<crate::cloud::CloudRuntimeSummary>>,
}

#[derive(Clone, Default)]
pub(crate) struct Inbox(Arc<Mutex<Gate>>);

impl crate::Client {
    /// Accept an already-admitted desktop event only for the same live policy.
    /// The readout handle itself cannot synthesize a cloud result.
    pub fn observe_cloud_runtime(&self, view: &crate::cloud::CloudRuntimeView, owner: model::SteamId,
        before: &crate::State, event: &crate::Event) {
        if self.cloud_runtime_view(owner).is_some_and(|current| current.same_login(view)) {
            view.observe(before, event);
        }
    }

    /// Returns only a weak, readout-scoped handle. A previous login (even the
    /// same Steam ID) cannot update or read its successor's snapshot.
    pub fn cloud_runtime_view(&self, owner: model::SteamId) -> Option<crate::cloud::CloudRuntimeView> {
        let crate::ClientTx::Engine(_, inbox) = &self.tx else { return None };
        let g = inbox.lock();
        (owner != 0 && g.account == Some(owner) && g.runtime.strong_count() != 0)
            .then(|| crate::cloud::CloudRuntimeView(g.runtime.clone()))
    }
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Gate> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn login(&self, account: model::SteamId) -> Policy {
        let mut g = self.lock();
        g.account = Some(account);
        g.revision += 1;
        g.login_floor = g.revision;
        g.modern = false;
        g.root = None;
        g.root_floor = 0;
        g.root_lifetime = Arc::default();
        g.grants.clear();
        if let Some(old) = g.runtime.upgrade() && let Ok(mut old) = old.lock() { *old = Default::default(); }
        let runtime = Arc::new(Mutex::new(crate::cloud::CloudRuntimeSummary { owner: account, ..Default::default() }));
        g.runtime = Arc::downgrade(&runtime);
        Policy { inbox: self.clone(), _runtime: runtime, ..Default::default() }
    }

    pub(super) fn revision(&self) -> u64 {
        self.lock().revision
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn issue(&self, owner: Option<model::SteamId>, enabled: bool, disabled: &[AppId]) -> u64 {
        self.issue_at(owner, enabled, disabled, None)
    }

    pub(super) fn issue_at(
        &self, owner: Option<model::SteamId>, enabled: bool, disabled: &[AppId], root: Option<&std::path::Path>,
    ) -> u64 {
        let mut g = self.lock();
        if g.account.is_none() || owner.map_or(g.modern, |a| g.account != Some(a)) {
            return 0;
        }
        g.modern |= owner.is_some();
        g.revision += 1;
        // An empty fallback root can become a real library after a drive
        // recovers. Revoke old transfers at enqueue, even for A -> B -> A.
        if g.root.as_deref() != root {
            g.root = root.map(std::path::Path::to_owned);
            g.root_floor = g.revision;
            if let Some(runtime) = g.runtime.upgrade() && let Ok(mut summary) = runtime.lock() {
                summary.active.clear();
                summary.conflicts.clear();
            }
            g.root_lifetime = Arc::default();
        }
        g.grants.retain(|id, grant| enabled && !disabled.contains(id) && Arc::weak_count(grant) > 0);
        g.revision
    }
}

#[derive(Default)]
pub(super) struct Policy {
    _runtime: Arc<Mutex<crate::cloud::CloudRuntimeSummary>>,
    inbox: Inbox,
    accepted: u64,
    enabled: bool,
    disabled: HashSet<AppId>,
    connection: Arc<()>,
    skipped: HashSet<AppId>,
    exits: HashMap<AppId, Permit>,
}

pub(super) struct Permit {
    grant: Weak<()>,
    connection: Option<Weak<()>>,
    root: Option<Weak<()>>,
}

impl Permit {
    pub(super) fn valid(&self) -> bool {
        self.grant.strong_count() > 0
            && self.connection.as_ref().is_none_or(|w| w.strong_count() > 0)
            && self.root.as_ref().is_none_or(|w| w.strong_count() > 0)
    }
}

impl Policy {
    pub(super) fn disconnect(&mut self) {
        // Keep offline choices and eligible running games, but retire every
        // transfer immediately, even if no successful reconnect ever follows.
        self.connection = Arc::default();
        if let Ok(mut summary) = self._runtime.lock() {
            summary.online = false;
            summary.active.clear();
            summary.conflicts.clear();
            summary.awaiting_queue_owner = false;
        }
    }

    pub(super) fn reconnect(&mut self) {
        self.disconnect();
        let mut g = self.inbox.lock();
        g.revision += 1;
        g.login_floor = g.revision;
    }

    pub(super) fn belongs(&self, issued: u64) -> bool {
        let g = self.inbox.lock();
        issued != 0 && (g.login_floor..=g.revision).contains(&issued)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn manual(&self) -> Permit {
        self.manual_at(self.inbox.revision()).unwrap_or_else(|| Permit {
            grant: Weak::new(), connection: None, root: None,
        })
    }

    // Explicit work ignores auto preferences, never a change of target.
    pub(super) fn manual_at(&self, issued: u64) -> Option<Permit> {
        let g = self.inbox.lock();
        if issued < g.root_floor || self.accepted < g.root_floor
            || !(g.login_floor..=g.revision).contains(&issued) || issued == 0
        {
            return None;
        }
        Some(Permit {
            grant: Arc::downgrade(&self.connection),
            connection: None,
            root: Some(Arc::downgrade(&g.root_lifetime)),
        })
    }

    pub(super) fn apply(&mut self, revision: u64, enabled: bool, disabled: Vec<AppId>) -> bool {
        if revision == 0 || self.inbox.lock().revision != revision {
            return false;
        }
        self.accepted = revision;
        self.enabled = enabled;
        self.disabled = disabled.into_iter().collect();
        true
    }

    #[cfg(test)]
    fn configure(&mut self, enabled: bool, disabled: Vec<AppId>) {
        self.inbox.lock().account = Some(1);
        let rev = self.inbox.issue(Some(1), enabled, &disabled);
        assert!(self.apply(rev, enabled, disabled));
    }

    pub(super) fn ready(&self) -> bool {
        self.accepted != 0 && self.accepted == self.inbox.lock().revision
    }

    pub(super) fn enabled(&self, app: AppId) -> bool {
        self.enabled && !self.disabled.contains(&app) && self.ready()
    }

    pub(super) fn same_revision(&self, revision: u64) -> bool {
        revision != 0 && self.inbox.revision() == revision
    }

    pub(super) fn current(&self, revision: u64, app: AppId) -> bool {
        self.accepted == revision && self.enabled(app)
    }

    pub(super) fn can_retry(&self, app: AppId) -> bool {
        self.enabled(app) && !self.skipped.contains(&app)
    }

    fn grant(&self, app: AppId) -> Option<Permit> {
        let mut g = self.inbox.lock();
        if !self.enabled || self.disabled.contains(&app) || self.accepted != g.revision {
            return None;
        }
        let w = Arc::downgrade(g.grants.entry(app).or_default());
        Some(Permit {
            grant: w,
            connection: Some(Arc::downgrade(&self.connection)),
            root: Some(Arc::downgrade(&g.root_lifetime)),
        })
    }

    pub(super) fn permit(&self, app: AppId) -> Option<Permit> {
        if self.skipped.contains(&app) { return None; }
        self.grant(app)
    }

    pub(super) fn preflight(&self, app: AppId) -> Option<Permit> {
        self.grant(app)
    }

    pub(super) fn started(&mut self, app: AppId, automatic: bool) {
        let checked = automatic.then(|| self.preflight(app)).flatten();
        self.started_with(app, checked);
    }

    // The initial save scan can outlast a redundant preference refresh.
    // Consume only this game's still-live preflight under the enqueue lock.
    // Rotate its grant to invalidate transfers waiting from before launch.
    pub(super) fn started_with(&mut self, app: AppId, checked: Option<Permit>) {
        let mut g = self.inbox.lock();
        let eligible = checked.is_some_and(|p| p.valid() && g.grants.get(&app)
            .is_some_and(|current| Weak::ptr_eq(&p.grant, &Arc::downgrade(current))));
        g.grants.remove(&app);
        self.exits.remove(&app);
        if eligible {
            self.skipped.remove(&app);
            // The exit may stage the original Run offline. Sending it
            // still needs a fresh grant for the active connection.
            self.exits.insert(app, Permit {
                grant: Arc::downgrade(g.grants.entry(app).or_default()),
                connection: None,
                root: None,
            });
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
mod queued_regressions {
    use super::super::Queued;
    use super::{Inbox, Policy};
    use crate::{Command, LaunchArgs, cloud::Mode};

    fn prefs(inbox: &Inbox, account: u64, enabled: bool, disabled: Vec<u32>) -> Queued {
        Queued::new(Command::CloudPreferences { account, enabled, disabled, steam_root: None }, inbox)
    }

    fn accept(policy: &mut Policy, queued: Queued) -> bool {
        let Command::CloudPreferences { enabled, disabled, .. } = queued.command else { unreachable!() };
        policy.apply(queued.cloud_revision, enabled, disabled)
    }

    #[test]
    fn real_queue_revokes_at_send_and_rejects_stale_or_unscoped_settings() {
        let inbox = Inbox::default();
        let mut p = inbox.login(17);
        assert!(accept(&mut p, prefs(&inbox, 17, true, vec![])));
        let old = p.permit(7).unwrap();
        let other = p.permit(8).unwrap();
        let stale = prefs(&inbox, 17, true, vec![]);
        let off = prefs(&inbox, 17, true, vec![7]);
        assert!(!old.valid() && other.valid() && !p.can_retry(7));
        assert!(!accept(&mut p, stale));
        assert!(accept(&mut p, off));
        assert!(!accept(&mut p, prefs(&inbox, 99, true, vec![])));
        let legacy = Queued::new(Command::CloudSettings { steam_root: None, disabled: vec![] }, &inbox);
        assert!(!p.apply(legacy.cloud_revision, true, vec![]));
        assert!(!p.enabled(7) && p.enabled(8));
        let global_off = prefs(&inbox, 17, false, vec![7]);
        assert!(!other.valid());
        assert!(accept(&mut p, global_off));
        assert!(accept(&mut p, prefs(&inbox, 17, true, vec![7])));
        assert!(!old.valid() && !other.valid() && !p.enabled(7) && p.enabled(8));
    }

    #[test]
    fn queued_conflict_and_play_anyway_cannot_survive_reconnect() {
        let inbox = Inbox::default();
        let mut p = inbox.login(17);
        assert!(accept(&mut p, prefs(&inbox, 17, true, vec![])));
        let decision = Queued::new(Command::CloudSync {
            app_id: 7, install_dir: Default::default(), mode: Mode::Sync,
            keep_local: vec![], keep_cloud: vec![], then_launch: Some(LaunchArgs::default()),
        }, &inbox);
        let skip = Queued::new(Command::LaunchWithoutCloud {
            app_id: 7, install_dir: Default::default(), args: LaunchArgs::default().without_automatic_cloud(),
        }, &inbox);
        assert!(p.current(decision.cloud_revision, 7) && p.same_revision(skip.cloud_revision));
        let transfer = p.preflight(7).unwrap();
        let previous = prefs(&inbox, 17, true, vec![]);
        p.reconnect();
        assert!(!transfer.valid() && !p.can_retry(7) && !accept(&mut p, previous));
        assert!(accept(&mut p, prefs(&inbox, 17, true, vec![])));
        assert!(!p.current(decision.cloud_revision, 7) && !p.same_revision(skip.cloud_revision));
        let waiting = p.permit(7).unwrap();
        p.started(7, false);
        assert!(!waiting.valid() && !p.finished(7) && !p.can_retry(7));
        assert!(p.preflight(7).is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn readout_is_revoked_by_relogin_even_for_identical_steam_id() {
        let q = Inbox::default();
        let first = q.login(7);
        let old = crate::cloud::CloudRuntimeView(Arc::downgrade(&first._runtime));
        let next = q.login(7);
        let current = crate::cloud::CloudRuntimeView(Arc::downgrade(&next._runtime));
        assert!(!current.same_login(&old));
        assert!(old.snapshot().is_none());
        assert_eq!(current.snapshot().unwrap().owner, 7);
        drop(next);
        assert!(current.snapshot().is_none());
    }

    #[test]
    fn only_an_accepted_root_change_revokes_manual_and_automatic_work() {
        use std::path::Path;
        let q = Inbox::default();
        let mut p = q.login(17);
        let card = Some(Path::new("card"));
        let first = q.issue_at(Some(17), true, &[], card);
        assert!(p.apply(first, true, vec![]));
        let manual = p.manual_at(first).unwrap();
        let auto = p.permit(7).unwrap();
        assert_eq!(q.issue_at(Some(23), true, &[], None), 0);
        assert_eq!(q.issue_at(None, true, &[], None), 0);
        let same = q.issue_at(Some(17), true, &[8], card);
        assert!(p.apply(same, true, vec![8]) && manual.valid() && auto.valid());
        let off = q.issue_at(Some(17), false, &[], card);
        assert!(p.apply(off, false, vec![]) && manual.valid() && !auto.valid());
        let changed = q.issue_at(Some(17), true, &[], None);
        assert!(!manual.valid() && p.manual_at(changed).is_none());
        assert!(p.apply(changed, true, vec![]));
        let active = p.preflight(7).unwrap();
        let back = q.issue_at(Some(17), true, &[], card);
        assert!(!active.valid() && p.manual_at(first).is_none());
        assert!(p.apply(back, true, vec![]) && p.manual_at(back).unwrap().valid());
        assert!(!manual.valid() && !active.valid() && p.manual_at(first).is_none());
    }


    #[test]
    fn offline_scan_only_retains_the_original_live_game_grant() {
        for change in 0..6 {
            let q = Inbox::default();
            let mut p = q.login(17);
            let first = q.issue(Some(17), true, &[]);
            assert!(p.apply(first, true, vec![]));
            let waiting = p.permit(7).unwrap();
            let checked = p.preflight(if change == 5 { 8 } else { 7 });
            match change {
                1 => { q.issue(Some(17), true, &[8]); }
                2 => { q.issue(Some(17), true, &[7]); }
                3 => { q.issue(Some(17), false, &[]); }
                4 => { q.issue_at(Some(17), true, &[], Some(std::path::Path::new("card"))); }
                _ => {}
            }
            let pending = q.issue(Some(17), true, &[]);
            p.started_with(7, checked);
            assert!(!waiting.valid() && p.permit(7).is_none());
            assert!(p.apply(pending, true, vec![]));
            assert_eq!(p.finished(7), change < 2);
            assert_eq!(p.can_retry(7), change < 2);
        }
    }

    #[test]
    fn explicit_sync_ignores_auto_settings_but_never_reconnects_or_relogs() {
        let q = Inbox::default();
        let mut p = q.login(17);
        let issued = q.issue(Some(17), false, &[]);
        assert!(p.apply(issued, false, vec![]));
        let manual = p.manual();
        assert!(manual.valid() && p.belongs(issued) && p.preflight(7).is_none());
        let refresh = q.issue(Some(17), true, &[7]);
        assert!(p.apply(refresh, true, vec![7]));
        assert!(manual.valid() && p.belongs(issued));
        p.started(8, true);
        let auto = p.preflight(9).unwrap();
        p.disconnect();
        assert!(!manual.valid() && !auto.valid() && p.enabled(8));
        assert!(p.finished(8));
        let offline = q.revision();
        p.reconnect();
        assert!(!p.belongs(issued) && !p.belongs(offline) && !p.ready());
        let current = q.revision();
        let retry = p.manual();
        assert!(p.belongs(current) && retry.valid());
        drop(p);
        let next = q.login(17);
        assert!(!retry.valid() && !next.belongs(current));
        let issued = q.revision();
        let other = q.login(23);
        assert!(!other.belongs(issued) && !other.belongs(0));
    }

    #[test]
    fn queued_off_revokes_before_dequeue_and_old_on_cannot_overtake() {
        let q = Inbox::default();
        let mut p = q.login(17);
        let first = q.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        let old = p.permit(7).unwrap();
        let off = q.issue(Some(17), false, &[]);
        assert!(!old.valid() && !p.can_retry(7));
        let on = q.issue(Some(17), true, &[7]);
        assert!(!p.apply(off, false, vec![]));
        assert!(p.apply(on, true, vec![7]));
        assert!(!p.apply(first, true, vec![]));
        assert_eq!(q.issue(None, true, &[]), 0);
        assert_eq!(q.issue(Some(5), true, &[]), 0);
        assert!(!p.can_retry(7) && p.can_retry(8));
        // A local-only launch (including an anti-cheat confirmation) is
        // still valid when this game has automatic cloud turned off.
        assert!(p.same_revision(on) && !p.current(on, 7));
        assert!(!p.same_revision(off));
    }

    #[test]
    fn reconnect_waits_for_this_login_and_preserves_eligible_live_exit() {
        let q = Inbox::default();
        let mut p = q.login(17);
        let first = q.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        p.started(9, true);
        let old = p.permit(7).unwrap();
        let queued = q.issue(Some(17), true, &[]);
        p.reconnect();
        assert!(!p.apply(queued, true, vec![]));
        assert!(!old.valid() && !p.ready() && !p.can_retry(7));
        let current = q.issue(Some(17), true, &[7]);
        assert!(p.apply(current, true, vec![7]));
        assert!(p.finished(9) && !p.can_retry(7));
        let foreign = q.issue(Some(17), true, &[]);
        drop(p);
        let mut next = q.login(23);
        assert!(!next.apply(foreign, true, vec![]));
        assert!(!next.enabled(7));
    }

    #[test]
    fn skip_revokes_waiters_but_next_explicit_play_can_check() {
        let mut p = Policy::default();
        p.configure(true, vec![]);
        let old = p.permit(3).unwrap();
        let other = p.permit(4).unwrap();
        p.started(3, false);
        assert!(!old.valid() && other.valid() && p.permit(3).is_none());
        assert!(!p.finished(3) && p.preflight(3).is_some());
        p.started(3, true);
        assert!(p.finished(3));
    }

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
