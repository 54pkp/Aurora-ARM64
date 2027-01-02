//! Steam Game Mode Lock Screen / Family View PIN & Guest Boundary.
//!
//! Models controller-friendly PIN codes (digits `0..=9` plus Steam Deck quick-PIN
//! buttons `A`, `B`, `X`, `Y`, `LB`, `RB`, `LT`, `RT`), salted SHA-256 storage with
//! constant-time verification, exponential cooldown backoff after repeated failed
//! attempts, Family View surface gating, and log-safe redacted `Debug` output.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, hash_map::RandomState};
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum allowed PIN length (Steam Deck default is 4).
pub(crate) const MIN_PIN_LEN: usize = 4;
/// Maximum allowed PIN length.
pub(crate) const MAX_PIN_LEN: usize = 6;
/// Number of consecutive failed attempts before exponential cooldown engages.
pub(crate) const COOLDOWN_THRESHOLD: u32 = 3;
/// Schema version for serialized [`PinLockRecord`] configs.
pub(crate) const PIN_RECORD_VERSION: u32 = 2;
// Keep host data below MAX_PIN_FILE_BYTES even after many signed-in accounts.
const MAX_OWNER_BACKOFFS: usize = 128;

const HASH_DOMAIN: &[u8] = b"aurora.bigpicture.family_pin.v1:";
const SHA256_HEX_LEN: usize = 64;
const SALT_BYTES: usize = 16;
const MAX_PIN_FILE_BYTES: u64 = 64 * 1024;

static SALT_COUNTER: AtomicU64 = AtomicU64::new(1);
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// A single PIN input key: numeric digit `0..=9` or Steam Deck quick-PIN button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(crate) enum PinInputKey {
    Digit(u8),
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
}

impl PinInputKey {
    /// Construct a validated numeric digit key (`0..=9`).
    pub(crate) const fn digit(value: u8) -> Option<Self> {
        if value <= 9 {
            Some(Self::Digit(value))
        } else {
            None
        }
    }

    /// Returns `true` if this key is valid (`Digit` must be in `0..=9`).
    pub(crate) const fn is_valid(self) -> bool {
        self.canonical_byte().is_some()
    }

    /// Unique injective single-byte encoding for collision-free hashing.
    const fn canonical_byte(self) -> Option<u8> {
        match self {
            Self::Digit(d) if d <= 9 => Some(b'0' + d),
            Self::Digit(_) => None,
            Self::A => Some(b'A'),
            Self::B => Some(b'B'),
            Self::X => Some(b'X'),
            Self::Y => Some(b'Y'),
            Self::Lb => Some(b'l'),
            Self::Rb => Some(b'r'),
            Self::Lt => Some(b'L'),
            Self::Rt => Some(b'R'),
        }
    }

    /// Short display label suitable for on-screen PIN pad glyphs.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Digit(0) => "0",
            Self::Digit(1) => "1",
            Self::Digit(2) => "2",
            Self::Digit(3) => "3",
            Self::Digit(4) => "4",
            Self::Digit(5) => "5",
            Self::Digit(6) => "6",
            Self::Digit(7) => "7",
            Self::Digit(8) => "8",
            Self::Digit(9) => "9",
            Self::Digit(_) => "?",
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::Lb => "LB",
            Self::Rb => "RB",
            Self::Lt => "LT",
            Self::Rt => "RT",
        }
    }
}

/// Errors returned when constructing a [`PinCode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinValidationError {
    TooShort,
    TooLong,
    InvalidDigit,
    #[cfg(test)]
    InvalidCharacter,
}

/// A validated 4..=6 key PIN code.
///
/// `Debug` is intentionally redacted so plaintext PINs never appear in logs.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PinCode {
    keys: Vec<PinInputKey>,
}

impl PinCode {
    /// Validate and construct a [`PinCode`] from 4..=6 [`PinInputKey`] entries.
    pub(crate) fn new(keys: Vec<PinInputKey>) -> Result<Self, PinValidationError> {
        if keys.len() < MIN_PIN_LEN {
            return Err(PinValidationError::TooShort);
        }
        if keys.len() > MAX_PIN_LEN {
            return Err(PinValidationError::TooLong);
        }
        for key in &keys {
            if let PinInputKey::Digit(d) = *key
                && d > 9
            {
                return Err(PinValidationError::InvalidDigit);
            }
        }
        Ok(Self { keys })
    }

    /// Construct a numeric [`PinCode`] from an ASCII digit string of length 4..=6.
    #[cfg(test)]
    pub(crate) fn from_digits(digits: &str) -> Result<Self, PinValidationError> {
        let mut keys = Vec::with_capacity(digits.len());
        for ch in digits.chars() {
            if let Some(d) = ch.to_digit(10) {
                keys.push(PinInputKey::Digit(d as u8));
            } else {
                return Err(PinValidationError::InvalidCharacter);
            }
        }
        Self::new(keys)
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    fn canonical_bytes(&self) -> Vec<u8> {
        self.keys
            .iter()
            .filter_map(|k| k.canonical_byte())
            .collect()
    }
}

impl fmt::Debug for PinCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinCode")
            .field("len", &self.keys.len())
            .field("keys", &"<redacted>")
            .finish()
    }
}

/// Policy controlling when the lock screen engages and which surfaces are restricted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LockScreenPolicy {
    pub lock_on_wake: bool,
    pub lock_on_login: bool,
    pub lock_on_desktop_switch: bool,
    pub restrict_store_and_settings: bool,
}

impl Default for LockScreenPolicy {
    fn default() -> Self {
        Self {
            lock_on_wake: true,
            lock_on_login: true,
            lock_on_desktop_switch: true,
            restrict_store_and_settings: true,
        }
    }
}

