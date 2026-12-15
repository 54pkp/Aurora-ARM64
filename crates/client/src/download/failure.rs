//! Preserve the reason for putting a download on hold across the worker
//! boundary. Neither localized messages nor arbitrary server errors are
//! evidence of a storage problem.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use local::odin_storage::StorageError;
use std::io;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Failure {
    pub(crate) message: String,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) storage: Option<StorageError>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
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
        libc::EIO | libc::ENODEV | libc::ESTALE | libc::ENXIO => Some(StorageError::Unavailable),
        _ => None,
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self {
            message: error.to_string(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: storage_reason(&error),
        }
    }
}

impl From<depot::Error> for Failure {
    fn from(error: depot::Error) -> Self {
        Self {
            message: error.to_string(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            storage: match &error {
                depot::Error::Io(io) => storage_reason(io),
                _ => None,
            },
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
