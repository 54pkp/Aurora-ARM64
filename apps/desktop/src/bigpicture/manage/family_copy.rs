//! Preferred Steam Family copy. This is independent of the local installation.
use super::super::{handoff, identity};
use super::*;
use crate::odin_resume::{Input, InputStamp};
use client::family::{self, CopyOccupancy, CopyUse};
use client::{Event, State};
use model::{Family, PreferredCopyState, SteamId};
use std::sync::atomic::{AtomicU64, Ordering};

type Key = (SteamId, AppId);

// The desktop request counter starts at zero. Keep controller requests distinct
// across page exits, changes of installation and reconstruction of ManageState.
static NEXT: AtomicU64 = AtomicU64::new(1 << 63);
const FAMILY_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const FAMILY_RECHECK_TIMEOUT: Duration = Duration::from_secs(15);

enum RecheckPhase {
    Waiting {
        _lease: Option<family::FamilyRecheckLease>,
        receipt: tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>,
    },
    Requested,
    Observed,
    Failed,
}

struct RecheckState {
    offer: family::FamilyRecheckOffer,
    since: Instant,
    phase: RecheckPhase,
}

impl RecheckState {
    fn start(
        offer: family::FamilyRecheckOffer,
        receipt: Option<(
            family::FamilyRecheckLease,
            tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>,
        )>,
        now: Instant,
    ) -> Self {
        let phase = match receipt {
            Some((lease, receipt)) => RecheckPhase::Waiting { _lease: Some(lease), receipt },
            None => RecheckPhase::Failed,
        };
        Self { offer, since: now, phase }
    }

    #[cfg(test)]
    fn start_waiting_for_test(
        offer: family::FamilyRecheckOffer,
        receipt: tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>,
        now: Instant,
    ) -> Self {
        Self { offer, since: now, phase: RecheckPhase::Waiting { _lease: None, receipt } }
    }

    fn pending(&self) -> bool {
        matches!(self.phase, RecheckPhase::Waiting { .. } | RecheckPhase::Requested)
    }

    fn feedback(&self) -> &'static str {
        match self.phase {
            RecheckPhase::Waiting { .. } => t!("Checking family copy availability…"),
            RecheckPhase::Requested => t!("Family copy check requested; awaiting live report"),
            RecheckPhase::Observed => t!("Live family copy report received (not tied to this request)"),
            RecheckPhase::Failed => t!("Family copy check could not be confirmed"),
        }
    }

    fn next_poll_delay(&self, now: Instant) -> Duration {
        Duration::from_millis(200)
            .min(FAMILY_RECHECK_TIMEOUT.saturating_sub(now.saturating_duration_since(self.since)))
    }

    fn poll_at(&mut self, state: &State, now: Instant) {
        use family::FamilyRecheckResult;
        let elapsed = now.saturating_duration_since(self.since);
        if let RecheckPhase::Waiting { receipt, .. } = &mut self.phase {
            let next = match receipt.try_recv() {
                Ok(FamilyRecheckResult::Requested) => Some(RecheckPhase::Requested),
                Ok(FamilyRecheckResult::Failed)
                | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => Some(RecheckPhase::Failed),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    if elapsed >= FAMILY_RECHECK_TIMEOUT =>
                {
                    Some(RecheckPhase::Failed)
                }
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
            };
            if let Some(next) = next {
                self.phase = next;
            }
        }
        if matches!(self.phase, RecheckPhase::Requested) {
            // RPC acknowledgement is not a running-app report; stop waiting at
            // the original bounded deadline and never auto-retry.
            if self.offer.observed_again(state) {
                self.phase = RecheckPhase::Observed;
            } else if elapsed >= FAMILY_RECHECK_TIMEOUT {
                self.phase = RecheckPhase::Failed;
            }
        }
    }
}

fn recheck_offer(state: &State, app: AppId) -> Option<family::FamilyRecheckOffer> {
    family::FamilyRecheckOffer::current_availability(state, app)
        .or_else(|| family::FamilyRecheckOffer::current(state, app))
}

fn poll_recheck_slot(
    slot: &mut Option<RecheckState>,
    state: &State,
    live_offer: Option<&family::FamilyRecheckOffer>,
    now: Instant,
) -> bool {
    let Some(check) = slot.as_mut() else {
        return false;
    };
    if live_offer != Some(&check.offer) || !check.offer.matches(state) {
        *slot = None;
        return true;
    }
    let was_pending = check.pending();
    check.poll_at(state, now);
    was_pending != check.pending()
}

fn missing_data_notice(state: &State, owner: SteamId) -> Option<&'static str> {
    if !state.online() {
        return Some(t!("Family sharing cannot be checked offline."));
    }
    if identity::viewer(state) != Some(owner) {
        return None;
    }
    match &state.family {
        Some(Err(_)) => Some(t!("Unable to load family copies. Try again.")),
        Some(Ok(status))
            if status.family.as_ref().is_some_and(|group| !group.shared_available) =>
        {
            Some(t!("Could not load the family library."))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    key: Key,
    family: u64,
    lender: SteamId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CopyInfo {
    owner: SteamId,
    extras: Vec<(AppId, String)>,
}

impl CopyInfo {
    const PAGE_SIZE: usize = 3;

    // Keep a real, distinguishing copy owner on the actionable row even
    // when its full display name has to wrap outside the focus rectangle.
    fn short_owner_label(&self) -> String {
        format!("#{}", model::account_id(self.owner))
    }

    fn page_count(&self) -> usize {
        self.extras.len().div_ceil(Self::PAGE_SIZE)
    }

    fn page(&self, index: usize) -> &[(AppId, String)] {
        self.extras.chunks(Self::PAGE_SIZE).nth(index).unwrap_or_default()
    }
    fn page_cursor(&self, stored: usize) -> (usize, usize) {
        dlc_page_cursor(stored, self.page_count())
    }

    fn extra_index(&self) -> std::collections::BTreeMap<AppId, &str> {
        self.extras.iter().map(|(app, name)| (*app, name.as_str())).collect()
    }
}

// The current page is held for this draw even if the next cursor is committed.
fn dlc_page_cursor(stored: usize, pages: usize) -> (usize, usize) {
    let pages = pages.max(1);
    let visible = stored.min(pages - 1);
    (visible, (visible + 1) % pages)
}

fn dlc_label(app: AppId, name: &str) -> String {
    if name.trim().is_empty() { format!("#{app}") } else { format!("{name} (#{app})") }
}

type NamedDlc<'a> = (AppId, &'a str);

struct DlcChanges<'a> {
    gained: Vec<NamedDlc<'a>>,
    lost: Vec<NamedDlc<'a>>,
}

impl<'a> DlcChanges<'a> {
    fn counts(&self) -> (usize, usize) {
        (self.gained.len(), self.lost.len())
    }

    fn page_count(&self) -> usize {
        (self.gained.len() + self.lost.len()).div_ceil(CopyInfo::PAGE_SIZE)
    }

    // At most one normal DLC page's worth of names/IDs, across both sections.
    fn page(&self, index: usize) -> (&[NamedDlc<'a>], &[NamedDlc<'a>]) {
        let start = index.saturating_mul(CopyInfo::PAGE_SIZE);
        let stop = start.saturating_add(CopyInfo::PAGE_SIZE);
        let gained = self.gained.len();
        let lost_start = start.saturating_sub(gained).min(self.lost.len());
        let lost_stop = stop.saturating_sub(gained).min(self.lost.len());
        (&self.gained[start.min(gained)..stop.min(gained)], &self.lost[lost_start..lost_stop])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OccupancyRemedy {
    WaitForAvailability,
    ReviewUnusedCopy,
}

fn verified_unverified_preference_family(
    state: &State,
    key: Key,
) -> Option<(family::FamilyGuardScope, &Family)> {
    let (me, group) = family::verified_family(state)?;
    if me != key.0 || group.preferred_copy_state(key.1) != PreferredCopyState::Unverified {
        return None;
    }
    let scope =
        family::family_guard_scope(state).filter(family::FamilyGuardScope::has_connection_identity)?;
    let mut rows = group.shared.iter().filter(|app| app.app_id == key.1);
    let app = rows.next()?;
    if rows.next().is_some() || app.excluded || app.owners.len() < 2 {
        return None;
    }
    let valid_owners = app.owners.iter().enumerate().all(|(i, owner)| {
        *owner != 0
            && !app.owners[..i].contains(owner)
            && group.members.iter().any(|m| m.steam_id == *owner)
    });
    valid_owners.then_some((scope, group))
}

fn panel_family(state: &State, key: Key) -> Option<(family::FamilyGuardScope, &Family)> {
    let (scope, group) = if let (Some(scope), Some(group)) = (
        identity::copy_access_scope(state, key.1),
        identity::selectable_family(state, key.1),
    ) {
        (scope, group)
    } else {
        verified_unverified_preference_family(state, key)?
    };
    // A current personal licence can arrive before Family updates its owner
    // list. Until the sources agree, the old borrowed catalogue proves neither
    // whose copy to review nor whose activity to display. Keep a real personal
    // row when both sources agree; this is not a change to launch admission.
    if state.has_current_catalog_license(key.1) && !group.copies(key.1, key.0).contains(&key.0) {
        return None;
    }
    Some((scope, group))
}

#[derive(Clone, PartialEq, Eq)]
struct Catalog {
    scope: Option<client::family::FamilyGuardScope>,
    // The connection scope alone does not identify a replacement catalogue.
    // Hold the existing actor-backed authority revision, not a new grant.
    authority: Option<family::ScopedValue<()>>,
    launch_epoch: Option<u64>,
    key: Key,
    family: u64,
    // Membership/role/rejoin changes invalidate a reviewed preference even
    // when all copies of this particular game still have the same owners.
    roster: Vec<(SteamId, i32, u64)>,
    preferred: PreferredCopyState,
    copies: Vec<CopyInfo>,
    // Equal counts do not prove that the same DLC was reviewed.
    common: std::collections::BTreeSet<AppId>,
    complete: bool,
    occupancy: Option<CopyOccupancy>,
}

impl Catalog {
    fn read(state: &State, key: Key) -> Option<Self> {
        if identity::viewer(state)? != key.0 {
            return None;
        }
        let (scope, family) = panel_family(state, key)?;
        let mut catalog = Self::build(family, key)?;
        catalog.scope = Some(scope);
        catalog.authority = Some(family::ScopedValue::new(state, ())?);
        catalog.launch_epoch = Some(state.launch_epoch);
        catalog.refresh_occupancy(state);
        Some(catalog)
    }

    fn refresh_occupancy(&mut self, state: &State) -> bool {
        let live = family::copy_occupancy(state, self.key.1);
        self.replace_occupancy(live.as_ref())
    }

    fn replace_occupancy(&mut self, live: Option<&CopyOccupancy>) -> bool {
        let mut owners: Vec<_> = self.copies.iter().map(|copy| copy.owner).collect();
        owners.sort_unstable();
        let live = live.filter(|pool| pool.matches_owners(&owners));
        if self.occupancy.as_ref() == live {
            return false;
        }
        self.occupancy = live.cloned();
        true
    }

    fn copy_use(&self, owner: SteamId) -> CopyUse {
        self.occupancy.as_ref().map_or(CopyUse::Unknown, |pool| pool.copy_use(owner))
    }

    fn has_personal_copy(&self) -> bool {
        self.copies.iter().any(|copy| copy.owner == self.key.0)
    }

    fn waiting_for_exact_copy_use(&self) -> bool {
        if self.has_personal_copy() {
            // A spare relative's copy does not resolve the required personal copy.
            self.copy_use(self.key.0) == CopyUse::Unknown
        } else {
            self.copies.iter().any(|copy| self.copy_use(copy.owner) == CopyUse::Unknown)
        }
    }

    fn occupancy_remedy(&self) -> Option<OccupancyRemedy> {
        let pool = self.occupancy.as_ref()?;
        if pool.in_use_by_others() == self.copies.len() {
            return Some(OccupancyRemedy::WaitForAvailability);
        }
        // Preference is not a way around a busy personal license. Only a
        // borrower with an occupied preference and a proven unused alternative
        // gets the re-selection hint; an unassigned owner isn't such proof.
        if self.has_personal_copy() {
            return (pool.copy_use(self.key.0) == CopyUse::InUse)
                .then_some(OccupancyRemedy::WaitForAvailability);
        }
        // With no preferred copy, partial usage still leaves a review route
        // only if the same row projection can identify an actionable owner.
        // Aggregate capacity alone never selects a lender or grants launch.
        let needs_selection = match self.preferred {
            PreferredCopyState::Owner(owner) => pool.copy_use(owner) == CopyUse::InUse,
            PreferredCopyState::Absent => pool.in_use_by_others() != 0,
            PreferredCopyState::Unverified => return None,
        };
        (needs_selection && self.copies.iter().any(|copy| self.review_target(copy.owner).is_some()))
            .then_some(OccupancyRemedy::ReviewUnusedCopy)
    }

    fn roster(family: &Family) -> Vec<(SteamId, i32, u64)> {
        let mut roster: Vec<_> = family.members.iter().map(|member| {
            (member.steam_id, member.role.to_steam(), member.joined)
        }).collect();
        roster.sort_unstable();
        roster
    }

    fn build(family: &Family, key: Key) -> Option<Self> {
        let owners = family.copies(key.1, key.0);
        if owners.len() < 2 {
            return None;
        }
        // A repeated ID split across owners cannot be classified as common
        // or exclusive. Keep valid rows but do not claim a complete comparison.
        let mut valid = std::collections::BTreeMap::new();
        for item in family.shared_dlc.iter().filter(|d| d.parent == key.1) {
            let ok = item.app_id != 0 && item.app_id != key.1
                && !item.owners.is_empty() && item.owners.len() <= owners.len()
                && item.owners.iter().enumerate().all(|(i, id)| {
                    *id != 0 && owners.contains(id) && !item.owners[..i].contains(id)
                });
            valid.entry(item.app_id).and_modify(|v| *v = false).or_insert(ok);
        }
        let complete = family.shared_dlc_complete && valid.values().all(|ok| *ok);
        let mut common = std::collections::BTreeSet::new();
        let mut copies = Vec::new();
        for &owner in &owners {
            let mut extras = Vec::new();
            for item in family.dlc_of(key.1, owner) {
                if valid.get(&item.app_id) != Some(&true) {
                    continue;
                }
                if owners.iter().all(|id| item.owners.contains(id)) {
                    common.insert(item.app_id);
                } else {
                    let name = item
                        .name
                        .chars()
                        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                        .take(72)
                        .collect();
                    extras.push((item.app_id, name));
                }
            }
            copies.push(CopyInfo { owner, extras });
        }
        Some(Self {
            scope: None,
            authority: None,
            launch_epoch: None,
            key,
            family: family.id,
            roster: Self::roster(family),
            preferred: family.preferred_copy_state(key.1),
            copies,
            common,
            complete,
            occupancy: None,
        })
    }

    // Compare the two exact AppID sets. The globally common DLC already
    // belongs to both; a DLC shared only by A and B must also cancel out.
    fn dlc_changes(&self, lender: SteamId) -> Option<DlcChanges<'_>> {
        if !self.complete {
            return None;
        }
        let selected = self.copies.iter().find(|copy| copy.owner == lender)?.extra_index();
        let PreferredCopyState::Owner(preferred) = self.preferred else {
            return None;
        };
        let current = self.copies.iter().find(|copy| copy.owner == preferred)?.extra_index();
        let gained = selected.iter().filter_map(|(&app, &name)| {
            (!current.contains_key(&app)).then_some((app, name))
        }).collect();
        let lost = current.iter().filter_map(|(&app, &name)| {
            (!selected.contains_key(&app)).then_some((app, name))
        }).collect();
        Some(DlcChanges { gained, lost })
    }

    fn difference(&self, lender: SteamId) -> Option<(usize, usize)> {
        self.dlc_changes(lender).map(|changes| changes.counts())
    }

    fn confirms_readback(&self, current: &Self, lender: SteamId) -> bool {
        self.scope.is_some()
            && self.scope == current.scope
            && self.launch_epoch == current.launch_epoch
            && self.key == current.key
            && self.family == current.family
            && self.roster == current.roster
            && self.copies == current.copies
            && self.common == current.common
            && self.complete == current.complete
            && current.preferred == PreferredCopyState::Owner(lender)
            && self.target(lender).is_some()
    }

    fn target(&self, lender: SteamId) -> Option<Target> {
        let selectable = match self.preferred {
            PreferredCopyState::Absent => true,
            PreferredCopyState::Owner(current) => current != lender,
            PreferredCopyState::Unverified => false,
        };
        (lender != 0 && selectable && self.copies.iter().any(|c| c.owner == lender))
            .then_some(Target { key: self.key, family: self.family, lender })
    }

    /// Changing the copy used for borrowing requires a fresh, exact usage
    /// report for the selected owner. Losing the report is not a release.
    fn review_target(&self, lender: SteamId) -> Option<Target> {
        let target = self.target(lender)?;
        if self.has_personal_copy() {
            // This remains a metadata preference, not a substitute for the
            // required personal copy or a way to clear its proven block.
            return (self.copy_use(self.key.0) != CopyUse::InUse).then_some(target);
        }
        (self.copy_use(lender) == CopyUse::NotInUseByOther).then_some(target)
    }
}

#[derive(Clone)]
struct CopyFocus {
    owner: SteamId,
    key: Key,
    family: u64,
    scope: Option<family::FamilyGuardScope>,
    launch_epoch: Option<u64>,
    roster: Vec<(SteamId, i32, u64)>,
}

impl CopyFocus {
    fn new(owner: SteamId, book: &Catalog) -> Self {
        Self { owner, key: book.key, family: book.family, scope: book.scope.clone(),
            launch_epoch: book.launch_epoch, roster: book.roster.clone() }
    }

    fn retained_by(&self, book: &Catalog) -> bool {
        self.key == book.key && self.family == book.family && self.scope == book.scope
            && self.launch_epoch == book.launch_epoch && self.roster == book.roster
            && book.copies.iter().any(|copy| copy.owner == self.owner)
    }
}

fn owner_row_id(key: Key, owner: SteamId) -> Id {
    Id::unique(("family-owner", key, owner))
}

fn refresh_row_id(key: Key) -> Id {
    Id::unique(("family-refresh", key))
}

fn recheck_row_id(key: Key) -> Id {
    Id::unique(("family-recheck", key))
}

// Status text has no action ID, even if the catalogue retains that owner or
// a separate DLC paging button is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerRow {
    Preferred,
    Unavailable,
    Select(Target),
}

impl OwnerRow {
    fn project(book: &Catalog, owner: SteamId) -> Self {
        match book.preferred {
            PreferredCopyState::Owner(preferred) if preferred == owner => Self::Preferred,
            PreferredCopyState::Unverified => Self::Unavailable,
            PreferredCopyState::Absent | PreferredCopyState::Owner(_) => {
                if let Some(target) = book.review_target(owner) {
                    Self::Select(target)
                } else {
                    Self::Unavailable
                }
            }
        }
    }

    fn description(self, label: &str) -> Option<String> {
        let status = match self {
            Self::Preferred => t!("PREFERRED COPY"),
            Self::Unavailable => t!("Unavailable"),
            Self::Select(_) => return None,
        };
        Some(format!("{label} · {status}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OwnerHit {
    owner: SteamId,
    rect: Rect,
}

struct ChooserPaint {
    key: Key,
    frame: u64,
    wake: Option<InputStamp>,
    viewport: egui::ViewportId,
    actions: Vec<SteamId>,
    visible: Vec<OwnerHit>,
    held: Option<OwnerHit>,
}

impl ChooserPaint {
    fn focused_owner(&self, key: Key, current: Option<Id>) -> bool {
        self.key == key && self.actions.iter()
            .any(|owner| current == Some(owner_row_id(key, *owner)))
    }

    fn follows(&self, key: Key, frame: u64, wake: Option<InputStamp>, viewport: egui::ViewportId) -> bool {
        self.key == key && self.wake == wake && self.viewport == viewport
            && self.frame.checked_add(1) == Some(frame)
    }
}

fn chooser_actions(book: &Catalog) -> Vec<SteamId> {
    book.copies.iter().filter_map(|copy| match OwnerRow::project(book, copy.owner) {
        OwnerRow::Select(target) => Some(target.lender),
        _ => None,
    }).collect()
}

fn chooser_return(
    book: &Catalog,
    actions: &[SteamId],
    prior: Option<&ChooserPaint>,
    current: Option<Id>,
    hint: Option<&CopyFocus>,
    review_disappeared: bool,
) -> Option<Id> {
    let fallback = || actions.first().map_or_else(
        || refresh_row_id(book.key), |owner| owner_row_id(book.key, *owner));
    if let Some(hint) = hint {
        return Some(if !hint.retained_by(book) {
            refresh_row_id(book.key)
        } else if actions.contains(&hint.owner) {
            owner_row_id(book.key, hint.owner)
        } else {
            fallback()
        });
    }
    if review_disappeared {
        return Some(refresh_row_id(book.key));
    }
    let was_owner = book.copies.iter().any(|copy| current == Some(owner_row_id(book.key, copy.owner)))
        || prior.is_some_and(|paint| paint.focused_owner(book.key, current));
    (was_owner && !actions.iter().any(|owner| current == Some(owner_row_id(book.key, *owner))))
        .then(fallback)
}

#[derive(Default)]
struct OwnerPointer {
    down: Option<egui::Pos2>,
    up: Option<egui::Pos2>,
    held: bool,
    valid: bool,
}

impl OwnerPointer {
    fn from_events(events: &[egui::Event], held_before: bool) -> Self {
        use egui::{Event, PointerButton};
        let projection = super::super::input::primary_projection(events, held_before);
        let mut result = Self { held: projection.held_after, valid: projection.retired.is_none(), ..Default::default() };
        for event in events {
            if let Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } = event {
                if *pressed { result.down = Some(*pos); } else { result.up = Some(*pos); }
            }
        }
        result
    }

    fn resolve(&self, row: OwnerHit, prior: Option<&ChooserPaint>, down_on_row: bool) -> (bool, bool) {
        let Some(prior) = prior.filter(|paint| self.valid && paint.visible.contains(&row)) else {
            return (false, false);
        };
        let bound = match self.down {
            Some(pos) => prior.held.is_none() && row.rect.contains(pos),
            None => prior.held == Some(row),
        };
        let released = bound && self.up.is_some_and(|pos| row.rect.contains(pos));
        let held = bound && self.held && self.up.is_none() && down_on_row;
        (released, held)
    }
}

#[derive(Clone, Copy)]
struct Review {
    lender: SteamId,
    difference: Option<(usize, usize)>,
    difference_page: usize,
    frame: u64,
    seen: u64,
    wake: Option<InputStamp>,
    // Exact previously visible Cancel/Confirm geometry and contact. A
    // scroll/reflow/scale transition may retain the review but not its input.
    buttons: Option<BlockButtons>,
}

#[derive(Default)]
pub(super) struct Panel {
    catalog: Option<Catalog>,
    dlc_pages: std::collections::BTreeMap<SteamId, usize>,
    review: Option<Review>,
    return_focus: Option<CopyFocus>,
    chooser_paint: Option<ChooserPaint>,
    // Event-driven replacement precedes the next paint. A previously queued
    // A/touch release must not arm the new rows on that first pass.
    retired_input: bool,
    pending: Option<(u64, Target)>,
    pending_catalog: Option<Catalog>,
    // An acknowledged request is not a read-back. The owner and family may
    // change between event delivery and the next visible pass.
    accepted: Option<(Target, Catalog, Instant)>,
    loading: bool,
    waiting_since: Option<Instant>,
    // A cached client snapshot alone cannot prove that this visit has seen
    // a report for the active connection (e.g. after the local slot picker).
    fresh_for: Option<SteamId>,
    fresh_family: Option<u64>,
    connection: Option<std::sync::Weak<()>>,
    // Locally issued writes that were superseded by a newer read or
    // connection. An exact delayed receipt must invalidate only its own
    // current family's app, even if the review is not presently visible.
    superseded: std::collections::BTreeMap<u64, Target>,
    // Pending writes can outlive their page. Only a full family snapshot
    // resolves ambiguous failures, including those received while away.
    unverified: std::collections::BTreeSet<Key>,
    recheck: Option<RecheckState>,
    notice: Option<&'static str>,
}

impl Panel {
    fn fresh(&self, key: Key) -> bool {
        self.fresh_for == Some(key.0) && !self.unverified.contains(&key)
    }

    // An in-flight preference for a different game does not make this game's
    // independently proven sole-copy readout stale. Do not enable any actions.
    fn sole_during_other_preference(&self, key: Key, sole: Option<SoleCopyReadout>) -> Option<SoleCopyReadout> {
        let (_, target) = self.pending?;
        (self.fresh(key) && !self.loading && self.fresh_family == Some(target.family)
            && target.key.0 == key.0 && target.key.1 != key.1)
            .then_some(sole).flatten()
    }

    fn notice_for(&self, key: Key) -> Option<&'static str> {
        if self.pending.is_some() || self.loading || self.accepted.as_ref().is_some_and(|(target, _, _)| target.key == key) {
            return None;
        }
        self.notice.or_else(|| {
            self.unverified
                .contains(&key)
                .then(|| t!("Could not verify the change. Refresh family copies to check your preference."))
        })
    }

    fn effective_notice(&self, state: &State, key: Key, demo: bool, exiting: bool) -> Option<&'static str> {
        if !demo && !exiting && identity::viewer(state) == Some(key.0) && !state.online() {
            return Some(t!("Family sharing cannot be checked offline."));
        }
        if self.pending.is_some()
            || self.loading
            || self.accepted.as_ref().is_some_and(|(target, _, _)| target.key == key)
        {
            return None;
        }
        self.notice_for(key).or_else(|| {
            (!demo && !exiting && identity::viewer(state) == Some(key.0))
                .then(|| {
                    missing_data_notice(state, key.0).or_else(|| {
                        panel_family(state, key)
                            .is_some_and(|(_, group)| {
                                group.preferred_copy_state(key.1) == PreferredCopyState::Unverified
                            })
                            .then(|| {
                                t!("Could not verify the change. Refresh family copies to check your preference.")
                            })
                    })
                })
                .flatten()
        })
    }

    fn live_recheck_offer(&self, state: &State, key: Key, enabled: bool) -> Option<family::FamilyRecheckOffer> {
        if !enabled
            || !self.fresh(key)
            || self.review.is_some()
            || self.loading
            || self.pending.is_some()
            || !family::verified_family(state).is_some_and(|(_, group)| self.fresh_family == Some(group.id))
        {
            return None;
        }
        recheck_offer(state, key.1)
    }

    fn poll_recheck_at(
        &mut self,
        state: &State,
        live_offer: Option<&family::FamilyRecheckOffer>,
        now: Instant,
    ) -> bool {
        poll_recheck_slot(&mut self.recheck, state, live_offer, now)
    }

    fn start_recheck(
        &mut self,
        offer: family::FamilyRecheckOffer,
        receipt: Option<(
            family::FamilyRecheckLease,
            tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>,
        )>,
        now: Instant,
    ) {
        self.recheck = Some(RecheckState::start(offer, receipt, now));
    }

    pub(super) fn summary(&self, state: &State, app: AppId) -> String {
        // State retains the last group on disconnect. Do not show an old
        // lender's name between a reconnect or family mutation and its reload.
        if state.online() && !self.fresh((state.steam_id, app)) {
            return identity::current(state).unwrap_or_default();
        }
        if matches!(family::copy_source(state, app),
            family::CopySource::Sole(_) | family::CopySource::Multiple | family::CopySource::Preferred(_))
            && family::copy_occupancy(state, app).is_none()
        {
            // A fresh catalogue may precede its first running-app observation;
            // an older negative observation may also outlive its display window.
            // Neither is a current named claim, and neither changes launch admission.
            let who = identity::current(state).unwrap_or_default();
            return format!("{who}\n{}", t!("Copy use not verified"));
        }
        identity::family_note(state, app)
    }

    // A receipt or first paint at this boundary can retire the request. The
    // paint that brings the editor rows back must not reuse the waiting-frame
    // A/touch batch, even if the old focus ID happens to match a new row.
    fn expire_if_due(&mut self, now: Instant) -> bool {
        if self.waiting_since.is_some_and(|start| now.saturating_duration_since(start) >= FAMILY_REPLY_TIMEOUT) {
            self.expire();
            true
        } else {
            false
        }
    }

    fn expire(&mut self) {
        if let Some((request, target)) = self.pending.take() {
            self.superseded.insert(request, target);
            self.pending_catalog = None;
            // A write can time out while a different game is open.
            self.waiting_since = None;
            self.unverified.insert(target.key);
            self.clear_view();
        } else {
            // A read covers the whole family.
            *self = Self {
                connection: self.connection.take(),
                superseded: std::mem::take(&mut self.superseded),
                unverified: std::mem::take(&mut self.unverified),
                notice: Some(t!("No response. Refresh family copies before trying again.")),
                ..Default::default()
            };
        }
    }

    fn retire_pending(&mut self) {
        if let Some((request, target)) = self.pending.take() {
            self.superseded.insert(request, target);
            self.unverified.insert(target.key);
        }
        self.pending_catalog = None;
    }

    fn begin_reload(&mut self) {
        self.retire_pending();
        *self = Self {
            connection: self.connection.take(),
            superseded: std::mem::take(&mut self.superseded),
            unverified: std::mem::take(&mut self.unverified),
            loading: true, waiting_since: Some(Instant::now()),
            ..Default::default()
        };
    }

    fn revisit(&mut self, enabled: bool, frame: u64, wake: Option<InputStamp>) -> bool {
        if let Some(r) = &mut self.review {
            if !enabled || r.wake != wake || frame < r.seen || frame > r.seen.saturating_add(1) {
                self.return_focus = self.catalog.as_ref().map(|book| CopyFocus::new(r.lender, book));
                self.review = None;
                return true;
            } else {
                r.seen = frame;
            }
        }
        false
    }

    // Roster can change while the card remains visible. Do not leave the old
    // review armed or show its confirmation until the next input.
    fn refresh_roster(&mut self, state: &State) -> bool {
        let Some(book) = &self.catalog else { return false; };
        let key = book.key;
        if book.launch_epoch == Some(state.launch_epoch)
            && book.authority.as_ref().is_some_and(|authority| authority.get(state).is_some())
            && panel_family(state, key).is_some_and(|(_, family)| {
                Catalog::roster(family) == book.roster
                    && family.preferred_copy_state(key.1) == book.preferred
            })
        {
            return false;
        }
        let previous = self.review.take();
        let live=Catalog::read(state,key);
        self.return_focus = previous.map(|r| CopyFocus::new(r.lender, book))
            .or_else(|| self.return_focus.take())
            .filter(|focus| live.as_ref().is_some_and(|current| focus.retained_by(current)));
        self.catalog=live;
        self.dlc_pages.clear();
        if previous.is_some() {
            self.notice = Some(t!("Family details changed. Review the copies again."));
        }
        true
    }

    // Refresh in place for a reused card. If an armed review showed a
    // different report, retire it, refocus its row and require a new selection.
    fn replace_occupancy(&mut self, live: Option<&CopyOccupancy>) -> bool {
        if !self.catalog.as_mut().is_some_and(|book| book.replace_occupancy(live)) {
            return false;
        }
        if let Some(previous) = self.review.take() {
            self.return_focus = self.catalog.as_ref().map(|book| CopyFocus::new(previous.lender, book));
            self.notice = Some(t!("Family copy use changed. Review the copies again."));
        }
        // A new observation also retires a press on a still-visible chooser
        // row, even if no confirmation had yet been opened.
        true
    }

    #[cfg(test)]
    fn refresh_occupancy(&mut self, state: &State) -> bool {
        let live = self.catalog.as_ref().and_then(|book| family::copy_occupancy(state, book.key.1));
        self.replace_occupancy(live.as_ref())
    }

    fn select(&mut self, lender: SteamId, frame: u64, wake: Option<InputStamp>) {
        if self.pending.is_none()
            && !self.loading
            && self.catalog.as_ref().is_some_and(|c| self.fresh(c.key) && c.review_target(lender).is_some())
        {
            let difference = self.catalog.as_ref().and_then(|book| book.difference(lender));
            self.review = Some(Review { lender, difference, difference_page: 0, frame, seen: frame, wake, buttons: None });
            self.recheck = None;
            self.notice = None;
        }
    }

    // A matching row in a later frame is still not proof that its DLC, owner
    // set, preferred lender, or copy use stayed the same. Re-read at the final action.
    fn confirm(&mut self, live: Option<&Catalog>, frame: u64, wake: Option<InputStamp>) -> Option<(u64, Target)> {
        let review = self.review.take()?;
        if self.pending.is_some()
            || self.loading
            || live.is_none_or(|c| !self.fresh(c.key))
            || frame <= review.frame
            // re-check continuity at the irreversible action too, even if a
            // caller has not observed every layout frame in revisit().
            || frame < review.seen || frame > review.seen.saturating_add(1)
            || wake != review.wake
            || live != self.catalog.as_ref()
        {
            return None;
        }
        let target = live?.review_target(review.lender)?;
        let request = (NEXT.fetch_add(1, Ordering::Relaxed), target);
        self.pending = Some(request);
        self.pending_catalog = live.cloned();
        self.waiting_since = Some(Instant::now());
        Some(request)
    }

    fn receipt(&mut self, request: u64, target: Target) -> bool {
        if self.pending != Some((request, target)) {
            return false;
        }
        // The panel may have been hidden for the whole timeout.
        if self.expire_if_due(Instant::now()) {
            return false;
        }
        self.pending = None;
        self.waiting_since = None;
        true
    }

    fn verify_accepted(&mut self, key: Key, live: Option<&Catalog>) {
        let Some((target, before, started)) = self.accepted.take_if(|entry| entry.0.key == key) else {
            return;
        };
        if started.elapsed() < Duration::from_secs(30)
            && live.is_some_and(|book| before.confirms_readback(book, target.lender))
        {
            self.unverified.remove(&key);
            self.notice = Some(t!("Preferred copy updated."));
        } else {
            self.unverified.insert(key);
        }
    }

    pub(super) fn clear_view(&mut self) {
        // The last paint is only a focus-retirement hint until show takes it;
        // retired_input prevents it from issuing a gesture to the next view.
        self.retired_input = true;
        self.catalog = None;
        self.dlc_pages.clear();
        self.return_focus = None;
        self.review = None;
        self.recheck = None;
        self.notice = None;
    }
}

impl ManageState {
    pub(in crate::bigpicture) fn dismiss_family(&mut self) {
        self.family_block_sheet = None;
        self.family_details = None;
        self.family_copy.clear_view();
    }

