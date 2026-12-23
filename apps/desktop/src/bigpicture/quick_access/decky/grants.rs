//! Per-owner permanent Decky consent grants. Default deny, fail closed.
//!
//! A saved permission binds the signed-in owner, the plugin identity and
//! version, the verified content fingerprint, the exact method and the exact
//! canonical JSON arguments. There are no wildcards. The store is private to
//! the current user, serialized with a process mutex and an advisory directory
//! lock, and every mutation is written to a temporary file and atomically
//! renamed only after a final validity check. Revocation bumps a persisted
//! epoch so a save that was authorized before the revocation cannot write
//! afterwards, even if it was already in flight in another process.

use super::bundle::Bundle;
use super::inventory::{Plugin, Status, displayable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(test)]
use std::cell::Cell;
use tokio::sync::broadcast;

const FORMAT_VERSION: u32 = 1;
const MAX_RECORDS: usize = 256;
const MAX_SESSION_RECORDS: usize = 64;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_ARGS_BYTES: usize = 64 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const NPU: &str = "Odin3 NPU Power";
/// Wave 50: the one locally installed LSFG build whose narrow per-game
/// surface was audited. This is a compiled identity pin, never a historical
/// install list: every mint re-checks the live Loader Loaded snapshot,
/// version, API, root and the verified bundle fingerprint.
const LSFG_PLUGIN: &str = "LSFG-VK + SGSR";
const LSFG_VERSION: &str = "1.0.4-motion862.research.2";

const GRANTS_DIR: &CStr = c"decky-grants";
const OWNER_DOMAIN: &[u8] = b"aurora.decky.grants.owner.v1\0";
const RECORD_DOMAIN: &[u8] = b"aurora.decky.grants.record.v1\0";

static STORE_LOCK: Mutex<()> = Mutex::new(());
static TAINTED_OWNERS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static REVOCATIONS: OnceLock<broadcast::Sender<Revocation>> = OnceLock::new();
#[cfg(test)]
thread_local! {
    static FAIL_NEXT_REVOKE: Cell<bool> = const { Cell::new(false) };
}

/// In-process revocation notification. K09 uses it to close an active local
/// bridge as soon as its saved permission is revoked from the management page.
/// Only the owner and record id (hash) are carried; no arguments or secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Revocation {
    pub owner: u64,
    pub id: String,
}

fn revocation_channel() -> &'static broadcast::Sender<Revocation> {
    REVOCATIONS.get_or_init(|| broadcast::channel(32).0)
}

/// Subscribe before a grant can be revoked; each successful removal is
/// delivered as one event. A slow receiver sees `Lagged` and must re-check
/// `Scope::allowed` before deciding to keep a connection open.
#[allow(dead_code)]
pub(super) fn watch_revocations() -> broadcast::Receiver<Revocation> {
    revocation_channel().subscribe()
}

#[derive(Clone, Debug)]
pub(super) struct Scope {
    config_root: PathBuf,
    check_preview: bool,
    owner: u64,
    name: String,
    version: String,
    api_version: u32,
    root: bool,
    code: String,
}

/// Native startup preference, not a plugin's authority. Ineligible requests
/// take the existing consent path even when this preference is off.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ConsentMode {
    strict_consent: bool,
}

impl ConsentMode {
    pub(super) fn native() -> Self {
        Self::from_setting(std::env::var_os("AURORA_DECKY_STRICT_CONSENT").as_deref())
    }

    fn from_setting(value: Option<&std::ffi::OsStr>) -> Self {
        Self {
            strict_consent: value.is_some_and(|v| v != std::ffi::OsStr::new("0") && v != std::ffi::OsStr::new("false")),
        }
    }

    pub(super) fn policy_reads(self) -> bool {
        !self.strict_consent
    }
}

/// An exact reviewed read in one native view. This does not create a saved
/// permission or a native consent receipt for any other operation.
pub(super) struct LocalReadPermit {
    scope: Scope,
    bundle: Arc<Bundle>,
    epoch: Option<u64>,
    generation: Arc<AtomicU64>,
    expected_generation: u64,
    until: Instant,
    method: String,
    args: Vec<serde_json::Value>,
}

impl LocalReadPermit {
    pub(super) fn is_live(&self) -> bool {
        Instant::now() < self.until
            && self.generation.load(Ordering::Acquire) == self.expected_generation
    }

    pub(super) fn matches_call(
        &self, name: &str, version: &str, api: u32, root: bool,
        method: &str, args: &[serde_json::Value],
    ) -> bool {
        self.is_live()
            && self.scope.name == name && self.scope.version == version
            && self.scope.api_version == api && self.scope.root == root
            && self.method == method && self.args.as_slice() == args
    }

    // Run off the async worker, after fresh Loader inventory verification.
    pub(super) fn revalidate(&self) -> bool {
        self.is_live()
            && self.bundle.grant_fingerprint().is_some_and(|live| ct_eq(&self.scope.code, &live))
            && self.scope.policy_epoch() == Some(self.epoch)
            && self.is_live()
    }
}

/// One first-party local plugin capability entry. The table is compiled into
/// the host: it is never read from plugin metadata, the page or disk. The
/// owner's standing authorization covers exactly these package identities and
/// only their own-plugin local Loader RPC surface (not host services, not
/// cross-plugin calls, not NPU control, not process termination, not outbound
/// reports, not update/upgrade and not arbitrary paths).
struct LocalActionCapability {
    name: &'static str,
    version: &'static str,
    api_version: u32,
    root: bool,
    /// Methods that stay behind per-request native review even in the default
    /// (non-strict) consent mode because they forward a privileged backend
    /// action outside the plugin's own local surface.
    per_request_only: &'static [&'static str],
}

const LOCAL_ACTION_CAPABILITIES: &[LocalActionCapability] = &[
    LocalActionCapability {
        name: "Armada Control", version: "0.1.0", api_version: 1, root: true,
        // `get_initial_config` runs an installed backend helper outside the
        // fingerprinted bundle: only a native Allow-once decision
        // (`reviewed_armada_initial` / `armada_initial_sequence`) may reach it.
        // `set_companion_locked` forwards a screen-lock change to a privileged
        // backend. Both keep the existing per-request native review.
        per_request_only: &["set_companion_locked", "get_initial_config"],
    },
    LocalActionCapability {
        name: "Armada Store", version: "0.2.0", api_version: 1, root: true,
        per_request_only: &[],
    },
    LocalActionCapability {
        name: "Armada Emulation", version: "0.1.2", api_version: 1, root: false,
        per_request_only: &[],
    },
    LocalActionCapability {
        name: "Vela", version: "0.25.1", api_version: 1, root: false,
        per_request_only: &[],
    },
    LocalActionCapability {
        name: "Decky Clash ARM64", version: "1.3.4", api_version: 1, root: false,
        per_request_only: &[],
    },
];

/// A native-only, single-use authorization for one exact local plugin action.
/// It is minted for the live view generation and game/account context, bound
/// to the verified content fingerprint and revocation epoch, and is never
/// serialized or handed to the page. `consume` is the linearization point
/// immediately before the Loader request is written.
pub(super) struct LocalActionPermit {
    scope: Scope,
    bundle: Arc<Bundle>,
    epoch: Option<u64>,
    generation: Arc<AtomicU64>,
    expected_generation: u64,
    context_generation: u64,
    running_appid: Option<u64>,
    viewed_appid: Option<u64>,
    until: Instant,
    method: String,
    args: Vec<serde_json::Value>,
    consumed: AtomicBool,
}

impl LocalActionPermit {
    pub(super) fn is_live(&self) -> bool {
        !self.consumed.load(Ordering::Acquire)
            && Instant::now() < self.until
            && self.generation.load(Ordering::Acquire) == self.expected_generation
    }

    pub(super) fn matches_context(
        &self, context_generation: u64, running_appid: Option<u64>, viewed_appid: Option<u64>,
    ) -> bool {
        self.context_generation == context_generation
            && self.running_appid == running_appid
            && self.viewed_appid == viewed_appid
    }

    pub(super) fn matches_call(
        &self, name: &str, version: &str, api: u32, root: bool,
        method: &str, args: &[serde_json::Value],
    ) -> bool {
        self.is_live()
            && self.scope.name == name && self.scope.version == version
            && self.scope.api_version == api && self.scope.root == root
            && self.method == method && self.args.as_slice() == args
    }

    // Run off the async worker, after fresh Loader inventory verification.
    pub(super) fn revalidate(&self) -> bool {
        self.is_live()
            && self.bundle.grant_fingerprint().is_some_and(|live| ct_eq(&self.scope.code, &live))
            && self.scope.policy_epoch() == Some(self.epoch)
    }

    /// A ticket is valid for at most one Loader request. A duplicate delivery,
    /// a retry after a queue reorder, or a second consumer gets `false` and
    /// must not reach the socket.
    fn consume(&self) -> bool {
        self.consumed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Final execution-point check. The revocation store lock is held across
    /// the epoch check and the single-use consume, so a concurrent revoke
    /// either wins the lock first (this returns false) or waits until the
    /// ticket is spent. Once spent the request is committed and a later
    /// revocation cannot recall it.
    pub(super) fn commit(&self) -> bool {
        let Ok(_guard) = STORE_LOCK.lock() else {
            return false;
        };
        if !self.is_live()
            || !self.bundle.grant_fingerprint().is_some_and(|live| ct_eq(&self.scope.code, &live))
            || self.scope.policy_epoch_locked() != Some(self.epoch)
        {
            return false;
        }
        self.consume()
    }

    #[cfg(test)]
    pub(super) fn context_generation(&self) -> u64 {
        self.context_generation
    }

    #[cfg(test)]
    pub(super) fn is_consumed(&self) -> bool {
        self.consumed.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    pub version: String,
    pub method: String,
    pub root: bool,
    pub id: String,
}

/// Whether a committed save inserted a new record or matched an existing one.
/// The runtime only rolls back records it created itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Saved {
    Added,
    Existing,
}

/// A save was refused. `Stale` means a revocation committed after the user
/// approved it, so this save must never recreate the revoked record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RememberError {
    Stale,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RevokeOutcome {
    Removed,
    NotFound,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    format: u32,
    owner_tag: String,
    epoch: u64,
    records: Vec<StoredRecord>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRecord {
    id: String,
    name: String,
    version: String,
    api_version: u32,
    root: bool,
    code: String,
    method: String,
}

pub(super) fn scope(owner: u64, p: &Plugin, code: &str) -> Option<Scope> {
    if client::store::preview_root().is_some() {
        return None;
    }
    scope_in(client::store::config_dir(), owner, p, code, true)
}

pub(super) fn list(owner: u64) -> Option<Vec<Entry>> {
    if client::store::preview_root().is_some() {
        return None;
    }
    list_in(&client::store::config_dir(), owner)
}

#[allow(dead_code)]
pub(super) fn revoke(owner: u64, id: &str) -> bool {
    matches!(revoke_outcome(owner, id), RevokeOutcome::Removed)
}

pub(super) fn revoke_outcome(owner: u64, id: &str) -> RevokeOutcome {
    if client::store::preview_root().is_some() {
        return RevokeOutcome::Failed;
    }
    revoke_in_outcome(&client::store::config_dir(), owner, id)
}

/// Revoke every persisted grant for `(owner, plugin_name)` in one atomic write,
/// bumping the persisted epoch and broadcasting each removed grant id.
#[allow(dead_code)]
pub(super) fn revoke_plugin_outcome(owner: u64, plugin_name: &str) -> RevokeOutcome {
    if client::store::preview_root().is_some() {
        return RevokeOutcome::Failed;
    }
    revoke_plugin_in_outcome(&client::store::config_dir(), owner, plugin_name)
}

fn is_owner_tainted(owner: u64) -> bool {
    match TAINTED_OWNERS.lock() {
        Ok(tainted) => tainted.contains(&owner),
        // Fail closed if the process-level circuit breaker was poisoned.
        Err(_) => true,
    }
}

fn mark_owner_tainted(owner: u64) {
    if owner == 0 {
        return;
    }
    match TAINTED_OWNERS.lock() {
        Ok(mut tainted) => {
            tainted.insert(owner);
        }
        Err(poisoned) => {
            poisoned.into_inner().insert(owner);
        }
    }
}

fn clear_owner_taint(owner: u64) {
    if let Ok(mut tainted) = TAINTED_OWNERS.lock() {
        tainted.remove(&owner);
    }
}

impl Scope {
    /// Even a previously stored record must not silence a fresh high-impact
    /// review. Keeping this check outside record_id lets owners still revoke
    /// grants created by older versions of the host.
    fn reusable(&self, method: &str, args: &[serde_json::Value]) -> bool {
        use super::loader::standard::HostSafetyPolicy;
        // These plugins get at most an explicitly selected, view-scoped grant.
        // Past per-call records (including setters) cannot outlive that decision.
        !matches!(self.name.as_str(), "Armada Emulation" | "Vela" | "Decky Clash ARM64")
            && !HostSafetyPolicy::reserved_npu_method(method)
            && !HostSafetyPolicy::has_forbidden_npu_path_arg(args)
            && !HostSafetyPolicy::is_sensitive_method(method)
            && !HostSafetyPolicy::is_non_readonly_getter(&self.name, method)
            && ((!self.root && !matches!(self.name.as_str(), "Armada Control" | "Armada Store"))
                || reviewed_session_read(self, method, args))
    }

    /// True only for a record that binds exactly this owner, plugin identity
    /// and version, verified code fingerprint, method and canonical arguments.
    pub(super) fn allowed(&self, method: &str, args: &[serde_json::Value]) -> bool {
        if !self.reusable(method, args) || self.preview_blocked() || is_owner_tainted(self.owner) {
            return false;
        }
        let Some(id) = self.record_id(method, args) else {
            return false;
        };
        let Ok(_guard) = STORE_LOCK.lock() else {
            return false;
        };
        if is_owner_tainted(self.owner) {
            return false;
        }
        let Ok(Some(locked)) = open_locked_dir(&self.config_root, false, false) else {
            return false;
        };
        let Ok(Some(file)) = load_at(&locked.dir, self.owner) else {
            return false;
        };
        file.records.iter().any(|r| self.matches(r, &id, method))
    }

    /// Whether this request could be represented by a saved permission at all.
    /// Used to avoid offering "Always allow" for unbindable methods or
    /// arguments; the actual save revalidates everything under the lock.
    pub(super) fn bindable(&self, method: &str, args: &[serde_json::Value]) -> bool {
        self.reusable(method, args) && !self.preview_blocked()
            && !is_owner_tainted(self.owner) && self.record_id(method, args).is_some()
    }

    /// Re-verify live account, plugin identity, version, privilege level,
    /// active status, non-NPU invariant, and content fingerprint against this
    /// scope before replaying a persisted grant.
    pub(super) fn matches_binding(&self, owner: u64, p: &Plugin, code: &str) -> bool {
        owner != 0
            && self.owner == owner
            && self.valid_identity()
            && !is_npu_plugin(&p.name)
            && p.name == self.name
            && p.version.as_deref() == Some(self.version.as_str())
            && p.loaded_version
                .as_deref()
                .is_none_or(|v| displayable(v) && v == self.version.as_str())
            && p.api_version == Some(self.api_version)
            && p.root == self.root
            && !matches!(p.status, Status::Disabled | Status::Missing)
            && valid_hex64(code)
            && ct_eq(&self.code, code)
    }

    /// Strict verification entry point combining live binding verification
    /// (account + plugin id + version + content fingerprint) with persisted
    /// exact-method + canonical-args lookup.
    pub(super) fn allowed_verified(
        &self,
        owner: u64,
        p: &Plugin,
        code: &str,
        method: &str,
        args: &[serde_json::Value],
    ) -> bool {
        self.matches_binding(owner, p, code) && self.allowed(method, args)
    }

    /// Current revocation epoch. This bootstraps an empty per-owner store if it
    /// does not exist yet, so a later save always has an existing epoch to
    /// compare against. `None` means the store cannot be verified.
    pub(super) fn epoch(&self) -> Option<u64> {
        if self.preview_blocked() {
            return None;
        }
        epoch_in(&self.config_root, self.owner)
    }

    /// Read-only revocation snapshot. Verified absence is different from an
    /// unreadable or tainted store; this path never bootstraps a grant file.
    pub(super) fn policy_epoch(&self) -> Option<Option<u64>> {
        let _lock = STORE_LOCK.lock().ok()?;
        self.policy_epoch_locked()
    }

    fn policy_epoch_locked(&self) -> Option<Option<u64>> {
        if self.preview_blocked() || is_owner_tainted(self.owner) {
            return None;
        }
        let Some(locked) = open_locked_dir(&self.config_root, false, false).ok()? else {
            return Some(None);
        };
        load_at(&locked.dir, self.owner).ok().map(|record| record.map(|r| r.epoch))
    }

    /// Persist a permanent permission if nothing was revoked after `basis` was
    /// observed and `valid` still holds immediately before the atomic rename.
    /// An `Err` never leaves a record created by this call. On `Ok(Saved::Added)`
    /// the caller owns the record and may call `rollback_created` if its own
    /// post-commit validity check fails.
    pub(super) fn remember(
        &self,
        method: &str,
        args: &[serde_json::Value],
        basis: u64,
        valid: impl Fn() -> bool,
    ) -> Result<Saved, RememberError> {
        if !self.reusable(method, args) || self.preview_blocked() || is_owner_tainted(self.owner) {
            return Err(RememberError::Failed);
        }
        let Some(id) = self.record_id(method, args) else {
            return Err(RememberError::Failed);
        };
        let _guard = STORE_LOCK.lock().map_err(|_| RememberError::Failed)?;
        if is_owner_tainted(self.owner) {
            return Err(RememberError::Failed);
        }
        let locked = open_locked_dir(&self.config_root, true, true)
            .map_err(|_| RememberError::Failed)?
            .ok_or(RememberError::Failed)?;
        if !valid() {
            return Err(RememberError::Failed);
        }
        // A save must never recreate a missing store. `epoch()` bootstraps the
        // store before the user can choose Always allow; if it is gone here,
        // fail closed instead of resurrecting a deleted store.
        let Some(mut file) = load_at(&locked.dir, self.owner).map_err(|_| RememberError::Failed)? else {
            return Err(RememberError::Stale);
        };
        // A revoke commits a strictly larger epoch under the same exclusive
        // lock. Any save authorized before that revoke observes the mismatch
        // and refuses to write, so a revoked permission cannot come back. A
        // recreated store gets a fresh random starting epoch, so an old basis
        // from a deleted store does not match either.
        if file.epoch != basis {
            return Err(RememberError::Stale);
        }
        if let Some(found) = file.records.iter().find(|r| r.id == id) {
            return if valid() && self.matches(found, &id, method) {
                Ok(Saved::Existing)
            } else {
                Err(RememberError::Failed)
            };
        }
        if file.records.len() >= MAX_RECORDS {
            return Err(RememberError::Failed);
        }
        file.records.push(StoredRecord {
            id,
            name: self.name.clone(),
            version: self.version.clone(),
            api_version: self.api_version,
            root: self.root,
            code: self.code.clone(),
            method: method.to_owned(),
        });
        save_at(&locked.dir, self.owner, &file, &valid).map_err(|_| RememberError::Failed)?;
        Ok(Saved::Added)
    }

    /// Revoke the record matching exactly this request, if one exists. Any
    /// valid request advances the epoch even when no record exists yet, so an
    /// explicit denial wins over another process's in-flight save. The bool
    /// return keeps the pre-existing API; use `revoke_method_outcome` to
    /// distinguish a failed cleanup from an absent record.
    #[allow(dead_code)]
    pub(super) fn revoke_method(&self, method: &str, args: &[serde_json::Value]) -> bool {
        matches!(self.revoke_method_outcome(method, args), RevokeOutcome::Removed)
    }

    pub(super) fn revoke_method_outcome(&self, method: &str, args: &[serde_json::Value]) -> RevokeOutcome {
        if self.preview_blocked() {
            return RevokeOutcome::Failed;
        }
        let Some(id) = self.record_id(method, args) else {
            // An unbindable request can never have a persisted record (and no
            // save for it can be in flight), so there is no barrier to raise.
            return RevokeOutcome::NotFound;
        };
        revoke_in_outcome(&self.config_root, self.owner, &id)
    }

    /// Roll back a record created by `remember` when the direct caller's own
    /// post-commit validity check fails. `Removed`/`NotFound` are clean;
    /// `Failed` means the caller must disable persistent grants for this view.
    #[allow(dead_code)]
    pub(super) fn rollback_created(&self, method: &str, args: &[serde_json::Value]) -> RevokeOutcome {
        self.revoke_method_outcome(method, args)
    }

    /// Record id for this exact request. Used to correlate the in-process
    /// revocation notification with an active local bridge.
    #[allow(dead_code)]
    pub(super) fn grant_id(&self, method: &str, args: &[serde_json::Value]) -> Option<String> {
        if self.preview_blocked() {
            return None;
        }
        self.record_id(method, args)
    }

    fn preview_blocked(&self) -> bool {
        self.check_preview && client::store::preview_root().is_some()
    }

    fn valid_identity(&self) -> bool {
        self.owner != 0
            && matches!(self.api_version, 0..=3)
            && valid_hex64(&self.code)
            && displayable(&self.name)
            && !is_npu_plugin(&self.name)
            && displayable(&self.version)
    }

    fn matches(&self, r: &StoredRecord, id: &str, method: &str) -> bool {
        self.valid_identity()
            && valid_method(method)
            && !is_npu_plugin(&r.name)
            && valid_method(&r.method)
            && ct_eq(&r.id, id)
            && r.name == self.name
            && r.version == self.version
            && r.api_version == self.api_version
            && r.root == self.root
            && ct_eq(&r.code, &self.code)
            && r.method == method
    }

    fn record_id(&self, method: &str, args: &[serde_json::Value]) -> Option<String> {
        if !self.valid_identity()
            || !valid_method(method)
            || super::loader::standard::HostSafetyPolicy::has_forbidden_npu_path_arg(args)
        {
            return None;
        }
        compute_record_id(
            self.owner,
            &self.name,
            &self.version,
            self.api_version,
            self.root,
            &self.code,
            method,
            args,
        )
    }
}

fn scope_in(config_root: PathBuf, owner: u64, p: &Plugin, code: &str, check_preview: bool) -> Option<Scope> {
    let version = p.version.as_deref().filter(|v| displayable(v))?;
    if owner == 0 || !valid_hex64(code) || !displayable(&p.name) || is_npu_plugin(&p.name) {
        return None;
    }
    let Some(api_version @ 0..=3) = p.api_version else {
        return None;
    };
    if matches!(p.status, Status::Disabled | Status::Missing) {
        return None;
    }
    if let Some(loaded) = p.loaded_version.as_deref()
        && (!displayable(loaded) || loaded != version)
    {
        return None;
    }
    Some(Scope {
        config_root,
        check_preview,
        owner,
        name: p.name.clone(),
        version: version.to_owned(),
        api_version,
        root: p.root,
        code: code.to_owned(),
    })
}

// Tests use an isolated config directory; production goes through scope().
#[cfg(test)]
pub(super) fn test_view_scope(root: &Path, owner: u64, p: &Plugin, code: &str) -> Scope {
    scope_in(root.to_path_buf(), owner, p, code, false).expect("valid isolated view")
}

fn list_in(config_root: &Path, owner: u64) -> Option<Vec<Entry>> {
    if owner == 0 {
        return None;
    }
    let _guard = STORE_LOCK.lock().ok()?;
    let Some(locked) = open_locked_dir(config_root, false, false).ok()? else {
        return Some(Vec::new());
    };
    let mut entries: Vec<Entry> = match load_at(&locked.dir, owner) {
        Ok(Some(file)) => file
            .records
            .into_iter()
            .map(|r| Entry {
                name: r.name,
                version: r.version,
                method: r.method,
                root: r.root,
                id: r.id,
            })
            .collect(),
        Ok(None) => Vec::new(),
        Err(()) => return None,
    };
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.method.cmp(&b.method))
            .then_with(|| a.id.cmp(&b.id))
    });
    Some(entries)
}

