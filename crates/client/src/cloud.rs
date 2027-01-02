//! Steam Cloud: keeps a game's saves the same on every PC, like Steam does.
//!
//! Two kinds of games:
//! - games that save through Steam's API keep files in
//!   `<Steam>/userdata/<account>/<app>/remote/`;
//! - Auto-Cloud games save into their own folders, which their app info
//!   lists (e.g. `%WinMyDocuments%My Games/Foo/*.sav`).
//!
//! Before a game starts, newer cloud files are downloaded; after it closes,
//! changed files are uploaded. A small record of the last sync tells
//! "changed here", "changed in the cloud" and "changed in both" (a conflict
//! the player decides) apart. Local files are backed up before replacing.

use model::{AppId, CloudConfig, CloudConflict, CloudReport};
use net::Connection;
use proto::*;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod review;
mod space;
pub(crate) mod ownership;
pub(crate) use review::Review;
pub use review::{
    BackupEntry, BackupReceipt, ConflictChoice, RestoreOutcome, restore_from_backup,
};

/// An unknown quota is never a fabricated zero. A successful server read may
/// legitimately report zero used bytes. A PICS limit is separate from telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloudCapacitySource { #[default] Unknown, Measured, Configured }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloudCapacity {
    pub used: Option<u64>,
    pub limit: Option<u64>,
    pub used_source: CloudCapacitySource,
    pub limit_source: CloudCapacitySource,
}

impl CloudCapacity {
    /// Only the caller holding a fresh, admitted report may pass it here.
    pub fn from_fresh_report(config: Option<&CloudConfig>, report: Option<&CloudReport>) -> Self {
        Self::from_fresh_report_with_quota(config, report, None)
    }

    /// A limit from the same admitted report read; Some(0) is a real response,
    /// not a legacy sentinel. Never carry an observation across a read/session.
    pub fn from_fresh_report_with_quota(
        config: Option<&CloudConfig>, report: Option<&CloudReport>, applied_limit: Option<u64>,
    ) -> Self {
        use CloudCapacitySource::*;
        let configured = config.map(|c| c.quota).filter(|n| *n > 0);
        let fresh = report.filter(|r| r.app_id != 0 && r.finished != 0 && r.errors.is_empty()
            && !r.review_changed && r.uploaded == 0 && r.downloaded == 0
            && r.cloud_files as usize == r.files.len());
        // The legacy aggregate cannot establish that a nonempty listing was
        // complete. A real quota usage field is independent of the file sizes.
        let used = fresh
            .filter(|r| r.cloud_usage_reported_by_quota
                || (!r.cloud_list_size_incomplete
                    && r.files.iter().all(|f| f.reported_size().is_some())))
            .map(|r| r.cloud_bytes);
        // CloudReport's legacy integer cannot express an explicit zero limit
        // versus an absent RPC field. Positive server limits are authoritative;
        // in the ambiguous case label positive PICS fallback as configured.
        let measured_limit = fresh.and_then(|r| applied_limit.or_else(|| (r.quota_bytes != 0).then_some(r.quota_bytes)));
        Self {
            used, limit: measured_limit.or(configured),
            used_source: if used.is_some() { Measured } else { Unknown },
            limit_source: if measured_limit.is_some() { Measured }
                else if configured.is_some() { Configured } else { Unknown },
        }
    }
}

/// Pure account metadata: neither request nor response contains a filesystem path.
/// Missing fields are not zero. Available bytes are derived only from the same reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropertiesQuota {
    pub used: Option<u64>,
    pub limit: Option<u64>,
}
impl PropertiesQuota {
    pub fn available(self) -> Option<u64> { self.limit?.checked_sub(self.used?) }
}
impl From<CCloudClientGetAppQuotaUsageResponse> for PropertiesQuota {
    fn from(r: CCloudClientGetAppQuotaUsageResponse) -> Self {
        Self { used: r.existing_bytes, limit: r.max_num_bytes }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertiesQuotaStatus { Pending, Ready(PropertiesQuota), Failed }

/// A new, unforgeable observation per Properties visit or deliberate retry. The
/// state owns the strong token; actors and receipts cannot prolong the visit.
#[derive(Clone, Debug)]
pub struct PropertiesQuotaTicket {
    pub(crate) owner: model::SteamId,
    pub(crate) epoch: u64,
    pub(crate) app: AppId,
    pub(crate) lease: std::sync::Weak<std::sync::atomic::AtomicBool>,
}
impl PropertiesQuotaTicket {
    pub(crate) fn current(&self, owner: model::SteamId, epoch: u64) -> bool {
        owner != 0 && epoch != 0 && self.app != 0 && self.owner == owner && self.epoch == epoch
            && self.lease.upgrade().is_some_and(|live| live.load(std::sync::atomic::Ordering::Acquire))
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch && self.app == other.app
            && self.lease.ptr_eq(&other.lease)
    }
}

/// Optional fields reported together by the same quota response. File counts
/// do not stand in for byte telemetry, and absence is not zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropertiesQuotaReadout {
    pub bytes: PropertiesQuota,
    pub existing_files: Option<u32>,
    pub max_files: Option<u32>,
}

/// Result of one scoped quota read, not a cache or permission receipt. The
/// actor must still admit the ticket and permit before publishing any result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropertiesQuotaOutcome {
    /// Both byte fields are present; the optional file-count pair may be absent.
    Complete(PropertiesQuotaReadout),
    /// Some fields are present but a byte field or one reported file count is missing.
    Partial(PropertiesQuotaReadout),
    /// A successful response with no quota fields, not a transport failure.
    Empty,
    /// The reported usage exceeds its reported limit in at least one pair.
    /// Keep the observations; do not infer a server or on-device root cause.
    Conflict(PropertiesQuotaReadout),
    TimedOut,
    ServerUnavailable,
    TransportUnavailable,
    /// Local catalog or QA admission prevented sending or publishing a read.
    ScopeUnavailable,
    PermissionDenied,
    IdentityLost,
    InvalidReply,
    RequestFailed,
}

impl PropertiesQuotaOutcome {
    fn from_reply(reply: CCloudClientGetAppQuotaUsageResponse) -> Self {
        let readout = PropertiesQuotaReadout {
            existing_files: reply.existing_files,
            max_files: reply.max_num_files,
            bytes: reply.into(),
        };
        Self::from_readout(readout)
    }

    fn from_readout(readout: PropertiesQuotaReadout) -> Self {
        let bytes = (readout.bytes.used, readout.bytes.limit);
        let files = (readout.existing_files, readout.max_files);
        if (bytes, files) == ((None, None), (None, None)) {
            Self::Empty
        } else if matches!(bytes, (Some(used), Some(limit)) if used > limit)
            || matches!(files, (Some(used), Some(limit)) if used > limit)
        {
            Self::Conflict(readout)
        } else if matches!(bytes, (Some(_), Some(_)))
            && matches!(files, (None, None) | (Some(_), Some(_)))
        {
            Self::Complete(readout)
        } else {
            Self::Partial(readout)
        }
    }

    pub(crate) fn from_legacy(quota: Option<PropertiesQuota>) -> Self {
        match quota {
            Some(bytes) => Self::from_readout(PropertiesQuotaReadout {
                bytes, existing_files: None, max_files: None,
            }),
            None => Self::RequestFailed,
        }
    }

    fn legacy(self) -> Option<PropertiesQuota> {
        match self {
            Self::Complete(r) | Self::Partial(r) | Self::Conflict(r) => Some(r.bytes),
            Self::Empty => Some(PropertiesQuota { used: None, limit: None }),
            _ => None,
        }
    }
}

/// Visit-local typed state. Pending is not a transport result. The legacy
/// projection is kept for existing consumers, but never drives the real page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropertiesQuotaReadStatus {
    Pending,
    Finished(PropertiesQuotaOutcome),
}
impl PropertiesQuotaReadStatus {
    pub fn can_retry(self) -> bool {
        !matches!(self, Self::Pending | Self::Finished(
            PropertiesQuotaOutcome::Complete(_) | PropertiesQuotaOutcome::PermissionDenied
                | PropertiesQuotaOutcome::IdentityLost
        ))
    }

    pub(crate) fn legacy(self) -> PropertiesQuotaStatus {
        match self {
            Self::Pending => PropertiesQuotaStatus::Pending,
            Self::Finished(outcome) => outcome.legacy()
                .map_or(PropertiesQuotaStatus::Failed, PropertiesQuotaStatus::Ready),
        }
    }
}

const PROPERTIES_QUOTA_METHOD: &str = "Cloud.ClientGetAppQuotaUsage#1";
const PROPERTIES_QUOTA_DEADLINE: Duration = Duration::from_secs(15);

fn properties_quota_scope(
    ticket: &PropertiesQuotaTicket,
    owner: model::SteamId,
    logged_on: bool,
    closed: bool,
) -> Result<(), PropertiesQuotaOutcome> {
    // Retain the existing lease check and both connection checks. The actor,
    // not this transport, owns the current launch epoch and revocable permit.
    if !ticket.current(owner, ticket.epoch) || !logged_on {
        Err(PropertiesQuotaOutcome::IdentityLost)
    } else if closed {
        Err(PropertiesQuotaOutcome::TransportUnavailable)
    } else {
        Ok(())
    }
}

fn properties_quota_error(error: net::Error) -> PropertiesQuotaOutcome {
    use net::{Error, ErrorClass, eresult};
    use PropertiesQuotaOutcome::*;

    const ERESULT_TIMEOUT: i32 = 16;
    // Use codes and variants only, not server-provided strings. AccessDenied
    // alone is not evidence that the currently held identity changed.
    match error {
        Error::EResult(ERESULT_TIMEOUT, _) => TimedOut,
        Error::EResult(eresult::ACCESS_DENIED | eresult::ACCOUNT_LOGON_DENIED, _) => PermissionDenied,
        Error::EResult(eresult::EXPIRED | eresult::LOGGED_IN_ELSEWHERE
            | eresult::LOGON_SESSION_REPLACED, _) => IdentityLost,
        other => match other.classify() {
            ErrorClass::Timeout => TimedOut,
            ErrorClass::ServiceTransient => ServerUnavailable,
            ErrorClass::TransportDrop | ErrorClass::ProxyDrop | ErrorClass::ProxyGateway
            | ErrorClass::NoServers | ErrorClass::Tls => TransportUnavailable,
            ErrorClass::Protocol | ErrorClass::TruncatedFrame => InvalidReply,
            _ => RequestFailed,
        },
    }
}

async fn read_properties_quota_once<F>(
    app: AppId,
    deadline: Duration,
    scope: impl Fn() -> Result<(), PropertiesQuotaOutcome>,
    call: impl FnOnce(&'static str, CCloudClientGetAppQuotaUsageRequest) -> F,
) -> PropertiesQuotaOutcome
where
    F: std::future::Future<Output = net::Result<CCloudClientGetAppQuotaUsageResponse>>,
{
    if let Err(outcome) = scope() {
        return outcome;
    }
    let request = CCloudClientGetAppQuotaUsageRequest { appid: Some(app) };
    let reply = tokio::time::timeout(deadline, call(PROPERTIES_QUOTA_METHOD, request)).await;
    // Retired or disconnected scope takes precedence over a late result or error.
    if let Err(outcome) = scope() {
        return outcome;
    }
    match reply {
        Ok(Ok(reply)) => PropertiesQuotaOutcome::from_reply(reply),
        Ok(Err(error)) => properties_quota_error(error),
        Err(_) => PropertiesQuotaOutcome::TimedOut,
    }
}

/// Typed downstream entry point, after the existing actor's quota permission
/// preflight. One RPC only; no list, scan, mutation, caching or retry.
pub(crate) async fn properties_quota_rpc_outcome(
    conn: &Connection,
    ticket: &PropertiesQuotaTicket,
) -> PropertiesQuotaOutcome {
    read_properties_quota_once(
        ticket.app,
        PROPERTIES_QUOTA_DEADLINE,
        || properties_quota_scope(ticket, conn.steam_id(), conn.is_logged_on(), conn.is_closed()),
        |method, request| async move { conn.call(method, &request).await },
    ).await
}

/// Legacy projection retained for Option-based callers. Do not send this
/// alongside the typed route: successful empty remains ready-but-unknown.
#[allow(dead_code)]
pub(crate) async fn properties_quota_rpc(
    conn: &Connection,
    ticket: &PropertiesQuotaTicket,
) -> Option<PropertiesQuota> {
    properties_quota_rpc_outcome(conn, ticket).await.legacy()
}

#[cfg(test)]
mod w52_properties_quota_outcome_tests {
    use super::*;
    use PropertiesQuotaOutcome::*;
    use std::cell::Cell;
    use std::future::{pending, ready};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    type Reply = CCloudClientGetAppQuotaUsageResponse;

    async fn fake_packet(body: &[u8], code: Option<i32>) -> PropertiesQuotaOutcome {
        let packet = net::Packet {
            emsg: 0,
            header: CMsgProtoBufHeader { eresult: code, ..Default::default() },
            body: body.to_vec(),
        };
        let calls = Cell::new(0);
        let outcome = read_properties_quota_once(10, PROPERTIES_QUOTA_DEADLINE, || Ok(()), |method, req| {
            calls.set(calls.get() + 1);
            assert_eq!(method, "Cloud.ClientGetAppQuotaUsage#1");
            assert_eq!(req.appid, Some(10));
            // Same envelope check and protobuf decoder as the real Connection::call.
            ready(packet.check().and_then(|reply| reply.body::<Reply>()))
        }).await;
        assert_eq!(calls.get(), 1);
        outcome
    }

    #[tokio::test]
    async fn w52_quota_fake_wire_preserves_blank_partial_and_explicit_zero() {
        let blank = PropertiesQuota { used: None, limit: None };
        let zero = PropertiesQuota { used: Some(0), limit: Some(0) };
        let empty = fake_packet(&[], Some(net::eresult::OK)).await;
        assert_eq!(empty, Empty);
        assert_eq!(empty.legacy(), Some(blank));
        let usage_only = fake_packet(&[0x10, 0], Some(net::eresult::OK)).await;
        assert!(matches!(usage_only, Partial(r) if r.bytes.used == Some(0) && r.bytes.limit.is_none()));
        let limit_only = fake_packet(&[0x20, 0], Some(net::eresult::OK)).await;
        assert!(matches!(limit_only, Partial(r) if r.bytes.used.is_none() && r.bytes.limit == Some(0)));
        let count_only = fake_packet(&[0x08, 0, 0x18, 5], Some(net::eresult::OK)).await;
        assert!(matches!(count_only, Partial(r) if r.bytes == blank
            && r.existing_files == Some(0) && r.max_files == Some(5)));
        let zero_quota = fake_packet(&[0x10, 0, 0x20, 0], Some(net::eresult::OK)).await;
        assert!(matches!(zero_quota, Complete(r) if r.bytes == zero));
        assert_eq!(zero_quota.legacy().and_then(PropertiesQuota::available), Some(0));
        let partial_counts = fake_packet(&[0x08, 0, 0x10, 0, 0x20, 0], Some(net::eresult::OK)).await;
        assert!(matches!(partial_counts, Partial(r) if r.bytes == zero && r.max_files.is_none()));
    }

    #[tokio::test]
    async fn w52_quota_fake_wire_does_not_masquerade_as_an_ordinary_zero() {
        let over = fake_packet(&[0x10, 9, 0x20, 8], Some(net::eresult::OK)).await;
        assert!(matches!(over, Conflict(r) if r.bytes.used == Some(9) && r.bytes.limit == Some(8)));
        assert_eq!(over.legacy().and_then(PropertiesQuota::available), None);
        let exhausted = fake_packet(&[0x10, 8, 0x20, 8], Some(net::eresult::OK)).await;
        assert!(matches!(exhausted, Complete(_)));
        assert_eq!(exhausted.legacy().and_then(PropertiesQuota::available), Some(0));
        let files_over = fake_packet(&[0x08, 2, 0x10, 1, 0x18, 1, 0x20, 6], Some(net::eresult::OK)).await;
        assert!(matches!(files_over, Conflict(r) if r.existing_files == Some(2) && r.max_files == Some(1)));
        assert_eq!(files_over.legacy().and_then(PropertiesQuota::available), Some(5));
    }

    #[tokio::test]
    async fn w52_quota_fake_errors_are_bounded_and_not_empty() {
        for (code, expected) in [
            (Some(net::eresult::SERVICE_UNAVAILABLE), ServerUnavailable),
            (Some(net::eresult::TRY_ANOTHER_CM), ServerUnavailable),
            (Some(16), TimedOut),
            (Some(net::eresult::EXPIRED), IdentityLost),
            (Some(net::eresult::LOGON_SESSION_REPLACED), IdentityLost),
            (Some(net::eresult::ACCESS_DENIED), PermissionDenied),
            (Some(net::eresult::ACCOUNT_LOGON_DENIED), PermissionDenied),
            (None, RequestFailed),
        ] {
            let result = fake_packet(&[], code).await;
            assert_eq!(result, expected);
            assert_eq!(result.legacy(), None);
        }
        assert_eq!(fake_packet(&[0x10, 0x80], Some(net::eresult::OK)).await, InvalidReply);
        assert_eq!(properties_quota_error(net::Error::Disconnected), TransportUnavailable);
        assert_eq!(properties_quota_error(net::Error::Timeout), TimedOut);
        assert_eq!(properties_quota_error(net::Error::EResult(
            net::eresult::FAIL, "untrusted fixture: request timed out".into(),
        )), RequestFailed);
    }

    #[tokio::test]
    async fn w52_quota_fake_deadline_does_not_retry() {
        let calls = Cell::new(0);
        let checks = Cell::new(0);
        let outcome = read_properties_quota_once(10, Duration::ZERO, || {
            checks.set(checks.get() + 1);
            Ok(())
        }, |_, _| {
            calls.set(calls.get() + 1);
            pending::<net::Result<Reply>>()
        }).await;
        assert_eq!(outcome, TimedOut);
        assert_eq!((calls.get(), checks.get()), (1, 2));
    }

    #[tokio::test]
    async fn w52_quota_fake_scope_rejects_before_request_and_after_reply() {
        let live = Arc::new(AtomicBool::new(true));
        let ticket = PropertiesQuotaTicket {
            owner: 7, epoch: 4, app: 10, lease: Arc::downgrade(&live),
        };
        assert!(!ticket.current(7, 5), "actor still owns epoch admission");
        let calls = Cell::new(0);
        for (owner, logged_on, closed, expected) in [
            (8, true, false, IdentityLost),
            (7, false, false, IdentityLost),
            (7, true, true, TransportUnavailable),
        ] {
            let result = read_properties_quota_once(ticket.app, PROPERTIES_QUOTA_DEADLINE,
                || properties_quota_scope(&ticket, owner, logged_on, closed),
                |_, _| {
                    calls.set(calls.get() + 1);
                    ready(Ok(Reply::default()))
                },
            ).await;
            assert_eq!(result, expected);
        }
        assert_eq!(calls.get(), 0);
        let result = read_properties_quota_once(ticket.app, PROPERTIES_QUOTA_DEADLINE,
            || properties_quota_scope(&ticket, 7, true, false),
            |_, _| async {
                calls.set(calls.get() + 1);
                live.store(false, Ordering::Release);
                Ok(Reply { existing_bytes: Some(0), max_num_bytes: Some(0), ..Default::default() })
            },
        ).await;
        assert_eq!(result, IdentityLost);
        assert_eq!(result.legacy(), None);
        assert_eq!(calls.get(), 1);
    }
}

fn apply_quota_readout(report: &mut CloudReport, q: CCloudClientGetAppQuotaUsageResponse) -> Option<u64> {
    if let Some(limit) = q.max_num_bytes { report.quota_bytes = limit; }
    // Presence matters: explicit zero overrides the list total; absent retains it.
    if let Some(used) = q.existing_bytes {
        report.cloud_bytes = used;
        report.cloud_usage_reported_by_quota = true;
    }
    q.max_num_bytes
}

#[cfg(test)]
mod w13_capacity_tests {
    use super::*;
    #[test]
    fn w14_interruption_reasons_do_not_invent_rollback_or_cancel(){
        for issue in [CloudIssue::Interrupted,CloudIssue::PermissionChanged,CloudIssue::SessionChanged,CloudIssue::Cancelled] {
            let report=CloudReport{app_id:9,errors:vec![(String::new(),issue.interruption_reason().into())],..Default::default()};
            assert_eq!(CloudIssue::from_report(&report),Some(issue));
            assert_eq!(CloudIssue::from_choice_failure(issue.interruption_reason()),issue);
        }
        let report=CloudReport{app_id:9,errors:vec![("synthetic/cancelled".into(),"server failure".into())],..Default::default()};
        assert_eq!(CloudIssue::from_report(&report),Some(CloudIssue::Failed));
        assert_eq!(CloudIssue::from_choice_failure("synthetic cancelled"),CloudIssue::Failed);
    }
    #[test]
    fn w43_partial_listing_usage_is_unknown_until_quota_reports_usage() {
        let mut report = CloudReport {
            app_id: 9, finished: 1, cloud_files: 2, cloud_bytes: 17,
            cloud_list_size_incomplete: true,
            files: vec![
                model::CloudFile { name: "absent".into(), ..Default::default() },
                model::CloudFile { name: "known".into(), size: 17, size_reported: true, ..Default::default() },
            ],
            ..Default::default()
        };
        let mut legacy = report.clone();
        legacy.cloud_list_size_incomplete = false; // absent evidence on an older report
        legacy.files[0].size = 7;
        legacy.cloud_bytes = 24;
        assert_eq!(legacy.files[0].size_for_display(), Some(7));
        assert_eq!(CloudCapacity::from_fresh_report(None, Some(&legacy)).used, None);
        legacy.files[0].size_reported = true;
        assert_eq!(CloudCapacity::from_fresh_report(None, Some(&legacy)).used, Some(24));

        let limit = apply_quota_readout(&mut report, CCloudClientGetAppQuotaUsageResponse {
            max_num_bytes: Some(40), ..Default::default()
        });
        let partial = CloudCapacity::from_fresh_report_with_quota(None, Some(&report), limit);
        assert_eq!((partial.used, partial.used_source), (None, CloudCapacitySource::Unknown));
        assert_eq!(partial.limit, Some(40));
        assert_eq!(report.cloud_bytes, 17, "the legacy numeric path is unchanged");

        let limit = apply_quota_readout(&mut report, CCloudClientGetAppQuotaUsageResponse {
            max_num_bytes: Some(40), existing_bytes: Some(0), ..Default::default()
        });
        let measured = CloudCapacity::from_fresh_report_with_quota(None, Some(&report), limit);
        assert_eq!((measured.used, measured.used_source), (Some(0), CloudCapacitySource::Measured));
        assert!(report.cloud_list_size_incomplete);
        assert_eq!(report.files[0].reported_size(), None, "quota usage is not a per-file proof");
    }

    #[test]
    fn explicit_zero_usage_overrides_file_list_and_absence_keeps_measured_list() {
        let mut report = CloudReport { app_id: 9, finished: 1, cloud_bytes: 17,
            ..Default::default() };
        let absent = apply_quota_readout(&mut report, CCloudClientGetAppQuotaUsageResponse::default());
        assert_eq!(report.cloud_bytes, 17);
        assert_eq!(absent, None);
        assert_eq!(CloudCapacity::from_fresh_report_with_quota(None, Some(&report), absent).limit, None);
        let zero = apply_quota_readout(&mut report, CCloudClientGetAppQuotaUsageResponse {
            max_num_bytes: Some(0), ..Default::default()
        });
        let configured = CloudConfig { quota: 100, ..Default::default() };
        let capacity = CloudCapacity::from_fresh_report_with_quota(Some(&configured), Some(&report), zero);
        assert_eq!((capacity.limit, capacity.limit_source), (Some(0), CloudCapacitySource::Measured));
        assert_eq!(CloudCapacity::from_fresh_report_with_quota(None, None, zero).limit, None);
        apply_quota_readout(&mut report, CCloudClientGetAppQuotaUsageResponse {
            existing_bytes: Some(0), max_num_bytes: Some(40), ..Default::default()
        });
        let result = CloudCapacity::from_fresh_report(None, Some(&report));
        assert_eq!(result.used, Some(0));
        assert_eq!(result.limit, Some(40));
        assert_eq!(result.used_source, CloudCapacitySource::Measured);
        assert_eq!(result.limit_source, CloudCapacitySource::Measured);
        // The report's quota is read before transfer: no stale "current" capacity
        // can be shown after writes/downloads without a new Check.
        report.uploaded = 1;
        assert_eq!(CloudCapacity::from_fresh_report(None, Some(&report)).used, None);
        report.uploaded = 0;
        report.errors.push((String::new(), "Couldn't reach Steam Cloud: operation timed out".into()));
        assert_eq!(CloudIssue::from_report(&report), Some(CloudIssue::Timeout));
        assert_eq!(CloudCapacity::from_fresh_report(None, Some(&report)).used, None);
        assert_eq!(CloudCapacity::from_fresh_report(None, Some(&report)).limit, None);
    }
}

/// Identity of one actor-owned pending-save read. A SteamID alone cannot
/// identify the login, connection, or read which produced the two lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloudPendingKey {
    pub owner: model::SteamId,
    pub login_epoch: u64,
    pub connection: u64,
    pub read: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudPendingPublication {
    pub key: CloudPendingKey,
    pub state: CloudPendingPublicationState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudPendingPublicationState {
    Loading,
    Failed,
    Ready {
        pending: std::collections::BTreeSet<AppId>,
        owned: std::collections::BTreeSet<AppId>,
    },
}

/// Projection of the currently applied pair, not an intersection of the
/// legacy untagged events. Ready is the only state with names or actions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CloudPendingReadout {
    #[default]
    Unauthenticated,
    Loading,
    Failed,
    Stale,
    Ready {
        key: CloudPendingKey,
        apps: std::collections::BTreeSet<AppId>,
    },
}

impl CloudPendingReadout {
    pub fn ready(&self) -> Option<(CloudPendingKey, &std::collections::BTreeSet<AppId>)> {
        match self {
            Self::Ready { key, apps } => Some((*key, apps)),
            _ => None,
        }
    }
}

/// Presentation must not convert interruption or failure into a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudIssue { Interrupted, PermissionChanged, SessionChanged, Cancelled, Timeout, Failed, ReviewChanged }

impl CloudIssue {
    /// Fixed actor-controlled descriptions. An interrupted job is not proof
    /// that its writes were rolled back, nor that the user requested cancel.
    pub fn interruption_reason(self)->&'static str {
        match self {
            Self::PermissionChanged=>"Cloud permission or target changed; operation interrupted.",
            Self::SessionChanged=>"Connection changed; cloud operation interrupted.",
            Self::Cancelled=>"Cloud operation was cancelled before I/O",
            _=>"Steam Cloud sync was interrupted.",
        }
    }
    pub fn from_choice_failure(reason:&str)->Self{
        match reason {
            "Cloud permission or target changed; operation interrupted." |
            "Cloud policy changed; continuation was stopped."=>Self::PermissionChanged,
            "Connection changed; cloud operation interrupted." |
            "Connection changed. The sync result may be unknown; no launch will continue."=>Self::SessionChanged,
            "Cloud operation was cancelled before I/O"=>Self::Cancelled,
            "Steam Cloud sync was interrupted."|"Cloud operation not started or interrupted."=>Self::Interrupted,
            _=>Self::Failed,
        }
    }
    pub fn from_report(report: &CloudReport) -> Option<Self> {
        if report.errors.is_empty() {
            return report.review_changed.then_some(Self::ReviewChanged);
        }
        // Match protocol-controlled reasons, never path or account payloads.
        let reason = report.errors.first()?.1.to_ascii_lowercase();
        if reason == "cloud operation was cancelled before i/o" {
            Some(Self::Cancelled)
        } else if reason == "cloud permission or target changed; operation interrupted."
            || reason == "cloud policy changed; continuation was stopped." {
            Some(Self::PermissionChanged)
        } else if reason == "connection changed; cloud operation interrupted."
            || reason == "connection changed. the sync result may be unknown; no launch will continue." {
            Some(Self::SessionChanged)
        } else if reason == CANCELLED.to_ascii_lowercase()
            || reason == "steam cloud sync was interrupted."
            || reason == "cloud operation not started or interrupted."
            || reason == "steam cloud disconnected during the check. refresh after reconnecting." {
            Some(Self::Interrupted)
        } else if reason.contains("timed out") || reason.contains("timeout") {
            Some(Self::Timeout)
        } else { Some(Self::Failed) }
    }
}

