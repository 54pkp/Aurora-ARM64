//! Read-only projections of the current login. An installed game is not proof of ownership.
use client::family::{self, AppFamilyStatus, Availability, CopySource, LenderConflict, Ownership};
use client::{Link, State};
use i18n::t;
use model::{AppId, SteamId};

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
}

impl FamilyProjection {
    fn current_report(&self) -> bool {
        self.scope.is_some() && match &self.status.availability {
            Availability::Available { free_copies, total_copies } =>
                *free_copies > 0 && *free_copies <= *total_copies,
            Availability::Conflict(_) => true,
            _ => false,
        }
    }

    fn copy_access_scope(&self) -> Option<family::FamilyGuardScope> {
        if matches!(self.status.source, CopySource::Multiple | CopySource::Preferred(_)) {
            self.scope.clone()
        } else {
            None
        }
    }
}

fn projection(state: &State, app: AppId) -> FamilyProjection {
    FamilyProjection { status: family::inspect(state, app), scope: connected_family(state) }
}

pub(super) fn copy_access_scope(state: &State, app: AppId) -> Option<family::FamilyGuardScope> {
    projection(state, app).copy_access_scope()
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
    let view = projection(state, app);
    let Ownership::Borrowed { lender, owners, .. } = &view.status.ownership else {
        return None;
    };
    let current_report = view.current_report();
    let busy = current_report && view.status.is_busy();
    let pill = if busy { t!("In use").to_string() } else { t!("Borrowed").to_string() };
    let detail = if current_report {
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

fn project_conflict(state: &State, view: &FamilyProjection) -> Option<ConflictNotice> {
    if !view.current_report() { return None; }
    let status = &view.status;
    let conflict = status.conflict()?;
    Some(match conflict {
        LenderConflict::AllCopiesInUse { active_players, total_copies, .. } => {
            let title = if *total_copies > 1 {
                t!("All family copies in use").to_string()
            } else if status.is_borrowed() {
                t!("Borrowed copy in use").to_string()
            } else {
                t!("Family copy in use").to_string()
            };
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
            let title = t!("Preferred copy in use").to_string();
            let detail = if active_player == lender {
                t!("{member}'s copy is in use. {n} other family copy available.", member = label(state, *lender), n = free_copies)
            } else {
                t!("{player} is using {lender}'s copy. {n} other family copy available.", player = label(state, *active_player), lender = label(state, *lender), n = free_copies)
            };
            ConflictNotice { title, detail, blocked: false }
        }
    })
}

pub(super) fn family_note(state: &State, app: AppId) -> String {
    let Some(who) = current(state) else { return String::new() };
    let view = projection(state, app);
    let current_report = view.current_report();
    let note: String = match view.status.source {
        CopySource::Offline => t!("Family sharing cannot be checked offline.").into(),
        CopySource::Unknown => t!("Copy source unknown. Check Family in desktop settings.").into(),
        CopySource::NoFamily => t!("No family in the last Steam report.").into(),
        CopySource::Excluded => t!("Steam last listed this game as excluded from family sharing.").into(),
        CopySource::Multiple if current_report => t!("Multiple family copies were listed. Preferred copy unknown.").into(),
        CopySource::Sole(id) if current_report => t!("Last reported sole owner: {member}", member = label(state, id)),
        CopySource::Preferred(id) if current_report => t!("Last reported preferred copy: {member}", member = label(state, id)),
        CopySource::Multiple | CopySource::Sole(_) | CopySource::Preferred(_) => generic_family_source(),
    };
    if let Some(conflict) = project_conflict(state, &view) {
        format!("{who}\n{note}\n{} · {}", conflict.title, conflict.detail)
    } else {
        format!("{who}\n{note}")
    }
}

/// This is an alternative navigation target, never an instruction to start a game or set a lender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FamilyRemedy {
    ReviewCopies,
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

pub(super) fn family_detail(state: &State, app: AppId, recheck: &mut FamilyRecheck) -> Option<FamilyDetail> {
    let view = projection(state, app);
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
    let source: String = match status.source {
        CopySource::Sole(id) if borrowed && current_report => t!("Borrowed from {member}", member = label(state, id)),
        CopySource::Preferred(id) if borrowed && current_report => t!("Last reported preferred copy: {member}", member = label(state, id)),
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
        Availability::Conflict(LenderConflict::PreferredLenderBusy { free_copies, total_copies, .. }) if current_report =>
            (format!("{} · {}: {free_copies}/{total_copies}", t!("Preferred copy in use"), free_copies_label()), Some(review)),
        Availability::Conflict(LenderConflict::AllCopiesInUse { .. }) if current_report =>
            (t!("All family copies in use").into(), Some(review)),
        Availability::Excluded | Availability::NoFamily if needs_family && viewer(state).is_some() && state.online() =>
            (t!("Unavailable").into(), Some(FamilyRemedy::ViewStore)),
        Availability::Offline if needs_family || requires_running_proof =>
            (t!("Family sharing cannot be checked offline.").into(), Some(FamilyRemedy::NoAction)),
        Availability::Unknown if keep_personal_primary_with_unknown(state, app, &view, remembered) =>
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
