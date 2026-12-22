//! Account-scoped Steam Family receipt projection and refresh throttling. No disk cache.
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use client::family::{status_matches_viewer, viewer};
use client::{Event, State};
use model::{AppId, Family, FamilyRole, FamilyStatus, SharedApp, SteamId};

use i18n::t;
use super::{Row};

const MAX_AGE: Duration = Duration::from_secs(120);
const MAX_TITLES: usize = 16;
const MANUAL_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) struct FamilyReceiptStamp {
    monotonic: Instant,
    wall: SystemTime,
}

impl FamilyReceiptStamp {
    pub(crate) fn now() -> Self {
        Self { monotonic: Instant::now(), wall: SystemTime::now() }
    }
}

#[derive(Default)]
pub(super) struct FamilyReadout {
    receipt: Option<Receipt>,
    last_refresh: Option<(SteamId, FamilyReceiptStamp)>,
}

struct Receipt {
    owner: SteamId,
    received: FamilyReceiptStamp,
    snapshot: Snapshot,
}

enum Snapshot {
    NoFamily { incoming: usize },
    Family {
        id: u64,
        name: String,
        roles: Vec<(bool, FamilyRole)>,
        incoming: usize,
        outgoing: Option<usize>,
        shared: Option<Catalog>,
    },
}

struct Catalog {
    verified: usize,
    incomplete: bool,
    titles: Vec<(String, usize)>,
}

// Wall elapsed time accounts for suspend; a backward clock correction must
// not defeat monotonic throttling or lock the retry action out indefinitely.
fn wait_left(at: FamilyReceiptStamp, now: FamilyReceiptStamp, interval: Duration) -> Option<Duration> {
    let elapsed = now.monotonic.saturating_duration_since(at.monotonic)
        .max(now.wall.duration_since(at.wall).unwrap_or_default());
    interval.checked_sub(elapsed).filter(|d| !d.is_zero())
}

fn remaining(received: FamilyReceiptStamp, now: FamilyReceiptStamp) -> Option<Duration> {
    // The wall clock also sees suspension on platforms whose monotonic
    // clock pauses during sleep. Either clock can retire a receipt.
    let age = now.monotonic.checked_duration_since(received.monotonic)?
        .max(now.wall.duration_since(received.wall).ok()?);
    MAX_AGE.checked_sub(age).filter(|left| !left.is_zero())
}

impl FamilyReadout {
    pub(super) fn manual_wait(&self, owner: SteamId, now: FamilyReceiptStamp) -> Option<Duration> {
        let (who, at) = self.last_refresh?;
        if who != owner { return None; }
        wait_left(at, now, MANUAL_RETRY)
    }

    /// Dispatch a real LoadFamily only for the same online, non-demo account.
    /// Passive redraws cannot flood a failed request; the user may retry sooner.
    pub(super) fn begin_refresh(&mut self, state: &State, now: FamilyReceiptStamp, manual: bool) -> bool {
        let Some(owner) = active_account(state) else { return false };
        if !manual && self.current(state, now).is_some() { return false; }
        let interval = if manual { MANUAL_RETRY } else { MAX_AGE };
        if self.last_refresh.is_some_and(|(who, at)| who == owner && wait_left(at, now, interval).is_some()) {
            return false;
        }
        self.last_refresh = Some((owner, now));
        true
    }

    // Only called by the app's ordered queue, which accepts Family events
    // from the existing per-connection LoginEvents sink before the app stamps
    // their enqueue time. A raw State.family value alone cannot authorize UI.
    pub(super) fn observe(
        &mut self, state: &State, event: &Event, received: Option<FamilyReceiptStamp>, now: FamilyReceiptStamp,
    ) {
        let me = active_account(state);
        if me.is_none()
            || self.receipt.as_ref().is_some_and(|r| Some(r.owner) != me)
            || matches!(event, Event::Link(_) | Event::LoggedIn { .. } | Event::LoggedOut { .. }
                | Event::LoginFailed(_) | Event::ConnectionError { .. } | Event::LoginCancelled
                | Event::FamilyAction(Ok(_)))
        {
            self.receipt = None;
            self.last_refresh = None;
            return;
        }
        if let Event::Family { steam_id, result } = event
            && Some(*steam_id) == me
        {
            // New failures, missing stamps and unverified content must not
            // fall back to a previously valid receipt or disk cache.
            self.receipt = received
                .filter(|stamp| remaining(*stamp, now).is_some())
                .and_then(|received| {
                    let snapshot = Snapshot::verified(*steam_id, result.as_ref().ok()?)?;
                    Some(Receipt { owner: *steam_id, received, snapshot })
                });
        }
    }