/// Surfaces evaluated by Family View / Guest Boundary gating.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RestrictedSurface {
    Store,
    Settings,
    DesktopSwitch,
    #[cfg(test)]
    Library,
}

/// State of the [`PinLockController`] state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinLockState {
    Locked,
    Unlocked,
    CooldownUntil(u64),
}

/// Outcome returned by [`PinLockController::verify_pin`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinVerifyOutcome {
    /// No PIN is configured; session is unlocked.
    NotConfigured,
    /// PIN matched and the session is now unlocked.
    Unlocked,
    /// PIN did not match; cooldown not yet triggered.
    WrongPin { attempts_until_cooldown: u32 },
    /// PIN did not match and exponential cooldown is now active.
    WrongPinCooldown { cooldown_secs: u64 },
    /// Verification was rejected because an active cooldown has not expired yet.
    CooldownActive { remaining_secs: u64 },
    /// A mandatory prompt requires the exact current session/generation.
    ChallengeRequired,
}

/// Owner-specific history supplements (never replaces) the shared credential throttle.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct OwnerBackoff {
    failed_attempts: u32,
    cooldown_until_secs: Option<u64>,
}

/// Persistent JSON-serializable PIN & lock screen policy record.
///
/// Stores only a salted SHA-256 hex digest and salt — never raw plaintext PINs —
/// along with persisted brute-force backoff counters so cooldowns survive restarts.
/// `Debug` redacts salt and digest values so secrets never leak into logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PinLockRecord {
    #[serde(default = "default_record_version")]
    pub version: u32,
    #[serde(default)]
    pub policy: LockScreenPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin_salt_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin_hash_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin_len: Option<u8>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    failed_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cooldown_until_secs: Option<u64>,
    // The existing two top-level counters deliberately stay device-wide.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owners: BTreeMap<model::SteamId, OwnerBackoff>,
}

const fn default_record_version() -> u32 {
    1 // A missing version denotes the original, device-only record.
}

const fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

impl Default for PinLockRecord {
    fn default() -> Self {
        Self {
            version: PIN_RECORD_VERSION,
            policy: LockScreenPolicy::default(),
            pin_salt_hex: None,
            pin_hash_hex: None,
            pin_len: None,
            failed_attempts: 0,
            cooldown_until_secs: None,
            owners: BTreeMap::new(),
        }
    }
}

impl fmt::Debug for PinLockRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinLockRecord")
            .field("version", &self.version)
            .field("policy", &self.policy)
            .field(
                "pin_salt_hex",
                &if self.pin_salt_hex.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field(
                "pin_hash_hex",
                &if self.pin_hash_hex.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("pin_len", &self.pin_len)
            .field("failed_attempts", &self.failed_attempts)
            .field("cooldown_until_secs", &self.cooldown_until_secs)
            .finish()
    }
}

impl PinLockRecord {
    /// Create a record using an explicit hex salt (for deterministic tests).
    #[cfg(test)]
    pub(crate) fn with_salt(
        pin: &PinCode,
        salt_hex: impl Into<String>,
        policy: LockScreenPolicy,
    ) -> Self {
        let salt = salt_hex.into();
        let digest = hash_salted_pin(pin, &salt);
        Self {
            version: PIN_RECORD_VERSION,
            policy,
            pin_salt_hex: Some(salt),
            pin_hash_hex: Some(digest),
            pin_len: Some(pin.len() as u8),
            failed_attempts: 0,
            cooldown_until_secs: None,
            owners: BTreeMap::new(),
        }
    }

    /// Returns `true` when both salt and a well-formed 64-char SHA-256 hex digest exist.
    pub(crate) fn has_pin(&self) -> bool {
        match (&self.pin_salt_hex, &self.pin_hash_hex) {
            (Some(salt), Some(hash)) => !salt.is_empty() && is_valid_sha256_hex(hash),
            _ => false,
        }
    }

    /// Replace the stored PIN with a newly salted SHA-256 digest.
    pub(crate) fn set_pin(&mut self, pin: &PinCode) {
        let salt = generate_salt_hex();
        let digest = hash_salted_pin(pin, &salt);
        self.pin_salt_hex = Some(salt);
        self.pin_hash_hex = Some(digest);
        self.pin_len = Some(pin.len() as u8);
        self.failed_attempts = 0;
        self.cooldown_until_secs = None;
        self.owners.clear();
    }

    /// Remove the configured PIN digest and salt.
    pub(crate) fn clear_pin(&mut self) {
        self.pin_salt_hex = None;
        self.pin_hash_hex = None;
        self.pin_len = None;
        self.failed_attempts = 0;
        self.cooldown_until_secs = None;
        self.owners.clear();
    }

    /// Verify `candidate` against the stored salted SHA-256 digest in constant time.
    pub(crate) fn verify_pin(&self, candidate: &PinCode) -> bool {
        let (Some(salt), Some(expected_hex)) = (&self.pin_salt_hex, &self.pin_hash_hex) else {
            return false;
        };
        if salt.is_empty() || !is_valid_sha256_hex(expected_hex) {
            return false;
        }
        let actual_hex = hash_salted_pin(candidate, salt);
        let expected_lower = expected_hex.to_ascii_lowercase();
        constant_time_eq(actual_hex.as_bytes(), expected_lower.as_bytes())
    }

    fn owner_failure_count(&mut self, owner: Option<model::SteamId>) -> u32 {
        let Some(owner) = owner.filter(|id| *id != 0) else { return 0 };
        // A full owner table still uses the device throttle, never a fresh budget.
        if self.owners.len() >= MAX_OWNER_BACKOFFS && !self.owners.contains_key(&owner) {
            return 0;
        }
        let backoff = self.owners.entry(owner).or_default();
        backoff.failed_attempts = backoff.failed_attempts.saturating_add(1);
        backoff.failed_attempts
    }

