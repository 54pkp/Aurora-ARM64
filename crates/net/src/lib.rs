//! Low-level connection to Steam's Connection Manager (CM) servers.
//!
//! - [`directory`] finds CM servers.
//! - [`Connection`] owns a WebSocket, frames messages, and matches replies to
//!   requests through Steam "job ids".
//! - [`Packet`] is one decoded protobuf message.
//!
//! Nothing here knows about logins or friends; that lives in `auth` and `client`.

pub mod connection;
pub mod directory;
pub mod emsg;
pub mod eresult;
pub mod packet;

pub use connection::{CloseReason, Connection, ProxyTunnelError};
pub use packet::Packet;

/// Deterministic classification of [`Error`] for retry, proxy failover, and
/// structured diagnostics without leaking credentials or request URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Proxy closed/reset tunnel or returned a truncated CONNECT response.
    ProxyDrop,
    /// Proxy or upstream HTTP gateway returned a transient status (408/425/429/500/502/503/504).
    ProxyGateway,
    /// Proxy rejected the request due to missing or invalid proxy credentials (HTTP 407).
    ProxyAuthRequired,
    /// Proxy refused the tunnel with a terminal client/policy status (e.g. HTTP 400/403).
    ProxyRefused,
    /// Socket, WebSocket, or HTTP stream dropped, reset, or hit premature EOF.
    TransportDrop,
    /// Operation or transport timed out.
    Timeout,
    /// No CM servers available from discovery/fallback.
    NoServers,
    /// Half-packet or truncated CM wire frame / `CMsgMulti` payload.
    TruncatedFrame,
    /// TLS handshake or certificate verification error.
    Tls,
    /// Permanent non-auth HTTP 4xx client error (e.g. 400/404/410).
    ClientHttp,
    /// Authentication or session authorization rejection (HTTP 401/403 or auth EResult).
    Auth,
    /// Transient Steam service error (`ServiceUnavailable`, `TryAnotherCM`, throttling).
    ServiceTransient,
    /// Non-retryable Steam EResult failure.
    ServiceTerminal,
    /// Malformed protobuf, oversized header/frame, nested `CMsgMulti`, or protocol error.
    Protocol,
}

impl ErrorClass {
    /// Returns `true` when retrying (potentially after rebuilding the proxy/socket
    /// transport) can deterministically recover from this failure.
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::ProxyDrop
                | Self::ProxyGateway
                | Self::TransportDrop
                | Self::Timeout
                | Self::NoServers
                | Self::TruncatedFrame
                | Self::ServiceTransient
        )
    }

    /// Returns `true` when the failure originated at the HTTP proxy layer.
    pub const fn is_proxy_fault(self) -> bool {
        matches!(
            self,
            Self::ProxyDrop | Self::ProxyGateway | Self::ProxyAuthRequired | Self::ProxyRefused
        )
    }

    /// Returns `true` when the error represents a transient proxy/stream drop
    /// or gateway outage where pooled proxy connections should be evicted.
    pub const fn is_transport_or_proxy_drop(self) -> bool {
        matches!(
            self,
            Self::ProxyDrop
                | Self::ProxyGateway
                | Self::TransportDrop
                | Self::Timeout
                | Self::TruncatedFrame
        )
    }

    /// Stable machine-readable snake_case diagnostic code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ProxyDrop => "proxy_drop",
            Self::ProxyGateway => "proxy_gateway",
            Self::ProxyAuthRequired => "proxy_auth_required",
            Self::ProxyRefused => "proxy_refused",
            Self::TransportDrop => "transport_drop",
            Self::Timeout => "timeout",
            Self::NoServers => "no_servers",
            Self::TruncatedFrame => "truncated_frame",
            Self::Tls => "tls",
            Self::ClientHttp => "client_http",
            Self::Auth => "auth",
            Self::ServiceTransient => "service_transient",
            Self::ServiceTerminal => "service_terminal",
            Self::Protocol => "protocol",
        }
    }
}

/// Credential-free structured diagnostic summary for logging and recovery logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorDiagnostic {
    pub class: ErrorClass,
    pub retryable: bool,
    pub http_status: Option<u16>,
    pub eresult: Option<i32>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("websocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("bad message: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("message too short")]
    Truncated,
    #[error("no Steam servers available")]
    NoServers,
    #[error("request timed out")]
    Timeout,
    #[error("disconnected from Steam")]
    Disconnected,
    #[error("{}", eresult::describe(*.0, .1))]
    EResult(i32, String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn classify_http_status(status: u16) -> ErrorClass {
    match status {
        407 => ErrorClass::ProxyAuthRequired,
        401 | 403 => ErrorClass::Auth,
        408 | 425 | 429 | 500 | 502 | 503 | 504 => ErrorClass::ProxyGateway,
        400..=499 => ErrorClass::ClientHttp,
        501 | 505 => ErrorClass::Protocol,
        500..=599 => ErrorClass::ProxyGateway,
        _ => ErrorClass::Protocol,
    }
}

fn classify_io_error(err: &std::io::Error) -> ErrorClass {
    if let Some(proxy_err) = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ProxyTunnelError>())
    {
        return proxy_err.classify();
    }
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::TimedOut => ErrorClass::Timeout,
        ErrorKind::UnexpectedEof => ErrorClass::TruncatedFrame,
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionRefused
        | ErrorKind::BrokenPipe
        | ErrorKind::NotConnected
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::Interrupted => ErrorClass::TransportDrop,
        ErrorKind::InvalidData | ErrorKind::InvalidInput => ErrorClass::Protocol,
        _ => ErrorClass::TransportDrop,
    }
}

