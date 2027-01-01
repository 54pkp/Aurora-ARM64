//! Offline mode in the UI, like Steam's: the "Connection error" window at
//! sign-in, the Offline / Reconnecting badge in the top bar, "Go online" in
//! the account menu, and a clean "You're offline" state for pages that need
//! Steam. The engine side lives in `client` (session.rs, offline.rs).

use crate::app::SteamApp;
use crate::login::{LoginForm, RecoveryIntent, RecoveryNotice};
use client::{Command, Event, Link};
use egui::{Align2, Color32, CornerRadius, Margin, Sense, Stroke, Ui, vec2};
use i18n::t;
use std::borrow::Cow;
use std::time::Duration;
use ui::{Theme, icons, widgets as w};

/// Personal projections require a current authenticated owner, not an ID left in a snapshot.
pub(crate) fn session_owner(state: &client::State) -> Option<model::SteamId> {
    (state.phase == client::state::Phase::LoggedIn && state.steam_id != 0 && state.account != "demo")
        .then_some(state.steam_id)
}

pub(crate) fn matches_session(state: &client::State, expected: Option<model::SteamId>) -> bool {
    expected.is_some() && session_owner(state) == expected
}

use client::cloud::{CloudPendingKey, CloudPendingReadout};

pub(crate) fn current_pending(
    state: &client::State,
) -> Option<(CloudPendingKey, &std::collections::BTreeSet<model::AppId>)> {
    let (key, apps) = state.cloud_pending_readout().ready()?;
    (cloud_live(state) && session_owner(state) == Some(key.owner)
        && key.login_epoch != 0 && key.login_epoch == state.launch_epoch
        && key.connection != 0 && key.read != 0)
        .then_some((key, apps))
}

pub(crate) fn owns_pending_save(state: &client::State, key: CloudPendingKey, id: model::AppId) -> bool {
    id != 0 && current_pending(state).is_some_and(|(current, apps)| current == key && apps.contains(&id))
}

pub(crate) fn pending_save_summary(readout: &CloudPendingReadout) -> Option<String> {
    Some(match readout {
        CloudPendingReadout::Unauthenticated => return None,
        CloudPendingReadout::Loading => t!("Checking pending cloud saves…").into(),
        CloudPendingReadout::Failed => t!("Could not check pending cloud saves").into(),
        CloudPendingReadout::Stale => t!("Pending saves not current. Reconnect to check.").into(),
        CloudPendingReadout::Ready { apps, .. } if apps.is_empty() => t!("No pending cloud saves").into(),
        CloudPendingReadout::Ready { apps, .. } => t!("{n} games pending sync", n = apps.len()),
    })
}

/// A queue entry identifies an app, never permission to upload its saves.
pub(crate) struct PendingSaveRow {
    pub app: model::AppId,
    pub label: String,
    pub note: Option<&'static str>,
}

pub(crate) fn pending_save_rows(state: &client::State, local: &local::LocalState) -> Vec<PendingSaveRow> {
    // On Odin the home library is deduplicated by AppId. Review requires the full inventory.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { pending_save_rows_for(state, &local.installations, &local.incomplete_scans) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { pending_save_rows_for(state, &local.games, &[]) }
}

fn pending_save_rows_for(
    state: &client::State, games: &[model::InstalledGame], incomplete: &[std::path::PathBuf],
) -> Vec<PendingSaveRow> {
    let Some((_, apps)) = current_pending(state) else { return Vec::new() };
    apps.iter().copied().filter(|id| *id != 0).map(|app| {
        // Never consult local installation names, paths or cross-login name caches.
        let owned = state.apps.as_ref().and_then(|apps| apps.get(&app)).filter(|a| a.app_id == app);
        let mut label = t!("App {id}", id = app);
        if let Some(name) = owned.map(|a| a.name.trim())
            .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && !n.chars().any(char::is_control))
        {
            label.push_str(" · ");
            label.extend(name.chars().take(64));
        }
        let note = match owned {
            None => Some(t!("Not in the current library")),
            Some(a) if a.cloud.is_none() => Some(t!("Cloud settings unavailable")),
            _ if !state.online() => Some(t!("Reconnect to review")),
            _ if state.cloud_syncing.contains(&app) => Some(t!("Syncing Steam Cloud…")),
            _ if state.playing == Some(app) || state.launching == Some(app) => Some(t!("Running")),
            _ => {
                let mut copies = games.iter().filter(|g| g.app_id == app);
                match (copies.next(), copies.next()) {
                    (None, _) if !incomplete.is_empty() => Some(t!("Cloud settings unavailable")),
                    (None, _) => Some(t!("Not installed")),
                    (Some(_), Some(_)) => Some(t!("Multiple installations")),
                    (Some(g), None) if g.state == model::InstallState::Installed
                        && !g.install_dir.as_os_str().is_empty() && !incomplete.contains(&g.library) => None,
                    _ => Some(t!("Cloud settings unavailable")),
                }
            }
        };
        PendingSaveRow { app, label, note }
    }).collect()
}

#[test]
fn legacy_queue_events_cannot_publish_personal_rows() {
    use client::{Event, Link, State};
    let mut s = State::default();
    s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
    s.apply(&Event::Link(Link::Online));
    s.apply(&Event::CloudPending(vec![9, 8]));
    s.apply(&Event::CloudPendingOwned { owner: 1, apps: vec![9] });
    assert!(pending_save_rows_for(&s, &[], &[]).is_empty());
    s.apply(&Event::Link(Link::Offline));
    s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
    s.apply(&Event::CloudPendingOwned { owner: 1, apps: vec![9] });
    assert!(current_pending(&s).is_none());
    assert!(pending_save_rows_for(&s, &[], &[]).is_empty());
}

#[test]
fn pending_saves_survive_a_missing_catalog_without_exposing_other_logins() {
    use client::{Event, Link, State};
    use client::cloud::{CloudPendingPublication, CloudPendingPublicationState as P};

    let mut s = State::default();
    let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
    let event = |key, state| Event::CloudPendingPaired(CloudPendingPublication { key, state });
    let ready = |app| P::Ready {
        pending: [app].into_iter().collect(),
        owned: [app].into_iter().collect(),
    };
    let rows = |s: &State| pending_save_rows_for(s, &[], &[]);
    let mut catalog_app = model::OwnedApp { app_id: 9, name: "Sample".into(), ..Default::default() };
    let game = model::InstalledGame {
        app_id: 9, name: "local-only".into(), install_dir: "private-dir".into(), library: "private-lib".into(),
        size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None, playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let copies = std::slice::from_ref(&game);

    s.apply(&login(1));
    s.apply(&Event::Link(Link::Online));
    s.apply(&Event::LaunchEpoch { owner: 1, epoch: 9 });
    let first = CloudPendingKey { owner: 1, login_epoch: 9, connection: 1, read: 1 };
    let other = CloudPendingKey { owner: 2, ..first };

    // Neither a stale/different account nor an unmatched completion is authority.
    s.apply(&event(other, P::Loading));
    s.apply(&event(other, ready(5)));
    s.apply(&event(first, ready(9)));
    assert!(rows(&s).is_empty());
    s.apply(&event(first, P::Loading));
    s.apply(&event(other, ready(5)));
    assert!(rows(&s).is_empty());
    s.apply(&event(first, ready(9)));
    assert!(s.apps.is_none());
    let missing = rows(&s);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].app, 9);
    assert_eq!(missing[0].label, t!("App {id}", id = 9));
    assert_eq!(missing[0].note, Some(t!("Not in the current library")));
    assert!(owns_pending_save(&s, first, 9));
    assert!(!owns_pending_save(&s, first, 5));
    assert!(!owns_pending_save(&s, other, 9));
    let without_catalog = pending_save_rows_for(&s, copies, &[]);
    assert_eq!(without_catalog[0].label, missing[0].label);
    assert_eq!(without_catalog[0].note, missing[0].note);

    s.apps = Some([(9, catalog_app.clone())].into());
    assert_eq!(pending_save_rows_for(&s, copies, &[])[0].note, Some(t!("Cloud settings unavailable")));
    catalog_app.cloud = Some(Default::default());
    s.apps = Some([(9, catalog_app)].into());
    let installed = pending_save_rows_for(&s, copies, &[]);
    assert!(installed[0].note.is_none() && installed[0].label.contains("Sample"));
    assert!(!installed[0].label.contains("local-only") && !installed[0].label.contains("private-"));
    assert_eq!(pending_save_rows_for(&s, &[], &[])[0].note, Some(t!("Not installed")));
    assert_eq!(pending_save_rows_for(&s, &[game.clone(), game.clone()], &[])[0].note, Some(t!("Multiple installations")));
    assert_eq!(pending_save_rows_for(&s, copies, &[game.library.clone()])[0].note, Some(t!("Cloud settings unavailable")));

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let mut local = local::LocalState::default();
        local.games.push(game.clone());
        local.installations.push(game.clone());
        assert!(pending_save_rows(&s, &local)[0].note.is_none());
        let mut sd = game.clone();
        sd.library = "/run/media/fixture".into();
        sd.install_dir = "/run/media/fixture/steamapps/common/Demo".into();
        local.installations.push(sd);
        assert_eq!(pending_save_rows(&s, &local)[0].note, Some(t!("Multiple installations")));
        local.installations.pop();
        local.incomplete_scans.push(game.library.clone());
        assert_eq!(pending_save_rows(&s, &local)[0].note, Some(t!("Cloud settings unavailable")));
        local.installations.clear();
        assert_eq!(pending_save_rows(&s, &local)[0].note, Some(t!("Cloud settings unavailable")));
    }

    // A newer in-flight read, or a disconnected/replaced login, immediately
    // hides old rows and their action scope. Old completions cannot restore them.
    let next = CloudPendingKey { read: 2, ..first };
    s.apply(&event(next, P::Loading));
    s.apply(&event(first, ready(9)));
    assert!(rows(&s).is_empty());
    assert!(!owns_pending_save(&s, first, 9));
    s.apply(&event(next, ready(9)));
    assert!(owns_pending_save(&s, next, 9));
    s.apply(&Event::Link(Link::Offline));
    assert!(rows(&s).is_empty());
    s.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
    assert!(rows(&s).is_empty());
    s.apply(&Event::Link(Link::Online));
    s.apply(&event(next, P::Loading));
    s.apply(&event(next, ready(9)));
    assert!(rows(&s).is_empty());

    // A same-account re-login also establishes a new epoch, not a replay.
    s.apply(&login(1));
    s.apply(&Event::LaunchEpoch { owner: 1, epoch: 10 });
    s.apply(&event(next, P::Loading));
    s.apply(&event(next, ready(9)));
    assert!(rows(&s).is_empty());
    let reconnected = CloudPendingKey { login_epoch: 10, connection: 2, read: 3, ..first };
    s.apply(&event(reconnected, P::Loading));
    s.apply(&event(reconnected, ready(9)));
    let fresh = rows(&s);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].app, 9);
    assert!(owns_pending_save(&s, reconnected, 9));
    assert!(!owns_pending_save(&s, next, 9));

    s.apply(&login(2));
    assert!(s.apps.is_none());
    s.apply(&Event::LaunchEpoch { owner: 2, epoch: 11 });
    s.apply(&event(reconnected, P::Loading));
    s.apply(&event(reconnected, ready(9)));
    assert!(rows(&s).is_empty());
    assert!(!owns_pending_save(&s, reconnected, 9));
    let own = CloudPendingKey { owner: 2, login_epoch: 11, connection: 3, read: 4 };
    s.apply(&event(own, P::Loading));
    s.apply(&event(own, ready(5)));
    let other_login = rows(&s);
    assert_eq!(other_login.len(), 1);
    assert_eq!(other_login[0].app, 5);
    assert_eq!(other_login[0].label, t!("App {id}", id = 5));
    assert!(!owns_pending_save(&s, own, 9));

    // Even a new owner's valid receipt for the same app gets only a generic
    // ID until that owner's catalog arrives, never the former owner's name.
    let shared_app = CloudPendingKey { read: 5, ..own };
    s.apply(&event(shared_app, P::Loading));
    s.apply(&event(shared_app, ready(9)));
    let shared_rows = pending_save_rows_for(&s, copies, &[]);
    assert_eq!(shared_rows.len(), 1);
    assert_eq!(shared_rows[0].label, t!("App {id}", id = 9));
    assert!(!shared_rows[0].label.contains("Sample"));
    let unpaired = CloudPendingKey { read: 6, ..own };
    s.apply(&event(unpaired, P::Loading));
    s.apply(&event(unpaired, P::Ready {
        pending: [9, 5].into_iter().collect(), owned: [9].into_iter().collect(),
    }));
    assert!(rows(&s).is_empty());
    let invalid_id = CloudPendingKey { read: 7, ..own };
    s.apply(&event(invalid_id, P::Loading));
    s.apply(&event(invalid_id, ready(0)));
    assert!(rows(&s).is_empty());
}

/// Fixed, already reported launch failures. This is feedback, never launch,
/// sign-in, or ownership authority. A missing app/cache entry proves neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfflinePlayRecovery {
    ConnectionUnavailable,
    RememberedSteamSignInRequired,
}

impl OfflinePlayRecovery {
    pub(crate) fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            // The worker's Prepare path can lose the current workshop source
            // before launching. It never uses this value for a license denial.
            "Offline" => Some(Self::ConnectionUnavailable),
            // Exact run_through_steam preflight: no remembered account, NOT
            // proof the game itself needs activation or lacks a license.
            "This game runs through the official Steam client. Steam can only start offline for an account it remembers: sign in to Steam once with \"Remember me\" while online." =>
                Some(Self::RememberedSteamSignInRequired),
            _ => None,
        }
    }

    pub(crate) fn matches_phase(self, phase: client::LaunchPhase) -> bool {
        matches!((self, phase),
            (Self::ConnectionUnavailable, client::LaunchPhase::Prepare)
            | (Self::RememberedSteamSignInRequired, client::LaunchPhase::Spawn))
    }

    pub(crate) fn advice(self) -> &'static str {
        match self {
            Self::ConnectionUnavailable =>
                t!("The game could not start offline. Reconnect to Steam before trying again."),
            Self::RememberedSteamSignInRequired =>
                t!("Steam needs a remembered sign-in to start offline. Sign in to Steam online with \"Remember me\" first."),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockedPlayAccess {
    Reconnect,
    NoPersonalLicenseInCatalog,
    Unconfirmed,
}

fn blocked_play_access(state: &client::State, app: model::AppId) -> BlockedPlayAccess {
    use BlockedPlayAccess::*;
    if app == 0 || state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
        || state.account.is_empty() || state.account == "demo"
    {
        return Unconfirmed;
    }
    if !state.online() {
        return Reconnect;
    }
    let Some(publication) = state.current_catalog_license.as_ref().filter(|p|
        p.owner == state.steam_id && p.epoch != 0 && p.epoch == state.launch_epoch
            && p.epoch == state.catalog_license_epoch && p.turn != 0
            && p.turn != state.catalog_license_retired_turn)
    else {
        return Unconfirmed;
    };
    match publication.apps.as_deref() {
        // This is the actor's accepted personal inventory, not proof of the
        // wider Steam/family entitlement or of future availability.
        Some(apps) if !apps.contains(&app) => NoPersonalLicenseInCatalog,
        _ => Unconfirmed,
    }
}

/// Compact status for the already blocked primary button.
pub(crate) fn blocked_play_access_label(state: &client::State, app: model::AppId) -> &'static str {
    match blocked_play_access(state, app) {
        BlockedPlayAccess::Reconnect => t!("Reconnect to Steam"),
        BlockedPlayAccess::NoPersonalLicenseInCatalog => t!("No personal license"),
        BlockedPlayAccess::Unconfirmed => t!("Access unconfirmed"),
    }
}

/// Display-only reason after the existing game action has already been
/// blocked. Never use it to admit, initiate, or retry an operation.
pub(crate) fn blocked_play_access_advice(state: &client::State, app: model::AppId) -> &'static str {
    match blocked_play_access(state, app) {
        BlockedPlayAccess::Reconnect => t!("Reconnect to Steam to verify game access."),
        BlockedPlayAccess::NoPersonalLicenseInCatalog => t!("No personal license was found in the current Steam catalog."),
        BlockedPlayAccess::Unconfirmed => t!("Game access could not be verified."),
    }
}

