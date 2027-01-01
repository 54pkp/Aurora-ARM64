//! Steam Game Mode Storage Manager & cross-drive move preflight.
//!
//! Pure, read-only planning and safety guards matching Steam Game Mode
//! Settings -> Storage together with Odin/Aurora invariants:
//! - **L07.05**: Never silently fall back to internal storage if a microSD or
//!   external USB target is unmounted, read-only, or out of space.
//! - **L10.05**: Cross-drive move preflight enforces headroom, same-drive
//!   rejection, mount/write readiness, and explicit preservation of local saves
//!   and Steam VDF files.
//! - **L10.09**: Scoped cache/prefix cleanup strictly excludes local saves,
//!   base game files, DLC, Workshop content, and Steam VDF configuration.
//! - [`MicroSdFormatGuard`] validates only a non-destructive microSD format
//!   preview; no formatter is exposed here.
//!
//! # Production boundary
//!
//! The Storage UI calls [`plan_removable_drive_eject`] to produce an eject
//! plan. [`plan_game_move`], [`plan_scoped_cleanup`], and
//! [`MicroSdFormatGuard::build_preview_plan`] are preview-only APIs kept for
//! callers and tests, not wired into the Storage UI. Their outputs describe
//! candidates from caller-supplied data; they do not execute or authorize a
//! move, cleanup, or format.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Minimum free-space headroom required on the destination drive (512 MiB).
pub const MOVE_MIN_HEADROOM_BYTES: u64 = 512 * 1024 * 1024;

/// Percentage of total game payload size required as headroom (10%).
pub const MOVE_HEADROOM_PERCENT: u64 = 10;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const TIB: u64 = 1024 * 1024 * 1024 * 1024;

/// Supported locales for human-readable storage formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StorageLocale {
    En,
    ZhCn,
}

/// Physical/bus class of a storage drive shown in Steam Game Mode Storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StorageDriveKind {
    InternalUfsNvme,
    MicroSd,
    ExternalUsb,
}

impl StorageDriveKind {
    /// Returns `true` for removable media (microSD or external USB).
    pub const fn is_removable(self) -> bool {
        matches!(self, Self::MicroSd | Self::ExternalUsb)
    }

    /// Localized display label for the drive kind.
    pub const fn display_name(self, locale: StorageLocale) -> &'static str {
        match (self, locale) {
            (Self::InternalUfsNvme, StorageLocale::En) => "Internal Drive (UFS/NVMe)",
            (Self::InternalUfsNvme, StorageLocale::ZhCn) => "内置存储 (UFS/NVMe)",
            (Self::MicroSd, StorageLocale::En) => "microSD Card",
            (Self::MicroSd, StorageLocale::ZhCn) => "microSD 存储卡",
            (Self::ExternalUsb, StorageLocale::En) => "External USB Drive",
            (Self::ExternalUsb, StorageLocale::ZhCn) => "外接 USB 存储",
        }
    }
}

/// Snapshot metadata for a single storage drive / Steam library volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageDriveInfo {
    pub id: String,
    pub label: String,
    pub mount_point: PathBuf,
    pub kind: StorageDriveKind,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub writable: bool,
    pub mounted: bool,
    pub filesystem: String,
}

impl StorageDriveInfo {
    /// Used capacity in bytes (`total_bytes - available_bytes`, saturating at 0).
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    /// Returns `true` only when the drive is both mounted and writable.
    pub fn is_ready_for_write(&self) -> bool {
        self.mounted && self.writable
    }
}

/// Per-game storage footprint breakdown on a specific drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameStorageEntry {
    pub app_id: u32,
    pub name: String,
    pub drive_id: String,
    pub base_bytes: u64,
    pub shader_cache_bytes: u64,
    pub compatdata_bytes: u64,
    pub workshop_bytes: u64,
    pub dlc_bytes: u64,
}

impl GameStorageEntry {
    /// Base game + DLC installation bytes (never targeted by cache cleanup).
    pub fn game_content_bytes(&self) -> u64 {
        self.base_bytes.saturating_add(self.dlc_bytes)
    }

    /// Total bytes occupied by this game across base, DLC, shader cache,
    /// compatdata, and workshop content.
    pub fn total_bytes(&self) -> u64 {
        self.base_bytes
            .saturating_add(self.dlc_bytes)
            .saturating_add(self.shader_cache_bytes)
            .saturating_add(self.compatdata_bytes)
            .saturating_add(self.workshop_bytes)
    }
}

/// Per-category storage breakdown for one drive (for Steam Game Mode's
/// segmented storage bar).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveStorageSummary {
    pub total_bytes: u64,
    pub games_bytes: u64,
    pub shader_bytes: u64,
    pub compat_bytes: u64,
    pub workshop_bytes: u64,
    pub other_bytes: u64,
    pub free_bytes: u64,
}

impl DriveStorageSummary {
    /// Compute per-category byte totals for `drive` from all known `games`.
    /// Only entries whose `drive_id == drive.id` are counted toward this drive.
    pub fn compute(drive: &StorageDriveInfo, games: &[GameStorageEntry]) -> Self {
        let mut games_bytes: u64 = 0;
        let mut shader_bytes: u64 = 0;
        let mut compat_bytes: u64 = 0;
        let mut workshop_bytes: u64 = 0;

        for game in games.iter().filter(|g| g.drive_id == drive.id) {
            games_bytes = games_bytes.saturating_add(game.game_content_bytes());
            shader_bytes = shader_bytes.saturating_add(game.shader_cache_bytes);
            compat_bytes = compat_bytes.saturating_add(game.compatdata_bytes);
            workshop_bytes = workshop_bytes.saturating_add(game.workshop_bytes);
        }

        let free_bytes = drive.available_bytes.min(drive.total_bytes);
        // These are segments of one volume, not independent totals. Mixed
        // age or overflowing catalogue sizes must not project more bytes
        // than the measured volume can actually contain.
        let mut remaining = drive.total_bytes - free_bytes;
        for segment in [&mut games_bytes, &mut shader_bytes, &mut compat_bytes, &mut workshop_bytes] {
            *segment = (*segment).min(remaining);
            remaining -= *segment;
        }
        let other_bytes = remaining;

        Self {
            total_bytes: drive.total_bytes,
            games_bytes,
            shader_bytes,
            compat_bytes,
            workshop_bytes,
            other_bytes,
            free_bytes,
        }
    }

    /// Total used bytes (`total_bytes - free_bytes`).
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    /// Used fraction of the drive, strictly clamped to `0.0..=1.0`.
    pub fn usage_fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        let ratio = self.used_bytes() as f64 / self.total_bytes as f64;
        (ratio.clamp(0.0, 1.0) as f32).clamp(0.0, 1.0)
    }

    /// Fraction of the drive occupied by a single category, clamped to `0.0..=1.0`.
    pub fn category_fraction(&self, category_bytes: u64) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        let ratio = category_bytes as f64 / self.total_bytes as f64;
        (ratio.clamp(0.0, 1.0) as f32).clamp(0.0, 1.0)
    }
}

/// Reason why a cross-drive move preflight was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum MoveRejectionReason {
    #[error("source and destination refer to the same drive ({drive_id})")]
    SameDrive { drive_id: String },

    #[error("game is on drive '{game_drive_id}', not source drive '{src_drive_id}'")]
    SourceDriveMismatch {
        game_drive_id: String,
        src_drive_id: String,
    },

    #[error("drive '{drive_id}' has an invalid or unsafe mount path")]
    InvalidMountPath { drive_id: String },

    #[error("source drive '{drive_id}' is not mounted")]
    SourceNotMounted { drive_id: String },

    #[error("source drive '{drive_id}' is read-only; move cannot retire the original installation")]
    SourceReadOnly { drive_id: String },

    #[error("destination drive '{drive_id}' has no measured capacity")]
    CapacityUnknown { drive_id: String },

    #[error("destination drive '{drive_id}' ({kind:?}) is not mounted (silent fallback forbidden)")]
    DestinationNotMounted {
        drive_id: String,
        kind: StorageDriveKind,
    },

    #[error("destination drive '{drive_id}' ({kind:?}) is read-only (silent fallback forbidden)")]
    DestinationReadOnly {
        drive_id: String,
        kind: StorageDriveKind,
    },

    #[error(
        "insufficient space on destination drive '{drive_id}' ({kind:?}): need {required_bytes} bytes, have {available_bytes} bytes (short by {shortfall_bytes} bytes; silent fallback forbidden)"
    )]
    InsufficientSpace {
        drive_id: String,
        kind: StorageDriveKind,
        required_bytes: u64,
        available_bytes: u64,
        shortfall_bytes: u64,
    },
}

/// Result of cross-drive move preflight validation (L07.05 / L10.05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovePreflightResult {
    pub allowed: bool,
    pub app_id: u32,
    pub game_name: String,
    pub src_drive_id: String,
    pub dst_drive_id: String,
    pub dst_drive_kind: StorageDriveKind,
    pub payload_bytes: u64,
    pub headroom_bytes: u64,
    pub required_bytes: u64,
    pub available_bytes: u64,
    /// L07.05: Never silently redirect a failed removable-media move to internal storage.
    pub silent_fallback_forbidden: bool,
    /// Local save data is explicitly preserved across moves.
    pub preserves_local_saves: bool,
    /// Steam VDF configuration files are never modified by this preflight/plan.
    pub steam_vdf_untouched: bool,
    pub rejection: Option<MoveRejectionReason>,
}

impl MovePreflightResult {
    /// Returns `true` when preflight passed with no rejection reason.
    pub fn is_allowed(&self) -> bool {
        self.allowed && self.rejection.is_none()
    }

    /// Returns `true` when a removable destination was rejected and L07.05
    /// prevented any silent fallback to internal storage.
    pub fn blocked_without_fallback(&self) -> bool {
        !self.allowed && self.dst_drive_kind.is_removable() && self.silent_fallback_forbidden
    }
}

/// Compute required free-space headroom for moving `payload_bytes`:
/// `max(10% of payload_bytes, 512 MiB)`.
pub fn required_move_headroom(payload_bytes: u64) -> u64 {
    let percent_headroom =
        ((payload_bytes as u128).saturating_mul(MOVE_HEADROOM_PERCENT as u128) / 100) as u64;
    percent_headroom.max(MOVE_MIN_HEADROOM_BYTES)
}

