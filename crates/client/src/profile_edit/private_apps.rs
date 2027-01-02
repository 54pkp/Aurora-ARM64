//! Account-scoped per-game Steam privacy over the authenticated CM connection.
//! This is not profile-wide privacy, nor the local Aurora private-library flag.
use std::collections::BTreeSet;
use std::future::Future;

use model::{AppId, OwnedApp, SteamId};
use net::{Connection, Packet, emsg, eresult};
use prost::Message;
use proto::CMsgProtoBufHeader;

const GET_METHOD: &str = "AccountPrivateApps.GetPrivateAppList#1";
const TOGGLE_METHOD: &str = "AccountPrivateApps.ToggleAppPrivacy#1";
const CHANGED_METHOD: &str = "AccountPrivateAppsClient.NotifyPrivateAppListChanged#1";
// This account-wide list is only used to project the explicitly selected IDs.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct PrivateAppScope {
    owner: SteamId,
    login_epoch: u64,
    connection_generation: u64,
    ownership_revision: u64,
    app_id: AppId,
    ids: Vec<AppId>,
}

impl PrivateAppScope {
    /// The caller is the authenticated session's current ownership authority:
    /// pass one proven Steam game and its exact, proven owned DLC selection,
    /// never all catalog DLC, a shortcut ID, or an inferred parent/child set.
    pub fn from_owned_selection(
        owner: SteamId,
        login_epoch: u64,
        connection_generation: u64,
        ownership_revision: u64,
        app_id: AppId,
        owned_dlc: &[AppId],
    ) -> Result<Self, PrivateAppError> {
        let valid_id = |id: AppId| id != 0 && i32::try_from(id).is_ok();
        if owner == 0
            || login_epoch == 0
            || connection_generation == 0
            || ownership_revision == 0
            || !valid_id(app_id)
            || owned_dlc.iter().any(|&id| !valid_id(id) || id == app_id)
        {
            return Err(PrivateAppError::InvalidScope);
        }
        let mut ids = owned_dlc.to_vec();
        ids.sort_unstable();
        if ids.windows(2).any(|ids| ids[0] == ids[1]) {
            return Err(PrivateAppError::InvalidScope);
        }
        ids.insert(0, app_id);
        Ok(Self {
            owner,
            login_epoch,
            connection_generation,
            ownership_revision,
            app_id,
            ids,
        })
    }

    pub fn owner(&self) -> SteamId {
        self.owner
    }
    pub fn app_id(&self) -> AppId {
        self.app_id
    }

    pub(crate) fn login_epoch(&self) -> u64 { self.login_epoch }

    pub fn app_ids(&self) -> &[AppId] {
        &self.ids
    }
}

/// Exact current personal-catalogue selection, not a general library or
/// install proof. This is deliberately not a public authorization token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PrivateAppSelection {
    owner: SteamId,
    login_epoch: u64,
    ownership_revision: u64,
    app_id: AppId,
    owned_dlc: Vec<AppId>,
}

impl PrivateAppSelection {
    pub(crate) fn from_catalog<'a>(
        owner: SteamId, login_epoch: u64, ownership_revision: u64, app_id: AppId,
        personal: &BTreeSet<AppId>, mut app: impl FnMut(AppId) -> Option<&'a OwnedApp>,
    ) -> Option<Self> {
        if owner == 0 || login_epoch == 0 || ownership_revision == 0
            || app_id == 0 || i32::try_from(app_id).is_err() || !personal.contains(&app_id)
        { return None; }
        let game = app(app_id)?;
        if game.app_id != app_id || !game.kind.eq_ignore_ascii_case("game") || game.parent.is_some() {
            return None;
        }
        let mut owned_dlc = Vec::new();
        // Only personal membership with an actual PICS child row can join
        // this selection; a family/borrowed/catalog-only DLC is not ours.
        for &id in personal {
            let row = app(id)?;
            if id == 0 || row.app_id != id { return None; }
            if row.parent == Some(app_id) && row.kind.eq_ignore_ascii_case("dlc") {
                if id == app_id || i32::try_from(id).is_err() { return None; }
                owned_dlc.push(id);
            }
        }
        // A personally owned DLC named by this game's depot but with a
        // missing/conflicting child proof cannot silently become a smaller
        // "exact" selection. Never infer the relationship from the depot.
        if game.depots.iter().filter_map(|d| d.dlc_app).any(|id|
            personal.contains(&id) && !owned_dlc.contains(&id)) { return None; }
        Some(Self { owner, login_epoch, ownership_revision, app_id, owned_dlc })
    }

    pub(crate) fn app_id(&self) -> AppId { self.app_id }

    pub(crate) fn scope(&self, connection_generation: u64) -> Option<PrivateAppScope> {
        PrivateAppScope::from_owned_selection(self.owner, self.login_epoch,
            connection_generation, self.ownership_revision, self.app_id, &self.owned_dlc).ok()
    }

    pub(crate) fn matches(&self, scope: &PrivateAppScope) -> bool {
        self.owner == scope.owner && self.login_epoch == scope.login_epoch
            && self.ownership_revision == scope.ownership_revision
            && self.app_id == scope.app_id && scope.ids.first() == Some(&self.app_id)
            && scope.ids.get(1..) == Some(self.owned_dlc.as_slice())
    }
}

#[derive(Clone)]
pub struct PrivateAppSnapshot {
    scope: PrivateAppScope,
    marked: BTreeSet<AppId>,
}

impl PrivateAppSnapshot {
    pub fn scope(&self) -> &PrivateAppScope {
        &self.scope
    }

    /// A known absence is false only for an ID in this authoritative scope.
    pub fn is_private(&self, id: AppId) -> Option<bool> {
        self.scope
            .ids
            .contains(&id)
            .then(|| self.marked.contains(&id))
    }