    /// Serialize this record to pretty-printed JSON.
    pub(crate) fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserialize a [`PinLockRecord`] from JSON.
    pub(crate) fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// Authenticated application session only. No identity may be invented from
/// a PIN modal, a previous login or a persisted device credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PinSessionScope {
    pub(crate) owner: model::SteamId,
    pub(crate) session: u64,
}

impl PinSessionScope {
    pub(crate) fn new(owner: Option<model::SteamId>, session: u64) -> Option<Self> {
        let owner = owner.filter(|id| *id != 0)?;
        (session != 0).then_some(Self { owner, session })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MandatoryPinTrigger { Login, Wake }

/// A runtime-only challenge, never persisted or reused across session/wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MandatoryPinChallenge {
    pub(crate) scope: PinSessionScope,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MandatoryPinRequest {
    generation: u64,
    scope: Option<PinSessionScope>,
}

/// Provenance of the existing bounded PIN load, independent of the
/// historical fail-open presentation of an unconfigured controller. This
/// contains no credential, path or record contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinLoadEvidence { KnownAbsent, ValidRecord, Unknown }

/// Controller managing Lock Screen / Family View lock state, exponential cooldown
/// backoff, and surface gating.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinLockController {
    record: PinLockRecord,
    load_evidence: PinLoadEvidence,
    group_access_revision: u64,
    // Runtime only: a verification grant must never move to another owner.
    session_owner: Option<model::SteamId>,
    state: PinLockState,
    failed_attempts: u32,
    mandatory_generation: u64,
    mandatory: Option<MandatoryPinRequest>,
}

impl PinLockController {
    /// Create a controller from a persisted [`PinLockRecord`].
    pub(crate) fn from_record(mut record: PinLockRecord) -> Self {
        // v1 has no trustworthy owner. Never assign its failures to the first
        // account that appears, or allow that account to reset the device floor.
        if record.version < PIN_RECORD_VERSION {
            record.version = PIN_RECORD_VERSION;
        }
        if !record.has_pin() {
            record.failed_attempts = 0;
            record.cooldown_until_secs = None;
            record.owners.clear();
            return Self {
                record,
                load_evidence: PinLoadEvidence::Unknown,
                group_access_revision: 1,
                session_owner: None,
                state: PinLockState::Unlocked,
                failed_attempts: 0,
                mandatory_generation: 0,
                mandatory: None,
            };
        }

        let failed_attempts = record.failed_attempts;
        let state = if let Some(until) = record.cooldown_until_secs {
            PinLockState::CooldownUntil(until)
        } else if record.policy.lock_on_login {
            PinLockState::Locked
        } else {
            PinLockState::Unlocked
        };
        Self {
            record,
            load_evidence: PinLoadEvidence::Unknown,
            group_access_revision: 1,
            session_owner: None,
            state,
            failed_attempts,
            mandatory_generation: 0,
            mandatory: None,
        }
    }

    /// Create a controller from a persisted [`PinLockRecord`] and immediately
    /// advance the clock to `now_secs`.
    pub(crate) fn from_record_at(record: PinLockRecord, now_secs: u64) -> Self {
        let mut ctrl = Self::from_record(record);
        ctrl.tick(now_secs);
        ctrl
    }

    /// Create an unlocked controller with no PIN configured.
    pub(crate) fn unconfigured() -> Self {
        Self::from_record(PinLockRecord::default())
    }