/// Validate a mount path cross-platform (Linux POSIX paths and Windows paths)
/// without touching the filesystem.
fn is_valid_mount_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return false;
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return false;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    path.is_absolute() || raw.starts_with('/')
}

/// Normalize a mount path lexically so equivalent paths with trailing slashes
/// or mixed separators compare equal without touching the filesystem.
fn normalize_mount_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let is_posix_abs = trimmed.starts_with('/');
    let parts: Vec<&str> = trimmed
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    if is_posix_abs {
        if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        }
    } else {
        parts.join("/")
    }
}

fn same_mount_point(a: &Path, b: &Path) -> bool {
    let ka = normalize_mount_key(a);
    let kb = normalize_mount_key(b);
    !ka.is_empty() && ka == kb
}

/// Plan and validate a cross-drive game move from `src_drive` to `dst_drive`.
///
/// Preview only: validates supplied snapshots; does not copy, delete, or
/// reserve storage. Acceptance is not permission to execute a move.
///
/// Strictly enforces **L07.05**: if `dst_drive` (e.g. a microSD card) is
/// unmounted, read-only, or lacks `game.total_bytes() + headroom`, preflight
/// fails with the exact [`MoveRejectionReason`] and NEVER substitutes internal
/// storage. Always flags `preserves_local_saves: true` and
/// `steam_vdf_untouched: true`.
pub fn plan_game_move(
    game: &GameStorageEntry,
    src_drive: &StorageDriveInfo,
    dst_drive: &StorageDriveInfo,
) -> MovePreflightResult {
    let payload_bytes = game.total_bytes();
    let headroom_bytes = required_move_headroom(payload_bytes);
    let checked_required = payload_bytes.checked_add(headroom_bytes);
    let required_bytes = checked_required.unwrap_or(u64::MAX);
    let available_bytes = dst_drive.available_bytes.min(dst_drive.total_bytes);

    let mut result = MovePreflightResult {
        allowed: false,
        app_id: game.app_id,
        game_name: game.name.clone(),
        src_drive_id: src_drive.id.clone(),
        dst_drive_id: dst_drive.id.clone(),
        dst_drive_kind: dst_drive.kind,
        payload_bytes,
        headroom_bytes,
        required_bytes,
        available_bytes,
        silent_fallback_forbidden: true,
        preserves_local_saves: true,
        steam_vdf_untouched: true,
        rejection: None,
    };

    if src_drive.id == dst_drive.id
        || same_mount_point(&src_drive.mount_point, &dst_drive.mount_point)
    {
        result.rejection = Some(MoveRejectionReason::SameDrive {
            drive_id: dst_drive.id.clone(),
        });
        return result;
    }

    if game.drive_id != src_drive.id {
        result.rejection = Some(MoveRejectionReason::SourceDriveMismatch {
            game_drive_id: game.drive_id.clone(),
            src_drive_id: src_drive.id.clone(),
        });
        return result;
    }

    if !is_valid_mount_path(&src_drive.mount_point) {
        result.rejection = Some(MoveRejectionReason::InvalidMountPath {
            drive_id: src_drive.id.clone(),
        });
        return result;
    }

    if !src_drive.mounted {
        result.rejection = Some(MoveRejectionReason::SourceNotMounted {
            drive_id: src_drive.id.clone(),
        });
        return result;
    }

    if !src_drive.writable {
        result.rejection = Some(MoveRejectionReason::SourceReadOnly {
            drive_id: src_drive.id.clone(),
        });
        return result;
    }

    if !is_valid_mount_path(&dst_drive.mount_point) {
        result.rejection = Some(MoveRejectionReason::InvalidMountPath {
            drive_id: dst_drive.id.clone(),
        });
        return result;
    }

    if !dst_drive.mounted {
        result.rejection = Some(MoveRejectionReason::DestinationNotMounted {
            drive_id: dst_drive.id.clone(),
            kind: dst_drive.kind,
        });
        return result;
    }

    if !dst_drive.writable {
        result.rejection = Some(MoveRejectionReason::DestinationReadOnly {
            drive_id: dst_drive.id.clone(),
            kind: dst_drive.kind,
        });
        return result;
    }

    if dst_drive.total_bytes == 0 {
        result.rejection = Some(MoveRejectionReason::CapacityUnknown {
            drive_id: dst_drive.id.clone(),
        });
        return result;
    }

    if checked_required.is_none() || available_bytes < required_bytes {
        result.rejection = Some(MoveRejectionReason::InsufficientSpace {
            drive_id: dst_drive.id.clone(),
            kind: dst_drive.kind,
            required_bytes,
            available_bytes,
            shortfall_bytes: required_bytes.saturating_sub(available_bytes),
        });
        return result;
    }

    result.allowed = true;
    result
}

/// Operation kind validated by [`recheck_destination_before_commit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DestinationCommitKind {
    CrossDriveMove,
    Install,
}

/// Live in-memory observation of the selected destination library immediately
/// before submitting a cross-drive move or installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDestinationObservation<'a> {
    /// Live drive snapshot if the selected library is still present.
    pub drive: Option<&'a StorageDriveInfo>,
    /// Canonical/resolved mount point observed at commit time.
    pub resolved_mount_point: Option<&'a Path>,
    /// Whether the target path or library root resolved through a symlink or
    /// reparse point to another location.
    pub is_symlink_redirect: bool,
    /// Optional internal storage root used to detect silent removable-to-internal
    /// fallback (L07.05).
    pub internal_root: Option<&'a Path>,
}

/// Reason why a pre-commit destination recheck rejected a move or install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum DestinationCommitRejection {
    #[error("selected destination library '{drive_id}' is no longer present (original location and selection preserved)")]
    DestinationMissing { drive_id: String },

    #[error("selected destination library '{drive_id}' ({kind:?}) is no longer mounted (silent fallback forbidden)")]
    DestinationNotMounted {
        drive_id: String,
        kind: StorageDriveKind,
    },

    #[error("selected destination library '{drive_id}' ({kind:?}) is read-only (silent fallback forbidden)")]
    DestinationReadOnly {
        drive_id: String,
        kind: StorageDriveKind,
    },

    #[error(
        "selected destination library '{selected_drive_id}' was redirected from '{expected_mount}' to '{observed_target}' (silent fallback forbidden)"
    )]
    DestinationRedirected {
        selected_drive_id: String,
        expected_mount: String,
        observed_target: String,
    },

    #[error("destination library '{drive_id}' has an invalid or unsafe mount path")]
    InvalidMountPath { drive_id: String },

    #[error("destination library '{drive_id}' has no measured capacity")]
    CapacityUnknown { drive_id: String },

    #[error(
        "insufficient space on destination library '{drive_id}' ({kind:?}): need {required_bytes} bytes, have {available_bytes} bytes (short by {shortfall_bytes} bytes; silent fallback forbidden)"
    )]
    InsufficientSpace {
        drive_id: String,
        kind: StorageDriveKind,
        required_bytes: u64,
        available_bytes: u64,
        shortfall_bytes: u64,
    },

    #[error("cross-drive move source check failed: {reason}")]
    MoveSourceInvalid { reason: MoveRejectionReason },
}

/// Pure in-memory result of [`recheck_destination_before_commit`].
///
/// On failure, `allowed` is `false`, `preserved_source_drive_id` keeps the
/// original game location untouched, and `preserved_selected_drive_id` /
/// `preserved_selected_mount_point` retain the user's original target choice
/// without substituting internal storage or a redirected target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationCommitCheck {
    pub allowed: bool,
    pub kind: DestinationCommitKind,
    pub app_id: u32,
    pub preserved_source_drive_id: Option<String>,
    pub preserved_selected_drive_id: String,
    pub preserved_selected_mount_point: PathBuf,
    pub required_bytes: u64,
    pub available_bytes: u64,
    pub silent_fallback_forbidden: bool,
    pub preserves_local_saves: bool,
    pub steam_vdf_untouched: bool,
    pub rejection: Option<DestinationCommitRejection>,
}

impl DestinationCommitCheck {
    /// Returns `true` when the pre-commit recheck passed with no rejection.
    pub fn is_allowed(&self) -> bool {
        self.allowed && self.rejection.is_none()
    }
}

fn path_under_mount(path: &Path, root: &Path) -> bool {
    let p = normalize_mount_key(path);
    let r = normalize_mount_key(root);
    if p.is_empty() || r.is_empty() {
        return false;
    }
    if r == "/" {
        return p == "/";
    }
    p == r || p.starts_with(&format!("{r}/"))
}

