//! Read-only projections of the current login. An installed game is not proof of ownership.
use client::family::{self, AppFamilyStatus, Availability, CopySource, LenderConflict, Ownership};
use client::{Link, State};
use i18n::t;
use model::{AppId, SteamId};
use std::time::{Duration, Instant};

pub(super) fn viewer(state: &State) -> Option<SteamId> {
    family::viewer(state)
}

pub(super) fn label(state: &State, id: SteamId) -> String {
    let name = state.personas.get(&id).filter(|p| p.steam_id == id)
        .map(|p| p.name.as_str()).unwrap_or_default();
    let name: String = name.chars().take(40).filter(|c| !c.is_control()
        && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    format!("#{} {}", model::account_id(id), name.trim()).trim_end().to_owned()
}

pub(super) fn current(state: &State) -> Option<String> {
    let account = label(state, viewer(state)?);
    let who = t!("Current account: {account}", account = account);
    Some(match state.link {
        Link::Online => who,
        Link::Offline => format!("{} · {who}", t!("Steam offline")),
        Link::Reconnecting { .. } => format!("{} · {who}", t!("Reconnecting…")),
    })
}

fn connected_family(state: &State) -> Option<family::FamilyGuardScope> {
    family::family_guard_scope(state).filter(family::FamilyGuardScope::has_connection_identity)
}

/// A verified catalogue can support neutral copy review; only a proven row
/// under the live connection may accompany it with a name or quantity.
struct FamilyProjection {
    status: AppFamilyStatus,
    scope: Option<family::FamilyGuardScope>,
    display_fresh: bool,
    // Independent, current personal membership can arrive before the family
    // catalogue catches up. This disagreement changes attribution, not access.
    disputed_borrow: bool,
    // The same fresh report that supplies the display deadline. Catalogue
    // ownership alone is not a witness that the named copy is occupied.
    occupancy: Option<family::CopyOccupancy>,
}

impl FamilyProjection {
    // The reducer deliberately retains negative launch evidence beyond the
    // display lifetime. Keep it for remedies, never for present-tense names,
    // availability counts or claims that a member is still playing.
    fn scoped_report(&self) -> bool {
        self.scope.is_some() && match &self.status.availability {
            Availability::Available { free_copies, total_copies } =>
                *free_copies > 0 && *free_copies <= *total_copies,
            Availability::Conflict(_) => true,
            _ => false,
        }
    }

    fn current_report(&self) -> bool {
        self.display_fresh && self.scoped_report()
    }

    fn display_source(&self) -> CopySource {
        if self.disputed_borrow { CopySource::Unknown } else { self.status.source }
    }

    fn copy_access_scope(&self) -> Option<family::FamilyGuardScope> {
        if matches!(self.status.source, CopySource::Multiple | CopySource::Preferred(_)) {
            self.scope.clone()
        } else {
            None
        }
    }
}

fn display_occupancy(state: &State, app: AppId) -> Option<(family::CopyOccupancy, Duration)> {
    connected_family(state)?;
    family::copy_occupancy_with_lifetime(state, app)
}

fn display_remaining(state: &State, app: AppId) -> Option<Duration> {
    display_occupancy(state, app).map(|(_, remaining)| remaining)
}

pub(super) fn family_display_deadline(state: &State, app: AppId) -> Option<Instant> {
    let observed_at = Instant::now();
    observed_at.checked_add(display_remaining(state, app)?)
}

fn display_projection(state: &State, app: AppId) -> (FamilyProjection, Option<Instant>) {
    let observed_at = Instant::now();
    let report = display_occupancy(state, app);
    let deadline = report.as_ref().and_then(|(_, remaining)| observed_at.checked_add(*remaining));
    let status = family::inspect(state, app);
    let disputed_borrow = status.is_borrowed() && state.has_current_catalog_license(app);
    (FamilyProjection {
        status,
        disputed_borrow,
        scope: connected_family(state),
        display_fresh: deadline.is_some(),
        occupancy: report.map(|(occupancy, _)| occupancy),
    }, deadline)
}

fn projection(state: &State, app: AppId) -> FamilyProjection {
    display_projection(state, app).0
}

fn family_display_delay(deadline: Option<Instant>, now: Instant) -> Option<Duration> {
    deadline.map(|until| until.saturating_duration_since(now))
}

// Use the original observation's remaining lifetime, not a new timeout on
// each draw. egui keeps the earliest requested repaint. If this draw crossed
// its own deadline, one immediate draw redacts it; an expired next read
// carries no deadline to arm again.
pub(super) fn request_family_display_at(ctx: &egui::Context, deadline: Option<Instant>) {
    if let Some(delay) = family_display_delay(deadline, Instant::now()) {
        ctx.request_repaint_after(delay);
    }
}

// The Aurora Properties header is a signed consumer without a shared geometry.
pub(super) fn request_family_display_repaint(ctx: &egui::Context, state: &State, app: AppId) {
    request_family_display_at(ctx, family_display_deadline(state, app));
}

pub(super) fn copy_access_scope(state: &State, app: AppId) -> Option<family::FamilyGuardScope> {
    projection(state, app).copy_access_scope()
}

/// A read-only review witness, not a copy grant. Reuse the existing
/// actor-backed ScopedValue so a family catalogue revision or replacement
/// connection cannot inherit an old press, even for the same viewer/AppID.
pub(super) fn copy_review_witness(state: &State, app: AppId) -> Option<family::ScopedValue<AppId>> {
    if app == 0 || state.launch_epoch == 0 { return None; }
    copy_access_scope(state, app)?;
    let witness = family::ScopedValue::new(state, app)?;
    witness.scope().family_id.is_some().then_some(witness)
}

fn generic_family_source() -> String {
    i18n::steam_loc_or("#FamilyGroup_GameAvailable", "From your Steam Family library")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn selectable_family(state: &State, app: AppId) -> Option<&model::Family> {
    copy_access_scope(state, app)?;
    state.family.as_ref()?.as_ref().ok()?.family.as_ref()
}

/// Read-only borrowed-library ownership badge for Big Picture tiles and detail views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BorrowedBadge {
    pub pill: String,
    pub detail: String,
    pub busy: bool,
}

/// Read-only lender active/busy conflict notice for Big Picture game/manage pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConflictNotice {
    pub title: String,
    pub detail: String,
    /// True when every copy in the family is in use; false when another copy is free.
    pub blocked: bool,
}

pub(super) fn borrowed_badge(state: &State, app: AppId) -> Option<BorrowedBadge> {
    project_borrowed_badge(state, &projection(state, app))
}

fn project_borrowed_badge(state: &State, view: &FamilyProjection) -> Option<BorrowedBadge> {
    if view.disputed_borrow { return None; }
    let Ownership::Borrowed { lender, owners, .. } = &view.status.ownership else {
        return None;
    };
    let current_source = report_source_current(state, view);
    let busy = view.scoped_report() && view.status.is_busy();
    let pill = if view.scoped_report() && !current_source {
        t!("Copy use not verified").to_string()
    } else if busy {
        t!("In use").to_string()
    } else {
        t!("Borrowed").to_string()
    };
    let detail = if current_source {
        match lender {
            Some(owner) if owners.len() > 1 => t!("Borrowed from {member} · {n} copies", member = label(state, *owner), n = owners.len()),
            Some(owner) => t!("Borrowed from {member}", member = label(state, *owner)),
            None => t!("Borrowed from Steam Family · {n} copies", n = owners.len()),
        }
    } else {
        generic_family_source()
    };
    Some(BorrowedBadge { pill, detail, busy })
}

pub(super) fn conflict_notice(state: &State, app: AppId) -> Option<ConflictNotice> {
    project_conflict(state, &projection(state, app))
}

/// The actor's PreferredLenderBusy variant also covers an owned required
/// copy. A saved preference is catalogue metadata, not a substitution for
/// the viewer's own occupied copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusyCopyKind { Own, Preferred, Unverified }