/// Frontends can bind only to a live policy for one authenticated client/login.
/// A clone contains no path, filename, save bytes, or authorization to transfer.
#[derive(Clone)]
pub struct CloudRuntimeView(pub(crate) std::sync::Weak<std::sync::Mutex<CloudRuntimeSummary>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudRunResult { Checked, Transferred, Conflicts, Failed, Changed }
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackupInventory { #[default] Unchecked, Scanning, Verified(usize), Unavailable }

#[derive(Clone, Debug, Default)]
pub struct CloudRuntimeSummary {
    pub owner: model::SteamId,
    pub online: bool,
    pub root_generation: u64,
    pub active: std::collections::BTreeSet<AppId>,
    pub conflicts: std::collections::BTreeSet<AppId>,
    // Compatibility projection: None is not zero. The full paired readout
    // distinguishes stale, failed and not-yet-applied reads.
    pub pending: Option<std::collections::BTreeSet<AppId>>,
    pub pending_readout: CloudPendingReadout,
    pub last: Option<(AppId, u64, CloudRunResult)>,
    // A later no-op check is not the last successful transfer.
    pub last_transfer: Option<(AppId, u64)>,
    pub backups: BackupInventory,
    pub backup_apps: std::collections::BTreeSet<AppId>,
    pub(crate) awaiting_queue_owner: bool,
}

fn runtime_cloud_report_admitted(before: &crate::State, report: &CloudReport, held: bool) -> bool {
    if held && before.current_cloud_launch_review_scope(report).is_none() {
        return false;
    }
    let app = report.app_id;
    before.cloud_pending_readout_stamp(app).is_some()
        || before.cloud_review_origins.get(&app).is_some_and(|(key, _)|
            report.review.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(key, r)))
}

impl CloudRuntimeView {
    pub fn snapshot(&self) -> Option<CloudRuntimeSummary> {
        let cell = self.0.upgrade()?;
        let summary = cell.lock().ok()?;
        (summary.owner != 0).then(|| summary.clone())
    }

    pub fn same_login(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }

    /// Observe only events admitted by this client's login gate. File data and
    /// errors stay in State; they are never copied into process-wide UI state.
    pub(crate) fn observe(&self, before: &crate::State, event: &crate::Event) {
        let Some(cell) = self.0.upgrade() else { return };
        let Ok(mut s) = cell.lock() else { return };
        use crate::{Event, Link};
        if let Event::LoggedIn { steam_id, account } = event {
            if *steam_id != 0 && s.owner == *steam_id && account != "demo" {
                s.online = before.online();
                s.active.clear();
                s.conflicts.clear();
                s.pending = None;
                s.pending_readout = before.cloud_pending_readout_after(event);
                s.last = None;
                s.last_transfer = None;
                s.awaiting_queue_owner = false;
            }
            return
        }
        if before.steam_id != s.owner || s.owner == 0 ||
            before.phase != crate::state::Phase::LoggedIn || before.account == "demo" { return }
        if matches!(event, Event::Link(_) | Event::CloudPendingPaired(_)) {
            let next = before.cloud_pending_readout_after(event);
            s.pending = next.ready().map(|(_, apps)| apps.clone());
            s.pending_readout = next;
        }
        match event {
            Event::Link(link) => {
                s.online = *link == Link::Online;
                if !s.online {
                    s.active.clear();
                    s.conflicts.clear();
                    s.awaiting_queue_owner = false;
                }
            }
            Event::CloudSyncing { app_id } if before.online() && *app_id != 0 => {
                s.online = true;
                s.conflicts.remove(app_id);
                s.active.insert(*app_id);
            }
            Event::CloudExitUploadRetired { owner, epoch, app_id, read }
                if before.pending_cloud_read_matches(*owner, *epoch, *app_id, *read) => {
                s.active.remove(app_id);
            }
            Event::CloudReport { report, held_launch } if before.online() && report.app_id != 0 => {
                // This observer runs before State::apply. An authenticated
                // event can still be stale for an individual game's retired
                // read or launch. Mirror State's exact report admission before
                // allowing it to revive conflicts or replace the summary.
                if !runtime_cloud_report_admitted(before, report, held_launch.is_some()) {
                    return;
                }
                s.online = true;
                s.active.remove(&report.app_id);
                s.conflicts.remove(&report.app_id);
                let result = if !report.errors.is_empty() { CloudRunResult::Failed }
                    else if report.review_changed { CloudRunResult::Changed }
                    else if !report.conflicts.is_empty() { CloudRunResult::Conflicts }
                    else if report.downloaded != 0 || report.uploaded != 0 { CloudRunResult::Transferred }
                    else { CloudRunResult::Checked };
                if report.errors.is_empty() && !report.conflicts.is_empty() {
                    s.conflicts.insert(report.app_id);
                }
                let finished = if report.finished == 0 { now() } else { report.finished };
                if result == CloudRunResult::Transferred { s.last_transfer = Some((report.app_id, finished)); }
                s.last = Some((report.app_id, finished, result));
            }
            _ => {}
        }
    }

    fn backup_root_current(&self, owner: model::SteamId, root_generation: u64) -> bool {
        self.0.upgrade()
            .and_then(|cell| cell.lock().ok().map(|s| s.owner == owner && s.root_generation == root_generation))
            .unwrap_or(false)
    }

    fn finish_backup_refresh(
        &self,
        owner: model::SteamId,
        root_generation: u64,
        result: Result<(usize, std::collections::BTreeSet<AppId>), String>,
    ) {
        if let Some(cell) = self.0.upgrade() && let Ok(mut s) = cell.lock()
            && s.owner == owner && s.root_generation == root_generation
        {
            s.backup_apps.clear();
            s.backups = match result {
                Ok((count, ids)) => { s.backup_apps = ids; BackupInventory::Verified(count) }
                Err(_) => BackupInventory::Unavailable,
            };
        }
    }

    fn refresh_backups_with<F, D>(&self, scan: F, done: D)
    where
        F: FnOnce(model::SteamId, &dyn Fn() -> bool) -> Result<(usize, std::collections::BTreeSet<AppId>), String> + Send + 'static,
        D: FnOnce() + Send + 'static,
    {
        let Some(cell) = self.0.upgrade() else { return };
        let (owner, root_generation) = {
            let Ok(mut s) = cell.lock() else { return };
            if s.owner == 0 || s.backups == BackupInventory::Scanning { return }
            s.backups = BackupInventory::Scanning;
            (s.owner, s.root_generation)
        };
        let target = self.clone();
        if std::thread::Builder::new().name("cloud-backup-inventory".into()).spawn(move || {
            let active = || target.backup_root_current(owner, root_generation);
            let result = scan(owner, &active);
            target.finish_backup_refresh(owner, root_generation, result);
            done();
        }).is_err() && let Ok(mut s) = cell.lock()
            && s.owner == owner && s.root_generation == root_generation
        {
            s.backups = BackupInventory::Unavailable;
        }
    }

    /// Explicit background verification of Aurora's local rollback manifests;
    /// never open live saves, official Steam settings or contact Steam.
    pub fn refresh_backups(&self, done: impl FnOnce() + Send + 'static) {
        self.refresh_backups_with(|owner, active| verified_backups(owner, || active()), done);
    }
}

#[cfg(test)]
mod runtime_summary_tests {
    use super::*;
    use crate::{Event, Link, State};
    use std::sync::{Arc, Mutex};

    #[test]
    fn queue_needs_same_owner_and_paired_read_and_reports_preserve_real_outcome() {
        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 7, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();
        st.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        st.apply(&Event::Link(Link::Online));
        let pending = Event::CloudPending(vec![11, 0, 11]);
        view.observe(&st, &pending);
        st.apply(&pending);
        view.observe(&st, &Event::CloudPendingOwned { owner: 8, apps: vec![11] });
        assert!(view.snapshot().unwrap().pending.is_none());
        view.observe(&st, &Event::CloudPendingOwned { owner: 7, apps: vec![0, 11, 12] });
        assert!(view.snapshot().unwrap().pending.is_none());
        // An untagged pair and an empty owner update can prove neither
        // ownership in this read generation nor an empty queue.
        view.observe(&st, &Event::CloudPendingOwned { owner: 7, apps: vec![] });
        assert!(view.snapshot().unwrap().pending.is_none());
        let begin = Event::CloudSyncing { app_id: 11 };
        view.observe(&st, &begin);
        st.apply(&begin);
        assert!(view.snapshot().unwrap().active.contains(&11));
        let failed = Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 123, errors: vec![(String::new(), "failure".into())], ..Default::default()
        }, held_launch: None };
        view.observe(&st, &failed);
        st.apply(&failed);
        let s = view.snapshot().unwrap();
        assert_eq!(s.last, Some((11, 123, CloudRunResult::Failed)));
        assert!(s.active.is_empty() && s.last_transfer.is_none());
        for (finished, uploaded) in [(124, 1), (130, 0)] {
            view.observe(&st, &begin);
            st.apply(&begin);
            let result = Event::CloudReport { report: CloudReport {
                app_id: 11, finished, uploaded, ..Default::default()
            }, held_launch: None };
            view.observe(&st, &result);
            st.apply(&result);
        }
        assert_eq!(view.snapshot().unwrap().last_transfer, Some((11, 124)));
        assert_eq!(view.snapshot().unwrap().last, Some((11, 130, CloudRunResult::Checked)));
        view.observe(&st, &Event::Link(Link::Offline));
        st.apply(&Event::Link(Link::Offline));
        view.observe(&st, &Event::CloudSyncing { app_id: 11 });
        assert!(view.snapshot().unwrap().active.is_empty());
        drop(cell);
        assert!(view.snapshot().is_none());
    }


    #[test]
    fn m55o_retired_game_report_cannot_revive_conflict_or_replace_current_retry() {
        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 7, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();
        let emit = |st: &mut State, ev: Event| {
            view.observe(st, &ev);
            st.apply(&ev);
        };
        emit(&mut st, Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        emit(&mut st, Event::Link(Link::Online));
        // State accepts this cancellation/retirement, not a fabricated finish.
        emit(&mut st, Event::LaunchEpoch { owner: 7, epoch: 9 });
        emit(&mut st, Event::CloudSyncing { app_id: 11 });
        emit(&mut st, Event::CloudQuotaReadStarted { owner: 7, epoch: 9, app_id: 11, read: 21 });
        emit(&mut st, Event::CloudExitUploadRetired { owner: 7, epoch: 9, app_id: 11, read: 21 });
        assert!(st.cloud_pending_readout_stamp(11).is_none());
        assert!(!view.snapshot().unwrap().active.contains(&11));
        emit(&mut st, Event::CloudSyncing { app_id: 22 });
        let b_review = Arc::new(());
        let conflict = CloudConflict { name: "fixture-slot".into(), local_time: 1, local_size: 20, cloud_time: 2, cloud_size: 30 };
        let b = CloudReport {
            app_id: 22, finished: 120, review: Some(b_review.clone()), conflicts: vec![conflict.clone()], ..Default::default()
        };
        emit(&mut st, Event::CloudReport { report: b.clone(), held_launch: None });
        let current = view.snapshot().unwrap();
        assert_eq!(current.last, Some((22, 120, CloudRunResult::Conflicts)));
        assert_eq!(current.conflicts, [22].into_iter().collect());
        // These are two possible late A responses to a read that no longer
        // has a live begin or matching reviewed origin.
        emit(&mut st, Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 121, conflicts: vec![conflict], ..Default::default()
        }, held_launch: None });
        let after_conflict = view.snapshot().unwrap();
        assert_eq!(after_conflict.last, current.last);
        assert_eq!(after_conflict.conflicts, current.conflicts);
        emit(&mut st, Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 122, uploaded: 1, ..Default::default()
        }, held_launch: None });
        let after = view.snapshot().unwrap();
        assert_eq!(after.last, current.last);
        assert_eq!(after.last_transfer, current.last_transfer);
        assert_eq!(after.conflicts, current.conflicts);
        assert!(st.cloud.get(&11).is_none());
        assert!(Arc::ptr_eq(st.cloud[&22].review.as_ref().unwrap(), &b_review));
        // A genuinely started new A operation still contributes to summary
        // without replacing B's exact review.
        emit(&mut st, Event::CloudSyncing { app_id: 11 });
        emit(&mut st, Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 123, uploaded: 1, ..Default::default()
        }, held_launch: None });
        let fresh = view.snapshot().unwrap();
        assert_eq!(fresh.last_transfer, Some((11, 123)));
        assert_eq!(fresh.conflicts, [22].into_iter().collect());
        assert!(Arc::ptr_eq(st.cloud[&22].review.as_ref().unwrap(), &b_review));
    }


    #[test]
    fn m55o_report_origin_can_publish_but_wrong_held_terminal_cannot_spend_new_read() {
        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 7, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();
        let emit = |st: &mut State, ev: Event| {
            view.observe(st, &ev);
            st.apply(&ev);
        };
        emit(&mut st, Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        emit(&mut st, Event::Link(Link::Online));
        emit(&mut st, Event::LaunchEpoch { owner: 7, epoch: 9 });
        emit(&mut st, Event::CloudSyncing { app_id: 11 });
        let stale = Arc::new(());
        // A held result without the actor-issued current launch scope is
        // stale even while the same AppID has an open new manual read.
        emit(&mut st, Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 120, review: Some(stale.clone()), ..Default::default()
        }, held_launch: Some(crate::LaunchArgs::user(String::new())) });
        assert!(st.cloud_pending_readout_stamp(11).is_some());
        assert_eq!(view.snapshot().unwrap().active, [11].into_iter().collect());
        assert!(view.snapshot().unwrap().last.is_none());
        let current = Arc::new(());
        let report = CloudReport { app_id: 22, finished: 121, review: Some(current.clone()), conflicts: vec![
            CloudConflict { name: "fixture-slot".into(), local_time: 1, local_size: 20, cloud_time: 2, cloud_size: 30 }
        ], ..Default::default() };
        // Exact reviewed non-held origin remains an admitted alternative
        // to a pending read; an unrelated Arc and app cannot substitute.
        emit(&mut st, Event::CloudReviewOrigin { owner: 7, epoch: 9, app_id: 22, report: current.clone(), origin: None });
        emit(&mut st, Event::CloudReport { report: CloudReport { review: Some(stale), ..report.clone() }, held_launch: None });
        assert!(view.snapshot().unwrap().last.is_none());
        emit(&mut st, Event::CloudReport { report, held_launch: None });
        assert_eq!(view.snapshot().unwrap().last, Some((22, 121, CloudRunResult::Conflicts)));
        assert!(Arc::ptr_eq(st.cloud[&22].review.as_ref().unwrap(), &current));
        assert!(view.snapshot().unwrap().active.contains(&11));
    }

    #[test]
    fn w53_m30zj_backup_refresh_discards_stale_root_generation_and_accepts_current() {
        use std::sync::mpsc;
        use std::time::Duration;

        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 7, root_generation: 1, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));

        // Start a background scan on generation 1 and pause it mid-flight.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (active_after_change_tx, active_after_change_rx) = mpsc::channel();
        view.refresh_backups_with(
            move |owner, active| {
                assert_eq!(owner, 7);
                assert!(active(), "scan should see its own root generation as current before switch");
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                active_after_change_tx.send(active()).unwrap();
                // Simulate a late completion returning old-root backup inventory.
                Ok((3, [41, 73].into_iter().collect()))
            },
            move || { let _ = done_tx.send(()); },
        );

        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(view.snapshot().unwrap().backups, BackupInventory::Scanning);

        // Storage root rotates while the old scan is still in flight.
        {
            let mut s = cell.lock().unwrap();
            s.root_generation = s.root_generation.wrapping_add(1);
            s.backups = BackupInventory::Unchecked;
            s.backup_apps.clear();
        }
        resume_tx.send(()).unwrap();
        assert!(!active_after_change_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            "in-flight active() witness must become false as soon as root_generation advances");
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let after_stale = view.snapshot().unwrap();
        assert_eq!(after_stale.root_generation, 2);
        assert_eq!(after_stale.backups, BackupInventory::Unchecked,
            "late old-root result must not overwrite the reset new root");
        assert!(after_stale.backup_apps.is_empty());

        // A fresh scan on generation 2 publishes normally.
        let (done2_tx, done2_rx) = mpsc::channel();
        view.refresh_backups_with(
            move |owner, active| {
                assert_eq!(owner, 7);
                assert!(active());
                Ok((1, [99].into_iter().collect()))
            },
            move || { let _ = done2_tx.send(()); },
        );
        done2_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let fresh = view.snapshot().unwrap();
        assert_eq!(fresh.root_generation, 2);
        assert_eq!(fresh.backups, BackupInventory::Verified(1));
        assert_eq!(fresh.backup_apps, [99].into_iter().collect());

        // Late writes for an older generation or wrong owner are discarded.
        view.finish_backup_refresh(7, 1, Err("stale error".into()));
        view.finish_backup_refresh(8, 2, Ok((9, [1].into_iter().collect())));
        let preserved = view.snapshot().unwrap();
        assert_eq!(preserved.backups, BackupInventory::Verified(1));
        assert_eq!(preserved.backup_apps, [99].into_iter().collect());
    }
}

fn verified_backups(owner: u64, active: impl Fn() -> bool) -> Result<(usize, std::collections::BTreeSet<AppId>), String> {
    if owner == 0 { return Err("No active account".into()) }
    let root = crate::store::local_data_dir().join("cloud-backups");
    let meta = match std::fs::symlink_metadata(&root) {
        Ok(meta) => meta, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, Default::default())),
        Err(e) => return Err(e.to_string()),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_dir() { return Err("Invalid backup root".into()) }
    let mut count = 0;
    let mut ids = std::collections::BTreeSet::new();
    for app in std::fs::read_dir(&root).map_err(|e| e.to_string())? {
        if !active() { return Err("Login changed".into()) }
        let app = app.map_err(|e| e.to_string())?;
        let Ok(id) = app.file_name().to_string_lossy().parse::<u32>() else { continue };
        let meta = std::fs::symlink_metadata(app.path()).map_err(|e| e.to_string())?;
        if id == 0 || !meta.is_dir() || is_symlink_or_reparse(&meta) { continue }
        for entry in std::fs::read_dir(app.path()).map_err(|e| e.to_string())? {
            if !active() { return Err("Login changed".into()) }
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.file_name().to_string_lossy().starts_with("rollback-") { continue }
            let meta = std::fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
            if !meta.is_dir() || is_symlink_or_reparse(&meta) { continue }
            // Legacy unmanifested copies are not verifiable restore points.
            match std::fs::symlink_metadata(entry.path().join(review::BACKUP_MANIFEST)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()), Ok(_) => {}
            }
            if BackupReceipt::load_scoped(&entry.path(), Some((owner, id)))?.is_some() { count += 1; ids.insert(id); }
        }
    }
    Ok((count, ids))
}

/// What to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Look only: report what would change.
    Check,
    /// Before playing: bring down newer cloud files.
    Download,
    /// After playing: send up changed files.
    Upload,
    /// Both directions.
    Sync,
}

/// Everything a sync needs to know about the game on this PC.
#[derive(Debug, Clone)]
pub struct Target {
    pub app_id: AppId,
    pub steam_id: u64,
    pub install_dir: PathBuf,
    pub steam_root: Option<PathBuf>,
    pub config: Option<CloudConfig>,
    pub cell_id: u32,
    /// Linux, a game run with Proton: its Windows user folder inside the
    /// Proton prefix (`…/pfx/drive_c/users/steamuser`), where its Windows
    /// save locations really are.
    pub prefix_user: Option<PathBuf>,
}

impl Target {
    fn account(&self) -> u32 {
        (self.steam_id & 0xFFFF_FFFF) as u32
    }

    /// Derive the effective OS for rule/rootoverride selection from existing
    /// fields (`prefix_user` indicates a Windows build running under Proton on Linux).
    fn build_os(&self) -> &'static str {
        if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if self.prefix_user.is_some() {
            "windows"
        } else {
            "linux"
        }
    }

    /// Steam's `<Steam>/userdata/<account>` directory (`SteamUserBaseStorage`).
    fn user_base_storage_dir(&self) -> PathBuf {
        let root = self.steam_root.clone().unwrap_or_else(|| crate::store::config_dir().join("steam"));
        root.join("userdata").join(self.account().to_string())
    }

    /// Where API-saved files live.
    fn remote_dir(&self) -> PathBuf {
        self.user_base_storage_dir().join(self.app_id.to_string()).join("remote")
    }

    /// Folder for a Steam root name like "WinMyDocuments" or "%GameInstall%".
    fn root_dir(&self, root: &str) -> Option<PathBuf> {
        let key = root.trim_matches('%').to_lowercase();
        // A Proton game: Windows folders are inside its prefix.
        if let Some(u) = &self.prefix_user {
            match key.as_str() {
                "winmydocuments" => return Some(u.join("Documents")),
                "winappdatalocal" => return Some(u.join("AppData/Local")),
                "winappdataroaming" => return Some(u.join("AppData/Roaming")),
                "winappdatalocallow" => return Some(u.join("AppData/LocalLow")),
                "winsavedgames" => return Some(u.join("Saved Games")),
                "winpictures" => return Some(u.join("Pictures")),
                "winvideos" => return Some(u.join("Videos")),
                "winmusic" => return Some(u.join("Music")),
                "winpublicdocuments" => {
                    return u.parent().map(|users| users.join("Public").join("Documents"));
                }
                "winprogramdata" => {
                    return u
                        .parent()
                        .and_then(|users| users.parent())
                        .map(|drive_c| drive_c.join("ProgramData"));
                }
                _ => {}
            }
        }
        let user = directories::UserDirs::new();
        let base = directories::BaseDirs::new();
        let home = base.as_ref().map(|b| b.home_dir().to_path_buf());
        Some(match key.as_str() {
            "gameinstall" => self.install_dir.clone(),
            "steamclouddocuments" => self.remote_dir(),
            "steamuserbasestorage" => self.user_base_storage_dir(),
            "winmydocuments" if cfg!(target_os = "windows") => user.as_ref()?.document_dir()?.to_path_buf(),
            "winappdatalocal" if cfg!(target_os = "windows") => base.as_ref()?.data_local_dir().to_path_buf(),
            "winappdataroaming" if cfg!(target_os = "windows") => base.as_ref()?.data_dir().to_path_buf(),
            "winappdatalocallow" if cfg!(target_os = "windows") => home?.join("AppData").join("LocalLow"),
            "winsavedgames" if cfg!(target_os = "windows") => home?.join("Saved Games"),
            "winpictures" if cfg!(target_os = "windows") => user.as_ref()?.picture_dir()?.to_path_buf(),
            "winvideos" if cfg!(target_os = "windows") => user.as_ref()?.video_dir()?.to_path_buf(),
            "winmusic" if cfg!(target_os = "windows") => user.as_ref()?.audio_dir()?.to_path_buf(),
            "winprogramdata" if cfg!(target_os = "windows") => {
                std::env::var_os("PROGRAMDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            }
            "winpublicdocuments" if cfg!(target_os = "windows") => {
                std::env::var_os("PUBLIC")
                    .map(|p| PathBuf::from(p).join("Documents"))
                    .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public\Documents"))
            }
            // Steam's Linux roots, for native Linux games.
            "linuxhome" if cfg!(target_os = "linux") => home?,
            "linuxxdgdatahome" if cfg!(target_os = "linux") => base.as_ref()?.data_dir().to_path_buf(),
            "linuxxdgconfighome" if cfg!(target_os = "linux") => base.as_ref()?.config_dir().to_path_buf(),
            "linuxxdgcachehome" if cfg!(target_os = "linux") => base.as_ref()?.cache_dir().to_path_buf(),
            // Steam's macOS roots.
            "machome" if cfg!(target_os = "macos") => home?,
            "macappsupport" if cfg!(target_os = "macos") => base.as_ref()?.data_dir().to_path_buf(),
            "macdocuments" if cfg!(target_os = "macos") => user.as_ref()?.document_dir()?.to_path_buf(),
            "macdesktop" if cfg!(target_os = "macos") => user.as_ref()?.desktop_dir()?.to_path_buf(),
            "maccaches" if cfg!(target_os = "macos") => base.as_ref()?.cache_dir().to_path_buf(),
            _ => return None,
        })
    }

    /// Steam's placeholders in Auto-Cloud paths.
    fn expand(&self, path: &str) -> String {
        path.replace("{64BitSteamID}", &self.steam_id.to_string()).replace("{Steam3AccountID}", &self.account().to_string())
    }

    fn root_override_for(&self, root: &str) -> Option<&model::RootOverride> {
        let cfg = self.config.as_ref()?;
        let target_os = self.build_os();
        let canonical = canonical_root(root);
        cfg.root_overrides.iter().find(|ov| {
            if !canonical_root(&ov.root).eq_ignore_ascii_case(&canonical) {
                return false;
            }
            let cmp = ov.os_compare.trim();
            if cmp == "!=" {
                !ov.os.eq_ignore_ascii_case(target_os)
            } else {
                ov.os.eq_ignore_ascii_case(target_os)
            }
        })
    }

    pub(super) fn rule_local_base_and_sub(&self, rule: &model::SaveRule) -> Option<(PathBuf, String)> {
        let target_os = self.build_os();
        let expanded_rule = rule_dir(&self.expand(&rule.path));
        if let Some(ov) = self.root_override_for(&rule.root) {
            let base = self.root_dir(&ov.use_instead)?;
            let transformed = apply_path_transforms(&expanded_rule, &ov.path_transforms);
            let add = rule_dir(&self.expand(&ov.add_path));
            let sub = join_rule_paths(&add, &transformed);
            return Some((base, sub));
        }
        if !rule.platforms.is_empty()
            && !rule
                .platforms
                .iter()
                .any(|p| p.eq_ignore_ascii_case("all") || p.eq_ignore_ascii_case(target_os))
        {
            return None;
        }
        let base = self.root_dir(&rule.root)?;
        Some((base, expanded_rule))
    }

    fn resolve_cloud_target(&self, name: &str) -> Option<(PathBuf, Vec<String>)> {
        if name.is_empty() || name.contains('\0') {
            return None;
        }
        if let Some(rest) = name.strip_prefix('%') {
            let end = rest.find('%')?;
            let raw_root = &rest[..end];
            let after_root = &rest[end + 1..];
            if raw_root.is_empty() {
                return None;
            }
            let cfg = self.config.as_ref()?;
            if cfg.save_files.is_empty() {
                return None;
            }
            cfg.save_files.iter().find_map(|rule| self.matches_save_rule(raw_root, after_root, rule))
        } else {
            let segs = safe_rel_segments(name)?;
            Some((self.remote_dir(), segs))
        }
    }

    fn matches_save_rule(&self, raw_root: &str, after_root: &str, rule: &model::SaveRule) -> Option<(PathBuf, Vec<String>)> {
        if !canonical_root(raw_root).eq_ignore_ascii_case(&canonical_root(&rule.root)) {
            return None;
        }
        let (base, local_sub) = self.rule_local_base_and_sub(rule)?;
        safe_rel_segments(after_root)?;
        let segs = safe_rel_segments(&self.expand(after_root))?;
        let rule_sub = rule_dir(&self.expand(&rule.path));
        let rule_segs = if rule_sub.is_empty() { Vec::new() } else { safe_rel_segments(&rule_sub)? };
        let file_dir = &segs[..segs.len() - 1];
        let file_name = &segs[segs.len() - 1];
        if file_dir.len() < rule_segs.len() {
            return None;
        }
        if !rule.recursive && file_dir.len() != rule_segs.len() {
            return None;
        }
        if !file_dir[..rule_segs.len()].iter().zip(&rule_segs).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
            return None;
        }
        if !glob(&rule.pattern, file_name) {
            return None;
        }
        let mut out_segs = if local_sub.is_empty() {
            Vec::new()
        } else {
            safe_rel_segments(&local_sub)?
        };
        out_segs.extend_from_slice(&segs[rule_segs.len()..]);
        Some((base, out_segs))
    }

    /// Local file for a cloud name ("%Root%dir/file" or a plain API name),
    /// enforcing active `SaveRule`s and rejecting traversal or symlinks.
    pub fn local_path(&self, name: &str) -> Option<PathBuf> {
        let (base, segs) = self.resolve_cloud_target(name)?;
        resolve_under_root(&base, &segs)
    }

    /// Files on this PC that belong in the cloud: everything in the API
    /// folder plus files matching the Auto-Cloud rules. Cloud name -> path.
    fn scan_local(&self) -> std::io::Result<BTreeMap<String, PathBuf>> {
        let mut out = BTreeMap::new();
        let remote = self.remote_dir();
        for file in walk(&remote, true, true)? {
            if let Ok(rel) = file.strip_prefix(&remote)
                && !rel.to_string_lossy().starts_with('%')
            {
                out.insert(slashes(rel), file);
            }
        }
        for rule in self.config.iter().flat_map(|c| c.save_files.iter()) {
            let Some((base, local_sub)) = self.rule_local_base_and_sub(rule) else { continue };
            let Some(dir) = scan_folder(&base, &local_sub)? else { continue };
            let cloud_sub = rule_dir(&rule.path);
            for file in walk(&dir, rule.recursive, true)? {
                let Some(fname) = file.file_name().and_then(|n| n.to_str()) else { continue };
                if !glob(&rule.pattern, fname) {
                    continue;
                }
                let Ok(rel) = file.strip_prefix(&dir) else { continue };
                let mut name = format!("%{}%", canonical_root(&rule.root));
                if !cloud_sub.is_empty() {
                    name.push_str(&cloud_sub);
                    name.push('/');
                }
                name.push_str(&slashes(rel));
                out.insert(name, file);
            }
        }
        Ok(out)
    }
}

fn apply_path_transforms(path: &str, transforms: &[model::PathTransform]) -> String {
    let mut cur = rule_dir(path);
    for t in transforms {
        let find = rule_dir(&t.find);
        let replace = rule_dir(&t.replace);
        if find.is_empty() {
            continue;
        }
        if cur.eq_ignore_ascii_case(&find) {
            cur = replace;
        } else if cur.len() > find.len()
            && cur.is_char_boundary(find.len())
            && cur[..find.len()].eq_ignore_ascii_case(&find)
            && cur.as_bytes().get(find.len()) == Some(&b'/')
        {
            let rest = &cur[find.len() + 1..];
            cur = join_rule_paths(&replace, rest);
        }
    }
    cur
}

fn join_rule_paths(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (false, true) => a.to_string(),
        (true, false) => b.to_string(),
        (false, false) => format!("{a}/{b}"),
    }
}

/// An Auto-Cloud rule's folder with forward slashes and no slash at either
/// end: `KnightsEnd\Saved\SaveGames\` -> `KnightsEnd/Saved/SaveGames`.
/// (Trimming before converting left a trailing `\`, so files were named
/// `SaveGames//file.sav` in the cloud instead of Steam's `SaveGames/file.sav`.)
fn rule_dir(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_string()
}

// Validate every rule component before walking. A regular leaf directory
// can otherwise hide a redirected ancestor. Never rewrite ".." by omission.
fn scan_folder(base: &Path, sub: &str) -> std::io::Result<Option<PathBuf>> {
    let mut dir = base.to_path_buf();
    if !sub.is_empty() {
        let Some(parts) = safe_rel_segments(sub) else { return Ok(None) };
        for part in parts {
            if !scan_directory(&dir, true)? {
                return Ok(None);
            }
            dir.push(part);
        }
    }
    Ok(Some(dir)) // walk checks the final directory itself.
}

// A first-run folder may not exist. Losing an enumerated entry mid-scan
// means the result is incomplete, even if the rest of the tree was readable.
fn scan_directory(dir: &Path, optional: bool) -> std::io::Result<bool> {
    let meta = match std::fs::symlink_metadata(dir) {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    if is_symlink_or_reparse(&meta) {
        return Ok(false);
    }
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    Ok(true)
}

const SCAN_FAILED: &str = "Could not read local saves. Check the game drive and try syncing again.";

// An installation and the selected roots must already exist. Do not let
// a download recreate a missing mount as an ordinary directory.
struct Storage(Vec<(PathBuf, std::fs::Metadata)>);

impl Storage {
    fn capture(t: &Target) -> std::io::Result<Self> {
        let mut roots = Vec::new();
        for path in std::iter::once(&t.install_dir).chain(&t.steam_root) {
            let meta = std::fs::metadata(path)?;
            if !meta.is_dir() {
                return Err(std::io::ErrorKind::NotADirectory.into());
            }
            roots.push((path.clone(), meta));
        }
        // A Proton prefix may not exist yet before the game's first launch.
        // Anchor to the prefix itself when present, or its nearest existing
        // ancestor directory so the underlying storage volume is still bound.
        if let Some(prefix) = &t.prefix_user {
            let mut bound = false;
            for ancestor in prefix.ancestors() {
                match std::fs::metadata(ancestor) {
                    Ok(meta) if meta.is_dir() => {
                        roots.push((ancestor.to_path_buf(), meta));
                        bound = true;
                        break;
                    }
                    Ok(_) => return Err(std::io::ErrorKind::NotADirectory.into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            if !bound {
                return Err(std::io::ErrorKind::NotFound.into());
            }
        }
        Ok(Self(roots))
    }

    fn verify(&self) -> Result<(), String> {
        for (path, original) in &self.0 {
            let current = std::fs::metadata(path).map_err(|_| SCAN_FAILED.to_string())?;
            if !current.is_dir() {
                return Err(SCAN_FAILED.into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
                    return Err(SCAN_FAILED.into());
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if original.creation_time() != current.creation_time() {
                    return Err(SCAN_FAILED.into());
                }
            }
            #[cfg(not(any(unix, windows)))]
            let _ = original;
        }
        Ok(())
    }
}

fn slashes(p: &Path) -> String {
    p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn is_windows_reserved(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return true;
    }
    if stem.len() > 3
        && stem.is_char_boundary(3)
        && (stem[..3].eq_ignore_ascii_case("COM") || stem[..3].eq_ignore_ascii_case("LPT"))
        && matches!(&stem[3..], "\u{00b9}" | "\u{00b2}" | "\u{00b3}")
    {
        return true;
    }
    false
}

fn is_valid_cloud_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    if seg.contains(['/', '\\', ':', '\0']) || seg.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    if seg.eq_ignore_ascii_case("remotecache.vdf") || seg.to_ascii_lowercase().ends_with(".sircloud") || is_windows_reserved(seg) {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(s)), None) if !s.is_empty())
}

fn safe_rel_segments(rel: &str) -> Option<Vec<String>> {
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let norm = rel.replace('\\', "/");
    let mut out = Vec::new();
    for seg in norm.split('/') {
        if !is_valid_cloud_segment(seg) {
            return None;
        }
        out.push(seg.to_string());
    }
    (!out.is_empty()).then_some(out)
}

fn resolve_under_root(base: &Path, segs: &[String]) -> Option<PathBuf> {
    if segs.is_empty() {
        return None;
    }
    match std::fs::symlink_metadata(base) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => return None,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let mut cur = base.to_path_buf();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let is_last = idx + 1 == segs.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) {
                    return None;
                }
                if !is_last && !m.is_dir() {
                    return None;
                }
                if is_last && m.is_dir() {
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for rest in &segs[idx + 1..] {
                    cur.push(rest);
                }
                break;
            }
            Err(_) => return None,
        }
    }
    Some(cur)
}

fn prepare_parent_under_root(base: &Path, segs: &[String]) -> Result<PathBuf, String> {
    if segs.is_empty() {
        return Err("empty cloud path".into());
    }
    std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    let base_meta = std::fs::symlink_metadata(base).map_err(|e| e.to_string())?;
    if is_symlink_or_reparse(&base_meta) || !base_meta.is_dir() {
        return Err("refusing symlink save root".into());
    }
    let mut cur = base.to_path_buf();
    for seg in &segs[..segs.len() - 1] {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) || !m.is_dir() {
                    return Err("refusing symlink or non-directory component in cloud path".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    cur.push(&segs[segs.len() - 1]);
    if let Ok(m) = std::fs::symlink_metadata(&cur)
        && (is_symlink_or_reparse(&m) || m.is_dir())
    {
        return Err("refusing symlink or directory cloud target".into());
    }
    Ok(cur)
}

fn cloud_temp(parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new().prefix(".aurora-").suffix(".sircloud").tempfile_in(parent)
}

/// Steam's spelling of root names in cloud file names.
fn canonical_root(root: &str) -> String {
    match root.trim_matches('%').to_lowercase().as_str() {
        "gameinstall" => "GameInstall".into(),
        "steamclouddocuments" => "SteamCloudDocuments".into(),
        "steamuserbasestorage" => "SteamUserBaseStorage".into(),
        "winmydocuments" => "WinMyDocuments".into(),
        "winappdatalocal" => "WinAppDataLocal".into(),
        "winappdataroaming" => "WinAppDataRoaming".into(),
        "winappdatalocallow" => "WinAppDataLocalLow".into(),
        "winsavedgames" => "WinSavedGames".into(),
        "winpictures" => "WinPictures".into(),
        "winvideos" => "WinVideos".into(),
        "winmusic" => "WinMusic".into(),
        "winprogramdata" => "WinProgramData".into(),
        "winpublicdocuments" => "WinPublicDocuments".into(),
        "linuxhome" => "LinuxHome".into(),
        "linuxxdgdatahome" => "LinuxXdgDataHome".into(),
        "linuxxdgconfighome" => "LinuxXdgConfigHome".into(),
        "linuxxdgcachehome" => "LinuxXdgCacheHome".into(),
        "machome" => "MacHome".into(),
        "macappsupport" => "MacAppSupport".into(),
        "macdocuments" => "MacDocuments".into(),
        "macdesktop" => "MacDesktop".into(),
        "maccaches" => "MacCaches".into(),
        _ => root.trim_matches('%').to_string(),
    }
}

fn walk(dir: &Path, recursive: bool, optional: bool) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if !scan_directory(dir, optional)? {
        return Ok(out);
    }
    for entry in std::fs::read_dir(dir)? {
        let e = entry?;
        // A failed download may leave a .sircloud file. Its bytes must
        // never be treated as a save, even under a recursive "*" rule.
        if !e.file_name().to_str().is_some_and(is_valid_cloud_segment) {
            continue;
        }
        let p = e.path();
        let em = std::fs::symlink_metadata(&p)?;
        if is_symlink_or_reparse(&em) {
            continue;
        }
        if em.is_dir() {
            if recursive {
                out.extend(walk(&p, true, false)?);
            }
        } else if em.is_file() {
            out.push(p);
        }
    }
    Ok(out)
}

/// `*` and `?` wildcards, case-insensitive (Windows file names).
pub fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut match_ni) = (None, 0usize);

    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            match_ni = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ni += 1;
            ni = match_ni;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod glob_tests {
    #[test]
    fn glob_pathological_wildcards_finish_linearly() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let pat = format!("{}*b", "*a".repeat(30));
            let no_match = super::glob(&pat, &"a".repeat(40));
            let yes_match = super::glob(&pat, &format!("{}b", "a".repeat(40)));
            let _ = tx.send((no_match, yes_match));
        });
        let (no_match, yes_match) = rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .expect("glob exhibited exponential backtracking");
        assert!(!no_match);
        assert!(yes_match);

        assert!(super::glob("***", ""));
        assert!(!super::glob("*?", ""));
        assert!(super::glob("a*b?c", "AxxBzc"));
        assert!(!super::glob("a*b?c", "AxxBc"));
        assert!(super::glob("save*.dat", "SAVE_01.DAT"));
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha1(data: &[u8]) -> Vec<u8> {
    Sha1::digest(data).to_vec()
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What each file was at the last successful sync (cloud name -> sha1 hex).
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Snapshot {
    files: BTreeMap<String, String>,
    // Older snapshots remain useful to detect conflicts. Only entries
    // actually observed or transferred under this full login can be used
    // as the base of an unattended upload.
    #[serde(default)]
    owner: u64,
    #[serde(default)]
    app: AppId,
    #[serde(default)]
    confirmed: std::collections::BTreeSet<String>,
}

impl Snapshot {
    fn verified(&self, t: &Target, name: &str) -> Option<String> {
        (self.owner == t.steam_id && self.app == t.app_id && self.confirmed.contains(name))
            .then(|| self.files.get(name).cloned()).flatten()
    }

    fn record(&mut self, t: &Target, name: String, sha: String) {
        if self.owner != t.steam_id || self.app != t.app_id {
            self.confirmed.clear();
            self.owner = t.steam_id;
            self.app = t.app_id;
        }
        self.confirmed.insert(name.clone());
        self.files.insert(name, sha);
    }
}

fn snapshot_path(t: &Target) -> PathBuf {
    scoped_snapshot_path(&crate::store::config_dir().join("cloud"), t)
}

fn scoped_snapshot_path(base: &Path, t: &Target) -> PathBuf {
    base.join("by-steam-id").join(t.steam_id.to_string()).join(format!("{}.json", t.app_id))
}

fn read_snapshot(path: &Path) -> Result<Option<Snapshot>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(meta) if !meta.is_file() || is_symlink_or_reparse(&meta) => return Err(SCAN_FAILED.into()),
        Ok(_) => {}
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map(Some).map_err(|e| e.to_string())
}