#[test]
fn blocked_game_access_distinguishes_reconnect_loading_and_current_personal_inventory() {
    use BlockedPlayAccess::*;
    use client::{CurrentCatalogLicense, Event, Link};
    use std::sync::Arc;
    let mut s = client::State::default();
    let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
    let epoch = |epoch| Event::LaunchEpoch { owner: 7, epoch };
    let report = |owner, epoch, turn, apps| Event::CurrentCatalogLicense(
        CurrentCatalogLicense { owner, epoch, turn, apps });
    s.apply(&Event::Link(Link::Online));
    s.apply(&login);
    s.apply(&epoch(1));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
    s.apply(&report(7, 1, 1, None));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
    let owned = Some(Arc::new([7, 99].into_iter().collect()));
    s.apply(&report(8, 1, 1, owned.clone()));
    s.apply(&report(7, 99, 1, owned.clone()));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
    s.apply(&report(7, 1, 1, owned.clone()));
    assert_eq!(blocked_play_access(&s, 42), NoPersonalLicenseInCatalog);
    assert_eq!(blocked_play_access(&s, 7), Unconfirmed);
    assert_eq!(blocked_play_access(&s, 0), Unconfirmed);
    s.apply(&report(7, 1, 2, None)); // refresh revokes negatives from turn 1
    s.apply(&report(7, 1, 1, owned.clone()));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
    s.apply(&report(7, 1, 2, owned.clone()));
    assert_eq!(blocked_play_access(&s, 42), NoPersonalLicenseInCatalog);
    s.apply(&report(7, 1, 2, None)); // producer retired the accepted turn
    s.apply(&report(7, 1, 2, owned.clone()));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
    s.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
    assert_eq!(blocked_play_access(&s, 42), Reconnect);
    s.apply(&Event::Link(Link::Offline));
    assert_eq!(blocked_play_access(&s, 42), Reconnect);
    s.apply(&epoch(2));
    s.apply(&Event::Link(Link::Online));
    s.apply(&report(7, 1, 3, owned));
    assert_eq!(blocked_play_access(&s, 42), Unconfirmed);
}

/// A saved login couldn't reach Steam.
#[derive(Clone, Debug)]
pub struct ConnectionError {
    pub account: String,
    pub message: String,
    pub offline_ready: bool,
}

/// A choice consumes exactly the dialog on which it was made. An
/// unavailable offline action never degrades to a network retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionChoice {
    Retry,
    Offline,
    Back,
}

// egui may produce both a focused-key and a pointer activation in one
// paint. Cancel owns that frame; distinct positive intents are ambiguous.
#[derive(Default)]
pub(crate) struct ConnectionActions(u8);

impl ConnectionActions {
    pub(crate) fn record(&mut self, choice: ConnectionChoice) {
        self.0 |= match choice {
            ConnectionChoice::Retry => 1,
            ConnectionChoice::Offline => 2,
            ConnectionChoice::Back => 4,
        };
    }

    pub(crate) fn choice(&self) -> Option<ConnectionChoice> {
        match self.0 {
            v if v & 4 != 0 => Some(ConnectionChoice::Back),
            1 => Some(ConnectionChoice::Retry),
            2 => Some(ConnectionChoice::Offline),
            _ => None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool { self.0 == 0 }
}

fn current_recovery_card(login: &LoginForm, shown: &ConnectionError, visit: u64) -> bool {
    login.owns_connection_visit(visit) && !login.cancelling && login.signing_in.is_none()
        && login.connection_error.as_ref().is_some_and(|current| {
            current.account.eq_ignore_ascii_case(&shown.account)
                && current.offline_ready == shown.offline_ready && current.message == shown.message
        })
}

fn resolve_connection(
    login: &mut LoginForm,
    shown: &ConnectionError,
    visit: u64,
    choice: ConnectionChoice,
    owner: Option<u64>,
    cache_ready: impl FnOnce(u64, &str) -> bool,
    admit: impl FnOnce(Command) -> bool,
) -> bool {
    if !current_recovery_card(login, shown, visit)
        || (choice == ConnectionChoice::Offline && !shown.offline_ready)
    {
        return false;
    }
    if choice == ConnectionChoice::Back {
        login.back_from_recovery();
        return true;
    }
    let Some(owner) = owner.filter(|id| *id != 0) else {
        login.recovery_notice = Some(RecoveryNotice::AccountChanged);
        return false;
    };
    let Some(account) = login.connection_error.as_ref().map(|current| current.account.clone()) else {
        return false;
    };
    let intent = if choice == ConnectionChoice::Offline {
        if !cache_ready(owner, &account) {
            if let Some(card) = login.connection_error.as_mut() {
                card.offline_ready = false;
            }
            login.recovery_notice = Some(RecoveryNotice::CacheUnavailable);
            return false;
        }
        RecoveryIntent::Offline
    } else {
        RecoveryIntent::Retry
    };
    let accepted = login.enqueue_recovery(account, owner, intent, admit);
    if accepted && choice == ConnectionChoice::Retry {
        login.set_splash_offline_ready(shown.offline_ready);
    }
    accepted
}

// The saved list can refresh while a recovery dialog is on screen.
// Resolve the same unique account for presentation and command admission.
fn matching_saved<'a>(saved: &'a [client::SavedAccount], expected: Option<u64>, account: &str)
    -> Option<&'a client::SavedAccount>
{
    let mut matches = saved.iter().filter(|a| {
        a.steam_id != 0 && a.account_name.eq_ignore_ascii_case(account)
    });
    let first = matches.next()?;
    (matches.next().is_none() && expected.is_none_or(|id| id == first.steam_id)).then_some(first)
}

pub(crate) fn recovery_account<'a>(app: &'a SteamApp, account: &str) -> Option<&'a client::SavedAccount> {
    if app.demo || app.state.phase == client::state::Phase::LoggedIn {
        return None;
    }
    matching_saved(&app.saved, app.login.saved_focus, account)
}

fn recovery_owner(app: &SteamApp, account: &str) -> Option<u64> {
    recovery_account(app, account).map(|a| a.steam_id)
}

fn offline_cache_ready(owner: u64, account: &str) -> bool {
    client::offline::inspect_account_for(owner, account).is_ok()
}

pub(crate) fn set_auto_offline_for_card(app: &mut SteamApp, shown: &ConnectionError, visit: u64, value: bool) {
    if shown.offline_ready && current_recovery_card(&app.login, shown, visit)
        && recovery_owner(app, &shown.account).is_some()
    {
        app.prefs.auto_offline = value;
    }
}

pub(crate) fn choose_connection(app: &mut SteamApp, shown: &ConnectionError, visit: u64, choice: ConnectionChoice) -> bool {
    if app.demo || app.state.phase == client::state::Phase::LoggedIn { return false; }
    let owner = recovery_owner(app, &shown.account);
    let client = &app.client;
    let accepted = resolve_connection(&mut app.login, shown, visit, choice, owner, offline_cache_ready,
        |cmd| client.try_login_recovery(cmd));
    if accepted {
        app.state.last_error = None;
    }
    accepted
}

pub(crate) fn dismiss_connection(app: &mut SteamApp) {
    if let (Some(err), Some(visit)) = (app.login.connection_error.clone(), app.login.connection_visit()) {
        choose_connection(app, &err, visit, default_connection_choice());
    }
}

pub(crate) fn choose_splash_offline(app: &mut SteamApp) -> bool {
    if !app.login.can_start_offline_now() { return false }
    let Some(account) = app.login.signing_in.clone() else { return false };
    let Some(owner) = recovery_owner(app, &account) else {
        app.login.splash_offline_ready = false;
        app.login.recovery_notice = Some(RecoveryNotice::AccountChanged);
        return false;
    };
    if !offline_cache_ready(owner, &account) {
        app.login.splash_offline_ready = false;
        app.login.recovery_notice = Some(RecoveryNotice::CacheUnavailable);
        return false;
    }
    let client = &app.client;
    if app.login.start_offline_now(|cmd| client.try_login_recovery(cmd)) {
        app.state.last_error = None;
        return true;
    }
    // A closed engine will not resolve the old splash either. Return to the
    // same saved account's recovery card instead of leaving a fake spinner.
    app.login.finish_failed_recovery(ConnectionError {
        account,
        message: String::new(),
        offline_ready: true,
    });
    app.login.recovery_notice = Some(RecoveryNotice::QueueRejected);
    if app.state.phase == client::state::Phase::Connecting {
        app.state.phase = client::state::Phase::LoggedOut;
    }
    false
}

#[cfg(test)]
#[test]
fn w51_recovery_display_and_actions_require_the_same_unique_saved_account() {
    let row = |steam_id, name: &str| client::SavedAccount {
        steam_id, account_name: name.into(), persona_name: format!("fixture-{steam_id}"),
        avatar_hash: None, refresh_token: String::new(), guard_data: None,
    };
    let saved = [row(7, "fixture"), row(8, "other")];
    assert_eq!(matching_saved(&saved, Some(7), "FIXTURE").unwrap().persona_name, "fixture-7");
    assert!(matching_saved(&saved, Some(8), "fixture").is_none());
    assert!(matching_saved(&saved[1..], Some(7), "fixture").is_none());
    assert!(matching_saved(&[row(0, "fixture")], None, "fixture").is_none());
    let duplicate = [row(7, "fixture"), row(8, "FIXTURE")];
    for expected in [None, Some(7), Some(8)] {
        assert!(matching_saved(&duplicate, expected, "fixture").is_none());
    }
}

#[cfg(test)]
#[test]
fn w32_login_recovery_card_waits_for_queue_preserves_rejection_and_retires_visits() {
    let card = ConnectionError { account: "fixture".into(), message: "network".into(), offline_ready: true };
    for choice in [ConnectionChoice::Retry, ConnectionChoice::Offline] {
        let mut login = LoginForm::default();
        login.saved_focus = Some(7);
        login.account = "local draft".into();
        login.finish_failed_recovery(card.clone());
        let first = login.connection_visit().unwrap();
        let mut calls = 0;
        assert!(!resolve_connection(&mut login, &card, first, choice, Some(7), |owner, account| {
            owner == 7 && account == "fixture"
        }, |cmd| {
            calls += 1;
            assert!(match (choice, cmd) {
                (ConnectionChoice::Retry, Command::LoginSaved { account })
                | (ConnectionChoice::Offline, Command::StartOffline { account }) => account == "fixture",
                _ => false,
            });
            false
        }));
        assert_eq!(calls, 1);
        assert_eq!(login.connection_visit(), Some(first));
        assert_eq!(login.saved_focus, Some(7));
        assert_eq!(login.account, "local draft");
        assert!(login.signing_in.is_none() && !login.loading_offline);
        assert_eq!(login.recovery_notice, Some(RecoveryNotice::QueueRejected));
        login.finish_failed_recovery(card.clone());
        let fresh = login.connection_visit().unwrap();
        assert_ne!(fresh, first);
        assert!(!resolve_connection(&mut login, &card, first, choice, Some(7), |_, _| true,
            |_| panic!("stale visit must not send")));
        assert!(resolve_connection(&mut login, &card, fresh, choice, Some(7), |_, _| true, |_| true));
        assert!(login.connection_error.is_none());
        assert!(login.awaiting_saved("FIXTURE"));
        assert_eq!(login.loading_offline, choice == ConnectionChoice::Offline);
        assert!(!resolve_connection(&mut login, &card, fresh, choice, Some(7), |_, _| true,
            |_| panic!("duplicate must not send")));
    }
}

#[cfg(test)]
#[test]
fn w32_login_recovery_invalid_cache_and_back_never_send() {
    let mut login = LoginForm::default();
    let card = ConnectionError { account: "fixture".into(), message: "network".into(), offline_ready: true };
    login.finish_failed_recovery(card.clone());
    let visit = login.connection_visit().unwrap();
    assert!(!resolve_connection(&mut login, &card, visit, ConnectionChoice::Retry, None, |_, _| true,
        |_| panic!("a replaced account must not send")));
    assert!(!resolve_connection(&mut login, &card, visit, ConnectionChoice::Offline, Some(7), |_, _| false,
        |_| panic!("invalid cache must not send or fall back online")));
    assert_eq!(login.recovery_notice, Some(RecoveryNotice::CacheUnavailable));
    let current = login.connection_error.clone().unwrap();
    assert!(!current.offline_ready);
    assert!(resolve_connection(&mut login, &current, visit, ConnectionChoice::Back, None, |_, _| false,
        |_| panic!("Back is local")));
    assert!(login.connection_error.is_none() && login.signing_in.is_none());
    assert!(!login.admit_event(&Event::LoggedIn { steam_id: 7, account: card.account }));
}

#[cfg(test)]
#[test]
fn w39_recovery_simultaneous_actions_do_not_submit_or_toggle() {
    use ConnectionChoice::*;
    for ordering in [[Retry, Offline], [Offline, Retry]] {
        let mut actions = ConnectionActions::default();
        assert!(actions.is_empty());
        for action in ordering {
            actions.record(action);
        }
        assert_eq!(actions.choice(), None);
        assert!(!actions.is_empty(), "neither conflicting action can fall back to a preference change");
        actions.record(Back);
        assert_eq!(actions.choice(), Some(Back));
    }
    for (one, other) in [(Retry, Offline), (Offline, Retry)] {
        let mut actions = ConnectionActions::default();
        actions.record(one);
        actions.record(one);
        assert_eq!(actions.choice(), Some(one), "duplicate delivery of one choice");
        actions.record(Back);
        actions.record(other);
        assert_eq!(actions.choice(), Some(Back), "Back still owns the batch");
    }
}

#[cfg(test)]
#[test]
fn w39_offline_preference_needs_current_login_not_a_transient_or_anonymous_link() {
    use client::State;
    let mut state = State::default();
    let mut login = LoginForm::default();
    let offline = Event::Link(Link::Offline);
    let online = Event::Link(Link::Online);
    let transient = Event::Link(Link::Reconnecting { attempt: 2, retry_in: 5 });
    let event = |id, name: &str| Event::LoggedIn { steam_id: id, account: name.into() };
    assert_eq!(offline_preference_for_event(&state, &login, &offline), None);
    assert_eq!(offline_preference_for_event(&state, &login, &online), None);

    assert!(matches!(login.begin_saved("fixture".into(), 7, Some("fixture"), true),
        Some(Command::StartOffline { .. })));
    state.apply(&offline);
    assert_eq!(offline_preference_for_event(&state, &login, &event(8, "fixture")), None);
    assert_eq!(offline_preference_for_event(&state, &login, &event(7, "replacement")), None);
    let matching = event(7, "fixture");
    assert_eq!(offline_preference_for_event(&state, &login, &matching), Some(true));

    state.apply(&matching);
    assert_eq!(offline_preference_for_event(&state, &login, &transient), None);
    assert_eq!(offline_preference_for_event(&state, &login, &offline), Some(true));
    assert_eq!(offline_preference_for_event(&state, &login, &online), Some(false));
    // A stale same-number Login event must not be used as an offline choice.
    assert_eq!(offline_preference_for_event(&state, &login, &matching), None);
    login.offline_once = crate::login::OfflineOnce::Starting;
    assert_eq!(offline_preference_for_event(&state, &login, &offline), None);
    assert_eq!(offline_preference_for_event(&state, &login, &online), None);
}

/// Pages that only work with a connection to Steam.
const NEEDS_STEAM: &[&str] = &["store", "community", "community_home", "profile", "inventory", "workshop", "support"];

fn needs_steam(page: &str) -> bool {
    NEEDS_STEAM.contains(&page) || crate::builtin::hub::PAGES.contains(&page)
}