fn busy_copy_kind(state: &State, status: &AppFamilyStatus, lender: SteamId) -> BusyCopyKind {
    let Some(me) = viewer(state).filter(|id| *id != 0) else { return BusyCopyKind::Unverified; };
    if lender == 0 { return BusyCopyKind::Unverified; }
    match &status.ownership {
        Ownership::Owned { family_copies, .. } if lender == me && *family_copies > 1 =>
            BusyCopyKind::Own,
        Ownership::Borrowed { lender: Some(selected), owners, preferred_selected: true }
            if *selected == lender && lender != me && !owners.contains(&me)
                && owners.contains(&lender) && status.source == CopySource::Preferred(lender) =>
            BusyCopyKind::Preferred,
        _ => BusyCopyKind::Unverified,
    }
}

fn busy_copy_title(kind: BusyCopyKind) -> &'static str {
    match kind {
        BusyCopyKind::Own => t!("Your copy is in use"),
        BusyCopyKind::Preferred => t!("Preferred copy in use"),
        BusyCopyKind::Unverified => t!("Copy availability unknown"),
    }
}

/// Keep catalogue attribution separate from an unproved required-copy
/// conflict. Never use the selected-source metadata to invent who is busy.
fn report_source_current(state: &State, view: &FamilyProjection) -> bool {
    !view.disputed_borrow && view.current_report() && !matches!(view.status.conflict(),
        Some(LenderConflict::PreferredLenderBusy { lender, .. })
            if busy_copy_kind(state,&view.status,*lender) == BusyCopyKind::Unverified)
}

/// One shared title for a full-pool conflict. Only a fresh, exact single
/// copy with an exact holder in the verified occupancy can claim whose
/// copy is occupied. The reducer already resolves owner=0 when the trusted
/// catalogue has precisely one copy; honor that proof, never infer it here.
fn all_copies_busy_title(state: &State, view: &FamilyProjection,
    lender: Option<SteamId>, active_players: &[SteamId], total_copies: usize) -> &'static str
{
    if !view.current_report() { return t!("Copy availability unknown"); }
    if total_copies != 1 { return t!("All family copies in use"); }
    let generic = t!("Family copy in use");
    let Some(me) = viewer(state).filter(|id| *id != 0) else { return generic; };
    let Some(owner) = lender.filter(|id| *id != 0) else { return generic; };
    let [holder] = active_players else { return generic; };
    let Some(occupancy) = view.occupancy.as_ref() else { return generic; };
    if *holder == 0 || *holder == me || view.status.source != CopySource::Sole(owner)
        || !occupancy.matches_owners(&[owner]) || occupancy.in_use_by_others() != 1
        || occupancy.reported_holder(owner) != Some(*holder)
    {
        return generic;
    }
    match &view.status.ownership {
        Ownership::Owned { family_copies: 1, .. } if owner == me => t!("Your copy is in use"),
        Ownership::Borrowed { lender: Some(borrowed), owners, preferred_selected: false }
            if owner != me && *borrowed == owner && owners.as_slice() == &[owner] =>
            t!("Borrowed copy in use"),
        _ => generic,
    }
}

fn project_conflict(state: &State, view: &FamilyProjection) -> Option<ConflictNotice> {
    if !view.scoped_report() { return None; }
    let status = &view.status;
    let conflict = status.conflict()?;
    if !report_source_current(state, view) {
        return Some(ConflictNotice {
            title: t!("Copy availability unknown").into(),
            detail: t!("Copy use not verified").into(),
            // Preserve the existing full-pool warning without naming a holder.
            blocked: matches!(conflict, LenderConflict::AllCopiesInUse { .. }),
        });
    }
    Some(match conflict {
        LenderConflict::AllCopiesInUse { lender, active_players, total_copies } => {
            let title = all_copies_busy_title(state, view, *lender, active_players, *total_copies).to_owned();
            let detail = match active_players.as_slice() {
                [player] => t!("{member} is currently playing this game.", member = label(state, *player)),
                players => {
                    let members = players.iter().map(|id| label(state, *id)).collect::<Vec<_>>().join(", ");
                    t!("Currently played by {members}.", members = members)
                }
            };
            ConflictNotice { title, detail, blocked: true }
        }
        LenderConflict::PreferredLenderBusy { lender, active_player, free_copies, .. } => {
            let kind = busy_copy_kind(state,status,*lender);
            let title = busy_copy_title(kind).to_owned();
            let detail = if kind == BusyCopyKind::Unverified {
                t!("Copy use not verified").to_owned()
            } else if active_player == lender {
                t!("{member}'s copy is in use. {n} other family copy available.", member = label(state, *lender), n = free_copies)
            } else {
                t!("{player} is using {lender}'s copy. {n} other family copy available.", player = label(state, *active_player), lender = label(state, *lender), n = free_copies)
            };
            ConflictNotice { title, detail, blocked: false }
        }
    })
}

pub(super) fn family_note(state: &State, app: AppId) -> String {
    project_family_note(state, &projection(state, app))
}

fn project_family_note(state: &State, view: &FamilyProjection) -> String {
    let Some(who) = current(state) else { return String::new() };
    let current_report = view.current_report();
    let current_source = report_source_current(state,view);
    let note: String = match view.display_source() {
        CopySource::Offline => t!("Family sharing cannot be checked offline.").into(),
        CopySource::Unknown => t!("Copy source unknown. Check Family in desktop settings.").into(),
        CopySource::NoFamily => t!("No family in the last Steam report.").into(),
        CopySource::Excluded => t!("Steam last listed this game as excluded from family sharing.").into(),
        CopySource::Multiple if current_source => t!("Multiple family copies were listed. Preferred copy unknown.").into(),
        CopySource::Sole(id) if current_source => t!("Last reported sole owner: {member}", member = label(state, id)),
        CopySource::Preferred(id) if current_source => t!("Last reported preferred copy: {member}", member = label(state, id)),
        CopySource::Multiple | CopySource::Sole(_) | CopySource::Preferred(_) => generic_family_source(),
    };
    if let Some(conflict) = project_conflict(state, view) {
        format!("{who}\n{note}\n{} · {}", conflict.title, conflict.detail)
    } else if view.scoped_report() && !current_report {
        format!("{who}\n{note}\n{}", t!("Copy use not verified"))
    } else {
        format!("{who}\n{note}")
    }
}

/// This is an alternative navigation target, never an instruction to start a game or set a lender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FamilyRemedy {
    ReviewCopies,
    // Detail-only: explicit retry of the current read, never launch access.
    RetryAvailability,
    ViewStore,
    NoAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FamilyDetail {
    pub source: String,
    pub occupancy: String,
    pub remedy: Option<FamilyRemedy>,
    // Only a negative guard may survive the loss of a report; never retain a lender or a grant.
    pub needs_family: bool,
    // A live scoped review is distinct from the negative launch fence.
    pub review_available: bool,
}

fn free_copies_label() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Copies available",
        i18n::Lang::French => "Copies disponibles",
        i18n::Lang::Spanish => "Copias disponibles",
        i18n::Lang::Russian => "Доступно копий",
        i18n::Lang::SimplifiedChinese => "可用副本",
    }
}

/// Per-app negative evidence cannot outlive the current verified owner,
/// connection or family. No lender, grant or positive availability is cached.
#[derive(Clone, Default)]
pub(super) struct FamilyRecheck {
    scope: Option<family::FamilyGuardScope>,
    apps: std::collections::BTreeSet<AppId>,
}

impl FamilyRecheck {
    fn contains(&mut self, scope: Option<family::FamilyGuardScope>, app: AppId, needed: Option<bool>) -> bool {
        let scope = scope.filter(family::FamilyGuardScope::has_connection_identity);
        if self.scope != scope {
            self.scope = scope;
            self.apps.clear();
        }
        if self.scope.is_none() || app == 0 {
            return false;
        }
        match needed {
            Some(true) => { self.apps.insert(app); }
            Some(false) => { self.apps.remove(&app); }
            None => {}
        }
        self.apps.contains(&app)
    }
}