fn load_snapshot(t: &Target) -> Result<Snapshot, String> {
    load_snapshot_at(&crate::store::config_dir().join("cloud"), t)
}

fn load_snapshot_at(base: &Path, t: &Target) -> Result<Snapshot, String> {
    if t.steam_id == 0 || t.app_id == 0 { return Err(ownership::PAUSED.into()); }
    let empty = || Snapshot { owner: t.steam_id, app: t.app_id, ..Default::default() };
    let snap = match read_snapshot(&scoped_snapshot_path(base, t))? {
        Some(s) if (s.owner, s.app) == (t.steam_id, t.app_id) => s,
        Some(_) => return Err(ownership::PAUSED.into()),
        None => {
            // The historical directory used the low 32 bits. Migrate on the next
            // successful sync, only from a receipt explicitly bound to this login.
            let legacy = base.join(t.account().to_string()).join(format!("{}.json", t.app_id));
            match read_snapshot(&legacy)? {
                Some(s) if (s.owner, s.app) == (t.steam_id, t.app_id) => s,
                _ => return Ok(empty()),
            }
        }
    };
    // Older records may hold `dir//file` names (see `rule_dir`); the clean
    // name wins when both are there.
    let mut files = BTreeMap::new();
    for (k, v) in snap.files.iter().filter(|(k, _)| clean_name(k) != **k) {
        files.insert(clean_name(k), v.clone());
    }
    for (k, v) in snap.files.into_iter().filter(|(k, _)| clean_name(k) == *k) {
        files.insert(k, v);
    }
    Ok(Snapshot { files, ..snap })
}

/// Match the separators used by scan_local and safe_rel_segments. Only use
/// the normalized key for comparison. Steam operations still need the raw name.
fn clean_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    // Root tokens are case-insensitive, unlike the game's Linux file names.
    let tail = if let Some((root, tail)) = name.strip_prefix('%').and_then(|s| s.split_once('%')) {
        out.push('%');
        out.push_str(&canonical_root(root));
        out.push('%');
        tail
    } else {
        name
    };
    for c in tail.chars() {
        let c = if c == '\\' { '/' } else { c };
        if c == '/' && out.ends_with('/') {
            continue;
        }
        out.push(c);
    }
    out
}

fn save_snapshot(t: &Target, s: &Snapshot) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    crate::store::write_private(&snapshot_path(t), &bytes).map_err(|e| e.to_string())
}

/// Format a Unix timestamp (seconds, UTC) for the legacy rollback-format fixture.
fn format_rollback_timestamp(stamp: u64) -> String {
    let days = (stamp / 86_400) as i64;
    let secs = stamp % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let hh = secs / 3600;
    let mm = (secs / 60) % 60;
    let ss = secs % 60;
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn create_rollback_dir(base: &Path, stamp: u64) -> Result<PathBuf, String> {
    crate::store::ensure_private_dir(base).map_err(|e| e.to_string())?;
    let label = format!("rollback-{}", format_rollback_timestamp(stamp));
    for suffix in 0u32..1000 {
        let name = if suffix == 0 { label.clone() } else { format!("{label}-{suffix}") };
        let candidate = base.join(&name);
        let builder = {
            #[cfg(unix)]
            let mut b = std::fs::DirBuilder::new();
            #[cfg(not(unix))]
            let b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            b
        };
        match builder.create(&candidate) {
            Ok(()) => {
                crate::store::ensure_private_dir(&candidate).map_err(|e| e.to_string())?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate rollback backup directory".into())
}

/// Every confirmed overwrite target requires a matching rollback copy.
/// Only an empty plan may return without creating a backup directory.
#[cfg(test)]
pub(crate) fn backup_files_before_overwrite<'a>(
    base: &Path,
    stamp: u64,
    files: impl IntoIterator<Item = (&'a str, &'a Path, &'a str)>,
) -> Result<Option<PathBuf>, String> {
    let mut to_back_up = Vec::new();
    for (name, path, expected) in files {
        match std::fs::symlink_metadata(path) {
            Ok(m) if is_symlink_or_reparse(&m) || !m.is_file() => {
                return Err("refusing to back up symlink or non-regular file".into());
            }
            Ok(_) => to_back_up.push((name, path, expected)),
            Err(e) => return Err(e.to_string()),
        }
    }
    if to_back_up.is_empty() {
        return Ok(None);
    }
    let dir = create_rollback_dir(base, stamp)?;
    for (name, path, expected) in to_back_up {
        let dest = backup_into(&dir, name, path)?;
        // Verify the actual rollback bytes, not a second read of the source.
        // A failed batch leaves all copies intact and authorizes no downloads.
        if hash_local(&dest).map_err(|e| e.to_string())?.0 != expected {
            return Err("save changed during sync".into());
        }
    }
    Ok(Some(dir))
}

fn backup_into(dir: &Path, name: &str, path: &Path) -> Result<PathBuf, String> {
    let segs = safe_rel_segments(&clean_name(name)).ok_or("invalid cloud backup path")?;
    crate::store::ensure_private_dir(dir).map_err(|e| e.to_string())?;
    let dest = prepare_parent_under_root(dir, &segs)?;
    crate::store::copy_private(path, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Timestamped pre-overwrite rollback backups under Aurora's local data dir.
pub fn backups_dir(app_id: AppId) -> PathBuf {
    crate::store::local_data_dir().join("cloud-backups").join(app_id.to_string())
}

/// Find the most recent verified atomic pre-overwrite rollback backup for `app_id`
/// for the exact signed-in account; anonymous lookups never reveal backups.
pub fn latest_backup(app_id: AppId, account: u64) -> Option<BackupReceipt> {
    if app_id == 0 || account == 0 { return None }
    let base = backups_dir(app_id);
    let top = std::fs::symlink_metadata(base.parent()?).ok()?;
    if is_symlink_or_reparse(&top) || !top.is_dir() { return None }
    let meta = std::fs::symlink_metadata(&base).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() { return None }
    let entries = std::fs::read_dir(&base).ok()?;
    let mut receipts: Vec<BackupReceipt> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            if !e.file_name().to_string_lossy().starts_with("rollback-") { return None }
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return None;
            }
            BackupReceipt::load_scoped(&path, Some((account, app_id))).ok().flatten()
        })
        .collect();
    receipts.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.backup_dir.cmp(&a.backup_dir))
    });
    receipts.into_iter().next()
}

/// Roll back only files that still resolve to the selected account, installation
/// and current Steam Cloud rules. Do not follow an old manifest onto a moved copy.
pub fn restore_backup_for_game(
    receipt: &BackupReceipt, owner: u64, app: &model::OwnedApp,
    install_dir: &Path, steam_root: &Path,
) -> Result<RestoreOutcome, String> {
    if owner == 0 || owner != receipt.account || app.app_id != receipt.app_id
        || !install_dir.is_absolute() || !steam_root.is_absolute() || app.cloud.is_none()
        || receipt.backup_dir.parent() != Some(backups_dir(app.app_id).as_path())
    {
        return Err(review::CHANGED.into());
    }
    let target = Target {
        app_id: app.app_id, steam_id: owner, install_dir: install_dir.to_owned(),
        steam_root: Some(steam_root.to_owned()), config: app.cloud.clone(), cell_id: 0,
        prefix_user: crate::launch::proton_user_dir(app, install_dir),
    };
    let storage = Storage::capture(&target).map_err(|_| SCAN_FAILED.to_owned())?;
    review::restore_checked(receipt, |entry| {
        storage.verify()?;
        if target.local_path(&entry.cloud_name).as_ref() != Some(&entry.original_path) {
            return Err(review::CHANGED.into());
        }
        Ok(())
    })
}

/// Restore the most recent verified atomic rollback backup for `app_id` (and `account`).
pub fn restore_latest_backup(app_id: AppId, account: u64) -> Result<RestoreOutcome, String> {
    let receipt = latest_backup(app_id, account)
        .ok_or_else(|| "No verified rollback backup found for this game.".to_string())?;
    restore_from_backup(&receipt)
}

struct RemoteFile {
    /// The name as stored in the cloud (may differ from the clean key).
    raw: String,
    sha: String,
    time: u64,
    size: u64,
    size_reported: bool,
}

impl RemoteFile {
    fn from_changelist(raw: String, file: &CCloudAppFileInfo) -> Self {
        Self {
            raw,
            sha: hex(file.sha_file()),
            time: file.time_stamp(),
            size: u64::from(file.raw_file_size()),
            size_reported: file.raw_file_size.is_some(),
        }
    }

    fn report_file(&self, name: &str) -> model::CloudFile {
        model::CloudFile {
            raw: self.raw.clone(),
            name: name.to_owned(),
            size: self.size,
            size_reported: self.size_reported,
            time: self.time,
        }
    }
}

// Prefer the canonical spelling, then the lexically first raw name. The
// same listing in another order must select the same upload destination.
fn insert_remote(files: &mut HashMap<String, RemoteFile>, key: String, file: RemoteFile) -> Result<(), &'static str> {
    use std::collections::hash_map::Entry;
    match files.entry(key) {
        Entry::Vacant(entry) => { entry.insert(file); }
        Entry::Occupied(mut entry) => {
            let old = entry.get();
            if old.sha != file.sha {
                return Err(ownership::PAUSED);
            }
            let key = entry.key();
            if (file.raw != *key, &file.raw, file.time, file.size) < (old.raw != *key, &old.raw, old.time, old.size) {
                entry.insert(file);
            }
        }
    }
    Ok(())
}

// A forgotten or deleted file has no downloadable copy, but a new deletion
// must invalidate a pending "keep local" answer. Several raw names may
// normalize to one slot. Their order in the changelist is immaterial.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Tombstone {
    raw: String,
    state: ECloudStoragePersistState,
    time: Option<u64>,
    size: Option<u32>,
    sha: Option<Vec<u8>>,
}

// Clean keys identify local paths and snapshot entries. Updating an existing
// legacy cloud file must not create a second file under the cleaned key.
fn upload_name(key: &str, remote: Option<&RemoteFile>) -> String {
    remote.map_or_else(|| key.to_owned(), |r| r.raw.clone())
}

// The API scan and SteamCloudDocuments rules enumerate the same directory.
// Keep the existing spelling, including after a deletion. A different Linux
// path or two existing remote slots must still be considered independently.
fn documents_twin(
    name: &str, path: &Path, local: &BTreeMap<String, PathBuf>, known: impl Fn(&str) -> bool,
) -> bool {
    const PREFIX: &str = "%SteamCloudDocuments%";
    if known(name) { return false; }
    let other = if let Some(api) = name.strip_prefix(PREFIX) {
        api.to_owned()
    } else if !name.starts_with('%') {
        format!("{PREFIX}{name}")
    } else {
        return false;
    };
    known(&other) && local.get(&other).is_some_and(|p| p == path)
}

// Distinct remote roots or separators can resolve to the same local file.
// Never install the first version and discover the collision on the second.
fn separate_destinations<'a>(
    downloads: impl Iterator<Item = &'a Path>,
    mut uploads: impl Iterator<Item = &'a Path>,
) -> bool {
    let mut writes = std::collections::HashSet::new();
    let mut write_parents = std::collections::HashSet::new();
    for path in downloads {
        // A file cannot also be a save directory. The two cloud names may both
        // be new locally, so inspecting the current filesystem won't catch this.
        if write_parents.contains(path) || path.ancestors().skip(1).any(|p| writes.contains(p))
            || !writes.insert(path) { return false; }
        write_parents.extend(path.ancestors().skip(1));
    }
    writes.is_empty() || !uploads.any(|path| write_parents.contains(path)
        || path.ancestors().any(|p| writes.contains(p)))
}

// A later slot with unusable metadata must not leave an earlier index
// replaced. Validate only downloads in this plan, not unrelated platforms.
fn download_issue<'a>(files: impl IntoIterator<Item = (&'a str, &'a RemoteFile)>) -> Option<(String, String)> {
    for (name, remote) in files {
        if remote.sha.len() != 40 || !remote.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some((name.to_owned(), "A cloud save has no valid checksum. Refresh cloud files.".into()));
        }
        if remote.size > MAX_CLOUD_UNCOMPRESSED_BYTES {
            return Some((name.to_owned(), "Steam Cloud download exceeds size limit".into()));
        }
    }
    None
}

/// One planned action for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    Same,
    Download,
    Upload,
    Conflict,
    /// Only in the cloud's history (deleted there); leave it.
    Skip,
}

fn decide(local: Option<&str>, remote: Option<&str>, last: Option<&str>) -> Plan {
    match (local, remote) {
        (None, Some(_)) => Plan::Download,
        (Some(_), None) if last.is_some() => Plan::Skip,
        (Some(_), None) => Plan::Upload,
        (Some(l), Some(r)) if l == r => Plan::Same,
        (Some(l), Some(r)) => match last {
            Some(s) if s == l => Plan::Download,
            Some(s) if s == r => Plan::Upload,
            _ => Plan::Conflict,
        },
        (None, None) => Plan::Skip,
    }
}

// A list-only check before deletion leaves no last-sync record. A
// tombstone is still evidence that this is not a brand new local slot.
// Keep upload-review classification mode-invariant across Check/Download/Upload/Sync
// so local-only files never jump between `transfers` and `files` when resolving a
// conflict (eliminating the `review_changed` trap).
fn needs_upload_review(_mode: Mode, plan: Plan, shared: bool, tombstone: bool) -> bool {
    plan == Plan::Upload && (shared || tombstone)
}

fn hash_local(path: &Path) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha1::new();
    let size = std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    Ok((hex(&hasher.finalize()), size))
}

const UPLOAD_SIZE_ERROR: &str = "Save exceeds the Steam upload size limit.";

// Bound a changing file to the size observed before the batch. Recheck
// the hash as well: a game may replace a slot with another of equal size.
fn upload_bytes(reader: impl std::io::Read, size: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if size > u64::from(u32::MAX) {
        return Err(UPLOAD_SIZE_ERROR.into());
    }
    let mut data = Vec::new();
    reader.take(size + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 != size {
        return Err("save changed during sync".into());
    }
    Ok(data)
}

fn read_for_upload(path: &Path, expected: &str, size: u64) -> Result<(Vec<u8>, Vec<u8>), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let data = upload_bytes(file, size)?;
    let sha = sha1(&data);
    if hex(&sha) != expected {
        return Err("save changed during sync".into());
    }
    Ok((data, sha))
}

/// Run an unbound sync. Side choices require Client::resolve_cloud with
/// the original report. An unbound attempt only returns the current state.
pub async fn sync(conn: &Connection, t: &Target, mode: Mode, keep_local: &[String], keep_cloud: &[String]) -> CloudReport {
    sync_if(conn, t, mode, keep_local, keep_cloud, &|| true).await
}

fn batch_ready(report: &CloudReport) -> bool {
    report.errors.is_empty() && report.conflicts.is_empty()
}

// Keep the full preview observation bound to the exact Review even when a
// selected subset is priced separately. Only a current cloud-side selection
// can be stopped by this preflight; a prior game's failed probe is not one.
fn restore_preflight_requires_refresh(
    review: &mut Review, observation: Option<space::Observation>,
    actual: model::RestoreSpace, selected_cloud: bool,
) -> bool {
    let changed = review.record_restore_observation(observation);
    selected_cloud && (changed || actual.insufficient())
}

const CANCELLED: &str = "Steam Cloud sync stopped because the session or settings changed.";

fn still_allowed(valid: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    if valid() { Ok(()) } else { Err(CANCELLED.into()) }
}

// A removable drive can disappear during an upload RPC. Once that
// happens, only a new scan may resume, even if the mount comes back.
fn upload_allowed(
    lost: &std::sync::atomic::AtomicBool,
    valid: impl Fn() -> bool,
    mounted: impl FnOnce() -> bool,
) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if lost.load(Relaxed) || !valid() { return false; }
    if !mounted() {
        lost.store(true, Relaxed);
        return false;
    }
    valid()
}

// Revocation can race the final response. Never publish success or mark a
// snapshot current after the caller withdrew its permission.
fn revoked(report: &mut CloudReport, valid: &(dyn Fn() -> bool + Sync)) -> bool {
    if valid() {
        return false;
    }
    if report.errors.is_empty() {
        report.errors.push((String::new(), CANCELLED.into()));
    }
    true
}

pub(crate) async fn sync_if(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
) -> CloudReport {
    let mut review = Review::new(t, None, None);
    let claim = if valid() && ownership::supports_cloud(t.config.as_ref()) {
        crate::offline::pending_claim(t.steam_id, t.app_id, &t.install_dir)
    } else { Ok(crate::offline::Claim::Absent) };
    sync_reviewed(conn, t, mode, keep_local, keep_cloud, valid, &mut review, &claim, false).await
}

/// Run a cloud sync gated by `SyncScopeGuard` (global/per-game toggles, app
/// `ufs` support, and single-sync-owner lease vs official Steam handoff).
/// When skipped, returns a quiet `CloudReport` with zero network traffic, zero
/// false conflict prompts, zero errors, and zero uploads.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_guarded(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    guard: &mut ownership::SyncScopeGuard,
    authority: ownership::SyncAuthority,
    valid: &(dyn Fn() -> bool + Sync),
) -> CloudReport {
    let lease = match guard.try_acquire_aurora_sync(t, authority) {
        Ok(lease) => lease,
        Err(quiet) => return quiet,
    };
    let report = sync_if(conn, t, mode, keep_local, keep_cloud, &|| valid() && lease.is_valid()).await;
    guard.release_aurora_sync(t.app_id, &lease);
    report
}

#[derive(Clone, Copy)]
enum CloudTransport<'a> {
    Live(&'a Connection),
    MockLocal(&'a Path),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MockRemoteEntry {
    raw: String,
    sha: String,
    time: u64,
    size: u64,
}

/// Strictly validate an `AURORA_CLOUD_MOCK_DIR` path: must canonicalize strictly
/// inside `/tmp/` (rejecting symlinks, `..` traversal, or `/tmp` itself).
pub fn validate_mock_cloud_dir(raw: &Path) -> Option<PathBuf> {
    if raw.as_os_str().is_empty() || !raw.is_absolute() {
        return None;
    }
    if raw.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    #[cfg(unix)]
    {
        let tmp_canon = std::fs::canonicalize(Path::new("/tmp")).ok()?;
        let canon = match std::fs::symlink_metadata(raw) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return None;
                }
                std::fs::canonicalize(raw).ok()?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let parent = raw.parent()?;
                let leaf = raw.file_name()?;
                let p_meta = std::fs::symlink_metadata(parent).ok()?;
                if is_symlink_or_reparse(&p_meta) || !p_meta.is_dir() {
                    return None;
                }
                std::fs::canonicalize(parent).ok()?.join(leaf)
            }
            Err(_) => return None,
        };
        if canon == tmp_canon || !canon.starts_with(&tmp_canon) {
            return None;
        }
        Some(canon)
    }
    #[cfg(not(unix))]
    {
        let _ = raw;
        None
    }
}

fn mock_app_dir(root: &Path, app_id: AppId) -> PathBuf {
    root.join("remote").join(app_id.to_string())
}

fn mock_load_remote(root: &Path, app_id: AppId) -> Result<Vec<MockRemoteEntry>, String> {
    let index = mock_app_dir(root, app_id).join("index.json");
    match std::fs::read(&index) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| format!("Invalid mock cloud index: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Could not read mock cloud index: {e}")),
    }
}