    pub(in crate::bigpicture) fn family_event(&mut self, event: &Event, me: SteamId) {
        let panel = &mut self.family_copy;
        match event {
            Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
            | Event::LoggedOut { .. }
            | Event::LoggedIn { .. }
            | Event::LoginFailed(_)
            | Event::Connecting
            | Event::ConnectionError { .. }
            | Event::LoginCancelled => {
                self.family_block_sheet = None;
                self.family_details = None;
                *panel = Panel::default();
            }
            Event::LaunchEpoch { owner, .. } if me == 0 || *owner == me => {
                // Rotating the session epoch invalidates the family index,
                // running reports, in-flight requests, and any open sheet.
                panel.retire_pending();
                self.family_block_sheet = None;
                self.family_details = None;
                *panel = Panel {
                    superseded: std::mem::take(&mut panel.superseded),
                    retired_input: true,
                    ..Default::default()
                };
            }
            Event::InventoryAccess { owner, key } if me != 0 && *owner == me => {
                let next = std::sync::Arc::downgrade(key);
                if panel.connection.as_ref().is_some_and(|prior| !prior.ptr_eq(&next)) {
                    // Same numeric user is not the same live grant. Do not
                    // carry old review/input or success into the replacement.
                    panel.retire_pending();
                    self.family_block_sheet = None;
                    self.family_details = None;
                    *panel = Panel {
                        connection: Some(next),
                        superseded: std::mem::take(&mut panel.superseded),
                        ..Default::default()
                    };
                } else {
                    panel.connection = Some(next);
                }
            }
            Event::FamilyAction(Ok(action)) if me != 0 && !matches!(action, model::FamilyActionDone::InviteResent) => {
                // The client schedules a reload after a successful family mutation.
                // Do not confirm a selection from the pre-mutation list or keep
                // a pre-mutation occupancy sheet open.
                self.family_block_sheet = None;
                if matches!(action, model::FamilyActionDone::Left | model::FamilyActionDone::Deleted) {
                    self.family_details = None;
                }
                panel.begin_reload();
            }
            Event::Family { steam_id, result } if me != 0 && me == *steam_id => {
                let reviewing = panel.review.is_some();
                let shared_missing = result
                    .as_ref()
                    .ok()
                    .and_then(|status| status.family.as_ref())
                    .is_some_and(|group| !group.shared_available);
                // An authoritative replacement always retires the review.
                // Restore only its exact still-present owner in the same
                // catalogue domain; this is a focus hint, never a new review.
                let details=self.family_details;
                let return_owner = panel.catalog.as_ref().and_then(|book| {
                    let focus = panel.review.map(|r| CopyFocus::new(r.lender, book))
                        .or_else(|| panel.return_focus.clone())?;
                    if !focus.retained_by(book) { return None; }
                    let status = result.as_ref().ok()?;
                    let group = status.family.as_ref()?;
                    (details == Some(book.key)
                        && group.shared_available
                        && family::status_matches_viewer(me,status)
                        && group.id == book.family && Catalog::roster(group) == book.roster
                        && group.preferred_copy_state(book.key.1) != PreferredCopyState::Unverified
                        && group.copies(book.key.1,book.key.0).contains(&focus.owner))
                        .then_some(focus)
                });
                panel.clear_view();
                panel.return_focus = return_owner;
                panel.loading = false;
                // A replacement authoritative catalog invalidates an in-flight review
                // even if the numeric family and lender happen to be unchanged.
                panel.retire_pending();
                panel.accepted = None;
                panel.waiting_since = None;
                if let Ok(status) = result {
                    if let Some(group) = status.family.as_ref() {
                        if group.shared_available {
                            // Only clear apps whose preference was actually verified by this
                            // response; never collapse a failed preference RPC or contradictory
                            // app record into verified absence.
                            panel.unverified.retain(|&(owner, app_id)| {
                                owner != me
                                    || !group.preferred_lenders_verified()
                                    || (group.shared.iter().any(|s| s.app_id == app_id && !s.excluded)
                                        && group.preferred_copy_state(app_id)
                                            == PreferredCopyState::Unverified)
                            });
                            for shared in &group.shared {
                                if shared.app_id != 0
                                    && group.copies(shared.app_id, me).len() >= 2
                                    && group.preferred_copy_state(shared.app_id)
                                        == PreferredCopyState::Unverified
                                {
                                    panel.unverified.insert((me, shared.app_id));
                                }
                            }
                        }
                    } else {
                        panel.unverified.retain(|&(owner, _)| owner != me);
                    }
                }
                panel.fresh_for = (result.is_ok() && !shared_missing).then_some(me);
                panel.fresh_family = (!shared_missing)
                    .then(|| result.as_ref().ok().and_then(|status| status.family.as_ref())
                        .map(|family| family.id).filter(|id| *id != 0))
                    .flatten();
                if result.is_err() {
                    panel.notice = Some(t!("Unable to load family copies. Try again."));
                } else if shared_missing {
                    panel.notice = Some(t!("Could not load the family library."));
                } else if reviewing && !details.is_some_and(|key| panel.unverified.contains(&key)) {
                    panel.notice = Some(t!("Family details changed. Review the copies again."));
                }
            }
            Event::PreferredCopyChanged { request_id, steam_id, family_id, app_id, lender, result }
                if me != 0 && me == *steam_id =>
            {
                let key = (me, *app_id);
                let target = Target { key, family: *family_id, lender: *lender };
                // A known local ID has an exact immutable target. A reply
                // naming another app/family/lender is not an unknown desktop
                // mutation and cannot fence that other game's current view.
                if panel.pending.is_some_and(|(request, known)| request == *request_id && known != target)
                    || panel.superseded.get(request_id).is_some_and(|known| *known != target)
                {
                    return;
                }
                let started = panel.waiting_since;
                let matched = panel.receipt(*request_id, target);
                // Retired local request IDs are independent of the open
                // details page. A reply can land after a refresh or rotation,
                // invalidate that app's observed preference, and must never
                // resolve a different current request.
                if !matched && panel.superseded.get(request_id) == Some(&target) {
                    panel.superseded.remove(request_id);
                    if panel.fresh_for == Some(me) && panel.fresh_family == Some(*family_id) {
                        panel.unverified.insert(key);
                        if panel.accepted.as_ref().is_some_and(|entry| entry.0.key == key) {
                            panel.accepted = None;
                        }
                    }
                }
                // Steam rejection and transport failure arrive as the same
                // error. Never claim we know the saved copy after either.
                if matched {
                    let book = panel.pending_catalog.take();
                    panel.unverified.insert(key);
                    if result.is_ok() {
                        panel.accepted = book.zip(started).map(|(book, started)| (target, book, started));
                    }
                }
                // State::apply also accepts desktop changes. Never leave a stale
                // selection armed, or treat an unrelated reply as our success.
                if self.family_details == Some(key)
                    && panel.catalog.as_ref().is_none_or(|book| book.family == *family_id)
                    && (matched || result.is_ok())
                {
                    if !matched && *request_id >= (1 << 63) {
                        panel.unverified.insert(key);
                    }
                    panel.clear_view();
                    // No success text until verify_accepted re-reads the live scope and catalog.
                }
            }
            _ => {}
        }
    }
}

impl BigPicture {
    pub(in crate::bigpicture) fn cancel_family_review(&mut self) -> bool {
        let Page::GameManage(app) = self.page() else { return false };
        if let Some(sheet) = self.manage.family_block_sheet.as_mut()
            && sheet.key.1 == app && sheet.visit == self.page_since.to_bits()
        {
            // B is a dismissal, not a page pop or an activation of the opener.
            sheet.closing = true;
            sheet.open_chooser = false;
            self.focus.pause_frame();
            return true;
        }
        let Some(key) = self.manage.family_details.filter(|k| k.1 == app) else { return false };
        if let Some(r) = self.manage.family_copy.review.take() {
            // A pointer cancellation occurs while owner rows are absent.
            // Request the restored row only when the layout registers it again.
            let panel = &mut self.manage.family_copy;
            panel.return_focus = panel.catalog.as_ref().map(|book| CopyFocus::new(r.lender, book));
            // Focus::begin runs after controller B. Fence the first restored
            // paint, including Refresh, even if focus.moved is reset there.
            panel.retired_input = true;
            self.focus.current = Some(Id::unique(("family-source", key)));
        } else if self.focus.current == Some(Id::unique(("family-source", key)))
            || self.focus.current == Some(refresh_row_id(key))
            || self.focus.current == Some(recheck_row_id(key))
            || self.manage.family_copy.catalog.as_ref().is_some_and(|book| {
                book.key == key && book.copies.iter().any(|c| {
                    self.focus.current == Some(owner_row_id(key, c.owner))
                        || self.focus.current == Some(Id::unique(("family-dlc", key, c.owner)))
                })
            })
            || self.manage.family_copy.chooser_paint.as_ref()
                .is_some_and(|paint| paint.focused_owner(key, self.focus.current))
        {
            self.manage.dismiss_family();
            self.focus.current = Some(Id::unique(("family-source", key)));
        } else {
            return false;
        }
        self.focus.moved = true;
        true
    }
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, left: f32, width: f32, text: &str) {
    let color = if f.is_steam_skin() {
        crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect()));
    let galley = family_note_galley(&p, text, w::font(19.0 * f.s), color, width);
    *y = paint::line_galley(&p, pos2(left, *y), Align2::LEFT_TOP, text, galley, color)
        .bottom() + 12.0 * f.s;
}

fn family_note_galley(p: &egui::Painter, text: &str, font: egui::FontId,
    color: egui::Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

// Hover can move Focus::current inside item() without setting Focus::moved.
// A gamepad press intended for the previous row must not become Confirm.
fn deliberate_confirm(activated: bool, moved: bool, already_focused: bool, clicked: bool) -> bool {
    activated && !moved && (already_focused || clicked)
}

// Both existing action painters elide one-line captions. Keep their actual
// button and focus identity, but display full localized text before a narrow
// row rather than relying on an ellipsized name, warning, or page counter.
fn family_row_overflow(width:f32,s:f32,label_width:f32,value_width:f32)->bool {
    let value_slot=if value_width>0.0 {width*0.30}else{0.0};
    value_width>value_slot || label_width> (width-65.0*s-value_slot).max(1.0)
}

#[allow(clippy::too_many_arguments)]
fn family_action_row(bp:&mut BigPicture,ui:&Ui,f:&Frame,y:&mut f32,left:f32,width:f32,
    id:Id,icon:&str,label:&str,value:&str,short:&str,selected:bool)->super::super::focus::Hit{
    action_with_geometry(bp, ui, f, y, left, width, id, icon, label, value, short, selected).hit
}

struct ActionPaint {
    hit: super::super::focus::Hit,
    visible: Option<Rect>,
    painted: Option<Rect>,
}

#[allow(clippy::too_many_arguments)]
fn action_with_geometry(bp:&mut BigPicture,ui:&Ui,f:&Frame,y:&mut f32,left:f32,width:f32,
    id:Id,icon:&str,label:&str,value:&str,short:&str,selected:bool)
    -> ActionPaint {
    let label_width = |caption| paint::text_width(ui.painter(), caption, w::font_semibold(21.0 * f.s));
    let value_font = if f.is_steam_skin() { w::font(15.0 * f.s) } else { w::font_medium(18.0 * f.s) };
    let value_width = paint::text_width(ui.painter(), value, value_font);
    let overflow = family_row_overflow(width, f.s, label_width(label), value_width);
    let full_label = if value.is_empty() { label.to_owned() } else { format!("{label} · {value}") };
    let (label, value) = if overflow {
        let full = if value.is_empty() { label.to_owned() } else { format!("{label} · {value}") };
        note(ui, f, y, left, width, &full);
        // Keep the short identity and the action together if both fit; when
        // squeezed, prioritize the identity and leave the action in the note.
        let action = if family_row_overflow(width, f.s, label_width(short), value_width) { "" } else { value };
        (short, action)
    } else {
        (label, value)
    };
    let height=(58.0*f.s).max(paint::MIN_HIT_TARGET_PX);
    let rect=Rect::from_min_size(pos2(left,*y),vec2(width,height));
    let mut hit=super::steam_or_aurora_row(bp,ui,f,id,rect,icon,label,value,selected,false);
    *y+=height+8.0*f.s;
    let clip=f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    // A registered sliver is reveal-only. Do not record an actionable
    // geometry witness if the real response is smaller or belongs to a
    // discarded pass; the next A or pointer contact must be independent.
    let painted = rect.is_finite() && rect.is_positive() && ui.is_enabled() && ui.is_visible()
        && rect.width() + 0.01 >= paint::MIN_HIT_TARGET_PX && rect.height() + 0.01 >= paint::MIN_HIT_TARGET_PX
        && clip.contains_rect(rect) && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let visible = painted && hit.response.as_ref().is_some_and(|response| response.enabled()
            && response.rect == rect && response.interact_rect == rect);
    if overflow {
        hit.response = hit.response.take().map(|response| {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, visible, full_label.as_str()));
            response.on_hover_text(full_label.as_str())
        });
    }
    hit.activated &= visible;
    ActionPaint { hit, visible: visible.then_some(rect), painted: painted.then_some(rect) }
}

fn copy_use_note(copy_use: CopyUse) -> &'static str {
    match copy_use {
        CopyUse::InUse => t!("In use by another family member"),
        CopyUse::NotInUseByOther => t!("Not in use by another family member"),
        CopyUse::Unknown => t!("Copy use not verified"),
    }
}

fn copy_use_detail(state: &State, book: &Catalog, owner: SteamId) -> String {
    let status = copy_use_note(book.copy_use(owner));
    // A preferred owner and the viewer are independent facts. Identify the
    // viewer's own row, not the preferred row, even if its use is unknown.
    let status = if owner == book.key.0 {
        format!("{} · {status}", t!("You"))
    } else {
        status.to_owned()
    };
    if let Some(player) = book.occupancy.as_ref().and_then(|pool| pool.reported_holder(owner)) {
        let playing = t!("{member} is currently playing this game.", member = identity::label(state, player));
        format!("{status} · {playing}")
    } else {
        status
    }
}

struct VisibleCopyReport {
    pool: CopyOccupancy,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoleCopyRole {
    Personal,
    Borrowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SoleCopyReadout {
    role: SoleCopyRole,
    usage: CopyUse,
}

impl SoleCopyReadout {
    fn text(self) -> String {
        let role = match self.role {
            SoleCopyRole::Personal => t!("You"),
            SoleCopyRole::Borrowed => t!("Borrowed"),
        };
        format!("{role} · {}", copy_use_note(self.usage))
    }

    fn wait_for_availability(self) -> bool {
        self.role == SoleCopyRole::Borrowed && self.usage == CopyUse::InUse
    }
}

#[derive(Default)]
struct VisibleCopies {
    report: Option<VisibleCopyReport>,
    sole: Option<SoleCopyReadout>,
}

// The single-copy readout is independent of the multi-copy preference editor.
// Catalogue ownership and a current usage report are separate; a missing or
// expired observation is Unknown, not free. Nothing here grants a launch.
fn visible_copies(state: &State, key: Key) -> VisibleCopies {
    if identity::viewer(state) != Some(key.0)
        || !state.online()
        || !family::family_guard_scope(state).is_some_and(|scope| scope.has_connection_identity())
    {
        return VisibleCopies::default();
    }
    let observed_at = Instant::now();
    let report = family::copy_occupancy_with_lifetime(state, key.1)
        .and_then(|(pool, remaining)| {
            let deadline = observed_at.checked_add(remaining)?;
            Some(VisibleCopyReport { pool, deadline })
        });
    let status = family::inspect(state, key.1);
    let sole = match status.source {
        family::CopySource::Sole(owner) => {
            let role = if owner == key.0 && status.is_owned_by_viewer() {
                Some(SoleCopyRole::Personal)
            } else if owner != key.0 && status.is_borrowed() {
                Some(SoleCopyRole::Borrowed)
            } else {
                None
            };
            role.map(|role| SoleCopyReadout {
                role,
                usage: report.as_ref()
                    .filter(|report| report.pool.matches_owners(&[owner]))
                    .map_or(CopyUse::Unknown, |report| report.pool.copy_use(owner)),
            })
        }
        _ => None,
    };
    VisibleCopies { report, sole }
}

// The sheet is a read-only projection, never a launch or preference grant.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BlockWitness {
    authority: family::ScopedValue<()>,
    epoch: u64,
    owners: Vec<SteamId>,
    // The same owner pool can select a different preferred borrowing source.
    // A fresh activity report is not permission to reuse the old modal.
    preferred: Option<SteamId>,
    pool: CopyOccupancy,
}

impl BlockWitness {
    fn read(state: &State, key: Key) -> Option<(Self, Instant)> {
        use crate::builtin::library::{FamilyLaunchBlock, family_launch_block};
        let (current, deadline) = Self::current(state, key)?;
        (family_launch_block(state, key.1) == Some(FamilyLaunchBlock::AllCopiesInUse)
            && current.available() == 0).then_some((current, deadline))
    }

    fn current(state: &State, key: Key) -> Option<(Self, Instant)> {
        // A same-viewer personal receipt can arrive before Family catches up.
        // Retire just this borrowed presentation, not the existing launch gate.
        if identity::viewer(state) != Some(key.0) || !state.online()
            || state.has_current_catalog_license(key.1)
            || !family::family_guard_scope(state).is_some_and(|scope| scope.has_connection_identity())
        {
            return None;
        }
        // Use the existing live ownership and occupancy, not inferred seats
        // or a substitute copy. Keep personal copies out of this borrowed flow.
        let family::Ownership::Borrowed { owners, lender, preferred_selected } =
            family::inspect(state, key.1).ownership else {
            return None;
        };
        let observed_at = Instant::now();
        let (pool, remaining) = family::copy_occupancy_with_lifetime(state, key.1)?;
        let deadline = observed_at.checked_add(remaining)?;
        if owners.is_empty() || owners.contains(&key.0) || !pool.matches_owners(&owners) {
            return None;
        }
        let preferred = if preferred_selected { Some(lender.filter(|id| owners.contains(id))?) } else { None };
        Some((Self { authority: family::ScopedValue::new(state, ())?, epoch: state.launch_epoch,
            owners, preferred, pool }, deadline))
    }

    /// A missing activity report does not revoke a still-current catalogue.
    /// Never carry the old occupancy into that gap or cross a scope change.
    fn same_copy_context(&self, state: &State, key: Key) -> bool {
        self.epoch == state.launch_epoch && self.authority.get(state).is_some()
            && identity::viewer(state) == Some(key.0)
            && !state.has_current_catalog_license(key.1)
            && matches!(
                family::inspect(state, key.1).ownership,
                family::Ownership::Borrowed { owners, lender, preferred_selected }
                    if owners == self.owners
                        && preferred_selected == self.preferred.is_some()
                        && (!preferred_selected || lender == self.preferred)
            )
    }

    fn available(&self) -> usize {
        self.owners.len().saturating_sub(self.pool.in_use_by_others())
    }

    fn can_review(&self, state: &State, key: Key) -> bool {
        self.available() != 0 && self.owners.len() > 1
            && Catalog::read(state, key).is_some_and(|book| !chooser_actions(&book).is_empty())
    }

    fn owner_lines(&self, state: &State) -> Vec<String> {
        self.owners.iter().map(|&owner| {
            let member = identity::label(state, owner);
            let mut line = format!("{member} · {}", copy_use_note(self.pool.copy_use(owner)));
            if self.preferred == Some(owner) {
                line.push_str(&format!(" · {}", t!("PREFERRED COPY")));
            }
            // Occupation of the pool alone cannot attribute a player to a
            // particular owner. Only the report's exact pair names a holder.
            if let Some(holder) = self.pool.reported_holder(owner) {
                line.push_str(&format!("\n{}", t!("{member} is currently playing this game.",
                    member = identity::label(state, holder))));
            }
            line
        }).collect()
    }