fn random_epoch() -> Option<u64> {
    let mut bytes = [0u8; 8];
    let mut file = fs::File::open("/dev/urandom").ok()?;
    file.read_exact(&mut bytes).ok()?;
    // Keep enough headroom for checked_add revocation increments. A fresh store
    // gets a random starting epoch so an old basis from a deleted store (even
    // the legacy epoch 0) cannot match it.
    Some((u64::from_le_bytes(bytes) & 0x7fff_ffff_ffff_ffff).max(1))
}

fn epoch_in(config_root: &Path, owner: u64) -> Option<u64> {
    if owner == 0 {
        return None;
    }
    let _guard = STORE_LOCK.lock().ok()?;
    let locked = open_locked_dir(config_root, true, true).ok()??;
    match load_at(&locked.dir, owner) {
        Ok(Some(file)) => Some(file.epoch),
        Ok(None) => {
            let epoch = random_epoch()?;
            let file = StoredFile {
                format: FORMAT_VERSION,
                owner_tag: owner_hash(owner),
                epoch,
                records: Vec::new(),
            };
            save_at(&locked.dir, owner, &file, &|| true).ok()?;
            Some(epoch)
        }
        Err(()) => None,
    }
}

fn revoke_in_outcome(config_root: &Path, owner: u64, id: &str) -> RevokeOutcome {
    if owner == 0 || !valid_hex64(id) {
        return RevokeOutcome::Failed;
    }
    let Ok(_guard) = STORE_LOCK.lock() else {
        mark_owner_tainted(owner);
        return RevokeOutcome::Failed;
    };
    let outcome = revoke_in_outcome_locked(config_root, owner, id);
    match outcome {
        RevokeOutcome::Failed => mark_owner_tainted(owner),
        RevokeOutcome::Removed | RevokeOutcome::NotFound => clear_owner_taint(owner),
    }
    outcome
}

fn revoke_in_outcome_locked(config_root: &Path, owner: u64, id: &str) -> RevokeOutcome {
    let Ok(Some(locked)) = open_locked_dir(config_root, true, true) else {
        return RevokeOutcome::Failed;
    };
    let (mut file, removed, existed) = match load_at(&locked.dir, owner) {
        Ok(Some(mut file)) => {
            let before = file.records.len();
            file.records.retain(|r| r.id != id);
            let removed = file.records.len() != before;
            (file, removed, true)
        }
        Ok(None) => {
            let Some(epoch) = random_epoch() else {
                return RevokeOutcome::Failed;
            };
            (
                StoredFile {
                    format: FORMAT_VERSION,
                    owner_tag: owner_hash(owner),
                    epoch,
                    records: Vec::new(),
                },
                false,
                false,
            )
        }
        Err(()) => return RevokeOutcome::Failed,
    };
    // Keep the file (even when empty) so the epoch remains monotonic. Deleting
    // it would reset the counter and let a stale in-flight save commit again.
    // An existing store without a matching record is still an explicit barrier:
    // advance its epoch so old in-flight saves fail.
    if existed {
        let Some(epoch) = file.epoch.checked_add(1) else {
            return RevokeOutcome::Failed;
        };
        file.epoch = epoch;
    }
    #[cfg(test)]
    if FAIL_NEXT_REVOKE.with(|flag| flag.replace(false)) {
        return RevokeOutcome::Failed;
    }
    if save_at(&locked.dir, owner, &file, &|| true).is_err() {
        return RevokeOutcome::Failed;
    }
    if removed {
        let _ = revocation_channel().send(Revocation {
            owner,
            id: id.to_owned(),
        });
        RevokeOutcome::Removed
    } else {
        RevokeOutcome::NotFound
    }
}

#[allow(dead_code)]
fn revoke_plugin_in_outcome(config_root: &Path, owner: u64, plugin_name: &str) -> RevokeOutcome {
    if owner == 0 || !displayable(plugin_name) {
        return RevokeOutcome::Failed;
    }
    let Ok(_guard) = STORE_LOCK.lock() else {
        mark_owner_tainted(owner);
        return RevokeOutcome::Failed;
    };
    let outcome = revoke_plugin_in_outcome_locked(config_root, owner, plugin_name);
    match outcome {
        RevokeOutcome::Failed => mark_owner_tainted(owner),
        RevokeOutcome::Removed | RevokeOutcome::NotFound => clear_owner_taint(owner),
    }
    outcome
}

#[allow(dead_code)]
fn revoke_plugin_in_outcome_locked(config_root: &Path, owner: u64, plugin_name: &str) -> RevokeOutcome {
    let Ok(Some(locked)) = open_locked_dir(config_root, true, true) else {
        return RevokeOutcome::Failed;
    };
    let (mut file, removed_ids, existed) = match load_at(&locked.dir, owner) {
        Ok(Some(mut file)) => {
            let mut removed_ids = Vec::new();
            file.records.retain(|r| {
                if r.name == plugin_name {
                    removed_ids.push(r.id.clone());
                    false
                } else {
                    true
                }
            });
            (file, removed_ids, true)
        }
        Ok(None) => {
            let Some(epoch) = random_epoch() else {
                return RevokeOutcome::Failed;
            };
            (
                StoredFile {
                    format: FORMAT_VERSION,
                    owner_tag: owner_hash(owner),
                    epoch,
                    records: Vec::new(),
                },
                Vec::new(),
                false,
            )
        }
        Err(()) => return RevokeOutcome::Failed,
    };
    if existed {
        let Some(epoch) = file.epoch.checked_add(1) else {
            return RevokeOutcome::Failed;
        };
        file.epoch = epoch;
    }
    #[cfg(test)]
    if FAIL_NEXT_REVOKE.with(|flag| flag.replace(false)) {
        return RevokeOutcome::Failed;
    }
    if save_at(&locked.dir, owner, &file, &|| true).is_err() {
        return RevokeOutcome::Failed;
    }
    if !removed_ids.is_empty() {
        let channel = revocation_channel();
        for id in removed_ids {
            let _ = channel.send(Revocation { owner, id });
        }
        RevokeOutcome::Removed
    } else {
        RevokeOutcome::NotFound
    }
}

#[cfg(test)]
fn revoke_in(config_root: &Path, owner: u64, id: &str) -> bool {
    matches!(revoke_in_outcome(config_root, owner, id), RevokeOutcome::Removed)
}

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn valid_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn is_npu_plugin(name: &str) -> bool {
    super::loader::standard::HostSafetyPolicy::is_npu_plugin(name)
        || name.eq_ignore_ascii_case(NPU)
        || has_npu_token(name)
}

fn is_benign_npu_read_method(method: &str) -> bool {
    // These are explicitly known Vela update/status names. This exception
    // classifies the spelling, not permission. Vela update/status probes
    // can call external helpers and cannot use a session grant.
    matches!(method, "check_npu_update" | "npu_update_status" | "get_npu_update_status")
}

#[allow(dead_code)]
pub(super) fn is_forbidden_npu_method(method: &str) -> bool {
    if super::loader::standard::HostSafetyPolicy::reserved_npu_method(method) {
        return true;
    }
    if is_benign_npu_read_method(method) {
        return false;
    }
    has_npu_token(method) || method.eq_ignore_ascii_case("set_vela_service_enabled")
}

// Native inventory + the checked-in offline audit and arguments fixtures
// identify these exact argument-free reads. Armada's initial config also
// invokes host helpers not covered by the plugin fingerprint. It must remain
// a fresh per-call review unless the backend read boundary can be verified.
// get_panel_state has known side effects; check_updates may do network I/O.
// Never infer read access from a name prefix, a page claim, or the word "get".
const REVIEWED_SESSION_READS: &[(&str, &str, &[&str])] = &[
    ("Armada Control", "0.1.0", &[
        "get_initial_config", "get_installed_games", "get_compat_applied", "get_device_config",
        "get_controller_config", "get_profiles_config", "get_experimental_config",
        "get_about_config", "get_fans_state", "get_sleep_logs_status", "get_rgb",
    ]),
    ("Armada Store", "0.2.0", &["get_catalog", "get_status"]),
    ("Armada Emulation", "0.1.2", &["get_catalog", "get_status"]),
    // The status probes can invoke an external privileged helper, even
    // with refresh=false. Only settings can use this zero-argument grant.
    ("Vela", "0.25.1", &["get_settings"]),
    // Only manifest version and process status: the host substitutes the
    // boolean status getter for get_config. The original config and subscription
    // getters log unsanitized credential-bearing values *inside the plugin*.
    // A response filter in the host does not fix that backend logging.
    ("Decky Clash ARM64", "1.3.4", &["get_version","get_core_status","get_config"]),
];

/// Native UI may coalesce only already-classified Armada reviews from this
/// list. Never authorizes execution; typed requests use session_eligible and
/// the runtime checks owner, code and view again at dispatch.
pub(super) fn armada_tab_read(name: &str, version: Option<&str>, method: &str) -> bool {
    matches!(name, "Armada Control" | "Armada Store")
        && REVIEWED_SESSION_READS.iter().any(|&(n, v, reads)| {
            n == name && Some(v) == version && reads.contains(&method)
        })
}

/// Coarse lookup for the runtime only. This predicate alone never grants.
pub(super) fn is_read_poll_method(method: &str) -> bool {
    method == "update_state" || REVIEWED_SESSION_READS.iter().any(|(_, _, reads)| reads.contains(&method))
}

fn reviewed_session_read(scope: &Scope, method: &str, args: &[serde_json::Value]) -> bool {
    // Legacy empty kwargs are normalized by the host before this layer.
    // No variable poll argument is documented as irrelevant: do not discard
    // timestamps, paths, account/app ids, object keys, or unknown arguments.
    if scope.api_version != 1 { return false; }
    if scope.name == "Decky Clash ARM64" {
        return !scope.root && scope.version == "1.3.4"
            && ((matches!(method,"get_config"|"get_core_status") && args.is_empty())
                || (method == "get_version" && matches!(args,[val] if val.as_str() == Some("plugin"))));
    }
    if scope.name == "Vela" {
        if scope.root || scope.version != "0.25.1" { return false; }
        if method == "update_state" {
            // Empty/default and true take the backend's network-and-save branch.
            return matches!(args, [serde_json::Value::Bool(false)]);
        }
    }
    args.is_empty()
        && REVIEWED_SESSION_READS.iter().any(|&(name, version, reads)| {
            name == scope.name && version == scope.version && reads.contains(&method)
        })
}

// --- Wave 50: positive LSFG per-game method + argument contracts -------------
//
// The audit (Wave 49-B C1) found that the legacy `get_panel_state` getter is
// not a pure read and that the two per-game setters compose it internally.
// The default (non-strict) capability therefore never grants the getter as a
// Loader method: the runtime reads a host-built snapshot for exactly the
// current game. Only these exact shapes can ever produce a ticket, and only
// when the live Loader identity is the audited build below.

fn lsfg_positive_u32(value: &serde_json::Value) -> Option<u32> {
    let number = value.as_u64()?;
    u32::try_from(number).ok().filter(|id| *id != 0)
}

/// `get_panel_state([appid])`: exactly one positive u32. `0` ("follow the
/// running game") and every other shape stay on native confirmation.
pub(super) fn lsfg_panel_game_arg(args: &[serde_json::Value]) -> Option<u32> {
    let [id] = args else { return None; };
    lsfg_positive_u32(id)
}

/// `set_section_override(appid, "lsfg", true, view_appid)`: enabling only.
/// Both ids must be the same positive u32; disabling/reset stays reviewed.
pub(super) fn lsfg_section_override_game(args: &[serde_json::Value]) -> Option<u32> {
    let [id, section, enabled, view] = args else { return None; };
    let id = lsfg_positive_u32(id)?;
    let view = lsfg_positive_u32(view)?;
    (id == view && section.as_str() == Some("lsfg") && enabled == &serde_json::Value::Bool(true))
        .then_some(id)
}

/// `update_settings(appid, {"fg_enabled": bool}, false, "lsfg", view_appid)`.
/// One reviewed scalar field and no second key: no path, no batch patch, no
/// global apply, no other section and no differing view id.
pub(super) fn lsfg_update_settings_game(args: &[serde_json::Value]) -> Option<u32> {
    let [id, patch, global, section, view] = args else { return None; };
    let id = lsfg_positive_u32(id)?;
    let view = lsfg_positive_u32(view)?;
    if id != view || global != &serde_json::Value::Bool(false) || section.as_str() != Some("lsfg") {
        return None;
    }
    let patch = patch.as_object()?;
    if patch.len() != 1 {
        return None;
    }
    patch.get("fg_enabled")?.is_boolean().then_some(id)
}

// Require the production policy from the Wave 11 baseline; no permissive
// fallback may shadow a missing method during integration.
pub(super) fn audited_npu_write(name: &str, method: &str, args: &[serde_json::Value]) -> bool {
    use super::loader::standard::HostSafetyPolicy as Policy;
    matches!((name, method), ("Odin3 NPU Power", "set_npu_profile" | "set_vela_service_enabled")
        | ("Vela", "set_npu_power_mode"))
        && !Policy::has_forbidden_npu_path_arg(args)
        && Policy::is_audited_npu_write(name, method, &serde_json::Value::Array(args.to_vec()))
}

impl Scope {
    pub(super) fn session_eligible(&self, method: &str, args: &[serde_json::Value]) -> bool {
        use super::loader::standard::HostSafetyPolicy as Policy;
        // Armada Control 0.1.0 get_initial_config keeps is_non_readonly_getter=true
        // (so reusable/bindable remain false and no disk grant or silent read exists),
        // while allowing view-scoped session trust with strict response redaction.
        let armada_initial = self.name == "Armada Control"
            && self.version == "0.1.0"
            && self.api_version == 1
            && method == "get_initial_config"
            && args.is_empty();
        // The Armada companion setter forwards a PIN/resume-related screen-lock
        // change to its privileged backend. Never replay it as an ordinary read,
        // regardless of the value or a more permissive downstream classifier.
        self.api_version == 1 && !is_npu_plugin(&self.name)
            && method != "set_companion_locked" && reviewed_session_read(self, method, args)
            && !Policy::is_sensitive_method(method) && !Policy::reserved_npu_method(method)
            && !Policy::has_forbidden_npu_path_arg(args)
            && (armada_initial || !Policy::is_non_readonly_getter(&self.name, method))
            && (armada_initial
                || Policy::is_session_trust_eligible(&self.name, method, &serde_json::Value::Array(args.to_vec())))
    }