fn mock_save_remote(root: &Path, app_id: AppId, entries: &[MockRemoteEntry]) -> Result<(), String> {
    let dir = mock_app_dir(root, app_id);
    crate::store::ensure_private_dir(&dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(entries).map_err(|e| e.to_string())?;
    crate::store::write_private(&dir.join("index.json"), &bytes).map_err(|e| e.to_string())
}

/// Stateful isolated mock-Cloud session for `--demo --separate` + `AURORA_CLOUD_MOCK_DIR=/tmp/...`.
/// Routes directly through production `sync_reviewed_inner` with 0 Steam CM RPCs and 0 VDF touch.
pub struct MockCloudSession {
    root: PathBuf,
    reviews: HashMap<AppId, Review>,
}

impl MockCloudSession {
    /// Construct a session only if `raw_dir` passes strict `/tmp/` validation.
    pub fn new(raw_dir: &Path) -> Option<Self> {
        let root = validate_mock_cloud_dir(raw_dir)?;
        Some(Self { root, reviews: HashMap::new() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Execute a full production `sync_reviewed` pass against the isolated `/tmp/...` mock store.
    pub async fn sync(
        &mut self,
        t: &Target,
        mode: Mode,
        keep_local: &[String],
        keep_cloud: &[String],
        receipt: Option<&std::sync::Arc<()>>,
    ) -> CloudReport {
        let previous = self.reviews.remove(&t.app_id);
        let mut review = Review::new(t, previous, receipt);
        let claim = Ok(crate::offline::Claim::Absent);
        let mut report = sync_reviewed_inner(
            CloudTransport::MockLocal(&self.root),
            t,
            mode,
            keep_local,
            keep_cloud,
            &|| true,
            &mut review,
            &claim,
            false,
        )
        .await;
        if let Some(published) = review.publish(&mut report) {
            self.reviews.insert(t.app_id, published);
        }
        report
    }

    /// Convenience entrypoint for `--demo --separate` where `Client::from_sender`
    /// delivers `Command::CloudSync` without an out-of-band receipt channel.
    pub async fn sync_demo(
        &mut self,
        t: &Target,
        mode: Mode,
        keep_local: &[String],
        keep_cloud: &[String],
    ) -> CloudReport {
        let receipt = if !keep_local.is_empty() || !keep_cloud.is_empty() {
            self.reviews.get(&t.app_id).map(|r| r.receipt())
        } else {
            None
        };
        self.sync(t, mode, keep_local, keep_cloud, receipt.as_ref()).await
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_reviewed(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> CloudReport {
    sync_reviewed_with_quota(conn, t, mode, keep_local, keep_cloud, valid, review, claim, automatic).await.0
}

/// Keep RPC field-presence beside its report until the actor applies that
/// exact Check. The legacy CloudReport ABI has no optional limit field.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_reviewed_with_quota(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> (CloudReport, Option<u64>) {
    let (report, limit, _) = sync_reviewed_with_initial_status(
        conn, t, mode, keep_local, keep_cloud, valid, review, claim, automatic,
    ).await;
    (report, limit)
}

/// The additional in-process flag is only a typed transient listing failure
/// at the pre-transfer edge. It is not a conflict choice or permission.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_reviewed_with_initial_status(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> (CloudReport, Option<u64>, bool) {
    let mut limit = None;
    let mut pre_transfer_timeout = false;
    let report = sync_reviewed_inner_with_quota(
        CloudTransport::Live(conn), t, mode, keep_local, keep_cloud, valid, review, claim, automatic,
        &mut limit, &mut pre_transfer_timeout,
    ).await;
    let report = finish_live_check(mode, conn.is_closed(), report);
    let fresh = mode == Mode::Check && report.errors.is_empty() && !report.review_changed;
    (report, fresh.then_some(limit).flatten(), pre_transfer_timeout)
}

fn initial_listing_failure_can_offer_local(
    mode: Mode, automatic: bool, kind: CloudErrorKind, roots_current: bool,
    no_pending_claim: bool, live_grant: bool,
) -> bool {
    mode == Mode::Download && !automatic && kind == CloudErrorKind::Transient
        && roots_current && no_pending_claim && live_grant
}

#[test]
fn only_first_transient_listing_failure_offers_unsynced_local_play() {
    for mode in [Mode::Download, Mode::Sync, Mode::Check, Mode::Upload] {
        for kind in [CloudErrorKind::Transient, CloudErrorKind::Fatal, CloudErrorKind::Cancelled] {
            for flags in 0..16 {
                let automatic = flags & 1 != 0;
                let roots_current = flags & 2 != 0;
                let no_pending_claim = flags & 4 != 0;
                let live_grant = flags & 8 != 0;
                assert_eq!(initial_listing_failure_can_offer_local(
                    mode, automatic, kind, roots_current, no_pending_claim, live_grant,
                ), mode == Mode::Download && kind == CloudErrorKind::Transient && flags == 14);
            }
        }
    }
}

fn finish_live_check(mode: Mode, connection_closed: bool, mut report: CloudReport) -> CloudReport {
    if mode == Mode::Check && connection_closed && report.errors.is_empty() {
        // Quota is advisory, but successful listing followed by a dead CM is
        // not a fresh check. Never rebind an in-flight review to a new session.
        // A new read-only Check after reconnect gets the new connection/list.
        report.up_to_date = 0;
        report.review = None;
        report.conflicts.clear();
        return ownership::pause(report, "Steam Cloud disconnected during the check. Refresh after reconnecting.");
    }
    report
}

#[allow(clippy::too_many_arguments)]
async fn sync_reviewed_inner(
    transport: CloudTransport<'_>,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> CloudReport {
    let mut ignored_limit = None;
    let mut ignored_initial_failure = false;
    sync_reviewed_inner_with_quota(
        transport, t, mode, keep_local, keep_cloud, valid, review, claim, automatic, &mut ignored_limit,
        &mut ignored_initial_failure,
    ).await
}

/// Same full-changelist projection for transfer planning and read-only browsing.
/// The caller chooses whether to continue with a local comparison; this decoder never does.
fn decode_remote_list(
    list: &CCloudGetAppFileChangelistResponse,
    remote: &mut HashMap<String, RemoteFile>,
    unavailable: &mut HashMap<String, Vec<Tombstone>>,
    report: &mut CloudReport,
) -> Result<(), &'static str> {
    if list.is_only_delta() {
        return Err(ownership::PAUSED);
    }
    for f in &list.files {
        let prefix = match f.path_prefix_index {
            Some(i) => match list.path_prefixes.get(i as usize) {
                Some(prefix) => prefix.as_str(),
                None => return Err(ownership::PAUSED),
            },
            None => "",
        };
        let name = format!("{prefix}{}", f.file_name());
        let key = clean_name(&name);
        if f.persist_state() != ECloudStoragePersistState::KECloudStoragePersistStatePersisted {
            unavailable.entry(key).or_default().push(Tombstone {
                raw: name,
                state: f.persist_state(),
                time: f.time_stamp,
                size: f.raw_file_size,
                sha: f.sha_file.clone(),
            });
            continue;
        }
        let file = RemoteFile::from_changelist(name, f);
        let size = file.size;
        report.cloud_list_size_incomplete |= !file.size_reported;
        if let Err(reason) = insert_remote(remote, key, file) {
            return Err(reason);
        }
        let Some(total) = report.cloud_bytes.checked_add(size) else {
            return Err("Invalid Steam Cloud byte count.");
        };
        report.cloud_bytes = total;
    }
    report.cloud_files = remote.len() as u32;
    report.files = remote.iter().map(|(name, r)| r.report_file(name)).collect();
    report.files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(())
}

/// A read-only receipt for one visit. The same weak-lease identity as Properties
/// quota gates it; the domain type and request number cannot grant a comparison.
#[derive(Clone, Debug)]
pub struct BrowseTicket { pub(crate) scope: PropertiesQuotaTicket, request: u64 }

/// Broadcast event envelopes never expose remote names to a different consumer.
#[derive(Clone)]
pub struct BrowseReceipt {
    ticket: BrowseTicket,
    files: Option<std::sync::Arc<Vec<model::CloudFile>>>,
}
impl std::fmt::Debug for BrowseReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowseReceipt").field("request", &self.ticket.request).finish_non_exhaustive()
    }
}
impl BrowseReceipt {
    pub(crate) fn new(ticket: BrowseTicket, files: Option<Vec<model::CloudFile>>) -> Self {
        Self { ticket, files: files.map(std::sync::Arc::new) }
    }
}
pub struct BrowseVisit {
    ticket: BrowseTicket,
    _live: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl BrowseVisit {
    pub fn new(owner: u64, epoch: u64, app: AppId) -> Option<Self> {
        if owner == 0 || epoch == 0 || app == 0 { return None; }
        let request = crate::next_cloud_copy_request();
        if request == 0 { return None; }
        let live = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let scope = PropertiesQuotaTicket { owner, epoch, app, lease: std::sync::Arc::downgrade(&live) };
        Some(Self { ticket: BrowseTicket { scope, request }, _live: live })
    }
    pub fn read(&self, receipt: &BrowseReceipt, owner: u64, epoch: u64, app: AppId)
        -> Option<(BrowseTicket, Option<std::sync::Arc<Vec<model::CloudFile>>>)> {
        self.accepts(&receipt.ticket, owner, epoch, app)
            .then(|| (receipt.ticket.clone(), receipt.files.clone()))
    }
    pub fn ticket(&self) -> BrowseTicket { self.ticket.clone() }
    pub fn retire(&self) { self._live.store(false, std::sync::atomic::Ordering::Release); }
    pub fn accepts(&self, receipt: &BrowseTicket, owner: u64, epoch: u64, app: AppId) -> bool {
        self.ticket.request == receipt.request && self.ticket.scope.same(&receipt.scope)
            && receipt.scope.app == app && receipt.scope.current(owner, epoch)
    }
}
impl Drop for BrowseVisit {
    fn drop(&mut self) { self.retire(); }
}
#[cfg(test)]
mod w53_remote_cloud_tests {
    use super::*;
    use std::cell::Cell;
    use std::future::{pending, ready};
    use prost::Message;

    async fn browse_packet(bytes: Vec<u8>, code: i32) -> Option<Vec<model::CloudFile>> {
        let packet = net::Packet { emsg: 0, header: CMsgProtoBufHeader { eresult: Some(code), ..Default::default() }, body: bytes };
        let calls = Cell::new(0);
        let result = browse_files_once(77, Duration::from_secs(2), || true, |method, request| {
            assert_eq!(method, "Cloud.GetAppFileChangelist#1");
            assert_eq!((request.appid, request.synced_change_number), (Some(77), Some(0)));
            calls.set(calls.get()+1);
            ready(packet.check().and_then(|p| p.body::<CCloudGetAppFileChangelistResponse>()))
        }).await;
        // No upload, download, delete, local directory access or second RPC.
        assert_eq!(calls.get(), 1);
        result
    }

    #[test]
    fn w53_cloud_browse_receipt_opens_only_for_exact_visible_request() {
        let a = BrowseVisit::new(7, 9, 77).unwrap();
        let other = BrowseVisit::new(7, 9, 77).unwrap();
        let ticket = a.ticket();
        let files = Some(vec![model::CloudFile { raw: "fixture.sav".into(), ..Default::default() }]);
        let receipt = BrowseReceipt::new(ticket.clone(), files);
        assert!(a.read(&receipt, 7, 9, 77).unwrap().1.is_some());
        assert!(other.read(&receipt, 7, 9, 77).is_none());
        assert!(a.read(&receipt, 8, 9, 77).is_none());
        assert!(a.read(&receipt, 7, 10, 77).is_none());
        assert!(a.read(&receipt, 7, 9, 78).is_none());
        drop(a);
        assert!(!ticket.scope.current(7, 9));
        assert!(other.read(&receipt, 7, 9, 77).is_none());
    }

    #[tokio::test]
    async fn w53_cloud_browse_full_empty_timeout_delta_and_truncated_wire() {
        let mut list = CCloudGetAppFileChangelistResponse {
            current_change_number: Some(0), is_only_delta: Some(false), ..Default::default()
        };
        assert!(browse_packet(list.encode_to_vec(), net::eresult::OK).await.unwrap().is_empty());
        list.path_prefixes.push("remote/".into());
        list.files.push(CCloudAppFileInfo { file_name: Some("slot.sav".into()), path_prefix_index: Some(0),
            raw_file_size: Some(7), time_stamp: Some(19), ..Default::default() });
        let fixture = tempfile::tempdir().unwrap();
        let target = Target {
            app_id: 77, steam_id: 1, cell_id: 0, prefix_user: None,
            steam_root: Some(fixture.path().join("steam")), install_dir: fixture.path().join("game"),
            config: Some(CloudConfig { quota: 1000, max_files: 8, save_files: vec![model::SaveRule {
                root: "GameInstall".into(), path: "saves/sub".into(), pattern: "*.sav".into(),
                recursive: false, platforms: vec![],
            }], root_overrides: vec![] }),
        };
        std::fs::create_dir_all(&target.install_dir).unwrap();
        let occupied = target.install_dir.join("saves");
        std::fs::write(&occupied, b"fixture-not-a-directory").unwrap();
        assert!(target.scan_local().is_err(), "an incomplete local folder is not an empty comparison");
        let rows = browse_packet(list.encode_to_vec(), net::eresult::OK).await.unwrap();
        assert_eq!(std::fs::read(&occupied).unwrap(), b"fixture-not-a-directory");
        assert_eq!(rows.len(), 1);
        assert_eq!((&*rows[0].raw, rows[0].size_for_display(), rows[0].time), ("remote/slot.sav", Some(7), 19));
        assert!(browse_packet(list.encode_to_vec(), net::eresult::ACCESS_DENIED).await.is_none());
        list.is_only_delta = Some(true);
        assert!(browse_packet(list.encode_to_vec(), net::eresult::OK).await.is_none());
        list.is_only_delta = Some(false);
        list.files[0].path_prefix_index = Some(3);
        assert!(browse_packet(list.encode_to_vec(), net::eresult::OK).await.is_none());
        assert!(browse_packet(vec![0x12, 4, 0x0a], net::eresult::OK).await.is_none());
        assert!(browse_packet(Vec::new(), net::eresult::OK).await.is_none());
        assert!(browse_files_once(77, Duration::ZERO, || true, |_, _| pending()).await.is_none());
    }
}

/// A separate deliberate comparison. Do not derive it from a list response.
pub fn properties_compare_command(source: crate::CloudReportSource) -> Option<(crate::Command, u64)> {
    let request = crate::next_cloud_copy_request();
    (request != 0).then_some((crate::Command::CheckCloudCopy { source, request }, request))
}
impl BrowseTicket {
    pub fn number(&self) -> u64 { self.request }
}

/// A full response, not a default proto, delta or failed parse. Never scans a
/// local save directory, publishes a CloudReport, or obtains a transfer review.
async fn browse_files_once<F>(
    app: AppId, deadline: Duration, current: impl Fn() -> bool,
    call: impl FnOnce(&'static str, CCloudGetAppFileChangelistRequest) -> F,
) -> Option<Vec<model::CloudFile>>
where F: std::future::Future<Output = net::Result<CCloudGetAppFileChangelistResponse>> {
    if !current() { return None; }
    let request = CCloudGetAppFileChangelistRequest { appid: Some(app), synced_change_number: Some(0) };
    let list = tokio::time::timeout(deadline, call("Cloud.GetAppFileChangelist#1", request)).await.ok()?.ok()?;
    if !current() || list.is_only_delta() || (list.current_change_number.is_none() && list.is_only_delta != Some(false))
        || list.files.iter().any(|f| f.file_name().is_empty()
            || f.persist_state.is_some_and(|s| ECloudStoragePersistState::try_from(s).is_err())) { return None; }
    let mut report = CloudReport::default();
    decode_remote_list(&list, &mut HashMap::new(), &mut HashMap::new(), &mut report).ok()?;
    Some(report.files)
}

pub(crate) async fn browse_files(conn: &Connection, ticket: &BrowseTicket, valid: impl Fn() -> bool) -> Option<Vec<model::CloudFile>> {
    browse_files_once(ticket.scope.app, Duration::from_secs(10),
        || valid() && properties_quota_scope(&ticket.scope, conn.steam_id(), conn.is_logged_on(), conn.is_closed()).is_ok(),
        |method, request| async move { conn.call(method, &request).await }).await
}

#[allow(clippy::too_many_arguments)]
async fn sync_reviewed_inner_with_quota(
    transport: CloudTransport<'_>,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
    quota_limit: &mut Option<u64>,
    pre_transfer_timeout: &mut bool,
) -> CloudReport {
    // quota_bytes records ONLY a server readout; PICS remains an independent source.
    let mut report = CloudReport { app_id: t.app_id, finished: now(), ..Default::default() };
    if revoked(&mut report, valid) {
        return report;
    }
    // Unbound callers and a manual recheck must not manufacture a conflict for
    // titles without Cloud support, even when an old local queue entry exists.
    if !ownership::supports_cloud(t.config.as_ref()) { return report; }
    use crate::offline::Claim;
    let claim = match claim {
        Ok(claim) => claim,
        Err(reason) => return ownership::pause(report, reason),
    };
    if let Err(reason) = ownership::validate_claim_identity(t.steam_id, t.app_id, claim) {
        return ownership::pause(report, reason);
    }
    review.bind_pending(claim);
    let manual_pending = !automatic && !matches!(claim, Claim::Absent);
    let proof = match (automatic, claim) {
        (true, Claim::Verified(proof)) if crate::offline::retry_cloud_pending(t.steam_id, t.app_id) => Some(proof.clone()),
        (true, _) => return ownership::pause(report, ownership::PAUSED),
        (false, _) => None,
    };
    // Bind the roots before waiting for a remote listing. Check mode can
    // still display remote names when the local drive is unavailable.
    let target = t.clone();
    let roots = tokio::task::spawn_blocking(move || Storage::capture(&target)).await;
    if revoked(&mut report, valid) {
        return report;
    }
    // What's in the cloud.
    let mut unavailable: HashMap<String, Vec<Tombstone>> = HashMap::new();
    let mut remote: HashMap<String, RemoteFile> = HashMap::new();
    let remote_raw_empty = match transport {
        CloudTransport::Live(conn) => {
            let list: CCloudGetAppFileChangelistResponse = match cloud_rpc(
                conn,
                "Cloud.GetAppFileChangelist#1",
                &CCloudGetAppFileChangelistRequest { appid: Some(t.app_id), synced_change_number: Some(0) },
                valid,
            )
            .await
            {
                Ok(r) => r,
                Err(e) if e.kind == CloudErrorKind::Cancelled => {
                    report.errors.push((String::new(), e.message));
                    return report;
                }
                Err(e) => {
                    *pre_transfer_timeout = initial_listing_failure_can_offer_local(
                        mode, automatic, e.kind, matches!(&roots, Ok(Ok(_))),
                        matches!(claim, Claim::Absent), valid() && !conn.is_closed(),
                    );
                    report.errors.push((String::new(), format!("Couldn't reach Steam Cloud: {}", e.message)));
                    return report;
                }
            };
            if let Err(reason) = decode_remote_list(&list, &mut remote, &mut unavailable, &mut report) {
                return ownership::pause(report, reason);
            }
            if revoked(&mut report, valid) {
                return report;
            }
            if let Ok(q) = cloud_rpc::<_, CCloudClientGetAppQuotaUsageResponse>(
                conn,
                "Cloud.ClientGetAppQuotaUsage#1",
                &CCloudClientGetAppQuotaUsageRequest { appid: Some(t.app_id) },
                valid,
            )
            .await
            {
                *quota_limit = apply_quota_readout(&mut report, q);
            }
            list.files.is_empty()
        }
        CloudTransport::MockLocal(mock_root) => {
            let entries = match mock_load_remote(mock_root, t.app_id) {
                Ok(e) => e,
                Err(e) => {
                    report.errors.push((String::new(), e));
                    return report;
                }
            };
            let is_empty = entries.is_empty();
            for entry in entries {
                let key = clean_name(&entry.raw);
                let file = RemoteFile { raw: entry.raw, sha: entry.sha, time: entry.time, size: entry.size, size_reported: true };
                if let Err(reason) = insert_remote(&mut remote, key, file) {
                    return ownership::pause(report, reason);
                }
                let Some(total) = report.cloud_bytes.checked_add(entry.size) else {
                    return ownership::pause(report, "Invalid cloud byte count.");
                };
                report.cloud_bytes = total;
            }
            report.cloud_files = remote.len() as u32;
            report.files = remote.iter().map(|(name, r)| r.report_file(name)).collect();
            report.files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            is_empty
        }
    };

    if revoked(&mut report, valid) {
        return report;
    }
    // What's on this PC.
    let target = t.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let storage = roots.ok()?.ok()?;
        storage.verify().ok()?;
        Some((storage, target.scan_local().ok()?))
    }).await;
    let Ok(Some((storage, mut local))) = scan else {
        report.errors.push((String::new(), SCAN_FAILED.into()));
        return report;
    };
    if manual_pending && let Claim::Verified(queued) = claim && !queued.pending_slots_present(&local) {
        return ownership::pause(report, SCAN_FAILED);
    }
    // Sync/Upload may retire the queue even if all slots were already equal.
    // An unchanged path alone cannot identify a replaced library volume.
    let pending_sync = match claim {
        Claim::Verified(queued) if manual_pending && matches!(mode, Mode::Sync | Mode::Upload) => {
            let scope = match ownership::scope(t, &storage) {
                Ok(scope) => scope,
                Err(reason) => return ownership::pause(report, reason),
            };
            Some((queued, scope))
        }
        _ => None,
    };
    let mut check = match ownership::Check::new(t, &storage, proof) {
        Ok(check) => check,
        Err(reason) => return ownership::pause(report, reason),
    };
    let mut local_only = Vec::new();
    let mut observed_local = false;
    let mut absent = std::collections::HashSet::new();
    for name in remote.keys() {
        if !local.contains_key(name) {
            if let Some(p) = t.local_path(name) {
                absent.insert(name.as_str());
                local.insert(name.clone(), p);
            }
        }
    }
    let mut snap = match load_snapshot(t) {
        Ok(s) => s,
        Err(_) => return ownership::pause(report, ownership::QUEUE_ERROR),
    };
    let stamp = now();
    let mut uploads: Vec<(String, PathBuf, String, u64)> = Vec::new();
    let mut downloads = Vec::new();
    let mut converged = Vec::new();
    let mut conflicts = Vec::new();
    let mut restore_batch = space::Batch::default();

    for (name, path) in &local {
        if revoked(&mut report, valid) {
            return report;
        }
        let input = path.clone();
        let hashed = tokio::task::spawn_blocking(move || hash_local(&input)).await;
        let (local_sha, local_size) = match hashed.map_err(std::io::Error::other).and_then(|result| result) {
            Ok((sha, size)) => (Some(sha), size),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && absent.contains(name.as_str()) => (None, 0),
            Err(e) => {
                report.errors.push((name.clone(), e.to_string()));
                continue;
            }
        };
        let r = remote.get(name);
        let plan = decide(local_sha.as_deref(), r.map(|r| r.sha.as_str()), snap.files.get(name).map(|s| s.as_str()));
        let twin = plan == Plan::Upload && r.is_none() && documents_twin(name, path, &local, |key| {
            remote.contains_key(key) || unavailable.contains_key(key) || snap.files.contains_key(key)
        });
        if (plan == Plan::Same || twin) && let Some((queued, scope)) = &pending_sync
            && !queued.unreviewed_slot_matches(scope, name, path, local_sha.as_deref(), local_size)
        {
            return ownership::pause(report, ownership::PAUSED);
        }
        let tombstones = unavailable.get(name).map(Vec::as_slice).unwrap_or_default();
        if automatic && (!tombstones.is_empty() && matches!(plan, Plan::Upload | Plan::Skip)
            || twin && !documents_twin(name, path, &local, |key| remote.contains_key(key)))
        {
            return ownership::pause(report, ownership::PAUSED);
        }
        if let Err(reason) = check.observe(name, path, local_sha.as_deref(), local_size, r.map(|r| r.sha.as_str()), plan) {
            return ownership::pause(report, reason);
        }
        observed_local |= local_sha.is_some();
        // Keep all receipt and ownership checks above, even for aliases.
        if twin { continue; }
        let review_upload = !automatic && needs_upload_review(
            mode, plan, !path.starts_with(t.remote_dir()), !tombstones.is_empty() && r.is_none(),
        );
        let plan = if (manual_pending || review_upload) && plan != Plan::Same && let Some(local) = &local_sha {
            if r.is_none() {
                let row = CloudConflict { name: name.clone(), local_time: mtime(path), cloud_time: 0, local_size, cloud_size: 0 };
                if !review.observe_local(&row, path, local, snap.files.get(name), tombstones) {
                    return ownership::pause(report, ownership::PAUSED);
                }
                local_only.push((name.clone(), path.clone(), local.clone(), local_size));
                report.conflicts.push(row);
                continue;
            }
            Plan::Conflict
        } else { plan };
        review.track_transfer(plan, name, path, local_sha.as_deref(), r, tombstones);
        if matches!(plan, Plan::Conflict | Plan::Download) {
            restore_batch.add(
                (plan == Plan::Conflict).then_some(name.as_str()),
                path,
                r.filter(|file| file.size_reported).map(|file| file.size),
                local_sha.as_ref().map(|_| local_size),
            );
        }
        match plan {
            Plan::Same => {
                report.up_to_date += 1;
                if matches!(mode, Mode::Sync | Mode::Download) && let Some(r) = r {
                    converged.push(review::PlannedTransfer {
                        cloud_name: r.raw.clone(), local_path: path.clone(), target_sha: r.sha.clone(),
                    });
                }
                if let Some(sha) = local_sha {
                    snap.record(t, name.clone(), sha);
                }
            }
            Plan::Skip => {}
            Plan::Conflict => {
                let r = r.expect("conflict needs a cloud file");
                let local = local_sha.expect("conflict needs a local file");
                let row = CloudConflict { name: name.clone(), local_time: mtime(path), cloud_time: r.time, local_size, cloud_size: r.size };
                if !review.observe(&row, path, &local, r, snap.files.get(name), tombstones) {
                    report.errors.push((name.clone(), "Could not verify the conflicting save versions.".into()));
                }
                conflicts.push((name, path, r, local, local_size));
                report.conflicts.push(row);
            }
            Plan::Download if matches!(mode, Mode::Download | Mode::Sync) => {
                if let Some(remote) = r {
                    downloads.push((name, path, remote, local_sha));
                }
            }
            Plan::Upload if matches!(mode, Mode::Upload | Mode::Sync) => {
                if let Some(sha) = local_sha {
                    uploads.push((upload_name(name, r), path.clone(), sha, local_size));
                }
            }
            // Check mode, or the other direction: just count.
            Plan::Download | Plan::Upload => {}
        }
    }
    if revoked(&mut report, valid) || !report.errors.is_empty() {
        return report;
    }
    if !check.complete() {
        return ownership::pause(report, ownership::PAUSED);
    }
    if manual_pending && !observed_local && matches!(mode, Mode::Sync | Mode::Upload) {
        // A manual sync can reconcile a verified empty queue with two
        // empty scans. Never release a hold or interpret a missing slot,
        // an unreadable root or a remote tombstone as an empty session.
        let empty = mode == Mode::Sync && keep_local.is_empty() && keep_cloud.is_empty()
            && local.is_empty() && remote_raw_empty
            && t.config.as_ref().is_some_and(|cfg| cfg.save_files.is_empty())
            && pending_sync.as_ref().is_some_and(|(proof, scope)| proof.confirms_empty(t.steam_id, t.app_id, scope))
            && crate::offline::retry_cloud_pending(t.steam_id, t.app_id);
        if !empty {
            return ownership::pause(report, ownership::PAUSED);
        }
    }
    if let Err(e) = storage.verify() {
        report.errors.push((String::new(), e));
        return report;
    }
    if !report.conflicts.is_empty() {
        match ownership::scope(t, &storage) {
            Ok(scope) => review.bind_storage(scope),
            Err(reason) => return ownership::pause(report, reason),
        }
    }
    let resolution = if keep_local.is_empty() && keep_cloud.is_empty() {
        match review.decide(mode, keep_local, keep_cloud) {
            review::Decision::Inspect => review::ResolutionPlan::Inspect,
            review::Decision::Refresh => review::ResolutionPlan::Refresh,
            review::Decision::Apply => review::ResolutionPlan::Apply {
                keep_local: Vec::new(),
                keep_cloud: Vec::new(),
            },
        }
    } else if keep_local.is_empty()
        && !conflicts.is_empty()
        && !local_only.is_empty()
        && keep_cloud.len() == report.conflicts.len()
        && report.conflicts.iter().all(|c| keep_cloud.contains(&c.name))
    {
        review.resolve_choice(mode, &ConflictChoice::KeepCloud)
    } else {
        let choice = ConflictChoice::PerFile {
            keep_local: keep_local.to_vec(),
            keep_cloud: keep_cloud.to_vec(),
        };
        review.resolve_choice(mode, &choice)
    };
    // An inspection previews "use cloud"; an answer prices only the files
    // it actually selected. Never authorize a transfer from a displayed value.
    let selected = match &resolution {
        review::ResolutionPlan::Apply { keep_cloud, .. } if !keep_cloud.is_empty() => Some(keep_cloud.as_slice()),
        _ => None,
    };
    if selected.is_some() || (!conflicts.is_empty()
        && matches!(&resolution, review::ResolutionPlan::Inspect | review::ResolutionPlan::Refresh))
    {
        let (observation, actual) = restore_batch.measure(t.steam_id, t.app_id, selected).await;
        if revoked(&mut report, valid) {
            return report;
        }
        if let Err(e) = storage.verify() {
            report.errors.push((String::new(), e));
            return report;
        }
        if restore_preflight_requires_refresh(review, observation, actual, selected.is_some()) {
            // Changed volume / material capacity requires another decision,
            // even if a new restore would fit. No transfer, journal mutation
            // or rollback copy has begun. Publish the full fresh comparison.
            report.review_changed = true;
            return report;
        }
    }
    match resolution {
        review::ResolutionPlan::Cancelled | review::ResolutionPlan::Inspect => {
            if !report.conflicts.is_empty() {
                return report;
            }
        }
        review::ResolutionPlan::Refresh => {
            // Removal or convergence can turn a conflict into an ordinary
            // upload/download. Even then, never apply the stale answer.
            report.review_changed = true;
            if report.conflicts.is_empty() {
                report.errors.push((String::new(), review::CHANGED.into()));
            }
            return report;
        }
        review::ResolutionPlan::Apply {
            keep_local: resolved_local,
            keep_cloud: resolved_cloud,
        } => {
            if local_only.iter().any(|(name, _, _, _)| !resolved_local.contains(name)) {
                return ownership::pause(report, ownership::LOCAL_ONLY);
            }
            // When the user chooses cloud restore for every dual-sided conflict
            // (keeping zero remote conflicts local), preserve local-only Auto-Cloud
            // files untouched on disk instead of uploading them unexpectedly.
            let cloud_restore_only = !resolved_cloud.is_empty()
                && conflicts.iter().all(|(name, _, _, _, _)| resolved_cloud.contains(*name));
            if cloud_restore_only {
                // API-directory files can be ordinary uploads rather than conflict rows.
                // A cloud-restore decision does not authorize sending those new local files.
                uploads.retain(|(raw, _, _, _)| remote.contains_key(&clean_name(raw)));
            } else {
                uploads.extend(local_only);
            }
            for (name, path, remote, sha, local_size) in conflicts {
                if resolved_local.contains(name) {
                    // Use exactly the cloud name that was shown and rechecked.
                    uploads.push((remote.raw.clone(), path.clone(), sha, local_size));
                } else if resolved_cloud.contains(name) {
                    downloads.push((name, path, remote, Some(sha)));
                }
            }
            report.conflicts.clear();
        }
    }
    // Do not transfer part of a multi-file save while another file is
    // unresolved. A fresh, explicit choice resolves the next plan.
    if let Some((name, _, _, _)) = uploads.iter().find(|(_, _, _, size)| *size > u64::from(u32::MAX)) {
        report.errors.push((name.clone(), UPLOAD_SIZE_ERROR.into()));
        return report;
    }
    if !separate_destinations(
        downloads.iter().map(|(_, path, _, _)| path.as_path()),
        uploads.iter().map(|(_, path, _, _)| path.as_path()),
    ) {
        report.errors.push((String::new(), "Several cloud saves point to the same local file. Sync stopped.".into()));
        return report;
    }
    if let Some(error) = download_issue(downloads.iter().map(|(name, _, remote, _)| (name.as_str(), *remote))) {
        report.errors.push(error);
        return report;
    }
    if batch_ready(&report) && !downloads.is_empty() {
        // Before overwriting any local save, create a verifiable atomic rollback
        // backup (with SHA-1 manifest.json) tracked by an idempotent RetryJournal.
        // If backup fails, abort fail-closed before touching any target save.
        let planned_downloads: Vec<review::PlannedTransfer> = downloads
            .iter()
            .map(|(_, path, remote, _)| review::PlannedTransfer {
                cloud_name: remote.raw.clone(),
                local_path: (*path).clone(),
                target_sha: remote.sha.clone(),
            })
            .collect();
        let backup_base = backups_dir(t.app_id);
        let journal_path = backup_base.join(format!("retry-download-{}.json", t.steam_id));
        let mut journal = match review::RetryJournal::load_or_new(
            &journal_path, t.steam_id, t.app_id, review::RetryDirection::CloudWins,
            &planned_downloads, &converged,
        ) {
            Ok(j) => j,
            Err(e) => { report.errors.push((String::new(), e)); return report; }
        };
        let overwrite_targets: Vec<(String, PathBuf, String)> = downloads
            .iter()
            .filter_map(|(_, path, remote, local_sha)| {
                Some((remote.raw.clone(), (*path).clone(), local_sha.as_ref()?.clone()))
            })
            .collect();
        if !overwrite_targets.is_empty() {
            if let Err(e) = storage.verify() {
                report.errors.push((String::new(), e));
                return report;
            }
            if revoked(&mut report, valid) {
                return report;
            }
            let reuse = match journal.reuse_backup(&overwrite_targets) {
                Ok(reuse) => reuse,
                Err(e) => { report.review_changed = true; report.errors.push((String::new(), e)); return report; }
            };
            if !reuse {
                let backup_root = backup_base.clone();
                let account = t.steam_id;
                let app_id = t.app_id;
                let backup_res = tokio::task::spawn_blocking(move || {
                    let receipt = review::create_atomic_backup(
                        &backup_root,
                        account,
                        app_id,
                        stamp,
                        overwrite_targets.iter().map(|(name, path, _)| (name.as_str(), path.as_path())),
                    )?;
                    if let Some(ref r) = receipt && !r.covers(&overwrite_targets) {
                        // Preserve the snapshot; it cannot authorize this replacement.
                        return Err("save changed during sync".into());
                    }
                    Ok(receipt)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                match backup_res {
                    Ok(Some(receipt)) => {
                        tracing::info!(
                            "backed up {} local save(s) for app {} to {}",
                            receipt.entries.len(),
                            t.app_id,
                            receipt.backup_dir.display()
                        );
                        if let Err(e) = journal.attach_backup(receipt) {
                            report.errors.push((String::new(), e));
                            return report;
                        }
                    }
                    Ok(None) => {
                        report.errors.push((String::new(), review::CHANGED.into()));
                        return report;
                    }
                    Err(e) => {
                        report.errors.push((String::new(), format!("Could not back up local saves before overwriting: {e}")));
                        return report;
                    }
                }
            }
        }
        let backup = journal.backup_receipt().cloned().map(std::sync::Arc::new);
        // Complete every network fetch before making the first save visible. A
        // timeout on a later companion drops all private staging files; it never
        // leaves a new index paired with an old slot. Keep only paths, not whole
        // save payloads or one open file descriptor per download, between fetches.
        let mount = &storage;
        let mut staged = Vec::with_capacity(downloads.len());
        for (name, path, remote, original) in downloads {
            let fetched = match transport {
                CloudTransport::Live(conn) => stage_remote_download(conn, t, remote, path, valid, mount).await,
                CloudTransport::MockLocal(root) => stage_mock_download(root, t, remote, path, valid, mount).await,
            };
            match fetched {
                Ok(tmp) => staged.push((name, path, remote, original, tmp)),
                Err(e) => {
                    report.errors.push((name.clone(), e));
                    return report;
                }
            }
        }
        // Storage/authority, rollback bytes and originals may have changed while
        // awaiting a companion. Preflight the *entire* set without publishing.
        for (name, path, remote, original, tmp) in &staged {
            if let Err(e) = verify_install(t, path, remote, original.as_deref(), backup.as_ref(), tmp, valid, mount).await {
                report.errors.push(((*name).clone(), e));
                return report;
            }
        }
        // Persist the download retry journal only right before the first live save
        // overwrite begins: a network drop during staging never leaves an uncommitted
        // journal behind to block post-reconnect downloads of newer saves.
        if let Err(e) = journal.save(&journal_path) {
            report.errors.push((String::new(), e));
            return report;
        }
        for (name, path, remote, original, tmp) in staged {
            if let Err(e) = install_download(t, path, remote, original.as_deref(), backup.as_ref(), tmp, valid, mount).await {
                report.errors.push((name.clone(), e));
                return report;
            }
            let sha = remote.sha.clone();
            journal.mark_committed(remote.raw.clone(), sha.clone());
            report.downloaded += 1;
            snap.record(t, name.clone(), sha);
            if let Err(e) = journal.save(&journal_path) {
                report.errors.push((name.clone(), e));
                return report;
            }
        }
        if report.errors.is_empty() && journal.is_complete(&planned_downloads) {
            let _ = std::fs::remove_file(&journal_path);
        }
    }
    if !uploads.is_empty() && batch_ready(&report) && valid() {
        let planned_uploads: Vec<review::PlannedTransfer> = uploads
            .iter()
            .map(|(name, path, sha, _)| review::PlannedTransfer {
                cloud_name: name.clone(),
                local_path: path.clone(),
                target_sha: sha.clone(),
            })
            .collect();
        let upload_journal_path = backups_dir(t.app_id).join(format!("retry-upload-{}.json", t.steam_id));
        let mut upload_journal = match review::RetryJournal::load_or_new(
            &upload_journal_path, t.steam_id, t.app_id, review::RetryDirection::LocalWins,
            &planned_uploads, &[],
        ) {
            Ok(j) => j,
            Err(e) => { report.errors.push((String::new(), e)); return report; }
        };
        // An interrupted acknowledgement is reconciled against the fresh, complete
        // remote listing above: matching SHA => Same, never enqueue/submit it twice.
        // Do not persist an empty uncommitted upload journal before the upload starts
        // so a disconnect/proxy drop never leaves stale upload state behind on disk.
        let pending_uploads = uploads;
        {
            let lost = std::sync::atomic::AtomicBool::new(false);
            let allowed = || upload_allowed(&lost, valid, || storage.verify().is_ok());
            let result = match transport {
                CloudTransport::Live(conn) => upload(conn, t, &pending_uploads, &allowed).await,
                CloudTransport::MockLocal(mock_root) => upload_mock_local(mock_root, t, &pending_uploads, &allowed).await,
            };
            if lost.load(std::sync::atomic::Ordering::Relaxed) {
                report.errors.push((String::new(), SCAN_FAILED.into()));
                return report;
            }
            match result {
                Ok(done) => {
                    for (name, sha) in done {
                        upload_journal.mark_committed(name.clone(), sha.clone());
                        report.uploaded += 1;
                        snap.record(t, clean_name(&name), sha);
                    }
                    if !upload_journal.is_complete(&planned_uploads) {
                        if let Err(e) = upload_journal.save(&upload_journal_path) {
                            report.errors.push((String::new(), e));
                            return report;
                        }
                    }
                }
                Err(e) => report.errors.push((String::new(), e)),
            }
        }
        if report.errors.is_empty() && upload_journal.is_complete(&planned_uploads) {
            let _ = std::fs::remove_file(&upload_journal_path);
        }
    }
    if !revoked(&mut report, valid) && batch_ready(&report) && mode != Mode::Check {
        if let Err(e) = storage.verify() {
            report.errors.push((String::new(), e));
            return report;
        }
        if !revoked(&mut report, valid) && let Err(e) = save_snapshot(t, &snap) {
            // The session may retire an offline queue item only after the local
            // reconciliation receipt has reached durable private storage.
            report.errors.push((String::new(), format!("Could not save the cloud sync receipt: {e}")));
        }
        if report.errors.is_empty() {
            let backup_base = backups_dir(t.app_id);
            review::RetryJournal::cleanup_if_settled(
                &backup_base.join(format!("retry-download-{}.json", t.steam_id)),
                t.steam_id,
                t.app_id,
                review::RetryDirection::CloudWins,
                &converged,
            );
            review::RetryJournal::cleanup_if_settled(
                &backup_base.join(format!("retry-upload-{}.json", t.steam_id)),
                t.steam_id,
                t.app_id,
                review::RetryDirection::LocalWins,
                &converged,
            );
        }
    }
    revoked(&mut report, valid);
    report.finished = now();
    report
}

// A failed item drops previously staged TempPaths before the caller can publish
// any of them. Futures are driven sequentially to bound in-memory cloud bytes.
#[cfg(test)]
async fn stage_all<T, E, F: std::future::Future<Output = Result<T, E>>>(
    items: impl IntoIterator<Item = F>,
) -> Result<Vec<T>, E> {
    let mut staged = Vec::new();
    for item in items { staged.push(item.await?); }
    Ok(staged)
}

async fn stage_mock_download(
    mock_root: &Path, t: &Target, remote: &RemoteFile, path: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    let name = remote.raw.as_str();
    let clean = clean_name(name);
    let (base, segs) = t.resolve_cloud_target(&clean).ok_or_else(|| "Cloud file is not allowed by save rules".to_string())?;
    let expected = resolve_under_root(&base, &segs).ok_or_else(|| "Cloud file path traverses a symlink".to_string())?;
    if expected != path {
        return Err("Cloud file target path mismatch".into());
    }
    let blob_path = mock_app_dir(mock_root, t.app_id).join("blobs").join(&remote.sha);
    let data = tokio::task::spawn_blocking(move || std::fs::read(&blob_path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Mock cloud blob missing: {e}"))?;
    let sha = sha1(&data);
    if hex(&sha) != remote.sha {
        return Err("Mock cloud blob failed SHA-1 verification".into());
    }
    stage_download(t, path, name, &data, remote.time, valid, storage)
}

async fn upload_mock_local(
    mock_root: &Path,
    t: &Target,
    files: &[(String, PathBuf, String, u64)],
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<(String, String)>, String> {
    still_allowed(valid)?;
    let mut entries = mock_load_remote(mock_root, t.app_id)?;
    let blobs_dir = mock_app_dir(mock_root, t.app_id).join("blobs");
    crate::store::ensure_private_dir(&blobs_dir).map_err(|e| e.to_string())?;
    let mut done = Vec::with_capacity(files.len());
    for (name, path, expected_sha, size) in files {
        still_allowed(valid)?;
        let p = path.clone();
        let exp = expected_sha.clone();
        let sz = *size;
        let (data, sha) = tokio::task::spawn_blocking(move || read_for_upload(&p, &exp, sz))
            .await
            .map_err(|e| e.to_string())??;
        let sha_hex = hex(&sha);
        crate::store::write_private(&blobs_dir.join(&sha_hex), &data).map_err(|e| e.to_string())?;
        let ts = now();
        let key = clean_name(name);
        entries.retain(|e| clean_name(&e.raw) != key);
        entries.push(MockRemoteEntry {
            raw: name.clone(),
            sha: sha_hex.clone(),
            time: ts,
            size: data.len() as u64,
        });
        done.push((name.clone(), sha_hex));
    }
    still_allowed(valid)?;
    mock_save_remote(mock_root, t.app_id, &entries)?;
    Ok(done)
}

async fn bounded_body_with_expected(
    mut response: reqwest::Response,
    limit: u64,
    min_wire_len: Option<u64>,
) -> Result<Vec<u8>, CloudTransferError> {
    let expected_len = response.content_length();
    if expected_len.is_some_and(|length| length > limit) {
        return Err(CloudTransferError::fatal("Steam Cloud download exceeds size limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| classify_reqwest_error(&e))? {
        if chunk.len() as u64 > limit - bytes.len() as u64 {
            return Err(CloudTransferError::fatal("Steam Cloud download exceeds size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if expected_len.is_some_and(|length| bytes.len() as u64 != length) {
        return Err(CloudTransferError::transient(
            "Steam Cloud download was truncated before completion",
            None,
        ));
    }
    // Even if an upstream proxy strips Content-Length and drops the connection
    // mid-body, Steam's ClientFileDownload metadata tells us the exact wire size.
    if expected_len.is_none()
        && min_wire_len.is_some_and(|wire| wire > 0 && (bytes.len() as u64) < wire)
    {
        return Err(CloudTransferError::transient(
            "Steam Cloud download was truncated before completion",
            None,
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
async fn bounded_body_checked(response: reqwest::Response, limit: u64) -> Result<Vec<u8>, CloudTransferError> {
    bounded_body_with_expected(response, limit, None).await
}

#[cfg(test)]
async fn bounded_body(response: reqwest::Response, limit: u64) -> Result<Vec<u8>, String> {
    bounded_body_checked(response, limit).await.map_err(|e| e.message)
}

async fn verify_destination(path: &Path, original: Option<&str>) -> Result<(), String> {
    let input = path.to_owned();
    let current = tokio::task::spawn_blocking(move || hash_local(&input)).await;
    match current.map_err(std::io::Error::other).and_then(|v| v) {
        Ok((sha, _)) if Some(sha.as_str()) == original => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && original.is_none() => {}
        _ => return Err("save changed during sync".into()),
    }
    Ok(())
}

/// Stage in the target filesystem for atomic rename, using a private suffix
/// excluded from all save scans. Dropping the TempPath discards it.
fn stage_download(
    target: &Target, path: &Path, name: &str, data: &[u8], modified: u64,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    storage.verify()?;
    let (base, segs) = target.resolve_cloud_target(&clean_name(name)).ok_or(review::CHANGED)?;
    let verified = prepare_parent_under_root(&base, &segs)?;
    if verified != path { return Err(review::CHANGED.into()); }
    let mut tmp = cloud_temp(verified.parent().ok_or(review::CHANGED)?).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut tmp, data).map_err(|e| e.to_string())?;
    if let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(modified)).filter(|_| modified != 0) {
        let _ = tmp.as_file().set_modified(time);
    }
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    Ok(tmp.into_temp_path())
}

#[allow(clippy::too_many_arguments)]
async fn verify_install(
    target: &Target, path: &Path, remote: &RemoteFile, original: Option<&str>,
    backup: Option<&std::sync::Arc<BackupReceipt>>, tmp: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<(), String> {
    still_allowed(valid)?;
    storage.verify()?;
    let (base, segs) = target.resolve_cloud_target(&clean_name(&remote.raw)).ok_or(review::CHANGED)?;
    if resolve_under_root(&base, &segs).as_deref() != Some(path) || tmp.parent() != path.parent() {
        return Err(review::CHANGED.into());
    }
    let meta = std::fs::symlink_metadata(tmp).map_err(|e| e.to_string())?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() { return Err(review::CHANGED.into()); }
    verify_destination(tmp, Some(&remote.sha)).await?;
    if let Some(expected) = original {
        let receipt = backup.cloned().ok_or(review::CHANGED)?;
        let (owner, app) = (target.steam_id, target.app_id);
        let (key, dst, sha) = (remote.raw.clone(), path.to_owned(), expected.to_owned());
        tokio::task::spawn_blocking(move || receipt.verify_original(owner, app, &key, &dst, &sha))
            .await.map_err(|e| e.to_string())??;
    }
    verify_destination(path, original).await?;
    if resolve_under_root(&base, &segs).as_deref() != Some(path) { return Err(review::CHANGED.into()); }
    storage.verify()?;
    still_allowed(valid)
}

/// Recheck at the rename boundary; do not overwrite a newly appeared file.
#[allow(clippy::too_many_arguments)]
async fn install_download(
    target: &Target, path: &Path, remote: &RemoteFile, original: Option<&str>,
    backup: Option<&std::sync::Arc<BackupReceipt>>, tmp: tempfile::TempPath,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<(), String> {
    verify_install(target, path, remote, original, backup, &tmp, valid, storage).await?;
    if original.is_some() { tmp.persist(path) } else { tmp.persist_noclobber(path) }
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    std::fs::File::open(path.parent().ok_or(review::CHANGED)?)
        .and_then(|dir| dir.sync_all()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Fetch and verify a single cloud payload without publishing any save.
async fn stage_remote_download(
    conn: &Connection, t: &Target, remote: &RemoteFile, path: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    let name = remote.raw.as_str();
    let clean = clean_name(name);
    let (base, segs) = t.resolve_cloud_target(&clean).ok_or_else(|| "Cloud file is not allowed by save rules".to_string())?;
    let expected = resolve_under_root(&base, &segs).ok_or_else(|| "Cloud file path traverses a symlink".to_string())?;
    if expected != path {
        return Err("Cloud file target path mismatch".into());
    }
    let r: CCloudClientFileDownloadResponse = cloud_rpc(
        conn,
        "Cloud.ClientFileDownload#1",
        &CCloudClientFileDownloadRequest { appid: Some(t.app_id), filename: Some(name.to_string()), ..Default::default() },
        valid,
    )
    .await
    .map_err(|e| e.message)?;
    if r.encrypted() {
        return Err("This file is encrypted by Steam and can only be synced by the official client".into());
    }
    if r.sha_file().len() != 20 {
        return Err("Steam Cloud file is missing a 20-byte SHA-1 checksum".into());
    }
    if hex(r.sha_file()) != remote.sha {
        return Err("Cloud save changed during sync".into());
    }
    still_allowed(valid)?;
    let url = cloud_https_url(r.use_https(), r.url_host(), r.url_path())?;
    let host = url.host_str().unwrap_or_default().to_owned();
    let headers: Vec<(String, String)> = r
        .request_headers
        .iter()
        .map(|h| (h.name().to_owned(), h.value().to_owned()))
        .collect();
    let expected_wire = (r.file_size() > 0).then_some(r.file_size() as u64);
    let raw = retry_cloud_op(CloudRetryPolicy::default(), valid, evict_http_client, || {
        let url = url.clone();
        let host = host.clone();
        let headers = headers.clone();
        async move {
            let client = http_for_host(&host)?;
            let mut req = client.get(url);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            let resp = req.send().await.map_err(|e| classify_reqwest_error(&e))?;
            if resp.url().scheme() != "https" {
                return Err(CloudTransferError::fatal("Refusing non-HTTPS Steam Cloud redirect"));
            }
            if !resp.status().is_success() {
                let retry_after = parse_retry_after(resp.headers());
                return Err(classify_http_status(resp.status(), retry_after, "Steam Cloud answered"));
            }
            bounded_body_with_expected(resp, MAX_CLOUD_UNCOMPRESSED_BYTES, expected_wire).await
        }
    })
    .await
    .map_err(|e| e.message)?;
    let (data, _) = verify_cloud_download_bytes(&r, raw)?;
    stage_download(t, path, name, &data, r.time_stamp(), valid, storage)
}

/// Delete files from the game's cloud, by the names Steam stores them
/// under (`CloudFile::raw`). Copies on this PC stay, and aren't uploaded
/// again: the last-sync record still knows them, so the next sync treats
/// them as deleted in the cloud on purpose. Returns the names deleted.
pub async fn delete(conn: &Connection, t: &Target, names: &[String]) -> Result<Vec<String>, String> {
    delete_if(conn, t, names, &|| true).await
}

pub(crate) async fn delete_if(
    conn: &Connection,
    t: &Target,
    names: &[String],
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<String>, String> {
    still_allowed(valid)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let machine = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Aurora".into());
    let batch: CCloudBeginAppUploadBatchResponse = cloud_rpc(
        conn,
        "Cloud.BeginAppUploadBatch#1",
        &CCloudBeginAppUploadBatchRequest {
            appid: Some(t.app_id),
            machine_name: Some(machine),
            files_to_upload: Vec::new(),
            files_to_delete: names.to_vec(),
            client_id: Some(now()),
            app_build_id: Some(0),
        },
        valid,
    )
    .await
    .map_err(|e| e.message)?;
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for name in names {
        if !valid() {
            break;
        }
        let r = cloud_rpc::<_, CCloudClientDeleteFileResponse>(
            conn,
            "Cloud.ClientDeleteFile#1",
            &CCloudClientDeleteFileRequest { appid: Some(t.app_id), filename: Some(name.clone()), is_explicit_delete: Some(true), upload_batch_id: batch.batch_id },
            valid,
        )
        .await;
        match r {
            Ok(_) => done.push(name.clone()),
            Err(e) => failed.push(format!("{name}: {}", e.message)),
        }
    }
    complete_transfer(conn, t, &batch, names.len(), done, failed, valid).await
}

// End an opened batch even if it was cancelled. A failed batch must never
// be acknowledged as successful, including during the last file's RPC.
async fn complete_transfer<T>(
    conn: &Connection,
    t: &Target,
    batch: &CCloudBeginAppUploadBatchResponse,
    expected: usize,
    done: Vec<T>,
    mut failed: Vec<String>,
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<T>, String> {
    require_complete_batch(expected, done.len(), &mut failed);
    let allowed = still_allowed(valid);
    let success = failed.is_empty() && allowed.is_ok();
    let req = CCloudCompleteAppUploadBatchRequest {
        appid: Some(t.app_id),
        batch_id: batch.batch_id,
        batch_eresult: Some(if success { 1 } else { 2 }),
    };
    let completion: Result<(), String> = if allowed.is_ok() {
        cloud_rpc::<_, CCloudCompleteAppUploadBatchResponse>(
            conn,
            "Cloud.CompleteAppUploadBatchBlocking#1",
            &req,
            valid,
        )
        .await
        .map(|_| ())
        .map_err(|e| e.message)
    } else {
        conn.call::<_, CCloudCompleteAppUploadBatchResponse>("Cloud.CompleteAppUploadBatchBlocking#1", &req)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    allowed?;
    still_allowed(valid)?;
    finish_batch(done, failed, completion)
}

// A disconnect between two operations may be followed immediately by a
// reconnect. Current reachability cannot acknowledge an unattempted file.
fn require_complete_batch(expected: usize, committed: usize, errors: &mut Vec<String>) {
    if errors.is_empty() && (expected == 0 || expected != committed) {
        errors.push("Incomplete Steam Cloud batch. Reconnect and recheck the saves.".into());
    }
}

fn finish_batch<T>(done: Vec<T>, mut errors: Vec<String>, completion: Result<(), String>) -> Result<Vec<T>, String> {
    if let Err(e) = completion {
        errors.push(format!("completing cloud batch: {e}"));
    }
    if errors.is_empty() { Ok(done) } else { Err(errors.join("; ")) }
}

/// Send changed files up in one batch. Returns (name, sha) of each sent file.
async fn upload(conn: &Connection, t: &Target, files: &[(String, PathBuf, String, u64)], valid: &(dyn Fn() -> bool + Sync)) -> Result<Vec<(String, String)>, String> {
    still_allowed(valid)?;
    let machine = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Aurora".into());
    let batch: CCloudBeginAppUploadBatchResponse = cloud_rpc(
        conn,
        "Cloud.BeginAppUploadBatch#1",
        &CCloudBeginAppUploadBatchRequest {
            appid: Some(t.app_id),
            machine_name: Some(machine),
            files_to_upload: files.iter().map(|f| f.0.clone()).collect(),
            files_to_delete: Vec::new(),
            client_id: Some(now()),
            app_build_id: Some(0),
        },
        valid,
    )
    .await
    .map_err(|e| e.message)?;
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for (name, path, expected, size) in files {
        if !valid() {
            break;
        }
        // The upload batch may have waited behind other files or a user decision.
        if t.local_path(&clean_name(name)).as_ref() != Some(path) {
            failed.push("save changed during sync".into());
            break;
        }
        let (input, hash, size) = (path.clone(), expected.clone(), *size);
        let read = tokio::task::spawn_blocking(move || read_for_upload(&input, &hash, size)).await;
        let (data, sha) = match read.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(file) => file,
            Err(e) => {
                failed.push(format!("{name}: {e}"));
                break;
            }
        };
        if let Err(e) = still_allowed(valid) {
            failed.push(e);
            break;
        }
        let begin: Result<CCloudClientBeginFileUploadResponse, _> = cloud_rpc(
            conn,
            "Cloud.ClientBeginFileUpload#1",
            &CCloudClientBeginFileUploadRequest {
                appid: Some(t.app_id),
                file_size: Some(data.len() as u32),
                raw_file_size: Some(data.len() as u32),
                file_sha: Some(sha.clone()),
                time_stamp: Some(mtime(path)),
                filename: Some(name.clone()),
                cell_id: Some(t.cell_id),
                can_encrypt: Some(false),
                is_shared_file: Some(false),
                upload_batch_id: batch.batch_id,
                ..Default::default()
            },
            valid,
        )
        .await;
        let ok = match begin {
            Ok(b) if valid() => send_blocks_if(&b, &data, valid).await.and_then(|_| still_allowed(valid)),
            Ok(_) => Err(CANCELLED.into()),
            Err(e) => {
                failed.push(format!("{name}: {}", e.message));
                break;
            }
        };
        let commit_req = CCloudClientCommitFileUploadRequest {
            transfer_succeeded: Some(ok.is_ok() && valid()),
            appid: Some(t.app_id),
            file_sha: Some(sha.clone()),
            filename: Some(name.clone()),
        };
        let commit: Result<CCloudClientCommitFileUploadResponse, String> = if ok.is_ok() && valid() {
            cloud_rpc(conn, "Cloud.ClientCommitFileUpload#1", &commit_req, valid)
                .await
                .map_err(|e| e.message)
        } else {
            conn.call("Cloud.ClientCommitFileUpload#1", &commit_req)
                .await
                .map_err(|e| e.to_string())
        };
        match (ok, commit) {
            (Ok(()), Ok(c)) if c.file_committed() => done.push((name.clone(), hex(&sha))),
            (Err(e), _) => failed.push(format!("{name}: {e}")),
            (_, Err(e)) => failed.push(format!("{name}: {e}")),
            _ => failed.push(format!("{name}: Steam didn't accept the file")),
        }
        if !failed.is_empty() {
            break;
        }
    }
    complete_transfer(conn, t, &batch, files.len(), done, failed, valid).await
}

/// Upload a single shared file (e.g. Workshop content or preview image) via Steam Cloud.
pub(crate) async fn upload_shared_file(conn: &Connection, app_id: AppId, cell_id: u32, name: &str, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 > MAX_CLOUD_UNCOMPRESSED_BYTES {
        return Err("file exceeds maximum upload size".into());
    }
    let sha = sha1(data);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let begin: CCloudClientBeginFileUploadResponse = cloud_rpc(
        conn,
        "Cloud.ClientBeginFileUpload#1",
        &CCloudClientBeginFileUploadRequest {
            appid: Some(app_id),
            file_size: Some(data.len() as u32),
            raw_file_size: Some(data.len() as u32),
            file_sha: Some(sha.clone()),
            time_stamp: Some(now),
            filename: Some(name.to_string()),
            cell_id: Some(cell_id),
            can_encrypt: Some(false),
            is_shared_file: Some(true),
            ..Default::default()
        },
        &|| true,
    )
    .await
    .map_err(|e| e.message)?;
    let ok = send_blocks(&begin, data).await;
    let commit_req = CCloudClientCommitFileUploadRequest {
        transfer_succeeded: Some(ok.is_ok()),
        appid: Some(app_id),
        file_sha: Some(sha),
        filename: Some(name.to_string()),
    };
    let commit: Result<CCloudClientCommitFileUploadResponse, String> = if ok.is_ok() {
        cloud_rpc(conn, "Cloud.ClientCommitFileUpload#1", &commit_req, &|| true)
            .await
            .map_err(|e| e.message)
    } else {
        conn.call("Cloud.ClientCommitFileUpload#1", &commit_req)
            .await
            .map_err(|e| e.to_string())
    };
    match (ok, commit) {
        (Ok(()), Ok(c)) if c.file_committed() => Ok(()),
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e),
        _ => Err("Steam didn't commit the uploaded file".into()),
    }
}

const MAX_CLOUD_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

fn is_valid_cloud_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')) {
        return false;
    }
    let name = match host.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if port.parse::<u16>().ok().is_none_or(|p| p == 0) {
                return false;
            }
            h
        }
        None => host,
    };
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return false;
    }
    name.split('.').all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

fn cloud_https_url(use_https: bool, host: &str, path: &str) -> Result<reqwest::Url, String> {
    if !use_https {
        return Err("Refusing insecure plaintext HTTP Steam Cloud transfer".into());
    }
    if !is_valid_cloud_host(host) {
        return Err("Invalid Steam Cloud host".into());
    }
    if !path.starts_with('/') || path.contains('\\') || path.chars().any(|c| c.is_control()) {
        return Err("Invalid Steam Cloud URL path".into());
    }
    let parsed = reqwest::Url::parse(&format!("https://{host}{path}")).map_err(|e| format!("Invalid Steam Cloud URL: {e}"))?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() || parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err("Invalid Steam Cloud HTTPS URL".into());
    }
    Ok(parsed)
}

fn verify_cloud_download_bytes(r: &CCloudClientFileDownloadResponse, mut data: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), String> {
    if r.sha_file().len() != 20 {
        return Err("Steam Cloud file is missing a 20-byte SHA-1 checksum".into());
    }
    // Compressed files come as a one-file ZIP.
    if r.file_size() != r.raw_file_size() && data.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| e.to_string())?;
        let entry = zip.by_index(0).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(entry, MAX_CLOUD_UNCOMPRESSED_BYTES + 1), &mut out).map_err(|e| e.to_string())?;
        if out.len() as u64 > MAX_CLOUD_UNCOMPRESSED_BYTES {
            return Err("Decompressed Steam Cloud file exceeds size limit".into());
        }
        data = out;
    }
    let sha = sha1(&data);
    if sha.as_slice() != r.sha_file() {
        return Err("The downloaded file didn't match Steam's checksum".into());
    }
    Ok((data, sha))
}

/// Classification of a Steam Cloud RPC or HTTPS storage transfer error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudErrorKind {
    /// Retryable network/proxy interruption, timeout, truncation, or temporary 429/5xx.
    Transient,
    /// Non-retryable error (auth/permission, bad config/URL, checksum/size violation,
    /// plaintext/redirect rejection, 4xx client error, or dead CM channel).
    Fatal,
    /// Sync was cancelled because the login, storage mount, or settings changed.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTransferError {
    pub kind: CloudErrorKind,
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl CloudTransferError {
    fn transient(message: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self { kind: CloudErrorKind::Transient, message: message.into(), retry_after }
    }

    fn fatal(message: impl Into<String>) -> Self {
        Self { kind: CloudErrorKind::Fatal, message: message.into(), retry_after: None }
    }

    fn cancelled() -> Self {
        Self { kind: CloudErrorKind::Cancelled, message: CANCELLED.into(), retry_after: None }
    }
}

/// Bounded exponential reconnect/transfer backoff policy for Steam Cloud operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudRetryPolicy {
    /// Maximum attempts (including initial attempt; clamped to >= 1).
    pub max_attempts: u32,
    /// Backoff delay after attempt 1 fails.
    pub base_delay: Duration,
    /// Hard upper bound for backoff delay and server `Retry-After` hints.
    pub max_delay: Duration,
}

impl Default for CloudRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_millis(400),
            max_delay: Duration::from_secs(5),
        }
    }
}

impl CloudRetryPolicy {
    /// Compute the bounded backoff delay after `failed_attempt` (1-indexed).
    pub fn delay_for_attempt(&self, failed_attempt: u32, retry_after: Option<Duration>) -> Duration {
        let shift = failed_attempt.saturating_sub(1).min(30);
        let factor = 1u32 << shift;
        let exp = self
            .base_delay
            .checked_mul(factor)
            .unwrap_or(self.max_delay)
            .min(self.max_delay);
        match retry_after {
            Some(ra) => ra.max(exp).min(self.max_delay),
            None => exp,
        }
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().map(Duration::from_secs)
}

fn is_transient_io_kind(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
    )
}

/// Classify a Steam CM `net::Error` as transient (retryable on a live connection)
/// vs fatal (fail-closed immediately, including a closed/disconnected CM channel).
pub fn classify_net_error(err: &net::Error) -> CloudTransferError {
    match err {
        net::Error::Timeout => CloudTransferError::transient(err.to_string(), None),
        net::Error::Io(io) => {
            if io
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<net::ProxyTunnelError>())
                .is_some()
            {
                if err.is_retryable() {
                    CloudTransferError::transient(err.to_string(), None)
                } else {
                    CloudTransferError::fatal(err.to_string())
                }
            } else if is_transient_io_kind(io.kind()) {
                CloudTransferError::transient(err.to_string(), None)
            } else {
                CloudTransferError::fatal(err.to_string())
            }
        }
        net::Error::Http(req) => classify_reqwest_error(req),
        net::Error::EResult(_, _) => {
            if err.classify() == net::ErrorClass::ServiceTransient {
                CloudTransferError::transient(err.to_string(), None)
            } else {
                CloudTransferError::fatal(err.to_string())
            }
        }
        // Disconnected/WebSocket mean this Connection instance is dead; the outer
        // session reconnect loop establishes a new CM socket, so fail fast here.
        net::Error::Disconnected
        | net::Error::WebSocket(_)
        | net::Error::Decode(_)
        | net::Error::Truncated
        | net::Error::NoServers => CloudTransferError::fatal(err.to_string()),
    }
}

/// Classify an HTTP error status from Steam Cloud storage.
pub fn classify_http_status(
    status: reqwest::StatusCode,
    retry_after: Option<Duration>,
    prefix: &str,
) -> CloudTransferError {
    let msg = format!("{prefix} {status}");
    let code = status.as_u16();
    if matches!(code, 408 | 425 | 429) || (matches!(code, 500..=599) && !matches!(code, 501 | 505)) {
        CloudTransferError::transient(msg, retry_after)
    } else {
        CloudTransferError::fatal(msg)
    }
}

/// Strip ` for url (...)` (including signed cloud query parameters or credentials)
/// from reqwest error messages before storing in user-facing reports or logs.
fn sanitize_reqwest_message(err: &reqwest::Error) -> String {
    let raw = err.to_string();
    if let Some(idx) = raw.find(" for url (") {
        let before = &raw[..idx];
        let rest = &raw[idx + " for url (".len()..];
        if let Some(end) = rest.find(')') {
            return format!("{before}{}", &rest[end + 1..]);
        }
        return before.to_owned();
    }
    raw
}

fn is_terminal_proxy_or_tls_cause(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(err);
    while let Some(src) = cause {
        let lower = src.to_string().to_ascii_lowercase();
        if [
            "proxy authentication required",
            "407 proxy",
            "status 407",
            "invalid peer certificate",
            "unknown issuer",
            "certificate verify failed",
            "self signed certificate",
            "certificate has expired",
            "hostname mismatch",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            return true;
        }
        cause = src.source();
    }
    false
}

/// Classify a `reqwest::Error` from Steam Cloud HTTPS storage / `STEAMINRUST_PROXY`.
pub fn classify_reqwest_error(err: &reqwest::Error) -> CloudTransferError {
    use std::error::Error as _;
    if let Some(status) = err.status() {
        return classify_http_status(status, None, "Steam Cloud answered");
    }
    let msg = sanitize_reqwest_message(err);
    if err.is_redirect() || err.is_builder() {
        return CloudTransferError::fatal(msg);
    }
    if let Some(src) = err.source()
        && is_terminal_proxy_or_tls_cause(src)
    {
        return CloudTransferError::fatal(msg);
    }
    if err.is_timeout() || err.is_connect() || err.is_body() || err.is_request() {
        return CloudTransferError::transient(msg, None);
    }
    // Inspect the underlying cause chain before classifying `is_decode()` as fatal:
    // reqwest wraps hyper body EOF/truncation (e.g. proxy drop before Content-Length)
    // in `Kind::Decode` ("error decoding response body") with a transient I/O cause.
    let mut cause = err.source();
    while let Some(src) = cause {
        if src.is::<serde_json::Error>() {
            return CloudTransferError::fatal(msg);
        }
        if let Some(io) = src.downcast_ref::<std::io::Error>() {
            if is_transient_io_kind(io.kind()) {
                return CloudTransferError::transient(msg, None);
            }
        }
        let lower = src.to_string().to_ascii_lowercase();
        if [
            "connection closed before message completed",
            "end of file before message length reached",
            "incomplete message",
            "incomplete body",
            "unexpected end of file",
            "early eof",
            "connection reset",
            "broken pipe",
            "unexpected eof",
            "timed out",
            "proxy connect",
            "tunnel error",
            "dns error",
            "failed to lookup address",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            return CloudTransferError::transient(msg, None);
        }
        cause = src.source();
    }
    CloudTransferError::fatal(msg)
}

async fn sleep_while_valid(delay: Duration, valid: &(dyn Fn() -> bool + Sync)) -> bool {
    if !valid() {
        return false;
    }
    if delay.is_zero() {
        return true;
    }
    const SLICE: Duration = Duration::from_millis(50);
    let mut remaining = delay;
    while !remaining.is_zero() {
        let step = remaining.min(SLICE);
        tokio::time::sleep(step).await;
        if !valid() {
            return false;
        }
        remaining = remaining.saturating_sub(step);
    }
    true
}

async fn retry_cloud_op<T, F, Fut>(
    policy: CloudRetryPolicy,
    valid: &(dyn Fn() -> bool + Sync),
    mut on_transient: impl FnMut(),
    mut op: F,
) -> Result<T, CloudTransferError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, CloudTransferError>>,
{
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 0u32;
    loop {
        if !valid() {
            return Err(CloudTransferError::cancelled());
        }
        attempt += 1;
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) if err.kind != CloudErrorKind::Transient => return Err(err),
            Err(err) if attempt >= max_attempts => return Err(err),
            Err(err) => {
                on_transient();
                let delay = policy.delay_for_attempt(attempt, err.retry_after);
                tracing::debug!(
                    attempt,
                    max_attempts,
                    delay_ms = delay.as_millis() as u64,
                    error = %err.message,
                    "transient Steam Cloud transfer error; backing off before retry"
                );
                if !sleep_while_valid(delay, valid).await {
                    return Err(CloudTransferError::cancelled());
                }
            }
        }
    }
}

async fn cloud_rpc<Req: prost::Message, Resp: prost::Message + Default>(
    conn: &Connection,
    method: &str,
    req: &Req,
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Resp, CloudTransferError> {
    retry_cloud_op(CloudRetryPolicy::default(), valid, || {}, || async {
        conn.call(method, req).await.map_err(|e| classify_net_error(&e))
    })
    .await
}

fn build_cloud_http_client(
    proxy: &net::connection::ProxyResolution,
) -> Result<reqwest::Client, CloudTransferError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(120))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if attempt.url().scheme() != "https" {
                attempt.error("refusing non-HTTPS redirect")
            } else {
                attempt.follow()
            }
        }));
    builder = match proxy {
        net::connection::ProxyResolution::Direct => builder.no_proxy(),
        net::connection::ProxyResolution::Url(url) => {
            let p = reqwest::Proxy::all(url).map_err(|e| {
                CloudTransferError::fatal(format!("Invalid Steam Cloud proxy configuration: {e}"))
            })?;
            builder.no_proxy().proxy(p)
        }
    };
    builder.build().map_err(|e| {
        CloudTransferError::fatal(format!("Could not initialize Steam Cloud HTTPS client: {e}"))
    })
}