/// A genuine missing occupancy row for a currently licensed personal copy is
/// only a presentation exception. Never declare a copy free or authorize a
/// launch here; the existing real action and its independent checks remain.
fn keep_personal_primary_with_unknown(state: &State, app: AppId, view: &FamilyProjection, remembered: bool) -> bool {
    view.scope.is_some() && view.status.scope.is_some_and(|scope|
        scope.family_id.is_some() && scope.matches_live(state))
        && matches!(&view.status.ownership, Ownership::Owned { .. })
        && matches!(&view.status.availability, Availability::Unknown)
        && !remembered
        && family::owned_app_missing_running_row(state, app)
        && state.has_current_catalog_license(app)
        && !state.other_device_playing.as_ref().is_some_and(|(blocked, _, _)| *blocked)
        && !state.launch_scope.is_some_and(|scope| scope.owner == state.steam_id
            && scope.login_epoch == state.launch_epoch && scope.app_id == app
            && state.launch_outcome.as_ref().is_some_and(|outcome|
                matches!(outcome, client::LaunchOutcome::Failed(_) | client::LaunchOutcome::CloudFailed(_))))
}

pub(super) fn family_detail_with_display_deadline(
    state: &State, app: AppId, recheck: &mut FamilyRecheck,
) -> (Option<FamilyDetail>, Option<Instant>) {
    let (view, deadline) = display_projection(state, app);
    let detail = project_family_detail(state, app, recheck, &view);
    (detail, deadline.filter(|_| view.current_report()))
}

#[cfg(test)]
pub(super) fn family_detail(state: &State, app: AppId, recheck: &mut FamilyRecheck) -> Option<FamilyDetail> {
    family_detail_with_display_deadline(state, app, recheck).0
}

