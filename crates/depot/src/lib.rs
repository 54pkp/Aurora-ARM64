//! Steam content downloader.
//!
//! - [`cdn`]: content servers, ranked by measured speed, with failover.
//! - [`manifest`]: depot manifests (file lists with chunk maps).
//! - [`chunk`]: decrypt + decompress chunks (VZip/LZMA, VZstd, zip).
//! - [`install`]: install/update a set of depots into a folder.
//!
//! Getting depot keys, manifest request codes and the server list needs a
//! logged-in CM connection; that orchestration lives in the `client` crate.

pub mod cdn;
pub mod chunk;
pub mod crypto;
pub mod install;
pub mod manifest;
pub mod peer_source;
pub use peer_source::{PeerChunkRequest, PeerChunkSource, PeerRead, PeerReadResult};

pub use cdn::{Cdn, HttpsSupport, ProxyConfig, Server, ServerType};
pub use install::{DepotJob, Phase, Progress, Report, install};
pub use manifest::Manifest;

/// Deterministic classification of [`Error`] for retry, proxy failover, resume
/// holds, and structured diagnostics without leaking credentials or request URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Proxy rejected the request due to missing or invalid credentials (HTTP 407).
    ProxyAuthRequired,
    /// Steam CDN rejected authorization (HTTP 401/403).
    AuthForbidden,
    /// Steam denied manifest request code (MRC == 0 or EResult).
    ManifestRequestCodeDenied,
    /// Proxy or upstream CDN gateway returned a transient error (HTTP 500/502/503/504).
    ProxyOrGateway,
    /// Request timeout or rate limit (HTTP 408/425/429).
    RateLimited,
    /// Proxy/CDN socket reset, mid-stream drop, truncated/empty response, or timeout.
    TransportDrop,
    /// Content server pool is empty.
    NoServers,
    /// No eligible content servers in download region/cell.
    NoEligibleServers,
    /// Permanent non-auth HTTP 4xx client error (e.g. 400/404/410).
    ClientHttp,
    /// Corrupt chunk/manifest payload, CRC/SHA-1/size mismatch, or decryption failure.
    Integrity,
    /// Local storage or filesystem I/O failure.
    Storage,
    /// Caller cancelled the operation.
    Cancelled,
}

impl ErrorClass {
    /// Returns `true` when retrying (potentially after resetting the HTTP/proxy
    /// pool or failing over to another CDN server) can recover deterministically.
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::ProxyOrGateway | Self::RateLimited | Self::TransportDrop | Self::NoServers
        )
    }

    /// Returns `true` when pooled proxy/CDN connections should be evicted before retry.
    pub const fn should_reset_pool(self) -> bool {
        matches!(self, Self::ProxyOrGateway | Self::TransportDrop)
    }

    /// Returns `true` when this error is a terminal auth/access failure.
    pub const fn is_terminal_auth(self) -> bool {
        matches!(
            self,
            Self::ProxyAuthRequired | Self::AuthForbidden | Self::ManifestRequestCodeDenied
        )
    }

    /// Stable machine-readable snake_case diagnostic code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ProxyAuthRequired => "proxy_auth_required",
            Self::AuthForbidden => "auth_forbidden",
            Self::ManifestRequestCodeDenied => "manifest_request_code_denied",
            Self::ProxyOrGateway => "proxy_or_gateway",
            Self::RateLimited => "rate_limited",
            Self::TransportDrop => "transport_drop",
            Self::NoServers => "no_servers",
            Self::NoEligibleServers => "no_eligible_servers",
            Self::ClientHttp => "client_http",
            Self::Integrity => "integrity",
            Self::Storage => "storage",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Credential-free structured diagnostic summary for logging and retry decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorDiagnostic {
    pub class: ErrorClass,
    pub retryable: bool,
    pub http_status: Option<u16>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("download failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("disk error: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad data: {0}")]
    Format(String),
    #[error("bad manifest: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("decryption failed: {0}")]
    Crypto(String),
    #[error("no content servers available")]
    NoServers,
    #[error("no eligible content servers (cell {cell_id}, returned {total_returned}, https_filtered {https_only_filtered})")]
    NoEligibleServers {
        cell_id: u32,
        total_returned: usize,
        https_only_filtered: usize,
    },
    #[error("manifest request code denied for depot {depot} manifest {gid} (EResult {eresult})")]
    ManifestRequestCodeDenied {
        depot: u32,
        gid: u64,
        eresult: i32,
    },
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

fn is_storage_io_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(28 | 122 | 30 | 13 | 1 | 18 | 5 | 19 | 116 | 6)
        ) || error.kind() == std::io::ErrorKind::PermissionDenied
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(112 | 39 | 19 | 17 | 5))
            || error.kind() == std::io::ErrorKind::PermissionDenied
    }
    #[cfg(not(any(unix, windows)))]
    {
        error.kind() == std::io::ErrorKind::PermissionDenied
    }
}

fn classify_http_error(error: &reqwest::Error) -> ErrorClass {
    if let Some(status) = error.status() {
        return match status.as_u16() {
            407 => ErrorClass::ProxyAuthRequired,
            401 | 403 => ErrorClass::AuthForbidden,
            408 | 425 | 429 => ErrorClass::RateLimited,
            500 | 502 | 503 | 504 => ErrorClass::ProxyOrGateway,
            501 | 505 => ErrorClass::ClientHttp,
            500..=599 => ErrorClass::ProxyOrGateway,
            _ => ErrorClass::ClientHttp,
        };
    }
    if error.is_builder() || error.is_redirect() {
        return ErrorClass::ClientHttp;
    }
    if error.is_timeout()
        || error.is_connect()
        || error.is_body()
        || error.is_request()
        || error.is_decode()
    {
        return ErrorClass::TransportDrop;
    }
    ErrorClass::ClientHttp
}

fn classify_io_error(error: &std::io::Error) -> ErrorClass {
    if is_storage_io_error(error) {
        return ErrorClass::Storage;
    }
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionRefused
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof
        | ErrorKind::TimedOut
        | ErrorKind::Interrupted
        | ErrorKind::NotConnected
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable => ErrorClass::TransportDrop,
        _ => ErrorClass::Storage,
    }
}

impl Error {
    /// Deterministically classify this error for retry, pool reset, and telemetry.
    pub fn classify(&self) -> ErrorClass {
        match self {
            Self::Http(err) => classify_http_error(err),
            Self::Io(io_err) => classify_io_error(io_err),
            Self::Format(_) | Self::Decode(_) | Self::Crypto(_) => ErrorClass::Integrity,
            Self::NoServers => ErrorClass::NoServers,
            Self::NoEligibleServers { .. } => ErrorClass::NoEligibleServers,
            Self::ManifestRequestCodeDenied { .. } => ErrorClass::ManifestRequestCodeDenied,
            Self::Cancelled => ErrorClass::Cancelled,
        }
    }

    pub fn is_retryable(&self) -> bool {
        self.classify().is_retryable()
    }

    pub fn is_proxy_auth_required(&self) -> bool {
        self.classify() == ErrorClass::ProxyAuthRequired
    }

    pub fn is_gateway_error(&self) -> bool {
        self.classify() == ErrorClass::ProxyOrGateway
    }

    pub fn is_transport_drop(&self) -> bool {
        self.classify() == ErrorClass::TransportDrop
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Http(err) => err.status().map(|s| s.as_u16()),
            _ => None,
        }
    }

    pub fn diagnostic(&self) -> ErrorDiagnostic {
        let class = self.classify();
        ErrorDiagnostic {
            class,
            retryable: class.is_retryable(),
            http_status: self.http_status(),
        }
    }
}