// The settings router has no State argument. Bind its read-only view on the
// UI thread to this engine's actual login; no global "last account" fallback.
thread_local! {
    static CLOUD_VIEW: std::cell::RefCell<Option<client::cloud::CloudRuntimeView>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn cloud_view() -> Option<client::cloud::CloudRuntimeView> {
    CLOUD_VIEW.with(|v| v.borrow().clone())
}

fn bind_cloud_event(app: &SteamApp, event: &Event) {
    let owner = match event {
        Event::LoggedIn { steam_id, account } if !app.demo && account != "demo" && *steam_id != 0 => Some(*steam_id),
        Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginFailed(_) |
        Event::LoginCancelled | Event::Connecting | Event::ConnectionError { .. } => None,
        Event::CloudPendingPaired(_) | Event::Link(_) |
        Event::CloudSyncing { .. } | Event::CloudReport { .. } | Event::CloudExitUploadRetired { .. }
            if !app.demo => session_owner(&app.state),
        _ => return,
    };
    let view = owner.and_then(|id| {
        let fresh = app.client.cloud_runtime_view(id)?;
        // Only a LoggedIn event may attach a different view. A delayed data
        // event from a former login is not an identity establishment.
        let existing = if matches!(event, Event::LoggedIn { .. }) { fresh }
            else { cloud_view().filter(|bound| bound.same_login(&fresh))? };
        app.client.observe_cloud_runtime(&existing, id, &app.state, event);
        Some(existing)
    });
    CLOUD_VIEW.with(|v| v.replace(view));
}

/// Only a unique, fully scanned installed copy and a current owned Cloud
/// game may be used from the account-wide overview. Never fall back to a path.
pub(crate) fn cloud_review_install(state: &client::State, local: &local::LocalState, id: model::AppId)
    -> Option<std::path::PathBuf> {
    if session_owner(state).is_none() || id == 0
        || !state.apps.as_ref()?.get(&id).is_some_and(|a| a.app_id == id && a.cloud.is_some()) { return None }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let games = { if !local.incomplete_scans.is_empty() { return None } &local.installations };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let games = &local.games;
    let mut copies = games.iter().filter(|g| g.app_id == id);
    let game = copies.next()?;
    (copies.next().is_none() && game.state == model::InstallState::Installed && !game.install_dir.as_os_str().is_empty())
        .then(|| game.install_dir.clone())
}

// The actor emits Offline before LoggedIn when starting cached play (and
// Reconnecting, not Offline, during transient network loss). An anonymous
// Offline link alone is not authority to change the next-start preference.
fn offline_preference_for_event(state: &client::State, login: &LoginForm, e: &Event) -> Option<bool> {
    if login.offline_once.protected() { return None; }
    match e {
        Event::Link(Link::Offline) if session_owner(state).is_some() => Some(true),
        Event::Link(Link::Online) if session_owner(state).is_some() => Some(false),
        Event::LoggedIn { steam_id, account } if state.link == Link::Offline
            && session_owner(state).is_none() && login.loading_offline
            && *steam_id != 0 && account != "demo" && login.saved_focus == Some(*steam_id)
            && login.awaiting_saved(account) => Some(true),
        Event::LoggedOut { reason } if session_owner(state).is_some() || reason == "Logged out" => Some(false),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkFeedback {
    Lost,
    Restored,
    OfflineObserved,
}

impl LinkFeedback {
    fn labels(self, lang: i18n::Lang) -> (&'static str, &'static str) {
        let (title, body) = match self {
            Self::Lost => ("Connection to Steam lost", "Reconnecting… Your games keep running."),
            Self::Restored => ("Back online", "Connected to Steam again."),
            // GoOffline has no per-operation actor receipt. Describe the
            // actual Steam state, not who switched it or Wi-Fi connectivity.
            Self::OfflineObserved => ("Offline mode", "Steam is offline"),
        };
        (i18n::tr_for_language(lang, title), i18n::tr_for_language(lang, body))
    }
}

fn link_kind_changed(before: Link, next: Link) -> bool {
    std::mem::discriminant(&before) != std::mem::discriminant(&next)
}

fn link_feedback(before: Link, next: Link, authenticated: bool) -> Option<LinkFeedback> {
    if !authenticated {
        return None;
    }
    match (before, next) {
        (Link::Online, Link::Reconnecting { .. }) => Some(LinkFeedback::Lost),
        (Link::Offline | Link::Reconnecting { .. }, Link::Online) => Some(LinkFeedback::Restored),
        _ => None,
    }
}

fn retire_link_feedback(toasts: &mut Vec<crate::app::Toast>) {
    retire_link_feedback_for(toasts, &[LinkFeedback::Lost, LinkFeedback::Restored, LinkFeedback::OfflineObserved]);
}

fn retire_link_feedback_for(toasts: &mut Vec<crate::app::Toast>, notices: &[LinkFeedback]) {
    // Only these exact feedback messages are produced by the link observer.
    // Match their full translated pairs, including a language changed while a toast
    // is still visible. Leave other feedback and Steam/chat previews alone.
    let current = i18n::language();
    toasts.retain(|toast| {
        !toast.is_feedback() || !notices.iter().any(|notice| {
            let matches = |lang| {
                let (title, body) = notice.labels(lang);
                toast.title == title && toast.body == body
            };
            matches(current) || i18n::Lang::ALL.into_iter().any(matches)
        })
    });
}

/// Presentation only: a link receipt cannot authenticate a user or authorize a
/// cached account. In particular the initial `Link::Online` is not a receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignInNotice {
    Expired,
    SignInAgain,
    OfflineUnavailable,
    Interrupted,
    Restored,
    Failed,
}

impl SignInNotice {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Expired => "The login session expired, try again",
            Self::SignInAgain => "Sign in again to go online.",
            Self::OfflineUnavailable => "Offline sign-in is no longer available.",
            Self::Interrupted => "Aurora can't reach the Steam servers right now.",
            Self::Restored => "Back online",
            Self::Failed => "Could not start sign-in. Try again.",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        i18n::tr_for_language(i18n::language(), self.key())
    }
}

fn terminal_sign_in_notice(message: &str) -> SignInNotice {
    use crate::login::QrFailure;
    let reason = message.split_once(" (").map_or(message, |(reason, _)| reason);
    if client::offline::OfflineUnavailable::is_startup_reason(message) {
        SignInNotice::OfflineUnavailable
    } else if reason == SignInNotice::Expired.key() {
        SignInNotice::Expired
    } else if reason == "Steam could not confirm the selected account. Sign in again."
        || message.strip_prefix("No saved login for ").is_some_and(|account| !account.trim().is_empty())
        || message.strip_prefix("The saved sign-in for ").is_some_and(|account|
            account.ends_with(" isn't available. Sign in with your password."))
    {
        SignInNotice::SignInAgain
    } else if crate::login::qr_failure(Some(message), true) == QrFailure::Connection {
        SignInNotice::Interrupted
    } else {
        SignInNotice::Failed
    }
}

fn sign_in_notice_after(state: &client::State, login: &LoginForm, event: &Event) -> Option<SignInNotice> {
    use SignInNotice::*;
    let signed_in = state.phase == client::state::Phase::LoggedIn;
    let previous = login.sign_in_notice;
    let selected = login.signing_in.is_some() || login.loading_offline || login.offline_picker();
    match event {
        Event::LoggedIn { .. } | Event::LoginCancelled => None,
        Event::LoggedOut { .. } if login.cancelling => None,
        Event::LoggedOut { reason } if reason == "Logged out" || reason.trim().is_empty() => None,
        Event::LoggedOut { reason } => Some(terminal_sign_in_notice(reason)),
        Event::Connecting if selected || login.submitted => None,
        Event::ConnectionError { .. } if !signed_in && !login.cancelling => Some(Interrupted),
        Event::LoginFailed(message) if !signed_in && !login.cancelling && selected =>
            Some(terminal_sign_in_notice(message)),
        // Only the admitted authenticated session can retire stale sign-in
        // guidance. A raw Link while signed out cannot admit a login action.
        Event::Link(Link::Online) if signed_in && !login.cancelling => None,
        Event::Link(link) if !signed_in && !login.cancelling => match (previous, link) {
            (Some(Interrupted), Link::Online) => Some(Restored),
            (Some(Restored), Link::Reconnecting { .. } | Link::Offline) => Some(Interrupted),
            _ => previous,
        },
        _ => previous,
    }
}

#[cfg(test)]
#[test]
fn w52_picker_session_notice_distinguishes_expiry_network_and_offline() {
    use SignInNotice::*;
    use client::state::Phase;
    use crate::login::OfflineOnce;
    let mut form = LoginForm::default();
    form.offline_once = OfflineOnce::Picker;
    form.saved_focus = Some(42);
    let unauthenticated = client::State::default();

    // The reset snapshot says Online, but does not confirm a connection.
    assert_eq!(SteamSurfaceStatus::from_state(&unauthenticated, &form, false), SteamSurfaceStatus::NotConnected);
    assert_eq!(sign_in_notice_after(&unauthenticated, &form, &Event::Link(Link::Online)), None);
    let network = Event::ConnectionError {
        account: "private-account-fixture".into(), message: "io: private diagnostic fixture".into(), offline_ready: true,
    };
    form.sign_in_notice = sign_in_notice_after(&unauthenticated, &form, &network);
    assert_eq!(form.sign_in_notice, Some(Interrupted));
    form.sign_in_notice = sign_in_notice_after(&unauthenticated, &form, &Event::Link(Link::Online));
    assert_eq!(form.sign_in_notice, Some(Restored));
    assert_eq!(connection_recovery_label(&form, true), Restored.label());
    assert_eq!(form.saved_focus, Some(42));
    assert!(form.offline_picker());

    let expired = Event::LoginFailed("The login session expired, try again (private diagnostic fixture)".into());
    form.sign_in_notice = sign_in_notice_after(&unauthenticated, &form, &expired);
    assert_eq!(form.sign_in_notice, Some(Expired));
    assert!(!Expired.label().contains("private diagnostic fixture"));
    assert_eq!(sign_in_notice_after(&unauthenticated, &form, &Event::Link(Link::Online)), Some(Expired));
    assert_eq!(connection_recovery_label(&form, false), RecoveryNotice::AccountChanged.label());
    assert_eq!(form.saved_focus, Some(42));

    let mut signed_in = client::State::default();
    signed_in.phase = Phase::LoggedIn;
    signed_in.steam_id = 42;
    signed_in.account = "local-fixture".into();
    signed_in.link = Link::Offline;
    let clean = LoginForm::default();
    assert_eq!(SteamSurfaceStatus::from_state(&signed_in, &clean, false), SteamSurfaceStatus::OfflineMode);
    assert_eq!(sign_in_notice_after(&signed_in, &clean, &network), None);
    assert_eq!(offline_preference_for_event(&unauthenticated, &clean,
        &Event::LoggedOut { reason: "private diagnostic fixture".into() }), None);
}

#[cfg(test)]
#[test]
fn w52_m26s_offline_denial_expiry_and_recovery_use_admitted_events_only() {
    use SignInNotice::*;
    use crate::login::OfflineOnce;
    use client::state::Phase;
    let mut form = LoginForm::default();
    form.toggle_offline();
    assert!(matches!(form.begin_saved("fixture".into(), 42, None, false),
        Some(Command::StartOffline { .. })));
    let mut state = client::State::default();
    let failed = Event::LoginFailed(client::offline::OfflineUnavailable::NoCachedAccount.reason().into());
    assert!(form.admit_event(&Event::Connecting));
    assert!(form.admit_event(&failed));
    form.sign_in_notice = sign_in_notice_after(&state, &form, &failed);
    assert_eq!(form.sign_in_notice, Some(OfflineUnavailable));
    assert_eq!(offline_preference_for_event(&state, &form, &failed), None);
    form.on_failed(client::offline::OfflineUnavailable::NoCachedAccount.reason(), true);
    assert!(form.offline_picker());
    assert_eq!(form.saved_focus, Some(42));
    assert_eq!(form.recovery_notice, Some(RecoveryNotice::CacheUnavailable));
    assert!(form.password_error.is_none());
    assert!(!form.admit_event(&Event::Link(Link::Online)), "manual picker is not an authenticated session");
    assert_eq!(form.sign_in_notice, Some(OfflineUnavailable));

    // A new explicit online choice, never a bare Link, owns the new attempt.
    form.toggle_offline();
    assert!(matches!(form.begin_saved("fixture".into(), 42, None, false),
        Some(Command::LoginSaved { .. })));
    assert_eq!(form.sign_in_notice, None);
    let expiry = Event::LoginFailed("The login session expired, try again".into());
    assert!(form.admit_event(&expiry));
    assert_eq!(sign_in_notice_after(&state, &form, &expiry), Some(Expired));
    let network = Event::ConnectionError { account: "fixture".into(), message: "io: fixture".into(), offline_ready: false };
    assert_eq!(sign_in_notice_after(&state, &form, &network), Some(Interrupted));
    form.sign_in_notice = Some(SignInAgain);
    assert_eq!(sign_in_notice_after(&state, &form, &Event::Link(Link::Online)), Some(SignInAgain));
    // A genuine later selection and authenticated receipt retire the old
    // notice; a subsequent manual Offline session keeps its own preference.
    form.on_failed("The login session expired, try again", true);
    assert!(matches!(form.begin_saved("fixture".into(), 42, None, false),
        Some(Command::LoginSaved { .. })));
    let logged_in = Event::LoggedIn { steam_id: 42, account: "fixture".into() };
    assert!(form.admit_event(&logged_in));
    assert_eq!(sign_in_notice_after(&state, &form, &logged_in), None);
    state.apply(&logged_in);
    assert_eq!(state.phase, Phase::LoggedIn);
    state.apply(&Event::Link(Link::Offline));
    form.offline_once = OfflineOnce::Active;
    assert_eq!(offline_preference_for_event(&state, &form, &Event::Link(Link::Online)), None);
    assert_eq!(sign_in_notice_after(&state, &form, &Event::Link(Link::Online)), None);
    // The reducer is presentation only: it did not mutate state or issue GoOnline.
    assert_eq!(state.link, Link::Offline);
}

#[cfg(test)]
#[test]
fn w52_picker_session_notice_only_uses_fixed_terminal_copy() {
    use SignInNotice::*;
    let cases = [
        ("The login session expired, try again (private fixture)", Expired),
        ("The saved sign-in for private-account-fixture isn't available. Sign in with your password.", SignInAgain),
        ("websocket: private fixture", Interrupted),
        ("No offline data for this account", OfflineUnavailable),
        ("This account hasn't signed in online on this PC yet, so it can't start in offline mode.", OfflineUnavailable),
        ("No saved login for private-account-fixture", SignInAgain),
        ("No offline data for this account (private fixture)", Failed),
        ("The login session expired, try again later private fixture", Failed),
        ("private fixture", Failed),
    ];
    for (message, expected) in cases {
        let notice = terminal_sign_in_notice(message);
        assert_eq!(notice, expected);
        assert!(!notice.key().contains("private"));
    }
}

fn settle_saved_connection_error(
    app: &mut SteamApp,
    card: &ConnectionError,
    one_time: bool,
    cache_ready: impl FnOnce(u64, &str) -> bool,
) {
    let account = &card.account;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !one_time && !app.login.manual_connection_retry
        && app.defer_resume_connection_error(account, &card.message, card.offline_ready)
    {
        app.login.retire_recovery_card();
        return;
    }
    if one_time {
        let owner = recovery_owner(app, account);
        if let Some(owner) = owner.filter(|id| cache_ready(*id, account)) {
            let client = &app.client;
            app.login.enqueue_recovery(account.clone(), owner, RecoveryIntent::OneTimeOffline,
                |cmd| client.try_login_recovery(cmd));
        } else {
            app.login.recovery_notice = Some(if owner.is_none() { RecoveryNotice::AccountChanged }
                else { RecoveryNotice::CacheUnavailable });
            if let Some(card) = app.login.connection_error.as_mut() { card.offline_ready = false; }
        }
    } else if card.offline_ready && app.prefs.auto_offline
        && !(client::STANDALONE_ARM && app.login.manual_connection_retry)
        && let Some(visit) = app.login.connection_visit()
    {
        choose_connection(app, card, visit, ConnectionChoice::Offline);
    }
    // Queue admission is not an offline session or a usable library. Only the
    // actor's real link/login events establish either state.
}

pub(crate) fn finish_startup_connection_error(app: &mut SteamApp, owner: u64, ready: bool) {
    let Some(card) = app.login.connection_error.as_mut() else { return; };
    card.offline_ready = ready;
    let card = card.clone();
    // This exact current visit just received a full cache validation for this
    // owner/account. Do not repeat that I/O on ROOT to enqueue the one-time
    // fallback. The actor rechecks the actual cache when entering offline.
    settle_saved_connection_error(app, &card, ready, |candidate, _| candidate == owner);
}

/// Called for every admitted engine event, before the state snapshot changes.
/// A startup attempt id is provided only for an admitted scoped actor error.
pub fn on_event(app: &mut SteamApp, e: &Event, now: f64, startup_attempt: Option<u64>) {
    use crate::bigpicture::quick_access::{observe_offline_choice, retire_offline_choice};
    if !app.demo {
        let next = sign_in_notice_after(&app.state, &app.login, e);
        app.login.sign_in_notice = next;
    }
    if !app.demo && let Some(offline) = offline_preference_for_event(&app.state, &app.login, e) {
        app.prefs.wants_offline = offline;
    }
    // This hook runs on admitted events, before state.apply. Never carry a
    // verification grant through a logout, direct replacement or same-ID relogin.
    if matches!(e, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
        | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
    {
        crate::bigpicture::pin_modal::retire_session(&mut app.bigpicture);
        retire_offline_choice();
        retire_link_feedback(&mut app.toasts);
    }
    if matches!(e, Event::LaunchEpoch { owner, epoch }
        if session_owner(&app.state) == Some(*owner) && *epoch > app.state.launch_epoch)
    {
        retire_offline_choice();
        // An accepted transport change invalidates this local observation,
        // without changing the established Lost/Restored retirement policy.
        retire_link_feedback_for(&mut app.toasts, &[LinkFeedback::OfflineObserved]);
    }
    bind_cloud_event(app, e);
    match e {
        Event::CloudChoiceReceipt { status, .. }
            if !app.demo && crate::bigpicture::cloud_conflict::choice_terminal_notice(status).is_some() =>
        {
            // Terminal-only; the ordinary FIFO apply is idempotent for the
            // same exact ticket. Consume once without depending on a modal.
            app.state.apply(e);
            for (_, receipt) in app.state.take_cloud_choice_terminal_receipts() {
                if let Some(notice) = crate::bigpicture::cloud_conflict::choice_terminal_notice(&receipt) {
                    app.toast(now, t!("Steam Cloud"), notice);
                }
            }
        }
        Event::LaunchScoped { scope, outcome } => crate::launch_popup::observe_scoped_outcome(app, *scope, outcome, now),
        Event::ConnectionError { account, message, offline_ready } => {
            // Keep the normal PIN/cloud retirement above, but never open or
            // act on a login recovery card over an authenticated session.
            if app.state.phase == client::state::Phase::LoggedIn { return; }
            let one_time = app.login.can_boot_offline(client::STANDALONE_ARM,
                account, app.prefs.auto_login.as_deref(), *offline_ready);
            let wait = !one_time && client::STANDALONE_ARM && *offline_ready
                && startup_attempt.is_some_and(|attempt| app.startup_offline_waits_for_error(account, attempt));
            let card = ConnectionError {
                account: account.clone(), message: message.clone(), offline_ready: *offline_ready && !wait,
            };
            app.login.finish_failed_recovery(card.clone());
            if wait && let Some(visit) = app.login.connection_visit() {
                app.bind_startup_offline_error(visit);
                return;
            }
            settle_saved_connection_error(app, &card, one_time, offline_cache_ready);
        }
        Event::LoggedIn { .. } => app.login.retire_recovery_card(),
        Event::Link(link) => {
            let before = app.state.link;
            let authenticated = !app.demo && !app.login.cancelling
                && app.login.signing_in.is_none() && !app.login.loading_offline
                && session_owner(&app.state).is_some();
            if link_kind_changed(before, *link) {
                retire_link_feedback(&mut app.toasts);
            }
            let offline_observed = observe_offline_choice(
                &app.state, app.qam_identity_epochs().0, *link, authenticated && !app.exiting,
            );
            let feedback = if offline_observed {
                Some(LinkFeedback::OfflineObserved)
            } else {
                link_feedback(before, *link, authenticated)
            };
            let quiet = match link {
                Link::Online => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { app.note_resume_link_online() }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { false }
                }
                Link::Reconnecting { .. } if before == Link::Online => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { app.suppress_resume_reconnecting_toast() }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { false }
                }
                _ => false,
            };
            if !quiet && let Some(feedback) = feedback {
                let (title, body) = feedback.labels(i18n::language());
                app.toast(now, title, body);
            }
        }
        Event::CloudSkipped { app_id } => {
            if !should_toast_cloud_skipped(&app.state, *app_id) { return; }
            app.toast(now, t!("Steam Cloud"), t!("Offline. Cloud check skipped."));
        }
        _ => {}
    }
}