fn project_family_detail(
    state: &State, app: AppId, recheck: &mut FamilyRecheck, view: &FamilyProjection,
) -> Option<FamilyDetail> {
    let status = &view.status;
    let personal = viewer(state).and_then(|me| state.player_games.get(&me)).is_some_and(
        |r| r.as_ref().is_ok_and(|games| games.iter().any(|g| g.app_id == app)));
    let borrowed = status.is_borrowed();
    let denied = matches!(status.ownership, Ownership::Excluded { owned_by_viewer: false });
    let owned = status.is_owned_by_viewer();
    let authority = view.scope.clone();
    let review_available = view.copy_access_scope().is_some();
    let requires_running_proof = borrowed || matches!(&status.ownership, Ownership::Owned { .. });
    let remembered = recheck.contains(
        authority.clone(), app,
        if owned { Some(false) } else if borrowed || denied { Some(true) } else { None });
    // A personal library read for this viewer is independent evidence of a
    // personal game, not a grant to use an unresolved family copy.
    let confirmed_owned = owned || (!borrowed && !denied && !remembered && personal);
    let needs_family = !confirmed_owned;
    let current_report = view.current_report();
    let review = if review_available { FamilyRemedy::ReviewCopies } else { FamilyRemedy::NoAction };
    // A membership source is not proof that the old selected lender remains
    // current while the exact per-app report is unknown or revoked.
    let current_source = report_source_current(state,view);
    // A current personal catalogue receipt plus the live family ownership
    // are evidence of source, not evidence of free copies. Without them the
    // previous UIW96/97 generic family label must not become an owned badge.
    let personal_source = owned && view.scope.is_some()
        && status.scope.is_some_and(|scope| scope.family_id.is_some() && scope.matches_live(state))
        && state.has_current_catalog_license(app);
    let source: String = match view.display_source() {
        CopySource::Unknown => t!("Copy source unknown. Check Family in desktop settings.").into(),
        CopySource::Offline => match state.link {
            Link::Offline => t!("Steam offline").into(),
            _ => t!("Reconnecting…").into(),
        },
        CopySource::NoFamily => t!("No family in the last Steam report.").into(),
        _ if personal_source => t!("Owned by {names}", names = t!("You")),
        CopySource::Sole(id) if borrowed && current_source => t!("Borrowed from {member}", member = label(state, id)),
        CopySource::Preferred(id) if borrowed && current_source => t!("Last reported preferred copy: {member}", member = label(state, id)),
        CopySource::Multiple | CopySource::Sole(_) | CopySource::Preferred(_) if borrowed =>
            generic_family_source(),
        CopySource::Excluded if needs_family => t!("Steam last listed this game as excluded from family sharing.").into(),
        _ => t!("Steam Family").into(),
    };
    let (occupancy, remedy) = match &status.availability {
        Availability::Available { free_copies, total_copies }
            if current_report && (borrowed || confirmed_owned) && (needs_family || *total_copies > 1) =>
            (format!("{}: {free_copies}/{total_copies}", free_copies_label()), None),
        Availability::Available { .. } if current_report && confirmed_owned => return None,
        Availability::Conflict(LenderConflict::PreferredLenderBusy { lender, free_copies, total_copies, .. }) if current_source => {
            let kind = busy_copy_kind(state,status,*lender);
            let title = busy_copy_title(kind);
            let occupancy = if kind == BusyCopyKind::Unverified { title.to_owned() }
                else { format!("{title} \u{00b7} {}: {free_copies}/{total_copies}", free_copies_label()) };
            (occupancy, Some(review))
        },
        Availability::Conflict(LenderConflict::AllCopiesInUse { lender, active_players, total_copies }) if current_source =>
            (all_copies_busy_title(state, view, *lender, active_players, *total_copies).into(), Some(review)),
        // Even an expired conflict keeps the existing negative remedy; neither
        // a holder nor the old count may be described as current.
        Availability::Conflict(_) if view.scoped_report() =>
            (t!("Copy availability unknown").into(), Some(review)),
        // This was already an available personal-copy path under the current
        // scope. Preserve its existing primary without calling the old
        // report fresh or extending it to a borrowed/ambiguous entitlement.
        Availability::Available { .. } if view.scoped_report() && confirmed_owned =>
            (t!("Copy availability unknown").into(), None),
        Availability::Excluded | Availability::NoFamily if needs_family && viewer(state).is_some() && state.online() =>
            (t!("Unavailable").into(), Some(FamilyRemedy::ViewStore)),
        Availability::Offline if needs_family || requires_running_proof =>
            (t!("Family sharing cannot be checked offline.").into(), Some(FamilyRemedy::NoAction)),
        Availability::Unknown if keep_personal_primary_with_unknown(state, app, view, remembered) =>
            (t!("Copy availability unknown").into(), None),
        // All other unresolved cases retain the existing conservative gate.
        _ if needs_family || requires_running_proof =>
            (t!("Copy availability unknown").into(), Some(review)),
        _ => return None,
    };
    Some(FamilyDetail { source, occupancy, remedy, needs_family, review_available })
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::Event;
    use model::{Family, FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp, FamilyStatus, Persona, SharedApp};

    fn source(state: &State, app: AppId) -> CopySource {
        family::copy_source(state, app)
    }

    fn family() -> FamilyStatus {
        FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family {
                id: 1,
                shared_available: true,
                members: [7, 8].map(|steam_id| FamilyMember {
                    steam_id, role: FamilyRole::Adult, ..Default::default()
                }).to_vec(),
                shared: vec![SharedApp { app_id: 10, owners: vec![8], ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn login(id: SteamId) -> Event {
        Event::LoggedIn { steam_id: id, account: "private-login".into() }
    }

    fn view(change: impl FnOnce(&mut Family)) -> State {
        let mut s = State::default();
        s.apply(&login(7));
        connect(&mut s);
        let mut status = family();
        change(status.family.as_mut().unwrap());
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        s
    }

    fn connect(s: &mut State) {
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
    }

    fn report(s: &mut State, players: Vec<FamilyPlayingMember>) {
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![
            FamilyRunningApp { app_id: 10, playing_members: players },
        ] });
    }

    #[test]
    fn m45e_current_personal_receipt_retires_borrowed_disclosure_not_launch_block() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let mut s = current_personal_fixture(vec![8]);
        s.apply(&license_publication(7, 41, 2, None));
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        let mut memory = FamilyRecheck::default();
        let busy = conflict_notice(&s, 10).unwrap();
        assert!(busy.blocked && busy.detail.contains("#8"));
        assert!(borrowed_badge(&s, 10).unwrap().detail.contains("#8"));
        let before = family_detail(&s, 10, &mut memory).unwrap();
        assert!(before.source.contains("#8"));
        assert_eq!(before.occupancy, busy.title);
        assert_eq!(before.remedy, Some(FamilyRemedy::NoAction));

        // The current personal membership receipt and family catalogue arrive
        // independently. Do not attribute this copy to the old lender while
        // they disagree; it is still not permission to use the occupied copy.
        s.apply(&license_publication(7, 41, 2, Some(&[10])));
        assert!(s.has_current_catalog_license(10));
        assert!(borrowed_badge(&s, 10).is_none(), "personal receipt contradicts borrowed attribution");
        let notice = conflict_notice(&s, 10).unwrap();
        assert!(notice.blocked);
        assert_eq!(notice.title, t!("Copy availability unknown"));
        assert_eq!(notice.detail, t!("Copy use not verified"));
        assert!(!family_note(&s, 10).contains("#8"));
        for recheck in [&mut memory, &mut FamilyRecheck::default()] {
            let row = family_detail(&s, 10, recheck).unwrap();
            assert_eq!(row.source, t!("Copy source unknown. Check Family in desktop settings."));
            assert_eq!(row.occupancy, notice.title);
            assert_eq!(row.remedy, before.remedy);
            assert!(row.needs_family);
        }
        assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::AllCopiesInUse));

        let mut owned = family();
        owned.family.as_mut().unwrap().shared[0].owners = vec![7];
        s.apply(&Event::Family { steam_id: 7, result: Ok(owned) });
        assert!(conflict_notice(&s, 10).is_none() && borrowed_badge(&s, 10).is_none());
        let row = family_detail(&s, 10, &mut memory).unwrap();
        assert!(!row.needs_family && !row.source.contains("#8"));
        assert_eq!(row.source, t!("Owned by {names}", names = t!("You")));
        assert_eq!(row.occupancy, t!("Copy availability unknown"));
        report(&mut s, vec![]);
        assert!(family_detail(&s, 10, &mut memory).is_none());
        assert_eq!(family_launch_block(&s, 10), None);
    }

    #[test]
    fn m45e_member_leaves_then_same_app_changes_family_and_old_session_reports_arrive() {
        let mut s = current_personal_fixture(vec![8]);
        s.apply(&license_publication(7, 41, 2, None));
        let mut memory = FamilyRecheck::default();
        let old_busy = vec![FamilyPlayingMember { member: 8, owner: 8 }];
        report(&mut s, old_busy.clone());
        assert!(borrowed_badge(&s, 10).unwrap().detail.contains("#8"));
        assert!(conflict_notice(&s, 10).unwrap().detail.contains("#8"));
        assert!(family_detail(&s, 10, &mut memory).unwrap().source.contains("#8"));

        let mut left = family();
        left.family.as_mut().unwrap().members.retain(|m| m.steam_id != 8);
        s.apply(&Event::Family { steam_id: 7, result: Ok(left) });
        report(&mut s, old_busy.clone());
        assert!(borrowed_badge(&s, 10).is_none() && conflict_notice(&s, 10).is_none());
        assert!(!family_detail(&s, 10, &mut memory).unwrap().source.contains("#8"));

        s.apply(&login(7));
        s.apply(&Event::Link(Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 42 });
        connect(&mut s);
        let mut replacement = family();
        let group = replacement.family.as_mut().unwrap();
        group.id = 2;
        group.members[1].steam_id = 9;
        group.shared[0].owners = vec![9];
        s.apply(&Event::Family { steam_id: 7, result: Ok(replacement) });
        s.apply(&Event::Apps(vec![model::OwnedApp { app_id: 10, ..Default::default() }]));
        let new_report = |players| Event::FamilyRunningApps { steam_id: 7, family_id: 2,
            apps: vec![FamilyRunningApp { app_id: 10, playing_members: players }] };
        let generic = borrowed_badge(&s, 10).unwrap();
        assert_eq!(generic.detail, generic_family_source());
        assert!(conflict_notice(&s, 10).is_none());
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::NoAction));

        s.apply(&new_report(vec![FamilyPlayingMember { member: 9, owner: 9 }]));
        let badge = borrowed_badge(&s, 10).unwrap();
        let notice = conflict_notice(&s, 10).unwrap();
        let row = family_detail(&s, 10, &mut memory).unwrap();
        assert!(badge.busy && notice.blocked);
        assert!(badge.detail.contains("#9") && notice.detail.contains("#9") && row.source.contains("#9"));
        assert_eq!(row.occupancy, notice.title);
        // Same viewer and AppID, but the family/epoch of both arrivals is old.
        report(&mut s, old_busy);
        s.apply(&license_publication(7, 41, 3, None));
        s.apply(&license_publication(7, 41, 3, Some(&[10])));
        assert!(!s.has_current_catalog_license(10));
        assert_eq!(borrowed_badge(&s, 10), Some(badge));
        assert_eq!(conflict_notice(&s, 10), Some(notice));
        assert_eq!(family_detail(&s, 10, &mut memory), Some(row));
        s.apply(&new_report(vec![]));
        let free = borrowed_badge(&s, 10).unwrap();
        assert!(!free.busy && free.detail.contains("#9"));
        assert!(conflict_notice(&s, 10).is_none());
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_none());
    }

    #[test]
    fn w50_detail_copy_review_witness_requires_same_live_app_and_catalogue() {
        let mut s = State::default();
        s.apply(&login(7));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 21 });
        s.apply(&Event::Link(Link::Online));
        connect(&mut s);
        let mut status = family();
        let group = status.family.as_mut().unwrap();
        group.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
        group.shared[0].owners = vec![8, 9];
        s.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        let witness = copy_review_witness(&s, 10).expect("verified multiple-copy review");
        assert_eq!(witness.get(&s), Some(&10));
        assert!(copy_review_witness(&s, 11).is_none());
        assert_eq!(copy_review_witness(&s, 10), Some(witness.clone()));
        // A same-owner catalogue change retires the original review even
        // when the replacement is still a valid multiple/preferred-copy row.
        status.family.as_mut().unwrap().preferred.push((10, 8));
        s.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        assert!(witness.get(&s).is_none());
        let current = copy_review_witness(&s, 10).expect("new verified review");
        assert_ne!(current, witness);
        s.apply(&Event::Link(Link::Offline));
        assert!(copy_review_witness(&s, 10).is_none());
        assert!(current.get(&s).is_none());
        s.apply(&login(8));
        s.apply(&Event::LaunchEpoch { owner: 8, epoch: 22 });
        s.apply(&Event::Link(Link::Online));
        assert!(copy_review_witness(&s, 10).is_none());
        assert!(current.get(&s).is_none());
    }

    #[test]
    fn w48_stale_sole_report_redacts_member_but_retains_negative_gate() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let mut s = view(|_| {});
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        let mut projected = projection(&s, 10);
        assert!(projected.current_report());
        assert!(display_remaining(&s, 10).is_some_and(|left| left > std::time::Duration::ZERO));
        assert!(project_family_note(&s, &projected).contains("#8"));
        // Simulate only the presentation deadline. Keep the real reducer and
        // negative gate unchanged, as in the client's dual-clock expiry.
        projected.display_fresh = false;
        assert!(projected.scoped_report() && !projected.current_report());
        let badge = project_borrowed_badge(&s, &projected).unwrap();
        assert!(badge.busy);
        assert_eq!(badge.pill, t!("Copy use not verified"));
        assert_eq!(badge.detail, generic_family_source());
        let warning = project_conflict(&s, &projected).unwrap();
        assert!(warning.blocked);
        assert_eq!(warning.title, t!("Copy availability unknown"));
        assert!(!project_family_note(&s, &projected).contains("#8"));
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
        assert!(!detail.source.contains("#8"));
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));
        assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::AllCopiesInUse));
        s.apply(&Event::Link(Link::Offline));
        assert!(display_remaining(&s, 10).is_none());
        assert!(!family_note(&s, 10).contains("#8"));
    }

    #[test]
    fn w52_sole_owned_and_borrowed_full_pool_share_the_exact_proven_title() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        for (owner, title) in [(7, t!("Your copy is in use")), (8, t!("Borrowed copy in use"))] {
            let mut s = view(|f| f.shared[0].owners = vec![owner]);
            report(&mut s, vec![FamilyPlayingMember { member: 8, owner }]);
            let mut projected = projection(&s, 10);
            assert!(projected.current_report());
            assert_eq!(projected.occupancy.as_ref().unwrap().reported_holder(owner), Some(8));
            let notice = project_conflict(&s, &projected).unwrap();
            assert_eq!(notice.title, title);
            assert!(notice.blocked);
            assert!(project_family_note(&s, &projected).contains(title));
            let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
            assert_eq!(detail.occupancy, notice.title);
            assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));
            assert!(!detail.review_available);
            assert_eq!(detail.needs_family, owner != 7);
            assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::AllCopiesInUse));

            // The exact same catalogue/negative launch block without a
            // fresh occupancy witness cannot name a copy as current.
            projected.display_fresh = false;
            let stale = project_conflict(&s, &projected).unwrap();
            assert!(stale.blocked);
            assert_eq!(stale.title, t!("Copy availability unknown"));
            assert_eq!(stale.detail, t!("Copy use not verified"));
            let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
            assert_eq!(detail.occupancy, stale.title);
            assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));

            s.apply(&Event::Link(Link::Offline));
            assert!(conflict_notice(&s, 10).is_none());
            let detail = family_detail(&s, 10, &mut FamilyRecheck::default()).unwrap();
            assert!(!detail.occupancy.contains(title));
            assert!(!detail.review_available);
        }
    }

    #[test]
    fn w52_full_pool_without_exact_holder_or_with_spare_catalogue_copies_stays_generic() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        for (owner, title) in [(7, t!("Your copy is in use")), (8, t!("Borrowed copy in use"))] {
            let mut s = view(|f| f.shared[0].owners = vec![owner]);
            // The original validated reducer resolves owner=0 against a
            // uniquely listed copy. Honor that exact normalized holder.
            report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 0 }]);
            let mut projected = projection(&s, 10);
            assert!(projected.current_report());
            assert_eq!(projected.occupancy.as_ref().unwrap().reported_holder(owner), Some(8));
            assert_eq!(project_conflict(&s, &projected).unwrap().title, title);
            // Deliberately strip the projection's fresh attribution witness:
            // catalogue + required lender alone must not supply that title.
            projected.occupancy = None;
            let notice = project_conflict(&s, &projected).unwrap();
            assert_eq!(notice.title, t!("Family copy in use"));
            assert!(notice.blocked);
            let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
            assert_eq!(detail.occupancy, notice.title);
            assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));
            assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::AllCopiesInUse));
        }
        let mut s = view(|f| {
            f.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
            f.shared[0].owners = vec![7, 8];
        });
        report(&mut s, vec![FamilyPlayingMember { member:8, owner:7 }, FamilyPlayingMember {member:9, owner:8}]);
        let projected = projection(&s, 10);
        assert!(projected.current_report());
        let notice = project_conflict(&s, &projected).unwrap();
        assert!(notice.blocked);
        assert_eq!(notice.title, t!("All family copies in use"));
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
        assert_eq!(detail.occupancy, notice.title);
        assert_eq!(detail.remedy, Some(FamilyRemedy::ReviewCopies));
        assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::AllCopiesInUse));

        // A real occupied single copy but contradictory required-lender
        // metadata must not acquire the owned/borrowed-specific title.
        let mut s = view(|_| {});
        report(&mut s, vec![FamilyPlayingMember { member:8, owner:8 }]);
        let mut projected=projection(&s, 10);
        projected.status.availability=Availability::Conflict(LenderConflict::AllCopiesInUse {
            lender:Some(7),active_players:vec![8],total_copies:1,
        });
        let notice=project_conflict(&s,&projected).unwrap();
        assert!(notice.blocked);
        assert_eq!(notice.title,t!("Family copy in use"));
        assert_eq!(project_family_detail(&s,10,&mut FamilyRecheck::default(),&projected).unwrap().occupancy,notice.title);
    }

    #[test]
    fn w52_owned_busy_required_copy_is_not_the_saved_preferred_relative() {
        let mut s = view(|f| {
            f.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
            f.shared[0].owners = vec![7,8];
            f.preferred.push((10,8));
        });
        report(&mut s,vec![FamilyPlayingMember { member:9,owner:7 }]);
        let projected=projection(&s,10);
        assert!(projected.current_report());
        assert!(matches!(&projected.status.ownership,Ownership::Owned { preferred_lender:Some(8),.. }));
        assert!(matches!(projected.status.conflict(),
            Some(LenderConflict::PreferredLenderBusy { lender:7,free_copies:1,total_copies:2,.. })));
        assert_eq!(busy_copy_kind(&s,&projected.status,7),BusyCopyKind::Own);
        assert_eq!(busy_copy_kind(&s,&projected.status,8),BusyCopyKind::Unverified);
        let notice=project_conflict(&s,&projected).unwrap();
        assert_eq!(notice.title,t!("Your copy is in use"));
        assert_ne!(notice.title,t!("Preferred copy in use"));
        assert!(!notice.blocked);
        assert!(notice.detail.contains("#9") && notice.detail.contains("#7"));
        assert!(!notice.detail.contains("#8"));
        let note=project_family_note(&s,&projected);
        assert!(note.contains(&notice.title));
        assert!(!note.contains(t!("Preferred copy in use")));
        let detail=project_family_detail(&s,10,&mut FamilyRecheck::default(),&projected).unwrap();
        assert!(detail.occupancy.starts_with(&notice.title) && detail.occupancy.contains("1/2"));
        assert_eq!(detail.remedy,Some(FamilyRemedy::ReviewCopies));
        assert!(!detail.needs_family);
    }

    #[test]
    fn w52_preferred_required_copy_keeps_label_only_with_exact_matching_evidence() {
        let mut s=view(|f| {
            f.members.push(FamilyMember { steam_id:9,role:FamilyRole::Adult,..Default::default() });
            f.shared[0].owners=vec![8,9]; f.preferred.push((10,8));
        });
        report(&mut s,vec![FamilyPlayingMember {member:9,owner:8}]);
        let mut projected=projection(&s,10);
        assert!(projected.current_report());
        assert_eq!(busy_copy_kind(&s,&projected.status,8),BusyCopyKind::Preferred);
        let notice=project_conflict(&s,&projected).unwrap();
        assert_eq!(notice.title,t!("Preferred copy in use"));
        assert!(notice.detail.contains("#8") && notice.detail.contains("#9"));
        assert!(!notice.blocked);
        let detail=project_family_detail(&s,10,&mut FamilyRecheck::default(),&projected).unwrap();
        assert!(detail.occupancy.starts_with(&notice.title) && detail.occupancy.contains("1/2"));
        let remedy=detail.remedy;
        // Deliberately contradictory synthetic attribution must not borrow the
        // other saved preferred copy's label or reveal named people/counts.
        projected.status.availability=Availability::Conflict(LenderConflict::PreferredLenderBusy {
            lender:9,active_player:8,free_copies:1,total_copies:2,
        });
        assert_eq!(busy_copy_kind(&s,&projected.status,9),BusyCopyKind::Unverified);
        let notice=project_conflict(&s,&projected).unwrap();
        assert_eq!(notice.title,t!("Copy availability unknown"));
        assert_eq!(notice.detail,t!("Copy use not verified"));
        assert!(!notice.blocked);
        let badge = project_borrowed_badge(&s, &projected).unwrap();
        assert_eq!(badge.detail, generic_family_source());
        assert_eq!(badge.pill, t!("Copy use not verified"));
        assert!(badge.busy);
        let note=project_family_note(&s,&projected);
        assert!(!note.contains("#8") && !note.contains("#9"));
        let detail=project_family_detail(&s,10,&mut FamilyRecheck::default(),&projected).unwrap();
        assert_eq!(detail.occupancy,t!("Copy availability unknown"));
        assert_eq!(detail.remedy,remedy);
        assert!(!detail.source.contains("#8") && !detail.source.contains("#9"));
    }

    #[test]
    fn w48_stale_preferred_copy_never_displays_lenders_or_spare_counts() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let mut s = view(|f| {
            f.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
            f.shared[0].owners = vec![8, 9];
            f.preferred.push((10, 8));
        });
        report(&mut s, vec![FamilyPlayingMember { member: 9, owner: 8 }]);
        let mut projected = projection(&s, 10);
        assert!(project_conflict(&s, &projected).unwrap().detail.contains("#9"));
        projected.display_fresh = false;
        let note = project_family_note(&s, &projected);
        assert!(!note.contains("#8") && !note.contains("#9"));
        let warning = project_conflict(&s, &projected).unwrap();
        assert_eq!(warning.detail, t!("Copy use not verified"));
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert_eq!(detail.remedy, Some(FamilyRemedy::ReviewCopies));
        assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::PreferredLenderBusy));

        report(&mut s, vec![]);
        let mut stale_idle = projection(&s, 10);
        assert!(stale_idle.current_report());
        assert!(project_family_detail(&s, 10, &mut FamilyRecheck::default(), &stale_idle).unwrap().remedy.is_none());
        stale_idle.display_fresh = false;
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &stale_idle).unwrap();
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert_eq!(detail.remedy, Some(FamilyRemedy::ReviewCopies), "old idle borrowed row grants no UI action");
        connect(&mut s);
        assert!(display_remaining(&s, 10).is_none());
        assert!(!family_note(&s, 10).contains("#8"));
    }

    #[test]
    fn w48_stale_personal_available_path_stays_honestly_unknown_not_a_copy_substitution() {
        use crate::builtin::library::{family_launch_block, FamilyLaunchBlock};
        let mut s = current_personal_fixture(vec![7, 8]);
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        let mut projected = projection(&s, 10);
        assert!(projected.current_report());
        projected.display_fresh = false;
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &projected).unwrap();
        assert!(!detail.needs_family && detail.remedy.is_none());
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert_eq!(family_launch_block(&s, 10), None);
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 7 }]);
        let mut occupied = projection(&s, 10);
        occupied.display_fresh = false;
        let detail = project_family_detail(&s, 10, &mut FamilyRecheck::default(), &occupied).unwrap();
        assert_eq!(detail.remedy, Some(FamilyRemedy::ReviewCopies));
        assert_eq!(family_launch_block(&s, 10), Some(FamilyLaunchBlock::PreferredLenderBusy));
    }

    #[test]
    fn w49_family_display_timer_uses_live_report_and_does_not_rearm_absent_scope() {
        let mut s = view(|_| {});
        let mut recheck = FamilyRecheck::default();
        assert!(family_detail_with_display_deadline(&s, 10, &mut recheck).1.is_none());

        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        let (busy, deadline) = family_detail_with_display_deadline(&s, 10, &mut recheck);
        assert!(busy.unwrap().source.contains("#8"));
        let deadline = deadline.expect("live observation contributes a wake");
        assert_eq!(family_display_delay(Some(deadline), deadline - Duration::from_millis(3)),
            Some(Duration::from_millis(3)));
        assert_eq!(family_display_delay(Some(deadline), deadline), Some(Duration::ZERO));
        assert_eq!(family_display_delay(None, deadline), None);

        report(&mut s, vec![]);
        let (available, replacement) = family_detail_with_display_deadline(&s, 10, &mut recheck);
        assert!(available.unwrap().remedy.is_none());
        assert!(replacement.is_some(), "a current replacement carries its own expiry");

        s.apply(&login(9));
        let (switched, delayed) = family_detail_with_display_deadline(&s, 10, &mut recheck);
        assert!(delayed.is_none(), "new login cannot reuse the previous deadline");
        assert!(switched.is_none_or(|detail| !detail.source.contains("#8")));
    }

    #[test]
    fn family_copy_distinguishes_sole_preferred_and_missing_lenders() {
        assert_eq!(source(&view(|_| {}), 10), CopySource::Sole(8));
        assert_eq!(source(&view(|f| f.shared[0].owners = vec![7]), 10), CopySource::Sole(7));
        assert_eq!(source(&view(|f| f.shared[0].owners.push(7)), 10), CopySource::Multiple);
        assert_eq!(source(&view(|f| {
            f.shared[0].owners.push(7);
            f.preferred.push((10, 8));
        }), 10), CopySource::Preferred(8));
        assert_eq!(source(&view(|f| f.shared[0].excluded = true), 10), CopySource::Excluded);
        assert_eq!(source(&view(|_| {}), 99), CopySource::Unknown);
    }

    #[test]
    fn family_copy_rejects_ambiguous_or_incomplete_snapshots() {
        for change in [
            (|f: &mut Family| f.shared_available = false) as fn(&mut Family),
            |f| f.shared[0].owners.clear(),
            |f| f.shared[0].owners.push(8),
            |f| f.shared[0].owners = vec![0],
            |f| f.shared[0].owners = vec![99],
            |f| f.preferred.push((10, 99)),
            |f| f.preferred.extend([(10, 8), (10, 8)]),
            |f| f.members[0].role = FamilyRole::Child,
            |f| f.members.push(f.members[0].clone()),
            |f| f.shared.push(f.shared[0].clone()),
        ] {
            assert_eq!(source(&view(change), 10), CopySource::Unknown);
        }
    }

    #[test]
    fn family_copy_hides_previous_account_on_disconnect_and_switch() {
        let mut s = view(|_| {});
        report(&mut s, vec![]);
        assert!(family_note(&s, 10).contains("#8"));
        assert!(!current(&s).unwrap().contains("private-login"));
        for link in [Link::Offline, Link::Reconnecting { attempt: 1, retry_in: 1 }] {
            s.apply(&Event::Link(link));
            assert_eq!(source(&s, 10), CopySource::Offline);
            assert!(!family_note(&s, 10).contains("#8"));
            assert!(current(&s).unwrap().contains("#7"));
        }
        s.apply(&Event::Link(Link::Online));
        s.apply(&login(9));
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        assert_eq!(source(&s, 10), CopySource::Unknown);
        assert!(!family_note(&s, 10).contains("#8"));
        s.apply(&Event::Family { steam_id: 9, result: Err("timeout".into()) });
        assert_eq!(source(&s, 10), CopySource::Unknown);
        s.apply(&Event::LoggedIn { steam_id: 9, account: "demo".into() });
        assert!(current(&s).is_none() && family_note(&s, 10).is_empty());
    }

    #[test]
    fn w12_family_recheck_keeps_two_apps_in_one_scope_but_not_in_a_new_session() {
        let mut s = view(|_| {});
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let scope = family::family_guard_scope(&s).expect("verified fixture scope");
        let mut memory = FamilyRecheck::default();
        assert!(memory.contains(Some(scope.clone()), 10, Some(true)));
        assert!(memory.contains(Some(scope.clone()), 11, Some(true)));
        assert!(memory.contains(Some(scope.clone()), 10, None));
        assert!(!memory.contains(Some(scope.clone()), 10, Some(false)));
        assert!(memory.contains(Some(scope), 11, None));
        s.apply(&login(7));
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        assert!(!memory.contains(family::family_guard_scope(&s), 11, None));
    }

    #[test]
    fn w16_family_surfaces_share_current_per_app_evidence() {
        let mut s = State::default();
        let catalogue = Event::Family { steam_id: 7, result: Ok(family()) };
        let busy = vec![FamilyPlayingMember { member: 8, owner: 8 }];
        let mut memory = FamilyRecheck::default();
        let check_unknown = |s: &State, recheck: &mut FamilyRecheck| {
            let badge = borrowed_badge(s, 10).expect("static borrowed source is still known");
            assert_eq!(badge.detail, generic_family_source());
            assert!(!badge.busy && conflict_notice(s, 10).is_none());
            assert!(!family_note(s, 10).contains("#8"));
            let detail = family_detail(s, 10, recheck).expect("unknown family state explained");
            assert!(!detail.source.contains("#8"));
            assert_eq!(detail.occupancy, t!("Copy availability unknown"));
            assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));
        };

        s.apply(&login(7));
        s.apply(&catalogue);
        report(&mut s, busy.clone());
        check_unknown(&s, &mut memory);

        connect(&mut s);
        check_unknown(&s, &mut memory);
        report(&mut s, vec![]);
        assert!(borrowed_badge(&s, 10).unwrap().detail.contains("#8"));
        assert!(family_note(&s, 10).contains("#8"));
        assert!(family_detail(&s, 10, &mut memory).unwrap().source.contains("#8"));
        report(&mut s, busy.clone());
        assert!(conflict_notice(&s, 10).unwrap().detail.contains("#8"));
        assert!(borrowed_badge(&s, 10).unwrap().busy);
        // An invalid app row revokes all four disclosures, not just details.
        report(&mut s, vec![busy[0], busy[0]]);
        check_unknown(&s, &mut memory);
        report(&mut s, busy);
        s.apply(&login(7));
        s.apply(&catalogue);
        connect(&mut s);
        check_unknown(&s, &mut memory);
    }

    #[test]
    fn borrowed_badge_and_conflict_notice_project_sanitized_lender_status() {
        let mut s = view(|f| {
            f.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
            f.shared.push(SharedApp { app_id: 20, owners: vec![8, 9], ..Default::default() });
            f.shared.push(SharedApp { app_id: 30, owners: vec![7], ..Default::default() });
            f.preferred.push((20, 8));
        });
        s.apply(&Event::Personas(vec![
            Persona { steam_id: 8, name: "Bob\u{202e}\n\t".into(), ..Default::default() },
            Persona { steam_id: 9, name: "Carol".into(), ..Default::default() },
        ]));

        // Owned game never gets a borrowed badge.
        assert!(borrowed_badge(&s, 30).is_none());
        assert!(conflict_notice(&s, 30).is_none());

        // Borrowed available game shows sanitized lender without control/bidi chars.
        report(&mut s, vec![]);
        let badge = borrowed_badge(&s, 10).expect("borrowed sole app");
        assert!(!badge.busy);
        assert!(badge.detail.contains("#8 Bob"));
        assert!(!badge.detail.contains('\u{202e}'));
        assert!(!badge.detail.contains('\n'));
        assert!(conflict_notice(&s, 10).is_none());

        // Sole lender busy -> blocked conflict notice + busy badge + surfaced in family_note.
        // Preferred lender busy while another copy is free -> non-blocking notice.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 1,
            apps: vec![
                FamilyRunningApp {
                    app_id: 10,
                    playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
                },
                FamilyRunningApp {
                    app_id: 20,
                    playing_members: vec![FamilyPlayingMember { member: 9, owner: 8 }],
                },
            ],
        });

        let busy_badge = borrowed_badge(&s, 10).expect("busy borrowed app");
        assert!(busy_badge.busy);
        let blocked = conflict_notice(&s, 10).expect("sole lender busy");
        assert!(blocked.blocked);
        assert!(blocked.detail.contains("#8 Bob"));
        assert!(family_note(&s, 10).contains(&blocked.title));

        let preferred_busy = conflict_notice(&s, 20).expect("preferred lender busy");
        assert!(!preferred_busy.blocked);
        assert!(preferred_busy.detail.contains("#9 Carol"));
        assert!(preferred_busy.detail.contains("#8 Bob"));

        // Offline and account switch immediately hide borrowed badges and conflict notices.
        s.apply(&Event::Link(Link::Offline));
        assert!(borrowed_badge(&s, 10).is_none());
        assert!(conflict_notice(&s, 10).is_none());
        assert!(conflict_notice(&s, 20).is_none());

        s.apply(&Event::Link(Link::Online));
        s.apply(&login(99));
        assert!(borrowed_badge(&s, 10).is_none());
        assert!(conflict_notice(&s, 10).is_none());
    }
    #[test]
    fn w10_family_detail_requires_running_receipt_and_current_entitlement() {
        let mut s = view(|_| {});
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        let snapshot = |who, rows| Event::FamilyRunningApps { steam_id: who, family_id: 1, apps: rows };
        let mut memory = FamilyRecheck::default();
        let mut ui = |s: &State| family_detail(s, 10, &mut memory).unwrap();
        let initial = ui(&s);
        assert_eq!(initial.remedy, Some(FamilyRemedy::NoAction));
        assert!(!initial.review_available, "sole copy has no alternative");
        assert!(!initial.source.contains("#8"), "no current per-app report");
        s.apply(&snapshot(99, vec![])); // late different account
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&snapshot(7, vec![])); // omitted app is not proof of an idle copy
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&snapshot(7, vec![FamilyRunningApp { app_id: 10, playing_members: vec![] }]));
        assert_eq!(ui(&s).remedy, None);
        s.apply(&snapshot(7, vec![FamilyRunningApp { app_id: 10,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }]));
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&snapshot(7, vec![])); // cannot clear a known occupied copy
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&Event::Link(Link::Offline));
        let offline = ui(&s);
        assert_eq!(offline.remedy, Some(FamilyRemedy::NoAction));
        assert!(!offline.source.contains("#8"));
        assert!(!offline.review_available);
        s.apply(&Event::Link(Link::Online));
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let mut denied = family();
        denied.family.as_mut().unwrap().shared[0].excluded = true;
        s.apply(&Event::Family { steam_id: 7, result: Ok(denied) });
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::ViewStore));
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&snapshot(7, vec![]));
        assert_eq!(ui(&s).remedy, Some(FamilyRemedy::NoAction));
        s.apply(&snapshot(7, vec![FamilyRunningApp { app_id: 10, playing_members: vec![] }]));
        assert_eq!(ui(&s).remedy, None);
        s.apply(&login(99));
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        let foreign = ui(&s);
        assert_eq!(foreign.remedy, Some(FamilyRemedy::NoAction));
        assert!(!foreign.source.contains("#8"));
        assert!(!foreign.review_available);
    }

    #[test]
    fn w15b_missing_owned_row_without_current_license_receipt_keeps_primary_fence() {
        let mut s = view(|f| f.shared[0].owners = vec![7]);
        let mut memory = FamilyRecheck::default();
        assert!(family::owned_app_missing_running_row(&s, 10));
        let detail = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert_eq!(detail.remedy, Some(FamilyRemedy::NoAction));
        // A saved/published display catalogue is not a generation-bound receipt.
        s.apps = Some(std::collections::BTreeMap::from([(10, model::OwnedApp {
            app_id: 10, ..Default::default()
        })]));
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::NoAction));
        report(&mut s, vec![FamilyPlayingMember { member: 99, owner: 7 }]);
        assert!(!family::owned_app_missing_running_row(&s, 10));
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::NoAction));
    }

    fn current_personal_fixture(owners: Vec<SteamId>) -> State {
        let mut s = State::default();
        s.apply(&login(7));
        s.apply(&Event::Link(Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 41 });
        connect(&mut s);
        let mut status = family();
        status.family.as_mut().unwrap().shared[0].owners = owners;
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        s.apply(&Event::Apps(vec![model::OwnedApp { app_id: 10, ..Default::default() }]));
        s.apply(&license_publication(7, 41, 1, None));
        s.apply(&license_publication(7, 41, 1, Some(&[10])));
        s
    }

    fn license_publication(owner: SteamId, epoch: u64, turn: u64, apps: Option<&[AppId]>) -> Event {
        Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner, epoch, turn, apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
        })
    }

    #[test]
    fn w16_personal_missing_row_keeps_primary_and_honest_unknown_only_with_current_receipt() {
        let mut s = current_personal_fixture(vec![7]);
        let mut memory = FamilyRecheck::default();
        let unknown = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(unknown.occupancy, t!("Copy availability unknown"));
        assert_eq!(unknown.remedy, None);
        assert_eq!(family::inspect(&s, 10).availability, Availability::Unknown);
        assert_eq!(family::inspect(&s, 10).copy_counts(), None);
        assert!(!unknown.needs_family);
        s.apply(&license_publication(7, 41, 2, None));
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::NoAction));
        s.apply(&license_publication(7, 41, 1, Some(&[10])));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        s.apply(&license_publication(8, 41, 2, Some(&[10])));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        s.apply(&license_publication(7, 41, 2, Some(&[])));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        s.apply(&license_publication(7, 41, 3, None));
        s.apply(&license_publication(7, 41, 3, Some(&[10])));
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, None);
        s.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 41, blocked: Some(true), app_id: Some(10) });
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        s.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 41, blocked: Some(false), app_id: None });
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, None);
        s.apply(&login(7)); // same numeric owner, prior display list survives
        s.apply(&Event::LaunchEpoch { owner: 7, epoch: 42 });
        connect(&mut s);
        let mut status = family();
        status.family.as_mut().unwrap().shared[0].owners = vec![7];
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        s.apply(&license_publication(7, 41, 4, None));
        s.apply(&license_publication(7, 41, 4, Some(&[10])));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
    }

    #[test]
    fn m26u_personal_preference_alone_does_not_turn_missing_into_a_retired_copy() {
        let mut s = current_personal_fixture(vec![7, 8]);
        let mut memory = FamilyRecheck::default();
        let preference = |lender| Event::PreferredCopyChanged {
            request_id: 1, steam_id: 7, family_id: 1, app_id: 10, lender, result: Ok(()),
        };
        for lender in [8, 7, 8] {
            s.apply(&preference(lender));
            let detail = family_detail(&s, 10, &mut memory).unwrap();
            assert_eq!(detail.remedy, None);
            assert_eq!(detail.source, t!("Owned by {names}", names = t!("You")));
            assert_eq!(detail.occupancy, t!("Copy availability unknown"));
            assert_eq!(family::inspect(&s, 10).copy_counts(), None);
        }
        // The source has not changed. Losing the independent licence is
        // still enough to retire the original personal primary.
        s.apply(&license_publication(7, 41, 2, None));
        s.apply(&preference(7));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        s.apply(&license_publication(7, 41, 2, Some(&[10])));
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, None);

        // Exact occupation of the required personal copy beats a spare or
        // preferred relative's copy. A malformed follow-up cannot revive it.
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 7 }]);
        s.apply(&preference(8));
        assert!(family::inspect(&s, 10).is_busy());
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        report(&mut s, vec![FamilyPlayingMember { member: 99, owner: 7 }]);
        s.apply(&preference(7));
        assert!(!family::owned_app_missing_running_row(&s, 10));
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        // Only an independent, valid current row makes availability known.
        report(&mut s, vec![]);
        let ready = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(family::inspect(&s, 10).copy_counts(), Some((2, 2)));
        assert_eq!(ready.remedy, None);
    }

    #[test]
    fn w16_current_personal_receipt_does_not_bypass_ambiguous_occupied_or_denied_family() {
        let mut s = current_personal_fixture(vec![7, 8]);
        let mut memory = FamilyRecheck::default();
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, None);
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 0 }]);
        let ambiguous = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(ambiguous.occupancy, t!("Copy availability unknown"));
        assert_eq!(ambiguous.remedy, Some(FamilyRemedy::ReviewCopies));
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 7 }]);
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::ReviewCopies));
        report(&mut s, vec![FamilyPlayingMember { member: 99, owner: 7 }]);
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, Some(FamilyRemedy::ReviewCopies));

        let mut s = current_personal_fixture(vec![7, 8]);
        s.apply(&Event::PreferredCopyChanged { request_id: 1, steam_id: 7, family_id: 1,
            app_id: 10, lender: 8, result: Err("synthetic refusal".into()) });
        assert_eq!(family_detail(&s, 10, &mut FamilyRecheck::default()).unwrap().remedy, Some(FamilyRemedy::ReviewCopies));

        let mut s = current_personal_fixture(vec![7]);
        let scope = client::LaunchScope { owner: 7, login_epoch: 41, app_id: 10, turn: 1, phase: client::LaunchPhase::Prepare };
        s.apply(&Event::LaunchScoped { scope, outcome: client::LaunchOutcome::Begun });
        s.apply(&Event::LaunchScoped { scope, outcome: client::LaunchOutcome::Failed("synthetic rejection".into()) });
        assert_eq!(family_detail(&s, 10, &mut FamilyRecheck::default()).unwrap().remedy, Some(FamilyRemedy::NoAction));
        let other = client::LaunchScope { app_id: 11, turn: 2, ..scope };
        s.apply(&Event::LaunchScoped { scope: other, outcome: client::LaunchOutcome::Begun });
        assert_eq!(family_detail(&s, 10, &mut FamilyRecheck::default()).unwrap().remedy, Some(FamilyRemedy::NoAction));

        let s = current_personal_fixture(vec![8]);
        assert_eq!(family_detail(&s, 10, &mut FamilyRecheck::default()).unwrap().remedy, Some(FamilyRemedy::NoAction));
    }

    #[test]
    fn m26c_cold_detail_waits_for_exact_catalogue_or_running_evidence() {
        let mut s = current_personal_fixture(vec![7]);
        let mut memory = FamilyRecheck::default();
        // The library already has the title; an in-flight permit publication
        // is not its current licence, and does not imply a free family copy.
        s.apply(&license_publication(7, 41, 2, None));
        let cold = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(cold.source, t!("Steam Family"));
        assert_eq!(cold.occupancy, t!("Copy availability unknown"));
        assert_eq!(cold.remedy, Some(FamilyRemedy::NoAction));
        let offer = family::FamilyRecheckOffer::current_availability(&s, 10).unwrap();
        // A stale catalogue receipt, other title, or empty notification is
        // not the requested app's authoritative readiness readback.
        s.apply(&license_publication(7, 41, 1, Some(&[10])));
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![
            FamilyRunningApp { app_id: 11, playing_members: vec![] },
        ] });
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![] });
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap(), cold);
        assert!(offer.matches(&s));
        // A current explicit row, not the request itself or display cache,
        // permits recovery in this very same visit without a launch.
        report(&mut s, vec![]);
        assert!(matches!(family::inspect(&s, 10).availability, Availability::Available { .. }));
        assert_eq!(family_detail(&s, 10, &mut memory), None);
        assert!(!offer.matches(&s));
        assert!(s.launch_outcome.is_none());
    }

    #[test]
    fn m26c_exact_fresh_copy_report_retires_unknown_after_failed_launch() {
        let mut s = current_personal_fixture(vec![7]);
        let mut memory = FamilyRecheck::default();
        let scope = client::LaunchScope { owner: 7, login_epoch: 41, app_id: 10,
            turn: 1, phase: client::LaunchPhase::Prepare };
        s.apply(&Event::LaunchScoped { scope, outcome: client::LaunchOutcome::Begun });
        s.apply(&Event::LaunchScoped { scope, outcome: client::LaunchOutcome::Failed("synthetic refusal".into()) });
        let denied = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(denied.occupancy, t!("Copy availability unknown"));
        assert_eq!(denied.remedy, Some(FamilyRemedy::NoAction));
        report(&mut s, vec![FamilyPlayingMember { member: 8, owner: 7 }]);
        assert!(family_detail(&s, 10, &mut memory).unwrap().remedy.is_some());
        report(&mut s, vec![]);
        assert_eq!(family_detail(&s, 10, &mut memory), None,
            "new exact availability must not remain masked by the historical failure");
        // A subsequent invalid occupancy must withdraw the recovered route;
        // the old success must not silently become a current grant.
        report(&mut s, vec![FamilyPlayingMember { member: 99, owner: 7 }]);
        let unknown = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(unknown.occupancy, t!("Copy availability unknown"));
        assert!(unknown.remedy.is_some());
    }
    #[test]
    fn w14_family_review_requires_live_multiple_copy_scope_and_current_report() {
        let mut s = view(|_| {});
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let mut status = family();
        let group = status.family.as_mut().unwrap();
        group.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
        group.shared[0].owners.push(9);
        group.preferred.push((10, 8));
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        let mut memory = FamilyRecheck::default();
        let unresolved = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(unresolved.remedy, Some(FamilyRemedy::ReviewCopies));
        assert!(unresolved.review_available, "current multiple-copy scope can open read-only review");
        assert!(!unresolved.source.contains("#8"), "unknown per-app occupancy cannot expose stale chosen lender");
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![FamilyRunningApp {
            app_id: 10, playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
        }] });
        let busy = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(busy.remedy, Some(FamilyRemedy::ReviewCopies));
        assert!(busy.review_available);
        assert!(busy.source.contains("#8"), "current preferred-copy report");
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![FamilyRunningApp {
            app_id: 10, playing_members: vec![],
        }] });
        assert_eq!(family_detail(&s, 10, &mut memory).unwrap().remedy, None);
        s.apply(&login(7)); // same numeric account, new connection
        let revoked = family_detail(&s, 10, &mut memory).unwrap();
        assert_eq!(revoked.remedy, Some(FamilyRemedy::NoAction));
        assert!(!revoked.review_available && !revoked.source.contains("#8"));
    }

}
