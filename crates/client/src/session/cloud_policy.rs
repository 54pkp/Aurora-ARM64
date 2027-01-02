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
    failed_launch: Option<(crate::CloudFailureTicket, u64)>,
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
        if let Some((ticket, _)) = g.failed_launch.take() { ticket.retire(); }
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
        let mut policy = Policy::default();
        policy.inbox = self.clone();
        policy._runtime = runtime;
        policy
    }

    pub(super) fn login_for_link(&self, account: model::SteamId, initially_offline: bool) -> Policy {
        let mut policy = self.login(account);
        if initially_offline {
            // A cold offline login never receives a disconnect event. Give it the
            // same local-only observation rights as a session that lost its link.
            policy.disconnect();
        }
        policy
    }

    pub(super) fn revision(&self) -> u64 {
        self.lock().revision
    }

    pub(crate) fn failed_launch_offer(&self, scope: crate::LaunchScope) -> Option<crate::CloudFailureTicket> {
        let g = self.lock();
        if g.runtime.strong_count() == 0 { return None; }
        let (ticket, revision) = g.failed_launch.as_ref()?;
        (g.account == Some(scope.owner) && *revision == g.revision && ticket.scope == scope)
            .then(|| ticket.clone())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn issue(&self, owner: Option<model::SteamId>, enabled: bool, disabled: &[AppId]) -> u64 {
        self.issue_at(owner, enabled, disabled, None)
    }

    pub(super) fn issue_at(
        &self, owner: Option<model::SteamId>, enabled: bool, disabled: &[AppId], root: Option<&std::path::Path>,
    ) -> u64 {
        let mut g = self.lock();
        if g.account.is_none_or(|account| account == 0) || owner.map_or(g.modern, |a| g.account != Some(a)) {
            return 0;
        }
        if let Some((ticket, _)) = g.failed_launch.take() { ticket.retire(); }
        g.modern |= owner.is_some();
        g.revision += 1;
        // An empty fallback root can become a real library after a drive
        // recovers. Revoke old transfers at enqueue, even for A -> B -> A.
        if g.root.as_deref() != root {
            g.root = root.map(std::path::Path::to_owned);
            g.root_floor = g.revision;
            if let Some(runtime) = g.runtime.upgrade() && let Ok(mut summary) = runtime.lock() {
                summary.root_generation = summary.root_generation.wrapping_add(1);
                summary.active.clear();
                summary.conflicts.clear();
                summary.backups = crate::cloud::BackupInventory::Unchecked;
                summary.backup_apps.clear();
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
    disconnected: bool,
    transport_replaced: bool,
    // Only a confirmed exit from this transport may be retried unattended.
    // The durable queue is data to reconcile, never authority to overwrite.
    uploads: HashMap<AppId, Permit>,
    skipped: HashSet<AppId>,
    exits: HashMap<AppId, Permit>,
}

impl Drop for Policy {
    fn drop(&mut self) {
        let mut g = self.inbox.lock();
        if self.owns_login(&g) {
            if let Some((ticket, _)) = g.failed_launch.take() {
                ticket.retire();
            }
            g.grants.clear();
        }
    }
}

pub(super) struct Permit {
    grant: Weak<()>,
    connection: Weak<()>,
    root: Weak<()>,
    transfer: bool,
}

impl Permit {
    fn same_target(&self) -> bool {
        self.grant.strong_count() > 0 && self.root.strong_count() > 0
    }

    fn same_generation(&self) -> bool {
        self.same_target() && self.connection.strong_count() > 0
    }

    pub(super) fn valid(&self) -> bool {
        self.transfer && self.same_generation()
    }
    /// Only classify an invalid *issued* permit from its actual live witnesses.
    /// A placeholder/unknown permit is interruption, not user cancellation.
    pub(super) fn interruption_issue(&self)->crate::cloud::CloudIssue{
        use crate::cloud::CloudIssue::*;
        if !self.transfer||self.valid(){return Interrupted;}
        if self.connection.strong_count()==0{return SessionChanged;}
        if !self.same_target(){return PermissionChanged;}
        Interrupted
    }
}

impl Policy {
    pub(super) fn disconnect(&mut self) {
        // Keep offline choices and eligible running games, but retire every
        // transfer immediately, even if no successful reconnect ever follows.
        self.retire_failed_launch();
        self.disconnected = true;
        self.transport_replaced = true;
        self.connection = Arc::default();
        self.skipped.extend(self.uploads.keys().copied());
        self.uploads.clear();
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
        if !self.owns_login(&g) { return }
        self.disconnected = false;
        g.revision += 1;
        g.login_floor = g.revision;
    }

    pub(super) fn offer_failed_launch(&self, scope: crate::LaunchScope) -> Option<crate::CloudFailureTicket> {
        let mut g = self.inbox.lock();
        if self.disconnected || !self.owns_login(&g) || g.account != Some(scope.owner)
            || scope.owner == 0 || scope.login_epoch == 0 || scope.app_id == 0
            || scope.turn == 0 || scope.turn == u64::MAX || scope.phase != crate::LaunchPhase::Cloud
            || !self.enabled || self.disabled.contains(&scope.app_id) || self.accepted != g.revision
        { return None; }
        if let Some((previous, _)) = g.failed_launch.take() { previous.retire(); }
        let ticket = crate::CloudFailureTicket::new(scope);
        let revision = g.revision;
        g.failed_launch = Some((ticket.clone(), revision));
        Some(ticket)
    }

    pub(super) fn failed_launch_current(&self, ticket: &crate::CloudFailureTicket, revision: u64) -> bool {
        let g = self.inbox.lock();
        !self.disconnected && self.owns_login(&g) && self.accepted == revision && g.revision == revision
            && g.failed_launch.as_ref().is_some_and(|(current, issued)| *issued == revision && current.same(ticket))
    }

    pub(super) fn admit_failed_launch(&self, ticket: &crate::CloudFailureTicket, revision: u64) -> bool {
        let mut g = self.inbox.lock();
        if self.disconnected || !self.owns_login(&g) || self.accepted != revision || g.revision != revision
            || !g.failed_launch.as_ref().is_some_and(|(current, issued)| *issued == revision && current.same(ticket))
            || !ticket.advance(1, 2) { return false; }
        g.failed_launch = None;
        true
    }

    pub(super) fn retire_failed_launch(&self) {
        let mut g = self.inbox.lock();
        if self.owns_login(&g) && let Some((ticket, _)) = g.failed_launch.take() { ticket.retire(); }
    }

    fn owns_login(&self, gate: &Gate) -> bool {
        Weak::ptr_eq(&gate.runtime, &Arc::downgrade(&self._runtime))
    }

    pub(super) fn belongs(&self, issued: u64) -> bool {
        let g = self.inbox.lock();
        self.owns_login(&g) && issued != 0 && (g.login_floor..=g.revision).contains(&issued)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn manual(&self) -> Permit {
        self.manual_at(self.inbox.revision()).unwrap_or_else(|| Permit {
            grant: Weak::new(), connection: Weak::new(), root: Weak::new(), transfer: false,
        })
    }

    // Explicit work ignores auto preferences, never a change of target.
    pub(super) fn manual_at(&self, issued: u64) -> Option<Permit> {
        let g = self.inbox.lock();
        if self.disconnected || !self.owns_login(&g) || self.accepted < g.login_floor
            || issued < g.root_floor || self.accepted < g.root_floor
            || !(g.login_floor..=g.revision).contains(&issued) || issued == 0
        {
            return None;
        }
        Some(Permit {
            grant: Arc::downgrade(&self.connection),
            connection: Arc::downgrade(&self.connection),
            root: Arc::downgrade(&g.root_lifetime),
            transfer: true,
        })
    }

    pub(super) fn apply(&mut self, revision: u64, enabled: bool, disabled: Vec<AppId>) -> bool {
        let mut g = self.inbox.lock();
        if revision == 0 || !self.owns_login(&g) || g.revision != revision {
            return false;
        }
        // The effective actor policy can be narrower than the enqueued
        // preference (for example private QA suppresses automatic cloud).
        // Revoke existing automatic grants under the same gate before
        // publishing the effective value; an old transfer cannot revive.
        g.grants.retain(|id, grant| enabled && !disabled.contains(id) && Arc::weak_count(grant) > 0);
        drop(g);
        self.accepted = revision;
        self.enabled = enabled;
        self.disabled = disabled.into_iter().collect();
        true
    }

    #[cfg(test)]
    fn configure(&mut self, enabled: bool, disabled: Vec<AppId>) {
        {
            let mut g = self.inbox.lock();
            g.account = Some(1);
            g.runtime = Arc::downgrade(&self._runtime);
        }
        let rev = self.inbox.issue(Some(1), enabled, &disabled);
        assert!(self.apply(rev, enabled, disabled));
    }

    pub(super) fn ready(&self) -> bool {
        let g = self.inbox.lock();
        self.owns_login(&g) && self.accepted != 0 && self.accepted == g.revision
    }

    pub(super) fn enabled(&self, app: AppId) -> bool {
        app != 0 && self.enabled && !self.disabled.contains(&app) && self.ready()
    }

    pub(super) fn same_revision(&self, revision: u64) -> bool {
        let g = self.inbox.lock();
        self.owns_login(&g) && revision != 0 && g.revision == revision
    }

    pub(super) fn current(&self, revision: u64, app: AppId) -> bool {
        self.accepted == revision && self.enabled(app)
    }

    pub(super) fn can_retry(&self, app: AppId) -> bool {
        !self.disconnected && self.enabled(app) && !self.skipped.contains(&app)
            && self.uploads.get(&app).is_some_and(Permit::valid)
    }

    fn grant(&self, app: AppId) -> Option<Permit> {
        let mut g = self.inbox.lock();
        if app == 0 || !self.owns_login(&g) || !self.enabled || self.disabled.contains(&app) || self.accepted != g.revision {
            return None;
        }
        let w = Arc::downgrade(g.grants.entry(app).or_default());
        Some(Permit {
            grant: w,
            connection: Arc::downgrade(&self.connection),
            root: Arc::downgrade(&g.root_lifetime),
            // A disconnected preflight can observe local play, never transfer.
            transfer: !self.disconnected,
        })
    }

    pub(super) fn permit(&self, app: AppId) -> Option<Permit> {
        // A queued retry also requires can_retry; a direct exit is stamped
        // by finished before the dispatcher calls this method.
        let current_exit = self.uploads.get(&app);
        // A late exit dispatch cannot borrow the current play's grant. Only
        // finished may move that observation into the upload/retry slot.
        if self.disconnected || self.exits.contains_key(&app) || self.skipped.contains(&app)
            || (self.transport_replaced && current_exit.is_none())
            || current_exit.is_some_and(|p| !p.valid()) { return None; }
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
        if !self.owns_login(&g) { return }
        // A transport switch between preflight and launch invalidates sending,
        // not this same grant's local observation. Stage that exit for review.
        let may_send = checked.as_ref().is_some_and(Permit::valid);
        let eligible = checked.is_some_and(|p| p.same_target() && g.grants.get(&app)
            .is_some_and(|current| Weak::ptr_eq(&p.grant, &Arc::downgrade(current))));
        g.grants.remove(&app);
        self.exits.remove(&app);
        self.uploads.remove(&app);
        if eligible {
            self.skipped.remove(&app);
            // The exit may stage the original Run offline. Sending it
            // still needs a fresh grant for the active connection.
            self.exits.insert(app, Permit {
                grant: Arc::downgrade(g.grants.entry(app).or_default()),
                connection: Arc::downgrade(&self.connection),
                root: Arc::downgrade(&g.root_lifetime),
                transfer: may_send && !self.disconnected,
            });
        } else {
            self.skipped.insert(app);
        }
    }

    /// A confirmed exit is necessary but does not itself authorize an upload.
    pub(super) fn finished(&mut self, app: AppId) -> bool {
        // A duplicate stop notification is not a new exit and cannot cancel
        // the first one's live retry (or enqueue a second upload).
        if !self.exits.contains_key(&app) && self.uploads.get(&app).is_some_and(Permit::valid) {
            return false;
        }
        self.uploads.remove(&app);
        let Some(exit) = self.exits.remove(&app).filter(Permit::same_target) else {
            self.skipped.insert(app);
            return false;
        };
        // Preserve the original local observation across a disconnect, but
        // never turn it into a fresh automatic upload on a later connection.
        if exit.valid() && !self.disconnected {
            self.uploads.insert(app, exit);
        } else {
            // Direct exit dispatch must not bypass the background retry gate.
            self.skipped.insert(app);
        }
        true
    }
}

#[cfg(test)]
mod queued_regressions {
    use super::super::{CloudInbox, Queued};
    use super::{Inbox, Policy};
    use crate::{Command, LaunchArgs, cloud::Mode};

    fn prefs(inbox: &CloudInbox, account: u64, enabled: bool, disabled: Vec<u32>) -> Queued {
        Queued::new(Command::CloudPreferences { account, enabled, disabled, steam_root: None }, inbox)
    }

    fn accept(policy: &mut Policy, queued: Queued) -> bool {
        let Command::CloudPreferences { enabled, disabled, .. } = queued.command else { unreachable!() };
        policy.apply(queued.cloud_revision, enabled, disabled)
    }

    #[test]
    fn real_queue_revokes_at_send_and_rejects_stale_or_unscoped_settings() {
        let inbox = CloudInbox::default();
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
    fn failed_launch_choice_is_single_use_and_retires_across_owner_app_and_link() {
        use crate::{LaunchPhase, LaunchScope};
        let start = LaunchScope { owner: 17, login_epoch: 2, app_id: 7, turn: 3, phase: LaunchPhase::Cloud };
        let next = LaunchScope { turn: 4, phase: LaunchPhase::Prepare, ..start };
        for edge in 0..5 {
            let inbox = Inbox::default();
            let mut policy = inbox.login(start.owner);
            let rev = inbox.issue(Some(start.owner), true, &[]);
            assert!(policy.apply(rev, true, vec![]));
            let ticket = policy.offer_failed_launch(start).unwrap();
            for wrong in [
                LaunchScope { owner: 18, ..start },
                LaunchScope { login_epoch: 5, ..start },
                LaunchScope { app_id: 8, ..start },
                LaunchScope { turn: 9, ..start },
                LaunchScope { phase: LaunchPhase::Prepare, ..start },
            ] {
                assert!(inbox.failed_launch_offer(wrong).is_none());
            }
            assert!(inbox.failed_launch_offer(start).unwrap().same(&ticket));
            assert!(!ticket.queued());
            assert!(ticket.advance(0, 1) && ticket.queued());
            assert!(!ticket.advance(0, 1) && !ticket.admitted_for(&next));
            match edge {
                0 => {
                    assert!(policy.admit_failed_launch(&ticket, rev));
                    assert!(ticket.admitted_for(&next));
                    assert!(!ticket.admitted_for(&LaunchScope { app_id: 8, ..next }));
                    assert!(!ticket.admitted_for(&LaunchScope { turn: 6, ..next }));
                    assert!(!ticket.admitted_for(&LaunchScope { phase: LaunchPhase::Cloud, ..next }));
                }
                1 => {
                    policy.disconnect();
                    assert!(policy.offer_failed_launch(start).is_none());
                    policy.reconnect();
                    let fresh = inbox.issue(Some(start.owner), true, &[]);
                    assert!(policy.apply(fresh, true, vec![]));
                    assert!(!policy.admit_failed_launch(&ticket, fresh));
                }
                2 => { let _new_login = inbox.login(start.owner); }
                3 => { let _other_login = inbox.login(18); }
                _ => { let _changed = inbox.issue(Some(start.owner), true, &[start.app_id]); }
            }
            assert!(inbox.failed_launch_offer(start).is_none());
            assert!(!policy.admit_failed_launch(&ticket, rev));
            if edge != 0 { assert!(!ticket.admitted_for(&next)); }
        }
    }


    #[test]
    fn m53s_cancelled_cloud_choice_and_late_failure_cannot_cross_recovery() {
        use crate::{CloudChoiceTicket, LaunchPhase, LaunchScope};
        use std::sync::Arc;

        fn review(scope: LaunchScope) -> model::CloudReport {
            model::CloudReport {
                app_id: scope.app_id,
                review: Some(Arc::new(())),
                conflicts: vec![model::CloudConflict {
                    name: "synthetic.sav".into(),
                    local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4,
                }],
                ..Default::default()
            }
        }

        for recovery in ["same account reconnect", "same account relogin", "different account"] {
            let inbox = CloudInbox::default();
            let mut original = inbox.login(17);
            let scope = LaunchScope { owner: 17, login_epoch: 5, app_id: 42, turn: 10, phase: LaunchPhase::Cloud };
            assert!(accept(&mut original, prefs(&inbox, scope.owner, true, vec![])));

            // The user's cancellation wins before either saved copy can be touched.
            let report = review(scope);
            let choice = CloudChoiceTicket::prepare(scope.owner, scope.login_epoch, Some(scope), &report).unwrap();
            let old_permit = original.manual_at(inbox.revision()).unwrap();
            assert!(choice.accept() && choice.revoke());
            assert!(choice.revoked() && !choice.begin_io() && !choice.seal_without_io() && !choice.seal());

            // A separate explicit Play turn fails before transfers and offers a
            // one-shot continuation. A queued click must not borrow a new link.
            let failed_scope = LaunchScope { turn: 12, ..scope };
            let failed = original.offer_failed_launch(failed_scope).unwrap();
            assert!(inbox.failed_launch_offer(failed_scope).unwrap().same(&failed));
            assert!(failed.advance(0, 1));
            let stale = Queued::new(Command::ContinueFailedCloudLaunch(failed.clone()), &inbox);
            original.disconnect();
            assert!(!old_permit.valid() && !failed.queued());
            assert!(inbox.failed_launch_offer(failed_scope).is_none(), "failure prompt must go away at loss, not only after reconnect");
            assert!(!original.admit_failed_launch(&failed, stale.cloud_revision));
            let mut retired = None;
            let owner = if recovery == "different account" { 23 } else { scope.owner };
            let mut now = if recovery == "same account reconnect" {
                original.reconnect();
                original
            } else {
                let next = inbox.login(owner);
                retired = Some(original);
                next
            };

            let login_epoch = if recovery == "same account reconnect" { scope.login_epoch } else { scope.login_epoch + 1 };
            let scope = LaunchScope { owner, login_epoch, turn: failed_scope.turn + 2, ..scope };
            assert!(accept(&mut now, prefs(&inbox, owner, true, vec![])));
            assert!(!now.belongs(stale.cloud_revision));
            assert!(!now.admit_failed_launch(&failed, inbox.revision()), "restamping the stale request is not new consent");
            assert!(inbox.failed_launch_offer(failed_scope).is_none());
            let fresh_report = review(scope);
            assert!(!choice.matches_review_report(&fresh_report));
            let retry = CloudChoiceTicket::prepare(owner, scope.login_epoch, Some(scope), &fresh_report).unwrap();
            let fresh_permit = now.manual_at(inbox.revision()).unwrap();
            assert!(retry.matches_review_report(&fresh_report) && retry.accept() && retry.begin_io());
            assert!(retry.seal() && !retry.revoke() && fresh_permit.valid());
            assert!(!old_permit.valid() && !choice.begin_io() && !choice.seal());

            let fresh_failure = LaunchScope { turn: scope.turn + 2, ..scope };
            let fresh = now.offer_failed_launch(fresh_failure).unwrap();
            if let Some(mut old) = retired {
                old.reconnect(); // delayed teardown of the old login cannot take the new holder
                drop(old);
            }
            assert!(inbox.failed_launch_offer(fresh_failure).is_some_and(|current| current.same(&fresh)));
            assert!(fresh.advance(0, 1));
            let fresh_request = Queued::new(Command::ContinueFailedCloudLaunch(fresh.clone()), &inbox);
            assert!(now.admit_failed_launch(&fresh, fresh_request.cloud_revision));
            assert!(!now.admit_failed_launch(&fresh, fresh_request.cloud_revision));
            let prepare = LaunchScope { turn: fresh_failure.turn + 1, phase: LaunchPhase::Prepare, ..fresh_failure };
            assert!(fresh.admitted_for(&prepare) && !failed.admitted_for(&prepare));
            assert!(!old_permit.valid() && fresh_permit.valid());
        }
    }

    #[test]
    fn w52_m28o_cold_offline_login_can_stage_but_cannot_authorize_cloud_transfer() {
        let inbox = CloudInbox::default();
        let mut policy = inbox.login_for_link(17, true);
        assert!(accept(&mut policy, prefs(&inbox, 17, true, vec![])));
        assert!(policy.enabled(7), "keep the accepted per-game preference");

        let review = Queued::new(Command::CloudSync {
            app_id: 7, install_dir: "synthetic".into(), mode: Mode::Sync,
            keep_local: vec![], keep_cloud: vec![], then_launch: Some(LaunchArgs::default()),
        }, &inbox);
        assert!(policy.manual_at(review.cloud_revision).is_none());
        assert!(policy.permit(7).is_none());
        let local = policy.preflight(7).unwrap();
        assert!(!local.valid(), "offline preflight is for local observation only");
        policy.started_with(7, Some(local));
        assert!(policy.finished(7), "preserve locally observed changes for review");
        assert!(!policy.can_retry(7) && policy.permit(7).is_none());

        policy.reconnect();
        assert!(accept(&mut policy, prefs(&inbox, 17, true, vec![])));
        assert!(!policy.belongs(review.cloud_revision) && !policy.current(review.cloud_revision, 7));
        assert!(policy.manual_at(review.cloud_revision).is_none());
        assert!(!policy.can_retry(7) && policy.permit(7).is_none());
        assert!(policy.preflight(7).unwrap().valid(), "a fresh online preflight can proceed");

        let mut online = inbox.login_for_link(17, false);
        assert!(accept(&mut online, prefs(&inbox, 17, true, vec![])));
        assert!(online.manual_at(inbox.revision()).unwrap().valid());
    }

    #[test]
    fn queued_conflict_and_play_anyway_cannot_survive_reconnect() {
        let inbox = CloudInbox::default();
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
        let waiting = p.preflight(7).unwrap();
        p.started(7, false);
        assert!(!waiting.valid() && !p.finished(7) && !p.can_retry(7));
        assert!(p.preflight(7).is_some());
    }
    #[test]
    fn m50f_engine_inbox_clone_shares_revocation_but_old_queue_cannot_rebind_after_relogin() {
        let producer = CloudInbox::default();
        let consumer = producer.clone();
        let mut original = consumer.login(17);
        assert!(accept(&mut original, prefs(&producer,17,true,vec![])));
        let previous = original.permit(7).unwrap();
        let off = prefs(&producer,17,true,vec![7]);
        assert!(!previous.valid(), "producer revokes the consumer's actual shared grant at enqueue");
        assert!(accept(&mut original,off));
        assert!(!original.enabled(7));
        let stale_choice = Queued::new(Command::CloudSync {
            app_id: 7, install_dir: "synthetic".into(), mode: Mode::Sync,
            keep_local: vec![], keep_cloud: vec![], then_launch: Some(LaunchArgs::default()),
        }, &producer);
        assert!(original.manual_at(stale_choice.cloud_revision).unwrap().valid());
        let stale_prefs = prefs(&producer,17,true,vec![]);
        let mut successor = consumer.login(17);
        let new_prefs = prefs(&producer,17,true,vec![7]);
        assert_eq!(consumer.revision(),new_prefs.cloud_revision);
        assert!(!original.belongs(new_prefs.cloud_revision));
        assert!(!original.current(new_prefs.cloud_revision,7));
        assert!(!accept(&mut successor,stale_prefs));
        assert!(accept(&mut successor,new_prefs));
        assert!(!successor.enabled(7));
        assert!(!successor.belongs(stale_choice.cloud_revision));
        assert!(successor.manual_at(stale_choice.cloud_revision).is_none());
        assert!(!previous.valid());
        let fresh = Queued::new(Command::CloudSync {
            app_id: 7, install_dir: "synthetic".into(), mode: Mode::Check,
            keep_local: vec![], keep_cloud: vec![], then_launch: None,
        }, &producer);
        assert!(successor.manual_at(fresh.cloud_revision).unwrap().valid());
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m44g_effective_readback_off_revokes_automatic_but_not_explicit_permits() {
        let q = Inbox::default();
        let mut p = q.login(17);
        assert!(!p.ready() && !p.enabled(7) && p.preflight(7).is_none());
        let first = q.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        p.started(7, true);
        assert!(p.finished(7));
        let upload = p.permit(7).unwrap();
        let waiting = p.preflight(8).unwrap();
        let manual = p.manual_at(first).unwrap();
        assert!(upload.valid() && waiting.valid() && manual.valid());

        // Production CloudPreferences can be suppressed at consumption:
        // session.rs supplies enabled && !store::qa_transfers_active().
        let fallback = q.issue(Some(17), true, &[]);
        assert!(upload.valid() && waiting.valid());
        assert!(p.apply(fallback, false, vec![]));
        assert!(p.ready() && !p.enabled(7) && !p.enabled(8));
        assert!(!upload.valid(), "effective global off must retire the existing upload");
        assert!(!waiting.valid() && p.preflight(8).is_none() && !p.can_retry(7));
        assert_eq!(upload.interruption_issue(), crate::cloud::CloudIssue::PermissionChanged);
        assert!(manual.valid(), "manual follows its independent existing contract");

        let fresh = q.issue(Some(17), true, &[8]);
        assert!(p.apply(fresh, true, vec![8]));
        assert!(!p.enabled(8) && p.enabled(7) && p.preflight(8).is_none());
        assert!(!upload.valid() && !waiting.valid() && !p.can_retry(7));
        assert!(p.preflight(7).unwrap().valid());
    }

    #[test]
    fn m44g_rapid_global_app_and_link_readbacks_keep_off_intent() {
        let q = Inbox::default();
        let mut p = q.login(17);
        let initial = q.issue(Some(17), true, &[]);
        assert!(p.apply(initial, true, vec![]));
        let original = p.preflight(7).unwrap();
        let peer = p.preflight(8).unwrap();
        let app_off = q.issue(Some(17), true, &[7]);
        assert!(!original.valid() && peer.valid() && !p.ready());
        let global_off = q.issue(Some(17), false, &[7]);
        assert!(!peer.valid() && !p.apply(app_off, true, vec![7]));
        assert!(p.apply(global_off, false, vec![7]));
        assert!(!p.enabled(7) && !p.enabled(8));

        p.disconnect();
        let offline = q.issue(Some(17), true, &[7]);
        assert!(p.apply(offline, true, vec![7]));
        assert!(!p.enabled(7) && p.enabled(8) && p.preflight(7).is_none());
        let local = p.preflight(8).unwrap();
        assert!(!local.valid() && p.permit(8).is_none());
        let old_offline = q.issue(Some(17), true, &[]);
        p.reconnect();
        assert!(!p.apply(old_offline, true, vec![]) && !p.ready());
        assert!(!p.enabled(7) && !p.enabled(8) && p.preflight(8).is_none());
        assert_eq!(q.issue(None, true, &[]), 0);
        assert_eq!(q.issue(Some(23), true, &[]), 0);
        let fresh = q.issue(Some(17), true, &[7]);
        assert!(p.apply(fresh, true, vec![7]));
        assert!(!p.enabled(7) && p.enabled(8) && p.preflight(8).unwrap().valid());
        assert!(!original.valid() && !peer.valid() && !local.valid());
        assert!(!p.current(initial, 8) && !p.current(offline, 8));
        let final_off = q.issue(Some(17), false, &[7]);
        assert!(p.apply(final_off, false, vec![7]));
        assert!(!p.enabled(7) && !p.enabled(8));
        let next = q.login(17);
        assert!(!p.ready() && !next.ready() && !next.enabled(7));
    }



    #[test]
    fn effective_per_game_denial_retires_only_its_upload_then_old_link_cannot_rearm_either() {
        use crate::cloud::CloudIssue::{PermissionChanged, SessionChanged};

        let inbox = Inbox::default();
        let mut policy = inbox.login(17);
        let on = inbox.issue(Some(17), true, &[]);
        assert!(policy.apply(on, true, vec![]));
        for app in [7, 8] {
            policy.started(app, true);
            assert!(policy.finished(app) && policy.can_retry(app));
        }
        let denied_upload = policy.permit(7).unwrap();
        let peer_upload = policy.permit(8).unwrap();
        let manual = policy.manual_at(on).unwrap();

        // Actor may narrow the enqueued values. Both permits are still
        // valid after issuing the broad revision and before applying it.
        let stale = inbox.issue(Some(17), true, &[]);
        let latest = inbox.issue(Some(17), true, &[]);
        assert!(denied_upload.valid() && peer_upload.valid());
        assert!(policy.apply(latest, true, vec![7]));
        assert!(!policy.apply(stale, true, vec![]));
        assert!(!policy.enabled(7) && policy.enabled(8));
        assert!(!denied_upload.valid());
        assert_eq!(denied_upload.interruption_issue(), PermissionChanged);
        assert!(policy.permit(7).is_none() && !policy.can_retry(7));
        assert!(peer_upload.valid() && policy.can_retry(8) && manual.valid());

        policy.disconnect();
        assert!(!peer_upload.valid() && !manual.valid());
        assert_eq!(peer_upload.interruption_issue(), SessionChanged);
        let offline = inbox.issue(Some(17), true, &[7]);
        assert!(policy.apply(offline, true, vec![7]));
        let peer_offline = policy.preflight(8).unwrap();
        assert!(!peer_offline.valid() && policy.preflight(7).is_none());
        assert!(policy.permit(8).is_none() && policy.manual_at(offline).is_none());

        let queued_on = inbox.issue(Some(17), true, &[]);
        policy.reconnect();
        assert!(!policy.apply(queued_on, true, vec![]));
        let reenabled = inbox.issue(Some(17), true, &[]);
        assert!(policy.apply(reenabled, true, vec![]));
        assert!(policy.enabled(7) && policy.enabled(8));
        assert!(!policy.can_retry(7) && !policy.can_retry(8));
        assert!(policy.permit(7).is_none() && policy.permit(8).is_none());

        // Only a new confirmed run may send. It cannot revive either old
        // upload or lend its grant to the other game.
        policy.started(7, true);
        assert!(policy.finished(7) && policy.permit(7).unwrap().valid());
        assert!(!denied_upload.valid() && !peer_upload.valid() && !peer_offline.valid());
        assert!(policy.can_retry(7) && !policy.can_retry(8));
    }

    #[test]
    fn unidentified_offline_launch_or_owner_cannot_acquire_a_cloud_permit() {
        let inbox = Inbox::default();
        let anonymous = inbox.login(0);
        assert_eq!(inbox.issue(None, true, &[]), 0);
        assert_eq!(inbox.issue(Some(0), true, &[]), 0);
        assert!(anonymous.manual_at(inbox.revision()).is_none());
        let mut p = inbox.login(17);
        let first = inbox.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        assert!(!p.enabled(0) && p.preflight(0).is_none());
        p.disconnect();
        p.started(0, true);
        p.reconnect();
        let fresh = inbox.issue(Some(17), true, &[]);
        assert!(p.apply(fresh, true, vec![]));
        assert!(!p.finished(0) && !p.can_retry(0) && p.permit(0).is_none());
        assert!(p.preflight(7).unwrap().valid() && p.manual_at(fresh).unwrap().valid());
    }

    #[test]
    fn transport_change_during_preflight_stages_exit_without_minting_upload_consent() {
        let inbox = Inbox::default();
        let mut p = inbox.login(17);
        let first = inbox.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        let checked = p.preflight(7).unwrap();
        p.disconnect();
        p.reconnect();
        let fresh = inbox.issue(Some(17), true, &[]);
        assert!(p.apply(fresh, true, vec![]));
        p.started_with(7, Some(checked));
        assert!(p.finished(7), "stage the observed local run for reconciliation");
        assert!(!p.can_retry(7) && p.permit(7).is_none());
        assert!(p.manual_at(fresh).unwrap().valid());
    }

    #[test]
    fn w53_exit_upload_cannot_rebind_during_same_app_relaunch() {
        let mut p = Policy::default();
        p.configure(true, vec![]);
        for app in [42, 7] {
            p.started(app, true);
            assert!(p.finished(app));
        }
        let old = p.permit(42).unwrap();
        let peer = p.permit(7).unwrap();

        p.started(42, true);
        assert!(!old.valid() && peer.valid());
        assert!(!p.can_retry(42) && p.can_retry(7));
        assert!(p.permit(42).is_none(), "late exit dispatch cannot borrow the running replacement's grant");

        assert!(p.finished(42) && p.can_retry(42));
        let fresh = p.permit(42).unwrap();
        assert!(fresh.valid() && !old.valid());
        p.configure(true, vec![42]);
        p.configure(true, vec![]);
        assert!(!fresh.valid() && !p.can_retry(42) && p.permit(42).is_none());
        assert!(peer.valid() && p.can_retry(7));
    }

    #[test]
    fn duplicate_exit_cannot_restage_or_retire_a_live_retry() {
        let mut policy = Policy::default();
        policy.configure(true, vec![]);
        policy.started(17, true);
        assert!(policy.finished(17));
        assert!(policy.can_retry(17));
        assert!(!policy.finished(17));
        assert!(policy.can_retry(17));
        policy.disconnect();
        assert!(!policy.finished(17));
        assert!(!policy.can_retry(17));
    }

    #[test]
    fn offline_edits_keep_the_queue_not_the_old_transfer_or_consent() {
        let q = super::super::CloudInbox::default();
        let mut p = q.login(17);
        let first = q.issue(Some(17), true, &[]);
        assert!(p.apply(first, true, vec![]));
        let previous_manual = p.manual_at(first).unwrap();
        p.started(8, true);
        assert!(p.finished(8) && p.can_retry(8));
        let previous_upload = p.permit(8).unwrap();
        // Synthetic, owner-bound readout; no save or queue file is read or written.
        p._runtime.lock().unwrap().pending = Some(Default::default());
        p.disconnect();
        assert!(!previous_manual.valid() && !previous_upload.valid());
        assert!(p.manual_at(first).is_none() && p.permit(7).is_none());
        let local_scan = p.preflight(7).unwrap();
        assert!(!local_scan.valid()); // must not be usable by any transfer worker
        p.started_with(7, Some(local_scan));
        assert!(p.finished(7), "offline exit can stage the original edit");
        p._runtime.lock().unwrap().pending.as_mut().unwrap().insert(7);
        assert!(!p.can_retry(7) && p.permit(7).is_none());
        p.started(9, true);
        let offline_command = q.revision();
        p.reconnect(); // The game may still be running at reconnect.
        assert!(!p.belongs(offline_command) && p.manual_at(offline_command).is_none());
        let fresh = q.issue(Some(17), true, &[]);
        assert!(p.apply(fresh, true, vec![]));
        assert!(p.permit(99).is_none(), "new transport cannot mint an unattended exit from nothing");
        assert!(p.finished(9), "a run spanning reconnect may still stage locally");
        assert!(p.permit(9).is_none() && !p.can_retry(9));
        assert!(!p.can_retry(7) && p.permit(7).is_none());
        assert!(!p.can_retry(8) && p.permit(8).is_none());
        assert_eq!(p._runtime.lock().unwrap().pending.as_ref().unwrap().iter().copied().collect::<Vec<_>>(), [7]);
        for mode in [crate::cloud::Mode::Check, crate::cloud::Mode::Download, crate::cloud::Mode::Upload] {
            let queued = super::super::Queued::new(crate::Command::CloudSync {
                app_id: 7, install_dir: "synthetic".into(), mode, keep_local: vec![],
                keep_cloud: vec![], then_launch: None,
            }, &q);
            assert!(p.manual_at(queued.cloud_revision).unwrap().valid());
        }
        assert!(!previous_manual.valid() && !previous_upload.valid() && !p.can_retry(7));
    }

    #[test]
    fn offline_exit_reconnect_verifies_the_whole_backup_before_touching_either_save() {
        use crate::cloud::{BackupEntry, BackupReceipt, restore_from_backup};
        use sha1::{Digest, Sha1};
        use std::{fs, path::Path};

        let q = Inbox::default();
        let mut p = q.login(17);
        let old = q.issue(Some(17), true, &[]);
        assert!(p.apply(old, true, vec![]));
        let before = p.manual_at(old).unwrap();
        p.disconnect();
        p.started(7, true);
        assert!(p.finished(7) && !p.can_retry(7));
        p.reconnect();
        let fresh = q.issue(Some(17), true, &[]);
        assert!(p.apply(fresh, true, vec![]));
        assert!(!before.valid() && p.manual_at(old).is_none() && p.permit(7).is_none());
        assert!(p.manual_at(fresh).unwrap().valid());

        // A persisted two-file receipt in a private synthetic root. No Steam
        // APIs, real cloud directories, or actual account data are involved.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("rollback-101");
        fs::create_dir_all(dir.join("files")).unwrap();
        let sentinel = root.join("remotecache.vdf");
        fs::write(&sentinel, b"opaque synthetic metadata").unwrap();
        let mut receipt = BackupReceipt { account: 17, app_id: 7, timestamp: 101, backup_dir: dir.clone(),
            entries: vec![] };
        for (name, original) in [("a.save", b"offline A"), ("b.save", b"offline B")] {
            let target = root.join(name);
            let rel = Path::new("files").join(name);
            fs::write(&target, b"new cloud value").unwrap();
            fs::write(dir.join(&rel), original).unwrap();
            receipt.entries.push(BackupEntry { cloud_name: name.into(), original_path: target,
                backup_rel_path: rel, sha1: format!("{:x}", Sha1::digest(original)), size_bytes: original.len() as u64 });
        }
        let persist = |r: &BackupReceipt| fs::write(dir.join("manifest.json"), serde_json::to_vec(r).unwrap()).unwrap();
        persist(&receipt);
        let selected = BackupReceipt::load(&dir).unwrap();
        fs::write(dir.join("files/b.save"), b"damaged!!").unwrap();
        assert!(restore_from_backup(&selected).is_err());
        assert_eq!(fs::read(root.join("a.save")).unwrap(), b"new cloud value");
        assert_eq!(fs::read(root.join("b.save")).unwrap(), b"new cloud value");
        fs::write(dir.join("files/b.save"), b"offline B").unwrap();
        let mut unsafe_target = selected.clone();
        unsafe_target.entries[1].original_path = sentinel.clone();
        persist(&unsafe_target);
        assert!(restore_from_backup(&selected).is_err()); // receipt changed
        assert!(restore_from_backup(&unsafe_target).is_err()); // forbidden target, even in a valid backup
        assert_eq!(fs::read(root.join("a.save")).unwrap(), b"new cloud value");
        assert_eq!(fs::read(&sentinel).unwrap(), b"opaque synthetic metadata");
        persist(&receipt);
        assert_eq!(restore_from_backup(&selected).unwrap().restored_files, 2);
        assert_eq!(fs::read(root.join("a.save")).unwrap(), b"offline A");
        assert_eq!(fs::read(root.join("b.save")).unwrap(), b"offline B");
        assert_eq!(BackupReceipt::load(&dir).unwrap(), selected);
        assert_eq!(fs::read(sentinel).unwrap(), b"opaque synthetic metadata");
    }

    #[test]
    fn a_card_swap_during_play_or_after_exit_never_rebinds_the_old_stage() {
        use std::path::Path;
        let q = Inbox::default();
        let mut p = q.login(17);
        let card = Some(Path::new("synthetic-card"));
        let initial = q.issue_at(Some(17), true, &[], card);
        assert!(p.apply(initial, true, vec![]));
        p.started(7, true);
        p.started(8, true);
        assert!(p.finished(8) && p.can_retry(8));
        let first = p.permit(8).unwrap();
        let internal = q.issue_at(Some(17), true, &[], None);
        assert!(p.apply(internal, true, vec![]));
        let back = q.issue_at(Some(17), true, &[], card);
        assert!(p.apply(back, true, vec![]));
        assert!(!p.finished(7) && !p.can_retry(7));
        assert!(!first.valid() && !p.can_retry(8) && p.permit(8).is_none());
    }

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
    fn w53_backup_inventory_follows_only_an_accepted_root_change() {
        use crate::cloud::{BackupInventory, CloudRuntimeView};
        use std::path::Path;
        let q = Inbox::default();
        let p = q.login(17);
        let view = CloudRuntimeView(Arc::downgrade(&p._runtime));
        assert_eq!(view.snapshot().unwrap().root_generation, 0);
        let card = Some(Path::new("card-a"));
        assert_ne!(q.issue_at(Some(17), true, &[], card), 0);
        assert_eq!(view.snapshot().unwrap().root_generation, 1);
        {
            let mut summary = p._runtime.lock().unwrap();
            summary.backups = BackupInventory::Verified(2);
            summary.backup_apps.insert(41);
        }
        assert_eq!(q.issue_at(Some(99), true, &[], None), 0);
        assert_ne!(q.issue_at(Some(17), false, &[41], card), 0);
        let same = view.snapshot().unwrap();
        assert_eq!(same.root_generation, 1);
        assert_eq!(same.backups, BackupInventory::Verified(2));
        assert_eq!(same.backup_apps, [41].into());
        let mut expected_gen = 1u64;
        for root in [Some(Path::new("card-b")), card, None] {
            assert_ne!(q.issue_at(Some(17), true, &[], root), 0);
            expected_gen += 1;
            let changed = view.snapshot().unwrap();
            assert_eq!(changed.root_generation, expected_gen);
            assert_eq!(changed.backups, BackupInventory::Unchecked);
            assert!(changed.backup_apps.is_empty());
        }
    }

    #[test]
    fn w53_m30zj_policy_drop_retires_failed_launch_offer_and_grants() {
        use crate::{LaunchPhase, LaunchScope};
        let scope = LaunchScope { owner: 17, login_epoch: 2, app_id: 7, turn: 3, phase: LaunchPhase::Cloud };
        let next = LaunchScope { turn: 4, phase: LaunchPhase::Prepare, ..scope };

        let inbox = Inbox::default();
        let mut policy = inbox.login(scope.owner);
        let rev = inbox.issue(Some(scope.owner), true, &[]);
        assert!(policy.apply(rev, true, vec![]));
        let permit = policy.permit(scope.app_id).unwrap();
        assert!(permit.valid());
        let ticket = policy.offer_failed_launch(scope).unwrap();
        assert!(inbox.failed_launch_offer(scope).is_some_and(|cur| cur.same(&ticket)));
        drop(policy);
        assert!(inbox.failed_launch_offer(scope).is_none());
        assert!(!permit.valid());
        assert!(!ticket.advance(0, 1));
        assert!(!ticket.admitted_for(&next));

        // Defense-in-depth: even if a stale entry remained after runtime drop,
        // failed_launch_offer refuses it once g.runtime.strong_count() == 0.
        {
            let mut g = inbox.lock();
            let rev = g.revision;
            g.failed_launch = Some((crate::CloudFailureTicket::new(scope), rev));
        }
        assert!(inbox.failed_launch_offer(scope).is_none());

        // Dropping a superseded Policy must not disturb the successor login.
        let inbox = Inbox::default();
        let mut old_policy = inbox.login(scope.owner);
        let old_rev = inbox.issue(Some(scope.owner), true, &[]);
        assert!(old_policy.apply(old_rev, true, vec![]));
        let mut new_policy = inbox.login(scope.owner);
        let new_rev = inbox.issue(Some(scope.owner), true, &[]);
        assert!(new_policy.apply(new_rev, true, vec![]));
        let live_permit = new_policy.permit(scope.app_id).unwrap();
        let live_ticket = new_policy.offer_failed_launch(scope).unwrap();
        drop(old_policy);
        assert!(live_permit.valid());
        assert!(inbox.failed_launch_offer(scope).is_some_and(|cur| cur.same(&live_ticket)));
        assert!(new_policy.failed_launch_current(&live_ticket, new_rev));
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
        assert!(p.belongs(current) && !p.manual().valid());
        let fresh = q.issue(Some(17), false, &[]);
        assert!(p.apply(fresh, false, vec![]));
        let retry = p.manual_at(fresh).unwrap();
        let next = q.login(17);
        assert!(!retry.valid() && !next.belongs(current));
        assert!(p.manual_at(q.revision()).is_none());
        drop(p);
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
        assert!(!p.enabled(7) && p.enabled(8));
        assert!(!p.can_retry(7) && !p.can_retry(8));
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
        assert!(policy.enabled(13) && !policy.can_retry(13));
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

// Shared request gate. The actor admits/revokes; the asynchronous worker can
// cross its I/O boundary only once. Sealing continuation and revocation race
// through one CAS, never through unrelated booleans.
const CHOICE_PENDING: u8 = 0;
const CHOICE_ACCEPTED: u8 = 1;
const CHOICE_WORKING: u8 = 2;
const CHOICE_REVOKED: u8 = 3;
const CHOICE_SEALED: u8 = 4;
const CHOICE_FINISHED: u8 = 5;

impl crate::CloudChoiceTicket {
    fn choice_cas(&self, old: u8, next: u8) -> bool {
        use std::sync::atomic::Ordering::AcqRel;
        self.0.phase.compare_exchange(old, next, AcqRel, std::sync::atomic::Ordering::Acquire).is_ok()
    }
    pub(super) fn accept(&self) -> bool { self.choice_cas(CHOICE_PENDING, CHOICE_ACCEPTED) }
    pub(super) fn begin_io(&self) -> bool { self.choice_cas(CHOICE_ACCEPTED, CHOICE_WORKING) }
    pub(super) fn revoke(&self) -> bool {
        loop {
            let old = self.0.phase.load(std::sync::atomic::Ordering::Acquire);
            let allowed = old == CHOICE_ACCEPTED || (old == CHOICE_WORKING && self.origin().is_some());
            if !allowed { return false; }
            if self.choice_cas(old, CHOICE_REVOKED) { return true; }
        }
    }
    pub(super) fn revoked(&self) -> bool { self.0.phase.load(std::sync::atomic::Ordering::Acquire) == CHOICE_REVOKED }
    pub(super) fn seal(&self) -> bool { self.choice_cas(CHOICE_WORKING, CHOICE_SEALED) }
    /// A reviewed bypass consumes the held launch capability once without
    /// admitting any cloud work. Manual report tickets cannot take this route.
    pub(super) fn seal_without_io(&self)->bool{
        self.origin().is_some()&&self.choice_cas(CHOICE_ACCEPTED,CHOICE_SEALED)
    }
    pub(super) fn finish(&self) { self.0.phase.store(CHOICE_FINISHED, std::sync::atomic::Ordering::Release); }
    pub(super) fn exact_report(&self, key: &Arc<()>) -> bool { Arc::ptr_eq(&self.0.report, key) }
    /// Pure identity check for a presentation's original held report. This
    /// exposes no capability other than matching an already-issued ticket.
    pub fn matches_review_report(&self,report:&model::CloudReport)->bool{
        self.app_id()==report.app_id&&report.review.as_ref().is_some_and(|key|self.exact_report(key))
    }
    pub(super) fn report_key(&self) -> Arc<()> { self.0.report.clone() }
}

#[cfg(test)]
mod w12_cloud_ticket_regression {
    use crate::{CloudChoiceTicket, LaunchPhase, LaunchScope};
    fn fixture(launch: bool) -> CloudChoiceTicket {
        let report = model::CloudReport {
            app_id: 42, review: Some(std::sync::Arc::new(())),
            conflicts: vec![model::CloudConflict { name: "synthetic.sav".into(),
                local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 }],
            ..Default::default()
        };
        let origin = launch.then_some(LaunchScope { owner: 7, login_epoch: 11, app_id: 42, turn: 3, phase: LaunchPhase::Cloud });
        CloudChoiceTicket::prepare(7, 11, origin, &report).expect("synthetic current report")
    }

    #[test]
    fn w12_cancel_before_io_prevents_write_admission() {
        for launch in [false, true] {
            let t = fixture(launch);
            assert!(t.accept());
            assert!(!t.accept());
            assert!(t.revoke());
            assert!(t.revoked());
            assert!(!t.begin_io());
            assert!(!t.seal());
        }
    }
    #[test]
    fn w12_cloud_continuation_and_cancel_share_one_irreversible_gate() {
        let t = fixture(true);
        assert!(t.accept() && t.begin_io());
        assert!(t.revoke()); // I/O may finish but no launch can seal.
        assert!(!t.seal());
        let t = fixture(true);
        assert!(t.accept() && t.begin_io() && t.seal());
        assert!(!t.revoke()); // launch decision already committed
        let t = fixture(false);
        assert!(t.accept() && t.begin_io());
        assert!(!t.revoke()); // manual writes have crossed their own boundary
    }
    #[test]
    fn w14_bypass_seal_cannot_cross_cloud_io_or_be_reused(){
        let t=fixture(true);assert!(t.accept());assert!(t.seal_without_io());
        assert!(!t.revoke()&&!t.begin_io()&&!t.seal_without_io());
        let t=fixture(true);assert!(t.accept()&&t.revoke());assert!(!t.seal_without_io());
        let t=fixture(false);assert!(t.accept());assert!(!t.seal_without_io());assert!(t.begin_io());
    }
    #[test]
    fn w14_permit_interruption_has_only_witnessed_cause(){
        use crate::cloud::CloudIssue::*;
        let grant=std::sync::Arc::new(());let conn=std::sync::Arc::new(());let root=std::sync::Arc::new(());
        let permit=super::Permit{grant:std::sync::Arc::downgrade(&grant),connection:std::sync::Arc::downgrade(&conn),root:std::sync::Arc::downgrade(&root),transfer:true};
        assert!(permit.valid());assert_eq!(permit.interruption_issue(),Interrupted);
        drop(root);assert_eq!(permit.interruption_issue(),PermissionChanged);
        drop(conn);assert_eq!(permit.interruption_issue(),SessionChanged);
    }
    #[test]
    fn w12_ticket_identity_is_not_same_app_or_same_turn() {
        let a = fixture(true);
        let b = fixture(true);
        assert_ne!(a,b);
        assert!(a.exact_report(&a.report_key()));
        assert!(!b.exact_report(&a.report_key()));
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod copy_gate {
    use model::{AppId, SteamId};
    use std::{
        collections::BTreeMap, fs, io,
        path::{Path, PathBuf},
        sync::{Arc, LazyLock, Mutex, Weak},
    };

    pub(in super::super) const COPY_BUSY: &str =
        "The selected game copy is in use or unavailable. Wait for its file operation to finish and try again.";

    #[derive(Clone, Debug)]
    pub(in super::super) struct CopyKey {
        path: PathBuf,
        #[cfg(unix)]
        volume: u64,
        #[cfg(unix)]
        inode: Option<u64>,
    }

    impl CopyKey {
        pub(in super::super) fn new(path: &Path) -> io::Result<Self> {
            if !path.is_absolute() || path.file_name().is_none() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let mut at = path;
            let mut tail = Vec::new();
            loop {
                match fs::canonicalize(at) {
                    Ok(mut canonical) => {
                        let meta = fs::metadata(&canonical)?;
                        if !meta.is_dir() { return Err(io::ErrorKind::InvalidInput.into()); }
                        #[cfg(unix)]
                        use std::os::unix::fs::MetadataExt;
                        #[cfg(unix)]
                        let inode = tail.is_empty().then(|| meta.ino());
                        for name in tail.into_iter().rev() { canonical.push(name); }
                        return Ok(Self { path: canonical, #[cfg(unix)] volume: meta.dev(), #[cfg(unix)] inode });
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        // Downloads can target a not-yet-created folder. Follow
                        // existing ancestors, but never normalize a broken link,
                        // missing traversal segment, or another I/O error.
                        match fs::symlink_metadata(at) {
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            _ => return Err(e),
                        }
                        tail.push(at.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?.to_owned());
                        at = at.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        pub(in super::super) fn path(&self) -> &Path { &self.path }

        pub(in super::super) fn overlaps(&self, other: &Self) -> bool {
            if self.path.starts_with(&other.path) || other.path.starts_with(&self.path) { return true; }
            #[cfg(unix)]
            return self.volume == other.volume && self.inode.is_some() && self.inode == other.inode;
            #[cfg(not(unix))]
            false
        }

        fn still_same(&self, fresh: &Self) -> bool {
            if self.path != fresh.path { return false; }
            #[cfg(unix)]
            return self.volume == fresh.volume && self.inode.is_none_or(|inode| fresh.inode == Some(inode));
            #[cfg(not(unix))]
            true
        }
    }

    #[derive(Clone)]
    pub(in super::super) struct CopyUse(Arc<ActiveCopy>);
    struct ActiveCopy {
        key: CopyKey,
        // Owner/login/App accompany every file worker's copy reservation.
        // Physical disk overlap excludes even work left by an earlier login.
        _owner: SteamId,
        _login: u64,
        app: AppId,
    }

    static ACTIVE: Mutex<Vec<Weak<ActiveCopy>>> = Mutex::new(Vec::new());
    static DRAINING_INSTALL: LazyLock<Mutex<BTreeMap<AppId, CopyUse>>> = LazyLock::new(Mutex::default);
    static UNKNOWN_SHADER: Mutex<Vec<CopyUse>> = Mutex::new(Vec::new());

    impl CopyUse {
        pub(in super::super) fn claim(owner: SteamId, login: u64, app: AppId, path: &Path) -> Result<Self, &'static str> {
            if owner == 0 || login == 0 || app == 0 { return Err(COPY_BUSY); }
            let key = CopyKey::new(path).map_err(|_| COPY_BUSY)?;
            let mut active = ACTIVE.lock().map_err(|_| COPY_BUSY)?;
            active.retain(|job| job.strong_count() != 0);
            if active.iter().filter_map(Weak::upgrade).any(|job| job.key.overlaps(&key)) {
                return Err(COPY_BUSY);
            }
            let job = Arc::new(ActiveCopy { key, _owner: owner, _login: login, app });
            active.push(Arc::downgrade(&job));
            Ok(Self(job))
        }

        pub(in super::super) fn busy(path: &Path) -> bool {
            let Ok(key) = CopyKey::new(path) else { return true; };
            ACTIVE.lock().map_or(true, |active| active.iter().filter_map(Weak::upgrade).any(|job| job.key.overlaps(&key)))
        }

        pub(in super::super) fn key(&self) -> &CopyKey { &self.0.key }

        pub(in super::super) fn matches(&self, path: &Path) -> bool {
            CopyKey::new(path).is_ok_and(|fresh| self.key().still_same(&fresh))
        }

        #[cfg(test)]
        pub(in super::super) fn same_job(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
    }

    pub(in super::super) fn retain_install_drain(app: AppId, copy: CopyUse) {
        if copy.0.app == app {
            DRAINING_INSTALL.lock().unwrap_or_else(|e| e.into_inner()).entry(app).or_insert(copy);
        }
    }
    pub(in super::super) fn release_install_drain(app: AppId) {
        DRAINING_INSTALL.lock().unwrap_or_else(|e| e.into_inner()).remove(&app);
    }
    pub(in super::super) fn retain_unknown_shader(copy: CopyUse) {
        UNKNOWN_SHADER.lock().unwrap_or_else(|e| e.into_inner()).push(copy);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn native_file_gate_checks_aliases_retention_and_independent_copies() {
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("aurora-w16-copy-{}-{n}", std::process::id()));
            let a = root.join("copy");
            let b = root.join("other");
            std::fs::create_dir_all(&a).unwrap();
            std::fs::create_dir_all(&b).unwrap();
            let run = CopyUse::claim(23, 7, 42, &a).unwrap();
            let terminal = run.clone();
            assert!(run.same_job(&terminal));
            assert!(CopyUse::claim(23, 8, 42, &root.join(".").join("copy")).is_err());
            assert!(CopyUse::claim(55, 8, 99, &a).is_err());
            let another_copy = CopyUse::claim(23, 7, 42, &b).unwrap();
            assert!(!run.same_job(&another_copy));
            #[cfg(unix)]
            {
                let alias = root.join("alias");
                std::os::unix::fs::symlink(&a, &alias).unwrap();
                assert!(CopyUse::claim(23, 7, 42, &alias).is_err());
            }
            drop(run);
            assert!(CopyUse::busy(&a));
            drop(terminal);
            assert!(!CopyUse::busy(&a));
            assert!(CopyUse::busy(&b));
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use copy_gate::{COPY_BUSY, CopyKey, CopyUse, release_install_drain, retain_install_drain, retain_unknown_shader};