/// Recheck the selected destination library immediately before committing a
/// cross-drive move or game installation (pure in-memory, zero disk writes).
///
/// Verifies that the selected target library:
/// 1. Is still present and mounted,
/// 2. Is still writable,
/// 3. Has sufficient free space for the operation, and
/// 4. Has not been redirected (via symlink, remount, or removable-to-internal
///    fallback) to another target.
///
/// On any failure, preserves the original source location and the user's
/// selected target without silently falling back to internal storage.
pub fn recheck_destination_before_commit(
    kind: DestinationCommitKind,
    app_id: u32,
    required_payload_bytes: u64,
    source: Option<(&GameStorageEntry, &StorageDriveInfo)>,
    selected_dst: &StorageDriveInfo,
    live: LiveDestinationObservation<'_>,
) -> DestinationCommitCheck {
    let mut result = DestinationCommitCheck {
        allowed: false,
        kind,
        app_id,
        preserved_source_drive_id: source.map(|(g, _)| g.drive_id.clone()),
        preserved_selected_drive_id: selected_dst.id.clone(),
        preserved_selected_mount_point: selected_dst.mount_point.clone(),
        required_bytes: required_payload_bytes,
        available_bytes: 0,
        silent_fallback_forbidden: true,
        preserves_local_saves: true,
        steam_vdf_untouched: true,
        rejection: None,
    };

    if !is_valid_mount_path(&selected_dst.mount_point) {
        result.rejection = Some(DestinationCommitRejection::InvalidMountPath {
            drive_id: selected_dst.id.clone(),
        });
        return result;
    }

    let Some(live_dst) = live.drive else {
        result.rejection = Some(DestinationCommitRejection::DestinationMissing {
            drive_id: selected_dst.id.clone(),
        });
        return result;
    };

    let expected_mount = selected_dst.mount_point.to_string_lossy().into_owned();
    let redirected = |observed: &Path| DestinationCommitRejection::DestinationRedirected {
        selected_drive_id: selected_dst.id.clone(),
        expected_mount: expected_mount.clone(),
        observed_target: observed.to_string_lossy().into_owned(),
    };

    if live.is_symlink_redirect {
        let observed = live.resolved_mount_point.unwrap_or(&live_dst.mount_point);
        result.rejection = Some(redirected(observed));
        return result;
    }

    if !is_valid_mount_path(&live_dst.mount_point) {
        result.rejection = Some(DestinationCommitRejection::InvalidMountPath {
            drive_id: live_dst.id.clone(),
        });
        return result;
    }

    if live_dst.id != selected_dst.id
        || !same_mount_point(&live_dst.mount_point, &selected_dst.mount_point)
        || (selected_dst.kind.is_removable() && !live_dst.kind.is_removable())
    {
        result.rejection = Some(redirected(&live_dst.mount_point));
        return result;
    }

    if let Some(resolved) = live.resolved_mount_point {
        if !is_valid_mount_path(resolved) {
            result.rejection = Some(DestinationCommitRejection::InvalidMountPath {
                drive_id: selected_dst.id.clone(),
            });
            return result;
        }
        if !same_mount_point(resolved, &selected_dst.mount_point) {
            result.rejection = Some(redirected(resolved));
            return result;
        }
        if selected_dst.kind.is_removable()
            && live.internal_root.is_some_and(|internal| path_under_mount(resolved, internal))
        {
            result.rejection = Some(redirected(resolved));
            return result;
        }
    }

    if selected_dst.kind.is_removable()
        && live.internal_root.is_some_and(|internal| path_under_mount(&live_dst.mount_point, internal))
    {
        result.rejection = Some(redirected(&live_dst.mount_point));
        return result;
    }

    if !live_dst.mounted {
        result.rejection = Some(DestinationCommitRejection::DestinationNotMounted {
            drive_id: selected_dst.id.clone(),
            kind: selected_dst.kind,
        });
        return result;
    }

    if !live_dst.writable {
        result.rejection = Some(DestinationCommitRejection::DestinationReadOnly {
            drive_id: selected_dst.id.clone(),
            kind: selected_dst.kind,
        });
        return result;
    }

    if live_dst.total_bytes == 0 {
        result.rejection = Some(DestinationCommitRejection::CapacityUnknown {
            drive_id: selected_dst.id.clone(),
        });
        return result;
    }

    let available_bytes = live_dst.available_bytes.min(live_dst.total_bytes);
    result.available_bytes = available_bytes;

    match kind {
        DestinationCommitKind::CrossDriveMove => {
            let Some((game, src_drive)) = source else {
                result.rejection = Some(DestinationCommitRejection::MoveSourceInvalid {
                    reason: MoveRejectionReason::SourceNotMounted {
                        drive_id: String::new(),
                    },
                });
                return result;
            };
            let plan = plan_game_move(game, src_drive, live_dst);
            result.required_bytes = plan.required_bytes;
            result.available_bytes = plan.available_bytes;
            if let Some(reason) = plan.rejection {
                result.rejection = Some(match reason {
                    MoveRejectionReason::InsufficientSpace {
                        drive_id,
                        kind,
                        required_bytes,
                        available_bytes,
                        shortfall_bytes,
                    } => DestinationCommitRejection::InsufficientSpace {
                        drive_id,
                        kind,
                        required_bytes,
                        available_bytes,
                        shortfall_bytes,
                    },
                    MoveRejectionReason::DestinationNotMounted { drive_id, kind } => {
                        DestinationCommitRejection::DestinationNotMounted { drive_id, kind }
                    }
                    MoveRejectionReason::DestinationReadOnly { drive_id, kind } => {
                        DestinationCommitRejection::DestinationReadOnly { drive_id, kind }
                    }
                    MoveRejectionReason::CapacityUnknown { drive_id } => {
                        DestinationCommitRejection::CapacityUnknown { drive_id }
                    }
                    other => DestinationCommitRejection::MoveSourceInvalid { reason: other },
                });
                return result;
            }
        }
        DestinationCommitKind::Install => {
            result.required_bytes = required_payload_bytes;
            if available_bytes == 0 || available_bytes < required_payload_bytes {
                result.rejection = Some(DestinationCommitRejection::InsufficientSpace {
                    drive_id: selected_dst.id.clone(),
                    kind: selected_dst.kind,
                    required_bytes: required_payload_bytes,
                    available_bytes,
                    shortfall_bytes: required_payload_bytes.saturating_sub(available_bytes),
                });
                return result;
            }
        }
    }

    result.allowed = true;
    result
}

/// Scoped cache/prefix cleanup selector (L10.09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CleanupScope {
    ImageCacheOnly,
    ShaderCacheForApp(u32),
    AllShaderCaches,
    CompatPrefixForApp(u32),
}

/// Category of a cleanup target produced by [`plan_scoped_cleanup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CleanupTargetKind {
    ImageCache,
    ShaderCache,
    CompatPrefix,
}

/// Single relative target scheduled in a [`ScopedCleanupPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupTargetEntry {
    pub app_id: Option<u32>,
    pub kind: CleanupTargetKind,
    pub relative_path: PathBuf,
    pub estimated_bytes: u64,
}

/// Asset categories explicitly protected from all cleanup scopes (L10.09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtectedAssetKind {
    LocalSaves,
    BaseGameFiles,
    DlcFiles,
    WorkshopContent,
    SteamVdfConfig,
}

/// Non-destructive plan describing which cache/prefix directories can be
/// reclaimed for a [`CleanupScope`] while guaranteeing saves and base game
/// files are never touched (L10.09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedCleanupPlan {
    pub scope: CleanupScope,
    pub targets: Vec<CleanupTargetEntry>,
    pub reclaimable_bytes: u64,
    /// L10.09 invariant: local saves are never included in cleanup.
    pub excludes_local_saves: bool,
    /// L10.09 invariant: base game files are never included in cleanup.
    pub excludes_base_game_files: bool,
    /// Steam VDF configuration files are never touched.
    pub steam_vdf_untouched: bool,
    /// True when cleaning a Proton/Wine compatdata prefix, signaling that
    /// save subtrees under `pfx/drive_c/users/steamuser` must be preserved.
    pub requires_save_preservation_guard: bool,
    pub protected_assets: Vec<ProtectedAssetKind>,
    pub excluded_save_patterns: Vec<String>,
}

const PROTECTED_PATTERNS: &[&str] = &[
    "steamapps/common/**",
    "userdata/*/remote/**",
    "pfx/drive_c/users/steamuser/Saved Games/**",
    "pfx/drive_c/users/steamuser/Documents/My Games/**",
    "pfx/drive_c/users/steamuser/AppData/**",
    "*.vdf",
];

/// Repair reviews have positive depot evidence, but ownership is not permission
/// to replace a save. Unknown existing content is always retained by the plan.
pub fn protected_repair_path(relative: &str) -> bool {
    let normalized = relative.replace('\\', "/").to_ascii_lowercase();
    let mut parts = normalized.split('/').peekable();
    while let Some(part) = parts.next() {
        if !crate::is_valid_folder_name(part) || part.chars().any(char::is_control)
            || matches!(part, "userdata" | "compatdata" | "saved" | "save" | "saves" | "savegames"
                | "savegame" | "savedgames" | "saved games" | "my games" | "savedata" | "save data"
                | "profiles" | "remote" | "steamapps" | "config")
            || part.starts_with("libraryfolders.vdf") || part.starts_with("appmanifest_") { return true; }
        if parts.peek().is_none() && (part.ends_with(".sav") || part.ends_with(".save") || part.ends_with(".savegame")
            || part.ends_with(".acf") || part.ends_with(".vdf") || part.ends_with(".bak")
            || part.ends_with(".srm") || part.ends_with(".sav.gz")) { return true; }
    }
    normalized.is_empty()
}

/// Reconcile a completed selected-copy removal against the whole same-app list,
/// not the primary game row. Missing/incomplete scans are never success evidence.
pub fn selected_copy_reconciled(complete: bool, selected: (&Path, &Path), before: &[(PathBuf, PathBuf)],
    after: &[(PathBuf, PathBuf)], manifest_present: bool, directory_present: bool) -> bool {
    if !complete || manifest_present || directory_present { return false; }
    let target = (selected.0.to_path_buf(), selected.1.to_path_buf());
    // One ACF per app per library: duplicate rows with different install
    // folders are ambiguous too. An exact multiset difference is then not
    // enough to prove it was the selected manifest that disappeared.
    let mut roots = std::collections::BTreeSet::new();
    let mut installs = std::collections::BTreeSet::new();
    for (root, install) in before {
        let safe = |p: &Path| !p.as_os_str().is_empty()
            && !p.components().any(|c| matches!(c, Component::ParentDir));
        if !safe(root) || !safe(install) || install == root || !install.starts_with(root)
            || !roots.insert(root.as_path()) || !installs.insert(install.as_path()) {
            return false;
        }
    }
    let mut expected = before.to_vec();
    if expected.iter().filter(|p| *p == &target).count() != 1 { return false; }
    expected.retain(|p| p != &target);
    expected.sort();
    let mut actual = after.to_vec();
    actual.sort();
    !expected.windows(2).any(|p| p[0] == p[1]) && actual == expected
}

/// Returns `true` if `path` matches a protected save, base-game, VDF, or
/// unsafe traversal path that must NEVER be deleted by cache cleanup.
pub fn is_path_protected_from_cleanup(path: &Path) -> bool {
    if path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return true;
    }
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return true;
    }
    let normalized = raw.replace('\\', "/").to_ascii_lowercase();
    if normalized.starts_with('/')
        || normalized.split('/').any(|seg| seg == "..")
        || normalized.ends_with(".vdf")
        || normalized.contains(".vdf.")
        || normalized.ends_with(".acf")
        || normalized.starts_with("config/")
        || normalized.contains("/config/")
        || normalized.contains("steamapps/common")
        || normalized.contains("steamapps/workshop")
        || normalized.contains("steamapps/music")
        || normalized.contains("userdata/")
        || normalized.contains("saved games")
        || normalized.contains("my games")
        || normalized.contains("appdata")
        || normalized == "saves"
        || normalized.starts_with("saves/")
        || normalized.contains("/saves")
        || normalized.ends_with("/saves")
    {
        return true;
    }
    false
}

