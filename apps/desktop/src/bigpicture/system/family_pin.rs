//! Steam Game Mode Lock Screen / Family View PIN & Guest Boundary.
//!
//! Models controller-friendly PIN codes (digits `0..=9` plus Steam Deck quick-PIN
//! buttons `A`, `B`, `X`, `Y`, `LB`, `RB`, `LT`, `RT`), salted SHA-256 storage with
//! constant-time verification, exponential cooldown backoff after repeated failed
//! attempts, Family View surface gating, and log-safe redacted `Debug` output.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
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
pub(crate) const PIN_RECORD_VERSION: u32 = 1;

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
        match self {
            Self::Digit(d) => d <= 9,
            Self::A
            | Self::B
            | Self::X
            | Self::Y
            | Self::Lb
            | Self::Rb
            | Self::Lt
            | Self::Rt => true,
        }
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
    TooShort { len: usize, min: usize },
    TooLong { len: usize, max: usize },
    InvalidDigit(u8),
    InvalidCharacter(char),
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
            return Err(PinValidationError::TooShort {
                len: keys.len(),
                min: MIN_PIN_LEN,
            });
        }
        if keys.len() > MAX_PIN_LEN {
            return Err(PinValidationError::TooLong {
                len: keys.len(),
                max: MAX_PIN_LEN,
            });
        }
        for key in &keys {
            if let PinInputKey::Digit(d) = *key {
                if d > 9 {
                    return Err(PinValidationError::InvalidDigit(d));
                }
            }
        }
        Ok(Self { keys })
    }

    /// Construct a numeric [`PinCode`] from an ASCII digit string of length 4..=6.
    pub(crate) fn from_digits(digits: &str) -> Result<Self, PinValidationError> {
        let mut keys = Vec::with_capacity(digits.len());
        for ch in digits.chars() {
            if let Some(d) = ch.to_digit(10) {
                keys.push(PinInputKey::Digit(d as u8));
            } else {
                return Err(PinValidationError::InvalidCharacter(ch));
            }
        }
        Self::new(keys)
    }

    pub(crate) fn keys(&self) -> &[PinInputKey] {
        &self.keys
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty()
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
    Community,
    DesktopMode,
    DesktopSwitch,
    WakeLogin,
    Library,
}

/// UI locale selector for localized Lock Screen / Family View strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinLocale {
    ZhCn,
    En,
}

impl PinLocale {
    /// Resolve a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"zh_Hans"`, `"en-US"`).
    pub(crate) fn from_lang_tag(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase();
        if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
            Self::ZhCn
        } else {
            Self::En
        }
    }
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
    WrongPin {
        failed_attempts: u32,
        attempts_until_cooldown: u32,
    },
    /// PIN did not match and exponential cooldown is now active.
    WrongPinCooldown {
        failed_attempts: u32,
        cooldown_secs: u64,
    },
    /// Verification was rejected because an active cooldown has not expired yet.
    CooldownActive { remaining_secs: u64 },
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
}

const fn default_record_version() -> u32 {
    PIN_RECORD_VERSION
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
    /// Create a record with a freshly generated salt and salted SHA-256 PIN digest.
    pub(crate) fn new_with_pin(pin: &PinCode, policy: LockScreenPolicy) -> Self {
        let salt = generate_salt_hex();
        Self::with_salt(pin, salt, policy)
    }

    /// Create a record using an explicit hex salt (useful for deterministic tests).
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
        }
    }

    /// Persisted consecutive failed verification attempts.
    pub(crate) const fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Persisted cooldown expiry timestamp in seconds, if a cooldown is active.
    pub(crate) const fn cooldown_until_secs(&self) -> Option<u64> {
        self.cooldown_until_secs
    }

    /// Returns `true` when both salt and a well-formed 64-char SHA-256 hex digest exist.
    pub(crate) fn has_pin(&self) -> bool {
        match (&self.pin_salt_hex, &self.pin_hash_hex) {
            (Some(salt), Some(hash)) => !salt.is_empty() && is_valid_sha256_hex(hash),
            _ => false,
        }
    }

    /// Configured PIN length (4..=6) if a PIN is set.
    pub(crate) fn pin_len(&self) -> Option<usize> {
        if !self.has_pin() {
            return None;
        }
        self.pin_len
            .map(usize::from)
            .filter(|len| (MIN_PIN_LEN..=MAX_PIN_LEN).contains(len))
            .or(Some(MIN_PIN_LEN))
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
    }

    /// Remove the configured PIN digest and salt.
    pub(crate) fn clear_pin(&mut self) {
        self.pin_salt_hex = None;
        self.pin_hash_hex = None;
        self.pin_len = None;
        self.failed_attempts = 0;
        self.cooldown_until_secs = None;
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

    /// Serialize this record to compact JSON.
    pub(crate) fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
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

/// Controller managing Lock Screen / Family View lock state, exponential cooldown
/// backoff, surface gating, and localized status/error messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinLockController {
    record: PinLockRecord,
    state: PinLockState,
    failed_attempts: u32,
}