struct CloudHttpCache {
    slot: std::sync::Mutex<Option<(net::connection::ProxyResolution, reqwest::Client)>>,
}

impl CloudHttpCache {
    fn new() -> Self {
        Self { slot: std::sync::Mutex::new(None) }
    }

    fn get_or_build(
        &self,
        proxy: net::connection::ProxyResolution,
    ) -> Result<reqwest::Client, CloudTransferError> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_proxy, client)) = guard.as_ref()
            && *cached_proxy == proxy
        {
            return Ok(client.clone());
        }
        let client = build_cloud_http_client(&proxy)?;
        *guard = Some((proxy, client.clone()));
        Ok(client)
    }

    fn get_or_build_for_host(
        &self,
        host: &str,
    ) -> Result<reqwest::Client, CloudTransferError> {
        let proxy = net::connection::resolve_proxy_for_host(host);
        self.get_or_build(proxy)
    }

    fn evict(&self) {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    #[cfg(test)]
    fn cached_proxy(&self) -> Option<net::connection::ProxyResolution> {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(proxy, _)| proxy.clone())
    }
}

fn cloud_http_cache() -> &'static CloudHttpCache {
    static CACHE: std::sync::OnceLock<CloudHttpCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(CloudHttpCache::new)
}

pub(crate) fn http_for_host(host: &str) -> Result<reqwest::Client, CloudTransferError> {
    cloud_http_cache().get_or_build_for_host(host)
}

pub(crate) fn evict_http_client() {
    cloud_http_cache().evict();
}

#[cfg(test)]
pub(crate) fn cached_http_proxy() -> Option<net::connection::ProxyResolution> {
    cloud_http_cache().cached_proxy()
}

#[cfg(test)]
pub(crate) struct ProxyEnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    // Keep the async mutex guard last so Drop restores env + evicts cache while locked.
    _lock: tokio::sync::OwnedMutexGuard<()>,
}

#[cfg(test)]
impl ProxyEnvGuard {
    const KEYS: &[&'static str] = &[
        "STEAMINRUST_PROXY",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ];

