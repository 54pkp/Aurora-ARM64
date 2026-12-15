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

use super::inventory::{Plugin, Status, displayable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const FORMAT_VERSION: u32 = 1;
const MAX_RECORDS: usize = 256;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_ARGS_BYTES: usize = 64 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const NPU: &str = "Odin3 NPU Power";

const GRANTS_DIR: &CStr = c"decky-grants";
const OWNER_DOMAIN: &[u8] = b"aurora.decky.grants.owner.v1\0";
const RECORD_DOMAIN: &[u8] = b"aurora.decky.grants.record.v1\0";

static STORE_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub(super) fn revoke(owner: u64, id: &str) -> bool {
    if client::store::preview_root().is_some() {
        return false;
    }
    revoke_in(&client::store::config_dir(), owner, id)
}

impl Scope {
    /// True only for a record that binds exactly this owner, plugin identity
    /// and version, verified code fingerprint, method and canonical arguments.
    pub(super) fn allowed(&self, method: &str, args: &[serde_json::Value]) -> bool {
        if self.preview_blocked() {
            return false;
        }
        let Some(id) = self.record_id(method, args) else {
            return false;
        };
        let Ok(_guard) = STORE_LOCK.lock() else {
            return false;
        };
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
        !self.preview_blocked() && self.record_id(method, args).is_some()
    }

    /// Current revocation epoch. `Some(0)` means no store exists yet; `None`
    /// means the store exists but cannot be verified, so writes must fail.
    pub(super) fn epoch(&self) -> Option<u64> {
        if self.preview_blocked() {
            return None;
        }
        epoch_in(&self.config_root, self.owner)
    }

    /// Persist a permanent permission if nothing was revoked after `basis` was
    /// observed and `valid` still holds immediately before the atomic rename.
    pub(super) fn remember(
        &self,
        method: &str,
        args: &[serde_json::Value],
        basis: u64,
        valid: impl Fn() -> bool,
    ) -> Result<Saved, RememberError> {
        if self.preview_blocked() {
            return Err(RememberError::Failed);
        }
        let Some(id) = self.record_id(method, args) else {
            return Err(RememberError::Failed);
        };
        let _guard = STORE_LOCK.lock().map_err(|_| RememberError::Failed)?;
        let locked = open_locked_dir(&self.config_root, true, true)
            .map_err(|_| RememberError::Failed)?
            .ok_or(RememberError::Failed)?;
        if !valid() {
            return Err(RememberError::Failed);
        }
        let existing = load_at(&locked.dir, self.owner).map_err(|_| RememberError::Failed)?;
        let mut file = existing.unwrap_or_else(|| StoredFile {
            format: FORMAT_VERSION,
            owner_tag: owner_hash(self.owner),
            epoch: 0,
            records: Vec::new(),
        });
        // A revoke commits a strictly larger epoch under the same exclusive
        // lock. Any save authorized before that revoke observes the mismatch
        // and refuses to write, so a revoked permission cannot come back.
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

    /// Revoke the record matching exactly this request, if one exists. Returns
    /// whether a record was removed. Explicit denial uses this to win over a
    /// concurrent save for the same request.
    pub(super) fn revoke_method(&self, method: &str, args: &[serde_json::Value]) -> bool {
        if self.preview_blocked() {
            return false;
        }
        let Some(id) = self.record_id(method, args) else {
            return false;
        };
        revoke_in(&self.config_root, self.owner, &id)
    }

    fn preview_blocked(&self) -> bool {
        self.check_preview && client::store::preview_root().is_some()
    }

    fn matches(&self, r: &StoredRecord, id: &str, method: &str) -> bool {
        r.id == id
            && r.name == self.name
            && r.version == self.version
            && r.api_version == self.api_version
            && r.root == self.root
            && r.code == self.code
            && r.method == method
    }

    fn record_id(&self, method: &str, args: &[serde_json::Value]) -> Option<String> {
        if !valid_method(method) {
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
    if owner == 0 || !valid_hex64(code) || !displayable(&p.name) || p.name == NPU || has_npu_token(&p.name) {
        return None;
    }
    if p.api_version != Some(1) {
        return None;
    }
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
        api_version: 1,
        root: p.root,
        code: code.to_owned(),
    })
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

fn epoch_in(config_root: &Path, owner: u64) -> Option<u64> {
    if owner == 0 {
        return None;
    }
    let _guard = STORE_LOCK.lock().ok()?;
    let Some(locked) = open_locked_dir(config_root, false, false).ok()? else {
        return Some(0);
    };
    match load_at(&locked.dir, owner) {
        Ok(Some(file)) => Some(file.epoch),
        Ok(None) => Some(0),
        Err(()) => None,
    }
}

fn revoke_in(config_root: &Path, owner: u64, id: &str) -> bool {
    if owner == 0 || !valid_hex64(id) {
        return false;
    }
    let Ok(_guard) = STORE_LOCK.lock() else {
        return false;
    };
    let Ok(Some(locked)) = open_locked_dir(config_root, false, true) else {
        return false;
    };
    let Ok(Some(mut file)) = load_at(&locked.dir, owner) else {
        return false;
    };
    let before = file.records.len();
    file.records.retain(|r| r.id != id);
    if file.records.len() == before {
        return false;
    }
    // Keep the file (even when empty) so the epoch remains monotonic. Deleting
    // it would reset the counter and let a stale in-flight save commit again.
    let Some(epoch) = file.epoch.checked_add(1) else {
        return false;
    };
    file.epoch = epoch;
    save_at(&locked.dir, owner, &file, &|| true).is_ok()
}

fn valid_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// Only the exact method accepted by the Loader session may be bound: an ASCII
// identifier with no wildcard, no NPU control and no Unicode confusables.
fn valid_method(method: &str) -> bool {
    let bytes = method.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.len() <= 96
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && !has_npu_token(method)
}

// Reject identifiers that could address the read-only NPU plugin or its
// power/profile controls, including camelCase variants. Token boundaries
// avoid false positives such as "input".
fn has_npu_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        while start < bytes.len() && !bytes[start].is_ascii_alphanumeric() {
            start += 1;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            if end > start {
                let prev = bytes[end - 1];
                let curr = bytes[end];
                let next_lower = bytes.get(end + 1).is_some_and(u8::is_ascii_lowercase);
                if (prev.is_ascii_lowercase() && curr.is_ascii_uppercase())
                    || (prev.is_ascii_digit() && curr.is_ascii_alphabetic())
                    || (prev.is_ascii_uppercase() && curr.is_ascii_uppercase() && next_lower)
                {
                    break;
                }
            }
            end += 1;
        }
        if end > start {
            let token = &s[start..end];
            if token.len() >= 3
                && token[..3].eq_ignore_ascii_case("npu")
                && token[3..].bytes().all(|b| b.is_ascii_digit())
            {
                return true;
            }
        }
        start = end;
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
            let text = n.to_string();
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
    if file.format != FORMAT_VERSION || file.owner_tag != owner_hash(owner) || file.records.len() > MAX_RECORDS {
        return Err(());
    }
    let mut ids = HashSet::with_capacity(file.records.len());
    for r in &file.records {
        if !valid_hex64(&r.id)
            || !ids.insert(r.id.as_str())
            || !displayable(&r.name)
            || r.name == NPU
            || has_npu_token(&r.name)
            || !valid_hex64(&r.code)
            || !valid_method(&r.method)
            || !displayable(&r.version)
            || r.api_version != 1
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
        assert_eq!(basis_a, 0);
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

        let mut api2 = plugin("Good", Some("1.0"), false);
        api2.api_version = Some(2);
        assert!(scope_in(root.clone(), 7, &api2, &code_a(), false).is_none());

        let v1_user = plugin("Tuner", Some("1.0"), false);
        let s1 = scope_at(&root, 7, &v1_user, &code_a());
        let basis = s1.epoch().unwrap();
        assert_eq!(s1.remember("set_tdp", &[json!(15)], basis, || true), Ok(Saved::Added));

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

        // Root permissions are recorded with the root flag for the UI warning.
        let root_p = plugin("FanControl", Some("1.0"), true);
        let s_root = scope_at(&root, 7, &root_p, &code_a());
        let root_basis = s_root.epoch().unwrap();
        assert_eq!(s_root.remember("set_fan", &[json!(50)], root_basis, || true), Ok(Saved::Added));
        assert!(s_root.allowed("set_fan", &[json!(50)]));
        let entry = list_in(&root, 7)
            .unwrap()
            .into_iter()
            .find(|e| e.method == "set_fan")
            .expect("root record listed");
        assert!(entry.root);
        assert_eq!(entry.version, "1.0");
    }

    #[test]
    fn cancelled_or_expired_remember_never_commits_or_wipes_existing_grants() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), true);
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
        let p = plugin("FanControl", Some("2.1"), true);
        let s = scope_at(&root, 99, &p, &code_a());
        let old_basis = s.epoch().unwrap();

        assert_eq!(s.remember("set_fan", &[json!(50)], old_basis, || true), Ok(Saved::Added));
        let id = list_in(&root, 99).unwrap().remove(0).id;
        assert!(revoke_in(&root, 99, &id));
        assert_eq!(s.epoch(), Some(1));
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
        let fresh_basis = s.epoch().unwrap();
        assert_eq!(fresh_basis, 1);
        assert_eq!(s.remember("set_fan", &[json!(50)], fresh_basis, || true), Ok(Saved::Added));
        assert!(s.allowed("set_fan", &[json!(50)]));

        // Revoking a missing id changes neither records nor epoch.
        assert!(!revoke_in(&root, 99, &"f".repeat(64)));
        assert_eq!(s.epoch(), Some(1));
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
        assert_eq!(first.remember("set_profile", &args, 0, || true), Ok(Saved::Added));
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
        assert_eq!(basis, 0);

        assert!(s.bindable("set_tdp", &[json!(10)]));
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
        // epoch exactly once (a second attempt finds nothing to remove).
        assert!(s.revoke_method("set_tdp", &[json!(10)]));
        assert!(!s.revoke_method("set_tdp", &[json!(10)]));
        assert_eq!(s.epoch(), Some(1));
        assert!(!s.allowed("set_tdp", &[json!(10)]));
        assert!(s.allowed("set_tdp", &[json!(12)]));
        assert!(!s.revoke_method("set_*", &[json!(12)]));
        assert_eq!(s.epoch(), Some(1));
    }

    #[test]
    fn revoke_reload_and_fail_closed_on_tampering_or_untrusted_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config");
        let p = plugin("FanControl", Some("2.1"), true);
        let args = [json!(60)];

        let s = scope_at(&root, 99, &p, &code_a());
        assert_eq!(s.remember("set_fan", &args, 0, || true), Ok(Saved::Added));

        let reloaded = scope_at(&root, 99, &p, &code_a());
        assert!(reloaded.allowed("set_fan", &args));
        let entries = list_in(&root, 99).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "FanControl");
        assert_eq!(entries[0].version, "2.1");
        assert_eq!(entries[0].method, "set_fan");
        assert!(entries[0].root);

        assert!(revoke_in(&root, 99, &entries[0].id));
        assert!(!revoke_in(&root, 99, &entries[0].id));
        assert!(!reloaded.allowed("set_fan", &args));
        assert!(list_in(&root, 99).unwrap().is_empty());

        // Cross-owner file copy fails closed (owner tag and record id differ).
        let basis = reloaded.epoch().unwrap();
        assert_eq!(basis, 1);
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_ok());
        let path_99 = owner_path(&root, 99);
        let path_100 = owner_path(&root, 100);
        fs::copy(&path_99, &path_100).unwrap();
        fs::set_permissions(&path_100, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(list_in(&root, 100).is_none());

        // Permissive grant file fails closed.
        fs::set_permissions(&path_99, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(list_in(&root, 99).is_none());
        assert!(!reloaded.allowed("set_fan", &args));
        assert!(reloaded.remember("set_fan", &[json!(70)], basis, || true).is_err());

        // Corrupt JSON fails closed without wiping.
        fs::set_permissions(&path_99, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path_99, b"{corrupt").unwrap();
        assert!(list_in(&root, 99).is_none());
        assert!(!reloaded.allowed("set_fan", &args));
        assert!(!revoke_in(&root, 99, &entries[0].id));

        // Symlinked grant file fails closed.
        let decoy = tmp.path().join("decoy.json");
        fs::write(&decoy, b"{}").unwrap();
        fs::remove_file(&path_99).unwrap();
        symlink(&decoy, &path_99).unwrap();
        assert!(list_in(&root, 99).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());

        // Permissive grant directory fails closed.
        fs::remove_file(&path_99).unwrap();
        fs::set_permissions(&root.join("decky-grants"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(list_in(&root, 99).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());
        fs::set_permissions(&root.join("decky-grants"), fs::Permissions::from_mode(0o700)).unwrap();

        // Permissive config root fails closed.
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(list_in(&root, 99).is_none());
        assert!(reloaded.remember("set_fan", &args, basis, || true).is_err());

        // Symlinked config root fails closed.
        let real_dir = tmp.path().join("real");
        DirBuilder::new().mode(0o700).create(&real_dir).unwrap();
        let link_root = tmp.path().join("link-config");
        symlink(&real_dir, &link_root).unwrap();
        let s_link = scope_in(link_root.clone(), 99, &p, &code_a(), false).unwrap();
        assert!(list_in(&link_root, 99).is_none());
        assert!(s_link.remember("set_fan", &args, 0, || true).is_err());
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
        assert_eq!(frozen, 1);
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
}
