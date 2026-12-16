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
//!   refused by default (`WritePolicy::ReadOnly`), and opt-in Wine Cellar tool
//!   management writes (`wine_cellar`) require explicit per-operation grants,
//!   active-tool protection, fallback notices, and strict `compatibilitytools.d`
//!   path confinement;
//! * the endpoint is fixed to `ws://localhost:8887/`; arbitrary URLs, wss,
//!   redirects, DNS, extra paths/queries and other ports are impossible;
//! * close, blur, page switch, account switch, plugin unload, fingerprint
//!   change and revocation close the bridge and drop late frames.
//!
//! The audited 0.1.7 declaration pins the frontend, launcher and `bin/backend`
//! hashes, so verified Wine Cellar 0.1.7 sessions enable the read-only local
//! bridge by default on real Odin 3 sessions (`AURORA_DECKY_LOCAL_BRIDGE=0`
//! disables it as an explicit kill-switch). The bridge stays strictly
//! fail-closed for fixtures, demos, preview profiles, collection previews,
//! isolated probes, non-Odin sessions and non-declared or unverified plugins.

mod declaration;
mod manager;
mod procfs;
mod protocol;
mod wine_cellar;

pub(super) use declaration::REVIEW_ID;
pub(super) use manager::{
    BridgeCommand, BridgeOutput, BridgeStatus, Prepared, prepare, start,
};
