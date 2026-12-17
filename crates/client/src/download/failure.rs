//! Preserve the reason for putting a download on hold across the worker
//! boundary. Neither localized messages nor arbitrary server errors are
//! evidence of a storage problem.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use local::odin_storage::StorageError;
use std::io;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// Local storage / filesystem error (full, read-only, unmounted, changed, permission denied).
    Storage,
    /// CDN HTTP 401/403 authorization rejection.
    CdnAuth,
    /// Transient network / CDN server error (retryable without discarding verified files on disk).
    Network,
    /// User-initiated cancellation.
    Cancelled,
    /// Other non-storage failure (manifest format, decryption, account exclusion, etc.).
    Other,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Failure {
    pub(crate) message: String,
    #[allow(dead_code)]
    pub(crate) kind: FailureKind,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) storage: Option<StorageError>,
}

#[allow(dead_code)]
impl Failure {
    #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    pub(crate) fn storage_message(message: String) -> Self {
        Self {
            message,
            kind: FailureKind::Storage,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: None,
        }
    }

    pub(crate) fn is_storage(&self) -> bool {
        self.kind == FailureKind::Storage
    }

    pub(crate) fn is_transient_network(&self) -> bool {
        matches!(self.kind, FailureKind::CdnAuth | FailureKind::Network)
    }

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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn storage_reason(error: &io::Error) -> Option<StorageError> {
    if let Some(reason) = error.get_ref().and_then(|e| e.downcast_ref::<StorageError>()) {
        return Some(*reason);
    }
    match error.raw_os_error()? {
        libc::EDQUOT | libc::ENOSPC => Some(StorageError::Full),
        libc::EROFS => Some(StorageError::ReadOnly),
        libc::EACCES | libc::EPERM => Some(StorageError::PermissionDenied),
        libc::EXDEV => Some(StorageError::LibraryChanged),
        libc::EIO | libc::ENODEV | libc::ESTALE | libc::ENXIO => Some(StorageError::Unavailable),
        _ => None,
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn is_storage_io_error(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(
                libc::EDQUOT
                    | libc::ENOSPC
                    | libc::EROFS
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
        matches!(error.raw_os_error(), Some(112 | 39 | 19 | 17 | 5))
            || error.kind() == io::ErrorKind::PermissionDenied
    }
    #[cfg(not(any(unix, windows)))]
    {
        error.kind() == io::ErrorKind::PermissionDenied
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let reason = storage_reason(&error);
            Self {
                message: error.to_string(),
                kind: if reason.is_some() { FailureKind::Storage } else { FailureKind::Other },
                storage: reason,
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let is_storage = is_storage_io_error(&error);
            Self {
                message: error.to_string(),
                kind: if is_storage { FailureKind::Storage } else { FailureKind::Other },
            }
        }
    }
}

impl From<depot::Error> for Failure {
    fn from(error: depot::Error) -> Self {
        if error.is_auth_forbidden() {
            return Self {
                message: depot::cdn::CDN_AUTH_EXPIRED_NOTICE.to_owned(),
                kind: FailureKind::CdnAuth,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                storage: None,
            };
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (kind, storage_opt) = match &error {
            depot::Error::Cancelled => (FailureKind::Cancelled, None),
            depot::Error::Http(_)
            | depot::Error::NoServers
            | depot::Error::NoEligibleServers { .. } => (FailureKind::Network, None),
            depot::Error::ManifestRequestCodeDenied { .. } => (FailureKind::CdnAuth, None),
            depot::Error::Io(io_err) => {
                let reason = storage_reason(io_err);
                (
                    if reason.is_some() { FailureKind::Storage } else { FailureKind::Other },
                    reason,
                )
            }
            depot::Error::Format(_) | depot::Error::Decode(_) | depot::Error::Crypto(_) => {
                (FailureKind::Other, None)
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let kind = match &error {
            depot::Error::Cancelled => FailureKind::Cancelled,
            depot::Error::Http(_)
            | depot::Error::NoServers
            | depot::Error::NoEligibleServers { .. } => FailureKind::Network,
            depot::Error::ManifestRequestCodeDenied { .. } => FailureKind::CdnAuth,
            depot::Error::Io(io_err) => {
                if is_storage_io_error(io_err) {
                    FailureKind::Storage
                } else {
                    FailureKind::Other
                }
            }
            depot::Error::Format(_) | depot::Error::Decode(_) | depot::Error::Crypto(_) => {
                FailureKind::Other
            }
        };
        Self {
            message: error.to_string(),
            kind,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: storage_opt,
        }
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
        assert_eq!(format.kind, FailureKind::Other);
        assert!(!format.is_storage());
        assert!(format.preserves_verified_files());

        let msg_storage = Failure::storage_message("unmounted sd".into());
        assert!(msg_storage.is_storage());
        assert!(msg_storage.preserves_verified_files());
    }
}