    fn local_policy_eligible(&self, owner: u64, plugin: &Plugin, method: &str, args: &[serde_json::Value]) -> bool {
        use super::loader::standard::HostSafetyPolicy as Policy;
        // Do not turn existing explicit session exceptions into default
        // scope: unresolved helper provenance or backend logging is stricter.
        matches!(method, "get_catalog" | "get_status" | "get_rgb" | "get_fans_state"
            | "get_core_status" | "get_version")
            && plugin.status == Status::Loaded
            && plugin.loaded_version.as_deref() == Some(self.version.as_str())
            && self.matches_binding(owner, plugin, &self.code)
            && !Policy::is_non_readonly_getter(&self.name, method)
            && self.session_eligible(method, args)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn local_read_permit(
        &self, owner: u64, plugin: &Plugin, bundle: Arc<Bundle>, epoch: Option<u64>,
        generation: Arc<AtomicU64>, expected_generation: u64, until: Instant,
        method: &str, args: &[serde_json::Value],
    ) -> Option<LocalReadPermit> {
        self.local_policy_eligible(owner, plugin, method, args).then(|| LocalReadPermit {
            scope: self.clone(), bundle, epoch, generation, expected_generation, until,
            method: method.to_owned(), args: args.to_vec(),
        })
    }

    /// Intersect the live Loader inventory with one compiled capability entry.
    /// This is the default (non-strict) consent policy only: strict mode never
    /// mints action permits because `policy_epoch` is withheld by the runtime.
    fn local_action_eligible(
        &self, owner: u64, plugin: &Plugin, method: &str, args: &[serde_json::Value],
    ) -> bool {
        use super::loader::standard::HostSafetyPolicy as Policy;
        use crate::bigpicture::system::process_guard::{ProcessContext, is_protected_termination_rpc};
        let Some(capability) = LOCAL_ACTION_CAPABILITIES.iter().find(|c| {
            c.name == self.name && c.version == self.version
                && c.api_version == self.api_version && c.root == self.root
        }) else {
            return false;
        };
        if owner == 0 || self.owner != owner || self.preview_blocked() || is_owner_tainted(owner) {
            return false;
        }
        if plugin.status != Status::Loaded
            || plugin.loaded_version.as_deref() != Some(self.version.as_str())
            || !self.matches_binding(owner, plugin, &self.code)
        {
            return false;
        }
        // Typed NPU control (Vela's set_npu_power_mode) stays on the separate
        // per-request native power review; no action permit is minted for it.
        if !Policy::valid_method_name(method)
            || is_forbidden_npu_method(method)
            || is_benign_npu_read_method(method)
            || capability.per_request_only.contains(&method)
        {
            return false;
        }
        if Policy::has_forbidden_npu_path_arg(args)
            || super::redaction::is_outbound_report_method(method)
            || super::redaction::is_update_or_upgrade_method(method)
            || is_protected_termination_rpc(method, args, &ProcessContext::current(None)).is_some()
        {
            return false;
        }
        super::loader::standard::format_reviewable_args(args).is_some()
    }

    /// Exact live identity for the audited LSFG build. The compiled pin, the
    /// owning account, the Loader's Loaded snapshot (name, version, loaded
    /// version, API, root, active status) and the verified content
    /// fingerprint must all agree. A historical install record is not proof.
    fn lsfg_identity_eligible(&self, owner: u64, plugin: &Plugin) -> bool {
        self.name == LSFG_PLUGIN
            && self.version == LSFG_VERSION
            && self.api_version == 1
            && self.root
            && owner != 0
            && self.owner == owner
            && !self.preview_blocked()
            && !is_owner_tainted(owner)
            && plugin.name == LSFG_PLUGIN
            && plugin.version.as_deref() == Some(LSFG_VERSION)
            && plugin.loaded_version.as_deref() == Some(LSFG_VERSION)
            && plugin.api_version == Some(1)
            && plugin.root
            && plugin.status == Status::Loaded
            && self.matches_binding(owner, plugin, &self.code)
    }

    /// The only two LSFG methods that may receive a Loader action ticket in
    /// the default consent mode. `get_panel_state` is handled by the host
    /// snapshot below and never reaches the side-effectful plugin getter.
    fn lsfg_local_action_eligible(
        &self, owner: u64, plugin: &Plugin, method: &str,
        args: &[serde_json::Value], game: Option<u32>,
    ) -> bool {
        use super::loader::standard::HostSafetyPolicy as Policy;
        use crate::bigpicture::system::process_guard::{ProcessContext, is_protected_termination_rpc};
        let Some(game) = game else { return false; };
        if !self.lsfg_identity_eligible(owner, plugin) {
            return false;
        }
        if !Policy::valid_method_name(method)
            || is_forbidden_npu_method(method)
            || is_benign_npu_read_method(method)
            || Policy::has_forbidden_npu_path_arg(args)
            || super::redaction::is_outbound_report_method(method)
            || super::redaction::is_update_or_upgrade_method(method)
            || is_protected_termination_rpc(method, args, &ProcessContext::current(None)).is_some()
            || super::loader::standard::format_reviewable_args(args).is_none()
        {
            return false;
        }
        match method {
            "set_section_override" => lsfg_section_override_game(args) == Some(game),
            "update_settings" => lsfg_update_settings_game(args) == Some(game),
            _ => false,
        }
    }

    /// `get_panel_state(id)` may only be served by the host's side-effect-free
    /// snapshot for the host-confirmed active game. It is never minted as a
    /// Loader ticket and it does not inherit any other method.
    pub(super) fn lsfg_panel_snapshot_eligible(
        &self, owner: u64, plugin: &Plugin, args: &[serde_json::Value], game: Option<u32>,
    ) -> bool {
        let Some(game) = game else { return false; };
        self.lsfg_identity_eligible(owner, plugin)
            && lsfg_panel_game_arg(args) == Some(game)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn local_action_permit(
        &self, owner: u64, plugin: &Plugin, bundle: Arc<Bundle>, epoch: Option<u64>,
        generation: Arc<AtomicU64>, expected_generation: u64, context_generation: u64,
        running_appid: Option<u64>, viewed_appid: Option<u64>, until: Instant,
        method: &str, args: &[serde_json::Value],
    ) -> Option<LocalActionPermit> {
        let eligible = if self.name == LSFG_PLUGIN {
            // Both ids are the host-confirmed current game: the running and
            // viewed ids must agree when both are present, and 0 is never a
            // capability target.
            let game = match (running_appid, viewed_appid) {
                (Some(a), Some(b)) if a != b => None,
                (a, b) => a.or(b).and_then(|id| u32::try_from(id).ok()).filter(|id| *id != 0),
            };
            self.lsfg_local_action_eligible(owner, plugin, method, args, game)
        } else {
            self.local_action_eligible(owner, plugin, method, args)
        };
        eligible.then(|| LocalActionPermit {
            scope: self.clone(), bundle, epoch, generation, expected_generation,
            context_generation, running_appid, viewed_appid, until,
            method: method.to_owned(), args: args.to_vec(), consumed: AtomicBool::new(false),
        })
    }
}

/// An explicit view grant and an exact-method grant are separate. Neither
/// is seeded by Allow once or saved to disk. The runtime intersects the former
/// with the reviewed method/argument policy both at review and at dispatch.
#[derive(Default)]
pub(super) struct SessionGrants {
    ids: BTreeSet<String>,
    // Preserve the public read-only API while invalidating on any failed
    // recheck. The runtime owns one SessionGrants per open view.
    plugin_session: Mutex<Option<Scope>>,
}

impl SessionGrants {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn plugin_session_binding(scope: &Scope, plugin: &Plugin, code: &str, api_version: u32) -> bool {
        !scope.preview_blocked() && !is_owner_tainted(scope.owner)
            && scope.api_version == api_version && api_version == 1
            && !(scope.name == "Vela" && scope.root)
            && REVIEWED_SESSION_READS.iter().any(|&(name, version, _)| name == scope.name && version == scope.version)
            && plugin.status == Status::Loaded && plugin.loaded_version.as_deref() == Some(scope.version.as_str())
            && scope.matches_binding(scope.owner, plugin, code)
    }

    pub(super) fn approve_plugin_session(&mut self, scope: &Scope, plugin: &Plugin, code: &str, api_version: u32) -> bool {
        let Ok(active) = self.plugin_session.get_mut() else { return false; };
        *active = None;
        if !Self::plugin_session_binding(scope, plugin, code, api_version) { return false; }
        *active = Some(scope.clone());
        true
    }

    pub(super) fn is_plugin_session_trusted(&self, scope: &Scope, plugin: &Plugin, code: &str, api_version: u32) -> bool {
        let Ok(mut active) = self.plugin_session.lock() else { return false; };
        let Some(approved) = active.as_ref() else { return false; };
        if Self::plugin_session_binding(scope, plugin, code, api_version)
            && approved.matches_binding(scope.owner, plugin, code)
        {
            true
        } else {
            // A failed live check is terminal for this approval. Restoring an
            // old account, version or fingerprint is not a new consent action.
            *active = None;
            false
        }
    }

    fn verified_id(
        scope: &Scope, owner: u64, plugin: &Plugin, code: &str,
        method: &str, args: &[serde_json::Value],
    ) -> Option<String> {
        if !scope.session_eligible(method, args)
            || scope.preview_blocked() || is_owner_tainted(owner)
            || plugin.status != Status::Loaded
            || plugin.loaded_version.as_deref() != Some(scope.version.as_str())
            || !scope.matches_binding(owner, plugin, code)
        {
            return None;
        }
        scope.record_id(method, args)
    }

    /// Invoke only for the native, explicitly selected session-trust action.
    pub(super) fn approve_read_poll(
        &mut self, scope: &Scope, owner: u64, plugin: &Plugin, code: &str,
        method: &str, args: &[serde_json::Value],
    ) -> bool {
        let Some(id) = Self::verified_id(scope, owner, plugin, code, method, args) else {
            return false;
        };
        self.ids.contains(&id) || (self.ids.len() < MAX_SESSION_RECORDS && self.ids.insert(id))
    }

    pub(super) fn allowed_verified(
        &self, scope: &Scope, owner: u64, plugin: &Plugin, code: &str,
        method: &str, args: &[serde_json::Value],
    ) -> bool {
        Self::verified_id(scope, owner, plugin, code, method, args)
            .is_some_and(|id| self.ids.contains(&id))
    }

    pub(super) fn revoke_method(&mut self, scope: &Scope, method: &str, args: &[serde_json::Value]) -> bool {
        scope.record_id(method, args).is_some_and(|id| self.ids.remove(&id))
    }

    pub(super) fn clear(&mut self) {
        *self.plugin_session.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.ids.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }
}

// Only the exact method accepted by the Loader session may be bound: an ASCII
// identifier with no wildcard, no NPU control and no Unicode confusables.
fn valid_method(method: &str) -> bool {
    let bytes = method.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.len() <= 96
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && !is_forbidden_npu_method(method)
        && !super::redaction::is_outbound_report_method(method)
        && !super::redaction::is_update_or_upgrade_method(method)
}

// Reject identifiers that could address the read-only NPU plugin or its
// power/profile controls: case-insensitive `npu` at token boundaries (start/end
// of string, non-alphabetic separator, or camelCase boundary) and camelCase
// `Npu`, while allowing ordinary words such as `input`/`inputs`, `unpublish`,
// and `runPublic`.
fn has_npu_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    for i in 0..=bytes.len() - 3 {
        if !bytes[i..i + 3].eq_ignore_ascii_case(b"npu") {
            continue;
        }
        let starts_token = i == 0
            || !bytes[i - 1].is_ascii_alphabetic()
            || (bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase())
            || (bytes[i] == b'N' && bytes[i + 1] == b'p' && bytes[i + 2] == b'u');
        let ends_token = i + 3 == bytes.len()
            || !bytes[i + 3].is_ascii_alphabetic()
            || (bytes[i + 3].is_ascii_uppercase() && bytes[i + 2].is_ascii_lowercase());
        if starts_token || ends_token {
            return true;
        }
    }
    false
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn owner_hash(owner: u64) -> String {
    let mut h = Sha256::new();
    h.update(OWNER_DOMAIN);
    h.update(owner.to_le_bytes());
    hex_lower(&h.finalize())
}

fn owner_file_cstr(owner: u64) -> Result<CString, ()> {
    CString::new(format!("{}.json", owner_hash(owner))).map_err(|_| ())
}

fn hash_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn feed_bytes(h: &mut Sha256, bytes: &[u8], budget: &mut usize) -> bool {
    if bytes.len() > *budget {
        return false;
    }
    *budget -= bytes.len();
    h.update(bytes);
    true
}

fn feed_json(h: &mut Sha256, val: &serde_json::Value, depth: usize, budget: &mut usize) -> bool {
    if depth > MAX_JSON_DEPTH {
        return false;
    }
    match val {
        serde_json::Value::Null => feed_bytes(h, b"N", budget),
        serde_json::Value::Bool(b) => feed_bytes(h, if *b { b"T" } else { b"F" }, budget),
        serde_json::Value::Number(n) => {
            let raw = n.to_string();
            let text = if raw == "-0.0" { "0.0" } else { raw.as_str() };
            feed_bytes(h, b"#", budget)
                && feed_bytes(h, &(text.len() as u64).to_le_bytes(), budget)
                && feed_bytes(h, text.as_bytes(), budget)
        }
        serde_json::Value::String(s) => {
            feed_bytes(h, b"S", budget)
                && feed_bytes(h, &(s.len() as u64).to_le_bytes(), budget)
                && feed_bytes(h, s.as_bytes(), budget)
        }
        serde_json::Value::Array(items) => {
            if !feed_bytes(h, b"[", budget) || !feed_bytes(h, &(items.len() as u64).to_le_bytes(), budget) {
                return false;
            }
            items.iter().all(|item| feed_json(h, item, depth + 1, budget))
        }
        serde_json::Value::Object(map) => {
            if !feed_bytes(h, b"{", budget) || !feed_bytes(h, &(map.len() as u64).to_le_bytes(), budget) {
                return false;
            }
            let mut entries: Vec<(&str, &serde_json::Value)> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
            entries.into_iter().all(|(k, v)| {
                feed_bytes(h, &(k.len() as u64).to_le_bytes(), budget)
                    && feed_bytes(h, k.as_bytes(), budget)
                    && feed_json(h, v, depth + 1, budget)
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_record_id(
    owner: u64,
    name: &str,
    version: &str,
    api_version: u32,
    root: bool,
    code: &str,
    method: &str,
    args: &[serde_json::Value],
) -> Option<String> {
    let mut h = Sha256::new();
    h.update(RECORD_DOMAIN);
    h.update(owner.to_le_bytes());
    hash_str(&mut h, name);
    hash_str(&mut h, version);
    h.update(api_version.to_le_bytes());
    h.update([u8::from(root)]);
    hash_str(&mut h, code);
    hash_str(&mut h, method);
    h.update((args.len() as u64).to_le_bytes());
    let mut budget = MAX_ARGS_BYTES;
    for arg in args {
        if !feed_json(&mut h, arg, 0, &mut budget) {
            return None;
        }
    }
    Some(hex_lower(&h.finalize()))
}

struct LockedDir {
    _root: OwnedFd,
    dir: OwnedFd,
}

impl Drop for LockedDir {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.dir.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn current_uid() -> libc::uid_t {
    unsafe { libc::geteuid() }
}

fn last_errno() -> Option<i32> {
    io::Error::last_os_error().raw_os_error()
}

fn fstat_fd(fd: &OwnedFd) -> Result<libc::stat, ()> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return Err(());
    }
    Ok(unsafe { st.assume_init() })
}

fn fstatat_nofollow(dir: &OwnedFd, name: &CStr) -> Result<libc::stat, Option<i32>> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(last_errno());
    }
    Ok(unsafe { st.assume_init() })
}

fn is_private_dir(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR && st.st_uid == current_uid() && (st.st_mode & 0o077) == 0
}

fn is_private_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && st.st_uid == current_uid()
        && (st.st_mode & 0o077) == 0
        && st.st_nlink == 1
        && st.st_size >= 0
        && (st.st_size as u64) <= MAX_FILE_BYTES
}

fn open_private_dir(path: &Path) -> Result<Option<OwnedFd>, ()> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| ())?;
    let raw = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return if last_errno() == Some(libc::ENOENT) { Ok(None) } else { Err(()) };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_dir(&st) {
        return Err(());
    }
    Ok(Some(fd))
}

fn open_private_subdir(parent: &OwnedFd, name: &CStr) -> Result<Option<(OwnedFd, libc::stat)>, ()> {
    let raw = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return if last_errno() == Some(libc::ENOENT) { Ok(None) } else { Err(()) };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_dir(&st) {
        return Err(());
    }
    Ok(Some((fd, st)))
}

fn ensure_private_root(root: &Path) -> Result<OwnedFd, ()> {
    if let Some(fd) = open_private_dir(root)? {
        return Ok(fd);
    }
    if let Some(parent) = root.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|_| ())?;
    }
    match DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return Err(()),
    }
    open_private_dir(root)?.ok_or(())
}

fn flock_fd(fd: &OwnedFd, exclusive: bool) -> Result<(), ()> {
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    loop {
        if unsafe { libc::flock(fd.as_raw_fd(), op) } == 0 {
            return Ok(());
        }
        if last_errno() != Some(libc::EINTR) {
            return Err(());
        }
    }
}

fn open_locked_dir(config_root: &Path, create: bool, exclusive: bool) -> Result<Option<LockedDir>, ()> {
    let root_fd = if create {
        ensure_private_root(config_root)?
    } else {
        let Some(fd) = open_private_dir(config_root)? else {
            return Ok(None);
        };
        fd
    };
    if create {
        let rc = unsafe { libc::mkdirat(root_fd.as_raw_fd(), GRANTS_DIR.as_ptr(), 0o700) };
        if rc != 0 && last_errno() != Some(libc::EEXIST) {
            return Err(());
        }
    }
    let Some((dir_fd, opened)) = open_private_subdir(&root_fd, GRANTS_DIR)? else {
        return Ok(None);
    };
    flock_fd(&dir_fd, exclusive)?;
    let locked = LockedDir {
        _root: root_fd,
        dir: dir_fd,
    };
    // Re-verify both descriptors and the directory identity under the lock. A
    // name swapped while we waited for the lock must not redirect the store.
    let root_st = fstat_fd(&locked._root)?;
    let live_st = fstat_fd(&locked.dir)?;
    let entry_st = fstatat_nofollow(&locked._root, GRANTS_DIR).map_err(|_| ())?;
    if !is_private_dir(&root_st)
        || !is_private_dir(&live_st)
        || !is_private_dir(&entry_st)
        || live_st.st_nlink == 0
        || live_st.st_dev != opened.st_dev
        || live_st.st_ino != opened.st_ino
        || live_st.st_dev != entry_st.st_dev
        || live_st.st_ino != entry_st.st_ino
    {
        return Err(());
    }
    Ok(Some(locked))
}