    /// Consume a scoped read after an explicit confirmation. This is a desired
    /// value, not a blind inversion, so a retry cannot invert the new value.
    pub fn confirm_change(self, private: bool) -> ConfirmedPrivateAppChange {
        ConfirmedPrivateAppChange {
            scope: self.scope,
            dlc: None,
            private,
        }
    }

    pub(crate) fn confirm_dlc_change(self, id: AppId, private: bool) -> Option<ConfirmedPrivateAppChange> {
        if id == self.scope.app_id || self.is_private(id) != Some(!private) { return None; }
        Some(ConfirmedPrivateAppChange {
            scope: self.scope, dlc: Some((id, self.marked)), private,
        })
    }
}

pub struct ConfirmedPrivateAppChange {
    // The authority always covers the entire current personal selection. A row
    // additionally retains the non-target states for the authoritative readback.
    scope: PrivateAppScope,
    dlc: Option<(AppId, BTreeSet<AppId>)>,
    private: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PrivateAppError {
    #[error("No exact owned Steam app and DLC selection")]
    InvalidScope,
    #[error("The private-app scope changed or was cancelled")]
    ScopeChanged,
    #[error("Private apps require an authenticated online Steam connection")]
    Offline,
    #[error("The private-app response belongs to another account")]
    WrongOwner,
    #[error("The Steam private-app request timed out")]
    Timeout,
    #[error("The Steam private-app request was interrupted")]
    Transport,
    #[error("Steam returned no authoritative private-app list")]
    MissingList,
    #[error("Invalid Steam private-app response")]
    Malformed,
    #[error("Steam rejected the private-app request (result {0})")]
    Rejected(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PrivateAppChangeError {
    #[error("Private-app change was not issued: {0}")]
    NotIssued(PrivateAppError),
    #[error("No successful acknowledgement for the private-app change: {0}")]
    ToggleUnconfirmed(PrivateAppError),
    #[error("Private-app update acknowledged without a verified readback: {0}")]
    ReadbackUnconfirmed(PrivateAppError),
    #[error("Steam readback did not match the requested state for every selected app and DLC")]
    ReadbackMismatch,
}

#[derive(Clone, PartialEq, Message)]
struct GetPrivateAppListRequest {}

#[derive(Clone, PartialEq, Message)]
struct ToggleAppPrivacyRequest {
    // The observed writer emits unpacked int32; protobuf also reads packed int32.
    #[prost(int32, repeated, packed = "false", tag = "1")]
    app_ids: Vec<i32>,
    #[prost(bool, optional, tag = "2")]
    private: Option<bool>,
}

impl ToggleAppPrivacyRequest {
    fn for_scope(scope: &PrivateAppScope, private: bool) -> Self {
        Self {
            app_ids: scope.ids.iter().map(|&id| id as i32).collect(),
            // Some(false) serializes the explicit request to remove the flag.
            private: Some(private),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
struct ToggleAppPrivacyResponse {}

#[derive(Clone, PartialEq, Message)]
struct PrivateAppList {
    #[prost(int32, repeated, packed = "false", tag = "1")]
    app_ids: Vec<i32>,
}

// Same payload layout in the Get reply and the list-changed notification.
#[derive(Clone, PartialEq, Message)]
struct PrivateAppListPayload {
    #[prost(message, optional, tag = "1")]
    private_apps: Option<PrivateAppList>,
}

fn check_owner(packet: &Packet, owner: SteamId) -> Result<(), PrivateAppError> {
    if packet
        .header
        .steamid
        .is_some_and(|id| id != 0 && id != owner)
    {
        return Err(PrivateAppError::WrongOwner);
    }
    Ok(())
}

fn check_scope(
    conn: &Connection,
    scope: &PrivateAppScope,
    still_current: &impl Fn(&PrivateAppScope) -> bool,
) -> Result<(), PrivateAppError> {
    if !still_current(scope) {
        return Err(PrivateAppError::ScopeChanged);
    }
    if conn.is_closed() || !conn.is_logged_on() {
        return Err(PrivateAppError::Offline);
    }
    if conn.steam_id() != scope.owner {
        return Err(PrivateAppError::WrongOwner);
    }
    Ok(())
}

fn decode_reply<T: Message + Default>(
    packet: &Packet,
    owner: SteamId,
    method: &str,
) -> Result<T, PrivateAppError> {
    if packet.emsg != emsg::SERVICE_METHOD_RESPONSE
        || packet
            .header
            .target_job_name
            .as_deref()
            .is_some_and(|name| !name.is_empty() && name != method)
        || packet.body.len() > MAX_RESPONSE_BYTES
    {
        return Err(PrivateAppError::Malformed);
    }
    check_owner(packet, owner)?;
    match packet.header.eresult {
        Some(eresult::OK) => packet.body().map_err(|_| PrivateAppError::Malformed),
        Some(code) => Err(PrivateAppError::Rejected(code)),
        None => Err(PrivateAppError::Malformed),
    }
}

async fn rpc<Req: Message, Res: Message + Default>(
    conn: &Connection,
    owner: SteamId,
    method: &str,
    request: &Req,
) -> Result<Res, PrivateAppError> {
    let header = CMsgProtoBufHeader {
        steamid: Some(owner),
        target_job_name: Some(method.into()),
        ..Default::default()
    };
    // Existing job matching and timeout. Never choose the non-authenticated
    // unified message, even if the connection loses its login during issuance.
    let packet = conn
        .request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, request)
        .await
        .map_err(|err| match err {
            net::Error::Timeout => PrivateAppError::Timeout,
            _ => PrivateAppError::Transport,
        })?;
    decode_reply(&packet, owner, method)
}

fn checked_ids(payload: PrivateAppListPayload) -> Result<Vec<i32>, PrivateAppError> {
    let list = payload.private_apps.ok_or(PrivateAppError::MissingList)?;
    if list.app_ids.iter().any(|&id| id <= 0) {
        return Err(PrivateAppError::Malformed);
    }
    Ok(list.app_ids)
}

fn snapshot(
    scope: PrivateAppScope,
    payload: PrivateAppListPayload,
) -> Result<PrivateAppSnapshot, PrivateAppError> {
    let account_ids: BTreeSet<i32> = checked_ids(payload)?.into_iter().collect();
    let marked = scope
        .ids
        .iter()
        .copied()
        .filter(|&id| account_ids.contains(&(id as i32)))
        .collect();
    Ok(PrivateAppSnapshot { scope, marked })
}

/// Fetch afresh. The live actor guard must compare the exact owner/login epoch/
/// connection generation/ownership revision plus IDs and retire cancelled work.
/// Re-check the scope at later consumption; this observation is not an auth token.
pub async fn read(
    conn: &Connection,
    scope: PrivateAppScope,
    still_current: impl Fn(&PrivateAppScope) -> bool,
) -> Result<PrivateAppSnapshot, PrivateAppError> {
    check_scope(conn, &scope, &still_current)?;
    let result = rpc(conn, scope.owner, GET_METHOD, &GetPrivateAppListRequest {}).await;
    check_scope(conn, &scope, &still_current)?;
    snapshot(scope, result?)
}

async fn change_once<T, R>(
    scope: &PrivateAppScope,
    private: bool,
    dlc: Option<&(AppId, BTreeSet<AppId>)>,
    check: impl Fn() -> Result<(), PrivateAppError>,
    toggle: impl FnOnce(ToggleAppPrivacyRequest) -> T,
    readback: impl FnOnce() -> R,
) -> Result<PrivateAppSnapshot, PrivateAppChangeError>
where
    T: Future<Output = Result<ToggleAppPrivacyResponse, PrivateAppError>>,
    R: Future<Output = Result<PrivateAppListPayload, PrivateAppError>>,
{
    use PrivateAppChangeError as Error;
    let request = match dlc {
        None => ToggleAppPrivacyRequest::for_scope(scope, private),
        Some((id, before)) if scope.ids[1..].contains(id) && before.contains(id) != private =>
            ToggleAppPrivacyRequest { app_ids: vec![*id as i32], private: Some(private) },
        Some(_) => return Err(Error::NotIssued(PrivateAppError::InvalidScope)),
    };
    check().map_err(Error::NotIssued)?;
    let receipt = toggle(request).await;
    check().map_err(Error::ToggleUnconfirmed)?;
    receipt.map_err(Error::ToggleUnconfirmed)?;

    let reply = readback().await;
    check().map_err(Error::ReadbackUnconfirmed)?;
    let observed = snapshot(scope.clone(), reply.map_err(Error::ReadbackUnconfirmed)?)
        .map_err(Error::ReadbackUnconfirmed)?;
    if scope
        .ids
        .iter()
        .all(|&id| {
            let expected = match dlc {
                Some((target, before)) if id != *target => before.contains(&id),
                _ => private,
            };
            observed.is_private(id) == Some(expected)
        })
    {
        Ok(observed)
    } else {
        Err(Error::ReadbackMismatch)
    }
}

/// Send one explicitly confirmed set, then Get again on the same guarded
/// connection. An empty Toggle response alone does not prove a change. Never
/// auto-retry, fall back, roll back, or claim a cancelled in-flight send was
/// undone. Future actor/UI wiring must own confirmation, guard and delivery.
pub async fn set_confirmed_and_read_back(
    conn: &Connection,
    change: ConfirmedPrivateAppChange,
    still_current: impl Fn(&PrivateAppScope) -> bool,
) -> Result<PrivateAppSnapshot, PrivateAppChangeError> {
    let scope = &change.scope;
    let read_request = GetPrivateAppListRequest {};
    change_once(
        scope,
        change.private,
        change.dlc.as_ref(),
        || check_scope(conn, scope, &still_current),
        |request| async move { rpc(conn, scope.owner, TOGGLE_METHOD, &request).await },
        || rpc(conn, scope.owner, GET_METHOD, &read_request),
    )
    .await
}

/// Decode only an invalidation hint. The actor must associate the incoming
/// event with its current authenticated connection; a push cannot confirm a
/// write or populate an authoritative snapshot.
pub fn list_changed_hint(packet: &Packet, current_owner: SteamId) -> bool {
    current_owner != 0
        && packet.emsg == emsg::SERVICE_METHOD
        && packet.header.target_job_name.as_deref() == Some(CHANGED_METHOD)
        && packet.body.len() <= MAX_RESPONSE_BYTES
        && check_owner(packet, current_owner).is_ok()
        && packet
            .body::<PrivateAppListPayload>()
            .ok()
            .and_then(|body| checked_ids(body).ok())
            .is_some()
}

#[cfg(test)]
pub(crate) fn fixture_snapshot(scope: PrivateAppScope, account_ids: &[i32]) -> PrivateAppSnapshot {
    snapshot(scope, PrivateAppListPayload {
        private_apps: Some(PrivateAppList { app_ids: account_ids.to_vec() }),
    }).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    fn scope() -> PrivateAppScope {
        PrivateAppScope::from_owned_selection(7, 10, 11, 12, 42, &[101, 100]).unwrap()
    }

    fn payload(ids: &[i32]) -> PrivateAppListPayload {
        PrivateAppListPayload {
            private_apps: Some(PrivateAppList {
                app_ids: ids.to_vec(),
            }),
        }
    }

    fn packet(method: &str, result: Option<i32>, body: Vec<u8>) -> Packet {
        Packet {
            emsg: emsg::SERVICE_METHOD_RESPONSE,
            header: CMsgProtoBufHeader {
                target_job_name: Some(method.into()),
                steamid: Some(7),
                eresult: result,
                ..Default::default()
            },
            body,
        }
    }

    #[test]
    fn private_app_selection_requires_current_personal_game_and_exact_child_rows() {
        use std::collections::BTreeMap;
        let row = |app_id, kind: &str, parent| OwnedApp {
            app_id, kind: kind.into(), parent, ..Default::default()
        };
        let mut catalog = BTreeMap::from([
            (42, row(42, "game", None)), (80, row(80, "game", None)),
            (100, row(100, "dlc", Some(42))), (101, row(101, "dlc", Some(42))),
            (102, row(102, "dlc", Some(80))),
        ]);
        let personal = BTreeSet::from([42, 80, 100, 102]);
        let pick = PrivateAppSelection::from_catalog(7, 10, 12, 42, &personal, |id| catalog.get(&id)).unwrap();
        let proved = pick.scope(11).unwrap();
        assert_eq!(proved.app_ids(), &[42, 100]);
        assert!(pick.matches(&proved));
        assert!(!pick.matches(&scope())); // other granted DLC is a different selection
        assert!(!pick.matches(&PrivateAppScope::from_owned_selection(8, 10, 11, 12, 42, &[100]).unwrap()));
        assert!(!pick.matches(&PrivateAppScope::from_owned_selection(7, 11, 11, 12, 42, &[100]).unwrap()));
        assert!(!pick.matches(&PrivateAppScope::from_owned_selection(7, 10, 11, 13, 42, &[100]).unwrap()));
        assert!(PrivateAppSelection::from_catalog(7, 10, 12, 101, &personal, |id| catalog.get(&id)).is_none());
        assert!(PrivateAppSelection::from_catalog(7, 10, 12, 100, &personal, |id| catalog.get(&id)).is_none());
        catalog.remove(&100);
        assert!(PrivateAppSelection::from_catalog(7, 10, 12, 42, &personal, |id| catalog.get(&id)).is_none());
    }

    #[test]
    fn private_app_wire_matches_exact_ids_explicit_false_and_nested_list() {
        assert!(GetPrivateAppListRequest {}.encode_to_vec().is_empty());
        let s = scope();
        let request = ToggleAppPrivacyRequest::for_scope(&s, false);
        assert_eq!(request.encode_to_vec(), [8, 42, 8, 100, 8, 101, 16, 0]);
        let request = ToggleAppPrivacyRequest::for_scope(&s, true);
        assert_eq!(request.encode_to_vec(), [8, 42, 8, 100, 8, 101, 16, 1]);
        assert_eq!(
            ToggleAppPrivacyRequest::decode(&[10, 3, 42, 100, 101, 16, 1][..]).unwrap(),
            request
        );
        let once = [10, 6, 8, 42, 8, 100, 8, 101];
        let packed = [10, 5, 10, 3, 42, 100, 101];
        for bytes in [&once[..], &packed[..]] {
            assert_eq!(
                checked_ids(PrivateAppListPayload::decode(bytes).unwrap()).unwrap(),
                [42, 100, 101]
            );
        }
    }

    #[test]
    fn private_app_scope_rejects_invalid_ids_and_never_projects_other_apps() {
        for (base, dlc) in [
            (0, &[][..]),
            (u32::MAX, &[][..]),
            (42, &[42][..]),
            (42, &[100, 100][..]),
            (42, &[0][..]),
            (42, &[u32::MAX][..]),
        ] {
            assert!(matches!(
                PrivateAppScope::from_owned_selection(7, 10, 11, 12, base, dlc),
                Err(PrivateAppError::InvalidScope)
            ));
        }
        for (owner, login, generation, revision) in [
            (0, 10, 11, 12),
            (7, 0, 11, 12),
            (7, 10, 0, 12),
            (7, 10, 11, 0),
        ] {
            assert!(matches!(
                PrivateAppScope::from_owned_selection(owner, login, generation, revision, 42, &[]),
                Err(PrivateAppError::InvalidScope)
            ));
        }
        let seen = snapshot(scope(), payload(&[42, 101, 666, 101])).unwrap();
        assert_eq!(seen.is_private(42), Some(true));
        assert_eq!(seen.is_private(100), Some(false));
        assert_eq!(seen.is_private(101), Some(true));
        assert_eq!(seen.is_private(666), None);
        assert_eq!(seen.scope().app_ids(), &[42, 100, 101]);
        let intent = seen.confirm_change(false);
        assert!(!intent.private);
        assert_eq!(intent.scope.app_ids(), &[42, 100, 101]);
    }

    #[test]
    fn private_app_missing_list_is_unknown_but_explicit_empty_is_false() {
        let absent = PrivateAppListPayload::decode(&[][..]).unwrap();
        assert!(matches!(
            snapshot(scope(), absent),
            Err(PrivateAppError::MissingList)
        ));
        let empty = PrivateAppListPayload::decode(&[10, 0][..]).unwrap();
        assert_eq!(
            snapshot(scope(), empty).unwrap().is_private(42),
            Some(false)
        );
        for bad in [-1, 0] {
            assert!(matches!(
                snapshot(scope(), payload(&[42, bad])),
                Err(PrivateAppError::Malformed)
            ));
        }
    }

    #[test]
    fn private_app_reply_needs_explicit_ok_and_the_correlated_envelope() {
        let dec = |p: &Packet| decode_reply::<ToggleAppPrivacyResponse>(p, 7, TOGGLE_METHOD);
        let ok = packet(TOGGLE_METHOD, Some(eresult::OK), vec![]);
        assert!(dec(&ok).is_ok());
        let absent = packet(TOGGLE_METHOD, None, vec![]);
        assert_eq!(dec(&absent).unwrap_err(), PrivateAppError::Malformed);
        let denied = packet(TOGGLE_METHOD, Some(eresult::ACCESS_DENIED), vec![]);
        assert_eq!(
            dec(&denied).unwrap_err(),
            PrivateAppError::Rejected(eresult::ACCESS_DENIED)
        );
        assert_eq!(
            dec(&packet(GET_METHOD, Some(eresult::OK), vec![])).unwrap_err(),
            PrivateAppError::Malformed
        );
        assert_eq!(
            dec(&packet(TOGGLE_METHOD, Some(eresult::OK), vec![8])).unwrap_err(),
            PrivateAppError::Malformed
        );
        let mut foreign = ok.clone();
        foreign.header.steamid = Some(999);
        assert_eq!(dec(&foreign).unwrap_err(), PrivateAppError::WrongOwner);
        let mut unrelated = ok;
        unrelated.emsg = emsg::SERVICE_METHOD;
        assert_eq!(dec(&unrelated).unwrap_err(), PrivateAppError::Malformed);
    }

    #[test]
    fn private_app_push_is_only_a_well_formed_invalidation_hint() {
        let mut p = packet(CHANGED_METHOD, None, payload(&[42]).encode_to_vec());
        p.emsg = emsg::SERVICE_METHOD;
        assert!(list_changed_hint(&p, 7));
        assert!(!list_changed_hint(&p, 0));
        assert!(!list_changed_hint(&p, 8));
        p.header.target_job_name =
            Some("AccountPrivateApsClient.NotifyPrivateAppListChanged#1".into());
        assert!(!list_changed_hint(&p, 7));
        p.header.target_job_name = Some(CHANGED_METHOD.into());
        p.body = vec![10];
        assert!(!list_changed_hint(&p, 7));
    }

    #[tokio::test]
    async fn private_app_offline_never_issues_a_real_operation() {
        let conn = Connection::closed();
        assert!(matches!(
            read(&conn, scope(), |_| true).await,
            Err(PrivateAppError::Offline)
        ));
        let intent = snapshot(scope(), payload(&[]))
            .unwrap()
            .confirm_change(true);
        assert!(matches!(
            set_confirmed_and_read_back(&conn, intent, |_| true).await,
            Err(PrivateAppChangeError::NotIssued(PrivateAppError::Offline))
        ));
    }

    #[tokio::test]
    async fn m45l_one_dlc_sends_one_id_and_validates_the_entire_readback() {
        for (was, after, desired, ok) in [
            (&[42, 101][..], &[42, 100, 101][..], true, true),
            (&[42, 100][..], &[42][..], false, true),
            (&[42, 101][..], &[42, 101][..], true, false),
            (&[42, 101][..], &[100, 101][..], true, false),
            (&[42, 101][..], &[42, 100][..], true, false),
        ] {
            let proof = snapshot(scope(), payload(was)).unwrap();
            assert!(proof.clone().confirm_dlc_change(42, desired).is_none());
            assert!(proof.clone().confirm_dlc_change(999, desired).is_none());
            assert!(proof.clone().confirm_dlc_change(100, !desired).is_none());
            let intent = proof.confirm_dlc_change(100, desired).unwrap();
            let (sends, reads) = (Cell::new(0), Cell::new(0));
            let seen = change_once(&intent.scope, desired, intent.dlc.as_ref(), || Ok(()), |req| {
                sends.set(sends.get() + 1);
                assert_eq!(req.app_ids, [100]); assert_eq!(req.private, Some(desired));
                ready(Ok(ToggleAppPrivacyResponse {}))
            }, || { reads.set(reads.get() + 1); ready(Ok(payload(after))) }).await;
            assert_eq!((sends.get(), reads.get()), (1, 1));
            if ok {
                let seen = seen.unwrap();
                assert_eq!(seen.scope.app_ids(), &[42, 100, 101]);
                assert_eq!(seen.is_private(100), Some(desired));
            } else { assert!(matches!(seen, Err(PrivateAppChangeError::ReadbackMismatch))); }
        }
    }

    #[tokio::test]
    async fn private_app_change_reads_back_every_target_and_never_retries() {
        let calls = Cell::new(0);
        for (desired, ids, verified) in [
            (true, &[42, 100, 101, 666][..], true),
            (true, &[42, 100][..], false),
            (false, &[666][..], true),
            (false, &[101][..], false),
        ] {
            let before = calls.get();
            let result = change_once(
                &scope(),
                desired,
                None,
                || Ok(()),
                |request| {
                    calls.set(calls.get() + 1);
                    assert_eq!(request.app_ids, [42, 100, 101]);
                    assert_eq!(request.private, Some(desired));
                    ready(Ok(ToggleAppPrivacyResponse {}))
                },
                || {
                    calls.set(calls.get() + 1);
                    ready(Ok(payload(ids)))
                },
            )
            .await;
            assert_eq!(calls.get(), before + 2);
            if verified {
                let seen = result.unwrap();
                assert!(
                    seen.scope
                        .ids
                        .iter()
                        .all(|&id| seen.is_private(id) == Some(desired))
                );
            } else {
                assert!(matches!(
                    result,
                    Err(PrivateAppChangeError::ReadbackMismatch)
                ));
            }
        }
    }

    #[tokio::test]
    async fn private_app_cancel_and_stale_scope_close_before_issuing_or_publishing() {
        let expected = scope();
        let guard_state = Cell::new(Some((7, 10, 11, 12)));
        let check = || {
            let captured = (
                expected.owner,
                expected.login_epoch,
                expected.connection_generation,
                expected.ownership_revision,
            );
            if guard_state.get() == Some(captured) {
                Ok(())
            } else {
                Err(PrivateAppError::ScopeChanged)
            }
        };
        let toggle_called = Cell::new(false);
        let read_called = Cell::new(false);
        guard_state.set(None);
        let result = change_once(
            &expected,
            true,
            None,
            check,
            |_| {
                toggle_called.set(true);
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                read_called.set(true);
                ready(Ok(payload(&[42, 100, 101])))
            },
        )
        .await;
        assert!(matches!(
            result,
            Err(PrivateAppChangeError::NotIssued(
                PrivateAppError::ScopeChanged
            ))
        ));
        assert!(!toggle_called.get() && !read_called.get());

        guard_state.set(Some((7, 10, 11, 12)));
        let changed_owner_then_back = change_once(
            &expected,
            true,
            None,
            check,
            |_| {
                guard_state.set(Some((7, 13, 14, 12)));
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                read_called.set(true);
                ready(Ok(payload(&[42, 100, 101])))
            },
        )
        .await;
        assert!(matches!(
            changed_owner_then_back,
            Err(PrivateAppChangeError::ToggleUnconfirmed(
                PrivateAppError::ScopeChanged
            ))
        ));
        assert!(!read_called.get());

        guard_state.set(Some((7, 10, 11, 12)));
        let changed_ownership = change_once(
            &expected,
            true,
            None,
            check,
            |_| ready(Ok(ToggleAppPrivacyResponse {})),
            || {
                guard_state.set(Some((7, 10, 11, 15)));
                ready(Ok(payload(&[42, 100, 101])))
            },
        )
        .await;
        assert!(matches!(
            changed_ownership,
            Err(PrivateAppChangeError::ReadbackUnconfirmed(
                PrivateAppError::ScopeChanged
            ))
        ));
    }

    #[tokio::test]
    async fn private_app_failed_toggle_and_failed_readback_cannot_confirm() {
        let read_called = Cell::new(false);
        for error in [
            PrivateAppError::Timeout,
            PrivateAppError::Rejected(eresult::ACCESS_DENIED),
            PrivateAppError::Malformed,
        ] {
            let result = change_once(
                &scope(),
                true,
                None,
                || Ok(()),
                |_| ready(Err(error)),
                || {
                    read_called.set(true);
                    ready(Ok(payload(&[42, 100, 101])))
                },
            )
            .await;
            assert!(
                matches!(result, Err(PrivateAppChangeError::ToggleUnconfirmed(e)) if e == error)
            );
            assert!(!read_called.get());
        }
        let result = change_once(
            &scope(),
            false,
            None,
            || Ok(()),
            |_| ready(Ok(ToggleAppPrivacyResponse {})),
            || ready(Ok(PrivateAppListPayload::default())),
        )
        .await;
        assert!(matches!(
            result,
            Err(PrivateAppChangeError::ReadbackUnconfirmed(
                PrivateAppError::MissingList
            ))
        ));
        let result = change_once(
            &scope(),
            false,
            None,
            || Ok(()),
            |_| ready(Ok(ToggleAppPrivacyResponse {})),
            || ready(Err(PrivateAppError::Timeout)),
        )
        .await;
        assert!(matches!(
            result,
            Err(PrivateAppChangeError::ReadbackUnconfirmed(
                PrivateAppError::Timeout
            ))
        ));
    }

    #[test]
    fn m49d_private_app_late_ack_and_readback_cannot_cross_views() {
        use std::future::{Future, poll_fn};
        use std::task::{Context, Poll, Waker};

        let mut cx = Context::from_waker(Waker::noop());
        let old = scope();
        let new = PrivateAppScope::from_owned_selection(8, 20, 21, 22, 42, &[100, 101]).unwrap();
        let prior = snapshot(old.clone(), payload(&[42, 100, 101])).unwrap();

        for (waiting_readback, switch_owner) in [(false, false), (false, true), (true, false), (true, true)] {
            // The lease deliberately changes even when a reopened view has exactly
            // the former app/owner/connection scope.
            let active = Cell::new(Some((1, &old)));
            let toggle_ready = Cell::new(waiting_readback);
            let readback_ready = Cell::new(false);
            let writes = Cell::new(0);
            let reads = Cell::new(0);
            let mut old_job = std::pin::pin!(change_once(
                prior.scope(), false, None,
                || {
                    if active.get() == Some((1, prior.scope())) {
                        Ok(())
                    } else {
                        Err(PrivateAppError::ScopeChanged)
                    }
                },
                |request| {
                    writes.set(writes.get() + 1);
                    assert_eq!(request.app_ids, [42, 100, 101]);
                    assert_eq!(request.private, Some(false));
                    poll_fn(|_| {
                        if toggle_ready.get() {
                            Poll::Ready(Ok(ToggleAppPrivacyResponse {}))
                        } else {
                            Poll::Pending
                        }
                    })
                },
                || {
                    reads.set(reads.get() + 1);
                    poll_fn(|_| if readback_ready.get() {
                        // This old reply would otherwise verify the unhide.
                        Poll::Ready(Ok(payload(&[])))
                    } else { Poll::Pending })
                },
            ));
            assert!(matches!(old_job.as_mut().poll(&mut cx), Poll::Pending));
            assert_eq!((writes.get(), reads.get()), (1, usize::from(waiting_readback)));

            active.set(None); // Cancel before the suspended result arrives.
            let scope_now = if switch_owner { &new } else { &old };
            active.set(Some((2, scope_now)));
            toggle_ready.set(true);
            readback_ready.set(true);
            let result = match old_job.as_mut().poll(&mut cx) {
                Poll::Ready(result) => result,
                Poll::Pending => panic!("late synthetic reply was made ready"),
            };
            let expected = if waiting_readback {
                PrivateAppChangeError::ReadbackUnconfirmed(PrivateAppError::ScopeChanged)
            } else {
                PrivateAppChangeError::ToggleUnconfirmed(PrivateAppError::ScopeChanged)
            };
            assert_eq!(result.err(), Some(expected));
            assert_eq!((writes.get(), reads.get()), (1, usize::from(waiting_readback)));
            assert_eq!(prior.is_private(42), Some(true));

            let mut new_job = std::pin::pin!(change_once(
                scope_now, true, None,
                || {
                    assert_eq!(active.get().map(|(lease, scope)| (lease, scope.owner())), Some((2, scope_now.owner())));
                    Ok(())
                },
                |request| {
                    assert_eq!(request.app_ids, [42, 100, 101]);
                    assert_eq!(request.private, Some(true));
                    ready(Ok(ToggleAppPrivacyResponse {}))
                },
                || ready(Ok(payload(&[42, 100, 101, 666]))),
            ));
            let Poll::Ready(Ok(current)) = new_job.as_mut().poll(&mut cx) else {
                panic!("current confirmed request must consume its own readback");
            };
            assert!(current.scope() == scope_now);
            assert_eq!(current.is_private(42), Some(true));
            assert_eq!(current.is_private(666), None);
        }
    }


    #[test]
    fn m28z_private_app_selection_family_dlc_and_conflicting_depot_guards() {
        use std::collections::BTreeMap;
        let depot = |id, dlc_app| model::DepotInfo {
            id,
            dlc_app: Some(dlc_app),
            ..Default::default()
        };
        let game = OwnedApp {
            app_id: 42,
            kind: "game".into(),
            depots: vec![depot(1, 100), depot(2, 101)],
            ..Default::default()
        };
        let mut catalog = BTreeMap::from([
            (42, game),
            (100, OwnedApp { app_id: 100, kind: "dlc".into(), parent: Some(42), ..Default::default() }),
            // 101 is present in catalog (e.g. family-shared or unowned DLC) but not in personal licenses.
            (101, OwnedApp { app_id: 101, kind: "dlc".into(), parent: Some(42), ..Default::default() }),
        ]);
        let personal = BTreeSet::from([42, 100]);
        let pick = PrivateAppSelection::from_catalog(7, 10, 12, 42, &personal, |id| catalog.get(&id))
            .expect("unowned/family-shared depot DLC must not block personally owned selection");
        assert_eq!(pick.scope(11).unwrap().app_ids(), &[42, 100]);

        // If a personally owned depot DLC loses its valid child proof, refuse to silently shrink selection.
        catalog.insert(100, OwnedApp { app_id: 100, kind: "dlc".into(), parent: None, ..Default::default() });
        assert!(PrivateAppSelection::from_catalog(7, 10, 12, 42, &personal, |id| catalog.get(&id)).is_none());
        catalog.insert(100, OwnedApp { app_id: 100, kind: "tool".into(), parent: Some(42), ..Default::default() });
        assert!(PrivateAppSelection::from_catalog(7, 10, 12, 42, &personal, |id| catalog.get(&id)).is_none());
    }

    #[tokio::test]
    async fn m28z_private_app_owner_switch_aborts_before_toggle_and_readback() {
        let expected = scope();
        let live_owner = Cell::new(8u64);
        let check = || {
            if live_owner.get() == expected.owner {
                Ok(())
            } else {
                Err(PrivateAppError::WrongOwner)
            }
        };
        let toggle_calls = Cell::new(0);
        let read_calls = Cell::new(0);

        // Account already switched before Toggle: never issues Toggle or Readback.
        let before_toggle = change_once(
            &expected,
            true,
            None,
            check,
            |_| { toggle_calls.set(toggle_calls.get() + 1); ready(Ok(ToggleAppPrivacyResponse {})) },
            || { read_calls.set(read_calls.get() + 1); ready(Ok(payload(&[42, 100, 101]))) },
        ).await;
        assert_eq!(before_toggle.err(), Some(PrivateAppChangeError::NotIssued(PrivateAppError::WrongOwner)));
        assert_eq!((toggle_calls.get(), read_calls.get()), (0, 0));

        // Account switched while Toggle was in flight: never issues Readback.
        live_owner.set(7);
        let after_toggle = change_once(
            &expected,
            true,
            None,
            check,
            |_| {
                toggle_calls.set(toggle_calls.get() + 1);
                live_owner.set(8);
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || { read_calls.set(read_calls.get() + 1); ready(Ok(payload(&[42, 100, 101]))) },
        ).await;
        assert_eq!(after_toggle.err(), Some(PrivateAppChangeError::ToggleUnconfirmed(PrivateAppError::WrongOwner)));
        assert_eq!((toggle_calls.get(), read_calls.get()), (1, 0));

        // Account switched while Readback was in flight: never publishes old list.
        live_owner.set(7);
        let after_readback = change_once(
            &expected,
            true,
            None,
            check,
            |_| { toggle_calls.set(toggle_calls.get() + 1); ready(Ok(ToggleAppPrivacyResponse {})) },
            || {
                read_calls.set(read_calls.get() + 1);
                live_owner.set(8);
                ready(Ok(payload(&[42, 100, 101])))
            },
        ).await;
        assert_eq!(after_readback.err(), Some(PrivateAppChangeError::ReadbackUnconfirmed(PrivateAppError::WrongOwner)));
        assert_eq!((toggle_calls.get(), read_calls.get()), (2, 1));
    }

    #[tokio::test]
    async fn m49w_private_dlc_cancel_failure_then_fresh_edit_projects_unique_rows() {
        let selection = scope();
        let original = snapshot(selection.clone(), payload(&[101, 42, 101, 666, 666])).unwrap();
        let project = |snapshot: &PrivateAppSnapshot| {
            assert_eq!(snapshot.scope().app_ids(), &[42, 100, 101]);
            assert_eq!(snapshot.is_private(666), None);
            [42, 100, 101].map(|id| snapshot.is_private(id).unwrap())
        };
        assert_eq!(project(&original), [true, false, true]);

        let intent = original.clone().confirm_dlc_change(101, false).unwrap();
        let (writes, reads) = (Cell::new(0), Cell::new(0));
        let cancelled = change_once(
            &intent.scope,
            intent.private,
            intent.dlc.as_ref(),
            || Err(PrivateAppError::ScopeChanged),
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                reads.set(reads.get() + 1);
                ready(Ok(payload(&[42])))
            },
        )
        .await;
        assert_eq!(
            cancelled.err(),
            Some(PrivateAppChangeError::NotIssued(
                PrivateAppError::ScopeChanged
            ))
        );
        assert_eq!((writes.get(), reads.get()), (0, 0));
        assert_eq!(project(&original), [true, false, true]);

        // A new explicit edit changes 100 only. Duplicate list entries
        // cannot compensate for losing the previously marked sibling 101.
        let intent = original.clone().confirm_dlc_change(100, true).unwrap();
        let failed = change_once(
            &intent.scope,
            intent.private,
            intent.dlc.as_ref(),
            || Ok(()),
            |request| {
                writes.set(writes.get() + 1);
                assert_eq!((request.app_ids, request.private), (vec![100], Some(true)));
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                reads.set(reads.get() + 1);
                ready(Ok(payload(&[42, 100, 100, 666])))
            },
        )
        .await;
        assert_eq!(failed.err(), Some(PrivateAppChangeError::ReadbackMismatch));
        assert_eq!(
            (writes.get(), reads.get()),
            (1, 1),
            "no automatic retry or rollback"
        );
        assert_eq!(
            project(&original),
            [true, false, true],
            "the last observation was not edited"
        );

        // An independent fresh list, not the failed reply or prior intent,
        // is the basis for a subsequent explicit change.
        let fresh = snapshot(selection, payload(&[101, 100, 42, 100, 666])).unwrap();
        assert_eq!(project(&fresh), [true, true, true]);
        assert!(fresh.clone().confirm_dlc_change(100, true).is_none());
        let intent = fresh.confirm_dlc_change(101, false).unwrap();
        let recovered = change_once(
            &intent.scope,
            intent.private,
            intent.dlc.as_ref(),
            || Ok(()),
            |request| {
                writes.set(writes.get() + 1);
                assert_eq!((request.app_ids, request.private), (vec![101], Some(false)));
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                reads.set(reads.get() + 1);
                ready(Ok(payload(&[666, 100, 42, 100])))
            },
        )
        .await
        .unwrap();
        assert_eq!((writes.get(), reads.get()), (2, 2));
        assert_eq!(project(&recovered), [true, true, false]);
    }

    #[test]
    fn m54g_private_dlc_missing_readback_then_fresh_empty_never_confirms_twice() {
        use std::future::{Future, poll_fn};
        use std::task::{Context, Poll, Waker};

        let mut cx = Context::from_waker(Waker::noop());
        let first = scope();
        let next = PrivateAppScope::from_owned_selection(8, 20, 21, 22, 42, &[100, 101]).unwrap();
        // Only DLC 101 was marked. Removing this one mark means an explicit
        // empty list is valid after the edit; absent data is still no proof.
        let first_read = snapshot(first.clone(), payload(&[101])).unwrap();
        let old = first_read.clone().confirm_dlc_change(101, false).unwrap();
        let active = Cell::new(Some(&first));
        let reply_arrived = Cell::new(false);
        let (writes, reads) = (Cell::new(0), Cell::new(0));
        let mut suspended = std::pin::pin!(change_once(
            &old.scope,
            old.private,
            old.dlc.as_ref(),
            || {
                if active.get() == Some(&old.scope) {
                    Ok(())
                } else {
                    Err(PrivateAppError::ScopeChanged)
                }
            },
            |req| {
                writes.set(writes.get() + 1);
                assert_eq!((req.app_ids, req.private), (vec![101], Some(false)));
                ready(Ok(ToggleAppPrivacyResponse {}))
            },
            || {
                reads.set(reads.get() + 1);
                poll_fn(|_| {
                    if reply_arrived.get() {
                        Poll::Ready(Err(PrivateAppError::Timeout))
                    } else {
                        Poll::Pending
                    }
                })
            },
        ));
        assert!(matches!(suspended.as_mut().poll(&mut cx), Poll::Pending));
        active.set(None);
        active.set(Some(&next));
        reply_arrived.set(true);
        let Poll::Ready(Err(late)) = suspended.as_mut().poll(&mut cx) else {
            panic!("the retired readback must finish without a verified value");
        };
        assert_eq!(late, PrivateAppChangeError::ReadbackUnconfirmed(PrivateAppError::ScopeChanged));
        assert_eq!((writes.get(), reads.get()), (1, 1));
        assert_eq!(first_read.is_private(101), Some(true));

        let new_read = snapshot(next.clone(), payload(&[101, 666])).unwrap();
        let mut confirm = |read: PrivateAppSnapshot, answer: PrivateAppListPayload| {
            let intent = read.confirm_dlc_change(101, false).unwrap();
            let mut write = std::pin::pin!(change_once(
                &intent.scope,
                intent.private,
                intent.dlc.as_ref(),
                || {
                    assert!(active.get() == Some(&intent.scope));
                    Ok(())
                },
                |req| {
                    writes.set(writes.get() + 1);
                    assert_eq!((req.app_ids, req.private), (vec![101], Some(false)));
                    ready(Ok(ToggleAppPrivacyResponse {}))
                },
                || {
                    reads.set(reads.get() + 1);
                    ready(Ok(answer))
                },
            ));
            let Poll::Ready(result) = write.as_mut().poll(&mut cx) else {
                panic!("synthetic readback is immediately available");
            };
            result
        };
        assert_eq!(
            confirm(new_read.clone(), PrivateAppListPayload::default()).err(),
            Some(PrivateAppChangeError::ReadbackUnconfirmed(PrivateAppError::MissingList)),
        );
        assert_eq!((writes.get(), reads.get()), (2, 2), "no automatic repeat");
        assert_eq!(new_read.is_private(101), Some(true), "last real evidence is unchanged");

        // An independent list can establish the desired state without replaying
        // an uncertain write. It cannot confirm a second same-value DLC edit.
        let fresh = snapshot(next.clone(), payload(&[])).unwrap();
        assert_eq!(fresh.scope().owner(), 8);
        assert_eq!(fresh.is_private(101), Some(false));
        assert_eq!(fresh.is_private(666), None);
        assert!(fresh.confirm_dlc_change(101, false).is_none());
        assert_eq!((writes.get(), reads.get()), (2, 2));
    }
}
