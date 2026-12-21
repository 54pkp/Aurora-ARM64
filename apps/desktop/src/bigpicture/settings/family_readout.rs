//! Read-only Steam Family projection. No account requests, commands or disk cache.
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use client::family::{is_verified_member, viewer};
use client::{Event, State};
use model::{AppId, Family, FamilyRole, FamilyStatus, SharedApp, SteamId};

use super::{Row, bi};

const MAX_AGE: Duration = Duration::from_secs(120);
const MAX_TITLES: usize = 16;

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
}

struct Receipt {
    owner: SteamId,
    received: FamilyReceiptStamp,
    snapshot: Snapshot,
}

enum Snapshot {
    NoFamily,
    Family {
        id: u64,
        name: String,
        roles: Vec<(bool, FamilyRole)>,
        shared: Option<Catalog>,
    },
}

struct Catalog {
    verified: usize,
    incomplete: bool,
    titles: Vec<(String, usize)>,
}

fn remaining(received: FamilyReceiptStamp, now: FamilyReceiptStamp) -> Option<Duration> {
    // The wall clock also sees suspension on platforms whose monotonic
    // clock pauses during sleep. Either clock can retire a receipt.
    let age = now.monotonic.checked_duration_since(received.monotonic)?
        .max(now.wall.duration_since(received.wall).ok()?);
    MAX_AGE.checked_sub(age).filter(|left| !left.is_zero())
}

impl FamilyReadout {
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
        vec![info(bi("Family data", "家庭资料"), bi("Not verified for this session", "本次会话暂无已核验资料"))]
    }

    fn current(&mut self, state: &State, now: FamilyReceiptStamp) -> Option<(&Snapshot, Duration)> {
        let fresh = self.receipt.as_ref().and_then(|r| {
            let live = state.family.as_ref()?.as_ref().ok()?;
            (active_account(state) == Some(r.owner)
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
    (value == bi("Adult", "成人") || value == bi("Child", "儿童"))
        && (label == bi("You", "你") || label.strip_prefix(bi("Member", "成员"))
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
        if me == 0 || status.invites.iter().any(|i| i.family_id == 0 || i.inviter == me) {
            return None;
        }
        let Some(group) = &status.family else {
            return (status.role == FamilyRole::Unknown).then_some(Self::NoFamily);
        };
        if group.id == 0 || !is_verified_member(group, status.role, me, me) {
            return None;
        }
        let mut seen = BTreeSet::new();
        if group.members.iter().any(|m| {
            m.steam_id == 0 || m.role == FamilyRole::Unknown || !seen.insert(m.steam_id)
        }) {
            return None;
        }
        // The FamilyGroups roster here contains IDs/roles, not names. Do not
        // expose raw account IDs or pull names from another account's cache.
        let mut roles: Vec<_> = group.members.iter().map(|m| (m.steam_id == me, m.role)).collect();
        roles.sort_by_key(|&(is_me, _)| !is_me);
        Some(Self::Family {
            id: group.id,
            name: caption(&group.name),
            roles,
            shared: group.shared_available.then(|| Catalog::verified(group, &seen)),
        })
    }

    fn group_id(&self) -> Option<u64> {
        match self {
            Self::NoFamily => None,
            Self::Family { id, .. } => Some(*id),
        }
    }

    fn rows(&self) -> Vec<Row> {
        let Self::Family { name, roles, shared, .. } = self else {
            return vec![info(bi("Steam Family", "Steam 家庭"), bi("Not a member", "未加入家庭"))];
        };
        let mut rows = Vec::new();
        if !name.is_empty() {
            rows.push(info(bi("Steam Family", "Steam 家庭"), name.as_str()));
        }
        rows.push(info(bi("Family members", "家庭成员"), roles.len().to_string()));
        for (i, &(me, role)) in roles.iter().enumerate() {
            let label = if me {
                bi("You", "你").to_owned()
            } else {
                format!("{} {}", bi("Member", "成员"), i + 1)
            };
            let value = match role {
                FamilyRole::Adult => bi("Adult", "成人"),
                FamilyRole::Child => bi("Child", "儿童"),
                FamilyRole::Unknown => continue,
            };
            rows.push(info(label, value));
        }
        let label = bi("Shared library", "共享游戏库");
        match shared {
            None => rows.push(info(label, bi("Unavailable", "未取得"))),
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
            (0, false) => bi("No shared games", "没有共享游戏").to_owned(),
            (0, true) => bi("Could not verify games", "无法核验共享游戏").to_owned(),
            (n, _) => format!("{}: {n}", bi("Verified", "已核验")),
        };
        rows.push(info(label, status));
        for (title, n) in &self.titles {
            let suffix = if *n == 1 { bi("copy", "份副本") } else { bi("copies", "份副本") };
            rows.push(info(title.as_str(), format!("{n} {suffix}")));
        }
        if self.verified > self.titles.len() {
            rows.push(info(bi("Titles shown", "显示游戏数"), format!("{} / {}", self.titles.len(), self.verified)));
        }
        if self.incomplete {
            rows.push(info(bi("Verification", "核验"), bi("Unverified items not shown", "未核验的项目未显示")));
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
    fn empty_incomplete_and_invalid_payloads_are_distinct() {
        let f = Snapshot::verified(7, &FamilyStatus::default()).unwrap();
        assert!(matches!(f, Snapshot::NoFamily));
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