fn validate_file(file: &StoredFile, owner: u64) -> Result<(), ()> {
    if file.format != FORMAT_VERSION
        || !ct_eq(&file.owner_tag, &owner_hash(owner))
        || file.records.len() > MAX_RECORDS
    {
        return Err(());
    }
    let mut ids = HashSet::with_capacity(file.records.len());
    for r in &file.records {
        if !valid_hex64(&r.id)
            || !ids.insert(r.id.as_str())
            || !displayable(&r.name)
            || is_npu_plugin(&r.name)
            || !valid_hex64(&r.code)
            || !valid_method(&r.method)
            || !displayable(&r.version)
            || !matches!(r.api_version, 0..=3)
        {
            return Err(());
        }
    }
    Ok(())
}

fn load_at(dir: &OwnedFd, owner: u64) -> Result<Option<StoredFile>, ()> {
    let name = owner_file_cstr(owner)?;
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return if last_errno() == Some(libc::ENOENT) { Ok(None) } else { Err(()) };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_file(&st) {
        return Err(());
    }
    let file = fs::File::from(fd);
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut data).map_err(|_| ())?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(());
    }
    let parsed: StoredFile = serde_json::from_slice(&data).map_err(|_| ())?;
    validate_file(&parsed, owner)?;
    Ok(Some(parsed))
}

fn unlink_at(dir: &OwnedFd, name: &CStr) {
    unsafe {
        libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
    }
}

