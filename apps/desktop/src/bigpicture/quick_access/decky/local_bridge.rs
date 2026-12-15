//! K09 first phase: host-controlled, read-only local WebSocket bridge.
//!
//! Wine Cellar 0.1.7's unmodified frontend opens two browser WebSockets to its
//! own loopback backend (`ws://localhost:8887`). The standard Loader lets the
//! plugin connect directly; Aurora's isolated WebKit cannot. This module gives
//! the page a narrow, host-owned substitute:
//!
//! * the destination, protocol, identities and content hashes come from a
//!   compiled declaration (never from the page);
//! * any connection or state read first needs a native, per-view or saved K07
//!   authorization bound to account, plugin, version, content, endpoint and
//!   protocol;
//! * the host proves the loopback listener belongs to the Loader-owned plugin
//!   process before connecting (best-effort for same-user processes; see
//!   `procfs`);
//! * only a rebuilt `RequestState` goes to the backend and only projected
//!   `UpdateState` / `Notification` frames reach the page; every Task/write is
//!   refused;
//! * the endpoint is fixed to `ws://localhost:8887/`; arbitrary URLs, wss,
//!   redirects, DNS, extra paths/queries and other ports are impossible;
//! * close, blur, page switch, account switch, plugin unload, fingerprint
//!   change and revocation close the bridge and drop late frames.
//!
//! The real 0.1.7 declaration has no audited `bin/backend` hash, so "Always
//! allow" is not offered for it (fail closed; compat decision K09-D3). The K07
//! persistent path is implemented and tested with a complete synthetic
//! declaration so a supplied backend hash can enable it without changing the
//! bridge. The feature is behind `AURORA_DECKY_LOCAL_BRIDGE=1` for the first
//! phase and is never active in fixtures, demos, preview profiles or
//! non-declared plugins.

mod declaration;
mod manager;
mod procfs;
mod protocol;

pub(super) use declaration::REVIEW_ID;
pub(super) use manager::{
    BridgeCommand, BridgeOutput, BridgeStatus, Prepared, prepare, start,
};