impl PinLockController {
    /// Create a controller from a persisted [`PinLockRecord`].
    ///
    /// Restores any persisted brute-force failure count and active cooldown so
    /// restarting the app cannot bypass exponential backoff. Otherwise starts
    /// `Locked` when a PIN is configured and `policy.lock_on_login` is enabled,
    /// or `Unlocked` if not.
    pub(crate) fn from_record(mut record: PinLockRecord) -> Self {
        if !record.has_pin() {
            record.failed_attempts = 0;
            record.cooldown_until_secs = None;
            return Self {
                record,
                state: PinLockState::Unlocked,
                failed_attempts: 0,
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
            state,
            failed_attempts,
        }
    }

    /// Create a controller from a persisted [`PinLockRecord`] and immediately
    /// advance the clock to `now_secs` so an expired persisted cooldown transitions
    /// to `Locked` while retaining the persisted `failed_attempts` count.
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
    ///
    /// Falls back safely to [`Self::unconfigured`] when the file is missing,
    /// oversized, a symlink, unreadable, or corrupt JSON.
    pub(crate) fn load_from_path(path: &Path, now_secs: u64) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::unconfigured();
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PIN_FILE_BYTES {
            return Self::unconfigured();
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::unconfigured();
        };
        match PinLockRecord::from_json(&raw) {
            Ok(record) => Self::from_record_at(record, now_secs),
            Err(_) => Self::unconfigured(),
        }
    }

    /// Load a persisted [`PinLockController`] from [`Self::default_store_path`] at `now_secs`.
    ///
    /// Falls back safely to [`Self::unconfigured`] on missing or corrupt files.
    pub(crate) fn load_from_disk(now_secs: u64) -> Self {
        let Some(path) = Self::default_store_path() else {
            return Self::unconfigured();
        };
        Self::load_from_path(&path, now_secs)
    }

    /// Atomically persist the salted SHA-256 PIN record, policy, and brute-force
    /// cooldown state to `path` with POSIX `0600` permissions on Unix.
    ///
    /// Never writes plaintext PIN digits and refuses to write through symlinks.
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

