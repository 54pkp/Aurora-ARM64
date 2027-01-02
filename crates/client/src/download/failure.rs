//! Preserve the reason for putting a download on hold across the worker
//! boundary. Neither localized messages nor arbitrary server errors are
//! evidence of a storage problem.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use local::odin_storage::StorageError;
use std::{error::Error, io};

/// User-facing notice when the configured HTTP proxy rejects credentials (HTTP 407).
pub(crate) const PROXY_AUTH_NOTICE: &str =
    "Proxy authentication required (HTTP 407). Check your proxy settings and retry.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// Local storage / filesystem error (full, read-only, unmounted, changed, permission denied).
    Storage,
    /// No eligible Steam content servers returned for the current download region/cell.
    NoEligibleServers,
    /// Steam denied a manifest request code (MRC == 0 or EResult error).
    ManifestRequestCodeDenied,
    /// Proxy rejected credentials (HTTP 407); preserve verified staging without auto-reconnecting.
    ProxyAuth,
    /// Terminal CDN HTTP 401/403 authorization rejection across all tried servers.
    CdnAuth,
    /// Transient network / CDN server error (retryable without discarding verified files on disk).
    Network,
    /// I/O was interrupted; keep verified staging, without assuming network authority.
    InterruptedTransfer,
    /// User-initiated cancellation.
    Cancelled,
    /// Invalid depot data; never grants automatic reconnect or a storage action.
    Integrity,
    /// Other non-storage failure (account exclusion, untyped worker errors, etc.).
    Other,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) kind: FailureKind,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) storage: Option<StorageError>,
}

impl From<Failure> for crate::DownloadFinishError {
    fn from(error: Failure) -> Self {
        match error.kind {
            FailureKind::Cancelled => Self::Cancelled,
            _ => Self::Failed(error.message),
        }
    }
}

impl Failure {
    /// Merge the actor's exact-worker cancellation receipt with the terminal result.
    /// A fully successful publish is never rewritten by a racing UI command.
    pub(crate) fn finish_worker<T>(result: Result<T, Self>, accepted: bool) -> Result<T, crate::DownloadFinishError> {
        result.map_err(|failure| if accepted { crate::DownloadFinishError::Cancelled } else { failure.into() })
    }