fn should_toast_cloud_skipped(state: &client::State, app_id: model::AppId) -> bool {
    session_owner(state).is_some()
        && !state.online()
        && app_id != 0
        && state.launching == Some(app_id)
}

/// Non-destructive default choice when dismissing the connection-error dialog
/// via Escape or cancel: always returns to the sign-in form without triggering
/// a network login or mutating saved state.
pub(crate) const fn default_connection_choice() -> ConnectionChoice {
    ConnectionChoice::Back
}

fn clamp_finite_space(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

pub(crate) fn badge_tooltip(link: Link) -> Cow<'static, str> {
    match link {
        Link::Online => Cow::Borrowed(""),
        Link::Offline => Cow::Borrowed(t!("Offline mode. Click to go online.")),
        Link::Reconnecting { retry_in: 0, .. } => Cow::Borrowed(t!("Connecting to Steam…")),
        Link::Reconnecting { retry_in, .. } => {
            Cow::Owned(t!("Next try in {n} s. Click to try now.", n = retry_in))
        }
    }
}

/// Only schedule a countdown repaint while visibly reconnecting with an active
/// retry timer; never wake minimized windows or idle offline badges.
pub(crate) fn badge_repaint_delay(link: Link, minimized: bool) -> Option<Duration> {
    if minimized {
        return None;
    }
    match link {
        Link::Reconnecting { retry_in, .. } if retry_in > 0 => Some(Duration::from_millis(500)),
        _ => None,
    }
}

pub(crate) fn friends_offline_notice_text(link: Link) -> Option<&'static str> {
    match link {
        Link::Online => None,
        Link::Offline => Some(t!("Offline: friends' status is unknown and chat is unavailable.")),
        Link::Reconnecting { .. } => Some(t!("Reconnecting… Friends' status may be out of date.")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamSurfaceStatus {
    Online,
    OfflineMode,
    Reconnecting,
    Connecting,
    NotConnected,
}

impl SteamSurfaceStatus {
    fn from_app(app: &SteamApp) -> Self {
        Self::from_state(&app.state, &app.login, app.demo)
    }

    fn from_state(state: &client::State, login: &LoginForm, demo: bool) -> Self {
        use client::state::Phase;
        // A selected cached sign-in is not authenticated yet and does not
        // connect to Steam. A pending switch must not borrow the old link.
        if login.cancelling || login.loading_offline {
            return Self::NotConnected;
        }
        if login.signing_in.is_some() {
            return Self::Connecting;
        }
        // Link::Online is also the initial/reset default. A link alone is
        // not a session, and an offline snapshot without a login is not a
        // current user. Keep the existing isolated demo projection only.
        if session_owner(state).is_some() || (demo && state.phase == Phase::LoggedIn) {
            return match state.link {
                Link::Online => Self::Online,
                Link::Offline => Self::OfflineMode,
                Link::Reconnecting { .. } => Self::Reconnecting,
            };
        }
        if state.phase == Phase::Connecting {
            Self::Connecting
        } else {
            Self::NotConnected
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Online => t!("Connected to Steam"),
            Self::OfflineMode => t!("Steam offline"),
            Self::Reconnecting => t!("Reconnecting to Steam…"),
            Self::Connecting => t!("Connecting to Steam…"),
            Self::NotConnected => t!("Not connected"),
        }
    }

    fn offline_controls(self) -> bool {
        matches!(self, Self::OfflineMode | Self::Reconnecting)
    }

    fn download_notice(self) -> Option<&'static str> {
        // A transport observation does not prove a specific job paused or
        // that a previously user-paused job will resume.
        match self {
            Self::OfflineMode | Self::Reconnecting | Self::Connecting => Some(self.label()),
            Self::Online | Self::NotConnected => None,
        }
    }
}

pub(crate) fn offline_playtime_tooltip(
    offline_total: u64,
    not_sent: u64,
    has_minutes: bool,
) -> Option<String> {
    if offline_total < 60 || !has_minutes || (not_sent != 0 && not_sent < 60) {
        return None;
    }
    Some(if not_sent >= 60 {
        t!(
            "Includes {time} played offline that Steam doesn't have yet. It's sent to your Steam profile when you're back online.",
            time = ui::playtime(not_sent / 60)
        )
    } else {
        t!(
            "{time} of it was played offline and has been sent to Steam.",
            time = ui::playtime(offline_total / 60)
        )
    })
}

pub(crate) fn connection_recovery_label(login: &LoginForm, current_owner: bool) -> &'static str {
    if !current_owner {
        RecoveryNotice::AccountChanged.label()
    } else if let Some(notice) = login.recovery_notice {
        notice.label()
    } else {
        login.sign_in_notice.filter(|n| *n == SignInNotice::Restored)
            .unwrap_or(SignInNotice::Interrupted).label()
    }
}

// egui can resolve a release using the previous pass's widget rectangle.
// When recovery copy reflows on this pass, only its current row may act.
fn desktop_recovery_clicked(ui: &Ui, response: &egui::Response) -> bool {
    response.clicked()
        && ui.clip_rect().contains_rect(response.rect)
        && (!response.clicked_by(egui::PointerButton::Primary)
            || response.interact_pointer_pos().is_some_and(|p| response.rect.contains(p)))
}

struct DesktopRecoveryControls {
    actions: ConnectionActions,
    auto: bool,
    #[cfg(test)]
    rows: Vec<egui::Rect>,
}

fn recovery_desktop_contents(
    ui: &mut Ui,
    t: &Theme,
    factor: f32,
    owner: bool,
    offline_ready: bool,
    auto: bool,
    heading: &str,
    subtitle: &str,
    name: Option<&str>,
    labels: [&str; 4],
    unavailable: &str,
) -> DesktopRecoveryControls {
    let mut out = DesktopRecoveryControls {
        actions: ConnectionActions::default(), auto,
        #[cfg(test)]
        rows: Vec::new(),
    };
    ui.label(w::text(icons::PLUGS, 32.0, t.away));
    ui.add(egui::Label::new(w::text_bold(heading, 22.0 * factor, t.text)).wrap());
    ui.add(egui::Label::new(w::text(subtitle, 13.5 * factor, t.text_dim)).wrap());
    if let Some(name) = name {
        ui.add(egui::Label::new(w::text_semibold(name, 14.0 * factor, t.text)).wrap());
    }
    ui.add_space(10.0);

    for (choice, icon, label, primary) in [
        (ConnectionChoice::Retry, Some(icons::REFRESH), labels[0], !offline_ready),
        (ConnectionChoice::Offline, Some(icons::PLUGS), labels[1], true),
        (ConnectionChoice::Back, None, labels[2], false),
    ] {
        if choice == ConnectionChoice::Offline && !offline_ready { continue; }
        let label = icon.map_or_else(|| label.to_owned(), |icon| format!("{icon}  {label}"));
        let fg = if primary { t.on_accent } else { t.text };
        let bg = if primary { t.accent } else { t.raised };
        let width = ui.available_width().max(1.0);
        let response = ui.add_enabled(
            owner || choice == ConnectionChoice::Back,
            egui::Button::new(w::text_semibold(&label, 14.0 * factor, fg))
                .wrap().fill(bg).min_size(vec2(width, 44.0)),
        );
        #[cfg(test)]
        out.rows.push(response.rect);
        if desktop_recovery_clicked(ui, &response) {
            out.actions.record(choice);
        }
    }

    ui.add_space(8.0);
    if offline_ready {
        // Allocate the entire wrapped label/switch row as one exact hitbox.
        // There is no overlapping, tiny nested switch action.
        let label = labels[3];
        let width = ui.available_width().max(1.0);
        let ink = if owner { t.text_dim } else { t.text_faint };
        let mut job = egui::text::LayoutJob::simple(
            label.to_owned(), w::font(13.0 * factor), ink, (width - 68.0).max(1.0),
        );
        job.wrap.break_anywhere = true;
        let galley = ui.painter().layout_job(job);
        let height = (galley.size().y + 16.0).max(44.0);
        let response = ui.add_enabled_ui(owner, |ui| {
            ui.allocate_exact_size(vec2(width, height), Sense::click()).1
        }).inner;
        let rect = response.rect;
        let switch = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 30.0, rect.center().y), vec2(40.0, 22.0),
        );
        if desktop_recovery_clicked(ui, &response) {
            out.auto = !out.auto;
        }
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        if response.hovered() && owner {
            p.rect_filled(rect, t.corner_small(), t.surface_hover);
        }
        if response.has_focus() && owner {
            p.rect_stroke(rect, t.corner_small(), Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        }
        let fill = if out.auto { t.accent } else { t.raised };
        p.rect_filled(switch, CornerRadius::same(11), if owner { fill } else { fill.gamma_multiply(0.5) });
        let x = if out.auto { switch.right() - 11.0 } else { switch.left() + 11.0 };
        p.circle_filled(egui::pos2(x, switch.center().y), 8.0, Color32::WHITE);
        p.galley(egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, ink);
        #[cfg(test)]
        out.rows.push(rect);
        // ScrollArea rounds its translated content origin separately from its
        // viewport. Keep the final hitbox inside the clip at maximum scroll,
        // rather than relying on the last edge landing on the same pixel.
        ui.add_space(4.0);
    } else {
        ui.add(egui::Label::new(w::text(unavailable, 12.5 * factor, t.text_dim)).wrap());
    }
    out
}

/// Steam's "Connection error" window, in the sign-in window.
pub fn connection_error(app: &mut SteamApp, ui: &mut Ui, t: &Theme, err: &ConnectionError) {
    let Some(visit) = app.login.connection_visit() else { return };
    let factor = crate::bigpicture::login::desktop_recovery_text_scale(&mut app.bigpicture);
    let who = recovery_account(app, &err.account);
    let owner = who.map(|a| a.steam_id);
    let name = who.map(|a| if a.persona_name.is_empty() { a.account_name.as_str() } else { a.persona_name.as_str() });
    let subtitle = connection_recovery_label(&app.login, owner.is_some());
    let id = ("connection-recovery", visit, owner, err.offline_ready, factor.to_bits());
    // login::show owns Escape, including repeat, IME, popup and focus guards.
    let old_auto = app.prefs.auto_offline;
    let out = egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            recovery_desktop_contents(
                ui, t, factor, owner.is_some(), err.offline_ready, old_auto,
                t!("Connection error"), subtitle, name,
                [
                    t!("Retry connection"), t!("Start in offline mode"), t!("Cancel"),
                    t!("Next time, start in offline mode by itself when Steam can't be reached"),
                ],
                t!("Offline mode needs one online sign-in on this PC first."),
            )
        }).inner
    }).inner;
    if let Some(choice) = out.actions.choice() {
        choose_connection(app, err, visit, choice);
        ui.ctx().request_repaint();
    } else if out.actions.is_empty() && out.auto != old_auto {
        set_auto_offline_for_card(app, err, visit, out.auto);
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
#[test]
fn m29h_desktop_offline_modal_scale_scroll_hit() {
    use egui::{Event, Modifiers, PointerButton, RawInput, Rect, pos2};
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(472.0, 212.0));
    let long = [
        "Verbindung erneut versuchen und die bereits gespeicherten Einstellungen verwenden",
        "接続を確認し、設定を変更せずオフラインモードで起動してください",
        "取消并返回上一页",
        "无法连接到 Steam 时，下次自动使用已验证的本地状态启动离线模式。请保留当前设置并返回。",
    ];
    for factor in [1.0, 1.25, 1.5] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut time = 0.0;
        let mut content = |events: Vec<Event>, requested_offset: Option<f32>, expected_auto: bool| {
            time += 0.025;
            let mut frame = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(viewport), time: Some(time), focused: true, events,
                ..Default::default()
            }, |ui| {
                let mut scroll = egui::ScrollArea::vertical().id_salt("m29h-recovery-viewport").auto_shrink([false, false]);
                if let Some(offset) = requested_offset { scroll = scroll.vertical_scroll_offset(offset); }
                let rendered = scroll.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        let clip = ui.clip_rect();
                        let x = recovery_desktop_contents(ui, &Theme::default(), factor, true, true, false,
                            "Verbindungsfehler", long[0], None, long, long[1]);
                        (x, clip)
                    }).inner
                });
                let tail = rendered.content_size.y - rendered.inner_rect.height();
                frame = Some((rendered.inner, tail));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let ((controls, clip), tail) = frame.expect("scroll area painted");
            assert!(tail > 0.0);
            assert_eq!(controls.rows.len(), 4);
            assert!(controls.rows.iter().all(|r| r.height() >= 44.0 && r.width() <= viewport.width()));
            assert!(controls.actions.is_empty());
            assert_eq!(controls.auto, expected_auto);
            (controls.rows[3], clip, tail)
        };
        // Warm the same viewport so the scrollbar allocation is measured.
        content(Vec::new(), None, false);
        let (initial, clip, tail) = content(Vec::new(), None, false);
        assert!(!clip.contains_rect(initial));
        // Move the real ScrollArea to its measured end; use the next paint as
        // the bounds are recomputed after any change in scrollbar allocation.
        content(Vec::new(), Some(tail), false);
        let (last, clip, _) = content(Vec::new(), None, false);
        assert!(last.top() < initial.top(), "scroll must move the real row");
        assert!(clip.contains_rect(last),
            "auto row must be fully visible at {factor}: row={last:?}, clip={clip:?}");
        assert!(last.bottom() < clip.bottom(), "auto row needs clearance at the tail");
        let p = last.center();
        let edge = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let (pressed, press_clip, _) = content(vec![Event::PointerMoved(p), edge(true)], None, false);
        assert!(press_clip.contains_rect(pressed) && pressed.contains(p));
        let (released, release_clip, _) = content(vec![edge(false)], None, true);
        assert!(release_clip.contains_rect(released) && released.contains(p));
    }
}