    pub(crate) async fn lock_and_set(overrides: &[(&'static str, Option<&str>)]) -> Self {
        static LOCK: std::sync::LazyLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
            std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Mutex::new(())));
        let lock = LOCK.clone().lock_owned().await;
        let saved: Vec<_> = Self::KEYS.iter().map(|&k| (k, std::env::var_os(k))).collect();
        // SAFETY: serialized across all `client` tests via `LOCK` and restored on `Drop`.
        unsafe {
            for &k in Self::KEYS {
                std::env::remove_var(k);
            }
            for &(k, v) in overrides {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        evict_http_client();
        Self { saved, _lock: lock }
    }

    pub(crate) fn saved_proxy(&self) -> Option<&std::ffi::OsStr> {
        self.saved
            .iter()
            .find(|(k, _)| *k == "STEAMINRUST_PROXY")
            .and_then(|(_, v)| v.as_deref())
    }

    /// Restore all saved proxy env vars and evict the cached HTTP client while
    /// still holding `_lock`, returning the restored `STEAMINRUST_PROXY` value
    /// and post-eviction cache state for race-free assertions.
    pub(crate) fn restore_locked(
        self,
    ) -> (Option<std::ffi::OsString>, Option<net::connection::ProxyResolution>) {
        // SAFETY: `_lock` remains held until `self` drops at function exit.
        unsafe {
            for (k, prev) in &self.saved {
                match prev {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        evict_http_client();
        (std::env::var_os("STEAMINRUST_PROXY"), cached_http_proxy())
    }
}

#[cfg(test)]
impl Drop for ProxyEnvGuard {
    fn drop(&mut self) {
        // SAFETY: `_lock` remains held for the duration of `drop(&mut self)`.
        unsafe {
            for (k, prev) in &self.saved {
                match prev {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        evict_http_client();
    }
}

/// Upload the file body to wherever Steam said, block by block.
async fn send_blocks(b: &CCloudClientBeginFileUploadResponse, data: &[u8]) -> Result<(), String> {
    send_blocks_if(b, data, &|| true).await
}

async fn send_blocks_if(b: &CCloudClientBeginFileUploadResponse, data: &[u8], valid: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    for block in &b.block_requests {
        let url = cloud_https_url(block.use_https(), block.url_host(), block.url_path())?;
        let host = url.host_str().unwrap_or_default().to_owned();
        let method = block.http_method();
        let headers: Vec<(String, String)> = block
            .request_headers
            .iter()
            .map(|h| (h.name().to_owned(), h.value().to_owned()))
            .collect();
        let body: Vec<u8> = if !block.explicit_body_data().is_empty() {
            block.explicit_body_data().to_vec()
        } else {
            let start = usize::try_from(block.block_offset()).map_err(|_| "bad block range")?;
            let len = usize::try_from(block.block_length()).map_err(|_| "bad block range")?;
            let end = start
                .checked_add(len)
                .filter(|&e| e <= data.len())
                .ok_or("bad block range")?;
            data[start..end].to_vec()
        };
        retry_cloud_op(CloudRetryPolicy::default(), valid, evict_http_client, || {
            let url = url.clone();
            let host = host.clone();
            let headers = headers.clone();
            let body = body.clone();
            async move {
                let client = http_for_host(&host)?;
                // Steam's EHTTPMethod: 3 POST, 4 PUT.
                let mut req = match method {
                    3 => client.post(url),
                    _ => client.put(url),
                };
                for (k, v) in &headers {
                    req = req.header(k, v);
                }
                let resp = req
                    .body(body)
                    .send()
                    .await
                    .map_err(|e| classify_reqwest_error(&e))?;
                if resp.url().scheme() != "https" {
                    return Err(CloudTransferError::fatal(
                        "Refusing non-HTTPS Steam Cloud upload redirect",
                    ));
                }
                if !resp.status().is_success() {
                    let retry_after = parse_retry_after(resp.headers());
                    return Err(classify_http_status(resp.status(), retry_after, "upload answered"));
                }
                Ok(())
            }
        })
        .await
        .map_err(|e| e.message)?;
    }
    Ok(())
}

#[cfg(test)]
mod https_tests {
    use super::*;

    #[test]
    fn cloud_files_are_exclusive_and_uploads_detect_changed_content() {
        let root = tempfile::tempdir().unwrap();
        let a = cloud_temp(root.path()).unwrap();
        let b = cloud_temp(root.path()).unwrap();
        assert_ne!(a.path(), b.path());
        std::fs::write(a.path(), b"one").unwrap();
        let (sha, size) = hash_local(a.path()).unwrap();
        assert_eq!(size, 3);
        assert!(read_for_upload(a.path(), &sha, size).is_ok());
        backup_into(root.path(), "slots/a.sav", a.path()).unwrap();
        std::fs::write(a.path(), b"two").unwrap();
        assert!(read_for_upload(a.path(), &sha, size).is_err());
        backup_into(root.path(), "slots_a.sav", a.path()).unwrap();
        assert!(backup_into(root.path(), "slots/a.sav", a.path()).is_err());
        assert_eq!(std::fs::read(root.path().join("slots/a.sav")).unwrap(), b"one");
        assert_eq!(std::fs::read(root.path().join("slots_a.sav")).unwrap(), b"two");
    }

    #[test]
    fn partial_batch_and_completion_errors_reach_caller() {
        assert_eq!(finish_batch(vec![1], vec![], Ok(())).unwrap(), [1]);
        assert!(finish_batch(vec![1], vec!["missing save".into()], Ok(())).is_err());
        assert!(finish_batch(vec![1], vec![], Err("timeout".into())).is_err());
    }

    #[tokio::test]
    async fn download_caps_announced_and_chunked_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (response, allowed) in [
            ("Content-Length: 4\r\n\r\n", false),
            ("Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n", false),
            ("Content-Length: 3\r\n\r\nabc", true),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                stream.read(&mut [0; 4096]).await.unwrap();
                stream.write_all(format!("HTTP/1.1 200 OK\r\n{response}").as_bytes()).await.unwrap();
            });
            let response = reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().await.unwrap();
            let result = bounded_body(response, 3).await;
            if allowed {
                assert_eq!(result.unwrap(), b"abc");
            } else {
                assert!(result.unwrap_err().contains("size limit"));
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn send_blocks_refuses_plaintext_http() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hit_srv = hit.clone();
            let srv = tokio::spawn(async move {
                if let Ok((mut sock, _)) = tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept()).await.unwrap_or(Err(std::io::Error::other("timeout"))) {
                    hit_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
                }
            });

            let resp = CCloudClientBeginFileUploadResponse {
                block_requests: vec![ClientCloudFileUploadBlockDetails {
                    url_host: Some(addr.to_string()),
                    url_path: Some("/upload".into()),
                    use_https: Some(false),
                    http_method: Some(4),
                    explicit_body_data: Some(b"secret-save".to_vec()),
                    request_headers: vec![client_cloud_file_upload_block_details::HttpHeaders {
                        name: Some("Authorization".into()),
                        value: Some("Bearer top-secret".into()),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            };
            let res = send_blocks(&resp, b"secret-save").await;
            let _ = srv.await;

            assert!(res.is_err(), "send_blocks allowed use_https=false plaintext HTTP upload!");
            assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "send_blocks leaked Cloud headers over plaintext HTTP!");
        });
    }

    #[test]
    fn cloud_download_requires_https_and_mandatory_20_byte_sha1() {
        assert!(cloud_https_url(true, "steamcloud-usw2.storage.googleapis.com", "/upload/1").is_ok());
        assert!(cloud_https_url(false, "steamcloud-usw2.storage.googleapis.com", "/upload/1").is_err());
        assert!(cloud_https_url(true, "user@evil.com", "/upload/1").is_err());
        assert!(cloud_https_url(true, "evil.com/extra", "/upload/1").is_err());
        assert!(cloud_https_url(true, "steamcloud.local", "relative/path").is_err());

        let body = b"savegame-slot-1".to_vec();
        let good_sha = sha1(&body);

        let empty_sha_resp = CCloudClientFileDownloadResponse {
            file_size: Some(body.len() as u32),
            raw_file_size: Some(body.len() as u32),
            sha_file: Some(Vec::new()),
            use_https: Some(true),
            ..Default::default()
        };
        assert!(verify_cloud_download_bytes(&empty_sha_resp, body.clone()).is_err());

        let short_sha_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(good_sha[..19].to_vec()),
            ..empty_sha_resp.clone()
        };
        assert!(verify_cloud_download_bytes(&short_sha_resp, body.clone()).is_err());

        let mut wrong_sha = good_sha.clone();
        wrong_sha[0] ^= 0xff;
        let mismatch_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(wrong_sha),
            ..empty_sha_resp.clone()
        };
        assert!(verify_cloud_download_bytes(&mismatch_resp, body.clone()).is_err());

        let ok_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(good_sha.clone()),
            ..empty_sha_resp
        };
        let (out_data, out_sha) = verify_cloud_download_bytes(&ok_resp, body.clone()).unwrap();
        assert_eq!(out_data, body);
        assert_eq!(out_sha, good_sha);
    }
}

// These fixtures share the store's private test-process root. A repeated or
// overlapping fixture must fail rather than remove someone else's state.
#[cfg(test)]
fn require_absent_cloud_fixture_entry(path: &Path) {
    let err = std::fs::symlink_metadata(path)
        .expect_err("cloud fixture path must not already exist");
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

#[cfg(test)]
fn fresh_cloud_fixture_backups(t: &Target) -> PathBuf {
    let root = crate::store::test_profile_root();
    let config = crate::store::config_dir_for_read();
    assert_eq!(config, root.join("config"));
    assert_eq!(crate::store::local_data_dir(), root.join("data"));
    let snapshot = snapshot_path(t);
    let backup = backups_dir(t.app_id);
    assert!(snapshot.starts_with(root) && backup.starts_with(root));
    require_absent_cloud_fixture_entry(&snapshot);
    // The legacy lookup must be fresh too; never remove an existing receipt.
    require_absent_cloud_fixture_entry(
        &config.join("cloud").join(t.account().to_string()).join(format!("{}.json", t.app_id)),
    );
    require_absent_cloud_fixture_entry(&backup);
    backup
}

#[cfg(test)]
mod cloud_policy {
    use super::*;

    #[test]
    fn an_index_ready_for_upload_does_not_resolve_a_conflicting_slot() {
        assert_eq!(decide(Some("index-new"), Some("base"), Some("base")), Plan::Upload);
        assert_eq!(decide(Some("skipped-run"), Some("other-device"), Some("base")), Plan::Conflict);
        let mut report = CloudReport::default();
        report.conflicts.push(CloudConflict { name: "slot".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 });
        assert!(!batch_ready(&report));
        assert_eq!((report.uploaded, report.downloaded), (0, 0));
    }

    #[tokio::test]
    async fn cancelled_upload_and_offline_download_never_report_success() {
        // Closed uses an already disconnected in-memory channel. Neither
        // path below can reach file enumeration, a socket or an account.
        let conn = Connection::closed();
        let t = Target {
            app_id: 7, steam_id: 17, install_dir: PathBuf::new(), steam_root: None,
            config: None, cell_id: 0, prefix_user: None,
        };
        // Use a Cloud-capable title here: this case exercises a real transport
        // failure, not the intentional quiet skip for unsupported titles.
        let t = Target { config: Some(CloudConfig { quota: 1024, max_files: 2,
            root_overrides: vec![], save_files: vec![] }), ..t };
        let denied = || false;
        let files = [("index".to_string(), PathBuf::new(), "unused".to_string(), 0)];
        let error = upload(&conn, &t, &files, &denied).await.unwrap_err();
        assert_eq!(Err(error), still_allowed(&denied));
        let err = delete_if(&conn, &t, &["slot".into()], &denied).await.unwrap_err();
        assert_eq!(err, CANCELLED);
        let blocked = sync_if(&conn, &t, Mode::Sync, &[], &[], &denied).await;
        assert_eq!(blocked.errors, [(String::new(), CANCELLED.to_owned())]);
        let report = sync_if(&conn, &t, Mode::Download, &[], &[], &|| true).await;
        assert!(!report.errors.is_empty() && report.conflicts.is_empty());
        assert!(!batch_ready(&report));
        assert_eq!((report.uploaded, report.downloaded), (0, 0));
    }

    #[tokio::test]
    async fn sync_guarded_blocks_disabled_unsupported_and_official_handoff_without_network_or_conflicts() {
        let conn = Connection::closed();
        let supported = CloudConfig {
            quota: 1024 * 1024,
            max_files: 16,
            save_files: vec![],
            root_overrides: vec![],
        };
        let base_target = Target {
            app_id: 440,
            steam_id: 76561197960265729,
            install_dir: PathBuf::new(),
            steam_root: None,
            config: Some(supported),
            cell_id: 0,
            prefix_user: None,
        };
        let mut guard = ownership::SyncScopeGuard::new(base_target.steam_id, true, []);

        // 1) App without ufs config (None or empty) -> quiet skip, zero network/conflicts/uploads.
        for cfg in [
            None,
            Some(CloudConfig { quota: 0, max_files: 0, save_files: vec![], root_overrides: vec![] }),
        ] {
            let unsupported = Target { config: cfg, ..base_target.clone() };
            let report = sync_guarded(
                &conn, &unsupported, Mode::Sync, &[], &[],
                &mut guard, ownership::SyncAuthority::Aurora, &|| true,
            ).await;
            assert!(report.errors.is_empty() && report.conflicts.is_empty() && report.review.is_none());
            assert_eq!((report.uploaded, report.downloaded), (0, 0));
            // Direct/manual entry points must not bypass the same capability gate.
            let direct = sync_if(&conn, &unsupported, Mode::Upload, &["old-choice".into()], &[], &|| true).await;
            assert!(direct.errors.is_empty() && direct.conflicts.is_empty() && direct.review.is_none());
            assert_eq!((direct.uploaded, direct.downloaded), (0, 0));
        }

        // 2) Global cloud sync disabled -> quiet skip.
        guard.set_global_enabled(false);
        let global_off = sync_guarded(
            &conn, &base_target, Mode::Upload, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(global_off.errors.is_empty() && global_off.conflicts.is_empty());
        assert_eq!((global_off.uploaded, global_off.downloaded), (0, 0));
        guard.set_global_enabled(true);

        // 3) Per-game cloud sync disabled -> quiet skip.
        guard.set_app_disabled(440, true);
        let app_off = sync_guarded(
            &conn, &base_target, Mode::Upload, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(app_off.errors.is_empty() && app_off.conflicts.is_empty());
        assert_eq!((app_off.uploaded, app_off.downloaded), (0, 0));
        guard.set_app_disabled(440, false);

        // 4) Official Steam handoff owns the session -> quiet skip.
        guard.begin_official_handoff(440);
        let handoff = sync_guarded(
            &conn, &base_target, Mode::Sync, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(handoff.errors.is_empty() && handoff.conflicts.is_empty());
        assert_eq!((handoff.uploaded, handoff.downloaded), (0, 0));
        guard.end_official_handoff(440);

        // 5) Once allowed, sync_guarded enters sync_if (hits closed conn) and releases its lease.
        let allowed = sync_guarded(
            &conn, &base_target, Mode::Download, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(!allowed.errors.is_empty());
        assert_eq!(guard.current_owner(440), None);
    }

    #[tokio::test]
    async fn s4_3_g01c_06_failed_staging_after_disconnect_does_not_wedge_post_reconnect_cloud_download() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_143;
        let steam_id = 76561197960265729;
        let slot_path = game.join("saves/slot.sav");
        let local_v1 = b"local-save-v1";
        let cloud_v1 = b"cloud-save-v1";
        let local_v2 = b"local-save-v2-after-offline-play";
        let cloud_v2 = b"cloud-save-v2-from-other-device";
        std::fs::write(&slot_path, local_v1).unwrap();

        let raw_name = "%GameInstall%saves/slot.sav".to_string();
        let cloud_v1_sha = hex(&sha1(cloud_v1));
        let cloud_v2_sha = hex(&sha1(cloud_v2));

        // Seed remote index with cloud_v1 WITHOUT writing its blob so staging fails (simulating
        // a network drop after pre-overwrite backup creation, before any save is overwritten).
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: raw_name.clone(),
                sha: cloud_v1_sha,
                time: 1_767_225_600,
                size: cloud_v1.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let backup_base = fresh_cloud_fixture_backups(&t);
        let journal_path = backup_base.join(format!("retry-download-{steam_id}.json"));

        // 1) Initial Check sees conflict, publishes review receipt.
        let claim = Ok(crate::offline::Claim::Absent);
        let mut check1_review = Review::new(&t, None, None);
        let mut check1 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut check1_review, &claim, false,
        ).await;
        let pub1 = check1_review.publish(&mut check1).expect("conflict check should publish");
        assert_eq!(check1.conflicts.len(), 1);

        // 2) KeepCloud fails during remote fetch (missing blob = simulated network drop).
        //    Local save stays untouched and no uncommitted retry journal wedges future reconnects.
        let mut sync1_review = Review::new(&t, Some(pub1), check1.review.as_ref());
        let sync1 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, &[], std::slice::from_ref(&raw_name), &|| true,
            &mut sync1_review, &claim, false,
        ).await;
        assert!(!sync1.errors.is_empty());
        assert_eq!(sync1.downloaded, 0);
        assert_eq!(std::fs::read(&slot_path).unwrap(), local_v1);
        assert!(!journal_path.exists(), "failed staging must not persist an uncommitted retry journal");

        // 3) Before reconnect, both local save and cloud save advance to v2.
        std::fs::write(&slot_path, local_v2).unwrap();
        let blobs_dir = mock_app_dir(&mock_root, app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_v2_sha), cloud_v2).unwrap();
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: raw_name.clone(),
                sha: cloud_v2_sha,
                time: 1_767_225_900,
                size: cloud_v2.len() as u64,
            }],
        )
        .unwrap();

        // 4) After reconnect: fresh Check fetches updated changelist and detects v2 conflict.
        let mut check2_review = Review::new(&t, None, None);
        let mut check2 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut check2_review, &claim, false,
        ).await;
        let pub2 = check2_review.publish(&mut check2).expect("post-reconnect check should publish");
        assert!(check2.errors.is_empty());
        assert_eq!(check2.conflicts.len(), 1);
        assert_eq!(check2.conflicts[0].local_size, local_v2.len() as u64);
        assert_eq!(check2.conflicts[0].cloud_size, cloud_v2.len() as u64);

        // 5) Confirming KeepCloud after reconnect succeeds cleanly with atomic backup of local_v2.
        let mut sync2_review = Review::new(&t, Some(pub2), check2.review.as_ref());
        let sync2 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, &[], std::slice::from_ref(&raw_name), &|| true,
            &mut sync2_review, &claim, false,
        ).await;
        assert!(sync2.errors.is_empty(), "post-reconnect sync wedged: {:?}", sync2.errors);
        assert!(!sync2.review_changed);
        assert_eq!(sync2.downloaded, 1);
        assert_eq!(std::fs::read(&slot_path).unwrap(), cloud_v2);
        assert!(!journal_path.exists());

        // Latest rollback backup restores local_v2 cleanly.
        let latest = latest_backup(app_id, steam_id).expect("latest pre-overwrite backup");
        assert_eq!(restore_from_backup(&latest).unwrap().restored_files, 1);
        assert_eq!(std::fs::read(&slot_path).unwrap(), local_v2);

    }

    #[test]
    fn s4_3_g01c_06_closed_cm_at_check_publication_requires_a_fresh_read_only_check() {
        let listed = || CloudReport {
            app_id: 57,
            up_to_date: 1,
            review: Some(std::sync::Arc::new(())),
            conflicts: vec![CloudConflict { name: "synthetic.sav".into(), ..Default::default() }],
            ..Default::default()
        };

        // The list may have succeeded before CM closed during quota or scan.
        // No prior review handle or "up to date" result survives that closure.
        let stale = finish_live_check(Mode::Check, Connection::closed().is_closed(), listed());
        assert_eq!(stale.app_id, 57);
        assert!(stale.review_changed && stale.review.is_none());
        assert!(stale.conflicts.is_empty());
        assert_eq!((stale.up_to_date, stale.downloaded, stale.uploaded), (0, 0, 0));
        assert_eq!(stale.errors.len(), 1);

        // A new invocation on a live connection publishes only its own report.
        let fresh = finish_live_check(Mode::Check, false, CloudReport {
            app_id: 57, up_to_date: 2, ..Default::default()
        });
        assert!(fresh.errors.is_empty());
        assert_eq!((fresh.up_to_date, fresh.downloaded, fresh.uploaded), (2, 0, 0));

        // Preserve an existing error and do not reinterpret an acknowledged write.
        let mut cancelled = listed();
        cancelled.errors.push((String::new(), CANCELLED.into()));
        assert_eq!(finish_live_check(Mode::Check, true, cancelled).errors, [(String::new(), CANCELLED.into())]);
        assert!(finish_live_check(Mode::Upload, true, listed()).errors.is_empty());
    }

    #[test]
    fn s4_3_g01c_06_runtime_view_disconnect_and_reconnect_refresh_online_and_pending_queue() {
        use crate::{Event, Link, State};
        use std::sync::{Arc, Mutex};

        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 77, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();

        let mut emit = |ev: Event| {
            view.observe(&st, &ev);
            st.apply(&ev);
        };

        emit(Event::LoggedIn { steam_id: 77, account: "standalone".into() });
        emit(Event::Link(Link::Online));
        emit(Event::CloudSyncing { app_id: 440 });
        assert!(view.snapshot().unwrap().active.contains(&440));

        // Disconnect clears active syncs and marks runtime offline.
        emit(Event::CloudReport {
            report: CloudReport {
                app_id: 440,
                finished: 100,
                errors: vec![(String::new(), "Steam Cloud sync was interrupted.".into())],
                ..Default::default()
            },
            held_launch: None,
        });
        emit(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        let down = view.snapshot().unwrap();
        assert!(!down.online && down.active.is_empty() && down.conflicts.is_empty());

        // Reconnect emits Link::Online -> LoggedIn -> CloudPending + CloudPendingOwned.
        emit(Event::Link(Link::Online));
        emit(Event::LoggedIn { steam_id: 77, account: "standalone".into() });
        emit(Event::CloudPending(vec![440]));
        emit(Event::CloudPendingOwned { owner: 77, apps: vec![440] });
        let back = view.snapshot().unwrap();
        assert!(back.online);
        assert!(back.pending.is_none(), "legacy events are not a fresh paired queue");

        // Subsequent sync after reconnect completes and updates last_transfer cleanly.
        emit(Event::CloudSyncing { app_id: 440 });
        emit(Event::CloudReport {
            report: CloudReport { app_id: 440, finished: 200, uploaded: 1, ..Default::default() },
            held_launch: None,
        });
        let done = view.snapshot().unwrap();
        assert!(done.online && done.active.is_empty());
        assert_eq!(done.last_transfer, Some((440, 200)));
        assert_eq!(done.last, Some((440, 200, CloudRunResult::Transferred)));
    }

    #[test]
    fn s4_3_cloud_error_classification_and_backoff_bounds() {
        use reqwest::StatusCode;
        use std::io;

        // 1. net::Error classification: transient RPC hiccups retry; dead CM / auth / decode fail fast.
        assert_eq!(classify_net_error(&net::Error::Timeout).kind, CloudErrorKind::Transient);
        assert_eq!(
            classify_net_error(&net::Error::Io(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))).kind,
            CloudErrorKind::Transient
        );
        assert_eq!(
            classify_net_error(&net::Error::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"))).kind,
            CloudErrorKind::Transient
        );
        assert_eq!(
            classify_net_error(&net::Error::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))).kind,
            CloudErrorKind::Fatal
        );
        assert_eq!(classify_net_error(&net::Error::Disconnected).kind, CloudErrorKind::Fatal);
        assert_eq!(classify_net_error(&net::Error::Truncated).kind, CloudErrorKind::Fatal);
        assert_eq!(classify_net_error(&net::Error::NoServers).kind, CloudErrorKind::Fatal);

        for transient_er in [
            10,
            16,
            net::eresult::SERVICE_UNAVAILABLE,
            net::eresult::TRY_ANOTHER_CM,
            net::eresult::RATE_LIMIT_EXCEEDED,
        ] {
            assert_eq!(
                classify_net_error(&net::Error::EResult(transient_er, String::new())).kind,
                CloudErrorKind::Transient,
                "EResult {transient_er} should be transient"
            );
        }
        for fatal_er in [
            net::eresult::FAIL,
            net::eresult::INVALID_PASSWORD,
            net::eresult::LOGGED_IN_ELSEWHERE,
            8,
            9,
            net::eresult::ACCESS_DENIED,
            21,
            25,
            net::eresult::EXPIRED,
            net::eresult::LOGON_SESSION_REPLACED,
            35,
        ] {
            assert_eq!(
                classify_net_error(&net::Error::EResult(fatal_er, String::new())).kind,
                CloudErrorKind::Fatal,
                "EResult {fatal_er} should be fatal"
            );
        }

