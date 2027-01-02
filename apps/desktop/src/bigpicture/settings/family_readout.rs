//! Account-scoped Steam Family receipt projection and refresh throttling. No disk cache.
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use client::family::{CopyUse, FamilyGuardScope, copy_occupancy_with_lifetime, family_guard_scope, status_matches_viewer, viewer};
use client::{Event, State};
use model::{AppId, Family, FamilyRole, FamilyStatus, PersonaState, SharedApp, SteamId};

use i18n::t;
use super::{Row};

const MAX_AGE: Duration = Duration::from_secs(120);
const MAX_TITLES: usize = 16;
const MANUAL_RETRY: Duration = Duration::from_secs(5);
const MANUAL_RETRY_DEADLINE: Duration = Duration::from_secs(30);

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

/// Local readout/throttle identity, not an admission or permission token.
/// This is the same weak connection witness used by client::family::ScopedValue.
struct ReadScope {
    owner: SteamId,
    epoch: u64,
    connection: Option<std::sync::Weak<()>>,
}

impl ReadScope {
    fn current(state: &State) -> Option<Self> {
        Some(Self {
            owner: active_account(state)?,
            epoch: state.launch_epoch,
            connection: state.inventory_access.as_ref().map(std::sync::Arc::downgrade),
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch
            && match (&self.connection, &other.connection) {
                (Some(a), Some(b)) => a.ptr_eq(b),
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Default)]
pub(super) struct FamilyReadout {
    scope: Option<ReadScope>,
    receipt: Option<Receipt>,
    // Generic error status only; an unadmitted or old State.family error
    // does not become the current page's result.
    failure: Option<FamilyReceiptStamp>,
    last_refresh: Option<(SteamId, u64, FamilyReceiptStamp)>,
    // Reason only: never keep or expose the expired roster or copy data.
    expired_receipt: Option<(SteamId, u64)>,
    retry: Option<ManualRetry>,
    // Once this Settings view issued a scoped read, passive roster pushes
    // never attest to that request, including after its terminal result.
    scoped_mode: bool,
    scoped_read: Option<client::FamilySettingsRead>,
    enqueue_rejected: bool,
    focus_generation: u64,
    rendered_member_focus: Vec<egui::Id>,
}

#[derive(Clone, Copy)]
struct ManualRetry {
    owner: SteamId,
    epoch: u64,
    requested: FamilyReceiptStamp,
    timed_out: bool,
}

impl ManualRetry {
    fn wait(&self, now: FamilyReceiptStamp) -> Option<Duration> {
        if self.timed_out { return None; }
        wait_left(self.requested, now, MANUAL_RETRY_DEADLINE)
    }
}

struct Receipt {
    owner: SteamId,
    epoch: u64,
    received: FamilyReceiptStamp,
    snapshot: Snapshot,
    // A roster receipt alone is not permission to display live copy use.
    occupancy_scope: Option<FamilyGuardScope>,
    // Current actor's existing catalogue revision with the stamped receipt.
    authority: Option<client::family::ScopedValue<()>>,
}

enum Snapshot {
    NoFamily { incoming: usize },
    Family {
        id: u64,
        name: String,
        roles: Vec<(SteamId, FamilyRole, u64)>,
        // Names/presence are presentation evidence, never membership authority.
        // Limit storage to this verified roster and this fresh receipt.
        personas: BTreeMap<SteamId, MemberPresentation>,
        incoming: usize,
        outgoing: Option<usize>,
        shared: Option<Catalog>,
    },
}

struct MemberPresentation {
    name: String,
    status: PersonaState,
    received: FamilyReceiptStamp,
}

impl MemberPresentation {
    fn observed(persona: &model::Persona, now: FamilyReceiptStamp) -> Self {
        // display_name() falls back to a raw account ID; never use that fallback.
        let name = persona.nickname.as_deref().filter(|name| !name.trim().is_empty())
            .unwrap_or(persona.name.as_str());
        Self { name: caption(name), status: persona.state, received: now }
    }

    fn visible_status(&self) -> &'static str {
        match self.status {
            // Another member's invisible state is never exposed as invisible.
            PersonaState::Offline | PersonaState::Invisible => t!("Offline"),
            PersonaState::Online => t!("Online"),
            PersonaState::Busy => t!("Busy"),
            PersonaState::Away => t!("Away"),
            PersonaState::Snooze => t!("Snooze"),
            PersonaState::LookingToTrade => t!("Looking to trade"),
            PersonaState::LookingToPlay => t!("Looking to play"),
        }
    }
}

#[derive(PartialEq,Eq)]
struct Catalog {
    verified: usize,
    incomplete: bool,
    titles: Vec<CatalogTitle>,
}

#[derive(PartialEq,Eq)]
struct CatalogTitle {
    app_id: AppId,
    title: String,
    owners: Vec<SteamId>,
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
    pub(super) fn revoke(&mut self) {
        self.focus_generation = self.focus_generation.wrapping_add(1);
        self.scope = None;
        self.receipt = None;
        self.failure = None;
        self.last_refresh = None;
        self.expired_receipt = None;
        self.retry = None;
        // Drop the request, not its provenance requirement. On a renewed
        // transport a passive push is still not a receipt from Settings.
        self.scoped_read = None;
        self.enqueue_rejected = false;
    }

    fn sync_scope(&mut self, state: &State) {
        let next = ReadScope::current(state);
        let same = self.scope.as_ref().zip(next.as_ref()).is_some_and(|(a,b)| a.same(b));
        if !same {
            // Rotation from no credential to a live one, or replacement with
            // the same owner/epoch, must not leave an old two-minute throttle.
            self.revoke();
            self.scope = next;
        }
    }

    fn current_failure(&mut self, state: &State, now: FamilyReceiptStamp) -> bool {
        if self.failure.is_some_and(|stamp| remaining(stamp, now).is_some())
            // In scoped mode, failure is the exact Settings request's own
            // generic terminal receipt, not the shared passive roster.
            && (self.scoped_mode || state.family.as_ref().is_some_and(Result::is_err))
        {
            true
        } else {
            self.failure = None;
            false
        }
    }

    fn update_retry(&mut self, state: &State, now: FamilyReceiptStamp) {
        let Some(retry) = &mut self.retry else { return };
        if active_account(state) != Some(retry.owner) || state.launch_epoch != retry.epoch {
            self.retry = None;
        } else if retry.wait(now).is_none() {
            // Once timed out, a subsequent backward clock correction cannot
            // resurrect the in-flight display or admit a late result.
            retry.timed_out = true;
        }
    }

    pub(super) fn manual_wait(&self, owner: SteamId, now: FamilyReceiptStamp) -> Option<Duration> {
        if let Some(wait) = self.retry
            .filter(|retry| retry.owner == owner)
            .and_then(|retry| retry.wait(now))
        {
            return Some(wait);
        }
        let (who, _, at) = self.last_refresh?;
        if who != owner { return None; }
        wait_left(at, now, MANUAL_RETRY)
    }

    /// Dispatch a real LoadFamily only for the same online, non-demo account.
    /// Passive redraws cannot flood a failed request; the user may retry sooner.
    pub(super) fn begin_refresh(&mut self, state: &State, now: FamilyReceiptStamp, manual: bool) -> bool {
        self.sync_scope(state);
        self.update_retry(state, now);
        let Some(owner) = active_account(state) else { return false };
        let has_current = self.current(state, now).is_some();
        if (!manual && has_current) || self.retry.is_some_and(|retry| !retry.timed_out) {
            return false;
        }
        let interval = if manual { MANUAL_RETRY } else { MAX_AGE };
        if self.last_refresh.is_some_and(|(who, epoch, at)| who == owner && epoch == state.launch_epoch
            && wait_left(at, now, interval).is_some()) {
            return false;
        }
        let retry = manual && (self.current_failure(state, now)
            || self.expired_receipt == Some((owner, state.launch_epoch))
            || self.retry.is_some_and(|retry| retry.timed_out));
        // The Settings caller submits LoadFamily synchronously when this
        // admission returns true. The command exposes no queue receipt or
        // per-request ID; this describes a bounded wait for the readout only.
        self.retry = retry.then_some(ManualRetry {
            owner, epoch: state.launch_epoch, requested: now, timed_out: false,
        });
        // While LoadFamily is in flight, the prior roster and its named or
        // counted copy activity are not the result of this refresh. This
        // retires only the settings readout, not the client's launch evidence.
        self.receipt = None;
        self.failure = None;
        self.last_refresh = Some((owner, state.launch_epoch, now));
        true
    }

    /// Real Settings entry: the exact command identity owns the displayed wait.
    /// Timeout and admission rejection require a new gesture; redraw cannot replay them.
    pub(super) fn submit_refresh(&mut self, state: &State, now: FamilyReceiptStamp, manual: bool,
        enqueue: impl FnOnce(client::FamilySettingsRead) -> bool) -> bool {
        self.sync_scope(state);
        self.update_retry(state, now);
        if !manual && (self.enqueue_rejected || self.retry.is_some_and(|r| r.timed_out)) { return false; }
        let Some(request) = client::FamilySettingsRead::new(state) else { return false; };
        if !self.begin_refresh(state, now, manual) { return false; }
        self.scoped_mode = true;
        self.scoped_read = Some(request.clone());
        self.enqueue_rejected = !enqueue(request);
        if self.enqueue_rejected {
            self.scoped_read = None;
            self.retry = None;
        } else {
            self.retry = Some(ManualRetry { owner: state.steam_id, epoch: state.launch_epoch,
                requested: now, timed_out: false });
        }
        true
    }

    // Only called by the app's ordered queue, which accepts Family events
    // from the existing per-connection LoginEvents sink before the app stamps
    // their enqueue time. A raw State.family value alone cannot authorize UI.
    pub(super) fn observe(
        &mut self, state: &State, event: &Event, received: Option<FamilyReceiptStamp>, now: FamilyReceiptStamp,
    ) {
        self.sync_scope(state);
        let me = active_account(state);
        self.update_retry(state, now);
        // LaunchEpoch retires State.family even when the account and link
        // stay the same. A prior request must not throttle its replacement.
        if self.last_refresh.is_some_and(|(owner, epoch, _)| Some(owner) != me || epoch != state.launch_epoch) {
            self.last_refresh = None;
        }
        if self.receipt.as_ref().is_some_and(|r| r.epoch != state.launch_epoch) {
            self.receipt = None;
        }
        if me.is_none()
            || self.receipt.as_ref().is_some_and(|r| Some(r.owner) != me)
            // An Online->Online notification is not a disconnect. sync_scope
            // already retired changes of owner, epoch or connection; a real
            // offline/reconnecting event has no active account above.
            || matches!(event, Event::LoggedIn { .. } | Event::LoggedOut { .. }
                | Event::LoginFailed(_) | Event::Connecting | Event::ConnectionError { .. } | Event::LoginCancelled
                | Event::FamilyAction(Ok(_)))
        {
            self.revoke();
            return;
        }
        if let Event::Personas(list) = event {
            // The existing ordered app queue has already applied the event.
            // Observe only the members in a current verified receipt; ignore
            // unrelated personas and never fetch/request identity independently.
            if self.current(state, now).is_some()
                && let Some(Receipt { snapshot: Snapshot::Family { roles, personas, .. }, .. }) = &mut self.receipt
            {
                for persona in list.iter().filter(|p| roles.iter().any(|(id, _, _)| *id == p.steam_id)) {
                    personas.insert(persona.steam_id, MemberPresentation::observed(persona, now));
                }
            }
        }
        // A passive read is never a receipt for this request. It can only
        // retire an already displayed, contradicted fact. Do it at delivery:
        // two passive changes may occur before the next paint.
        if self.scoped_mode && matches!(event, Event::Family { steam_id, .. } if Some(*steam_id) == me)
            && self.receipt.is_some()
        {
            // The client witness intentionally excludes presentation metadata.
            // Check the bounded displayed projection on delivery, not on every paint.
            let presentation_current = self.receipt.as_ref().zip(
                state.family.as_ref().and_then(|live| live.as_ref().ok())
            ).is_some_and(|(receipt, live)| receipt.snapshot.matches_presentation(live));
            if presentation_current {
                self.current(state, now);
            } else {
                self.receipt = None;
            }
        }
        let roster = match event {
            Event::SettingsFamilyReadback { request, result } if self.scoped_mode
                && request.matches_state(state)
                && self.scoped_read.as_ref().is_some_and(|pending| pending.same_request(request)) =>
                me.map(|owner| (owner, result, true)),
            Event::Family { steam_id, result } if !self.scoped_mode => Some((*steam_id, result, false)),
            _ => None,
        };
        if let Some((steam_id, result, scoped)) = roster && Some(steam_id) == me {
            let steam_id = &steam_id;
            if let Some(retry) = self.retry {
                // Only a fresh, ordered reply for the current account/session
                // can finish the wait. Ignore earlier, unstamped and late
                // events; none can restore an earlier readout.
                if retry.timed_out || !received.is_some_and(|stamp| {
                    stamp.monotonic > retry.requested.monotonic && remaining(stamp, now).is_some()
                }) {
                    return;
                }
                self.retry = None;
                if scoped { self.scoped_read = None; }
                self.expired_receipt = None;
            }
            // New failures, missing stamps and unverified content must not
            // fall back to a previously valid receipt or disk cache.
            let admitted = received
                .filter(|stamp| remaining(*stamp, now).is_some())
                // An already queued reply predating the refresh cannot restore
                // the previous roster OR present an old transport error.
                .filter(|stamp| !self.last_refresh.is_some_and(|(owner, epoch, requested)|
                    owner == *steam_id && epoch == state.launch_epoch && stamp.monotonic < requested.monotonic));
            self.receipt = None;
            self.failure = None;
            if let Some(received) = admitted {
                if result.is_err() && (scoped || state.family.as_ref().is_some_and(Result::is_err)) {
                    // Keep only generic failure + freshness; never raw text.
                    self.failure = Some(received);
                } else if let Some(snapshot) = result.as_ref().ok()
                    .and_then(|status| Snapshot::verified(*steam_id, status))
                    // The readback is Settings-only and does not update State.family.
                    // Do not bind an older visible catalogue to a newer client witness.
                    .filter(|snapshot| !scoped || state.family.as_ref().and_then(|live| live.as_ref().ok())
                        .is_some_and(|live| snapshot.matches_presentation(live))) {
                    let occupancy_scope = family_guard_scope(state)
                        .filter(FamilyGuardScope::has_connection_identity);
                    let authority=client::family::ScopedValue::new(state, ());
                    self.receipt = Some(Receipt { owner: *steam_id, epoch: state.launch_epoch,
                        received, snapshot, occupancy_scope, authority });
                }
            }
            if self.receipt.is_some() || self.failure.is_some() {
                self.expired_receipt = None;
            }
        }
    }

    pub(super) fn rows(&mut self, ctx: &egui::Context, state: &State, now: FamilyReceiptStamp) -> Vec<Row> {
        self.sync_scope(state);
        self.update_retry(state, now);
        if let Some(retry) = self.retry {
            let status = if let Some(left) = retry.wait(now) {
                ctx.request_repaint_after(left);
                t!("Loading")
            } else {
                t!("request timed out")
            };
            return vec![info(t!("Family data"), status)];
        }
        let occupancy_state = self.receipt.as_ref().and_then(|receipt| receipt.occupancy_scope.as_ref())
            .filter(|scope| family_guard_scope(state).as_ref() == Some(*scope))
            .map(|_| (state, ctx));
        if let Some((snapshot, until_stale)) = self.current(state, now) {
            ctx.request_repaint_after(until_stale);
            return snapshot.rows_at(now, occupancy_state);
        }
        if let Some((who, epoch, at)) = self.last_refresh
            && Some(who) == active_account(state) && state.launch_epoch == epoch
            && let Some(left) = wait_left(at, now, MAX_AGE) {
            ctx.request_repaint_after(left);
        }
        let status = if active_account(state).is_none() {
            family_unavailable_reason(state)
        } else if self.enqueue_rejected {
            t!("Could not verify your Steam Family.")
        } else if self.current_failure(state, now) {
            // In-game readers may not perform automatic refreshes, but still
            // retire even generic old failure status at its real deadline.
            if let Some(left) = self.failure.and_then(|stamp| remaining(stamp, now)) {
                ctx.request_repaint_after(left);
            }
            t!("Could not verify your Steam Family.")
        } else if self.expired_receipt.is_some() {
            t!("Family data expired. Refresh Steam Family to check again.")
        } else {
            t!("Not verified for this session")
        };
        vec![info(t!("Family data"), status)]
    }

    // Only call for the verified Info rows just returned by rows(). The
    // occurrence number and alias are presentation, never the focus owner.
    pub(super) fn member_focus_key(&self, label: &str, value: &str) -> Option<egui::Id> {
        if !is_role_row(label, value) { return None; }
        let receipt = self.receipt.as_ref()?;
        let Snapshot::Family { id, roles, .. } = &receipt.snapshot else { return None; };
        let ord = if label == t!("You") { 0 } else {
            label.strip_prefix(t!("Member"))?.trim_start().parse::<usize>().ok()?.checked_sub(1)?
        };
        let &(member, role, joined) = roles.get(ord)?;
        Some(family_member_focus_id(self.focus_generation, receipt.owner, receipt.epoch,
            *id, member, role, joined))
    }

    // Keep only opaque keys from the previous rendered list. This must also
    // see the loading/empty projection so an old position is never restored
    // by the generic body fallback while the receipt is unavailable.
    pub(super) fn retired_member_focus(&mut self, rows: &[Row], current: Option<egui::Id>) -> bool {
        let keys = rows.iter().filter_map(|row| match row {
            Row::Info { label, value } => self.member_focus_key(label, value),
            _ => None,
        }).collect::<Vec<_>>();
        let retired = current.is_some_and(|id| self.rendered_member_focus.contains(&id) && !keys.contains(&id));
        self.rendered_member_focus = keys;
        retired
    }

    fn current(&mut self, state: &State, now: FamilyReceiptStamp) -> Option<(&Snapshot, Duration)> {
        let active = active_account(state);
        if self.expired_receipt.is_some_and(|(owner, epoch)| {
            active != Some(owner) || epoch != state.launch_epoch
        }) {
            self.expired_receipt = None;
        }
        let scoped = self.receipt.as_ref().filter(|r| {
            let Some(live) = state.family.as_ref().and_then(|family| family.as_ref().ok()) else {
                return false;
            };
            active == Some(r.owner)
                && r.epoch == state.launch_epoch
                // A late roster from a LoadFamily already in flight can
                // arrive after the viewer has left or deleted the family.
                // Cold receipts are allowed before the connection identity,
                // but cannot override the reducer's revoked family scope.
                && if live.family.is_some() { family_guard_scope(state).is_some() }
                    else { status_matches_viewer(r.owner, live) }
                && r.snapshot.matches_roster(r.owner, live)
                && match r.authority.as_ref(){
                    Some(authority)=>authority.get(state).is_some(),
                    // A stamped cold roster may precede an actor credential.
                    // Never promote it to the new connection or keep revoked
                    // catalogue rows. Only this rare cold path inspects the
                    // actual compared readout; normal paint uses the witness.
                    None=>client::family::ScopedValue::new(state,()).is_none()
                        && r.snapshot.matches_presentation(live),
                }
        });
        let fresh = scoped.and_then(|r| remaining(r.received, now));
        if fresh.is_none() {
            if let Some(r) = scoped {
                self.expired_receipt = Some((r.owner, r.epoch));
            }
            self.receipt = None;
        }
        Some((&self.receipt.as_ref()?.snapshot, fresh?))
    }
}

// Presentation only: never infer an actionable login from retained account
// details. The caller still requires its existing visit and session scope.
pub(super) fn family_unavailable_reason(state: &State) -> &'static str {
    if state.account == "demo" {
        t!("Unavailable in Demo mode")
    } else if viewer(state).is_none() {
        t!("Sign in to view your Steam Family.")
    } else {
        match state.link {
            client::Link::Offline => t!("Connect to Steam to manage your family."),
            client::Link::Reconnecting { .. } => t!("Reconnecting…"),
            client::Link::Online => t!("Not verified for this session"),
        }
    }
}

fn active_account(state: &State) -> Option<SteamId> {
    viewer(state).filter(|_| state.online())
}

// UI-local widget identity only. Never reuse a joined incarnation or emit
// these components as a label, action payload, or log value.
fn family_member_focus_id(generation: u64, viewer: SteamId, epoch: u64, group: u64,
    member: SteamId, role: FamilyRole, joined: u64) -> egui::Id {
    egui::Id::unique(("bp-family-member-readout", generation, viewer, epoch, group,
        member, role as u8, joined))
}

/// Only these two status forms are emitted by verified roster rows. A lookalike
/// catalog title does not grant access to any identity or data outside the row.
pub(super) fn is_role_row(label: &str, value: &str) -> bool {
    let role = value.split(" · ").next().unwrap_or_default();
    (role == t!("Adult") || role == t!("Child"))
        && (label == t!("You") || label.strip_prefix(t!("Member"))
            .and_then(|tail| tail.strip_prefix(' ')).and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n > 0))
}

fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

fn caption(text: &str) -> String {
    let mut chars = text.trim().chars().filter(|c| !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
    let mut value = chars.by_ref().take(72).collect::<String>().trim().to_owned();
    if !value.is_empty() && chars.next().is_some() {
        value.push('…');
    }
    value
}

// The exact receipt and its passive consistency check share the same
// adult-only proof. A child's unavailable count is never inferred as zero.
fn outgoing_invitation_count(role: FamilyRole, group: &Family, members: &BTreeSet<SteamId>) -> Option<usize> {
    if role != FamilyRole::Adult { return None; }
    let mut invitees = BTreeSet::new();
    let valid = group.invites.iter().all(|(id, role)| *id != 0 && *role != FamilyRole::Unknown
        && !members.contains(id) && invitees.insert(*id));
    valid.then_some(invitees.len())
}

impl Snapshot {
    fn verified(me: SteamId, status: &FamilyStatus) -> Option<Self> {
        if !status_matches_viewer(me, status) {
            return None;
        }
        let incoming = status.invites.len();
        let Some(group) = &status.family else { return Some(Self::NoFamily { incoming }); };
        let seen: BTreeSet<_> = group.members.iter().map(|m| m.steam_id).collect();
        // Keep IDs only inside this account-scoped receipt to reject same-group
        // membership/role/rejoin changes. Never use them in public row labels or keys.
        let mut roles: Vec<_> = group.members.iter().map(|m| (m.steam_id, m.role, m.joined)).collect();
        // Preserve the ordinal (and its Settings focus key) when Steam sends
        // the same verified members in a different order. Use private receipt
        // fields only: viewer first, then join time, with a stable tie-breaker.
        roles.sort_by_key(|&(member, _, joined)| (member != me, joined, member));
        Some(Self::Family {
            id: group.id,
            name: caption(&group.name),
            roles,
            personas: BTreeMap::new(),
            incoming,
            outgoing: outgoing_invitation_count(status.role, group, &seen),
            shared: group.shared_available.then(|| Catalog::verified(group, &seen)),
        })
    }

    // A same-group reply can revoke a member or change the viewer's role.
    // Compare the actual membership incarnation too, not names, counts, or group ID alone.
    fn matches_roster(&self, me: SteamId, live: &FamilyStatus) -> bool {
        match (self, &live.family) {
            (Self::NoFamily { incoming }, None) => live.role == FamilyRole::Unknown && *incoming == live.invites.len(),
            (Self::Family { id, roles, incoming, outgoing, .. }, Some(group)) => {
                *id == group.id
                    && roles.len() == group.members.len()
                    && roles.iter().all(|(member, role, joined)| group.members.iter().any(|m| {
                        m.steam_id == *member && m.role == *role && m.joined == *joined
                    }))
                    && roles.iter().any(|(member, role, _)| *member == me && *role == live.role)
                    && *incoming == live.invites.len()
                    // Compare only the displayed aggregate; passive replies cannot
                    // publish invitation identities or replace the exact receipt.
                    && *outgoing == outgoing_invitation_count(live.role, group,
                        &roles.iter().map(|(member, _, _)| *member).collect())
            }
            _ => false,
        }
    }

    fn matches_presentation(&self,live:&FamilyStatus)->bool{
        match (self,&live.family){
            (Self::NoFamily { .. }, None) => true, // matches_roster already verified the live count
            (Self::Family{ name, shared, roles, .. },Some(group))=>{
                let members=roles.iter().map(|(id,_,_)|*id).collect::<BTreeSet<_>>();
                *name == caption(&group.name)
                    && shared.as_ref() == group.shared_available.then(|| Catalog::verified(group, &members)).as_ref()
            },
            _=>false,
        }
    }

    #[cfg(test)]
    fn rows(&self) -> Vec<Row> {
        self.rows_at(FamilyReceiptStamp::now(), None)
    }

    fn rows_at(&self, now: FamilyReceiptStamp, occupancy_state: Option<(&State, &egui::Context)>) -> Vec<Row> {
        let (name, roles, personas, shared, incoming, outgoing) = match self {
            Self::Family { name, roles, personas, shared, incoming, outgoing, .. } => (name, roles, personas, shared, incoming, outgoing),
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
        rows.push(info(t!("Adult members"), roles.iter().filter(|(_, r, _)| *r == FamilyRole::Adult).count().to_string()));
        rows.push(info(t!("Child members"), roles.iter().filter(|(_, r, _)| *r == FamilyRole::Child).count().to_string()));
        rows.push(info(t!("Incoming invitations"), incoming.to_string()));
        rows.push(info(t!("Outgoing invitations"), outgoing.map_or_else(|| t!("Unavailable").to_owned(), |n| n.to_string())));
        for (i, &(member, role, _)) in roles.iter().enumerate() {
            let label = if i == 0 {
                t!("You").to_owned()
            } else {
                format!("{} {}", t!("Member"), i + 1)
            };
            let value = match role {
                FamilyRole::Adult => t!("Adult"),
                FamilyRole::Child => t!("Child"),
                FamilyRole::Unknown => continue,
            };
            // Keep the stable ordinal label/focus key even when the real
            // display name/status arrives later. A missing receipt is not
            // Offline; the role-only readout remains honest.
            let value = personas.get(&member).filter(|p| remaining(p.received, now).is_some())
                .map(|p| {
                    let status = p.visible_status();
                    if p.name.is_empty() {
                        format!("{value} · {status}")
                    } else {
                        // The measured row wraps at large text sizes. Keep
                        // the role and presence before the bounded alias so
                        // wrapping or ellipsis cannot mask either status.
                        format!("{value} · {status}\n{}", p.name)
                    }
                })
                .unwrap_or_else(|| value.to_owned());
            rows.push(info(label, value));
        }
        let label = t!("Shared library");
        match shared {
            None => rows.push(info(label, t!("Unavailable"))),
            Some(catalog) => catalog.append_rows(&mut rows, label, occupancy_state),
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
                titles.push(CatalogTitle { app_id: app.app_id, title, owners: owners.into_iter().collect() });
            }
        }
        Self { verified, incomplete, titles }
    }

    fn append_rows(&self, rows: &mut Vec<Row>, label: &str, occupancy_state: Option<(&State, &egui::Context)>) {
        let status = match (self.verified, self.incomplete) {
            (0, false) => t!("No shared games").to_owned(),
            (0, true) => t!("Could not verify games").to_owned(),
            (n, _) => format!("{}: {n}", t!("Verified")),
        };
        rows.push(info(label, status));
        let mut used_labels=BTreeSet::new();
        for title in &self.titles {
            let n = title.owners.len();
            let suffix = if n == 1 { t!("copy") } else { t!("copies") };
            let mut value = format!("{n} {suffix}");
            // Ratings, family size and persona activity never imply occupancy.
            // Keep the verified ownership count if the app report is absent,
            // invalid, expired, or does not fit the exact displayed set of copies.
            value.push_str(" · ");
            if let Some((state, ctx)) = occupancy_state
                && let Some((pool, until_stale)) = copy_occupancy_with_lifetime(state, title.app_id)
                && pool.matches_owners(&title.owners)
            {
                ctx.request_repaint_after(until_stale);
                let used = t!("{used} in use by other family members", used = pool.in_use_by_others());
                value.push_str(&used);
                value.push('\n');
                value.push_str(&t!("Copies not in use by other family members: {available} of {total}",
                    available = n.saturating_sub(pool.in_use_by_others()), total = n));
                // The viewer's copy can be proven occupied either by an exact
                // holder or by a full pool, without attributing a player in
                // the latter case. Spare copies never free the required one.
                let viewer_copy = viewer(state).filter(|me| title.owners.binary_search(me).is_ok());
                let conflict = if viewer_copy.is_some_and(|me| pool.copy_use(me) == CopyUse::InUse) {
                    Some(t!("Your copy is in use"))
                } else if viewer_copy.is_none() && n == 1 && pool.in_use_by_others() == 1 {
                    // A full sole borrowed pool has no spare copy. This is
                    // presentation only; the report does not permit launching.
                    Some(t!("Borrowed copy in use"))
                } else if viewer_copy.is_none() && n > 1 {
                    // Spare pool capacity is not a substitute for the saved
                    // borrowing choice. Only report a blocked preferred copy
                    // when this exact, fresh app row names its holder.
                    if pool.in_use_by_others() == n {
                        Some(t!("All family copies in use"))
                    } else if matches!(client::family::copy_source(state, title.app_id),
                        client::family::CopySource::Preferred(lender)
                            if pool.reported_holder(lender).is_some())
                    {
                        Some(t!("Preferred copy in use"))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(conflict) = conflict {
                    value.push('\n');
                    value.push_str(conflict);
                }
                // The total still describes occupied capacity. An anonymous
                // playing record cannot say which remaining copy is unused.
                let unknown = title.owners.iter()
                    .filter(|&&owner| pool.copy_use(owner) == CopyUse::Unknown)
                    .count();
                if unknown != 0 {
                    value.push_str(&format!("\n{}: {unknown}", t!("Copy use not verified")));
                }
            } else {
                value.push_str(t!("Copy use not verified"));
            }
            // Distinguish duplicate sanitized titles by bounded deterministic
            // display ordinal, never raw account IDs or a guessed title match.
            let mut label=if self.titles.iter().filter(|other|other.title==title.title).count()>1{
                let ordinal=self.titles.iter().filter(|other|other.title==title.title && other.app_id<=title.app_id).count();
                // The three-line label can elide a trailing ordinal. Keep it
                // first when sanitization already had to shorten the title.
                if title.title.ends_with('…') { format!("({ordinal}) {}", title.title) }
                else { format!("{} ({ordinal})",title.title) }
            }else{title.title.clone()};
            // Also disambiguate an actual title that itself contains the
            // ordinal spelling; deterministic AppID ordering, no raw IDs.
            while !used_labels.insert(label.clone()){label.push_str(" (2)");}
            rows.push(info(label, value));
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
    fn family_unavailable_reason_distinguishes_login_connection_and_scope() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let mut state = State::default();
            assert_eq!(family_unavailable_reason(&state), "Sign in to view your Steam Family.");
            state.apply(&login(7));
            state.apply(&Event::Link(Link::Offline));
            assert_eq!(family_unavailable_reason(&state), "Connect to Steam to manage your family.");
            state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
            assert_eq!(family_unavailable_reason(&state), "Reconnecting…");
            state.apply(&Event::Link(Link::Online));
            assert_eq!(family_unavailable_reason(&state), "Not verified for this session");
            state.account = "demo".into();
            assert_eq!(family_unavailable_reason(&state), "Unavailable in Demo mode");
        });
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
        assert!(rows.contains(&("Fixture Game".into(), "2 copies · Copy use not verified".into())));
        assert!(!rows.iter().any(|(l, v)| l.contains('#') || v.contains('#')
            || l.contains("Foreign") || l.contains("Excluded") || l.contains("Duplicate")));
    }

    #[test]
    fn w37_shared_titles_only_show_live_occupancy_for_the_receipt_connection_and_owners() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let read = |page: &mut FamilyReadout, state: &State| english(|| page.rows(&ctx, state, now));
        let receipt = || Event::Family { steam_id: 7, result: Ok(fixture("Shared fixture", 7)) };
        let inventory = || Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) };
        let report = |family_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id, apps: vec![model::FamilyRunningApp { app_id: 71, playing_members }],
        };
        let playing = vec![model::FamilyPlayingMember { member: 9, owner: 9 }];
        let none = ("Shared fixture".into(), "2 copies · Copy use not verified".into());
        let occupied = ("Shared fixture".into(), "2 copies · 1 in use by other family members\nCopies not in use by other family members: 1 of 2".into());

        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, inventory(), None, now);
        apply(&mut page, &mut state, receipt(), Some(now), now);
        apply(&mut page, &mut state, report(99, playing.clone()), None, now);
        assert!(read(&mut page, &state).contains(&none));
        apply(&mut page, &mut state, report(41, playing.clone()), None, now);
        assert!(read(&mut page, &state).contains(&occupied));
        apply(&mut page, &mut state, report(41, vec![model::FamilyPlayingMember { member: 9, owner: 0 }]), None, now);
        let ambiguous = ("Shared fixture".into(),
            "2 copies · 1 in use by other family members\nCopies not in use by other family members: 1 of 2\nCopy use not verified: 2".into());
        assert!(read(&mut page, &state).contains(&ambiguous));
        apply(&mut page, &mut state, report(41, vec![]), None, now);
        assert!(read(&mut page, &state).contains(&(
            "Shared fixture".into(), "2 copies · 0 in use by other family members\nCopies not in use by other family members: 2 of 2".into())));
        assert!(!read(&mut page, &state).contains(&ambiguous));

        // The replacement connection has its own valid report, but may not
        // reuse the previous stamped settings receipt for live display.
        apply(&mut page, &mut state, inventory(), None, now);
        apply(&mut page, &mut state, report(41, playing.clone()), None, now);
        assert!(!read(&mut page, &state).iter().any(|(label,_)|label=="Shared fixture"));
        apply(&mut page, &mut state, receipt(), Some(now), now);
        apply(&mut page, &mut state, report(41, playing.clone()), None, now);
        assert!(read(&mut page, &state).contains(&occupied));
        apply(&mut page, &mut state, report(41, vec![playing[0], playing[0]]), None, now);
        assert!(read(&mut page, &state).contains(&none));

        // A stale title receipt with the same roster cannot project a new
        // owner's report onto the old set of copies.
        let mut changed = fixture("Shared fixture", 7);
        changed.family.as_mut().unwrap().shared[0].owners = vec![9];
        state.apply(&Event::Family { steam_id: 7, result: Ok(changed) });
        state.apply(&report(41, playing));
        assert!(!read(&mut page, &state).iter().any(|(label,_)|label=="Shared fixture"));
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, now);
        assert!(!read(&mut page, &state).iter().any(|(label, _)| label == "Shared fixture"));
    }


    #[test]
    fn m55k_sole_borrowed_occupancy_has_exact_read_only_status() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let mut status = fixture("Only borrowed fixture", 7);
        let group = status.family.as_mut().unwrap();
        group.shared[0].owners = vec![9];
        group.shared.push(SharedApp {
            app_id: 72, owners: vec![7], name: "Only personal fixture".into(), excluded: false,
        });
        let report = |app_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp { app_id, playing_members }],
        };
        let read = |page: &mut FamilyReadout, state: &State, when| {
            english(|| page.rows(&ctx, state, when))
        };
        let title = |rows: &[(String, String)], name| {
            rows.iter().find(|(label, _)| label == name).map(|(_, value)| value.to_owned()).unwrap()
        };
        for event in [login(7), Event::Link(Link::Online),
            Event::LaunchEpoch { owner: 7, epoch: 19 },
            Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
            apply(&mut page, &mut state, event, None, now);
        }
        let mut requested = None;
        assert!(page.submit_refresh(&state, now, true, |request| { requested = Some(request); true }));
        assert_eq!(read(&mut page, &state, now), vec![("Family data".into(), "Loading".into())]);
        let fresh = advance(now, Duration::from_secs(1));
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) }, Some(fresh), fresh);
        assert_eq!(read(&mut page, &state, fresh), vec![("Family data".into(), "Loading".into())]);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: requested.unwrap(), result: Ok(status),
        }, Some(fresh), fresh);

        let borrowed = "Only borrowed fixture";
        let personal = "Only personal fixture";
        let unreported = read(&mut page, &state, fresh);
        assert!(unreported.iter().any(|(label, value)| label == "You" && value == "Adult"));
        assert!(title(&unreported, borrowed).contains("Copy use not verified"));
        assert!(!title(&unreported, borrowed).contains("Borrowed copy in use"));

        // An occupied personal title must not name a same-view borrow as occupied.
        apply(&mut page, &mut state, report(72, vec![
            model::FamilyPlayingMember { member: 9, owner: 7 },
        ]), None, fresh);
        let unrelated = read(&mut page, &state, fresh);
        assert!(title(&unrelated, personal).contains("Your copy is in use"));
        assert_eq!(title(&unrelated, borrowed), title(&unreported, borrowed));

        // A complete one-copy pool proves occupation without a named holder.
        apply(&mut page, &mut state, report(71, vec![
            model::FamilyPlayingMember { member: 9, owner: 0 },
        ]), None, fresh);
        let occupied = title(&read(&mut page, &state, fresh), borrowed);
        assert!(occupied.contains("0 of 1") && occupied.contains("Borrowed copy in use"));
        assert!(!occupied.contains("Your copy is in use") && !occupied.contains("Preferred copy in use"));

        // The same measured painter used by the Settings family row must
        // preserve the full status at compact and enlarged layouts.
        for (width, scale) in [(265.0, 1.0), (265.0, 1.5), (450.0, 1.42), (450.0, 1.5)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850.0, 1600.0));
            let mut row = egui::Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                row = super::super::gap1a::Reference { unit: scale }.family_readout(
                    ui.painter(), egui::pos2(10.0, 20.0), width, borrowed, &occupied, false, false,
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == occupied => Some(text),
                _ => None,
            }).expect("sole borrowed readout keeps the full measured status");
            assert!(!text.galley.elided);
            assert!(text.pos.x + text.galley.size().x <= row.right() + 0.01);
            assert!(text.pos.y + text.galley.size().y <= row.bottom() + 0.01);
        }

        apply(&mut page, &mut state, report(71, vec![]), None, fresh);
        let idle = title(&read(&mut page, &state, fresh), borrowed);
        assert!(idle.contains("1 of 1") && !idle.contains("Borrowed copy in use"));
        assert!(!idle.contains("Copy use not verified"));

        apply(&mut page, &mut state, report(71, vec![
            model::FamilyPlayingMember { member: 9, owner: 9 },
        ]), None, fresh);
        assert!(title(&read(&mut page, &state, fresh), borrowed).contains("Borrowed copy in use"));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(FamilyStatus::default()),
        }, Some(fresh), fresh);
        assert!(read(&mut page, &state, fresh).iter().all(|(label, _)| label != borrowed && label != "You"));

        // A fresh Settings read can verify no membership; old occupancy cannot replace it.
        let next = advance(now, Duration::from_secs(6));
        let mut requested = None;
        assert!(page.submit_refresh(&state, next, true, |request| { requested = Some(request); true }));
        apply(&mut page, &mut state, report(71, vec![
            model::FamilyPlayingMember { member: 9, owner: 9 },
        ]), None, next);
        assert_eq!(read(&mut page, &state, next), vec![("Family data".into(), "Loading".into())]);
        let next_result = advance(next, Duration::from_secs(1));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: requested.unwrap(), result: Ok(FamilyStatus::default()),
        }, Some(next_result), next_result);
        let departed = read(&mut page, &state, next_result);
        assert!(departed.iter().any(|(label, value)| label == "Steam Family" && value == "Not a member"));
        assert!(departed.iter().all(|(label, value)| label != borrowed && !value.contains("in use")));
    }

    #[test]
    fn w52_m28k_family_settings_distinguishes_borrowing_conflict_from_spare_capacity() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let mut status = fixture("Shared fixture", 7);
        let group = status.family.as_mut().unwrap();
        group.members.extend([8, 10, 11].map(|steam_id| FamilyMember {
            steam_id, role: FamilyRole::Adult, ..Default::default()
        }));
        group.shared[0].owners = vec![9, 8];
        group.preferred = vec![(71, 8)];
        let roster = |status| Event::Family { steam_id: 7, result: Ok(status) };
        let report = |playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp { app_id: 71, playing_members }],
        };
        let a = model::FamilyPlayingMember { member: 10, owner: 8 };
        let b = model::FamilyPlayingMember { member: 11, owner: 9 };
        let read = |page: &mut FamilyReadout, state: &State| english(|| page.rows(&ctx, state, now))
            .into_iter().find_map(|(label, value)| (label == "Shared fixture").then_some(value));
        for event in [login(7), Event::Link(Link::Online),
            Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
            apply(&mut page, &mut state, event, None, now);
        }
        apply(&mut page, &mut state, roster(status.clone()), Some(now), now);
        apply(&mut page, &mut state, report(vec![a]), None, now);
        let one_left = read(&mut page, &state).unwrap();
        assert!(one_left.contains("1 of 2") && one_left.contains("Preferred copy in use"));

        apply(&mut page, &mut state, report(vec![a, b]), None, now);
        let full = read(&mut page, &state).unwrap();
        assert!(full.contains("0 of 2") && full.contains("All family copies in use"));
        assert!(!full.contains("Preferred copy in use"));

        apply(&mut page, &mut state,
            report(vec![a, model::FamilyPlayingMember { owner: 8, ..b }]), None, now);
        let unknown = "2 copies · Copy use not verified";
        assert_eq!(read(&mut page, &state).as_deref(), Some(unknown));
        apply(&mut page, &mut state,
            report(vec![model::FamilyPlayingMember { owner: 0, ..a }]), None, now);
        let anonymous = read(&mut page, &state).unwrap();
        assert!(anonymous.contains("1 of 2") && anonymous.contains("Copy use not verified"));
        assert!(!anonymous.contains("Preferred copy in use"));

        status.family.as_mut().unwrap().members.retain(|m| m.steam_id != 11);
        apply(&mut page, &mut state, roster(status), Some(now), now);
        apply(&mut page, &mut state, report(vec![a, b]), None, now);
        assert_eq!(read(&mut page, &state).as_deref(), Some(unknown));
        apply(&mut page, &mut state, report(vec![a]), None, now);
        assert_eq!(read(&mut page, &state).as_deref(), Some(one_left.as_str()));
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, now);
        assert!(read(&mut page, &state).is_none());
    }

    #[test]
    fn family_settings_distinguishes_busy_personal_copy_from_spare_capacity() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, now);
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(fixture("Shared fixture", 7)) }, Some(now), now);
        let report = |app_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp { app_id, playing_members }],
        };
        let personal = model::FamilyPlayingMember { member: 9, owner: 7 };
        apply(&mut page, &mut state, report(71, vec![personal]), None, now);
        let read = |page: &mut FamilyReadout, state: &State| {
            english(|| page.rows(&ctx, state, now)).into_iter()
                .find_map(|(label, value)| (label == "Shared fixture").then_some(value)).unwrap()
        };
        let busy = read(&mut page, &state);
        assert!(busy.contains("1 of 2") && busy.contains("Your copy is in use"));
        apply(&mut page, &mut state, report(72, vec![]), None, now);
        assert_eq!(read(&mut page, &state), busy);
        let mut full_fixture = fixture("Shared fixture", 7);
        full_fixture.family.as_mut().unwrap().members.push(FamilyMember {
            steam_id: 10, role: FamilyRole::Child, ..Default::default()
        });
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(full_fixture) }, Some(now), now);
        apply(&mut page, &mut state, report(71, vec![
            model::FamilyPlayingMember { owner: 0, ..personal },
            model::FamilyPlayingMember { member: 10, owner: 0 },
        ]), None, now);
        let full = read(&mut page, &state);
        assert!(full.contains("0 of 2") && full.contains("Your copy is in use"));
        apply(&mut page, &mut state, report(71, vec![
            model::FamilyPlayingMember { owner: 0, ..personal },
        ]), None, now);
        let ambiguous = read(&mut page, &state);
        assert!(ambiguous.contains("1 of 2") && ambiguous.contains("Copy use not verified"));
        assert!(!ambiguous.contains("Your copy is in use"));
        apply(&mut page, &mut state, report(71, vec![personal, personal]), None, now);
        let unknown = read(&mut page, &state);
        assert!(unknown.contains("Copy use not verified") && !unknown.contains("Your copy is in use"));
        apply(&mut page, &mut state, report(71, vec![model::FamilyPlayingMember { owner: 9, ..personal }]), None, now);
        assert!(!read(&mut page, &state).contains("Your copy is in use"));
        apply(&mut page, &mut state, report(71, vec![]), None, now);
        assert!(read(&mut page, &state).contains("2 of 2"));
    }

    #[test]
    fn w51_same_title_rows_keep_exact_app_occupancy_and_unknown_separate(){
        let ctx=egui::Context::default();
        let now=FamilyReceiptStamp::now();
        let mut state=State::default();
        let mut page=FamilyReadout::default();
        apply(&mut page,&mut state,login(7),None,now);
        apply(&mut page,&mut state,Event::Link(Link::Online),None,now);
        apply(&mut page,&mut state,Event::InventoryAccess{owner:7,key:std::sync::Arc::new(())},None,now);
        let mut status=fixture("Shared fixture",7);
        let group=status.family.as_mut().unwrap();
        group.shared.insert(0,SharedApp{app_id:72,name:"Shared fixture".into(),owners:vec![9],excluded:false});
        apply(&mut page,&mut state,Event::Family{steam_id:7,result:Ok(status)},Some(now),now);
        let rows=english(||page.rows(&ctx,&state,now));
        let first=("Shared fixture (1)".into(),"2 copies · Copy use not verified".into());
        let second=("Shared fixture (2)".into(),"1 copy · Copy use not verified".into());
        assert!(rows.contains(&first) && rows.contains(&second));
        apply(&mut page,&mut state,Event::FamilyRunningApps{steam_id:7,family_id:41,
            apps:vec![model::FamilyRunningApp{app_id:71,playing_members:vec![model::FamilyPlayingMember{member:9,owner:9}]}]},None,now);
        let rows=english(||page.rows(&ctx,&state,now));
        assert!(rows.contains(&("Shared fixture (1)".into(),"2 copies · 1 in use by other family members\nCopies not in use by other family members: 1 of 2".into())));
        assert!(rows.contains(&second) && !rows.contains(&first));
        assert!(!rows.iter().any(|(label,_)|label.contains('#')));
    }

    #[test]
    fn w51_family_epoch_retires_refresh_wait_and_uncredentialed_roster() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let epoch = |epoch| Event::LaunchEpoch { owner: 7, epoch };
        let roster = || Event::Family { steam_id: 7, result: Ok(fixture("Old title", 7)) };
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, epoch(1), None, now);
        assert!(page.begin_refresh(&state, now, false));
        apply(&mut page, &mut state, roster(), Some(now), now);
        apply(&mut page, &mut state, epoch(1), None, now);
        assert!(page.current(&state, now).is_some() && page.manual_wait(7, now).is_some());
        apply(&mut page, &mut state, epoch(2), None, now);
        state.apply(&roster()); // Identical cold cache without a stamped new receipt.
        assert!(page.manual_wait(7, now).is_none());
        assert!(!english(|| page.rows(&ctx, &state, now)).iter().any(|(l, _)| l == "Old title"));
        assert!(page.begin_refresh(&state, now, false));
        assert!(!page.begin_refresh(&state, now, false));
    }

    #[test]
    fn w51_family_long_shared_titles_keep_occupancy_distinct_and_revoke_on_denial() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, now);
        let prefix = "共".repeat(72);
        let mut status = fixture(&format!("{prefix}A"), 7);
        status.role = FamilyRole::Child;
        let group = status.family.as_mut().unwrap();
        group.members[0].role = FamilyRole::Child;
        group.members[1].role = FamilyRole::Adult;
        group.invites.push((42, FamilyRole::Adult));
        group.shared.push(SharedApp {
            app_id: 72, name: format!("\u{2066}{prefix}\u{2028}B"), owners: vec![9], excluded: false,
        });
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) }, Some(now), now);
        apply(&mut page, &mut state, Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp {
                app_id: 72, playing_members: vec![model::FamilyPlayingMember { member: 9, owner: 9 }],
            }],
        }, None, now);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&("Outgoing invitations".into(), "Unavailable".into())));
        assert!(rows.contains(&(format!("(1) {prefix}…"), "2 copies · Copy use not verified".into())));
        assert!(rows.contains(&(format!("(2) {prefix}…"), "1 copy · 1 in use by other family members\nCopies not in use by other family members: 0 of 1\nBorrowed copy in use".into())));
        status.family.as_mut().unwrap().shared_available = false;
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) }, Some(now), now);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&("Shared library".into(), "Unavailable".into())));
        assert!(!rows.iter().any(|(l, v)| l.contains(&prefix) || v.contains("in use")));
    }

    #[test]
    fn w45_family_readout_retires_the_unrestamped_same_member_rejoin() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let mut status = fixture("Shared fixture", 7);
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, now);
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) }, Some(now), now);
        assert!(page.current(&state, now).is_some());

        let other = status.family.as_mut().unwrap().members.iter_mut().find(|m| m.steam_id != 7).unwrap();
        other.joined += 10;
        let rejoin = Event::Family { steam_id: 7, result: Ok(status) };
        state.apply(&rejoin);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(!rows.iter().any(|(label, _)| label == "Shared fixture"));
        apply(&mut page, &mut state, rejoin, Some(now), now);
        assert!(page.current(&state, now).is_some());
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
        assert!(p.current(&state, now).is_some());
        apply(&mut p, &mut state, login(7), None, now);
        assert!(state.family.is_none(), "same-account relogin retires the previous State cache");
        assert!(p.current(&state, now).is_none());
        state.apply(&e());
        assert!(state.family.is_some(), "a new cache entry alone is not a stamped receipt");
        assert!(p.current(&state, now).is_none());
        apply(&mut p, &mut state, e(), Some(now), now);
        assert!(p.current(&state, now).is_some(), "only a fresh stamped current receipt restores authority");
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
    fn w52_family_refresh_hides_previous_activity_until_an_exact_current_snapshot() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let requested = advance(at, Duration::from_secs(10));
        let after = advance(requested, Duration::from_secs(1));
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let original = || Event::Family { steam_id: 7, result: Ok(fixture("Shared fixture", 7)) };
        let report = |playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp { app_id: 71, playing_members }],
        };
        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 7, key: std::sync::Arc::new(()),
        }, None, at);
        apply(&mut page, &mut state, original(), Some(at), at);
        apply(&mut page, &mut state, report(vec![model::FamilyPlayingMember { member: 9, owner: 9 }]), None, at);
        let occupied = ("Shared fixture".into(), "2 copies · 1 in use by other family members\nCopies not in use by other family members: 1 of 2".into());
        assert!(english(|| page.rows(&ctx, &state, at)).contains(&occupied));

        assert!(page.begin_refresh(&state, requested, true));
        let fallback = vec![("Family data".to_owned(), "Not verified for this session".to_owned())];
        assert_eq!(english(|| page.rows(&ctx, &state, requested)), fallback);
        assert!(copy_occupancy_with_lifetime(&state, 71).is_some(),
            "only settings presentation retires, not the client's current launch evidence");
        // An overlapping read was already queued when this refresh began.
        apply(&mut page, &mut state, original(), Some(at), requested);
        assert_eq!(english(|| page.rows(&ctx, &state, requested)), fallback);

        let mut changed = fixture("Shared fixture", 7);
        changed.family.as_mut().unwrap().shared[0].owners = vec![9];
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(changed) }, Some(after), after);
        assert!(english(|| page.rows(&ctx, &state, after))
            .contains(&("Shared fixture".into(), "1 copy · Copy use not verified".into())));
        apply(&mut page, &mut state, report(vec![]), None, after);
        assert!(english(|| page.rows(&ctx, &state, after))
            .contains(&("Shared fixture".into(), "1 copy · 0 in use by other family members\nCopies not in use by other family members: 1 of 1".into())));
    }

    #[test]
    fn w52_family_manual_retry_shows_loading_before_only_current_ordered_readout() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let failed = advance(at, Duration::from_secs(1));
        let requested = advance(at, MANUAL_RETRY);
        let during = advance(requested, Duration::from_secs(1));
        let done = advance(during, Duration::from_secs(1));
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let read = |page: &mut FamilyReadout, state: &State, now| {
            english(|| page.rows(&ctx, state, now))
        };
        let single = |value: &str| vec![("Family data".to_owned(), value.to_owned())];
        let outcome = || Event::Family { steam_id: 7, result: Err("fixture failure".into()) };
        let roster = |steam_id, title| Event::Family { steam_id, result: Ok(fixture(title, steam_id)) };

        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        assert!(page.begin_refresh(&state, at, false));
        apply(&mut page, &mut state, roster(7, "Old fixture"), Some(at), at);
        assert!(read(&mut page, &state, at).iter().any(|(label, _)| label == "Old fixture"));
        apply(&mut page, &mut state, outcome(), Some(failed), failed);
        assert!(!page.begin_refresh(&state, failed, true));
        assert_eq!(read(&mut page, &state, failed), single("Could not verify your Steam Family."));

        assert!(page.begin_refresh(&state, requested, true));
        assert_eq!(read(&mut page, &state, requested), single("Loading"));
        for (event, stamp) in [
            (outcome(), Some(failed)),
            (roster(7, "Old fixture"), Some(at)),
            (roster(7, "Tied timestamp"), Some(requested)),
            (roster(7, "Unstamped fixture"), None),
            (roster(8, "Other owner"), Some(during)),
        ] {
            apply(&mut page, &mut state, event, stamp, during);
            assert_eq!(read(&mut page, &state, during), single("Loading"));
            assert!(page.receipt.is_none());
        }
        apply(&mut page, &mut state, roster(7, "Current fixture"), Some(done), done);
        let rows = read(&mut page, &state, done);
        assert!(rows.iter().any(|(label, _)| label == "Current fixture"));
        assert!(rows.iter().all(|(label, _)| label != "Old fixture" && label != "Unstamped fixture"));
        assert!(page.retry.is_none());
    }

    #[test]
    fn w52_family_old_roster_cannot_reappear_after_viewer_leaves_or_deletes() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let left = advance(at, Duration::from_secs(1));
        let late = advance(left, Duration::from_secs(1));
        for (action, connected) in [
            (model::FamilyActionDone::Left, false),
            (model::FamilyActionDone::Deleted, true),
        ] {
            let mut state = State::default();
            let mut page = FamilyReadout::default();
            let original = || Event::Family { steam_id: 7, result: Ok(fixture("Original", 7)) };
            apply(&mut page, &mut state, login(7), None, at);
            apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
            if connected {
                apply(&mut page, &mut state, Event::InventoryAccess {
                    owner: 7, key: std::sync::Arc::new(()),
                }, None, at);
            }
            apply(&mut page, &mut state, original(), Some(at), at);
            assert!(english(|| page.rows(&ctx, &state, at)).iter().any(|(l, _)| l == "Original"));
            apply(&mut page, &mut state, Event::FamilyAction(Ok(action)), None, left);
            // This pre-mutation request finishes later, so even its enqueue
            // stamp is fresh. The client already revoked the family scope.
            apply(&mut page, &mut state, original(), Some(late), late);
            assert_eq!(client::family::copy_source(&state, 71), client::family::CopySource::NoFamily);
            assert_eq!(english(|| page.rows(&ctx, &state, late)),
                vec![("Family data".to_owned(), "Not verified for this session".to_owned())]);
            apply(&mut page, &mut state, Event::Family {
                steam_id: 7, result: Ok(FamilyStatus::default()),
            }, Some(late), late);
            assert!(english(|| page.rows(&ctx, &state, late))
                .contains(&("Steam Family".into(), "Not a member".into())));
        }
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
    fn w52_family_manual_retry_retires_on_offline_or_epoch_change() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let later = advance(at, Duration::from_secs(1));
        for (event, status) in [
            (Event::Link(Link::Offline), "Connect to Steam to manage your family."),
            (Event::LaunchEpoch { owner: 7, epoch: 2 }, "Not verified for this session"),
        ] {
            let mut state = State::default();
            let mut page = FamilyReadout::default();
            apply(&mut page, &mut state, login(7), None, at);
            apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
            apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 1 }, None, at);
            apply(&mut page, &mut state, Event::Family {
                steam_id: 7, result: Err("fixture failure".into()),
            }, Some(at), at);
            assert!(page.begin_refresh(&state, at, true));
            assert_eq!(english(|| page.rows(&ctx, &state, at)),
                vec![("Family data".to_owned(), "Loading".to_owned())]);

            // The page validates owner/link/epoch even before it observes
            // the corresponding ordered transition notification.
            state.apply(&event);
            assert_eq!(english(|| page.rows(&ctx, &state, later)),
                vec![("Family data".to_owned(), status.to_owned())]);
            assert!(page.retry.is_none() && page.receipt.is_none());
            page.observe(&state, &event, None, later);
            assert!(page.manual_wait(7, later).is_none());
        }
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
    fn member_names_and_presence_need_current_roster_and_fresh_persona_event() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        let persona = |steam_id, name: &str, status| model::Persona {
            steam_id, name: name.into(), state: status, ..Default::default()
        };
        state.apply(&Event::Personas(vec![persona(9, "Stale name", PersonaState::Online)]));
        apply(&mut page, &mut state, Event::Family { steam_id: 7,
            result: Ok(fixture("Original", 7)) }, Some(now), now);
        assert!(english(|| page.rows(&ctx, &state, now)).iter().any(|(l, v)| l == "Member 2" && v == "Child"));
        apply(&mut page, &mut state, Event::Personas(vec![
            persona(9, "Fixture \u{202e}name", PersonaState::Away),
            persona(55, "Unrelated", PersonaState::Online),
            persona(7, "", PersonaState::Invisible),
        ]), None, now);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&("Member 2".into(), "Child · Away\nFixture name".into())));
        assert!(rows.contains(&("You".into(), "Adult · Offline".into())));
        assert!(!rows.iter().any(|(_, value)| value.contains("Stale") || value.contains("Unrelated") || value.contains("Invisible")));
        assert!(crate::builtin::with_language(i18n::Lang::English,
            || is_role_row("Member 2", "Child · Away\nFixture name")));
        assert!(!crate::builtin::with_language(i18n::Lang::English,
            || is_role_row("Shared library", "Adult · Fixture name · Away")));
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Family { steam_id: 7,
            result: Ok(fixture("Original", 7)) }, Some(now), now);
        assert!(english(|| page.rows(&ctx, &state, now)).iter().any(|(l, v)| l == "Member 2" && v == "Child"));
    }

    #[test]
    fn family_settings_same_roster_permutation_keeps_member_focus() {
        const CHILD: &str = "AURORA_FAMILY_ORDER_FIXTURE";
        const DONE: &str = "family-order-fixture-done";
        // Use the existing isolated Demo boot for the real settings painter.
        // All account events below are synthetic reducer input, never sent to the client.
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            return;
        }

        use super::super::{BigPicture, Frame, SettingsRowPass, FAMILY_READOUT, dropdowns, gap1a};
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap()
            .expect("private fixture profile");
        ::store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1440.0, 1080.0));
        let area = egui::Rect::from_min_max(egui::pos2(380.0, 45.0), egui::pos2(1420.0, 1000.0));
        let persona = |steam_id, name: &str, state| model::Persona {
            steam_id, name: name.into(), state, ..Default::default()
        };

        // Same join timestamp exercises the stable private tie-breaker, while
        // the viewer's ID is larger than both to detect a sort that loses self-first.
        let mut roster = fixture("Fixture game", 70);
        let members = &mut roster.family.as_mut().unwrap().members;
        members[1].joined = 10;
        members.push(FamilyMember { steam_id: 12, role: FamilyRole::Adult, joined: 10,
            ..Default::default() });
        let mut reordered = roster.clone();
        reordered.family.as_mut().unwrap().members.swap(1, 2);

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    let mut bp = BigPicture { active: true, ..Default::default() };
                    bp.skin.set_skin(super::super::ActiveSkin::SteamGameMode);
                    bp.open_settings_at(FAMILY_READOUT, 1.0);
                    let mut state = State::default();
                    let mut page = FamilyReadout::default();
                    let at = FamilyReceiptStamp::now();
                    apply(&mut page, &mut state, login(70), None, at);
                    apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
                    apply(&mut page, &mut state, Event::LaunchEpoch { owner: 70, epoch: 9 }, None, at);
                    apply(&mut page, &mut state, Event::InventoryAccess { owner: 70,
                        key: std::sync::Arc::new(()) }, None, at);

                    let label = |n| format!("{} {n}", t!("Member"));
                    let value = |role, presence, name| format!("{role} · {presence}\n{name}");
                    let card_a = |presence| value(t!("Child"), presence, "Fixture A");
                    let card_b = value(t!("Adult"), t!("Offline"), "Fixture B");

                    let mut frame_time = 1.0;
                    let mut render = |bp: &mut BigPicture, page: &mut FamilyReadout, rows: Vec<Row>,
                        focused, retires, expected_a: &str| {
                        let index = |n| {
                            rows.iter().enumerate().find_map(|(i, row)| match row {
                                Row::Info { label: l, value: v } if l.as_str() == label(n) => {
                                    assert_eq!(v, if n == 2 { expected_a } else { &card_b });
                                    Some(i)
                                }
                                _ => None,
                            }).expect("readonly member row")
                        };
                        index(2);
                        index(3);
                        assert!(rows.iter().any(|row| matches!(row,
                            Row::Info { label, value } if label == t!("You") && value == t!("Adult"))));
                        let a_label = label(2);
                        let b_label = label(3);
                        let a_key = page.member_focus_key(&a_label, expected_a).unwrap();
                        let b_key = page.member_focus_key(&b_label, &card_b).unwrap();
                        if focused { bp.focus.current = Some(a_key); }
                        let expected_focus = if retires { super::super::nav_id(FAMILY_READOUT) } else { a_key };
                        frame_time += 1.0 / 60.0;
                        let mut result = None;
                        std::mem::swap(&mut bp.settings.family_readout, page);
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                            time: Some(frame_time), focused: true, ..Default::default() }, |ui| {
                            let gutter = area.left() + 12.0;
                            let rows_top = area.top() + 8.0;
                            let mut actions = Vec::new();
                            let mut f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                                s: scale, view: area, pad: 20.0, now: frame_time, x:false,y:false,lt:false,rt:false,
                                lb:false,rb:false,start:false,stick_scroll:0.0 };
                            bp.scroller("rows").pos = 850.0 * scale;
                            bp.scroller("rows").target = 850.0 * scale;
                            bp.focus.begin(ui, None, true); // readonly entries must not produce an action
                            let reference = gap1a::Reference { unit: scale };
                            let pass = SettingsRowPass { area, rows_top, x:gutter, width:area.width()-24.0,
                                reduced_motion:true, header_scrolls:false, steam_skin:true, steam_launcher:true,
                                launcher_page_scale:None, reference:None, gap_style:Some(reference), gap_group:None,
                                gap2:false, gap2_system:false, gap7_screen:false, gap8_downloads:false,
                                download_unit:None, gap1b_cards:false, gap19_security:false, controller_inventory:false,
                                visible_controller_cards:0, gap18_inventory:false, gap18_advanced:false,
                                security_grouped:false, security_more_open:false, security_more_id:egui::Id::NULL,
                                skin_overlay:false, dir:None };
                            let body = dropdowns::W21BodyInput { native:true, active:true, scrolling:false,
                                direction:None, clip:area.intersect(ui.clip_rect()), reveal:std::cell::Cell::new(None) };
                            let pass_rows = rows.iter().filter_map(|row| match row {
                                Row::Info { label, value } => Some(Row::Info { label: label.clone(), value: value.clone() }),
                                _ => None,
                            }).collect();
                            let painted = pass.render(bp, ui, &mut f, pass_rows, &body);
                            let read_only = painted.picked.is_none() && painted.picked_step.is_none() && f.actions.is_empty();
                            let reveal = painted.reveal.map(|(id, _, _)| id);
                            let focus = bp.focus.current;
                            bp.focus.end(&[expected_focus], expected_focus);
                            result = Some((painted.rendered_rows, reveal, focus, read_only,
                                rows_top - 850.0 * scale));
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        std::mem::swap(&mut bp.settings.family_readout, page);
                        let (painted, reveal, focus, read_only, origin) = result.expect("rendered settings rows");
                        assert!(read_only);
                        assert_eq!(focus, Some(expected_focus));
                        assert_eq!(reveal, (!retires).then_some(a_key));
                        for (key, expected) in [(a_key, expected_a), (b_key, card_b.as_str())] {
                            let (_, top, bottom) = painted.iter().find(|(id, _, _)| *id == key).unwrap();
                            assert!(out.shapes.iter().any(|clipped| matches!(&clipped.shape,
                                egui::Shape::Text(text) if text.galley.text() == expected
                                    && text.pos.y >= origin + top
                                    && text.pos.y + text.galley.size().y <= origin + bottom
                                    && text.pos.y >= clipped.clip_rect.top()
                                    && text.pos.y + text.galley.size().y <= clipped.clip_rect.bottom())));
                        }
                        a_key
                    };
                    let read = |page: &mut FamilyReadout, state: &mut State, status: FamilyStatus, requested| {
                        let mut request = None;
                        assert!(page.submit_refresh(state, requested, true, |r| { request = Some(r); true }));
                        let received = advance(requested, Duration::from_secs(1));
                        // As in the real actor, the passive event owns the reducer's roster;
                        // only the matching Settings receipt can publish this page's snapshot.
                        apply(page, state, Event::Family { steam_id: 70, result: Ok(status.clone()) },
                            Some(received), received);
                        apply(page, state, Event::SettingsFamilyReadback {
                            request: request.unwrap(), result: Ok(status),
                        }, Some(received), received);
                        received
                    };
                    let first = read(&mut page, &mut state, roster.clone(), at);
                    apply(&mut page, &mut state, Event::Personas(vec![
                        persona(9, "Fixture A", PersonaState::Away),
                        persona(12, "Fixture B", PersonaState::Offline),
                    ]), None, first);
                    let rows = page.rows(&ctx, &state, first);
                    let key = render(&mut bp, &mut page, rows, true, false, &card_a(t!("Away")));

                    let second = read(&mut page, &mut state, reordered.clone(), advance(first, MANUAL_RETRY));
                    let unbound = page.rows(&ctx, &state, second);
                    assert!(unbound.iter().any(|row| matches!(row,
                        Row::Info { label: l, value } if *l == label(2) && value == t!("Child"))));
                    assert!(!unbound.iter().any(|row| matches!(row,
                        Row::Info { value, .. } if value.contains("Fixture A") || value.contains("Fixture B"))));
                    apply(&mut page, &mut state, Event::Personas(vec![
                        persona(12, "Fixture B", PersonaState::Offline),
                        persona(9, "Fixture A", PersonaState::Online),
                    ]), None, second);
                    let rows = page.rows(&ctx, &state, second);
                    assert_eq!(render(&mut bp, &mut page, rows, false, false, &card_a(t!("Online"))), key);

                    // Same group and connection are insufficient when membership changes.
                    let mut check_at = second;
                    for replace in [true, false] {
                        let mut changed = reordered.clone();
                        let member = changed.family.as_mut().unwrap().members.iter_mut()
                            .find(|m| m.steam_id == 9).unwrap();
                        if replace { member.steam_id = 10; } else { member.joined += 1; }
                        if replace { changed.family.as_mut().unwrap().shared[0].owners[1] = 10; }
                        let event = Event::Family { steam_id: 70, result: Ok(changed) };
                        state.apply(&event);
                        assert!(page.current(&state, check_at).is_none());
                        assert!(!page.rows(&ctx, &state, check_at).iter().any(|row| matches!(row,
                            Row::Info { label, value } if label.starts_with(t!("Member")) || value.contains("Fixture A"))));
                        if replace {
                            check_at = read(&mut page, &mut state, reordered.clone(), advance(second, MANUAL_RETRY));
                            assert!(page.current(&state, check_at).is_some());
                        }
                    }

                    // The renderer sees a replacement at the same ordinal with
                    // identical visible role/alias, but never painted a gap.
                    let mut replacement = reordered.clone();
                    let family = replacement.family.as_mut().unwrap();
                    family.members.iter_mut().find(|m| m.steam_id == 9).unwrap().steam_id = 10;
                    family.shared[0].owners[1] = 10;
                    let after = read(&mut page, &mut state, replacement, advance(check_at, MANUAL_RETRY));
                    apply(&mut page, &mut state, Event::Personas(vec![
                        persona(10, "Fixture A", PersonaState::Online),
                        persona(12, "Fixture B", PersonaState::Offline),
                    ]), None, after);
                    let rows = page.rows(&ctx, &state, after);
                    assert_eq!(bp.focus.current, Some(key));
                    assert_ne!(render(&mut bp, &mut page, rows, false, true, &card_a(t!("Online"))), key);
                }
            });
        }
        println!("{DONE}");
    }

    #[test]
    fn same_group_membership_or_role_revocation_retires_the_receipt() {
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        for changed in [
            {
                let mut s = fixture("Original", 7);
                s.family.as_mut().unwrap().members[1].steam_id = 10;
                s
            },
            {
                let mut s = fixture("Original", 7);
                s.role = FamilyRole::Child;
                s.family.as_mut().unwrap().members[0].role = FamilyRole::Child;
                s
            },
            {
                let mut s = fixture("Original", 7);
                s.family.as_mut().unwrap().members[1].role = FamilyRole::Unknown;
                s
            },
        ] {
            apply(&mut page, &mut state, Event::Family { steam_id: 7,
                result: Ok(fixture("Original", 7)) }, Some(now), now);
            assert!(page.current(&state, now).is_some());
            // Even without an ordered receipt for the replacement, the old
            // member card and role cannot survive the live roster change.
            state.apply(&Event::Family { steam_id: 7, result: Ok(changed) });
            assert!(page.current(&state, now).is_none());
        }
        apply(&mut page, &mut state, Event::Family { steam_id: 7,
            result: Ok(fixture("Original", 7)) }, Some(now), now);
        page.revoke();
        assert!(page.current(&state, now).is_none());
    }

    #[test]
    fn w52_repeat_online_keeps_family_readout_but_reconnect_and_owner_change_do_not() {
        let now = FamilyReceiptStamp::now();
        let ctx = egui::Context::default();
        let mut state = State::default();
        let mut p = FamilyReadout::default();
        apply(&mut p, &mut state, login(7), None, now);
        apply(&mut p, &mut state, Event::LaunchEpoch { owner: 7, epoch: 2 }, None, now);
        apply(&mut p, &mut state, Event::Link(Link::Online), None, now);
        assert!(p.begin_refresh(&state, now, false));
        apply(&mut p, &mut state, Event::Family { steam_id: 7,
            result: Ok(fixture("Fixture before disconnect", 7)) }, Some(now), now);
        let has_title = |p: &mut FamilyReadout, state: &State|
            english(|| p.rows(&ctx, state, now)).iter().any(|(k, _)| k == "Fixture before disconnect");
        assert!(has_title(&mut p, &state));
        apply(&mut p, &mut state, Event::Link(Link::Online), None, now);
        assert!(has_title(&mut p, &state) && !p.begin_refresh(&state, now, false));
        assert!(p.manual_wait(7, now).is_some());

        apply(&mut p, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }), None, now);
        assert!(!has_title(&mut p, &state) && p.manual_wait(7, now).is_none());
        apply(&mut p, &mut state, Event::Link(Link::Online), None, now);
        assert!(!has_title(&mut p, &state) && p.begin_refresh(&state, now, false));
        apply(&mut p, &mut state, login(8), None, now);
        assert!(!has_title(&mut p, &state) && p.manual_wait(7, now).is_none());
    }

    #[test]
    fn w52_family_network_detail_reentry_rotates_throttle_and_only_admits_stamped_failure() {
        let ctx = egui::Context::default();
        let start = FamilyReceiptStamp::now();
        let requested = advance(start, Duration::from_secs(2));
        let got = advance(requested, Duration::from_secs(1));
        let retry = advance(requested, MAX_AGE);
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let read = |page: &mut FamilyReadout, state: &State, now| english(|| page.rows(&ctx, state, now));
        let single = |value: &str| vec![("Family data".to_owned(), value.to_owned())];
        let fail = || Event::Family { steam_id: 7, result: Err("Synthetic old error".into()) };

        apply(&mut page, &mut state, login(7), None, start);
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 8 }, None, start);
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, start);
        assert!(!page.begin_refresh(&state, start, false));
        assert_eq!(read(&mut page, &state, start), single("Connect to Steam to manage your family."));
        apply(&mut page, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }), None, start);
        assert_eq!(read(&mut page, &state, start), single("Reconnecting…"));
        apply(&mut page, &mut state, Event::Link(Link::Online), None, requested);
        assert!(page.begin_refresh(&state, requested, false));
        // An unstamped or already queued error did reach the base state, but
        // is not proof of the visible page's current read.
        for stamp in [None, Some(start)] {
            apply(&mut page, &mut state, fail(), stamp, got);
            assert!(state.family.as_ref().is_some_and(Result::is_err));
            assert_eq!(read(&mut page, &state, got), single("Not verified for this session"));
            assert!(!page.begin_refresh(&state, got, false));
        }
        apply(&mut page, &mut state, fail(), Some(got), got);
        assert_eq!(read(&mut page, &state, got), single("Could not verify your Steam Family."));
        assert!(page.begin_refresh(&state, retry, false));
        assert_eq!(read(&mut page, &state, retry), single("Not verified for this session"));

        // The first real credential and then a replacement within the same
        // owner/epoch must each retire the previous presentation/throttle.
        let first = Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) };
        let new = advance(retry, Duration::from_millis(1));
        apply(&mut page, &mut state, first, None, new);
        assert!(page.begin_refresh(&state, new, false));
        assert!(!page.begin_refresh(&state, new, false));
        let next = advance(new, Duration::from_millis(1));
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 7, key: std::sync::Arc::new(()),
        }, None, next);
        assert!(page.begin_refresh(&state, next, false));
        assert_eq!(read(&mut page, &state, next), single("Not verified for this session"));
        apply(&mut page, &mut state, fail(), Some(got), next);
        assert_eq!(read(&mut page, &state, next), single("Not verified for this session"));
        let fresh = advance(next, Duration::from_secs(1));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(FamilyStatus::default()),
        }, Some(fresh), fresh);
        assert!(read(&mut page, &state, fresh).contains(&("Steam Family".into(), "Not a member".into())));
        assert!(!page.begin_refresh(&state, fresh, false));
    }

    #[test]
    fn w52_expired_family_readout_explains_refresh_without_retaining_old_data() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let expired = advance(at, MAX_AGE);
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let read = |page: &mut FamilyReadout, state: &State, now| {
            english(|| page.rows(&ctx, state, now))
        };
        let single = |value: &str| vec![("Family data".to_owned(), value.to_owned())];

        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        assert_eq!(read(&mut page, &state, at), single("Not verified for this session"));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(fixture("Fixture title", 7)),
        }, Some(at), at);
        assert!(read(&mut page, &state, at).iter().any(|(label, _)| label == "Fixture title"));

        // Production checks automatic refresh before building the rows.
        assert!(page.begin_refresh(&state, expired, false));
        assert!(page.receipt.is_none());
        assert_eq!(read(&mut page, &state, expired),
            single("Family data expired. Refresh Steam Family to check again."));

        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Err("fixture failure".into()),
        }, Some(expired), expired);
        assert_eq!(read(&mut page, &state, expired), single("Could not verify your Steam Family."));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(FamilyStatus::default()),
        }, Some(expired), expired);
        assert!(read(&mut page, &state, expired)
            .contains(&("Steam Family".into(), "Not a member".into())));

        let later = advance(expired, MAX_AGE);
        assert!(page.begin_refresh(&state, later, false));
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, later);
        assert_eq!(read(&mut page, &state, later), single("Connect to Steam to manage your family."));
        apply(&mut page, &mut state, login(8), None, later);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, later);
        assert_eq!(read(&mut page, &state, later), single("Not verified for this session"));
    }

    #[test]
    fn w53_m29zt_scoped_nofamily_invite_count_retires_on_passive_change() {
        let start = FamilyReceiptStamp::now();
        let ctx = egui::Context::default();
        let status = |n: usize| FamilyStatus {
            invites: (0..n).map(|i| model::FamilyInvite {
                family_id: 10 + i as u64, inviter: 9, role: FamilyRole::Child, awaiting_2fa: false,
            }).collect(), ..Default::default()
        };
        for (original, changed) in [(0, 1), (1, 0)] {
            let mut state = State::default();
            let mut page = FamilyReadout::default();
            apply(&mut page, &mut state, login(7), None, start);
            apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 }, None, start);
            apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, start);
            let mut request = None;
            assert!(page.submit_refresh(&state, start, false, |r| { request = Some(r); true }));
            let request = request.unwrap();
            let now = advance(start, Duration::from_secs(1));
            let passive = |n| Event::Family { steam_id: 7, result: Ok(status(n)) };
            let exact = |r, n| Event::SettingsFamilyReadback { request: r, result: Ok(status(n)) };
            apply(&mut page, &mut state, passive(original), Some(now), now);
            apply(&mut page, &mut state, exact(request.clone(), original), Some(now), now);
            assert!(english(|| page.rows(&ctx, &state, now)).contains(&("Incoming invitations".into(), original.to_string())));
            apply(&mut page, &mut state, passive(changed), Some(now), now);
            apply(&mut page, &mut state, passive(original), Some(now), now); // before paint
            apply(&mut page, &mut state, exact(request.clone(), original), Some(now), now);
            assert!(page.current(&state, now).is_none());
            let later = advance(now, MAX_AGE);
            let mut next = None;
            assert!(page.submit_refresh(&state, later, true, |r| { next = Some(r); true }));
            let after = advance(later, Duration::from_secs(1));
            apply(&mut page, &mut state, passive(changed), Some(after), after);
            apply(&mut page, &mut state, exact(request, original), Some(after), after);
            assert!(page.current(&state, after).is_none() && page.retry.is_some());
            let next = next.unwrap();
            apply(&mut page, &mut state, exact(next.clone(), changed), Some(after), after);
            assert!(english(|| page.rows(&ctx, &state, after)).contains(&("Incoming invitations".into(), changed.to_string())));
            apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, after);
            apply(&mut page, &mut state, passive(changed), Some(after), after);
            apply(&mut page, &mut state, exact(next, changed), Some(after), after);
            assert!(page.current(&state, after).is_none());
        }
    }

    #[test]
    fn m34p_family_member_invite_summary_retires_before_paint_without_passive_promotion() {
        let start = FamilyReceiptStamp::now();
        let ctx = egui::Context::default();
        // All identities and invitations below are synthetic. The actual UI
        // receipt path remains the sole producer of a visible count.
        let status = |adult: bool, incoming: &[u64], outgoing: &[(u64, FamilyRole)]| {
            let mut status = fixture("Synthetic", 7);
            status.invites = incoming.iter().map(|id| model::FamilyInvite {
                family_id: *id, inviter: 42, role: FamilyRole::Adult, ..Default::default()
            }).collect();
            let group = status.family.as_mut().unwrap();
            group.invites = outgoing.to_vec();
            if !adult {
                status.role = FamilyRole::Child;
                group.members[0].role = FamilyRole::Child;
                group.members[1].role = FamilyRole::Adult;
            }
            status
        };
        let one = [(19, FamilyRole::Adult)];
        let another = [(20, FamilyRole::Child)];
        let duplicate = [one[0], one[0]];
        let member = [(9, FamilyRole::Adult)];
        let unknown_role = [(20, FamilyRole::Unknown)];
        use FamilyRole::Adult;
        let cases = [
            (status(true, &[], &one), status(true, &[], &[]), true),
            (status(true, &[], &[]), status(true, &[], &one), true),
            (status(true, &[31], &one), status(true, &[], &one), true),
            (status(true, &[], &one), status(true, &[32], &one), true),
            (status(true, &[31], &one), status(true, &[32], &another), false),
            (status(true, &[], &one), status(true, &[], &duplicate), true),
            (status(true, &[], &one), status(true, &[], &member), true),
            (status(true, &[], &one), status(true, &[], &unknown_role), true),
            (status(true, &[], &one), status(true, &[], &[(0, Adult)]), true),
            // Neither a valid nor a malformed hidden adult list is authority
            // for a child viewer's outgoing row.
            (status(false, &[], &one), status(false, &[], &[]), false),
            (status(false, &[31], &one), status(false, &[31], &duplicate), false),
            (status(false, &[31], &one), status(false, &[], &[]), true),
        ];
        for (first, changed, revoke) in cases {
            let mut state = State::default();
            let mut page = FamilyReadout::default();
            apply(&mut page, &mut state, login(7), None, start);
            apply(&mut page, &mut state, Event::Link(Link::Online), None, start);
            apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 }, None, start);
            apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, start);
            let mut request = None;
            assert!(page.submit_refresh(&state, start, false, |r| { request = Some(r); true }));
            let request = request.unwrap();
            let now = advance(start, Duration::from_secs(1));
            let passive = |s: &FamilyStatus| Event::Family { steam_id: 7, result: Ok(s.clone()) };
            let exact = |r, s: &FamilyStatus| Event::SettingsFamilyReadback { request: r, result: Ok(s.clone()) };
            apply(&mut page, &mut state, passive(&first), Some(now), now);
            apply(&mut page, &mut state, exact(request.clone(), &first), Some(now), now);
            let original = english(|| page.rows(&ctx, &state, now));
            let expected = english(|| Snapshot::verified(7, &first).unwrap().rows());
            for (label, value) in expected.iter().filter(|(label, _)| label.ends_with("invitations")) {
                assert!(original.contains(&(label.clone(), value.clone())));
            }
            if first.role == FamilyRole::Child {
                assert!(original.contains(&("Outgoing invitations".into(), "Unavailable".into())));
            }
            let change_at = advance(now, Duration::from_millis(1));
            apply(&mut page, &mut state, passive(&changed), Some(change_at), change_at);
            if !revoke {
                let receipt = page.receipt.as_ref().expect("unchanged displayed summary");
                assert_eq!(receipt.received.monotonic, now.monotonic, "passive reply must not replace exact receipt");
                assert_eq!(english(|| page.rows(&ctx, &state, change_at)), original);
                continue;
            }
            assert!(page.receipt.is_none(), "retired on delivery, not deferred until paint");
            apply(&mut page, &mut state, passive(&first), Some(change_at), change_at);
            apply(&mut page, &mut state, exact(request.clone(), &first), Some(change_at), change_at);
            assert!(page.current(&state, change_at).is_none(), "rollback and duplicate exact A cannot revive it");
            assert!(!english(|| page.rows(&ctx, &state, change_at)).iter().any(|(label, _)| label.ends_with("invitations")));
            let later = advance(change_at, MANUAL_RETRY);
            let mut next = None;
            assert!(page.submit_refresh(&state, later, true, |r| { next = Some(r); true }));
            let next = next.unwrap();
            let after = advance(later, Duration::from_secs(1));
            apply(&mut page, &mut state, passive(&changed), Some(after), after);
            apply(&mut page, &mut state, exact(request, &first), Some(after), after);
            assert!(page.receipt.is_none() && page.retry.is_some());
            apply(&mut page, &mut state, exact(next, &changed), Some(after), after);
            let actual = english(|| page.rows(&ctx, &state, after));
            let expected = english(|| Snapshot::verified(7, &changed).unwrap().rows());
            for (label, value) in expected.iter().filter(|(label, _)| label.ends_with("invitations")) {
                assert!(actual.contains(&(label.clone(), value.clone())));
            }
        }
    }

    #[test]
    fn m34p_family_invite_summary_real_readout_at_measured_scales() {
        let start = FamilyReceiptStamp::now();
        let now = advance(start, Duration::from_secs(1));
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let ctx = egui::Context::default();
        apply(&mut page, &mut state, login(7), None, start);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, start);
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 }, None, start);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, start);
        let mut request = None;
        assert!(page.submit_refresh(&state, start, false, |r| { request = Some(r); true }));
        let mut status = fixture("Synthetic", 7);
        status.family.as_mut().unwrap().invites.push((19, FamilyRole::Adult));
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) }, Some(now), now);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback { request: request.unwrap(), result: Ok(status.clone()) }, Some(now), now);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1500.0, 800.0));
        let paint_count = |entries: &[(String, String)], scale: f32| {
            let mut frames = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let renderer = super::super::gap1a::Reference { unit: scale };
                let mut y = 20.0;
                for (label, value) in entries {
                    let row = renderer.family_readout(ui.painter(), egui::pos2(10.0, y), 450.0,
                        label, value, false, false);
                    frames.push((row, label.clone(), value.clone()));
                    y = row.bottom() + 8.0;
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for (rect, label, value) in frames {
                for expected in [label, value] {
                    let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == expected.as_str() => Some(text),
                        _ => None,
                    }).expect("actual invitation/status readout");
                    assert!(!text.galley.elided);
                    assert!(text.pos.x + text.galley.size().x <= rect.right() + 0.01);
                    assert!(text.pos.y + text.galley.size().y <= rect.bottom() + 0.01);
                }
            }
            out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text() == "Outgoing invitations"))
        };
        let rows: Vec<_> = english(|| page.rows(&ctx, &state, now)).into_iter()
            .filter(|(label, _)| label.ends_with("invitations")).collect();
        assert!(rows.contains(&("Outgoing invitations".into(), "1".into())));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            assert!(paint_count(&rows, scale));
        }
        status.family.as_mut().unwrap().invites.clear();
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) }, Some(now), now);
        let rows = english(|| page.rows(&ctx, &state, now));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "Family data");
        for scale in [1.0, 1.25, 1.42, 1.5] {
            assert!(!paint_count(&rows, scale));
        }
    }

    #[test]
    fn w53_scoped_family_failure_is_not_erased_by_interleaved_passive_success() {
        let ctx = egui::Context::default();
        let start = FamilyReceiptStamp::now();
        let at = |n| advance(start, Duration::from_secs(n));
        let mut page = FamilyReadout::default();
        let mut state = State::default();
        for event in [login(7), Event::Link(Link::Online),
            Event::LaunchEpoch { owner: 7, epoch: 12 },
            Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
            apply(&mut page, &mut state, event, None, start);
        }
        let enqueue = |page: &mut FamilyReadout, state: &State, now, manual| {
            let mut request = None;
            assert!(page.submit_refresh(state, now, manual, |r| { request = Some(r); true }));
            request.unwrap()
        };
        let read = |page: &mut FamilyReadout, state: &State, now| english(|| page.rows(&ctx, state, now));
        let single = |status: &str| vec![("Family data".to_owned(), status.to_owned())];

        let first = enqueue(&mut page, &state, at(0), false);
        assert_eq!(read(&mut page, &state, at(0)), single("Loading"));
        // The request's passive error was delivered, but a separate passive
        // success arrives before the exact Settings failure. It cannot claim
        // the finished Settings action, even if it supplies a complete roster.
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Err("synthetic request failure".into()),
        }, Some(at(1)), at(1));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(fixture("Stale family title", 7)),
        }, Some(at(2)), at(2));
        assert_eq!(read(&mut page, &state, at(2)), single("Loading"));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: first.clone(), result: Err("synthetic request failure".into()),
        }, Some(at(3)), at(3));
        assert_eq!(read(&mut page, &state, at(3)), single("Could not verify your Steam Family."));
        assert!(page.retry.is_none() && page.receipt.is_none());
        assert!(state.family.as_ref().is_some_and(Result::is_ok), "readout must not modify the shared roster");
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(fixture("Another passive roster", 7)),
        }, Some(at(4)), at(4));
        assert_eq!(read(&mut page, &state, at(4)), single("Could not verify your Steam Family."));

        let second = enqueue(&mut page, &state, at(5), true);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: first, result: Ok(fixture("Late old roster", 7)),
        }, Some(at(6)), at(6));
        assert_eq!(read(&mut page, &state, at(6)), single("Loading"));
        let empty = FamilyStatus::default();
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(empty.clone()),
        }, Some(at(7)), at(7));
        assert_eq!(read(&mut page, &state, at(7)), single("Loading"));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: second, result: Ok(empty),
        }, Some(at(8)), at(8));
        assert_eq!(read(&mut page, &state, at(8)), vec![
            ("Steam Family".into(), "Not a member".into()),
            ("Incoming invitations".into(), "0".into()),
        ]);
        assert!(page.failure.is_none() && page.retry.is_none());
    }

    #[test]
    fn w53_exact_failure_is_bounded_and_revoked_by_connection_or_owner() {
        let start = FamilyReceiptStamp::now();
        let at = |n| advance(start, Duration::from_secs(n));
        let ctx = egui::Context::default();
        let mut page = FamilyReadout::default();
        let mut state = State::default();
        for event in [login(7), Event::Link(Link::Online),
            Event::LaunchEpoch { owner: 7, epoch: 12 },
            Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
            apply(&mut page, &mut state, event, None, start);
        }
        let read = |page: &mut FamilyReadout, state: &State, now| english(|| page.rows(&ctx, state, now));
        let single = |status: &str| vec![("Family data".to_owned(), status.to_owned())];
        let mut request = None;
        assert!(page.submit_refresh(&state, start, true, |r| { request = Some(r); true }));
        let request = request.unwrap();
        let error = || Event::SettingsFamilyReadback { request: request.clone(), result: Err("private sample".into()) };
        apply(&mut page, &mut state, error(), None, at(1));
        assert_eq!(read(&mut page, &state, at(1)), single("Loading"));
        apply(&mut page, &mut state, error(), Some(at(2)), at(2));
        assert_eq!(read(&mut page, &state, at(2)), single("Could not verify your Steam Family."));
        assert!(page.retry.is_none());
        assert_eq!(read(&mut page, &state, at(122)), single("Not verified for this session"));
        // Receipt cannot be revived by repeated request or new connection.
        apply(&mut page, &mut state, error(), Some(at(123)), at(123));
        assert_eq!(read(&mut page, &state, at(123)), single("Not verified for this session"));
        let mut current = None;
        assert!(page.submit_refresh(&state, at(124), true, |r| { current = Some(r); true }));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: current.unwrap(), result: Err("private sample".into()),
        }, Some(at(125)), at(125));
        assert_eq!(read(&mut page, &state, at(125)), single("Could not verify your Steam Family."));
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 7, key: std::sync::Arc::new(()),
        }, None, at(126));
        assert_eq!(read(&mut page, &state, at(126)), single("Not verified for this session"));
        apply(&mut page, &mut state, login(8), None, at(127));
        assert!(page.failure.is_none());
    }

    #[test]
    fn m29i_family_scoped_retry_ignores_late_a_and_passive_roster_until_b() {
        let at = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 }, None, at);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, at);
        let mut a = None;
        assert!(page.submit_refresh(&state, at, false, |r| { a = Some(r); true }));
        let a = a.unwrap();
        let expired = advance(at, MANUAL_RETRY_DEADLINE);
        let later = advance(expired, MAX_AGE);
        assert!(!page.submit_refresh(&state, later, false, |_| panic!("timeout cannot auto replay")));
        let mut b = None;
        assert!(page.submit_refresh(&state, later, true, |r| { b = Some(r); true }));
        let b = b.unwrap();
        assert!(!a.same_request(&b));
        let after = advance(later, Duration::from_secs(1));
        let old = Ok(fixture("Late A", 7));
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: old.clone() }, Some(after), after);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback { request: a, result: old }, Some(after), after);
        let passive = Ok(fixture("Unrelated", 7));
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: passive }, Some(after), after);
        assert!(page.receipt.is_none() && page.retry.is_some());
        let current = Ok(fixture("Current B", 7));
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: current.clone() }, Some(after), after);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback { request: b.clone(), result: current }, Some(after), after);
        assert!(page.current(&state, after).is_some() && page.retry.is_none());
        let ctx = egui::Context::default();
        assert!(english(|| page.rows(&ctx, &state, after)).iter().any(|(label, _)| label == "Current B"));
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, after);
        assert!(!b.matches_state(&state));
        assert!(page.receipt.is_none());
        apply(&mut page, &mut state, login(7), None, after);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, after);
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 10 }, None, after);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, after);
        assert!(!b.matches_state(&state));
        assert!(page.submit_refresh(&state, after, false, |_| false));
        assert!(page.enqueue_rejected);
        let new_gesture = advance(after, MAX_AGE);
        assert!(!page.submit_refresh(&state, new_gesture, false, |_| panic!("rejected enqueue cannot auto replay")));
        assert!(page.submit_refresh(&state, new_gesture, true, |r| { assert!(!b.same_request(&r)); true }));
    }

    #[test]
    fn w52_family_manual_retry_deadline_is_sticky_and_accepts_a_new_retry() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let requested = advance(at, MAX_AGE);
        let before = advance(requested, MANUAL_RETRY_DEADLINE - Duration::from_secs(1));
        let deadline = FamilyReceiptStamp { wall: requested.wall + MANUAL_RETRY_DEADLINE, ..before };
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let read = |page: &mut FamilyReadout, state: &State, now| {
            english(|| page.rows(&ctx, state, now))
        };
        let single = |value: &str| vec![("Family data".to_owned(), value.to_owned())];
        let roster = || Event::Family { steam_id: 7, result: Ok(fixture("Old fixture", 7)) };

        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        apply(&mut page, &mut state, roster(), Some(at), at);
        assert_eq!(read(&mut page, &state, requested),
            single("Family data expired. Refresh Steam Family to check again."));
        assert!(page.begin_refresh(&state, requested, true));
        assert_eq!(read(&mut page, &state, before), single("Loading"));
        assert!(!page.begin_refresh(&state, before, true), "do not stack retries in this visit");
        assert_eq!(page.manual_wait(7, before), Some(Duration::from_secs(1)));

        apply(&mut page, &mut state, roster(), Some(deadline), deadline);
        assert_eq!(read(&mut page, &state, deadline), single("request timed out"));
        assert_eq!(read(&mut page, &state, before), single("request timed out"),
            "a wall clock correction must not resurrect the loading phase");
        assert!(page.receipt.is_none() && page.manual_wait(7, deadline).is_none());
        assert!(page.begin_refresh(&state, deadline, true));
        assert_eq!(read(&mut page, &state, deadline), single("Loading"));
        let after = advance(deadline, Duration::from_secs(1));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Err("current failure".into()),
        }, Some(after), after);
        assert_eq!(read(&mut page, &state, after), single("Could not verify your Steam Family."));
        assert!(page.retry.is_none() && page.receipt.is_none());
    }

    #[test]
    fn w52_long_family_alias_follows_role_and_presence_on_its_own_line() {
        let at = FamilyReceiptStamp::now();
        let mut snapshot = Snapshot::verified(7, &fixture("Fixture title", 7)).unwrap();
        let Snapshot::Family { personas, .. } = &mut snapshot else { unreachable!() };
        let alias = format!("{}\n{}", "长".repeat(71), "long");
        personas.insert(9, MemberPresentation::observed(&model::Persona {
            steam_id: 9, name: alias, state: PersonaState::Away, ..Default::default()
        }, at));
        let rows = english(|| snapshot.rows_at(at, None));
        let (_, value) = rows.iter().find(|(label, _)| label == "Member 2").unwrap();
        let (status, alias) = value.split_once('\n').unwrap();
        assert_eq!(status, "Child · Away");
        assert_eq!(alias.chars().count(), 73);
        assert!(alias.ends_with('…') && !alias.contains('\n'));
        assert!(crate::builtin::with_language(i18n::Lang::English, || is_role_row("Member 2", value)));

        // Exercise the SteamGameMode readout painter at a narrow 150% pane.
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(510.0, 850.0));
        let mut row = egui::Rect::NOTHING;
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            row = super::super::gap1a::Reference { unit: 1.5 }.family_readout(
                ui.painter(), egui::pos2(10.0, 20.0), 450.0, "Member 2", value, true, false,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        let painted = frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text.as_str() == value.as_str() => Some(text),
            _ => None,
        }).expect("painted member text");
        assert!(painted.galley.rows.len() > 1 && !painted.galley.elided);
        assert!(painted.pos.y + painted.galley.size().y <= row.bottom());
        assert!(painted.pos.x + painted.galley.size().x <= row.right() + 0.01);
        assert_eq!(row.right(), 460.0);
    }

    #[test]
    fn w52_family_measured_long_group_and_title_at_auto_and_manual_scale() {
        let name = "SyntheticFamilyName".repeat(6);
        let title = "SyntheticLongGameTitle".repeat(8);
        let mut status = fixture(&title, 7);
        status.family.as_mut().unwrap().name = name;
        status.family.as_mut().unwrap().members.push(FamilyMember { steam_id: 10,
            role: FamilyRole::Adult, ..Default::default() });
        status.family.as_mut().unwrap().shared[0].owners.push(10);
        let snapshot = Snapshot::verified(7, &status).unwrap();
        let rows = english(|| snapshot.rows());
        let (group_label, group_name) = rows.iter().find(|(label, _)| label == "Steam Family").unwrap();
        let (game_label, game_status) = rows.iter().find(|(label, _)| label.starts_with("SyntheticLongGameTitle")).unwrap();
        assert!(group_name.ends_with('…') && game_label.ends_with('…'));
        assert!(game_status.starts_with("3 copies") && game_status.contains("Copy use not verified"));
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1500.0, 2200.0));
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let mut painted_rows = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let renderer = super::super::gap1a::Reference { unit: scale };
                let group = renderer.family_readout(ui.painter(), egui::pos2(10.0, 20.0), 450.0,
                    group_label, group_name, false, true);
                let game = renderer.family_readout(ui.painter(), egui::pos2(10.0, group.bottom()+8.0), 450.0,
                    game_label, game_status, false, false);
                painted_rows = vec![(group, group_name.as_str()), (game, game_label.as_str()), (game, game_status.as_str())];
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for (rect, expected) in painted_rows {
                let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == expected => Some(text),
                    _ => None,
                }).expect("full bounded readout");
                assert!(!text.galley.elided);
                assert!(text.pos.x + text.galley.size().x <= rect.right() + 0.01);
                assert!(text.pos.y + text.galley.size().y <= rect.bottom() + 0.01);
            }
        }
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

    #[test]
    fn w52_m27v_readout_keeps_invisible_member_offline_and_isolates_other_family_reports() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, now);
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(fixture("Shared fixture", 7)) }, Some(now), now);

        let report = |family_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id, apps: vec![model::FamilyRunningApp { app_id: 71, playing_members }],
        };
        let own_busy = model::FamilyPlayingMember { member: 9, owner: 7 };
        apply(&mut page, &mut state, report(41, vec![own_busy]), None, now);

        // Another member turning Invisible or Offline never releases occupancy or exposes Invisible.
        apply(&mut page, &mut state, Event::Personas(vec![model::Persona {
            steam_id: 9, name: "Synthetic Member".into(), state: PersonaState::Invisible, ..Default::default()
        }]), None, now);
        // Another family's idle report is ignored and never leaks other family state.
        apply(&mut page, &mut state, report(99, vec![]), None, now);

        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&("Member 2".into(), "Child · Offline\nSynthetic Member".into())));
        assert!(!rows.iter().any(|(_, v)| v.contains("Invisible")));
        let game = rows.iter().find_map(|(l, v)| (l == "Shared fixture").then_some(v.as_str())).unwrap();
        assert!(game.contains("1 in use by other family members") && game.contains("Your copy is in use"));

        // Contradictory/temporary invisible report drops to Copy use not verified (never 0 in use).
        apply(&mut page, &mut state, report(41, vec![own_busy, own_busy]), None, now);
        let rows = english(|| page.rows(&ctx, &state, now));
        let game = rows.iter().find_map(|(l, v)| (l == "Shared fixture").then_some(v.as_str())).unwrap();
        assert_eq!(game, "2 copies · Copy use not verified");
    }


    #[test]
    fn m43n_family_member_focus_keys_use_private_incarnations() {
        let focus = |generation, viewer, epoch, group, member, role, joined| {
            family_member_focus_id(generation, viewer, epoch, group, member, role, joined)
        };
        let old = focus(1, 7, 19, 41, 9, FamilyRole::Child, 5);
        assert_eq!(old, focus(1, 7, 19, 41, 9, FamilyRole::Child, 5));
        for changed in [
            focus(2, 7, 19, 41, 9, FamilyRole::Child, 5),
            focus(1, 8, 19, 41, 9, FamilyRole::Child, 5),
            focus(1, 7, 20, 41, 9, FamilyRole::Child, 5),
            focus(1, 7, 19, 42, 9, FamilyRole::Child, 5),
            focus(1, 7, 19, 41, 11, FamilyRole::Child, 5),
            focus(1, 7, 19, 41, 9, FamilyRole::Adult, 5),
            focus(1, 7, 19, 41, 9, FamilyRole::Child, 6),
        ] {
            assert_ne!(old, changed);
        }
    }

    #[test]
    fn m43n_same_alias_replacement_retires_old_roster_and_copy_use() {
        let ctx = egui::Context::default();
        let at = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, at);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at);
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 19 }, None, at);
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 7, key: std::sync::Arc::new(()),
        }, None, at);

        let mut first = fixture("Same title", 7);
        let family = first.family.as_mut().unwrap();
        family.members[1].joined = 5;
        family.members.push(FamilyMember {
            steam_id: 10, role: FamilyRole::Adult, joined: 10, ..Default::default()
        });
        family.shared[0].owners = vec![7, 9, 10];
        let mut second = first.clone();
        let family = second.family.as_mut().unwrap();
        family.members[1].steam_id = 11;
        family.shared[0].owners = vec![11, 10, 7];
        let persona = |steam_id, state| model::Persona {
            steam_id, name: "Same alias".into(), state, ..Default::default()
        };
        let passive = |status: FamilyStatus| Event::Family { steam_id: 7, result: Ok(status) };
        let report = |playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 41,
            apps: vec![model::FamilyRunningApp { app_id: 71, playing_members }],
        };
        let has = |rows: &[(String, String)], label: &str, value: &str| {
            assert_eq!(rows.iter().filter(|(l, _)| l == label).count(), 1, "{rows:?}");
            assert!(rows.iter().any(|(l, v)| l == label && v == value), "{rows:?}");
        };
        let request = |page: &mut FamilyReadout, state: &State, requested| {
            let mut request = None;
            assert!(page.submit_refresh(state, requested, true, |r| { request = Some(r); true }));
            request.unwrap()
        };

        let req_a = request(&mut page, &state, at);
        let a = advance(at, Duration::from_secs(1));
        apply(&mut page, &mut state, passive(first.clone()), Some(a), a);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: req_a.clone(), result: Ok(first),
        }, Some(a), a);
        apply(&mut page, &mut state, Event::Personas(vec![
            persona(9, PersonaState::Away), persona(10, PersonaState::Offline),
        ]), None, a);
        let occupied_by_old = model::FamilyPlayingMember { member: 9, owner: 7 };
        apply(&mut page, &mut state, report(vec![occupied_by_old]), None, a);
        let rows = english(|| page.rows(&ctx, &state, a));
        has(&rows, "You", "Adult");
        has(&rows, "Member 2", "Child · Away\nSame alias");
        has(&rows, "Member 3", "Adult · Offline\nSame alias");
        has(&rows, "Same title", "3 copies · 1 in use by other family members\nCopies not in use by other family members: 2 of 3\nYour copy is in use");
        let (old_focus, surviving_focus) = crate::builtin::with_language(i18n::Lang::English, || {
            let rows = page.rows(&ctx, &state, a);
            assert!(!page.retired_member_focus(&rows, None));
            (page.member_focus_key("Member 2", "Child · Away\nSame alias").unwrap(),
                page.member_focus_key("Member 3", "Adult · Offline\nSame alias").unwrap())
        });

        let requested = advance(a, MANUAL_RETRY);
        let req_b = request(&mut page, &state, requested);
        let b = advance(requested, Duration::from_secs(1));
        apply(&mut page, &mut state, passive(second.clone()), Some(b), b);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: req_a, result: Ok(second.clone()),
        }, Some(b), b);
        assert_eq!(english(|| page.rows(&ctx, &state, b)),
            vec![("Family data".into(), "Loading".into())]);

        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: req_b, result: Ok(second),
        }, Some(b), b);
        // An old persona or report cannot turn the replacement into the old player,
        // even though display alias, role, row position and copy count coincide.
        apply(&mut page, &mut state, Event::Personas(vec![
            persona(9, PersonaState::Away), persona(10, PersonaState::Offline),
            persona(11, PersonaState::Online),
        ]), None, b);
        apply(&mut page, &mut state, report(vec![occupied_by_old]), None, b);
        let rows = english(|| page.rows(&ctx, &state, b));
        has(&rows, "Family members", "3");
        has(&rows, "Adult members", "2");
        has(&rows, "Child members", "1");
        has(&rows, "You", "Adult");
        has(&rows, "Member 2", "Child · Online\nSame alias");
        has(&rows, "Member 3", "Adult · Offline\nSame alias");
        has(&rows, "Same title", "3 copies · Copy use not verified");
        assert!(!rows.iter().any(|(_, v)| v.contains("Away") || v.contains("Your copy is in use")));
        crate::builtin::with_language(i18n::Lang::English, || {
            let rows = page.rows(&ctx, &state, b);
            assert_ne!(page.member_focus_key("Member 2", "Child · Online\nSame alias"), Some(old_focus));
            assert_eq!(page.member_focus_key("Member 3", "Adult · Offline\nSame alias"), Some(surviving_focus));
            // The renderer did not register a Loading frame between receipts.
            assert!(page.retired_member_focus(&rows, Some(old_focus)));
            assert!(!page.retired_member_focus(&rows, Some(surviving_focus)));
        });

        let occupied = model::FamilyPlayingMember { member: 11, owner: 11 };
        apply(&mut page, &mut state, report(vec![occupied, occupied]), None, b);
        has(&english(|| page.rows(&ctx, &state, b)), "Same title", "3 copies · Copy use not verified");
        apply(&mut page, &mut state, report(vec![occupied]), None, b);
        has(&english(|| page.rows(&ctx, &state, b)), "Same title",
            "3 copies · 1 in use by other family members\nCopies not in use by other family members: 2 of 3");
    }

    #[test]
    fn w53_m28y_multicopy_remaining_counts_app_isolation_and_offline_readonly() {
        let ctx = egui::Context::default();
        let now = FamilyReceiptStamp::now();
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        apply(&mut page, &mut state, login(7), None, now);
        apply(&mut page, &mut state, Event::Link(Link::Online), None, now);
        apply(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, None, now);
        let mut status = fixture("Multi Copy Game", 7);
        let group = status.family.as_mut().unwrap();
        group.members.push(FamilyMember { steam_id: 10, role: FamilyRole::Adult, ..Default::default() });
        group.shared[0].owners = vec![7, 9, 10];
        group.shared.push(SharedApp {
            app_id: 72, name: "Solo Borrowed Game".into(), owners: vec![9], excluded: false,
        });
        apply(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) }, Some(now), now);

        apply(&mut page, &mut state, Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 41,
            apps: vec![
                model::FamilyRunningApp {
                    app_id: 71,
                    playing_members: vec![model::FamilyPlayingMember { member: 10, owner: 9 }],
                },
                model::FamilyRunningApp {
                    app_id: 72,
                    playing_members: vec![model::FamilyPlayingMember { member: 10, owner: 9 }],
                },
            ],
        }, None, now);

        let rows = english(|| page.rows(&ctx, &state, now));
        assert!(rows.contains(&(
            "Multi Copy Game".into(),
            "3 copies · 1 in use by other family members\nCopies not in use by other family members: 2 of 3".into(),
        )));
        assert!(rows.contains(&(
            "Solo Borrowed Game".into(),
            "1 copy · 1 in use by other family members\nCopies not in use by other family members: 0 of 1\nBorrowed copy in use".into(),
        )));

        // Offline switches to read-only status, clears previous occupancy/counts, and disallows refresh.
        apply(&mut page, &mut state, Event::Link(Link::Offline), None, now);
        assert!(!page.begin_refresh(&state, now, true));
        let offline_rows = english(|| page.rows(&ctx, &state, now));
        assert_eq!(offline_rows, vec![("Family data".into(), "Connect to Steam to manage your family.".into())]);
        assert!(!offline_rows.iter().any(|(l, v)| l.contains("Multi Copy") || v.contains("in use")));
    }

    #[test]
    fn m46j_family_settings_retires_loaded_list_on_narrowing_removal_offline_and_account_switch() {
        let ctx = egui::Context::default();
        let start = FamilyReceiptStamp::now();
        let at = |seconds| advance(start, Duration::from_secs(seconds));
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        let enqueue = |page: &mut FamilyReadout, state: &State, now| {
            let mut request = None;
            assert!(page.submit_refresh(state, now, true, |r| { request = Some(r); true }));
            request.unwrap()
        };
        let report = |page: &mut FamilyReadout, state: &mut State, owner, request, value: FamilyStatus, now| {
            apply(page, state, Event::Family { steam_id: owner, result: Ok(value.clone()) }, Some(now), now);
            apply(page, state, Event::SettingsFamilyReadback { request, result: Ok(value) }, Some(now), now);
        };
        let frame = |page: &mut FamilyReadout, state: &State, now, focus| {
            let mut pairs = Vec::new();
            let mut retired = false;
            let mut member_key = None;
            let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
                crate::builtin::with_language(i18n::Lang::English, || {
                    let rows = page.rows(&ctx, state, now);
                    retired = page.retired_member_focus(&rows, focus);
                    member_key = rows.iter().find_map(|row| match row {
                        Row::Info { label, value } if label == "Member 2" =>
                            page.member_focus_key(label, value),
                        _ => None,
                    });
                    pairs = rows.into_iter().map(|row| match row {
                        Row::Info { label, value } => (label, value),
                        _ => panic!("family data must remain read-only"),
                    }).collect();
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            (pairs, retired, member_key)
        };
        let pair = |label: &str, value: &str| (label.to_owned(), value.to_owned());
        let excludes = |rows: &[(String, String)], strings: &[&str]| {
            assert!(!rows.iter().any(|(label, value)| strings.iter()
                .any(|s| label.contains(s) || value.contains(s))), "{rows:?}");
        };

        apply(&mut page, &mut state, login(7), None, at(0));
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at(0));
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 19 }, None, at(0));
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 7, key: std::sync::Arc::new(()),
        }, None, at(0));
        let old = enqueue(&mut page, &state, at(0));
        let mut initial = fixture("Old game", 7);
        initial.family.as_mut().unwrap().name = "Old household".into();
        initial.family.as_mut().unwrap().invites.push((88, FamilyRole::Child));
        report(&mut page, &mut state, 7, old.clone(), initial.clone(), at(1));
        apply(&mut page, &mut state, Event::Personas(vec![model::Persona {
            steam_id: 9, name: "Old alias".into(), state: PersonaState::Away, ..Default::default()
        }]), None, at(1));
        apply(&mut page, &mut state, Event::FamilyRunningApps {
            steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp {
                app_id: 71, playing_members: vec![model::FamilyPlayingMember { member: 9, owner: 7 }],
            }],
        }, None, at(1));
        let (loaded, retired, key) = frame(&mut page, &state, at(1), None);
        assert!(!retired);
        let old_key = key.expect("verified member owns a focus key");
        assert!(loaded.contains(&pair("Outgoing invitations", "1")));
        assert!(loaded.contains(&pair("Member 2", "Child · Away\nOld alias")));
        assert!(loaded.iter().any(|(k,v)| k == "Old game" && v.contains("Your copy is in use")));

        let mut narrow = initial.clone();
        narrow.role = FamilyRole::Child;
        let group = narrow.family.as_mut().unwrap();
        group.name = "Narrowed household".into();
        group.members[0].role = FamilyRole::Child;
        group.shared_available = false;
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(narrow.clone()),
        }, Some(at(2)), at(2));
        let (hidden, retired, key) = frame(&mut page, &state, at(2), Some(old_key));
        assert_eq!(hidden, vec![pair("Family data", "Not verified for this session")]);
        assert!(retired && key.is_none());

        let current = enqueue(&mut page, &state, at(5));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: old.clone(), result: Ok(initial.clone()),
        }, Some(at(6)), at(6));
        assert_eq!(frame(&mut page, &state, at(6), None).0, vec![pair("Family data", "Loading")]);
        report(&mut page, &mut state, 7, current, narrow.clone(), at(7));
        let (narrowed, _, narrow_key) = frame(&mut page, &state, at(7), None);
        assert!(narrowed.contains(&pair("Steam Family", "Narrowed household")));
        assert!(narrowed.contains(&pair("You", "Child")));
        assert!(narrowed.contains(&pair("Outgoing invitations", "Unavailable")));
        assert!(narrowed.contains(&pair("Shared library", "Unavailable")));
        excludes(&narrowed, &["Old household", "Old game", "Old alias", "in use"]);

        narrow.family.as_mut().unwrap().members.retain(|m| m.steam_id != 9);
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(narrow),
        }, Some(at(8)), at(8));
        let (removed, retired, key) = frame(&mut page, &state, at(8), narrow_key);
        assert_eq!(removed, vec![pair("Family data", "Not verified for this session")]);
        assert!(retired && key.is_none());

        apply(&mut page, &mut state, Event::Link(Link::Offline), None, at(9));
        assert!(!page.submit_refresh(&state, at(9), true, |_| panic!("offline cannot enqueue")));
        assert_eq!(frame(&mut page, &state, at(9), None).0,
            vec![pair("Family data", "Connect to Steam to manage your family.")]);

        apply(&mut page, &mut state, login(8), None, at(10));
        apply(&mut page, &mut state, Event::Link(Link::Online), None, at(10));
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 8, epoch: 20 }, None, at(10));
        apply(&mut page, &mut state, Event::InventoryAccess {
            owner: 8, key: std::sync::Arc::new(()),
        }, None, at(10));
        let switched = enqueue(&mut page, &state, at(10));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(initial.clone()),
        }, Some(at(11)), at(11));
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: old, result: Ok(initial),
        }, Some(at(11)), at(11));
        assert_eq!(frame(&mut page, &state, at(11), None).0, vec![pair("Family data", "Loading")]);
        let mut next = fixture("New game", 8);
        let group = next.family.as_mut().unwrap();
        group.id = 42;
        group.name = "New household".into();
        report(&mut page, &mut state, 8, switched, next, at(12));
        let (final_rows, _, new_key) = frame(&mut page, &state, at(12), None);
        assert!(final_rows.contains(&pair("Steam Family", "New household")));
        assert!(final_rows.contains(&pair("New game", "2 copies · Copy use not verified")));
        assert_ne!(new_key, Some(old_key));
        excludes(&final_rows, &["Old household", "Old game", "Old alias", "Narrowed household"]);
    }


    #[test]
    fn m48b_family_catalog_projection_retires_before_paint_and_requires_fresh_receipt() {
        let start = FamilyReceiptStamp::now();
        let at = |n| advance(start, Duration::from_secs(n));
        let ctx = egui::Context::default();
        let title = "Synthetic long family game ".repeat(5);
        let original = fixture(&title, 7);
        let projected = caption(&title);
        let mut renamed = original.clone();
        renamed.family.as_mut().unwrap().name = "Renamed family".into();
        let mut missing_title = original.clone();
        missing_title.family.as_mut().unwrap().shared[0].name = "\u{202e}\r\n".into();
        let mut changed_owners = original.clone();
        changed_owners.family.as_mut().unwrap().shared[0].owners = vec![9];

        for changed in [renamed, missing_title, changed_owners] {
            let mut state = State::default();
            let mut page = FamilyReadout::default();
            for event in [login(7), Event::Link(Link::Online),
                Event::LaunchEpoch { owner: 7, epoch: 8 },
                Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
                apply(&mut page, &mut state, event, None, start);
            }
            let enqueue = |page: &mut FamilyReadout, state: &State, now| {
                let mut accepted = None;
                assert!(page.submit_refresh(state, now, true, |request| {
                    accepted = Some(request);
                    true
                }));
                accepted.unwrap()
            };
            let passive = |status: &FamilyStatus| Event::Family { steam_id: 7, result: Ok(status.clone()) };
            let exact = |request, status: &FamilyStatus| Event::SettingsFamilyReadback {
                request, result: Ok(status.clone()),
            };
            let old = enqueue(&mut page, &state, start);
            apply(&mut page, &mut state, passive(&original), Some(at(1)), at(1));
            apply(&mut page, &mut state, exact(old.clone(), &original), Some(at(1)), at(1));
            apply(&mut page, &mut state, Event::FamilyRunningApps {
                steam_id: 7, family_id: 41, apps: vec![model::FamilyRunningApp {
                    app_id: 71, playing_members: vec![model::FamilyPlayingMember { member: 9, owner: 7 }],
                }],
            }, None, at(1));
            let read = |page: &mut FamilyReadout, state: &State, time| english(|| page.rows(&ctx, state, time));
            let loaded = read(&mut page, &state, at(1));
            assert!(loaded.iter().any(|(label, value)| label == &projected && value.contains("Your copy is in use")));
            let mut equivalent = original.clone();
            let group = equivalent.family.as_mut().unwrap();
            group.members.reverse();
            group.shared[0].owners.reverse();
            group.name.push_str("  ");
            apply(&mut page, &mut state, passive(&equivalent), Some(at(2)), at(2));
            assert_eq!(read(&mut page, &state, at(2)), loaded);
            assert_eq!(page.receipt.as_ref().unwrap().received.monotonic, at(1).monotonic);

            // No intermediate paint: a contradiction then reversal cannot renew the old receipt.
            apply(&mut page, &mut state, passive(&changed), Some(at(3)), at(3));
            assert!(page.receipt.is_none(), "retire on accepted contradictory passive report");
            apply(&mut page, &mut state, passive(&original), Some(at(4)), at(4));
            apply(&mut page, &mut state, exact(old, &original), Some(at(4)), at(4));
            assert_eq!(read(&mut page, &state, at(4)),
                vec![("Family data".into(), "Not verified for this session".into())]);

            let current = enqueue(&mut page, &state, at(6));
            apply(&mut page, &mut state, passive(&changed), Some(at(7)), at(7));
            apply(&mut page, &mut state, exact(current, &changed), Some(at(7)), at(7));
            let rows = read(&mut page, &state, at(7));
            assert!(rows.iter().any(|(label, _)| label == "Family members"));
            assert!(!rows.iter().any(|(_, v)| v.contains("available to play") || v.contains("unlock")));
            let group = changed.family.as_ref().unwrap();
            if group.shared[0].owners == vec![9] {
                assert!(rows.contains(&(projected.clone(), "1 copy · Copy use not verified".into())));
            } else if caption(&group.shared[0].name).is_empty() {
                assert!(!rows.iter().any(|(label, _)| label == &projected));
                assert!(rows.contains(&("Shared library".into(), "Could not verify games".into())));
            } else {
                assert!(rows.contains(&("Steam Family".into(), "Renamed family".into())));
            }
        }
    }

    #[test]
    fn m48b_family_exact_readback_cannot_borrow_the_newer_catalogue_witness() {
        let start = FamilyReceiptStamp::now();
        let now = advance(start, Duration::from_secs(1));
        let mut state = State::default();
        let mut page = FamilyReadout::default();
        for event in [login(7), Event::Link(Link::Online), Event::LaunchEpoch { owner: 7, epoch: 8 },
            Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }] {
            apply(&mut page, &mut state, event, None, start);
        }
        let stale = fixture("Known title A", 7);
        let mut current = stale.clone();
        current.family.as_mut().unwrap().shared[0].owners = vec![9];
        let mut req = None;
        assert!(page.submit_refresh(&state, start, true, |r| { req = Some(r); true }));
        apply(&mut page, &mut state, Event::Family {
            steam_id: 7, result: Ok(current),
        }, Some(now), now);
        apply(&mut page, &mut state, Event::SettingsFamilyReadback {
            request: req.unwrap(), result: Ok(stale),
        }, Some(now), now);
        assert_eq!(english(|| page.rows(&egui::Context::default(), &state, now)),
            vec![("Family data".into(), "Not verified for this session".into())],
            "same roster does not let an old two-owner projection borrow a new one-owner witness");
    }
}