    #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    pub(crate) fn storage_message(message: String) -> Self {
        Self {
            message,
            kind: FailureKind::Storage,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: None,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn is_storage(&self) -> bool {
        self.kind == FailureKind::Storage
    }

    /// Only a transport failure can use a verified reconnection. An empty pool
    /// can require a different region/proxy, and auth denials need user attention.
    pub(crate) fn is_transient_network(&self) -> bool {
        self.kind == FailureKind::Network
    }

    /// Whether this failure should be retained in resumable `held` state with
    /// `.sirpart` preserved on disk for manual Retry instead of being discarded
    /// into unrecoverable `failed`.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn is_resumable_hold(&self) -> bool {
        matches!(
            self.kind,
            FailureKind::InterruptedTransfer
                | FailureKind::ProxyAuth
                | FailureKind::CdnAuth
                | FailureKind::Network
                | FailureKind::NoEligibleServers
                | FailureKind::ManifestRequestCodeDenied
        )
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn preserves_verified_files(&self) -> bool {
        self.kind != FailureKind::Cancelled
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            kind: FailureKind::Other,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl From<StorageError> for Failure {
    fn from(reason: StorageError) -> Self {
        Self {
            message: reason.to_string(),
            kind: FailureKind::Storage,
            storage: Some(reason),
        }
    }
}

const CAPACITY_FAILURE_NOTICE: &str = "No space available on the selected drive";

fn find_cause<T>(
    mut error: &(dyn Error + 'static),
    mut find: impl FnMut(&(dyn Error + 'static)) -> Option<T>,
) -> Option<T> {
    // std::io::Error::source may skip over the custom error itself.
    // Bound traversal in case a third-party error supplies a cyclic source.
    for _ in 0..32 {
        if let Some(cause) = find(error) {
            return Some(cause);
        }
        error = error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .map(|cause| cause as &(dyn Error + 'static))
            .or_else(|| error.source())?;
    }
    None
}

fn has_io_cause(
    error: &(dyn Error + 'static),
    mut matches: impl FnMut(&io::Error) -> bool,
) -> bool {
    find_cause(error, |cause| cause.downcast_ref::<io::Error>()
        .filter(|io| matches(io))
        .map(|_| ())).is_some()
}

fn is_capacity_io_error(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
        return true;
    }
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(libc::EDQUOT | libc::ENOSPC)) {
        return true;
    }
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(112 | 39)) {
        return true;
    }
    false
}

fn has_explicit_interruption(error: &(dyn Error + 'static)) -> bool {
    has_io_cause(error, |io| io.kind() == io::ErrorKind::Interrupted)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn storage_reason(error: &io::Error) -> Option<StorageError> {
    if let Some(reason) = find_cause(error, |cause| cause.downcast_ref::<StorageError>().copied()) {
        return Some(reason);
    }
    if has_io_cause(error, is_capacity_io_error) {
        return Some(StorageError::Full);
    }
    if error.kind() == io::ErrorKind::PermissionDenied {
        return Some(StorageError::PermissionDenied);
    }
    match error.raw_os_error()? {
        libc::EROFS => Some(StorageError::ReadOnly),
        libc::EACCES | libc::EPERM => Some(StorageError::PermissionDenied),
        libc::EXDEV => Some(StorageError::LibraryChanged),
        libc::EIO | libc::ENODEV | libc::ESTALE | libc::ENXIO => Some(StorageError::Unavailable),
        _ => None,
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn is_storage_io_error(error: &io::Error) -> bool {
    if has_io_cause(error, is_capacity_io_error) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(
                libc::EROFS
                    | libc::EACCES
                    | libc::EPERM
                    | libc::EXDEV
                    | libc::EIO
                    | libc::ENODEV
                    | libc::ESTALE
                    | libc::ENXIO
            )
        ) || error.kind() == io::ErrorKind::PermissionDenied
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(19 | 17 | 5))
            || error.kind() == io::ErrorKind::PermissionDenied
    }
    #[cfg(not(any(unix, windows)))]
    {
        error.kind() == io::ErrorKind::PermissionDenied
    }
}

fn io_failure_kind(storage: bool, kind: io::ErrorKind) -> FailureKind {
    if storage {
        FailureKind::Storage
    } else if matches!(
        kind,
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    ) {
        FailureKind::Network
    } else if matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::TimedOut) {
        // EINTR/timeouts around suspend are resumable, but can also originate
        // in local I/O. Hold for review; never infer network retry authority.
        FailureKind::InterruptedTransfer
    } else {
        // A bare EOF may be an invalid/truncated local file.
        FailureKind::Other
    }
}

fn io_transfer_failure_kind(storage: bool, error: &io::Error) -> FailureKind {
    if !storage && has_explicit_interruption(error) {
        return FailureKind::InterruptedTransfer;
    }
    io_failure_kind(storage, error.kind())
}

fn known_io_message(kind: FailureKind, error: &io::Error) -> Option<String> {
    match kind {
        FailureKind::Storage => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(reason) = find_cause(error, |cause| cause.downcast_ref::<StorageError>().copied()) {
                return Some(reason.to_string());
            }
            has_io_cause(error, is_capacity_io_error).then(|| CAPACITY_FAILURE_NOTICE.into())
        }
        FailureKind::Network => Some("Download failed due to a network or server error.".into()),
        FailureKind::InterruptedTransfer => Some(super::PAUSED_FAILURE_NOTICE.into()),
        _ => None,
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let storage = storage_reason(&error);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let is_storage = storage.is_some();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let is_storage = is_storage_io_error(&error);
        let kind = io_transfer_failure_kind(is_storage, &error);
        Self {
            // Keep typed storage and resumable notices free of wrapper context.
            message: known_io_message(kind, &error).unwrap_or_else(|| error.to_string()),
            kind,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage,
        }
    }
}

/// True when `reqwest` failed on the network/transport layer without an HTTP status
/// (connect, DNS, TLS, keep-alive reset/incomplete response, streamed body drop, or timeout).
/// `reqwest::Response::chunk()`/`bytes()` wrap mid-stream body drops (e.g. `hyper`
/// `IncompleteMessage` or socket resets) in `Kind::Decode`; exclude `serde_json::Error`,
/// builder, redirect, upgrade, and HTTP status errors.
pub(crate) fn is_http_transport(error: &reqwest::Error) -> bool {
    if error.status().is_some() {
        return false;
    }
    if error.is_timeout()
        || error.is_connect()
        || error.is_dns()
        || error.is_body()
        || error.is_request()
    {
        return true;
    }
    if error.is_decode() {
        let mut source = std::error::Error::source(error);
        let mut saw_source = false;
        while let Some(err) = source {
            saw_source = true;
            if err.is::<serde_json::Error>() {
                return false;
            }
            source = err.source();
        }
        return saw_source;
    }
    false
}

// A transport failure is not the same as a successfully delivered permanent HTTP rejection.
fn http_failure_kind(status: Option<u16>, transport: bool) -> FailureKind {
    match status {
        Some(407) => FailureKind::ProxyAuth,
        Some(401 | 403) => FailureKind::CdnAuth,
        Some(408 | 425 | 429) => FailureKind::Network,
        Some(code @ 500..=599) if !matches!(code, 501 | 505) => FailureKind::Network,
        None if transport => FailureKind::Network,
        _ => FailureKind::Other,
    }
}

fn http_download_failure_kind(
    status: Option<u16>,
    transport: bool,
    error: &(dyn Error + 'static),
) -> FailureKind {
    // A delivered HTTP status remains authoritative. With no response,
    // a typed EINTR outranks the HTTP client's generic transport symptom.
    if status.is_none() && transport && has_explicit_interruption(error) {
        return FailureKind::InterruptedTransfer;
    }
    http_failure_kind(status, transport)
}

impl From<depot::Error> for Failure {
    fn from(error: depot::Error) -> Self {
        // The installer reports these two local filesystem conflicts as Format.
        // Preserve its diagnostic without treating a blocking file as corrupt data.
        if matches!(&error, depot::Error::Format(detail)
            if detail.strip_prefix("not a directory: ").is_some_and(|path| !path.is_empty())
                || detail.strip_prefix("non-directory ancestor in \"")
                    .and_then(|path| path.strip_suffix('"'))
                    .is_some_and(|path| !path.is_empty()))
        {
            return Self::from(error.to_string());
        }
        let class = error.classify();
        if class == depot::ErrorClass::Integrity {
            // Both installers emit this fixed diagnostic for a local copy that
            // differs from an unchanged manifest. Keep the explicit recovery
            // step without granting a retry ticket or exposing arbitrary details.
            let message = match &error {
                depot::Error::Format(detail)
                    if detail == "Local file differs from the unchanged manifest. Verify game files before retrying." =>
                {
                    detail.as_str()
                }
                _ => "Download data could not be verified.",
            };
            return Self {
                message: message.to_owned(),
                kind: FailureKind::Integrity,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                storage: None,
            };
        }
        if class == depot::ErrorClass::ProxyAuthRequired {
            return Self {
                message: PROXY_AUTH_NOTICE.to_owned(),
                kind: FailureKind::ProxyAuth,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                storage: None,
            };
        }
        if class == depot::ErrorClass::AuthForbidden {
            return Self {
                message: depot::cdn::CDN_AUTH_TERMINAL_NOTICE.to_owned(),
                kind: FailureKind::CdnAuth,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                storage: None,
            };
        }
        let custom_message = match &error {
            depot::Error::NoEligibleServers {
                cell_id,
                total_returned,
                ..
            } => Some(format!(
                "No eligible Steam content servers available for download region (cell {cell_id}, {total_returned} returned). Check your download region or proxy settings and retry."
            )),
            depot::Error::ManifestRequestCodeDenied {
                depot,
                eresult,
                ..
            } => {
                if *eresult != 0 {
                    Some(format!(
                        "Steam denied manifest access for depot {depot} (EResult {eresult}). Check account ownership or retry later."
                    ))
                } else {
                    Some(format!(
                        "Steam denied manifest access for depot {depot}. Check account ownership or retry later."
                    ))
                }
            }
            _ => None,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (kind, storage_opt) = match (&error, class) {
            (depot::Error::Cancelled, _) => (FailureKind::Cancelled, None),
            (depot::Error::NoEligibleServers { .. }, _) => (FailureKind::NoEligibleServers, None),
            (depot::Error::ManifestRequestCodeDenied { .. }, _) => (FailureKind::ManifestRequestCodeDenied, None),
            (depot::Error::Http(_), depot::ErrorClass::ProxyOrGateway | depot::ErrorClass::RateLimited) => {
                (FailureKind::Network, None)
            }
            (depot::Error::Http(e), _) => {
                (http_download_failure_kind(e.status().map(|s| s.as_u16()), is_http_transport(e), e), None)
            }
            (depot::Error::NoServers, _) => (FailureKind::Network, None),
            (depot::Error::Io(io_err), _) => {
                let reason = storage_reason(io_err);
                (
                    io_transfer_failure_kind(reason.is_some(), io_err),
                    reason,
                )
            }
            (depot::Error::Format(_) | depot::Error::Decode(_) | depot::Error::Crypto(_), _) => {
                (FailureKind::Other, None)
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let kind = match (&error, class) {
            (depot::Error::Cancelled, _) => FailureKind::Cancelled,
            (depot::Error::NoEligibleServers { .. }, _) => FailureKind::NoEligibleServers,
            (depot::Error::ManifestRequestCodeDenied { .. }, _) => FailureKind::ManifestRequestCodeDenied,
            (depot::Error::Http(_), depot::ErrorClass::ProxyOrGateway | depot::ErrorClass::RateLimited) => {
                FailureKind::Network
            }
            (depot::Error::Http(e), _) => {
                http_download_failure_kind(e.status().map(|s| s.as_u16()), is_http_transport(e), e)
            }
            (depot::Error::NoServers, _) => FailureKind::Network,
            (depot::Error::Io(io_err), _) => {
                io_transfer_failure_kind(is_storage_io_error(io_err), io_err)
            }
            (depot::Error::Format(_) | depot::Error::Decode(_) | depot::Error::Crypto(_), _) => {
                FailureKind::Other
            }
        };
        Self {
            message: custom_message.unwrap_or_else(|| match &error {
                depot::Error::Io(io) => known_io_message(kind, io).unwrap_or_else(|| error.to_string()),
                depot::Error::Http(_) => match kind {
                    FailureKind::Network => "Download failed due to a network or server error.".into(),
                    FailureKind::InterruptedTransfer => super::PAUSED_FAILURE_NOTICE.into(),
                    // Never persist a URL or credential from a rejected request.
                    _ => "The download request was rejected or invalid.".into(),
                },
                _ => error.to_string(),
            }),
            kind,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: storage_opt,
        }
    }
}

#[cfg(test)]
#[test]
fn w127_worker_terminal_preserves_kind_even_for_identical_text() {
    use crate::DownloadFinishError;
    let cancelled = Failure::from(depot::Error::Cancelled);
    let same_text = cancelled.message.clone();
    assert_eq!(DownloadFinishError::from(cancelled), DownloadFinishError::Cancelled);
    assert_eq!(DownloadFinishError::from(Failure::from(same_text.clone())),
        DownloadFinishError::Failed(same_text));
}

#[cfg(test)]
#[test]
fn m29r_depot_directory_conflict_is_not_a_space_or_interruption_failure() {
    for path in ["/media/No Space/Interrupted/Game", r"D:\Games\No Space\Interrupted"] {
        let detail = format!("not a directory: {path}");
        let failure = Failure::from(depot::Error::Format(detail.clone()));
        assert_eq!(failure.kind, FailureKind::Other);
        assert!(!failure.is_storage());
        assert!(!failure.is_resumable_hold());
        let published = crate::DownloadFinishError::from(failure);
        assert!(matches!(published, crate::DownloadFinishError::Failed(message)
            if message == format!("bad data: {detail}")));
    }

    #[cfg(unix)]
    let no_space = libc::ENOSPC;
    #[cfg(windows)]
    let no_space = 112; // ERROR_DISK_FULL
    #[cfg(any(unix, windows))]
    {
        let failure = Failure::from(depot::Error::Io(io::Error::from_raw_os_error(no_space)));
        assert_eq!(failure.kind, FailureKind::Storage);
        assert!(!failure.is_resumable_hold());
    }
}

#[cfg(test)]
#[test]
fn m47e_depot_non_directory_ancestor_preserves_path_failure() {
    let detail = r#"non-directory ancestor in "No Space/Interrupted/Game""#;
    let failure = Failure::from(depot::Error::Format(detail.into()));
    assert_eq!(failure.kind, FailureKind::Other);
    assert!(!failure.is_storage());
    assert!(!failure.is_resumable_hold());
    assert!(!failure.is_transient_network());
    assert!(failure.preserves_verified_files());
    assert_eq!(
        Failure::finish_worker::<()>(Err(failure), false),
        Err(crate::DownloadFinishError::Failed(format!("bad data: {detail}")))
    );
}

#[cfg(test)]
#[test]
fn m47e_depot_collision_does_not_change_corruption_or_typed_io_class() {
    for detail in [
        "chunk checksum does not match its manifest",
        "not a directory: ",
        "non-directory ancestor in an unquoted diagnostic",
        r#"unsafe manifest path: "not a directory: bogus""#,
        "refusing symlink directory: path",
    ] {
        let failure = Failure::from(depot::Error::Format(detail.into()));
        assert_eq!(failure.kind, FailureKind::Integrity, "{detail}");
        assert_eq!(failure.message, "Download data could not be verified.");
        assert!(!failure.is_resumable_hold());
    }
    let misleading_text = "not a directory: No Space/Interrupted/Game";
    for (kind, expected) in [
        (io::ErrorKind::NotADirectory, FailureKind::Other),
        (io::ErrorKind::StorageFull, FailureKind::Storage),
        (io::ErrorKind::Interrupted, FailureKind::InterruptedTransfer),
    ] {
        let failure = Failure::from(depot::Error::Io(io::Error::new(kind, misleading_text)));
        assert_eq!(failure.kind, expected);
        assert!(!failure.is_transient_network());
        assert_eq!(failure.is_storage(), expected == FailureKind::Storage);
        assert_eq!(failure.is_resumable_hold(), expected == FailureKind::InterruptedTransfer);
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn keeps_identity_and_peak_failures_across_the_depot_boundary() {
        for reason in [
            StorageError::Insufficient {
                required: 4096,
                available: 4095,
            },
            StorageError::UnsafeDirectory,
            StorageError::LibraryChanged,
            StorageError::ConfirmationRequired,
        ] {
            let failure = Failure::from(depot::Error::Io(io::Error::other(reason)));
            assert_eq!(failure.storage, Some(reason));
            assert_eq!(Failure::from(reason).storage, Some(reason));
        }
    }

    #[test]
    fn preserves_disk_failures_during_writes_and_manifest_publish() {
        for (errno, reason) in [
            (libc::ENOSPC, StorageError::Full),
            (libc::EDQUOT, StorageError::Full),
            (libc::EROFS, StorageError::ReadOnly),
            (libc::EACCES, StorageError::PermissionDenied),
            (libc::ENODEV, StorageError::Unavailable),
            (libc::EIO, StorageError::Unavailable),
            (libc::EXDEV, StorageError::LibraryChanged),
        ] {
            let direct = Failure::from(io::Error::from_raw_os_error(errno));
            let depot = Failure::from(depot::Error::Io(io::Error::from_raw_os_error(errno)));
            assert_eq!(direct.storage, Some(reason));
            assert_eq!(depot.storage, Some(reason));
        }
    }

    #[test]
    fn never_holds_cancelled_or_unrelated_jobs_by_message() {
        let text = "Insufficient space: need 4096 bytes, 4095 available";
        assert!(Failure::from(text).storage.is_none());
        assert!(Failure::from(depot::Error::Format(text.into())).storage.is_none());
        assert!(Failure::from(io::Error::other(text)).storage.is_none());
        assert!(Failure::from(depot::Error::Cancelled).storage.is_none());
        assert!(Failure::from(depot::Error::NoServers).storage.is_none());
    }
}

#[cfg(test)]
mod classification_tests {
    use super::*;

    #[derive(Debug)]
    struct WrappedIo(io::Error);

    impl std::fmt::Display for WrappedIo {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("private-path-or-endpoint?token=synthetic-secret")
        }
    }

    impl Error for WrappedIo {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn m44b_nested_local_capacity_wins_without_leaking_wrapper_detail() {
        use io::ErrorKind::{ConnectionReset, Interrupted, QuotaExceeded, StorageFull};
        use crate::DownloadFinishError::{Cancelled, Failed};

        let wrapped = |cause| io::Error::new(
            ConnectionReset,
            io::Error::new(Interrupted, WrappedIo(cause)),
        );
        let check = |f: Failure| {
            assert!(f.is_storage() && f.preserves_verified_files());
            assert!(!f.is_transient_network() && !f.is_resumable_hold());
            assert_eq!(f.message, CAPACITY_FAILURE_NOTICE);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert_eq!(f.storage, Some(StorageError::Full));
            assert_eq!(
                Failure::finish_worker::<()>(Err(f), false),
                Err(Failed(CAPACITY_FAILURE_NOTICE.into()))
            );
        };
        for kind in [StorageFull, QuotaExceeded] {
            check(Failure::from(wrapped(kind.into())));
            check(Failure::from(depot::Error::Io(wrapped(kind.into()))));
        }
        #[cfg(unix)]
        let raw = [libc::ENOSPC, libc::EDQUOT];
        #[cfg(windows)]
        let raw = [112, 39]; // ERROR_DISK_FULL and ERROR_HANDLE_DISK_FULL
        #[cfg(any(unix, windows))]
        for code in raw {
            check(Failure::from(depot::Error::Io(wrapped(io::Error::from_raw_os_error(code)))));
        }
        let f = Failure::from(depot::Error::Io(wrapped(StorageFull.into())));
        assert_eq!(Failure::finish_worker::<()>(Err(f), true), Err(Cancelled));
        assert_eq!(Failure::finish_worker(Ok(42), true), Ok(42));
    }

    #[test]
    fn m44b_interruption_and_retry_exhaustion_keep_distinct_terminal_causes() {
        use io::ErrorKind::{ConnectionReset, Interrupted, TimedOut};
        use crate::DownloadFinishError::{Cancelled, Failed};

        let interruption = io::Error::new(ConnectionReset, WrappedIo(Interrupted.into()));
        assert_eq!(http_download_failure_kind(None, true, &interruption), FailureKind::InterruptedTransfer);
        assert_eq!(http_download_failure_kind(None, false, &interruption), FailureKind::Other);
        for (status, kind) in [
            (407, FailureKind::ProxyAuth),
            (403, FailureKind::CdnAuth),
            (404, FailureKind::Other),
            (503, FailureKind::Network),
        ] {
            assert_eq!(http_download_failure_kind(Some(status), true, &interruption), kind);
        }
        let timed_out: io::Error = TimedOut.into();
        assert_eq!(http_download_failure_kind(None, true, &timed_out), FailureKind::Network);
        let paused = Failure::from(depot::Error::Io(interruption));
        assert!(paused.is_resumable_hold() && paused.preserves_verified_files());
        assert!(!paused.is_transient_network());
        assert_eq!(paused.message, super::super::PAUSED_FAILURE_NOTICE);

        // The CDN passes the real final transport error through after retry
        // exhaustion. Misleading display text must not turn it into a typed
        // capacity, interrupt or cancel event.
        let last = || Failure::from(depot::Error::Io(io::Error::new(
            ConnectionReset,
            io::Error::other("cancelled; interrupted; disk full; token=private"),
        )));
        assert!(last().is_transient_network());
        assert_eq!(Failure::finish_worker::<()>(Err(last()), false),
            Err(Failed("Download failed due to a network or server error.".into())));
        assert_eq!(Failure::finish_worker::<()>(Err(last()), true), Err(Cancelled));
        assert_eq!(Failure::finish_worker::<()>(Err(depot::Error::Cancelled.into()), false), Err(Cancelled));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m44b_nested_odin_storage_identity_and_capacity_detail_are_retained() {
        let reason = StorageError::Insufficient { required: 4096, available: 4095 };
        let error = io::Error::new(
            io::ErrorKind::ConnectionReset,
            WrappedIo(io::Error::other(reason)),
        );
        let f = Failure::from(depot::Error::Io(error));
        assert_eq!(f.storage, Some(reason));
        assert_eq!(f.message, reason.to_string());
        assert!(!f.is_transient_network());
    }


    /// Two indistinguishable diagnostics must diverge only when their source
    /// really contains capacity evidence. Exercise both direct and depot
    /// adapters before the exact worker receipt can turn the result into Cancel.
    #[test]
    fn m52v_equal_display_nested_capacity_and_transfer_keep_recovery_authority_disjoint() {
        use crate::DownloadFinishError::{Cancelled, Failed};
        use io::ErrorKind::{BrokenPipe, ConnectionReset, Interrupted, NetworkDown, QuotaExceeded, StorageFull};

        #[derive(Debug)]
        struct SameDisplay(io::Error);
        impl std::fmt::Display for SameDisplay {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(CAPACITY_FAILURE_NOTICE)
            }
        }
        impl Error for SameDisplay {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(&self.0)
            }
        }

        let convert = |error, through_depot| {
            if through_depot {
                Failure::from(depot::Error::Io(error))
            } else {
                Failure::from(error)
            }
        };
        let make = |outer, middle, root| {
            io::Error::new(outer, SameDisplay(io::Error::new(middle, SameDisplay(root))))
        };
        // Same text at every visible wrapper: only typed capacity can retain
        // the actionable capacity cause. A real inner EINTR in the negative
        // control keeps the paused/review notice instead of a reconnect ticket.
        for outer in [NetworkDown, ConnectionReset, BrokenPipe] {
            for middle in [ConnectionReset, Interrupted] {
                for capacity_kind in [QuotaExceeded, StorageFull] {
                    for through_depot in [false, true] {
                        for accepted_cancel in [false, true] {
                            let full = make(outer, middle, io::Error::new(capacity_kind, CAPACITY_FAILURE_NOTICE));
                            let text = make(outer, middle, io::Error::other(CAPACITY_FAILURE_NOTICE));
                            assert_eq!(full.to_string(), text.to_string());
                            if through_depot {
                                assert_eq!(
                                    depot::Error::Io(make(outer, middle, io::Error::new(capacity_kind, CAPACITY_FAILURE_NOTICE))).to_string(),
                                    depot::Error::Io(make(outer, middle, io::Error::other(CAPACITY_FAILURE_NOTICE))).to_string()
                                );
                            }
                            let f = convert(full, through_depot);
                            assert_eq!(f.kind, FailureKind::Storage);
                            assert!(f.is_storage() && f.preserves_verified_files());
                            assert!(!f.is_resumable_hold() && !f.is_transient_network());
                            assert_eq!(f.message, CAPACITY_FAILURE_NOTICE);
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            assert_eq!(f.storage, Some(StorageError::Full));
                            assert_eq!(Failure::finish_worker::<()>(Err(f), accepted_cancel),
                                Err(if accepted_cancel { Cancelled } else { Failed(CAPACITY_FAILURE_NOTICE.into()) }));

                            let n = convert(text, through_depot);
                            let (expected, notice) = if middle == Interrupted {
                                (FailureKind::InterruptedTransfer, super::super::PAUSED_FAILURE_NOTICE)
                            } else {
                                (FailureKind::Network, "Download failed due to a network or server error.")
                            };
                            assert_eq!(n.kind, expected);
                            assert!(!n.is_storage() && n.preserves_verified_files() && n.is_resumable_hold());
                            assert_eq!(n.is_transient_network(), expected == FailureKind::Network);
                            assert_eq!(n.message, notice);
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            assert_eq!(n.storage, None);
                            assert_eq!(Failure::finish_worker::<()>(Err(n), accepted_cancel),
                                Err(if accepted_cancel { Cancelled } else { Failed(notice.into()) }));
                        }
                    }
                }
            }
        }
        let text_only = Failure::from(CAPACITY_FAILURE_NOTICE);
        assert_eq!(text_only.kind, FailureKind::Other);
        assert!(text_only.preserves_verified_files());
        assert!(!text_only.is_storage() && !text_only.is_resumable_hold() && !text_only.is_transient_network());
        assert_eq!(Failure::finish_worker::<()>(Err(text_only), false), Err(Failed(CAPACITY_FAILURE_NOTICE.into())));
        assert_eq!(Failure::finish_worker(Ok(42), true), Ok(42));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m52v_exact_odin_capacity_detail_survives_wrapped_link_loss_but_same_text_is_not_capacity() {
        use crate::DownloadFinishError::{Cancelled, Failed};
        let need = StorageError::Insufficient { required: 1_048_576, available: 524_288 };
        let detail = need.to_string();
        for accepted_cancel in [false, true] {
            let full = io::Error::new(io::ErrorKind::NetworkDown,
                WrappedIo(io::Error::new(io::ErrorKind::BrokenPipe, WrappedIo(io::Error::other(need)))));
            let text = io::Error::new(io::ErrorKind::NetworkDown,
                WrappedIo(io::Error::new(io::ErrorKind::BrokenPipe, WrappedIo(io::Error::other(detail.clone())))));
            assert_eq!(full.to_string(), text.to_string());
            let f = Failure::from(depot::Error::Io(full));
            assert_eq!(f.storage, Some(need));
            assert_eq!(f.kind, FailureKind::Storage);
            assert!(f.preserves_verified_files() && !f.is_transient_network() && !f.is_resumable_hold());
            assert_eq!(f.message, detail);
            assert_eq!(Failure::finish_worker::<()>(Err(f), accepted_cancel),
                Err(if accepted_cancel { Cancelled } else { Failed(detail.clone()) }));
            let n = Failure::from(depot::Error::Io(text));
            let network_notice = "Download failed due to a network or server error.";
            assert_eq!(n.storage, None);
            assert_eq!(n.kind, FailureKind::Network);
            assert!(n.is_transient_network() && n.is_resumable_hold() && n.preserves_verified_files());
            assert_eq!(n.message, network_notice);
            assert_eq!(Failure::finish_worker::<()>(Err(n), accepted_cancel),
                Err(if accepted_cancel { Cancelled } else { Failed(network_notice.into()) }));
        }
    }

    #[test]
    fn m43j_typed_link_down_and_capacity_are_not_generic_hard_failures() {
        use io::ErrorKind::{NetworkDown, QuotaExceeded, StorageFull};

        let f = Failure::from(io::Error::new(NetworkDown, "private-test-hop"));
        assert_eq!(f.kind, FailureKind::Network);
        assert!(f.is_transient_network());
        assert!(f.is_resumable_hold());
        assert!(f.preserves_verified_files());
        assert!(!f.message.contains("private-test-hop"));

        for kind in [StorageFull, QuotaExceeded] {
            let f = Failure::from(io::Error::new(kind, "synthetic capacity error"));
            assert_eq!(f.kind, FailureKind::Storage, "{kind:?}");
            assert!(f.is_storage() && f.preserves_verified_files());
            assert!(!f.is_transient_network() && !f.is_resumable_hold());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert_eq!(f.storage, Some(StorageError::Full));
        }
    }

    #[test]
    fn m43j_dual_cause_terminal_keeps_explicit_worker_cancel_and_storage_precedence() {
        use crate::DownloadFinishError::{Cancelled, Failed};
        use io::ErrorKind::{InvalidData, NetworkDown, StorageFull, TimedOut, UnexpectedEof};

        // An independently known storage cause must never mint a reconnect
        // ticket even when an intermediate layer reports a transport symptom.
        assert_eq!(io_failure_kind(true, NetworkDown), FailureKind::Storage);
        assert_eq!(io_failure_kind(true, TimedOut), FailureKind::Storage);
        for (kind, expected) in [
            (NetworkDown, FailureKind::Network),
            (StorageFull, FailureKind::Storage),
            (InvalidData, FailureKind::Other),
            (UnexpectedEof, FailureKind::Other),
        ] {
            let make = || Failure::from(depot::Error::Io(io::Error::new(kind, "cancelled; connection reset; disk full")));
            let f = make();
            assert_eq!(f.kind, expected, "{kind:?}");
            let without_receipt = Failed(f.message.clone());
            assert_eq!(Failure::finish_worker::<()>(Err(f), false), Err(without_receipt));
            assert_eq!(Failure::finish_worker::<()>(Err(make()), true), Err(Cancelled));
        }
        assert_eq!(Failure::finish_worker(Ok(42), true), Ok(42));
    }

    #[test]
    fn w3_network_io_is_resumable_but_file_eof_is_not_and_holds_drop_endpoints() {
        assert_eq!(io_failure_kind(true, io::ErrorKind::ConnectionReset), FailureKind::Storage);
        assert_eq!(io_failure_kind(false, io::ErrorKind::UnexpectedEof), FailureKind::Other);
        assert_eq!(io_failure_kind(true, io::ErrorKind::TimedOut), FailureKind::Storage);
        let interrupt = Failure::from(depot::Error::Io(io::Error::new(io::ErrorKind::Interrupted, "private-path")));
        assert!(interrupt.is_resumable_hold() && interrupt.preserves_verified_files());
        assert!(!interrupt.is_transient_network() && !interrupt.message.contains("private-path"));
        for k in [io::ErrorKind::ConnectionRefused, io::ErrorKind::ConnectionReset,
            io::ErrorKind::NetworkUnreachable, io::ErrorKind::TimedOut, io::ErrorKind::NotConnected] {
            for f in [Failure::from(io::Error::new(k, "private-endpoint")),
                Failure::from(depot::Error::Io(io::Error::new(k, "private-endpoint")))] {
                assert!(f.is_resumable_hold());
                assert!(!f.message.contains("private-endpoint"));
            }
        }
    }

    #[test]
    fn wave33_only_typed_transport_failures_are_automatic_reconnects() {
        assert!(Failure::from(depot::Error::NoServers).is_transient_network());
        assert!(Failure::from(io::Error::from(io::ErrorKind::ConnectionReset)).is_transient_network());
        let reasons = [
            Failure::from("Download failed due to a network or server error."),
            Failure::from(io::Error::from(io::ErrorKind::PermissionDenied)),
            Failure::from(io::Error::from(io::ErrorKind::Interrupted)),
            Failure::from(io::Error::from(io::ErrorKind::TimedOut)),
            Failure::from(depot::Error::NoEligibleServers {
                cell_id: 47, total_returned: 0, https_only_filtered: 0,
            }),
            Failure::from(depot::Error::ManifestRequestCodeDenied {
                depot: 42, gid: 1, eresult: 15,
            }),
        ];
        for failure in reasons { assert!(!failure.is_transient_network()); }
        assert_eq!(http_failure_kind(Some(408), false), FailureKind::Network);
        assert_eq!(http_failure_kind(None, true), FailureKind::Network);
    }

    #[test]
    fn permanent_denials_are_not_automatic_network_retries() {
        for status in [401, 403] {
            assert_eq!(http_failure_kind(Some(status), true), FailureKind::CdnAuth);
        }
        for status in [400, 404, 410, 422, 501, 505] {
            assert_eq!(http_failure_kind(Some(status), true), FailureKind::Other);
        }
        for status in [408, 425, 429, 503] {
            assert_eq!(http_failure_kind(Some(status), false), FailureKind::Network);
        }
        assert_eq!(http_failure_kind(None, false), FailureKind::Other);
        assert_eq!(http_failure_kind(None, true), FailureKind::Network);
        assert!(Failure::from(io::Error::from(io::ErrorKind::PermissionDenied)).is_storage());
    }

    #[test]
    fn classifies_storage_network_and_cancel_failures_deterministically() {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let storage_err = Failure::from(depot::Error::Io(io::Error::other(StorageError::Full)));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let storage_err = Failure::from(depot::Error::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "storage permission denied",
        )));
        assert!(storage_err.is_storage());
        assert!(!storage_err.is_transient_network());
        assert!(storage_err.preserves_verified_files());

        let net_err = Failure::from(depot::Error::NoServers);
        assert!(net_err.is_transient_network());
        assert!(!net_err.is_storage());
        assert!(net_err.preserves_verified_files());

        let cancelled = Failure::from(depot::Error::Cancelled);
        assert_eq!(cancelled.kind, FailureKind::Cancelled);
        assert!(!cancelled.preserves_verified_files());

        let format = Failure::from(depot::Error::Format("corrupt".into()));
        assert_eq!(format.kind, FailureKind::Integrity);
        assert_eq!(format.message, "Download data could not be verified.");
        assert!(!format.is_resumable_hold());
        assert!(!format.is_transient_network());
        assert!(!format.is_storage());
        assert!(format.preserves_verified_files());

        let msg_storage = Failure::storage_message("unmounted sd".into());
        assert!(msg_storage.is_storage());
        assert!(msg_storage.preserves_verified_files());

        let no_servers = Failure::from(depot::Error::NoEligibleServers {
            cell_id: 47,
            total_returned: 12,
            https_only_filtered: 0,
        });
        assert_eq!(no_servers.kind, FailureKind::NoEligibleServers);
        assert!(no_servers.is_resumable_hold());
        assert!(no_servers.message.contains("No eligible Steam content servers"));
        assert!(!no_servers.message.contains("Retrying on another server"));

        let mrc_denied = Failure::from(depot::Error::ManifestRequestCodeDenied {
            depot: 553421,
            gid: 999,
            eresult: 15,
        });
        assert_eq!(mrc_denied.kind, FailureKind::ManifestRequestCodeDenied);
        assert!(mrc_denied.is_resumable_hold());
        assert!(!mrc_denied.is_transient_network());
        assert!(mrc_denied.message.contains("denied manifest access"));
        assert!(mrc_denied.message.contains("EResult 15"));
        assert!(!mrc_denied.message.contains("Retrying on another server"));

    }

    #[tokio::test]
    async fn s4_3_l08_11_keepalive_http_reset_and_body_drop_classify_as_transient_network() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1) TCP server accepts connection, reads request, and drops socket before headers
        //    (simulates physical Wi-Fi drop / RST on an already-connected keep-alive CDN socket).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            drop(sock);
        });
        let err = client
            .get(format!("http://{addr}/depot/5/chunk/abc?secret=token123"))
            .send()
            .await
            .unwrap_err()
            .without_url();
        srv.await.unwrap();
        assert!(err.status().is_none() && err.is_request());
        assert!(is_http_transport(&err));
        let failure = Failure::from(depot::Error::Http(err));
        assert_eq!(failure.kind, FailureKind::Network);
        assert!(failure.is_transient_network());
        assert!(failure.is_resumable_hold());
        assert!(failure.preserves_verified_files());
        assert!(!failure.message.contains("token123"));
        assert!(!failure.message.contains(&addr.to_string()));

        // 2) Server sends HTTP 200 with Content-Length: 64 then drops mid-body while
        //    streaming via `chunk()` (the exact path `depot::Cdn` uses) or `bytes()`.
        for use_chunk in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\npartial")
                    .await;
                drop(sock);
            });
            let mut resp = client.get(format!("http://{addr}/chunk")).send().await.unwrap();
            let body_err = if use_chunk {
                loop {
                    match resp.chunk().await {
                        Ok(Some(_)) => continue,
                        Ok(None) => panic!("expected truncated chunk error"),
                        Err(e) => break e.without_url(),
                    }
                }
            } else {
                resp.bytes().await.unwrap_err().without_url()
            };
            srv.await.unwrap();
            assert!(is_http_transport(&body_err), "use_chunk={use_chunk}: {body_err:?}");
            let body_failure = Failure::from(depot::Error::Http(body_err));
            assert_eq!(body_failure.kind, FailureKind::Network);
            assert!(body_failure.is_transient_network());
            assert!(body_failure.is_resumable_hold());
        }

        // 3) Server answers permanent HTTP 403 / 404: never classified as transient network.
        for (status_line, expected_kind, resumable) in [
            ("403 Forbidden", FailureKind::CdnAuth, true),
            ("404 Not Found", FailureKind::Other, false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let line = status_line.to_string();
            let srv = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(format!("HTTP/1.1 {line}\r\nContent-Length: 0\r\n\r\n").as_bytes())
                    .await;
            });
            let status_err = client
                .get(format!("http://{addr}/chunk"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap_err()
                .without_url();
            srv.await.unwrap();
            assert!(!is_http_transport(&status_err));
            let f = Failure::from(depot::Error::Http(status_err));
            assert_eq!(f.kind, expected_kind);
            assert!(!f.is_transient_network());
            assert_eq!(f.is_resumable_hold(), resumable);
        }

        // 4) Builder error (invalid URL) is never a transient network failure.
        let builder_err = client.get("http://[::1").send().await.unwrap_err().without_url();
        assert!(builder_err.is_builder() && !is_http_transport(&builder_err));
        let builder_failure = Failure::from(depot::Error::Http(builder_err));
        assert_eq!(builder_failure.kind, FailureKind::Other);
        assert!(!builder_failure.is_transient_network());
        assert!(!builder_failure.is_resumable_hold());
    }

    #[tokio::test]
    async fn w94_l08_11_proxy_auth_gateway_and_broken_pipe_align_with_depot_error_class() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. BrokenPipe socket drop classifies as transient resumable network and strips endpoints.
        let bp = Failure::from(depot::Error::Io(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "secret-proxy-host:7890",
        )));
        assert_eq!(bp.kind, FailureKind::Network);
        assert!(bp.is_transient_network());
        assert!(bp.is_resumable_hold());
        assert!(bp.preserves_verified_files());
        assert!(!bp.message.contains("secret-proxy-host"));

        // 2. HTTP 407 Proxy Authentication Required -> ProxyAuth (resumable hold, NEVER auto-reconnect),
        //    HTTP 502 / 522 / 425 -> Network (transient auto-reconnect), HTTP 501 / 505 -> Other.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cases = [
            ("407 Proxy Authentication Required", depot::ErrorClass::ProxyAuthRequired, FailureKind::ProxyAuth, false, true),
            ("425 Too Early", depot::ErrorClass::RateLimited, FailureKind::Network, true, true),
            ("502 Bad Gateway", depot::ErrorClass::ProxyOrGateway, FailureKind::Network, true, true),
            ("522 Connection Timed Out", depot::ErrorClass::ProxyOrGateway, FailureKind::Network, true, true),
            ("501 Not Implemented", depot::ErrorClass::ClientHttp, FailureKind::Other, false, false),
            ("505 HTTP Version Not Supported", depot::ErrorClass::ClientHttp, FailureKind::Other, false, false),
        ];
        for (status_line, expected_class, expected_kind, transient, resumable) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let line = status_line.to_string();
            let srv = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(format!("HTTP/1.1 {line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
                    .await;
            });
            let err = client
                .get(format!("http://{addr}/depot/5/chunk/abc?auth=secret_cred"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap_err()
                .without_url();
            srv.await.unwrap();

            let depot_err = depot::Error::Http(err);
            assert_eq!(depot_err.classify(), expected_class, "status_line={status_line}");
            let failure = Failure::from(depot_err);
            assert_eq!(failure.kind, expected_kind, "status_line={status_line}");
            assert_eq!(failure.is_transient_network(), transient, "status_line={status_line}");
            assert_eq!(failure.is_resumable_hold(), resumable, "status_line={status_line}");
            assert!(failure.preserves_verified_files());
            assert!(!failure.message.contains("secret_cred"));
            assert!(!failure.message.contains(&addr.to_string()));
        }
    }
}