#[test]
fn recovery_online_paint_does_not_accept_an_old_retry_release_in_another_row() {
    use ConnectionChoice::*;
    use egui::{Event, Modifiers, PointerButton, RawInput, Rect, pos2};
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 390.0));
    let labels = [
        "Retry connection",
        "Start in offline mode",
        "Cancel",
        "Next time, start offline automatically",
    ];
    let interrupted = "Aurora can't reach the Steam servers right now.";
    let restored = "Back online";
    for factor in [1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut time = 0.0;
        let mut paint = |caption: &str, events: Vec<Event>| {
            time += 0.025;
            let mut result = None;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(viewport),
                    time: Some(time),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    result = Some(
                        egui::ScrollArea::vertical()
                            .id_salt("same-recovery")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    recovery_desktop_contents(
                                        ui,
                                        &Theme::default(),
                                        factor,
                                        true,
                                        true,
                                        false,
                                        "Connection error",
                                        caption,
                                        None,
                                        labels,
                                        "Offline not available",
                                    )
                                })
                                .inner
                            })
                            .inner,
                    );
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let out = result.unwrap();
            (out.actions.choice(), out.rows)
        };
        for (before, after, forward) in [
            (interrupted, restored, true),
            (restored, interrupted, false),
        ] {
            paint(before, vec![]);
            let (_, rows) = paint(before, vec![]);
            let edge_y = if forward {
                rows[0].bottom() - 2.0
            } else {
                rows[0].top() + 2.0
            };
            let p = pos2(rows[0].center().x, edge_y);
            let edge = |p, pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(
                paint(before, vec![Event::PointerMoved(p), edge(p, true)]).0,
                None
            );
            let (choice, shifted) = paint(after, vec![edge(p, false)]);
            assert!(
                !shifted[0].contains(p),
                "caption should move the button away from the old pointer"
            );
            assert_eq!(choice, None);
            let (_, stable) = paint(after, vec![]);
            let fresh = stable[0].center();
            assert_eq!(
                paint(after, vec![Event::PointerMoved(fresh), edge(fresh, true)]).0,
                None
            );
            assert_eq!(paint(after, vec![edge(fresh, false)]).0, Some(Retry));
            let back = stable[2].center();
            assert_eq!(
                paint(after, vec![Event::PointerMoved(back), edge(back, true)]).0,
                None
            );
            assert_eq!(paint(after, vec![edge(back, false)]).0, Some(Back));
        }
    }
}

// Leave the countdown outside the UI ID so a harmless timer tick does
// not lose a press. Replacing the authenticated lifetime, transport, or
// kind of link retires that press before it can release onto a new command.
type LinkUiScope = (model::SteamId, u64, u64, u8);

fn link_ui_scope(state: &client::State, login_generation: u64) -> Option<LinkUiScope> {
    let owner = session_owner(state)?;
    if login_generation == 0 || state.launch_epoch == 0 { return None; }
    let kind = match state.link {
        Link::Online => 0,
        Link::Offline => 1,
        Link::Reconnecting { .. } => 2,
    };
    Some((owner, login_generation, state.launch_epoch, kind))
}

fn link_ui_scope_for(
    state: &client::State,
    login: &LoginForm,
    login_generation: u64,
    demo: bool,
    exiting: bool,
) -> Option<LinkUiScope> {
    if demo || exiting || login.cancelling || login.loading_offline || login.signing_in.is_some() {
        return None;
    }
    link_ui_scope(state, login_generation)
}

fn live_link_ui_scope(app: &SteamApp) -> Option<LinkUiScope> {
    link_ui_scope_for(&app.state, &app.login, app.qam_identity_epochs().0, app.demo, app.exiting)
}

/// "Offline" / "Reconnecting…" in the top bar (nothing while online).
/// Clicking it tries to connect now.
pub fn badge(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let link = app.state.link;
    let (icon, text, color) = match SteamSurfaceStatus::from_app(app) {
        SteamSurfaceStatus::OfflineMode => (icons::PLUGS, t!("Offline"), t.away),
        SteamSurfaceStatus::Reconnecting => (icons::REFRESH, t!("Reconnecting…"), t.text_dim),
        _ => return,
    };
    let scope = live_link_ui_scope(app);
    let galley = ui.painter().layout_no_wrap(format!("{icon}  {text}"), w::font_semibold(12.5), color);
    let (rect, resp) = ui.push_id(("steam-link-badge", scope), |ui| {
        let sense = if scope.is_some() { Sense::click() } else { Sense::hover() };
        ui.allocate_exact_size(vec2(galley.size().x + 22.0, 28.0), sense)
    }).inner;
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect(rect, CornerRadius::same(14), w::mix(color.gamma_multiply(0.12), color.gamma_multiply(0.22), hover), Stroke::new(1.0, color.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    if scope.is_some() {
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let clicked = resp.clicked();
        if resp.hovered() {
            resp.on_hover_text(badge_tooltip(link).as_ref());
        }
        if clicked && live_link_ui_scope(app) == scope {
            app.client.send(Command::GoOnline);
        }
    }
    let minimized = ui.input(|i| i.viewport().minimized == Some(true));
    if let Some(delay) = badge_repaint_delay(link, minimized) {
        ui.ctx().request_repaint_after(delay);
    }
}

/// "Go online" / "Go offline" at the top of the account menu.
pub fn account_items(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let item = |ui: &mut Ui, icon: &str, label: &str, color: Color32| {
        w::menu_item_tinted(ui, t, icon, label, (color != t.text).then_some(color)).clicked()
    };
    let status = SteamSurfaceStatus::from_app(app);
    if matches!(status, SteamSurfaceStatus::NotConnected | SteamSurfaceStatus::Connecting) {
        ui.label(w::text(status.label(), 12.5, t.text_dim));
        ui.separator();
        return;
    }
    let scope = live_link_ui_scope(app);
    let (go_online, go_offline) = ui.push_id(("steam-link-account", scope), |ui| {
        ui.add_enabled_ui(scope.is_some(), |ui| match app.state.link {
            Link::Online => (false, item(ui, icons::PLUGS, t!("Go offline"), t.text)),
            Link::Offline => {
                ui.label(w::text(format!("{}  {}", icons::PLUGS, t!("You're in offline mode")), 12.5, t.away));
                (item(ui, icons::GLOBE, t!("Go online"), t.accent), false)
            }
            Link::Reconnecting { .. } => {
                ui.label(w::text(format!("{}  {}", icons::REFRESH, t!("Reconnecting…")), 12.5, t.text_dim));
                (item(ui, icons::REFRESH, t!("Try again now"), t.text),
                    item(ui, icons::PLUGS, t!("Go offline"), t.text))
            }
        }).inner
    }).inner;
    if go_online != go_offline && scope.is_some() && live_link_ui_scope(app) == scope {
        app.client.send(if go_online { Command::GoOnline } else { Command::GoOffline });
    }
    ui.separator();
}

fn offline_page_primary(
    ui: &mut Ui, t: &Theme, page: &str, scope: Option<LinkUiScope>,
    face: Option<crate::bigpicture::quick_access::DesktopOnlineAction>, reconnecting: bool, lang: i18n::Lang,
) -> egui::Response {
    use crate::bigpicture::quick_access::DesktopOnlineAction as Face;
    let (icon, key) = match face {
        Some(Face::Account(_)) => (icons::USER_CIRCLE, "Sign in again to go online."),
        Some(Face::Waiting) => (icons::GLOBE, "Pending"),
        _ if reconnecting => (icons::GLOBE, "Try again now"),
        _ => (icons::GLOBE, "Go online"),
    };
    let label = i18n::tr_for_language(lang, key);
    // Replacing the intent or its authenticated scope also replaces its
    // widget ID: a press cannot release onto a different action.
    ui.push_id(("steam-link-page", page, scope, face), |ui| {
        ui.add_enabled_ui(scope.is_some() && (reconnecting || matches!(face, Some(Face::Connect | Face::Account(_)))), |ui| {
            w::button(ui, t, Some(icon), label, w::Kind::Primary, w::Size::Md)
        }).inner
    }).inner
}

#[cfg(test)]
#[test]
fn w53_desktop_offline_primary_release_cannot_cross_the_typed_face() {
    use crate::bigpicture::quick_access::DesktopOnlineAction as Face;
    use egui::{Event, Modifiers, PointerButton, RawInput, Rect, pos2};
    assert!(!needs_steam("library") && needs_steam("store") && needs_steam("community"));
    for (lang, factor) in [(i18n::Lang::English, 1.0), (i18n::Lang::English, 1.5),
        (i18n::Lang::SimplifiedChinese, 1.0), (i18n::Lang::SimplifiedChinese, 1.5)] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.set_zoom_factor(factor);
        let theme = Theme::default();
        let mut paint = |face, owner, events: Vec<Event>| {
            let mut result = None;
            let mut out = ctx.run_ui(RawInput { events, screen_rect: Some(Rect::from_min_size(
                pos2(0.0, 0.0), vec2(560.0, 220.0))), ..Default::default() }, |ui| {
                let r = offline_page_primary(ui, &theme, "store", Some((owner, 2, 9, 1)), Some(face), false, lang);
                result = Some((r.id, r.rect.center(), r.clicked()));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result.unwrap()
        };
        let (id, point, _) = paint(Face::Connect, 7, vec![]);
        let edge = |p, pressed| Event::PointerButton { pos:p, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE };
        assert!(!paint(Face::Connect, 7, vec![Event::PointerMoved(point),edge(point,true)]).2);
        let (guidance, account, clicked) = paint(Face::Account(1), 7, vec![edge(point,false)]);
        assert_ne!(id, guidance);
        assert!(!clicked);
        assert!(!paint(Face::Account(1), 7, vec![Event::PointerMoved(account),edge(account,true)]).2);
        assert!(!paint(Face::Connect, 8, vec![edge(account,false)]).2);
        let (_,fresh,_) = paint(Face::Connect, 8, vec![]);
        assert!(!paint(Face::Connect, 8, vec![Event::PointerMoved(fresh),edge(fresh,true)]).2);
        assert!(paint(Face::Connect, 8, vec![edge(fresh,false)]).2);
    }
}

/// Explain why a Steam-only page is unavailable. The Library link is a
/// browsing route, not proof that any installed game can currently launch.
pub fn page(app: &mut SteamApp, ui: &mut Ui, page: &str) -> bool {
    let status = SteamSurfaceStatus::from_app(app);
    if status == SteamSurfaceStatus::Online || !needs_steam(page) {
        return false;
    }
    let t = app.prefs.theme.clone();
    ui.vertical_centered(|ui| {
        ui.add_space(110.0);
        ui.label(w::text(icons::PLUGS, 52.0, t.text_faint));
        ui.add_space(10.0);
        let title = if status == SteamSurfaceStatus::OfflineMode {
            t!("You're offline")
        } else {
            status.label()
        };
        ui.label(w::text_bold(title, 22.0, t.text));
        ui.add_space(4.0);
        ui.label(w::text(t!("This page needs a connection to Steam."), 14.0, t.text_dim));
        if !status.offline_controls() {
            return;
        }
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.add_space(clamp_finite_space((ui.available_width() - 340.0) / 2.0));
            use crate::bigpicture::quick_access::{desktop_online_action, issue_desktop_online, DesktopOnlineAction as Face};
            let scope = live_link_ui_scope(app);
            let face = desktop_online_action(app);
            let reconnecting = status == SteamSurfaceStatus::Reconnecting;
            let clicked = offline_page_primary(ui, &t, page, scope, face, reconnecting, i18n::language()).clicked();
            if clicked && !ui.ctx().will_discard() && ui.input(|i| i.focused)
                && scope.is_some() && live_link_ui_scope(app) == scope && desktop_online_action(app) == face {
                match face {
                    Some(Face::Connect) => issue_desktop_online(app, ui.ctx()),
                    Some(Face::Account(_)) => app.navigate("settings".into(), Some("account-details".into())),
                    None if reconnecting => app.client.send(Command::GoOnline),
                    _ => {}
                }
            }
            if w::button(ui, &t, Some(icons::BOOKS), t!("Library"), w::Kind::Secondary, w::Size::Md).clicked() {
                app.navigate("library".into(), None);
            }
        });
    });
    true
}

#[cfg(test)]
#[test]
fn w39_offline_action_identity_retires_relogin_transport_and_link_kind() {
    let mut state = client::State::default();
    let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
    let epoch = |epoch| Event::LaunchEpoch { owner: 7, epoch };
    let reconnecting = |retry_in| Event::Link(Link::Reconnecting { attempt: 2, retry_in });
    assert_eq!(link_ui_scope(&state, 1), None);
    state.apply(&login);
    assert_eq!(link_ui_scope(&state, 1), None);
    state.apply(&epoch(10));
    state.apply(&reconnecting(5));
    let original = link_ui_scope(&state, 1).unwrap();
    state.apply(&reconnecting(4));
    assert_eq!(link_ui_scope(&state, 1), Some(original));
    state.apply(&Event::Link(Link::Offline));
    assert_ne!(link_ui_scope(&state, 1), Some(original));
    state.apply(&reconnecting(3));
    assert_ne!(link_ui_scope(&state, 2), Some(original), "same-account re-login");
    state.apply(&epoch(11));
    assert_ne!(link_ui_scope(&state, 1), Some(original), "new transport");
    state.apply(&Event::LoggedIn { steam_id: 8, account: "other-fixture".into() });
    assert_ne!(link_ui_scope(&state, 1), Some(original), "new owner");
}

/// A thin notice strip (friends list, downloads).
fn notice(ui: &mut Ui, t: &Theme, text: &str) {
    egui::Frame::new().fill(t.away.gamma_multiply(0.12)).corner_radius(t.corner_small()).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
        ui.set_width(clamp_finite_space(ui.available_width()));
        ui.add(egui::Label::new(w::text(format!("{}  {text}", icons::PLUGS), 12.5, t.away)).wrap());
    });
    ui.add_space(8.0);
}

#[cfg(test)]
#[test]
fn m49v_wifi_reachability_and_steam_banner_retire_independently_across_wake() {
    use crate::bigpicture::system::net_diag::{
        ScopedWifiReadback, WifiReachability as R, bracketed_wifi_dns_fixture, default_network_details as diag,
    };
    use diag::Wifi;
    use std::time::Instant;
    use SteamSurfaceStatus as S;

    fn contains_text(shape: &egui::Shape, expected: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.job.text == expected && !text.galley.elided,
            egui::Shape::Vec(parts) => parts.iter().any(|part| contains_text(part, expected)),
            _ => false,
        }
    }
    let make_route = |connectivity| {
        let dns = "IP4.DNS[1]:192.0.2.53\n";
        bracketed_wifi_dns_fixture(dns, dns, connectivity).expect("coherent synthetic route")
    };
    let start = Instant::now();
    let ms = |time| start + Duration::from_millis(time);
    let old = (make_route(1), ms(1));
    let portal = (make_route(2), ms(3));
    let full = (make_route(4), ms(4));
    let wifi_label = |expected| diag::wifi_reachability_label(expected);

    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let theme = Theme::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let login = LoginForm::default();
    let mut state = client::State::default();
    let mut frame = 0;
    let mut check = |state: &client::State, sample: &(ScopedWifiReadback, Instant), visit: Instant,
        unsettled, expected_wifi, expected_steam| {
        frame += 1;
        let group = ScopedWifiReadback::for_visit(Some(sample), visit);
        let (route, admitted) = diag::project_bound(Wifi::Connected, unsettled, group);
        let steam = SteamSurfaceStatus::from_state(state, &login, false);
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 240.0))),
            time: Some(f64::from(frame) / 60.0),
            ..Default::default()
        }, |ui| {
            // This is the production Downloads banner renderer and the same
            // status projection used by the desktop bottom bar. No actions.
            if let Some(caption) = steam.download_notice() {
                notice(ui, &theme, caption);
            }
            ui.label(wifi_label(route.reachability));
        });
        textures.finish(&mut out);

        assert_eq!(steam, expected_steam, "link evidence is independent at frame {frame}");
        assert_eq!(route.reachability, expected_wifi, "route evidence is independent at frame {frame}");
        assert_eq!(admitted.is_some(), expected_wifi != R::Unknown);
        assert_eq!(route.dns.as_slice(), if expected_wifi == R::Unknown { &[][..] } else { &["192.0.2.53"][..] });
        let painted = |expected: &str| out.shapes.iter().any(|shape| contains_text(&shape.shape, expected));
        assert!(painted(wifi_label(expected_wifi)));
        for caption in [S::OfflineMode.label(), S::Reconnecting.label(), S::Connecting.label()] {
            let expected = expected_steam.download_notice() == Some(caption);
            assert_eq!(painted(&format!("{}  {caption}", icons::PLUGS)), expected);
        }
    };

    state.apply(&Event::LoggedIn { steam_id: 42, account: "m49v-fixture".into() });
    state.apply(&Event::Link(Link::Online));
    check(&state, &old, start, false, R::NoInternet, S::Online); // Steam can have a different route.
    state.apply(&Event::Link(Link::Offline));
    check(&state, &old, ms(1), false, R::Unknown, S::OfflineMode); // exact wake boundary
    check(&state, &portal, ms(2), false, R::Portal, S::OfflineMode);
    check(&state, &full, ms(2), false, R::Full, S::OfflineMode); // Internet recovered, Steam has not.
    state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
    check(&state, &full, ms(2), true, R::Unknown, S::Reconnecting);
    state.apply(&Event::Link(Link::Online));
    check(&state, &(make_route(2), ms(5)), ms(2), false, R::Portal, S::Online);
    state.apply(&Event::LoggedOut { reason: "synthetic".into() });
    check(&state, &(make_route(4), ms(6)), ms(2), false, R::Full, S::NotConnected);
}

