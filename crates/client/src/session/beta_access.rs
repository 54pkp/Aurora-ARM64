//! An explicit, single-shot Steam app beta check. No automatic retry, grant
//! cache, branch change, download, or diagnostic rendering of wire contents.
use model::{AppId, SteamId};
use net::Connection;
use prost::Message;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{oneshot, watch};

const REQUEST_EMSG: u32 = 5450;
const RESPONSE_EMSG: u32 = 5451;
const MAX_INPUT: usize = 256;
const MAX_RESPONSE: usize = 64 * 1024;
const MAX_BRANCHES: usize = 64;

#[derive(Clone, PartialEq, Eq)]
pub enum AppBetaResult {
    Granted(Vec<String>),
    Rejected,
    Unavailable,
    TimedOut,
    SessionChanged,
    InvalidResponse,
}
impl std::fmt::Debug for AppBetaResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Granted(_) => "Granted(<private branches>)",
            Self::Rejected => "Rejected",
            Self::Unavailable => "Unavailable",
            Self::TimedOut => "TimedOut",
            Self::SessionChanged => "SessionChanged",
            Self::InvalidResponse => "InvalidResponse",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppBetaReceipt {
    pub owner: SteamId,
    pub epoch: u64,
    pub app_id: AppId,
    pub request_id: u64,
    pub result: AppBetaResult,
}

/// Shared by command clones so even a duplicate command cannot acquire a second copy.
#[derive(Clone)]
pub struct AppBetaRequest(Arc<Mutex<Option<Pending>>>);
impl std::fmt::Debug for AppBetaRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AppBetaRequest(<redacted>)")
    }
}

struct Secret(Vec<u8>);
impl Secret {
    fn new(secret: String) -> Self { Self(secret.into_bytes()) }
    fn into_text(mut self) -> Option<String> {
        String::from_utf8(std::mem::take(&mut self.0)).ok()
    }
}
impl Drop for Secret {
    fn drop(&mut self) { self.0.fill(0); }
}

struct Pending {
    owner: SteamId,
    epoch: u64,
    app_id: AppId,
    request_id: u64,
    secret: Secret,
    reply: oneshot::Sender<AppBetaReceipt>,
}
impl Pending {
    fn receipt(&self, result: AppBetaResult) -> AppBetaReceipt {
        AppBetaReceipt { owner: self.owner, epoch: self.epoch, app_id: self.app_id, request_id: self.request_id, result }
    }
    fn complete(self, result: AppBetaResult) {
        let out = self.receipt(result);
        let _ = self.reply.send(out);
    }
}

impl AppBetaRequest {
    pub(crate) fn new(owner: SteamId, epoch: u64, app_id: AppId, request_id: u64, secret: String)
        -> Option<(Self, oneshot::Receiver<AppBetaReceipt>)> {
        let secret = Secret::new(secret);
        if owner == 0 || epoch == 0 || app_id == 0 || request_id == 0
            || secret.0.is_empty() || secret.0.len() > MAX_INPUT || secret.0.contains(&0) {
            return None;
        }
        let (reply, recv) = oneshot::channel();
        Some((Self(Arc::new(Mutex::new(Some(Pending { owner, epoch, app_id, request_id, secret, reply })))), recv))
    }
    fn take(&self) -> Option<Pending> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
    pub(super) fn reject(&self, result: AppBetaResult) {
        if let Some(p) = self.take() { p.complete(result); }
    }
}