    pub(super) fn rows(&mut self, ctx: &egui::Context, state: &State, now: FamilyReceiptStamp) -> Vec<Row> {
        if let Some((snapshot, until_stale)) = self.current(state, now) {
            ctx.request_repaint_after(until_stale);
            return snapshot.rows();
        }
        if let Some((who, at)) = self.last_refresh
            && Some(who) == active_account(state)
            && let Some(left) = wait_left(at, now, MAX_AGE) {
            ctx.request_repaint_after(left);
        }
        let status = if active_account(state).is_none() {
            t!("Connect to Steam to manage your family.")
        } else if state.family.as_ref().is_some_and(Result::is_err) {
            t!("Could not verify your Steam Family.")
        } else {
            t!("Not verified for this session")
        };
        vec![info(t!("Family data"), status)]
    }

    fn current(&mut self, state: &State, now: FamilyReceiptStamp) -> Option<(&Snapshot, Duration)> {
        let fresh = self.receipt.as_ref().and_then(|r| {
            let live = state.family.as_ref()?.as_ref().ok()?;
            (active_account(state) == Some(r.owner)
                && status_matches_viewer(r.owner, live)
                && live.family.as_ref().map(|g| g.id) == r.snapshot.group_id())
                .then(|| remaining(r.received, now))
                .flatten()
        });
        if fresh.is_none() {
            self.receipt = None;
        }
        Some((&self.receipt.as_ref()?.snapshot, fresh?))
    }
}

fn active_account(state: &State) -> Option<SteamId> {
    viewer(state).filter(|_| state.online())
}

/// Only these two status forms are emitted by verified roster rows. A lookalike
/// catalog title does not grant access to any identity or data outside the row.
pub(super) fn is_role_row(label: &str, value: &str) -> bool {
    (value == t!("Adult") || value == t!("Child"))
        && (label == t!("You") || label.strip_prefix(t!("Member"))
            .and_then(|tail| tail.strip_prefix(' ')).and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n > 0))
}

fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

fn caption(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(72).collect::<String>().trim().to_owned()
}

impl Snapshot {
    fn verified(me: SteamId, status: &FamilyStatus) -> Option<Self> {
        if !status_matches_viewer(me, status) {
            return None;
        }
        let incoming = status.invites.len();
        let Some(group) = &status.family else { return Some(Self::NoFamily { incoming }); };
        let seen: BTreeSet<_> = group.members.iter().map(|m| m.steam_id).collect();
        // The FamilyGroups roster here contains IDs/roles, not names. Do not
        // expose raw account IDs or pull names from another account's cache.
        let mut roles: Vec<_> = group.members.iter().map(|m| (m.steam_id == me, m.role)).collect();
        roles.sort_by_key(|&(is_me, _)| !is_me);
        Some(Self::Family {
            id: group.id,
            name: caption(&group.name),
            roles,
            incoming,
            // Steam does not promise a child viewer the adult invitation list.
            outgoing: (status.role == FamilyRole::Adult).then(|| {
                let mut invitees = BTreeSet::new();
                let valid = group.invites.iter().all(|(id, role)| *id != 0 && *role != FamilyRole::Unknown
                    && !seen.contains(id) && invitees.insert(*id));
                valid.then_some(invitees.len())
            }).flatten(),
            shared: group.shared_available.then(|| Catalog::verified(group, &seen)),
        })
    }

    fn group_id(&self) -> Option<u64> {
        match self {
            Self::NoFamily { .. } => None,
            Self::Family { id, .. } => Some(*id),
        }
    }