/// Friends while offline: their status is unknown.
pub fn friends_notice(app: &SteamApp, ui: &mut Ui, t: &Theme) {
    let status = SteamSurfaceStatus::from_app(app);
    let text = match status {
        SteamSurfaceStatus::OfflineMode | SteamSurfaceStatus::Reconnecting =>
            friends_offline_notice_text(app.state.link),
        SteamSurfaceStatus::Connecting => Some(status.label()),
        _ => None,
    };
    if let Some(text) = text {
        notice(ui, t, text);
    }
}

/// Downloads wait for the connection.
pub fn downloads_notice(app: &SteamApp, ui: &mut Ui, t: &Theme) {
    if let Some(text) = SteamSurfaceStatus::from_app(app).download_notice() {
        egui::Frame::new().inner_margin(Margin { left: 24, right: 24, top: 16, bottom: 0 }).show(ui, |ui| {
            notice(ui, t, text);
        });
    }
}

/// In the status bar, next to "Downloads".
pub fn status_note(app: &SteamApp, ui: &mut Ui, t: &Theme) {
    let status = SteamSurfaceStatus::from_app(app);
    if let Some(text) = status.download_notice() {
        let color = if status == SteamSurfaceStatus::OfflineMode { t.away } else { t.text_dim };
        ui.label(w::text(format!("· {text}"), 12.5, color));
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PlayHistory {
    pub minutes: Option<u64>,
    pub last: Option<u64>,
    pub never: bool,
}

// Match the localconfig selected by LocalState::load. Installed files remain device-wide.
pub(crate) fn owns_local_history(state: &client::State, accounts: &[model::LocalAccount]) -> bool {
    let Some(current) = session_owner(state) else { return false };
    local::selected_local_history_owner(accounts) == Some(current)
}

pub(crate) fn personal_games<'a>(state: &client::State, local: &'a local::LocalState) -> &'a [model::InstalledGame] {
    if owns_local_history(state, &local.accounts) { &local.games } else { &[] }
}

/// Reject duplicate rows instead of attaching an arbitrary value to this AppID.
pub(crate) fn unique_player_game(rows: &[model::PlayerGame], id: model::AppId) -> Option<&model::PlayerGame> {
    if id == 0 {
        return None;
    }
    let mut matches = rows.iter().filter(|row| row.app_id == id);
    let row = matches.next()?;
    matches.next().is_none().then_some(row)
}

/// Personal details only. LocalState::load reads one localconfig for the entire machine.
pub(crate) fn play_history(
    state: &client::State,
    accounts: &[model::LocalAccount],
    id: model::AppId,
    installed: Option<&model::InstalledGame>,
) -> PlayHistory {
    if session_owner(state).is_none() || id == 0 {
        return PlayHistory::default();
    }
    let local = installed.filter(|g| g.app_id == id && owns_local_history(state, accounts));
    let remote = state.player_games.get(&state.steam_id).and_then(|r| r.as_ref().ok())
        .and_then(|games| unique_player_game(games, id));
    let history = indexed_play_history(state, id, local, remote);
    // Opt in to one app only. Keep account IDs, paths and library contents out
    // of the log. This is a diagnostic, not another source of playtime.
    static TRACE_APP: std::sync::OnceLock<Option<model::AppId>> = std::sync::OnceLock::new();
    if *TRACE_APP.get_or_init(|| std::env::var("AURORA_TRACE_PLAYTIME_APP").ok()?.parse().ok()) == Some(id) {
        type Inputs = (Option<u64>, Option<u64>, u64, Option<u64>);
        static PREVIOUS: std::sync::Mutex<Option<Inputs>> = std::sync::Mutex::new(None);
        let inputs = (remote.map(|g| g.playtime_minutes), local.and_then(|g| g.playtime_minutes),
            state.offline_playtime.get(&id).map_or(0, |v| v.1), history.minutes);
        if let Ok(mut previous) = PREVIOUS.lock() && *previous != Some(inputs) {
            *previous = Some(inputs);
            tracing::info!(app_id = id, remote_minutes = ?inputs.0, local_minutes = ?inputs.1,
                pending_seconds = inputs.2, displayed_minutes = ?inputs.3, "detail playtime inputs");
        }
    }
    history
}

// Lists resolve the owner once and index the current account's games before filtering.
pub(crate) fn indexed_play_history(
    state: &client::State,
    id: model::AppId,
    local: Option<&model::InstalledGame>,
    remote: Option<&model::PlayerGame>,
) -> PlayHistory {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().map(|time| time.as_secs());
    indexed_play_history_at(state, id, local, remote, now)
}

fn indexed_play_history_at(
    state: &client::State,
    id: model::AppId,
    local: Option<&model::InstalledGame>,
    remote: Option<&model::PlayerGame>,
    now: Option<u64>,
) -> PlayHistory {
    if session_owner(state).is_none() || id == 0 {
        return PlayHistory::default();
    }
    let remote = remote.filter(|g| g.app_id == id);
    let local = local.filter(|g| g.app_id == id);
    // The remote decoder collapses an omitted or invalid lifetime total to zero.
    // A positive same-account total is evidence; an ambiguous zero may not
    // replace a known local total or prove that this title was never played.
    let base = remote.map(|g| g.playtime_minutes).filter(|&n| n > 0)
        .or_else(|| local.and_then(|g| g.playtime_minutes));
    let remote_last = remote.and_then(|g| g.last_played);
    let local_last = local.and_then(|g| g.last_played);
    let ledger_start = state.offline_last_played.get(&id).copied();
    let last = client::offline::latest_personal_last_played(remote_last, local_last, now)
        .max(local::valid_personal_last_played(ledger_start, now));
    // A contradictory future/clock-unverified time is unknown, not evidence
    // that the game was never played. Duration arithmetic remains independent.
    let unverified_date = [remote_last, local_last, ledger_start].into_iter().flatten()
        .any(|date| date > 0 && local::valid_personal_last_played(Some(date), now).is_none());
    // The reported part can already be in the account total. Never add it again.
    let (total, pending) = state.offline_playtime.get(&id).copied().unwrap_or_default();
    let extra = pending.min(total) / 60;
    let minutes = base.or((extra > 0).then_some(0)).map(|n| n.saturating_add(extra));
    let never = minutes == Some(0) && last.is_none() && !unverified_date && total == 0 && state.playing != Some(id);
    PlayHistory { minutes, last, never }
}

#[cfg(test)]
mod play_history_tests {
    use super::play_history;
    use client::{Event, State};

    #[test]
    fn m45v_ledger_story_is_owner_bound_and_does_not_add_reported_minutes_twice() {
        let mut s = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        let snapshot = || Event::OfflinePlayHistory { owner: 2, rows: vec![(41, 240, 60, Some(300))] };
        let read = |s: &State, remote_last| {
            let remote = model::PlayerGame { app_id: 41, playtime_minutes: 10, last_played: remote_last, ..Default::default() };
            super::indexed_play_history_at(s, 41, None, Some(&remote), Some(400))
        };
        s.apply(&login(2)); s.apply(&snapshot());
        assert_eq!((read(&s, Some(100)).last, read(&s, None).minutes), (Some(300), Some(11)));
        assert_eq!(read(&s, Some(390)).last, Some(390));
        s.apply(&login(1)); s.apply(&snapshot());
        assert_eq!((read(&s, None).last, read(&s, None).minutes), (None, Some(10)));
        s.apply(&Event::OfflinePlaytime(vec![(41, 180, 60)]));
        assert_eq!(read(&s, None).last, None);
    }

    #[test]
    fn retired_and_demo_sessions_do_not_project_history_or_pending_rows() {
        let mut s = State::default();
        s.steam_id = 42;
        s.offline_playtime.insert(7, (3600, 3600));
        assert_eq!(play_history(&s, &[], 7, None), Default::default());
        s.phase = client::state::Phase::LoggedIn;
        s.account = "demo".into();
        s.cloud_pending_owned.insert(7);
        s.cloud_pending.insert(7);
        assert_eq!(play_history(&s, &[], 7, None), Default::default());
        assert!(super::pending_save_rows_for(&s, &[], &[]).is_empty());
    }

    #[test]
    fn account_history_and_pending_time_follow_the_game_and_login() {
        let mut s = State::default();
        let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
        let games = |steam_id, playtime_minutes| Event::PlayerGames {
            steam_id,
            result: Ok(vec![model::PlayerGame { app_id: 7, playtime_minutes, last_played: Some(123), ..Default::default() }]),
        };
        s.apply(&login(1));
        s.apply(&games(2, 999));
        assert_eq!(play_history(&s, &[], 7, None).minutes, None);
        s.apply(&games(1, 40));
        s.apply(&Event::GameStarted { app_id: 7 });
        s.apply(&Event::Link(client::Link::Offline));
        let snapshot = Event::OfflinePlaytime(vec![(7, 600, 125), (8, 300, 300)]);
        s.apply(&snapshot);
        s.apply(&snapshot); // repeated snapshots are balances, not increments
        s.apply(&Event::GameStopped { app_id: 7 });
        s.apply(&Event::Link(client::Link::Online));
        s.apply(&login(1));
        let h = play_history(&s, &[], 7, None);
        assert_eq!((h.minutes, h.last, h.never), (Some(42), Some(123), false));
        s.apply(&games(1, 42));
        s.apply(&Event::OfflinePlaytime(vec![(7, 600, 0)]));
        assert_eq!(play_history(&s, &[], 7, None), h);
        s.apply(&login(2));
        assert_eq!(play_history(&s, &[], 7, None), Default::default());
    }

    #[test]
    fn w177_detail_playtime_owned_minutes_keep_decimal_and_only_add_pending_seconds() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        s.apply(&Event::PlayerGames { steam_id: 1, result: Ok(vec![model::PlayerGame {
            app_id: 7, playtime_minutes: 462, ..Default::default()
        }]) });
        // Exercise the same lookup + formatter used by the Steam detail screen.
        let label = |s: &State| ui::playtime(play_history(s, &[], 7, None).minutes.unwrap());
        s.apply(&Event::OfflinePlaytime(vec![(7, 3600, 0)]));
        assert!(label(&s).contains("7.7"), "{}", label(&s));
        s.apply(&Event::OfflinePlaytime(vec![(7, 3600, 1800)]));
        assert!(label(&s).contains("8.2"), "{}", label(&s));
    }

    #[test]
    fn w52_personal_history_latest_date_and_offline_minutes_are_independent() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        let mut local = model::InstalledGame {
            app_id: 7, name: String::new(), install_dir: Default::default(), library: Default::default(),
            size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: Some(300),
            playtime_minutes: Some(900), state: model::InstallState::Installed,
        };
        let mut remote = model::PlayerGame { app_id: 7, playtime_minutes: 50, last_played: Some(100), ..Default::default() };
        s.apply(&Event::OfflinePlaytime(vec![(7, 600, 125)]));
        let h = super::indexed_play_history_at(&s, 7, Some(&local), Some(&remote), Some(400));
        assert_eq!((h.minutes, h.last, h.never), (Some(52), Some(300), false));
        remote.last_played = Some(350);
        assert_eq!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&remote), Some(400)).last, Some(350));
        local.last_played = Some(u64::MAX);
        assert_eq!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&remote), Some(400)).last, Some(350));
        remote.last_played = Some(401);
        let h = super::indexed_play_history_at(&s, 7, Some(&local), Some(&remote), Some(400));
        assert_eq!((h.minutes, h.last), (Some(52), None));
        local.app_id = 8;
        remote.app_id = 8;
        assert_eq!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&remote), Some(400)).last, None);
        let h = super::indexed_play_history_at(&s, 7, None, None, Some(400));
        assert_eq!((h.minutes, h.last), (Some(2), None));
    }

    #[test]
    fn w52_personal_history_zero_unknown_and_invalid_date_are_distinct() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        let zero = model::PlayerGame { app_id: 7, playtime_minutes: 0, last_played: Some(0), ..Default::default() };
        assert_eq!(super::indexed_play_history_at(&s, 7, None, None, Some(400)), Default::default());
        assert_eq!(super::indexed_play_history_at(&s, 7, None, Some(&zero), Some(400)), Default::default());
        let mut local = model::InstalledGame {
            app_id: 7, name: String::new(), install_dir: Default::default(), library: Default::default(),
            size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: Some(35), state: model::InstallState::Installed,
        };
        assert_eq!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&zero), Some(400)).minutes, Some(35));
        local.playtime_minutes = Some(0);
        assert!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&zero), Some(400)).never);
        let future = model::PlayerGame { last_played: Some(401), ..zero };
        assert_eq!(super::indexed_play_history_at(&s, 7, Some(&local), Some(&future), Some(400)), super::PlayHistory { minutes: Some(0), last: None, never: false });
        // A missing wall clock cannot turn a known positive raw date into Never.
        let h = super::indexed_play_history_at(&s, 7, Some(&local), Some(&future), None);
        assert_eq!((h.minutes, h.last, h.never), (Some(0), None, false));
    }

    #[test]
    fn play_history_rejects_duplicate_or_wrong_remote_app_rows() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        let row = |app_id, playtime_minutes| model::PlayerGame {
            app_id, playtime_minutes, last_played: Some(123), ..Default::default()
        };
        s.apply(&Event::PlayerGames {
            steam_id: 1, result: Ok(vec![row(7, 21), row(8, 99), row(7, 55)]),
        });
        assert_eq!(play_history(&s, &[], 7, None), Default::default());
        assert_eq!(play_history(&s, &[], 8, None).minutes, Some(99));
        assert_eq!(play_history(&s, &[], 9, None), Default::default());
    }

    #[test]
    fn local_history_needs_the_selected_localconfig_owner() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        let account = |steam_id, most_recent| model::LocalAccount {
            steam_id, most_recent, account_name: String::new(), persona_name: String::new(), last_login: None,
        };
        let game = model::InstalledGame {
            app_id: 7, name: String::new(), install_dir: Default::default(), library: Default::default(),
            size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: Some(33),
            playtime_minutes: Some(900), state: model::InstallState::Installed,
        };
        let owner = [account(1, false)];
        let other = [account(1, false), account(2, true)];
        let mut scan = local::LocalState::default();
        scan.accounts = other.to_vec();
        scan.games.push(game.clone());
        assert!(super::personal_games(&s, &scan).is_empty());
        assert_eq!(scan.games.len(), 1);
        scan.accounts = vec![account(1, true), account(2, true)];
        assert!(super::personal_games(&s, &scan).is_empty());
        scan.accounts = owner.to_vec();
        assert_eq!(super::personal_games(&s, &scan)[0].app_id, 7);
        assert_eq!(play_history(&s, &other, 7, Some(&game)), Default::default());
        assert_eq!(play_history(&s, &owner, 7, Some(&game)).minutes, Some(900));
        s.apply(&Event::PlayerGames { steam_id: 1, result: Ok(vec![model::PlayerGame {
            app_id: 7, playtime_minutes: 50, last_played: Some(66), ..Default::default()
        }]) });
        let h = play_history(&s, &owner, 7, Some(&game));
        assert_eq!((h.minutes, h.last), (Some(50), Some(66)));
        assert_eq!(play_history(&s, &other, 7, Some(&game)), h);
    }
}