fn save_at(dir: &OwnedFd, owner: u64, file: &StoredFile, valid: &impl Fn() -> bool) -> Result<(), ()> {
    validate_file(file, owner)?;
    let bytes = serde_json::to_vec(file).map_err(|_| ())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(());
    }
    let target = owner_file_cstr(owner)?;
    match fstatat_nofollow(dir, &target) {
        Ok(st) if is_private_file(&st) => {}
        Err(Some(libc::ENOENT)) => {}
        _ => return Err(()),
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = CString::new(format!(".tmp-{}-{seq}.json", std::process::id())).map_err(|_| ())?;
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw < 0 {
        return Err(());
    }
    let mut handle = fs::File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    if handle.write_all(&bytes).is_err() || handle.sync_all().is_err() {
        drop(handle);
        unlink_at(dir, &tmp);
        return Err(());
    }
    drop(handle);
    // Last revocation / expiry check before the record becomes visible. The
    // exclusive directory lock is still held, so no revoke can interleave here.
    if !valid() {
        unlink_at(dir, &tmp);
        return Err(());
    }
    if unsafe { libc::renameat(dir.as_raw_fd(), tmp.as_ptr(), dir.as_raw_fd(), target.as_ptr()) } != 0 {
        unlink_at(dir, &tmp);
        return Err(());
    }
    // Best-effort directory durability; the record itself was already fsynced.
    let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::sync::atomic::AtomicUsize;

    fn code_a() -> String {
        "a".repeat(64)
    }

    fn code_b() -> String {
        "b".repeat(64)
    }

    fn plugin(name: &str, version: Option<&str>, root: bool) -> Plugin {
        Plugin {
            name: name.into(),
            version: version.map(String::from),
            api_version: Some(1),
            root,
            status: Status::Loaded,
            loaded_version: version.map(String::from),
        }
    }

    fn scope_at(config_root: &Path, owner: u64, p: &Plugin, code: &str) -> Scope {
        scope_in(config_root.to_path_buf(), owner, p, code, false).unwrap()
    }

    fn owner_path(config_root: &Path, owner: u64) -> PathBuf {
        config_root.join("decky-grants").join(format!("{}.json", owner_hash(owner)))
    }

    #[test]
    fn local_consent_setting_is_native_default_off_and_invalid_values_are_strict() {
        use std::ffi::OsStr;
        assert!(ConsentMode::default().policy_reads());
        assert!(ConsentMode::from_setting(None).policy_reads());
        assert!(ConsentMode::from_setting(Some(OsStr::new("0"))).policy_reads());
        assert!(ConsentMode::from_setting(Some(OsStr::new("false"))).policy_reads());
        assert!(!(ConsentMode { strict_consent: true }).policy_reads());
        assert!(!ConsentMode::from_setting(Some(OsStr::new("1"))).policy_reads());
        assert!(!ConsentMode::from_setting(Some(OsStr::new("invalid"))).policy_reads());
    }

    #[test]
    fn local_policy_reads_are_exact_for_loaded_owned_known_plugins_only() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = 76561198012345678;
        for (name, version, method, root, args) in [
            ("Armada Control", "0.1.0", "get_fans_state", true, vec![]),
            ("Armada Store", "0.2.0", "get_catalog", true, vec![]),
            ("Armada Emulation", "0.1.2", "get_status", false, vec![]),
            ("Decky Clash ARM64", "1.3.4", "get_version", false, vec![json!("plugin")]),
        ] {
            let plugin = plugin(name, Some(version), root);
            let scope = scope_at(tmp.path(), owner, &plugin, &code_a());
            assert!(scope.local_policy_eligible(owner, &plugin, method, &args));
            assert!(!scope.local_policy_eligible(owner + 1, &plugin, method, &args));
            assert!(!scope.local_policy_eligible(owner, &plugin, method, &[json!(false)]));
            for status in [Status::Unknown, Status::Missing, Status::Disabled] {
                let invalid = Plugin { status, ..plugin.clone() };
                assert!(!scope.local_policy_eligible(owner, &invalid, method, &args));
            }
            let invalid = Plugin { loaded_version: Some("9.9.9".into()), ..plugin.clone() };
            assert!(!scope.local_policy_eligible(owner, &invalid, method, &args));
            let legacy = Plugin { api_version: Some(0), ..plugin.clone() };
            assert!(!scope.local_policy_eligible(owner, &legacy, method, &args));
        }

        for (name, version, method) in [
            ("Unknown", "1.0.0", "get_status"),
            ("Armada Control", "0.1.0", "get_initial_config"),
            ("Armada Control", "0.1.0", "set_companion_locked"),
            ("Armada Store", "0.2.0", "set_npu_profile"),
            ("Vela", "0.25.1", "get_settings"),
            ("Decky Clash ARM64", "1.3.4", "get_config"),
        ] {
            let plugin = plugin(name, Some(version), false);
            let scope = scope_at(tmp.path(), owner, &plugin, &code_a());
            assert!(!scope.local_policy_eligible(owner, &plugin, method, &[]));
        }
    }

    #[test]
    fn local_policy_epoch_distinguishes_verified_absence_and_revocation_without_creating_records() {
        let tmp = tempfile::tempdir().unwrap();
        // tempfile::tempdir() inherits the default (often 0755) directory mode,
        // and the grant store correctly refuses a non-private config root.
        // Use a child that epoch() creates with 0700, as the other grants tests do.
        let root = tmp.path().join("config");
        let owner = 76561198022224444;
        let p = plugin("Armada Store", Some("0.2.0"), false);
        let s = scope_at(&root, owner, &p, &code_a());
        let path = owner_path(&root, owner);
        assert_eq!(s.policy_epoch(), Some(None));
        assert!(!path.exists());
        let epoch = s.epoch().unwrap();
        assert_eq!(s.policy_epoch(), Some(Some(epoch)));
        assert!(s.remember("get_catalog", &[], epoch, || true).is_ok());
        let entries = list_in(&root, owner).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(revoke_in_outcome(&root, owner, &entries[0].id), RevokeOutcome::Removed);
        assert_ne!(s.policy_epoch(), Some(Some(epoch)));
    }

    #[test]
    fn owner_isolation_and_no_raw_owner_or_plaintext_args_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("PowerTools", Some("1.2.3"), false);
        let owner_a = 76561198012345678u64;
        let owner_b = 76561198099999999u64;

        assert!(scope_in(root.clone(), 0, &p, &code_a(), false).is_none());
        assert!(list_in(&root, 0).is_none());
        assert!(!revoke_in(&root, 0, &code_a()));

        let sa = scope_at(&root, owner_a, &p, &code_a());
        let sb = scope_at(&root, owner_b, &p, &code_a());
        let secret = "secret-arg-payload-xyz";
        let args = [json!({"token": secret, "watts": 15})];

        assert!(!sa.allowed("set_tdp", &args));
        let basis_a = sa.epoch().unwrap();
        assert_ne!(basis_a, 0);
        assert_eq!(sa.remember("set_tdp", &args, basis_a, || true), Ok(Saved::Added));
        assert_eq!(sa.remember("set_tdp", &args, basis_a, || true), Ok(Saved::Existing));
        assert!(sa.allowed("set_tdp", &args));
        assert!(!sb.allowed("set_tdp", &args));
        assert_eq!(list_in(&root, owner_a).unwrap().len(), 1);
        assert!(list_in(&root, owner_b).unwrap().is_empty());

        let grants_dir = root.join("decky-grants");
        let path = owner_path(&root, owner_a);
        let file_name = path.file_name().unwrap().to_str().unwrap();
        assert!(!file_name.contains(&owner_a.to_string()));
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&owner_a.to_string()));
        assert!(!raw.contains(secret));
        assert_eq!(fs::symlink_metadata(&root).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::symlink_metadata(&grants_dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn arguments_boundaries_wildcards_and_npu_are_strictly_enforced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("Controls", Some("1.0"), false);
        let s = scope_at(&root, 42, &p, &code_a());
        let basis = s.epoch().unwrap();

        assert_eq!(
            s.remember("set_input_mode", &[json!("a"), json!("b")], basis, || true),
            Ok(Saved::Added)
        );
        assert!(s.allowed("set_input_mode", &[json!("a"), json!("b")]));
        assert!(!s.allowed("set_input_mode", &[json!("ab")]));
        assert!(!s.allowed("set_input_mode", &[json!("a")]));
        assert!(!s.allowed("set_input_mode", &[]));

        assert_eq!(
            s.remember("set_profile", &[json!({"b": 2, "a": 1})], basis, || true),
            Ok(Saved::Added)
        );
        assert!(s.allowed("set_profile", &[json!({"a": 1, "b": 2})]));
        assert!(!s.allowed("set_profile", &[json!({"a": "1", "b": 2})]));

        // A literal "*" argument is exact data, never a wildcard pattern.
        assert_eq!(s.remember("set_pattern", &[json!("*")], basis, || true), Ok(Saved::Added));
        assert!(s.allowed("set_pattern", &[json!("*")]));
        assert!(!s.allowed("set_pattern", &[json!("night")]));

        for bad in [
            "*",
            "set_*",
            "get?",
            "npu",
            "set_npu_clock",
            "setNpuMode",
            "setNPUClock",
            "npu0_power",
            "set_npu_power_mode",
            "npuclock",
            "npu2clock",
            "NPUlight",
            "set_npuclock",
            "set_inputnpu",
            " bad",
            "bad\u{202e}x",
        ] {
            assert_eq!(s.remember(bad, &[json!(1)], basis, || true), Err(RememberError::Failed), "{bad}");
            assert!(!s.allowed(bad, &[json!(1)]), "{bad}");
        }

        // Over-deep or oversized arguments cannot be bound at all.
        let mut nested = json!(0);
        for _ in 0..40 {
            nested = json!([nested]);
        }
        assert_eq!(s.remember("set_deep", &[nested.clone()], basis, || true), Err(RememberError::Failed));
        assert!(!s.allowed("set_deep", &[nested]));
        let huge = "x".repeat(70 * 1024);
        assert_eq!(s.remember("set_huge", &[json!(huge)], basis, || true), Err(RememberError::Failed));
    }

    #[test]
    fn root_version_code_and_label_filters_prevent_privilege_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");

        assert!(scope_in(root.clone(), 7, &plugin("Bad\u{202e}Name", Some("1.0"), false), &code_a(), false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("NPU Control", Some("1.0"), false), &code_a(), false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("Odin3 NPU Power", Some("0.1.1"), false), &code_a(), false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("InputPlumber", Some("1.0"), false), &code_a(), false).is_some());
        assert!(scope_in(root.clone(), 7, &plugin("Good", Some("1.0"), false), "not-a-hash", false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("Good", Some("1.0"), false), &"A".repeat(64), false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("NoVersion", None, false), &code_a(), false).is_none());
        assert!(scope_in(root.clone(), 7, &plugin("RootNoVer", None, true), &code_a(), false).is_none());

        let mut extra = plugin("Good", Some("1.0"), false);
        extra.version = Some("1.0 ".into());
        assert!(scope_in(root.clone(), 7, &extra, &code_a(), false).is_none());

        let mut disabled = plugin("Good", Some("1.0"), false);
        disabled.status = Status::Disabled;
        assert!(scope_in(root.clone(), 7, &disabled, &code_a(), false).is_none());
        disabled.status = Status::Missing;
        assert!(scope_in(root.clone(), 7, &disabled, &code_a(), false).is_none());

        let mut mismatch = plugin("Good", Some("1.1"), false);
        mismatch.loaded_version = Some("1.0".into());
        assert!(scope_in(root.clone(), 7, &mismatch, &code_a(), false).is_none());

        let mut future_api = plugin("Good", Some("1.0"), false);
        future_api.api_version = Some(4);
        assert!(scope_in(root.clone(), 7, &future_api, &code_a(), false).is_none());

        // Supported API versions persist and revoke grants cleanly while isolating by api_version.
        for api_ver in [0u32, 1, 2, 3] {
            let mut p_ver = plugin("UniversalApi", Some("1.0"), false);
            p_ver.api_version = Some(api_ver);
            let sc = scope_in(root.clone(), 7, &p_ver, &code_a(), false)
                .expect("supported API version");
            let basis = sc.epoch().unwrap();
            assert_eq!(sc.remember("apply_mode", &[json!(api_ver)], basis, || true), Ok(Saved::Added));
            assert!(sc.allowed("apply_mode", &[json!(api_ver)]));
            assert_eq!(
                sc.revoke_method_outcome("apply_mode", &[json!(api_ver)]),
                RevokeOutcome::Removed
            );
            assert!(!sc.allowed("apply_mode", &[json!(api_ver)]));
        }

        let v1_user = plugin("Tuner", Some("1.0"), false);
        let s1 = scope_at(&root, 7, &v1_user, &code_a());
        let basis = s1.epoch().unwrap();
        assert_eq!(s1.remember("set_tdp", &[json!(15)], basis, || true), Ok(Saved::Added));

        // Updating only the host API version never upgrades an earlier permission.
        let mut v3_api = v1_user.clone();
        v3_api.api_version = Some(3);
        let s3 = scope_at(&root, 7, &v3_api, &code_a());
        assert!(!s3.allowed("set_tdp", &[json!(15)]));
        // Same method/args, but a different root flag, version, code, owner or
        // plugin identity must not reuse the saved permission.
        let v1_root = scope_at(&root, 7, &plugin("Tuner", Some("1.0"), true), &code_a());
        assert!(!v1_root.allowed("set_tdp", &[json!(15)]));
        let v2_user = scope_at(&root, 7, &plugin("Tuner", Some("2.0"), false), &code_a());
        assert!(!v2_user.allowed("set_tdp", &[json!(15)]));
        let s_code2 = scope_at(&root, 7, &v1_user, &code_b());
        assert!(!s_code2.allowed("set_tdp", &[json!(15)]));
        let other_owner = scope_at(&root, 8, &v1_user, &code_a());
        assert!(!other_owner.allowed("set_tdp", &[json!(15)]));
        let other_plugin = scope_at(&root, 7, &plugin("Other", Some("1.0"), false), &code_a());
        assert!(!other_plugin.allowed("set_tdp", &[json!(15)]));
        // Different method and different arguments bind separately.
        assert!(!s1.allowed("set_fan", &[json!(15)]));
        assert!(!s1.allowed("set_tdp", &[json!(16)]));

        // Unreviewed root writes stay one-shot, even after an explicit request
        // to remember. A separate audited read may be stored under its own key.
        let root_p = plugin("Armada Control", Some("0.1.0"), true);
        let s_root = scope_at(&root, 7, &root_p, &code_a());
        let root_basis = s_root.epoch().unwrap();
        assert_eq!(s_root.remember("set_fan", &[json!(50)], root_basis, || true), Err(RememberError::Failed));
        assert!(!s_root.allowed("set_fan", &[json!(50)]));
        assert_eq!(s_root.remember("get_fans_state", &[], root_basis, || true), Ok(Saved::Added));
        let entry = list_in(&root, 7)
            .unwrap()
            .into_iter()
            .find(|e| e.method == "get_fans_state")
            .expect("root read record listed");
        assert!(entry.root);
        assert_eq!(entry.version, "0.1.0");
    }

    #[test]
    fn cancelled_or_expired_remember_never_commits_or_wipes_existing_grants() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let s = scope_at(&root, 99, &p, &code_a());
        let basis = s.epoch().unwrap();

        assert_eq!(s.remember("set_fan", &[json!(50)], basis, || true), Ok(Saved::Added));

        // Rejected immediately after the lock is acquired.
        assert_eq!(s.remember("set_fan", &[json!(60)], basis, || false), Err(RememberError::Failed));
        assert!(!s.allowed("set_fan", &[json!(60)]));
        assert!(s.allowed("set_fan", &[json!(50)]));

        // Passes the after-lock check, then expires directly before the atomic
        // rename: nothing is committed and the existing grant is untouched.
        let calls = AtomicUsize::new(0);
        assert_eq!(
            s.remember("set_fan", &[json!(70)], basis, || calls.fetch_add(1, Ordering::Relaxed) == 0),
            Err(RememberError::Failed)
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(!s.allowed("set_fan", &[json!(70)]));
        assert!(s.allowed("set_fan", &[json!(50)]));
        assert_eq!(list_in(&root, 99).unwrap().len(), 1);
        let leftover: Vec<_> = fs::read_dir(root.join("decky-grants"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftover.is_empty());
    }

    #[test]
    fn stale_save_after_revoke_cannot_resurrect_permission() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let s = scope_at(&root, 99, &p, &code_a());
        let old_basis = s.epoch().unwrap();

        assert_eq!(s.remember("set_fan", &[json!(50)], old_basis, || true), Ok(Saved::Added));
        let id = list_in(&root, 99).unwrap().remove(0).id;
        assert!(revoke_in(&root, 99, &id));
        let fresh_basis = s.epoch().unwrap();
        assert_ne!(fresh_basis, old_basis);
        assert!(!s.allowed("set_fan", &[json!(50)]));

        // A save authorized before the revoke (older epoch) must not write back
        // the revoked record or any other record.
        assert_eq!(
            s.remember("set_fan", &[json!(50)], old_basis, || true),
            Err(RememberError::Stale)
        );
        assert_eq!(
            s.remember("set_fan", &[json!(60)], old_basis, || true),
            Err(RememberError::Stale)
        );
        assert!(!s.allowed("set_fan", &[json!(50)]));
        assert!(list_in(&root, 99).unwrap().is_empty());

        // A fresh decision observed after the revoke can be saved again, which
        // is how the UI re-asks and the user re-approves.
        assert_eq!(s.remember("set_fan", &[json!(50)], fresh_basis, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(50)]));

        // A valid revoke of a missing id is still a barrier: it must advance the
        // epoch so an older in-flight save cannot recreate anything.
        assert_eq!(revoke_in_outcome(&root, 99, &"f".repeat(64)), RevokeOutcome::NotFound);
        let after_barrier = s.epoch().unwrap();
        assert_ne!(after_barrier, fresh_basis);
        assert_eq!(
            s.remember("set_fan", &[json!(60)], fresh_basis, || true),
            Err(RememberError::Stale)
        );
        assert!(s.allowed("set_fan", &[json!(50)]));
        assert!(!s.allowed("set_fan", &[json!(60)]));
        assert_eq!(list_in(&root, 99).unwrap().len(), 1);
        assert_eq!(s.remember("set_fan", &[json!(60)], after_barrier, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(60)]));
    }

    #[test]
    fn saved_permission_reuses_across_reopen_and_asks_again_after_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("PowerTools", Some("1.4.0"), false);
        let args = [json!({"profile": "balanced", "watts": 12})];

        // First open: default deny, user chooses Always allow.
        let first = scope_at(&root, 7, &p, &code_a());
        assert!(!first.allowed("set_profile", &args));
        let first_basis = first.epoch().unwrap();
        assert_eq!(first.remember("set_profile", &args, first_basis, || true), Ok(Saved::Added));
        assert!(first.allowed("set_profile", &args));

        // Reopen the same plugin (new Bundle/Scope, same native identity and
        // fingerprint): the saved permission is reusable without another prompt.
        let reopened = scope_at(&root, 7, &p, &code_a());
        assert!(reopened.allowed("set_profile", &args));

        // Revoke it, then reopen again: the same request is no longer allowed,
        // so the host has to ask again before running it.
        let entry = list_in(&root, 7).unwrap().remove(0);
        assert!(revoke_in(&root, 7, &entry.id));
        let after_revoke = scope_at(&root, 7, &p, &code_a());
        assert!(!after_revoke.allowed("set_profile", &args));
        let fresh = after_revoke.epoch().unwrap();
        assert_eq!(after_revoke.remember("set_profile", &args, fresh, || true), Ok(Saved::Added));
        assert!(after_revoke.allowed("set_profile", &args));
    }

    #[test]
    fn scope_revoke_method_bindable_and_epoch_cover_only_exact_request() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("PowerTools", Some("1.4.0"), false);
        let s = scope_at(&root, 7, &p, &code_a());
        let basis = s.epoch().unwrap();

        assert!(s.bindable("set_tdp", &[json!(10)]));
        assert!(s.bindable("input", &[json!(10)]));
        assert!(!s.bindable("npuclock", &[json!(10)]));
        assert!(!s.bindable("set_*", &[json!(10)]));
        assert!(!s.bindable("set_npu_power_mode", &[json!(10)]));
        let mut nested = json!(0);
        for _ in 0..40 {
            nested = json!([nested]);
        }
        assert!(!s.bindable("set_deep", &[nested]));

        assert_eq!(s.remember("set_tdp", &[json!(10)], basis, || true), Ok(Saved::Added));
        assert_eq!(s.remember("set_tdp", &[json!(12)], basis, || true), Ok(Saved::Added));
        // Revoking by method+args removes only the exact record, and bumps the
        // epoch. A second explicit revoke finds no record but is still a barrier.
        assert!(s.revoke_method("set_tdp", &[json!(10)]));
        let after_first = s.epoch().unwrap();
        assert_ne!(after_first, basis);
        assert!(!s.revoke_method("set_tdp", &[json!(10)]));
        let after_second = s.epoch().unwrap();
        assert_ne!(after_second, after_first);
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert!(s.allowed("set_tdp", &[json!(12)]));
        // An unbindable method cannot own a record or an in-flight save.
        assert!(!s.revoke_method("set_*", &[json!(12)]));
        assert_eq!(s.epoch(), Some(after_second));
    }

    #[test]
    fn revoke_reload_and_fail_closed_on_tampering_or_untrusted_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let args = [json!(60)];
        let owner = 9901u64;
        let other_owner = 9902u64;

        let s = scope_at(&root, owner, &p, &code_a());
        let first_basis = s.epoch().unwrap();
        assert_eq!(s.remember("set_fan", &args, first_basis, || true), Ok(Saved::Added));

        let reloaded = scope_at(&root, owner, &p, &code_a());
        assert!(reloaded.allowed("set_fan", &args));
        let entries = list_in(&root, owner).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "FanControl");
        assert_eq!(entries[0].version, "2.1");
        assert_eq!(entries[0].method, "set_fan");
        assert!(!entries[0].root);

        assert!(revoke_in(&root, owner, &entries[0].id));
        assert!(!revoke_in(&root, owner, &entries[0].id));
        assert!(!reloaded.allowed("set_fan", &args));
        assert!(list_in(&root, owner).unwrap().is_empty());

        // Cross-owner file copy fails closed (owner tag and record id differ).
        let basis = reloaded.epoch().unwrap();
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_ok());
        let path_owner = owner_path(&root, owner);
        let path_other = owner_path(&root, other_owner);
        fs::copy(&path_owner, &path_other).unwrap();
        fs::set_permissions(&path_other, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(list_in(&root, other_owner).is_none());

        // Permissive grant file fails closed.
        fs::set_permissions(&path_owner, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(!reloaded.allowed("set_fan", &args));
        assert!(reloaded.remember("set_fan", &[json!(70)], basis, || true).is_err());

        // Corrupt JSON fails closed without wiping.
        fs::set_permissions(&path_owner, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path_owner, b"{corrupt").unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(!reloaded.allowed("set_fan", &args));
        assert_eq!(revoke_in_outcome(&root, owner, &entries[0].id), RevokeOutcome::Failed);

        // Symlinked grant file fails closed.
        let decoy = tmp.path().join("decoy.json");
        fs::write(&decoy, b"{}").unwrap();
        fs::remove_file(&path_owner).unwrap();
        symlink(&decoy, &path_owner).unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());

        // Permissive grant directory fails closed.
        fs::remove_file(&path_owner).unwrap();
        fs::set_permissions(&root.join("decky-grants"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());
        fs::set_permissions(&root.join("decky-grants"), fs::Permissions::from_mode(0o700)).unwrap();

        // Permissive config root fails closed.
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());

        // Symlinked config root fails closed.
        let real_dir = tmp.path().join("real");
        DirBuilder::new().mode(0o700).create(&real_dir).unwrap();
        let link_root = tmp.path().join("link-config");
        symlink(&real_dir, &link_root).unwrap();
        let s_link = scope_in(link_root.clone(), owner, &p, &code_a(), false).unwrap();
        assert!(list_in(&link_root, owner).is_none());
        assert!(s_link.remember("set_fan", &args, basis, || true).is_err());
    }

    #[test]
    fn concurrent_remember_and_revoke_preserve_revocation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("PowerTools", Some("1.0"), false);
        let s = scope_at(&root, 55, &p, &code_a());
        let old_basis = s.epoch().unwrap();

        assert_eq!(s.remember("set_tdp", &[json!(10)], old_basis, || true), Ok(Saved::Added));
        assert_eq!(s.remember("set_tdp", &[json!(12)], old_basis, || true), Ok(Saved::Added));
        let id_10 = list_in(&root, 55)
            .unwrap()
            .into_iter()
            .find(|e| {
                e.id == compute_record_id(55, "PowerTools", "1.0", 1, false, &code_a(), "set_tdp", &[json!(10)]).unwrap()
            })
            .unwrap()
            .id;

        // One thread keeps saving with the pre-revocation basis while another
        // revokes. Both operations serialize on the store lock; writes that
        // began before the revoke may fail as Stale, but the revoked id must
        // never come back.
        let s2 = s.clone();
        let root2 = root.clone();
        let t1 = std::thread::spawn(move || {
            for w in 20..30 {
                let _ = s2.remember("set_tdp", &[json!(w)], old_basis, || true);
            }
        });
        let t2 = std::thread::spawn(move || revoke_in(&root2, 55, &id_10));
        t1.join().unwrap();
        assert!(t2.join().unwrap());
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert!(s.allowed("set_tdp", &[json!(12)]));

        // After the race the store is intact and a fresh basis (post-revoke)
        // saves every remaining record, which proves no update was lost.
        let frozen = s.epoch().unwrap();
        assert_ne!(frozen, old_basis);
        for w in 20..30 {
            assert!(matches!(
                s.remember("set_tdp", &[json!(w)], frozen, || true),
                Ok(Saved::Added | Saved::Existing)
            ));
        }
        for w in 20..30 {
            assert!(s.allowed("set_tdp", &[json!(w)]), "lost save {w}");
        }
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert_eq!(list_in(&root, 55).unwrap().len(), 11);
    }

    #[test]
    fn missing_record_revoke_is_a_barrier_and_deleted_store_cannot_restore_old_basis() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let s = scope_at(&root, 99, &p, &code_a());
        let old_basis = s.epoch().unwrap();
        assert_ne!(old_basis, 0);

        // A valid request with no record yet still advances the persisted epoch.
        assert_eq!(revoke_in_outcome(&root, 99, &"f".repeat(64)), RevokeOutcome::NotFound);
        let after_barrier = s.epoch().unwrap();
        assert_ne!(after_barrier, old_basis);
        assert_eq!(
            s.remember("set_fan", &[json!(50)], old_basis, || true),
            Err(RememberError::Stale)
        );
        assert!(!s.allowed("set_fan", &[json!(50)]));

        assert_eq!(s.remember("set_fan", &[json!(50)], after_barrier, || true), Ok(Saved::Added));

        // Deleting the whole grants directory must not let the old epoch come
        // back. A save with the old basis fails closed; a fresh epoch gets a
        // new random starting value.
        fs::remove_dir_all(root.join("decky-grants")).unwrap();
        assert_eq!(
            s.remember("set_fan", &[json!(60)], after_barrier, || true),
            Err(RememberError::Stale)
        );
        assert!(!s.allowed("set_fan", &[json!(60)]));
        let reset = s.epoch().unwrap();
        assert_ne!(reset, after_barrier);
        assert_eq!(s.remember("set_fan", &[json!(60)], reset, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(60)]));
    }

    #[test]
    fn legacy_epoch_zero_store_is_compatible_but_an_old_basis_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let s = scope_at(&root, 99, &p, &code_a());
        let old_basis = s.epoch().unwrap();

        // K07 before this fix wrote epoch 0. It remains a valid store, but an
        // in-flight basis from the previous store is stale against it.
        let legacy = format!(
            r#"{{"format":1,"owner_tag":"{}","epoch":0,"records":[]}}"#,
            owner_hash(99)
        );
        fs::write(owner_path(&root, 99), legacy.as_bytes()).unwrap();
        assert_eq!(s.epoch(), Some(0));
        assert!(list_in(&root, 99).is_some());
        assert_eq!(
            s.remember("set_fan", &[json!(50)], old_basis, || true),
            Err(RememberError::Stale)
        );
        assert_eq!(s.remember("set_fan", &[json!(50)], 0, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(50)]));
    }

    #[test]
    fn revoke_failure_is_distinguished_from_missing_record() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let owner = 9903u64;
        let s = scope_at(&root, owner, &p, &code_a());
        let basis = s.epoch().unwrap();
        assert_eq!(s.remember("set_fan", &[json!(50)], basis, || true), Ok(Saved::Added));

        FAIL_NEXT_REVOKE.with(|flag| flag.set(true));
        assert_eq!(s.revoke_method_outcome("set_fan", &[json!(50)]), RevokeOutcome::Failed);
        // The failed call must not look like success: the record remains on
        // disk with the original epoch, while the process-level circuit breaker
        // taints the owner so `allowed` fails closed until a clean revoke.
        assert!(!s.allowed("set_fan", &[json!(50)]));
        assert_eq!(list_in(&root, owner).unwrap().len(), 1);
        assert_eq!(s.epoch(), Some(basis));

        assert_eq!(s.revoke_method_outcome("set_fan", &[json!(50)]), RevokeOutcome::Removed);
        let after = s.epoch().unwrap();
        assert_ne!(after, basis);
        assert!(!s.allowed("set_fan", &[json!(50)]));
        assert_eq!(s.rollback_created("set_fan", &[json!(50)]), RevokeOutcome::NotFound);
    }

    #[test]
    fn failed_revoke_taints_owner_across_reopens_until_clean_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let owner_a = 9904u64;
        let owner_b = 9905u64;
        let sa = scope_at(&root, owner_a, &p, &code_a());
        let sb = scope_at(&root, owner_b, &p, &code_a());

        let basis_a = sa.epoch().unwrap();
        assert_eq!(sa.remember("set_fan", &[json!(50)], basis_a, || true), Ok(Saved::Added));
        assert_eq!(sa.remember("set_fan", &[json!(60)], basis_a, || true), Ok(Saved::Added));
        let basis_b = sb.epoch().unwrap();
        assert_eq!(sb.remember("set_fan", &[json!(50)], basis_b, || true), Ok(Saved::Added));

        assert!(sa.allowed("set_fan", &[json!(50)]));
        assert!(sa.allowed("set_fan", &[json!(60)]));
        assert!(sb.allowed("set_fan", &[json!(50)]));

        // A failed cleanup/revocation taints owner_a in-process across fresh
        // Scope instances (host reopens), without affecting owner_b.
        FAIL_NEXT_REVOKE.with(|flag| flag.set(true));
        assert_eq!(sa.rollback_created("set_fan", &[json!(50)]), RevokeOutcome::Failed);
        assert!(!sa.allowed("set_fan", &[json!(50)]));
        assert!(!sa.allowed("set_fan", &[json!(60)]));

        let reopened_a = scope_at(&root, owner_a, &p, &code_a());
        assert!(!reopened_a.allowed("set_fan", &[json!(50)]));
        assert!(!reopened_a.allowed("set_fan", &[json!(60)]));
        let reopened_b = scope_at(&root, owner_b, &p, &code_a());
        assert!(reopened_b.allowed("set_fan", &[json!(50)]));

        // An unbindable no-op must not clear the taint.
        assert_eq!(reopened_a.revoke_method_outcome("set_*", &[json!(50)]), RevokeOutcome::NotFound);
        assert!(!reopened_a.allowed("set_fan", &[json!(60)]));

        // A clean Removed revoke clears owner_a's taint for remaining grants.
        assert_eq!(reopened_a.revoke_method_outcome("set_fan", &[json!(50)]), RevokeOutcome::Removed);
        let after_removed = scope_at(&root, owner_a, &p, &code_a());
        assert!(!after_removed.allowed("set_fan", &[json!(50)]));
        assert!(after_removed.allowed("set_fan", &[json!(60)]));

        // A clean NotFound barrier also clears a subsequent taint.
        FAIL_NEXT_REVOKE.with(|flag| flag.set(true));
        assert_eq!(after_removed.revoke_method_outcome("set_fan", &[json!(50)]), RevokeOutcome::Failed);
        let re_tainted = scope_at(&root, owner_a, &p, &code_a());
        assert!(!re_tainted.allowed("set_fan", &[json!(60)]));
        assert_eq!(re_tainted.revoke_method_outcome("set_fan", &[json!(50)]), RevokeOutcome::NotFound);
        let recovered = scope_at(&root, owner_a, &p, &code_a());
        assert!(recovered.allowed("set_fan", &[json!(60)]));
    }

    #[test]
    fn has_npu_token_catches_npu_identifiers_without_rejecting_ordinary_words() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("Controls", Some("1.0"), false);
        let s = scope_at(&root, 9906, &p, &code_a());
        let basis = s.epoch().unwrap();

        for rejected in [
            "npu",
            "NPU",
            "iNpu",
            "npu_clock",
            "setNpuMode",
            "Odin3Npu",
            "setNpuPower",
            "setNPUClock",
            "GPUNpuMode",
            "set_inputnpu",
        ] {
            assert!(has_npu_token(rejected), "expected NPU rejection for {rejected}");
            assert!(!s.bindable(rejected, &[json!(1)]), "expected unbindable for {rejected}");
        }

        for allowed in [
            "unpublish",
            "runPublic",
            "input",
            "inputs",
            "set_input",
            "set_inputs",
            "set_input_mode",
            "InputPlumber",
        ] {
            assert!(!has_npu_token(allowed), "expected ordinary word allowed for {allowed}");
            assert!(s.bindable(allowed, &[json!(1)]), "expected bindable for {allowed}");
            assert_eq!(s.remember(allowed, &[json!(1)], basis, || true), Ok(Saved::Added), "{allowed}");
            assert!(s.allowed(allowed, &[json!(1)]), "{allowed}");
        }

        // Benign read getters on unrelated plugins (e.g. Vela `check_npu_update`,
        // `npu_update_status`, `get_npu_update_status`) are not blocked by NPU
        // method rules, while hardware NPU write methods and `/run/vela-npu/power/`
        // paths remain strictly blocked.
        let vela = plugin("Vela", Some("0.25.1"), false);
        let s_vela = scope_at(&root, 9906, &vela, &code_a());
        assert!(!is_forbidden_npu_method("check_npu_update"));
        assert!(!is_forbidden_npu_method("npu_update_status"));
        assert!(!is_forbidden_npu_method("get_npu_update_status"));
        assert!(!s_vela.bindable("get_npu_update_status", &[json!(1)]));
        assert!(!s_vela.bindable("set_npu_power_mode", &[json!("max")]));
        assert!(!s_vela.bindable("set_npu_profile", &[json!("perf")]));
        assert!(!s_vela.bindable("set_vela_service_enabled", &[json!(true)]));
        assert!(!s_vela.bindable("get_npu_update_status", &[json!("/run/vela-npu/power/mode")]));
    }

    #[test]
    fn remember_error_never_leaves_a_new_record() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), false);
        let s = scope_at(&root, 99, &p, &code_a());
        let basis = s.epoch().unwrap();
        // A direct Remember caller (K09) that sees Err must not have a record.
        assert_eq!(s.remember("set_fan", &[json!(50)], basis, || false), Err(RememberError::Failed));
        assert!(list_in(&root, 99).unwrap().is_empty());
        assert!(s.remember("set_fan", &[json!(50)], basis.wrapping_add(1), || true).is_err());
        assert!(list_in(&root, 99).unwrap().is_empty());
        // The fresh basis still creates the first record.
        assert_eq!(s.remember("set_fan", &[json!(50)], basis, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(50)]));
    }

    #[test]
    fn cross_process_missing_record_revoke_blocks_stale_save() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("PowerTools", Some("1.0"), false);
        let s = scope_at(&root, 55, &p, &code_a());
        let old_basis = s.epoch().unwrap();
        let ready = tmp.path().join("ready");
        let go = tmp.path().join("go");
        let result = tmp.path().join("result");
        let exe = std::env::current_exe().unwrap();
        let list = std::process::Command::new(&exe).arg("--list").output().unwrap();
        let child_name = String::from_utf8_lossy(&list.stdout)
            .lines()
            .filter_map(|line| line.trim().strip_suffix(": test"))
            .find(|name| name.ends_with("cross_process_child_remember"))
            .expect("child test is listed")
            .to_owned();
        let mut child = std::process::Command::new(&exe)
            .arg("--exact")
            .arg(&child_name)
            .arg("--nocapture")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env("AURORA_K07_CROSS_PROCESS", "1")
            .env("AURORA_K07_ROOT", &root)
            .env("AURORA_K07_BASIS", old_basis.to_string())
            .env("AURORA_K07_READY", &ready)
            .env("AURORA_K07_GO", &go)
            .env("AURORA_K07_RESULT", &result)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("child exited before ready: {status}");
            }
            assert!(std::time::Instant::now() < deadline, "child did not become ready");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Deny a request that has no record yet in the parent process. The child
        // is a separate process holding the pre-deny basis.
        assert_eq!(revoke_in_outcome(&root, 55, &"f".repeat(64)), RevokeOutcome::NotFound);
        assert_ne!(s.epoch().unwrap(), old_basis);
        fs::write(&go, b"go").unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "child failed: {status}");
        assert_eq!(fs::read_to_string(&result).unwrap().trim(), "Stale");
        assert!(!s.allowed("set_fan", &[json!(10)]));
        assert!(list_in(&root, 55).unwrap().is_empty());
    }

    #[test]
    fn cross_process_child_remember() {
        let Ok(root) = std::env::var("AURORA_K07_ROOT") else {
            // Not invoked as the helper process; normal test runs no-op.
            return;
        };
        let basis = std::env::var("AURORA_K07_BASIS").unwrap().parse().unwrap();
        let ready = std::env::var("AURORA_K07_READY").unwrap();
        let go = std::env::var("AURORA_K07_GO").unwrap();
        let result = std::env::var("AURORA_K07_RESULT").unwrap();
        let p = plugin("PowerTools", Some("1.0"), false);
        let s = scope_at(Path::new(&root), 55, &p, &code_a());
        fs::write(&ready, b"ready").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !Path::new(&go).exists() {
            assert!(std::time::Instant::now() < deadline, "parent never signalled");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let outcome = s.remember("set_fan", &[json!(10)], basis, || true);
        let label = match outcome {
            Ok(Saved::Added) => "Added",
            Ok(Saved::Existing) => "Existing",
            Err(RememberError::Stale) => "Stale",
            Err(RememberError::Failed) => "Failed",
        };
        fs::write(&result, label).unwrap();
        assert_eq!(label, "Stale");
    }

    #[test]
    fn revocation_broadcast_fires_once_for_a_removed_record_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("Wine Cellar", Some("0.1.7"), false);
        let owner = 0x7a37_0b17u64;
        let s = scope_at(&root, owner, &p, &code_a());
        let args = [json!({"endpoint": "ws://localhost:8887/"})];
        let mut watch = watch_revocations();

        let basis = s.epoch().unwrap();
        assert_eq!(s.remember("local_bridge_read", &args, basis, || true), Ok(Saved::Added));
        let id = s.grant_id("local_bridge_read", &args).unwrap();

        assert!(s.revoke_method("local_bridge_read", &args));
        let mut seen = false;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < until {
            match watch.try_recv() {
                Ok(event) if event.owner == owner && event.id == id => {
                    seen = true;
                    break;
                }
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
        assert!(seen, "removing the record must notify in-process bridges");

        // A missing record is still a barrier, but there is nothing to close.
        assert!(!s.revoke_method("local_bridge_read", &args));
        let until = std::time::Instant::now() + std::time::Duration::from_millis(100);
        while std::time::Instant::now() < until {
            match watch.try_recv() {
                Ok(event) => assert!(
                    event.owner != owner || event.id != id,
                    "a missing-record barrier must not broadcast a removal"
                ),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
    }

    #[test]
    fn strict_binding_verification_and_canonical_args_hardening() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 9910u64;
        let p = plugin("PowerTools", Some("1.5.0"), false);
        let s = scope_at(&root, owner, &p, &code_a());
        let basis = s.epoch().unwrap();

        let nested_a = [json!({"z": {"b": 2, "a": 1}, "a": -0.0})];
        let nested_b = [json!({"a": 0.0, "z": {"a": 1, "b": 2}})];
        assert_eq!(s.remember("set_profile", &nested_a, basis, || true), Ok(Saved::Added));
        assert!(s.allowed_verified(owner, &p, &code_a(), "set_profile", &nested_b));

        // Type or element-order differences never collide.
        assert!(!s.allowed_verified(owner, &p, &code_a(), "set_profile", &[json!({"a": 0, "z": {"a": 1, "b": 2}})]));
        assert!(!s.allowed_verified(owner, &p, &code_a(), "set_profile", &[json!({"a": "0.0", "z": {"a": 1, "b": 2}})]));
        assert!(!s.allowed_verified(owner, &p, &code_a(), "other_method", &nested_b));

        // Any drift in account, plugin id, version, loaded_version, root flag,
        // status, api_version, or content fingerprint fails closed.
        assert!(!s.allowed_verified(owner + 1, &p, &code_a(), "set_profile", &nested_b));
        assert!(!s.allowed_verified(0, &p, &code_a(), "set_profile", &nested_b));
        assert!(!s.allowed_verified(owner, &p, &code_b(), "set_profile", &nested_b));
        assert!(!s.allowed_verified(owner, &plugin("OtherPlugin", Some("1.5.0"), false), &code_a(), "set_profile", &nested_b));
        assert!(!s.allowed_verified(owner, &plugin("PowerTools", Some("1.5.1"), false), &code_a(), "set_profile", &nested_b));
        assert!(!s.allowed_verified(owner, &plugin("PowerTools", Some("1.5.0"), true), &code_a(), "set_profile", &nested_b));

        let mut drifted = p.clone();
        drifted.loaded_version = Some("1.4.9".into());
        assert!(!s.allowed_verified(owner, &drifted, &code_a(), "set_profile", &nested_b));
        drifted.loaded_version = p.version.clone();
        drifted.status = Status::Disabled;
        assert!(!s.allowed_verified(owner, &drifted, &code_a(), "set_profile", &nested_b));
        drifted.status = Status::Missing;
        assert!(!s.allowed_verified(owner, &drifted, &code_a(), "set_profile", &nested_b));
        drifted.status = Status::Loaded;
        drifted.api_version = Some(2);
        assert!(!s.allowed_verified(owner, &drifted, &code_a(), "set_profile", &nested_b));
    }

    #[test]
    fn npu_0_1_1_and_vela_service_controls_remain_strictly_unbindable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 9911u64;

        // Odin3 NPU Power 0.1.1 (root or non-root, any casing) can never obtain
        // a persistent grant scope.
        for (name, root_flag) in [
            ("Odin3 NPU Power", true),
            ("Odin3 NPU Power", false),
            ("odin3 npu power", true),
            ("ODIN3 NPU POWER", false),
        ] {
            let npu = plugin(name, Some("0.1.1"), root_flag);
            assert!(scope_in(root.clone(), owner, &npu, &code_a(), false).is_none(), "{name}");
        }

        // Even non-NPU plugins (like Vela) cannot bind any NPU or Vela service
        // control method.
        let vela = plugin("Vela", Some("0.25.1"), false);
        let s = scope_at(&root, owner, &vela, &code_a());
        let basis = s.epoch().unwrap();
        for forbidden in [
            "get_npu_status",
            "set_npu_power_mode",
            "set_npu_profile",
            "set_vela_service_enabled",
            "SET_VELA_SERVICE_ENABLED",
        ] {
            assert!(!s.bindable(forbidden, &[]), "{forbidden}");
            assert_eq!(s.remember(forbidden, &[], basis, || true), Err(RememberError::Failed), "{forbidden}");
            assert!(!s.allowed(forbidden, &[]), "{forbidden}");
        }

        // A hand-tampered grant file containing set_vela_service_enabled fails closed.
        let forged_id = "c".repeat(64);
        let tampered = format!(
            r#"{{"format":1,"owner_tag":"{}","epoch":{},"records":[{{"id":"{}","name":"Vela","version":"0.25.1","api_version":1,"root":false,"code":"{}","method":"set_vela_service_enabled"}}]}}"#,
            owner_hash(owner),
            basis,
            forged_id,
            code_a()
        );
        fs::write(owner_path(&root, owner), tampered.as_bytes()).unwrap();
        assert!(list_in(&root, owner).is_none());
        assert!(!s.allowed("set_vela_service_enabled", &[]));
    }

    #[test]
    fn revoke_plugin_immediately_invalidates_matching_grants_and_taint_blocks_remember() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 9912u64;
        let plugin_a = plugin("PluginA", Some("1.0.0"), false);
        let plugin_b = plugin("PluginB", Some("1.0.0"), false);
        let sa = scope_at(&root, owner, &plugin_a, &code_a());
        let sb = scope_at(&root, owner, &plugin_b, &code_b());
        let mut watch = watch_revocations();

        let basis = sa.epoch().unwrap();
        assert_eq!(sa.remember("set_tdp", &[json!(15)], basis, || true), Ok(Saved::Added));
        assert_eq!(sa.remember("set_fan", &[json!(50)], basis, || true), Ok(Saved::Added));
        assert_eq!(sb.remember("set_tdp", &[json!(15)], basis, || true), Ok(Saved::Added));
        let id_tdp = sa.grant_id("set_tdp", &[json!(15)]).unwrap();
        let id_fan = sa.grant_id("set_fan", &[json!(50)]).unwrap();

        assert_eq!(revoke_plugin_in_outcome(&root, owner, "PluginA"), RevokeOutcome::Removed);
        assert!(!sa.allowed("set_tdp", &[json!(15)]));
        assert!(!sa.allowed("set_fan", &[json!(50)]));
        assert!(sb.allowed("set_tdp", &[json!(15)]));

        // Pre-revocation basis is immediately stale.
        assert_eq!(sa.remember("set_tdp", &[json!(15)], basis, || true), Err(RememberError::Stale));

        // Both removed PluginA grant IDs were broadcast immediately.
        let mut seen = BTreeSet::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.len() < 2 && std::time::Instant::now() < until {
            match watch.try_recv() {
                Ok(event) if event.owner == owner && (event.id == id_tdp || event.id == id_fan) => {
                    seen.insert(event.id);
                }
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
        assert!(seen.contains(&id_tdp) && seen.contains(&id_fan));

        // A failed revoke taints the owner so neither allowed() nor remember() nor bindable() can succeed.
        let fresh = sb.epoch().unwrap();
        FAIL_NEXT_REVOKE.with(|flag| flag.set(true));
        assert_eq!(revoke_plugin_in_outcome(&root, owner, "PluginB"), RevokeOutcome::Failed);
        assert!(!sb.allowed("set_tdp", &[json!(15)]));
        assert!(!sb.bindable("set_tdp", &[json!(20)]));
        assert_eq!(sb.remember("set_tdp", &[json!(20)], fresh, || true), Err(RememberError::Failed));

        // A clean revoke clears the taint and removes PluginB's grant.
        assert_eq!(revoke_plugin_in_outcome(&root, owner, "PluginB"), RevokeOutcome::Removed);
        assert!(!sb.allowed("set_tdp", &[json!(15)]));
        assert!(sb.bindable("set_tdp", &[json!(20)]));
    }

    #[test]
    fn strict_five_tuple_binding_denies_any_single_dimension_change() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner_a = 76561198000010001u64;
        let owner_b = 76561198000010002u64;
        let p_v1 = plugin("PowerTools", Some("1.5.0"), false);
        let p_upgrade = plugin("PowerTools", Some("1.5.1"), false);
        let p_downgrade = plugin("PowerTools", Some("1.4.9"), false);

        let scope = scope_at(&root, owner_a, &p_v1, &code_a());
        // Default deny before Always Allow.
        assert!(!scope.allowed("set_tdp", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_a, &p_v1, &code_a(), "set_tdp", &[json!(10)]));

        let basis = scope.epoch().unwrap();
        assert_eq!(scope.remember("set_tdp", &[json!(10)], basis, || true), Ok(Saved::Added));
        assert!(scope.allowed_verified(owner_a, &p_v1, &code_a(), "set_tdp", &[json!(10)]));

        // 1. Account change -> DENY (even with identical plugin, version, fingerprint, method, args).
        let scope_other_account = scope_at(&root, owner_b, &p_v1, &code_a());
        assert!(!scope_other_account.allowed("set_tdp", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_b, &p_v1, &code_a(), "set_tdp", &[json!(10)]));

        // 2. Plugin version upgrade OR downgrade -> DENY.
        let scope_upgrade = scope_at(&root, owner_a, &p_upgrade, &code_a());
        let scope_downgrade = scope_at(&root, owner_a, &p_downgrade, &code_a());
        assert!(!scope_upgrade.allowed("set_tdp", &[json!(10)]));
        assert!(!scope_downgrade.allowed("set_tdp", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_a, &p_upgrade, &code_a(), "set_tdp", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_a, &p_downgrade, &code_a(), "set_tdp", &[json!(10)]));

        // 3. Plugin content fingerprint change with identical version -> DENY.
        let scope_modified_code = scope_at(&root, owner_a, &p_v1, &code_b());
        assert!(!scope_modified_code.allowed("set_tdp", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_a, &p_v1, &code_b(), "set_tdp", &[json!(10)]));

        // 4. Method name change -> DENY.
        assert!(!scope.allowed("set_gpu_clock", &[json!(10)]));
        assert!(!scope.allowed_verified(owner_a, &p_v1, &code_a(), "set_gpu_clock", &[json!(10)]));

        // 5. Canonical arguments change (10 vs 25, extra args, string vs int, empty) -> DENY.
        for other_args in [
            vec![json!(25)],
            vec![json!(10), json!(0)],
            vec![json!("10")],
            vec![json!(10.0)],
            vec![],
        ] {
            assert!(!scope.allowed("set_tdp", &other_args), "{other_args:?}");
            assert!(
                !scope.allowed_verified(owner_a, &p_v1, &code_a(), "set_tdp", &other_args),
                "{other_args:?}"
            );
        }
    }

    #[test]
    fn odin3_npu_power_0_1_1_rejects_write_grants_even_with_tampered_persisted_records() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 76561198000010003u64;

        // Bootstrap valid private directory/file structure via a benign plugin first.
        let benign = plugin("Armada Control", Some("1.0.0"), false);
        let benign_scope = scope_at(&root, owner, &benign, &code_a());
        let basis = benign_scope.epoch().unwrap();

        for npu_name in ["Odin3 NPU Power", "odin3-npu-power", "odin3_npu_power"] {
            let npu_plugin = plugin(npu_name, Some("0.1.1"), true);
            assert!(
                scope_in(root.clone(), owner, &npu_plugin, &code_a(), false).is_none(),
                "{npu_name}"
            );

            // Forge a syntactically valid, correctly owner-tagged, correctly hashed record on disk
            // for Odin3 NPU Power 0.1.1 using an ordinary-looking write method name ("set_tdp").
            let forged_id =
                compute_record_id(owner, npu_name, "0.1.1", 1, true, &code_a(), "set_tdp", &[json!(15)]).unwrap();
            let tampered = format!(
                r#"{{"format":1,"owner_tag":"{}","epoch":{},"records":[{{"id":"{}","name":"{}","version":"0.1.1","api_version":1,"root":true,"code":"{}","method":"set_tdp"}}]}}"#,
                owner_hash(owner),
                basis,
                forged_id,
                npu_name,
                code_a()
            );
            let path = owner_path(&root, owner);
            fs::write(&path, tampered.as_bytes()).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

            // Store validation fails closed on the tampered NPU record.
            assert!(list_in(&root, owner).is_none(), "{npu_name}");

            // Even a white-box constructed Scope for the NPU plugin refuses every check and save.
            let forged_scope = Scope {
                config_root: root.clone(),
                check_preview: false,
                owner,
                name: npu_name.into(),
                version: "0.1.1".into(),
                api_version: 1,
                root: true,
                code: code_a(),
            };
            assert!(!forged_scope.bindable("set_tdp", &[json!(15)]), "{npu_name}");
            assert!(!forged_scope.allowed("set_tdp", &[json!(15)]), "{npu_name}");
            assert!(
                !forged_scope.allowed_verified(owner, &npu_plugin, &code_a(), "set_tdp", &[json!(15)]),
                "{npu_name}"
            );
            assert_eq!(
                forged_scope.remember("set_tdp", &[json!(15)], basis, || true),
                Err(RememberError::Failed),
                "{npu_name}"
            );
        }
    }

    #[test]
    fn default_deny_always_allow_and_per_entry_revoke_atomic_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 76561198000010004u64;
        let p = plugin("Synthetic Fan Control", Some("1.2.0"), false);
        let s = scope_at(&root, owner, &p, &code_a());

        // Default deny for all mutating calls.
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert!(!s.allowed("set_tdp", &[json!(18)]));

        // Persist two distinct entries under the same plugin.
        let basis = s.epoch().unwrap();
        assert_eq!(s.remember("set_tdp", &[json!(10)], basis, || true), Ok(Saved::Added));
        assert_eq!(s.remember("set_tdp", &[json!(18)], basis, || true), Ok(Saved::Added));
        let id_10 = s.grant_id("set_tdp", &[json!(10)]).unwrap();
        assert!(s.allowed_verified(owner, &p, &code_a(), "set_tdp", &[json!(10)]));
        assert!(s.allowed_verified(owner, &p, &code_a(), "set_tdp", &[json!(18)]));

        // Per-entry revoke atomically removes ONLY set_tdp(10) with immediate effect.
        assert_eq!(revoke_in_outcome(&root, owner, &id_10), RevokeOutcome::Removed);
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert!(!s.allowed_verified(owner, &p, &code_a(), "set_tdp", &[json!(10)]));
        assert!(s.allowed_verified(owner, &p, &code_a(), "set_tdp", &[json!(18)]));
        assert_eq!(list_in(&root, owner).unwrap().len(), 1);
        // Pre-revoke basis can never resurrect the revoked entry.
        assert_eq!(s.remember("set_tdp", &[json!(10)], basis, || true), Err(RememberError::Stale));
    }

    #[test]
    fn plugin_session_is_live_scoped_and_only_reuses_reviewed_calls() {
        let dir = tempfile::tempdir().unwrap();
        let owner = 76561198000012347;
        let p = plugin("Armada Control", Some("0.1.0"), true);
        let s = scope_at(dir.path(), owner, &p, &code_a());
        let mut grants = SessionGrants::new();
        assert!(!grants.is_plugin_session_trusted(&s, &p, &code_a(), 1));
        assert!(grants.approve_plugin_session(&s, &p, &code_a(), 1));
        for m in ["get_initial_config", "get_compat_applied", "get_installed_games"] {
            assert!(s.session_eligible(m, &[]) && grants.is_plugin_session_trusted(&s, &p, &code_a(), 1));
            assert!(!s.session_eligible(m, &[json!(1)]));
        }
        for m in ["stop_ssh", "reboot", "clear_cache", "set_npu_profile"] {
            assert!(!s.session_eligible(m, &[]));
        }
        assert!(!s.session_eligible("set_companion_locked", &[json!({"path": "/run/vela-npu/power"})]));
        for locked in [true, false] {
            assert!(!s.session_eligible("set_companion_locked", &[json!(locked)]));
        }
        assert!(!grants.is_plugin_session_trusted(&s, &p, &code_b(), 1));
        assert!(!grants.is_plugin_session_trusted(&s, &p, &code_a(), 2));
        let other = scope_at(dir.path(), owner + 1, &p, &code_a());
        assert!(!grants.is_plugin_session_trusted(&other, &p, &code_a(), 1));
        let mut changed = p.clone();
        changed.root = false;
        assert!(!grants.is_plugin_session_trusted(&s, &changed, &code_a(), 1));
        grants.clear();
        assert!(!grants.is_plugin_session_trusted(&s, &p, &code_a(), 1));
    }

    #[test]
    fn observed_identity_change_cannot_revive_an_old_armada_view_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let p = plugin("Armada Store", Some("0.2.0"), true);
        let owner = 76561198000018007;
        let fp = code_a();
        let scope = scope_at(tmp.path(), owner, &p, &fp);
        let other = scope_at(tmp.path(), owner + 1, &p, &fp);
        let mut session = SessionGrants::new();
        for change in ["account", "fingerprint", "api", "unloaded", "root"] {
            assert!(session.approve_plugin_session(&scope, &p, &fp, 1));
            let mut live = p.clone();
            if change == "unloaded" { live.loaded_version = None; }
            if change == "root" { live.root = !live.root; }
            let live_fp = if change == "fingerprint" { code_b() } else { fp.clone() };
            let live_scope = if change == "account" { &other } else { &scope };
            let api = if change == "api" { 2 } else { 1 };
            assert!(!session.is_plugin_session_trusted(live_scope, &live, &live_fp, api), "{change}");
            assert!(!session.is_plugin_session_trusted(&scope, &p, &fp, 1), "{change} restored");
        }
        assert!(session.approve_plugin_session(&scope, &p, &fp, 1));
        assert!(!session.approve_plugin_session(&scope, &p, &code_b(), 1));
        assert!(!session.is_plugin_session_trusted(&scope, &p, &fp, 1));
        assert!(!tmp.path().join("decky-grants").exists());
    }

    #[test]
    fn wave13b_armada_session_trust_does_not_subsume_host_config_review() {
        let dir = tempfile::tempdir().unwrap();
        let owner = 76561198000013002;
        let p = plugin("Armada Control", Some("0.1.0"), true);
        let scope = scope_at(dir.path(), owner, &p, &code_a());
        let mut session = SessionGrants::new();
        assert!(session.approve_plugin_session(&scope, &p, &code_a(), 1));
        assert!(session.is_plugin_session_trusted(&scope, &p, &code_a(), 1));
        assert!(scope.session_eligible("get_compat_applied", &[]));
        // Zero-arg get_initial_config is session-eligible for Armada Control 0.1.0,
        // while staying non-bindable (never persisted to disk) and rejecting any args.
        assert!(scope.session_eligible("get_initial_config", &[]));
        assert!(!scope.bindable("get_initial_config", &[]));
        for args in [vec![json!(null)], vec![json!({"profile": 1})]] {
            let m = "get_initial_config";
            assert!(!scope.session_eligible(m, &args));
            assert!(!scope.bindable(m, &args));
            assert!(!session.approve_read_poll(&scope, owner, &p, &code_a(), m, &args));
            assert!(!session.allowed_verified(&scope, owner, &p, &code_a(), m, &args));
        }
        assert!(!session.is_plugin_session_trusted(&scope, &p, &code_b(), 1));
        session.clear();
        assert!(!session.is_plugin_session_trusted(&scope, &p, &code_a(), 1));
    }

    #[test]
    fn wave9b_only_the_opted_in_verified_method_repeats_in_its_view() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let owner = 76561198000010011;
        for (name, version, method, other) in [
            ("Armada Control", "0.1.0", "get_fans_state", "get_profiles_config"),
            ("Armada Store", "0.2.0", "get_status", "get_catalog"),
        ] {
            let plugin = plugin(name, Some(version), true);
            let scope = scope_at(&root, owner, &plugin, &code_a());
            let mut session = SessionGrants::new();
            assert!(!session.allowed_verified(&scope, owner, &plugin, &code_a(), method, &[]));
            assert!(session.approve_read_poll(&scope, owner, &plugin, &code_a(), method, &[]));
            for _ in 0..100 {
                assert!(session.allowed_verified(&scope, owner, &plugin, &code_a(), method, &[]));
            }
            assert_eq!(session.len(), 1);
            assert!(!session.allowed_verified(&scope, owner + 1, &plugin, &code_a(), method, &[]));
            assert!(!session.allowed_verified(&scope, owner, &plugin, &code_b(), method, &[]));
            assert!(!session.allowed_verified(&scope, owner, &plugin, &code_a(), other, &[]));
            for args in [vec![json!(1)], vec![json!({"app_id": 10})], vec![json!({"timestamp": 1})]] {
                assert!(!session.allowed_verified(&scope, owner, &plugin, &code_a(), method, &args));
                assert!(!session.approve_read_poll(&scope, owner, &plugin, &code_a(), method, &args));
            }
            let mut changed = plugin.clone();
            changed.status = Status::Unknown;
            assert!(!session.allowed_verified(&scope, owner, &changed, &code_a(), method, &[]));
            changed = plugin.clone();
            changed.loaded_version = None;
            assert!(!session.allowed_verified(&scope, owner, &changed, &code_a(), method, &[]));
            changed = plugin.clone();
            changed.root = false;
            assert!(!session.allowed_verified(&scope, owner, &changed, &code_a(), method, &[]));
            changed = plugin.clone();
            changed.api_version = Some(2);
            assert!(!session.allowed_verified(&scope, owner, &changed, &code_a(), method, &[]));
            changed = plugin.clone();
            changed.version = Some("not-reviewed".into());
            changed.loaded_version = changed.version.clone();
            let later = scope_at(&root, owner, &changed, &code_a());
            assert!(!session.approve_read_poll(&later, owner, &changed, &code_a(), method, &[]));
            assert!(session.revoke_method(&scope, method, &[]));
            assert!(!session.allowed_verified(&scope, owner, &plugin, &code_a(), method, &[]));
            assert!(session.approve_read_poll(&scope, owner, &plugin, &code_a(), other, &[]));
            session.clear();
            assert!(!session.allowed_verified(&scope, owner, &plugin, &code_a(), other, &[]));
            assert!(list_in(&root, owner).unwrap().is_empty());
        }
    }

    #[test]
    fn wave12b_only_reviewed_zero_argument_polls_can_be_trusted_for_this_view() {
        let dir = tempfile::tempdir().unwrap();
        let owner = 76561198000012004;
        for (name, version, elevated, methods) in [
            ("Armada Emulation", "0.1.2", true, &["get_catalog", "get_status"][..]),
            ("Vela", "0.25.1", false, &["get_settings"][..]),
        ] {
            let p = plugin(name, Some(version), elevated);
            let s = scope_at(dir.path(), owner, &p, &code_a());
            let mut grants = SessionGrants::new();
            assert!(!grants.is_plugin_session_trusted(&s, &p, &code_a(), 1));
            assert!(grants.approve_plugin_session(&s, &p, &code_a(), 1));
            for &m in methods {
                assert!(s.session_eligible(m, &[]), "{name}:{m}");
                assert!(!s.session_eligible(m, &[json!(false)]));
                assert!(!s.bindable(m, &[]));
                assert!(grants.approve_read_poll(&s, owner, &p, &code_a(), m, &[]));
                assert!(grants.allowed_verified(&s, owner, &p, &code_a(), m, &[]));
            }
            for m in ["set_npu_power_mode", "set_preference", "update_state", "upgrade_core",
                "send_diagnostics", "get_initial_config", "set_companion_locked", "get_unknown"] {
                assert!(!s.session_eligible(m, &[]), "{name}:{m}");
                assert!(!s.bindable(m, &[]));
                assert!(!grants.approve_read_poll(&s, owner, &p, &code_a(), m, &[]));
            }
            let newer = plugin(name, Some("99.0.0"), true);
            let changed = scope_at(dir.path(), owner, &newer, &code_a());
            assert!(!changed.session_eligible(methods[0], &[]));
            assert!(!grants.is_plugin_session_trusted(&s, &p, &code_b(), 1));
            grants.clear();
            assert!(!grants.is_plugin_session_trusted(&s, &p, &code_a(), 1));
        }
        let clash = plugin("Decky Clash ARM64", Some("1.3.4"), false);
        let s = scope_at(dir.path(), owner, &clash, &code_a());
        for m in ["get_config_value", "get_subscription_list", "get_dashboard_list", "get_ip",
            "set_external_status", "upgrade_core", "get_webdav"] {
            assert!(!s.session_eligible(m, &[]));
            assert!(!s.bindable(m, &[]));
        }
        assert!(SessionGrants::new().approve_plugin_session(&s, &clash, &code_a(), 1));
        assert!(s.session_eligible("get_version", &[json!("plugin")]));
        assert!(s.session_eligible("get_config", &[]));
        assert!(s.session_eligible("get_core_status", &[]));
        assert!(!s.session_eligible("get_config", &[json!("secret")]));
        assert!(!s.bindable("get_config",&[]));
        assert!(!s.session_eligible("get_version", &[json!("core")]));
        let vela = plugin("Vela", Some("0.25.1"), false);
        let v = scope_at(dir.path(), owner, &vela, &code_a());
        assert!(v.session_eligible("update_state", &[json!(false)]));
        for args in [vec![],vec![json!(true)],vec![json!("false")],vec![json!(0)]] {
            assert!(!v.session_eligible("update_state", &args));
        }
    }

    #[test]
    fn vela_settings_consent_cannot_authorize_status_probes_or_survive_a_binding_change() {
        let dir = tempfile::tempdir().unwrap();
        let owner = 19_002;
        let p = plugin("Vela", Some("0.25.1"), false);
        let code = code_a();
        let s = scope_at(dir.path(), owner, &p, &code);
        let mut view = SessionGrants::new();
        assert!(!view.is_plugin_session_trusted(&s, &p, &code, 1));
        assert!(!view.allowed_verified(&s, owner, &p, &code, "get_settings", &[]));
        assert!(view.approve_plugin_session(&s, &p, &code, 1));
        assert!(view.is_plugin_session_trusted(&s, &p, &code, 1));
        assert!(s.session_eligible("get_settings", &[]));
        assert!(!s.session_eligible("get_settings", &[json!(false)]));
        assert!(!s.bindable("get_settings", &[]));
        for method in ["npu_update_status", "get_npu_update_status"] {
            for args in [vec![], vec![json!(false)], vec![json!(true)], vec![json!("false")]] {
                assert!(!s.session_eligible(method, &args));
                assert!(!s.bindable(method, &args));
                assert!(!view.approve_read_poll(&s, owner, &p, &code, method, &args));
                assert!(!view.allowed_verified(&s, owner, &p, &code, method, &args));
            }
        }
        assert!(!view.is_plugin_session_trusted(&s, &p, &code_b(), 1));
        assert!(!view.is_plugin_session_trusted(&s, &p, &code, 1));
        let elevated = plugin("Vela", Some("0.25.1"), true);
        let r = scope_at(dir.path(), owner, &elevated, &code);
        assert!(!r.session_eligible("get_settings", &[]));
        assert!(!view.approve_plugin_session(&r, &elevated, &code, 1));
        assert!(!view.approve_read_poll(&r, owner, &elevated, &code, "get_settings", &[]));
    }

    #[test]
    fn wave9b_unknown_getters_and_privileged_calls_never_enter_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let owner = 76561198000010012;
        let control = plugin("Armada Control", Some("0.1.0"), true);
        let scope = scope_at(&root, owner, &control, &code_a());
        let epoch = scope.epoch().unwrap();
        let mut session = SessionGrants::new();
        for method in [
            "get_future_capability", "read_journal", "get_catalog",
            "get_npu_status", "set_npu_profile", "set_vela_service_enabled", "set_tdp",
            "run_as_root", "reboot", "switchToDesktop", "clearCache",
            "stopSSHService", "set_ssh_enabled", "external_update", "check_updates",
        ] {
            assert!(!session.approve_read_poll(&scope, owner, &control, &code_a(), method, &[]), "{method}");
            assert!(!session.allowed_verified(&scope, owner, &control, &code_a(), method, &[]));
            assert!(!scope.bindable(method, &[]), "{method}");
            assert_eq!(scope.remember(method, &[], epoch, || true), Err(RememberError::Failed));
            assert!(!scope.allowed_verified(owner, &control, &code_a(), method, &[]));
        }
        // get_initial_config with arguments or from another plugin/version must never enter a session.
        for bad_args in [vec![json!(1)], vec![json!({})]] {
            assert!(!session.approve_read_poll(&scope, owner, &control, &code_a(), "get_initial_config", &bad_args));
            assert!(!session.allowed_verified(&scope, owner, &control, &code_a(), "get_initial_config", &bad_args));
            assert!(!scope.reusable("get_initial_config", &bad_args));
            assert!(!scope.bindable("get_initial_config", &bad_args));
        }
        let other_ver = plugin("Armada Control", Some("0.2.0"), true);
        let other_scope = scope_at(&root, owner, &other_ver, &code_a());
        assert!(!other_scope.session_eligible("get_initial_config", &[]));
        assert!(!session.approve_read_poll(&other_scope, owner, &other_ver, &code_a(), "get_initial_config", &[]));
        assert_eq!(session.len(), 0);
        // Exact zero-arg Armada Control 0.1.0 get_initial_config [] enters view-scoped session trust only,
        // while staying non-readonly (redacted), non-reusable, non-bindable, and never persisted.
        assert!(super::super::loader::standard::HostSafetyPolicy::is_non_readonly_getter("Armada Control", "get_initial_config"));
        assert!(scope.session_eligible("get_initial_config", &[]));
        assert!(!scope.reusable("get_initial_config", &[]));
        assert!(!scope.bindable("get_initial_config", &[]));
        assert_eq!(scope.remember("get_initial_config", &[], epoch, || true), Err(RememberError::Failed));
        assert!(session.approve_read_poll(&scope, owner, &control, &code_a(), "get_initial_config", &[]));
        assert!(session.allowed_verified(&scope, owner, &control, &code_a(), "get_initial_config", &[]));
        assert!(!session.allowed_verified(&scope, owner, &control, &code_a(), "get_initial_config", &[json!(1)]));
        let mut vela = plugin("Vela", Some("0.25.1"), false);
        vela.loaded_version = vela.version.clone();
        let vscope = scope_at(&root, owner, &vela, &code_a());
        assert!(!vscope.session_eligible("get_initial_config", &[]));
        assert!(!session.approve_read_poll(&vscope, owner, &vela, &code_a(), "get_initial_config", &[]));
        let mode = [json!("eco"), json!(true)];
        assert!(!vscope.bindable("set_npu_power_mode", &mode));
        assert!(!session.approve_read_poll(&vscope, owner, &vela, &code_a(), "set_npu_power_mode", &mode));
        assert!(!session.allowed_verified(&vscope, owner, &vela, &code_a(), "set_npu_power_mode", &mode));
        let npu = plugin("Odin3 NPU Power", Some("0.1.1"), true);
        assert!(scope_in(root.clone(), owner, &npu, &code_a(), false).is_none());
        assert!(!session.approve_read_poll(&scope, owner, &npu, &code_a(), "get_fans_state", &[]));
    }

    #[test]
    fn p01b_08_and_p09b_10_upgrade_and_outbound_report_methods_cannot_be_persisted() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let root = dir.path().join("config");
        let owner = 76561198000000777u64;
        let vela = plugin("Vela", Some("0.25.1"), false);
        let scope = scope_at(&root, owner, &vela, &code_a());
        let basis = scope.epoch().expect("epoch");
        let mut session = SessionGrants::new();

        for method in [
            "upgrade_core",
            "apply_update",
            "download_update",
            "upload_diagnostic_report",
            "send_diagnostics",
            "submit_report",
            "upload_logs",
        ] {
            assert!(!scope.bindable(method, &[]), "{method} must not be bindable");
            assert!(
                scope.remember(method, &[], basis, || true).is_err(),
                "{method} must never be remembered permanently"
            );
            assert!(
                !session.approve_read_poll(&scope, owner, &vela, &code_a(), method, &[]),
                "{method} must never receive a session grant"
            );
        }
        // Native one-shot review remains available; these grants never persist.
        assert!(!scope.bindable("update_state", &[]));
    }

    #[test]
    fn wave9b_legacy_high_impact_grant_cannot_replay_but_can_still_be_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let owner = 76561198000010013;
        let p = plugin("Synthetic Plugin", Some("1.0"), false);
        let scope = scope_at(&root, owner, &p, &code_a());
        let epoch = scope.epoch().unwrap();
        let id = scope.grant_id("stop_ssh", &[]).unwrap();
        let legacy = json!({
            "format": FORMAT_VERSION, "owner_tag": owner_hash(owner), "epoch": epoch,
            "records": [{"id": id, "name": p.name, "version": "1.0",
                         "api_version": 1, "root": false, "code": code_a(), "method": "stop_ssh"}]
        });
        fs::write(owner_path(&root, owner), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(list_in(&root, owner).unwrap().len(), 1);
        assert!(!scope.bindable("stop_ssh", &[]));
        assert!(!scope.allowed_verified(owner, &p, &code_a(), "stop_ssh", &[]));
        assert_eq!(scope.revoke_method_outcome("stop_ssh", &[]), RevokeOutcome::Removed);
        assert!(list_in(&root, owner).unwrap().is_empty());
    }

    #[test]
    fn known_method_hint_never_assumes_a_prefix_is_read_only() {
        for method in ["get_fans_state", "get_rgb", "get_catalog", "get_settings", "get_status"] {
            assert!(is_read_poll_method(method), "{method}");
        }
        for method in ["load_config", "getPanelState", "fetch_profiles",
                       "get_delete_all", "check_update", "set_npu_power_mode", "set_rgb"] {
            assert!(!is_read_poll_method(method), "{method}");
        }
    }

    #[test]
    fn wave41b_armada_control_get_rgb_session_read_only_never_set_rgb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let owner = 76561198000041002;
        let armada = plugin("Armada Control", Some("0.1.0"), true);
        let scope = scope_at(&root, owner, &armada, &code_a());
        let mut session = SessionGrants::new();

        assert!(armada_tab_read("Armada Control", Some("0.1.0"), "get_rgb"));
        assert!(scope.session_eligible("get_rgb", &[]));
        assert!(session.approve_read_poll(&scope, owner, &armada, &code_a(), "get_rgb", &[]));
        assert!(session.allowed_verified(&scope, owner, &armada, &code_a(), "get_rgb", &[]));
        assert!(!scope.session_eligible("get_rgb", &[json!(1)]));
        assert!(!session.approve_read_poll(&scope, owner, &armada, &code_a(), "get_rgb", &[json!(1)]));

        assert!(!armada_tab_read("Armada Control", Some("0.1.0"), "set_rgb"));
        assert!(!scope.session_eligible("set_rgb", &[]));
        assert!(!session.approve_read_poll(&scope, owner, &armada, &code_a(), "set_rgb", &[]));
        let write_args = vec![json!({"enabled": true, "brightness": 80})];
        assert!(!scope.session_eligible("set_rgb", &write_args));
        assert!(!session.approve_read_poll(&scope, owner, &armada, &code_a(), "set_rgb", &write_args));
    }

    #[test]
    fn local_action_capability_manifest_is_exact_for_the_five_authorized_plugins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let owner = 76561198077775001u64;
        let args = vec![json!({"value": 1})];
        for (name, version, root_bit, method) in [
            ("Armada Control", "0.1.0", true, "set_fan_curve"),
            ("Armada Store", "0.2.0", true, "install_game"),
            ("Armada Emulation", "0.1.2", false, "set_compat_config"),
            ("Vela", "0.25.1", false, "set_game_settings"),
            ("Decky Clash ARM64", "1.3.4", false, "set_mode"),
        ] {
            let p = plugin(name, Some(version), root_bit);
            let scope = scope_at(&root, owner, &p, &code_a());
            assert!(scope.local_action_eligible(owner, &p, method, &args), "{name} {method}");
            assert!(!scope.local_action_eligible(owner + 1, &p, method, &args));
            assert!(!scope.local_action_eligible(0, &p, method, &args));
            let wrong_version = Plugin { version: Some("9.9.9".into()), ..p.clone() };
            assert!(!scope.local_action_eligible(owner, &wrong_version, method, &args));
            let wrong_api = Plugin { api_version: Some(2), ..p.clone() };
            assert!(!scope.local_action_eligible(owner, &wrong_api, method, &args));
            let flipped_root = Plugin { root: !root_bit, ..p.clone() };
            assert!(!scope.local_action_eligible(owner, &flipped_root, method, &args));
            let stale = Plugin { loaded_version: Some("0.0.1".into()), ..p.clone() };
            assert!(!scope.local_action_eligible(owner, &stale, method, &args));
            for status in [Status::Unknown, Status::Missing, Status::Disabled] {
                let inactive = Plugin { status, ..p.clone() };
                assert!(!scope.local_action_eligible(owner, &inactive, method, &args));
            }
            // The coarse capability check names the method domain; the minted
            // permit (not this predicate) pins the exact argument values.
            assert!(scope.local_action_eligible(owner, &p, method, &[json!({"value": 2})]));
            assert!(!scope.local_action_eligible(owner, &p, method, &[json!("bad\u{202e}text")]));
            assert!(!scope.local_action_eligible(owner, &p, method,
                &[json!({"path": "/run/vela-npu/power/mode"})]));
        }
        let unlisted = plugin("PowerTools", Some("1.0.0"), false);
        let unlisted_scope = scope_at(&root, owner, &unlisted, &code_a());
        assert!(!unlisted_scope.local_action_eligible(owner, &unlisted, "set_fan", &args));

        let armada = plugin("Armada Control", Some("0.1.0"), true);
        let armada_scope = scope_at(&root, owner, &armada, &code_a());
        for method in [
            "set_companion_locked", "get_initial_config", "upload_diagnostic_report",
            "upgrade_core", "kill_process",
        ] {
            assert!(!armada_scope.local_action_eligible(owner, &armada, method, &args), "{method}");
        }
        let vela = plugin("Vela", Some("0.25.1"), false);
        let vela_scope = scope_at(&root, owner, &vela, &code_a());
        for method in [
            "set_npu_power_mode", "set_npu_profile", "set_vela_service_enabled",
            "npu_update_status", "check_npu_update", "get_npu_update_status",
        ] {
            assert!(!vela_scope.local_action_eligible(owner, &vela, method, &args), "{method}");
        }
    }

    #[test]
    fn local_action_permit_is_single_use_context_bound_and_revocation_aware() {
        use std::time::{Duration, Instant as StdInstant};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let (mut p, bundle) = super::super::bundle::fixture_install(&home, "Vela", "0.25.1", false).unwrap();
        p.status = Status::Loaded;
        p.loaded_version = Some("0.25.1".into());
        let fingerprint = bundle.grant_fingerprint().expect("bundle fingerprint");
        let root = tmp.path().join("config");
        let owner = 76561198077775002u64;
        let scope = scope_at(&root, owner, &p, &fingerprint);
        let epoch = scope.epoch().unwrap();
        let bundle = Arc::new(bundle);
        let generation = Arc::new(AtomicU64::new(7));
        let method = "set_game_settings";
        let args = vec![json!({"volume": 50})];
        let mint = |generation_now: u64, until: StdInstant| {
            scope.local_action_permit(
                owner, &p, Arc::clone(&bundle), Some(epoch), Arc::clone(&generation), generation_now,
                3, Some(100), Some(200), until, method, &args,
            ).unwrap()
        };
        let until = StdInstant::now() + Duration::from_secs(60);
        let permit = mint(7, until);
        assert_eq!(permit.context_generation(), 3);
        assert!(permit.matches_context(3, Some(100), Some(200)));
        assert!(!permit.matches_context(4, Some(100), Some(200)));
        assert!(!permit.matches_context(3, Some(101), Some(200)));
        assert!(!permit.matches_context(3, Some(100), Some(201)));
        assert!(!permit.matches_context(3, None, Some(200)));
        assert!(permit.matches_call("Vela", "0.25.1", 1, false, method, &args));
        assert!(!permit.matches_call("Vela", "0.25.1", 1, false, method, &[json!({"volume": 51})]));
        assert!(!permit.matches_call("Vela", "0.25.1", 1, false, "set_rgb", &args));
        assert!(!permit.matches_call("Vela", "0.25.2", 1, false, method, &args));
        assert!(!permit.matches_call("Vela", "0.25.1", 2, false, method, &args));
        assert!(!permit.matches_call("Vela", "0.25.1", 1, true, method, &args));
        assert!(permit.revalidate());
        assert!(permit.commit());
        assert!(permit.is_consumed());
        assert!(!permit.commit());
        assert!(!permit.is_live());
        assert!(!permit.matches_call("Vela", "0.25.1", 1, false, method, &args));
        assert!(!permit.revalidate());

        // A generation bump (page transition / account or game change) kills
        // tickets minted for the previous generation.
        let stale = mint(7, until);
        assert!(stale.revalidate());
        generation.fetch_add(1, Ordering::AcqRel);
        assert!(!stale.is_live());
        assert!(!stale.revalidate());
        assert!(!stale.commit());
        generation.store(7, Ordering::Release);

        // Expiry is a monotonic deadline, not a reusable token.
        let expired = mint(7, StdInstant::now());
        assert!(!expired.is_live());
        assert!(!expired.revalidate());
        assert!(!expired.commit());

        // Revocation (even of an unrelated record id) advances the persisted
        // epoch; a ticket minted before it can no longer revalidate or commit.
        let fresh = mint(7, StdInstant::now() + Duration::from_secs(60));
        assert!(fresh.revalidate());
        assert_eq!(revoke_in_outcome(&root, owner, &"c".repeat(64)), RevokeOutcome::NotFound);
        assert!(!fresh.revalidate());
        assert!(!fresh.commit());
        let after = mint(7, StdInstant::now() + Duration::from_secs(60));
        assert!(!after.revalidate(), "an old epoch can never mint a usable ticket");
    }

    #[test]
    fn wave50_lsfg_scoped_capability_is_exact() {
        use super::super::loader::standard::{Access, HostSafetyPolicy as Policy};
        use std::time::{Duration, Instant as StdInstant};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let (mut live, bundle) =
            super::super::bundle::fixture_install(&home, LSFG_PLUGIN, LSFG_VERSION, true).unwrap();
        live.status = Status::Loaded;
        live.loaded_version = Some(LSFG_VERSION.into());
        let fingerprint = bundle.grant_fingerprint().expect("bundle fingerprint");
        let root = tmp.path().join("config");
        let owner = 76561198077775053u64;
        let game = 553420u32;
        let scope = scope_at(&root, owner, &live, &fingerprint);
        let get = vec![json!(game)];
        let set = vec![json!(game), json!("lsfg"), json!(true), json!(game)];
        let update = vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("lsfg"), json!(game)];

        // The old classification is preserved for every other path.
        assert!(Policy::is_non_readonly_getter(LSFG_PLUGIN, "get_panel_state"));
        assert_eq!(Policy::session_access(LSFG_PLUGIN, "get_panel_state", &get, true), Access::Confirm);
        // No persisted or session grant can be created for any LSFG method.
        for (method, args) in [
            ("get_panel_state", &get), ("set_section_override", &set), ("update_settings", &update),
        ] {
            assert!(!scope.reusable(method, args), "{method}");
            assert!(!scope.bindable(method, args), "{method}");
            assert!(!scope.session_eligible(method, args), "{method}");
        }

        // Positive: the getter is a host snapshot for the confirmed game and
        // never a Loader ticket; the two setters may mint exact action tickets.
        assert!(scope.lsfg_panel_snapshot_eligible(owner, &live, &get, Some(game)));
        assert!(!scope.lsfg_local_action_eligible(owner, &live, "get_panel_state", &get, Some(game)));
        assert!(scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, Some(game)));
        assert!(scope.lsfg_local_action_eligible(owner, &live, "update_settings", &update, Some(game)));
        assert!(scope.lsfg_local_action_eligible(owner, &live, "update_settings",
            &[json!(game), json!({"fg_enabled": true}), json!(false), json!("lsfg"), json!(game)], Some(game)));

        // Getter arguments: exactly one positive u32 equal to the active game.
        for bad in [
            vec![json!(0)], vec![json!(-1)], vec![json!(553420.0)], vec![json!("553420")],
            vec![json!(true)], vec![json!(null)], vec![json!(u64::from(u32::MAX) + 1)],
            vec![], vec![json!(game), json!(game)], vec![json!({"app_id": game})],
            vec![json!(game), json!("x")],
        ] {
            assert!(!scope.lsfg_panel_snapshot_eligible(owner, &live, &bad, Some(game)), "{bad:?}");
        }
        assert!(!scope.lsfg_panel_snapshot_eligible(owner, &live, &get, Some(game + 1)));
        assert!(!scope.lsfg_panel_snapshot_eligible(owner, &live, &get, None));
        assert!(!scope.lsfg_panel_snapshot_eligible(owner, &live, &[json!(0)], Some(0)));

        // Section override: only appid == view_appid == active game, "lsfg",
        // and enabling. Everything else (including reset/disable) is reviewed.
        for bad in [
            vec![json!(0), json!("lsfg"), json!(true), json!(0)],
            vec![json!(game), json!("lsfg"), json!(true), json!(game + 1)],
            vec![json!(game + 1), json!("lsfg"), json!(true), json!(game + 1)],
            vec![json!(game), json!("lsfg"), json!(false), json!(game)],
            vec![json!(game), json!("sgsr"), json!(true), json!(game)],
            vec![json!(game), json!("opt"), json!(true), json!(game)],
            vec![json!(game), json!(""), json!(true), json!(game)],
            vec![json!(game), json!("LSFG"), json!(true), json!(game)],
            vec![json!(game), json!("unknown"), json!(true), json!(game)],
            vec![json!(game), json!("lsfg"), json!(1), json!(game)],
            vec![json!(game), json!("lsfg"), json!("true"), json!(game)],
            vec![json!(game), json!("lsfg"), json!(true), json!(game), json!(true)],
            vec![json!(game), json!("lsfg"), json!(true)],
            vec![json!(553420.0), json!("lsfg"), json!(true), json!(game)],
            vec![json!("553420"), json!("lsfg"), json!(true), json!(game)],
        ] {
            assert!(!scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &bad, Some(game)), "{bad:?}");
        }
        assert!(!scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, Some(game + 1)));
        assert!(!scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, None));

        // update_settings: one reviewed scalar field only. No global apply,
        // no path, no second field, no batch, no other section, no differing id.
        for bad in [
            vec![json!(0), json!({"fg_enabled": false}), json!(false), json!("lsfg"), json!(0)],
            vec![json!(game), json!({"fg_enabled": false}), json!(true), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("lsfg"), json!(game + 1)],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("sgsr"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("opt"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("unknown"), json!(game)],
            vec![json!(game), json!({}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false, "multiplier": 3}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false, "dll_path": "/tmp/x.dll"}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"dll_path": "/tmp/x.dll"}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": 1}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": "false"}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": null}), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!([{"fg_enabled": false}]), json!(false), json!("lsfg"), json!(game)],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("lsfg")],
            vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("lsfg"), json!(game), json!(1)],
            vec![json!(game), json!({"fg_enabled": false}), json!(0), json!("lsfg"), json!(game)],
        ] {
            assert!(!scope.lsfg_local_action_eligible(owner, &live, "update_settings", &bad, Some(game)), "{bad:?}");
        }
        assert!(!scope.lsfg_local_action_eligible(owner, &live, "update_settings", &update, Some(game + 1)));
        assert!(!scope.lsfg_local_action_eligible(owner, &live, "update_settings", &update, None));

        // Every other LSFG method stays outside this capability.
        for method in [
            "reset_game_override", "set_ui_language", "rescan_dll", "clean_system_resources",
            "measure_panel_refresh", "calibrate_panel_refresh", "save_panel_refresh",
            "restore_panel_refresh", "step_panel_refresh", "end_task", "list_tasks",
            "set_section_override ", "SET_SECTION_OVERRIDE", "update_settings2",
            "patch_tweaks", "_uninstall", "set_global", "get_global",
        ] {
            assert!(!scope.lsfg_local_action_eligible(owner, &live, method, &update, Some(game)), "{method}");
        }

        // Runtime identity: the compiled pin plus the live Loader Loaded
        // snapshot (name, version, loaded version, API, root, status) and the
        // verified fingerprint. A historical install record is not enough.
        let other_name = plugin("PowerTools", Some(LSFG_VERSION), true);
        assert!(!scope.lsfg_local_action_eligible(owner, &other_name, "set_section_override", &set, Some(game)));
        assert!(!scope.lsfg_panel_snapshot_eligible(owner, &other_name, &get, Some(game)));
        let wrong_version = Plugin { version: Some("1.0.4-motion862.research.1".into()),
            loaded_version: Some("1.0.4-motion862.research.1".into()), ..live.clone() };
        assert!(!scope.lsfg_local_action_eligible(owner, &wrong_version, "set_section_override", &set, Some(game)));
        let stale_loaded = Plugin { loaded_version: Some("0.0.1".into()), ..live.clone() };
        assert!(!scope.lsfg_local_action_eligible(owner, &stale_loaded, "set_section_override", &set, Some(game)));
        let unloaded = Plugin { loaded_version: None, ..live.clone() };
        assert!(!scope.lsfg_local_action_eligible(owner, &unloaded, "set_section_override", &set, Some(game)));
        let wrong_api = Plugin { api_version: Some(2), ..live.clone() };
        assert!(!scope.lsfg_local_action_eligible(owner, &wrong_api, "set_section_override", &set, Some(game)));
        let not_root = Plugin { root: false, ..live.clone() };
        assert!(!scope.lsfg_local_action_eligible(owner, &not_root, "set_section_override", &set, Some(game)));
        for status in [Status::Unknown, Status::Missing, Status::Disabled] {
            let inactive = Plugin { status, ..live.clone() };
            assert!(!scope.lsfg_local_action_eligible(owner, &inactive, "set_section_override", &set, Some(game)));
        }
        assert!(!scope.lsfg_local_action_eligible(0, &live, "set_section_override", &set, Some(game)));
        assert!(!scope.lsfg_local_action_eligible(owner + 1, &live, "set_section_override", &set, Some(game)));
        let wrong_scope = scope_at(&root, owner, &wrong_version, &fingerprint);
        assert!(!wrong_scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, Some(game)));
        let wrong_scope = scope_at(&root, owner, &not_root, &fingerprint);
        assert!(!wrong_scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, Some(game)));
        let wrong_scope = scope_at(&root, owner, &wrong_api, &fingerprint);
        assert!(!wrong_scope.lsfg_local_action_eligible(owner, &live, "set_section_override", &set, Some(game)));

        // Permit minting: exact game context, view generation, revocation
        // epoch and the verified bundle fingerprint all still apply.
        let bundle = Arc::new(bundle);
        let generation = Arc::new(AtomicU64::new(7));
        let epoch = scope.epoch().unwrap();
        let until = StdInstant::now() + Duration::from_secs(60);
        let mint = |method: &str, args: &[serde_json::Value], running: Option<u64>, viewed: Option<u64>| {
            scope.local_action_permit(
                owner, &live, Arc::clone(&bundle), Some(epoch), Arc::clone(&generation), 7, 3,
                running, viewed, until, method, args,
            )
        };
        let permit = mint("set_section_override", &set, Some(game as u64), Some(game as u64)).expect("permit");
        assert!(permit.matches_context(3, Some(game as u64), Some(game as u64)));
        assert!(!permit.matches_context(4, Some(game as u64), Some(game as u64)));
        assert!(!permit.matches_context(3, Some(game as u64 + 1), Some(game as u64)));
        assert!(permit.matches_call(LSFG_PLUGIN, LSFG_VERSION, 1, true, "set_section_override", &set));
        assert!(!permit.matches_call(LSFG_PLUGIN, LSFG_VERSION, 1, false, "set_section_override", &set));
        assert!(mint("update_settings", &update, Some(game as u64), Some(game as u64)).is_some());
        assert!(mint("get_panel_state", &get, Some(game as u64), Some(game as u64)).is_none());
        assert!(mint("set_section_override", &set, Some(game as u64), Some(game as u64 + 1)).is_none());
        assert!(mint("set_section_override", &set, None, None).is_none());
        assert!(mint("set_section_override", &set, Some(0), Some(0)).is_none());
        assert!(mint("reset_game_override", &get, Some(game as u64), Some(game as u64)).is_none());
        generation.fetch_add(1, Ordering::AcqRel);
        assert!(!permit.revalidate(), "a view generation bump kills the ticket");
        generation.store(7, Ordering::Release);
        assert!(permit.revalidate());
        assert_eq!(revoke_in_outcome(&root, owner, &"c".repeat(64)), RevokeOutcome::NotFound);
        assert!(!permit.revalidate(), "a revocation epoch bump kills the ticket");
        let fresh = mint("update_settings", &update, Some(game as u64), Some(game as u64)).unwrap();
        assert!(!fresh.revalidate(), "an old epoch can never mint a usable ticket");
        let current_epoch = scope.epoch().unwrap();
        assert_ne!(current_epoch, epoch);
        let current = scope.local_action_permit(
            owner, &live, Arc::clone(&bundle), Some(current_epoch), Arc::clone(&generation), 7, 3,
            Some(game as u64), Some(game as u64), until, "update_settings", &update,
        ).unwrap();
        assert!(current.revalidate());
        // A changed bundle (wrong package/fingerprint) invalidates the ticket.
        fs::write(home.join("homebrew/plugins/lsfg-vk-+-sgsr/dist/index.js"), b"export default 2;").unwrap();
        assert_eq!(bundle.grant_fingerprint(), None);
        assert!(!current.revalidate());
        assert!(!current.commit());
    }
}