fn is_reqwest_transport(err: &reqwest::Error) -> bool {
    if err.status().is_some() || err.is_builder() || err.is_redirect() {
        return false;
    }
    if err.is_timeout() || err.is_connect() || err.is_body() || err.is_request() {
        return true;
    }
    if err.is_decode() {
        let mut src = std::error::Error::source(err);
        while let Some(e) = src {
            if e.is::<std::io::Error>() {
                return true;
            }
            let msg = e.to_string().to_ascii_lowercase();
            if msg.contains("incomplete")
                || msg.contains("unexpected eof")
                || msg.contains("connection reset")
                || msg.contains("broken pipe")
                || msg.contains("closed before message completed")
            {
                return true;
            }
            src = e.source();
        }
    }
    false
}

fn classify_ws_error(err: &tokio_tungstenite::tungstenite::Error) -> ErrorClass {
    use tokio_tungstenite::tungstenite::{Error as WsError, error::ProtocolError};
    match err {
        WsError::Http(resp) => classify_http_status(resp.status().as_u16()),
        WsError::Tls(_) => ErrorClass::Tls,
        WsError::Io(io_err) => classify_io_error(io_err),
        WsError::ConnectionClosed | WsError::AlreadyClosed => ErrorClass::TransportDrop,
        WsError::Protocol(
            ProtocolError::ResetWithoutClosingHandshake
            | ProtocolError::SendAfterClosing
            | ProtocolError::ReceivedAfterClosing,
        ) => ErrorClass::TransportDrop,
        WsError::Protocol(_)
        | WsError::Url(_)
        | WsError::HttpFormat(_)
        | WsError::Capacity(_)
        | WsError::Utf8(_)
        | WsError::WriteBufferFull(_)
        | WsError::AttackAttempt => ErrorClass::Protocol,
    }
}

fn classify_eresult(code: i32) -> ErrorClass {
    const BUSY: i32 = 10;
    const TIMEOUT: i32 = 16;
    match code {
        eresult::SERVICE_UNAVAILABLE
        | eresult::TRY_ANOTHER_CM
        | eresult::RATE_LIMIT_EXCEEDED
        | eresult::LOGIN_THROTTLED
        | BUSY
        | TIMEOUT => ErrorClass::ServiceTransient,
        eresult::EXPIRED
        | eresult::ACCESS_DENIED
        | eresult::INVALID_PASSWORD
        | eresult::LOGGED_IN_ELSEWHERE
        | eresult::LOGON_SESSION_REPLACED
        | eresult::ACCOUNT_LOGON_DENIED
        | eresult::INVALID_LOGIN_AUTH_CODE
        | eresult::NEED_TWO_FACTOR
        | eresult::TWO_FACTOR_MISMATCH => ErrorClass::Auth,
        _ => ErrorClass::ServiceTerminal,
    }
}

impl Error {
    /// Deterministically classify this error without inspecting untrusted free-text.
    pub fn classify(&self) -> ErrorClass {
        match self {
            Self::WebSocket(ws) => classify_ws_error(ws),
            Self::Http(err) => {
                if let Some(status) = err.status() {
                    classify_http_status(status.as_u16())
                } else if err.is_timeout() {
                    ErrorClass::Timeout
                } else if is_reqwest_transport(err) {
                    ErrorClass::TransportDrop
                } else {
                    ErrorClass::Protocol
                }
            }
            Self::Decode(_) => ErrorClass::Protocol,
            Self::Io(io_err) => classify_io_error(io_err),
            Self::Truncated => ErrorClass::TruncatedFrame,
            Self::NoServers => ErrorClass::NoServers,
            Self::Timeout => ErrorClass::Timeout,
            Self::Disconnected => ErrorClass::TransportDrop,
            Self::EResult(code, _) => classify_eresult(*code),
        }
    }

    pub fn is_retryable(&self) -> bool {
        self.classify().is_retryable()
    }

    pub fn is_proxy_or_transport_drop(&self) -> bool {
        self.classify().is_transport_or_proxy_drop()
    }

    /// Extract the HTTP status code when this error carries one (HTTP API,
    /// WebSocket upgrade rejection, or proxy CONNECT response).
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Http(err) => err.status().map(|s| s.as_u16()),
            Self::WebSocket(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                Some(resp.status().as_u16())
            }
            Self::Io(io_err) => io_err
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ProxyTunnelError>())
                .and_then(|e| e.http_status()),
            _ => None,
        }
    }

    /// Build a credential-free structured diagnostic summary.
    pub fn diagnostic(&self) -> ErrorDiagnostic {
        let class = self.classify();
        let eresult = match self {
            Self::EResult(code, _) => Some(*code),
            _ => None,
        };
        ErrorDiagnostic {
            class,
            retryable: class.is_retryable(),
            http_status: self.http_status(),
            eresult,
        }
    }
}