/// Build a read-only scoped cleanup plan for `scope`.
///
/// Preview only: returns relative candidates without reading or deleting
/// files. The returned plan is not permission to remove any file.
///
/// Guarantees **L10.09**: base game installations, DLC, Workshop content,
/// Steam VDF files, and local saves are never included in cleanup targets.
pub fn plan_scoped_cleanup(
    scope: CleanupScope,
    games: &[GameStorageEntry],
    image_cache_bytes: u64,
) -> ScopedCleanupPlan {
    let mut targets = Vec::new();
    let mut requires_save_preservation_guard = false;

    match scope {
        CleanupScope::ImageCacheOnly => {
            if image_cache_bytes > 0 {
                targets.push(CleanupTargetEntry {
                    app_id: None,
                    kind: CleanupTargetKind::ImageCache,
                    relative_path: PathBuf::from("cache/images"),
                    estimated_bytes: image_cache_bytes,
                });
            }
        }
        CleanupScope::ShaderCacheForApp(app_id) => {
            let bytes = games
                .iter()
                .filter(|g| g.app_id == app_id)
                .fold(0u64, |acc, g| acc.saturating_add(g.shader_cache_bytes));
            if bytes > 0 {
                targets.push(CleanupTargetEntry {
                    app_id: Some(app_id),
                    kind: CleanupTargetKind::ShaderCache,
                    relative_path: PathBuf::from(format!("steamapps/shadercache/{app_id}")),
                    estimated_bytes: bytes,
                });
            }
        }
        CleanupScope::AllShaderCaches => {
            let mut per_app: BTreeMap<u32, u64> = BTreeMap::new();
            for game in games {
                if game.shader_cache_bytes > 0 {
                    let entry = per_app.entry(game.app_id).or_insert(0);
                    *entry = entry.saturating_add(game.shader_cache_bytes);
                }
            }
            for (app_id, bytes) in per_app {
                targets.push(CleanupTargetEntry {
                    app_id: Some(app_id),
                    kind: CleanupTargetKind::ShaderCache,
                    relative_path: PathBuf::from(format!("steamapps/shadercache/{app_id}")),
                    estimated_bytes: bytes,
                });
            }
        }
        CleanupScope::CompatPrefixForApp(app_id) => {
            requires_save_preservation_guard = true;
            let bytes = games
                .iter()
                .filter(|g| g.app_id == app_id)
                .fold(0u64, |acc, g| acc.saturating_add(g.compatdata_bytes));
            if bytes > 0 {
                targets.push(CleanupTargetEntry {
                    app_id: Some(app_id),
                    kind: CleanupTargetKind::CompatPrefix,
                    relative_path: PathBuf::from(format!("steamapps/compatdata/{app_id}")),
                    estimated_bytes: bytes,
                });
            }
        }
    }

    // Defense-in-depth: strip any target that could ever touch a protected path.
    targets.retain(|entry| !is_path_protected_from_cleanup(&entry.relative_path));

    let reclaimable_bytes = targets
        .iter()
        .fold(0u64, |acc, entry| acc.saturating_add(entry.estimated_bytes));

    ScopedCleanupPlan {
        scope,
        targets,
        reclaimable_bytes,
        excludes_local_saves: true,
        excludes_base_game_files: true,
        steam_vdf_untouched: true,
        requires_save_preservation_guard,
        protected_assets: vec![
            ProtectedAssetKind::LocalSaves,
            ProtectedAssetKind::BaseGameFiles,
            ProtectedAssetKind::DlcFiles,
            ProtectedAssetKind::WorkshopContent,
            ProtectedAssetKind::SteamVdfConfig,
        ],
        excluded_save_patterns: PROTECTED_PATTERNS
            .iter()
            .map(|p| (*p).to_string())
            .collect(),
    }
}

/// Validation errors from [`MicroSdFormatGuard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum MicroSdFormatGuardError {
    #[error("drive '{drive_id}' is {actual_kind:?}, not a microSD card")]
    NotMicroSd {
        drive_id: String,
        actual_kind: StorageDriveKind,
    },

    #[error("explicit user confirmation is required before building a microSD format preview")]
    ConfirmationRequired,

    #[error("block device path must be explicitly verified before building a microSD format preview")]
    DevicePathNotVerified,

    #[error("unsafe or invalid microSD device path: '{path}'")]
    UnsafeDevicePath { path: String },
}

/// Non-destructive read-only preview plan returned by [`MicroSdFormatGuard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicroSdFormatPreviewPlan {
    pub drive_id: String,
    pub device_path: PathBuf,
    pub target_filesystem: String,
    pub volume_label: String,
    /// Always `true`: read-only preview only.
    pub read_only_preview: bool,
    /// Always `false`: no formatting or block device writes are performed.
    pub destructive_execution_performed: bool,
    pub preview_steps: Vec<String>,
}

/// Safety guard for microSD format previews.
///
/// Requires `drive_kind == StorageDriveKind::MicroSd`,
/// `explicit_user_confirmation == true`, and `device_path_verified == true`
/// before returning a non-destructive read-only [`MicroSdFormatPreviewPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicroSdFormatGuard {
    pub drive_id: String,
    pub drive_kind: StorageDriveKind,
    pub device_path: PathBuf,
    pub target_filesystem: String,
    pub volume_label: String,
    pub explicit_user_confirmation: bool,
    pub device_path_verified: bool,
}

impl MicroSdFormatGuard {
    /// Validate caller-supplied guard preconditions and produce a read-only
    /// preview. Even a successful preview does not authorize formatting.
    /// Never opens the device, executes a command, or writes to disk.
    pub fn build_preview_plan(&self) -> Result<MicroSdFormatPreviewPlan, MicroSdFormatGuardError> {
        if self.drive_kind != StorageDriveKind::MicroSd {
            return Err(MicroSdFormatGuardError::NotMicroSd {
                drive_id: self.drive_id.clone(),
                actual_kind: self.drive_kind,
            });
        }

        if !self.explicit_user_confirmation {
            return Err(MicroSdFormatGuardError::ConfirmationRequired);
        }

        if !self.device_path_verified {
            return Err(MicroSdFormatGuardError::DevicePathNotVerified);
        }

        if !is_safe_device_path(&self.device_path) {
            return Err(MicroSdFormatGuardError::UnsafeDevicePath {
                path: self.device_path.to_string_lossy().into_owned(),
            });
        }

        let fs_name = if self.target_filesystem.trim().is_empty() {
            "ext4".to_string()
        } else {
            self.target_filesystem.trim().to_string()
        };

        let label = if self.volume_label.trim().is_empty() {
            "STEAMSD".to_string()
        } else {
            self.volume_label.trim().to_string()
        };

        let dev_display = self.device_path.to_string_lossy();
        let preview_steps = vec![
            format!("[PREVIEW ONLY] Verify removable microSD device path: {dev_display}"),
            format!("[PREVIEW ONLY] Unmount all mounted partitions on {dev_display}"),
            format!("[PREVIEW ONLY] Create {fs_name} filesystem with label '{label}' on {dev_display}"),
            format!("[PREVIEW ONLY] Remount {dev_display} and verify writable steamapps/ directory"),
        ];

        Ok(MicroSdFormatPreviewPlan {
            drive_id: self.drive_id.clone(),
            device_path: self.device_path.clone(),
            target_filesystem: fs_name,
            volume_label: label,
            read_only_preview: true,
            destructive_execution_performed: false,
            preview_steps,
        })
    }
}

fn is_safe_device_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return false;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        return false;
    }
    if matches!(normalized.as_str(), "/" | "/dev" | "/dev/") {
        return false;
    }
    path.is_absolute() || normalized.starts_with('/')
}

// ---------------------------------------------------------------------------
// Safe removable microSD / external USB unmount & eject guard (A4)
// ---------------------------------------------------------------------------

/// Validation errors returned by [`plan_removable_drive_eject`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum RemovableEjectError {
    #[error("drive '{drive_id}' ({kind:?}) is not removable media")]
    NotRemovable {
        drive_id: String,
        kind: StorageDriveKind,
    },
    #[error("mount path '{path}' is outside allowed removable mount roots (/run/media/<user>/* or /mnt/*)")]
    UnsafeMountPath { path: String },
    #[error("mount path '{path}' is a symlink and cannot be safely unmounted")]
    SymlinkMountPath { path: String },
    #[error("mount path '{path}' is not an active mount in /proc/mounts")]
    NotVerifiedInProcMounts { path: String },
    #[error("cannot eject drive while game {app_id} on this drive is running")]
    ActiveGameRunning { app_id: u32 },
    #[error("cannot eject drive while download for app {app_id} is active")]
    ActiveDownloadInProgress { app_id: u32 },
    #[error("explicit user confirmation is required before ejecting removable storage")]
    ConfirmationRequired,
}

/// Validated, argv-only removable media unmount plan (zero shell, zero Steam VDF mutation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovableEjectPlan {
    pub drive_id: String,
    pub mount_point: PathBuf,
    pub kind: StorageDriveKind,
    pub argv: Vec<String>,
    pub steam_vdf_untouched: bool,
}

/// Returns `true` ONLY for verified removable mount paths directly under
/// `/run/media/<user>/<mount>` or `/mnt/<mount>` (no traversal, no control chars,
/// never `/`, `/home`, `/etc`, `/run/vela-npu/*`, etc.).
pub fn is_verified_removable_mount_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty()
        || raw.contains('\0')
        || raw.chars().any(|c| c.is_control())
        || raw.contains('\\')
    {
        return false;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    if !raw.starts_with('/') {
        return false;
    }
    let segs: Vec<&str> = raw.split('/').filter(|s| !s.is_empty()).collect();
    if segs.iter().any(|s| *s == "." || *s == "..") {
        return false;
    }
    match segs.as_slice() {
        ["run", "media", user, mount, ..]
            if !user.is_empty() && !mount.is_empty() && !mount.starts_with('-') =>
        {
            true
        }
        ["mnt", mount, ..] if !mount.is_empty() && !mount.starts_with('-') => true,
        _ => false,
    }
}

