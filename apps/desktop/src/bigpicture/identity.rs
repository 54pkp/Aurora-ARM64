//! Read-only projections of the current login. An installed game is not proof of ownership.
use client::{Link, State, state::Phase};
use i18n::t;
use model::{AppId, FamilyRole, SteamId};

pub(super) fn viewer(state: &State) -> Option<SteamId> {
    (state.phase == Phase::LoggedIn && state.steam_id != 0 && state.account != "demo")
        .then_some(state.steam_id)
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

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Offline,
    Unknown,
    NoFamily,
    Excluded,
    Multiple,
    Sole(SteamId),
    Preferred(SteamId),
}

fn source(state: &State, app: AppId) -> Source {
    let Some(me) = viewer(state) else { return Source::Unknown };
    if !state.online() { return Source::Offline; }
    let Some(Ok(status)) = &state.family else { return Source::Unknown };
    if status.invites.iter().any(|i| i.family_id == 0 || i.inviter == me) { return Source::Unknown; }
    let Some(group) = &status.family else {
        return if status.role == FamilyRole::Unknown { Source::NoFamily } else { Source::Unknown };
    };
    let member = |id| {
        let mut rows = group.members.iter().filter(|m| m.steam_id == id);
        id != 0 && rows.next().is_some_and(|m| m.role != FamilyRole::Unknown
            && (id != me || m.role == status.role)) && rows.next().is_none()
    };
    if app == 0 || group.id == 0 || !group.shared_available || !member(me) {
        return Source::Unknown;
    }
    let mut rows = group.shared.iter().filter(|a| a.app_id == app);
    let Some(row) = rows.next() else { return Source::Unknown };
    if rows.next().is_some() { return Source::Unknown; }
    if row.excluded { return Source::Excluded; }
    if row.owners.is_empty() || row.owners.len() > group.members.len()
        || row.owners.iter().enumerate().any(|(i, id)| !member(*id) || row.owners[..i].contains(id))
    {
        return Source::Unknown;
    }
    // A missing preferred lender can also mean the preferences request failed.
    let mut choices = group.preferred.iter().filter(|(a, _)| *a == app);
    if let Some((_, id)) = choices.next()
        && (choices.next().is_some() || !row.owners.contains(id))
    {
        return Source::Unknown;
    }
    match row.owners.as_slice() {
        [id] => Source::Sole(*id),
        _ => group.preferred_copy(app).map_or(Source::Multiple, Source::Preferred),
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn selectable_family(state: &State, app: AppId) -> Option<&model::Family> {
    if !matches!(source(state, app), Source::Multiple | Source::Preferred(_)) {
        return None;
    }
    state.family.as_ref()?.as_ref().ok()?.family.as_ref()
}

pub(super) fn family_note(state: &State, app: AppId) -> String {
    let Some(who) = current(state) else { return String::new() };
    let note: String = match source(state, app) {
        Source::Offline => t!("Family sharing cannot be checked offline.").into(),
        Source::Unknown => t!("Copy source unknown. Check Family in desktop settings.").into(),
        Source::NoFamily => t!("No family in the last Steam report.").into(),
        Source::Excluded => t!("Steam last listed this game as excluded from family sharing.").into(),
        Source::Multiple => t!("Multiple family copies were listed. Preferred copy unknown.").into(),
        Source::Sole(id) => t!("Last reported sole owner: {member}", member = label(state, id)),
        Source::Preferred(id) => t!("Last reported preferred copy: {member}", member = label(state, id)),
    };
    format!("{who}\n{note}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::Event;
    use model::{Family, FamilyMember, FamilyStatus, SharedApp};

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
        assert_eq!(source(&view(|_| {}), 10), Source::Sole(8));
        assert_eq!(source(&view(|f| f.shared[0].owners = vec![7]), 10), Source::Sole(7));
        assert_eq!(source(&view(|f| f.shared[0].owners.push(7)), 10), Source::Multiple);
        assert_eq!(source(&view(|f| {
            f.shared[0].owners.push(7);
            f.preferred.push((10, 8));
        }), 10), Source::Preferred(8));
        assert_eq!(source(&view(|f| f.shared[0].excluded = true), 10), Source::Excluded);
        assert_eq!(source(&view(|_| {}), 99), Source::Unknown);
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
            assert_eq!(source(&view(change), 10), Source::Unknown);
        }
    }

    #[test]
    fn family_copy_hides_previous_account_on_disconnect_and_switch() {
        let mut s = view(|_| {});
        assert!(family_note(&s, 10).contains("#8"));
        assert!(!current(&s).unwrap().contains("private-login"));
        for link in [Link::Offline, Link::Reconnecting { attempt: 1, retry_in: 1 }] {
            s.apply(&Event::Link(link));
            assert_eq!(source(&s, 10), Source::Offline);
            assert!(!family_note(&s, 10).contains("#8"));
            assert!(current(&s).unwrap().contains("#7"));
        }
        s.apply(&Event::Link(Link::Online));
        s.apply(&login(9));
        s.apply(&Event::Family { steam_id: 7, result: Ok(family()) });
        assert_eq!(source(&s, 10), Source::Unknown);
        assert!(!family_note(&s, 10).contains("#8"));
        s.apply(&Event::Family { steam_id: 9, result: Err("timeout".into()) });
        assert_eq!(source(&s, 10), Source::Unknown);
        s.apply(&Event::LoggedIn { steam_id: 9, account: "demo".into() });
        assert!(current(&s).is_none() && family_note(&s, 10).is_empty());
    }
}