    /// Atomically persist the Family View PIN record to [`Self::default_store_path`]
    /// (`$XDG_CONFIG_HOME/aurora/family_pin.json`) with POSIX `0600` permissions on Linux.
    pub(crate) fn save_to_disk(&self) -> std::io::Result<()> {
        let path = Self::default_store_path().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unable to resolve XDG config path for family_pin.json",
            )
        })?;
        self.save_to_path(&path)
    }

    pub(crate) fn record(&self) -> &PinLockRecord {
        &self.record
    }

    pub(crate) fn into_record(self) -> PinLockRecord {
        self.record
    }

    pub(crate) fn policy(&self) -> LockScreenPolicy {
        self.record.policy
    }

    pub(crate) fn set_policy(&mut self, policy: LockScreenPolicy) {
        self.record.policy = policy;
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.record.has_pin()
    }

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
        if let PinLockState::CooldownUntil(until) = self.state {
            if now_secs >= until {
                self.state = PinLockState::Locked;
                self.record.cooldown_until_secs = None;
            }
        }
    }

    /// Remaining cooldown seconds at `now_secs`, or `0` if not in cooldown.
    pub(crate) fn remaining_cooldown_secs(&self, now_secs: u64) -> u64 {
        match self.state {
            PinLockState::CooldownUntil(until) => until.saturating_sub(now_secs),
            PinLockState::Locked | PinLockState::Unlocked => 0,
        }
    }

    /// Configure or rotate the PIN, resetting failure counters and keeping the current
    /// unlocked/locked state consistent (locks only if explicitly requested).
    pub(crate) fn set_pin(&mut self, pin: &PinCode) {
        self.record.set_pin(pin);
        self.failed_attempts = 0;
        if matches!(self.state, PinLockState::CooldownUntil(_)) {
            self.state = PinLockState::Locked;
        }
    }

    /// Remove the configured PIN and unlock the session.
    pub(crate) fn clear_pin(&mut self) {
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
            self.state = PinLockState::Locked;
        }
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

    /// Apply `lock_on_desktop_switch` policy before switching to Desktop Mode.
    pub(crate) fn on_desktop_switch(&mut self) {
        if self.record.policy.lock_on_desktop_switch {
            self.lock();
        }
    }

    /// Attempt to unlock using `attempt` at timestamp `now_secs` (Unix or monotonic secs).
    pub(crate) fn verify_pin(&mut self, attempt: &PinCode, now_secs: u64) -> PinVerifyOutcome {
        if !self.record.has_pin() {
            self.state = PinLockState::Unlocked;
            self.failed_attempts = 0;
            self.record.failed_attempts = 0;
            self.record.cooldown_until_secs = None;
            return PinVerifyOutcome::NotConfigured;
        }

        if let PinLockState::CooldownUntil(until) = self.state {
            if now_secs < until {
                return PinVerifyOutcome::CooldownActive {
                    remaining_secs: until - now_secs,
                };
            }
            self.state = PinLockState::Locked;
            self.record.cooldown_until_secs = None;
        }

        if self.record.verify_pin(attempt) {
            self.failed_attempts = 0;
            self.record.failed_attempts = 0;
            self.record.cooldown_until_secs = None;
            self.state = PinLockState::Unlocked;
            return PinVerifyOutcome::Unlocked;
        }

        self.failed_attempts = self.failed_attempts.saturating_add(1);
        self.record.failed_attempts = self.failed_attempts;
        if let Some(cooldown_secs) = cooldown_secs_for_failures(self.failed_attempts) {
            let until = now_secs.saturating_add(cooldown_secs);
            self.state = PinLockState::CooldownUntil(until);
            self.record.cooldown_until_secs = Some(until);
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: self.failed_attempts,
                cooldown_secs,
            }
        } else {
            self.state = PinLockState::Locked;
            self.record.cooldown_until_secs = None;
            PinVerifyOutcome::WrongPin {
                failed_attempts: self.failed_attempts,
                attempts_until_cooldown: COOLDOWN_THRESHOLD.saturating_sub(self.failed_attempts),
            }
        }
    }

    /// Check whether `surface` can be accessed under the current lock state and policy.
    ///
    /// In Family View (`Locked` or `CooldownUntil`), `Library` remains accessible while
    /// `Store`, `Settings`, `Community`, and `DesktopMode` are gated.
    pub(crate) fn can_access_surface(&self, surface: RestrictedSurface) -> bool {
        if !self.record.has_pin() || self.state == PinLockState::Unlocked {
            return true;
        }

        match surface {
            RestrictedSurface::Library => true,
            RestrictedSurface::Store
            | RestrictedSurface::Settings
            | RestrictedSurface::Community => !self.record.policy.restrict_store_and_settings,
            RestrictedSurface::DesktopMode | RestrictedSurface::DesktopSwitch => {
                !(self.record.policy.lock_on_desktop_switch
                    || self.record.policy.restrict_store_and_settings)
            }
            RestrictedSurface::WakeLogin => {
                !(self.record.policy.lock_on_wake || self.record.policy.lock_on_login)
            }
        }
    }

    /// Localized prompt asking the user to enter their PIN.
    pub(crate) fn enter_pin_prompt(&self, locale: PinLocale) -> String {
        let len = self.record.pin_len().unwrap_or(MIN_PIN_LEN);
        match locale {
            PinLocale::ZhCn => format!("请输入 {len} 位 PIN 码"),
            PinLocale::En => format!("Please enter your {len}-digit PIN"),
        }
    }

    /// Localized message for a [`PinVerifyOutcome`].
    pub(crate) fn format_outcome_message(
        &self,
        outcome: PinVerifyOutcome,
        locale: PinLocale,
    ) -> String {
        match outcome {
            PinVerifyOutcome::NotConfigured | PinVerifyOutcome::Unlocked => match locale {
                PinLocale::ZhCn => "家庭视图已解锁".to_string(),
                PinLocale::En => "Family View unlocked.".to_string(),
            },
            PinVerifyOutcome::WrongPin { .. } => match locale {
                PinLocale::ZhCn => "PIN 码错误，请重试".to_string(),
                PinLocale::En => "Incorrect PIN. Please try again.".to_string(),
            },
            PinVerifyOutcome::WrongPinCooldown {
                cooldown_secs: secs,
                ..
            }
            | PinVerifyOutcome::CooldownActive {
                remaining_secs: secs,
            } => format_cooldown_error(secs, locale),
        }
    }

    /// Localized error when a surface is blocked by Family View, or `None` if accessible.
    pub(crate) fn surface_blocked_message(
        &self,
        surface: RestrictedSurface,
        locale: PinLocale,
    ) -> Option<&'static str> {
        if self.can_access_surface(surface) {
            None
        } else {
            Some(family_view_locked_message(locale))
        }
    }
}

