//! Read-only projections of the current login. An installed game is not proof of ownership.
use client::family::{self, CopySource, LenderConflict, Ownership};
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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn selectable_family(state: &State, app: AppId) -> Option<&model::Family> {
    if !matches!(family::copy_source(state, app), CopySource::Multiple | CopySource::Preferred(_)) {
        return None;
    }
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
    let status = family::inspect(state, app);
    let Ownership::Borrowed { lender, owners, .. } = &status.ownership else {
        return None;
    };
    let busy = status.is_busy();
    let pill = if busy { t!("In use").to_string() } else { t!("Borrowed").to_string() };
    let detail = match lender {
        Some(owner) if owners.len() > 1 => t!("Borrowed from {member} · {n} copies", member = label(state, *owner), n = owners.len()),
        Some(owner) => t!("Borrowed from {member}", member = label(state, *owner)),
        None => t!("Borrowed from Steam Family · {n} copies", n = owners.len()),
    };
    Some(BorrowedBadge { pill, detail, busy })
}

pub(super) fn conflict_notice(state: &State, app: AppId) -> Option<ConflictNotice> {
    let status = family::inspect(state, app);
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
    let note: String = match family::copy_source(state, app) {
        CopySource::Offline => t!("Family sharing cannot be checked offline.").into(),
        CopySource::Unknown => t!("Copy source unknown. Check Family in desktop settings.").into(),
        CopySource::NoFamily => t!("No family in the last Steam report.").into(),
        CopySource::Excluded => t!("Steam last listed this game as excluded from family sharing.").into(),
        CopySource::Multiple => t!("Multiple family copies were listed. Preferred copy unknown.").into(),
        CopySource::Sole(id) => t!("Last reported sole owner: {member}", member = label(state, id)),
        CopySource::Preferred(id) => t!("Last reported preferred copy: {member}", member = label(state, id)),
    };
    if let Some(conflict) = conflict_notice(state, app) {
        format!("{who}\n{note}\n{} · {}", conflict.title, conflict.detail)
    } else {
        format!("{who}\n{note}")
    }
}

/// This is an alternative navigation target, never an instruction to start a game or set a lender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FamilyRemedy { ReviewCopies, ViewStore }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FamilyDetail {
    pub source: String,
    pub occupancy: String,
    pub remedy: Option<FamilyRemedy>,
    // Only a negative guard may survive the loss of a report; never retain a lender or a grant.
    pub needs_family: bool,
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

pub(super) fn family_detail(state: &State, app: AppId, was_shared: bool) -> Option<FamilyDetail> {
    use client::family::Availability;
    let status = family::inspect(state, app);
    let personal = viewer(state).and_then(|me| state.player_games.get(&me)).is_some_and(
        |r| r.as_ref().is_ok_and(|games| games.iter().any(|g| g.app_id == app)));
    let needs_family = status.is_borrowed()
        || matches!(status.ownership, Ownership::Excluded { owned_by_viewer: false })
        || was_shared && !personal && !status.is_owned_by_viewer();
    let source: String = match status.source {
        CopySource::Sole(id) if status.is_borrowed() => t!("Borrowed from {member}", member = label(state, id)),
        CopySource::Preferred(id) => t!("Last reported preferred copy: {member}", member = label(state, id)),
        CopySource::Multiple | CopySource::Sole(_) if status.is_borrowed() =>
            i18n::steam_loc_or("#FamilyGroup_GameAvailable", "From your Steam Family library"),
        CopySource::Excluded if needs_family => t!("Steam last listed this game as excluded from family sharing.").into(),
        _ => t!("Steam Family").into(),
    };
    let (occupancy, remedy) = match &status.availability {
        Availability::Available { free_copies, total_copies } if needs_family || *total_copies > 1 =>
            (format!("{}: {free_copies}/{total_copies}", free_copies_label()), None),
        Availability::Conflict(LenderConflict::PreferredLenderBusy { free_copies, total_copies, .. }) =>
            (format!("{} · {}: {free_copies}/{total_copies}", t!("Preferred copy in use"), free_copies_label()), Some(FamilyRemedy::ReviewCopies)),
        Availability::Conflict(LenderConflict::AllCopiesInUse { .. }) =>
            (t!("All family copies in use").into(), Some(FamilyRemedy::ReviewCopies)),
        Availability::Excluded | Availability::NoFamily if needs_family =>
            (t!("Unavailable").into(), Some(FamilyRemedy::ViewStore)),
        Availability::Offline if needs_family =>
            (t!("Family sharing cannot be checked offline.").into(), Some(FamilyRemedy::ReviewCopies)),
        Availability::Unknown if needs_family =>
            (format!("{}: {}", free_copies_label(), t!("Unknown")), Some(FamilyRemedy::ReviewCopies)),
        _ => return None,
    };
    Some(FamilyDetail { source, occupancy, remedy, needs_family })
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
        let mut status = family();
        change(status.family.as_mut().unwrap());
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        s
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
        let snapshot = |who, rows| Event::FamilyRunningApps { steam_id: who, family_id: 1, apps: rows };
        let ui = |s: &State, old| family_detail(s, 10, old).unwrap();
        assert_eq!(ui(&s, false).remedy, Some(FamilyRemedy::ReviewCopies));
        s.apply(&snapshot(99, vec![])); // late different account
        assert_eq!(ui(&s, true).remedy, Some(FamilyRemedy::ReviewCopies));
        s.apply(&snapshot(7, vec![]));
        assert_eq!(ui(&s, true).remedy, None);
        s.apply(&snapshot(7, vec![FamilyRunningApp { app_id: 10,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }]));
        assert_eq!(ui(&s, true).remedy, Some(FamilyRemedy::ReviewCopies));
        s.apply(&Event::Link(Link::Offline));
        let offline = ui(&s, true);
        assert_eq!(offline.remedy, Some(FamilyRemedy::ReviewCopies));
        assert!(!offline.source.contains("#8"));
        s.apply(&Event::Link(Link::Online));
        let mut denied = family();
        denied.family.as_mut().unwrap().shared[0].excluded = true;
        s.apply(&Event::Family { steam_id: 7, result: Ok(denied) });
        assert_eq!(ui(&s, true).remedy, Some(FamilyRemedy::ViewStore));
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        assert_eq!(ui(&s, true).remedy, Some(FamilyRemedy::ReviewCopies));
        s.apply(&snapshot(7, vec![]));
        assert_eq!(ui(&s, true).remedy, None);
    }

}