/// Decode octal escape sequences used in Linux `/proc/mounts` (e.g. `\040` for space).
fn decode_proc_mounts_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let oct = &raw[i + 1..i + 4];
            if let Ok(val) = u8::from_str_radix(oct, 8) {
                out.push(val as char);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Check whether `mount_point` (or a Steam library path hosted on that mount point)
/// matches an exact verified removable mount entry in `/proc/mounts`.
/// Returns the matching mount point path if present.
pub fn find_verified_removable_mount_in_proc_mounts(
    proc_mounts: &str,
    path: &Path,
) -> Option<PathBuf> {
    let target = normalize_mount_key(path);
    if target.is_empty() {
        return None;
    }
    let mut best: Option<String> = None;
    for line in proc_mounts.lines() {
        let mut cols = line.split_whitespace();
        let Some(_dev) = cols.next() else { continue };
        let Some(raw_mp) = cols.next() else { continue };
        let decoded = decode_proc_mounts_escape(raw_mp);
        let mp = normalize_mount_key(Path::new(&decoded));
        if !is_verified_removable_mount_path(Path::new(&mp)) {
            continue;
        }
        let matches_exact = target == mp;
        let matches_child = target.starts_with(&format!("{mp}/"));
        if matches_exact || matches_child {
            if best.as_ref().is_none_or(|prev| mp.len() > prev.len()) {
                best = Some(mp);
            }
        }
    }
    best.map(PathBuf::from)
}

/// Validate all preconditions before unmounting/ejecting a removable microSD or
/// external USB drive (`A4`):
/// - `drive.kind` must be `MicroSd` or `ExternalUsb`
/// - Mount path must be under `/run/media/<user>/*` or `/mnt/*`
/// - Mount path must not be a symlink
/// - Mount path must be verified as an active mount in `/proc/mounts`
/// - No running game or active download may be using the drive
/// - `explicit_confirmed` must be `true` (UI modal defaults to Cancel)
/// - Never touches Steam VDF files
pub fn plan_removable_drive_eject(
    drive: &StorageDriveInfo,
    proc_mounts: &str,
    running_apps_on_drive: &[u32],
    active_download_on_drive: Option<u32>,
    explicit_confirmed: bool,
    is_symlink: bool,
) -> Result<RemovableEjectPlan, RemovableEjectError> {
    if !drive.kind.is_removable() {
        return Err(RemovableEjectError::NotRemovable {
            drive_id: drive.id.clone(),
            kind: drive.kind,
        });
    }
    if !is_verified_removable_mount_path(&drive.mount_point) {
        return Err(RemovableEjectError::UnsafeMountPath {
            path: drive.mount_point.to_string_lossy().into_owned(),
        });
    }
    if is_symlink {
        return Err(RemovableEjectError::SymlinkMountPath {
            path: drive.mount_point.to_string_lossy().into_owned(),
        });
    }
    let Some(verified_mount) =
        find_verified_removable_mount_in_proc_mounts(proc_mounts, &drive.mount_point)
    else {
        return Err(RemovableEjectError::NotVerifiedInProcMounts {
            path: drive.mount_point.to_string_lossy().into_owned(),
        });
    };
    if let Some(&app_id) = running_apps_on_drive.first() {
        return Err(RemovableEjectError::ActiveGameRunning { app_id });
    }
    if let Some(app_id) = active_download_on_drive {
        return Err(RemovableEjectError::ActiveDownloadInProgress { app_id });
    }
    if !explicit_confirmed {
        return Err(RemovableEjectError::ConfirmationRequired);
    }
    let mount_str = verified_mount.to_string_lossy().into_owned();
    Ok(RemovableEjectPlan {
        drive_id: drive.id.clone(),
        mount_point: verified_mount,
        kind: drive.kind,
        argv: vec!["umount".into(), "--".into(), mount_str],
        steam_vdf_untouched: true,
    })
}

/// Format a byte count into a human-readable string for `en` or `zh-CN`.
pub fn format_bytes(bytes: u64, locale: StorageLocale) -> String {
    if bytes < KIB {
        return match locale {
            StorageLocale::En => format!("{bytes} B"),
            StorageLocale::ZhCn => format!("{bytes} 字节"),
        };
    }
    if bytes < MIB {
        return format!("{:.1} KB", bytes as f64 / KIB as f64);
    }
    if bytes < GIB {
        return format!("{:.1} MB", bytes as f64 / MIB as f64);
    }
    if bytes < TIB {
        return format!("{:.2} GB", bytes as f64 / GIB as f64);
    }
    format!("{:.2} TB", bytes as f64 / TIB as f64)
}

/// Convenience wrapper for English human-readable byte formatting.
pub fn format_bytes_en(bytes: u64) -> String {
    format_bytes(bytes, StorageLocale::En)
}

/// Convenience wrapper for Simplified Chinese (`zh-CN`) human-readable byte formatting.
pub fn format_bytes_zh_cn(bytes: u64) -> String {
    format_bytes(bytes, StorageLocale::ZhCn)
}

/// Format a localized drive capacity summary (`free` of `total`).
pub fn format_drive_capacity(summary: &DriveStorageSummary, locale: StorageLocale) -> String {
    let free = format_bytes(summary.free_bytes, locale);
    let total = format_bytes(summary.total_bytes, locale);
    match locale {
        StorageLocale::En => format!("{free} free of {total}"),
        StorageLocale::ZhCn => format!("可用 {free} / 共 {total}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn internal_drive(total_gib: u64, avail_gib: u64) -> StorageDriveInfo {
        StorageDriveInfo {
            id: "internal-ufs".to_string(),
            label: "Internal UFS".to_string(),
            mount_point: PathBuf::from("/home/deck/.local/share/Steam"),
            kind: StorageDriveKind::InternalUfsNvme,
            total_bytes: total_gib * GIB,
            available_bytes: avail_gib * GIB,
            writable: true,
            mounted: true,
            filesystem: "btrfs".to_string(),
        }
    }

    fn sd_drive(total_gib: u64, avail_gib: u64, mounted: bool, writable: bool) -> StorageDriveInfo {
        StorageDriveInfo {
            id: "microsd-0".to_string(),
            label: "SanDisk 512G".to_string(),
            mount_point: PathBuf::from("/run/media/mmcblk0p1"),
            kind: StorageDriveKind::MicroSd,
            total_bytes: total_gib * GIB,
            available_bytes: avail_gib * GIB,
            writable,
            mounted,
            filesystem: "ext4".to_string(),
        }
    }

    fn sample_game(app_id: u32, drive_id: &str, base_gib: u64) -> GameStorageEntry {
        GameStorageEntry {
            app_id,
            name: format!("Game {app_id}"),
            drive_id: drive_id.to_string(),
            base_bytes: base_gib * GIB,
            shader_cache_bytes: 256 * MIB,
            compatdata_bytes: 512 * MIB,
            workshop_bytes: 128 * MIB,
            dlc_bytes: GIB,
        }
    }

    #[test]
    fn drive_storage_summary_computes_categories_and_clamps_usage() {
        let drive = internal_drive(500, 300);
        let g1 = sample_game(1091500, "internal-ufs", 60);
        let g2 = sample_game(1245620, "internal-ufs", 40);
        let other_drive_game = sample_game(730, "microsd-0", 30);

        let summary = DriveStorageSummary::compute(&drive, &[g1, g2, other_drive_game]);

        assert_eq!(summary.total_bytes, 500 * GIB);
        assert_eq!(summary.free_bytes, 300 * GIB);
        assert_eq!(summary.games_bytes, (60 + 1 + 40 + 1) * GIB);
        assert_eq!(summary.shader_bytes, 512 * MIB);
        assert_eq!(summary.compat_bytes, GIB);
        assert_eq!(summary.workshop_bytes, 256 * MIB);

        let accounted = summary.games_bytes
            + summary.shader_bytes
            + summary.compat_bytes
            + summary.workshop_bytes;
        assert_eq!(summary.other_bytes, 200 * GIB - accounted);
        assert!((summary.usage_fraction() - 0.4).abs() < 1e-5);
    }

    #[test]
    fn drive_storage_summary_handles_zero_and_overflow_capacities() {
        let zero_drive = StorageDriveInfo {
            total_bytes: 0,
            available_bytes: 0,
            ..internal_drive(0, 0)
        };
        let zero_summary = DriveStorageSummary::compute(&zero_drive, &[]);
        assert_eq!(zero_summary.usage_fraction(), 0.0);
        assert_eq!(zero_summary.category_fraction(1024), 0.0);

        let full_drive = internal_drive(100, 0);
        let full_summary = DriveStorageSummary::compute(&full_drive, &[]);
        assert_eq!(full_summary.usage_fraction(), 1.0);

        // Available > total should clamp free_bytes to total_bytes and usage to 0.0.
        let weird_drive = StorageDriveInfo {
            total_bytes: 100 * GIB,
            available_bytes: 150 * GIB,
            ..internal_drive(100, 100)
        };
        let weird_summary = DriveStorageSummary::compute(&weird_drive, &[]);
        assert_eq!(weird_summary.free_bytes, 100 * GIB);
        assert_eq!(weird_summary.usage_fraction(), 0.0);
    }

    #[test]
    fn wave3_cross_drive_needs_a_retirable_source_and_a_measured_destination() {
        let src = internal_drive(128, 70);
        let game = sample_game(73, &src.id, 5);
        let dst = sd_drive(64, 50, true, true);
        let readonly = StorageDriveInfo { writable: false, ..src.clone() };
        let blocked = plan_game_move(&game, &readonly, &dst);
        assert!(matches!(blocked.rejection, Some(MoveRejectionReason::SourceReadOnly { .. })));
        assert!(blocked.blocked_without_fallback());
        let unknown = StorageDriveInfo { total_bytes: 0, ..dst };
        let blocked = plan_game_move(&game, &src, &unknown);
        assert!(matches!(blocked.rejection, Some(MoveRejectionReason::CapacityUnknown { .. })));
        assert_eq!(blocked.available_bytes, 0);
        assert!(blocked.blocked_without_fallback());
    }

    #[test]
    fn move_preflight_succeeds_with_sufficient_headroom_and_safety_flags() {
        let src = internal_drive(512, 200);
        let dst = sd_drive(512, 100, true, true);
        let game = sample_game(1245620, "internal-ufs", 40);

        let plan = plan_game_move(&game, &src, &dst);

        assert!(plan.is_allowed());
        assert_eq!(plan.rejection, None);
        assert_eq!(plan.dst_drive_id, "microsd-0");
        assert_eq!(plan.dst_drive_kind, StorageDriveKind::MicroSd);
        assert!(plan.silent_fallback_forbidden);
        assert!(plan.preserves_local_saves);
        assert!(plan.steam_vdf_untouched);
        assert!(!plan.blocked_without_fallback());

        let expected_headroom = required_move_headroom(game.total_bytes());
        assert_eq!(plan.headroom_bytes, expected_headroom);
        assert_eq!(plan.required_bytes, game.total_bytes() + expected_headroom);
    }

    #[test]
    fn cross_drive_recheck_reports_live_capacity_and_keeps_original_selection() {
        let source = internal_drive(100, 60);
        let selected = sd_drive(100, 50, true, true);
        let original = GameStorageEntry {
            app_id: 42,
            name: "Synthetic original".into(),
            drive_id: source.id.clone(),
            base_bytes: 10 * GIB,
            shader_cache_bytes: 0,
            compatdata_bytes: 0,
            workshop_bytes: 0,
            dlc_bytes: 0,
        };
        let required = 11 * GIB;
        let preview = plan_game_move(&original, &source, &selected);
        assert!(preview.is_allowed());
        assert_eq!(preview.required_bytes, required);

        let recheck = |measured: &StorageDriveInfo| {
            let check = recheck_destination_before_commit(
                DestinationCommitKind::CrossDriveMove,
                original.app_id,
                original.total_bytes(),
                Some((&original, &source)),
                &selected,
                LiveDestinationObservation {
                    drive: Some(measured),
                    resolved_mount_point: Some(&selected.mount_point),
                    is_symlink_redirect: false,
                    internal_root: Some(&source.mount_point),
                },
            );
            assert_eq!(check.app_id, original.app_id);
            assert_eq!(check.preserved_source_drive_id.as_deref(), Some(source.id.as_str()));
            assert_eq!(check.preserved_selected_drive_id, selected.id);
            assert_eq!(check.preserved_selected_mount_point, selected.mount_point);
            assert!(check.silent_fallback_forbidden);
            assert!(check.preserves_local_saves);
            assert!(check.steam_vdf_untouched);
            check
        };

        // The free counter can be stale across a capacity change. Never let
        // an optimistic counter on the same card obscure the measured limit.
        let mut live = selected.clone();
        live.total_bytes = required - 1;
        let shrunk = recheck(&live);
        assert!(!shrunk.is_allowed());
        assert_eq!(shrunk.required_bytes, required);
        assert_eq!(shrunk.available_bytes, required - 1);
        assert_eq!(
            shrunk.rejection,
            Some(DestinationCommitRejection::InsufficientSpace {
                drive_id: selected.id.clone(),
                kind: selected.kind,
                required_bytes: required,
                available_bytes: required - 1,
                shortfall_bytes: 1,
            })
        );

        live.total_bytes = 0;
        let unmeasured = recheck(&live);
        assert!(!unmeasured.is_allowed());
        assert_eq!(
            unmeasured.rejection,
            Some(DestinationCommitRejection::CapacityUnknown {
                drive_id: selected.id.clone(),
            })
        );

        live.total_bytes = required;
        live.available_bytes = 0;
        let full = recheck(&live);
        assert!(!full.is_allowed());
        assert_eq!(
            full.rejection,
            Some(DestinationCommitRejection::InsufficientSpace {
                drive_id: selected.id.clone(),
                kind: selected.kind,
                required_bytes: required,
                available_bytes: 0,
                shortfall_bytes: required,
            })
        );

        live.available_bytes = required;
        let recovered = recheck(&live);
        assert!(recovered.is_allowed());
        assert_eq!(recovered.available_bytes, required);
        assert_eq!(recovered.required_bytes, required);
    }

    #[test]
    fn move_preflight_enforces_minimum_512_mib_headroom_for_small_games() {
        let src = internal_drive(512, 200);
        let small_game = GameStorageEntry {
            app_id: 400,
            name: "Portal".to_string(),
            drive_id: "internal-ufs".to_string(),
            base_bytes: 200 * MIB,
            shader_cache_bytes: 0,
            compatdata_bytes: 0,
            workshop_bytes: 0,
            dlc_bytes: 0,
        };

        // 200 MiB payload -> 10% is 20 MiB, so min headroom 512 MiB applies -> 712 MiB required.
        assert_eq!(required_move_headroom(small_game.total_bytes()), 512 * MIB);

        let tight_dst = StorageDriveInfo {
            available_bytes: 700 * MIB,
            ..sd_drive(64, 1, true, true)
        };
        let rejected = plan_game_move(&small_game, &src, &tight_dst);
        assert!(!rejected.is_allowed());
        assert!(rejected.blocked_without_fallback());
        assert!(matches!(
            rejected.rejection,
            Some(MoveRejectionReason::InsufficientSpace {
                shortfall_bytes,
                ..
            }) if shortfall_bytes == 12 * MIB
        ));

        let exact_dst = StorageDriveInfo {
            available_bytes: 712 * MIB,
            ..sd_drive(64, 1, true, true)
        };
        let accepted = plan_game_move(&small_game, &src, &exact_dst);
        assert!(accepted.is_allowed());
    }

    #[test]
    fn move_preflight_rejects_same_drive_by_id_or_mount_point() {
        let src = internal_drive(512, 200);
        let same_mount_other_id = StorageDriveInfo {
            id: "alias-internal".to_string(),
            ..src.clone()
        };
        let game = sample_game(620, "internal-ufs", 10);

        let by_id = plan_game_move(&game, &src, &src);
        assert!(!by_id.is_allowed());
        assert!(matches!(by_id.rejection, Some(MoveRejectionReason::SameDrive { .. })));

        let by_mount = plan_game_move(&game, &src, &same_mount_other_id);
        assert!(!by_mount.is_allowed());
        assert!(matches!(by_mount.rejection, Some(MoveRejectionReason::SameDrive { .. })));
    }

    #[test]
    fn move_preflight_enforces_l07_05_sd_no_fallback_when_unmounted_readonly_or_full() {
        let src = internal_drive(512, 400);
        let game = sample_game(1091500, "internal-ufs", 50);

        // 1. Unmounted SD card -> must fail, never redirect to internal-ufs.
        let unmounted_sd = sd_drive(512, 400, false, true);
        let r1 = plan_game_move(&game, &src, &unmounted_sd);
        assert!(!r1.is_allowed());
        assert!(r1.blocked_without_fallback());
        assert_eq!(r1.dst_drive_id, "microsd-0");
        assert!(r1.preserves_local_saves);
        assert!(r1.steam_vdf_untouched);
        assert!(matches!(
            r1.rejection,
            Some(MoveRejectionReason::DestinationNotMounted {
                kind: StorageDriveKind::MicroSd,
                ..
            })
        ));

        // 2. Read-only SD card -> must fail, never redirect to internal-ufs.
        let readonly_sd = sd_drive(512, 400, true, false);
        let r2 = plan_game_move(&game, &src, &readonly_sd);
        assert!(!r2.is_allowed());
        assert!(r2.blocked_without_fallback());
        assert_eq!(r2.dst_drive_id, "microsd-0");
        assert!(matches!(
            r2.rejection,
            Some(MoveRejectionReason::DestinationReadOnly {
                kind: StorageDriveKind::MicroSd,
                ..
            })
        ));

        // 3. Full SD card -> must fail, never redirect to internal-ufs.
        let full_sd = sd_drive(512, 10, true, true);
        let r3 = plan_game_move(&game, &src, &full_sd);
        assert!(!r3.is_allowed());
        assert!(r3.blocked_without_fallback());
        assert_eq!(r3.dst_drive_id, "microsd-0");
        assert!(matches!(
            r3.rejection,
            Some(MoveRejectionReason::InsufficientSpace {
                kind: StorageDriveKind::MicroSd,
                ..
            })
        ));
    }

    #[test]
    fn scoped_cleanup_never_includes_saves_base_games_or_vdf_files() {
        let games = vec![
            sample_game(1091500, "internal-ufs", 60),
            sample_game(1245620, "microsd-0", 40),
        ];

        // ImageCacheOnly
        let img_plan = plan_scoped_cleanup(CleanupScope::ImageCacheOnly, &games, 180 * MIB);
        assert_eq!(img_plan.reclaimable_bytes, 180 * MIB);
        assert_eq!(img_plan.targets.len(), 1);
        assert_eq!(img_plan.targets[0].kind, CleanupTargetKind::ImageCache);
        assert!(img_plan.excludes_local_saves);
        assert!(img_plan.excludes_base_game_files);
        assert!(img_plan.steam_vdf_untouched);
        assert!(!img_plan.requires_save_preservation_guard);

        // ShaderCacheForApp
        let one_shader = plan_scoped_cleanup(CleanupScope::ShaderCacheForApp(1091500), &games, 0);
        assert_eq!(one_shader.reclaimable_bytes, 256 * MIB);
        assert_eq!(one_shader.targets.len(), 1);
        assert_eq!(one_shader.targets[0].app_id, Some(1091500));
        assert!(one_shader.excludes_local_saves);
        assert!(one_shader.excludes_base_game_files);

        // AllShaderCaches
        let all_shaders = plan_scoped_cleanup(CleanupScope::AllShaderCaches, &games, 0);
        assert_eq!(all_shaders.reclaimable_bytes, 512 * MIB);
        assert_eq!(all_shaders.targets.len(), 2);
        assert!(all_shaders.excludes_local_saves);
        assert!(all_shaders.excludes_base_game_files);

        // CompatPrefixForApp
        let compat_plan = plan_scoped_cleanup(CleanupScope::CompatPrefixForApp(1245620), &games, 0);
        assert_eq!(compat_plan.reclaimable_bytes, 512 * MIB);
        assert!(compat_plan.requires_save_preservation_guard);
        assert!(compat_plan.excludes_local_saves);
        assert!(compat_plan.excludes_base_game_files);
        assert!(compat_plan.steam_vdf_untouched);

        // Verify none of the planned targets match protected paths.
        for plan in [&img_plan, &one_shader, &all_shaders, &compat_plan] {
            assert!(plan.protected_assets.contains(&ProtectedAssetKind::LocalSaves));
            assert!(plan.protected_assets.contains(&ProtectedAssetKind::BaseGameFiles));
            assert!(plan.protected_assets.contains(&ProtectedAssetKind::SteamVdfConfig));
            for target in &plan.targets {
                assert!(!is_path_protected_from_cleanup(&target.relative_path));
            }
        }

        // Verify protected path detector catches saves, base games, VDFs, and traversal.
        assert!(is_path_protected_from_cleanup(Path::new("steamapps/common/EldenRing")));
        assert!(is_path_protected_from_cleanup(Path::new("userdata/12345/remote/save.dat")));
        assert!(is_path_protected_from_cleanup(Path::new(
            "steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing"
        )));
        assert!(is_path_protected_from_cleanup(Path::new("steamapps/libraryfolders.vdf")));
        assert!(is_path_protected_from_cleanup(Path::new("../escape")));
    }

    #[test]
    fn microsd_format_guard_requires_both_flags_and_microsd_kind() {
        let base_guard = MicroSdFormatGuard {
            drive_id: "microsd-0".to_string(),
            drive_kind: StorageDriveKind::MicroSd,
            device_path: PathBuf::from("/dev/mmcblk1"),
            target_filesystem: "ext4".to_string(),
            volume_label: "ODIN_SD".to_string(),
            explicit_user_confirmation: false,
            device_path_verified: false,
        };

        assert_eq!(
            base_guard.build_preview_plan(),
            Err(MicroSdFormatGuardError::ConfirmationRequired)
        );

        let confirmed_only = MicroSdFormatGuard {
            explicit_user_confirmation: true,
            ..base_guard.clone()
        };
        assert_eq!(
            confirmed_only.build_preview_plan(),
            Err(MicroSdFormatGuardError::DevicePathNotVerified)
        );

        let internal_rejected = MicroSdFormatGuard {
            drive_kind: StorageDriveKind::InternalUfsNvme,
            explicit_user_confirmation: true,
            device_path_verified: true,
            ..base_guard.clone()
        };
        assert!(matches!(
            internal_rejected.build_preview_plan(),
            Err(MicroSdFormatGuardError::NotMicroSd {
                actual_kind: StorageDriveKind::InternalUfsNvme,
                ..
            })
        ));

        let unsafe_path = MicroSdFormatGuard {
            device_path: PathBuf::from("/dev/../etc/passwd"),
            explicit_user_confirmation: true,
            device_path_verified: true,
            ..base_guard.clone()
        };
        assert!(matches!(
            unsafe_path.build_preview_plan(),
            Err(MicroSdFormatGuardError::UnsafeDevicePath { .. })
        ));

        let ready = MicroSdFormatGuard {
            explicit_user_confirmation: true,
            device_path_verified: true,
            ..base_guard
        };
        let preview = ready.build_preview_plan().expect("valid microSD preview");
        assert!(preview.read_only_preview);
        assert!(!preview.destructive_execution_performed);
        assert_eq!(preview.target_filesystem, "ext4");
        assert_eq!(preview.volume_label, "ODIN_SD");
        assert!(!preview.preview_steps.is_empty());
        assert!(preview.preview_steps.iter().all(|s| s.starts_with("[PREVIEW ONLY]")));
    }

    #[test]
    fn byte_formatters_support_en_and_zh_cn() {
        assert_eq!(format_bytes_en(0), "0 B");
        assert_eq!(format_bytes_zh_cn(0), "0 字节");
        assert_eq!(format_bytes_en(512), "512 B");
        assert_eq!(format_bytes_zh_cn(512), "512 字节");
        assert_eq!(format_bytes_en(1536), "1.5 KB");
        assert_eq!(format_bytes_zh_cn(1536), "1.5 KB");
        assert_eq!(format_bytes_en(512 * MIB), "512.0 MB");
        assert_eq!(format_bytes_zh_cn(512 * MIB), "512.0 MB");
        assert_eq!(format_bytes_en(3 * GIB / 2), "1.50 GB");
        assert_eq!(format_bytes_zh_cn(3 * GIB / 2), "1.50 GB");
        assert_eq!(format_bytes_en(2 * TIB), "2.00 TB");
        assert_eq!(format_bytes_zh_cn(2 * TIB), "2.00 TB");

        let summary = DriveStorageSummary::compute(&sd_drive(512, 128, true, true), &[]);
        assert_eq!(
            format_drive_capacity(&summary, StorageLocale::En),
            "128.00 GB free of 512.00 GB"
        );
        assert_eq!(
            format_drive_capacity(&summary, StorageLocale::ZhCn),
            "可用 128.00 GB / 共 512.00 GB"
        );
        assert_eq!(
            StorageDriveKind::MicroSd.display_name(StorageLocale::ZhCn),
            "microSD 存储卡"
        );
        assert_eq!(
            StorageDriveKind::InternalUfsNvme.display_name(StorageLocale::En),
            "Internal Drive (UFS/NVMe)"
        );
    }

    #[test]
    fn move_preflight_blocks_path_traversal_overflow_and_normalized_same_mount() {
        let src = internal_drive(512, 200);
        let game = sample_game(620, "internal-ufs", 10);

        // Trailing slash / redundant `.` on same mount must still be rejected as SameDrive.
        let alias_same_mount = StorageDriveInfo {
            id: "alias-sd".to_string(),
            mount_point: PathBuf::from("/home/deck/./.local/share/Steam/"),
            ..sd_drive(512, 400, true, true)
        };
        let same = plan_game_move(&game, &src, &alias_same_mount);
        assert!(!same.is_allowed());
        assert!(matches!(same.rejection, Some(MoveRejectionReason::SameDrive { .. })));

        // Cross-platform traversal (`..` with backslashes), relative path, and NUL byte.
        for bad in [
            "/run/media/..\\escape",
            "/run/media/mmcblk0p1/../../etc",
            "relative/path",
            "/run/media/sd\0bad",
            "/run/media/sd\nbad",
        ] {
            let bad_dst = StorageDriveInfo {
                mount_point: PathBuf::from(bad),
                ..sd_drive(512, 400, true, true)
            };
            let res = plan_game_move(&game, &src, &bad_dst);
            assert!(!res.is_allowed(), "expected rejection for {bad:?}");
            assert!(res.steam_vdf_untouched);
            assert!(matches!(
                res.rejection,
                Some(MoveRejectionReason::InvalidMountPath { .. })
            ));
        }

        // Payload + headroom overflow must fail with InsufficientSpace even if available == u64::MAX.
        let huge_game = GameStorageEntry {
            base_bytes: u64::MAX,
            shader_cache_bytes: 0,
            compatdata_bytes: 0,
            workshop_bytes: 0,
            dlc_bytes: 0,
            ..game.clone()
        };
        let max_dst = StorageDriveInfo {
            total_bytes: u64::MAX,
            available_bytes: u64::MAX,
            ..sd_drive(512, 400, true, true)
        };
        let overflow = plan_game_move(&huge_game, &src, &max_dst);
        assert!(!overflow.is_allowed());
        assert!(overflow.steam_vdf_untouched);
        assert!(matches!(
            overflow.rejection,
            Some(MoveRejectionReason::InsufficientSpace { .. })
        ));

        // Bogus available_bytes > total_bytes must clamp to total_bytes during headroom check.
        let bogus_dst = StorageDriveInfo {
            total_bytes: 5 * GIB,
            available_bytes: 500 * GIB,
            ..sd_drive(5, 5, true, true)
        };
        let clamped = plan_game_move(&game, &src, &bogus_dst);
        assert!(!clamped.is_allowed());
        assert_eq!(clamped.available_bytes, 5 * GIB);
        assert!(matches!(
            clamped.rejection,
            Some(MoveRejectionReason::InsufficientSpace { .. })
        ));
    }

    #[test]
    fn cleanup_protection_blocks_absolute_paths_vdf_acf_music_and_mixed_traversal() {
        for protected in [
            "/etc/passwd",
            "steamapps\\..\\..\\etc\\passwd",
            "steamapps/appmanifest_730.acf",
            "steamapps/libraryfolders.vdf.bak",
            "config/localconfig.vdf",
            "steamapps/music/Example OST",
            "saves/slot1.sav",
            "cache/images\0evil",
        ] {
            assert!(
                is_path_protected_from_cleanup(Path::new(protected)),
                "expected {protected:?} to be protected from cleanup"
            );
        }
    }

    #[test]
    fn removable_mount_path_and_proc_mounts_validation_enforces_a4_redlines() {
        assert!(is_verified_removable_mount_path(Path::new("/run/media/odin/SDCARD")));
        assert!(is_verified_removable_mount_path(Path::new("/run/media/odin/SDCARD/SteamLibrary")));
        assert!(is_verified_removable_mount_path(Path::new("/mnt/usb0")));

        for rejected in [
            "/",
            "/home/odin",
            "/etc",
            "/run/media",
            "/run/media/odin",
            "/run/media/odin/-evil",
            "/run/media/odin/../etc",
            "/run/vela-npu/power",
            "/mnt",
            "/mnt/-bad",
            "relative/path",
        ] {
            assert!(
                !is_verified_removable_mount_path(Path::new(rejected)),
                "expected {rejected:?} to be rejected"
            );
        }

        let proc_mounts = "\
/dev/sda2 / ext4 rw,relatime 0 0
/dev/mmcblk0p1 /run/media/odin/My\\040SD ext4 rw,nosuid,nodev 0 0
/dev/sdb1 /mnt/usb0 exfat rw,nosuid,nodev 0 0
";
        assert_eq!(
            find_verified_removable_mount_in_proc_mounts(
                proc_mounts,
                Path::new("/run/media/odin/My SD/SteamLibrary"),
            ),
            Some(PathBuf::from("/run/media/odin/My SD"))
        );
        assert_eq!(
            find_verified_removable_mount_in_proc_mounts(proc_mounts, Path::new("/")),
            None
        );

        let sd_drive = StorageDriveInfo {
            id: "sd0".into(),
            label: "SD".into(),
            mount_point: PathBuf::from("/run/media/odin/My SD/SteamLibrary"),
            kind: StorageDriveKind::MicroSd,
            total_bytes: 512 * GIB,
            available_bytes: 200 * GIB,
            writable: true,
            mounted: true,
            filesystem: "ext4".into(),
        };

        // Requires explicit confirmation (modal defaults to Cancel).
        assert_eq!(
            plan_removable_drive_eject(&sd_drive, proc_mounts, &[], None, false, false),
            Err(RemovableEjectError::ConfirmationRequired)
        );
        // Rejects symlinks, running games, and active downloads.
        assert!(matches!(
            plan_removable_drive_eject(&sd_drive, proc_mounts, &[], None, true, true),
            Err(RemovableEjectError::SymlinkMountPath { .. })
        ));
        assert_eq!(
            plan_removable_drive_eject(&sd_drive, proc_mounts, &[730], None, true, false),
            Err(RemovableEjectError::ActiveGameRunning { app_id: 730 })
        );
        assert_eq!(
            plan_removable_drive_eject(&sd_drive, proc_mounts, &[], Some(570), true, false),
            Err(RemovableEjectError::ActiveDownloadInProgress { app_id: 570 })
        );
        // Rejects internal drives.
        let mut internal = sd_drive.clone();
        internal.kind = StorageDriveKind::InternalUfsNvme;
        assert!(matches!(
            plan_removable_drive_eject(&internal, proc_mounts, &[], None, true, false),
            Err(RemovableEjectError::NotRemovable { .. })
        ));
        // Valid confirmed eject produces argv-only umount plan with zero VDF mutation.
        let plan = plan_removable_drive_eject(&sd_drive, proc_mounts, &[], None, true, false)
            .expect("expected valid eject plan");
        assert_eq!(plan.mount_point, PathBuf::from("/run/media/odin/My SD"));
        assert_eq!(plan.argv, vec!["umount", "--", "/run/media/odin/My SD"]);
        assert!(plan.steam_vdf_untouched);
    }
}

#[cfg(test)]
mod wave24_storage_tests {
    use super::*;
    #[test]
    fn saves_structural_manifests_and_unsafe_components_are_never_repair_targets(){
        for p in ["../original","../","userdata/42/save.dat","CONFIG/custom","game/SAVED/GAMES/a",
            "bin/libraryfolders.vdf","appmanifest_42.acf","profile.SAV","foo.vdf","file.BAK",""]{
            assert!(protected_repair_path(p),"{p}");
        }
        assert!(!protected_repair_path("assets/first.dat"));
    }
    #[test]
    fn stale_duplicate_manifests_cannot_confirm_removal_or_destroy_saves() {
        let a = (PathBuf::from("internal"), PathBuf::from("internal/common/A"));
        let second = (a.0.clone(), PathBuf::from("internal/common/B"));
        assert!(!selected_copy_reconciled(true, (&a.0, &a.1), &[a.clone(), second.clone()],
            std::slice::from_ref(&second), false, false));
        for name in ["profile/Saved Games/slot.bin", "My Games/title/file.dat", "User/SaveData/file.dat",
            "user/slot.srm", "slots/1.sav.gz"] {
            assert!(protected_repair_path(name), "{name}");
        }
    }

    #[test]
    fn volume_segments_cannot_overstate_the_measured_drive() {
        let drive = StorageDriveInfo { id: "card".into(), label: String::new(),
            mount_point: "/run/media/EG8Y7".into(), kind: StorageDriveKind::MicroSd,
            total_bytes: 9, available_bytes: 3, writable: true, mounted: true, filesystem: String::new() };
        let game = GameStorageEntry { app_id: 8, name: String::new(), drive_id: drive.id.clone(),
            base_bytes: u64::MAX, dlc_bytes: u64::MAX, shader_cache_bytes: 4,
            compatdata_bytes: 5, workshop_bytes: 7 };
        let summary = DriveStorageSummary::compute(&drive, &[game]);
        assert_eq!(summary.games_bytes, 6);
        assert_eq!(summary.other_bytes + summary.shader_bytes + summary.compat_bytes + summary.workshop_bytes, 0);
        assert_eq!(summary.free_bytes, 3);
    }

    #[test]
    fn both_directions_of_dual_library_retirement_reconcile_only_the_selected_copy(){
        let a=(PathBuf::from("internal"),PathBuf::from("internal/common/game"));
        let b=(PathBuf::from("card"),PathBuf::from("card/common/game"));let before=[a.clone(),b.clone()];
        for (sel,keep) in [(&a,&b),(&b,&a)]{
            assert!(selected_copy_reconciled(true,(&sel.0,&sel.1),&before,std::slice::from_ref(keep),false,false));
            for (complete,acf,dir) in [(false,false,false),(true,true,false),(true,false,true)]{
                assert!(!selected_copy_reconciled(complete,(&sel.0,&sel.1),&before,std::slice::from_ref(keep),acf,dir));
            }
            assert!(!selected_copy_reconciled(true,(&sel.0,&sel.1),&before,&[],false,false));
            assert!(!selected_copy_reconciled(true,(&sel.0,&sel.1),&before,&before,false,false));
            assert!(!selected_copy_reconciled(true,(&sel.0,&sel.1),&[sel.clone(),sel.clone()],&[],false,false));
        }
    }

    #[test]
    fn m28z_precommit_recheck_blocks_missing_readonly_low_space_and_redirects_while_preserving_selection() {
        let internal = StorageDriveInfo {
            id: "internal-ufs".into(),
            label: "Internal".into(),
            mount_point: PathBuf::from("/home/deck/.local/share/Steam"),
            kind: StorageDriveKind::InternalUfsNvme,
            total_bytes: 512 * GIB,
            available_bytes: 300 * GIB,
            writable: true,
            mounted: true,
            filesystem: "btrfs".into(),
        };
        let selected_sd = StorageDriveInfo {
            id: "microsd-0".into(),
            label: "SD 512G".into(),
            mount_point: PathBuf::from("/run/media/odin/SDCARD"),
            kind: StorageDriveKind::MicroSd,
            total_bytes: 512 * GIB,
            available_bytes: 120 * GIB,
            writable: true,
            mounted: true,
            filesystem: "ext4".into(),
        };
        let game = GameStorageEntry {
            app_id: 1245620,
            name: "Synthetic RPG".into(),
            drive_id: internal.id.clone(),
            base_bytes: 40 * GIB,
            shader_cache_bytes: 256 * MIB,
            compatdata_bytes: 512 * MIB,
            workshop_bytes: 128 * MIB,
            dlc_bytes: GIB,
        };

        // 1. Healthy cross-drive move passes.
        let ok_move = recheck_destination_before_commit(
            DestinationCommitKind::CrossDriveMove,
            game.app_id,
            game.total_bytes(),
            Some((&game, &internal)),
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&selected_sd),
                resolved_mount_point: Some(&selected_sd.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(ok_move.is_allowed());
        assert_eq!(ok_move.preserved_source_drive_id.as_deref(), Some("internal-ufs"));
        assert_eq!(ok_move.preserved_selected_drive_id, "microsd-0");

        // 2. Missing destination library preserves original location and target choice.
        let missing = recheck_destination_before_commit(
            DestinationCommitKind::CrossDriveMove,
            game.app_id,
            game.total_bytes(),
            Some((&game, &internal)),
            &selected_sd,
            LiveDestinationObservation {
                drive: None,
                resolved_mount_point: None,
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(!missing.is_allowed());
        assert!(matches!(missing.rejection, Some(DestinationCommitRejection::DestinationMissing { .. })));
        assert_eq!(missing.preserved_source_drive_id.as_deref(), Some("internal-ufs"));
        assert_eq!(missing.preserved_selected_drive_id, "microsd-0");
        assert_eq!(missing.preserved_selected_mount_point, selected_sd.mount_point);

        // 3. Unmounted, read-only, and shrunk-space destinations fail without fallback.
        let unmounted = StorageDriveInfo { mounted: false, ..selected_sd.clone() };
        let r_unmounted = recheck_destination_before_commit(
            DestinationCommitKind::Install,
            game.app_id,
            20 * GIB,
            None,
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&unmounted),
                resolved_mount_point: Some(&unmounted.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(matches!(r_unmounted.rejection, Some(DestinationCommitRejection::DestinationNotMounted { .. })));
        assert_eq!(r_unmounted.preserved_selected_drive_id, "microsd-0");

        let readonly = StorageDriveInfo { writable: false, ..selected_sd.clone() };
        let r_ro = recheck_destination_before_commit(
            DestinationCommitKind::Install,
            game.app_id,
            20 * GIB,
            None,
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&readonly),
                resolved_mount_point: Some(&readonly.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(matches!(r_ro.rejection, Some(DestinationCommitRejection::DestinationReadOnly { .. })));
        assert_eq!(r_ro.preserved_selected_drive_id, "microsd-0");

        let tight = StorageDriveInfo { available_bytes: 10 * GIB, ..selected_sd.clone() };
        let r_space = recheck_destination_before_commit(
            DestinationCommitKind::Install,
            game.app_id,
            20 * GIB,
            None,
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&tight),
                resolved_mount_point: Some(&tight.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(matches!(
            r_space.rejection,
            Some(DestinationCommitRejection::InsufficientSpace { shortfall_bytes, .. }) if shortfall_bytes == 10 * GIB
        ));
        assert_eq!(r_space.preserved_selected_drive_id, "microsd-0");

        // 4. Redirected to internal storage (via resolved mount or symlink) is rejected and preserves selection.
        let r_redirect_internal = recheck_destination_before_commit(
            DestinationCommitKind::CrossDriveMove,
            game.app_id,
            game.total_bytes(),
            Some((&game, &internal)),
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&selected_sd),
                resolved_mount_point: Some(&internal.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(matches!(
            r_redirect_internal.rejection,
            Some(DestinationCommitRejection::DestinationRedirected { .. })
        ));
        assert_eq!(r_redirect_internal.preserved_source_drive_id.as_deref(), Some("internal-ufs"));
        assert_eq!(r_redirect_internal.preserved_selected_drive_id, "microsd-0");

        let r_symlink = recheck_destination_before_commit(
            DestinationCommitKind::Install,
            game.app_id,
            20 * GIB,
            None,
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&selected_sd),
                resolved_mount_point: Some(&selected_sd.mount_point),
                is_symlink_redirect: true,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(matches!(
            r_symlink.rejection,
            Some(DestinationCommitRejection::DestinationRedirected { .. })
        ));
        assert!(r_symlink.silent_fallback_forbidden);
        assert!(r_symlink.preserves_local_saves);
        assert!(r_symlink.steam_vdf_untouched);
        assert_eq!(r_symlink.preserved_selected_drive_id, "microsd-0");

        // 5. Healthy install passes.
        let ok_install = recheck_destination_before_commit(
            DestinationCommitKind::Install,
            game.app_id,
            20 * GIB,
            None,
            &selected_sd,
            LiveDestinationObservation {
                drive: Some(&selected_sd),
                resolved_mount_point: Some(&selected_sd.mount_point),
                is_symlink_redirect: false,
                internal_root: Some(&internal.mount_point),
            },
        );
        assert!(ok_install.is_allowed());
        assert_eq!(ok_install.preserved_source_drive_id, None);
        assert_eq!(ok_install.preserved_selected_drive_id, "microsd-0");
    }
}