/// Metadata-only view of CMsgClientCheckAppBetaPasswordResponse (5451).
/// Prost skips every unlisted field. In particular nested tag 2 is never
/// interpreted/copied into a password string; even description is ignored.
#[derive(Message)]
struct ResponseMetadata {
    #[prost(int32, optional, tag="1")]
    result: Option<i32>,
    #[prost(message, repeated, tag="4")]
    branches: Vec<BranchMetadata>,
}
#[derive(Message)]
struct BranchMetadata {
    #[prost(string, optional, tag="1")]
    name: Option<String>,
}
fn decode_metadata(emsg: u32, bytes: &[u8]) -> AppBetaResult {
    if emsg != RESPONSE_EMSG || bytes.len() > MAX_RESPONSE { return AppBetaResult::InvalidResponse; }
    let Ok(message) = ResponseMetadata::decode(bytes) else { return AppBetaResult::InvalidResponse };
    match message.result {
        Some(1) => {
            if message.branches.is_empty() || message.branches.len() > MAX_BRANCHES { return AppBetaResult::InvalidResponse; }
            let mut names = std::collections::BTreeSet::new();
            for branch in message.branches {
                let Some(name) = branch.name.filter(|n| crate::pics::valid_private_beta_name(n)) else {
                    return AppBetaResult::InvalidResponse;
                };
                names.insert(name);
            }
            AppBetaResult::Granted(names.into_iter().collect())
        }
        Some(5 | 15) => AppBetaResult::Rejected, // explicit denied/password rejection; never retry
        Some(_) => AppBetaResult::Unavailable,
        None => AppBetaResult::InvalidResponse,
    }
}

/// The authenticated Online actor owns this admission gate. A disconnect
/// revokes the captured watch before a late job may publish. At most one
/// user-triggered request can be in flight; monotonic IDs prevent replay.
pub(super) struct BetaAccess {
    revoked: watch::Sender<bool>,
    last_request: u64,
    running: Weak<()>,
}
impl Default for BetaAccess {
    fn default() -> Self {
        let (revoked, _) = watch::channel(false);
        Self { revoked, last_request: 0, running: Weak::new() }
    }
}
impl BetaAccess {
    pub(super) fn retire(&mut self) {
        self.revoked.send_replace(true);
        *self = Self::default();
    }
    pub(super) fn submit(&mut self, request: AppBetaRequest, owner: SteamId, epoch: u64,
        conn: &Connection, online: bool, may_check: impl FnOnce(AppId) -> bool) {
        let Some(p) = request.take() else { return; };
        if p.reply.is_closed() { return; }
        if !online || owner == 0 || p.owner != owner || p.epoch != epoch
            || live_beta_owner(conn) != Some(owner) {
            p.complete(AppBetaResult::SessionChanged); return;
        }
        if p.request_id <= self.last_request { p.complete(AppBetaResult::Unavailable); return; }
        self.last_request = p.request_id;
        if self.running.strong_count() != 0 || !may_check(p.app_id) {
            p.complete(AppBetaResult::Unavailable); return;
        }
        let life = Arc::new(());
        self.running = Arc::downgrade(&life);
        let revoked = self.revoked.subscribe();
        let conn = conn.clone();
        tokio::spawn(async move { execute(p, conn, revoked, life).await; });
    }
}
impl Drop for BetaAccess {
    fn drop(&mut self) { self.revoked.send_replace(true); }
}

// A closed transport keeps its last login header until the actor observes
// the link change. Those fields alone do not prove a current beta session.
fn live_beta_owner(conn: &Connection) -> Option<SteamId> {
    if !conn.is_logged_on() { return None; }
    let owner = conn.steam_id();
    (!conn.is_closed()).then_some(owner)
}

fn result_for_live_session(
    result: AppBetaResult, revoked: bool, authenticated_owner: Option<SteamId>, requested_owner: SteamId,
) -> AppBetaResult {
    if !revoked && authenticated_owner == Some(requested_owner) {
        result
    } else {
        AppBetaResult::SessionChanged
    }
}