    /// Resolve the Aurora-local Family View PIN store path:
    /// `$XDG_CONFIG_HOME/aurora/family_pin.json` (never touches Steam VDFs).
    pub(crate) fn default_store_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("aurora").join("family_pin.json"));
        }
        if let Some(base) = directories::BaseDirs::new() {
            return Some(base.config_dir().join("aurora").join("family_pin.json"));
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config").join("aurora").join("family_pin.json"))
    }

    /// Load a persisted [`PinLockController`] from `path` at `now_secs`.
    pub(crate) fn load_from_path(path: &Path, now_secs: u64) -> Self {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) => {
                let mut controller = Self::unconfigured();
                if error.kind() == std::io::ErrorKind::NotFound {
                    controller.load_evidence = PinLoadEvidence::KnownAbsent;
                }
                return controller;
            }
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PIN_FILE_BYTES {
            return Self::unconfigured();
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::unconfigured();
        };
        match PinLockRecord::from_json(&raw) {
            Ok(record) => {
                let mut controller = Self::from_record_at(record, now_secs);
                controller.load_evidence = PinLoadEvidence::ValidRecord;
                controller
            },
            Err(_) => Self::unconfigured(),
        }
    }

    /// Load a persisted [`PinLockController`] from [`Self::default_store_path`] at `now_secs`.
    pub(crate) fn load_from_disk(now_secs: u64) -> Self {
        let Some(path) = Self::default_store_path() else {
            return Self::unconfigured();
        };
        Self::load_from_path(&path, now_secs)
    }

    /// Atomically persist the salted SHA-256 PIN record, policy, and brute-force
    /// cooldown state to `path` with POSIX `0600` permissions on Unix.
    pub(crate) fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to write Family View PIN record through a symlink",
            ));
        }

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        let json = self
            .record
            .to_json_pretty()
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("family_pin.json");
        let pid = std::process::id();
        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let write_result = (|| -> std::io::Result<()> {
            let mut file = opts.open(&tmp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(())
    }

    /// Atomically persist the Family View PIN record to [`Self::default_store_path`].
    pub(crate) fn save_to_disk(&self) -> std::io::Result<()> {
        let path = Self::default_store_path().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unable to resolve XDG config path for family_pin.json",
            )
        })?;
        self.save_to_path(&path)
    }

    pub(crate) fn policy(&self) -> LockScreenPolicy {
        self.record.policy
    }

    pub(crate) fn set_policy(&mut self, policy: LockScreenPolicy) {
        if self.record.policy != policy { self.retire_group_access_revision(); }
        self.record.policy = policy;
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.record.has_pin()
    }

    /// No I/O. An absent/valid startup proof alone cannot authorize a
    /// different login or an active lock; callers must inspect the live
    /// controller and actual reconciled owner/session on every use.
    pub(crate) fn load_evidence(&self) -> PinLoadEvidence { self.load_evidence }
    pub(crate) fn group_access_revision(&self) -> u64 { self.group_access_revision }
    fn retire_group_access_revision(&mut self) {
        if self.group_access_revision != 0 {
            self.group_access_revision = self.group_access_revision.checked_add(1).unwrap_or(0);
        }
    }

    #[cfg(test)]
    pub(crate) fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Raw state without advancing an expired cooldown.
    pub(crate) fn state(&self) -> PinLockState {
        self.state
    }

    /// Effective state at `now_secs`, treating an expired `CooldownUntil` as `Locked`.
    pub(crate) fn effective_state(&self, now_secs: u64) -> PinLockState {
        match self.state {
            PinLockState::CooldownUntil(until) if now_secs >= until => PinLockState::Locked,
            other => other,
        }
    }

    /// Advance the state machine clock, clearing an expired cooldown back to `Locked`.
    pub(crate) fn tick(&mut self, now_secs: u64) {
        if self.record.cooldown_until_secs.is_some_and(|until| now_secs >= until) {
            self.record.cooldown_until_secs = None;
        }
        if let Some(entry) = self.session_owner.and_then(|id| self.record.owners.get_mut(&id))
            && entry.cooldown_until_secs.is_some_and(|until| now_secs >= until) {
            entry.cooldown_until_secs = None;
        }
        if matches!(self.state, PinLockState::CooldownUntil(until) if now_secs >= until) {
            self.state = PinLockState::Locked;
        }
    }

    /// Remaining cooldown seconds at `now_secs`, or `0` if not in cooldown.
    pub(crate) fn remaining_cooldown_secs(&self, now_secs: u64) -> u64 {
        match self.state {
            PinLockState::CooldownUntil(until) => until.saturating_sub(now_secs),
            PinLockState::Locked | PinLockState::Unlocked => 0,
        }
    }

    /// Configure or rotate the PIN, resetting failure counters.
    pub(crate) fn set_pin(&mut self, pin: &PinCode) {
        if self.mandatory_required() { return; }
        self.retire_group_access_revision();
        self.record.set_pin(pin);
        self.failed_attempts = 0;
        if matches!(self.state, PinLockState::CooldownUntil(_)) {
            self.state = PinLockState::Locked;
        }
    }

    /// Remove the configured PIN and unlock the session.
    pub(crate) fn clear_pin(&mut self) {
        if self.mandatory_required() { return; }
        self.retire_group_access_revision();
        self.record.clear_pin();
        self.failed_attempts = 0;
        self.state = PinLockState::Unlocked;
    }

    /// Lock the session if a PIN is configured. Preserves an active cooldown if one is
    /// already in progress.
    pub(crate) fn lock(&mut self) {
        if !self.record.has_pin() {
            self.state = PinLockState::Unlocked;
            return;
        }
        if matches!(self.state, PinLockState::Unlocked) {
            self.retire_group_access_revision();
            self.state = PinLockState::Locked;
        }
    }

    /// Revoke verification on owner changes. The existing device PIN remains
    /// rate-limited across all identities because they share one credential.
    pub(crate) fn bind_session_owner(&mut self, owner: Option<model::SteamId>) {
        let owner = owner.filter(|id| *id != 0);
        if self.session_owner != owner || owner.is_none() {
            if self.session_owner != owner { self.retire_group_access_revision(); }
            self.lock();
            let owner_until = owner.and_then(|id| self.record.owners.get(&id))
                .and_then(|entry| entry.cooldown_until_secs);
            if self.is_configured() {
                self.state = match self.record.cooldown_until_secs.max(owner_until) {
                    Some(until) => PinLockState::CooldownUntil(until),
                    None => PinLockState::Locked,
                };
            }
        }
        self.session_owner = owner;
    }

    /// Apply `lock_on_wake` policy when the handheld resumes from sleep.
    pub(crate) fn on_wake(&mut self) {
        if self.record.policy.lock_on_wake {
            self.lock();
        }
    }

    /// Apply `lock_on_login` policy when a user session starts.
    pub(crate) fn on_login(&mut self) {
        if self.record.policy.lock_on_login {
            self.lock();
        }
    }

    /// Engage only a currently configured product policy. A repeated wake
    /// gets a new challenge even when a different PIN popup is already open.
    pub(crate) fn engage_mandatory(
        &mut self, trigger: MandatoryPinTrigger, scope: Option<PinSessionScope>,
    ) -> bool {
        let enabled = match trigger {
            MandatoryPinTrigger::Login => self.record.policy.lock_on_login,
            MandatoryPinTrigger::Wake => self.record.policy.lock_on_wake,
        };
        if !self.is_configured() || !enabled { return false; }
        self.mandatory_generation = self.mandatory_generation.saturating_add(1);
        // Exhaustion fails closed rather than ever recycling a challenge.
        let scope = scope.filter(|_| self.mandatory_generation != u64::MAX);
        if let Some(scope) = scope { self.bind_session_owner(Some(scope.owner)); }
        self.lock();
        self.mandatory = Some(MandatoryPinRequest { generation: self.mandatory_generation, scope });
        true
    }

    pub(crate) fn mandatory_required(&self) -> bool { self.mandatory.is_some() }

    pub(crate) fn mandatory_challenge(&self) -> Option<MandatoryPinChallenge> {
        let req = self.mandatory?;
        Some(MandatoryPinChallenge { scope: req.scope?, generation: req.generation })
    }

    /// A policy request before the authenticated session is observed may bind
    /// once, but a challenge for one session can never be rebound to another.
    pub(crate) fn bind_pending_mandatory(&mut self, scope: PinSessionScope) {
        if self.mandatory.is_some_and(|req| req.scope.is_none() && req.generation != u64::MAX) {
            self.bind_session_owner(Some(scope.owner));
            if let Some(req) = &mut self.mandatory { req.scope = Some(scope); }
            self.lock();
        }
    }

    pub(crate) fn retire_mandatory(&mut self) {
        if self.mandatory.take().is_some() { self.lock(); }
    }

    fn matches_mandatory(&self, challenge: MandatoryPinChallenge) -> bool {
        self.mandatory_challenge() == Some(challenge)
            && self.session_owner == Some(challenge.scope.owner)
    }

    /// Verification and consumption are separate: a failed persistence write
    /// restores the old locked record and the same required challenge.
    pub(crate) fn verify_mandatory(
        &mut self, challenge: MandatoryPinChallenge, attempt: &PinCode, now_secs: u64,
    ) -> PinVerifyOutcome {
        if !self.matches_mandatory(challenge) { return PinVerifyOutcome::ChallengeRequired; }
        self.verify_current_pin(attempt, now_secs)
    }

    pub(crate) fn finish_mandatory(&mut self, challenge: MandatoryPinChallenge) -> bool {
        if !self.matches_mandatory(challenge) || self.state != PinLockState::Unlocked { return false; }
        self.mandatory = None;
        true
    }

    /// Ordinary Family View verification cannot satisfy a mandatory prompt.
    pub(crate) fn verify_pin(&mut self, attempt: &PinCode, now_secs: u64) -> PinVerifyOutcome {
        if self.mandatory_required() { return PinVerifyOutcome::ChallengeRequired; }
        self.verify_current_pin(attempt, now_secs)
    }

    fn verify_current_pin(&mut self, attempt: &PinCode, now_secs: u64) -> PinVerifyOutcome {
        if !self.record.has_pin() {
            self.state = PinLockState::Unlocked;
            self.failed_attempts = 0;
            self.record.failed_attempts = 0;
            self.record.cooldown_until_secs = None;
            return PinVerifyOutcome::NotConfigured;
        }

        self.tick(now_secs);
        if let PinLockState::CooldownUntil(until) = self.state {
            return PinVerifyOutcome::CooldownActive { remaining_secs: until - now_secs };
        }

        if self.record.verify_pin(attempt) {
            if let Some(owner) = self.session_owner {
                self.record.owners.remove(&owner);
            }
            self.failed_attempts = 0;
            self.record.failed_attempts = 0;
            self.record.cooldown_until_secs = None;
            self.state = PinLockState::Unlocked;
            return PinVerifyOutcome::Unlocked;
        }

        self.failed_attempts = self.failed_attempts.saturating_add(1);
        self.record.failed_attempts = self.failed_attempts;
        let owner_failures = self.record.owner_failure_count(self.session_owner);
        let owner_delay = cooldown_secs_for_failures(owner_failures);
        if let Some(entry) = self.session_owner.and_then(|id| self.record.owners.get_mut(&id)) {
            entry.cooldown_until_secs = owner_delay.map(|delay| now_secs.saturating_add(delay));
        }
        // The device and current owner are both mandatory limits. Cover an
        // owner's longer deadline with the global floor while the PIN is shared.
        let failures = self.failed_attempts.max(owner_failures);
        if let Some(cooldown_secs) = cooldown_secs_for_failures(failures) {
            let until = now_secs.saturating_add(cooldown_secs);
            self.state = PinLockState::CooldownUntil(until);
            self.record.cooldown_until_secs = Some(until);
            PinVerifyOutcome::WrongPinCooldown { cooldown_secs }
        } else {
            self.state = PinLockState::Locked;
            self.record.cooldown_until_secs = None;
            PinVerifyOutcome::WrongPin {
                attempts_until_cooldown: COOLDOWN_THRESHOLD.saturating_sub(failures),
            }
        }
    }

    /// Check whether `surface` can be accessed under the current lock state and policy.
    pub(crate) fn can_access_surface(&self, surface: RestrictedSurface) -> bool {
        if self.mandatory_required() { return false; }
        if !self.record.has_pin() || self.state == PinLockState::Unlocked {
            return true;
        }

        match surface {
            #[cfg(test)]
            RestrictedSurface::Library => true,
            RestrictedSurface::Store | RestrictedSurface::Settings => {
                !self.record.policy.restrict_store_and_settings
            }
            RestrictedSurface::DesktopSwitch => {
                !(self.record.policy.lock_on_desktop_switch
                    || self.record.policy.restrict_store_and_settings)
            }
        }
    }
}