impl PlayHistory {
    pub fn last_label(&self) -> String {
        self.last.map(ui::ago).unwrap_or_else(|| if self.never { t!("Never").into() } else { "—".into() })
    }
}

/// Play time on a game's page, with time played offline in Aurora
/// that Steam doesn't have yet.
pub(crate) fn playtime_stat(ui: &mut Ui, t: &Theme, state: &client::State, app_id: model::AppId, history: &PlayHistory) {
    let (offline_total, not_sent) = state.offline_playtime.get(&app_id).copied().unwrap_or((0, 0));
    let value: Cow<'_, str> = history
        .minutes
        .map(|m| Cow::Owned(ui::playtime(m)))
        .unwrap_or(Cow::Borrowed("—"));
    let r = ui.scope(|ui| w::stat(ui, t, t!("Play time"), value.as_ref())).response;
    if r.hovered()
        && let Some(tip) = offline_playtime_tooltip(offline_total, not_sent, history.minutes.is_some())
    {
        r.on_hover_text(tip);
    }
}

// Partition conflict names into (remote_conflicts, local_only) by checking
// `report.files` (unique, non-empty names in stable order).
pub(crate) fn partition_conflicts(report: &model::CloudReport) -> (Vec<String>, Vec<String>) {
    let mut remote = Vec::new();
    let mut local_only = Vec::new();
    for conflict in &report.conflicts {
        if conflict.name.is_empty()
            || remote.contains(&conflict.name)
            || local_only.contains(&conflict.name)
        {
            continue;
        }
        if report.files.iter().any(|file| file.name == conflict.name) {
            remote.push(conflict.name.clone());
        } else {
            local_only.push(conflict.name.clone());
        }
    }
    (remote, local_only)
}

// The remote list, not a zero size or an epoch timestamp, tells us
// whether at least one conflicting file has a remote copy to restore.
pub(crate) fn can_restore_cloud(report: &model::CloudReport) -> bool {
    report.errors.is_empty()
        && !report.conflicts.is_empty()
        && report.conflicts.iter().all(|c| !c.name.is_empty())
        && report
            .conflicts
            .iter()
            .any(|c| report.files.iter().any(|file| file.name == c.name))
}

pub(crate) fn cloud_live(state: &client::State) -> bool {
    if state.account == "demo" {
        return state.phase == client::state::Phase::LoggedIn
            && state.steam_id != 0
            && crate::demo::mock_cloud_active();
    }
    state.online() && state.phase == client::state::Phase::LoggedIn
        && state.steam_id != 0
}

// Queue membership alone proves neither ownership nor the presence of a remote copy.
pub(crate) fn cloud_notice(live: bool, syncing: bool, pending: bool, report: Option<&model::CloudReport>) -> Option<String> {
    if !live {
        return Some(if pending {
            t!("Saves pending. Reconnect to check them.").into()
        } else {
            t!("Cloud files are unavailable offline.").into()
        });
    }
    if syncing { return Some(t!("Syncing…").into()); }
    if let Some(r) = report {
        if r.review_changed && !r.errors.is_empty() && let Some(message) = cloud_review_summary(r) {
            return Some(message);
        }
        if !r.errors.is_empty() || (!r.conflicts.is_empty() && r.review.is_none()) {
            return Some(if pending {
                t!("Saves pending. Verification failed. Refresh cloud files.").into()
            } else {
                t!("Could not check cloud files. Refresh to try again.").into()
            });
        }
        if let Some(review) = cloud_review_summary(r) { return Some(review); }
    }
    pending.then(|| t!("Saves pending. Refresh cloud files to check the latest versions.").to_string())
}

// A restore affordance needs any eligible remote copy, but a claim that
// the cloud timestamps are newer describes *every* reviewed conflict.
// Keep those predicates independent; especially never infer a complete list
// from can_restore_cloud() or a default/legacy zero-size row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudReviewEvidence {
    AllNewer,
    LocalOnly,
    Review,
}

fn cloud_review_evidence(report: &model::CloudReport) -> CloudReviewEvidence {
    use CloudReviewEvidence::*;
    use std::collections::{HashMap, HashSet};

    if report.review.is_none() || report.review_changed || !report.errors.is_empty()
        || report.conflicts.is_empty() || report.files.len() != report.cloud_files as usize
    {
        return Review;
    }

    // These are the exact cleaned names shared by CloudConflict and
    // CloudFile. Do not fold case, trim a valid name, pick the first of
    // duplicated versions, or use an incomplete listing as negative proof.
    let mut listed = HashMap::with_capacity(report.files.len());
    for file in &report.files {
        if file.name.trim().is_empty() || listed.insert(file.name.as_str(), file).is_some() {
            return Review;
        }
    }
    let mut seen = HashSet::with_capacity(report.conflicts.len());
    let (mut all_newer, mut all_local_only) = (true, true);
    for conflict in &report.conflicts {
        if conflict.name.trim().is_empty() || !seen.insert(conflict.name.as_str()) {
            return Review;
        }
        if let Some(file) = listed.get(conflict.name.as_str()) {
            all_local_only = false;
            all_newer &= conflict.local_time > 0
                && conflict.cloud_time > conflict.local_time
                && file.time == conflict.cloud_time
                && file.reported_size() == Some(conflict.cloud_size);
        } else {
            all_newer = false;
            // The live producer uses zero cloud time/size for a local-only
            // conflict. A missing listing row for a claimed cloud version
            // is instead incomplete evidence, not proof of local-only.
            all_local_only &= conflict.cloud_time == 0 && conflict.cloud_size == 0;
        }
    }
    if all_newer {
        AllNewer
    } else if all_local_only {
        LocalOnly
    } else {
        Review
    }
}

pub(crate) fn cloud_review_summary(report: &model::CloudReport) -> Option<String> {
    if !report.errors.is_empty() {
        if !report.review_changed { return None; }
        return report.errors.iter().find(|(_, reason)| !reason.trim().is_empty())
            .map(|(_, reason)| i18n::tr_dyn(reason));
    }
    if report.conflicts.is_empty() { return None; }
    Some(match cloud_review_evidence(report) {
        CloudReviewEvidence::AllNewer =>
            t!("Cloud timestamps are newer. Review {n} saves before syncing.", n = report.conflicts.len()),
        CloudReviewEvidence::LocalOnly =>
            t!("Some saves exist only on this device. Verify the account before uploading.").to_string(),
        CloudReviewEvidence::Review =>
            t!("Review {n} saves before syncing.", n = report.conflicts.len()),
    })
}

#[test]
fn pending_cloud_notices_do_not_claim_ownership_or_success() {
    use model::{CloudConflict, CloudFile, CloudReport};
    let mut r = CloudReport::default();
    let notice = |r: &CloudReport| cloud_notice(true, false, true, Some(r)).unwrap();
    let queued = notice(&r);
    assert!(cloud_notice(true, false, false, Some(&r)).is_none());
    assert_eq!(cloud_notice(true, false, true, None).unwrap(), queued);
    assert_ne!(cloud_notice(false, false, true, Some(&r)).unwrap(), queued);
    assert_ne!(cloud_notice(true, true, true, Some(&r)).unwrap(), queued);
    r.uploaded = 1;
    assert_eq!(notice(&r), queued);
    r.errors.push((String::new(), String::new()));
    assert!(cloud_notice(true, false, false, Some(&r)).is_some());
    let failed = notice(&r);
    r.review_changed = true;
    assert_eq!(notice(&r), failed);
    r.review_changed = false;
    assert_ne!(failed, queued);
    r.errors.clear();
    r.conflicts.push(CloudConflict { name: "slot".into(), ..Default::default() });
    assert_eq!(notice(&r), failed);
    r.review = Some(std::sync::Arc::new(()));
    let local = notice(&r);
    assert_ne!(local, failed);
    r.files.push(CloudFile { name: "slot".into(), ..Default::default() });
    r.cloud_files = 1;
    assert_ne!(notice(&r), local);
}

#[test]
fn newer_cloud_notice_requires_complete_comparable_conflicts() {
    let mut r = model::CloudReport::default();
    r.review = Some(std::sync::Arc::new(()));
    r.conflicts.push(model::CloudConflict { name: "slot".into(), local_time: 10, cloud_time: 20,
        local_size: 4, cloud_size: 8 });
    r.files.push(model::CloudFile { name: "slot".into(), time: 20, size: 8, size_reported: true, ..Default::default() });
    r.cloud_files = 1;
    let newer = t!("Cloud timestamps are newer. Review {n} saves before syncing.", n = 1);
    let notice = |r: &model::CloudReport| cloud_notice(true, false, true, Some(r)).unwrap();
    assert_eq!(notice(&r), newer);
    assert_ne!(cloud_notice(false, false, true, Some(&r)).unwrap(), newer);
    let generic = t!("Review {n} saves before syncing.", n = 1);
    r.review_changed = true;
    assert_eq!(notice(&r), generic);
    r.review_changed = false;
    for local_time in [0, 20, 30] {
        r.conflicts[0].local_time = local_time;
        assert_eq!(notice(&r), generic);
    }
    r.conflicts[0].local_time = 10;
    let exact = r.clone();
    r.files.clear();
    assert_eq!(notice(&r), generic, "missing page cannot claim newer or local-only");
    assert!(!can_restore_cloud(&r));

    // A same-name listed object must be the version being described. Merely
    // having a copy (restore eligible) is not version/size evidence.
    for time in [0, 19, 21] {
        let mut wrong = exact.clone();
        wrong.files[0].time = time;
        assert!(can_restore_cloud(&wrong));
        assert_eq!(notice(&wrong), generic);
    }
    for size in [0, 7, 9] {
        let mut wrong = exact.clone();
        wrong.files[0].size = size;
        assert!(can_restore_cloud(&wrong));
        assert_eq!(notice(&wrong), generic);
    }
    let mut unknown = exact.clone();
    unknown.files[0].size_reported = false;
    assert_eq!(notice(&unknown), generic, "legacy positive size is not raw size evidence");
    let mut zero = exact.clone();
    zero.conflicts[0].cloud_size = 0;
    zero.files[0].size = 0;
    assert_eq!(notice(&zero), newer, "reported zero is a real size");
    zero.files[0].size_reported = false;
    assert_eq!(notice(&zero), generic, "unreported defaults must not match");

    let mut incomplete = exact.clone();
    incomplete.cloud_files = 2;
    assert_eq!(notice(&incomplete), generic, "missing page despite exact listed conflict");
    let mut duplicate_file = exact.clone();
    duplicate_file.files.push(exact.files[0].clone());
    duplicate_file.cloud_files = 2;
    assert_eq!(notice(&duplicate_file), generic, "two equal same-name copies are ambiguous");
    duplicate_file.files[1].time += 1;
    assert_eq!(notice(&duplicate_file), generic, "two distinct same-name versions also ambiguous");
    assert!(can_restore_cloud(&duplicate_file));

    let mut duplicate_conflict = exact.clone();
    duplicate_conflict.conflicts.push(exact.conflicts[0].clone());
    assert_eq!(notice(&duplicate_conflict), t!("Review {n} saves before syncing.", n = 2));
    for name in ["", "   ", "Slot", "slot "] {
        let mut unbound = exact.clone();
        unbound.files[0].name = name.into();
        assert_eq!(notice(&unbound), generic, "names must be exact and nonempty");
    }
    let mut blank_conflict = exact.clone();
    blank_conflict.conflicts[0].name.clear();
    assert_eq!(notice(&blank_conflict), generic);

    let mut many = exact.clone();
    many.files.push(model::CloudFile { name: "other".into(), time: 30, size: 5, size_reported: true, ..Default::default() });
    many.cloud_files = 2;
    many.conflicts.push(model::CloudConflict { name: "other".into(), local_time: 20, cloud_time: 30,
        local_size: 3, cloud_size: 5 });
    let newer_two = t!("Cloud timestamps are newer. Review {n} saves before syncing.", n = 2);
    let generic_two = t!("Review {n} saves before syncing.", n = 2);
    assert_eq!(notice(&many), newer_two);
    many.files.reverse();
    many.conflicts.reverse();
    assert_eq!(notice(&many), newer_two, "independent list order");
    many.files.retain(|f| f.name != "other");
    many.cloud_files = 1;
    assert!(can_restore_cloud(&many), "partial restore remains eligible");
    assert_eq!(notice(&many), generic_two, "a conflict missing from a complete list is still ambiguous");
    assert_eq!(partition_conflicts(&many), (vec!["slot".into()], vec!["other".into()]));

    let mut older = exact.clone();
    older.conflicts.push(model::CloudConflict { name: "other".into(), local_time: 20, cloud_time: 10,
        local_size: 3, cloud_size: 5 });
    older.files.push(model::CloudFile { name: "other".into(), time: 10, size: 5, size_reported: true, ..Default::default() });
    older.cloud_files = 2;
    assert_eq!(notice(&older), generic_two, "not every conflict is newer");
}

#[test]
fn w52_cloud_newer_evidence_distinguishes_local_only_from_missing_listing() {
    use model::{CloudConflict, CloudFile, CloudReport};
    let mut report = CloudReport::default();
    assert_eq!(cloud_review_summary(&report), None);
    report.review = Some(std::sync::Arc::new(()));
    report.conflicts.push(CloudConflict { name: "local-only.sav".into(), local_time: 9,
        local_size: 4, ..Default::default() });
    let local_only = t!("Some saves exist only on this device. Verify the account before uploading.");
    let generic = t!("Review {n} saves before syncing.", n = 1);
    assert_eq!(cloud_review_summary(&report).as_deref(), Some(local_only));
    assert!(!can_restore_cloud(&report));
    report.cloud_files = 1;
    assert_eq!(cloud_review_summary(&report), Some(generic.clone()), "missing page is not negative proof");
    report.cloud_files = 0;
    report.conflicts[0].cloud_time = 20;
    assert_eq!(cloud_review_summary(&report), Some(generic.clone()), "claimed version has no listed row");
    report.conflicts[0].cloud_time = 0;
    report.review_changed = true;
    assert_eq!(cloud_review_summary(&report), Some(generic.clone()));
    report.review_changed = false;
    report.review = None;
    assert_eq!(cloud_review_summary(&report), Some(generic));
    report.review = Some(std::sync::Arc::new(()));
    // An unrelated cloud row is not a copy of this local-only conflict.
    report.files.push(CloudFile { name: "unrelated".into(), ..Default::default() });
    report.cloud_files = 1;
    assert_eq!(cloud_review_summary(&report).as_deref(), Some(local_only));
}

#[test]
fn pending_cloud_exit_and_account_events() {
    use client::{Event, State};
    let mut state = State::default();
    let login = |steam_id| Event::LoggedIn { steam_id, account: "fixture".into() };
    let status = |s: &State| cloud_notice(true, s.cloud_syncing.contains(&7), s.cloud_pending.contains(&7), s.cloud.get(&7));
    state.apply(&login(1));
    state.apply(&Event::CloudSkipped { app_id: 7 });
    assert!(status(&state).is_none());
    state.apply(&Event::CloudPending(vec![7, 8]));
    state.apply(&Event::GameStopped { app_id: 7 });
    let waiting = status(&state).unwrap();
    state.apply(&Event::CloudSyncing { app_id: 7 });
    assert_ne!(status(&state).unwrap(), waiting);
    state.apply(&Event::CloudReport {
        report: model::CloudReport { app_id: 7, errors: vec![(String::new(), "failure".into())], ..Default::default() },
        held_launch: None,
    });
    let failure = status(&state).unwrap();
    assert_ne!(failure, waiting);
    assert_eq!(failure, t!("Saves pending. Verification failed. Refresh cloud files."));
    let failed_readout = state.cloud_readout_stamp(7).unwrap();
    let recovered = Event::CloudReport {
        report: model::CloudReport { app_id: 7, ..Default::default() }, held_launch: None,
    };
    // An unpaired result is stale: it must not clear a current failure.
    state.apply(&recovered);
    assert_eq!(status(&state).unwrap(), failure);
    assert_eq!(state.cloud_readout_stamp(7), Some(failed_readout));
    // A new explicitly started verification can recover the pending notice.
    state.apply(&Event::CloudSyncing { app_id: 7 });
    assert_eq!(status(&state).unwrap(), t!("Syncing…"));
    state.apply(&recovered);
    assert_ne!(state.cloud_readout_stamp(7), Some(failed_readout));
    assert_eq!(status(&state).unwrap(), waiting);
    state.apply(&Event::CloudPending(vec![8]));
    assert!(status(&state).is_none());
    assert!(state.cloud_pending.contains(&8));
    state.apply(&login(2));
    assert!(state.cloud_pending.is_empty() && state.cloud.is_empty());
}