    fn rows(&self) -> Vec<Row> {
        let (name, roles, shared, incoming, outgoing) = match self {
            Self::Family { name, roles, shared, incoming, outgoing, .. } => (name, roles, shared, incoming, outgoing),
            Self::NoFamily { incoming } => return vec![
                info(t!("Steam Family"), t!("Not a member")),
                info(t!("Incoming invitations"), incoming.to_string()),
            ],
        };
        let mut rows = Vec::new();
        if !name.is_empty() {
            rows.push(info(t!("Steam Family"), name.as_str()));
        }
        rows.push(info(t!("Family members"), roles.len().to_string()));
        rows.push(info(t!("Adult members"), roles.iter().filter(|(_, r)| *r == FamilyRole::Adult).count().to_string()));
        rows.push(info(t!("Child members"), roles.iter().filter(|(_, r)| *r == FamilyRole::Child).count().to_string()));
        rows.push(info(t!("Incoming invitations"), incoming.to_string()));
        rows.push(info(t!("Outgoing invitations"), outgoing.map_or_else(|| t!("Unavailable").to_owned(), |n| n.to_string())));
        for (i, &(me, role)) in roles.iter().enumerate() {
            let label = if me {
                t!("You").to_owned()
            } else {
                format!("{} {}", t!("Member"), i + 1)
            };
            let value = match role {
                FamilyRole::Adult => t!("Adult"),
                FamilyRole::Child => t!("Child"),
                FamilyRole::Unknown => continue,
            };
            rows.push(info(label, value));
        }
        let label = t!("Shared library");
        match shared {
            None => rows.push(info(label, t!("Unavailable"))),
            Some(catalog) => catalog.append_rows(&mut rows, label),
        }
        rows
    }
}

impl Catalog {
    fn verified(group: &Family, members: &BTreeSet<SteamId>) -> Self {
        let mut per_app = BTreeMap::<AppId, Option<&SharedApp>>::new();
        let mut incomplete = false;
        for app in &group.shared {
            if app.app_id == 0 {
                incomplete |= !app.excluded;
            } else {
                per_app.entry(app.app_id).and_modify(|row| *row = None).or_insert(Some(app));
            }
        }
        let mut verified = 0;
        let mut titles = Vec::new();
        for row in per_app.into_values() {
            let Some(app) = row else {
                incomplete = true;
                continue;
            };
            if app.excluded {
                continue;
            }
            let mut owners = BTreeSet::new();
            let title = caption(&app.name);
            if title.is_empty() || app.owners.is_empty()
                || app.owners.iter().any(|id| !members.contains(id) || !owners.insert(*id))
            {
                incomplete = true;
                continue;
            }
            verified += 1;
            if titles.len() < MAX_TITLES {
                titles.push((title, owners.len()));
            }
        }
        Self { verified, incomplete, titles }
    }