/// Exponential backoff schedule after 3+ consecutive failed PIN attempts:
/// 3rd -> 5s, 4th -> 15s, 5th -> 30s, 6th+ -> 60s max.
pub(crate) const fn cooldown_secs_for_failures(failed_attempts: u32) -> Option<u64> {
    match failed_attempts {
        0..=2 => None,
        3 => Some(5),
        4 => Some(15),
        5 => Some(30),
        _ => Some(60),
    }
}

/// Compute a salted SHA-256 lowercase hex digest for `pin` and `salt_hex`.
pub(crate) fn hash_salted_pin(pin: &PinCode, salt_hex: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    hasher.update(salt_hex.as_bytes());
    hasher.update(b":");
    hasher.update(pin.canonical_bytes());
    let digest = hasher.finalize();
    encode_hex_lower(&digest)
}

/// Constant-time byte-slice equality comparison.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff: u8 = u8::from(a.len() != b.len());
    for i in 0..max_len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff = std::hint::black_box(diff | (lhs ^ rhs));
    }
    std::hint::black_box(diff) == 0
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == SHA256_HEX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Generate a 16-byte (32-hex-char) salt without requiring external RNG crates.
fn generate_salt_hex() -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"aurora.family_pin.salt.v1:");

    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
            let mut os_buf = [0u8; 32];
            if file.read_exact(&mut os_buf).is_ok() {
                hasher.update(os_buf);
            }
        }
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());

    let seq = SALT_COUNTER.fetch_add(1, Ordering::Relaxed);
    hasher.update(seq.to_le_bytes());

    for round in 0..4u64 {
        let state = RandomState::new();
        let mut h = state.build_hasher();
        h.write_u64(seq ^ round);
        hasher.update(h.finish().to_le_bytes());
    }

    let digest = hasher.finalize();
    encode_hex_lower(&digest[..SALT_BYTES])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_leading_zero_delete_and_cancel_stay_local_and_redacted() {
        use crate::bigpicture::pin_modal::{PinLockModal, PinModalOutcome, PinModalPurpose};

        let ctrl = PinLockController::unconfigured();
        let before = ctrl.clone();
        let mut first = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        let mut other = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        // Synthetic keypad inputs only. These drafts are never submitted or saved.
        for (a, b) in [(0, 9), (2, 8), (6, 7)] {
            assert!(first.push_digit(a, &ctrl, 1));
            assert!(other.push_digit(b, &ctrl, 1));
        }
        assert_eq!(first.entered_len(), MIN_PIN_LEN - 1);
        assert!(matches!(PinCode::from_digits("026"), Err(PinValidationError::TooShort)));
        assert!(format!("{first:?}").contains("<redacted>"));
        assert!(format!("{first:?}") == format!("{other:?}"), "same-length drafts must redact their values");

        assert!(first.push_digit(4, &ctrl, 1));
        assert_eq!(first.entered_len(), MIN_PIN_LEN);
        let code = PinCode::from_digits("0264").unwrap();
        assert_eq!(code.keys.first(), Some(&PinInputKey::Digit(0)));
        assert_eq!(code.len(), MIN_PIN_LEN);
        assert!(format!("{code:?}") == format!("{:?}", PinCode::from_digits("9871").unwrap()));

        // A last-symbol edit restores the short state, not the empty/cancelled state.
        assert!(first.backspace());
        assert_eq!(first.entered_len(), MIN_PIN_LEN - 1);
        assert!(format!("{first:?}") == format!("{other:?}"), "same-length drafts must redact their values");
        assert_eq!(first.handle_back(), PinModalOutcome::Cancelled);
        assert_eq!(first.entered_len(), 0);
        assert!(!first.backspace());
        assert_eq!(other.entered_len(), MIN_PIN_LEN - 1);
        assert!(ctrl == before);
        assert!(!ctrl.is_configured());
    }

    #[test]
    fn m51d_wrong_submission_cancel_and_reopen_do_not_transfer_a_draft_or_refund_attempts() {
        use crate::bigpicture::{
            Press,
            pin_modal::{KeypadCell, PinInputMode, PinLockModal, PinModalOutcome, PinModalPurpose},
        };

        // Synthetic inputs only. The test modal disables persistence, and
        // the same in-memory controller owns the entire attempt budget.
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            let correct = PinCode::from_digits("2468").unwrap();
            let mut ctrl = PinLockController::from_record(PinLockRecord::with_salt(
                &correct, "m51d-synthetic", LockScreenPolicy::default(),
            ));
            let confirm = match mode {
                PinInputMode::Numeric => Press::Y,
                PinInputMode::QuickPin => Press::Start,
            };
            let enter = |modal: &mut PinLockModal, ctrl: &mut PinLockController, count, now| {
                for _ in 0..count {
                    match mode {
                        PinInputMode::Numeric => assert!(modal.push_digit(9, ctrl, now)),
                        PinInputMode::QuickPin => {
                            assert_eq!(
                                modal.apply_press(Press::X, ctrl, now).0,
                                PinModalOutcome::Pending
                            );
                        }
                    }
                }
            };
            let open = |now| {
                let mut modal = PinLockModal::open(PinModalPurpose::Unlock, now);
                modal.set_input_mode(mode);
                modal
            };

            let mut modal = open(100);
            enter(&mut modal, &mut ctrl, MIN_PIN_LEN, 100);
            for _ in 0..3 {
                assert_eq!(
                    modal.apply_press(confirm, &mut ctrl, 100).0,
                    PinModalOutcome::Pending
                );
            }
            assert_eq!(modal.entered_len(), 0, "failed confirmation consumes its draft once");
            assert_eq!(ctrl.failed_attempts(), 1, "duplicate confirmation has no second draft");

            enter(&mut modal, &mut ctrl, MIN_PIN_LEN - 1, 101);
            assert_eq!(
                modal.apply_press(Press::B, &mut ctrl, 101).0,
                PinModalOutcome::Cancelled
            );
            assert_eq!(modal.entered_len(), 0, "Back retires even an incomplete draft");
            let mut modal = open(102);
            assert_eq!(modal.entered_len(), 0);
            assert_eq!(modal.apply_press(confirm, &mut ctrl, 102).0, PinModalOutcome::Pending);
            assert_eq!(ctrl.failed_attempts(), 1, "reopen is not an attempt refund");

            // Exercise the same retirement method used when the presenting
            // input surface loses focus, without depending on a real window.
            enter(&mut modal, &mut ctrl, MIN_PIN_LEN, 103);
            modal.retire_entry();
            assert_eq!(modal.entered_len(), 0, "focus retirement clears ready input");
            assert_ne!(modal.focused_cell(), KeypadCell::Confirm);
            assert_eq!(modal.apply_press(confirm, &mut ctrl, 103).0, PinModalOutcome::Pending);
            assert_eq!(ctrl.failed_attempts(), 1);

            for (now, attempts) in [(104, 2), (105, 3)] {
                enter(&mut modal, &mut ctrl, MIN_PIN_LEN, now);
                assert_eq!(modal.apply_press(confirm, &mut ctrl, now).0, PinModalOutcome::Pending);
                assert_eq!(ctrl.failed_attempts(), attempts, "one new complete draft, one attempt");
                assert_eq!(modal.entered_len(), 0);
            }
            assert_eq!(ctrl.state(), PinLockState::CooldownUntil(110));
            assert_eq!(modal.apply_press(Press::B, &mut ctrl, 106).0, PinModalOutcome::Cancelled);
            let mut modal = open(107);
            assert!(!modal.push_digit(7, &ctrl, 107));
            assert_eq!(modal.apply_press(confirm, &mut ctrl, 107).0, PinModalOutcome::Pending);
            assert_eq!(ctrl.failed_attempts(), 3);
            assert_eq!(ctrl.remaining_cooldown_secs(107), 3);
            assert!(!ctrl.can_access_surface(RestrictedSurface::Settings));
        }
    }

    fn deck_pin() -> PinCode {
        PinCode::new(vec![
            PinInputKey::Lb,
            PinInputKey::A,
            PinInputKey::X,
            PinInputKey::Rt,
        ])
        .expect("valid 4-key controller PIN")
    }

    #[test]
    fn pin_code_validation_enforces_length_and_digit_bounds() {
        assert!(PinCode::from_digits("0123").is_ok());
        assert!(PinCode::from_digits("987654").is_ok());
        assert_eq!(PinCode::from_digits("123"), Err(PinValidationError::TooShort));
        assert_eq!(PinCode::from_digits("1234567"), Err(PinValidationError::TooLong));
        assert_eq!(PinCode::from_digits("12a4"), Err(PinValidationError::InvalidCharacter));
        assert_eq!(
            PinCode::new(vec![
                PinInputKey::Digit(0),
                PinInputKey::Digit(10),
                PinInputKey::A,
                PinInputKey::B,
            ]),
            Err(PinValidationError::InvalidDigit)
        );
        assert!(PinInputKey::digit(9).is_some());
        assert!(PinInputKey::digit(10).is_none());
    }

    #[test]
    fn sha256_salted_hashing_and_redacted_debug() {
        let pin_a = PinCode::from_digits("2468").unwrap();
        let pin_b = PinCode::from_digits("2469").unwrap();
        let pin_deck = deck_pin();

        let dbg = format!("{pin_a:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("2468"));

        let record = PinLockRecord::with_salt(&pin_a, "0011223344556677", LockScreenPolicy::default());
        assert!(record.has_pin());
        assert!(record.verify_pin(&pin_a));
        assert!(!record.verify_pin(&pin_b));
        assert!(!record.verify_pin(&pin_deck));
    }

    #[test]
    fn legacy_cooldown_survives_first_bind_and_roundtrip_without_inventing_an_owner() {
        let pin = deck_pin();
        let mut old = PinLockRecord::with_salt(&pin, "fixture", LockScreenPolicy::default());
        old.failed_attempts = 4;
        old.cooldown_until_secs = Some(120);
        let mut json = serde_json::to_value(&old).unwrap();
        json.as_object_mut().unwrap().remove("version");
        assert!(json.get("owners").is_none());
        let mut ctrl = PinLockController::from_record_at(PinLockRecord::from_json(&json.to_string()).unwrap(), 101);
        for owner in [Some(17), None, Some(19)] {
            ctrl.bind_session_owner(owner);
            assert_eq!(ctrl.verify_pin(&pin, 102), PinVerifyOutcome::CooldownActive { remaining_secs: 18 });
        }
        let saved = PinLockRecord::from_json(&ctrl.record.to_json_pretty().unwrap()).unwrap();
        assert_eq!(saved.version, PIN_RECORD_VERSION);
        assert!(saved.owners.is_empty());
        assert_eq!((saved.failed_attempts, saved.cooldown_until_secs), (4, Some(120)));
    }

    #[test]
    fn shared_floor_and_separate_failure_histories_survive_switch_logout_and_reload() {
        let pin = deck_pin();
        let other = PinCode::from_digits("1234").unwrap();
        let mut ctrl = PinLockController::from_record(PinLockRecord::with_salt(&pin, "fixture", LockScreenPolicy::default()));
        ctrl.bind_session_owner(Some(17));
        for n in [100, 101, 102] { ctrl.verify_pin(&other, n); }
        assert_eq!(ctrl.record.owners[&17].cooldown_until_secs, Some(107));
        ctrl.bind_session_owner(None);
        let json = ctrl.record.to_json_pretty().unwrap();
        let mut ctrl = PinLockController::from_record_at(PinLockRecord::from_json(&json).unwrap(), 103);
        ctrl.bind_session_owner(Some(19));
        assert_eq!(ctrl.verify_pin(&pin, 103), PinVerifyOutcome::CooldownActive { remaining_secs: 4 });
        assert_eq!(ctrl.verify_pin(&pin, 107), PinVerifyOutcome::Unlocked);
        assert!(!ctrl.record.owners.contains_key(&19));
        assert_eq!(ctrl.record.owners[&17].failed_attempts, 3);
        ctrl.bind_session_owner(Some(17));
        assert!(!ctrl.can_access_surface(RestrictedSurface::Settings));
        assert_eq!(ctrl.verify_pin(&other, 108), PinVerifyOutcome::WrongPinCooldown { cooldown_secs: 15 });
        ctrl.bind_session_owner(Some(19));
        assert_eq!(ctrl.verify_pin(&pin, 110), PinVerifyOutcome::CooldownActive { remaining_secs: 13 });
    }

    #[test]
    fn w23_mandatory_challenge_preserves_cooldown_and_accepts_only_its_current_generation() {
        let pin = PinCode::from_digits("1234").unwrap(); // anonymous synthetic fixture
        let wrong = PinCode::from_digits("4321").unwrap();
        let mut ctrl = PinLockController::from_record(PinLockRecord::with_salt(
            &pin, "0011223344556677", LockScreenPolicy::default()));
        let scope = PinSessionScope::new(Some(7), 42).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let old = ctrl.mandatory_challenge().unwrap();
        for n in [100, 101, 102] { ctrl.verify_mandatory(old, &wrong, n); }
        assert_eq!(ctrl.failed_attempts(), 3);
        assert_eq!(ctrl.remaining_cooldown_secs(103), 4);
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let current = ctrl.mandatory_challenge().unwrap();
        assert_ne!(old, current);
        assert_eq!(ctrl.verify_mandatory(old, &pin, 103), PinVerifyOutcome::ChallengeRequired);
        assert!(!ctrl.finish_mandatory(old));
        assert_eq!(ctrl.verify_pin(&pin, 103), PinVerifyOutcome::ChallengeRequired);
        assert_eq!(ctrl.verify_mandatory(current, &pin, 103), PinVerifyOutcome::CooldownActive { remaining_secs: 4 });
        assert_eq!(ctrl.failed_attempts(), 3);
        assert_eq!(ctrl.verify_mandatory(current, &pin, 107), PinVerifyOutcome::Unlocked);
        assert!(!ctrl.can_access_surface(RestrictedSurface::Library));
        assert!(ctrl.finish_mandatory(current));
        assert!(ctrl.can_access_surface(RestrictedSurface::Library));
        let mut policy = ctrl.policy();
        policy.lock_on_login = false;
        policy.lock_on_wake = false;
        ctrl.set_policy(policy);
        assert!(!ctrl.engage_mandatory(MandatoryPinTrigger::Login, Some(scope)));
        assert!(!ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        assert!(!ctrl.mandatory_required());
    }

    #[test]
    fn cooldown_backoff_and_surface_gating() {
        let pin = PinCode::from_digits("1357").unwrap();
        let wrong = PinCode::from_digits("0000").unwrap();
        let rec = PinLockRecord::with_salt(&pin, "0011223344556677", LockScreenPolicy::default());
        let mut ctrl = PinLockController::from_record(rec);

        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert!(!ctrl.can_access_surface(RestrictedSurface::Store));
        assert!(!ctrl.can_access_surface(RestrictedSurface::Settings));
        assert!(!ctrl.can_access_surface(RestrictedSurface::DesktopSwitch));
        assert!(ctrl.can_access_surface(RestrictedSurface::Library));

        assert_eq!(
            ctrl.verify_pin(&wrong, 100),
            PinVerifyOutcome::WrongPin { attempts_until_cooldown: 2 }
        );
        assert_eq!(
            ctrl.verify_pin(&wrong, 101),
            PinVerifyOutcome::WrongPin { attempts_until_cooldown: 1 }
        );
        assert_eq!(
            ctrl.verify_pin(&wrong, 102),
            PinVerifyOutcome::WrongPinCooldown { cooldown_secs: 5 }
        );
        assert_eq!(ctrl.remaining_cooldown_secs(104), 3);
        assert_eq!(
            ctrl.verify_pin(&pin, 104),
            PinVerifyOutcome::CooldownActive { remaining_secs: 3 }
        );

        ctrl.tick(107);
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(ctrl.verify_pin(&pin, 107), PinVerifyOutcome::Unlocked);
        assert!(ctrl.can_access_surface(RestrictedSurface::Store));
    }
}

#[cfg(test)]
#[test]
fn w52_group_pin_load_evidence_never_confuses_missing_with_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.json");
    assert_eq!(PinLockController::load_from_path(&missing, 10).load_evidence(), PinLoadEvidence::KnownAbsent);
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, b"invalid synthetic record").unwrap();
    assert_eq!(PinLockController::load_from_path(&bad, 10).load_evidence(), PinLoadEvidence::Unknown);
    assert_eq!(PinLockController::load_from_path(dir.path(), 10).load_evidence(), PinLoadEvidence::Unknown);
    assert_eq!(PinLockController::unconfigured().load_evidence(), PinLoadEvidence::Unknown);
    let valid = dir.path().join("valid.json");
    PinLockController::unconfigured().save_to_path(&valid).unwrap();
    assert_eq!(PinLockController::load_from_path(&valid, 10).load_evidence(), PinLoadEvidence::ValidRecord);
}