async fn execute(p: Pending, conn: Connection, mut revoked: watch::Receiver<bool>, _life: Arc<()>) {
    let Pending { owner, epoch, app_id, request_id, secret, mut reply } = p;
    let emit = |result| AppBetaReceipt {owner,epoch,app_id,request_id,result};
    if *revoked.borrow() || live_beta_owner(&conn) != Some(owner) || reply.is_closed() {
        let _ = reply.send(emit(AppBetaResult::SessionChanged)); return;
    }
    let Some(password) = secret.into_text() else {
        let _ = reply.send(emit(AppBetaResult::Unavailable)); return;
    };
    // This generated wire request is used once for the explicitly submitted
    // code. Never put it in a debug/error message or an app/PICS cache.
    let mut body = proto::CMsgClientCheckAppBetaPassword {
        app_id: Some(app_id), betapassword: Some(password), language: None,
    };
    // Connection::request assigns its own job source and waits for precisely
    // that target job, even though the response has no application identifier.
    let result = tokio::select! {
        biased;
        _ = revoked.changed() => Some(AppBetaResult::SessionChanged),
        _ = reply.closed() => None,
        response = conn.request(REQUEST_EMSG, &body) => Some(match response {
            Ok(mut packet) => {
                let result = decode_metadata(packet.emsg, &packet.body);
                packet.body.fill(0); // best-effort clearing of this owned packet
                result
            }
            Err(net::Error::Timeout) => AppBetaResult::TimedOut,
            Err(_) => AppBetaResult::Unavailable,
        }),
    };
    if let Some(value) = body.betapassword.take() {
        value.into_bytes().fill(0); // best-effort; transport buffers have their own lifetime
    }
    if let Some(result) = result.filter(|_| !reply.is_closed()) {
        // Hold the generation read guard through publication. Observe
        // transport liveness as well: a reply may already be buffered when
        // the close occurs, before the actor can send the revocation.
        let revocation = revoked.borrow();
        let result = result_for_live_session(result, *revocation, live_beta_owner(&conn), owner);
        let _ = reply.send(emit(result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(tag: u8, bytes: &[u8]) -> Vec<u8> {
        assert!(bytes.len() < 128);
        [vec![tag, bytes.len() as u8], bytes.to_vec()].concat()
    }

    #[test]
    fn w13_beta_metadata_only_skips_sensitive_fields() {
        let mut entry = field(0x0a, b"fixture-preview");
        // Invalid UTF-8 in the unlisted field proves it was skipped by the
        // metadata decoder, not decoded as a string or exposed to the UI.
        entry.extend(field(0x12, &[0xff, 0xfe]));
        let bytes = [vec![0x08, 1], field(0x22, &entry)].concat();
        assert_eq!(decode_metadata(RESPONSE_EMSG, &bytes), AppBetaResult::Granted(vec!["fixture-preview".into()]));
        assert_eq!(decode_metadata(5450, &bytes), AppBetaResult::InvalidResponse);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &[0x08, 5]), AppBetaResult::Rejected);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &[0x08, 2]), AppBetaResult::Unavailable);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &[0x08, 1]), AppBetaResult::InvalidResponse);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &[0x08]), AppBetaResult::InvalidResponse);
        let invalid = [vec![0x08, 1], field(0x22, &field(0x0a, b"not/branch"))].concat();
        assert_eq!(decode_metadata(RESPONSE_EMSG, &invalid), AppBetaResult::InvalidResponse);
    }

    #[test]
    fn w13_beta_offline_or_retired_scope_never_dispatches() {
        let mut gate = BetaAccess::default();
        let conn = Connection::closed();
        let (request, mut reply) = AppBetaRequest::new(7, 11, 42, 1, "synthetic".into()).unwrap();
        gate.submit(request, 7, 12, &conn, false, |_| panic!("closed transport cannot authorize a request"));
        assert_eq!(reply.try_recv().unwrap().result, AppBetaResult::SessionChanged);
        assert!(gate.running.upgrade().is_none());
        let old = gate.revoked.subscribe();
        gate.retire();
        assert!(*old.borrow());
        assert!(!*gate.revoked.borrow());
    }

    #[test]
    fn w16_beta_revocation_retires_even_a_same_owner_and_hides_branch_debug() {
        let result = AppBetaResult::Granted(vec!["fixture-private-branch".to_owned()]);
        assert_eq!(format!("{result:?}"), "Granted(<private branches>)");
        assert_eq!(result_for_live_session(result.clone(), true, Some(7), 7), AppBetaResult::SessionChanged);
        assert_eq!(result_for_live_session(result.clone(), false, None, 7), AppBetaResult::SessionChanged);
        assert_eq!(result_for_live_session(result.clone(), false, Some(8), 7), AppBetaResult::SessionChanged);
        assert_eq!(result_for_live_session(result.clone(), false, Some(7), 7), result);
    }

    #[test]
    fn w53_beta_closed_transport_with_login_header_is_not_admitted() {
        let mut gate = BetaAccess::default();
        let conn = Connection::closed();
        conn.set_session(7, 11);
        assert!(conn.is_closed() && conn.is_logged_on());
        let (request, mut reply) = AppBetaRequest::new(7, 11, 42, 1, "synthetic".into()).unwrap();
        let mut catalog_consulted = false;
        gate.submit(request, 7, 11, &conn, true, |_| {
            catalog_consulted = true;
            false
        });
        let receipt = reply.try_recv().expect("synchronous retired transport receipt");
        assert_eq!(receipt.result, AppBetaResult::SessionChanged);
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7, 11, 42, 1));
        assert!(!catalog_consulted);
        assert_eq!(gate.last_request, 0);
        assert!(gate.running.upgrade().is_none());
    }

    #[test]
    fn w53_beta_buffered_grant_on_closed_transport_is_retired_before_actor_notification() {
        let conn = Connection::closed();
        conn.set_session(7, 11);
        let mut gate = BetaAccess::default();
        let old_generation = gate.revoked.subscribe();
        let packet = [vec![0x08, 1], field(0x22, &field(0x0a, b"fixture-preview"))].concat();
        let decoded = decode_metadata(RESPONSE_EMSG, &packet);
        assert!(matches!(decoded, AppBetaResult::Granted(_)));
        assert!(!*old_generation.borrow());
        assert_eq!(result_for_live_session(decoded.clone(), *old_generation.borrow(), live_beta_owner(&conn), 7),
            AppBetaResult::SessionChanged);
        gate.retire();
        assert!(*old_generation.borrow());
        let new_generation = gate.revoked.subscribe();
        assert_eq!(result_for_live_session(decoded.clone(), *old_generation.borrow(), Some(7), 7),
            AppBetaResult::SessionChanged);
        assert_eq!(result_for_live_session(decoded.clone(), *new_generation.borrow(), Some(7), 7), decoded);
    }

    #[test]
    fn w13_beta_command_clone_is_single_consumption() {
        let (request, mut recv) = AppBetaRequest::new(7, 11, 42, 3, "synthetic".into()).unwrap();
        let other = request.clone();
        assert_eq!(format!("{request:?}"), "AppBetaRequest(<redacted>)");
        request.reject(AppBetaResult::SessionChanged);
        other.reject(AppBetaResult::Granted(vec!["must-not-appear".into()]));
        let receipt = recv.try_recv().expect("synthetic one-shot");
        assert_eq!(receipt.result, AppBetaResult::SessionChanged);
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7,11,42,3));
    }

    #[test]
    fn w53_m46t_beta_populated_and_empty_results_keep_their_request_identity() {
        let new_pending = |app_id, request_id| {
            let (reply, recv) = oneshot::channel();
            (Pending { owner: 7, epoch: 11, app_id, request_id, secret: Secret(Vec::new()), reply }, recv)
        };
        let (old, mut old_recv) = new_pending(42, 10);
        let (current, mut current_recv) = new_pending(43, 11);
        // Complete the current response first. An empty success envelope is
        // not proof of any available branch and cannot reuse the old result.
        current.complete(decode_metadata(RESPONSE_EMSG, &[0x08, 1]));
        let receipt = current_recv.try_recv().expect("current application's empty reply");
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7, 11, 43, 11));
        assert_eq!(receipt.result, AppBetaResult::InvalidResponse);

        let old_packet = [vec![0x08, 1], field(0x22, &field(0x0a, b"fixture-preview"))].concat();
        old.complete(decode_metadata(RESPONSE_EMSG, &old_packet));
        let receipt = old_recv.try_recv().expect("late original application reply");
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7, 11, 42, 10));
        assert_eq!(receipt.result, AppBetaResult::Granted(vec!["fixture-preview".into()]));
        assert_eq!(current_recv.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }


    #[test]
    fn w53_m48u_beta_cancelled_old_target_does_not_spend_the_new_attempt() {
        let mut gate = BetaAccess::default();
        gate.last_request = 5;
        let (old_request, old_reply) =
            AppBetaRequest::new(7, 11, 42, 6, "synthetic-old".into()).unwrap();
        let queued_clone = old_request.clone();
        drop(old_reply); // Back/target switch retired this visit before dispatch.
        let conn = Connection::closed();
        conn.set_session(7, 11);
        gate.submit(old_request, 7, 11, &conn, true, |_| {
            panic!("a retired edit must not consult the catalog")
        });
        assert_eq!(gate.last_request, 5);
        assert!(gate.running.upgrade().is_none());
        assert!(queued_clone.take().is_none());

        // The new target is not optimistic: preserve its own terminal reason
        // even though the stale login header still identifies the same owner.
        let (next_request, mut next_reply) =
            AppBetaRequest::new(7, 11, 43, 7, "synthetic-current".into()).unwrap();
        gate.submit(next_request, 7, 11, &conn, true, |_| {
            panic!("an offline target must not consult the catalog")
        });
        let receipt = next_reply.try_recv().expect("current target terminal receipt");
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7, 11, 43, 7));
        assert_eq!(receipt.result, AppBetaResult::SessionChanged);
        assert_eq!(next_reply.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }

    #[test]
    fn w53_m48u_beta_late_old_denial_is_not_a_result_for_the_new_visit() {
        let (old, old_recv) =
            AppBetaRequest::new(7, 11, 42, 6, "synthetic-old".into()).unwrap();
        let (next, mut next_recv) =
            AppBetaRequest::new(7, 12, 43, 7, "synthetic-current".into()).unwrap();
        let old = old.take().expect("original in-flight request");
        let next = next.take().expect("new in-flight request");
        drop(old_recv); // The old check was already admitted when the UI left.
        let denied = decode_metadata(RESPONSE_EMSG, &[0x08, 15]);
        assert_eq!(denied, AppBetaResult::Rejected);
        old.complete(denied);
        assert_eq!(next_recv.try_recv(), Err(oneshot::error::TryRecvError::Empty));

        let packet = [vec![0x08, 1], field(0x22, &field(0x0a, b"fixture-current"))].concat();
        let result = decode_metadata(RESPONSE_EMSG, &packet);
        next.complete(result);
        let receipt = next_recv.try_recv().expect("new visit response");
        assert_eq!((receipt.owner, receipt.epoch, receipt.app_id, receipt.request_id), (7, 12, 43, 7));
        assert_eq!(receipt.result, AppBetaResult::Granted(vec!["fixture-current".into()]));
        assert_eq!(next_recv.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }
    #[test]
    fn m54j_mixed_authorization_is_not_a_partial_grant_even_when_old_app_finishes_late() {
        let packet = |names: &[&[u8]]| {
            let mut result = vec![0x08, 1];
            for name in names {
                result.extend(field(0x22, &field(0x0a, name)));
            }
            result
        };
        let a: &[u8] = b"fixture-alpha";
        let z: &[u8] = b"fixture-zeta";
        let mixed = packet(&[a, b"not/branch", z]);
        let valid = packet(&[z, a, z]);
        let ordered = packet(&[a, z]);
        let expected = AppBetaResult::Granted(vec!["fixture-alpha".into(), "fixture-zeta".into()]);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &valid), expected);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &ordered), expected);
        assert_eq!(decode_metadata(RESPONSE_EMSG, &mixed), AppBetaResult::InvalidResponse,
            "a valid entry before an invalid sibling does not authorize a partial grant");
        assert_eq!(decode_metadata(RESPONSE_EMSG, &packet(&[z, b"public"])), AppBetaResult::InvalidResponse);

        // Two actual one-shot mailboxes, different app/request IDs; the
        // current app's incomplete authorization is never repaired by the
        // old app's legitimate late metadata, including same display names.
        let pending = |app_id, request_id| {
            let (reply, recv) = oneshot::channel();
            (Pending { owner: 7, epoch: 11, app_id, request_id,
                secret: Secret(Vec::new()), reply }, recv)
        };
        let (old, old_recv) = pending(40, 91);
        let (current, mut current_recv) = pending(41, 92);
        drop(old_recv);
        current.complete(decode_metadata(RESPONSE_EMSG, &mixed));
        let got = current_recv.try_recv().expect("current app terminal metadata");
        assert_eq!((got.owner, got.epoch, got.app_id, got.request_id), (7, 11, 41, 92));
        assert_eq!(got.result, AppBetaResult::InvalidResponse);
        old.complete(decode_metadata(RESPONSE_EMSG, &valid));
        assert_eq!(current_recv.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }


}