#[test]
fn cloud_ownership_offers_restore_when_any_conflict_has_remote_copy() {
    use model::{CloudConflict, CloudFile, CloudReport};
    let mut r = CloudReport::default();
    assert!(!can_restore_cloud(&r));
    for name in ["a", "b"] {
        r.conflicts.push(CloudConflict { name: name.into(), ..Default::default() });
    }
    // Pure local-only conflicts: no remote copy -> cannot restore cloud.
    assert!(!can_restore_cloud(&r));
    assert_eq!(partition_conflicts(&r), (Vec::<String>::new(), vec!["a".into(), "b".into()]));

    // Mixed dual-sided conflict ("a") + local-only Auto-Cloud file ("b") -> restore enabled.
    r.files.push(CloudFile { name: "a".into(), ..Default::default() });
    assert!(can_restore_cloud(&r));
    assert_eq!(partition_conflicts(&r), (vec!["a".into()], vec!["b".into()]));

    // All conflicts have remote copies -> restore enabled.
    r.files.push(CloudFile { name: "b".into(), ..Default::default() });
    assert!(can_restore_cloud(&r));
    assert_eq!(partition_conflicts(&r), (vec!["a".into(), "b".into()], Vec::<String>::new()));

    // Empty conflict name invalidates restore even when another conflict is remote.
    let mut empty_name = r.clone();
    empty_name.conflicts[0].name.clear();
    assert!(!can_restore_cloud(&empty_name));

    // Non-empty errors block restore.
    r.errors.push((String::new(), String::new()));
    assert!(!can_restore_cloud(&r));
}

/// Draw a small "cloud upload waiting" mark on a game page's play bar.
pub fn cloud_pending(ui: &mut Ui, t: &Theme, state: &client::State, app_id: model::AppId) {
    if !current_pending(state).is_some_and(|(_, apps)| app_id != 0 && apps.contains(&app_id)) {
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::CLOUD_CHECK, w::font(16.0), t.away);
    if resp.hovered() {
        resp.on_hover_text(t!("Saves pending. Open this game’s Cloud saves in Properties."));
    }
}

#[cfg(test)]
mod offline_hygiene_tests {
    use super::*;

    #[test]
    fn badge_repaint_delay_gates_idle_and_minimized_states() {
        assert_eq!(badge_repaint_delay(Link::Online, false), None);
        assert_eq!(badge_repaint_delay(Link::Offline, false), None);
        assert_eq!(
            badge_repaint_delay(Link::Reconnecting { attempt: 1, retry_in: 0 }, false),
            None
        );
        assert_eq!(
            badge_repaint_delay(Link::Reconnecting { attempt: 2, retry_in: 5 }, true),
            None
        );
        assert_eq!(
            badge_repaint_delay(Link::Reconnecting { attempt: 2, retry_in: 5 }, false),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn badge_tooltip_borrows_static_strings_and_formats_countdown() {
        assert!(matches!(badge_tooltip(Link::Offline), Cow::Borrowed(s) if !s.is_empty()));
        assert!(matches!(
            badge_tooltip(Link::Reconnecting { attempt: 1, retry_in: 0 }),
            Cow::Borrowed(s) if !s.is_empty()
        ));
        let countdown = badge_tooltip(Link::Reconnecting { attempt: 2, retry_in: 7 });
        assert!(matches!(countdown, Cow::Owned(_)));
        assert!(countdown.contains('7'));
    }

    #[test]
    fn w45_link_notice_retires_opposite_feedback_but_not_local_or_chat_feedback() {
        let retry = |retry_in| Link::Reconnecting { attempt: 1, retry_in };
        assert_eq!(link_feedback(Link::Online, retry(6), false), None);
        assert_eq!(link_feedback(Link::Online, retry(6), true), Some(LinkFeedback::Lost));
        assert!(!link_kind_changed(retry(6), retry(5)));
        assert_eq!(link_feedback(retry(6), retry(5), true), None);
        assert!(link_kind_changed(retry(5), Link::Online));
        assert_eq!(link_feedback(retry(5), Link::Online, true), Some(LinkFeedback::Restored));
        assert_eq!(link_feedback(Link::Online, Link::Offline, true), None);

        // Check exact pairs independently of the language when the newest event is handled.
        let (lost_title, lost_body) = LinkFeedback::Lost.labels(i18n::Lang::Russian);
        let (restored_title, restored_body) = LinkFeedback::Restored.labels(i18n::Lang::Spanish);
        let (offline_title, offline_body) = LinkFeedback::OfflineObserved.labels(i18n::Lang::Spanish);
        let mut toasts = vec![
            crate::app::Toast::feedback_for_test(lost_title, lost_body, 5.0),
            crate::app::Toast::feedback_for_test(restored_title, restored_body, 6.0),
            crate::app::Toast::feedback_for_test(offline_title, offline_body, 6.0),
            crate::app::Toast::feedback_for_test(lost_title, "local receipt", 6.0),
            crate::app::Toast::chat_for_test(lost_title, lost_body, 6.0),
        ];
        retire_link_feedback_for(&mut toasts, &[LinkFeedback::OfflineObserved]);
        assert_eq!(toasts.len(), 4, "a transport-only change does not retire Lost/Restored");
        retire_link_feedback(&mut toasts);
        assert_eq!(toasts.len(), 2);
        assert_eq!(toasts[0].body, "local receipt");
        assert!(!toasts[1].is_feedback());
    }

    #[test]
    fn w45_offline_readout_needs_current_session_and_clears_on_recovery_or_switch() {
        use SteamSurfaceStatus::*;
        let mut state = client::State::default();
        let mut form = LoginForm::default();
        let status = |state: &client::State, form: &LoginForm| {
            SteamSurfaceStatus::from_state(state, form, false)
        };
        assert_eq!(state.link, Link::Online);
        assert_eq!(status(&state, &form), NotConnected);
        state.apply(&Event::Connecting);
        assert_eq!(status(&state, &form), Connecting);
        form.loading_offline = true;
        assert_eq!(status(&state, &form), NotConnected);
        form.loading_offline = false;
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert_eq!(status(&state, &form), Online);
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(status(&state, &form), OfflineMode);
        let retry = Link::Reconnecting { attempt: 2, retry_in: 3 };
        state.apply(&Event::Link(retry));
        assert_eq!(status(&state, &form), Reconnecting);
        assert_ne!(OfflineMode.download_notice(), Reconnecting.download_notice());
        form.signing_in = Some("new-fixture".into());
        assert_eq!(status(&state, &form), Connecting);
        form.signing_in = None;
        state.apply(&Event::Link(Link::Online));
        assert_eq!(status(&state, &form), Online);
        assert_eq!(status(&state, &form).download_notice(), None);
        state.apply(&Event::LoggedOut { reason: "fixture".into() });
        state.apply(&Event::Link(retry));
        assert_eq!(status(&state, &form), NotConnected);
        assert!(!status(&state, &form).offline_controls());
    }

    #[test]
    fn offline_notices_and_playtime_tooltips_are_localized_and_bounded() {
        assert_eq!(default_connection_choice(), ConnectionChoice::Back);
        assert_eq!(friends_offline_notice_text(Link::Online), None);
        assert!(friends_offline_notice_text(Link::Offline).is_some());
        assert!(friends_offline_notice_text(Link::Reconnecting { attempt: 1, retry_in: 3 }).is_some());
        assert_eq!(SteamSurfaceStatus::Online.download_notice(), None);
        assert!(SteamSurfaceStatus::OfflineMode.download_notice().is_some());
        assert!(SteamSurfaceStatus::Reconnecting.download_notice().is_some());

        assert_eq!(offline_playtime_tooltip(59, 0, true), None);
        assert_eq!(offline_playtime_tooltip(120, 30, true), None);
        assert_eq!(offline_playtime_tooltip(120, 120, false), None);
        let unsent = offline_playtime_tooltip(180, 120, true).expect("unsent tooltip");
        let sent = offline_playtime_tooltip(180, 0, true).expect("sent tooltip");
        assert!(!unsent.is_empty() && !sent.is_empty() && unsent != sent);

        assert_eq!(clamp_finite_space(f32::NAN), 0.0);
        assert_eq!(clamp_finite_space(f32::NEG_INFINITY), 0.0);
        assert_eq!(clamp_finite_space(-12.0), 0.0);
        assert_eq!(clamp_finite_space(24.5), 24.5);
    }

    #[test]
    fn w52_m27v_network_resume_before_steam_login_keeps_topbar_offline_and_play_status_accurate() {
        use SteamSurfaceStatus::*;
        let mut state = client::State::default();
        let mut form = LoginForm::default();

        // Network recovered (Link::Online), but Steam is not yet logged in.
        state.apply(&Event::Link(Link::Online));
        assert_eq!(SteamSurfaceStatus::from_state(&state, &form, false), NotConnected);
        assert!(!SteamSurfaceStatus::from_state(&state, &form, false).offline_controls());
        assert_eq!(link_ui_scope_for(&state, &form, 1, false, false), None);
        assert_eq!(link_feedback(Link::Reconnecting { attempt: 1, retry_in: 3 }, Link::Online, false), None);
        assert_eq!(link_feedback(Link::Offline, Link::Online, false), None);
        assert_eq!(offline_preference_for_event(&state, &form, &Event::Link(Link::Online)), None);
        assert_eq!(blocked_play_access(&state, 440), BlockedPlayAccess::Unconfirmed);
        assert_eq!(blocked_play_access_label(&state, 440), t!("Access unconfirmed"));

        // Connection error without offline cache: network recovery updates the
        // recovery label to "Back online", while offline start still stays blocked.
        let card = ConnectionError { account: "alice".into(), message: "io: timeout".into(), offline_ready: false };
        form.saved_focus = Some(7);
        form.sign_in_notice = sign_in_notice_after(&state, &form, &Event::ConnectionError {
            account: card.account.clone(), message: card.message.clone(), offline_ready: false,
        });
        form.finish_failed_recovery(card.clone());
        let visit = form.connection_visit().unwrap();
        assert_eq!(connection_recovery_label(&form, true), SignInNotice::Interrupted.label());
        form.sign_in_notice = sign_in_notice_after(&state, &form, &Event::Link(Link::Online));
        assert_eq!(connection_recovery_label(&form, true), SignInNotice::Restored.label());
        assert!(!resolve_connection(&mut form, &card, visit, ConnectionChoice::Offline, Some(7),
            |_, _| true, |_| panic!("offline start without cache must not send")));
        assert_eq!(SteamSurfaceStatus::from_state(&state, &form, false), NotConnected);

        // Explicit offline-unavailable failure is not erased by a bare Link::Online.
        form.sign_in_notice = Some(SignInNotice::OfflineUnavailable);
        assert_eq!(sign_in_notice_after(&state, &form, &Event::Link(Link::Online)),
            Some(SignInNotice::OfflineUnavailable));

        // While connecting, top bar still shows no offline badge and no GoOnline scope.
        state.apply(&Event::Connecting);
        assert_eq!(SteamSurfaceStatus::from_state(&state, &form, false), Connecting);
        assert!(!SteamSurfaceStatus::from_state(&state, &form, false).offline_controls());
        assert_eq!(link_ui_scope_for(&state, &form, 1, false, false), None);
        assert_eq!(blocked_play_access(&state, 440), BlockedPlayAccess::Unconfirmed);
    }

    #[test]
    fn w52_m27v_relogin_retires_delayed_offline_errors_and_account_switch_retires_buttons() {
        let mut state = client::State::default();
        let mut form = LoginForm::default();
        form.sign_in_notice = Some(SignInNotice::OfflineUnavailable);

        // Re-login online clears prior offline notice; delayed ConnectionError,
        // LoginFailed, or CloudSkipped receipts must not re-show old offline errors.
        let login_alice = Event::LoggedIn { steam_id: 7, account: "alice".into() };
        form.sign_in_notice = sign_in_notice_after(&state, &form, &login_alice);
        assert_eq!(form.sign_in_notice, None);
        state.apply(&login_alice);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 2 });
        state.apply(&Event::Link(Link::Online));
        let online_turn = client::LaunchScope {
            owner: 7, login_epoch: 2, app_id: 440, turn: 1, phase: client::LaunchPhase::Prepare,
        };
        state.apply(&Event::LaunchScoped { scope: online_turn, outcome: client::LaunchOutcome::Begun });
        state.apply(&Event::GameLaunching { app_id: 440 });

        let delayed_conn_err = Event::ConnectionError {
            account: "alice".into(), message: "old offline error".into(), offline_ready: true,
        };
        let delayed_offline_fail = Event::LoginFailed(
            client::offline::OfflineUnavailable::NoCachedAccount.reason().into(),
        );
        assert_eq!(sign_in_notice_after(&state, &form, &delayed_conn_err), None);
        assert_eq!(sign_in_notice_after(&state, &form, &delayed_offline_fail), None);
        assert!(!should_toast_cloud_skipped(&state, 440));

        // Disconnect retires the online launch. A late skip for that same
        // AppID must not revive it or announce a launch the user didn't start.
        state.apply(&Event::Link(Link::Offline));
        assert!(!should_toast_cloud_skipped(&state, 440));

        // The offline actor publishes LoggedIn then a new LaunchEpoch. Real
        // Play sends Begun and GameLaunching before the optional CloudSkipped.
        state.apply(&login_alice);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&Event::LaunchScoped { scope: online_turn, outcome: client::LaunchOutcome::Begun });
        assert!(!should_toast_cloud_skipped(&state, 440));
        let offline_turn = client::LaunchScope { login_epoch: 3, turn: 2, ..online_turn };
        state.apply(&Event::LaunchScoped { scope: offline_turn, outcome: client::LaunchOutcome::Begun });
        state.apply(&Event::GameLaunching { app_id: 440 });
        assert!(should_toast_cloud_skipped(&state, 440));
        assert!(!should_toast_cloud_skipped(&state, 570));
        assert!(!should_toast_cloud_skipped(&state, 0));
        state.apply(&Event::LaunchScoped { scope: offline_turn, outcome: client::LaunchOutcome::Cancelled });
        assert!(!should_toast_cloud_skipped(&state, 440));

        // Cancelling a sign-in also ignores delayed ConnectionError.
        let logged_out = client::State::default();
        let mut cancelling = LoginForm::default();
        cancelling.cancelling = true;
        assert_eq!(sign_in_notice_after(&logged_out, &cancelling, &delayed_conn_err), None);

        // Switching accounts or entering a transition must not inherit old link buttons.
        let alice_scope = link_ui_scope_for(&state, &form, 1, false, false).expect("alice offline scope");
        form.loading_offline = true;
        assert_eq!(link_ui_scope_for(&state, &form, 1, false, false), None);
        form.loading_offline = false;
        form.signing_in = Some("bob".into());
        assert_eq!(link_ui_scope_for(&state, &form, 1, false, false), None);
        form.signing_in = None;
        assert_eq!(link_ui_scope_for(&state, &form, 1, false, true), None);

        state.apply(&Event::LoggedIn { steam_id: 8, account: "bob".into() });
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 4 });
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::LaunchScoped { scope: offline_turn, outcome: client::LaunchOutcome::Begun });
        assert!(!should_toast_cloud_skipped(&state, 440));
        let bob_scope = link_ui_scope_for(&state, &form, 2, false, false).expect("bob offline scope");
        assert_ne!(bob_scope, alice_scope);

        // Recovery card buttons cannot be inherited when the saved account changes.
        let mut recovery = LoginForm::default();
        recovery.saved_focus = Some(7);
        let card = ConnectionError { account: "alice".into(), message: "io: offline".into(), offline_ready: true };
        recovery.finish_failed_recovery(card.clone());
        let visit = recovery.connection_visit().unwrap();
        assert_eq!(connection_recovery_label(&recovery, false), RecoveryNotice::AccountChanged.label());
        assert!(!resolve_connection(&mut recovery, &card, visit, ConnectionChoice::Retry, None,
            |_, _| true, |_| panic!("switched account must not inherit retry button")));
        assert_eq!(recovery.recovery_notice, Some(RecoveryNotice::AccountChanged));
    }
}