/// Localized cooldown error message (`zh-CN`: `PIN 码错误，请 {secs} 秒后重试`).
pub(crate) fn format_cooldown_error(secs: u64, locale: PinLocale) -> String {
    let display_secs = secs.max(1);
    match locale {
        PinLocale::ZhCn => format!("PIN 码错误，请 {display_secs} 秒后重试"),
        PinLocale::En => format!("Incorrect PIN. Please try again in {display_secs}s."),
    }
}

/// Localized Family View surface-locked notice (`zh-CN`: `家庭视图已锁定此页面`).
pub(crate) const fn family_view_locked_message(locale: PinLocale) -> &'static str {
    match locale {
        PinLocale::ZhCn => "家庭视图已锁定此页面",
        PinLocale::En => "This page is locked in Family View.",
    }
}

/// Localized validation error message for invalid PIN input.
pub(crate) const fn format_validation_error(
    _err: PinValidationError,
    locale: PinLocale,
) -> &'static str {
    match locale {
        PinLocale::ZhCn => "PIN 码需为 4 至 6 位有效按键",
        PinLocale::En => "PIN must be 4 to 6 valid keys.",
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
///
/// Always inspects `max(a.len(), b.len())` positions without short-circuiting on
/// mismatching bytes, preventing timing side channels during digest verification.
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
///
/// Mixes OS entropy (`/dev/urandom` on Unix, `RandomState` OS-seeded hashers on all
/// platforms) with wall-clock nanoseconds, PID, and a monotonic atomic counter via SHA-256.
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

    // RandomState is seeded from OS entropy by std on both Windows and Unix.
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
        assert!(PinCode::new(vec![
            PinInputKey::Digit(1),
            PinInputKey::A,
            PinInputKey::B,
            PinInputKey::Y,
            PinInputKey::Rb,
            PinInputKey::Lt,
        ])
        .is_ok());

        assert_eq!(
            PinCode::from_digits("123"),
            Err(PinValidationError::TooShort { len: 3, min: 4 })
        );
        assert_eq!(
            PinCode::from_digits("1234567"),
            Err(PinValidationError::TooLong { len: 7, max: 6 })
        );
        assert_eq!(
            PinCode::from_digits("12a4"),
            Err(PinValidationError::InvalidCharacter('a'))
        );
        assert_eq!(
            PinCode::new(vec![
                PinInputKey::Digit(0),
                PinInputKey::Digit(10),
                PinInputKey::A,
                PinInputKey::B,
            ]),
            Err(PinValidationError::InvalidDigit(10))
        );
        assert!(PinInputKey::digit(9).is_some());
        assert!(PinInputKey::digit(10).is_none());
    }

    #[test]
    fn sha256_salted_hashing_and_verification() {
        let pin_a = PinCode::from_digits("2468").unwrap();
        let pin_b = PinCode::from_digits("2469").unwrap();
        let pin_deck = deck_pin();

        let h1 = hash_salted_pin(&pin_a, "00112233445566778899aabbccddeeff");
        let h2 = hash_salted_pin(&pin_a, "00112233445566778899aabbccddeeff");
        let h_diff_salt = hash_salted_pin(&pin_a, "ffeeddccbbaa99887766554433221100");
        let h_diff_pin = hash_salted_pin(&pin_b, "00112233445566778899aabbccddeeff");
        let h_deck = hash_salted_pin(&pin_deck, "00112233445566778899aabbccddeeff");

        assert_eq!(h1.len(), 64);
        assert!(h1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(h1, h2);
        assert_ne!(h1, h_diff_salt);
        assert_ne!(h1, h_diff_pin);
        assert_ne!(h1, h_deck);

        let record = PinLockRecord::new_with_pin(&pin_a, LockScreenPolicy::default());
        assert!(record.has_pin());
        assert!(record.verify_pin(&pin_a));
        assert!(!record.verify_pin(&pin_b));
        assert!(!record.verify_pin(&pin_deck));

        let deck_record = PinLockRecord::new_with_pin(&pin_deck, LockScreenPolicy::default());
        assert!(deck_record.verify_pin(&pin_deck));
        assert!(!deck_record.verify_pin(&pin_a));

        // Unconfigured record must never verify any PIN.
        let empty = PinLockRecord::default();
        assert!(!empty.has_pin());
        assert!(!empty.verify_pin(&pin_a));
    }

    #[test]
    fn constant_time_eq_behaves_correctly() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abcdef0123456789", b"abcdef0123456789"));
        assert!(!constant_time_eq(b"abcdef0123456789", b"bbcdef0123456789"));
        assert!(!constant_time_eq(b"abcdef0123456789", b"abcdef0123456788"));
        assert!(!constant_time_eq(b"abcdef", b"abcdef0"));
        assert!(!constant_time_eq(b"abcdef0", b"abcdef"));
    }

    #[test]
    fn wrong_pin_exponential_cooldown_schedule_and_reset() {
        let correct = PinCode::from_digits("1357").unwrap();
        let wrong = PinCode::from_digits("0000").unwrap();
        let record = PinLockRecord::with_salt(
            &correct,
            "0123456789abcdef0123456789abcdef",
            LockScreenPolicy::default(),
        );
        let mut ctrl = PinLockController::from_record(record);
        assert_eq!(ctrl.state(), PinLockState::Locked);

        // Attempt 1 & 2: Locked, no cooldown yet.
        assert_eq!(
            ctrl.verify_pin(&wrong, 100),
            PinVerifyOutcome::WrongPin {
                failed_attempts: 1,
                attempts_until_cooldown: 2,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::Locked);

        assert_eq!(
            ctrl.verify_pin(&wrong, 101),
            PinVerifyOutcome::WrongPin {
                failed_attempts: 2,
                attempts_until_cooldown: 1,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::Locked);

        // Attempt 3: 5s cooldown.
        assert_eq!(
            ctrl.verify_pin(&wrong, 102),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 3,
                cooldown_secs: 5,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(107));
        assert_eq!(ctrl.remaining_cooldown_secs(104), 3);

        // Even the correct PIN is rejected while cooldown is active, and failure count stays 3.
        assert_eq!(
            ctrl.verify_pin(&correct, 104),
            PinVerifyOutcome::CooldownActive { remaining_secs: 3 }
        );
        assert_eq!(ctrl.failed_attempts(), 3);
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(107));

        // Attempt 4 at t=107 (cooldown expired): 15s cooldown.
        assert_eq!(ctrl.effective_state(107), PinLockState::Locked);
        assert_eq!(
            ctrl.verify_pin(&wrong, 107),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 4,
                cooldown_secs: 15,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(122));

        // Attempt 5 at t=122: 30s cooldown.
        assert_eq!(
            ctrl.verify_pin(&wrong, 122),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 5,
                cooldown_secs: 30,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(152));

        // Attempt 6 at t=152: 60s max cooldown.
        assert_eq!(
            ctrl.verify_pin(&wrong, 152),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 6,
                cooldown_secs: 60,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(212));

        // Attempt 7 at t=212: capped at 60s max.
        assert_eq!(
            ctrl.verify_pin(&wrong, 212),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 7,
                cooldown_secs: 60,
            }
        );
        assert_eq!(ctrl.state(), PinLockState::CooldownUntil(272));

        // Correct PIN after cooldown expires unlocks and resets failure count.
        assert_eq!(ctrl.verify_pin(&correct, 272), PinVerifyOutcome::Unlocked);
        assert_eq!(ctrl.state(), PinLockState::Unlocked);
        assert_eq!(ctrl.failed_attempts(), 0);

        // Re-lock and verify backoff starts fresh from attempt 1.
        ctrl.lock();
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(
            ctrl.verify_pin(&wrong, 300),
            PinVerifyOutcome::WrongPin {
                failed_attempts: 1,
                attempts_until_cooldown: 2,
            }
        );
    }

    #[test]
    fn family_view_surface_gating_and_policy_triggers() {
        let pin = PinCode::from_digits("4321").unwrap();
        let record = PinLockRecord::new_with_pin(&pin, LockScreenPolicy::default());
        let mut ctrl = PinLockController::from_record(record);

        // Locked: Library stays accessible; Store/Settings/Community/DesktopMode are gated.
        assert!(ctrl.can_access_surface(RestrictedSurface::Library));
        assert!(!ctrl.can_access_surface(RestrictedSurface::Store));
        assert!(!ctrl.can_access_surface(RestrictedSurface::Settings));
        assert!(!ctrl.can_access_surface(RestrictedSurface::Community));
        assert!(!ctrl.can_access_surface(RestrictedSurface::DesktopMode));

        // Unlock: all surfaces accessible.
        assert_eq!(ctrl.verify_pin(&pin, 10), PinVerifyOutcome::Unlocked);
        assert!(ctrl.can_access_surface(RestrictedSurface::Library));
        assert!(ctrl.can_access_surface(RestrictedSurface::Store));
        assert!(ctrl.can_access_surface(RestrictedSurface::Settings));
        assert!(ctrl.can_access_surface(RestrictedSurface::Community));
        assert!(ctrl.can_access_surface(RestrictedSurface::DesktopMode));

        // Policy trigger: lock_on_wake re-locks.
        ctrl.on_wake();
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert!(!ctrl.can_access_surface(RestrictedSurface::Store));

        // Custom policy: only DesktopMode gated, Store/Settings/Community allowed.
        ctrl.set_policy(LockScreenPolicy {
            lock_on_wake: false,
            lock_on_login: true,
            lock_on_desktop_switch: true,
            restrict_store_and_settings: false,
        });
        assert!(ctrl.can_access_surface(RestrictedSurface::Library));
        assert!(ctrl.can_access_surface(RestrictedSurface::Store));
        assert!(ctrl.can_access_surface(RestrictedSurface::Settings));
        assert!(ctrl.can_access_surface(RestrictedSurface::Community));
        assert!(!ctrl.can_access_surface(RestrictedSurface::DesktopMode));

        // Unconfigured controller allows every surface.
        let open = PinLockController::unconfigured();
        assert!(open.can_access_surface(RestrictedSurface::Store));
        assert!(open.can_access_surface(RestrictedSurface::DesktopMode));
    }

    #[test]
    fn debug_output_redacts_pin_salt_and_hash() {
        let pin = PinCode::from_digits("8642").unwrap();
        let salt = "deadbeefcafebabe0123456789abcdef";
        let expected_hash = hash_salted_pin(&pin, salt);
        let record = PinLockRecord::with_salt(&pin, salt, LockScreenPolicy::default());
        let ctrl = PinLockController::from_record(record.clone());

        let pin_dbg = format!("{pin:?}");
        assert!(pin_dbg.contains("<redacted>"));
        assert!(!pin_dbg.contains("8642"));

        let rec_dbg = format!("{record:?}");
        assert!(rec_dbg.contains("<redacted>"));
        assert!(!rec_dbg.contains(salt));
        assert!(!rec_dbg.contains(&expected_hash));
        assert!(!rec_dbg.contains("8642"));

        let ctrl_dbg = format!("{ctrl:?}");
        assert!(ctrl_dbg.contains("<redacted>"));
        assert!(!ctrl_dbg.contains(salt));
        assert!(!ctrl_dbg.contains(&expected_hash));
    }

    #[test]
    fn json_round_trip_preserves_verification_without_plaintext_pin() {
        let pin = PinCode::from_digits("75319").unwrap();
        let policy = LockScreenPolicy {
            lock_on_wake: true,
            lock_on_login: false,
            lock_on_desktop_switch: true,
            restrict_store_and_settings: true,
        };
        let record = PinLockRecord::new_with_pin(&pin, policy);
        let json = record.to_json_pretty().expect("serialize PinLockRecord");

        assert!(!json.contains("75319"));

        let restored = PinLockRecord::from_json(&json).expect("deserialize PinLockRecord");
        assert_eq!(restored, record);
        assert!(restored.verify_pin(&pin));
        assert!(!restored.verify_pin(&PinCode::from_digits("75318").unwrap()));
        assert_eq!(restored.pin_len(), Some(5));

        // Partial JSON falls back to sensible defaults.
        let minimal: PinLockRecord = serde_json::from_str("{}").expect("default PinLockRecord");
        assert_eq!(minimal.version, PIN_RECORD_VERSION);
        assert!(!minimal.has_pin());
        assert_eq!(minimal.policy, LockScreenPolicy::default());

        // PinInputKey round-trip covers both numeric digits and Steam Deck quick-PIN buttons.
        let keys = vec![
            PinInputKey::Digit(0),
            PinInputKey::Digit(9),
            PinInputKey::A,
            PinInputKey::B,
            PinInputKey::X,
            PinInputKey::Y,
            PinInputKey::Lb,
            PinInputKey::Rb,
            PinInputKey::Lt,
            PinInputKey::Rt,
        ];
        let keys_json = serde_json::to_string(&keys).expect("serialize PinInputKey vec");
        let keys_back: Vec<PinInputKey> =
            serde_json::from_str(&keys_json).expect("deserialize PinInputKey vec");
        assert_eq!(keys_back, keys);
    }

    #[test]
    fn localized_messages_match_zh_cn_and_en() {
        let pin = PinCode::from_digits("1234").unwrap();
        let ctrl = PinLockController::from_record(PinLockRecord::new_with_pin(
            &pin,
            LockScreenPolicy::default(),
        ));

        assert_eq!(PinLocale::from_lang_tag("zh-CN"), PinLocale::ZhCn);
        assert_eq!(PinLocale::from_lang_tag("zh_Hans_CN"), PinLocale::ZhCn);
        assert_eq!(PinLocale::from_lang_tag("en-US"), PinLocale::En);

        assert_eq!(ctrl.enter_pin_prompt(PinLocale::ZhCn), "请输入 4 位 PIN 码");
        assert_eq!(
            ctrl.enter_pin_prompt(PinLocale::En),
            "Please enter your 4-digit PIN"
        );

        assert_eq!(
            ctrl.format_outcome_message(
                PinVerifyOutcome::WrongPinCooldown {
                    failed_attempts: 4,
                    cooldown_secs: 15,
                },
                PinLocale::ZhCn,
            ),
            "PIN 码错误，请 15 秒后重试"
        );
        assert_eq!(
            ctrl.format_outcome_message(
                PinVerifyOutcome::CooldownActive { remaining_secs: 5 },
                PinLocale::En,
            ),
            "Incorrect PIN. Please try again in 5s."
        );

        assert_eq!(
            ctrl.surface_blocked_message(RestrictedSurface::Store, PinLocale::ZhCn),
            Some("家庭视图已锁定此页面")
        );
        assert_eq!(
            ctrl.surface_blocked_message(RestrictedSurface::Settings, PinLocale::En),
            Some("This page is locked in Family View.")
        );
        assert_eq!(
            ctrl.surface_blocked_message(RestrictedSurface::Library, PinLocale::ZhCn),
            None
        );
    }

    #[test]
    fn brute_force_backoff_persists_across_json_restart() {
        let correct = PinCode::from_digits("2580").unwrap();
        let wrong = PinCode::from_digits("9999").unwrap();
        let record = PinLockRecord::with_salt(
            &correct,
            "aabbccddeeff00112233445566778899",
            LockScreenPolicy::default(),
        );
        let mut ctrl = PinLockController::from_record(record);

        // Two failed attempts: no cooldown yet, but failure count persists.
        ctrl.verify_pin(&wrong, 1_000);
        ctrl.verify_pin(&wrong, 1_001);
        assert_eq!(ctrl.record().failed_attempts(), 2);
        assert_eq!(ctrl.record().cooldown_until_secs(), None);

        let json_after_2 = ctrl.record().to_json().expect("serialize after 2 failures");
        let restored_2 = PinLockRecord::from_json(&json_after_2).expect("deserialize");
        let mut ctrl2 = PinLockController::from_record(restored_2);
        assert_eq!(ctrl2.failed_attempts(), 2);

        // Next wrong attempt immediately hits 3rd-failure 5s cooldown.
        assert_eq!(
            ctrl2.verify_pin(&wrong, 1_002),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 3,
                cooldown_secs: 5,
            }
        );
        assert_eq!(ctrl2.record().failed_attempts(), 3);
        assert_eq!(ctrl2.record().cooldown_until_secs(), Some(1_007));

        // Simulate app restart during active cooldown.
        let json_cooldown = ctrl2.record().to_json().expect("serialize during cooldown");
        let restored_cd = PinLockRecord::from_json(&json_cooldown).expect("deserialize");
        let mut ctrl3 = PinLockController::from_record(restored_cd.clone());
        assert_eq!(ctrl3.state(), PinLockState::CooldownUntil(1_007));
        assert_eq!(
            ctrl3.verify_pin(&correct, 1_004),
            PinVerifyOutcome::CooldownActive { remaining_secs: 3 }
        );

        // Restart after cooldown expiry via from_record_at: transitions to Locked,
        // keeps failed_attempts == 3 so another wrong attempt escalates to 15s.
        let mut ctrl4 = PinLockController::from_record_at(restored_cd, 1_010);
        assert_eq!(ctrl4.state(), PinLockState::Locked);
        assert_eq!(ctrl4.failed_attempts(), 3);
        assert_eq!(
            ctrl4.verify_pin(&wrong, 1_010),
            PinVerifyOutcome::WrongPinCooldown {
                failed_attempts: 4,
                cooldown_secs: 15,
            }
        );

        // Successful unlock after expiry clears persisted failure count and cooldown.
        assert_eq!(ctrl4.verify_pin(&correct, 1_025), PinVerifyOutcome::Unlocked);
        assert_eq!(ctrl4.record().failed_attempts(), 0);
        assert_eq!(ctrl4.record().cooldown_until_secs(), None);
    }

    #[test]
    fn disk_persistence_round_trip_atomic_0600_and_zero_plaintext_pin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("aurora").join("family_pin.json");

        let pin = PinCode::from_digits("7391").unwrap();
        let wrong = PinCode::from_digits("0000").unwrap();
        let policy = LockScreenPolicy {
            lock_on_wake: true,
            lock_on_login: true,
            lock_on_desktop_switch: true,
            restrict_store_and_settings: true,
        };
        let mut ctrl = PinLockController::from_record(PinLockRecord::new_with_pin(&pin, policy));
        ctrl.verify_pin(&wrong, 1_000);
        ctrl.verify_pin(&wrong, 1_001);
        assert_eq!(ctrl.failed_attempts(), 2);

        ctrl.save_to_path(&path).expect("atomic save_to_path");
        assert!(path.is_file());

        // Atomic write must leave no temporary sibling files behind.
        let parent_entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(parent_entries, vec!["family_pin.json".to_string()]);

        // Zero plaintext PIN in serialized file on disk.
        let raw = std::fs::read_to_string(&path).expect("read persisted file");
        assert!(!raw.contains("7391"));
        assert!(raw.contains("\"pin_salt_hex\""));
        assert!(raw.contains("\"pin_hash_hex\""));

        // Verify strict 0600 POSIX permissions on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = std::fs::metadata(&path).expect("metadata").mode() & 0o777;
            assert_eq!(mode, 0o600, "family_pin.json must be 0600 on Unix");
        }

        // Reload from disk and verify PIN, policy, and failed_attempts survive restart.
        let mut reloaded = PinLockController::load_from_path(&path, 1_002);
        assert!(reloaded.is_configured());
        assert_eq!(reloaded.policy(), policy);
        assert_eq!(reloaded.failed_attempts(), 2);
        assert_eq!(reloaded.state(), PinLockState::Locked);
        assert_eq!(reloaded.verify_pin(&pin, 1_002), PinVerifyOutcome::Unlocked);
        assert_eq!(reloaded.failed_attempts(), 0);

        // Overwrite atomically after clearing PIN and verify reload is unconfigured.
        reloaded.clear_pin();
        reloaded.save_to_path(&path).expect("atomic overwrite after clear");
        let after_clear = PinLockController::load_from_path(&path, 1_010);
        assert!(!after_clear.is_configured());
        assert_eq!(after_clear.state(), PinLockState::Unlocked);
    }

    #[test]
    fn corrupt_or_missing_disk_file_falls_back_to_unconfigured() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Missing file -> unconfigured.
        let missing = dir.path().join("does_not_exist.json");
        let ctrl_missing = PinLockController::load_from_path(&missing, 500);
        assert!(!ctrl_missing.is_configured());
        assert_eq!(ctrl_missing.state(), PinLockState::Unlocked);

        // Corrupt JSON -> unconfigured.
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{not valid json!!!").expect("write corrupt");
        let ctrl_corrupt = PinLockController::load_from_path(&corrupt, 500);
        assert!(!ctrl_corrupt.is_configured());
        assert_eq!(ctrl_corrupt.state(), PinLockState::Unlocked);

        // Oversized file -> unconfigured.
        let huge = dir.path().join("huge.json");
        std::fs::write(&huge, vec![b' '; (MAX_PIN_FILE_BYTES as usize) + 16]).expect("write huge");
        let ctrl_huge = PinLockController::load_from_path(&huge, 500);
        assert!(!ctrl_huge.is_configured());
        assert_eq!(ctrl_huge.state(), PinLockState::Unlocked);
    }

    #[test]
    fn desktop_switch_and_wake_login_surfaces_respect_policy() {
        let pin = PinCode::from_digits("2468").unwrap();
        let mut ctrl = PinLockController::from_record(PinLockRecord::new_with_pin(
            &pin,
            LockScreenPolicy::default(),
        ));

        assert!(!ctrl.can_access_surface(RestrictedSurface::DesktopSwitch));
        assert!(!ctrl.can_access_surface(RestrictedSurface::WakeLogin));

        // Disabling wake/login lock unlocks WakeLogin while DesktopSwitch remains gated.
        ctrl.set_policy(LockScreenPolicy {
            lock_on_wake: false,
            lock_on_login: false,
            lock_on_desktop_switch: true,
            restrict_store_and_settings: false,
        });
        assert!(!ctrl.can_access_surface(RestrictedSurface::DesktopSwitch));
        assert!(ctrl.can_access_surface(RestrictedSurface::WakeLogin));

        // Unlocking grants access to both surfaces.
        assert_eq!(ctrl.verify_pin(&pin, 100), PinVerifyOutcome::Unlocked);
        assert!(ctrl.can_access_surface(RestrictedSurface::DesktopSwitch));
        assert!(ctrl.can_access_surface(RestrictedSurface::WakeLogin));
    }
}