        // 2. HTTP status classification + Retry-After parsing.
        for transient_code in [
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let err = classify_http_status(transient_code, Some(Duration::from_secs(2)), "Steam Cloud answered");
            assert_eq!(err.kind, CloudErrorKind::Transient);
            assert_eq!(err.retry_after, Some(Duration::from_secs(2)));
        }
        for fatal_code in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::NOT_IMPLEMENTED,
        ] {
            let err = classify_http_status(fatal_code, None, "Steam Cloud answered");
            assert_eq!(err.kind, CloudErrorKind::Fatal);
        }

        let mut hdrs = reqwest::header::HeaderMap::new();
        hdrs.insert(reqwest::header::RETRY_AFTER, " 3 ".parse().unwrap());
        assert_eq!(parse_retry_after(&hdrs), Some(Duration::from_secs(3)));
        hdrs.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after(&hdrs), Some(Duration::from_secs(0)));
        hdrs.insert(reqwest::header::RETRY_AFTER, "Wed, 21 Oct 2026 07:28:00 GMT".parse().unwrap());
        assert_eq!(parse_retry_after(&hdrs), None);

        // 3. Exponential backoff progression, overflow guard, and Retry-After clamping.
        let policy = CloudRetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(400),
            max_delay: Duration::from_secs(5),
        };
        assert_eq!(policy.delay_for_attempt(1, None), Duration::from_millis(400));
        assert_eq!(policy.delay_for_attempt(2, None), Duration::from_millis(800));
        assert_eq!(policy.delay_for_attempt(3, None), Duration::from_millis(1600));
        assert_eq!(policy.delay_for_attempt(4, None), Duration::from_millis(3200));
        assert_eq!(policy.delay_for_attempt(5, None), Duration::from_secs(5));
        assert_eq!(policy.delay_for_attempt(u32::MAX, None), Duration::from_secs(5));
        assert_eq!(policy.delay_for_attempt(1, Some(Duration::from_secs(3))), Duration::from_secs(3));
        assert_eq!(policy.delay_for_attempt(1, Some(Duration::from_secs(9999))), Duration::from_secs(5));
    }

    #[tokio::test]
    async fn s4_3_retry_cloud_op_enforces_limits_fatal_fast_fail_and_cancellation() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let fast = CloudRetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
        };

        // 1. Transient errors recover within max_attempts and trigger on_transient pool eviction.
        let attempts = AtomicU32::new(0);
        let evictions = AtomicU32::new(0);
        let ok = retry_cloud_op(
            fast,
            &|| true,
            || { evictions.fetch_add(1, Ordering::SeqCst); },
            || {
                let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n < 3 {
                        Err(CloudTransferError::transient("proxy reset", None))
                    } else {
                        Ok(42u32)
                    }
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(ok, 42);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(evictions.load(Ordering::SeqCst), 2);

        // 2. Fatal error aborts immediately on attempt 1 with zero retries and zero evictions.
        let fatal_attempts = AtomicU32::new(0);
        let fatal_evictions = AtomicU32::new(0);
        let fatal_err = retry_cloud_op(
            fast,
            &|| true,
            || { fatal_evictions.fetch_add(1, Ordering::SeqCst); },
            || {
                fatal_attempts.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(CloudTransferError::fatal("HTTP 403 Forbidden")) }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(fatal_err.kind, CloudErrorKind::Fatal);
        assert_eq!(fatal_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(fatal_evictions.load(Ordering::SeqCst), 0);

        // 3. Persistent transient outage stops cleanly at exact max_attempts (never infinite).
        let exhausted_attempts = AtomicU32::new(0);
        let exhausted_evictions = AtomicU32::new(0);
        let exhausted = retry_cloud_op(
            fast,
            &|| true,
            || { exhausted_evictions.fetch_add(1, Ordering::SeqCst); },
            || {
                exhausted_attempts.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(CloudTransferError::transient("503 unavailable", None)) }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(exhausted.kind, CloudErrorKind::Transient);
        assert_eq!(exhausted_attempts.load(Ordering::SeqCst), 4);
        assert_eq!(exhausted_evictions.load(Ordering::SeqCst), 3);

        // 4. Cancellation before or during retry aborts immediately with CANCELLED.
        let valid = AtomicBool::new(true);
        let cancel_attempts = AtomicU32::new(0);
        let cancelled = retry_cloud_op(
            CloudRetryPolicy { max_attempts: 4, base_delay: Duration::from_secs(30), max_delay: Duration::from_secs(30) },
            &|| valid.load(Ordering::SeqCst),
            || { valid.store(false, Ordering::SeqCst); },
            || {
                cancel_attempts.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(CloudTransferError::transient("disconnect", None)) }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(cancelled.kind, CloudErrorKind::Cancelled);
        assert_eq!(cancelled.message, CANCELLED);
        assert_eq!(cancel_attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn s4_3_proxy_client_enforces_https_fails_closed_on_bad_proxy_and_switches_on_evict() {
        use net::connection::ProxyResolution;

        // Direct and valid proxy URLs build cleanly; malformed proxy URL fails closed as Fatal
        // (never falling back to an unconfigured default client).
        let direct = build_cloud_http_client(&ProxyResolution::Direct).unwrap();
        let err = direct.get("http://127.0.0.1:1/plaintext").send().await.unwrap_err();
        assert!(err.is_builder(), "direct client must still enforce https_only(true), got {err}");

        assert!(build_cloud_http_client(&ProxyResolution::Url("http://127.0.0.1:7890".into())).is_ok());
        let bad_proxy = build_cloud_http_client(&ProxyResolution::Url("://not-a-valid-proxy".into())).unwrap_err();
        assert_eq!(bad_proxy.kind, CloudErrorKind::Fatal);

        // Cache reuses client for unchanged proxy, rebuilds on proxy switch, and drops pool on evict().
        let cache = CloudHttpCache::new();
        assert!(cache.get_or_build(ProxyResolution::Direct).is_ok());
        assert!(cache.slot.lock().unwrap().as_ref().is_some_and(|(p, _)| *p == ProxyResolution::Direct));
        let proxy_url = ProxyResolution::Url("http://127.0.0.1:7890".into());
        assert!(cache.get_or_build(proxy_url.clone()).is_ok());
        assert!(cache.slot.lock().unwrap().as_ref().is_some_and(|(p, _)| *p == proxy_url));
        cache.evict();
        assert!(cache.slot.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn s4_3_bounded_body_flags_truncated_stream_as_transient_and_send_blocks_rejects_oob() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Server announces Content-Length: 10 but closes after 3 bytes (proxy/network drop).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc").await;
        });
        let resp = reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().await.unwrap();
        let err = bounded_body_checked(resp, 1024).await.unwrap_err();
        assert_eq!(err.kind, CloudErrorKind::Transient, "truncated download must be retryable transient: {err:?}");
        server.await.unwrap();

        // Out-of-bounds upload block range fails closed as Fatal before touching the network.
        let oob_resp = CCloudClientBeginFileUploadResponse {
            block_requests: vec![ClientCloudFileUploadBlockDetails {
                url_host: Some("steamcloud.example.com".into()),
                url_path: Some("/upload/block".into()),
                use_https: Some(true),
                http_method: Some(4),
                block_offset: Some(2),
                block_length: Some(10),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = send_blocks_if(&oob_resp, b"short", &|| true).await.unwrap_err();
        assert_eq!(err, "bad block range");
    }

    #[test]
    fn s4_3_runtime_view_disconnect_resets_awaiting_queue_owner() {
        use crate::{Event, Link, State};
        use std::sync::{Arc, Mutex};

        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 91, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();

        let mut emit = |ev: Event| {
            view.observe(&st, &ev);
            st.apply(&ev);
        };
        emit(Event::LoggedIn { steam_id: 91, account: "standalone".into() });
        emit(Event::Link(Link::Online));
        // Queue read started, then link drops before CloudPendingOwned arrives.
        emit(Event::CloudPending(vec![440]));
        emit(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        // Reconnect without a new CloudPending: orphaned CloudPendingOwned must not publish stale pending.
        emit(Event::Link(Link::Online));
        emit(Event::CloudPendingOwned { owner: 91, apps: vec![440] });
        assert!(view.snapshot().unwrap().pending.is_none());
    }

    #[tokio::test]
    async fn s4_3_failed_upload_leaves_no_orphan_journal_and_reconnect_recovers_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_144;
        let steam_id = 76561197960265729;
        let slot_path = game.join("saves/slot.sav");
        std::fs::write(&slot_path, b"local-upload-v1").unwrap();

        let t = Target {
            app_id,
            steam_id,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let backup_base = fresh_cloud_fixture_backups(&t);
        let upload_journal_path = backup_base.join(format!("retry-upload-{steam_id}.json"));

        // Seed a corrupt upload journal from an earlier crash, then simulate a disconnect on live upload.
        std::fs::create_dir_all(&backup_base).unwrap();
        std::fs::write(&upload_journal_path, b"{corrupt-upload-journal").unwrap();
        let raw_name = "%GameInstall%saves/slot.sav".to_string();
        let claim = Ok(crate::offline::Claim::Absent);

        // Live sync against closed connection fails cleanly without leaving any upload journal behind.
        let closed = Connection::closed();
        let mut r_fail = Review::new(&t, None, None);
        let failed = sync_reviewed_inner(
            CloudTransport::Live(&closed),
            &t, Mode::Upload, &[], &[], &|| true, &mut r_fail, &claim, false,
        ).await;
        assert!(!failed.errors.is_empty());
        assert_eq!(failed.uploaded, 0);

        // Reconnect: check & confirm KeepLocal against MockLocal self-heals the corrupt upload journal and succeeds.
        let mut check_rev = Review::new(&t, None, None);
        let mut check = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut check_rev, &claim, false,
        ).await;
        let pub_rev = check_rev.publish(&mut check).expect("local-only auto-cloud needs review");
        let mut up_rev = Review::new(&t, Some(pub_rev), check.review.as_ref());
        let uploaded = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, std::slice::from_ref(&raw_name), &[], &|| true, &mut up_rev, &claim, false,
        ).await;
        assert!(uploaded.errors.is_empty(), "upload recovery failed: {:?}", uploaded.errors);
        assert_eq!(uploaded.uploaded, 1);
        assert!(!upload_journal_path.exists(), "completed upload must leave no orphan retry journal");

    }

    #[tokio::test]
    async fn s4_3_g01c_06_steaminrust_proxy_disconnect_evicts_stale_client_and_reconnect_recovers_cleanly() {
        use net::connection::ProxyResolution;
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn read_http_head(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
            let mut buf = Vec::with_capacity(512);
            let mut chunk = [0u8; 512];
            while buf.len() < 16_384 {
                match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk)).await {
                    Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
                    Ok(Ok(n)) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            buf
        }

        // Bind a local loopback HTTP proxy listener (ZERO live internet dependency).
        // Mode: 0 = abrupt EOF on CONNECT, 1 = 502 Bad Gateway on CONNECT, 2 = healthy reconnect.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy_url = format!("http://{proxy_addr}");
        let mode = Arc::new(AtomicU8::new(0));
        let seen_requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let tls_hello_after_reconnect = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));

        let mode_srv = mode.clone();
        let seen_srv = seen_requests.clone();
        let tls_srv = tls_hello_after_reconnect.clone();
        let shutdown_srv = shutdown.clone();
        let proxy_server = tokio::spawn(async move {
            loop {
                if shutdown_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(Ok((mut stream, _))) = tokio::time::timeout(
                    Duration::from_millis(100),
                    listener.accept(),
                ).await else {
                    continue;
                };
                let head = read_http_head(&mut stream).await;
                let head_str = String::from_utf8_lossy(&head);
                let first_line = head_str.lines().next().unwrap_or_default().to_owned();
                seen_srv.lock().unwrap().push(first_line.clone());

                match mode_srv.load(Ordering::SeqCst) {
                    0 => {
                        // Simulate abrupt mid-tunnel proxy drop / EOF.
                        mode_srv.store(1, Ordering::SeqCst);
                        drop(stream);
                    }
                    1 => {
                        // Simulate upstream proxy outage (502 Bad Gateway on CONNECT).
                        let _ = stream
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = stream.shutdown().await;
                    }
                    _ => {
                        if first_line.starts_with("CONNECT ") {
                            let _ = stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await;
                            let _ = stream.flush().await;
                            let mut probe = [0u8; 64];
                            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut probe)).await {
                                // TLS record layer handshake (0x16) + TLS 1.x version major byte (0x03).
                                if n >= 2 && probe[0] == 0x16 && probe[1] == 0x03 {
                                    tls_srv.store(true, Ordering::SeqCst);
                                }
                            }
                            drop(stream);
                        } else {
                            let body = b"cloud-save-post-reconnect";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                            let _ = stream.shutdown().await;
                        }
                    }
                }
            }
        });

        let target_host = "steamcloud-usw2.storage.googleapis.com";
        let target_https_url = format!("https://{target_host}/cloud/slot.sav");
        let target_http_url = format!("http://{target_host}/cloud/slot.sav");

        // Guard STEAMINRUST_PROXY & ambient proxy env vars under a static mutex + RAII restore guard.
        // Deliberately set conflicting ambient HTTPS_PROXY + NO_PROXY=* to verify STEAMINRUST_PROXY wins.
        let env_guard = ProxyEnvGuard::lock_and_set(&[
            ("STEAMINRUST_PROXY", Some(&proxy_url)),
            ("HTTPS_PROXY", Some("http://127.0.0.1:1")),
            ("NO_PROXY", Some("*")),
        ])
        .await;

        // 1) Pre-disconnect: http_for_host resolves & caches STEAMINRUST_PROXY.
        assert_eq!(
            net::connection::resolve_proxy_for_host(target_host),
            ProxyResolution::Url(proxy_url.clone())
        );
        assert!(http_for_host(target_host).is_ok());
        assert_eq!(cached_http_proxy(), Some(ProxyResolution::Url(proxy_url.clone())));

        // 2) Disconnect phase: proxy drops CONNECT with EOF (attempt 1), then returns 502 (attempt 2).
        //    Both must classify as Transient, invoke on_transient eviction, and stop at max_attempts.
        let attempts = AtomicU32::new(0);
        let evictions = AtomicU32::new(0);
        let fast_policy = CloudRetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(20),
        };
        let disconnect_err = retry_cloud_op(
            fast_policy,
            &|| true,
            || {
                evictions.fetch_add(1, Ordering::SeqCst);
                evict_http_client();
                assert!(cached_http_proxy().is_none(), "transient eviction must drop stale pooled client");
            },
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                let url = target_https_url.clone();
                async move {
                    let client = http_for_host(target_host)?;
                    let resp = client.get(url).send().await.map_err(|e| classify_reqwest_error(&e))?;
                    if !resp.status().is_success() {
                        return Err(classify_http_status(resp.status(), None, "Steam Cloud answered"));
                    }
                    Ok(())
                }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(disconnect_err.kind, CloudErrorKind::Transient, "proxy EOF/502 must be transient: {disconnect_err:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(evictions.load(Ordering::SeqCst), 1);

        // Also verify connection-refused against a dead proxy port classifies as Transient.
        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);
        let dead_client = build_cloud_http_client(&ProxyResolution::Url(format!("http://{dead_addr}"))).unwrap();
        let dead_err = dead_client
            .get(&target_https_url)
            .send()
            .await
            .map_err(|e| classify_reqwest_error(&e))
            .unwrap_err();
        assert_eq!(dead_err.kind, CloudErrorKind::Transient, "refused proxy dial must be transient: {dead_err:?}");

        // Session disconnect evicts cached HTTP client pool while preserving STEAMINRUST_PROXY.
        evict_http_client();
        assert!(cached_http_proxy().is_none(), "disconnect must clear stale CloudHttpCache");
        assert_eq!(
            net::connection::resolve_proxy_for_host(target_host),
            ProxyResolution::Url(proxy_url.clone()),
            "STEAMINRUST_PROXY must remain preserved across disconnect"
        );

        // 3) Reconnect phase: proxy recovers on the same STEAMINRUST_PROXY address.
        mode.store(2, Ordering::SeqCst);
        let post_client = http_for_host(target_host).unwrap();
        assert_eq!(cached_http_proxy(), Some(ProxyResolution::Url(proxy_url.clone())));
        // Production https_only client establishes a fresh CONNECT tunnel and sends TLS ClientHello.
        let _ = post_client.get(&target_https_url).send().await;
        assert!(
            tls_hello_after_reconnect.load(Ordering::SeqCst),
            "post-reconnect Cloud HTTPS client must establish CONNECT tunnel through preserved STEAMINRUST_PROXY"
        );

        // Verify a full end-to-end HTTP payload transfer succeeds through the exact resolved STEAMINRUST_PROXY URL.
        let resolved_after = net::connection::resolve_proxy_for_host(target_host);
        let ProxyResolution::Url(resolved_url) = resolved_after else {
            panic!("expected preserved STEAMINRUST_PROXY URL after reconnect, got {resolved_after:?}");
        };
        assert_eq!(resolved_url, proxy_url);
        let forward_client = reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(&resolved_url).unwrap())
            .build()
            .unwrap();
        let ok_resp = forward_client.get(&target_http_url).send().await.unwrap();
        assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
        let body = bounded_body_checked(ok_resp, 1024).await.unwrap();
        assert_eq!(body, b"cloud-save-post-reconnect");

        // Verify the proxy listener saw all expected CONNECT + post-reconnect requests in order.
        let recorded = seen_requests.lock().unwrap().clone();
        assert!(
            recorded.iter().filter(|l| l.starts_with(&format!("CONNECT {target_host}:443"))).count() >= 3,
            "expected pre-reconnect EOF, 502, and post-reconnect CONNECT requests via proxy: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|l| l.starts_with(&format!("GET {target_http_url}"))),
            "expected post-reconnect GET through preserved STEAMINRUST_PROXY: {recorded:?}"
        );

        // 4) Cloud sync recovery under STEAMINRUST_PROXY: live closed-CM failure leaves no stale journal,
        //    and post-reconnect Check + KeepLocal Sync succeeds cleanly.
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_145;
        let steam_id = 76561197960265729;
        let slot_path = game.join("saves/slot.sav");
        std::fs::write(&slot_path, b"proxy-reconnect-save-v1").unwrap();
        let raw_name = "%GameInstall%saves/slot.sav".to_string();
        let t = Target {
            app_id,
            steam_id,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        let backup_base = fresh_cloud_fixture_backups(&t);
        let claim = Ok(crate::offline::Claim::Absent);

        let closed = Connection::closed();
        let mut disc_rev = Review::new(&t, None, None);
        let disc_report = sync_reviewed_inner(
            CloudTransport::Live(&closed),
            &t, Mode::Upload, &[], &[], &|| true, &mut disc_rev, &claim, false,
        ).await;
        assert!(!disc_report.errors.is_empty());
        assert_eq!(disc_report.uploaded, 0);

        let mut chk_rev = Review::new(&t, None, None);
        let mut chk = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut chk_rev, &claim, false,
        ).await;
        let pub_rev = chk_rev.publish(&mut chk).expect("post-reconnect check should publish review");
        let mut up_rev = Review::new(&t, Some(pub_rev), chk.review.as_ref());
        let up = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, std::slice::from_ref(&raw_name), &[], &|| true, &mut up_rev, &claim, false,
        ).await;
        assert!(up.errors.is_empty(), "post-reconnect cloud sync failed: {:?}", up.errors);
        assert_eq!(up.uploaded, 1);
        assert!(!backup_base.join(format!("retry-upload-{steam_id}.json")).exists());

        shutdown.store(true, Ordering::SeqCst);
        let _ = proxy_server.await;
        let expected_prev_proxy = env_guard.saved_proxy().map(std::ffi::OsStr::to_os_string);
        let (restored_proxy, cached_after) = env_guard.restore_locked();
        assert_eq!(restored_proxy, expected_prev_proxy, "RAII guard must restore STEAMINRUST_PROXY");
        assert!(cached_after.is_none(), "RAII guard drop must evict test proxy client");
    }

    #[tokio::test]
    async fn w94_g01c_06_net_proxy_and_reqwest_classification_redacts_urls_and_handles_tunnel_faults() {
        use net::ProxyTunnelError;
        use reqwest::StatusCode;
        use std::io;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. ProxyTunnelError & net::ErrorClass alignment from f342d672.
        for transient_tunnel in [
            ProxyTunnelError::TruncatedResponse,
            ProxyTunnelError::TimedOut,
            ProxyTunnelError::GatewayStatus(502),
            ProxyTunnelError::GatewayStatus(503),
            ProxyTunnelError::GatewayStatus(504),
        ] {
            let err = classify_net_error(&net::Error::Io(transient_tunnel.into_io_error()));
            assert_eq!(err.kind, CloudErrorKind::Transient, "{transient_tunnel:?} must be transient");
        }
        for fatal_tunnel in [
            ProxyTunnelError::AuthRequired,
            ProxyTunnelError::RefusedStatus(403),
            ProxyTunnelError::MalformedStatusLine,
            ProxyTunnelError::OversizedHeader,
        ] {
            let err = classify_net_error(&net::Error::Io(fatal_tunnel.into_io_error()));
            assert_eq!(err.kind, CloudErrorKind::Fatal, "{fatal_tunnel:?} must fail fast");
        }
        assert_eq!(
            classify_net_error(&net::Error::EResult(net::eresult::LOGIN_THROTTLED, String::new())).kind,
            CloudErrorKind::Transient
        );
        for kind in [io::ErrorKind::NetworkUnreachable, io::ErrorKind::HostUnreachable] {
            assert_eq!(
                classify_net_error(&net::Error::Io(io::Error::from(kind))).kind,
                CloudErrorKind::Transient
            );
        }

        // 2. HTTP status alignment (425/522 transient; 407/501/505 fatal).
        for code in [
            StatusCode::TOO_EARLY,
            StatusCode::from_u16(522).unwrap(),
            StatusCode::from_u16(524).unwrap(),
        ] {
            assert_eq!(
                classify_http_status(code, None, "Steam Cloud answered").kind,
                CloudErrorKind::Transient
            );
        }
        for code in [
            StatusCode::PROXY_AUTHENTICATION_REQUIRED,
            StatusCode::HTTP_VERSION_NOT_SUPPORTED,
        ] {
            assert_eq!(
                classify_http_status(code, None, "Steam Cloud answered").kind,
                CloudErrorKind::Fatal
            );
        }

        // 3. reqwest::Error status + keep-alive pre-header drop + signed URL query redaction.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for response in [
                None, // abrupt socket drop before response headers
                Some("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                Some("HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                if let Some(raw) = response {
                    let _ = sock.write_all(raw.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
                drop(sock);
            }
        });

        let secret_url = format!("http://{addr}/slot.sav?GoogleAccessId=svc&Signature=TOPSECRET_SIG_99");
        let drop_err = client.get(&secret_url).send().await.unwrap_err();
        let classified_drop = classify_reqwest_error(&drop_err);
        assert_eq!(classified_drop.kind, CloudErrorKind::Transient);
        assert!(!classified_drop.message.contains("TOPSECRET_SIG_99"), "leaked signed query: {}", classified_drop.message);

        let err_503 = client.get(&secret_url).send().await.unwrap().error_for_status().unwrap_err();
        let classified_503 = classify_net_error(&net::Error::Http(err_503));
        assert_eq!(classified_503.kind, CloudErrorKind::Transient);
        assert!(!classified_503.message.contains("TOPSECRET_SIG_99"));

        let err_407 = client.get(&secret_url).send().await.unwrap().error_for_status().unwrap_err();
        let classified_407 = classify_net_error(&net::Error::Http(err_407));
        assert_eq!(classified_407.kind, CloudErrorKind::Fatal);
        assert!(!classified_407.message.contains("TOPSECRET_SIG_99"));

        srv.await.unwrap();
    }

    #[tokio::test]
    async fn w94_g01c_06_loopback_mid_transfer_drop_retries_with_eviction_and_preserves_dirty_saves_until_reconnect() {
        use crate::{Event, Link, State};
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::{AtomicU32, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. Loopback fault-injection server:
        //    Attempt 1: abrupt pre-header TCP drop (keep-alive reset)
        //    Attempt 2: HTTP 503 Service Unavailable + Retry-After: 0
        //    Attempt 3: HTTP 200 OK with NO Content-Length header, truncated mid-body
        //    Attempt 4: HTTP 200 OK with complete SHA-1 verifiable cloud save payload
        let full_payload = b"aurora-cloud-save-v2-verified!".to_vec();
        let full_sha = sha1(&full_payload);
        let full_len = full_payload.len() as u64;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_hits = Arc::new(AtomicU32::new(0));
        let hits_srv = server_hits.clone();
        let payload_srv = full_payload.clone();
        let srv = tokio::spawn(async move {
            for step in 1u32..=4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                hits_srv.fetch_add(1, Ordering::SeqCst);
                match step {
                    1 => {
                        // Mid-transfer socket reset before headers.
                        drop(sock);
                    }
                    2 => {
                        let _ = sock
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = sock.shutdown().await;
                    }
                    3 => {
                        // Proxy strips Content-Length and drops connection after 7 bytes.
                        let _ = sock
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                            .await;
                        let _ = sock.write_all(&payload_srv[..7]).await;
                        let _ = sock.shutdown().await;
                    }
                    _ => {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload_srv.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&payload_srv).await;
                        let _ = sock.shutdown().await;
                    }
                }
            }
        });

        let evictions = AtomicU32::new(0);
        let policy = CloudRetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
        };
        let url = format!("http://{addr}/cloud/save.dat?sig=secret");
        let downloaded = retry_cloud_op(
            policy,
            &|| true,
            || {
                evictions.fetch_add(1, Ordering::SeqCst);
            },
            || {
                let url = url.clone();
                async move {
                    let client = reqwest::Client::builder().no_proxy().build().unwrap();
                    let resp = client.get(url).send().await.map_err(|e| classify_reqwest_error(&e))?;
                    if !resp.status().is_success() {
                        let ra = parse_retry_after(resp.headers());
                        return Err(classify_http_status(resp.status(), ra, "Steam Cloud answered"));
                    }
                    bounded_body_with_expected(resp, MAX_CLOUD_UNCOMPRESSED_BYTES, Some(full_len)).await
                }
            },
        )
        .await
        .expect("transient drops and Content-Length-stripped truncation must recover cleanly");
        srv.await.unwrap();

        assert_eq!(server_hits.load(Ordering::SeqCst), 4);
        assert_eq!(evictions.load(Ordering::SeqCst), 3);
        let dl_meta = CCloudClientFileDownloadResponse {
            file_size: Some(full_len as u32),
            raw_file_size: Some(full_len as u32),
            sha_file: Some(full_sha.clone()),
            use_https: Some(true),
            ..Default::default()
        };
        let (verified_bytes, verified_sha) = verify_cloud_download_bytes(&dl_meta, downloaded).unwrap();
        assert_eq!(verified_bytes, full_payload);
        assert_eq!(verified_sha, full_sha);

        // 2. End-to-end dirty local save preservation across disconnect + clean recovery state emission.
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_148;
        let steam_id = 76561197960265729;
        let dirty_bytes = b"unsynced-dirty-user-progress-v9";
        let slot_path = game.join("saves/slot.sav");
        std::fs::write(&slot_path, dirty_bytes).unwrap();
        let raw_name = "%GameInstall%saves/slot.sav".to_string();
        let t = Target {
            app_id,
            steam_id,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        let _ = fresh_cloud_fixture_backups(&t);
        let claim = Ok(crate::offline::Claim::Absent);

        // Runtime view tracks unsynced pending dirty state across disconnect -> reconnect -> recovery.
        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: steam_id, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();
        let mut emit = |ev: Event| {
            view.observe(&st, &ev);
            st.apply(&ev);
        };
        emit(Event::LoggedIn { steam_id, account: "standalone".into() });
        emit(Event::Link(Link::Online));
        emit(Event::CloudPending(vec![app_id]));
        emit(Event::CloudPendingOwned { owner: steam_id, apps: vec![app_id] });
        emit(Event::CloudSyncing { app_id });

        // Disconnect hits during conflict check / sync: local dirty save must stay intact on disk,
        // no snapshot written, and pending dirty state preserved across Link::Reconnecting.
        let closed = Connection::closed();
        let mut check_fail_rev = Review::new(&t, None, None);
        let check_fail = sync_reviewed_inner(
            CloudTransport::Live(&closed),
            &t, Mode::Check, &[], &[], &|| true, &mut check_fail_rev, &claim, false,
        ).await;
        assert!(!check_fail.errors.is_empty());
        assert_eq!(std::fs::read(&slot_path).unwrap(), dirty_bytes);
        assert!(!snapshot_path(&t).exists());

        emit(Event::CloudReport { report: check_fail, held_launch: None });
        emit(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        let while_down = view.snapshot().unwrap();
        assert!(!while_down.online);
        assert!(while_down.active.is_empty());
        assert!(while_down.pending.is_none(), "disconnect cannot expose an old queue");

        // Connectivity returns: fresh check + KeepLocal sync uploads dirty save and emits clean recovery.
        emit(Event::Link(Link::Online));
        emit(Event::CloudSyncing { app_id });
        let mut chk_rev = Review::new(&t, None, None);
        let mut chk = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut chk_rev, &claim, false,
        ).await;
        let pub_rev = chk_rev.publish(&mut chk).expect("post-reconnect check publishes review");
        let mut up_rev = Review::new(&t, Some(pub_rev), chk.review.as_ref());
        let recovered = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, std::slice::from_ref(&raw_name), &[], &|| true, &mut up_rev, &claim, false,
        ).await;
        assert!(recovered.errors.is_empty(), "post-reconnect recovery failed: {:?}", recovered.errors);
        assert_eq!(recovered.uploaded, 1);
        assert_eq!(std::fs::read(&slot_path).unwrap(), dirty_bytes);
        assert!(snapshot_path(&t).exists());

        let finished_ts = recovered.finished;
        emit(Event::CloudReport { report: recovered, held_launch: None });
        emit(Event::CloudPending(vec![]));
        emit(Event::CloudPendingOwned { owner: steam_id, apps: vec![] });
        let final_snap = view.snapshot().unwrap();
        assert!(final_snap.online);
        assert!(final_snap.active.is_empty());
        assert!(final_snap.conflicts.is_empty());
        assert!(final_snap.pending.is_none(), "legacy empty is not confirmed empty");
        assert_eq!(final_snap.last, Some((app_id, finished_ts, CloudRunResult::Transferred)));
        assert_eq!(final_snap.last_transfer, Some((app_id, finished_ts)));

    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_fixture_freshness_refuses_existing_state_without_removing_it() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("other-fixture");
        require_absent_cloud_fixture_entry(&path);
        std::fs::create_dir(&path).unwrap();
        let sentinel = path.join("receipt.json");
        std::fs::write(&sentinel, b"other fixture receipt").unwrap();
        assert!(std::panic::catch_unwind(|| require_absent_cloud_fixture_entry(&path)).is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"other fixture receipt");
        assert!(std::panic::catch_unwind(|| require_absent_cloud_fixture_entry(&sentinel)).is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"other fixture receipt");
    }

    #[test]
    fn cloud_batch_waits_for_all_files_and_permission() {
        let mut report = CloudReport::default();
        assert!(batch_ready(&report));
        assert!(still_allowed(&|| false).is_err());
        report.errors.push(("index".into(), "read failed".into()));
        assert!(!batch_ready(&report));
        report.errors.clear();
        report.conflicts.push(CloudConflict { name: "slot".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 });
        assert!(!batch_ready(&report));
    }

    #[test]
    fn stopped_sync_reports_cancellation_once_without_masking_a_file_error() {
        let mut report = CloudReport::default();
        assert!(!revoked(&mut report, &|| true));
        assert!(revoked(&mut report, &|| false));
        assert!(revoked(&mut report, &|| false));
        assert_eq!(report.errors, [(String::new(), CANCELLED.to_owned())]);
        assert!(!batch_ready(&report));
        report.errors = vec![("slot".into(), "changed".into())];
        assert!(revoked(&mut report, &|| false));
        assert_eq!(report.errors, [("slot".to_owned(), "changed".to_owned())]);
    }

    #[test]
    fn upload_cannot_outgrow_the_scanned_slot() {
        let mut growing = std::io::Cursor::new([1_u8; 64]);
        assert!(upload_bytes(&mut growing, 3).is_err());
        assert_eq!(growing.position(), 4);
        assert!(upload_bytes(&b"ab"[..], 3).is_err());
        assert_eq!(upload_bytes(&b"abc"[..], 3).unwrap(), b"abc");
        assert_eq!(upload_bytes(&mut growing, u64::from(u32::MAX) + 1).unwrap_err(), UPLOAD_SIZE_ERROR);
        assert_eq!(growing.position(), 4);
    }

    #[test]
    fn colliding_destinations_stop_before_the_first_replacement() {
        let entry = Path::new("saves/index");
        let slot = Path::new("saves/slot");
        assert!(!separate_destinations([entry, slot, slot].into_iter(), std::iter::empty()));
        assert!(!separate_destinations([entry, slot].into_iter(), [slot].into_iter()));
        assert!(separate_destinations([entry].into_iter(), [slot].into_iter()));
    }

    #[test]
    fn prelaunch_pull_rejects_file_directory_collisions_in_either_order() {
        let file = Path::new("saves/slot");
        let child = Path::new("saves/slot/chapter/current.sav");
        let sibling = Path::new("saves/slot-extra/current.sav");
        for [a, b] in [[file, child], [child, file]] {
            assert!(!separate_destinations([a, b].into_iter(), std::iter::empty()));
            assert!(!separate_destinations([a].into_iter(), [b].into_iter()));
        }
        assert!(separate_destinations([file, sibling].into_iter(), std::iter::empty()));
        assert!(separate_destinations([sibling].into_iter(), [child].into_iter()));
    }

    #[test]
    fn later_invalid_slot_blocks_index_before_any_download() {
        let index = RemoteFile { raw: "index".into(), sha: "a".repeat(40), time: 3, size: 4, size_reported: true };
        let mut slot = RemoteFile { raw: "slot".into(), sha: String::new(), time: 4, size: 8, size_reported: true };
        let plan = |slot: &RemoteFile| download_issue([("index", &index), ("slot", slot)]);
        assert_eq!(plan(&slot).unwrap().0, "slot");
        slot.sha = "b".repeat(40);
        slot.size = MAX_CLOUD_UNCOMPRESSED_BYTES + 1;
        assert_eq!(plan(&slot).unwrap().0, "slot");
        slot.size = MAX_CLOUD_UNCOMPRESSED_BYTES;
        assert!(plan(&slot).is_none());
    }

    #[test]
    fn deleted_documents_slot_cannot_return_under_an_api_alias() {
        let path = Path::new("remote/slot");
        let api = "slot";
        let rule = "%SteamCloudDocuments%slot";
        let local = BTreeMap::from([(rule.into(), path.to_owned()), (api.into(), path.to_owned())]);
        for (deleted, missing) in [(api, rule), (rule, api)] {
            assert!(documents_twin(missing, path, &local, |k| k == deleted));
            assert!(!documents_twin(deleted, path, &local, |k| k == deleted));
            assert!(!documents_twin(missing, path, &local, |_| true));
        }
    }

    #[test]
    fn known_documents_slot_does_not_need_a_second_api_entry() {
        let path = Path::new("remote/slot");
        let api = "slot";
        let rule = "%SteamCloudDocuments%slot";
        let local = BTreeMap::from([(rule.into(), path.to_owned()), (api.into(), path.to_owned())]);
        let mut remote: HashMap<String, RemoteFile> = HashMap::new();
        for (known, missing) in [(rule, api), (api, rule)] {
            remote.clear();
            remote.insert(known.into(), RemoteFile { raw: known.into(), sha: "a".repeat(40), time: 5, size: 1, size_reported: true });
            assert!(documents_twin(missing, path, &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(known, path, &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(missing, Path::new("remote/Slot"), &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(missing, path, &BTreeMap::new(), |k| remote.contains_key(k)));
        }
    }

    #[test]
    fn w43_changelist_size_presence_preserves_legacy_numbers_and_canonical_target() {
        let candidates = [None, Some(0), Some(17)];
        for raw_file_size in candidates {
            let wire = CCloudAppFileInfo { raw_file_size, ..Default::default() };
            let remote = RemoteFile::from_changelist("fixture.sav".into(), &wire);
            assert_eq!(remote.size, u64::from(wire.raw_file_size()));
            assert_eq!(remote.report_file("fixture.sav").reported_size(), raw_file_size.map(u64::from));
        }
        for names in [["save/slot", "save//slot"], ["save//slot", "save/slot"]] {
            let mut files = HashMap::new();
            for raw in names {
                let wire = CCloudAppFileInfo {
                    raw_file_size: (raw != "save/slot").then_some(0),
                    ..Default::default()
                };
                let remote = RemoteFile::from_changelist(raw.into(), &wire);
                assert_eq!(remote.size, 0);
                assert!(insert_remote(&mut files, clean_name(raw), remote).is_ok());
            }
            assert_eq!(upload_name("save/slot", files.get("save/slot")), "save/slot");
            let projected = files["save/slot"].report_file("save/slot");
            assert_eq!(projected.raw, "save/slot");
            assert_eq!(projected.reported_size(), None, "an alias cannot lend its size proof");
        }
    }

    #[test]
    fn equal_sha_aliases_select_the_same_raw_target_in_any_order() {
        let canonical = "save/slot";
        let first = "save//slot";
        let second = r"save\slot";
        let file = |raw: &str, sha: &str| RemoteFile {
            raw: raw.into(), sha: sha.repeat(40), time: 3, size: 4, size_reported: true,
        };
        for names in [
            vec![first, second], vec![second, first],
            vec![canonical, second, first], vec![first, canonical, second], vec![second, first, canonical],
        ] {
            let mut files = HashMap::new();
            for &name in &names {
                insert_remote(&mut files, clean_name(name), file(name, "a")).unwrap();
            }
            assert_eq!(files.len(), 1);
            let expected = if names.contains(&canonical) { canonical } else { first };
            assert_eq!(upload_name(canonical, files.get(canonical)), expected);
            assert_eq!(insert_remote(&mut files, clean_name(second), file(second, "b")), Err(ownership::PAUSED));
        }
    }

    #[test]
    fn ordinary_upload_updates_the_existing_legacy_slot() {
        let old = RemoteFile { raw: "save//slot".into(), sha: "base".into(), time: 3, size: 4, size_reported: true };
        let key = clean_name(&old.raw);
        assert_eq!(decide(Some("new"), Some(&old.sha), Some("base")), Plan::Upload);
        let mut files = BTreeMap::from([(old.raw.clone(), "base")]);
        files.insert(upload_name(&key, Some(&old)), "new");
        assert_eq!(files.len(), 1);
        assert_eq!(files[&old.raw], "new");
        assert_eq!(upload_name(&key, None), "save/slot");
    }

    #[test]
    fn canonical_root_does_not_fold_linux_slot_names() {
        let on_disk = format!("%{}%Saves/Slot1", canonical_root("GameInstall"));
        assert_eq!(clean_name("%gameinstall%Saves/Slot1"), on_disk);
        assert_ne!(clean_name("%GAMEINSTALL%Saves/slot1"), on_disk);
        assert_eq!(clean_name("%Unknown%Path"), "%Unknown%Path");
        assert_eq!(clean_name("folder/%gameinstall%Save"), "folder/%gameinstall%Save");
    }

    #[test]
    fn windows_cloud_keys_match_the_local_scan_without_renaming_the_remote() {
        let old = RemoteFile { raw: r"save\slot".into(), sha: "base".into(), time: 3, size: 4, size_reported: true };
        let local = "save/slot";
        let remote = BTreeMap::from([(clean_name(&old.raw), old)]);
        assert_eq!(decide(Some("base"), remote.get(local).map(|r| r.sha.as_str()), None), Plan::Same);
        assert_eq!(upload_name(local, remote.get(local)), r"save\slot");
        assert!(safe_rel_segments(&clean_name(r"save\..\other")).is_none());
        assert!(safe_rel_segments(&clean_name(r"\\share\slot")).is_none());
    }

    #[test]
    fn old_double_slash_names_match() {
        assert_eq!(clean_name("%WinAppDataLocal%KnightsEnd/Saved/SaveGames//Save02.sav"), "%WinAppDataLocal%KnightsEnd/Saved/SaveGames/Save02.sav");
        assert_eq!(clean_name("profile.dat"), "profile.dat");
        assert_eq!(clean_name("a///b"), "a/b");
    }

    #[test]
    fn interrupted_upload_requires_a_new_scan_after_remount() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let lost = AtomicBool::new(false);
        let valid = AtomicBool::new(true);
        let authorized = || valid.load(Relaxed);
        assert!(upload_allowed(&lost, authorized, || true));
        assert!(!upload_allowed(&lost, authorized, || false));
        assert!(!upload_allowed(&lost, authorized, || panic!("old batch resumed")));
        let fresh = AtomicBool::new(false);
        assert!(upload_allowed(&fresh, authorized, || true));
        assert!(!upload_allowed(&fresh, authorized, || {
            valid.store(false, Relaxed);
            true
        }));
        assert!(!fresh.load(Relaxed));
    }

    #[test]
    fn storage_loss_is_not_a_first_run() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("installed");
        let t = Target {
            app_id: 7, steam_id: 17, install_dir: game.clone(),
            steam_root: Some(root.path().to_owned()), config: None, cell_id: 0, prefix_user: None,
        };
        assert!(Storage::capture(&t).is_err());
        std::fs::create_dir(&game).unwrap();
        let storage = Storage::capture(&t).unwrap();
        assert!(t.scan_local().unwrap().is_empty());
        assert!(!t.remote_dir().exists());
        std::fs::rename(&game, root.path().join("retired")).unwrap();
        assert!(storage.verify().is_err());
        #[cfg(unix)]
        {
            std::fs::create_dir(&game).unwrap();
            assert!(storage.verify().is_err());
        }
    }

    #[test]
    fn incomplete_folders_are_not_empty_results() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("not-created");
        assert!(walk(&missing, true, true).unwrap().is_empty());
        assert!(walk(&missing, true, false).is_err());
        std::fs::write(&missing, b"occupied").unwrap();
        assert!(walk(&missing, true, true).is_err());
        assert!(scan_folder(root.path(), "not-created/sub").is_err());
    }

    #[test]
    fn cloud_scans_exclude_aborted_transfers_and_invalid_folders() {
        let root = tempfile::tempdir().unwrap();
        let t = Target {
            app_id: 10, steam_id: 1, cell_id: 0, prefix_user: None,
            steam_root: Some(root.path().join("steam")),
            install_dir: root.path().join("game"),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10,
                save_files: ["bad/../dir", "slots/{Steam3AccountID}"].map(|path| model::SaveRule {
                    root: "GameInstall".into(), path: path.into(), pattern: "*".into(), recursive: true, platforms: vec![],
                }).to_vec(),
                root_overrides: vec![],
            }),
        };
        let api = t.remote_dir();
        let slots = t.install_dir.join("slots/1");
        let wrong = t.install_dir.join("bad/dir");
        for dir in [&api, &slots, &wrong] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("ok.sav"), b"save").unwrap();
            std::fs::write(dir.join(".aurora-leftover.sircloud"), b"partial").unwrap();
        }
        let files = t.scan_local().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files["ok.sav"], api.join("ok.sav"));
        assert_eq!(files["%GameInstall%slots/{Steam3AccountID}/ok.sav"], slots.join("ok.sav"));
        for (key, path) in files {
            assert_eq!(t.local_path(&key).as_ref(), Some(&path));
        }
    }

    #[cfg(unix)]
    #[test]
    fn cloud_scan_does_not_walk_through_a_link_to_a_nested_save_folder() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("other/slots");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("a.sav"), b"unrelated").unwrap();
        std::os::unix::fs::symlink(root.path().join("other"), root.path().join("linked")).unwrap();
        let t = Target {
            app_id: 10, steam_id: 1, cell_id: 0, prefix_user: None,
            steam_root: Some(root.path().join("steam")), install_dir: root.path().to_owned(),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(), path: "linked/slots".into(), pattern: "*".into(), recursive: false, platforms: vec![],
                }],
                root_overrides: vec![],
            }),
        };
        assert!(t.scan_local().unwrap().is_empty());
    }

    #[test]
    fn rule_folders_have_single_slashes() {
        assert_eq!(rule_dir(r"KnightsEnd\Saved\SaveGames\"), "KnightsEnd/Saved/SaveGames");
        assert_eq!(rule_dir("/Saves/"), "Saves");
        assert_eq!(rule_dir(""), "");
    }

    #[test]
    fn deleted_slot_without_snapshot_requires_review() {
        let plan = decide(Some("local"), None, None);
        for mode in [Mode::Check, Mode::Download, Mode::Sync, Mode::Upload] {
            assert!(needs_upload_review(mode, plan, false, true));
            assert!(needs_upload_review(mode, plan, true, false));
            assert!(!needs_upload_review(mode, plan, false, false));
        }
        assert_eq!(decide(Some("local"), None, Some("old")), Plan::Skip);
    }

    #[tokio::test]
    async fn download_install_boundary_preserves_later_local_edits_and_rejects_damaged_backup() {
        let temp = tempfile::tempdir().unwrap();
        let t = Target {
            app_id: 12, steam_id: 17, cell_id: 0, prefix_user: None,
            steam_root: Some(temp.path().join("steam")), install_dir: temp.path().join("game"),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10, root_overrides: vec![],
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(),
                    recursive: false, platforms: vec![],
                }],
            }),
        };
        std::fs::create_dir_all(t.steam_root.as_ref().unwrap()).unwrap();
        std::fs::create_dir_all(t.install_dir.join("saves")).unwrap();
        let name = "%GameInstall%saves/slot.sav";
        let dst = t.local_path(name).unwrap();
        std::fs::write(&dst, b"local").unwrap();
        let expected = hash_local(&dst).unwrap().0;
        let store = Storage::capture(&t).unwrap();
        let rec = std::sync::Arc::new(review::create_atomic_backup(&temp.path().join("bk"),
            t.steam_id, t.app_id, 1, [(name, dst.as_path())]).unwrap().unwrap());
        let payload = rec.backup_dir.join(&rec.entries[0].backup_rel_path);
        let remote = RemoteFile { raw: name.into(), sha: hex(&sha1(b"cloud")), size: 5, time: 0, size_reported: true };
        let stage = || stage_download(&t, &dst, name, b"cloud", 0, &|| true, &store).unwrap();
        let tmp = stage();
        let staging_path = tmp.to_path_buf();
        let timeout = std::io::ErrorKind::TimedOut;
        let failed = stage_all([std::future::ready(Ok(tmp)), std::future::ready(Err(timeout))]).await;
        assert!(matches!(failed, Err(e) if e == timeout));
        assert!(!staging_path.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"local");
        rec.verify().unwrap();
        std::fs::write(&payload, b"fault").unwrap();
        assert!(install_download(&t, &dst, &remote, Some(&expected), Some(&rec), stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"local");
        std::fs::write(&payload, b"local").unwrap();
        std::fs::write(&dst, b"later").unwrap();
        assert!(install_download(&t, &dst, &remote, Some(&expected), Some(&rec), stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"later");
        // A path first seen as absent may not overwrite a file created while fetching.
        assert!(install_download(&t, &dst, &remote, None, None, stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"later");
    }

    #[tokio::test]
    async fn later_timeout_or_disconnect_discards_staging_without_a_single_publication() {
        use std::{cell::Cell, io::ErrorKind};
        // No transport, real paths or clock. The drop probe stands in for a TempPath.
        struct Staged<'a>(usize, &'a Cell<usize>);
        impl Drop for Staged<'_> {
            fn drop(&mut self) { self.1.set(self.1.get() + 1); }
        }
        for failure in [Some(ErrorKind::TimedOut), Some(ErrorKind::NotConnected), None] {
            let polled = Cell::new(0);
            let dropped = Cell::new(0);
            let result = stage_all((0..3).map(|i| {
                let (polled, dropped) = (&polled, &dropped);
                async move {
                    polled.set(polled.get() + 1);
                    if i == 1 && let Some(e) = failure { return Err(e); }
                    Ok(Staged(i, dropped))
                }
            })).await;
            let mut published = Vec::new();
            match result {
                Err(e) => {
                    assert_eq!(Some(e), failure);
                    assert_eq!((polled.get(), dropped.get()), (2, 1));
                }
                Ok(all) => {
                    assert_eq!(failure, None);
                    for slot in all { published.push(slot.0); }
                }
            }
            if failure.is_some() { assert!(published.is_empty()); }
            else { assert_eq!(published, [0, 1, 2]); assert_eq!(dropped.get(), 3); }
        }
    }

    #[test]
    fn reconnect_compares_content_even_when_all_three_versions_have_equal_length() {
        let original = b"slot:000";
        let offline_local = b"slot:001";
        let other_machine = b"slot:002";
        assert_eq!(original.len(), offline_local.len());
        assert_eq!(original.len(), other_machine.len());
        let original = hex(&sha1(original));
        let local = hex(&sha1(offline_local));
        let remote = hex(&sha1(other_machine));
        assert_eq!(decide(Some(&local), Some(&original), Some(&original)), Plan::Upload);
        assert_eq!(decide(Some(&original), Some(&remote), Some(&original)), Plan::Download);
        assert_eq!(decide(Some(&local), Some(&remote), Some(&original)), Plan::Conflict);
        assert_eq!(decide(Some(&local), Some(&local), Some(&original)), Plan::Same);
    }

    #[test]
    fn incomplete_batch_is_an_error_even_if_connection_returned() {
        for (expected, done, ok) in [(2, 0, false), (2, 1, false), (2, 2, true), (1, 2, false)] {
            let mut errors = Vec::new();
            require_complete_batch(expected, done, &mut errors);
            assert_eq!(finish_batch(vec![(); done], errors, Ok(())).is_ok(), ok);
        }
    }

    #[test]
    fn snapshot_migrates_only_full_matching_identity_and_retains_damaged_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let target = |owner, app| Target { app_id: app, steam_id: owner, install_dir: tmp.path().to_owned(),
            steam_root: None, prefix_user: None, config: None, cell_id: 0 };
        let a = target((1u64 << 32) + 7, 42);
        let b = target((2u64 << 32) + 7, 42);
        let old_path = tmp.path().join("7/42.json");
        let mut snap = Snapshot::default();
        snap.record(&a, "slot".into(), "a".repeat(40));
        std::fs::create_dir_all(old_path.parent().unwrap()).unwrap();
        std::fs::write(&old_path, serde_json::to_vec(&snap).unwrap()).unwrap();
        assert_eq!(load_snapshot_at(tmp.path(), &a).unwrap().verified(&a, "slot"), Some("a".repeat(40)));
        assert!(load_snapshot_at(tmp.path(), &b).unwrap().files.is_empty());
        let new_path = scoped_snapshot_path(tmp.path(), &b);
        assert_ne!(scoped_snapshot_path(tmp.path(), &a), new_path);
        std::fs::create_dir_all(new_path.parent().unwrap()).unwrap();
        std::fs::write(&new_path, b"{").unwrap();
        assert!(load_snapshot_at(tmp.path(), &b).is_err(), "a corrupt record is not a first sync");
        assert_eq!(std::fs::read(&new_path).unwrap(), b"{");
        std::fs::write(&new_path, serde_json::to_vec(&snap).unwrap()).unwrap();
        assert!(load_snapshot_at(tmp.path(), &b).is_err(), "moved full-owner record");
        assert!(load_snapshot_at(tmp.path(), &target(a.steam_id, 43)).unwrap().files.is_empty());
    }

    #[test]
    fn reconnect_reconciles_an_offline_edit_and_a_lost_batch_ack_from_fresh_bytes() {
        let root = tempfile::tempdir().unwrap();
        let slot = root.path().join("slot.sav");
        std::fs::write(&slot, b"before").unwrap();
        let (base, _) = hash_local(&slot).unwrap();
        std::fs::write(&slot, b"offline progress").unwrap();
        let (changed, _) = hash_local(&slot).unwrap();
        let mut submissions = 0;
        let mut remote = base.clone();
        // A disconnect before submission leaves the old remote so replay sends once.
        // A disconnect after submission but before the ACK leaves the new remote.
        for _ in 0..2 {
            let (local, _) = hash_local(&slot).unwrap();
            match decide(Some(&local), Some(&remote), Some(&base)) {
                Plan::Upload => { submissions += 1; remote = local; }
                Plan::Same => {}
                unexpected => panic!("unexpected replay plan {unexpected:?}"),
            }
        }
        assert_eq!(submissions, 1);
        assert_eq!(remote, changed);
        assert_eq!(decide(Some(&changed), Some("another-version"), Some(&base)), Plan::Conflict);
        assert_eq!(std::fs::read(&slot).unwrap(), b"offline progress");
    }

    #[test]
    fn control_metadata_is_never_a_wildcard_save_or_restore_target() {
        let root = tempfile::tempdir().unwrap();
        let control = root.path().join("RemoteCache.VDF");
        let slot = root.path().join("slot.sav");
        std::fs::write(&control, b"synthetic control sentinel").unwrap();
        std::fs::write(&slot, b"synthetic save").unwrap();
        assert_eq!(walk(root.path(), true, false).unwrap(), vec![slot]);
        assert!(safe_rel_segments("child/REMOTECACHE.VDF").is_none());
        assert_eq!(std::fs::read(&control).unwrap(), b"synthetic control sentinel");
    }

    #[test]
    fn decides_like_steam() {
        // Never synced: missing locally -> download; only local -> upload.
        assert_eq!(decide(None, Some("a"), None), Plan::Download);
        assert_eq!(decide(Some("a"), None, None), Plan::Upload);
        // Changed only in the cloud / only here.
        assert_eq!(decide(Some("a"), Some("b"), Some("a")), Plan::Download);
        assert_eq!(decide(Some("b"), Some("a"), Some("a")), Plan::Upload);
        // Changed in both, or no record: ask.
        assert_eq!(decide(Some("b"), Some("c"), Some("a")), Plan::Conflict);
        assert_eq!(decide(Some("b"), Some("c"), None), Plan::Conflict);
        assert_eq!(decide(Some("a"), Some("a"), None), Plan::Same);
    }

    #[test]
    fn matches_patterns_and_paths() {
        assert!(glob("*.sav", "slot1.SAV"));
        assert!(glob("save?.dat", "save3.dat"));
        assert!(!glob("*.sav", "slot1.bak"));
        let cfg = CloudConfig {
            quota: 1000,
            max_files: 10,
            save_files: vec![model::SaveRule { root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] }],
            root_overrides: vec![],
        };
        let t = Target { app_id: 10, steam_id: 76561197960265729, install_dir: PathBuf::from("C:/Games/X"), steam_root: Some(PathBuf::from("C:/Steam")), config: Some(cfg), cell_id: 0, prefix_user: None };
        assert_eq!(t.local_path("%GameInstall%saves/a.sav").unwrap(), PathBuf::from("C:/Games/X").join("saves").join("a.sav"));
        assert_eq!(t.local_path("profile.dat").unwrap(), PathBuf::from("C:/Steam/userdata/1/10/remote/profile.dat"));
        assert_eq!(t.expand("{Steam3AccountID}/x"), "1/x");
    }

    #[test]
    fn enforces_save_rules_and_rejects_traversal() {
        let base_target = |config| Target {
            app_id: 10,
            steam_id: 76561197960265729, // account = 1
            install_dir: PathBuf::from("/tmp/sir-cloud-game"),
            steam_root: Some(PathBuf::from("/tmp/sir-cloud-steam")),
            config,
            cell_id: 0,
            prefix_user: None,
        };

        // No config or empty save_files: reject all %Root% prefixes, allow plain remote_dir files.
        let t_none = base_target(None);
        assert!(t_none.local_path("%GameInstall%version.dll").is_none());
        assert!(t_none.local_path("profile.dat").is_some());
        assert!(t_none.local_path("../escape.dat").is_none());
        assert!(t_none.local_path("").is_none());

        let t_empty = base_target(Some(CloudConfig { quota: 1000, max_files: 10, save_files: vec![], root_overrides: vec![] }));
        assert!(t_empty.local_path("%GameInstall%saves/a.sav").is_none());

        // Configured rules: enforce canonical root, rule_dir prefix, recursive flag, and glob pattern.
        let cfg = CloudConfig {
            quota: 1000,
            max_files: 10,
            save_files: vec![
                model::SaveRule { root: "GameInstall".into(), path: "Saves/{Steam3AccountID}".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] },
                model::SaveRule { root: "GameInstall".into(), path: "Profiles".into(), pattern: "*.cfg".into(), recursive: true, platforms: vec![] },
            ],
            root_overrides: vec![],
        };
        let t_ruled = base_target(Some(cfg));
        assert_eq!(
            t_ruled.local_path("%GameInstall%Saves/1/slot1.sav").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Saves/1/slot1.sav")
        );
        assert_eq!(
            t_ruled.local_path("%GameInstall%Saves/{Steam3AccountID}/slot1.sav").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Saves/1/slot1.sav")
        );
        assert_eq!(
            t_ruled.local_path("%GameInstall%Profiles/deep/sub/user.cfg").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Profiles/deep/sub/user.cfg")
        );
        assert!(t_ruled.local_path("%GameInstall%version.dll").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/evil.dll").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/sub/slot1.sav").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/2/slot1.sav").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/../slot1.sav").is_none());
        assert!(t_ruled.local_path("%LinuxHome%.bashrc").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gates_windows_and_mac_roots_unless_proton_prefix_is_set() {
        let mut t = Target {
            app_id: 10,
            steam_id: 76561197960265729,
            install_dir: PathBuf::from("/tmp/sir-cloud-game"),
            steam_root: Some(PathBuf::from("/tmp/sir-cloud-steam")),
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        assert!(t.root_dir("WinAppDataRoaming").is_none());
        assert!(t.root_dir("WinMyDocuments").is_none());
        assert!(t.root_dir("MacAppSupport").is_none());
        assert!(t.root_dir("LinuxXdgConfigHome").is_some());

        t.prefix_user = Some(PathBuf::from("/tmp/pfx/drive_c/users/steamuser"));
        assert_eq!(
            t.root_dir("WinAppDataRoaming").unwrap(),
            PathBuf::from("/tmp/pfx/drive_c/users/steamuser/AppData/Roaming")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_intermediate_symlinks_under_save_root() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let game = root.join("game");
        let outside = root.join("outside");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, game.join("saves")).unwrap();

        let t = Target {
            app_id: 10,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(root.join("steam")),
            config: Some(CloudConfig {
                quota: 1000,
                max_files: 10,
                save_files: vec![model::SaveRule { root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        assert!(t.local_path("%GameInstall%saves/slot1.sav").is_none());
        assert!(prepare_parent_under_root(&t.install_dir, &["saves".into(), "slot1.sav".into()]).is_err());
        let sym_file = outside.join("real.txt");
        std::fs::write(&sym_file, b"secret").unwrap();
        std::os::unix::fs::symlink(&sym_file, t.install_dir.join("link.sav")).unwrap();
        assert!(review::create_atomic_backup(&root.join("backups"), t.steam_id, t.app_id, 1,
            [("link.sav", t.install_dir.join("link.sav").as_path())]).is_err());
    }

    #[test]
    fn cloud_batch_missing_reviewed_target_aborts_before_copying_any_slot() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("backups");
        let index = root.path().join("index");
        let slot = root.path().join("slot");
        std::fs::write(&index, b"index").unwrap();
        std::fs::write(&slot, b"slot").unwrap();
        let index_sha = hash_local(&index).unwrap().0;
        let slot_sha = hash_local(&slot).unwrap().0;
        let targets = [
            ("index", index.as_path(), index_sha.as_str()),
            ("slot", slot.as_path(), slot_sha.as_str()),
        ];
        std::fs::rename(&slot, root.path().join("offline")).unwrap();
        assert!(backup_files_before_overwrite(&base, 1, targets).is_err());
        assert!(backup_files_before_overwrite(&base, 1, [targets[1]]).is_err());
        assert!(!base.exists());
        assert_eq!(std::fs::read(&index).unwrap(), b"index");
    }

    #[test]
    fn cloud_batch_equal_length_change_stops_copy_and_preserves_previous_backup() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("backups");
        let index = root.path().join("index");
        let slot = root.path().join("slot");
        let last = root.path().join("last");
        std::fs::write(&index, b"index").unwrap();
        std::fs::write(&slot, b"first").unwrap();
        std::fs::write(&last, b"last").unwrap();
        let index_sha = hash_local(&index).unwrap().0;
        let slot_sha = hash_local(&slot).unwrap().0;
        let last_sha = hash_local(&last).unwrap().0;
        let targets = [
            ("index", index.as_path(), index_sha.as_str()),
            ("saves//slot", slot.as_path(), slot_sha.as_str()),
            ("last", last.as_path(), last_sha.as_str()),
        ];
        let backup = || backup_files_before_overwrite(&base, 1, targets);
        let original = backup().unwrap().unwrap();
        std::fs::write(&slot, b"other").unwrap();
        assert!(backup().is_err());
        let partial = base.join(format!("rollback-{}-1", format_rollback_timestamp(1)));
        assert_eq!(std::fs::read(partial.join("index")).unwrap(), b"index");
        assert_eq!(std::fs::read(partial.join("saves/slot")).unwrap(), b"other");
        assert!(!partial.join("last").exists());
        assert_eq!(std::fs::read(&slot).unwrap(), b"other");
        std::fs::write(&slot, b"first").unwrap();
        let retry = backup().unwrap().unwrap();
        assert_ne!(original, retry);
        assert_eq!(std::fs::read(original.join("saves/slot")).unwrap(), b"first");
        assert_eq!(std::fs::read(retry.join("saves/slot")).unwrap(), b"first");
        assert_eq!(std::fs::read(retry.join("last")).unwrap(), b"last");
    }

    #[test]
    fn pre_overwrite_rollback_backup_copies_conflicting_files_into_unique_timestamped_dir() {
        let root = tempfile::tempdir().unwrap();
        let save_root = root.path().join("saves");
        let backup_base = root.path().join("local-data").join("cloud-backups").join("440");
        std::fs::create_dir_all(save_root.join("slots")).unwrap();

        let slot1 = save_root.join("slots/slot1.sav");
        let profile = save_root.join("profile.dat");
        let missing = save_root.join("not-on-disk.sav");
        std::fs::write(&slot1, b"local-progress-v1").unwrap();
        std::fs::write(&profile, b"local-profile-v1").unwrap();

        let slot_sha = hash_local(&slot1).unwrap().0;
        let profile_sha = hash_local(&profile).unwrap().0;
        // An empty plan is valid, a missing confirmed target is not.
        assert_eq!(backup_files_before_overwrite(&backup_base, 1_767_225_600, []).unwrap(), None);
        assert!(backup_files_before_overwrite(
            &backup_base, 1_767_225_600, [("missing.sav", missing.as_path(), slot_sha.as_str())],
        ).is_err());
        assert!(!backup_base.exists());

        // Conflicting local files are copied into a timestamped rollback dir before overwrite.
        let first = backup_files_before_overwrite(
            &backup_base,
            1_767_225_600,
            [
                ("slots/slot1.sav", slot1.as_path(), slot_sha.as_str()),
                ("profile.dat", profile.as_path(), profile_sha.as_str()),
            ],
        )
        .unwrap()
        .expect("should create timestamped rollback dir");
        assert_eq!(first, backup_base.join("rollback-20260101-000000"));
        assert_eq!(std::fs::read(first.join("slots/slot1.sav")).unwrap(), b"local-progress-v1");
        assert_eq!(std::fs::read(first.join("profile.dat")).unwrap(), b"local-profile-v1");
        assert!(!first.join("missing.sav").exists());

        // A second rollback in the same second allocates a unique suffix and preserves the first.
        std::fs::write(&slot1, b"local-progress-v2").unwrap();
        let updated_sha = hash_local(&slot1).unwrap().0;
        let second = backup_files_before_overwrite(
            &backup_base,
            1_767_225_600,
            [("slots/slot1.sav", slot1.as_path(), updated_sha.as_str())],
        )
        .unwrap()
        .expect("should create second unique rollback dir");
        assert_eq!(second, backup_base.join("rollback-20260101-000000-1"));
        assert_eq!(std::fs::read(first.join("slots/slot1.sav")).unwrap(), b"local-progress-v1");
        assert_eq!(std::fs::read(second.join("slots/slot1.sav")).unwrap(), b"local-progress-v2");

        // backups_dir lives under Aurora's local data directory, scoped per app.
        assert_eq!(backups_dir(440), crate::store::local_data_dir().join("cloud-backups").join("440"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(first.join("profile.dat")).unwrap().permissions().mode() & 0o777, 0o600);
            let sym = save_root.join("symlink.sav");
            std::os::unix::fs::symlink(&profile, &sym).unwrap();
            assert!(backup_files_before_overwrite(
                &backup_base, 1_767_225_601, [("symlink.sav", sym.as_path(), profile_sha.as_str())],
            ).is_err());
        }
    }

    #[test]
    fn root_overrides_and_extended_roots_resolve_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let pfx_user = root.path().join("pfx/drive_c/users/steamuser");
        std::fs::create_dir_all(game.join("remapped/slots")).unwrap();
        std::fs::write(game.join("remapped/slots/save1.sav"), b"v1").unwrap();

        let target_os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let cfg = CloudConfig {
            quota: 4096,
            max_files: 16,
            save_files: vec![model::SaveRule {
                root: "WinMyDocuments".into(),
                path: "My Games/Demo".into(),
                pattern: "*.sav".into(),
                recursive: false,
                platforms: vec!["windows".into()],
            }],
            root_overrides: vec![model::RootOverride {
                root: "WinMyDocuments".into(),
                os: target_os.into(),
                os_compare: "=".into(),
                use_instead: "GameInstall".into(),
                add_path: "remapped".into(),
                path_transforms: vec![model::PathTransform {
                    find: "My Games/Demo".into(),
                    replace: "slots".into(),
                }],
            }],
        };
        let t = Target {
            app_id: 70300,
            steam_id: 76561197960265729,
            install_dir: game.clone(),
            steam_root: Some(steam.clone()),
            config: Some(cfg),
            cell_id: 0,
            prefix_user: None,
        };
        let scanned = t.scan_local().unwrap();
        assert_eq!(
            scanned.get("%WinMyDocuments%My Games/Demo/save1.sav"),
            Some(&game.join("remapped/slots/save1.sav"))
        );
        assert_eq!(
            t.local_path("%WinMyDocuments%My Games/Demo/save1.sav"),
            Some(game.join("remapped/slots/save1.sav"))
        );
        assert_eq!(
            t.root_dir("SteamUserBaseStorage"),
            Some(steam.join("userdata").join("1"))
        );

        let mut proton = t;
        proton.prefix_user = Some(pfx_user);
        assert_eq!(
            proton.root_dir("WinProgramData"),
            Some(root.path().join("pfx/drive_c/ProgramData"))
        );
        assert_eq!(
            proton.root_dir("WinPublicDocuments"),
            Some(root.path().join("pfx/drive_c/users/Public/Documents"))
        );
    }

    #[test]
    fn mock_cloud_dir_rejects_traversal_and_outside_tmp() {
        assert!(validate_mock_cloud_dir(Path::new("")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("relative/path")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/tmp/../etc")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/tmp")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/var/home/armada")).is_none());
    }

    #[tokio::test]
    async fn mixed_conflict_and_local_only_auto_cloud_use_cloud_with_backup_succeeds() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_103;
        let slot_a_path = game.join("saves/slot_a.sav");
        let local_b_path = game.join("saves/local_b.sav");
        let local_a = b"local-version-of-slot-a";
        let local_b = b"local-only-auto-cloud-b";
        let cloud_a = b"cloud-version-of-slot-a";
        std::fs::write(&slot_a_path, local_a).unwrap();
        std::fs::write(&local_b_path, local_b).unwrap();

        let local_a_sha = hex(&sha1(local_a));
        let cloud_a_sha = hex(&sha1(cloud_a));
        let cloud_a_raw = "%GameInstall%saves/slot_a.sav".to_string();
        let local_b_raw = "%GameInstall%saves/local_b.sav".to_string();

        let blobs_dir = mock_app_dir(&mock_root, app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_a_sha), cloud_a).unwrap();
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: cloud_a_raw.clone(),
                sha: cloud_a_sha.clone(),
                time: 1_767_225_600,
                size: cloud_a.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let backup_base = fresh_cloud_fixture_backups(&t);

        // 1) Initial Check observes BOTH File A (remote conflict) and File B (local-only Auto-Cloud).
        let claim = Ok(crate::offline::Claim::Absent);
        let mut check_review = Review::new(&t, None, None);
        let mut check_report = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t,
            Mode::Check,
            &[],
            &[],
            &|| true,
            &mut check_review,
            &claim,
            false,
        )
        .await;
        let published = check_review
            .publish(&mut check_report)
            .expect("mixed check review should publish");
        assert!(check_report.errors.is_empty(), "check errors: {:?}", check_report.errors);
        assert!(!check_report.review_changed);
        assert!(check_report.review.is_some());
        assert_eq!(check_report.conflicts.len(), 2);
        assert_eq!(check_report.files.len(), 1);
        assert_eq!(check_report.files[0].name, cloud_a_raw);

        // 2) Confirming "Use cloud & back up local first" with partitioned PerFile
        //    (keep_local = [File B], keep_cloud = [File A]) completes atomic backup +
        //    download of File A while keeping File B intact locally with zero errors.
        let mut sync_review = Review::new(&t, Some(published), check_report.review.as_ref());
        let keep_local = vec![local_b_raw.clone()];
        let keep_cloud = vec![cloud_a_raw.clone()];
        let sync_report = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t,
            Mode::Sync,
            &keep_local,
            &keep_cloud,
            &|| true,
            &mut sync_review,
            &claim,
            false,
        )
        .await;

        assert!(sync_report.errors.is_empty(), "sync errors: {:?}", sync_report.errors);
        assert!(!sync_report.review_changed);
        assert!(sync_report.conflicts.is_empty());
        assert_eq!(sync_report.downloaded, 1);
        assert_eq!(sync_report.uploaded, 0);
        assert_eq!(std::fs::read(&slot_a_path).unwrap(), cloud_a);
        assert_eq!(std::fs::read(&local_b_path).unwrap(), local_b);

        // Remote mock cloud still holds only File A (File B was not uploaded).
        let remote_after = mock_load_remote(&mock_root, app_id).unwrap();
        assert_eq!(remote_after.len(), 1);
        assert_eq!(remote_after[0].raw, cloud_a_raw);

        // Atomic rollback backup exists and verifies with original local File A SHA-1.
        let backup_dirs: Vec<PathBuf> = std::fs::read_dir(&backup_base)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(backup_dirs.len(), 1);
        let receipt = review::BackupReceipt::load(&backup_dirs[0]).expect("load backup receipt");
        receipt.verify().expect("verify atomic backup");
        assert_eq!(receipt.entries.len(), 1);
        assert_eq!(receipt.entries[0].sha1, local_a_sha);

    }

    // This uses the real MockLocal -> sync_reviewed_inner listing/check
    // path. It must run in the separately isolated S4 QA libtest mount,
    // never a real account or profile. This is not a live Cloud reconnect.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[tokio::test]
    #[ignore = "requires S4-3 private tmpfs libtest runner"]
    async fn s4_3_mock_cloud_list_failure_and_recovery_preserve_fixture_save() {
        assert_eq!(std::env::var("AURORA_S4_QA_ISOLATED").as_deref(), Ok("1"));
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        assert!(mounts.lines().any(|line| {
            line.split_once(" - ").is_some_and(|(before, after)|
                before.split_whitespace().nth(4) == Some("/s4qa")
                && after.split_whitespace().next() == Some("tmpfs"))
        }), "missing private fixture tmpfs");
        let config = crate::store::config_dir_for_read();
        assert!(config.starts_with("/s4qa/config"), "real profile path refused");

        let tmp = tempfile::Builder::new().prefix("agy-s4-cloud-").tempdir_in("/tmp").unwrap();
        let root = tmp.path().join("mock");
        let game = tmp.path().join("game");
        let steam = tmp.path().join("steam");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir(&steam).unwrap();
        let app_id = 990_905;
        let save = game.join("saves/slot.sav");
        let bytes = b"only the disposable S4-3 save";
        std::fs::write(&save, bytes).unwrap();
        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 8,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        let mut session = MockCloudSession::new(&root).unwrap();
        let entry = MockRemoteEntry { raw: "%GameInstall%saves/slot.sav".into(),
            sha: hex(&sha1(bytes)), time: 1_767_225_600, size: bytes.len() as u64 };
        mock_save_remote(session.root(), app_id, &[entry]).unwrap();
        let index = mock_app_dir(session.root(), app_id).join("index.json");
        let before = std::fs::read(&index).unwrap();
        // Malformed listing is a failed mock read, not an empty cloud or
        // permission to upload. All paths are under this newly owned root.
        std::fs::write(&index, b"{interrupted").unwrap();
        let blocked = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(!blocked.errors.is_empty());
        assert_eq!((blocked.uploaded, blocked.downloaded), (0, 0));
        assert_eq!(std::fs::read(&save).unwrap(), bytes);

        std::fs::write(&index, &before).unwrap();
        let recovered = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(recovered.errors.is_empty());
        assert_eq!(recovered.up_to_date, 1);
        assert_eq!((recovered.uploaded, recovered.downloaded), (0, 0));
        assert_eq!(std::fs::read(&save).unwrap(), bytes);
        assert_eq!(std::fs::read(&index).unwrap(), before);
        assert!(!snapshot_path(&t).exists(), "read-only Check must not publish a snapshot");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_cloud_session_mixed_conflict_keep_cloud_preserves_local_only() {
        let mock_tmp = tempfile::Builder::new()
            .prefix("aurora-mock-cloud-p1-3-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();

        let app_id: AppId = 990_104;
        let slot_a_path = game.join("saves/slot_a.sav");
        let local_b_path = game.join("saves/local_b.sav");
        let local_a = b"session-local-slot-a";
        let local_b = b"session-local-only-b";
        let cloud_a = b"session-cloud-slot-a";
        std::fs::write(&slot_a_path, local_a).unwrap();
        std::fs::write(&local_b_path, local_b).unwrap();

        let cloud_a_sha = hex(&sha1(cloud_a));
        let cloud_a_raw = "%GameInstall%saves/slot_a.sav".to_string();
        let local_b_raw = "%GameInstall%saves/local_b.sav".to_string();

        let mut session = MockCloudSession::new(mock_tmp.path()).expect("valid /tmp mock dir");
        let blobs_dir = mock_app_dir(session.root(), app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_a_sha), cloud_a).unwrap();
        mock_save_remote(
            session.root(),
            app_id,
            &[MockRemoteEntry {
                raw: cloud_a_raw.clone(),
                sha: cloud_a_sha,
                time: 1_767_225_600,
                size: cloud_a.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let _ = fresh_cloud_fixture_backups(&t);

        let check = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(check.errors.is_empty());
        assert!(!check.review_changed);
        assert_eq!(check.conflicts.len(), 2);
        assert!(check.review.is_some());

        let sync = session
            .sync(
                &t,
                Mode::Sync,
                &[],
                &[cloud_a_raw.clone(), local_b_raw],
                check.review.as_ref(),
            )
            .await;
        assert!(sync.errors.is_empty(), "sync errors: {:?}", sync.errors);
        assert!(!sync.review_changed);
        assert!(sync.conflicts.is_empty());
        assert_eq!(sync.downloaded, 1);
        assert_eq!(sync.uploaded, 0);
        assert_eq!(std::fs::read(&slot_a_path).unwrap(), cloud_a);
        assert_eq!(std::fs::read(&local_b_path).unwrap(), local_b);

    }
}

#[cfg(test)]
mod m55o_restore_choice_tests {
    use super::*;

    #[test]
    fn m55o_cancelled_probe_and_cross_game_receipt_do_not_block_verified_subset() {
        let target = |app| Target { app_id: app, steam_id: 7, install_dir: PathBuf::from("fixture/shared"),
            steam_root: None, config: None, cell_id: 0, prefix_user: None };
        let row = CloudConflict { name: "fixture-slot".into(), local_time: 1, local_size: 20, cloud_time: 2, cloud_size: 30 };
        let remote = RemoteFile { raw: row.name.clone(), sha: "b".repeat(40), time: 2, size: 30, size_reported: true };
        let other = CloudConflict { name: "unselected-slot".into(), local_time: 1, local_size: 1, cloud_time: 2, cloud_size: 1 };
        let other_remote = RemoteFile { raw: other.name.clone(), sha: "d".repeat(40), time: 2, size: 1, size_reported: true };
        let observe = |r: &mut Review| {
            assert!(r.observe(&row, Path::new("fixture/shared/slot"), &"a".repeat(40), &remote, None, &[]));
            assert!(r.observe(&other, Path::new("fixture/unavailable/slot"), &"c".repeat(40), &other_remote, None, &[]));
        };
        let mut a = Review::new(&target(11), None, None);
        observe(&mut a);
        assert!(!restore_preflight_requires_refresh(&mut a, None, model::RestoreSpace::Unknown, false));
        let mut a_report = CloudReport { app_id: 11, conflicts: vec![row.clone(), other.clone()], ..Default::default() };
        let a = a.publish(&mut a_report).expect("old review");
        assert_eq!(a_report.restore_space(), Some(model::RestoreSpace::Unknown));
        assert_eq!(a.resolve_choice(Mode::Sync, &ConflictChoice::Cancel), review::ResolutionPlan::Cancelled);

        // An old A receipt is not a B answer even if names, paths, bytes
        // and timestamps are identical. It cannot authorize or price B.
        let mut wrong = Review::new(&target(22), Some(a), a_report.review.as_ref());
        observe(&mut wrong);
        assert_eq!(wrong.resolve_choice(Mode::Sync, &ConflictChoice::KeepCloud), review::ResolutionPlan::Refresh);
        let mut b = Review::new(&target(22), None, None);
        observe(&mut b);
        // Full preview unavailable; an actual selected subset can still
        // have sufficient measured capacity from its own current parents.
        assert!(!restore_preflight_requires_refresh(&mut b, None, model::RestoreSpace::Unknown, false));
        let mut b_report = CloudReport { app_id: 22, conflicts: vec![row.clone(), other.clone()], ..Default::default() };
        let b = b.publish(&mut b_report).expect("fresh B review");
        assert!(!std::sync::Arc::ptr_eq(a_report.review.as_ref().unwrap(), b_report.review.as_ref().unwrap()));
        let mut accepted = Review::new(&target(22), Some(b), b_report.review.as_ref());
        observe(&mut accepted);
        let choice = ConflictChoice::PerFile { keep_local: vec![other.name.clone()], keep_cloud: vec![row.name.clone()] };
        assert_eq!(accepted.resolve_choice(Mode::Sync, &choice),
            review::ResolutionPlan::Apply { keep_local: vec![other.name.clone()], keep_cloud: vec![row.name.clone()] });
        assert!(!restore_preflight_requires_refresh(&mut accepted, None,
            model::RestoreSpace::Measured { required: 50, available: 50 }, true));
        // The same current selection, one byte short, must still be held.
        assert!(restore_preflight_requires_refresh(&mut accepted, None,
            model::RestoreSpace::Measured { required: 50, available: 49 }, true));
        // A restore-space warning does not prohibit choosing the local side.
        assert_eq!(accepted.resolve_choice(Mode::Sync, &ConflictChoice::KeepLocal),
            review::ResolutionPlan::Apply { keep_local: vec![row.name, other.name], keep_cloud: vec![] });
        assert!(!restore_preflight_requires_refresh(&mut accepted, None,
            model::RestoreSpace::Measured { required: 50, available: 49 }, false));
    }
}