    fn append_rows(&self, rows: &mut Vec<Row>, label: &str) {
        let status = match (self.verified, self.incomplete) {
            (0, false) => t!("No shared games").to_owned(),
            (0, true) => t!("Could not verify games").to_owned(),
            (n, _) => format!("{}: {n}", t!("Verified")),
        };
        rows.push(info(label, status));
        for (title, n) in &self.titles {
            let suffix = if *n == 1 { t!("copy") } else { t!("copies") };
            rows.push(info(title.as_str(), format!("{n} {suffix}")));
        }
        if self.verified > self.titles.len() {
            rows.push(info(t!("Titles shown"), format!("{} / {}", self.titles.len(), self.verified)));
        }
        if self.incomplete {
            rows.push(info(t!("Verification"), t!("Unverified items not shown")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::Link;
    use model::FamilyMember;

    fn fixture(title: &str, owner: SteamId) -> FamilyStatus {
        FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family {
                id: 41,
                name: "Fixture family".into(),
                members: vec![
                    FamilyMember { steam_id: owner, role: FamilyRole::Adult, ..Default::default() },
                    FamilyMember { steam_id: 9, role: FamilyRole::Child, ..Default::default() },
                ],
                shared_available: true,
                shared: vec![SharedApp { app_id: 71, owners: vec![owner, 9], name: title.into(), excluded: false }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn login(id: SteamId) -> Event {
        Event::LoggedIn { steam_id: id, account: "fixture".into() }
    }

    fn apply(page: &mut FamilyReadout, state: &mut State, event: Event, received: Option<FamilyReceiptStamp>, now: FamilyReceiptStamp) {
        state.apply(&event);
        page.observe(state, &event, received, now);
    }

    fn english(rows: impl FnOnce() -> Vec<Row>) -> Vec<(String, String)> {
        crate::builtin::with_language(i18n::Lang::English, rows).into_iter().map(|r| {
            if let Row::Info { label, value } = r {
                (label, value)
            } else {
                panic!("the Family page must not expose interactive controls")
            }
        }).collect()
    }

    fn advance(now: FamilyReceiptStamp, delta: Duration) -> FamilyReceiptStamp {
        FamilyReceiptStamp { monotonic: now.monotonic + delta, wall: now.wall + delta }
    }

    #[test]
    fn verified_roster_and_catalog_are_info_only_and_hide_sensitive_ids() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        let mut status = fixture("Fixture \u{202e}Game", 7);
        let family = status.family.as_mut().unwrap();
        family.shared.push(SharedApp { app_id: 72, name: "Foreign owner".into(), owners: vec![55], excluded: false });
        family.shared.push(SharedApp { app_id: 73, name: "Excluded title".into(), owners: vec![], excluded: true });
        family.shared.push(SharedApp { app_id: 74, name: "Duplicate A".into(), owners: vec![7], excluded: false });
        family.shared.push(SharedApp { app_id: 74, name: "Duplicate B".into(), owners: vec![7], excluded: false });
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) }, Some(now), now);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&("Family members".into(), "2".into())));
        assert!(rows.contains(&("You".into(), "Adult".into())));
        assert!(rows.contains(&("Member 2".into(), "Child".into())));
        assert!(rows.contains(&("Fixture Game".into(), "2 copies".into())));
        assert!(!rows.iter().any(|(l, v)| l.contains('#') || v.contains('#')
            || l.contains("Foreign") || l.contains("Excluded") || l.contains("Duplicate")));
    }

    #[test]
    fn only_fresh_current_receipts_can_survive_and_same_account_relogin_revokes_them() {
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut p = FamilyReadout::default();
        let e = || Event::Family { steam_id: 7, result: Ok(fixture("Original", 7)) };
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        state.apply(&e());
        assert!(p.current(&state, now).is_none(), "naked cached State is not authority");
        apply(&mut p, &mut state, e(), Some(now), now);
        assert!(p.current(&state, advance(now, Duration::from_secs(119))).is_some());
        assert!(p.current(&state, advance(now, MAX_AGE)).is_none());
        apply(&mut p, &mut state, e(), Some(now), now);
        apply(&mut p, &mut state, login(7), None, now);
        assert!(state.family.is_some(), "same-account State cache intentionally remains");
        assert!(p.current(&state, now).is_none());
        apply(&mut p, &mut state, e(), Some(now), now);
        apply(&mut p, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }), None, now);
        apply(&mut p, &mut state, e(), Some(now), now);
        apply(&mut p, &mut state, Event::Link(Link::Online), None, now);
        assert!(p.current(&state, now).is_none());
        apply(&mut p, &mut state, login(11), None, now);
        apply(&mut p, &mut state, e(), Some(now), now);
        assert!(p.current(&state, now).is_none(), "another account's late reply");
        let e2 = Event::Family { steam_id: 11, result: Ok(fixture("New account", 11)) };
        apply(&mut p, &mut state, e2, Some(now), now);
        let ctx = egui::Context::default();
        assert!(english(|| p.rows(&ctx, &state, now)).iter().any(|(l, _)| l == "New account"));
    }

    #[test]
    fn old_or_unstamped_queue_failures_and_mutations_cannot_expose_the_previous_result() {
        let now = advance(FamilyReceiptStamp::now(), MAX_AGE);
        let mut state = State::default();
        let mut p = FamilyReadout::default();
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        let ok = || Event::Family { steam_id: 7, result: Ok(fixture("Any", 7)) };
        let sleeping_stamp = FamilyReceiptStamp { wall: now.wall - MAX_AGE, ..now };
        let pre_queued_stamp = FamilyReceiptStamp { monotonic: now.monotonic - MAX_AGE, ..now };
        for received in [None, Some(sleeping_stamp), Some(pre_queued_stamp), Some(advance(now, Duration::from_secs(1)))] {
            apply(&mut p, &mut state, ok(), Some(now), now);
            assert!(p.current(&state, now).is_some());
            apply(&mut p, &mut state, ok(), received, now);
            assert!(p.current(&state, now).is_none());
        }
        apply(&mut p, &mut state, ok(), Some(now), now);
        apply(&mut p, &mut state, Event::Family { steam_id: 7, result: Err("not rendered".into()) }, Some(now), now);
        assert!(p.current(&state, now).is_none());
        apply(&mut p, &mut state, ok(), Some(now), now);
        apply(&mut p, &mut state, Event::FamilyAction(Ok(model::FamilyActionDone::Left)), None, now);
        assert!(p.current(&state, now).is_none());
    }

    #[test]
    fn w2b_family_refresh_is_online_owner_scoped_and_rate_limited() {
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut p = FamilyReadout::default();
        assert!(!p.begin_refresh(&state, now, true));
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        assert!(p.begin_refresh(&state, now, false));
        assert_eq!(p.manual_wait(7, advance(now, Duration::from_secs(1))), Some(Duration::from_secs(4)));
        assert!(p.manual_wait(8, now).is_none());
        assert!(!p.begin_refresh(&state, advance(now, Duration::from_secs(1)), true));
        assert!(p.begin_refresh(&state, advance(now, Duration::from_secs(5)), true));
        state.apply(&login(8));
        assert!(p.begin_refresh(&state, advance(now, Duration::from_secs(6)), false));
    }

    #[test]
    fn w27_family_retry_readout_and_dispatch_agree_after_sleep() {
        let mut state = State::default();
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        let mut page = FamilyReadout::default();
        let at = FamilyReceiptStamp::now();
        assert!(page.begin_refresh(&state, at, false));
        let woke = FamilyReceiptStamp { wall: at.wall + Duration::from_secs(30), ..at };
        assert_eq!(page.manual_wait(7, woke), None);
        assert!(page.begin_refresh(&state, woke, true));
        assert!(!page.begin_refresh(&state, woke, true));
        assert_eq!(page.manual_wait(8, woke), None);
        state.apply(&Event::Link(Link::Offline));
        assert!(!page.begin_refresh(&state, advance(woke, MAX_AGE), true));
        let rollback = FamilyReceiptStamp { monotonic: woke.monotonic + MANUAL_RETRY, wall: at.wall };
        assert_eq!(page.manual_wait(7, rollback), None);
    }

    #[test]
    fn w2b_roles_and_pending_counts_come_from_the_correct_collections() {
        let mut s = fixture("Game", 7);
        s.family.as_mut().unwrap().invites.push((19, FamilyRole::Child));
        let rows = english(|| Snapshot::verified(7, &s).unwrap().rows());
        for (label, value) in [("Adult members", "1"), ("Child members", "1"), ("Incoming invitations", "0"), ("Outgoing invitations", "1")] {
            assert!(rows.contains(&(label.to_owned(), value.to_owned())));
        }
        let mut none = FamilyStatus::default();
        none.invites.push(model::FamilyInvite { family_id: 32, inviter: 42, role: FamilyRole::Adult, ..Default::default() });
        assert!(matches!(Snapshot::verified(7, &none), Some(Snapshot::NoFamily { incoming: 1 })));
        none.invites.push(none.invites[0].clone());
        assert!(Snapshot::verified(7, &none).is_none());
    }

    #[test]
    fn empty_incomplete_and_invalid_payloads_are_distinct() {
        let f = Snapshot::verified(7, &FamilyStatus::default()).unwrap();
        assert!(matches!(f, Snapshot::NoFamily { incoming: 0 }));
        assert!(english(|| f.rows()).iter().any(|(_, v)| v == "Not a member"));
        let mut status = fixture("Not visible", 7);
        status.family.as_mut().unwrap().shared_available = false;
        let f = Snapshot::verified(7, &status).unwrap();
        let rows = english(|| f.rows());
        assert!(rows.contains(&("Shared library".into(), "Unavailable".into())));
        assert!(rows.iter().all(|(l, _)| l != "Not visible"));
        let g = status.family.as_mut().unwrap();
        g.shared_available = true;
        g.shared.clear();
        let f = Snapshot::verified(7, &status).unwrap();
        assert!(english(|| f.rows()).iter().any(|(_, v)| v == "No shared games"));
        status.family.as_mut().unwrap().members[0].steam_id = 55;
        assert!(Snapshot::verified(7, &status).is_none());
    }
}