#[cfg(test)]
#[test]
fn m30zb_cancel_race_normalizes_worker_error_to_cancelled() {
    use crate::DownloadFinishError::{Cancelled, Failed};
    for kind in [FailureKind::Network, FailureKind::Storage, FailureKind::ProxyAuth,
        FailureKind::CdnAuth, FailureKind::Other, FailureKind::Cancelled] {
        for accepted in [false, true] {
            let mut failure = Failure::from("worker error");
            failure.kind = kind;
            let expected = if accepted || kind == FailureKind::Cancelled { Cancelled } else { Failed("worker error".into()) };
            assert_eq!(Failure::finish_worker::<()>(Err(failure), accepted), Err(expected));
        }
    }
    assert_eq!(Failure::finish_worker(Ok(42), true), Ok(42));
}

#[cfg(test)]
#[test]
fn m57c_unchanged_manifest_preserves_verify_notice_without_reconnect_authority() {
    use crate::DownloadFinishError::{Cancelled, Failed};
    let verify = "Local file differs from the unchanged manifest. Verify game files before retrying.";
    let generic = "Download data could not be verified.";
    for (detail, message) in [
        (verify.to_owned(), verify),
        (format!("{verify} private-path"), generic),
        ("chunk length or digest differs from manifest".to_owned(), generic),
    ] {
        for accepted_cancel in [false, true] {
            let failure = Failure::from(depot::Error::Format(detail.clone()));
            assert_eq!(failure.kind, FailureKind::Integrity);
            assert!(!failure.is_storage() && !failure.is_resumable_hold());
            assert!(!failure.is_transient_network() && failure.preserves_verified_files());
            assert_eq!(failure.message, message);
            assert_eq!(
                Failure::finish_worker::<()>(Err(failure), accepted_cancel),
                Err(if accepted_cancel { Cancelled } else { Failed(message.into()) }),
            );
        }
    }

    // A real disconnection holds for reconnect; local storage holds only
    // through the storage path. Text alone never grants either authority.
    let disconnected = Failure::from(depot::Error::Io(io::ErrorKind::ConnectionReset.into()));
    assert!(disconnected.is_transient_network() && disconnected.is_resumable_hold());
    assert!(disconnected.preserves_verified_files() && !disconnected.is_storage());
    assert_eq!(Failure::finish_worker::<()>(Err(disconnected), true), Err(Cancelled));
    let full = Failure::from(depot::Error::Io(io::ErrorKind::StorageFull.into()));
    assert!(full.is_storage() && full.preserves_verified_files());
    assert!(!full.is_transient_network() && !full.is_resumable_hold());
    assert_eq!(Failure::finish_worker::<()>(Err(full), true), Err(Cancelled));
    assert_eq!(Failure::from(verify).kind, FailureKind::Other);
}