    fn presentation(&self, state: &State, key: Key) -> (&'static str, Vec<String>, bool) {
        use crate::builtin::library::{FamilyLaunchBlock, family_launch_block};
        let title = match family_launch_block(state, key.1) {
            Some(FamilyLaunchBlock::AllCopiesInUse) if self.owners.len() == 1 => t!("Borrowed copy in use"),
            Some(FamilyLaunchBlock::AllCopiesInUse) => t!("All family copies in use"),
            Some(FamilyLaunchBlock::PreferredLenderBusy) => t!("Preferred copy in use"),
            None if self.owners.iter().any(|&owner| self.pool.copy_use(owner) == CopyUse::Unknown) =>
                t!("Copy availability unknown"),
            None => t!("Steam Family"),
        };
        let mut lines = vec![t!("Copies not in use by other family members: {available} of {total}",
            available = self.available(), total = self.owners.len())];
        let can_review = self.can_review(state, key);
        if can_review {
            lines.push(t!("Review a copy not in use by another family member.").to_owned());
        } else if self.available() == 0 || self.owners.iter().any(|&owner| self.pool.copy_use(owner) == CopyUse::Unknown) {
            // Aggregate spare capacity may be true while every individual
            // unused copy remains unproved. Never imply a launch or swap.
            lines.push(wait_for_copy_note().to_owned());
        }
        lines.extend(self.owner_lines(state));
        (title, lines, can_review)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockAction { Close, Review, Recheck }

#[derive(Clone, Copy)]
struct BlockButtons {
    frame: u64,
    scale_bits: u32,
    viewport: egui::ViewportId,
    wake: Option<InputStamp>,
    close: Rect,
    review: Option<Rect>,
    held: Option<BlockAction>,
    // A scroll frame can vouch for the logical Review row, never for an input.
    scroll_only: bool,
}

impl BlockButtons {
    fn follows(self, next: Self) -> bool {
        self.frame.checked_add(1) == Some(next.frame) && self.viewport == next.viewport
            && self.wake == next.wake && self.scale_bits == next.scale_bits
            && self.close == next.close && self.review == next.review
    }

    fn prior_for(
        self, previous: Option<Self>, active: bool, same_action: bool,
        close_id: Id, focused: Option<Id>,
    ) -> (Option<Self>, Id) {
        let adjacent = previous.filter(|p| active && same_action && p.follows(self));
        let review_id = close_id.with("review");
        let fallback = if adjacent.is_some_and(|p| p.scroll_only)
            && self.review.is_some() && focused == Some(review_id)
        {
            review_id
        } else {
            close_id
        };
        (adjacent.filter(|p| !p.scroll_only), fallback)
    }

    // A covered sheet or a clipped Close is paint-only. Do not clear the
    // foreground owner's press or publish a focus target it cannot use.
    fn focus_offer(active: bool, prior: Option<Self>, close: Id, fallback: Id) -> (Option<Id>, Option<Id>) {
        if !active { return (None, None); }
        (Some(close), prior.is_none().then_some(fallback))
    }

    fn after_paint(
        mut self, active: bool, scrolling: bool, retain_review: bool,
    ) -> Option<Self> {
        if !active || (scrolling && !retain_review) {
            return None;
        }
        self.scroll_only = scrolling;
        if scrolling {
            self.held = None;
        }
        Some(self)
    }

    fn gesture(self, pointer: &OwnerPointer, action: BlockAction, down_on_row: bool) -> (bool, bool) {
        let rect = match action {
            BlockAction::Close => self.close,
            BlockAction::Review | BlockAction::Recheck => match self.review {
                Some(rect) => rect,
                None => return (false, false),
            },
        };
        let bound = match pointer.down {
            Some(pos) => self.held.is_none() && rect.contains(pos),
            None => self.held == Some(action),
        };
        let released = pointer.valid && bound && pointer.up.is_some_and(|pos| rect.contains(pos));
        let held = pointer.valid && bound && pointer.held && pointer.up.is_none() && down_on_row;
        (released, held)
    }
}

pub(super) struct BlockSheet {
    key: Key,
    visit: u64,
    opened: u64,
    witness: Option<BlockWitness>,
    awaiting_report: bool,
    recheck: Option<RecheckState>,
    closing: bool,
    open_chooser: bool,
    origin_scroll: Scroller,
    offset: f32,
    last_buttons: Option<BlockButtons>,
    last_secondary: Option<BlockAction>,
}

impl BlockSheet {
    fn open(state: &State, key: Key, visit: u64, frame: u64) -> Option<Self> {
        let (witness, _) = BlockWitness::read(state, key)?;
        Some(Self {
            key, visit, opened: frame, witness: Some(witness), awaiting_report: false,
            recheck: None, closing: false, open_chooser: false,
            origin_scroll: Scroller::default(), offset: 0.0,
            last_buttons: None, last_secondary: None,
        })
    }

    fn recheck_offer(&self, state: &State) -> Option<family::FamilyRecheckOffer> {
        self.witness.as_ref()?;
        recheck_offer(state, self.key.1)
    }

    fn secondary_action(&self, state: &State, can_review: bool) -> Option<BlockAction> {
        if can_review {
            Some(BlockAction::Review)
        } else if self.recheck_offer(state).is_some()
            && !self.recheck.as_ref().is_some_and(RecheckState::pending)
        {
            Some(BlockAction::Recheck)
        } else {
            None
        }
    }

    fn start_recheck(
        &mut self,
        offer: family::FamilyRecheckOffer,
        receipt: Option<(
            family::FamilyRecheckLease,
            tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>,
        )>,
        now: Instant,
    ) {
        self.recheck = Some(RecheckState::start(offer, receipt, now));
        self.last_buttons = None;
        self.last_secondary = None;
    }

    fn presentation(&self, state: &State) -> (&'static str, Vec<String>, bool) {
        let (title, mut lines, can_review) = if self.awaiting_report && self.witness.is_some() {
            (t!("Copy availability unknown"), vec![wait_for_copy_note().to_owned()], false)
        } else if let Some(w) = self.witness.as_ref() {
            w.presentation(state, self.key)
        } else {
            let detail = missing_data_notice(state, self.key.0)
                .unwrap_or_else(|| t!("Family details changed. Review the copies again."));
            (t!("Copy availability unknown"), vec![detail.to_owned()], false)
        };
        if let Some(check) = self.recheck.as_ref() {
            lines.push(check.feedback().to_owned());
        }
        (title, lines, can_review)
    }

    fn observe(&mut self, state: &State) -> Option<Instant> {
        self.observe_at(state, Instant::now())
    }

    fn observe_at(&mut self, state: &State, now: Instant) -> Option<Instant> {
        let presented = self.witness.as_ref()?;
        match BlockWitness::current(state, self.key) {
            Some((current, deadline))
                if current.authority == presented.authority && current.epoch == presented.epoch
                    && current.owners == presented.owners && current.preferred == presented.preferred =>
            {
                if self.awaiting_report || &current != presented {
                    // Never allow a held input from before (or during) an
                    // unknown report to trigger an action on restored evidence.
                    self.witness = Some(current);
                    self.last_buttons = None;
                    self.last_secondary = None;
                    self.offset = 0.0;
                }
                self.awaiting_report = false;
                let live = recheck_offer(state, self.key.1);
                if poll_recheck_slot(&mut self.recheck, state, live.as_ref(), now) {
                    self.last_buttons = None;
                    self.last_secondary = None;
                }
                return Some(deadline);
            }
            None if presented.same_copy_context(state, self.key) => {
                if !self.awaiting_report {
                    self.awaiting_report = true;
                    self.last_buttons = None;
                    self.last_secondary = None;
                    self.offset = 0.0;
                }
                let live = recheck_offer(state, self.key.1);
                if poll_recheck_slot(&mut self.recheck, state, live.as_ref(), now) {
                    self.last_buttons = None;
                    self.last_secondary = None;
                }
                return None;
            }
            _ => {}
        }
        // A later account/rejoin/roster replacement cannot revive this sheet.
        self.witness = None;
        self.awaiting_report = false;
        self.recheck = None;
        self.last_buttons = None;
        self.last_secondary = None;
        self.offset = 0.0;
        None
    }
}

impl BigPicture {
    pub(in crate::bigpicture) fn family_copy_panel_key(&self) -> Option<Key> {
        self.manage.family_details
    }

    pub(in crate::bigpicture) fn set_family_copy_panel(&mut self, ctx: &egui::Context,
        state: &State, key: Key, open: bool)
    {
        self.manage.dismiss_family();
        if !open || self.page() != Page::GameManage(key.1) || identity::viewer(state) != Some(key.0) {
            return;
        }
        self.manage.family_details = Some(key);
        if let Some(mut sheet) = BlockSheet::open(state, key, self.page_since.to_bits(),
            ctx.cumulative_frame_nr())
        {
            sheet.origin_scroll = *self.scroller("page");
            self.manage.family_block_sheet = Some(sheet);
            self.focus.pause_frame();
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
fn block_sheet_layout(view: Rect, s: f32, text_h: f32, review: bool) -> (Rect, Rect, Rect, Option<Rect>) {
    block_sheet_layout_measured(view, s, text_h, review, [48.0 * s; 2])
}

// Reserve Close first, and offer Review only if its actual measured label
// fits beside a real scrollable text region. A too-small viewport must not
// disable Close merely because an optional Review cannot be shown.
fn block_footer_plan(room_h: f32, body_min: f32, gap: f32, minimum: f32,
    desired: [f32; 2], review: bool) -> (f32, Option<f32>) {
    if room_h < minimum { return (0.0, None); }
    let [close, next] = desired.map(|h| h.max(minimum));
    if review && close + next + 2.0 * gap + body_min <= room_h {
        (close, Some(next))
    } else {
        (close.min((room_h - body_min - gap).max(minimum)).min(room_h), None)
    }
}

fn block_sheet_layout_measured(view: Rect, s: f32, text_h: f32, review: bool,
    desired: [f32; 2]) -> (Rect, Rect, Rect, Option<Rect>) {
    let width = super::super::steam_ui::modals::confirm_card_width(view, s).min(view.width());
    let pad = (24.0 * s).min(width * 0.12).min(view.height() * 0.08);
    let gap = (8.0 * s).min(view.height() * 0.05);
    let room_h = (view.height() - 2.0 * pad).max(0.0);
    let body_min = text_h.min(24.0 * s).max(0.0);
    let (close_h, next_h) = block_footer_plan(room_h, body_min, gap,
        paint::MIN_HIT_TARGET_PX, desired, review);
    let footer_h = close_h + next_h.map_or(0.0, |h| h + gap);
    let body_gap = if footer_h > 0.0 { gap } else { 0.0 };
    let height = (2.0 * pad + text_h + body_gap + footer_h).min(view.height());
    let card = Rect::from_center_size(view.center(), vec2(width, height));
    let inner = card.shrink(pad);
    let next = next_h.map(|h| Rect::from_min_max(pos2(inner.left(), inner.bottom() - h), inner.max));
    let close_bottom = next.map_or(inner.bottom(), |r| r.top() - gap);
    let close = Rect::from_min_max(pos2(inner.left(), (close_bottom-close_h).max(inner.top())),
        pos2(inner.right(), close_bottom.max(inner.top())));
    let body = Rect::from_min_max(inner.min, pos2(inner.right(), (close.top() - body_gap).max(inner.top())));
    (card, body, close, next)
}

// Shared Zoo button typography, measured before choosing footer height.
// No click target should be issued against an elided label.
fn block_button_galley(ui: &Ui, icon: &str, label: &str, width: f32, s: f32,
    max_rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.halign = egui::Align::Center;
    job.append(&format!("{icon}  {label}"), 0.0, egui::TextFormat {
        font_id: w::font(16.0 * s), line_height: Some(20.0 * s), ..Default::default()
    });
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = max_rows;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

fn block_button_height(ui: &Ui, icon: &str, label: &str, width: f32, s: f32) -> f32 {
    use super::super::steam_ui::modals::zoo::{BUTTON_PAD_X_CSS, BUTTON_PAD_Y_CSS};
    let pad_x = (BUTTON_PAD_X_CSS * s).min(width * 0.25);
    let galley = block_button_galley(ui, icon, label, (width - 2.0 * pad_x).max(1.0), s, usize::MAX);
    let base = if galley.rows.len() > 1 { 52.0 } else { 48.0 } * s;
    base.max((galley.size().y + 2.0 * BUTTON_PAD_Y_CSS * s).ceil())
}

fn block_button_visible(ui: &Ui, rect: Rect, clip: Rect, icon: &str, label: &str, s: f32) -> bool {
    use super::super::steam_ui::modals::zoo::{BUTTON_PAD_X_CSS, BUTTON_PAD_Y_CSS};
    if !rect.is_finite() || !clip.contains_rect(rect)
        || rect.width() + 0.01 < paint::MIN_HIT_TARGET_PX || rect.height() + 0.01 < paint::MIN_HIT_TARGET_PX {
        return false;
    }
    let pad_x = (BUTTON_PAD_X_CSS * s).min(rect.width() * 0.25);
    let pad_y = (BUTTON_PAD_Y_CSS * s).min(rect.height() * 0.25);
    let max_rows = if rect.height() >= 52.0 * s {
        ((rect.height() - 2.0 * pad_y) / (20.0 * s)).floor().max(1.0) as usize
    } else { 1 };
    let width = (rect.width() - 2.0 * pad_x).max(1.0);
    let g = block_button_galley(ui, icon, label, width, s, max_rows);
    !g.elided && g.size().x <= width + 0.01 && g.size().y <= rect.height()
}

fn block_body_rows(ui: &Ui, title: &str, details: &[String], width: f32, s: f32)
    -> Vec<(std::sync::Arc<egui::Galley>, egui::Color32)>
{
    use super::super::steam_skin::SpPalette;
    let texts = std::iter::once((title, w::font_semibold(23.0 * s), SpPalette::HIGH_EMPHASIS))
        .chain(details.iter().map(|text| (text.as_str(), w::font(18.0 * s), SpPalette::GREYNEUTRAL_12)));
    texts.map(|(text, font, color)| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
        job.wrap.break_anywhere = true;
        (ui.painter().layout_job(job), color)
    }).collect()
}

pub(super) fn show_block_sheet(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, app: AppId) -> bool {
    use super::super::steam_ui::modals::zoo;
    let Some(mut sheet) = bp.manage.family_block_sheet.take() else { return false };
    let same_visit = sheet.key.1 == app && bp.page() == Page::GameManage(app)
        && bp.page_since.to_bits() == sheet.visit
        && bp.family_copy_panel_key() == Some(sheet.key)
        && identity::viewer(&f.app.state) == Some(sheet.key.0);
    if !same_visit || sheet.closing {
        bp.focus.pause_frame();
        if same_visit {
            if sheet.open_chooser && !sheet.awaiting_report && sheet.witness.as_ref().is_some_and(|w| {
                w.authority.get(&f.app.state).is_some() && w.epoch == f.app.state.launch_epoch
                    && BlockWitness::current(&f.app.state, sheet.key)
                        .is_some_and(|(current, _)| current == *w && current.can_review(&f.app.state, sheet.key))
            }) {
                // Restore the inline chooser, never the old press or a pending review.
                bp.manage.family_copy.retired_input = true;
                bp.manage.family_copy.chooser_paint = None;
            } else {
                bp.manage.dismiss_family();
            }
            let origin = Id::unique(("family-source", sheet.key));
            bp.manage.review_return.get_or_insert((sheet.key.0, app, origin, sheet.origin_scroll));
            bp.focus.current = Some(origin);
            bp.preferred = Some(origin);
            bp.focus.by_pointer = false;
        }
        ui.ctx().request_repaint();
        return true; // Return frame never paints or activates a replacement row.
    }
    if f.app.demo || f.app.exiting {
        sheet.witness = None;
        sheet.recheck = None;
        sheet.last_buttons = None;
        sheet.last_secondary = None;
    }
    let now = Instant::now();
    let deadline = sheet.observe_at(&f.app.state, now);
    if let Some(check) = sheet.recheck.as_ref().filter(|check| check.pending()) {
        ui.ctx().request_repaint_after(check.next_poll_delay(now));
    }
    let (title, details, review) = sheet.presentation(&f.app.state);
    identity::request_family_display_at(ui.ctx(), deadline);
    let view = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if view.is_finite() && view.is_positive() {
        let s = f.s;
        let id = Id::unique(("family-block-close", sheet.key, sheet.visit, sheet.opened));
        let secondary_action = sheet.secondary_action(&f.app.state, review);
        let secondary_spec = secondary_action.map(|action| match action {
            BlockAction::Review => (id.with("review"), icons::STACK, t!("View copies")),
            BlockAction::Recheck => (id.with("recheck"), icons::REFRESH, t!("Check family copy availability")),
            BlockAction::Close => unreachable!(),
        });
        let (_, measure, _, _) = block_sheet_layout_measured(view, s, 1.0, secondary_spec.is_some(), [48.0 * s; 2]);
        let second_h = secondary_spec.map_or(48.0 * s, |(_, icon, label)| {
            block_button_height(ui, icon, label, measure.width(), s)
        });
        let desired = [block_button_height(ui, icons::X, t!("Close"), measure.width(), s), second_h];
        let rows = block_body_rows(ui, title, &details, measure.width(), s);
        let gap = 8.0 * s;
        let text_h = rows.iter().map(|(g, _)| g.size().y).sum::<f32>()
            + gap * rows.len().saturating_sub(1) as f32;
        let (card, body, close, secondary_rect) =
            block_sheet_layout_measured(view, s, text_h, secondary_spec.is_some(), desired);
        let button_clip = card.intersect(view);
        let close_visible = block_button_visible(ui, close, button_clip, icons::X, t!("Close"), s);
        let secondary_rect = secondary_rect.filter(|r| {
            secondary_spec.is_some_and(|(_, icon, label)| block_button_visible(ui, *r, button_clip, icon, label, s))
        });
        let active_secondary = secondary_rect.and(secondary_action);
        let ctx = ui.ctx().clone();
        let input = ctx.data(|d| d.get_temp::<Input>(Id::NULL));
        let wake = input.as_ref().map(Input::stamp);
        let current = ctx.current_pass_index() == 0 && !ctx.will_discard();
        let active = current && ui.is_enabled() && ui.is_visible() && handoff::focused(&ctx)
            && !f.app.demo && !f.app.exiting && bp.menu.is_none() && bp.quick_access.is_none()
            && !bp.launch_dialog && !bp.pin_modal_open() && close_visible;
        let mut next = BlockButtons { frame: ctx.cumulative_frame_nr(), scale_bits: s.to_bits(), close,
            review: secondary_rect, viewport: ctx.viewport_id(), wake, held: None, scroll_only: false };
        let (prior, fallback) = next.prior_for(
            sheet.last_buttons, active, sheet.last_secondary == active_secondary, id, bp.focus.current,
        );
        let (preferred, reset) = BlockButtons::focus_offer(active, prior, id, fallback);
        if let Some(preferred) = preferred {
            bp.preferred = Some(preferred);
        }
        if let Some(reset) = reset {
            bp.focus.take_press();
            bp.focus.current = Some(reset);
            bp.focus.moved = true;
        }
        zoo::paint_d01_modal_shell(ui, view, card, 1.0, s, false);
        let scrolling = super::move_ui::paint_move_review_body(ui, body, id.with("text"),
            rows, text_h, gap, f.stick_scroll, active, false, &mut sheet.offset);
        if scrolling {
            bp.focus.take_press();
        }
        let pointer = ui.input(|i| OwnerPointer::from_events(&i.events, prior.is_some_and(|p| p.held.is_some())));
        let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(card));
        if !active || scrolling { buttons.disable(); }
        let mut started_recheck = false;
        let second_button = active_secondary.zip(secondary_rect).zip(secondary_spec).map(|((action, rect), (button_id, icon, label))| {
            (action, button_id, Some(rect), icon, label, zoo::ZooButtonState::MutedSecondary)
        });
        for (action, button_id, rect, icon, label, idle) in [
            Some((BlockAction::Close, id, close_visible.then_some(close), icons::X, t!("Close"), zoo::ZooButtonState::Idle)),
            second_button,
        ].into_iter().flatten() {
            let Some(rect) = rect else { continue };
            let already_focused = bp.focus.current == Some(button_id);
            let hit = zoo::zoo_focus_button(&buttons, &mut bp.focus, button_id, rect, card,
                Some(icon), label, idle, false, active && !scrolling, s);
            if let Some(prior) = prior.filter(|_| !scrolling) {
                let down = hit.response.as_ref().is_some_and(egui::Response::is_pointer_button_down_on);
                let (released, held) = prior.gesture(&pointer, action, down);
                if held { next.held = Some(action); }
                let clicked = hit.response.as_ref().is_some_and(egui::Response::clicked);
                let deliberate = if clicked { released } else { already_focused && !bp.focus.moved };
                if hit.activated && deliberate {
                    if action == BlockAction::Recheck {
                        if let Some(offer) = sheet.recheck_offer(&f.app.state) {
                            let attempt = match (input.as_ref(), wake) {
                                (Some(input), Some(stamp)) => input.if_current(stamp, || {
                                    f.app.client.try_recheck_family_copies(offer.clone())
                                }),
                                (None, None) => Some(f.app.client.try_recheck_family_copies(offer.clone())),
                                _ => None,
                            };
                            if let Some(receipt) = attempt {
                                sheet.start_recheck(offer, receipt, now);
                                started_recheck = true;
                            }
                        }
                        bp.focus.pause_frame();
                        ctx.request_repaint();
                        break;
                    }
                    sheet.closing = true;
                    sheet.open_chooser = action == BlockAction::Review;
                    bp.focus.pause_frame();
                    ctx.request_repaint();
                    break;
                }
            }
        }
        if current {
            if active && (prior.is_none() || scrolling) { ctx.request_repaint(); }
            let review_id = id.with("review");
            let retain_review = active_secondary == Some(BlockAction::Review)
                && bp.focus.current == Some(review_id)
                && (prior.is_some() || fallback == review_id);
            sheet.last_buttons = next.after_paint(active && !started_recheck, scrolling, retain_review);
            sheet.last_secondary = sheet.last_buttons.and(active_secondary);
        }
    } else {
        sheet.last_buttons = None;
        sheet.last_secondary = None;
    }
    bp.manage.family_block_sheet = Some(sheet);
    true
}

fn wait_for_copy_note() -> &'static str {
    // LoadFamily refreshes the catalogue. The live occupancy observation is
    // supplied separately by Steam's running-app notification.
    t!("Wait for Steam to update copy availability.")
}

fn redirect_chooser_focus(bp: &mut BigPicture, id: Id) {
    // This paint restores logical focus only. Never lend its old down/A to
    // a newly registered row, even if its ID or rectangle is reused.
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.current = None;
    bp.preferred = Some(id);
    bp.focus.moved = true;
}

pub(super) fn show(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, key: Key, y: &mut f32, left: f32, width: f32) {
    if bp.manage.family_block_sheet.as_ref().is_some_and(|sheet| sheet.key == key) {
        return; // Opening press cannot reach the inline chooser.
    }
    // Switching to another app cancels any stale occupancy block sheet.
    bp.manage.family_block_sheet = None;
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    let frame = ui.ctx().cumulative_frame_nr();
    let enabled = bp.page() == Page::GameManage(key.1)
        && identity::viewer(&f.app.state) == Some(key.0)
        && !f.app.demo
        && !f.app.exiting
        && ui.is_enabled()
        && f.app.state.online()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && !bp.pin_modal_open()
        && bp.manage.review.is_none()
        && !bp.manage.confirm_uninstall
        && bp.manage.launch.is_none()
        && handoff::focused(ui.ctx());

    let access_scope = identity::copy_access_scope(&f.app.state, key.1);
    let scope = panel_family(&f.app.state, key).map(|(scope, _)| scope);
    let VisibleCopies { report: visible_report, sole } = visible_copies(&f.app.state, key);
    let display_clip = ui.clip_rect().intersect(f.view);
    let arm_display_expiry = |top, bottom| {
        let extent = Rect::from_min_max(pos2(left, top), pos2(left + width, bottom));
        if let Some(report) = &visible_report
            && extent.intersect(display_clip).is_positive()
        {
            identity::request_family_display_at(ui.ctx(), Some(report.deadline));
        }
    };
    let paint_sole_copy = |f: &Frame, y: &mut f32, copy: SoleCopyReadout| {
        let top = *y;
        note(ui, f, y, left, width, &copy.text());
        if copy.wait_for_availability() {
            note(ui, f, y, left, width, wait_for_copy_note());
        }
        arm_display_expiry(top, *y);
    };
    let panel = &mut bp.manage.family_copy;
    let prior = panel.chooser_paint.take();
    let review_was_open = panel.review.is_some();
    let retired_by_event=std::mem::take(&mut panel.retired_input);
    let mut review_retired=panel.revisit(enabled && access_scope.is_some(),frame,wake)||retired_by_event;
    if panel.catalog.as_ref().is_some_and(|book| book.key != key || book.scope != scope) {
        review_retired = true;
        panel.clear_view();
    } else if enabled {
        let roster_changed = panel.refresh_roster(&f.app.state);
        // Refresh the displayed contents and schedule their repaint from the
        // same per-app report. Expiry is unknown, not a newly free copy.
        let occupancy_changed = panel.replace_occupancy(visible_report.as_ref().map(|report| &report.pool));
        if roster_changed || occupancy_changed {
            review_retired = true;
            ui.ctx().request_repaint();
        }
    }
    if panel.accepted.as_ref().is_some_and(|entry| entry.0.key == key) {
        let live = Catalog::read(&f.app.state, key);
        panel.verify_accepted(key, live.as_ref());
    }
    // A timeout is not a rejection. Require a fresh read, never resend a
    // write, and fence input on the same pass in which rows return.
    let now = Instant::now();
    review_retired |= panel.expire_if_due(now);
    if let Some(start) = panel.waiting_since {
        ui.ctx().request_repaint_after(FAMILY_REPLY_TIMEOUT.saturating_sub(now.saturating_duration_since(start)));
    }
    let live_offer = panel.live_recheck_offer(&f.app.state, key, enabled);
    if panel.poll_recheck_at(&f.app.state, live_offer.as_ref(), now) {
        review_retired = true;
        ui.ctx().request_repaint();
    }
    if let Some(check) = panel.recheck.as_ref().filter(|check| check.pending()) {
        ui.ctx().request_repaint_after(check.next_poll_delay(now));
    }
    // Refresh hides its row. A changed snapshot can also remove Confirm.
    // Focus::end honors this fallback only when the focused row disappeared;
    // otherwise the next A press could toggle the game's favorite flag.
    let notice = panel.effective_notice(&f.app.state, key, f.app.demo, f.app.exiting);
    if enabled {
        bp.preferred = Some(Id::unique(("family-source", key)));
    }
    if let Some(text) = notice {
        note(ui, f, y, left, width, text);
    }
    if panel.loading || panel.pending.is_some() {
        if enabled && let Some(copy) = panel.sole_during_other_preference(key, sole) {
            paint_sole_copy(f, y, copy);
        } else {
            note(ui, f, y, left, width, t!("Updating Steam Family…"));
        }
        return;
    }
    if !enabled {
        return;
    }
    let review_disappeared = review_was_open && panel.review.is_none();
    if panel.review.is_none() {
        let action = if f.app.state.family.is_none() { t!("Load family copies") } else { t!("Refresh family copies") };
        let refresh=family_action_row(bp,ui,f,y,left,width,refresh_row_id(key),
            icons::REFRESH,action,"",action,false).activated;
        if refresh && !bp.focus.moved && !review_retired {
            bp.manage.family_copy.begin_reload();
            // The timeout check ran before the click. Draw pending state once
            // to arm its deadline even when no more input or reply arrives.
            ui.ctx().request_repaint();
            f.app.client.send(Command::LoadFamily { language: i18n::language().steam_name().to_owned() });
            return;
        }
    }
    let return_to_refresh = review_disappeared || prior.as_ref()
        .is_some_and(|paint| paint.focused_owner(key, bp.focus.current));
    let unverified_preference_readonly = bp.manage.family_copy.fresh_for == Some(key.0)
        && bp.manage.family_copy.fresh_family.is_some()
        && panel_family(&f.app.state, key).is_some_and(|(_, group)| {
            bp.manage.family_copy.fresh_family == Some(group.id)
                && group.preferred_copy_state(key.1) == PreferredCopyState::Unverified
        });
    if !bp.manage.family_copy.fresh(key) && !unverified_preference_readonly {
        if return_to_refresh || bp.focus.current == Some(recheck_row_id(key)) {
            redirect_chooser_focus(bp, refresh_row_id(key));
        }
        return;
    }
    if bp.manage.family_copy.review.is_none() {
        let recheck_pending = bp.manage.family_copy.recheck.as_ref().is_some_and(RecheckState::pending);
        if let Some(feedback) = bp.manage.family_copy.recheck.as_ref().map(RecheckState::feedback) {
            note(ui, f, y, left, width, feedback);
        }
        if let Some(offer) = live_offer.as_ref().filter(|_| !recheck_pending) {
            let recheck = family_action_row(
                bp, ui, f, y, left, width, recheck_row_id(key),
                icons::REFRESH, t!("Check family copy availability"), "", t!("Retry"), false,
            ).activated;
            if recheck && !bp.focus.moved && !review_retired {
                if let Some(current) = recheck_offer(&f.app.state, key.1).filter(|cur| cur == offer) {
                    let attempt = match (input.as_ref(), wake) {
                        (Some(input), Some(stamp)) => input.if_current(stamp, || {
                            f.app.client.try_recheck_family_copies(current.clone())
                        }),
                        (None, None) => Some(f.app.client.try_recheck_family_copies(current.clone())),
                        _ => None,
                    };
                    if let Some(receipt) = attempt {
                        bp.manage.family_copy.start_recheck(current, receipt, now);
                        redirect_chooser_focus(bp, refresh_row_id(key));
                    }
                }
                review_retired = true;
                bp.focus.take_press();
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        } else if bp.focus.current == Some(recheck_row_id(key)) {
            redirect_chooser_focus(bp, refresh_row_id(key));
        }
    }
    let panel = &mut bp.manage.family_copy;
    if panel.catalog.is_none() {
        panel.catalog = Catalog::read(&f.app.state, key);
    }
    let Some(book) = panel.catalog.take() else {
        if return_to_refresh { redirect_chooser_focus(bp, refresh_row_id(key)); }
        if let Some(copy) = sole {
            paint_sole_copy(f, y, copy);
        }
        return;
    };
    if book.key != key || panel.fresh_family != Some(book.family) {
        panel.clear_view();
        if return_to_refresh { redirect_chooser_focus(bp, refresh_row_id(key)); }
        return;
    }
    if book.complete {
        note(ui, f, y, left, width, &t!("+ {n} DLC in common to all copies in the Steam Family", n = book.common.len()));
    } else {
        note(ui, f, y, left, width, t!("Some DLC details are unavailable."));
    }
    let occupancy_top = *y;
    if let Some(pool) = &book.occupancy {
        let total = book.copies.len();
        let used = pool.in_use_by_others();
        note(ui, f, y, left, width, &t!(
            "{used} of {total} copies in use by other family members",
            used = used, total = total
        ));
        note(ui, f, y, left, width, &t!(
            "Copies not in use by other family members: {available} of {total}",
            available = total.saturating_sub(used), total = total
        ));
    }
    if let Some(remedy) = book.occupancy_remedy() {
        let hint = match remedy {
            OccupancyRemedy::WaitForAvailability => wait_for_copy_note(),
            OccupancyRemedy::ReviewUnusedCopy => t!("Review a copy not in use by another family member."),
        };
        note(ui, f, y, left, width, hint);
    } else if book.waiting_for_exact_copy_use() {
        note(ui, f, y, left, width, wait_for_copy_note());
    }
    arm_display_expiry(occupancy_top, *y);
    let cancel_id = Id::unique(("family-cancel", key));
    if !panel.fresh(key) || book.preferred == PreferredCopyState::Unverified {
        panel.review = None;
    }
    if let Some(review) = panel.review {
        let review_top = *y;
        let has_live_use = book.occupancy.is_some();
        let label = identity::label(&f.app.state, review.lender);
        let question = t!("Set the copy from {member} as your preferred copy for this game on Steam?", member = label);
        note(ui, f, y, left, width, &question);
        note(ui, f, y, left, width, &copy_use_detail(&f.app.state, &book, review.lender));
        if frame <= review.frame.saturating_add(1) {
            // Let Focus::end reveal the cancel row after the page reflows.
            bp.focus.current = None;
            bp.preferred = Some(cancel_id);
            bp.focus.moved = true;
        }

        let mut change_page = None;
        if let Some(changes) = book.dlc_changes(review.lender)
            && review.difference == Some(changes.counts())
        {
            let (other, current) = changes.counts();
            let summary = if other == 0 && current == 0 {
                t!("Both copies list the same DLC.").to_owned()
            } else {
                t!(
                    "DLC only on the selected copy: {other}. Only on your current preferred copy: {current}.",
                    other = other,
                    current = current
                )
            };
            note(ui, f, y, left, width, &summary);
            let pages = changes.page_count();
            let (page, next_page) = dlc_page_cursor(review.difference_page, pages);
            if pages > 1 {
                let action = if page + 1 == pages { t!("First DLC page") } else { t!("Next DLC page") };
                let status = t!("Page {page} of {pages}", page = page + 1, pages = pages);
                let next = family_action_row(
                    bp, ui, f, y, left, width, Id::unique(("family-review-dlc", key, review.lender, review.frame)),
                    icons::STACK, action, &status, action, false,
                ).activated;
                if next && !bp.focus.moved && !review_retired {
                    change_page = Some(next_page);
                    bp.focus.take_press();
                    bp.focus.moved = true;
                }
            }
            let (gained, lost) = changes.page(page);
            if !gained.is_empty() {
                let names = gained.iter().map(|(app, name)| dlc_label(*app, name)).collect::<Vec<_>>();
                note(ui, f, y, left, width, &t!("DLC only on the selected copy: {items}", items = names.join(" · ")));
            }
            if !lost.is_empty() {
                let names = lost.iter().map(|(app, name)| dlc_label(*app, name)).collect::<Vec<_>>();
                note(ui, f, y, left, width, &t!("DLC only on your current preferred copy: {items}", items = names.join(" · ")));
            }
        }
        bp.manage.family_copy.catalog = Some(book);
        let ActionPaint { hit: cancel_hit, visible: cancel_rect, .. } =
            action_with_geometry(bp,ui,f,y,left,width,cancel_id,icons::X,
            t!("Cancel"),"",t!("Cancel"),false);
        let cancel = cancel_hit.activated;
        let confirm_id = Id::unique(("family-confirm", key, review.lender, review.frame));
        let already_focused = bp.focus.current == Some(confirm_id);
        let ActionPaint { hit, visible: confirm_rect, .. } =
            action_with_geometry(bp,ui,f,y,left,width,confirm_id,icons::CHECK,
            t!("Confirm preferred copy"),"",t!("Confirm"),true);
        let mut painted = BlockButtons { frame, scale_bits: f.s.to_bits(), viewport: ui.ctx().viewport_id(), wake,
            close: cancel_rect.unwrap_or(Rect::NOTHING), review: confirm_rect, held: None, scroll_only: false };
        let prior = review.buttons.filter(|old| !review_retired && frame > review.frame
            && confirm_rect.is_some() && old.follows(painted));
        let pointer = ui.input(|i| OwnerPointer::from_events(&i.raw.events, prior.is_some_and(|p| p.held.is_some())));
        let down = hit.response.as_ref().is_some_and(egui::Response::is_pointer_button_down_on);
        let (released, held) = prior.map_or((false, false), |old| old.gesture(&pointer, BlockAction::Review, down));
        if held { painted.held = Some(BlockAction::Review); }
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let confirm = deliberate_confirm(hit.activated, bp.focus.moved, already_focused, clicked)
            && prior.is_some() && (!clicked || released);
        if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && let Some(r) = &mut bp.manage.family_copy.review
        {
            r.buttons = (confirm_rect.is_some() && !review_retired).then_some(painted);
        }
        if has_live_use { arm_display_expiry(review_top, *y); }
        if cancel {
            bp.cancel_family_review();
            ui.ctx().request_repaint();
        } else if let Some(next_page) = change_page {
            // Paging only changes the next review draw; it never confirms.
            if let Some(review) = &mut bp.manage.family_copy.review {
                review.difference_page = next_page;
                review.buttons = None;
            }
            ui.ctx().request_repaint();
        } else if confirm && !review_retired && frame > review.frame {
            let live = Catalog::read(&f.app.state, key);
            let panel = &mut bp.manage.family_copy;
            if let Some((request_id, target)) = panel.confirm(live.as_ref(), frame, wake) {
                let send = || {
                    f.app.client.send(Command::SetPreferredLender {
                        request_id,
                        family_id: target.family,
                        app_id: target.key.1,
                        lender: target.lender,
                    })
                };
                let sent = match (input, wake) {
                    (Some(input), Some(stamp)) => input.if_current(stamp, send).is_some(),
                    (None, None) => {
                        send();
                        true
                    }
                    _ => false,
                };
                if !sent {
                    panel.pending = None;
                    panel.pending_catalog = None;
                    panel.waiting_since = None;
                    panel.notice = Some(t!("Family details changed. Review the copies again."));
                }
            } else {
                panel.clear_view();
                panel.notice = Some(t!("Family details changed. Review the copies again."));
            }
            bp.focus.current = Some(Id::unique(("family-source", key)));
            bp.focus.moved = true;
            ui.ctx().request_repaint();
        }
        return;
    }
    let actions = chooser_actions(&book);
    let restore = bp.manage.family_copy.return_focus.take();
    let viewport = ui.ctx().viewport_id();
    let redirect = chooser_return(&book, &actions, prior.as_ref(), bp.focus.current,
        restore.as_ref(), review_disappeared);
    if let Some(id) = redirect { redirect_chooser_focus(bp, id); }
    let stable = prior.as_ref().filter(|paint| !review_retired && redirect.is_none()
        && paint.follows(key, frame, wake, viewport));
    let pointer = ui.input(|i| OwnerPointer::from_events(&i.raw.events, stable.is_some_and(|paint| paint.held.is_some())));
    let mut paint = ChooserPaint { key, frame, wake, viewport, actions, visible: Vec::new(), held: None };
    let mut choice = None;
    for copy in &book.copies {
        let label = identity::label(&f.app.state, copy.owner);
        let usage_top = *y;
        let row = OwnerRow::project(&book, copy.owner);
        if let OwnerRow::Select(target) = row {
            let id = owner_row_id(key, target.lender);
            let already_focused = bp.focus.current == Some(id);
            let short_owner = copy.short_owner_label();
            let ActionPaint { hit, visible, painted } = action_with_geometry(
                bp, ui, f, y, left, width, id, icons::USERS, &label, t!("Select"), &short_owner, false,
            );
            // Focus deliberately withholds Responses on a redirect paint.
            // Retain only its fully painted face, never its press/contact.
            // The next frame still requires an exact live Response and new input.
            if let Some(rect) = if redirect.is_some() { painted } else { visible } {
                paint.visible.push(OwnerHit { owner: target.lender, rect });
            }
            if let Some(rect) = visible {
                let row_hit = OwnerHit { owner: target.lender, rect };
                let (same_release, held) = pointer.resolve(row_hit, stable,
                    hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on()));
                if held { paint.held = Some(row_hit); }
                let primary_click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
                let input_matches = if primary_click { same_release } else {
                    already_focused && stable.is_some_and(|paint| paint.visible.contains(&row_hit))
                };
                if hit.activated && !bp.focus.moved && input_matches {
                    choice = Some(target.lender);
                }
            }
        } else if let Some(description) = row.description(&label) {
            note(ui, f, y, left, width, &description);
        }
        note(ui, f, y, left, width, &copy_use_detail(&f.app.state, &book, copy.owner));
        if book.occupancy.is_some() { arm_display_expiry(usage_top, *y); }
        if !copy.extras.is_empty() {
            let pages = copy.page_count();
            let (page,next_page)=copy.page_cursor(bp.manage.family_copy.dlc_pages.get(&copy.owner).copied().unwrap_or(0));
            if pages > 1 {
                let action = if page + 1 == pages { t!("First DLC page") } else { t!("Next DLC page") };
                let status = t!("Page {page} of {pages}", page = page + 1, pages = pages);
                let next=family_action_row(bp,ui,f,y,left,width,Id::unique(("family-dlc",key,copy.owner)),
                    icons::STACK,action,&status,action,false).activated;
                if next && !bp.focus.moved && !review_retired {
                    // The counter and list in this paint describe one page.
                    // Commit only the next-frame projection; don't mix them.
                    bp.manage.family_copy.dlc_pages.insert(copy.owner,next_page);
                    bp.focus.take_press();
                    bp.focus.moved=true;
                    ui.ctx().request_repaint();
                }
            }
            let list = copy
                .page(page)
                .iter()
                .map(|(app, name)| dlc_label(*app, name))
                .collect::<Vec<_>>();
            let summary = if book.complete {
                t!("DLC not shared by every copy: {items}", items = list.join(" · "))
            } else {
                t!("Reported DLC differences (partial): {items}", items = list.join(" · "))
            };
            note(ui, f, y, left, width, &summary);
        } else if book.complete {
            let text = if book.common.is_empty() { t!("Base game only") } else { t!("Only the common DLC") };
            note(ui, f, y, left, width, text);
        }
    }
    let panel = &mut bp.manage.family_copy;
    panel.catalog = Some(book);
    // Until this actual paint an unavailable or newly restored action has
    // neither an owner registration nor a pointer binding to inherit.
    panel.chooser_paint = Some(paint);
    if let Some(lender) = choice {
        panel.select(lender, frame, wake);
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group() -> Family {
        Family {
            id: 12,
            shared_available: true,
            shared: vec![model::SharedApp { app_id: 91, owners: vec![8, 7], ..Default::default() }],
            preferred: vec![(91, 7)],
            shared_dlc_complete: true,
            shared_dlc: vec![
                model::SharedDlc { app_id: 92, parent: 91, name: "共享".into(), owners: vec![7, 8] },
                model::SharedDlc { app_id: 93, parent: 91, name: "专属".into(), owners: vec![8] },
            ],
            ..Default::default()
        }
    }

    fn scoped_book(key: &std::sync::Arc<()>, group: &Family) -> Catalog {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: 7, key: key.clone() });
        let mut group = group.clone();
        if group.members.is_empty() {
            group.members = [7, 8].into_iter().map(|steam_id| model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            }).collect();
        }
        state.apply(&Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            role: model::FamilyRole::Adult, family: Some(group.clone()), ..Default::default()
        }) });
        Catalog::read(&state, (7, 91)).expect("valid same-login catalog fixture")
    }

    #[test]
    fn w14_copy_readback_is_for_exact_live_scope_and_catalog() {
        let owner = std::sync::Arc::new(());
        let before = scoped_book(&owner, &group());
        let mut saved = group();
        saved.preferred = vec![(91, 8)];
        assert!(before.confirms_readback(&scoped_book(&owner, &saved), 8));
        assert!(!before.confirms_readback(&scoped_book(&std::sync::Arc::new(()), &saved), 8));
        assert!(!before.confirms_readback(&scoped_book(&owner, &group()), 8));
        saved.shared_dlc[1].name = "changed".into();
        assert!(!before.confirms_readback(&scoped_book(&owner, &saved), 8));
    }

    #[test]
    fn w41_copy_confirmation_and_readback_dont_adopt_changed_roster() {
        let key = std::sync::Arc::new(());
        let before = scoped_book(&key, &group());
        let mut changed = group();
        changed.members = [7, 8, 9].into_iter().map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).collect();
        let live = scoped_book(&key, &changed);
        assert!(before.scope == live.scope && before.copies == live.copies);
        let mut panel = ready();
        panel.catalog = Some(before.clone());
        assert!(panel.confirm(Some(&live), 11, None).is_none());
        assert!(panel.pending.is_none());
        changed.preferred = vec![(91, 8)];
        assert!(!before.confirms_readback(&scoped_book(&key, &changed), 8));
    }

    #[test]
    fn w14_same_numeric_family_snapshot_still_retires_an_inflight_confirmation() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.family_event(&Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            family: Some(group()), ..Default::default()
        }) }, 7);
        assert!(state.family_copy.pending.is_none());
        assert!(state.family_copy.retired_input);
        state.family_event(&Event::PreferredCopyChanged {
            request_id, steam_id: 7, family_id: 12, app_id: 91, lender: 8, result: Ok(())
        }, 7);
        assert!(state.family_copy.accepted.is_none());
        assert!(state.family_copy.notice.is_none());
    }

    #[test]
    fn unrelated_late_reply_does_not_trap_current_family_review() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let success = |family_id, app_id| Event::PreferredCopyChanged {
            request_id: 1 << 63,
            steam_id: 7,
            family_id,
            app_id,
            lender: 8,
            result: Ok(()),
        };
        state.family_event(&success(12, 92), 7);
        state.family_event(&success(13, 91), 7);
        assert!(state.family_copy.review.is_some() && state.family_copy.fresh_for == Some(7));
        state.family_event(&success(12, 91), 7);
        assert!(state.family_copy.review.is_none() && !state.family_copy.fresh((7, 91)));
        assert!(state.family_copy.fresh((7, 92)));
        assert!(state.family_copy.notice.is_none());
    }

    #[test]
    fn every_dlc_difference_is_reachable_including_the_tail_page() {
        let mut family = group();
        family.shared_dlc.extend((100..107).map(|id| model::SharedDlc {
            app_id: id,
            parent: 91,
            name: format!("内容 {id}"),
            owners: vec![8],
        }));
        let book = Catalog::build(&family, (7, 91)).unwrap();
        let other = &book.copies[1];
        assert_eq!(other.page_count(), 3);
        assert_eq!(other.page(2).len(), 2);
        let mut ids = (0..other.page_count()).flat_map(|n| other.page(n)).map(|r| r.0).collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, [93, 100, 101, 102, 103, 104, 105, 106]);
        assert!(book.copies[0].page(0).is_empty());
    }

    #[test]
    fn conflicting_dlc_records_do_not_claim_exclusive_access() {
        let mut family = group();
        family.shared_dlc.push(model::SharedDlc { app_id: 93, parent: 91, owners: vec![7], ..Default::default() });
        let book = Catalog::build(&family, (7, 91)).unwrap();
        assert!(!book.complete);
        assert!(book.copies.iter().all(|c| c.extras.is_empty()));
        assert_eq!(book.common.len(), 1);
        assert!(book.target(8).is_some());
    }

    #[test]
    fn invalid_dlc_owners_do_not_produce_a_complete_comparison() {
        for owners in [vec![8, 8], vec![8, 9], vec![], vec![0]] {
            let mut family = group();
            family.shared_dlc[1].owners = owners;
            let book = Catalog::build(&family, (7, 91)).unwrap();
            assert!(!book.complete);
            assert_eq!(book.difference(8), None);
            assert!(book.copies.iter().all(|copy| copy.extras.is_empty()));
        }
    }

    #[test]
    fn compare_two_copies_without_counting_a_third_owners_differences() {
        let mut family = group();
        family.shared[0].owners.push(9);
        family.shared_dlc.push(model::SharedDlc { app_id: 94, parent: 91, owners: vec![9, 7], ..Default::default() });
        family.shared_dlc.push(model::SharedDlc { app_id: 95, parent: 91, owners: vec![7], ..Default::default() });
        let book = Catalog::build(&family, (7, 91)).unwrap();
        assert_eq!(book.difference(8), Some((1, 2)));
        assert_eq!(book.difference(9), Some((0, 2)));
        family.shared_dlc_complete = false;
        assert_eq!(Catalog::build(&family, (7, 91)).unwrap().difference(8), None);
        family.shared_dlc_complete = true;
        family.preferred.clear();
        assert_eq!(Catalog::build(&family, (7, 91)).unwrap().difference(8), None);
    }

    #[test]
    fn w52_review_names_only_exact_pairwise_dlc_and_pages_the_tail() {
        let mut family = group();
        family.shared[0].owners.push(9);
        let item = |app_id, name: &str, owners| model::SharedDlc {
            app_id, parent: 91, name: name.into(), owners,
        };
        family.shared_dlc = vec![
            item(203, "Third copy", vec![9]),
            item(201, "X shared by A and B", vec![7, 8]),
            item(202, "Y on A", vec![7]),
            item(204, "Global", vec![7, 8, 9]),
        ];
        let book = Catalog::build(&family, (7, 91)).unwrap();
        let changes = book.dlc_changes(8).unwrap();
        assert_eq!(changes.counts(), (0, 1));
        assert_eq!(changes.page(0), (&[][..], &[(202, "Y on A")][..]));

        family.shared_dlc.extend([
            item(213, "Tail gained", vec![8]),
            item(215, "Own extension", vec![7]),
            item(210, "同名 DLC", vec![8]),
            item(211, " ", vec![8]),
            item(216, "Tail lost", vec![7]),
            item(214, "同名 DLC", vec![7]),
            item(212, "Extra", vec![8]),
        ]);
        let book = Catalog::build(&family, (7, 91)).unwrap();
        let changes = book.dlc_changes(8).unwrap();
        assert_eq!(changes.counts(), (4, 4));
        assert_eq!(changes.page_count(), 3);
        assert_eq!(changes.page(0).0, [(210, "同名 DLC"), (211, " "), (212, "Extra")]);
        assert_eq!(changes.page(1), (&[(213, "Tail gained")][..], &[(202, "Y on A"), (214, "同名 DLC")][..]));
        assert_eq!(changes.page(2).1, [(215, "Own extension"), (216, "Tail lost")]);
        assert_eq!(dlc_page_cursor(2, changes.page_count()), (2, 0));
        assert_eq!(dlc_label(210, "同名 DLC"), "同名 DLC (#210)");
        assert_eq!(dlc_label(214, "同名 DLC"), "同名 DLC (#214)");
        assert_eq!(dlc_label(211, " "), "#211");

        // An incomplete/ambiguous catalogue, or a missing current preference,
        // never turns available fragments into a named gain or loss.
        family.shared_dlc_complete = false;
        assert!(Catalog::build(&family, (7, 91)).unwrap().dlc_changes(8).is_none());
        family.shared_dlc_complete = true;
        family.shared_dlc.push(item(210, "Conflicting duplicate", vec![7]));
        assert!(Catalog::build(&family, (7, 91)).unwrap().dlc_changes(8).is_none());
        family.shared_dlc.pop();
        family.preferred.clear();
        assert!(Catalog::build(&family, (7, 91)).unwrap().dlc_changes(8).is_none());
    }

    #[test]
    fn w52_review_dlc_page_and_unconfirmed_names_retire_on_same_count_refresh() {
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[7, 8, 9]);
        family.preferred = vec![(key.1, 7)];
        family.shared_dlc_complete = true;
        family.shared_dlc = (201..205).map(|app_id| model::SharedDlc {
            app_id, parent: key.1, name: format!("Original {app_id}"), owners: vec![7],
        }).collect();
        let mut manage = ManageState::default();
        manage.family_details = Some(key);
        let deliver = |state: &mut State, manage: &mut ManageState, group: &Family| {
            let receipt = Event::Family {
                steam_id: key.0,
                result: Ok(model::FamilyStatus {
                    family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
                }),
            };
            state.apply(&receipt);
            manage.family_event(&receipt, key.0);
        };
        deliver(&mut state, &mut manage, &family);
        let live = Catalog::read(&state, key).unwrap();
        manage.family_copy.catalog = Some(live);
        manage.family_copy.select(8, 10, None);
        let review = manage.family_copy.review.as_mut().unwrap();
        assert_eq!(review.difference, Some((0, 4)));
        assert_eq!(review.difference_page, 0);
        review.difference_page = dlc_page_cursor(0, 2).1;

        family.shared_dlc[3].app_id = 244;
        family.shared_dlc[3].name = "Fresh decoy-label replacement".into();
        deliver(&mut state, &mut manage, &family);
        let updated = Catalog::read(&state, key).unwrap();
        assert_eq!(updated.difference(8), Some((0, 4)));
        assert!(manage.family_copy.review.is_none() && manage.family_copy.retired_input);
        assert!(manage.family_copy.confirm(Some(&updated), 11, None).is_none());
        assert!(manage.family_copy.pending.is_none());

        let changes = updated.dlc_changes(8).unwrap();
        assert_eq!(changes.page(1).1, [(244, "Fresh decoy-label replacement")]);
        manage.family_copy.catalog = Some(updated);
        manage.family_copy.select(8, 12, None);
        assert_eq!(manage.family_copy.review.unwrap().difference_page, 0);
        assert!(manage.family_copy.pending.is_none());
    }

    fn w52_pending_other_family_preference(state: &mut State, mut group: Family) -> (Panel, (u64, Target)) {
        let other = (7, 92);
        group.shared.push(model::SharedApp { app_id: other.1, owners: vec![7, 8], ..Default::default() });
        group.preferred.push((other.1, 7));
        w47_copy_catalogue(state, &group);
        w47_copy_running(state, other.1, vec![]);
        let book = Catalog::read(state, other).unwrap();
        let mut panel = Panel { fresh_for: Some(other.0), fresh_family: Some(group.id), catalog: Some(book.clone()), ..Default::default() };
        panel.select(8, 10, None);
        // Pure fixture only: produce but do not send the original app's request.
        let request = panel.confirm(Some(&book), 11, None).unwrap();
        panel.clear_view();
        assert_eq!(panel.pending, Some(request));
        (panel, request)
    }

    #[test]
    fn w52_other_pending_write_keeps_borrowed_single_copy_read_only_and_fresh() {
        let key = (7, 91);
        let (mut state, group) = w47_copy_fixture(&[8]);
        let (mut panel, request) = w52_pending_other_family_preference(&mut state, group);
        let project = |panel: &Panel, state: &State| panel.sole_during_other_preference(key, visible_copies(state, key).sole);
        let missing = project(&panel, &state).unwrap();
        assert_eq!(missing.usage, CopyUse::Unknown);
        assert_eq!(missing.role, SoleCopyRole::Borrowed);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        assert!(project(&panel, &state).unwrap().wait_for_availability());
        // An idle report for another app did not release this borrowed copy.
        w47_copy_running(&mut state, 92, vec![]);
        assert_eq!(project(&panel, &state).unwrap().usage, CopyUse::InUse);
        w47_copy_running(&mut state, key.1, vec![]);
        assert_eq!(project(&panel, &state).unwrap().usage, CopyUse::NotInUseByOther);
        assert!(panel.sole_during_other_preference(request.1.key, Some(missing)).is_none());
        assert!(panel.sole_during_other_preference((9, key.1), Some(missing)).is_none());
        panel.loading = true;
        assert!(project(&panel, &state).is_none());
        panel.loading = false;
        panel.unverified.insert(key);
        assert!(project(&panel, &state).is_none());
        panel.unverified.clear();
        state.apply(&Event::Link(client::Link::Offline));
        assert!(project(&panel, &state).is_none());
        assert_eq!(panel.pending, Some(request));
        assert!(panel.review.is_none() && panel.catalog.is_none());
    }

    #[test]
    fn w52_other_app_occupancy_never_marks_a_personal_single_copy_busy() {
        use crate::builtin::library::family_launch_block;
        let key = (7, 91);
        let (mut state, group) = w47_copy_fixture(&[7]);
        let (panel, request) = w52_pending_other_family_preference(&mut state, group);
        w47_copy_running(&mut state, 92, vec![model::FamilyPlayingMember { member: 9, owner: 7 }]);
        assert!(family_launch_block(&state, 92).is_some());
        w47_copy_running(&mut state, key.1, vec![]);
        let own = panel.sole_during_other_preference(key, visible_copies(&state, key).sole).unwrap();
        assert_eq!(own, SoleCopyReadout { role: SoleCopyRole::Personal, usage: CopyUse::NotInUseByOther });
        assert!(!own.wait_for_availability());
        assert!(family_launch_block(&state, key.1).is_none(), "readout is not a launch grant");
        assert_eq!(panel.pending, Some(request));
    }

    #[test]
    fn membership_change_blocks_old_selection_until_same_owner_refresh() {
        let mut state = ManageState::default();
        state.family_copy = ready();
        state.family_event(&Event::FamilyAction(Ok(model::FamilyActionDone::InviteResent)), 7);
        assert!(state.family_copy.review.is_some());
        state.family_event(&Event::FamilyAction(Ok(model::FamilyActionDone::Removed)), 7);
        assert!(state.family_copy.review.is_none() && state.family_copy.loading);
        let reply = |steam_id| Event::Family { steam_id, result: Ok(model::FamilyStatus::default()) };
        state.family_event(&reply(8), 7);
        assert!(state.family_copy.loading && state.family_copy.fresh_for.is_none());
        state.family_event(&reply(7), 7);
        assert_eq!(state.family_copy.fresh_for, Some(7));
        let mut reset = Panel { catalog: Catalog::build(&group(), (7, 91)), ..Default::default() };
        reset.select(8, 10, None);
        assert!(reset.review.is_none());
    }

    #[test]
    fn family_copy_removed_member_invalidates_pending_despite_stale_owners() {
        let mut state = ManageState::default();
        state.family_copy = ready();
        let mut f = group();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&f, (7, 91)).as_ref(), 11, None).unwrap();
        f.members = vec![model::FamilyMember { steam_id: 7, role: model::FamilyRole::Adult, ..Default::default() }];
        state.family_event(
            &Event::Family { steam_id: 7, result: Ok(model::FamilyStatus { family: Some(f), ..Default::default() }) },
            7,
        );
        assert!(state.family_copy.pending.is_none());
        state.family_event(
            &Event::PreferredCopyChanged {
                request_id,
                steam_id: 7,
                family_id: 12,
                app_id: 91,
                lender: 8,
                result: Ok(()),
            },
            7,
        );
        assert!(state.family_copy.notice.is_none());
    }

    #[test]
    fn family_copy_failed_reply_does_not_claim_a_rejection_or_keep_a_stale_preference() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.family_event(
            &Event::PreferredCopyChanged {
                request_id,
                steam_id: 7,
                family_id: 12,
                app_id: 91,
                lender: 8,
                result: Err("synthetic transport error".into()),
            },
            7,
        );
        let panel = &mut state.family_copy;
        assert!(!panel.fresh((7, 91)) && panel.notice_for((7, 91)).is_some());
        assert!(panel.pending.is_none() && !panel.loading);
        panel.catalog = Catalog::build(&group(), (7, 91));
        panel.select(8, 12, None);
        assert!(panel.review.is_none());
    }

    #[test]
    fn family_copy_failure_while_away_is_scoped_until_read_back() {
        let mut state = ManageState::default();
        state.family_copy = ready();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.dismiss_family();
        state.family_details = Some((7, 92));
        state.family_event(
            &Event::PreferredCopyChanged {
                request_id,
                steam_id: 7,
                family_id: 12,
                app_id: 91,
                lender: 8,
                result: Err(String::new()),
            },
            7,
        );
        assert!(state.family_copy.fresh((7, 92)));
        assert!(state.family_copy.notice_for((7, 92)).is_none());
        state.dismiss_family();
        assert!(!state.family_copy.fresh((7, 91)));
        assert!(state.family_copy.notice_for((7, 91)).is_some());
        assert!(state.family_copy.notice_for((9, 91)).is_none());
        state.family_event(
            &Event::Family {
                steam_id: 7,
                result: Ok(model::FamilyStatus { family: Some(group()), ..Default::default() }),
            },
            7,
        );
        assert!(state.family_copy.fresh((7, 91)));
        assert!(state.family_copy.notice_for((7, 91)).is_none());
    }

    #[test]
    fn w39_superseded_exact_preference_reply_while_away_fences_only_its_app() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, target) = state.family_copy.confirm(
            Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        let report = Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            family: Some(group()), ..Default::default()
        }) };
        state.family_event(&report, 7);
        assert_eq!(state.family_copy.superseded.get(&request_id), Some(&target));
        assert!(state.family_copy.fresh((7, 91)));
        state.dismiss_family();
        state.family_details = Some((7, 92));
        let receipt = |family_id, app_id, lender| Event::PreferredCopyChanged {
            request_id, steam_id: 7, family_id, app_id, lender, result: Ok(()),
        };
        state.family_event(&receipt(13, 91, 8), 7);
        state.family_event(&receipt(12, 92, 8), 7);
        assert!(state.family_copy.fresh((7, 92)), "known wrong-app reply is not an unrelated write");
        state.family_event(&receipt(12, 91, 7), 7);
        assert!(state.family_copy.fresh((7, 91)));
        assert_eq!(state.family_copy.superseded.get(&request_id), Some(&target));
        state.family_event(&receipt(12, 91, 8), 7);
        assert!(!state.family_copy.fresh((7, 91)));
        assert!(state.family_copy.fresh((7, 92)));
        assert!(state.family_copy.accepted.is_none());
        assert!(!state.family_copy.superseded.contains_key(&request_id));
        state.family_event(&report, 7);
        assert!(state.family_copy.fresh((7, 91)));
    }

    #[test]
    fn w50_known_pending_request_cannot_fence_another_visible_app() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, target) = state.family_copy.confirm(
            Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.dismiss_family();
        state.family_details = Some((7, 92));
        let reply = |app_id| Event::PreferredCopyChanged {
            request_id, steam_id: 7, family_id: 12, app_id, lender: 8, result: Ok(()),
        };
        state.family_event(&reply(92), 7);
        assert_eq!(state.family_copy.pending, Some((request_id, target)));
        assert!(state.family_copy.fresh((7, 92)));
        assert!(state.family_copy.accepted.is_none());
        state.family_event(&reply(91), 7);
        assert!(state.family_copy.pending.is_none());
        assert!(!state.family_copy.fresh((7, 91)));
        assert!(state.family_copy.fresh((7, 92)));
    }

    #[test]
    fn w39_same_account_inventory_rotation_retires_review_and_old_pending() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let key = std::sync::Arc::new(());
        state.family_event(&Event::InventoryAccess { owner: 7, key: key.clone() }, 7);
        state.family_event(&Event::InventoryAccess { owner: 7, key }, 7);
        assert!(state.family_copy.review.is_some());
        let (request_id, target) = state.family_copy.confirm(
            Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.family_event(&Event::InventoryAccess { owner: 8, key: std::sync::Arc::new(()) }, 7);
        assert!(state.family_copy.pending.is_some());
        state.family_event(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) }, 7);
        assert!(state.family_details.is_none() && state.family_copy.pending.is_none());
        assert!(state.family_copy.review.is_none() && state.family_copy.accepted.is_none());
        assert!(!state.family_copy.fresh((7, 91)));
        assert_eq!(state.family_copy.superseded.get(&request_id), Some(&target));
        let mut panel = ready();
        assert!(panel.revisit(false, 11, None));
        assert!(panel.review.is_none() && panel.return_focus.as_ref().map(|focus| focus.owner) == Some(8));
        assert!(!panel.revisit(true, 12, None));
        assert!(panel.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 12, None).is_none());
    }

    #[test]
    fn family_copy_timeout_on_another_game_only_retires_the_original_choice() {
        let mut p = ready();
        let (request, target) = p.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        p.clear_view();
        p.expire();
        assert!(p.fresh((7, 92)) && p.notice_for((7, 92)).is_none());
        assert!(!p.fresh((7, 91)) && p.notice_for((7, 91)).is_some());
        assert!(!p.receipt(request, target));
        assert!(p.waiting_since.is_none());
        p.begin_reload();
        p.expire();
        assert!(!p.fresh((7, 92)) && !p.loading && p.notice.is_some());
    }

    #[test]
    fn w52_family_timeout_reports_the_first_unblocked_paint_with_one_exact_retirement() {
        let mut panel = ready();
        let (request, target) = panel.confirm(
            Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        let start = std::time::Instant::now();
        panel.waiting_since = Some(start);
        assert!(!panel.expire_if_due(start + FAMILY_REPLY_TIMEOUT - Duration::from_millis(1)));
        assert_eq!(panel.pending, Some((request, target)));

        // show() uses this exact boolean to veto actions on the returning
        // frame, not just on the following retired_input frame.
        assert!(panel.expire_if_due(start + FAMILY_REPLY_TIMEOUT));
        assert!(panel.pending.is_none());
        assert_eq!(panel.superseded.get(&request), Some(&target));
        assert!(panel.fresh((7, 92)) && panel.notice_for((7, 92)).is_none());
        assert!(!panel.fresh(target.key));
        assert!(!panel.expire_if_due(start + FAMILY_REPLY_TIMEOUT));
        assert!(!panel.receipt(request, target), "an old reply cannot own a new review");
    }

    #[test]
    fn family_copy_only_current_receipt_can_resolve_a_retry() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        let receipt = |request_id| Event::PreferredCopyChanged {
            request_id, steam_id: 7, family_id: 12, app_id: 91, lender: 8, result: Ok(()),
        };
        state.family_event(&receipt(request ^ 1), 7);
        assert!(state.family_copy.pending.is_some());
        assert!(state.family_copy.notice_for((7, 91)).is_none());
        assert!(!state.family_copy.fresh((7, 91)) && state.family_copy.fresh((7, 92)));
        state.family_event(&receipt(request), 7);
        assert!(state.family_copy.pending.is_none() && !state.family_copy.fresh((7, 91)));
        let mut readback = group();
        readback.preferred = vec![(91, 8)];
        state.family_copy.verify_accepted((7, 91), Catalog::build(&readback, (7, 91)).as_ref());
        assert!(state.family_copy.notice.is_none(), "owner alone cannot prove the live session");
    }

    fn ready() -> Panel {
        let mut p = Panel { fresh_for: Some(7), catalog: Catalog::build(&group(), (7, 91)), ..Default::default() };
        p.select(8, 10, None);
        p
    }

    #[test]
    fn family_copy_shows_differences_and_never_assumes_complete_dlc() {
        let mut family = group();
        family.shared_dlc_complete = false;
        let book = Catalog::build(&family, (7, 91)).unwrap();
        assert_eq!(book.copies[0].owner, 7);
        assert_eq!(book.common.len(), 1);
        assert!(!book.complete);
        assert_eq!(book.copies[1].extras, vec![(93, "专属".to_owned())]);
        assert!(book.target(7).is_none() && book.target(99).is_none());
    }

    #[test]
    fn w51_family_page_cursor_and_long_action_copy_are_separate() {
        let copy=CopyInfo{owner:8,extras:(1..=8).map(|id|(id,format!("Fixture DLC {id}"))).collect()};
        let (shown,next)=copy.page_cursor(0);
        assert_eq!((shown,next),(0,1));
        assert_eq!(copy.page(shown)[0].0,1);
        assert_eq!(copy.page(next)[0].0,4);
        let (shown,next)=copy.page_cursor(99);
        assert_eq!((shown,next),(2,0));
        assert_eq!(copy.page(shown).len(),2);
        assert_eq!(copy.page(next)[0].0,1);
        assert!(!family_row_overflow(800.0,1.0,140.0,90.0));
        assert!(family_row_overflow(420.0,1.5,310.0,120.0));
        assert!(family_row_overflow(420.0,1.5,40.0,180.0));
        assert!(family_row_overflow(420.0,1.5,500.0,0.0));
    }

    #[test]
    fn w52_family_overflow_keeps_distinct_actionable_owner_labels() {
        let first = CopyInfo { owner: 7, extras: Vec::new() };
        let second = CopyInfo { owner: 8, extras: Vec::new() };
        assert_eq!(first.short_owner_label(), "#7");
        assert_eq!(second.short_owner_label(), "#8");
        // Identical long member names may both overflow; a scrolled-in
        // chooser still identifies the specific copy without its note.
        for scale in [1.0, 1.25, 1.5] {
            let width = 330.0;
            let long_name = 300.0 * scale;
            let select = 48.0 * scale;
            let account = 37.0 * scale;
            assert!(family_row_overflow(width, scale, long_name, select));
            assert!(!family_row_overflow(width, scale, account, select));
            assert!(family_row_overflow(width, scale, account, 180.0 * scale));
            assert!(!family_row_overflow(width, scale, account, 0.0));
        }
    }

    #[test]
    fn w51_family_same_visible_copy_revision_retires_confirm_and_restores_only_exact_owner(){
        let mut state=State::default();
        state.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
        state.apply(&Event::InventoryAccess{owner:7,key:std::sync::Arc::new(())});
        let mut group=group();
        group.members=[7,8].map(|steam_id|model::FamilyMember{
            steam_id,role:model::FamilyRole::Adult,..Default::default()}).to_vec();
        let receipt=|family:Family|Event::Family{steam_id:7,result:Ok(model::FamilyStatus{
            role:model::FamilyRole::Adult,family:Some(family),..Default::default()})};
        state.apply(&receipt(group.clone()));
        let before=Catalog::read(&state,(7,91)).unwrap();
        let mut panel=Panel{fresh_for:Some(7),fresh_family:Some(12),catalog:Some(before.clone()),..Default::default()};
        panel.select(8,10,None);
        // Other app changed, while this app's displayed copy list stayed the same.
        group.shared.push(model::SharedApp{app_id:101,owners:vec![8],..Default::default()});
        state.apply(&receipt(group.clone()));
        let current=Catalog::read(&state,(7,91)).unwrap();
        assert!(before.copies==current.copies && before.scope==current.scope);
        assert!(before.authority.as_ref().unwrap().get(&state).is_none());
        assert!(panel.refresh_roster(&state));
        assert_eq!(panel.return_focus.as_ref().map(|focus| focus.owner), Some(8));
        assert!(panel.review.is_none() && panel.confirm(Some(&current),11,None).is_none());
        panel.select(8,12,None);
        group.members[1].joined=group.members[1].joined.saturating_add(1);
        state.apply(&receipt(group));
        assert!(panel.refresh_roster(&state));
        assert!(panel.return_focus.is_none() && panel.review.is_none() && panel.pending.is_none());
    }

    #[test]
    fn family_copy_confirmation_does_not_follow_a_hover_or_same_frame_move() {
        assert!(!deliberate_confirm(true, false, false, false));
        assert!(!deliberate_confirm(true, true, true, false));
        assert!(!deliberate_confirm(false, false, true, false));
        assert!(deliberate_confirm(true, false, true, false));
        assert!(deliberate_confirm(true, false, false, true));
    }

    #[test]
    fn family_copy_rechecks_common_dlc_identity_and_real_members() {
        let mut family = group();
        family.members = [7, 8].map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).to_vec();
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        let read = |state: &mut State, family: &Family| {
            state.apply(&Event::Family {
                steam_id: 7,
                result: Ok(model::FamilyStatus {
                    family: Some(family.clone()), role: model::FamilyRole::Adult, ..Default::default()
                }),
            });
            Catalog::read(state, (7, 91))
        };
        // A numeric login and roster alone must not authorize a copy review.
        // Publish the same connection identity the live reducer receives.
        assert!(read(&mut state, &family).is_none());
        let connection = std::sync::Arc::new(());
        state.apply(&Event::InventoryAccess { owner: 7, key: connection.clone() });
        let before = read(&mut state, &family).expect("verified connected members and copy catalog");
        assert!(before.scope.as_ref().is_some_and(|scope| scope.has_connection_identity()));
        let arm = |catalog: &Catalog| {
            let mut panel = Panel { fresh_for: Some(7), catalog: Some(catalog.clone()), ..Default::default() };
            panel.select(8, 10, None);
            assert!(panel.review.is_some());
            panel
        };
        // Positive control: same scope, same complete catalog, later confirmation.
        assert!(arm(&before).confirm(Some(&before), 11, None).is_some());
        family.shared_dlc[0].app_id = 94;
        let changed = read(&mut state, &family).expect("changed common DLC still is a legitimate family read");
        assert_eq!(before.scope, changed.scope);
        assert_eq!(before.common.len(), changed.common.len());
        assert_ne!(before.common, changed.common);
        // Refuse because the DLC identity changed, not because the new read lacked authorization.
        assert!(arm(&before).confirm(Some(&changed), 11, None).is_none());
        family.shared_dlc[0].app_id = 92;
        assert!(read(&mut state, &family).as_ref() == Some(&before));
        family.members.retain(|m| m.steam_id != 8);
        // The shared row still names owner 8. The member list no longer does.
        assert!(read(&mut state, &family).is_none());
        assert!(arm(&before).confirm(read(&mut state, &family).as_ref(), 11, None).is_none());
    }

    #[test]
    fn w37_reused_copy_card_retires_armed_confirmation_on_report_change() {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let mut family = group();
        family.members = [7, 8].map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).to_vec();
        state.apply(&Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            family: Some(family), role: model::FamilyRole::Adult, ..Default::default()
        }) });
        let report = |playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 12, apps: vec![model::FamilyRunningApp { app_id: 91, playing_members }],
        };
        let arm = |catalog: &Catalog| {
            let mut panel = Panel { fresh_for: Some(7), catalog: Some(catalog.clone()), ..Default::default() };
            panel.select(8, 10, None);
            assert!(panel.review.is_some());
            panel
        };
        let unknown = Catalog::read(&state, (7, 91)).unwrap();
        assert_eq!(unknown.copy_use(8), CopyUse::Unknown);
        state.apply(&report(vec![]));
        let available = Catalog::read(&state, (7, 91)).unwrap();
        assert_eq!(available.copy_use(8), CopyUse::NotInUseByOther);
        assert!(arm(&available).confirm(Some(&available), 11, None).is_some());
        let mut panel = arm(&available);
        state.apply(&report(vec![]));
        assert!(!panel.refresh_occupancy(&state)); // Equivalent receipt is not a new review.

        state.apply(&report(vec![model::FamilyPlayingMember { member: 8, owner: 8 }]));
        let busy = Catalog::read(&state, (7, 91)).unwrap();
        assert_eq!(busy.copy_use(8), CopyUse::InUse);
        assert!(arm(&available).confirm(Some(&busy), 11, None).is_none()); // Final action alone also re-reads.
        assert!(panel.refresh_occupancy(&state));
        assert!(panel.review.is_none());
        let mut chooser=Panel{catalog:Some(available.clone()),..Default::default()};
        assert!(chooser.refresh_occupancy(&state), "old chooser press retires even without armed review");
        assert!(!chooser.refresh_occupancy(&state), "same current report is stable");
        assert_eq!(panel.return_focus.as_ref().map(|focus| focus.owner), Some(8));
        assert!(panel.confirm(Some(&busy), 11, None).is_none());

        let mut occupied_card = arm(&busy);
        state.apply(&report(vec![]));
        assert!(occupied_card.refresh_occupancy(&state));
        assert!(occupied_card.review.is_none());
        assert_eq!(occupied_card.catalog.unwrap().copy_use(8), CopyUse::NotInUseByOther);

        // Drive the actual repaint consumer through its expired/no-report input
        // without sleeping or backdating the actor's authoritative clock.
        let mut expired = arm(&busy);
        assert!(copy_use_detail(&state, &busy, 8).contains("#8"));
        assert!(expired.replace_occupancy(None));
        assert!(expired.review.is_none());
        assert_eq!(expired.return_focus.as_ref().map(|focus| focus.owner), Some(8));
        let stale = expired.catalog.as_ref().unwrap().clone();
        assert_eq!(stale.copy_use(8), CopyUse::Unknown);
        assert_eq!(copy_use_detail(&state, &stale, 8), t!("Copy use not verified"));
        assert!(stale.occupancy_remedy().is_none());
        assert!(!expired.replace_occupancy(None), "an expired idle frame cannot retire again");
        assert!(expired.confirm(Some(&stale), 11, None).is_none());
    }

    #[test]
    fn w45_family_copy_remedy_requires_a_proven_unused_alternative() {
        let key = (7, 91);
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: key.0, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        let mut family = group();
        family.members = [7, 8, 9, 10, 11].map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).to_vec();
        family.shared[0].owners = vec![8, 9, 10];
        family.preferred = vec![(key.1, 8)];
        let catalogue = |family| Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
            family: Some(family), role: model::FamilyRole::Adult, ..Default::default()
        }) };
        state.apply(&catalogue(family.clone()));
        let report = |playing_members| Event::FamilyRunningApps {
            steam_id: key.0, family_id: 12, apps: vec![model::FamilyRunningApp { app_id: key.1, playing_members }],
        };
        let read = |state: &State| Catalog::read(state, key).unwrap();
        assert_eq!(read(&state).occupancy_remedy(), None);

        let bound = model::FamilyPlayingMember { member: 11, owner: 8 };
        let unknown = model::FamilyPlayingMember { member: 9, owner: 0 };
        state.apply(&report(vec![bound]));
        let partly_used = read(&state);
        assert_eq!(partly_used.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(partly_used.occupancy.as_ref().unwrap().reported_holder(8), Some(11));
        assert_eq!(partly_used.review_target(9).map(|target| target.lender), Some(9));
        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(partly_used), ..Default::default() };
        panel.select(9, 10, None);
        assert!(panel.review.is_some());
        state.apply(&report(vec![bound, unknown]));
        let ambiguous = read(&state);
        assert_eq!(ambiguous.copy_use(10), CopyUse::Unknown);
        assert_eq!(ambiguous.occupancy_remedy(), None);
        assert!(ambiguous.review_target(9).is_none() && ambiguous.review_target(10).is_none());
        assert!(panel.replace_occupancy(ambiguous.occupancy.as_ref()));
        assert!(panel.review.is_none() && panel.pending.is_none());
        let restore = panel.return_focus.as_ref().unwrap();
        assert_eq!(restore.owner, 9);
        assert!(restore.retained_by(&ambiguous));
        let mut other = ambiguous.clone();
        other.launch_epoch = Some(other.launch_epoch.unwrap().wrapping_add(1));
        assert!(!restore.retained_by(&other));
        other = ambiguous.clone();
        other.key.1 += 1;
        assert!(!restore.retained_by(&other));
        panel.select(9, 11, None);
        assert!(panel.review.is_none());
        assert!(panel.confirm(Some(&ambiguous), 12, None).is_none());

        state.apply(&report(vec![bound, unknown, model::FamilyPlayingMember { member: 10, owner: 0 }]));
        let full = read(&state);
        assert_eq!(full.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert_eq!(full.copy_use(9), CopyUse::InUse);
        assert!(full.review_target(10).is_none());
        assert_eq!(full.occupancy.unwrap().reported_holder(9), None);

        // Release updates the existing row in place; it does not execute
        // anything or revive the confirmation from the prior report.
        state.apply(&report(vec![]));
        let released = read(&state);
        assert!(panel.replace_occupancy(released.occupancy.as_ref()));
        assert_eq!(released.copy_use(9), CopyUse::NotInUseByOther);
        assert!(panel.confirm(Some(&released), 13, None).is_none());
        panel.select(9, 14, None);
        assert_eq!(panel.confirm(Some(&released), 15, None).unwrap().1.lender, 9);

        family.shared[0].owners = vec![7, 8, 9];
        state.apply(&catalogue(family));
        state.apply(&report(vec![model::FamilyPlayingMember { member: 11, owner: 7 }]));
        let personal = read(&state);
        assert_eq!(personal.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(personal.review_target(9).is_none(), "never suggest borrowing around a personal copy");
        assert_eq!(personal.copy_use(9), CopyUse::NotInUseByOther,
            "an unused alternative does not overcome occupation of the required personal copy");
    }

    #[test]
    fn m26o_family_unselected_copy_hint_follows_exact_partial_and_full_usage() {
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9]);
        family.preferred.clear();
        w47_copy_catalogue(&mut state, &family);
        let bound = model::FamilyPlayingMember { member: 8, owner: 8 };
        let unbound = model::FamilyPlayingMember { member: 9, owner: 0 };
        w47_copy_running(&mut state, key.1, vec![bound]);
        let partial = Catalog::read(&state, key).unwrap();
        assert_eq!(partial.preferred, PreferredCopyState::Absent);
        assert_eq!(partial.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&partial), vec![9]);
        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(partial), ..Default::default() };
        panel.select(9, 10, None);
        assert!(panel.review.is_some());

        // Spare pool capacity with an unbound player cannot prove a specific
        // unused copy. Re-entry cannot confirm the earlier row or auto-select it.
        w47_copy_running(&mut state, key.1, vec![unbound]);
        let ambiguous = Catalog::read(&state, key).unwrap();
        assert!(ambiguous.waiting_for_exact_copy_use());
        assert_eq!(ambiguous.occupancy_remedy(), None);
        assert!(chooser_actions(&ambiguous).is_empty());
        assert!(panel.replace_occupancy(ambiguous.occupancy.as_ref()));
        assert!(panel.confirm(Some(&ambiguous), 11, None).is_none());

        w47_copy_running(&mut state, key.1, vec![bound, unbound]);
        let full = Catalog::read(&state, key).unwrap();
        assert_eq!(full.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(chooser_actions(&full).is_empty());
        assert!(panel.replace_occupancy(full.occupancy.as_ref()));
        w47_copy_running(&mut state, key.1, vec![bound]);
        let returned = Catalog::read(&state, key).unwrap();
        assert!(panel.replace_occupancy(returned.occupancy.as_ref()));
        assert_eq!(returned.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&returned), vec![9]);
        assert!(panel.confirm(Some(&returned), 12, None).is_none());

        // With a personal required copy, an anonymous report is still unknown.
        // Keep the existing metadata preference policy, never suggest substitution.
        family.shared[0].owners = vec![7, 9];
        w47_copy_catalogue(&mut state, &family);
        w47_copy_running(&mut state, key.1, vec![unbound]);
        let personal = Catalog::read(&state, key).unwrap();
        assert!(personal.has_personal_copy() && personal.waiting_for_exact_copy_use());
        assert_eq!(personal.occupancy_remedy(), None);
        assert!(personal.review_target(9).is_some());
    }

    #[test]
    fn w42_family_two_sources_do_not_infer_idle_or_confirm_across_offline() {
        let key = (7, 91);
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: key.0, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        let mut family = group();
        family.members = [7, 8].into_iter().map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).collect();
        state.apply(&Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
            family: Some(family), role: model::FamilyRole::Adult, ..Default::default()
        }) });
        let book = Catalog::read(&state, key).expect("current family catalogue without a running-app report");
        assert_eq!(book.copies.iter().map(|copy| copy.owner).collect::<Vec<_>>(), [7, 8]);
        assert_eq!((book.copy_use(7), book.copy_use(8)), (CopyUse::Unknown, CopyUse::Unknown));
        assert!(book.target(7).is_none());
        assert_eq!(book.target(8).map(|target| target.lender), Some(8));

        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(book), ..Default::default() };
        panel.select(8, 41, None);
        assert!(panel.review.is_some());
        state.apply(&Event::Link(client::Link::Offline));
        assert!(family::copy_occupancy(&state, key.1).is_none());
        let offline = Catalog::read(&state, key);
        assert!(panel.confirm(offline.as_ref(), 42, None).is_none());
        assert!(panel.pending.is_none(), "an offline review never grants a new copy preference");
    }

    fn w47_copy_fixture(owners: &[SteamId]) -> (State, Family) {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let mut family = group();
        family.members = [7, 8, 9].map(|steam_id| model::FamilyMember {
            steam_id, role: model::FamilyRole::Adult, ..Default::default()
        }).to_vec();
        family.shared[0].owners = owners.to_vec();
        family.preferred = if owners.len() > 1 { vec![(91, 8)] } else { vec![] };
        family.shared_dlc_complete = false;
        family.shared_dlc.clear();
        w47_copy_catalogue(&mut state, &family);
        (state, family)
    }

    fn w47_copy_catalogue(state: &mut State, family: &Family) {
        state.apply(&Event::Family { steam_id: 7, result: Ok(model::FamilyStatus {
            family: Some(family.clone()), role: model::FamilyRole::Adult, ..Default::default()
        }) });
    }

    fn w47_copy_running(state: &mut State, app_id: AppId, playing_members: Vec<model::FamilyPlayingMember>) {
        state.apply(&Event::FamilyRunningApps {
            steam_id: 7, family_id: 12, apps: vec![model::FamilyRunningApp { app_id, playing_members }],
        });
    }


    #[test]
    fn w53_m48j_borrow_readout_retires_only_the_replaced_copy_pool() {
        let key = (7, 91);
        let sibling = (7, 94);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9]);
        // Replacement owner is already a member, so only the catalogue row
        // changes. The roster, connection, AppID and total copy count do not.
        family.members.push(model::FamilyMember {
            steam_id: 10, role: model::FamilyRole::Adult, ..Default::default()
        });
        family.shared.push(model::SharedApp {
            app_id: sibling.1, owners: vec![8, 9], ..Default::default()
        });
        family.preferred.push((sibling.1, 8));
        w47_copy_catalogue(&mut state, &family);
        let busy_preferred = model::FamilyPlayingMember { member: 9, owner: 8 };
        let busy_alternative = model::FamilyPlayingMember { member: 8, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![busy_preferred]);
        w47_copy_running(&mut state, sibling.1, vec![busy_alternative]);
        let before = Catalog::read(&state, key).expect("connected catalogue");
        let other = Catalog::read(&state, sibling).expect("sibling catalogue");
        assert_eq!(before.copy_use(8), CopyUse::InUse);
        assert_eq!(before.copy_use(9), CopyUse::NotInUseByOther);
        assert_eq!(before.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&before), vec![9]);
        assert_eq!(other.copy_use(8), CopyUse::NotInUseByOther);
        assert_eq!(other.copy_use(9), CopyUse::InUse);
        assert!(chooser_actions(&other).is_empty());

        // A reorder alone cannot change which copy is held.
        family.shared[0].owners.reverse();
        w47_copy_catalogue(&mut state, &family);
        assert!(Catalog::read(&state, key).unwrap().occupancy == before.occupancy);

        family.shared[0].owners = vec![8, 10];
        w47_copy_catalogue(&mut state, &family);
        let waiting = Catalog::read(&state, key).expect("new pool, no exact live report");
        assert_eq!(waiting.copies.len(), before.copies.len());
        assert!(before.authority.as_ref().unwrap().get(&state).is_none());
        assert!(waiting.waiting_for_exact_copy_use());
        assert_eq!(waiting.copy_use(8), CopyUse::Unknown);
        assert_eq!(waiting.copy_use(10), CopyUse::Unknown);
        assert!(copy_use_detail(&state, &waiting, 10).contains(t!("Copy use not verified")));
        assert!(chooser_actions(&waiting).is_empty());
        let still_other = Catalog::read(&state, sibling).unwrap();
        assert!(still_other.occupancy == other.occupancy);
        assert_eq!(still_other.copy_use(9), CopyUse::InUse);

        // A report for the withdrawn owner is not proof that the replacement
        // is free, even though that former owner remains a family member.
        w47_copy_running(&mut state, key.1, vec![busy_alternative]);
        let invalid = Catalog::read(&state, key).unwrap();
        assert!(invalid.waiting_for_exact_copy_use());
        assert!(chooser_actions(&invalid).is_empty());

        w47_copy_running(&mut state, key.1, vec![
            busy_preferred, model::FamilyPlayingMember { member: 8, owner: 10 },
        ]);
        let full = Catalog::read(&state, key).unwrap();
        assert_eq!(full.copy_use(10), CopyUse::InUse);
        assert_eq!(full.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(chooser_actions(&full).is_empty());

        w47_copy_running(&mut state, key.1, vec![busy_preferred]);
        let released = Catalog::read(&state, key).unwrap();
        assert_eq!(released.copy_use(8), CopyUse::InUse);
        assert_eq!(released.copy_use(10), CopyUse::NotInUseByOther);
        assert_eq!(chooser_actions(&released), vec![10]);
        assert_eq!(released.preferred, PreferredCopyState::Owner(8));
        assert!(Catalog::read(&state, sibling).unwrap().occupancy == other.occupancy);
    }


    #[test]
    fn m49r_borrowed_block_retires_on_exact_conflicting_personal_receipt() {
        use crate::builtin::library::{FamilyLaunchBlock, family_launch_block};

        let key = (7, 91);
        let epoch = 41;
        let (mut state, group) = w47_copy_fixture(&[8, 9]);
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: key.0, epoch });
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        w47_copy_catalogue(&mut state, &group);
        state.apply(&Event::Apps([key.1, 92].into_iter().map(|app_id| model::OwnedApp {
            app_id, ..Default::default()
        }).collect()));
        state.personas.insert(8, model::Persona {
            steam_id: 8, name: "Old copy fixture".into(), ..Default::default()
        });
        let publish = |state: &mut State, turn, app: Option<AppId>| {
            for apps in [None, Some(std::sync::Arc::new(app.into_iter().collect()))] {
                state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
                    owner: key.0, epoch, turn, apps,
                }));
            }
        };
        let a = model::FamilyPlayingMember { member: 9, owner: 8 };
        let b = model::FamilyPlayingMember { member: 8, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![a, b]);
        let mut sheet = BlockSheet::open(&state, key, 1, 10).expect("occupied borrowed copies");
        let (title, details, review) = sheet.presentation(&state);
        assert_eq!(title, t!("All family copies in use"));
        assert!(!review && details.iter().any(|line| line.contains("Old copy fixture")));

        publish(&mut state, 1, Some(92));
        assert!(state.has_current_catalog_license(92));
        assert!(!state.has_current_catalog_license(key.1));
        w47_copy_running(&mut state, key.1, vec![a]);
        assert!(sheet.observe(&state).is_some(), "the other title must not retire this sheet");
        let (title, _, review) = sheet.presentation(&state);
        assert_eq!(title, t!("Preferred copy in use"));
        assert_eq!(sheet.secondary_action(&state, review), Some(BlockAction::Review));
        let close = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 48.0));
        sheet.last_buttons = Some(BlockButtons {
            frame: 11, scale_bits: 1.0_f32.to_bits(), viewport: egui::ViewportId::ROOT,
            wake: None, close, review: Some(close.translate(egui::vec2(0.0, 50.0))),
            held: Some(BlockAction::Review), scroll_only: false,
        });
        sheet.last_secondary = Some(BlockAction::Review);
        sheet.offset = 24.0;

        publish(&mut state, 2, Some(key.1));
        assert!(state.has_current_catalog_license(key.1));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy),
            "presentation does not change the existing launch check");
        assert!(sheet.observe(&state).is_none());
        let (title, details, review) = sheet.presentation(&state);
        assert_eq!(title, t!("Copy availability unknown"));
        assert!(details.iter().all(|line| !line.contains("Old copy fixture")));
        assert!(!review && sheet.secondary_action(&state, review).is_none());
        assert!(sheet.last_buttons.is_none() && sheet.last_secondary.is_none());
        assert_eq!(sheet.offset, 0.0);
        w47_copy_running(&mut state, key.1, vec![a, b]);
        assert!(BlockSheet::open(&state, key, 1, 12).is_none(), "do not reopen obsolete borrowed details");
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        // Loss of the contradictory receipt cannot revive the old sheet or press.
        publish(&mut state, 3, None);
        assert!(!state.has_current_catalog_license(key.1));
        assert!(sheet.observe(&state).is_none());
        assert!(sheet.witness.is_none());
        assert!(BlockSheet::open(&state, key, 1, 13).is_some(), "fresh entry may use current evidence");

        // Same-title ownership replacement on a fresh open does not revive
        // old borrowed UI, even when an exact report for the new pool arrives first.
        let mut sheet = BlockSheet::open(&state, key, 1, 14).unwrap();
        let mut group = group;
        group.members.push(model::FamilyMember {
            steam_id: 10, role: model::FamilyRole::Adult, ..Default::default()
        });
        group.shared[0].owners = vec![9, 10];
        group.preferred = vec![(key.1, 9)];
        w47_copy_catalogue(&mut state, &group);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 10, owner: 9 }]);
        assert!(sheet.observe(&state).is_none());
        let (_, details, review) = sheet.presentation(&state);
        assert!(details.iter().all(|line| !line.contains("Old copy fixture")));
        assert!(!review && sheet.secondary_action(&state, review).is_none());
    }

    fn m51d_publish_personal(state: &mut State, epoch: u64, turn: u64, app: Option<AppId>) {
        for apps in [None, Some(std::sync::Arc::new(app.into_iter().collect()))] {
            state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
                owner: 7, epoch, turn, apps,
            }));
        }
    }

    #[test]
    fn m51d_exact_personal_receipt_retires_borrowed_confirmation_and_readback() {
        let key = (7, 91);
        let epoch = 51;
        let (mut state, mut group) = w47_copy_fixture(&[8, 9]);
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: key.0, epoch });
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        group.shared.push(model::SharedApp { app_id: 92, owners: vec![8, 9], ..Default::default() });
        group.preferred.push((92, 8));
        w47_copy_catalogue(&mut state, &group);
        state.apply(&Event::Apps([key.1, 92].into_iter().map(|app_id| model::OwnedApp {
            app_id, ..Default::default()
        }).collect()));

        // Holder differs from the copy owner. Only copy 9 can be selected.
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        let book = Catalog::read(&state, key).expect("authenticated borrowed catalogue");
        assert_eq!(book.occupancy.as_ref().unwrap().reported_holder(8), Some(9));
        assert_eq!(book.occupancy.as_ref().unwrap().reported_holder(9), None);
        assert_eq!(chooser_actions(&book), vec![9]);
        let make_manage = || ManageState {
            family_details: Some(key),
            family_copy: Panel {
                fresh_for: Some(key.0), fresh_family: Some(group.id), catalog: Some(book.clone()),
                ..Default::default()
            },
            ..Default::default()
        };

        let mut waiting = make_manage();
        waiting.family_copy.select(9, 10, None);
        let (request_id, old) = waiting.family_copy.confirm(Some(&book), 11, None).unwrap();
        assert_eq!(old.lender, 9);
        waiting.dismiss_family();
        assert_eq!(waiting.family_copy.pending, Some((request_id, old)));

        let mut manage = make_manage();
        manage.family_copy.select(9, 10, None);
        assert_eq!(manage.family_copy.review.unwrap().lender, 9);
        m51d_publish_personal(&mut state, epoch, 1, Some(92));
        assert!(state.has_current_catalog_license(92));
        assert!(Catalog::read(&state, key).as_ref() == Some(&book));

        // An independent personal receipt for this title does not rewrite the
        // Family roster or running report, but it retires the wrong chooser.
        m51d_publish_personal(&mut state, epoch, 2, Some(key.1));
        assert!(state.has_current_catalog_license(key.1));
        assert!(family::copy_occupancy(&state, key.1).is_some());
        let conflicting = Catalog::read(&state, key);
        assert!(manage.family_copy.confirm(conflicting.as_ref(), 11, None).is_none(),
            "a fresh controller confirm must not send the stale borrowed preference");
        assert!(conflicting.is_none(), "do not expose the old borrower rows or their availability");
        assert!(manage.family_copy.pending.is_none());

        // Reopening before the old response doesn't turn it into new consent or
        // present any of the now-disputed borrowed copy details.
        waiting.family_details = Some(key);
        let readback = Event::PreferredCopyChanged {
            request_id, steam_id: key.0, family_id: old.family, app_id: key.1,
            lender: old.lender, result: Ok(()),
        };
        state.apply(&readback);
        waiting.family_event(&readback, key.0);
        let observed = Catalog::read(&state, key);
        waiting.family_copy.verify_accepted(key, observed.as_ref());
        assert!(waiting.family_copy.pending.is_none() && waiting.family_copy.review.is_none());
        assert_eq!(waiting.family_copy.notice_for(key),
            Some(t!("Could not verify the change. Refresh family copies to check your preference.")));

        // Once the sources agree on the personal copy, a different, genuinely
        // new review may choose B. A prior controller A still cannot do it.
        waiting.dismiss_family();
        group.shared[0].owners = vec![7, 9];
        group.preferred = vec![(key.1, 7), (92, 8)];
        let refresh = Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
            family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
        }) };
        state.apply(&refresh);
        waiting.family_event(&refresh, key.0);
        waiting.family_details = Some(key);
        let fresh = Catalog::read(&state, key).expect("current family and personal catalogues agree");
        assert!(fresh.has_personal_copy());
        assert_eq!(fresh.copy_use(9), CopyUse::Unknown);
        waiting.family_copy.catalog = Some(fresh.clone());
        assert!(waiting.family_copy.confirm(Some(&fresh), 13, None).is_none());
        waiting.family_copy.select(9, 14, None);
        assert_eq!(waiting.family_copy.confirm(Some(&fresh), 15, None).unwrap().1.lender, 9);
    }

    #[test]
    fn m51d_late_exact_response_does_not_verify_a_disputed_borrow_after_reopen() {
        let key = (7, 91);
        let epoch = 52;
        let (mut state, group) = w47_copy_fixture(&[8, 9]);
        state.apply(&Event::LaunchEpoch { owner: key.0, epoch });
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        w47_copy_catalogue(&mut state, &group);
        state.apply(&Event::Apps(vec![model::OwnedApp { app_id: key.1, ..Default::default() }]));
        w47_copy_running(&mut state, key.1, vec![]);
        let book = Catalog::read(&state, key).unwrap();
        let mut manage = ManageState {
            family_details: Some(key),
            family_copy: Panel {
                fresh_for: Some(key.0), fresh_family: Some(group.id), catalog: Some(book.clone()),
                ..Default::default()
            },
            ..Default::default()
        };
        manage.family_copy.select(9, 20, None);
        let (request_id, old) = manage.family_copy.confirm(Some(&book), 21, None).unwrap();
        manage.dismiss_family();
        m51d_publish_personal(&mut state, epoch, 1, Some(key.1));
        assert!(state.has_current_catalog_license(key.1));
        manage.family_details = Some(key);
        let result = Event::PreferredCopyChanged {
            request_id, steam_id: key.0, family_id: old.family, app_id: key.1,
            lender: old.lender, result: Ok(()),
        };
        state.apply(&result);
        manage.family_event(&result, key.0);
        assert!(manage.family_copy.accepted.is_some(), "the exact receipt reaches the UI reducer");
        let live = Catalog::read(&state, key);
        manage.family_copy.verify_accepted(key, live.as_ref());
        assert_eq!(manage.family_copy.notice_for(key),
            Some(t!("Could not verify the change. Refresh family copies to check your preference.")));
        assert!(manage.family_copy.review.is_none());
        assert!(manage.family_copy.confirm(live.as_ref(), 22, None).is_none());
    }

    #[test]
    fn m51d_anonymous_occupant_is_not_a_free_alternative_and_back_retires_review() {
        let key = (7, 91);
        let (mut state, group) = w47_copy_fixture(&[8, 9]);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 8, owner: 0 }]);
        let unknown = Catalog::read(&state, key).unwrap();
        assert_eq!(unknown.copy_use(9), CopyUse::Unknown);
        assert_eq!(unknown.occupancy.as_ref().unwrap().reported_holder(9), None);
        assert_eq!(copy_use_detail(&state, &unknown, 9), t!("Copy use not verified"));
        assert!(chooser_actions(&unknown).is_empty());
        let mut manage = ManageState {
            family_details: Some(key),
            family_copy: Panel {
                fresh_for: Some(key.0), fresh_family: Some(group.id), catalog: Some(unknown),
                ..Default::default()
            },
            ..Default::default()
        };
        manage.family_copy.select(9, 30, None);
        assert!(manage.family_copy.review.is_none());
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        let free = Catalog::read(&state, key).unwrap();
        assert_eq!(free.occupancy.as_ref().unwrap().reported_holder(8), Some(9));
        assert_eq!(free.occupancy.as_ref().unwrap().reported_holder(9), None);
        assert_eq!(chooser_actions(&free), vec![9]);
        assert!(manage.family_copy.refresh_occupancy(&state));
        manage.family_copy.select(9, 31, None);
        assert!(manage.family_copy.review.is_some());
        manage.dismiss_family();
        manage.family_details = Some(key);
        manage.family_copy.catalog = Some(free.clone());
        assert!(manage.family_copy.confirm(Some(&free), 32, None).is_none());
        manage.family_copy.select(9, 33, None);
        assert_eq!(manage.family_copy.confirm(Some(&free), 34, None).unwrap().1.lender, 9);
    }

    #[test]
    fn m52b_holder_swap_same_action_geometry_retires_press_and_review() {
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9, 10]);
        for steam_id in [10, 11, 12] {
            group.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        w47_copy_catalogue(&mut state, &group);
        let member = |member, owner| model::FamilyPlayingMember { member, owner };
        w47_copy_running(&mut state, key.1, vec![member(11, 8), member(12, 10)]);
        let before = Catalog::read(&state, key).unwrap();
        let mut panel = Panel {
            fresh_for: Some(key.0), fresh_family: Some(group.id), catalog: Some(before.clone()),
            ..Default::default()
        };
        assert_eq!(chooser_actions(&before), vec![9]);
        assert_eq!(OwnerRow::project(&before, 8), OwnerRow::Preferred);
        assert_eq!(OwnerRow::project(&before, 10), OwnerRow::Unavailable);
        let rect = Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(220.0, 48.0));
        let row = OwnerHit { owner: 9, rect };
        let edge = |pressed| egui::Event::PointerButton {
            pos: rect.center(), button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE, pressed,
        };
        let viewport = egui::ViewportId::ROOT;
        let mut prior = ChooserPaint {
            key, frame: 100, wake: None, viewport,
            actions: chooser_actions(&before), visible: vec![row], held: None,
        };
        assert_eq!(OwnerPointer::from_events(&[edge(true)], false).resolve(row, Some(&prior), true), (false, true));
        prior.frame = 101;
        prior.held = Some(row);
        assert_eq!(OwnerPointer::from_events(&[edge(false)], true).resolve(row, Some(&prior), false), (true, false));

        // Same capacity, same row IDs and same rectangles; only real holder
        // identity changes. The occupancy witness itself must retire the down.
        w47_copy_running(&mut state, key.1, vec![member(12, 8), member(11, 10)]);
        let after = Catalog::read(&state, key).unwrap();
        assert_eq!(chooser_actions(&after), chooser_actions(&before));
        assert_eq!(before.occupancy.as_ref().unwrap().reported_holder(8), Some(11));
        assert_eq!(after.occupancy.as_ref().unwrap().reported_holder(8), Some(12));
        let old_status = copy_use_detail(&state, &before, 8);
        let new_status = copy_use_detail(&state, &after, 8);
        assert!(old_status.contains(&identity::label(&state, 11)));
        assert!(new_status.contains(&identity::label(&state, 12)));
        assert_ne!(old_status, new_status, "display attribution follows exact holder");
        assert_eq!(copy_use_detail(&state, &after, 9), t!("Not in use by another family member"));
        assert_eq!(before.occupancy.as_ref().unwrap().in_use_by_others(), after.occupancy.as_ref().unwrap().in_use_by_others());
        assert!(prior.follows(key, 102, None, viewport)); // geometry alone is insufficient
        let retired = panel.replace_occupancy(after.occupancy.as_ref());
        assert!(retired, "holder-only replacement must retire the held gesture");
        // Same guard used at the actual show() chooser call site.
        let stable = Some(&prior).filter(|paint| !retired && paint.follows(key, 102, None, viewport));
        assert_eq!(OwnerPointer::from_events(&[edge(false)], stable.is_some_and(|p| p.held.is_some()))
            .resolve(row, stable, false), (false, false));
        assert!(panel.review.is_none() && panel.pending.is_none());
        let fresh_paint = ChooserPaint {
            key, frame: 102, wake: None, viewport, actions: chooser_actions(&after),
            visible: vec![row], held: None,
        };
        assert_eq!(OwnerPointer::from_events(&[edge(true), edge(false)], false).resolve(row, Some(&fresh_paint), false), (true, false));
        panel.select(9, 103, None);
        assert!(panel.review.is_some() && panel.pending.is_none());

        // Occupancy moves onto the chosen owner before Confirm. The other
        // copy is now genuinely free, but the old review does not pick it.
        w47_copy_running(&mut state, key.1, vec![member(12, 8), member(11, 9)]);
        let changed = Catalog::read(&state, key).unwrap();
        assert_eq!(chooser_actions(&changed), vec![10]);
        assert_eq!(OwnerRow::project(&changed, 9), OwnerRow::Unavailable);
        assert!(panel.replace_occupancy(changed.occupancy.as_ref()));
        assert!(panel.review.is_none());
        assert_eq!(chooser_return(&changed, &chooser_actions(&changed), Some(&fresh_paint),
            Some(owner_row_id(key, 9)), panel.return_focus.as_ref(), true), Some(owner_row_id(key, 10)));
        assert!(panel.confirm(Some(&changed), 104, None).is_none() && panel.pending.is_none());
        panel.select(10, 105, None);
        let (_, target) = panel.confirm(Some(&changed), 106, None).unwrap();
        assert_eq!(target, Target { key, family: group.id, lender: 10 });
        assert_eq!(Catalog::read(&state, key).unwrap().preferred, PreferredCopyState::Owner(8),
            "local review target is not a borrowed copy or permission change");
    }

    #[test]
    fn m52b_same_numeric_grant_rotation_drops_old_action_without_autoselect() {
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9, 10]);
        group.members.push(model::FamilyMember {
            steam_id: 10, role: model::FamilyRole::Adult, ..Default::default()
        });
        let mut manage = ManageState::default();
        let old_access = Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) };
        state.apply(&old_access);
        manage.family_event(&old_access, key.0);
        let epoch = Event::LaunchEpoch { owner: key.0, epoch: 91 };
        state.apply(&epoch);
        manage.family_event(&epoch, key.0);
        let access = Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) };
        state.apply(&access);
        manage.family_event(&access, key.0);
        let deliver = |state: &mut State, manage: &mut ManageState, group: &Family| {
            let ev = Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
                family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
            }) };
            state.apply(&ev);
            manage.family_event(&ev, key.0);
        };
        deliver(&mut state, &mut manage, &group);
        manage.family_details = Some(key);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 10, owner: 8 }]);
        let original = Catalog::read(&state, key).unwrap();
        manage.family_copy.catalog = Some(original.clone());
        manage.family_copy.select(9, 300, None);
        let (old_request, old_target) = manage.family_copy.confirm(Some(&original), 301, None).unwrap();

        // Same numeric identity but a new authenticated connection witness.
        let replacement = Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) };
        state.apply(&replacement);
        manage.family_event(&replacement, key.0);
        assert!(manage.family_details.is_none() && manage.family_copy.catalog.is_none());
        assert!(manage.family_copy.review.is_none() && manage.family_copy.pending.is_none());
        assert_eq!(manage.family_copy.superseded.get(&old_request), Some(&old_target));
        assert!(original.authority.as_ref().unwrap().get(&state).is_none());
        assert!(manage.family_copy.confirm(Some(&original), 302, None).is_none());

        // Refresh can only restore a read-only chooser. It cannot pick the
        // formerly reviewed copy, even if the report has identical rows.
        deliver(&mut state, &mut manage, &group);
        manage.family_details = Some(key);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 10, owner: 8 }]);
        let fresh = Catalog::read(&state, key).unwrap();
        assert!(original.scope != fresh.scope);
        assert_eq!(chooser_actions(&fresh), chooser_actions(&original));
        manage.family_copy.catalog = Some(fresh.clone());
        assert!(manage.family_copy.review.is_none() && manage.family_copy.pending.is_none());
        assert!(manage.family_copy.confirm(Some(&fresh), 303, None).is_none());
        manage.family_copy.select(10, 304, None);
        let (new_request, new_target) = manage.family_copy.confirm(Some(&fresh), 305, None).unwrap();
        assert_ne!(new_request, old_request);
        assert_eq!(new_target.lender, 10);
        // Old exact UI receipt must not be mistaken for this independent target.
        let old_reply = Event::PreferredCopyChanged {
            request_id: old_request, steam_id: key.0, family_id: old_target.family,
            app_id: key.1, lender: old_target.lender, result: Ok(())
        };
        manage.family_event(&old_reply, key.0);
        assert_eq!(manage.family_copy.pending, Some((new_request, new_target)));
        assert!(manage.family_copy.accepted.is_none());
        assert!(manage.family_copy.notice.is_none());
    }

    #[test]
    fn m52b_block_sheet_same_capacity_new_holder_requires_fresh_review_and_authority() {
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9]);
        for steam_id in [10, 11] {
            group.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        w47_copy_catalogue(&mut state, &group);
        let member = |member, owner| model::FamilyPlayingMember { member, owner };
        w47_copy_running(&mut state, key.1, vec![member(10, 8), member(11, 9)]);
        let mut sheet = BlockSheet::open(&state, key, 1, 40).unwrap();
        assert!(!sheet.presentation(&state).2);
        w47_copy_running(&mut state, key.1, vec![member(10, 8)]);
        assert!(sheet.observe(&state).is_some());
        assert!(sheet.presentation(&state).2);
        let close = Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(200.0, 48.0));
        let review = close.translate(egui::vec2(0.0, 50.0));
        let edge = |pressed| egui::Event::PointerButton {
            pos: review.center(), button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE, pressed,
        };
        let buttons = BlockButtons { frame: 41, scale_bits: 1.42_f32.to_bits(),
            viewport: egui::ViewportId::ROOT, wake: None, close, review: Some(review),
            held: None, scroll_only: false };
        assert_eq!(buttons.gesture(&OwnerPointer::from_events(&[edge(true)], false), BlockAction::Review, true), (false, true));
        sheet.last_buttons = Some(BlockButtons { held: Some(BlockAction::Review), frame: 42, ..buttons });
        sheet.last_secondary = Some(BlockAction::Review);
        sheet.offset = 12.0;
        w47_copy_running(&mut state, key.1, vec![member(11, 8)]);
        assert!(sheet.observe(&state).is_some());
        assert!(sheet.presentation(&state).2);
        assert_eq!(sheet.witness.as_ref().unwrap().pool.reported_holder(8), Some(11));
        assert_eq!(sheet.secondary_action(&state, true), Some(BlockAction::Review));
        assert!(sheet.last_buttons.is_none() && sheet.last_secondary.is_none());
        assert_eq!(sheet.offset, 0.0);
        let next = BlockButtons { frame: 43, ..buttons };
        let close_id = Id::unique("m52b-block-close");
        let (prior, fallback) = next.prior_for(sheet.last_buttons, true, sheet.last_secondary == Some(BlockAction::Review),
            close_id, Some(close_id.with("review")));
        assert!(prior.is_none());
        assert_eq!(fallback, close_id);
        assert_eq!(next.gesture(&OwnerPointer::from_events(&[edge(false)], false), BlockAction::Review, false), (false, false));
        assert_eq!(next.gesture(&OwnerPointer::from_events(&[edge(true), edge(false)], false), BlockAction::Review, false), (true, false));
        // A new exact review offer is still only an inline chooser route;
        // revoking the grant before it is opened must never revive the sheet.
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        assert!(sheet.observe(&state).is_none() && sheet.witness.is_none());
        assert!(!sheet.presentation(&state).2 && sheet.last_buttons.is_none());
        w47_copy_catalogue(&mut state, &group);
        w47_copy_running(&mut state, key.1, vec![member(11, 8)]);
        assert!(sheet.observe(&state).is_none(), "an old sheet cannot revive on a fresh grant");
        assert!(!sheet.presentation(&state).2);
    }

    fn chooser_fixture() -> (State, Family) {
        let (mut state, mut family) = w47_copy_fixture(&[8, 9, 10]);
        family.members.push(model::FamilyMember {
            steam_id: 10, role: model::FamilyRole::Adult, ..Default::default()
        });
        family.shared_dlc_complete = true;
        family.shared_dlc = (100..=103).map(|app_id| model::SharedDlc {
            app_id, parent: 91, name: format!("Fixture DLC #{app_id}"), owners: vec![9],
        }).collect();
        w47_copy_catalogue(&mut state, &family);
        (state, family)
    }

    #[test]
    fn w52_family_chooser_only_selects_live_targets_not_preferred_or_unavailable_text() {
        let key = (7, 91);
        let (mut state, _) = chooser_fixture();
        let unknown = Catalog::read(&state, key).unwrap();
        assert_eq!(OwnerRow::project(&unknown, 8), OwnerRow::Preferred);
        assert_eq!(OwnerRow::project(&unknown, 9), OwnerRow::Unavailable);
        assert_eq!(unknown.copy_use(9), CopyUse::Unknown);
        assert!(chooser_actions(&unknown).is_empty());

        let occupied = model::FamilyPlayingMember { member: 10, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![occupied]);
        let busy = Catalog::read(&state, key).unwrap();
        assert_eq!(busy.copy_use(9), CopyUse::InUse);
        assert_eq!(OwnerRow::project(&busy, 9), OwnerRow::Unavailable);
        assert_eq!(chooser_actions(&busy), [10]);
        let copy = busy.copies.iter().find(|copy| copy.owner == 9).unwrap();
        assert_eq!(copy.page_count(), 2, "an unavailable owner can still have a real DLC paging button");
        let (page, next) = copy.page_cursor(0);
        assert_eq!((page, next), (0, 1));
        assert_eq!(copy.page(next)[0].0, 103);

        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(busy), ..Default::default() };
        panel.select(9, 10, None);
        assert!(panel.review.is_none() && panel.pending.is_none());
        w47_copy_running(&mut state, key.1, vec![]);
        let released = Catalog::read(&state, key).unwrap();
        assert!(panel.replace_occupancy(released.occupancy.as_ref()));
        assert_eq!(chooser_actions(&released), [9, 10]);
        assert!(matches!(OwnerRow::project(&released, 9), OwnerRow::Select(Target { lender: 9, .. })));
        assert!(panel.review.is_none() && panel.pending.is_none(), "the report does not select or write");
        assert_eq!(panel.catalog.as_ref().unwrap().preferred, PreferredCopyState::Owner(8));
        assert!(panel.confirm(Some(&released), 11, None).is_none());
        panel.select(9, 12, None);
        assert!(panel.review.is_some(), "a new deliberate selection can review");
        assert!(panel.pending.is_none(), "selection is still not confirmation");
    }

    #[test]
    fn w52_family_chooser_rehomes_invalid_focus_without_consuming_new_target_as_a() {
        let key = (7, 91);
        let (mut state, mut family) = chooser_fixture();
        w47_copy_running(&mut state, key.1, vec![]);
        let live = Catalog::read(&state, key).unwrap();
        let hint = CopyFocus::new(9, &live);
        let old = Some(owner_row_id(key, 9));
        let prior = ChooserPaint {
            key, frame: 10, wake: None, viewport: egui::ViewportId::ROOT,
            actions: chooser_actions(&live), visible: Vec::new(), held: None,
        };
        assert!(prior.focused_owner(key, old));
        assert!(!prior.focused_owner((7, 92), old));
        assert_eq!(chooser_return(&live, &chooser_actions(&live), Some(&prior), old, None, false), None);
        let occupied = model::FamilyPlayingMember { member: 10, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![occupied]);
        let busy = Catalog::read(&state, key).unwrap();
        for hint in [None, Some(&hint)] {
            assert_eq!(chooser_return(&busy, &chooser_actions(&busy), Some(&prior), old, hint, false),
                Some(owner_row_id(key, 10)));
        }
        let dlc = Some(Id::unique(("family-dlc", key, 9)));
        assert_eq!(chooser_return(&busy, &chooser_actions(&busy), Some(&prior), dlc, None, false), None);
        let mut unknown = busy.clone();
        assert!(unknown.replace_occupancy(None));
        assert_eq!(chooser_return(&unknown, &chooser_actions(&unknown), Some(&prior), old, None, false),
            Some(refresh_row_id(key)));
        assert_eq!(chooser_return(&unknown, &[], None, None, None, true), Some(refresh_row_id(key)));

        family.shared[0].owners.retain(|owner| *owner != 9);
        w47_copy_catalogue(&mut state, &family);
        let removed = Catalog::read(&state, key).unwrap();
        assert_eq!(chooser_return(&removed, &chooser_actions(&removed), Some(&prior), old, Some(&hint), false),
            Some(refresh_row_id(key)));
        assert_ne!(chooser_return(&removed, &chooser_actions(&removed), Some(&prior), old, None, false), old);
    }

    #[test]
    fn w52_family_chooser_rejects_old_touch_after_clip_scale_occupancy_or_cover() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let key = (7, 91);
        let viewport = egui::ViewportId::ROOT;
        let rect = Rect::from_min_size(pos2(24.0, 32.0), vec2(220.0, 64.0));
        let row = OwnerHit { owner: 9, rect };
        let point = rect.center();
        let edge = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let cancel = Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
            phase: TouchPhase::Cancel, pos: point, force: None,
        };
        let mut prior = ChooserPaint {
            key, frame: 15, wake: None, viewport, actions: vec![9, 10], visible: vec![row], held: None,
        };
        let down = OwnerPointer::from_events(&[edge(true)], false);
        assert_eq!(down.resolve(row, Some(&prior), true), (false, true));
        assert_eq!(down.resolve(row, Some(&prior), false), (false, false), "egui must own the down");
        let same_frame_tap = OwnerPointer::from_events(&[edge(true), edge(false), Event::PointerGone], false);
        assert_eq!(same_frame_tap.resolve(row, Some(&prior), false), (true, false));

        prior.held = Some(row);
        assert!(prior.follows(key, 16, None, viewport));
        assert!(!prior.follows(key, 15, None, viewport), "a replay cannot reissue the action");
        assert!(!prior.follows(key, 17, None, viewport), "the chooser was obscured");
        assert!(!prior.follows((7, 92), 16, None, viewport));
        assert_eq!(OwnerPointer::from_events(&[], true).resolve(row, Some(&prior), true), (false, true));
        let up = OwnerPointer::from_events(&[edge(false)], true);
        assert_eq!(up.resolve(row, Some(&prior), false), (true, false));
        for replacement in [
            OwnerHit { rect: rect.translate(vec2(0.0, 2.0)), ..row },
            OwnerHit { rect: Rect::from_min_size(rect.min, vec2(220.0, 96.0)), ..row },
            OwnerHit { owner: 10, ..row },
        ] {
            assert!(replacement.rect.contains(point));
            assert_eq!(up.resolve(replacement, Some(&prior), false), (false, false));
        }
        assert_eq!(up.resolve(row, None, false), (false, false), "replacement/cover passes no stable witness");
        let gone = OwnerPointer::from_events(&[cancel, edge(false)], true);
        assert_eq!(gone.resolve(row, Some(&prior), false), (false, false));
        prior.visible.clear();
        assert_eq!(up.resolve(row, Some(&prior), false), (false, false), "a clipped row was not actionable");
        prior.visible.push(row);
        prior.held = None;
        assert_eq!(up.resolve(row, Some(&prior), false), (false, false), "release cannot resurrect a drained down");
        assert_eq!(down.resolve(row, Some(&prior), true), (false, true), "new independent contact still works");
    }

    #[test]
    fn w52_family_chooser_wraps_passive_long_names_at_scaled_widths() {
        let ctx = egui::Context::default();
        let title = "Fixture library member with a very long descriptive and distinctive title ".repeat(5);
        let unavailable = OwnerRow::Unavailable.description(&title).unwrap();
        let preferred = OwnerRow::Preferred.description(&title).unwrap();
        assert!(unavailable.starts_with(&title) && unavailable.ends_with(t!("Unavailable")));
        assert!(preferred.starts_with(&title) && preferred.ends_with(t!("PREFERRED COPY")));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.5] {
                let visible = family_note_galley(ui.painter(), &unavailable,
                    egui::FontId::proportional(19.0 * scale), egui::Color32::WHITE, 330.0);
                assert!(visible.size().y > 2.0 * 19.0 * scale);
                assert!(visible.size().x <= 331.0 && !visible.elided, "wrapped text stays in the narrow column");
                let unbroken = "SyntheticVeryLongOwnerAndGameName".repeat(30);
                let detail = family_note_galley(ui.painter(), &unbroken,
                    egui::FontId::proportional(19.0 * scale), egui::Color32::WHITE, 330.0);
                assert!(detail.rows.len() > 10 && !detail.elided);
                assert_eq!(detail.text(), unbroken.as_str());
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_family_chooser_b_before_a_keeps_restored_owner_inert_on_the_return_paint() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let key = (7, 91);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.stack.push(Page::GameManage(key.1));
        bp.manage.family_details = Some(key);
        bp.manage.family_copy = ready();
        assert!(bp.cancel_family_review());
        let panel = &mut bp.manage.family_copy;
        assert!(panel.retired_input && panel.review.is_none() && panel.pending.is_none());
        let book = panel.catalog.as_ref().unwrap();
        let restore = chooser_return(book, &chooser_actions(book), None, bp.focus.current, panel.return_focus.as_ref(), true);
        assert_eq!(restore, Some(owner_row_id(key, 8)));
        let book = book.clone();
        assert!(panel.confirm(Some(&book), 11, None).is_none(), "A after B cannot inherit the old confirmation");
        bp.focus.current = restore;
        assert!(bp.cancel_family_review(), "B from a real owner row still closes the chooser");
        assert!(bp.manage.family_details.is_none());
    }

    #[test]
    fn w52_block_sheet_is_dismiss_only_and_never_restores_an_old_witness() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, group) = w47_copy_fixture(&[8]);
        let holder = model::FamilyPlayingMember { member: 9, owner: 8 };
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(key.1));
        bp.set_family_copy_panel(&ctx, &state, key, true);
        assert!(bp.manage.family_block_sheet.is_none(), "no per-game report is not a block witness");
        w47_copy_running(&mut state, key.1, vec![holder]);
        state.personas.insert(9, model::Persona { steam_id: 9, name: "长昵称🚀".repeat(45), ..Default::default() });
        bp.set_family_copy_panel(&ctx, &state, key, true);
        assert_eq!(bp.family_copy_panel_key(), Some(key));
        let sheet = bp.manage.family_block_sheet.as_mut().unwrap();
        assert!(sheet.observe(&state).is_some());
        let witness = sheet.witness.as_ref().unwrap();
        assert_eq!(witness.pool.reported_holder(witness.owners[0]), Some(9));
        assert!(identity::label(&state, 9).chars().count() < 50, "retain ID and sanitize long name");
        assert!(Catalog::read(&state, key).is_none());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        let mut left = group.clone();
        left.members.retain(|m| m.steam_id != 9);
        w47_copy_catalogue(&mut state, &left);
        assert!(sheet.observe(&state).is_none() && sheet.witness.is_none());
        w47_copy_catalogue(&mut state, &group);
        w47_copy_running(&mut state, key.1, vec![holder]);
        assert!(BlockWitness::read(&state, key).is_some());
        assert!(sheet.observe(&state).is_none(), "the same rejoined holder is not the opening witness");
        assert!(bp.cancel_family_review()); // B is handled before any GameManage pop.
        assert_eq!(bp.page(), Page::GameManage(key.1));
        assert!(bp.manage.family_block_sheet.as_ref().unwrap().closing);
        assert!(bp.manage.family_copy.review.is_none() && bp.manage.family_copy.pending.is_none());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        bp.set_family_copy_panel(&ctx, &state, key, true);
        state.apply(&Event::Link(client::Link::Offline));
        assert!(bp.manage.family_block_sheet.as_mut().unwrap().observe(&state).is_none());
        assert!(BlockSheet::open(&state, key, 1, 1).is_none());
    }

    #[test]
    fn w52_block_sheet_replacement_only_allows_deliberate_live_second_copy_review() {
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8]);
        group.members.push(model::FamilyMember { steam_id: 10, role: model::FamilyRole::Adult,
            ..Default::default() });
        w47_copy_catalogue(&mut state, &group);
        let held = model::FamilyPlayingMember { member: 10, owner: 8 };
        w47_copy_running(&mut state, key.1, vec![held]);
        let mut sheet = BlockSheet::open(&state, key, 11, 20).unwrap();
        group.shared[0].owners = vec![9, 8];
        group.preferred = vec![(91, 8)];
        w47_copy_catalogue(&mut state, &group);
        w47_copy_running(&mut state, key.1, vec![held]);
        assert!(sheet.observe(&state).is_none());
        assert!(BlockWitness::read(&state, key).is_none(), "never cover a real second copy with the old block");
        let live = Catalog::read(&state, key).unwrap();
        assert_eq!(chooser_actions(&live), vec![9]);
        let mut chooser = Panel { fresh_for: Some(7), catalog: Some(live.clone()), ..Default::default() };
        assert!(chooser.confirm(Some(&live), 21, None).is_none() && chooser.pending.is_none());
        chooser.select(9, 22, None);
        assert_eq!(chooser.confirm(Some(&live), 23, None).unwrap().1.lender, 9);
        assert_eq!(Catalog::read(&state, key).unwrap().preferred, PreferredCopyState::Owner(8)); // no command was sent.
        let (mut personal, _) = w47_copy_fixture(&[7]);
        w47_copy_running(&mut personal, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 7 }]);
        assert!(BlockWitness::read(&personal, key).is_none(), "a personal copy isn't called borrowed");
    }

    #[test]
    fn w52_family_occupied_sheet_handles_release_and_same_named_owners() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, _) = w47_copy_fixture(&[8, 9]);
        for owner in [8, 9] {
            state.personas.insert(owner, model::Persona { steam_id: owner, name: "同名 emprunteur заёмщик".repeat(4),
                ..Default::default() });
        }
        let held = model::FamilyPlayingMember { member: 8, owner: 8 };
        let other = model::FamilyPlayingMember { member: 9, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![held, other]);
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        let mut sheet = BlockSheet::open(&state, key, 11, 20).expect("full multi-copy pool opens the real sheet");
        let full = sheet.witness.as_ref().unwrap();
        assert_eq!(full.available(), 0);
        assert!(!full.can_review(&state, key));
        let names = full.owner_lines(&state);
        assert_eq!(names.len(), 2);
        assert!(names[0].starts_with("#8 ") && names[1].starts_with("#9 "));
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        sheet.last_buttons = Some(BlockButtons { frame: 20, scale_bits: 1.5_f32.to_bits(), viewport: egui::ViewportId::ROOT,
            wake: None, close: rect, review: None, held: Some(BlockAction::Close), scroll_only: false });

        w47_copy_running(&mut state, key.1, vec![held]);
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy));
        assert!(sheet.observe(&state).is_some());
        assert!(sheet.last_buttons.is_none(), "the old close press cannot open the chooser");
        let released = sheet.witness.as_ref().unwrap();
        assert_eq!(released.available(), 1);
        assert!(released.can_review(&state, key));
        assert_eq!(chooser_actions(&Catalog::read(&state, key).unwrap()), vec![9]);
        assert_eq!(family::copy_source(&state, key.1), family::CopySource::Preferred(8));
        assert!(BlockSheet::open(&state, key, 11, 21).is_none(), "a partial pool cannot open a new block");

        // A report may prove capacity without identifying the unused copy.
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 8, owner: 0 }]);
        assert!(sheet.observe(&state).is_some());
        let ambiguous = sheet.witness.as_ref().unwrap();
        assert_eq!(ambiguous.available(), 1);
        assert!(!ambiguous.can_review(&state, key));
        state.apply(&Event::LoggedIn { steam_id: 10, account: "replacement fixture".into() });
        assert!(sheet.observe(&state).is_none() && sheet.witness.is_none());
        assert!(sheet.last_buttons.is_none());
    }

    #[test]
    fn family_block_recovers_only_on_fresh_same_context_occupancy() {
        let key = (7, 91);
        let (mut state, _) = w47_copy_fixture(&[8, 9]);
        let a = model::FamilyPlayingMember { member: 8, owner: 8 };
        let b = model::FamilyPlayingMember { member: 9, owner: 9 };
        w47_copy_running(&mut state, 91, vec![a, b]);
        let mut sheet = BlockSheet::open(&state, key, 11, 20).unwrap();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        let buttons = BlockButtons { frame: 20, scale_bits: 1.0_f32.to_bits(),
            viewport: egui::ViewportId::ROOT, wake: None, close: rect, review: None,
            held: Some(BlockAction::Close), scroll_only: false };
        sheet.last_buttons = Some(buttons);

        // A contradictory same-game update retires the actual report.
        w47_copy_running(&mut state, 91, vec![a, a]);
        assert!(sheet.observe(&state).is_none());
        let (title, lines, can_review) = sheet.presentation(&state);
        assert_eq!(title, t!("Copy availability unknown"));
        assert_eq!(lines, vec![wait_for_copy_note().to_owned()]);
        assert!(!can_review && sheet.last_buttons.is_none());
        w47_copy_running(&mut state, 92, vec![]);
        assert!(sheet.observe(&state).is_none(), "an unrelated update is not release");
        sheet.last_buttons = Some(buttons);

        w47_copy_running(&mut state, 91, vec![a]);
        assert!(sheet.observe(&state).is_some());
        assert_eq!(sheet.witness.as_ref().unwrap().available(), 1);
        assert!(sheet.presentation(&state).2, "new exact availability is review only");
        assert!(sheet.last_buttons.is_none() && !sheet.open_chooser);
        assert_eq!(family::copy_source(&state, 91), family::CopySource::Preferred(8));

        w47_copy_running(&mut state, 91, vec![a, a]);
        assert!(sheet.observe(&state).is_none());
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        assert!(sheet.observe(&state).is_none() && sheet.witness.is_none());
        w47_copy_running(&mut state, 91, vec![]);
        assert!(sheet.observe(&state).is_none(), "reconnect cannot resurrect the old sheet");
    }

    #[test]
    fn w52_m25d_family_sheet_binds_exact_owner_holder_and_preferred_context() {
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9]);
        // Same display name, distinct owner and actual user; another app with
        // the same title and owners is independently read.
        group.shared[0].name = "Synthetic same game title".into();
        group.shared.push(model::SharedApp { app_id: 92, owners: vec![8, 9],
            name: "Synthetic same game title".into(), ..Default::default() });
        group.preferred.push((92, 8));
        w47_copy_catalogue(&mut state, &group);
        for owner in [8, 9] {
            state.personas.insert(owner, model::Persona { steam_id: owner,
                name: "Synthetic identical member title and very long alias ".repeat(4), ..Default::default() });
        }
        let a = model::FamilyPlayingMember { member: 8, owner: 9 };
        let b = model::FamilyPlayingMember { member: 9, owner: 8 };
        // Reports are aggregate notifications: install both exact rows together.
        state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 12, apps: vec![
            model::FamilyRunningApp { app_id: 91, playing_members: vec![a, b] },
            model::FamilyRunningApp { app_id: 92, playing_members: vec![] },
        ] });
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(key.1));
        bp.set_family_copy_panel(&ctx, &state, key, true);
        let sheet = bp.manage.family_block_sheet.as_mut().unwrap();
        assert!(sheet.observe(&state).is_some());
        let other = Catalog::read(&state, (7, 92)).unwrap();
        assert_eq!(other.copy_use(8), CopyUse::NotInUseByOther);
        let (title, lines, review) = sheet.presentation(&state);
        assert_eq!(title, t!("All family copies in use"));
        assert!(!review);
        let own8 = lines.iter().find(|line| line.starts_with("#8 ")).unwrap();
        let own9 = lines.iter().find(|line| line.starts_with("#9 ")).unwrap();
        assert!(own8.contains(t!("PREFERRED COPY")) && own8.contains("\n") && own8.contains("#9 "));
        assert!(!own9.contains(t!("PREFERRED COPY")) && own9.contains("\n") && own9.contains("#8 "));

        // Partial capacity without named owner remains a passive wait line.
        w47_copy_running(&mut state, 91, vec![model::FamilyPlayingMember { member: 8, owner: 0 }]);
        assert!(sheet.observe(&state).is_some());
        let (title, lines, review) = sheet.presentation(&state);
        assert_eq!(title, t!("Copy availability unknown"));
        assert!(!review && lines.iter().any(|line| line == wait_for_copy_note()));
        for line in lines.iter().filter(|line| line.starts_with('#')) {
            assert!(line.contains(t!("Copy use not verified")) && !line.contains("\n"));
        }
        w47_copy_running(&mut state, 91, vec![b]);
        assert!(sheet.observe(&state).is_some());
        assert!(sheet.presentation(&state).2, "fresh known unused alternative is review-only");
        // A different preferred source and an activity read can arrive between
        // paints. Neither should revive the old modal's action or attribution.
        state.apply(&Event::PreferredCopyChanged { request_id: 5, steam_id: 7,
            family_id: 12, app_id: 91, lender: 9, result: Ok(()) });
        w47_copy_running(&mut state, 91, vec![a]);
        assert!(sheet.observe(&state).is_none());
        let (title, lines, review) = sheet.presentation(&state);
        assert_eq!(title, t!("Copy availability unknown"));
        assert!(!review && lines.len() == 1 && !lines[0].contains('#'));
        assert!(sheet.last_buttons.is_none());
        assert!(bp.cancel_family_review());
        assert_eq!(bp.page(), Page::GameManage(key.1));
        assert!(bp.manage.family_block_sheet.as_ref().unwrap().closing);
        assert!(bp.manage.family_copy.pending.is_none());
        assert_eq!(family::copy_source(&state, 91), family::CopySource::Preferred(9));
    }

    #[test]
    fn w52_m25d_family_sheet_sole_owner_and_actual_localized_body_keep_close() {
        let key = (7, 91);
        let (mut state, _) = w47_copy_fixture(&[8]);
        for owner in [8, 9] {
            state.personas.insert(owner, model::Persona { steam_id: owner,
                name: format!("Synthetic member {owner} with a very long copy label ").repeat(4),
                ..Default::default() });
        }
        w47_copy_running(&mut state, 91, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        let sheet = BlockSheet::open(&state, key, 1, 1).unwrap();
        for lang in [i18n::Lang::English, i18n::Lang::French, i18n::Lang::Spanish, i18n::Lang::Russian, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let (title, details, review) = sheet.presentation(&state);
                assert!(!review);
                assert_eq!(title, t!("Borrowed copy in use"));
                let owner = details.last().unwrap();
                assert!(owner.contains(&identity::label(&state, 8)));
                assert!(owner.contains(&identity::label(&state, 9)));
                let ctx = egui::Context::default();
                let view = Rect::from_min_size(pos2(10.0, 10.0), vec2(760.0, 540.0));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    for scale in [1.0, 1.42, 1.5] {
                        let (_, measure, _, _) = block_sheet_layout_measured(view, scale, 1.0, false, [48.0*scale; 2]);
                        let rows = block_body_rows(ui, title, &details, measure.width(), scale);
                        assert_eq!(rows.len(), details.len()+1);
                        for (row, text) in rows.iter().zip(std::iter::once(title).chain(details.iter().map(String::as_str))) {
                            assert_eq!(row.0.text(), text);
                            assert!(!row.0.elided && row.0.size().x <= measure.width()+1.0);
                        }
                        let gap = 8.0*scale;
                        let h = rows.iter().map(|(g, _)| g.size().y).sum::<f32>() + gap*rows.len().saturating_sub(1) as f32;
                        let close_h = block_button_height(ui, icons::X, t!("Close"), measure.width(), scale);
                        let (card, body, close, next) = block_sheet_layout_measured(view, scale, h, false, [close_h, 48.0*scale]);
                        assert!(next.is_none() && view.contains_rect(card) && body.bottom() < close.top());
                        assert!(block_button_visible(ui, close, card, icons::X, t!("Close"), scale));
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            });
        }
    }

    #[test]
    fn w52_family_occupied_sheet_requires_a_new_contact_for_the_review_button() {
        let close = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        let review = close.translate(vec2(0.0, 60.0));
        let previous = BlockButtons { frame: 3, scale_bits: 1.5_f32.to_bits(), viewport: egui::ViewportId::ROOT, wake: None,
            close, review: None, held: Some(BlockAction::Close), scroll_only: false };
        let current = BlockButtons { frame: 4, review: Some(review), held: None, ..previous };
        assert!(!previous.follows(current), "new actions retire prior geometry");
        let same = BlockButtons { frame: 5, ..current };
        assert!(current.follows(same));
        assert!(!current.follows(BlockButtons { scale_bits: 1.0_f32.to_bits(), ..same }));
        assert!(!current.follows(BlockButtons { review: Some(review.translate(vec2(0.0, 2.0))), ..same }));
        let stale = OwnerPointer { up: Some(review.center()), valid: true, ..Default::default() };
        assert_eq!(current.gesture(&stale, BlockAction::Review, false), (false, false));
        let tap = OwnerPointer { down: Some(review.center()), up: Some(review.center()),
            valid: true, ..Default::default() };
        assert_eq!(current.gesture(&tap, BlockAction::Review, false), (true, false));
        assert_eq!(current.gesture(&tap, BlockAction::Close, false), (false, false));
        let down = OwnerPointer { down: Some(review.center()), held: true, valid: true, ..Default::default() };
        assert_eq!(current.gesture(&down, BlockAction::Review, true), (false, true));
        let bound = BlockButtons { held: Some(BlockAction::Review), ..current };
        assert_eq!(bound.gesture(&stale, BlockAction::Review, false), (true, false));
    }

    #[test]
    fn w53_m44p_scrolled_block_review_retires_touch_but_keeps_the_logical_row() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for (scale, scroll) in [(1.0_f32, false), (1.0, true), (1.5, true)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let view = Rect::from_min_size(pos2(8.0, 8.0), vec2(380.0, 255.0));
            let close_id = Id::unique(("m44p-close", scroll, scale.to_bits()));
            let review_id = close_id.with("review");
            let mut focus = close_id;
            let mut history: Option<BlockButtons> = None;
            let mut offset = 0.0;
            let mut pos = None;
            let mut releases = [false; 6];
            let mut controller_ready = [false; 6];
            let mut selected = [close_id; 6];
            let touch = |pos, pressed| {
                let event = Event::Touch {
                    device_id: TouchDeviceId(1), id: TouchId(1), pos, force: None,
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                };
                let pointer = Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                vec![Event::PointerMoved(pos), event, pointer]
            };
            for n in 0..6 {
                let events = match (n, pos) {
                    (1 | 4, Some(pos)) => touch(pos, true),
                    (3 | 5, Some(pos)) => touch(pos, false),
                    _ => Vec::new(),
                };
                if n == 1 {
                    focus = review_id; // Deliberate navigation to the already painted Review.
                }
                let raw = egui::RawInput { screen_rect: Some(view), events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    let gap = 8.0 * scale;
                    let rows: Vec<_> = (0..14).map(|i| {
                        let ink = egui::Color32::WHITE;
                        (ui.painter().layout_no_wrap(format!("Synthetic borrower {i}"),
                            egui::FontId::proportional(18.0 * scale), ink), ink)
                    }).collect();
                    let text_h = rows.iter().map(|(g, _)| g.size().y).sum::<f32>()
                        + gap * rows.len().saturating_sub(1) as f32;
                    let (_, body, close, review) = block_sheet_layout(view, scale, text_h, true);
                    let mut next = BlockButtons {
                        frame: ctx.cumulative_frame_nr(), scale_bits: scale.to_bits(),
                        viewport: ctx.viewport_id(), wake: None, close, review,
                        held: None, scroll_only: false,
                    };
                    let (prior, fallback) = next.prior_for(history, review.is_some(), true, close_id, Some(focus));
                    if prior.is_none() {
                        focus = fallback;
                    }
                    let scrolling = super::super::move_ui::paint_move_review_body(
                        ui, body, close_id.with("body"), rows, text_h, gap,
                        if n == 2 && scroll { 60.0 } else { 0.0 }, true, false, &mut offset,
                    );
                    if let Some(review) = review {
                        pos = Some(review.center());
                        if !scrolling {
                            let button = ui.interact(review, review_id, egui::Sense::click());
                            let pointer = ui.input(|input| OwnerPointer::from_events(
                                &input.events, prior.is_some_and(|p| p.held.is_some()),
                            ));
                            if let Some(prior) = prior {
                                let (released, held) = prior.gesture(
                                    &pointer, BlockAction::Review, button.is_pointer_button_down_on(),
                                );
                                next.held = held.then_some(BlockAction::Review);
                                releases[n] = released && button.clicked();
                                controller_ready[n] = focus == review_id;
                            }
                        }
                    }
                    let retain_review = focus == review_id && (prior.is_some() || fallback == review_id);
                    history = next.after_paint(review.is_some(), scrolling, retain_review);
                    selected[n] = focus;
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            assert!(pos.is_some(), "the real compact layout must fit the Review button");
            assert_eq!(offset > 0.0, scroll, "the stick must actually move the overflow body");
            assert_eq!(selected[3], review_id, "first stable paint must keep exact logical Review");
            assert_eq!(releases[3], !scroll, "scroll retires the previous physical contact only");
            assert_eq!(controller_ready[3], !scroll, "no A edge on an unarmed recovery paint");
            assert!(controller_ready[4] && releases[5], "fresh controller or touch may act after recovery");
        }
    }

    #[test]
    fn w53_m44p_block_review_scroll_witness_never_follows_a_replacement() {
        let close_id = Id::unique("m44p-close");
        let review_id = close_id.with("review");
        let close = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        let before = BlockButtons {
            frame: 10, scale_bits: 1.0_f32.to_bits(), viewport: egui::ViewportId::ROOT,
            wake: None, close, review: Some(close.translate(vec2(0.0, 60.0))),
            held: Some(BlockAction::Review), scroll_only: false,
        };
        let scrolled = before.after_paint(true, true, true).unwrap();
        assert!(scrolled.held.is_none(), "focus-only state must not save a held touch");
        assert!(before.after_paint(true, true, false).is_none());
        assert!(before.after_paint(false, true, true).is_none());
        let stable = BlockButtons { frame: 11, held: None, ..before };
        let check = |current: BlockButtons, active, same_action, focus| {
            let (prior, fallback) = current.prior_for(Some(scrolled), active, same_action, close_id, focus);
            assert!(prior.is_none());
            fallback
        };
        assert_eq!(check(stable, true, true, Some(review_id)), review_id);
        // Bad report, all copies busy or a replacement sheet/action: the live
        // draw either resets history, changes the action or has no Review row.
        assert_eq!(check(stable, true, false, Some(review_id)), close_id);
        assert_eq!(check(BlockButtons { review: None, ..stable }, true, true, Some(review_id)), close_id);
        assert_eq!(check(stable, false, true, Some(review_id)), close_id); // Covered/disabled.
        assert_eq!(check(stable, true, true, Some(close_id)), close_id); // Never steals focus.
        assert_eq!(check(BlockButtons { frame: 12, ..stable }, true, true, Some(review_id)), close_id);
        assert_eq!(check(BlockButtons { scale_bits: 1.5_f32.to_bits(), ..stable }, true, true, Some(review_id)), close_id);
        let (prior, fallback) = stable.prior_for(None, true, true, close_id, Some(review_id));
        assert!(prior.is_none());
        assert_eq!(fallback, close_id); // Account/family/source invalidation retired history.
    }

    #[test]
    fn w52_resume_raw_touch_cannot_complete_old_family_occupancy_review() {
        use crate::odin_resume::Action;
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let (input, publish) = Input::test_pair();
        ctx.data_mut(|d| d.insert_temp(Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let close = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        let review = close.translate(vec2(0.0, 60.0));
        let pos = review.center();
        let filter = |events: Vec<Event>, held: bool| {
            let mut raw = egui::RawInput { events, ..Default::default() };
            Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
            OwnerPointer::from_events(&raw.events, held)
        };
        let touch = |phase| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
            phase, pos, force: None };
        let pointer = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let before = BlockButtons { frame: 10, scale_bits: 1.5_f32.to_bits(), viewport: egui::ViewportId::ROOT,
            wake: Some(input.stamp()), close, review: Some(review), held: None, scroll_only: false };
        let down = filter(vec![touch(TouchPhase::Start), pointer(true)], false);
        assert_eq!(before.gesture(&down, BlockAction::Review, true), (false, true));
        let held = BlockButtons { held: Some(BlockAction::Review), ..before };

        publish(Action::PrepareForSleep);
        assert!(Input::output_blocked(&ctx));
        let cancelled = filter(vec![], true);
        assert_eq!(held.gesture(&cancelled, BlockAction::Review, false), (false, false));
        publish(Action::Resume);
        Input::output_cleanup(&ctx, input.stamp());
        assert!(Input::output_blocked(&ctx));
        Input::output_witness(&ctx, input.stamp(), true, false);
        assert!(!Input::output_blocked(&ctx));
        let after = BlockButtons { frame: 11, wake: Some(input.stamp()), held: None, ..before };
        assert!(!held.follows(after), "review lease must be retired even with identical geometry");
        let release = filter(vec![touch(TouchPhase::End), pointer(false)], true);
        assert!(release.up.is_none(), "raw wake filter must remove the old pointer projection");
        assert_eq!(held.gesture(&release, BlockAction::Review, false), (false, false));
        assert_eq!(after.gesture(&release, BlockAction::Review, false), (false, false));

        // The replacement visit is not permanently disabled: a wholly new
        // contact on the same real review row may be independently accepted.
        let fresh = filter(vec![touch(TouchPhase::Start), pointer(true)], false);
        assert_eq!(after.gesture(&fresh, BlockAction::Review, true), (false, true));
        let bound = BlockButtons { held: Some(BlockAction::Review), ..after };
        let up = filter(vec![touch(TouchPhase::End), pointer(false)], true);
        assert_eq!(bound.gesture(&up, BlockAction::Review, false), (true, false));
        assert_eq!(bound.gesture(&up, BlockAction::Close, false), (false, false));
    }

    #[test]
    fn m54l_covered_or_unusable_family_sheet_cannot_claim_foreground_focus() {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_size(pos2(8.0, 8.0), vec2(760.0, 540.0));
        let close_id = Id::unique("m54l-family-close");
        let review_id = close_id.with("review");
        let foreground = Id::unique("m54l-foreground-control");
        let mut cases = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(viewport), ..Default::default()
        }, |_| {
            let (_, _, close, review) = block_sheet_layout(viewport, 1.5, 800.0, true);
            let witness = BlockButtons { frame: 40, scale_bits: 1.5_f32.to_bits(),
                viewport: ctx.viewport_id(), wake: None, close, review,
                held: Some(BlockAction::Review), scroll_only: false };
            let next = BlockButtons { frame: 41, held: None, ..witness };
            let (prior, fallback) = next.prior_for(Some(witness), false, true, close_id, Some(foreground));
            cases.push(("covered", prior.is_none(), BlockButtons::focus_offer(false, prior, close_id, fallback),
                (None, None)));
            // A body too short for any target must not propose an invisible Close.
            let short = Rect::from_min_size(viewport.min, vec2(viewport.width(), 36.0));
            let (_, _, clipped_close, _) = block_sheet_layout(short, 1.5, 800.0, false);
            let admitted = clipped_close.height() >= paint::MIN_HIT_TARGET_PX;
            let (prior, fallback) = next.prior_for(None, admitted, false, close_id, Some(foreground));
            cases.push(("unusable Close", !admitted && prior.is_none(),
                BlockButtons::focus_offer(admitted, prior, close_id, fallback), (None, None)));
            // After the cover the old Review press is retired; the visible
            // sheet may claim Close only on its newly active frame.
            let (prior, fallback) = next.prior_for(None, true, true, close_id, Some(review_id));
            cases.push(("reveal", prior.is_none(),
                BlockButtons::focus_offer(true, prior, close_id, fallback), (Some(close_id), Some(close_id))));
            let (prior, fallback) = next.prior_for(Some(witness), true, true, close_id, Some(review_id));
            cases.push(("live review", prior.is_some(),
                BlockButtons::focus_offer(true, prior, close_id, fallback), (Some(close_id), None)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        for (phase, witness_ok, offer, expected) in cases {
            assert!(witness_ok, "{phase}: unexpected input witness");
            assert_eq!(offer, expected, "{phase}: wrong foreground focus offer");
        }
    }

    #[test]
    fn w52_block_sheet_keeps_wrapped_body_separate_from_close_at_ui_scales() {
        for (width, height, s) in [(320.0, 200.0, 1.5), (768.0, 432.0, 1.0), (1353.0, 761.0, 1.42)] {
            let view = Rect::from_min_size(pos2(5.0, 22.0), vec2(width, height));
            for review in [false, true] {
                let (card, body, close, second) = block_sheet_layout(view, s, 2000.0, review);
                assert!(view.contains_rect(card) && card.contains_rect(body) && card.contains_rect(close));
                assert!(body.height() > 0.0 && body.bottom() < close.top());
                assert!(close.height() >= paint::MIN_HIT_TARGET_PX);
                if let Some(second) = second {
                    assert!(card.contains_rect(second) && close.bottom() < second.top());
                    assert!(second.height() >= paint::MIN_HIT_TARGET_PX);
                }
            }
        }
    }

    #[test]
    fn w52_family_measured_footer_keeps_close_when_review_cannot_fit() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0_f32, 1.25, 1.5] {
                let view = Rect::from_min_size(pos2(10.0, 10.0), vec2(760.0, 540.0));
                let (_, measure, _, _) = block_sheet_layout_measured(view, s, 1.0, true, [48.0*s; 2]);
                let desired = [block_button_height(ui, icons::X, t!("Close"), measure.width(), s),
                    block_button_height(ui, icons::STACK, t!("View copies"), measure.width(), s)];
                let (card, body, close, review) = block_sheet_layout_measured(view, s, 1200.0, true, desired);
                let review = review.expect("room for both actual footer actions");
                assert!(body.bottom() < close.top() && close.bottom() < review.top());
                assert!(block_button_visible(ui, close, card, icons::X, t!("Close"), s));
                assert!(block_button_visible(ui, review, card, icons::STACK, t!("View copies"), s));
                let compact = Rect::from_min_size(view.min, vec2(320.0, 180.0));
                let (card, body, close, review) = block_sheet_layout_measured(compact, s, 1200.0, true,
                    [48.0*s, 400.0*s]);
                assert!(review.is_none() && card.contains_rect(close) && body.bottom() <= close.top());
                assert!(close.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(!block_button_visible(ui, close, Rect::from_min_max(card.min,
                    pos2(card.right(), close.center().y)), icons::X, t!("Close"), s));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w47_sole_borrowed_wait_has_a_live_deadline_but_no_preference_action() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, _) = w47_copy_fixture(&[8]);
        w47_copy_running(&mut state, 92, vec![]);
        let unreported = visible_copies(&state, key);
        assert!(unreported.report.is_none(), "no exact per-app report");
        assert_eq!(unreported.sole.unwrap().usage, CopyUse::Unknown);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        let busy = visible_copies(&state, key);
        let report = busy.report.expect("fresh connected sole-copy report");
        assert!(busy.sole.unwrap().wait_for_availability());
        let remaining = report.deadline.saturating_duration_since(Instant::now());
        assert!(remaining > Duration::ZERO && remaining <= Duration::from_secs(120));
        let other_viewer = visible_copies(&state, (9, key.1));
        assert!(other_viewer.report.is_none() && other_viewer.sole.is_none());
        assert!(Catalog::read(&state, key).is_none(), "readout is not a preference grant");
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        w47_copy_running(&mut state, key.1, vec![]);
        let idle = visible_copies(&state, key);
        assert!(idle.report.is_some());
        assert!(!idle.sole.unwrap().wait_for_availability());
        assert_eq!(family_launch_block(&state, key.1), None, "a negative check is not a license");
        state.apply(&Event::Link(client::Link::Offline));
        let offline = visible_copies(&state, key);
        assert!(offline.report.is_none() && offline.sole.is_none());
        assert!(Catalog::read(&state, key).is_none());
    }

    #[test]
    fn w52_sole_copy_keeps_role_usage_and_offline_separate() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, _) = w47_copy_fixture(&[7]);
        let missing = visible_copies(&state, key).sole.unwrap();
        assert_eq!(missing, SoleCopyReadout {
            role: SoleCopyRole::Personal,
            usage: CopyUse::Unknown,
        });
        assert!(!missing.wait_for_availability());
        assert!(missing.text().contains(t!("Copy use not verified")));

        w47_copy_running(&mut state, key.1, vec![]);
        let idle = visible_copies(&state, key).sole.unwrap();
        assert_eq!(idle.role, SoleCopyRole::Personal);
        assert_eq!(idle.usage, CopyUse::NotInUseByOther);
        assert!(idle.text().starts_with(t!("You")));

        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 7 }]);
        let occupied = visible_copies(&state, key).sole.unwrap();
        assert_eq!(occupied.usage, CopyUse::InUse);
        assert!(!occupied.wait_for_availability(), "this is not a borrowed copy");
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        let (mut borrowed, _) = w47_copy_fixture(&[8]);
        w47_copy_running(&mut borrowed, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        let occupied = visible_copies(&borrowed, key).sole.unwrap();
        assert_eq!(occupied.role, SoleCopyRole::Borrowed);
        assert!(occupied.wait_for_availability());
        assert!(occupied.text().starts_with(t!("Borrowed")));
        borrowed.apply(&Event::Link(client::Link::Offline));
        let offline = visible_copies(&borrowed, key);
        assert!(offline.sole.is_none() && offline.report.is_none());
    }

    #[test]
    fn w52_same_game_owner_change_requires_new_activity_and_discards_warm_review() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8]);
        let mut manage = ManageState::default();
        manage.family_details = Some(key);
        let apply_catalogue = |state: &mut State, manage: &mut ManageState, group: &Family| {
            let event = Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
                family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
            }) };
            state.apply(&event);
            manage.family_event(&event, key.0);
        };
        apply_catalogue(&mut state, &mut manage, &group);
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 9, owner: 8 }]);
        assert!(visible_copies(&state, key).sole.is_some_and(SoleCopyReadout::wait_for_availability));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        manage.family_copy.begin_reload();
        assert_eq!(manage.family_copy.summary(&state, key.1), identity::current(&state).unwrap());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse),
            "a display refresh cannot clear a proven launch block");

        group.shared[0].owners = vec![8, 9];
        apply_catalogue(&mut state, &mut manage, &group);
        assert!(visible_copies(&state, key).report.is_none());
        assert!(manage.family_copy.summary(&state, key.1).contains(t!("Copy use not verified")));
        let unresolved = Catalog::read(&state, key).unwrap();
        assert_eq!(unresolved.copy_use(8), CopyUse::Unknown);
        assert_eq!(unresolved.copy_use(9), CopyUse::Unknown);

        w47_copy_running(&mut state, key.1, vec![]);
        let idle = Catalog::read(&state, key).unwrap();
        assert_eq!(idle.copy_use(8), CopyUse::NotInUseByOther);
        assert_eq!(idle.copy_use(9), CopyUse::NotInUseByOther);
        assert_eq!(family_launch_block(&state, key.1), None, "absence of a negative block is not a license");
        manage.family_copy.catalog = Some(idle);
        manage.family_copy.select(8, 10, None);
        assert!(manage.family_copy.review.is_some());

        group.shared[0].owners = vec![9];
        apply_catalogue(&mut state, &mut manage, &group);
        let new = Catalog::read(&state, key);
        assert!(new.is_none(), "a sole copy no longer has a preferred-copy chooser");
        assert!(manage.family_copy.return_focus.is_none() && manage.family_copy.retired_input);
        assert!(manage.family_copy.confirm(new.as_ref(), 11, None).is_none());
        let summary = manage.family_copy.summary(&state, key.1);
        assert!(summary.contains(t!("Copy use not verified")) && !summary.contains("#8"));

        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 8, owner: 9 }]);
        assert!(visible_copies(&state, key).sole.is_some_and(SoleCopyReadout::wait_for_availability));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
    }

    #[test]
    fn w52_borrowed_alternative_needs_a_current_exact_release_and_a_new_press() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9]);
        for steam_id in [10, 11] {
            group.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        group.shared.push(model::SharedApp { app_id: 92, owners: vec![9], ..Default::default() });
        w47_copy_catalogue(&mut state, &group);
        for steam_id in [8, 9] {
            state.personas.insert(steam_id, model::Persona {
                steam_id, name: "Same fixture name".into(), ..Default::default()
            });
        }
        assert_ne!(identity::label(&state, 8), identity::label(&state, 9));

        let a = model::FamilyPlayingMember { member: 10, owner: 8 };
        let b = model::FamilyPlayingMember { member: 11, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![a, b]);
        let full = Catalog::read(&state, key).unwrap();
        assert_eq!(full.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(full.review_target(9).is_none());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        // A different device releasing its own session, or an empty report
        // for another app, cannot release either of these copies.
        let epoch = state.launch_epoch;
        for blocked in [true, false] {
            state.apply(&Event::OtherDevicePlaying {
                owner: key.0, epoch, blocked: Some(blocked), app_id: Some(key.1),
            });
        }
        w47_copy_running(&mut state, 92, vec![]);
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        // The exact release of B is actionable, but it does not switch
        // preference or make the still-borrowed A playable.
        w47_copy_running(&mut state, key.1, vec![a]);
        let released = Catalog::read(&state, key).unwrap();
        assert_eq!(released.preferred, PreferredCopyState::Owner(8));
        assert_eq!(released.copy_use(8), CopyUse::InUse);
        assert_eq!(released.copy_use(9), CopyUse::NotInUseByOther);
        assert_eq!(released.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy));
        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(released), ..Default::default() };
        panel.select(9, 10, None);
        assert_eq!(panel.review.as_ref().map(|review| review.lender), Some(9));

        // Drive the same expiry projection passed to paint without sleeping.
        assert!(panel.replace_occupancy(None));
        let expired = panel.catalog.as_ref().unwrap().clone();
        assert!(expired.waiting_for_exact_copy_use());
        assert!(expired.review_target(9).is_none());
        assert!(panel.return_focus.as_ref().is_some_and(|focus| focus.owner == 9 && focus.retained_by(&expired)));
        panel.select(9, 11, None);
        assert!(panel.confirm(Some(&expired), 12, None).is_none());
        assert!(panel.pending.is_none());

        // A member departure invalidates the entire old report even if the
        // remaining catalogue still lists the same two owners.
        group.members.retain(|member| member.steam_id != 11);
        w47_copy_catalogue(&mut state, &group);
        assert!(panel.refresh_roster(&state));
        assert!(panel.return_focus.is_none());
        let changed = Catalog::read(&state, key).unwrap();
        assert!(changed.waiting_for_exact_copy_use() && changed.review_target(9).is_none());

        w47_copy_running(&mut state, key.1, vec![a]);
        let current = Catalog::read(&state, key).unwrap();
        assert!(panel.refresh_occupancy(&state));
        assert!(panel.confirm(Some(&current), 13, None).is_none());
        panel.select(9, 14, None);
        let (_, target) = panel.confirm(Some(&current), 15, None).unwrap();
        assert_eq!((target.key, target.lender), (key, 9));
        assert_eq!(Catalog::read(&state, key).unwrap().preferred, PreferredCopyState::Owner(8),
            "review only produces an exact target; no service mutation or readback was performed");
    }

    #[test]
    fn w52_m28k_last_borrowable_copy_retires_armed_review_and_live_detail() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut group) = w47_copy_fixture(&[8, 9]);
        let mut projection = identity::FamilyRecheck::default();
        let a = model::FamilyPlayingMember { member: 8, owner: 8 };
        let b = model::FamilyPlayingMember { member: 9, owner: 9 };

        w47_copy_running(&mut state, key.1, vec![a]);
        let one_left = Catalog::read(&state, key).unwrap();
        assert_eq!(chooser_actions(&one_left), vec![9]);
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy));
        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(one_left), ..Default::default() };
        panel.select(9, 10, None);
        assert!(panel.review.is_some());

        w47_copy_running(&mut state, key.1, vec![a, b]);
        let full = Catalog::read(&state, key).unwrap();
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        assert_eq!(full.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(chooser_actions(&full).is_empty());
        assert!(panel.confirm(Some(&full), 11, None).is_none());
        assert!(panel.pending.is_none());
        let detail = identity::family_detail(&state, key.1, &mut projection).unwrap();
        assert_eq!(detail.occupancy, t!("All family copies in use"));
        assert!(detail.needs_family);

        w47_copy_running(&mut state, key.1, vec![a, model::FamilyPlayingMember { owner: 8, ..b }]);
        let invalid = Catalog::read(&state, key).unwrap();
        assert!(invalid.occupancy.is_none() && chooser_actions(&invalid).is_empty());
        let detail = identity::family_detail(&state, key.1, &mut projection).unwrap();
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert!(detail.remedy.is_some(), "an invalid row is not a free copy");

        group.members.retain(|member| member.steam_id != 9);
        group.shared[0].owners = vec![8];
        group.preferred.clear();
        w47_copy_catalogue(&mut state, &group);
        assert!(panel.refresh_roster(&state));
        w47_copy_running(&mut state, key.1, vec![a, b]);
        let reduced = visible_copies(&state, key);
        assert!(reduced.report.is_none());
        assert_eq!(reduced.sole.unwrap().usage, CopyUse::Unknown);
        assert!(Catalog::read(&state, key).is_none(), "a sole owner has no chooser");

        w47_copy_running(&mut state, key.1, vec![a]);
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        state.apply(&Event::Link(client::Link::Offline));
        let detail = identity::family_detail(&state, key.1, &mut projection).unwrap();
        assert_eq!(detail.occupancy, t!("Family sharing cannot be checked offline."));
        assert_eq!(detail.remedy, Some(identity::FamilyRemedy::NoAction));
        assert!(visible_copies(&state, key).report.is_none());
    }

    #[test]
    fn w52_borrowed_reconnect_cannot_inherit_confirm_or_assume_a_first_report() {
        let key = (7, 91);
        let (mut state, group) = w47_copy_fixture(&[8, 9]);
        let mut manage = ManageState::default();
        manage.family_details = Some(key);
        let catalogue = Event::Family { steam_id: key.0, result: Ok(model::FamilyStatus {
            family: Some(group), role: model::FamilyRole::Adult, ..Default::default()
        }) };
        // Establish the initial actor incarnation (LaunchEpoch retires any
        // previous catalogue). A real nonempty holder on copy 8 allows an
        // unused copy 9 to be reviewed without assuming a whole pool is idle.
        let old_epoch = state.launch_epoch + 1;
        let old_connection = state.inventory_access.as_ref().unwrap().clone();
        let old_access = Event::InventoryAccess { owner: key.0, key: old_connection.clone() };
        for event in [
            Event::LaunchEpoch { owner: key.0, epoch: old_epoch },
            old_access.clone(),
            catalogue.clone(),
        ] {
            state.apply(&event);
            manage.family_event(&event, key.0);
        }
        let old_holder = model::FamilyPlayingMember { member: 8, owner: 8 };
        w47_copy_running(&mut state, key.1, vec![old_holder]);
        let previous = Catalog::read(&state, key).expect("initial signed catalogue and connection");
        assert_eq!(previous.copy_use(8), CopyUse::InUse);
        assert_eq!(previous.occupancy.as_ref().unwrap().reported_holder(8), Some(8));
        assert_eq!(previous.copy_use(9), CopyUse::NotInUseByOther);
        manage.family_copy.catalog = Some(previous.clone());
        manage.family_copy.select(9, 10, None);
        assert!(manage.family_copy.review.is_some());

        // LoggedIn alone does not move Link from Offline to Online. A late
        // prior-generation credential/catalogue delivered while offline must
        // not be admitted by State, even though the SteamID has not changed.
        for event in [
            Event::Link(client::Link::Offline),
            Event::LoggedIn { steam_id: key.0, account: "fixture".into() },
            old_access,
            catalogue.clone(),
        ] {
            state.apply(&event);
            manage.family_event(&event, key.0);
        }
        assert!(!state.online());
        assert!(state.family.is_none() && state.inventory_access.is_none());
        assert!(Catalog::read(&state, key).is_none());
        assert!(family::copy_occupancy(&state, key.1).is_none());
        assert!(previous.authority.as_ref().unwrap().get(&state).is_none());
        assert!(manage.family_details.is_none());
        assert!(manage.family_copy.return_focus.is_none() && manage.family_copy.retired_input);
        assert!(manage.family_copy.review.is_none() && manage.family_copy.pending.is_none());

        // The real reconnect actor publishes Online, same-account LoggedIn,
        // a new LaunchEpoch, then connected() issues a fresh InventoryAccess
        // and reloads Family. None of the pre-catalogue steps authorizes a copy.
        for event in [
            Event::Link(client::Link::Online),
            Event::LoggedIn { steam_id: key.0, account: "fixture".into() },
            Event::LaunchEpoch { owner: key.0, epoch: old_epoch + 1 },
        ] {
            state.apply(&event);
            manage.family_event(&event, key.0);
            assert!(Catalog::read(&state, key).is_none());
            assert!(family::copy_occupancy(&state, key.1).is_none());
        }
        assert!(state.online() && state.launch_epoch > old_epoch);
        let connection = std::sync::Arc::new(());
        assert!(!std::sync::Arc::ptr_eq(&old_connection, &connection));
        let access = Event::InventoryAccess { owner: key.0, key: connection.clone() };
        state.apply(&access);
        manage.family_event(&access, key.0);
        assert!(state.inventory_access.as_ref().is_some_and(|key| std::sync::Arc::ptr_eq(key, &connection)));
        assert!(Catalog::read(&state, key).is_none(), "fresh credential alone is not a catalogue");
        // Before the authoritative roster arrives, even an exact app row
        // cannot seed a provisional occupancy for this new connection.
        w47_copy_running(&mut state, key.1, vec![old_holder]);
        assert!(family::copy_occupancy(&state, key.1).is_none());
        state.apply(&catalogue);
        manage.family_event(&catalogue, key.0);
        assert!(manage.family_details.is_none());
        assert!(manage.family_copy.return_focus.is_none() && manage.family_copy.retired_input);
        manage.family_details = Some(key);
        let reconnected = Catalog::read(&state, key).expect("fresh Online credential and successful current catalogue");
        assert!(previous.scope != reconnected.scope && previous.launch_epoch != reconnected.launch_epoch);
        assert!(previous.authority.as_ref().unwrap().get(&state).is_none());
        assert!(reconnected.occupancy.is_none(), "catalogue is not the first exact running report");
        assert_eq!(reconnected.preferred, PreferredCopyState::Owner(8));
        assert_eq!(reconnected.copy_use(8), CopyUse::Unknown);
        assert_eq!(reconnected.copy_use(9), CopyUse::Unknown);
        assert!(reconnected.waiting_for_exact_copy_use());
        manage.family_copy.catalog = Some(reconnected.clone());
        manage.family_copy.select(9, 11, None);
        assert!(manage.family_copy.confirm(Some(&reconnected), 12, None).is_none());

        // Even a current observation with a known busy alternative must not
        // become selectable just because the preferred copy is free.
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 8, owner: 9 }]);
        let busy = Catalog::read(&state, key).unwrap();
        assert!(busy.review_target(9).is_none());
        w47_copy_running(&mut state, key.1, vec![]);
        let released = Catalog::read(&state, key).unwrap();
        assert!(manage.family_copy.refresh_occupancy(&state));
        assert!(manage.family_copy.confirm(Some(&released), 13, None).is_none());
        manage.family_copy.select(9, 14, None);
        assert_eq!(manage.family_copy.confirm(Some(&released), 15, None).unwrap().1.lender, 9);
    }

    #[test]
    fn w47_owned_copy_not_locked_by_another_copy_and_rejoin_requires_a_new_review() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[7, 8]);
        let use_copy = |owner| vec![model::FamilyPlayingMember { member: 9, owner }];
        w47_copy_running(&mut state, key.1, use_copy(8));
        let personal = Catalog::read(&state, key).expect("current multi-copy catalogue");
        assert_eq!(personal.copy_use(7), CopyUse::NotInUseByOther);
        assert!(copy_use_detail(&state, &personal, 7).starts_with(t!("You")));
        assert!(!copy_use_detail(&state, &personal, 8).starts_with(t!("You")));
        assert!(!visible_copies(&state, key).sole.is_some_and(SoleCopyReadout::wait_for_availability));
        assert_eq!(family_launch_block(&state, key.1), None);
        w47_copy_running(&mut state, key.1, use_copy(7));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy),
            "another spare is not a substitute for a busy personal copy");

        let mut panel = Panel {
            fresh_for: Some(key.0), catalog: Catalog::read(&state, key), ..Default::default()
        };
        panel.select(7, 9, None);
        assert!(panel.review.is_none() && panel.pending.is_none(),
            "a proven busy personal copy must not open a preference review");

        // Arm the original rejoin check only after a current report releases the personal copy.
        w47_copy_running(&mut state, key.1, use_copy(8));
        assert!(panel.refresh_occupancy(&state));
        assert_eq!(panel.catalog.as_ref().unwrap().copy_use(7), CopyUse::NotInUseByOther);
        panel.select(7, 10, None);
        assert!(panel.review.is_some());
        family.members.iter_mut().find(|m| m.steam_id == 9).unwrap().joined += 1;
        w47_copy_catalogue(&mut state, &family);
        assert!(visible_copies(&state, key).report.is_none(), "old occupancy must be retired");
        let new = Catalog::read(&state, key).expect("new roster is valid but not previously reviewed");
        assert!(panel.confirm(Some(&new), 11, None).is_none());
        assert!(panel.pending.is_none());

        // Restore all visible inputs for the same game under a new connection; the old
        // review must still fail, then a fresh deliberate review can confirm that copy.
        w47_copy_running(&mut state, key.1, use_copy(8));
        assert!(panel.refresh_roster(&state));
        let before_reconnect = panel.catalog.as_ref().unwrap().clone();
        panel.select(7, 12, None);
        assert!(panel.review.is_some());
        state.apply(&Event::Link(client::Link::Offline));
        assert!(Catalog::read(&state, key).is_none());
        state.apply(&Event::Link(client::Link::Online));
        assert!(Catalog::read(&state, key).is_none());
        state.apply(&Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) });
        w47_copy_catalogue(&mut state, &family);
        w47_copy_running(&mut state, key.1, use_copy(8));
        let reconnected = Catalog::read(&state, key).expect("same game has fresh connection and catalogue");
        assert!(reconnected.scope != before_reconnect.scope
            && reconnected.copies == before_reconnect.copies
            && reconnected.roster == before_reconnect.roster);
        assert!(panel.confirm(Some(&reconnected), 13, None).is_none());
        assert!(panel.pending.is_none());
        assert!(panel.refresh_roster(&state));
        panel.select(7, 14, None);
        let (_, target) = panel.confirm(Some(&reconnected), 15, None).expect("fresh review");
        assert_eq!((target.key, target.family, target.lender), (key, family.id, 7));
        assert!(panel.confirm(Some(&reconnected), 16, None).is_none());
    }

    #[test]
    fn family_copy_late_receipt_while_hidden_requires_new_read() {
        let mut panel = ready();
        let (request, target) = panel.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        panel.clear_view();
        panel.waiting_since = Some(Instant::now() - Duration::from_secs(31));
        assert!(!panel.receipt(request, target));
        assert!(!panel.fresh(target.key));
        assert!(panel.pending.is_none() && panel.waiting_since.is_none());
        assert!(panel.fresh((7, 92)));
    }

    #[test]
    fn family_copy_requires_a_distinct_confirmation_of_the_same_snapshot() {
        let live = Catalog::build(&group(), (7, 91));
        assert!(ready().confirm(live.as_ref(), 10, None).is_none());
        let mut cancelled = ready();
        cancelled.clear_view();
        assert!(cancelled.confirm(live.as_ref(), 11, None).is_none());
        let mut group = group();
        group.shared_dlc.clear();
        assert!(ready().confirm(Catalog::build(&group, (7, 91)).as_ref(), 11, None).is_none());
        group.shared[0].owners = vec![7];
        assert!(ready().confirm(Catalog::build(&group, (7, 91)).as_ref(), 11, None).is_none());
        let mut p = ready();
        let (request, target) = p.confirm(live.as_ref(), 11, None).unwrap();
        assert!(p.confirm(live.as_ref(), 12, None).is_none());
        assert!(!p.receipt(request - 1, target));
        assert!(!p.receipt(request, Target { key: (8, 91), ..target }));
        assert!(!p.receipt(request, Target { key: (7, 92), ..target }));
        assert!(!p.receipt(request, Target { lender: 7, ..target }));
        assert!(!p.receipt(request, Target { family: 13, ..target }));
        assert!(p.receipt(request, target));
        assert!(!p.receipt(request, target));
    }

    #[test]
    fn wave3_family_cancel_restores_safe_focus_in_both_skins_without_sending() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            let mut bp = BigPicture::default(); // never load a real account or its preferences
            bp.skin.set_skin(skin);
            bp.stack.push(Page::GameManage(91));
            let key = (7, 91);
            bp.manage.family_details = Some(key);
            bp.manage.family_copy = ready();
            assert!(bp.cancel_family_review());
            assert!(bp.manage.family_copy.pending.is_none());
            assert_eq!(bp.manage.family_copy.return_focus.as_ref().map(|focus| focus.owner), Some(8));
            assert!(bp.manage.family_copy.retired_input, "B fences the restored paint before Refresh");
            assert_eq!(bp.focus.current, Some(Id::unique(("family-source", key))));
            assert!(bp.focus.moved);
            let live = Catalog::build(&group(), key);
            assert!(ready().confirm(live.as_ref(), 13, None).is_none());
        }
    }

    #[test]
    fn family_copy_skipped_frames_and_lost_focus_cancel_without_submit() {
        let mut p = ready();
        p.revisit(true, 11, None);
        assert!(p.review.is_some());
        p.revisit(true, 13, None);
        assert!(p.review.is_none() && p.pending.is_none());
        let mut p = ready();
        p.revisit(false, 11, None);
        assert!(p.review.is_none() && p.pending.is_none());
    }

    #[test]
    fn family_copy_login_boundary_discards_pending_and_old_reply() {
        let mut state = ManageState::default();
        state.family_details = Some((7, 91));
        state.family_copy = ready();
        let (request_id, _) = state.family_copy.confirm(Catalog::build(&group(), (7, 91)).as_ref(), 11, None).unwrap();
        state.family_event(&Event::Link(client::Link::Offline), 7);
        state.family_event(
            &Event::PreferredCopyChanged {
                steam_id: 7,
                family_id: 12,
                app_id: 91,
                lender: 8,
                request_id,
                result: Ok(()),
            },
            9,
        );
        assert!(state.family_details.is_none());
        assert!(state.family_copy.pending.is_none() && state.family_copy.notice.is_none());
    }

    #[test]
    fn w52_m27v_multicopy_selection_transitions_borrow_offline_release_and_other_family() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9, 10]);
        for steam_id in [10, 11, 12] {
            family.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        family.preferred = vec![(key.1, 8)];
        let mut manage = ManageState::default();
        manage.family_details = Some(key);
        let deliver_catalogue = |state: &mut State, manage: &mut ManageState, group: &Family| {
            let event = Event::Family {
                steam_id: key.0,
                result: Ok(model::FamilyStatus {
                    family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
                }),
            };
            state.apply(&event);
            manage.family_event(&event, key.0);
        };
        deliver_catalogue(&mut state, &mut manage, &family);

        let hold_8 = model::FamilyPlayingMember { member: 11, owner: 8 };
        let hold_9 = model::FamilyPlayingMember { member: 12, owner: 9 };
        let hold_10 = model::FamilyPlayingMember { member: 10, owner: 10 };

        // Start with preferred copy 8 borrowed; 9 and 10 are free to review.
        w47_copy_running(&mut state, key.1, vec![hold_8]);
        let initial = Catalog::read(&state, key).unwrap();
        assert_eq!(initial.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&initial), vec![9, 10]);
        manage.family_copy.catalog = Some(initial);
        manage.family_copy.select(9, 10, None);
        assert_eq!(manage.family_copy.review.map(|r| r.lender), Some(9));

        // Another member begins borrowing copy 9 while review is open:
        // review retires, 9 becomes Unavailable, focus rehomes to remaining free copy 10.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        assert!(manage.family_copy.refresh_occupancy(&state));
        assert!(manage.family_copy.review.is_none());
        let two_busy = manage.family_copy.catalog.as_ref().unwrap().clone();
        assert_eq!(OwnerRow::project(&two_busy, 9), OwnerRow::Unavailable);
        assert_eq!(OwnerRow::project(&two_busy, 10).description("x"), None);
        assert_eq!(two_busy.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&two_busy), vec![10]);
        assert_eq!(
            chooser_return(&two_busy, &chooser_actions(&two_busy), None,
                Some(owner_row_id(key, 9)), manage.family_copy.return_focus.as_ref(), true),
            Some(owner_row_id(key, 10))
        );
        assert!(manage.family_copy.confirm(Some(&two_busy), 11, None).is_none());

        // Another member borrows copy 10 too (all copies busy -> blocked wait hint).
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9, hold_10]);
        assert!(manage.family_copy.refresh_occupancy(&state));
        let all_busy = manage.family_copy.catalog.as_ref().unwrap().clone();
        assert_eq!(all_busy.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(chooser_actions(&all_busy).is_empty());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        assert_eq!(
            chooser_return(&all_busy, &chooser_actions(&all_busy), None,
                Some(owner_row_id(key, 10)), None, false),
            Some(refresh_row_id(key))
        );

        // Another member going Offline/Invisible or another family's idle report
        // never releases a borrowed copy or leaks other family state.
        state.apply(&Event::Personas(vec![
            model::Persona { steam_id: 12, name: "Synthetic member 12".into(), state: model::PersonaState::Invisible, ..Default::default() },
            model::Persona { steam_id: 10, name: "Synthetic member 10".into(), state: model::PersonaState::Offline, ..Default::default() },
        ]));
        state.apply(&Event::FamilyRunningApps {
            steam_id: key.0, family_id: 99,
            apps: vec![model::FamilyRunningApp { app_id: key.1, playing_members: vec![] }],
        });
        assert!(!manage.family_copy.refresh_occupancy(&state));
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        assert!(chooser_actions(manage.family_copy.catalog.as_ref().unwrap()).is_empty());

        // Borrow on copy 9 is released: blocked wait hint transitions back to review hint.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_10]);
        assert!(manage.family_copy.refresh_occupancy(&state));
        let released = manage.family_copy.catalog.as_ref().unwrap().clone();
        assert_eq!(released.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(chooser_actions(&released), vec![9]);
        assert!(matches!(OwnerRow::project(&released, 9), OwnerRow::Select(Target { lender: 9, .. })));
        assert!(manage.family_copy.review.is_none() && manage.family_copy.pending.is_none());

        // Deliberate selection on released copy 9, then viewer goes offline:
        // review and chooser clear cleanly without sending a preference change.
        manage.family_copy.select(9, 12, None);
        assert!(manage.family_copy.review.is_some());
        let offline = Event::Link(client::Link::Offline);
        state.apply(&offline);
        manage.family_event(&offline, key.0);
        assert!(manage.family_details.is_none());
        assert!(manage.family_copy.review.is_none() && manage.family_copy.catalog.is_none());
        assert!(manage.family_copy.pending.is_none());
        assert!(Catalog::read(&state, key).is_none());
    }

    #[test]
    fn w52_m27v_block_sheet_scrolls_long_prompt_tracks_transitions_and_cancels_cleanly() {
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9]);
        for steam_id in [8, 9] {
            state.personas.insert(steam_id, model::Persona {
                steam_id,
                name: format!("SyntheticLongBorrowerName{steam_id}_").repeat(6),
                ..Default::default()
            });
        }
        let hold_8 = model::FamilyPlayingMember { member: 8, owner: 8 };
        let hold_9 = model::FamilyPlayingMember { member: 9, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);

        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(key.1));
        bp.set_family_copy_panel(&ctx, &state, key, true);
        let sheet = bp.manage.family_block_sheet.as_mut().unwrap();

        // Scroll a long prompt inside a compact viewport so text overflows body height.
        let compact = Rect::from_min_size(pos2(8.0, 8.0), vec2(340.0, 210.0));
        let (title, details, can_review) = sheet.presentation(&state);
        assert!(!can_review);
        let mut scrolled = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(compact), ..Default::default() }, |ui| {
            let s = 1.0_f32;
            let (_, measure, _, _) = block_sheet_layout_measured(compact, s, 1.0, can_review, [48.0 * s; 2]);
            let rows = block_body_rows(ui, title, &details, measure.width(), s);
            let gap = 8.0 * s;
            let text_h = rows.iter().map(|(g, _)| g.size().y).sum::<f32>()
                + gap * rows.len().saturating_sub(1) as f32;
            let (_, body, _, _) = block_sheet_layout_measured(compact, s, text_h, can_review, [48.0 * s; 2]);
            assert!(text_h > body.height(), "long prompt must overflow compact body");
            scrolled = super::super::move_ui::paint_move_review_body(
                ui, body, Id::unique(("m27v-scroll", key)), rows, text_h, gap, 60.0, true, false, &mut sheet.offset,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(scrolled && sheet.offset > 0.0);

        // Release copy 9 -> transitions to reviewable prompt and resets scroll offset.
        w47_copy_running(&mut state, key.1, vec![hold_8]);
        assert!(sheet.observe(&state).is_some());
        assert_eq!(sheet.offset, 0.0);
        assert!(sheet.presentation(&state).2);
        let (_, _, close, review) = block_sheet_layout(compact, 1.0, 400.0, true);
        assert!(review.is_some());
        let close_id = Id::unique(("family-block-close", sheet.key, sheet.visit, sheet.opened));
        let before = BlockButtons {
            frame: 10, scale_bits: 1.0_f32.to_bits(), viewport: egui::ViewportId::ROOT,
            wake: None, close, review, held: Some(BlockAction::Review), scroll_only: false,
        };
        let next = BlockButtons { frame: 11, held: None, ..before };
        sheet.last_buttons = before.after_paint(true, true, true);
        sheet.last_secondary = Some(BlockAction::Review);
        let (prior, fallback) = next.prior_for(sheet.last_buttons, true, true, close_id, Some(close_id.with("review")));
        assert!(prior.is_none() && fallback == close_id.with("review"));

        // Another member re-borrows copy 9 -> transitions back to blocked prompt.
        sheet.offset = 24.0;
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        assert!(sheet.observe(&state).is_some());
        assert_eq!(sheet.offset, 0.0);
        assert!(!sheet.presentation(&state).2);
        assert!(sheet.last_secondary.is_none() && sheet.last_buttons.is_none());
        let (prior, fallback) = next.prior_for(sheet.last_buttons, true, false, close_id, Some(close_id.with("review")));
        assert!(prior.is_none() && fallback == close_id, "reborrow must retire the focus-only proof");

        // Temporary invisibility (contradictory row) keeps wait state, never idle.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_8]);
        assert!(sheet.observe(&state).is_none());
        let (unknown_title, unknown_lines, unknown_review) = sheet.presentation(&state);
        assert_eq!(unknown_title, t!("Copy availability unknown"));
        assert_eq!(unknown_lines, vec![wait_for_copy_note().to_owned()]);
        assert!(!unknown_review);

        // Switching to another family drops old witness and hides prior family details.
        family.id = 99;
        w47_copy_catalogue(&mut state, &family);
        assert!(sheet.observe(&state).is_none() && sheet.witness.is_none());
        let (_, changed_lines, changed_review) = sheet.presentation(&state);
        assert!(!changed_review && changed_lines.iter().all(|line| !line.contains('#')));

        // Cancel returns cleanly on GameManage without popping page or sending writes.
        assert!(bp.cancel_family_review());
        assert_eq!(bp.page(), Page::GameManage(key.1));
        let closing = bp.manage.family_block_sheet.as_ref().unwrap();
        assert!(closing.closing && !closing.open_chooser);
        assert!(bp.manage.family_copy.pending.is_none());
    }

    #[test]
    fn w52_m27v_own_copy_in_multicopy_pool_preserves_ownership_and_rejects_temp_invisible_as_idle() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[7, 8, 9]);
        for steam_id in [10, 11] {
            family.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        w47_copy_catalogue(&mut state, &family);

        let hold_8 = model::FamilyPlayingMember { member: 10, owner: 8 };
        let hold_9 = model::FamilyPlayingMember { member: 11, owner: 9 };
        let hold_own = model::FamilyPlayingMember { member: 10, owner: 7 };
        let unbound = model::FamilyPlayingMember { member: 10, owner: 0 };

        // Other copies busy while viewer's own copy is free -> own copy available, no block sheet.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        let own_free = Catalog::read(&state, key).unwrap();
        assert!(own_free.has_personal_copy());
        assert_eq!(own_free.copy_use(7), CopyUse::NotInUseByOther);
        assert_eq!(own_free.occupancy_remedy(), None);
        assert_eq!(family_launch_block(&state, key.1), None);
        assert!(BlockSheet::open(&state, key, 1, 1).is_none());

        // Own copy borrowed while another copy is free -> wait for availability, never substitute.
        w47_copy_running(&mut state, key.1, vec![hold_own]);
        let own_busy = Catalog::read(&state, key).unwrap();
        assert_eq!(own_busy.copy_use(7), CopyUse::InUse);
        assert_eq!(own_busy.copy_use(9), CopyUse::NotInUseByOther);
        assert_eq!(own_busy.occupancy_remedy(), Some(OccupancyRemedy::WaitForAvailability));
        assert!(own_busy.review_target(8).is_none() && own_busy.review_target(9).is_none());
        assert_eq!(family_launch_block(&state, key.1), Some(FamilyLaunchBlock::PreferredLenderBusy));
        assert!(BlockSheet::open(&state, key, 1, 1).is_none(), "personal copy stays out of borrowed block sheet");

        // Temporary invisibility (ambiguous owner=0 or missing report) is Unknown, never idle.
        w47_copy_running(&mut state, key.1, vec![unbound]);
        let ambiguous = Catalog::read(&state, key).unwrap();
        assert_eq!(ambiguous.copy_use(7), CopyUse::Unknown);
        assert!(ambiguous.waiting_for_exact_copy_use());
        assert_eq!(family::inspect(&state, key.1).availability, family::Availability::Unknown);

        let mut panel = Panel { fresh_for: Some(key.0), catalog: Some(ambiguous), ..Default::default() };
        assert!(panel.replace_occupancy(None));
        let missing = panel.catalog.as_ref().unwrap();
        assert_eq!(missing.copy_use(7), CopyUse::Unknown);
        assert!(missing.waiting_for_exact_copy_use());

        // Own copy released -> available again.
        w47_copy_running(&mut state, key.1, vec![hold_8]);
        let restored = Catalog::read(&state, key).unwrap();
        assert_eq!(restored.copy_use(7), CopyUse::NotInUseByOther);
        assert_eq!(restored.occupancy_remedy(), None);
        assert_eq!(family_launch_block(&state, key.1), None);
    }

    #[test]
    fn m56i_sole_borrowed_block_reopens_only_on_current_app_evidence() {
        use crate::builtin::library::{FamilyLaunchBlock, family_launch_block};

        let (a, b) = ((7, 91), (7, 94));
        let (mut state, mut family) = w47_copy_fixture(&[8]);
        family.members.push(model::FamilyMember {
            steam_id: 10,
            role: model::FamilyRole::Adult,
            ..Default::default()
        });
        family.shared.push(model::SharedApp {
            app_id: b.1,
            owners: vec![8],
            ..Default::default()
        });
        w47_copy_catalogue(&mut state, &family);
        for (steam_id, name) in [(9, "Fixture A holder"), (10, "Fixture B holder")] {
            state.personas.insert(
                steam_id,
                model::Persona { steam_id, name: name.into(), ..Default::default() },
            );
        }
        let holder_a = model::FamilyPlayingMember { member: 9, owner: 8 };
        let holder_b = model::FamilyPlayingMember { member: 10, owner: 8 };
        w47_copy_running(&mut state, a.1, vec![holder_a]);
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(a.1));
        bp.set_family_copy_panel(&ctx, &state, a, true);
        let sheet = bp.manage.family_block_sheet.as_ref().unwrap();
        assert_eq!(sheet.presentation(&state).0, t!("Borrowed copy in use"));
        assert!(!sheet.presentation(&state).2);
        assert!(sheet.presentation(&state).1.iter().any(|line| line.contains("Fixture A holder")));
        assert!(bp.cancel_family_review());
        assert_eq!(bp.page(), Page::GameManage(a.1));
        assert!(bp.manage.family_block_sheet.as_ref().unwrap().closing);
        assert_eq!(family_launch_block(&state, a.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        bp.stack.push(Page::GameManage(b.1));
        bp.set_family_copy_panel(&ctx, &state, b, true);
        w47_copy_running(&mut state, a.1, vec![holder_a]);
        assert_eq!(bp.family_copy_panel_key(), Some(b));
        assert!(bp.manage.family_block_sheet.is_none());
        assert_eq!(family_launch_block(&state, b.1), None, "A's busy report does not describe B");
        assert!(bp.manage.family_copy.pending.is_none());

        w47_copy_running(&mut state, b.1, vec![holder_b]);
        bp.set_family_copy_panel(&ctx, &state, b, true);
        let sheet = bp.manage.family_block_sheet.as_mut().unwrap();
        let (title, lines, can_review) = sheet.presentation(&state);
        assert_eq!(title, t!("Borrowed copy in use"));
        assert!(!sheet.closing && !can_review && !sheet.open_chooser);
        assert!(lines.iter().any(|line| line.contains("Fixture B holder")));
        assert!(!lines.iter().any(|line| line.contains("Fixture A holder")));

        // A valid release for A is not an availability observation for B.
        w47_copy_running(&mut state, a.1, vec![]);
        assert!(sheet.observe(&state).is_some());
        assert_eq!(sheet.presentation(&state).0, t!("Borrowed copy in use"));
        assert_eq!(family_launch_block(&state, b.1), Some(FamilyLaunchBlock::AllCopiesInUse));

        // The borrower's actual release in B reduces only the displayed
        // conflict; the sheet never emits a selection or a launch.
        w47_copy_running(&mut state, b.1, vec![]);
        assert!(sheet.observe(&state).is_some());
        assert_eq!(sheet.witness.as_ref().unwrap().available(), 1);
        let (title, lines, can_review) = sheet.presentation(&state);
        assert_eq!(title, t!("Steam Family"));
        assert!(!can_review && !sheet.open_chooser);
        assert!(!lines.iter().any(|line| line.contains("Fixture B holder")));
        assert!(bp.manage.family_copy.pending.is_none());
        assert!(bp.cancel_family_review());
        bp.set_family_copy_panel(&ctx, &state, b, true);
        assert!(bp.manage.family_block_sheet.is_none(), "reopen reads only current B availability");
    }


    #[test]
    fn w53_m28y_app_switch_and_offline_cancel_stale_occupancy_and_block_sheet() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let app_a = (7, 91);
        let app_b = (7, 92);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9]);
        for steam_id in [10, 11] {
            family.members.push(model::FamilyMember {
                steam_id, role: model::FamilyRole::Adult, ..Default::default()
            });
        }
        family.shared.push(model::SharedApp { app_id: app_b.1, owners: vec![8, 9], ..Default::default() });
        family.preferred = vec![(app_a.1, 8), (app_b.1, 8)];
        w47_copy_catalogue(&mut state, &family);
        state.personas.insert(10, model::Persona { steam_id: 10, name: "HolderTen".into(), ..Default::default() });
        state.personas.insert(11, model::Persona { steam_id: 11, name: "HolderEleven".into(), ..Default::default() });

        let hold_8 = model::FamilyPlayingMember { member: 10, owner: 8 };
        let hold_9 = model::FamilyPlayingMember { member: 11, owner: 9 };
        w47_copy_running(&mut state, app_a.1, vec![hold_8, hold_9]);
        w47_copy_running(&mut state, app_b.1, vec![hold_8]);

        // Occupied App A opens BlockSheet with exact holders and 0 of 2 available.
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(app_a.1));
        bp.set_family_copy_panel(&ctx, &state, app_a, true);
        let (title_a, lines_a, review_a) = bp.manage.family_block_sheet.as_ref().unwrap().presentation(&state);
        assert_eq!(title_a, t!("All family copies in use"));
        assert!(!review_a);
        assert!(lines_a.iter().any(|l| l == &t!(
            "Copies not in use by other family members: {available} of {total}",
            available = 0, total = 2
        )));
        assert!(lines_a.iter().any(|l| l.contains("HolderTen")));
        assert!(lines_a.iter().any(|l| l.contains("HolderEleven")));

        // Switching to App B cancels App A's stale block sheet and exposes App B's 1 of 2 remaining copy.
        bp.stack.push(Page::GameManage(app_b.1));
        bp.set_family_copy_panel(&ctx, &state, app_b, true);
        assert!(bp.manage.family_block_sheet.is_none(), "App B has a spare copy, so App A's block sheet is cancelled");
        assert_eq!(bp.manage.family_details, Some(app_b));
        let book_b = Catalog::read(&state, app_b).unwrap();
        assert_eq!(book_b.occupancy.as_ref().unwrap().in_use_by_others(), 1);
        assert_eq!(book_b.copies.len().saturating_sub(book_b.occupancy.as_ref().unwrap().in_use_by_others()), 1);
        assert!(copy_use_detail(&state, &book_b, 8).contains("HolderTen"));
        assert_eq!(book_b.occupancy_remedy(), Some(OccupancyRemedy::ReviewUnusedCopy));
        assert_eq!(family_launch_block(&state, app_a.1), Some(FamilyLaunchBlock::AllCopiesInUse));
        assert_eq!(family_launch_block(&state, app_b.1), Some(FamilyLaunchBlock::PreferredLenderBusy));

        // Offline while BlockSheet is open immediately retires family_block_sheet,
        // so controller B (cancel_family_review) does not swallow input on a dead sheet.
        bp.stack.pop();
        bp.set_family_copy_panel(&ctx, &state, app_a, true);
        assert!(bp.manage.family_block_sheet.is_some());
        let offline = Event::Link(client::Link::Offline);
        state.apply(&offline);
        bp.manage.family_event(&offline, app_a.0);
        assert!(bp.manage.family_block_sheet.is_none());
        assert!(bp.manage.family_details.is_none());
        assert!(!bp.cancel_family_review());
        assert!(Catalog::read(&state, app_a).is_none());
        let offline_summary = bp.manage.family_copy.summary(&state, app_a.1);
        assert!(!offline_summary.contains("HolderTen") && !offline_summary.contains("HolderEleven"));
    }

    #[test]
    fn w53_m29p_recheck_after_switch_launch_epoch_and_missing_data_states() {
        use crate::builtin::library::family_launch_block;
        let key = (7, 91);
        let (mut state, mut family) = w47_copy_fixture(&[8, 9]);
        family.members.push(model::FamilyMember {
            steam_id: 10, role: model::FamilyRole::Adult, ..Default::default()
        });
        family.members.push(model::FamilyMember {
            steam_id: 11, role: model::FamilyRole::Adult, ..Default::default()
        });
        family.preferred = vec![(key.1, 8)];
        let epoch_ev = Event::LaunchEpoch { owner: key.0, epoch: 19 };
        state.apply(&epoch_ev);
        let connection = std::sync::Arc::new(());
        let access_ev = Event::InventoryAccess { owner: key.0, key: connection };
        state.apply(&access_ev);

        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(key.1));
        bp.manage.family_event(&epoch_ev, key.0);
        bp.manage.family_event(&access_ev, key.0);
        let deliver_family = |state: &mut State, manage: &mut ManageState, group: &Family| {
            let ev = Event::Family {
                steam_id: key.0,
                result: Ok(model::FamilyStatus {
                    family: Some(group.clone()), role: model::FamilyRole::Adult, ..Default::default()
                }),
            };
            state.apply(&ev);
            manage.family_event(&ev, key.0);
        };
        deliver_family(&mut state, &mut bp.manage, &family);
        bp.manage.family_details = Some(key);

        let hold_8 = model::FamilyPlayingMember { member: 10, owner: 8 };
        let hold_9 = model::FamilyPlayingMember { member: 11, owner: 9 };
        w47_copy_running(&mut state, key.1, vec![hold_8]);

        // 1. After SetPreferredLender succeeds, state wipes the app's running report;
        //    the panel must offer a scoped read-only Recheck availability action with a 15s bound.
        let before = Catalog::read(&state, key).unwrap();
        bp.manage.family_copy.catalog = Some(before.clone());
        bp.manage.family_copy.select(9, 10, None);
        let (req_id, _) = bp.manage.family_copy.confirm(Some(&before), 11, None).unwrap();
        let switched = Event::PreferredCopyChanged {
            request_id: req_id, steam_id: key.0, family_id: family.id, app_id: key.1, lender: 9, result: Ok(()),
        };
        state.apply(&switched);
        bp.manage.family_event(&switched, key.0);
        assert!(family::copy_occupancy(&state, key.1).is_none());
        let after_switch = Catalog::read(&state, key).unwrap();
        assert_eq!(after_switch.preferred, PreferredCopyState::Owner(9));
        assert!(after_switch.waiting_for_exact_copy_use());
        bp.manage.family_copy.verify_accepted(key, Some(&after_switch));
        assert!(bp.manage.family_copy.fresh(key));
        assert_eq!(bp.manage.family_copy.notice, Some(t!("Preferred copy updated.")));

        let now = Instant::now();
        let switch_offer = bp.manage.family_copy.live_recheck_offer(&state, key, true)
            .expect("scoped read-only Availability offer after preferred copy switch");
        let (tx, rx) = tokio::sync::oneshot::channel();
        bp.manage.family_copy.recheck = Some(RecheckState::start_waiting_for_test(switch_offer.clone(), rx, now));
        assert!(bp.manage.family_copy.recheck.as_ref().unwrap().pending());
        assert_eq!(bp.manage.family_copy.recheck.as_ref().unwrap().feedback(), t!("Checking family copy availability…"));

        // RPC Requested acknowledgement does NOT fabricate occupancy or grant launch.
        assert!(tx.send(family::FamilyRecheckResult::Requested).is_ok());
        assert!(!bp.manage.family_copy.poll_recheck_at(&state, Some(&switch_offer), now + Duration::from_secs(1)));
        assert!(bp.manage.family_copy.recheck.as_ref().unwrap().pending());
        assert_eq!(
            bp.manage.family_copy.recheck.as_ref().unwrap().feedback(),
            t!("Family copy check requested; awaiting live report"),
        );
        assert!(family::copy_occupancy(&state, key.1).is_none());
        assert!(family_launch_block(&state, key.1).is_none());
        assert!(!bp.manage.family_copy.poll_recheck_at(
            &state, Some(&switch_offer), now + FAMILY_RECHECK_TIMEOUT - Duration::from_millis(1),
        ));
        assert!(bp.manage.family_copy.recheck.as_ref().unwrap().pending());

        // Reaching the 15s timeout fails cleanly without auto-retry and fences input on return.
        assert!(bp.manage.family_copy.poll_recheck_at(&state, Some(&switch_offer), now + FAMILY_RECHECK_TIMEOUT));
        assert!(!bp.manage.family_copy.recheck.as_ref().unwrap().pending());
        assert_eq!(
            bp.manage.family_copy.recheck.as_ref().unwrap().feedback(),
            t!("Family copy check could not be confirmed"),
        );
        assert!(!bp.manage.family_copy.poll_recheck_at(
            &state, Some(&switch_offer), now + FAMILY_RECHECK_TIMEOUT + Duration::from_secs(5),
        ));

        // Failed enqueue (None receipt) fails closed; live report retires the offer & recheck state.
        bp.manage.family_copy.start_recheck(switch_offer.clone(), None, now);
        assert!(!bp.manage.family_copy.recheck.as_ref().unwrap().pending());
        assert_eq!(bp.manage.family_copy.recheck.as_ref().unwrap().feedback(), t!("Family copy check could not be confirmed"));
        let (_tx2, rx2) = tokio::sync::oneshot::channel();
        bp.manage.family_copy.recheck = Some(RecheckState::start_waiting_for_test(switch_offer, rx2, now));
        w47_copy_running(&mut state, key.1, vec![hold_8]);
        let after_live = bp.manage.family_copy.live_recheck_offer(&state, key, true);
        assert!(after_live.is_none());
        assert!(bp.manage.family_copy.poll_recheck_at(&state, after_live.as_ref(), now + Duration::from_secs(2)));
        assert!(bp.manage.family_copy.recheck.is_none());

        // 2. Roster change and fresh anonymous owner==0 multi-copy session both admit manual recheck,
        //    and controller B on recheck_row_id dismisses the family panel cleanly.
        family.preferred.clear();
        family.members[2].joined += 1;
        deliver_family(&mut state, &mut bp.manage, &family);
        assert!(bp.manage.family_copy.live_recheck_offer(&state, key, true).is_some(), "roster change wipes running report");
        w47_copy_running(&mut state, key.1, vec![model::FamilyPlayingMember { member: 8, owner: 0 }]);
        let anon_book = Catalog::read(&state, key).unwrap();
        assert!(anon_book.waiting_for_exact_copy_use() && chooser_actions(&anon_book).is_empty());
        assert!(bp.manage.family_copy.live_recheck_offer(&state, key, true).is_some());
        bp.focus.current = Some(recheck_row_id(key));
        assert!(bp.cancel_family_review());
        assert!(bp.manage.family_details.is_none() && bp.manage.family_copy.recheck.is_none());
        assert_eq!(bp.focus.current, Some(Id::unique(("family-source", key))));

        // 3. BlockSheet scoped Recheck across AllCopiesInUse, contradictory report, and localized layouts
        family.preferred = vec![(key.1, 8)];
        deliver_family(&mut state, &mut bp.manage, &family);
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        bp.set_family_copy_panel(&ctx, &state, key, true);
        let sheet = bp.manage.family_block_sheet.as_mut().unwrap();
        assert_eq!(sheet.secondary_action(&state, false), Some(BlockAction::Recheck));
        let busy_offer = sheet.recheck_offer(&state).expect("BlockSheet exposes BorrowedBusy recheck");

        let mut resident_ids = std::collections::BTreeSet::new();
        for lang in [i18n::Lang::English, i18n::Lang::French, i18n::Lang::Spanish, i18n::Lang::Russian, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let (title, details, can_review) = sheet.presentation(&state);
                assert!(!can_review);
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    for s in [1.0_f32, 1.42, 1.5] {
                        let view = Rect::from_min_size(pos2(10.0, 10.0), vec2(760.0, 540.0));
                        let (_, measure, _, _) = block_sheet_layout_measured(view, s, 1.0, true, [48.0 * s; 2]);
                        let desired = [
                            block_button_height(ui, icons::X, t!("Close"), measure.width(), s),
                            block_button_height(ui, icons::REFRESH, t!("Check family copy availability"), measure.width(), s),
                        ];
                        let rows = block_body_rows(ui, title, &details, measure.width(), s);
                        let gap = 8.0 * s;
                        let text_h = rows.iter().map(|(g, _)| g.size().y).sum::<f32>()
                            + gap * rows.len().saturating_sub(1) as f32;
                        let (card, body, close, recheck_rect) =
                            block_sheet_layout_measured(view, s, text_h, true, desired);
                        let recheck_rect = recheck_rect.expect("room for Close and Recheck buttons");
                        assert!(body.bottom() < close.top() && close.bottom() < recheck_rect.top());
                        assert!(block_button_visible(ui, close, card, icons::X, t!("Close"), s));
                        assert!(block_button_visible(
                            ui, recheck_rect, card, icons::REFRESH, t!("Check family copy availability"), s,
                        ));
                    }
                });
                textures.with_frame(&mut out, |frame, output| {
                    resident_ids.extend(output.textures_delta.set.keys().copied());
                    for &id in &resident_ids {
                        let image = frame.image(id).expect("resident family-sheet texture");
                        assert!(image.size[0] > 0 && image.size[1] > 0
                            && image.pixels.len() == image.size[0] * image.size[1]);
                    }
                    for id in &output.textures_delta.free {
                        resident_ids.remove(id);
                    }
                });
            });
        }

        let (btx, brx) = tokio::sync::oneshot::channel();
        sheet.recheck = Some(RecheckState::start_waiting_for_test(busy_offer, brx, now));
        assert_eq!(sheet.secondary_action(&state, false), None, "pending recheck hides duplicate button");
        assert!(sheet.presentation(&state).1.iter().any(|l| l == t!("Checking family copy availability…")));
        assert!(btx.send(family::FamilyRecheckResult::Requested).is_ok());
        assert!(sheet.observe_at(&state, now + Duration::from_secs(1)).is_some());
        assert!(sheet.presentation(&state).1.iter().any(|l| l == t!("Family copy check requested; awaiting live report")));
        assert!(sheet.observe_at(&state, now + FAMILY_RECHECK_TIMEOUT).is_some());
        assert!(sheet.presentation(&state).1.iter().any(|l| l == t!("Family copy check could not be confirmed")));
        assert_eq!(sheet.secondary_action(&state, false), Some(BlockAction::Recheck));
        assert!(sheet.last_buttons.is_none());

        // Contradictory report keeps awaiting_report and still offers Availability Recheck.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_8]);
        assert!(sheet.observe_at(&state, now + Duration::from_secs(16)).is_none());
        assert!(sheet.awaiting_report && sheet.witness.is_some());
        assert_eq!(sheet.secondary_action(&state, false), Some(BlockAction::Recheck));
        w47_copy_running(&mut state, key.1, vec![hold_8]);
        assert!(sheet.observe_at(&state, now + Duration::from_secs(17)).is_some());
        assert!(sheet.presentation(&state).2);
        assert_eq!(sheet.secondary_action(&state, true), Some(BlockAction::Review));

        // 4. LaunchEpoch rotates session: retires panel, block sheet, details, pending, accepted, recheck;
        //    foreign owner LaunchEpoch is ignored; controller B does not swallow input after retirement.
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        bp.set_family_copy_panel(&ctx, &state, key, true);
        let pending_target = Target { key, family: family.id, lender: 9 };
        bp.manage.family_copy.pending = Some((4242, pending_target));
        bp.manage.family_copy.accepted = Some((pending_target, before.clone(), now));
        bp.manage.family_copy.catalog = Some(before.clone());
        bp.manage.family_copy.review = Some(Review {
            lender: 9, difference: None, difference_page: 0, frame: 5, seen: 5, wake: None, buttons: None,
        });
        bp.manage.family_event(&Event::LaunchEpoch { owner: 8, epoch: 99 }, key.0);
        assert!(bp.manage.family_block_sheet.is_some() && bp.manage.family_details == Some(key));
        let next_epoch = Event::LaunchEpoch { owner: key.0, epoch: 20 };
        state.apply(&next_epoch);
        bp.manage.family_event(&next_epoch, key.0);
        assert!(bp.manage.family_block_sheet.is_none());
        assert!(bp.manage.family_details.is_none());
        assert!(bp.manage.family_copy.fresh_for.is_none() && bp.manage.family_copy.fresh_family.is_none());
        assert!(bp.manage.family_copy.catalog.is_none() && bp.manage.family_copy.review.is_none());
        assert!(bp.manage.family_copy.pending.is_none() && bp.manage.family_copy.accepted.is_none());
        assert!(bp.manage.family_copy.recheck.is_none() && bp.manage.family_copy.retired_input);
        assert_eq!(bp.manage.family_copy.superseded.get(&4242), Some(&pending_target));
        assert!(!bp.cancel_family_review(), "B must not be swallowed after LaunchEpoch retires BlockSheet");

        // 5. FamilyAction(Ok) clears family_block_sheet (except InviteResent) and clears family_details on Left|Deleted.
        let fresh_access = Event::InventoryAccess { owner: key.0, key: std::sync::Arc::new(()) };
        state.apply(&fresh_access);
        bp.manage.family_event(&fresh_access, key.0);
        deliver_family(&mut state, &mut bp.manage, &family);
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        bp.set_family_copy_panel(&ctx, &state, key, true);
        bp.manage.family_event(&Event::FamilyAction(Ok(model::FamilyActionDone::InviteResent)), key.0);
        assert!(bp.manage.family_block_sheet.is_some() && bp.manage.family_details == Some(key));
        bp.manage.family_event(&Event::FamilyAction(Ok(model::FamilyActionDone::Removed)), key.0);
        assert!(bp.manage.family_block_sheet.is_none());
        assert_eq!(bp.manage.family_details, Some(key));
        assert!(bp.manage.family_copy.loading);

        for ended in [model::FamilyActionDone::Left, model::FamilyActionDone::Deleted] {
            deliver_family(&mut state, &mut bp.manage, &family);
            w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
            bp.set_family_copy_panel(&ctx, &state, key, true);
            assert!(bp.manage.family_block_sheet.is_some() && bp.manage.family_details == Some(key));
            bp.manage.family_event(&Event::FamilyAction(Ok(ended)), key.0);
            assert!(bp.manage.family_block_sheet.is_none());
            assert!(bp.manage.family_details.is_none());
            assert!(!bp.cancel_family_review());
        }

        // 6. Distinguish offline vs load error vs shared_available==false vs family details changed
        //    in both Panel::effective_notice (used by show()) and BlockSheet::presentation.
        deliver_family(&mut state, &mut bp.manage, &family);
        w47_copy_running(&mut state, key.1, vec![hold_8, hold_9]);
        let mut sheet_shared_missing = BlockSheet::open(&state, key, 1, 1).unwrap();
        let mut sheet_load_err = BlockSheet::open(&state, key, 1, 1).unwrap();
        let mut sheet_offline = BlockSheet::open(&state, key, 1, 1).unwrap();
        let mut sheet_changed = BlockSheet::open(&state, key, 1, 1).unwrap();

        let mut no_shared_family = family.clone();
        no_shared_family.shared_available = false;
        no_shared_family.shared.clear();
        let no_shared_ev = Event::Family {
            steam_id: key.0,
            result: Ok(model::FamilyStatus {
                family: Some(no_shared_family), role: model::FamilyRole::Adult, ..Default::default()
            }),
        };
        let mut st_no_shared = state.clone();
        st_no_shared.apply(&no_shared_ev);
        bp.manage.family_event(&no_shared_ev, key.0);
        assert!(bp.manage.family_copy.fresh_for.is_none() && !bp.manage.family_copy.fresh(key));
        let notice_no_shared = bp.manage.family_copy.effective_notice(&st_no_shared, key, false, false).unwrap();
        assert_eq!(notice_no_shared, t!("Could not load the family library."));
        assert!(bp.manage.family_copy.live_recheck_offer(&st_no_shared, key, true).is_none());
        assert!(sheet_shared_missing.observe(&st_no_shared).is_none());
        assert_eq!(sheet_shared_missing.presentation(&st_no_shared).1, vec![t!("Could not load the family library.").to_owned()]);
        assert_eq!(sheet_shared_missing.secondary_action(&st_no_shared, false), None);

        let err_ev = Event::Family { steam_id: key.0, result: Err("synthetic load error".into()) };
        let mut st_err = state.clone();
        st_err.apply(&err_ev);
        bp.manage.family_event(&err_ev, key.0);
        let notice_err = bp.manage.family_copy.effective_notice(&st_err, key, false, false).unwrap();
        assert_eq!(notice_err, t!("Unable to load family copies. Try again."));
        assert!(sheet_load_err.observe(&st_err).is_none());
        assert_eq!(sheet_load_err.presentation(&st_err).1, vec![t!("Unable to load family copies. Try again.").to_owned()]);

        let offline_ev = Event::Link(client::Link::Offline);
        let mut st_offline = state.clone();
        st_offline.apply(&offline_ev);
        bp.manage.family_event(&offline_ev, key.0);
        let notice_offline = bp.manage.family_copy.effective_notice(&st_offline, key, false, false).unwrap();
        assert_eq!(notice_offline, t!("Family sharing cannot be checked offline."));
        assert!(sheet_offline.observe(&st_offline).is_none());
        assert_eq!(sheet_offline.presentation(&st_offline).1, vec![t!("Family sharing cannot be checked offline.").to_owned()]);

        let mut other_family = family.clone();
        other_family.id = 999;
        let mut st_changed = state.clone();
        w47_copy_catalogue(&mut st_changed, &other_family);
        assert!(sheet_changed.observe(&st_changed).is_none());
        let notice_changed = sheet_changed.presentation(&st_changed).1;
        assert_eq!(notice_changed, vec![t!("Family details changed. Review the copies again.").to_owned()]);

        assert_ne!(notice_offline, notice_err);
        assert_ne!(notice_offline, notice_no_shared);
        assert_ne!(notice_err, notice_no_shared);
        assert_ne!(notice_changed[0], notice_offline);
        assert_ne!(notice_changed[0], notice_err);
        assert_ne!(notice_changed[0], notice_no_shared);
    }

    #[test]
    fn w53_m30q_preference_refresh_distinguishes_absent_from_unverified() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use model::PreferredLendersStatus;

        const CHILD: &str = "AURORA_W53_M30Q_PREF_REFRESH_CHILD";
        const DONE: &str = "W53_M30Q_PREF_REFRESH_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_m30q_preference_refresh_distinguishes_absent_from_unverified");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    &test,
                    "--nocapture",
                    "--skip",
                    "--demo",
                    "--skip",
                    "--no-local",
                    "--skip",
                    "--no-auto-login",
                ])
                .env(CHILD, "1")
                .env("AURORA_WAYLAND_PROBE", "1")
                .env("RUST_MIN_STACK", "8388608");
            for key in [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "XDG_STATE_HOME",
                "STEAM_ROOT",
            ] {
                command.env(key, home.path());
            }
            let out = command.output().expect("run isolated M30Q family preference fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains(DONE),
                "isolated M30Q family preference fixture exited {}: {stdout}\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap()
            .expect("must never construct a live client");
        store::disable_for_preview().unwrap();

        fn collect_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
            fn visit(shape: &egui::Shape, out: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                    egui::Shape::Vec(children) => {
                        for child in children {
                            visit(child, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for clipped in shapes {
                visit(&clipped.shape, &mut out);
            }
            out
        }

        let drain_commands = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| -> Vec<Command> {
            let mut drained = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                drained.push(cmd);
            }
            drained
        };

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        paint::set_reduced_motion_ctx(&ctx, true);
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        app.demo = false;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(cmd_tx);

        let me: SteamId = 7;
        let owner_a: SteamId = 8;
        let owner_b: SteamId = 9;
        let foreign: SteamId = 77;
        let app_id: AppId = 91;
        let other_app: AppId = 92;
        let family_id: u64 = 12;
        let key: Key = (me, app_id);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 1400.0));
        let view = screen.shrink2(vec2(24.0, 24.0));
        let mut resident_ids = std::collections::BTreeSet::new();

        let make_group = |preferred: Vec<(AppId, SteamId)>, preferred_status: PreferredLendersStatus| Family {
            id: family_id,
            name: "Fixture Family".into(),
            members: [me, owner_a, owner_b]
                .map(|steam_id| model::FamilyMember {
                    steam_id,
                    role: model::FamilyRole::Adult,
                    ..Default::default()
                })
                .to_vec(),
            shared: vec![
                model::SharedApp {
                    app_id,
                    name: "Shared Target".into(),
                    owners: vec![owner_a, owner_b],
                    excluded: false,
                },
                model::SharedApp {
                    app_id: other_app,
                    name: "Shared Sibling".into(),
                    owners: vec![owner_a, owner_b],
                    excluded: false,
                },
            ],
            shared_available: true,
            shared_dlc_complete: true,
            shared_dlc: vec![
                model::SharedDlc {
                    app_id: 901,
                    parent: app_id,
                    name: "CommonPack".into(),
                    owners: vec![owner_a, owner_b],
                },
                model::SharedDlc {
                    app_id: 902,
                    parent: app_id,
                    name: "OnlyA".into(),
                    owners: vec![owner_a],
                },
                model::SharedDlc {
                    app_id: 903,
                    parent: app_id,
                    name: "OnlyB".into(),
                    owners: vec![owner_b],
                },
            ],
            preferred,
            preferred_status,
            ..Default::default()
        };

        let mut epoch: u64 = 30;
        let _skin_guard = super::super::super::SteamSkinFrameGuard::enter(true);

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.5_f32] {
                    epoch += 1;
                    let mut bp = BigPicture::default();
                    bp.active = true;
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    bp.sync_skin_with_ctx(&ctx);
                    bp.open(Page::GameManage(app_id), 1.0);

                    app.state = State::default();
                    let inv_key = std::sync::Arc::new(());
                    let init_events = [
                        Event::LoggedIn { steam_id: me, account: "fixture".into() },
                        Event::Link(client::Link::Online),
                        Event::LaunchEpoch { owner: me, epoch },
                        Event::InventoryAccess { owner: me, key: inv_key },
                    ];
                    for ev in &init_events {
                        app.state.apply(ev);
                        bp.manage.family_event(ev, me);
                    }
                    bp.manage.family_details = Some(key);
                    // Two distinct owners sharing the exact same display name.
                    for owner in [owner_a, owner_b] {
                        app.state.personas.insert(
                            owner,
                            model::Persona {
                                steam_id: owner,
                                name: "SameCopyHolder".into(),
                                ..Default::default()
                            },
                        );
                    }
                    let label_a = identity::label(&app.state, owner_a);
                    let label_b = identity::label(&app.state, owner_b);
                    assert_ne!(label_a, label_b);
                    assert!(label_a.starts_with("#8 ") && label_b.starts_with("#9 "));

                    let deliver_family = |app: &mut crate::app::SteamApp, bp: &mut BigPicture, group: Family| {
                        let ev = Event::Family {
                            steam_id: me,
                            result: Ok(model::FamilyStatus {
                                family: Some(group),
                                role: model::FamilyRole::Adult,
                                ..Default::default()
                            }),
                        };
                        app.state.apply(&ev);
                        bp.manage.family_event(&ev, me);
                    };
                    let deliver_idle_occupancy = |app: &mut crate::app::SteamApp| {
                        app.state.apply(&Event::FamilyRunningApps {
                            steam_id: me,
                            family_id,
                            apps: vec![model::FamilyRunningApp { app_id, playing_members: vec![] }],
                        });
                    };

                    let raw_events = std::cell::RefCell::new(Vec::new());
                    let mut paint_frame = |app: &mut crate::app::SteamApp,
                                           bp: &mut BigPicture,
                                           dir: Option<super::super::super::focus::Dir>,
                                           press: bool|
                     -> (Vec<String>, Option<Id>) {
                        let mut painted_focus = None;
                        let mut actions = Vec::new();
                        let now = 2.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(screen),
                                time: Some(now),
                                focused: true,
                                events: std::mem::take(&mut *raw_events.borrow_mut()),
                                ..Default::default()
                            },
                            |ui| {
                                bp.focus.begin(ui, dir, press);
                                let focus_at_paint = bp.focus.current;
                                let mut f = Frame {
                                    app: &mut *app,
                                    actions: &mut actions,
                                    t: ui::Theme::default(),
                                    s: scale,
                                    view,
                                    pad: 24.0,
                                    now,
                                    x: false,
                                    y: false,
                                    lb: false,
                                    rb: false,
                                    lt: false,
                                    rt: false,
                                    start: false,
                                    stick_scroll: 0.0,
                                };
                                let mut y = view.top();
                                super::super::family_copy_show(bp, ui, &mut f, key, &mut y, view.left(), view.width());
                                // Sample before end() can select a fallback. The reader witness requires this
                                // pass's unique, enabled row and its whole rect inside the real draw clip.
                                painted_focus = bp.focus.reader_visible_focus(ui.ctx()).filter(|id| Some(*id) == focus_at_paint);
                                let pref = bp.preferred.unwrap_or(refresh_row_id(key));
                                bp.focus.end(&[pref], pref);
                            },
                        );
                        textures.with_frame(&mut out, |frame, output| {
                            resident_ids.extend(output.textures_delta.set.keys().copied());
                            for &id in &resident_ids {
                                let image = frame.image(id).expect("resident family copy texture");
                                assert!(
                                    image.size[0] > 0
                                        && image.size[1] > 0
                                        && image.pixels.len() == image.size[0] * image.size[1]
                                );
                            }
                            for id in &output.textures_delta.free {
                                resident_ids.remove(id);
                            }
                        });
                        assert!(actions.is_empty(), "isolated family copy fixture emits no side actions");
                        (collect_texts(&out.shapes), painted_focus)
                    };

                    let preferred_suffix = format!("· {}", t!("PREFERRED COPY"));
                    let has_select_action = |texts: &[String]| {
                        let select = t!("Select");
                        let suffix = format!("· {select}");
                        texts.iter().any(|s| s == select || s.contains(&suffix))
                    };
                    let assert_no_write = |cmds: &[Command]| {
                        assert!(
                            cmds.iter().all(|c| !matches!(c, Command::SetPreferredLender { .. })),
                            "unexpected SetPreferredLender command: {cmds:?}"
                        );
                    };

                    // Initial verified state: A is saved preference, A and B have fresh exact idle reports.
                    deliver_family(
                        &mut app,
                        &mut bp,
                        make_group(vec![(app_id, owner_a), (other_app, owner_a)], PreferredLendersStatus::Verified),
                    );
                    deliver_idle_occupancy(&mut app);

                    let (initial_texts, initial_painted_focus) = paint_frame(&mut app, &mut bp, None, false);
                    assert_eq!(
                        bp.manage.family_copy.catalog.as_ref().unwrap().preferred,
                        PreferredCopyState::Owner(owner_a)
                    );
                    assert!(initial_texts.iter().any(|s| s == &format!("{label_a} · {}", t!("PREFERRED COPY"))));
                    assert!(initial_texts.iter().any(|s| s.contains(&label_b)));
                    assert!(has_select_action(&initial_texts));
                    assert_eq!(bp.focus.current, Some(refresh_row_id(key)));
                    assert!(drain_commands(&mut cmd_rx).is_empty());

                    let refresh_id = refresh_row_id(key);
                    assert_ne!(initial_painted_focus, Some(refresh_id), "the first paint only chose the fallback at end");
                    assert!(!bp.manage.family_copy.loading);

                    // A on the first visible focused paint is a reveal, not an activation.
                    let (reveal_texts, revealed) = paint_frame(&mut app, &mut bp, None, true);
                    assert_eq!(revealed, Some(refresh_id), "expected the same fully visible, focused Refresh row");
                    assert!(reveal_texts.iter().any(|s| s == t!("Refresh family copies")));
                    let reveal_cmds = drain_commands(&mut cmd_rx);
                    assert!(reveal_cmds.is_empty(), "reveal A must not load or write: {reveal_cmds:?}");
                    assert!(!bp.manage.family_copy.loading);

                    // Staying on that row without an input edge must not replay the reveal A.
                    let (_, still_visible) = paint_frame(&mut app, &mut bp, None, false);
                    assert_eq!(still_visible, Some(refresh_id));
                    let idle_cmds = drain_commands(&mut cmd_rx);
                    assert!(idle_cmds.is_empty(), "no edge must not load or write: {idle_cmds:?}");
                    assert!(!bp.manage.family_copy.loading);

                    // Only a new independent A may trigger the real Refresh command.
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    let refresh_cmds = drain_commands(&mut cmd_rx);
                    assert_eq!(refresh_cmds.len(), 1);
                    assert!(matches!(refresh_cmds[0], Command::LoadFamily { .. }));
                    assert!(bp.manage.family_copy.loading);

                    // 1. Preference RPC failed ONLY (shared/roster/DLC succeeded), then occupancy recovers.
                    deliver_family(&mut app, &mut bp, make_group(vec![], PreferredLendersStatus::Unverified));
                    deliver_idle_occupancy(&mut app);
                    bp.focus.current = Some(owner_row_id(key, owner_a));
                    let (failed_texts, _) = paint_frame(&mut app, &mut bp, None, true);
                    assert!(!bp.manage.family_copy.fresh(key));
                    assert_eq!(
                        bp.manage.family_copy.catalog.as_ref().unwrap().preferred,
                        PreferredCopyState::Unverified
                    );
                    assert!(chooser_actions(bp.manage.family_copy.catalog.as_ref().unwrap()).is_empty());
                    assert!(failed_texts.iter().any(|s| s == &format!("{label_a} · {}", t!("Unavailable"))));
                    assert!(failed_texts.iter().any(|s| s == &format!("{label_b} · {}", t!("Unavailable"))));
                    assert!(failed_texts.iter().any(|s| s.contains("OnlyA") || s.contains("OnlyB")));
                    assert!(failed_texts.iter().any(|s| s.contains(t!("Not in use by another family member"))));
                    assert!(failed_texts.iter().any(|s| s == t!("Refresh family copies")));
                    assert!(failed_texts.iter().any(|s| {
                        s == t!("Could not verify the change. Refresh family copies to check your preference.")
                    }));
                    assert!(failed_texts.iter().all(|s| !s.contains(&preferred_suffix)));
                    assert!(!has_select_action(&failed_texts), "old A must not become clickable Select: {failed_texts:?}");
                    assert_eq!(bp.focus.current, Some(refresh_row_id(key)));
                    assert!(bp.manage.family_copy.review.is_none());
                    assert_no_write(&drain_commands(&mut cmd_rx));

                    // Even a second attempt focused on old A or B stays inert and rehomes to Refresh.
                    bp.focus.current = Some(owner_row_id(key, owner_a));
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    assert_eq!(bp.focus.current, Some(refresh_row_id(key)));
                    assert!(bp.manage.family_copy.review.is_none());
                    assert!(drain_commands(&mut cmd_rx).is_empty());

                    // 2. Duplicate / conflicting / illegal non-owner / mixed records for app_id,
                    //    while sibling other_app remains verified in the same response.
                    for bad in [
                        vec![(app_id, owner_a), (app_id, owner_a)],
                        vec![(app_id, owner_a), (app_id, owner_b)],
                        vec![(app_id, 999)],
                        vec![(app_id, 999), (app_id, owner_a)],
                    ] {
                        assert_eq!(bp.focus.current, Some(refresh_row_id(key)));
                        let _ = paint_frame(&mut app, &mut bp, None, false);
                        let _ = paint_frame(&mut app, &mut bp, None, true);
                        let cmds = drain_commands(&mut cmd_rx);
                        assert!(matches!(cmds.as_slice(), [Command::LoadFamily { .. }]));

                        let mut preferred = bad;
                        preferred.push((other_app, owner_a));
                        deliver_family(&mut app, &mut bp, make_group(preferred, PreferredLendersStatus::Verified));
                        deliver_idle_occupancy(&mut app);
                        bp.focus.current = Some(owner_row_id(key, owner_a));
                        let (bad_texts, _) = paint_frame(&mut app, &mut bp, None, true);
                        assert!(!bp.manage.family_copy.fresh(key));
                        assert!(bp.manage.family_copy.fresh((me, other_app)));
                        assert_eq!(
                            bp.manage.family_copy.catalog.as_ref().unwrap().preferred,
                            PreferredCopyState::Unverified
                        );
                        assert!(chooser_actions(bp.manage.family_copy.catalog.as_ref().unwrap()).is_empty());
                        assert!(bad_texts.iter().any(|s| s == &format!("{label_a} · {}", t!("Unavailable"))));
                        assert!(bad_texts.iter().any(|s| s == &format!("{label_b} · {}", t!("Unavailable"))));
                        assert!(bad_texts.iter().any(|s| s.contains("OnlyA") || s.contains("OnlyB")));
                        assert!(bad_texts.iter().any(|s| s == t!("Refresh family copies")));
                        assert!(bad_texts.iter().any(|s| {
                            s == t!("Could not verify the change. Refresh family copies to check your preference.")
                        }));
                        assert!(bad_texts.iter().all(|s| !s.contains(&preferred_suffix)));
                        assert!(!has_select_action(&bad_texts));
                        assert_eq!(bp.focus.current, Some(refresh_row_id(key)));
                        assert!(bp.manage.family_copy.review.is_none());
                        assert_no_write(&drain_commands(&mut cmd_rx));
                    }

                    // 3. Truly verified empty preference: first post-refresh frame fences stale input;
                    //    only a new independent input enables review and confirms once.
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    assert!(matches!(drain_commands(&mut cmd_rx).as_slice(), [Command::LoadFamily { .. }]));
                    deliver_family(&mut app, &mut bp, make_group(vec![], PreferredLendersStatus::Verified));
                    deliver_idle_occupancy(&mut app);
                    assert!(bp.manage.family_copy.fresh(key));

                    bp.focus.current = Some(owner_row_id(key, owner_a));
                    let (empty_first, _) = paint_frame(&mut app, &mut bp, None, true);
                    assert_eq!(
                        bp.manage.family_copy.catalog.as_ref().unwrap().preferred,
                        PreferredCopyState::Absent
                    );
                    assert_eq!(
                        chooser_actions(bp.manage.family_copy.catalog.as_ref().unwrap()),
                        vec![owner_a, owner_b]
                    );
                    assert!(empty_first.iter().all(|s| !s.contains(&preferred_suffix)));
                    assert!(has_select_action(&empty_first));
                    assert!(bp.manage.family_copy.review.is_none(), "stale first-frame press must not arm review");
                    assert_eq!(bp.focus.current, Some(owner_row_id(key, owner_a)));
                    assert!(drain_commands(&mut cmd_rx).is_empty());

                    // Independent press on owner A opens review; independent confirm emits 1 SetPreferredLender.
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    let review_a = bp.manage.family_copy.review.expect("new independent press opens review for A");
                    assert_eq!(review_a.lender, owner_a);
                    assert!(drain_commands(&mut cmd_rx).is_empty());

                    let (review_a_texts, _) = paint_frame(&mut app, &mut bp, None, false);
                    assert!(review_a_texts.iter().any(|s| s.contains(&label_a)));
                    assert_eq!(bp.focus.current, Some(Id::unique(("family-cancel", key))));
                    let confirm_a = Id::unique(("family-confirm", key, owner_a, review_a.frame));
                    let _ = paint_frame(&mut app, &mut bp, Some(super::super::super::focus::Dir::Down), false);
                    assert_eq!(bp.focus.current, Some(confirm_a));
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    let cmds_a = drain_commands(&mut cmd_rx);
                    assert_eq!(cmds_a.len(), 1);
                    let Command::SetPreferredLender {
                        request_id: req_a,
                        family_id: sent_family,
                        app_id: sent_app,
                        lender: sent_lender,
                    } = cmds_a[0]
                    else {
                        panic!("expected single SetPreferredLender for owner A, got {cmds_a:?}");
                    };
                    assert_eq!((sent_family, sent_app, sent_lender), (family_id, app_id, owner_a));

                    let ack_a = Event::PreferredCopyChanged {
                        request_id: req_a,
                        steam_id: me,
                        family_id,
                        app_id,
                        lender: owner_a,
                        result: Ok(()),
                    };
                    app.state.apply(&ack_a);
                    bp.manage.family_event(&ack_a, me);
                    let (readback_texts, _) = paint_frame(&mut app, &mut bp, None, false);
                    assert!(readback_texts.iter().any(|s| s == t!("Preferred copy updated.")));

                    // 4. Verified unique A refresh: A is Preferred, only B is Select by full owner ID.
                    deliver_family(
                        &mut app,
                        &mut bp,
                        make_group(vec![(app_id, owner_a)], PreferredLendersStatus::Verified),
                    );
                    deliver_idle_occupancy(&mut app);
                    bp.focus.current = Some(owner_row_id(key, owner_b));
                    let (unique_texts, _) = paint_frame(&mut app, &mut bp, None, false);
                    assert_eq!(
                        bp.manage.family_copy.catalog.as_ref().unwrap().preferred,
                        PreferredCopyState::Owner(owner_a)
                    );
                    assert_eq!(chooser_actions(bp.manage.family_copy.catalog.as_ref().unwrap()), vec![owner_b]);
                    assert!(unique_texts.iter().any(|s| s == &format!("{label_a} · {}", t!("PREFERRED COPY"))));
                    assert!(unique_texts.iter().any(|s| s.contains(&label_b)));
                    assert_eq!(bp.focus.current, Some(owner_row_id(key, owner_b)));

                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    // Hold a real contact on B's confirmation across an occupied -> free
                    // ABA between paints. Same owner and geometry are not the same report.
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    let held_confirm = bp.manage.family_copy.review.unwrap().buttons.unwrap().review.unwrap();
                    let contact = |pos, id, pressed| {
                        use egui::{Event, Modifiers, PointerButton, TouchPhase};
                        let mut events = vec![
                            Event::PointerMoved(pos),
                            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                            Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(id),
                                phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                                pos, force: None },
                        ];
                        if !pressed { events.push(Event::PointerGone); }
                        events
                    };
                    raw_events.replace(contact(held_confirm.center(), 1, true));
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    assert_eq!(
                        bp.manage.family_copy.review.unwrap().buttons.unwrap().held,
                        Some(BlockAction::Review),
                    );
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    w47_copy_running(&mut app.state, app_id, vec![
                        model::FamilyPlayingMember { member: owner_b, owner: owner_b },
                    ]);
                    assert_eq!(Catalog::read(&app.state, key).unwrap().copy_use(owner_b), CopyUse::InUse);
                    deliver_idle_occupancy(&mut app);
                    raw_events.replace(contact(held_confirm.center(), 1, false));
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    assert!(bp.manage.family_copy.review.is_none());
                    assert_eq!(bp.focus.current, Some(owner_row_id(key, owner_b)));
                    assert!(drain_commands(&mut cmd_rx).is_empty(), "old touch and A cannot confirm through an occupancy ABA");
                    let restored = bp.manage.family_copy.chooser_paint.as_ref().unwrap();
                    assert!(restored.held.is_none(), "redirect publishes position, never a held contact");
                    let owner_rect = restored.visible.iter().find(|row| row.owner == owner_b)
                        .expect("exact restored owner is already fully painted").rect;
                    raw_events.replace(contact(owner_rect.center(), 2, true));
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    raw_events.replace(contact(owner_rect.center(), 2, false));
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    assert!(drain_commands(&mut cmd_rx).is_empty(), "a fresh touch reopens the review, not the write");
                    let review_b = bp.manage.family_copy.review.expect("first independent touch opens review for B");
                    assert_eq!(review_b.lender, owner_b);
                    let _ = paint_frame(&mut app, &mut bp, None, false);
                    let confirm_b = Id::unique(("family-confirm", key, owner_b, review_b.frame));
                    let _ = paint_frame(&mut app, &mut bp, Some(super::super::super::focus::Dir::Down), false);
                    assert_eq!(bp.focus.current, Some(confirm_b));
                    let _ = paint_frame(&mut app, &mut bp, None, true);
                    let cmds_b = drain_commands(&mut cmd_rx);
                    assert_eq!(cmds_b.len(), 1);
                    let Command::SetPreferredLender {
                        request_id: req_b,
                        family_id: sent_family_b,
                        app_id: sent_app_b,
                        lender: sent_lender_b,
                    } = cmds_b[0]
                    else {
                        panic!("expected single SetPreferredLender for owner B, got {cmds_b:?}");
                    };
                    assert_eq!((sent_family_b, sent_app_b, sent_lender_b), (family_id, app_id, owner_b));

                    // Failed write puts app_id into unverified; foreign account & old scope receipts must not bleed.
                    let fail_b = Event::PreferredCopyChanged {
                        request_id: req_b,
                        steam_id: me,
                        family_id,
                        app_id,
                        lender: owner_b,
                        result: Err("synthetic preference error".into()),
                    };
                    app.state.apply(&fail_b);
                    bp.manage.family_event(&fail_b, me);
                    assert!(!bp.manage.family_copy.fresh(key));

                    let foreign_family = Event::Family {
                        steam_id: foreign,
                        result: Ok(model::FamilyStatus {
                            family: Some(make_group(vec![(app_id, owner_a)], PreferredLendersStatus::Verified)),
                            role: model::FamilyRole::Adult,
                            ..Default::default()
                        }),
                    };
                    app.state.apply(&foreign_family);
                    bp.manage.family_event(&foreign_family, me);
                    assert!(!bp.manage.family_copy.fresh(key), "foreign account Family must not clear unverified");

                    for stale_reply in [
                        Event::PreferredCopyChanged {
                            request_id: req_b,
                            steam_id: foreign,
                            family_id,
                            app_id,
                            lender: owner_b,
                            result: Ok(()),
                        },
                        Event::PreferredCopyChanged {
                            request_id: req_b,
                            steam_id: me,
                            family_id: family_id + 1,
                            app_id,
                            lender: owner_b,
                            result: Ok(()),
                        },
                        Event::PreferredCopyChanged {
                            request_id: req_a,
                            steam_id: me,
                            family_id,
                            app_id,
                            lender: owner_a,
                            result: Ok(()),
                        },
                    ] {
                        app.state.apply(&stale_reply);
                        bp.manage.family_event(&stale_reply, me);
                        assert!(!bp.manage.family_copy.fresh(key));
                        assert!(bp.manage.family_copy.accepted.is_none());
                    }

                    // Rotating connection/epoch retires old scope cleanly without emitting writes.
                    assert_eq!(bp.manage.family_details, Some(key));
                    let rotated_access = Event::InventoryAccess { owner: me, key: std::sync::Arc::new(()) };
                    app.state.apply(&rotated_access);
                    bp.manage.family_event(&rotated_access, me);
                    assert!(bp.manage.family_details.is_none());
                    assert!(bp.manage.family_copy.catalog.is_none() && bp.manage.family_copy.review.is_none());

                    let rotated_epoch = Event::LaunchEpoch { owner: me, epoch: epoch + 100 };
                    app.state.apply(&rotated_epoch);
                    bp.manage.family_event(&rotated_epoch, me);
                    assert!(bp.manage.family_copy.fresh_for.is_none());
                    assert!(drain_commands(&mut cmd_rx).is_empty());
                }
            });
        }

        println!("{DONE}");
    }
}
